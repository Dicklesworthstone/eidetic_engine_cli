//! Pack-lane coverage for derived incident cards (ADR 0091): a matched source
//! brings its card, while interleaved facts and distinct repairs remain eligible.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use crate::db::{CreateEvidenceSpanInput, CreateSessionInput, CreateWorkspaceInput};
use serde_json::json;

struct Fixture {
    workspace_id: String,
    db: DbConnection,
}

impl Fixture {
    fn new() -> Self {
        let workspace_id =
            crate::models::WorkspaceId::from_uuid(uuid::Uuid::from_u128(0x59)).to_string();
        let db = DbConnection::open_memory().unwrap();
        db.migrate().unwrap();
        db.insert_workspace(
            &workspace_id,
            &CreateWorkspaceInput {
                path: "/tmp/incident-card-pack".to_owned(),
                name: None,
            },
        )
        .unwrap();
        Self { workspace_id, db }
    }

    fn session(&self, seed: u128) -> String {
        let id = crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
        self.db
            .insert_session(
                &id,
                &CreateSessionInput {
                    workspace_id: self.workspace_id.clone(),
                    cass_session_id: format!("/sessions/{seed}.jsonl"),
                    source_path: None,
                    agent_name: Some("claude_code".to_owned()),
                    model: None,
                    started_at: None,
                    ended_at: None,
                    message_count: 0,
                    token_count: None,
                    content_hash: format!("blake3:{}", blake3::hash(&seed.to_le_bytes()).to_hex()),
                    metadata_json: None,
                },
            )
            .unwrap();
        id
    }

    fn line(
        &self,
        session_id: &str,
        number: u32,
        span_kind: &str,
        role: &str,
        record: &serde_json::Value,
    ) -> String {
        self.excerpt(
            session_id,
            number,
            span_kind,
            Some(role),
            &record.to_string(),
        )
    }

    fn excerpt(
        &self,
        session_id: &str,
        number: u32,
        span_kind: &str,
        role: Option<&str>,
        excerpt: &str,
    ) -> String {
        let digest = blake3::hash(format!("{session_id}:{number}").as_bytes());
        let mut seed = [0_u8; 16];
        seed.copy_from_slice(&digest.as_bytes()[..16]);
        let id = EvidenceId::from_uuid(uuid::Uuid::from_bytes(seed)).to_string();
        self.db
            .insert_evidence_span(
                &id,
                &CreateEvidenceSpanInput {
                    workspace_id: self.workspace_id.clone(),
                    session_id: session_id.to_owned(),
                    memory_id: None,
                    producer_kind: crate::db::EvidenceProducerKind::CassImport,
                    cass_span_id: format!("{session_id}:{number}"),
                    span_kind: span_kind.to_owned(),
                    start_line: number,
                    end_line: number,
                    start_byte: None,
                    end_byte: None,
                    role: role.map(str::to_owned),
                    content_hash: format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex()),
                    excerpt: excerpt.to_owned(),
                    metadata_json: None,
                    inherited_redaction_classes: Vec::new(),
                },
            )
            .unwrap();
        id
    }

    /// One fixed compile error: call, failing result, explaining turn,
    /// verifying call and result. Returns (repair turn id, card id).
    fn incident(&self, seed: u128, explanation: &str) -> (String, String) {
        let (repair, card, _) = self.incident_with_interleaved_turns(seed, explanation, &[]);
        (repair, card)
    }

    fn incident_with_interleaved_turns(
        &self,
        seed: u128,
        explanation: &str,
        turns: &[(&str, &str)],
    ) -> (String, String, Vec<String>) {
        let session_id = self.session(seed);
        self.line(
            &session_id,
            1,
            "tool_call",
            "assistant",
            &json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "cargo build"}}
            ]}}),
        );
        let failure = self.line(
            &session_id,
            2,
            "tool_result",
            "user",
            &json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_1", "is_error": true,
                 "content": "error[E0277]: the trait bound `Widget: Serialize` is not satisfied"}
            ]}}),
        );
        let mut interleaved = Vec::new();
        for (index, &(role, text)) in turns.iter().enumerate() {
            interleaved.push(self.line(
                &session_id,
                3 + u32::try_from(index).unwrap(),
                "message",
                role,
                &json!({"type": role, "message": {"role": role, "content": [
                    {"type": "text", "text": text}
                ]}}),
            ));
        }
        let repair_line = 3 + u32::try_from(turns.len()).unwrap();
        let repair = self.line(
            &session_id,
            repair_line,
            "message",
            "assistant",
            &json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "text", "text": explanation}
            ]}}),
        );
        self.line(
            &session_id,
            repair_line + 1,
            "tool_call",
            "assistant",
            &json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_2", "name": "Bash", "input": {"command": "cargo build"}}
            ]}}),
        );
        self.line(
            &session_id,
            repair_line + 2,
            "tool_result",
            "user",
            &json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_2", "is_error": false,
                 "content": "Finished dev profile"}
            ]}}),
        );
        let report = crate::core::cass_error_recall::record_session_error_recall(
            &self.db,
            &self.workspace_id,
            &session_id,
        )
        .unwrap();
        assert_eq!(report.incident_cards_recorded, 1);
        (
            repair,
            crate::core::incident_card::incident_card_id(&self.workspace_id, &failure),
            interleaved,
        )
    }

    fn candidate(&self, evidence_id: &str, relevance: f32) -> DirectEvidencePackCandidate {
        let span = self.db.get_evidence_span(evidence_id).unwrap().unwrap();
        direct_evidence_pack_candidate(span, relevance, "lexical", "widget serialize", None)
            .unwrap()
    }

    fn harmful(&self, evidence_id: &str, number: u128, created_at: &str) {
        self.db
            .insert_feedback_event_for_recovery(&crate::db::StoredFeedbackEvent {
                id: format!("fb_{number:026}"),
                workspace_id: self.workspace_id.clone(),
                target_type: "evidence".to_owned(),
                target_id: evidence_id.to_owned(),
                signal: "harmful".to_owned(),
                weight: 1.0,
                source_type: "human_explicit".to_owned(),
                source_id: None,
                reason: None,
                evidence_json: None,
                session_id: None,
                applied_at: None,
                created_at: created_at.to_owned(),
            })
            .unwrap();
    }
}

fn scored_report(hits: &[(&str, f32)], reference: DateTime<Utc>) -> SearchReport {
    SearchReport {
        index_freshness: None,
        status: SearchStatus::Success,
        embed_backend: EmbedBackend::HashFallback,
        query: "widget serialize".to_owned(),
        requested_limit: u32::try_from(hits.len()).unwrap(),
        results: hits.iter().map(|(id, relevance)| SearchHit {
            doc_id: (*id).to_owned(),
            score: 0.9,
            source: ScoreSource::Lexical,
            fast_score: None,
            quality_score: None,
            lexical_score: Some(0.9),
            rerank_score: None,
            metadata: Some(json!({
                "_ee_quality_scoring": {
                    "schema": crate::search::scoring::SEARCH_SCORING_POLICY_V1,
                    "rankingBound": 2.0,
                    "referenceTime": reference.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
                    "components": { "finalScore": relevance * 2.0 }
                }
            })),
            explanation: None,
        }).collect(),
        elapsed_ms: 0.0,
        errors: Vec::new(),
        degraded: Vec::new(),
        runtime_profile: RuntimeProfileReport::for_profile(
            crate::core::profile::OperatingProfile::Workstation,
            "incident_feedback_fixture",
        ),
        rerank_configured_mode: crate::config::SearchRerankMode::Auto,
        rerank_configured_top_k: 50,
        rerank_runtime_available: false,
        relevance_floor_applied: Some(0.0),
        candidates_below_floor: 0,
        query_assist: None,
        source_mode_requested: SearchSourceMode::LexicalOnly,
        source_mode_applied: SearchSourceMode::LexicalOnly,
        source_mode_fallback: false,
        strict_source_mode: false,
        memory_scope: MemoryScope::Workspace,
        strict_scope: false,
        scope_stats: MemoryScopeStats::new(MemoryScope::Workspace, false, None, 0),
    }
}

#[test]
fn harmful_incident_cards_cannot_suppress_better_scored_source_turns() {
    let fixture = Fixture::new();
    let (repair, card) = fixture.incident(
        0x59_0801,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    fixture.harmful(&card, 0x59_0801, "2026-01-01T00:00:00Z");
    let mut request = ContextRequest::from_query("widget serialize").unwrap();
    request.max_results = Some(1);
    for direct_score in [None, Some(0.81)] {
        let mut candidates = Vec::new();
        if let Some(score) = direct_score {
            candidates.push(fixture.candidate(&card, score));
        }
        candidates.push(fixture.candidate(&repair, 0.9));
        let mut degraded = Vec::new();
        let (preferred, _) = prefer_incident_cards(
            &fixture.db,
            std::slice::from_ref(&fixture.workspace_id),
            &crate::models::QueryFilters::default(),
            "widget serialize",
            candidates,
            &mut degraded,
        );
        assert!(
            preferred
                .iter()
                .any(|candidate| candidate.item.evidence_id == repair)
        );
        assert_eq!(
            preferred
                .iter()
                .filter(|candidate| candidate.incident_card)
                .count(),
            usize::from(direct_score.is_some())
        );
        let mut draft = crate::pack::assemble_draft(
            &request.query,
            request.budget,
            Vec::<PackCandidate>::new(),
        )
        .unwrap();
        append_ranked_native_pack_items(
            Vec::new(),
            preferred,
            &request,
            Some(0.85),
            &mut draft,
            &mut degraded,
        );
        assert_eq!(draft.evidence_items.len(), 1);
        assert_eq!(draft.evidence_items[0].evidence_id, repair);
        assert_eq!(draft.evidence_items[0].relevance.into_inner(), 0.9);
    }

    // This card's score already includes its own penalty. Applying it again
    // would put 0.85 * 0.9 below the 0.8 source and change the selected item.
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![
            fixture.candidate(&card, 0.85),
            fixture.candidate(&repair, 0.8),
        ],
        &mut Vec::new(),
    );
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].item.evidence_id, card);
    assert_eq!(preferred[0].item.relevance.into_inner(), 0.85);
}

#[test]
fn incident_card_discovery_keeps_source_penalty_and_never_guesses_unavailable_feedback() {
    let fixture = Fixture::new();
    let (repair, card) = fixture.incident(
        0x59_0802,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    for number in 0..8 {
        fixture.harmful(&repair, 0x59_0820 + number, "2026-01-01T00:00:00Z");
    }
    let source = fixture.candidate(&repair, 0.2);
    let mut degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![source.clone()],
        &mut degraded,
    );
    assert!(degraded.is_empty());
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].item.evidence_id, card);
    assert_eq!(preferred[0].item.relevance.into_inner(), 0.2);

    fixture
        .db
        .execute_raw("ALTER TABLE feedback_events RENAME TO unavailable_feedback_events")
        .unwrap();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![source.clone()],
        &mut degraded,
    );
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].item, source.item);
    assert!(degraded.iter().any(|entry| {
        entry.code == "context_evidence_hit_unhydrated"
            && entry.message.contains("feedback could not be observed")
    }));
}

#[test]
fn incident_card_expansion_reuses_exact_cutoff_and_retains_sources_on_policy_changes() {
    let fixture = Fixture::new();
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    std::fs::create_dir(root.join(".ee")).unwrap();
    let config_path = root.join(".ee/config.toml");
    std::fs::write(
        &config_path,
        "[scoring]\nharmful_penalty_per_hit = 0.1\nharmful_penalty_floor = 0.2\n",
    )
    .unwrap();
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE workspaces SET path = '{}' WHERE id = '{}'",
            root.display(),
            fixture.workspace_id
        ))
        .unwrap();
    let (repair, card) = fixture.incident(
        0x59_0803,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    let reference = DateTime::parse_from_rfc3339("2026-09-28T12:00:00.123456789Z")
        .unwrap()
        .with_timezone(&Utc);
    fixture.harmful(&card, 0x59_0803, "2026-09-28T12:00:00.123456789Z");
    let search = scored_report(&[(repair.as_str(), 0.9)], reference);
    let mut request = ContextRequest::from_query("widget serialize").unwrap();
    request.quality_scoring_policy = Some(
        crate::core::search::resolved_search_scoring_config(&root)
            .unwrap()
            .policy_hash(),
    );
    // No explicit --as-of: expansion must still use the lossless scorer time.
    assert!(request.reference_time.is_none());
    for (created_at, expected) in [
        ("2026-09-28T12:00:00.123456789Z", &repair),
        ("2026-09-28T12:00:00.123456790Z", &card),
    ] {
        fixture
            .db
            .execute_raw(&format!(
                "UPDATE feedback_events SET created_at = '{created_at}'"
            ))
            .unwrap();
        let mut degraded = Vec::new();
        let candidates = collect_direct_evidence_pack_candidates(
            &fixture.db,
            &root,
            &search,
            &request,
            &crate::models::QueryFilters::default(),
            Some(0.8),
            &mut degraded,
        )
        .unwrap();
        assert!(degraded.is_empty());
        assert_eq!(candidates.len(), 1);
        assert_eq!(&candidates[0].item.evidence_id, expected);
        assert_eq!(candidates[0].item.relevance.into_inner(), 0.9);
    }
    for config in [
        "[scoring]\nharmful_penalty_per_hit = 0.2\nharmful_penalty_floor = 0.2\n",
        "[scoring]\nharmful_penalty_per_hit = 'unreadable'\n",
    ] {
        std::fs::write(&config_path, config).unwrap();
        let mut degraded = Vec::new();
        let candidates = collect_direct_evidence_pack_candidates(
            &fixture.db,
            &root,
            &search,
            &request,
            &crate::models::QueryFilters::default(),
            Some(0.8),
            &mut degraded,
        )
        .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].item.evidence_id, repair);
        assert!(
            degraded
                .iter()
                .any(|entry| entry.code == "search_quality_policy_changed")
        );
    }
}

#[test]
fn transcript_pack_candidates_spend_tokens_on_observed_text_and_keep_source_identity() {
    let fixture = Fixture::new();
    let session = fixture.session(0x45_0101);
    let body = "Résumé: pin the clock in the replay fixture before hashing.";
    let id = fixture.line(
        &session,
        17,
        "message",
        "assistant",
        &json!({
            "parentUuid": "fixture-parent", "isSidechain": false,
            "promptId": "fixture-prompt", "type": "assistant",
            "message": {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "Private reasoning. ".repeat(200)},
                {"type": "text", "text": body}
            ]}
        }),
    );
    let before = fixture.db.get_evidence_span(&id).unwrap().unwrap();
    let candidate = fixture.candidate(&id, 0.9);
    let expected = format!("assistant: {body}");
    assert_eq!(candidate.item.content, expected);
    assert_eq!(
        candidate.item.estimated_tokens,
        estimate_tokens_default(&expected)
    );
    assert!(candidate.item.estimated_tokens < estimate_tokens_default(&before.excerpt));
    assert_eq!(candidate.item.evidence_id, id);
    assert_eq!(candidate.item.session_id, session);
    assert_eq!(
        (candidate.item.start_line, candidate.item.end_line),
        (17, 17)
    );
    assert_eq!(
        candidate.item.entity_revision,
        before.pack_entity_revision()
    );
    let after = fixture.db.get_evidence_span(&id).unwrap().unwrap();
    assert_eq!(after.excerpt, before.excerpt);
    assert_eq!(after.content_hash, before.content_hash);
}

#[test]
fn transcript_pack_candidates_refuse_a_record_without_observed_text() {
    let fixture = Fixture::new();
    let session = fixture.session(0x45_0102);
    for (index, record) in [
        json!({"type": "assistant", "content": [
            {"type": "thinking", "thinking": "Unobserved repair canary"}
        ]}),
        json!({"type": "assistant", "channel": "analysis", "content": "Unobserved analysis."}),
        json!({"type": "assistant", "content": "first body", "message": "second body"}),
        json!({"type": "assistant", "content": [
            {"type": "unknown", "text": "Unknown block canary"}
        ]}),
    ]
    .iter()
    .enumerate()
    {
        let id = fixture.line(&session, index as u32 + 1, "message", "assistant", record);
        let span = fixture.db.get_evidence_span(&id).unwrap().unwrap();
        assert!(direct_evidence_pack_candidate(span, 1.0, "lexical", "repair", None).is_none());
    }
}

#[test]
fn matched_turns_keep_distinct_repairs_for_the_same_error_class() {
    let fixture = Fixture::new();
    let (first_turn, first_card) = fixture.incident(
        0x59_0101,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    let (second_turn, second_card) = fixture.incident(
        0x59_0102,
        "Widget was accidentally passed to the audit serializer, so I changed src/audit.rs to serialize WidgetSummary instead.",
    );
    assert_ne!(first_card, second_card);

    let unrelated_session = fixture.session(0x59_0103);
    let unrelated = fixture.line(
        &unrelated_session,
        1,
        "message",
        "user",
        &json!({"type": "user", "message": {"role": "user", "content": "Please serialize the widget cache too."}}),
    );

    let mut preference_degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![
            fixture.candidate(&first_turn, 0.9),
            fixture.candidate(&unrelated, 0.7),
            fixture.candidate(&second_turn, 0.6),
        ],
        &mut preference_degraded,
    );
    assert!(preference_degraded.is_empty());
    let ids = preferred
        .iter()
        .map(|candidate| candidate.item.evidence_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec![
            first_card.as_str(),
            unrelated.as_str(),
            second_card.as_str()
        ],
    );

    let card = &preferred[0];
    assert!(card.incident_card);
    assert_eq!(
        card.item.trust.subclass.as_deref(),
        Some("derived_incident_card")
    );
    assert_eq!(
        card.item.relevance.into_inner(),
        0.9,
        "the card takes the turn's rank"
    );
    assert_eq!((card.item.start_line, card.item.end_line), (1, 5));
    assert!(
        card.item
            .content
            .starts_with(crate::core::incident_card::INCIDENT_CARD_PREFIX)
    );
    assert!(
        card.item
            .why
            .contains(&format!("through its source turn {first_turn}")),
        "{}",
        card.item.why
    );
    assert!(
        card.item
            .why
            .contains("error class rustc:E0277 was seen in 2 incidents"),
        "{}",
        card.item.why
    );
    assert!(!preferred[1].incident_card);
    assert!(preferred[2].incident_card);
    assert_eq!(preferred[2].item.relevance.into_inner(), 0.6);
    assert!(preferred[2].item.content.contains("WidgetSummary"));
    assert!(
        preferred[2]
            .item
            .why
            .contains(&format!("through its source turn {second_turn}")),
    );
    assert!(preferred[2].item.why.contains("seen in 2 incidents"));
    assert_ne!(preferred[0].item.content, preferred[2].item.content);

    // A card that matched directly keeps its own rank; its turn adds nothing.
    let (direct, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![
            fixture.candidate(&first_turn, 0.9),
            fixture.candidate(&first_card, 0.5),
        ],
        &mut preference_degraded,
    );
    assert!(preference_degraded.is_empty());
    assert_eq!(direct.len(), 1);
    assert_eq!(direct[0].item.evidence_id, first_card);
    assert_eq!(direct[0].item.relevance.into_inner(), 0.5);
}

#[test]
fn incident_card_substitution_preserves_interleaved_user_and_assistant_facts() {
    let fixture = Fixture::new();
    let (repair_id, card_id, facts) = fixture.incident_with_interleaved_turns(
        0x59_0601,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
        &[
            ("user", "Retain invoice history for 90 days."),
            ("assistant", "The billing archive contains invoice history for 90 days."),
        ],
    );
    let card = fixture.db.get_evidence_span(&card_id).unwrap().unwrap();
    assert_eq!((card.start_line, card.end_line), (1, 7));
    let metadata: serde_json::Value =
        serde_json::from_str(card.metadata_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        metadata["schema"],
        crate::db::EVIDENCE_SECURITY_METADATA_SCHEMA_V1,
    );
    assert!(
        metadata["sourceMetadataHash"]
            .as_str()
            .is_some_and(|hash| !hash.is_empty())
    );
    for field in [
        "attemptSpanId",
        "failureSpanId",
        "proofSpanId",
        "repairSpanIds",
    ] {
        assert!(metadata.get(field).is_none());
    }
    assert!(!card.reader_text().contains("invoice"));

    let user = fixture.candidate(&facts[0], 0.95);
    let assistant = fixture.candidate(&facts[1], 0.85);
    let mut degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "invoice history retention",
        vec![
            user.clone(),
            fixture.candidate(&repair_id, 0.9),
            assistant.clone(),
        ],
        &mut degraded,
    );
    assert!(degraded.is_empty());
    assert_eq!(preferred.len(), 3);
    assert_eq!(preferred[0].item, user.item);
    assert_eq!(preferred[2].item, assistant.item);
    assert_eq!(preferred[1].item.evidence_id, card_id);
    assert_eq!(preferred[1].item.relevance.into_inner(), 0.9);
    assert!(
        preferred[1]
            .item
            .why
            .contains(&format!("through its source turn {repair_id}"))
    );

    let request = ContextRequest::from_query("invoice history retention").unwrap();
    let mut draft = crate::pack::assemble_draft(
        request.query.clone(),
        request.budget,
        Vec::<PackCandidate>::new(),
    )
    .unwrap();
    append_ranked_native_pack_items(
        Vec::new(),
        preferred,
        &request,
        None,
        &mut draft,
        &mut degraded,
    );
    assert!(degraded.is_empty());
    assert_eq!(
        draft
            .evidence_items
            .iter()
            .map(|item| item.evidence_id.as_str())
            .collect::<Vec<_>>(),
        vec![facts[0].as_str(), card_id.as_str(), facts[1].as_str()],
    );
    assert_eq!(draft.evidence_items[0].content, user.item.content);
    assert_eq!(draft.evidence_items[2].content, assistant.item.content);
    assert!(draft.used_tokens <= draft.budget.max_tokens());
}

#[test]
fn directly_matched_incident_card_preserves_other_turns_inside_its_range() {
    let fixture = Fixture::new();
    let (repair_id, card_id, facts) = fixture.incident_with_interleaved_turns(
        0x59_0602,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
        &[
            ("user", "Retain invoice history for 90 days."),
            ("assistant", "The billing archive contains invoice history for 90 days."),
        ],
    );
    let user = fixture.candidate(&facts[0], 0.95);
    let assistant = fixture.candidate(&facts[1], 0.85);
    let direct_card = fixture.candidate(&card_id, 0.7);
    let mut degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "invoice history retention",
        vec![
            user.clone(),
            fixture.candidate(&repair_id, 0.9),
            assistant.clone(),
            direct_card.clone(),
        ],
        &mut degraded,
    );
    assert!(degraded.is_empty());
    assert_eq!(preferred.len(), 3);
    assert_eq!(preferred[0].item, user.item);
    assert_eq!(preferred[1].item, assistant.item);
    assert_eq!(preferred[2].item, direct_card.item);
    assert!(
        preferred
            .iter()
            .all(|candidate| candidate.item.evidence_id != repair_id)
    );
}

#[test]
fn current_incident_revision_replaces_sources_without_reusing_or_counting_its_history() {
    use crate::core::cass_error_recall::{record_session_error_recall, session_failure_arcs};
    use crate::core::error_diagnosis::{ErrorRepairLinkRecording, record_error_repair_links};
    use crate::core::incident_card::proof::tests::{Fixture as ProofFixture, WS};
    use crate::core::incident_card::{INCIDENT_CARD_ACTOR, draft_incident_card};

    let fixture = ProofFixture::new_public(true).unwrap();
    let session = fixture.db.get_session(&fixture.session).unwrap().unwrap();
    let sources = fixture
        .db
        .list_evidence_spans_for_session(&fixture.session)
        .unwrap();
    let arc = session_failure_arcs(WS, &session, &sources)
        .into_iter()
        .next()
        .expect("resolved incident");
    let draft = draft_incident_card(WS, &fixture.session, &sources, &arc).unwrap();
    let mut old_input = draft.input.clone();
    old_input.excerpt.push_str("\nEarlier rendering.");
    old_input.content_hash = format!(
        "blake3:{}",
        blake3::hash(old_input.excerpt.as_bytes()).to_hex()
    );
    fixture
        .db
        .insert_evidence_span(&draft.id, &old_input)
        .unwrap();
    let old = fixture.db.get_evidence_span(&draft.id).unwrap().unwrap();
    for diagnostic in &arc.diagnostics {
        record_error_repair_links(
            &fixture.db,
            WS,
            diagnostic,
            &ErrorRepairLinkRecording {
                helpful_repairs: vec![old.id.clone()],
                created_by: Some(INCIDENT_CARD_ACTOR.to_owned()),
                evidence_ref: Some(fixture.failure.clone()),
                ..ErrorRepairLinkRecording::default()
            },
        )
        .unwrap();
    }

    let report = record_session_error_recall(&fixture.db, WS, &fixture.session).unwrap();
    assert_eq!(report.incident_cards_recorded, 1);
    let current = fixture
        .db
        .get_evidence_span(&draft.revision_draft().id)
        .unwrap()
        .expect("current revision");
    assert_ne!(current.id, old.id);
    assert_eq!(
        fixture.db.get_evidence_span(&old.id).unwrap(),
        Some(old.clone())
    );
    let found = fixture
        .db
        .incident_card_spans_for_sessions(&[&fixture.session])
        .unwrap()
        .into_iter()
        .map(|row| row.span.id)
        .collect::<BTreeSet<_>>();
    assert_eq!(found, BTreeSet::from([old.id.clone(), current.id.clone()]));
    let (classes, counts) = fixture
        .db
        .incident_card_error_classes(WS, &[&current.id])
        .unwrap();
    let current_classes = classes.get(&current.id).expect("current error classes");
    assert!(!current_classes.is_empty());
    for class in current_classes {
        assert_eq!(counts.get(class), Some(&1));
    }

    let candidate = |id: &str, relevance| {
        direct_evidence_pack_candidate(
            fixture.db.get_evidence_span(id).unwrap().unwrap(),
            relevance,
            "lexical",
            "cache repair",
            None,
        )
        .unwrap()
    };
    for directly_matched in [false, true] {
        let mut candidates = vec![candidate(&old.id, 0.95), candidate(&fixture.repair, 0.9)];
        if directly_matched {
            candidates.push(candidate(&current.id, 0.7));
        }
        let mut degraded = Vec::new();
        let (preferred, _) = prefer_incident_cards(
            &fixture.db,
            &[WS.to_owned()],
            &crate::models::QueryFilters::default(),
            "cache repair",
            candidates,
            &mut degraded,
        );
        assert_eq!(preferred.len(), 1);
        assert_eq!(preferred[0].item.evidence_id, current.id);
        assert!(preferred[0].incident_card);
        assert_eq!(
            preferred[0].item.relevance.into_inner(),
            if directly_matched { 0.7 } else { 0.9 },
        );
        assert_eq!(
            preferred[0].item.why.contains("through its source turn"),
            !directly_matched,
        );
        assert!(!preferred[0].item.why.contains("was seen in"));
        assert!(degraded.iter().any(|entry| {
            entry.code == "context_evidence_hit_unhydrated"
                && entry.message.contains("Withheld 1 derived incident card")
        }));
    }
}

#[test]
fn altered_incident_card_source_membership_cannot_hide_interleaved_facts() {
    let fixture = Fixture::new();
    let (repair_id, card_id, facts) = fixture.incident_with_interleaved_turns(
        0x59_0603,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
        &[("user", "Retain invoice history for 90 days.")],
    );
    let card = fixture.db.get_evidence_span(&card_id).unwrap().unwrap();
    let mut metadata: serde_json::Value =
        serde_json::from_str(card.metadata_json.as_deref().unwrap()).unwrap();
    metadata["repairSpanIds"] = json!([repair_id, facts[0]]);
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE evidence_spans SET metadata_json = '{metadata}' WHERE id = '{card_id}'",
        ))
        .unwrap();

    let fact = fixture.candidate(&facts[0], 0.95);
    let repair = fixture.candidate(&repair_id, 0.9);
    let mut degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "invoice history retention",
        vec![
            fact.clone(),
            fixture.candidate(&card_id, 0.92),
            repair.clone(),
        ],
        &mut degraded,
    );
    assert_eq!(preferred.len(), 2);
    assert_eq!(preferred[0].item, fact.item);
    assert_eq!(preferred[1].item, repair.item);
    assert!(degraded.iter().any(|entry| {
        entry.code == "context_evidence_hit_unhydrated"
            && entry.message.contains("current failure/repair/retry proof")
    }));
}

#[test]
fn caller_floor_preserves_a_strong_turn_hidden_by_a_weak_matched_card() {
    let fixture = Fixture::new();
    let (turn_id, card_id) = fixture.incident(
        0x59_0201,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    let hits = [(turn_id.as_str(), 0.9_f32), (card_id.as_str(), 0.5)]
        .into_iter()
        .map(|(id, final_relevance)| SearchHit {
            doc_id: id.to_owned(),
            score: 0.9,
            source: ScoreSource::Lexical,
            fast_score: None,
            quality_score: None,
            lexical_score: Some(0.9),
            rerank_score: None,
            metadata: Some(json!({
                "_ee_quality_scoring": {
                    "schema": crate::search::scoring::SEARCH_SCORING_POLICY_V1,
                    "rankingBound": 2.0,
                    "components": { "finalScore": final_relevance * 2.0 }
                }
            })),
            explanation: None,
        })
        .collect::<Vec<_>>();
    // Search admission uses engine relevance; the final pack projection can
    // differ after quality scoring, so its earlier floor cannot prevent this.
    assert!(
        hits.iter()
            .all(|hit| { crate::core::search::search_hit_meets_relevance_floor(hit, Some(0.7)) })
    );
    assert_eq!(hits[0].ranking_relevance_score(), 0.9);
    assert_eq!(hits[1].ranking_relevance_score(), 0.5);
    let mut search = SearchReport {
        index_freshness: None,
        status: SearchStatus::Success,
        embed_backend: EmbedBackend::HashFallback,
        query: "widget serialize".to_owned(),
        requested_limit: 2,
        results: hits,
        elapsed_ms: 0.0,
        errors: Vec::new(),
        degraded: Vec::new(),
        runtime_profile: RuntimeProfileReport::for_profile(
            crate::core::profile::OperatingProfile::Workstation,
            "test_fixture",
        ),
        rerank_configured_mode: crate::config::SearchRerankMode::Auto,
        rerank_configured_top_k: 50,
        rerank_runtime_available: false,
        relevance_floor_applied: Some(0.0),
        candidates_below_floor: 0,
        query_assist: None,
        source_mode_requested: SearchSourceMode::LexicalOnly,
        source_mode_applied: SearchSourceMode::LexicalOnly,
        source_mode_fallback: false,
        strict_source_mode: false,
        memory_scope: MemoryScope::Swarm,
        strict_scope: false,
        scope_stats: MemoryScopeStats::new(MemoryScope::Swarm, false, None, 0),
    };
    let request = ContextRequest::new(ContextRequestInput::for_query("widget serialize")).unwrap();

    for (floor, expected_relevance) in [(None, 0.5), (Some(0.7), 0.9)] {
        search.relevance_floor_applied = Some(floor.unwrap_or(0.0));
        let mut degraded = Vec::new();
        let mut candidates = collect_direct_evidence_pack_candidates(
            &fixture.db,
            Path::new("/tmp/incident-card-pack"),
            &search,
            &request,
            &crate::models::QueryFilters::default(),
            floor,
            &mut degraded,
        )
        .unwrap();
        let _ = filter_context_pack_candidates_by_relevance_floor(
            &mut Vec::new(),
            &mut Vec::new(),
            &mut candidates,
            floor,
            &mut degraded,
        )
        .unwrap();

        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].item.evidence_id, card_id);
        assert_eq!(
            candidates[0].item.relevance.into_inner(),
            expected_relevance
        );
        assert!(candidates[0].incident_card);
        assert_eq!(
            candidates[0]
                .item
                .why
                .contains(&format!("through its source turn {turn_id}")),
            floor.is_some(),
        );
        if floor.is_some() {
            assert!(degraded.iter().any(|entry| {
                entry.code == "context_filtered_results"
                    && entry.message.contains("1 imported evidence")
                    && entry.message.contains("caller relevance floor 0.7000")
            }));
        } else {
            assert!(degraded.is_empty());
        }
    }
}

#[test]
fn evidence_far_below_the_best_match_stays_out_of_the_pack() {
    let fixture = Fixture::new();
    let session = fixture.session(0x59_0201);
    let mut lines = Vec::new();
    for (number, text) in [
        (1, "Clippy needless_borrow fails CI under -D warnings."),
        (2, "Remove the borrow so encode_key takes the owned string."),
        (3, "Decision: use SQLite in WAL mode for the cache."),
    ] {
        lines.push(fixture.line(
            &session,
            number,
            "message",
            "assistant",
            &json!({"type": "assistant", "message": {"role": "assistant",
                "content": [{"type": "text", "text": text}]}}),
        ));
    }
    let mut candidates = vec![
        fixture.candidate(&lines[0], 0.56),
        fixture.candidate(&lines[1], 0.14),
        fixture.candidate(&lines[2], 0.04),
    ];
    let hits = lines
        .iter()
        .map(|id| SearchHit {
            doc_id: id.clone(),
            score: 0.0,
            source: ScoreSource::Lexical,
            fast_score: None,
            quality_score: None,
            lexical_score: None,
            rerank_score: None,
            metadata: None,
            explanation: None,
        })
        .collect::<Vec<_>>();
    let mut degraded = Vec::new();
    apply_direct_evidence_query_relative_floor(
        "clippy needless borrow error in CI",
        &hits,
        &mut candidates,
        &mut degraded,
    );

    let kept = candidates
        .iter()
        .map(|candidate| candidate.item.evidence_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(kept, vec![lines[0].as_str(), lines[1].as_str()]);
    assert_eq!(degraded.len(), 1);
    assert_eq!(degraded[0].code, "context_evidence_below_relative_floor");
    assert!(
        degraded[0]
            .message
            .starts_with("1 imported evidence candidate(s)")
    );

    // Degenerate relevance (hash fallback scores everything 0) keeps every span.
    let mut flat = vec![
        fixture.candidate(&lines[0], 0.0),
        fixture.candidate(&lines[2], 0.0),
    ];
    let mut degraded = Vec::new();
    apply_direct_evidence_query_relative_floor(
        "clippy needless borrow error in CI",
        &hits,
        &mut flat,
        &mut degraded,
    );
    assert_eq!(flat.len(), 2);
    assert!(degraded.is_empty());
}

#[test]
fn hydrated_evidence_admission_preserves_subjects_domains_and_explicit_floors() {
    let fixture = Fixture::new();
    let session = fixture.session(0x59_0202);
    let query = "what should I know before releasing this project?";
    let rows: [(&str, f32, ScoreSource, Option<f32>); 4] = [
        (
            "Always run cargo test before creating a release tag.",
            0.8,
            ScoreSource::Hybrid,
            Some(2.0),
        ),
        (
            "Never force-push to main branch during release.",
            0.08,
            ScoreSource::Hybrid,
            Some(0.001),
        ),
        (
            "Keep a verified database checkpoint after deployment.",
            0.1,
            ScoreSource::SemanticFast,
            None,
        ),
        (
            "Descale the espresso machine before use.",
            0.04,
            ScoreSource::Hybrid,
            Some(2.0),
        ),
    ];
    let mut ids = Vec::new();
    let hits = rows
        .iter()
        .enumerate()
        .map(|(index, (text, relevance, source, lexical_score))| {
            let id = fixture.excerpt(
                &session,
                u32::try_from(index + 1).unwrap(),
                "message",
                Some("assistant"),
                text,
            );
            ids.push(id.clone());
            SearchHit {
                doc_id: id,
                score: 0.9,
                source: *source,
                fast_score: Some(0.9),
                quality_score: None,
                lexical_score: *lexical_score,
                rerank_score: None,
                metadata: Some(json!({
                    "_ee_quality_scoring": {
                        "schema": crate::search::scoring::SEARCH_SCORING_POLICY_V1,
                        "rankingBound": 2.0,
                        "components": { "finalScore": relevance * 2.0 }
                    }
                })),
                explanation: None,
            }
        })
        .collect();
    let search = SearchReport {
        index_freshness: None,
        status: SearchStatus::Success,
        embed_backend: EmbedBackend::HashFallback,
        query: query.to_owned(),
        requested_limit: u32::try_from(rows.len()).unwrap(),
        results: hits,
        elapsed_ms: 0.0,
        errors: Vec::new(),
        degraded: Vec::new(),
        runtime_profile: RuntimeProfileReport::for_profile(
            crate::core::profile::OperatingProfile::Workstation,
            "test_fixture",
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
        scope_stats: MemoryScopeStats::new(MemoryScope::Swarm, false, None, 0),
    };
    let request = ContextRequest::new(ContextRequestInput::for_query(query)).unwrap();
    for (floor, expected_indices) in [
        (None, vec![0, 1, 2]),
        (Some(0.0), vec![0, 1, 2, 3]),
        (Some(0.15), vec![0]),
    ] {
        let mut degraded = Vec::new();
        let candidates = collect_direct_evidence_pack_candidates(
            &fixture.db,
            Path::new("/tmp/incident-card-pack"),
            &search,
            &request,
            &crate::models::QueryFilters::default(),
            floor,
            &mut degraded,
        )
        .unwrap();
        assert_eq!(candidates.len(), expected_indices.len(), "floor: {floor:?}");
        for (candidate, expected_index) in candidates.iter().zip(expected_indices) {
            assert_eq!(candidate.item.evidence_id, ids[expected_index]);
            assert_eq!(candidate.item.content, rows[expected_index].0);
            assert_eq!(
                candidate.item.relevance.into_inner(),
                rows[expected_index].1
            );
        }
        assert_eq!(
            degraded
                .iter()
                .any(|entry| entry.code == "context_evidence_below_relative_floor"),
            floor.is_none(),
        );
    }
}

#[test]
fn query_exclusions_hydrate_full_evidence_and_leave_allowed_card_sources_available() {
    let fixture = Fixture::new();
    let (repair, card) = fixture.incident(
        0x59_0701,
        "Quasar release builds after implementing Serialize for Widget.",
    );
    let mut baseline_degraded = Vec::new();
    let (baseline, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "quasar release",
        vec![fixture.candidate(&repair, 0.9)],
        &mut baseline_degraded,
    );
    assert_eq!(baseline.len(), 1);
    assert_eq!(baseline[0].item.evidence_id, card);
    assert!(baseline[0].item.content.contains("E0277"));

    let session = fixture.session(0x59_0702);
    let long_body = format!(
        "{} Use the legacy publication route.",
        "Quasar release checksums are verified. ".repeat(100),
    );
    let excluded = fixture.excerpt(&session, 1, "message", Some("assistant"), &long_body);
    let allowed = fixture.excerpt(
        &session,
        2,
        "message",
        Some("assistant"),
        "Quasar release checksums are verified with legacyguard.",
    );
    let missing = EvidenceId::from_uuid(uuid::Uuid::from_u128(0x59_0703)).to_string();
    let query = "quasar release -legacy -E0277";
    let search = SearchReport {
        index_freshness: None,
        status: SearchStatus::Success,
        embed_backend: EmbedBackend::HashFallback,
        query: query.to_owned(),
        requested_limit: 5,
        results: [&excluded, &card, &repair, &allowed, &missing]
            .into_iter()
            .map(|id| SearchHit {
                doc_id: id.clone(),
                score: 0.9,
                source: ScoreSource::Lexical,
                fast_score: None,
                quality_score: None,
                lexical_score: Some(0.9),
                rerank_score: None,
                // Search previews deliberately omit the excluded terms.
                metadata: Some(json!({"content": "Quasar release checksums are verified."})),
                explanation: None,
            })
            .collect(),
        elapsed_ms: 0.0,
        errors: Vec::new(),
        degraded: Vec::new(),
        runtime_profile: RuntimeProfileReport::for_profile(
            crate::core::profile::OperatingProfile::Workstation,
            "query_exclusion_fixture",
        ),
        rerank_configured_mode: crate::config::SearchRerankMode::Auto,
        rerank_configured_top_k: 50,
        rerank_runtime_available: false,
        relevance_floor_applied: Some(0.0),
        candidates_below_floor: 0,
        query_assist: None,
        source_mode_requested: SearchSourceMode::LexicalOnly,
        source_mode_applied: SearchSourceMode::LexicalOnly,
        source_mode_fallback: false,
        strict_source_mode: false,
        memory_scope: MemoryScope::Workspace,
        strict_scope: false,
        scope_stats: MemoryScopeStats::new(MemoryScope::Workspace, false, None, 0),
    };
    let mut request = ContextRequest::from_query(query).unwrap();
    request.max_results = Some(2);
    let mut degraded = Vec::new();
    let candidates = collect_direct_evidence_pack_candidates(
        &fixture.db,
        Path::new("/tmp/incident-card-pack"),
        &search,
        &request,
        &crate::models::QueryFilters::default(),
        Some(0.0),
        &mut degraded,
    )
    .unwrap();
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.item.evidence_id.as_str())
            .collect::<Vec<_>>(),
        vec![repair.as_str(), allowed.as_str()],
        "an excluded replacement card must not suppress its allowed source turn",
    );
    let mut draft =
        crate::pack::assemble_draft(query, request.budget, Vec::<PackCandidate>::new()).unwrap();
    append_ranked_native_pack_items(
        Vec::new(),
        candidates,
        &request,
        Some(0.0),
        &mut draft,
        &mut degraded,
    );
    assert_eq!(draft.evidence_items.len(), 2);
    assert!(draft.evidence_items.iter().all(|item| {
        !QueryExclusions::from_query(query)
            .unwrap()
            .matches(&item.content)
    }));
    assert_eq!(draft.selection_audit.selected_count, 2);
    assert!(
        degraded
            .iter()
            .any(|entry| entry.code == "context_evidence_hit_unhydrated")
    );
    assert!(degraded.iter().any(|entry| {
        entry.code == "context_filtered_results" && entry.message.contains("derived incident cards")
    }));
    assert_eq!(
        fixture
            .db
            .get_evidence_span(&excluded)
            .unwrap()
            .unwrap()
            .reader_text(),
        long_body
    );
    assert!(fixture.db.get_evidence_span(&card).unwrap().is_some());
}

#[test]
fn identical_projected_evidence_is_packed_once_without_merging_distinct_facts() {
    let fixture = Fixture::new();
    let mut ids = Vec::new();
    for (seed, text) in [
        (
            0x59_0301,
            "Published tally 1.2.0. Lesson for next time: bump the version in Cargo.toml and commit it before running cargo publish.",
        ),
        (
            0x59_0302,
            "Published sprocket 0.11.0. Lesson for next time: bump the version in Cargo.toml and commit it before running cargo publish.",
        ),
        (
            0x59_0303,
            "Clippy runs with -D warnings in CI, so fix needless_borrow before pushing.",
        ),
        (
            0x59_0304,
            "Published tally 1.2.0. Lesson for next time: bump the version in Cargo.toml and commit it before running cargo publish.",
        ),
    ] {
        let session = fixture.session(seed);
        ids.push(fixture.line(
            &session,
            1,
            "message",
            "assistant",
            &json!({"type": "assistant", "message": {"role": "assistant",
                "content": [{"type": "text", "text": text}]}}),
        ));
    }
    let mut candidates = vec![
        fixture.candidate(&ids[0], 0.56),
        fixture.candidate(&ids[1], 0.56),
        fixture.candidate(&ids[2], 0.40),
        fixture.candidate(&ids[3], 0.30),
    ];
    let before = ids
        .iter()
        .map(|id| fixture.db.get_evidence_span(id).unwrap().unwrap())
        .collect::<Vec<_>>();
    let mut degraded = Vec::new();
    collapse_duplicate_evidence(&mut candidates, &mut degraded, None);
    let kept = candidates
        .iter()
        .map(|candidate| candidate.item.evidence_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        vec![ids[0].as_str(), ids[1].as_str(), ids[2].as_str()],
    );
    assert_eq!(candidates[0].item.relevance.into_inner(), 0.56);
    assert_eq!(degraded.len(), 1);
    assert_eq!(
        degraded[0].code,
        "context_evidence_near_duplicates_collapsed"
    );
    assert!(
        degraded[0]
            .message
            .starts_with("1 imported evidence candidate(s)")
    );
    let mut repeated_degraded = Vec::new();
    collapse_duplicate_evidence(&mut candidates, &mut repeated_degraded, None);
    assert!(repeated_degraded.is_empty());
    for span in before {
        assert_eq!(fixture.db.get_evidence_span(&span.id).unwrap(), Some(span));
    }
}

#[test]
fn stored_evidence_keeps_numbers_negation_command_order_and_late_qualifications() {
    let fixture = Fixture::new();
    let session_id = fixture.session(0x45_0401);
    let shared = "The complete migration was checked against the persisted replay. ".repeat(20);
    let texts = [
        "Use protocol 17 after the compatibility tests pass.".to_owned(),
        "Use protocol 18 after the compatibility tests pass.".to_owned(),
        "The release must include checksum verification before publishing the final artifact."
            .to_owned(),
        "The release must not include checksum verification before publishing the final artifact."
            .to_owned(),
        "Use cp source.txt destination.txt for the inspected output.".to_owned(),
        "Use cp destination.txt source.txt for the inspected output.".to_owned(),
        format!("{shared}Only use protocol 17 in this case."),
        format!("{shared}Never use protocol 17 in this case."),
    ];
    let mut ids = Vec::new();
    for (index, text) in texts.iter().enumerate() {
        ids.push(fixture.line(
            &session_id,
            index as u32 + 1,
            "message",
            "assistant",
            &json!({"type": "assistant", "message": {"role": "assistant", "content": text}}),
        ));
    }
    let session = fixture.db.get_session(&session_id).unwrap().unwrap();
    for id in &ids {
        assert!(
            fixture
                .db
                .get_evidence_span(id)
                .unwrap()
                .unwrap()
                .is_search_admitted_for_session(&fixture.workspace_id, &session)
        );
    }
    let mut candidates = ids
        .iter()
        .map(|id| fixture.candidate(id, 0.8))
        .collect::<Vec<_>>();
    let before = candidates
        .iter()
        .map(|candidate| candidate.item.clone())
        .collect::<Vec<_>>();
    let mut degraded = Vec::new();
    collapse_duplicate_evidence(&mut candidates, &mut degraded, None);
    assert!(degraded.is_empty());
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| &candidate.item)
            .collect::<Vec<_>>(),
        before.iter().collect::<Vec<_>>()
    );
    assert_eq!(candidates.len(), texts.len());
    for (index, candidate) in candidates.iter().enumerate() {
        assert_eq!(
            candidate.item.content,
            format!("assistant: {}", texts[index])
        );
        assert_eq!(candidate.item.evidence_id, ids[index]);
        assert_eq!(
            (candidate.item.start_line, candidate.item.end_line),
            (index as u32 + 1, index as u32 + 1)
        );
    }
}

#[test]
fn plain_reader_bodies_retain_their_original_source_roles_and_kinds() {
    let fixture = Fixture::new();
    let session_id = fixture.session(0x45_0402);
    let text = "The compatibility test passed after pinning the protocol version.";
    let mut ids = Vec::new();
    for (index, (kind, role)) in [
        ("message", Some("user")),
        ("message", Some("assistant")),
        ("message", None),
        ("summary", None),
        ("message", Some("assistant")),
    ]
    .into_iter()
    .enumerate()
    {
        ids.push(fixture.excerpt(&session_id, index as u32 + 1, kind, role, text));
    }
    let session = fixture.db.get_session(&session_id).unwrap().unwrap();
    for id in &ids {
        let row = fixture.db.get_evidence_span(id).unwrap().unwrap();
        assert!(row.is_search_admitted_for_session(&fixture.workspace_id, &session));
        assert_eq!(
            row.reader_text(),
            text,
            "historical plain text has no embedded role label"
        );
    }
    let mut candidates = ids
        .iter()
        .map(|id| fixture.candidate(id, 0.8))
        .collect::<Vec<_>>();
    let mut degraded = Vec::new();
    collapse_duplicate_evidence(&mut candidates, &mut degraded, None);
    assert_eq!(
        candidates
            .iter()
            .map(|candidate| candidate.item.evidence_id.as_str())
            .collect::<Vec<_>>(),
        ids[..4].iter().map(String::as_str).collect::<Vec<_>>()
    );
    assert_eq!(candidates[0].source_role.as_deref(), Some("user"));
    assert_eq!(candidates[1].source_role.as_deref(), Some("assistant"));
    assert_eq!(candidates[2].source_role, None);
    assert_eq!(candidates[3].span_kind, "summary");
    assert_eq!(degraded.len(), 1);
    assert!(
        degraded[0]
            .message
            .starts_with("1 imported evidence candidate(s)")
    );
}

#[test]
fn obsolete_incident_card_proof_is_withheld_without_hiding_the_observed_turn() {
    let fixture = Fixture::new();
    let (turn_id, card_id) = fixture.incident(
        0x59_0501,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    let card = fixture.db.get_evidence_span(&card_id).unwrap().unwrap();
    let proof = fixture
        .db
        .list_evidence_spans_for_session(&card.session_id)
        .unwrap()
        .into_iter()
        .find(|span| !span.is_derived_incident_card() && span.end_line == 5)
        .expect("verifying result");
    fixture
        .db
        .execute_raw(&format!(
            "UPDATE evidence_spans SET excerpt = 'stale verification source' WHERE id = '{}'",
            proof.id
        ))
        .unwrap();

    let mut degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![
            fixture.candidate(&card_id, 0.9),
            fixture.candidate(&turn_id, 0.8),
        ],
        &mut degraded,
    );
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].item.evidence_id, turn_id);
    assert!(!preferred[0].incident_card);
    assert!(degraded.iter().any(|entry| {
        entry.code == "context_evidence_hit_unhydrated"
            && entry.message.contains("current failure/repair/retry proof")
    }));
}

#[test]
fn withdrawn_card_or_proof_cannot_consume_its_matched_source_turns() {
    for withdraw_card in [false, true] {
        let fixture = Fixture::new();
        let (repair_id, card_id, facts) = fixture.incident_with_interleaved_turns(
            0x59_0503,
            "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
            &[("user", "Retain invoice history for 90 days.")],
        );
        let card = fixture.db.get_evidence_span(&card_id).unwrap().unwrap();
        let proof_id = fixture
            .db
            .list_evidence_spans_for_session(&card.session_id)
            .unwrap()
            .into_iter()
            .find(|span| {
                !crate::core::incident_card::proof::requires_proof(span)
                    && span.end_line == card.end_line
            })
            .expect("verifying result")
            .id;
        let direct_card = fixture.candidate(&card_id, 0.95);
        let repair = fixture.candidate(&repair_id, 0.9);
        let fact = fixture.candidate(&facts[0], 0.85);
        let withdrawn_id = if withdraw_card { &card_id } else { &proof_id };
        fixture
            .db
            .with_transaction_error(|| {
                fixture.db.withdraw_cass_evidence_in_current_snapshot(
                    &fixture.workspace_id,
                    withdrawn_id,
                    "This evidence must no longer authorize guidance.",
                    None,
                    false,
                )
            })
            .unwrap();

        let mut degraded = Vec::new();
        let (preferred, _) = prefer_incident_cards(
            &fixture.db,
            std::slice::from_ref(&fixture.workspace_id),
            &crate::models::QueryFilters::default(),
            "widget serialize",
            vec![direct_card, repair.clone(), fact.clone()],
            &mut degraded,
        );
        assert_eq!(preferred.len(), 2);
        assert_eq!(preferred[0].item, repair.item);
        assert_eq!(preferred[1].item, fact.item);
        assert!(degraded.iter().any(|entry| {
            entry.code == "context_evidence_hit_unhydrated"
                && entry.message.contains("current failure/repair/retry proof")
        }));
    }
}

#[test]
fn incident_card_lookup_failure_is_reported_and_keeps_original_transcript_candidate() {
    let fixture = Fixture::new();
    let (turn_id, _) = fixture.incident(
        0x59_0502,
        "Widget needs to derive Serialize because the store writes it. Added the derive in src/widget.rs.",
    );
    let turn = fixture.candidate(&turn_id, 0.8);
    fixture
        .db
        .execute_raw("ALTER TABLE evidence_spans RENAME TO unavailable_incident_sources")
        .unwrap();

    let mut degraded = Vec::new();
    let (preferred, _) = prefer_incident_cards(
        &fixture.db,
        std::slice::from_ref(&fixture.workspace_id),
        &crate::models::QueryFilters::default(),
        "widget serialize",
        vec![turn],
        &mut degraded,
    );
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].item.evidence_id, turn_id);
    assert!(!preferred[0].incident_card);
    assert!(degraded.iter().any(|entry| {
        entry.code == "context_evidence_hit_unhydrated"
            && entry
                .message
                .contains("original transcript candidates were retained")
    }));
    assert!(
        degraded
            .iter()
            .all(|entry| !entry.message.contains("unavailable_incident_sources"))
    );
}
