#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use crate::db::{
    CreateFeedbackEventInput, CreateMemoryInput, CreateProceduralRuleInput, CreateWorkspaceInput,
};
use crate::search::{Embedder, EmbedderStack, IndexBuilder, IndexableDocument};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[path = "search_global_handoff_tests.rs"]
mod global_handoff_tests;

const BODY: &str = "qualityquasar release guidance preserves the authoritative source.";
const ANCHOR_MATCH_BODY: &str = "qualityquasar release guidance for `src/engine/cache/queue.rs` beside src/queue/cache/engine.rs.";
const ANCHOR_OTHER_BODY: &str = "qualityquasar release guidance for src/engine/cache/queue.rs beside `src/queue/cache/engine.rs`.";

struct Fixture {
    _directory: tempfile::TempDir,
    root: PathBuf,
    db: DbConnection,
    workspace: String,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        std::fs::create_dir(root.join(".ee")).unwrap();
        std::fs::write(
            root.join(".ee/config.toml"),
            "[memory]\ninclude_global = false\n",
        )
        .unwrap();
        let db = DbConnection::open_file(root.join(".ee/ee.db")).unwrap();
        db.migrate().unwrap();
        let workspace = crate::core::workspace::stable_workspace_id(&root);
        db.insert_workspace(
            &workspace,
            &CreateWorkspaceInput {
                path: root.display().to_string(),
                name: None,
            },
        )
        .unwrap();
        Self {
            _directory: directory,
            root,
            db,
            workspace,
        }
    }

    fn options(&self) -> SearchOptions {
        SearchOptions {
            workspace_path: self.root.clone(),
            database_path: Some(self.root.join(".ee/ee.db")),
            index_dir: None,
            query: "qualityquasar".to_owned(),
            limit: 16,
            speed: SpeedMode::Instant,
            explain: true,
            as_of: None,
            include_tombstoned: false,
            include_expired: false,
            include_future: false,
            include_stale: false,
            relevance_floor: Some(0.0),
            dedup_mode: SearchDedupMode::DocId,
            source_mode: SearchSourceMode::LexicalOnly,
            strict_source_mode: false,
            memory_scope: MemoryScope::Workspace,
            no_global: false,
            strict_scope: false,
        }
    }

    fn memory(
        &self,
        number: u128,
        confidence: f32,
        utility: f32,
        created: DateTime<Utc>,
    ) -> String {
        self.memory_with_content(number, confidence, utility, created, BODY)
    }

    fn memory_with_content(
        &self,
        number: u128,
        confidence: f32,
        utility: f32,
        created: DateTime<Utc>,
        content: &str,
    ) -> String {
        self.memory_with_kind(number, confidence, utility, created, content, "note")
    }

    fn memory_with_kind(
        &self,
        number: u128,
        confidence: f32,
        utility: f32,
        created: DateTime<Utc>,
        content: &str,
        kind: &str,
    ) -> String {
        let id = MemoryId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        self.db
            .insert_memory(
                &id,
                &CreateMemoryInput {
                    workspace_id: self.workspace.clone(),
                    content: content.to_owned(),
                    level: "semantic".to_owned(),
                    kind: kind.to_owned(),
                    workflow_id: None,
                    confidence,
                    utility,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    provenance_uri: Some("manual://quality-scoring".to_owned()),
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .unwrap();
        let created = created.to_rfc3339();
        self.db.execute_raw(&format!(
            "UPDATE memories SET created_at = '{created}', updated_at = '{created}' WHERE id = '{id}'"
        )).unwrap();
        id
    }

    fn harmful(&self, id: &str, number: u128) {
        self.feedback("memory", id, number, "harmful");
    }

    fn rule(&self, number: u128, content: &str, maturity: &str) -> String {
        let id = crate::models::RuleId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        self.db
            .insert_procedural_rule(
                &id,
                &CreateProceduralRuleInput {
                    workspace_id: self.workspace.clone(),
                    content: content.to_owned(),
                    confidence: 1.0,
                    utility: 1.0,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    scope: "workspace".to_owned(),
                    scope_pattern: None,
                    maturity: maturity.to_owned(),
                    protected: false,
                    source_memory_ids: Vec::new(),
                    tags: Vec::new(),
                },
            )
            .unwrap();
        id
    }

    fn feedback(&self, target_type: &str, id: &str, number: u128, signal: &str) {
        self.db
            .insert_feedback_event(
                &format!("fb_{number:026}"),
                &CreateFeedbackEventInput {
                    workspace_id: self.workspace.clone(),
                    target_type: target_type.to_owned(),
                    target_id: id.to_owned(),
                    signal: signal.to_owned(),
                    weight: 1.0,
                    source_type: "outcome_observed".to_owned(),
                    source_id: None,
                    reason: None,
                    evidence_json: None,
                    session_id: None,
                },
            )
            .unwrap();
    }

    fn evidence(&self, number: u128, content: &str) -> String {
        let session =
            crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        self.db
            .insert_session(
                &session,
                &crate::db::CreateSessionInput {
                    workspace_id: self.workspace.clone(),
                    cass_session_id: format!("quality-evidence-session-{number}"),
                    source_path: None,
                    agent_name: Some("codex".to_owned()),
                    model: None,
                    started_at: None,
                    ended_at: None,
                    message_count: 1,
                    token_count: None,
                    content_hash: format!("blake3:{}", blake3::hash(content.as_bytes()).to_hex()),
                    metadata_json: None,
                },
            )
            .unwrap();
        let id = EvidenceId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        self.db
            .insert_evidence_span(
                &id,
                &crate::db::CreateEvidenceSpanInput {
                    workspace_id: self.workspace.clone(),
                    session_id: session,
                    memory_id: None,
                    producer_kind: crate::db::EvidenceProducerKind::CassImport,
                    cass_span_id: format!("quality-evidence-span-{number}"),
                    span_kind: "message".to_owned(),
                    start_line: 1,
                    end_line: 1,
                    start_byte: None,
                    end_byte: None,
                    role: Some("assistant".to_owned()),
                    excerpt: content.to_owned(),
                    content_hash: format!("blake3:{}", blake3::hash(content.as_bytes()).to_hex()),
                    metadata_json: None,
                    inherited_redaction_classes: Vec::new(),
                },
            )
            .unwrap();
        id
    }

    fn search(&self) -> SearchReport {
        let reader = DbConnection::open_file_read_only(self.root.join(".ee/ee.db")).unwrap();
        run_search_with_read_connection(&self.options(), &reader).unwrap()
    }

    fn publish_index(&self) -> crate::core::index::TestWorkspaceEmbedderStackGuard {
        self.publish_index_reporting(crate::core::index::IndexRebuildStatus::Success)
    }

    /// An empty store still publishes a complete generation; the rebuild
    /// reports it as `no_documents`.
    fn publish_empty_index(&self) -> crate::core::index::TestWorkspaceEmbedderStackGuard {
        self.publish_index_reporting(crate::core::index::IndexRebuildStatus::NoDocuments)
    }

    fn publish_index_reporting(
        &self,
        status: crate::core::index::IndexRebuildStatus,
    ) -> crate::core::index::TestWorkspaceEmbedderStackGuard {
        let guard = crate::core::index::install_test_hash_workspace_embedder(&self.workspace);
        let report = crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
            workspace_path: self.root.clone(),
            database_path: Some(self.root.join(".ee/ee.db")),
            index_dir: None,
            dry_run: false,
        })
        .unwrap();
        assert_eq!(report.status, status);
        guard
    }
}

struct SemanticIdentityFixture {
    hash: HashEmbedder,
    embeds: AtomicUsize,
    fail_inference: AtomicBool,
}

impl SemanticIdentityFixture {
    fn new(dimension: usize) -> Self {
        Self {
            hash: HashEmbedder::new(dimension, frankensearch::HashAlgorithm::FnvModular),
            embeds: AtomicUsize::new(0),
            fail_inference: AtomicBool::new(false),
        }
    }
}

impl Embedder for SemanticIdentityFixture {
    fn embed<'a>(
        &'a self,
        cx: &'a asupersync::Cx,
        text: &'a str,
    ) -> frankensearch::SearchFuture<'a, Vec<f32>> {
        self.embeds.fetch_add(1, Ordering::Relaxed);
        if self.fail_inference.load(Ordering::Relaxed) {
            return Box::pin(async {
                Err(frankensearch::SearchError::EmbeddingFailed {
                    model: "filtered-search-test-producer".to_owned(),
                    source: Box::new(std::io::Error::other("test inference unavailable")),
                })
            });
        }
        self.hash.embed(cx, text)
    }

    fn identity(
        &self,
    ) -> frankensearch::SearchResult<&frankensearch::core::generation::EmbeddingIdentityBundleV1>
    {
        self.hash.identity()
    }

    fn id(&self) -> &str {
        self.hash.id()
    }

    fn model_name(&self) -> &str {
        self.hash.model_name()
    }

    fn dimension(&self) -> usize {
        self.hash.dimension()
    }

    fn is_ready(&self) -> bool {
        true
    }

    fn is_semantic(&self) -> bool {
        true
    }

    fn category(&self) -> frankensearch::core::traits::ModelCategory {
        self.hash.category()
    }
}

fn lexical_identity_fixture() -> (Fixture, String, Arc<SemanticIdentityFixture>) {
    let fixture = Fixture::new();
    let memory = fixture.memory(1, 1.0, 1.0, Utc::now() - chrono::Duration::seconds(1));
    let index = fixture.options().resolve_index_dir();
    let stored = Arc::new(SemanticIdentityFixture::new(256));
    let stored_id = stored.id().to_owned();
    let documents = vec![IndexableDocument::new(memory.as_str(), BODY)];
    let generation = fixture
        .db
        .get_workspace_generation(&fixture.workspace)
        .unwrap()
        .unwrap();
    let build_index = index.clone();
    crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
        IndexBuilder::new(&build_index)
            .with_embedder_stack(EmbedderStack::from_parts(stored, None))
            .add_documents(documents.clone())
            .build(&cx)
            .await
            .unwrap();
        crate::core::index::build_lexical_tier(&cx, &build_index, &documents)
            .await
            .unwrap();
        crate::core::index::write_memory_eval_index_metadata_for_generation(
            &build_index,
            generation,
            1,
        )
        .unwrap();
    })
    .unwrap();
    // Stamp the same semantic metadata that publication records for this
    // deterministic producer. The other producer is passed explicitly, so
    // this regression never mutates the process-global embedder or environment.
    let path = index.join("meta.json");
    let mut metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    metadata["storedModelId"] = serde_json::json!(stored_id);
    metadata["storedDimension"] = serde_json::json!(256);
    std::fs::write(path, serde_json::to_vec(&metadata).unwrap()).unwrap();
    (fixture, memory, Arc::new(SemanticIdentityFixture::new(512)))
}

fn diagnostic_with_identity(
    options: &SearchOptions,
    embedder: Arc<dyn Embedder>,
) -> Result<SearchDiagnosticReport, SearchError> {
    crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
        run_diag_search_with_cx_and_workspace_embedder(&cx, options, Some(embedder)).await
    })
    .unwrap()
}

#[test]
fn instant_hybrid_search_and_diagnostics_never_use_the_semantic_producer() {
    let (fixture, memory, unrelated) = lexical_identity_fixture();
    let mut options = fixture.options();
    options.source_mode = SearchSourceMode::Hybrid;
    unrelated.fail_inference.store(true, Ordering::Relaxed);
    let metadata_path = options.resolve_index_dir().join("meta.json");
    let metadata = std::fs::read(&metadata_path).unwrap();

    let report = run_search_with_embedder(&options, unrelated.clone()).unwrap();
    let diagnostic = diagnostic_with_identity(&options, unrelated.clone()).unwrap();
    for report in [&report, &diagnostic.final_report] {
        assert_eq!(report.status, SearchStatus::Success);
        assert_eq!(report.results[0].doc_id, memory);
        assert_eq!(report.source_mode_requested, SearchSourceMode::Hybrid);
        assert_eq!(report.source_mode_applied, SearchSourceMode::LexicalOnly);
        assert!(!report.source_mode_fallback);
        assert!(report.degraded.iter().all(|entry| !matches!(
            entry.code.as_str(),
            "embed_model_unavailable" | "index_incompatible" | "rerank_model_unavailable"
        )));
    }
    assert!(!diagnostic.pre_fusion.semantic_fast.available);
    assert_eq!(unrelated.embeds.load(Ordering::Relaxed), 0);
    assert_eq!(std::fs::read(&metadata_path).unwrap(), metadata);
    let posture = resolve_search_rerank_runtime_posture(&options, false, Some(&fixture.db));
    assert!(!posture.runtime_available);
    assert!(posture.degraded.is_empty());

    let instant_options = options.clone();
    let mut handoff = run_pack_search(&instant_options).unwrap();
    assert!(handoff.matches_request(&instant_options));

    // The same published corpus must still execute semantic retrieval when
    // the caller selects an embedding-capable speed and its actual producer.
    options.speed = SpeedMode::Default;
    let selected = Arc::new(SemanticIdentityFixture::new(256));
    let hybrid = run_search_with_embedder(&options, selected.clone()).unwrap();
    assert_eq!(hybrid.status, SearchStatus::Success);
    assert_eq!(hybrid.source_mode_applied, SearchSourceMode::Hybrid);
    assert!(selected.embeds.load(Ordering::Relaxed) > 0);

    // A response produced under the default speed cannot bypass Instant's
    // lexical contract through a cached/provider handoff.
    handoff.report = hybrid;
    assert!(!handoff.matches_request(&options));
    assert!(!handoff.matches_request(&instant_options));
}

#[test]
fn instant_search_serves_pending_sources_without_running_embedding_repairs() {
    let (fixture, original, unrelated) = lexical_identity_fixture();
    let fresh = fixture.memory(2, 1.0, 1.0, Utc::now() - chrono::Duration::seconds(1));
    fixture
        .db
        .insert_search_index_job(
            "sidx_00000000000000000000000002",
            &crate::db::CreateSearchIndexJobInput {
                workspace_id: fixture.workspace.clone(),
                job_type: crate::db::SearchIndexJobType::SingleDocument,
                document_source: Some("memory".to_owned()),
                document_id: Some(fresh.clone()),
                documents_total: 1,
            },
        )
        .unwrap();
    let jobs = || {
        fixture
            .db
            .query("SELECT * FROM search_index_jobs ORDER BY id", &[])
            .unwrap()
            .into_iter()
            .map(|row| {
                row.iter()
                    .map(|(name, value)| (name.to_owned(), value.clone()))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let jobs_before = jobs();
    let mut options = fixture.options();
    options.source_mode = SearchSourceMode::Hybrid;
    let metadata_path = options.resolve_index_dir().join("meta.json");
    let metadata = std::fs::read(&metadata_path).unwrap();
    unrelated.fail_inference.store(true, Ordering::Relaxed);
    let report = run_search_with_embedder(&options, unrelated.clone()).unwrap();

    assert_eq!(report.status, SearchStatus::Success);
    assert!(report.results.iter().any(|hit| hit.doc_id == original));
    assert!(report.results.iter().any(|hit| hit.doc_id == fresh));
    assert_eq!(report.source_mode_applied, SearchSourceMode::LexicalOnly);
    assert!(!report.source_mode_fallback);
    assert!(
        report
            .degraded
            .iter()
            .any(|entry| entry.code == "search_live_snapshot_lexical")
    );
    assert_eq!(unrelated.embeds.load(Ordering::Relaxed), 0);
    assert_eq!(jobs(), jobs_before);
    assert_eq!(std::fs::read(&metadata_path).unwrap(), metadata);
}

#[test]
fn instant_rejects_conflicting_source_contracts_before_creating_a_store() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("not-created");
    let fixture = Fixture::new();
    let mut options = fixture.options();
    options.workspace_path = root.clone();
    options.database_path = Some(root.join(".ee/ee.db"));
    for (mode, strict) in [
        (SearchSourceMode::SemanticOnly, false),
        (SearchSourceMode::SemanticOnly, true),
        (SearchSourceMode::Hybrid, true),
    ] {
        options.source_mode = mode;
        options.strict_source_mode = strict;
        assert!(matches!(
            run_search(&options),
            Err(SearchError::InvalidOptions(_))
        ));
        assert!(matches!(
            run_diag_search(&options),
            Err(SearchError::InvalidOptions(_))
        ));
        assert!(!root.exists());
    }
}

#[test]
fn lexical_search_and_diagnostics_ignore_unrelated_semantic_identity() {
    let (fixture, memory, unrelated) = lexical_identity_fixture();
    let mut options = fixture.options();
    options.strict_source_mode = true;
    let index = options.resolve_index_dir();
    assert!(
        crate::core::index::validate_index_corpus_compatibility_with_embedder(
            &index,
            unrelated.as_ref()
        )
        .is_err(),
        "fixture must reproduce the semantic admission mismatch"
    );

    let report = run_search_with_embedder(&options, unrelated.clone()).unwrap();
    assert_eq!(report.status, SearchStatus::Success);
    assert_eq!(report.results[0].doc_id, memory);
    assert_eq!(report.source_mode_applied, SearchSourceMode::LexicalOnly);
    assert!(report.index_freshness.is_none());
    let diagnostic = diagnostic_with_identity(&options, unrelated.clone()).unwrap();
    assert_eq!(diagnostic.final_report.results[0].doc_id, memory);
    assert!(!diagnostic.pre_fusion.semantic_fast.available);
    assert!(
        !diagnostic
            .final_report
            .index_freshness
            .as_ref()
            .unwrap()
            .stale
    );
    for report in [&report, &diagnostic.final_report] {
        assert!(
            !report.degraded.iter().any(|entry| matches!(
                entry.code.as_str(),
                "index_corrupt" | "index_stale" | "index_incompatible"
            )),
            "{:#?}",
            report.degraded
        );
    }

    options.speed = SpeedMode::Default;
    for mode in [SearchSourceMode::SemanticOnly, SearchSourceMode::Hybrid] {
        options.source_mode = mode;
        // Search returns an index-error report. The diagnostic entry point
        // rejects the producer before collecting any component scores.
        let refused = run_search_with_embedder(&options, unrelated.clone()).unwrap();
        assert_eq!(refused.status, SearchStatus::IndexError);
        assert!(refused.results.is_empty());
        assert!(!refused.source_mode_fallback);
        assert!(
            refused
                .degraded
                .iter()
                .any(|entry| entry.code == "index_incompatible")
        );
        assert!(matches!(
            diagnostic_with_identity(&options, unrelated.clone()),
            Err(SearchError::IndexIncompatible(_))
        ));
    }
    assert_eq!(unrelated.embeds.load(Ordering::Relaxed), 0);
}

#[test]
fn lexical_identity_isolation_also_applies_without_a_source_generation() {
    let (fixture, memory, unrelated) = lexical_identity_fixture();
    let mut options = fixture.options();
    options.index_dir = Some(options.resolve_index_dir());
    options.database_path = Some(fixture.root.join("unavailable-source.db"));
    let report = run_search_with_embedder(&options, unrelated.clone()).unwrap();
    assert_ne!(report.status, SearchStatus::IndexError);
    let diagnostic = diagnostic_with_identity(&options, unrelated.clone()).unwrap();
    assert!(
        diagnostic
            .pre_fusion
            .lexical
            .results
            .iter()
            .any(|hit| hit.doc_id == memory)
    );
    assert!(!diagnostic.pre_fusion.semantic_fast.available);
    assert_eq!(unrelated.embeds.load(Ordering::Relaxed), 0);
    assert!(!options.resolve_database_path().exists());
}

#[test]
fn lexical_status_neither_consumes_nor_replaces_semantic_readiness_cache() {
    let (fixture, _, unrelated) = lexical_identity_fixture();
    let options = fixture.options();
    let index = options.resolve_index_dir();
    let status_options = IndexStatusOptions {
        workspace_path: options.workspace_path.clone(),
        database_path: options.database_path.clone(),
        index_dir: Some(index.clone()),
    };
    let semantic = crate::core::index::get_index_status_with_embedder(
        &status_options,
        Some(&fixture.db),
        false,
        unrelated.as_ref(),
    )
    .unwrap();
    assert_eq!(semantic.health, IndexHealth::Stale);
    let cache_key = IndexStatusCacheKey::from_search_options(&options, &index);
    let cache = SEARCH_INDEX_STATUS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    cache.lock().unwrap().insert(
        cache_key.clone(),
        CachedIndexStatus {
            // Other parallel tests may prune the shared TTL cache. Keep this
            // planted entry live through slow fixture I/O so expiry cannot pass
            // for policy isolation or make the assertion machine-speed dependent.
            checked_at: Instant::now() + Duration::from_secs(60),
            report: semantic,
        },
    );
    let lexical = cached_index_status_for_search(&options, &index, None, None)
        .unwrap()
        .report;
    assert_eq!(lexical.health, IndexHealth::Ready);
    assert!(lexical.embedding.is_none());
    assert!(lexical.last_check_error.is_none());
    assert_eq!(
        cache.lock().unwrap().get(&cache_key).unwrap().report.health,
        IndexHealth::Stale
    );
}

#[test]
fn lexical_identity_exemption_preserves_generation_and_security_admission() {
    let (fixture, _, unrelated) = lexical_identity_fixture();
    let options = fixture.options();
    let index = options.resolve_index_dir();
    let path = index.join("meta.json");
    let original: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let status_options = IndexStatusOptions {
        workspace_path: options.workspace_path.clone(),
        database_path: options.database_path.clone(),
        index_dir: Some(index.clone()),
    };
    for field in [
        "schema",
        "corpusRevision",
        "evidenceSecurityPolicyEpoch",
        "tierDocumentCounts",
    ] {
        let mut invalid = original.clone();
        invalid[field] = serde_json::Value::Null;
        std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(
            run_search_with_embedder(&options, unrelated.clone()).is_err(),
            "{field}"
        );
        assert!(
            diagnostic_with_identity(&options, unrelated.clone()).is_err(),
            "{field}"
        );
        let status = crate::core::index::get_index_status_for_lexical_search(
            &status_options,
            Some(&fixture.db),
            false,
        )
        .unwrap();
        assert_ne!(status.health, IndexHealth::Ready, "{field}");
        assert!(status.last_check_error.is_some(), "{field}");
    }
    let mut future = original.clone();
    let source = original["sourceGeneration"].as_u64().unwrap();
    future["sourceGeneration"] = serde_json::json!(source + 1);
    future["generation"] = serde_json::json!(source + 1);
    std::fs::write(&path, serde_json::to_vec(&future).unwrap()).unwrap();
    let status = crate::core::index::get_index_status_for_lexical_search(
        &status_options,
        Some(&fixture.db),
        false,
    )
    .unwrap();
    assert_eq!(status.health, IndexHealth::Stale);
    assert!(
        status
            .last_check_error
            .as_deref()
            .unwrap()
            .contains("newer than database generation")
    );
    assert!(run_search_with_embedder(&options, unrelated.clone()).is_err());
    assert!(diagnostic_with_identity(&options, unrelated.clone()).is_err());

    std::fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
    assert!(
        crate::core::index::validate_index_corpus_compatibility_for_lexical_search(&index).is_ok()
    );
    let vector = index.join("vector.fast.idx");
    let mut bytes = std::fs::read(&vector).unwrap();
    assert!(!bytes.is_empty());
    bytes[0] ^= 0xff;
    std::fs::write(vector, bytes).unwrap();
    assert!(run_search_with_embedder(&options, unrelated.clone()).is_err());
    assert!(diagnostic_with_identity(&options, unrelated.clone()).is_err());
    assert_eq!(unrelated.embeds.load(Ordering::Relaxed), 0);
}

#[test]
fn real_search_orders_equal_lexical_memories_by_each_authoritative_quality_signal() {
    for changed in ["recency", "confidence", "utility", "harmfulPenalty"] {
        let fixture = Fixture::new();
        let now = Utc::now() - chrono::Duration::seconds(1);
        let weak = fixture.memory(
            1,
            if changed == "confidence" { 0.1 } else { 1.0 },
            if changed == "utility" { 0.0 } else { 1.0 },
            if changed == "recency" {
                now - chrono::Duration::days(30)
            } else {
                now
            },
        );
        let strong = fixture.memory(2, 1.0, 1.0, now);
        if changed == "harmfulPenalty" {
            fixture.harmful(&weak, 1);
        }
        let report = fixture.search();
        assert_eq!(report.status, SearchStatus::Success);
        assert_eq!(report.results.len(), 2);
        assert_eq!(report.results[0].doc_id, strong, "{changed}");
        assert_eq!(report.results[1].doc_id, weak);
        assert_eq!(
            report.results[0].lexical_score,
            report.results[1].lexical_score
        );
        assert_eq!(
            report.results[0].relevance_score(),
            report.results[1].relevance_score()
        );
        assert!(report.results[0].ranking_score() > report.results[1].ranking_score());
        let components = report.results[1].ranking_components_json().unwrap();
        assert_eq!(components["observedSignals"][changed], true);
        assert_eq!(components["observedSignals"]["graphCentrality"], false);
        assert!(components["inputs"]["graphCentrality"].is_null());
        assert_eq!(components["components"]["graphCentrality"], 1.0);
        assert!(
            report.results[1]
                .explanation
                .as_ref()
                .unwrap()
                .factors
                .iter()
                .any(|factor| factor.name == changed && factor.value < 1.0)
        );
        let wire = report.data_json();
        assert_eq!(
            wire["results"][0]["metadata"]["qualityScoring"]["schema"],
            SEARCH_SCORING_POLICY_V1,
        );
        assert!(
            wire["results"][0]["metadata"]
                .get(SEARCH_QUALITY_SCORING_KEY)
                .is_none()
        );
    }
}

fn put_anchor_state(
    db: &DbConnection,
    id: &str,
    kind: MemoryAnchorKind,
    value: &str,
    state: MemoryAnchorFreshnessState,
) {
    let mut anchor = crate::models::CreateMemoryAnchorInput::from_raw(
        id,
        kind,
        value,
        1.0,
        MemoryAnchorSource::Explicit,
        "quality scoring test",
        1,
    )
    .unwrap();
    anchor.freshness_state = state;
    db.upsert_memory_anchors(&[anchor]).unwrap();
}

#[test]
fn operator_anchor_penalty_ranks_persisted_code_states_and_abstains_for_history() {
    use MemoryAnchorFreshnessState::{Current, Stale, Suspect};
    use MemoryAnchorKind::{EnvVar, Path, Symbol};

    let fixture = Fixture::new();
    let created = Utc::now() - chrono::Duration::days(1);
    let stale = fixture.memory(1, 1.0, 1.0, created);
    let suspect = fixture.memory(2, 1.0, 1.0, created);
    let current = fixture.memory(3, 1.0, 1.0, created);
    let other = fixture.memory(4, 1.0, 1.0, created);
    let _embedder = fixture.publish_index();
    put_anchor_state(&fixture.db, &stale, Path, "src/stale.rs", Stale);
    put_anchor_state(&fixture.db, &stale, Symbol, "fresh_symbol", Current);
    put_anchor_state(&fixture.db, &suspect, Path, "src/suspect.rs", Suspect);
    put_anchor_state(&fixture.db, &current, Path, "src/current.rs", Current);
    // Env-var anchors name ee settings (`EE_*`); a stale one is not code drift.
    put_anchor_state(&fixture.db, &other, EnvVar, "EE_LOG", Stale);

    let neutral = fixture.search();
    assert_eq!(neutral.results.len(), 4);
    for hit in &neutral.results {
        let scoring = hit.ranking_components_json().unwrap();
        assert_eq!(scoring["observedSignals"]["freshnessDrift"], false);
        assert_eq!(scoring["components"]["freshnessDrift"], 1.0);
    }

    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = false\n[retrieval]\nstale_anchor_penalty = 0.5\n",
    )
    .unwrap();
    let options = fixture.options();
    let enabled = run_pack_search(&options).unwrap();
    assert!(!enabled.snapshot_matches(&options, &fixture.db));
    let hits = &enabled.report.results;
    assert_eq!(hits.len(), 4);
    assert_eq!(hits[2].doc_id, suspect);
    assert_eq!(hits[3].doc_id, stale);
    assert!(hits[0].ranking_score() > hits[2].ranking_score());
    assert!(hits[2].ranking_score() > hits[3].ranking_score());
    for (id, state, factor) in [
        (&stale, Some("stale"), 0.5),
        (&suspect, Some("suspect"), 0.75),
        (&current, Some("current"), 1.0),
        (&other, None, 1.0),
    ] {
        let hit = hits.iter().find(|hit| &hit.doc_id == id).unwrap();
        let scoring = hit.ranking_components_json().unwrap();
        assert_eq!(
            scoring["observedSignals"]["freshnessDrift"],
            state.is_some()
        );
        assert_eq!(
            scoring["inputs"]["freshnessDrift"],
            serde_json::json!(state)
        );
        assert_eq!(scoring["components"]["freshnessDrift"], factor);
    }

    // Re-scoring a returned candidate must discard previous quality metadata.
    let mut hits = hits.clone();
    let historical = SearchOptions {
        as_of: Some(created),
        ..options
    };
    let config = resolved_search_scoring_config(&fixture.root).unwrap();
    let mut degraded = Vec::new();
    apply_quality_scoring(
        &historical,
        &mut hits,
        config,
        created,
        Some(&fixture.db),
        None,
        None,
        &mut degraded,
    );
    assert!(
        degraded
            .iter()
            .any(|entry| entry.code == "search_quality_signals_unavailable"
                && entry.message.contains("Historical code-anchor freshness")
                && entry.repair.is_none())
    );
    for hit in &hits {
        let scoring = hit.ranking_components_json().unwrap();
        assert_eq!(scoring["observedSignals"]["freshnessDrift"], false);
        assert!(scoring["inputs"]["freshnessDrift"].is_null());
        assert_eq!(scoring["components"]["freshnessDrift"], 1.0);
    }

    // Keep the real memory rows available while the optional signal store
    // has no schema. DDL on the live store can conflict with a pinned reader.
    let ids: Vec<_> = hits.iter().map(|hit| hit.doc_id.as_str()).collect();
    let memories = fixture.db.get_memories_by_id_seeks(&ids).unwrap();
    assert_eq!(memories.len(), hits.len());
    let missing = DbConnection::open_memory().unwrap();
    assert!(missing.list_memory_anchors_batch(&ids).is_err());
    let mut degraded = Vec::new();
    apply_quality_scoring(
        &fixture.options(),
        &mut hits,
        config,
        Utc::now(),
        Some(&missing),
        Some(&memories),
        None,
        &mut degraded,
    );
    assert!(
        degraded
            .iter()
            .any(|entry| entry.code == "search_quality_signals_unavailable")
    );
    assert!(hits.iter().all(|hit| {
        let signals = &hit.ranking_components_json().unwrap()["observedSignals"];
        signals["confidence"] == true && signals["freshnessDrift"] == false
    }));
}

#[test]
fn exact_artifact_anchors_rank_live_memories_and_explain_matches_and_neutral_controls() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let other = fixture.memory_with_content(1, 1.0, 1.0, now, ANCHOR_OTHER_BODY);
    let matching = fixture.memory_with_content(2, 1.0, 1.0, now, ANCHOR_MATCH_BODY);
    let reader = DbConnection::open_file_read_only(fixture.root.join(".ee/ee.db")).unwrap();
    for (query, has_anchors, has_match) in [
        ("qualityquasar", false, false),
        ("qualityquasar `src/cache/engine/queue.rs`", true, false),
        ("qualityquasar `src/engine/cache/queue.rs`", true, true),
    ] {
        let mut options = fixture.options();
        options.query = query.to_owned();
        let report = run_search_with_read_connection(&options, &reader).unwrap();
        assert_eq!(report.status, SearchStatus::Success);
        assert_eq!(report.results.len(), 2);
        // Text tokens and positions are identical; only the code-quoted path
        // differs. Only the exact admitted precision anchor breaks the tie.
        assert_eq!(
            report.results[0].lexical_score,
            report.results[1].lexical_score
        );
        assert_eq!(
            report.results[0].relevance_score(),
            report.results[1].relevance_score()
        );
        let expected_first = if has_match { &matching } else { &other };
        assert_eq!(report.results[0].doc_id, *expected_first);
        if has_match {
            assert!(report.results[0].ranking_score() > report.results[1].ranking_score());
            assert!(
                report.results[0].ranking_relevance_score()
                    > report.results[1].ranking_relevance_score()
            );
        } else {
            assert_eq!(
                report.results[0].ranking_score(),
                report.results[1].ranking_score()
            );
        }
        for hit in &report.results {
            let matched = has_match && hit.doc_id == matching;
            let scoring = hit.ranking_components_json().unwrap();
            assert_eq!(scoring["observedSignals"]["anchorMatch"], has_anchors);
            assert_eq!(
                scoring["inputs"]["anchorMatchExactMatches"],
                if has_anchors {
                    serde_json::json!(usize::from(matched))
                } else {
                    serde_json::Value::Null
                }
            );
            assert_eq!(
                scoring["inputs"]["anchorMatchSource"],
                if has_anchors {
                    serde_json::json!("live_memory_content")
                } else {
                    serde_json::Value::Null
                }
            );
            assert_eq!(
                scoring["inputs"]["anchorMatchCapped"],
                if has_anchors {
                    serde_json::json!(false)
                } else {
                    serde_json::Value::Null
                }
            );
            let anchor_score = scoring["components"]["anchorMatch"].as_f64().unwrap();
            assert!((anchor_score - if matched { 0.04 } else { 0.0 }).abs() < 1.0e-6);
            let factor = hit
                .explanation
                .as_ref()
                .unwrap()
                .factors
                .iter()
                .find(|factor| factor.name == "anchorMatch")
                .unwrap();
            // The factor is f32 and the JSON component is f64, so 0.04 differs
            // by f32 rounding; hold them to the same 1e-6 bound as above.
            assert!(
                (f64::from(factor.value) - anchor_score).abs() < 1.0e-6,
                "anchorMatch factor {} vs scoring component {anchor_score}",
                factor.value
            );
            assert_eq!(
                factor.contribution,
                if has_anchors {
                    "source-derived quality ranking component"
                } else {
                    "neutral: signal unavailable or not observed"
                }
            );
            assert!(!scoring.to_string().contains("src/"));
            if !has_anchors {
                assert!(scoring["inputs"]["anchorMatch"].is_null());
                assert_eq!(
                    scoring["rankingBound"],
                    serde_json::json!(
                        SearchScoringConfig {
                            anchor_match_bias_cap: 0.0,
                            ..SearchScoringConfig::default()
                        }
                        .ranking_bound()
                    )
                );
            }
        }
        let wire = report.data_json();
        assert_eq!(
            wire["results"][0]["metadata"]["qualityScoring"]["observedSignals"]["anchorMatch"],
            has_anchors
        );
        assert!(
            wire["results"][0]["metadata"]
                .get(SEARCH_QUALITY_SCORING_KEY)
                .is_none()
        );
    }
}

#[test]
fn published_search_and_diagnostics_promote_exact_anchors_before_top_one() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    fixture.memory_with_content(1, 1.0, 1.0, now, ANCHOR_OTHER_BODY);
    let matching = fixture.memory_with_content(2, 1.0, 1.0, now, ANCHOR_MATCH_BODY);
    let mut options = fixture.options();
    options.query = "qualityquasar `src/engine/cache/queue.rs`".to_owned();
    options.limit = 1;
    let _embedder = crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace);
    fixture.db.close().unwrap();
    let rebuild = crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
        workspace_path: options.workspace_path.clone(),
        database_path: options.database_path.clone(),
        index_dir: None,
        dry_run: false,
    })
    .unwrap();
    assert_eq!(
        rebuild.status,
        crate::core::index::IndexRebuildStatus::Success
    );
    let reader = DbConnection::open_file_read_only(fixture.root.join(".ee/ee.db")).unwrap();
    let report = run_search_with_read_connection(&options, &reader).unwrap();
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].doc_id, matching);
    assert_eq!(
        report.results[0].ranking_components_json().unwrap()["inputs"]["anchorMatchExactMatches"],
        1
    );
    let diagnostic = run_diag_search(&options).unwrap();
    assert_eq!(diagnostic.final_report.results.len(), 1);
    assert_eq!(diagnostic.final_report.results[0].doc_id, matching);
}

#[test]
fn anchor_ranking_ignores_forged_metadata_and_unadmitted_preloads() {
    let fixture = Fixture::new();
    let now = Utc::now();
    let id = fixture.memory_with_content(1, 1.0, 1.0, now, ANCHOR_OTHER_BODY);
    let mut hits = fixture.search().results;
    let mut options = fixture.options();
    options.query = "qualityquasar `src/engine/cache/queue.rs`".to_owned();
    let query_anchors = crate::search::query::query_anchor_match_context(&options.query);
    hits[0].metadata = Some(serde_json::json!({
        "content": ANCHOR_MATCH_BODY,
        "anchors": query_anchors.anchors,
        "qualityScoring": {
            "observedSignals": { "anchorMatch": true },
            "components": { "anchorMatch": 1000.0, "finalScore": 1000.0 }
        }
    }));
    apply_quality_scoring(
        &options,
        &mut hits,
        SearchScoringConfig::default(),
        now,
        Some(&fixture.db),
        None,
        None,
        &mut Vec::new(),
    );
    let scoring = hits[0].ranking_components_json().unwrap();
    assert_eq!(scoring["observedSignals"]["anchorMatch"], true);
    assert_eq!(scoring["inputs"]["anchorMatchExactMatches"], 0);
    assert_eq!(scoring["components"]["anchorMatch"], 0.0);

    // A preload without the global admission proof cannot establish authority,
    // even if it contains the desired text. A failed live read stays neutral.
    let mut preloaded = fixture.db.get_memories_batch(&[id.as_str()]).unwrap();
    preloaded.get_mut(&id).unwrap().content = ANCHOR_MATCH_BODY.to_owned();
    apply_quality_scoring(
        &options,
        &mut hits,
        SearchScoringConfig::default(),
        now,
        None,
        Some(&preloaded),
        None,
        &mut Vec::new(),
    );
    let scoring = hits[0].ranking_components_json().unwrap();
    assert_eq!(scoring["observedSignals"]["anchorMatch"], false);
    assert!(scoring["inputs"]["anchorMatch"].is_null());
    assert!(scoring["inputs"]["anchorMatchExactMatches"].is_null());
    assert!(scoring["inputs"]["anchorMatchSource"].is_null());
    assert_eq!(scoring["components"]["anchorMatch"], 0.0);
}

#[test]
fn live_anchor_matches_respect_the_cap_and_a_disabled_bias() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let body = "qualityquasar `src/engine.rs` `EE_PACK_TRACE` `ee.response.v2`";
    fixture.memory_with_content(1, 1.0, 1.0, now, body);
    let mut options = fixture.options();
    options.query = body.to_owned();
    let reader = DbConnection::open_file_read_only(fixture.root.join(".ee/ee.db")).unwrap();
    let mut hits = run_search_with_read_connection(&options, &reader)
        .unwrap()
        .results;
    assert_eq!(hits.len(), 1);
    apply_quality_scoring(
        &options,
        &mut hits,
        SearchScoringConfig::default(),
        now,
        Some(&reader),
        None,
        None,
        &mut Vec::new(),
    );
    let boosted = hits[0].ranking_score();
    let scoring = hits[0].ranking_components_json().unwrap();
    assert_eq!(scoring["inputs"]["anchorMatchExactMatches"], 3);
    assert_eq!(scoring["inputs"]["anchorMatchCapped"], true);
    assert!((scoring["components"]["anchorMatch"].as_f64().unwrap() - 0.08).abs() < 1.0e-6);
    apply_quality_scoring(
        &options,
        &mut hits,
        SearchScoringConfig {
            anchor_match_bias_cap: 0.0,
            ..SearchScoringConfig::default()
        },
        now,
        Some(&reader),
        None,
        None,
        &mut Vec::new(),
    );
    let scoring = hits[0].ranking_components_json().unwrap();
    assert_eq!(scoring["observedSignals"]["anchorMatch"], true);
    assert_eq!(scoring["inputs"]["anchorMatchExactMatches"], 3);
    assert_eq!(scoring["inputs"]["anchorMatchCapped"], true);
    assert_eq!(scoring["components"]["anchorMatch"], 0.0);
    assert!((boosted - hits[0].ranking_score() - 0.08).abs() < 1.0e-6);
}

#[test]
fn native_rule_maturity_and_negative_counters_affect_real_search() {
    let fixture = Fixture::new();
    for (number, maturity, negative) in [
        (1_u128, "candidate", 0),
        (2, "validated", 1),
        (3, "validated", 0),
    ] {
        let id = crate::models::RuleId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        fixture
            .db
            .insert_procedural_rule(
                &id,
                &CreateProceduralRuleInput {
                    workspace_id: fixture.workspace.clone(),
                    content: BODY.to_owned(),
                    confidence: 1.0,
                    utility: 1.0,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    scope: "workspace".to_owned(),
                    scope_pattern: None,
                    maturity: maturity.to_owned(),
                    protected: false,
                    source_memory_ids: Vec::new(),
                    tags: Vec::new(),
                },
            )
            .unwrap();
        fixture.db.execute_raw(&format!(
            "UPDATE procedural_rules SET created_at = '2026-01-01T00:00:00Z', negative_feedback_count = {negative} WHERE id = '{id}'"
        )).unwrap();
    }
    let report = fixture.search();
    let expected: Vec<String> = [3_u128, 2, 1]
        .into_iter()
        .map(|number| crate::models::RuleId::from_uuid(uuid::Uuid::from_u128(number)).to_string())
        .collect();
    assert_eq!(
        report
            .results
            .iter()
            .map(|hit| hit.doc_id.clone())
            .collect::<Vec<_>>(),
        expected,
    );
    assert_eq!(
        report.results[2].ranking_components_json().unwrap()["components"]["maturity"],
        0.5,
    );
    assert_eq!(
        report.results[1].ranking_components_json().unwrap()["inputs"]["harmfulCount"],
        1,
    );
}

#[test]
fn evidence_outcomes_change_search_pack_and_handoff_ranking_without_rewriting_relevance() {
    let fixture = Fixture::new();
    let first = fixture.evidence(0x901, BODY);
    let second = fixture.evidence(0x902, BODY);
    fixture.feedback("evidence", &first, 0x901, "neutral");
    let _embedder = fixture.publish_index();
    let reference = Utc::now() + chrono::Duration::minutes(1);
    let mut options = fixture.options();
    options.as_of = Some(reference);
    let mut pack_options = native_handoff_pack_options(&fixture, reference);
    pack_options.max_results = Some(1);
    pack_options.relevance_floor = Some(0.0);
    pack_options.output_options.cache_json_response = true;
    let mut previous: Option<PackSearchHandoff> = None;
    let mut raw_relevance = None;
    for signal in ["neutral", "harmful", "helpful"] {
        fixture
            .db
            .execute_raw(&format!(
                "UPDATE feedback_events SET signal = '{signal}' WHERE target_type = 'evidence'"
            ))
            .unwrap();
        if let Some(old) = previous.take() {
            assert!(!old.snapshot_matches(&options, &fixture.db));
        }
        let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
        let report = run_search_with_read_connection(&options, &reader).unwrap();
        assert_eq!(report.results.len(), 2);
        let expected = if signal == "harmful" { &second } else { &first };
        assert_eq!(&report.results[0].doc_id, expected);
        for hit in &report.results {
            let scoring = hit.ranking_components_json().unwrap();
            assert_eq!(scoring["entityType"], "evidence");
            assert_eq!(scoring["observedSignals"]["harmfulPenalty"], true);
            assert_eq!(
                scoring["inputs"]["harmfulCount"],
                usize::from(signal == "harmful" && hit.doc_id == first)
            );
            for unobserved in ["recency", "confidence", "utility", "maturity", "scopeMatch"] {
                assert_eq!(scoring["observedSignals"][unobserved], false);
            }
            if let Some(raw) = raw_relevance {
                assert_eq!(hit.relevance_score(), raw);
            } else {
                raw_relevance = Some(hit.relevance_score());
            }
        }
        let first_hit = report
            .results
            .iter()
            .find(|hit| hit.doc_id == first)
            .unwrap();
        let second_hit = report
            .results
            .iter()
            .find(|hit| hit.doc_id == second)
            .unwrap();
        assert_eq!(first_hit.score, second_hit.score);
        assert_eq!(first_hit.lexical_score, second_hit.lexical_score);
        assert_eq!(first_hit.relevance_score(), second_hit.relevance_score());
        if signal == "harmful" {
            assert!(first_hit.ranking_relevance_score() < second_hit.ranking_relevance_score());
        } else {
            assert_eq!(
                first_hit.ranking_relevance_score(),
                second_hit.ranking_relevance_score()
            );
        }
        let mut limited = options.clone();
        limited.limit = 1;
        let mut handoff = run_pack_search(&limited).unwrap();
        assert_eq!(handoff.report.results.len(), 1);
        assert_eq!(&handoff.report.results[0].doc_id, expected);
        handoff.revalidate(&limited, &reader);
        assert_eq!(&handoff.report.results[0].doc_id, expected);
        assert_eq!(
            run_diag_search(&limited).unwrap().final_report.results[0].doc_id,
            *expected,
        );
        let canonical = crate::core::context::run_context_pack(&pack_options).unwrap();
        assert_eq!(canonical.data.pack.evidence_items.len(), 1);
        assert_eq!(&canonical.data.pack.evidence_items[0].evidence_id, expected);
        assert_eq!(canonical.data.pack.evidence_items[0].content, BODY);
        assert_eq!(
            canonical.data.pack.evidence_items[0].relevance.into_inner(),
            report.results[0].ranking_relevance_score(),
        );
        let provider = |search_options: &SearchOptions, _: bool| {
            run_pack_search(search_options)
                .map_err(|error| SearchDegradation::daemon_fallback(&error.to_string()))
        };
        let remote = crate::core::context::run_context_pack_with_search_provider(
            &pack_options,
            "pack",
            &provider,
        )
        .unwrap();
        assert_eq!(remote.response.data.pack, canonical.data.pack);
        assert!(
            !remote
                .response
                .data
                .degraded
                .iter()
                .any(|entry| entry.code == "daemon_search_fallback")
        );
        previous = Some(run_pack_search(&options).unwrap());
    }
    assert_eq!(fixture.db.count_table_rows("pack_records").unwrap(), 0);
}

#[test]
fn published_search_and_diagnostics_overretrieve_before_quality_top_one() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    fixture.memory(1, 0.1, 1.0, now);
    let strong = fixture.memory(2, 1.0, 1.0, now);
    let mut options = fixture.options();
    options.limit = 1;
    let _embedder = crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace);
    fixture.db.close().unwrap();
    let rebuild = crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
        workspace_path: options.workspace_path.clone(),
        database_path: options.database_path.clone(),
        index_dir: None,
        dry_run: false,
    })
    .unwrap();
    assert_eq!(
        rebuild.status,
        crate::core::index::IndexRebuildStatus::Success
    );
    let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    let report = run_search_with_read_connection(&options, &reader).unwrap();
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].doc_id, strong);
    let diagnostic = run_diag_search(&options).unwrap();
    assert_eq!(diagnostic.final_report.results.len(), 1);
    assert_eq!(diagnostic.final_report.results[0].doc_id, strong);
}

#[test]
fn published_search_filters_matching_candidates_before_top_one_and_diagnostics() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let note = fixture.memory(1, 1.0, 1.0, now);
    let other_failure = fixture.memory_with_kind(2, 0.8, 1.0, now, BODY, "failure");
    let matching = fixture.memory_with_kind(3, 0.4, 1.0, now, BODY, "failure");
    fixture
        .db
        .set_memory_typed_fields_json(&other_failure, Some(r#"{"family":"other-cache"}"#))
        .unwrap();
    fixture
        .db
        .set_memory_typed_fields_json(&matching, Some(r#"{"family":"target-cache"}"#))
        .unwrap();
    let mut options = fixture.options();
    options.limit = 1;
    let _embedder = fixture.publish_index();
    fixture.db.close().unwrap();

    // The wrong-kind note ranks first; the wrong-field failure ranks ahead
    // of the matching failure. Both filters must refill from the larger
    // retrieval pool instead of removing the already-truncated top result.
    for (kind, fields, expected, considered) in [
        (None, Vec::new(), Some(note.as_str()), 3),
        (Some("failure"), Vec::new(), Some(other_failure.as_str()), 2),
        (
            None,
            vec![TypedMemoryFieldFilter::parse("family=target-cache").unwrap()],
            Some(matching.as_str()),
            1,
        ),
        (
            Some("failure"),
            vec![TypedMemoryFieldFilter::parse("family=target-cache").unwrap()],
            Some(matching.as_str()),
            1,
        ),
        (Some("decision"), Vec::new(), None, 0),
        (
            Some("failure"),
            vec![TypedMemoryFieldFilter::parse("family=missing-cache").unwrap()],
            None,
            0,
        ),
    ] {
        let run = run_search_with_performance_and_filters(&options, kind, &fields).unwrap();
        assert_eq!(
            run.report
                .results
                .iter()
                .map(|hit| hit.doc_id.as_str())
                .collect::<Vec<_>>(),
            expected.into_iter().collect::<Vec<_>>()
        );
        let audit = run.audit_facts.as_ref().unwrap();
        assert_eq!(audit.kept, run.report.results.len());
        assert_eq!(audit.floor_counts.considered, considered);
        assert_eq!(audit.floor_counts.passed, considered);
        assert_eq!(run.report.candidates_below_floor, 0);
        assert_eq!(
            run.report.status,
            if expected.is_some() {
                SearchStatus::Success
            } else {
                SearchStatus::NoResults
            }
        );
        if expected.is_none() {
            let assist = run.report.query_assist.as_ref().unwrap();
            assert_eq!(assist.candidate_count, 0);
            assert!(assist.did_you_mean.is_empty());
            assert!(run.report.degraded.iter().all(|entry| !matches!(
                entry.code.as_str(),
                "no_relevant_results" | "low_recall_after_floor"
            )));
        }
    }
}

#[test]
fn published_kind_filters_include_native_rules_and_keep_typed_fields_memory_only() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let memory_rule = fixture.memory_with_kind(1, 1.0, 1.0, now, BODY, "rule");
    let anti_pattern = fixture.memory_with_kind(2, 1.0, 1.0, now, BODY, "anti-pattern");
    let fact = fixture.memory_with_kind(3, 1.0, 1.0, now, BODY, "fact");
    let evidence = fixture.evidence(4, BODY);
    fixture
        .db
        .set_memory_typed_fields_json(&memory_rule, Some(r#"{"condition":"before release"}"#))
        .unwrap();
    fixture
        .db
        .set_memory_typed_fields_json(&anti_pattern, Some(r#"{"trigger":"before release"}"#))
        .unwrap();
    // Search keeps draft and deprecated rules available for inspection; only
    // context-pack admission restricts native rules to candidate/validated.
    let native: Vec<_> = ["draft", "candidate", "validated", "deprecated"]
        .into_iter()
        .enumerate()
        .map(|(number, maturity)| fixture.rule(10 + number as u128, BODY, maturity))
        .collect();
    let mut rules = native.clone();
    rules.push(memory_rule.clone());
    let mut all = rules.clone();
    all.extend([anti_pattern.clone(), fact.clone(), evidence]);
    let options = fixture.options();
    let _embedder = fixture.publish_index();
    fixture.db.close().unwrap();

    for (kind, field, expected) in [
        (None, None, all),
        (Some("rule"), None, rules),
        (Some("anti-pattern"), None, vec![anti_pattern.clone()]),
        (Some("fact"), None, vec![fact]),
        (
            None,
            Some("condition=before release"),
            vec![memory_rule.clone()],
        ),
        (
            Some("rule"),
            Some("condition=before release"),
            vec![memory_rule],
        ),
        (
            Some("anti-pattern"),
            Some("condition=before release"),
            Vec::new(),
        ),
        (
            None,
            Some("trigger=before release"),
            vec![anti_pattern.clone()],
        ),
        (
            Some("anti-pattern"),
            Some("trigger=before release"),
            vec![anti_pattern],
        ),
        (Some("rule"), Some("trigger=before release"), Vec::new()),
    ] {
        let fields: Vec<_> = field
            .map(|field| TypedMemoryFieldFilter::parse(field).unwrap())
            .into_iter()
            .collect();
        let run = run_search_with_performance_and_filters(&options, kind, &fields).unwrap();
        assert_eq!(
            run.report
                .results
                .iter()
                .map(|hit| hit.doc_id.clone())
                .collect::<BTreeSet<_>>(),
            expected.iter().cloned().collect::<BTreeSet<_>>(),
            "kind={kind:?}, field={field:?}",
        );
        assert_eq!(
            run.audit_facts.as_ref().unwrap().floor_counts.considered,
            expected.len()
        );
        assert_eq!(
            run.report.status,
            if expected.is_empty() {
                SearchStatus::NoResults
            } else {
                SearchStatus::Success
            }
        );
        for hit in run
            .report
            .results
            .iter()
            .filter(|hit| native.contains(&hit.doc_id))
        {
            let metadata = hit.metadata.as_ref().unwrap();
            assert_eq!(metadata["source"], "rule");
            assert_eq!(metadata["kind"], "rule");
            assert!(metadata["entity_revision"].as_str().is_some());
        }
    }
}

#[test]
fn native_rule_kind_refill_rejects_stale_and_unadmitted_index_candidates() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let short = "qualityquasar qualityquasar";
    let mut documents = Vec::new();
    // Neither of the first two retrieval windows contains an admissible
    // requested rule: native-looking index orphans and wrong-kind memories
    // must not consume the ranking pool or imply that the query is exhausted.
    for number in 1..=120 {
        let id = crate::models::RuleId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        documents.push(IndexableDocument::new(id, short).with_metadata("kind", "rule"));
        let memory = fixture.memory_with_content(number, 1.0, 1.0, now, short);
        documents.push(IndexableDocument::new(memory, short).with_metadata("kind", "rule"));
    }
    let tombstoned = fixture.rule(201, short, "validated");
    fixture.db.execute_raw(&format!(
        "UPDATE procedural_rules SET tombstoned_at = '2026-01-01T00:00:00Z' WHERE id = '{tombstoned}'"
    )).unwrap();
    let superseded = fixture.rule(202, short, "superseded");
    let quarantined = fixture.rule(203, short, "validated");
    fixture
        .db
        .insert_feedback_quarantine_for_recovery(&crate::db::StoredFeedbackQuarantine {
            id: "fq_00000000000000000000000203".to_owned(),
            workspace_id: fixture.workspace.clone(),
            source_id: "rule-kind-filter-review".to_owned(),
            target_type: "rule".to_owned(),
            target_id: quarantined.clone(),
            signal: "harmful".to_owned(),
            weight: 0.5,
            source_type: "outcome_observed".to_owned(),
            proposed_event_id: None,
            recorded_at: "2026-01-01T00:00:00Z".to_owned(),
            reason: "Pending rule review".to_owned(),
            event_reason: None,
            evidence_json: None,
            session_id: None,
            raw_event_hash: format!("blake3:{:064x}", 203),
            status: "pending".to_owned(),
            reviewed_at: None,
            reviewed_by: None,
            released_feedback_event_id: None,
        })
        .unwrap();
    let stale = fixture.rule(204, short, "validated");
    for id in [tombstoned, superseded, quarantined] {
        documents.push(IndexableDocument::new(id, short).with_metadata("kind", "rule"));
    }
    documents.push(
        IndexableDocument::new(stale, short)
            .with_metadata("kind", "rule")
            .with_metadata("entity_revision", "stale-rule-revision"),
    );
    let evidence = fixture.evidence(205, short);
    documents.push(IndexableDocument::new(evidence.clone(), short).with_metadata("kind", "rule"));
    let matching = fixture.rule(206, BODY, "validated");
    // Native identity and current DB authority outrank stale indexed kind.
    documents.push(IndexableDocument::new(matching.as_str(), BODY).with_metadata("kind", "fact"));
    let _producer = build_filtered_candidate_test_index(&fixture, documents);
    let mut options = fixture.options();
    options.limit = 1;
    let index = options.resolve_index_dir();
    let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    crate::core::run_cli_with_cx(Duration::from_secs(120), |cx| async move {
        let snapshot =
            rule_admission::memory_revisions::RevisionReadSnapshot::begin(&reader).unwrap();
        let filters = SearchMemoryFilters {
            kind: Some("rule"),
            fields: &[],
        };
        let candidate_filter = SearchCandidateFilter::Workspace {
            connection: &reader,
            filters,
            pinned_evidence: None,
        };
        for id in [evidence.as_str(), "rule_not-a-canonical-id"] {
            let forged = SearchHit {
                doc_id: id.to_owned(),
                score: 1.0,
                source: ScoreSource::Lexical,
                fast_score: None,
                quality_score: None,
                lexical_score: Some(1.0),
                rerank_score: None,
                metadata: Some(serde_json::json!({"source": "rule", "kind": "rule"})),
                explanation: None,
            };
            assert!(!candidate_filter.matches(&forged).unwrap());
        }
        for include_tombstoned in [false, true] {
            options.include_tombstoned = include_tombstoned;
            let mut trace = SearchPerformanceTrace::default();
            let result = search_filtered_sync_with_performance(
                &cx,
                &index,
                &options,
                100,
                SearchSourceMode::LexicalOnly,
                Deterministic::from_seed(0),
                SearchRerankRuntime::disabled(),
                SearchFusionWeights::default(),
                None,
                Some((&options, &reader)),
                SearchCandidateFilter::Workspace {
                    connection: &reader,
                    filters,
                    pinned_evidence: None,
                },
                &mut trace,
            )
            .await
            .unwrap();
            assert_eq!(
                trace
                    .timings
                    .iter()
                    .filter(|timing| timing.name == "searchSync::lexicalSearch")
                    .count(),
                3
            );
            assert!(result.degraded.is_empty());
            let mut degraded = result.degraded;
            let admitted =
                rule_admission::admit_hits(&options, result.hits, &mut degraded, Some(&reader));
            assert_eq!(admitted.len(), 1);
            assert_eq!(admitted[0].doc_id, matching);
            assert_eq!(admitted[0].metadata.as_ref().unwrap()["kind"], "rule");
            assert_eq!(
                degraded
                    .iter()
                    .filter(|entry| entry.code == "rule_live_admission_filtered")
                    .count(),
                1
            );
        }
        snapshot.finish().unwrap();
    })
    .unwrap();
}

#[test]
fn published_memory_filters_refill_past_the_initial_candidate_pool() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    // Short, repeated query terms rank ahead of the longer matching memory in
    // the real lexical index. Instant starts at 50 and doubles each round.
    // The requested kind+field pair is outside even the first 200 hits.
    for number in 1..=240 {
        let kind = if number <= 120 { "note" } else { "failure" };
        let id =
            fixture.memory_with_kind(number, 1.0, 1.0, now, "qualityquasar qualityquasar", kind);
        if kind == "failure" {
            fixture
                .db
                .set_memory_typed_fields_json(&id, Some(r#"{"family":"other-cache"}"#))
                .unwrap();
        }
    }
    let matching = fixture.memory_with_kind(241, 0.4, 1.0, now, BODY, "failure");
    fixture
        .db
        .set_memory_typed_fields_json(&matching, Some(r#"{"family":"target-cache"}"#))
        .unwrap();
    let mut options = fixture.options();
    options.limit = 1;
    let _embedder = fixture.publish_index();
    fixture.db.close().unwrap();

    let rounds = |run: &SearchPerformanceRun| {
        run.performance
            .timings
            .iter()
            .filter(|timing| timing.name == "searchSync::lexicalSearch")
            .count()
    };
    let unfiltered = run_search_with_performance_and_filters(&options, None, &[]).unwrap();
    assert_eq!(unfiltered.report.results.len(), 1);
    assert_eq!(rounds(&unfiltered), 1, "unfiltered search remains one pass");
    assert_ne!(unfiltered.report.results[0].doc_id, matching);

    let kind_only =
        run_search_with_performance_and_filters(&options, Some("failure"), &[]).unwrap();
    assert_eq!(kind_only.report.results.len(), 1);
    assert_eq!(
        kind_only.report.results[0].metadata.as_ref().unwrap()["kind"],
        "failure"
    );
    assert_eq!(
        kind_only
            .audit_facts
            .as_ref()
            .unwrap()
            .floor_counts
            .considered,
        quality_scoring_candidate_limit(options.limit, options.speed) as usize,
        "refill the ranking pool, not only the one displayed result"
    );
    assert!(rounds(&kind_only) > 1);

    let fields = [TypedMemoryFieldFilter::parse("family=target-cache").unwrap()];
    for kind in [None, Some("failure")] {
        let run = run_search_with_performance_and_filters(&options, kind, &fields).unwrap();
        assert_eq!(run.report.status, SearchStatus::Success);
        assert_eq!(run.report.results.len(), 1);
        assert_eq!(run.report.results[0].doc_id, matching);
        assert_eq!(rounds(&run), 4, "50, 100, 200, then 400 candidates");
        assert_eq!(run.audit_facts.as_ref().unwrap().floor_counts.considered, 1);
        assert_eq!(run.audit_facts.as_ref().unwrap().kept, 1);
        assert!(
            run.report
                .degraded
                .iter()
                .all(|entry| { entry.code != "search_filter_candidate_budget_exhausted" })
        );
    }

    let missing = run_search_with_performance_and_filters(&options, Some("decision"), &[]).unwrap();
    assert_eq!(missing.report.status, SearchStatus::NoResults);
    assert_eq!(rounds(&missing), 4, "exhaust all 241 memories");
    assert!(
        missing
            .report
            .degraded
            .iter()
            .all(|entry| { entry.code != "search_filter_candidate_budget_exhausted" })
    );
}

#[test]
fn published_scoped_search_refills_past_assertions_for_memories_and_native_rules() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    for number in 1..=240 {
        fixture.memory_with_content(number, 1.0, 1.0, now, "qualityquasar qualityquasar");
    }
    fixture
        .db
        .execute_raw("UPDATE memories SET trust_class = 'agent_assertion'")
        .unwrap();
    let memory = fixture.memory(241, 1.0, 1.0, now);
    let rule = crate::models::RuleId::from_uuid(uuid::Uuid::from_u128(242)).to_string();
    fixture
        .db
        .insert_procedural_rule(
            &rule,
            &CreateProceduralRuleInput {
                workspace_id: fixture.workspace.clone(),
                content: BODY.to_owned(),
                confidence: 1.0,
                utility: 1.0,
                importance: 0.5,
                trust_class: "human_explicit".to_owned(),
                scope: "workspace".to_owned(),
                scope_pattern: None,
                maturity: "validated".to_owned(),
                protected: false,
                source_memory_ids: Vec::new(),
                tags: Vec::new(),
            },
        )
        .unwrap();
    let mut options = fixture.options();
    options.limit = 2;
    let _embedder = fixture.publish_index();
    fixture.db.close().unwrap();
    let rounds = |run: &SearchPerformanceRun| {
        run.performance
            .timings
            .iter()
            .filter(|timing| timing.name == "searchSync::lexicalSearch")
            .count()
    };

    let unscoped = run_search_with_performance_and_filters(&options, None, &[]).unwrap();
    assert_eq!(rounds(&unscoped), 1);
    assert!(
        unscoped
            .report
            .results
            .iter()
            .all(|hit| { hit.doc_id != memory && hit.doc_id != rule })
    );

    options.memory_scope = MemoryScope::Verified;
    let scoped = run_search_with_performance_and_filters(&options, None, &[]).unwrap();
    assert_eq!(scoped.report.status, SearchStatus::Success);
    assert_eq!(
        scoped
            .report
            .results
            .iter()
            .map(|hit| hit.doc_id.clone())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([memory, rule.clone()]),
    );
    assert_eq!(rounds(&scoped), 4, "50, 100, 200, then 400 candidates");
    assert_eq!(scoped.report.scope_stats.candidates_excluded_by_scope, 240);
    assert_eq!(
        scoped
            .report
            .degraded
            .iter()
            .filter(|entry| entry.code == "scope_excluded_evidence")
            .count(),
        1,
        "admission probes must not duplicate final diagnostics"
    );
    let native = scoped
        .report
        .results
        .iter()
        .find(|hit| hit.doc_id == rule)
        .unwrap();
    assert_eq!(native.metadata.as_ref().unwrap()["source"], "rule");
    assert!(
        scoped
            .report
            .degraded
            .iter()
            .all(|entry| { entry.code != "search_filter_candidate_budget_exhausted" })
    );

    options.strict_scope = true;
    let strict = run_search_with_performance_and_filters(&options, None, &[]).unwrap();
    assert_eq!(strict.report.status, SearchStatus::NoResults);
    assert!(strict.report.results.is_empty());
    assert_eq!(strict.report.scope_stats.strict_violations, 240);
    assert_eq!(
        strict
            .report
            .degraded
            .iter()
            .filter(|entry| entry.code == "scope_strict_excluded_evidence")
            .count(),
        1,
        "rejected candidates must reach the final strict-scope gate"
    );
}

#[test]
fn live_admission_refills_past_tombstones_and_preserves_inclusion_flags() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let mut documents = Vec::new();
    for number in 1..=240 {
        let content = "qualityquasar qualityquasar";
        let id = fixture.memory_with_content(number, 1.0, 1.0, now, content);
        fixture.db.tombstone_memory(&id).unwrap();
        // Deliberately retain an obsolete index projection. The source row,
        // not its indexed body, decides whether it occupies a ranking slot.
        documents.push(IndexableDocument::new(id, content));
    }
    let matching = fixture.memory(241, 1.0, 1.0, now);
    documents.push(IndexableDocument::new(matching.as_str(), BODY));
    let _producer = build_filtered_candidate_test_index(&fixture, documents);
    let mut options = fixture.options();
    options.limit = 1;
    let index = options.resolve_index_dir();
    let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    crate::core::run_cli_with_cx(Duration::from_secs(120), |cx| async move {
        let snapshot =
            rule_admission::memory_revisions::RevisionReadSnapshot::begin(&reader).unwrap();
        for include_tombstoned in [false, true] {
            options.include_tombstoned = include_tombstoned;
            let mut trace = SearchPerformanceTrace::default();
            let result = search_filtered_sync_with_performance(
                &cx,
                &index,
                &options,
                100,
                SearchSourceMode::LexicalOnly,
                Deterministic::from_seed(0),
                SearchRerankRuntime::disabled(),
                SearchFusionWeights::default(),
                None,
                Some((&options, &reader)),
                SearchCandidateFilter::Workspace {
                    connection: &reader,
                    filters: SearchMemoryFilters::default(),
                    pinned_evidence: None,
                },
                &mut trace,
            )
            .await
            .unwrap();
            let rounds = trace
                .timings
                .iter()
                .filter(|timing| timing.name == "searchSync::lexicalSearch")
                .count();
            assert_eq!(rounds, if include_tombstoned { 1 } else { 3 });
            assert!(result.degraded.is_empty());
            let mut degraded = result.degraded;
            let visible = apply_tombstone_visibility_collecting(
                &options,
                result.hits,
                &mut degraded,
                Some(&reader),
                None,
            );
            if include_tombstoned {
                assert_eq!(visible.len(), 100);
                assert!(visible.iter().all(|hit| hit.doc_id != matching));
            } else {
                assert_eq!(result.raw_candidate_count, 241);
                assert_eq!(visible.len(), 1);
                assert_eq!(visible[0].doc_id, matching);
                assert_eq!(
                    degraded
                        .iter()
                        .filter(|entry| entry.code == "tombstoned_filtered")
                        .count(),
                    1,
                );
            }
        }
        snapshot.finish().unwrap();
    })
    .unwrap();
}

#[test]
fn filtered_collection_preserves_exclusion_admission_after_runtime_recovery() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let matching = fixture.memory_with_kind(121, 1.0, 1.0, now, BODY, "failure");
    let mut documents = (1..=120)
        .map(|number| {
            let id = MemoryId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
            // These high-ranking index-only identities cannot authorize a
            // source exclusion. Their removal must not imply exhaustion.
            IndexableDocument::new(id, "qualityquasar qualityquasar")
        })
        .collect::<Vec<_>>();
    documents.push(IndexableDocument::new(matching.as_str(), BODY));
    let producer = build_filtered_candidate_test_index(&fixture, documents);
    producer.fail_inference.store(true, Ordering::Relaxed);
    for (source_mode, restore_sources) in [
        (SearchSourceMode::LexicalOnly, false),
        (SearchSourceMode::SemanticOnly, false),
        (SearchSourceMode::Hybrid, false),
        (SearchSourceMode::Hybrid, true),
    ] {
        if restore_sources {
            // Give the native hybrid arm real text to check. These notes
            // still cannot satisfy the requested failure filter.
            for number in 1..=120 {
                fixture.memory_with_content(number, 1.0, 1.0, now, "qualityquasar qualityquasar");
            }
        }
        let mut options = fixture.options();
        options.query = "qualityquasar -excludedword".to_owned();
        let index = options.resolve_index_dir();
        let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
        let matching = matching.as_str();
        let producer = producer.clone();
        crate::core::run_cli_with_cx(Duration::from_secs(60), |cx| async move {
            producer.embeds.store(0, Ordering::Relaxed);
            let mut trace = SearchPerformanceTrace::default();
            let result = search_filtered_sync_with_performance(
                &cx,
                &index,
                &options,
                100,
                source_mode,
                Deterministic::from_seed(0),
                SearchRerankRuntime::disabled(),
                SearchFusionWeights::default(),
                Some(producer),
                Some((&options, &reader)),
                SearchCandidateFilter::Workspace {
                    connection: &reader,
                    pinned_evidence: None,
                    filters: SearchMemoryFilters {
                        kind: Some("failure"),
                        fields: &[],
                    },
                },
                &mut trace,
            )
            .await;
            if source_mode == SearchSourceMode::Hybrid && !restore_sources {
                // The native lexical arm must verify every candidate for
                // negations. An inference outage cannot mask that refusal.
                assert_eq!(
                    result.err().map(|error| error.to_string()),
                    Some(search_exclusion_source_error().to_string()),
                    "missing exclusion text must stop hybrid search"
                );
                return;
            }
            let result = result.unwrap();
            assert_eq!(result.applied, SearchSourceMode::LexicalOnly);
            assert_eq!(result.hits.len(), 1, "{source_mode:?}");
            assert_eq!(result.hits[0].doc_id, matching, "{source_mode:?}");
            assert_eq!(result.raw_candidate_count, 121);
            assert_eq!(
                trace
                    .timings
                    .iter()
                    .filter(|timing| timing.name == "searchSync::planCache")
                    .count(),
                2,
                "source admission or kind filtering must trigger a second round"
            );
            assert_eq!(
                trace
                    .timings
                    .iter()
                    .filter(|timing| timing.name == "searchSync::twoTierOpen")
                    .count(),
                usize::from(source_mode.uses_embeddings()),
                "recovery must not reinitialize the semantic lane on retry"
            );
            assert_eq!(
                result
                    .degraded
                    .iter()
                    .filter(|entry| entry.code == "source_mode_fallback")
                    .count(),
                usize::from(source_mode.uses_embeddings())
            );
            assert!(
                result
                    .degraded
                    .iter()
                    .all(|entry| { entry.code != "search_filter_candidate_budget_exhausted" })
            );
        })
        .unwrap();
    }
}

#[test]
fn filtered_semantic_negations_refill_a_native_post_filter_shortage() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let mut documents = Vec::new();
    let mut expected = BTreeSet::new();
    for number in 1..=420 {
        let (kind, content) = if number <= 320 {
            ("note", "qualityquasar qualityquasar excludedword")
        } else {
            ("failure", BODY)
        };
        let id = fixture.memory_with_kind(number, 1.0, 1.0, now, content, kind);
        documents.push(IndexableDocument::new(id.as_str(), content));
        if kind == "failure" {
            expected.insert(id);
        }
    }
    let producer = build_filtered_candidate_test_index(&fixture, documents);
    let mut options = fixture.options();
    options.query = "qualityquasar -excludedword".to_owned();
    let index = options.resolve_index_dir();
    let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    crate::core::run_cli_with_cx(Duration::from_secs(120), |cx| async move {
        for source_mode in [SearchSourceMode::SemanticOnly, SearchSourceMode::Hybrid] {
            let mut trace = SearchPerformanceTrace::default();
            let result = search_filtered_sync_with_performance(
                &cx,
                &index,
                &options,
                100,
                source_mode,
                Deterministic::from_seed(0),
                SearchRerankRuntime::disabled(),
                SearchFusionWeights::default(),
                Some(producer.clone()),
                Some((&options, &reader)),
                SearchCandidateFilter::Workspace {
                    connection: &reader,
                    pinned_evidence: None,
                    filters: SearchMemoryFilters {
                        kind: Some("failure"),
                        fields: &[],
                    },
                },
                &mut trace,
            )
            .await
            .unwrap();
            assert_eq!(result.applied, source_mode);
            assert_eq!(
                result
                    .hits
                    .iter()
                    .map(|hit| hit.doc_id.clone())
                    .collect::<BTreeSet<_>>(),
                expected,
                "{source_mode:?} must reach matching memories below native negations"
            );
            assert_eq!(
                trace
                    .timings
                    .iter()
                    .filter(|timing| timing.name == "searchSync::planCache")
                    .count(),
                1,
                "native negation refill should supply all 100 matches in one ee round"
            );
            assert!(result.degraded.is_empty());
        }
    })
    .unwrap();
}

fn build_filtered_candidate_test_index(
    fixture: &Fixture,
    documents: Vec<IndexableDocument>,
) -> Arc<SemanticIdentityFixture> {
    let producer = Arc::new(SemanticIdentityFixture::new(256));
    let build_producer = producer.clone();
    let index = fixture.options().resolve_index_dir();
    crate::core::run_cli_with_cx(Duration::from_secs(120), |cx| async move {
        IndexBuilder::new(&index)
            .with_embedder_stack(EmbedderStack::from_parts(build_producer, None))
            .add_documents(documents.clone())
            .build(&cx)
            .await
            .unwrap();
        crate::core::index::build_lexical_tier(&cx, &index, &documents)
            .await
            .unwrap();
    })
    .unwrap();
    producer
}

#[test]
fn filtered_collection_reports_a_real_candidate_ceiling_without_claiming_absence() {
    let fixture = Fixture::new();
    let mut documents = (1..=FILTERED_SEARCH_CANDIDATE_CEILING)
        .map(|number| {
            IndexableDocument::new(
                format!("candidate-{number:05}"),
                if number < FILTERED_SEARCH_CANDIDATE_CEILING {
                    "qualityquasar qualityquasar exhaustionneedle"
                } else {
                    "qualityquasar qualityquasar"
                },
            )
        })
        .collect::<Vec<_>>();
    let matching = "candidate-beyond-ceiling";
    documents.push(IndexableDocument::new(matching, BODY));
    let _producer = build_filtered_candidate_test_index(&fixture, documents);
    let mut options = fixture.options();
    let index = options.resolve_index_dir();
    let admitted = BTreeSet::from([matching.to_owned()]);
    crate::core::run_cli_with_cx(Duration::from_secs(120), |cx| async move {
        for (query, raw_count, capped) in [
            ("qualityquasar", 4096, true),
            ("exhaustionneedle", 4095, false),
        ] {
            options.query = query.to_owned();
            let mut trace = SearchPerformanceTrace::default();
            let result = search_filtered_sync_with_performance(
                &cx,
                &index,
                &options,
                100,
                SearchSourceMode::LexicalOnly,
                Deterministic::from_seed(0),
                SearchRerankRuntime::disabled(),
                SearchFusionWeights::default(),
                None,
                None,
                SearchCandidateFilter::Global(&admitted),
                &mut trace,
            )
            .await
            .unwrap();
            assert!(result.hits.is_empty());
            assert_eq!(result.raw_candidate_count, raw_count);
            assert_eq!(result.degraded.len(), usize::from(capped));
            if capped {
                assert_eq!(
                    result.degraded[0],
                    SearchDegradation::filter_candidate_budget_exhausted("global", 4096, 0, 1)
                );
            }
            assert_eq!(
                trace
                    .timings
                    .iter()
                    .filter(|timing| timing.name == "searchSync::lexicalSearch")
                    .count(),
                7,
                "100, 200, 400, 800, 1600, 3200, 4096"
            );
        }
    })
    .unwrap();
}

#[test]
fn empty_search_with_memory_filters_keeps_empty_result_diagnostics() {
    let fixture = Fixture::new();
    let options = fixture.options();
    let _embedder = fixture.publish_empty_index();
    fixture.db.close().unwrap();
    let fields = [TypedMemoryFieldFilter::parse("family=target-cache").unwrap()];
    let run = run_search_with_performance_and_filters(&options, Some("failure"), &fields).unwrap();
    assert_eq!(run.report.status, SearchStatus::NoResults);
    assert!(run.report.results.is_empty());
    assert_eq!(run.audit_facts.as_ref().unwrap().kept, 0);
    assert_eq!(run.report.query_assist.as_ref().unwrap().candidate_count, 0);
}

#[test]
fn global_memory_filters_use_the_global_snapshot_before_top_one() {
    const GLOBAL_CHILD: &str = "EE_TEST_GLOBAL_TYPED_SEARCH_FILTERS";
    if std::env::var_os(GLOBAL_CHILD).is_some() {
        assert_global_memory_filters_use_the_global_snapshot();
        return;
    }
    let global_root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("core::search::quality_tests::global_memory_filters_use_the_global_snapshot_before_top_one")
        .arg("--nocapture")
        .env(GLOBAL_CHILD, "1")
        .env("XDG_DATA_HOME", global_root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "global filtered search child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

struct GlobalQualityFixture {
    paths: crate::core::global_store::GlobalStorePaths,
    db: DbConnection,
    workspace: String,
}

impl GlobalQualityFixture {
    fn new(paths: crate::core::global_store::GlobalStorePaths) -> Self {
        let (db, workspace) =
            crate::core::global_store::open_or_create_global_store(&paths).unwrap();
        Self {
            paths,
            db,
            workspace,
        }
    }

    fn memory(&self, number: u128, created: DateTime<Utc>) -> String {
        let id = MemoryId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        let created = created.to_rfc3339();
        self.db
            .insert_memory(
                &id,
                &CreateMemoryInput {
                    workspace_id: self.workspace.clone(),
                    content: BODY.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "note".to_owned(),
                    workflow_id: None,
                    confidence: 1.0,
                    utility: 1.0,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    provenance_uri: Some("manual://global-feedback-quality".to_owned()),
                    tags: Vec::new(),
                    valid_from: Some(created.clone()),
                    valid_to: None,
                },
            )
            .unwrap();
        self.db.execute_raw(&format!(
            "UPDATE memories SET created_at = '{created}', updated_at = '{created}' WHERE id = '{id}'"
        )).unwrap();
        id
    }

    fn feedback(&self, number: u128, target_type: &str, id: &str, signal: &str, at: DateTime<Utc>) {
        self.db
            .insert_feedback_event_for_recovery(&StoredFeedbackEvent {
                id: format!("fb_{number:026}"),
                workspace_id: self.workspace.clone(),
                target_type: target_type.to_owned(),
                target_id: id.to_owned(),
                signal: signal.to_owned(),
                weight: 1.0,
                source_type: "human_explicit".to_owned(),
                source_id: None,
                reason: None,
                evidence_json: None,
                session_id: None,
                applied_at: None,
                created_at: at.to_rfc3339(),
            })
            .unwrap();
    }
}

#[test]
fn global_feedback_changes_search_quality_and_preserves_local_collisions() {
    const GLOBAL_CHILD: &str = "EE_TEST_GLOBAL_FEEDBACK_QUALITY";
    if std::env::var_os(GLOBAL_CHILD).is_none() {
        let global_root = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("core::search::quality_tests::global_feedback_changes_search_quality_and_preserves_local_collisions")
            .arg("--nocapture")
            .env(GLOBAL_CHILD, "1")
            .env("XDG_DATA_HOME", global_root.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "global feedback search child failed: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        return;
    }
    let fixture = Fixture::new();
    let created = Utc::now() - chrono::Duration::days(1);
    let local_clean = fixture.memory(301, 1.0, 1.0, created);
    let local_harmful = fixture.memory(302, 1.0, 1.0, created);
    fixture.harmful(&local_harmful, 1);
    let _local_embedder = fixture.publish_index();
    let local_handoff = run_pack_search(&fixture.options()).unwrap();
    assert!(local_handoff.snapshot_matches(&fixture.options(), &fixture.db));
    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = true\n",
    )
    .unwrap();
    let global = GlobalQualityFixture::new(
        crate::core::global_store::default_global_store_paths_from_env().unwrap(),
    );
    assert_eq!(global.memory(301, created), local_clean);
    assert_eq!(global.memory(302, created), local_harmful);
    let harmful = global.memory(303, created);
    let helpful = global.memory(304, created);
    let clean = global.memory(305, created);
    let future = global.memory(306, created);
    for (number, signal) in ["negative", "harmful", "contradiction", "inaccurate"]
        .into_iter()
        .enumerate()
    {
        global.feedback(number as u128, "memory", &harmful, signal, created);
        global.feedback(number as u128 + 10, "memory", &local_clean, signal, created);
    }
    global.feedback(20, "memory", &helpful, "helpful", created);
    global.feedback(21, "memory", &helpful, "positive", created);
    global.feedback(22, "rule", &clean, "harmful", created);
    global.feedback(23, "memory", &local_harmful, "helpful", created);
    global.feedback(
        24,
        "memory",
        &future,
        "harmful",
        Utc::now() + chrono::Duration::days(1),
    );
    let _global_embedder =
        crate::core::index::install_test_hash_workspace_embedder(&global.workspace);
    assert!(
        !local_handoff.snapshot_matches(&fixture.options(), &fixture.db),
        "a local handoff cannot prove an enabled global store or its outcomes"
    );
    for published in [false, true] {
        if published {
            crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
                workspace_path: global.paths.root.clone(),
                database_path: Some(global.paths.database_path.clone()),
                index_dir: Some(global.paths.index_dir.clone()),
                dry_run: false,
            })
            .unwrap();
        }
        // Retrieval-only handoffs never reconcile the absent index, so both
        // the live source and published global retrieval paths are covered.
        let options = fixture.options();
        let mut handoff = run_pack_search(&options).unwrap();
        assert!(handoff.can_reuse_for_pack());
        let before = serde_json::to_value(&handoff.report.results).unwrap();
        let validated = handoff.validate_snapshot(&options, &fixture.db).unwrap();
        let memories = handoff.revalidate_with_feedback(&options, &fixture.db, Some(&validated));
        assert_eq!(
            serde_json::to_value(&handoff.report.results).unwrap(),
            before
        );
        assert_eq!(memories[&local_clean].workspace_id, fixture.workspace);
        assert_eq!(memories[&local_harmful].workspace_id, fixture.workspace);
        assert_eq!(memories[&harmful].workspace_id, global.workspace);
        drop(validated);
        let report = &handoff.report;
        assert_eq!(report.status, SearchStatus::Success);
        assert_eq!(report.results.len(), 6);
        let by_id = report
            .results
            .iter()
            .map(|hit| (hit.doc_id.as_str(), hit))
            .collect::<BTreeMap<_, _>>();
        for (id, count) in [
            (&local_clean, 0),
            (&local_harmful, 1),
            (&harmful, 4),
            (&helpful, 0),
            (&clean, 0),
            (&future, 0),
        ] {
            let scoring = by_id[id.as_str()].ranking_components_json().unwrap();
            assert_eq!(
                scoring["inputs"]["harmfulCount"], count,
                "{id}, published={published}"
            );
            assert_eq!(scoring["observedSignals"]["harmfulPenalty"], true);
            assert_eq!(scoring["inputs"]["confidence"], 1.0);
        }
        let harmed = by_id[harmful.as_str()];
        for id in [&helpful, &clean, &future] {
            let positive_control = by_id[id.as_str()];
            assert_eq!(harmed.relevance_score(), positive_control.relevance_score());
            assert!(harmed.ranking_score() < positive_control.ranking_score());
        }
        assert!(
            !report
                .degraded
                .iter()
                .any(|entry| entry.code == "search_quality_signals_unavailable")
        );
    }
    // The public read-connection route does not request a preload output.
    // Global bodies, confidence and feedback must still reach its scorer.
    let report = fixture.search();
    let scoring = report
        .results
        .iter()
        .find(|hit| hit.doc_id == harmful)
        .unwrap()
        .ranking_components_json()
        .unwrap();
    assert_eq!(scoring["inputs"]["harmfulCount"], 4);
    assert_eq!(scoring["inputs"]["confidence"], 1.0);

    put_anchor_state(
        &global.db,
        &local_clean,
        MemoryAnchorKind::Path,
        "src/global.rs",
        MemoryAnchorFreshnessState::Stale,
    );
    put_anchor_state(
        &fixture.db,
        &local_clean,
        MemoryAnchorKind::Path,
        "src/local.rs",
        MemoryAnchorFreshnessState::Current,
    );
    put_anchor_state(
        &global.db,
        &clean,
        MemoryAnchorKind::Path,
        "src/global.rs",
        MemoryAnchorFreshnessState::Stale,
    );
    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = true\n[retrieval]\nstale_anchor_penalty = 0.5\n",
    )
    .unwrap();
    let report = fixture.search();
    for (id, expected) in [(&local_clean, "current"), (&clean, "stale")] {
        let hit = report.results.iter().find(|hit| &hit.doc_id == id).unwrap();
        let scoring = hit.ranking_components_json().unwrap();
        assert_eq!(scoring["observedSignals"]["freshnessDrift"], true);
        assert_eq!(scoring["inputs"]["freshnessDrift"], expected);
    }
}

#[test]
fn global_feedback_projection_uses_the_body_snapshot_and_exact_cutoff() {
    let fixture = Fixture::new();
    let directory = tempfile::tempdir().unwrap();
    let global = GlobalQualityFixture::new(crate::core::global_store::GlobalStorePaths::from_root(
        directory.path(),
    ));
    let reference = DateTime::parse_from_rfc3339("2026-09-28T12:00:00.123456789Z")
        .unwrap()
        .with_timezone(&Utc);
    let id = global.memory(401, reference - chrono::Duration::days(1));
    global.feedback(1, "memory", &id, "harmful", reference);
    global.feedback(
        2,
        "memory",
        &id,
        "negative",
        reference + chrono::Duration::nanoseconds(1),
    );
    global.feedback(3, "memory", &id, "helpful", reference);
    let mut feedback = None;
    let memories = crate::core::global_store::read_global_store_memories_with_observer_at(
        &global.paths,
        false,
        Some(reference),
        |_, _| {
            // Another connection commits after body admission. The following
            // batched observation must retain both the old body and old harm.
            global
                .db
                .execute_raw("UPDATE feedback_events SET signal = 'helpful'")
                .map_err(|error| error.to_string())?;
            global
                .db
                .execute_raw("UPDATE memories SET confidence = 0.5")
                .map_err(|error| error.to_string())?;
            Ok(true)
        },
        |connection, memories| {
            feedback = Some(GlobalMemoryFeedbackSnapshot::read(
                connection, memories, reference,
            )?);
            Ok(())
        },
    )
    .unwrap();
    let feedback = feedback.unwrap();
    assert_eq!(feedback.harmful_count(&memories[0], reference), Some(1));
    assert_eq!(memories[0].confidence, 1.0);
    assert_eq!(
        feedback.harmful_count(&memories[0], reference + chrono::Duration::nanoseconds(1)),
        None
    );
    let global_ids = [id.clone()].into_iter().collect();
    let preloaded = memories
        .into_iter()
        .map(|memory| (memory.id.clone(), memory))
        .collect();
    let mut hits = vec![SearchHit {
        doc_id: id.clone(),
        score: 0.8,
        source: ScoreSource::Lexical,
        fast_score: None,
        quality_score: None,
        lexical_score: Some(0.8),
        rerank_score: None,
        metadata: Some(
            serde_json::json!({"harmfulCount": 0, "qualityScoring": {"inputs": {"harmfulCount": 0}}}),
        ),
        explanation: None,
    }];
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut hits,
        SearchScoringConfig::default(),
        reference,
        Some(&fixture.db),
        Some(&preloaded),
        Some(&global_ids),
        None,
        Some(&feedback),
        &mut Vec::new(),
    );
    let scoring = hits[0].ranking_components_json().unwrap();
    assert_eq!(scoring["inputs"]["harmfulCount"], 1);
    assert_eq!(scoring["inputs"]["confidence"], 1.0);
    assert!(scoring["components"]["harmfulPenalty"].as_f64().unwrap() < 1.0);
    let fresh_snapshot = read_global_search_memories(
        &global.paths,
        &fixture.options(),
        SearchMemoryFilters::default(),
        reference,
    )
    .unwrap()
    .unwrap();
    let fresh = fresh_snapshot.memories;
    let fresh_feedback = fresh_snapshot.feedback;
    fresh_snapshot.source.finish().unwrap();
    assert_eq!(fresh[0].confidence, 0.5);
    assert_eq!(fresh_feedback.harmful_count(&fresh[0], reference), Some(0));
    // A matching ID from another workspace cannot borrow observed zero.
    let mut foreign = fresh[0].clone();
    foreign.workspace_id = fixture.workspace.clone();
    assert_eq!(fresh_feedback.harmful_count(&foreign, reference), None);
    global.db.execute_raw("UPDATE feedback_events SET signal = 'harmful', created_at = 'PRIVATE-BAD-FEEDBACK-TIME'").unwrap();
    let error = read_global_search_memories(
        &global.paths,
        &fixture.options(),
        SearchMemoryFilters::default(),
        reference,
    )
    .err()
    .unwrap();
    assert!(error.contains("optional global lane was withheld"));
    assert!(!error.contains("PRIVATE-BAD-FEEDBACK-TIME"));
}

fn assert_global_memory_filters_use_the_global_snapshot() {
    let fixture = Fixture::new();
    fixture.memory(1, 1.0, 1.0, Utc::now());
    let _local_embedder = fixture.publish_index();
    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = true\n",
    )
    .unwrap();
    let paths = crate::core::global_store::default_global_store_paths_from_env().unwrap();
    let (global, workspace) =
        crate::core::global_store::open_or_create_global_store(&paths).unwrap();
    let mut ids = Vec::new();
    for (number, kind, confidence, fields) in [
        (2, "note", 1.0, None),
        (3, "failure", 0.8, Some(r#"{"family":"other-cache"}"#)),
        (4, "failure", 0.4, Some(r#"{"family":"target-cache"}"#)),
    ] {
        let id = MemoryId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        global
            .insert_memory(
                &id,
                &CreateMemoryInput {
                    workspace_id: workspace.clone(),
                    content: BODY.to_owned(),
                    level: "semantic".to_owned(),
                    kind: kind.to_owned(),
                    workflow_id: None,
                    confidence,
                    utility: 1.0,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    provenance_uri: Some("manual://global-typed-filters".to_owned()),
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .unwrap();
        global.set_memory_typed_fields_json(&id, fields).unwrap();
        assert!(fixture.db.get_memory(&id).unwrap().is_none());
        ids.push(id);
    }
    // Exercise a published index whose first candidate pool contains only
    // excluded kinds. Filtering the admitted source rows alone is insufficient
    // if the subsequent index search is still capped before those rows appear.
    for number in 100..220 {
        let id = MemoryId::from_uuid(uuid::Uuid::from_u128(number)).to_string();
        global
            .insert_memory(
                &id,
                &CreateMemoryInput {
                    workspace_id: workspace.clone(),
                    content: "qualityquasar qualityquasar".to_owned(),
                    level: "semantic".to_owned(),
                    kind: "note".to_owned(),
                    workflow_id: None,
                    confidence: 1.0,
                    utility: 1.0,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    provenance_uri: Some("manual://global-typed-filters".to_owned()),
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .unwrap();
    }
    let fields = [TypedMemoryFieldFilter::parse("family=target-cache").unwrap()];
    let mut options = fixture.options();
    options.limit = 1;
    let search = |scope, kind, fields: &[TypedMemoryFieldFilter]| {
        let mut options = options.clone();
        options.memory_scope = scope;
        // Exercise the canonical held-snapshot path without reconciliation,
        // keeping both unpublished and published global retrieval observable.
        crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
            run_search_with_performance_and_filters_with_cx_and_reconcile_timeout(
                &cx,
                &options,
                kind,
                fields,
                Duration::ZERO,
                Duration::from_secs(30),
                None,
                true,
                false,
                false,
            )
            .await
        })
        .unwrap()
        .unwrap()
    };
    let _global_embedder = crate::core::index::install_test_hash_workspace_embedder(&workspace);
    for published in [false, true] {
        if published {
            let rebuilt =
                crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
                    workspace_path: paths.root.clone(),
                    database_path: Some(paths.database_path.clone()),
                    index_dir: Some(paths.index_dir.clone()),
                    dry_run: false,
                })
                .unwrap();
            assert_eq!(
                rebuilt.status,
                crate::core::index::IndexRebuildStatus::Success
            );
        }
        for scope in [MemoryScope::Workspace, MemoryScope::Global] {
            let unfiltered = search(scope, None, &[]);
            assert_eq!(unfiltered.report.results.len(), 1);
            assert_eq!(
                unfiltered.report.results[0].metadata.as_ref().unwrap()["kind"],
                "note"
            );
            let kind_only = search(scope, Some("failure"), &[]);
            assert_eq!(kind_only.report.results.len(), 1);
            assert_eq!(kind_only.report.results[0].doc_id, ids[1]);
            let matching = search(scope, Some("failure"), &fields);
            assert_eq!(matching.report.status, SearchStatus::Success);
            assert_eq!(matching.report.results.len(), 1);
            assert_eq!(matching.report.results[0].doc_id, ids[2]);
            assert_eq!(matching.audit_facts.as_ref().unwrap().kept, 1);
            assert_eq!(
                matching
                    .audit_facts
                    .as_ref()
                    .unwrap()
                    .floor_counts
                    .considered,
                1
            );
            assert_eq!(
                matching.report.results[0].metadata.as_ref().unwrap()["storeLane"],
                crate::core::global_store::GLOBAL_PROVENANCE_LANE
            );
            let missing = search(scope, Some("decision"), &[]);
            assert_eq!(missing.report.status, SearchStatus::NoResults);
            assert!(missing.report.results.is_empty());
            assert!(missing.report.query_assist.unwrap().did_you_mean.is_empty());
        }
    }

    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = false\n",
    )
    .unwrap();
    let disabled = search(MemoryScope::Workspace, Some("failure"), &fields);
    assert!(disabled.report.results.is_empty());
    assert!(
        disabled
            .report
            .degraded
            .iter()
            .any(|entry| entry.code == "global_lane_disabled")
    );

    // Change the sidecar after the helper has read/admitted the memory body.
    // Filtering must still see the old fields in that same global snapshot.
    let admitted = crate::core::global_store::read_global_store_memories_filtered_at(
        &paths,
        false,
        None,
        |connection, memory| {
            if memory.id != ids[2] {
                return Ok(false);
            }
            global
                .set_memory_typed_fields_json(&memory.id, Some(r#"{"family":"new-cache"}"#))
                .map_err(|error| error.to_string())?;
            typed_memory_matches(connection, memory, Some("failure"), &fields)
                .map_err(|error| error.to_string())
        },
    )
    .unwrap();
    assert_eq!(admitted.len(), 1);
    assert_eq!(admitted[0].id, ids[2]);
    assert!(
        global
            .get_memory_typed_fields_json(&ids[2])
            .unwrap()
            .unwrap()
            .contains("new-cache")
    );
    let error = crate::core::global_store::read_global_store_memories_filtered_at(
        &paths,
        false,
        None,
        |_, _| Err("PRIVATE-FILTER-READ-CANARY".to_owned()),
    )
    .unwrap_err();
    assert!(error.contains("optional global lane was withheld"));
    assert!(!error.contains("PRIVATE-FILTER-READ-CANARY"));
}

#[test]
fn global_filter_collisions_obey_local_authority_before_top_one() {
    const GLOBAL_CHILD: &str = "EE_TEST_GLOBAL_FILTER_COLLISIONS";
    if std::env::var_os(GLOBAL_CHILD).is_some() {
        assert_global_filter_collisions_obey_local_authority();
        return;
    }
    let global_root = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("core::search::quality_tests::global_filter_collisions_obey_local_authority_before_top_one")
        .arg("--nocapture")
        .env(GLOBAL_CHILD, "1")
        .env("XDG_DATA_HOME", global_root.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "global collision search child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

fn assert_global_filter_collisions_obey_local_authority() {
    let fixture = Fixture::new();
    let now = Utc::now();
    let wrong_kind = fixture.memory(101, 1.0, 1.0, now);
    let wrong_field = fixture.memory_with_kind(102, 0.9, 1.0, now, BODY, "failure");
    fixture
        .db
        .set_memory_typed_fields_json(&wrong_field, Some(r#"{"family":"other-cache"}"#))
        .unwrap();
    let matching_local = fixture.memory_with_kind(104, 0.2, 1.0, now, BODY, "failure");
    fixture
        .db
        .set_memory_typed_fields_json(&matching_local, Some(r#"{"family":"kept-local"}"#))
        .unwrap();
    let _local_embedder = fixture.publish_index();
    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = true\n",
    )
    .unwrap();
    let paths = crate::core::global_store::default_global_store_paths_from_env().unwrap();
    let (global, workspace) =
        crate::core::global_store::open_or_create_global_store(&paths).unwrap();
    let replacement = MemoryId::from_uuid(uuid::Uuid::from_u128(103)).to_string();
    for (id, confidence, fields) in [
        (&wrong_kind, 1.0, r#"{"family":"target-cache"}"#),
        (&wrong_field, 0.9, r#"{"family":"target-cache"}"#),
        (&replacement, 0.4, r#"{"family":"target-cache"}"#),
        (&matching_local, 0.2, r#"{"family":"kept-local"}"#),
    ] {
        global
            .insert_memory(
                id,
                &CreateMemoryInput {
                    workspace_id: workspace.clone(),
                    content: BODY.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "failure".to_owned(),
                    workflow_id: None,
                    confidence,
                    utility: 1.0,
                    importance: 0.5,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    provenance_uri: Some("manual://global-filter-collision".to_owned()),
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .unwrap();
        global
            .set_memory_typed_fields_json(id, Some(fields))
            .unwrap();
    }
    let mut options = fixture.options();
    options.limit = 1;
    let search = |kind, fields: &[TypedMemoryFieldFilter]| {
        let options = &options;
        crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
            run_search_with_performance_and_filters_with_cx_and_reconcile_timeout(
                &cx,
                options,
                kind,
                fields,
                Duration::ZERO,
                Duration::from_secs(30),
                None,
                true,
                false,
                false,
            )
            .await
        })
        .unwrap()
        .unwrap()
    };
    let _global_embedder = crate::core::index::install_test_hash_workspace_embedder(&workspace);
    for published in [false, true] {
        if published {
            crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
                workspace_path: paths.root.clone(),
                database_path: Some(paths.database_path.clone()),
                index_dir: Some(paths.index_dir.clone()),
                dry_run: false,
            })
            .unwrap();
        }
        let unfiltered = search(None, &[]);
        assert_eq!(unfiltered.report.results[0].doc_id, wrong_kind);
        assert_ne!(
            unfiltered.report.results[0].metadata.as_ref().unwrap()["storeLane"],
            crate::core::global_store::GLOBAL_PROVENANCE_LANE
        );
        let kind_only = search(Some("failure"), &[]);
        assert_eq!(kind_only.report.results.len(), 1);
        assert_eq!(kind_only.report.results[0].doc_id, wrong_field);

        let fields = [TypedMemoryFieldFilter::parse("family=target-cache").unwrap()];
        for kind in [None, Some("failure")] {
            let matching = search(kind, &fields);
            assert_eq!(matching.report.status, SearchStatus::Success);
            assert_eq!(matching.report.results.len(), 1);
            assert_eq!(matching.report.results[0].doc_id, replacement);
            assert_eq!(
                matching
                    .audit_facts
                    .as_ref()
                    .unwrap()
                    .floor_counts
                    .considered,
                1
            );
            assert_eq!(matching.report.candidates_below_floor, 0);
            assert_eq!(
                matching.report.results[0].metadata.as_ref().unwrap()["storeLane"],
                crate::core::global_store::GLOBAL_PROVENANCE_LANE
            );
            assert!(matching.report.query_assist.as_ref().is_none_or(|assist| {
                assist
                    .did_you_mean
                    .iter()
                    .all(|hit| hit.doc_id != wrong_kind && hit.doc_id != wrong_field)
            }));
        }
        let fields = [TypedMemoryFieldFilter::parse("family=kept-local").unwrap()];
        let matching = search(Some("failure"), &fields);
        assert_eq!(matching.report.results.len(), 1);
        assert_eq!(matching.report.results[0].doc_id, matching_local);
        assert_ne!(
            matching.report.results[0].metadata.as_ref().unwrap()["storeLane"],
            crate::core::global_store::GLOBAL_PROVENANCE_LANE
        );
    }
}

#[test]
fn global_memory_ownership_admission_uses_the_pinned_local_source() {
    let fixture = Fixture::new();
    let id = fixture.memory(111, 0.8, 1.0, Utc::now());
    let mut global_only = fixture.db.get_memory(&id).unwrap().unwrap();
    global_only.id = MemoryId::from_uuid(uuid::Uuid::from_u128(112)).to_string();
    let candidates = vec![
        fixture.db.get_memory(&id).unwrap().unwrap(),
        global_only.clone(),
    ];
    let reader =
        DbConnection::open_file_read_only(fixture.options().resolve_database_path()).unwrap();
    reader.begin_read_snapshot().unwrap();
    assert!(reader.get_memory(&id).unwrap().is_some());

    // A later local owner must not change the already-pinned candidate set.
    assert_eq!(fixture.memory(112, 0.8, 1.0, Utc::now()), global_only.id);
    let mut pinned = candidates.clone();
    retain_global_memories_without_local_owners(&reader, &mut pinned).unwrap();
    assert_eq!(
        pinned.iter().map(|memory| &memory.id).collect::<Vec<_>>(),
        vec![&global_only.id],
        "ownership must use the held local snapshot"
    );
    reader.rollback_read_snapshot().unwrap();
    let mut current = candidates.clone();
    retain_global_memories_without_local_owners(&reader, &mut current).unwrap();
    assert!(
        current.is_empty(),
        "both IDs now have authoritative local owners"
    );

    // A failed local read cannot turn a global twin into source authority.
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE memories SET content = X'ff' WHERE id = '{id}'"
        ))
        .unwrap();
    let mut malformed = candidates.clone();
    assert!(retain_global_memories_without_local_owners(&reader, &mut malformed).is_err());
    assert_eq!(malformed, candidates, "failed admission must stay atomic");

    let missing = DbConnection::open_memory().unwrap();
    assert!(missing.get_memory(&id).is_err());
    let mut unavailable = candidates.clone();
    assert!(retain_global_memories_without_local_owners(&missing, &mut unavailable).is_err());
    assert_eq!(unavailable, candidates);
    retain_global_memories_without_local_owners(&missing, &mut Vec::new()).unwrap();
}

#[test]
fn unavailable_feedback_is_neutral_and_never_claims_observed_zero_harm() {
    let fixture = Fixture::new();
    let id = fixture.memory(1, 0.8, 0.7, Utc::now());
    let mut hits = fixture.search().results;
    let memories = fixture.db.get_memories_by_id_seeks(&[&id]).unwrap();
    let missing = DbConnection::open_memory().unwrap();
    let now = Utc::now();
    assert!(
        missing
            .memory_harmful_feedback_counts_at(&fixture.workspace, &[&id], now)
            .is_err()
    );
    let mut degraded = Vec::new();
    apply_quality_scoring(
        &fixture.options(),
        &mut hits,
        SearchScoringConfig::default(),
        now,
        Some(&missing),
        Some(&memories),
        None,
        &mut degraded,
    );
    let scoring = hits
        .iter()
        .find(|hit| hit.doc_id == id)
        .unwrap()
        .ranking_components_json()
        .unwrap();
    assert_eq!(scoring["observedSignals"]["confidence"], true);
    assert!(scoring["inputs"]["harmfulCount"].is_null());
    assert_eq!(scoring["observedSignals"]["harmfulPenalty"], false);
    assert_eq!(scoring["components"]["harmfulPenalty"], 1.0);
    assert!(
        degraded
            .iter()
            .any(|entry| entry.code == "search_quality_signals_unavailable")
    );
}

#[test]
fn evidence_feedback_scoring_reuses_only_its_source_snapshot_and_preserves_unknown_signals() {
    let fixture = Fixture::new();
    let evidence = fixture.evidence(0x911, BODY);
    let zero = fixture.evidence(0x912, BODY);
    let reference = DateTime::parse_from_rfc3339("2026-09-28T12:00:00.123456789Z")
        .unwrap()
        .with_timezone(&Utc);
    fixture.feedback("evidence", &evidence, 0x911, "harmful");
    fixture
        .db
        .execute_raw("UPDATE feedback_events SET created_at = '2026-09-28T12:00:00.123456789Z'")
        .unwrap();
    // A different native target type cannot lend evidence an outcome, even
    // with an identical target string and a malformed matching timestamp.
    fixture.feedback("memory", &evidence, 0x912, "harmful");
    fixture.db.execute_raw(
        "UPDATE feedback_events SET created_at = 'invalid-other-target-time' WHERE target_type = 'memory'",
    ).unwrap();
    let hits = [&evidence, &zero]
        .into_iter()
        .map(|id| SearchHit {
            doc_id: id.clone(),
            score: 0.8,
            source: ScoreSource::Lexical,
            fast_score: None,
            quality_score: None,
            lexical_score: Some(0.8),
            rerank_score: None,
            metadata: None,
            explanation: None,
        })
        .collect();
    let mut hits = apply_live_evidence_visibility(
        &fixture.options(),
        hits,
        &mut Vec::new(),
        Some(&fixture.db),
    );
    assert_eq!(hits.len(), 2);
    let missing = EvidenceId::from_uuid(uuid::Uuid::from_u128(0x913)).to_string();
    let mut unowned = hits[0].clone();
    unowned.doc_id = missing.clone();
    hits.push(unowned);

    let reader =
        DbConnection::open_file_read_only(fixture.options().resolve_database_path()).unwrap();
    reader.begin_read_snapshot().unwrap();
    let (_, feedback) = search_score_calibration_with_feedback(
        &fixture.root,
        fixture.options().database_path.as_deref(),
        Some(&reader),
        reference,
    );
    let feedback = feedback.unwrap();
    let mut sql_hits = hits.clone();
    let mut sql_degraded = Vec::new();
    apply_quality_scoring(
        &fixture.options(),
        &mut sql_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        &mut sql_degraded,
    );
    let mut reused_hits = hits.clone();
    let mut reused_degraded = Vec::new();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut reused_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        Some(&feedback),
        None,
        &mut reused_degraded,
    );
    assert_eq!(
        serde_json::to_value(&sql_hits).unwrap(),
        serde_json::to_value(&reused_hits).unwrap()
    );
    assert!(sql_degraded.is_empty());
    assert!(reused_degraded.is_empty());
    for (id, expected) in [(&evidence, Some(1)), (&zero, Some(0)), (&missing, None)] {
        let scoring = reused_hits
            .iter()
            .find(|hit| &hit.doc_id == id)
            .unwrap()
            .ranking_components_json()
            .unwrap();
        assert_eq!(
            scoring["inputs"]["harmfulCount"],
            serde_json::to_value(expected).unwrap()
        );
        assert_eq!(
            scoring["observedSignals"]["harmfulPenalty"],
            expected.is_some()
        );
        assert_eq!(
            DateTime::parse_from_rfc3339(scoring["referenceTime"].as_str().unwrap())
                .unwrap()
                .with_timezone(&Utc),
            reference,
            "card expansion must receive the exact same accepted-outcome cutoff",
        );
    }
    let foreign = SearchFeedbackSnapshot {
        connection: &reader,
        workspace_id: "wsp_other".to_owned(),
        events: Vec::new(),
    };
    let mut foreign_hits = hits.clone();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut foreign_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        Some(&foreign),
        None,
        &mut Vec::new(),
    );
    assert_eq!(
        serde_json::to_value(&foreign_hits).unwrap(),
        serde_json::to_value(&sql_hits).unwrap()
    );
    drop(foreign);

    fixture
        .db
        .execute_raw("UPDATE feedback_events SET signal = 'neutral' WHERE target_type = 'evidence'")
        .unwrap();
    let mut pinned_hits = hits.clone();
    apply_quality_scoring(
        &fixture.options(),
        &mut pinned_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        &mut Vec::new(),
    );
    assert_eq!(
        serde_json::to_value(&pinned_hits).unwrap(),
        serde_json::to_value(&sql_hits).unwrap()
    );
    let fresh =
        DbConnection::open_file_read_only(fixture.options().resolve_database_path()).unwrap();
    let mut fresh_hits = hits.clone();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut fresh_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&fresh),
        None,
        None,
        Some(&feedback),
        None,
        &mut Vec::new(),
    );
    assert_eq!(
        fresh_hits
            .iter()
            .find(|hit| hit.doc_id == evidence)
            .unwrap()
            .ranking_components_json()
            .unwrap()["inputs"]["harmfulCount"],
        0
    );
    drop(feedback);
    reader.rollback_read_snapshot().unwrap();

    fixture.db.execute_raw("UPDATE feedback_events SET signal = 'harmful', created_at = 'invalid-evidence-time' WHERE target_type = 'evidence'").unwrap();
    reader.begin_read_snapshot().unwrap();
    let (_, feedback) = search_score_calibration_with_feedback(
        &fixture.root,
        fixture.options().database_path.as_deref(),
        Some(&reader),
        reference,
    );
    let feedback = feedback.unwrap();
    let mut unknown_hits = hits.clone();
    let mut unknown_degraded = Vec::new();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut unknown_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        Some(&feedback),
        None,
        &mut unknown_degraded,
    );
    let mut unavailable_sql = hits;
    let mut unavailable_degraded = Vec::new();
    apply_quality_scoring(
        &fixture.options(),
        &mut unavailable_sql,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        &mut unavailable_degraded,
    );
    assert_eq!(
        serde_json::to_value(&unknown_hits).unwrap(),
        serde_json::to_value(&unavailable_sql).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&unknown_degraded).unwrap(),
        serde_json::to_value(&unavailable_degraded).unwrap()
    );
    let scoring = unknown_hits
        .iter()
        .find(|hit| hit.doc_id == evidence)
        .unwrap()
        .ranking_components_json()
        .unwrap();
    assert!(scoring["inputs"]["harmfulCount"].is_null());
    assert_eq!(scoring["observedSignals"]["harmfulPenalty"], false);
    assert_eq!(scoring["components"]["harmfulPenalty"], 1.0);
    assert!(
        unknown_degraded
            .iter()
            .any(|entry| entry.code == "search_quality_signals_unavailable")
    );
    drop(feedback);
    reader.rollback_read_snapshot().unwrap();
}

#[test]
fn pinned_feedback_rows_match_sql_counts_and_quality_scores() {
    let fixture = Fixture::new();
    let reference = DateTime::parse_from_rfc3339("2026-09-28T12:00:00.123456789Z")
        .unwrap()
        .with_timezone(&Utc);
    let memory = fixture.memory(1, 1.0, 1.0, reference - chrono::Duration::days(1));
    let zero = fixture.memory(2, 1.0, 1.0, reference - chrono::Duration::days(1));
    let mut options = fixture.options();
    // The unpublished fixture supports current live retrieval, not historical
    // index selection. Seed source-owned hits independently of the runner's
    // clock, then apply the fixed instant only to the feedback/scoring oracle.
    options.include_future = true;
    let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    let mut hits = run_search_with_read_connection(&options, &reader)
        .unwrap()
        .results;
    assert_eq!(hits.len(), 2);
    drop(reader);
    let missing = MemoryId::from_uuid(uuid::Uuid::from_u128(3)).to_string();
    let mut unowned = hits[0].clone();
    unowned.doc_id = missing.clone();
    hits.push(unowned);
    for (number, (target_type, target, signal, created_at)) in [
        ("memory", &memory, "negative", "2026-09-28T00:00:00Z"),
        ("memory", &memory, "harmful", "2026-09-28T02:00:00+02:00"),
        (
            "memory",
            &memory,
            "contradiction",
            "2026-09-28T12:00:00.123456789Z",
        ),
        (
            "memory",
            &memory,
            "inaccurate",
            "2026-09-28T12:00:00.123456789Z",
        ),
        (
            "memory",
            &memory,
            "negative",
            "2026-09-28T12:00:00.123456789Z",
        ),
        (
            "memory",
            &memory,
            "harmful",
            "2026-09-28T12:00:00.123456790Z",
        ),
        ("memory", &memory, "inaccurate", "2026-09-28T11:00:00-02:00"),
        ("memory", &memory, "negative", "2026-09-28T13:00:00+02:00"),
        ("memory", &memory, "positive", "unrelated nonharmful time"),
        ("memory", &zero, "neutral", "unrelated neutral time"),
        ("rule", &memory, "harmful", "unrelated rule time"),
        ("memory", &missing, "harmful", "unowned memory time"),
    ]
    .into_iter()
    .enumerate()
    {
        fixture
            .db
            .insert_feedback_event_for_recovery(&StoredFeedbackEvent {
                id: format!("fb_{number:026}"),
                workspace_id: fixture.workspace.clone(),
                target_type: target_type.to_owned(),
                target_id: target.clone(),
                signal: signal.to_owned(),
                weight: if number % 2 == 0 { 0.0 } else { 10.0 },
                source_type: "human_explicit".to_owned(),
                source_id: None,
                reason: None,
                evidence_json: None,
                session_id: None,
                applied_at: (number % 2 == 0).then(|| reference.to_rfc3339()),
                created_at: created_at.to_owned(),
            })
            .unwrap();
    }
    // The initial hit reader was dropped before seeding feedback. Open a new
    // source view so the pinned SQL and reused-row paths observe that ledger.
    let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    reader.begin_read_snapshot().unwrap();
    let (_, feedback) = search_score_calibration_with_feedback(
        &fixture.root,
        fixture.options().database_path.as_deref(),
        Some(&reader),
        reference,
    );
    let feedback = feedback.unwrap();
    let ids = [memory.as_str(), zero.as_str(), memory.as_str()];
    let expected = reader
        .memory_harmful_feedback_counts_at(&fixture.workspace, &ids, reference)
        .unwrap();
    assert_eq!(expected.get(&memory), Some(&6));
    assert_eq!(expected.get(&zero), Some(&0));
    assert_eq!(
        feedback.harmful_counts_at(&ids, reference).unwrap(),
        expected
    );

    let mut sql_hits = hits.clone();
    let mut sql_degraded = Vec::new();
    apply_quality_scoring(
        &fixture.options(),
        &mut sql_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        &mut sql_degraded,
    );
    let mut reused_degraded = Vec::new();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        Some(&feedback),
        None,
        &mut reused_degraded,
    );
    assert_eq!(
        serde_json::to_value(&hits).unwrap(),
        serde_json::to_value(&sql_hits).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&reused_degraded).unwrap(),
        serde_json::to_value(&sql_degraded).unwrap()
    );
    let foreign_feedback = SearchFeedbackSnapshot {
        connection: &reader,
        workspace_id: "wsp_other".to_owned(),
        events: Vec::new(),
    };
    let mut foreign_hits = sql_hits.clone();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut foreign_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        Some(&foreign_feedback),
        None,
        &mut Vec::new(),
    );
    assert_eq!(
        serde_json::to_value(&foreign_hits).unwrap(),
        serde_json::to_value(&sql_hits).unwrap(),
        "another workspace's ledger must not establish observed zeroes"
    );
    drop(foreign_feedback);
    let unowned = hits.iter().find(|hit| hit.doc_id == missing).unwrap();
    assert!(unowned.ranking_components_json().unwrap()["inputs"]["harmfulCount"].is_null());
    drop(feedback);
    reader.rollback_read_snapshot().unwrap();
}

#[test]
fn feedback_reuse_rejects_malformed_matching_time_and_different_source_views() {
    let fixture = Fixture::new();
    let reference = Utc::now() + chrono::Duration::minutes(1);
    let memory = fixture.memory(1, 1.0, 1.0, Utc::now());
    fixture.harmful(&memory, 1);
    let hits = fixture.search().results;
    let reader =
        DbConnection::open_file_read_only(fixture.options().resolve_database_path()).unwrap();
    reader.begin_read_snapshot().unwrap();
    let (_, feedback) = search_score_calibration_with_feedback(
        &fixture.root,
        fixture.options().database_path.as_deref(),
        Some(&reader),
        reference,
    );
    let feedback = feedback.unwrap();
    fixture
        .db
        .execute_raw("UPDATE feedback_events SET signal = 'neutral'")
        .unwrap();
    let fresh =
        DbConnection::open_file_read_only(fixture.options().resolve_database_path()).unwrap();
    let mut fresh_hits = hits.clone();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut fresh_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&fresh),
        None,
        None,
        Some(&feedback),
        None,
        &mut Vec::new(),
    );
    assert_eq!(
        fresh_hits[0].ranking_components_json().unwrap()["inputs"]["harmfulCount"],
        0,
        "feedback from another connection must not replace a fresh authority read"
    );
    assert_eq!(
        feedback
            .harmful_counts_at(&[memory.as_str()], reference)
            .unwrap()
            .get(&memory),
        Some(&1)
    );
    drop(feedback);
    reader.rollback_read_snapshot().unwrap();

    fixture
        .db
        .execute_raw("UPDATE feedback_events SET signal = 'harmful', created_at = 'invalid-time'")
        .unwrap();
    reader.begin_read_snapshot().unwrap();
    let (_, feedback) = search_score_calibration_with_feedback(
        &fixture.root,
        fixture.options().database_path.as_deref(),
        Some(&reader),
        reference,
    );
    let feedback = feedback.unwrap();
    assert!(
        reader
            .memory_harmful_feedback_counts_at(&fixture.workspace, &[memory.as_str()], reference)
            .is_err()
    );
    assert!(
        feedback
            .harmful_counts_at(&[memory.as_str()], reference)
            .is_err()
    );
    let mut reused_hits = hits.clone();
    let mut reused_degraded = Vec::new();
    apply_quality_scoring_with_feedback(
        &fixture.options(),
        &mut reused_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        Some(&feedback),
        None,
        &mut reused_degraded,
    );
    let mut sql_hits = hits;
    let mut sql_degraded = Vec::new();
    apply_quality_scoring(
        &fixture.options(),
        &mut sql_hits,
        SearchScoringConfig::default(),
        reference,
        Some(&reader),
        None,
        None,
        &mut sql_degraded,
    );
    assert_eq!(
        serde_json::to_value(&reused_hits).unwrap(),
        serde_json::to_value(&sql_hits).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&reused_degraded).unwrap(),
        serde_json::to_value(&sql_degraded).unwrap()
    );
    assert!(reused_hits[0].ranking_components_json().unwrap()["inputs"]["harmfulCount"].is_null());
    assert!(
        reused_degraded
            .iter()
            .any(|entry| entry.code == "search_quality_signals_unavailable")
    );
    drop(feedback);
    reader.rollback_read_snapshot().unwrap();
}

#[test]
fn quality_reorders_reranked_hits_and_preserves_bonus_distinctions_in_pack_projection() {
    let fixture = Fixture::new();
    let now = Utc::now();
    let weak = fixture.memory(1, 0.9, 1.0, now);
    let strong = fixture.memory(2, 1.0, 1.0, now);
    let mut hits = fixture.search().results;
    for hit in &mut hits {
        hit.source = ScoreSource::Reranked;
        hit.score = if hit.doc_id == weak { 0.99 } else { 0.98 };
        hit.rerank_score = Some(hit.score);
    }
    apply_quality_scoring(
        &fixture.options(),
        &mut hits,
        SearchScoringConfig::default(),
        now,
        Some(&fixture.db),
        None,
        None,
        &mut Vec::new(),
    );
    assert_eq!(hits[0].doc_id, strong);
    assert!(hits[0].ranking_score() > 1.0 && hits[1].ranking_score() > 1.0);
    assert!(hits[0].ranking_relevance_score() > hits[1].ranking_relevance_score());
    assert!(
        hits.iter()
            .all(|hit| (0.0..=1.0).contains(&hit.ranking_relevance_score()))
    );
}

#[test]
fn handoff_rejects_new_or_mutated_feedback_and_changed_reference_time() {
    let fixture = Fixture::new();
    let id = fixture.memory(1, 1.0, 1.0, Utc::now());
    let options = fixture.options();
    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    let mut historical = options.clone();
    historical.as_of = Some(Utc::now());
    assert!(!handoff.matches_request(&historical));
    fixture.harmful(&id, 1);
    assert!(!handoff.snapshot_matches(&options, &fixture.db));
    let with_feedback = run_pack_search(&options).unwrap();
    assert!(with_feedback.snapshot_matches(&options, &fixture.db));
    let append_fingerprint = fixture
        .db
        .feedback_events_fingerprint(&fixture.workspace)
        .unwrap();
    fixture
        .db
        .execute_raw("UPDATE feedback_events SET signal = 'positive'")
        .unwrap();
    assert_eq!(
        fixture
            .db
            .feedback_events_fingerprint(&fixture.workspace)
            .unwrap(),
        append_fingerprint
    );
    assert!(!with_feedback.snapshot_matches(&options, &fixture.db));
}

#[test]
fn handoff_revalidation_keeps_the_captured_source_admission_instant() {
    let fixture = Fixture::new();
    let captured = Utc::now() - chrono::Duration::days(2);
    let created = captured - chrono::Duration::hours(1);
    let expired_since_capture = fixture.memory(1, 1.0, 1.0, created);
    let future_at_capture = fixture.memory(2, 0.9, 1.0, created);
    let superseded_since_capture = fixture.memory(3, 0.8, 1.0, created);
    let superseded_before_capture = fixture.memory(4, 0.7, 1.0, created);
    // The fixture backdates bookkeeping after insertion. Set applicability
    // explicitly too; ordinary insertion otherwise starts it at wall time.
    fixture
        .db
        .execute_raw("UPDATE memories SET valid_from = created_at")
        .unwrap();
    let boundary = (captured + chrono::Duration::hours(1)).to_rfc3339();
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE memories SET valid_to = '{boundary}' WHERE id = '{expired_since_capture}'"
        ))
        .unwrap();
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE memories SET valid_from = '{boundary}' WHERE id = '{future_at_capture}'"
        ))
        .unwrap();
    for (id, superseded_at) in [
        (
            superseded_since_capture.as_str(),
            captured + chrono::Duration::hours(1),
        ),
        (
            superseded_before_capture.as_str(),
            captured - chrono::Duration::minutes(1),
        ),
    ] {
        assert!(
            fixture
                .db
                .restore_imported_memory_supersession(id, &superseded_at.to_rfc3339())
                .unwrap()
        );
    }
    let _embedder = fixture.publish_index();
    let reader =
        DbConnection::open_file_read_only(fixture.options().resolve_database_path()).unwrap();
    reader.begin_read_snapshot().unwrap();

    for include_future in [false, true] {
        let mut options = fixture.options();
        options.as_of = Some(captured);
        options.include_future = include_future;
        let original = run_pack_search(&options).unwrap();
        assert!(original.can_reuse_for_pack());
        assert_eq!(original.scoring_reference_time(), captured);
        assert!(
            original
                .report
                .results
                .iter()
                .any(|hit| hit.doc_id == expired_since_capture)
        );
        assert!(
            original
                .report
                .results
                .iter()
                .any(|hit| hit.doc_id == superseded_since_capture)
        );
        assert!(
            original
                .report
                .results
                .iter()
                .all(|hit| hit.doc_id != superseded_before_capture)
        );
        let future = original
            .report
            .results
            .iter()
            .find(|hit| hit.doc_id == future_at_capture);
        assert_eq!(future.is_some(), include_future);
        if let Some(future) = future {
            assert_eq!(hit_indexed_validity_status(future), Some("future"));
        }
        let expected = serde_json::to_value(&original.report.results).unwrap();

        for explicit_as_of in [true, false] {
            let mut handoff = original.clone();
            let mut client_options = options.clone();
            if !explicit_as_of {
                // Model a default-clock request delivered after its temporal
                // boundary without sleeps or changing the source snapshot.
                // The original retrieval above supplies the past decision;
                // only the caller's explicit-clock/request witnesses differ.
                client_options.as_of = None;
                handoff.quality_reference_time = None;
                handoff.snapshot.request_identity =
                    global_handoff::request_identity(&client_options);
            }
            let validated = handoff
                .validate_snapshot(&client_options, &reader)
                .expect("unchanged source and feedback admit the captured decision");
            handoff.revalidate_with_feedback(&client_options, &reader, Some(&validated));
            assert_eq!(
                serde_json::to_value(&handoff.report.results).unwrap(),
                expected,
                "delivery must preserve source admission and ranking; explicit_as_of={explicit_as_of}, include_future={include_future}"
            );
        }
    }
    reader.rollback_read_snapshot().unwrap();
}

#[test]
fn query_assistance_preserves_captured_applicability_and_source_content() {
    let fixture = Fixture::new();
    let captured = Utc::now() - chrono::Duration::days(2);
    let created = captured - chrono::Duration::hours(1);
    let expired_since_capture = fixture.memory(1, 1.0, 1.0, created);
    let future_at_capture = fixture.memory(2, 1.0, 1.0, created);
    let boundary = (captured + chrono::Duration::hours(1)).to_rfc3339();
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE memories SET valid_from = created_at, valid_to = '{boundary}' WHERE id = '{expired_since_capture}'"
        ))
        .unwrap();
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE memories SET valid_from = '{boundary}' WHERE id = '{future_at_capture}'"
        ))
        .unwrap();
    let hits = [&expired_since_capture, &future_at_capture]
        .into_iter()
        .map(|id| SearchHit {
            doc_id: id.clone(),
            score: 0.01,
            source: ScoreSource::Lexical,
            fast_score: None,
            quality_score: None,
            lexical_score: Some(0.01),
            rerank_score: None,
            metadata: None,
            explanation: None,
        })
        .collect::<Vec<_>>();

    for include_future in [false, true] {
        let mut options = fixture.options();
        options.as_of = Some(captured);
        options.include_future = include_future;
        let visible =
            query_assist_visible_candidates(&options, &hits, &mut Vec::new(), Some(&fixture.db));
        assert!(
            visible
                .iter()
                .any(|hit| hit.doc_id == expired_since_capture)
        );
        let future = visible.iter().find(|hit| hit.doc_id == future_at_capture);
        assert_eq!(future.is_some(), include_future);
        if let Some(future) = future {
            assert_eq!(hit_indexed_validity_status(future), Some("future"));
        }
        for hit in &visible {
            let suggestion =
                query_assist_did_you_mean_json(hit, true, SearchContentPreview::Truncated);
            assert_eq!(suggestion["content"].as_str(), Some(BODY));
        }
    }

    // Reading the wall clock at delivery would reverse eligibility even
    // though neither the candidate set nor the source rows changed.
    let delivered = query_assist_visible_candidates(
        &fixture.options(),
        &hits,
        &mut Vec::new(),
        Some(&fixture.db),
    );
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].doc_id, future_at_capture);
    assert_eq!(hit_indexed_validity_status(&delivered[0]), Some("current"));
}

#[test]
fn handoff_rejects_config_only_fusion_changes_with_unchanged_source_and_feedback() {
    let fixture = Fixture::new();
    let memory = fixture.memory(1, 1.0, 1.0, Utc::now());
    fixture.harmful(&memory, 1);
    let config_path = fixture.root.join(".ee/config.toml");
    let config = "[memory]\ninclude_global = false\n[search]\nlexical_weight = 0.95\nsemantic_weight = 0.05\n";
    std::fs::write(&config_path, config).unwrap();
    let options = fixture.options();
    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    assert_eq!(
        handoff.fusion_weights,
        resolved_search_fusion_weights(&fixture.root).unwrap()
    );
    let generation = fixture
        .db
        .get_workspace_generation(&fixture.workspace)
        .unwrap();
    let calibration_identity = handoff.snapshot.calibration_input_identity.clone();
    assert!(calibration_identity.is_some());

    // These same-size edits change ranking without changing any source rows,
    // feedback bytes or domain-quality policy. File metadata is not a witness.
    let modified = std::fs::metadata(&config_path).unwrap().modified().unwrap();
    std::fs::write(
        &config_path,
        "[memory]\ninclude_global = false\n[search]\nlexical_weight = 0.05\nsemantic_weight = 0.95\n",
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&config_path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert_eq!(
        fixture
            .db
            .get_workspace_generation(&fixture.workspace)
            .unwrap(),
        generation
    );
    assert_eq!(
        search_score_calibration_for_workspace_cached(
            &fixture.root,
            options.database_path.as_deref(),
            Some(&fixture.db),
            handoff.snapshot.scoring_reference_time,
        )
        .input_identity(),
        calibration_identity
    );
    assert_eq!(
        resolved_search_scoring_config(&fixture.root)
            .unwrap()
            .policy_hash(),
        handoff.quality_scoring_policy
    );
    assert!(!handoff.matches_request(&options));
    assert!(!handoff.snapshot_matches(&options, &fixture.db));
    let refreshed = run_pack_search(&options).unwrap();
    assert!(refreshed.snapshot_matches(&options, &fixture.db));
    assert_ne!(refreshed.fusion_weights, handoff.fusion_weights);

    // An unrelated textual config edit with the same effective values remains
    // reusable; the handoff binds retrieval settings, not a whole-file mtime.
    std::fs::write(&config_path, format!("{config}# unrelated comment\n")).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    assert_eq!(fixture.db.count_table_rows("pack_records").unwrap(), 0);
}

#[test]
fn handoff_rejects_config_only_rerank_mode_and_top_k_changes() {
    let fixture = Fixture::new();
    fixture.memory(1, 1.0, 1.0, Utc::now());
    let config_path = fixture.root.join(".ee/config.toml");
    std::fs::write(
        &config_path,
        "[memory]\ninclude_global = false\n[search]\nrerank = 'auto'\nrerank_top_k = 17\n",
    )
    .unwrap();
    let options = fixture.options();
    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    assert_eq!(
        handoff.report.rerank_configured_mode,
        crate::config::SearchRerankMode::Auto
    );
    assert_eq!(handoff.report.rerank_configured_top_k, 17);
    for (mode, top_k) in [("off", 17), ("auto", 19)] {
        std::fs::write(
            &config_path,
            format!("[memory]\ninclude_global = false\n[search]\nrerank = '{mode}'\nrerank_top_k = {top_k}\n"),
        )
        .unwrap();
        assert_eq!(
            resolved_search_fusion_weights(&fixture.root).unwrap(),
            handoff.fusion_weights
        );
        assert_eq!(
            resolved_search_scoring_config(&fixture.root)
                .unwrap()
                .policy_hash(),
            handoff.quality_scoring_policy
        );
        assert!(!handoff.matches_request(&options));
        assert!(!handoff.snapshot_matches(&options, &fixture.db));
        assert!(
            run_pack_search(&options)
                .unwrap()
                .snapshot_matches(&options, &fixture.db)
        );
    }
}

#[test]
fn feedback_handoff_preserves_canonical_quality_order_before_candidate_truncation() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::minutes(1);
    let first = fixture.memory(1, 1.0, 1.0, now);
    let second = fixture.memory(2, 0.9, 1.0, now);
    fixture.harmful(&first, 1);
    fixture.harmful(&first, 2);
    let _embedder = fixture.publish_index();
    let mut options = fixture.options();
    options.limit = 1;
    options.as_of = Some(Utc::now() + chrono::Duration::minutes(1));
    let generation = fixture
        .db
        .get_workspace_generation(&fixture.workspace)
        .unwrap();
    let append_fingerprint = fixture
        .db
        .feedback_events_fingerprint(&fixture.workspace)
        .unwrap();
    let mut previous: Option<PackSearchHandoff> = None;
    for signal in ["neutral", "harmful", "positive", "harmful"] {
        fixture
            .db
            .execute_raw(&format!("UPDATE feedback_events SET signal = '{signal}'"))
            .unwrap();
        assert_eq!(
            fixture
                .db
                .get_workspace_generation(&fixture.workspace)
                .unwrap(),
            generation
        );
        assert_eq!(
            fixture
                .db
                .feedback_events_fingerprint(&fixture.workspace)
                .unwrap(),
            append_fingerprint
        );
        if let Some(old) = previous {
            assert!(
                !old.snapshot_matches(&options, &fixture.db),
                "a same-count edit must invalidate the old handoff"
            );
        }
        let mut handoff = run_pack_search(&options).unwrap();
        assert!(handoff.can_reuse_for_pack());
        assert!(handoff.snapshot_matches(&options, &fixture.db));
        let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
        let canonical = run_search_with_read_connection(&options, &reader).unwrap();
        assert_eq!(handoff.report.results.len(), 1);
        assert_eq!(
            handoff.report.results[0].doc_id,
            if signal == "harmful" { &second } else { &first }.as_str()
        );
        assert_eq!(
            serde_json::to_value(&handoff.report.results).unwrap(),
            serde_json::to_value(&canonical.results).unwrap()
        );
        handoff.revalidate(&options, &reader);
        assert_eq!(
            serde_json::to_value(&handoff.report.results).unwrap(),
            serde_json::to_value(&canonical.results).unwrap(),
            "client hydration must preserve the canonical scores and candidate order"
        );
        previous = Some(handoff);
    }
    assert_eq!(fixture.db.count_table_rows("pack_records").unwrap(), 0);
}

#[test]
fn feedback_calibration_edits_recompute_floor_admission_before_handoff() {
    let fixture = Fixture::new();
    let memory = fixture.memory(1, 1.0, 1.0, Utc::now());
    for number in 0..MIN_SEARCH_SCORE_CALIBRATION_SAMPLES {
        fixture.harmful(&memory, number as u128);
    }
    let _embedder = fixture.publish_index();
    let mut options = fixture.options();
    options.relevance_floor = Some(0.5);
    options.as_of = Some(Utc::now() + chrono::Duration::minutes(1));
    let append_fingerprint = fixture
        .db
        .feedback_events_fingerprint(&fixture.workspace)
        .unwrap();
    let mut previous: Option<PackSearchHandoff> = None;
    for truth in [0.1, 0.9, 0.1] {
        fixture.db.execute_raw(&format!(
            "UPDATE feedback_events SET signal = 'neutral', evidence_json = '{{\"score\":1.0,\"groundTruthRelevance\":{truth}}}'"
        )).unwrap();
        assert_eq!(
            fixture
                .db
                .feedback_events_fingerprint(&fixture.workspace)
                .unwrap(),
            append_fingerprint
        );
        if let Some(old) = previous {
            assert!(!old.snapshot_matches(&options, &fixture.db));
        }
        let handoff = run_pack_search(&options).unwrap();
        assert!(handoff.snapshot_matches(&options, &fixture.db));
        let reader = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
        let canonical = run_search_with_read_connection(&options, &reader).unwrap();
        assert_eq!(
            serde_json::to_value(&handoff.report.results).unwrap(),
            serde_json::to_value(&canonical.results).unwrap()
        );
        assert_eq!(handoff.report.results.len(), usize::from(truth > 0.5));
        previous = Some(handoff);
    }
}

#[test]
fn feedback_handoff_is_bound_to_pinned_snapshot_during_concurrent_edits() {
    let fixture = Fixture::new();
    let memory = fixture.memory(1, 1.0, 1.0, Utc::now());
    fixture.harmful(&memory, 1);
    let _embedder = fixture.publish_index();
    let mut options = fixture.options();
    options.as_of = Some(Utc::now() + chrono::Duration::minutes(1));
    let mut handoff = run_pack_search(&options).unwrap();
    let pool = registered_process_read_pool(
        DatabaseConfig::file(options.resolve_database_path()),
        PoolConfig::default_single(),
    );
    let snapshot = pool.pin_snapshot().unwrap();
    let reader = snapshot.checked_connection().unwrap();
    assert!(handoff.snapshot_matches(&options, reader));
    let feedback = handoff.validate_snapshot(&options, reader).unwrap();
    let before = serde_json::to_value(&handoff.report.results).unwrap();
    let database = options.resolve_database_path();
    std::thread::spawn(move || {
        let writer = DbConnection::open_file(database).unwrap();
        writer
            .execute_raw("UPDATE feedback_events SET signal = 'positive'")
            .unwrap();
    })
    .join()
    .unwrap();
    assert!(
        handoff.snapshot_matches(&options, reader),
        "assembly continues against its admitted source view"
    );
    handoff.revalidate_with_feedback(&options, reader, Some(&feedback));
    assert_eq!(
        serde_json::to_value(&handoff.report.results).unwrap(),
        before
    );
    drop(feedback);
    snapshot.commit().unwrap();
    let fresh = DbConnection::open_file_read_only(options.resolve_database_path()).unwrap();
    assert!(
        !handoff.snapshot_matches(&options, &fresh),
        "a subsequent request must see the new feedback"
    );
    assert!(
        run_pack_search(&options)
            .unwrap()
            .snapshot_matches(&options, &fresh)
    );
}

// This framing word participates in lexical retrieval but is deliberately
// excluded from the pack's query-subject exemption. A subject match would
// protect the low-confidence rule even without calibration.
const HANDOFF_FRAMING_TERM: &str = "workspace";

fn native_handoff_entities(fixture: &Fixture) -> (Vec<String>, String) {
    let rules = [1.0, 0.9, 0.1]
        .into_iter()
        .enumerate()
        .map(|(index, confidence)| {
            let id = crate::models::RuleId::from_uuid(uuid::Uuid::from_u128(201 + index as u128))
                .to_string();
            fixture
                .db
                .insert_procedural_rule(
                    &id,
                    &CreateProceduralRuleInput {
                        workspace_id: fixture.workspace.clone(),
                        content: format!("{HANDOFF_FRAMING_TERM} release checklist item {index}."),
                        confidence,
                        utility: 1.0,
                        importance: 0.5,
                        trust_class: "human_explicit".to_owned(),
                        scope: if index == 1 { "global" } else { "workspace" }.to_owned(),
                        scope_pattern: None,
                        maturity: "validated".to_owned(),
                        protected: false,
                        source_memory_ids: Vec::new(),
                        tags: Vec::new(),
                    },
                )
                .unwrap();
            id
        })
        .collect::<Vec<_>>();
    let session = crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(204)).to_string();
    fixture
        .db
        .insert_session(
            &session,
            &crate::db::CreateSessionInput {
                workspace_id: fixture.workspace.clone(),
                cass_session_id: "native-handoff-session".to_owned(),
                source_path: None,
                agent_name: Some("codex".to_owned()),
                model: None,
                started_at: Some("2026-01-01T00:00:00Z".to_owned()),
                ended_at: Some("2026-01-01T01:00:00Z".to_owned()),
                message_count: 1,
                token_count: None,
                content_hash: format!("blake3:{}", blake3::hash(session.as_bytes()).to_hex()),
                metadata_json: None,
            },
        )
        .unwrap();
    let evidence = crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(205)).to_string();
    let excerpt = "The workspace release checklist review completed successfully.";
    fixture
        .db
        .insert_evidence_span(
            &evidence,
            &crate::db::CreateEvidenceSpanInput {
                workspace_id: fixture.workspace.clone(),
                session_id: session,
                memory_id: None,
                producer_kind: crate::db::EvidenceProducerKind::CassImport,
                cass_span_id: "native-handoff-span".to_owned(),
                span_kind: crate::cass::CassSpanKind::Message.as_str().to_owned(),
                start_line: 1,
                end_line: 1,
                start_byte: None,
                end_byte: None,
                role: Some("assistant".to_owned()),
                excerpt: excerpt.to_owned(),
                content_hash: format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex()),
                metadata_json: None,
                inherited_redaction_classes: Vec::new(),
            },
        )
        .unwrap();
    (rules, evidence)
}

fn native_handoff_pack_options(
    fixture: &Fixture,
    reference_time: DateTime<Utc>,
) -> crate::core::context::ContextPackOptions {
    crate::core::context::ContextPackOptions {
        bead_id: None,
        task_paths: Vec::new(),
        workspace_path: fixture.root.clone(),
        database_path: Some(fixture.root.join(".ee/ee.db")),
        index_dir: None,
        query: "qualityquasar".to_owned(),
        speed: SpeedMode::Instant,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: true,
        filters: crate::models::QueryFilters::default(),
        profile: Some(ContextPackProfile::Balanced),
        max_tokens: Some(4000),
        candidate_pool: Some(16),
        max_results: Some(16),
        include_tombstoned: false,
        as_of: Some(reference_time),
        include_expired: false,
        include_future: false,
        include_stale: false,
        // Exercise the default calibrated-hit exemption from elbow admission.
        relevance_floor: None,
        redaction_level: crate::models::RedactionLevel::Minimal,
        memory_scope: MemoryScope::Workspace,
        no_global: false,
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: crate::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: Default::default(),
        persist_pack: false,
        baseline_write: None,
        no_lod: true,
    }
}

#[test]
fn handoff_native_rehydration_preserves_calibration_and_exact_pack_selection() {
    let fixture = Fixture::new();
    let (rules, evidence) = native_handoff_entities(&fixture);
    let _embedder = fixture.publish_index();
    let reference_time = Utc::now() + chrono::Duration::minutes(1);
    let mut pack_options = native_handoff_pack_options(&fixture, reference_time);
    pack_options.query = HANDOFF_FRAMING_TERM.to_owned();
    let mut search_options = fixture.options();
    search_options.query.clone_from(&pack_options.query);
    search_options.as_of = Some(reference_time);
    search_options.explain = false;
    search_options.strict_source_mode = true;
    let persistence_before =
        ["audit_log", "pack_records"].map(|table| fixture.db.count_table_rows(table).unwrap());

    let calibration_path = search_score_calibration_jsonl_path(&fixture.root);
    std::fs::create_dir_all(calibration_path.parent().unwrap()).unwrap();
    // Insufficient evidence is the negative control: the low-confidence rule
    // must still be excluded by the uncalibrated heuristic. A real calibration
    // then exempts the same native candidates without changing their scores.
    for sample_count in [1, MIN_SEARCH_SCORE_CALIBRATION_SAMPLES] {
        std::fs::write(
            &calibration_path,
            "{\"score\":0.8,\"groundTruthRelevance\":0.78}\n".repeat(sample_count),
        )
        .unwrap();
        let calibrated = sample_count >= MIN_SEARCH_SCORE_CALIBRATION_SAMPLES;
        for scope in [
            MemoryScope::Workspace,
            MemoryScope::Verified,
            MemoryScope::Global,
        ] {
            search_options.memory_scope = scope;
            let mut handoff = run_pack_search(&search_options).unwrap();
            assert!(handoff.can_reuse_for_pack());
            assert!(
                handoff
                    .report
                    .results
                    .iter()
                    .any(|hit| hit.doc_id == rules[1])
            );
            if scope == MemoryScope::Workspace {
                for id in rules.iter().chain(std::iter::once(&evidence)) {
                    let hit = handoff
                        .report
                        .results
                        .iter()
                        .find(|hit| &hit.doc_id == id)
                        .unwrap();
                    assert_eq!(hit.metadata.as_ref().unwrap()["calibrated"], calibrated);
                }
            }
            // Canonical scope admission can also replace native metadata.
            // Preserve exactly the annotations that survived it; this handoff
            // repair must not introduce a missing calibration or scope.
            let before_results = serde_json::to_value(&handoff.report.results).unwrap();
            let before_degraded = serde_json::to_value(&handoff.report.degraded).unwrap();
            let pool = registered_process_read_pool(
                DatabaseConfig::file(search_options.resolve_database_path()),
                PoolConfig::default_single(),
            );
            let snapshot = pool.pin_snapshot().unwrap();
            let reader = snapshot.checked_connection().unwrap();
            let validated = handoff.validate_snapshot(&search_options, reader).unwrap();
            let (_, queries) = crate::db::capture_query_sql_for_test(|| {
                handoff.revalidate_with_feedback(&search_options, reader, Some(&validated));
            });
            assert!(
                !serde_json::to_string(&handoff.report.results)
                    .unwrap()
                    .contains(fixture.root.to_str().unwrap()),
                "rehydrated metadata must not expose the workspace path"
            );
            assert_eq!(
                serde_json::to_value(&handoff.report.results).unwrap(),
                before_results
            );
            assert_eq!(
                serde_json::to_value(&handoff.report.degraded).unwrap(),
                before_degraded
            );
            assert!(
                !queries.iter().any(|sql| sql.contains(
                    "FROM feedback_events WHERE workspace_id = ?1 ORDER BY created_at ASC, id ASC"
                )),
                "native rehydration must reuse the validated calibration and ledger"
            );
            drop(validated);
            snapshot.commit().unwrap();
        }

        let canonical =
            crate::core::context::run_context_pack_with_performance(&pack_options, "pack").unwrap();
        let calls = AtomicUsize::new(0);
        let provider = |options: &SearchOptions, require_cached_local: bool| {
            assert!(!require_cached_local);
            calls.fetch_add(1, Ordering::SeqCst);
            let handoff = run_pack_search(options)
                .map_err(|error| SearchDegradation::daemon_fallback(&error.to_string()))?;
            // Exercise the versioned typed payload used by the actual daemon.
            PackSearchHandoff::from_value(serde_json::to_value(handoff).unwrap())
                .map_err(|error| SearchDegradation::daemon_fallback(&error.to_string()))
        };
        let remote = crate::core::context::run_context_pack_with_search_provider(
            &pack_options,
            "pack",
            &provider,
        )
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            !remote
                .response
                .data
                .degraded
                .iter()
                .any(|entry| entry.code == "daemon_search_fallback")
        );
        assert_eq!(remote.response.data.pack, canonical.response.data.pack);
        let selected = &canonical.response.data.pack.rule_items;
        assert!(selected.iter().any(|item| item.rule_id == rules[0]));
        assert_eq!(
            selected.iter().any(|item| item.rule_id == rules[2]),
            calibrated,
            "calibration must control the native rule's elbow exemption"
        );
        assert!(
            canonical
                .response
                .data
                .pack
                .evidence_items
                .iter()
                .any(|item| item.evidence_id == evidence)
        );
    }
    assert_eq!(
        ["audit_log", "pack_records"].map(|table| fixture.db.count_table_rows(table).unwrap()),
        persistence_before,
        "read-only local and daemon handoff paths must not persist packs or audits"
    );
}

#[test]
fn handoff_rejects_changed_calibration_bytes_and_incompatible_snapshot_contracts() {
    let fixture = Fixture::new();
    fixture.memory(1, 1.0, 1.0, Utc::now());
    let options = fixture.options();
    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    let path = search_score_calibration_jsonl_path(&fixture.root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "{\"score\":1.0,\"groundTruthRelevance\":0.9}\n"
            .repeat(MIN_SEARCH_SCORE_CALIBRATION_SAMPLES),
    )
    .unwrap();
    assert!(!handoff.snapshot_matches(&options, &fixture.db));
    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::fs::write(
        &path,
        "{\"score\":1.0,\"groundTruthRelevance\":0.1}\n"
            .repeat(MIN_SEARCH_SCORE_CALIBRATION_SAMPLES),
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert!(
        !handoff.snapshot_matches(&options, &fixture.db),
        "same-size same-mtime calibration replacement is not fresh"
    );

    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.snapshot_matches(&options, &fixture.db));
    let value = serde_json::to_value(&handoff).unwrap();
    let mut missing_fusion_witness = value.clone();
    missing_fusion_witness
        .as_object_mut()
        .unwrap()
        .remove("fusion_weights");
    assert!(PackSearchHandoff::from_value(missing_fusion_witness).is_err());
    let mut incomplete_fusion_witness = value.clone();
    incomplete_fusion_witness["fusion_weights"]
        .as_object_mut()
        .unwrap()
        .remove("semantic");
    assert!(PackSearchHandoff::from_value(incomplete_fusion_witness).is_err());
    let mut unknown_fusion_witness = value.clone();
    unknown_fusion_witness["fusion_weights"]["unrecognized_arm"] = serde_json::json!(0.1);
    assert!(PackSearchHandoff::from_value(unknown_fusion_witness).is_err());
    let mut old_contract = value.clone();
    old_contract["snapshot"]
        .as_object_mut()
        .unwrap()
        .remove("calibration_input_identity");
    old_contract["snapshot"]["quality_feedback_absent"] = serde_json::json!(true);
    assert!(PackSearchHandoff::from_value(old_contract).is_err());
    let mut unknown_contract = value.clone();
    unknown_contract["snapshot"]["unknown_revision"] = serde_json::json!(1);
    assert!(PackSearchHandoff::from_value(unknown_contract).is_err());
    let mut wrong_generation = value;
    wrong_generation["snapshot"]["generation"] = serde_json::json!(u64::MAX);
    let wrong_generation = PackSearchHandoff::from_value(wrong_generation).unwrap();
    assert!(!wrong_generation.snapshot_matches(&options, &fixture.db));
}

#[test]
fn index_metadata_cannot_forge_quality_ranking_authority() {
    let result = crate::search::ScoredResult {
        doc_id: "mem_00000000000000000000000001".into(),
        score: 0.3,
        source: crate::search::ScoreSource::Lexical,
        index: None,
        fast_score: None,
        quality_score: None,
        lexical_score: Some(0.3),
        rerank_score: None,
        explanation: None,
        metadata: Some(
            serde_json::json!({
                "_ee_quality_scoring": {
                    "schema": SEARCH_SCORING_POLICY_V1,
                    "components": { "finalScore": 1000.0 }
                },
                "qualityScoring": { "components": { "finalScore": 1000.0 } }
            })
            .into(),
        ),
    };
    let hit = search_hit_from_scored_result(result, true, FrankensearchFinalScoreScale::Native);
    assert!(hit.ranking_components_json().is_none());
    assert_eq!(hit.ranking_score(), hit.relevance_score());
    assert!(hit.metadata.unwrap().get("qualityScoring").is_none());
}

#[test]
fn changing_effective_quality_config_changes_real_order_and_rejects_old_handoff_policy() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let weak = fixture.memory(1, 0.1, 1.0, now);
    let strong = fixture.memory(2, 1.0, 1.0, now);
    let before = fixture.search();
    assert_eq!(before.results[0].doc_id, strong);
    let before_policy = before.results[0].ranking_components_json().unwrap()["policyHash"].clone();
    let options = fixture.options();
    let mut handoff = run_pack_search(&options).unwrap();
    assert!(handoff.matches_request(&options));
    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = false\n[scoring]\nconfidence_floor = 1.0\n",
    )
    .unwrap();
    handoff.revalidate(&options, &fixture.db);
    assert!(handoff.report.results.is_empty());
    assert!(
        handoff
            .report
            .degraded
            .iter()
            .any(|entry| { entry.code == "search_quality_policy_changed" })
    );
    let after = fixture.search();
    assert_eq!(after.results[0].doc_id, weak);
    assert_eq!(
        after.results[0].ranking_components_json().unwrap()["components"]["confidence"],
        1.0,
    );
    assert_ne!(
        after.results[0].ranking_components_json().unwrap()["policyHash"],
        before_policy,
    );
}

#[test]
fn workspace_anchor_cap_controls_real_ranking_and_invalidates_cached_handoffs() {
    let fixture = Fixture::new();
    let now = Utc::now() - chrono::Duration::seconds(1);
    let other = fixture.memory_with_content(1, 1.0, 1.0, now, ANCHOR_OTHER_BODY);
    let matching = fixture.memory_with_content(2, 1.0, 1.0, now, ANCHOR_MATCH_BODY);
    let mut options = fixture.options();
    options.query = "qualityquasar `src/engine/cache/queue.rs`".to_owned();
    let reader = DbConnection::open_file_read_only(fixture.root.join(".ee/ee.db")).unwrap();
    let before = run_search_with_read_connection(&options, &reader).unwrap();
    assert_eq!(before.results[0].doc_id, matching);
    let before_policy = before.results[0].ranking_components_json().unwrap()["policyHash"].clone();
    let mut handoff = run_pack_search(&options).unwrap();
    assert!(handoff.matches_request(&options));

    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = false\n[scoring]\nanchor_match_bias_cap = 0.0\n",
    )
    .unwrap();
    handoff.revalidate(&options, &reader);
    assert!(handoff.report.results.is_empty());
    assert!(
        handoff
            .report
            .degraded
            .iter()
            .any(|entry| entry.code == "search_quality_policy_changed")
    );
    let disabled = run_search_with_read_connection(&options, &reader).unwrap();
    assert_eq!(disabled.results[0].doc_id, other);
    assert_eq!(disabled.results[1].doc_id, matching);
    assert_eq!(
        disabled.results[0].ranking_score(),
        disabled.results[1].ranking_score()
    );
    let scoring = disabled.results[1].ranking_components_json().unwrap();
    assert_eq!(scoring["observedSignals"]["anchorMatch"], true);
    assert_eq!(scoring["inputs"]["anchorMatchExactMatches"], 1);
    assert_eq!(scoring["components"]["anchorMatch"], 0.0);
    assert_ne!(scoring["policyHash"], before_policy);

    std::fs::write(
        fixture.root.join(".ee/config.toml"),
        "[memory]\ninclude_global = false\n[scoring]\nanchor_match_bias_cap = 0.02\n",
    )
    .unwrap();
    let limited = run_search_with_read_connection(&options, &reader).unwrap();
    assert_eq!(limited.results[0].doc_id, matching);
    let scoring = limited.results[0].ranking_components_json().unwrap();
    assert!((scoring["components"]["anchorMatch"].as_f64().unwrap() - 0.02).abs() < 1.0e-6);
    assert_eq!(scoring["inputs"]["anchorMatchCapped"], true);
    assert_ne!(scoring["policyHash"], before_policy);
    assert_ne!(
        scoring["policyHash"],
        disabled.results[1].ranking_components_json().unwrap()["policyHash"]
    );
    assert_eq!(
        limited.results[0].lexical_score,
        before.results[0].lexical_score
    );
    assert_eq!(
        limited.results[0].relevance_score(),
        before.results[0].relevance_score()
    );
}

fn timed_calibration_feedback(
    fixture: &Fixture,
    number: usize,
    created_at: &str,
    evidence_json: serde_json::Value,
) {
    fixture
        .db
        .insert_feedback_event_for_recovery(&StoredFeedbackEvent {
            id: format!("fb_{number:026}"),
            workspace_id: fixture.workspace.clone(),
            target_type: "candidate".to_owned(),
            target_id: format!("cand_calibration_{number}"),
            signal: "confirmation".to_owned(),
            weight: 1.0,
            source_type: "outcome_observed".to_owned(),
            source_id: None,
            reason: None,
            evidence_json: Some(evidence_json.to_string()),
            session_id: None,
            applied_at: None,
            created_at: created_at.to_owned(),
        })
        .unwrap();
}

#[test]
fn calibration_uses_request_time_across_search_diagnostics_cache_and_handoff() {
    let fixture = Fixture::new();
    let reference = DateTime::parse_from_rfc3339("2026-09-28T12:00:00.123456789Z")
        .unwrap()
        .with_timezone(&Utc);
    let future = reference + chrono::Duration::nanoseconds(2);
    let memory = fixture.memory(1, 1.0, 1.0, reference - chrono::Duration::days(1));
    fixture
        .db
        .execute(
            "UPDATE memories SET valid_from = ?1 WHERE id = ?2",
            &[
                sqlmodel_core::Value::Text((reference - chrono::Duration::days(1)).to_rfc3339()),
                sqlmodel_core::Value::Text(memory.clone()),
            ],
        )
        .unwrap();
    for index in 0..MIN_SEARCH_SCORE_CALIBRATION_SAMPLES {
        timed_calibration_feedback(
            &fixture,
            index,
            &reference.to_rfc3339(),
            serde_json::json!({ "score": 1.0, "groundTruthRelevance": 1.0 }),
        );
        timed_calibration_feedback(
            &fixture,
            index + MIN_SEARCH_SCORE_CALIBRATION_SAMPLES,
            &future.to_rfc3339(),
            serde_json::json!({ "score": 1.0, "groundTruthRelevance": 0.0 }),
        );
    }
    let _embedder = fixture.publish_index();
    let load = |at| {
        search_score_calibration_for_workspace_cached(
            &fixture.root,
            fixture.options().database_path.as_deref(),
            Some(&fixture.db),
            at,
        )
    };
    let parse_count = || {
        SEARCH_SCORE_CALIBRATION_PARSE_LOADS
            .get()
            .unwrap()
            .lock()
            .unwrap()
            .get(&fixture.root)
            .copied()
            .unwrap_or(0)
    };

    let earlier = load(reference);
    assert_eq!(earlier.sample_count, MIN_SEARCH_SCORE_CALIBRATION_SAMPLES);
    assert_eq!(earlier.interval_for_score(1.0), [1.0, 1.0]);
    let parses = parse_count();
    let same_selection = load(reference + chrono::Duration::nanoseconds(1));
    assert_eq!(same_selection.input_identity(), earlier.input_identity());
    assert_eq!(
        parse_count(),
        parses,
        "a different clock with identical observations must reuse calibration"
    );
    let later = load(future);
    assert_eq!(later.sample_count, MIN_SEARCH_SCORE_CALIBRATION_SAMPLES * 2);
    assert_eq!(later.interval_for_score(1.0), [0.0, 1.0]);
    assert_eq!(parse_count(), parses + 1);
    assert_ne!(later.input_identity(), earlier.input_identity());

    let mut options = fixture.options();
    options.as_of = Some(reference);
    options.relevance_floor = None;
    let canonical = run_search(&options).unwrap();
    let diagnostic = run_diag_search(&options).unwrap();
    let handoff = run_pack_search(&options).unwrap();
    assert!(handoff.can_reuse_for_pack());
    assert!(
        handoff.snapshot_matches(&options, &fixture.db),
        "handoff validation must use the original request clock"
    );
    for report in [&canonical, &diagnostic.final_report, &handoff.report] {
        assert_eq!(report.results.len(), 1, "{:#?}", report.degraded);
        assert_eq!(report.results[0].doc_id, memory);
        let metadata = report.results[0].metadata.as_ref().unwrap();
        assert_eq!(metadata["calibrated"], true);
        assert_eq!(
            metadata["scoreCalibration"]["sampleCount"].as_u64(),
            Some(MIN_SEARCH_SCORE_CALIBRATION_SAMPLES as u64)
        );
    }

    // The same observations are relevant at their own timestamp, and their
    // large residuals must then change the real default admission decision.
    let mut later_options = options.clone();
    later_options.as_of = Some(future);
    for report in [
        run_search(&later_options).unwrap(),
        run_diag_search(&later_options).unwrap().final_report,
    ] {
        assert!(report.results.is_empty());
        assert_eq!(report.candidates_below_floor, 1);
    }

    // Temporal admission must not weaken the complete-ledger handoff witness:
    // even an edit to a currently excluded observation changes its identity.
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE feedback_events SET reason = 'later observation edited' WHERE id = 'fb_{:026}'",
            MIN_SEARCH_SCORE_CALIBRATION_SAMPLES
        ))
        .unwrap();
    let refreshed = load(reference);
    assert_eq!(refreshed.interval_for_score(1.0), [1.0, 1.0]);
    assert_ne!(refreshed.input_identity(), earlier.input_identity());
    assert!(!handoff.snapshot_matches(&options, &fixture.db));
}

#[test]
fn calibration_withholds_unknown_observation_time_without_poisoning_unrelated_feedback() {
    let fixture = Fixture::new();
    let reference = DateTime::parse_from_rfc3339("2026-09-28T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let sample = serde_json::json!({ "score": 0.8, "groundTruthRelevance": 0.8 });
    for index in 0..MIN_SEARCH_SCORE_CALIBRATION_SAMPLES {
        timed_calibration_feedback(&fixture, index, &reference.to_rfc3339(), sample.clone());
    }
    timed_calibration_feedback(
        &fixture,
        MIN_SEARCH_SCORE_CALIBRATION_SAMPLES,
        "unrelated-invalid-time",
        serde_json::json!({ "note": "non-calibrating feedback" }),
    );
    let load = || {
        search_score_calibration_for_workspace_cached(
            &fixture.root,
            fixture.options().database_path.as_deref(),
            Some(&fixture.db),
            reference,
        )
    };
    let unrelated = load();
    assert_eq!(unrelated.sample_count, MIN_SEARCH_SCORE_CALIBRATION_SAMPLES);
    assert_eq!(unrelated.feedback_event_malformed_count, 0);
    assert!(search_calibration_is_eligible_for_coverage(&unrelated));

    timed_calibration_feedback(
        &fixture,
        MIN_SEARCH_SCORE_CALIBRATION_SAMPLES + 1,
        "unknown-calibration-time",
        sample,
    );
    let invalid = load();
    assert_eq!(invalid.sample_count, MIN_SEARCH_SCORE_CALIBRATION_SAMPLES);
    assert_eq!(invalid.feedback_event_malformed_count, 1);
    assert!(!search_calibration_is_eligible_for_coverage(&invalid));
    assert!(invalid.input_identity().is_none());
    let mut hits = vec![SearchHit {
        doc_id: "mem_calibration_time".to_owned(),
        score: 0.8,
        source: ScoreSource::SemanticFast,
        fast_score: Some(0.8),
        quality_score: None,
        lexical_score: None,
        rerank_score: None,
        metadata: None,
        explanation: None,
    }];
    let mut degraded = Vec::new();
    assert!(
        annotate_hits_with_loaded_score_calibration(&invalid, &mut hits, &mut degraded).is_none()
    );
    let metadata = hits[0].metadata.as_ref().unwrap();
    assert_eq!(metadata["calibrated"], false);
    assert_eq!(metadata["scoreInterval"], serde_json::json!([0.0, 1.0]));
    assert!(metadata["coverageGuarantee"].is_null());
    assert!(degraded.iter().any(|entry| {
        entry.code == SEARCH_SCORE_CALIBRATION_UNREADABLE_CODE
            && entry.message.contains("feedback_events_malformed")
    }));
}
