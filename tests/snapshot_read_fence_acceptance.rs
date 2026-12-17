//! Acceptance tests for historical `ReadFence::Snapshot(n)` reads across
//! records, search indexes, graph views, and pack cache (issue #105).
//!
//! Covers all three acceptance criteria:
//! 1. Capture generation `N`, modify records and ranking at `N+1`, and query
//!    `N` through `search`, `pack`, and `why`. Compare records, citations,
//!    ordering, and reported generation against a contemporaneous reference
//!    captured at `N`.
//! 2. Mix an old index with a newer graph and cache, then compact a needed
//!    generation. Require exact reconstruction from eligible generation-`N`
//!    source records when permitted and affordable, OR explicit
//!    `snapshot_unavailable` refusal BEFORE emitting any partial stream or
//!    output file.
//! 3. Withdraw source access during a paged response and replay a cursor under
//!    another scope. Verify NO stale grant is accepted across both
//!    `PaginationCursor` (`pack --query-file` and library `run_snapshot_pack`)
//!    and `ee.cursor.v1` governed `search --cursor`. Retain negative tests for
//!    unavailable snapshots alongside the new successful path.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use chrono::{DateTime, Utc};
use ee::core::context::{ContextPackOptions, ContextPackOutputOptions, ContextPackOutputProfile};
use ee::core::evidence::{
    EvidenceSessionExcludeOptions, EvidenceSessionTarget, exclude_cass_session_durably,
};
use ee::core::evidence_scope::{AuthorizedSources, EvidenceScope, EvidenceTimeCut};
use ee::core::read_fence::{ConsistencyVerdict, SnapshotRefusalReason};
use ee::core::search::{SearchDedupMode, SearchOptions, SearchSourceMode};
use ee::core::snapshot_store::{
    SnapshotGraphViewMeta, SnapshotPackCacheMeta, SnapshotPackError, SnapshotPackOptions,
    SnapshotReadError, SnapshotRebuildPolicy, SnapshotResolveOptions, SnapshotSearchOptions,
    SnapshotWhyOptions, SourceAccessWithdrawalOptions, resolve_workspace_snapshot,
    run_snapshot_pack, run_snapshot_search, run_snapshot_why, snapshot_generation_dir,
    withdraw_source_access,
};
use ee::db::{
    CreateEvidenceSpanInput, CreateSessionInput, DbConnection, EvidenceProducerKind,
    WalCheckpointMode,
};
use ee::models::{
    MemoryScope, PaginationCursorError, QueryFilters, RedactionLevel, TypedOutcomeStatus,
};
use ee::pack::PackResourceProfile;
use ee::search::SpeedMode;
use ee::testing::validate_json_schema_instance;
use serde_json::{Value, json};

type TestResult = Result<(), String>;

const FROZEN_AS_OF: &str = "2027-06-15T12:00:00Z";

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .unwrap()
        .with_timezone(&Utc)
}

fn canonical_tempdir(prefix: &str) -> Result<tempfile::TempDir, String> {
    let base = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| format!("canonicalize temp root: {error}"))?;
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base)
        .map_err(|error| format!("tempdir {prefix}: {error}"))
}

fn blake3_file_hex(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Ok(format!("blake3:{}", blake3::hash(&bytes).to_hex()))
}

fn load_schema(rel_path: &str) -> Result<Value, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel_path);
    let raw = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn run_isolated_ee_raw(
    iso_root: &Path,
    workspace: &Path,
    args: &[&str],
) -> Result<(i32, Output), String> {
    let mut command = crate::isolated_ee::isolated_ee_command(iso_root)?;
    let output = command
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .output()
        .map_err(|e| format!("spawn isolated ee {args:?}: {e}"))?;
    let code = output.status.code().unwrap_or(-1);
    Ok((code, output))
}

fn run_isolated_ee_json(
    iso_root: &Path,
    workspace: &Path,
    args: &[&str],
) -> Result<(i32, Value, Output), String> {
    let mut full_args = vec!["--json"];
    full_args.extend_from_slice(args);
    let (code, output) = run_isolated_ee_raw(iso_root, workspace, &full_args)?;
    let parsed: Value = serde_json::from_slice(&output.stdout).map_err(|e| {
        format!(
            "parse stdout JSON for {args:?} (exit={code}): {e}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    Ok((code, parsed, output))
}

fn remember_cli(
    iso_root: &Path,
    workspace: &Path,
    content: &str,
    kind: &str,
    level: &str,
    confidence: &str,
    source: Option<&str>,
) -> Result<String, String> {
    let mut args = vec![
        "remember",
        content,
        "--kind",
        kind,
        "--level",
        level,
        "--confidence",
        confidence,
        "--no-auto-link",
        "--no-propose-candidates",
    ];
    if let Some(src) = source {
        args.push("--source");
        args.push(src);
    }
    let (exit, body, _) = run_isolated_ee_json(iso_root, workspace, &args)?;
    if exit != 0 {
        return Err(format!("remember failed (exit={exit}): {body}"));
    }
    body.pointer("/data/memoryId")
        .or_else(|| body.pointer("/data/memory_id"))
        .or_else(|| body.pointer("/data/memory/id"))
        .or_else(|| body.pointer("/data/id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("remember missing memory id: {body}"))
}

fn base_search_options(workspace: &Path, query: &str, as_of: DateTime<Utc>) -> SearchOptions {
    SearchOptions {
        no_global: true,
        workspace_path: workspace.to_path_buf(),
        database_path: None,
        index_dir: None,
        query: query.to_owned(),
        limit: 10,
        speed: SpeedMode::Instant,
        explain: false,
        as_of: Some(as_of),
        include_tombstoned: false,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: Some(0.0),
        dedup_mode: SearchDedupMode::DocId,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        memory_scope: MemoryScope::Workspace,
        strict_scope: false,
    }
}

fn base_pack_options(workspace: &Path, query: &str, as_of: DateTime<Utc>) -> ContextPackOptions {
    let mut filters = QueryFilters::default();
    filters.temporal.as_of = Some(as_of);
    ContextPackOptions {
        no_global: true,
        task_paths: Vec::new(),
        workspace_path: workspace.to_path_buf(),
        database_path: None,
        index_dir: None,
        query: query.to_owned(),
        bead_id: None,
        speed: SpeedMode::Instant,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        filters,
        profile: None,
        max_tokens: Some(1200),
        candidate_pool: Some(50),
        max_results: None,
        include_tombstoned: false,
        as_of: Some(as_of),
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: Some(0.0),
        redaction_level: RedactionLevel::Minimal,
        memory_scope: MemoryScope::Workspace,
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: ee::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: ContextPackOutputOptions::for_profile(ContextPackOutputProfile::Standard)
            .with_resource_profile(PackResourceProfile::Standard),
        persist_pack: false,
        baseline_write: None,
        no_lod: false,
    }
}

fn extract_search_records(body: &Value) -> Vec<(String, String, Option<String>)> {
    body.pointer("/data/results")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let id = item
                        .get("docId")
                        .or_else(|| item.get("memoryId"))
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let content = item
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let provenance = item
                        .pointer("/provenance/uri")
                        .or_else(|| item.get("provenanceUri"))
                        .or_else(|| item.get("provenance").filter(|v| v.is_string()))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    (id, content, provenance)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_pack_items(body: &Value) -> Vec<(String, String, Vec<String>)> {
    body.pointer("/data/pack/items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    let id = item
                        .get("memoryId")
                        .or_else(|| item.get("evidenceSpanId"))
                        .or_else(|| item.get("ruleId"))
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let content = item
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let mut citations: Vec<String> = item
                        .get("citations")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .map(|c| {
                                    c.get("uri")
                                        .or_else(|| c.get("source"))
                                        .or_else(|| c.get("ref"))
                                        .and_then(Value::as_str)
                                        .map(ToOwned::to_owned)
                                        .unwrap_or_else(|| c.to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    if let Some(prov_entries) = item
                        .pointer("/provenance/entries")
                        .and_then(Value::as_array)
                    {
                        for entry in prov_entries {
                            if let Some(uri) = entry
                                .get("uri")
                                .or_else(|| entry.get("locator"))
                                .and_then(Value::as_str)
                            {
                                citations.push(uri.to_owned());
                            }
                        }
                    }
                    if let Some(prov) = item
                        .pointer("/provenance/uri")
                        .or_else(|| item.get("provenanceUri"))
                        .or_else(|| item.get("provenance").filter(|v| v.is_string()))
                        .and_then(Value::as_str)
                    {
                        citations.push(prov.to_owned());
                    }
                    citations.sort();
                    citations.dedup();
                    (id, content, citations)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_why_core(body: &Value) -> (String, String, Option<String>, Vec<String>) {
    let id = body
        .pointer("/data/memoryId")
        .or_else(|| body.pointer("/data/memory/id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let content = body
        .pointer("/data/content")
        .or_else(|| body.pointer("/data/memory/content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let provenance = body
        .pointer("/data/storage/provenanceUri")
        .or_else(|| body.pointer("/data/provenance/uri"))
        .or_else(|| body.pointer("/data/memory/provenanceUri"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let mut neighbors: Vec<String> = body
        .pointer("/data/links")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|n| {
                    n.get("linkedMemoryId")
                        .or_else(|| n.get("id"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    neighbors.sort();
    (id, content, provenance, neighbors)
}

#[test]
fn criterion_1_historical_snapshot_n_matches_contemporaneous_reference_after_n_plus_1_edits()
-> TestResult {
    let temp = canonical_tempdir("ee-105-c1-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&iso_root).map_err(|e| e.to_string())?;
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;

    let (init_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["init"])?;
    assert_eq!(init_exit, 0);

    // Seed generation N with three distinct memories + explicit graph link.
    let mem_alpha = remember_cli(
        &iso_root,
        &ws,
        "quasar checkpoint anchor protocol: alpha primary baseline verified at generation N",
        "decision",
        "semantic",
        "0.95",
        Some("file://docs/quasar-alpha.md#L10"),
    )?;
    let mem_beta = remember_cli(
        &iso_root,
        &ws,
        "quasar checkpoint anchor secondary note: beta follower detail at generation N",
        "fact",
        "semantic",
        "0.60",
        Some("file://docs/quasar-beta.md#L22"),
    )?;
    let mem_gamma = remember_cli(
        &iso_root,
        &ws,
        "quasar checkpoint anchor tertiary fallback: gamma reference at generation N",
        "fact",
        "semantic",
        "0.45",
        Some("file://docs/quasar-gamma.md#L30"),
    )?;

    let (link_exit, _, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "memory",
            "link",
            &mem_alpha,
            &mem_beta,
            "--relation",
            "supports",
            "--weight",
            "0.9",
        ],
    )?;
    assert_eq!(link_exit, 0);

    let (graph_exit, _, _) =
        run_isolated_ee_json(&iso_root, &ws, &["graph", "centrality-refresh"])?;
    assert_eq!(graph_exit, 0);
    let (idx_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["index", "rebuild"])?;
    assert_eq!(idx_exit, 0);

    // Capture generation N via CLI.
    let (cap_exit, cap_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["diag", "store-integrity", "--capture-snapshot"],
    )?;
    assert_eq!(cap_exit, 0, "capture snapshot must succeed: {cap_json}");
    let gen_n = cap_json
        .pointer("/data/snapshot/generation")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("missing captured snapshot generation: {cap_json}"))?;
    assert!(gen_n > 0, "captured generation must be positive");
    let captured_digest = cap_json
        .pointer("/data/snapshot/recordsDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing captured recordsDigest: {cap_json}"))?
        .to_owned();
    let db_path = ws.join(".ee").join("ee.db");
    let records_path = snapshot_generation_dir(&db_path, gen_n)
        .join("records")
        .join("ee.db");
    assert_eq!(blake3_file_hex(&records_path)?, captured_digest);

    // Capture contemporaneous references AT generation N across search, pack, and why.
    let query = "quasar checkpoint anchor";
    let (ref_search_exit, ref_search_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
        ],
    )?;
    assert_eq!(ref_search_exit, 0);
    let ref_search_records = extract_search_records(&ref_search_json);
    assert!(
        ref_search_records.len() >= 3
            && ref_search_records.iter().any(|(id, _, _)| id == &mem_alpha)
            && ref_search_records.iter().any(|(id, _, _)| id == &mem_beta)
            && ref_search_records.iter().any(|(id, _, _)| id == &mem_gamma),
        "contemporaneous search should return all 3 generation-N memories: {ref_search_records:?}"
    );

    let (ref_pack_exit, ref_pack_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--max-tokens",
            "1200",
        ],
    )?;
    assert_eq!(ref_pack_exit, 0);
    let ref_pack_items = extract_pack_items(&ref_pack_json);
    assert!(
        !ref_pack_items.is_empty(),
        "contemporaneous pack must return generation-N items: {ref_pack_json}"
    );

    let (ref_why_exit, ref_why_json, _) =
        run_isolated_ee_json(&iso_root, &ws, &["why", &mem_alpha])?;
    assert_eq!(ref_why_exit, 0);
    let ref_why_core = extract_why_core(&ref_why_json);
    assert_eq!(ref_why_core.0, mem_alpha);
    assert!(
        ref_why_core.1.contains("alpha primary baseline"),
        "unexpected ref why content: {ref_why_core:?}"
    );

    // Advance store to N+1: revise alpha (lower rank/different text), revise beta
    // (higher rank/repeated keywords), add a brand new N+1 memory, and refresh
    // live graph + search index.
    let (rev_alpha_exit, _, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "memory",
            "revise",
            &mem_alpha,
            "--content",
            "unrelated archive note after generation N+1 migration",
            "--confidence",
            "0.15",
        ],
    )?;
    assert_eq!(rev_alpha_exit, 0);

    let (rev_beta_exit, _, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "memory",
            "revise",
            &mem_beta,
            "--content",
            "quasar checkpoint anchor quasar checkpoint anchor OVERRIDDEN TOP AT N+1",
            "--confidence",
            "0.99",
        ],
    )?;
    assert_eq!(rev_beta_exit, 0);

    let mem_n_plus_1 = remember_cli(
        &iso_root,
        &ws,
        "quasar checkpoint anchor BRAND NEW N+1 ONLY RECORD NEVER IN GENERATION N",
        "decision",
        "semantic",
        "0.99",
        Some("file://docs/quasar-future-n-plus-1.md#L1"),
    )?;

    let (graph2_exit, _, _) =
        run_isolated_ee_json(&iso_root, &ws, &["graph", "centrality-refresh"])?;
    assert_eq!(graph2_exit, 0);
    let (idx2_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["index", "rebuild"])?;
    assert_eq!(idx2_exit, 0);

    // Confirm live store ACTUALLY mutated and now returns N+1 content & order.
    let (live_search_exit, live_search_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
        ],
    )?;
    assert_eq!(live_search_exit, 0);
    let live_search_records = extract_search_records(&live_search_json);
    assert!(
        live_search_records
            .iter()
            .any(|(id, content, _)| id == &mem_n_plus_1 || content.contains("N+1")),
        "live N+1 search must reflect N+1 mutations: {live_search_records:?}"
    );
    assert_ne!(
        live_search_records, ref_search_records,
        "live N+1 search must genuinely differ from contemporaneous N reference"
    );

    // Now query generation N via CLI `--read-fence snapshot:<N>` across search,
    // pack, and why, and assert exact parity with contemporaneous N references.
    let fence_arg = format!("snapshot:{gen_n}");
    let (snap_search_exit, snap_search_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(
        snap_search_exit, 0,
        "snapshot search failed: {snap_search_json}"
    );
    let search_schema = load_schema("docs/schemas/ee.search.v1.json")?;
    validate_json_schema_instance(&search_schema, &snap_search_json)
        .map_err(|e| format!("snapshot search schema mismatch: {e}"))?;
    assert_eq!(
        extract_search_records(&snap_search_json),
        ref_search_records,
        "Snapshot(N) search must match contemporaneous N records, provenance, and exact ordering"
    );
    assert_eq!(
        snap_search_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_coherent"))
    );
    assert_eq!(
        snap_search_json.pointer("/data/readFence/workspaceGeneration"),
        Some(&json!(gen_n))
    );
    assert_eq!(
        snap_search_json.pointer("/data/readFence/snapshotGeneration"),
        Some(&json!(gen_n))
    );
    assert_eq!(
        snap_search_json.pointer("/data/readFence/snapshotDigest"),
        Some(&json!(captured_digest))
    );

    let (snap_pack_exit, snap_pack_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--max-tokens",
            "1200",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(snap_pack_exit, 0, "snapshot pack failed: {snap_pack_json}");
    let pack_schema = load_schema("docs/schemas/ee.pack.v2.json")?;
    validate_json_schema_instance(&pack_schema, &snap_pack_json)
        .map_err(|e| format!("snapshot pack schema mismatch: {e}"))?;
    assert_eq!(
        extract_pack_items(&snap_pack_json),
        ref_pack_items,
        "Snapshot(N) pack must match contemporaneous N items, citations, and exact ordering"
    );
    assert_eq!(
        snap_pack_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_coherent"))
    );
    assert_eq!(
        snap_pack_json.pointer("/data/readFence/workspaceGeneration"),
        Some(&json!(gen_n))
    );

    let (snap_why_exit, snap_why_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["why", &mem_alpha, "--read-fence", &fence_arg],
    )?;
    assert_eq!(snap_why_exit, 0, "snapshot why failed: {snap_why_json}");
    assert_eq!(
        extract_why_core(&snap_why_json),
        ref_why_core,
        "Snapshot(N) why must return contemporaneous generation-N content, provenance, and graph neighbors"
    );
    assert_eq!(
        snap_why_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_coherent"))
    );
    assert_eq!(
        snap_why_json.pointer("/data/readFence/workspaceGeneration"),
        Some(&json!(gen_n))
    );

    // An N+1-only memory MUST NOT exist when reading Snapshot(N) via `why`.
    let (future_why_exit, future_why_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["why", &mem_n_plus_1, "--read-fence", &fence_arg],
    )?;
    assert_ne!(
        future_why_exit, 0,
        "N+1-only memory must not resolve under Snapshot(N): {future_why_json}"
    );

    // Library parity check across run_snapshot_search, run_snapshot_pack, run_snapshot_why.
    let resolve_opts = SnapshotResolveOptions {
        workspace_path: ws.clone(),
        database_path: Some(db_path.clone()),
        index_dir: None,
        requested_generation: gen_n,
        strict_read_fence: true,
        rebuild_policy: SnapshotRebuildPolicy::default(),
        evidence_scope: None,
    };
    let lib_search = run_snapshot_search(&SnapshotSearchOptions {
        resolve: resolve_opts.clone(),
        search: base_search_options(&ws, query, ts(FROZEN_AS_OF)),
    })
    .map_err(|e| format!("lib run_snapshot_search: {e}"))?;
    let lib_search_ids: Vec<String> = lib_search
        .report
        .results
        .iter()
        .map(|h| h.doc_id.clone())
        .collect();
    let ref_search_ids: Vec<String> = ref_search_records
        .iter()
        .map(|(id, _, _)| id.clone())
        .collect();
    assert_eq!(lib_search_ids, ref_search_ids);
    assert_eq!(lib_search.outcome.status, TypedOutcomeStatus::Observed);
    assert_eq!(lib_search.snapshot.requested_generation, gen_n);

    let lib_pack = run_snapshot_pack(&SnapshotPackOptions {
        resolve: resolve_opts.clone(),
        pack: base_pack_options(&ws, query, ts(FROZEN_AS_OF)),
        cursor_token: None,
        page_limit: None,
    })
    .map_err(|e| format!("lib run_snapshot_pack: {e}"))?;
    let lib_pack_ids: Vec<String> = lib_pack
        .response
        .data
        .pack
        .items
        .iter()
        .map(|item| item.memory_id.to_string())
        .collect();
    let ref_pack_ids: Vec<String> = ref_pack_items.iter().map(|(id, _, _)| id.clone()).collect();
    assert_eq!(lib_pack_ids, ref_pack_ids);
    assert!(!lib_pack_ids.contains(&mem_n_plus_1));

    let lib_why = run_snapshot_why(&SnapshotWhyOptions {
        resolve: resolve_opts.clone(),
        memory_id: mem_alpha.clone(),
        confidence_threshold: 0.7,
    })
    .map_err(|e| format!("lib run_snapshot_why: {e}"))?;
    assert_eq!(lib_why.report.memory_id, mem_alpha);
    assert!(
        lib_why
            .report
            .content
            .as_deref()
            .unwrap_or_default()
            .contains("alpha primary baseline")
    );

    let lib_future_why = run_snapshot_why(&SnapshotWhyOptions {
        resolve: resolve_opts,
        memory_id: mem_n_plus_1,
        confidence_threshold: 0.7,
    });
    assert!(
        matches!(lib_future_why, Err(SnapshotReadError::Domain(_))),
        "N+1-only memory must return NotFound via library run_snapshot_why"
    );

    // Immutable archive cut bytes must remain bit-for-bit identical after all reads.
    assert_eq!(blake3_file_hex(&records_path)?, captured_digest);

    Ok(())
}

#[test]
fn criterion_2_mixed_assets_reconstruct_or_refuse_and_compacted_cut_refuses_before_stream()
-> TestResult {
    let temp = canonical_tempdir("ee-105-c2-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&iso_root).map_err(|e| e.to_string())?;
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;

    let (init_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["init"])?;
    assert_eq!(init_exit, 0);

    let mem_one = remember_cli(
        &iso_root,
        &ws,
        "nebula turbine protocol: primary thermal limit 420K at cut N",
        "rule",
        "semantic",
        "0.92",
        Some("file://ops/nebula-thermal.md#L5"),
    )?;
    let mem_two = remember_cli(
        &iso_root,
        &ws,
        "nebula turbine protocol: secondary pressure valve inspection at cut N",
        "fact",
        "semantic",
        "0.80",
        Some("file://ops/nebula-valve.md#L12"),
    )?;
    let (link_exit, _, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "memory",
            "link",
            &mem_one,
            &mem_two,
            "--relation",
            "supports",
        ],
    )?;
    assert_eq!(link_exit, 0);
    let (graph_exit, _, _) =
        run_isolated_ee_json(&iso_root, &ws, &["graph", "centrality-refresh"])?;
    assert_eq!(graph_exit, 0);
    let (idx_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["index", "rebuild"])?;
    assert_eq!(idx_exit, 0);

    // Capture generation N and contemporaneous reference.
    let (cap_exit, cap_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["diag", "store-integrity", "--capture-snapshot"],
    )?;
    assert_eq!(cap_exit, 0);
    let gen_n = cap_json
        .pointer("/data/snapshot/generation")
        .and_then(Value::as_u64)
        .unwrap();
    let captured_digest = cap_json
        .pointer("/data/snapshot/recordsDigest")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();

    let query = "nebula turbine protocol";
    let (ref_pack_exit, ref_pack_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--max-tokens",
            "1200",
        ],
    )?;
    assert_eq!(ref_pack_exit, 0);
    let ref_pack_items = extract_pack_items(&ref_pack_json);
    assert!(ref_pack_items.len() >= 2);

    // Advance live store to N+1 so any mistaken fallback to live state is immediately caught.
    let mem_future = remember_cli(
        &iso_root,
        &ws,
        "nebula turbine protocol: CORRUPTING N+1 ENTRY MUST NEVER APPEAR IN CUT N",
        "rule",
        "semantic",
        "0.99",
        Some("file://ops/nebula-future.md#L1"),
    )?;
    let (idx2_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["index", "rebuild"])?;
    assert_eq!(idx2_exit, 0);

    // Deliberately MIX derived assets for generation N:
    //   - search index downgraded to OLDER generation (N - 1)
    //   - graph view stamped with NEWER generation (N + 1)
    //   - pack cache stamped with NEWER generation (N + 1)
    let db_path = ws.join(".ee").join("ee.db");
    let snap_dir = snapshot_generation_dir(&db_path, gen_n);
    let records_path = snap_dir.join("records").join("ee.db");

    let idx_meta_path = snap_dir.join("derived").join("index").join("meta.json");
    let mut idx_meta: Value =
        serde_json::from_str(&fs::read_to_string(&idx_meta_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    idx_meta["sourceGeneration"] = json!(gen_n.saturating_sub(1));
    fs::write(
        &idx_meta_path,
        serde_json::to_vec_pretty(&idx_meta).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    let graph_meta_path = snap_dir.join("derived").join("graph.json");
    let mut graph_meta: SnapshotGraphViewMeta =
        serde_json::from_str(&fs::read_to_string(&graph_meta_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    graph_meta.generation = gen_n + 1;
    fs::write(
        &graph_meta_path,
        serde_json::to_vec_pretty(&graph_meta).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    let cache_meta_path = snap_dir
        .join("derived")
        .join("pack_cache")
        .join("meta.json");
    let mut cache_meta: SnapshotPackCacheMeta =
        serde_json::from_str(&fs::read_to_string(&cache_meta_path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    cache_meta.generation = gen_n + 1;
    fs::write(
        &cache_meta_path,
        serde_json::to_vec_pretty(&cache_meta).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;

    // (a) When rebuild is DISALLOWED, mixed assets MUST fail closed with `RebuildDisallowed`.
    let disallowed = resolve_workspace_snapshot(&SnapshotResolveOptions {
        workspace_path: ws.clone(),
        database_path: Some(db_path.clone()),
        index_dir: None,
        requested_generation: gen_n,
        strict_read_fence: true,
        rebuild_policy: SnapshotRebuildPolicy::disallow(),
        evidence_scope: None,
    });
    let err_disallowed = disallowed.expect_err("mixed assets must refuse when rebuild disabled");
    assert_eq!(
        err_disallowed.reason,
        SnapshotRefusalReason::RebuildDisallowed
    );
    assert_eq!(
        err_disallowed.consistency.verdict,
        ConsistencyVerdict::SnapshotUnavailable {
            requested_generation: gen_n,
        }
    );

    // (b) When rebuild exceeds budget (`max_source_records = 0`), mixed assets MUST fail closed.
    let over_budget = resolve_workspace_snapshot(&SnapshotResolveOptions {
        workspace_path: ws.clone(),
        database_path: Some(db_path.clone()),
        index_dir: None,
        requested_generation: gen_n,
        strict_read_fence: true,
        rebuild_policy: SnapshotRebuildPolicy {
            allow_rebuild: true,
            max_source_records: 0,
            max_rebuild_bytes: 0,
        },
        evidence_scope: None,
    });
    let err_budget = over_budget.expect_err("mixed assets must refuse when over rebuild budget");
    assert_eq!(err_budget.reason, SnapshotRefusalReason::RebuildOverBudget);
    assert_eq!(
        err_budget.consistency.verdict,
        ConsistencyVerdict::SnapshotUnavailable {
            requested_generation: gen_n,
        }
    );

    // (c) When rebuild is permitted & affordable, CLI `pack` reconstructs exact
    // generation-N search index, graph, and pack_cache from eligible source records!
    let fence_arg = format!("snapshot:{gen_n}");
    let (rebuilt_pack_exit, rebuilt_pack_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--max-tokens",
            "1200",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(
        rebuilt_pack_exit, 0,
        "permitted reconstruction must succeed: {rebuilt_pack_json}"
    );
    assert_eq!(
        extract_pack_items(&rebuilt_pack_json),
        ref_pack_items,
        "reconstructed Snapshot(N) pack must match contemporaneous N items exactly"
    );
    assert!(
        !rebuilt_pack_json.to_string().contains(&mem_future),
        "N+1 entry must never leak into reconstructed Snapshot(N)"
    );
    let reconstructed_list: BTreeSet<String> = rebuilt_pack_json
        .pointer("/data/readFence/reconstructedAssets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    assert!(
        reconstructed_list.contains("search")
            && reconstructed_list.contains("graph")
            && reconstructed_list.contains("pack_cache"),
        "expected search, graph, and pack_cache reconstruction receipt; got {rebuilt_pack_json}"
    );
    assert_eq!(blake3_file_hex(&records_path)?, captured_digest);

    // Stream mode against the reconstructed Snapshot(N) must also succeed cleanly.
    let (stream_ok_exit, stream_ok_out) = run_isolated_ee_raw(
        &iso_root,
        &ws,
        &[
            "--json",
            "pack",
            query,
            "--stream",
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--max-tokens",
            "1200",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(
        stream_ok_exit,
        0,
        "snapshot pack --stream failed: stdout={} stderr={}",
        String::from_utf8_lossy(&stream_ok_out.stdout),
        String::from_utf8_lossy(&stream_ok_out.stderr)
    );
    let stream_ok_stdout = String::from_utf8_lossy(&stream_ok_out.stdout);
    assert!(
        stream_ok_stdout.contains("ee.pack.stream.v1"),
        "successful snapshot pack --stream must emit stream frames: {stream_ok_stdout}"
    );
    assert!(
        !stream_ok_stdout.contains(&mem_future),
        "N+1 entry must not appear in Snapshot(N) stream output"
    );

    // (d) Now COMPACT generation N via CLI and verify EVERY surface refuses
    // with `snapshot_unavailable` (`refusalReason: "compacted"`) BEFORE emitting
    // any partial stream frame or creating any output file!
    let gen_n_str = gen_n.to_string();
    let (compact_exit, compact_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["diag", "store-integrity", "--compact-snapshot", &gen_n_str],
    )?;
    assert_eq!(compact_exit, 0, "compact snapshot failed: {compact_json}");
    assert_eq!(
        compact_json.pointer("/data/snapshot/status"),
        Some(&json!("compacted"))
    );

    // `pack --stream` on compacted cut MUST refuse BEFORE emitting ANY stream frame!
    let (stream_ref_exit, stream_ref_out) = run_isolated_ee_raw(
        &iso_root,
        &ws,
        &[
            "--json",
            "pack",
            query,
            "--stream",
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(stream_ref_exit, 6, "compacted snapshot stream must exit 6");
    let stream_ref_stdout = String::from_utf8_lossy(&stream_ref_out.stdout);
    assert!(
        !stream_ref_stdout.contains("ee.pack.stream.v1"),
        "compacted refusal MUST happen before emitting any partial stream frame: {stream_ref_stdout}"
    );
    let stream_ref_lines: Vec<&str> = stream_ref_stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(
        stream_ref_lines.len(),
        1,
        "expected a single refusal JSON envelope, got: {stream_ref_stdout}"
    );
    let stream_ref_json: Value =
        serde_json::from_str(stream_ref_lines[0]).map_err(|e| e.to_string())?;
    assert_eq!(stream_ref_json.get("success"), Some(&json!(false)));
    assert_eq!(
        stream_ref_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_unavailable"))
    );
    assert_eq!(
        stream_ref_json.pointer("/data/readFence/refusalReason"),
        Some(&json!("compacted"))
    );
    assert_eq!(
        stream_ref_json.pointer("/degraded/0/code"),
        Some(&json!("snapshot_unavailable"))
    );

    // `pack --output` on compacted cut MUST refuse BEFORE creating the output file!
    let out_file = temp.path().join("never-created").join("pack.json");
    let out_file_str = out_file.to_string_lossy().to_string();
    let (out_ref_exit, out_ref_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            query,
            "--output",
            &out_file_str,
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(out_ref_exit, 6);
    assert_eq!(
        out_ref_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_unavailable"))
    );
    assert_eq!(
        out_ref_json.pointer("/data/readFence/refusalReason"),
        Some(&json!("compacted"))
    );
    assert!(
        !out_file.exists(),
        "compacted snapshot refusal must not create output file"
    );

    // `search` and `why` on compacted cut MUST also refuse with exit 6 and `snapshot_unavailable`.
    let (search_ref_exit, search_ref_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["search", query, "--read-fence", &fence_arg],
    )?;
    assert_eq!(search_ref_exit, 6);
    assert_eq!(
        search_ref_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_unavailable"))
    );
    assert_eq!(
        search_ref_json.pointer("/data/readFence/refusalReason"),
        Some(&json!("compacted"))
    );

    let (why_ref_exit, why_ref_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["why", &mem_one, "--read-fence", &fence_arg],
    )?;
    assert_eq!(why_ref_exit, 6);
    assert_eq!(
        why_ref_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_unavailable"))
    );
    assert_eq!(
        why_ref_json.pointer("/data/readFence/refusalReason"),
        Some(&json!("compacted"))
    );

    Ok(())
}

#[test]
fn criterion_3_mid_pagination_withdrawal_and_cross_scope_cursor_replay_reject_stale_grants()
-> TestResult {
    let temp = canonical_tempdir("ee-105-c3-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&iso_root).map_err(|e| e.to_string())?;
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;

    let (init_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["init"])?;
    assert_eq!(init_exit, 0);

    // Seed 4 matching memories including one bound to a withdrawable source URI
    // and one linked to a CASS session + evidence span.
    let restricted_source = "file://restricted/vault-runbook.md#L1-L40";
    let mem_pub_1 = remember_cli(
        &iso_root,
        &ws,
        "orion telemetry playbook entry one: public operational check alpha for paged verification with extended diagnostic narrative confirming steady baseline throughput across every primary checkpoint lane",
        "fact",
        "semantic",
        "0.95",
        Some("file://public/orion-1.md#L1"),
    )?;
    let mem_restricted = remember_cli(
        &iso_root,
        &ws,
        "orion telemetry playbook entry two: RESTRICTED VAULT SECRET RUNBOOK TOKEN_9911 containing confidential recovery credentials and privileged rotation instructions for isolated verification",
        "fact",
        "semantic",
        "0.92",
        Some(restricted_source),
    )?;
    let mem_session_backed = remember_cli(
        &iso_root,
        &ws,
        "orion telemetry playbook entry three: SESSION BACKED TRANSCRIPT DETAIL_8822 derived directly from an imported transcript session carrying operational trace excerpts for audit verification",
        "fact",
        "semantic",
        "0.90",
        Some("cass-session://sess_01ARZ3NDEKTSV4RRFFQ69G5FAV#L12"),
    )?;
    let mem_pub_4 = remember_cli(
        &iso_root,
        &ws,
        "orion telemetry playbook entry four: public operational check delta for paged verification with extended diagnostic narrative confirming clean deterministic replay across generation cuts",
        "fact",
        "semantic",
        "0.88",
        Some("file://public/orion-4.md#L1"),
    )?;

    // Attach a real CASS session + evidence span to `mem_session_backed` in the live store
    // BEFORE capturing generation N so we exercise durable #101 session exclusion too.
    let db_path = ws.join(".ee").join("ee.db");
    let workspace_id = {
        let conn = DbConnection::open_file(&db_path).map_err(|e| e.to_string())?;
        let ws_rows = conn.list_workspaces().map_err(|e| e.to_string())?;
        let ws_id = ws_rows
            .first()
            .ok_or("missing initialized workspace row")?
            .id
            .clone();
        let sess_id = "sess_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let span_id = "ev_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        conn.insert_session(
            sess_id,
            &CreateSessionInput {
                workspace_id: ws_id.clone(),
                cass_session_id: "cass-session-orion-105".to_owned(),
                source_path: Some("/var/sessions/orion-105.jsonl".to_owned()),
                agent_name: Some("test-agent".to_owned()),
                model: Some("test-model".to_owned()),
                started_at: Some(FROZEN_AS_OF.to_owned()),
                ended_at: Some(FROZEN_AS_OF.to_owned()),
                message_count: 2,
                token_count: Some(120),
                content_hash: format!("blake3:{}", blake3::hash(b"orion-session-105").to_hex()),
                metadata_json: None,
            },
        )
        .map_err(|e| format!("insert_session: {e}"))?;
        let span_excerpt = "orion telemetry session transcript excerpt";
        conn.insert_evidence_span(
            span_id,
            &CreateEvidenceSpanInput {
                workspace_id: ws_id.clone(),
                session_id: sess_id.to_owned(),
                memory_id: Some(mem_session_backed.clone()),
                producer_kind: EvidenceProducerKind::CassImport,
                cass_span_id: "span-orion-105".to_owned(),
                span_kind: "message".to_owned(),
                start_line: 1,
                end_line: 4,
                start_byte: Some(0),
                end_byte: Some(64),
                role: Some("assistant".to_owned()),
                excerpt: span_excerpt.to_owned(),
                content_hash: format!("blake3:{}", blake3::hash(span_excerpt.as_bytes()).to_hex()),
                metadata_json: None,
                inherited_redaction_classes: Vec::new(),
            },
        )
        .map_err(|e| format!("insert_evidence_span: {e}"))?;
        conn.wal_checkpoint(WalCheckpointMode::Truncate)
            .map_err(|e| e.to_string())?;
        ws_id
    };

    let (graph_exit, _, _) =
        run_isolated_ee_json(&iso_root, &ws, &["graph", "centrality-refresh"])?;
    assert_eq!(graph_exit, 0);
    let (idx_exit, _, _) = run_isolated_ee_json(&iso_root, &ws, &["index", "rebuild"])?;
    assert_eq!(idx_exit, 0);

    // Capture snapshot generation N.
    let (cap_exit, cap_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["diag", "store-integrity", "--capture-snapshot"],
    )?;
    assert_eq!(cap_exit, 0);
    let gen_n = cap_json
        .pointer("/data/snapshot/generation")
        .and_then(Value::as_u64)
        .unwrap();
    let captured_digest = cap_json
        .pointer("/data/snapshot/recordsDigest")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    let records_path = snapshot_generation_dir(&db_path, gen_n)
        .join("records")
        .join("ee.db");
    let fence_arg = format!("snapshot:{gen_n}");

    // ------------------------------------------------------------------
    // Part A: Paginated `ee pack --query-file` under Snapshot(N)
    // ------------------------------------------------------------------
    let query = "orion telemetry playbook";
    let qfile_page1 = temp.path().join("orion-page1.eeq.json");
    fs::write(
        &qfile_page1,
        serde_json::to_vec_pretty(&json!({
            "version": "ee.query.v1",
            "query": { "text": query },
            "asOf": FROZEN_AS_OF,
            "budget": { "maxTokens": 1200, "candidatePool": 50 },
            "pagination": { "limit": 2 },
            "output": { "profile": "balanced", "format": "json" }
        }))
        .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let qfile_page1_str = qfile_page1.to_string_lossy().to_string();

    let (p1_exit, p1_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            "--query-file",
            &qfile_page1_str,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(p1_exit, 0, "page 1 pack --query-file failed: {p1_json}");
    let p1_cursor = p1_json
        .pointer("/data/pagination/nextCursor")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("page 1 must emit nextCursor: {p1_json}"))?
        .to_owned();
    assert_eq!(
        p1_json.pointer("/data/pagination/hasMore"),
        Some(&json!(true))
    );

    let qfile_page2 = temp.path().join("orion-page2.eeq.json");
    fs::write(
        &qfile_page2,
        serde_json::to_vec_pretty(&json!({
            "version": "ee.query.v1",
            "query": { "text": query },
            "asOf": FROZEN_AS_OF,
            "budget": { "maxTokens": 1200, "candidatePool": 50 },
            "pagination": { "limit": 2, "cursor": p1_cursor },
            "output": { "profile": "balanced", "format": "json" }
        }))
        .map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let qfile_page2_str = qfile_page2.to_string_lossy().to_string();

    // A1. Replay page 1's cursor under ANOTHER SCOPE (`--memory-scope verified`) -> MUST REJECT!
    let (cross_scope_exit, cross_scope_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            "--query-file",
            &qfile_page2_str,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--memory-scope",
            "verified",
            "--no-global",
            "--read-only",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_ne!(
        cross_scope_exit, 0,
        "replaying cursor under different memory-scope must fail: {cross_scope_json}"
    );
    assert_eq!(
        cross_scope_json.pointer("/error/code"),
        Some(&json!("ERR_INVALID_CURSOR")),
        "expected ERR_INVALID_CURSOR on cross-scope replay: {cross_scope_json}"
    );

    // ------------------------------------------------------------------
    // Part B: Library `run_snapshot_pack` with explicit EvidenceScope
    // ------------------------------------------------------------------
    let scope_alpha = EvidenceScope::strict_embedded(
        workspace_id.clone(),
        Some("main".to_owned()),
        Some(gen_n),
        AuthorizedSources::local_resume(),
        "principal-alpha",
        EvidenceTimeCut::at(ts(FROZEN_AS_OF)),
    );
    let scope_beta = EvidenceScope::strict_embedded(
        workspace_id.clone(),
        Some("main".to_owned()),
        Some(gen_n),
        AuthorizedSources::local_resume(),
        "principal-beta",
        EvidenceTimeCut::at(ts(FROZEN_AS_OF)),
    );

    let lib_p1 = run_snapshot_pack(&SnapshotPackOptions {
        resolve: SnapshotResolveOptions {
            workspace_path: ws.clone(),
            database_path: Some(db_path.clone()),
            index_dir: None,
            requested_generation: gen_n,
            strict_read_fence: true,
            rebuild_policy: SnapshotRebuildPolicy::default(),
            evidence_scope: Some(scope_alpha.clone()),
        },
        pack: base_pack_options(&ws, query, ts(FROZEN_AS_OF)),
        cursor_token: None,
        page_limit: Some(2),
    })
    .map_err(|e| format!("lib page 1: {e}"))?;
    let lib_cursor = lib_p1
        .bound_next_cursor
        .clone()
        .ok_or("library page 1 must emit bound_next_cursor")?;

    // Replay library cursor under `scope_beta` (different principal) -> ScopeMismatch!
    let lib_cross_scope = run_snapshot_pack(&SnapshotPackOptions {
        resolve: SnapshotResolveOptions {
            workspace_path: ws.clone(),
            database_path: Some(db_path.clone()),
            index_dir: None,
            requested_generation: gen_n,
            strict_read_fence: true,
            rebuild_policy: SnapshotRebuildPolicy::default(),
            evidence_scope: Some(scope_beta),
        },
        pack: base_pack_options(&ws, query, ts(FROZEN_AS_OF)),
        cursor_token: Some(lib_cursor.clone()),
        page_limit: Some(2),
    });
    assert!(
        matches!(
            lib_cross_scope,
            Err(SnapshotPackError::CursorInvalid(
                PaginationCursorError::ScopeMismatch
            ))
        ),
        "replaying cursor under different EvidenceScope principal must fail with ScopeMismatch; got {lib_cross_scope:?}"
    );

    // ------------------------------------------------------------------
    // Part C: Governed `ee search --max-output-tokens` (`ee.cursor.v1`)
    // ------------------------------------------------------------------
    // Measure an unconstrained Snapshot(N) search payload size first so we choose
    // a ceiling guaranteed to truncate at least one trailing hit and emit a
    // real `ee.cursor.v1` continuation cursor.
    let (full_search_exit, full_search_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(full_search_exit, 0);
    let full_bytes = full_search_json.to_string().len();
    let target_budget_tokens = ((full_bytes / 4) * 2 / 3).max(150).to_string();

    let (gov_p1_exit, gov_p1_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-fence",
            &fence_arg,
            "--max-output-tokens",
            &target_budget_tokens,
        ],
    )?;
    assert_eq!(
        gov_p1_exit, 0,
        "governed search page 1 failed (budget={target_budget_tokens}): {gov_p1_json}"
    );
    let gov_cursor = gov_p1_json
        .get("degraded")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find_map(|entry| {
                entry
                    .pointer("/details/continuationCursor")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            })
        })
        .ok_or_else(|| {
            format!(
                "governed search with --max-output-tokens {target_budget_tokens} must emit details.continuationCursor: {gov_p1_json}"
            )
        })?;

    // Replaying `ee.cursor.v1` under another memory-scope MUST reject with
    // `cursor_invalid` and empty `data.results`!
    let (_gov_cross_exit, gov_cross_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "verified",
            "--no-global",
            "--read-fence",
            &fence_arg,
            "--max-output-tokens",
            &target_budget_tokens,
            "--cursor",
            &gov_cursor,
        ],
    )?;
    assert!(
        extract_search_records(&gov_cross_json).is_empty(),
        "governed ee.cursor.v1 replay under different memory-scope must emit zero results: {gov_cross_json}"
    );
    assert!(
        gov_cross_json
            .get("degraded")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr
                .iter()
                .any(|e| e.get("code") == Some(&json!("cursor_invalid")))),
        "governed ee.cursor.v1 replay under different scope must flag cursor_invalid: {gov_cross_json}"
    );

    // ------------------------------------------------------------------
    // Part D: WITHDRAW source access + exclude CASS session MID-PAGINATION!
    // ------------------------------------------------------------------
    withdraw_source_access(&SourceAccessWithdrawalOptions {
        workspace_path: ws.clone(),
        database_path: Some(db_path.clone()),
        kind: "source_uri".to_owned(),
        target: restricted_source.to_owned(),
        reason: "revoked mid-pagination during audit".to_owned(),
        actor: "security-officer".to_owned(),
    })
    .map_err(|e| format!("withdraw_source_access: {e}"))?;

    exclude_cass_session_durably(&EvidenceSessionExcludeOptions {
        workspace_path: &ws,
        database_path: Some(&db_path),
        target: EvidenceSessionTarget::SessionId("sess_01ARZ3NDEKTSV4RRFFQ69G5FAV"),
        reason: "session withdrawn mid-pagination",
        actor: Some("security-officer"),
        dry_run: false,
    })
    .map_err(|e| format!("exclude_cass_session_durably: {e}"))?;

    // D1. Replay CLI page 1's pre-withdrawal `PaginationCursor` under the
    //     EXACT SAME scope -> MUST REJECT (stale grant cannot survive withdrawal)!
    let (stale_cli_exit, stale_cli_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            "--query-file",
            &qfile_page2_str,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_ne!(
        stale_cli_exit, 0,
        "stale pre-withdrawal CLI pack cursor MUST be rejected: {stale_cli_json}"
    );
    assert_eq!(
        stale_cli_json.pointer("/error/code"),
        Some(&json!("ERR_INVALID_CURSOR")),
        "expected ERR_INVALID_CURSOR on mid-pagination withdrawal: {stale_cli_json}"
    );

    // D2. Replay library page 1's pre-withdrawal cursor under `scope_alpha`
    //     -> MUST REJECT with `AuthorizationRevoked`!
    let lib_stale = run_snapshot_pack(&SnapshotPackOptions {
        resolve: SnapshotResolveOptions {
            workspace_path: ws.clone(),
            database_path: Some(db_path.clone()),
            index_dir: None,
            requested_generation: gen_n,
            strict_read_fence: true,
            rebuild_policy: SnapshotRebuildPolicy::default(),
            evidence_scope: Some(scope_alpha.clone()),
        },
        pack: base_pack_options(&ws, query, ts(FROZEN_AS_OF)),
        cursor_token: Some(lib_cursor),
        page_limit: Some(2),
    });
    assert!(
        matches!(
            lib_stale,
            Err(SnapshotPackError::CursorInvalid(
                PaginationCursorError::AuthorizationRevoked
            ))
        ),
        "replaying pre-withdrawal cursor under original scope must fail with AuthorizationRevoked; got {lib_stale:?}"
    );

    // D3. Replay governed `ee.cursor.v1` search cursor after withdrawal
    //     under the EXACT SAME scope -> MUST reject with `cursor_invalid` and
    //     ZERO results (no stale grant accepted)!
    let (_gov_stale_exit, gov_stale_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-fence",
            &fence_arg,
            "--max-output-tokens",
            &target_budget_tokens,
            "--cursor",
            &gov_cursor,
        ],
    )?;
    assert!(
        extract_search_records(&gov_stale_json).is_empty(),
        "stale pre-withdrawal governed search cursor MUST emit zero results: {gov_stale_json}"
    );
    assert!(
        gov_stale_json
            .get("degraded")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr
                .iter()
                .any(|e| e.get("code") == Some(&json!("cursor_invalid")))),
        "stale pre-withdrawal governed search cursor MUST flag cursor_invalid: {gov_stale_json}"
    );

    // D4. Starting a fresh Snapshot(N) read AFTER withdrawal succeeds while
    //     enforcing PRESENT withdrawals across search, pack, and why — and
    //     leaving immutable `records/ee.db` untouched!
    let (post_search_exit, post_search_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "search",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(
        post_search_exit, 0,
        "post-withdrawal search failed: {post_search_json}"
    );
    let post_search_text = post_search_json.to_string();
    assert!(
        !post_search_text.contains("TOKEN_9911")
            && !post_search_text.contains(&mem_restricted)
            && !post_search_text.contains("DETAIL_8822")
            && !post_search_text.contains(&mem_session_backed),
        "withdrawn source URI and excluded CASS session MUST NOT appear in Snapshot(N) search: {post_search_text}"
    );
    assert!(
        post_search_text.contains(&mem_pub_1) && post_search_text.contains(&mem_pub_4),
        "eligible generation-N records must still be served after unrelated withdrawal: {post_search_text}"
    );

    let (post_pack_exit, post_pack_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "pack",
            query,
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--relevance-floor",
            "0.0",
            "--as-of",
            FROZEN_AS_OF,
            "--memory-scope",
            "workspace",
            "--no-global",
            "--read-only",
            "--max-tokens",
            "1200",
            "--read-fence",
            &fence_arg,
        ],
    )?;
    assert_eq!(
        post_pack_exit, 0,
        "post-withdrawal pack failed: {post_pack_json}"
    );
    let post_pack_text = post_pack_json.to_string();
    assert!(
        !post_pack_text.contains("TOKEN_9911")
            && !post_pack_text.contains(&mem_restricted)
            && !post_pack_text.contains("DETAIL_8822")
            && !post_pack_text.contains(&mem_session_backed),
        "withdrawn source URI and excluded CASS session MUST NOT appear in Snapshot(N) pack: {post_pack_text}"
    );
    assert!(
        post_pack_text.contains(&mem_pub_1) && post_pack_text.contains(&mem_pub_4),
        "eligible generation-N records must still be served in pack: {post_pack_text}"
    );

    // `why` against withdrawn or excluded memory under Snapshot(N) MUST refuse/not-found!
    let (why_withdrawn_exit, why_withdrawn_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["why", &mem_restricted, "--read-fence", &fence_arg],
    )?;
    assert_ne!(
        why_withdrawn_exit, 0,
        "withdrawn memory must not be explained under Snapshot(N): {why_withdrawn_json}"
    );
    let (why_excluded_exit, why_excluded_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["why", &mem_session_backed, "--read-fence", &fence_arg],
    )?;
    assert_ne!(
        why_excluded_exit, 0,
        "excluded session memory must not be explained under Snapshot(N): {why_excluded_json}"
    );

    // Immutable `records/ee.db` digest MUST remain untouched (withdrawals act on
    // derived views, never mutating the immutable archive cut).
    assert_eq!(blake3_file_hex(&records_path)?, captured_digest);

    // ------------------------------------------------------------------
    // Part E: Retained negative tests for unavailable snapshots alongside
    //         the working historical Snapshot(N) path!
    // ------------------------------------------------------------------
    let missing_fence = format!("snapshot:{}", gen_n + 99);
    for args in [
        vec!["search", query, "--read-fence", &missing_fence],
        vec!["pack", query, "--read-fence", &missing_fence],
        vec!["why", &mem_pub_1, "--read-fence", &missing_fence],
    ] {
        let (exit, body, _) = run_isolated_ee_json(&iso_root, &ws, &args)?;
        assert_eq!(
            exit, 6,
            "uncaptured snapshot {missing_fence} must exit 6 for {args:?}: {body}"
        );
        assert_eq!(
            body.pointer("/data/readFence/verdict"),
            Some(&json!("snapshot_unavailable"))
        );
        assert_eq!(
            body.pointer("/data/readFence/refusalReason"),
            Some(&json!("missing_cut"))
        );
        assert_eq!(
            body.pointer("/degraded/0/code"),
            Some(&json!("snapshot_unavailable"))
        );
    }

    let (missing_stream_exit, missing_stream_out) = run_isolated_ee_raw(
        &iso_root,
        &ws,
        &[
            "--json",
            "pack",
            query,
            "--stream",
            "--read-fence",
            &missing_fence,
        ],
    )?;
    assert_eq!(missing_stream_exit, 6);
    let missing_stream_stdout = String::from_utf8_lossy(&missing_stream_out.stdout);
    assert!(
        !missing_stream_stdout.contains("ee.pack.stream.v1"),
        "missing snapshot stream refusal must emit zero partial stream frames: {missing_stream_stdout}"
    );

    // `diag store-integrity --read-fence snapshot:<N>` certifies available cut N
    // and refuses uncaptured cut N+99.
    let (diag_ok_exit, diag_ok_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["diag", "store-integrity", "--read-fence", &fence_arg],
    )?;
    assert_eq!(
        diag_ok_exit, 0,
        "diag store-integrity on available cut failed: {diag_ok_json}"
    );
    assert_eq!(
        diag_ok_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_coherent"))
    );

    let (diag_miss_exit, diag_miss_json, _) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["diag", "store-integrity", "--read-fence", &missing_fence],
    )?;
    assert_eq!(
        diag_miss_exit, 6,
        "diag store-integrity on uncaptured cut must fail closed with exit 6: {diag_miss_json}"
    );
    assert_eq!(
        diag_miss_json.pointer("/data/readFence/verdict"),
        Some(&json!("snapshot_unavailable"))
    );
    assert_eq!(
        diag_miss_json.pointer("/data/readFence/snapshotGeneration"),
        Some(&json!(gen_n + 99))
    );

    Ok(())
}
