//! Procedure distillation and management operations (EE-411).
//!
//! Provides propose, show, list, and export operations for procedures
//! distilled from recorder runs and curation events.

use std::fs::{self, OpenOptions};
use std::io::Write as IoWrite;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::db::{
    CreateAuditInput, CreateProcedureEventInput, CreateProcedureInput, DbConnection, DbError,
    PromoteProcedureRecordInput, StoredProcedure, StoredProcedureEvent, audit_actions,
    generate_audit_id,
};
use crate::models::{
    DomainError, ProcedureExportFormat, ProcedureMaturity, ProcedureStatus,
    ProcedureVerificationStatus, SKILL_CAPSULE_SCHEMA_V1, SkillCapsuleInstallMode,
};
use crate::output::markdown;

/// Schema for procedure propose report.
pub const PROCEDURE_PROPOSE_REPORT_SCHEMA_V1: &str = "ee.procedure.propose_report.v1";

/// Schema for procedure show report.
pub const PROCEDURE_SHOW_REPORT_SCHEMA_V1: &str = "ee.procedure.show_report.v1";

/// Schema for procedure list report.
pub const PROCEDURE_LIST_REPORT_SCHEMA_V1: &str = "ee.procedure.list_report.v1";

/// Schema for procedure export report.
pub const PROCEDURE_EXPORT_REPORT_SCHEMA_V1: &str = "ee.procedure.export_report.v1";

/// Schema for procedure promotion dry-run reports.
pub const PROCEDURE_PROMOTE_REPORT_SCHEMA_V1: &str = "ee.procedure.promote_report.v1";

/// Schema for procedure retirement reports.
pub const PROCEDURE_RETIRE_REPORT_SCHEMA_V1: &str = "ee.procedure.retire_report.v1";

/// Schema for procedure drift detection reports.
pub const PROCEDURE_DRIFT_REPORT_SCHEMA_V1: &str = "ee.procedure.drift_report.v1";

/// Schema for planned procedure promotion curation records.
pub const PROCEDURE_PROMOTION_CURATION_SCHEMA_V1: &str = "ee.procedure.promotion_curation.v1";

/// Schema for planned procedure promotion audit records.
pub const PROCEDURE_PROMOTION_AUDIT_SCHEMA_V1: &str = "ee.procedure.promotion_audit.v1";

fn normalized_procedure_token(input: &str) -> String {
    let mut normalized = String::with_capacity(input.len());
    let mut previous_was_lowercase_or_digit = false;

    for character in input.trim().chars() {
        match character {
            '-' | '_' => {
                if !normalized.ends_with('_') {
                    normalized.push('_');
                }
                previous_was_lowercase_or_digit = false;
            }
            ch if ch.is_ascii_uppercase() => {
                if previous_was_lowercase_or_digit && !normalized.ends_with('_') {
                    normalized.push('_');
                }
                normalized.push(ch.to_ascii_lowercase());
                previous_was_lowercase_or_digit = false;
            }
            ch => {
                normalized.push(ch.to_ascii_lowercase());
                previous_was_lowercase_or_digit = ch.is_ascii_lowercase() || ch.is_ascii_digit();
            }
        }
    }

    normalized
}

// ============================================================================
// Propose Operation
// ============================================================================

/// Options for proposing a new procedure.
#[derive(Clone, Debug, Default)]
pub struct ProcedureProposeOptions {
    pub workspace: PathBuf,
    pub title: String,
    pub summary: Option<String>,
    pub source_run_ids: Vec<String>,
    pub evidence_ids: Vec<String>,
    pub dry_run: bool,
}

/// Report from proposing a procedure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureProposeReport {
    pub schema: String,
    pub procedure_id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub source_run_count: usize,
    pub evidence_count: usize,
    pub dry_run: bool,
    pub created_at: String,
}

impl ProcedureProposeReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }

    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        crate::core::serialize_pretty_or_error(self)
    }
}

/// Propose a new procedure from recorder runs and evidence.
pub fn propose_procedure(
    options: &ProcedureProposeOptions,
) -> Result<ProcedureProposeReport, DomainError> {
    let procedure_id = format!("proc_{}", generate_id());
    let created_at = Utc::now().to_rfc3339();
    let summary = options.summary.clone().unwrap_or_else(|| {
        "Procedure candidate request from explicit evidence; ee did not distill steps or claims."
            .to_owned()
    });
    if !options.dry_run {
        let store = open_writable_procedure_store(
            &options.workspace,
            "procedure proposal requires an initialized ee workspace database",
        )?;
        let evidence_uris = procedure_evidence_uris(&options.source_run_ids, &options.evidence_ids);
        let event_id = format!("pevt_{}", generate_id());
        with_procedure_transaction(&store.connection, || {
            let procedure = store
                .connection
                .insert_procedure(
                    &procedure_id,
                    &CreateProcedureInput {
                        workspace_id: store.workspace_id.clone(),
                        name: options.title.clone(),
                        body: summary.clone(),
                        level: "procedural".to_owned(),
                        maturity: ProcedureMaturity::Provisional.as_str().to_owned(),
                        confidence: initial_procedure_confidence(evidence_uris.len()),
                        utility: 0.50,
                        importance: 0.60,
                        evidence_uris: evidence_uris.clone(),
                        created_at: Some(created_at.clone()),
                    },
                )
                .map_err(storage_error("failed to persist procedure"))?;
            store
                .connection
                .insert_procedure_event(
                    &event_id,
                    &CreateProcedureEventInput {
                        workspace_id: store.workspace_id.clone(),
                        procedure_id: procedure_id.clone(),
                        event_type: "created".to_owned(),
                        from_maturity: None,
                        to_maturity: Some(procedure.maturity),
                        reason: Some("procedure proposed from explicit evidence".to_owned()),
                        evidence_uris,
                        actor: None,
                        created_at: Some(created_at.clone()),
                    },
                )
                .map_err(storage_error("failed to record procedure creation event"))?;
            let audit_id = generate_audit_id();
            let audit_details = json!({
                "eventId": event_id,
                "title": options.title.as_str(),
                "sourceRunIds": &options.source_run_ids,
                "evidenceIds": &options.evidence_ids,
                "dryRun": false,
            })
            .to_string();
            store
                .connection
                .insert_audit(
                    &audit_id,
                    &CreateAuditInput {
                        workspace_id: Some(store.workspace_id.clone()),
                        actor: Some("agent".to_owned()),
                        action: audit_actions::PROCEDURE_CREATE.to_owned(),
                        target_type: Some("procedure".to_owned()),
                        target_id: Some(procedure_id.clone()),
                        details: Some(audit_details),
                    },
                )
                .map_err(storage_error("failed to audit procedure creation"))?;
            Ok(())
        })?;
    }

    let report = ProcedureProposeReport {
        schema: PROCEDURE_PROPOSE_REPORT_SCHEMA_V1.to_owned(),
        procedure_id: procedure_id.clone(),
        title: options.title.clone(),
        summary,
        status: if options.dry_run {
            ProcedureStatus::Candidate.as_str()
        } else {
            ProcedureMaturity::Provisional.as_str()
        }
        .to_owned(),
        source_run_count: options.source_run_ids.len(),
        evidence_count: options.evidence_ids.len(),
        dry_run: options.dry_run,
        created_at,
    };

    Ok(report)
}

// ============================================================================
// Show Operation
// ============================================================================

/// Options for showing a procedure.
#[derive(Clone, Debug, Default)]
pub struct ProcedureShowOptions {
    pub workspace: PathBuf,
    pub procedure_id: String,
    pub include_steps: bool,
    pub include_verification: bool,
}

/// Report from showing a procedure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureShowReport {
    pub schema: String,
    pub procedure: ProcedureDetail,
    pub steps: Vec<ProcedureStepDetail>,
    pub verification: Option<VerificationDetail>,
    pub history: Vec<ProcedureHistoryEvent>,
}

/// Durable procedure projection supplied by a repository or fixture.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureRecord {
    pub procedure: ProcedureDetail,
    pub steps: Vec<ProcedureStepDetail>,
    pub verification: Option<VerificationDetail>,
    pub history: Vec<ProcedureHistoryEvent>,
}

impl ProcedureRecord {
    #[must_use]
    pub fn new(procedure: ProcedureDetail) -> Self {
        Self {
            procedure,
            steps: Vec::new(),
            verification: None,
            history: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_steps(mut self, steps: Vec<ProcedureStepDetail>) -> Self {
        self.steps = steps;
        self
    }

    #[must_use]
    pub fn with_verification(mut self, verification: VerificationDetail) -> Self {
        self.verification = Some(verification);
        self
    }

    #[must_use]
    pub fn with_history(mut self, history: Vec<ProcedureHistoryEvent>) -> Self {
        self.history = history;
        self
    }

    #[must_use]
    pub fn list_item(&self) -> ProcedureListItem {
        ProcedureListItem {
            procedure_id: self.procedure.procedure_id.clone(),
            title: self.procedure.title.clone(),
            status: self.procedure.status.clone(),
            step_count: usize_to_u32_saturating(self.steps.len()),
            created_at: self.procedure.created_at.clone(),
        }
    }
}

/// Procedure detail for show report.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureDetail {
    pub procedure_id: String,
    pub title: String,
    pub summary: String,
    pub status: String,
    pub step_count: u32,
    pub source_run_ids: Vec<String>,
    pub evidence_ids: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub verified_at: Option<String>,
}

/// Step detail for show report.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureStepDetail {
    pub step_id: String,
    pub sequence: u32,
    pub title: String,
    pub instruction: String,
    pub command_hint: Option<String>,
    pub required: bool,
}

/// Verification detail for show report.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerificationDetail {
    pub status: String,
    pub verified_at: Option<String>,
    pub verified_by: Option<String>,
    pub pass_count: u32,
    pub fail_count: u32,
}

/// One persisted procedure history entry.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureHistoryEvent {
    pub event_id: String,
    pub event_type: String,
    pub from_maturity: Option<String>,
    pub to_maturity: Option<String>,
    pub reason: Option<String>,
    pub evidence_uris: Vec<String>,
    pub actor: Option<String>,
    pub created_at: String,
}

impl ProcedureShowReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

/// Show details of a procedure.
pub fn show_procedure(options: &ProcedureShowOptions) -> Result<ProcedureShowReport, DomainError> {
    let records = load_procedure_records(&options.workspace, None, u32::MAX)?;
    show_procedure_from_records(options, &records)
}

/// Show details from explicit procedure records.
pub fn show_procedure_from_records(
    options: &ProcedureShowOptions,
    records: &[ProcedureRecord],
) -> Result<ProcedureShowReport, DomainError> {
    let procedure_id = options.procedure_id.trim();
    if procedure_id.is_empty() {
        return Err(DomainError::Usage {
            message: "procedure id is required".to_owned(),
            repair: Some("ee procedure show --help".to_owned()),
        });
    }

    let Some(record) = records
        .iter()
        .find(|record| record.procedure.procedure_id == procedure_id)
    else {
        return Err(procedure_not_found(procedure_id));
    };

    Ok(ProcedureShowReport {
        schema: PROCEDURE_SHOW_REPORT_SCHEMA_V1.to_owned(),
        procedure: record.procedure.clone(),
        steps: if options.include_steps {
            record.steps.clone()
        } else {
            Vec::new()
        },
        verification: if options.include_verification {
            record.verification.clone()
        } else {
            None
        },
        history: record.history.clone(),
    })
}

// ============================================================================
// List Operation
// ============================================================================

/// Options for listing procedures.
#[derive(Clone, Debug, Default)]
pub struct ProcedureListOptions {
    pub workspace: PathBuf,
    pub status_filter: Option<String>,
    pub limit: u32,
    pub include_steps: bool,
}

/// Report from listing procedures.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureListReport {
    pub schema: String,
    pub procedures: Vec<ProcedureListItem>,
    pub total_count: u32,
    pub filtered_count: u32,
}

/// Summary item in procedure list.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureListItem {
    pub procedure_id: String,
    pub title: String,
    pub status: String,
    pub step_count: u32,
    pub created_at: String,
}

impl ProcedureListReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

fn parse_procedure_list_status_filter(
    raw: Option<&str>,
) -> Result<Option<ProcedureMaturity>, DomainError> {
    raw.map(|status| {
        ProcedureMaturity::from_str(status).map_err(|_| DomainError::Usage {
            message: format!("invalid procedure status filter {status:?}."),
            repair: Some(
                "Use --status candidate/provisional, verified/validated, mature, or retired."
                    .to_owned(),
            ),
        })
    })
    .transpose()
}

fn procedure_status_matches_maturity(status: &str, maturity: ProcedureMaturity) -> bool {
    ProcedureMaturity::from_str(status).is_ok_and(|candidate| candidate == maturity)
}

/// List procedures with optional filters.
pub fn list_procedures(options: &ProcedureListOptions) -> Result<ProcedureListReport, DomainError> {
    let status_filter = parse_procedure_list_status_filter(options.status_filter.as_deref())?;
    let records = load_procedure_records(
        &options.workspace,
        status_filter.map(ProcedureMaturity::as_str),
        list_limit(options.limit),
    )?;
    list_procedures_from_records(options, &records)
}

/// List procedures from explicit records.
pub fn list_procedures_from_records(
    options: &ProcedureListOptions,
    records: &[ProcedureRecord],
) -> Result<ProcedureListReport, DomainError> {
    let mut all_procedures: Vec<_> = records.iter().map(ProcedureRecord::list_item).collect();
    all_procedures.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.procedure_id.cmp(&right.procedure_id))
    });

    let total_count = usize_to_u32_saturating(all_procedures.len());
    let status_filter = parse_procedure_list_status_filter(options.status_filter.as_deref())?;
    let mut filtered: Vec<_> = if let Some(status_filter) = status_filter {
        all_procedures
            .into_iter()
            .filter(|procedure| procedure_status_matches_maturity(&procedure.status, status_filter))
            .collect()
    } else {
        all_procedures
    };
    let filtered_count = usize_to_u32_saturating(filtered.len());
    filtered.truncate(u32_to_usize_saturating(options.limit));

    Ok(ProcedureListReport {
        schema: PROCEDURE_LIST_REPORT_SCHEMA_V1.to_owned(),
        total_count,
        filtered_count,
        procedures: filtered,
    })
}

// ============================================================================
// Export Operation
// ============================================================================

/// Options for exporting a procedure.
#[derive(Clone, Debug, Default)]
pub struct ProcedureExportOptions {
    pub workspace: PathBuf,
    pub procedure_id: String,
    pub format: String,
    pub output_path: Option<PathBuf>,
}

/// Report from exporting a procedure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureExportReport {
    pub schema: String,
    pub export_id: String,
    pub procedure_id: String,
    pub format: String,
    pub artifact_kind: String,
    pub output_path: Option<String>,
    pub content: String,
    pub content_length: usize,
    pub content_hash: String,
    pub includes_evidence: bool,
    pub redaction_status: String,
    pub install_mode: Option<String>,
    pub warnings: Vec<String>,
    pub exported_at: String,
}

impl ProcedureExportReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

/// Export a procedure as Markdown, playbook YAML, or a render-only skill capsule.
pub fn export_procedure(
    options: &ProcedureExportOptions,
) -> Result<ProcedureExportReport, DomainError> {
    let records = load_procedure_records(&options.workspace, None, u32::MAX)?;
    export_procedure_from_records(options, &records)
}

/// Export a procedure supplied by explicit records.
pub fn export_procedure_from_records(
    options: &ProcedureExportOptions,
    records: &[ProcedureRecord],
) -> Result<ProcedureExportReport, DomainError> {
    let format =
        ProcedureExportFormat::from_str(&options.format).map_err(|error| DomainError::Usage {
            message: error.to_string(),
            repair: Some(
                "Use --export-format markdown, --export-format playbook, or --export-format skill-capsule."
                    .to_owned(),
            ),
        })?;
    let exported_at = Utc::now().to_rfc3339();
    let export_id = format!("exp_{}", generate_id());

    let snapshot = procedure_export_snapshot(&options.procedure_id, &exported_at, records)?;
    let (public_snapshot, redacted) = public_procedure_export_snapshot(&snapshot);
    let redaction_status = procedure_export_redaction_status(redacted);
    let content = render_export_content(
        &public_snapshot,
        format,
        &export_id,
        &exported_at,
        redaction_status,
    )?;
    let content_hash = format!("blake3:{}", blake3::hash(content.as_bytes()).to_hex());
    let warnings = export_warnings(format);
    let output_path = options
        .output_path
        .as_ref()
        .map(|path| path.display().to_string());

    if let Some(path) = &options.output_path {
        write_export_file(path, &content)?;
    }

    let content_length = content.len();

    Ok(ProcedureExportReport {
        schema: PROCEDURE_EXPORT_REPORT_SCHEMA_V1.to_owned(),
        export_id,
        procedure_id: public_snapshot.procedure.procedure_id,
        format: format.as_str().to_owned(),
        artifact_kind: artifact_kind(format).to_owned(),
        output_path,
        content,
        content_length,
        content_hash,
        includes_evidence: snapshot.includes_evidence(),
        redaction_status: redaction_status.to_owned(),
        install_mode: install_mode(format),
        warnings,
        exported_at,
    })
}

#[derive(Clone, Debug)]
struct ProcedureExportSnapshot {
    procedure: ProcedureDetail,
    steps: Vec<ProcedureStepDetail>,
}

impl ProcedureExportSnapshot {
    fn includes_evidence(&self) -> bool {
        !self.procedure.source_run_ids.is_empty() || !self.procedure.evidence_ids.is_empty()
    }
}

fn procedure_export_snapshot(
    procedure_id: &str,
    exported_at: &str,
    records: &[ProcedureRecord],
) -> Result<ProcedureExportSnapshot, DomainError> {
    let report = show_procedure_from_records(
        &ProcedureShowOptions {
            procedure_id: procedure_id.to_owned(),
            include_steps: true,
            include_verification: false,
            ..Default::default()
        },
        records,
    )?;

    let mut procedure = report.procedure;
    procedure.updated_at = exported_at.to_owned();

    Ok(ProcedureExportSnapshot {
        procedure,
        steps: report.steps,
    })
}

fn render_export_content(
    snapshot: &ProcedureExportSnapshot,
    format: ProcedureExportFormat,
    export_id: &str,
    exported_at: &str,
    redaction_status: &str,
) -> Result<String, DomainError> {
    Ok(match format {
        ProcedureExportFormat::Json => render_procedure_export_manifest(
            snapshot,
            export_id,
            exported_at,
            ProcedureExportFormat::Json,
            redaction_status,
        )?,
        ProcedureExportFormat::Markdown => {
            render_procedure_markdown(snapshot, exported_at, redaction_status)
        }
        ProcedureExportFormat::Playbook => {
            render_procedure_playbook(snapshot, exported_at, redaction_status)
        }
        ProcedureExportFormat::SkillCapsule => {
            render_skill_capsule(snapshot, export_id, exported_at, redaction_status)
        }
    })
}

fn render_procedure_markdown(
    snapshot: &ProcedureExportSnapshot,
    exported_at: &str,
    redaction_status: &str,
) -> String {
    let procedure = &snapshot.procedure;
    let mut out = String::with_capacity(1024);
    out.push_str(&format!(
        "# {}\n\n",
        markdown::escape_heading(&procedure.title)
    ));
    out.push_str(&format!(
        "{}\n\n",
        markdown::escape_text(&procedure.summary)
    ));
    out.push_str("## Procedure\n\n");
    out.push_str(&format!(
        "- ID: {}\n",
        markdown::inline_code(&procedure.procedure_id)
    ));
    out.push_str(&format!(
        "- Status: {}\n",
        markdown::inline_code(&procedure.status)
    ));
    out.push_str(&format!(
        "- Generated: {}\n",
        markdown::inline_code(exported_at)
    ));
    out.push_str(&format!(
        "- Redaction: {}\n\n",
        markdown::inline_code(redaction_status)
    ));

    out.push_str("## Steps\n\n");
    for step in &snapshot.steps {
        out.push_str(&format!(
            "{}. **{}**\n",
            step.sequence,
            markdown::escape_text(&step.title)
        ));
        out.push_str(&format!(
            "   {}\n",
            markdown::escape_text(&step.instruction)
        ));
        if let Some(command) = &step.command_hint {
            out.push_str(&format!("   Command: {}\n", markdown::inline_code(command)));
        }
        out.push_str(&format!(
            "   Required: {}\n\n",
            markdown::inline_code(&step.required.to_string())
        ));
    }

    push_markdown_provenance(&mut out, procedure);
    out
}

fn render_procedure_playbook(
    snapshot: &ProcedureExportSnapshot,
    exported_at: &str,
    redaction_status: &str,
) -> String {
    let procedure = &snapshot.procedure;
    let mut out = String::with_capacity(1024);
    out.push_str("schema: \"ee.procedure.playbook.v1\"\n");
    out.push_str(&format!(
        "procedure_id: {}\n",
        yaml_string(&procedure.procedure_id)
    ));
    out.push_str(&format!("title: {}\n", yaml_string(&procedure.title)));
    out.push_str(&format!("summary: {}\n", yaml_string(&procedure.summary)));
    out.push_str(&format!("status: {}\n", yaml_string(&procedure.status)));
    out.push_str(&format!("generated_at: {}\n", yaml_string(exported_at)));
    out.push_str(&format!(
        "redaction_status: {}\n",
        yaml_string(redaction_status)
    ));
    out.push_str("steps:\n");
    for step in &snapshot.steps {
        out.push_str(&format!("  - sequence: {}\n", step.sequence));
        out.push_str(&format!("    step_id: {}\n", yaml_string(&step.step_id)));
        out.push_str(&format!("    title: {}\n", yaml_string(&step.title)));
        out.push_str(&format!(
            "    instruction: {}\n",
            yaml_string(&step.instruction)
        ));
        match &step.command_hint {
            Some(command) => out.push_str(&format!("    command_hint: {}\n", yaml_string(command))),
            None => out.push_str("    command_hint: null\n"),
        }
        out.push_str(&format!("    required: {}\n", step.required));
    }
    push_yaml_array(&mut out, "source_run_ids", &procedure.source_run_ids);
    push_yaml_array(&mut out, "evidence_ids", &procedure.evidence_ids);
    out
}

fn render_skill_capsule(
    snapshot: &ProcedureExportSnapshot,
    export_id: &str,
    exported_at: &str,
    redaction_status: &str,
) -> String {
    let procedure = &snapshot.procedure;
    let capsule_id = format!("capsule_{}", generate_id());
    let capsule_name = format!("procedure-{}", slugify_identifier(&procedure.procedure_id));
    let mut body = String::with_capacity(1536);
    body.push_str("---\n");
    body.push_str(&format!("name: {}\n", yaml_string(&capsule_name)));
    body.push_str(&format!(
        "description: {}\n",
        yaml_string(&format!(
            "Render-only procedure capsule for {}",
            markdown::escape_text(&procedure.title)
        ))
    ));
    body.push_str(&format!("schema: \"{}\"\n", SKILL_CAPSULE_SCHEMA_V1));
    body.push_str(&format!("capsule_id: {}\n", yaml_string(&capsule_id)));
    body.push_str(&format!(
        "procedure_id: {}\n",
        yaml_string(&procedure.procedure_id)
    ));
    body.push_str(&format!("source_export_id: {}\n", yaml_string(export_id)));
    body.push_str(&format!(
        "install_mode: {}\n",
        yaml_string(SkillCapsuleInstallMode::RenderOnly.as_str())
    ));
    body.push_str("---\n\n");
    body.push_str(&format!(
        "# {}\n\n",
        markdown::escape_heading(&procedure.title)
    ));
    body.push_str(&format!(
        "{}\n\n",
        markdown::escape_text(&procedure.summary)
    ));
    body.push_str("## Safety\n\n");
    body.push_str("- This capsule is render-only and is not installed automatically.\n");
    body.push_str(
        "- Review the procedure and evidence before copying it into a skill directory.\n",
    );
    body.push_str(&format!(
        "- Redaction: {}\n",
        markdown::inline_code(redaction_status)
    ));
    body.push_str(&format!("- Generated: `{exported_at}`\n\n"));
    body.push_str("## Procedure Steps\n\n");
    for step in &snapshot.steps {
        body.push_str(&format!(
            "{}. **{}**\n",
            step.sequence,
            markdown::escape_text(&step.title)
        ));
        body.push_str(&format!(
            "   {}\n",
            markdown::escape_text(&step.instruction)
        ));
        if let Some(command) = &step.command_hint {
            body.push_str(&format!("   Command: {}\n", markdown::inline_code(command)));
        }
        body.push('\n');
    }
    push_markdown_provenance(&mut body, procedure);
    body
}

fn render_procedure_export_manifest(
    snapshot: &ProcedureExportSnapshot,
    export_id: &str,
    exported_at: &str,
    format: ProcedureExportFormat,
    redaction_status: &str,
) -> Result<String, DomainError> {
    let value = json!({
        "schema": "ee.procedure.export_artifact.v1",
        "exportId": export_id,
        "procedureId": snapshot.procedure.procedure_id,
        "format": format.as_str(),
        "generatedAt": exported_at,
        "includesEvidence": snapshot.includes_evidence(),
        "redactionStatus": redaction_status,
        "procedure": snapshot.procedure,
        "steps": snapshot.steps,
    });
    serde_json::to_string_pretty(&value).map_err(|error| DomainError::Usage {
        message: format!("failed to render procedure export manifest: {error}"),
        repair: Some("retry the export or choose --export-format markdown".to_owned()),
    })
}

fn procedure_export_redaction_status(redacted: bool) -> &'static str {
    if redacted { "standard" } else { "not_required" }
}

fn public_procedure_export_snapshot(
    snapshot: &ProcedureExportSnapshot,
) -> (ProcedureExportSnapshot, bool) {
    let mut public = snapshot.clone();
    let mut redacted = false;
    // Persisted and explicitly supplied procedures are not guaranteed to have
    // passed ingestion redaction. Sanitize the shared projection before any
    // renderer, hash, or output file observes it, retaining nonsecret guidance.
    // Identifiers and timestamps are strings on the explicit-record API, so
    // they need the same scan; valid native values remain byte-identical.
    redact_procedure_export_text(&mut public.procedure.procedure_id, &mut redacted);
    redact_procedure_export_text(&mut public.procedure.title, &mut redacted);
    redact_procedure_export_text(&mut public.procedure.summary, &mut redacted);
    redact_procedure_export_text(&mut public.procedure.status, &mut redacted);
    redact_procedure_export_text(&mut public.procedure.created_at, &mut redacted);
    redact_procedure_export_text(&mut public.procedure.updated_at, &mut redacted);
    if let Some(verified_at) = &mut public.procedure.verified_at {
        redact_procedure_export_text(verified_at, &mut redacted);
    }
    for step in &mut public.steps {
        redact_procedure_export_text(&mut step.step_id, &mut redacted);
        redact_procedure_export_text(&mut step.title, &mut redacted);
        redact_procedure_export_text(&mut step.instruction, &mut redacted);
        if let Some(command) = &mut step.command_hint {
            redact_procedure_export_text(command, &mut redacted);
        }
    }
    public.procedure.source_run_ids =
        redact_procedure_public_source_refs(&public.procedure.source_run_ids, &mut redacted);
    public.procedure.evidence_ids =
        redact_procedure_public_source_refs(&public.procedure.evidence_ids, &mut redacted);
    (public, redacted)
}

fn redact_procedure_export_text(value: &mut String, redacted: &mut bool) {
    let report = crate::policy::redact_git_capture_text(value);
    if report.redacted {
        *redacted = true;
        *value = report.content;
    }
}

fn redact_procedure_public_source_refs(values: &[String], redacted: &mut bool) -> Vec<String> {
    values
        .iter()
        .map(|value| {
            let replacement = redact_procedure_public_source_ref(value);
            if replacement != *value {
                *redacted = true;
            }
            replacement
        })
        .collect()
}

fn redact_procedure_public_source_ref(value: &str) -> String {
    let secret_redacted = crate::policy::redact_git_capture_text(value).content;
    redact_procedure_public_path_like_segments(&secret_redacted)
}

fn redact_procedure_public_path_like_segments(value: &str) -> String {
    // bd-redactor-prefix-divergence-lsy52: one of twenty hand-copied
    // prefix lists, replaced by the shared start predicate, which also
    // recognises Windows drive paths and UNC shares this walker could not
    // reach (it scanned only for '/'). The boundary stays local.
    crate::util::redact_path_like_segments(value, procedure_public_source_path_boundary)
}

fn procedure_public_source_path_boundary(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '?' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';')
}

fn push_markdown_provenance(out: &mut String, procedure: &ProcedureDetail) {
    out.push_str("## Provenance\n\n");
    out.push_str("Source runs:\n");
    for run_id in &procedure.source_run_ids {
        out.push_str(&format!("- {}\n", markdown::inline_code(run_id)));
    }
    out.push_str("\nEvidence IDs:\n");
    for evidence_id in &procedure.evidence_ids {
        out.push_str(&format!("- {}\n", markdown::inline_code(evidence_id)));
    }
    out.push('\n');
}

fn push_yaml_array(out: &mut String, name: &str, values: &[String]) {
    out.push_str(&format!("{name}:\n"));
    if values.is_empty() {
        out.push_str("  []\n");
    } else {
        for value in values {
            out.push_str(&format!("  - {}\n", yaml_string(value)));
        }
    }
}

fn yaml_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

fn slugify_identifier(input: &str) -> String {
    let mut slug = String::with_capacity(input.len());
    let mut previous_dash = false;
    for ch in input.chars() {
        let next = if ch.is_ascii_alphanumeric() {
            previous_dash = false;
            Some(ch.to_ascii_lowercase())
        } else if !previous_dash {
            previous_dash = true;
            Some('-')
        } else {
            None
        };
        if let Some(ch) = next {
            slug.push(ch);
        }
    }
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "procedure".to_owned()
    } else {
        slug.to_owned()
    }
}

fn artifact_kind(format: ProcedureExportFormat) -> &'static str {
    match format {
        ProcedureExportFormat::Json => "procedure_export_manifest",
        ProcedureExportFormat::Markdown => "procedure_markdown",
        ProcedureExportFormat::Playbook => "procedure_playbook",
        ProcedureExportFormat::SkillCapsule => "skill_capsule",
    }
}

fn install_mode(format: ProcedureExportFormat) -> Option<String> {
    match format {
        ProcedureExportFormat::SkillCapsule => {
            Some(SkillCapsuleInstallMode::RenderOnly.as_str().to_owned())
        }
        ProcedureExportFormat::Json
        | ProcedureExportFormat::Markdown
        | ProcedureExportFormat::Playbook => None,
    }
}

fn export_warnings(format: ProcedureExportFormat) -> Vec<String> {
    match format {
        ProcedureExportFormat::SkillCapsule => vec![
            "skill capsule is render-only; no files are installed".to_owned(),
            "manual review is required before copying into a skill directory".to_owned(),
        ],
        ProcedureExportFormat::Json
        | ProcedureExportFormat::Markdown
        | ProcedureExportFormat::Playbook => Vec::new(),
    }
}

fn write_export_file(path: &Path, content: &str) -> Result<(), DomainError> {
    ensure_no_procedure_path_symlink_components(path, "write procedure export").map_err(
        |error| DomainError::Storage {
            message: format!(
                "failed to create procedure export at {}: {error}",
                path.display()
            ),
            repair: Some("choose a real output path without symlinked components".to_owned()),
        },
    )?;
    ensure_procedure_export_path_is_regular_or_missing(path)?;
    if path.exists() {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "refusing to overwrite existing procedure export: {}",
                path.display()
            ),
            repair: Some("choose a new --output path".to_owned()),
        });
    }
    let temp_path = procedure_export_temp_path(path)?;
    ensure_no_procedure_path_symlink_components(&temp_path, "write procedure export temp")
        .map_err(|error| DomainError::Storage {
            message: format!(
                "failed to create procedure export temp file at {}: {error}",
                temp_path.display()
            ),
            repair: Some("choose a real output path without symlinked components".to_owned()),
        })?;
    ensure_procedure_export_temp_path_absent(&temp_path)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| DomainError::Storage {
            message: format!(
                "failed to create procedure export temp file at {}: {error}",
                temp_path.display()
            ),
            repair: Some("choose a writable output path whose parent exists".to_owned()),
        })?;
    file.write_all(content.as_bytes())
        .map_err(|error| DomainError::Storage {
            message: format!(
                "failed to write procedure export temp file at {}: {error}",
                temp_path.display()
            ),
            repair: Some("retry with a writable output path".to_owned()),
        })?;
    file.sync_all().map_err(|error| DomainError::Storage {
        message: format!(
            "failed to sync procedure export temp file at {}: {error}",
            temp_path.display()
        ),
        repair: Some("retry with a writable output path".to_owned()),
    })?;
    drop(file);

    publish_procedure_export_temp_file(&temp_path, path)
}

fn publish_procedure_export_temp_file(temp_path: &Path, path: &Path) -> Result<(), DomainError> {
    ensure_no_procedure_path_symlink_components(path, "publish procedure export").map_err(
        |error| DomainError::Storage {
            message: format!(
                "failed to publish procedure export at {}: {error}",
                path.display()
            ),
            repair: Some("choose a real output path without symlinked components".to_owned()),
        },
    )?;
    ensure_procedure_export_path_is_regular_or_missing(path)?;
    ensure_procedure_export_created_temp_path_is_regular(temp_path)?;
    std::fs::rename(temp_path, path).map_err(|error| DomainError::Storage {
        message: format!(
            "failed to publish procedure export temp file {} to {}: {error}",
            temp_path.display(),
            path.display()
        ),
        repair: Some("retry with a writable output path".to_owned()),
    })
}

fn ensure_procedure_export_path_is_regular_or_missing(path: &Path) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(DomainError::PolicyDenied {
            message: format!(
                "procedure export path '{}' is not a regular file",
                path.display()
            ),
            repair: Some(
                "choose a new --output path that does not already name a directory or special file"
                    .to_owned(),
            ),
        }),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "failed to inspect procedure export path '{}': {error}",
                path.display()
            ),
            repair: Some("choose a readable parent directory for --output".to_owned()),
        }),
    }
}

fn ensure_procedure_export_temp_path_absent(path: &Path) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(DomainError::PolicyDenied {
            message: format!(
                "refusing to overwrite existing procedure export temp path: {}",
                path.display()
            ),
            repair: Some("choose a new --output path or remove the stale temp file".to_owned()),
        }),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "failed to inspect procedure export temp path '{}': {error}",
                path.display()
            ),
            repair: Some("choose a readable parent directory for --output".to_owned()),
        }),
    }
}

fn ensure_procedure_export_created_temp_path_is_regular(path: &Path) -> Result<(), DomainError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(DomainError::PolicyDenied {
            message: format!(
                "procedure export temp path '{}' is not a regular file",
                path.display()
            ),
            repair: Some("remove the stale procedure export temp path and retry".to_owned()),
        }),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "failed to inspect procedure export temp path '{}' before publish: {error}",
                path.display()
            ),
            repair: Some("choose a readable parent directory for --output".to_owned()),
        }),
    }
}

fn procedure_export_temp_path(path: &Path) -> Result<PathBuf, DomainError> {
    let Some(file_name) = path.file_name() else {
        return Err(DomainError::Usage {
            message: "procedure export output path has no file name".to_owned(),
            repair: Some("choose a file path for --output".to_owned()),
        });
    };
    let mut temp_name = file_name.to_os_string();
    temp_name.push(".tmp");
    Ok(path.with_file_name(temp_name))
}

// ============================================================================
// Promote Operation (EE-414)
// ============================================================================

/// Options for promoting a procedure through the dry-run curation path.
#[derive(Clone, Debug, Default)]
pub struct ProcedurePromoteOptions {
    pub workspace: PathBuf,
    pub procedure_id: String,
    pub to_maturity: Option<String>,
    pub dry_run: bool,
    pub actor: Option<String>,
    pub reason: Option<String>,
}

/// Report from a procedure promotion dry-run.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedurePromoteReport {
    pub schema: String,
    pub promotion_id: String,
    pub procedure_id: String,
    pub dry_run: bool,
    pub status: String,
    pub from_status: String,
    pub to_status: String,
    pub curation: ProcedurePromotionCurationPlan,
    pub audit: ProcedurePromotionAuditPlan,
    pub verification: ProcedurePromotionVerificationSummary,
    pub planned_effects: Vec<ProcedurePromotionEffect>,
    pub warnings: Vec<String>,
    pub next_actions: Vec<String>,
    pub generated_at: String,
}

/// Curation candidate that would be staged for a real procedure promotion.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedurePromotionCurationPlan {
    pub schema: String,
    pub candidate_id: String,
    pub candidate_type: String,
    pub target_type: String,
    pub target_id: String,
    pub target_title: String,
    pub source_type: String,
    pub source_id: Option<String>,
    pub reason: String,
    pub confidence: f64,
    pub evidence_ids: Vec<String>,
    pub status: String,
    pub would_persist: bool,
    pub applied: bool,
}

/// Audit record that would be written for a real procedure promotion.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedurePromotionAuditPlan {
    pub schema: String,
    pub operation_id: String,
    pub action: String,
    pub effect_class: String,
    pub outcome: String,
    pub dry_run: bool,
    pub actor: String,
    pub target_type: String,
    pub target_id: String,
    pub changed_surfaces: Vec<String>,
    pub transaction_status: String,
    pub would_record: bool,
    pub recorded: bool,
}

/// Verification summary used to decide whether promotion can proceed.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedurePromotionVerificationSummary {
    pub verification_id: String,
    pub status: String,
    pub overall_result: String,
    pub pass_count: u32,
    pub fail_count: u32,
    pub skip_count: u32,
    pub confidence: f64,
    pub evidence_checked: Vec<String>,
}

/// Planned durable effect for a non-dry-run promotion.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedurePromotionEffect {
    pub surface: String,
    pub operation: String,
    pub target_id: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub would_write: bool,
    pub applied: bool,
}

impl ProcedurePromoteReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

/// Build a dry-run promotion plan for a procedure.
pub fn promote_procedure(
    options: &ProcedurePromoteOptions,
) -> Result<ProcedurePromoteReport, DomainError> {
    let procedure_id = options.procedure_id.trim();
    if procedure_id.is_empty() {
        return Err(DomainError::Usage {
            message: "procedure id is required for promotion".to_owned(),
            repair: Some("ee procedure promote --help".to_owned()),
        });
    }
    let target_maturity = parse_target_maturity(options.to_maturity.as_deref())?;
    if !options.dry_run {
        return promote_persisted_procedure(options, procedure_id, target_maturity);
    }

    let generated_at = Utc::now().to_rfc3339();
    let show = show_procedure(&ProcedureShowOptions {
        workspace: options.workspace.clone(),
        procedure_id: procedure_id.to_owned(),
        include_steps: true,
        include_verification: true,
    })?;
    let verification = verify_procedure_for_promotion(
        &options.workspace,
        procedure_id,
        &show.procedure.evidence_ids,
    )?;

    let from_status = show.procedure.status.clone();
    let to_status = target_maturity.as_str().to_owned();
    let promotion_id = format!("pprom_{}", generate_id());
    let candidate_id = format!("curate_{}", generate_id());
    let operation_id = format!("audit_{}", generate_id());
    let actor = options
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("agent")
        .to_owned();
    let reason = options
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "Promote procedure {} after dry-run verification passed with {:.1}% confidence.",
                show.procedure.procedure_id,
                verification.confidence * 100.0
            )
        });

    let already_verified = from_status == ProcedureStatus::Verified.as_str();
    let evidence_count = procedure_verification_evidence_uris(&show.procedure.evidence_ids).len();
    let evidence_threshold = promotion_evidence_threshold(target_maturity);
    let insufficient_evidence = evidence_count < evidence_threshold;
    let verification_failed = !promotion_verification_passed(&verification, evidence_count);
    let blocked = insufficient_evidence || verification_failed;
    let status = if blocked {
        "blocked"
    } else if already_verified {
        "already_verified_dry_run"
    } else {
        "dry_run"
    }
    .to_owned();

    let curation_status = if blocked {
        "blocked"
    } else if already_verified {
        "idempotent"
    } else {
        "pending_review"
    }
    .to_owned();

    let audit_outcome = if blocked { "failure" } else { "dry_run" }.to_owned();
    let verification_summary = ProcedurePromotionVerificationSummary {
        verification_id: verification.verification_id,
        status: verification.status,
        overall_result: verification.overall_result,
        pass_count: verification.pass_count,
        fail_count: verification.fail_count,
        skip_count: verification.skip_count,
        confidence: verification.confidence,
        evidence_checked: verification
            .sources_checked
            .iter()
            .map(|source| source.source_id.clone())
            .collect(),
    };

    let curation = ProcedurePromotionCurationPlan {
        schema: PROCEDURE_PROMOTION_CURATION_SCHEMA_V1.to_owned(),
        candidate_id: candidate_id.clone(),
        candidate_type: "promote".to_owned(),
        target_type: "procedure".to_owned(),
        target_id: show.procedure.procedure_id.clone(),
        target_title: show.procedure.title,
        source_type: "human_request".to_owned(),
        source_id: Some(procedure_id.to_owned()),
        reason,
        confidence: verification_summary.confidence,
        evidence_ids: show.procedure.evidence_ids,
        status: curation_status,
        would_persist: false,
        applied: false,
    };

    let audit = ProcedurePromotionAuditPlan {
        schema: PROCEDURE_PROMOTION_AUDIT_SCHEMA_V1.to_owned(),
        operation_id: operation_id.clone(),
        action: "procedure.promote".to_owned(),
        effect_class: "durable_memory_write".to_owned(),
        outcome: audit_outcome,
        dry_run: true,
        actor,
        target_type: "procedure".to_owned(),
        target_id: procedure_id.to_owned(),
        changed_surfaces: vec![
            "procedures".to_owned(),
            "curation_candidates".to_owned(),
            "audit_log".to_owned(),
        ],
        transaction_status: "not_started".to_owned(),
        would_record: false,
        recorded: false,
    };

    let planned_effects = vec![
        ProcedurePromotionEffect {
            surface: "procedures".to_owned(),
            operation: "update_status".to_owned(),
            target_id: procedure_id.to_owned(),
            before: Some(from_status.clone()),
            after: Some(to_status.clone()),
            would_write: !blocked && !already_verified,
            applied: false,
        },
        ProcedurePromotionEffect {
            surface: "curation_candidates".to_owned(),
            operation: "insert".to_owned(),
            target_id: candidate_id,
            before: None,
            after: Some("pending_review".to_owned()),
            would_write: !blocked && !already_verified,
            applied: false,
        },
        ProcedurePromotionEffect {
            surface: "audit_log".to_owned(),
            operation: "insert".to_owned(),
            target_id: operation_id,
            before: None,
            after: Some("procedure.promote".to_owned()),
            would_write: !blocked,
            applied: false,
        },
    ];

    let mut warnings = vec![
        "dry-run only: no procedure status, curation candidate, or audit row was persisted"
            .to_owned(),
    ];
    if verification_failed {
        warnings.push(
            "promotion is blocked until every evidence source and reported step passes".to_owned(),
        );
    }
    if insufficient_evidence {
        warnings.push(format!(
            "promotion to {} requires at least {evidence_threshold} distinct evidence source(s); found {evidence_count}",
            target_maturity.as_str()
        ));
    }
    if already_verified {
        warnings.push("procedure is already verified; promotion would be idempotent".to_owned());
    }

    let next_actions = if blocked {
        vec![
            format!("ee procedure verify {procedure_id} --json"),
            format!("ee procedure show {procedure_id} --include-verification --json"),
        ]
    } else {
        vec![
            "Review the planned curation candidate before enabling durable promotion".to_owned(),
            "ee audit timeline --json".to_owned(),
        ]
    };

    Ok(ProcedurePromoteReport {
        schema: PROCEDURE_PROMOTE_REPORT_SCHEMA_V1.to_owned(),
        promotion_id,
        procedure_id: procedure_id.to_owned(),
        dry_run: true,
        status,
        from_status,
        to_status,
        curation,
        audit,
        verification: verification_summary,
        planned_effects,
        warnings,
        next_actions,
        generated_at,
    })
}

/// A partial or contradictory report cannot authorize a maturity transition.
/// Source-count thresholds describe distinct passing evidence, not declarations
/// or a passing summary that conceals failed or unexecuted steps.
fn promotion_verification_passed(
    verification: &ProcedureVerifyReport,
    expected_sources: usize,
) -> bool {
    expected_sources > 0
        && verification.status == ProcedureVerificationStatus::Passed.as_str()
        && verification.overall_result == "passed"
        && verification.fail_count == 0
        && verification.skip_count == 0
        && u32_to_usize_saturating(verification.pass_count) == expected_sources
        && verification.sources_checked.len() == expected_sources
        && verification.sources_checked.iter().all(|source| {
            source.result == "passed"
                && source
                    .step_results
                    .iter()
                    .all(|step| step.result == "passed")
        })
}

fn verify_procedure_for_promotion(
    workspace: &Path,
    procedure_id: &str,
    evidence_ids: &[String],
) -> Result<ProcedureVerifyReport, DomainError> {
    let options = ProcedureVerifyOptions {
        workspace: workspace.to_path_buf(),
        procedure_id: procedure_id.to_owned(),
        source_kind: Some("mixed".to_owned()),
        source_ids: Vec::new(),
        dry_run: true,
        allow_failure: true,
    };
    let source_results = procedure_verification_evidence_uris(evidence_ids)
        .iter()
        .map(|source_id| {
            let source_id = source_id.trim();
            let source_kind = promotion_evidence_source_kind(workspace, source_id);
            // A database identity is authority, not a filesystem search hint.
            // Never let a same-named fixture replace absent, denied or foreign
            // persisted evidence during promotion.
            match &source_kind {
                VerificationSourceKind::ClaimEvidence => {
                    inspect_persisted_claim_evidence(&options, source_id).unwrap_or_else(|| {
                        verification_source_result(
                            source_id,
                            "claim_evidence",
                            "failed",
                            Some(
                                "named claim evidence was not found in persisted evidence spans"
                                    .to_owned(),
                            ),
                            Vec::new(),
                        )
                    })
                }
                VerificationSourceKind::RecorderRun => {
                    inspect_persisted_recorder_run(&options, source_id).unwrap_or_else(|| {
                        verification_source_result(
                            source_id,
                            "recorder_run",
                            "failed",
                            Some(
                                "named recorder run was not found in persisted recorder runs"
                                    .to_owned(),
                            ),
                            Vec::new(),
                        )
                    })
                }
                _ => inspect_named_verification_source(&options, &source_kind, source_id),
            }
        })
        .collect::<Vec<_>>();
    build_verification_report(&options, "mixed".to_owned(), source_results)
}

fn persisted_promotion_source_kind(source_id: &str) -> Option<VerificationSourceKind> {
    let lookup_source_id = source_id
        .trim()
        .strip_prefix("evidence://")
        .unwrap_or_else(|| source_id.trim());
    // Bare ev_/run_ tokens, including their evidence:// form in the durable
    // ledger, name database rows even when the row is missing. An explicit
    // path or filename (./run_..., run_....json) keeps filesystem semantics.
    if lookup_source_id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        if lookup_source_id.starts_with("ev_") {
            return Some(VerificationSourceKind::ClaimEvidence);
        }
        if lookup_source_id.starts_with("run_") {
            return Some(VerificationSourceKind::RecorderRun);
        }
    }
    None
}

fn promotion_evidence_source_kind(workspace: &Path, source_id: &str) -> VerificationSourceKind {
    if let Some(kind) = persisted_promotion_source_kind(source_id) {
        return kind;
    }
    let lookup_source_id = source_id
        .trim()
        .strip_prefix("evidence://")
        .unwrap_or_else(|| source_id.trim());
    if verification_source_candidate_paths(workspace, "repro_pack", lookup_source_id)
        .iter()
        .any(|path| {
            procedure_path_is_file(path).ok() == Some(true)
                || procedure_path_is_dir(path).ok() == Some(true)
        })
    {
        VerificationSourceKind::ReproPack
    } else {
        VerificationSourceKind::EvalFixture
    }
}

/// Only authoritative source rows enter the comparison. Reader projections
/// and cached admission verdicts remain derived state, never proof identity.
#[derive(Debug, PartialEq, Eq)]
enum PersistedPromotionEvidence {
    Claim {
        span: Box<crate::db::StoredEvidenceSpan>,
        session: crate::db::StoredSession,
    },
    Recorder(crate::db::StoredRecorderRun),
}

type PersistedPromotionSources = Vec<(String, Option<PersistedPromotionEvidence>)>;

/// The caller owns a source snapshot or the final writer transaction. This
/// helper never opens another connection, probes paths, or runs verification.
fn capture_persisted_promotion_sources(
    store: &ProcedureStore,
    evidence_uris: &[String],
) -> Result<PersistedPromotionSources, DomainError> {
    let mut sources = Vec::new();
    for uri in evidence_uris {
        let Some(kind) = persisted_promotion_source_kind(uri) else {
            continue;
        };
        let source_id = uri
            .trim()
            .strip_prefix("evidence://")
            .unwrap_or_else(|| uri.trim());
        let source = match kind {
            VerificationSourceKind::ClaimEvidence => store
                .connection
                .get_evidence_span_with_session(source_id, Some(&store.workspace_id))
                .map_err(storage_error("failed to inspect procedure claim authority"))?
                .filter(|evidence| {
                    evidence.is_derivation_admitted(&store.workspace_id)
                        && !evidence.span.excerpt.trim().is_empty()
                })
                .and_then(|evidence| {
                    evidence
                        .session
                        .map(|session| PersistedPromotionEvidence::Claim {
                            span: Box::new(evidence.span),
                            session,
                        })
                }),
            VerificationSourceKind::RecorderRun => store
                .connection
                .get_recorder_run(source_id)
                .map_err(storage_error(
                    "failed to inspect procedure recorder authority",
                ))?
                .filter(|run| recorder_run_is_verification_evidence(run, &store.workspace_id))
                .map(PersistedPromotionEvidence::Recorder),
            VerificationSourceKind::EvalFixture | VerificationSourceKind::ReproPack => continue,
        };
        sources.push((uri.clone(), source));
    }
    Ok(sources)
}

fn promote_persisted_procedure(
    options: &ProcedurePromoteOptions,
    procedure_id: &str,
    target_maturity: ProcedureMaturity,
) -> Result<ProcedurePromoteReport, DomainError> {
    promote_persisted_procedure_with_verifier(
        options,
        procedure_id,
        target_maturity,
        verify_procedure_for_promotion,
    )
}

fn promote_persisted_procedure_with_verifier(
    options: &ProcedurePromoteOptions,
    procedure_id: &str,
    target_maturity: ProcedureMaturity,
    verify: impl FnOnce(&Path, &str, &[String]) -> Result<ProcedureVerifyReport, DomainError>,
) -> Result<ProcedurePromoteReport, DomainError> {
    let store = open_writable_procedure_store(
        &options.workspace,
        "procedure promotion requires an initialized ee workspace database",
    )?;
    let stored = store
        .connection
        .get_procedure(&store.workspace_id, procedure_id)
        .map_err(storage_error("failed to load procedure"))?
        .ok_or_else(|| procedure_not_found(procedure_id))?;
    let from_maturity =
        ProcedureMaturity::from_str(&stored.maturity).map_err(|error| DomainError::Storage {
            message: format!("stored procedure has invalid maturity: {error}"),
            repair: Some("repair the procedure row or re-import the candidate".to_owned()),
        })?;
    if from_maturity.is_terminal() || stored.retired_at.is_some() || stored.retire_reason.is_some()
    {
        return Err(DomainError::PolicyDenied {
            message: "cannot promote a retired procedure".to_owned(),
            repair: Some("propose a new procedure with current evidence".to_owned()),
        });
    }
    if !from_maturity.can_promote_to(target_maturity) {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "cannot promote procedure from {} to {}",
                from_maturity.as_str(),
                target_maturity.as_str()
            ),
            repair: Some("choose a forward maturity transition".to_owned()),
        });
    }
    let threshold = promotion_evidence_threshold(target_maturity);
    // Only verifiable evidence (eval fixtures, repro packs, claims, recorder
    // runs) counts toward the promotion threshold; `cass-run://` source-run
    // provenance is lineage, not evidence. See bd-d67os.24.
    let verification_evidence = procedure_verification_evidence_uris(&stored.evidence_uris);
    if verification_evidence.len() < threshold {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "procedure promotion to {} requires at least {threshold} evidence URI(s); found {}",
                target_maturity.as_str(),
                verification_evidence.len()
            ),
            repair: Some(format!(
                "add evidence before running ee procedure promote {procedure_id} --to {}",
                target_maturity.as_str()
            )),
        });
    }
    // Capture persisted authority in one short transaction, then release the
    // writer fence before filesystem verification. No fixture/repro path is
    // inspected in either capture; only pure native-ID recognition is used.
    let persisted_sources = if verification_evidence
        .iter()
        .any(|source| persisted_promotion_source_kind(source).is_some())
    {
        with_procedure_transaction(&store.connection, || {
            capture_persisted_promotion_sources(&store, &verification_evidence)
        })?
    } else {
        Vec::new()
    };
    // Evidence verification may read external artifacts or execute checks. Do
    // not hold the writer fence while it runs; bind its result to the complete
    // procedure and persisted-source snapshots in the eventual transaction.
    let verification_report = verify(&options.workspace, procedure_id, &stored.evidence_uris)?;
    // Durable promotion must apply the SAME evidence gate the dry-run path previews.
    // The evidence-URI count threshold above is necessary but not sufficient: a
    // count-sufficient but unresolvable / failed / skipped evidence set must NOT
    // promote a procedure to a higher maturity or stamp last_validated_at. This
    // shares the dry-run predicate so skipped sources and failed/skipped steps
    // hidden under a passing summary cannot authorize either path.
    // See bd-d67os.24.
    if !promotion_verification_passed(&verification_report, verification_evidence.len()) {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "procedure promotion to {} requires every evidence source and reported step to pass; verification reported {} ({} passed, {} failed, {} skipped)",
                target_maturity.as_str(),
                verification_report.overall_result,
                verification_report.pass_count,
                verification_report.fail_count,
                verification_report.skip_count,
            ),
            repair: Some(format!(
                "resolve evidence sources so verification passes, then run ee procedure promote {procedure_id} --to {}",
                target_maturity.as_str()
            )),
        });
    }

    let generated_at = Utc::now().to_rfc3339();
    let promotion_id = format!("pprom_{}", generate_id());
    let operation_id = generate_audit_id();
    let actor = options
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("agent")
        .to_owned();
    let reason = options
        .reason
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            format!(
                "Promote procedure {procedure_id} from {} to {} with {} evidence URI(s).",
                from_maturity.as_str(),
                target_maturity.as_str(),
                stored.evidence_uris.len()
            )
        });
    let event_id = format!("pevt_{}", generate_id());
    let event = with_procedure_transaction(&store.connection, || {
        let current = store
            .connection
            .get_procedure(&store.workspace_id, procedure_id)
            .map_err(storage_error(
                "failed to recheck procedure before promotion",
            ))?;
        if current.as_ref() != Some(&stored) {
            return Err(procedure_state_changed(procedure_id));
        }
        let current_sources = capture_persisted_promotion_sources(&store, &verification_evidence)?;
        if current_sources != persisted_sources
            || current_sources.iter().any(|(_, source)| source.is_none())
        {
            return Err(procedure_evidence_changed(procedure_id));
        }
        let event = store
            .connection
            .promote_procedure_record_in_txn(PromoteProcedureRecordInput {
                workspace_id: &store.workspace_id,
                procedure_id,
                to_maturity: target_maturity.as_str(),
                event_id: &event_id,
                reason: Some(&reason),
                actor: Some(&actor),
                evidence_uris: &stored.evidence_uris,
            })
            .map_err(storage_error("failed to promote procedure"))?
            .ok_or_else(|| procedure_state_changed(procedure_id))?;
        let audit_details = json!({
            "promotionId": promotion_id,
            "eventId": event.id.clone(),
            "fromMaturity": from_maturity.as_str(),
            "toMaturity": target_maturity.as_str(),
            "evidenceUris": stored.evidence_uris.clone(),
            "reason": reason,
        })
        .to_string();
        store
            .connection
            .insert_audit(
                &operation_id,
                &CreateAuditInput {
                    workspace_id: Some(store.workspace_id.clone()),
                    actor: Some(actor.clone()),
                    action: audit_actions::PROCEDURE_PROMOTE.to_owned(),
                    target_type: Some("procedure".to_owned()),
                    target_id: Some(procedure_id.to_owned()),
                    details: Some(audit_details),
                },
            )
            .map_err(storage_error("failed to audit procedure promotion"))?;
        Ok(event)
    })?;

    let verification = ProcedurePromotionVerificationSummary {
        verification_id: verification_report.verification_id.clone(),
        status: verification_report.status.clone(),
        overall_result: verification_report.overall_result.clone(),
        pass_count: verification_report.pass_count,
        fail_count: verification_report.fail_count,
        skip_count: verification_report.skip_count,
        confidence: verification_report.confidence,
        evidence_checked: verification_report
            .sources_checked
            .iter()
            .map(|source| source.source_id.clone())
            .collect(),
    };
    let curation = ProcedurePromotionCurationPlan {
        schema: PROCEDURE_PROMOTION_CURATION_SCHEMA_V1.to_owned(),
        candidate_id: "not_required".to_owned(),
        candidate_type: "procedure".to_owned(),
        target_type: "procedure".to_owned(),
        target_id: procedure_id.to_owned(),
        target_title: stored.name.clone(),
        source_type: "procedure_store".to_owned(),
        source_id: Some(event.id.clone()),
        reason: "direct procedure maturity promotion".to_owned(),
        confidence: stored.confidence.into(),
        evidence_ids: event.evidence_uris.clone(),
        status: "applied".to_owned(),
        would_persist: true,
        applied: true,
    };
    let audit = ProcedurePromotionAuditPlan {
        schema: PROCEDURE_PROMOTION_AUDIT_SCHEMA_V1.to_owned(),
        operation_id: operation_id.clone(),
        action: audit_actions::PROCEDURE_PROMOTE.to_owned(),
        effect_class: "durable_memory_write".to_owned(),
        outcome: "success".to_owned(),
        dry_run: false,
        actor,
        target_type: "procedure".to_owned(),
        target_id: procedure_id.to_owned(),
        changed_surfaces: vec!["procedures".to_owned(), "procedure_events".to_owned()],
        transaction_status: "committed".to_owned(),
        would_record: true,
        recorded: true,
    };

    Ok(ProcedurePromoteReport {
        schema: PROCEDURE_PROMOTE_REPORT_SCHEMA_V1.to_owned(),
        promotion_id,
        procedure_id: procedure_id.to_owned(),
        dry_run: false,
        status: "promoted".to_owned(),
        from_status: from_maturity.as_str().to_owned(),
        to_status: target_maturity.as_str().to_owned(),
        curation,
        audit,
        verification,
        planned_effects: vec![
            ProcedurePromotionEffect {
                surface: "procedures".to_owned(),
                operation: "update_maturity".to_owned(),
                target_id: procedure_id.to_owned(),
                before: Some(from_maturity.as_str().to_owned()),
                after: Some(target_maturity.as_str().to_owned()),
                would_write: true,
                applied: true,
            },
            ProcedurePromotionEffect {
                surface: "procedure_events".to_owned(),
                operation: "insert".to_owned(),
                target_id: event.id,
                before: None,
                after: Some("promoted".to_owned()),
                would_write: true,
                applied: true,
            },
            ProcedurePromotionEffect {
                surface: "audit_log".to_owned(),
                operation: "insert".to_owned(),
                target_id: operation_id,
                before: None,
                after: Some(audit_actions::PROCEDURE_PROMOTE.to_owned()),
                would_write: true,
                applied: true,
            },
        ],
        warnings: Vec::new(),
        next_actions: vec![format!("ee procedure show {procedure_id} --json")],
        generated_at,
    })
}

fn parse_target_maturity(raw: Option<&str>) -> Result<ProcedureMaturity, DomainError> {
    raw.map(ProcedureMaturity::from_str)
        .transpose()
        .map_err(|error| DomainError::Usage {
            message: error.to_string(),
            repair: Some("Use --to validated, --to mature, or --to retired.".to_owned()),
        })
        .map(|value| value.unwrap_or(ProcedureMaturity::Validated))
}

fn promotion_evidence_threshold(target: ProcedureMaturity) -> usize {
    match target {
        ProcedureMaturity::Provisional => 0,
        ProcedureMaturity::Validated => 1,
        ProcedureMaturity::Mature => 2,
        ProcedureMaturity::Retired => 0,
    }
}

/// Options for retiring a procedure.
#[derive(Clone, Debug, Default)]
pub struct ProcedureRetireOptions {
    pub workspace: PathBuf,
    pub procedure_id: String,
    pub reason: String,
    pub actor: Option<String>,
}

/// Report from retiring a procedure.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureRetireReport {
    pub schema: String,
    pub procedure_id: String,
    pub status: String,
    pub from_maturity: String,
    pub to_maturity: String,
    pub event_id: String,
    pub audit_id: String,
    pub reason: String,
    pub retired_at: String,
}

impl ProcedureRetireReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

/// Retire a procedure with an audited history row.
pub fn retire_procedure(
    options: &ProcedureRetireOptions,
) -> Result<ProcedureRetireReport, DomainError> {
    let procedure_id = options.procedure_id.trim();
    if procedure_id.is_empty() {
        return Err(DomainError::Usage {
            message: "procedure id is required for retirement".to_owned(),
            repair: Some("ee procedure retire --help".to_owned()),
        });
    }
    let reason = options.reason.trim();
    if reason.is_empty() {
        return Err(DomainError::Usage {
            message: "procedure retirement reason is required".to_owned(),
            repair: Some(format!(
                "ee procedure retire {procedure_id} --reason \"superseded\""
            )),
        });
    }
    let store = open_writable_procedure_store(
        &options.workspace,
        "procedure retirement requires an initialized ee workspace database",
    )?;
    let actor = options
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("agent")
        .to_owned();
    let event_id = format!("pevt_{}", generate_id());
    let audit_id = generate_audit_id();
    let event = with_procedure_transaction(&store.connection, || {
        let event = store
            .connection
            .retire_procedure_record_in_txn(
                &store.workspace_id,
                procedure_id,
                &event_id,
                reason,
                Some(&actor),
            )
            .map_err(storage_error("failed to retire procedure"))?
            .ok_or_else(|| procedure_not_found(procedure_id))?;
        let audit_details = json!({
            "eventId": event.id.clone(),
            "fromMaturity": event.from_maturity.clone(),
            "toMaturity": "retired",
            "reason": reason,
        })
        .to_string();
        store
            .connection
            .insert_audit(
                &audit_id,
                &CreateAuditInput {
                    workspace_id: Some(store.workspace_id.clone()),
                    actor: Some(actor),
                    action: audit_actions::PROCEDURE_RETIRE.to_owned(),
                    target_type: Some("procedure".to_owned()),
                    target_id: Some(procedure_id.to_owned()),
                    details: Some(audit_details),
                },
            )
            .map_err(storage_error("failed to audit procedure retirement"))?;
        Ok(event)
    })?;

    Ok(ProcedureRetireReport {
        schema: PROCEDURE_RETIRE_REPORT_SCHEMA_V1.to_owned(),
        procedure_id: procedure_id.to_owned(),
        status: "retired".to_owned(),
        from_maturity: event
            .from_maturity
            .clone()
            .unwrap_or_else(|| ProcedureMaturity::Provisional.as_str().to_owned()),
        to_maturity: "retired".to_owned(),
        event_id: event.id,
        audit_id,
        reason: reason.to_owned(),
        retired_at: event.created_at,
    })
}

// ============================================================================
// Verify Operation (EE-412)
// ============================================================================

/// Schema for procedure verify report.
pub const PROCEDURE_VERIFY_REPORT_SCHEMA_V1: &str = "ee.procedure.verify_report.v1";

/// Verification source type.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VerificationSourceKind {
    /// Verification against eval fixture
    EvalFixture,
    /// Verification against repro pack
    ReproPack,
    /// Verification against claim evidence
    ClaimEvidence,
    /// Verification against recorder run
    RecorderRun,
}

impl VerificationSourceKind {
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::EvalFixture => "eval_fixture",
            Self::ReproPack => "repro_pack",
            Self::ClaimEvidence => "claim_evidence",
            Self::RecorderRun => "recorder_run",
        }
    }
}

impl FromStr for VerificationSourceKind {
    type Err = DomainError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match normalized_procedure_token(value).as_str() {
            "eval_fixture" => Ok(Self::EvalFixture),
            "repro_pack" => Ok(Self::ReproPack),
            "claim_evidence" => Ok(Self::ClaimEvidence),
            "recorder_run" => Ok(Self::RecorderRun),
            other => Err(DomainError::Usage {
                message: format!("unsupported procedure verification source kind '{other}'"),
                repair: Some(
                    "Use one of: eval_fixture, repro_pack, claim_evidence, recorder_run."
                        .to_owned(),
                ),
            }),
        }
    }
}

/// Options for verifying a procedure.
#[derive(Clone, Debug, Default)]
pub struct ProcedureVerifyOptions {
    /// Workspace path.
    pub workspace: PathBuf,
    /// Procedure ID to verify.
    pub procedure_id: String,
    /// Source kind for verification (eval_fixture, repro_pack, claim_evidence, recorder_run).
    pub source_kind: Option<String>,
    /// Specific source IDs to verify against.
    pub source_ids: Vec<String>,
    /// Dry run - validate without recording verification.
    pub dry_run: bool,
    /// Allow verification to fail without error.
    pub allow_failure: bool,
}

/// Report from verifying a procedure.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProcedureVerifyReport {
    pub schema: String,
    pub procedure_id: String,
    pub verification_id: String,
    pub status: String,
    pub source_kind: String,
    pub sources_checked: Vec<VerificationSourceResult>,
    pub pass_count: u32,
    pub fail_count: u32,
    pub skip_count: u32,
    pub overall_result: String,
    pub verified_at: String,
    pub dry_run: bool,
    pub confidence: f64,
    pub next_actions: Vec<String>,
}

/// Result from checking a single verification source.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerificationSourceResult {
    pub source_id: String,
    pub source_kind: String,
    pub result: String,
    pub step_results: Vec<StepVerificationResult>,
    pub message: Option<String>,
}

/// Result from verifying a single step.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StepVerificationResult {
    pub step_id: String,
    pub sequence: u32,
    pub result: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

impl ProcedureVerifyReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut out = String::with_capacity(512);
        if self.dry_run {
            out.push_str("Procedure Verification [DRY RUN]\n");
        } else {
            out.push_str("Procedure Verification\n");
        }
        out.push_str("======================\n\n");
        out.push_str(&format!("Procedure:    {}\n", self.procedure_id));
        out.push_str(&format!("Verification: {}\n", self.verification_id));
        out.push_str(&format!("Source Kind:  {}\n", self.source_kind));
        out.push_str(&format!("Result:       {}\n\n", self.overall_result));

        out.push_str(&format!(
            "Summary: {} passed, {} failed, {} skipped\n",
            self.pass_count, self.fail_count, self.skip_count
        ));
        out.push_str(&format!("Confidence:   {:.1}%\n", self.confidence * 100.0));

        if !self.sources_checked.is_empty() {
            out.push_str("\nSources checked:\n");
            for source in &self.sources_checked {
                out.push_str(&format!(
                    "  - {} ({}): {}\n",
                    source.source_id, source.source_kind, source.result
                ));
            }
        }

        if !self.next_actions.is_empty() {
            out.push_str("\nNext actions:\n");
            for action in &self.next_actions {
                out.push_str(&format!("  - {action}\n"));
            }
        }
        out
    }
}

/// Verify a procedure against eval fixtures, repro packs, or claim evidence.
pub fn verify_procedure(
    options: &ProcedureVerifyOptions,
) -> Result<ProcedureVerifyReport, DomainError> {
    let source_kind = options.source_kind.as_deref().unwrap_or("eval_fixture");
    let source_kind = VerificationSourceKind::from_str(source_kind)?;
    let source_kind_name = source_kind.as_str().to_owned();
    let sources_checked: Vec<_> = options
        .source_ids
        .iter()
        .map(|source_id| inspect_named_verification_source(options, &source_kind, source_id))
        .collect();
    let mut report = build_verification_report(options, source_kind_name, sources_checked)?;
    if report.next_actions.is_empty() {
        report.next_actions.push(
            "Provide explicit verification evidence before trusting or promoting this procedure."
                .to_owned(),
        );
    }
    Ok(report)
}

fn inspect_named_verification_source(
    options: &ProcedureVerifyOptions,
    source_kind: &VerificationSourceKind,
    source_id: &str,
) -> VerificationSourceResult {
    let source_id = source_id.trim();
    if source_id.is_empty() {
        return verification_source_result(
            "",
            source_kind.as_str(),
            "failed",
            Some("verification source id is empty".to_owned()),
            Vec::new(),
        );
    }
    let lookup_source_id = verification_lookup_source_id(source_kind, source_id);

    let file_result = match source_kind {
        VerificationSourceKind::ReproPack => inspect_repro_pack_source(options, lookup_source_id),
        VerificationSourceKind::EvalFixture
        | VerificationSourceKind::ClaimEvidence
        | VerificationSourceKind::RecorderRun => inspect_filesystem_verification_source(
            &options.workspace,
            source_kind.as_str(),
            lookup_source_id,
        ),
    };
    if let Some(result) = file_result {
        return result;
    }

    match source_kind {
        VerificationSourceKind::EvalFixture => verification_source_result(
            source_id,
            source_kind.as_str(),
            "failed",
            Some(
                "named eval fixture was not found in workspace evidence or eval fixtures"
                    .to_owned(),
            ),
            Vec::new(),
        ),
        VerificationSourceKind::ReproPack => verification_source_result(
            source_id,
            source_kind.as_str(),
            "failed",
            Some(
                "named repro pack was not found or did not contain required pack files".to_owned(),
            ),
            Vec::new(),
        ),
        VerificationSourceKind::ClaimEvidence => {
            inspect_persisted_claim_evidence(options, source_id).unwrap_or_else(|| {
                verification_source_result(
                    source_id,
                    source_kind.as_str(),
                    "failed",
                    Some(
                        "named claim evidence was not found in persisted evidence spans".to_owned(),
                    ),
                    Vec::new(),
                )
            })
        }
        VerificationSourceKind::RecorderRun => inspect_persisted_recorder_run(options, source_id)
            .unwrap_or_else(|| {
                verification_source_result(
                    source_id,
                    source_kind.as_str(),
                    "failed",
                    Some("named recorder run was not found in persisted recorder runs".to_owned()),
                    Vec::new(),
                )
            }),
    }
}

fn verification_lookup_source_id<'a>(
    source_kind: &VerificationSourceKind,
    source_id: &'a str,
) -> &'a str {
    match source_kind {
        VerificationSourceKind::EvalFixture | VerificationSourceKind::ReproPack => {
            source_id.strip_prefix("evidence://").unwrap_or(source_id)
        }
        VerificationSourceKind::ClaimEvidence | VerificationSourceKind::RecorderRun => source_id,
    }
}

fn inspect_filesystem_verification_source(
    workspace: &Path,
    source_kind: &str,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    for path in verification_source_candidate_paths(workspace, source_kind, source_id) {
        match procedure_path_is_file(&path) {
            Ok(true) => {
                return Some(inspect_verification_json_file(
                    &path,
                    source_kind,
                    source_id,
                ));
            }
            Ok(false) => match procedure_path_exists(&path) {
                Ok(true) => {
                    return Some(inspect_verification_json_file(
                        &path,
                        source_kind,
                        source_id,
                    ));
                }
                Ok(false) => {}
                Err(error) => {
                    return Some(procedure_source_path_failure(
                        &path,
                        source_kind,
                        source_id,
                        error,
                    ));
                }
            },
            Err(error) => {
                return Some(procedure_source_path_failure(
                    &path,
                    source_kind,
                    source_id,
                    error,
                ));
            }
        }
    }

    if source_kind == "eval_fixture" {
        for root in source_search_roots(workspace) {
            if let Some(path) = find_eval_fixture_scenario(&root, source_id) {
                return Some(inspect_verification_json_file(
                    &path,
                    source_kind,
                    source_id,
                ));
            }
        }
    }

    None
}

fn inspect_repro_pack_source(
    options: &ProcedureVerifyOptions,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    for path in verification_source_candidate_paths(&options.workspace, "repro_pack", source_id) {
        match procedure_path_is_file(&path) {
            Ok(true) => {
                return Some(inspect_verification_json_file(
                    &path,
                    "repro_pack",
                    source_id,
                ));
            }
            Ok(false) => {}
            Err(error) => {
                return Some(procedure_source_path_failure(
                    &path,
                    "repro_pack",
                    source_id,
                    error,
                ));
            }
        }
        match procedure_path_is_dir(&path) {
            Ok(true) => return Some(inspect_repro_pack_dir(&path, source_id)),
            Ok(false) => {}
            Err(error) => {
                return Some(procedure_source_path_failure(
                    &path,
                    "repro_pack",
                    source_id,
                    error,
                ));
            }
        }
    }
    None
}

fn inspect_persisted_claim_evidence(
    options: &ProcedureVerifyOptions,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    let store = match open_procedure_store(&options.workspace) {
        Ok(Some(store)) => store,
        Ok(None) => return None,
        Err(error) => {
            return Some(persisted_source_storage_failure(
                source_id,
                "claim_evidence",
                "failed to open procedure store for claim evidence",
                error,
            ));
        }
    };
    let evidence_id = source_id.strip_prefix("evidence://").unwrap_or(source_id);
    let evidence = match store
        .connection
        .get_derivation_admitted_evidence_span(evidence_id, &store.workspace_id)
    {
        Ok(Some(evidence)) => evidence,
        Ok(None) => return None,
        Err(error) => {
            return Some(persisted_source_storage_failure(
                source_id,
                "claim_evidence",
                "failed to load persisted evidence span",
                storage_error("failed to load persisted evidence span")(error),
            ));
        }
    };
    let result =
        if evidence.workspace_id == store.workspace_id && !evidence.excerpt.trim().is_empty() {
            "passed"
        } else {
            "failed"
        };
    Some(verification_source_result(
        source_id,
        "claim_evidence",
        result,
        Some(format!(
            "inspected persisted evidence span {} from session {}",
            evidence.id, evidence.session_id
        )),
        vec![StepVerificationResult {
            step_id: format!("claim_evidence_{}", evidence.id),
            sequence: 1,
            result: result.to_owned(),
            expected: Some(
                "evidence span exists in this workspace with non-empty excerpt".to_owned(),
            ),
            actual: Some(format!(
                "workspace={}, lines={}-{}, hash={}",
                evidence.workspace_id,
                evidence.start_line,
                evidence.end_line,
                evidence.content_hash
            )),
        }],
    ))
}

fn inspect_persisted_recorder_run(
    options: &ProcedureVerifyOptions,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    let store = match open_procedure_store(&options.workspace) {
        Ok(Some(store)) => store,
        Ok(None) => return None,
        Err(error) => {
            return Some(persisted_source_storage_failure(
                source_id,
                "recorder_run",
                "failed to open procedure store for recorder run",
                error,
            ));
        }
    };
    let run_id = source_id.strip_prefix("evidence://").unwrap_or(source_id);
    let run = match store.connection.get_recorder_run(run_id) {
        Ok(Some(run)) => run,
        Ok(None) => return None,
        Err(error) => {
            return Some(persisted_source_storage_failure(
                source_id,
                "recorder_run",
                "failed to load persisted recorder run",
                storage_error("failed to load persisted recorder run")(error),
            ));
        }
    };
    let passed = recorder_run_is_verification_evidence(&run, &store.workspace_id);
    let result = if passed { "passed" } else { "failed" };
    Some(verification_source_result(
        source_id,
        "recorder_run",
        result,
        Some(format!(
            "inspected persisted recorder run with status {} and {} event(s)",
            run.status, run.event_count
        )),
        vec![
            StepVerificationResult {
                step_id: format!("recorder_run_{source_id}_status"),
                sequence: 1,
                result: if matches!(run.status.as_str(), "completed" | "imported") {
                    "passed".to_owned()
                } else {
                    "failed".to_owned()
                },
                expected: Some("recorder run status is completed or imported".to_owned()),
                actual: Some(run.status),
            },
            StepVerificationResult {
                step_id: format!("recorder_run_{source_id}_chain"),
                sequence: 2,
                result: if run.chain_complete {
                    "passed"
                } else {
                    "failed"
                }
                .to_owned(),
                expected: Some("recorder event chain is complete".to_owned()),
                actual: Some(format!("chain_complete={}", run.chain_complete)),
            },
            StepVerificationResult {
                step_id: format!("recorder_run_{source_id}_events"),
                sequence: 3,
                result: if run.event_count > 0 {
                    "passed"
                } else {
                    "failed"
                }
                .to_owned(),
                expected: Some("recorder run has at least one event".to_owned()),
                actual: Some(format!("event_count={}", run.event_count)),
            },
        ],
    ))
}

fn recorder_run_is_verification_evidence(
    run: &crate::db::StoredRecorderRun,
    workspace_id: &str,
) -> bool {
    run.workspace_id
        .as_deref()
        .is_none_or(|owner| owner == workspace_id)
        && run.chain_complete
        && run.event_count > 0
        && matches!(run.status.as_str(), "completed" | "imported")
}

fn persisted_source_storage_failure(
    source_id: &str,
    source_kind: &str,
    context: &str,
    error: DomainError,
) -> VerificationSourceResult {
    let repair = error.repair().unwrap_or("ee doctor --json");
    verification_source_result(
        source_id,
        source_kind,
        "failed",
        Some(format!("{context}: {}. Next: {repair}", error.message())),
        vec![StepVerificationResult {
            step_id: format!("{source_kind}_{source_id}_storage"),
            sequence: 1,
            result: "failed".to_owned(),
            expected: Some(format!("persisted {source_kind} source is readable")),
            actual: Some(format!("{} ({})", error.message(), error.code())),
        }],
    )
}

/// Maximum bytes inspected when reading a procedure verification source JSON
/// file (eval fixture scenario, repro pack manifest, claim evidence JSON,
/// recorder-run sample). Real `scenario.json` and verification source files
/// are well under 100 KB in practice; 4 MiB gives ample headroom while still
/// bounding peer-planted oversize plants on shared multi-agent checkouts.
///
/// Without this cap, a peer (accidentally — `cat tarball.bin > scenario.json`
/// — or hostile, in a shared multi-agent checkout) can pin a matching
/// allocation on every `ee procedure verify` invocation by planting a
/// multi-GB file at any candidate path resolved by
/// `verification_source_candidate_paths` or `find_eval_fixture_scenario`:
///
///   - `<workspace>/tests/fixtures/procedure/<kind>/<id>`
///   - `<workspace>/.ee/procedure-verification/<kind>/<id>`
///   - `<workspace>/tests/fixtures/eval/<scenario>/scenario.json`
///   - `<absolute-source-id>` when `Path::is_absolute()` is true on the
///     CLI-supplied source id
///
/// Matches the cap and read-shape the parallel hardening pass applied to
/// `src/config/workspace.rs::detect_git_worktree` (c8f33694) and
/// `src/core/preflight_guard.rs::read_preflight_rules_file_no_follow`
/// (7f56d89b), plus the `.ee/config.toml` 4 MiB reads landed on the
/// remember / profile / curate / config-surface hot paths.
const PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT: u64 = 4 * 1024 * 1024;

/// Read a procedure verification JSON source path with a hard size cap.
///
/// Two layers of defense against the metadata cap:
///
/// 1. The `metadata.len()` check rejects a file that was already oversized at
///    `symlink_metadata` time, so we never even open `File::open` on a known
///    multi-GB peer plant.
/// 2. The `take(LIMIT + 1).read_to_end` below closes the TOCTOU growth window:
///    if the file grew between `symlink_metadata` and `File::open` (a peer
///    swap, an active writer, etc.), the bounded read still pins peak
///    allocation to `LIMIT + 1` bytes. Same pattern landed in
///    `src/config/workspace.rs::detect_git_worktree` (c8f33694),
///    `src/core/preflight_guard.rs::read_preflight_rules_file_no_follow`
///    (7f56d89b), and the reflect-ingest size guard (1bd36744).
///
/// Callers map any error from this helper through the existing
/// "failed to read verification source ..." failure-result branch in
/// `inspect_verification_json_file`, and `find_eval_fixture_scenario` skips
/// the file via its existing `continue` arm. Behavior for normal-size files
/// is byte-identical to the previous `fs::read_to_string` shape, so existing
/// goldens and contracts that exercise the verify surface remain stable.
fn read_procedure_verification_source_capped(path: &Path) -> Result<String, std::io::Error> {
    use std::io::Read as _;

    if let Ok(metadata) = fs::symlink_metadata(path) {
        if metadata.len() > PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "verification source exceeds {PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT} byte cap (size={size})",
                    size = metadata.len(),
                ),
            ));
        }
    }
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.take(PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "verification source exceeds {PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT} byte cap during read"
            ),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))
}

fn inspect_verification_json_file(
    path: &Path,
    source_kind: &str,
    source_id: &str,
) -> VerificationSourceResult {
    if let Err(error) =
        ensure_no_procedure_path_symlink_components(path, "read verification source")
    {
        return procedure_source_path_failure(path, source_kind, source_id, error);
    }
    match procedure_path_is_file(path) {
        Ok(true) => {}
        Ok(false) => {
            return verification_source_result(
                source_id,
                source_kind,
                "failed",
                Some(format!(
                    "verification source {} is not a regular file",
                    path.display()
                )),
                Vec::new(),
            );
        }
        Err(error) => return procedure_source_path_failure(path, source_kind, source_id, error),
    }
    let content = match read_procedure_verification_source_capped(path) {
        Ok(content) => content,
        Err(error) => {
            return verification_source_result(
                source_id,
                source_kind,
                "failed",
                Some(format!(
                    "failed to read verification source {}: {error}",
                    path.display()
                )),
                Vec::new(),
            );
        }
    };
    let value: Value = match serde_json::from_str(&content) {
        Ok(value) => value,
        Err(error) => {
            return verification_source_result(
                source_id,
                source_kind,
                "failed",
                Some(format!(
                    "verification source {} is not valid JSON: {error}",
                    path.display()
                )),
                Vec::new(),
            );
        }
    };
    verification_result_from_json(&value, source_kind, source_id).unwrap_or_else(|| {
        verification_source_result(
            source_id,
            source_kind,
            "failed",
            Some(format!(
                "verification source {} did not contain a recognized procedure verification result",
                path.display()
            )),
            Vec::new(),
        )
    })
}

fn verification_result_from_json(
    value: &Value,
    source_kind: &str,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    if let Some(result) = procedure_report_source_result(value, source_kind, source_id) {
        return Some(result);
    }
    if source_kind == "eval_fixture"
        && value.get("schema").and_then(Value::as_str)
            == Some(crate::eval::runner::EVAL_FIXTURE_SCHEMA_V1)
    {
        return Some(eval_fixture_source_result(value, source_id));
    }
    if let Some(fixtures) = value.get("fixtures").and_then(Value::as_array) {
        for fixture in fixtures {
            let id_matches = fixture.get("id").and_then(Value::as_str) == Some(source_id);
            let command_matches = fixture
                .get("eeCommands")
                .and_then(Value::as_array)
                .is_some_and(|commands| {
                    commands.iter().filter_map(Value::as_str).any(|command| {
                        command.contains(&format!("--source {source_id}"))
                            || command.contains(&format!("--source={source_id}"))
                    })
                });
            if id_matches || command_matches {
                return Some(status_object_source_result(fixture, source_kind, source_id));
            }
        }
    }
    status_object_source_result_opt(value, source_kind, source_id)
}

fn procedure_report_source_result(
    value: &Value,
    source_kind: &str,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    let sources = value
        .get("sources_checked")
        .or_else(|| value.get("sourcesChecked"))
        .and_then(Value::as_array)?;
    let source = sources
        .iter()
        .find(|source| {
            source
                .get("source_id")
                .or_else(|| source.get("sourceId"))
                .and_then(Value::as_str)
                == Some(source_id)
        })
        .or_else(|| (sources.len() == 1).then(|| &sources[0]))?;
    status_object_source_result_opt(source, source_kind, source_id)
}

fn eval_fixture_source_result(value: &Value, source_id: &str) -> VerificationSourceResult {
    let fixture_id = value
        .get("fixture_id")
        .or_else(|| value.get("fixtureId"))
        .and_then(Value::as_str)
        .unwrap_or(source_id);
    let mut step_results = Vec::new();
    let mut failed = fixture_id != source_id;
    if let Some(commands) = value.get("command_sequence").and_then(Value::as_array) {
        for (index, command) in commands.iter().enumerate() {
            let sequence = command
                .get("step")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or_else(|| usize_to_u32_saturating(index + 1));
            let stdout_schema = command
                .get("stdout_schema")
                .and_then(Value::as_str)
                .unwrap_or("unspecified");
            let expected_exit_code = command
                .get("expected_exit_code")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            step_results.push(StepVerificationResult {
                step_id: format!("eval_fixture_{fixture_id}_{sequence:03}"),
                sequence,
                result: "skipped".to_owned(),
                expected: Some(format!(
                    "executed command evidence for expected exit {expected_exit_code} and stdout schema {stdout_schema}"
                )),
                actual: Some(
                    "eval fixture command declaration parsed without runner evidence".to_owned(),
                ),
            });
        }
    } else {
        failed = true;
    }
    let implemented = value
        .get("coverage_state")
        .or_else(|| value.get("coverageState"))
        .and_then(Value::as_str)
        .is_none_or(|state| state == "implemented");
    if !implemented {
        failed = true;
    }
    let result = if failed { "failed" } else { "skipped" };
    let message = if failed {
        format!("inspected eval fixture {fixture_id}")
    } else {
        format!(
            "eval fixture {fixture_id} declares commands but does not include executed runner evidence"
        )
    };
    verification_source_result(
        source_id,
        "eval_fixture",
        result,
        Some(message),
        step_results,
    )
}

fn status_object_source_result(
    value: &Value,
    source_kind: &str,
    source_id: &str,
) -> VerificationSourceResult {
    status_object_source_result_opt(value, source_kind, source_id).unwrap_or_else(|| {
        verification_source_result(
            source_id,
            source_kind,
            "failed",
            Some("verification source did not include a result or verification status".to_owned()),
            Vec::new(),
        )
    })
}

fn status_object_source_result_opt(
    value: &Value,
    source_kind: &str,
    source_id: &str,
) -> Option<VerificationSourceResult> {
    let result = value
        .get("result")
        .or_else(|| value.get("status"))
        .or_else(|| value.get("verificationStatus"))
        .and_then(Value::as_str)
        .and_then(normalize_verification_result)?;
    let step_results = json_step_results(value);
    let message = value
        .get("message")
        .or_else(|| value.get("firstFailureDiagnosis"))
        .or_else(|| value.get("description"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let source_kind = value
        .get("source_kind")
        .or_else(|| value.get("sourceKind"))
        .and_then(Value::as_str)
        .unwrap_or(source_kind);
    let source_id = value
        .get("source_id")
        .or_else(|| value.get("sourceId"))
        .or_else(|| value.get("id"))
        .and_then(Value::as_str)
        .unwrap_or(source_id);
    Some(verification_source_result(
        source_id,
        source_kind,
        result,
        message,
        step_results,
    ))
}

fn json_step_results(value: &Value) -> Vec<StepVerificationResult> {
    let Some(steps) = value
        .get("step_results")
        .or_else(|| value.get("stepResults"))
        .or_else(|| value.get("steps"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let sequence = step
                .get("sequence")
                .or_else(|| step.get("step"))
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or_else(|| usize_to_u32_saturating(index + 1));
            StepVerificationResult {
                step_id: step
                    .get("step_id")
                    .or_else(|| step.get("stepId"))
                    .or_else(|| step.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("step_{sequence:03}")),
                sequence,
                result: step
                    .get("result")
                    .or_else(|| step.get("status"))
                    .and_then(Value::as_str)
                    .and_then(normalize_verification_result)
                    .unwrap_or("failed")
                    .to_owned(),
                expected: step
                    .get("expected")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                actual: step
                    .get("actual")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }
        })
        .collect()
}

fn normalize_verification_result(value: &str) -> Option<&'static str> {
    match normalized_procedure_token(value).as_str() {
        "passed" | "pass" | "success" | "succeeded" | "ok" => Some("passed"),
        "failed" | "fail" | "failure" | "error" | "blocked" | "invalid" => Some("failed"),
        "skipped" | "skip" | "missing" | "stale" | "pending" | "not_run" => Some("skipped"),
        _ => None,
    }
}

fn inspect_repro_pack_dir(path: &Path, source_id: &str) -> VerificationSourceResult {
    if let Err(error) = ensure_no_procedure_path_symlink_components(path, "inspect repro pack") {
        return procedure_source_path_failure(path, "repro_pack", source_id, error);
    }
    match crate::core::repro::replay_pack(&crate::core::repro::ReplayOptions {
        pack_path: path.to_path_buf(),
        work_dir: path.to_path_buf(),
        verify_hashes: true,
        check_env: false,
        dry_run: false,
    }) {
        Ok(report) => {
            let result = if report.status.is_success() {
                "passed"
            } else {
                "failed"
            };
            verification_source_result(
                source_id,
                "repro_pack",
                result,
                Some(format!(
                    "replayed repro pack {} with status {}",
                    path.display(),
                    report.status.as_str()
                )),
                repro_pack_replay_step_results(source_id, &report),
            )
        }
        Err(error) => verification_source_result(
            source_id,
            "repro_pack",
            "failed",
            Some(format!(
                "failed to replay repro pack {}: {}. Next: {}",
                path.display(),
                error.message(),
                error
                    .repair()
                    .unwrap_or("regenerate the repro pack and rerun replay")
            )),
            vec![StepVerificationResult {
                step_id: format!("repro_pack_{source_id}_replay"),
                sequence: 1,
                result: "failed".to_owned(),
                expected: Some(
                    "repro pack replays with manifest, lock, provenance, and artifact hashes"
                        .to_owned(),
                ),
                actual: Some(format!("{} ({})", error.message(), error.code())),
            }],
        ),
    }
}

fn repro_pack_replay_step_results(
    source_id: &str,
    report: &crate::core::repro::ReplayReport,
) -> Vec<StepVerificationResult> {
    if report.verification_results.is_empty() {
        return vec![StepVerificationResult {
            step_id: format!("repro_pack_{source_id}_replay"),
            sequence: 1,
            result: if report.status.is_success() {
                "passed"
            } else {
                "failed"
            }
            .to_owned(),
            expected: Some("repro pack replay produces verification records".to_owned()),
            actual: Some(format!("status={}", report.status.as_str())),
        }];
    }

    report
        .verification_results
        .iter()
        .enumerate()
        .map(|(index, verification)| StepVerificationResult {
            step_id: format!("repro_pack_{source_id}_{}", verification.path),
            sequence: usize_to_u32_saturating(index + 1),
            result: if verification.passed {
                "passed"
            } else {
                "failed"
            }
            .to_owned(),
            expected: Some(format!(
                "{} hash matches {}",
                verification.path, verification.expected_hash
            )),
            actual: Some(match (&verification.actual_hash, &verification.error) {
                (Some(actual_hash), None) => format!("actual_hash={actual_hash}"),
                (Some(actual_hash), Some(error)) => {
                    format!("actual_hash={actual_hash}; error={error}")
                }
                (None, Some(error)) => format!("error={error}"),
                (None, None) => "no replay detail".to_owned(),
            }),
        })
        .collect()
}

fn verification_source_candidate_paths(
    workspace: &Path,
    source_kind: &str,
    source_id: &str,
) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let source_path = Path::new(source_id);
    if source_path.is_absolute() {
        push_source_path_candidates(&mut paths, source_path.to_path_buf());
    }
    for root in source_search_roots(workspace) {
        push_source_path_candidates(&mut paths, root.join(source_id));
        push_source_path_candidates(
            &mut paths,
            root.join(".ee")
                .join("procedure-verification")
                .join(source_kind)
                .join(source_id),
        );
        push_source_path_candidates(
            &mut paths,
            root.join(".ee")
                .join("procedure-verification")
                .join(source_id),
        );
        push_source_path_candidates(
            &mut paths,
            root.join("tests")
                .join("fixtures")
                .join("procedure")
                .join(source_kind)
                .join(source_id),
        );
        push_source_path_candidates(
            &mut paths,
            root.join("tests")
                .join("fixtures")
                .join("procedure")
                .join(source_id),
        );
    }
    paths.sort();
    paths.dedup();
    paths
}

fn push_source_path_candidates(paths: &mut Vec<PathBuf>, path: PathBuf) {
    paths.push(path.clone());
    if path.extension().is_none() {
        paths.push(path.with_extension("json"));
    }
}

fn source_search_roots(workspace: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if !workspace.as_os_str().is_empty() {
        if let Ok(workspace) = resolve_workspace_path(workspace) {
            roots.push(workspace);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    roots.sort();
    roots.dedup();
    roots
}

fn find_eval_fixture_scenario(root: &Path, source_id: &str) -> Option<PathBuf> {
    let fixture_root = root.join("tests").join("fixtures").join("eval");
    let entries = fs::read_dir(fixture_root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path().join("scenario.json");
        let Ok(is_file) = procedure_path_is_file(&path) else {
            continue;
        };
        if !is_file {
            continue;
        }
        let Ok(content) = read_procedure_verification_source_capped(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&content) else {
            continue;
        };
        if value.get("fixture_id").and_then(Value::as_str) == Some(source_id)
            || value
                .get("scenario_ids")
                .and_then(Value::as_array)
                .is_some_and(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .any(|id| id == source_id)
                })
        {
            return Some(path);
        }
    }
    None
}

fn procedure_source_path_failure(
    path: &Path,
    source_kind: &str,
    source_id: &str,
    error: std::io::Error,
) -> VerificationSourceResult {
    verification_source_result(
        source_id,
        source_kind,
        "failed",
        Some(format!(
            "failed to inspect verification source {}: {error}",
            path.display()
        )),
        Vec::new(),
    )
}

fn procedure_path_is_file(path: &Path) -> Result<bool, std::io::Error> {
    ensure_no_procedure_path_symlink_components(path, "inspect verification source")?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_file()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn procedure_path_is_dir(path: &Path) -> Result<bool, std::io::Error> {
    ensure_no_procedure_path_symlink_components(path, "inspect verification source")?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn procedure_path_exists(path: &Path) -> Result<bool, std::io::Error> {
    ensure_no_procedure_path_symlink_components(path, "inspect verification source")?;
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn ensure_no_procedure_path_symlink_components(
    path: &Path,
    operation: &'static str,
) -> Result<(), std::io::Error> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing to {operation} `{}` through symlinked path component `{}`",
                        path.display(),
                        current.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn verification_source_result(
    source_id: &str,
    source_kind: &str,
    result: &str,
    message: Option<String>,
    step_results: Vec<StepVerificationResult>,
) -> VerificationSourceResult {
    VerificationSourceResult {
        source_id: source_id.to_owned(),
        source_kind: source_kind.to_owned(),
        result: result.to_owned(),
        step_results,
        message,
    }
}

/// Verify a procedure from explicit source results supplied by a fixture or repository.
pub fn verify_procedure_from_results(
    options: &ProcedureVerifyOptions,
    source_results: &[VerificationSourceResult],
) -> Result<ProcedureVerifyReport, DomainError> {
    let source_kind = options.source_kind.clone().unwrap_or_else(|| {
        source_results
            .first()
            .map(|source| source.source_kind.clone())
            .unwrap_or_else(|| "eval_fixture".to_owned())
    });
    let mut sources_checked = source_results.to_vec();
    sources_checked.sort_by(|left, right| {
        left.source_kind
            .cmp(&right.source_kind)
            .then_with(|| left.source_id.cmp(&right.source_id))
    });
    build_verification_report(options, source_kind, sources_checked)
}

fn build_verification_report(
    options: &ProcedureVerifyOptions,
    source_kind: String,
    sources_checked: Vec<VerificationSourceResult>,
) -> Result<ProcedureVerifyReport, DomainError> {
    let procedure_id = options.procedure_id.trim();
    if procedure_id.is_empty() {
        return Err(DomainError::Usage {
            message: "procedure id is required for verification".to_owned(),
            repair: Some("ee procedure verify --help".to_owned()),
        });
    }

    let verification_id = format!("ver_{}", generate_id());
    let verified_at = Utc::now().to_rfc3339();

    let pass_count = count_source_results(&sources_checked, "passed");
    let fail_count = count_source_results(&sources_checked, "failed");
    let skip_count = count_source_results(&sources_checked, "skipped");

    let overall_result = if fail_count > 0 {
        "failed".to_owned()
    } else if pass_count > 0 {
        "passed".to_owned()
    } else {
        "skipped".to_owned()
    };
    let status = if fail_count > 0 {
        ProcedureVerificationStatus::Failed
    } else if pass_count > 0 && skip_count == 0 {
        ProcedureVerificationStatus::Passed
    } else {
        ProcedureVerificationStatus::Pending
    };

    let confidence = if pass_count + fail_count > 0 {
        f64::from(pass_count) / f64::from(pass_count + fail_count)
    } else {
        0.0
    };

    let mut next_actions = Vec::new();
    if fail_count > 0 {
        next_actions.push("Review failed verifications and update procedure steps".to_owned());
        next_actions.push(format!(
            "ee procedure show {procedure_id} --include-verification"
        ));
    }
    if overall_result == "passed" && !options.dry_run {
        next_actions.push("Consider promoting procedure to verified status".to_owned());
        next_actions.push(format!("ee procedure promote {procedure_id} --dry-run"));
    }

    Ok(ProcedureVerifyReport {
        schema: PROCEDURE_VERIFY_REPORT_SCHEMA_V1.to_owned(),
        procedure_id: procedure_id.to_owned(),
        verification_id,
        status: status.as_str().to_owned(),
        source_kind,
        sources_checked,
        pass_count,
        fail_count,
        skip_count,
        overall_result,
        verified_at,
        dry_run: options.dry_run,
        confidence,
        next_actions,
    })
}

// ============================================================================
// Drift Detection Operation (EE-415)
// ============================================================================

/// Options for checking whether a procedure has drifted.
#[derive(Clone, Debug, Default)]
pub struct ProcedureDriftOptions {
    /// Workspace path.
    pub workspace: PathBuf,
    /// Procedure ID to check.
    pub procedure_id: String,
    /// Fixed check timestamp. Defaults to now when omitted.
    pub checked_at: Option<String>,
    /// Evidence older than this threshold is stale. Defaults to 30 days.
    pub staleness_threshold_days: u32,
    /// Optional verification report; failed reports produce drift signals.
    pub verification: Option<ProcedureVerifyReport>,
    /// Evidence freshness observations.
    pub evidence: Vec<ProcedureDriftEvidenceInput>,
    /// Dependency contract observations.
    pub dependency_contracts: Vec<ProcedureDependencyContractInput>,
    /// Dry-run posture; drift checks never mutate in this implementation slice.
    pub dry_run: bool,
}

/// Evidence freshness observation used by drift detection.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDriftEvidenceInput {
    pub evidence_id: String,
    pub last_seen_at: String,
    pub source_kind: String,
}

/// Dependency contract observation used by drift detection.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDependencyContractInput {
    pub dependency_name: String,
    pub owning_surface: String,
    pub expected_contract: String,
    pub actual_contract: String,
    pub compatibility: String,
}

/// Report from checking a procedure for drift.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDriftReport {
    pub schema: String,
    pub procedure_id: String,
    pub status: String,
    pub drift_detected: bool,
    pub checked_at: String,
    pub staleness_threshold_days: u32,
    pub dry_run: bool,
    pub mutation: ProcedureDriftMutationPlan,
    pub counts: ProcedureDriftCounts,
    pub signals: Vec<ProcedureDriftSignal>,
    pub next_actions: Vec<String>,
}

/// Dry-run mutation posture for drift detection.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDriftMutationPlan {
    pub would_mark_stale: bool,
    pub would_open_curation_candidate: bool,
    pub would_record_audit: bool,
    pub applied: bool,
}

/// Deterministic signal counters for drift detection.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDriftCounts {
    pub total: u32,
    pub failed_verifications: u32,
    pub stale_evidence: u32,
    pub dependency_contract_changes: u32,
    pub high: u32,
    pub medium: u32,
    pub low: u32,
}

/// A single reason a procedure may have drifted.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDriftSignal {
    pub signal_id: String,
    pub kind: String,
    pub severity: String,
    pub source_id: String,
    pub summary: String,
    pub evidence_ids: Vec<String>,
    pub details: Vec<ProcedureDriftDetail>,
    pub recommended_action: String,
}

/// Stable key/value detail for a drift signal.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcedureDriftDetail {
    pub name: String,
    pub value: String,
}

impl ProcedureDriftReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

/// Detect failed-verification, stale-evidence, and dependency-contract drift.
pub fn detect_procedure_drift(
    options: &ProcedureDriftOptions,
) -> Result<ProcedureDriftReport, DomainError> {
    let procedure_id = options.procedure_id.trim();
    if procedure_id.is_empty() {
        return Err(DomainError::Usage {
            message: "procedure id is required for drift detection".to_owned(),
            repair: Some("ee procedure show --help".to_owned()),
        });
    }

    let checked_at = options
        .checked_at
        .clone()
        .unwrap_or_else(|| Utc::now().to_rfc3339());
    let checked_time = parse_rfc3339_utc(&checked_at, "checked_at")?;
    let threshold_days = if options.staleness_threshold_days == 0 {
        30
    } else {
        options.staleness_threshold_days
    };

    let mut signals = Vec::new();
    let mut next_actions = Vec::new();

    if let Some(verification) = &options.verification {
        push_failed_verification_signal(
            &mut signals,
            &mut next_actions,
            procedure_id,
            verification,
        );
    }

    for evidence in &options.evidence {
        push_stale_evidence_signal(
            &mut signals,
            &mut next_actions,
            procedure_id,
            evidence,
            checked_time,
            threshold_days,
        )?;
    }

    for dependency in &options.dependency_contracts {
        push_dependency_contract_signal(&mut signals, &mut next_actions, procedure_id, dependency);
    }

    let counts = count_drift_signals(&signals);
    let status = if counts.high > 0 {
        "drifted"
    } else if counts.total > 0 {
        "at_risk"
    } else {
        "current"
    }
    .to_owned();
    let drift_detected = counts.total > 0;

    if drift_detected {
        push_unique_action(
            &mut next_actions,
            "Review drift signals before promoting or exporting this procedure.",
        );
    } else {
        push_unique_action(&mut next_actions, "No drift action required.");
    }

    Ok(ProcedureDriftReport {
        schema: PROCEDURE_DRIFT_REPORT_SCHEMA_V1.to_owned(),
        procedure_id: procedure_id.to_owned(),
        status: status.clone(),
        drift_detected,
        checked_at,
        staleness_threshold_days: threshold_days,
        dry_run: true,
        mutation: ProcedureDriftMutationPlan {
            would_mark_stale: drift_detected,
            would_open_curation_candidate: status == "drifted",
            would_record_audit: drift_detected,
            applied: false,
        },
        counts,
        signals,
        next_actions,
    })
}

fn push_failed_verification_signal(
    signals: &mut Vec<ProcedureDriftSignal>,
    next_actions: &mut Vec<String>,
    procedure_id: &str,
    verification: &ProcedureVerifyReport,
) {
    let failed = verification.fail_count > 0
        || verification.overall_result == "failed"
        || verification.status == "failed";
    if !failed {
        return;
    }

    let evidence_ids = verification
        .sources_checked
        .iter()
        .map(|source| source.source_id.clone())
        .collect();
    signals.push(ProcedureDriftSignal {
        signal_id: next_drift_signal_id(signals),
        kind: "failed_verification".to_owned(),
        severity: "high".to_owned(),
        source_id: verification.verification_id.clone(),
        summary: format!(
            "Procedure verification failed with {} failed source(s).",
            verification.fail_count
        ),
        evidence_ids,
        details: vec![
            ProcedureDriftDetail {
                name: "verificationId".to_owned(),
                value: verification.verification_id.clone(),
            },
            ProcedureDriftDetail {
                name: "overallResult".to_owned(),
                value: verification.overall_result.clone(),
            },
            ProcedureDriftDetail {
                name: "verifiedAt".to_owned(),
                value: verification.verified_at.clone(),
            },
        ],
        recommended_action: format!(
            "Re-run or inspect verification before reusing procedure {procedure_id}."
        ),
    });
    push_unique_action(
        next_actions,
        &format!("ee procedure verify {procedure_id} --json"),
    );
}

fn push_stale_evidence_signal(
    signals: &mut Vec<ProcedureDriftSignal>,
    next_actions: &mut Vec<String>,
    procedure_id: &str,
    evidence: &ProcedureDriftEvidenceInput,
    checked_time: DateTime<Utc>,
    threshold_days: u32,
) -> Result<(), DomainError> {
    let evidence_time = parse_rfc3339_utc(&evidence.last_seen_at, "evidence.last_seen_at")?;
    let staleness_days = checked_time
        .signed_duration_since(evidence_time)
        .num_days()
        .max(0);
    let staleness_days = u32::try_from(staleness_days).unwrap_or(u32::MAX);
    if staleness_days < threshold_days {
        return Ok(());
    }

    signals.push(ProcedureDriftSignal {
        signal_id: next_drift_signal_id(signals),
        kind: "stale_evidence".to_owned(),
        severity: "medium".to_owned(),
        source_id: evidence.evidence_id.clone(),
        summary: format!(
            "Evidence has not been refreshed for {staleness_days} day(s), meeting the {threshold_days}-day threshold."
        ),
        evidence_ids: vec![evidence.evidence_id.clone()],
        details: vec![
            ProcedureDriftDetail {
                name: "sourceKind".to_owned(),
                value: evidence.source_kind.clone(),
            },
            ProcedureDriftDetail {
                name: "lastSeenAt".to_owned(),
                value: evidence.last_seen_at.clone(),
            },
            ProcedureDriftDetail {
                name: "stalenessDays".to_owned(),
                value: staleness_days.to_string(),
            },
        ],
        recommended_action: format!("Refresh evidence before trusting procedure {procedure_id}."),
    });
    push_unique_action(
        next_actions,
        &format!("ee procedure show {procedure_id} --include-verification --json"),
    );
    Ok(())
}

fn push_dependency_contract_signal(
    signals: &mut Vec<ProcedureDriftSignal>,
    next_actions: &mut Vec<String>,
    procedure_id: &str,
    dependency: &ProcedureDependencyContractInput,
) {
    let changed = dependency.expected_contract.trim() != dependency.actual_contract.trim()
        || !matches!(
            dependency.compatibility.trim(),
            "compatible" | "unchanged" | "same"
        );
    if !changed {
        return;
    }

    let compatibility = dependency.compatibility.trim();
    let severity = if matches!(compatibility, "breaking" | "incompatible" | "removed") {
        "high"
    } else {
        "medium"
    };

    signals.push(ProcedureDriftSignal {
        signal_id: next_drift_signal_id(signals),
        kind: "dependency_contract_change".to_owned(),
        severity: severity.to_owned(),
        source_id: dependency.dependency_name.clone(),
        summary: format!(
            "{} contract changed for {}.",
            dependency.dependency_name, dependency.owning_surface
        ),
        evidence_ids: Vec::new(),
        details: vec![
            ProcedureDriftDetail {
                name: "owningSurface".to_owned(),
                value: dependency.owning_surface.clone(),
            },
            ProcedureDriftDetail {
                name: "expectedContract".to_owned(),
                value: dependency.expected_contract.clone(),
            },
            ProcedureDriftDetail {
                name: "actualContract".to_owned(),
                value: dependency.actual_contract.clone(),
            },
            ProcedureDriftDetail {
                name: "compatibility".to_owned(),
                value: dependency.compatibility.clone(),
            },
        ],
        recommended_action: format!(
            "Review {} contract drift before reusing procedure {procedure_id}.",
            dependency.dependency_name
        ),
    });
    push_unique_action(
        next_actions,
        "ee schema export ee.procedure.schemas.v1 --json",
    );
}

fn count_drift_signals(signals: &[ProcedureDriftSignal]) -> ProcedureDriftCounts {
    let mut counts = ProcedureDriftCounts {
        total: usize_to_u32_saturating(signals.len()),
        ..ProcedureDriftCounts::default()
    };
    for signal in signals {
        match signal.kind.as_str() {
            "failed_verification" => counts.failed_verifications += 1,
            "stale_evidence" => counts.stale_evidence += 1,
            "dependency_contract_change" => counts.dependency_contract_changes += 1,
            _ => {}
        }
        match signal.severity.as_str() {
            "high" => counts.high += 1,
            "medium" => counts.medium += 1,
            "low" => counts.low += 1,
            _ => {}
        }
    }
    counts
}

fn parse_rfc3339_utc(value: &str, field: &str) -> Result<DateTime<Utc>, DomainError> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|error| DomainError::Usage {
            message: format!("invalid {field} timestamp '{value}': {error}"),
            repair: Some("Use RFC 3339 timestamps such as 2026-05-01T12:00:00Z.".to_owned()),
        })
}

fn next_drift_signal_id(signals: &[ProcedureDriftSignal]) -> String {
    format!("drift_sig_{:03}", signals.len() + 1)
}

fn push_unique_action(actions: &mut Vec<String>, action: &str) {
    if !actions.iter().any(|existing| existing == action) {
        actions.push(action.to_owned());
    }
}

fn count_source_results(sources: &[VerificationSourceResult], result: &str) -> u32 {
    let count = sources.iter().filter(|s| s.result == result).count();
    usize_to_u32_saturating(count)
}

struct ProcedureStore {
    connection: DbConnection,
    workspace_id: String,
}

/// Keep policy and lookup errors intact while rolling back every lifecycle
/// write, including the required audit, on closure or commit failure.
struct ProcedureTransactionError(DomainError);

impl From<DbError> for ProcedureTransactionError {
    fn from(error: DbError) -> Self {
        Self(DomainError::Storage {
            message: format!("failed to persist procedure lifecycle atomically: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })
    }
}

fn with_procedure_transaction<T>(
    connection: &DbConnection,
    operation: impl FnOnce() -> Result<T, DomainError>,
) -> Result<T, DomainError> {
    connection
        .with_transaction_error(|| operation().map_err(ProcedureTransactionError))
        .map_err(|error: ProcedureTransactionError| error.0)
}

fn procedure_state_changed(procedure_id: &str) -> DomainError {
    DomainError::PolicyDeniedWithDetails {
        message: "procedure changed while promotion evidence was being verified".to_owned(),
        repair: Some(format!(
            "reload ee procedure show {procedure_id} --json and retry promotion against its current state"
        )),
        details_json: json!({
            "reasonCode": "procedure_state_changed",
            "procedureId": procedure_id,
            "conflict": true,
        })
        .to_string(),
    }
}

fn procedure_evidence_changed(procedure_id: &str) -> DomainError {
    DomainError::PolicyDeniedWithDetails {
        message: "procedure evidence changed or lost admission while promotion was being verified"
            .to_owned(),
        repair: Some(format!(
            "reload ee procedure show {procedure_id} --include-verification --json and retry against current evidence"
        )),
        details_json: json!({
            "reasonCode": "procedure_evidence_changed",
            "procedureId": procedure_id,
            "conflict": true,
        })
        .to_string(),
    }
}

fn open_procedure_store(workspace: &Path) -> Result<Option<ProcedureStore>, DomainError> {
    open_procedure_store_with_workspace_mode(workspace, false)
}

fn open_writable_procedure_store(
    workspace: &Path,
    missing_database_message: &'static str,
) -> Result<ProcedureStore, DomainError> {
    let Some(store) = open_procedure_store_with_workspace_mode(workspace, true)? else {
        return Err(DomainError::Storage {
            message: missing_database_message.to_owned(),
            repair: Some("ee init --workspace .".to_owned()),
        });
    };
    Ok(store)
}

fn open_procedure_store_with_workspace_mode(
    workspace: &Path,
    create_workspace_row: bool,
) -> Result<Option<ProcedureStore>, DomainError> {
    if workspace.as_os_str().is_empty() {
        return Ok(None);
    }
    let workspace_path = resolve_workspace_path(workspace)?;
    let database_path =
        crate::core::config_surface::resolve_workspace_database_path(&workspace_path, None)
            .map_err(|error| DomainError::Configuration {
                message: format!("failed to resolve procedure database: {error}"),
                repair: Some(format!(
                    "ee config explain storage.database_path --workspace {} --json",
                    super::shell_quote_repair_arg(&workspace_path.to_string_lossy()),
                )),
            })?;
    if !database_path.is_file() {
        return Ok(None);
    }
    let connection = if create_workspace_row {
        DbConnection::open_file(&database_path)
    } else {
        DbConnection::open_file_read_only(&database_path)
    }
    .map_err(|error| DomainError::Storage {
        message: format!("failed to open procedure database: {error}"),
        repair: Some("ee doctor --json".to_owned()),
    })?;
    if create_workspace_row {
        connection.migrate().map_err(|error| DomainError::Storage {
            message: format!("failed to migrate procedure database: {error}"),
            repair: Some("ee init --workspace . --json".to_owned()),
        })?;
    } else {
        // Inspection and promotion previews must not migrate the store or
        // enter its writer gate. Keep schema, workspace, and procedure reads
        // on the same snapshot until this connection is dropped.
        connection
            .begin_read_snapshot()
            .map_err(storage_error("failed to open procedure read snapshot"))?;
        let addressed_args = format!(
            "--workspace {} --database {} --json",
            super::shell_quote_repair_arg(&workspace_path.to_string_lossy()),
            super::shell_quote_repair_arg(&database_path.to_string_lossy()),
        );
        match connection.needs_migration() {
            Ok(false) => {}
            Ok(true) => {
                return Err(DomainError::MigrationRequired {
                    message: "Database schema migration is required before inspecting procedures."
                        .to_owned(),
                    repair: Some(format!("ee migrate run {addressed_args}")),
                });
            }
            Err(error @ DbError::MigrationDrift { .. }) => {
                return Err(DomainError::MigrationDrift {
                    message: format!("failed to inspect procedure database schema: {error}"),
                    repair: Some(format!("ee migrate status {addressed_args}")),
                });
            }
            Err(error) => {
                return Err(storage_error("failed to inspect procedure database schema")(error));
            }
        }
    }
    let requested = crate::core::workspace::stable_workspace_id(&workspace_path);
    let workspace_id = if create_workspace_row {
        ensure_procedure_workspace(&connection, &workspace_path)?
    } else {
        match crate::core::workspace::select_existing_workspace_row(
            &connection,
            &requested,
            &[&workspace_path],
        )? {
            Some(workspace) => workspace.id,
            None => return Ok(None),
        }
    };
    Ok(Some(ProcedureStore {
        connection,
        workspace_id,
    }))
}

fn ensure_procedure_workspace(
    connection: &DbConnection,
    workspace_path: &Path,
) -> Result<String, DomainError> {
    crate::core::workspace::ensure_bound_workspace(
        connection,
        &stable_workspace_id(workspace_path),
        &[workspace_path],
    )
}

fn stable_workspace_id(path: &Path) -> String {
    crate::core::workspace::stable_workspace_id(path)
}

fn resolve_workspace_path(workspace: &Path) -> Result<PathBuf, DomainError> {
    if workspace.is_absolute() {
        Ok(workspace.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(workspace))
            .map_err(|error| DomainError::Configuration {
                message: format!("failed to resolve current directory: {error}"),
                repair: Some("pass --workspace with an absolute path".to_owned()),
            })
    }
}

fn load_procedure_records(
    workspace: &Path,
    maturity: Option<&str>,
    limit: u32,
) -> Result<Vec<ProcedureRecord>, DomainError> {
    let Some(store) = open_procedure_store(workspace)? else {
        return Ok(Vec::new());
    };
    let procedures = store
        .connection
        .list_procedure_records(&store.workspace_id, maturity, list_limit(limit))
        .map_err(storage_error("failed to list procedures"))?;
    procedures
        .into_iter()
        .map(|procedure| {
            let events = store
                .connection
                .list_procedure_events(&procedure.id)
                .map_err(storage_error("failed to list procedure history"))?;
            Ok(procedure_record_from_stored(procedure, events))
        })
        .collect()
}

fn procedure_record_from_stored(
    procedure: StoredProcedure,
    events: Vec<StoredProcedureEvent>,
) -> ProcedureRecord {
    let steps = procedure_steps_from_body(&procedure);
    let verification = VerificationDetail {
        status: if procedure.last_validated_at.is_some() {
            ProcedureVerificationStatus::Passed.as_str().to_owned()
        } else {
            ProcedureVerificationStatus::Pending.as_str().to_owned()
        },
        verified_at: procedure.last_validated_at.clone(),
        verified_by: None,
        pass_count: if procedure.last_validated_at.is_some() {
            usize_to_u32_saturating(procedure.evidence_uris.len())
        } else {
            0
        },
        fail_count: procedure.harmful_count,
    };
    ProcedureRecord::new(ProcedureDetail {
        procedure_id: procedure.id.clone(),
        title: procedure.name,
        summary: procedure.body,
        status: procedure.maturity,
        step_count: usize_to_u32_saturating(steps.len()),
        source_run_ids: procedure_source_runs(&procedure.evidence_uris),
        evidence_ids: procedure.evidence_uris,
        created_at: procedure.created_at,
        updated_at: procedure.updated_at,
        verified_at: procedure.last_validated_at,
    })
    .with_steps(steps)
    .with_verification(verification)
    .with_history(
        events
            .into_iter()
            .map(procedure_history_from_stored)
            .collect(),
    )
}

fn procedure_steps_from_body(procedure: &StoredProcedure) -> Vec<ProcedureStepDetail> {
    let lines: Vec<_> = procedure
        .body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.len() <= 1 {
        return vec![ProcedureStepDetail {
            step_id: format!("step_{}_001", procedure.id),
            sequence: 1,
            title: procedure.name.clone(),
            instruction: procedure.body.clone(),
            command_hint: None,
            required: true,
        }];
    }
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let sequence = usize_to_u32_saturating(index + 1);
            ProcedureStepDetail {
                step_id: format!("step_{}_{sequence:03}", procedure.id),
                sequence,
                title: format!("Step {sequence}"),
                instruction: line
                    .trim_start_matches(|ch: char| {
                        ch.is_ascii_digit() || matches!(ch, '.' | ')' | '-' | '*')
                    })
                    .trim()
                    .to_owned(),
                command_hint: None,
                required: true,
            }
        })
        .collect()
}

fn procedure_history_from_stored(event: StoredProcedureEvent) -> ProcedureHistoryEvent {
    ProcedureHistoryEvent {
        event_id: event.id,
        event_type: event.event_type,
        from_maturity: event.from_maturity,
        to_maturity: event.to_maturity,
        reason: event.reason,
        evidence_uris: event.evidence_uris,
        actor: event.actor,
        created_at: event.created_at,
    }
}

fn procedure_evidence_uris(source_run_ids: &[String], evidence_ids: &[String]) -> Vec<String> {
    let mut uris: Vec<String> = source_run_ids
        .iter()
        .map(|id| format!("cass-run://{}", id.trim()))
        .collect();
    uris.extend(
        evidence_ids
            .iter()
            .map(|id| format!("evidence://{}", id.trim())),
    );
    uris.retain(|uri| !uri.ends_with("://"));
    uris.sort();
    uris.dedup();
    uris
}

fn procedure_source_runs(evidence_uris: &[String]) -> Vec<String> {
    evidence_uris
        .iter()
        .filter_map(|uri| uri.strip_prefix("cass-run://").map(str::to_owned))
        .collect()
}

/// `cass-run://...` URIs record where a procedure came from (session/recorder
/// lineage). They are provenance, not verification evidence: they must not count
/// toward the promotion evidence threshold and must not be inspected as
/// verification fixtures (doing so spuriously fails promotion on a source-run id
/// that has no eval-fixture/repro-pack on disk). See bd-d67os.24.
fn is_procedure_provenance_uri(uri: &str) -> bool {
    uri.trim().starts_with("cass-run://")
}

/// The subset of stored evidence URIs that represent verifiable evidence
/// (eval fixtures, repro packs, claims, recorder runs) rather than source-run
/// provenance.
fn procedure_verification_evidence_uris(evidence_uris: &[String]) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    evidence_uris
        .iter()
        .filter(|uri| !is_procedure_provenance_uri(uri))
        // Imported ledgers may retain both a bare ID and its evidence:// URI.
        // They resolve to the same source and cannot count twice toward a
        // maturity threshold. Keep the original spelling in the report.
        .filter(|uri| {
            let source_id = uri.trim();
            seen.insert(
                source_id
                    .strip_prefix("evidence://")
                    .unwrap_or(source_id)
                    .to_owned(),
            )
        })
        .cloned()
        .collect()
}

fn initial_procedure_confidence(evidence_count: usize) -> f32 {
    (0.45 + 0.05 * evidence_count as f32).clamp(0.45, 0.75)
}

fn list_limit(limit: u32) -> u32 {
    if limit == 0 { 20 } else { limit }
}

fn storage_error(
    context: &'static str,
) -> impl Fn(crate::db::DbError) -> DomainError + Copy + 'static {
    move |error| DomainError::Storage {
        message: format!("{context}: {error}"),
        repair: Some("ee doctor --json".to_owned()),
    }
}

fn procedure_not_found(procedure_id: &str) -> DomainError {
    DomainError::NotFound {
        resource: "procedure".to_owned(),
        id: procedure_id.to_owned(),
        repair: Some("create or import a procedure record before using this command".to_owned()),
    }
}

fn usize_to_u32_saturating(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn u32_to_usize_saturating(value: u32) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Generate a short random ID.
fn generate_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        CreateEvidenceSpanInput, CreateRecorderRunInput, CreateSessionInput, CreateWorkspaceInput,
        DbConnection, EvidenceProducerKind, StoredAuditEntry,
    };
    use std::fs;

    type TestResult = Result<(), String>;

    fn procedure_record(status: &str) -> ProcedureRecord {
        ProcedureRecord::new(ProcedureDetail {
            procedure_id: "proc_test".to_owned(),
            title: "Stored procedure".to_owned(),
            summary: "Procedure loaded from explicit records.".to_owned(),
            status: status.to_owned(),
            step_count: 2,
            source_run_ids: vec!["run_1".to_owned()],
            evidence_ids: vec!["ev_1".to_owned()],
            created_at: "2026-05-01T10:00:00Z".to_owned(),
            updated_at: "2026-05-01T11:00:00Z".to_owned(),
            verified_at: None,
        })
        .with_steps(vec![
            ProcedureStepDetail {
                step_id: "step_1".to_owned(),
                sequence: 1,
                title: "Prepare".to_owned(),
                instruction: "Prepare explicit inputs.".to_owned(),
                command_hint: None,
                required: true,
            },
            ProcedureStepDetail {
                step_id: "step_2".to_owned(),
                sequence: 2,
                title: "Verify".to_owned(),
                instruction: "Inspect explicit evidence.".to_owned(),
                command_hint: Some("ee procedure verify proc_test --json".to_owned()),
                required: true,
            },
        ])
        .with_verification(VerificationDetail {
            status: ProcedureVerificationStatus::Pending.as_str().to_owned(),
            verified_at: None,
            verified_by: None,
            pass_count: 0,
            fail_count: 0,
        })
    }

    fn second_procedure_record(status: &str) -> ProcedureRecord {
        let mut record = procedure_record(status);
        record.procedure.procedure_id = "proc_other".to_owned();
        record.procedure.title = "Other stored procedure".to_owned();
        record.procedure.created_at = "2026-05-01T09:00:00Z".to_owned();
        record
    }

    fn verification_source(source_id: &str, result: &str) -> VerificationSourceResult {
        VerificationSourceResult {
            source_id: source_id.to_owned(),
            source_kind: "eval_fixture".to_owned(),
            result: result.to_owned(),
            step_results: vec![StepVerificationResult {
                step_id: "step_1".to_owned(),
                sequence: 1,
                result: result.to_owned(),
                expected: Some("explicit evidence expected".to_owned()),
                actual: Some(format!("explicit evidence {result}")),
            }],
            message: None,
        }
    }

    fn repro_pack_hash_payload(payload: &str) -> String {
        format!("blake3:{}", blake3::hash(payload.as_bytes()).to_hex())
    }

    fn repro_pack_artifact_entry(path: &str, payload: &str) -> serde_json::Value {
        json!({
            "path": path,
            "hash": repro_pack_hash_payload(payload),
            "size_bytes": u64::try_from(payload.len()).unwrap_or(u64::MAX),
            "required": true
        })
    }

    fn write_procedure_repro_pack(pack_dir: &Path) -> TestResult {
        fs::create_dir_all(pack_dir).map_err(|error| error.to_string())?;
        let env_json = r#"{"schema":"ee.repro_pack.env.v1","os":"linux","arch":"x86_64","captured_at":"2026-05-01T00:00:00Z","env_vars":{},"tool_versions":{"ee":"0.1.0"}}"#;
        let lock_json = r#"{"schema":"ee.repro_pack.lock.v1","lock_version":1,"locked_at":"2026-05-01T00:00:00Z","dependencies":[]}"#;
        let provenance_json = r#"{"schema":"ee.repro_pack.provenance.v1","sources":[],"events":[],"verifications":[],"updated_at":"2026-05-01T00:00:00Z"}"#;
        let manifest_json = serde_json::to_string(&json!({
            "schema": "ee.repro_pack.manifest.v1",
            "name": "procedure_repro_pack",
            "version": "1.0.0",
            "artifacts": [
                repro_pack_artifact_entry("env.json", env_json),
                repro_pack_artifact_entry("repro.lock", lock_json),
                repro_pack_artifact_entry("provenance.json", provenance_json)
            ],
            "created_at": "2026-05-01T00:00:00Z"
        }))
        .map_err(|error| error.to_string())?;

        fs::write(pack_dir.join("manifest.json"), manifest_json)
            .map_err(|error| error.to_string())?;
        fs::write(pack_dir.join("env.json"), env_json).map_err(|error| error.to_string())?;
        fs::write(pack_dir.join("repro.lock"), lock_json).map_err(|error| error.to_string())?;
        fs::write(pack_dir.join("provenance.json"), provenance_json)
            .map_err(|error| error.to_string())
    }

    fn write_json_presence_only_repro_pack(pack_dir: &Path) -> TestResult {
        fs::create_dir_all(pack_dir).map_err(|error| error.to_string())?;
        for file_name in ["env.json", "manifest.json", "repro.lock", "provenance.json"] {
            fs::write(pack_dir.join(file_name), "{}").map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn procedure_store_workspace() -> Result<PathBuf, String> {
        let mut payload = uuid::Uuid::now_v7().simple().to_string();
        payload.truncate(26);
        let workspace_id = format!("wsp_{payload}");
        let workspace = std::env::temp_dir().join(format!("ee-procedure-hssh-{payload}"));
        let ee_dir = workspace.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let connection =
            DbConnection::open_file(ee_dir.join("ee.db")).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace.display().to_string(),
                    name: Some("procedure hssh test".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(workspace)
    }

    fn procedure_store_connection(workspace: &Path) -> Result<(DbConnection, String), String> {
        let connection = DbConnection::open_file(workspace.join(".ee").join("ee.db"))
            .map_err(|error| error.to_string())?;
        let workspace_row = connection
            .get_workspace_by_path(&workspace.display().to_string())
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "workspace row missing".to_owned())?;
        Ok((connection, workspace_row.id))
    }

    fn procedure_lifecycle_fixture() -> Result<ProcedurePromoteOptions, String> {
        let workspace = procedure_store_workspace()?;
        let evidence_ids = ["pack_lifecycle_a", "pack_lifecycle_b"];
        for evidence_id in evidence_ids {
            write_procedure_repro_pack(
                &workspace
                    .join(".ee/procedure-verification/repro_pack")
                    .join(evidence_id),
            )?;
        }
        let proposal = propose_procedure(&ProcedureProposeOptions {
            workspace: workspace.clone(),
            title: "Audited release procedure".to_owned(),
            summary: Some("1. Verify the release artifacts before publishing.".to_owned()),
            evidence_ids: evidence_ids.into_iter().map(str::to_owned).collect(),
            dry_run: false,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        Ok(ProcedurePromoteOptions {
            workspace,
            procedure_id: proposal.procedure_id,
            to_maturity: Some("validated".to_owned()),
            dry_run: false,
            actor: Some("lifecycle-test".to_owned()),
            reason: Some("release evidence passed verification".to_owned()),
        })
    }

    #[derive(Debug, PartialEq)]
    struct ProcedureLifecycleSnapshot {
        procedure: StoredProcedure,
        events: Vec<StoredProcedureEvent>,
        audits: Vec<StoredAuditEntry>,
    }

    fn procedure_lifecycle_snapshot(
        workspace: &Path,
        procedure_id: &str,
    ) -> Result<ProcedureLifecycleSnapshot, String> {
        let (connection, workspace_id) = procedure_store_connection(workspace)?;
        let procedure = connection
            .get_procedure(&workspace_id, procedure_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "procedure row missing".to_owned())?;
        let events = connection
            .list_procedure_events(procedure_id)
            .map_err(|error| error.to_string())?;
        let audits = connection
            .list_audit_by_target("procedure", procedure_id, None)
            .map_err(|error| error.to_string())?;
        Ok(ProcedureLifecycleSnapshot {
            procedure,
            events,
            audits,
        })
    }

    fn assert_procedure_state_conflict(error: &DomainError) -> TestResult {
        let DomainError::PolicyDeniedWithDetails { details_json, .. } = error else {
            return Err(format!(
                "expected a procedure state conflict, got {error:?}"
            ));
        };
        let details: Value =
            serde_json::from_str(details_json).map_err(|error| error.to_string())?;
        assert_eq!(details["reasonCode"], "procedure_state_changed");
        assert_eq!(details["conflict"], true);
        Ok(())
    }

    fn insert_procedure_session(
        connection: &DbConnection,
        workspace_id: &str,
        session_id: &str,
    ) -> TestResult {
        connection
            .insert_session(
                session_id,
                &CreateSessionInput {
                    workspace_id: workspace_id.to_owned(),
                    cass_session_id: format!("cass-{session_id}"),
                    source_path: Some(format!("cass://{session_id}")),
                    agent_name: Some("procedure-test".to_owned()),
                    model: None,
                    started_at: Some("2026-05-01T00:00:00Z".to_owned()),
                    ended_at: None,
                    message_count: 1,
                    token_count: Some(16),
                    content_hash: format!("blake3:{session_id}"),
                    metadata_json: Some(r#"{"fixture":"procedure"}"#.to_owned()),
                },
            )
            .map_err(|error| error.to_string())
    }

    #[test]
    fn propose_creates_candidate() -> TestResult {
        let options = ProcedureProposeOptions {
            title: "Test procedure".to_owned(),
            summary: Some("A test summary".to_owned()),
            source_run_ids: vec!["run_1".to_owned()],
            dry_run: true,
            ..Default::default()
        };

        let report = propose_procedure(&options).map_err(|e| e.message())?;
        assert!(report.procedure_id.starts_with("proc_"));
        assert_eq!(report.status, "candidate");
        assert_eq!(report.source_run_count, 1);
        assert!(report.dry_run);
        Ok(())
    }

    #[test]
    fn propose_without_dry_run_reports_missing_store() -> TestResult {
        let options = ProcedureProposeOptions {
            title: "Test procedure".to_owned(),
            source_run_ids: vec!["run_1".to_owned()],
            dry_run: false,
            ..Default::default()
        };

        let Err(error) = propose_procedure(&options) else {
            return Err("non-dry-run proposal should require a procedure store".to_owned());
        };
        assert_eq!(error.code(), "storage");
        Ok(())
    }

    #[test]
    fn show_returns_not_found_without_explicit_record() -> TestResult {
        let options = ProcedureShowOptions {
            procedure_id: "proc_test".to_owned(),
            include_steps: true,
            include_verification: false,
            ..Default::default()
        };

        let Err(error) = show_procedure(&options) else {
            return Err("show should not fabricate a procedure".to_owned());
        };
        assert_eq!(error.code(), "not_found");
        Ok(())
    }

    #[test]
    fn show_from_records_includes_requested_sections() -> TestResult {
        let options = ProcedureShowOptions {
            procedure_id: "proc_test".to_owned(),
            include_steps: true,
            include_verification: true,
            ..Default::default()
        };
        let records = [procedure_record("candidate")];

        let report = show_procedure_from_records(&options, &records).map_err(|e| e.message())?;
        assert_eq!(report.procedure.procedure_id, "proc_test");
        assert_eq!(report.steps.len(), 2);
        assert!(report.verification.is_some());
        Ok(())
    }

    #[test]
    fn list_returns_empty_without_explicit_records() -> TestResult {
        let report = list_procedures(&ProcedureListOptions {
            limit: 10,
            ..Default::default()
        })
        .map_err(|e| e.message())?;

        assert_eq!(report.total_count, 0);
        assert_eq!(report.filtered_count, 0);
        assert!(report.procedures.is_empty());
        Ok(())
    }

    #[test]
    fn configured_store_owns_procedure_lifecycle_and_native_verification() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let decoy = propose_from_promotion_evidence(&workspace, Vec::new(), Vec::new())?;
        let (default_connection, workspace_id) = procedure_store_connection(&workspace)?;
        default_connection
            .close()
            .map_err(|error| error.to_string())?;
        let default_database = workspace.join(".ee/ee.db");
        let default_before = fs::read(&default_database).map_err(|error| error.to_string())?;
        let database_path = workspace.join(".ee/authority/procedures.db");
        fs::create_dir_all(workspace.join(".ee/authority")).map_err(|error| error.to_string())?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace.display().to_string(),
                    name: Some("configured procedure store".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        let evidence_id = insert_promotion_claim(&connection, &workspace_id, 1701)?;
        let run_id = "run_configured_procedure";
        insert_promotion_run(
            &connection,
            run_id,
            Some(&workspace_id),
            "completed",
            2,
            true,
        )?;
        connection.close().map_err(|error| error.to_string())?;
        let _user_cfg = crate::core::config_surface::install_test_user_config(
            &workspace,
            "[storage]\ndatabase_path = '.ee/authority/procedures.db'\n",
        )
        .map_err(|error| error.to_string())?;

        let options = propose_from_promotion_evidence(
            &workspace,
            vec![evidence_id.clone(), run_id.to_owned()],
            Vec::new(),
        )?;
        let before_preview = fs::read(&database_path).map_err(|error| error.to_string())?;
        let listed = list_procedures(&ProcedureListOptions {
            workspace: workspace.clone(),
            limit: 10,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert_eq!(listed.total_count, 1);
        assert_eq!(listed.procedures[0].procedure_id, options.procedure_id);
        assert!(matches!(
            show_procedure(&ProcedureShowOptions {
                workspace: workspace.clone(),
                procedure_id: decoy.procedure_id,
                ..Default::default()
            }),
            Err(DomainError::NotFound { .. })
        ));
        for (source_kind, source_id) in [
            ("claim_evidence", evidence_id.as_str()),
            ("recorder_run", run_id),
        ] {
            let verified = verify_procedure(&ProcedureVerifyOptions {
                workspace: workspace.clone(),
                procedure_id: options.procedure_id.clone(),
                source_kind: Some(source_kind.to_owned()),
                source_ids: vec![source_id.to_owned()],
                ..Default::default()
            })
            .map_err(|error| error.message())?;
            assert_eq!(verified.overall_result, "passed", "{source_kind}");
        }
        let preview = promote_procedure(&ProcedurePromoteOptions {
            dry_run: true,
            ..options.clone()
        })
        .map_err(|error| error.message())?;
        assert_eq!(preview.status, "dry_run");
        assert_eq!(preview.verification.pass_count, 2);
        assert_eq!(
            before_preview,
            fs::read(&database_path).map_err(|error| error.to_string())?
        );

        let promoted = promote_procedure(&options).map_err(|error| error.message())?;
        assert_eq!(promoted.status, "promoted");
        assert_eq!(promoted.to_status, "validated");
        assert!(promoted.audit.recorded);
        let exported = export_procedure(&ProcedureExportOptions {
            workspace: workspace.clone(),
            procedure_id: options.procedure_id.clone(),
            format: "json".to_owned(),
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert!(exported.content.contains(&options.procedure_id));
        assert!(exported.content.contains("validated"));
        let retired = retire_procedure(&ProcedureRetireOptions {
            workspace: workspace.clone(),
            procedure_id: options.procedure_id.clone(),
            reason: "replaced by a new verified procedure".to_owned(),
            actor: None,
        })
        .map_err(|error| error.message())?;
        assert_eq!(retired.status, "retired");
        let shown = show_procedure(&ProcedureShowOptions {
            workspace,
            procedure_id: options.procedure_id.clone(),
            include_steps: true,
            include_verification: true,
        })
        .map_err(|error| error.message())?;
        assert_eq!(shown.procedure.status, "retired");
        assert_eq!(shown.history.len(), 3);
        let connection =
            DbConnection::open_file_read_only(&database_path).map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .list_audit_by_target("procedure", &options.procedure_id, None)
                .map_err(|error| error.to_string())?
                .len(),
            3
        );
        connection.close().map_err(|error| error.to_string())?;
        assert_eq!(
            default_before,
            fs::read(&default_database).map_err(|error| error.to_string())?
        );
        Ok(())
    }

    #[test]
    fn procedure_store_resolution_never_falls_back_after_invalid_or_missing_configuration()
    -> TestResult {
        let workspace = procedure_store_workspace()?;
        let decoy = propose_from_promotion_evidence(&workspace, Vec::new(), Vec::new())?;
        let database_path = workspace.join(".ee/ee.db");
        let before = fs::read(&database_path).map_err(|error| error.to_string())?;
        for configured_path in ["", ".ee/missing-procedures.db"] {
            let _user_cfg = crate::core::config_surface::install_test_user_config(
                &workspace,
                &format!("[storage]\ndatabase_path = '{configured_path}'\n"),
            )
            .map_err(|error| error.to_string())?;
            let listed = list_procedures(&ProcedureListOptions {
                workspace: workspace.clone(),
                limit: 10,
                ..Default::default()
            });
            let shown = show_procedure(&ProcedureShowOptions {
                workspace: workspace.clone(),
                procedure_id: decoy.procedure_id.clone(),
                ..Default::default()
            });
            let proposed = propose_procedure(&ProcedureProposeOptions {
                workspace: workspace.clone(),
                title: "Must never reach the default store".to_owned(),
                ..Default::default()
            });
            if configured_path.is_empty() {
                assert!(matches!(listed, Err(DomainError::Configuration { .. })));
                assert!(matches!(shown, Err(DomainError::Configuration { .. })));
                assert!(matches!(proposed, Err(DomainError::Configuration { .. })));
            } else {
                assert!(
                    listed
                        .map_err(|error| error.message())?
                        .procedures
                        .is_empty()
                );
                assert!(matches!(shown, Err(DomainError::NotFound { .. })));
                assert!(matches!(proposed, Err(DomainError::Storage { .. })));
                assert!(!workspace.join(configured_path).exists());
            }
            assert_eq!(
                before,
                fs::read(&database_path).map_err(|error| error.to_string())?
            );
        }
        Ok(())
    }

    #[test]
    fn procedure_reads_and_promotion_preview_refuse_migration_without_changing_store() -> TestResult
    {
        let workspace = std::env::temp_dir()
            .join(format!("ee-procedure-read-schema-{}", uuid::Uuid::now_v7()))
            .join("operator's workspace");
        let database_path = workspace.join(".ee/ee.db");
        fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection
            .execute_raw("CREATE TABLE procedure_read_sentinel (value TEXT NOT NULL)")
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw("INSERT INTO procedure_read_sentinel VALUES ('preserve this store')")
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        let before = fs::read(&database_path).map_err(|error| error.to_string())?;
        let expected_repair = format!(
            "ee migrate run --workspace {} --database {} --json",
            crate::core::shell_quote_repair_arg(&workspace.to_string_lossy()),
            crate::core::shell_quote_repair_arg(&database_path.to_string_lossy()),
        );
        let procedure_id = "proc_read_schema";
        for (surface, result) in [
            (
                "list",
                list_procedures(&ProcedureListOptions {
                    workspace: workspace.clone(),
                    ..Default::default()
                })
                .map(|_| ()),
            ),
            (
                "show",
                show_procedure(&ProcedureShowOptions {
                    workspace: workspace.clone(),
                    procedure_id: procedure_id.to_owned(),
                    ..Default::default()
                })
                .map(|_| ()),
            ),
            (
                "export",
                export_procedure(&ProcedureExportOptions {
                    workspace: workspace.clone(),
                    procedure_id: procedure_id.to_owned(),
                    format: "markdown".to_owned(),
                    ..Default::default()
                })
                .map(|_| ()),
            ),
            (
                "promotion preview",
                promote_procedure(&ProcedurePromoteOptions {
                    workspace: workspace.clone(),
                    procedure_id: procedure_id.to_owned(),
                    dry_run: true,
                    ..Default::default()
                })
                .map(|_| ()),
            ),
        ] {
            match result {
                Err(DomainError::MigrationRequired { repair, .. }) => {
                    assert_eq!(
                        repair.as_deref(),
                        Some(expected_repair.as_str()),
                        "{surface}"
                    );
                }
                other => {
                    return Err(format!(
                        "{surface}: expected migration refusal, got {other:?}"
                    ));
                }
            }
        }
        // Evidence inspection reports a failed source instead of turning a
        // storage error into successful verification or a schema upgrade.
        for source_kind in ["claim_evidence", "recorder_run"] {
            for dry_run in [false, true] {
                let report = verify_procedure(&ProcedureVerifyOptions {
                    workspace: workspace.clone(),
                    procedure_id: procedure_id.to_owned(),
                    source_kind: Some(source_kind.to_owned()),
                    source_ids: vec!["unmigrated_source".to_owned()],
                    dry_run,
                    ..Default::default()
                })
                .map_err(|error| error.message())?;
                assert_eq!(report.overall_result, "failed", "{source_kind}");
                assert_eq!(report.fail_count, 1, "{source_kind}");
                let message = report.sources_checked[0]
                    .message
                    .as_deref()
                    .unwrap_or_default();
                assert!(
                    message.contains("migration is required"),
                    "{source_kind}: {message}"
                );
                assert!(
                    message.contains(&expected_repair),
                    "{source_kind}: {message}"
                );
            }
        }
        assert_eq!(
            before,
            fs::read(&database_path).map_err(|error| error.to_string())?
        );
        let connection =
            DbConnection::open_file_read_only(&database_path).map_err(|error| error.to_string())?;
        assert!(
            connection
                .needs_migration()
                .map_err(|error| error.to_string())?
        );
        assert_eq!(
            connection
                .count_table_rows("procedure_read_sentinel")
                .map_err(|error| error.to_string())?,
            1
        );
        connection.close().map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn procedure_read_store_preserves_migration_drift_and_names_the_addressed_store() -> TestResult
    {
        let workspace = procedure_store_workspace()?;
        let database_path = workspace.join(".ee/ee.db");
        let (connection, _) = procedure_store_connection(&workspace)?;
        connection
            .execute_raw(
                "UPDATE ee_schema_migrations SET checksum = 'blake3:drifted_checksum' WHERE version = 1",
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;
        let before = fs::read(&database_path).map_err(|error| error.to_string())?;
        let result = list_procedures(&ProcedureListOptions {
            workspace: workspace.clone(),
            ..Default::default()
        });
        match result {
            Err(DomainError::MigrationDrift { repair, .. }) => {
                let expected = format!(
                    "ee migrate status --workspace {} --database {} --json",
                    crate::core::shell_quote_repair_arg(&workspace.to_string_lossy()),
                    crate::core::shell_quote_repair_arg(&database_path.to_string_lossy()),
                );
                assert_eq!(repair.as_deref(), Some(expected.as_str()));
            }
            other => return Err(format!("expected typed migration drift, got {other:?}")),
        }
        assert_eq!(
            before,
            fs::read(&database_path).map_err(|error| error.to_string())?
        );
        Ok(())
    }

    #[test]
    fn procedure_read_store_enforces_read_only_while_current_procedures_remain_readable()
    -> TestResult {
        let options = procedure_lifecycle_fixture()?;
        let workspace = options.workspace.clone();
        let database_path = workspace.join(".ee/ee.db");
        let before = fs::read(&database_path).map_err(|error| error.to_string())?;
        let store = open_procedure_store(&workspace)
            .map_err(|error| error.message())?
            .ok_or("expected an initialized procedure store")?;
        assert_eq!(
            store.connection.mode(),
            crate::db::DatabaseOpenMode::ReadOnly
        );
        let error = store
            .connection
            .execute_raw("CREATE TABLE forbidden_procedure_read_write (value TEXT)")
            .expect_err("a procedure reader must reject writes");
        assert!(matches!(error, DbError::InvalidMode { .. }));
        drop(store);

        let shown = show_procedure(&ProcedureShowOptions {
            workspace: workspace.clone(),
            procedure_id: options.procedure_id.clone(),
            include_steps: true,
            include_verification: true,
        })
        .map_err(|error| error.message())?;
        assert_eq!(shown.procedure.procedure_id, options.procedure_id);
        assert!(!shown.history.is_empty());
        let listed = list_procedures(&ProcedureListOptions {
            workspace: workspace.clone(),
            limit: 10,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert_eq!(listed.total_count, 1);
        assert_eq!(listed.procedures[0].procedure_id, options.procedure_id);
        let exported = export_procedure(&ProcedureExportOptions {
            workspace: workspace.clone(),
            procedure_id: options.procedure_id.clone(),
            format: "markdown".to_owned(),
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert!(exported.content.contains(&shown.procedure.title));
        let preview = promote_procedure(&ProcedurePromoteOptions {
            dry_run: true,
            ..options
        })
        .map_err(|error| error.message())?;
        assert_eq!(preview.status, "dry_run");
        assert_eq!(
            before,
            fs::read(&database_path).map_err(|error| error.to_string())?
        );
        Ok(())
    }

    #[test]
    fn persisted_store_promotes_and_retires_with_history() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let evidence_id = "pack_release_log";
        let pack_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("repro_pack")
            .join(evidence_id);
        write_procedure_repro_pack(&pack_dir)?;
        let proposal = propose_procedure(&ProcedureProposeOptions {
            workspace: workspace.clone(),
            title: "Run release verification".to_owned(),
            summary: Some("1. Check formatting\n2. Run clippy through RCH".to_owned()),
            source_run_ids: vec!["run_release_001".to_owned()],
            evidence_ids: vec![evidence_id.to_owned()],
            dry_run: false,
        })
        .map_err(|error| error.message())?;
        assert_eq!(proposal.status, "provisional");

        let listed = list_procedures(&ProcedureListOptions {
            workspace: workspace.clone(),
            status_filter: Some("provisional".to_owned()),
            limit: 10,
            include_steps: false,
        })
        .map_err(|error| error.message())?;
        assert_eq!(listed.filtered_count, 1);
        assert_eq!(listed.procedures[0].procedure_id, proposal.procedure_id);

        let listed_by_status_alias = list_procedures(&ProcedureListOptions {
            workspace: workspace.clone(),
            status_filter: Some("candidate".to_owned()),
            limit: 10,
            include_steps: false,
        })
        .map_err(|error| error.message())?;
        assert_eq!(listed_by_status_alias.filtered_count, 1);
        assert_eq!(
            listed_by_status_alias.procedures[0].procedure_id,
            proposal.procedure_id
        );

        let promoted = promote_procedure(&ProcedurePromoteOptions {
            workspace: workspace.clone(),
            procedure_id: proposal.procedure_id.clone(),
            to_maturity: Some("validated".to_owned()),
            dry_run: false,
            actor: Some("BronzeTurtle".to_owned()),
            reason: Some("evidence threshold satisfied".to_owned()),
        })
        .map_err(|error| error.message())?;
        assert_eq!(promoted.status, "promoted");
        assert_eq!(promoted.to_status, "validated");
        assert!(promoted.audit.recorded);

        let retired = retire_procedure(&ProcedureRetireOptions {
            workspace: workspace.clone(),
            procedure_id: proposal.procedure_id.clone(),
            reason: "procedure drifted".to_owned(),
            actor: Some("BronzeTurtle".to_owned()),
        })
        .map_err(|error| error.message())?;
        assert_eq!(retired.status, "retired");

        let show = show_procedure(&ProcedureShowOptions {
            workspace,
            procedure_id: proposal.procedure_id,
            include_steps: true,
            include_verification: true,
        })
        .map_err(|error| error.message())?;
        assert_eq!(show.procedure.status, "retired");
        assert_eq!(show.steps.len(), 2);
        assert!(
            show.history
                .iter()
                .any(|event| event.event_type == "created")
        );
        assert!(
            show.history
                .iter()
                .any(|event| event.event_type == "promoted")
        );
        assert!(
            show.history
                .iter()
                .any(|event| event.event_type == "retired")
        );
        Ok(())
    }

    #[test]
    fn proposal_rolls_back_when_creation_history_or_audit_fails() -> TestResult {
        for table in ["procedure_events", "audit_log"] {
            let workspace = procedure_store_workspace()?;
            let (connection, _) = procedure_store_connection(&workspace)?;
            connection
                .execute_raw(&format!(
                    "CREATE TRIGGER reject_procedure_write BEFORE INSERT ON {table} \
                     BEGIN SELECT RAISE(ABORT, 'lifecycle write failure'); END"
                ))
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            let options = ProcedureProposeOptions {
                workspace: workspace.clone(),
                title: "Atomic proposal".to_owned(),
                summary: Some("Verify release artifacts.".to_owned()),
                evidence_ids: vec!["ev_release".to_owned()],
                dry_run: false,
                ..Default::default()
            };
            let Err(error) = propose_procedure(&options) else {
                return Err(format!(
                    "proposal should fail when {table} rejects its write"
                ));
            };
            assert!(error.message().contains("lifecycle write failure"));
            let (connection, _) = procedure_store_connection(&workspace)?;
            for surface in ["procedures", "procedure_events", "audit_log"] {
                assert_eq!(
                    connection
                        .count_table_rows(surface)
                        .map_err(|error| error.to_string())?,
                    0,
                    "failure in {table} must roll back {surface}"
                );
            }
            connection
                .execute_raw("DROP TRIGGER reject_procedure_write")
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            let proposal = propose_procedure(&options).map_err(|error| error.message())?;
            let after = procedure_lifecycle_snapshot(&workspace, &proposal.procedure_id)?;
            assert_eq!(after.events.len(), 1);
            assert_eq!(after.events[0].event_type, "created");
            assert_eq!(after.audits.len(), 1);
            assert_eq!(after.audits[0].action, audit_actions::PROCEDURE_CREATE);
            let (connection, _) = procedure_store_connection(&workspace)?;
            assert_eq!(
                connection
                    .count_table_rows("procedures")
                    .map_err(|error| error.to_string())?,
                1,
                "retry must not leave an orphaned first proposal"
            );
        }
        Ok(())
    }

    #[test]
    fn promotion_and_retirement_roll_back_if_required_audit_fails() -> TestResult {
        for action in [
            audit_actions::PROCEDURE_PROMOTE,
            audit_actions::PROCEDURE_RETIRE,
        ] {
            let options = procedure_lifecycle_fixture()?;
            if action == audit_actions::PROCEDURE_RETIRE {
                promote_procedure(&options).map_err(|error| error.message())?;
            }
            let retirement = ProcedureRetireOptions {
                workspace: options.workspace.clone(),
                procedure_id: options.procedure_id.clone(),
                reason: "release procedure was superseded".to_owned(),
                actor: Some("lifecycle-test".to_owned()),
            };
            let before = procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?;
            let (connection, _) = procedure_store_connection(&options.workspace)?;
            connection
                .execute_raw(&format!(
                    "CREATE TRIGGER reject_procedure_audit BEFORE INSERT ON audit_log \
                     WHEN NEW.action = '{action}' \
                     BEGIN SELECT RAISE(ABORT, 'lifecycle audit failure'); END"
                ))
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            let attempt = if action == audit_actions::PROCEDURE_PROMOTE {
                promote_procedure(&options).map(|_| ())
            } else {
                retire_procedure(&retirement).map(|_| ())
            };
            let Err(error) = attempt else {
                return Err(format!("{action} must fail when its required audit fails"));
            };
            assert!(error.message().contains("lifecycle audit failure"));
            assert_eq!(
                procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?,
                before,
                "{action} must restore all fields, history, and audit hashes"
            );
            let (connection, _) = procedure_store_connection(&options.workspace)?;
            connection
                .execute_raw("DROP TRIGGER reject_procedure_audit")
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            if action == audit_actions::PROCEDURE_PROMOTE {
                promote_procedure(&options).map_err(|error| error.message())?;
            } else {
                retire_procedure(&retirement).map_err(|error| error.message())?;
            }
            let after = procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?;
            assert_eq!(after.events.len(), before.events.len() + 1);
            assert_eq!(after.audits.len(), before.audits.len() + 1);
            assert_eq!(
                after.procedure.maturity,
                if action == audit_actions::PROCEDURE_PROMOTE {
                    "validated"
                } else {
                    "retired"
                }
            );
            let audit = after
                .audits
                .iter()
                .find(|audit| audit.action == action)
                .ok_or_else(|| format!("missing {action} audit after retry"))?;
            let details: Value =
                serde_json::from_str(audit.details.as_deref().ok_or("missing audit details")?)
                    .map_err(|error| error.to_string())?;
            assert_eq!(details["fromMaturity"], before.procedure.maturity);
            assert!(after.events.iter().any(|event| {
                details["eventId"] == event.id
                    && event.from_maturity.as_deref() == Some(before.procedure.maturity.as_str())
            }));
        }
        Ok(())
    }

    #[test]
    fn verified_promotion_cannot_resurrect_concurrent_retirement() -> TestResult {
        let options = procedure_lifecycle_fixture()?;
        let mut retired_snapshot = None;
        let result = promote_persisted_procedure_with_verifier(
            &options,
            &options.procedure_id,
            ProcedureMaturity::Validated,
            |workspace, procedure_id, evidence| {
                let report = verify_procedure_for_promotion(workspace, procedure_id, evidence)?;
                assert_eq!(report.overall_result, "passed");
                // This opens an independent writer. It must be able to finish
                // while the first promotion is still verifying its old state.
                retire_procedure(&ProcedureRetireOptions {
                    workspace: workspace.to_path_buf(),
                    procedure_id: procedure_id.to_owned(),
                    reason: "concurrent retirement must remain terminal".to_owned(),
                    actor: Some("independent-writer".to_owned()),
                })?;
                retired_snapshot = Some(
                    procedure_lifecycle_snapshot(workspace, procedure_id).map_err(|message| {
                        DomainError::Storage {
                            message,
                            repair: None,
                        }
                    })?,
                );
                Ok(report)
            },
        );
        let Err(error) = result else {
            return Err("a stale verified promotion must not resurrect retirement".to_owned());
        };
        assert_procedure_state_conflict(&error)?;
        let after = procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?;
        assert_eq!(Some(&after), retired_snapshot.as_ref());
        assert_eq!(after.procedure.maturity, "retired");
        assert!(after.procedure.retired_at.is_some());
        assert_eq!(
            after.procedure.retire_reason.as_deref(),
            Some("concurrent retirement must remain terminal")
        );
        assert!(
            after
                .events
                .iter()
                .all(|event| event.event_type != "promoted")
        );
        assert!(
            after
                .audits
                .iter()
                .all(|audit| audit.action != audit_actions::PROCEDURE_PROMOTE)
        );

        // The standalone database wrapper must also preserve terminal state.
        let (connection, workspace_id) = procedure_store_connection(&options.workspace)?;
        assert!(
            connection
                .promote_procedure_record(PromoteProcedureRecordInput {
                    workspace_id: &workspace_id,
                    procedure_id: &options.procedure_id,
                    to_maturity: "validated",
                    event_id: "pevt_forbidden_resurrection",
                    reason: None,
                    actor: None,
                    evidence_uris: &after.procedure.evidence_uris,
                })
                .map_err(|error| error.to_string())?
                .is_none()
        );
        assert_eq!(
            procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?,
            after
        );
        Ok(())
    }

    #[test]
    fn verified_promotion_rejects_changed_content_evidence_and_feedback() -> TestResult {
        for update in [
            "UPDATE procedures SET body = 'Changed release instructions' WHERE id = ?1",
            "UPDATE procedures SET evidence_uris_json = '[\"evidence://replacement\"]' WHERE id = ?1",
            "UPDATE procedures SET helpful_count = helpful_count + 1 WHERE id = ?1",
            "UPDATE procedures SET retired_at = '2026-11-13T00:00:00Z' WHERE id = ?1",
        ] {
            let options = procedure_lifecycle_fixture()?;
            let before = procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?;
            let mut changed_snapshot = None;
            let result = promote_persisted_procedure_with_verifier(
                &options,
                &options.procedure_id,
                ProcedureMaturity::Validated,
                |workspace, procedure_id, evidence| {
                    let report = verify_procedure_for_promotion(workspace, procedure_id, evidence)?;
                    assert_eq!(report.overall_result, "passed");
                    let (connection, _) =
                        procedure_store_connection(workspace).map_err(|message| {
                            DomainError::Storage {
                                message,
                                repair: None,
                            }
                        })?;
                    assert_eq!(
                        connection
                            .execute(
                                update,
                                &[sqlmodel_core::Value::Text(procedure_id.to_owned())]
                            )
                            .map_err(storage_error("failed to apply concurrent fixture update"))?,
                        1
                    );
                    changed_snapshot = Some(
                        procedure_lifecycle_snapshot(workspace, procedure_id).map_err(
                            |message| DomainError::Storage {
                                message,
                                repair: None,
                            },
                        )?,
                    );
                    Ok(report)
                },
            );
            let Err(error) = result else {
                return Err(format!("promotion must reject changed state: {update}"));
            };
            assert_procedure_state_conflict(&error)?;
            let after = procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?;
            assert_eq!(Some(&after), changed_snapshot.as_ref());
            // Deliberately unchanged timestamps and maturity prove that the
            // comparison protects the verified contents, not just a status.
            assert_eq!(after.procedure.maturity, before.procedure.maturity);
            assert_eq!(after.procedure.updated_at, before.procedure.updated_at);
            assert_eq!(after.events, before.events);
            assert_eq!(after.audits, before.audits);
            assert!(after.procedure.last_promoted_at.is_none());
        }
        Ok(())
    }

    #[test]
    fn unchanged_mature_procedure_can_be_revalidated() -> TestResult {
        let mut options = procedure_lifecycle_fixture()?;
        options.to_maturity = Some("mature".to_owned());
        promote_procedure(&options).map_err(|error| error.message())?;
        let report = promote_procedure(&options).map_err(|error| error.message())?;
        assert_eq!(report.from_status, "mature");
        assert_eq!(report.to_status, "mature");
        let after = procedure_lifecycle_snapshot(&options.workspace, &options.procedure_id)?;
        assert_eq!(after.events.len(), 3);
        assert_eq!(after.audits.len(), 3);
        assert_eq!(after.procedure.maturity, "mature");
        assert!(after.procedure.last_validated_at.is_some());
        Ok(())
    }

    #[test]
    fn learn_promote_blocks_below_evidence_threshold_and_preserves_maturity() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let proposal = propose_procedure(&ProcedureProposeOptions {
            workspace: workspace.clone(),
            title: "Run release verification".to_owned(),
            summary: Some("1. Check formatting\n2. Run clippy through RCH".to_owned()),
            source_run_ids: vec!["run_release_001".to_owned()],
            evidence_ids: vec!["ev_missing".to_owned()],
            dry_run: false,
        })
        .map_err(|error| error.message())?;

        let Err(error) = promote_procedure(&ProcedurePromoteOptions {
            workspace: workspace.clone(),
            procedure_id: proposal.procedure_id.clone(),
            to_maturity: Some("mature".to_owned()),
            dry_run: false,
            actor: Some("BronzeTurtle".to_owned()),
            reason: Some("mature promotion needs more evidence".to_owned()),
        }) else {
            return Err("promotion should fail below the mature evidence threshold".to_owned());
        };

        assert_eq!(error.code(), "policy_denied");
        let message = error.message();
        assert!(
            message.contains("requires at least 2 evidence URI(s)"),
            "policy denial should explain the evidence-count gate: {message}"
        );

        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let stored = connection
            .get_procedure(&workspace_id, &proposal.procedure_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "procedure row missing after failed promotion".to_owned())?;
        assert_eq!(stored.maturity, ProcedureMaturity::Provisional.as_str());
        assert!(
            stored.last_validated_at.is_none(),
            "failed promotion must not stamp validation time"
        );

        let show = show_procedure(&ProcedureShowOptions {
            workspace,
            procedure_id: proposal.procedure_id,
            include_steps: false,
            include_verification: true,
        })
        .map_err(|error| error.message())?;
        assert_eq!(
            show.procedure.status,
            ProcedureMaturity::Provisional.as_str()
        );
        assert!(
            show.history
                .iter()
                .all(|event| event.event_type != "promoted"),
            "failed promotion must not record a promoted history event"
        );
        Ok(())
    }

    #[test]
    fn list_filters_by_status() -> TestResult {
        let options = ProcedureListOptions {
            status_filter: Some("verified".to_owned()),
            limit: 10,
            ..Default::default()
        };
        let records = [
            procedure_record("candidate"),
            second_procedure_record("verified"),
        ];

        let report = list_procedures_from_records(&options, &records).map_err(|e| e.message())?;
        assert_eq!(report.total_count, 2);
        assert_eq!(report.filtered_count, 1);
        assert!(report.procedures.iter().all(|p| p.status == "verified"));
        Ok(())
    }

    #[test]
    fn list_filters_by_persisted_maturity_alias() -> TestResult {
        let options = ProcedureListOptions {
            status_filter: Some("validated".to_owned()),
            limit: 10,
            ..Default::default()
        };
        let records = [
            procedure_record("provisional"),
            second_procedure_record("verified"),
        ];

        let report = list_procedures_from_records(&options, &records).map_err(|e| e.message())?;
        assert_eq!(report.total_count, 2);
        assert_eq!(report.filtered_count, 1);
        assert_eq!(report.procedures[0].procedure_id, "proc_other");
        assert_eq!(report.procedures[0].status, "verified");
        Ok(())
    }

    #[test]
    fn list_rejects_unknown_status_filter() -> TestResult {
        let options = ProcedureListOptions {
            status_filter: Some("approved".to_owned()),
            limit: 10,
            ..Default::default()
        };

        let Err(error) = list_procedures_from_records(&options, &[]) else {
            return Err("unknown procedure list status should be rejected".to_owned());
        };
        match error {
            DomainError::Usage { message, repair } => {
                assert!(message.contains("invalid procedure status filter"));
                assert!(
                    repair
                        .as_deref()
                        .is_some_and(|repair| repair.contains("--status candidate"))
                );
            }
            other => return Err(format!("expected usage error, got {other:?}")),
        }
        Ok(())
    }

    #[test]
    fn export_returns_not_found_without_explicit_record() -> TestResult {
        let options = ProcedureExportOptions {
            procedure_id: "proc_test".to_owned(),
            format: "markdown".to_owned(),
            ..Default::default()
        };

        let Err(error) = export_procedure(&options) else {
            return Err("export should not fabricate a procedure".to_owned());
        };
        assert_eq!(error.code(), "not_found");
        Ok(())
    }

    #[test]
    fn export_markdown_format_contains_steps_and_provenance() -> TestResult {
        let options = ProcedureExportOptions {
            procedure_id: "proc_test".to_owned(),
            format: "markdown".to_owned(),
            ..Default::default()
        };
        let records = [procedure_record("candidate")];

        let report = export_procedure_from_records(&options, &records).map_err(|e| e.message())?;
        assert_eq!(report.format, "markdown");
        assert_eq!(report.artifact_kind, "procedure_markdown");
        assert!(report.content_length > 0);
        assert!(report.content.contains("# Stored procedure"));
        assert!(report.content.contains("## Steps"));
        assert!(report.content.contains("## Provenance"));
        assert!(report.content_hash.starts_with("blake3:"));
        assert_eq!(report.redaction_status, "not_required");
        Ok(())
    }

    #[test]
    fn export_public_artifacts_redact_sensitive_evidence_refs() -> TestResult {
        let mut record = procedure_record("candidate");
        let source_ref =
            "/Users/alice/private/cass/session.jsonl?api_key=sk-FAKEabc123def456ghi789";
        let evidence_ref =
            "evidence:///Volumes/Secret/procedure/proof.json?token=ghp_FAKEabc123def456ghi7890";
        record.procedure.source_run_ids = vec![source_ref.to_owned()];
        record.procedure.evidence_ids = vec![evidence_ref.to_owned()];

        for format in ["markdown", "playbook", "json", "skill-capsule"] {
            let report = export_procedure_from_records(
                &ProcedureExportOptions {
                    procedure_id: "proc_test".to_owned(),
                    format: format.to_owned(),
                    ..Default::default()
                },
                &[record.clone()],
            )
            .map_err(|e| e.message())?;

            assert_eq!(report.redaction_status, "standard", "{format}");
            assert!(report.content.contains("[REDACTED_PATH]"), "{format}");
            assert!(report.content.contains("[REDACTED:"), "{format}");
            assert!(!report.content.contains(source_ref), "{format}");
            assert!(!report.content.contains(evidence_ref), "{format}");
            assert!(!report.content.contains("/Users/alice"), "{format}");
            assert!(!report.content.contains("/Volumes/Secret"), "{format}");
            assert!(!report.content.contains("sk-FAKE"), "{format}");
            assert!(!report.content.contains("ghp_FAKE"), "{format}");
        }

        assert_eq!(record.procedure.source_run_ids, vec![source_ref.to_owned()]);
        assert_eq!(record.procedure.evidence_ids, vec![evidence_ref.to_owned()]);
        Ok(())
    }

    #[test]
    fn export_scans_each_public_text_field_across_all_formats() -> TestResult {
        let secret = format!("ghp_{}", "e1a9C2d8".repeat(6));
        for field in [
            "procedure_id",
            "title",
            "summary",
            "status",
            "created_at",
            "updated_at",
            "verified_at",
            "source_run_id",
            "evidence_id",
            "step_id",
            "step_title",
            "instruction",
            "command_hint",
        ] {
            let mut record = procedure_record("candidate");
            let target = match field {
                "procedure_id" => &mut record.procedure.procedure_id,
                "title" => &mut record.procedure.title,
                "summary" => &mut record.procedure.summary,
                "status" => &mut record.procedure.status,
                "created_at" => &mut record.procedure.created_at,
                "updated_at" => &mut record.procedure.updated_at,
                "verified_at" => record.procedure.verified_at.get_or_insert_with(String::new),
                "source_run_id" => &mut record.procedure.source_run_ids[0],
                "evidence_id" => &mut record.procedure.evidence_ids[0],
                "step_id" => &mut record.steps[0].step_id,
                "step_title" => &mut record.steps[0].title,
                "instruction" => &mut record.steps[0].instruction,
                "command_hint" => record.steps[0].command_hint.get_or_insert_with(String::new),
                _ => unreachable!("fixed public-field inventory"),
            };
            // Fused labels exercise the shared scanner's identifier boundary,
            // not just standalone tokens after whitespace or `api_key=`.
            *target = format!("{field}-{secret}");
            let before = serde_json::to_value(&record).map_err(|error| error.to_string())?;
            let (projected, redacted) =
                public_procedure_export_snapshot(&ProcedureExportSnapshot {
                    procedure: record.procedure.clone(),
                    steps: record.steps.clone(),
                });
            assert!(
                redacted,
                "{field} must mark the public projection as redacted"
            );
            let projected = json!({ "procedure": projected.procedure, "steps": projected.steps });
            assert!(
                !projected.to_string().contains(&secret),
                "{field} must be redacted from the shared public projection"
            );
            for format in ["markdown", "playbook", "json", "skill-capsule"] {
                let report = export_procedure_from_records(
                    &ProcedureExportOptions {
                        procedure_id: record.procedure.procedure_id.clone(),
                        format: format.to_owned(),
                        ..Default::default()
                    },
                    std::slice::from_ref(&record),
                )
                .map_err(|error| error.message())?;
                let serialized =
                    serde_json::to_string(&report).map_err(|error| error.to_string())?;
                assert!(
                    !serialized.contains(&secret),
                    "{field} leaked through the {format} artifact or report"
                );
                // Export replaces updated_at with the fresh export timestamp
                // before projection, so that input value is never emitted.
                let expected_redaction = if field == "updated_at" {
                    "not_required"
                } else {
                    "standard"
                };
                assert_eq!(
                    report.redaction_status, expected_redaction,
                    "{field}: {format}"
                );
                assert_eq!(report.content_length, report.content.len());
                assert_eq!(
                    report.content_hash,
                    format!(
                        "blake3:{}",
                        blake3::hash(report.content.as_bytes()).to_hex()
                    )
                );
            }
            assert!(
                serde_json::to_value(&record).map_err(|error| error.to_string())? == before,
                "export must not mutate its source record"
            );
        }
        Ok(())
    }

    #[test]
    fn export_preserves_nonsecret_procedure_guidance_across_all_formats() -> TestResult {
        let mut record = procedure_record("validated");
        let command = "/usr/local/bin/ee procedure verify proc_test --json";
        record.procedure.summary = format!("Run {command} and review the retained evidence.");
        record.steps[0].instruction = record.procedure.summary.clone();
        record.steps[0].command_hint = Some(command.to_owned());
        record.procedure.verified_at = Some("2026-05-01T11:00:00Z".to_owned());
        let snapshot = ProcedureExportSnapshot {
            procedure: record.procedure.clone(),
            steps: record.steps.clone(),
        };
        let (projected, redacted) = public_procedure_export_snapshot(&snapshot);
        assert!(!redacted);
        assert_eq!(
            serde_json::to_value(&projected.procedure).map_err(|error| error.to_string())?,
            serde_json::to_value(&snapshot.procedure).map_err(|error| error.to_string())?
        );
        assert_eq!(
            serde_json::to_value(&projected.steps).map_err(|error| error.to_string())?,
            serde_json::to_value(&snapshot.steps).map_err(|error| error.to_string())?
        );
        for format in ["markdown", "playbook", "json", "skill-capsule"] {
            let report = export_procedure_from_records(
                &ProcedureExportOptions {
                    procedure_id: record.procedure.procedure_id.clone(),
                    format: format.to_owned(),
                    ..Default::default()
                },
                std::slice::from_ref(&record),
            )
            .map_err(|error| error.message())?;
            assert_eq!(report.redaction_status, "not_required", "{format}");
            assert_eq!(report.procedure_id, "proc_test");
            assert!(report.content.contains(command), "{format}");
            assert!(!report.content.contains("[REDACTED"), "{format}");
        }
        Ok(())
    }

    #[test]
    fn export_redacts_legacy_persisted_procedure_before_writing_artifacts() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let secret = format!("ghp_{}", "f2b8D3e9".repeat(6));
        let stored = connection
            .insert_procedure(
                "proc_legacy_export",
                &CreateProcedureInput {
                    workspace_id: workspace_id.clone(),
                    name: format!("Release credential {secret}"),
                    body: format!("1. Authenticate with bearer {secret}\n2. Run ee status --json"),
                    level: "procedural".to_owned(),
                    maturity: "provisional".to_owned(),
                    confidence: 0.5,
                    utility: 0.5,
                    importance: 0.6,
                    evidence_uris: vec!["evidence://release-check".to_owned()],
                    created_at: Some("2026-05-01T10:00:00Z".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        for format in ["markdown", "playbook", "json", "skill-capsule"] {
            let path = workspace.join(format!("public-procedure-{format}.txt"));
            let report = export_procedure(&ProcedureExportOptions {
                workspace: workspace.clone(),
                procedure_id: stored.id.clone(),
                format: format.to_owned(),
                output_path: Some(path.clone()),
            })
            .map_err(|error| error.message())?;
            let written = fs::read_to_string(path).map_err(|error| error.to_string())?;
            assert!(
                !written.contains(&secret),
                "{format} file leaked a credential"
            );
            assert!(
                written == report.content,
                "{format} file differs from report"
            );
            assert_eq!(report.redaction_status, "standard", "{format}");
            assert!(written.contains("ee status --json"), "{format}");
            assert_eq!(report.content_length, written.len());
            assert_eq!(
                report.content_hash,
                format!("blake3:{}", blake3::hash(written.as_bytes()).to_hex())
            );
        }
        let after = connection
            .get_procedure(&workspace_id, &stored.id)
            .map_err(|error| error.to_string())?;
        assert!(
            after.as_ref() == Some(&stored),
            "export changed the stored procedure"
        );
        Ok(())
    }

    #[test]
    fn export_markdown_and_skill_capsule_escape_adversarial_content() -> TestResult {
        let mut record = procedure_record("candidate");
        record.procedure.title =
            "Stored [title-link](javascript:alert(1)) <strong>html</strong>".to_owned();
        record.procedure.summary =
            "Summary with [summary-link](javascript:alert(2)) <script>bad()</script>".to_owned();
        record.procedure.source_run_ids =
            vec!["run`1 [source-link](javascript:alert(3))".to_owned()];
        record.steps[0].title = "Prepare `unsafe` [step-link](javascript:alert(4))".to_owned();
        record.steps[0].instruction =
            "Do not break out:\n```\n# injected\n```\n<iframe src=x>".to_owned();
        record.steps[0].command_hint = Some("echo `safe`\n--flag".to_owned());

        let markdown_options = ProcedureExportOptions {
            procedure_id: "proc_test".to_owned(),
            format: "markdown".to_owned(),
            ..Default::default()
        };
        let markdown_report = export_procedure_from_records(&markdown_options, &[record.clone()])
            .map_err(|e| e.message())?;

        // Bead bd-17c65.8.1 (H1) — spec-minimal escapes. Brackets and
        // backticks still escape (the security boundary); HTML chars
        // still become entities. Mid-text `-`, `(`, `)` no longer
        // escape because they aren't markdown syntax outside link
        // destinations.
        assert!(markdown_report.content.contains(
            "# Stored \\[title-link\\](javascript:alert(1)) &lt;strong&gt;html&lt;/strong&gt;"
        ));
        assert!(markdown_report.content.contains(
            "Summary with \\[summary-link\\](javascript:alert(2)) &lt;script&gt;bad()&lt;/script&gt;"
        ));
        assert!(
            markdown_report
                .content
                .contains("Prepare \\`unsafe\\` \\[step-link\\](javascript:alert(4))")
        );
        assert!(markdown_report.content.contains("\\`\\`\\`"));
        assert!(
            markdown_report
                .content
                .contains("Command: ``echo `safe` --flag``")
        );
        assert!(
            !markdown_report.content.contains("[title-link](javascript")
                && !markdown_report
                    .content
                    .contains("[summary-link](javascript")
                && !markdown_report.content.contains("[step-link](javascript")
                && !markdown_report.content.contains("<script>bad()</script>")
                && !markdown_report.content.contains("<iframe src=x>")
        );

        let capsule_options = ProcedureExportOptions {
            procedure_id: "proc_test".to_owned(),
            format: "skill-capsule".to_owned(),
            ..Default::default()
        };
        let capsule_report =
            export_procedure_from_records(&capsule_options, &[record]).map_err(|e| e.message())?;

        // H1: brackets escape; `-`, `(`, `)` mid-text do not.
        assert!(
            capsule_report
                .content
                .contains("\\[title-link\\](javascript:alert(1))")
        );
        assert!(
            !capsule_report.content.contains("[title-link](javascript")
                && !capsule_report.content.contains("[step-link](javascript")
                && !capsule_report.content.contains("<iframe src=x>")
        );
        Ok(())
    }

    #[test]
    fn export_playbook_format_is_yaml_like() -> TestResult {
        let options = ProcedureExportOptions {
            procedure_id: "proc_test".to_owned(),
            format: "playbook".to_owned(),
            ..Default::default()
        };
        let records = [procedure_record("candidate")];

        let report = export_procedure_from_records(&options, &records).map_err(|e| e.message())?;
        assert_eq!(report.format, "playbook");
        assert_eq!(report.artifact_kind, "procedure_playbook");
        assert!(
            report
                .content
                .contains("schema: \"ee.procedure.playbook.v1\"")
        );
        assert!(report.content.contains("steps:"));
        assert!(report.content.contains("source_run_ids:"));
        Ok(())
    }

    #[test]
    fn export_skill_capsule_is_render_only() -> TestResult {
        let options = ProcedureExportOptions {
            procedure_id: "proc_test".to_owned(),
            format: "skill-capsule".to_owned(),
            ..Default::default()
        };
        let records = [procedure_record("candidate")];

        let report = export_procedure_from_records(&options, &records).map_err(|e| e.message())?;
        assert_eq!(report.format, "skill_capsule");
        assert_eq!(report.artifact_kind, "skill_capsule");
        assert_eq!(report.install_mode.as_deref(), Some("render_only"));
        assert!(report.content.contains("schema: \"ee.skill_capsule.v1\""));
        assert!(report.content.contains("install_mode: \"render_only\""));
        assert!(report.content.contains("This capsule is render-only"));
        assert_eq!(report.warnings.len(), 2);
        Ok(())
    }

    #[test]
    fn export_rejects_unknown_format() -> TestResult {
        let options = ProcedureExportOptions {
            procedure_id: "proc_export".to_owned(),
            format: "zip".to_owned(),
            ..Default::default()
        };

        let Err(error) = export_procedure(&options) else {
            return Err("unknown format should fail".to_owned());
        };
        assert_eq!(error.code(), "usage");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn export_rejects_symlinked_output_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let real_output_dir = temp.path().join("real-output");
        fs::create_dir_all(&real_output_dir).map_err(|error| error.to_string())?;
        symlink(&real_output_dir, temp.path().join("linked-output"))
            .map_err(|error| error.to_string())?;
        let options = ProcedureExportOptions {
            workspace: PathBuf::new(),
            procedure_id: "proc_test".to_owned(),
            format: "markdown".to_owned(),
            output_path: Some(temp.path().join("linked-output").join("procedure.md")),
        };

        let error = export_procedure_from_records(&options, &[procedure_record("candidate")])
            .expect_err("symlinked output parent should reject export");
        assert_eq!(error.code(), "storage");
        assert!(
            error.message().contains("symlinked path component"),
            "unexpected symlink error: {}",
            error.message()
        );
        assert!(
            !real_output_dir.join("procedure.md").exists(),
            "export must not write through symlinked output parent"
        );
        Ok(())
    }

    #[test]
    fn export_rejects_non_regular_output_path() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let output_path = temp.path().join("procedure.md");
        fs::create_dir(&output_path).map_err(|error| error.to_string())?;
        let options = ProcedureExportOptions {
            workspace: PathBuf::new(),
            procedure_id: "proc_test".to_owned(),
            format: "markdown".to_owned(),
            output_path: Some(output_path.clone()),
        };

        let error = export_procedure_from_records(&options, &[procedure_record("candidate")])
            .expect_err("non-regular output path should reject export");
        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("not a regular file"),
            "unexpected non-regular output error: {}",
            error.message()
        );
        assert!(
            output_path.is_dir(),
            "export must leave the non-regular output path untouched"
        );
        Ok(())
    }

    #[test]
    fn export_rejects_existing_temp_output_without_truncating() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let output_path = temp.path().join("procedure.md");
        let temp_path =
            procedure_export_temp_path(&output_path).map_err(|error| error.message())?;
        fs::write(&temp_path, "stale export temp").map_err(|error| error.to_string())?;
        let options = ProcedureExportOptions {
            workspace: PathBuf::new(),
            procedure_id: "proc_test".to_owned(),
            format: "markdown".to_owned(),
            output_path: Some(output_path.clone()),
        };

        let error = export_procedure_from_records(&options, &[procedure_record("candidate")])
            .expect_err("existing temp output should reject export");

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("temp path"),
            "unexpected temp output error: {}",
            error.message()
        );
        assert!(
            !output_path.exists(),
            "export must not publish final output when temp exists"
        );
        let stale_temp = fs::read_to_string(&temp_path).map_err(|error| error.to_string())?;
        assert_eq!(stale_temp, "stale export temp");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn export_publish_rechecks_temp_symlink_before_rename() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let output_path = temp.path().join("procedure.md");
        let temp_path =
            procedure_export_temp_path(&output_path).map_err(|error| error.message())?;
        let outside_file = temp.path().join("outside-procedure.md");
        fs::write(&outside_file, "outside content").map_err(|error| error.to_string())?;
        symlink(&outside_file, &temp_path).map_err(|error| error.to_string())?;

        let error = publish_procedure_export_temp_file(&temp_path, &output_path)
            .expect_err("symlinked procedure export temp should be rejected before rename");

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("not a regular file"),
            "unexpected temp symlink error: {}",
            error.message()
        );
        assert!(
            !output_path.exists(),
            "export must not publish a swapped temp symlink as the final output"
        );
        assert_eq!(
            fs::read_to_string(&outside_file).map_err(|error| error.to_string())?,
            "outside content",
            "export publish must not modify the symlink target"
        );
        assert!(
            fs::symlink_metadata(&temp_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "swapped temp symlink should remain untouched"
        );
        Ok(())
    }

    #[test]
    fn promote_dry_run_returns_not_found_without_record() -> TestResult {
        let options = ProcedurePromoteOptions {
            procedure_id: "proc_promote".to_owned(),
            dry_run: true,
            actor: Some("MistySalmon".to_owned()),
            reason: Some("Verified enough to promote".to_owned()),
            ..Default::default()
        };

        let Err(error) = promote_procedure(&options) else {
            return Err("promotion should require a stored procedure".to_owned());
        };
        assert_eq!(error.code(), "not_found");
        Ok(())
    }

    #[test]
    fn promote_without_dry_run_is_policy_denied() -> TestResult {
        let options = ProcedurePromoteOptions {
            procedure_id: "proc_promote".to_owned(),
            dry_run: false,
            ..Default::default()
        };

        let Err(error) = promote_procedure(&options) else {
            return Err("non-dry-run promotion should require a store".to_owned());
        };
        assert_eq!(error.code(), "storage");
        assert!(error.repair().unwrap_or_default().contains("ee init"));
        Ok(())
    }

    #[test]
    fn promote_dry_run_blocks_declaration_only_eval_fixture_evidence() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let fixture_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("eval_fixture");
        fs::create_dir_all(&fixture_dir).map_err(|error| error.to_string())?;
        fs::write(
            fixture_dir.join("fixture_decl_only.json"),
            r#"{"schema":"ee.eval_fixture.v1","fixture_id":"fixture_decl_only","coverage_state":"implemented","command_sequence":[{"step":1,"expected_exit_code":0,"stdout_schema":"ee.response.v2"}]}"#,
        )
        .map_err(|error| error.to_string())?;
        let proposal = propose_procedure(&ProcedureProposeOptions {
            workspace: workspace.clone(),
            title: "Run release verification".to_owned(),
            summary: Some(
                "1. Run the declared eval fixture\n2. Inspect runner evidence".to_owned(),
            ),
            evidence_ids: vec!["fixture_decl_only".to_owned()],
            dry_run: false,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        let promotion = promote_procedure(&ProcedurePromoteOptions {
            workspace,
            procedure_id: proposal.procedure_id,
            to_maturity: Some("validated".to_owned()),
            dry_run: true,
            actor: Some("cod_2".to_owned()),
            reason: Some("declaration-only evidence should not promote".to_owned()),
        })
        .map_err(|error| error.message())?;

        assert_eq!(promotion.status, "blocked");
        assert_eq!(promotion.verification.overall_result, "skipped");
        assert_eq!(promotion.verification.pass_count, 0);
        assert_eq!(promotion.verification.skip_count, 1);
        assert!(
            promotion
                .planned_effects
                .iter()
                .all(|effect| !effect.would_write),
            "declaration-only eval fixture evidence must not enable promotion writes"
        );
        Ok(())
    }

    #[test]
    fn verify_without_explicit_results_does_not_pass() -> TestResult {
        let options = ProcedureVerifyOptions {
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            dry_run: false,
            ..Default::default()
        };

        let report = verify_procedure(&options).map_err(|e| e.message())?;
        assert!(report.verification_id.starts_with("ver_"));
        assert_eq!(report.status, "pending");
        assert_eq!(report.overall_result, "skipped");
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.fail_count, 0);
        assert!(report.sources_checked.is_empty());
        Ok(())
    }

    #[test]
    fn verify_dry_run_does_not_record() -> TestResult {
        let options = ProcedureVerifyOptions {
            procedure_id: "proc_test".to_owned(),
            dry_run: true,
            ..Default::default()
        };

        let report = verify_procedure(&options).map_err(|e| e.message())?;
        assert!(report.dry_run);
        Ok(())
    }

    #[test]
    fn verify_fails_missing_named_sources() -> TestResult {
        let options = ProcedureVerifyOptions {
            procedure_id: "proc_test".to_owned(),
            source_ids: vec!["src_001".to_owned(), "src_002".to_owned()],
            ..Default::default()
        };

        let report = verify_procedure(&options).map_err(|e| e.message())?;
        assert_eq!(report.sources_checked.len(), 2);
        assert!(
            report
                .sources_checked
                .iter()
                .any(|s| s.source_id == "src_001")
        );
        assert!(report.sources_checked.iter().all(|s| s.result == "failed"));
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.fail_count, 2);
        assert_eq!(report.overall_result, "failed");
        Ok(())
    }

    #[test]
    fn verify_inspects_repository_eval_fixture_by_id() -> TestResult {
        let options = ProcedureVerifyOptions {
            workspace: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fx.release_failure.v1".to_owned()],
            dry_run: true,
            ..Default::default()
        };

        let report = verify_procedure(&options).map_err(|error| error.message())?;
        assert_eq!(report.overall_result, "skipped");
        assert_eq!(report.status, "pending");
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.skip_count, 1);
        assert_eq!(report.fail_count, 0);
        assert_eq!(report.sources_checked[0].source_id, "fx.release_failure.v1");
        assert_eq!(report.sources_checked[0].result, "skipped");
        assert!(!report.sources_checked[0].step_results.is_empty());
        assert!(
            report.sources_checked[0]
                .step_results
                .iter()
                .all(|step| step.result == "skipped"),
            "declaration-only eval fixture steps must not pass"
        );
        Ok(())
    }

    #[test]
    fn verify_eval_fixture_declarations_without_runner_evidence_are_pending() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let fixture_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("eval_fixture");
        fs::create_dir_all(&fixture_dir).map_err(|error| error.to_string())?;
        fs::write(
            fixture_dir.join("fixture_decl_only.json"),
            r#"{"schema":"ee.eval_fixture.v1","fixture_id":"fixture_decl_only","coverage_state":"implemented","command_sequence":[{"step":1,"expected_exit_code":0,"stdout_schema":"ee.response.v2"}]}"#,
        )
        .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fixture_decl_only".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "pending");
        assert_eq!(report.overall_result, "skipped");
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.skip_count, 1);
        assert_eq!(report.sources_checked[0].result, "skipped");
        assert_eq!(report.sources_checked[0].step_results[0].result, "skipped");
        assert!(
            report.sources_checked[0].message.as_deref().is_some_and(
                |message| message.contains("does not include executed runner evidence")
            ),
            "expected declaration-only repair message, got {:?}",
            report.sources_checked[0].message
        );
        Ok(())
    }

    #[test]
    fn verify_eval_fixture_runner_reports_are_explicit_execution_evidence() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let fixture_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("eval_fixture");
        fs::create_dir_all(&fixture_dir).map_err(|error| error.to_string())?;
        fs::write(
            fixture_dir.join("fixture_runner_pass.json"),
            r#"{"schema":"ee.eval.report.v1","fixture_id":"fixture_runner_pass","status":"passed","step_results":[{"step_id":"run_001","sequence":1,"result":"passed","expected":"runner completed fixture command","actual":"exit_code=0 artifact_hash=blake3:fixturepass"}]}"#,
        )
        .map_err(|error| error.to_string())?;
        fs::write(
            fixture_dir.join("fixture_runner_fail.json"),
            r#"{"schema":"ee.eval.report.v1","fixture_id":"fixture_runner_fail","status":"failed","step_results":[{"step_id":"run_001","sequence":1,"result":"failed","expected":"runner completed fixture command","actual":"exit_code=1 artifact_hash=blake3:fixturefail"}]}"#,
        )
        .map_err(|error| error.to_string())?;

        let passed = verify_procedure(&ProcedureVerifyOptions {
            workspace: workspace.clone(),
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fixture_runner_pass".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert_eq!(passed.status, "passed");
        assert_eq!(passed.overall_result, "passed");
        assert_eq!(passed.pass_count, 1);
        assert_eq!(passed.sources_checked[0].step_results[0].result, "passed");

        let failed = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fixture_runner_fail".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert_eq!(failed.status, "failed");
        assert_eq!(failed.overall_result, "failed");
        assert_eq!(failed.fail_count, 1);
        assert_eq!(failed.sources_checked[0].step_results[0].result, "failed");
        Ok(())
    }

    #[test]
    fn verify_repro_pack_directory_replays_required_artifacts() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let pack_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("repro_pack")
            .join("pack_pass");
        write_procedure_repro_pack(&pack_dir)?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("repro_pack".to_owned()),
            source_ids: vec!["pack_pass".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "passed");
        assert_eq!(report.overall_result, "passed");
        assert_eq!(report.pass_count, 1);
        assert_eq!(report.fail_count, 0);
        assert_eq!(report.sources_checked[0].source_kind, "repro_pack");
        assert_eq!(report.sources_checked[0].result, "passed");
        assert!(
            report.sources_checked[0]
                .step_results
                .iter()
                .any(|step| step.step_id.ends_with("env.json") && step.result == "passed"),
            "valid repro pack should replay and verify artifact hashes"
        );
        Ok(())
    }

    #[test]
    fn verify_repro_pack_directory_rejects_hash_mismatch() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let pack_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("repro_pack")
            .join("pack_hash_mismatch");
        write_procedure_repro_pack(&pack_dir)?;
        fs::write(pack_dir.join("env.json"), "tampered env payload\n")
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("repro_pack".to_owned()),
            source_ids: vec!["pack_hash_mismatch".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "failed");
        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.fail_count, 1);
        assert_eq!(report.sources_checked[0].result, "failed");
        assert!(
            report.sources_checked[0].step_results.iter().any(|step| {
                step.step_id.ends_with("env.json")
                    && step.result == "failed"
                    && step
                        .actual
                        .as_deref()
                        .is_some_and(|actual| actual.contains("hash mismatch"))
            }),
            "hash mismatch must be explicit replay evidence"
        );
        Ok(())
    }

    #[test]
    fn verify_repro_pack_directory_rejects_missing_required_file() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let pack_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("repro_pack")
            .join("pack_missing_file");
        fs::create_dir_all(&pack_dir).map_err(|error| error.to_string())?;
        let env_json = r#"{"schema":"ee.repro_pack.env.v1","os":"linux","arch":"x86_64","captured_at":"2026-05-01T00:00:00Z","env_vars":{},"tool_versions":{"ee":"0.1.0"}}"#;
        let lock_json = r#"{"schema":"ee.repro_pack.lock.v1","lock_version":1,"locked_at":"2026-05-01T00:00:00Z","dependencies":[]}"#;
        let provenance_json = r#"{"schema":"ee.repro_pack.provenance.v1","sources":[],"events":[],"verifications":[],"updated_at":"2026-05-01T00:00:00Z"}"#;
        let manifest_json = serde_json::to_string(&json!({
            "schema": "ee.repro_pack.manifest.v1",
            "name": "procedure_repro_pack_missing_file",
            "version": "1.0.0",
            "artifacts": [
                repro_pack_artifact_entry("env.json", env_json),
                repro_pack_artifact_entry("repro.lock", lock_json),
                repro_pack_artifact_entry("provenance.json", provenance_json)
            ],
            "created_at": "2026-05-01T00:00:00Z"
        }))
        .map_err(|error| error.to_string())?;
        fs::write(pack_dir.join("manifest.json"), manifest_json)
            .map_err(|error| error.to_string())?;
        fs::write(pack_dir.join("env.json"), env_json).map_err(|error| error.to_string())?;
        fs::write(pack_dir.join("repro.lock"), lock_json).map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("repro_pack".to_owned()),
            source_ids: vec!["pack_missing_file".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "failed");
        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.fail_count, 1);
        assert_eq!(report.sources_checked[0].result, "failed");
        assert!(
            report.sources_checked[0].step_results.iter().any(|step| {
                step.step_id.ends_with("provenance.json")
                    && step.result == "failed"
                    && step
                        .actual
                        .as_deref()
                        .is_some_and(|actual| actual.contains("missing required artifact"))
            }),
            "missing required repro artifact must be explicit replay evidence"
        );
        Ok(())
    }

    #[test]
    fn verify_repro_pack_json_presence_only_does_not_pass() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let pack_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("repro_pack")
            .join("pack_json_only");
        write_json_presence_only_repro_pack(&pack_dir)?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("repro_pack".to_owned()),
            source_ids: vec!["pack_json_only".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_ne!(report.status, "passed");
        assert_ne!(report.overall_result, "passed");
        assert_eq!(report.pass_count, 0);
        assert_eq!(report.fail_count, 1);
        assert_eq!(report.sources_checked[0].result, "failed");
        assert!(
            report.sources_checked[0]
                .message
                .as_deref()
                .is_some_and(|message| message.contains("failed to replay repro pack")),
            "JSON-presence-only pack should carry a replay repair hint"
        );
        assert_eq!(report.sources_checked[0].step_results[0].result, "failed");
        Ok(())
    }

    #[test]
    fn promote_dry_run_blocks_json_presence_only_repro_pack_evidence() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let pack_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("repro_pack")
            .join("pack_decl_only");
        write_json_presence_only_repro_pack(&pack_dir)?;
        let proposal = propose_procedure(&ProcedureProposeOptions {
            workspace: workspace.clone(),
            title: "Replay procedure repro pack".to_owned(),
            summary: Some("1. Replay the repro pack\n2. Inspect replay evidence".to_owned()),
            evidence_ids: vec!["pack_decl_only".to_owned()],
            dry_run: false,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        let promotion = promote_procedure(&ProcedurePromoteOptions {
            workspace,
            procedure_id: proposal.procedure_id,
            to_maturity: Some("validated".to_owned()),
            dry_run: true,
            actor: Some("cod_2".to_owned()),
            reason: Some("JSON-presence-only repro pack should not promote".to_owned()),
        })
        .map_err(|error| error.message())?;

        assert_eq!(promotion.status, "blocked");
        assert_eq!(promotion.verification.overall_result, "failed");
        assert_eq!(promotion.verification.pass_count, 0);
        assert_eq!(promotion.verification.fail_count, 1);
        assert!(
            promotion
                .planned_effects
                .iter()
                .all(|effect| !effect.would_write),
            "JSON-presence-only repro pack evidence must not enable promotion writes"
        );
        Ok(())
    }

    #[test]
    fn verify_fails_malformed_named_eval_fixture_file() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let fixture_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("eval_fixture");
        fs::create_dir_all(&fixture_dir).map_err(|error| error.to_string())?;
        fs::write(
            fixture_dir.join("fixture_bad.json"),
            r#"{"schema":"ee.eval_fixture.v1","fixture_id":"different_fixture","coverage_state":"implemented"}"#,
        )
        .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fixture_bad".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.fail_count, 1);
        assert_eq!(report.sources_checked[0].result, "failed");
        assert_eq!(
            report.sources_checked[0].message.as_deref(),
            Some("inspected eval fixture different_fixture")
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn verify_rejects_symlinked_named_eval_fixture_file() -> TestResult {
        use std::os::unix::fs::symlink;

        let workspace = procedure_store_workspace()?;
        let fixture_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("eval_fixture");
        fs::create_dir_all(&fixture_dir).map_err(|error| error.to_string())?;
        let outside_fixture = workspace.join("outside-fixture.json");
        fs::write(
            &outside_fixture,
            r#"{"schema":"ee.eval_fixture.v1","fixture_id":"fixture_link","coverage_state":"implemented","command_sequence":[{"step":1,"expected_exit_code":0,"stdout_schema":"ee.response.v2"}]}"#,
        )
        .map_err(|error| error.to_string())?;
        symlink(&outside_fixture, fixture_dir.join("fixture_link.json"))
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fixture_link".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.fail_count, 1);
        assert_eq!(report.sources_checked[0].result, "failed");
        assert!(
            report.sources_checked[0]
                .message
                .as_deref()
                .is_some_and(|message| message.contains("symlinked path component")),
            "expected symlink failure, got {:?}",
            report.sources_checked[0].message
        );
        Ok(())
    }

    #[test]
    fn verify_rejects_non_regular_named_eval_fixture_file() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let fixture_dir = workspace
            .join(".ee")
            .join("procedure-verification")
            .join("eval_fixture");
        fs::create_dir_all(fixture_dir.join("fixture_dir.json"))
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            source_ids: vec!["fixture_dir".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.fail_count, 1);
        assert_eq!(report.sources_checked[0].result, "failed");
        assert!(
            report.sources_checked[0]
                .message
                .as_deref()
                .is_some_and(|message| message.contains("not a regular file")),
            "expected regular-file failure, got {:?}",
            report.sources_checked[0].message
        );
        Ok(())
    }

    fn insert_promotion_claim(
        connection: &DbConnection,
        workspace_id: &str,
        seed: u128,
    ) -> Result<String, String> {
        let evidence_id =
            crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
        let session_id =
            crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
        insert_procedure_session(connection, workspace_id, &session_id)?;
        let excerpt = "The release verification command completed successfully.";
        connection
            .insert_evidence_span(
                &evidence_id,
                &CreateEvidenceSpanInput {
                    workspace_id: workspace_id.to_owned(),
                    session_id,
                    memory_id: None,
                    producer_kind: EvidenceProducerKind::CassImport,
                    cass_span_id: format!("promotion-claim-{seed}"),
                    span_kind: "summary".to_owned(),
                    start_line: 1,
                    end_line: 2,
                    start_byte: None,
                    end_byte: None,
                    role: Some("assistant".to_owned()),
                    excerpt: excerpt.to_owned(),
                    content_hash: format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex()),
                    metadata_json: None,
                    inherited_redaction_classes: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(evidence_id)
    }

    fn insert_promotion_run(
        connection: &DbConnection,
        run_id: &str,
        workspace_id: Option<&str>,
        status: &str,
        event_count: u64,
        chain_complete: bool,
    ) -> TestResult {
        connection
            .insert_recorder_run(
                run_id,
                &CreateRecorderRunInput {
                    workspace_id: workspace_id.map(str::to_owned),
                    agent_id: "promotion-test".to_owned(),
                    session_id: None,
                    source_type: "synthetic".to_owned(),
                    source_id: Some("fixture://promotion".to_owned()),
                    status: status.to_owned(),
                    started_at: "2026-05-01T00:00:00Z".to_owned(),
                    ended_at: Some("2026-05-01T00:01:00Z".to_owned()),
                    event_count,
                    redacted_count: 0,
                    payload_bytes: 128,
                    chain_complete,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn propose_from_promotion_evidence(
        workspace: &Path,
        evidence_ids: Vec<String>,
        source_run_ids: Vec<String>,
    ) -> Result<ProcedurePromoteOptions, String> {
        let proposal = propose_procedure(&ProcedureProposeOptions {
            workspace: workspace.to_path_buf(),
            title: "Verify a release from persisted evidence".to_owned(),
            summary: Some("1. Check the release evidence\n2. Verify signatures".to_owned()),
            evidence_ids,
            source_run_ids,
            dry_run: false,
        })
        .map_err(|error| error.message())?;
        Ok(ProcedurePromoteOptions {
            workspace: workspace.to_path_buf(),
            procedure_id: proposal.procedure_id,
            to_maturity: Some("validated".to_owned()),
            dry_run: false,
            actor: Some("promotion-test".to_owned()),
            reason: Some("Inspect live verification evidence before promotion".to_owned()),
        })
    }

    #[test]
    fn promotion_rechecks_live_source_authority_before_writing_lifecycle_state() -> TestResult {
        for (is_claim, update, still_admitted) in [
            (
                true,
                "UPDATE evidence_spans SET search_eligibility = 'quarantined', pack_eligibility = 'quarantined' WHERE id = ?1",
                false,
            ),
            (
                true,
                "UPDATE evidence_spans SET start_line = start_line + 1, end_line = end_line + 1 WHERE id = ?1",
                true,
            ),
            (
                true,
                "UPDATE sessions SET workspace_id = ?2 WHERE id = (SELECT session_id FROM evidence_spans WHERE id = ?1)",
                false,
            ),
            (
                true,
                "UPDATE sessions SET model = 'replacement-model' WHERE id = (SELECT session_id FROM evidence_spans WHERE id = ?1)",
                true,
            ),
            (
                false,
                "UPDATE recorder_runs SET status = 'abandoned' WHERE run_id = ?1",
                false,
            ),
            (
                false,
                "UPDATE recorder_runs SET chain_complete = 0 WHERE run_id = ?1",
                false,
            ),
            (
                false,
                "UPDATE recorder_runs SET event_count = 0 WHERE run_id = ?1",
                false,
            ),
            (
                false,
                "UPDATE recorder_runs SET workspace_id = ?2 WHERE run_id = ?1",
                false,
            ),
            (
                false,
                "UPDATE recorder_runs SET source_id = 'fixture://replacement' WHERE run_id = ?1",
                true,
            ),
            (
                false,
                "UPDATE recorder_runs SET workspace_id = NULL WHERE run_id = ?1",
                true,
            ),
        ] {
            let workspace = procedure_store_workspace()?;
            let (connection, workspace_id) = procedure_store_connection(&workspace)?;
            let foreign =
                crate::models::WorkspaceId::from_uuid(uuid::Uuid::from_u128(911)).to_string();
            connection
                .insert_workspace(
                    &foreign,
                    &CreateWorkspaceInput {
                        path: workspace.join("foreign").display().to_string(),
                        name: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            let source = if is_claim {
                insert_promotion_claim(&connection, &workspace_id, 912)?
            } else {
                let run = "run_promotion_source_race";
                insert_promotion_run(&connection, run, Some(&workspace_id), "completed", 2, true)?;
                run.to_owned()
            };
            let options =
                propose_from_promotion_evidence(&workspace, vec![source.clone()], Vec::new())?;
            drop(connection);
            let before = procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?;
            let result = promote_persisted_procedure_with_verifier(
                &options,
                &options.procedure_id,
                ProcedureMaturity::Validated,
                |workspace, procedure_id, evidence| {
                    let report = verify_procedure_for_promotion(workspace, procedure_id, evidence)?;
                    assert_eq!(report.overall_result, "passed");
                    assert_eq!(report.pass_count, 1);
                    // A separate writer changes only the supporting source.
                    // The procedure, its timestamps, and its evidence URI stay
                    // identical, so a procedure-row-only fence cannot detect it.
                    let (writer, _) = procedure_store_connection(workspace).map_err(|message| {
                        DomainError::Storage {
                            message,
                            repair: None,
                        }
                    })?;
                    let mut parameters = vec![sqlmodel_core::Value::Text(source.clone())];
                    if update.contains("?2") {
                        parameters.push(sqlmodel_core::Value::Text(foreign.clone()));
                    }
                    assert_eq!(
                        writer
                            .execute(update, &parameters)
                            .map_err(storage_error("failed to change verification source"))?,
                        1
                    );
                    drop(writer);
                    let fresh = verify_procedure_for_promotion(workspace, procedure_id, evidence)?;
                    assert_eq!(
                        fresh.overall_result,
                        if still_admitted { "passed" } else { "failed" },
                        "{update}"
                    );
                    Ok(report)
                },
            );
            let error = result.expect_err("stale source verification cannot authorize promotion");
            let DomainError::PolicyDeniedWithDetails { details_json, .. } = error else {
                return Err(format!(
                    "expected an evidence conflict for {update}, got {error:?}"
                ));
            };
            let details: Value =
                serde_json::from_str(&details_json).map_err(|error| error.to_string())?;
            assert_eq!(details["reasonCode"], "procedure_evidence_changed");
            assert_eq!(details["conflict"], true);
            assert_eq!(
                procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?,
                before,
                "{update}"
            );
            if still_admitted {
                // A new verification of the changed source may authorize a
                // fresh promotion, including a run that is now unscoped.
                let promoted = promote_procedure(&options).map_err(|error| error.message())?;
                assert_eq!(promoted.status, "promoted");
                assert_eq!(promoted.verification.pass_count, 1);
            }
        }
        Ok(())
    }

    #[test]
    fn promotion_requires_every_source_and_reported_step_to_pass() -> TestResult {
        for incomplete in [
            json!({"status": "skipped"}),
            json!({"status": "passed", "step_results": [{"result": "failed"}]}),
            json!({"status": "passed", "step_results": [{"result": "skipped"}]}),
        ] {
            let workspace = procedure_store_workspace()?;
            let (connection, workspace_id) = procedure_store_connection(&workspace)?;
            let source = insert_promotion_claim(&connection, &workspace_id, 913)?;
            let fixture = workspace.join("incomplete-source.json");
            fs::write(&fixture, incomplete.to_string()).map_err(|error| error.to_string())?;
            let mut options = propose_from_promotion_evidence(
                &workspace,
                vec![source, "incomplete-source.json".to_owned()],
                Vec::new(),
            )?;
            options.to_maturity = Some("mature".to_owned());
            let before = procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?;
            let preview = promote_procedure(&ProcedurePromoteOptions {
                dry_run: true,
                ..options.clone()
            })
            .map_err(|error| error.message())?;
            assert_eq!(preview.status, "blocked", "{incomplete}");
            assert!(
                preview
                    .planned_effects
                    .iter()
                    .all(|effect| !effect.would_write)
            );
            let error = promote_procedure(&options)
                .expect_err("one passing claim cannot conceal incomplete verification");
            assert_eq!(error.code(), "policy_denied");
            assert_eq!(
                procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?,
                before
            );

            fs::write(
                &fixture,
                json!({"status": "passed", "step_results": [{"result": "passed"}]}).to_string(),
            )
            .map_err(|error| error.to_string())?;
            let preview = promote_procedure(&ProcedurePromoteOptions {
                dry_run: true,
                ..options.clone()
            })
            .map_err(|error| error.message())?;
            assert_eq!(preview.status, "dry_run");
            let promoted = promote_procedure(&options).map_err(|error| error.message())?;
            assert_eq!(promoted.to_status, "mature");
            assert_eq!(promoted.verification.pass_count, 2);
        }
        Ok(())
    }

    #[test]
    fn promotion_uses_live_claims_and_explicit_recorder_runs_without_counting_lineage() -> TestResult
    {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let evidence_id = insert_promotion_claim(&connection, &workspace_id, 701)?;
        let run_id = "run_promotion_owned";
        let global_run = "run_promotion_global";
        insert_promotion_run(
            &connection,
            run_id,
            Some(&workspace_id),
            "completed",
            2,
            true,
        )?;
        insert_promotion_run(&connection, global_run, None, "imported", 1, true)?;
        assert!(
            connection
                .get_derivation_admitted_evidence_span(&evidence_id, &workspace_id)
                .map_err(|error| error.to_string())?
                .is_some(),
            "claim fixture must pass the real admission gate"
        );
        for (source, expected_kind) in [
            (evidence_id.as_str(), "claim_evidence"),
            (run_id, "recorder_run"),
            (global_run, "recorder_run"),
        ] {
            for source_ref in [source.to_owned(), format!("evidence://{source}")] {
                let verified = verify_procedure_for_promotion(
                    &workspace,
                    "proc_inspection",
                    &[source_ref.clone(), format!("cass-run://{run_id}")],
                )
                .map_err(|error| error.message())?;
                assert_eq!(verified.overall_result, "passed");
                assert_eq!(verified.pass_count, 1);
                assert_eq!(verified.sources_checked.len(), 1);
                assert_eq!(verified.sources_checked[0].source_kind, expected_kind);
                assert_eq!(verified.sources_checked[0].source_id, source_ref);
            }
            let options = propose_from_promotion_evidence(
                &workspace,
                vec![source.to_owned()],
                vec![run_id.to_owned()],
            )?;
            let before = procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?;
            let preview = promote_procedure(&ProcedurePromoteOptions {
                dry_run: true,
                ..options.clone()
            })
            .map_err(|error| error.message())?;
            assert_eq!(preview.status, "dry_run");
            assert_eq!(preview.verification.pass_count, 1);
            assert_eq!(
                preview.verification.evidence_checked,
                [format!("evidence://{source}")]
            );
            assert_eq!(
                procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?,
                before
            );
            let promoted = promote_procedure(&options).map_err(|error| error.message())?;
            assert_eq!(promoted.status, "promoted");
            assert_eq!(promoted.verification.pass_count, 1);
            assert_eq!(promoted.verification.fail_count, 0);
            let after = procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?;
            assert_eq!(after.procedure.maturity, "validated");
            assert!(after.procedure.last_validated_at.is_some());
            assert_eq!(after.events.len(), before.events.len() + 1);
            assert_eq!(after.audits.len(), before.audits.len() + 1);
            assert_eq!(
                after.procedure.evidence_uris,
                before.procedure.evidence_uris
            );
        }
        let lineage_only = propose_from_promotion_evidence(
            &workspace,
            Vec::new(),
            vec![run_id.to_owned(), global_run.to_owned()],
        )?;
        let before = procedure_lifecycle_snapshot(&workspace, &lineage_only.procedure_id)?;
        let preview = promote_procedure(&ProcedurePromoteOptions {
            dry_run: true,
            ..lineage_only.clone()
        })
        .map_err(|error| error.message())?;
        assert_eq!(preview.status, "blocked");
        assert_eq!(preview.verification.pass_count, 0);
        assert!(preview.verification.evidence_checked.is_empty());
        let error = promote_procedure(&lineage_only).expect_err("lineage is not verification");
        assert_eq!(error.code(), "policy_denied");
        assert_eq!(
            procedure_lifecycle_snapshot(&workspace, &lineage_only.procedure_id)?,
            before
        );
        Ok(())
    }

    #[test]
    fn recovered_source_aliases_cannot_satisfy_a_two_source_promotion_threshold() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let evidence_id = insert_promotion_claim(&connection, &workspace_id, 702)?;
        let original =
            propose_from_promotion_evidence(&workspace, vec![evidence_id.clone()], Vec::new())?;
        let mut recovered =
            procedure_lifecycle_snapshot(&workspace, &original.procedure_id)?.procedure;
        recovered.id = format!("proc_{}", generate_id());
        recovered.evidence_uris = vec![evidence_id.clone(), format!("evidence://{evidence_id}")];
        connection
            .insert_procedure_for_recovery(&recovered)
            .map_err(|error| error.to_string())?;
        let options = ProcedurePromoteOptions {
            procedure_id: recovered.id,
            to_maturity: Some("mature".to_owned()),
            ..original
        };
        let before = procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?;
        let preview = promote_procedure(&ProcedurePromoteOptions {
            dry_run: true,
            ..options.clone()
        })
        .map_err(|error| error.message())?;
        assert_eq!(preview.status, "blocked");
        assert_eq!(preview.verification.overall_result, "passed");
        assert_eq!(preview.verification.pass_count, 1);
        assert_eq!(
            preview.verification.evidence_checked,
            std::slice::from_ref(&evidence_id)
        );
        assert!(
            preview
                .planned_effects
                .iter()
                .all(|effect| !effect.would_write)
        );
        let error = promote_procedure(&options).expect_err("one row cannot supply two sources");
        assert!(
            error
                .message()
                .contains("requires at least 2 evidence URI(s); found 1")
        );
        assert_eq!(
            procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?,
            before
        );

        insert_promotion_run(
            &connection,
            "run_independent_proof",
            Some(&workspace_id),
            "completed",
            1,
            true,
        )?;
        let mut distinct = propose_from_promotion_evidence(
            &workspace,
            vec![evidence_id, "run_independent_proof".to_owned()],
            Vec::new(),
        )?;
        distinct.to_maturity = Some("mature".to_owned());
        let preview = promote_procedure(&ProcedurePromoteOptions {
            dry_run: true,
            ..distinct.clone()
        })
        .map_err(|error| error.message())?;
        assert_eq!(preview.status, "dry_run");
        let promoted = promote_procedure(&distinct).map_err(|error| error.message())?;
        assert_eq!(promoted.to_status, "mature");
        assert_eq!(promoted.verification.pass_count, 2);
        Ok(())
    }

    #[test]
    fn promotion_never_substitutes_files_for_missing_denied_or_foreign_database_evidence()
    -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let foreign = crate::models::WorkspaceId::from_uuid(uuid::Uuid::from_u128(703)).to_string();
        connection
            .insert_workspace(
                &foreign,
                &CreateWorkspaceInput {
                    path: workspace.join("foreign").display().to_string(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        let quarantined = insert_promotion_claim(&connection, &workspace_id, 704)?;
        let foreign_claim = insert_promotion_claim(&connection, &foreign, 705)?;
        let drifted = insert_promotion_claim(&connection, &workspace_id, 706)?;
        connection.execute_raw(&format!(
            "UPDATE evidence_spans SET search_eligibility = 'quarantined', pack_eligibility = 'quarantined' WHERE id = '{quarantined}'"
        )).map_err(|error| error.to_string())?;
        connection
            .execute_raw(&format!(
                "UPDATE evidence_spans SET excerpt = 'changed after screening' WHERE id = '{drifted}'"
            ))
            .map_err(|error| error.to_string())?;
        let missing = crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(707)).to_string();
        let mut rejected = Vec::new();
        for source in [quarantined, foreign_claim, drifted, missing] {
            assert!(
                connection
                    .get_derivation_admitted_evidence_span(&source, &workspace_id)
                    .map_err(|error| error.to_string())?
                    .is_none(),
                "the real claim admission boundary must reject {source}"
            );
            rejected.push((source, "claim_evidence"));
        }
        for (source, owner, status, count, complete) in [
            ("run_foreign_proof", foreign.as_str(), "completed", 1, true),
            (
                "run_broken_chain",
                workspace_id.as_str(),
                "completed",
                1,
                false,
            ),
            (
                "run_empty_proof",
                workspace_id.as_str(),
                "completed",
                0,
                true,
            ),
            (
                "run_abandoned_proof",
                workspace_id.as_str(),
                "abandoned",
                1,
                true,
            ),
        ] {
            insert_promotion_run(&connection, source, Some(owner), status, count, complete)?;
            rejected.push((source.to_owned(), "recorder_run"));
        }
        rejected.push(("run_missing_proof".to_owned(), "recorder_run"));
        for (source, expected_kind) in rejected {
            let shadow = workspace
                .join(".ee/procedure-verification/repro_pack")
                .join(&source);
            write_procedure_repro_pack(&shadow)?;
            let verify_options = ProcedureVerifyOptions {
                workspace: workspace.clone(),
                procedure_id: "proc_inspection".to_owned(),
                dry_run: true,
                allow_failure: true,
                ..Default::default()
            };
            let file = inspect_named_verification_source(
                &verify_options,
                &VerificationSourceKind::ReproPack,
                &source,
            );
            assert_eq!(file.result, "passed", "shadow fixture must be valid");
            let report = verify_procedure_for_promotion(
                &workspace,
                "proc_inspection",
                std::slice::from_ref(&source),
            )
            .map_err(|error| error.message())?;
            assert_eq!(report.fail_count, 1, "{source}");
            assert_eq!(report.pass_count, 0, "{source}");
            assert_eq!(report.sources_checked[0].source_kind, expected_kind);
            let options =
                propose_from_promotion_evidence(&workspace, vec![source.clone()], Vec::new())?;
            let before = procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?;
            let preview = promote_procedure(&ProcedurePromoteOptions {
                dry_run: true,
                ..options.clone()
            })
            .map_err(|error| error.message())?;
            assert_eq!(preview.status, "blocked", "{source}");
            assert_eq!(preview.verification.fail_count, 1, "{source}");
            let error =
                promote_procedure(&options).expect_err("invalid DB evidence must block promotion");
            assert_eq!(error.code(), "policy_denied", "{source}");
            assert_eq!(
                procedure_lifecycle_snapshot(&workspace, &options.procedure_id)?,
                before
            );
        }
        Ok(())
    }

    #[test]
    fn promotion_retains_explicit_filesystem_evidence_and_fails_closed_on_database_errors()
    -> TestResult {
        let workspace = procedure_store_workspace()?;
        write_procedure_repro_pack(&workspace.join("run_filesystem_pack"))?;
        write_procedure_repro_pack(
            &workspace.join(".ee/procedure-verification/repro_pack/plain_release_fixture"),
        )?;
        fs::write(
            workspace.join("ev_filesystem.json"),
            json!({
                "schema":"ee.eval.report.v1", "status":"passed",
                "step_results":[{
                    "step_id":"run_fixture", "sequence":1, "result":"passed",
                    "expected":"verification command succeeds", "actual":"exit_code=0"
                }]
            })
            .to_string(),
        )
        .map_err(|error| error.to_string())?;
        let options = propose_from_promotion_evidence(
            &workspace,
            vec![
                "./run_filesystem_pack".to_owned(),
                "plain_release_fixture".to_owned(),
                "ev_filesystem.json".to_owned(),
            ],
            Vec::new(),
        )?;
        let report = promote_procedure(&options).map_err(|error| error.message())?;
        assert_eq!(report.status, "promoted");
        assert_eq!(report.verification.pass_count, 3);

        for (table, source_kind) in [
            ("evidence_spans", "claim_evidence"),
            ("recorder_runs", "recorder_run"),
        ] {
            let workspace = procedure_store_workspace()?;
            let (connection, workspace_id) = procedure_store_connection(&workspace)?;
            let source = if source_kind == "claim_evidence" {
                insert_promotion_claim(&connection, &workspace_id, 708)?
            } else {
                insert_promotion_run(
                    &connection,
                    "run_unreadable_proof",
                    Some(&workspace_id),
                    "completed",
                    1,
                    true,
                )?;
                "run_unreadable_proof".to_owned()
            };
            write_procedure_repro_pack(
                &workspace
                    .join(".ee/procedure-verification/repro_pack")
                    .join(&source),
            )?;
            connection
                .execute_raw(&format!("ALTER TABLE {table} RENAME TO {table}_unreadable"))
                .map_err(|error| error.to_string())?;
            let report = verify_procedure_for_promotion(
                &workspace,
                "proc_inspection",
                &[format!("evidence://{source}")],
            )
            .map_err(|error| error.message())?;
            assert_eq!(report.overall_result, "failed");
            assert_eq!(report.fail_count, 1);
            assert_eq!(report.sources_checked[0].source_kind, source_kind);
            assert!(
                report.sources_checked[0]
                    .message
                    .as_deref()
                    .is_some_and(|message| {
                        message.contains("failed to load persisted")
                            && !message.contains("not found")
                    })
            );
        }
        Ok(())
    }

    #[test]
    fn verify_inspects_persisted_recorder_run() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        connection
            .insert_recorder_run(
                "run_verify_named_001",
                &CreateRecorderRunInput {
                    workspace_id: Some(workspace_id),
                    agent_id: "agent_verify".to_owned(),
                    session_id: Some("sess_verify".to_owned()),
                    source_type: "synthetic".to_owned(),
                    source_id: Some("fixture://procedure-verify".to_owned()),
                    status: "completed".to_owned(),
                    started_at: "2026-05-01T00:00:00Z".to_owned(),
                    ended_at: Some("2026-05-01T00:01:00Z".to_owned()),
                    event_count: 2,
                    redacted_count: 0,
                    payload_bytes: 128,
                    chain_complete: true,
                },
            )
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("recorder_run".to_owned()),
            source_ids: vec!["run_verify_named_001".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "passed");
        assert_eq!(report.pass_count, 1);
        assert_eq!(report.sources_checked[0].source_kind, "recorder_run");
        assert_eq!(report.sources_checked[0].step_results.len(), 3);
        Ok(())
    }

    #[test]
    fn verify_inspects_persisted_claim_evidence() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let session_id = "sess_61234567890123456789012345";
        insert_procedure_session(&connection, &workspace_id, session_id)?;
        connection
            .insert_evidence_span(
                "ev_61234567890123456789012345",
                &CreateEvidenceSpanInput {
                    workspace_id,
                    session_id: session_id.to_owned(),
                    memory_id: None,
                    producer_kind: EvidenceProducerKind::CassImport,
                    cass_span_id: "span_verify_claim".to_owned(),
                    span_kind: "summary".to_owned(),
                    start_line: 10,
                    end_line: 12,
                    start_byte: None,
                    end_byte: None,
                    role: Some("assistant".to_owned()),
                    excerpt: "The verification command passed against real evidence.".to_owned(),
                    content_hash: format!(
                        "blake3:{}",
                        blake3::hash(b"The verification command passed against real evidence.")
                            .to_hex()
                    ),
                    metadata_json: None,
                    inherited_redaction_classes: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("claim_evidence".to_owned()),
            source_ids: vec!["ev_61234567890123456789012345".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "passed");
        assert_eq!(report.pass_count, 1);
        assert_eq!(report.sources_checked[0].source_kind, "claim_evidence");
        Ok(())
    }

    #[test]
    fn verify_missing_persisted_sources_remain_missing() -> TestResult {
        let workspace = procedure_store_workspace()?;

        let claim_report = verify_procedure(&ProcedureVerifyOptions {
            workspace: workspace.clone(),
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("claim_evidence".to_owned()),
            source_ids: vec!["ev_61234567890123456789054321".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert_eq!(claim_report.overall_result, "failed");
        assert_eq!(
            claim_report.sources_checked[0].message.as_deref(),
            Some("named claim evidence was not found in persisted evidence spans")
        );
        assert!(claim_report.sources_checked[0].step_results.is_empty());

        let recorder_report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("recorder_run".to_owned()),
            source_ids: vec!["run_verify_missing_001".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;
        assert_eq!(recorder_report.overall_result, "failed");
        assert_eq!(
            recorder_report.sources_checked[0].message.as_deref(),
            Some("named recorder run was not found in persisted recorder runs")
        );
        assert!(recorder_report.sources_checked[0].step_results.is_empty());
        Ok(())
    }

    #[test]
    fn verify_persisted_claim_evidence_query_error_is_failed_source() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        let session_id = "sess_71234567890123456789012345";
        insert_procedure_session(&connection, &workspace_id, session_id)?;
        connection
            .insert_evidence_span(
                "ev_61234567890123456789067890",
                &CreateEvidenceSpanInput {
                    workspace_id,
                    session_id: session_id.to_owned(),
                    memory_id: None,
                    producer_kind: EvidenceProducerKind::CassImport,
                    cass_span_id: "span_verify_claim_query_error".to_owned(),
                    span_kind: "summary".to_owned(),
                    start_line: 1,
                    end_line: 2,
                    start_byte: None,
                    end_byte: None,
                    role: Some("assistant".to_owned()),
                    excerpt: "Evidence exists before the table is made unreadable.".to_owned(),
                    content_hash: format!(
                        "blake3:{}",
                        blake3::hash(b"Evidence exists before the table is made unreadable.")
                            .to_hex()
                    ),
                    metadata_json: None,
                    inherited_redaction_classes: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw("ALTER TABLE evidence_spans RENAME TO evidence_spans_unreadable")
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("claim_evidence".to_owned()),
            source_ids: vec!["ev_61234567890123456789067890".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.fail_count, 1);
        let source = &report.sources_checked[0];
        assert_eq!(source.source_kind, "claim_evidence");
        let message = source.message.as_deref().unwrap_or_default();
        assert!(message.contains("failed to load persisted evidence span"));
        assert!(!message.contains("not found"));
        assert_eq!(source.step_results.len(), 1);
        assert_eq!(
            source.step_results[0].expected.as_deref(),
            Some("persisted claim_evidence source is readable")
        );
        Ok(())
    }

    #[test]
    fn verify_persisted_recorder_run_query_error_is_failed_source() -> TestResult {
        let workspace = procedure_store_workspace()?;
        let (connection, workspace_id) = procedure_store_connection(&workspace)?;
        connection
            .insert_recorder_run(
                "run_verify_query_error_001",
                &CreateRecorderRunInput {
                    workspace_id: Some(workspace_id),
                    agent_id: "agent_verify".to_owned(),
                    session_id: Some("sess_verify_query_error".to_owned()),
                    source_type: "synthetic".to_owned(),
                    source_id: Some("fixture://procedure-verify-query-error".to_owned()),
                    status: "completed".to_owned(),
                    started_at: "2026-05-01T00:00:00Z".to_owned(),
                    ended_at: Some("2026-05-01T00:01:00Z".to_owned()),
                    event_count: 2,
                    redacted_count: 0,
                    payload_bytes: 128,
                    chain_complete: true,
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw("ALTER TABLE recorder_runs RENAME TO recorder_runs_unreadable")
            .map_err(|error| error.to_string())?;

        let report = verify_procedure(&ProcedureVerifyOptions {
            workspace,
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("recorder_run".to_owned()),
            source_ids: vec!["run_verify_query_error_001".to_owned()],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.overall_result, "failed");
        assert_eq!(report.fail_count, 1);
        let source = &report.sources_checked[0];
        assert_eq!(source.source_kind, "recorder_run");
        let message = source.message.as_deref().unwrap_or_default();
        assert!(message.contains("failed to load persisted recorder run"));
        assert!(!message.contains("not found"));
        assert_eq!(source.step_results.len(), 1);
        assert_eq!(
            source.step_results[0].expected.as_deref(),
            Some("persisted recorder_run source is readable")
        );
        Ok(())
    }

    #[test]
    fn verify_from_explicit_results_can_pass_or_fail() -> TestResult {
        let options = ProcedureVerifyOptions {
            procedure_id: "proc_test".to_owned(),
            source_kind: Some("eval_fixture".to_owned()),
            dry_run: true,
            ..Default::default()
        };
        let passed = [verification_source("fixture_pass", "passed")];
        let passed_report =
            verify_procedure_from_results(&options, &passed).map_err(|e| e.message())?;
        assert_eq!(passed_report.status, "passed");
        assert_eq!(passed_report.overall_result, "passed");
        assert_eq!(passed_report.pass_count, 1);

        let failed = [verification_source("fixture_fail", "failed")];
        let failed_report =
            verify_procedure_from_results(&options, &failed).map_err(|e| e.message())?;
        assert_eq!(failed_report.status, "failed");
        assert_eq!(failed_report.overall_result, "failed");
        assert_eq!(failed_report.fail_count, 1);
        Ok(())
    }

    #[test]
    fn verify_report_has_human_summary() -> TestResult {
        let options = ProcedureVerifyOptions {
            procedure_id: "proc_test".to_owned(),
            ..Default::default()
        };

        let report = verify_procedure(&options).map_err(|e| e.message())?;
        let summary = report.human_summary();
        assert!(summary.contains("Procedure Verification"));
        assert!(summary.contains("proc_test"));
        Ok(())
    }

    #[test]
    fn procedure_verification_parsers_accept_operator_spelling_variants() -> TestResult {
        assert_eq!(
            VerificationSourceKind::from_str(" eval-fixture ").map_err(|error| error.message())?,
            VerificationSourceKind::EvalFixture
        );
        assert_eq!(
            VerificationSourceKind::from_str("RecorderRun").map_err(|error| error.message())?,
            VerificationSourceKind::RecorderRun
        );
        assert_eq!(normalize_verification_result(" NOT-RUN "), Some("skipped"));
        assert_eq!(normalize_verification_result("Succeeded"), Some("passed"));
        assert_eq!(normalize_verification_result("BLOCKED"), Some("failed"));
        assert_eq!(normalize_verification_result("unknown"), None);
        Ok(())
    }

    #[test]
    fn drift_detection_marks_failed_verification_as_drifted() -> TestResult {
        let verification = ProcedureVerifyReport {
            schema: PROCEDURE_VERIFY_REPORT_SCHEMA_V1.to_owned(),
            procedure_id: "proc_test".to_owned(),
            verification_id: "ver_failed".to_owned(),
            status: "failed".to_owned(),
            source_kind: "eval_fixture".to_owned(),
            sources_checked: vec![VerificationSourceResult {
                source_id: "fixture_failure".to_owned(),
                source_kind: "eval_fixture".to_owned(),
                result: "failed".to_owned(),
                step_results: Vec::new(),
                message: Some("expected command failed".to_owned()),
            }],
            pass_count: 0,
            fail_count: 1,
            skip_count: 0,
            overall_result: "failed".to_owned(),
            verified_at: "2026-05-01T10:00:00Z".to_owned(),
            dry_run: true,
            confidence: 0.0,
            next_actions: Vec::new(),
        };
        let report = detect_procedure_drift(&ProcedureDriftOptions {
            procedure_id: "proc_test".to_owned(),
            checked_at: Some("2026-05-01T12:00:00Z".to_owned()),
            verification: Some(verification),
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.schema, PROCEDURE_DRIFT_REPORT_SCHEMA_V1);
        assert_eq!(report.status, "drifted");
        assert!(report.drift_detected);
        assert_eq!(report.counts.failed_verifications, 1);
        assert!(report.mutation.would_open_curation_candidate);
        assert!(!report.mutation.applied);
        Ok(())
    }

    #[test]
    fn drift_detection_marks_stale_evidence_as_at_risk() -> TestResult {
        let report = detect_procedure_drift(&ProcedureDriftOptions {
            procedure_id: "proc_test".to_owned(),
            checked_at: Some("2026-05-01T12:00:00Z".to_owned()),
            staleness_threshold_days: 30,
            evidence: vec![ProcedureDriftEvidenceInput {
                evidence_id: "ev_old".to_owned(),
                last_seen_at: "2026-03-20T12:00:00Z".to_owned(),
                source_kind: "recorder_run".to_owned(),
            }],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "at_risk");
        assert_eq!(report.counts.stale_evidence, 1);
        assert_eq!(report.signals[0].kind, "stale_evidence");
        assert!(report.mutation.would_mark_stale);
        assert!(!report.mutation.would_open_curation_candidate);
        Ok(())
    }

    #[test]
    fn drift_detection_marks_breaking_dependency_contract_as_drifted() -> TestResult {
        let report = detect_procedure_drift(&ProcedureDriftOptions {
            procedure_id: "proc_test".to_owned(),
            checked_at: Some("2026-05-01T12:00:00Z".to_owned()),
            dependency_contracts: vec![ProcedureDependencyContractInput {
                dependency_name: "cass".to_owned(),
                owning_surface: "procedure verification".to_owned(),
                expected_contract: "cass.robot.v1:abc".to_owned(),
                actual_contract: "cass.robot.v2:def".to_owned(),
                compatibility: "breaking".to_owned(),
            }],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "drifted");
        assert_eq!(report.counts.dependency_contract_changes, 1);
        assert_eq!(report.counts.high, 1);
        assert_eq!(report.signals[0].kind, "dependency_contract_change");
        Ok(())
    }

    #[test]
    fn drift_detection_current_when_no_signals() -> TestResult {
        let report = detect_procedure_drift(&ProcedureDriftOptions {
            procedure_id: "proc_test".to_owned(),
            checked_at: Some("2026-05-01T12:00:00Z".to_owned()),
            staleness_threshold_days: 30,
            evidence: vec![ProcedureDriftEvidenceInput {
                evidence_id: "ev_fresh".to_owned(),
                last_seen_at: "2026-04-30T12:00:00Z".to_owned(),
                source_kind: "recorder_run".to_owned(),
            }],
            dependency_contracts: vec![ProcedureDependencyContractInput {
                dependency_name: "cass".to_owned(),
                owning_surface: "procedure verification".to_owned(),
                expected_contract: "cass.robot.v1:abc".to_owned(),
                actual_contract: "cass.robot.v1:abc".to_owned(),
                compatibility: "compatible".to_owned(),
            }],
            dry_run: true,
            ..Default::default()
        })
        .map_err(|error| error.message())?;

        assert_eq!(report.status, "current");
        assert!(!report.drift_detected);
        assert_eq!(report.counts.total, 0);
        assert_eq!(report.next_actions, vec!["No drift action required."]);
        Ok(())
    }

    /// Plant a file one byte over `PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT`
    /// and confirm the bounded read refuses it before the prior
    /// `fs::read_to_string` shape would have pinned a matching allocation on
    /// every `ee procedure verify`. Mirrors
    /// `detect_git_worktree_rejects_oversize_gitfile` in
    /// `src/config/workspace.rs` for the workspace-discovery gitfile cap.
    #[test]
    fn read_procedure_verification_source_rejects_oversize_file() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = temp.path().join("scenario.json");

        let cap =
            usize::try_from(PROCEDURE_VERIFICATION_SOURCE_INSPECT_LIMIT).unwrap_or(usize::MAX);
        let payload = vec![b'a'; cap.saturating_add(1)];
        fs::write(&path, &payload).map_err(|error| error.to_string())?;

        let error = read_procedure_verification_source_capped(&path)
            .expect_err("oversize verification source must be refused");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        Ok(())
    }

    /// Confirm a normal-size verification source still round-trips byte-
    /// identically through the cap so existing goldens and contracts that
    /// exercise `ee procedure verify` with real `scenario.json` files stay
    /// stable.
    #[test]
    fn read_procedure_verification_source_accepts_normal_file() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let path = temp.path().join("scenario.json");
        let payload = r#"{"fixture_id":"demo"}"#;
        fs::write(&path, payload).map_err(|error| error.to_string())?;
        let content =
            read_procedure_verification_source_capped(&path).map_err(|error| error.to_string())?;
        assert_eq!(content, payload);
        Ok(())
    }
}
