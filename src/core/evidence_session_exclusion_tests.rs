//! Acceptance tests for GH#101: durable, workspace-scoped CASS session exclusion
//! across restarts, reimports, extended transcripts, index rebuilds, concurrent
//! import races, crash-before/after-commit replay, L2/primer cache invalidation,
//! backup/recovery, proof selection, explanations, answer validation, previews,
//! one-time withdrawal preservation, and audited authorized restore.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use serde_json::json;

use super::*;
use crate::cass::CassClient;
use crate::cass::import::{CassImportOptions, ImportSessionStatus, import_cass_sessions};
use crate::cli::run as run_cli;
use crate::core::ask::{AskRequest, evaluate_ask, load_current_ask_corpus};
use crate::core::backup::{
    BackupCreateOptions, BackupRestoreOptions, create_backup, restore_backup_to_side_path,
};
use crate::core::context::{
    ContextPackOptions, ContextPackOutputOptions, explain_why_not_entity_default, run_context_pack,
    run_context_pack_with_performance,
};
use crate::core::index::{IndexRebuildOptions, rebuild_index_with_embedder};
use crate::core::primer::{PrimerFormat, PrimerSettings, primer_config_hash, run_primer};
use crate::core::search::{SearchDedupMode, SearchOptions, SearchSourceMode, run_search};
use crate::core::why::{WhyOptions, explain_memory};
use crate::db::{
    CreateMemoryInput, DbConnection, audit_actions, cass_session_source_identity_hash,
};
use crate::models::{
    EvidenceId, MemoryId, MemoryScope, ProcessExitCode, QueryFilters, RedactionLevel,
};
use crate::pack::{ContextPackProfile, ContextResponse, PackEntityRef};
use crate::search::{HashEmbedder, SpeedMode};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct FakeCassSessionSpec {
    source_path: PathBuf,
    lines: Vec<String>,
}

fn write_fake_cass_multi(
    binary: &Path,
    workspace: &Path,
    sessions: &[FakeCassSessionSpec],
    view_delay_ms: u64,
) -> TestResult {
    let sessions_json = json!({
        "sessions": sessions.iter().map(|spec| {
            let content_hash = blake3::hash(spec.lines.join("\n").as_bytes())
                .to_hex()
                .to_string();
            let modified = format!("2026-12-01T10:{:02}:00Z", spec.lines.len().min(59));
            json!({
                "path": spec.source_path.to_string_lossy(),
                "workspace": workspace.to_string_lossy(),
                "agent": "codex",
                "modified": modified,
                "message_count": spec.lines.len(),
                "token_count": spec.lines.len() * 16,
                "content_hash": content_hash,
            })
        }).collect::<Vec<_>>()
    });
    let sessions_file = binary.with_extension("sessions.json");
    fs::write(&sessions_file, serde_json::to_vec_pretty(&sessions_json)?)?;

    let views_dir = binary.with_extension("views");
    fs::create_dir_all(&views_dir)?;
    for spec in sessions {
        let view_lines: Vec<_> = spec
            .lines
            .iter()
            .enumerate()
            .map(|(i, text)| {
                let line_no = i + 1;
                json!({
                    "line": line_no,
                    "content": json!({
                        "type": "assistant",
                        "message": {
                            "role": "assistant",
                            "content": text,
                        }
                    }).to_string(),
                    "highlighted": line_no == 1,
                })
            })
            .collect();
        let view_json = json!({
            "path": spec.source_path.to_string_lossy(),
            "lines": view_lines,
            "total_lines": spec.lines.len(),
        });
        let key_hash = blake3::hash(spec.source_path.to_string_lossy().as_bytes())
            .to_hex()
            .to_string();
        fs::write(
            views_dir.join(format!("{key_hash}.json")),
            serde_json::to_vec_pretty(&view_json)?,
        )?;
    }

    let sleep_cmd = if view_delay_ms > 0 {
        let secs = format!("{}.{:03}", view_delay_ms / 1000, view_delay_ms % 1000);
        format!("sleep {secs}\n")
    } else {
        String::new()
    };

    let script = format!(
        r#"#!/bin/sh
set -eu
cmd="${{1:-}}"
shift || true
case "$cmd" in
  sessions)
    cat '{sessions_file}'
    ;;
  view)
    {sleep_cmd}
    python3 - '{views_dir}' "$@" <<'PY'
import json, os, sys
views_dir = sys.argv[1]
args = sys.argv[2:]
target = None
target_line = 1
context = 64
i = 0
while i < len(args):
    a = args[i]
    if a in ("-n", "--line") and i + 1 < len(args):
        target_line = int(args[i + 1])
        i += 2
    elif a in ("-C", "--context") and i + 1 < len(args):
        context = int(args[i + 1])
        i += 2
    elif a.startswith("-"):
        i += 1
    else:
        target = a
        i += 1
if not target:
    sys.stderr.write("missing view target path\n")
    sys.exit(2)
for name in sorted(os.listdir(views_dir)):
    full = os.path.join(views_dir, name)
    with open(full, "r", encoding="utf-8") as fh:
        data = json.load(fh)
    if data.get("path") == target:
        all_lines = data["lines"]
        first = max(1, target_line - context)
        last = min(len(all_lines), target_line + context)
        sliced = [entry for entry in all_lines if first <= entry["line"] <= last]
        out = {{
            "path": target,
            "target_line": target_line,
            "context": context,
            "lines": sliced,
            "total_lines": len(all_lines),
        }}
        sys.stdout.write(json.dumps(out))
        sys.exit(0)
sys.stderr.write("unknown session path: " + target + "\n")
sys.exit(1)
PY
    ;;
  *)
    echo "unsupported fake cass command: $cmd" >&2
    exit 2
    ;;
esac
"#,
        sessions_file = sessions_file.display(),
        views_dir = views_dir.display(),
        sleep_cmd = sleep_cmd,
    );
    fs::write(binary, script)?;
    fs::set_permissions(binary, fs::Permissions::from_mode(0o755))?;
    Ok(())
}

fn dir_file_bytes(dir: &Path) -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() {
            out.insert(path.clone(), fs::read(path)?);
        }
    }
    Ok(out)
}

fn test_search_options(
    workspace: &Path,
    database: &Path,
    index_dir: &Path,
    query: &str,
) -> SearchOptions {
    SearchOptions {
        no_global: true,
        workspace_path: workspace.to_path_buf(),
        database_path: Some(database.to_path_buf()),
        index_dir: Some(index_dir.to_path_buf()),
        query: query.to_owned(),
        limit: 10,
        speed: SpeedMode::Default,
        explain: false,
        as_of: None,
        include_tombstoned: false,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: Some(0.0),
        dedup_mode: SearchDedupMode::DocId,
        source_mode: SearchSourceMode::Hybrid,
        strict_source_mode: false,
        memory_scope: MemoryScope::Swarm,
        strict_scope: false,
    }
}

fn test_pack_options(
    workspace: &Path,
    database: &Path,
    index_dir: &Path,
    query: &str,
) -> ContextPackOptions {
    ContextPackOptions {
        bead_id: None,
        task_paths: Vec::new(),
        workspace_path: workspace.to_path_buf(),
        database_path: Some(database.to_path_buf()),
        index_dir: Some(index_dir.to_path_buf()),
        query: query.to_owned(),
        speed: SpeedMode::Default,
        source_mode: SearchSourceMode::Hybrid,
        strict_source_mode: false,
        filters: QueryFilters::default(),
        profile: Some(ContextPackProfile::Balanced),
        max_tokens: Some(1200),
        candidate_pool: Some(20),
        max_results: None,
        include_tombstoned: false,
        as_of: None,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: Some(0.0),
        redaction_level: RedactionLevel::Minimal,
        memory_scope: MemoryScope::Swarm,
        no_global: true,
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: crate::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: ContextPackOutputOptions::default(),
        persist_pack: true,
        baseline_write: None,
        no_lod: false,
    }
}

fn test_primer_settings() -> PrimerSettings {
    PrimerSettings {
        budget_tokens: 2000,
        format: PrimerFormat::Markdown,
        config_hash: primer_config_hash(2000, true, false),
        redact_secrets: true,
        keyword_gate_value_only: false,
        global_lane_enabled: false,
    }
}

fn context_response_dump(response: &ContextResponse) -> String {
    format!(
        "{}\n{}\n{:?}",
        response.cached_json.as_deref().unwrap_or(""),
        response.data.finalized_text.as_deref().unwrap_or(""),
        response.data.pack
    )
}

#[test]
fn acceptance_1_similar_sessions_durable_exclusion_survives_restart_reimport_extension_and_rebuild()
-> TestResult {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("workspace");
    let bin_dir = root.path().join("bin");
    let sessions_dir = root.path().join("cass_sessions");
    let database = workspace.join(".ee").join("ee.db");
    let index_dir = workspace.join(".ee").join("index");
    fs::create_dir_all(&workspace)?;
    fs::create_dir_all(&bin_dir)?;
    fs::create_dir_all(&sessions_dir)?;

    let session_a_path = sessions_dir.join("release-audit.jsonl");
    let session_b_path = sessions_dir.join("release-audit-2.jsonl");
    fs::write(&session_a_path, "{}\n")?;
    fs::write(&session_b_path, "{}\n")?;

    let binary = bin_dir.join("cass");
    write_fake_cass_multi(
        &binary,
        &workspace,
        &[
            FakeCassSessionSpec {
                source_path: session_a_path.clone(),
                lines: vec![
                    "Quasar release checkpoint requires signing alpha-quasar-sentinel manifests."
                        .to_owned(),
                ],
            },
            FakeCassSessionSpec {
                source_path: session_b_path.clone(),
                lines: vec![
                    "Pulsar release checkpoint requires verifying beta-pulsar-companion digests."
                        .to_owned(),
                ],
            },
        ],
        0,
    )?;

    let client = CassClient::with_binary(binary.clone()).with_timeout(Duration::from_secs(10));
    let import_opts = CassImportOptions {
        workspace_path: workspace.clone(),
        database_path: Some(database.clone()),
        limit: 10,
        since: None,
        dry_run: false,
        include_spans: true,
    };

    // 1. Initial import of both similar-named sessions.
    let first = import_cass_sessions(&client, &import_opts)?;
    assert_eq!(first.sessions_imported, 2);
    assert_eq!(first.spans_imported, 2);
    let session_a_id = first
        .sessions
        .iter()
        .find(|s| s.source_path == session_a_path.to_string_lossy())
        .and_then(|s| s.session_id.clone())
        .ok_or("session A id")?;
    let session_b_id = first
        .sessions
        .iter()
        .find(|s| s.source_path == session_b_path.to_string_lossy())
        .and_then(|s| s.session_id.clone())
        .ok_or("session B id")?;
    assert_ne!(session_a_id, session_b_id);

    // Build initial index and verify both sessions appear before exclusion.
    let initial_rebuild = rebuild_index_with_embedder(
        &IndexRebuildOptions {
            workspace_path: workspace.clone(),
            database_path: Some(database.clone()),
            index_dir: Some(index_dir.clone()),
            dry_run: false,
        },
        std::sync::Arc::new(HashEmbedder::default_256()),
    )?;
    assert_eq!(initial_rebuild.sessions_indexed, 2);

    let (workspace_id, span_a_id, span_b_id) = {
        let db = DbConnection::open_file_read_only(&database)?;
        let ws = db.list_workspaces()?.pop().ok_or("workspace")?;
        let spans_a = db.list_evidence_spans_for_session(&session_a_id)?;
        let spans_b = db.list_evidence_spans_for_session(&session_b_id)?;
        assert_eq!(spans_a.len(), 1);
        assert_eq!(spans_b.len(), 1);
        (ws.id, spans_a[0].id.clone(), spans_b[0].id.clone())
    };

    // 2. Durably exclude ONLY session A (not similar-named session B).
    let exclude_report = exclude_cass_session_durably(&EvidenceSessionExcludeOptions {
        workspace_path: &workspace,
        database_path: Some(&database),
        target: EvidenceSessionTarget::SessionId(&session_a_id),
        reason: "Exclude private audit session release-audit from future memory.",
        actor: Some("security-operator"),
        dry_run: false,
    })?;
    assert_eq!(exclude_report.schema, EVIDENCE_SESSION_EXCLUDE_SCHEMA_V1);
    assert_eq!(exclude_report.status, "excluded");
    assert!(
        exclude_report.persisted && exclude_report.changed && exclude_report.exclusion_persisted
    );
    assert_eq!(exclude_report.withdrawn_count, 1);
    assert_eq!(
        exclude_report.source_identity_hash,
        cass_session_source_identity_hash(&session_a_path.to_string_lossy())
    );
    assert!(exclude_report.audit_id.is_some());
    assert!(exclude_report.index_job_id.is_some());

    // 3. Even BEFORE index rebuild, live admission excludes session A from search,
    // explanations (ev_ and result:sess_), why-not, proofs, and answer validation.
    let pre_rebuild_search = run_search(&test_search_options(
        &workspace,
        &database,
        &index_dir,
        "alpha-quasar-sentinel",
    ))?;
    assert!(
        pre_rebuild_search
            .results
            .iter()
            .all(|hit| hit.doc_id != span_a_id && hit.doc_id != session_a_id),
        "excluded session A must never appear in live search hits even before index rebuild"
    );

    let why_ev_a = explain_memory(&WhyOptions {
        database_path: &database,
        memory_id: &span_a_id,
        confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
    });
    assert!(
        !why_ev_a.found,
        "excluded evidence span must be withheld from ee why"
    );

    let why_sess_a = explain_memory(&WhyOptions {
        database_path: &database,
        memory_id: &format!("result:{session_a_id}"),
        confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
    });
    let sess_a_storage = why_sess_a
        .storage
        .as_ref()
        .ok_or("why_sess_a storage explanation")?;
    assert_ne!(
        sess_a_storage.provenance_uri.as_deref(),
        Some(format!("cass-session://{session_a_id}").as_str()),
        "excluded session must not expose cass-session:// provenance via ee why result:sess_*"
    );
    assert_eq!(
        sess_a_storage.created_at, "unknown",
        "excluded session timestamps must not leak via ee why result:sess_*"
    );
    assert!(
        sess_a_storage.valid_from.is_none() && sess_a_storage.valid_to.is_none(),
        "excluded session validity window must not leak via ee why result:sess_*"
    );
    assert_eq!(
        sess_a_storage.trust_class, "search_document",
        "excluded session must be indistinguishable from an absent session in ee why"
    );

    let why_not_a = explain_why_not_entity_default(
        &test_pack_options(&workspace, &database, &index_dir, "alpha-quasar-sentinel"),
        PackEntityRef::EvidenceSpan(span_a_id.parse::<EvidenceId>()?),
    )?;
    let why_not_json = serde_json::to_string(&why_not_a)?;
    assert!(
        !why_not_json.contains("alpha-quasar-sentinel"),
        "excluded transcript text must stay out of why-not explanations"
    );

    // Answer validation (`ask`): excluded session A cannot answer, eligible session B can.
    {
        let db = DbConnection::open_file_read_only(&database)?;
        let corpus = load_current_ask_corpus(&db, &workspace_id, Utc::now())?;
        assert!(
            corpus
                .candidates
                .iter()
                .all(|candidate| candidate.memory_id != span_a_id),
            "excluded session A span must be withheld from ask corpus"
        );
        assert!(
            corpus
                .candidates
                .iter()
                .any(|candidate| candidate.memory_id == span_b_id),
            "eligible session B span must remain admitted in ask corpus"
        );
        let ask_a = evaluate_ask(
            &AskRequest {
                question: "What does alpha-quasar-sentinel require?".to_owned(),
                min_confidence: 0.2,
                contradictions: corpus.contradictions.clone(),
                native_sources: corpus.native_sources.clone(),
                evidence_harmful_counts: corpus.evidence_harmful_counts.clone(),
                ..AskRequest::default()
            },
            &corpus.candidates,
        );
        assert!(ask_a.abstained && ask_a.citations.is_empty());

        let ask_b = evaluate_ask(
            &AskRequest {
                question: "What does beta-pulsar-companion require?".to_owned(),
                min_confidence: 0.2,
                contradictions: corpus.contradictions.clone(),
                native_sources: corpus.native_sources.clone(),
                evidence_harmful_counts: corpus.evidence_harmful_counts.clone(),
                ..AskRequest::default()
            },
            &corpus.candidates,
        );
        assert!(!ask_b.abstained, "ask_b unexpectedly abstained: {ask_b:?}");
        assert!(
            ask_b
                .citations
                .iter()
                .any(|citation| citation.memory_id == span_b_id)
        );

        let proofs_a = crate::core::incident_card::proof::session_proofs(
            &db,
            &workspace_id,
            None,
            &session_a_id,
        )?;
        assert!(proofs_a.claims.is_empty());
    }

    // 4. Simulate restart and reimport the SAME transcript -> session A is Excluded.
    let reimport_same = import_cass_sessions(&client, &import_opts)?;
    assert_eq!(reimport_same.sessions_imported, 0);
    let rep_a_same = reimport_same
        .sessions
        .iter()
        .find(|s| s.source_path == session_a_path.to_string_lossy())
        .ok_or("session A report on same reimport")?;
    assert_eq!(rep_a_same.status, ImportSessionStatus::Excluded);
    assert_eq!(rep_a_same.spans_imported, 0);

    // 5. Extend BOTH transcripts with new lines and reimport -> session A stays Excluded
    // (new line never imported), while similar-named session B imports its extended line!
    write_fake_cass_multi(
        &binary,
        &workspace,
        &[
            FakeCassSessionSpec {
                source_path: session_a_path.clone(),
                lines: vec![
                    "Quasar release checkpoint requires signing alpha-quasar-sentinel manifests."
                        .to_owned(),
                    "Extended secret-adjacent line alpha-quasar-extended-canary must never enter."
                        .to_owned(),
                ],
            },
            FakeCassSessionSpec {
                source_path: session_b_path.clone(),
                lines: vec![
                    "Pulsar release checkpoint requires verifying beta-pulsar-companion digests."
                        .to_owned(),
                    "Extended eligible line beta-pulsar-extended-ok should enter cleanly."
                        .to_owned(),
                ],
            },
        ],
        0,
    )?;

    let reimport_extended = import_cass_sessions(&client, &import_opts)?;
    assert_eq!(reimport_extended.sessions_imported, 1);
    assert_eq!(reimport_extended.spans_imported, 1);
    let rep_a_ext = reimport_extended
        .sessions
        .iter()
        .find(|s| s.source_path == session_a_path.to_string_lossy())
        .ok_or("session A extended report")?;
    let rep_b_ext = reimport_extended
        .sessions
        .iter()
        .find(|s| s.source_path == session_b_path.to_string_lossy())
        .ok_or("session B extended report")?;
    assert_eq!(rep_a_ext.status, ImportSessionStatus::Excluded);
    assert_eq!(rep_a_ext.spans_imported, 0);
    assert_eq!(rep_b_ext.status, ImportSessionStatus::Imported);
    assert_eq!(rep_b_ext.spans_imported, 1);

    // Verify DB never stored the extended line of session A, and DID store session B's line 2.
    {
        let db = DbConnection::open_file_read_only(&database)?;
        let spans_a = db.list_evidence_spans_for_session(&session_a_id)?;
        assert_eq!(
            spans_a.len(),
            1,
            "extended line must not be written for excluded session A"
        );
        let spans_b = db.list_evidence_spans_for_session(&session_b_id)?;
        assert_eq!(
            spans_b.len(),
            2,
            "extended line must be written for eligible session B"
        );
        assert!(
            db.list_search_admitted_evidence_spans_for_session(&workspace_id, &session_a_id)?
                .is_empty()
        );
        assert_eq!(
            db.list_search_admitted_evidence_spans_for_session(&workspace_id, &session_b_id)?
                .len(),
            2
        );
    }

    // 6. Rebuild indexes and verify ONLY eligible session B records are indexed & returned.
    let rebuilt = rebuild_index_with_embedder(
        &IndexRebuildOptions {
            workspace_path: workspace.clone(),
            database_path: Some(database.clone()),
            index_dir: Some(index_dir.clone()),
            dry_run: false,
        },
        std::sync::Arc::new(HashEmbedder::default_256()),
    )?;
    assert_eq!(
        rebuilt.sessions_indexed, 1,
        "only eligible session B is indexed"
    );

    let search_a = run_search(&test_search_options(
        &workspace,
        &database,
        &index_dir,
        "alpha-quasar-sentinel alpha-quasar-extended-canary",
    ))?;
    assert!(
        search_a
            .results
            .iter()
            .all(|hit| hit.doc_id != span_a_id && hit.doc_id != session_a_id)
    );

    let search_b = run_search(&test_search_options(
        &workspace,
        &database,
        &index_dir,
        "beta-pulsar-extended-ok",
    ))?;
    assert!(
        !search_b.results.is_empty(),
        "eligible session B extended line must be returned after rebuild"
    );

    let pack = run_context_pack(&test_pack_options(
        &workspace,
        &database,
        &index_dir,
        "release checkpoint pulsar quasar",
    ))?;
    let pack_dump = context_response_dump(&pack);
    assert!(!pack_dump.contains("alpha-quasar-sentinel"));
    assert!(!pack_dump.contains("alpha-quasar-extended-canary"));
    assert!(
        pack_dump.contains("beta-pulsar-companion")
            || pack_dump.contains("beta-pulsar-extended-ok")
    );

    // Compare the same read-only request with and without the outer pack
    // transaction. Search always holds its own view during admission. Only
    // a borrowed view can still authorize reuse when packing begins.
    let mut options = test_pack_options(
        &workspace,
        &database,
        &index_dir,
        "release checkpoint pulsar quasar",
    );
    options.persist_pack = false;
    options.as_of = Some(Utc::now() + chrono::Duration::minutes(1));
    let read_pack = |pinned: bool| -> Result<_, crate::core::context::ContextPackError> {
        let (run, queries) = crate::db::capture_query_sql_for_test(|| {
            run_context_pack_with_performance(&options, "pack")
        });
        let run = run?;
        assert_eq!(
            run.performance["data"]["dbReads"]["readSnapshot"]["pinned"],
            pinned
        );
        assert!(run.response.data.ledger_pack_id.is_none());
        let batches = queries
            .iter()
            .filter(|sql| sql.contains("FROM evidence_spans e WHERE e.id IN"))
            .count();
        Ok((run.response, batches))
    };
    let (pinned, pinned_batches) = read_pack(true)?;
    {
        use std::io::Write;
        let mut config = fs::File::create_new(workspace.join(".ee/config.toml"))?;
        config.write_all(b"[storage.read_pool]\npin_snapshot = false\n")?;
    }
    let (unpinned, unpinned_batches) = read_pack(false)?;
    assert_eq!((pinned_batches, unpinned_batches), (1, 2));
    assert!(pinned.data.pack.hash.is_some());
    assert_eq!(pinned.data.pack.hash, unpinned.data.pack.hash);
    assert_eq!(pinned.data.pack.items, unpinned.data.pack.items);
    for response in [&pinned, &unpinned] {
        let dump = context_response_dump(response);
        assert!(dump.contains("beta-pulsar-companion") || dump.contains("beta-pulsar-extended-ok"));
        assert!(!dump.contains("alpha-quasar-sentinel"));
        assert!(!dump.contains("alpha-quasar-extended-canary"));
    }

    Ok(())
}

// Reproduce a long-lived process that previously ran a semantic search.
// Keep the model deterministic and independent of downloads or test order.
#[cfg(feature = "lexical-bm25")]
fn install_prior_semantic_backend() {
    use crate::search::{Embedder, EmbedderStack};
    use frankensearch::core::generation::EmbeddingIdentityBundleV1;

    struct PriorModel(HashEmbedder);

    impl Embedder for PriorModel {
        fn embed<'a>(
            &'a self,
            cx: &'a asupersync::Cx,
            text: &'a str,
        ) -> frankensearch::SearchFuture<'a, Vec<f32>> {
            self.0.embed(cx, text)
        }

        fn identity(&self) -> frankensearch::SearchResult<&EmbeddingIdentityBundleV1> {
            self.0.identity()
        }

        fn dimension(&self) -> usize {
            self.0.dimension()
        }

        fn id(&self) -> &str {
            self.0.id()
        }

        fn model_name(&self) -> &str {
            self.0.model_name()
        }

        fn is_semantic(&self) -> bool {
            true
        }

        fn category(&self) -> frankensearch::core::traits::ModelCategory {
            self.0.category()
        }
    }

    crate::core::index::install_test_process_embedder(EmbedderStack::from_parts(
        std::sync::Arc::new(PriorModel(HashEmbedder::default_256())),
        None,
    ));
}

#[test]
fn acceptance_2_race_import_with_exclusion_crash_rollback_cache_and_recovery() -> TestResult {
    // An existing global store makes --no-global emit an advisory, which
    // correctly bypasses L2 replay. Give this case its own home and cache
    // without changing the environment of other tests in this process.
    const CHILD: &str = "EE_TEST_SESSION_EXCLUSION_CACHE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let temp = tempfile::tempdir()?;
        let home = temp.path().canonicalize()?;
        let child = std::process::Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("core::evidence::session::exclusion_tests::acceptance_2_race_import_with_exclusion_crash_rollback_cache_and_recovery")
            .current_dir(&home)
            .env_clear()
            .envs(
                ["PATH", "TMPDIR", "LD_LIBRARY_PATH", "DYLD_FALLBACK_LIBRARY_PATH"]
                    .into_iter()
                    .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
            )
            .env(CHILD, "1")
            .env("HOME", &home)
            .env("XDG_DATA_HOME", home.join("data"))
            .env("EE_L2_PACK_CACHE_DIR", home.join("pack-l2"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .output()?;
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success()
                && stdout.lines().any(|line| {
                    line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;")
                }),
            "isolated exclusion case did not pass ({})\n{stdout}\n{}",
            child.status,
            String::from_utf8_lossy(&child.stderr)
        );
        return Ok(());
    }

    #[cfg(feature = "lexical-bm25")]
    install_prior_semantic_backend();

    // --- Part A: Race an in-flight import against durable exclusion on two OS threads ---
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("workspace");
    let bin_dir = root.path().join("bin");
    let sessions_dir = root.path().join("cass_sessions");
    let database = workspace.join(".ee").join("ee.db");
    let index_dir = workspace.join(".ee").join("index");
    fs::create_dir_all(workspace.join(".ee"))?;
    fs::create_dir_all(&bin_dir)?;
    fs::create_dir_all(&sessions_dir)?;

    let raced_path = sessions_dir.join("raced-session.jsonl");
    fs::write(&raced_path, "{}\n")?;
    let binary = bin_dir.join("cass");
    // Seed DB & workspace first so both threads contend on the same migrated store.
    let workspace_id = {
        let db = DbConnection::open_file(&database)?;
        db.migrate()?;
        let ws_id = crate::models::WorkspaceId::now().to_string();
        db.insert_workspace(
            &ws_id,
            &crate::db::CreateWorkspaceInput {
                path: workspace.to_string_lossy().into_owned(),
                name: Some("race-workspace".to_owned()),
            },
        )?;
        db.close()?;
        ws_id
    };

    write_fake_cass_multi(
        &binary,
        &workspace,
        &[FakeCassSessionSpec {
            source_path: raced_path.clone(),
            lines: vec![
                "Raced transcript canary raced-omega-token must be ordered cleanly.".to_owned(),
            ],
        }],
        120,
    )?;

    let raced_source_str = raced_path.to_string_lossy().into_owned();
    std::thread::scope(|scope| -> TestResult {
        let ws_imp = workspace.clone();
        let db_imp = database.clone();
        let bin_imp = binary.clone();
        let importer = scope.spawn(move || {
            let client = CassClient::with_binary(bin_imp).with_timeout(Duration::from_secs(15));
            import_cass_sessions(
                &client,
                &CassImportOptions {
                    workspace_path: ws_imp,
                    database_path: Some(db_imp),
                    limit: 10,
                    since: None,
                    dry_run: false,
                    include_spans: true,
                },
            )
        });

        // Wait slightly so the importer passes pre-view check and is mid-`cass view`,
        // forcing transactional ordering on the DB write fence.
        std::thread::sleep(Duration::from_millis(40));
        let exclusion = exclude_cass_session_durably(&EvidenceSessionExcludeOptions {
            workspace_path: &workspace,
            database_path: Some(&database),
            target: EvidenceSessionTarget::SourcePath(&raced_source_str),
            reason: "Concurrent durable exclusion during in-flight import.",
            actor: Some("race-operator"),
            dry_run: false,
        })?;
        assert_eq!(exclusion.status, "excluded");
        assert!(exclusion.persisted);

        let import_report = importer.join().map_err(|_| "importer thread panicked")??;
        // Regardless of which transaction won the write lock first, final durable state
        // MUST have the exclusion active and ZERO admitted spans for the raced session!
        let _ = import_report;
        Ok(())
    })?;

    {
        let db = DbConnection::open_file_read_only(&database)?;
        let raced_session_id =
            crate::cass::import::stable_session_id(&workspace_id, &raced_source_str);
        assert!(db.is_cass_session_excluded(
            &workspace_id,
            &raced_session_id,
            Some(&cass_session_source_identity_hash(&raced_source_str)),
        )?);
        assert!(
            db.list_search_admitted_evidence_spans_for_session(&workspace_id, &raced_session_id)?
                .is_empty(),
            "raced session must have zero admitted spans after concurrent exclusion"
        );
    }

    // Replaying the import after the race must stay Excluded.
    let replay_after_race = import_cass_sessions(
        &CassClient::with_binary(binary.clone()).with_timeout(Duration::from_secs(10)),
        &CassImportOptions {
            workspace_path: workspace.clone(),
            database_path: Some(database.clone()),
            limit: 10,
            since: None,
            dry_run: false,
            include_spans: true,
        },
    )?;
    assert_eq!(replay_after_race.sessions_imported, 0);
    assert_eq!(
        replay_after_race.sessions[0].status,
        ImportSessionStatus::Excluded
    );

    // --- Part B: Crash-before-commit rollback, crash-after-commit stale L2/primer cache, & backup recovery ---
    let cache_session_path = sessions_dir.join("cached-session.jsonl");
    fs::write(&cache_session_path, "{}\n")?;
    write_fake_cass_multi(
        &binary,
        &workspace,
        &[FakeCassSessionSpec {
            source_path: cache_session_path.clone(),
            lines: vec![
                "Cached context canary zephyr-cache-token explains rollback discipline.".to_owned(),
            ],
        }],
        0,
    )?;

    let imported = import_cass_sessions(
        &CassClient::with_binary(binary.clone()).with_timeout(Duration::from_secs(10)),
        &CassImportOptions {
            workspace_path: workspace.clone(),
            database_path: Some(database.clone()),
            limit: 10,
            since: None,
            dry_run: false,
            include_spans: true,
        },
    )?;
    assert_eq!(imported.sessions_imported, 1);
    let cached_session_id = imported.sessions[0]
        .session_id
        .clone()
        .ok_or("cached session id")?;

    // Seed one memory so primer cache populates too.
    {
        let db = DbConnection::open_file(&database)?;
        let mem_id = MemoryId::now().to_string();
        db.insert_memory(
            &mem_id,
            &CreateMemoryInput {
                workspace_id: workspace_id.clone(),
                level: "procedural".to_owned(),
                kind: "rule".to_owned(),
                content: "Always verify rollback checksums before publishing state.".to_owned(),
                workflow_id: None,
                confidence: 0.9,
                utility: 0.9,
                importance: 0.9,
                provenance_uri: Some("manual://exclusion-cache".to_owned()),
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                tags: vec!["exclusion-test".to_owned()],
                valid_from: None,
                valid_to: None,
            },
        )?;
        db.close()?;
    }

    rebuild_index_with_embedder(
        &IndexRebuildOptions {
            workspace_path: workspace.clone(),
            database_path: Some(database.clone()),
            index_dir: Some(index_dir.clone()),
            dry_run: false,
        },
        std::sync::Arc::new(HashEmbedder::default_256()),
    )?;

    // Warm L2 pack cache (workspace-default store + instant lexical mode + explicit as_of)
    // and verify a real cache write followed by a read-only cache hit.
    let fixed_as_of = Utc::now() + chrono::Duration::minutes(1);
    let mut populate_pack_opts = test_pack_options(
        &workspace,
        &database,
        &index_dir,
        "zephyr-cache-token rollback discipline",
    );
    populate_pack_opts.database_path = None;
    populate_pack_opts.index_dir = None;
    populate_pack_opts.speed = SpeedMode::Instant;
    populate_pack_opts.source_mode = SearchSourceMode::LexicalOnly;
    populate_pack_opts.profile = Some(ContextPackProfile::Compact);
    populate_pack_opts.redaction_level = RedactionLevel::None;
    populate_pack_opts.memory_scope = MemoryScope::Workspace;
    populate_pack_opts.relevance_floor = None;
    populate_pack_opts.as_of = Some(fixed_as_of);
    populate_pack_opts.persist_pack = true;
    populate_pack_opts.output_options = populate_pack_opts
        .output_options
        .with_cache_json_response(true);
    let first_pack = run_context_pack_with_performance(&populate_pack_opts, "pack")?;
    assert!(
        context_response_dump(&first_pack.response).contains("Cached context canary"),
        "pre-exclusion context pack must include the session excerpt before exclusion"
    );
    assert!(
        first_pack
            .l2_store_receipt
            .as_ref()
            .is_some_and(|r| !r.was_cache_hit),
        "first pack run must populate the L2 pack cache"
    );

    let mut read_pack_opts = populate_pack_opts.clone();
    read_pack_opts.persist_pack = false;
    #[cfg(feature = "lexical-bm25")]
    assert_eq!(
        crate::core::index::active_embed_backend(),
        crate::models::EmbedBackend::NeuralLocal,
        "the process default must differ from the lexical pack backend"
    );
    assert_eq!(
        first_pack.response.data.embed_backend,
        crate::models::EmbedBackend::HashFallback
    );
    let warm_pack = run_context_pack_with_performance(&read_pack_opts, "pack")?;
    assert_eq!(
        warm_pack.performance["data"]["cache"]["status"], "hit",
        "L2 pack cache must hit on read-only repeat before exclusion: {}",
        warm_pack.performance
    );
    assert!(
        warm_pack
            .l2_store_receipt
            .as_ref()
            .is_some_and(|r| r.was_cache_hit),
        "L2 pack cache receipt must confirm cache hit before exclusion"
    );
    assert_eq!(
        warm_pack.l2_store_receipt.as_ref().map(|r| &r.key),
        first_pack.l2_store_receipt.as_ref().map(|r| &r.key),
        "the read-only request must reuse the producer's exact entry"
    );
    assert!(
        context_response_dump(&warm_pack.response).contains("Cached context canary"),
        "warm L2 cache hit must carry the cached session excerpt before exclusion"
    );

    // Warm primer cache and verify a hit.
    let primer_settings = test_primer_settings();
    {
        let db = DbConnection::open_file(&database)?;
        let cold_primer = run_primer(&db, &workspace_id, &primer_settings, false)?;
        assert!(!cold_primer.cache_hit);
        let warm_primer = run_primer(&db, &workspace_id, &primer_settings, false)?;
        assert!(warm_primer.cache_hit);
    }

    // Crash JUST BEFORE commit: start write tx, execute exclusion, then abort/rollback.
    {
        let db = DbConnection::open_file(&database)?;
        let simulated: std::result::Result<(), crate::db::DbError> =
            db.with_transaction_error(|| {
                let uncommitted = db
                    .exclude_cass_session_in_current_snapshot(
                        &workspace_id,
                        &cached_session_id,
                        None,
                        "Simulated crash before commit.",
                        Some("crash-test"),
                        false,
                    )
                    .map_err(|error| crate::db::DbError::MalformedRow {
                        operation: crate::db::DbOperation::CommitTransaction,
                        message: format!("unexpected exclusion error: {error:?}"),
                    })?;
                assert!(uncommitted.persisted);
                Err(crate::db::DbError::MalformedRow {
                    operation: crate::db::DbOperation::CommitTransaction,
                    message: "simulated crash before commit".to_owned(),
                })
            });
        assert!(simulated.is_err());
    }
    // After crash-before-commit rollback, session MUST still be eligible!
    {
        let db = DbConnection::open_file_read_only(&database)?;
        assert!(!db.is_cass_session_excluded(&workspace_id, &cached_session_id, None)?);
        assert_eq!(
            db.list_search_admitted_evidence_spans_for_session(&workspace_id, &cached_session_id)?
                .len(),
            1
        );
    }

    // Now commit durable exclusion (simulating crash-after-commit restart by dropping all handles).
    let committed = exclude_cass_session_durably(&EvidenceSessionExcludeOptions {
        workspace_path: &workspace,
        database_path: Some(&database),
        target: EvidenceSessionTarget::SessionId(&cached_session_id),
        reason: "Committed durable exclusion invalidates caches and survives recovery.",
        actor: Some("security-operator"),
        dry_run: false,
    })?;
    assert_eq!(committed.status, "excluded");
    assert!(committed.persisted);

    // Stale L2 pack cache MUST NOT replay excluded session material after commit!
    let post_exclude_pack = run_context_pack_with_performance(&read_pack_opts, "pack")?;
    assert_ne!(
        post_exclude_pack.performance["data"]["cache"]["status"], "hit",
        "durable exclusion must invalidate warm L2 context pack cache"
    );
    assert!(
        !post_exclude_pack
            .l2_store_receipt
            .as_ref()
            .is_some_and(|r| r.was_cache_hit),
        "durable exclusion must invalidate warm L2 context pack cache"
    );
    let post_dump = context_response_dump(&post_exclude_pack.response);
    assert!(
        !post_dump.contains("Cached context canary") && !post_dump.contains(&cached_session_id),
        "post-exclusion context pack must not leak excluded session content"
    );

    // Stale primer cache MUST NOT hit after durable exclusion commit!
    {
        let db = DbConnection::open_file(&database)?;
        let post_primer = run_primer(&db, &workspace_id, &primer_settings, false)?;
        assert!(
            !post_primer.cache_hit,
            "durable exclusion must invalidate warm primer cache"
        );
    }

    // Backup and side-path recovery MUST preserve the durable exclusion so replay cannot undo it!
    let backup_dir = root.path().join("backups");
    let backup = create_backup(&BackupCreateOptions {
        workspace_path: workspace.clone(),
        database_path: Some(database.clone()),
        output_dir: Some(backup_dir.clone()),
        label: Some("exclusion-recovery".to_owned()),
        redaction_level: RedactionLevel::Standard,
        include_derived: true,
        include_graph_cache: false,
        dry_run: false,
    })?;
    let side_path = root.path().join("restored-side");
    let restored = restore_backup_to_side_path(&BackupRestoreOptions {
        workspace_path: workspace.clone(),
        backup_path: PathBuf::from(&backup.backup_path),
        side_path: side_path.clone(),
        restore_graph_cache: false,
        dry_run: false,
    })?;
    let restored_db_path = PathBuf::from(&restored.restored_database_path);
    let restored_ws_path = {
        let restored_db = DbConnection::open_file_read_only(&restored_db_path)?;
        let restored_ws = restored_db
            .list_workspaces()?
            .pop()
            .ok_or("restored workspace")?;
        let exclusions = restored_db.list_session_exclusions(&restored_ws.id)?;
        assert_eq!(
            exclusions.len(),
            2,
            "both durable exclusions must survive backup recovery"
        );
        assert!(exclusions.iter().all(|row| row.is_excluded()));
        assert!(restored_db.is_cass_session_excluded(
            &restored_ws.id,
            &cached_session_id,
            Some(&cass_session_source_identity_hash(
                &cache_session_path.to_string_lossy()
            )),
        )?);
        PathBuf::from(restored_ws.path)
    };
    // Reimporting into the restored workspace store MUST keep the excluded session blocked
    // (matched durably via portable source_identity_hash even across side-path recovery)!
    write_fake_cass_multi(
        &binary,
        &restored_ws_path,
        &[FakeCassSessionSpec {
            source_path: cache_session_path.clone(),
            lines: vec![
                "Cached context canary zephyr-cache-token explains rollback discipline.".to_owned(),
            ],
        }],
        0,
    )?;
    let restored_reimport = import_cass_sessions(
        &CassClient::with_binary(binary).with_timeout(Duration::from_secs(10)),
        &CassImportOptions {
            workspace_path: restored_ws_path,
            database_path: Some(restored_db_path),
            limit: 10,
            since: None,
            dry_run: false,
            include_spans: true,
        },
    )?;
    assert_eq!(restored_reimport.sessions_imported, 0);
    assert_eq!(
        restored_reimport.sessions[0].status,
        ImportSessionStatus::Excluded
    );

    Ok(())
}

#[test]
fn acceptance_3_onetime_withdrawal_previews_and_authorized_restore_only() -> TestResult {
    let root = tempfile::tempdir()?;
    let workspace = root.path().join("workspace");
    let bin_dir = root.path().join("bin");
    let sessions_dir = root.path().join("cass_sessions");
    let ee_dir = workspace.join(".ee");
    let database = ee_dir.join("ee.db");
    fs::create_dir_all(&workspace)?;
    fs::create_dir_all(&bin_dir)?;
    fs::create_dir_all(&sessions_dir)?;

    let onetime_path = sessions_dir.join("onetime-session.jsonl");
    let durable_path = sessions_dir.join("durable-session.jsonl");
    fs::write(&onetime_path, "{}\n")?;
    fs::write(&durable_path, "{}\n")?;

    let binary = bin_dir.join("cass");
    write_fake_cass_multi(
        &binary,
        &workspace,
        &[
            FakeCassSessionSpec {
                source_path: onetime_path.clone(),
                lines: vec!["One-time line 1 onetime-initial-token.".to_owned()],
            },
            FakeCassSessionSpec {
                source_path: durable_path.clone(),
                lines: vec!["Durable line 1 durable-initial-token.".to_owned()],
            },
        ],
        0,
    )?;

    let client = CassClient::with_binary(binary.clone()).with_timeout(Duration::from_secs(10));
    let import_opts = CassImportOptions {
        workspace_path: workspace.clone(),
        database_path: Some(database.clone()),
        limit: 10,
        since: None,
        dry_run: false,
        include_spans: true,
    };

    let first = import_cass_sessions(&client, &import_opts)?;
    assert_eq!(first.sessions_imported, 2);
    let onetime_id = first
        .sessions
        .iter()
        .find(|s| s.source_path == onetime_path.to_string_lossy())
        .and_then(|s| s.session_id.clone())
        .ok_or("onetime session id")?;
    let durable_id = first
        .sessions
        .iter()
        .find(|s| s.source_path == durable_path.to_string_lossy())
        .and_then(|s| s.session_id.clone())
        .ok_or("durable session id")?;

    // 1. One-time withdrawal preserves existing behavior: denies line 1, allows future imports!
    let onetime_report = withdraw_cass_session_evidence(&EvidenceSessionWithdrawOptions {
        workspace_path: &workspace,
        database_path: Some(&database),
        session_id: &onetime_id,
        reason: "One-time withdrawal of retained spans only.",
        actor: Some("operator"),
        dry_run: false,
    })?;
    assert_eq!(onetime_report.scope, "retained_sources");
    assert_eq!(onetime_report.future_imports, "unchanged");
    assert_eq!(onetime_report.withdrawn_count, 1);

    // 2. Durable exclusion preview (--dry-run) MUST NOT mutate store bytes!
    let bytes_before_exclude_preview = dir_file_bytes(&ee_dir)?;
    let exclude_preview = exclude_cass_session_durably(&EvidenceSessionExcludeOptions {
        workspace_path: &workspace,
        database_path: Some(&database),
        target: EvidenceSessionTarget::SessionId(&durable_id),
        reason: "Preview durable exclusion for durable-session.",
        actor: Some("operator"),
        dry_run: true,
    })?;
    assert_eq!(exclude_preview.status, "would_exclude");
    assert!(
        exclude_preview.dry_run
            && exclude_preview.would_change
            && exclude_preview.exclusion_would_change
    );
    assert!(
        !exclude_preview.persisted
            && !exclude_preview.changed
            && !exclude_preview.exclusion_persisted
    );
    assert_eq!(exclude_preview.would_withdraw_count, 1);
    assert_eq!(exclude_preview.withdrawn_count, 0);
    assert_eq!(exclude_preview.index_status, "dry_run_not_queued");
    assert_eq!(dir_file_bytes(&ee_dir)?, bytes_before_exclude_preview);

    // 3. Apply durable exclusion through real CLI dispatch (`--exclude-future`).
    let ws_str = workspace.to_string_lossy().into_owned();
    let db_str = database.to_string_lossy().into_owned();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let exit_exclude = run_cli(
        [
            "ee",
            "--json",
            "evidence",
            "withdraw",
            "--session",
            &durable_id,
            "--exclude-future",
            "--reason",
            "Durably exclude durable-session from memory.",
            "--actor",
            "security-operator",
            "--workspace",
            &ws_str,
            "--database",
            &db_str,
        ]
        .into_iter()
        .map(std::ffi::OsString::from),
        &mut out,
        &mut err,
    );
    assert_eq!(
        exit_exclude,
        ProcessExitCode::Success,
        "stderr: {}",
        String::from_utf8_lossy(&err)
    );
    let exclude_json: serde_json::Value = serde_json::from_slice(&out)?;
    assert_eq!(
        exclude_json["data"]["schema"],
        EVIDENCE_SESSION_EXCLUDE_SCHEMA_V1
    );
    assert_eq!(exclude_json["data"]["status"], "excluded");
    assert_eq!(exclude_json["data"]["persisted"], true);

    // Extend BOTH sessions with line 2 and reimport:
    // - one-time withdrawn session ALLOWS line 2!
    // - durably excluded session BLOCKS line 2!
    write_fake_cass_multi(
        &binary,
        &workspace,
        &[
            FakeCassSessionSpec {
                source_path: onetime_path.clone(),
                lines: vec![
                    "One-time line 1 onetime-initial-token.".to_owned(),
                    "One-time line 2 onetime-future-allowed-token.".to_owned(),
                ],
            },
            FakeCassSessionSpec {
                source_path: durable_path.clone(),
                lines: vec![
                    "Durable line 1 durable-initial-token.".to_owned(),
                    "Durable line 2 durable-after-restore-token.".to_owned(),
                ],
            },
        ],
        0,
    )?;

    let after_extend = import_cass_sessions(&client, &import_opts)?;
    let rep_onetime = after_extend
        .sessions
        .iter()
        .find(|s| s.source_path == onetime_path.to_string_lossy())
        .ok_or("onetime report")?;
    let rep_durable = after_extend
        .sessions
        .iter()
        .find(|s| s.source_path == durable_path.to_string_lossy())
        .ok_or("durable report")?;
    assert_eq!(
        rep_onetime.status,
        ImportSessionStatus::Imported,
        "one-time withdrawal must still allow future imports"
    );
    assert_eq!(rep_onetime.spans_imported, 1);
    assert_eq!(
        rep_durable.status,
        ImportSessionStatus::Excluded,
        "durable exclusion must block future imports"
    );
    assert_eq!(rep_durable.spans_imported, 0);

    // 4. Unauthorized restore (blank authorized_by) MUST fail closed without mutating!
    let unauthorized = restore_cass_session_eligibility(&EvidenceSessionRestoreOptions {
        workspace_path: &workspace,
        database_path: Some(&database),
        target: EvidenceSessionTarget::SessionId(&durable_id),
        reason: "Attempt unauthorized restore.",
        actor: Some("untrusted"),
        authorized_by: "   ",
        dry_run: false,
    });
    assert!(
        matches!(unauthorized, Err(DomainError::PolicyDenied { .. })),
        "restore without explicit non-empty authorizer must be refused"
    );

    // 5. Authorized restore preview (--dry-run) MUST NOT mutate store bytes!
    let bytes_before_restore_preview = dir_file_bytes(&ee_dir)?;
    let restore_preview = restore_cass_session_eligibility(&EvidenceSessionRestoreOptions {
        workspace_path: &workspace,
        database_path: Some(&database),
        target: EvidenceSessionTarget::SessionId(&durable_id),
        reason: "Preview authorized restore.",
        actor: Some("operator"),
        authorized_by: "security-lead",
        dry_run: true,
    })?;
    assert_eq!(restore_preview.status, "would_restore");
    assert!(restore_preview.dry_run && restore_preview.would_change);
    assert!(!restore_preview.persisted && !restore_preview.changed);
    assert_eq!(restore_preview.index_status, "dry_run_not_queued");
    assert_eq!(dir_file_bytes(&ee_dir)?, bytes_before_restore_preview);

    // Reimport after restore preview must STILL be Excluded!
    let still_excluded = import_cass_sessions(&client, &import_opts)?;
    assert_eq!(
        still_excluded
            .sessions
            .iter()
            .find(|s| s.source_path == durable_path.to_string_lossy())
            .ok_or("durable report after preview")?
            .status,
        ImportSessionStatus::Excluded
    );

    // 6. Explicit audited authorized restore via CLI lifts durable exclusion & permits re-entry!
    let mut out_r = Vec::new();
    let mut err_r = Vec::new();
    let exit_restore = run_cli(
        [
            "ee",
            "--json",
            "evidence",
            "withdraw",
            "--session",
            &durable_id,
            "--restore-eligibility",
            "--authorized-by",
            "security-lead",
            "--reason",
            "Reviewed and approved re-entry for future transcripts.",
            "--actor",
            "operator",
            "--workspace",
            &ws_str,
            "--database",
            &db_str,
        ]
        .into_iter()
        .map(std::ffi::OsString::from),
        &mut out_r,
        &mut err_r,
    );
    assert_eq!(
        exit_restore,
        ProcessExitCode::Success,
        "stderr: {}",
        String::from_utf8_lossy(&err_r)
    );
    let restore_json: serde_json::Value = serde_json::from_slice(&out_r)?;
    assert_eq!(
        restore_json["data"]["schema"],
        EVIDENCE_SESSION_RESTORE_SCHEMA_V1
    );
    assert_eq!(restore_json["data"]["status"], "restored");
    assert_eq!(restore_json["data"]["persisted"], true);
    assert_eq!(restore_json["data"]["futureImports"], "eligible");

    // Verify audit chain contains BOTH evidence.session_exclude and evidence.session_restore.
    {
        let db = DbConnection::open_file_read_only(&database)?;
        let ws = db.list_workspaces()?.pop().ok_or("workspace")?;
        let audits = db.list_audit_entries(Some(&ws.id), None)?;
        assert!(
            audits
                .iter()
                .any(|a| a.action == audit_actions::EVIDENCE_SESSION_EXCLUDE)
        );
        let restore_audit = audits
            .iter()
            .find(|a| a.action == audit_actions::EVIDENCE_SESSION_RESTORE)
            .ok_or("missing restore audit row")?;
        let details: serde_json::Value = serde_json::from_str(
            restore_audit
                .details
                .as_deref()
                .ok_or("restore audit details")?,
        )?;
        assert_eq!(details["authorizedBy"], "security-lead");
    }

    // 7. Reimport after authorized restore admits the extended line 2!
    let after_restore_import = import_cass_sessions(&client, &import_opts)?;
    let rep_restored = after_restore_import
        .sessions
        .iter()
        .find(|s| s.source_path == durable_path.to_string_lossy())
        .ok_or("durable report after restore")?;
    assert_eq!(rep_restored.status, ImportSessionStatus::Imported);
    assert_eq!(rep_restored.spans_imported, 1);

    let db = DbConnection::open_file_read_only(&database)?;
    let ws = db.list_workspaces()?.pop().ok_or("workspace")?;
    let admitted = db.list_search_admitted_evidence_spans_for_session(&ws.id, &durable_id)?;
    assert_eq!(
        admitted.len(),
        1,
        "line 2 imported after authorized restore must be admitted while previously denied line 1 stays denied"
    );
    assert!(admitted[0].excerpt.contains("durable-after-restore-token"));

    Ok(())
}
