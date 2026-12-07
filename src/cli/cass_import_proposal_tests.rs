//! CLI boundary regressions for explicit CASS import-to-review proposals.

use std::path::Path;

use clap::Parser;

use super::{
    CassImportReport, Cli, Command, ImportCommand, cass_import_human_summary,
    cass_import_response_v2, reconcile_cass_import_index,
};
use crate::cass::import::{CassHistoryRefusal, ImportSessionStatus, ImportedCassSession};
use crate::core::cass_review::review_imported_sessions;
use crate::db::{CreateWorkspaceInput, DbConnection, EvidenceAdmissionTally};
use crate::models::SessionId;
use crate::output::{FieldSelector, apply_field_selector_to_json};

type TestResult = Result<(), String>;

fn import_report(workspace: &Path, dry_run: bool) -> CassImportReport {
    CassImportReport {
        schema: crate::models::IMPORT_CASS_SCHEMA_V1,
        workspace_path: workspace.display().to_string(),
        database_path: Some(workspace.join("custom-import.db").display().to_string()),
        source_id: "cli-proposal-test".to_owned(),
        ledger_id: None,
        dry_run,
        since: None,
        sessions_discovered: 0,
        sessions_imported: 0,
        sessions_skipped: 0,
        spans_imported: 0,
        index_jobs_queued: 0,
        index_required_action: None,
        status: "completed".to_owned(),
        sessions: Vec::new(),
        evidence_admission: EvidenceAdmissionTally::default(),
    }
}

fn session(number: u128, status: ImportSessionStatus) -> ImportedCassSession {
    ImportedCassSession {
        source_path: format!("source-{number}.jsonl"),
        session_id: Some(SessionId::from_uuid(uuid::Uuid::from_u128(number)).to_string()),
        index_job_id: None,
        status,
        recall_deferred: false,
        spans_imported: 0,
        message_count: Some(1),
        missing_metadata: Vec::new(),
    }
}

fn reconcile_index_for_test(
    report: &mut CassImportReport,
    proposal_mutation: bool,
) -> Result<Option<super::CassImportDegradation>, String> {
    let mut owned = report.clone();
    let (updated, degradation) =
        crate::core::run_cli_with_cx(std::time::Duration::from_secs(30), |cx| async move {
            let degradation = reconcile_cass_import_index(&cx, &mut owned, proposal_mutation)
                .await
                .map_err(|reason| format!("{reason:?}"))?;
            Ok::<_, String>((owned, degradation))
        })
        .map_err(|error| error.to_string())??;
    *report = updated;
    Ok(degradation)
}

#[test]
fn cass_import_proposals_are_explicit_and_require_captured_spans() -> TestResult {
    for (argv, propose, dry_run) in [
        (vec!["ee", "import", "cass"], false, false),
        (vec!["ee", "import", "cass", "--propose"], true, false),
        (
            vec!["ee", "import", "cass", "--propose", "--dry-run"],
            true,
            true,
        ),
    ] {
        let cli = Cli::try_parse_from(argv).map_err(|error| error.to_string())?;
        let Some(Command::Import(ImportCommand::Cass(options))) = cli.command else {
            return Err("expected CASS import arguments".to_owned());
        };
        assert_eq!(options.propose, propose);
        assert_eq!(options.dry_run, dry_run);
    }
    assert!(Cli::try_parse_from(["ee", "import", "cass", "--propose", "--no-spans"]).is_err());
    Ok(())
}

#[test]
fn cass_import_proposal_preview_preserves_absent_store_and_standard_receipt() -> TestResult {
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = directory.path().join("absent-workspace");
    let mut report = import_report(&workspace, true);
    report.sessions_discovered = 1;
    report
        .sessions
        .push(session(1, ImportSessionStatus::WouldImport));
    let review = review_imported_sessions(&report);
    assert_eq!(review.sessions_planned, 1);
    assert!(!review.durable_mutation);
    // Even a caller claiming proposal mutation cannot open a store in dry-run.
    assert!(reconcile_index_for_test(&mut report, true)?.is_none());
    let response = cass_import_response_v2(&report, None, Some(&review));
    let standard = apply_field_selector_to_json(&response.to_string(), &FieldSelector::standard())
        .map_err(|error| error.to_string())?;
    let standard: serde_json::Value =
        serde_json::from_str(&standard).map_err(|error| error.to_string())?;
    assert_eq!(standard["data"]["review"]["status"], "planned");
    assert_eq!(standard["data"]["review"]["sessionsPlanned"], 1);
    assert_eq!(standard["data"]["review"]["candidatesPersisted"], 0);
    assert!(
        cass_import_response_v2(&report, None, None)["data"]
            .get("review")
            .is_none()
    );
    assert!(cass_import_human_summary(&report, None, Some(&review)).contains("review planned"));
    assert!(!workspace.exists());
    Ok(())
}

#[test]
fn cass_import_keeps_history_index_and_review_failures_in_one_success_receipt() -> TestResult {
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = directory.path().join("missing-after-import");
    let mut report = import_report(&workspace, false);
    report.sessions_discovered = 2;
    report.sessions_imported = 1;
    report
        .sessions
        .push(session(1, ImportSessionStatus::Imported));
    report.sessions[0].recall_deferred = true;
    report.sessions.push(session(
        2,
        ImportSessionStatus::Refused(CassHistoryRefusal::Changed),
    ));
    let review = review_imported_sessions(&report);
    assert_eq!(review.sessions_failed, 1);
    assert_eq!(review.sessions_refused, 1);
    let index = report.record_index_publish_failure("the committed generation is not published");
    let response = cass_import_response_v2(&report, Some(&index), Some(&review));
    assert_eq!(response["success"], true);
    assert_eq!(response["data"]["sessionsImported"], 1);
    assert_eq!(response["data"]["review"]["partialFailure"], true);
    let degraded = response["degraded"]
        .as_array()
        .ok_or_else(|| "missing degradation array".to_owned())?;
    for expected in [
        "cass_import_history_refused",
        "cass_import_recall_deferred",
        "cass_import_index_publish_failed",
        "cass_import_review_partial",
    ] {
        assert!(degraded.iter().any(|entry| entry["code"] == expected));
    }
    let human = cass_import_human_summary(&report, Some(&index), Some(&review));
    assert!(human.contains("review partial"));
    assert!(human.contains("cass_import_review_partial"));
    assert!(human.contains("--database"));
    assert!(!workspace.exists());
    Ok(())
}

#[test]
fn proposal_backfill_does_not_skip_index_verification_without_import_jobs() -> TestResult {
    let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = directory
        .path()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let mut report = import_report(&workspace, false);
    let database_path = report
        .database_path
        .as_deref()
        .ok_or("database binding missing")?;
    let connection = DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
    connection.migrate().map_err(|error| error.to_string())?;
    connection
        .insert_workspace(
            &crate::core::workspace::stable_workspace_id(&workspace),
            &CreateWorkspaceInput {
                path: workspace.display().to_string(),
                name: Some("proposal-backfill".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;
    connection.close().map_err(|error| error.to_string())?;

    assert!(reconcile_index_for_test(&mut report, false)?.is_none());
    let degradation = reconcile_index_for_test(&mut report, true)?
        .ok_or_else(|| "a proposal-only backfill must verify its unbuilt index".to_owned())?;
    assert_eq!(degradation.code, "cass_import_index_publish_failed");
    assert_eq!(report.index_jobs_queued, 0);
    let repair = report
        .index_required_action
        .as_deref()
        .ok_or("pending index repair missing")?;
    assert!(repair.contains("ee index rebuild"));
    assert!(repair.contains("--database"));
    assert!(repair.contains("custom-import.db"));
    assert_eq!(repair, degradation.repair);
    Ok(())
}

#[cfg(feature = "lexical-bm25")]
mod store_publication {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::{import_report, reconcile_index_for_test};
    use crate::cass::import::{CassImportReport, ImportSessionStatus, ImportedCassSession};
    use crate::core::index::{
        IndexHealth, IndexStatusOptions, get_index_status, install_test_hash_workspace_embedder,
    };
    use crate::db::{
        CreateEvidenceSpanInput, CreateSearchIndexJobInput, CreateSessionInput,
        CreateWorkspaceInput, DbConnection, EvidenceProducerKind, SearchIndexJobType,
    };
    use crate::models::{EvidenceId, SessionId};
    use crate::search::LexicalRead;

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

    /// Seed the durable CASS rows and pending job that the CLI publisher consumes.
    /// Publication and lexical reads below use the real index implementation.
    fn committed_import(
        workspace: &Path,
        database: &Path,
        token: &str,
    ) -> TestResult<CassImportReport> {
        std::fs::create_dir_all(database.parent().ok_or("database parent missing")?)?;
        let db = DbConnection::open_file(database)?;
        db.migrate()?;
        let workspace_id = crate::core::workspace::stable_workspace_id(workspace);
        db.insert_workspace(
            &workspace_id,
            &CreateWorkspaceInput {
                path: workspace.display().to_string(),
                name: None,
            },
        )?;
        let session_id = SessionId::now().to_string();
        let source_path = workspace.join("session.jsonl").display().to_string();
        let content = format!("The {token} transcript belongs to this selected store.");
        let content_hash = format!("blake3:{}", blake3::hash(content.as_bytes()));
        db.insert_session(
            &session_id,
            &CreateSessionInput {
                workspace_id: workspace_id.clone(),
                cass_session_id: session_id.clone(),
                source_path: Some(source_path.clone()),
                agent_name: Some("codex".to_owned()),
                model: None,
                started_at: None,
                ended_at: None,
                message_count: 1,
                token_count: None,
                content_hash: content_hash.clone(),
                metadata_json: None,
            },
        )?;
        db.insert_evidence_span(
            &EvidenceId::now().to_string(),
            &CreateEvidenceSpanInput {
                workspace_id: workspace_id.clone(),
                session_id: session_id.clone(),
                memory_id: None,
                producer_kind: EvidenceProducerKind::CassImport,
                cass_span_id: format!("{session_id}:1"),
                span_kind: "message".to_owned(),
                start_line: 1,
                end_line: 1,
                start_byte: None,
                end_byte: None,
                role: Some("assistant".to_owned()),
                excerpt: content,
                content_hash,
                metadata_json: None,
                inherited_redaction_classes: Vec::new(),
            },
        )?;
        // The schema requires `sidx_` plus a 26-char payload (31 chars).
        let index_job_id = format!("sidx_{}", &uuid::Uuid::now_v7().simple().to_string()[..26]);
        db.insert_search_index_job(
            &index_job_id,
            &CreateSearchIndexJobInput {
                workspace_id,
                job_type: SearchIndexJobType::Incremental,
                document_source: Some("session".to_owned()),
                document_id: Some(session_id.clone()),
                documents_total: 0,
            },
        )?;
        db.close()?;

        let mut report = import_report(workspace, false);
        report.database_path = Some(database.display().to_string());
        report.sessions_discovered = 1;
        report.sessions_imported = 1;
        report.spans_imported = 1;
        report.index_jobs_queued = 1;
        report.sessions.push(ImportedCassSession {
            source_path,
            session_id: Some(session_id),
            index_job_id: Some(index_job_id),
            status: ImportSessionStatus::Imported,
            recall_deferred: false,
            spans_imported: 1,
            message_count: Some(1),
            missing_metadata: Vec::new(),
        });
        Ok(report)
    }

    fn index_files(directory: &Path) -> TestResult<BTreeMap<PathBuf, Vec<u8>>> {
        let mut files = BTreeMap::new();
        for entry in std::fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_dir() {
                files.extend(index_files(&path)?);
            } else {
                files.insert(path.clone(), std::fs::read(path)?);
            }
        }
        Ok(files)
    }

    fn lexical_matches(index: &Path, query: &str) -> TestResult<usize> {
        let reader = crate::search::open_lexical_index_read_only(&index.join("lexical"))?;
        let query = query.to_owned();
        let count = crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
            reader
                .search(&cx, &query, 10)
                .await
                .map(|hits| hits.len())
                .map_err(|error| error.to_string())
        })??;
        Ok(count)
    }

    fn assert_published(
        workspace: &Path,
        database: &Path,
        report: &CassImportReport,
    ) -> TestResult {
        let status = get_index_status(&IndexStatusOptions {
            workspace_path: workspace.to_path_buf(),
            database_path: Some(database.to_path_buf()),
            index_dir: None,
        })?;
        assert_eq!(status.health, IndexHealth::Ready, "{status:?}");
        assert_eq!(status.db_generation, status.index_generation);
        assert!(report.index_required_action.is_none());
        let db = DbConnection::open_file_read_only(database)?;
        let job_id = report.sessions[0]
            .index_job_id
            .as_deref()
            .ok_or("job missing")?;
        let job = db
            .get_search_index_job(job_id)?
            .ok_or("committed job missing")?;
        assert_eq!(job.status, "completed");
        assert!(job.documents_indexed > 0);
        db.close()?;
        Ok(())
    }

    fn reindex_preview(
        workspace: &Path,
        database: Option<&Path>,
        index: Option<&Path>,
    ) -> TestResult<serde_json::Value> {
        let mut args = vec![
            "ee".to_owned(),
            "--workspace".to_owned(),
            workspace.display().to_string(),
            "--json".to_owned(),
            "--fields".to_owned(),
            "full".to_owned(),
            "db".to_owned(),
            "reindex".to_owned(),
            "--dry-run".to_owned(),
        ];
        for (flag, path) in [("--database", database), ("--index-dir", index)] {
            if let Some(path) = path {
                args.extend([flag.to_owned(), path.display().to_string()]);
            }
        }
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let exit = super::super::run(
            args.into_iter().map(std::ffi::OsString::from),
            &mut stdout,
            &mut stderr,
        );
        assert_eq!(
            exit,
            super::super::ProcessExitCode::Success,
            "{}\n{}",
            String::from_utf8_lossy(&stdout),
            String::from_utf8_lossy(&stderr),
        );
        let response: serde_json::Value = serde_json::from_slice(&stdout)?;
        Ok(response["data"]["report"].clone())
    }

    #[test]
    fn cass_publication_keeps_selected_standard_stores_and_workspace_index_isolated() -> TestResult
    {
        let directory = tempfile::tempdir()?;
        let workspace = directory.path().canonicalize()?;
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace);
        let _embedder = install_test_hash_workspace_embedder(&workspace_id);
        let default_database = workspace.join(".ee/ee.db");
        let default_index = workspace.join(".ee/index");
        let mut default_report = committed_import(&workspace, &default_database, "defaultcobalt")?;
        assert!(reconcile_index_for_test(&mut default_report, false)?.is_none());
        assert_published(&workspace, &default_database, &default_report)?;
        assert!(lexical_matches(&default_index, "defaultcobalt")? > 0);
        let original_index = index_files(&default_index)?;
        assert!(original_index.contains_key(&default_index.join("meta.json")));

        for (layout, token) in [
            (".ee-campaign/ee.db", "campaignquartz"),
            ("alternate/.ee/ee.db", "alternateamber"),
        ] {
            let database = workspace.join(layout);
            let index = database.parent().ok_or("store missing")?.join("index");
            let mut report = committed_import(&workspace, &database, token)?;
            assert!(reconcile_index_for_test(&mut report, false)?.is_none());
            assert_published(&workspace, &database, &report)?;
            assert!(index.join("meta.json").is_file());
            assert!(lexical_matches(&index, token)? > 0);
            assert_eq!(lexical_matches(&index, "defaultcobalt")?, 0);
            assert_eq!(lexical_matches(&default_index, token)?, 0);
            assert_eq!(index_files(&default_index)?, original_index);
            let selected_index = index_files(&index)?;
            let preview = reindex_preview(&workspace, Some(&database), None)?;
            assert_eq!(preview["indexDir"], index.display().to_string());
            assert_eq!(preview["indexHealth"], "ready");
            assert_eq!(index_files(&index)?, selected_index);
            assert_eq!(index_files(&default_index)?, original_index);
        }
        let default_preview = reindex_preview(&workspace, None, None)?;
        assert_eq!(
            default_preview["pendingActions"][0]["command"],
            format!(
                "ee index rebuild --workspace {} --json",
                super::super::shell_quote_cli_arg(&workspace.display().to_string()),
            ),
        );
        Ok(())
    }

    #[test]
    fn named_database_keeps_workspace_index_and_reindex_preserves_explicit_override() -> TestResult
    {
        let directory = tempfile::tempdir()?;
        let workspace = directory.path().join("workspace with 'quotes'");
        std::fs::create_dir_all(&workspace)?;
        let workspace = workspace.canonicalize()?;
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace);
        let _embedder = install_test_hash_workspace_embedder(&workspace_id);
        let database = workspace.join("named import.db");
        let index = workspace.join(".ee/index");
        let mut report = committed_import(&workspace, &database, "namedtopaz")?;
        assert!(reconcile_index_for_test(&mut report, false)?.is_none());
        assert_published(&workspace, &database, &report)?;
        assert!(lexical_matches(&index, "namedtopaz")? > 0);
        assert!(!workspace.join("index").exists());
        assert!(!workspace.join(".ee/ee.db").exists());
        let original_index = index_files(&index)?;
        let preview = reindex_preview(&workspace, Some(&database), None)?;
        assert_eq!(preview["indexDir"], index.display().to_string());
        assert_eq!(preview["indexHealth"], "ready");

        let explicit_index = workspace.join("operator's explicit index");
        let preview = reindex_preview(&workspace, Some(&database), Some(&explicit_index))?;
        assert_eq!(preview["indexDir"], explicit_index.display().to_string());
        assert_eq!(preview["indexHealth"], "missing");
        assert!(!explicit_index.exists());
        assert_eq!(index_files(&index)?, original_index);

        #[cfg(unix)]
        {
            let command = preview["pendingActions"][0]["command"]
                .as_str()
                .ok_or("rebuild command missing")?;
            // Resolve the suggested command in a shell without running ee or
            // writing an index. Spaces and apostrophes must survive as one arg.
            let script = format!("ee() {{ printf '%s\\n' \"$@\"; }}\n{command}");
            let output = std::process::Command::new("sh")
                .args(["-c", &script])
                .output()?;
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout)?
                    .lines()
                    .collect::<Vec<_>>(),
                vec![
                    "index",
                    "rebuild",
                    "--workspace",
                    workspace.to_str().ok_or("workspace not UTF-8")?,
                    "--database",
                    database.to_str().ok_or("database not UTF-8")?,
                    "--index-dir",
                    explicit_index.to_str().ok_or("index not UTF-8")?,
                    "--json",
                ],
            );
        }
        Ok(())
    }
}
