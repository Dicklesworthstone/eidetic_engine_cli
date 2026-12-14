//! Unix-domain socket accept loop + per-connection dispatcher
//! (bd-oja31 skeleton). Wraps the framing in
//! [`super::protocol`] with the seed dispatch table for
//! `ee.daemon.capabilities`, `ee.daemon.echo`,
//! `ee.daemon.shutdown`, and the workspace-bound
//! `ee.daemon.context` pack path.
//!
//! Threading: each accepted connection is dispatched onto a bounded
//! foreground pool (capped at [`super::DAEMON_MAX_INFLIGHT`], overridable
//! via `EE_DAEMON_MAX_INFLIGHT`) and at most that many adaptive waiters.
//! When either bounded admission gate is saturated the
//! accept loop refuses the new connection with a framed
//! `daemon_overloaded` response and closes it rather than queueing —
//! that keeps total daemon RSS amplification bounded at
//! `inflight × per-worker-footprint` rather than `unbounded × per-worker`.
//! A shutdown signal (an `Arc<AtomicBool>`) is checked between
//! accepts; the accept loop breaks on the next iteration when the
//! signal flips. A follow-up slice will wrap this with Asupersync
//! supervision; the wire framing and dispatch table are stable
//! across that refactor. See bd-jnyui for the bounded-pool fix.
//!
//! Platform: this module is `#[cfg(unix)]`; Windows builds skip it and
//! the CLI handler short-circuits with
//! [`super::DaemonStartError::PlatformUnsupported`].

#![cfg(unix)]

#[path = "adaptive_scheduler.rs"]
mod adaptive_scheduler;
use adaptive_scheduler::{
    AdaptiveAdmissionError, AdaptivePolicyTickets, DaemonAdaptiveScheduler,
    remaining_context_budget,
};

#[path = "cass_prefetch_worker.rs"]
mod cass_prefetch_worker;
use cass_prefetch_worker::{CassPrefetchWorker, WarmBatchScope};

#[path = "search_result_contract.rs"]
mod search_result_contract;
use search_result_contract::validate_canonical_search_result;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustix::fs::{FlockOperation, flock};

use crate::config::env_registry::{self, EnvVar};
#[cfg(test)]
use crate::core::cass_prefetch::CassPrefetchPolicy;
use crate::core::cass_prefetch::{
    ADAPTIVE_BACKOFF_APPLIED_CODE, AgentScope, CassPrefetchCoordinator, CassPrefetchPolicyTicket,
    GatedPrediction, PrefetchGeneration, RecencyWeightedFrequencyPredictor,
};
use crate::core::context::{
    ContextPackCoalescedAssembly, ContextPackError, ContextPackOptions,
    ContextPackOutputOptionOverrides, ContextPackOutputOptions, ContextPackPerformanceRun,
    ContextSearchAdvisorySnapshot, attach_context_cached_search_advisories_for_delivery,
    attach_context_search_advisories_for_delivery, context_pack_coalescing_witnesses,
    finish_coalesced_context_pack_request, run_context_pack_coalescible_assembly_controlled,
    run_context_pack_with_runtime_and_performance_controlled,
};
use crate::core::search::{
    PERFORMANCE_EXPLAIN_SCHEMA_V1, PERFORMANCE_FALLBACK_REDACTED_MESSAGE, PackSearchHandoff,
    SearchAdvisoryDeliveryReservation, SearchAdvisorySession, SearchAdvisorySettlement,
    SearchDedupMode, SearchOptions, SearchPerformanceRun, SearchPerformanceTrace, SearchReport,
    SearchSourceMode, TypedMemoryFieldFilter, elapsed_timing_json, normalize_memory_kind_filter,
    run_pack_search_with_runtime_and_cached_local_embedder, run_search_for_daemon_with_runtime,
    run_search_unaudited_with_runtime,
};
use crate::db::DatabaseConfig;
use crate::db::read_pool::{
    PoolConfig, ProcessReadPoolResidency, registered_process_read_pool, retain_process_read_pools,
};
use crate::models::{
    MemoryScope, QueryFilters, RedactionLevel, SingleFlightKey, SingleFlightKeyInput,
    SingleFlightSurface,
};
use crate::output::{ContextJsonRenderOptions, render_context_response_json_with_options};
use crate::pack::{ContextPackProfile, DEFAULT_COORDINATION_STALE_AFTER_MS, PackResourceProfile};
use crate::search::SpeedMode;

use super::protocol::{
    DAEMON_MEMORY_READ_RESPONSE_SCHEMA_V1, DAEMON_ORIENT_HOOK_REQUEST_SCHEMA_V1,
    DAEMON_RECALL_REQUEST_SCHEMA_V1, DaemonMemoryReadResult, DaemonOrientHookParams,
    DaemonRecallParams, DaemonRequest, DaemonResponse, FrameReadError, METHOD_ORIENT_HOOK,
    METHOD_RECALL, read_request, write_response,
};
pub use super::protocol::{
    DAEMON_PACK_SEARCH_RESPONSE_SCHEMA_V4, DAEMON_SEARCH_REQUEST_SCHEMA_V2,
    DAEMON_SEARCH_RESPONSE_SCHEMA_V3, DAEMON_SEARCH_RESPONSE_SCHEMA_V4, METHOD_PACK_SEARCH,
    METHOD_SEARCH,
};
use super::{
    DAEMON_DEFAULT_RPC_TIMEOUT, DAEMON_MAX_INFLIGHT, DAEMON_METHOD_UNAUTHORIZED_CODE,
    DAEMON_OVERLOADED_CODE, DAEMON_PEER_UNAUTHORIZED_CODE, DAEMON_SETSOCKOPT_FAILED_CODE,
    DaemonStartError, current_euid,
};

/// Method dispatch name for the round-trip integrity check.
pub const METHOD_ECHO: &str = "ee.daemon.echo";

/// Method dispatch name for daemon protocol discovery.
pub const METHOD_CAPABILITIES: &str = "ee.daemon.capabilities";

/// Method dispatch name for graceful daemon shutdown.
pub const METHOD_SHUTDOWN: &str = "ee.daemon.shutdown";

/// Error code returned when the diagnostic echo method is not enabled.
pub const DAEMON_ECHO_DISABLED_CODE: &str = "daemon_echo_disabled";

/// Method dispatch name for the warm-loaded `ee pack` path.
pub const METHOD_CONTEXT: &str = "ee.daemon.context";

/// Error code returned when `ee.daemon.search` params fail strict decoding.
pub const DAEMON_SEARCH_PARAMS_INVALID_CODE: &str = "daemon_search_params_invalid";

/// Error code returned when canonical search execution or response encoding fails.
pub const DAEMON_SEARCH_EXECUTION_FAILED_CODE: &str = "daemon_search_execution_failed";

/// A read-only pack must never make a cold or remote daemon load a model.
pub(crate) const DAEMON_CACHED_LOCAL_EMBEDDER_UNAVAILABLE_CODE: &str =
    "daemon_cached_local_embedder_unavailable";

/// Error code returned when a client opts into failing fast while startup
/// search warm-up is still in flight.
pub const DAEMON_WARMING_CODE: &str = "daemon_warming";

/// Warm-up posture of the daemon's process-cached search stack (GH #37).
///
/// The semantic arm builds a ~500k-piece Unigram tokenizer and materialises a
/// 512 MB F32 embedding matrix. Those live in process-global caches, so a warm
/// `ee.daemon.search` measured 0.70s / 59 MB in the client against 3.30s /
/// 1.58 GB for the same in-process search. A cold one does not: before this
/// warm-up the daemon stayed cold until a client asked for a search, so
/// every short-lived `ee search --use-daemon` raced a cold daemon,
/// blew the client's bounded capability deadline, fell back, and then paid the
/// full 1.6 GB in-process load itself — while the daemon loaded the same model
/// concurrently. Warming at startup is what makes `--use-daemon` actually
/// amortise the model load instead of duplicating it.
mod warm_posture {
    /// No warm-up has been attempted (unbound daemon, or warm-up disabled).
    pub const COLD: u8 = 0;
    /// A warm-up is in flight; the search stack is not resident yet.
    pub const WARMING: u8 = 1;
    /// The search stack is resident and `ee.daemon.search` is hot.
    pub const READY: u8 = 2;
    /// Warm-up ran and failed; the daemon still serves, just cold.
    pub const FAILED: u8 = 3;
}

/// Query used to drive the warm-up. Deliberately a fixed, content-free token:
/// warm-up must never depend on, or leak, workspace content.
const DAEMON_WARM_QUERY: &str = "ee daemon warmup";

/// Wire label for an individual daemon's startup search state.
const fn warm_posture_label(state: u8) -> &'static str {
    match state {
        warm_posture::WARMING => "warming",
        warm_posture::READY => "ready",
        warm_posture::FAILED => "failed",
        _ => "cold",
    }
}

/// Error code returned when `ee.daemon.context` params cannot be
/// mapped to the canonical pack request shape.
pub const DAEMON_CONTEXT_PARAMS_INVALID_CODE: &str = "daemon_context_params_invalid";

/// Error code returned when `ee.daemon.context` refuses a request
/// before pack execution because its explicit deadline/budget has
/// already expired.
pub const DAEMON_CONTEXT_DEADLINE_EXCEEDED_CODE: &str = "daemon_context_deadline_exceeded";

/// Error code returned when the canonical pack path fails before it can
/// produce an `ee.response.v2` envelope.
pub const DAEMON_CONTEXT_EXECUTION_FAILED_CODE: &str = "daemon_context_execution_failed";

/// Method dispatch name for the live in-process contention telemetry
/// snapshot. Because the handler runs INSIDE the long-lived daemon process,
/// the group-commit / singleflight counters it returns reflect real
/// accumulated load — coalescing that a one-shot `ee` CLI invocation
/// (single-writer fallback, process-local atomics reset per process) can
/// never observe. Surfaced to operators via `ee diag contention --use-daemon`.
/// bd-d67os.12.
pub const METHOD_TELEMETRY: &str = "ee.daemon.telemetry";

/// Error code returned when the daemon fails to serialize its live
/// contention telemetry snapshot into the `ee.diag.contention.v1` result
/// payload. Non-fatal to the daemon; the client falls back to the
/// in-process snapshot path. bd-d67os.12.
pub const DAEMON_TELEMETRY_ENCODE_FAILED_CODE: &str = "daemon_telemetry_encode_failed";

/// Method dispatch name for routing a durable memory write through the
/// daemon. Supported remember inputs share the same commit/report boundary
/// whether dispatched directly or through the group-commit actor. The response
/// distinguishes a committed memory from pending or failed indexing.
/// Workspace-scoped (`SameUidWorkspace`) like
/// `ee.daemon.context`, because a write mutates one specific workspace.
pub const METHOD_WRITE: &str = "ee.daemon.write";

/// Capability contract for durable, caller-keyed remember retries. Transport
/// request IDs remain correlation IDs and do not provide this guarantee.
pub const DAEMON_REMEMBER_IDEMPOTENCY_SCHEMA_V1: &str = "ee.daemon.remember.idempotency.v1";

/// Error code returned when `ee.daemon.write` params cannot be mapped to a
/// remember request shape (missing content, bad workspace path, etc.).
pub const DAEMON_WRITE_PARAMS_INVALID_CODE: &str = "daemon_write_params_invalid";

/// Method dispatch name for routing a durable journal write through the daemon
/// (Inc 4, bd-wx6ou.5). Like `ee.daemon.write` but for journal entries: the
/// long-lived actor coalesces a batch of journal writes into one
/// database transaction boundary (Inc 3). Workspace-scoped
/// (`SameUidWorkspace`).
pub const METHOD_WRITE_JOURNAL: &str = "ee.daemon.write_journal";

/// Store-bound journal writes use a distinct method so an older daemon
/// cannot silently ignore the caller's database selection after a restart.
pub const METHOD_WRITE_JOURNAL_V2: &str = "ee.daemon.write_journal.v2";

/// The daemon validates the caller-selected store before accepting a write.
pub const DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1: &str = "ee.daemon.journal_storage_binding.v1";

/// Error code returned when journal write params cannot be decoded or the
/// requested database does not match the daemon's configured store.
pub const DAEMON_JOURNAL_PARAMS_INVALID_CODE: &str = "daemon_journal_params_invalid";

/// Error code returned when a request's `method` field does not match
/// any registered handler.
pub const DAEMON_UNKNOWN_METHOD_CODE: &str = "daemon_unknown_method";

/// Error code returned when the request envelope failed to decode
/// (malformed JSON, missing required field, schema mismatch).
pub const DAEMON_REQUEST_DECODE_FAILED_CODE: &str = "daemon_request_decode_failed";

/// Error code returned when the request envelope's `schema` field does
/// not match [`super::DAEMON_REQUEST_SCHEMA_V1`].
pub const DAEMON_REQUEST_SCHEMA_MISMATCH_CODE: &str = "daemon_request_schema_mismatch";

/// Error code returned when a connection-handler panics mid-dispatch.
/// [`handle_connection`] wraps the dispatch call in
/// `std::panic::catch_unwind` so the accept loop survives, the client
/// receives a structured `daemon_handler_panic` envelope instead of a
/// torn-down connection, and the panic message is sanitized before
/// being logged to the daemon's stderr — never written back on the
/// wire — so workspace ids, memory body bytes, or anything else that
/// happened to be on the stack at the panic site cannot leak through
/// the response. bd-b82q4.
pub const DAEMON_HANDLER_PANIC_CODE: &str = "daemon_handler_panic";

/// Hard cap on the byte length of a sanitized panic message written
/// to the daemon's stderr by [`handle_connection`]. The wire envelope
/// never carries panic details; this only bounds the log line so a
/// pathological panic payload (e.g. a `Display` impl that walked a
/// huge memory body) cannot blow out the journal.
const DAEMON_PANIC_LOG_MAX_BYTES: usize = 512;
const DAEMON_WORKER_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const DAEMON_WRITE_OWNER_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const DAEMON_SCHEDULER_JOIN_TIMEOUT: Duration = Duration::from_millis(750);
const DAEMON_SOCKET_PROBE_TIMEOUT: Duration = Duration::from_millis(250);
const SEARCH_ADVISORY_SETTLEMENT_RETRY_LIMIT: usize = 64;

#[derive(Clone)]
struct DaemonRequestRuntime(Arc<asupersync::runtime::Runtime>);

impl std::fmt::Debug for DaemonRequestRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DaemonRequestRuntime")
            .finish_non_exhaustive()
    }
}

/// Per-daemon dispatch policy that is resolved at daemon start and
/// then shared by every accepted connection. Connection-level peer
/// credentials still gate local UID; this policy gates method-specific
/// workspace authority inside dispatch. bd-3mbao.
// Eq/PartialEq were derived but unused; dropped because the optional
// `write_router` (an asupersync runtime + write handle) is not comparable.
#[derive(Clone, Debug, Default)]
pub struct DaemonDispatchPolicy {
    /// Keep the endpoint lease until accepted workers have settled, even if
    /// their owning server handle is dropped after a drain timeout.
    _socket_publish_lock: Option<Arc<DaemonSocketPublishLock>>,
    bound_workspace_id: Option<String>,
    /// Owned by one server instance, including its detached startup worker.
    /// Model caches may be shared, but readiness for another workspace is not.
    search_warm_state: Arc<AtomicU8>,
    /// Strong ownership is explicit and server-scoped. The ordinary process
    /// registry is weak, so warm-up alone does not keep a read pool alive.
    read_pools: Arc<DaemonReadPools>,
    /// Search advisories are emitted once per active workspace condition.
    search_advisory_session: Arc<Mutex<SearchAdvisorySession>>,
    /// Scoped CASS prefetch coordinator (bd-16pwc.4). Shared by every
    /// accepted connection so the rolling per-(agent, workspace) history
    /// survives across connections — a prefetch history that reset on each
    /// socket would never reach the two observations the predictor needs.
    /// The coordinator itself reads no clock and does no I/O, so holding it
    /// behind a `Mutex` keeps `ee.daemon.context` deterministic.
    cass_prefetch: Arc<Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>>,
    /// One idle, bounded, read-only warm batch per server; absent for cold mode
    /// and for direct dispatches which have no supervised server lifetime.
    cass_prefetch_worker: Option<CassPrefetchWorker>,
    /// Shared context admission and config ordering for both adaptive features.
    adaptive_scheduler: Arc<DaemonAdaptiveScheduler>,
    /// Shared asupersync runtime + blocking pool reused by request dispatch
    /// handlers (`ee.daemon.search`, `ee.daemon.pack_search`, `ee.daemon.context`)
    /// so warm requests do not construct and drop a fresh runtime per call.
    request_runtime: Option<DaemonRequestRuntime>,
    /// Set once at daemon start when the workspace is bound and the long-lived
    /// write-owner actor is hosted (Inc 2, bd-wx6ou.3). Carries the shared
    /// runtime + a clone of the actor's submit handle to `dispatch_write`
    /// without threading a new parameter through the accept/connection path,
    /// which already carries `Arc<DaemonDispatchPolicy>`. `None` ⇒ the
    /// in-process direct write path (Inc 1) is used.
    write_router: Option<DaemonWriteRouter>,
}

#[derive(Debug, Default)]
struct DaemonReadPools {
    state: Mutex<DaemonReadPoolsState>,
}

#[derive(Debug, Default)]
struct DaemonReadPoolsState {
    closed: bool,
    stores: BTreeMap<PathBuf, (Instant, Arc<ProcessReadPoolResidency>)>,
}

impl DaemonReadPools {
    fn retain(&self, database_path: &Path) {
        // Custom database paths have already passed workspace authorization.
        // Keep their residency bounded even if a peer rotates through stores.
        const MAX_RESIDENT_STORES: usize = 8;
        let path = fs::canonicalize(database_path).unwrap_or_else(|_| database_path.to_path_buf());
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return;
        }
        if let Some((last_used, _)) = state.stores.get_mut(&path) {
            *last_used = Instant::now();
            return;
        }
        if state.stores.len() >= MAX_RESIDENT_STORES
            && let Some(oldest) = state
                .stores
                .iter()
                .min_by_key(|(_, (last_used, _))| *last_used)
                .map(|(path, _)| path.clone())
        {
            state.stores.remove(&oldest);
        }
        let residency = retain_process_read_pools(&DatabaseConfig::file(path.clone()));
        state.stores.insert(path, (Instant::now(), residency));
    }

    fn close(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        state.stores.clear();
    }
}

impl DaemonDispatchPolicy {
    /// Bind workspace-scoped daemon methods to one workspace id.
    #[must_use]
    pub fn for_workspace(workspace_id: impl Into<String>) -> Self {
        Self {
            bound_workspace_id: Some(workspace_id.into()),
            ..Self::default()
        }
    }

    fn bound_workspace_id(&self) -> Option<&str> {
        self.bound_workspace_id.as_deref()
    }

    fn write_router(&self) -> Option<&DaemonWriteRouter> {
        self.write_router.as_ref()
    }

    fn request_runtime(&self) -> Option<&asupersync::runtime::Runtime> {
        self.request_runtime
            .as_ref()
            .map(|runtime| runtime.0.as_ref())
    }

    fn search_advisory_session(&self) -> &Mutex<SearchAdvisorySession> {
        &self.search_advisory_session
    }

    fn cass_prefetch(&self) -> &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>> {
        &self.cass_prefetch
    }
}

/// Own a provisional advisory emission until it is either attached to a
/// socket response or abandoned. Early returns and unwinds release the
/// reservation without consuming the once-per-active-episode advisory.
struct PendingSearchAdvisoryDelivery<'a> {
    session: &'a Mutex<SearchAdvisorySession>,
    reservation: Option<SearchAdvisoryDeliveryReservation>,
}

impl<'a> PendingSearchAdvisoryDelivery<'a> {
    fn new(session: &'a Mutex<SearchAdvisorySession>, workspace_id: &str) -> Self {
        let reservation = session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reserve_delivery(workspace_id);
        Self {
            session,
            reservation: Some(reservation),
        }
    }
    // The reservation is Some from construction until `finish`/`Drop` takes it;
    // no other path can empty it (same invariant class as lock_linearization_gate).
    #[allow(clippy::expect_used)]
    fn reservation_mut(&mut self) -> &mut SearchAdvisoryDeliveryReservation {
        self.reservation
            .as_mut()
            .expect("pending advisory delivery must retain its reservation")
    }

    #[allow(clippy::expect_used)]
    fn finish(
        mut self,
        response: DaemonResponse,
        defer_until_socket_write: bool,
    ) -> DaemonResponse {
        let reservation = self
            .reservation
            .take()
            .expect("pending advisory delivery must retain its reservation");
        if !reservation.requires_settlement() {
            return response;
        }
        if defer_until_socket_write {
            return response.with_search_advisory_delivery(
                reservation.workspace_id(),
                reservation.token(),
                reservation.large_gap_capacity_busy(),
            );
        }
        settle_search_advisory_delivery(
            self.session,
            reservation.workspace_id(),
            reservation.token(),
            true,
            reservation.large_gap_capacity_busy(),
        );
        response
    }
}

impl Drop for PendingSearchAdvisoryDelivery<'_> {
    fn drop(&mut self) {
        let Some(reservation) = self.reservation.take() else {
            return;
        };
        if reservation.requires_settlement() {
            settle_search_advisory_delivery(
                self.session,
                reservation.workspace_id(),
                reservation.token(),
                false,
                reservation.large_gap_capacity_busy(),
            );
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DaemonAuthority {
    SameUid,
    SameUidWorkspace,
}

impl DaemonAuthority {
    const fn as_wire_label(self) -> &'static str {
        match self {
            Self::SameUid => "same_uid",
            Self::SameUidWorkspace => "same_uid_workspace",
        }
    }
}

#[derive(Debug)]
struct DaemonSocketPublishLock {
    _file: File,
}

/// A worker owns one resident slot until drop. A bounded adaptive wait can
/// temporarily release its active slot so other agents can execute, then
/// attempt to reacquire foreground capacity once without queueing again.
#[derive(Debug)]
struct InflightPermit {
    pool: Arc<InflightPool>,
    active: bool,
}

impl InflightPermit {
    fn suspend(&mut self) -> bool {
        if !self.active {
            return true;
        }
        let mut current = self
            .pool
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.resident.saturating_sub(current.active) >= self.pool.capacity {
            return false;
        }
        current.active = current.active.saturating_sub(1);
        self.active = false;
        self.pool.idle.notify_all();
        true
    }

    fn resume(&mut self) -> bool {
        if self.active {
            return true;
        }
        let mut current = self
            .pool
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.active >= self.pool.capacity {
            return false;
        }
        current.active += 1;
        self.active = true;
        true
    }
}

impl Drop for InflightPermit {
    fn drop(&mut self) {
        // Recover poisoned accounting even while unwinding (bd-ijg41).
        // These critical sections contain no fallible calls or user code.
        let mut current = self
            .pool
            .inflight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.active {
            current.active = current.active.saturating_sub(1);
        }
        current.resident = current.resident.saturating_sub(1);
        self.pool.idle.notify_all();
    }
}

#[derive(Debug, Default)]
struct InflightCounts {
    active: usize,
    resident: usize,
}

/// Foreground admission remains bounded by N. At most N additional residents
/// may be suspended for adaptive backoff; there is no unbounded worker queue.
#[derive(Debug)]
struct InflightPool {
    capacity: usize,
    inflight: Mutex<InflightCounts>,
    idle: Condvar,
}

#[allow(clippy::expect_used)]
impl InflightPool {
    fn new(capacity: usize) -> Arc<Self> {
        // A capacity of zero would refuse every connection and is never
        // useful in production. Clamp to one so an operator misreading
        // the env var still gets a serializable daemon rather than a
        // dead socket.
        let capacity = capacity.max(1);
        Arc::new(Self {
            capacity,
            inflight: Mutex::new(InflightCounts::default()),
            idle: Condvar::new(),
        })
    }

    fn try_acquire(self: &Arc<Self>) -> Option<InflightPermit> {
        let mut current = self
            .inflight
            // bd-ijg41: recover. Refusing instead would mean the daemon stops
            // admitting work permanently after one unrelated worker panic.
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.active >= self.capacity || current.resident >= self.capacity.saturating_mul(2) {
            return None;
        }
        current.active += 1;
        current.resident += 1;
        Some(InflightPermit {
            pool: Arc::clone(self),
            active: true,
        })
    }

    fn foreground_is_idle(&self) -> bool {
        self.inflight
            .try_lock()
            .is_ok_and(|current| current.active == 0)
    }

    fn wait_until_idle(&self, timeout: Duration) -> bool {
        self.wait_for_count(timeout, |current| current.active)
    }

    fn wait_until_drained(&self, timeout: Duration) -> bool {
        self.wait_for_count(timeout, |current| current.resident)
    }

    fn wait_for_count(&self, timeout: Duration, count: impl Fn(&InflightCounts) -> usize) -> bool {
        let started = Instant::now();
        let mut current = self
            .inflight
            // bd-ijg41: recover. This path never mutates the counter, so it
            // only ever reads a value the argument above shows is consistent.
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while count(&current) > 0 {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return false;
            }
            let (next, result) = self
                .idle
                // bd-ijg41: recover, and leave the control flow ALONE. The
                // enclosing count predicate already re-checks the
                // predicate after every wake, which is exactly what a poisoned
                // condvar wait wants; into_inner yields the same
                // (guard, WaitTimeoutResult) tuple the code already binds.
                .wait_timeout(current, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            current = next;
            if result.timed_out() && count(&current) > 0 {
                return false;
            }
        }
        true
    }
}

#[derive(Debug)]
enum SchedulerThreadExit {
    Returned,
    Panicked,
}

#[derive(Debug)]
struct SchedulerThreadHandle {
    join: JoinHandle<()>,
    done_rx: mpsc::Receiver<SchedulerThreadExit>,
}

enum SchedulerJoinOutcome {
    Joined(io::Result<()>),
    StillRunning(SchedulerThreadHandle),
}

impl SchedulerThreadHandle {
    fn join_with_timeout(self, timeout: Duration) -> SchedulerJoinOutcome {
        match self.done_rx.recv_timeout(timeout) {
            Ok(SchedulerThreadExit::Returned) => SchedulerJoinOutcome::Joined(
                self.join
                    .join()
                    .map_err(|_| io::Error::other("daemon scheduler thread panicked")),
            ),
            Ok(SchedulerThreadExit::Panicked) => {
                let _ = self.join.join();
                SchedulerJoinOutcome::Joined(Err(io::Error::other(
                    "daemon scheduler thread panicked",
                )))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => SchedulerJoinOutcome::StillRunning(self),
            Err(mpsc::RecvTimeoutError::Disconnected) => SchedulerJoinOutcome::Joined(
                self.join
                    .join()
                    .map_err(|_| io::Error::other("daemon scheduler thread panicked")),
            ),
        }
    }
}

#[derive(Debug)]
enum WriteOwnerDrainExit {
    Returned,
    Panicked,
}

#[derive(Debug)]
struct WriteOwnerDrainHandle {
    join: JoinHandle<()>,
    done_rx: mpsc::Receiver<WriteOwnerDrainExit>,
}

enum WriteOwnerDrainOutcome {
    Joined(io::Result<()>),
    StillRunning(WriteOwnerDrainHandle),
}

impl WriteOwnerDrainHandle {
    fn join_with_timeout(self, timeout: Duration) -> WriteOwnerDrainOutcome {
        match self.done_rx.recv_timeout(timeout) {
            Ok(WriteOwnerDrainExit::Returned) => WriteOwnerDrainOutcome::Joined(
                self.join
                    .join()
                    .map_err(|_| io::Error::other("daemon write-owner drain thread panicked")),
            ),
            Ok(WriteOwnerDrainExit::Panicked) => {
                let _ = self.join.join();
                WriteOwnerDrainOutcome::Joined(Err(io::Error::other(
                    "daemon write-owner drain thread panicked",
                )))
            }
            Err(mpsc::RecvTimeoutError::Timeout) => WriteOwnerDrainOutcome::StillRunning(self),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if !self.join.is_finished() {
                    return WriteOwnerDrainOutcome::StillRunning(self);
                }
                let _ = self.join.join();
                WriteOwnerDrainOutcome::Joined(Err(io::Error::other(
                    "daemon write-owner drain thread did not report completion",
                )))
            }
        }
    }
}

/// Resolve the configured per-daemon worker cap. Reads
/// `EE_DAEMON_MAX_INFLIGHT` through the central env registry so the
/// override is reflected in `ee capabilities` alongside other tuning
/// knobs; a missing, unparseable, or zero value falls back to
/// [`super::DAEMON_MAX_INFLIGHT`].
fn configured_max_inflight() -> usize {
    env_registry::read(EnvVar::DaemonMaxInflight)
        .and_then(|raw| raw.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DAEMON_MAX_INFLIGHT)
}

/// Whether the diagnostic echo method should be exposed. The method
/// reflects caller-supplied content, so production daemons keep it off
/// unless a local diagnostic run explicitly opts in.
fn daemon_echo_enabled() -> bool {
    env_registry::read_or_default(EnvVar::DaemonEnableEcho)
        .is_some_and(|value| daemon_echo_env_value_truthy(&value))
}

fn daemon_echo_env_value_truthy(value: &str) -> bool {
    let value = value.trim();
    value == "1"
        || value.eq_ignore_ascii_case("true")
        || value.eq_ignore_ascii_case("yes")
        || value.eq_ignore_ascii_case("on")
}

/// Handle returned by [`start_server`]. Holds the accept-loop thread
/// and the shutdown signal; dropping it does NOT stop the server
/// (callers must call [`DaemonServerHandle::shutdown`] explicitly so
/// the socket file is unlinked deterministically).
pub struct DaemonServerHandle {
    socket_path: PathBuf,
    socket_identity: Option<DaemonSocketIdentity>,
    socket_publish_lock: Option<Arc<DaemonSocketPublishLock>>,
    shutdown: Arc<AtomicBool>,
    search_warm_state: Arc<AtomicU8>,
    read_pools: Arc<DaemonReadPools>,
    pool: Arc<InflightPool>,
    accept_thread: Option<JoinHandle<()>>,
    /// Closing this private endpoint wakes accept even if the public socket
    /// pathname has disappeared or has been replaced.
    accept_wakeup: Option<UnixStream>,
    /// Background steward scheduler thread (bd-2ohzq). `None` when the
    /// daemon was started without a bound workspace (e.g. via the bare
    /// `start_server` entry point). The thread runs until `shutdown` fires.
    scheduler_thread: Option<SchedulerThreadHandle>,
    /// Startup search-stack warm-up thread (GH #37). `None` when the daemon has
    /// no bound workspace or `EE_DAEMON_WARM=off`. Detached (not joined) at
    /// shutdown: a cold-cache warm can take tens of seconds and cannot be
    /// interrupted mid-search, so joining it would stall teardown.
    warm_thread: Option<JoinHandle<()>>,
    /// Once-guard for accept-loop and socket teardown. The first
    /// shutdown call stops the listener and unlinks the socket; later
    /// calls skip that irreversible section but may still wait for a
    /// previously timed-out worker drain.
    shutdown_done: AtomicBool,
    /// Set only after all per-connection worker permits have dropped.
    /// Kept separate from `shutdown_done` so a timed-out explicit
    /// shutdown does not make later calls falsely report success.
    workers_drained: AtomicBool,
    /// The retained clone of the write-owner actor's submit handle (Inc 2,
    /// bd-wx6ou.3). Connection threads use clones carried in the dispatch
    /// policy's `DaemonWriteRouter`; this one is dropped LAST in shutdown so the
    /// actor's mpsc closes (→ `recv` returns `Disconnected` → the actor loop
    /// breaks) only after the accept loop and connection workers have drained.
    /// `None` when the daemon was started without a bound workspace.
    write_handle: Option<crate::core::write_owner::WriteHandle>,
    /// Transferred to the drain thread after connection workers release their
    /// producers, or during Drop if their drain times out. The thread retains
    /// accepted writes until every producer closes and the actor settles.
    write_owner_task: Option<asupersync::runtime::JoinHandle<()>>,
    /// The asupersync runtime that drives the actor task and connection-thread
    /// `block_on` submits. The drain thread owns its final drop, which can join
    /// runtime workers. Shared with the dispatch policy's `DaemonWriteRouter`.
    write_runtime: Option<Arc<asupersync::runtime::Runtime>>,
    /// Retained across shutdown timeouts. Dropping this handle detaches the
    /// drain thread, which still owns the runtime and accepted writes.
    write_owner_drain: Option<WriteOwnerDrainHandle>,
}

impl std::fmt::Debug for DaemonServerHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The write runtime/actor handles have no meaningful Debug; summarize
        // whether the actor is hosted rather than recursing into them.
        f.debug_struct("DaemonServerHandle")
            .field("socket_path", &self.socket_path)
            .field("accept_thread", &self.accept_thread.is_some())
            .field("scheduler_thread", &self.scheduler_thread.is_some())
            .field("warm_thread", &self.warm_thread.is_some())
            .field("write_actor_hosted", &self.write_handle.is_some())
            .field("write_actor_draining", &self.write_owner_drain.is_some())
            .finish_non_exhaustive()
    }
}

impl DaemonServerHandle {
    /// Return the bound socket path for status surfaces / tests.
    #[must_use]
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Startup search posture advertised by this server's capabilities.
    #[must_use]
    pub fn search_warm_posture(&self) -> &'static str {
        warm_posture_label(self.search_warm_state.load(Ordering::Acquire))
    }

    /// Whether any daemon control path has requested shutdown. The
    /// foreground CLI process uses this to turn an RPC shutdown request
    /// into an explicit [`DaemonServerHandle::shutdown`] call so the
    /// accept loop, background scheduler, and socket teardown all join
    /// on the owning thread.
    #[must_use]
    pub fn shutdown_requested(&self) -> bool {
        self.shutdown.load(Ordering::SeqCst)
    }

    /// Signal the accept loop to stop and wait for it to drain. Also
    /// removes the socket file from the filesystem so a subsequent
    /// `start_server` call against the same path does not need a
    /// manual cleanup step.
    pub fn shutdown(&mut self) -> io::Result<()> {
        self.shutdown_with_worker_drain_timeout(DAEMON_WORKER_DRAIN_TIMEOUT)
    }

    fn shutdown_with_worker_drain_timeout(
        &mut self,
        worker_drain_timeout: Duration,
    ) -> io::Result<()> {
        self.shutdown_with_drain_timeouts(worker_drain_timeout, DAEMON_WRITE_OWNER_DRAIN_TIMEOUT)
    }

    fn shutdown_with_drain_timeouts(
        &mut self,
        worker_drain_timeout: Duration,
        write_owner_drain_timeout: Duration,
    ) -> io::Result<()> {
        if self.workers_drained.load(Ordering::Acquire)
            && self.scheduler_thread.is_none()
            && self.write_handle.is_none()
            && self.write_owner_task.is_none()
            && self.write_runtime.is_none()
            && self.write_owner_drain.is_none()
        {
            self.socket_publish_lock.take();
            return Ok(());
        }

        self.shutdown.store(true, Ordering::SeqCst);
        // A detached warm-up may still finish after shutdown. Revoke retention
        // now so it cannot repopulate a stopped server's resident resources.
        self.read_pools.close();
        if let Some(scheduler) = &self.scheduler_thread {
            // Wake an idle scheduler immediately. The park token also covers
            // shutdown racing with the scheduler's check before it parks.
            scheduler.join.thread().unpark();
        }
        // The warm-up is a pure optimisation running a single bounded search.
        // It checks `shutdown` before it starts but cannot be interrupted once
        // inside the search, and a cold-cache warm can take tens of seconds.
        // Detach it rather than joining so shutdown stays prompt; the thread
        // holds no socket, no listener and no write handle, and dies with the
        // process.
        drop(self.warm_thread.take());
        let first_teardown = !self.shutdown_done.swap(true, Ordering::AcqRel);
        let unlink_result = if first_teardown {
            // Peer closure is durable readiness: it wakes an already-blocked
            // poll and is still visible if shutdown raced ahead of that poll.
            // Never depend on connecting through the replaceable public path.
            self.accept_wakeup.take();
            if let Some(handle) = self.accept_thread.take() {
                handle
                    .join()
                    .map_err(|_| io::Error::other("daemon accept thread panicked"))?;
            }
            // Idempotent guarded unlink (bd-wj6v9, bd-2z3e8): tolerate
            // `NotFound`, but do not let shutdown delete an arbitrary
            // regular file if the socket path was swapped underneath us.
            self.socket_identity.map_or(Ok(()), |identity| {
                SocketBroker::new(self.socket_path.clone()).remove_owned_socket_file(identity)
            })
        } else {
            Ok(())
        };
        let scheduler_result = self.join_scheduler_with_timeout();

        let workers_drained = self.pool.wait_until_drained(worker_drain_timeout);
        if !workers_drained {
            // A live connection worker still owns a write-router handle. Joining
            // the actor now would wait for that producer to disappear, defeating
            // the bounded worker drain. Keep the actor, submit handle and runtime
            // alive so accepted writes can finish and a later shutdown can retry.
            unlink_result?;
            scheduler_result?;
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "daemon worker threads did not drain within {}ms",
                    worker_drain_timeout.as_millis()
                ),
            ));
        }
        self.workers_drained.store(true, Ordering::Release);

        // Close the last producer only after connection workers have drained.
        // A synchronous write can block this current-thread runtime, so an
        // async timeout around block_on cannot bound either the actor join or
        // Runtime::drop. Keep both on an owned thread across timeout/retry.
        self.write_handle.take();
        let write_owner_result = self.drain_write_owner_with_timeout(write_owner_drain_timeout);

        unlink_result?;
        scheduler_result?;
        write_owner_result?;
        self.socket_publish_lock.take();
        Ok(())
    }

    fn drain_write_owner_with_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        if self.write_owner_drain.is_none() {
            let Some(runtime) = self.write_runtime.take() else {
                return Ok(());
            };
            // A failed thread spawn must leave the actor and runtime available
            // for another explicit shutdown attempt.
            let resources = Arc::new(Mutex::new(Some((runtime, self.write_owner_task.take()))));
            let thread_resources = Arc::clone(&resources);
            let socket_publish_lock = self.socket_publish_lock.clone();
            let (done_tx, done_rx) = mpsc::channel();
            let spawn_result = thread::Builder::new()
                .name("ee-daemon-write-drain".to_owned())
                .spawn(move || {
                    let _socket_publish_lock = socket_publish_lock;
                    let resources = thread_resources
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    let Some((runtime, task)) = resources else {
                        return;
                    };
                    let exit = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if let Some(task) = task {
                            runtime.block_on(task);
                        }
                        // Include runtime teardown in the timed boundary.
                        // Do not notify the caller while this drop can wait.
                        drop(runtime);
                    })) {
                        Ok(()) => WriteOwnerDrainExit::Returned,
                        Err(_) => WriteOwnerDrainExit::Panicked,
                    };
                    let _ = done_tx.send(exit);
                });
            match spawn_result {
                Ok(join) => {
                    self.write_owner_drain = Some(WriteOwnerDrainHandle { join, done_rx });
                }
                Err(error) => {
                    if let Some((runtime, task)) = resources
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                    {
                        self.write_runtime = Some(runtime);
                        self.write_owner_task = task;
                    }
                    return Err(error);
                }
            }
        }
        let Some(drain) = self.write_owner_drain.take() else {
            return Ok(());
        };
        match drain.join_with_timeout(timeout) {
            WriteOwnerDrainOutcome::Joined(result) => result,
            WriteOwnerDrainOutcome::StillRunning(drain) => {
                self.write_owner_drain = Some(drain);
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "daemon write-owner did not drain within {}ms",
                        timeout.as_millis()
                    ),
                ))
            }
        }
    }

    fn join_scheduler_with_timeout(&mut self) -> io::Result<()> {
        let Some(handle) = self.scheduler_thread.take() else {
            return Ok(());
        };
        match handle.join_with_timeout(DAEMON_SCHEDULER_JOIN_TIMEOUT) {
            SchedulerJoinOutcome::Joined(result) => result,
            SchedulerJoinOutcome::StillRunning(handle) => {
                self.scheduler_thread = Some(handle);
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "daemon scheduler thread did not stop within {}ms after shutdown",
                        DAEMON_SCHEDULER_JOIN_TIMEOUT.as_millis()
                    ),
                ))
            }
        }
    }
}

impl Drop for DaemonServerHandle {
    fn drop(&mut self) {
        // Best-effort cleanup: signal shutdown and join the accept
        // thread so the socket file is unlinked even if the caller
        // forgot to call `shutdown`. Errors are intentionally
        // swallowed in Drop; the explicit `shutdown` method surfaces
        // them when callers care.
        let _ = self.shutdown();
        if self.write_runtime.is_some() {
            // A worker timeout leaves the actor here for an explicit retry,
            // but destruction has no later caller to drive that retry. Close
            // only our producer and transfer the actor to the existing drain
            // thread; live workers keep their producers until they finish.
            // Dropping the runtime here could discard an accepted request
            // whose submitting worker stopped driving it.
            self.write_handle.take();
            if let Err(error) = self.drain_write_owner_with_timeout(Duration::ZERO)
                && error.kind() != io::ErrorKind::TimedOut
            {
                tracing::warn!(
                    error_kind = ?error.kind(),
                    "daemon write-owner drain could not finish during handle destruction"
                );
            }
        }
    }
}

#[derive(Debug)]
/// Owns daemon UDS publication and guarded cleanup invariants.
struct SocketBroker {
    socket_path: PathBuf,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DaemonSocketIdentity {
    device: u64,
    inode: u64,
}

impl DaemonSocketIdentity {
    fn from_metadata(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

impl SocketBroker {
    fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    fn publish_listener(
        &self,
    ) -> Result<(UnixListener, DaemonSocketIdentity, DaemonSocketPublishLock), DaemonStartError>
    {
        self.ensure_private_parent()?;
        let publish_lock = self.acquire_publish_lock()?;
        self.refuse_non_socket_or_live_existing()?;
        let (listener, identity) = self.bind_secured_temp_listener()?;
        Ok((listener, identity, publish_lock))
    }

    fn ensure_private_parent(&self) -> Result<(), DaemonStartError> {
        if let Some(parent) = self.socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            // The parent directory must be a same-user private boundary:
            // it contains the publish lock, temp socket, and canonical
            // socket path. `DirBuilder` applies 0o700 only to components it
            // creates, so validate the resulting parent before opening the
            // start lock or binding a socket inside it.
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(|source| DaemonStartError::SocketDirCreate {
                    path: parent.to_path_buf(),
                    source,
                })?;
            Self::validate_socket_parent(parent)?;
            Self::validate_socket_ancestor_chain(parent)?;
        }
        Ok(())
    }

    fn acquire_publish_lock(&self) -> Result<DaemonSocketPublishLock, DaemonStartError> {
        let lock_path = self.socket_publish_lock_path();
        let file = Self::open_daemon_socket_lock_file(&lock_path).map_err(|source| {
            DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source,
            }
        })?;
        if let Err(source) = flock(&file, FlockOperation::NonBlockingLockExclusive) {
            if source == rustix::io::Errno::WOULDBLOCK || source == rustix::io::Errno::AGAIN {
                return Err(DaemonStartError::AlreadyRunning {
                    path: self.socket_path.clone(),
                });
            }
            return Err(DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source: io::Error::from(source),
            });
        }
        Ok(DaemonSocketPublishLock { _file: file })
    }

    fn refuse_non_socket_or_live_existing(&self) -> Result<(), DaemonStartError> {
        // Refuse to clobber a non-socket file already occupying the
        // canonical path, but do NOT pre-`remove_file` it. The former
        // stat -> remove_file -> bind sequence had two TOCTOU windows: an
        // attacker with write access to the parent directory could swap
        // the socket for a regular file between the `is_socket()` check
        // and the `remove_file` (falsifying the daemon's "this is my
        // stale socket" belief), or recreate the path between
        // `remove_file` and `bind`. We instead bind a per-attempt temp
        // path and `rename(2)` it onto the canonical name atomically
        // (below); `rename` replaces any existing socket cleanly with no
        // unlink step, collapsing both windows into one operation. The
        // parent directory is per-UID 0o700 (bd-3j0td), so no other UID
        // can race us inside it. Sentinel: bd-3ik2d atomic-rename.
        match fs::symlink_metadata(&self.socket_path) {
            Ok(metadata) => {
                if !metadata.file_type().is_socket() {
                    return Err(DaemonStartError::SocketPathOccupied {
                        path: self.socket_path.clone(),
                    });
                }
                self.refuse_live_existing_socket()?;
                // A dead socket from a prior daemon: the `rename` below
                // atomically replaces it, so there is nothing to unlink.
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(DaemonStartError::Bind {
                    path: self.socket_path.clone(),
                    source,
                });
            }
        }
        Ok(())
    }

    fn bind_secured_temp_listener(
        &self,
    ) -> Result<(UnixListener, DaemonSocketIdentity), DaemonStartError> {
        // Bind a per-attempt temporary path inside the same (per-UID
        // 0o700) parent directory, tighten its mode to 0o600 BEFORE it is
        // ever visible at the canonical name, then `rename(2)` it into
        // place. Because the chmod happens on the temp path, the canonical
        // path never exists in a world-connectable (0o755) state for even
        // an instant — a strict improvement over chmod-after-bind. The
        // temp name carries a UUID v7 so concurrent and post-crash binds
        // do not reuse a predictable pathname, and each `rename` is a clean
        // atomic publish. Sentinel: bd-3ik2d atomic-rename.
        let tmp_path = self.temp_bind_path();
        self.bind_secured_temp_listener_at(&tmp_path)
    }

    fn bind_secured_temp_listener_at(
        &self,
        tmp_path: &Path,
    ) -> Result<(UnixListener, DaemonSocketIdentity), DaemonStartError> {
        // Never unlink an unexpected pre-existing temp path. The randomized
        // UUID makes a collision vanishingly unlikely, while bind(2)'s
        // create-only behavior turns either a crash remnant or a planted
        // path into an explicit refusal instead of deleting somebody else's
        // file under a daemon-controlled name.

        let listener = UnixListener::bind(tmp_path).map_err(|source| DaemonStartError::Bind {
            path: self.socket_path.clone(),
            source,
        })?;
        // A socket descriptor's inode can differ from its filesystem inode.
        // Capture the freshly bound pathname before publication instead of
        // learning ownership from the replaceable public name at shutdown.
        let identity = fs::symlink_metadata(tmp_path)
            .map(|metadata| DaemonSocketIdentity::from_metadata(&metadata))
            .map_err(|source| DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source,
            })?;

        // Tighten the temp socket to mode 0o600 before it is published.
        // `UnixListener::bind` honours the process umask (typically 0o022
        // -> mode 0o755): world-connectable on every Unix host. Without
        // this chmod, any local UID could `connect(2)` and reach the
        // dispatch table — the attack surface documented in bd-3j0td. The
        // chmod failure is surfaced (not swallowed) so an operator on a
        // filesystem that rejects `chmod` sees the bind step error rather
        // than a silently world-open socket. Sentinel: bd-3j0td chmod-0600.
        if let Err(source) = fs::set_permissions(tmp_path, fs::Permissions::from_mode(0o600)) {
            // The temp socket is bound but world-open at this instant;
            // remove it before returning so a half-secured artifact does
            // not linger under the temp name.
            let _ = Self::remove_owned_socket_path(tmp_path, identity);
            return Err(DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source,
            });
        }

        // Atomically publish the secured socket at the canonical path.
        // `rename(2)` is atomic and replaces a stale socket left by a
        // prior daemon in a single step.
        if let Err(source) = fs::rename(tmp_path, &self.socket_path) {
            // Publish failed (e.g. cross-device move, or the parent dir
            // was removed underneath us). Drop the temp socket so it does
            // not linger, then surface the failure.
            let _ = Self::remove_owned_socket_path(tmp_path, identity);
            return Err(DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source,
            });
        }

        Ok((listener, identity))
    }

    fn remove_owned_socket_file(&self, identity: DaemonSocketIdentity) -> io::Result<()> {
        Self::remove_owned_socket_path(&self.socket_path, identity)
    }

    fn remove_owned_socket_path(path: &Path, identity: DaemonSocketIdentity) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                if !metadata.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "refusing to remove non-socket daemon path {}",
                            path.display()
                        ),
                    ));
                }
                let euid = current_euid();
                if metadata.uid() != euid {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!(
                            "refusing to remove daemon socket {} owned by uid {}, current uid {euid}",
                            path.display(),
                            metadata.uid()
                        ),
                    ));
                }
                if DaemonSocketIdentity::from_metadata(&metadata) != identity {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!(
                            "refusing to remove replacement daemon socket {}",
                            path.display()
                        ),
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }

        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Construct a per-attempt temporary socket path next to `socket_path`,
    /// of the form `<socket>.tmp.<uuid-v7>`. UUID v7 combines process-local
    /// monotonicity with random bits, keeping concurrent and post-crash
    /// attempts distinct without ever deleting a colliding path.
    /// Sentinel: bd-3ik2d atomic-rename.
    fn temp_bind_path(&self) -> PathBuf {
        let suffix = format!(".tmp.{}", uuid::Uuid::now_v7().simple());
        let mut file_name = self
            .socket_path
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_default();
        file_name.push(&suffix);
        let mut tmp_path = self.socket_path.clone();
        tmp_path.set_file_name(file_name);
        tmp_path
    }

    fn socket_publish_lock_path(&self) -> PathBuf {
        let mut file_name = self
            .socket_path
            .file_name()
            .map(|name| name.to_os_string())
            .unwrap_or_else(|| std::ffi::OsString::from("daemon.sock"));
        file_name.push(".start.lock");
        let mut lock_path = self.socket_path.clone();
        lock_path.set_file_name(file_name);
        lock_path
    }

    fn validate_socket_parent(parent: &Path) -> Result<(), DaemonStartError> {
        let metadata =
            fs::symlink_metadata(parent).map_err(|source| DaemonStartError::SocketDirCreate {
                path: parent.to_path_buf(),
                source,
            })?;
        if !metadata.file_type().is_dir() {
            return Err(DaemonStartError::InsecureSocketParent {
                path: parent.to_path_buf(),
                reason: "parent is not a real directory".to_owned(),
            });
        }

        let euid = current_euid();
        if metadata.uid() != euid {
            return Err(DaemonStartError::InsecureSocketParent {
                path: parent.to_path_buf(),
                reason: format!(
                    "parent is owned by uid {}, not current uid {euid}",
                    metadata.uid()
                ),
            });
        }

        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(DaemonStartError::InsecureSocketParent {
                path: parent.to_path_buf(),
                reason: format!(
                    "parent mode 0o{mode:o} grants group or other access; expected 0o700 or stricter"
                ),
            });
        }

        Ok(())
    }

    fn validate_socket_ancestor_chain(parent: &Path) -> Result<(), DaemonStartError> {
        let euid = current_euid();
        let mut ancestors = parent.ancestors().collect::<Vec<_>>();
        ancestors.reverse();

        for ancestor in ancestors {
            let metadata = fs::symlink_metadata(ancestor).map_err(|source| {
                DaemonStartError::SocketDirCreate {
                    path: ancestor.to_path_buf(),
                    source,
                }
            })?;
            if metadata.file_type().is_symlink() {
                // System-owned compatibility links such as macOS `/var` ->
                // `/private/var` are stable because their containing parent
                // is checked earlier in this root-to-leaf walk. A link owned
                // by an unrelated uid is not a trustworthy socket ancestor.
                if !matches!(metadata.uid(), 0) && metadata.uid() != euid {
                    return Err(DaemonStartError::InsecureSocketParent {
                        path: ancestor.to_path_buf(),
                        reason: format!(
                            "ancestor symlink is owned by uid {}, not root or current uid {euid}",
                            metadata.uid()
                        ),
                    });
                }
                continue;
            }
            if !metadata.file_type().is_dir() {
                return Err(DaemonStartError::InsecureSocketParent {
                    path: ancestor.to_path_buf(),
                    reason: "ancestor is not a directory or trusted symlink".to_owned(),
                });
            }

            let mode = metadata.permissions().mode();
            let writable_by_other_principals = mode & 0o022 != 0;
            let sticky = mode & 0o1000 != 0;
            if writable_by_other_principals && !sticky {
                return Err(DaemonStartError::InsecureSocketParent {
                    path: ancestor.to_path_buf(),
                    reason: format!(
                        "ancestor mode 0o{:o} permits non-owner rename without sticky protection",
                        mode & 0o7777
                    ),
                });
            }
        }

        Ok(())
    }

    fn open_daemon_socket_lock_file(path: &Path) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        Self::configure_daemon_socket_lock_options(&mut options);
        options.open(path)
    }

    fn configure_daemon_socket_lock_options(options: &mut OpenOptions) {
        use std::os::unix::fs::OpenOptionsExt;

        options
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }

    fn refuse_live_existing_socket(&self) -> Result<(), DaemonStartError> {
        match connect_client_before(
            &self.socket_path,
            Instant::now() + DAEMON_SOCKET_PROBE_TIMEOUT,
        ) {
            Ok(_) => Err(DaemonStartError::AlreadyRunning {
                path: self.socket_path.clone(),
            }),
            Err(ClientError::Connect(source))
                if source.kind() == io::ErrorKind::ConnectionRefused =>
            {
                Ok(())
            }
            Err(ClientError::DeadlineExceeded) => Err(DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source: io::Error::new(
                    io::ErrorKind::TimedOut,
                    "existing daemon socket did not accept a bounded probe; refusing to replace it",
                ),
            }),
            Err(ClientError::Connect(source) | ClientError::Io(source)) => {
                Err(DaemonStartError::Bind {
                    path: self.socket_path.clone(),
                    source,
                })
            }
            Err(error) => Err(DaemonStartError::Bind {
                path: self.socket_path.clone(),
                source: io::Error::other(error),
            }),
        }
    }
}

/// Bind a UDS at `socket_path` and spawn the accept loop. Returns a
/// handle the caller can use to query the bound path and to signal
/// shutdown. The accept loop runs until [`DaemonServerHandle::shutdown`]
/// is called or the handle is dropped.
///
/// The function refuses to overwrite a non-socket file at
/// `socket_path`; the operator must remove a stale path explicitly so
/// the daemon never silently truncates a regular file someone
/// accidentally pointed it at.
pub fn start_server(
    socket_path: impl Into<PathBuf>,
) -> Result<DaemonServerHandle, DaemonStartError> {
    start_server_with_dispatch_policy(
        socket_path,
        DaemonDispatchPolicy::default(),
        daemon_warm_enabled(),
    )
}

/// Bind a UDS at `socket_path` for a daemon scoped to `workspace_id`.
/// Workspace-bound methods (currently `ee.daemon.context`) must carry
/// the same workspace id in their request envelope or dispatch refuses
/// them with `daemon_method_unauthorized`.
pub fn start_server_for_workspace(
    socket_path: impl Into<PathBuf>,
    workspace_id: impl Into<String>,
) -> Result<DaemonServerHandle, DaemonStartError> {
    start_server_with_dispatch_policy(
        socket_path,
        DaemonDispatchPolicy::for_workspace(workspace_id),
        daemon_warm_enabled(),
    )
}

fn start_server_with_dispatch_policy(
    socket_path: impl Into<PathBuf>,
    mut dispatch_policy: DaemonDispatchPolicy,
    warm_enabled: bool,
) -> Result<DaemonServerHandle, DaemonStartError> {
    // A cloned policy is a configuration template, not a shared server
    // lifetime. Initialize before the accept loop can advertise capabilities.
    let should_warm = warm_enabled && dispatch_policy.bound_workspace_id.is_some();
    dispatch_policy.search_warm_state = Arc::new(AtomicU8::new(if should_warm {
        warm_posture::WARMING
    } else {
        warm_posture::COLD
    }));
    dispatch_policy.read_pools = Arc::new(DaemonReadPools::default());
    if let Some(workspace) = dispatch_policy.bound_workspace_id.as_deref() {
        dispatch_policy
            .read_pools
            .retain(&Path::new(workspace).join(".ee/ee.db"));
    }
    let broker = SocketBroker::new(socket_path);
    let (listener, socket_identity, publish_lock) = broker.publish_listener()?;
    let socket_publish_lock = Arc::new(publish_lock);
    dispatch_policy._socket_publish_lock = Some(Arc::clone(&socket_publish_lock));
    let socket_path = broker.socket_path().to_path_buf();
    let (listener, accept_wakeup) =
        DaemonListener::new(listener).map_err(|source| DaemonStartError::Bind {
            path: socket_path.clone(),
            source,
        })?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_in_thread = Arc::clone(&shutdown);
    let listener_path_in_thread = socket_path.clone();
    let pool = InflightPool::new(configured_max_inflight());
    let pool_in_thread = Arc::clone(&pool);
    // A cloned policy is configuration, not ownership of another daemon's
    // observations, shutdown flag or speculative single-flight slot.
    dispatch_policy.cass_prefetch = Arc::new(Mutex::new(CassPrefetchCoordinator::new()));
    dispatch_policy.adaptive_scheduler = Arc::new(DaemonAdaptiveScheduler::default());
    // bd-16pwc.7: the worker settles its completed batch with THIS daemon's
    // coordinator, so it holds the same handle the request path locks rather
    // than a second one that could never be read.
    let coordinator_for_worker = Arc::clone(&dispatch_policy.cass_prefetch);
    dispatch_policy.cass_prefetch_worker = should_warm.then(|| {
        CassPrefetchWorker::new(
            Arc::clone(&shutdown),
            Arc::clone(&pool),
            coordinator_for_worker,
        )
    });

    let request_runtime =
        Arc::new(
            crate::core::build_cli_runtime().map_err(|error| DaemonStartError::Bind {
                path: socket_path.clone(),
                source: io::Error::other(format!(
                    "failed to build daemon request runtime: {error}"
                )),
            })?,
        );
    dispatch_policy.request_runtime = Some(DaemonRequestRuntime(Arc::clone(&request_runtime)));

    // Host the long-lived write-owner actor when bound to a workspace (Inc 2,
    // bd-wx6ou.3): a current_thread asupersync runtime drives the actor task;
    // a `DaemonWriteRouter` (shared runtime + handle clone) is stashed in the
    // dispatch policy so `dispatch_write` routes through it. The accept and
    // connection paths already carry `Arc<DaemonDispatchPolicy>`, so no extra
    // parameter threading is needed.
    let (write_runtime, write_handle, write_owner_task) =
        if dispatch_policy.bound_workspace_id.is_some() {
            let runtime = Arc::new(crate::core::build_cli_runtime().map_err(|error| {
                DaemonStartError::Bind {
                    path: socket_path.clone(),
                    source: io::Error::other(format!(
                        "failed to build daemon write runtime: {error}"
                    )),
                }
            })?);
            let (owner, write_handle) = crate::core::write_owner::WriteOwner::new(
                crate::core::write_owner::DEFAULT_CHANNEL_CAPACITY,
            );
            let actor_socket_publish_lock = Arc::clone(&socket_publish_lock);
            let owner_task = runtime
                .handle()
                .try_spawn(async move {
                    let _socket_publish_lock = actor_socket_publish_lock;
                    let Some(cx) = asupersync::Cx::current() else {
                        return;
                    };
                    // Inc 3/5: enable group-commit so the actor accumulates a
                    // batch; transaction-coalescible daemon journal/outcome ops
                    // share one DB transaction boundary, while remember ops
                    // (which open their own connection) stay per-op.
                    let write_config = crate::core::write_owner::WriteHotPathConfig {
                        enabled: true,
                        group_commit_max_rows: 64,
                        group_commit_max_us: 1_000,
                        ..crate::core::write_owner::WriteHotPathConfig::default()
                    };
                    let _ = owner
                        .run_group_commit(&cx, write_config, execute_daemon_write_batch)
                        .await;
                })
                .map_err(|error| DaemonStartError::Bind {
                    path: socket_path.clone(),
                    source: io::Error::other(format!(
                        "failed to spawn daemon write actor: {error}"
                    )),
                })?;
            dispatch_policy.write_router = Some(DaemonWriteRouter {
                runtime: Arc::clone(&runtime),
                handle: write_handle.clone(),
            });
            (Some(runtime), Some(write_handle), Some(owner_task))
        } else {
            (None, None, None)
        };

    let dispatch_policy = Arc::new(dispatch_policy);
    let dispatch_policy_in_thread = Arc::clone(&dispatch_policy);
    let (accept_ready_tx, accept_ready_rx) = mpsc::channel();

    let accept_thread = thread::Builder::new()
        .name("ee-daemon-accept".to_owned())
        .spawn(move || {
            let _ = accept_ready_tx.send(());
            run_accept_loop(
                listener,
                listener_path_in_thread,
                shutdown_in_thread,
                pool_in_thread,
                dispatch_policy_in_thread,
            );
        })
        .map_err(|source| DaemonStartError::Bind {
            path: socket_path.clone(),
            source,
        })?;
    if let Err(source) = accept_ready_rx.recv() {
        let _ = accept_thread.join();
        return Err(DaemonStartError::Bind {
            path: socket_path,
            source: io::Error::other(format!(
                "daemon accept thread did not report readiness: {source}"
            )),
        });
    }

    // Spawn the background steward scheduler when the daemon is bound to a
    // workspace (bd-2ohzq). Uses the same `shutdown` signal as the accept
    // loop so a single `DaemonServerHandle::shutdown()` call stops both.
    let scheduler_thread = dispatch_policy
        .bound_workspace_id
        .as_deref()
        .and_then(|workspace| {
            let scheduler_shutdown = Arc::clone(&shutdown);
            let scheduler_socket_publish_lock = Arc::clone(&socket_publish_lock);
            let workspace = workspace.to_owned();
            let (done_tx, done_rx) = mpsc::channel();
            let join = thread::Builder::new()
                .name("ee-daemon-steward".to_owned())
                .spawn(move || {
                    let _socket_publish_lock = scheduler_socket_publish_lock;
                    let exit = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        crate::steward::run_daemon_background_scheduler(
                            &workspace,
                            scheduler_shutdown,
                        );
                    })) {
                        Ok(()) => SchedulerThreadExit::Returned,
                        Err(_) => SchedulerThreadExit::Panicked,
                    };
                    let _ = done_tx.send(exit);
                })
                .ok()?;
            Some(SchedulerThreadHandle { join, done_rx })
        });

    // GH #37: warm the search stack once, at startup, for a workspace-bound
    // daemon. Without this the daemon stays cold until the first client
    // request, so the first `--use-daemon` search blows the client's bounded
    // deadline, falls back, and pays the whole model load in-process while the
    // daemon loads it too. `bound_workspace_id` is the canonical workspace
    // path (see `DaemonSearchParams::into_search_parts`).
    let warm_thread = dispatch_policy
        .bound_workspace_id
        .as_deref()
        .filter(|_| should_warm)
        .and_then(|workspace| {
            spawn_search_warm_thread(
                PathBuf::from(workspace),
                &shutdown,
                Arc::clone(&dispatch_policy.search_warm_state),
                Some(Arc::clone(&request_runtime)),
            )
        });

    Ok(DaemonServerHandle {
        socket_path,
        socket_identity: Some(socket_identity),
        socket_publish_lock: Some(socket_publish_lock),
        shutdown,
        search_warm_state: Arc::clone(&dispatch_policy.search_warm_state),
        read_pools: Arc::clone(&dispatch_policy.read_pools),
        pool,
        accept_thread: Some(accept_thread),
        accept_wakeup: Some(accept_wakeup),
        scheduler_thread,
        warm_thread,
        shutdown_done: AtomicBool::new(false),
        workers_drained: AtomicBool::new(false),
        write_handle,
        write_owner_task,
        write_runtime,
        write_owner_drain: None,
    })
}

/// Whether startup warm-up is enabled (`EE_DAEMON_WARM`, default on).
fn daemon_warm_enabled() -> bool {
    daemon_warm_enabled_from_env_value(env_registry::read(EnvVar::DaemonWarm).as_deref())
}

/// Pure policy seam for [`daemon_warm_enabled`], so the opt-out is testable
/// without mutating process environment from a parallel test.
fn daemon_warm_enabled_from_env_value(value: Option<&str>) -> bool {
    !value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    })
}

/// Canonical warm-up: run one bounded search through the very same path
/// `ee.daemon.search` uses, so every process-global cache the hot path depends
/// on (embedder stack, tokenizer, embedding matrix, index reader, read pool) is
/// resident before the first client request arrives.
///
/// Deliberately reuses the served search path rather than reaching into the
/// embedder internals: warming a *different* path than the one being served is
/// how warm-ups silently stop warming anything.
///
/// bd-l8dn0. It uses the unaudited entry point, which is the same path with the
/// retrieval audit write withheld. Every cache named above is still warmed by
/// exactly the served code path -- an audit row is not a cache. Recording here
/// would mark whatever `DAEMON_WARM_QUERY` happens to match as retrieved on
/// every daemon start, refreshing it forever and suppressing the
/// `never_retrieved` debt ADR 0071 exists to surface. Nobody read that memory;
/// a warm-up is not a retrieval.
fn warm_daemon_search_stack(
    workspace_path: &Path,
    runtime: Option<&asupersync::runtime::Runtime>,
) -> Result<(), crate::core::search::SearchError> {
    let options = SearchOptions {
        workspace_path: workspace_path.to_path_buf(),
        database_path: None,
        index_dir: None,
        query: DAEMON_WARM_QUERY.to_owned(),
        limit: 1,
        speed: SpeedMode::default(),
        explain: false,
        as_of: None,
        include_tombstoned: false,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: None,
        dedup_mode: SearchDedupMode::default(),
        source_mode: SearchSourceMode::default(),
        strict_source_mode: false,
        memory_scope: MemoryScope::default(),
        no_global: false,
        strict_scope: false,
    };
    run_search_unaudited_with_runtime(&options, runtime).map(|_| ())
}

/// Spawn the startup warm-up thread for a workspace-bound daemon.
///
/// Returns `None` when the thread cannot be spawned. A cold daemon still
/// serves correctly; callers decide whether startup warming is enabled.
fn spawn_search_warm_thread(
    workspace_path: PathBuf,
    shutdown: &Arc<AtomicBool>,
    warm_state: Arc<AtomicU8>,
    runtime: Option<Arc<asupersync::runtime::Runtime>>,
) -> Option<JoinHandle<()>> {
    let shutdown = Arc::clone(shutdown);
    warm_state.store(warm_posture::WARMING, Ordering::Release);
    let worker_warm_state = Arc::clone(&warm_state);
    let spawned = thread::Builder::new()
        .name("ee-daemon-warm".to_owned())
        .spawn(move || {
            if shutdown.load(Ordering::SeqCst) {
                worker_warm_state.store(warm_posture::COLD, Ordering::Release);
                return;
            }
            let started = Instant::now();
            // A panic in the warm path must not take the daemon down: it is a
            // pure optimisation, and the accept loop is already serving.
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                warm_daemon_search_stack(&workspace_path, runtime.as_deref())
            }));
            match outcome {
                Ok(Ok(())) => {
                    worker_warm_state.store(warm_posture::READY, Ordering::Release);
                    tracing::info!(
                        target: "ee::daemon::warm",
                        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        "daemon search stack warmed"
                    );
                }
                Ok(Err(error)) => {
                    worker_warm_state.store(warm_posture::FAILED, Ordering::Release);
                    tracing::warn!(
                        target: "ee::daemon::warm",
                        error = %error,
                        "daemon search warm-up failed; daemon still serves from a cold cache"
                    );
                }
                Err(_) => {
                    worker_warm_state.store(warm_posture::FAILED, Ordering::Release);
                    tracing::warn!(
                        target: "ee::daemon::warm",
                        "daemon search warm-up panicked; daemon still serves from a cold cache"
                    );
                }
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(_) => {
            warm_state.store(warm_posture::COLD, Ordering::Release);
            None
        }
    }
}

trait ConnectionWorkerSpawner {
    fn spawn_connection_worker(
        &self,
        stream: UnixStream,
        shutdown: Arc<AtomicBool>,
        dispatch_policy: Arc<DaemonDispatchPolicy>,
        metrics: Arc<dyn super::metrics::DaemonMetricsCollector>,
        permit: InflightPermit,
    ) -> io::Result<JoinHandle<()>>;
}

#[derive(Clone, Copy)]
struct ThreadConnectionWorkerSpawner;

impl ConnectionWorkerSpawner for ThreadConnectionWorkerSpawner {
    fn spawn_connection_worker(
        &self,
        stream: UnixStream,
        shutdown: Arc<AtomicBool>,
        dispatch_policy: Arc<DaemonDispatchPolicy>,
        metrics: Arc<dyn super::metrics::DaemonMetricsCollector>,
        permit: InflightPermit,
    ) -> io::Result<JoinHandle<()>> {
        thread::Builder::new()
            .name("ee-daemon-conn".to_owned())
            .spawn(move || {
                let mut permit = permit;
                // Resident ownership lasts for the entire connection, even
                // while context admission releases its foreground capacity.
                handle_connection(
                    stream,
                    shutdown,
                    dispatch_policy,
                    metrics,
                    Some(&mut permit),
                );
                drop(permit);
            })
    }
}

/// A descriptor-owned shutdown path, independent of the published pathname.
struct DaemonListener {
    listener: UnixListener,
    shutdown: UnixStream,
}

impl DaemonListener {
    fn new(listener: UnixListener) -> io::Result<(Self, UnixStream)> {
        listener.set_nonblocking(true)?;
        let (shutdown, wakeup) = UnixStream::pair()?;
        Ok((Self { listener, shutdown }, wakeup))
    }

    fn accept(&self) -> Option<io::Result<UnixStream>> {
        use rustix::event::{PollFd, PollFlags, poll};

        loop {
            let mut descriptors = [
                PollFd::new(&self.listener, PollFlags::IN),
                PollFd::new(&self.shutdown, PollFlags::IN),
            ];
            match poll(&mut descriptors, None) {
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Some(Err(error.into())),
                Ok(_) => {}
            }
            let shutting_down = !descriptors[1].revents().is_empty();
            if descriptors[0].revents().contains(PollFlags::NVAL) {
                return Some(Err(rustix::io::Errno::BADF.into()));
            }
            match self.listener.accept() {
                // Preserve the existing bounded refusal for one already
                // queued peer when listener and shutdown are both ready.
                // This accept is nonblocking: an idle listener still exits
                // immediately, and the shutdown branch in the accept loop
                // replies once and stops without draining the backlog.
                Err(error) if shutting_down && error.kind() == io::ErrorKind::WouldBlock => {
                    return None;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Some(Err(error)),
                Ok((stream, _)) => {
                    // Accepted descriptors inherit nonblocking mode on some
                    // Unix platforms. Connection workers retain their existing
                    // blocking I/O plus explicit read/write timeout contract.
                    if let Err(error) = stream.set_nonblocking(false) {
                        return Some(Err(error));
                    }
                    return Some(Ok(stream));
                }
            }
        }
    }
}

fn run_accept_loop(
    listener: DaemonListener,
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    pool: Arc<InflightPool>,
    dispatch_policy: Arc<DaemonDispatchPolicy>,
) {
    let metrics: Arc<dyn super::metrics::DaemonMetricsCollector> =
        Arc::new(super::metrics::NoopMetricsCollector);
    run_accept_loop_with_spawner(
        listener,
        socket_path,
        shutdown,
        pool,
        dispatch_policy,
        metrics,
        ThreadConnectionWorkerSpawner,
    );
}

fn run_accept_loop_with_spawner<S>(
    listener: DaemonListener,
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    pool: Arc<InflightPool>,
    dispatch_policy: Arc<DaemonDispatchPolicy>,
    metrics: Arc<dyn super::metrics::DaemonMetricsCollector>,
    spawner: S,
) where
    S: ConnectionWorkerSpawner,
{
    while let Some(incoming) = listener.accept() {
        if shutdown.load(Ordering::SeqCst) {
            // We've been signalled to stop, but `incoming` may still be
            // a freshly accepted connection: a legitimate client can race
            // in between the shutdown signal and listener teardown.
            // Hand that peer a framed `daemon_shutting_down`
            // envelope before we stop, rather than dropping the stream
            // and leaving the client to interpret a bare connection
            // reset.
            // bd-36dp2.
            if let Ok(mut stream) = incoming {
                write_shutting_down_response(&mut stream);
            }
            break;
        }
        match incoming {
            Ok(stream) => {
                if let Some(permit) = pool.try_acquire() {
                    match stream.try_clone() {
                        Ok(worker_stream) => {
                            let worker_shutdown = Arc::clone(&shutdown);
                            let worker_policy = Arc::clone(&dispatch_policy);
                            let worker_metrics = Arc::clone(&metrics);
                            let spawn_result = spawner.spawn_connection_worker(
                                worker_stream,
                                worker_shutdown,
                                worker_policy,
                                worker_metrics,
                                permit,
                            );
                            if let Err(error) = spawn_result {
                                // Thread spawn itself failed (resource
                                // exhaustion). The failed closure drops the
                                // permit immediately; keep the original stream
                                // available so the client still receives the
                                // bounded-pool refusal envelope.
                                metrics.record_worker_spawn_failure(error.kind());
                                let mut rejected = stream;
                                write_overloaded_response(&mut rejected);
                            }
                        }
                        Err(error) => {
                            // Duplicating the stream failed before the worker
                            // owned a descriptor. Release the permit and refuse
                            // the client with the same overloaded envelope; the
                            // daemon is unable to service this connection.
                            metrics.record_stream_clone_failure(error.kind());
                            drop(permit);
                            let mut rejected = stream;
                            write_overloaded_response(&mut rejected);
                        }
                    }
                } else {
                    // Pool saturated — refuse the connection with a
                    // framed daemon_overloaded response and close.
                    // Queueing was rejected as a fix because every
                    // queued connection still holds a UDS file
                    // descriptor and a per-peer 30s read timeout
                    // budget; backpressure must propagate to the
                    // client immediately so it can fall back to
                    // in-process execution.
                    let mut rejected = stream;
                    write_overloaded_response(&mut rejected);
                }
            }
            Err(error) => {
                // Accept errors that are not transient bring down the
                // accept loop; the next `start_server` call after the
                // operator fixes the cause will bind fresh.
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                trace_daemon_accept_loop_terminated(&socket_path, &error);
                metrics.record_accept_loop_terminated(error.kind());
                break;
            }
        }
    }
}

/// Write a framed `daemon_overloaded` response on a connection that
/// was accepted but for which no worker slot is available, then close.
/// The response uses the canonical envelope shape so consumers parse
/// it through the same `read_response` path as any other daemon
/// reply; we do not yet know the client's `request_id` (we never
/// read the request frame), so it is set to `"<overloaded>"`. The
/// caller's `agent_id` is likewise unknown at this refusal point.
fn write_overloaded_response(stream: &mut UnixStream) {
    // Use a tight write timeout so a dead client cannot block the
    // accept loop. The accept loop is single-threaded; a slow client
    // here would amplify the very DoS the bounded pool defends
    // against.
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let response = DaemonResponse::err(
        "<overloaded>",
        "<unknown>",
        None,
        DAEMON_OVERLOADED_CODE,
        "daemon worker pool saturated; retry after existing connections drain or fall back \
         to the in-process CLI path.",
    )
    .with_degraded(DAEMON_OVERLOADED_CODE);
    let _ = write_response(stream, &response);
}

/// Write a framed `daemon_shutting_down` response on a connection that
/// was accepted after the shutdown latch flipped, then let the caller
/// drop it. Mirrors [`write_overloaded_response`]: a tight write
/// timeout keeps a dead peer from stalling the (single-threaded) accept
/// loop on its way out, and we never learned the client's `request_id`
/// or `agent_id` (we never read a request frame), so they are set to
/// sentinels.
/// bd-36dp2.
fn write_shutting_down_response(stream: &mut UnixStream) {
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let response = daemon_shutting_down_response("<shutdown>", "<unknown>", None);
    let _ = write_response(stream, &response);
}

fn daemon_shutting_down_response(
    request_id: impl Into<String>,
    agent_id: impl Into<String>,
    workspace_id: Option<String>,
) -> DaemonResponse {
    DaemonResponse::err(
        request_id,
        agent_id,
        workspace_id,
        super::DAEMON_SHUTTING_DOWN_CODE,
        "daemon is shutting down and is no longer accepting connections; retry against a \
         fresh daemon or fall back to the in-process CLI path.",
    )
    .with_degraded(super::DAEMON_SHUTTING_DOWN_CODE)
}

/// Wall-clock milliseconds since `started`, saturating at `u64::MAX`
/// per the tracing-field convention
/// (docs/observability/tracing_field_convention.md).
fn elapsed_ms_since(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Classify a dispatch [`DaemonResponse`] into the observability tuple
/// bd-qwlzu records: the outcome code (`"ok"` or the wire error code)
/// plus the `schema_mismatch` / `unknown_method` protocol-shape booleans
/// the audit stream branches on. Pure so the per-method attribution
/// mapping is unit-testable without a live socket. The `result` /
/// `params` payload is deliberately NOT inspected — payload redaction is
/// bd-3uev6's surface; this reads only the stable error code.
#[must_use]
fn classify_dispatch_response(response: &DaemonResponse) -> (&str, bool, bool) {
    match response.error.as_ref() {
        None => ("ok", false, false),
        Some(error) => (
            error.code.as_str(),
            error.code == DAEMON_REQUEST_SCHEMA_MISMATCH_CODE,
            error.code == DAEMON_UNKNOWN_METHOD_CODE,
        ),
    }
}

/// Stable, leak-free category for a frame read failure. Returns a fixed
/// discriminant string rather than the error `Display` so a decode
/// failure can be recorded in the audit stream WITHOUT echoing any
/// attacker-controlled frame bytes into the log (orthogonal to the
/// wire-side reflection tracked by bd-3uev6).
#[must_use]
fn frame_error_kind(error: &FrameReadError) -> &'static str {
    match error {
        FrameReadError::Eof => "eof",
        FrameReadError::TooLarge { .. } => "too_large",
        FrameReadError::Truncated { .. } => "truncated",
        FrameReadError::Io(_) => "io",
        FrameReadError::Decode(_) => "decode",
    }
}

#[must_use]
fn frame_error_closes_without_response(error: &FrameReadError) -> bool {
    match error {
        FrameReadError::Eof | FrameReadError::Truncated { .. } => true,
        FrameReadError::Io(source) => matches!(
            source.kind(),
            io::ErrorKind::TimedOut
                | io::ErrorKind::WouldBlock
                | io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::BrokenPipe
        ),
        FrameReadError::TooLarge { .. } | FrameReadError::Decode(_) => false,
    }
}

/// Emit one structured `ee.daemon.rpc` tracing event for a completed
/// dispatch (bd-qwlzu). Fields follow the canonical tracing-field
/// convention (workspace_id / request_id / bead_id / surface / phase /
/// elapsed_ms / degraded_codes) plus daemon-specific `method` + `peer_uid`
/// attribution and the `schema_mismatch` / `unknown_method` booleans.
/// This is the per-RPC audit trail the daemon dispatch path previously
/// lacked entirely.
fn trace_daemon_rpc_dispatch(
    request_id: &str,
    method: &str,
    peer: u32,
    elapsed_ms: u64,
    code: &str,
    degraded_codes: &[&str],
    schema_mismatch: bool,
    unknown_method: bool,
) {
    tracing::info!(
        workspace_id = "daemon-rpc",
        request_id,
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("bd-qwlzu"),
        surface = "daemon_rpc",
        phase = "dispatch",
        elapsed_ms,
        method,
        peer_uid = peer,
        code,
        degraded_codes = ?degraded_codes,
        schema_mismatch,
        unknown_method,
        "ee.daemon.rpc dispatch outcome"
    );
}

/// Emit a `warn`-level `ee.daemon.rpc` event for a peer-credential
/// refusal (bd-qwlzu × bd-3j0td). The `SO_PEERCRED` / `getpeereid` gate
/// writes a refusal envelope on the wire but, before this, left no
/// server-side record — cross-UID probing was invisible to operators.
/// `peer` is `-1` when the credential lookup itself failed (the UID
/// could not be verified).
fn trace_daemon_rpc_unauthorized(peer: i64, elapsed_ms: u64, reason: &str) {
    let degraded = [DAEMON_PEER_UNAUTHORIZED_CODE];
    tracing::warn!(
        workspace_id = "daemon-rpc",
        request_id = "<unauthorized>",
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("bd-qwlzu"),
        surface = "daemon_rpc",
        phase = "dependency_check",
        elapsed_ms,
        method = "<unauthenticated>",
        peer_uid = peer,
        code = DAEMON_PEER_UNAUTHORIZED_CODE,
        degraded_codes = ?degraded,
        reason,
        "ee.daemon.rpc peer authorization refused"
    );
}

/// Emit a `warn`-level `ee.daemon.rpc` event for a frame that failed to
/// decode (bd-qwlzu). Carries only the stable `frame_error_kind`
/// category — never the raw bytes — so the audit stream cannot itself
/// become the leak channel bd-3uev6 warns about.
fn trace_daemon_rpc_decode_failure(peer: u32, elapsed_ms: u64, kind: &str) {
    let degraded = [DAEMON_REQUEST_DECODE_FAILED_CODE];
    tracing::warn!(
        workspace_id = "daemon-rpc",
        request_id = "<undecoded>",
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("bd-qwlzu"),
        surface = "daemon_rpc",
        phase = "input",
        elapsed_ms,
        method = "<undecoded>",
        peer_uid = peer,
        code = DAEMON_REQUEST_DECODE_FAILED_CODE,
        degraded_codes = ?degraded,
        frame_error_kind = kind,
        "ee.daemon.rpc request decode failed"
    );
}

fn trace_daemon_accept_loop_terminated(socket_path: &Path, error: &io::Error) {
    let io_error_kind = io_error_kind_label(error.kind());
    tracing::warn!(
        workspace_id = "daemon-rpc",
        request_id = "<accept-loop>",
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("bd-n0o5m"),
        surface = "daemon_rpc",
        phase = "accept_loop",
        event = "ee.daemon.accept_loop_terminated",
        socket_path = %socket_path.display(),
        io_error_kind,
        "ee.daemon.accept_loop_terminated"
    );
}

fn io_error_kind_label(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::ConnectionRefused => "connection_refused",
        io::ErrorKind::ConnectionReset => "connection_reset",
        io::ErrorKind::ConnectionAborted => "connection_aborted",
        io::ErrorKind::NotConnected => "not_connected",
        io::ErrorKind::AddrInUse => "addr_in_use",
        io::ErrorKind::AddrNotAvailable => "addr_not_available",
        io::ErrorKind::BrokenPipe => "broken_pipe",
        io::ErrorKind::AlreadyExists => "already_exists",
        io::ErrorKind::WouldBlock => "would_block",
        io::ErrorKind::InvalidInput => "invalid_input",
        io::ErrorKind::InvalidData => "invalid_data",
        io::ErrorKind::TimedOut => "timed_out",
        io::ErrorKind::WriteZero => "write_zero",
        io::ErrorKind::Interrupted => "interrupted",
        io::ErrorKind::Unsupported => "unsupported",
        io::ErrorKind::UnexpectedEof => "unexpected_eof",
        io::ErrorKind::OutOfMemory => "out_of_memory",
        _ => "other",
    }
}

fn handle_connection(
    mut stream: UnixStream,
    shutdown: Arc<AtomicBool>,
    dispatch_policy: Arc<DaemonDispatchPolicy>,
    metrics: Arc<dyn super::metrics::DaemonMetricsCollector>,
    permit: Option<&mut InflightPermit>,
) {
    // Install the per-connection deadlines BEFORE any read. The read
    // timeout is the only backstop that stops a half-open peer from
    // pinning this worker thread forever; if `setsockopt` fails (low
    // memory, a seccomp filter that blocks SO_RCVTIMEO/SO_SNDTIMEO,
    // certain BSD kernel modes) we MUST NOT fall through into a
    // deadline-less `read_request`. The pre-fix code discarded these
    // errors with `let _ =`, leaving exactly that permanent-hang path.
    // Set the write deadline first so the refusal envelope below cannot
    // itself block on a wedged client. Sentinel: bd-3pnno setsockopt.
    if let Err(error) = stream.set_write_timeout(Some(DAEMON_DEFAULT_RPC_TIMEOUT)) {
        // No write deadline could be installed. We still attempt a
        // best-effort framed refusal — a freshly accepted UDS send
        // buffer almost always accepts a small envelope without
        // blocking — then drop. `write_response`'s own error is
        // swallowed; the connection closes either way and the worker
        // exits instead of hanging.
        let response = DaemonResponse::err(
            "<setsockopt>",
            "<unknown>",
            None,
            DAEMON_SETSOCKOPT_FAILED_CODE,
            format!("daemon could not set the connection write timeout: {error}"),
        )
        .with_degraded(DAEMON_SETSOCKOPT_FAILED_CODE);
        let _ = write_response(&mut stream, &response);
        return;
    }
    if let Err(error) = stream.set_read_timeout(Some(DAEMON_DEFAULT_RPC_TIMEOUT)) {
        // The critical case: without a read deadline, `read_request`
        // could block forever on a peer that opened the connection and
        // stopped sending. Refuse with a framed envelope and drop so
        // the worker thread is reclaimed.
        let response = DaemonResponse::err(
            "<setsockopt>",
            "<unknown>",
            None,
            DAEMON_SETSOCKOPT_FAILED_CODE,
            format!("daemon could not set the connection read timeout: {error}"),
        )
        .with_degraded(DAEMON_SETSOCKOPT_FAILED_CODE);
        let _ = write_response(&mut stream, &response);
        return;
    }

    let started = std::time::Instant::now();

    // Peer-credential gate (bd-3j0td). Even with the socket file
    // tightened to 0o600 — and the per-UID parent dir at 0o700 — the
    // accept side validates the peer's effective UID against the
    // daemon process's own UID before dispatching. This is defense
    // in depth: the dispatch table currently bypasses the canonical
    // CLI redaction pipeline (see bd-3uev6), so the auth gate IS the
    // cross-tenant exfil defense until redaction is wired through.
    // We do not read the request frame on refusal because doing so
    // would leak the request body's framed length back to a peer the
    // daemon is intentionally refusing. Sentinel: bd-3j0td getpeereid.
    let peer = match peer_uid(&stream) {
        Ok(peer) => {
            let own = current_euid();
            if peer != own {
                let response = DaemonResponse::err(
                    "<unauthorized>",
                    "<unknown>",
                    None,
                    DAEMON_PEER_UNAUTHORIZED_CODE,
                    format!(
                        "daemon refuses peer uid {peer}; only uid {own} (the daemon owner) \
                         may connect to this socket"
                    ),
                )
                .with_degraded(DAEMON_PEER_UNAUTHORIZED_CODE);
                trace_daemon_rpc_unauthorized(
                    i64::from(peer),
                    elapsed_ms_since(started),
                    "peer uid does not match daemon owner uid",
                );
                let _ = write_response(&mut stream, &response);
                return;
            }
            peer
        }
        Err(error) => {
            // getpeereid/SO_PEERCRED itself failed — treat this as a
            // hard refusal rather than a silent allow. The framed
            // response carries the same `daemon_peer_unauthorized`
            // code so the client cannot distinguish "you are the
            // wrong UID" from "we could not verify your UID"; the
            // bias is intentional, the daemon must close on auth
            // ambiguity.
            let response = DaemonResponse::err(
                "<unauthorized>",
                "<unknown>",
                None,
                DAEMON_PEER_UNAUTHORIZED_CODE,
                format!("daemon could not verify peer credential: {error}"),
            )
            .with_degraded(DAEMON_PEER_UNAUTHORIZED_CODE);
            trace_daemon_rpc_unauthorized(
                -1,
                elapsed_ms_since(started),
                "peer credential lookup failed",
            );
            let _ = write_response(&mut stream, &response);
            return;
        }
    };

    // Skeleton: one request per accepted connection. A follow-up
    // multiplexing slice will loop here so a single client can run
    // many RPCs over the same socket; the framing already supports
    // that because each frame is self-contained.
    let request = match read_request(&mut stream) {
        Ok(request) => request,
        Err(error) if frame_error_closes_without_response(&error) => return,
        Err(other) => {
            let kind = frame_error_kind(&other);
            // bd-3uev6: the wire message is a FIXED string. `other.to_string()`
            // for `FrameReadError::Decode` embeds an attacker-controlled snippet
            // of the input near the parse failure — a log-injection vector once
            // these envelopes reach the flight recorder / obs pipeline. The full
            // diagnostic stays server-side in the structured `frame_error_kind`
            // tracing event below; the peer sent the bytes and does not need them
            // reflected.
            let response = DaemonResponse::err(
                "<unknown>",
                "<unknown>",
                None,
                DAEMON_REQUEST_DECODE_FAILED_CODE,
                "request body failed to decode",
            );
            trace_daemon_rpc_decode_failure(peer, elapsed_ms_since(started), kind);
            let _ = write_response(&mut stream, &response);
            return;
        }
    };

    if shutdown.load(Ordering::SeqCst) {
        let response = daemon_shutting_down_response(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
        );
        let degraded: Vec<&str> = response.degraded_codes.iter().map(String::as_str).collect();
        trace_daemon_rpc_dispatch(
            &request.request_id,
            &request.method,
            peer,
            elapsed_ms_since(started),
            super::DAEMON_SHUTTING_DOWN_CODE,
            &degraded,
            false,
            false,
        );
        let _ = write_response(&mut stream, &response);
        return;
    }

    // Panic supervision (bd-b82q4): if `dispatch` (or any method it
    // delegates to in a future warm-load slice) panics, `catch_unwind`
    // converts the unwinding panic into an `Err(payload)` value. We
    // log a sanitized one-line summary to stderr and return a
    // structured `daemon_handler_panic` envelope to the client. The
    // accept loop is unaffected — sibling connections continue to be
    // served. Critically, the panic payload is NEVER written on the
    // wire: a panic that traversed a `Display` for a memory body or a
    // workspace path could otherwise leak that content to the
    // cross-tenant client.
    //
    // `AssertUnwindSafe` is sound here because permit accounting survives
    // an unwind in either active or suspended
    // state. The response is produced fresh inside the closure and the
    // UnixStream is touched only after the closure returns.
    //
    // Metrics seam (bd-3vkyp): the live dispatch goes through
    // `instrument_dispatch` with the zero-cost `NoopMetricsCollector`,
    // so a perf-investigation build turns on per-method counters /
    // histograms by swapping the collector at THIS call site — no edit
    // to `dispatch` or any of its match arms, hence no recompile of the
    // hot dispatch table.
    let request_id = request.request_id.clone();
    let dispatched = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        super::metrics::instrument_dispatch(&request.method, metrics.as_ref(), || {
            dispatch_with_policy_and_shutdown(
                &request,
                dispatch_policy.as_ref(),
                shutdown.as_ref(),
                permit,
            )
        })
    }));
    let mut response = match dispatched {
        Ok(response) => response,
        Err(payload) => {
            metrics.record_handler_panic(&request.method);
            build_panic_response(&request, payload.as_ref())
        }
    };
    let (code, schema_mismatch, unknown_method) = classify_dispatch_response(&response);
    let degraded: Vec<&str> = response.degraded_codes.iter().map(String::as_str).collect();
    trace_daemon_rpc_dispatch(
        &request_id,
        &request.method,
        peer,
        elapsed_ms_since(started),
        code,
        &degraded,
        schema_mismatch,
        unknown_method,
    );
    write_and_settle_daemon_response(&mut stream, dispatch_policy.as_ref(), &mut response);
}

fn write_and_settle_daemon_response(
    stream: &mut UnixStream,
    dispatch_policy: &DaemonDispatchPolicy,
    response: &mut DaemonResponse,
) -> bool {
    let delivered = write_response(stream, response).is_ok();
    settle_daemon_response_delivery(dispatch_policy, response, delivered);
    delivered
}

fn settle_daemon_response_delivery(
    dispatch_policy: &DaemonDispatchPolicy,
    response: &mut DaemonResponse,
    delivered: bool,
) {
    let Some(delivery) = response.take_delivery() else {
        return;
    };
    settle_search_advisory_delivery(
        dispatch_policy.search_advisory_session(),
        delivery.workspace_id(),
        delivery.search_advisory_token(),
        delivered,
        delivery.search_large_gap_capacity_busy(),
    );
}

fn settle_search_advisory_delivery(
    session: &Mutex<SearchAdvisorySession>,
    workspace_id: &str,
    token: u64,
    delivered: bool,
    large_gap_capacity_busy: bool,
) {
    for attempt in 0..=SEARCH_ADVISORY_SETTLEMENT_RETRY_LIMIT {
        let settlement = session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .settle_delivery(workspace_id, token, delivered, large_gap_capacity_busy);
        if settlement == SearchAdvisorySettlement::Complete {
            return;
        }
        if attempt == SEARCH_ADVISORY_SETTLEMENT_RETRY_LIMIT {
            // The advisory was already delivered fail-open. Leaving it
            // unconsumed can cause duplicate prose later, but can never hide a
            // first affected response under sustained capacity pressure.
            tracing::warn!(
                workspace_id,
                token,
                "search advisory capacity remained busy after bounded settlement retries"
            );
            return;
        }
        std::thread::yield_now();
    }
}

/// Construct the structured envelope returned to a client whose
/// connection-handler panicked, and log a sanitized one-line summary
/// of the panic to the daemon's stderr. The wire envelope carries a
/// fixed generic message — never the raw panic payload — so a panic
/// inside a `Display` impl that touched a memory body cannot leak
/// that content to the client. bd-b82q4.
fn build_panic_response(
    request: &DaemonRequest,
    payload: &(dyn std::any::Any + Send),
) -> DaemonResponse {
    let raw = extract_panic_payload_str(payload);
    let sanitized = sanitize_panic_message(&raw);
    // Single-line stderr log, capped, so a hostile panic payload
    // cannot blow out the journal nor inject log-forging characters.
    eprintln!("ee daemon handler panicked: {sanitized}");
    DaemonResponse::err(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        DAEMON_HANDLER_PANIC_CODE,
        "daemon handler panicked; the accept loop is intact, retry the request or fall back \
         to the in-process CLI path.",
    )
    .with_degraded(DAEMON_HANDLER_PANIC_CODE)
}

/// Best-effort extraction of a printable `&str` from a panic payload.
/// `std::panic::catch_unwind` boxes the payload as `Box<dyn Any +
/// Send>`. The two payload types Rust ships out of the box are
/// `&'static str` (for `panic!("literal")`) and `String` (for
/// `panic!("{fmt}", x)`); anything else is logged as `<non-string
/// panic payload>` rather than `Debug`-formatted, because `Debug` on
/// an unknown type could itself touch sensitive state.
fn extract_panic_payload_str(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "<non-string panic payload>".to_owned()
    }
}

/// Sanitize a panic message for the daemon's stderr log: drop ASCII
/// control characters (defends against log-line injection via
/// embedded `\r`, `\n`, escape sequences), and truncate to
/// [`DAEMON_PANIC_LOG_MAX_BYTES`]. The sanitized output is never
/// written back to the client on the wire — only logged.
fn sanitize_panic_message(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(DAEMON_PANIC_LOG_MAX_BYTES));
    for ch in raw.chars() {
        if out.len() + ch.len_utf8() > DAEMON_PANIC_LOG_MAX_BYTES {
            out.push_str("...");
            break;
        }
        if ch.is_ascii_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

/// Read the peer's effective UID from a connected `UnixStream`. Linux exposes
/// this through Rustix's safe `SO_PEERCRED` wrapper. Other Unix targets fail
/// closed until a safe platform wrapper is wired in, so the daemon never
/// bypasses auth just because credential lookup is unavailable. Sentinel:
/// bd-3j0td peer_uid.
#[cfg(target_os = "linux")]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    rustix::net::sockopt::socket_peercred(stream)
        .map(|credentials| credentials.uid.as_raw())
        .map_err(io::Error::from)
}

#[cfg(target_vendor = "apple")]
fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    stream.peer_cred().map(|credentials| credentials.uid)
}

#[cfg(all(not(target_os = "linux"), not(target_vendor = "apple")))]
fn peer_uid(_stream: &UnixStream) -> io::Result<u32> {
    Err(io::Error::other(
        "safe peer credential lookup is not implemented on this Unix target; \
         refusing daemon peer rather than bypassing authorization",
    ))
}

/// Pure dispatch: map a parsed [`DaemonRequest`] to a
/// [`DaemonResponse`]. Exposed for unit tests that exercise the
/// dispatch table without paying for a UDS round-trip.
#[must_use]
pub fn dispatch(request: &DaemonRequest) -> DaemonResponse {
    dispatch_with_echo_policy(request, daemon_echo_enabled())
}

fn dispatch_with_policy_and_shutdown(
    request: &DaemonRequest,
    policy: &DaemonDispatchPolicy,
    shutdown: &AtomicBool,
    permit: Option<&mut InflightPermit>,
) -> DaemonResponse {
    dispatch_with_echo_policy_and_workspace_inner(
        request,
        daemon_echo_enabled(),
        policy,
        shutdown,
        true,
        permit,
    )
}

fn dispatch_with_echo_policy(request: &DaemonRequest, echo_enabled: bool) -> DaemonResponse {
    let shutdown = AtomicBool::new(false);
    dispatch_with_echo_policy_and_workspace_inner(
        request,
        echo_enabled,
        &DaemonDispatchPolicy::default(),
        &shutdown,
        false,
        None,
    )
}

fn dispatch_with_echo_policy_and_workspace_inner(
    request: &DaemonRequest,
    echo_enabled: bool,
    policy: &DaemonDispatchPolicy,
    shutdown: &AtomicBool,
    defer_advisory_until_socket_write: bool,
    permit: Option<&mut InflightPermit>,
) -> DaemonResponse {
    let bound_workspace_id = policy.bound_workspace_id();
    let write_router = policy.write_router();
    let search_advisory_session = policy.search_advisory_session();
    if request.schema != super::DAEMON_REQUEST_SCHEMA_V1 {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_REQUEST_SCHEMA_MISMATCH_CODE,
            format!(
                "expected schema `{}`, got `{}`",
                super::DAEMON_REQUEST_SCHEMA_V1,
                request.schema,
            ),
        );
    }

    let Some(authority) = daemon_method_authority(&request.method) else {
        let other = request.method.as_str();
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_UNKNOWN_METHOD_CODE,
            format!("unknown daemon method `{other}`"),
        );
    };
    if let Err(response) = authorize_daemon_method(request, authority, bound_workspace_id) {
        return response;
    }

    match request.method.as_str() {
        METHOD_CAPABILITIES => DaemonResponse::ok(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            daemon_capabilities_result(policy),
        ),
        // bd-3uev6: echo is the one public dispatch method that returns
        // caller-supplied content, so it MUST route through the same
        // canonical redaction pipeline every other content-bearing
        // surface uses (core::outcome, support_bundle, mcp). Reflecting
        // `params` verbatim would make the socket a redaction-bypassing
        // round-trip oracle. The integrity contract becomes "echo returns
        // the redaction-stable form of what you sent", and only when the
        // diagnostic method is explicitly enabled for the local daemon.
        METHOD_ECHO if echo_enabled => DaemonResponse::ok(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            crate::core::support_bundle::redact_json_value(&request.params),
        ),
        METHOD_ECHO => DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_ECHO_DISABLED_CODE,
            "ee.daemon.echo is disabled by default; set EE_DAEMON_ENABLE_ECHO=1 for local diagnostics.",
        ),
        METHOD_SHUTDOWN => {
            shutdown.store(true, Ordering::SeqCst);
            DaemonResponse::ok(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                serde_json::json!({
                    "schema": "ee.daemon.shutdown.v1",
                    "accepted": true
                }),
            )
        }
        METHOD_CONTEXT => dispatch_context(
            request,
            shutdown,
            policy,
            defer_advisory_until_socket_write,
            permit,
        ),
        METHOD_PACK_SEARCH => dispatch_pack_search_with_runtime(
            request,
            shutdown,
            &policy.read_pools,
            policy.request_runtime(),
            Some(policy.search_warm_state.as_ref()),
        ),
        METHOD_SEARCH => dispatch_search_with_runtime(
            request,
            shutdown,
            search_advisory_session,
            &policy.read_pools,
            defer_advisory_until_socket_write,
            policy.request_runtime(),
            Some(policy.search_warm_state.as_ref()),
        ),
        METHOD_ORIENT_HOOK | METHOD_RECALL => dispatch_memory_read(request),
        METHOD_TELEMETRY => dispatch_telemetry(request),
        METHOD_WRITE => dispatch_write(request, write_router),
        METHOD_WRITE_JOURNAL | METHOD_WRITE_JOURNAL_V2 => dispatch_journal(request, write_router),
        _ => unreachable!("registered daemon methods are handled above"),
    }
}

fn dispatch_memory_read(request: &DaemonRequest) -> DaemonResponse {
    let result = (|| -> Result<DaemonMemoryReadResult, String> {
        // Authorization has already checked the envelope's workspace. Resolve
        // all filesystem input from that workspace, never a second RPC path.
        let workspace = fs::canonicalize(request.workspace_id.as_deref().unwrap_or_default())
            .map_err(|error| format!("Workspace is unavailable: {error}"))?;
        let database =
            canonical_contained_path(&workspace, &workspace.join(".ee/ee.db"), "database")?;
        if !crate::core::config_surface::allow_tracked_store_from_env()
            && crate::core::path_safety::is_git_tracked_path(&database)
        {
            return Err(crate::core::config_surface::git_tracked_store_refusal_message(&database));
        }
        let (response, markdown) = if request.method == METHOD_ORIENT_HOOK {
            let params: DaemonOrientHookParams = serde_json::from_value(request.params.clone())
                .map_err(|error| format!("Invalid orientation request: {error}"))?;
            if params.schema != DAEMON_ORIENT_HOOK_REQUEST_SCHEMA_V1 {
                return Err("Unsupported orientation request schema".to_owned());
            }
            let index =
                canonical_contained_path(&workspace, &workspace.join(".ee/index"), "index")?;
            let response = crate::core::orient::orient_hook_response(
                &crate::core::orient::OrientFastContentOptions {
                    workspace_path: &workspace,
                    database_path: Some(&database),
                    index_dir: Some(&index),
                    task: &params.task,
                    max_tokens: params.max_tokens,
                    candidate_pool: params.candidate_pool,
                },
                params.include_primer,
            )
            .map_err(|error| error.to_string())?;
            let markdown = response
                .pointer("/data/ambientContext/text")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            (response, markdown)
        } else {
            let params: DaemonRecallParams = serde_json::from_value(request.params.clone())
                .map_err(|error| format!("Invalid recall request: {error}"))?;
            if params.schema != DAEMON_RECALL_REQUEST_SCHEMA_V1 {
                return Err("Unsupported recall request schema".to_owned());
            }
            let (report, degraded) = crate::core::recall::recall_for_workspace(
                &workspace,
                Some(&database),
                &params.query,
                params.cursor.as_deref(),
            )
            .map_err(|error| error.to_string())?;
            let markdown = crate::core::recall::render_recall_markdown(&report, &degraded);
            let response = serde_json::json!({
                "schema": crate::models::RESPONSE_SCHEMA_V2,
                "success": true,
                "data": crate::core::recall::recall_data_json(&report, &params.query),
                "degraded": degraded.iter().map(crate::core::recall::RecallDegradedEntry::to_json).collect::<Vec<_>>(),
            });
            (response, markdown)
        };
        Ok(DaemonMemoryReadResult {
            schema: DAEMON_MEMORY_READ_RESPONSE_SCHEMA_V1.to_owned(),
            response,
            markdown,
        })
    })();
    match result.and_then(|result| serde_json::to_value(result).map_err(|error| error.to_string()))
    {
        Ok(result) => DaemonResponse::ok(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            result,
        ),
        Err(error) => DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            "daemon_memory_read_failed",
            error,
        ),
    }
}

/// Dispatch `ee.daemon.telemetry`: snapshot the daemon process's live,
/// process-global contention telemetry and return it as a serialized
/// `ee.diag.contention.v1` report. Running inside the daemon process is the
/// whole point — the group-commit counters here reflect real coalescing
/// accumulated across many writes, which a one-shot CLI invocation (a
/// single-writer fallback with its own zeroed atomics) cannot see. Sources
/// that require a live actor/pool handle (write-owner queue depth/wait,
/// read-pool stats, ledger lock-wait percentiles) are left `None` and surface
/// as `unavailableSources` in the report; they are wired in a follow-up once
/// their process-global accessors are threaded through. bd-d67os.12.
fn dispatch_telemetry(request: &DaemonRequest) -> DaemonResponse {
    let group_commit = crate::core::write_owner::write_group_commit_telemetry(None);
    let singleflight = crate::core::singleflight::singleflight_posture_report();
    let flock_gate = crate::db::flock_gate_telemetry();
    let inputs = crate::core::contention::ContentionInputs {
        singleflight: Some(singleflight),
        group_commit: Some((&group_commit).into()),
        flock_gate: Some((&flock_gate).into()),
        ..crate::core::contention::ContentionInputs::default()
    };
    let report = crate::core::contention::build_contention_report(&inputs);
    match serde_json::to_value(&report) {
        Ok(result) => DaemonResponse::ok(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            result,
        ),
        Err(error) => DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_TELEMETRY_ENCODE_FAILED_CODE,
            format!("failed to serialize contention telemetry: {error}"),
        ),
    }
}

fn daemon_search_default_limit() -> u32 {
    10
}

fn deserialize_daemon_search_limit<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    let limit = json_number_to_u64(&value)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            <D::Error as serde::de::Error>::custom(
                "limit must be a mathematical integer between 0 and 4294967295",
            )
        })?;
    Ok(limit)
}

fn daemon_search_default_speed() -> String {
    "default".to_owned()
}

fn daemon_search_default_dedupe() -> String {
    "doc_id".to_owned()
}

fn daemon_search_default_source_mode() -> String {
    "hybrid".to_owned()
}

fn daemon_search_default_memory_scope() -> String {
    "swarm".to_owned()
}

/// Strict, method-specific request payload for [`METHOD_SEARCH`]. The daemon
/// envelope remains `ee.daemon.request.v1`; this nested schema lets clients
/// negotiate search semantics independently of the framing version.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaemonSearchParams {
    schema: String,
    query: String,
    workspace_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    database_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    index_dir: Option<PathBuf>,
    #[serde(
        default = "daemon_search_default_limit",
        deserialize_with = "deserialize_daemon_search_limit"
    )]
    limit: u32,
    #[serde(default = "daemon_search_default_speed")]
    speed: String,
    #[serde(default)]
    explain: bool,
    #[serde(default)]
    explain_performance: bool,
    #[serde(
        default,
        skip_serializing_if = "daemon_search_cached_local_not_required"
    )]
    require_cached_local_embedder: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    fail_if_warming: bool,
    #[serde(default)]
    include_tombstoned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    as_of: Option<String>,
    #[serde(default)]
    include_expired: bool,
    #[serde(default)]
    include_future: bool,
    #[serde(default)]
    include_stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<String>,
    #[serde(default)]
    field_filters: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relevance_floor: Option<f32>,
    #[serde(default = "daemon_search_default_dedupe")]
    dedupe: String,
    #[serde(default = "daemon_search_default_source_mode")]
    source_mode: String,
    #[serde(default)]
    strict_source_mode: bool,
    #[serde(default = "daemon_search_default_memory_scope")]
    memory_scope: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    no_global: bool,
    #[serde(default)]
    strict_scope: bool,
}

impl DaemonSearchParams {
    /// Build the canonical daemon request from already-validated CLI options.
    #[must_use]
    pub fn from_search_options(
        options: &SearchOptions,
        kind: Option<&str>,
        field_filters: &[String],
        explain_performance: bool,
    ) -> Self {
        Self {
            schema: DAEMON_SEARCH_REQUEST_SCHEMA_V2.to_owned(),
            query: options.query.clone(),
            workspace_path: options.workspace_path.clone(),
            database_path: options.database_path.clone(),
            index_dir: options.index_dir.clone(),
            limit: options.limit,
            speed: options.speed.as_str().to_owned(),
            explain: options.explain,
            explain_performance,
            require_cached_local_embedder: false,
            fail_if_warming: false,
            include_tombstoned: options.include_tombstoned,
            as_of: options.as_of.as_ref().map(chrono::DateTime::to_rfc3339),
            include_expired: options.include_expired,
            include_future: options.include_future,
            include_stale: options.include_stale,
            kind: kind.map(str::to_owned),
            field_filters: field_filters.to_vec(),
            relevance_floor: options.relevance_floor,
            dedupe: options.dedup_mode.as_str().to_owned(),
            source_mode: options.source_mode.as_str().to_owned(),
            strict_source_mode: options.strict_source_mode,
            memory_scope: options.memory_scope.as_str().to_owned(),
            no_global: options.no_global,
            strict_scope: options.strict_scope,
        }
    }

    #[must_use]
    pub(crate) fn requiring_cached_local_embedder(mut self, required: bool) -> Self {
        self.require_cached_local_embedder = required;
        self
    }

    #[must_use]
    pub(crate) fn failing_if_warming(mut self, fail: bool) -> Self {
        self.fail_if_warming = fail;
        self
    }

    fn from_value(value: &serde_json::Value) -> Result<Self, String> {
        serde_json::from_value(value.clone())
            .map_err(|_| "params do not match ee.daemon.search.request.v2".to_owned())
    }

    fn into_search_parts(
        self,
        authorized_workspace_id: &str,
    ) -> Result<
        (
            SearchOptions,
            Option<String>,
            Vec<TypedMemoryFieldFilter>,
            bool,
        ),
        String,
    > {
        if self.schema != DAEMON_SEARCH_REQUEST_SCHEMA_V2 {
            return Err(format!(
                "field `schema` must equal `{DAEMON_SEARCH_REQUEST_SCHEMA_V2}`"
            ));
        }
        if self.query.trim().is_empty() {
            return Err("field `query` must not be blank".to_owned());
        }
        if self
            .relevance_floor
            .is_some_and(|floor| !floor.is_finite() || !(0.0..=1.0).contains(&floor))
        {
            return Err("field `relevanceFloor` must be between 0.0 and 1.0".to_owned());
        }
        let speed = parse_daemon_speed_mode(&self.speed)?;
        let source_mode = parse_daemon_source_mode(&self.source_mode)?;
        let dedup_mode = match self.dedupe.as_str() {
            "doc_id" => SearchDedupMode::DocId,
            "mi" => SearchDedupMode::MutualInformation,
            _ => return Err("field `dedupe` must be `doc_id` or `mi`".to_owned()),
        };
        let memory_scope = MemoryScope::parse(&self.memory_scope)
            .filter(|scope| scope.as_str() == self.memory_scope)
            .ok_or_else(|| {
                "field `memoryScope` must be self, team, global, workspace, verified, or swarm"
                    .to_owned()
            })?;
        let as_of = self
            .as_of
            .as_deref()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()
            .map_err(|_| "field `asOf` must be an RFC3339 timestamp".to_owned())?
            .map(|value| value.with_timezone(&chrono::Utc));
        let kind = self
            .kind
            .as_deref()
            .map(normalize_memory_kind_filter)
            .transpose()?;
        let field_filters = self
            .field_filters
            .iter()
            .map(|raw| TypedMemoryFieldFilter::parse(raw))
            .collect::<Result<Vec<_>, _>>()?;
        let workspace_path = canonical_workspace_path(&self.workspace_path, "workspacePath")?;
        let authorized_workspace =
            canonical_workspace_path(Path::new(authorized_workspace_id), "workspace_id")?;
        if workspace_path != authorized_workspace {
            return Err(
                "field `workspacePath` must identify the authorized envelope `workspace_id`"
                    .to_owned(),
            );
        }
        let database_path = self
            .database_path
            .as_deref()
            .map(|path| canonical_contained_path(&workspace_path, path, "databasePath"))
            .transpose()?;
        let index_dir = self
            .index_dir
            .as_deref()
            .map(|path| canonical_contained_path(&workspace_path, path, "indexDir"))
            .transpose()?;
        Ok((
            SearchOptions {
                workspace_path,
                database_path,
                index_dir,
                query: self.query,
                limit: self.limit,
                speed,
                explain: self.explain,
                as_of,
                include_tombstoned: self.include_tombstoned,
                include_expired: self.include_expired,
                include_future: self.include_future,
                include_stale: self.include_stale,
                relevance_floor: self.relevance_floor,
                dedup_mode,
                source_mode,
                strict_source_mode: self.strict_source_mode,
                memory_scope,
                no_global: self.no_global,
                strict_scope: self.strict_scope,
            },
            kind,
            field_filters,
            self.explain_performance,
        ))
    }
}

fn daemon_search_cached_local_not_required(required: &bool) -> bool {
    !*required
}

fn canonical_workspace_path(path: &Path, field: &str) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("field `{field}` must be an absolute path"));
    }
    let canonical = fs::canonicalize(path)
        .map_err(|error| format!("field `{field}` could not be canonicalized: {error}"))?;
    if !canonical.is_dir() {
        return Err(format!("field `{field}` must identify a directory"));
    }
    Ok(canonical)
}

fn canonical_contained_path(
    canonical_workspace: &Path,
    path: &Path,
    field: &str,
) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("field `{field}` must be an absolute path"));
    }
    let canonical = match fs::canonicalize(path) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
                return Err(format!(
                    "field `{field}` must not identify a dangling symbolic link"
                ));
            }
            let parent = path
                .parent()
                .ok_or_else(|| format!("field `{field}` has no parent directory"))?;
            let file_name = path
                .file_name()
                .ok_or_else(|| format!("field `{field}` has no final path component"))?;
            fs::canonicalize(parent)
                .map_err(|parent_error| {
                    format!("field `{field}` parent could not be canonicalized: {parent_error}")
                })?
                .join(file_name)
        }
        Err(error) => {
            return Err(format!(
                "field `{field}` could not be canonicalized: {error}"
            ));
        }
    };
    if !canonical.starts_with(canonical_workspace) {
        return Err(format!(
            "field `{field}` must remain inside the canonical workspace"
        ));
    }
    Ok(canonical)
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DaemonSearchReuseContract {
    daemon_process: String,
    default_search_embedder: String,
    search_index: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    search_index_admission: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    search_index_uncached: Option<String>,
}

impl Default for DaemonSearchReuseContract {
    fn default() -> Self {
        Self {
            daemon_process: "long_lived".to_owned(),
            default_search_embedder: "process_scoped".to_owned(),
            search_index: "generation_scoped".to_owned(),
            search_index_admission: Some("per_request".to_owned()),
            search_index_uncached: Some("wal_or_unverified_artifacts".to_owned()),
        }
    }
}

impl DaemonSearchReuseContract {
    fn is_legacy(&self) -> bool {
        // Keep v3 interoperability with a daemon started before this upgrade.
        // Its honest per-request contract remains visible in CLI JSON; only
        // the new contract claims generation-scoped resident vector readers.
        self.daemon_process == "long_lived"
            && self.default_search_embedder == "process_scoped"
            && self.search_index == "per_request"
            && self.search_index_admission.is_none()
            && self.search_index_uncached.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DaemonSearchTimingMeasurement {
    elapsed_ms: f64,
    elapsed_ms_bucket: String,
    nondeterministic: bool,
}

impl DaemonSearchTimingMeasurement {
    fn from_duration(duration: Duration) -> Self {
        let elapsed_ms = duration.as_secs_f64() * 1_000.0;
        let rendered = elapsed_timing_json(elapsed_ms);
        Self {
            elapsed_ms: rendered
                .get("elapsedMs")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(elapsed_ms),
            elapsed_ms_bucket: rendered
                .get("elapsedMsBucket")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("gte_1000ms")
                .to_owned(),
            nondeterministic: true,
        }
    }

    fn validate(&self, field: &str) -> Result<(), String> {
        if !self.elapsed_ms.is_finite() || self.elapsed_ms < 0.0 {
            return Err(format!(
                "timing `{field}.elapsedMs` must be finite and non-negative"
            ));
        }
        if !matches!(
            self.elapsed_ms_bucket.as_str(),
            "lt_1ms" | "1_9ms" | "10_49ms" | "50_99ms" | "100_499ms" | "500_999ms" | "gte_1000ms"
        ) {
            return Err(format!("timing `{field}.elapsedMsBucket` drifted"));
        }
        if !self.nondeterministic {
            return Err(format!(
                "timing `{field}` must declare nondeterministic=true"
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DaemonSearchTiming {
    daemon_total: DaemonSearchTimingMeasurement,
    embedder_preparation: Option<DaemonSearchTimingMeasurement>,
    index_open: Option<DaemonSearchTimingMeasurement>,
    query: Option<DaemonSearchTimingMeasurement>,
}

impl DaemonSearchTiming {
    fn from_trace(daemon_total: Duration, trace: &SearchPerformanceTrace) -> Self {
        Self {
            daemon_total: DaemonSearchTimingMeasurement::from_duration(daemon_total),
            embedder_preparation: aggregate_search_timings(trace, &["search::embedderPrepare"]),
            index_open: aggregate_search_timings(
                trace,
                &[
                    "searchSync::lexicalOpen",
                    "searchSync::twoTierOpen",
                    "searchSync::attachLexical",
                ],
            ),
            query: aggregate_search_timings(
                trace,
                &["searchSync::lexicalSearch", "searchSync::searchCollect"],
            ),
        }
    }

    fn validate(&self) -> Result<(), String> {
        self.daemon_total.validate("daemonTotal")?;
        for (field, timing) in [
            ("embedderPreparation", self.embedder_preparation.as_ref()),
            ("indexOpen", self.index_open.as_ref()),
            ("query", self.query.as_ref()),
        ] {
            if let Some(timing) = timing {
                timing.validate(field)?;
            }
        }
        Ok(())
    }
}

fn aggregate_search_timings(
    trace: &SearchPerformanceTrace,
    names: &[&str],
) -> Option<DaemonSearchTimingMeasurement> {
    let durations = trace
        .timings()
        .filter(|(name, _)| names.contains(name))
        .map(|(_, elapsed)| elapsed)
        .collect::<Vec<_>>();
    (!durations.is_empty()).then(|| {
        DaemonSearchTimingMeasurement::from_duration(
            durations
                .into_iter()
                .fold(Duration::ZERO, Duration::saturating_add),
        )
    })
}

/// Strict method-specific success payload returned by [`METHOD_SEARCH`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaemonSearchResult {
    schema: String,
    response: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    performance: Option<serde_json::Value>,
    human: String,
    reuse_contract: DaemonSearchReuseContract,
    timing: DaemonSearchTiming,
}

/// Validated public renderings plus daemon-only performance diagnostics.
///
/// Ordinary search output uses `response` and `human`. The explicit
/// `--explain-performance` surface also consumes the exact negotiated reuse
/// contract and timing objects instead of discarding them after validation.
#[derive(Clone, Debug, PartialEq)]
pub struct DaemonSearchRenderings {
    pub response: serde_json::Value,
    pub performance: Option<serde_json::Value>,
    pub human: String,
    pub reuse_contract: serde_json::Value,
    pub timing: serde_json::Value,
}

// Keep this in one-to-one correspondence with the 39 `$defs/uint64` references
// in ee.daemon.search.response.v3/v4. Optional performance paths are skipped when
// the negotiated response omits that block.
const DAEMON_SEARCH_UINT64_INSTANCE_POINTERS: &[&str] = &[
    "/response/data/resultCount",
    "/response/data/rerank/topK",
    "/response/data/rerank/rerankScoreCount",
    "/response/data/rerank/advisorySummary/distinctCount",
    "/response/data/rerank/advisorySummary/emittedCount",
    "/response/data/rerank/advisorySummary/suppressedCount",
    "/response/data/rerank/advisorySummary/sessionOccurrenceCount",
    "/response/data/rerank/advisorySummary/sessionSuppressedCount",
    "/performance/data/query/lengthBytes",
    "/performance/data/queryPlan/requestedLimit",
    "/performance/data/queryPlan/candidateBudget",
    "/performance/data/dbReads/indexStatusChecks",
    "/performance/data/dbReads/memoryReads",
    "/performance/data/dbReads/tagReads",
    "/performance/data/dbReads/artifactLinkReads",
    "/performance/data/profileRuntime/budgets/search/candidateLimit",
    "/performance/data/profileRuntime/budgets/search/concurrentIndexReaders",
    "/performance/data/profileRuntime/budgets/pack/maxTokens",
    "/performance/data/profileRuntime/budgets/pack/maxCandidateMemories",
    "/performance/data/profileRuntime/budgets/cache/memoryCapMb",
    "/performance/data/profileRuntime/budgets/cache/entryCap",
    "/performance/data/profileRuntime/budgets/cache/hotsetPrewarmLimit",
    "/performance/data/profileRuntime/budgets/writeSpool/queueCap",
    "/performance/data/profileRuntime/budgets/writeSpool/batchCap",
    "/performance/data/profileRuntime/budgets/writeSpool/retryBudget",
    "/performance/data/profileRuntime/budgets/steward/maintenanceWindowMs",
    "/performance/data/profileRuntime/budgets/steward/graphRefreshBudget",
    "/performance/data/search/returnedHits",
    "/performance/data/search/sourceCounts/lexical",
    "/performance/data/search/sourceCounts/semanticFast",
    "/performance/data/search/sourceCounts/semanticQuality",
    "/performance/data/search/sourceCounts/hybrid",
    "/performance/data/search/sourceCounts/reranked",
    "/performance/data/search/fieldCoverage/fastScoreCount",
    "/performance/data/search/fieldCoverage/qualityScoreCount",
    "/performance/data/search/fieldCoverage/lexicalScoreCount",
    "/performance/data/search/fieldCoverage/rerankScoreCount",
    "/performance/data/search/fieldCoverage/metadataCount",
    "/performance/data/search/fieldCoverage/explanationCount",
];

fn parse_json_decimal_exponent(raw: &str) -> Option<i64> {
    let (negative, digits) = raw
        .strip_prefix('-')
        .map_or((false, raw), |digits| (true, digits));
    let digits = digits.strip_prefix('+').unwrap_or(digits);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let magnitude = digits.bytes().fold(0_i64, |value, byte| {
        value
            .saturating_mul(10)
            .saturating_add(i64::from(byte - b'0'))
    });
    Some(if negative {
        magnitude.saturating_neg()
    } else {
        magnitude
    })
}

fn rendered_json_number_to_u64(rendered: &str) -> Option<u64> {
    let (negative, rendered) = rendered
        .strip_prefix('-')
        .map_or((false, rendered), |unsigned| (true, unsigned));
    let (mantissa, exponent) =
        rendered
            .find(['e', 'E'])
            .map_or(Some((rendered, 0_i64)), |index| {
                parse_json_decimal_exponent(&rendered[index + 1..])
                    .map(|exponent| (&rendered[..index], exponent))
            })?;
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }

    let digits = whole.bytes().chain(fraction.bytes()).collect::<Vec<_>>();
    if digits.iter().all(|byte| *byte == b'0') {
        return Some(0);
    }
    if negative {
        return None;
    }

    let fraction_len = i64::try_from(fraction.len()).ok()?;
    let scale = exponent.saturating_sub(fraction_len);
    let integer_digits = if scale < 0 {
        let fractional_digits = usize::try_from(scale.saturating_neg()).ok()?;
        if fractional_digits >= digits.len() {
            return None;
        }
        let integer_len = digits.len() - fractional_digits;
        if digits[integer_len..].iter().any(|byte| *byte != b'0') {
            return None;
        }
        &digits[..integer_len]
    } else {
        &digits[..]
    };
    let mut value = 0_u64;
    for byte in integer_digits.iter().skip_while(|byte| **byte == b'0') {
        value = value
            .checked_mul(10)?
            .checked_add(u64::from(*byte - b'0'))?;
    }
    if scale > 0 {
        let trailing_zeros = usize::try_from(scale).ok()?;
        if trailing_zeros > 20 {
            return None;
        }
        for _ in 0..trailing_zeros {
            value = value.checked_mul(10)?;
        }
    }
    Some(value)
}

// Draft 2020-12's `integer` type is mathematical, not lexical: `1.0` is an
// integer. Serde's arbitrary-precision number representation preserves the raw
// decimal token so values near u64::MAX never pass through f64 rounding.
fn json_number_to_u64(value: &serde_json::Value) -> Option<u64> {
    let number = value.as_number()?;
    number
        .as_u64()
        .or_else(|| rendered_json_number_to_u64(&number.to_string()))
}

fn canonicalize_daemon_search_uint64s(value: &mut serde_json::Value) -> Result<(), String> {
    for pointer in DAEMON_SEARCH_UINT64_INSTANCE_POINTERS {
        let Some(field) = value.pointer_mut(pointer) else {
            continue;
        };
        let unsigned = json_number_to_u64(field)
            .ok_or_else(|| format!("daemon search unsigned field `{pointer}` is not a uint64"))?;
        *field = serde_json::Value::from(unsigned);
    }
    Ok(())
}

impl DaemonSearchResult {
    #[cfg(test)]
    fn from_report(
        report: &SearchReport,
        explain: bool,
        workspace_id: &str,
        advisory_session: &mut SearchAdvisorySession,
        timing: DaemonSearchTiming,
        performance: Option<serde_json::Value>,
    ) -> Self {
        Self::from_report_inner(
            report,
            explain,
            workspace_id,
            advisory_session,
            None,
            timing,
            performance,
        )
    }

    fn from_report_for_delivery(
        report: &SearchReport,
        explain: bool,
        workspace_id: &str,
        advisory_session: &mut SearchAdvisorySession,
        reservation: &mut SearchAdvisoryDeliveryReservation,
        timing: DaemonSearchTiming,
        performance: Option<serde_json::Value>,
    ) -> Self {
        Self::from_report_inner(
            report,
            explain,
            workspace_id,
            advisory_session,
            Some(reservation),
            timing,
            performance,
        )
    }

    fn from_report_inner(
        report: &SearchReport,
        explain: bool,
        workspace_id: &str,
        advisory_session: &mut SearchAdvisorySession,
        reservation: Option<&mut SearchAdvisoryDeliveryReservation>,
        timing: DaemonSearchTiming,
        performance: Option<serde_json::Value>,
    ) -> Self {
        let mut data = match reservation {
            Some(reservation) => report.data_json_with_advisory_delivery_reservation(
                advisory_session,
                workspace_id,
                reservation,
            ),
            None => {
                report.data_json_with_advisory_session_for_workspace(advisory_session, workspace_id)
            }
        };
        let human = daemon_search_human_summary(report, &data);
        if explain && let Some(object) = data.as_object_mut() {
            object.insert(
                "resultPath".to_owned(),
                serde_json::Value::String("data.results".to_owned()),
            );
        }
        let degraded = crate::output::response_degraded_from_data(&data);
        let response = serde_json::json!({
            "schema": crate::models::RESPONSE_SCHEMA_V2,
            "success": true,
            "data": data,
            "degraded": degraded,
        });
        Self {
            schema: DAEMON_SEARCH_RESPONSE_SCHEMA_V4.to_owned(),
            response,
            performance,
            human,
            reuse_contract: DaemonSearchReuseContract::default(),
            timing,
        }
    }

    /// Decode and validate the complete method-specific response contract.
    pub fn from_value(mut value: serde_json::Value) -> Result<Self, String> {
        canonicalize_daemon_search_uint64s(&mut value)?;
        let result: Self = serde_json::from_value(value)
            .map_err(|_| "result does not match ee.daemon.search.response.v3 or v4".to_owned())?;
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<(), String> {
        let contract_matches_schema = match self.schema.as_str() {
            DAEMON_SEARCH_RESPONSE_SCHEMA_V3 => self.reuse_contract.is_legacy(),
            DAEMON_SEARCH_RESPONSE_SCHEMA_V4 => {
                self.reuse_contract == DaemonSearchReuseContract::default()
            }
            _ => {
                return Err(format!(
                    "result schema must equal `{DAEMON_SEARCH_RESPONSE_SCHEMA_V3}` or `{DAEMON_SEARCH_RESPONSE_SCHEMA_V4}`"
                ));
            }
        };
        if !contract_matches_schema {
            return Err("daemon search reuse contract drifted".to_owned());
        }
        let response = self
            .response
            .as_object()
            .ok_or_else(|| "daemon search response must be an object".to_owned())?;
        if response.len() != 4
            || !["schema", "success", "data", "degraded"]
                .iter()
                .all(|field| response.contains_key(*field))
        {
            return Err("canonical daemon search response field set drifted".to_owned());
        }
        if response.get("schema").and_then(serde_json::Value::as_str)
            != Some(crate::models::RESPONSE_SCHEMA_V2)
        {
            return Err("canonical daemon search response schema drifted".to_owned());
        }
        if response.get("success").and_then(serde_json::Value::as_bool) != Some(true)
            || !response
                .get("data")
                .is_some_and(serde_json::Value::is_object)
            || !response
                .get("degraded")
                .is_some_and(serde_json::Value::is_array)
        {
            return Err("canonical daemon search response shape drifted".to_owned());
        }
        validate_canonical_degradations(
            response
                .get("degraded")
                .ok_or_else(|| "canonical daemon search degraded list missing".to_owned())?,
        )?;
        validate_canonical_search_data(
            response
                .get("data")
                .ok_or_else(|| "canonical daemon search data missing".to_owned())?,
        )?;
        if let Some(performance) = self.performance.as_ref() {
            validate_search_performance_explain(performance)?;
        }
        self.timing.validate()
    }

    /// Split the validated payload into canonical renderings and diagnostics.
    pub fn into_renderings(self) -> Result<DaemonSearchRenderings, String> {
        Ok(DaemonSearchRenderings {
            response: self.response,
            performance: self.performance,
            human: self.human,
            reuse_contract: serde_json::to_value(self.reuse_contract).map_err(|error| {
                format!("daemon search reuse contract could not encode: {error}")
            })?,
            timing: serde_json::to_value(self.timing)
                .map_err(|error| format!("daemon search timing could not encode: {error}"))?,
        })
    }
}

fn validate_search_performance_explain(value: &serde_json::Value) -> Result<(), String> {
    validate_exact_object_fields(
        value,
        "daemon search performance",
        &["schema", "success", "data"],
        &[],
    )?;
    if value.get("schema").and_then(serde_json::Value::as_str)
        != Some(PERFORMANCE_EXPLAIN_SCHEMA_V1)
        || value.get("success").and_then(serde_json::Value::as_bool) != Some(true)
    {
        return Err("daemon search performance envelope drifted".to_owned());
    }
    let data = value
        .get("data")
        .ok_or_else(|| "daemon search performance data missing".to_owned())?;
    validate_exact_object_fields(
        data,
        "daemon search performance data",
        &[
            "command",
            "query",
            "queryPlan",
            "profileRuntime",
            "dbReads",
            "search",
            "timings",
            "pack",
            "cache",
            "graph",
            "fallbacks",
            "redaction",
        ],
        &[],
    )?;
    if data.get("command").and_then(serde_json::Value::as_str) != Some("search") {
        return Err("daemon search performance command drifted".to_owned());
    }
    validate_search_performance_query(
        data.get("query")
            .ok_or_else(|| "daemon search performance query missing".to_owned())?,
    )?;
    validate_search_performance_query_plan(
        data.get("queryPlan")
            .ok_or_else(|| "daemon search performance queryPlan missing".to_owned())?,
    )?;
    validate_search_performance_runtime_profile(
        data.get("profileRuntime")
            .ok_or_else(|| "daemon search performance profileRuntime missing".to_owned())?,
    )?;
    validate_search_performance_db_reads(
        data.get("dbReads")
            .ok_or_else(|| "daemon search performance dbReads missing".to_owned())?,
    )?;
    validate_search_performance_search(
        data.get("search")
            .ok_or_else(|| "daemon search performance search missing".to_owned())?,
    )?;
    validate_search_performance_timings(
        data.get("timings")
            .ok_or_else(|| "daemon search performance timings missing".to_owned())?,
        "daemon search performance timings",
    )?;
    for field in ["pack", "cache", "graph"] {
        validate_search_performance_not_used(
            data.get(field)
                .ok_or_else(|| format!("daemon search performance {field} missing"))?,
            field,
        )?;
    }
    let fallbacks = data
        .get("fallbacks")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "daemon search performance fallbacks must be an array".to_owned())?;
    for (index, fallback) in fallbacks.iter().enumerate() {
        validate_exact_object_fields(
            fallback,
            &format!("daemon search performance fallback {index}"),
            &["code", "severity", "message", "sources"],
            &[],
        )?;
        if !fallback
            .get("code")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|code| !code.is_empty())
            || !matches!(
                fallback.get("severity").and_then(serde_json::Value::as_str),
                Some("info" | "low" | "warning" | "medium" | "high" | "critical")
            )
            || fallback.get("message").and_then(serde_json::Value::as_str)
                != Some(PERFORMANCE_FALLBACK_REDACTED_MESSAGE)
            || fallback.get("sources") != Some(&serde_json::json!(["search"]))
        {
            return Err(format!(
                "daemon search performance fallback {index} field types or values drifted"
            ));
        }
    }
    validate_search_performance_redaction(
        data.get("redaction")
            .ok_or_else(|| "daemon search performance redaction missing".to_owned())?,
    )?;
    Ok(())
}

fn validate_search_performance_query(value: &serde_json::Value) -> Result<(), String> {
    validate_exact_object_fields(
        value,
        "daemon search performance query",
        &["textIncluded", "lengthBytes", "fingerprint"],
        &[],
    )?;
    if value
        .get("textIncluded")
        .and_then(serde_json::Value::as_bool)
        != Some(false)
        || !value.get("lengthBytes").is_some_and(is_json_unsigned)
        || !value
            .get("fingerprint")
            .and_then(serde_json::Value::as_str)
            .is_some_and(valid_blake3_fingerprint)
    {
        return Err("daemon search performance query field types or values drifted".to_owned());
    }
    Ok(())
}

fn valid_blake3_fingerprint(value: &str) -> bool {
    value.strip_prefix("blake3:").is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    })
}

fn validate_search_performance_query_plan(value: &serde_json::Value) -> Result<(), String> {
    const REQUIRED: &[&str] = &[
        "retrievalMode",
        "requestedLimit",
        "candidateBudget",
        "usesEmbeddings",
        "scoreExplanationsRequested",
        "sourceModeRequested",
        "sourceModeApplied",
        "strictSourceMode",
        "fallbackApplied",
        "memoryScope",
        "strictScope",
    ];
    validate_exact_object_fields(value, "daemon search performance queryPlan", REQUIRED, &[])?;
    let string_is = |field: &str, allowed: &[&str]| {
        value
            .get(field)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|actual| allowed.contains(&actual))
    };
    if !string_is("retrievalMode", &["instant", "default", "quality"])
        || !string_is(
            "sourceModeRequested",
            &["lexical_only", "semantic_only", "hybrid"],
        )
        || !string_is(
            "sourceModeApplied",
            &["lexical_only", "semantic_only", "hybrid"],
        )
        || !string_is(
            "memoryScope",
            &["self", "team", "global", "workspace", "verified", "swarm"],
        )
        || !["requestedLimit", "candidateBudget"]
            .iter()
            .all(|field| value.get(*field).is_some_and(is_json_unsigned))
        || ![
            "usesEmbeddings",
            "scoreExplanationsRequested",
            "strictSourceMode",
            "fallbackApplied",
            "strictScope",
        ]
        .iter()
        .all(|field| value.get(*field).is_some_and(serde_json::Value::is_boolean))
    {
        return Err("daemon search performance queryPlan field types or values drifted".to_owned());
    }
    Ok(())
}

fn validate_search_performance_runtime_profile(value: &serde_json::Value) -> Result<(), String> {
    validate_exact_object_fields(
        value,
        "daemon search performance profileRuntime",
        &["schema", "activeProfile", "source", "budgets"],
        &[],
    )?;
    if value.get("schema").and_then(serde_json::Value::as_str)
        != Some(crate::core::profile::RUNTIME_PROFILE_SCHEMA_V1)
        || !matches!(
            value
                .get("activeProfile")
                .and_then(serde_json::Value::as_str),
            Some("constrained" | "portable" | "workstation" | "swarm")
        )
        || !value
            .get("source")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|source| !source.is_empty())
    {
        return Err(
            "daemon search performance profileRuntime field types or values drifted".to_owned(),
        );
    }
    let budgets = value
        .get("budgets")
        .ok_or_else(|| "daemon search performance profileRuntime.budgets missing".to_owned())?;
    validate_exact_object_fields(
        budgets,
        "daemon search performance profileRuntime.budgets",
        &[
            "search",
            "pack",
            "cache",
            "writeSpool",
            "steward",
            "verification",
            "diagnostics",
        ],
        &[],
    )?;
    validate_performance_unsigned_object(
        budgets.get("cache"),
        "daemon search performance profileRuntime.budgets.cache",
        &["memoryCapMb", "entryCap", "hotsetPrewarmLimit"],
    )?;
    validate_performance_unsigned_object(
        budgets.get("writeSpool"),
        "daemon search performance profileRuntime.budgets.writeSpool",
        &["queueCap", "batchCap", "retryBudget"],
    )?;

    let search = required_performance_object(
        budgets.get("search"),
        "daemon search performance profileRuntime.budgets.search",
        &[
            "candidateLimit",
            "concurrentIndexReaders",
            "staleIndexTolerance",
        ],
    )?;
    if !["candidateLimit", "concurrentIndexReaders"]
        .iter()
        .all(|field| search.get(*field).is_some_and(is_json_unsigned))
        || !matches!(
            search
                .get("staleIndexTolerance")
                .and_then(serde_json::Value::as_str),
            Some("strict" | "repair_hint")
        )
    {
        return Err("daemon search performance profileRuntime.budgets.search drifted".to_owned());
    }

    let pack = required_performance_object(
        budgets.get("pack"),
        "daemon search performance profileRuntime.budgets.pack",
        &["maxTokens", "maxCandidateMemories", "explanationVerbosity"],
    )?;
    if !["maxTokens", "maxCandidateMemories"]
        .iter()
        .all(|field| pack.get(*field).is_some_and(is_json_unsigned))
        || !matches!(
            pack.get("explanationVerbosity")
                .and_then(serde_json::Value::as_str),
            Some("standard" | "full")
        )
    {
        return Err("daemon search performance profileRuntime.budgets.pack drifted".to_owned());
    }

    let steward = required_performance_object(
        budgets.get("steward"),
        "daemon search performance profileRuntime.budgets.steward",
        &["maintenanceWindowMs", "graphRefreshBudget", "daemonPrewarm"],
    )?;
    if !["maintenanceWindowMs", "graphRefreshBudget"]
        .iter()
        .all(|field| steward.get(*field).is_some_and(is_json_unsigned))
        || !steward
            .get("daemonPrewarm")
            .is_some_and(serde_json::Value::is_boolean)
    {
        return Err("daemon search performance profileRuntime.budgets.steward drifted".to_owned());
    }

    let verification = required_performance_object(
        budgets.get("verification"),
        "daemon search performance profileRuntime.budgets.verification",
        &[
            "recipe",
            "targetDirPosture",
            "timeoutClass",
            "heavyStrategy",
        ],
    )?;
    for (field, allowed) in [
        ("recipe", &["quick", "workspace", "full"][..]),
        ("targetDirPosture", &["shared", "isolated"][..]),
        ("timeoutClass", &["short", "standard", "extended"][..]),
        (
            "heavyStrategy",
            &["manual", "rch_preferred", "rch_default"][..],
        ),
    ] {
        if !verification
            .get(field)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| allowed.contains(&value))
        {
            return Err(format!(
                "daemon search performance profileRuntime.budgets.verification.{field} drifted"
            ));
        }
    }

    let diagnostics = required_performance_object(
        budgets.get("diagnostics"),
        "daemon search performance profileRuntime.budgets.diagnostics",
        &["supportBundleProfile", "redaction"],
    )?;
    if !diagnostics
        .get("supportBundleProfile")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|value| ["minimal", "standard", "full"].contains(&value))
        || !diagnostics
            .get("redaction")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|value| ["strict", "policy_applied"].contains(&value))
    {
        return Err(
            "daemon search performance profileRuntime.budgets.diagnostics drifted".to_owned(),
        );
    }
    Ok(())
}

fn validate_search_performance_search(value: &serde_json::Value) -> Result<(), String> {
    const FIELDS: &[&str] = &[
        "status",
        "returnedHits",
        "sourceCounts",
        "scoreDistribution",
        "fieldCoverage",
        "errors",
        "elapsed",
        "timings",
    ];
    validate_exact_object_fields(value, "daemon search performance search", FIELDS, &[])?;
    if !matches!(
        value.get("status").and_then(serde_json::Value::as_str),
        Some("success" | "no_results" | "index_not_found" | "index_error")
    ) || !value.get("returnedHits").is_some_and(is_json_unsigned)
        || !value
            .get("errors")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|errors| errors.iter().all(serde_json::Value::is_string))
    {
        return Err("daemon search performance search field types or values drifted".to_owned());
    }
    validate_performance_unsigned_object(
        value.get("sourceCounts"),
        "daemon search performance search.sourceCounts",
        &[
            "lexical",
            "semanticFast",
            "semanticQuality",
            "hybrid",
            "reranked",
        ],
    )?;
    validate_performance_optional_number_object(
        value.get("scoreDistribution"),
        "daemon search performance search.scoreDistribution",
        &["top", "min", "max", "mean"],
    )?;
    validate_performance_unsigned_object(
        value.get("fieldCoverage"),
        "daemon search performance search.fieldCoverage",
        &[
            "fastScoreCount",
            "qualityScoreCount",
            "lexicalScoreCount",
            "rerankScoreCount",
            "metadataCount",
            "explanationCount",
        ],
    )?;
    validate_search_performance_elapsed(
        value
            .get("elapsed")
            .ok_or_else(|| "daemon search performance search.elapsed missing".to_owned())?,
        "daemon search performance search.elapsed",
        false,
    )?;
    validate_search_performance_timings(
        value
            .get("timings")
            .ok_or_else(|| "daemon search performance search.timings missing".to_owned())?,
        "daemon search performance search.timings",
    )
}

fn validate_search_performance_timings(
    value: &serde_json::Value,
    context: &str,
) -> Result<(), String> {
    let timings = value
        .as_array()
        .ok_or_else(|| format!("{context} must be an array"))?;
    for (index, timing) in timings.iter().enumerate() {
        validate_search_performance_elapsed(timing, &format!("{context}[{index}]"), true)?;
    }
    Ok(())
}

fn validate_search_performance_elapsed(
    value: &serde_json::Value,
    context: &str,
    named: bool,
) -> Result<(), String> {
    let required = if named {
        &["elapsedMs", "elapsedMsBucket", "nondeterministic", "name"][..]
    } else {
        &["elapsedMs", "elapsedMsBucket", "nondeterministic"][..]
    };
    validate_exact_object_fields(value, context, required, &[])?;
    if !value
        .get("elapsedMs")
        .and_then(serde_json::Value::as_f64)
        .is_some_and(|elapsed| elapsed.is_finite() && elapsed >= 0.0)
        || !matches!(
            value
                .get("elapsedMsBucket")
                .and_then(serde_json::Value::as_str),
            Some(
                "lt_1ms"
                    | "1_9ms"
                    | "10_49ms"
                    | "50_99ms"
                    | "100_499ms"
                    | "500_999ms"
                    | "gte_1000ms"
            )
        )
        || value
            .get("nondeterministic")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
        || named
            && !value
                .get("name")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|name| !name.is_empty())
    {
        return Err(format!("{context} field types or values drifted"));
    }
    Ok(())
}

fn required_performance_object<'a>(
    value: Option<&'a serde_json::Value>,
    context: &str,
    fields: &[&str],
) -> Result<&'a serde_json::Map<String, serde_json::Value>, String> {
    let value = value.ok_or_else(|| format!("{context} missing"))?;
    validate_exact_object_fields(value, context, fields, &[])?;
    value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))
}

fn validate_performance_unsigned_object(
    value: Option<&serde_json::Value>,
    context: &str,
    fields: &[&str],
) -> Result<(), String> {
    let object = required_performance_object(value, context, fields)?;
    if fields
        .iter()
        .all(|field| object.get(*field).is_some_and(is_json_unsigned))
    {
        Ok(())
    } else {
        Err(format!("{context} field types drifted"))
    }
}

fn validate_performance_optional_number_object(
    value: Option<&serde_json::Value>,
    context: &str,
    fields: &[&str],
) -> Result<(), String> {
    let object = required_performance_object(value, context, fields)?;
    if fields.iter().all(|field| {
        object.get(*field).is_some_and(|value| {
            value.is_null() || value.as_f64().is_some_and(|number| number.is_finite())
        })
    }) {
        Ok(())
    } else {
        Err(format!("{context} field types drifted"))
    }
}

fn is_json_unsigned(value: &serde_json::Value) -> bool {
    json_number_to_u64(value).is_some()
}

fn validate_search_performance_db_reads(value: &serde_json::Value) -> Result<(), String> {
    const FIELDS: &[&str] = &[
        "indexStatusChecks",
        "memoryReads",
        "tagReads",
        "artifactLinkReads",
    ];
    validate_exact_object_fields(value, "daemon search performance dbReads", FIELDS, &[])?;
    if FIELDS
        .iter()
        .all(|field| value.get(*field).is_some_and(is_json_unsigned))
    {
        Ok(())
    } else {
        Err("daemon search performance dbReads field types drifted".to_owned())
    }
}

fn validate_search_performance_not_used(
    value: &serde_json::Value,
    field: &str,
) -> Result<(), String> {
    let context = format!("daemon search performance {field}");
    validate_exact_object_fields(value, &context, &["status", "reason"], &[])?;
    if value.get("status").and_then(serde_json::Value::as_str) != Some("not_used")
        || !value
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|reason| !reason.is_empty())
    {
        return Err(format!("{context} field types or values drifted"));
    }
    Ok(())
}

fn validate_search_performance_redaction(value: &serde_json::Value) -> Result<(), String> {
    validate_exact_object_fields(
        value,
        "daemon search performance redaction",
        &["memoryContentIncluded", "queryTextIncluded", "safeFields"],
        &[],
    )?;
    if value
        .get("memoryContentIncluded")
        .and_then(serde_json::Value::as_bool)
        != Some(false)
        || value
            .get("queryTextIncluded")
            .and_then(serde_json::Value::as_bool)
            != Some(false)
        || value.get("safeFields")
            != Some(&serde_json::json!([
                "counts",
                "elapsedMs",
                "elapsedMsBucket",
                "status",
                "fingerprints",
                "degradationCodes"
            ]))
    {
        return Err("daemon search performance redaction contract drifted".to_owned());
    }
    Ok(())
}

fn daemon_search_human_summary(report: &SearchReport, response_data: &serde_json::Value) -> String {
    let large_gap_active = response_data
        .pointer("/indexFreshness/largeGap")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let large_gap_advisory_emitted = response_data
        .get("degraded")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("code").and_then(serde_json::Value::as_str)
                    == Some("search_index_large_gap")
            })
        });
    if large_gap_advisory_emitted {
        return report.human_summary();
    }

    let mut visible_report = report.clone();
    visible_report.degraded.retain(|entry| {
        entry.code != "search_index_large_gap"
            && !(large_gap_active && entry.code == "search_index_stale")
    });
    visible_report.human_summary()
}

fn daemon_search_degraded_codes(result: &DaemonSearchResult) -> Vec<String> {
    result
        .response
        .get("degraded")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("code").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
        .collect()
}

fn validate_canonical_degradations(degraded: &serde_json::Value) -> Result<(), String> {
    const REQUIRED: &[&str] = &["code", "severity", "message"];
    const OPTIONAL: &[&str] = &["repair", "repairKind", "sources", "details"];
    let entries = degraded
        .as_array()
        .ok_or_else(|| "canonical daemon search degraded list must be an array".to_owned())?;
    for (index, entry) in entries.iter().enumerate() {
        let context = format!("canonical daemon search degraded[{index}]");
        validate_exact_object_fields(entry, &context, REQUIRED, OPTIONAL)?;
        let object = entry
            .as_object()
            .ok_or_else(|| format!("{context} must be an object"))?;
        if !["code", "message"]
            .iter()
            .all(|field| object.get(*field).is_some_and(serde_json::Value::is_string))
        {
            return Err(format!("{context} code and message must be strings"));
        }
        if !matches!(
            object.get("severity").and_then(serde_json::Value::as_str),
            Some("info" | "low" | "warning" | "medium" | "high" | "critical")
        ) {
            return Err(format!("{context} severity drifted"));
        }
        if object.get("repair").is_some_and(|value| !value.is_string())
            || object.get("repairKind").is_some_and(|value| {
                !matches!(
                    value.as_str(),
                    Some("actionable" | "template" | "placeholder" | "unknown" | "empty")
                )
            })
            || object.get("sources").is_some_and(|value| {
                !value
                    .as_array()
                    .is_some_and(|sources| sources.iter().all(serde_json::Value::is_string))
            })
            || object
                .get("details")
                .is_some_and(|value| !value.is_object())
        {
            return Err(format!("{context} optional field shape drifted"));
        }
    }
    Ok(())
}

fn validate_exact_object_fields(
    value: &serde_json::Value,
    context: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<(), String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("{context} must be an object"))?;
    if let Some(missing) = required.iter().find(|field| !object.contains_key(**field)) {
        return Err(format!("{context} is missing required field `{missing}`"));
    }
    if let Some(unknown) = object
        .keys()
        .find(|field| !required.contains(&field.as_str()) && !optional.contains(&field.as_str()))
    {
        return Err(format!("{context} contains unknown field `{unknown}`"));
    }
    Ok(())
}

fn validate_canonical_search_data(data: &serde_json::Value) -> Result<(), String> {
    const REQUIRED: &[&str] = &[
        "command",
        "status",
        "embed_backend",
        "query",
        "request",
        "scopeStats",
        "results",
        "consensus",
        "conflicts",
        "resultCount",
        "elapsedMs",
        "metrics",
        "rerank",
        "profileRuntime",
        "errors",
        "degraded",
    ];
    validate_exact_object_fields(
        data,
        "canonical search data",
        REQUIRED,
        &["queryAssist", "resultPath", "indexFreshness"],
    )?;
    if data.get("command").and_then(serde_json::Value::as_str) != Some("search") {
        return Err("canonical search data command drifted".to_owned());
    }
    if !matches!(
        data.get("status").and_then(serde_json::Value::as_str),
        Some("success" | "no_results" | "index_not_found" | "index_error")
    ) {
        return Err("canonical search data status drifted".to_owned());
    }
    if !matches!(
        data.get("embed_backend")
            .and_then(serde_json::Value::as_str),
        // remote_api: a configured remote embedder executed the query (3889069d2).
        Some("neural_local" | "remote_api" | "hash_fallback")
    ) {
        return Err("canonical search embed_backend drifted".to_owned());
    }
    if !data.get("query").is_some_and(serde_json::Value::is_string)
        || !["request", "scopeStats", "metrics", "profileRuntime"]
            .iter()
            .all(|field| data.get(*field).is_some_and(serde_json::Value::is_object))
        || !["consensus", "conflicts", "errors", "degraded"]
            .iter()
            .all(|field| data.get(*field).is_some_and(serde_json::Value::is_array))
    {
        return Err("canonical search nested data shape drifted".to_owned());
    }
    validate_canonical_search_rerank(
        data.get("rerank")
            .ok_or_else(|| "canonical search rerank posture missing".to_owned())?,
    )?;
    if let Some(index_freshness) = data.get("indexFreshness") {
        validate_canonical_search_index_freshness(index_freshness)?;
    }
    let elapsed_ms = data
        .get("elapsedMs")
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| "canonical search elapsedMs must be a number".to_owned())?;
    if !elapsed_ms.is_finite() || elapsed_ms < 0.0 {
        return Err("canonical search elapsedMs must be finite and non-negative".to_owned());
    }
    let results = data
        .get("results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "canonical search results must be an array".to_owned())?;
    let result_count = data
        .get("resultCount")
        .and_then(json_number_to_u64)
        .ok_or_else(|| "canonical search resultCount must be a non-negative integer".to_owned())?;
    if result_count != results.len() as u64 {
        return Err("canonical search resultCount does not match results length".to_owned());
    }
    for (index, result) in results.iter().enumerate() {
        validate_canonical_search_result(result, index)?;
    }
    if data
        .get("queryAssist")
        .is_some_and(|value| !value.is_object())
    {
        return Err("canonical search queryAssist must be an object".to_owned());
    }
    if data
        .get("resultPath")
        .is_some_and(|value| value.as_str() != Some("data.results"))
    {
        return Err("canonical search resultPath drifted".to_owned());
    }
    Ok(())
}

fn validate_canonical_search_index_freshness(value: &serde_json::Value) -> Result<(), String> {
    validate_exact_object_fields(
        value,
        "canonical search indexFreshness",
        &["stale", "largeGap"],
        &["dbGeneration", "indexGeneration", "generationGap"],
    )?;
    if !value
        .get("stale")
        .is_some_and(serde_json::Value::is_boolean)
        || !value
            .get("largeGap")
            .is_some_and(serde_json::Value::is_boolean)
        || ["dbGeneration", "indexGeneration", "generationGap"]
            .iter()
            .any(|field| {
                value
                    .get(*field)
                    .is_some_and(|number| !is_json_unsigned(number))
            })
    {
        return Err("canonical search indexFreshness field types drifted".to_owned());
    }
    Ok(())
}

fn validate_canonical_search_rerank(value: &serde_json::Value) -> Result<(), String> {
    const REQUIRED: &[&str] = &[
        "schema",
        "mode",
        "configured",
        "topK",
        "rerankScoreCount",
        "scoreKind",
        "available",
        "degradedCode",
        "advisory",
        "advisorySummary",
    ];
    validate_exact_object_fields(value, "canonical search rerank posture", REQUIRED, &[])?;
    if value.get("schema").and_then(serde_json::Value::as_str) != Some("ee.rerank_posture.v1")
        || !matches!(
            value.get("mode").and_then(serde_json::Value::as_str),
            Some("reranked" | "fusion_only_degraded" | "fusion_only")
        )
        || !matches!(
            value.get("configured").and_then(serde_json::Value::as_str),
            Some("auto" | "off")
        )
        || !["topK", "rerankScoreCount"]
            .iter()
            .all(|field| value.get(*field).is_some_and(is_json_unsigned))
        || !matches!(
            value.get("scoreKind").and_then(serde_json::Value::as_str),
            Some("reranked" | "rrf_fused")
        )
        || !value
            .get("available")
            .is_some_and(serde_json::Value::is_boolean)
        || !value.get("degradedCode").is_some_and(|code| {
            code.is_null() || code.as_str().is_some_and(|code| !code.is_empty())
        })
    {
        return Err("canonical search rerank posture field types or values drifted".to_owned());
    }

    let advisory = value
        .get("advisory")
        .ok_or_else(|| "canonical search rerank advisory missing".to_owned())?;
    if !advisory.is_null() {
        validate_exact_object_fields(
            advisory,
            "canonical search rerank advisory",
            &[
                "code",
                "severity",
                "permanent",
                "message",
                "repair",
                "resolution",
            ],
            &[],
        )?;
        if !advisory
            .get("code")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|code| !code.is_empty())
            || !matches!(
                advisory.get("severity").and_then(serde_json::Value::as_str),
                Some("info" | "low" | "warning" | "medium" | "high" | "critical")
            )
            || !advisory
                .get("permanent")
                .is_some_and(serde_json::Value::is_boolean)
            || !advisory
                .get("message")
                .is_some_and(serde_json::Value::is_string)
            || !advisory
                .get("repair")
                .is_some_and(|repair| repair.is_null() || repair.is_string())
            || !matches!(
                advisory
                    .get("resolution")
                    .and_then(serde_json::Value::as_str),
                Some("automatic_repair_unavailable" | "retry_or_inspect_local_registry")
            )
        {
            return Err(
                "canonical search rerank advisory field types or values drifted".to_owned(),
            );
        }
    }

    let summary_value = value
        .get("advisorySummary")
        .ok_or_else(|| "canonical search rerank advisorySummary missing".to_owned())?;
    validate_exact_object_fields(
        summary_value,
        "canonical search rerank advisorySummary",
        &[
            "scope",
            "permanent",
            "distinctCount",
            "emittedCount",
            "suppressedCount",
            "sessionOccurrenceCount",
            "sessionSuppressedCount",
        ],
        &[],
    )?;
    let summary = summary_value
        .as_object()
        .ok_or_else(|| "canonical search rerank advisorySummary must be an object".to_owned())?;
    if !matches!(
        summary.get("scope").and_then(serde_json::Value::as_str),
        Some(
            crate::core::search::SEARCH_ADVISORY_SCOPE_INVOCATION
                | crate::core::search::SEARCH_ADVISORY_SCOPE_PROCESS
                | "response",
        )
    ) || !summary
        .get("permanent")
        .is_some_and(|permanent| permanent.is_null() || permanent.is_boolean())
        || ![
            "distinctCount",
            "emittedCount",
            "suppressedCount",
            "sessionOccurrenceCount",
            "sessionSuppressedCount",
        ]
        .iter()
        .all(|field| summary.get(*field).is_some_and(is_json_unsigned))
    {
        return Err(
            "canonical search rerank advisorySummary field types or values drifted".to_owned(),
        );
    }
    Ok(())
}

#[cfg(test)]
fn dispatch_pack_search(
    request: &DaemonRequest,
    shutdown: &AtomicBool,
    read_pools: &DaemonReadPools,
) -> DaemonResponse {
    dispatch_pack_search_with_runtime(request, shutdown, read_pools, None, None)
}

fn dispatch_pack_search_with_runtime(
    request: &DaemonRequest,
    shutdown: &AtomicBool,
    read_pools: &DaemonReadPools,
    request_runtime: Option<&asupersync::runtime::Runtime>,
    search_warm_state: Option<&AtomicU8>,
) -> DaemonResponse {
    if shutdown.load(Ordering::SeqCst) {
        return daemon_search_params_error(request, "daemon is shutting down");
    }
    let params = match DaemonSearchParams::from_value(&request.params) {
        Ok(params) => params,
        Err(message) => return daemon_search_params_error(request, &message),
    };
    let Some(workspace_id) = request.workspace_id.as_deref() else {
        return daemon_search_params_error(request, "authorized workspace_id is missing");
    };
    let require_cached_local = params.require_cached_local_embedder;
    let fail_if_warming = params.fail_if_warming;
    let (options, kind, filters, _) = match params.into_search_parts(workspace_id) {
        Ok(parts) => parts,
        Err(message) => return daemon_search_params_error(request, &message),
    };
    if kind.is_some()
        || !filters.is_empty()
        || matches!(
            options.memory_scope,
            MemoryScope::SelfOnly | MemoryScope::Team
        )
    {
        return daemon_search_params_error(
            request,
            "pack filters and agent-specific scope remain local",
        );
    }
    // This is only an admission hint. Retrieval still proves completeness
    // against a pinned source snapshot before it can bypass model loading.
    let model_free_candidate =
        crate::core::search::current_hybrid_source_fallback_allowed(&options)
            && options.resolve_database_path().exists();
    let warming = fail_if_warming
        && options.execution_source_mode().uses_embeddings()
        && search_warm_state
            .is_some_and(|state| state.load(Ordering::Acquire) == warm_posture::WARMING);
    let model_free_while_warming = warming && require_cached_local && model_free_candidate;
    if warming && !model_free_while_warming {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_WARMING_CODE,
            "daemon search stack is still warming",
        );
    }
    read_pools.retain(&options.resolve_database_path());
    let loaded = if !model_free_while_warming && options.execution_source_mode().uses_embeddings() {
        match crate::core::index::already_loaded_local_embedder_for_workspace(
            &options.workspace_path,
            &options.resolve_database_path(),
        ) {
            Ok(Some(loaded)) => Some(loaded),
            _ if require_cached_local && !model_free_candidate => {
                return DaemonResponse::err(
                    request.request_id.clone(),
                    request.agent_id.clone(),
                    request.workspace_id.clone(),
                    DAEMON_CACHED_LOCAL_EMBEDDER_UNAVAILABLE_CODE,
                    "Read-only pack requires an already-loaded verified local semantic model; use canonical local retrieval or warm the daemon first.",
                );
            }
            _ => None,
        }
    } else {
        None
    };
    let model_free_required = require_cached_local
        && loaded.is_none()
        && options.execution_source_mode().uses_embeddings();
    // Retrieval captures a complete feedback/calibration witness from its
    // source snapshot. The client verifies that witness before any writes;
    // legitimate feedback history does not require a second, cold retrieval.
    // A cold read-only request can use a complete current lexical snapshot,
    // but the core guard must reject every model-requiring execution before
    // model preparation, including a changed publication or incomplete scan.
    let (retrieval, singleflight_degraded_codes) = run_daemon_pack_search(
        &options,
        loaded,
        request_runtime,
        require_cached_local,
        crate::core::singleflight::daemon_search_singleflight_enabled(),
    );
    match retrieval {
        Ok(handoff) if model_free_required && !handoff.supports_read_only_pack() => {
            DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_CACHED_LOCAL_EMBEDDER_UNAVAILABLE_CODE,
                "Read-only pack requires an already-loaded local model or a complete current lexical source snapshot.",
            )
        }
        Ok(handoff) => {
            let mut response = DaemonResponse::ok(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                serde_json::json!({ "schema": DAEMON_PACK_SEARCH_RESPONSE_SCHEMA_V4, "handoff": handoff }),
            );
            for code in singleflight_degraded_codes {
                response = response.with_degraded(code);
            }
            if daemon_response_fits(&response, super::DAEMON_RESPONSE_MAX_BYTES) {
                response
            } else {
                daemon_search_params_error(request, "pack retrieval exceeds the response cap")
            }
        }
        Err(error) => DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_SEARCH_EXECUTION_FAILED_CODE,
            format!("Pack retrieval failed: {error}"),
        ),
    }
}

#[cfg(test)]
fn dispatch_search(
    request: &DaemonRequest,
    shutdown: &AtomicBool,
    search_advisory_session: &Mutex<SearchAdvisorySession>,
    read_pools: &DaemonReadPools,
    defer_advisory_until_socket_write: bool,
) -> DaemonResponse {
    dispatch_search_with_runtime(
        request,
        shutdown,
        search_advisory_session,
        read_pools,
        defer_advisory_until_socket_write,
        None,
        None,
    )
}

fn dispatch_search_with_runtime(
    request: &DaemonRequest,
    shutdown: &AtomicBool,
    search_advisory_session: &Mutex<SearchAdvisorySession>,
    read_pools: &DaemonReadPools,
    defer_advisory_until_socket_write: bool,
    request_runtime: Option<&asupersync::runtime::Runtime>,
    search_warm_state: Option<&AtomicU8>,
) -> DaemonResponse {
    let daemon_total_start = Instant::now();
    if shutdown.load(Ordering::SeqCst) {
        return daemon_shutting_down_response(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
        );
    }
    let params = match DaemonSearchParams::from_value(&request.params) {
        Ok(params) => params,
        Err(message) => return daemon_search_params_error(request, &message),
    };
    if params.require_cached_local_embedder {
        return daemon_search_params_error(
            request,
            "requireCachedLocalEmbedder is supported only by pack retrieval",
        );
    }
    let fail_if_warming = params.fail_if_warming;
    let Some(authorized_workspace_id) = request.workspace_id.as_deref() else {
        return daemon_search_params_error(
            request,
            "authorized envelope `workspace_id` is missing",
        );
    };
    let (options, kind, field_filters, explain_performance) =
        match params.into_search_parts(authorized_workspace_id) {
            Ok(parts) => parts,
            Err(message) => return daemon_search_params_error(request, &message),
        };
    if matches!(
        options.memory_scope,
        MemoryScope::SelfOnly | MemoryScope::Team
    ) {
        // Search scope resolves the executing process's EE_AGENT_NAME. Until
        // caller identity is carried into the canonical scope context, a
        // request agent_id must not silently use the daemon's own identity.
        return daemon_search_params_error(request, "agent-specific memory scopes remain local");
    }
    if fail_if_warming
        && options.execution_source_mode().uses_embeddings()
        && search_warm_state
            .is_some_and(|state| state.load(Ordering::Acquire) == warm_posture::WARMING)
    {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_WARMING_CODE,
            "daemon search stack is still warming",
        );
    }
    read_pools.retain(&options.resolve_database_path());
    // Reuse an already-loaded, workspace-verified local embedder when present
    // (parity with `dispatch_pack_search`) so warm daemon searches skip
    // per-request model registry/disk admission and empty-generation probing,
    // while cold daemons still fall back to canonical preparation.
    let loaded = if options.execution_source_mode().uses_embeddings() {
        crate::core::index::already_loaded_local_embedder_for_workspace(
            &options.workspace_path,
            &options.resolve_database_path(),
        )
        .ok()
        .flatten()
    } else {
        None
    };
    let (search_run, singleflight_degraded_codes) = match run_daemon_search(
        &options,
        kind.as_deref(),
        &field_filters,
        request_runtime,
        loaded,
        crate::core::singleflight::daemon_search_singleflight_enabled(),
    ) {
        Ok(run) => run,
        Err(error) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_SEARCH_EXECUTION_FAILED_CODE,
                format!("ee.daemon.search could not execute canonical search: {error}"),
            );
        }
    };
    let advisory_workspace_id = daemon_search_advisory_workspace_id(&options);
    let performance = explain_performance.then(|| {
        search_run.report.performance_explain_json_with_trace(
            options.speed,
            options.explain,
            &search_run.performance,
        )
    });
    let report = search_run.report;
    let mut pending_delivery =
        PendingSearchAdvisoryDelivery::new(search_advisory_session, &advisory_workspace_id);
    let timing =
        DaemonSearchTiming::from_trace(daemon_total_start.elapsed(), &search_run.performance);
    let mut method_result = {
        let mut advisory_session = search_advisory_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        DaemonSearchResult::from_report_for_delivery(
            &report,
            options.explain,
            &advisory_workspace_id,
            &mut advisory_session,
            pending_delivery.reservation_mut(),
            timing,
            performance,
        )
    };
    method_result.timing.daemon_total =
        DaemonSearchTimingMeasurement::from_duration(daemon_total_start.elapsed());
    let response_degraded_codes = daemon_search_degraded_codes(&method_result);
    let result = match serde_json::to_value(method_result) {
        Ok(result) => result,
        Err(error) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_SEARCH_EXECUTION_FAILED_CODE,
                format!("ee.daemon.search could not encode its response: {error}"),
            );
        }
    };
    let mut response = DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        result,
    );
    for code in response_degraded_codes {
        response = response.with_degraded(code);
    }
    for code in singleflight_degraded_codes {
        response = response.with_degraded(code);
    }
    if !daemon_response_fits(&response, super::DAEMON_RESPONSE_MAX_BYTES) {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_SEARCH_EXECUTION_FAILED_CODE,
            "ee.daemon.search response exceeded the daemon response cap; lower --limit or use canonical in-process search.",
        );
    }
    pending_delivery.finish(response, defer_advisory_until_socket_write)
}

/// Run the canonical search for one daemon request, and return it with any
/// single-flight degraded codes.
///
/// With `coalesce` (`EE_DAEMON_SEARCH_SINGLEFLIGHT`) on, identical concurrent
/// requests share one search (bd-d67os.9). The shared search runs without its
/// retrieval audit and every request then records its own, so coalescing
/// changes how often the search runs and nothing that a request returns or
/// leaves behind. A request whose key cannot be built runs on its own.
fn run_daemon_search(
    options: &SearchOptions,
    kind: Option<&str>,
    field_filters: &[TypedMemoryFieldFilter],
    request_runtime: Option<&asupersync::runtime::Runtime>,
    loaded: Option<crate::core::index::CachedLocalEmbedder>,
    coalesce: bool,
) -> Result<(SearchPerformanceRun, Vec<&'static str>), String> {
    let key = if coalesce {
        daemon_search_singleflight_key(options, kind, field_filters, loaded.as_ref())
    } else {
        None
    };
    let Some(key) = key else {
        return run_search_for_daemon_with_runtime(
            options,
            kind,
            field_filters,
            request_runtime,
            loaded,
            true,
        )
        .map(|run| (run, Vec::new()))
        .map_err(|error| error.to_string());
    };
    let request_start = Instant::now();
    let shared = crate::core::singleflight::run_daemon_search(&key, || {
        run_search_for_daemon_with_runtime(
            options,
            kind,
            field_filters,
            request_runtime,
            loaded,
            false,
        )
        .map_err(|error| error.to_string())
    })
    .map_err(daemon_singleflight_error_message)?;
    let mut run = shared.value;
    run.finish_coalesced_daemon_request(options, request_start);
    Ok((run, shared.degraded_codes))
}

/// Run the pack retrieval for one daemon `pack_search` request, and return it
/// with any single-flight degraded codes.
///
/// With `coalesce` on, identical concurrent requests share one retrieval
/// (bd-d67os.9). Retrieval writes nothing; the requesting client records the
/// audit. Before using a handoff, the client checks its source and calibration
/// witnesses against its own stores. So a follower's client either uses what
/// its own retrieval would have returned or rejects the handoff and retrieves
/// locally if the source changes after its single-flight key was captured.
fn run_daemon_pack_search(
    options: &SearchOptions,
    loaded: Option<crate::core::index::CachedLocalEmbedder>,
    request_runtime: Option<&asupersync::runtime::Runtime>,
    require_cached_local: bool,
    coalesce: bool,
) -> (Result<PackSearchHandoff, String>, Vec<&'static str>) {
    let key = if coalesce {
        daemon_pack_search_singleflight_key(options, require_cached_local, loaded.as_ref())
    } else {
        None
    };
    let retrieve = move || {
        run_pack_search_with_runtime_and_cached_local_embedder(
            options,
            loaded,
            request_runtime,
            require_cached_local,
        )
        .map_err(|error| error.to_string())
    };
    let Some(key) = key else {
        return (retrieve(), Vec::new());
    };
    match crate::core::singleflight::run_daemon_pack_search(&key, retrieve) {
        Ok(shared) => (Ok(shared.value), shared.degraded_codes),
        Err(error) => (Err(daemon_singleflight_error_message(error)), Vec::new()),
    }
}

/// The message a coalesced daemon read reports for a failure. The leader and
/// its followers get the operation's own message, as an uncoalesced request
/// would. A follower that timed out and then failed running the operation
/// itself gets that message prefixed with the fallback it took.
fn daemon_singleflight_error_message(
    error: crate::core::singleflight::SingleFlightError,
) -> String {
    match error {
        crate::core::singleflight::SingleFlightError::LeaderFailed { message, .. } => message,
        other => other.to_string(),
    }
}

/// Bound admission to the separate key-read pool. Its short source snapshot
/// reads generations and feedback, then releases before search/coalescing.
const DAEMON_SEARCH_KEY_ACQUIRE_TIMEOUT: Duration = Duration::from_millis(250);

/// The single-flight key for one daemon search: every `SearchOptions` field,
/// the kind, typed field filters, and the exact already-loaded model identity.
/// Cold embedding requests prepare their model during execution, so they have
/// no model witness yet and must run independently. Lexical execution does not
/// read the model and remains coalescible during warm-up. See
/// [`daemon_read_singleflight_key`] for the remaining source witnesses.
fn daemon_search_singleflight_key(
    options: &SearchOptions,
    kind: Option<&str>,
    field_filters: &[TypedMemoryFieldFilter],
    loaded: Option<&crate::core::index::CachedLocalEmbedder>,
) -> Option<SingleFlightKey> {
    daemon_read_singleflight_key(
        SingleFlightSurface::Search,
        DAEMON_SEARCH_RESPONSE_SCHEMA_V4,
        options,
        &format!("{options:?} kind={kind:?} filters={field_filters:?}"),
        loaded,
    )
}

/// The single-flight key for one daemon pack retrieval: every
/// `SearchOptions` field, whether the request requires a cached local model,
/// and the attestation of the model already loaded for it, since that decides
/// whether retrieval runs semantically. As with search, an unresolved embedding
/// request runs independently. Its response schema keeps it apart from a search
/// with the same options.
fn daemon_pack_search_singleflight_key(
    options: &SearchOptions,
    require_cached_local: bool,
    loaded: Option<&crate::core::index::CachedLocalEmbedder>,
) -> Option<SingleFlightKey> {
    daemon_read_singleflight_key(
        SingleFlightSurface::Context,
        DAEMON_PACK_SEARCH_RESPONSE_SCHEMA_V4,
        options,
        &format!("{options:?} require_cached_local={require_cached_local}"),
        loaded,
    )
}

const DAEMON_CONTEXT_SINGLEFLIGHT_RESPONSE_SCHEMA_V1: &str = "ee.daemon.context.pack.v1";
const DAEMON_CONTEXT_LEADER_DEADLINE_PREFIX: &str = "__ee_daemon_context_leader_deadline__:";
const DAEMON_CONTEXT_LEADER_SHUTDOWN_PREFIX: &str = "__ee_daemon_context_leader_shutdown__:";

/// Build the single-flight key for one `ee.daemon.context` request, or `None`
/// when any input the canonical pack reads cannot be attested safely
/// (bd-daemon-context-coalescing-7uhki).
///
/// Two requests share a pre-persistence pack assembly only when they read the
/// exact same `ContextPackOptions`, workspace store + feedback/quarantine
/// calibration witness, global store witness, published index/vector witness,
/// loaded model attestation, graph and personalization generations, runtime
/// profile, focus state, merged workspace config, and UTC recency minute.
fn daemon_context_singleflight_key(
    options: &ContextPackOptions,
    loaded: Option<&crate::core::index::CachedLocalEmbedder>,
) -> Option<SingleFlightKey> {
    let witnesses = context_pack_coalescing_witnesses(options)?;
    let model = daemon_read_model_witness(&witnesses.search_options, loaded)?;
    let reference_time = witnesses
        .search_options
        .as_of
        .unwrap_or_else(chrono::Utc::now);
    let workspace = daemon_search_store_witness(
        &options.workspace_path,
        &witnesses.search_options.resolve_database_path(),
        reference_time,
    )?;
    let global = daemon_search_global_witness(&witnesses.search_options, reference_time)?;
    let index_dir = witnesses.search_options.resolve_index_dir();
    let (index_generation, publication) = if let Some(model) = model {
        let publication = crate::core::search::coalescible_index_generation(
            &index_dir,
            workspace.generation,
            Some(model.embedder.as_ref()),
        )?;
        (Some(workspace.generation), publication)
    } else {
        (
            crate::core::index::published_index_generation(&index_dir),
            String::new(),
        )
    };
    let attestation = format!("{:?}", model.map(|loaded| &loaded.attestation));
    let merged_config = format!(
        "{:?}",
        crate::core::config_surface::merged_workspace_config(&options.workspace_path)
            .ok()?
            .values
    );
    let recency_minute = if witnesses.search_options.as_of.is_some() {
        "explicit_as_of".to_owned()
    } else {
        crate::search::scoring::recency_unix_minute(reference_time).to_string()
    };
    let request = format!("{options:?}");
    let graph_generation = format!("{:?}", witnesses.graph_generation);
    let personalization_generation = format!("{:?}", witnesses.personalization_generation);
    let legacy_certificate = if witnesses.legacy_selection_certificate {
        "true"
    } else {
        "false"
    };
    let option_pairs = [
        ("request", request.as_str()),
        ("workspace_publication", publication.as_str()),
        ("model", attestation.as_str()),
        (
            "workspace_calibration",
            workspace.calibration_input_identity.as_str(),
        ),
        ("global_witness", global.as_str()),
        ("merged_config", merged_config.as_str()),
        ("graph_generation", graph_generation.as_str()),
        (
            "personalization_generation",
            personalization_generation.as_str(),
        ),
        ("runtime_profile", witnesses.runtime_profile_debug.as_str()),
        ("focus_state", witnesses.focus_state_digest.as_str()),
        ("legacy_selection_certificate", legacy_certificate),
        ("recency_minute", recency_minute.as_str()),
    ];
    let workspace_identity = options.workspace_path.to_string_lossy();
    let mut input = SingleFlightKeyInput::new(
        SingleFlightSurface::Context,
        &workspace_identity,
        workspace.generation,
        DAEMON_CONTEXT_SINGLEFLIGHT_RESPONSE_SCHEMA_V1,
    );
    input.index_generation = index_generation;
    input.query_text = Some(&options.query);
    input.source_mode = Some(options.source_mode.as_str());
    input.option_pairs = &option_pairs;
    Some(SingleFlightKey::from_input(&input))
}

fn encode_daemon_context_leader_error(error: ContextPackError) -> String {
    match error {
        ContextPackError::DeadlineExceeded(reason) => format!(
            "{DAEMON_CONTEXT_LEADER_DEADLINE_PREFIX}{}",
            crate::core::outcome::cancel_message(&reason)
        ),
        ContextPackError::Cancelled(reason) => format!(
            "{DAEMON_CONTEXT_LEADER_SHUTDOWN_PREFIX}{}",
            crate::core::outcome::cancel_message(&reason)
        ),
        other => other.to_string(),
    }
}

/// Run one canonical `ee.daemon.context` pack, coalescing identical concurrent
/// pre-persistence assembly runs (including cold L2 pack-cache misses) when
/// `coalesce` (`EE_DAEMON_SEARCH_SINGLEFLIGHT`) is enabled
/// (bd-daemon-context-coalescing-7uhki).
///
/// Each request retains its own deadline, shutdown signal, pack record, and
/// retrieval/pack audit rows; a follower never inherits a leader's deadline
/// cancellation, and coalescing never alters canonical pack output bytes.
#[allow(clippy::too_many_arguments)]
fn run_daemon_context_pack(
    options: &ContextPackOptions,
    command: &'static str,
    context_started: Instant,
    timeout_ms: Option<u64>,
    deadline: Duration,
    shutdown: &AtomicBool,
    request_runtime: Option<&asupersync::runtime::Runtime>,
    resolved_database_path: &Path,
    coalesce: bool,
) -> Result<(ContextPackPerformanceRun, Vec<&'static str>), ContextPackError> {
    let loaded = if coalesce && options.source_mode != SearchSourceMode::LexicalOnly {
        crate::core::index::already_loaded_local_embedder_for_workspace(
            &options.workspace_path,
            resolved_database_path,
        )
        .ok()
        .flatten()
    } else {
        None
    };
    let key = if coalesce {
        daemon_context_singleflight_key(options, loaded.as_ref())
    } else {
        None
    };
    let Some(key) = key else {
        return run_context_pack_with_runtime_and_performance_controlled(
            options,
            command,
            Some(deadline),
            Some(shutdown),
            request_runtime,
        )
        .map(|run| (run, Vec::new()));
    };
    run_daemon_context_pack_coalesced_with_runner(
        options,
        command,
        context_started,
        timeout_ms,
        deadline,
        shutdown,
        &key,
        |key, caller_budget, shutdown, assemble| {
            crate::core::singleflight::run_daemon_context_coalesced(
                key,
                caller_budget,
                Some(shutdown),
                assemble,
            )
        },
        |opts, cmd, step_deadline, step_shutdown| {
            run_context_pack_coalescible_assembly_controlled(
                opts,
                cmd,
                Some(step_deadline),
                Some(step_shutdown),
                request_runtime,
            )
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn run_daemon_context_pack_coalesced_with_runner<G, A>(
    options: &ContextPackOptions,
    command: &'static str,
    context_started: Instant,
    timeout_ms: Option<u64>,
    deadline: Duration,
    shutdown: &AtomicBool,
    key: &SingleFlightKey,
    join_group: G,
    assemble: A,
) -> Result<(ContextPackPerformanceRun, Vec<&'static str>), ContextPackError>
where
    G: FnOnce(
        &SingleFlightKey,
        Duration,
        &AtomicBool,
        Box<dyn FnOnce() -> Result<ContextPackCoalescedAssembly, String> + '_>,
    ) -> crate::core::singleflight::InterruptibleSingleFlightOutcome<
        ContextPackCoalescedAssembly,
    >,
    A: Fn(
        &ContextPackOptions,
        &'static str,
        Duration,
        &AtomicBool,
    ) -> Result<ContextPackCoalescedAssembly, ContextPackError>,
{
    use crate::core::singleflight::{
        InterruptibleSingleFlightOutcome, SINGLEFLIGHT_FOLLOWER_TIMEOUT_CODE, SingleFlightError,
        SingleFlightRole,
    };

    let outcome = join_group(
        key,
        deadline,
        shutdown,
        Box::new(|| {
            assemble(options, command, deadline, shutdown)
                .map_err(encode_daemon_context_leader_error)
        }),
    );

    let (assembly, allow_l2_store, degraded_codes) = match outcome {
        InterruptibleSingleFlightOutcome::Completed(shared) => {
            let allow_l2_store = shared.role == SingleFlightRole::Leader;
            (shared.value, allow_l2_store, shared.degraded_codes)
        }
        InterruptibleSingleFlightOutcome::FollowerShutdown => {
            return Err(ContextPackError::Cancelled(
                asupersync::CancelReason::shutdown()
                    .with_message("ee.daemon.context cancelled by daemon shutdown while waiting"),
            ));
        }
        InterruptibleSingleFlightOutcome::FollowerTimedOut => {
            if shutdown.load(Ordering::SeqCst) {
                return Err(ContextPackError::Cancelled(
                    asupersync::CancelReason::shutdown()
                        .with_message("ee.daemon.context cancelled by daemon shutdown"),
                ));
            }
            let Some(remaining) = remaining_context_budget(timeout_ms, context_started.elapsed())
            else {
                return Err(ContextPackError::DeadlineExceeded(
                    asupersync::CancelReason::deadline().with_message(
                        "ee.daemon.context deadline expired while waiting for coalesced pack",
                    ),
                ));
            };
            let fallback = assemble(options, command, remaining, shutdown)?;
            (fallback, true, vec![SINGLEFLIGHT_FOLLOWER_TIMEOUT_CODE])
        }
        InterruptibleSingleFlightOutcome::Failed(SingleFlightError::LeaderFailed {
            role,
            message,
            ..
        }) => {
            if let Some(detail) = message.strip_prefix(DAEMON_CONTEXT_LEADER_DEADLINE_PREFIX) {
                if role == SingleFlightRole::Leader {
                    let mut reason = asupersync::CancelReason::deadline();
                    reason.message = Some(detail.to_owned());
                    return Err(ContextPackError::DeadlineExceeded(reason));
                }
                // A follower must never inherit the leader's caller deadline.
                if shutdown.load(Ordering::SeqCst) {
                    return Err(ContextPackError::Cancelled(
                        asupersync::CancelReason::shutdown()
                            .with_message("ee.daemon.context cancelled by daemon shutdown"),
                    ));
                }
                let Some(remaining) =
                    remaining_context_budget(timeout_ms, context_started.elapsed())
                else {
                    return Err(ContextPackError::DeadlineExceeded(
                        asupersync::CancelReason::deadline().with_message(
                            "ee.daemon.context deadline expired after leader timeout",
                        ),
                    ));
                };
                let independent = assemble(options, command, remaining, shutdown)?;
                (independent, true, Vec::new())
            } else if let Some(detail) = message.strip_prefix(DAEMON_CONTEXT_LEADER_SHUTDOWN_PREFIX)
            {
                let mut reason = asupersync::CancelReason::shutdown();
                reason.message = Some(detail.to_owned());
                return Err(ContextPackError::Cancelled(reason));
            } else {
                return Err(ContextPackError::Pack(message));
            }
        }
        InterruptibleSingleFlightOutcome::Failed(other) => {
            return Err(ContextPackError::Pack(other.to_string()));
        }
    };

    if shutdown.load(Ordering::SeqCst) {
        return Err(ContextPackError::Cancelled(
            asupersync::CancelReason::shutdown()
                .with_message("ee.daemon.context cancelled by daemon shutdown"),
        ));
    }
    let Some(remaining) = remaining_context_budget(timeout_ms, context_started.elapsed()) else {
        return Err(ContextPackError::DeadlineExceeded(
            asupersync::CancelReason::deadline()
                .with_message("ee.daemon.context deadline expired before pack persistence"),
        ));
    };
    let run = finish_coalesced_context_pack_request(
        assembly,
        options,
        command,
        allow_l2_store,
        Some(remaining),
        Some(shutdown),
    )?;
    Ok((run, degraded_codes))
}

/// Model witness shared by ordinary search and pack retrieval. The outer
/// `None` declines coalescing: no admitted model describes an embedding read
/// that has not prepared its producer yet. `Some(None)` is a lexical read,
/// whose result cannot depend on an unused model or its warm-up state.
fn daemon_read_model_witness<'a>(
    options: &SearchOptions,
    model: Option<&'a crate::core::index::CachedLocalEmbedder>,
) -> Option<Option<&'a crate::core::index::CachedLocalEmbedder>> {
    if options.execution_source_mode().uses_embeddings() {
        Some(Some(model?))
    } else {
        Some(None)
    }
}

/// The single-flight key for one daemon read, or `None` when something the
/// key needs cannot be read, in which case the request runs on its own.
///
/// Two requests may share a read only when it would have answered both the
/// same, so the key carries everything the read uses:
/// - `request`: the caller's `Debug` rendering of its parameters. `Debug`
///   picks up a field added to `SearchOptions` later without anyone
///   remembering to add it here. The key is process-local and never stored,
///   so that format need not be stable across versions;
/// - the stores: the workspace store's generation, the user-global store's
///   when the read may use it, and the published index generation. A write
///   or rebuild that lands before a request arrives therefore keys it apart
///   from a read that started earlier;
/// - the exact workspace vector publication and loaded model for embedding reads,
///   including rebuilds at an unchanged source generation;
/// - complete feedback and calibration identities from each store's pinned
///   source snapshot, including in-place edits that advance no generation;
/// - the merged config, which no generation covers.
fn daemon_read_singleflight_key(
    surface: SingleFlightSurface,
    response_schema: &str,
    options: &SearchOptions,
    request: &str,
    loaded: Option<&crate::core::index::CachedLocalEmbedder>,
) -> Option<SingleFlightKey> {
    let model = daemon_read_model_witness(options, loaded)?;
    let reference_time = options.as_of.unwrap_or_else(chrono::Utc::now);
    let workspace = daemon_search_store_witness(
        &options.workspace_path,
        &options.resolve_database_path(),
        reference_time,
    )?;
    let global = daemon_search_global_witness(options, reference_time)?;
    let index_dir = options.resolve_index_dir();
    let (index_generation, publication) = if let Some(model) = model {
        let publication = crate::core::search::coalescible_index_generation(
            &index_dir,
            workspace.generation,
            Some(model.embedder.as_ref()),
        )?;
        (Some(workspace.generation), publication)
    } else {
        (
            crate::core::index::published_index_generation(&index_dir),
            String::new(),
        )
    };
    let attestation = format!("{:?}", model.map(|loaded| &loaded.attestation));
    let config = crate::core::config_surface::merged_workspace_config(&options.workspace_path)
        .ok()?
        .values;

    let config = format!("{config:?}");
    let option_pairs = [
        ("request", request),
        ("workspace_publication", publication.as_str()),
        ("model", attestation.as_str()),
        (
            "workspace_calibration",
            workspace.calibration_input_identity.as_str(),
        ),
        ("global_witness", global.as_str()),
        ("merged_config", config.as_str()),
    ];
    let workspace_identity = options.workspace_path.to_string_lossy();
    let mut input = SingleFlightKeyInput::new(
        surface,
        &workspace_identity,
        workspace.generation,
        response_schema,
    );
    input.index_generation = index_generation;
    input.query_text = Some(&options.query);
    input.source_mode = Some(options.source_mode.as_str());
    input.option_pairs = &option_pairs;
    Some(SingleFlightKey::from_input(&input))
}

#[derive(Debug, Eq, PartialEq)]
struct DaemonSearchStoreWitness {
    generation: u64,
    calibration_input_identity: String,
}

/// Capture the source and, for a best-effort hybrid read, the exact current
/// vector publication. A write to index files need not advance the DB
/// watermark. Refusal of a witness runs the read independently.
fn daemon_search_global_witness(
    options: &SearchOptions,
    reference_time: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    if options.no_global
        || options.query.trim().is_empty()
        || !crate::core::search::global_store_participates_in_scope(options.memory_scope)
    {
        return Some("not_requested".to_owned());
    }
    let paths = crate::core::global_store::default_global_store_paths_from_env().ok()?;
    if !paths.database_path.try_exists().ok()? {
        return Some("absent".to_owned());
    }
    let policy = crate::config::workspace_memory_policy(&options.workspace_path).ok()?;
    if !policy.participate.unwrap_or(true) || !policy.include_global.unwrap_or(true) {
        // Admission may report a disabled store's presence. Its contents
        // cannot affect this response, including its feedback ledger.
        return Some("disabled".to_owned());
    }

    let store = daemon_search_store_witness(&paths.root, &paths.database_path, reference_time)?;
    let mode = options.execution_source_mode();
    if !mode.uses_embeddings() {
        return Some(format!("lexical {store:?}"));
    }
    if mode != SearchSourceMode::Hybrid || options.strict_source_mode {
        // Producer-constrained selection may skip the live directory for an
        // independently retained producer. A live-only witness cannot key it.
        return None;
    }
    let publication = crate::core::search::coalescible_index_generation(
        &paths.index_dir,
        store.generation,
        None,
    )?;
    Some(format!("hybrid {store:?} {publication}"))
}

/// Read a store's generation and complete calibration authority together, or
/// return no witness when either cannot be established.
///
/// It reads through a pool of its own. The search pins its snapshot on
/// another pool for as long as it runs, and waiting on that pool would hold
/// every follower back until its leader had finished. The key's pin is always
/// released here; no connection survives into the leader/follower wait.
fn daemon_search_store_witness(
    workspace_path: &Path,
    database_path: &Path,
    reference_time: chrono::DateTime<chrono::Utc>,
) -> Option<DaemonSearchStoreWitness> {
    if !database_path.try_exists().ok()? {
        return None;
    }
    let pool = registered_process_read_pool(
        DatabaseConfig::file(database_path.to_path_buf()),
        PoolConfig::default_single().with_acquire_timeout(DAEMON_SEARCH_KEY_ACQUIRE_TIMEOUT),
    );
    let snapshot = pool.pin_snapshot().ok()?;
    let connection = snapshot.checked_connection().ok()?;
    crate::core::workspace::addressed_workspace_row(connection, workspace_path, database_path)
        .ok()?;
    let generation = connection.total_workspace_generation().ok()?;
    let calibration_input_identity = crate::core::search::search_calibration_input_identity(
        workspace_path,
        database_path,
        connection,
        reference_time,
    )?;
    snapshot.commit().ok()?;
    Some(DaemonSearchStoreWitness {
        generation,
        calibration_input_identity,
    })
}

fn daemon_search_advisory_workspace_id(options: &SearchOptions) -> String {
    let database_path = options.resolve_database_path();
    // The dispatch retains this store's pools. Reuse the same nonblocking
    // configuration as cached-model admission, without keeping a source snapshot
    // or caching a workspace identity across database replacement/rebinding.
    let pool = registered_process_read_pool(
        DatabaseConfig::file(database_path.clone()),
        PoolConfig::default_single().with_acquire_timeout(Duration::ZERO),
    );
    let Ok(connection) = pool.acquire() else {
        // Request decoding already canonicalized the authorized workspace path.
        // Advisory bookkeeping is best-effort; it must not reopen storage after
        // a failed checkout or turn a successful search into an error.
        return crate::core::workspace::stable_workspace_id(&options.workspace_path);
    };
    crate::core::search::bound_search_workspace_id(
        &options.workspace_path,
        Some(&database_path),
        Some(&connection),
    )
}

fn daemon_response_fits(response: &DaemonResponse, max_bytes: usize) -> bool {
    serde_json::to_vec(response).is_ok_and(|encoded| encoded.len() <= max_bytes)
}

fn daemon_search_params_error(request: &DaemonRequest, message: &str) -> DaemonResponse {
    DaemonResponse::err(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        DAEMON_SEARCH_PARAMS_INVALID_CODE,
        format!("invalid ee.daemon.search params: {message}"),
    )
}

/// Per-connection carrier for the write-routing path (Inc 2, bd-wx6ou.3): the
/// daemon's shared asupersync runtime plus a clone of the long-lived
/// write-owner actor's submit handle. Cloned into each connection worker so
/// `dispatch_write` can submit a `WriteOperation` and `block_on` the resulting
/// `WriteResult`. `Runtime` is `Send + Sync` (it wraps `Arc<RuntimeInner>`), so
/// `Arc<Runtime>` shares safely across the accept/connection threads.
#[derive(Clone)]
struct DaemonWriteRouter {
    runtime: Arc<asupersync::runtime::Runtime>,
    handle: crate::core::write_owner::WriteHandle,
}

impl std::fmt::Debug for DaemonWriteRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The runtime and write handle have no meaningful Debug; this exists
        // only so `DaemonDispatchPolicy` can keep deriving Debug.
        f.debug_struct("DaemonWriteRouter").finish_non_exhaustive()
    }
}

/// Parsed `ee.daemon.write` params: the inputs `remember_memory` needs, carried
/// over the socket. Owns its strings so `RememberMemoryOptions` can borrow them.
/// This RPC supports the fields below; it is not automatic CLI remember routing.
///
/// Serde is derived (snake_case) so these params can ride through the
/// long-lived write-owner actor as a `WriteOperation::Custom` payload (Inc 2,
/// bd-wx6ou.3): the low-level `WriteOperation::MemoryCreate` variant lacks the
/// `confidence`/`workflow_id`/`auto_link`/`propose_candidates` fields a faithful
/// `ee remember` needs, so we carry the whole owned params object instead.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct DaemonWriteParams {
    workspace_path: PathBuf,
    content: String,
    level: String,
    kind: String,
    tags: Option<String>,
    confidence: f32,
    source: Option<String>,
    workflow_id: Option<String>,
    /// Producer identity is supplied by the caller, separately from the
    /// envelope's transport `agent_id`. Omission stays anonymous.
    #[serde(default)]
    agent_name: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    typed_field_assignments: Vec<String>,
    #[serde(default)]
    valid_from: Option<String>,
    #[serde(default)]
    valid_to: Option<String>,
    #[serde(default)]
    dry_run: bool,
    auto_link: bool,
    propose_candidates: bool,
}

impl DaemonWriteParams {
    fn from_value(value: &serde_json::Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "`params` must be a JSON object for ee.daemon.write".to_string())?;
        const FIELDS: &[&str] = &[
            "workspacePath",
            "workspace_path",
            "workspace",
            "content",
            "level",
            "kind",
            "tags",
            "confidence",
            "source",
            "workflow",
            "workflowId",
            "workflow_id",
            "agentName",
            "agent_name",
            "idempotencyKey",
            "idempotency_key",
            "typedFieldAssignments",
            "typed_field_assignments",
            "validFrom",
            "valid_from",
            "validTo",
            "valid_to",
            "dryRun",
            "dry_run",
            "autoLink",
            "auto_link",
            "proposeCandidates",
            "propose_candidates",
        ];
        if let Some(field) = object
            .keys()
            .find(|field| !FIELDS.contains(&field.as_str()))
        {
            return Err(format!("unknown ee.daemon.write field `{field}`"));
        }
        let confidence = match object.get("confidence") {
            None => 0.8,
            Some(value) => value
                .as_f64()
                .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
                .ok_or_else(|| "field `confidence` must be a number between 0 and 1".to_owned())?,
        };
        #[allow(clippy::cast_possible_truncation)]
        let confidence = confidence as f32;
        let params = Self {
            workspace_path: required_path_any(
                object,
                &["workspacePath", "workspace_path", "workspace"],
            )?,
            content: required_string_any(object, &["content"])?,
            level: optional_string_any(object, &["level"])?
                .unwrap_or_else(|| "episodic".to_string()),
            kind: optional_string_any(object, &["kind"])?.unwrap_or_else(|| "fact".to_string()),
            tags: optional_string_any(object, &["tags"])?,
            confidence,
            source: optional_string_any(object, &["source"])?,
            workflow_id: optional_string_any(object, &["workflow", "workflowId", "workflow_id"])?,
            agent_name: Self::normalize_agent_name(optional_string_any(
                object,
                &["agentName", "agent_name"],
            )?)?,
            idempotency_key: Self::normalize_idempotency_key(optional_string_any(
                object,
                &["idempotencyKey", "idempotency_key"],
            )?)?,
            typed_field_assignments: match object
                .get("typedFieldAssignments")
                .or_else(|| object.get("typed_field_assignments"))
            {
                None => Vec::new(),
                Some(value) => serde_json::from_value(value.clone()).map_err(|_| {
                    "field `typedFieldAssignments` must be an array of field assignment strings"
                        .to_owned()
                })?,
            },
            valid_from: optional_string_any(object, &["validFrom", "valid_from"])?,
            valid_to: optional_string_any(object, &["validTo", "valid_to"])?,
            dry_run: optional_bool_any(object, &["dryRun", "dry_run"])?.unwrap_or(false),
            auto_link: optional_bool_any(object, &["autoLink", "auto_link"])?.unwrap_or(true),
            propose_candidates: optional_bool_any(
                object,
                &["proposeCandidates", "propose_candidates"],
            )?
            .unwrap_or(true),
        };
        params.validate_typed_fields_route()?;
        Ok(params)
    }

    fn validate_typed_fields_route(&self) -> Result<(), String> {
        if !self.typed_field_assignments.is_empty() && self.idempotency_key.is_none() {
            return Err(
                "typedFieldAssignments requires idempotencyKey so typed fields use the canonical receipt transaction"
                    .to_owned(),
            );
        }
        Ok(())
    }

    fn normalize_idempotency_key(key: Option<String>) -> Result<Option<String>, String> {
        key.as_deref()
            .map(crate::core::memory::validate_remember_idempotency_key)
            .transpose()
            .map_err(|error| error.message())
    }

    fn normalize_agent_name(agent_name: Option<String>) -> Result<Option<String>, String> {
        // Match EE_AGENT_NAME's trim/empty normalization. The durable trust
        // subclass separates fields with these delimiters, so an explicit
        // caller must also round-trip without injecting another field.
        let agent_name = agent_name
            .map(|agent| agent.trim().to_owned())
            .filter(|agent| !agent.is_empty());
        if agent_name.as_deref().is_some_and(|agent| {
            agent
                .chars()
                .any(|character| matches!(character, ';' | ',' | '|') || character.is_control())
        }) {
            return Err(
                "field `agentName` must not contain semicolons, commas, pipes, or control characters"
                    .to_owned(),
            );
        }
        Ok(agent_name)
    }

    fn options(&self) -> crate::core::memory::RememberMemoryOptions<'_> {
        crate::core::memory::RememberMemoryOptions {
            workspace_path: &self.workspace_path,
            database_path: None,
            content: &self.content,
            workflow_id: self.workflow_id.as_deref(),
            level: &self.level,
            kind: &self.kind,
            tags: self.tags.as_deref(),
            confidence: self.confidence,
            source: self.source.as_deref(),
            allow_secret_mention: false,
            valid_from: self.valid_from.as_deref(),
            valid_to: self.valid_to.as_deref(),
            dry_run: self.dry_run,
            auto_link: self.auto_link,
            propose_candidates: self.propose_candidates,
        }
    }

    fn database_path(&self) -> Result<PathBuf, crate::models::DomainError> {
        daemon_configured_database_path(&self.workspace_path)
    }

    /// `operation_type` tag for the `WriteOperation::Custom` that carries these
    /// params through the write-owner actor (Inc 2).
    const ACTOR_OPERATION_TYPE: &'static str = "ee.daemon.remember";

    /// Serialize into the `WriteOperation::Custom` payload submitted to the
    /// actor. Round-trips with [`DaemonWriteParams::from_payload`].
    fn to_payload(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Reconstruct from a `WriteOperation::Custom` payload inside the actor's
    /// `process_batch`. Errors map to a domain write failure for that op.
    fn from_payload(payload: &serde_json::Value) -> Result<Self, String> {
        let mut params: Self =
            serde_json::from_value(payload.clone()).map_err(|error| error.to_string())?;
        if params.dry_run {
            return Err("dry-run previews must not enter the durable write-owner actor".to_owned());
        }
        if !params.confidence.is_finite() || !(0.0..=1.0).contains(&params.confidence) {
            return Err("field `confidence` must be a number between 0 and 1".to_owned());
        }
        params.agent_name = Self::normalize_agent_name(params.agent_name)?;
        params.idempotency_key = Self::normalize_idempotency_key(params.idempotency_key)?;
        params.validate_typed_fields_route()?;
        Ok(params)
    }
}

/// Bind a write's `params.workspacePath` to the authorized envelope `workspace_id`.
///
/// `ee.daemon.write` and `ee.daemon.write_journal` are classified
/// [`DaemonAuthority::SameUidWorkspace`] and advertised as `same_uid_workspace`
/// by `ee.daemon.capabilities`, but `authorize_daemon_method` only compares the
/// ENVELOPE `workspace_id` against the daemon's bound workspace. The read
/// methods close the loop by additionally binding their own `workspacePath`
/// param — see `DaemonSearchParams::into_search_parts` and the context
/// dispatcher. The write methods did not, so a caller could present an
/// authorized envelope while pointing `params.workspacePath` at any other
/// initialized workspace on the machine: `RememberMemoryOptions.workspace_path`
/// and `database_path()` both derive from that field, so the write landed in
/// the other workspace's database. Same confinement check, applied before
/// anything reaches the write owner.
///
/// This binds the field that selects the DATABASE. A journal payload also
/// carries its own `workspace_id`, which only tags the row inside that
/// database and lives in the stable-id namespace rather than the path
/// namespace the envelope uses, so it is deliberately not compared here.
fn bind_write_workspace_to_authorized(
    request: &DaemonRequest,
    params_workspace_path: &Path,
) -> Result<(), String> {
    let Some(authorized_workspace_id) = request.workspace_id.as_deref() else {
        return Err("authorized envelope `workspace_id` is missing".to_owned());
    };
    let workspace_path = canonical_workspace_path(params_workspace_path, "workspacePath")?;
    let authorized_workspace =
        canonical_workspace_path(Path::new(authorized_workspace_id), "workspace_id")?;
    if workspace_path != authorized_workspace {
        return Err(
            "field `workspacePath` must identify the authorized envelope `workspace_id`".to_owned(),
        );
    }
    Ok(())
}

// The request envelope and exact prepared acknowledgement are admitted
// separately before COMMIT. Their combined size is therefore bounded even
// when caller-supplied envelope IDs or a stored workspace ID are unusually long.
const DAEMON_COMMITTED_MEMORY_ACK_MAX_BYTES: usize = 64 * 1024;

fn daemon_write_response_admission_error(request: &DaemonRequest) -> Option<DaemonResponse> {
    let envelope = DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        serde_json::Value::Null,
    )
    .with_degraded("daemon_write_followup_failed");
    if daemon_response_fits(
        &envelope,
        super::DAEMON_RESPONSE_MAX_BYTES - DAEMON_COMMITTED_MEMORY_ACK_MAX_BYTES,
    ) {
        None
    } else {
        Some(DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_WRITE_PARAMS_INVALID_CODE,
            "Write rejected before commit: envelope IDs leave insufficient room for its durable acknowledgement; shorten request_id or agent_id.",
        ))
    }
}

/// Dispatch `ee.daemon.write`: execute a durable memory write. Both direct and
/// actor paths retain the full write report and distinguish a committed source
/// row from unfinished derived work. RPC-level failures become a `DaemonResponse::err`;
/// a domain-level write failure becomes an `ok` response carrying
/// `{success:false, error:{code,message}}` so the client can distinguish "the
/// daemon could not accept this" from "the write itself failed". bd-wx6ou.2.
fn dispatch_write(
    request: &DaemonRequest,
    write_router: Option<&DaemonWriteRouter>,
) -> DaemonResponse {
    let params = match DaemonWriteParams::from_value(&request.params) {
        Ok(params) => params,
        Err(message) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_WRITE_PARAMS_INVALID_CODE,
                message,
            );
        }
    };
    if let Err(message) = bind_write_workspace_to_authorized(request, &params.workspace_path) {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_WRITE_PARAMS_INVALID_CODE,
            message,
        );
    }
    if let Some(response) = daemon_write_response_admission_error(request) {
        return response;
    }
    if params.dry_run {
        return dispatch_write_preview(request, &params);
    }
    // When the long-lived write-owner actor is hosted (bound workspace), route
    // the write through it so it can coalesce with siblings (Inc 2 wires the
    // path; real batching is Inc 3). Otherwise fall through to the in-process
    // direct path (Inc 1), which is the source of truth and is never removed.
    if let Some(router) = write_router {
        return dispatch_write_via_actor(request, &params, router);
    }
    let operation = crate::core::write_owner::WriteOperation::Custom {
        operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_owned(),
        payload: params.to_payload(),
    };
    daemon_write_response(request, execute_write_operation(&operation))
}

/// Preview through the canonical validation path without submitting an actor
/// operation, opening a writable store, or claiming a committed memory/job.
fn dispatch_write_preview(request: &DaemonRequest, params: &DaemonWriteParams) -> DaemonResponse {
    if params.idempotency_key.is_some() {
        return daemon_write_response(request, execute_keyed_daemon_remember(params));
    }
    let result = (|| {
        let database_path = params.database_path()?;
        let database_path =
            admit_daemon_write_storage(&params.workspace_path, &database_path, true)?;
        let options = crate::core::memory::RememberMemoryOptions {
            database_path: Some(&database_path),
            ..params.options()
        };
        crate::core::memory::remember_memory(&options)
    })()
    .and_then(|mut report| {
        report.producer =
            crate::core::memory::remember_producer_metadata_for_agent(params.agent_name.as_deref());
        let remember =
            serde_json::from_str::<serde_json::Value>(&report.json_output()).map_err(|error| {
                crate::models::DomainError::Storage {
                    message: format!("Could not encode remember preview: {error}"),
                    repair: None,
                }
            })?;
        Ok(serde_json::json!({
            "schema": "ee.daemon.write.v1",
            "success": true,
            "workspaceId": report.workspace_id,
            "workspacePath": report.workspace_path,
            "persisted": false,
            "dryRun": true,
            "indexStatus": report.index_status,
            "reportStatus": "complete",
            "remember": remember,
            "degraded": [],
        }))
    });
    let result = result.unwrap_or_else(|error| {
        serde_json::json!({
            "schema": "ee.daemon.write.v1",
            "success": false,
            "persisted": false,
            "dryRun": true,
            "error": { "code": error.code(), "message": error.message() },
        })
    });
    DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        result,
    )
}

/// Route a parsed write through the long-lived write-owner actor and block the
/// connection thread until the (eventually coalesced) `WriteResult` returns.
/// The connection thread is a plain std::thread, so `runtime.block_on` parks it
/// while the actor task (on the runtime's worker thread) runs `process_batch`
/// and sends on the oneshot — no deadlock (distinct threads). bd-wx6ou.3.
fn dispatch_write_via_actor(
    request: &DaemonRequest,
    params: &DaemonWriteParams,
    router: &DaemonWriteRouter,
) -> DaemonResponse {
    let operation = crate::core::write_owner::WriteOperation::Custom {
        operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_string(),
        payload: params.to_payload(),
    };
    submit_op_via_actor(request, router, operation)
}

/// Submit a prepared write op to the long-lived actor and block the connection
/// thread on the (eventually coalesced) `WriteResult`, mapping it to the
/// `ee.daemon.write.v1` response shape. Shared by the remember (Inc 2) and
/// journal (Inc 4) daemon write paths. bd-wx6ou.
fn submit_op_via_actor(
    request: &DaemonRequest,
    router: &DaemonWriteRouter,
    operation: crate::core::write_owner::WriteOperation,
) -> DaemonResponse {
    let Some(mut receiver) = router.handle.try_submit(operation) else {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            super::DAEMON_OVERLOADED_CODE,
            "write-owner actor queue is saturated; retry shortly",
        )
        .with_degraded(super::DAEMON_OVERLOADED_CODE);
    };
    let write_result = router.runtime.block_on(async {
        // Invariant: block_on always installs an ambient Cx for the closure.
        #[allow(clippy::expect_used)]
        let cx = asupersync::Cx::current().expect("Runtime::block_on installs an ambient Cx");
        receiver.recv(&cx).await
    });
    let result = match write_result {
        Ok(result) => return daemon_write_response(request, result),
        Err(_) => serde_json::json!({
            "schema": "ee.daemon.write.v1",
            "success": false,
            "error": {
                "code": "write_owner_unavailable",
                "message": "write-owner actor dropped the request before responding",
            },
        }),
    };
    DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        result,
    )
}

fn daemon_write_response(
    request: &DaemonRequest,
    result: crate::core::write_owner::WriteResult,
) -> DaemonResponse {
    let compact = match &result {
        crate::core::write_owner::WriteResult::MemoryCommitted { memory } => {
            Some(daemon_compact_committed_memory_json(
                &memory.memory_id,
                &memory.workspace_id,
                &memory.workspace_path,
                &memory.index_job_id,
                &memory.index_status,
            ))
        }
        crate::core::write_owner::WriteResult::MemoryRemembered { memory } => {
            Some(daemon_remembered_memory_json(memory, true))
        }
        _ => None,
    };
    let mut response = DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        daemon_write_result_json(result),
    );
    if let Some(compact) = compact
        && !daemon_response_fits(&response, super::DAEMON_RESPONSE_MAX_BYTES)
    {
        // Never let an oversized optional report suppress an already-committed
        // acknowledgement. Drop variable degradation prose as well as the
        // canonical report: either can exceed the transport frame cap.
        response.result = Some(compact);
        response = response.with_degraded("daemon_write_followup_failed");
        debug_assert!(
            daemon_response_fits(&response, super::DAEMON_RESPONSE_MAX_BYTES),
            "pre-commit envelope and prepared-ack admission guarantee the compact response fits"
        );
    }
    response
}

fn daemon_compact_committed_memory_json(
    memory_id: &str,
    workspace_id: &str,
    workspace_path: &Path,
    index_job_id: &str,
    index_status: &str,
) -> serde_json::Value {
    serde_json::json!({
        "schema": "ee.daemon.write.v1",
        "success": true,
        "entityId": memory_id,
        "workspaceId": workspace_id,
        "workspacePath": workspace_path,
        "persisted": true,
        "indexStatus": index_status,
        "indexJobId": index_job_id,
        "reportStatus": "unavailable",
        "remember": null,
        "degraded": [{
            "code": "daemon_write_followup_failed",
            "severity": "medium",
            "message": "Memory committed, but its complete write report exceeds the daemon response limit. Inspect the existing memory and index job for unfinished follow-up work. Do not repeat the source write.",
            "repair": daemon_write_repair_command(
                workspace_path,
                &format!("memory show {memory_id} --json"),
            ),
        }],
    })
}

fn daemon_write_result_json(result: crate::core::write_owner::WriteResult) -> serde_json::Value {
    use crate::core::write_owner::WriteResult;
    match result {
        WriteResult::Success { entity_id } => serde_json::json!({
            "schema": "ee.daemon.write.v1",
            "success": true,
            "entityId": entity_id,
        }),
        WriteResult::MemoryCommitted { memory } => daemon_committed_memory_json(*memory),
        WriteResult::MemoryRemembered { memory } => daemon_remembered_memory_json(&memory, false),
        WriteResult::Failed { error } => {
            let mut result = serde_json::json!({
                "schema": "ee.daemon.write.v1",
                "success": false,
                "error": { "code": error.code(), "message": error.message() },
            });
            if let crate::models::DomainError::UsageCodeWithDetails {
                repair,
                details_json,
                ..
            } = &error
            {
                result["error"]["repair"] = serde_json::json!(repair);
                if let Ok(details) = serde_json::from_str::<serde_json::Value>(details_json) {
                    result["error"]["details"] = details;
                }
            }
            result
        }
        WriteResult::Shutdown => serde_json::json!({
            "schema": "ee.daemon.write.v1",
            "success": false,
            "error": {
                "code": super::DAEMON_SHUTTING_DOWN_CODE,
                "message": "write-owner actor is shutting down",
            },
        }),
    }
}

fn daemon_committed_memory_json(
    mut memory: crate::core::write_owner::CommittedMemoryWrite,
) -> serde_json::Value {
    // Use the canonical remember renderer rather than duplicating its content,
    // provenance, validity, link and curation fields in a second serializer.
    let report = match memory.report.as_deref() {
        Some(report) => match serde_json::from_str::<serde_json::Value>(&report.json_output()) {
            Ok(report) => Some(report),
            Err(error) => {
                memory.degraded.push(crate::core::memory::RememberSuggestedLinkDegradation {
                    code: "daemon_write_followup_failed".to_owned(),
                    severity: "medium".to_owned(),
                    message: format!(
                        "Memory {} committed, but its complete report could not be encoded: {error}. Do not repeat the source write.",
                        memory.memory_id
                    ),
                    repair: daemon_write_repair_command(
                        &memory.workspace_path,
                        &format!("memory show {} --json", memory.memory_id),
                    ),
                });
                None
            }
        },
        None => None,
    };
    let mut degraded = report
        .as_ref()
        .and_then(|value| value.get("degraded"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(report) = memory.report.as_deref() {
        degraded.extend(
            report
                .suggested_link_degradations
                .iter()
                .chain(&report.auto_link_degradations)
                .chain(&report.curation_candidate_degradations)
                .map(daemon_write_degradation_json),
        );
    }
    degraded.extend(memory.degraded.iter().map(daemon_write_degradation_json));
    serde_json::json!({
        "schema": "ee.daemon.write.v1",
        "success": true,
        "entityId": memory.memory_id,
        "workspaceId": memory.workspace_id,
        "workspacePath": memory.workspace_path,
        "persisted": true,
        "indexStatus": memory.index_status,
        "indexJobId": memory.index_job_id,
        "reportStatus": if report.is_some() { "complete" } else { "unavailable" },
        "remember": report,
        "degraded": degraded,
    })
}

fn daemon_write_degradation_json(
    degradation: &crate::core::memory::RememberSuggestedLinkDegradation,
) -> serde_json::Value {
    serde_json::json!({
        "code": degradation.code,
        "severity": degradation.severity,
        "message": degradation.message,
        "repair": degradation.repair,
    })
}

struct DaemonKeyedMemoryAck<'a> {
    memory_id: &'a str,
    workspace_id: &'a str,
    workspace_path: &'a Path,
    idempotency_key: &'a str,
    index_job_id: Option<&'a str>,
    index_status: &'a str,
    outcome: &'a str,
    persisted: bool,
    dry_run: bool,
}

fn daemon_keyed_memory_ack_json(
    ack: &DaemonKeyedMemoryAck<'_>,
    remember: Option<serde_json::Value>,
    human: Option<String>,
) -> serde_json::Value {
    let complete = remember.is_some();
    let degraded = remember
        .as_ref()
        .and_then(|report| report.get("degraded"))
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut value = serde_json::json!({
        "schema": "ee.daemon.write.v1",
        "success": true,
        "idempotencySchema": DAEMON_REMEMBER_IDEMPOTENCY_SCHEMA_V1,
        "idempotencyKey": ack.idempotency_key,
        "outcome": ack.outcome,
        "entityId": ack.memory_id,
        "workspaceId": ack.workspace_id,
        "workspacePath": ack.workspace_path,
        "persisted": ack.persisted,
        "dryRun": ack.dry_run,
        "indexStatus": ack.index_status,
        "indexJobId": ack.index_job_id,
        "reportStatus": if complete { "complete" } else { "unavailable" },
        "remember": remember,
        "rememberHuman": human,
        "degraded": degraded,
    });
    if !complete {
        value["degraded"] = serde_json::json!([{
            "code": "daemon_write_followup_failed",
            "severity": "medium",
            "message": "The complete remember report is unavailable. This acknowledgement retains the exact outcome and retry key; use that same key and content for any retry.",
        }]);
    }
    value
}

fn daemon_remembered_memory_json(
    memory: &crate::core::write_owner::RememberedMemoryWrite,
    compact: bool,
) -> serde_json::Value {
    use crate::core::memory::RememberOutcome;
    let (workspace_id, index_job_id, index_status, outcome, persisted, dry_run) =
        match &memory.outcome {
            RememberOutcome::Created(report) => (
                report.workspace_id.as_str(),
                report.index_job_id.as_deref(),
                report.index_status.as_str(),
                "created",
                report.persisted,
                report.dry_run,
            ),
            RememberOutcome::AlreadyRecorded(report) => (
                report.workspace_id.as_str(),
                None,
                report.index_status.as_str(),
                "already_recorded",
                false,
                report.dry_run,
            ),
            RememberOutcome::Reinforced(report) => (
                report.workspace_id.as_str(),
                report.index_job_id.as_deref(),
                report.index_status.as_str(),
                "reinforced",
                report.persisted,
                report.dry_run,
            ),
        };
    let (report, human) = if compact {
        (None, None)
    } else {
        match &memory.outcome {
            RememberOutcome::Created(report) => (
                serde_json::from_str(&report.json_output()).ok(),
                Some(report.human_output()),
            ),
            RememberOutcome::AlreadyRecorded(report) => (
                Some(serde_json::json!({
                    "schema": crate::models::RESPONSE_SCHEMA_V2,
                    "success": true,
                    "data": report.data_json(),
                    "error": null,
                    "degraded": [],
                })),
                Some(report.human_summary()),
            ),
            RememberOutcome::Reinforced(report) => (
                Some(serde_json::json!({
                    "schema": crate::models::RESPONSE_SCHEMA_V2,
                    "success": true,
                    "data": report.data_json(),
                    "error": null,
                    "degraded": [],
                })),
                Some(report.human_summary()),
            ),
        }
    };
    daemon_keyed_memory_ack_json(
        &DaemonKeyedMemoryAck {
            memory_id: &memory.memory_id,
            workspace_id,
            workspace_path: &memory.workspace_path,
            idempotency_key: &memory.idempotency_key,
            index_job_id,
            index_status,
            outcome,
            persisted,
            dry_run,
        },
        report,
        human,
    )
}

fn preflight_keyed_daemon_remember_ack(
    params: &DaemonWriteParams,
    workspace_path: &Path,
    database_path: &Path,
    idempotency_key: &str,
) -> Result<(), crate::models::DomainError> {
    let connection = if params.dry_run && !database_path.exists() {
        None
    } else {
        if !params.dry_run {
            crate::core::ensure_addressed_database_exists(database_path)?;
        }
        let connection = if params.dry_run {
            crate::db::DbConnection::open_file_read_only(database_path)
        } else {
            crate::db::DbConnection::open_file(database_path)
        }
        .map_err(|error| crate::models::DomainError::Storage {
            message: format!("Could not inspect keyed remember acknowledgement: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?;
        if !params.dry_run {
            connection
                .migrate()
                .map_err(|error| crate::models::DomainError::Storage {
                    message: format!("Could not prepare keyed remember store: {error}"),
                    repair: Some("ee doctor --json".to_owned()),
                })?;
        }
        Some(connection)
    };
    let fallback_workspace_id = crate::core::workspace::stable_workspace_id(workspace_path);
    let workspace_id = if let Some(connection) = connection.as_ref() {
        crate::core::workspace::bound_workspace_id_or_hash(
            connection,
            &fallback_workspace_id,
            &[params.workspace_path.as_path(), workspace_path],
        )?
    } else {
        fallback_workspace_id
    };
    let existing = connection
        .as_ref()
        .map(|connection| connection.get_remember_idempotency_key(&workspace_id, idempotency_key))
        .transpose()
        .map_err(|error| crate::models::DomainError::Storage {
            message: format!("Could not inspect keyed remember receipt: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?
        .flatten();
    // New IDs have fixed encoded lengths. Inspect a stored replay ID exactly,
    // and reserve slack for generated fields and future status labels.
    let memory_id = existing
        .as_ref()
        .map_or("mem_00000000000000000000000000", |receipt| {
            receipt.memory_id.as_str()
        });
    let compact = daemon_keyed_memory_ack_json(
        &DaemonKeyedMemoryAck {
            memory_id,
            workspace_id: &workspace_id,
            workspace_path,
            idempotency_key,
            index_job_id: Some("sidx_00000000000000000000000000"),
            index_status: "not_applicable",
            outcome: "already_recorded",
            persisted: false,
            dry_run: false,
        },
        None,
        None,
    );
    if !serde_json::to_vec(&compact)
        .is_ok_and(|encoded| encoded.len() <= DAEMON_COMMITTED_MEMORY_ACK_MAX_BYTES - 512)
    {
        return Err(crate::models::DomainError::Storage {
            message: "Write rejected before commit: its memory/workspace/key acknowledgement exceeds the daemon response budget.".to_owned(),
            repair: Some("inspect the workspace identity with ee doctor --json".to_owned()),
        });
    }
    Ok(())
}

fn execute_keyed_daemon_remember(
    params: &DaemonWriteParams,
) -> crate::core::write_owner::WriteResult {
    use crate::core::memory::{RememberOutcome, RememberWriteControls};
    use crate::core::write_owner::{RememberedMemoryWrite, WriteResult};
    let result = (|| {
        let idempotency_key = params.idempotency_key.as_deref().ok_or_else(|| {
            crate::models::DomainError::Storage {
                message: "Keyed remember request has no idempotency key".to_owned(),
                repair: None,
            }
        })?;
        let database_path = params.database_path()?;
        if !params.dry_run {
            crate::core::ensure_addressed_database_exists(&database_path)?;
        }
        let workspace_path = canonical_workspace_path(&params.workspace_path, "workspacePath")
            .map_err(daemon_storage_configuration_error)?;
        let database_path = admit_daemon_write_storage(&workspace_path, &database_path, true)?;
        preflight_keyed_daemon_remember_ack(
            params,
            &workspace_path,
            &database_path,
            idempotency_key,
        )?;
        // Receipt inspection and execution must use the same configured store.
        // Pin it explicitly so ancestor discovery or a second config read
        // cannot redirect the write after admission.
        let options = crate::core::memory::RememberMemoryOptions {
            workspace_path: &workspace_path,
            database_path: Some(&database_path),
            ..params.options()
        };
        let outcome = crate::core::memory::remember_memory_with_controls_for_agent(
            &options,
            &RememberWriteControls {
                idempotency_key: Some(idempotency_key),
                ..RememberWriteControls::default()
            },
            &params.typed_field_assignments,
            params.agent_name.as_deref(),
        )?;
        let memory_id = match &outcome {
            RememberOutcome::Created(report) => report.memory_id.to_string(),
            RememberOutcome::AlreadyRecorded(report) => report.memory_id.clone(),
            RememberOutcome::Reinforced(report) => report.memory_id.clone(),
        };
        Ok(RememberedMemoryWrite {
            memory_id,
            workspace_path,
            idempotency_key: idempotency_key.to_owned(),
            outcome,
        })
    })();
    match result {
        Ok(memory) => WriteResult::MemoryRemembered {
            memory: Box::new(memory),
        },
        // A post-commit audit-file error may arrive here. Do not claim
        // persisted=false: the same explicit key recovers the durable receipt.
        Err(error) => WriteResult::Failed { error },
    }
}

fn daemon_storage_configuration_error(message: String) -> crate::models::DomainError {
    crate::models::DomainError::Configuration {
        message,
        repair: Some(
            "Check storage.database_path and storage.index_dir; daemon storage must remain inside its authorized workspace.".to_owned(),
        ),
    }
}

fn daemon_configured_database_path(
    workspace_path: &Path,
) -> Result<PathBuf, crate::models::DomainError> {
    crate::core::config_surface::resolve_workspace_database_path(workspace_path, None)
        .map_err(|error| daemon_storage_configuration_error(error.to_string()))
}

fn admit_daemon_write_storage(
    workspace_path: &Path,
    database_path: &Path,
    include_index: bool,
) -> Result<PathBuf, crate::models::DomainError> {
    let workspace = canonical_workspace_path(workspace_path, "workspacePath")
        .map_err(daemon_storage_configuration_error)?;
    let database = super::canonical_planned_storage_path(&workspace, database_path, "databasePath")
        .map_err(daemon_storage_configuration_error)?;
    if include_index {
        let index = crate::core::config_surface::resolve_workspace_index_dir(
            &workspace,
            Some(&database),
            None,
        )
        .map_err(|error| daemon_storage_configuration_error(error.to_string()))?;
        super::canonical_planned_storage_path(&workspace, &index, "indexDir")
            .map_err(daemon_storage_configuration_error)?;
    }
    Ok(database)
}

fn daemon_write_repair_command(workspace_path: &Path, command: &str) -> String {
    let quoted_workspace = workspace_path.display().to_string().replace('\'', "'\\''");
    format!("ee --workspace '{quoted_workspace}' {command}")
}

/// Dispatch a store-bound journal request: route a write through the actor
/// (coalesced with sibling journal writes) when the actor is hosted, else
/// execute it directly as a single-op batch (still durable, no coalescing). The
/// request params ARE the `DaemonJournalParams` payload, carried verbatim into
/// the `ee.daemon.journal` op. bd-wx6ou.5 (Inc 4 daemon half).
fn dispatch_journal(
    request: &DaemonRequest,
    write_router: Option<&DaemonWriteRouter>,
) -> DaemonResponse {
    use crate::core::write_owner::{WriteOperation, WriteResult};
    let journal_params = match DaemonJournalParams::from_payload(&request.params) {
        Ok(params) => params,
        Err(message) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_JOURNAL_PARAMS_INVALID_CODE,
                message,
            );
        }
    };
    if let Err(message) =
        bind_write_workspace_to_authorized(request, &journal_params.workspace_path)
    {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_JOURNAL_PARAMS_INVALID_CODE,
            message,
        );
    }
    // Reject a different store before queueing. The actor checks again when
    // executing the batch, since configuration may change while it waits.
    if let Err(error) = journal_params.database_path() {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_JOURNAL_PARAMS_INVALID_CODE,
            error.message(),
        );
    }
    let operation = WriteOperation::Custom {
        operation_type: DaemonJournalParams::ACTOR_OPERATION_TYPE.to_string(),
        payload: request.params.clone(),
    };
    if let Some(router) = write_router {
        return submit_op_via_actor(request, router, operation);
    }
    // No actor (unbound daemon): execute the journal write directly as a
    // single-op batch — durable, just not coalesced.
    let result = match execute_journal_batch(std::slice::from_ref(&operation)) {
        Ok(mut results) => {
            let entity_id = match results.pop() {
                Some(WriteResult::Success { entity_id }) => entity_id,
                _ => None,
            };
            serde_json::json!({
                "schema": "ee.daemon.write.v1",
                "success": true,
                "entityId": entity_id,
            })
        }
        Err(error) => serde_json::json!({
            "schema": "ee.daemon.write.v1",
            "success": false,
            "error": { "code": error.code(), "message": error.message() },
        }),
    };
    DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        result,
    )
}

/// Execute a non-coalescible request independently. Keyed remembers retain
/// the canonical receipt transaction; journal/outcome neighbors still execute
/// through their existing source transaction rather than being rejected.
fn execute_write_operation(
    operation: &crate::core::write_owner::WriteOperation,
) -> crate::core::write_owner::WriteResult {
    use crate::core::write_owner::WriteResult;
    match parse_daemon_txn_batch_entry(operation) {
        Ok(DaemonTxnBatchEntry::Remember(params)) if params.idempotency_key.is_some() => {
            return execute_keyed_daemon_remember(&params);
        }
        Ok(_) => {}
        Err(error) => return WriteResult::Failed { error },
    }
    match execute_daemon_txn_batch(std::slice::from_ref(operation)) {
        Ok(mut results) => results.pop().unwrap_or_else(|| WriteResult::Failed {
            error: crate::models::DomainError::Storage {
                message: "daemon transaction returned no result".to_owned(),
                repair: Some("ee doctor --json".to_owned()),
            },
        }),
        Err(error) => WriteResult::Failed { error },
    }
}

/// Parsed `ee.daemon.journal` op payload (Inc 3, bd-wx6ou.4): the inputs a
/// journal write needs, carried over the socket. Owns its strings. Defines our
/// own payload (rather than reusing the direct-path `journal_append` shape) so
/// the daemon journal path does not depend on `core::journal` internals.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct DaemonJournalParams {
    workspace_path: PathBuf,
    database_path: PathBuf,
    workspace_id: String,
    /// Caller-supplied id for idempotency (Inc 4); generated when absent.
    entry_id: Option<String>,
    agent_name: Option<String>,
    session_key: Option<String>,
    kind: String,
    source: String,
    body: String,
    structured: Option<String>,
    redaction_report: String,
    instruction_risk: String,
}

impl DaemonJournalParams {
    /// `operation_type` tag for the `WriteOperation::Custom` carrying a journal
    /// write through the actor. Distinct from the direct-path `journal_append`.
    const ACTOR_OPERATION_TYPE: &'static str = "ee.daemon.journal";

    fn from_payload(payload: &serde_json::Value) -> Result<Self, String> {
        serde_json::from_value(payload.clone()).map_err(|error| error.to_string())
    }

    fn database_path(&self) -> Result<PathBuf, crate::models::DomainError> {
        let configured = daemon_configured_database_path(&self.workspace_path)?;
        let configured = admit_daemon_write_storage(&self.workspace_path, &configured, false)?;
        if !self.database_path.is_absolute() {
            return Err(daemon_storage_configuration_error(
                "Journal database_path must be absolute.".to_owned(),
            ));
        }
        let requested = self.database_path.canonicalize().map_err(|error| {
            daemon_storage_configuration_error(format!(
                "Cannot resolve the caller's journal database: {error}"
            ))
        })?;
        if requested != configured {
            return Err(daemon_storage_configuration_error(
                "Journal database differs from the daemon's configured store. Retry without --daemon-write to use the selected database.".to_owned(),
            ));
        }
        Ok(configured)
    }

    fn into_create_input(self) -> crate::db::CreateJournalEntryInput {
        crate::db::CreateJournalEntryInput {
            entry_id: self
                .entry_id
                .unwrap_or_else(crate::core::journal::generate_journal_entry_id),
            workspace_id: self.workspace_id,
            agent_name: self.agent_name,
            session_key: self.session_key,
            kind: self.kind,
            source: self.source,
            body: self.body,
            structured: self.structured,
            redaction_report: self.redaction_report,
            instruction_risk: self.instruction_risk,
        }
    }
}

/// Parsed prevalidated outcome write payload for the daemon write-owner actor.
///
/// This is intentionally narrower than the public `ee outcome` CLI: callers
/// supply the already-normalized feedback row and audit id, and the actor owns
/// only the transaction/coalescing boundary. The ordinary CLI path continues to
/// do validation, quarantine decisions, and derived follow-up updates.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct DaemonOutcomeParams {
    workspace_path: PathBuf,
    event_id: String,
    workspace_id: String,
    target_type: String,
    target_id: String,
    signal: String,
    weight: f32,
    source_type: String,
    source_id: Option<String>,
    reason: Option<String>,
    evidence_json: Option<String>,
    session_id: Option<String>,
    actor: Option<String>,
    audit_id: String,
    details: Option<String>,
}

impl DaemonOutcomeParams {
    const ACTOR_OPERATION_TYPE: &'static str = "ee.daemon.outcome";

    fn from_payload(payload: &serde_json::Value) -> Result<Self, String> {
        serde_json::from_value(payload.clone()).map_err(|error| error.to_string())
    }

    fn database_path(&self) -> Result<PathBuf, crate::models::DomainError> {
        daemon_configured_database_path(&self.workspace_path)
    }

    fn into_parts(self) -> (String, crate::db::AuditedFeedbackEventInput, String) {
        let event_id = self.event_id;
        let audit_id = self.audit_id;
        let input = crate::db::AuditedFeedbackEventInput {
            event: crate::db::CreateFeedbackEventInput {
                workspace_id: self.workspace_id,
                target_type: self.target_type,
                target_id: self.target_id,
                signal: self.signal,
                weight: self.weight,
                source_type: self.source_type,
                source_id: self.source_id,
                reason: self.reason,
                evidence_json: self.evidence_json,
                session_id: self.session_id,
            },
            actor: self.actor,
            details: self.details,
        };
        (event_id, input, audit_id)
    }
}

enum DaemonTxnBatchEntry {
    Journal(DaemonJournalParams),
    Outcome(DaemonOutcomeParams),
    Remember(DaemonWriteParams),
}

enum PreparedDaemonTxnBatchEntry {
    Journal(DaemonJournalParams),
    Outcome(DaemonOutcomeParams),
    Remember(crate::core::memory::PreparedRememberTxnWrite),
}

impl DaemonTxnBatchEntry {
    fn database_path(&self) -> Result<PathBuf, crate::models::DomainError> {
        match self {
            Self::Journal(params) => params.database_path(),
            Self::Outcome(params) => params.database_path(),
            Self::Remember(params) => params.database_path(),
        }
    }

    fn workspace_path(&self) -> &Path {
        match self {
            Self::Journal(params) => &params.workspace_path,
            Self::Outcome(params) => &params.workspace_path,
            Self::Remember(params) => &params.workspace_path,
        }
    }
}

/// A keyed boundary uses per-operation results. Never return a batch-wide
/// error after an earlier independent operation has already committed.
fn execute_daemon_write_batch(
    operations: &[crate::core::write_owner::WriteOperation],
) -> Result<Vec<crate::core::write_owner::WriteResult>, crate::models::DomainError> {
    if batch_is_daemon_txn_coalescible(operations) {
        execute_daemon_txn_batch(operations)
    } else {
        Ok(operations.iter().map(execute_write_operation).collect())
    }
}

/// True when every op in the batch can share one daemon transaction.
fn batch_is_daemon_txn_coalescible(
    operations: &[crate::core::write_owner::WriteOperation],
) -> bool {
    use crate::core::write_owner::WriteOperation;
    !operations.is_empty()
        && operations.iter().all(|operation| match operation {
            WriteOperation::Custom { operation_type, .. }
                if operation_type == DaemonJournalParams::ACTOR_OPERATION_TYPE
                    || operation_type == DaemonOutcomeParams::ACTOR_OPERATION_TYPE =>
            {
                true
            }
            WriteOperation::Custom {
                operation_type,
                payload,
            } if operation_type == DaemonWriteParams::ACTOR_OPERATION_TYPE => {
                DaemonWriteParams::from_payload(payload)
                    .is_ok_and(|params| params.idempotency_key.is_none())
            }
            _ => false,
        })
}

fn parse_daemon_txn_batch_entry(
    operation: &crate::core::write_owner::WriteOperation,
) -> Result<DaemonTxnBatchEntry, crate::models::DomainError> {
    use crate::core::write_owner::WriteOperation;
    let WriteOperation::Custom {
        operation_type,
        payload,
    } = operation
    else {
        return Err(crate::models::DomainError::Storage {
            message: "daemon transaction batch received a non-Custom operation".to_string(),
            repair: Some("only daemon journal/outcome/remember ops are batched here".to_string()),
        });
    };
    match operation_type.as_str() {
        DaemonJournalParams::ACTOR_OPERATION_TYPE => DaemonJournalParams::from_payload(payload)
            .map(DaemonTxnBatchEntry::Journal)
            .map_err(|message| crate::models::DomainError::Storage {
                message: format!("daemon journal payload decode failed: {message}"),
                repair: Some("retry the write".to_string()),
            }),
        DaemonOutcomeParams::ACTOR_OPERATION_TYPE => DaemonOutcomeParams::from_payload(payload)
            .map(DaemonTxnBatchEntry::Outcome)
            .map_err(|message| crate::models::DomainError::Storage {
                message: format!("daemon outcome payload decode failed: {message}"),
                repair: Some("retry the write".to_string()),
            }),
        DaemonWriteParams::ACTOR_OPERATION_TYPE => DaemonWriteParams::from_payload(payload)
            .map(DaemonTxnBatchEntry::Remember)
            .map_err(|message| crate::models::DomainError::Storage {
                message: format!("daemon remember payload decode failed: {message}"),
                repair: Some("retry the write".to_string()),
            }),
        _ => Err(crate::models::DomainError::Storage {
            message: format!("unsupported daemon transaction op: {operation_type}"),
            repair: Some("only daemon journal/outcome/remember ops are batched here".to_string()),
        }),
    }
}

/// Execute a homogeneous batch of `ee.daemon.journal` ops in ONE transaction
/// (Inc 3, bd-wx6ou.4): open the workspace DB connection once, insert all N
/// journal entries inside a single `with_transaction` so the whole batch shares
/// ONE commit boundary — one `FileWriteOwnerGuard` acquisition, one WAL commit
/// frame, one COMMIT round-trip — which is the coalescing win. (Under WAL
/// `synchronous=NORMAL` (`src/db/mod.rs:1709`), COMMIT does not fsync; the WAL
/// is synced only at checkpoint, so the saving is commit-boundary overhead, not
/// per-commit fsyncs. The daemon ACK is therefore app/process-crash-durable, not
/// power-loss-durable — see ADR 0077 and bd-d67os.16.) All ops target the
/// daemon's bound workspace, so one connection serves them. All-or-nothing: a
/// failed insert rolls back the batch and fails every request in it (the CLI
/// falls back to the direct path per Inc 4).
fn execute_journal_batch(
    operations: &[crate::core::write_owner::WriteOperation],
) -> Result<Vec<crate::core::write_owner::WriteResult>, crate::models::DomainError> {
    execute_daemon_txn_batch(operations)
}

fn execute_daemon_txn_batch(
    operations: &[crate::core::write_owner::WriteOperation],
) -> Result<Vec<crate::core::write_owner::WriteResult>, crate::models::DomainError> {
    use crate::core::write_owner::WriteResult;
    let mut entries = Vec::with_capacity(operations.len());
    for operation in operations {
        let entry = parse_daemon_txn_batch_entry(operation)?;
        if matches!(&entry, DaemonTxnBatchEntry::Remember(params) if params.idempotency_key.is_some())
        {
            return Err(crate::models::DomainError::Storage {
                message: "Keyed remembers require the controlled receipt transaction".to_owned(),
                repair: Some(
                    "submit keyed remembers through the daemon write dispatcher".to_owned(),
                ),
            });
        }
        if let DaemonTxnBatchEntry::Remember(params) = &entry
            && let Some(error) = crate::core::memory::remember_level_kind_cross_wire_error(
                &params.level,
                &params.kind,
            )
        {
            return Err(error);
        }
        entries.push(entry);
    }
    let Some(first) = entries.first() else {
        return Ok(Vec::new());
    };
    let database_path = first.database_path()?;
    // The daemon owns batching, not store creation. A configured missing store
    // is an addressing error; never fall back to a populated default database.
    crate::core::ensure_addressed_database_exists(&database_path)?;
    let database_path = admit_daemon_write_storage(
        first.workspace_path(),
        &database_path,
        matches!(first, DaemonTxnBatchEntry::Remember(_)),
    )?;
    for entry in &entries {
        let selected = admit_daemon_write_storage(
            entry.workspace_path(),
            &entry.database_path()?,
            matches!(entry, DaemonTxnBatchEntry::Remember(_)),
        )?;
        if selected != database_path {
            return Err(crate::models::DomainError::Storage {
                message: "daemon transaction batch crossed database paths".to_string(),
                repair: Some("retry the writes separately".to_string()),
            });
        }
    }
    let connection = crate::db::DbConnection::open_file(&database_path).map_err(|error| {
        crate::models::DomainError::Storage {
            message: format!(
                "daemon transaction batch could not open {}: {error}",
                database_path.display()
            ),
            repair: Some("ensure the workspace is initialized".to_string()),
        }
    })?;
    let mut prepared_entries = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            DaemonTxnBatchEntry::Journal(entry) => {
                prepared_entries.push(PreparedDaemonTxnBatchEntry::Journal(entry));
            }
            DaemonTxnBatchEntry::Outcome(entry) => {
                prepared_entries.push(PreparedDaemonTxnBatchEntry::Outcome(entry));
            }
            DaemonTxnBatchEntry::Remember(entry) => {
                let options = crate::core::memory::RememberMemoryOptions {
                    database_path: Some(&database_path),
                    ..entry.options()
                };
                let write =
                    crate::core::memory::prepare_remember_txn_write_for_connection_with_agent(
                        &connection,
                        &options,
                        true,
                        entry.agent_name.as_deref(),
                    )?;
                // Preparation captures the index used by post-commit publication.
                // Recheck that exact destination before admitting durable writes,
                // including when configuration changed after batch admission.
                super::canonical_planned_storage_path(
                    write.workspace_path(),
                    write.index_dir(),
                    "indexDir",
                )
                .map_err(daemon_storage_configuration_error)?;
                // Use the longest reachable status so successful publication
                // cannot grow a boundary-sized acknowledgement after COMMIT.
                let compact = daemon_compact_committed_memory_json(
                    write.memory_id(),
                    write.workspace_id(),
                    write.workspace_path(),
                    write.index_job_id(),
                    "indexed",
                );
                if !serde_json::to_vec(&compact)
                    .is_ok_and(|encoded| encoded.len() <= DAEMON_COMMITTED_MEMORY_ACK_MAX_BYTES)
                {
                    return Err(crate::models::DomainError::Storage {
                        message: "Write rejected before commit: its exact memory/workspace/job acknowledgement exceeds the daemon response budget.".to_owned(),
                        repair: Some("inspect the workspace identity with ee doctor --json".to_owned()),
                    });
                }
                prepared_entries.push(PreparedDaemonTxnBatchEntry::Remember(write));
            }
        }
    }
    // The actor serializes its own queue, while direct CLI remembers use the
    // durable workspace lease. Share that lease so neither path can decide a
    // write-immune window before a concurrent writer commits. Acquire one per
    // workspace in a stable order rather than letting a batch contend with
    // its own earlier memory.
    let mut workspace_lock_holders = BTreeMap::new();
    for entry in &prepared_entries {
        if let PreparedDaemonTxnBatchEntry::Remember(write) = entry {
            workspace_lock_holders
                .entry(write.workspace_id().to_owned())
                .or_insert_with(|| write.memory_id().to_owned());
        }
    }
    let mut workspace_write_locks = BTreeMap::new();
    for (workspace_id, holder_id) in workspace_lock_holders {
        let guard = crate::core::memory::acquire_remember_workspace_lock(
            &connection,
            &workspace_id,
            &holder_id,
        )?;
        workspace_write_locks.insert(workspace_id, guard);
    }

    let mut results = connection
        .with_transaction(|| {
            let mut out = Vec::with_capacity(prepared_entries.len());
            for entry in &mut prepared_entries {
                match entry {
                    PreparedDaemonTxnBatchEntry::Journal(entry) => {
                        let workspace_id = crate::core::journal::ensure_workspace(
                            &connection,
                            &entry.workspace_id,
                            &entry.workspace_path,
                        )
                        .map_err(|error| {
                            crate::db::DbError::MalformedRow {
                                operation: crate::db::DbOperation::Execute,
                                message: error.message().to_string(),
                            }
                        })?;
                        let mut input = entry.clone().into_create_input();
                        input.workspace_id = workspace_id;
                        let entry_id = input.entry_id.clone();
                        connection.insert_journal_entry(&input)?;
                        out.push(WriteResult::Success {
                            entity_id: Some(entry_id),
                        });
                    }
                    PreparedDaemonTxnBatchEntry::Outcome(entry) => {
                        let workspace_id = crate::core::workspace::ensure_bound_workspace(
                            &connection,
                            &entry.workspace_id,
                            &[entry.workspace_path.as_path()],
                        )
                        .map_err(|error| {
                            crate::db::DbError::MalformedRow {
                                operation: crate::db::DbOperation::Execute,
                                message: error.message().to_string(),
                            }
                        })?;
                        let (event_id, mut input, audit_id) = entry.clone().into_parts();
                        input.event.workspace_id = workspace_id;
                        crate::core::outcome::record_outcome_feedback_event_in_txn(
                            &connection,
                            &event_id,
                            &input,
                            audit_id,
                        )?;
                        out.push(WriteResult::Success {
                            entity_id: Some(event_id),
                        });
                    }
                    PreparedDaemonTxnBatchEntry::Remember(write) => {
                        let guard = workspace_write_locks
                            .get(write.workspace_id())
                            .ok_or_else(|| crate::db::DbError::MalformedRow {
                                operation: crate::db::DbOperation::Execute,
                                message: "daemon remember batch lost its workspace write lease"
                                    .to_owned(),
                            })?;
                        crate::core::memory::record_prepared_remember_txn_write_with_write_immune_in_txn(
                            &connection,
                            write,
                            guard,
                        )?;
                        out.push(WriteResult::Success {
                            entity_id: Some(write.memory_id().to_owned()),
                        });
                    }
                }
            }
            Ok(out)
        })
        .map_err(|error| crate::models::DomainError::Storage {
            message: format!("daemon transaction batch failed: {error}"),
            repair: Some("retry the write".to_string()),
        })?;
    // The memory and any hold are now visible together. Like direct remember,
    // release source-write leases before optional follow-up work and index
    // publication, which can wait for a separate publisher or load a model.
    drop(workspace_write_locks);

    let mut index_drains: BTreeMap<String, (PathBuf, PathBuf)> = BTreeMap::new();
    for (index, entry) in prepared_entries.into_iter().enumerate() {
        if let PreparedDaemonTxnBatchEntry::Remember(write) = entry {
            let mut memory = crate::core::write_owner::CommittedMemoryWrite {
                memory_id: write.memory_id().to_owned(),
                workspace_id: write.workspace_id().to_owned(),
                workspace_path: write.workspace_path().to_path_buf(),
                index_job_id: write.index_job_id().to_owned(),
                index_status: "queued".to_owned(),
                report: None,
                degraded: Vec::new(),
            };
            // Register every committed row before optional finishing work.
            // Failure to append audit.jsonl must not abandon its durable job.
            index_drains.insert(
                memory.workspace_id.clone(),
                (
                    write.workspace_path().to_path_buf(),
                    write.index_dir().to_path_buf(),
                ),
            );
            match crate::core::memory::finish_prepared_remember_txn_write(&connection, write) {
                Ok(report) => {
                    memory.index_status.clone_from(&report.index_status);
                    memory.report = Some(Box::new(report));
                }
                Err(error) => {
                    memory.degraded.push(crate::core::memory::RememberSuggestedLinkDegradation {
                        code: "daemon_write_followup_failed".to_owned(),
                        severity: "medium".to_owned(),
                        message: format!(
                            "Memory {} and index job {} committed, but post-commit work did not finish: {}. Do not repeat the source write.",
                            memory.memory_id, memory.index_job_id, error.message()
                        ),
                        repair: daemon_write_repair_command(
                            &memory.workspace_path,
                            "doctor --json",
                        ),
                    });
                }
            }
            results[index] = WriteResult::MemoryCommitted {
                memory: Box::new(memory),
            };
        }
    }
    for (workspace_id, (workspace_path, index_dir)) in index_drains {
        let drain = crate::core::memory::reconcile_pending_remember_index_jobs(
            &connection,
            &workspace_id,
            &index_dir,
        );
        let drain_detail = match &drain {
            Ok(Some(report)) => report.error.clone().unwrap_or_else(|| {
                format!(
                    "index reconciliation reported {} ({})",
                    report.outcome, report.processing_mode
                )
            }),
            Ok(None) => "no pending index job was observed".to_owned(),
            Err(error) => format!("index reconciliation could not finish: {error}"),
        };
        for result in &mut results {
            let WriteResult::MemoryCommitted { memory } = result else {
                continue;
            };
            if memory.workspace_id != workspace_id {
                continue;
            }
            // The drain may describe a peer's job. Check this memory's durable
            // job and the final source/index generation pair before claiming
            // searchable freshness, even when the aggregate drain succeeded.
            let own_job = connection.get_search_index_job(&memory.index_job_id);
            let provisional_status = match &own_job {
                Ok(Some(job)) if job.status == "failed" => "failed",
                _ => "queued",
            };
            memory.index_status = crate::core::memory::authoritative_remember_index_status(
                &workspace_id,
                &workspace_path,
                &database_path,
                &index_dir,
                std::slice::from_ref(&memory.index_job_id),
                provisional_status,
            );
            if let Some(report) = memory.report.as_mut() {
                report.index_status.clone_from(&memory.index_status);
            }
            if memory.index_status != "indexed" {
                let failed = memory.index_status == "failed";
                let detail = match own_job {
                    Ok(Some(job)) => job.error_message.unwrap_or_else(|| drain_detail.clone()),
                    Ok(None) => "the committed index job could not be found".to_owned(),
                    Err(error) => {
                        format!("the committed index job could not be inspected: {error}")
                    }
                };
                memory.degraded.push(crate::core::memory::RememberSuggestedLinkDegradation {
                    code: if failed { "daemon_write_index_failed" } else { "daemon_write_index_queued" }.to_owned(),
                    severity: if failed { "medium" } else { "low" }.to_owned(),
                    message: format!(
                        "Memory {} is stored; search indexing is {} for job {}: {detail}. Do not repeat the source write.",
                        memory.memory_id, memory.index_status, memory.index_job_id
                    ),
                    repair: daemon_write_repair_command(
                        &memory.workspace_path,
                        "index rebuild --json",
                    ),
                });
            }
        }
    }
    Ok(results)
}

#[derive(Clone, Debug, PartialEq)]
struct DaemonContextParams {
    query: String,
    bead_id: Option<String>,
    task_paths: Vec<String>,
    workspace_path: PathBuf,
    database_path: Option<PathBuf>,
    index_dir: Option<PathBuf>,
    max_tokens: Option<u32>,
    candidate_pool: Option<u32>,
    max_results: Option<u32>,
    profile: Option<ContextPackProfile>,
    speed: SpeedMode,
    source_mode: SearchSourceMode,
    strict_source_mode: bool,
    memory_scope: MemoryScope,
    no_global: bool,
    strict_scope: bool,
    as_of: Option<chrono::DateTime<chrono::Utc>>,
    include_tombstoned: bool,
    include_expired: bool,
    include_future: bool,
    include_stale: bool,
    require_fresh_sentinels: bool,
    relevance_floor: Option<f32>,
    ppr_weight: Option<f32>,
    changed_symbols: Vec<String>,
    changed_symbols_from_git: bool,
    redaction_level: RedactionLevel,
    no_lod: bool,
    pack_profile: crate::core::context::ContextPackOutputProfile,
    resource_profile: PackResourceProfile,
    no_coverage_fill: Option<bool>,
    no_rendered_text: Option<bool>,
    no_skipped: Option<bool>,
    no_meta: Option<bool>,
    include_non_affecting_degradations: Option<bool>,
    explain: bool,
    no_pack_dna: bool,
    read_only: bool,
    timeout_ms: Option<u64>,
}

impl DaemonContextParams {
    fn from_value(value: &serde_json::Value) -> Result<Self, String> {
        let object = value
            .as_object()
            .ok_or_else(|| "`params` must be a JSON object for ee.daemon.context".to_string())?;
        // An ignored scope/freshness control changes which evidence may be
        // disclosed. Reject unknown or ambiguous controls before any store,
        // scheduler, model or pack work, including conflicting aliases.
        const FIELD_GROUPS: &[&[&str]] = &[
            &["task", "query"],
            &["beadId", "bead_id"],
            &["taskPaths", "task_paths"],
            &["workspacePath", "workspace_path", "workspace"],
            &["databasePath", "database_path", "database"],
            &["indexDir", "index_dir"],
            &["maxTokens", "max_tokens"],
            &["candidatePool", "candidate_pool"],
            &["maxResults", "max_results"],
            &["profile"],
            &["speed"],
            &["sourceMode", "source_mode"],
            &["strictSourceMode", "strict_source_mode"],
            &["memoryScope", "memory_scope"],
            &["noGlobal", "no_global"],
            &["strictScope", "strict_scope"],
            &["asOf", "as_of"],
            &["includeTombstoned", "include_tombstoned"],
            &["includeExpired", "include_expired"],
            &["includeFuture", "include_future"],
            &["includeStale", "include_stale"],
            &["requireFreshSentinels", "require_fresh_sentinels"],
            &["relevanceFloor", "relevance_floor"],
            &["pprWeight", "ppr_weight"],
            &["changedSymbols", "changed_symbols"],
            &["changedSymbolsFromGit", "changed_symbols_from_git"],
            &["redaction", "redactionLevel", "redaction_level"],
            &["noLod", "no_lod"],
            &["packProfile", "pack_profile"],
            &["resourceProfile", "resource_profile"],
            &["noCoverageFill", "no_coverage_fill"],
            &["noRenderedText", "no_rendered_text"],
            &["noSkipped", "no_skipped"],
            &["noMeta", "no_meta"],
            &[
                "includeNonAffectingDegradations",
                "include_non_affecting_degradations",
            ],
            &["explain"],
            &["noPackDna", "no_pack_dna"],
            &["readOnly", "read_only"],
            &["timeoutMs", "timeout_ms", "deadlineMs", "deadline_ms"],
        ];
        if let Some(field) = object.keys().find(|field| {
            !FIELD_GROUPS
                .iter()
                .any(|keys| keys.contains(&field.as_str()))
        }) {
            return Err(format!("unknown ee.daemon.context field `{field}`"));
        }
        for keys in FIELD_GROUPS {
            if keys.iter().filter(|key| object.contains_key(**key)).count() > 1 {
                return Err(format!("field `{}` must use only one alias", keys[0]));
            }
        }
        let query = required_string_any(object, &["task", "query"])?;
        let workspace_path =
            required_path_any(object, &["workspacePath", "workspace_path", "workspace"])?;
        // Preserve omission so canonical pack execution can resolve the
        // environment, workspace, and user defaults before its built-in profile.
        let profile = optional_string_any(object, &["profile"])?
            .map(|value| parse_daemon_context_profile(&value))
            .transpose()?;
        let speed = optional_string_any(object, &["speed"])?
            .map(|value| parse_daemon_speed_mode(&value))
            .transpose()?
            .unwrap_or_default();
        let source_mode = optional_string_any(object, &["sourceMode", "source_mode"])?
            .map(|value| parse_daemon_source_mode(&value))
            .transpose()?
            .unwrap_or_default();
        let memory_scope = context_optional_string_any(object, &["memoryScope", "memory_scope"])?
            .map(|value| {
                MemoryScope::parse(&value).ok_or_else(|| {
                    "field `memoryScope` must be self, team, global, workspace, verified, or swarm"
                        .to_owned()
                })
            })
            .transpose()?
            .unwrap_or_default();
        let as_of = context_optional_string_any(object, &["asOf", "as_of"])?
            .map(|value| {
                chrono::DateTime::parse_from_rfc3339(&value)
                    .map(|timestamp| timestamp.with_timezone(&chrono::Utc))
                    .map_err(|_| "field `asOf` must be an RFC3339 timestamp".to_owned())
            })
            .transpose()?;
        let redaction_level = context_optional_string_any(
            object,
            &["redaction", "redactionLevel", "redaction_level"],
        )?
        .map(|value| {
            serde_json::from_value::<RedactionLevel>(serde_json::Value::String(value)).map_err(
                |_| {
                    "field `redaction` must be none, minimal, standard, strict, paranoid, or full"
                        .to_owned()
                },
            )
        })
        .transpose()?
        .unwrap_or(RedactionLevel::Minimal);
        let pack_profile = optional_string_any(object, &["packProfile", "pack_profile"])?
            .map(|value| parse_daemon_pack_output_profile(&value))
            .transpose()?
            .unwrap_or_default();
        let resource_profile =
            optional_string_any(object, &["resourceProfile", "resource_profile"])?
                .map(|value| {
                    value
                        .parse::<PackResourceProfile>()
                        .map_err(|error| error.to_string())
                })
                .transpose()?
                .unwrap_or_default();

        Ok(Self {
            query,
            bead_id: context_optional_string_any(object, &["beadId", "bead_id"])?,
            task_paths: context_string_list_any(object, &["taskPaths", "task_paths"])?,
            workspace_path,
            database_path: optional_path_any(
                object,
                &["databasePath", "database_path", "database"],
            )?,
            index_dir: optional_path_any(object, &["indexDir", "index_dir"])?,
            max_tokens: optional_u32_any(object, &["maxTokens", "max_tokens"])?,
            candidate_pool: optional_u32_any(object, &["candidatePool", "candidate_pool"])?,
            max_results: optional_u32_any(object, &["maxResults", "max_results"])?,
            profile,
            speed,
            source_mode,
            strict_source_mode: optional_bool_any(
                object,
                &["strictSourceMode", "strict_source_mode"],
            )?
            .unwrap_or(false),
            memory_scope,
            no_global: optional_bool_any(object, &["noGlobal", "no_global"])?.unwrap_or(false),
            strict_scope: optional_bool_any(object, &["strictScope", "strict_scope"])?
                .unwrap_or(false),
            as_of,
            include_tombstoned: optional_bool_any(
                object,
                &["includeTombstoned", "include_tombstoned"],
            )?
            .unwrap_or(false),
            include_expired: optional_bool_any(object, &["includeExpired", "include_expired"])?
                .unwrap_or(false),
            include_future: optional_bool_any(object, &["includeFuture", "include_future"])?
                .unwrap_or(false),
            include_stale: optional_bool_any(object, &["includeStale", "include_stale"])?
                .unwrap_or(false),
            require_fresh_sentinels: optional_bool_any(
                object,
                &["requireFreshSentinels", "require_fresh_sentinels"],
            )?
            .unwrap_or(false),
            relevance_floor: context_unit_interval_any(
                object,
                &["relevanceFloor", "relevance_floor"],
            )?,
            ppr_weight: context_unit_interval_any(object, &["pprWeight", "ppr_weight"])?,
            changed_symbols: context_string_list_any(
                object,
                &["changedSymbols", "changed_symbols"],
            )?,
            changed_symbols_from_git: optional_bool_any(
                object,
                &["changedSymbolsFromGit", "changed_symbols_from_git"],
            )?
            .unwrap_or(false),
            redaction_level,
            no_lod: optional_bool_any(object, &["noLod", "no_lod"])?.unwrap_or(false),
            pack_profile,
            resource_profile,
            no_coverage_fill: optional_bool_any(object, &["noCoverageFill", "no_coverage_fill"])?,
            no_rendered_text: optional_bool_any(object, &["noRenderedText", "no_rendered_text"])?,
            no_skipped: optional_bool_any(object, &["noSkipped", "no_skipped"])?,
            no_meta: optional_bool_any(object, &["noMeta", "no_meta"])?,
            include_non_affecting_degradations: optional_bool_any(
                object,
                &[
                    "includeNonAffectingDegradations",
                    "include_non_affecting_degradations",
                ],
            )?,
            explain: optional_bool_any(object, &["explain"])?.unwrap_or(false),
            no_pack_dna: optional_bool_any(object, &["noPackDna", "no_pack_dna"])?.unwrap_or(false),
            read_only: optional_bool_any(object, &["readOnly", "read_only"])?.unwrap_or(false),
            timeout_ms: optional_u64_any(
                object,
                &["timeoutMs", "timeout_ms", "deadlineMs", "deadline_ms"],
            )?,
        })
    }

    fn output_options(&self) -> ContextPackOutputOptions {
        ContextPackOutputOptions::for_profile(self.pack_profile)
            .with_overrides(ContextPackOutputOptionOverrides {
                no_coverage_fill: self.no_coverage_fill,
                no_rendered_text: self.no_rendered_text,
                no_skipped: self.no_skipped,
                no_meta: self.no_meta,
                include_non_affecting_degradations: self.include_non_affecting_degradations,
            })
            .with_resource_profile(self.resource_profile)
            .with_pack_dna(self.explain && !self.no_pack_dna)
    }

    fn context_options(&self, authorized_workspace_id: &str) -> Result<ContextPackOptions, String> {
        let workspace_path = canonical_workspace_path(&self.workspace_path, "workspacePath")?;
        let authorized_workspace =
            canonical_workspace_path(Path::new(authorized_workspace_id), "workspace_id")?;
        if workspace_path != authorized_workspace {
            return Err(
                "field `workspacePath` must identify the authorized envelope `workspace_id`"
                    .to_owned(),
            );
        }
        let database_path = self
            .database_path
            .as_deref()
            .map(|path| canonical_contained_path(&workspace_path, path, "databasePath"))
            .transpose()?;
        let index_dir = self
            .index_dir
            .as_deref()
            .map(|path| canonical_contained_path(&workspace_path, path, "indexDir"))
            .transpose()?;
        let task_paths =
            crate::core::context::normalize_context_task_paths(&workspace_path, &self.task_paths)
                .map_err(|error| error.to_string())?;
        Ok(ContextPackOptions {
            bead_id: self.bead_id.clone(),
            task_paths,
            workspace_path,
            database_path,
            index_dir,
            query: self.query.clone(),
            speed: self.speed,
            source_mode: self.source_mode,
            strict_source_mode: self.strict_source_mode,
            filters: QueryFilters::default(),
            profile: self.profile,
            max_tokens: self.max_tokens,
            candidate_pool: self.candidate_pool,
            max_results: self.max_results,
            include_tombstoned: self.include_tombstoned,
            as_of: self.as_of,
            include_expired: self.include_expired,
            include_future: self.include_future,
            include_stale: self.include_stale,
            require_fresh_sentinels: self.require_fresh_sentinels,
            relevance_floor: self.relevance_floor,
            redaction_level: self.redaction_level,
            memory_scope: self.memory_scope,
            no_global: self.no_global,
            strict_scope: self.strict_scope,
            ppr_weight: self.ppr_weight,
            changed_symbols: self.changed_symbols.clone(),
            changed_symbols_from_git: self.changed_symbols_from_git,
            pagination: None,
            coordination_snapshot_path: None,
            coordination_stale_after_ms: DEFAULT_COORDINATION_STALE_AFTER_MS,
            task_lens: None,
            output_options: self.output_options(),
            persist_pack: !self.read_only,
            baseline_write: None,
            no_lod: self.no_lod,
        })
    }
}

/// New selection controls must be explicitly typed; null cannot silently
/// widen a requested scope or remove a temporal bound. Older optional display
/// strings retain their established null-as-omitted behavior.
fn context_optional_string_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<String>, String> {
    if let Some(key) = keys.iter().find(|key| object.contains_key(**key)) {
        let value = object[*key]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| format!("field `{key}` must be a nonblank string"))?;
        return Ok(Some(value.to_owned()));
    }
    Ok(None)
}

fn context_string_list_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Vec<String>, String> {
    let Some(key) = keys.iter().find(|key| object.contains_key(**key)) else {
        return Ok(Vec::new());
    };
    let invalid =
        || format!("field `{key}` must be a nonblank string or an array of nonblank strings");
    match &object[*key] {
        serde_json::Value::String(value) if !value.trim().is_empty() => Ok(vec![value.clone()]),
        serde_json::Value::Array(values) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .filter(|value| !value.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or_else(&invalid)
            })
            .collect(),
        _ => Err(invalid()),
    }
}

fn context_unit_interval_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<f32>, String> {
    let Some(key) = keys.iter().find(|key| object.contains_key(**key)) else {
        return Ok(None);
    };
    let value = object[*key]
        .as_f64()
        .filter(|value| value.is_finite() && (0.0..=1.0).contains(value))
        .ok_or_else(|| format!("field `{key}` must be a number between 0 and 1"))?;
    #[allow(clippy::cast_possible_truncation)]
    let value = value as f32;
    Ok(Some(value))
}

fn dispatch_context(
    request: &DaemonRequest,
    shutdown: &AtomicBool,
    policy: &DaemonDispatchPolicy,
    defer_advisory_until_socket_write: bool,
    permit: Option<&mut InflightPermit>,
) -> DaemonResponse {
    dispatch_context_with_admission(
        request,
        shutdown,
        policy,
        defer_advisory_until_socket_write,
        permit,
        |workspace, started, timeout_ms, permit| {
            let tickets = policy.adaptive_scheduler.configure_workspace(
                policy.cass_prefetch(),
                workspace,
                &request.agent_id,
            );
            let applied = policy.adaptive_scheduler.admit(
                tickets.scheduler.as_ref(),
                permit,
                shutdown,
                started,
                timeout_ms,
            )?;
            Ok((tickets, applied))
        },
    )
}

/// Keep config I/O and waiting injectable while every caller shares the real
/// parameter/path checks, canonical pack execution, and envelope rendering.
fn dispatch_context_with_admission(
    request: &DaemonRequest,
    shutdown: &AtomicBool,
    policy: &DaemonDispatchPolicy,
    defer_advisory_until_socket_write: bool,
    permit: Option<&mut InflightPermit>,
    admit: impl FnOnce(
        &Path,
        Instant,
        Option<u64>,
        Option<&mut InflightPermit>,
    ) -> Result<(AdaptivePolicyTickets, bool), AdaptiveAdmissionError>,
) -> DaemonResponse {
    let search_advisory_session = policy.search_advisory_session();
    let cass_prefetch = policy.cass_prefetch();
    let prefetch_worker = policy.cass_prefetch_worker.as_ref();
    if shutdown.load(Ordering::SeqCst) {
        return daemon_shutting_down_response(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
        );
    }
    let params = match DaemonContextParams::from_value(&request.params) {
        Ok(params) => params,
        Err(message) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_CONTEXT_PARAMS_INVALID_CODE,
                format!("invalid ee.daemon.context params: {message}"),
            );
        }
    };
    let Some(authorized_workspace_id) = request.workspace_id.as_deref() else {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_CONTEXT_PARAMS_INVALID_CODE,
            "authorized envelope `workspace_id` is missing",
        );
    };
    let context_started = Instant::now();
    if matches!(params.timeout_ms, Some(0)) {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_CONTEXT_DEADLINE_EXCEEDED_CODE,
            "ee.daemon.context deadline expired before pack execution started.",
        );
    }

    let options = match params.context_options(authorized_workspace_id) {
        Ok(options) => options,
        Err(message) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_CONTEXT_PARAMS_INVALID_CODE,
                format!("invalid ee.daemon.context params: {message}"),
            );
        }
    };
    if matches!(
        options.memory_scope,
        MemoryScope::SelfOnly | MemoryScope::Team
    ) {
        // The core resolves agent-scoped admission from EE_AGENT_NAME. The
        // envelope's agent_id attributes this request; it cannot replace the
        // caller-owned scope context with the long-lived daemon's identity.
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_CONTEXT_PARAMS_INVALID_CODE,
            "agent-specific memory scopes remain local",
        );
    }
    let resolved_context_database = crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
    .unwrap_or_else(|_| {
        options
            .database_path
            .clone()
            .unwrap_or_else(|| options.workspace_path.join(".ee/ee.db"))
    });
    policy.read_pools.retain(&resolved_context_database);
    let advisory_workspace_id =
        crate::core::workspace::bound_workspace_id_from_path(&options.workspace_path);
    // Resolve only after the envelope and context paths have been authorized.
    // Capture the policy before pack execution: a later request may revoke it
    // while this request is running, and completion must not re-enable it.
    let (tickets, backoff_applied) = match admit(
        &options.workspace_path,
        context_started,
        params.timeout_ms,
        permit,
    ) {
        Ok(admission) => admission,
        Err(AdaptiveAdmissionError::Deadline) => {
            return daemon_context_deadline_response(
                request,
                "ee.daemon.context deadline expired during adaptive admission.",
            );
        }
        Err(AdaptiveAdmissionError::Shutdown) => {
            return daemon_shutting_down_response(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
            );
        }
        Err(AdaptiveAdmissionError::Overloaded) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_OVERLOADED_CODE,
                "ee.daemon.context foreground capacity or adaptive wait capacity is busy.",
            )
            .with_degraded(DAEMON_OVERLOADED_CODE);
        }
    };
    let prefetch_ticket = tickets.prefetch;
    if shutdown.load(Ordering::SeqCst) {
        return daemon_shutting_down_response(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
        );
    }
    let Some(deadline) = remaining_context_budget(params.timeout_ms, context_started.elapsed())
    else {
        return daemon_context_deadline_response(
            request,
            "ee.daemon.context deadline expired before pack execution started.",
        );
    };
    let execution_started = Instant::now();
    let context_result = run_daemon_context_pack(
        &options,
        "pack",
        context_started,
        params.timeout_ms,
        deadline,
        shutdown,
        policy.request_runtime(),
        &resolved_context_database,
        crate::core::singleflight::daemon_search_singleflight_enabled(),
    );
    policy
        .adaptive_scheduler
        .observe_execution(tickets.scheduler.as_ref(), execution_started.elapsed());
    let (context_run, singleflight_degraded_codes) = match context_result {
        Ok(run) => run,
        Err(ContextPackError::DeadlineExceeded(error)) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_CONTEXT_DEADLINE_EXCEEDED_CODE,
                format!(
                    "ee.daemon.context deadline expired: {}",
                    crate::core::outcome::cancel_message(&error)
                ),
            );
        }
        Err(ContextPackError::Cancelled(_)) => {
            return daemon_shutting_down_response(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
            );
        }
        Err(error) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_CONTEXT_EXECUTION_FAILED_CODE,
                format!("ee.daemon.context could not assemble the canonical pack: {error}"),
            );
        }
    };
    let mut context_response = context_run.response;
    context_response.serving = Some(crate::models::RequestServingMetadata::daemon());
    let context_search_report = context_run.search_report;
    let context_search_advisory_snapshot = context_run.search_advisory_snapshot;

    if shutdown.load(Ordering::SeqCst) {
        return daemon_shutting_down_response(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
        );
    }
    if daemon_context_deadline_expired(context_started, params.timeout_ms) {
        return daemon_context_deadline_response(
            request,
            "ee.daemon.context deadline expired after pack execution.",
        );
    }
    // bd-16pwc.4 increment 2: record this context request against the scoped
    // prefetch history and ask the coordinator for gated warm-fetch
    // candidates. Deliberately placed after the pack is assembled so it can
    // only ever add an envelope degraded code, never change the pack.
    //
    // The SLO field is preferred when a producer filled it. Today's pack
    // builder still leaves it null, which made every real context call skip
    // prefetch. The published meta.json generation is the same value the warm
    // lease rechecks, so filling it from disk is not a placeholder.
    let prefetch_index_dir = crate::core::config_surface::resolve_workspace_index_dir(
        &options.workspace_path,
        Some(&resolved_context_database),
        options.index_dir.as_deref(),
    )
    .unwrap_or_else(|_| {
        crate::config::workspace::resolve_store_index_dir(
            &options.workspace_path,
            Some(&resolved_context_database),
            options.index_dir.as_deref(),
        )
    });
    let prefetch_generation = context_response
        .data
        .slo
        .as_ref()
        .and_then(|slo| slo.actuals.index_generation)
        .or_else(|| crate::core::index::published_index_generation(&prefetch_index_dir));
    let prefetch_prediction = plan_and_observe_cass_prefetch(
        cass_prefetch,
        shutdown,
        &request.agent_id,
        &advisory_workspace_id,
        &params.query,
        prefetch_generation,
        prefetch_ticket,
    );
    let render_options = ContextJsonRenderOptions::from(options.output_options);
    let rendered = render_context_response_json_with_options(&context_response, render_options);
    if daemon_context_deadline_expired(context_started, params.timeout_ms) {
        return daemon_context_deadline_response(
            request,
            "ee.daemon.context deadline expired while rendering the response.",
        );
    }
    let result = match serde_json::from_str::<serde_json::Value>(&rendered) {
        Ok(result) => result,
        Err(error) => {
            return DaemonResponse::err(
                request.request_id.clone(),
                request.agent_id.clone(),
                request.workspace_id.clone(),
                DAEMON_CONTEXT_EXECUTION_FAILED_CODE,
                format!("ee.daemon.context rendered invalid canonical JSON: {error}"),
            );
        }
    };
    let mut pending_delivery =
        PendingSearchAdvisoryDelivery::new(search_advisory_session, &advisory_workspace_id);
    let mut result = result;
    {
        let mut advisory_session = search_advisory_session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        attach_daemon_context_search_advisories_for_delivery(
            &mut result,
            context_search_report.as_ref(),
            &context_search_advisory_snapshot,
            &mut advisory_session,
            &advisory_workspace_id,
            pending_delivery.reservation_mut(),
        );
    }
    if daemon_context_deadline_expired(context_started, params.timeout_ms) {
        return daemon_context_deadline_response(
            request,
            "ee.daemon.context deadline expired while finalizing degradations.",
        );
    }
    let degraded_codes = result
        .pointer("/data/degraded")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("code").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let mut response = DaemonResponse::ok(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        result,
    );
    for code in degraded_codes {
        response = response.with_degraded(code);
    }
    // Prefetch gate outcomes ride on the envelope, never on `/data/degraded`,
    // so the rendered pack stays byte-identical to the non-daemon path.
    if let Some(code) = prefetch_prediction.degraded {
        response = response.with_degraded(code);
    }
    // Runtime contention is transport telemetry, not canonical pack content.
    if backoff_applied {
        response = response.with_degraded(ADAPTIVE_BACKOFF_APPLIED_CODE);
    }
    for code in singleflight_degraded_codes {
        response = response.with_degraded(code);
    }
    if !daemon_response_fits(&response, super::DAEMON_RESPONSE_MAX_BYTES) {
        return DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            DAEMON_CONTEXT_EXECUTION_FAILED_CODE,
            format!(
                "ee.daemon.context response exceeded the {}-byte daemon response cap; lower maxTokens or use the in-process CLI pack path.",
                super::DAEMON_RESPONSE_MAX_BYTES
            ),
        );
    }
    // Submit only after successful rendering and size/deadline checks. This
    // never waits for warming and never modifies the response. It also never
    // awards evidence-use credit HERE: since bd-16pwc.7 the worker stages the
    // topics it actually warmed, and the NEXT request settles them, because a
    // hit is a statement about a later request. Semantic-only requests do not
    // opt into lexical work.
    if params.source_mode != SearchSourceMode::SemanticOnly
        && let Some((worker, generation)) = prefetch_worker.zip(prefetch_generation)
        && let Some(ticket) = prefetch_ticket
    {
        worker.submit(
            prefetch_index_dir,
            generation,
            prefetch_prediction.candidates,
            // Keyed exactly as `plan_and_observe_cass_prefetch` keys its
            // observation: same agent scope, same `advisory_workspace_id`,
            // same generation pair. A different key here would stage credit
            // in a bucket no request ever settles.
            WarmBatchScope {
                agent_scope: AgentScope::new(&request.agent_id),
                workspace: advisory_workspace_id.clone(),
                generation: PrefetchGeneration::new(0, generation),
                corpus_revision: crate::core::index::expected_index_corpus_revision().clone(),
                ticket,
            },
        );
    }
    pending_delivery.finish(response, defer_advisory_until_socket_write)
}

/// Adaptive behavior is opt-in and uses the same defaults, project/user files,
/// and typed environment overrides as the config surface. Optional prefetch
/// must fail closed on invalid configuration without failing a valid pack or
/// exposing configuration contents in a diagnostic.
#[cfg(test)]
fn configure_workspace_cass_prefetch(
    coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
    workspace_path: &Path,
) -> Option<CassPrefetchPolicyTicket> {
    refresh_cass_prefetch_policy(coordinator, || {
        match crate::core::config_surface::merged_workspace_config(workspace_path) {
            Ok(config) => CassPrefetchPolicy::from_config(&config.values.swarm.adaptive),
            Err(_) => {
                tracing::debug!(
                    target: "ee::cass_prefetch",
                    "adaptive prefetch disabled: workspace configuration unavailable"
                );
                CassPrefetchPolicy::default()
            }
        }
    })
}

#[cfg(test)]
fn refresh_cass_prefetch_policy(
    coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
    load_policy: impl FnOnce() -> CassPrefetchPolicy,
) -> Option<CassPrefetchPolicyTicket> {
    // Reserve before configuration I/O, without holding the coordinator lock
    // across filesystem access. An older read must not re-enable prefetch
    // after a newer request has confirmed that it is disabled.
    let refresh = coordinator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .begin_runtime_policy_refresh()?;
    let policy = load_policy();
    coordinator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .finish_runtime_policy_refresh(refresh, policy)
}

/// Post-success CASS prefetch observation + scheduling for one
/// `ee.daemon.context` call (bd-16pwc.4, increment 2).
///
/// Runs only after the pack has already been assembled, and returns at most
/// one degraded code for the daemon envelope. It never touches
/// `context_response`, so retrieval results are byte-identical whether or not
/// prefetch is engaged — the bead's "without mutating retrieval results"
/// invariant holds structurally, not by convention.
///
/// The generation gate is deliberately fail-closed: a run whose SLO block
/// carries no `index_generation` is skipped entirely rather than admitted
/// against a fabricated generation, because a history stamped with a
/// placeholder would be indistinguishable from a real generation-zero index
/// and would survive a reindex it should not have survived.
///
/// `workspace_generation` is pinned to zero on purpose. A daemon is bound to
/// exactly one workspace at start (`DaemonDispatchPolicy::bound_workspace_id`)
/// and the history store is already keyed per `(AgentScope, workspace)`, so
/// the workspace axis cannot vary within one coordinator. Index regeneration
/// is the only live invalidation event here, which is the axis the predictor
/// documents as dominant.
///
/// Determinism: `expected_index_corpus_revision()` is a pure function of the
/// compiled index contract, the coordinator reads no clock, and the history
/// store is `BTreeMap`-backed, so the same call sequence yields the same
/// candidates and the same metrics.
fn plan_and_observe_cass_prefetch(
    coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
    shutdown: &AtomicBool,
    agent_id: &str,
    workspace_id: &str,
    topic: &str,
    index_generation: Option<u64>,
    policy_ticket: Option<CassPrefetchPolicyTicket>,
) -> GatedPrediction {
    let Some(policy_ticket) = policy_ticket else {
        return GatedPrediction::default();
    };
    // Speculative work is the first thing to go when the daemon is stopping.
    if shutdown.load(Ordering::SeqCst) {
        return GatedPrediction::default();
    }
    // Fail closed rather than stamping a placeholder generation.
    let Some(index_generation) = index_generation else {
        return GatedPrediction::default();
    };
    let generation = PrefetchGeneration::new(0, index_generation);
    let corpus_revision = crate::core::index::expected_index_corpus_revision();
    // `AgentScope::new` maps an empty or whitespace-only owner onto the
    // `unknown` sentinel, so an unidentified caller still gets its own
    // isolated history bucket rather than sharing one with a named agent.
    let agent_scope = AgentScope::new(agent_id);

    let mut prefetch = coordinator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !prefetch.policy_ticket_is_current(policy_ticket) {
        return GatedPrediction::default();
    }

    // bd-16pwc.7: settle the PREVIOUS warm batch against this request before
    // anything else. This is the only place that can award a hit, because
    // `WarmFetchOutcome::Hit` is defined as "a LATER real context request used
    // the pre-staged evidence" — warm time cannot know that, and awarding it
    // at predict time would credit topics the foreground interrupt never
    // warmed, which is the common case rather than the edge.
    //
    // THE HIT RULE IS AN APPROXIMATION, stated here so a reviewer judges it
    // instead of discovering it. "This request asked for a topic that was
    // successfully warmed" is not the same claim as "this request was served
    // from the warmed structures". Exact detection would require the search
    // path to report that it read warm state, which it does not expose:
    // warming deliberately drops every document and grants no cached evidence
    // authority. This is the strongest claim supportable without
    // instrumenting search, and bd-16pwc.5 must carry the same caveat
    // wherever it publishes hits/misses.
    prefetch.award_warm_batch_credit(
        &agent_scope,
        workspace_id,
        topic,
        generation,
        corpus_revision,
    );

    // Schedule BEFORE observing, and not the other way round.
    //
    // Observe restarts changed-generation/corpus windows. Scheduling first
    // still matters: report the stale-history refusal instead of silently
    // replacing it with an empty prediction against the fresh window.
    //
    // Reading first is also the right semantics: "given the requests I have
    // already seen, what should I warm next?", gated against the index
    // generation live right now.
    let prediction = prefetch.schedule(&agent_scope, workspace_id, generation, corpus_revision);

    // Now record the current request so the NEXT context call has it.
    // `observe` redacts the topic at `TopicId` construction (bd-3aczq), so a
    // secret-bearing task string never reaches the history or the candidates.
    prefetch.observe(
        agent_scope,
        workspace_id.to_owned(),
        topic.to_owned(),
        generation,
        corpus_revision,
    );

    prediction
}

// Keep the existing envelope/isolation regressions on their original seam.
#[cfg(test)]
fn observe_and_schedule_cass_prefetch(
    coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
    shutdown: &AtomicBool,
    agent_id: &str,
    workspace_id: &str,
    topic: &str,
    index_generation: Option<u64>,
) -> Option<&'static str> {
    let ticket = coordinator
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .configure_runtime_policy(CassPrefetchPolicy::from_config(
            &crate::config::SwarmAdaptiveConfig {
                enabled: Some(true),
                ..Default::default()
            },
        ));
    plan_and_observe_cass_prefetch(
        coordinator,
        shutdown,
        agent_id,
        workspace_id,
        topic,
        index_generation,
        ticket,
    )
    .degraded
}

fn attach_daemon_context_search_advisories_for_delivery(
    response: &mut serde_json::Value,
    search_report: Option<&SearchReport>,
    search_advisory_snapshot: &ContextSearchAdvisorySnapshot,
    session: &mut SearchAdvisorySession,
    workspace_id: &str,
    reservation: &mut SearchAdvisoryDeliveryReservation,
) {
    if let Some(search_report) = search_report {
        attach_context_search_advisories_for_delivery(
            response,
            search_report,
            session,
            workspace_id,
            reservation,
        );
    } else {
        attach_context_cached_search_advisories_for_delivery(
            response,
            search_advisory_snapshot,
            session,
            workspace_id,
            reservation,
        );
    }
}

#[cfg(test)]
fn filter_context_large_gap_advisory_for_delivery(
    response: &mut serde_json::Value,
    session: &mut SearchAdvisorySession,
    workspace_id: &str,
    reservation: &mut SearchAdvisoryDeliveryReservation,
) {
    filter_context_large_gap_advisory_inner(response, session, workspace_id, Some(reservation));
}

#[cfg(test)]
fn filter_context_large_gap_advisory_inner(
    response: &mut serde_json::Value,
    session: &mut SearchAdvisorySession,
    workspace_id: &str,
    reservation: Option<&mut SearchAdvisoryDeliveryReservation>,
) {
    const CODE: &str = "search_index_large_gap";
    let has_large_gap = ["/degraded", "/data/degraded"].into_iter().any(|pointer| {
        response
            .pointer(pointer)
            .and_then(serde_json::Value::as_array)
            .is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry.get("code").and_then(serde_json::Value::as_str) == Some(CODE)
                })
            })
    });
    let emit_large_gap = match reservation {
        Some(reservation) => session.emit_large_gap_while_active_for_delivery(
            workspace_id,
            has_large_gap,
            reservation,
        ),
        None => session.emit_large_gap_while_active(workspace_id, has_large_gap),
    }
    .should_emit();
    if emit_large_gap {
        return;
    }
    if !has_large_gap {
        return;
    }
    for pointer in ["/degraded", "/data/degraded"] {
        if let Some(entries) = response
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_array_mut)
        {
            entries.retain(|entry| {
                entry.get("code").and_then(serde_json::Value::as_str) != Some(CODE)
            });
        }
    }
}

fn daemon_context_deadline_expired(started: Instant, timeout_ms: Option<u64>) -> bool {
    remaining_context_budget(timeout_ms, started.elapsed()).is_none()
}

fn daemon_context_deadline_response(
    request: &DaemonRequest,
    message: &'static str,
) -> DaemonResponse {
    DaemonResponse::err(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        DAEMON_CONTEXT_DEADLINE_EXCEEDED_CODE,
        message,
    )
}

fn required_string_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<String, String> {
    let Some(value) = optional_string_any(object, keys)? else {
        return Err(format!("missing required field `{}`", keys[0]));
    };
    if value.trim().is_empty() {
        return Err(format!("field `{}` must not be blank", keys[0]));
    }
    Ok(value)
}

/// Read the first present alias. An explicit null means absence and still
/// takes precedence over later aliases, just like a present string. Other
/// JSON types remain invalid; they must not fall through to a later alias.
fn optional_string_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<String>, String> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            if value.is_null() {
                return Ok(None);
            }
            return value
                .as_str()
                .map(|text| Some(text.to_owned()))
                .ok_or_else(|| format!("field `{key}` must be a string"));
        }
    }
    Ok(None)
}

fn required_path_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<PathBuf, String> {
    let value = required_string_any(object, keys)?;
    Ok(PathBuf::from(value))
}

fn optional_path_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<PathBuf>, String> {
    optional_string_any(object, keys).map(|value| value.map(PathBuf::from))
}

fn optional_bool_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<bool>, String> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            return value
                .as_bool()
                .map(Some)
                .ok_or_else(|| format!("field `{key}` must be a boolean"));
        }
    }
    Ok(None)
}

fn optional_u32_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<u32>, String> {
    optional_u64_any(object, keys)?
        .map(|value| {
            u32::try_from(value).map_err(|_| format!("field `{}` must fit in u32", keys[0]))
        })
        .transpose()
}

fn optional_u64_any(
    object: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Result<Option<u64>, String> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            return value
                .as_u64()
                .map(Some)
                .ok_or_else(|| format!("field `{key}` must be an unsigned integer"));
        }
    }
    Ok(None)
}

fn parse_daemon_context_profile(value: &str) -> Result<ContextPackProfile, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "compact" => Ok(ContextPackProfile::Compact),
        "balanced" => Ok(ContextPackProfile::Balanced),
        "grounding" => Ok(ContextPackProfile::Grounding),
        "orientation" => Ok(ContextPackProfile::Orientation),
        "thorough" => Ok(ContextPackProfile::Thorough),
        "submodular" => Ok(ContextPackProfile::Submodular),
        _ => Err(format!(
            "Invalid context profile `{value}`. Expected compact, balanced, grounding, orientation, thorough, or submodular."
        )),
    }
}

fn parse_daemon_speed_mode(value: &str) -> Result<SpeedMode, String> {
    match value {
        "instant" => Ok(SpeedMode::Instant),
        "default" => Ok(SpeedMode::Default),
        "quality" => Ok(SpeedMode::Quality),
        _ => Err(format!(
            "Invalid speed mode `{value}`. Expected instant, default, or quality."
        )),
    }
}

fn parse_daemon_source_mode(value: &str) -> Result<SearchSourceMode, String> {
    match value {
        "lexical_only" => Ok(SearchSourceMode::LexicalOnly),
        "semantic_only" => Ok(SearchSourceMode::SemanticOnly),
        "hybrid" => Ok(SearchSourceMode::Hybrid),
        _ => Err(format!(
            "Invalid source mode `{value}`. Expected lexical_only, semantic_only, or hybrid."
        )),
    }
}

fn parse_daemon_pack_output_profile(
    value: &str,
) -> Result<crate::core::context::ContextPackOutputProfile, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "lean" => Ok(crate::core::context::ContextPackOutputProfile::Lean),
        "standard" => Ok(crate::core::context::ContextPackOutputProfile::Standard),
        "verbose" => Ok(crate::core::context::ContextPackOutputProfile::Verbose),
        _ => Err(format!(
            "Invalid pack output profile `{value}`. Expected lean, standard, or verbose."
        )),
    }
}

fn daemon_method_authority(method: &str) -> Option<DaemonAuthority> {
    match method {
        METHOD_CAPABILITIES | METHOD_ECHO | METHOD_SHUTDOWN | METHOD_TELEMETRY => {
            Some(DaemonAuthority::SameUid)
        }
        METHOD_CONTEXT
        | METHOD_SEARCH
        | METHOD_PACK_SEARCH
        | METHOD_WRITE
        | METHOD_WRITE_JOURNAL
        | METHOD_WRITE_JOURNAL_V2
        | METHOD_ORIENT_HOOK
        | METHOD_RECALL => Some(DaemonAuthority::SameUidWorkspace),
        _ => None,
    }
}

fn authorize_daemon_method(
    request: &DaemonRequest,
    authority: DaemonAuthority,
    bound_workspace_id: Option<&str>,
) -> Result<(), DaemonResponse> {
    match authority {
        DaemonAuthority::SameUid => Ok(()),
        DaemonAuthority::SameUidWorkspace => {
            let workspace_id = request
                .workspace_id
                .as_deref()
                .map(str::trim)
                .filter(|workspace_id| !workspace_id.is_empty());
            let Some(workspace_id) = workspace_id else {
                return Err(method_unauthorized_response(
                    request,
                    "registered daemon method requires a non-empty workspace_id",
                ));
            };
            if let Some(bound_workspace_id) = bound_workspace_id
                && !workspace_ids_match(workspace_id, bound_workspace_id)
            {
                return Err(method_unauthorized_response(
                    request,
                    "registered daemon method is not authorized for this daemon workspace",
                ));
            }
            Ok(())
        }
    }
}

fn workspace_ids_match(requested: &str, bound: &str) -> bool {
    if requested == bound {
        return true;
    }
    let requested = Path::new(requested);
    let bound = Path::new(bound);
    fs::canonicalize(requested)
        .ok()
        .zip(fs::canonicalize(bound).ok())
        .is_some_and(|(requested, bound)| requested == bound)
}

fn method_unauthorized_response(request: &DaemonRequest, message: &'static str) -> DaemonResponse {
    DaemonResponse::err(
        request.request_id.clone(),
        request.agent_id.clone(),
        request.workspace_id.clone(),
        DAEMON_METHOD_UNAUTHORIZED_CODE,
        message,
    )
    .with_degraded(DAEMON_METHOD_UNAUTHORIZED_CODE)
}

#[allow(clippy::expect_used)]
fn daemon_capabilities_result(policy: &DaemonDispatchPolicy) -> serde_json::Value {
    let bound_workspace_id = policy.bound_workspace_id();
    serde_json::json!({
        "protocol": "ee.daemon",
        "workspace_path": bound_workspace_id,
        "request_schemas": [super::DAEMON_REQUEST_SCHEMA_V1],
        "response_schemas": [super::DAEMON_RESPONSE_SCHEMA_V1],
        "methods": [
            METHOD_CAPABILITIES,
            METHOD_CONTEXT,
            METHOD_ECHO,
            METHOD_SEARCH,
            METHOD_PACK_SEARCH,
            METHOD_ORIENT_HOOK,
            METHOD_RECALL,
            METHOD_SHUTDOWN,
            METHOD_TELEMETRY,
            METHOD_WRITE,
            METHOD_WRITE_JOURNAL,
            METHOD_WRITE_JOURNAL_V2
        ],
        "authorization": {
            "ee.daemon.capabilities": daemon_method_authority(METHOD_CAPABILITIES).expect("registered method").as_wire_label(),
            "ee.daemon.context": daemon_method_authority(METHOD_CONTEXT).expect("registered method").as_wire_label(),
            "ee.daemon.echo": daemon_method_authority(METHOD_ECHO).expect("registered method").as_wire_label(),
            "ee.daemon.search": daemon_method_authority(METHOD_SEARCH).expect("registered method").as_wire_label(),
            "ee.daemon.pack_search": daemon_method_authority(METHOD_PACK_SEARCH).expect("registered method").as_wire_label(),
            "ee.daemon.orient_hook": daemon_method_authority(METHOD_ORIENT_HOOK).expect("registered method").as_wire_label(),
            "ee.daemon.recall": daemon_method_authority(METHOD_RECALL).expect("registered method").as_wire_label(),
            "ee.daemon.shutdown": daemon_method_authority(METHOD_SHUTDOWN).expect("registered method").as_wire_label(),
            "ee.daemon.telemetry": daemon_method_authority(METHOD_TELEMETRY).expect("registered method").as_wire_label(),
            "ee.daemon.write": daemon_method_authority(METHOD_WRITE).expect("registered method").as_wire_label(),
            "ee.daemon.write_journal": daemon_method_authority(METHOD_WRITE_JOURNAL).expect("registered method").as_wire_label(),
            "ee.daemon.write_journal.v2": daemon_method_authority(METHOD_WRITE_JOURNAL_V2).expect("registered method").as_wire_label()
        },
        "method_schemas": {
            "ee.daemon.write_journal.v2": {
                "response": "ee.daemon.write.v1",
                "storage_binding": DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1
            },
            "ee.daemon.write": {
                "response": "ee.daemon.write.v1",
                "idempotency": DAEMON_REMEMBER_IDEMPOTENCY_SCHEMA_V1,
                "typed_fields": crate::models::memory::TYPED_MEMORY_FIELDS_SCHEMA_V2
            },
            "ee.daemon.orient_hook": {
                "request": DAEMON_ORIENT_HOOK_REQUEST_SCHEMA_V1,
                "response": DAEMON_MEMORY_READ_RESPONSE_SCHEMA_V1
            },
            "ee.daemon.recall": {
                "request": DAEMON_RECALL_REQUEST_SCHEMA_V1,
                "response": DAEMON_MEMORY_READ_RESPONSE_SCHEMA_V1
            },
            "ee.daemon.search": {
                "request": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "response": DAEMON_SEARCH_RESPONSE_SCHEMA_V4
            },
            "ee.daemon.pack_search": {
                "request": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "response": DAEMON_PACK_SEARCH_RESPONSE_SCHEMA_V4
            }
        },
        // GH #37: lets a client tell "this daemon is still loading its model"
        // apart from "this daemon cannot serve search", so a bounded fallback
        // can say something actionable instead of a bare deadline message.
        "warm": {
            "posture": warm_posture_label(policy.search_warm_state.load(Ordering::Acquire))
        },
        "forward_compat": {
            "v1_unknown_fields": "rejected",
            "v1_unknown_methods": DAEMON_UNKNOWN_METHOD_CODE,
            "v2_migration": "Call ee.daemon.capabilities with ee.daemon.request.v1 before sending any non-v1 schema or method; downgrade to an advertised schema/method when absent."
        }
    })
}

/// Open a UDS client connection to a running daemon and send exactly
/// one request, returning the parsed response. The CLI client uses
/// this for `ee daemon status` round-trip checks and for any future
/// hot-path proxy calls.
pub fn client_round_trip(
    socket_path: &Path,
    request: &DaemonRequest,
) -> Result<DaemonResponse, ClientError> {
    client_round_trip_before(
        socket_path,
        request,
        Instant::now() + DAEMON_DEFAULT_RPC_TIMEOUT,
    )
}

/// Apply a caller-owned cumulative deadline to connection establishment and
/// one daemon round-trip's framed I/O. The deadline may be shared across
/// capability negotiation and the method call so per-request socket timeouts
/// cannot accidentally multiply it.
pub fn client_round_trip_before(
    socket_path: &Path,
    request: &DaemonRequest,
    deadline: Instant,
) -> Result<DaemonResponse, ClientError> {
    let mut stream = connect_client_before(socket_path, deadline)?;
    set_client_deadline(&stream, deadline)?;

    let body = serde_json::to_vec(request).map_err(ClientError::Encode)?;
    use std::io::Write;
    let length = u32::try_from(body.len())
        .map_err(|_| ClientError::RequestTooLarge { actual: body.len() })?;
    client_write_all_before(&mut stream, &length.to_be_bytes(), deadline)?;
    client_write_all_before(&mut stream, &body, deadline)?;
    set_client_deadline(&stream, deadline)?;
    stream
        .flush()
        .map_err(|error| client_io_error(error, deadline))?;

    // Read the response with the same frame shape.
    let mut response_prefix = [0_u8; 4];
    client_read_exact_before(&mut stream, &mut response_prefix, deadline)?;
    let announced = u32::from_be_bytes(response_prefix);
    let announced_usize =
        usize::try_from(announced).map_err(|_| ClientError::ResponseTooLarge { announced })?;
    if announced_usize > super::DAEMON_RESPONSE_MAX_BYTES {
        return Err(ClientError::ResponseTooLarge { announced });
    }
    let mut buffer = vec![0_u8; announced_usize];
    client_read_exact_before(&mut stream, &mut buffer, deadline)?;
    let response: DaemonResponse = serde_json::from_slice(&buffer).map_err(ClientError::Decode)?;
    if response.schema != super::DAEMON_RESPONSE_SCHEMA_V1 {
        return Err(ClientError::ResponseSchemaMismatch {
            expected: super::DAEMON_RESPONSE_SCHEMA_V1,
            actual: response.schema,
        });
    }
    if response.request_id != request.request_id {
        return Err(ClientError::ResponseRequestIdMismatch {
            expected: request.request_id.clone(),
            actual: response.request_id,
        });
    }
    if response.agent_id != request.agent_id {
        return Err(ClientError::ResponseAgentIdMismatch {
            expected: request.agent_id.clone(),
            actual: response.agent_id,
        });
    }
    if response.workspace_id != request.workspace_id {
        return Err(ClientError::ResponseWorkspaceIdMismatch {
            expected: request.workspace_id.clone(),
            actual: response.workspace_id,
        });
    }
    Ok(response)
}

fn nonblocking_client_socket() -> Result<UnixStream, ClientError> {
    use rustix::net::{AddressFamily, SocketType};

    // Linux can set these atomically; Darwin has neither socket flag and
    // needs the same descriptor setup used by a standard UnixStream.
    #[cfg(target_os = "linux")]
    let socket = rustix::net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        rustix::net::SocketFlags::CLOEXEC | rustix::net::SocketFlags::NONBLOCK,
        None,
    )
    .map_err(|error| ClientError::Connect(error.into()))?;
    #[cfg(not(target_os = "linux"))]
    let socket = {
        let socket = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)
            .map_err(|error| ClientError::Connect(error.into()))?;
        rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC)
            .map_err(|error| ClientError::Connect(error.into()))?;
        rustix::io::ioctl_fionbio(&socket, true)
            .map_err(|error| ClientError::Connect(error.into()))?;
        socket
    };
    #[cfg(target_vendor = "apple")]
    rustix::net::sockopt::set_socket_nosigpipe(&socket, true)
        .map_err(|error| ClientError::Connect(error.into()))?;
    Ok(UnixStream::from(socket))
}

fn connect_client_before(socket_path: &Path, deadline: Instant) -> Result<UnixStream, ClientError> {
    ensure_client_deadline(deadline)?;
    let address = rustix::net::SocketAddrUnix::new(socket_path)
        .map_err(|error| ClientError::Connect(error.into()))?;
    loop {
        ensure_client_deadline(deadline)?;
        let stream = nonblocking_client_socket()?;
        match rustix::net::connect(&stream, &address) {
            Ok(()) => {}
            Err(rustix::io::Errno::INPROGRESS) => {
                wait_for_client_connect(&stream, deadline)?;
            }
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {
                // Linux AF_UNIX returns EAGAIN for a full accept queue without
                // starting a connection. Polling that socket can report writable
                // with SO_ERROR=0 even though it is unconnected. Retry with a new
                // socket, retaining the caller's deadline and no background worker.
                drop(stream);
                thread::sleep(ensure_client_deadline(deadline)?.min(Duration::from_millis(5)));
                continue;
            }
            Err(error) => return Err(ClientError::Connect(error.into())),
        }
        ensure_client_deadline(deadline)?;
        return Ok(stream);
    }
}

fn wait_for_client_connect(stream: &UnixStream, deadline: Instant) -> Result<(), ClientError> {
    wait_for_client_ready(stream, rustix::event::PollFlags::OUT, deadline).map_err(|error| {
        match error {
            ClientError::Io(error) => ClientError::Connect(error),
            other => other,
        }
    })?;
    rustix::net::sockopt::socket_error(stream)
        .and_then(|result| result)
        .map_err(|error| ClientError::Connect(error.into()))
}

fn wait_for_client_ready(
    stream: &UnixStream,
    events: rustix::event::PollFlags,
    deadline: Instant,
) -> Result<(), ClientError> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    loop {
        // Keep each wait representable by platforms whose poll timeout is an
        // i32 number of milliseconds, even for an unusually distant deadline.
        let remaining = ensure_client_deadline(deadline)?.min(Duration::from_secs(60));
        let timeout = Timespec::try_from(remaining)
            .map_err(|error| ClientError::Io(io::Error::other(error)))?;
        let mut descriptors = [PollFd::new(stream, events)];
        match poll(&mut descriptors, Some(&timeout)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(ClientError::Io(error.into())),
            Ok(_) => {
                ensure_client_deadline(deadline)?;
                if descriptors[0].revents().contains(PollFlags::NVAL) {
                    return Err(ClientError::Io(rustix::io::Errno::BADF.into()));
                }
                return Ok(());
            }
        }
    }
}

fn client_write_all_before(
    stream: &mut UnixStream,
    mut buffer: &[u8],
    deadline: Instant,
) -> Result<(), ClientError> {
    use std::io::Write;

    // SO_SNDTIMEO alone can restart inside one Darwin send while the peer
    // slowly drains it. Nonblocking calls leave all waiting under our deadline.
    stream.set_nonblocking(true).map_err(ClientError::Io)?;
    while !buffer.is_empty() {
        set_client_deadline(stream, deadline)?;
        match stream.write(buffer) {
            Ok(0) => {
                return Err(client_io_error(
                    io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write the complete daemon request",
                    ),
                    deadline,
                ));
            }
            Ok(written) => buffer = &buffer[written..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_for_client_ready(stream, rustix::event::PollFlags::OUT, deadline)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(client_io_error(error, deadline)),
        }
    }
    ensure_client_deadline(deadline).map(|_| ())
}

fn client_read_exact_before(
    stream: &mut UnixStream,
    mut buffer: &mut [u8],
    deadline: Instant,
) -> Result<(), ClientError> {
    use std::io::Read;

    stream.set_nonblocking(true).map_err(ClientError::Io)?;
    while !buffer.is_empty() {
        set_client_deadline(stream, deadline)?;
        match stream.read(buffer) {
            Ok(0) => {
                return Err(client_io_error(
                    io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "failed to read the complete daemon response",
                    ),
                    deadline,
                ));
            }
            Ok(read) => buffer = &mut buffer[read..],
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                wait_for_client_ready(stream, rustix::event::PollFlags::IN, deadline)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(client_io_error(error, deadline)),
        }
    }
    ensure_client_deadline(deadline).map(|_| ())
}

fn ensure_client_deadline(deadline: Instant) -> Result<Duration, ClientError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(ClientError::DeadlineExceeded)
}

fn set_client_deadline(stream: &UnixStream, deadline: Instant) -> Result<(), ClientError> {
    let remaining = ensure_client_deadline(deadline)?;
    let result = stream
        .set_read_timeout(Some(remaining))
        .and_then(|()| stream.set_write_timeout(Some(remaining)));
    // Darwin rejects SO_RCVTIMEO/SO_SNDTIMEO with EINVAL after the peer
    // closes, even while its complete reply is buffered. Drain that reply
    // without blocking instead of discarding it as a timeout-setting error.
    // Nonblocking mode also preserves bounded I/O if EINVAL has another cause.
    #[cfg(target_vendor = "apple")]
    if result
        .as_ref()
        .is_err_and(|error| error.raw_os_error() == Some(libc::EINVAL))
    {
        return stream.set_nonblocking(true).map_err(ClientError::Io);
    }
    result.map_err(ClientError::Io)
}

fn client_io_error(error: io::Error, deadline: Instant) -> ClientError {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) || Instant::now() >= deadline
    {
        ClientError::DeadlineExceeded
    } else {
        ClientError::Io(error)
    }
}

/// Errors that can occur on the client side of a UDS round-trip.
#[derive(Debug)]
pub enum ClientError {
    DeadlineExceeded,
    Connect(io::Error),
    Io(io::Error),
    Encode(serde_json::Error),
    Decode(serde_json::Error),
    RequestTooLarge {
        actual: usize,
    },
    ResponseTooLarge {
        announced: u32,
    },
    ResponseSchemaMismatch {
        expected: &'static str,
        actual: String,
    },
    ResponseRequestIdMismatch {
        expected: String,
        actual: String,
    },
    ResponseAgentIdMismatch {
        expected: String,
        actual: String,
    },
    ResponseWorkspaceIdMismatch {
        expected: Option<String>,
        actual: Option<String>,
    },
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DeadlineExceeded => write!(formatter, "daemon round-trip deadline exceeded"),
            Self::Connect(source) => {
                write!(formatter, "failed to connect to daemon socket: {source}")
            }
            Self::Io(source) => write!(formatter, "io error during daemon round-trip: {source}"),
            Self::Encode(source) => write!(formatter, "failed to encode daemon request: {source}"),
            Self::Decode(source) => write!(formatter, "failed to decode daemon response: {source}"),
            Self::RequestTooLarge { actual } => write!(
                formatter,
                "daemon request is {actual} bytes which exceeds the {}-byte cap",
                super::DAEMON_REQUEST_MAX_BYTES
            ),
            Self::ResponseTooLarge { announced } => write!(
                formatter,
                "daemon response announced {announced} bytes which exceeds the {}-byte cap",
                super::DAEMON_RESPONSE_MAX_BYTES
            ),
            Self::ResponseSchemaMismatch { expected, actual } => write!(
                formatter,
                "daemon response schema mismatch: expected {expected}, got {actual}"
            ),
            Self::ResponseRequestIdMismatch { expected, actual } => write!(
                formatter,
                "daemon response request_id mismatch: sent {expected}, got {actual}"
            ),
            Self::ResponseAgentIdMismatch { expected, actual } => write!(
                formatter,
                "daemon response agent_id mismatch: sent {expected}, got {actual}"
            ),
            Self::ResponseWorkspaceIdMismatch { expected, actual } => write!(
                formatter,
                "daemon response workspace_id mismatch: sent {}, got {}",
                expected.as_deref().unwrap_or("<absent>"),
                actual.as_deref().unwrap_or("<absent>")
            ),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::DeadlineExceeded => None,
            Self::Connect(source) | Self::Io(source) => Some(source),
            Self::Encode(source) | Self::Decode(source) => Some(source),
            Self::RequestTooLarge { .. }
            | Self::ResponseTooLarge { .. }
            | Self::ResponseSchemaMismatch { .. }
            | Self::ResponseRequestIdMismatch { .. }
            | Self::ResponseAgentIdMismatch { .. }
            | Self::ResponseWorkspaceIdMismatch { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::search::MAX_SEARCH_ADVISORY_WORKSPACES;
    use crate::daemon::protocol::DaemonResponseDelivery;

    const TEST_AGENT_ID: &str = "agent-daemon-server-test";
    const TEST_WORKSPACE_ID: &str = "workspace-daemon-server-test";

    /// bd-ijg41: the inflight pool must SURVIVE a poisoned mutex, not panic on
    /// it. Before this test the four lock sites called `.expect(..)`, and the
    /// one in `impl Drop for InflightPermit` was the dangerous one: a panic
    /// inside a Drop that is itself unwinding is a double panic, which aborts
    /// the process rather than failing one request.
    ///
    /// Without a PLANTED poisoning the change is unobservable, so this panics a
    /// spawned thread while it holds the guard and then asserts the pool still
    /// works.
    #[test]
    fn inflight_pool_recovers_from_a_poisoned_mutex() {
        // `InflightPool::new` already returns `Arc<Self>`; wrapping it again
        // would be `Arc<Arc<_>>` and would not compile.
        let pool = InflightPool::new(2);

        let poisoner = Arc::clone(&pool);
        let handle = std::thread::spawn(move || {
            let _guard = poisoner
                .inflight
                .lock()
                .expect("a fresh mutex is not poisoned");
            panic!("deliberate poisoning for bd-ijg41");
        });
        assert!(
            handle.join().is_err(),
            "the spawned thread must have panicked"
        );

        // CONTROL. Without this the test would still pass if the poisoning
        // silently failed to happen, which would make every assertion below
        // decoration rather than evidence.
        assert!(
            pool.inflight.is_poisoned(),
            "the mutex must actually be poisoned or this test proves nothing"
        );

        // try_acquire must keep admitting work (the :446 site).
        let mut permit = pool
            .try_acquire()
            .expect("try_acquire must recover from a poisoned mutex");
        assert!(
            permit.suspend(),
            "suspension must recover poisoned accounting"
        );
        assert!(pool.wait_until_idle(Duration::ZERO));
        assert!(!pool.wait_until_drained(Duration::ZERO));
        assert!(
            permit.resume(),
            "resumption must recover poisoned accounting"
        );

        // Dropping exercises the abort path (the :408 site): on the old code
        // this Drop would panic against the poisoned mutex.
        drop(permit);

        // wait_until_idle covers the remaining two sites, and reaching idle
        // proves the permit was decremented rather than leaked.
        assert!(
            pool.wait_until_idle(Duration::from_secs(5)),
            "pool must report idle after the permit is dropped"
        );
        assert!(pool.wait_until_drained(Duration::ZERO));
    }

    fn context_request(
        request_id: &'static str,
        agent_id: &'static str,
        params: serde_json::Value,
    ) -> DaemonRequest {
        let mut request = DaemonRequest::new(request_id, agent_id, METHOD_CONTEXT, params);
        request.workspace_id = Some(TEST_WORKSPACE_ID.to_owned());
        request
    }

    fn search_request(params: serde_json::Value) -> DaemonRequest {
        let mut request = DaemonRequest::new(
            "req-search-contract-001",
            TEST_AGENT_ID,
            METHOD_SEARCH,
            params,
        );
        request.workspace_id = Some("/tmp/ee-daemon-search-contract".to_owned());
        request
    }

    // ---- bd-16pwc.4 increment 2: daemon CASS prefetch wiring ----

    const PREFETCH_WORKSPACE: &str = "/tmp/ee-daemon-prefetch";

    fn prefetch_coordinator() -> Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>> {
        Mutex::new(CassPrefetchCoordinator::new())
    }

    /// One `ee.daemon.context` call's worth of prefetch work.
    fn prefetch_call(
        coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
        shutdown: &AtomicBool,
        agent_id: &str,
        topic: &str,
        index_generation: Option<u64>,
    ) -> Option<&'static str> {
        observe_and_schedule_cass_prefetch(
            coordinator,
            shutdown,
            agent_id,
            PREFETCH_WORKSPACE,
            topic,
            index_generation,
        )
    }

    fn prefetch_metrics(
        coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
    ) -> crate::core::cass_prefetch::CassPrefetchMetrics {
        coordinator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .metrics_for(PREFETCH_WORKSPACE)
            .cloned()
            .unwrap_or_default()
    }

    /// Observations recorded for one `(agent, workspace)` bucket. Histories
    /// are keyed per agent; metrics are keyed per workspace, so this must go
    /// through `history_for` rather than any metrics count.
    fn prefetch_history_len(
        coordinator: &Mutex<CassPrefetchCoordinator<RecencyWeightedFrequencyPredictor>>,
        agent_id: &str,
    ) -> usize {
        coordinator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .history_for(&AgentScope::new(agent_id), PREFETCH_WORKSPACE)
            .map_or(0, |history| history.len())
    }

    #[test]
    fn cass_prefetch_default_disabled_does_not_observe_or_measure_requests() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);
        let ticket = coordinator
            .lock()
            .unwrap()
            .configure_runtime_policy(CassPrefetchPolicy::default());
        assert!(ticket.is_none());
        for topic in ["deploy", "release", "rollback"] {
            let prediction = plan_and_observe_cass_prefetch(
                &coordinator,
                &shutdown,
                TEST_AGENT_ID,
                PREFETCH_WORKSPACE,
                topic,
                Some(7),
                ticket,
            );
            assert!(prediction.candidates.is_empty());
            assert_eq!(prediction.degraded, None);
        }
        let guard = coordinator.lock().unwrap();
        assert!(
            guard
                .history_for(&AgentScope::new(TEST_AGENT_ID), PREFETCH_WORKSPACE)
                .is_none()
        );
        assert!(guard.metrics_for(PREFETCH_WORKSPACE).is_none());
    }

    #[test]
    fn cass_prefetch_stale_config_read_cannot_override_newer_disabled_policy() {
        let enabled = CassPrefetchPolicy::from_config(&crate::config::SwarmAdaptiveConfig {
            enabled: Some(true),
            ..Default::default()
        });
        for initially_enabled in [false, true] {
            let coordinator = prefetch_coordinator();
            let shutdown = AtomicBool::new(false);
            let initial = refresh_cass_prefetch_policy(&coordinator, || {
                if initially_enabled {
                    enabled
                } else {
                    CassPrefetchPolicy::default()
                }
            });
            let stale = refresh_cass_prefetch_policy(&coordinator, || {
                // The old read has already obtained enabled settings. Before
                // it finishes, another request reads disabled settings. With
                // an initially disabled coordinator this does not change the
                // policy epoch, but it must still supersede the old read.
                let newer = refresh_cass_prefetch_policy(&coordinator, CassPrefetchPolicy::default);
                assert!(newer.is_none());
                enabled
            });
            assert!(stale.is_none(), "initially enabled: {initially_enabled}");
            let prediction = plan_and_observe_cass_prefetch(
                &coordinator,
                &shutdown,
                TEST_AGENT_ID,
                PREFETCH_WORKSPACE,
                "stale enabled read",
                Some(7),
                stale,
            );
            assert!(prediction.candidates.is_empty());
            let guard = coordinator.lock().unwrap();
            if let Some(initial) = initial {
                assert!(!guard.policy_ticket_is_current(initial));
            }
            assert!(
                guard
                    .history_for(&AgentScope::new(TEST_AGENT_ID), PREFETCH_WORKSPACE)
                    .is_none()
            );
            assert!(guard.metrics_for(PREFETCH_WORKSPACE).is_none());
        }
    }

    #[test]
    fn cass_prefetch_stale_config_read_stays_revoked_after_disable_and_reenable() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);
        let enabled = CassPrefetchPolicy::from_config(&crate::config::SwarmAdaptiveConfig {
            enabled: Some(true),
            ..Default::default()
        });
        let initial = refresh_cass_prefetch_policy(&coordinator, || enabled).unwrap();
        let mut current = None;
        let stale = refresh_cass_prefetch_policy(&coordinator, || {
            assert!(
                refresh_cass_prefetch_policy(&coordinator, CassPrefetchPolicy::default).is_none()
            );
            current = refresh_cass_prefetch_policy(&coordinator, || enabled);
            enabled
        });
        assert!(stale.is_none());
        let current = current.unwrap();
        {
            let guard = coordinator.lock().unwrap();
            assert!(!guard.policy_ticket_is_current(initial));
            assert!(guard.policy_ticket_is_current(current));
        }
        // Neither the original request's worker ticket nor the delayed
        // configuration read may observe topics under the re-enabled policy.
        for ticket in [Some(initial), stale, Some(current)] {
            plan_and_observe_cass_prefetch(
                &coordinator,
                &shutdown,
                TEST_AGENT_ID,
                PREFETCH_WORKSPACE,
                "current request",
                Some(7),
                ticket,
            );
        }
        assert_eq!(prefetch_history_len(&coordinator, TEST_AGENT_ID), 1);
        assert_eq!(prefetch_metrics(&coordinator).history_too_short, 1);
    }

    #[test]
    fn cass_prefetch_inflight_request_cannot_reenable_revoked_policy() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);
        let enabled = CassPrefetchPolicy::from_config(&crate::config::SwarmAdaptiveConfig {
            enabled: Some(true),
            ..Default::default()
        });
        let ticket = coordinator
            .lock()
            .unwrap()
            .configure_runtime_policy(enabled);
        // Another authorized request disables prefetch while this one's pack
        // is still being assembled. Its old ticket must remain revoked even
        // after a subsequent request re-enables the same settings.
        coordinator
            .lock()
            .unwrap()
            .configure_runtime_policy(CassPrefetchPolicy::default());
        coordinator
            .lock()
            .unwrap()
            .configure_runtime_policy(enabled);
        let prediction = plan_and_observe_cass_prefetch(
            &coordinator,
            &shutdown,
            TEST_AGENT_ID,
            PREFETCH_WORKSPACE,
            "late request",
            Some(7),
            ticket,
        );
        assert!(prediction.candidates.is_empty());
        assert_eq!(prediction.degraded, None);
        let guard = coordinator.lock().unwrap();
        assert!(
            guard
                .history_for(&AgentScope::new(TEST_AGENT_ID), PREFETCH_WORKSPACE)
                .is_none()
        );
        assert!(guard.metrics_for(PREFETCH_WORKSPACE).is_none());
    }

    #[test]
    fn cass_prefetch_invalid_workspace_config_disables_optional_work() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);
        prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7));
        let workspace = tempfile::tempdir().expect("workspace");
        std::fs::create_dir(workspace.path().join(".ee")).expect("config directory");
        std::fs::write(
            workspace.path().join(".ee/config.toml"),
            "[swarm.adaptive]\nenabled = true\nsimilarity_threshold = 2.0\n",
        )
        .expect("invalid config fixture");
        let metrics_before = prefetch_metrics(&coordinator);
        let ticket = configure_workspace_cass_prefetch(&coordinator, workspace.path());
        assert!(ticket.is_none());
        let prediction = plan_and_observe_cass_prefetch(
            &coordinator,
            &shutdown,
            TEST_AGENT_ID,
            PREFETCH_WORKSPACE,
            "release",
            Some(7),
            ticket,
        );
        assert_eq!(prediction.degraded, None);
        assert!(prediction.candidates.is_empty());
        assert_eq!(prefetch_history_len(&coordinator, TEST_AGENT_ID), 0);
        assert_eq!(prefetch_metrics(&coordinator), metrics_before);
    }

    #[test]
    fn cass_prefetch_skips_run_without_index_generation_bd_16pwc_4() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        // An L2 cache hit can land with no SLO actuals. Admitting it against a
        // fabricated generation would let the history outlive a reindex.
        let degraded = prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", None);

        assert_eq!(degraded, None);
        assert_eq!(
            prefetch_history_len(&coordinator, TEST_AGENT_ID),
            0,
            "a run with no observed index generation must not record history"
        );
    }

    #[test]
    fn cass_prefetch_skips_while_shutting_down_bd_16pwc_4() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(true);

        let degraded = prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7));

        assert_eq!(degraded, None);
        assert_eq!(
            prefetch_history_len(&coordinator, TEST_AGENT_ID),
            0,
            "speculative work must not start once the shutdown latch is set"
        );
    }

    #[test]
    fn cass_prefetch_first_call_reports_history_too_short_bd_16pwc_4() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        let degraded = prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7));

        // Nothing to predict from yet, but the request is now on record.
        assert_eq!(degraded, None);
        let metrics = prefetch_metrics(&coordinator);
        assert_eq!(metrics.history_too_short, 1);
        assert_eq!(metrics.candidates_emitted, 0);
        assert_eq!(
            prefetch_history_len(&coordinator, TEST_AGENT_ID),
            1,
            "the first call must still record its observation for the next call"
        );
    }

    #[test]
    fn cass_prefetch_emits_candidates_once_history_has_signal_bd_16pwc_4() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        // Call 1 records "deploy"; call 2 records "release". The predictor
        // skips the most-recent topic, so only call 3 can emit a candidate.
        assert_eq!(
            prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7)),
            None
        );
        assert_eq!(
            prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "release", Some(7)),
            None
        );
        assert_eq!(
            prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "rollback", Some(7)),
            None
        );

        let metrics = prefetch_metrics(&coordinator);
        assert!(
            metrics.candidates_emitted > 0,
            "a history with a non-most-recent topic must yield at least one candidate, got {metrics:?}"
        );
        assert_eq!(metrics.stale_generation_drop, 0);
        assert_eq!(metrics.stale_corpus_revision_drop, 0);
    }

    #[test]
    fn cass_prefetch_caps_candidates_at_configured_top_k_bd_16pwc_4() {
        let shutdown = AtomicBool::new(false);
        // Schedule runs before observe, and the predictor skips the newest
        // topic. The fourth call is the first one that can see two eligible
        // topics, which is what makes a top_k of 1 observable.
        let topics = [
            "alpha deploy",
            "beta release",
            "gamma rollback",
            "delta recover",
        ];

        let run = |top_k: Option<u64>| {
            let coordinator = prefetch_coordinator();
            let ticket = refresh_cass_prefetch_policy(&coordinator, || {
                CassPrefetchPolicy::from_config(&crate::config::SwarmAdaptiveConfig {
                    enabled: Some(true),
                    prefetch_top_k: top_k,
                    similarity_threshold: Some(0.0),
                    ..Default::default()
                })
            });
            let mut last = crate::core::cass_prefetch::GatedPrediction::default();
            for topic in topics {
                last = plan_and_observe_cass_prefetch(
                    &coordinator,
                    &shutdown,
                    TEST_AGENT_ID,
                    PREFETCH_WORKSPACE,
                    topic,
                    Some(7),
                    ticket,
                );
            }
            (
                last.candidates.len(),
                prefetch_metrics(&coordinator).candidates_emitted,
            )
        };

        let (uncapped_len, uncapped_emitted) = run(None);
        let (capped_len, capped_emitted) = run(Some(1));
        assert_eq!(
            (uncapped_len, uncapped_emitted),
            (2, 3),
            "default top_k must emit the one eligible topic on call 3 and both topics behind the newest one on call 4"
        );
        assert_eq!(
            (capped_len, capped_emitted),
            (1, 2),
            "prefetch_top_k of 1 must reach schedule: call 3 still emits its only topic, call 4 emits one"
        );
    }

    #[test]
    fn cass_prefetch_drops_history_after_index_regeneration_bd_16pwc_4() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7));
        prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "release", Some(7));

        // A reindex bumps the generation; the accumulated trail was measured
        // against the previous index and must be refused rather than warmed.
        let degraded = prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "rollback", Some(8));

        assert_eq!(
            degraded,
            Some(crate::core::cass_prefetch::CASS_PREFETCH_STALE_GENERATION_CODE),
            "a generation bump must surface the stale-generation code on the envelope"
        );
        assert_eq!(prefetch_metrics(&coordinator).stale_generation_drop, 1);
    }

    #[test]
    fn cass_prefetch_isolates_histories_per_agent_bd_16pwc_4() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        // Two agents in the SAME workspace must not read each other's trail.
        prefetch_call(&coordinator, &shutdown, "agent-alpha", "deploy", Some(7));
        prefetch_call(&coordinator, &shutdown, "agent-alpha", "release", Some(7));
        prefetch_call(&coordinator, &shutdown, "agent-beta", "unrelated", Some(7));

        assert_eq!(
            prefetch_history_len(&coordinator, "agent-alpha"),
            2,
            "alpha's two calls belong to alpha's bucket"
        );
        assert_eq!(
            prefetch_history_len(&coordinator, "agent-beta"),
            1,
            "beta must not inherit alpha's trail"
        );

        let guard = coordinator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let beta = guard
            .history_for(&AgentScope::new("agent-beta"), PREFETCH_WORKSPACE)
            .expect("beta recorded one observation");
        assert!(
            beta.iter()
                .all(|observation| observation.topic_id != "deploy"
                    && observation.topic_id != "release"),
            "alpha's topics must never appear in beta's history"
        );
    }

    #[test]
    fn cass_prefetch_never_alters_the_rendered_pack_bd_16pwc_4() {
        // The coordinator is handed no response value at all, so a prefetch
        // outcome cannot reach pack content by construction. This pins that
        // property against a future refactor that tries to thread the response
        // through for "richer" candidates.
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        for topic in ["deploy", "release", "rollback"] {
            prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, topic, Some(7));
        }

        let metrics = prefetch_metrics(&coordinator);
        assert_eq!(
            metrics.hits + metrics.misses,
            0,
            "scheduling alone must not record warm-fetch hits or misses; credit \
             requires a STAGED batch, which only the speculative worker creates \
             (bd-16pwc.7), and no batch was staged here"
        );
    }

    /// bd-16pwc.7: credit is awarded by the PRODUCTION request path, not only
    /// by the coordinator API that its own unit tests drive directly.
    ///
    /// The unit tests in `core::cass_prefetch` prove the bookkeeping against a
    /// hand-driven coordinator. This one proves the WIRING: that
    /// `plan_and_observe_cass_prefetch` -- the function the daemon context
    /// handler actually calls -- settles a staged batch and moves `hits`.
    /// Before this leg existed, `record_warm_fetch` had no production caller at
    /// all, so these counters could not move no matter what traffic arrived.
    ///
    /// This covers the credit site on the request path. The end-to-end proof,
    /// a real `ee.daemon.context` pack that stays byte-identical to the cold
    /// path while the next call records the hit, is
    /// `context_dispatch_prefetch_hit_matches_the_cold_pack_bd_16pwc_4`.
    #[test]
    fn cass_prefetch_awards_a_hit_through_the_request_path_bd_16pwc_7() {
        let coordinator = prefetch_coordinator();
        let shutdown = AtomicBool::new(false);

        // Two real requests, so the history exists and the key is realistic.
        prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7));
        prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "release", Some(7));

        // Stand in for the speculative worker completing a batch. This is the
        // ONE step the request path does not perform itself: CassPrefetchWorker
        // calls exactly this after `warm_prefetch_lexical` returns, with the
        // elapsed time it measured. Same generation pair and corpus revision
        // the request path derives, or the batch would expire instead of
        // matching.
        assert_eq!(
            coordinator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_warm_batch(
                    AgentScope::new(TEST_AGENT_ID),
                    PREFETCH_WORKSPACE.to_owned(),
                    vec![crate::core::cass_prefetch::TopicId::new("deploy")],
                    PrefetchGeneration::new(0, 7),
                    crate::core::index::expected_index_corpus_revision(),
                    Duration::from_millis(1),
                ),
            None,
            "a within-budget batch stages without a degraded code"
        );
        assert_eq!(
            prefetch_metrics(&coordinator).hits,
            0,
            "staging alone must award nothing; a hit is a claim about a LATER request"
        );

        // A third REAL request for the warmed topic, through the production
        // path, is what awards the hit.
        prefetch_call(&coordinator, &shutdown, TEST_AGENT_ID, "deploy", Some(7));

        let metrics = prefetch_metrics(&coordinator);
        assert_eq!(
            metrics.hits, 1,
            "the request path must award exactly one hit for a warmed topic: {metrics:?}"
        );
        assert_eq!(
            metrics.misses, 0,
            "a coherent batch whose topic was requested records no miss: {metrics:?}"
        );
    }

    #[test]
    fn daemon_response_cap_rejects_undeliverable_candidate() {
        let response = DaemonResponse::ok(
            "req-cap-001",
            TEST_AGENT_ID,
            Some(TEST_WORKSPACE_ID.to_owned()),
            serde_json::json!({"payload": "too large for a one-byte cap"}),
        );

        assert!(!daemon_response_fits(&response, 1));
        assert!(daemon_response_fits(&response, usize::MAX));
    }

    fn permanent_reranker_advisory_report() -> SearchReport {
        SearchReport {
            index_freshness: None,
            status: crate::core::search::SearchStatus::NoResults,
            embed_backend: crate::models::EmbedBackend::HashFallback,
            query: "release".to_owned(),
            requested_limit: 10,
            results: Vec::new(),
            elapsed_ms: 1.0,
            errors: Vec::new(),
            degraded: vec![crate::core::search::SearchDegradation {
                code: "rerank_model_unavailable".to_owned(),
                severity: "warning".to_owned(),
                message: crate::core::search::RERANK_MODEL_UNAVAILABLE_ADVISORY.to_owned(),
                repair: None,
            }],
            runtime_profile: crate::core::profile::RuntimeProfileReport::for_profile(
                crate::core::profile::OperatingProfile::Workstation,
                "daemon_advisory_delivery_test",
            ),
            rerank_configured_mode: crate::config::SearchRerankMode::Auto,
            rerank_configured_top_k: 50,
            rerank_runtime_available: false,
            relevance_floor_applied: Some(0.0),
            candidates_below_floor: 0,
            query_assist: None,
            source_mode_requested: SearchSourceMode::Hybrid,
            source_mode_applied: SearchSourceMode::Hybrid,
            source_mode_fallback: false,
            strict_source_mode: false,
            memory_scope: MemoryScope::Swarm,
            strict_scope: false,
            scope_stats: crate::models::MemoryScopeStats::new(MemoryScope::Swarm, false, None, 0),
        }
    }

    fn stale_index_advisory_report(db_generation: u64, index_generation: u64) -> SearchReport {
        let mut report = permanent_reranker_advisory_report();
        report.index_freshness = Some(crate::core::search::SearchIndexFreshness {
            stale: true,
            db_generation: Some(db_generation),
            index_generation: Some(index_generation),
            generation_gap: Some(db_generation.saturating_sub(index_generation)),
            large_gap: db_generation.saturating_sub(index_generation)
                > crate::core::search::SEARCH_INDEX_LARGE_GAP_THRESHOLD,
        });
        report.degraded = vec![
            crate::core::search::SearchDegradation {
                code: "search_index_stale".to_owned(),
                severity: "medium".to_owned(),
                message: format!(
                    "Search index is stale. Database generation is {db_generation}; index generation is {index_generation}."
                ),
                repair: Some("ee index rebuild --workspace .".to_owned()),
            },
            crate::core::search::SearchDegradation {
                code: "search_index_large_gap".to_owned(),
                severity: "medium".to_owned(),
                message: format!(
                    "Search index generation gap is {}; automatic read repair was skipped.",
                    db_generation.saturating_sub(index_generation)
                ),
                repair: Some("ee index rebuild --workspace .".to_owned()),
            },
        ];
        report
    }

    fn advisory_delivery_candidate(
        report: &SearchReport,
        policy: &DaemonDispatchPolicy,
        workspace_id: &str,
    ) -> (DaemonResponse, serde_json::Value) {
        let mut pending =
            PendingSearchAdvisoryDelivery::new(policy.search_advisory_session(), workspace_id);
        let result = {
            let mut session = policy
                .search_advisory_session()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            serde_json::to_value(DaemonSearchResult::from_report_for_delivery(
                report,
                false,
                workspace_id,
                &mut session,
                pending.reservation_mut(),
                DaemonSearchTiming::from_trace(
                    Duration::from_millis(1),
                    &SearchPerformanceTrace::default(),
                ),
                None,
            ))
            .expect("encode method result")
        };
        let response = DaemonResponse::ok(
            "req-advisory-delivery",
            TEST_AGENT_ID,
            Some(workspace_id.to_owned()),
            result.clone(),
        );
        (pending.finish(response, true), result)
    }

    fn context_advisory_delivery_candidate(
        report: &SearchReport,
        policy: &DaemonDispatchPolicy,
        workspace_id: &str,
    ) -> (DaemonResponse, serde_json::Value) {
        let mut pending =
            PendingSearchAdvisoryDelivery::new(policy.search_advisory_session(), workspace_id);
        let mut result = serde_json::json!({
            "schema": crate::models::RESPONSE_SCHEMA_V2,
            "success": true,
            "data": {"command": "pack", "degraded": []},
            "degraded": [],
        });
        {
            let mut session = policy
                .search_advisory_session()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            attach_context_search_advisories_for_delivery(
                &mut result,
                report,
                &mut session,
                workspace_id,
                pending.reservation_mut(),
            );
        }
        let response = DaemonResponse::ok(
            "req-context-advisory-delivery",
            TEST_AGENT_ID,
            Some(workspace_id.to_owned()),
            result.clone(),
        );
        (pending.finish(response, true), result)
    }

    fn cached_context_advisory_delivery_candidate(
        snapshot: &ContextSearchAdvisorySnapshot,
        policy: &DaemonDispatchPolicy,
        workspace_id: &str,
    ) -> (DaemonResponse, serde_json::Value) {
        let mut pending =
            PendingSearchAdvisoryDelivery::new(policy.search_advisory_session(), workspace_id);
        let mut result = serde_json::json!({
            "schema": crate::models::RESPONSE_SCHEMA_V2,
            "success": true,
            "data": {"command": "pack", "degraded": []},
            "degraded": [],
        });
        {
            let mut session = policy
                .search_advisory_session()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            attach_daemon_context_search_advisories_for_delivery(
                &mut result,
                None,
                snapshot,
                &mut session,
                workspace_id,
                pending.reservation_mut(),
            );
        }
        let response = DaemonResponse::ok(
            "req-cached-context-advisory-delivery",
            TEST_AGENT_ID,
            Some(workspace_id.to_owned()),
            result.clone(),
        );
        (pending.finish(response, true), result)
    }

    #[test]
    fn successful_socket_delivery_consumes_permanent_advisory() {
        let report = permanent_reranker_advisory_report();
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let (mut delivered_response, delivered_result) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert_eq!(
            delivered_result
                .pointer("/response/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
        let (mut server_side, mut client_side) = UnixStream::pair().expect("socketpair");
        let reader = thread::spawn(move || read_framed_daemon_response(&mut client_side));
        assert!(write_and_settle_daemon_response(
            &mut server_side,
            &policy,
            &mut delivered_response,
        ));
        assert!(delivered_response.delivery.is_none());
        let wire_response = reader.join().expect("socket reader must not panic");
        assert_eq!(wire_response.result, Some(delivered_result));

        let (mut repeated_response, repeated_result) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(repeated_response.delivery.is_some());
        assert!(
            repeated_result
                .pointer("/response/data/rerank/advisory")
                .is_some_and(serde_json::Value::is_null)
        );
        assert_eq!(
            repeated_result
                .pointer("/response/data/rerank/advisorySummary/sessionSuppressedCount")
                .and_then(serde_json::Value::as_u64),
            Some(1)
        );
        settle_daemon_response_delivery(&policy, &mut repeated_response, true);
    }

    #[test]
    fn disconnected_socket_does_not_consume_permanent_advisory() {
        let report = permanent_reranker_advisory_report();
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let (mut failed_response, failed_result) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(failed_response.error.is_none());
        assert_eq!(
            failed_result
                .pointer("/response/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
        let (mut server_side, client_side) = UnixStream::pair().expect("socketpair");
        drop(client_side);
        assert!(!write_and_settle_daemon_response(
            &mut server_side,
            &policy,
            &mut failed_response,
        ));
        assert!(failed_response.delivery.is_none());

        let (retry_response, retry_result) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(retry_response.delivery.is_some());
        assert_eq!(
            retry_result
                .pointer("/response/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
    }

    #[test]
    fn disconnected_context_socket_does_not_consume_permanent_advisory() {
        let report = permanent_reranker_advisory_report();
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let (mut failed_response, failed_result) =
            context_advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert_eq!(
            failed_result
                .pointer("/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
        let (mut server_side, client_side) = UnixStream::pair().expect("socketpair");
        drop(client_side);
        assert!(!write_and_settle_daemon_response(
            &mut server_side,
            &policy,
            &mut failed_response,
        ));

        let (retry_response, retry_result) =
            context_advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(retry_response.delivery.is_some());
        assert_eq!(
            retry_result
                .pointer("/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
    }

    #[test]
    fn cached_context_snapshot_uses_socket_settlement_and_shared_once_ledger() {
        let report = permanent_reranker_advisory_report();
        let snapshot = ContextSearchAdvisorySnapshot::from_search_report(&report);
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let (mut failed_response, failed_result) =
            cached_context_advisory_delivery_candidate(&snapshot, &policy, TEST_WORKSPACE_ID);
        assert_eq!(
            failed_result
                .pointer("/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
        let (mut failed_server, failed_client) = UnixStream::pair().expect("socketpair");
        drop(failed_client);
        assert!(!write_and_settle_daemon_response(
            &mut failed_server,
            &policy,
            &mut failed_response,
        ));

        let (mut retry_response, retry_result) =
            cached_context_advisory_delivery_candidate(&snapshot, &policy, TEST_WORKSPACE_ID);
        assert_eq!(
            retry_result
                .pointer("/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable"),
            "failed cached delivery must preserve the permanent advisory"
        );
        let (mut retry_server, mut retry_client) = UnixStream::pair().expect("socketpair");
        let retry_reader = thread::spawn(move || read_framed_daemon_response(&mut retry_client));
        assert!(write_and_settle_daemon_response(
            &mut retry_server,
            &policy,
            &mut retry_response,
        ));
        assert_eq!(
            retry_reader.join().expect("cached retry reader").result,
            Some(retry_result)
        );

        let (mut fresh_response, fresh_result) =
            context_advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(
            fresh_result
                .pointer("/data/rerank/advisory")
                .is_some_and(serde_json::Value::is_null),
            "fresh and cached context paths must share one process ledger"
        );
        settle_daemon_response_delivery(&policy, &mut fresh_response, true);
    }

    #[test]
    fn partial_socket_delivery_does_not_consume_permanent_advisory() {
        use std::io::Read;
        use std::net::Shutdown;

        let report = permanent_reranker_advisory_report();
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let (mut partial_response, _) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(partial_response.error.is_none());
        partial_response.result = Some(serde_json::json!({
            "payload": "x".repeat(3 * 1024 * 1024),
        }));
        let (mut server_side, mut client_side) = UnixStream::pair().expect("socketpair");
        server_side
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("server write timeout");
        let reader = thread::spawn(move || {
            let mut prefix = [0_u8; 4];
            client_side
                .read_exact(&mut prefix)
                .expect("length prefix must arrive");
            let announced = u32::from_be_bytes(prefix) as usize;
            let mut partial = [0_u8; 16 * 1024];
            client_side
                .read_exact(&mut partial)
                .expect("partial body must arrive");
            client_side
                .shutdown(Shutdown::Both)
                .expect("disconnect partial reader");
            (announced, partial.len())
        });

        assert!(!write_and_settle_daemon_response(
            &mut server_side,
            &policy,
            &mut partial_response,
        ));
        let (announced, observed) = reader.join().expect("partial reader must not panic");
        assert!(announced > observed, "fixture must disconnect mid-frame");
        assert!(partial_response.delivery.is_none());

        let (retry_response, retry_result) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert!(retry_response.delivery.is_some());
        assert_eq!(
            retry_result
                .pointer("/response/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable")
        );
    }

    #[test]
    fn concurrent_socket_capacity_fail_open_settles_all_first_advisories() {
        const WORKSPACES: usize = 65;

        let report = stale_index_advisory_report(200, 1);
        let policy = DaemonDispatchPolicy::default();
        let barrier = Arc::new(std::sync::Barrier::new(WORKSPACES + 1));
        let workers = (0..WORKSPACES)
            .map(|index| {
                let report = report.clone();
                let policy = policy.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    let workspace_id = format!("capacity-workspace-{index:03}");
                    let (response, result) =
                        advisory_delivery_candidate(&report, &policy, &workspace_id);
                    (workspace_id, response, result)
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let mut outcomes = workers
            .into_iter()
            .map(|worker| worker.join().expect("capacity reservation worker"))
            .collect::<Vec<_>>();

        for (_, response, result) in &outcomes {
            assert!(response.delivery.is_some());
            let codes = result["response"]["data"]["degraded"]
                .as_array()
                .expect("first response degraded array")
                .iter()
                .filter_map(|entry| entry["code"].as_str())
                .collect::<std::collections::BTreeSet<_>>();
            assert!(codes.contains("search_index_stale"));
            assert!(codes.contains("search_index_large_gap"));
            assert_eq!(
                result["response"]["data"]["indexFreshness"]["largeGap"],
                true
            );
        }

        let capacity_busy_indices = outcomes
            .iter()
            .enumerate()
            .filter_map(|(index, (_, response, _))| {
                response
                    .delivery
                    .as_ref()
                    .is_some_and(DaemonResponseDelivery::search_large_gap_capacity_busy)
                    .then_some(index)
            })
            .collect::<Vec<_>>();
        assert_eq!(capacity_busy_indices.len(), 1);
        let capacity_busy_index = capacity_busy_indices[0];
        let capacity_busy_workspace = outcomes[capacity_busy_index].0.clone();

        let release_index = outcomes
            .iter()
            .enumerate()
            .find(|(index, _)| *index != capacity_busy_index)
            .map(|(index, _)| index)
            .expect("one ordinary reservation to settle first");
        let (_, mut release_response, release_result) = outcomes.swap_remove(release_index);
        let (mut release_server, mut release_client) = UnixStream::pair().expect("socketpair");
        let release_reader =
            thread::spawn(move || read_framed_daemon_response(&mut release_client));
        assert!(write_and_settle_daemon_response(
            &mut release_server,
            &policy,
            &mut release_response,
        ));
        assert_eq!(
            release_reader.join().expect("release socket reader").result,
            Some(release_result)
        );

        let failed_workspace = outcomes
            .iter()
            .find(|(workspace_id, response, _)| {
                workspace_id != &capacity_busy_workspace
                    && response
                        .delivery
                        .as_ref()
                        .is_some_and(|delivery| !delivery.search_large_gap_capacity_busy())
            })
            .map(|(workspace_id, _, _)| workspace_id.clone())
            .expect("one ordinary reservation must exercise failed delivery");
        let delivery_workers = outcomes
            .into_iter()
            .map(|(workspace_id, mut response, expected_result)| {
                let policy = policy.clone();
                let failed_workspace = failed_workspace.clone();
                thread::spawn(move || {
                    let (mut server_side, mut client_side) =
                        UnixStream::pair().expect("socketpair");
                    if workspace_id == failed_workspace {
                        drop(client_side);
                        let delivered = write_and_settle_daemon_response(
                            &mut server_side,
                            &policy,
                            &mut response,
                        );
                        return (workspace_id, delivered);
                    }
                    let reader =
                        thread::spawn(move || read_framed_daemon_response(&mut client_side));
                    let delivered =
                        write_and_settle_daemon_response(&mut server_side, &policy, &mut response);
                    let wire = reader.join().expect("capacity socket reader");
                    assert_eq!(wire.result, Some(expected_result));
                    (workspace_id, delivered)
                })
            })
            .collect::<Vec<_>>();
        let deliveries = delivery_workers
            .into_iter()
            .map(|worker| worker.join().expect("capacity delivery worker"))
            .collect::<Vec<_>>();
        assert!(deliveries.iter().all(|(workspace_id, delivered)| {
            *delivered == (workspace_id != &failed_workspace)
        }));

        let (mut retry_response, retry_result) =
            advisory_delivery_candidate(&report, &policy, &failed_workspace);
        assert!(retry_response.delivery.is_some());
        assert!(
            retry_result["response"]["data"]["degraded"]
                .as_array()
                .expect("failed-delivery retry degraded array")
                .iter()
                .any(|entry| entry["code"] == "search_index_large_gap")
        );
        let (mut retry_server, mut retry_client) = UnixStream::pair().expect("socketpair");
        let retry_reader = thread::spawn(move || read_framed_daemon_response(&mut retry_client));
        assert!(write_and_settle_daemon_response(
            &mut retry_server,
            &policy,
            &mut retry_response,
        ));
        assert_eq!(
            retry_reader.join().expect("retry socket reader").result,
            Some(retry_result)
        );

        for workspace_id in [&capacity_busy_workspace, &failed_workspace] {
            let (mut repeated_response, repeated_result) =
                advisory_delivery_candidate(&report, &policy, workspace_id);
            assert!(repeated_response.delivery.is_some());
            assert!(
                repeated_result["response"]["data"]["degraded"]
                    .as_array()
                    .expect("settled workspace repeat degraded array")
                    .iter()
                    .all(|entry| {
                        !matches!(
                            entry["code"].as_str(),
                            Some("search_index_stale" | "search_index_large_gap")
                        )
                    })
            );
            settle_daemon_response_delivery(&policy, &mut repeated_response, true);
        }
        assert_eq!(
            policy
                .search_advisory_session()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .tracked_workspace_count(),
            MAX_SEARCH_ADVISORY_WORKSPACES
        );
    }

    #[test]
    fn unbound_daemon_concurrent_workspace_reservations_share_one_process_winner() {
        const THREADS_PER_WORKSPACE: usize = 8;

        let report = permanent_reranker_advisory_report();
        let policy = DaemonDispatchPolicy::default();
        assert!(policy.bound_workspace_id().is_none());
        let barrier = Arc::new(std::sync::Barrier::new(THREADS_PER_WORKSPACE * 2 + 1));
        let progress_gate = Arc::new(std::sync::Barrier::new(3));
        let (progress_tx, progress_rx) = std::sync::mpsc::channel();
        let mut workers = Vec::new();
        for workspace_id in ["workspace-a", "workspace-b"] {
            for worker_index in 0..THREADS_PER_WORKSPACE {
                let report = report.clone();
                let policy = policy.clone();
                let barrier = Arc::clone(&barrier);
                let progress_gate = Arc::clone(&progress_gate);
                let progress_tx = progress_tx.clone();
                workers.push(thread::spawn(move || {
                    barrier.wait();
                    let (response, result) =
                        advisory_delivery_candidate(&report, &policy, workspace_id);
                    if worker_index == 0 {
                        progress_tx
                            .send(workspace_id)
                            .expect("cross-workspace progress receiver must remain live");
                        progress_gate.wait();
                    }
                    (workspace_id, response, result)
                }));
            }
        }
        drop(progress_tx);
        barrier.wait();
        let progressed_workspaces = [
            progress_rx
                .recv()
                .expect("workspace-a or workspace-b must make reservation progress"),
            progress_rx
                .recv()
                .expect("both workspaces must make reservation progress"),
        ]
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>();
        progress_gate.wait();
        assert_eq!(
            progressed_workspaces,
            ["workspace-a", "workspace-b"].into_iter().collect(),
            "both workspaces must complete a reservation while the concurrent wave is still in flight"
        );
        let mut outcomes = workers
            .into_iter()
            .map(|worker| worker.join().expect("reservation worker must not panic"))
            .collect::<Vec<_>>();

        for workspace_id in ["workspace-a", "workspace-b"] {
            let workspace_outcomes = outcomes
                .iter()
                .filter(|(actual, _, _)| *actual == workspace_id)
                .collect::<Vec<_>>();
            assert_eq!(workspace_outcomes.len(), THREADS_PER_WORKSPACE);
            assert!(
                workspace_outcomes
                    .iter()
                    .all(|(_, response, _)| response.error.is_none())
            );
        }
        assert_eq!(
            outcomes
                .iter()
                .filter(|(_, _, result)| {
                    result
                        .pointer("/response/data/rerank/advisory/code")
                        .and_then(serde_json::Value::as_str)
                        == Some("rerank_model_unavailable")
                })
                .count(),
            1,
            "one process-wide permanent advisory identity must have one winner across all workspaces"
        );
        for (_, response, result) in &outcomes {
            assert!(
                response.delivery.is_some(),
                "every provisional occurrence must carry socket settlement"
            );
            let advisory = result
                .pointer("/response/data/rerank/advisory")
                .expect("rerank advisory field must remain present");
            if advisory.is_object() {
                assert_eq!(
                    advisory.get("code").and_then(serde_json::Value::as_str),
                    Some("rerank_model_unavailable"),
                    "the process-wide winner must own the permanent advisory"
                );
            } else {
                assert!(
                    advisory.is_null(),
                    "every competing process-wide nonwinner must carry rerank.advisory=null"
                );
            }
        }
        for (_, response, _) in &mut outcomes {
            settle_daemon_response_delivery(&policy, response, true);
        }

        let (mut repeated_response_a, repeated_a) =
            advisory_delivery_candidate(&report, &policy, "workspace-a");
        let (mut repeated_response_b, repeated_b) =
            advisory_delivery_candidate(&report, &policy, "workspace-b");
        for repeated in [&repeated_a, &repeated_b] {
            assert!(
                repeated
                    .pointer("/response/data/rerank/advisory")
                    .is_some_and(serde_json::Value::is_null)
            );
        }
        settle_daemon_response_delivery(&policy, &mut repeated_response_a, true);
        settle_daemon_response_delivery(&policy, &mut repeated_response_b, true);
    }

    #[test]
    fn same_workspace_concurrent_reservations_suppress_duplicates_without_errors() {
        const THREADS: usize = 16;

        let report = permanent_reranker_advisory_report();
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let barrier = Arc::new(std::sync::Barrier::new(THREADS + 1));
        let workers = (0..THREADS)
            .map(|_| {
                let report = report.clone();
                let policy = policy.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID)
                })
            })
            .collect::<Vec<_>>();
        barrier.wait();
        let mut outcomes = workers
            .into_iter()
            .map(|worker| worker.join().expect("reservation worker must not panic"))
            .collect::<Vec<_>>();
        assert!(
            outcomes
                .iter()
                .all(|(response, _)| response.error.is_none())
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|(_, result)| {
                    result
                        .pointer("/response/data/rerank/advisory/code")
                        .and_then(serde_json::Value::as_str)
                        == Some("rerank_model_unavailable")
                })
                .count(),
            1,
            "only one thread may own the same-workspace delivery reservation"
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|(response, _)| response.delivery.is_some())
                .count(),
            THREADS,
            "suppressed occurrences also require delivery settlement"
        );
        for (response, result) in &outcomes {
            assert!(response.delivery.is_some());
            let advisory = result
                .pointer("/response/data/rerank/advisory")
                .expect("rerank advisory field must remain present");
            if advisory.is_object() {
                assert_eq!(
                    advisory.get("code").and_then(serde_json::Value::as_str),
                    Some("rerank_model_unavailable"),
                    "the reservation winner must own the advisory"
                );
            } else {
                assert!(
                    advisory.is_null(),
                    "every competing same-workspace nonwinner must carry rerank.advisory=null"
                );
            }
        }
        let winner_index = outcomes
            .iter()
            .position(|(_, result)| {
                result
                    .pointer("/response/data/rerank/advisory/code")
                    .and_then(serde_json::Value::as_str)
                    == Some("rerank_model_unavailable")
            })
            .expect("one response must own the advisory reservation");
        for (index, (response, _)) in outcomes.iter_mut().enumerate() {
            settle_daemon_response_delivery(&policy, response, index != winner_index);
        }
        let (mut retry_response, retry_result) =
            advisory_delivery_candidate(&report, &policy, TEST_WORKSPACE_ID);
        assert_eq!(
            retry_result
                .pointer("/response/data/rerank/advisory/code")
                .and_then(serde_json::Value::as_str),
            Some("rerank_model_unavailable"),
            "a failed delivery must release the advisory for the next response"
        );
        settle_daemon_response_delivery(&policy, &mut retry_response, true);
    }

    #[test]
    fn large_gap_warning_is_once_but_daemon_structured_freshness_remains() {
        let first_report = stale_index_advisory_report(108, 1);
        let changed_generation_report = stale_index_advisory_report(112, 2);
        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);

        let (mut failed_response, failed_result) =
            advisory_delivery_candidate(&first_report, &policy, TEST_WORKSPACE_ID);
        assert!(
            failed_result
                .pointer("/response/data/degraded")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|entries| entries.iter().any(|entry| {
                    entry.get("code").and_then(serde_json::Value::as_str)
                        == Some("search_index_large_gap")
                }))
        );
        settle_daemon_response_delivery(&policy, &mut failed_response, false);

        let (mut delivered_response, delivered_result) =
            advisory_delivery_candidate(&first_report, &policy, TEST_WORKSPACE_ID);
        assert!(daemon_response_fits(&delivered_response, usize::MAX));
        assert!(
            delivered_result
                .get("human")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|human| {
                    human.contains("search_index_stale") && human.contains("search_index_large_gap")
                })
        );
        assert!(
            delivered_result
                .pointer("/response/degraded")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|entries| entries.iter().any(|entry| {
                    entry.get("code").and_then(serde_json::Value::as_str)
                        == Some("search_index_large_gap")
                }))
        );
        settle_daemon_response_delivery(&policy, &mut delivered_response, true);

        let (_, repeated_value) =
            advisory_delivery_candidate(&changed_generation_report, &policy, TEST_WORKSPACE_ID);
        let repeated_result = DaemonSearchResult::from_value(repeated_value)
            .expect("repeated result must remain a valid success response");
        assert!(daemon_search_degraded_codes(&repeated_result).is_empty());
        assert!(repeated_result.human.contains("No results for \"release\""));
        assert!(!repeated_result.human.contains("search_index_stale"));
        assert!(!repeated_result.human.contains("search_index_large_gap"));
        assert_eq!(repeated_result.response["degraded"], serde_json::json!([]));
        assert_eq!(
            repeated_result.response["data"]["indexFreshness"],
            serde_json::json!({
                "stale": true,
                "dbGeneration": 112,
                "indexGeneration": 2,
                "generationGap": 110,
                "largeGap": true,
            })
        );
    }

    #[test]
    fn daemon_human_renderer_keeps_small_gap_stale_warning() {
        let mut report = stale_index_advisory_report(2, 1);
        report
            .degraded
            .retain(|entry| entry.code != "search_index_large_gap");
        let response_data = report.data_json();

        assert_eq!(response_data["indexFreshness"]["largeGap"], false);
        let human = daemon_search_human_summary(&report, &response_data);
        assert!(human.contains("search_index_stale"));
        assert!(!human.contains("search_index_large_gap"));
    }

    #[test]
    fn context_large_gap_advisory_is_consumed_only_after_successful_delivery() {
        fn context_response() -> serde_json::Value {
            let degraded = serde_json::json!([
                {"code": "search_index_stale", "severity": "medium", "message": "stale"},
                {"code": "search_index_large_gap", "severity": "medium", "message": "large"}
            ]);
            serde_json::json!({
                "schema": crate::models::RESPONSE_SCHEMA_V2,
                "success": true,
                "data": {"degraded": degraded.clone()},
                "degraded": degraded,
            })
        }

        fn context_delivery_candidate(
            policy: &DaemonDispatchPolicy,
        ) -> (DaemonResponse, serde_json::Value) {
            let mut pending = PendingSearchAdvisoryDelivery::new(
                policy.search_advisory_session(),
                TEST_WORKSPACE_ID,
            );
            let mut result = context_response();
            {
                let mut session = policy
                    .search_advisory_session()
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                filter_context_large_gap_advisory_for_delivery(
                    &mut result,
                    &mut session,
                    TEST_WORKSPACE_ID,
                    pending.reservation_mut(),
                );
            }
            let response = DaemonResponse::ok(
                "req-context-advisory-delivery",
                TEST_AGENT_ID,
                Some(TEST_WORKSPACE_ID.to_owned()),
                result.clone(),
            );
            (pending.finish(response, true), result)
        }

        let policy = DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID);
        let (mut failed_response, failed) = context_delivery_candidate(&policy);
        assert!(failed["degraded"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["code"] == "search_index_large_gap")
        }));
        settle_daemon_response_delivery(&policy, &mut failed_response, false);

        let (mut delivered_response, delivered) = context_delivery_candidate(&policy);
        assert!(delivered["degraded"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["code"] == "search_index_large_gap")
        }));
        settle_daemon_response_delivery(&policy, &mut delivered_response, true);

        let (_, repeated) = context_delivery_candidate(&policy);
        for pointer in ["/degraded", "/data/degraded"] {
            let codes = repeated
                .pointer(pointer)
                .and_then(serde_json::Value::as_array)
                .expect("degraded array")
                .iter()
                .filter_map(|entry| entry["code"].as_str())
                .collect::<Vec<_>>();
            assert_eq!(codes, vec!["search_index_stale"]);
        }
    }

    #[cfg(target_vendor = "apple")]
    #[test]
    fn apple_peer_uid_uses_safe_std_peer_credentials() {
        let (_client, server) = UnixStream::pair().expect("create UnixStream pair");
        assert_eq!(
            peer_uid(&server).expect("read Apple peer credentials"),
            current_euid()
        );
    }

    #[test]
    fn dispatch_search_rejects_method_schema_drift_and_unknown_fields() {
        for params in [
            serde_json::json!({
                "schema": "ee.daemon.search.request.v1",
                "query": "release",
                "workspacePath": "/tmp/ee-daemon-search-contract"
            }),
            serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "release",
                "workspacePath": "/tmp/ee-daemon-search-contract",
                "unknownField": true
            }),
        ] {
            let response = dispatch(&search_request(params));
            assert!(response.result.is_none());
            assert_eq!(
                response.error.as_ref().map(|error| error.code.as_str()),
                Some(DAEMON_SEARCH_PARAMS_INVALID_CODE)
            );
        }
    }

    #[test]
    fn dispatch_search_rejects_agent_scopes_before_acquiring_a_reader() {
        let workspace = tempfile::tempdir().expect("workspace");
        let workspace_path = fs::canonicalize(workspace.path()).expect("canonical workspace");
        let read_pools = DaemonReadPools::default();
        let advisory_session = Mutex::new(SearchAdvisorySession::default());
        for scope in ["self", "team"] {
            for agent in ["caller-one", "caller-two"] {
                let mut request = DaemonRequest::new(
                    "agent-scope",
                    agent,
                    METHOD_SEARCH,
                    serde_json::json!({
                        "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                        "query": "release",
                        "workspacePath": workspace_path,
                        "sourceMode": "lexical_only",
                        "memoryScope": scope,
                    }),
                );
                request.workspace_id = Some(workspace_path.display().to_string());
                let response = dispatch_search(
                    &request,
                    &AtomicBool::new(false),
                    &advisory_session,
                    &read_pools,
                    false,
                );
                assert!(response.result.is_none());
                let error = response.error.expect("agent-specific scope refused");
                assert_eq!(error.code, DAEMON_SEARCH_PARAMS_INVALID_CODE);
                assert!(
                    error
                        .message
                        .contains("agent-specific memory scopes remain local")
                );
                assert_eq!(response.agent_id, agent);
            }
        }
        assert!(read_pools.state.lock().unwrap().stores.is_empty());
        assert_eq!(fs::read_dir(&workspace_path).unwrap().count(), 0);
    }

    #[test]
    fn daemon_search_request_v2_carries_explicit_performance_bit() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let params = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace.path(),
            "explainPerformance": true
        }))
        .expect("request v2 must accept its explicit performance bit");
        let (_, _, _, explain_performance) = params
            .into_search_parts(&workspace.path().display().to_string())
            .expect("valid request v2 must map to canonical search options");
        assert!(
            explain_performance,
            "performance request bit must survive strict wire decoding"
        );
    }

    #[test]
    fn daemon_search_global_exclusion_round_trips_without_changing_default_requests() {
        let workspace = private_tempdir();
        let workspace_path = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace");
        let base = serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace_path,
        });
        let (mut options, _, _, _) = DaemonSearchParams::from_value(&base)
            .expect("legacy-compatible request")
            .into_search_parts(&workspace_path.display().to_string())
            .expect("authorized search options");
        assert!(!options.no_global);
        for no_global in [false, true] {
            options.no_global = no_global;
            let wire = serde_json::to_value(DaemonSearchParams::from_search_options(
                &options,
                None,
                &[],
                false,
            ))
            .expect("search request encoding");
            assert_eq!(
                wire.get("noGlobal").and_then(serde_json::Value::as_bool),
                no_global.then_some(true)
            );
            let (decoded, _, _, _) = DaemonSearchParams::from_value(&wire)
                .expect("strict request decoding")
                .into_search_parts(&workspace_path.display().to_string())
                .expect("authorized request options");
            assert_eq!(decoded.no_global, no_global);
        }
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!(1),
            serde_json::json!("true"),
        ] {
            let mut wire = base.clone();
            wire["noGlobal"] = invalid;
            assert!(DaemonSearchParams::from_value(&wire).is_err());
        }
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_search_pack_and_context_honor_global_store_exclusion() {
        use crate::core::index::{IndexRebuildOptions, IndexRebuildStatus};
        use std::collections::BTreeSet;

        const CHILD_MARKER: &str = "EIDETIC_TEST_DAEMON_GLOBAL_EXCLUSION";
        const LOCAL_MEMORY: &str = "mem_00000000000000000000005931";
        const GLOBAL_MEMORY: &str = "mem_00000000000000000000005932";
        const QUERY: &str = "zephyr routing";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let user_root = private_tempdir();
            let output = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .arg("--exact")
            .arg("daemon::server::tests::daemon_search_pack_and_context_honor_global_store_exclusion")
            .arg("--nocapture")
            .env(CHILD_MARKER, "1")
            .env("XDG_CONFIG_HOME", user_root.path())
            .env("XDG_DATA_HOME", user_root.path())
            .env("LOCALAPPDATA", user_root.path())
            .env_remove(EnvVar::Profile.name())
            .env_remove(EnvVar::MaxTokens.name())
            .output()
            .expect("isolated global-exclusion test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"));
            return;
        }

        let fixture = DaemonRememberReportFixture::new();
        fs::write(
            fixture.workspace_path.join(".ee/config.toml"),
            "[memory]\nparticipate = true\ninclude_global = true\n",
        )
        .expect("enable global participation for the positive control");
        let local = crate::db::DbConnection::open_file(&fixture.database_path)
            .expect("local fixture connection");
        insert_singleflight_memory(
            &local,
            &fixture.workspace_id,
            LOCAL_MEMORY,
            "Zephyr routing deployment verifies detached release signatures before publishing artifacts.",
        );
        local.close().expect("close local fixture writer");
        let paths = crate::core::global_store::default_global_store_paths_from_env()
            .expect("isolated global store paths");
        let (global, global_workspace_id) =
            crate::core::global_store::open_or_create_global_store(&paths)
                .expect("global fixture store");
        insert_singleflight_memory(
            &global,
            &global_workspace_id,
            GLOBAL_MEMORY,
            "Zephyr routing experiments use transaction rollback to recover database contention safely.",
        );
        global.close().expect("close global fixture writer");
        let _global_embedder =
            crate::core::index::install_test_hash_workspace_embedder(&global_workspace_id);
        for options in [
            IndexRebuildOptions {
                workspace_path: fixture.workspace_path.clone(),
                database_path: Some(fixture.database_path.clone()),
                index_dir: None,
                dry_run: false,
            },
            IndexRebuildOptions {
                workspace_path: paths.root.clone(),
                database_path: Some(paths.database_path.clone()),
                index_dir: Some(paths.index_dir.clone()),
                dry_run: false,
            },
        ] {
            let rebuilt = crate::core::index::rebuild_index(&options).expect("publish fixture");
            assert_eq!(rebuilt.status, IndexRebuildStatus::Success);
        }
        let local = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("local handoff validation connection");
        let workspace_id = fixture.workspace_path.display().to_string();
        let policy = DaemonDispatchPolicy::for_workspace(workspace_id.clone());
        let shutdown = AtomicBool::new(false);
        let (mut options, _, _) = singleflight_search_parts(&fixture.workspace_path, QUERY, 8);
        options.relevance_floor = Some(0.0);
        options.strict_source_mode = true;
        options.memory_scope = MemoryScope::Swarm;

        // Repeat the inclusive control after exclusion so neither retrieval
        // handoffs nor assembled-pack caches can conflate the two policies.
        for no_global in [false, true, false] {
            options.no_global = no_global;
            let expected: BTreeSet<_> = if no_global {
                vec![LOCAL_MEMORY]
            } else {
                vec![LOCAL_MEMORY, GLOBAL_MEMORY]
            }
            .into_iter()
            .map(str::to_owned)
            .collect();
            for method in [METHOD_SEARCH, METHOD_PACK_SEARCH, METHOD_CONTEXT] {
                let params = if method == METHOD_CONTEXT {
                    serde_json::json!({
                        "workspacePath": fixture.workspace_path,
                        "task": QUERY,
                        "sourceMode": "lexical_only",
                        "strictSourceMode": true,
                        "speed": "instant",
                        "profile": "balanced",
                        "candidatePool": 8,
                        "maxTokens": 1200,
                        "relevanceFloor": 0.0,
                        "noLod": true,
                        "memoryScope": "swarm",
                        "noGlobal": no_global,
                        "readOnly": true,
                    })
                } else {
                    serde_json::to_value(DaemonSearchParams::from_search_options(
                        &options,
                        None,
                        &[],
                        false,
                    ))
                    .expect("canonical retrieval request")
                };
                let mut request = DaemonRequest::new(
                    format!("global-exclusion-{method}-{no_global}"),
                    TEST_AGENT_ID,
                    method,
                    params,
                );
                request.workspace_id = Some(workspace_id.clone());
                let response = dispatch_with_echo_policy_and_workspace_inner(
                    &request, false, &policy, &shutdown, false, None,
                );
                assert!(
                    response.error.is_none(),
                    "{method} noGlobal={no_global}: {response:?}"
                );
                let result = response.result.expect("daemon retrieval response");
                let ids: BTreeSet<String> = if method == METHOD_PACK_SEARCH {
                    let handoff = PackSearchHandoff::from_value(result["handoff"].clone())
                        .expect("versioned pack handoff");
                    assert!(handoff.matches_request(&options));
                    assert!(handoff.snapshot_matches(&options, &local));
                    let mut opposite = options.clone();
                    opposite.no_global = !no_global;
                    assert!(
                        !handoff.matches_request(&opposite),
                        "a handoff must remain bound to its global-store policy"
                    );
                    handoff
                        .report
                        .results
                        .iter()
                        .map(|hit| hit.doc_id.clone())
                        .collect()
                } else if method == METHOD_SEARCH {
                    let decoded = DaemonSearchResult::from_value(result)
                        .expect("canonical search response contract");
                    decoded.response["data"]["results"]
                        .as_array()
                        .expect("search results")
                        .iter()
                        .map(|hit| hit["docId"].as_str().expect("search identity").to_owned())
                        .collect()
                } else {
                    assert_eq!(result["success"], true, "{result}");
                    result["data"]["pack"]["items"]
                        .as_array()
                        .expect("pack items")
                        .iter()
                        .map(|item| item["memoryId"].as_str().expect("pack identity").to_owned())
                        .collect()
                };
                assert_eq!(ids, expected, "{method} noGlobal={no_global}");
            }
        }
    }

    #[test]
    fn daemon_cached_local_capability_is_optional_and_strictly_boolean() {
        let base = serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release", "workspacePath": "/tmp/ee-daemon-search-contract"
        });
        let params = DaemonSearchParams::from_value(&base).expect("compatible request");
        assert!(!params.require_cached_local_embedder);
        assert!(
            serde_json::to_value(&params)
                .unwrap()
                .get("requireCachedLocalEmbedder")
                .is_none()
        );
        let required = params.requiring_cached_local_embedder(true);
        assert_eq!(
            serde_json::to_value(required).unwrap()["requireCachedLocalEmbedder"],
            true
        );
        for invalid in [
            serde_json::json!(null),
            serde_json::json!(1),
            serde_json::json!("true"),
        ] {
            let mut value = base.clone();
            value["requireCachedLocalEmbedder"] = invalid;
            assert!(DaemonSearchParams::from_value(&value).is_err());
        }
    }

    #[test]
    fn daemon_cached_local_capability_is_rejected_by_ordinary_search() {
        let response = dispatch(&search_request(serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release", "workspacePath": "/tmp/ee-daemon-search-contract",
            "requireCachedLocalEmbedder": true,
        })));
        assert!(response.result.is_none());
        assert_eq!(
            response.error.unwrap().code,
            DAEMON_SEARCH_PARAMS_INVALID_CODE
        );
    }

    #[test]
    fn daemon_cached_local_pack_refusal_does_not_create_a_store() {
        let workspace = tempfile::tempdir().expect("workspace");
        let mut request = DaemonRequest::new(
            "cached-only",
            TEST_AGENT_ID,
            METHOD_PACK_SEARCH,
            serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "release", "workspacePath": workspace.path(),
                "sourceMode": "hybrid", "requireCachedLocalEmbedder": true,
            }),
        );
        request.workspace_id = Some(workspace.path().display().to_string());
        let retrievals = crate::core::search::pack_search_retrieval_calls_for_test();
        let response = dispatch_pack_search(
            &request,
            &AtomicBool::new(false),
            &DaemonReadPools::default(),
        );
        assert!(response.result.is_none());
        assert_eq!(
            response.error.unwrap().code,
            DAEMON_CACHED_LOCAL_EMBEDDER_UNAVAILABLE_CODE
        );
        assert_eq!(std::fs::read_dir(workspace.path()).unwrap().count(), 0);
        assert_eq!(
            crate::core::search::pack_search_retrieval_calls_for_test(),
            retrievals
        );
    }

    #[test]
    fn daemon_fail_if_warming_blocks_only_embedding_requests_while_warming() {
        let base = serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": "/tmp/ee-daemon-search-contract"
        });
        let params = DaemonSearchParams::from_value(&base).expect("compatible request");
        assert!(!params.fail_if_warming);
        assert!(
            serde_json::to_value(&params)
                .unwrap()
                .get("failIfWarming")
                .is_none()
        );
        let flagged = params.failing_if_warming(true);
        assert_eq!(
            serde_json::to_value(flagged).unwrap()["failIfWarming"],
            true
        );

        let workspace = tempfile::tempdir().expect("workspace");
        let workspace_path = fs::canonicalize(workspace.path()).expect("canonical workspace");
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).expect("create .ee");
        let database = ee_dir.join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database).expect("open db");
        connection.migrate().expect("migrate db");
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("warming-gate".to_owned()),
                },
            )
            .expect("insert workspace");

        let warming_state = AtomicU8::new(warm_posture::WARMING);
        let ready_state = AtomicU8::new(warm_posture::READY);
        let shutdown = AtomicBool::new(false);
        let pools = DaemonReadPools::default();
        let advisory_session = Mutex::new(SearchAdvisorySession::default());

        for method in [METHOD_SEARCH, METHOD_PACK_SEARCH] {
            let mut hybrid_req = DaemonRequest::new(
                "warming-hybrid",
                TEST_AGENT_ID,
                method,
                serde_json::json!({
                    "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                    "query": "release",
                    "workspacePath": workspace_path,
                    "sourceMode": "hybrid",
                    "speed": "default",
                    "failIfWarming": true,
                }),
            );
            hybrid_req.workspace_id = Some(workspace_path.display().to_string());
            let blocked = if method == METHOD_PACK_SEARCH {
                dispatch_pack_search_with_runtime(
                    &hybrid_req,
                    &shutdown,
                    &pools,
                    None,
                    Some(&warming_state),
                )
            } else {
                dispatch_search_with_runtime(
                    &hybrid_req,
                    &shutdown,
                    &advisory_session,
                    &pools,
                    false,
                    None,
                    Some(&warming_state),
                )
            };
            assert_eq!(
                blocked.error.as_ref().map(|error| error.code.as_str()),
                Some(DAEMON_WARMING_CODE),
                "{method} hybrid request must fail fast while WARMING"
            );

            for (speed, source_mode) in [("instant", "hybrid"), ("default", "lexical_only")] {
                let mut non_embedding_req = DaemonRequest::new(
                    "warming-non-embedding",
                    TEST_AGENT_ID,
                    method,
                    serde_json::json!({
                        "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                        "query": "release",
                        "workspacePath": workspace_path,
                        "sourceMode": source_mode,
                        "speed": speed,
                        "failIfWarming": true,
                    }),
                );
                non_embedding_req.workspace_id = Some(workspace_path.display().to_string());
                let allowed = if method == METHOD_PACK_SEARCH {
                    dispatch_pack_search_with_runtime(
                        &non_embedding_req,
                        &shutdown,
                        &pools,
                        None,
                        Some(&warming_state),
                    )
                } else {
                    dispatch_search_with_runtime(
                        &non_embedding_req,
                        &shutdown,
                        &advisory_session,
                        &pools,
                        false,
                        None,
                        Some(&warming_state),
                    )
                };
                assert_ne!(
                    allowed.error.as_ref().map(|error| error.code.as_str()),
                    Some(DAEMON_WARMING_CODE),
                    "{method} ({speed}/{source_mode}) must proceed while WARMING"
                );
                assert!(allowed.error.is_none(), "{allowed:?}");
            }

            let mut ready_non_embedding = DaemonRequest::new(
                "ready-lexical",
                TEST_AGENT_ID,
                method,
                serde_json::json!({
                    "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                    "query": "release",
                    "workspacePath": workspace_path,
                    "sourceMode": "lexical_only",
                    "speed": "default",
                    "failIfWarming": true,
                }),
            );
            ready_non_embedding.workspace_id = Some(workspace_path.display().to_string());
            let ready_resp = if method == METHOD_PACK_SEARCH {
                dispatch_pack_search_with_runtime(
                    &ready_non_embedding,
                    &shutdown,
                    &pools,
                    None,
                    Some(&ready_state),
                )
            } else {
                dispatch_search_with_runtime(
                    &ready_non_embedding,
                    &shutdown,
                    &advisory_session,
                    &pools,
                    false,
                    None,
                    Some(&ready_state),
                )
            };
            assert!(ready_resp.error.is_none(), "{ready_resp:?}");
        }
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_pack_feedback_handoff_tracks_updates_without_writes() {
        const CHILD_MARKER: &str = "EIDETIC_TEST_DAEMON_PACK_FEEDBACK_HANDOFF";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let root = tempfile::tempdir().expect("isolated cold-embedder process");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("daemon::server::tests::daemon_pack_feedback_handoff_tracks_updates_without_writes")
                .arg("--nocapture")
                .env(CHILD_MARKER, "1")
                .env("HOME", root.path())
                .env("XDG_DATA_HOME", root.path())
                .env("XDG_CONFIG_HOME", root.path())
                .env("LOCALAPPDATA", root.path())
                .env("EE_EMBED_DOWNLOAD", "off")
                .output()
                .expect("isolated cold-embedder test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"));
            return;
        }
        use crate::db::{
            CreateFeedbackEventInput, CreateMemoryInput, CreateWorkspaceInput, DbConnection,
        };

        let workspace = tempfile::tempdir().expect("workspace");
        fs::create_dir(workspace.path().join(".ee")).expect("workspace config directory");
        fs::write(
            workspace.path().join(".ee/config.toml"),
            "[memory]\ninclude_global = false\n",
        )
        .expect("workspace-only retrieval");
        let database = workspace.path().join("ee.db");
        let bound_id = "wsp_52000000000000000000000089";
        let memory_id = "mem_52000000000000000000000089";
        let connection = DbConnection::open_file(&database).expect("database");
        connection.migrate().expect("schema");
        connection
            .insert_workspace(
                bound_id,
                &CreateWorkspaceInput {
                    path: workspace.path().display().to_string(),
                    name: None,
                },
            )
            .expect("workspace binding");
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: bound_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Release provenance requires verified checksums.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.9,
                    importance: 0.8,
                    provenance_uri: Some("test://daemon-feedback".to_owned()),
                    trust_class: "agent_validated".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("memory");
        connection
            .insert_search_index_job(
                "sidx_52000000000000000000000089",
                &crate::db::CreateSearchIndexJobInput {
                    workspace_id: bound_id.to_owned(),
                    job_type: crate::db::SearchIndexJobType::SingleDocument,
                    document_source: Some("memory".to_owned()),
                    document_id: Some(memory_id.to_owned()),
                    documents_total: 1,
                },
            )
            .expect("queued source publication");
        let mut request = DaemonRequest::new(
            "feedback-handoff",
            TEST_AGENT_ID,
            METHOD_PACK_SEARCH,
            serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "release", "workspacePath": workspace.path(),
                "databasePath": database,
                "sourceMode": "lexical_only", "strictSourceMode": true,
                "relevanceFloor": 0.0,
                "requireCachedLocalEmbedder": false,
            }),
        );
        request.workspace_id = Some(workspace.path().display().to_string());
        let (options, _, _, _) = DaemonSearchParams::from_value(&request.params)
            .expect("params")
            .into_search_parts(request.workspace_id.as_deref().unwrap())
            .expect("authorized options");
        let pools = DaemonReadPools::default();
        pools.retain(&database);
        let event = CreateFeedbackEventInput {
            workspace_id: bound_id.to_owned(),
            target_type: "memory".to_owned(),
            target_id: memory_id.to_owned(),
            signal: "neutral".to_owned(),
            weight: 1.0,
            source_type: "outcome_observed".to_owned(),
            source_id: None,
            reason: None,
            evidence_json: None,
            session_id: None,
        };
        let generation = connection
            .get_workspace_generation(bound_id)
            .expect("generation");
        connection
            .insert_feedback_event("fb_52000000000000000000000090", &event)
            .expect("neutral feedback");
        assert_eq!(
            connection
                .get_workspace_generation(bound_id)
                .expect("generation"),
            generation
        );

        let packs = connection.count_table_rows("pack_records").unwrap();
        let audits = connection.count_table_rows("audit_log").unwrap();
        let jobs = connection.list_search_index_jobs(bound_id, None).unwrap();
        let registry = connection.list_model_registry_entries(bound_id).unwrap();
        let mut previous = None;
        let mut key_options = options.clone();
        key_options.no_global = true;
        let mut previous_keys: Option<(String, String)> = None;
        for signal in ["neutral", "harmful", "helpful", "harmful", "neutral"] {
            connection
                .execute_raw(&format!(
                    "UPDATE feedback_events SET signal = '{signal}' WHERE id = 'fb_52000000000000000000000090'"
                ))
                .expect("same-count feedback update");
            let keys = (
                daemon_search_singleflight_key(&key_options, None, &[], None)
                    .expect("bound workspace search witness")
                    .key_hash,
                daemon_pack_search_singleflight_key(&key_options, false, None)
                    .expect("bound workspace pack witness")
                    .key_hash,
            );
            if let Some(previous_keys) = &previous_keys {
                assert_ne!(
                    keys.0, previous_keys.0,
                    "search uses the stored workspace ID"
                );
                assert_ne!(keys.1, previous_keys.1, "pack uses the stored workspace ID");
            }
            previous_keys = Some(keys);
            if let Some(previous) = &previous {
                assert!(
                    !crate::core::search::PackSearchHandoff::snapshot_matches(
                        previous,
                        &options,
                        &connection,
                    ),
                    "old handoff must not survive a same-count feedback mutation"
                );
            }
            let response = dispatch_pack_search(&request, &AtomicBool::new(false), &pools);
            assert!(response.error.is_none(), "{response:?}");
            let result = response.result.expect("feedback retrieval");
            assert_eq!(result["schema"], DAEMON_PACK_SEARCH_RESPONSE_SCHEMA_V4);
            let handoff =
                crate::core::search::PackSearchHandoff::from_value(result["handoff"].clone())
                    .expect("versioned handoff");
            assert!(handoff.snapshot_matches(&options, &connection));
            assert!(
                handoff
                    .report
                    .results
                    .iter()
                    .any(|hit| hit.doc_id == memory_id)
            );
            assert_eq!(connection.count_table_rows("pack_records").unwrap(), packs);
            assert_eq!(connection.count_table_rows("audit_log").unwrap(), audits);
            previous = Some(handoff);
        }
        let stats = crate::db::read_pool::process_read_pool_stats_for_database(
            &DatabaseConfig::file(database.clone()),
        )
        .expect("resident retrieval reader");
        assert_eq!(stats.active_pins, 0);
        assert!(stats.idle > 0);
        assert!(!workspace.path().join(".ee/index").exists());

        request.params["sourceMode"] = serde_json::json!("hybrid");
        request.params["requireCachedLocalEmbedder"] = serde_json::json!(true);
        let retrievals = crate::core::search::pack_search_retrieval_calls_for_test();
        let response = dispatch_pack_search(&request, &AtomicBool::new(false), &pools);
        assert_eq!(
            response.error.expect("cold model refused").code,
            DAEMON_CACHED_LOCAL_EMBEDDER_UNAVAILABLE_CODE
        );
        assert_eq!(
            crate::core::search::pack_search_retrieval_calls_for_test(),
            retrievals,
            "feedback history must not bypass cached-only model admission"
        );
        request.params["failIfWarming"] = serde_json::json!(true);
        let response = dispatch_pack_search_with_runtime(
            &request,
            &AtomicBool::new(false),
            &pools,
            None,
            Some(&AtomicU8::new(warm_posture::WARMING)),
        );
        assert_eq!(
            response
                .error
                .expect("strict hybrid still waits for semantics")
                .code,
            DAEMON_WARMING_CODE
        );
        assert_eq!(
            crate::core::search::pack_search_retrieval_calls_for_test(),
            retrievals
        );

        request.params["strictSourceMode"] = serde_json::json!(false);
        let (hybrid_options, _, _, _) = DaemonSearchParams::from_value(&request.params)
            .expect("hybrid search params")
            .into_search_parts(request.workspace_id.as_deref().unwrap())
            .expect("hybrid search options");
        // A read-only hybrid pack can use the complete source snapshot while
        // semantic engines are cold or still warming. Neither path may claim
        // publication work or initialize a model.
        for warm_state in [warm_posture::COLD, warm_posture::WARMING] {
            let response = dispatch_pack_search_with_runtime(
                &request,
                &AtomicBool::new(false),
                &pools,
                None,
                Some(&AtomicU8::new(warm_state)),
            );
            assert!(response.error.is_none(), "{response:?}");
            let result = response.result.expect("complete hybrid source retrieval");
            let handoff =
                crate::core::search::PackSearchHandoff::from_value(result["handoff"].clone())
                    .expect("model-free handoff");
            assert!(handoff.supports_read_only_pack());
            assert!(handoff.can_reuse_for_pack());
            assert!(handoff.matches_request(&hybrid_options));
            assert!(handoff.snapshot_matches(&hybrid_options, &connection));
            assert!(!handoff.has_cached_local_embedder());
            assert_eq!(
                handoff.report.embed_backend,
                crate::models::EmbedBackend::HashFallback
            );
            assert_eq!(
                handoff.report.source_mode_applied,
                SearchSourceMode::LexicalOnly
            );
            assert!(handoff.report.source_mode_fallback);
            assert!(!handoff.report.rerank_runtime_available);
            assert!(
                handoff
                    .report
                    .results
                    .iter()
                    .any(|hit| hit.doc_id == memory_id)
            );
            assert!(handoff.report.results.iter().all(|hit| {
                hit.lexical_score.is_some()
                    && hit.fast_score.is_none()
                    && hit.quality_score.is_none()
                    && hit.rerank_score.is_none()
            }));
            assert_eq!(connection.count_table_rows("pack_records").unwrap(), packs);
            assert_eq!(connection.count_table_rows("audit_log").unwrap(), audits);
            assert_eq!(
                connection.list_search_index_jobs(bound_id, None).unwrap(),
                jobs
            );
            assert_eq!(
                connection.list_model_registry_entries(bound_id).unwrap(),
                registry
            );
            assert!(!workspace.path().join(".ee/index").exists());
        }

        request.params["speed"] = serde_json::json!("instant");
        request.params["strictSourceMode"] = serde_json::json!(false);
        let (instant_options, _, _, _) = DaemonSearchParams::from_value(&request.params)
            .expect("instant search params")
            .into_search_parts(
                request
                    .workspace_id
                    .as_deref()
                    .expect("workspace authority"),
            )
            .expect("instant search options");
        let response = dispatch_pack_search(&request, &AtomicBool::new(false), &pools);
        assert!(response.error.is_none(), "{response:?}");
        let result = response.result.expect("instant lexical retrieval");
        let handoff = crate::core::search::PackSearchHandoff::from_value(result["handoff"].clone())
            .expect("instant handoff");
        assert!(handoff.matches_request(&instant_options));
        assert!(handoff.snapshot_matches(&instant_options, &connection));
        assert!(!handoff.has_cached_local_embedder());
        assert_eq!(
            handoff.report.source_mode_requested,
            SearchSourceMode::Hybrid
        );
        assert_eq!(
            handoff.report.source_mode_applied,
            SearchSourceMode::LexicalOnly
        );
        assert!(!handoff.report.source_mode_fallback);
        assert!(
            handoff
                .report
                .results
                .iter()
                .any(|hit| hit.doc_id == memory_id)
        );
        assert_eq!(connection.count_table_rows("pack_records").unwrap(), packs);
        assert_eq!(connection.count_table_rows("audit_log").unwrap(), audits);
        assert!(!workspace.path().join(".ee/index").exists());
    }

    #[test]
    fn dispatch_search_and_pack_search_reuse_shared_daemon_runtime() {
        let workspace = tempfile::tempdir().expect("workspace");
        let workspace_path = fs::canonicalize(workspace.path()).expect("canonical workspace");
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).expect("create .ee");
        let database = ee_dir.join("ee.db");
        let connection = crate::db::DbConnection::open_file(&database).expect("open db");
        connection.migrate().expect("migrate db");
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("runtime-reuse".to_owned()),
                },
            )
            .expect("insert workspace");
        let memory_id = "mem_01J00000000000000000000099";
        connection
            .insert_memory(
                memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Daemon runtime reuse parity check memory".to_owned(),
                    workflow_id: None,
                    tags: vec![],
                    confidence: 0.9,
                    importance: 0.8,
                    utility: 0.7,
                    provenance_uri: None,
                    trust_class: "agent_validated".to_owned(),
                    trust_subclass: None,
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("insert memory");

        let runtime = crate::core::build_cli_runtime().expect("shared runtime");
        let pools = DaemonReadPools::default();
        let advisory_session = Mutex::new(SearchAdvisorySession::default());
        let shutdown = AtomicBool::new(false);

        let mut search_req = DaemonRequest::new(
            "runtime-search",
            "test-agent",
            METHOD_SEARCH,
            serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "runtime reuse parity",
                "workspacePath": workspace_path,
                "sourceMode": "lexical_only",
                "speed": "instant",
            }),
        );
        search_req.workspace_id = Some(workspace_path.display().to_string());
        let search_resp = dispatch_search_with_runtime(
            &search_req,
            &shutdown,
            &advisory_session,
            &pools,
            false,
            Some(&runtime),
            None,
        );
        assert!(search_resp.error.is_none(), "{search_resp:?}");

        let mut pack_req = DaemonRequest::new(
            "runtime-pack-search",
            "test-agent",
            METHOD_PACK_SEARCH,
            serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "runtime reuse parity",
                "workspacePath": workspace_path,
                "sourceMode": "lexical_only",
                "speed": "instant",
            }),
        );
        pack_req.workspace_id = Some(workspace_path.display().to_string());
        let pack_resp =
            dispatch_pack_search_with_runtime(&pack_req, &shutdown, &pools, Some(&runtime), None);
        assert!(pack_resp.error.is_none(), "{pack_resp:?}");
    }

    /// A migrated workspace store holding one memory, for the single-flight
    /// tests (bd-d67os.9).
    fn singleflight_search_fixture(
        content: &str,
    ) -> (tempfile::TempDir, PathBuf, crate::db::DbConnection, String) {
        let workspace = tempfile::tempdir().expect("workspace");
        let workspace_path = fs::canonicalize(workspace.path()).expect("canonical workspace");
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).expect("create .ee");
        let connection = crate::db::DbConnection::open_file(ee_dir.join("ee.db")).expect("open db");
        connection.migrate().expect("migrate db");
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("singleflight".to_owned()),
                },
            )
            .expect("insert workspace");
        insert_singleflight_memory(
            &connection,
            &workspace_id,
            "mem_01J00000000000000000000091",
            content,
        );
        (workspace, workspace_path, connection, workspace_id)
    }

    fn insert_singleflight_memory(
        connection: &crate::db::DbConnection,
        workspace_id: &str,
        memory_id: &str,
        content: &str,
    ) {
        connection
            .insert_memory(
                memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: content.to_owned(),
                    workflow_id: None,
                    tags: vec![],
                    confidence: 0.9,
                    importance: 0.8,
                    utility: 0.7,
                    provenance_uri: None,
                    trust_class: "agent_validated".to_owned(),
                    trust_subclass: None,
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("insert memory");
    }

    fn singleflight_search_parts(
        workspace_path: &Path,
        query: &str,
        limit: u32,
    ) -> (SearchOptions, Option<String>, Vec<TypedMemoryFieldFilter>) {
        let (options, kind, filters, _) = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": query,
            "workspacePath": workspace_path,
            "sourceMode": "lexical_only",
            "speed": "instant",
            "limit": limit,
        }))
        .expect("search params")
        .into_search_parts(&workspace_path.display().to_string())
        .expect("search parts");
        (options, kind, filters)
    }

    /// A read's results as JSON with each hit's quality-scoring
    /// `referenceTime` removed, so that two reads can be compared. The stamp
    /// is the request's own clock. Two uncoalesced reads a moment apart
    /// already differ there, and a coalesced follower carries its leader's.
    /// Pinning `as_of` instead makes the read historical, and a historical
    /// read refuses the index-free lexical source these fixtures search
    /// ("explicit historical/reference-time retrieval retains its indexed
    /// view"), which is how pinning it failed every baseline with "Search
    /// index not found". Scoring reads the clock only by the minute
    /// (`recencyReferenceUnixMinute`), which stays in the comparison; see
    /// [`start_clear_of_a_minute_boundary`].
    fn results_without_reference_time<T: serde::Serialize>(results: &T) -> serde_json::Value {
        fn strip(value: &mut serde_json::Value) {
            match value {
                serde_json::Value::Object(object) => {
                    if let Some(serde_json::Value::Object(scoring)) =
                        object.get_mut("_ee_quality_scoring")
                    {
                        scoring.remove("referenceTime");
                    }
                    object.values_mut().for_each(strip);
                }
                serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
                _ => {}
            }
        }
        let mut value = serde_json::to_value(results).expect("encode results");
        strip(&mut value);
        value
    }

    /// Recency is scored from the minute of the request's clock, so a
    /// comparison whose reads straddle a minute boundary differs for a
    /// reason that has nothing to do with coalescing. Start at least twenty
    /// seconds before the next boundary.
    fn start_clear_of_a_minute_boundary() {
        use chrono::Timelike;
        let second = chrono::Utc::now().second();
        if second >= 40 {
            thread::sleep(Duration::from_secs(u64::from(61 - second)));
        }
    }

    /// bd-d67os.9: a search may be shared only by requests it would have
    /// answered the same. The key moves with the exact query (not just its
    /// lowercased shape), with any option and with a write to the store. A
    /// workspace with no store to read a generation from gets no key, so its
    /// request runs on its own.
    #[test]
    fn daemon_search_singleflight_key_moves_with_the_request_and_with_a_write() {
        let (_workspace, workspace_path, connection, workspace_id) =
            singleflight_search_fixture("Singleflight key fixture memory");
        let key = |query: &str, limit: u32| {
            let (options, kind, filters) = singleflight_search_parts(&workspace_path, query, limit);
            daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None)
                .expect("an initialized store yields a key")
                .key_hash
        };
        let base = key("Singleflight key", 5);
        assert_eq!(key("Singleflight key", 5), base, "identical requests share");
        assert_ne!(key("singleflight key", 5), base, "the exact query");
        assert_ne!(key("Singleflight key", 6), base, "every option");
        insert_singleflight_memory(
            &connection,
            &workspace_id,
            "mem_01J00000000000000000000092",
            "A memory written after the first key",
        );
        assert_ne!(key("Singleflight key", 5), base, "a write to the store");

        let bare = tempfile::tempdir().expect("bare workspace");
        let bare_path = fs::canonicalize(bare.path()).expect("canonical bare workspace");
        let (options, kind, filters) = singleflight_search_parts(&bare_path, "Singleflight key", 5);
        assert!(
            daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None).is_none(),
            "no store, no key"
        );
    }

    fn publish_singleflight_workspace_index(workspace: &Path, workspace_id: &str) {
        let _selected = crate::core::index::install_test_hash_workspace_embedder(workspace_id);
        let report = crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
            workspace_path: workspace.to_path_buf(),
            database_path: None,
            index_dir: None,
            dry_run: false,
        })
        .expect("publish workspace vectors");
        assert_eq!(
            report.status,
            crate::core::index::IndexRebuildStatus::Success
        );
    }

    /// Use the same deterministic producer for publication and query admission.
    /// The transport attestation can then vary independently in key tests.
    fn singleflight_test_model(
        attestation: serde_json::Value,
    ) -> crate::core::index::CachedLocalEmbedder {
        crate::core::index::CachedLocalEmbedder {
            embedder: Arc::new(crate::search::HashEmbedder::default_256()),
            attestation: serde_json::from_value(attestation).expect("test model attestation"),
        }
    }

    #[test]
    fn daemon_search_singleflight_requires_exact_loaded_model_for_embeddings() {
        let (_workspace, workspace_path, _connection, workspace_id) =
            singleflight_search_fixture("Loaded model identity belongs to each search.");
        publish_singleflight_workspace_index(&workspace_path, &workspace_id);
        let (mut options, kind, filters) =
            singleflight_search_parts(&workspace_path, "loaded model identity", 5);
        options.no_global = true;
        options.as_of = Some(chrono::Utc::now() + chrono::Duration::hours(1));
        let identity = serde_json::json!({
            "backend": "neural_local",
            "modelId": "potion-base-8m",
            "modelHash": "blake3:private-model-identity-fixture",
            "dimension": 256,
        });
        let model = singleflight_test_model(identity.clone());
        // None is ordinary search; the other cases are pack retrieval with
        // and without its stronger cached-local admission requirement.
        for require_cached_local in [None, Some(false), Some(true)] {
            let key =
                |options: &SearchOptions,
                 model: Option<&crate::core::index::CachedLocalEmbedder>| {
                    match require_cached_local {
                        Some(required) => {
                            daemon_pack_search_singleflight_key(options, required, model)
                        }
                        None => daemon_search_singleflight_key(
                            options,
                            kind.as_deref(),
                            &filters,
                            model,
                        ),
                    }
                };
            options.speed = SpeedMode::Default;
            for source_mode in [SearchSourceMode::Hybrid, SearchSourceMode::SemanticOnly] {
                options.source_mode = source_mode;
                assert!(
                    key(&options, None).is_none(),
                    "cold model preparation cannot attest the eventual retrieval backend"
                );
                let original = key(&options, Some(&model)).expect("loaded model witness");
                assert_eq!(
                    key(&options, Some(&model)).unwrap().key_hash,
                    original.key_hash,
                    "equal admitted model identities may share work"
                );
                for (field, value) in [
                    ("backend", serde_json::json!("hash_fallback")),
                    ("modelId", serde_json::json!("potion-base-32m")),
                    ("modelHash", serde_json::json!("blake3:replacement-model")),
                    ("dimension", serde_json::json!(512)),
                ] {
                    let mut changed = identity.clone();
                    changed[field] = value;
                    let changed = singleflight_test_model(changed);
                    assert_ne!(
                        key(&options, Some(&changed)).unwrap().key_hash,
                        original.key_hash,
                        "an embedding request must bind model {field}"
                    );
                }
                let encoded = serde_json::to_string(&original).expect("redaction-safe key");
                assert!(!encoded.contains("private-model-identity-fixture"));
                assert!(!encoded.contains("potion-base-8m"));
            }

            for (speed, source_mode) in [
                (SpeedMode::Default, SearchSourceMode::LexicalOnly),
                (SpeedMode::Instant, SearchSourceMode::Hybrid),
                (SpeedMode::Instant, SearchSourceMode::SemanticOnly),
            ] {
                options.speed = speed;
                options.source_mode = source_mode;
                let lexical = key(&options, None).expect("model-free execution still coalesces");
                assert_eq!(
                    key(&options, Some(&model)).unwrap().key_hash,
                    lexical.key_hash,
                    "unused model identity must not partition lexical execution"
                );
            }
        }
    }

    #[test]
    fn strict_daemon_search_keys_follow_workspace_vector_republication() {
        let (_workspace, root, connection, workspace_id) =
            singleflight_search_fixture("Release validation needs a signed receipt.");
        let (mut options, _, _) = singleflight_search_parts(&root, "release validation", 5);
        options.no_global = true;
        options.as_of = Some(chrono::Utc::now());
        options.speed = SpeedMode::Default;
        options.source_mode = SearchSourceMode::SemanticOnly;
        options.strict_source_mode = true;
        let model = singleflight_test_model(serde_json::json!({
            "backend": "neural_local",
            "modelId": "potion-base-8m",
            "modelHash": "blake3:fixture-model",
            "dimension": 256,
        }));
        let keys = |model: &crate::core::index::CachedLocalEmbedder| {
            (
                daemon_search_singleflight_key(&options, None, &[], Some(model))
                    .map(|key| key.key_hash),
                daemon_pack_search_singleflight_key(&options, true, Some(model))
                    .map(|key| key.key_hash),
            )
        };
        assert_eq!(keys(&model), (None, None), "no workspace publication");
        publish_singleflight_workspace_index(&root, &workspace_id);
        let original = keys(&model);
        assert!(original.0.is_some() && original.1.is_some());
        assert_eq!(original, keys(&model));
        let generation = connection.get_workspace_generation(&workspace_id).unwrap();
        let index = options.resolve_index_dir();
        fs::rename(&index, root.join("displaced-index")).unwrap();
        publish_singleflight_workspace_index(&root, &workspace_id);
        assert_eq!(
            connection.get_workspace_generation(&workspace_id).unwrap(),
            generation
        );
        let replacement = keys(&model);
        assert!(replacement.0.is_some() && replacement.1.is_some());
        assert_ne!(original.0, replacement.0);
        assert_ne!(original.1, replacement.1);
        let incompatible = crate::core::index::CachedLocalEmbedder {
            embedder: Arc::new(crate::search::HashEmbedder::new(
                128,
                frankensearch::HashAlgorithm::JLProjection { seed: 71 },
            )),
            attestation: model.attestation.clone(),
        };
        assert_eq!(
            keys(&incompatible),
            (None, None),
            "a retained producer may be selected"
        );
        insert_singleflight_memory(
            &connection,
            &workspace_id,
            "mem_01J00000000000000000000092",
            "A deferred release note needs publication.",
        );
        assert_eq!(
            keys(&model),
            (None, None),
            "read repair may change the result"
        );
    }

    #[test]
    fn overlapping_daemon_searches_with_different_models_do_not_share_results() {
        use crate::core::singleflight::{SingleFlightGroup, SingleFlightRole};

        let (_workspace, workspace_path, _connection, workspace_id) =
            singleflight_search_fixture("Independent model executions must remain independent.");
        publish_singleflight_workspace_index(&workspace_path, &workspace_id);
        let (mut options, kind, filters) =
            singleflight_search_parts(&workspace_path, "independent models", 5);
        options.no_global = true;
        options.as_of = Some(chrono::Utc::now() + chrono::Duration::hours(1));
        options.speed = SpeedMode::Default;
        options.source_mode = SearchSourceMode::Hybrid;
        for pack_search in [false, true] {
            let key = |model_hash: &str| {
                let model = singleflight_test_model(serde_json::json!({
                    "backend": "neural_local",
                    "modelId": "potion-base-8m",
                    "modelHash": model_hash,
                    "dimension": 256,
                }));
                let selected = if pack_search {
                    daemon_pack_search_singleflight_key(&options, false, Some(&model))
                } else {
                    daemon_search_singleflight_key(
                        &options,
                        kind.as_deref(),
                        &filters,
                        Some(&model),
                    )
                };
                selected.expect("admitted model key")
            };
            let first_key = key("blake3:first-model");
            let next_key = key("blake3:next-model");
            let group = Arc::new(SingleFlightGroup::<&'static str>::new());
            let first_group = Arc::clone(&group);
            let (entered_tx, entered_rx) = mpsc::sync_channel(1);
            let (release_tx, release_rx) = mpsc::sync_channel(1);
            let first = thread::spawn(move || {
                first_group.run(&first_key, Duration::from_secs(5), || {
                    entered_tx.send(()).map_err(|error| error.to_string())?;
                    release_rx
                        .recv_timeout(Duration::from_secs(5))
                        .map_err(|error| error.to_string())?;
                    Ok("first model result")
                })
            });
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the first model's computation is in flight");
            // Keep the first computation alive throughout the second. If model
            // identity is omitted, this becomes a follower timeout and retry.
            let next = group.run(&next_key, Duration::from_millis(25), || {
                Ok("next model result")
            });
            release_tx.send(()).expect("release the first computation");
            let first = first
                .join()
                .expect("first model thread")
                .expect("first run");
            let next = next.expect("next run");
            assert_eq!(first.value, "first model result");
            assert_eq!(next.value, "next model result");
            assert_eq!(first.role, SingleFlightRole::Leader);
            assert_eq!(next.role, SingleFlightRole::Leader);
            assert!(!first.shared && !next.shared);
            assert!(first.degraded_codes.is_empty());
            assert!(next.degraded_codes.is_empty());
            assert_eq!(group.active_len().unwrap(), 0);
        }
    }

    #[test]
    fn daemon_search_singleflight_keys_track_complete_feedback_and_calibration() {
        let (_workspace, workspace_path, connection, workspace_id) =
            singleflight_search_fixture("Release checksums require verification.");
        let (mut options, kind, filters) =
            singleflight_search_parts(&workspace_path, "release checksums", 5);
        options.no_global = true;
        options.as_of = Some(chrono::Utc::now() + chrono::Duration::hours(1));
        let keys = || {
            (
                daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None)
                    .expect("search witness")
                    .key_hash,
                daemon_pack_search_singleflight_key(&options, false, None)
                    .expect("pack witness")
                    .key_hash,
            )
        };
        let generation = connection.total_workspace_generation().expect("generation");
        let empty = keys();
        assert_eq!(keys(), empty, "an unchanged empty ledger still coalesces");
        connection
            .insert_feedback_event(
                "fb_01J00000000000000000000091",
                &crate::db::CreateFeedbackEventInput {
                    workspace_id: workspace_id.clone(),
                    target_type: "memory".to_owned(),
                    target_id: "mem_01J00000000000000000000091".to_owned(),
                    signal: "neutral".to_owned(),
                    weight: 1.0,
                    source_type: "outcome_observed".to_owned(),
                    source_id: None,
                    reason: Some("PRIVATE-FEEDBACK-REASON".to_owned()),
                    evidence_json: None,
                    session_id: None,
                },
            )
            .expect("neutral non-calibrating feedback");
        let mut previous = keys();
        assert_ne!(previous.0, empty.0, "feedback invalidates search");
        assert_ne!(previous.1, empty.1, "feedback invalidates pack retrieval");
        let append_fingerprint = connection
            .feedback_events_fingerprint(&workspace_id)
            .expect("append fingerprint");
        assert!(
            connection
                .apply_feedback_event_at("fb_01J00000000000000000000091", "2026-11-26T12:00:00Z",)
                .expect("apply feedback")
        );
        for update in [
            None,
            Some("UPDATE feedback_events SET signal = 'harmful'"),
            Some(
                "UPDATE feedback_events SET evidence_json = '{\"score\":0.8,\"groundTruthRelevance\":0.2}'",
            ),
        ] {
            if let Some(update) = update {
                connection.execute_raw(update).expect("same-count edit");
            }
            let changed = keys();
            assert_ne!(changed.0, previous.0, "every row edit invalidates search");
            assert_ne!(
                changed.1, previous.1,
                "every row edit invalidates pack retrieval"
            );
            assert_eq!(keys(), changed, "unchanged feedback still coalesces");
            assert_eq!(
                connection
                    .feedback_events_fingerprint(&workspace_id)
                    .expect("same append fingerprint"),
                append_fingerprint
            );
            previous = changed;
        }

        let path = workspace_path.join(".ee/search/calibration.jsonl");
        fs::create_dir_all(path.parent().expect("calibration parent")).expect("search dir");
        let first = "{\"score\":0.8,\"groundTruthRelevance\":0.8}\n".repeat(24);
        let second = "{\"score\":0.8,\"groundTruthRelevance\":0.2}\n".repeat(24);
        assert_eq!(first.len(), second.len());
        fs::write(&path, &first).expect("initial calibration");
        let first_key = keys();
        assert_ne!(
            first_key.0, previous.0,
            "calibration creation invalidates search"
        );
        assert_ne!(
            first_key.1, previous.1,
            "calibration creation invalidates pack"
        );
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, second).expect("same-size replacement");
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(modified))
            .unwrap();
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        let changed = keys();
        assert_ne!(changed.0, first_key.0, "search binds bytes, not metadata");
        assert_ne!(changed.1, first_key.1, "pack binds bytes, not metadata");
        assert_eq!(
            connection.total_workspace_generation().expect("generation"),
            generation,
            "none of these edits advances the old generation-only key"
        );
        let key =
            daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None).unwrap();
        let encoded = serde_json::to_string(&key).unwrap();
        assert!(!encoded.contains("PRIVATE-FEEDBACK-REASON"));
        assert!(!encoded.contains("fb_01J00000000000000000000091"));
    }

    #[test]
    fn daemon_search_singleflight_unavailable_witness_uses_canonical_execution() {
        let (_workspace, workspace_path, connection, _workspace_id) =
            singleflight_search_fixture("Release checksums require verification.");
        let (mut options, kind, filters) =
            singleflight_search_parts(&workspace_path, "release checksums", 5);
        options.no_global = true;
        start_clear_of_a_minute_boundary();
        assert!(
            daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None).is_some()
        );
        // A directory is consistently unreadable as a JSONL file even when
        // tests run as root. The canonical search reports its normal gap.
        fs::create_dir_all(workspace_path.join(".ee/search/calibration.jsonl"))
            .expect("unreadable calibration fixture");
        assert!(
            daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None).is_none()
        );
        assert!(daemon_pack_search_singleflight_key(&options, false, None).is_none());
        let (baseline, _) =
            run_daemon_search(&options, kind.as_deref(), &filters, None, None, false)
                .expect("canonical search");
        let (fallback, codes) =
            run_daemon_search(&options, kind.as_deref(), &filters, None, None, true)
                .expect("uncoalesced fallback");
        assert!(codes.is_empty());
        assert_eq!(
            results_without_reference_time(&fallback.report.results),
            results_without_reference_time(&baseline.report.results)
        );
        assert_eq!(
            serde_json::to_value(&fallback.report.degraded).unwrap(),
            serde_json::to_value(&baseline.report.degraded).unwrap()
        );
        // Keep the unavailable-file arm separate from the ledger-read arm.
        let (_other, other_path, other_db, _) =
            singleflight_search_fixture("Separate feedback authority fixture");
        let (mut other_options, _, _) = singleflight_search_parts(&other_path, "feedback", 5);
        other_options.no_global = true;
        crate::core::search::simulate_ddl(
            &other_db,
            "ALTER TABLE feedback_events RENAME TO withheld_feedback_events",
            "daemon-unavailable-witness-withhold",
        )
        .expect("withhold ledger without deleting it");
        assert!(other_db.total_workspace_generation().is_ok());
        assert!(daemon_search_singleflight_key(&other_options, None, &[], None).is_none());
        assert!(daemon_pack_search_singleflight_key(&other_options, false, None).is_none());
        assert!(connection.total_workspace_generation().is_ok());
    }

    #[test]
    fn daemon_search_singleflight_keys_track_global_feedback() {
        const CHILD_MARKER: &str = "EIDETIC_TEST_DAEMON_SINGLEFLIGHT_GLOBAL_FEEDBACK";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let root = tempfile::tempdir().expect("isolated user data");
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("daemon::server::tests::daemon_search_singleflight_keys_track_global_feedback")
                .arg("--nocapture")
                .env(CHILD_MARKER, "1")
                .env("XDG_DATA_HOME", root.path())
                .env("XDG_CONFIG_HOME", root.path())
                .env("LOCALAPPDATA", root.path())
                .output()
                .expect("isolated global test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"));
            return;
        }
        let (_workspace, workspace_path, _local, _) =
            singleflight_search_fixture("Local release provenance");
        let (mut options, _, _) = singleflight_search_parts(&workspace_path, "release", 5);
        options.memory_scope = MemoryScope::Swarm;
        options.as_of = Some(chrono::Utc::now() + chrono::Duration::hours(1));
        let keys = |options: &SearchOptions| {
            (
                daemon_search_singleflight_key(options, None, &[], None)
                    .expect("search witness")
                    .key_hash,
                daemon_pack_search_singleflight_key(options, false, None)
                    .expect("pack witness")
                    .key_hash,
            )
        };
        let absent = keys(&options);
        let mut excluded = options.clone();
        excluded.no_global = true;
        let excluded_keys = keys(&excluded);
        let paths = crate::core::global_store::default_global_store_paths_from_env().unwrap();
        assert!(
            !paths.database_path.exists(),
            "key reads must not create a global store"
        );
        let (global, workspace_id) =
            crate::core::global_store::open_or_create_global_store(&paths).unwrap();
        let present = keys(&options);
        assert_ne!(present.0, absent.0, "present search authority differs");
        assert_ne!(present.1, absent.1, "present pack authority differs");
        let generation = global.total_workspace_generation().unwrap();
        global
            .insert_feedback_event(
                "fb_01J00000000000000000000093",
                &crate::db::CreateFeedbackEventInput {
                    workspace_id: workspace_id.clone(),
                    target_type: "memory".to_owned(),
                    target_id: "mem_01J00000000000000000000093".to_owned(),
                    signal: "neutral".to_owned(),
                    weight: 1.0,
                    source_type: "outcome_observed".to_owned(),
                    source_id: None,
                    reason: None,
                    evidence_json: None,
                    session_id: None,
                },
            )
            .expect("global feedback");
        let inserted = keys(&options);
        assert_ne!(inserted.0, present.0, "global feedback invalidates search");
        assert_ne!(inserted.1, present.1, "global feedback invalidates pack");
        let append_fingerprint = global.feedback_events_fingerprint(&workspace_id).unwrap();
        global
            .execute_raw("UPDATE feedback_events SET signal = 'harmful'")
            .expect("same-count global feedback edit");
        let changed = keys(&options);
        assert_ne!(changed.0, inserted.0, "global row edits invalidate search");
        assert_ne!(changed.1, inserted.1, "global row edits invalidate pack");
        assert_eq!(
            global.feedback_events_fingerprint(&workspace_id).unwrap(),
            append_fingerprint
        );
        assert_eq!(global.total_workspace_generation().unwrap(), generation);
        assert_eq!(
            keys(&excluded),
            excluded_keys,
            "excluded global feedback is irrelevant"
        );
        #[cfg(feature = "lexical-bm25")]
        assert_global_publication_changes_daemon_keys(&options, &global, &workspace_id, &paths);
        // `assert_global_publication_changes_daemon_keys` publishes the local
        // workspace vector index, which legitimately changes the local-only
        // singleflight key; capture the post-publish baseline before withholding
        // the global feedback table.
        let excluded_after_local_publish = keys(&excluded);
        crate::core::search::simulate_ddl(
            &global,
            "ALTER TABLE feedback_events RENAME TO withheld_feedback_events",
            "daemon-global-feedback-withhold",
        )
        .expect("withhold global ledger");
        assert!(daemon_search_singleflight_key(&options, None, &[], None).is_none());
        assert!(daemon_pack_search_singleflight_key(&options, false, None).is_none());
        assert_eq!(keys(&excluded), excluded_after_local_publish);
        for policy in ["include_global = false", "participate = false"] {
            fs::write(
                workspace_path.join(".ee/config.toml"),
                format!("[memory]\n{policy}\n"),
            )
            .expect("disable global store in workspace policy");
            assert!(daemon_search_singleflight_key(&options, None, &[], None).is_some());
            assert!(daemon_pack_search_singleflight_key(&options, false, None).is_some());
        }
    }

    #[cfg(feature = "lexical-bm25")]
    fn assert_global_publication_changes_daemon_keys(
        options: &SearchOptions,
        global: &crate::db::DbConnection,
        workspace_id: &str,
        paths: &crate::core::global_store::GlobalStorePaths,
    ) {
        let mut request = options.clone();
        request.speed = SpeedMode::Default;
        request.source_mode = SearchSourceMode::Hybrid;
        publish_singleflight_workspace_index(
            &request.workspace_path,
            &crate::core::workspace::stable_workspace_id(&request.workspace_path),
        );
        let model = singleflight_test_model(serde_json::json!({
            "backend": "neural_local",
            "modelId": "potion-base-8m",
            "modelHash": "blake3:fixture-model",
            "dimension": 256,
        }));
        let keys = |options: &SearchOptions| {
            (
                daemon_search_singleflight_key(options, None, &[], Some(&model))
                    .map(|key| key.key_hash),
                daemon_pack_search_singleflight_key(options, false, Some(&model))
                    .map(|key| key.key_hash),
            )
        };
        insert_singleflight_memory(
            global,
            workspace_id,
            "mem_01J00000000000000000000094",
            "A global notebook for release verification",
        );
        let _selected = crate::core::index::install_test_hash_workspace_embedder(workspace_id);
        let rebuild = crate::core::index::IndexRebuildOptions {
            workspace_path: paths.root.clone(),
            database_path: Some(paths.database_path.clone()),
            index_dir: Some(paths.index_dir.clone()),
            dry_run: false,
        };
        let publish = || {
            let report = crate::core::index::rebuild_index(&rebuild).expect("publish global index");
            assert_eq!(
                report.status,
                crate::core::index::IndexRebuildStatus::Success
            );
        };
        assert_eq!(keys(&request), (None, None), "unpublished global vectors");
        publish();
        let original = keys(&request);
        assert!(original.0.is_some() && original.1.is_some());
        assert_eq!(original, keys(&request));
        let generation = global
            .total_workspace_generation()
            .expect("source generation");
        // Keep the displaced bytes alive so the replacement cannot reuse the inode.
        fs::rename(
            &paths.index_dir,
            paths.root.join("first-global-publication"),
        )
        .expect("displace first publication");
        publish();
        assert_eq!(global.total_workspace_generation().unwrap(), generation);
        let replacement = keys(&request);
        assert!(replacement.0.is_some() && replacement.1.is_some());
        assert_ne!(original.0, replacement.0);
        assert_ne!(original.1, replacement.1);

        request.strict_source_mode = true;
        assert_eq!(keys(&request), (None, None), "retained producer selection");
        request.strict_source_mode = false;
        fs::write(paths.index_dir.join("vector.fast.idx.wal"), b"mutable")
            .expect("mutable-index control");
        assert_eq!(keys(&request), (None, None));
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_quarantine_witness_covers_foreign_global_memory_in_the_same_store() {
        const MEMORY: &str = "mem_01J00000000000000000000094";
        const REVIEW: &str = "fq_01J00000000000000000000094";
        const CONTENT: &str = "Copper kestrel release validation requires integration checks.";
        let directory = tempfile::tempdir().expect("reader workspace");
        let workspace = fs::canonicalize(directory.path()).expect("canonical reader workspace");
        let owner = workspace.join("owner");
        fs::create_dir_all(workspace.join(".ee")).expect("reader state directory");
        fs::create_dir(&owner).expect("owner workspace");
        fs::write(
            workspace.join(".ee/config.toml"),
            "[memory]\ninclude_global = false\n",
        )
        .expect("disable separate global store");
        let database = workspace.join(".ee/ee.db");
        let index = workspace.join(".ee/index");
        let reader_id = crate::core::workspace::stable_workspace_id(&workspace);
        let owner_id = crate::core::workspace::stable_workspace_id(&owner);
        let connection =
            crate::db::DbConnection::open_file(&database).expect("shared source store");
        connection.migrate().expect("schema");
        for (id, path) in [(&reader_id, &workspace), (&owner_id, &owner)] {
            connection
                .insert_workspace(
                    id,
                    &crate::db::CreateWorkspaceInput {
                        path: path.display().to_string(),
                        name: None,
                    },
                )
                .expect("workspace binding");
        }
        insert_singleflight_memory(&connection, &owner_id, MEMORY, CONTENT);
        connection
            .add_memory_tags(MEMORY, &[crate::models::GLOBAL_MEMORY_SCOPE_TAG.to_owned()])
            .expect("share owner memory with global scope");
        connection.close().expect("close source writer");
        let _embedder = crate::core::index::install_test_hash_workspace_embedder(&reader_id);
        let rebuilt = crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
            workspace_path: workspace.clone(),
            database_path: Some(database.clone()),
            index_dir: Some(index.clone()),
            dry_run: false,
        })
        .expect("build reader index");
        assert_eq!(
            rebuilt.status,
            crate::core::index::IndexRebuildStatus::Success
        );
        assert_eq!(rebuilt.memories_indexed, 1);
        let connection =
            crate::db::DbConnection::open_file(&database).expect("shared source writer");
        let (mut options, kind, filters) = singleflight_search_parts(&workspace, CONTENT, 5);
        options.memory_scope = MemoryScope::Global;
        options.no_global = true;
        options.relevance_floor = Some(0.0);
        options.strict_source_mode = true;
        options.as_of = Some(chrono::Utc::now() + chrono::Duration::hours(1));
        let generations = (
            connection.get_workspace_generation(&reader_id).unwrap(),
            connection.get_workspace_generation(&owner_id).unwrap(),
        );
        let jobs = (
            connection.list_search_index_jobs(&reader_id, None).unwrap(),
            connection.list_search_index_jobs(&owner_id, None).unwrap(),
        );
        let metadata = fs::read(index.join("meta.json")).expect("published reader index");
        let assert_sources_unchanged = || {
            assert_eq!(
                (
                    connection.get_workspace_generation(&reader_id).unwrap(),
                    connection.get_workspace_generation(&owner_id).unwrap(),
                ),
                generations,
                "pending review is separate from indexed source generations"
            );
            assert_eq!(
                (
                    connection.list_search_index_jobs(&reader_id, None).unwrap(),
                    connection.list_search_index_jobs(&owner_id, None).unwrap(),
                ),
                jobs,
                "review-only changes must not create or consume index jobs"
            );
            assert_eq!(fs::read(index.join("meta.json")).unwrap(), metadata);
            let status =
                crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                    workspace_path: workspace.clone(),
                    database_path: Some(database.clone()),
                    index_dir: Some(index.clone()),
                })
                .expect("reader index status");
            assert_eq!(status.health, crate::core::index::IndexHealth::Ready);
            assert_eq!(status.db_generation, generations.0);
            assert_eq!(status.index_generation, generations.0);
            assert!(
                connection
                    .list_feedback_quarantine(&reader_id, None)
                    .unwrap()
                    .is_empty(),
                "the held memory belongs to a different workspace in this same store"
            );
        };
        let keys = || {
            (
                daemon_search_singleflight_key(&options, kind.as_deref(), &filters, None)
                    .expect("search witness")
                    .key_hash,
                daemon_pack_search_singleflight_key(&options, false, None)
                    .expect("pack witness")
                    .key_hash,
            )
        };
        let retrieve = || {
            let (handoff, codes) = run_daemon_pack_search(&options, None, None, false, true);
            assert!(codes.is_empty(), "{codes:?}");
            let handoff = handoff.expect("global-scope pack retrieval");
            assert!(handoff.snapshot_matches(&options, &connection));
            handoff
        };
        let searchable = || {
            let (run, _) = run_daemon_search(&options, kind.as_deref(), &filters, None, None, true)
                .expect("global-scope daemon search");
            run.report.results.iter().any(|hit| hit.doc_id == MEMORY)
        };
        let before = retrieve();
        assert!(before.report.results.iter().any(|hit| hit.doc_id == MEMORY));
        assert!(
            searchable(),
            "the foreign owner memory is admitted before review"
        );
        let before_keys = keys();
        assert_sources_unchanged();

        connection
            .insert_feedback_quarantine(
                REVIEW,
                &crate::db::CreateFeedbackQuarantineInput {
                    workspace_id: owner_id.clone(),
                    source_id: "agent:foreign-global-review".to_owned(),
                    target_type: "memory".to_owned(),
                    target_id: MEMORY.to_owned(),
                    signal: "harmful".to_owned(),
                    weight: 1.0,
                    source_type: "outcome_observed".to_owned(),
                    proposed_event_id: None,
                    recorded_at: "2026-11-26T00:00:00Z".to_owned(),
                    reason: "pending owner review".to_owned(),
                    event_reason: None,
                    evidence_json: None,
                    session_id: None,
                    raw_event_hash: format!("blake3:{}", "a".repeat(64)),
                },
            )
            .expect("hold in the foreign owner's workspace");
        let held_keys = keys();
        assert_ne!(
            held_keys.0, before_keys.0,
            "search must bind the foreign owner's hold"
        );
        assert_ne!(
            held_keys.1, before_keys.1,
            "pack must bind the foreign owner's hold"
        );
        assert!(!before.snapshot_matches(&options, &connection));
        let held = retrieve();
        assert!(!held.report.results.iter().any(|hit| hit.doc_id == MEMORY));
        assert!(
            !searchable(),
            "fresh search must honor the foreign owner's hold"
        );
        assert_sources_unchanged();

        assert!(
            connection
                .update_feedback_quarantine_status(REVIEW, "released", Some("operator"), None)
                .expect("release owner review")
        );
        let released_keys = keys();
        assert_ne!(released_keys.0, held_keys.0, "release must refresh search");
        assert_ne!(
            released_keys.1, held_keys.1,
            "release must refresh pack retrieval"
        );
        assert!(
            !held.snapshot_matches(&options, &connection),
            "the previously omitted foreign memory needs a fresh candidate set"
        );
        let released = retrieve();
        assert!(
            released
                .report
                .results
                .iter()
                .any(|hit| hit.doc_id == MEMORY)
        );
        assert!(
            searchable(),
            "fresh search must restore the released foreign memory"
        );
        assert_sources_unchanged();
    }

    /// bd-d67os.9: requests that share a search get what an uncoalesced
    /// request gets, and each records its own retrieval audit, as that many
    /// uncoalesced requests would. Whether the requests below overlap depends
    /// on scheduling; neither property does.
    #[test]
    fn coalesced_daemon_searches_return_the_uncoalesced_result_and_audit_each_request() {
        let (_workspace, workspace_path, connection, _workspace_id) =
            singleflight_search_fixture("Daemon singleflight coalescing parity memory");
        let (options, kind, filters) =
            singleflight_search_parts(&workspace_path, "singleflight coalescing parity", 5);
        start_clear_of_a_minute_boundary();
        let executed = || {
            connection
                .list_audit_by_action(crate::db::audit_actions::SEARCH_EXECUTED, None)
                .expect("audit rows")
                .len()
        };
        let before = executed();
        let (baseline, codes) =
            run_daemon_search(&options, kind.as_deref(), &filters, None, None, false)
                .expect("uncoalesced search");
        assert!(codes.is_empty(), "{codes:?}");
        assert!(
            !baseline.report.results.is_empty(),
            "the fixture memory must be found"
        );
        assert_eq!(
            executed(),
            before + 1,
            "one audit for the uncoalesced search"
        );
        let expected = results_without_reference_time(&baseline.report.results);

        const REQUESTS: usize = 4;
        let barrier = std::sync::Barrier::new(REQUESTS);
        let runs: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = (0..REQUESTS)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        run_daemon_search(&options, kind.as_deref(), &filters, None, None, true)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("search thread"))
                .collect()
        });
        for run in runs {
            let (run, _codes) = run.expect("coalesced search");
            assert_eq!(
                results_without_reference_time(&run.report.results),
                expected
            );
            let request_totals = run
                .performance
                .timings()
                .filter(|(name, _)| *name == "search::requestTotal")
                .count();
            assert_eq!(request_totals, 1, "each request closes one request span");
        }
        assert_eq!(
            executed(),
            before + 1 + REQUESTS,
            "every coalesced request records its own audit"
        );
    }

    /// bd-d67os.9: identical concurrent pack retrievals hand each request a
    /// handoff its client accepts, holding what an uncoalesced retrieval
    /// returns, and a pack retrieval never shares a search's key. Client
    /// validation remains necessary if feedback changes after the daemon
    /// captured its key: a handoff taken before the write no longer validates.
    #[test]
    fn coalesced_daemon_pack_searches_return_handoffs_the_client_accepts() {
        let (_workspace, workspace_path, connection, workspace_id) =
            singleflight_search_fixture("Release provenance requires verified checksums.");
        fs::write(
            workspace_path.join(".ee/config.toml"),
            "[memory]\ninclude_global = false\n",
        )
        .expect("workspace-only retrieval");
        connection
            .insert_search_index_job(
                "sidx_01J00000000000000000000091",
                &crate::db::CreateSearchIndexJobInput {
                    workspace_id: workspace_id.clone(),
                    job_type: crate::db::SearchIndexJobType::SingleDocument,
                    document_source: Some("memory".to_owned()),
                    document_id: Some("mem_01J00000000000000000000091".to_owned()),
                    documents_total: 1,
                },
            )
            .expect("queued source publication");
        let (options, _, _, _) = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace_path,
            "sourceMode": "lexical_only",
            "strictSourceMode": true,
            "relevanceFloor": 0.0,
            "requireCachedLocalEmbedder": false,
        }))
        .expect("pack params")
        .into_search_parts(&workspace_path.display().to_string())
        .expect("pack parts");
        start_clear_of_a_minute_boundary();

        let pack_key = |require_cached_local: bool| {
            daemon_pack_search_singleflight_key(&options, require_cached_local, None)
                .expect("an initialized store yields a key")
                .key_hash
        };
        let search_key = daemon_search_singleflight_key(&options, None, &[], None)
            .expect("an initialized store yields a key")
            .key_hash;
        assert_eq!(pack_key(false), pack_key(false), "identical requests share");
        assert_ne!(pack_key(false), search_key, "never a search's key");
        assert_ne!(
            pack_key(false),
            pack_key(true),
            "the cached-model requirement"
        );

        let (baseline, codes) = run_daemon_pack_search(&options, None, None, false, false);
        let baseline = baseline.expect("uncoalesced pack retrieval");
        assert!(codes.is_empty(), "{codes:?}");
        assert!(
            !baseline.report.results.is_empty(),
            "the fixture memory must be found"
        );
        let expected = results_without_reference_time(&baseline.report.results);

        const REQUESTS: usize = 4;
        let barrier = std::sync::Barrier::new(REQUESTS);
        let retrievals: Vec<_> = thread::scope(|scope| {
            let handles: Vec<_> = (0..REQUESTS)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        run_daemon_pack_search(&options, None, None, false, true)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("pack thread"))
                .collect()
        });
        let mut handoffs = Vec::with_capacity(REQUESTS);
        for (handoff, _codes) in retrievals {
            let handoff = handoff.expect("coalesced pack retrieval");
            assert_eq!(
                results_without_reference_time(&handoff.report.results),
                expected
            );
            assert!(handoff.matches_request(&options), "names its request");
            assert!(
                handoff.snapshot_matches(&options, &connection),
                "validates against the store"
            );
            handoffs.push(handoff);
        }

        connection
            .insert_feedback_event(
                "fb_01J00000000000000000000091",
                &crate::db::CreateFeedbackEventInput {
                    workspace_id,
                    target_type: "memory".to_owned(),
                    target_id: "mem_01J00000000000000000000091".to_owned(),
                    signal: "harmful".to_owned(),
                    weight: 1.0,
                    source_type: "outcome_observed".to_owned(),
                    source_id: None,
                    reason: None,
                    evidence_json: None,
                    session_id: None,
                },
            )
            .expect("feedback after the retrievals");
        assert!(
            handoffs
                .iter()
                .all(|handoff| !handoff.snapshot_matches(&options, &connection)),
            "a handoff taken before a feedback write must not validate after it"
        );
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_review_holds_invalidate_keys_and_refill_pack_handoffs() {
        let (_workspace, workspace_path, connection, workspace_id) =
            singleflight_search_fixture("Release provenance requires verified checksums.");
        let memory_ids = [
            "mem_01J00000000000000000000091",
            "mem_01J00000000000000000000092",
        ];
        insert_singleflight_memory(
            &connection,
            &workspace_id,
            memory_ids[1],
            "Release provenance includes verified checksums and manifests.",
        );
        fs::write(
            workspace_path.join(".ee/config.toml"),
            "[memory]\ninclude_global = false\n",
        )
        .unwrap();
        for (ordinal, memory_id) in memory_ids.iter().enumerate() {
            connection
                .insert_search_index_job(
                    &format!("sidx_{:026}", ordinal + 401),
                    &crate::db::CreateSearchIndexJobInput {
                        workspace_id: workspace_id.clone(),
                        job_type: crate::db::SearchIndexJobType::SingleDocument,
                        document_source: Some("memory".to_owned()),
                        document_id: Some((*memory_id).to_owned()),
                        documents_total: 1,
                    },
                )
                .unwrap();
        }
        let (mut options, _, _, _) = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace_path,
            "sourceMode": "lexical_only",
            "strictSourceMode": true,
            "relevanceFloor": 0.0,
            "limit": 1,
            "requireCachedLocalEmbedder": false,
        }))
        .unwrap()
        .into_search_parts(&workspace_path.display().to_string())
        .unwrap();
        options.no_global = true;
        let keys = || {
            (
                daemon_search_singleflight_key(&options, None, &[], None)
                    .expect("search authority")
                    .key_hash,
                daemon_pack_search_singleflight_key(&options, false, None)
                    .expect("pack authority")
                    .key_hash,
            )
        };
        let retrieve = || {
            run_daemon_pack_search(&options, None, None, false, true)
                .0
                .expect("complete source retrieval")
        };
        let baseline_keys = keys();
        let generation = connection.total_workspace_generation().unwrap();
        let feedback = connection
            .feedback_events_fingerprint(&workspace_id)
            .unwrap();
        let mut previous = retrieve();
        assert_eq!(previous.report.results.len(), 1);
        let first_id = previous.report.results[0].doc_id.clone();
        assert!(previous.snapshot_matches(&options, &connection));

        for (ordinal, status) in ["rejected", "released"].into_iter().enumerate() {
            let quarantine_id = format!("fq_{:026}", ordinal + 401);
            connection
                .insert_feedback_quarantine(
                    &quarantine_id,
                    &crate::db::CreateFeedbackQuarantineInput {
                        workspace_id: workspace_id.clone(),
                        source_id: "test-review-source".to_owned(),
                        target_type: "memory".to_owned(),
                        target_id: first_id.clone(),
                        signal: "harmful".to_owned(),
                        weight: 1.0,
                        source_type: "outcome_observed".to_owned(),
                        proposed_event_id: None,
                        recorded_at: "2026-01-01T00:00:00Z".to_owned(),
                        reason: "pending review fixture".to_owned(),
                        event_reason: None,
                        evidence_json: None,
                        session_id: None,
                        raw_event_hash: format!("blake3:{}", "a".repeat(64)),
                    },
                )
                .unwrap();
            let held_keys = keys();
            assert_ne!(
                held_keys.0, baseline_keys.0,
                "pending hold invalidates search"
            );
            assert_ne!(
                held_keys.1, baseline_keys.1,
                "pending hold invalidates pack"
            );
            assert!(!previous.snapshot_matches(&options, &connection));
            let held = retrieve();
            assert!(held.snapshot_matches(&options, &connection));
            assert_eq!(
                held.report.results.len(),
                1,
                "refill beyond the held top hit"
            );
            assert_ne!(held.report.results[0].doc_id, first_id);
            let (canonical, _) = run_daemon_search(&options, None, &[], None, None, false).unwrap();
            assert_eq!(canonical.report.results.len(), 1);
            assert_eq!(
                canonical.report.results[0].doc_id,
                held.report.results[0].doc_id
            );
            assert_eq!(connection.total_workspace_generation().unwrap(), generation);
            assert_eq!(
                connection
                    .feedback_events_fingerprint(&workspace_id)
                    .unwrap(),
                feedback,
                "quarantined feedback never entered the accepted ledger"
            );

            assert!(
                connection
                    .update_feedback_quarantine_status(
                        &quarantine_id,
                        status,
                        Some("test-reviewer"),
                        None,
                    )
                    .unwrap()
            );
            let restored_keys = keys();
            assert_ne!(restored_keys.0, held_keys.0, "review invalidates search");
            assert_ne!(restored_keys.1, held_keys.1, "review invalidates pack");
            assert_eq!(restored_keys, baseline_keys, "no pending holds remain");
            assert!(!held.snapshot_matches(&options, &connection));
            previous = retrieve();
            assert!(previous.snapshot_matches(&options, &connection));
            assert_eq!(previous.report.results.len(), 1);
            assert_eq!(previous.report.results[0].doc_id, first_id);
            assert_eq!(connection.total_workspace_generation().unwrap(), generation);
            assert_eq!(
                connection
                    .feedback_events_fingerprint(&workspace_id)
                    .unwrap(),
                feedback
            );
        }

        // Withhold the review table on a store that only key reads have
        // touched. The rename is DDL, and on the store above, after its
        // searches and pack retrievals, it failed with "database is busy
        // (snapshot conflict on pages: )" (pinned dispatch C53b at
        // 33d4af894). The same rename after key reads alone succeeds, as in
        // daemon_search_singleflight_keys_track_global_feedback.
        let (_other, other_path, other_db, _) =
            singleflight_search_fixture("Separate review authority fixture");
        let (mut other_options, _, _) = singleflight_search_parts(&other_path, "review", 5);
        other_options.no_global = true;
        assert!(daemon_search_singleflight_key(&other_options, None, &[], None).is_some());
        assert!(daemon_pack_search_singleflight_key(&other_options, false, None).is_some());
        crate::core::search::simulate_ddl(
            &other_db,
            "ALTER TABLE feedback_quarantine RENAME TO withheld_review_holds",
            "daemon-review-holds-withhold",
        )
        .unwrap();
        assert!(daemon_search_singleflight_key(&other_options, None, &[], None).is_none());
        assert!(daemon_pack_search_singleflight_key(&other_options, false, None).is_none());
    }

    #[test]
    fn daemon_search_request_v2_accepts_exact_integral_decimal_limits() {
        let workspace = tempfile::tempdir().expect("tempdir");
        for (raw, expected) in [
            ("1", 1_u32),
            ("1.0", 1_u32),
            ("1e0", 1_u32),
            ("4294967295.0", u32::MAX),
        ] {
            let mut value = serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "release",
                "workspacePath": workspace.path()
            });
            value["limit"] = serde_json::from_str(raw).expect("exact numeric fixture");
            let params = DaemonSearchParams::from_value(&value)
                .unwrap_or_else(|error| panic!("limit {raw} must decode: {error}"));
            assert_eq!(params.limit, expected, "limit {raw}");
        }
    }

    #[test]
    fn daemon_search_request_v2_rejects_non_u32_limits() {
        let workspace = tempfile::tempdir().expect("tempdir");
        for raw in ["-1", "1.5", "4294967296", "1e400"] {
            let mut value = serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "release",
                "workspacePath": workspace.path()
            });
            value["limit"] = serde_json::from_str(raw).expect("exact numeric fixture");
            assert!(
                DaemonSearchParams::from_value(&value).is_err(),
                "limit {raw} must be rejected"
            );
        }
    }

    #[test]
    fn daemon_search_request_v2_accepts_only_published_enum_spellings() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let workspace_id = workspace.path().display().to_string();
        let base = serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace.path(),
            "speed": "default",
            "dedupe": "doc_id",
            "sourceMode": "hybrid",
            "memoryScope": "swarm"
        });

        for (field, canonical) in [
            ("speed", "quality"),
            ("dedupe", "mi"),
            ("sourceMode", "lexical_only"),
            ("memoryScope", "workspace"),
        ] {
            let mut value = base.clone();
            value[field] = serde_json::json!(canonical);
            DaemonSearchParams::from_value(&value)
                .expect("canonical request shape")
                .into_search_parts(&workspace_id)
                .unwrap_or_else(|error| panic!("canonical {field}={canonical:?}: {error}"));
        }

        for (field, noncanonical) in [
            ("speed", " Quality "),
            ("dedupe", "doc-id"),
            ("sourceMode", "lexical"),
            ("sourceMode", "Semantic_Only"),
            ("memoryScope", " SWARM "),
        ] {
            let mut value = base.clone();
            value[field] = serde_json::json!(noncanonical);
            let error = DaemonSearchParams::from_value(&value)
                .expect("string enum request shape")
                .into_search_parts(&workspace_id)
                .expect_err("noncanonical wire enum must be rejected");
            assert!(
                !error.is_empty(),
                "empty error for {field}={noncanonical:?}"
            );
        }
    }

    #[test]
    fn dispatch_search_binds_params_to_authorized_workspace() {
        let response = dispatch(&search_request(serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": "/tmp/a-different-workspace"
        })));
        assert_eq!(
            response.error.as_ref().map(|error| error.code.as_str()),
            Some(DAEMON_SEARCH_PARAMS_INVALID_CODE)
        );
    }

    #[test]
    fn dispatch_write_binds_params_to_authorized_workspace() {
        // The envelope `workspace_id` is authorized, but `params.workspacePath`
        // addresses a different real workspace. `params.workspacePath` selects
        // the database the write lands in, so it must be refused before the
        // write is routed — the same binding `dispatch_search` enforces above.
        let temp = tempfile::tempdir().expect("tempdir");
        let authorized = temp.path().join("authorized");
        let other = temp.path().join("other");
        fs::create_dir_all(authorized.join(".ee")).expect("authorized workspace");
        fs::create_dir_all(other.join(".ee")).expect("other workspace");

        let mut request = DaemonRequest::new(
            "req-write-binding-001",
            TEST_AGENT_ID,
            METHOD_WRITE,
            serde_json::json!({
                "workspacePath": other,
                "content": "an off-workspace daemon write must be refused"
            }),
        );
        request.workspace_id = Some(authorized.display().to_string());

        let response = dispatch_write(&request, None);
        let error = response
            .error
            .as_ref()
            .expect("off-workspace write refused");
        assert_eq!(error.code.as_str(), DAEMON_WRITE_PARAMS_INVALID_CODE);
        // Assert the specific reason: `workspacePath` and `content` are the only
        // required params, so a generic parse failure here would otherwise let
        // this test pass without ever exercising the binding.
        assert!(
            error
                .message
                .contains("must identify the authorized envelope"),
            "expected the workspace-binding refusal, got: {}",
            error.message
        );
    }

    #[cfg(unix)]
    #[test]
    fn daemon_search_paths_are_canonical_and_workspace_contained() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let state_dir = workspace.join(".ee");
        fs::create_dir_all(&state_dir).expect("workspace state dir");
        let workspace_alias = temp.path().join("workspace-alias");
        std::os::unix::fs::symlink(&workspace, &workspace_alias).expect("workspace symlink");

        let params = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace_alias,
            "databasePath": workspace.join(".ee/ee.db"),
            "indexDir": workspace.join(".ee/index")
        }))
        .expect("strict params");
        let (options, _, _, _) = params
            .into_search_parts(&workspace.display().to_string())
            .expect("canonical aliases inside the workspace are accepted");
        assert_eq!(
            options.workspace_path,
            fs::canonicalize(&workspace).unwrap()
        );
        assert_eq!(options.database_path, Some(workspace.join(".ee/ee.db")));
        assert_eq!(options.index_dir, Some(workspace.join(".ee/index")));
    }

    #[cfg(unix)]
    #[test]
    fn daemon_search_rejects_symlink_escape_for_database_and_index() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let state_dir = workspace.join(".ee");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&state_dir).expect("workspace state dir");
        fs::create_dir_all(&outside).expect("outside dir");
        let escape = state_dir.join("escape");
        std::os::unix::fs::symlink(&outside, &escape).expect("escape symlink");

        for (field, escaped_path) in [
            ("databasePath", escape.join("ee.db")),
            ("indexDir", escape.clone()),
        ] {
            let mut value = serde_json::json!({
                "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
                "query": "release",
                "workspacePath": workspace
            });
            value[field] = serde_json::json!(escaped_path);
            let params = DaemonSearchParams::from_value(&value).expect("strict params");
            let error = params
                .into_search_parts(&workspace.display().to_string())
                .expect_err("symlink escape must be rejected");
            assert!(error.contains("must remain inside the canonical workspace"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn daemon_search_rejects_dangling_final_symlink() {
        let temp = tempfile::tempdir().expect("tempdir");
        let workspace = temp.path().join("workspace");
        let state_dir = workspace.join(".ee");
        fs::create_dir_all(&state_dir).expect("workspace state dir");
        let dangling = state_dir.join("ee.db");
        std::os::unix::fs::symlink(temp.path().join("outside-missing.db"), &dangling)
            .expect("dangling database symlink");

        let params = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace,
            "databasePath": dangling
        }))
        .expect("strict params");
        let error = params
            .into_search_parts(&workspace.display().to_string())
            .expect_err("dangling final symlink must be rejected");
        assert!(error.contains("must not identify a dangling symbolic link"));
    }

    #[test]
    fn daemon_search_result_rejects_schema_and_field_drift() {
        let canonical = serde_json::json!({
            "schema": crate::models::RESPONSE_SCHEMA_V2,
            "success": true,
            "data": {
                "command": "search",
                "status": "no_results",
                "embed_backend": "hash_fallback",
                "query": "release",
                "request": {},
                "scopeStats": {},
                "results": [],
                "consensus": [],
                "conflicts": [],
                "resultCount": 0,
                "elapsedMs": 1.0,
                "metrics": {},
                "rerank": {
                    "schema": "ee.rerank_posture.v1",
                    "mode": "fusion_only",
                    "configured": "off",
                    "topK": 0,
                    "rerankScoreCount": 0,
                    "scoreKind": "rrf_fused",
                    "available": false,
                    "degradedCode": null,
                    "advisory": null,
                    "advisorySummary": {
                        "scope": "response",
                        "permanent": null,
                        "distinctCount": 0,
                        "emittedCount": 0,
                        "suppressedCount": 0,
                        "sessionOccurrenceCount": 0,
                        "sessionSuppressedCount": 0
                    }
                },
                "profileRuntime": {},
                "errors": [],
                "degraded": []
            },
            "degraded": []
        });
        let base = serde_json::json!({
            "schema": DAEMON_SEARCH_RESPONSE_SCHEMA_V3,
            "response": canonical.clone(),
            "human": "Search results\n",
            "reuseContract": {
                "daemonProcess": "long_lived",
                "defaultSearchEmbedder": "process_scoped",
                "searchIndex": "per_request"
            },
            "timing": {
                "daemonTotal": {
                    "elapsedMs": 2.0,
                    "elapsedMsBucket": "1_9ms",
                    "nondeterministic": true
                },
                "embedderPreparation": null,
                "indexOpen": null,
                "query": null
            }
        });
        let renderings = DaemonSearchResult::from_value(base.clone())
            .expect("valid daemon search result")
            .into_renderings()
            .expect("validated daemon search diagnostics must remain serializable");
        assert_eq!(
            renderings.reuse_contract, base["reuseContract"],
            "validated reuse contract must survive CLI rendering conversion"
        );
        assert_eq!(
            renderings.timing, base["timing"],
            "validated timing must survive CLI rendering conversion"
        );

        let mut resident = base.clone();
        resident["schema"] = serde_json::json!(DAEMON_SEARCH_RESPONSE_SCHEMA_V4);
        resident["reuseContract"] = serde_json::to_value(DaemonSearchReuseContract::default())
            .expect("resident reuse contract serializes");
        let current = DaemonSearchResult::from_value(resident.clone())
            .expect("generation-scoped reuse contract is supported")
            .into_renderings()
            .expect("resident contract remains serializable");
        assert_eq!(current.reuse_contract, resident["reuseContract"]);
        let mut mismatched = resident.clone();
        mismatched["schema"] = serde_json::json!(DAEMON_SEARCH_RESPONSE_SCHEMA_V3);
        assert!(DaemonSearchResult::from_value(mismatched).is_err());
        let mut mismatched = base.clone();
        mismatched["schema"] = serde_json::json!(DAEMON_SEARCH_RESPONSE_SCHEMA_V4);
        assert!(DaemonSearchResult::from_value(mismatched).is_err());
        for (field, value) in [
            ("searchIndex", "process_scoped_without_invalidation"),
            ("searchIndexAdmission", "never"),
            ("searchIndexUncached", "none"),
        ] {
            let mut invalid = resident.clone();
            invalid["reuseContract"][field] = serde_json::json!(value);
            assert!(DaemonSearchResult::from_value(invalid).is_err());
        }

        let mut degradation_drift = base.clone();
        degradation_drift["response"]["degraded"] = serde_json::json!([{
            "code": "rerank_model_unavailable",
            "severity": "info",
            "message": "reranker unavailable",
            "unexpected": true
        }]);
        assert!(DaemonSearchResult::from_value(degradation_drift).is_err());

        let mut wrong_schema = base.clone();
        wrong_schema["schema"] = serde_json::json!("ee.daemon.search.response.v1");
        assert!(DaemonSearchResult::from_value(wrong_schema).is_err());

        let mut unknown_field = base;
        unknown_field["unexpected"] = serde_json::json!(true);
        assert!(DaemonSearchResult::from_value(unknown_field).is_err());

        let mut nested_drift = serde_json::json!({
            "schema": DAEMON_SEARCH_RESPONSE_SCHEMA_V3,
            "response": canonical,
            "human": "Search results\n",
            "reuseContract": {
                "daemonProcess": "long_lived",
                "defaultSearchEmbedder": "process_scoped",
                "searchIndex": "per_request"
            },
            "timing": {
                "daemonTotal": {
                    "elapsedMs": 2.0,
                    "elapsedMsBucket": "1_9ms",
                    "nondeterministic": true
                },
                "embedderPreparation": null,
                "indexOpen": null,
                "query": null
            }
        });
        nested_drift["response"]["data"]["unknown"] = serde_json::json!(true);
        assert!(DaemonSearchResult::from_value(nested_drift).is_err());
    }

    #[test]
    fn daemon_search_uint64_conversion_is_exact_and_bounded() {
        assert_eq!(DAEMON_SEARCH_UINT64_INSTANCE_POINTERS.len(), 39);
        for (value, expected) in [
            (serde_json::json!(0), 0),
            (serde_json::json!(1.0), 1),
            (serde_json::json!(1e3), 1_000),
            (
                serde_json::json!(18_446_744_073_709_549_568.0),
                18_446_744_073_709_550_000,
            ),
            (serde_json::json!(u64::MAX), u64::MAX),
        ] {
            assert_eq!(json_number_to_u64(&value), Some(expected), "{value}");
        }

        for (raw, expected) in [
            ("18446744073709551615.0", u64::MAX),
            ("18446744073709551614.0", u64::MAX - 1),
            ("184467440737095516150e-1", u64::MAX),
        ] {
            let value: serde_json::Value =
                serde_json::from_str(raw).expect("exact decimal fixture must parse");
            assert_eq!(json_number_to_u64(&value), Some(expected), "{raw}");
        }

        let over_u64: serde_json::Value = serde_json::from_str("18446744073709551616")
            .expect("over-u64 JSON number must parse for contract validation");
        let over_u64_decimal: serde_json::Value = serde_json::from_str("18446744073709551616.0")
            .expect("over-u64 decimal fixture must parse");
        let near_boundary_fraction: serde_json::Value =
            serde_json::from_str("18446744073709551614.5")
                .expect("near-boundary fractional fixture must parse");
        for value in [
            serde_json::json!(-1),
            serde_json::json!(1.5),
            over_u64,
            over_u64_decimal,
            near_boundary_fraction,
            serde_json::json!("1"),
        ] {
            assert_eq!(json_number_to_u64(&value), None, "{value}");
        }
        for unrepresentable in ["NaN", "Infinity", "-Infinity"] {
            assert!(
                serde_json::from_str::<serde_json::Value>(unrepresentable).is_err(),
                "nonfinite JSON number must fail before uint64 conversion: {unrepresentable}"
            );
        }
        let huge_finite: serde_json::Value = serde_json::from_str("1e400")
            .expect("arbitrary-precision JSON must preserve huge finite numbers");
        assert_eq!(
            json_number_to_u64(&huge_finite),
            None,
            "finite values outside uint64 must fail conversion"
        );
    }

    #[test]
    fn daemon_search_performance_preserves_canonical_in_process_report() {
        let report = permanent_reranker_advisory_report();
        let trace = SearchPerformanceTrace::default();
        let canonical =
            report.performance_explain_json_with_trace(SpeedMode::Default, false, &trace);
        let timing = DaemonSearchTiming::from_trace(Duration::from_millis(2), &trace);
        let mut advisory_session = SearchAdvisorySession::default();
        let encoded = serde_json::to_value(DaemonSearchResult::from_report(
            &report,
            false,
            TEST_WORKSPACE_ID,
            &mut advisory_session,
            timing,
            Some(canonical.clone()),
        ))
        .expect("daemon search result must encode");

        assert_eq!(
            encoded["performance"], canonical,
            "daemon transport must carry the in-process canonical performance payload unchanged"
        );
        let renderings = DaemonSearchResult::from_value(encoded)
            .expect("canonical performance response must validate")
            .into_renderings()
            .expect("validated performance response must remain serializable");
        assert_eq!(
            renderings.performance.as_ref(),
            Some(&canonical),
            "client decoding must preserve every canonical performance field"
        );
    }

    #[test]
    fn daemon_search_performance_strict_v3_rejects_raw_text_and_type_drift() {
        let report = stale_index_advisory_report(108, 1);
        let trace = SearchPerformanceTrace::default();
        let canonical =
            report.performance_explain_json_with_trace(SpeedMode::Default, false, &trace);
        assert!(
            canonical["data"]["fallbacks"]
                .as_array()
                .is_some_and(|fallbacks| !fallbacks.is_empty()),
            "fixture must exercise the strict fallback item validator"
        );
        let timing = DaemonSearchTiming::from_trace(Duration::from_millis(2), &trace);
        let mut advisory_session = SearchAdvisorySession::default();
        let encoded = serde_json::to_value(DaemonSearchResult::from_report(
            &report,
            false,
            TEST_WORKSPACE_ID,
            &mut advisory_session,
            timing,
            Some(canonical),
        ))
        .expect("daemon search result must encode");
        DaemonSearchResult::from_value(encoded.clone())
            .expect("canonical strict-v3 performance payload must validate");

        let mut raw_text = encoded.clone();
        raw_text["performance"]["data"]["query"]["rawText"] = serde_json::json!("release secret");
        assert!(
            DaemonSearchResult::from_value(raw_text).is_err(),
            "strict v3 must reject raw query text even when all required fields remain"
        );

        let mut query_type_drift = encoded.clone();
        query_type_drift["performance"]["data"]["query"]["lengthBytes"] = serde_json::json!("7");
        assert!(DaemonSearchResult::from_value(query_type_drift).is_err());

        let mut plan_type_drift = encoded.clone();
        plan_type_drift["performance"]["data"]["queryPlan"]["usesEmbeddings"] =
            serde_json::json!("false");
        assert!(DaemonSearchResult::from_value(plan_type_drift).is_err());

        let mut read_type_drift = encoded.clone();
        read_type_drift["performance"]["data"]["dbReads"]["memoryReads"] = serde_json::json!(-1);
        assert!(DaemonSearchResult::from_value(read_type_drift).is_err());

        let mut profile_nested_drift = encoded.clone();
        profile_nested_drift["performance"]["data"]["profileRuntime"]["budgets"]["search"]["unexpected"] =
            serde_json::json!(1);
        assert!(DaemonSearchResult::from_value(profile_nested_drift).is_err());

        let mut search_type_drift = encoded.clone();
        search_type_drift["performance"]["data"]["search"]["returnedHits"] = serde_json::json!("1");
        assert!(DaemonSearchResult::from_value(search_type_drift).is_err());

        let mut timing_nested_drift = encoded.clone();
        timing_nested_drift["performance"]["data"]["search"]["elapsed"]["nondeterministic"] =
            serde_json::json!(false);
        assert!(DaemonSearchResult::from_value(timing_nested_drift).is_err());

        let mut fallback_type_drift = encoded.clone();
        fallback_type_drift["performance"]["data"]["fallbacks"][0]["sources"] =
            serde_json::json!([7]);
        assert!(DaemonSearchResult::from_value(fallback_type_drift).is_err());

        let mut redaction_value_drift = encoded;
        redaction_value_drift["performance"]["data"]["redaction"]["safeFields"] =
            serde_json::json!(["counts"]);
        assert!(DaemonSearchResult::from_value(redaction_value_drift).is_err());
    }

    fn read_framed_daemon_response(stream: &mut UnixStream) -> DaemonResponse {
        use std::io::Read;

        let mut prefix = [0_u8; 4];
        stream
            .read_exact(&mut prefix)
            .expect("length prefix must arrive");
        let announced = u32::from_be_bytes(prefix) as usize;
        let mut body = vec![0_u8; announced];
        stream.read_exact(&mut body).expect("body must arrive");
        serde_json::from_slice(&body).expect("body must parse as daemon response")
    }

    #[test]
    fn client_deadline_preserves_buffered_response_after_peer_closes() {
        use std::io::Read;

        let (mut server, mut client) = UnixStream::pair().expect("socketpair");
        let deadline = Instant::now() + Duration::from_secs(2);
        set_client_deadline(&client, deadline).expect("install initial deadline");
        let response = DaemonResponse::ok(
            "req-buffered-reply",
            TEST_AGENT_ID,
            None,
            serde_json::json!({"reply": "complete before peer close"}),
        );
        write_response(&mut server, &response).expect("write complete response");
        drop(server);

        set_client_deadline(&client, deadline).expect("refresh after peer close");
        assert_eq!(read_framed_daemon_response(&mut client), response);
        set_client_deadline(&client, deadline).expect("refresh at EOF");
        assert_eq!(client.read(&mut [0_u8; 1]).expect("read EOF"), 0);
        assert!(matches!(
            set_client_deadline(&client, Instant::now()),
            Err(ClientError::DeadlineExceeded)
        ));
    }

    #[test]
    fn client_connection_socket_preserves_nonblocking_and_descriptor_flags() {
        let stream = nonblocking_client_socket().expect("create client socket");
        assert!(
            rustix::fs::fcntl_getfl(&stream)
                .expect("socket status flags")
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
        assert!(
            rustix::io::fcntl_getfd(&stream)
                .expect("descriptor flags")
                .contains(rustix::io::FdFlags::CLOEXEC)
        );
        #[cfg(target_vendor = "apple")]
        assert!(rustix::net::sockopt::socket_nosigpipe(&stream).expect("socket SIGPIPE policy"));
    }

    #[test]
    fn client_partial_read_preserves_unexpected_eof() {
        use std::io::Write;

        let (mut peer, mut client) = UnixStream::pair().expect("socketpair");
        peer.write_all(&[1, 2]).expect("write incomplete response");
        drop(peer);
        let mut buffer = [0_u8; 4];
        let result = client_read_exact_before(
            &mut client,
            &mut buffer,
            Instant::now() + Duration::from_secs(2),
        );
        assert!(
            matches!(&result, Err(ClientError::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof),
            "{result:?}"
        );
        assert_eq!(&buffer[..2], &[1, 2], "preserve the bytes already read");
    }

    #[test]
    fn client_round_trip_preserves_matching_response() {
        let mut request = DaemonRequest::new(
            "req-client-connection",
            TEST_AGENT_ID,
            METHOD_ECHO,
            serde_json::json!({"round_trip": true}),
        );
        request.workspace_id = Some(TEST_WORKSPACE_ID.to_owned());
        let response = DaemonResponse::ok(
            request.request_id.clone(),
            request.agent_id.clone(),
            request.workspace_id.clone(),
            request.params.clone(),
        );
        assert_eq!(
            client_round_trip_against_single_response(&request, response.clone())
                .expect("complete matching response"),
            response
        );
    }

    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    #[test]
    fn client_connection_full_backlog_is_bounded() {
        use rustix::net::{AddressFamily, SocketAddrUnix, SocketType};

        let temp = private_tempdir();
        let socket_path = temp.path().join("backlog.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind backlog fixture");
        rustix::net::listen(&listener, 1).expect("set small real socket backlog");
        let address = SocketAddrUnix::new(&socket_path).expect("socket address");
        let mut queued = Vec::new();
        let mut backlog_full = false;
        for _ in 0..16 {
            let fd = rustix::net::socket(AddressFamily::UNIX, SocketType::STREAM, None)
                .expect("create fixture connection");
            let stream = UnixStream::from(fd);
            stream.set_nonblocking(true).expect("nonblocking fixture");
            match rustix::net::connect(&stream, &address) {
                Ok(()) => queued.push(stream),
                #[cfg(target_os = "linux")]
                Err(rustix::io::Errno::AGAIN) => {
                    backlog_full = true;
                    break;
                }
                #[cfg(target_vendor = "apple")]
                Err(rustix::io::Errno::CONNREFUSED) => {
                    backlog_full = true;
                    break;
                }
                Err(error) => panic!("unexpected backlog fixture connect error: {error}"),
            }
        }
        assert!(
            backlog_full,
            "fixture must actually exhaust the accept queue"
        );
        assert!(!queued.is_empty());
        let (release, release_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            // Rescue a regressed blocking connect so the test fails on elapsed
            // time instead of leaving a permanently blocked test thread.
            let _ = release_rx.recv_timeout(Duration::from_secs(1));
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            while let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        let request = DaemonRequest::new(
            "req-full-backlog",
            TEST_AGENT_ID,
            METHOD_ECHO,
            serde_json::json!({}),
        );
        let started = Instant::now();
        let result =
            client_round_trip_before(&socket_path, &request, started + Duration::from_millis(100));
        let elapsed = started.elapsed();
        let _ = release.send(());
        worker.join().expect("backlog rescue thread must finish");
        #[cfg(target_os = "linux")]
        assert!(
            matches!(result, Err(ClientError::DeadlineExceeded)),
            "{result:?}"
        );
        #[cfg(target_vendor = "apple")]
        assert!(
            matches!(&result, Err(ClientError::Connect(error)) if error.kind() == io::ErrorKind::ConnectionRefused),
            "Darwin rejects a full UDS backlog immediately: {result:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "connect took {elapsed:?}"
        );
    }

    #[test]
    fn client_round_trip_trickled_frame_obeys_cumulative_deadline() {
        use std::io::Write;

        for trickle_prefix in [false, true] {
            let temp = private_tempdir();
            let socket_path = temp.path().join("trickle.sock");
            let listener = UnixListener::bind(&socket_path).expect("bind trickle fixture");
            let request = DaemonRequest::new(
                "req-trickled-frame",
                TEST_AGENT_ID,
                METHOD_ECHO,
                serde_json::json!({}),
            );
            let response = DaemonResponse::ok(
                request.request_id.clone(),
                request.agent_id.clone(),
                None,
                serde_json::json!({"reply": "a deliberately slow framed response"}),
            );
            let (stop, stop_rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                let mut stream = accept_pending_connection(&listener);
                stream
                    .set_nonblocking(false)
                    .expect("blocking fixture peer");
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .expect("read timeout");
                stream
                    .set_write_timeout(Some(Duration::from_secs(1)))
                    .expect("write timeout");
                read_request(&mut stream).expect("read actual framed request");
                let body = serde_json::to_vec(&response).expect("serialize response");
                let prefix = u32::try_from(body.len())
                    .expect("bounded response")
                    .to_be_bytes();
                let mut bytes = Vec::new();
                if trickle_prefix {
                    bytes.extend_from_slice(&prefix);
                } else {
                    stream.write_all(&prefix).expect("write complete prefix");
                }
                bytes.extend_from_slice(&body);
                for byte in bytes.into_iter().take(40) {
                    if stop_rx.recv_timeout(Duration::from_millis(20)).is_ok() {
                        break;
                    }
                    if stream.write_all(&[byte]).is_err() {
                        break;
                    }
                }
            });
            let started = Instant::now();
            let result = client_round_trip_before(
                &socket_path,
                &request,
                started + Duration::from_millis(100),
            );
            let elapsed = started.elapsed();
            let _ = stop.send(());
            worker.join().expect("trickle peer must finish");
            assert!(
                matches!(result, Err(ClientError::DeadlineExceeded)),
                "{result:?}"
            );
            assert!(
                elapsed < Duration::from_millis(500),
                "read took {elapsed:?}"
            );
        }
    }

    #[test]
    fn client_partial_write_obeys_cumulative_deadline() {
        use std::io::Read;

        let (mut client, mut peer) = UnixStream::pair().expect("socketpair");
        rustix::net::sockopt::set_socket_send_buffer_size(&client, 4096)
            .expect("bounded sender buffer");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer read timeout");
        let (stop, stop_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            for _ in 0..40 {
                if stop_rx.recv_timeout(Duration::from_millis(20)).is_ok() {
                    break;
                }
                match peer.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
        let body = vec![42_u8; 1024 * 1024];
        let started = Instant::now();
        let result =
            client_write_all_before(&mut client, &body, started + Duration::from_millis(100));
        let elapsed = started.elapsed();
        let _ = stop.send(());
        worker.join().expect("slow reader must finish");
        assert!(
            matches!(result, Err(ClientError::DeadlineExceeded)),
            "{result:?}"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "write took {elapsed:?}"
        );
    }

    fn client_round_trip_against_single_response(
        request: &DaemonRequest,
        response: DaemonResponse,
    ) -> Result<DaemonResponse, ClientError> {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-client-test.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind one-shot daemon socket");
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept one client");
            let _request = read_request(&mut stream).expect("client request frame must parse");
            write_response(&mut stream, &response).expect("response frame must write");
        });

        let result = client_round_trip(&socket_path, request);
        worker
            .join()
            .expect("one-shot daemon thread must not panic");
        result
    }

    #[test]
    fn daemon_echo_env_value_truthy_accepts_only_explicit_true_values() {
        for value in ["1", "true", "TRUE", "yes", "YES", "on", "ON", " true "] {
            assert!(
                daemon_echo_env_value_truthy(value),
                "{value:?} should enable daemon echo"
            );
        }
        for value in ["", "0", "false", "no", "off", "enabled", "please"] {
            assert!(
                !daemon_echo_env_value_truthy(value),
                "{value:?} should not enable daemon echo"
            );
        }
    }

    #[test]
    fn dispatch_echo_disabled_returns_error_by_default() {
        let request = DaemonRequest::new(
            "req-echo-disabled-001",
            TEST_AGENT_ID,
            METHOD_ECHO,
            serde_json::json!({"k": "v", "n": 7}),
        );
        let response = dispatch_with_echo_policy(&request, false);
        assert_eq!(response.request_id, "req-echo-disabled-001");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        assert!(response.result.is_none());
        let error = response.error.as_ref().expect("echo must be disabled");
        assert_eq!(error.code, DAEMON_ECHO_DISABLED_CODE);
    }

    #[test]
    fn dispatch_echo_enabled_returns_benign_params_unchanged() {
        let params = serde_json::json!({"k": "v", "n": 7});
        let request =
            DaemonRequest::new("req-echo-001", TEST_AGENT_ID, METHOD_ECHO, params.clone());
        let response = dispatch_with_echo_policy(&request, true);
        assert_eq!(response.request_id, "req-echo-001");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        assert_eq!(response.result, Some(params));
        assert!(response.error.is_none());
        assert!(response.degraded_codes.is_empty());
    }

    // bd-3uev6: echo must route params through the canonical redaction
    // pipeline (core::support_bundle::redact_json_value) so the dispatch
    // table is not a reflection oracle that bypasses every other
    // content-bearing surface's redaction. Benign params round-trip
    // unchanged (pinned above); secret-shaped values must NOT.
    #[test]
    fn dispatch_echo_redacts_secret_shaped_params() {
        let secret = "sk_live_abcdefghijklmnopqrstuvwxyz0123456789";
        let request = DaemonRequest::new(
            "req-echo-redact-001",
            TEST_AGENT_ID,
            METHOD_ECHO,
            serde_json::json!({"token": secret, "note": "hello"}),
        );
        let response = dispatch_with_echo_policy(&request, true);
        assert!(response.error.is_none());
        let result = response.result.expect("echo returns a result");
        let serialized = result.to_string();
        assert!(
            !serialized.contains("sk_live_abcdefghijklmnopqrstuvwxyz"),
            "echo must redact secret-shaped params via redact_json_value; leaked: {serialized}"
        );
        assert_eq!(
            result.get("note").and_then(serde_json::Value::as_str),
            Some("hello"),
            "non-secret fields must round-trip unchanged"
        );
    }

    #[test]
    fn client_round_trip_rejects_agent_id_mismatch() {
        let request = DaemonRequest::new(
            "req-agent-mismatch-001",
            TEST_AGENT_ID,
            METHOD_ECHO,
            serde_json::json!({}),
        );
        let response = DaemonResponse::err(
            request.request_id.clone(),
            "agent-spoofed",
            None,
            DAEMON_ECHO_DISABLED_CODE,
            "echo disabled",
        );

        let error = client_round_trip_against_single_response(&request, response)
            .expect_err("agent_id mismatch must be rejected");

        match error {
            ClientError::ResponseAgentIdMismatch { expected, actual } => {
                assert_eq!(expected, TEST_AGENT_ID);
                assert_eq!(actual, "agent-spoofed");
            }
            other => panic!("expected ResponseAgentIdMismatch, got {other:?}"),
        }
    }

    #[test]
    fn client_round_trip_rejects_workspace_id_mismatch() {
        let mut request = DaemonRequest::new(
            "req-workspace-mismatch-001",
            TEST_AGENT_ID,
            METHOD_CONTEXT,
            serde_json::json!({}),
        );
        request.workspace_id = Some(TEST_WORKSPACE_ID.to_owned());
        let response = DaemonResponse::err(
            request.request_id.clone(),
            request.agent_id.clone(),
            Some("workspace-spoofed".to_owned()),
            DAEMON_CONTEXT_PARAMS_INVALID_CODE,
            "invalid ee.daemon.context params",
        );

        let error = client_round_trip_against_single_response(&request, response)
            .expect_err("workspace_id mismatch must be rejected");

        match error {
            ClientError::ResponseWorkspaceIdMismatch { expected, actual } => {
                assert_eq!(expected.as_deref(), Some(TEST_WORKSPACE_ID));
                assert_eq!(actual.as_deref(), Some("workspace-spoofed"));
            }
            other => panic!("expected ResponseWorkspaceIdMismatch, got {other:?}"),
        }
    }

    #[test]
    fn dispatch_context_rejects_missing_workspace_path() {
        let request = context_request(
            "req-ctx-001",
            TEST_AGENT_ID,
            serde_json::json!({"task": "ship daemon"}),
        );
        let response = dispatch(&request);
        assert!(response.result.is_none());
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_CONTEXT_PARAMS_INVALID_CODE);
        assert!(response.degraded_codes.is_empty());
    }

    #[test]
    fn dispatch_context_zero_timeout_fails_before_pack_execution() {
        let request = context_request(
            "req-ctx-timeout-001",
            TEST_AGENT_ID,
            serde_json::json!({
                "task": "ship daemon",
                "workspacePath": "/tmp/ee-daemon-context-timeout-test",
                "timeoutMs": 0
            }),
        );
        let response = dispatch(&request);
        assert!(response.result.is_none());
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_CONTEXT_DEADLINE_EXCEEDED_CODE);
        assert!(response.degraded_codes.is_empty());
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn cli_and_daemon_finalize_dna_into_delivered_text_and_persisted_identity() {
        use crate::core::index::{IndexRebuildOptions, IndexRebuildStatus};

        fn assert_delivered_identity(
            fixture: &DaemonRememberReportFixture,
            result: &serde_json::Value,
            query: &str,
            includes_dna: bool,
        ) {
            assert_eq!(result["success"], true, "{result}");
            let pack = &result["data"]["pack"];
            assert!(!pack["items"].as_array().expect("selected items").is_empty());
            assert_eq!(pack["snapshotIdentity"]["version"], 7);
            assert_eq!(
                pack["snapshotIdentity"]["inputSchema"],
                "ee.pack.hash_input.v7"
            );
            let hash = pack["hash"].as_str().expect("finalized pack hash");
            let text = pack["text"].as_str().expect("delivered canonical text");
            assert_eq!(pack.get("packDna").is_some(), includes_dna);
            assert_eq!(text.contains("# Pack DNA\n"), includes_dna);
            if includes_dna {
                assert!(pack["packDna"].is_object(), "{result}");
            }
            let backend = result["data"]["embed_backend"].as_str().expect("backend");
            assert!(text.contains(&format!("**embed_backend:** `{backend}`")));

            // Independently frame the bytes actually delivered by each caller.
            // Only the terminal self-reference is normalized; matching literal
            // text inside a memory is left untouched.
            let footer =
                format!("\n<!-- pack.hash: {hash} -->\n<!-- pack.schema: ee.response.v2 -->\n");
            let body = text
                .strip_suffix(&footer)
                .expect("typed terminal hash footer");
            let normalized = format!(
                "{body}\n<!-- pack.hash: ee.pack.hash.self.v1 -->\n<!-- pack.schema: ee.response.v2 -->\n"
            );
            let mut hasher = blake3::Hasher::new();
            for (label, value) in [
                ("schema", "ee.pack.hash_input.v7"),
                ("component", "rendered_text"),
                ("text", normalized.as_str()),
            ] {
                hasher.update(&(label.len() as u64).to_le_bytes());
                hasher.update(label.as_bytes());
                hasher.update(&(value.len() as u64).to_le_bytes());
                hasher.update(value.as_bytes());
            }
            assert_eq!(
                pack["snapshotIdentity"]["components"]["renderedText"],
                format!("blake3:{}", hasher.finalize().to_hex()),
                "the text leaf must bind the renderer output after all requested attachments"
            );
            let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
                .expect("inspect persisted identity");
            let stored = connection
                .get_latest_pack_record_for_query(&fixture.workspace_id, query)
                .expect("query persisted pack")
                .expect("pack was persisted");
            assert_eq!(
                stored.pack_hash, hash,
                "delivery must retain the committed hash"
            );
        }

        let fixture = DaemonRememberReportFixture::new();
        fs::write(
            fixture.workspace_path.join(".ee/config.toml"),
            "[graph.feature.pack_dna]\nenabled = true\n",
        )
        .expect("enable pack DNA");
        let connection = crate::db::DbConnection::open_file(&fixture.database_path)
            .expect("fixture memory connection");
        const MEMORY_ID: &str = "mem_00000000000000000000005902";
        connection
            .insert_memory_with_timestamps(
                MEMORY_ID,
                &crate::db::CreateMemoryInput {
                    workspace_id: fixture.workspace_id.clone(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: "Check quasar release checksums. Preserve the literal ee.pack.hash.self.v1 marker in examples.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: Some("test://pack-finalization".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
                "2020-01-01T00:00:00+00:00",
                "2020-01-01T00:00:00+00:00",
                MEMORY_ID,
            )
            .expect("insert selected memory");
        connection.close().expect("close fixture memory connection");
        let rebuilt = crate::core::index::rebuild_index(&IndexRebuildOptions {
            workspace_path: fixture.workspace_path.clone(),
            database_path: Some(fixture.database_path.clone()),
            index_dir: None,
            dry_run: false,
        })
        .expect("rebuild fixture index");
        assert_eq!(rebuilt.status, IndexRebuildStatus::Success);

        const QUERY: &str = "quasar release checksums";
        let query_file = fixture.workspace_path.join("task.eeq.json");
        fs::write(
            &query_file,
            serde_json::json!({"version": "ee.query.v1", "query": {"text": QUERY}}).to_string(),
        )
        .expect("seeded query document");
        let mut cli = crate::cli::CliProcess::default();
        for (command, suppress_dna) in [
            (vec!["pack", QUERY], false),
            (vec!["pack", QUERY, "--no-pack-dna"], true),
            (vec!["context", QUERY], false),
            (
                vec![
                    "pack",
                    "build",
                    "--query-file",
                    query_file.to_str().unwrap(),
                ],
                false,
            ),
        ] {
            let mut argv = vec![
                "ee",
                "--json",
                "--workspace",
                fixture.workspace_path.to_str().unwrap(),
            ];
            argv.extend(command);
            argv.extend([
                "--explain",
                "--source-mode",
                "lexical_only",
                "--speed",
                "instant",
                "--no-rendered-text=false",
            ]);
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let exit = cli.run(
                argv.into_iter().map(std::ffi::OsString::from),
                &mut stdout,
                &mut stderr,
            );
            assert_eq!(
                exit,
                crate::models::ProcessExitCode::Success,
                "{}",
                String::from_utf8_lossy(&stderr)
            );
            let result = serde_json::from_slice(&stdout).expect("CLI JSON response");
            assert_delivered_identity(&fixture, &result, QUERY, !suppress_dna);
        }

        let policy =
            DaemonDispatchPolicy::for_workspace(fixture.workspace_path.display().to_string());
        let shutdown = AtomicBool::new(false);
        for suppress_dna in [false, true] {
            let mut request = DaemonRequest::new(
                "req-context-finalization",
                TEST_AGENT_ID,
                METHOD_CONTEXT,
                serde_json::json!({
                    "task": QUERY, "workspacePath": fixture.workspace_path,
                    "sourceMode": "lexical_only", "speed": "instant",
                    "explain": true, "noPackDna": suppress_dna,
                    "noRenderedText": false,
                }),
            );
            request.workspace_id = Some(fixture.workspace_path.display().to_string());
            let response = dispatch_with_echo_policy_and_workspace_inner(
                &request, false, &policy, &shutdown, false, None,
            );
            assert!(response.error.is_none(), "{response:?}");
            assert_delivered_identity(
                &fixture,
                &response.result.expect("daemon result"),
                QUERY,
                !suppress_dna,
            );
        }
    }

    // GH #37: the daemon amortises a ~500k-piece tokenizer build and a 512 MB
    // embedding-matrix load across invocations, but only once its search stack
    // is resident. These lock the warm-up contract that makes that possible.

    #[test]
    fn daemon_warm_posture_labels_every_state() {
        // The label is a wire value read by the CLI fallback path, so drift
        // here silently turns "still warming" back into a bare deadline.
        assert_eq!(
            warm_posture::COLD,
            0,
            "cold must stay the zero value so default policies initialize to it"
        );
        assert_eq!(warm_posture_label(warm_posture::COLD), "cold");
        assert_eq!(warm_posture_label(warm_posture::WARMING), "warming");
        assert_eq!(warm_posture_label(warm_posture::READY), "ready");
        assert_eq!(warm_posture_label(warm_posture::FAILED), "failed");
        // An unknown state must read as cold rather than as capacity: a client
        // that mistakes garbage for "ready" would wait out the whole deadline.
        assert_eq!(warm_posture_label(u8::MAX), "cold");
    }

    #[test]
    fn daemon_capabilities_advertise_the_warm_posture() {
        let capabilities = daemon_capabilities_result(&DaemonDispatchPolicy::for_workspace(
            "/workspace/warm-test",
        ));
        assert_eq!(capabilities["workspace_path"], "/workspace/warm-test");
        let posture = capabilities
            .pointer("/warm/posture")
            .and_then(serde_json::Value::as_str)
            .expect("capabilities must advertise /warm/posture for GH #37 clients");
        assert!(
            matches!(posture, "cold" | "warming" | "ready" | "failed"),
            "unexpected warm posture label: {posture}"
        );
    }

    #[test]
    #[cfg(feature = "lexical-bm25")]
    fn daemon_warm_readiness_is_owned_by_each_server_and_restart() -> Result<(), String> {
        use crate::db::{CreateMemoryInput, CreateWorkspaceInput, DbConnection};
        use crate::search::{
            Embedder, EmbedderStack, HashEmbedder, IndexBuilder, IndexableDocument,
        };

        let workspace = private_tempdir();
        let root = workspace.path();
        let ee_dir = root.join(".ee");
        fs::create_dir(&ee_dir).map_err(|error| error.to_string())?;
        let database = ee_dir.join("ee.db");
        let index_dir = ee_dir.join("index");
        let workspace_id = "wsp_52000000000000000000000001";
        let memory_id = "mem_52000000000000000000000001";
        let _embedder_guard =
            crate::core::index::install_test_hash_workspace_embedder(workspace_id);
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: root.display().to_string(),
                    name: Some("daemon-warm-owner".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: DAEMON_WARM_QUERY.to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: Some("test://daemon-warm-owner".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())?;
        let generation = connection
            .get_workspace_generation(workspace_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "warm fixture workspace generation missing".to_owned())?;
        connection.close().map_err(|error| error.to_string())?;
        let build_index_dir = index_dir.clone();
        crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
            let documents = vec![IndexableDocument::new(memory_id, DAEMON_WARM_QUERY)];
            IndexBuilder::new(&build_index_dir)
                .with_embedder_stack(EmbedderStack::from_parts(
                    Arc::new(HashEmbedder::default_256()) as Arc<dyn Embedder>,
                    None,
                ))
                .add_documents(documents.clone())
                .build(&cx)
                .await
                .map_err(|error| error.to_string())?;
            crate::core::index::build_lexical_tier(&cx, &build_index_dir, &documents)
                .await
                .map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        })
        .map_err(|error| error.to_string())??;
        crate::core::index::write_memory_eval_index_metadata_for_generation(
            &index_dir, generation, 1,
        )
        .map_err(|error| error.to_string())?;

        let policy = DaemonDispatchPolicy::for_workspace(root.display().to_string());
        let socket = root.join("ready.sock");
        let mut ready = start_server_with_dispatch_policy(&socket, policy.clone(), true)
            .map_err(|error| error.to_string())?;
        // Join the actual bounded warm query, rather than fabricating READY or
        // assuming elapsed time means the workspace has completed startup.
        ready
            .warm_thread
            .take()
            .expect("enabled bound warm worker")
            .join()
            .expect("warm worker catches its search failures");
        assert_eq!(ready.search_warm_posture(), "ready");
        let resident = crate::db::read_pool::process_read_pool_stats_for_database(
            &DatabaseConfig::file(database.clone()),
        )
        .expect("completed daemon warm-up retains its canonical read pool");
        assert!(
            resident.idle > 0,
            "a warm reader must survive between requests"
        );
        assert_eq!(
            resident.active_pins, 0,
            "warm-up releases its source snapshot"
        );
        assert!(!Arc::ptr_eq(
            &ready.search_warm_state,
            &policy.search_warm_state
        ));

        let capabilities = |handle: &DaemonServerHandle| {
            let request = DaemonRequest::new(
                "warm-instance-capabilities",
                TEST_AGENT_ID,
                METHOD_CAPABILITIES,
                serde_json::json!({}),
            );
            let response = client_round_trip(handle.socket_path(), &request)
                .expect("actual endpoint capabilities");
            assert!(response.error.is_none(), "{response:?}");
            response.result.expect("capability result")
        };
        assert_eq!(capabilities(&ready)["warm"]["posture"], "ready");

        let missing_workspace = private_tempdir();
        let mut failed = start_server_with_dispatch_policy(
            missing_workspace.path().join("failed.sock"),
            DaemonDispatchPolicy::for_workspace(missing_workspace.path().display().to_string()),
            true,
        )
        .map_err(|error| error.to_string())?;
        failed
            .warm_thread
            .take()
            .expect("missing-index warm worker")
            .join()
            .expect("warm worker catches missing-index errors");
        assert_eq!(capabilities(&failed)["warm"]["posture"], "failed");
        // An independent real failure must not overwrite this server's READY.
        assert_eq!(capabilities(&ready)["warm"]["posture"], "ready");

        let mut disabled =
            start_server_with_dispatch_policy(root.join("disabled.sock"), policy.clone(), false)
                .map_err(|error| error.to_string())?;
        let mut unbound = start_server_with_dispatch_policy(
            root.join("unbound.sock"),
            DaemonDispatchPolicy::default(),
            true,
        )
        .map_err(|error| error.to_string())?;
        assert!(disabled.warm_thread.is_none());
        assert!(unbound.warm_thread.is_none());
        assert_eq!(capabilities(&disabled)["warm"]["posture"], "cold");
        assert_eq!(capabilities(&unbound)["warm"]["posture"], "cold");
        assert_eq!(capabilities(&ready)["warm"]["posture"], "ready");
        assert_eq!(capabilities(&failed)["warm"]["posture"], "failed");

        let old_state = Arc::clone(&ready.search_warm_state);
        ready.shutdown().map_err(|error| error.to_string())?;
        let mut restarted = start_server_with_dispatch_policy(&socket, policy, false)
            .map_err(|error| error.to_string())?;
        assert!(!Arc::ptr_eq(&old_state, &restarted.search_warm_state));
        assert_eq!(capabilities(&restarted)["warm"]["posture"], "cold");
        // A stopped worker's actual shutdown branch may finish after restart.
        // It owns only the old instance, even at the identical socket path.
        spawn_search_warm_thread(
            root.to_path_buf(),
            &ready.shutdown,
            Arc::clone(&old_state),
            None,
        )
        .expect("stopped-instance warm worker")
        .join()
        .expect("stopped-instance worker exits");
        assert_eq!(
            warm_posture_label(old_state.load(Ordering::Acquire)),
            "cold"
        );
        assert_eq!(capabilities(&restarted)["warm"]["posture"], "cold");
        assert_eq!(capabilities(&failed)["warm"]["posture"], "failed");
        restarted.shutdown().map_err(|error| error.to_string())?;
        disabled.shutdown().map_err(|error| error.to_string())?;
        unbound.shutdown().map_err(|error| error.to_string())?;
        failed.shutdown().map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn daemon_warm_is_enabled_unless_explicitly_switched_off() {
        assert!(daemon_warm_enabled_from_env_value(None));
        assert!(daemon_warm_enabled_from_env_value(Some("on")));
        assert!(daemon_warm_enabled_from_env_value(Some("")));
        assert!(
            daemon_warm_enabled_from_env_value(Some("1")),
            "an affirmative value must not be read as an opt-out"
        );
        for off in ["off", "OFF", " off ", "0", "false", "no"] {
            assert!(
                !daemon_warm_enabled_from_env_value(Some(off)),
                "{off} must disable startup warm-up"
            );
        }
    }

    #[test]
    fn daemon_read_pool_ownership_is_bounded_revoked_and_fresh_on_restart() {
        use crate::db::read_pool::{
            PoolConfig, process_read_pool_stats_for_database, registered_process_read_pool,
        };

        let directory = private_tempdir();
        let database_path = directory.path().join("source.db");
        let database = DatabaseConfig::file(database_path.clone());
        let owner = DaemonReadPools::default();
        owner.retain(&database_path);
        let first = registered_process_read_pool(database.clone(), PoolConfig::default_single());
        let previous = Arc::downgrade(&first);
        drop(first);
        assert!(previous.upgrade().is_some());
        assert!(!database_path.exists(), "ownership does not create storage");

        owner.close();
        assert!(previous.upgrade().is_none());
        owner.retain(&database_path);
        drop(registered_process_read_pool(
            database.clone(),
            PoolConfig::default_single(),
        ));
        assert!(
            process_read_pool_stats_for_database(&database).is_none(),
            "a late warm worker cannot revive a stopped owner"
        );

        let restarted = DaemonReadPools::default();
        restarted.retain(&database_path);
        drop(registered_process_read_pool(
            database.clone(),
            PoolConfig::default_single(),
        ));
        assert!(process_read_pool_stats_for_database(&database).is_some());
        for number in 0..12 {
            restarted.retain(&directory.path().join(format!("store-{number}.db")));
        }
        assert_eq!(restarted.state.lock().unwrap().stores.len(), 8);
        assert!(
            process_read_pool_stats_for_database(&database).is_none(),
            "least-recently-used store is released"
        );
        restarted.close();
    }

    #[test]
    fn daemon_search_advisories_reuse_readers_and_follow_addressed_binding() {
        use crate::db::{CreateWorkspaceInput, DbConnection};
        use sqlmodel_core::Value;

        const DEFAULT_ID: &str = "wsp_51000000000000000000000087";
        const ADDRESSED_ID: &str = "wsp_52000000000000000000000087";
        const REBOUND_ID: &str = "wsp_53000000000000000000000087";

        let workspace = private_tempdir();
        let workspace_path = fs::canonicalize(workspace.path()).expect("canonical workspace");
        fs::create_dir_all(workspace_path.join(".ee")).expect("default store directory");
        let default_database = workspace_path.join(".ee/ee.db");
        let addressed_database = workspace_path.join("addressed.db");
        for (path, workspace_id) in [
            (&default_database, DEFAULT_ID),
            (&addressed_database, ADDRESSED_ID),
        ] {
            let connection = DbConnection::open_file(path).expect("open fixture store");
            connection.migrate().expect("fixture schema");
            connection
                .insert_workspace(
                    workspace_id,
                    &CreateWorkspaceInput {
                        path: workspace_path.display().to_string(),
                        name: None,
                    },
                )
                .expect("bind fixture workspace");
        }
        let params = DaemonSearchParams::from_value(&serde_json::json!({
            "schema": DAEMON_SEARCH_REQUEST_SCHEMA_V2,
            "query": "release",
            "workspacePath": workspace_path,
            "databasePath": addressed_database,
            "sourceMode": "lexical_only",
        }))
        .expect("valid search request");
        let (mut options, _, _, _) = params
            .into_search_parts(&workspace_path.display().to_string())
            .expect("authorized addressed store");
        let owner = DaemonReadPools::default();
        owner.retain(&addressed_database);
        let pool = registered_process_read_pool(
            DatabaseConfig::file(addressed_database.clone()),
            PoolConfig::default_single().with_acquire_timeout(Duration::ZERO),
        );
        let connection = pool.acquire().expect("warm addressed reader");
        let slot = connection.slot_id();
        drop(connection);
        let samples_before = pool.stats().acquire_wait.samples;
        let addressed_id = daemon_search_advisory_workspace_id(&options);
        assert_eq!(addressed_id, ADDRESSED_ID);
        assert_eq!(
            pool.stats().acquire_wait.samples,
            samples_before + 1,
            "advisory lookup must check out the resident reader"
        );
        assert_eq!(pool.stats().active_pins, 0);
        assert_eq!(pool.stats().active, 0);
        assert_eq!(pool.stats().idle, 1);
        let connection = pool.acquire().expect("reader remains reusable");
        assert_eq!(connection.slot_id(), slot);
        drop(connection);

        let policy = DaemonDispatchPolicy::for_workspace(workspace_path.display().to_string());
        let report = stale_index_advisory_report(108, 1);
        let deliver = |workspace_id: &str, expected_warning: bool| {
            let (mut response, result) =
                advisory_delivery_candidate(&report, &policy, workspace_id);
            let has_warning = result
                .pointer("/response/degraded")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|entries| {
                    entries.iter().any(|entry| {
                        entry.get("code").and_then(serde_json::Value::as_str)
                            == Some("search_index_large_gap")
                    })
                });
            assert_eq!(has_warning, expected_warning, "workspace {workspace_id}");
            assert_eq!(
                result.pointer("/response/data/indexFreshness/largeGap"),
                Some(&serde_json::json!(true)),
                "suppression must preserve structured freshness"
            );
            settle_daemon_response_delivery(&policy, &mut response, true);
        };
        deliver(&addressed_id, true);
        deliver(&daemon_search_advisory_workspace_id(&options), false);

        options.database_path = Some(default_database.clone());
        owner.retain(&default_database);
        let default_id = daemon_search_advisory_workspace_id(&options);
        assert_eq!(default_id, DEFAULT_ID);
        deliver(&default_id, true);

        let writer = DbConnection::open_file(&addressed_database).expect("binding writer");
        assert_eq!(
            writer
                .execute(
                    "UPDATE workspaces SET path = ?1 WHERE id = ?2",
                    &[
                        Value::Text(
                            workspace_path
                                .join("previous-binding")
                                .display()
                                .to_string()
                        ),
                        Value::Text(ADDRESSED_ID.to_owned()),
                    ],
                )
                .expect("move the previous workspace binding"),
            1
        );
        writer
            .insert_workspace(
                REBOUND_ID,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: None,
                },
            )
            .expect("commit changed workspace binding");
        drop(writer);
        options.database_path = Some(addressed_database);
        let rebound_id = daemon_search_advisory_workspace_id(&options);
        assert_eq!(
            rebound_id, REBOUND_ID,
            "resident reads observe a new binding"
        );
        deliver(&rebound_id, true);
        deliver(&daemon_search_advisory_workspace_id(&options), false);
        assert_eq!(pool.stats().active_pins, 0);
    }

    #[test]
    fn warm_query_carries_no_workspace_content() {
        // The warm-up runs a real search. Its query must be a fixed token so a
        // warm-up can never depend on, or surface, workspace content.
        assert_eq!(DAEMON_WARM_QUERY, "ee daemon warmup");
    }

    #[test]
    fn dispatch_context_without_workspace_returns_method_unauthorized() {
        let request = DaemonRequest::new(
            "req-ctx-no-workspace-001",
            TEST_AGENT_ID,
            METHOD_CONTEXT,
            serde_json::json!({"task": "ship daemon"}),
        );
        let response = dispatch(&request);
        assert!(response.result.is_none());
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_METHOD_UNAUTHORIZED_CODE);
        assert!(
            response
                .degraded_codes
                .contains(&DAEMON_METHOD_UNAUTHORIZED_CODE.to_owned())
        );
    }

    #[test]
    fn dispatch_context_blank_workspace_returns_method_unauthorized() {
        let mut request = DaemonRequest::new(
            "req-ctx-blank-workspace-001",
            TEST_AGENT_ID,
            METHOD_CONTEXT,
            serde_json::json!({"task": "ship daemon"}),
        );
        request.workspace_id = Some("  ".to_owned());
        let response = dispatch(&request);
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_METHOD_UNAUTHORIZED_CODE);
    }

    #[test]
    fn dispatch_context_workspace_mismatch_returns_method_unauthorized() {
        let mut request = context_request(
            "req-ctx-wrong-workspace-001",
            TEST_AGENT_ID,
            serde_json::json!({"task": "ship daemon"}),
        );
        request.workspace_id = Some("workspace-other".to_owned());
        let shutdown = AtomicBool::new(false);
        let response = dispatch_with_echo_policy_and_workspace_inner(
            &request,
            false,
            &DaemonDispatchPolicy::for_workspace(TEST_WORKSPACE_ID),
            &shutdown,
            false,
            None,
        );
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_METHOD_UNAUTHORIZED_CODE);
    }

    #[test]
    fn daemon_method_authority_classifies_seed_methods() {
        assert_eq!(
            daemon_method_authority(METHOD_CAPABILITIES),
            Some(DaemonAuthority::SameUid)
        );
        assert_eq!(
            daemon_method_authority(METHOD_ECHO),
            Some(DaemonAuthority::SameUid)
        );
        assert_eq!(
            daemon_method_authority(METHOD_SHUTDOWN),
            Some(DaemonAuthority::SameUid)
        );
        assert_eq!(
            daemon_method_authority(METHOD_CONTEXT),
            Some(DaemonAuthority::SameUidWorkspace)
        );
        assert_eq!(
            daemon_method_authority(METHOD_SEARCH),
            Some(DaemonAuthority::SameUidWorkspace)
        );
        assert_eq!(daemon_method_authority("ee.daemon.nope"), None);
    }

    #[test]
    fn dispatch_capabilities_advertises_strict_v1_migration_contract() {
        let request = DaemonRequest::new(
            "req-capabilities-001",
            TEST_AGENT_ID,
            METHOD_CAPABILITIES,
            serde_json::json!({}),
        );
        let response = dispatch(&request);
        assert!(response.error.is_none());
        assert!(response.degraded_codes.is_empty());

        let result = response
            .result
            .as_ref()
            .expect("capabilities returns result");
        assert_eq!(
            result.get("protocol").and_then(serde_json::Value::as_str),
            Some("ee.daemon")
        );
        assert_eq!(
            result.get("request_schemas"),
            Some(&serde_json::json!([super::super::DAEMON_REQUEST_SCHEMA_V1]))
        );
        assert_eq!(
            result.get("response_schemas"),
            Some(&serde_json::json!([
                super::super::DAEMON_RESPONSE_SCHEMA_V1
            ]))
        );
        assert_eq!(
            result.get("methods"),
            Some(&serde_json::json!([
                METHOD_CAPABILITIES,
                METHOD_CONTEXT,
                METHOD_ECHO,
                METHOD_SEARCH,
                METHOD_PACK_SEARCH,
                METHOD_ORIENT_HOOK,
                METHOD_RECALL,
                METHOD_SHUTDOWN,
                METHOD_TELEMETRY,
                METHOD_WRITE,
                METHOD_WRITE_JOURNAL,
                METHOD_WRITE_JOURNAL_V2
            ]))
        );
        assert_eq!(
            result
                .pointer("/method_schemas/ee.daemon.search/request")
                .and_then(serde_json::Value::as_str),
            Some(DAEMON_SEARCH_REQUEST_SCHEMA_V2)
        );
        assert_eq!(
            result
                .pointer("/method_schemas/ee.daemon.search/response")
                .and_then(serde_json::Value::as_str),
            Some(DAEMON_SEARCH_RESPONSE_SCHEMA_V4)
        );
        assert_eq!(
            result
                .pointer("/authorization/ee.daemon.telemetry")
                .and_then(serde_json::Value::as_str),
            Some(DaemonAuthority::SameUid.as_wire_label())
        );
        assert_eq!(
            result
                .pointer("/authorization/ee.daemon.write_journal")
                .and_then(serde_json::Value::as_str),
            Some(DaemonAuthority::SameUidWorkspace.as_wire_label())
        );
        assert_eq!(
            result
                .pointer("/method_schemas/ee.daemon.write_journal.v2/storage_binding")
                .and_then(serde_json::Value::as_str),
            Some(DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1)
        );
        assert_eq!(
            result
                .pointer("/authorization/ee.daemon.write")
                .and_then(serde_json::Value::as_str),
            Some(DaemonAuthority::SameUidWorkspace.as_wire_label())
        );
        assert_eq!(
            result
                .pointer("/forward_compat/v1_unknown_fields")
                .and_then(serde_json::Value::as_str),
            Some("rejected")
        );
        assert_eq!(
            result
                .pointer("/forward_compat/v1_unknown_methods")
                .and_then(serde_json::Value::as_str),
            Some(DAEMON_UNKNOWN_METHOD_CODE)
        );
        assert!(
            result
                .pointer("/forward_compat/v2_migration")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|policy| policy.contains(METHOD_CAPABILITIES))
        );
        assert_eq!(
            result
                .pointer("/authorization/ee.daemon.context")
                .and_then(serde_json::Value::as_str),
            Some(DaemonAuthority::SameUidWorkspace.as_wire_label())
        );
        assert_eq!(
            result
                .pointer("/authorization/ee.daemon.shutdown")
                .and_then(serde_json::Value::as_str),
            Some(DaemonAuthority::SameUid.as_wire_label())
        );
    }

    #[test]
    fn dispatch_telemetry_returns_contention_report() {
        let request = DaemonRequest::new(
            "req-telemetry-001",
            TEST_AGENT_ID,
            METHOD_TELEMETRY,
            serde_json::json!({}),
        );
        let response = dispatch(&request);
        assert!(
            response.error.is_none(),
            "telemetry dispatch should succeed: {:?}",
            response.error
        );
        let result = response.result.as_ref().expect("telemetry returns result");
        assert_eq!(
            result.get("schemaTag").and_then(serde_json::Value::as_str),
            Some(crate::models::contention::CONTENTION_DIAG_SCHEMA_V1),
            "telemetry result is an ee.diag.contention.v1 report"
        );
        // The report always carries an overall posture, and the two
        // process-global sources the daemon snapshots (group-commit,
        // singleflight) are present rather than listed as unavailable.
        assert!(
            result.get("overallPosture").is_some(),
            "report carries an overall posture"
        );
        assert!(
            result.get("singleflight").is_some(),
            "singleflight posture is snapshotted in-process"
        );
        assert!(
            result.get("groupCommit").is_some(),
            "group-commit telemetry is snapshotted in-process"
        );
    }

    #[test]
    fn telemetry_method_is_same_uid_authorized() {
        assert_eq!(
            daemon_method_authority(METHOD_TELEMETRY),
            Some(DaemonAuthority::SameUid)
        );
    }

    #[test]
    fn daemon_write_params_from_value_parses_remember_inputs() {
        let value = serde_json::json!({
            "workspacePath": "/tmp/ws",
            "content": "remember this",
            "tags": "a,b",
            "confidence": 0.5,
        });
        let params = DaemonWriteParams::from_value(&value).expect("valid write params");
        assert_eq!(params.workspace_path, std::path::PathBuf::from("/tmp/ws"));
        assert_eq!(params.content, "remember this");
        assert_eq!(params.level, "episodic", "level defaults to episodic");
        assert_eq!(params.kind, "fact", "kind defaults to fact");
        assert_eq!(params.tags.as_deref(), Some("a,b"));
        assert!((params.confidence - 0.5).abs() < f32::EPSILON);
        assert!(
            params.auto_link,
            "auto_link defaults true for ee-remember parity"
        );
        assert!(
            params.propose_candidates,
            "propose_candidates defaults true"
        );
        // options() borrows the owned strings without panicking.
        assert_eq!(params.options().content, "remember this");
        assert!(!params.options().dry_run);
        assert!(params.options().valid_from.is_none());
        assert!(params.options().valid_to.is_none());
        let mut legacy_payload = params.to_payload();
        assert!(params.agent_name.is_none());
        for field in [
            "dry_run",
            "valid_from",
            "valid_to",
            "agent_name",
            "idempotency_key",
        ] {
            legacy_payload
                .as_object_mut()
                .expect("payload")
                .remove(field);
        }
        assert_eq!(
            DaemonWriteParams::from_payload(&legacy_payload).expect("legacy actor payload"),
            params
        );
    }

    #[test]
    fn daemon_write_params_require_content_and_workspace() {
        let missing_content = serde_json::json!({ "workspacePath": "/tmp/ws" });
        assert!(DaemonWriteParams::from_value(&missing_content).is_err());
        let missing_workspace = serde_json::json!({ "content": "x" });
        assert!(DaemonWriteParams::from_value(&missing_workspace).is_err());
        let not_object = serde_json::json!("nope");
        assert!(DaemonWriteParams::from_value(&not_object).is_err());
        for value in [
            serde_json::json!({ "workspacePath": "/tmp/ws", "content": null }),
            serde_json::json!({
                "workspacePath": null, "workspace_path": "/tmp/ws", "content": "x",
            }),
            serde_json::json!({
                "workspace_path": null, "workspace": "/tmp/ws", "content": "x",
            }),
            serde_json::json!({ "workspace": null, "content": "x" }),
        ] {
            assert!(
                DaemonWriteParams::from_value(&value).is_err(),
                "required strings cannot be null or fall through to a later alias: {value}"
            );
        }
    }

    #[test]
    fn daemon_write_params_nullable_strings_round_trip_through_rpc_and_actor() {
        for present in 0_u8..128 {
            let expected = DaemonWriteParams {
                workspace_path: PathBuf::from("/tmp/daemon-write-roundtrip"),
                content: "Preserve every optional write string.".to_owned(),
                level: "procedural".to_owned(),
                kind: "rule".to_owned(),
                tags: (present & 1 != 0).then(|| "a,b".to_owned()),
                confidence: 0.5,
                source: (present & 2 != 0).then(|| "manual://roundtrip".to_owned()),
                workflow_id: (present & 4 != 0).then(|| "workflow-roundtrip".to_owned()),
                agent_name: (present & 32 != 0).then(|| "caller-roundtrip".to_owned()),
                idempotency_key: (present & 64 != 0).then(|| "retry-roundtrip".to_owned()),
                typed_field_assignments: Vec::new(),
                valid_from: (present & 8 != 0).then(|| "2020-01-01T00:00:00Z".to_owned()),
                valid_to: (present & 16 != 0).then(|| "2120-01-01T00:00:00Z".to_owned()),
                dry_run: false,
                auto_link: false,
                propose_candidates: false,
            };
            let payload = expected.to_payload();
            let mut omitted = payload.clone();
            for (field, value) in [
                ("tags", expected.tags.as_deref()),
                ("source", expected.source.as_deref()),
                ("workflow_id", expected.workflow_id.as_deref()),
                ("agent_name", expected.agent_name.as_deref()),
                ("idempotency_key", expected.idempotency_key.as_deref()),
                ("valid_from", expected.valid_from.as_deref()),
                ("valid_to", expected.valid_to.as_deref()),
            ] {
                assert_eq!(
                    payload.get(field),
                    Some(&serde_json::to_value(value).expect("optional string")),
                    "the typed actor payload retains its explicit nullable shape"
                );
                if value.is_none() {
                    omitted
                        .as_object_mut()
                        .expect("payload object")
                        .remove(field);
                }
            }
            for wire in [payload, omitted] {
                let parsed = DaemonWriteParams::from_value(&wire).expect("valid RPC params");
                assert_eq!(
                    parsed, expected,
                    "RPC roundtrip for optional mask {present}"
                );
                assert_eq!(
                    DaemonWriteParams::from_payload(&wire).expect("valid actor payload"),
                    expected,
                    "actor roundtrip for optional mask {present}"
                );
                assert_eq!(
                    DaemonWriteParams::from_payload(&parsed.to_payload())
                        .expect("RPC forwards typed payload to the actor"),
                    expected
                );
            }
        }
    }

    #[test]
    fn daemon_write_params_null_optional_strings_match_omission() {
        let base = serde_json::json!({
            "workspacePath": "/tmp/daemon-write-null",
            "content": "Null optional strings are absent.",
        });
        let expected = DaemonWriteParams::from_value(&base).expect("minimal write params");
        for field in [
            "level",
            "kind",
            "tags",
            "source",
            "workflow",
            "workflowId",
            "workflow_id",
            "agentName",
            "agent_name",
            "validFrom",
            "valid_from",
            "validTo",
            "valid_to",
        ] {
            let mut value = base.clone();
            value[field] = serde_json::Value::Null;
            assert_eq!(
                DaemonWriteParams::from_value(&value).expect("null optional string"),
                expected,
                "null must match omission for {field}"
            );
        }
    }

    #[test]
    fn daemon_write_agent_aliases_normalize_without_falling_back_to_later_identity() {
        for (aliases, expected) in [
            (
                serde_json::json!({ "agentName": "  Amber Finch  " }),
                Some("Amber Finch"),
            ),
            (
                serde_json::json!({ "agent_name": "  Cedar-Pine  " }),
                Some("Cedar-Pine"),
            ),
            (
                serde_json::json!({ "agentName": "", "agent_name": "ignored" }),
                None,
            ),
            (
                serde_json::json!({ "agentName": "  \t ", "agent_name": "ignored" }),
                None,
            ),
            (
                serde_json::json!({ "agentName": null, "agent_name": "ignored" }),
                None,
            ),
            (
                serde_json::json!({ "agentName": "Amber Finch", "agent_name": 42 }),
                Some("Amber Finch"),
            ),
        ] {
            let mut value = serde_json::json!({
                "workspacePath": "/tmp/daemon-write-agent", "content": "Keep caller attribution.",
            });
            for (key, alias_value) in aliases.as_object().expect("alias object") {
                value[key.as_str()] = alias_value.clone();
            }
            let params = DaemonWriteParams::from_value(&value).expect("valid caller identity");
            assert_eq!(params.agent_name.as_deref(), expected, "{aliases}");
            assert_eq!(
                DaemonWriteParams::from_payload(&params.to_payload()).expect("actor identity"),
                params
            );
            let mut actor_payload = params.to_payload();
            actor_payload["agent_name"] =
                serde_json::json!(expected.map(|name| format!("  {name}  ")));
            assert_eq!(
                DaemonWriteParams::from_payload(&actor_payload).expect("normalize actor identity"),
                params
            );
        }
    }

    #[test]
    fn daemon_write_rejects_ambiguous_agent_names_before_source_mutation() {
        let fixture = DaemonRememberReportFixture::new();
        for name in [
            "first; agent:second",
            "first,second",
            "first|second",
            "first\nsecond",
            "first\tsecond",
            "first\0second",
        ] {
            let mut payload = fixture
                .params("Reject ambiguous producer attribution.")
                .to_payload();
            payload["agent_name"] = serde_json::json!(name);
            assert!(DaemonWriteParams::from_payload(&payload).is_err());
            let operation = crate::core::write_owner::WriteOperation::Custom {
                operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_owned(),
                payload: payload.clone(),
            };
            assert!(execute_daemon_txn_batch(&[operation]).is_err());
            let mut request =
                DaemonRequest::new("req-invalid-agent", TEST_AGENT_ID, METHOD_WRITE, payload);
            request.workspace_id = Some(fixture.workspace_path.display().to_string());
            let response = dispatch_write(&request, None);
            assert_eq!(
                response.error.expect("reject invalid caller").code,
                DAEMON_WRITE_PARAMS_INVALID_CODE
            );
        }
        fixture.assert_no_source_write();
    }

    #[test]
    fn daemon_write_params_workflow_aliases_use_first_present_even_when_null() {
        for (aliases, expected) in [
            (
                serde_json::json!({
                    "workflow": "first", "workflowId": "second", "workflow_id": "third",
                }),
                Some("first"),
            ),
            (
                serde_json::json!({
                    "workflow": null, "workflowId": "second", "workflow_id": "third",
                }),
                None,
            ),
            (
                serde_json::json!({ "workflowId": "second", "workflow_id": "third" }),
                Some("second"),
            ),
            (
                serde_json::json!({ "workflowId": null, "workflow_id": "third" }),
                None,
            ),
            (serde_json::json!({ "workflow_id": "third" }), Some("third")),
            (serde_json::json!({ "workflow_id": null }), None),
            (
                serde_json::json!({ "workflow": "", "workflowId": "second" }),
                Some(""),
            ),
            (
                serde_json::json!({ "workflow": "first", "workflowId": null }),
                Some("first"),
            ),
            (
                serde_json::json!({ "workflow": "first", "workflowId": 42 }),
                Some("first"),
            ),
            (
                serde_json::json!({ "workflow": null, "workflowId": 42 }),
                None,
            ),
        ] {
            let mut value = serde_json::json!({
                "workspacePath": "/tmp/daemon-write-alias",
                "content": "Alias order is explicit.",
            });
            for (key, alias_value) in aliases.as_object().expect("alias object") {
                value[key.as_str()] = alias_value.clone();
            }
            let params = DaemonWriteParams::from_value(&value).expect("first alias is valid");
            assert_eq!(params.workflow_id.as_deref(), expected, "{aliases}");
            assert_eq!(
                DaemonWriteParams::from_payload(&params.to_payload())
                    .expect("actor payload preserves alias resolution"),
                params
            );
        }
    }

    #[test]
    fn daemon_write_params_invalid_optional_strings_are_rejected_before_source_write() {
        let workspace = private_tempdir();
        for (field, fallback) in [
            ("level", None),
            ("kind", None),
            ("tags", None),
            ("source", None),
            ("workflow", Some("workflowId")),
            ("workflowId", Some("workflow_id")),
            ("workflow_id", None),
            ("agentName", Some("agent_name")),
            ("agent_name", None),
            ("idempotencyKey", Some("idempotency_key")),
            ("idempotency_key", None),
            ("validFrom", Some("valid_from")),
            ("valid_from", None),
            ("validTo", Some("valid_to")),
            ("valid_to", None),
        ] {
            for invalid in [
                serde_json::json!(false),
                serde_json::json!(42),
                serde_json::json!(0.5),
                serde_json::json!(["value"]),
                serde_json::json!({ "value": "string" }),
            ] {
                let mut value = serde_json::json!({
                    "workspacePath": workspace.path(),
                    "content": "An invalid option must not write a memory.",
                });
                value[field] = invalid;
                if let Some(fallback) = fallback {
                    value[fallback] = serde_json::json!("later-valid-alias");
                }
                let expected = format!("field `{field}` must be a string");
                assert_eq!(
                    DaemonWriteParams::from_value(&value).expect_err("invalid string type"),
                    expected
                );
                let mut request = DaemonRequest::new(
                    "req-invalid-write-string",
                    TEST_AGENT_ID,
                    METHOD_WRITE,
                    value,
                );
                request.workspace_id = Some(workspace.path().display().to_string());
                let response = dispatch_write(&request, None);
                let error = response.error.as_ref().expect("reject before dispatch");
                assert_eq!(error.code, DAEMON_WRITE_PARAMS_INVALID_CODE);
                assert_eq!(error.message, expected);
                assert!(response.result.is_none());
                assert_eq!(response.request_id, request.request_id);
                assert_eq!(response.agent_id, request.agent_id);
                assert_eq!(response.workspace_id, request.workspace_id);
            }
        }
        assert!(
            fs::read_dir(workspace.path())
                .expect("inspect rejected-write workspace")
                .next()
                .is_none(),
            "invalid optional strings must not create any store or source-write artifacts"
        );
    }

    #[test]
    fn daemon_write_controls_preserve_first_present_alias_semantics() {
        let mut value = serde_json::json!({
            "workspacePath": "/tmp/daemon-write-controls",
            "content": "Preview an explicitly bounded memory.",
            "validFrom": "2020-01-01T00:00:00Z",
            "valid_from": 42,
            "validTo": "2120-01-01T00:00:00Z",
            "valid_to": false,
            "dryRun": true,
            "dry_run": "ignored later alias",
        });
        let params = DaemonWriteParams::from_value(&value).expect("first aliases win");
        assert_eq!(params.options().valid_from, Some("2020-01-01T00:00:00Z"));
        assert_eq!(params.options().valid_to, Some("2120-01-01T00:00:00Z"));
        assert!(params.options().dry_run);
        value["validFrom"] = serde_json::Value::Null;
        value["validTo"] = serde_json::Value::Null;
        value["dryRun"] = serde_json::json!(false);
        let params = DaemonWriteParams::from_value(&value).expect("null is first-present absence");
        assert!(params.options().valid_from.is_none());
        assert!(params.options().valid_to.is_none());
        assert!(!params.options().dry_run);
        assert_eq!(
            DaemonWriteParams::from_payload(&params.to_payload()).expect("actor roundtrip"),
            params
        );
    }

    #[test]
    fn daemon_write_rejects_unknown_controls_and_malformed_confidence_before_routing() {
        let fixture = DaemonRememberReportFixture::new();
        let mut invalid_fields = vec![
            (
                "idempotencyKeyTypo",
                serde_json::json!("must-not-be-ignored"),
            ),
            ("allowSecretMention", serde_json::json!(true)),
            ("dry_run_typo", serde_json::json!(true)),
        ];
        for invalid in [
            serde_json::Value::Null,
            serde_json::json!("0.2"),
            serde_json::json!(false),
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!(-0.01),
            serde_json::json!(1.0000000001),
            serde_json::json!(1e100),
        ] {
            invalid_fields.push(("confidence", invalid));
        }
        for field in ["dryRun", "dry_run"] {
            for invalid in [
                serde_json::Value::Null,
                serde_json::json!("true"),
                serde_json::json!(1),
            ] {
                invalid_fields.push((field, invalid));
            }
        }
        let database_before = fs::read(&fixture.database_path).expect("database before rejection");
        for (field, invalid) in invalid_fields {
            let mut params = fixture
                .params("Invalid controls must never write a memory.")
                .to_payload();
            params[field] = invalid;
            let mut request = DaemonRequest::new(
                "req-invalid-write-control",
                TEST_AGENT_ID,
                METHOD_WRITE,
                params,
            );
            request.workspace_id = Some(fixture.workspace_path.display().to_string());
            let response = dispatch_write(&request, None);
            let error = response.error.expect("reject before routing");
            assert_eq!(error.code, DAEMON_WRITE_PARAMS_INVALID_CODE, "{field}");
            assert!(error.message.contains(field), "{}", error.message);
            assert!(response.result.is_none());
        }
        assert_eq!(
            fs::read(&fixture.database_path).expect("unchanged database"),
            database_before
        );
        fixture.assert_no_source_write();
    }

    #[test]
    fn daemon_context_params_null_optional_strings_match_omission() {
        let base = serde_json::json!({
            "workspacePath": "/tmp/daemon-context-null",
            "task": "Optional context strings use the same decoder.",
        });
        let expected = DaemonContextParams::from_value(&base).expect("minimal context params");
        assert!(
            expected.profile.is_none(),
            "omission must preserve configured defaults"
        );
        for field in [
            "profile",
            "speed",
            "sourceMode",
            "source_mode",
            "packProfile",
            "pack_profile",
            "resourceProfile",
            "resource_profile",
            "databasePath",
            "database_path",
            "database",
            "indexDir",
            "index_dir",
        ] {
            let mut value = base.clone();
            value[field] = serde_json::Value::Null;
            assert_eq!(
                DaemonContextParams::from_value(&value).expect("null optional context string"),
                expected,
                "null must match omission for {field}"
            );
        }
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_context_resolves_configured_profile_and_budget_with_explicit_overrides() {
        const CHILD_MARKER: &str = "EIDETIC_TEST_DAEMON_CONTEXT_PACK_DEFAULTS";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let user_root = private_tempdir();
            let output = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .arg("--exact")
            .arg("daemon::server::tests::daemon_context_resolves_configured_profile_and_budget_with_explicit_overrides")
            .arg("--nocapture")
            .env(CHILD_MARKER, "1")
            .env("XDG_CONFIG_HOME", user_root.path())
            .env("XDG_DATA_HOME", user_root.path())
            .env_remove(EnvVar::Profile.name())
            .env_remove(EnvVar::MaxTokens.name())
            .output()
            .expect("isolated pack-defaults test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"));
            return;
        }

        let fixture = DaemonRememberReportFixture::new();
        let workspace_id = fixture.workspace_path.display().to_string();
        let policy = DaemonDispatchPolicy::for_workspace(workspace_id.clone());
        let shutdown = AtomicBool::new(false);
        let dispatch_pack = |overrides: serde_json::Value| {
            let mut params = serde_json::json!({
                "workspacePath": fixture.workspace_path,
                "task": "Use the configured pack policy.",
                "sourceMode": "lexical_only",
                "speed": "instant",
                "readOnly": true,
            });
            params
                .as_object_mut()
                .expect("pack params")
                .extend(overrides.as_object().expect("pack overrides").clone());
            let mut request = DaemonRequest::new(
                "req-context-pack-defaults",
                TEST_AGENT_ID,
                METHOD_CONTEXT,
                params,
            );
            request.workspace_id = Some(workspace_id.clone());
            dispatch_with_echo_policy_and_workspace_inner(
                &request, false, &policy, &shutdown, false, None,
            )
        };
        let assert_request =
            |response: DaemonResponse, profile: &str, max_tokens: u32, candidate_pool: u32| {
                assert!(response.error.is_none(), "{response:?}");
                let result = response.result.expect("canonical pack response");
                assert_eq!(result["success"], true, "{result}");
                assert_eq!(result["data"]["request"]["profile"], profile);
                assert_eq!(result["data"]["request"]["maxTokens"], max_tokens);
                assert_eq!(result["data"]["request"]["candidatePool"], candidate_pool);
            };

        // Explicit small budgets avoid host-dependent operating-profile caps.
        assert_request(
            dispatch_pack(serde_json::json!({"maxTokens": 1200, "candidatePool": 8})),
            "balanced",
            1200,
            8,
        );
        let user_config_dir =
            PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("isolated user config root"))
                .join("ee");
        fs::create_dir_all(&user_config_dir).expect("user config directory");
        fs::write(
            user_config_dir.join("config.toml"),
            "[pack]\ndefault_profile = \"orientation\"\ndefault_max_tokens = 2400\ncandidate_pool = 13\n[memory]\ninclude_global = false\n",
        )
        .expect("user pack defaults");
        for overrides in [serde_json::json!({}), serde_json::json!({"profile": null})] {
            assert_request(dispatch_pack(overrides), "orientation", 2400, 13);
        }

        let project_config = fixture.workspace_path.join(".ee/config.toml");
        fs::write(
            &project_config,
            "[pack]\ndefault_profile = \"thorough\"\ndefault_max_tokens = 2500\ncandidate_pool = 17\n",
        )
        .expect("workspace pack defaults");
        for overrides in [serde_json::json!({}), serde_json::json!({"profile": null})] {
            assert_request(dispatch_pack(overrides), "thorough", 2500, 17);
        }
        assert_request(
            dispatch_pack(serde_json::json!({
                "profile": "balanced", "maxTokens": 1200, "candidatePool": 8,
            })),
            "balanced",
            1200,
            8,
        );

        fs::write(
            &project_config,
            "[pack]\ndefault_profile = \"verbose\"\ndefault_max_tokens = 2500\ncandidate_pool = 17\n",
        )
        .expect("invalid configured profile");
        for overrides in [serde_json::json!({}), serde_json::json!({"profile": null})] {
            let response = dispatch_pack(overrides);
            let error = response
                .error
                .expect("invalid profile is not silently balanced");
            assert_eq!(error.code, DAEMON_CONTEXT_EXECUTION_FAILED_CODE);
            assert!(error.message.contains("pack.default_profile"), "{error:?}");
        }
        assert_request(
            dispatch_pack(serde_json::json!({"profile": "compact"})),
            "compact",
            2500,
            17,
        );
    }

    #[test]
    fn daemon_context_forwards_scope_temporal_and_task_controls_with_aliases() {
        let workspace = private_tempdir();
        let workspace_path = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace");
        let workspace_id = workspace_path.to_string_lossy().into_owned();
        let value = serde_json::json!({
            "workspacePath": workspace_path,
            "task": "Verify release provenance",
            "beadId": "bd-release",
            "taskPaths": ["src/signing.rs", "src/release.rs", "src/release.rs"],
            "memoryScope": "verified",
            "noGlobal": true,
            "strictScope": true,
            "sourceMode": "lexical_only",
            "strictSourceMode": true,
            "asOf": "2030-01-01T02:00:00+02:00",
            "includeTombstoned": true,
            "includeExpired": true,
            "includeFuture": true,
            "includeStale": true,
            "requireFreshSentinels": true,
            "relevanceFloor": 0.0,
            "pprWeight": 0.25,
            "changedSymbols": ["src/signing.rs::verify", "validate_release"],
            "changedSymbolsFromGit": true,
            "redaction": "strict",
            "noLod": true,
            "readOnly": true,
        });
        let params = DaemonContextParams::from_value(&value).expect("typed context controls");
        let options = params
            .context_options(&workspace_id)
            .expect("authorized controls");
        assert_eq!(options.bead_id.as_deref(), Some("bd-release"));
        assert_eq!(options.task_paths, ["src/release.rs", "src/signing.rs"]);
        assert_eq!(options.memory_scope, MemoryScope::Verified);
        assert!(options.no_global);
        assert!(options.strict_scope);
        assert_eq!(options.source_mode, SearchSourceMode::LexicalOnly);
        assert!(options.strict_source_mode);
        assert_eq!(
            options.as_of.expect("temporal bound").to_rfc3339(),
            "2030-01-01T00:00:00+00:00"
        );
        assert!(options.include_tombstoned);
        assert!(options.include_expired);
        assert!(options.include_future);
        assert!(options.include_stale);
        assert!(options.require_fresh_sentinels);
        assert_eq!(options.relevance_floor, Some(0.0));
        assert_eq!(options.ppr_weight, Some(0.25));
        assert_eq!(
            options.changed_symbols,
            ["src/signing.rs::verify", "validate_release"]
        );
        assert!(options.changed_symbols_from_git);
        assert_eq!(options.redaction_level, RedactionLevel::Strict);
        assert!(options.no_lod);
        assert!(!options.persist_pack);

        for (canonical, alias) in [
            ("beadId", "bead_id"),
            ("taskPaths", "task_paths"),
            ("memoryScope", "memory_scope"),
            ("noGlobal", "no_global"),
            ("strictScope", "strict_scope"),
            ("sourceMode", "source_mode"),
            ("strictSourceMode", "strict_source_mode"),
            ("asOf", "as_of"),
            ("includeTombstoned", "include_tombstoned"),
            ("includeExpired", "include_expired"),
            ("includeFuture", "include_future"),
            ("includeStale", "include_stale"),
            ("requireFreshSentinels", "require_fresh_sentinels"),
            ("relevanceFloor", "relevance_floor"),
            ("pprWeight", "ppr_weight"),
            ("changedSymbols", "changed_symbols"),
            ("changedSymbolsFromGit", "changed_symbols_from_git"),
            ("redaction", "redactionLevel"),
            ("redaction", "redaction_level"),
            ("noLod", "no_lod"),
        ] {
            let mut aliased = value.clone();
            let object = aliased.as_object_mut().expect("context object");
            let field = object.remove(canonical).expect("canonical control");
            object.insert(alias.to_owned(), field);
            assert_eq!(
                DaemonContextParams::from_value(&aliased).expect("supported alias"),
                params,
                "{alias} must carry the same core control"
            );
        }
        let literal = DaemonContextParams::from_value(&serde_json::json!({
            "workspacePath": workspace_path,
            "task": "literal selectors",
            "taskPaths": "src/path with spaces.rs",
            "changedSymbols": "module::method with spaces",
        }))
        .expect("single literal selectors");
        assert_eq!(literal.task_paths, ["src/path with spaces.rs"]);
        assert_eq!(literal.changed_symbols, ["module::method with spaces"]);
    }

    #[test]
    fn daemon_context_rejects_ambiguous_or_invalid_constraints_before_admission() {
        let workspace = private_tempdir();
        let workspace_path = workspace
            .path()
            .canonicalize()
            .expect("canonical workspace");
        let policy = DaemonDispatchPolicy::for_workspace(workspace_path.display().to_string());
        let shutdown = AtomicBool::new(false);
        let mut invalid_controls = vec![
            serde_json::json!({"memoryScope": "everywhere"}),
            serde_json::json!({"memoryScope": "self"}),
            serde_json::json!({"memory_scope": "team"}),
            serde_json::json!({"memoryScope": null}),
            serde_json::json!({"memoryScope": "verified", "memory_scope": "swarm"}),
            serde_json::json!({"noGlobal": null}),
            serde_json::json!({"noGlobal": "true"}),
            serde_json::json!({"no_global": 1}),
            serde_json::json!({"noGlobal": true, "no_global": false}),
            serde_json::json!({"strictScope": "true"}),
            serde_json::json!({"strictScope": null}),
            serde_json::json!({"strictSourceMode": true, "strict_source_mode": false}),
            serde_json::json!({"asOf": "2030-01-01"}),
            serde_json::json!({"asOf": null}),
            serde_json::json!({"asOf": true}),
            serde_json::json!({"taskPaths": null}),
            serde_json::json!({"taskPaths": ["src/main.rs", 1]}),
            serde_json::json!({"taskPaths": [""]}),
            serde_json::json!({"taskPaths": ["../outside.rs"]}),
            serde_json::json!({"taskPaths": ["/tmp/outside.rs"]}),
            serde_json::json!({"taskPaths": ["src/**/*.rs"]}),
            serde_json::json!({"taskPaths": vec!["src/main.rs"; 65]}),
            serde_json::json!({"changedSymbols": {"symbol": "verify"}}),
            serde_json::json!({"changedSymbols": ["verify", null]}),
            serde_json::json!({"changedSymbolsFromGit": 1}),
            serde_json::json!({"relevanceFloor": -0.001}),
            serde_json::json!({"relevanceFloor": "0.5"}),
            serde_json::json!({"relevanceFloor": null}),
            serde_json::json!({"pprWeight": 1.0000000001}),
            serde_json::json!({"pprWeight": 1e100}),
            serde_json::json!({"redaction": "invalid"}),
            serde_json::json!({"redaction": null}),
            serde_json::json!({"noLod": "false"}),
            serde_json::json!({"memoryScpoe": "verified"}),
            serde_json::json!({"filters": {"tags": ["private"]}}),
        ];
        for field in [
            "includeTombstoned",
            "includeExpired",
            "includeFuture",
            "includeStale",
            "requireFreshSentinels",
        ] {
            let mut controls = serde_json::Map::new();
            controls.insert(field.to_owned(), serde_json::Value::Null);
            invalid_controls.push(serde_json::Value::Object(controls));
        }
        for controls in invalid_controls {
            let mut params = serde_json::json!({
                "workspacePath": workspace_path,
                "task": "Reject invalid context before touching the store",
            });
            params
                .as_object_mut()
                .expect("context params")
                .extend(controls.as_object().expect("control object").clone());
            let mut request = DaemonRequest::new(
                "req-invalid-context-control",
                TEST_AGENT_ID,
                METHOD_CONTEXT,
                params,
            );
            request.workspace_id = Some(workspace_path.display().to_string());
            let response = dispatch_context_with_admission(
                &request,
                &shutdown,
                &policy,
                false,
                None,
                |_, _, _, _| panic!("invalid controls reached admission: {controls}"),
            );
            let error = response.error.expect("reject invalid control");
            assert_eq!(error.code, DAEMON_CONTEXT_PARAMS_INVALID_CODE, "{controls}");
            assert!(response.result.is_none());
            assert_eq!(response.request_id, request.request_id);
            assert_eq!(response.agent_id, request.agent_id);
            assert_eq!(response.workspace_id, request.workspace_id);
        }
        assert!(
            fs::read_dir(&workspace_path)
                .expect("inspect rejected context workspace")
                .next()
                .is_none(),
            "invalid context controls must not create database/index/pack artifacts"
        );
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_context_rejects_agent_scopes_without_using_the_daemon_identity() {
        use crate::core::index::{IndexRebuildOptions, IndexRebuildStatus};
        use std::collections::BTreeSet;

        const CHILD_MARKER: &str = "EIDETIC_TEST_DAEMON_CONTEXT_AGENT_SCOPE";
        const DAEMON_AGENT: &str = "daemon-owner";
        const CALLER_AGENT: &str = "context-caller";
        const DAEMON_MEMORY: &str = "mem_00000000000000000000005921";
        const CALLER_MEMORY: &str = "mem_00000000000000000000005922";
        if std::env::var_os(CHILD_MARKER).is_none() {
            let user_root = private_tempdir();
            let output = std::process::Command::new(
                std::env::current_exe().expect("current test executable"),
            )
            .arg("--exact")
            .arg("daemon::server::tests::daemon_context_rejects_agent_scopes_without_using_the_daemon_identity")
            .arg("--nocapture")
            .env(CHILD_MARKER, "1")
            .env(EnvVar::AgentName.name(), DAEMON_AGENT)
            .env("XDG_CONFIG_HOME", user_root.path())
            .env("XDG_DATA_HOME", user_root.path())
            .env_remove(EnvVar::Profile.name())
            .env_remove(EnvVar::MaxTokens.name())
            .output()
            .expect("isolated agent-scope test");
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"));
            return;
        }

        assert_eq!(
            crate::core::memory_scope::current_agent_name().as_deref(),
            Some(DAEMON_AGENT)
        );
        let fixture = DaemonRememberReportFixture::new();
        fs::write(
            fixture.workspace_path.join(".ee/config.toml"),
            "[memory]\ninclude_global = false\n",
        )
        .expect("isolated memory policy");
        let connection =
            crate::db::DbConnection::open_file(&fixture.database_path).expect("fixture connection");
        for (id, agent, content, tags) in [
            (
                DAEMON_MEMORY,
                DAEMON_AGENT,
                "Quasar scope deployment requires verifying detached release signatures before publication.",
                Vec::new(),
            ),
            (
                CALLER_MEMORY,
                CALLER_AGENT,
                "Quasar scope testing covers transaction rollback and recovery after database contention.",
                vec!["global".to_owned()],
            ),
        ] {
            connection
                .insert_memory_with_timestamps(
                    id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: fixture.workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "fact".to_owned(),
                        content: content.to_owned(),
                        workflow_id: None,
                        confidence: 0.9,
                        utility: 0.8,
                        importance: 0.7,
                        provenance_uri: Some("test://daemon-context-agent-scope".to_owned()),
                        trust_class: "human_explicit".to_owned(),
                        trust_subclass:
                            crate::core::memory_scope::remember_trust_subclass_for_agent(
                                "ee remember",
                                Some(agent),
                            ),
                        tags,
                        valid_from: None,
                        valid_to: None,
                    },
                    "2020-01-01T00:00:00Z",
                    "2020-01-01T00:00:00Z",
                    id,
                )
                .expect("agent-owned fixture memory");
        }
        connection.close().expect("close fixture writer");
        let rebuilt = crate::core::index::rebuild_index(&IndexRebuildOptions {
            workspace_path: fixture.workspace_path.clone(),
            database_path: Some(fixture.database_path.clone()),
            index_dir: None,
            dry_run: false,
        })
        .expect("rebuild fixture index");
        assert_eq!(rebuilt.status, IndexRebuildStatus::Success);
        let database_before = fs::read(&fixture.database_path).expect("source before requests");
        let workspace_id = fixture.workspace_path.display().to_string();
        let policy = DaemonDispatchPolicy::for_workspace(workspace_id.clone());
        let shutdown = AtomicBool::new(false);
        let dispatch_pack = |scope: &str, read_only: bool| {
            let mut request = DaemonRequest::new(
                format!("req-context-agent-scope-{scope}-{read_only}"),
                CALLER_AGENT,
                METHOD_CONTEXT,
                serde_json::json!({
                    "workspacePath": fixture.workspace_path,
                    "databasePath": fixture.database_path,
                    "task": "quasar scope",
                    "sourceMode": "lexical_only",
                    "strictSourceMode": true,
                    "speed": "instant",
                    "profile": "balanced",
                    "candidatePool": 8,
                    "maxTokens": 1200,
                    "relevanceFloor": 0.0,
                    "noLod": true,
                    "memoryScope": scope,
                    "readOnly": read_only,
                }),
            );
            request.workspace_id = Some(workspace_id.clone());
            let response = dispatch_with_echo_policy_and_workspace_inner(
                &request, false, &policy, &shutdown, false, None,
            );
            assert_eq!(response.request_id, request.request_id);
            assert_eq!(response.agent_id, CALLER_AGENT);
            assert_eq!(response.workspace_id, request.workspace_id);
            response
        };

        for scope in ["self", "team"] {
            for read_only in [false, true] {
                let response = dispatch_pack(scope, read_only);
                assert!(response.result.is_none(), "{response:?}");
                let error = response.error.expect("agent-specific scope refused");
                assert_eq!(error.code, DAEMON_CONTEXT_PARAMS_INVALID_CODE);
                assert!(
                    error
                        .message
                        .contains("agent-specific memory scopes remain local")
                );
            }
        }
        assert!(policy.read_pools.state.lock().unwrap().stores.is_empty());
        assert_eq!(
            fs::read(&fixture.database_path).expect("source after rejected requests"),
            database_before,
            "rejected persisted packs must not create retrieval audits or pack records"
        );

        // Shared scopes remain usable by a caller whose identity differs from
        // the daemon, and continue to honor their evidence admission rules.
        for (scope, expected) in [
            ("workspace", vec![DAEMON_MEMORY, CALLER_MEMORY]),
            ("global", vec![CALLER_MEMORY]),
        ] {
            let response = dispatch_pack(scope, true);
            assert!(response.error.is_none(), "{response:?}");
            let result = response.result.expect("shared-scope pack");
            assert_eq!(result["success"], true, "{result}");
            let ids: BTreeSet<_> = result["data"]["pack"]["items"]
                .as_array()
                .expect("pack items")
                .iter()
                .map(|item| {
                    item["memoryId"]
                        .as_str()
                        .expect("memory identity")
                        .to_owned()
                })
                .collect();
            assert_eq!(
                ids,
                expected
                    .into_iter()
                    .map(str::to_owned)
                    .collect::<BTreeSet<_>>()
            );
        }
        assert_eq!(
            fs::read(&fixture.database_path).expect("source after read-only controls"),
            database_before
        );
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn daemon_context_matches_core_scope_temporal_and_native_rule_admission() {
        use crate::core::index::{IndexRebuildOptions, IndexRebuildStatus};
        use std::collections::BTreeSet;

        const VERIFIED: &str = "mem_00000000000000000000005911";
        const ASSERTED: &str = "mem_00000000000000000000005912";
        const EXPIRED: &str = "mem_00000000000000000000005913";
        const FUTURE: &str = "mem_00000000000000000000005914";
        const RULE: &str = "rule_00000000000000000000005911";
        const QUERY: &str = "quasar release";
        const AS_OF: &str = "2030-01-01T00:00:00Z";

        let fixture = DaemonRememberReportFixture::new();
        fs::create_dir_all(fixture.workspace_path.join("src/signing"))
            .expect("native rule directory");
        let connection =
            crate::db::DbConnection::open_file(&fixture.database_path).expect("fixture connection");
        for (id, content, trust, valid_from, valid_to) in [
            (
                VERIFIED,
                "Quasar release validation uses detached artifact signatures from the release key.",
                "human_explicit",
                None,
                None,
            ),
            (
                ASSERTED,
                "Quasar release investigation hypothesizes the old upload gateway truncates large payloads.",
                "agent_assertion",
                None,
                None,
            ),
            (
                EXPIRED,
                "Quasar release migration previously required manual FTP upload to the legacy mirror.",
                "human_explicit",
                None,
                Some("2029-01-01T00:00:00Z"),
            ),
            (
                FUTURE,
                "Quasar release distribution will move to signed OCI registries after platform approval.",
                "human_explicit",
                Some("2031-01-01T00:00:00Z"),
                None,
            ),
        ] {
            connection
                .insert_memory_with_timestamps(
                    id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: fixture.workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "fact".to_owned(),
                        content: content.to_owned(),
                        workflow_id: None,
                        confidence: 0.9,
                        utility: 0.8,
                        importance: 0.7,
                        provenance_uri: Some("test://daemon-context-controls".to_owned()),
                        trust_class: trust.to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: valid_from.map(str::to_owned),
                        valid_to: valid_to.map(str::to_owned),
                    },
                    "2020-01-01T00:00:00Z",
                    "2020-01-01T00:00:00Z",
                    id,
                )
                .expect("fixture memory");
        }
        connection
            .insert_procedural_rule(
                RULE,
                &crate::db::CreateProceduralRuleInput {
                    workspace_id: fixture.workspace_id.clone(),
                    content: "For quasar release signing changes, compare both detached signatures before publishing artifacts.".to_owned(),
                    confidence: 0.95,
                    utility: 0.9,
                    importance: 0.8,
                    trust_class: "human_explicit".to_owned(),
                    scope: "directory".to_owned(),
                    scope_pattern: Some("src/signing".to_owned()),
                    maturity: "validated".to_owned(),
                    protected: false,
                    source_memory_ids: vec![VERIFIED.to_owned()],
                    tags: Vec::new(),
                },
            )
            .expect("directory-scoped native rule");
        connection.close().expect("close fixture writer");
        let rebuilt = crate::core::index::rebuild_index(&IndexRebuildOptions {
            workspace_path: fixture.workspace_path.clone(),
            database_path: Some(fixture.database_path.clone()),
            index_dir: None,
            dry_run: false,
        })
        .expect("rebuild fixture index");
        assert_eq!(rebuilt.status, IndexRebuildStatus::Success);
        let database_before = fs::read(&fixture.database_path).expect("source before retrieval");

        let base = serde_json::json!({
            "workspacePath": fixture.workspace_path,
            "databasePath": fixture.database_path,
            "task": QUERY,
            "sourceMode": "lexical_only",
            "strictSourceMode": true,
            "speed": "instant",
            "candidatePool": 20,
            "maxTokens": 4000,
            "relevanceFloor": 0.0,
            "noCoverageFill": true,
            "noLod": true,
            "readOnly": true,
        });
        let workspace_id = fixture.workspace_path.display().to_string();
        let policy = DaemonDispatchPolicy::for_workspace(workspace_id.clone());
        let shutdown = AtomicBool::new(false);
        for (scope, include_temporal, task_paths, expected) in [
            (
                MemoryScope::Workspace,
                false,
                Vec::new(),
                vec![VERIFIED, ASSERTED],
            ),
            (MemoryScope::Verified, false, Vec::new(), vec![VERIFIED]),
            (
                MemoryScope::Verified,
                true,
                vec!["src/signing/check.rs"],
                vec![VERIFIED, EXPIRED, FUTURE, RULE],
            ),
        ] {
            // Set the reference controls independently of daemon decoding so
            // a dropped wire field cannot make two equally wrong packs pass.
            let mut core_options = DaemonContextParams::from_value(&base)
                .expect("base params")
                .context_options(&workspace_id)
                .expect("base options");
            core_options.memory_scope = scope;
            core_options.as_of = Some(
                chrono::DateTime::parse_from_rfc3339(AS_OF)
                    .expect("reference timestamp")
                    .with_timezone(&chrono::Utc),
            );
            core_options.include_expired = include_temporal;
            core_options.include_future = include_temporal;
            core_options.task_paths = task_paths.iter().map(|path| (*path).to_owned()).collect();
            let direct = crate::core::context::run_context_pack(&core_options)
                .expect("canonical scoped pack");
            let direct_ids: BTreeSet<_> = direct
                .data
                .pack
                .items
                .iter()
                .map(|item| item.memory_id.to_string())
                .chain(
                    direct
                        .data
                        .pack
                        .rule_items
                        .iter()
                        .map(|item| item.rule_id.clone()),
                )
                .collect();
            let expected: BTreeSet<_> = expected.into_iter().map(str::to_owned).collect();
            assert_eq!(
                direct_ids, expected,
                "fixture must exercise each admission control"
            );

            let mut params = base.clone();
            params["memoryScope"] = serde_json::json!(scope.as_str());
            params["asOf"] = serde_json::json!(AS_OF);
            params["includeExpired"] = serde_json::json!(include_temporal);
            params["includeFuture"] = serde_json::json!(include_temporal);
            params["taskPaths"] = serde_json::json!(task_paths);
            let mut request = DaemonRequest::new(
                "req-context-admission-parity",
                TEST_AGENT_ID,
                METHOD_CONTEXT,
                params,
            );
            request.workspace_id = Some(workspace_id.clone());
            let response = dispatch_with_echo_policy_and_workspace_inner(
                &request, false, &policy, &shutdown, false, None,
            );
            assert!(response.error.is_none(), "{response:?}");
            let result = response.result.expect("daemon context result");
            assert_eq!(result["success"], true, "{result}");
            let daemon_ids: BTreeSet<_> = result["data"]["pack"]["items"]
                .as_array()
                .expect("pack items")
                .iter()
                .map(|item| {
                    item["memoryId"]
                        .as_str()
                        .or_else(|| item["ruleId"].as_str())
                        .expect("native item identity")
                        .to_owned()
                })
                .collect();
            assert_eq!(daemon_ids, direct_ids, "{result}");
        }

        let mut strict_params = base;
        strict_params["memoryScope"] = serde_json::json!("verified");
        strict_params["strictScope"] = serde_json::json!(true);
        let mut strict_request = DaemonRequest::new(
            "req-context-strict-scope",
            TEST_AGENT_ID,
            METHOD_CONTEXT,
            strict_params,
        );
        strict_request.workspace_id = Some(workspace_id);
        let withheld = dispatch_with_echo_policy_and_workspace_inner(
            &strict_request,
            false,
            &policy,
            &shutdown,
            false,
            None,
        );
        assert!(withheld.error.is_none(), "{withheld:?}");
        assert!(
            withheld
                .degraded_codes
                .iter()
                .any(|code| code == "scope_strict_excluded_evidence")
        );
        assert!(
            withheld.result.expect("strict scope report")["data"]["pack"]["items"]
                .as_array()
                .expect("withheld pack items")
                .is_empty(),
            "strict scope must preserve core's all-results-withheld contract"
        );
        assert_eq!(
            fs::read(&fixture.database_path).expect("source after read-only packs"),
            database_before,
            "scope/temporal/path requests and strict rejection must leave the source unchanged"
        );
    }

    #[test]
    fn write_method_is_same_uid_workspace_authorized() {
        assert_eq!(
            daemon_method_authority(METHOD_WRITE),
            Some(DaemonAuthority::SameUidWorkspace)
        );
    }

    #[test]
    fn write_journal_method_is_same_uid_workspace_authorized() {
        assert_eq!(
            daemon_method_authority(METHOD_WRITE_JOURNAL),
            Some(DaemonAuthority::SameUidWorkspace)
        );
        assert_eq!(
            daemon_method_authority(METHOD_WRITE_JOURNAL_V2),
            Some(DaemonAuthority::SameUidWorkspace)
        );
    }

    #[test]
    fn dispatch_journal_rejects_invalid_params() {
        // No router (unbound) + bad params -> params-invalid RPC error, before
        // any DB work. Exercises the journal dispatch path without a workspace.
        let mut request = DaemonRequest::new(
            "req-journal-bad",
            TEST_AGENT_ID,
            METHOD_WRITE_JOURNAL,
            serde_json::json!({ "not": "journal params" }),
        );
        request.workspace_id = Some("journal-ws".to_string());
        let response = dispatch_journal(&request, None);
        let error = response.error.as_ref().expect("invalid params -> error");
        assert_eq!(error.code, DAEMON_JOURNAL_PARAMS_INVALID_CODE);
    }

    #[test]
    fn dispatch_journal_rejects_missing_or_mismatched_database_without_writes() {
        let mut fixture = DaemonRememberReportFixture::new();
        let default_database = fixture.redirect_storage();
        let missing_database = fixture.workspace_path.join("missing-journal.db");
        let default_before = fs::read(&default_database).expect("default source before rejection");
        let selected_before =
            fs::read(&fixture.database_path).expect("selected source before rejection");
        let params = serde_json::to_value(fixture.journal_params("Rejected store binding."))
            .expect("journal payload");
        for database in [
            None,
            Some(serde_json::json!(default_database)),
            Some(serde_json::json!("selected-store/ee.db")),
            Some(serde_json::json!(missing_database)),
        ] {
            let mut payload = params.clone();
            if let Some(database) = database {
                payload["database_path"] = database;
            } else {
                payload
                    .as_object_mut()
                    .expect("journal object")
                    .remove("database_path");
            }
            for method in [METHOD_WRITE_JOURNAL, METHOD_WRITE_JOURNAL_V2] {
                let mut request = DaemonRequest::new(
                    "req-journal-store-mismatch",
                    TEST_AGENT_ID,
                    method,
                    payload.clone(),
                );
                request.workspace_id = Some(fixture.workspace_path.display().to_string());
                let response = dispatch_journal(&request, None);
                let error = response.error.expect("unbound store must be rejected");
                assert_eq!(error.code, DAEMON_JOURNAL_PARAMS_INVALID_CODE);
                assert!(response.result.is_none());
            }
        }
        assert_eq!(fs::read(&default_database).unwrap(), default_before);
        assert_eq!(fs::read(&fixture.database_path).unwrap(), selected_before);
        assert!(!missing_database.exists());
    }

    #[test]
    fn queued_journal_revalidates_store_before_transaction() {
        use crate::core::write_owner::WriteOperation;

        let mut fixture = DaemonRememberReportFixture::new();
        let journal = fixture.journal_params("This entry was admitted before config changed.");
        assert_eq!(
            journal.database_path().expect("initial store admission"),
            fixture.database_path
        );
        let queued = WriteOperation::Custom {
            operation_type: DaemonJournalParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(journal).expect("queued journal payload"),
        };
        let default_database = fixture.redirect_storage();
        let default_before = fs::read(&default_database).expect("original source before batch");
        let selected_before =
            fs::read(&fixture.database_path).expect("configured source before batch");
        let error = execute_daemon_txn_batch(&[
            fixture.operation("A queued neighbor must not commit to the changed store."),
            queued,
        ])
        .expect_err("configuration drift must reject the batch before any write");
        assert!(
            error
                .message()
                .contains("differs from the daemon's configured store")
        );
        assert_eq!(fs::read(&default_database).unwrap(), default_before);
        assert_eq!(fs::read(&fixture.database_path).unwrap(), selected_before);
    }

    #[test]
    fn mixed_journal_outcome_batch_rolls_back_as_one_transaction() {
        let dir = tempfile::Builder::new()
            .prefix("daemon-mixed-batch")
            .tempdir_in(std::env::temp_dir())
            .expect("tempdir");
        let workspace_path = dir.path().canonicalize().expect("canonical workspace");
        let database_path = workspace_path.join(".ee").join("ee.db");
        std::fs::create_dir_all(workspace_path.join(".ee")).expect("create .ee");
        let workspace_id = "wsp_00000000000000000000009991".to_string();
        let memory_id = "mem_00000000000000000000009992".to_string();
        let connection = crate::db::DbConnection::open_file(&database_path).expect("open db");
        connection.migrate().expect("migrate");
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: Some("daemon mixed batch".to_string()),
                },
            )
            .expect("workspace");
        connection
            .insert_memory(
                &memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "procedural".to_string(),
                    kind: "rule".to_string(),
                    content: "Use daemon mixed batch transaction tests.".to_string(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    provenance_uri: Some("test://daemon-mixed-batch".to_string()),
                    trust_class: "human_explicit".to_string(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("memory");

        let journal_id = crate::core::journal::generate_journal_entry_id();
        let journal = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonJournalParams::ACTOR_OPERATION_TYPE.to_string(),
            payload: serde_json::to_value(DaemonJournalParams {
                workspace_path: workspace_path.clone(),
                database_path: database_path.clone(),
                workspace_id: workspace_id.clone(),
                entry_id: Some(journal_id),
                agent_name: Some("daemon-test".to_string()),
                session_key: None,
                kind: "note".to_string(),
                source: "manual".to_string(),
                body: "journal row staged before failing outcome".to_string(),
                structured: None,
                redaction_report: "{}".to_string(),
                instruction_risk: "none".to_string(),
            })
            .expect("journal payload"),
        };
        let invalid_outcome = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonOutcomeParams::ACTOR_OPERATION_TYPE.to_string(),
            payload: serde_json::to_value(DaemonOutcomeParams {
                workspace_path: workspace_path.clone(),
                event_id: "bad-feedback-id".to_string(),
                workspace_id: workspace_id.clone(),
                target_type: "memory".to_string(),
                target_id: memory_id,
                signal: "helpful".to_string(),
                weight: 1.0,
                source_type: "outcome_observed".to_string(),
                source_id: Some("daemon-test".to_string()),
                reason: Some("force invalid event id rollback".to_string()),
                evidence_json: None,
                session_id: None,
                actor: Some("daemon-test".to_string()),
                audit_id: crate::db::generate_audit_id(),
                details: None,
            })
            .expect("outcome payload"),
        };

        let result = execute_daemon_txn_batch(&[journal, invalid_outcome]);
        assert!(result.is_err(), "invalid outcome id should fail the batch");
        let entries = connection
            .list_journal_entries(
                &workspace_id,
                &crate::db::JournalEntryListFilter {
                    limit: 10,
                    ..crate::db::JournalEntryListFilter::default()
                },
            )
            .expect("list journal entries");
        assert!(
            entries.is_empty(),
            "journal insert must roll back when a later outcome op fails"
        );
    }

    #[test]
    fn invalid_daemon_remember_batch_does_not_create_store() {
        let dir = tempfile::Builder::new()
            .prefix("daemon-invalid-remember-batch")
            .tempdir_in(std::env::temp_dir())
            .expect("tempdir");
        let workspace_path = dir.path().canonicalize().expect("canonical workspace");
        let store_dir = workspace_path.join(".ee");
        let database_path = store_dir.join("ee.db");
        let remember_op =
            |content: &str, kind: &str| crate::core::write_owner::WriteOperation::Custom {
                operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_string(),
                payload: serde_json::to_value(DaemonWriteParams {
                    workspace_path: workspace_path.clone(),
                    content: content.to_string(),
                    level: "episodic".to_string(),
                    kind: kind.to_string(),
                    tags: None,
                    confidence: 0.8,
                    source: Some("manual://daemon-invalid-remember-batch".to_string()),
                    workflow_id: None,
                    agent_name: None,
                    idempotency_key: None,
                    typed_field_assignments: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                    dry_run: false,
                    auto_link: false,
                    propose_candidates: false,
                })
                .expect("remember payload"),
            };

        let result = execute_daemon_txn_batch(&[
            remember_op("Valid row before the invalid row.", "fact"),
            remember_op("Cross-wired row must reject the batch.", "semantic"),
        ]);
        let error = result.expect_err("cross-wired remember must reject the batch");
        assert_eq!(
            error.code(),
            crate::core::memory::REMEMBER_KIND_IS_LEVEL_CODE
        );
        assert!(
            !database_path.exists(),
            "invalid daemon remember batch must not create the database"
        );
        assert!(
            !store_dir.exists(),
            "invalid daemon remember batch must not create the store directory"
        );
    }

    #[test]
    fn valid_daemon_remember_batch_requires_an_initialized_store() {
        let dir = tempfile::Builder::new()
            .prefix("daemon-storeless-remember-batch")
            .tempdir_in(std::env::temp_dir())
            .expect("tempdir");
        let workspace_path = dir.path().join("addressed-but-uninitialized");
        let database_path = workspace_path.join(".ee").join("ee.db");
        let operation = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_string(),
            payload: serde_json::to_value(DaemonWriteParams {
                workspace_path: workspace_path.clone(),
                content: "A valid daemon write must not initialize its own store.".to_string(),
                level: "episodic".to_string(),
                kind: "fact".to_string(),
                tags: None,
                confidence: 0.8,
                source: Some("manual://daemon-storeless-remember-batch".to_string()),
                workflow_id: None,
                agent_name: None,
                idempotency_key: None,
                typed_field_assignments: Vec::new(),
                valid_from: None,
                valid_to: None,
                dry_run: false,
                auto_link: false,
                propose_candidates: false,
            })
            .expect("remember payload"),
        };

        let error = execute_daemon_txn_batch(&[operation])
            .expect_err("a daemon write must reject an uninitialized addressed store");
        assert!(matches!(
            error,
            crate::models::DomainError::WorkspaceStoreMissing { .. }
        ));
        assert!(!workspace_path.exists());
        assert!(!database_path.exists());
    }

    #[test]
    fn daemon_remember_batch_commits_memories_and_drains_index_jobs() {
        let dir = tempfile::Builder::new()
            .prefix("daemon-remember-batch")
            .tempdir_in(std::env::temp_dir())
            .expect("tempdir");
        let workspace_path = dir.path().canonicalize().expect("canonical workspace");
        let database_path = workspace_path.join(".ee").join("ee.db");
        std::fs::create_dir_all(workspace_path.join(".ee")).expect("create .ee");
        let initialized = crate::db::DbConnection::open_file(&database_path)
            .expect("initialize daemon fixture database");
        initialized
            .migrate()
            .expect("migrate daemon fixture database");
        let workspace_id = crate::models::WorkspaceId::from_uuid(uuid::Uuid::now_v7()).to_string();
        initialized
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("daemon remember report".to_owned()),
                },
            )
            .expect("workspace");
        let _embedder_guard =
            crate::core::index::install_test_hash_workspace_embedder(&workspace_id);
        initialized.close().expect("close daemon fixture database");

        let remember_op = |content: &str, agent_name: Option<&str>| {
            crate::core::write_owner::WriteOperation::Custom {
                operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_string(),
                payload: serde_json::to_value(DaemonWriteParams {
                    workspace_path: workspace_path.clone(),
                    content: content.to_string(),
                    level: "procedural".to_string(),
                    kind: "rule".to_string(),
                    tags: Some("daemon-batch".to_string()),
                    confidence: 0.8,
                    source: Some("manual://daemon-remember-batch".to_string()),
                    workflow_id: None,
                    agent_name: agent_name.map(str::to_owned),
                    idempotency_key: None,
                    typed_field_assignments: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                    dry_run: false,
                    auto_link: false,
                    propose_candidates: false,
                })
                .expect("remember payload"),
            }
        };

        let callers = [Some("Amber Finch"), Some("Cedar-Pine"), None];
        let results = execute_daemon_txn_batch(&[
            remember_op("Daemon remember batch row one.", callers[0]),
            remember_op("Daemon remember batch row two.", callers[1]),
            remember_op("Daemon remember batch row three.", callers[2]),
        ])
        .expect("remember batch");
        assert_eq!(results.len(), 3);
        let memory_ids = results
            .iter()
            .zip(callers)
            .map(|(result, caller)| match result {
                crate::core::write_owner::WriteResult::MemoryCommitted { memory } => {
                    assert_eq!(memory.index_status, "indexed");
                    let report = memory.report.as_ref().expect("full remember report");
                    assert!(report.persisted);
                    assert_eq!(report.index_status, "indexed");
                    assert_eq!(
                        report.index_job_id.as_deref(),
                        Some(memory.index_job_id.as_str())
                    );
                    assert_eq!(report.workspace_id, workspace_id);
                    assert_eq!(report.producer.identity.agent_name.as_deref(), caller);
                    memory.memory_id.clone()
                }
                other => panic!("expected successful memory result, got {other:?}"),
            })
            .collect::<Vec<_>>();
        for (result, expected_content) in results.into_iter().zip([
            "Daemon remember batch row one.",
            "Daemon remember batch row two.",
            "Daemon remember batch row three.",
        ]) {
            let wire = daemon_write_result_json(result);
            assert_eq!(wire["success"], true);
            assert_eq!(wire["persisted"], true);
            assert_eq!(wire["indexStatus"], "indexed");
            assert_eq!(wire["reportStatus"], "complete");
            assert_eq!(
                wire.pointer("/remember/data/content")
                    .and_then(serde_json::Value::as_str),
                Some(expected_content)
            );
            assert_eq!(
                wire.pointer("/remember/data/memoryId"),
                wire.get("entityId")
            );
            assert_eq!(
                wire.pointer("/remember/data/index_job_id"),
                wire.get("indexJobId")
            );
            assert_eq!(
                wire.pointer("/remember/data/index_status"),
                wire.get("indexStatus")
            );
        }

        let connection = crate::db::DbConnection::open_file(&database_path).expect("open db");
        let mut workspace_id = None;
        for (memory_id, caller) in memory_ids.iter().zip(callers) {
            let memory = connection
                .get_memory(memory_id)
                .expect("query memory")
                .expect("memory exists");
            assert_eq!(
                crate::core::memory_scope::memory_producer_agent(&memory).as_deref(),
                caller
            );
            workspace_id = Some(memory.workspace_id);
        }
        let workspace_id = workspace_id.expect("workspace id");
        let pending = connection
            .list_pending_search_index_jobs(&workspace_id, None)
            .expect("pending jobs");
        assert!(
            pending.is_empty(),
            "daemon remember batch should drain deferred memory index jobs"
        );
        let status =
            crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                workspace_path: workspace_path.clone(),
                database_path: Some(database_path.clone()),
                index_dir: None,
            })
            .expect("daemon batch index status");
        assert_eq!(status.health, crate::core::index::IndexHealth::Ready);
        assert_eq!(status.db_generation, status.index_generation);
        assert_eq!(
            status
                .index_document_counts
                .as_ref()
                .map(|counts| counts.memories),
            Some(3)
        );
        let search = crate::core::search::run_search_with_filters(
            &crate::core::search::SearchOptions {
                workspace_path,
                database_path: Some(database_path),
                index_dir: None,
                query: "Daemon remember batch row".to_owned(),
                limit: 10,
                speed: crate::search::SpeedMode::Instant,
                explain: false,
                as_of: None,
                include_tombstoned: false,
                include_expired: false,
                include_future: false,
                include_stale: false,
                relevance_floor: Some(0.0),
                dedup_mode: crate::core::search::SearchDedupMode::DocId,
                source_mode: crate::core::search::SearchSourceMode::LexicalOnly,
                strict_source_mode: true,
                memory_scope: crate::models::MemoryScope::Workspace,
                no_global: false,
                strict_scope: false,
            },
            None,
            &[],
        )
        .expect("daemon batch search");
        let actual_ids = search
            .results
            .into_iter()
            .map(|hit| hit.doc_id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            actual_ids,
            memory_ids.into_iter().collect(),
            "daemon batch response IDs must be exactly searchable without a manual rebuild"
        );
    }

    #[test]
    fn daemon_keyed_remember_advertises_and_normalizes_the_retry_contract() {
        let capabilities = daemon_capabilities_result(&DaemonDispatchPolicy::default());
        assert_eq!(
            capabilities["method_schemas"][METHOD_WRITE]["idempotency"],
            DAEMON_REMEMBER_IDEMPOTENCY_SCHEMA_V1
        );
        let mut value = serde_json::json!({
            "workspacePath": "/tmp/keyed-daemon-contract",
            "content": "The explicit retry key is separate from request correlation.",
            "idempotencyKey": "  durable-retry  ",
            "idempotency_key": 42,
        });
        let params = DaemonWriteParams::from_value(&value).expect("first key alias wins");
        assert_eq!(params.idempotency_key.as_deref(), Some("durable-retry"));
        assert_eq!(
            DaemonWriteParams::from_payload(&params.to_payload()).expect("actor key roundtrip"),
            params
        );
        value["idempotencyKey"] = serde_json::Value::Null;
        assert!(
            DaemonWriteParams::from_value(&value)
                .expect("null first alias stays absent")
                .idempotency_key
                .is_none()
        );
        for invalid in [
            String::new(),
            "   ".to_owned(),
            "retry\nkey".to_owned(),
            "k".repeat(129),
        ] {
            value["idempotencyKey"] = serde_json::json!(invalid);
            assert!(DaemonWriteParams::from_value(&value).is_err());
        }
    }

    #[test]
    fn daemon_typed_fields_require_key_and_strict_assignment_arrays() {
        let base = serde_json::json!({
            "workspacePath": "/tmp/daemon-typed-fields",
            "content": "Record the chosen verification route.",
            "kind": "decision",
            "idempotencyKey": "typed-retry",
        });
        let assignments = vec!["chosen=remote verification".to_owned()];
        for field in ["typedFieldAssignments", "typed_field_assignments"] {
            let mut value = base.clone();
            value[field] = serde_json::json!(assignments);
            let params = DaemonWriteParams::from_value(&value).expect("typed RPC request");
            assert_eq!(params.typed_field_assignments, assignments);
            assert_eq!(
                DaemonWriteParams::from_payload(&params.to_payload()).expect("typed actor request"),
                params
            );
            value["idempotencyKey"] = serde_json::Value::Null;
            assert!(DaemonWriteParams::from_value(&value).is_err());
            let mut payload = params.to_payload();
            payload["idempotency_key"] = serde_json::Value::Null;
            assert!(DaemonWriteParams::from_payload(&payload).is_err());
        }
        for malformed in [
            serde_json::Value::Null,
            serde_json::json!({"chosen": "remote verification"}),
            serde_json::json!("chosen=remote verification"),
            serde_json::json!(["chosen=remote verification", 42]),
        ] {
            let mut value = base.clone();
            value["typedFieldAssignments"] = malformed.clone();
            assert!(DaemonWriteParams::from_value(&value).is_err());
            let mut payload = DaemonWriteParams::from_value(&base)
                .expect("base request")
                .to_payload();
            payload["typed_field_assignments"] = malformed;
            assert!(DaemonWriteParams::from_payload(&payload).is_err());
        }
        let capabilities = daemon_capabilities_result(&DaemonDispatchPolicy::default());
        assert_eq!(
            capabilities["method_schemas"][METHOD_WRITE]["typed_fields"],
            crate::models::memory::TYPED_MEMORY_FIELDS_SCHEMA_V2
        );
    }

    #[test]
    fn daemon_keyed_typed_fields_survive_preview_commit_and_replay() {
        let fixture = DaemonRememberReportFixture::new();
        let mut params = fixture.params("Quasar releases use signed artifact checksums.");
        params.kind = "decision".to_owned();
        params.agent_name = Some("structured-memory-caller".to_owned());
        params.idempotency_key = Some("typed-daemon-retry".to_owned());
        params.typed_field_assignments = vec![
            "chosen=signed artifact checksums".to_owned(),
            "options=unverified artifacts".to_owned(),
            "options=signed artifact checksums".to_owned(),
            "rationale=verify before publication".to_owned(),
        ];
        params.dry_run = true;
        let preview = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(preview["success"], true);
        assert_eq!(preview["dryRun"], true);
        assert_eq!(
            preview["remember"]["data"]["typedFields"]["chosen"],
            "signed artifact checksums"
        );
        fixture.assert_no_source_write();

        params.dry_run = false;
        let created = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        fixture.assert_committed(&created, &params.content);
        assert_eq!(created["indexStatus"], "indexed");
        assert_eq!(
            created["remember"]["data"]["typedFields"],
            preview["remember"]["data"]["typedFields"]
        );
        assert_eq!(
            created["remember"]["data"]["producer"]["identity"]["agentName"],
            "structured-memory-caller"
        );
        let memory_id = created["entityId"].as_str().expect("created identity");
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("typed readback");
        let stored = connection
            .get_memory_typed_fields_json(memory_id)
            .expect("read typed sidecar")
            .expect("typed sidecar persisted");
        let stored: serde_json::Value = serde_json::from_str(&stored).expect("typed JSON");
        assert_eq!(
            stored["schema"],
            crate::models::memory::TYPED_MEMORY_FIELDS_SCHEMA_V2
        );
        assert_eq!(stored["fields"], created["remember"]["data"]["typedFields"]);
        let before = connection
            .logical_table_digests()
            .expect("committed source");
        let replay = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(replay["success"], true);
        assert_eq!(replay["outcome"], "already_recorded");
        assert_eq!(replay["entityId"], memory_id);
        assert_eq!(replay["indexStatus"], "indexed");
        assert_eq!(
            connection.logical_table_digests().expect("replay source"),
            before
        );

        params.typed_field_assignments[0] = "chosen=unverified artifacts".to_owned();
        let conflict = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(conflict["success"], false);
        assert_eq!(
            conflict["error"]["code"],
            crate::core::memory::REMEMBER_IDEMPOTENCY_CONFLICT_CODE
        );
        assert_eq!(
            connection.logical_table_digests().expect("conflict source"),
            before
        );
    }

    #[test]
    fn daemon_keyed_typed_fields_reject_invalid_metadata_without_a_source_write() {
        let fixture = DaemonRememberReportFixture::new();
        let mut params = fixture.params("Invalid typed metadata must not leave a memory behind.");
        params.kind = "decision".to_owned();
        params.idempotency_key = Some("invalid-typed-fields".to_owned());
        for (assignment, code) in [
            (
                "unknown_field=value",
                crate::core::memory::TYPED_FIELD_UNKNOWN_CODE,
            ),
            (
                "not-an-assignment",
                crate::core::memory::TYPED_FIELD_INVALID_CODE,
            ),
        ] {
            params.typed_field_assignments = vec![assignment.to_owned()];
            let rejected = daemon_write_result_json(execute_keyed_daemon_remember(&params));
            assert_eq!(rejected["success"], false);
            assert_eq!(rejected["error"]["code"], code);
            assert_eq!(
                rejected["error"]["details"]["schema"],
                crate::models::memory::TYPED_MEMORY_FIELDS_SCHEMA_V2
            );
            assert!(rejected["error"]["details"]["validFields"].is_array());
            assert!(rejected["error"]["repair"].is_string());
            fixture.assert_no_source_write();
        }
    }

    #[test]
    fn daemon_keyed_remember_returns_original_receipt_without_repeating_source_writes() {
        let fixture = DaemonRememberReportFixture::new();
        let content = "A lost daemon acknowledgement must not duplicate this memory.";
        let mut params = fixture.params(content);
        params.agent_name = Some("socket-caller".to_owned());
        params.idempotency_key = Some("durable-daemon-retry".to_owned());
        let mut request = DaemonRequest::new(
            "first-correlation",
            "transport-agent",
            METHOD_WRITE,
            params.to_payload(),
        );
        request.workspace_id = Some(fixture.workspace_path.display().to_string());
        let first = dispatch_write(&request, None)
            .result
            .expect("created acknowledgement");
        fixture.assert_committed(&first, content);
        assert_eq!(
            first["idempotencySchema"],
            DAEMON_REMEMBER_IDEMPOTENCY_SCHEMA_V1
        );
        assert_eq!(first["idempotencyKey"], "durable-daemon-retry");
        assert_eq!(first["outcome"], "created");
        assert_eq!(first["dryRun"], false);
        assert_eq!(
            first["remember"]["schema"],
            crate::models::RESPONSE_SCHEMA_V2
        );
        assert_eq!(
            first["remember"]["data"]["producer"]["identity"]["agentName"],
            "socket-caller"
        );
        let memory_id = first["entityId"]
            .as_str()
            .expect("created memory")
            .to_owned();
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect first commit");
        let before = connection
            .logical_table_digests()
            .expect("source after first commit");
        let audit_bytes =
            fs::read(fixture.workspace_path.join(".ee/audit.jsonl")).expect("first audit append");
        request.request_id = "new-correlation-for-the-same-key".to_owned();
        let replay = dispatch_write(&request, None)
            .result
            .expect("replay acknowledgement");
        assert_eq!(replay["success"], true);
        assert_eq!(replay["outcome"], "already_recorded");
        assert_eq!(replay["persisted"], false);
        assert_eq!(replay["entityId"], memory_id);
        assert_eq!(replay["workspaceId"], fixture.workspace_id);
        assert_eq!(
            replay["workspacePath"],
            fixture.workspace_path.display().to_string()
        );
        assert!(replay["indexJobId"].is_null());
        assert_eq!(replay["remember"]["data"]["status"], "already_recorded");
        assert_eq!(replay["remember"]["data"]["memoryId"], memory_id);
        assert_eq!(
            replay["remember"]["data"]["idempotencyKey"],
            "durable-daemon-retry"
        );
        assert_eq!(replay["remember"]["data"]["persisted"], false);
        assert_eq!(
            connection.logical_table_digests().expect("replay source"),
            before
        );
        assert_eq!(
            fs::read(fixture.workspace_path.join(".ee/audit.jsonl")).expect("audit after replay"),
            audit_bytes
        );

        params.content = "Different content must not consume the old retry identity.".to_owned();
        request.params = params.to_payload();
        let conflict = dispatch_write(&request, None)
            .result
            .expect("conflict result");
        assert_eq!(conflict["success"], false);
        assert_eq!(
            conflict["error"]["code"],
            crate::core::memory::REMEMBER_IDEMPOTENCY_CONFLICT_CODE
        );
        assert_eq!(
            connection.logical_table_digests().expect("conflict source"),
            before
        );
    }

    #[test]
    fn daemon_keyed_preview_preserves_receipts_and_queued_publication() {
        let fixture = DaemonRememberReportFixture::new();
        let mut params = fixture.params("A keyed preview reserves no memory or retry receipt.");
        params.idempotency_key = Some("daemon-preview-key".to_owned());
        params.dry_run = true;
        let preview = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(preview["success"], true);
        assert_eq!(preview["outcome"], "created");
        assert_eq!(preview["persisted"], false);
        assert_eq!(preview["dryRun"], true);
        assert!(preview["indexJobId"].is_null());
        assert_eq!(preview["indexStatus"], "dry_run_not_queued");
        fixture.assert_no_source_write();
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect preview");
        assert!(
            connection
                .get_remember_idempotency_key(&fixture.workspace_id, "daemon-preview-key")
                .expect("preview receipt lookup")
                .is_none()
        );
        params.dry_run = false;
        let created = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        fixture.assert_committed(&created, &params.content);
        let before = connection.logical_table_digests().expect("created state");
        params.dry_run = true;
        let replay = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(replay["outcome"], "already_recorded");
        assert_eq!(replay["entityId"], created["entityId"]);
        assert_eq!(replay["persisted"], false);
        assert_eq!(replay["dryRun"], true);
        assert!(replay["indexJobId"].is_null());
        assert_eq!(replay["indexStatus"], "not_applicable");
        assert_eq!(
            connection
                .logical_table_digests()
                .expect("replay preview state"),
            before
        );
    }

    #[test]
    fn daemon_keyed_retry_recovers_a_receipt_after_post_commit_audit_failure() {
        let fixture = DaemonRememberReportFixture::new();
        fs::create_dir(fixture.workspace_path.join(".ee/audit.jsonl"))
            .expect("block optional audit file append");
        let mut params = fixture.params("The durable source survives an audit stream failure.");
        params.idempotency_key = Some("audit-stream-retry".to_owned());
        let failed = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(failed["success"], false);
        assert!(
            failed.get("persisted").is_none(),
            "an error must not deny a possible commit"
        );
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect committed receipt");
        let receipt = connection
            .get_remember_idempotency_key(&fixture.workspace_id, "audit-stream-retry")
            .expect("receipt query")
            .expect("the source and receipt committed before the audit append");
        let memories = connection
            .list_memories(&fixture.workspace_id, None, true)
            .expect("committed source");
        let audits = connection
            .list_audit_entries(Some(&fixture.workspace_id), None)
            .expect("committed audit");
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].id, receipt.memory_id);
        let generation = connection
            .get_workspace_generation(&fixture.workspace_id)
            .expect("committed generation");
        let replay = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(replay["success"], true);
        assert_eq!(replay["outcome"], "already_recorded");
        assert_eq!(replay["entityId"], receipt.memory_id);
        assert_eq!(replay["persisted"], false);
        assert_eq!(
            connection
                .list_memories(&fixture.workspace_id, None, true)
                .expect("replayed source"),
            memories
        );
        assert_eq!(
            connection
                .list_audit_entries(Some(&fixture.workspace_id), None)
                .expect("replayed audit"),
            audits
        );
        assert_eq!(
            connection
                .get_workspace_generation(&fixture.workspace_id)
                .expect("replayed generation"),
            generation
        );
        assert_eq!(
            connection
                .list_search_index_jobs(&fixture.workspace_id, None)
                .expect("one publication")
                .len(),
            1
        );
    }

    #[test]
    fn daemon_keyed_child_preview_cannot_replay_an_ancestor_receipt() {
        let fixture = DaemonRememberReportFixture::new();
        let mut params =
            fixture.params("A receipt belongs only to its explicitly addressed store.");
        params.idempotency_key = Some("ancestor-only-key".to_owned());
        let parent = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        fixture.assert_committed(&parent, &params.content);
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect ancestor");
        let before = connection.logical_table_digests().expect("ancestor source");
        let child = fixture.workspace_path.join("uninitialized-child");
        fs::create_dir(&child).expect("child directory without a store");
        params.workspace_path = child.clone();
        params.dry_run = true;
        let preview = daemon_write_result_json(execute_keyed_daemon_remember(&params));
        assert_eq!(preview["success"], true);
        assert_eq!(preview["outcome"], "created");
        assert_eq!(preview["dryRun"], true);
        assert_eq!(preview["persisted"], false);
        assert_eq!(preview["workspacePath"], child.display().to_string());
        assert_ne!(preview["workspaceId"], parent["workspaceId"]);
        assert_ne!(preview["entityId"], parent["entityId"]);
        assert_eq!(
            preview["remember"]["data"]["database_path"],
            child.join(".ee/ee.db").display().to_string()
        );
        assert!(!child.join(".ee").exists());
        assert_eq!(
            connection
                .logical_table_digests()
                .expect("unchanged ancestor"),
            before
        );
    }

    #[test]
    fn daemon_keyed_remember_preserves_compact_acknowledgements_and_store_admission() {
        use crate::core::memory::RememberOutcome;
        use crate::core::write_owner::WriteResult;
        let fixture = DaemonRememberReportFixture::new();
        let mut params =
            fixture.params("An oversized optional report cannot hide a committed key.");
        params.idempotency_key = Some("compact-keyed-receipt".to_owned());
        let WriteResult::MemoryRemembered { mut memory } = execute_keyed_daemon_remember(&params)
        else {
            panic!("expected controlled remember acknowledgement");
        };
        let RememberOutcome::Created(report) = &mut memory.outcome else {
            panic!("first key must create");
        };
        report.content = "r".repeat(crate::daemon::DAEMON_RESPONSE_MAX_BYTES);
        let memory_id = memory.memory_id.clone();
        let mut request = DaemonRequest::new(
            "compact-keyed",
            "transport",
            METHOD_WRITE,
            params.to_payload(),
        );
        request.workspace_id = Some(fixture.workspace_path.display().to_string());
        let response = daemon_write_response(&request, WriteResult::MemoryRemembered { memory });
        assert!(daemon_response_fits(
            &response,
            crate::daemon::DAEMON_RESPONSE_MAX_BYTES
        ));
        let result = response.result.expect("compact acknowledgement");
        assert_eq!(result["success"], true);
        assert_eq!(result["persisted"], true);
        assert_eq!(result["outcome"], "created");
        assert_eq!(result["idempotencyKey"], "compact-keyed-receipt");
        assert_eq!(result["entityId"], memory_id);
        assert_eq!(result["workspaceId"], fixture.workspace_id);
        assert_eq!(result["reportStatus"], "unavailable");
        assert!(result["remember"].is_null());
        assert!(result["rememberHuman"].is_null());
        assert!(
            result["indexJobId"]
                .as_str()
                .is_some_and(|id| !id.is_empty())
        );

        let absent = fixture.workspace_path.join("never-initialized");
        params.workspace_path = absent.clone();
        params.idempotency_key = Some("missing-store-key".to_owned());
        let rejected = execute_keyed_daemon_remember(&params);
        assert!(matches!(
            rejected,
            WriteResult::Failed {
                error: crate::models::DomainError::WorkspaceStoreMissing { .. }
            }
        ));
        assert!(
            !absent.exists(),
            "the daemon must not create an addressed store"
        );
    }

    #[test]
    fn daemon_keyed_boundaries_preserve_mixed_batch_successes_and_failures() {
        use crate::core::write_owner::{WriteOperation, WriteResult};
        let fixture = DaemonRememberReportFixture::new();
        let mut original =
            fixture.params("The original keyed memory is a durable feedback target.");
        original.idempotency_key = Some("mixed-original-key".to_owned());
        let initial = daemon_write_result_json(execute_keyed_daemon_remember(&original));
        let target_id = initial["entityId"]
            .as_str()
            .expect("original memory")
            .to_owned();
        let operation = |params: &DaemonWriteParams| WriteOperation::Custom {
            operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: params.to_payload(),
        };
        let mut conflict = original.clone();
        conflict.content =
            "This different content conflicts with the existing retry key.".to_owned();
        let mut fresh = fixture.params("A later independent keyed memory still commits.");
        fresh.idempotency_key = Some("mixed-next-key".to_owned());
        let journal_id = crate::core::journal::generate_journal_entry_id();
        let journal = WriteOperation::Custom {
            operation_type: DaemonJournalParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonJournalParams {
                workspace_path: fixture.workspace_path.clone(),
                database_path: fixture.database_path.clone(),
                workspace_id: fixture.workspace_id.clone(),
                entry_id: Some(journal_id.clone()),
                agent_name: Some("mixed-caller".to_owned()),
                session_key: None,
                kind: "note".to_owned(),
                source: "manual".to_owned(),
                body: "Journal success precedes a conflicting keyed request.".to_owned(),
                structured: None,
                redaction_report: "{}".to_owned(),
                instruction_risk: "none".to_owned(),
            })
            .expect("journal payload"),
        };
        let mut feedback_uuid = uuid::Uuid::now_v7().simple().to_string();
        feedback_uuid.truncate(26);
        let feedback_id = format!("fb_{feedback_uuid}");
        let outcome = WriteOperation::Custom {
            operation_type: DaemonOutcomeParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonOutcomeParams {
                workspace_path: fixture.workspace_path.clone(),
                event_id: feedback_id.clone(),
                workspace_id: fixture.workspace_id.clone(),
                target_type: "memory".to_owned(),
                target_id: target_id.clone(),
                signal: "helpful".to_owned(),
                weight: 1.0,
                source_type: "outcome_observed".to_owned(),
                source_id: Some("mixed-caller".to_owned()),
                reason: Some("Feedback succeeds after the keyed conflict.".to_owned()),
                evidence_json: None,
                session_id: None,
                actor: Some("mixed-caller".to_owned()),
                audit_id: crate::db::generate_audit_id(),
                details: None,
            })
            .expect("outcome payload"),
        };
        let operations = [
            journal,
            operation(&conflict),
            outcome,
            operation(&original),
            operation(&fresh),
        ];
        assert!(!batch_is_daemon_txn_coalescible(&operations));
        assert!(batch_is_daemon_txn_coalescible(&[
            fixture.operation("An unkeyed write stays coalescible.")
        ]));
        let results = execute_daemon_write_batch(&operations)
            .expect("an independent keyed failure must not fail already-committed neighbors");
        assert_eq!(results.len(), operations.len());
        assert_eq!(
            results
                .iter()
                .map(WriteResult::is_success)
                .collect::<Vec<_>>(),
            [true, false, true, true, true]
        );
        assert_eq!(results[0].entity_id(), Some(journal_id.as_str()));
        assert_eq!(results[2].entity_id(), Some(feedback_id.as_str()));
        assert_eq!(results[3].entity_id(), Some(target_id.as_str()));
        let replay = daemon_write_result_json(results[3].clone());
        assert_eq!(replay["outcome"], "already_recorded");
        assert_eq!(replay["persisted"], false);
        let fresh = daemon_write_result_json(results[4].clone());
        assert_eq!(fresh["outcome"], "created");
        assert_eq!(fresh["persisted"], true);
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect mixed outcomes");
        assert_eq!(
            connection
                .list_memories(&fixture.workspace_id, None, true)
                .expect("mixed memories")
                .len(),
            2
        );
        let journals = connection
            .list_journal_entries(
                &fixture.workspace_id,
                &crate::db::JournalEntryListFilter {
                    limit: 10,
                    ..Default::default()
                },
            )
            .expect("mixed journals");
        assert_eq!(journals.len(), 1);
        assert!(
            connection
                .get_feedback_event(&feedback_id)
                .expect("mixed feedback")
                .is_some()
        );
        assert!(
            connection
                .get_remember_idempotency_key(&fixture.workspace_id, "mixed-next-key")
                .expect("later receipt")
                .is_some()
        );
    }

    #[test]
    fn daemon_configured_store_routes_memory_receipts_journal_and_feedback_together() {
        use crate::core::write_owner::{WriteOperation, WriteResult};

        let mut fixture = DaemonRememberReportFixture::new();
        let default_database = fixture.redirect_storage();
        let default_before = fs::read(&default_database).expect("default source before writes");
        let mut keyed = fixture.params("A configured daemon receipt has one durable source.");
        keyed.idempotency_key = Some("configured-daemon-retry".to_owned());
        let created = daemon_write_result_json(execute_keyed_daemon_remember(&keyed));
        assert_eq!(created["success"], true, "{created}");
        assert_eq!(created["outcome"], "created");
        let memory_id = created["entityId"]
            .as_str()
            .expect("created memory")
            .to_owned();
        let replay = daemon_write_result_json(execute_keyed_daemon_remember(&keyed));
        assert_eq!(replay["success"], true, "{replay}");
        assert_eq!(replay["outcome"], "already_recorded");
        assert_eq!(replay["entityId"], memory_id);

        let journal_id = crate::core::journal::generate_journal_entry_id();
        let journal = WriteOperation::Custom {
            operation_type: DaemonJournalParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonJournalParams {
                workspace_path: fixture.workspace_path.clone(),
                database_path: fixture.database_path.clone(),
                workspace_id: fixture.workspace_id.clone(),
                entry_id: Some(journal_id.clone()),
                agent_name: Some("configured-daemon".to_owned()),
                session_key: None,
                kind: "note".to_owned(),
                source: "manual".to_owned(),
                body: "This journal belongs to the same configured source.".to_owned(),
                structured: None,
                redaction_report: "{}".to_owned(),
                instruction_risk: "none".to_owned(),
            })
            .expect("journal payload"),
        };
        let mut feedback_uuid = uuid::Uuid::now_v7().simple().to_string();
        feedback_uuid.truncate(26);
        let feedback_id = format!("fb_{feedback_uuid}");
        let outcome = WriteOperation::Custom {
            operation_type: DaemonOutcomeParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonOutcomeParams {
                workspace_path: fixture.workspace_path.clone(),
                event_id: feedback_id.clone(),
                workspace_id: fixture.workspace_id.clone(),
                target_type: "memory".to_owned(),
                target_id: memory_id.clone(),
                signal: "helpful".to_owned(),
                weight: 1.0,
                source_type: "outcome_observed".to_owned(),
                source_id: Some("configured-daemon".to_owned()),
                reason: Some("Keep feedback with its configured memory source.".to_owned()),
                evidence_json: None,
                session_id: None,
                actor: Some("configured-daemon".to_owned()),
                audit_id: crate::db::generate_audit_id(),
                details: None,
            })
            .expect("feedback payload"),
        };
        let results = execute_daemon_write_batch(&[
            journal,
            outcome,
            fixture.operation("An unkeyed neighbor shares the configured transaction."),
        ])
        .expect("configured mixed batch");
        assert_eq!(results.len(), 3);
        assert!(results.iter().all(WriteResult::is_success), "{results:?}");
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("selected source");
        assert_eq!(
            connection
                .list_memories(&fixture.workspace_id, None, true)
                .unwrap()
                .len(),
            2
        );
        let journals = connection
            .list_journal_entries(
                &fixture.workspace_id,
                &crate::db::JournalEntryListFilter {
                    limit: 10,
                    ..Default::default()
                },
            )
            .expect("selected journals");
        assert_eq!(journals.len(), 1);
        assert_eq!(journals[0].entry_id, journal_id);
        assert!(
            connection
                .get_feedback_event(&feedback_id)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            connection
                .get_remember_idempotency_key(&fixture.workspace_id, "configured-daemon-retry")
                .unwrap()
                .unwrap()
                .memory_id,
            memory_id
        );
        connection.close().expect("close selected source");
        assert_eq!(fs::read(&default_database).unwrap(), default_before);
        assert!(!fixture.workspace_path.join(".ee/index").exists());
        assert!(
            fixture
                .workspace_path
                .join("selected-index/nested")
                .is_dir()
        );
    }

    #[test]
    fn daemon_missing_or_invalid_configured_store_never_falls_back_to_default() {
        use crate::core::write_owner::WriteResult;

        for (config, missing) in [
            (
                "[storage]\ndatabase_path = \"never-created/state/ee.db\"\n",
                true,
            ),
            ("[storage]\ndatabase_path = 42\n", false),
        ] {
            let fixture = DaemonRememberReportFixture::new();
            fixture.seed_recent_memories("Preserve the original source.", None, 1);
            let before = fs::read(&fixture.database_path).unwrap();
            let _user_cfg = crate::core::config_surface::install_test_user_config(
                &fixture.workspace_path,
                config,
            )
            .unwrap();
            let mut keyed = fixture.params("A missing configured store must refuse the write.");
            keyed.idempotency_key = Some("missing-configured-key".to_owned());
            for result in [
                execute_write_operation(
                    &fixture.operation("Never write into the default fallback."),
                ),
                execute_keyed_daemon_remember(&keyed),
            ] {
                let WriteResult::Failed { error } = result else {
                    panic!("invalid configured source accepted a write: {result:?}");
                };
                if missing {
                    assert!(matches!(
                        error,
                        crate::models::DomainError::WorkspaceStoreMissing { .. }
                    ));
                } else {
                    assert!(matches!(
                        error,
                        crate::models::DomainError::Configuration { .. }
                    ));
                }
            }
            assert_eq!(fs::read(&fixture.database_path).unwrap(), before);
            assert!(!fixture.workspace_path.join("never-created").exists());
            assert!(!fixture.workspace_path.join(".ee/index").exists());
        }
    }

    #[test]
    fn daemon_configured_database_and_index_cannot_escape_through_symlinks() {
        use crate::core::write_owner::WriteResult;

        let fixture = DaemonRememberReportFixture::new();
        let outside = fixture._directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("ee.db"), b"outside source must stay untouched").unwrap();
        std::os::unix::fs::symlink(&outside, fixture.workspace_path.join("escape")).unwrap();
        let before = fs::read(&fixture.database_path).unwrap();
        for config in [
            "[storage]\ndatabase_path = \"escape/ee.db\"\n",
            "[storage]\nindex_dir = \"escape/missing/index\"\n",
        ] {
            let _user_cfg = crate::core::config_surface::install_test_user_config(
                &fixture.workspace_path,
                config,
            )
            .unwrap();
            let mut keyed =
                fixture.params("Configured paths retain the daemon workspace boundary.");
            keyed.idempotency_key = Some("confined-key".to_owned());
            for result in [
                execute_write_operation(&fixture.operation("Reject an escaped source or index.")),
                execute_keyed_daemon_remember(&keyed),
            ] {
                let WriteResult::Failed { error } = result else {
                    panic!("daemon accepted an escaped configured path: {result:?}");
                };
                assert!(matches!(
                    error,
                    crate::models::DomainError::Configuration { .. }
                ));
                assert!(error.message().contains("inside the canonical workspace"));
            }
            assert_eq!(fs::read(&fixture.database_path).unwrap(), before);
            assert_eq!(
                fs::read(outside.join("ee.db")).unwrap(),
                b"outside source must stay untouched"
            );
            assert!(!outside.join("missing").exists());
        }
    }

    struct DaemonRememberReportFixture {
        _directory: tempfile::TempDir,
        _embedder_guard: crate::core::index::TestWorkspaceEmbedderStackGuard,
        _user_config_guard: Option<crate::core::config_surface::TestUserConfigGuard>,
        workspace_path: PathBuf,
        database_path: PathBuf,
        workspace_id: String,
    }

    impl DaemonRememberReportFixture {
        fn new() -> Self {
            let directory = private_tempdir();
            let workspace_path = directory.path().join("workspace 'quoted");
            fs::create_dir(&workspace_path).expect("workspace directory");
            let workspace_path = workspace_path.canonicalize().expect("canonical fixture");
            fs::create_dir(workspace_path.join(".ee")).expect("store directory");
            let database_path = workspace_path.join(".ee/ee.db");
            let workspace_id =
                crate::models::WorkspaceId::from_uuid(uuid::Uuid::now_v7()).to_string();
            let connection =
                crate::db::DbConnection::open_file(&database_path).expect("fixture DB");
            connection.migrate().expect("migrate fixture");
            connection
                .insert_workspace(
                    &workspace_id,
                    &crate::db::CreateWorkspaceInput {
                        path: workspace_path.display().to_string(),
                        name: Some("daemon report fixture".to_owned()),
                    },
                )
                .expect("insert fixture workspace");
            connection.close().expect("close fixture DB");
            let embedder_guard =
                crate::core::index::install_test_hash_workspace_embedder(&workspace_id);
            Self {
                _directory: directory,
                _embedder_guard: embedder_guard,
                _user_config_guard: None,
                workspace_path,
                database_path,
                workspace_id,
            }
        }

        fn redirect_storage(&mut self) -> PathBuf {
            let default_database = self.database_path.clone();
            let selected_directory = self.workspace_path.join("selected-store");
            fs::create_dir(&selected_directory).expect("selected store directory");
            let database = selected_directory.join("ee.db");
            let connection = crate::db::DbConnection::open_file(&database).expect("selected DB");
            connection.migrate().expect("selected schema");
            connection
                .insert_workspace(
                    &self.workspace_id,
                    &crate::db::CreateWorkspaceInput {
                        path: self.workspace_path.display().to_string(),
                        name: Some("configured daemon source".to_owned()),
                    },
                )
                .expect("selected workspace identity");
            connection.close().expect("close selected DB");
            self._user_config_guard = Some(
                crate::core::config_surface::install_test_user_config(
                    &self.workspace_path,
                    "[storage]\ndatabase_path = \"selected-store/ee.db\"\nindex_dir = \"selected-index/nested\"\n",
                )
                .expect("configured storage"),
            );
            self.database_path = database;
            default_database
        }

        fn journal_params(&self, body: &str) -> DaemonJournalParams {
            DaemonJournalParams {
                workspace_path: self.workspace_path.clone(),
                database_path: self.database_path.clone(),
                workspace_id: self.workspace_id.clone(),
                entry_id: Some(crate::core::journal::generate_journal_entry_id()),
                agent_name: None,
                session_key: None,
                kind: "note".to_owned(),
                source: "manual".to_owned(),
                body: body.to_owned(),
                structured: None,
                redaction_report: "{}".to_owned(),
                instruction_risk: "none".to_owned(),
            }
        }

        fn params(&self, content: &str) -> DaemonWriteParams {
            DaemonWriteParams {
                workspace_path: self.workspace_path.clone(),
                content: content.to_owned(),
                level: "semantic".to_owned(),
                kind: "fact".to_owned(),
                tags: Some("daemon-report".to_owned()),
                confidence: 0.73,
                source: Some("manual://daemon-report".to_owned()),
                workflow_id: None,
                agent_name: None,
                idempotency_key: None,
                typed_field_assignments: Vec::new(),
                valid_from: None,
                valid_to: None,
                dry_run: false,
                auto_link: false,
                propose_candidates: false,
            }
        }

        fn operation(&self, content: &str) -> crate::core::write_owner::WriteOperation {
            crate::core::write_owner::WriteOperation::Custom {
                operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_owned(),
                payload: self.params(content).to_payload(),
            }
        }

        fn operation_for_agent(
            &self,
            content: &str,
            agent: Option<&str>,
        ) -> crate::core::write_owner::WriteOperation {
            let mut params = self.params(content);
            params.agent_name = agent.map(str::to_owned);
            crate::core::write_owner::WriteOperation::Custom {
                operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_owned(),
                payload: params.to_payload(),
            }
        }

        fn seed_recent_memories(
            &self,
            content: &str,
            agent: Option<&str>,
            count: u32,
        ) -> Vec<String> {
            let connection = crate::db::DbConnection::open_file(&self.database_path)
                .expect("seed write-immune window");
            let trust_subclass =
                crate::core::memory_scope::remember_trust_subclass_for_agent("ee remember", agent);
            connection
                .with_transaction(|| {
                    let mut ids = Vec::new();
                    for _ in 0..count {
                        let id = crate::models::MemoryId::now().to_string();
                        connection.insert_memory(
                            &id,
                            &crate::db::CreateMemoryInput {
                                workspace_id: self.workspace_id.clone(),
                                level: "semantic".to_owned(),
                                kind: "fact".to_owned(),
                                content: content.to_owned(),
                                workflow_id: None,
                                confidence: 0.73,
                                utility: 0.5,
                                importance: 0.5,
                                provenance_uri: Some("manual://daemon-report".to_owned()),
                                trust_class: "human_explicit".to_owned(),
                                trust_subclass: trust_subclass.clone(),
                                tags: Vec::new(),
                                valid_from: None,
                                valid_to: None,
                            },
                        )?;
                        // A producer's write window counts only memories with
                        // the creation receipt a native `ee remember` writes.
                        if let Some(producer) = &trust_subclass {
                            connection.insert_audit(
                                &crate::db::generate_audit_id(),
                                &crate::db::CreateAuditInput {
                                    workspace_id: Some(self.workspace_id.clone()),
                                    actor: Some("ee remember".to_owned()),
                                    action: "memory.create".to_owned(),
                                    target_type: Some("memory".to_owned()),
                                    target_id: Some(id.clone()),
                                    details: Some(
                                        serde_json::json!({
                                            "schema": "ee.audit.memory_create.v1",
                                            "command": "ee remember",
                                            "memoryId": id,
                                            "trustSubclass": producer,
                                        })
                                        .to_string(),
                                    ),
                                },
                            )?;
                        }
                        ids.push(id);
                    }
                    Ok(ids)
                })
                .expect("commit source window")
        }

        fn assert_no_source_write(&self) {
            let connection = crate::db::DbConnection::open_file_read_only(&self.database_path)
                .expect("inspect untouched source");
            assert!(
                connection
                    .list_memories(&self.workspace_id, None, false)
                    .expect("memories")
                    .is_empty()
            );
            assert!(
                connection
                    .list_audit_entries(Some(&self.workspace_id), None)
                    .expect("audit")
                    .is_empty()
            );
            assert!(
                connection
                    .list_search_index_jobs(&self.workspace_id, None)
                    .expect("jobs")
                    .is_empty()
            );
            assert!(!self.workspace_path.join(".ee/audit.jsonl").exists());
            assert!(!self.workspace_path.join(".ee/index").exists());
            assert!(!crate::core::write_owner::workspace_write_replay_required(
                &self.workspace_path
            ));
        }

        fn assert_committed(&self, response: &serde_json::Value, content: &str) {
            assert_eq!(response["success"], true);
            assert_eq!(response["persisted"], true);
            assert_eq!(response["workspaceId"], self.workspace_id);
            assert_eq!(
                response["workspacePath"],
                self.workspace_path.display().to_string()
            );
            assert!(response.get("error").is_none());
            let memory_id = response["entityId"].as_str().expect("memory ID");
            let job_id = response["indexJobId"].as_str().expect("job ID");
            let connection = crate::db::DbConnection::open_file_read_only(&self.database_path)
                .expect("inspect DB");
            let memory = connection
                .get_memory(memory_id)
                .expect("query memory")
                .expect("committed memory");
            assert_eq!(memory.content, content);
            assert_eq!(memory.workspace_id, self.workspace_id);
            let job = connection
                .get_search_index_job(job_id)
                .expect("query job")
                .expect("committed job");
            assert_eq!(job.document_id.as_deref(), Some(memory_id));
            assert_eq!(job.workspace_id, self.workspace_id);
            let memories = connection
                .list_memories(&self.workspace_id, None, false)
                .expect("memories");
            assert_eq!(
                memories.len(),
                1,
                "reporting must never repeat the committed source write"
            );
        }
    }

    #[test]
    fn daemon_remember_quarantines_floods_within_and_across_batches_without_pooling_callers() {
        let fixture = DaemonRememberReportFixture::new();
        let content = "Retry the quasar upload step only after checking the release receipt.";
        let minimum = crate::core::write_owner::REMEMBER_WRITE_IMMUNE_MIN_WRITES;
        fs::write(
            fixture.workspace_path.join(".ee/config.toml"),
            "[feedback]\nwrite_immune_source_whitelist = [\"trusted-importer\"]\n",
        )
        .expect("write source whitelist");
        fixture.seed_recent_memories(content, Some("flood-agent"), minimum - 2);
        fixture.seed_recent_memories(content, Some("trusted-importer"), minimum - 1);
        fixture.seed_recent_memories(content, None, minimum - 1);

        let callers = [
            Some("flood-agent"),
            Some("flood-agent-extra"),
            Some("trusted-importer"),
            None,
            Some("flood-agent"),
        ];
        let operations = callers
            .iter()
            .map(|agent| fixture.operation_for_agent(content, *agent))
            .collect::<Vec<_>>();
        let results = execute_daemon_txn_batch(&operations).expect("coalesced remembers");
        let mut held_id = None;
        let mut allowed_ids = Vec::new();
        for (index, result) in results.iter().enumerate() {
            let crate::core::write_owner::WriteResult::MemoryCommitted { memory } = result else {
                panic!("expected committed memory, got {result:?}");
            };
            let report = memory.report.as_ref().expect("full remember report");
            assert_eq!(
                report.producer.identity.agent_name.as_deref(),
                callers[index]
            );
            if index == callers.len() - 1 {
                let hold = report
                    .write_immune_hold
                    .as_ref()
                    .expect("twentieth source write held");
                assert_eq!(hold.source_id, "flood-agent");
                assert_eq!(hold.reason_codes, ["near_duplicate_ratio_exceeded"]);
                held_id = Some(memory.memory_id.clone());
                let wire = daemon_write_result_json(result.clone());
                assert_eq!(wire["success"], true);
                assert_eq!(wire["persisted"], true);
                assert_eq!(
                    wire["remember"]["data"]["write_immune_hold"]["quarantine_id"],
                    hold.quarantine_id
                );
                assert!(
                    wire["degraded"]
                        .as_array()
                        .expect("degraded array")
                        .iter()
                        .any(|item| {
                            item["code"] == crate::core::memory::REMEMBER_WRITE_IMMUNE_HELD_CODE
                        })
                );
            } else {
                assert!(
                    report.write_immune_hold.is_none(),
                    "unexpected hold for {callers:?}"
                );
                allowed_ids.push(memory.memory_id.clone());
            }
        }
        let held_id = held_id.expect("held memory ID");
        // A fresh dispatcher invocation must use persisted observations, not
        // just the writes retained by the preceding actor batch.
        let next =
            execute_daemon_txn_batch(&[fixture.operation_for_agent(content, Some("flood-agent"))])
                .expect("next source write");
        let crate::core::write_owner::WriteResult::MemoryCommitted { memory } = &next[0] else {
            panic!("expected committed memory");
        };
        assert!(
            memory
                .report
                .as_ref()
                .expect("next report")
                .write_immune_hold
                .is_some()
        );
        let next_held_id = memory.memory_id.clone();

        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect held writes");
        let holds = connection
            .list_feedback_quarantine(&fixture.workspace_id, Some("pending"))
            .expect("durable holds");
        assert_eq!(holds.len(), 2);
        for id in [&held_id, &next_held_id] {
            assert!(
                holds
                    .iter()
                    .any(|hold| hold.target_type == "memory" && &hold.target_id == id)
            );
            assert!(connection.get_memory(id).expect("stored memory").is_some());
            assert!(
                connection
                    .list_feedback_events_for_target("memory", id)
                    .expect("feedback")
                    .is_empty()
            );
        }
        drop(connection);
        let search = crate::core::search::run_search_with_filters(
            &crate::core::search::SearchOptions {
                workspace_path: fixture.workspace_path.clone(),
                database_path: Some(fixture.database_path.clone()),
                index_dir: None,
                query: "quasar upload receipt".to_owned(),
                limit: 100,
                speed: crate::search::SpeedMode::Instant,
                explain: false,
                as_of: None,
                include_tombstoned: false,
                include_expired: false,
                include_future: false,
                include_stale: false,
                relevance_floor: Some(0.0),
                dedup_mode: crate::core::search::SearchDedupMode::DocId,
                source_mode: crate::core::search::SearchSourceMode::LexicalOnly,
                strict_source_mode: true,
                memory_scope: crate::models::MemoryScope::Workspace,
                no_global: true,
                strict_scope: false,
            },
            None,
            &[],
        )
        .expect("search after daemon quarantine");
        let retrieved = search
            .results
            .iter()
            .map(|hit| hit.doc_id.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        assert!(!retrieved.contains(held_id.as_str()));
        assert!(!retrieved.contains(next_held_id.as_str()));
        for id in &allowed_ids {
            assert!(
                retrieved.contains(id.as_str()),
                "allowed caller memory must stay searchable"
            );
        }
    }

    #[test]
    fn daemon_coalescing_keeps_the_configured_per_source_write_ceiling() {
        let fixture = DaemonRememberReportFixture::new();
        let minimum = crate::core::write_owner::REMEMBER_WRITE_IMMUNE_MIN_WRITES;
        let content = "Capture the release receipt before starting the next upload.";
        fs::write(
            fixture.workspace_path.join(".ee/config.toml"),
            format!("[feedback]\nwrite_immune_writes_per_hour = {minimum}\nwrite_immune_near_duplicate_ratio = 1.0\n"),
        )
        .expect("write source rate ceiling");
        fixture.seed_recent_memories(content, Some("busy-agent"), minimum - 1);
        let results = execute_daemon_txn_batch(&[
            fixture.operation_for_agent(content, Some("busy-agent")),
            fixture.operation_for_agent(content, Some("busy-agent")),
        ])
        .expect("coalesced individual remembers");
        for (index, result) in results.iter().enumerate() {
            let crate::core::write_owner::WriteResult::MemoryCommitted { memory } = result else {
                panic!("expected committed memory, got {result:?}");
            };
            let hold = &memory
                .report
                .as_ref()
                .expect("remember report")
                .write_immune_hold;
            if index == 0 {
                assert!(hold.is_none(), "the configured ceiling is inclusive");
            } else {
                assert_eq!(
                    hold.as_ref().expect("rate hold").reason_codes,
                    ["writes_per_window_exceeded"],
                    "internal group commit must not acquire the explicit bulk-capture exemption"
                );
            }
        }
    }

    #[test]
    fn daemon_remember_quarantine_rolls_back_with_a_failing_batch_peer() {
        let fixture = DaemonRememberReportFixture::new();
        let minimum = crate::core::write_owner::REMEMBER_WRITE_IMMUNE_MIN_WRITES;
        let content = "Retry the upload only after validating the release receipt.";
        let prior = fixture.seed_recent_memories(content, Some("flood-agent"), minimum - 1);
        // The seeded window carries its own creation receipts, so the rollback
        // check compares against them: the failed batch adds no audit row.
        let audits_before = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect seed")
            .list_audit_entries(Some(&fixture.workspace_id), None)
            .expect("seeded audits");
        let invalid_outcome = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonOutcomeParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonOutcomeParams {
                workspace_path: fixture.workspace_path.clone(),
                event_id: "bad-feedback-id".to_owned(),
                workspace_id: fixture.workspace_id.clone(),
                target_type: "memory".to_owned(),
                target_id: prior[0].clone(),
                signal: "helpful".to_owned(),
                weight: 1.0,
                source_type: "outcome_observed".to_owned(),
                source_id: Some("reviewer".to_owned()),
                reason: Some("force rollback after the held memory".to_owned()),
                evidence_json: None,
                session_id: None,
                actor: Some("reviewer".to_owned()),
                audit_id: crate::db::generate_audit_id(),
                details: None,
            })
            .expect("invalid outcome payload"),
        };
        let error = execute_daemon_txn_batch(&[
            fixture.operation_for_agent(content, Some("flood-agent")),
            invalid_outcome,
        ])
        .expect_err("later invalid feedback must roll back the batch");
        assert!(error.message().contains("daemon transaction batch failed"));
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect rollback");
        assert_eq!(
            connection
                .list_memories(&fixture.workspace_id, None, true)
                .expect("memories")
                .len(),
            prior.len()
        );
        assert!(
            connection
                .list_feedback_quarantine(&fixture.workspace_id, None)
                .expect("quarantine")
                .is_empty()
        );
        assert_eq!(
            connection
                .list_audit_entries(Some(&fixture.workspace_id), None)
                .expect("audits"),
            audits_before
        );
        assert!(
            connection
                .list_search_index_jobs(&fixture.workspace_id, None)
                .expect("jobs")
                .is_empty()
        );
        drop(connection);
        let next =
            execute_daemon_txn_batch(&[fixture.operation_for_agent(content, Some("flood-agent"))])
                .expect("failed batch releases its lease");
        let crate::core::write_owner::WriteResult::MemoryCommitted { memory } = &next[0] else {
            panic!("expected committed memory");
        };
        assert!(
            memory
                .report
                .as_ref()
                .expect("next report")
                .write_immune_hold
                .is_some()
        );
    }

    #[test]
    fn daemon_remember_keeps_two_callers_and_anonymous_preview_storage_and_scope_separate() {
        use crate::core::memory_scope::{MemoryScopeContext, memory_producer_agent};

        let fixture = DaemonRememberReportFixture::new();
        // Identical content must retain each producer even when remember's
        // near-duplicate path finds a previously committed caller's memory.
        let content = "Preserve each caller when several agents remember the same fact.";
        let callers = [Some("Amber Finch"), Some("Cedar-Pine"), None];
        let mut memory_ids = Vec::new();
        for (ordinal, caller) in callers.into_iter().enumerate() {
            let mut payload = fixture.params(content).to_payload();
            payload["agentName"] = serde_json::json!(caller.map(|name| format!("  {name}  ")));
            payload["dryRun"] = serde_json::json!(true);
            let mut request = DaemonRequest::new(
                format!("req-agent-{ordinal}"),
                TEST_AGENT_ID,
                METHOD_WRITE,
                payload,
            );
            request.workspace_id = Some(fixture.workspace_path.display().to_string());
            let preview = dispatch_write(&request, None);
            assert!(preview.error.is_none(), "{preview:?}");
            assert_eq!(
                preview.agent_id, TEST_AGENT_ID,
                "transport identity stays separate"
            );
            let preview = preview.result.expect("preview result");
            assert_eq!(preview["success"], true, "{preview}");
            assert_eq!(preview["persisted"], false);
            let producer = &preview["remember"]["data"]["producer"];
            assert_eq!(producer["identity"]["agentName"], serde_json::json!(caller));
            assert_eq!(
                producer["identity"]["status"],
                if caller.is_some() {
                    "known"
                } else {
                    "unobserved"
                }
            );
            if ordinal == 0 {
                fixture.assert_no_source_write();
            }

            request.params["dryRun"] = serde_json::json!(false);
            let response = dispatch_write(&request, None);
            assert!(response.error.is_none(), "{response:?}");
            assert_eq!(response.agent_id, TEST_AGENT_ID);
            let result = response.result.expect("committed result");
            assert_eq!(result["success"], true, "{result}");
            assert_eq!(result["persisted"], true);
            assert_eq!(result["reportStatus"], "complete");
            assert_eq!(&result["remember"]["data"]["producer"], producer);
            memory_ids.push(result["entityId"].as_str().expect("memory ID").to_owned());
        }

        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect caller attribution");
        let memories = connection
            .list_memories(&fixture.workspace_id, None, false)
            .expect("memories");
        assert_eq!(
            memories.len(),
            callers.len(),
            "each caller retains its source write"
        );
        let audits = connection
            .list_audit_entries(Some(&fixture.workspace_id), None)
            .expect("audit rows");
        for (memory_id, caller) in memory_ids.iter().zip(callers) {
            let stored = memories
                .iter()
                .find(|memory| &memory.id == memory_id)
                .expect("caller memory");
            assert_eq!(stored.content, content);
            assert_eq!(
                stored.trust_class,
                if caller.is_some() {
                    "agent_assertion"
                } else {
                    "human_explicit"
                }
            );
            assert_eq!(
                crate::core::memory_scope::is_verified_memory(stored),
                caller.is_none(),
                "a named daemon caller is not human-authorized evidence"
            );
            assert_eq!(memory_producer_agent(stored).as_deref(), caller);
            let audit = audits
                .iter()
                .find(|audit| {
                    audit.target_id.as_deref() == Some(memory_id.as_str())
                        && audit.action == crate::db::audit_actions::MEMORY_CREATE
                })
                .expect("memory-create audit");
            let details: serde_json::Value =
                serde_json::from_str(audit.details.as_deref().expect("audit details"))
                    .expect("audit JSON");
            assert_eq!(
                details["trustSubclass"],
                serde_json::json!(stored.trust_subclass)
            );
            assert_eq!(details["trustClass"], serde_json::json!(stored.trust_class));
            for reader in callers {
                let scope = MemoryScopeContext {
                    scope: crate::models::MemoryScope::SelfOnly,
                    strict_scope: true,
                    current_agent: reader.map(str::to_owned),
                    team_members: std::collections::BTreeSet::new(),
                    team_roster_read_error: None,
                };
                assert_eq!(
                    scope.memory_in_scope(stored),
                    caller.is_some() && caller == reader
                );
            }
        }
    }

    #[test]
    fn daemon_remember_preview_bypasses_unavailable_actor_without_creating_store() {
        use crate::core::write_owner::{DEFAULT_CHANNEL_CAPACITY, WriteOwner};
        let workspace = private_tempdir();
        let (owner, handle) = WriteOwner::new(DEFAULT_CHANNEL_CAPACITY);
        drop(owner);
        let router = DaemonWriteRouter {
            runtime: Arc::new(crate::core::build_cli_runtime().expect("runtime")),
            handle,
        };
        for dry_run_key in ["dryRun", "dry_run"] {
            let mut params = serde_json::json!({
                "workspacePath": workspace.path(),
                "content": "Preview validates without an initialized store or a live writer.",
                "validFrom": "2020-01-01T02:00:00+02:00",
                "validTo": "2120-01-01T00:00:00Z",
            });
            params[dry_run_key] = serde_json::json!(true);
            let mut request =
                DaemonRequest::new("req-preview-no-store", TEST_AGENT_ID, METHOD_WRITE, params);
            request.workspace_id = Some(workspace.path().display().to_string());
            let response = dispatch_write(&request, Some(&router));
            assert!(response.error.is_none(), "{response:?}");
            let result = response.result.expect("preview result");
            assert_eq!(result["success"], true);
            assert_eq!(result["persisted"], false);
            assert_eq!(result["dryRun"], true);
            assert_eq!(result["indexStatus"], "dry_run_not_queued");
            assert!(result.get("entityId").is_none());
            assert!(result.get("indexJobId").is_none());
            assert_eq!(result["remember"]["data"]["persisted"], false);
            assert!(result["remember"]["data"]["index_job_id"].is_null());
            assert_eq!(
                result["remember"]["data"]["valid_from"],
                "2020-01-01T00:00:00Z"
            );
            assert_eq!(
                result["remember"]["data"]["valid_to"],
                "2120-01-01T00:00:00Z"
            );
        }
        assert!(
            fs::read_dir(workspace.path())
                .expect("untouched workspace")
                .next()
                .is_none()
        );
    }

    #[test]
    fn daemon_remember_preview_and_invalid_validity_leave_initialized_source_unchanged() {
        let fixture = DaemonRememberReportFixture::new();
        let database_before = fs::read(&fixture.database_path).expect("source before preview");
        let store_entries = || {
            fs::read_dir(fixture.workspace_path.join(".ee"))
                .expect("store entries")
                .map(|entry| entry.expect("store entry").file_name())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let entries_before = store_entries();
        for (dry_run, valid_from, valid_to, success) in [
            (true, "2020-01-01T00:00:00Z", "2120-01-01T00:00:00Z", true),
            (true, "not a timestamp", "2120-01-01T00:00:00Z", false),
            (false, "not a timestamp", "2120-01-01T00:00:00Z", false),
            (false, "2120-01-01T00:00:00Z", "2020-01-01T00:00:00Z", false),
        ] {
            let mut params = fixture.params("Validate before mutating the source database.");
            params.dry_run = dry_run;
            params.valid_from = Some(valid_from.to_owned());
            params.valid_to = Some(valid_to.to_owned());
            let mut request = DaemonRequest::new(
                "req-preview-validity",
                TEST_AGENT_ID,
                METHOD_WRITE,
                params.to_payload(),
            );
            request.workspace_id = Some(fixture.workspace_path.display().to_string());
            let response = dispatch_write(&request, None);
            assert!(response.error.is_none(), "{response:?}");
            let result = response.result.expect("canonical validation result");
            assert_eq!(result["success"], success, "{result}");
            assert!(result.get("entityId").is_none());
            assert!(result.get("indexJobId").is_none());
            if dry_run {
                assert_eq!(result["persisted"], false);
                assert_eq!(result["dryRun"], true);
            }
        }
        assert_eq!(
            fs::read(&fixture.database_path).expect("source after preview"),
            database_before
        );
        assert_eq!(store_entries(), entries_before);
        fixture.assert_no_source_write();
    }

    #[test]
    fn daemon_remember_actor_rejects_preview_payload_before_opening_database() {
        let workspace = private_tempdir();
        let params = DaemonWriteParams::from_value(&serde_json::json!({
            "workspacePath": workspace.path(), "content": "Never queue previews.", "dryRun": true,
        }))
        .expect("valid wire preview");
        let operation = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonWriteParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: params.to_payload(),
        };
        let error = execute_daemon_txn_batch(&[operation]).expect_err("reject actor preview");
        assert!(error.message().contains("dry-run previews"), "{error}");
        assert!(
            fs::read_dir(workspace.path())
                .expect("untouched workspace")
                .next()
                .is_none()
        );
    }

    #[test]
    fn daemon_remember_commits_requested_validity_through_actor_payload() {
        let fixture = DaemonRememberReportFixture::new();
        let content = "Keep the author's exact applicability window in durable storage.";
        let mut value = fixture.params(content).to_payload();
        value["validFrom"] = serde_json::json!("2020-01-01T02:00:00.123456789+02:00");
        value["validTo"] = serde_json::json!("2120-01-01T00:00:00.987654321Z");
        let mut request =
            DaemonRequest::new("req-committed-validity", TEST_AGENT_ID, METHOD_WRITE, value);
        request.workspace_id = Some(fixture.workspace_path.display().to_string());
        let response = dispatch_write(&request, None);
        assert!(response.error.is_none(), "{response:?}");
        let result = response.result.expect("committed write");
        fixture.assert_committed(&result, content);
        assert_eq!(result["reportStatus"], "complete");
        let from = "2020-01-01T00:00:00.123456789Z";
        let to = "2120-01-01T00:00:00.987654321Z";
        assert_eq!(result["remember"]["data"]["valid_from"], from);
        assert_eq!(result["remember"]["data"]["valid_to"], to);
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect durable validity");
        let stored = connection
            .get_memory(result["entityId"].as_str().expect("memory ID"))
            .expect("memory query")
            .expect("stored memory");
        assert_eq!(stored.valid_from.as_deref(), Some(from));
        assert_eq!(stored.valid_to.as_deref(), Some(to));
    }

    #[test]
    fn daemon_remember_reports_queued_publication_without_failing_committed_write() {
        let fixture = DaemonRememberReportFixture::new();
        let connection =
            crate::db::DbConnection::open_file(&fixture.database_path).expect("open DB");
        let lock_id = crate::db::AdvisoryLockId::new("index_drain_leader", &fixture.workspace_id);
        let holder = format!("remember:{}:daemon-report-test", std::process::id());
        assert!(matches!(
            connection
                .acquire_advisory_lock(&lock_id, &holder, Some(60), None)
                .expect("live publisher"),
            crate::db::AcquireLockResult::Acquired(_)
        ));
        let content = "Queued daemon write remains a durable memory.";
        let result = execute_write_operation(&fixture.operation(content));
        assert!(result.is_success());
        let response = daemon_write_result_json(result);
        fixture.assert_committed(&response, content);
        assert_eq!(response["indexStatus"], "queued");
        assert_eq!(response["reportStatus"], "complete");
        assert_eq!(
            response
                .pointer("/remember/data/index_status")
                .and_then(serde_json::Value::as_str),
            Some("queued")
        );
        let expected_repair = format!(
            "ee --workspace '{}' index rebuild --json",
            fixture
                .workspace_path
                .display()
                .to_string()
                .replace('\'', "'\\''")
        );
        assert!(
            response["degraded"]
                .as_array()
                .expect("degraded")
                .iter()
                .any(|entry| entry["code"] == "daemon_write_index_queued"
                    && entry["repair"] == expected_repair)
        );
        assert_eq!(
            connection
                .get_search_index_job(response["indexJobId"].as_str().expect("job"))
                .expect("job query")
                .expect("job")
                .status,
            "pending"
        );
        assert!(
            connection
                .release_advisory_lock(&lock_id, &holder)
                .expect("release publisher")
        );
    }

    #[test]
    fn daemon_remember_reports_failed_publication_without_failing_committed_write() {
        let fixture = DaemonRememberReportFixture::new();
        fs::write(
            fixture.workspace_path.join(".ee/index"),
            b"blocked derived-index directory",
        )
        .expect("block index path");
        let content = "A failed derived index must not duplicate this source memory.";
        let result = execute_write_operation(&fixture.operation(content));
        assert!(result.is_success());
        let response = daemon_write_result_json(result);
        fixture.assert_committed(&response, content);
        assert_eq!(response["indexStatus"], "failed");
        assert_eq!(response["reportStatus"], "complete");
        assert_eq!(
            response
                .pointer("/remember/data/index_status")
                .and_then(serde_json::Value::as_str),
            Some("failed")
        );
        let expected_repair = format!(
            "ee --workspace '{}' index rebuild --json",
            fixture
                .workspace_path
                .display()
                .to_string()
                .replace('\'', "'\\''")
        );
        assert!(
            response["degraded"]
                .as_array()
                .expect("degraded")
                .iter()
                .any(|entry| entry["code"] == "daemon_write_index_failed"
                    && entry["repair"] == expected_repair
                    && entry["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("Do not repeat")))
        );
    }

    #[test]
    fn daemon_direct_remember_preserves_commit_when_audit_stream_append_fails() {
        let fixture = DaemonRememberReportFixture::new();
        fs::create_dir(fixture.workspace_path.join(".ee/audit.jsonl")).expect("block audit append");
        let content = "Source commit survives an unavailable audit stream.";
        let mut request = DaemonRequest::new(
            "req-report-audit-failure",
            TEST_AGENT_ID,
            METHOD_WRITE,
            fixture.params(content).to_payload(),
        );
        request.workspace_id = Some(fixture.workspace_path.display().to_string());
        let response = dispatch_write(&request, None);
        assert!(response.error.is_none());
        let response = response.result.expect("write result");
        fixture.assert_committed(&response, content);
        assert_eq!(response["reportStatus"], "unavailable");
        assert!(response["remember"].is_null());
        assert_eq!(
            response["indexStatus"], "indexed",
            "post-commit reporting failure must not abandon durable index work"
        );
        let expected_repair = format!(
            "ee --workspace '{}' doctor --json",
            fixture
                .workspace_path
                .display()
                .to_string()
                .replace('\'', "'\\''")
        );
        assert!(
            response["degraded"]
                .as_array()
                .expect("degraded")
                .iter()
                .any(|entry| entry["code"] == "daemon_write_followup_failed"
                    && entry["repair"] == expected_repair
                    && entry["message"]
                        .as_str()
                        .is_some_and(|message| message.contains("audit JSONL")))
        );
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect committed audit");
        let audit = connection
            .list_audit_by_target(
                "memory",
                response["entityId"].as_str().expect("memory ID"),
                None,
            )
            .expect("audit rows");
        assert!(audit.iter().any(|entry| {
            entry.action == crate::db::audit_actions::MEMORY_CREATE
                && entry.workspace_id.as_deref() == Some(fixture.workspace_id.as_str())
        }));
        assert!(
            !crate::core::write_owner::workspace_write_replay_required(&fixture.workspace_path),
            "the uncommitted-write marker must not request replay of a committed source; the response exposes unfinished audit-stream work"
        );
    }

    #[test]
    fn daemon_remember_rejects_oversized_envelope_before_source_write() {
        let fixture = DaemonRememberReportFixture::new();
        for oversized_field in ["request_id", "agent_id"] {
            let mut request = DaemonRequest::new(
                "req-large-envelope",
                TEST_AGENT_ID,
                METHOD_WRITE,
                fixture
                    .params("Admission must precede source writes.")
                    .to_payload(),
            );
            request.workspace_id = Some(fixture.workspace_path.display().to_string());
            let oversized_id = "x".repeat(super::super::DAEMON_REQUEST_MAX_BYTES - 4096);
            if oversized_field == "request_id" {
                request.request_id = oversized_id;
            } else {
                request.agent_id = oversized_id;
            }
            assert!(
                serde_json::to_vec(&request).expect("request bytes").len()
                    < super::super::DAEMON_REQUEST_MAX_BYTES,
                "the request itself fits the inbound frame"
            );
            let response = dispatch_write(&request, None);
            let error = response.error.as_ref().expect("admission rejection");
            assert_eq!(error.code, DAEMON_WRITE_PARAMS_INVALID_CODE);
            assert!(error.message.contains("before commit"));
            assert_eq!(response.request_id, request.request_id);
            assert_eq!(response.agent_id, request.agent_id);
            write_response(&mut Vec::new(), &response).expect("rejection fits outbound frame");
        }
        let connection = crate::db::DbConnection::open_file_read_only(&fixture.database_path)
            .expect("inspect rejected writes");
        assert!(
            connection
                .list_memories(&fixture.workspace_id, None, false)
                .expect("memories")
                .is_empty()
        );
        assert!(
            connection
                .list_audit_entries(Some(&fixture.workspace_id), None)
                .expect("audit rows")
                .is_empty()
        );
        assert!(
            connection
                .list_search_index_jobs(&fixture.workspace_id, None)
                .expect("index jobs")
                .is_empty()
        );
    }

    #[test]
    fn daemon_oversized_committed_report_preserves_direct_and_actor_acknowledgements() {
        use crate::core::write_owner::{
            DEFAULT_CHANNEL_CAPACITY, WriteHotPathConfig, WriteOwner, WriteResult,
        };

        let fixture = DaemonRememberReportFixture::new();
        let content = "A committed memory remains acknowledged when its report is too large.";
        let WriteResult::MemoryCommitted { mut memory } =
            execute_write_operation(&fixture.operation(content))
        else {
            panic!("fixture source write must commit");
        };
        // Synthetic post-commit metadata exercises the real canonical renderer:
        // source is repeated as provenance_uri, so its report can exceed the
        // outbound cap even when an equivalent request fits the inbound cap.
        let report = memory.report.as_mut().expect("complete report");
        report.source = Some(format!(
            "https://example.invalid/{}",
            "x".repeat(super::super::DAEMON_RESPONSE_MAX_BYTES / 2 + 1024)
        ));
        assert!(report.json_output().len() > super::super::DAEMON_RESPONSE_MAX_BYTES);
        let mut request = DaemonRequest::new(
            "req-large-report",
            TEST_AGENT_ID,
            METHOD_WRITE,
            fixture.params(content).to_payload(),
        );
        request.workspace_id = Some(fixture.workspace_path.display().to_string());
        assert!(daemon_write_response_admission_error(&request).is_none());
        let direct_response = daemon_write_response(
            &request,
            WriteResult::MemoryCommitted {
                memory: memory.clone(),
            },
        );

        // Inject the same committed result at the actor executor seam, then
        // exercise real dispatch -> submit -> oneshot -> bounded serialization.
        let runtime = Arc::new(crate::core::build_cli_runtime().expect("runtime"));
        let (owner, handle) = WriteOwner::new(DEFAULT_CHANNEL_CAPACITY);
        let actor_memory = memory.clone();
        let task = runtime
            .handle()
            .try_spawn(async move {
                let cx = asupersync::Cx::current().expect("actor Cx");
                let _ = owner
                    .run_group_commit(&cx, WriteHotPathConfig::default(), |operations| {
                        Ok(operations
                            .iter()
                            .map(|_| WriteResult::MemoryCommitted {
                                memory: actor_memory.clone(),
                            })
                            .collect())
                    })
                    .await;
            })
            .expect("spawn actor");
        let router = DaemonWriteRouter {
            runtime: Arc::clone(&runtime),
            handle,
        };
        let actor_response = dispatch_write(&request, Some(&router));
        drop(router);
        runtime.block_on(task);
        assert_eq!(actor_response, direct_response);

        for response in [direct_response, actor_response] {
            assert!(response.error.is_none());
            assert_eq!(response.request_id, request.request_id);
            assert_eq!(response.agent_id, request.agent_id);
            assert_eq!(response.workspace_id, request.workspace_id);
            let payload = response.result.as_ref().expect("committed acknowledgement");
            fixture.assert_committed(payload, content);
            assert_eq!(payload["entityId"], memory.memory_id);
            assert_eq!(payload["indexJobId"], memory.index_job_id);
            assert_eq!(payload["indexStatus"], memory.index_status);
            assert_eq!(payload["reportStatus"], "unavailable");
            assert!(payload["remember"].is_null());
            let degraded = payload["degraded"].as_array().expect("degraded");
            assert_eq!(degraded.len(), 1);
            assert_eq!(degraded[0]["code"], "daemon_write_followup_failed");
            assert!(
                degraded[0]["message"]
                    .as_str()
                    .expect("message")
                    .contains("Do not repeat")
            );
            let quoted_workspace = fixture
                .workspace_path
                .display()
                .to_string()
                .replace('\'', "'\\''");
            assert_eq!(
                degraded[0]["repair"],
                format!(
                    "ee --workspace '{quoted_workspace}' memory show {} --json",
                    memory.memory_id
                )
            );
            let mut frame = Vec::new();
            write_response(&mut frame, &response).expect("committed acknowledgement fits frame");
            assert!(frame.len() <= super::super::DAEMON_RESPONSE_MAX_BYTES + 4);
            assert_eq!(
                serde_json::from_slice::<DaemonResponse>(&frame[4..]).expect("decode frame"),
                response
            );
        }

        // Reporting may already be unavailable while an underlying error
        // carries enormous prose; that must not suppress the ACK either.
        memory.report = None;
        memory
            .degraded
            .push(crate::core::memory::RememberSuggestedLinkDegradation {
                code: "daemon_write_followup_failed".to_owned(),
                severity: "medium".to_owned(),
                message: "x".repeat(super::super::DAEMON_RESPONSE_MAX_BYTES),
                repair: "x".repeat(super::super::DAEMON_RESPONSE_MAX_BYTES),
            });
        let response = daemon_write_response(&request, WriteResult::MemoryCommitted { memory });
        fixture.assert_committed(response.result.as_ref().expect("acknowledgement"), content);
        write_response(&mut Vec::new(), &response)
            .expect("unavailable-report acknowledgement fits");
    }

    #[test]
    fn daemon_derived_failure_preserves_sibling_journal_and_outcome_success() {
        let fixture = DaemonRememberReportFixture::new();
        let connection = crate::db::DbConnection::open_file(&fixture.database_path).expect("DB");
        let target_id = crate::models::MemoryId::from_uuid(uuid::Uuid::now_v7()).to_string();
        connection
            .insert_memory(
                &target_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: fixture.workspace_id.clone(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "The sibling outcome has its own durable target.".to_owned(),
                    workflow_id: None,
                    confidence: 0.6,
                    utility: 0.5,
                    importance: 0.5,
                    provenance_uri: Some("manual://daemon-sibling".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("outcome target");
        let journal_id = crate::core::journal::generate_journal_entry_id();
        let journal = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonJournalParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonJournalParams {
                workspace_path: fixture.workspace_path.clone(),
                database_path: fixture.database_path.clone(),
                workspace_id: fixture.workspace_id.clone(),
                entry_id: Some(journal_id.clone()),
                agent_name: Some("daemon-test".to_owned()),
                session_key: None,
                kind: "note".to_owned(),
                source: "manual".to_owned(),
                body: "Journal success survives unrelated index failure.".to_owned(),
                structured: None,
                redaction_report: "{}".to_owned(),
                instruction_risk: "none".to_owned(),
            })
            .expect("journal payload"),
        };
        let mut feedback_uuid = uuid::Uuid::now_v7().simple().to_string();
        feedback_uuid.truncate(26);
        let feedback_id = format!("fb_{feedback_uuid}");
        let outcome = crate::core::write_owner::WriteOperation::Custom {
            operation_type: DaemonOutcomeParams::ACTOR_OPERATION_TYPE.to_owned(),
            payload: serde_json::to_value(DaemonOutcomeParams {
                workspace_path: fixture.workspace_path.clone(),
                event_id: feedback_id.clone(),
                workspace_id: fixture.workspace_id.clone(),
                target_type: "memory".to_owned(),
                target_id,
                signal: "helpful".to_owned(),
                weight: 1.0,
                source_type: "outcome_observed".to_owned(),
                source_id: Some("daemon-test".to_owned()),
                reason: Some("independent durable feedback".to_owned()),
                evidence_json: None,
                session_id: None,
                actor: Some("daemon-test".to_owned()),
                audit_id: crate::db::generate_audit_id(),
                details: None,
            })
            .expect("outcome payload"),
        };
        fs::write(
            fixture.workspace_path.join(".ee/index"),
            b"blocked index path",
        )
        .expect("block index");
        let results = execute_daemon_txn_batch(&[
            fixture.operation("Memory source commits alongside journal and outcome."),
            journal,
            outcome,
        ])
        .expect("source batch commits");
        assert_eq!(results.len(), 3);
        assert!(
            results
                .iter()
                .all(crate::core::write_owner::WriteResult::is_success)
        );
        let mut wire = results.into_iter().map(daemon_write_result_json);
        let memory = wire.next().expect("memory result");
        assert_eq!(memory["indexStatus"], "failed");
        for expected_id in [journal_id, feedback_id.clone()] {
            assert_eq!(
                wire.next().expect("sibling result"),
                serde_json::json!({
                    "schema": "ee.daemon.write.v1", "success": true, "entityId": expected_id,
                })
            );
        }
        assert_eq!(
            connection
                .list_journal_entries(
                    &fixture.workspace_id,
                    &crate::db::JournalEntryListFilter {
                        limit: 10,
                        ..Default::default()
                    }
                )
                .expect("journals")
                .len(),
            1
        );
        assert!(
            connection
                .get_feedback_event(&feedback_id)
                .expect("feedback query")
                .is_some()
        );
    }

    #[test]
    fn write_actor_hosting_round_trips_a_result_without_deadlock() {
        // Behavioral proof of the Inc 2 runtime hosting (bd-wx6ou.3): build the
        // same current_thread runtime + WriteOwner actor `start_server` hosts,
        // submit an op, and block_on the WriteResult from a different thread.
        // Uses an UNSUPPORTED Custom op so `execute_write_operation` returns
        // Failed immediately (no `remember_memory`, so no embedding hang in the
        // worker sandbox) — this still exercises spawn → submit → process_batch
        // → oneshot send → block_on(recv), which is where a runtime-lifecycle
        // deadlock would surface.
        use crate::core::write_owner::{
            DEFAULT_CHANNEL_CAPACITY, WriteHotPathConfig, WriteOperation, WriteOwner, WriteResult,
        };
        let runtime = crate::core::build_cli_runtime().expect("build runtime");
        let (owner, handle) = WriteOwner::new(DEFAULT_CHANNEL_CAPACITY);
        let task = runtime
            .handle()
            .try_spawn(async move {
                let Some(cx) = asupersync::Cx::current() else {
                    return;
                };
                let _ = owner
                    .run_group_commit(&cx, WriteHotPathConfig::default(), |ops| {
                        Ok(ops.iter().map(execute_write_operation).collect::<Vec<_>>())
                    })
                    .await;
            })
            .expect("spawn write actor");

        let operation = WriteOperation::Custom {
            operation_type: "ee.daemon.unsupported".to_string(),
            payload: serde_json::json!({}),
        };
        let mut receiver = handle.try_submit(operation).expect("submit accepted");
        let result = runtime.block_on(async {
            let cx = asupersync::Cx::current().expect("block_on installs an ambient Cx");
            receiver.recv(&cx).await
        });
        assert!(
            matches!(result, Ok(WriteResult::Failed { .. })),
            "an unsupported op round-trips as a Failed result"
        );

        // Clean shutdown: dropping the handle closes the mpsc so the actor's
        // recv returns Disconnected and the task completes; the join must not
        // hang.
        drop(handle);
        runtime.block_on(task);
    }

    #[test]
    fn dispatch_shutdown_sets_shutdown_latch() {
        let request = DaemonRequest::new(
            "req-shutdown-001",
            TEST_AGENT_ID,
            METHOD_SHUTDOWN,
            serde_json::json!({}),
        );
        let shutdown = AtomicBool::new(false);
        let response = dispatch_with_echo_policy_and_workspace_inner(
            &request,
            false,
            &DaemonDispatchPolicy::default(),
            &shutdown,
            false,
            None,
        );

        assert!(response.error.is_none());
        assert!(shutdown.load(Ordering::SeqCst));
        assert_eq!(
            response
                .result
                .as_ref()
                .and_then(|value| value.pointer("/schema"))
                .and_then(serde_json::Value::as_str),
            Some("ee.daemon.shutdown.v1")
        );
        assert_eq!(
            response
                .result
                .as_ref()
                .and_then(|value| value.pointer("/accepted"))
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn dispatch_unknown_method_returns_unknown_method_code() {
        let request = DaemonRequest::new(
            "req-unk-001",
            TEST_AGENT_ID,
            "ee.daemon.nope",
            serde_json::Value::Null,
        );
        let response = dispatch(&request);
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_UNKNOWN_METHOD_CODE);
    }

    // bd-qwlzu: the dispatch-observability classifiers feed the
    // `ee.daemon.rpc` audit event. Pin the code+boolean mapping so the
    // per-method attribution cannot silently drift.
    #[test]
    fn classify_dispatch_response_ok_has_no_error_flags() {
        let response = DaemonResponse::ok("r", TEST_AGENT_ID, None, serde_json::json!({"x": 1}));
        assert_eq!(classify_dispatch_response(&response), ("ok", false, false));
    }

    #[test]
    fn classify_dispatch_response_schema_mismatch_sets_only_schema_flag() {
        let bogus = DaemonRequest {
            schema: "ee.daemon.request.v0_wrong".to_owned(),
            request_id: "r".to_owned(),
            agent_id: TEST_AGENT_ID.to_owned(),
            workspace_id: None,
            method: METHOD_ECHO.to_owned(),
            params: serde_json::Value::Null,
        };
        let response = dispatch(&bogus);
        let (code, schema_mismatch, unknown_method) = classify_dispatch_response(&response);
        assert_eq!(code, DAEMON_REQUEST_SCHEMA_MISMATCH_CODE);
        assert!(schema_mismatch);
        assert!(!unknown_method);
    }

    #[test]
    fn classify_dispatch_response_unknown_method_sets_only_unknown_flag() {
        let request = DaemonRequest::new(
            "r",
            TEST_AGENT_ID,
            "ee.daemon.nope",
            serde_json::Value::Null,
        );
        let response = dispatch(&request);
        let (code, schema_mismatch, unknown_method) = classify_dispatch_response(&response);
        assert_eq!(code, DAEMON_UNKNOWN_METHOD_CODE);
        assert!(!schema_mismatch);
        assert!(unknown_method);
    }

    #[test]
    fn frame_error_kind_categories_are_stable_and_leak_free() {
        assert_eq!(frame_error_kind(&FrameReadError::Eof), "eof");
        assert_eq!(
            frame_error_kind(&FrameReadError::TooLarge {
                announced: 9,
                max: 4
            }),
            "too_large"
        );
        assert_eq!(
            frame_error_kind(&FrameReadError::Truncated {
                expected: 9,
                got: 2
            }),
            "truncated"
        );
        assert_eq!(
            frame_error_kind(&FrameReadError::Io(std::io::Error::other("boom"))),
            "io"
        );
        let decode_err = serde_json::from_str::<DaemonRequest>("{").unwrap_err();
        assert_eq!(
            frame_error_kind(&FrameReadError::Decode(decode_err)),
            "decode"
        );
    }

    #[test]
    fn frame_transport_failures_close_without_decode_envelope() {
        assert!(frame_error_closes_without_response(&FrameReadError::Eof));
        assert!(frame_error_closes_without_response(
            &FrameReadError::Truncated {
                expected: 9,
                got: 2,
            }
        ));
        assert!(frame_error_closes_without_response(&FrameReadError::Io(
            io::Error::new(io::ErrorKind::TimedOut, "read timeout")
        )));
        assert!(frame_error_closes_without_response(&FrameReadError::Io(
            io::Error::new(io::ErrorKind::WouldBlock, "timeout on unix")
        )));
        assert!(frame_error_closes_without_response(&FrameReadError::Io(
            io::Error::new(io::ErrorKind::ConnectionReset, "peer reset")
        )));
        assert!(frame_error_closes_without_response(&FrameReadError::Io(
            io::Error::new(io::ErrorKind::UnexpectedEof, "short read")
        )));

        assert!(!frame_error_closes_without_response(
            &FrameReadError::TooLarge {
                announced: 9,
                max: 4,
            }
        ));
        assert!(!frame_error_closes_without_response(&FrameReadError::Io(
            io::Error::other("non-timeout read failure")
        )));
        let decode_err = serde_json::from_str::<DaemonRequest>("{").unwrap_err();
        assert!(!frame_error_closes_without_response(
            &FrameReadError::Decode(decode_err)
        ));
    }

    #[test]
    fn accept_loop_terminated_io_error_kind_labels_are_stable() {
        assert_eq!(
            io_error_kind_label(io::ErrorKind::Interrupted),
            "interrupted"
        );
        assert_eq!(io_error_kind_label(io::ErrorKind::AddrInUse), "addr_in_use");
        assert_eq!(io_error_kind_label(io::ErrorKind::TimedOut), "timed_out");
        assert_eq!(
            io_error_kind_label(io::ErrorKind::UnexpectedEof),
            "unexpected_eof"
        );
    }

    #[test]
    fn dispatch_schema_mismatch_returns_schema_mismatch_code() {
        let bogus = DaemonRequest {
            schema: "ee.daemon.request.v0_wrong".to_owned(),
            request_id: "req-schema-001".to_owned(),
            agent_id: TEST_AGENT_ID.to_owned(),
            workspace_id: None,
            method: METHOD_ECHO.to_owned(),
            params: serde_json::Value::Null,
        };
        let response = dispatch(&bogus);
        let error = response.error.as_ref().expect("must have error");
        assert_eq!(error.code, DAEMON_REQUEST_SCHEMA_MISMATCH_CODE);
    }

    #[test]
    fn daemon_cancellation_drains_in_flight_workers_before_shutdown_reports_idle() {
        let pool = InflightPool::new(1);
        let permit = pool.try_acquire().expect("first permit must acquire");

        assert!(
            !pool.wait_until_idle(Duration::from_millis(1)),
            "pool with a held permit must not report idle"
        );

        drop(permit);

        assert!(
            pool.wait_until_idle(Duration::from_millis(50)),
            "pool must report idle after the last permit drops"
        );
    }

    #[test]
    fn daemon_shutdown_timeout_can_be_retried_after_workers_drain() {
        let pool = InflightPool::new(1);
        let mut permit = pool.try_acquire().expect("first permit must acquire");
        assert!(permit.suspend());
        assert!(pool.wait_until_idle(Duration::ZERO));
        assert!(!pool.wait_until_drained(Duration::ZERO));
        let mut handle = DaemonServerHandle {
            socket_path: std::env::temp_dir().join(format!(
                "ee-daemon-drain-test-{}-{}",
                std::process::id(),
                uuid::Uuid::now_v7()
            )),
            socket_identity: None,
            socket_publish_lock: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            search_warm_state: Arc::new(AtomicU8::new(warm_posture::COLD)),
            read_pools: Arc::new(DaemonReadPools::default()),
            pool,
            accept_thread: None,
            accept_wakeup: None,
            scheduler_thread: None,
            warm_thread: None,
            shutdown_done: AtomicBool::new(false),
            workers_drained: AtomicBool::new(false),
            write_handle: None,
            write_owner_task: None,
            write_runtime: None,
            write_owner_drain: None,
        };

        let error = handle
            .shutdown_with_worker_drain_timeout(Duration::from_millis(1))
            .expect_err("held worker permit must make shutdown time out");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            handle.shutdown_done.load(Ordering::Acquire),
            "listener/socket teardown should not be retried after the first shutdown attempt"
        );
        assert!(
            !handle.workers_drained.load(Ordering::Acquire),
            "timed-out worker drain must not be recorded as success"
        );

        drop(permit);

        handle
            .shutdown_with_worker_drain_timeout(Duration::from_millis(50))
            .expect("shutdown retry should succeed once workers drain");
        assert!(
            handle.workers_drained.load(Ordering::Acquire),
            "successful retry must latch drained worker state"
        );
    }

    #[test]
    fn daemon_shutdown_worker_timeout_retains_write_actor_until_retry() {
        use crate::core::write_owner::{
            DEFAULT_CHANNEL_CAPACITY, WriteHotPathConfig, WriteOperation, WriteOwner, WriteResult,
        };

        let runtime = Arc::new(crate::core::build_cli_runtime().expect("build write runtime"));
        let (owner, write_handle) = WriteOwner::new(DEFAULT_CHANNEL_CAPACITY);
        let worker_write_handle = write_handle.clone();
        let mut receipt = worker_write_handle
            .try_submit(WriteOperation::Custom {
                operation_type: "ee.daemon.unsupported".to_owned(),
                payload: serde_json::json!({}),
            })
            .expect("accept queued work before shutdown");
        let task = runtime
            .handle()
            .try_spawn(async move {
                let cx = asupersync::Cx::current().expect("actor task has a request context");
                let _ = owner
                    .run_group_commit(&cx, WriteHotPathConfig::default(), |operations| {
                        Ok(operations
                            .iter()
                            .map(execute_write_operation)
                            .collect::<Vec<_>>())
                    })
                    .await;
            })
            .expect("spawn write actor");
        let pool = InflightPool::new(1);
        let permit = pool.try_acquire().expect("reserve live connection worker");
        let mut handle = DaemonServerHandle {
            socket_path: std::env::temp_dir().join(format!(
                "ee-daemon-write-drain-test-{}-{}",
                std::process::id(),
                uuid::Uuid::now_v7()
            )),
            socket_identity: None,
            socket_publish_lock: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            search_warm_state: Arc::new(AtomicU8::new(warm_posture::COLD)),
            read_pools: Arc::new(DaemonReadPools::default()),
            pool,
            accept_thread: None,
            accept_wakeup: None,
            scheduler_thread: None,
            warm_thread: None,
            shutdown_done: AtomicBool::new(false),
            workers_drained: AtomicBool::new(false),
            write_handle: Some(write_handle),
            write_owner_task: Some(task),
            write_runtime: Some(runtime),
            write_owner_drain: None,
        };

        let (result_tx, result_rx) = mpsc::channel();
        let shutdown_thread = thread::spawn(move || {
            let result = handle.shutdown_with_worker_drain_timeout(Duration::from_millis(10));
            result_tx
                .send((handle, result))
                .expect("return shutdown result and retained ownership");
        });
        // The old code waited indefinitely for worker_write_handle to close the
        // actor's queue. Release that sender even on failure, so this regression
        // reports a bounded assertion failure rather than hanging the test suite.
        let first_result = result_rx.recv_timeout(Duration::from_secs(1));
        let returned_before_worker_release = first_result.is_ok();
        drop(worker_write_handle);
        drop(permit);
        let (mut handle, first_result) = first_result
            .or_else(|_| result_rx.recv_timeout(Duration::from_secs(5)))
            .expect("shutdown must finish after releasing the worker");
        shutdown_thread.join().expect("join shutdown caller");

        assert!(
            returned_before_worker_release,
            "worker timeout must return while the worker still owns a write producer"
        );
        assert_eq!(
            first_result.expect_err("live worker must time out").kind(),
            io::ErrorKind::TimedOut
        );
        assert!(handle.write_handle.is_some(), "retain the actor producer");
        assert!(handle.write_owner_task.is_some(), "retain the actor join");
        assert!(handle.write_runtime.is_some(), "retain the write runtime");
        assert!(!handle.workers_drained.load(Ordering::Acquire));

        let outcome = handle
            .write_runtime
            .as_ref()
            .expect("timeout retains runtime for accepted work")
            .block_on(async {
                let cx = asupersync::Cx::current().expect("receipt wait has a request context");
                receipt.recv(&cx).await
            });
        assert!(
            matches!(outcome, Ok(WriteResult::Failed { .. })),
            "accepted work must settle normally after shutdown times out"
        );

        handle
            .shutdown_with_worker_drain_timeout(Duration::from_millis(50))
            .expect("retry drains the actor after its worker finishes");
        assert!(handle.workers_drained.load(Ordering::Acquire));
        assert!(handle.write_handle.is_none());
        assert!(handle.write_owner_task.is_none());
        assert!(handle.write_runtime.is_none());
    }

    struct BlockedWriteOwnerDrainFixture {
        handle: DaemonServerHandle,
        receipt: asupersync::channel::oneshot::Receiver<crate::core::write_owner::WriteResult>,
        entered_rx: mpsc::Receiver<()>,
        release_tx: mpsc::Sender<()>,
        runtime_liveness: std::sync::Weak<asupersync::runtime::Runtime>,
    }

    fn blocked_write_owner_drain_fixture() -> BlockedWriteOwnerDrainFixture {
        use crate::core::write_owner::{
            DEFAULT_CHANNEL_CAPACITY, WriteHotPathConfig, WriteOperation, WriteOwner, WriteResult,
        };

        let runtime = Arc::new(crate::core::build_cli_runtime().expect("build write runtime"));
        let runtime_liveness = Arc::downgrade(&runtime);
        let (owner, write_handle) = WriteOwner::new(DEFAULT_CHANNEL_CAPACITY);
        let receipt = write_handle
            .try_submit(WriteOperation::Custom {
                operation_type: "ee.daemon.shutdown-drain-test".to_owned(),
                payload: serde_json::json!({}),
            })
            .expect("accept a write before closing its producer");
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let task = runtime
            .handle()
            .try_spawn(async move {
                let cx = asupersync::Cx::current().expect("actor task has a request context");
                let _ = owner
                    .run_group_commit(&cx, WriteHotPathConfig::default(), move |operations| {
                        entered_tx
                            .send(())
                            .expect("report accepted write execution");
                        release_rx.recv().expect("wait for blocked write release");
                        Ok(operations
                            .iter()
                            .map(|_| WriteResult::Success {
                                entity_id: Some("drained".to_owned()),
                            })
                            .collect())
                    })
                    .await;
            })
            .expect("spawn write actor");
        let handle = DaemonServerHandle {
            socket_path: std::env::temp_dir().join(format!(
                "ee-daemon-blocked-write-test-{}-{}",
                std::process::id(),
                uuid::Uuid::now_v7()
            )),
            socket_identity: None,
            socket_publish_lock: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            search_warm_state: Arc::new(AtomicU8::new(warm_posture::COLD)),
            read_pools: Arc::new(DaemonReadPools::default()),
            pool: InflightPool::new(1),
            accept_thread: None,
            accept_wakeup: None,
            scheduler_thread: None,
            warm_thread: None,
            shutdown_done: AtomicBool::new(false),
            workers_drained: AtomicBool::new(false),
            write_handle: Some(write_handle),
            write_owner_task: Some(task),
            write_runtime: Some(runtime),
            write_owner_drain: None,
        };
        BlockedWriteOwnerDrainFixture {
            handle,
            receipt,
            entered_rx,
            release_tx,
            runtime_liveness,
        }
    }

    #[test]
    fn daemon_shutdown_write_owner_timeout_retains_accepted_work_until_retry() {
        use crate::core::write_owner::WriteResult;

        let BlockedWriteOwnerDrainFixture {
            mut handle,
            mut receipt,
            entered_rx,
            release_tx,
            runtime_liveness,
        } = blocked_write_owner_drain_fixture();
        let (result_tx, result_rx) = mpsc::channel();
        let shutdown_thread = thread::spawn(move || {
            let first_result = handle
                .shutdown_with_drain_timeouts(Duration::from_millis(10), Duration::from_millis(10));
            let first_retained = handle.write_owner_drain.is_some()
                && handle.write_handle.is_none()
                && handle.write_owner_task.is_none()
                && handle.write_runtime.is_none()
                && handle.workers_drained.load(Ordering::Acquire);
            let retry_result = handle
                .shutdown_with_drain_timeouts(Duration::from_millis(10), Duration::from_millis(10));
            let retry_retained = handle.write_owner_drain.is_some();
            result_tx
                .send((
                    handle,
                    first_result,
                    retry_result,
                    first_retained,
                    retry_retained,
                ))
                .expect("return both shutdown attempts and actor ownership");
        });
        let entered = entered_rx.recv_timeout(Duration::from_secs(5)).is_ok();
        let result = result_rx.recv_timeout(Duration::from_secs(1));
        let returned_before_release = result.is_ok();
        let runtime_owned_before_release = runtime_liveness.strong_count() > 0;

        // Release before assertions, including on the old unbounded path, so a
        // regression fails a bounded assertion instead of stranding the suite.
        let _ = release_tx.send(());
        let (mut handle, first_result, retry_result, first_retained, retry_retained) = result
            .or_else(|_| result_rx.recv_timeout(Duration::from_secs(5)))
            .expect("shutdown caller must return after the write is released");
        shutdown_thread.join().expect("join shutdown caller");
        let final_result =
            handle.shutdown_with_drain_timeouts(Duration::from_millis(50), Duration::from_secs(5));
        let outcome = receipt.try_recv();

        assert!(
            entered,
            "the real write actor must enter the blocking callback"
        );
        assert!(
            returned_before_release,
            "shutdown and its retry must return while an accepted write remains blocked"
        );
        assert_eq!(
            first_result
                .expect_err("first actor drain must time out")
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert_eq!(
            retry_result
                .expect_err("retry must not falsely report success")
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(
            first_retained,
            "handoff must retain the actor and its runtime together"
        );
        assert!(
            retry_retained,
            "a second timeout must retain the same pending drain"
        );
        assert!(
            runtime_owned_before_release,
            "accepted work must retain its runtime"
        );
        final_result.expect("released write must drain successfully on retry");
        assert!(
            matches!(outcome, Ok(WriteResult::Success { entity_id }) if entity_id.as_deref() == Some("drained")),
            "accepted work must settle successfully rather than being cancelled"
        );
        assert!(handle.write_owner_drain.is_none());
        assert!(handle.write_owner_task.is_none());
        assert!(handle.write_runtime.is_none());
        assert_eq!(
            runtime_liveness.strong_count(),
            0,
            "completion must include runtime teardown"
        );
        handle
            .shutdown_with_drain_timeouts(Duration::ZERO, Duration::ZERO)
            .expect("completed shutdown remains idempotent");
    }

    #[test]
    fn daemon_drop_after_write_timeout_preserves_runtime_until_accepted_work_finishes() {
        use crate::core::write_owner::WriteResult;

        let BlockedWriteOwnerDrainFixture {
            mut handle,
            mut receipt,
            entered_rx,
            release_tx,
            runtime_liveness,
        } = blocked_write_owner_drain_fixture();
        let socket_root = private_tempdir();
        let broker = SocketBroker::new(socket_root.path().join("draining-owner.sock"));
        let endpoint_lease = Arc::new(
            broker
                .acquire_publish_lock()
                .expect("acquire endpoint lease"),
        );
        let lease_liveness = Arc::downgrade(&endpoint_lease);
        handle.socket_path = broker.socket_path().to_owned();
        handle.socket_publish_lock = Some(endpoint_lease);
        let (result_tx, result_rx) = mpsc::channel();
        let shutdown_thread = thread::spawn(move || {
            let result = handle
                .shutdown_with_drain_timeouts(Duration::from_millis(10), Duration::from_millis(10));
            result_tx
                .send((handle, result))
                .expect("return initial shutdown result");
        });
        let entered = entered_rx.recv_timeout(Duration::from_secs(5)).is_ok();
        let first_result = result_rx.recv_timeout(Duration::from_secs(1));
        let first_returned_before_release = first_result.is_ok();
        if !first_returned_before_release {
            let _ = release_tx.send(());
        }
        let (handle, first_result) = first_result
            .or_else(|_| result_rx.recv_timeout(Duration::from_secs(5)))
            .expect("initial shutdown must return after releasing a stuck write");
        shutdown_thread
            .join()
            .expect("join initial shutdown caller");

        let (drop_tx, drop_rx) = mpsc::channel();
        let drop_thread = thread::spawn(move || {
            drop(handle);
            drop_tx.send(()).expect("report handle destruction");
        });
        let dropped =
            drop_rx.recv_timeout(DAEMON_WRITE_OWNER_DRAIN_TIMEOUT + Duration::from_secs(1));
        let dropped_before_release = dropped.is_ok();
        let runtime_owned_after_drop = runtime_liveness.strong_count() > 0;
        let lease_owned_after_drop = matches!(
            broker.acquire_publish_lock(),
            Err(DaemonStartError::AlreadyRunning { .. })
        );
        let _ = release_tx.send(());
        dropped
            .or_else(|_| drop_rx.recv_timeout(Duration::from_secs(5)))
            .expect("Drop must finish after the write is released");
        drop_thread.join().expect("join handle destructor");

        // The handle is gone, so the detached drain itself must dispose of the
        // runtime. A Weak observer cannot accidentally keep that runtime alive.
        let wait_started = Instant::now();
        while (runtime_liveness.strong_count() > 0 || lease_liveness.strong_count() > 0)
            && wait_started.elapsed() < Duration::from_secs(5)
        {
            thread::sleep(Duration::from_millis(1));
        }
        let outcome = receipt.try_recv();

        assert!(entered, "the actor must execute the accepted write");
        assert!(
            first_returned_before_release,
            "explicit shutdown must be bounded"
        );
        assert_eq!(
            first_result
                .expect_err("blocked actor must time out")
                .kind(),
            io::ErrorKind::TimedOut
        );
        assert!(
            dropped_before_release,
            "dropping a timed-out handle must not synchronously join the blocked runtime"
        );
        assert!(
            runtime_owned_after_drop,
            "the detached drain must retain accepted work"
        );
        assert!(
            lease_owned_after_drop,
            "accepted writes must retain the endpoint lease after their handle is dropped"
        );
        assert_eq!(
            runtime_liveness.strong_count(),
            0,
            "the runtime must retire after settlement"
        );
        assert_eq!(lease_liveness.strong_count(), 0);
        let _restarted_owner = broker
            .acquire_publish_lock()
            .expect("endpoint lease releases after accepted work and runtime settle");
        assert!(
            matches!(outcome, Ok(WriteResult::Success { entity_id }) if entity_id.as_deref() == Some("drained")),
            "destroying the daemon handle must not cancel the accepted operation"
        );
    }

    #[test]
    fn daemon_drop_after_worker_timeout_drives_accepted_writes_to_completion() {
        use crate::core::write_owner::WriteResult;

        let BlockedWriteOwnerDrainFixture {
            mut handle,
            mut receipt,
            entered_rx,
            release_tx,
            runtime_liveness,
        } = blocked_write_owner_drain_fixture();
        let socket_root = private_tempdir();
        let broker = SocketBroker::new(socket_root.path().join("draining-worker.sock"));
        let endpoint_lease = Arc::new(
            broker
                .acquire_publish_lock()
                .expect("acquire endpoint lease"),
        );
        let lease_liveness = Arc::downgrade(&endpoint_lease);
        let worker_endpoint_lease = Arc::clone(&endpoint_lease);
        handle.socket_path = broker.socket_path().to_owned();
        handle.socket_publish_lock = Some(endpoint_lease);
        let permit = handle.pool.try_acquire().expect("retain a live worker");
        let worker_router = DaemonWriteRouter {
            runtime: Arc::clone(handle.write_runtime.as_ref().expect("hosted runtime")),
            handle: handle
                .write_handle
                .as_ref()
                .expect("hosted producer")
                .clone(),
        };
        let first_result = handle
            .shutdown_with_drain_timeouts(Duration::from_millis(10), Duration::from_millis(10));
        assert_eq!(
            first_result.expect_err("live worker must time out").kind(),
            io::ErrorKind::TimedOut
        );
        assert!(handle.write_owner_drain.is_none());
        assert!(handle.write_owner_task.is_some());

        // The request is already accepted, but its worker no longer polls a
        // receipt. Only the daemon's drain can drive the current-thread actor.
        let (drop_tx, drop_rx) = mpsc::channel();
        let drop_thread = thread::spawn(move || {
            drop(handle);
            let _ = drop_tx.send(());
        });
        let dropped = drop_rx.recv_timeout(DAEMON_WORKER_DRAIN_TIMEOUT + Duration::from_secs(1));
        let dropped_before_worker_release = dropped.is_ok();
        let entered = entered_rx.recv_timeout(Duration::from_secs(5)).is_ok();

        // Release every live owner before assertions so a broken shutdown
        // reports failure without leaving the test's actor or worker blocked.
        drop(worker_router);
        drop(permit);
        drop(worker_endpoint_lease);
        let runtime_owned_after_worker_release = runtime_liveness.strong_count() > 0;
        let lease_owned_after_worker_release = matches!(
            broker.acquire_publish_lock(),
            Err(DaemonStartError::AlreadyRunning { .. })
        );
        let _ = release_tx.send(());
        dropped
            .or_else(|_| drop_rx.recv_timeout(Duration::from_secs(5)))
            .expect("daemon destruction must finish once the worker is released");
        drop_thread.join().expect("join daemon destructor");
        let wait_started = Instant::now();
        while (runtime_liveness.strong_count() > 0 || lease_liveness.strong_count() > 0)
            && wait_started.elapsed() < Duration::from_secs(5)
        {
            thread::sleep(Duration::from_millis(1));
        }
        let outcome = receipt.try_recv();

        assert!(
            dropped_before_worker_release,
            "destruction must remain bounded while the connection worker is live"
        );
        assert!(entered, "destruction must drive the accepted write");
        assert!(
            runtime_owned_after_worker_release,
            "the drain must own the runtime after the last connection worker exits"
        );
        assert!(
            lease_owned_after_worker_release,
            "accepted work must retain the endpoint lease after the last connection worker exits"
        );
        assert_eq!(
            runtime_liveness.strong_count(),
            0,
            "drain must retire the runtime"
        );
        assert_eq!(lease_liveness.strong_count(), 0);
        let _restarted_owner = broker
            .acquire_publish_lock()
            .expect("endpoint lease releases after the accepted write and runtime settle");
        assert!(
            matches!(outcome, Ok(WriteResult::Success { entity_id }) if entity_id.as_deref() == Some("drained")),
            "worker timeout followed by destruction must not discard accepted work"
        );
    }

    #[test]
    fn daemon_shutdown_unparks_idle_scheduler_before_join() {
        let workspace = tempfile::tempdir().expect("scheduler workspace");
        let workspace_path = workspace.path().to_string_lossy().into_owned();
        let shutdown = Arc::new(AtomicBool::new(false));
        let scheduler_shutdown = Arc::clone(&shutdown);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            entered_tx
                .send(())
                .expect("notify scheduler is ready to park");
            // Deliberately exceed the unchanged join budget: only the handle's
            // wake notification should release this idle wait. An early wake
            // must remain available even if it arrives before park_timeout.
            loop {
                thread::park_timeout(Duration::from_secs(30));
                if scheduler_shutdown.load(Ordering::Acquire) {
                    break;
                }
            }
            crate::steward::run_daemon_background_scheduler(&workspace_path, scheduler_shutdown);
            done_tx
                .send(SchedulerThreadExit::Returned)
                .expect("notify scheduler returned");
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("scheduler thread must reach its idle wait");
        let mut handle = DaemonServerHandle {
            socket_path: workspace.path().join("scheduler.sock"),
            socket_identity: None,
            socket_publish_lock: None,
            shutdown,
            search_warm_state: Arc::new(AtomicU8::new(warm_posture::COLD)),
            read_pools: Arc::new(DaemonReadPools::default()),
            pool: InflightPool::new(1),
            accept_thread: None,
            accept_wakeup: None,
            scheduler_thread: Some(SchedulerThreadHandle { join, done_rx }),
            warm_thread: None,
            shutdown_done: AtomicBool::new(false),
            workers_drained: AtomicBool::new(false),
            write_handle: None,
            write_owner_task: None,
            write_runtime: None,
            write_owner_drain: None,
        };

        let result = handle.shutdown();
        if let Some(scheduler) = &handle.scheduler_thread {
            // Release the owned test thread on failure without replacing the
            // original shutdown result or reporting its timeout as success.
            scheduler.join.thread().unpark();
        }
        result.expect("shutdown must notify the idle scheduler before its join deadline");
        assert!(handle.scheduler_thread.is_none());
        assert!(handle.workers_drained.load(Ordering::Acquire));
        assert!(
            !workspace.path().join(".ee").exists(),
            "shutdown before the first tick must not initialize workspace state"
        );
    }

    #[test]
    fn daemon_scheduler_join_timeout_can_be_retried_after_busy_task_exits() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let join = thread::spawn(move || {
            entered_tx.send(()).expect("notify scheduler entered");
            release_rx.recv().expect("wait for busy scheduler release");
            let _ = done_tx.send(SchedulerThreadExit::Returned);
        });
        entered_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("scheduler test thread must enter busy section");

        let mut handle = DaemonServerHandle {
            socket_path: std::env::temp_dir().join(format!(
                "ee-daemon-scheduler-timeout-test-{}-{}",
                std::process::id(),
                uuid::Uuid::now_v7()
            )),
            socket_identity: None,
            socket_publish_lock: None,
            shutdown: Arc::new(AtomicBool::new(false)),
            search_warm_state: Arc::new(AtomicU8::new(warm_posture::COLD)),
            read_pools: Arc::new(DaemonReadPools::default()),
            pool: InflightPool::new(1),
            accept_thread: None,
            accept_wakeup: None,
            scheduler_thread: Some(SchedulerThreadHandle { join, done_rx }),
            warm_thread: None,
            shutdown_done: AtomicBool::new(false),
            workers_drained: AtomicBool::new(false),
            write_handle: None,
            write_owner_task: None,
            write_runtime: None,
            write_owner_drain: None,
        };

        let started = Instant::now();
        let error = handle
            .shutdown_with_worker_drain_timeout(Duration::from_millis(20))
            .expect_err("busy scheduler must make shutdown return a bounded timeout");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < DAEMON_SCHEDULER_JOIN_TIMEOUT + Duration::from_millis(500),
            "scheduler shutdown must be bounded; elapsed {:?}",
            started.elapsed()
        );
        assert!(
            handle.scheduler_thread.is_some(),
            "timed-out scheduler join must remain retryable"
        );

        release_tx.send(()).expect("release busy scheduler");
        handle
            .shutdown_with_worker_drain_timeout(Duration::from_millis(50))
            .expect("shutdown retry must join scheduler after busy task exits");
        assert!(
            handle.scheduler_thread.is_none(),
            "successful retry must consume scheduler join handle"
        );
    }

    /// bd-b82q4: a connection-handler panic must surface to the client
    /// as a structured `daemon_handler_panic` envelope rather than a
    /// torn-down connection, and the accept loop must keep running.
    /// `dispatch` has no panicking method today, so this test exercises
    /// the exact `catch_unwind` + `build_panic_response` composition
    /// that `handle_connection` runs, pinning the contract before a
    /// warm-load method that *can* panic lands behind the dispatch
    /// table.
    #[test]
    fn handle_connection_panicking_method_returns_structured_envelope_not_connection_reset() {
        let request_id = "req-panic-001";
        let request = DaemonRequest::new(
            request_id,
            TEST_AGENT_ID,
            METHOD_CONTEXT,
            serde_json::json!({"task": "panic"}),
        );
        let dispatched =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> DaemonResponse {
                panic!("simulated warm-load bounds-check failure");
            }));
        let response = match dispatched {
            Ok(response) => response,
            Err(payload) => build_panic_response(&request, payload.as_ref()),
        };
        // The client gets a real, parseable envelope — not a reset.
        assert_eq!(response.request_id, request_id);
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        let error = response
            .error
            .as_ref()
            .expect("panic must yield an error envelope");
        assert_eq!(error.code, DAEMON_HANDLER_PANIC_CODE);
        assert!(
            response
                .degraded_codes
                .contains(&DAEMON_HANDLER_PANIC_CODE.to_owned())
        );
        // The wire message is the fixed generic string — the raw panic
        // payload must NOT leak onto the wire.
        assert!(
            error.message.contains("daemon handler panicked"),
            "envelope message should be the generic panic notice, got: {}",
            error.message
        );
        assert!(
            !error.message.contains("bounds-check"),
            "raw panic payload must not leak onto the wire, got: {}",
            error.message
        );
    }

    #[test]
    fn sanitize_panic_message_strips_control_chars_and_truncates() {
        // Control characters (here a CRLF and a TAB) collapse to spaces
        // so a hostile panic payload cannot forge extra log lines.
        let dirty = "line one\r\nline two\tend";
        let clean = sanitize_panic_message(dirty);
        assert_eq!(clean, "line one  line two end");
        assert!(!clean.contains('\n'));
        assert!(!clean.contains('\r'));
        assert!(!clean.contains('\t'));

        // Oversized payloads truncate with an ellipsis marker so the
        // log line stays bounded.
        let huge = "a".repeat(DAEMON_PANIC_LOG_MAX_BYTES * 2);
        let bounded = sanitize_panic_message(&huge);
        assert!(bounded.len() <= DAEMON_PANIC_LOG_MAX_BYTES + 3);
        assert!(bounded.ends_with("..."));
    }

    #[test]
    fn extract_panic_payload_str_handles_str_string_and_other() {
        let str_payload: Box<dyn std::any::Any + Send> = Box::new("static str panic");
        assert_eq!(
            extract_panic_payload_str(str_payload.as_ref()),
            "static str panic"
        );

        let string_payload: Box<dyn std::any::Any + Send> = Box::new(String::from("owned panic"));
        assert_eq!(
            extract_panic_payload_str(string_payload.as_ref()),
            "owned panic"
        );

        let other_payload: Box<dyn std::any::Any + Send> = Box::new(42_u32);
        assert_eq!(
            extract_panic_payload_str(other_payload.as_ref()),
            "<non-string panic payload>"
        );
    }

    fn private_tempdir() -> tempfile::TempDir {
        // Pinned remote verification can set TMPDIR to a long materialized
        // checkout path whose ancestors intentionally fail the daemon's
        // security policy (or whose socket names exceed SUN_LEN). Keep the
        // fixture under the canonical system temp root instead: /tmp is
        // sticky on Unix, while the fresh leaf remains owner-only.
        let temp_root = fs::canonicalize("/tmp").expect("canonical Unix temp root");
        let temp = tempfile::Builder::new()
            .prefix("ee-sb-")
            .tempdir_in(temp_root)
            .expect("private short socket tempdir");
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o700))
            .expect("make tempdir private");
        temp
    }

    fn socket_fixture_identity(path: &Path) -> DaemonSocketIdentity {
        DaemonSocketIdentity::from_metadata(
            &fs::symlink_metadata(path).expect("fixture pathname metadata"),
        )
    }

    #[test]
    fn start_server_then_echo_is_disabled_by_default() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-test.sock");
        let mut handle = start_server(&socket_path).expect("server must start");

        let request = DaemonRequest::new(
            "req-roundtrip-001",
            TEST_AGENT_ID,
            METHOD_ECHO,
            serde_json::json!({"ping": "pong"}),
        );
        let response = client_round_trip(handle.socket_path(), &request).expect("round-trip");
        assert_eq!(response.request_id, "req-roundtrip-001");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        assert!(response.result.is_none());
        let error = response.error.as_ref().expect("echo must be disabled");
        assert_eq!(error.code, DAEMON_ECHO_DISABLED_CODE);

        handle.shutdown().expect("shutdown");
        // After shutdown, the socket file must be gone so a subsequent
        // start_server against the same path does not need manual
        // cleanup.
        assert!(!socket_path.exists(), "socket file must be unlinked");
    }

    #[test]
    fn start_server_refuses_non_socket_existing_file() {
        let temp = private_tempdir();
        let path = temp.path().join("not-a-socket");
        fs::write(&path, b"i am a regular file").expect("write");
        let error = start_server(&path).expect_err("must refuse non-socket");
        assert!(matches!(error, DaemonStartError::SocketPathOccupied { .. }));
        // The regular file must still exist after the refused start;
        // the daemon must not silently overwrite arbitrary paths.
        assert!(path.exists());
    }

    #[test]
    fn start_server_refuses_group_or_world_accessible_parent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let parent = temp.path().join("shared-parent");
        fs::create_dir(&parent).expect("create shared parent");
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755))
            .expect("make parent group/other accessible");
        let socket_path = parent.join("ee-daemon.sock");

        let error = start_server(&socket_path).expect_err("must refuse unsafe parent");

        match error {
            DaemonStartError::InsecureSocketParent { path, reason } => {
                assert_eq!(path, parent);
                assert!(
                    reason.contains("group or other access"),
                    "unsafe-mode reason should name group/other access, got {reason}"
                );
            }
            other => panic!("expected InsecureSocketParent, got {other:?}"),
        }
    }

    #[test]
    fn start_server_refuses_symlink_parent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let real_parent = temp.path().join("real-parent");
        let symlink_parent = temp.path().join("symlink-parent");
        fs::create_dir(&real_parent).expect("create real parent");
        std::os::unix::fs::symlink(&real_parent, &symlink_parent).expect("create parent symlink");
        let socket_path = symlink_parent.join("ee-daemon.sock");

        let error = start_server(&socket_path).expect_err("must refuse symlink parent");

        match error {
            DaemonStartError::InsecureSocketParent { path, reason } => {
                assert_eq!(path, symlink_parent);
                assert!(
                    reason.contains("not a real directory"),
                    "symlink-parent reason should name real-directory requirement, got {reason}"
                );
            }
            other => panic!("expected InsecureSocketParent, got {other:?}"),
        }
    }

    #[test]
    fn start_server_refuses_live_existing_socket() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-live.sock");
        let mut first = start_server(&socket_path).expect("first server must start");

        let error = start_server(&socket_path).expect_err("second start must refuse live socket");
        assert!(
            matches!(error, DaemonStartError::AlreadyRunning { .. }),
            "second start against a live daemon must return AlreadyRunning; got {error:?}",
        );

        let request = context_request(
            "req-live-existing-001",
            TEST_AGENT_ID,
            serde_json::json!({"still": "first"}),
        );
        let response =
            client_round_trip(first.socket_path(), &request).expect("first daemon remains live");
        assert_eq!(response.request_id, "req-live-existing-001");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        let error = response.error.as_ref().expect("context params error");
        assert_eq!(error.code, DAEMON_CONTEXT_PARAMS_INVALID_CODE);

        first.shutdown().expect("shutdown");
    }

    /// Regression test for bd-3j0td. The UDS file must land on disk
    /// with mode 0o600 — owner-rw only — so that no other local UID
    /// can `connect(2)` even when the parent directory's 0o700 gate
    /// is bypassed (custom XDG_RUNTIME_DIR, operator-set TMPDIR, etc.).
    /// A future refactor that loses the chmod step would re-open the
    /// world-connectable hole this pin defends against; sentinel
    /// string `metadata.mode() & 0o777 == 0o600` per the bd-3j0td
    /// proposed-fix bullet 4.
    #[test]
    fn start_server_socket_file_is_owner_rw_only() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-mode.sock");
        let mut handle = start_server(&socket_path).expect("server must start");
        // The chmod runs synchronously inside start_server before it
        // returns, so the mode is observable immediately. Read via
        // `symlink_metadata` so a follow-up refactor that swapped the
        // bound path for a symlink would surface as a test failure.
        let metadata = fs::symlink_metadata(handle.socket_path()).expect("socket metadata");
        let mode = metadata.permissions().mode() & 0o777;
        assert_eq!(
            mode,
            0o600,
            "UDS socket file at {} must be mode 0o600 (owner-rw only) per bd-3j0td; \
             observed 0o{mode:o}. World-connectable sockets are the cross-tenant \
             exfil attack surface the chmod step defends.",
            handle.socket_path().display()
        );
        handle.shutdown().expect("shutdown");
    }

    /// Regression test for bd-3j0td peer-credential gate. A second
    /// connection from the same UID round-trips (the gate compares
    /// effective UIDs; both peer and daemon are this test process).
    /// The same-UID path landing here means the negative path —
    /// peer_uid != own — can only fire on a real cross-UID connection,
    /// which the test harness cannot create without elevated
    /// privileges; the structural pin is that the gate IS in the
    /// dispatch path and does not refuse the legitimate same-UID
    /// caller.
    #[test]
    fn handle_connection_admits_same_uid_peer() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-peer.sock");
        let mut handle = start_server(&socket_path).expect("server must start");

        let request = context_request(
            "req-peer-001",
            TEST_AGENT_ID,
            serde_json::json!({"peer": "self"}),
        );
        let response = client_round_trip(handle.socket_path(), &request).expect("round-trip");
        assert_eq!(response.request_id, "req-peer-001");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        let error = response
            .error
            .as_ref()
            .expect("same-UID peer reaches dispatch");
        assert_eq!(error.code, DAEMON_CONTEXT_PARAMS_INVALID_CODE);

        handle.shutdown().expect("shutdown");
    }

    #[test]
    fn start_server_for_workspace_rejects_same_uid_context_for_wrong_workspace() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-workspace-auth.sock");
        let mut handle = start_server_for_workspace(&socket_path, TEST_WORKSPACE_ID)
            .expect("workspace-bound server must start");

        let mut request = context_request(
            "req-peer-wrong-workspace-001",
            TEST_AGENT_ID,
            serde_json::json!({"peer": "self"}),
        );
        request.workspace_id = Some("workspace-other".to_owned());
        let response = client_round_trip(handle.socket_path(), &request).expect("round-trip");
        assert_eq!(response.request_id, "req-peer-wrong-workspace-001");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        let error = response
            .error
            .as_ref()
            .expect("wrong workspace reaches method authorization");
        assert_eq!(error.code, DAEMON_METHOD_UNAUTHORIZED_CODE);
        assert!(
            response
                .degraded_codes
                .contains(&DAEMON_METHOD_UNAUTHORIZED_CODE.to_owned())
        );

        handle.shutdown().expect("shutdown");
    }

    /// bd-3ik2d: a stale socket left by a crashed prior daemon must be
    /// replaced atomically. The fix binds a temp path and `rename(2)`s
    /// it over the stale socket — there is no `remove_file` step that a
    /// racing attacker could exploit (the former TOCTOU window). Here we
    /// leave a dead socket file behind (bind, then drop the listener
    /// without unlinking) and assert the next `start_server` publishes a
    /// fresh, live, 0o600 socket over it.
    #[test]
    fn start_server_replaces_stale_socket_atomically() {
        use std::os::unix::fs::FileTypeExt;

        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-stale.sock");

        // Simulate a crashed daemon: bind then drop the listener WITHOUT
        // unlinking, leaving a dead socket file on disk.
        {
            let stale = UnixListener::bind(&socket_path).expect("stale bind");
            drop(stale);
        }
        assert!(
            fs::symlink_metadata(&socket_path)
                .expect("stale socket must remain on disk")
                .file_type()
                .is_socket(),
            "precondition: a stale socket file occupies the path",
        );

        let mut handle = start_server(&socket_path).expect("server must replace stale socket");

        let metadata = fs::symlink_metadata(handle.socket_path()).expect("socket metadata");
        assert!(
            metadata.file_type().is_socket(),
            "published path must be a socket"
        );
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "replaced socket must be 0o600 (bd-3j0td invariant preserved across rename)",
        );
        let request = context_request(
            "req-stale-001",
            TEST_AGENT_ID,
            serde_json::json!({"ping": 1}),
        );
        let response = client_round_trip(handle.socket_path(), &request).expect("round-trip");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        let error = response.error.as_ref().expect("fresh socket dispatches");
        assert_eq!(error.code, DAEMON_CONTEXT_PARAMS_INVALID_CODE);

        handle.shutdown().expect("shutdown");
    }

    /// bd-3ik2d + bd-14dmn: two concurrent `start_server` calls on the
    /// same path must never leave the canonical path in a corrupt state
    /// or split-brain two live daemons. The endpoint lease covers publication
    /// and the complete server lifetime, so the follower refuses immediately
    /// with `AlreadyRunning`, even before the first server begins accepting.
    #[test]
    fn start_server_concurrent_binds_no_toctou() {
        use std::os::unix::fs::FileTypeExt;
        use std::sync::Barrier;

        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-race.sock");

        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let path = socket_path.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    start_server(&path)
                })
            })
            .collect();

        let results: Vec<_> = threads
            .into_iter()
            .map(|t| t.join().expect("bind thread must not panic"))
            .collect();

        // Exactly one daemon owns the canonical socket. The follower
        // must not replace it and create a split-brain listener.
        let ok_count = results.iter().filter(|r| r.is_ok()).count();
        let already_running_count = results
            .iter()
            .filter(|result| matches!(result, Err(DaemonStartError::AlreadyRunning { .. })))
            .count();
        assert_eq!(ok_count, 1, "exactly one concurrent daemon start must win");
        assert_eq!(
            already_running_count, 1,
            "exactly one concurrent daemon start must refuse the live winner",
        );

        // The canonical path always resolves to a live 0o600 socket —
        // never absent, never a regular file, never world-open.
        let metadata = fs::symlink_metadata(&socket_path).expect("canonical path must exist");
        assert!(
            metadata.file_type().is_socket(),
            "canonical path must be a socket after a concurrent-bind race",
        );
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "canonical socket must be 0o600 after a concurrent-bind race",
        );

        let mut handle = results
            .into_iter()
            .find_map(Result::ok)
            .expect("one daemon start must succeed");
        handle.shutdown().expect("shutdown winning daemon");
    }

    #[test]
    fn daemon_accept_wakeup_before_poll_is_not_lost() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("early-wakeup.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind real listener");
        let (listener, wakeup) = DaemonListener::new(listener).expect("wakeable listener");
        // Close before the thread even starts: the notification must remain
        // visible without requiring an already-blocked poll or client traffic.
        drop(wakeup);
        let (done_tx, done_rx) = mpsc::channel();
        let runner = thread::spawn(move || {
            done_tx
                .send(listener.accept().is_none())
                .expect("report listener shutdown");
        });
        let result = done_rx.recv_timeout(Duration::from_secs(5));
        if result.is_err() {
            // Unblock a regressed implementation without accepting its late
            // response as success or leaving an owned fixture thread alive.
            let _rescue = UnixStream::connect(&socket_path);
        }
        runner.join().expect("listener worker must exit");
        assert!(result.expect("early shutdown must wake accept"));
    }

    #[test]
    fn daemon_shutdown_refuses_queued_request_when_control_is_already_ready() {
        use std::io::Write;

        let temp = private_tempdir();
        let socket_path = temp.path().join("queued-shutdown.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind real listener");
        let (listener, wakeup) = DaemonListener::new(listener).expect("wakeable listener");
        let mut client = UnixStream::connect(&socket_path).expect("queue real connection");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("bound response read");
        client
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("bound request write");
        let request = DaemonRequest::new(
            "queued-before-shutdown",
            TEST_AGENT_ID,
            METHOD_CAPABILITIES,
            serde_json::json!({}),
        );
        let body = serde_json::to_vec(&request).expect("encode real request");
        client
            .write_all(
                &u32::try_from(body.len())
                    .expect("small request")
                    .to_be_bytes(),
            )
            .expect("write request length");
        client.write_all(&body).expect("write request body");

        // Both descriptors are ready before polling starts. This fixes the
        // interleaving deterministically without waiting for scheduler timing.
        let shutdown = Arc::new(AtomicBool::new(true));
        let pool = InflightPool::new(1);
        drop(wakeup);
        run_accept_loop(
            listener,
            socket_path,
            shutdown,
            Arc::clone(&pool),
            Arc::new(DaemonDispatchPolicy::default()),
        );

        let response = read_framed_daemon_response(&mut client);
        assert_eq!(response.schema, super::super::DAEMON_RESPONSE_SCHEMA_V1);
        assert_eq!(response.request_id, "<shutdown>");
        assert_eq!(response.agent_id, "<unknown>");
        assert!(
            response.result.is_none(),
            "shutdown must not dispatch the request"
        );
        assert_eq!(
            response.error.as_ref().expect("structured refusal").code,
            crate::daemon::DAEMON_SHUTTING_DOWN_CODE
        );
        assert!(
            response
                .degraded_codes
                .contains(&crate::daemon::DAEMON_SHUTTING_DOWN_CODE.to_owned())
        );
        assert!(pool.wait_until_idle(Duration::ZERO));
    }

    #[test]
    fn daemon_shutdown_survives_missing_or_replaced_public_socket_path() {
        for replace_with_file in [false, true] {
            let temp = private_tempdir();
            let socket_path = temp.path().join("public.sock");
            let retained_path = temp.path().join("retained.sock");
            let mut handle = start_server(&socket_path).expect("real server starts");
            let request = DaemonRequest::new(
                "before-path-change",
                TEST_AGENT_ID,
                METHOD_CAPABILITIES,
                serde_json::json!({}),
            );
            let response =
                client_round_trip(&socket_path, &request).expect("real RPC before rename");
            assert!(response.error.is_none());
            assert_eq!(response.request_id, "before-path-change");
            let capabilities = response.result.expect("real capabilities response");
            assert_eq!(capabilities["protocol"], "ee.daemon");
            assert!(
                capabilities["methods"]
                    .as_array()
                    .expect("advertised method list")
                    .iter()
                    .any(|method| method.as_str() == Some(METHOD_CAPABILITIES))
            );
            // Remove the public name by rename, preserving the original
            // socket artifact for inspection and failure-only worker rescue.
            fs::rename(&socket_path, &retained_path)
                .expect("retain original socket under another name");
            assert!(!socket_path.exists());
            if replace_with_file {
                fs::write(&socket_path, b"operator data").expect("plant replacement regular file");
            }
            let (done_tx, done_rx) = mpsc::channel();
            let runner = thread::spawn(move || {
                done_tx
                    .send(handle.shutdown())
                    .expect("report real server shutdown");
            });
            let result = done_rx.recv_timeout(Duration::from_secs(5));
            if result.is_err() {
                // The former pathname-based wake deadlocked here. Connecting
                // through the retained name releases that old accept without
                // changing the original timeout result into a passing test.
                let _rescue = UnixStream::connect(&retained_path);
            }
            runner.join().expect("real server owner exits");
            let shutdown = result.expect("shutdown cannot depend on the public socket pathname");
            if replace_with_file {
                assert_eq!(
                    shutdown
                        .expect_err("replacement file must be refused")
                        .kind(),
                    io::ErrorKind::InvalidInput
                );
                assert_eq!(
                    fs::read(&socket_path).expect("replacement survives"),
                    b"operator data"
                );
            } else {
                shutdown.expect("missing pathname is already unlinked");
                assert!(!socket_path.exists());
            }
            assert!(
                retained_path.exists(),
                "shutdown must not chase renamed artifacts"
            );
        }
    }

    #[test]
    fn daemon_shutdown_preserves_replacement_live_socket() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("public.sock");
        let retained_path = temp.path().join("retained.sock");
        let mut handle = start_server(&socket_path).expect("original server starts");
        let original_identity = socket_fixture_identity(&socket_path);
        fs::rename(&socket_path, &retained_path).expect("retain original socket");
        let replacement = UnixListener::bind(&socket_path).expect("bind replacement listener");
        let replacement_identity = socket_fixture_identity(&socket_path);
        assert_ne!(original_identity, replacement_identity);

        let error = handle
            .shutdown()
            .expect_err("shutdown must refuse a replacement socket, even for the same UID");
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        drop(handle);
        assert_eq!(socket_fixture_identity(&socket_path), replacement_identity);
        assert_eq!(socket_fixture_identity(&retained_path), original_identity);
        let _client = UnixStream::connect(&socket_path).expect("replacement still accepts");
        let _accepted = accept_pending_connection(&replacement);
    }

    #[test]
    fn daemon_endpoint_lease_survives_missing_path_until_shutdown() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("leased.sock");
        let retained_path = temp.path().join("retained.sock");
        let mut handle = start_server(&socket_path).expect("original server starts");
        fs::rename(&socket_path, &retained_path).expect("retain original socket");
        assert!(matches!(
            start_server(&socket_path),
            Err(DaemonStartError::AlreadyRunning { .. })
        ));
        assert!(!socket_path.exists(), "a second daemon must not publish");

        handle
            .shutdown()
            .expect("drained server releases endpoint lease");
        let mut replacement = start_server(&socket_path).expect("restart after complete shutdown");
        let request = DaemonRequest::new(
            "after-endpoint-lease",
            TEST_AGENT_ID,
            METHOD_CAPABILITIES,
            serde_json::json!({}),
        );
        assert!(
            client_round_trip(&socket_path, &request)
                .expect("restarted daemon responds")
                .error
                .is_none()
        );
        replacement.shutdown().expect("replacement shutdown");
    }

    #[test]
    fn daemon_endpoint_lease_is_retained_across_worker_drain_timeout() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("draining.sock");
        let mut handle = start_server(&socket_path).expect("server starts");
        let permit = handle.pool.try_acquire().expect("hold a worker obligation");
        let error = handle
            .shutdown_with_worker_drain_timeout(Duration::from_millis(10))
            .expect_err("unfinished worker prevents a completed shutdown");
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(!socket_path.exists());
        assert!(matches!(
            start_server(&socket_path),
            Err(DaemonStartError::AlreadyRunning { .. })
        ));

        drop(permit);
        handle
            .shutdown()
            .expect("retry drains worker and releases lease");
        let mut replacement = start_server(&socket_path).expect("restart only after drain");
        replacement.shutdown().expect("replacement shutdown");
    }

    #[test]
    fn socket_broker_held_startup_lock_refuses_without_waiting() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("starting.sock");
        let broker = SocketBroker::new(socket_path.clone());
        let held_lock = broker.acquire_publish_lock().expect("hold startup lease");
        let path = socket_path.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let attempt = thread::spawn(move || {
            let _ = done_tx.send(start_server(&path));
        });
        let observed = done_rx.recv_timeout(Duration::from_secs(1));
        // Rescue the former blocking flock before asserting, so regression
        // failure cannot leave a permanently blocked test thread.
        drop(held_lock);
        attempt.join().expect("startup attempt exits");
        assert!(matches!(
            observed.expect("a held lease must produce a bounded refusal"),
            Err(DaemonStartError::AlreadyRunning { .. })
        ));
        assert!(!socket_path.exists(), "refused startup creates no socket");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn socket_broker_full_unmanaged_backlog_times_out_without_replacement() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("backlogged.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind unmanaged listener");
        rustix::net::listen(&listener, 1).expect("set bounded accept backlog");
        let identity = socket_fixture_identity(&socket_path);
        let address = rustix::net::SocketAddrUnix::new(&socket_path).expect("socket address");
        let mut queued = Vec::new();
        let mut full = false;
        for _ in 0..16 {
            let stream = nonblocking_client_socket().expect("nonblocking connection");
            match rustix::net::connect(&stream, &address) {
                Ok(()) => queued.push(stream),
                Err(rustix::io::Errno::AGAIN) => {
                    full = true;
                    break;
                }
                Err(error) => panic!("unexpected backlog admission: {error}"),
            }
        }
        assert!(full && !queued.is_empty(), "real accept queue must be full");
        let (release_tx, release_rx) = mpsc::channel();
        let rescue = thread::spawn(move || {
            let _ = release_rx.recv_timeout(Duration::from_secs(2));
            listener.set_nonblocking(true).expect("nonblocking accept");
            while let Ok((connection, _)) = listener.accept() {
                drop(connection);
            }
        });
        let started = Instant::now();
        let result = SocketBroker::new(socket_path.clone()).publish_listener();
        let elapsed = started.elapsed();
        let _ = release_tx.send(());
        rescue.join().expect("backlog rescue exits");
        assert!(
            matches!(result, Err(DaemonStartError::Bind { source, .. }) if source.kind() == io::ErrorKind::TimedOut),
            "a full unmanaged queue is not proof of a stale daemon"
        );
        assert!(elapsed < Duration::from_secs(1), "probe took {elapsed:?}");
        assert_eq!(socket_fixture_identity(&socket_path), identity);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn socket_broker_permission_denied_probe_preserves_existing_socket() {
        if current_euid() == 0 {
            eprintln!("permission-denied socket probe requires an unprivileged test process");
            return;
        }
        let temp = private_tempdir();
        let socket_path = temp.path().join("inaccessible.sock");
        let _listener = UnixListener::bind(&socket_path).expect("bind inaccessible listener");
        let identity = socket_fixture_identity(&socket_path);
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o000))
            .expect("deny socket connections");
        let result = SocketBroker::new(socket_path.clone()).publish_listener();
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
            .expect("restore fixture permissions");
        assert!(
            matches!(result, Err(DaemonStartError::Bind { source, .. }) if source.kind() == io::ErrorKind::PermissionDenied),
            "permission failure must not authorize replacing a socket"
        );
        assert_eq!(socket_fixture_identity(&socket_path), identity);
    }

    #[test]
    fn socket_broker_missing_probe_is_not_proof_of_staleness() {
        let temp = private_tempdir();
        let broker = SocketBroker::new(temp.path().join("disappeared.sock"));
        assert!(matches!(
            broker.refuse_live_existing_socket(),
            Err(DaemonStartError::Bind { source, .. }) if source.kind() == io::ErrorKind::NotFound
        ));
    }

    /// bd-2z3e8: shutdown cleanup must never turn a swapped daemon
    /// socket path into an arbitrary-file unlink.
    #[test]
    fn guarded_socket_unlink_refuses_regular_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("not-a-daemon-socket");
        fs::write(&path, b"operator data").expect("write regular file");

        let error = SocketBroker::new(path.clone())
            .remove_owned_socket_file(socket_fixture_identity(&path))
            .expect_err("regular file must be refused");

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(
            path.exists(),
            "regular file must remain on disk after refused daemon cleanup"
        );
    }

    #[test]
    fn guarded_socket_unlink_removes_owned_socket_and_tolerates_absent_path() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("owned.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind test socket");
        let identity = socket_fixture_identity(&socket_path);
        drop(listener);

        SocketBroker::new(socket_path.clone())
            .remove_owned_socket_file(identity)
            .expect("owned socket cleanup must succeed");
        assert!(
            !socket_path.exists(),
            "owned socket file must be removed by guarded cleanup"
        );

        SocketBroker::new(socket_path.clone())
            .remove_owned_socket_file(identity)
            .expect("absent path is already clean");
    }

    // ------------------------------------------------------------------
    // bd-2yg7d.3: adversarial SocketBroker lifecycle fixtures (ADR 0090).
    // These pin the broker's fail-closed publish/cleanup invariants
    // directly at the SocketBroker API so a refactor cannot silently
    // reopen a prior P0/P1 class without a named test failing.
    // ------------------------------------------------------------------

    /// Sample the canonical socket path in a tight loop until `stop`
    /// flips, recording every observation that violates the ADR 0090
    /// publish invariant: once the canonical path exists it must be a
    /// socket with mode 0o600. The chmod runs on the temp path BEFORE
    /// the atomic `rename(2)`, so correct code can never expose an
    /// insecure intermediate state at the canonical name — any recorded
    /// violation means the temp-bind + chmod + rename mechanism
    /// regressed. `allow_missing` covers fresh publishes where the
    /// canonical path legitimately does not exist until the rename
    /// lands; stale replacement must never let the path go missing.
    fn spawn_canonical_path_invariant_watcher(
        path: PathBuf,
        allow_missing: bool,
        stop: Arc<AtomicBool>,
    ) -> (
        JoinHandle<(u64, Vec<String>)>,
        Arc<std::sync::atomic::AtomicU64>,
    ) {
        use std::os::unix::fs::FileTypeExt;

        let observed_samples = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let watcher_samples = Arc::clone(&observed_samples);
        let watcher = thread::spawn(move || {
            let mut samples = 0_u64;
            let mut violations = Vec::new();
            while !stop.load(Ordering::Acquire) {
                samples += 1;
                let observed = match fs::symlink_metadata(&path) {
                    Ok(metadata) => {
                        if metadata.file_type().is_socket() {
                            let mode = metadata.permissions().mode() & 0o777;
                            (mode != 0o600).then(|| {
                                format!(
                                    "sample {samples}: canonical socket observed with mode 0o{mode:o}"
                                )
                            })
                        } else {
                            Some(format!(
                                "sample {samples}: canonical path exists as a non-socket"
                            ))
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (!allow_missing)
                        .then(|| format!("sample {samples}: canonical path observed missing")),
                    Err(error) => Some(format!("sample {samples}: stat failed: {error}")),
                };
                if let Some(violation) = observed
                    && violations.len() < 16
                {
                    violations.push(violation);
                }
                watcher_samples.store(samples, Ordering::Release);
                thread::yield_now();
            }
            (samples, violations)
        });
        (watcher, observed_samples)
    }

    fn wait_for_canonical_path_watcher_sample(
        observed_samples: &std::sync::atomic::AtomicU64,
        previous_samples: u64,
    ) -> u64 {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let samples = observed_samples.load(Ordering::Acquire);
            if samples > previous_samples {
                return samples;
            }
            assert!(
                Instant::now() < deadline,
                "canonical-path watcher must make bounded observation progress",
            );
            thread::yield_now();
        }
    }

    /// Accept the single pending connection on `listener` without
    /// risking an unbounded blocking `accept()` if the publish
    /// mechanism regressed. UDS `connect(2)` only succeeds once the
    /// connection is queued on the listener, so the bounded retry is a
    /// formality — `WouldBlock` persisting for the full deadline means
    /// the canonical path no longer routes to this listener.
    fn accept_pending_connection(listener: &UnixListener) -> UnixStream {
        listener
            .set_nonblocking(true)
            .expect("listener nonblocking");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok((stream, _)) => return stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "the published listener must receive the connection made against the \
                         canonical socket path (ADR 0090: the atomic rename must publish THIS \
                         listener, not leave a different socket at the canonical name)",
                    );
                    thread::yield_now();
                }
                Err(error) => panic!("accept on published listener failed: {error}"),
            }
        }
    }

    /// bd-2yg7d.3 (ADR 0090: never publish in a shared parent). The
    /// broker must refuse every parent mode that grants group or other
    /// access — including a /tmp-style 0o1777 sticky directory — and
    /// the refusal must fire BEFORE the lock file or temp socket is
    /// created, so the hostile directory never receives an ee artifact
    /// another uid could tamper with.
    #[test]
    fn socket_broker_publish_refuses_shared_parent_without_artifacts() {
        for mode in [0o777_u32, 0o1777, 0o770, 0o707, 0o750] {
            let temp = tempfile::tempdir().expect("tempdir");
            let parent = temp.path().join("shared-parent");
            fs::create_dir(&parent).expect("create shared parent");
            fs::set_permissions(&parent, fs::Permissions::from_mode(mode))
                .expect("loosen parent mode");

            let broker = SocketBroker::new(parent.join("ee-daemon.sock"));
            let error = broker.publish_listener().expect_err(
                "SocketBroker must refuse to publish into a group/other-accessible parent \
                 (ADR 0090 invariant: never publish in a shared parent)",
            );
            match error {
                DaemonStartError::InsecureSocketParent { path, reason } => {
                    assert_eq!(
                        path, parent,
                        "insecure-parent refusal must name the offending parent directory",
                    );
                    assert!(
                        reason.contains("group or other access"),
                        "refusal reason for parent mode 0o{mode:o} must name the group/other \
                         access grant; got {reason}",
                    );
                }
                other => panic!(
                    "parent mode 0o{mode:o} must be refused as InsecureSocketParent (ADR 0090: \
                     never publish in a shared parent); got {other:?}"
                ),
            }

            let leftovers: Vec<PathBuf> = fs::read_dir(&parent)
                .expect("read refused parent")
                .map(|entry| entry.expect("dir entry").path())
                .collect();
            assert!(
                leftovers.is_empty(),
                "refusing an insecure parent (mode 0o{mode:o}) must not leave lock/temp \
                 artifacts inside it; found {leftovers:?}",
            );
        }
    }

    #[test]
    fn socket_broker_publish_refuses_nonsticky_writable_ancestor() {
        let temp = private_tempdir();
        let shared_ancestor = temp.path().join("shared-ancestor");
        let private_parent = shared_ancestor.join("private-child");
        fs::create_dir_all(&private_parent).expect("create nested socket parent");
        fs::set_permissions(&shared_ancestor, fs::Permissions::from_mode(0o777))
            .expect("make ancestor replaceable by another uid");
        fs::set_permissions(&private_parent, fs::Permissions::from_mode(0o700))
            .expect("keep immediate parent private");

        let socket_path = private_parent.join("ee-daemon.sock");
        let error = SocketBroker::new(socket_path.clone())
            .publish_listener()
            .expect_err("a private leaf under a replaceable ancestor must be refused");
        match error {
            DaemonStartError::InsecureSocketParent { path, reason } => {
                assert_eq!(path, shared_ancestor);
                assert!(
                    reason.contains("non-owner rename without sticky protection"),
                    "ancestor refusal must explain the rename risk; got {reason}",
                );
            }
            other => panic!("writable ancestor must be an insecure-parent error; got {other:?}"),
        }
        assert!(
            !socket_path.exists(),
            "ancestor refusal must happen before the canonical socket is created",
        );
        assert!(
            !private_parent.join("ee-daemon.sock.start.lock").exists(),
            "ancestor refusal must happen before the publish lock is created",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: never overwrite a non-socket path). A
    /// regular file or directory squatting the canonical socket path
    /// must be refused as `SocketPathOccupied` and left untouched —
    /// publish must never repossess a path the operator pointed at
    /// real data.
    #[test]
    fn socket_broker_publish_refuses_non_socket_canonical_path() {
        // Regular file at the canonical path.
        {
            let temp = private_tempdir();
            let socket_path = temp.path().join("ee-daemon-occupied.sock");
            fs::write(&socket_path, b"operator data").expect("write squatting file");

            let error = SocketBroker::new(socket_path.clone())
                .publish_listener()
                .expect_err(
                    "a regular file at the canonical path must refuse publish (ADR 0090: never \
                     overwrite a non-socket path)",
                );
            match error {
                DaemonStartError::SocketPathOccupied { path } => assert_eq!(
                    path, socket_path,
                    "regular-file refusal must name the canonical path",
                ),
                other => panic!(
                    "a regular file at the canonical path must be SocketPathOccupied (ADR 0090: \
                     never overwrite a non-socket path); got {other:?}"
                ),
            }
            assert_eq!(
                fs::read(&socket_path).expect("squatting file must survive"),
                b"operator data",
                "refused publish must leave the squatting regular file byte-identical",
            );
        }

        // Directory at the canonical path.
        {
            let temp = private_tempdir();
            let socket_path = temp.path().join("ee-daemon-occupied-dir.sock");
            fs::create_dir(&socket_path).expect("create squatting directory");

            let error = SocketBroker::new(socket_path.clone())
                .publish_listener()
                .expect_err(
                    "a directory at the canonical path must refuse publish (ADR 0090: never \
                     overwrite a non-socket path)",
                );
            match error {
                DaemonStartError::SocketPathOccupied { path } => assert_eq!(
                    path, socket_path,
                    "directory refusal must name the canonical path",
                ),
                other => panic!(
                    "a directory at the canonical path must be SocketPathOccupied (ADR 0090: \
                     never overwrite a non-socket path); got {other:?}"
                ),
            }
            assert!(
                socket_path.is_dir(),
                "refused publish must leave the squatting directory in place",
            );
        }
    }

    /// bd-2yg7d.3 (ADR 0090: never overwrite a non-socket path). The
    /// occupancy check must classify the canonical path with
    /// `symlink_metadata` — the link itself, never its target — so a
    /// planted symlink cannot launder a "this is my stale socket"
    /// belief through whatever it points at.
    #[test]
    fn socket_broker_publish_refuses_symlink_at_canonical_path() {
        let temp = private_tempdir();
        let target = temp.path().join("symlink-target");
        fs::write(&target, b"victim bytes").expect("write symlink target");
        let socket_path = temp.path().join("ee-daemon-link.sock");
        std::os::unix::fs::symlink(&target, &socket_path).expect("plant symlink at canonical path");

        let error = SocketBroker::new(socket_path.clone())
            .publish_listener()
            .expect_err(
                "a symlink at the canonical path must refuse publish without following it \
                 (ADR 0090: never overwrite a non-socket path)",
            );
        assert!(
            matches!(error, DaemonStartError::SocketPathOccupied { .. }),
            "symlink refusal must be SocketPathOccupied (classified via symlink_metadata, never \
             the target); got {error:?}",
        );
        assert!(
            fs::symlink_metadata(&socket_path)
                .expect("symlink must survive refused publish")
                .file_type()
                .is_symlink(),
            "the planted symlink must remain at the canonical path after refusal",
        );
        assert_eq!(
            fs::read(&target).expect("symlink target must survive"),
            b"victim bytes",
            "refused publish must not write through or replace the symlink target",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: stale socket replacement is temp-bind +
    /// atomic rename). Publishing over a dead socket left by a crashed
    /// daemon must succeed, must route the canonical path to the NEW
    /// listener, must consume the temp-bind artifact, and — because the
    /// replacement is a single `rename(2)` — must never expose a window
    /// where the canonical path is missing, a non-socket, or
    /// group/other-accessible.
    #[test]
    fn socket_broker_replaces_stale_socket_with_no_observable_gap() {
        use std::os::unix::fs::FileTypeExt;

        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-stale-gap.sock");
        {
            let stale = UnixListener::bind(&socket_path).expect("stale bind");
            // Pin the stale socket to 0o600 so every watcher sample has
            // exactly one expectation: an existing 0o600 socket, before,
            // during, and after the replacement.
            fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
                .expect("chmod stale socket");
            drop(stale);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let (watcher, observed_samples) =
            spawn_canonical_path_invariant_watcher(socket_path.clone(), false, Arc::clone(&stop));
        wait_for_canonical_path_watcher_sample(&observed_samples, 0);

        let broker = SocketBroker::new(socket_path.clone());
        let (listener, _identity, _publish_lock) = broker.publish_listener().expect(
            "publish over a dead stale socket must succeed via temp-bind + atomic rename \
             (ADR 0090 stale replacement)",
        );
        let after_publish = observed_samples.load(Ordering::Acquire);
        wait_for_canonical_path_watcher_sample(&observed_samples, after_publish);

        stop.store(true, Ordering::Release);
        let (samples, violations) = watcher.join().expect("watcher thread must not panic");
        assert!(
            samples > 0,
            "watcher must observe the canonical path at least once"
        );
        assert!(
            violations.is_empty(),
            "stale replacement must be atomic: no sample may show the canonical path missing, \
             non-socket, or insecure (ADR 0090 temp-bind + rename); observed {violations:?}",
        );

        // The canonical path must now route to the fresh listener; the
        // stale socket was dead, so a successful connect + accept proves
        // the rename published THIS listener.
        let _client = UnixStream::connect(&socket_path)
            .expect("replaced canonical socket must accept connections");
        let _server_side = accept_pending_connection(&listener);

        let metadata = fs::symlink_metadata(&socket_path).expect("published socket metadata");
        assert!(
            metadata.file_type().is_socket(),
            "canonical path must be a socket after stale replacement",
        );
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "replaced socket must be mode 0o600 (chmod-on-temp survives the rename; ADR 0090)",
        );

        let residue: Vec<String> = fs::read_dir(temp.path())
            .expect("read socket parent")
            .map(|entry| {
                entry
                    .expect("dir entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(
            residue.is_empty(),
            "the temp-bind artifact must be consumed by the atomic rename, leaving no residue \
             next to the canonical socket (ADR 0090); found {residue:?}",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: chmod-before-publish). On a fresh path the
    /// socket must already carry mode 0o600 by the time the canonical
    /// name exists at all: `UnixListener::bind` honours the umask
    /// (typically yielding 0o755), so a refactor that renamed first and
    /// chmodded second would expose a world-connectable socket at the
    /// canonical path. The watcher pins that no sample ever sees the
    /// canonical path as anything but absent or a 0o600 socket; the
    /// fixture lives in a fresh private tempdir, never global /tmp.
    #[test]
    fn socket_broker_fresh_publish_chmods_socket_before_canonical_publish() {
        use std::os::unix::fs::FileTypeExt;

        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-fresh-chmod.sock");

        let stop = Arc::new(AtomicBool::new(false));
        let (watcher, observed_samples) =
            spawn_canonical_path_invariant_watcher(socket_path.clone(), true, Arc::clone(&stop));
        wait_for_canonical_path_watcher_sample(&observed_samples, 0);

        let broker = SocketBroker::new(socket_path.clone());
        let (listener, _identity, _publish_lock) = broker
            .publish_listener()
            .expect("fresh publish in a private parent must succeed");
        let after_publish = observed_samples.load(Ordering::Acquire);
        wait_for_canonical_path_watcher_sample(&observed_samples, after_publish);

        // The instant publish_listener returns, the canonical path is
        // connectable — so it must ALREADY be 0o600.
        let metadata = fs::symlink_metadata(&socket_path).expect("published socket metadata");
        assert!(
            metadata.file_type().is_socket(),
            "canonical path must be a socket once published",
        );
        assert_eq!(
            metadata.permissions().mode() & 0o777,
            0o600,
            "the socket must receive mode 0o600 BEFORE it becomes connectable at the canonical \
             path (ADR 0090 chmod-before-publish; bd-3j0td)",
        );
        let _client = UnixStream::connect(&socket_path)
            .expect("published socket must be connectable by the owning uid");
        let _server_side = accept_pending_connection(&listener);

        stop.store(true, Ordering::Release);
        let (samples, violations) = watcher.join().expect("watcher thread must not panic");
        assert!(
            samples > 0,
            "watcher must sample the canonical path at least once"
        );
        assert!(
            violations.is_empty(),
            "during fresh publish the canonical path may only ever be observed absent or as a \
             0o600 socket — the chmod must precede the atomic rename (ADR 0090 \
             chmod-before-publish); observed {violations:?}",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: temp-bind + atomic rename mechanism). The
    /// per-attempt temp path must live in the SAME parent directory as
    /// the canonical socket (same-directory `rename(2)` is what makes
    /// the publish atomic — a cross-directory temp could land on a
    /// different filesystem and would inherit a different privacy
    /// boundary), must extend the canonical file name, must embed the
    /// a valid UUID v7, and must be unique per attempt so concurrent and
    /// post-crash publishes never collide.
    #[test]
    fn socket_broker_temp_bind_path_is_parent_local_and_unique() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-temp-name.sock");
        let broker = SocketBroker::new(socket_path.clone());

        let first = broker.temp_bind_path();
        let second = broker.temp_bind_path();

        assert_ne!(
            first, second,
            "temp bind paths must be unique per attempt so concurrent publishes never collide \
             and each rename is a clean atomic publish (ADR 0090)",
        );
        for tmp_path in [&first, &second] {
            assert_eq!(
                tmp_path.parent(),
                socket_path.parent(),
                "temp bind path must stay inside the validated private parent of the canonical \
                 socket so the rename(2) publish is same-directory atomic (ADR 0090)",
            );
            let name = tmp_path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("temp bind file name must be valid UTF-8 in this fixture");
            assert!(
                name.starts_with("ee-daemon-temp-name.sock.tmp."),
                "temp bind name must extend the canonical socket name with a .tmp. suffix; \
                 got {name}",
            );
            let uuid_suffix = name
                .strip_prefix("ee-daemon-temp-name.sock.tmp.")
                .expect("prefix was checked above");
            let parsed = uuid::Uuid::parse_str(uuid_suffix)
                .expect("temp bind suffix must be a syntactically valid UUID");
            assert_eq!(
                parsed.get_version_num(),
                7,
                "temp bind suffix must be UUID v7 for time-ordered uniqueness; got {name}",
            );
        }
    }

    #[test]
    fn socket_broker_temp_collision_never_unlinks_planted_regular_file() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon.sock");
        let broker = SocketBroker::new(socket_path);
        let planted_path = broker.temp_bind_path();
        fs::write(&planted_path, b"operator bytes").expect("plant temp-path regular file");

        broker
            .bind_secured_temp_listener_at(&planted_path)
            .expect_err("bind must refuse a pre-existing temp path");
        assert_eq!(
            fs::read(&planted_path).expect("planted path must remain readable"),
            b"operator bytes",
            "temp collision handling must not unlink or overwrite a non-socket path",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: publish-lock path properties). The publish
    /// lock must be derived as `<socket>.start.lock` inside the same
    /// validated-private parent — a lock outside the 0o700 boundary
    /// could be squatted or flocked by another uid to wedge or race
    /// daemon starts — and the lock file itself must be a regular file
    /// with no group/other access, owned by the publishing euid.
    #[test]
    fn socket_broker_publish_lock_is_owner_only_sibling_file() {
        use std::os::unix::fs::MetadataExt;

        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-lock-props.sock");
        let broker = SocketBroker::new(socket_path.clone());

        let lock_path = broker.socket_publish_lock_path();
        assert_eq!(
            lock_path.parent(),
            socket_path.parent(),
            "publish lock must live inside the same validated private parent as the canonical \
             socket (ADR 0090 publish-lock properties)",
        );
        assert_eq!(
            lock_path.file_name().and_then(|name| name.to_str()),
            Some("ee-daemon-lock-props.sock.start.lock"),
            "publish lock name must be '<socket file name>.start.lock'",
        );

        let (_listener, _identity, publish_lock) = broker
            .publish_listener()
            .expect("publish in a private parent must succeed");
        let metadata = fs::symlink_metadata(&lock_path)
            .expect("publish lock file must exist after a successful publish");
        assert!(
            metadata.file_type().is_file(),
            "publish lock must be a regular file (O_NOFOLLOW open), not a socket/symlink/dir",
        );
        let mode = metadata.permissions().mode() & 0o777;
        assert_eq!(
            mode & 0o077,
            0,
            "publish lock mode 0o{mode:o} must grant no group/other access (created 0o600; \
             ADR 0090 publish-lock properties)",
        );
        assert_eq!(
            metadata.uid(),
            current_euid(),
            "publish lock must be owned by the publishing euid",
        );
        drop(publish_lock);
    }

    /// bd-2yg7d.3 (ADR 0090: publish-lock path properties). The lock
    /// file opens with `O_NOFOLLOW`: a symlink planted at the derived
    /// lock path must abort the publish (no socket appears) and must
    /// not open, create, or truncate whatever the link points at.
    #[test]
    fn socket_broker_publish_refuses_symlinked_lock_path() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-lock-link.sock");
        let broker = SocketBroker::new(socket_path.clone());

        let target = temp.path().join("lock-symlink-target");
        fs::write(&target, b"victim bytes").expect("write lock symlink target");
        std::os::unix::fs::symlink(&target, broker.socket_publish_lock_path())
            .expect("plant symlink at the publish-lock path");

        let error = broker.publish_listener().expect_err(
            "a symlinked publish-lock path must abort the publish (O_NOFOLLOW; ADR 0090 \
             publish-lock properties)",
        );
        assert!(
            matches!(error, DaemonStartError::Bind { .. }),
            "symlinked-lock refusal surfaces as the Bind error wrapping the O_NOFOLLOW open \
             failure; got {error:?}",
        );
        assert_eq!(
            fs::read(&target).expect("lock symlink target must survive"),
            b"victim bytes",
            "the publish-lock open must not write through the planted symlink",
        );
        assert!(
            !socket_path.exists(),
            "no socket may be published when the publish lock cannot be acquired safely",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: never delete a non-socket during cleanup).
    /// A directory at the daemon socket path must be refused by
    /// `remove_owned_socket_file` and left on disk, exactly like the
    /// regular-file case pinned above.
    #[test]
    fn guarded_socket_unlink_refuses_directory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("daemon-sock-dir");
        fs::create_dir(&path).expect("create directory at socket path");

        let error = SocketBroker::new(path.clone())
            .remove_owned_socket_file(socket_fixture_identity(&path))
            .expect_err(
                "cleanup must refuse a directory at the socket path (ADR 0090: never delete a \
                 non-socket during cleanup)",
            );
        assert_eq!(
            error.kind(),
            io::ErrorKind::InvalidInput,
            "non-socket cleanup refusal must be InvalidInput naming the path; got {error}",
        );
        assert!(
            path.is_dir(),
            "the directory must remain on disk after refused cleanup",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: never delete a non-socket during cleanup).
    /// Cleanup classifies via `symlink_metadata`: a symlink pointing at
    /// a REAL socket is still a symlink, and removing it — or worse,
    /// following it — would let a planted link turn shutdown into an
    /// arbitrary unlink. Both the link and the socket behind it must
    /// survive.
    #[test]
    fn guarded_socket_unlink_refuses_symlink_to_socket() {
        use std::os::unix::fs::FileTypeExt;

        let temp = private_tempdir();
        let real_socket = temp.path().join("real-daemon.sock");
        let _listener = UnixListener::bind(&real_socket).expect("bind real socket");
        let link = temp.path().join("link-to-daemon.sock");
        std::os::unix::fs::symlink(&real_socket, &link).expect("plant symlink to socket");

        let error = SocketBroker::new(link.clone())
            .remove_owned_socket_file(socket_fixture_identity(&real_socket))
            .expect_err(
                "cleanup must refuse a symlink even when it points at a real socket (ADR 0090: \
                 never delete a non-socket during cleanup)",
            );
        assert_eq!(
            error.kind(),
            io::ErrorKind::InvalidInput,
            "symlink cleanup refusal must be InvalidInput; got {error}",
        );
        assert!(
            fs::symlink_metadata(&link)
                .expect("symlink must survive refused cleanup")
                .file_type()
                .is_symlink(),
            "the planted symlink must remain after refused cleanup",
        );
        assert!(
            fs::symlink_metadata(&real_socket)
                .expect("real socket must survive refused cleanup")
                .file_type()
                .is_socket(),
            "the socket behind the planted symlink must remain after refused cleanup",
        );
    }

    /// bd-2yg7d.3 (ADR 0090: never delete an other-owned file during
    /// cleanup). Creating a socket owned by a foreign uid requires
    /// euid 0, so this pin only exercises on a root runner (e.g. a
    /// container CI job) and skips gracefully elsewhere — mirroring how
    /// platform-gated coverage in this module degrades rather than
    /// asserting vacuously.
    #[test]
    fn guarded_socket_unlink_refuses_other_uid_socket_when_root() {
        if current_euid() != 0 {
            eprintln!(
                "skipping guarded_socket_unlink_refuses_other_uid_socket_when_root: \
                 chown to a foreign uid requires euid 0"
            );
            return;
        }

        let temp = private_tempdir();
        let socket_path = temp.path().join("foreign-owned.sock");
        let listener = UnixListener::bind(&socket_path).expect("bind fixture socket");
        drop(listener);
        // uid 1 ("daemon" on Linux and macOS) is a stable foreign uid.
        std::os::unix::fs::chown(&socket_path, Some(1), None)
            .expect("chown fixture socket to a foreign uid");

        let error = SocketBroker::new(socket_path.clone())
            .remove_owned_socket_file(socket_fixture_identity(&socket_path))
            .expect_err(
                "cleanup must refuse a socket owned by another uid (ADR 0090: never delete an \
                 other-owned file during cleanup)",
            );
        assert_eq!(
            error.kind(),
            io::ErrorKind::PermissionDenied,
            "other-uid cleanup refusal must be PermissionDenied; got {error}",
        );
        assert!(
            error.to_string().contains("owned by uid"),
            "other-uid refusal must name the owning uid; got {error}",
        );
        assert!(
            socket_path.exists(),
            "the foreign-owned socket must remain on disk after refused cleanup",
        );
    }

    struct FailingConnectionWorkerSpawner;

    #[derive(Default)]
    struct CapturingDaemonMetricsCollector {
        worker_spawn_failures: Mutex<Vec<io::ErrorKind>>,
    }

    impl super::super::metrics::DaemonMetricsCollector for CapturingDaemonMetricsCollector {
        fn record_dispatch(
            &self,
            _method: &str,
            _outcome: super::super::metrics::DispatchOutcome,
            _elapsed: Duration,
        ) {
        }

        fn record_worker_spawn_failure(&self, kind: io::ErrorKind) {
            self.worker_spawn_failures
                .lock()
                .expect("metrics capture mutex must not be poisoned")
                .push(kind);
        }
    }

    impl ConnectionWorkerSpawner for FailingConnectionWorkerSpawner {
        fn spawn_connection_worker(
            &self,
            stream: UnixStream,
            shutdown: Arc<AtomicBool>,
            dispatch_policy: Arc<DaemonDispatchPolicy>,
            metrics: Arc<dyn super::super::metrics::DaemonMetricsCollector>,
            permit: InflightPermit,
        ) -> io::Result<JoinHandle<()>> {
            drop(stream);
            drop(shutdown);
            drop(dispatch_policy);
            drop(metrics);
            drop(permit);
            Err(io::Error::other("simulated pthread_create failure"))
        }
    }

    /// Regression test for bd-poxok. A real `thread::Builder::spawn`
    /// failure is host-resource dependent, so the accept loop exposes a
    /// test-only spawn seam and pins the observable contract: the client
    /// receives a framed `daemon_overloaded` response instead of a bare
    /// connection reset.
    #[test]
    fn accept_loop_spawn_failure_returns_overloaded_envelope() {
        // Bind under a SHORT root rather than TMPDIR (bd-pichh). Unlike the
        // special-entry tests in this family, the socket IS the subject here --
        // this exercises the accept loop -- so a FIFO is not a substitute and the
        // only fix is length. A socket path is bounded by sockaddr_un.sun_path,
        // about 104 bytes, and TMPDIR on an RCH worker is long enough that
        // "<tmpdir>/ee-daemon-spawn-fails.sock" exceeded it: `bind` panicked with
        // "path must be shorter than SUN_LEN" before the accept loop was ever
        // started, so the test reported an accept-loop failure while never
        // reaching the accept loop.
        //
        // The length assertion is deliberate and reports the measured value, so a
        // host with a shorter limit fails naming the FIXTURE instead of the
        // subject.
        let temp = tempfile::Builder::new()
            .prefix("eed")
            .tempdir_in(std::path::Path::new("/tmp"))
            .expect("fixture: tempdir in /tmp");
        let socket_path = temp.path().join("s.sock");
        assert!(
            socket_path.as_os_str().len() < 100,
            "fixture: socket path is {} bytes, too long for sun_path: {}",
            socket_path.as_os_str().len(),
            socket_path.display()
        );
        let listener = UnixListener::bind(&socket_path).expect("bind daemon socket");
        let (listener, accept_wakeup) = DaemonListener::new(listener).expect("wakeable listener");
        let shutdown = Arc::new(AtomicBool::new(false));
        let pool = InflightPool::new(1);
        let runner_shutdown = Arc::clone(&shutdown);
        let runner_pool = Arc::clone(&pool);
        let runner_socket_path = socket_path.clone();
        let metrics = Arc::new(CapturingDaemonMetricsCollector::default());
        let runner_metrics: Arc<dyn super::super::metrics::DaemonMetricsCollector> =
            metrics.clone();

        let runner = thread::spawn(move || {
            run_accept_loop_with_spawner(
                listener,
                runner_socket_path,
                runner_shutdown,
                runner_pool,
                Arc::new(DaemonDispatchPolicy::default()),
                runner_metrics,
                FailingConnectionWorkerSpawner,
            );
        });

        let mut client = UnixStream::connect(&socket_path).expect("client must connect");
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("client read timeout");
        let response = read_framed_daemon_response(&mut client);
        let error = response.error.as_ref().expect("must carry an error");

        assert_eq!(response.request_id, "<overloaded>");
        assert_eq!(response.agent_id, "<unknown>");
        assert_eq!(error.code, DAEMON_OVERLOADED_CODE);
        assert!(
            response
                .degraded_codes
                .contains(&DAEMON_OVERLOADED_CODE.to_owned()),
            "spawn failure envelope must surface daemon_overloaded in degraded[]",
        );

        shutdown.store(true, Ordering::SeqCst);
        drop(accept_wakeup);
        runner.join().expect("accept loop thread must not panic");
        let failures = metrics
            .worker_spawn_failures
            .lock()
            .expect("metrics capture mutex must not be poisoned");
        assert_eq!(failures.as_slice(), &[io::ErrorKind::Other]);
    }

    /// Regression test for bd-wj6v9. A second `shutdown()` call (the
    /// explicit-then-`Drop` pattern, or any repeated invocation) must
    /// be a clean `Ok(())` no-op rather than surfacing a misleading
    /// `ENOENT` from re-unlinking an already-removed socket. The
    /// once-guard short-circuits the second pass; the idempotent
    /// `remove_file` (NotFound-tolerant) backstops the case where the
    /// socket vanished out from under the first pass.
    #[test]
    fn shutdown_is_idempotent_across_repeated_calls() {
        let temp = private_tempdir();
        let socket_path = temp.path().join("ee-daemon-idempotent.sock");
        let mut handle = start_server(&socket_path).expect("server must start");

        handle.shutdown().expect("first shutdown must succeed");
        assert!(
            !socket_path.exists(),
            "socket file must be unlinked after the first shutdown"
        );
        // Second explicit call: pre-bd-wj6v9 this re-entered the
        // teardown; it must now be a guarded no-op returning Ok.
        handle
            .shutdown()
            .expect("second shutdown must be an idempotent no-op, not ENOENT");
        // A third call (mirroring the implicit `Drop`-after-explicit
        // path) must also be Ok; `Drop` itself runs at end of scope.
        handle
            .shutdown()
            .expect("third shutdown must also be a no-op");
    }

    /// Regression test for bd-36dp2. A connection accepted while the
    /// daemon is shutting down must receive a framed
    /// `daemon_shutting_down` envelope rather than being dropped
    /// silently (which the client would observe as a bare connection
    /// reset). We exercise the envelope writer directly over a
    /// `UnixStream` pair — deterministic, no race against the accept
    /// loop — and assert the wire frame parses to the expected code.
    #[test]
    fn write_shutting_down_response_emits_framed_daemon_shutting_down_envelope() {
        let (mut server_side, mut client_side) = UnixStream::pair().expect("socketpair");
        write_shutting_down_response(&mut server_side);
        drop(server_side);

        let response = read_framed_daemon_response(&mut client_side);
        let error = response.error.as_ref().expect("must carry an error");
        assert_eq!(error.code, crate::daemon::DAEMON_SHUTTING_DOWN_CODE);
        assert!(
            response
                .degraded_codes
                .contains(&crate::daemon::DAEMON_SHUTTING_DOWN_CODE.to_owned()),
            "shutdown envelope must surface the code in degraded[]"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn handle_connection_refuses_parsed_request_after_shutdown_latch() {
        use std::io::Write;

        let (mut client_side, server_side) = UnixStream::pair().expect("socketpair");
        client_side
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("client read timeout");
        client_side
            .set_write_timeout(Some(Duration::from_secs(2)))
            .expect("client write timeout");
        let shutdown = Arc::new(AtomicBool::new(true));

        let dispatch_policy = Arc::new(DaemonDispatchPolicy::for_workspace(
            "workspace-worker-shutdown",
        ));
        let metrics = Arc::new(super::super::metrics::NoopMetricsCollector);
        let worker = thread::spawn(move || {
            handle_connection(server_side, shutdown, dispatch_policy, metrics, None)
        });

        let mut request = DaemonRequest::new(
            "req-worker-shutdown",
            TEST_AGENT_ID,
            METHOD_CONTEXT,
            serde_json::json!({"task": "drain worker"}),
        );
        request.workspace_id = Some("workspace-worker-shutdown".to_owned());
        let body = serde_json::to_vec(&request).expect("request must encode");
        let length = u32::try_from(body.len()).expect("body length fits u32");
        client_side
            .write_all(&length.to_be_bytes())
            .expect("write length");
        client_side.write_all(&body).expect("write body");
        client_side.flush().expect("flush request");

        let response = read_framed_daemon_response(&mut client_side);
        worker.join().expect("worker thread must not panic");

        assert_eq!(response.request_id, "req-worker-shutdown");
        assert_eq!(response.agent_id, TEST_AGENT_ID);
        assert_eq!(
            response.workspace_id.as_deref(),
            Some("workspace-worker-shutdown")
        );
        let error = response.error.as_ref().expect("must carry an error");
        assert_eq!(error.code, crate::daemon::DAEMON_SHUTTING_DOWN_CODE);
        assert!(
            response
                .degraded_codes
                .contains(&crate::daemon::DAEMON_SHUTTING_DOWN_CODE.to_owned()),
            "worker shutdown envelope must surface the code in degraded[]"
        );
    }

    fn test_coalesce_context_options(
        workspace: &Path,
        db_path: Option<PathBuf>,
        index_dir: Option<PathBuf>,
        query: &str,
        persist_pack: bool,
        cache_json_response: bool,
    ) -> ContextPackOptions {
        ContextPackOptions {
            no_global: true,
            task_paths: Vec::new(),
            workspace_path: workspace.to_path_buf(),
            database_path: db_path,
            index_dir,
            query: query.to_owned(),
            bead_id: None,
            speed: SpeedMode::Instant,
            source_mode: SearchSourceMode::LexicalOnly,
            strict_source_mode: false,
            filters: QueryFilters::default(),
            profile: Some(ContextPackProfile::Compact),
            max_tokens: None,
            candidate_pool: None,
            max_results: None,
            include_tombstoned: false,
            as_of: Some("2027-01-01T00:00:00Z".parse().expect("as_of")),
            include_expired: false,
            include_future: false,
            include_stale: false,
            relevance_floor: None,
            redaction_level: RedactionLevel::default(),
            memory_scope: MemoryScope::Swarm,
            strict_scope: false,
            ppr_weight: None,
            changed_symbols: Vec::new(),
            changed_symbols_from_git: false,
            pagination: None,
            coordination_snapshot_path: None,
            coordination_stale_after_ms: DEFAULT_COORDINATION_STALE_AFTER_MS,
            task_lens: None,
            require_fresh_sentinels: false,
            output_options: ContextPackOutputOptions::default()
                .with_cache_json_response(cache_json_response),
            persist_pack,
            baseline_write: None,
            no_lod: false,
        }
    }

    #[test]
    fn daemon_context_singleflight_key_tracks_options_generations_focus_and_exclusions() {
        use crate::core::workspace::{ensure_bound_workspace, stable_workspace_id};
        use crate::db::{CreateMemoryInput, DbConnection};

        let tempdir = tempfile::tempdir().expect("tempdir");
        let workspace = tempdir.path().canonicalize().expect("canonical workspace");
        let ee_dir = workspace.join(".ee");
        fs::create_dir_all(&ee_dir).expect("create .ee");
        let db_path = ee_dir.join("ee.db");
        let conn = DbConnection::open_file(&db_path).expect("open db");
        conn.migrate().expect("migrate");
        let workspace_id = ensure_bound_workspace(
            &conn,
            &stable_workspace_id(&workspace),
            &[workspace.as_path()],
        )
        .expect("workspace");
        let mem_id = crate::models::MemoryId::now().to_string();
        conn.insert_memory(
            &mem_id,
            &CreateMemoryInput {
                workspace_id: workspace_id.clone(),
                level: "procedural".to_owned(),
                kind: "rule".to_owned(),
                content: "Always run cargo fmt --check before pushing".to_owned(),
                workflow_id: None,
                confidence: 0.9,
                utility: 0.9,
                importance: 0.8,
                provenance_uri: None,
                tags: Vec::new(),
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                valid_from: None,
                valid_to: None,
            },
        )
        .expect("insert memory");

        let mut base = test_coalesce_context_options(
            &workspace,
            Some(db_path.clone()),
            None,
            "cargo fmt",
            true,
            false,
        );
        let key_base = daemon_context_singleflight_key(&base, None)
            .expect("base lexical context key")
            .key_hash;

        // Distinct options must produce distinct keys.
        let mut diff_budget = base.clone();
        diff_budget.max_tokens = Some(1234);
        assert_ne!(
            daemon_context_singleflight_key(&diff_budget, None)
                .expect("diff budget key")
                .key_hash,
            key_base,
            "max_tokens must be bound into the context singleflight key"
        );

        let mut diff_persist = base.clone();
        diff_persist.persist_pack = false;
        assert_ne!(
            daemon_context_singleflight_key(&diff_persist, None)
                .expect("diff persist key")
                .key_hash,
            key_base,
            "persist_pack must be bound into the context singleflight key"
        );

        // Dynamic/external inputs must decline coalescing.
        let mut with_baseline = base.clone();
        with_baseline.baseline_write = Some(crate::core::context::PackBaselineWrite {
            agent_name: "AgentA".to_owned(),
            task_key: None,
        });
        assert!(daemon_context_singleflight_key(&with_baseline, None).is_none());

        let mut with_git = base.clone();
        with_git.changed_symbols_from_git = true;
        assert!(daemon_context_singleflight_key(&with_git, None).is_none());

        let mut with_dna = base.clone();
        with_dna.output_options.include_pack_dna = true;
        assert!(daemon_context_singleflight_key(&with_dna, None).is_none());

        // Focus file mutation must change the key.
        let focus_path = crate::core::focus::focus_state_path(&workspace);
        if let Some(parent) = focus_path.parent() {
            fs::create_dir_all(parent).expect("create focus dir");
        }
        fs::write(&focus_path, r#"{"focalMemoryId":null}"#).expect("write focus");
        let key_focus = daemon_context_singleflight_key(&base, None)
            .expect("focus key")
            .key_hash;
        assert_ne!(
            key_focus, key_base,
            "focus state file changes must invalidate the context singleflight key"
        );

        // Workspace config mutation must change the key.
        fs::write(ee_dir.join("config.toml"), "[pack]\nmmr_lambda = 0.5\n").expect("write cfg");
        let key_cfg = daemon_context_singleflight_key(&base, None)
            .expect("config key")
            .key_hash;
        assert_ne!(
            key_cfg, key_focus,
            "merged workspace config must invalidate the context singleflight key"
        );

        // Database generation advance must change the key.
        let mem2 = crate::models::MemoryId::now().to_string();
        conn.insert_memory(
            &mem2,
            &CreateMemoryInput {
                workspace_id,
                level: "procedural".to_owned(),
                kind: "rule".to_owned(),
                content: "Second memory advances workspace generation".to_owned(),
                workflow_id: None,
                confidence: 0.9,
                utility: 0.9,
                importance: 0.8,
                provenance_uri: None,
                tags: Vec::new(),
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                valid_from: None,
                valid_to: None,
            },
        )
        .expect("insert second memory");
        base.max_tokens = None;
        let key_after_write = daemon_context_singleflight_key(&base, None)
            .expect("post-write key")
            .key_hash;
        assert_ne!(
            key_after_write, key_cfg,
            "workspace generation advance must invalidate the context singleflight key"
        );
    }

    #[test]
    fn daemon_context_singleflight_coalesces_concurrent_runs_byte_identically_with_independent_persistence()
     {
        use crate::core::index::{IndexRebuildOptions, rebuild_index_with_embedder};
        use crate::core::singleflight::SingleFlightGroup;
        use crate::core::workspace::{ensure_bound_workspace, stable_workspace_id};
        use crate::db::{CreateMemoryInput, DbConnection, audit_actions};
        use crate::search::HashEmbedder;
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        let tempdir = tempfile::tempdir().expect("tempdir");
        let workspace = tempdir.path().canonicalize().expect("canonical workspace");
        let ee_dir = workspace.join(".ee");
        fs::create_dir_all(&ee_dir).expect("create .ee");
        let db_path = ee_dir.join("ee.db");
        let index_dir = ee_dir.join("index");

        let conn = DbConnection::open_file(&db_path).expect("open db");
        conn.migrate().expect("migrate");
        let workspace_id = ensure_bound_workspace(
            &conn,
            &stable_workspace_id(&workspace),
            &[workspace.as_path()],
        )
        .expect("workspace");
        for content in [
            "Coalesced daemon context must preserve exact canonical output bytes.",
            "Every coalesced caller records its own pack ledger row and audit entries.",
        ] {
            let mem_id = crate::models::MemoryId::now().to_string();
            conn.insert_memory(
                &mem_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: content.to_owned(),
                    workflow_id: None,
                    confidence: 0.92,
                    utility: 0.9,
                    importance: 0.85,
                    provenance_uri: None,
                    tags: Vec::new(),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("insert memory");
        }
        conn.close().expect("close seed db");

        rebuild_index_with_embedder(
            &IndexRebuildOptions {
                workspace_path: workspace.clone(),
                database_path: Some(db_path.clone()),
                index_dir: Some(index_dir.clone()),
                dry_run: false,
            },
            Arc::new(HashEmbedder::default_256()),
        )
        .expect("publish index");

        let mut options = test_coalesce_context_options(
            &workspace,
            None,
            None,
            "coalesced daemon context bytes",
            true,
            true,
        );
        // Only the two explicit, verified workspace memories participate.
        // With swarm scope, --no-global on a host with a global store emits
        // a live advisory that correctly prevents reuse of a cached response.
        options.memory_scope = MemoryScope::Verified;

        // 1. Capture uncoalesced baseline (read-only copy of exact pack bytes).
        let mut baseline_opts = options.clone();
        baseline_opts.persist_pack = false;
        let baseline_run = run_context_pack_with_runtime_and_performance_controlled(
            &baseline_opts,
            "pack",
            Some(Duration::from_secs(30)),
            None,
            None,
        )
        .expect("baseline pack");

        let key = daemon_context_singleflight_key(&options, None).expect("coalesce key");
        let group = Arc::new(SingleFlightGroup::<ContextPackCoalescedAssembly>::new());
        let assembly_calls = Arc::new(AtomicUsize::new(0));
        let leader_started = Arc::new(Barrier::new(2));
        let release_leader = Arc::new(Barrier::new(2));
        let shutdown = Arc::new(AtomicBool::new(false));

        let g1 = Arc::clone(&group);
        let calls1 = Arc::clone(&assembly_calls);
        let start1 = Arc::clone(&leader_started);
        let rel1 = Arc::clone(&release_leader);
        let opts1 = options.clone();
        let key1 = key.clone();
        let sd1 = Arc::clone(&shutdown);
        let t1 = thread::spawn(move || {
            run_daemon_context_pack_coalesced_with_runner(
                &opts1,
                "pack",
                Instant::now(),
                Some(30_000),
                Duration::from_secs(30),
                &sd1,
                &key1,
                |k, budget, sd, op| g1.run_interruptible(k, budget, Some(sd), op),
                |o, cmd, d, sd| {
                    calls1.fetch_add(1, Ordering::SeqCst);
                    start1.wait();
                    rel1.wait();
                    run_context_pack_coalescible_assembly_controlled(
                        o,
                        cmd,
                        Some(d),
                        Some(sd),
                        None,
                    )
                },
            )
        });

        // Wait until t1 is inside the leader assembly so t2 definitely joins as follower.
        leader_started.wait();

        let g2 = Arc::clone(&group);
        let calls2 = Arc::clone(&assembly_calls);
        let opts2 = options.clone();
        let key2 = key.clone();
        let sd2 = Arc::clone(&shutdown);
        let t2 = thread::spawn(move || {
            run_daemon_context_pack_coalesced_with_runner(
                &opts2,
                "pack",
                Instant::now(),
                Some(30_000),
                Duration::from_secs(30),
                &sd2,
                &key2,
                |k, budget, sd, op| g2.run_interruptible(k, budget, Some(sd), op),
                |o, cmd, d, sd| {
                    calls2.fetch_add(1, Ordering::SeqCst);
                    run_context_pack_coalescible_assembly_controlled(
                        o,
                        cmd,
                        Some(d),
                        Some(sd),
                        None,
                    )
                },
            )
        });

        // Wait briefly until t2 registers as follower before releasing leader.
        let wait_start = Instant::now();
        while group
            .posture(SingleFlightSurface::Context, true, Duration::from_secs(60))
            .follower_join_count
            == 0
            && wait_start.elapsed() < Duration::from_secs(5)
        {
            thread::sleep(Duration::from_millis(10));
        }
        release_leader.wait();

        let (run1, degraded1) = t1.join().expect("t1 join").expect("t1 pack");
        let (run2, degraded2) = t2.join().expect("t2 join").expect("t2 pack");

        assert_eq!(
            assembly_calls.load(Ordering::SeqCst),
            1,
            "identical concurrent ee.daemon.context calls must assemble once"
        );
        assert!(degraded1.is_empty());
        assert!(degraded2.is_empty());

        let normalize_delivery = |mut value: serde_json::Value| {
            // The request-specific IDs are checked against the actual rows below.
            value["data"]
                .as_object_mut()
                .expect("response data")
                .remove("ledgerPackId");
            if let Some(slo) = value.pointer_mut("/data/pack/slo") {
                if let Some(actuals) = slo.get_mut("actuals") {
                    actuals["elapsedMs"] = serde_json::json!(0);
                }
                slo["elapsedStatus"] = serde_json::json!("ok");
                slo["status"] = serde_json::json!("ok");
            }
            for ptr in ["/data/degraded", "/degraded"] {
                if let Some(arr) = value
                    .pointer_mut(ptr)
                    .and_then(serde_json::Value::as_array_mut)
                {
                    arr.retain(|entry| {
                        entry.get("code").and_then(serde_json::Value::as_str)
                            != Some("pack_assembly_elapsed_over_budget")
                    });
                }
            }
            value
        };
        let render_opts = ContextJsonRenderOptions::from(options.output_options);
        let json1: serde_json::Value = serde_json::from_str(
            &render_context_response_json_with_options(&run1.response, render_opts),
        )
        .expect("json1");
        let json2: serde_json::Value = serde_json::from_str(
            &render_context_response_json_with_options(&run2.response, render_opts),
        )
        .expect("json2");
        let json_base: serde_json::Value = serde_json::from_str(
            &render_context_response_json_with_options(&baseline_run.response, render_opts),
        )
        .expect("json_base");

        assert!(json_base.pointer("/data/ledgerPackId").is_none());
        let committed_id = |json: &serde_json::Value| {
            json.pointer("/data/ledgerPackId")
                .and_then(serde_json::Value::as_str)
                .expect("each coalesced caller must receive a durable selection ID")
                .to_owned()
        };
        let first_id = committed_id(&json1);
        let second_id = committed_id(&json2);
        assert_ne!(first_id, second_id);
        assert_eq!(
            run1.response.data.pack.hash, baseline_run.response.data.pack.hash,
            "coalesced leader pack hash must match uncoalesced baseline"
        );
        assert_eq!(
            run2.response.data.pack.hash, baseline_run.response.data.pack.hash,
            "coalesced follower pack hash must match uncoalesced baseline"
        );
        assert_eq!(
            normalize_delivery(json1),
            normalize_delivery(json2),
            "coalesced leader and follower must receive the same canonical output"
        );
        assert_eq!(
            normalize_delivery(
                serde_json::from_str(&render_context_response_json_with_options(
                    &run1.response,
                    render_opts
                ),)
                .expect("json1 re-parse")
            ),
            normalize_delivery(json_base),
            "coalesced response must match uncoalesced canonical output"
        );

        // Both callers must have persisted their own independent pack record and audit rows.
        let verify = DbConnection::open_file_read_only(&db_path).expect("verify db");
        let pack_records = verify
            .list_pack_records_after(0, 100)
            .expect("list pack records");
        assert_eq!(
            pack_records.len(),
            2,
            "both leader and follower must persist their own pack_records row"
        );
        for id in [&first_id, &second_id] {
            assert!(
                pack_records
                    .iter()
                    .any(|row| &row.1 == id && row.2 == workspace_id)
            );
        }
        let audits = verify
            .list_audit_entries(Some(&workspace_id), Some(200))
            .expect("list audits");
        let pack_assembled_count = audits
            .iter()
            .filter(|entry| entry.action == audit_actions::PACK_ASSEMBLED)
            .count();
        let search_executed_count = audits
            .iter()
            .filter(|entry| entry.action == audit_actions::SEARCH_EXECUTED)
            .count();
        assert_eq!(
            pack_assembled_count, 2,
            "both leader and follower must write a pack.assembled audit row"
        );
        assert_eq!(
            search_executed_count, 2,
            "both leader and follower must write a search.executed audit row"
        );
        assert!(
            run1.l2_store_receipt.is_some(),
            "leader must populate the L2 pack cache on a cold miss"
        );
        assert!(
            run2.l2_store_receipt.is_none(),
            "follower must not duplicate the L2 write"
        );

        // Follow-up read-only call should immediately hit the L2 entry populated
        // by the coalesced leader with the exact same pack hash.
        let mut ro_opts = options.clone();
        ro_opts.persist_pack = false;
        let l2_hit_run = run_context_pack_with_runtime_and_performance_controlled(
            &ro_opts,
            "pack",
            Some(Duration::from_secs(30)),
            None,
            None,
        )
        .expect("follow-up read-only pack");
        assert!(
            l2_hit_run
                .l2_store_receipt
                .as_ref()
                .is_some_and(|receipt| receipt.was_cache_hit),
            "read-only pack missed leader entry {:?}, degradation codes {:?}",
            run1.l2_store_receipt,
            l2_hit_run
                .response
                .data
                .degraded
                .iter()
                .map(|entry| entry.code.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            l2_hit_run.l2_store_receipt.as_ref().map(|r| &r.key),
            run1.l2_store_receipt.as_ref().map(|r| &r.key)
        );
        let cached: serde_json::Value = serde_json::from_str(
            &render_context_response_json_with_options(&l2_hit_run.response, render_opts),
        )
        .expect("read-only cached response");
        assert!(cached.pointer("/data/ledgerPackId").is_none());
        assert_eq!(
            l2_hit_run.response.data.pack.hash, baseline_run.response.data.pack.hash,
            "L2 cache hit hash must match baseline"
        );
    }

    #[test]
    fn daemon_context_singleflight_isolates_leader_and_follower_deadlines() {
        use crate::core::index::{IndexRebuildOptions, rebuild_index_with_embedder};
        use crate::core::singleflight::SingleFlightGroup;
        use crate::core::workspace::{ensure_bound_workspace, stable_workspace_id};
        use crate::db::{CreateMemoryInput, DbConnection};
        use crate::search::HashEmbedder;
        use std::sync::Barrier;
        use std::sync::atomic::AtomicUsize;

        let tempdir = tempfile::tempdir().expect("tempdir");
        let workspace = tempdir.path().canonicalize().expect("canonical workspace");
        let ee_dir = workspace.join(".ee");
        fs::create_dir_all(&ee_dir).expect("create .ee");
        let db_path = ee_dir.join("ee.db");
        let index_dir = ee_dir.join("index");

        let conn = DbConnection::open_file(&db_path).expect("open db");
        conn.migrate().expect("migrate");
        let workspace_id = ensure_bound_workspace(
            &conn,
            &stable_workspace_id(&workspace),
            &[workspace.as_path()],
        )
        .expect("workspace");
        let mem_id = crate::models::MemoryId::now().to_string();
        conn.insert_memory(
            &mem_id,
            &CreateMemoryInput {
                workspace_id,
                level: "procedural".to_owned(),
                kind: "rule".to_owned(),
                content: "Deadline isolation keeps leader and follower budgets independent."
                    .to_owned(),
                workflow_id: None,
                confidence: 0.9,
                utility: 0.9,
                importance: 0.8,
                provenance_uri: None,
                tags: Vec::new(),
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                valid_from: None,
                valid_to: None,
            },
        )
        .expect("insert memory");
        conn.close().expect("close db");

        rebuild_index_with_embedder(
            &IndexRebuildOptions {
                workspace_path: workspace.clone(),
                database_path: Some(db_path.clone()),
                index_dir: Some(index_dir.clone()),
                dry_run: false,
            },
            Arc::new(HashEmbedder::default_256()),
        )
        .expect("rebuild index");

        let options = test_coalesce_context_options(
            &workspace,
            Some(db_path),
            Some(index_dir),
            "deadline isolation",
            false,
            false,
        );
        let key = daemon_context_singleflight_key(&options, None).expect("key");
        let shutdown = Arc::new(AtomicBool::new(false));

        // Case A: Leader hits its own short deadline; follower with longer budget
        // MUST NOT inherit the leader's timeout and must assemble cleanly.
        let group_a = Arc::new(SingleFlightGroup::<ContextPackCoalescedAssembly>::new());
        let entered_a = Arc::new(Barrier::new(2));
        let release_a = Arc::new(Barrier::new(2));
        let calls_a = Arc::new(AtomicUsize::new(0));

        let g_leader = Arc::clone(&group_a);
        let ent = Arc::clone(&entered_a);
        let rel = Arc::clone(&release_a);
        let c_leader = Arc::clone(&calls_a);
        let o_leader = options.clone();
        let k_leader = key.clone();
        let s_leader = Arc::clone(&shutdown);
        let leader = thread::spawn(move || {
            run_daemon_context_pack_coalesced_with_runner(
                &o_leader,
                "pack",
                Instant::now(),
                Some(50),
                Duration::from_millis(50),
                &s_leader,
                &k_leader,
                |k, budget, sd, op| g_leader.run_interruptible(k, budget, Some(sd), op),
                |_, _, _, _| {
                    c_leader.fetch_add(1, Ordering::SeqCst);
                    ent.wait();
                    rel.wait();
                    Err(ContextPackError::DeadlineExceeded(
                        asupersync::CancelReason::deadline()
                            .with_message("leader short deadline expired"),
                    ))
                },
            )
        });
        entered_a.wait();

        let g_follower = Arc::clone(&group_a);
        let c_follower = Arc::clone(&calls_a);
        let o_follower = options.clone();
        let k_follower = key.clone();
        let s_follower = Arc::clone(&shutdown);
        let follower = thread::spawn(move || {
            run_daemon_context_pack_coalesced_with_runner(
                &o_follower,
                "pack",
                Instant::now(),
                Some(30_000),
                Duration::from_secs(30),
                &s_follower,
                &k_follower,
                |k, budget, sd, op| g_follower.run_interruptible(k, budget, Some(sd), op),
                |o, cmd, d, sd| {
                    c_follower.fetch_add(1, Ordering::SeqCst);
                    run_context_pack_coalescible_assembly_controlled(
                        o,
                        cmd,
                        Some(d),
                        Some(sd),
                        None,
                    )
                },
            )
        });

        let wait_a = Instant::now();
        while group_a
            .posture(SingleFlightSurface::Context, true, Duration::from_secs(60))
            .follower_join_count
            == 0
            && wait_a.elapsed() < Duration::from_secs(5)
        {
            thread::sleep(Duration::from_millis(10));
        }
        release_a.wait();

        let leader_res = leader.join().expect("leader join");
        assert!(
            matches!(leader_res, Err(ContextPackError::DeadlineExceeded(_))),
            "short-deadline leader must return DeadlineExceeded"
        );
        let (follower_run, _) = follower
            .join()
            .expect("follower join")
            .expect("follower must succeed independently after leader deadline");
        assert!(
            !follower_run.response.data.pack.items.is_empty(),
            "follower independent assembly must produce canonical pack items"
        );
        assert_eq!(calls_a.load(Ordering::SeqCst), 2);

        // Case B: Short-deadline follower times out without cancelling the leader.
        let group_b = Arc::new(SingleFlightGroup::<ContextPackCoalescedAssembly>::new());
        let entered_b = Arc::new(Barrier::new(2));
        let release_b = Arc::new(Barrier::new(2));

        let g_leader_b = Arc::clone(&group_b);
        let ent_b = Arc::clone(&entered_b);
        let rel_b = Arc::clone(&release_b);
        let o_leader_b = options.clone();
        let k_leader_b = key.clone();
        let s_leader_b = Arc::clone(&shutdown);
        let leader_b = thread::spawn(move || {
            run_daemon_context_pack_coalesced_with_runner(
                &o_leader_b,
                "pack",
                Instant::now(),
                Some(30_000),
                Duration::from_secs(30),
                &s_leader_b,
                &k_leader_b,
                |k, budget, sd, op| g_leader_b.run_interruptible(k, budget, Some(sd), op),
                |o, cmd, d, sd| {
                    ent_b.wait();
                    rel_b.wait();
                    run_context_pack_coalescible_assembly_controlled(
                        o,
                        cmd,
                        Some(d),
                        Some(sd),
                        None,
                    )
                },
            )
        });
        entered_b.wait();

        let follower_b_res = run_daemon_context_pack_coalesced_with_runner(
            &options,
            "pack",
            Instant::now(),
            Some(40),
            Duration::from_millis(40),
            &shutdown,
            &key,
            |k, budget, sd, op| group_b.run_interruptible(k, budget, Some(sd), op),
            |o, cmd, d, sd| {
                run_context_pack_coalescible_assembly_controlled(o, cmd, Some(d), Some(sd), None)
            },
        );
        assert!(
            matches!(follower_b_res, Err(ContextPackError::DeadlineExceeded(_))),
            "short-deadline follower must exit promptly with DeadlineExceeded"
        );
        release_b.wait();
        let (leader_b_run, _) = leader_b
            .join()
            .expect("leader_b join")
            .expect("leader must still succeed unaffected by follower timeout");
        assert!(!leader_b_run.response.data.pack.items.is_empty());
    }
}
