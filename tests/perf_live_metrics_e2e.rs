//! End-to-end acceptance tests for live per-surface telemetry (`ee.perf.live.v1`).
//!
//! Covers all three issue acceptance gates against real memory operations:
//! 1. Real entry points (`context`, `search`, `remember`, `why`, `pack-build`)
//!    with independently counted requests, deterministic blocked mid-flight
//!    `inflight` checks, final completion counts, separate failure and
//!    cancellation accounting, zero cross-surface double-counting, and no
//!    query/content/user leakage.
//! 2. Elapsed-window rollover, no traffic, cold start, stale telemetry, and
//!    unavailable telemetry — proving measured zero differs explicitly from
//!    unknown and stale data.
//! 3. Authorization filtering strictly before aggregation, bounded memory
//!    under high cardinality and throughput, enabled-vs-disabled overhead
//!    comparison on the exact same real workload, and preserved machine-readable
//!    status for unsupported hosts.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ee::core::context::{
    ContextPackError, ContextPackOptions, ContextPackOutputOptions,
    run_context_pack_with_performance_controlled,
};
use ee::core::init::{InitOptions, init_workspace};
use ee::core::memory::{RememberMemoryOptions, remember_memory};
use ee::core::perf_live::{
    PERF_LIVE_MAX_MEMORY_BYTES, PERF_LIVE_MAX_TRACKED_SCOPES, PERF_LIVE_SCHEMA_V1,
    PerfLiveAuthPolicy, PerfLiveCollector, PerfLiveObservationStatus, PerfLiveOptions,
    PerfLiveQosClass, PerfLiveScopeKey, PerfLiveSpanObserver, PerfLiveSpanOutcome, PerfLiveSurface,
    PerfLiveSurfaceStats, UnsupportedHostProbe, collect_perf_live_snapshot,
    collect_perf_live_snapshot_with_sources, global_perf_live_collector,
    is_perf_live_collection_enabled, set_perf_live_collection_enabled,
};
use ee::core::search::{
    SearchDedupMode, SearchError, SearchOptions, SearchSourceMode, run_search,
    run_search_with_performance_and_filters_with_cx,
};
use ee::core::swarm_brief::{
    SwarmBriefCommandError, SwarmBriefCommandOutput, SwarmBriefCommandRunner,
};
use ee::core::why::{WhyOptions, explain_memory};
use ee::models::{MemoryScope, ProcessExitCode, QueryFilters, RedactionLevel};
use ee::search::SpeedMode;
use serde_json::Value;

type TestResult<T = ()> = Result<T, String>;

/// Serialize tests in this binary that reconfigure the process-wide collector.
static GLOBAL_COLLECTOR_LOCK: Mutex<()> = Mutex::new(());

struct GlobalCollectorGuard {
    _lock: MutexGuard<'static, ()>,
}

impl GlobalCollectorGuard {
    fn acquire() -> Self {
        let lock = match GLOBAL_COLLECTOR_LOCK.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let collector = global_perf_live_collector();
        collector.set_observer(None);
        collector.set_auth_policy(PerfLiveAuthPolicy::AllowAuthorized);
        collector.set_heartbeat_auto_refresh(true);
        collector.set_enabled(true);
        collector.reset_at(Instant::now());
        Self { _lock: lock }
    }
}

impl Drop for GlobalCollectorGuard {
    fn drop(&mut self) {
        let collector = global_perf_live_collector();
        collector.set_observer(None);
        collector.set_auth_policy(PerfLiveAuthPolicy::AllowAuthorized);
        collector.set_heartbeat_auto_refresh(true);
        collector.set_enabled(true);
        collector.reset_at(Instant::now());
    }
}

#[derive(Default)]
struct NoopBriefRunner;

impl SwarmBriefCommandRunner for NoopBriefRunner {
    fn run(
        &self,
        _program: &str,
        _args: &[&str],
        _cwd: &Path,
        _timeout_ms: u64,
    ) -> Result<SwarmBriefCommandOutput, SwarmBriefCommandError> {
        Err(SwarmBriefCommandError::Unavailable(
            "test runner intentionally skips external CLI subprocesses".to_owned(),
        ))
    }
}

struct BlockingSurfaceObserver {
    target_scope: PerfLiveScopeKey,
    target_surface: PerfLiveSurface,
    entered: Arc<Barrier>,
    release: Arc<Barrier>,
    hits: AtomicUsize,
}

impl BlockingSurfaceObserver {
    fn new(
        target_scope: PerfLiveScopeKey,
        target_surface: PerfLiveSurface,
    ) -> (Arc<Self>, Arc<Barrier>, Arc<Barrier>) {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let observer = Arc::new(Self {
            target_scope,
            target_surface,
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            hits: AtomicUsize::new(0),
        });
        (observer, entered, release)
    }
}

impl PerfLiveSpanObserver for BlockingSurfaceObserver {
    fn on_span_enter(&self, scope: PerfLiveScopeKey, surface: PerfLiveSurface) {
        if scope == self.target_scope
            && surface == self.target_surface
            && self.hits.fetch_add(1, Ordering::AcqRel) == 0
        {
            self.entered.wait();
            self.release.wait();
        }
    }
}

struct PanicOnEnterObserver {
    target_scope: PerfLiveScopeKey,
    target_surface: PerfLiveSurface,
    tripped: AtomicBool,
}

impl PerfLiveSpanObserver for PanicOnEnterObserver {
    fn on_span_enter(&self, scope: PerfLiveScopeKey, surface: PerfLiveSurface) {
        if scope == self.target_scope
            && surface == self.target_surface
            && !self.tripped.swap(true, Ordering::AcqRel)
        {
            std::panic::resume_unwind(Box::new(
                "synthetic unwind cancellation for perf-live RAII drop guard test",
            ));
        }
    }
}

fn init_real_workspace(dir: &Path) -> TestResult {
    let report = init_workspace(&InitOptions {
        workspace_path: dir.to_path_buf(),
        dry_run: false,
        repair_plan: false,
        force: false,
        allow_symlink: false,
        skip_boilerplate: true,
    });
    if !report.status.is_success() {
        return Err(format!("init_workspace failed: {report:?}"));
    }
    Ok(())
}

fn db_path_for(workspace: &Path) -> std::path::PathBuf {
    workspace.join(".ee").join("ee.db")
}

fn remember_opts<'a>(workspace: &'a Path, content: &'a str) -> RememberMemoryOptions<'a> {
    RememberMemoryOptions {
        workspace_path: workspace,
        database_path: None,
        content,
        workflow_id: None,
        level: "semantic",
        kind: "note",
        tags: Some("perf-live,acceptance"),
        confidence: 0.9,
        source: None,
        allow_secret_mention: false,
        valid_from: None,
        valid_to: None,
        dry_run: false,
        auto_link: false,
        propose_candidates: false,
    }
}

fn search_opts(workspace: &Path, query: &str) -> SearchOptions {
    SearchOptions {
        no_global: true,
        workspace_path: workspace.to_path_buf(),
        database_path: Some(db_path_for(workspace)),
        index_dir: Some(workspace.join(".ee").join("index")),
        query: query.to_owned(),
        limit: 10,
        speed: SpeedMode::Instant,
        explain: false,
        as_of: None,
        include_tombstoned: false,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: None,
        dedup_mode: SearchDedupMode::DocId,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        memory_scope: MemoryScope::default(),
        strict_scope: false,
    }
}

fn context_opts(workspace: &Path, query: &str) -> ContextPackOptions {
    ContextPackOptions {
        no_global: true,
        task_paths: Vec::new(),
        workspace_path: workspace.to_path_buf(),
        database_path: Some(db_path_for(workspace)),
        index_dir: Some(workspace.join(".ee").join("index")),
        query: query.to_owned(),
        bead_id: None,
        speed: SpeedMode::Instant,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        filters: QueryFilters::default(),
        profile: None,
        max_tokens: Some(400),
        candidate_pool: Some(20),
        max_results: None,
        include_tombstoned: false,
        as_of: None,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: None,
        redaction_level: RedactionLevel::Minimal,
        memory_scope: MemoryScope::default(),
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: ee::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: ContextPackOutputOptions::default(),
        persist_pack: false,
        baseline_write: None,
        no_lod: false,
    }
}

fn snapshot_opts(workspace: &Path, window_ms: u64) -> PerfLiveOptions {
    let mut opts = PerfLiveOptions::for_workspace(workspace);
    opts.window_ms = Some(window_ms);
    opts.command_timeout_ms = 1;
    opts.timestamp_override = Some("2026-06-13T00:00:00.000Z".to_owned());
    opts
}

fn surface_stats<'a>(
    snapshot: &'a ee::core::perf_live::PerfLiveSnapshot,
    surface: PerfLiveSurface,
) -> &'a PerfLiveSurfaceStats {
    match surface {
        PerfLiveSurface::Context => &snapshot.surfaces.context,
        PerfLiveSurface::Search => &snapshot.surfaces.search,
        PerfLiveSurface::Remember => &snapshot.surfaces.remember,
        PerfLiveSurface::Why => &snapshot.surfaces.why,
        PerfLiveSurface::PackBuild => &snapshot.surfaces.pack_build,
    }
}

fn run_cli_in_process(args: &[&str]) -> TestResult<(ProcessExitCode, Vec<u8>, Vec<u8>)> {
    let owned_args: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
    let handle = std::thread::Builder::new()
        .name("perf-live-cli".to_owned())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let exit = ee::cli::run(owned_args, &mut stdout, &mut stderr);
            (exit, stdout, stderr)
        })
        .map_err(|error| format!("spawn cli thread: {error}"))?;
    handle.join().map_err(|_| "cli thread panicked".to_owned())
}

fn verify_blocked_inflight<F>(
    workspace: &Path,
    target_surface: PerfLiveSurface,
    operation: F,
) -> TestResult
where
    F: FnOnce() -> TestResult + Send + 'static,
{
    let scope = PerfLiveScopeKey::from_workspace_path(workspace);
    let (observer, entered, release) = BlockingSurfaceObserver::new(scope, target_surface);
    global_perf_live_collector().set_observer(Some(observer));

    let handle = std::thread::Builder::new()
        .name(format!("perf-live-{}", target_surface.as_str()))
        .stack_size(8 * 1024 * 1024)
        .spawn(operation)
        .map_err(|error| format!("spawn worker thread: {error}"))?;
    entered.wait();

    let mid = collect_perf_live_snapshot(&snapshot_opts(workspace, 3_600_000), &NoopBriefRunner);
    for surface in PerfLiveSurface::ALL {
        let stats = surface_stats(&mid, surface);
        let expected_inflight = if surface == target_surface { 1 } else { 0 };
        if stats.inflight != Some(expected_inflight) {
            release.wait();
            let _ = handle.join();
            global_perf_live_collector().set_observer(None);
            return Err(format!(
                "while blocking `{}` expected surface `{}` inflight={expected_inflight}, got {:?}",
                target_surface.as_str(),
                surface.as_str(),
                stats.inflight
            ));
        }
    }
    if surface_stats(&mid, target_surface).observation_status
        != Some(PerfLiveObservationStatus::Active)
    {
        release.wait();
        let _ = handle.join();
        global_perf_live_collector().set_observer(None);
        return Err(format!(
            "blocked `{}` surface must report Active observation_status, got {:?}",
            target_surface.as_str(),
            surface_stats(&mid, target_surface).observation_status
        ));
    }

    release.wait();
    let op_result = handle
        .join()
        .map_err(|_| format!("worker thread panicked for {}", target_surface.as_str()))?;
    global_perf_live_collector().set_observer(None);
    op_result?;

    let after = collect_perf_live_snapshot(&snapshot_opts(workspace, 3_600_000), &NoopBriefRunner);
    if surface_stats(&after, target_surface).inflight != Some(0) {
        return Err(format!(
            "after `{}` completion expected inflight=0, got {:?}",
            target_surface.as_str(),
            surface_stats(&after, target_surface).inflight
        ));
    }
    Ok(())
}

fn validate_surface_counts(
    stats: &PerfLiveSurfaceStats,
    expected_succeeded: u64,
    expected_failed: u64,
    expected_cancelled: u64,
    expected_qos_key: &str,
) -> TestResult {
    let expected_total = expected_succeeded + expected_failed + expected_cancelled;
    if stats.observation_status != Some(PerfLiveObservationStatus::Active) {
        return Err(format!(
            "surface `{}` expected Active status, got {:?}",
            stats.surface, stats.observation_status
        ));
    }
    if stats.inflight != Some(0) {
        return Err(format!(
            "surface `{}` expected inflight=0, got {:?}",
            stats.surface, stats.inflight
        ));
    }
    if stats.succeeded_count != Some(expected_succeeded)
        || stats.failed_count != Some(expected_failed)
        || stats.cancelled_count != Some(expected_cancelled)
        || stats.completed_count != Some(expected_total)
    {
        return Err(format!(
            "surface `{}` count mismatch: expected ok={expected_succeeded} fail={expected_failed} cancel={expected_cancelled} total={expected_total}, got ok={:?} fail={:?} cancel={:?} total={:?}",
            stats.surface,
            stats.succeeded_count,
            stats.failed_count,
            stats.cancelled_count,
            stats.completed_count
        ));
    }
    if stats.p50_ms.is_none()
        || stats.p95_ms.is_none()
        || stats.p99_ms.is_none()
        || stats.p999_ms.is_none()
    {
        return Err(format!(
            "surface `{}` expected non-null latency percentiles",
            stats.surface
        ));
    }
    let Some(qps) = stats.qps else {
        return Err(format!("surface `{}` missing qps", stats.surface));
    };
    if qps <= 0.0 {
        return Err(format!(
            "surface `{}` expected qps > 0.0, got {qps}",
            stats.surface
        ));
    }
    if stats.qos_class_counts.get(expected_qos_key) != Some(&expected_total) {
        return Err(format!(
            "surface `{}` expected qos_class_counts[{expected_qos_key}]={expected_total}, got {:?}",
            stats.surface, stats.qos_class_counts
        ));
    }
    Ok(())
}

/// Acceptance test 1:
/// Drive each real entry point (`context`, `search`, `remember`, `why`,
/// `pack-build`) with independently counted requests; check `inflight` while
/// blocked, final counts on completion, separate accounting for failures and
/// cancellations, zero cross-surface double-counting, and zero PII/content leaks.
#[test]
fn acceptance_1_all_five_real_entry_points_inflight_completions_failures_and_cancellations()
-> TestResult {
    let _guard = GlobalCollectorGuard::acquire();
    let temp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let ws = temp.path().to_path_buf();
    init_real_workspace(&ws)?;

    // Seed one memory before resetting the collector so why/search/context/pack-build
    // all operate on durable records while our exact independent counters start at 0.
    let seeded = remember_memory(&remember_opts(
        &ws,
        "SENSITIVE_MEMORY_BODY_106 deterministic cache invalidation protocol for operator_alice",
    ))
    .map_err(|e| format!("seed remember: {e:?}"))?;
    let seeded_id = seeded.memory_id.to_string();
    global_perf_live_collector().reset_at(Instant::now());

    // 1. REMEMBER: 2 ok (1 blocked mid-flight + 1 with auto_link=true to prove internal
    //    auto-link retrieval does NOT pollute `search`), 1 real failure, 1 unwind cancel.
    {
        let ws_clone = ws.clone();
        verify_blocked_inflight(&ws, PerfLiveSurface::Remember, move || {
            remember_memory(&remember_opts(
                &ws_clone,
                "SENSITIVE_MEMORY_BODY_106_TWO checkpoint durability rule",
            ))
            .map_err(|e| format!("blocked remember: {e:?}"))?;
            Ok(())
        })?;
    }
    {
        let mut auto_link_opts = remember_opts(
            &ws,
            "SENSITIVE_MEMORY_BODY_106_THREE auto link isolation check",
        );
        auto_link_opts.auto_link = true;
        remember_memory(&auto_link_opts)
            .map_err(|e| format!("auto_link remember failed: {e:?}"))?;
    }
    {
        let mut invalid_remember = remember_opts(&ws, "cross-wired level/kind failure");
        invalid_remember.level = "semantic";
        invalid_remember.kind = "procedural";
        if remember_memory(&invalid_remember).is_ok() {
            return Err("expected cross-wired remember to fail".to_owned());
        }
    }
    {
        let scope = PerfLiveScopeKey::from_workspace_path(&ws);
        global_perf_live_collector().set_observer(Some(Arc::new(PanicOnEnterObserver {
            target_scope: scope,
            target_surface: PerfLiveSurface::Remember,
            tripped: AtomicBool::new(false),
        })));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = remember_memory(&remember_opts(&ws, "unwind cancel remember"));
        }));
        global_perf_live_collector().set_observer(None);
        if unwound.is_ok() {
            return Err("expected synthetic unwind on remember".to_owned());
        }
    }

    // 2. SEARCH: 3 ok (1 blocked mid-flight + 2 direct), 1 real failure, 1 real Cx cancel.
    {
        let ws_clone = ws.clone();
        verify_blocked_inflight(&ws, PerfLiveSurface::Search, move || {
            let report = run_search(&search_opts(
                &ws_clone,
                "SECRET_QUERY_SENTINEL_106 invalidation protocol",
            ))
            .map_err(|e| format!("blocked search: {e:?}"))?;
            if report.results.is_empty() {
                return Err("expected search hit on seeded memory".to_owned());
            }
            Ok(())
        })?;
    }
    for _ in 0..2 {
        run_search(&search_opts(&ws, "SECRET_QUERY_SENTINEL_106 durability"))
            .map_err(|e| format!("direct search: {e:?}"))?;
    }
    {
        let mut invalid_search = search_opts(&ws, "invalid semantic on instant");
        invalid_search.source_mode = SearchSourceMode::SemanticOnly;
        if run_search(&invalid_search).is_ok() {
            return Err("expected instant + semantic_only search to fail".to_owned());
        }
    }
    {
        let cancel_opts = search_opts(&ws, "SECRET_QUERY_SENTINEL_106 cancelled");
        let cancel_res = ee::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
            cx.set_cancel_reason(asupersync::CancelReason::user("acceptance-1-search-cancel"));
            run_search_with_performance_and_filters_with_cx(&cx, &cancel_opts, None, &[]).await
        })
        .map_err(|e| format!("search cancel runtime: {e}"))?;
        if !matches!(cancel_res, Err(SearchError::Cancelled(_))) {
            return Err(format!(
                "expected SearchError::Cancelled, got {cancel_res:?}"
            ));
        }
    }

    // 3. WHY: 2 ok (1 blocked mid-flight + 1 direct), 1 real failure (not found), 1 unwind cancel.
    {
        let ws_clone = ws.clone();
        let mem_id = seeded_id.clone();
        verify_blocked_inflight(&ws, PerfLiveSurface::Why, move || {
            let db = db_path_for(&ws_clone);
            let report = explain_memory(&WhyOptions {
                database_path: &db,
                memory_id: &mem_id,
                confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
            });
            if !report.found || report.error.is_some() {
                return Err(format!("blocked why failed: {:?}", report.error));
            }
            Ok(())
        })?;
    }
    {
        let db = db_path_for(&ws);
        let report = explain_memory(&WhyOptions {
            database_path: &db,
            memory_id: &seeded_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });
        if !report.found || report.error.is_some() {
            return Err(format!("direct why failed: {:?}", report.error));
        }
        let missing = explain_memory(&WhyOptions {
            database_path: &db,
            memory_id: "mem_nonexistent_106",
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });
        if missing.found {
            return Err("expected missing memory why lookup to fail".to_owned());
        }
    }
    {
        let scope = PerfLiveScopeKey::from_workspace_path(&ws);
        let db = db_path_for(&ws);
        global_perf_live_collector().set_observer(Some(Arc::new(PanicOnEnterObserver {
            target_scope: scope,
            target_surface: PerfLiveSurface::Why,
            tripped: AtomicBool::new(false),
        })));
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = explain_memory(&WhyOptions {
                database_path: &db,
                memory_id: &seeded_id,
                confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
            });
        }));
        global_perf_live_collector().set_observer(None);
        if unwound.is_ok() {
            return Err("expected synthetic unwind on why".to_owned());
        }
    }

    // 4. CONTEXT: 2 ok (1 blocked mid-flight + 1 direct), 1 real failure (PolicyDenied),
    //    1 real cancellation (`cancellation_flag = true`).
    {
        let ws_clone = ws.clone();
        verify_blocked_inflight(&ws, PerfLiveSurface::Context, move || {
            let opts = context_opts(&ws_clone, "SECRET_QUERY_SENTINEL_106 invalidation");
            run_context_pack_with_performance_controlled(&opts, "context", None, None)
                .map_err(|e| format!("blocked context: {e:?}"))?;
            Ok(())
        })?;
    }
    {
        let opts = context_opts(&ws, "SECRET_QUERY_SENTINEL_106 durability");
        run_context_pack_with_performance_controlled(&opts, "context", None, None)
            .map_err(|e| format!("direct context: {e:?}"))?;

        let mut fail_opts = context_opts(&ws, "context redaction bypass failure");
        fail_opts.filters.redaction.policy = Some("bypass".to_owned());
        if !matches!(
            run_context_pack_with_performance_controlled(&fail_opts, "context", None, None),
            Err(ContextPackError::PolicyDenied(_))
        ) {
            return Err("expected PolicyDenied on context redaction bypass".to_owned());
        }

        let cancelled = AtomicBool::new(true);
        if !matches!(
            run_context_pack_with_performance_controlled(&opts, "context", None, Some(&cancelled)),
            Err(ContextPackError::Cancelled(_))
        ) {
            return Err("expected Cancelled on context with cancellation_flag=true".to_owned());
        }
    }

    // 5. PACK-BUILD: 2 ok (1 blocked mid-flight via core + 1 real CLI `ee pack build --query-file`),
    //    1 real failure (PolicyDenied), 1 real cancellation (`cancellation_flag = true`).
    {
        let ws_clone = ws.clone();
        verify_blocked_inflight(&ws, PerfLiveSurface::PackBuild, move || {
            let opts = context_opts(&ws_clone, "SECRET_QUERY_SENTINEL_106 pack build");
            run_context_pack_with_performance_controlled(&opts, "pack-build", None, None)
                .map_err(|e| format!("blocked pack-build: {e:?}"))?;
            Ok(())
        })?;
    }
    {
        let query_file = ws.join("pack-query-106.eeq.json");
        let query_doc = serde_json::json!({
            "version": "ee.query.v1",
            "query": { "text": "SECRET_QUERY_SENTINEL_106 invalidation" },
            "budget": { "maxTokens": 400, "candidatePool": 20 },
            "output": { "profile": "balanced", "format": "json" }
        });
        std::fs::write(&query_file, query_doc.to_string())
            .map_err(|e| format!("write query file: {e}"))?;
        let ws_str = ws.to_string_lossy().into_owned();
        let qf_str = query_file.to_string_lossy().into_owned();
        let (exit, cli_out, cli_err) = run_cli_in_process(&[
            "ee",
            "pack",
            "build",
            "--workspace",
            ws_str.as_str(),
            "--query-file",
            qf_str.as_str(),
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--no-global",
            "--read-only",
            "--json",
        ])?;
        if exit != ProcessExitCode::Success {
            return Err(format!(
                "ee pack build failed: exit={exit:?} stdout={} stderr={}",
                String::from_utf8_lossy(&cli_out),
                String::from_utf8_lossy(&cli_err)
            ));
        }
    }
    {
        let mut fail_opts = context_opts(&ws, "pack-build policy denied");
        fail_opts.filters.redaction.policy = Some("bypass".to_owned());
        if !matches!(
            run_context_pack_with_performance_controlled(&fail_opts, "pack-build", None, None),
            Err(ContextPackError::PolicyDenied(_))
        ) {
            return Err("expected PolicyDenied on pack-build".to_owned());
        }

        let opts = context_opts(&ws, "pack-build cancelled");
        let cancelled = AtomicBool::new(true);
        if !matches!(
            run_context_pack_with_performance_controlled(
                &opts,
                "pack-build",
                None,
                Some(&cancelled),
            ),
            Err(ContextPackError::Cancelled(_))
        ) {
            return Err("expected Cancelled on pack-build".to_owned());
        }
    }

    // Verify exact independent counts across all 5 surfaces and zero cross-surface double-counting.
    // Use a wide observation window (60m) so slow shared-host test execution never rolls out
    // earlier surfaces before the final assertion (window rollover is verified deterministically
    // in `acceptance_2`).
    let snap = collect_perf_live_snapshot(&snapshot_opts(&ws, 3_600_000), &NoopBriefRunner);
    validate_surface_counts(&snap.surfaces.remember, 2, 1, 1, "foreground_write")?;
    validate_surface_counts(&snap.surfaces.search, 3, 1, 1, "foreground_read")?;
    validate_surface_counts(&snap.surfaces.why, 2, 1, 1, "foreground_read")?;
    validate_surface_counts(&snap.surfaces.context, 2, 1, 1, "foreground_read")?;
    validate_surface_counts(&snap.surfaces.pack_build, 2, 1, 1, "foreground_read")?;

    if snap
        .degraded
        .iter()
        .any(|d| d.code == "perf_live_surface_metrics_unavailable")
    {
        return Err(format!(
            "wired live collector must not emit perf_live_surface_metrics_unavailable: {:?}",
            snap.degraded
        ));
    }

    // Verify real CLI `ee perf snapshot --window 60m --json` reports the live counters
    // and retains zero query text, memory body, or user labels.
    let ws_str = ws.to_string_lossy().into_owned();
    let (exit, snap_out, snap_err) = run_cli_in_process(&[
        "ee",
        "perf",
        "snapshot",
        "--workspace",
        ws_str.as_str(),
        "--window",
        "60m",
        "--command-timeout-ms",
        "50",
        "--json",
    ])?;
    if exit != ProcessExitCode::Success {
        return Err(format!(
            "ee perf snapshot failed: exit={exit:?} stderr={}",
            String::from_utf8_lossy(&snap_err)
        ));
    }
    let json_text = String::from_utf8(snap_out).map_err(|e| format!("utf8: {e}"))?;
    for forbidden in [
        "SECRET_QUERY_SENTINEL_106",
        "SENSITIVE_MEMORY_BODY_106",
        "operator_alice",
    ] {
        if json_text.contains(forbidden) {
            return Err(format!(
                "perf live snapshot leaked sensitive string `{forbidden}`"
            ));
        }
    }
    let parsed: Value = serde_json::from_str(&json_text).map_err(|e| format!("json: {e}"))?;
    if parsed["schema"] != PERF_LIVE_SCHEMA_V1 {
        return Err(format!("unexpected schema: {}", parsed["schema"]));
    }
    if parsed["surfaces"]["search"]["succeededCount"] != Value::from(3_u64)
        || parsed["surfaces"]["packBuild"]["succeededCount"] != Value::from(2_u64)
        || parsed["surfaces"]["remember"]["cancelledCount"] != Value::from(1_u64)
    {
        return Err(format!(
            "CLI perf snapshot did not expose live counters: {}",
            parsed["surfaces"]
        ));
    }
    Ok(())
}

/// Acceptance test 2:
/// Exercise elapsed-window rollover, no traffic, cold start, stale telemetry,
/// and unavailable telemetry; require measured zero to differ explicitly from
/// unknown and stale data.
#[test]
fn acceptance_2_elapsed_window_rollover_no_traffic_cold_start_stale_and_unavailable() -> TestResult
{
    let temp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let ws = temp.path();
    init_real_workspace(ws)?;

    let epoch = Instant::now();
    let collector = PerfLiveCollector::with_epoch(epoch, true);
    let scope = PerfLiveScopeKey::from_workspace_path(ws);
    let window_ms = 5_000_u64;

    // 1. Cold start: collector uptime (200ms) < observation window (5_000ms), zero traffic.
    let cold = collect_perf_live_snapshot_with_sources(
        &snapshot_opts(ws, window_ms),
        &NoopBriefRunner,
        &collector,
        &UnsupportedHostProbe,
        epoch + Duration::from_millis(200),
    );
    if cold.surfaces.search.observation_status != Some(PerfLiveObservationStatus::ColdStart)
        || cold.surfaces.search.qps != Some(0.0)
        || cold.surfaces.search.inflight != Some(0)
        || cold.surfaces.search.p50_ms.is_some()
        || cold.surfaces.search.last_sample_age_ms.is_some()
    {
        return Err(format!(
            "unexpected cold-start state: {:?}",
            cold.surfaces.search
        ));
    }

    // 2. Warm no-traffic / measured zero: uptime (6_000ms) >= window (5_000ms), zero traffic.
    let no_traffic = collect_perf_live_snapshot_with_sources(
        &snapshot_opts(ws, window_ms),
        &NoopBriefRunner,
        &collector,
        &UnsupportedHostProbe,
        epoch + Duration::from_millis(6_000),
    );
    if no_traffic.surfaces.search.observation_status != Some(PerfLiveObservationStatus::Idle)
        || no_traffic.surfaces.search.qps != Some(0.0)
        || no_traffic.surfaces.search.inflight != Some(0)
        || no_traffic.surfaces.search.completed_count != Some(0)
        || no_traffic.surfaces.search.lifetime_completed_count != Some(0)
        || no_traffic.surfaces.search.p50_ms.is_some()
    {
        return Err(format!(
            "unexpected no-traffic state: {:?}",
            no_traffic.surfaces.search
        ));
    }

    // 3. Active window with real monotonic timestamps and mixed outcomes.
    for (offset_ms, dur_ms, outcome) in [
        (6_100, 5, PerfLiveSpanOutcome::Succeeded),
        (6_200, 15, PerfLiveSpanOutcome::Succeeded),
        (6_300, 35, PerfLiveSpanOutcome::Failed),
        (6_400, 75, PerfLiveSpanOutcome::Cancelled),
    ] {
        if !collector.record_completed_at(
            scope,
            PerfLiveSurface::Search,
            PerfLiveQosClass::ForegroundRead,
            true,
            outcome,
            Duration::from_millis(dur_ms),
            epoch + Duration::from_millis(offset_ms),
        ) {
            return Err("collector unexpectedly rejected authorized span".to_owned());
        }
    }
    let active = collect_perf_live_snapshot_with_sources(
        &snapshot_opts(ws, window_ms),
        &NoopBriefRunner,
        &collector,
        &UnsupportedHostProbe,
        epoch + Duration::from_millis(7_000),
    );
    if active.surfaces.search.observation_status != Some(PerfLiveObservationStatus::Active)
        || active.surfaces.search.completed_count != Some(4)
        || active.surfaces.search.succeeded_count != Some(2)
        || active.surfaces.search.failed_count != Some(1)
        || active.surfaces.search.cancelled_count != Some(1)
        || active.surfaces.search.qps != Some(0.8)
        || active.surfaces.search.p50_ms != Some(15)
        || active.surfaces.search.p99_ms != Some(75)
    {
        return Err(format!(
            "unexpected active state: {:?}",
            active.surfaces.search
        ));
    }

    // 4. Elapsed-window rollover: advance past [7_500, 12_500] so all prior spans age out.
    let rolled = collect_perf_live_snapshot_with_sources(
        &snapshot_opts(ws, window_ms),
        &NoopBriefRunner,
        &collector,
        &UnsupportedHostProbe,
        epoch + Duration::from_millis(12_500),
    );
    if rolled.surfaces.search.observation_status != Some(PerfLiveObservationStatus::Idle)
        || rolled.surfaces.search.completed_count != Some(0)
        || rolled.surfaces.search.lifetime_completed_count != Some(4)
        || rolled.surfaces.search.qps != Some(0.0)
        || rolled.surfaces.search.inflight != Some(0)
        || rolled.surfaces.search.p50_ms.is_some()
        || rolled.surfaces.search.last_sample_age_ms != Some(6_100)
    {
        return Err(format!(
            "unexpected rollover state: {:?}",
            rolled.surfaces.search
        ));
    }

    // 5. Stale telemetry: freeze heartbeat and advance past stale_after_ms.
    collector.set_heartbeat_auto_refresh(false);
    let mut stale_opts = snapshot_opts(ws, window_ms);
    stale_opts.stale_after_ms = Some(2_000);
    let stale = collect_perf_live_snapshot_with_sources(
        &stale_opts,
        &NoopBriefRunner,
        &collector,
        &UnsupportedHostProbe,
        epoch + Duration::from_millis(20_000),
    );
    if stale.surfaces.search.observation_status != Some(PerfLiveObservationStatus::Stale)
        || stale.surfaces.search.qps.is_some()
        || stale.surfaces.search.inflight.is_some()
        || stale.surfaces.search.p50_ms.is_some()
        || stale.surfaces.search.stale_age_ms != Some(7_500)
        || !stale
            .degraded
            .iter()
            .any(|d| d.code == "perf_live_surface_metrics_stale")
    {
        return Err(format!(
            "unexpected stale state: {:?} degraded={:?}",
            stale.surfaces.search, stale.degraded
        ));
    }

    // 6. Unavailable telemetry: disable collector.
    collector.set_enabled(false);
    let unavailable = collect_perf_live_snapshot_with_sources(
        &snapshot_opts(ws, window_ms),
        &NoopBriefRunner,
        &collector,
        &UnsupportedHostProbe,
        epoch + Duration::from_millis(20_000),
    );
    if unavailable.surfaces.search.observation_status
        != Some(PerfLiveObservationStatus::Unavailable)
        || unavailable.surfaces.search.qps.is_some()
        || unavailable.surfaces.search.inflight.is_some()
        || unavailable.surfaces.search.p50_ms.is_some()
        || unavailable.surfaces.search.stale_age_ms.is_some()
        || !unavailable
            .degraded
            .iter()
            .any(|d| d.code == "perf_live_surface_metrics_unavailable")
    {
        return Err(format!(
            "unexpected unavailable state: {:?} degraded={:?}",
            unavailable.surfaces.search, unavailable.degraded
        ));
    }

    // Measured zero (cold_start / no_traffic / rolled_over) must all be distinct from
    // stale AND unavailable both structurally and in serialized JSON.
    let encoded_states: Vec<Value> = [
        &cold.surfaces.search,
        &no_traffic.surfaces.search,
        &rolled.surfaces.search,
        &stale.surfaces.search,
        &unavailable.surfaces.search,
    ]
    .into_iter()
    .map(|stats| serde_json::to_value(stats).map_err(|e| format!("serialize: {e}")))
    .collect::<TestResult<Vec<_>>>()?;

    let unique: BTreeSet<String> = encoded_states.iter().map(ToString::to_string).collect();
    if unique.len() != 5 {
        return Err(format!(
            "expected 5 distinct machine-readable states (cold_start, idle/no_traffic, idle/rolled_over, stale, unavailable), got {} unique payloads: {encoded_states:#?}",
            unique.len()
        ));
    }
    Ok(())
}

/// Acceptance test 3:
/// Verify authorization filtering before aggregation, bounded memory,
/// overhead comparison on the same workload with collection enabled vs
/// disabled, and preserved machine-readable status for unsupported hosts.
#[test]
fn acceptance_3_authorization_filtering_bounded_memory_overhead_and_unsupported_host() -> TestResult
{
    let _guard = GlobalCollectorGuard::acquire();
    let ws_allowed = tempfile::tempdir().map_err(|e| format!("tempdir allowed: {e}"))?;
    let ws_denied = tempfile::tempdir().map_err(|e| format!("tempdir denied: {e}"))?;
    init_real_workspace(ws_allowed.path())?;
    init_real_workspace(ws_denied.path())?;

    // Seed both workspaces before configuring strict auth policy and resetting.
    let allowed_mem = remember_memory(&remember_opts(
        ws_allowed.path(),
        "authorized workspace memory alpha protocol",
    ))
    .map_err(|e| format!("seed allowed: {e:?}"))?
    .memory_id
    .to_string();
    let denied_mem = remember_memory(&remember_opts(
        ws_denied.path(),
        "unauthorized workspace memory beta protocol",
    ))
    .map_err(|e| format!("seed denied: {e:?}"))?
    .memory_id
    .to_string();

    let global = global_perf_live_collector();
    global.reset_at(Instant::now());
    global.set_auth_policy(PerfLiveAuthPolicy::allow_workspace_paths([
        ws_allowed.path()
    ]));

    // Drive ALL FIVE real operations on BOTH workspaces.
    let run_five_ops = |ws: &Path, mem_id: &str| -> TestResult {
        remember_memory(&remember_opts(ws, "live telemetry workload entry alpha"))
            .map_err(|e| format!("remember: {e:?}"))?;
        run_search(&search_opts(ws, "protocol")).map_err(|e| format!("search: {e:?}"))?;
        let db = db_path_for(ws);
        let why = explain_memory(&WhyOptions {
            database_path: &db,
            memory_id: mem_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });
        if !why.found || why.error.is_some() {
            return Err(format!("why failed: {:?}", why.error));
        }
        run_context_pack_with_performance_controlled(
            &context_opts(ws, "protocol"),
            "context",
            None,
            None,
        )
        .map_err(|e| format!("context: {e:?}"))?;
        run_context_pack_with_performance_controlled(
            &context_opts(ws, "protocol"),
            "pack-build",
            None,
            None,
        )
        .map_err(|e| format!("pack-build: {e:?}"))?;
        Ok(())
    };

    run_five_ops(ws_allowed.path(), &allowed_mem)?;
    run_five_ops(ws_denied.path(), &denied_mem)?;

    // 3a. Authorization filtering BEFORE aggregation:
    // - Only ws_allowed created a tracked scope (ws_denied was filtered before insertion).
    // - filtered_unauthorized_spans >= 5.
    // - Reading ws_denied (or ws_allowed with reader_authorized=false) yields unavailable.
    if global.tracked_scope_count() != 1 {
        return Err(format!(
            "unauthorized workspace must be filtered BEFORE scope creation; tracked_scope_count={}",
            global.tracked_scope_count()
        ));
    }
    if global.filtered_unauthorized_spans() < 5 {
        return Err(format!(
            "expected >= 5 unauthorized spans filtered before aggregation, got {}",
            global.filtered_unauthorized_spans()
        ));
    }
    let allowed_snap = collect_perf_live_snapshot(
        &snapshot_opts(ws_allowed.path(), 3_600_000),
        &NoopBriefRunner,
    );
    for surface in PerfLiveSurface::ALL {
        let stats = surface_stats(&allowed_snap, surface);
        if stats.succeeded_count != Some(1) {
            return Err(format!(
                "authorized workspace surface `{}` expected 1 succeeded op, got {:?}",
                surface.as_str(),
                stats.succeeded_count
            ));
        }
    }
    let denied_snap = collect_perf_live_snapshot(
        &snapshot_opts(ws_denied.path(), 3_600_000),
        &NoopBriefRunner,
    );
    if denied_snap.surfaces.search.observation_status
        != Some(PerfLiveObservationStatus::Unavailable)
        || denied_snap.surfaces.search.qps.is_some()
        || denied_snap.surfaces.search.inflight.is_some()
        || !denied_snap
            .degraded
            .iter()
            .any(|d| d.code == "perf_live_surface_metrics_unavailable")
    {
        return Err(format!(
            "unauthorized workspace snapshot leaked data: {:?}",
            denied_snap.surfaces.search
        ));
    }
    let mut unauth_reader = snapshot_opts(ws_allowed.path(), 3_600_000);
    unauth_reader.reader_authorized = false;
    let withheld_snap = collect_perf_live_snapshot(&unauth_reader, &NoopBriefRunner);
    if withheld_snap.surfaces.search.observation_status
        != Some(PerfLiveObservationStatus::Unavailable)
        || withheld_snap.surfaces.search.qps.is_some()
    {
        return Err(format!(
            "unauthorized reader on allowed workspace leaked data: {:?}",
            withheld_snap.surfaces.search
        ));
    }

    // 3b. Unsupported host status preserves valid ee.perf.live.v1 schema AND live surfaces.
    let unsupported_snap = collect_perf_live_snapshot_with_sources(
        &snapshot_opts(ws_allowed.path(), 3_600_000),
        &NoopBriefRunner,
        global,
        &UnsupportedHostProbe,
        Instant::now(),
    );
    if unsupported_snap.host_pressure.status.as_deref() != Some("unsupported")
        || unsupported_snap.host_pressure.cpu_user_pct.is_some()
        || unsupported_snap.host_pressure.cpu_iowait_pct.is_some()
        || unsupported_snap.host_pressure.memory_rss_mb.is_some()
        || unsupported_snap.host_pressure.page_cache_mb.is_some()
        || unsupported_snap
            .host_pressure
            .fsync_latency_p99_ms
            .is_some()
        || !unsupported_snap
            .degraded
            .iter()
            .any(|d| d.code == "perf_live_host_pressure_partial")
    {
        return Err(format!(
            "unsupported host probe lost machine-readable status: {:?} degraded={:?}",
            unsupported_snap.host_pressure, unsupported_snap.degraded
        ));
    }
    if unsupported_snap.surfaces.context.succeeded_count != Some(1)
        || unsupported_snap.surfaces.pack_build.succeeded_count != Some(1)
    {
        return Err("unsupported host probe must not discard live surface metrics".to_owned());
    }
    let unsupported_json: Value = serde_json::from_str(&unsupported_snap.to_json())
        .map_err(|e| format!("parse unsupported json: {e}"))?;
    if unsupported_json["schema"] != PERF_LIVE_SCHEMA_V1
        || unsupported_json["hostPressure"]["status"] != "unsupported"
        || !unsupported_json["hostPressure"]["fsyncLatencyP99Ms"].is_null()
    {
        return Err(format!(
            "unexpected unsupported host json: {}",
            unsupported_json["hostPressure"]
        ));
    }

    // 3c. Bounded memory under high workspace cardinality + overflow throughput.
    let epoch = Instant::now();
    let bounded = PerfLiveCollector::with_epoch(epoch, true);
    for idx in 0..200_u32 {
        let synthetic = format!("/tmp/ee-perf-live-cardinality-{idx}");
        let key = PerfLiveScopeKey::from_workspace_path(Path::new(&synthetic));
        let _ = bounded.record_completed_at(
            key,
            PerfLiveSurface::Search,
            PerfLiveQosClass::ForegroundRead,
            true,
            PerfLiveSpanOutcome::Succeeded,
            Duration::from_millis(3),
            epoch + Duration::from_millis(u64::from(idx) + 1),
        );
    }
    if bounded.tracked_scope_count() > PERF_LIVE_MAX_TRACKED_SCOPES {
        return Err(format!(
            "tracked_scope_count {} exceeded cap {PERF_LIVE_MAX_TRACKED_SCOPES}",
            bounded.tracked_scope_count()
        ));
    }
    if bounded.evicted_scopes() < (200 - PERF_LIVE_MAX_TRACKED_SCOPES) as u64 {
        return Err(format!(
            "expected scope evictions >= {}, got {}",
            200 - PERF_LIVE_MAX_TRACKED_SCOPES,
            bounded.evicted_scopes()
        ));
    }
    let heavy_key = PerfLiveScopeKey::from_workspace_path(ws_allowed.path());
    for i in 0..6_000_u64 {
        let _ = bounded.record_completed_at(
            heavy_key,
            PerfLiveSurface::Context,
            PerfLiveQosClass::ForegroundRead,
            true,
            PerfLiveSpanOutcome::Succeeded,
            Duration::from_millis((i % 200) + 1),
            epoch + Duration::from_millis(1_000 + (i % 4_000)),
        );
    }
    let footprint = bounded.memory_footprint_bytes();
    if footprint > PERF_LIVE_MAX_MEMORY_BYTES {
        return Err(format!(
            "collector memory footprint {footprint} exceeded cap {PERF_LIVE_MAX_MEMORY_BYTES}"
        ));
    }
    let (heavy_surfaces, _) = bounded.snapshot_for_scope_at(
        heavy_key,
        10_000,
        None,
        true,
        epoch + Duration::from_millis(6_000),
    );
    if heavy_surfaces.context.completed_count != Some(6_000)
        || heavy_surfaces.context.p50_ms.is_none()
        || heavy_surfaces.context.p99_ms.is_none()
    {
        return Err(format!(
            "overflow histogram lost counts/percentiles: {:?}",
            heavy_surfaces.context
        ));
    }

    // 3d. Overhead comparison on the SAME real workload (collection enabled vs disabled).
    global.set_auth_policy(PerfLiveAuthPolicy::AllowAuthorized);
    global.reset_at(Instant::now());

    // Warm up SQLite page cache and index readers once before paired timing.
    run_five_ops(ws_allowed.path(), &allowed_mem)?;

    let rounds = 2_usize;
    let mut disabled_total = Duration::ZERO;
    let mut enabled_total = Duration::ZERO;

    for round in 0..rounds {
        // Alternate order (D/E then E/D) to cancel monotonic drift.
        let run_disabled_first = round % 2 == 0;
        let order = if run_disabled_first {
            [false, true]
        } else {
            [true, false]
        };
        for enable in order {
            set_perf_live_collection_enabled(enable);
            if is_perf_live_collection_enabled() != enable {
                return Err(format!("collection toggle mismatch for enable={enable}"));
            }
            if enable {
                global.reset_at(Instant::now());
            }
            let started = Instant::now();
            run_five_ops(ws_allowed.path(), &allowed_mem)?;
            let elapsed = started.elapsed();

            if enable {
                enabled_total += elapsed;
                let snap = collect_perf_live_snapshot_with_sources(
                    &snapshot_opts(ws_allowed.path(), 3_600_000),
                    &NoopBriefRunner,
                    global,
                    &UnsupportedHostProbe,
                    Instant::now(),
                );
                for surface in PerfLiveSurface::ALL {
                    if surface_stats(&snap, surface).succeeded_count != Some(1) {
                        return Err(format!(
                            "enabled workload round {round} missing count on {}",
                            surface.as_str()
                        ));
                    }
                }
            } else {
                disabled_total += elapsed;
                let snap = collect_perf_live_snapshot_with_sources(
                    &snapshot_opts(ws_allowed.path(), 3_600_000),
                    &NoopBriefRunner,
                    global,
                    &UnsupportedHostProbe,
                    Instant::now(),
                );
                if snap.surfaces.search.observation_status
                    != Some(PerfLiveObservationStatus::Unavailable)
                {
                    return Err(format!(
                        "disabled workload round {round} must report Unavailable, got {:?}",
                        snap.surfaces.search.observation_status
                    ));
                }
            }
        }
    }

    // Direct span micro-overhead check: 10_000 begin/finish spans on enabled vs disabled
    // collector must stay well within a bounded ceiling even in unoptimized debug builds.
    let bench_collector = PerfLiveCollector::new();
    let bench_scope = PerfLiveScopeKey::from_workspace_path(ws_allowed.path());
    bench_collector.set_enabled(false);
    let span_disabled_start = Instant::now();
    for _ in 0..10_000_u32 {
        let g = bench_collector.begin_span(
            bench_scope,
            PerfLiveSurface::Search,
            PerfLiveQosClass::ForegroundRead,
            true,
        );
        g.finish_ok();
    }
    let span_disabled = span_disabled_start.elapsed();

    bench_collector.set_enabled(true);
    let span_enabled_start = Instant::now();
    for _ in 0..10_000_u32 {
        let g = bench_collector.begin_span(
            bench_scope,
            PerfLiveSurface::Search,
            PerfLiveQosClass::ForegroundRead,
            true,
        );
        g.finish_ok();
    }
    let span_enabled = span_enabled_start.elapsed();

    // Real workload enabled duration must not show pathological regression over disabled
    // (paired A/B + B/A interleaving with shared-host scheduler headroom).
    let workload_ceiling = disabled_total
        .saturating_mul(4)
        .saturating_add(Duration::from_secs(5));
    if enabled_total > workload_ceiling {
        return Err(format!(
            "enabled real-workload overhead exceeded bound: enabled={enabled_total:?} disabled={disabled_total:?} ceiling={workload_ceiling:?} (10k spans enabled={span_enabled:?} disabled={span_disabled:?})"
        ));
    }
    if span_enabled > Duration::from_secs(5) {
        return Err(format!(
            "10_000 enabled live spans took {span_enabled:?} (disabled={span_disabled:?}), exceeding 5s bound"
        ));
    }

    Ok(())
}
