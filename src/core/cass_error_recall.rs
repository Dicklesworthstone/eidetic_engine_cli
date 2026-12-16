//! Feed imported CASS failure->fix arcs into the error-fingerprint store
//! (bd-reality-core-convergence-1azkt.60).
//!
//! `ee diagnose-error` and `ee pack --error-log` recall an error class by its
//! layered fingerprint key (ADR 0057). Until now only a manual
//! `ee diagnose-error --record` populated that store, while every imported
//! session carried real tool failures and the fixes that followed them. This
//! derivation reads one imported session in transcript order, pairs each
//! failing tool result with a later completed retry of the same invocation
//! and execution context, and records:
//!
//! - the failure's fingerprint (key and masked signatures only, never the raw
//!   log), for every structured failure;
//! - when the failure was resolved, a `repair`/`helpful` link to the admitted
//!   assistant turns between the failure and its verifying success, and a
//!   `proof` link to that success.
//!
//! Derivation policy (shared with .45, .46 and .59): tool records are
//! quarantined from retrieval for exposure, not secrecy (class A), and may
//! feed this derivation. A record quarantined for instruction risk (class B)
//! never does. Repair targets are always retrieval-admitted turns, so recall
//! points at text an agent can actually be shown. Every link names the failing
//! span as its `evidence_ref`. Recording is idempotent: fingerprints upsert
//! and link ids are deterministic over (workspace, key, kind, target, outcome).

use std::collections::BTreeSet;

use serde_json::Value;

use crate::core::error_diagnosis::{ErrorRepairLinkRecording, persist_error_repair_links};
use crate::core::error_recall::{
    CanonicalDiagnostic, from_cargo, from_ee_error, from_rch_blocker, from_rustc,
};
use crate::db::{DbConnection, DbOperation, Result, StoredEvidenceSpan, StoredSession};

#[path = "cass_error_recall_outcome.rs"]
mod outcome;

#[path = "cass_error_recall_compiler.rs"]
mod compiler;

#[path = "cass_error_recall_test_coverage.rs"]
mod test_coverage;

#[path = "cass_error_recall_typescript.rs"]
mod typescript;

#[path = "cass_error_recall_cargo_text.rs"]
mod cargo_text;

#[path = "cass_error_recall_python_traceback.rs"]
mod traceback;

/// Actor recorded on CASS-derived repair links.
pub const CASS_ERROR_RECALL_ACTOR: &str = "ee import cass";
/// Version of failure extraction, independent of the incident-card renderer.
/// V11 makes streamed output independent of poll boundaries and requires a
/// completed failed invocation before a later retry can verify its repair.
/// Imports reconsider older derivations without changing source identities.
/// V12 admits uniquely attributable libtest suite growth while retaining every
/// prior selected subject and requiring prior executed subjects to pass.
/// V13 reconsiders native Go streams whose fractional Elapsed fields were
/// rejected by untagged buffering under arbitrary-precision JSON.
/// V14 mines native TypeScript diagnostics using the same error class for
/// imported failures and later interactive diagnosis.
/// V15 reconsiders TypeScript color/context reports and complete summaries
/// previously missed by the plain-only decoder, preserving source/card IDs.
/// V16 also derives code-less Cargo/build/linker failures from native reports,
/// retaining cause-specific templates and the existing exact retry proof gate.
/// V17 refreshes final streamed diagnostic snapshots and withholds repair
/// credit when a formerly valid prefix ends in a malformed native report.
/// V18 mines complete Python script tracebacks and syntax reports while
/// refusing partial chains as repair proof, without changing source identity.
/// V19 validates standalone native rustc reports, including terminal styling
/// and warning preludes, instead of salvaging raw error-looking substrings.
/// V20 materializes immutable incident-card revisions when current derivation
/// changes their text or provenance, retaining prior cards and their feedback.
/// V21 lets the shared Python decoder handle complete exception-group trees
/// and mixed causal chains, using ordinary traceback keys and literal masking
/// for grouped or stdout-prefixed reports without rewriting source evidence.
/// V22 mines native Jest terminal failures and binds verbose retries to their
/// complete named test inventory; aggregate-only reports never prove repairs.
/// V23 also learns from complete native Vitest RUN reports, requiring the same
/// named passing and failing subjects in a completed verbose retry.
/// V24 preserves complete technical repair clauses in incident cards and
/// withholds cards whose repair cannot fit without truncation or misattribution.
/// V25 retains complete bounded repair-source sets rather than teaching only
/// the latest turns; over-budget episodes retain their successful proof alone.
/// V26 mines native code-less rustc parser failures only with their own valid
/// location and rendered source, preserving the exact retry proof requirement.
/// V27 also mines ordinary Go terminal failures with the JSON diagnostic key;
/// repair proof requires a complete verbose package/test inventory and exit.
/// V28 learns native unittest failures when a test body, tearDown or multiple
/// cleanup callbacks fail the same subject, reconciling callback counts with
/// unique executed tests before a complete passing retry can prove a repair.
pub const CASS_ERROR_RECALL_DERIVATION: &str = "cass_error_recall.v28";

/// Tool output beyond this many bytes is not scanned for diagnostics.
const MAX_SCANNED_OUTPUT_BYTES: usize = 64 * 1024;
/// Distinct diagnostics recorded from one failing tool result.
const MAX_DIAGNOSTICS_PER_FAILURE: usize = 4;
/// Unresolved failures remembered while walking one session.
const MAX_PENDING_FAILURES: usize = 32;
/// Bound source attribution independently of card and durable-lesson budgets.
/// Sixteen turns keep one incident and its proof within a recall target batch.
const MAX_REPAIR_TURNS: usize = 16;
/// Conversation completion inspects a small, complete tool interlude only.
pub(crate) const MAX_TOOL_INTERLUDE_ROWS: usize = 16;
pub(crate) const MAX_TOOL_INTERLUDE_BYTES: usize = 256 * 1024;

/// What one session contributed to the error-fingerprint store.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CassErrorRecallReport {
    pub failures_seen: u32,
    pub fingerprints_recorded: u32,
    pub resolved_failures: u32,
    /// Distinct repair/proof upserts submitted per failure diagnostic in this
    /// run, excluding incident-card associations. Not newly inserted rows or
    /// total class history; unchanged retries report the same submissions.
    pub repair_links_recorded: u32,
    /// Derived incident cards or immutable revisions written by this run.
    pub incident_cards_recorded: u32,
}

/// Derive and record error fingerprints and repair links for one imported
/// session. Runs in one transaction; a rerun records nothing new.
///
/// # Errors
///
/// Propagates database errors from reading the session or recording links.
pub fn record_session_error_recall(
    connection: &DbConnection,
    workspace_id: &str,
    session_id: &str,
) -> Result<CassErrorRecallReport> {
    crate::db::sleep_retry_delay_or_cancel(
        DbOperation::BeginTransaction,
        std::time::Duration::ZERO,
    )?;
    connection.with_transaction(|| {
        let report =
            record_session_error_recall_in_current_snapshot(connection, workspace_id, session_id)?;
        crate::db::sleep_retry_delay_or_cancel(
            DbOperation::CommitTransaction,
            std::time::Duration::ZERO,
        )?;
        Ok(report)
    })
}

pub(crate) fn record_session_error_recall_in_current_snapshot(
    connection: &DbConnection,
    workspace_id: &str,
    session_id: &str,
) -> Result<CassErrorRecallReport> {
    let Some(session) = connection.get_session(session_id)? else {
        return Ok(CassErrorRecallReport::default());
    };
    if session.workspace_id != workspace_id
        || connection.is_stored_session_excluded(workspace_id, &session)?
    {
        return Ok(CassErrorRecallReport::default());
    }
    let (cards, spans): (Vec<_>, Vec<_>) = connection
        .list_evidence_spans_for_session(session_id)?
        .into_iter()
        .partition(crate::core::incident_card::proof::requires_proof);
    let arcs = session_failure_arcs(workspace_id, &session, &spans);
    let mut report = CassErrorRecallReport::default();
    if arcs.is_empty() {
        return Ok(report);
    }
    // One card can use the allocation-free linear path. Multiple incidents
    // share a lazy borrowed index instead of rescanning every source per facet.
    let card_sources =
        (arcs.len() > 1).then(|| crate::core::incident_card::IncidentCardSources::new(&spans));
    for arc in &arcs {
        crate::db::sleep_retry_delay_or_cancel(DbOperation::Query, std::time::Duration::ZERO)?;
        report.failures_seen = report.failures_seen.saturating_add(1);
        if arc.resolution.is_some() {
            report.resolved_failures = report.resolved_failures.saturating_add(1);
        }
        let recording = arc.recording();
        for diagnostic in &arc.diagnostics {
            // Acknowledgement is proportional to this observation, never
            // to all previous sessions containing the same error class.
            let receipt =
                persist_error_repair_links(connection, workspace_id, diagnostic, &recording)?;
            report.fingerprints_recorded = report.fingerprints_recorded.saturating_add(1);
            report.repair_links_recorded = report
                .repair_links_recorded
                .saturating_add(u32::try_from(receipt.links_submitted).unwrap_or(u32::MAX));
        }
        let card = match &card_sources {
            Some(sources) => sources.draft(workspace_id, session_id, arc),
            None => crate::core::incident_card::draft_incident_card(
                workspace_id,
                session_id,
                &spans,
                arc,
            ),
        };
        let Some(mut card) = card else {
            continue;
        };
        let original = connection.get_evidence_span(&card.id)?;
        // New renderings never revive a withdrawn/attached card or repair
        // malformed ownership. Existing native revisions retain all their
        // source bytes, links, pack references and independent feedback.
        if original.as_ref().is_some_and(|prior| {
            prior.memory_id.is_some()
                || prior.start_byte.is_some()
                || prior.end_byte.is_some()
                || prior.session_id != session_id
                || !prior.is_derived_incident_card()
                || !prior.is_direct_pack_admitted_for_session(workspace_id, &session)
                || !prior.has_screened_upstream_reference(&card.input.cass_span_id)
        }) || cards.iter().any(|prior| {
            crate::core::incident_card::belongs_to_incident(
                prior,
                workspace_id,
                session_id,
                &arc.failure_id,
            ) && (prior.memory_id.is_some()
                || prior.start_byte.is_some()
                || prior.end_byte.is_some()
                || !prior.is_derived_incident_card()
                || !prior.is_direct_pack_admitted_for_session(workspace_id, &session))
        }) {
            continue;
        }
        if let Some(prior) = original.as_ref()
            && !prior.matches_screened_input(&card.input)?
        {
            card = card.revision_draft();
        }
        match connection.get_evidence_span(&card.id)? {
            Some(prior) if !prior.matches_screened_input(&card.input)? => continue,
            Some(_) => {}
            None => {
                connection.insert_evidence_span(&card.id, &card.input)?;
                report.incident_cards_recorded = report.incident_cards_recorded.saturating_add(1);
            }
        }
        // The card is the compact form of this arc's repair: recall of the
        // error class surfaces it, and its failing span stays its anchor.
        let card_recording = ErrorRepairLinkRecording {
            helpful_repairs: vec![card.id],
            created_by: Some(crate::core::incident_card::INCIDENT_CARD_ACTOR.to_owned()),
            evidence_ref: Some(arc.failure_id.clone()),
            ..ErrorRepairLinkRecording::default()
        };
        for diagnostic in &arc.diagnostics {
            persist_error_repair_links(connection, workspace_id, diagnostic, &card_recording)?;
        }
    }
    Ok(report)
}

/// One failing tool result, its diagnostics, and how it was resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FailureArc {
    pub failure_id: String,
    /// The tool call that ran the failing command.
    pub attempt_id: String,
    pub family: CommandFamily,
    /// The first diagnostic line of the failing output (and its source
    /// location), secret-redacted but otherwise raw tool output: a derivation
    /// that shows it must screen it again.
    pub symptom: Option<String>,
    pub diagnostics: Vec<CanonicalDiagnostic>,
    pub resolution: Option<Resolution>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Resolution {
    pub proof_id: String,
    pub proof_family: CommandFamily,
    /// Admitted repair explanations between the failure and the verifying
    /// call, newest first. Messages after that call are not verified by it.
    pub repair_ids: Vec<String>,
}

impl FailureArc {
    fn recording(&self) -> ErrorRepairLinkRecording {
        let (helpful_repairs, proof_links) = self.resolution.as_ref().map_or_else(
            || (Vec::new(), Vec::new()),
            |resolution| {
                (
                    resolution.repair_ids.clone(),
                    vec![resolution.proof_id.clone()],
                )
            },
        );
        ErrorRepairLinkRecording {
            helpful_repairs,
            proof_links,
            created_by: Some(CASS_ERROR_RECALL_ACTOR.to_owned()),
            evidence_ref: Some(self.failure_id.clone()),
            ..ErrorRepairLinkRecording::default()
        }
    }
}

struct PendingFailure {
    index: usize,
    /// The failed process has finished with its whole output retained. Early
    /// fingerprints are useful, but cannot yet authorize a repair or card.
    complete: bool,
    failure_id: String,
    attempt_id: String,
    family: CommandFamily,
    symptom: Option<String>,
    diagnostics: Vec<CanonicalDiagnostic>,
    test_requirement: test_coverage::Requirement,
}

impl PendingFailure {
    fn refresh(
        &mut self,
        observation: &InvocationObservation,
        index: usize,
        diagnostics: &[CanonicalDiagnostic],
    ) {
        self.test_requirement
            .refresh(&observation.output, observation.complete);
        // A valid prefix cannot certify the complete failed run when later
        // bytes invalidate its native report. Retain that observation only as
        // an unresolved fingerprint; a later retry cannot turn it into proof.
        self.complete = observation.complete && !diagnostics.is_empty();
        self.index = index;
        if !diagnostics.is_empty() {
            // Polls may add error codes or finish a message/cause chain. The
            // complete snapshot must agree with a later interactive diagnosis.
            // Keep the original failure and attempt IDs as provenance anchors.
            self.diagnostics = diagnostics.to_vec();
            self.symptom = symptom_line(&observation.output);
        }
    }

    fn into_arc(self, resolution: Option<Resolution>) -> FailureArc {
        FailureArc {
            failure_id: self.failure_id,
            attempt_id: self.attempt_id,
            family: self.family,
            symptom: self.symptom,
            diagnostics: self.diagnostics,
            resolution,
        }
    }
}

/// An exec invocation survives empty-input polls, but its launch time and
/// scope never become those of the polling request. Buffered output is bounded
/// and only used for derivation; source rows and their hashes are unchanged.
struct InFlightInvocation {
    family: CommandFamily,
    call_index: usize,
    request_index: usize,
    can_poll: bool,
    process_id: Option<i32>,
    output: ToolOutput,
    failure_recorded: bool,
    output_truncated: bool,
}

impl InFlightInvocation {
    fn append(&mut self, chunk: ToolOutput) {
        // Once bytes have been omitted, do not splice a later poll into the
        // retained prefix (including a gap left by a truncated UTF-8 scalar).
        let remaining = if self.output_truncated {
            0
        } else {
            MAX_SCANNED_OUTPUT_BYTES.saturating_sub(self.output.text.len())
        };
        let overflow =
            self.output.text.len().saturating_add(chunk.text.len()) > MAX_SCANNED_OUTPUT_BYTES;
        self.output_truncated |= overflow;
        // A poll boundary is not a record or line boundary. In particular,
        // "Exit code " is not a malformed terminal status until the process
        // finishes, and a chunk beginning inside JSON/TAP/nextest captured
        // output cannot be interpreted as standalone shell stderr. Latch
        // only independent metadata; the retained complete byte stream owns
        // diagnostic and completion interpretation at each observation.
        let previous_failure = self.output.metadata_failed();
        let mut end = chunk.text.len().min(remaining);
        while !chunk.text.is_char_boundary(end) {
            end -= 1;
        }
        // Chunks are contiguous stdout/stderr, not separate messages. Inserting
        // a newline could conceal a failure/instruction split across reads.
        self.output.text.push_str(&chunk.text[..end]);
        // Real nonzero exits and tool-level errors cannot be undone by a
        // later optimistic poll. Text failures remain in the buffer and must
        // pass the existing whole-report validators before any repair credit.
        let veto = previous_failure || chunk.metadata_failed() || overflow;
        self.output.is_error = if veto { Some(true) } else { chunk.is_error };
        self.output.exit_code = chunk.exit_code;
    }
}

struct InvocationObservation {
    family: CommandFamily,
    call_index: usize,
    output: ToolOutput,
    new_failure: bool,
    /// The process finished and its entire output fit the derivation buffer.
    complete: bool,
}

#[derive(Default)]
struct InvocationLedger {
    calls: std::collections::HashMap<String, InFlightInvocation>,
    running: std::collections::BTreeMap<i32, InFlightInvocation>,
    seen_calls: BTreeSet<String>,
    seen_processes: BTreeSet<i32>,
    invalid_processes: BTreeSet<i32>,
}

impl InvocationLedger {
    fn invalidate(&mut self, process_id: i32) {
        self.invalid_processes.insert(process_id);
        self.running.remove(&process_id);
        self.calls
            .retain(|_, call| call.process_id != Some(process_id));
    }

    fn observe(
        &mut self,
        event: ToolEvent,
        index: usize,
        readable: bool,
    ) -> Option<InvocationObservation> {
        match event {
            ToolEvent::Call {
                id,
                command,
                context,
                can_poll,
            } => {
                if id.is_empty() || !self.seen_calls.insert(id.clone()) {
                    if let Some(call) = self.calls.remove(&id)
                        && let Some(process_id) = call.process_id
                    {
                        self.invalidate(process_id);
                    }
                    return None;
                }
                if readable
                    && let Some(mut family) = command.as_deref().and_then(CommandFamily::parse)
                {
                    family.bind_context(context.as_deref());
                    self.calls.insert(
                        id,
                        InFlightInvocation {
                            family,
                            call_index: index,
                            request_index: index,
                            can_poll,
                            process_id: None,
                            output: ToolOutput::default(),
                            failure_recorded: false,
                            output_truncated: false,
                        },
                    );
                }
                None
            }
            ToolEvent::Poll {
                id,
                process_id,
                read_only,
            } => {
                if id.is_empty() || !self.seen_calls.insert(id.clone()) {
                    if let Some(previous) = self.calls.remove(&id)
                        && let Some(previous_id) = previous.process_id
                    {
                        self.invalidate(previous_id);
                    }
                    self.invalidate(process_id);
                    return None;
                }
                if !readable || !read_only || self.invalid_processes.contains(&process_id) {
                    self.invalidate(process_id);
                    return None;
                }
                let Some(mut call) = self.running.remove(&process_id) else {
                    // An overlapping poll cannot inherit another poll's output.
                    // Also prevents a future exec from adopting an orphan id.
                    self.invalidate(process_id);
                    return None;
                };
                call.request_index = index;
                self.calls.insert(id, call);
                None
            }
            ToolEvent::Result { id, output } => {
                let call = id.as_deref().and_then(|id| self.calls.remove(id))?;
                if !readable || call.request_index >= index {
                    if let Some(process_id) = call.process_id {
                        self.invalidate(process_id);
                    }
                    return None;
                }
                self.finish(call, output)
            }
        }
    }

    fn finish(
        &mut self,
        mut call: InFlightInvocation,
        output: ToolOutput,
    ) -> Option<InvocationObservation> {
        if call
            .process_id
            .is_some_and(|id| self.invalid_processes.contains(&id))
        {
            return None;
        }
        let (running, chunk) = if call.can_poll {
            match execution_chunk(&output) {
                Ok(Some(chunk)) => (chunk.process_id, chunk.output),
                Ok(None) if call.process_id.is_none() => (None, output),
                _ => {
                    if let Some(process_id) = call.process_id {
                        self.invalidate(process_id);
                    }
                    return None;
                }
            }
        } else {
            (None, output)
        };
        if let Some(process_id) = running {
            if call
                .process_id
                .is_some_and(|previous| previous != process_id)
                || self.invalid_processes.contains(&process_id)
                || (call.process_id.is_none() && !self.seen_processes.insert(process_id))
            {
                if let Some(previous) = call.process_id {
                    self.invalidate(previous);
                }
                self.invalidate(process_id);
                return None;
            }
            call.process_id = Some(process_id);
        }
        call.append(chunk);
        // Decoded chunks can assemble an instruction that no individual source
        // row contained. Once detected, do not derive from this or later chunks.
        if call.can_poll
            && crate::policy::screen_external_text_for_ingestion(&call.output.text).instruction_like
        {
            if let Some(process_id) = call.process_id {
                self.invalidate(process_id);
            }
            return None;
        }
        let observation = InvocationObservation {
            family: call.family.clone(),
            call_index: call.call_index,
            output: call.output.clone(),
            new_failure: !call.failure_recorded,
            complete: running.is_none() && !call.output_truncated,
        };
        call.failure_recorded |= !failure_diagnostics(&call.output).is_empty();
        if let Some(process_id) = running {
            // Count streams awaiting a poll result too: moving a stream from
            // running to calls must not replenish its memory budget. At most
            // 32 * 64 KiB is retained (plus this observation's transient copy).
            let awaiting = self
                .calls
                .values()
                .filter(|call| call.process_id.is_some())
                .count();
            if self.running.len().saturating_add(awaiting) < MAX_PENDING_FAILURES {
                self.running.insert(process_id, call);
            } else {
                self.invalidate(process_id);
            }
        }
        Some(observation)
    }
}

struct ExecutionChunk {
    process_id: Option<i32>,
    output: ToolOutput,
}

/// Parse the actual unified-exec wrapper, not a status-looking line in stdout.
/// The upstream header has optional Chunk ID, Wall time, exactly one process
/// status, optional Original token count, then Output. A completed poll must
/// carry its process exit; a malformed wrapper never degrades to plain stdout.
fn execution_chunk(raw: &ToolOutput) -> std::result::Result<Option<ExecutionChunk>, ()> {
    let text = raw.text.as_str();
    if !text.starts_with("Chunk ID: ") && !text.starts_with("Wall time: ") {
        return Ok(None);
    }
    let (header, body) = text
        .split_once("\nOutput:")
        .or_else(|| text.split_once("\nFinal output:"))
        .ok_or(())?;
    if header.len() > 1024 {
        return Err(());
    }
    let body = if body.is_empty() {
        body
    } else {
        body.strip_prefix('\n').ok_or(())?
    };
    let mut seen = BTreeSet::new();
    let mut process_id = None;
    let mut exit_code = None;
    for line in header.lines() {
        let field = if let Some(id) = line.strip_prefix("Chunk ID: ") {
            if id.is_empty() {
                return Err(());
            }
            "chunk"
        } else if let Some(duration) = line.strip_prefix("Wall time: ") {
            let duration = duration
                .strip_suffix(" seconds")
                .ok_or(())?
                .parse::<f64>()
                .map_err(|_| ())?;
            if !duration.is_finite() || duration < 0.0 {
                return Err(());
            }
            "time"
        } else if let Some(id) = line.strip_prefix("Process running with session ID ") {
            process_id = Some(id.parse::<i32>().map_err(|_| ())?);
            "status"
        } else if let Some(code) = line.strip_prefix("Process exited with code ") {
            exit_code = Some(i64::from(code.parse::<i32>().map_err(|_| ())?));
            "status"
        } else if let Some(count) = line.strip_prefix("Original token count: ") {
            count.parse::<u64>().map_err(|_| ())?;
            "tokens"
        } else {
            return Err(());
        };
        if !seen.insert(field) {
            return Err(());
        }
    }
    if !seen.contains("time")
        || !seen.contains("status")
        || raw.exit_code.is_some_and(|code| Some(code) != exit_code)
    {
        return Err(());
    }
    Ok(Some(ExecutionChunk {
        process_id,
        output: ToolOutput {
            text: body.to_owned(),
            is_error: raw.is_error,
            exit_code,
        },
    }))
}

/// Verify a bounded tool-only interval between two admitted conversation
/// endpoints. This grants no retrieval authority to tool bodies and returns
/// none of their text. The caller retains the native endpoint identities and
/// verifies the complete source range, including overlapping or absent rows.
pub(crate) fn complete_tool_interlude(
    workspace_id: &str,
    session: &StoredSession,
    spans: &[StoredEvidenceSpan],
    before: &str,
    after: &str,
) -> bool {
    if spans.is_empty() || spans.len() > MAX_TOOL_INTERLUDE_ROWS {
        return false;
    }
    let mut bytes = before
        .len()
        .saturating_add(after.len())
        .saturating_add(spans.len() + 1);
    for span in spans {
        let row_bytes = span
            .excerpt
            .len()
            .saturating_add(span.metadata_json.as_deref().map_or(0, str::len));
        if row_bytes > 128 * 1024 {
            return false;
        }
        bytes = bytes.saturating_add(row_bytes);
    }
    if bytes > MAX_TOOL_INTERLUDE_BYTES {
        return false;
    }
    let mut decoded = String::with_capacity(bytes);
    decoded.push_str(before);
    let mut visible = String::with_capacity(bytes);
    visible.push_str(before);
    let mut ledger = InvocationLedger::default();
    let mut formats = std::collections::BTreeMap::new();
    let mut source_ids = BTreeSet::new();
    let mut previous_line: Option<u32> = None;
    let mut started = 0_usize;
    let mut completed = 0_usize;
    for (index, span) in spans.iter().enumerate() {
        if span.id.parse::<crate::models::EvidenceId>().is_err()
            || !source_ids.insert(span.id.as_str())
            || span.start_line == 0
            || span.start_line != span.end_line
            || previous_line.is_some_and(|line| line.checked_add(1) != Some(span.start_line))
            || !span.is_class_a_derivation_readable(workspace_id, session)
        {
            return false;
        }
        previous_line = Some(span.end_line);
        let Some((event, format)) = complete_tool_event(span) else {
            return false;
        };
        match &event {
            ToolEvent::Call { id, .. } | ToolEvent::Poll { id, .. } => {
                if id.trim().is_empty() || ledger.seen_calls.contains(id) {
                    return false;
                }
                let id = id.clone();
                let is_start = matches!(&event, ToolEvent::Call { .. });
                if let ToolEvent::Call { command, .. } = &event {
                    let Some(command) = command.as_deref() else {
                        return false;
                    };
                    decoded.push('\n');
                    decoded.push_str(command);
                    visible.push('\n');
                    visible.push_str(command);
                }
                if let ToolEvent::Poll { process_id, .. } = &event
                    && *process_id <= 0
                {
                    return false;
                }
                // observe returns None for both accepted calls and refused
                // events. Demand the actual transition, not just no output.
                let _ = ledger.observe(event, index, true);
                if !ledger.calls.contains_key(&id) {
                    return false;
                }
                formats.insert(id, format);
                started += usize::from(is_start);
            }
            ToolEvent::Result { id, output } => {
                let Some(id) = id.as_ref() else {
                    return false;
                };
                let Some(call) = ledger.calls.get(id) else {
                    return false;
                };
                if formats.remove(id) != Some(format) {
                    return false;
                }
                let body = match execution_chunk(output) {
                    Err(()) => return false,
                    Ok(Some(chunk))
                        if !call.can_poll || chunk.process_id.is_some_and(|id| id <= 0) =>
                    {
                        return false;
                    }
                    Ok(Some(chunk)) => chunk.output.text,
                    Ok(None) => output.text.clone(),
                };
                decoded.push('\n');
                decoded.push_str(&body);
                let Some(observed) = ledger.observe(event, index, true) else {
                    return false;
                };
                if observed.complete {
                    let Ok(text) = outcome::terminal_text(&observed.output.text) else {
                        return false;
                    };
                    if outcome::incomplete_execution_text(&text)
                        || !crate::cass::transcript::safe_decoded_window(&text)
                    {
                        return false;
                    }
                    // Normalize only complete streams: an ANSI sequence may
                    // itself cross a poll boundary. Never insert exec headers
                    // into either decoded screening representation.
                    visible.push('\n');
                    visible.push_str(&text);
                    completed += 1;
                }
            }
        }
    }
    decoded.push('\n');
    decoded.push_str(after);
    visible.push('\n');
    visible.push_str(after);
    started != 0
        && completed == started
        && ledger.calls.is_empty()
        && ledger.running.is_empty()
        && ledger.invalid_processes.is_empty()
        && formats.is_empty()
        && decoded.len() <= MAX_TOOL_INTERLUDE_BYTES
        && visible.len() <= MAX_TOOL_INTERLUDE_BYTES
        && crate::cass::transcript::safe_decoded_window(&decoded)
        && crate::cass::transcript::safe_decoded_window(&visible)
}

/// A completion interval cannot silently skip unknown blocks or salvage a
/// valid event from a mixed record. Reuse the ordinary tool decoders only
/// after proving the complete envelope names exactly one supported event.
#[derive(Clone, Copy, Eq, PartialEq)]
enum ToolRecordFormat {
    Claude,
    Codex,
}

fn complete_tool_event(span: &StoredEvidenceSpan) -> Option<(ToolEvent, ToolRecordFormat)> {
    use crate::cass::transcript::decode_unique_object;

    let record = decode_unique_object(&span.excerpt)?;
    let class = crate::policy::classify_transcript_record(&span.excerpt);
    if !matches!(class.span_kind, "tool_call" | "tool_result")
        || span.span_kind != class.span_kind
        || [
            "channel",
            "text",
            "summary",
            "reasoning",
            "thinking",
            "analysis",
        ]
        .iter()
        .any(|field| record.get(*field).is_some())
    {
        return None;
    }
    let (event, expected_role, format) = if let Some(payload) = record.get("payload") {
        if record.get("type").and_then(Value::as_str) != Some("response_item")
            || record.get("message").is_some()
            || record.get("content").is_some()
            || !payload.is_object()
            || [
                "message",
                "content",
                "text",
                "summary",
                "channel",
                "reasoning",
                "thinking",
            ]
            .iter()
            .any(|field| payload.get(*field).is_some())
        {
            return None;
        }
        let mut payload = payload.clone();
        match payload.get("type").and_then(Value::as_str)? {
            "function_call" => {
                if !matches!(
                    payload.get("name").and_then(Value::as_str),
                    Some(
                        "exec_command"
                            | "functions.exec_command"
                            | "shell"
                            | "functions.shell"
                            | "write_stdin"
                            | "functions.write_stdin"
                    )
                ) || payload.get("action").is_some()
                {
                    return None;
                }
                let arguments = match payload.get("arguments")? {
                    Value::String(text) => decode_unique_object(text)?,
                    arguments if arguments.is_object() => arguments.clone(),
                    _ => return None,
                };
                payload["arguments"] = arguments;
                (
                    codex_payload_event(&payload)?,
                    "assistant",
                    ToolRecordFormat::Codex,
                )
            }
            "function_call_output" => {
                let raw = match payload.get("output")? {
                    Value::String(text) if text.trim_start().starts_with('{') => {
                        decode_unique_object(text)?
                    }
                    output => output.clone(),
                };
                let output = outcome::codex_interlude_output(&raw)?;
                // The ordinary decoder intentionally retains malformed output
                // as failure evidence. It cannot establish a complete bridge.
                if output.is_error == Some(true)
                    || (output.exit_code.is_none()
                        && !matches!(execution_chunk(&output), Ok(Some(_))))
                {
                    return None;
                }
                payload["output"] = raw;
                (
                    codex_payload_event(&payload)?,
                    "tool",
                    ToolRecordFormat::Codex,
                )
            }
            _ => return None,
        }
    } else {
        if !matches!(
            record.get("type").and_then(Value::as_str),
            None | Some("assistant" | "user" | "message")
        ) {
            return None;
        }
        let message = if let Some(message) = record.get("message") {
            if record.get("content").is_some() || !message.is_object() {
                return None;
            }
            message
        } else {
            &record
        };
        if [
            "payload",
            "text",
            "summary",
            "channel",
            "reasoning",
            "thinking",
        ]
        .iter()
        .any(|field| message.get(*field).is_some())
            || record.get("toolUseResult").is_some_and(|value| {
                !outcome::execution_controls_allow_completion(value)
                    || value.get("backgroundTaskId").is_some()
            })
        {
            return None;
        }
        let [block] = message.get("content")?.as_array()?.as_slice() else {
            return None;
        };
        let expected_role = match block.get("type").and_then(Value::as_str)? {
            "tool_use" if block.get("name").and_then(Value::as_str) == Some("Bash") => {
                if block
                    .as_object()?
                    .keys()
                    .any(|key| !matches!(key.as_str(), "type" | "id" | "name" | "input"))
                    || block.get("input")?.get("cmd").is_some()
                    || block
                        .get("input")?
                        .get("run_in_background")
                        .is_some_and(|value| value.as_bool() != Some(false))
                {
                    return None;
                }
                "assistant"
            }
            "tool_result" => {
                if block.as_object()?.keys().any(|key| {
                    !matches!(
                        key.as_str(),
                        "type" | "tool_use_id" | "content" | "is_error"
                    )
                }) || block
                    .get("is_error")
                    .is_some_and(|value| !value.is_boolean())
                {
                    return None;
                }
                "user"
            }
            _ => return None,
        };
        if class.role != Some(expected_role) {
            return None;
        }
        (
            claude_block_event(block)?,
            expected_role,
            ToolRecordFormat::Claude,
        )
    };
    if class.role.is_some_and(|role| role != expected_role)
        || (class.role.is_some() && span.role.as_deref() != class.role)
        || span
            .role
            .as_deref()
            .is_some_and(|role| role != expected_role)
        || match &event {
            ToolEvent::Call { .. } | ToolEvent::Poll { .. } => span.span_kind != "tool_call",
            ToolEvent::Result { .. } => span.span_kind != "tool_result",
        }
    {
        return None;
    }
    Some((event, format))
}

/// Walk a session in transcript order and pair failures with the success that
/// verified their fix. Pure over the given rows.
pub(crate) fn session_failure_arcs(
    workspace_id: &str,
    session: &StoredSession,
    spans: &[StoredEvidenceSpan],
) -> Vec<FailureArc> {
    let mut ledger = InvocationLedger::default();
    let mut pending: Vec<PendingFailure> = Vec::new();
    let mut arcs = Vec::new();

    for (index, span) in spans.iter().enumerate() {
        if span.workspace_id != workspace_id
            || span.session_id != session.id
            || crate::core::incident_card::proof::requires_proof(span)
        {
            continue;
        }
        let events = match span.span_kind.as_str() {
            "tool_call" | "tool_result" => tool_events(&span.excerpt),
            _ => Vec::new(),
        };
        for event in events {
            let Some(observed) = ledger.observe(
                event,
                index,
                span.is_class_a_derivation_readable(workspace_id, session),
            ) else {
                continue;
            };
            // The final output, not the first useful poll, owns both the
            // diagnostic snapshot and the complete failure's proof boundary.
            let diagnostics = failure_diagnostics(&observed.output);
            for failure in pending
                .iter_mut()
                .filter(|failure| failure.attempt_id == spans[observed.call_index].id)
            {
                failure.refresh(&observed, index, &diagnostics);
            }
            if diagnostics.is_empty() {
                if observed.complete && observed.output.succeeded() {
                    resolve_pending(
                        &mut pending,
                        &mut arcs,
                        &observed.family,
                        observed.call_index,
                        index,
                        span,
                        &observed.output,
                        spans,
                        workspace_id,
                        session,
                    );
                }
                continue;
            }
            if !observed.new_failure {
                // Refresh the existing incident, never create one per poll.
                continue;
            }
            if pending.len() == MAX_PENDING_FAILURES {
                arcs.push(pending.remove(0).into_arc(None));
            }
            pending.push(PendingFailure {
                index,
                complete: observed.complete,
                failure_id: span.id.clone(),
                attempt_id: spans[observed.call_index].id.clone(),
                symptom: symptom_line(&observed.output),
                family: observed.family,
                diagnostics,
                test_requirement: test_coverage::Requirement::capture(
                    &observed.output,
                    observed.complete,
                ),
            });
        }
    }
    arcs.extend(pending.into_iter().map(|failure| failure.into_arc(None)));
    arcs.sort_by(|left, right| left.failure_id.cmp(&right.failure_id));
    arcs
}

#[allow(clippy::too_many_arguments)]
fn resolve_pending(
    pending: &mut Vec<PendingFailure>,
    arcs: &mut Vec<FailureArc>,
    family: &CommandFamily,
    success_call_index: usize,
    success_index: usize,
    success: &StoredEvidenceSpan,
    success_output: &ToolOutput,
    spans: &[StoredEvidenceSpan],
    workspace_id: &str,
    session: &StoredSession,
) {
    let test_proof = if pending
        .iter()
        .any(|failure| failure.test_requirement.is_guarded())
    {
        test_coverage::Proof::capture(success_output)
    } else {
        test_coverage::Proof::default()
    };
    let mut still_pending = Vec::with_capacity(pending.len());
    for failure in pending.drain(..) {
        if !failure.complete
            || !family.verifies(&failure.family)
            || !failure.test_requirement.is_verified_by(&test_proof)
        {
            still_pending.push(failure);
            continue;
        }
        let Some(range) = repair_span_range(failure.index, success_call_index, success_index)
        else {
            still_pending.push(failure);
            continue;
        };
        let Some(turns) = spans.get(range) else {
            still_pending.push(failure);
            continue;
        };
        // Only explanations observed before the verifying command started can
        // be credited to that run. Narration is not a helpful repair, and a
        // message written while the command was running is not verified by it.
        // A successful retry may still record proof without a repair or card.
        let mut repair_ids = turns
            .iter()
            .rev()
            .filter(|span| {
                !crate::core::incident_card::proof::requires_proof(span)
                    && span.span_kind == "message"
                    && span.role.as_deref() == Some("assistant")
                    && span.is_derivation_admitted_for_session(workspace_id, session)
                    && crate::core::incident_card::explains_a_fix(
                        &span.reader_body(),
                        failure.symptom.as_deref(),
                    )
            })
            .take(MAX_REPAIR_TURNS + 1)
            .map(|span| span.id.clone())
            .collect::<Vec<_>>();
        // A capped suffix can omit an essential step or an earlier refutation.
        // Keep the completed retry as proof, but never attribute an incomplete
        // repair set to that success.
        if repair_ids.len() > MAX_REPAIR_TURNS {
            repair_ids.clear();
        }
        arcs.push(failure.into_arc(Some(Resolution {
            proof_id: success.id.clone(),
            proof_family: family.clone(),
            repair_ids,
        })));
    }
    *pending = still_pending;
}

/// A result delivered later is not necessarily a command run later. Require
/// failure -> verifying call -> result in distinct source spans. Equal-index
/// events inside a bundled result cannot invent an intervening repair, and
/// cannot produce the reversed slice that previously panicked during import.
fn repair_span_range(
    failure_index: usize,
    call_index: usize,
    result_index: usize,
) -> Option<std::ops::Range<usize>> {
    (failure_index < call_index && call_index < result_index).then(|| failure_index + 1..call_index)
}

/// A readable command label plus a private invocation binding. The label is
/// for incident-card presentation only; it never establishes proof coverage.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CommandFamily {
    program: String,
    subcommand: Option<String>,
    verification_scope: Option<String>,
}

impl std::fmt::Display for CommandFamily {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.subcommand {
            Some(subcommand) => write!(formatter, "{} {subcommand}", self.program),
            None => formatter.write_str(&self.program),
        }
    }
}

impl CommandFamily {
    /// Parse the command a tool call ran. Shell wrappers, `cd ... &&`
    /// prefixes, environment assignments and `rch exec --` are looked through
    /// so `cd repo && RUST_LOG=1 cargo test x` is `cargo test`.
    pub(crate) fn parse(command: &str) -> Option<Self> {
        let segment = command
            .split("&&")
            .flat_map(|part| part.split(';'))
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .last()?;
        let segment = segment.split('|').next()?.trim();
        let mut tokens = segment
            .split_whitespace()
            .map(|token| token.trim_matches(|ch| ch == '"' || ch == '\''))
            .filter(|token| !token.is_empty())
            .collect::<Vec<_>>();
        loop {
            let Some(first) = tokens.first().copied() else {
                return None;
            };
            let is_assignment = first.contains('=') && !first.starts_with('-');
            if is_assignment || matches!(first, "sudo" | "time" | "env" | "nice" | "command") {
                tokens.remove(0);
                continue;
            }
            if program_name(first) == "rch" {
                let separator = tokens.iter().position(|token| *token == "--")?;
                tokens.drain(..=separator);
                continue;
            }
            break;
        }
        let program = program_name(tokens.first()?).to_owned();
        let subcommand = tokens
            .iter()
            .skip(1)
            .find(|token| !token.starts_with('-') && !token.starts_with('+'))
            .filter(|_| takes_subcommand(&program))
            .map(|token| (*token).to_owned());
        Some(Self {
            program,
            subcommand,
            verification_scope: proof_command(command)
                .map(|command| blake3::hash(command.as_bytes()).to_hex().to_string()),
        })
    }

    fn bind_context(&mut self, context: Option<&str>) {
        self.verification_scope =
            self.verification_scope
                .as_deref()
                .zip(context)
                .map(|(command, context)| {
                    let mut hasher = blake3::Hasher::new();
                    hasher.update(b"ee.cass.repair_invocation.v1\0");
                    for field in [command, context] {
                        hasher.update(&(field.len() as u64).to_le_bytes());
                        hasher.update(field.as_bytes());
                    }
                    hasher.finalize().to_hex().to_string()
                });
    }

    /// Require an exact invocation and context. Even a rustc error may be in
    /// a bin, integration test, feature, package or target that a different
    /// successful cargo command never compiled. Do not infer set inclusion
    /// from a family name, nor equate two missing bindings.
    fn verifies(&self, failed: &Self) -> bool {
        self.program == failed.program
            && self.subcommand == failed.subcommand
            && self
                .verification_scope
                .as_ref()
                .is_some_and(|scope| failed.verification_scope.as_ref() == Some(scope))
    }
}

/// Deliberately not a shell parser. Only a literal command, optionally behind
/// literal `cd ... &&` prefixes, can be a whole-process success proof. A
/// pipeline's exit may belong to `tail`, and shell lists, substitutions and
/// dynamic paths cannot be certified by a single tool-level status. Such
/// commands still contribute failure fingerprints, but not repair proofs.
/// Keep all argument bytes: package, target, features, filters, toolchain,
/// profile and environment assignments must not collapse to a family label.
fn proof_command(command: &str) -> Option<&str> {
    if command.chars().any(|ch| {
        ch.is_control()
            || matches!(
                ch,
                '|' | ';' | '$' | '`' | '<' | '>' | '(' | ')' | '{' | '}' | '#' | '~' | '\\'
            )
    }) {
        return None;
    }
    let command = command.trim();
    let mut segments = command.split("&&").peekable();
    while let Some(segment) = segments.next() {
        let words = segment.split_whitespace().collect::<Vec<_>>();
        if words.is_empty() || segment.contains('&') {
            return None;
        }
        if segments.peek().is_some() {
            let path = match words.as_slice() {
                ["cd", path] | ["cd", "--", path] => *path,
                _ => return None,
            };
            if path.starts_with('-') || path.contains(['*', '?', '[', ']', '\'', '"']) {
                return None;
            }
        } else if words.iter().any(|word| {
            matches!(
                *word,
                "--help" | "-h" | "--version" | "-V" | "--list" | "--dry-run" | "--no-run"
            )
        }) {
            return None;
        }
    }
    (!command.is_empty()).then_some(command)
}

/// Bind the tool and its argument structure, including cwd/workdir, env,
/// shell, login mode and unknown future options. Only observational controls
/// are excluded. In particular, argv boundaries are preserved even though the
/// readable command label joins argv with spaces. Hashes, not paths or env
/// values, travel with an arc. Map-order differences are conservative misses.
fn call_context(tool: &str, arguments: &Value) -> Option<String> {
    let fields = arguments.as_object()?;
    let selected = fields
        .iter()
        .filter(|(key, _)| {
            !matches!(
                key.as_str(),
                "description" | "yield_time_ms" | "max_output_tokens" | "timeout_ms" | "timeout"
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let encoded = serde_json::to_vec(&(tool, selected)).ok()?;
    Some(blake3::hash(&encoded).to_hex().to_string())
}

fn program_name(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

fn takes_subcommand(program: &str) -> bool {
    matches!(
        program,
        "cargo" | "npm" | "pnpm" | "yarn" | "go" | "git" | "make" | "just" | "uv" | "poetry"
    )
}

/// One tool record found in a transcript line.
#[derive(Clone, Debug, Eq, PartialEq)]
enum ToolEvent {
    Call {
        id: String,
        command: Option<String>,
        context: Option<String>,
        can_poll: bool,
    },
    Poll {
        id: String,
        process_id: i32,
        read_only: bool,
    },
    Result {
        id: Option<String>,
        output: ToolOutput,
    },
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ToolOutput {
    text: String,
    is_error: Option<bool>,
    exit_code: Option<i64>,
}

impl ToolOutput {
    fn metadata_failed(&self) -> bool {
        self.is_error == Some(true) || self.exit_code.is_some_and(|code| code != 0)
    }

    /// Failure and completion are distinct: unrecognized stdout is neither.
    fn failed(&self) -> bool {
        if let Ok(Some(decoded)) = compiler::inspect(&self.text)
            && decoded.go_test_coverage.is_some()
        {
            // Printed test logs are data; Go's validated lifecycle and the
            // tool's exit status establish failure, not error-looking stdout.
            return self.metadata_failed() || decoded.failed;
        }
        match test_coverage::nextest::decode(&self.text) {
            Ok(Some(decoded)) => return self.metadata_failed() || decoded.failed,
            Err(()) => return self.metadata_failed(),
            Ok(None) => {}
        }
        match test_coverage::node::decode(&self.text) {
            Ok(Some(decoded)) => return self.metadata_failed() || decoded.output.failed,
            // A partial native diagnostic is data, not generic shell stderr.
            // Completion still fails closed until the whole report validates.
            Err(()) => return self.metadata_failed(),
            Ok(None) => {}
        }
        match test_coverage::javascript::inspect_terminal(&self.text) {
            Ok(Some(output)) => return self.metadata_failed() || output.failed,
            Err(()) => return self.metadata_failed(),
            Ok(None) => {}
        }
        match typescript::decode(&self.text) {
            Ok(Some(_)) => return true,
            Err(()) => return self.metadata_failed(),
            Ok(None) => {}
        }
        outcome::failed(self)
            || test_coverage::python::decode(&self.text)
                .is_ok_and(|decoded| decoded.is_some_and(|decoded| decoded.failed))
    }

    fn succeeded(&self) -> bool {
        if let Ok(Some(decoded)) = compiler::inspect(&self.text)
            && decoded.go_test_coverage.is_some()
        {
            // Native test stdout can print exit-looking text. The report
            // validates subjects; only decoded tool metadata ends the process.
            return decoded.allows_completion
                && (self.is_error == Some(false) || self.exit_code == Some(0))
                && outcome::succeeded(self);
        }
        match test_coverage::nextest::decode(&self.text) {
            Ok(Some(decoded)) => {
                // Captured test stdout cannot supply the process exit.
                return decoded.allows_completion
                    && (self.is_error == Some(false) || self.exit_code == Some(0))
                    && outcome::succeeded(self);
            }
            Err(()) => return false,
            Ok(None) => {}
        }
        match test_coverage::node::decode(&self.text) {
            Ok(Some(decoded)) => {
                // Exit-looking lines inside TAP comments/YAML cannot supply
                // process completion. Codex wrappers are already decoded into
                // exit_code; Claude supplies an explicit tool result status.
                return decoded.output.allows_completion
                    && (self.is_error == Some(false) || self.exit_code == Some(0))
                    && outcome::succeeded(self);
            }
            Err(()) => return false,
            Ok(None) => {}
        }
        match test_coverage::javascript::inspect_terminal(&self.text) {
            Ok(Some(output)) => {
                // Native report bodies may contain printed exit-looking text.
                // Only the tool's decoded metadata establishes completion.
                return output.allows_completion
                    && (self.is_error == Some(false) || self.exit_code == Some(0))
                    && outcome::succeeded(self);
            }
            Err(()) => return false,
            Ok(None) => {}
        }
        match test_coverage::python::decode(&self.text) {
            Ok(Some(decoded)) if !decoded.allows_completion => return false,
            Err(()) => return false,
            _ => {}
        }
        outcome::succeeded(self)
    }
}

/// Tool calls and results in one transcript excerpt: Claude Code
/// `tool_use`/`tool_result` content blocks and Codex
/// `function_call`/`function_call_output` payloads.
fn tool_events(excerpt: &str) -> Vec<ToolEvent> {
    // Reject incomplete windows as a whole; a valid prefix must not turn a
    // malformed or truncated trailing result into successful repair evidence.
    if excerpt.len() > 1024 * 1024 {
        return Vec::new();
    }
    let mut events = Vec::new();
    for record in serde_json::Deserializer::from_str(excerpt).into_iter::<Value>() {
        let Ok(record) = record else {
            return Vec::new();
        };
        let content = record
            .get("message")
            .and_then(|message| message.get("content"))
            .or_else(|| record.get("content"));
        if let Some(blocks) = content.and_then(Value::as_array) {
            for block in blocks {
                if let Some(event) = claude_block_event(block) {
                    events.push(event);
                }
            }
        }
        if let Some(payload) = record.get("payload").filter(|payload| payload.is_object()) {
            if let Some(event) = codex_payload_event(payload) {
                events.push(event);
            }
        }
    }
    events
}

fn claude_block_event(block: &Value) -> Option<ToolEvent> {
    match block.get("type").and_then(Value::as_str)? {
        "tool_use" => Some(ToolEvent::Call {
            id: block.get("id").and_then(Value::as_str)?.to_owned(),
            command: block
                .get("input")
                .and_then(|input| input.get("command"))
                .and_then(command_text),
            context: block.get("input").and_then(|input| {
                call_context(
                    block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("tool_use"),
                    input,
                )
            }),
            can_poll: false,
        }),
        "tool_result" => Some(ToolEvent::Result {
            id: block
                .get("tool_use_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            output: ToolOutput {
                text: content_text(block.get("content")?)?,
                is_error: block
                    .get("is_error")
                    .map(|value| value.as_bool().unwrap_or(true)),
                exit_code: None,
            },
        }),
        _ => None,
    }
}

fn codex_payload_event(payload: &Value) -> Option<ToolEvent> {
    let call_id = payload.get("call_id").and_then(Value::as_str);
    match payload.get("type").and_then(Value::as_str)? {
        "function_call" | "local_shell_call" | "custom_tool_call" => {
            let arguments = match payload.get("arguments") {
                Some(Value::String(arguments)) => serde_json::from_str::<Value>(arguments).ok(),
                Some(arguments) => Some(arguments.clone()),
                None => payload.get("action").cloned(),
            };
            let tool_name = payload.get("name").and_then(Value::as_str);
            if matches!(tool_name, Some("write_stdin" | "functions.write_stdin")) {
                let arguments = arguments.as_ref()?;
                let process_id = i32::try_from(arguments.get("session_id")?.as_i64()?).ok()?;
                let read_only = arguments
                    .get("chars")
                    .is_none_or(|value| value.as_str() == Some(""))
                    && arguments.as_object()?.keys().all(|key| {
                        matches!(
                            key.as_str(),
                            "session_id" | "chars" | "yield_time_ms" | "max_output_tokens"
                        )
                    });
                return Some(ToolEvent::Poll {
                    id: call_id?.to_owned(),
                    process_id,
                    read_only,
                });
            }
            let command = arguments.as_ref().and_then(command_argument);
            Some(ToolEvent::Call {
                id: call_id?.to_owned(),
                command,
                context: arguments.as_ref().and_then(|arguments| {
                    call_context(
                        payload
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("local_shell_call"),
                        arguments,
                    )
                }),
                can_poll: matches!(tool_name, Some("exec_command" | "functions.exec_command")),
            })
        }
        "function_call_output" | "local_shell_call_output" | "custom_tool_call_output" => {
            Some(ToolEvent::Result {
                id: call_id.map(str::to_owned),
                // Consume a known call even when its result is malformed. A
                // later duplicate must not replace that refusal with success.
                output: payload
                    .get("output")
                    .and_then(outcome::codex_output)
                    .unwrap_or_else(|| ToolOutput {
                        is_error: Some(true),
                        ..ToolOutput::default()
                    }),
            })
        }
        _ => None,
    }
}

/// Codex exec_command uses `cmd`; older shell tools use `command`. Multiple
/// command fields are ambiguous, not a reason to choose one by map order.
fn command_argument(arguments: &Value) -> Option<String> {
    match (arguments.get("command"), arguments.get("cmd")) {
        (Some(command), None) | (None, Some(command)) => command_text(command),
        _ => None,
    }
}

/// A command given as a string, or as an argv array such as
/// `["bash", "-lc", "cargo test"]`.
fn command_text(value: &Value) -> Option<String> {
    if let Some(command) = value.as_str() {
        return Some(command.to_owned());
    }
    let argv = value
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    match argv.as_slice() {
        [shell, flag, script]
            if matches!(program_name(shell), "bash" | "sh" | "zsh")
                && matches!(*flag, "-c" | "-lc") =>
        {
            Some((*script).to_owned())
        }
        _ => Some(argv.join(" ")),
    }
}

fn content_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block {
                Value::String(text) => Some(text.as_str()),
                Value::Object(_) if block.get("type").and_then(Value::as_str) == Some("text") => {
                    block.get("text").and_then(Value::as_str)
                }
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .map(|parts| parts.join("\n")),
        _ => None,
    }
}

/// Structured diagnostics in a failing tool result: native error envelopes,
/// every distinct rustc error code, or the first failing test. Generic
/// non-zero exits (a `grep` that matched nothing) carry no reusable error
/// class and record nothing. Messages are secret-redacted before they are
/// canonicalized, and only masked signatures are ever stored.
pub(crate) fn failure_diagnostics(output: &ToolOutput) -> Vec<CanonicalDiagnostic> {
    match traceback::decode(&output.text) {
        Ok(Some(diagnostics)) => return diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::nextest::decode(&output.text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::node::decode(&output.text) {
        Ok(Some(decoded)) => return decoded.output.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::python::decode(&output.text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::javascript::inspect_terminal(&output.text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match typescript::decode(&output.text) {
        Ok(Some(diagnostics)) => return diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match cargo_text::decode(&output.text) {
        Ok(Some(diagnostics)) => return diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    if output.text.trim_start().starts_with(['{', '[']) {
        // A diagnostic-looking string inside arbitrary JSON is data, not a
        // compiler failure. Structured output must match its complete schema.
        return structured_error_diagnostics(&output.text);
    }
    match compiler::inspect(&output.text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    let text = bounded(&output.text);
    let mut seen = BTreeSet::new();
    let mut diagnostics = Vec::new();
    for line in text.lines() {
        let Some((code, message)) = rustc_error_line(line) else {
            continue;
        };
        if seen.insert(code.to_owned()) {
            let message = crate::policy::redact_secret_like_content(message).content;
            diagnostics.push(from_rustc(Some(code), &message));
            if diagnostics.len() == MAX_DIAGNOSTICS_PER_FAILURE {
                break;
            }
        }
    }
    if !diagnostics.is_empty() {
        return diagnostics;
    }
    if text.contains("test result: FAILED") {
        if let Some(line) = text.lines().map(str::trim).find(|line| {
            line.starts_with("test ") && line.ends_with("FAILED") || line.contains("panicked at")
        }) {
            let message = crate::policy::redact_secret_like_content(line).content;
            diagnostics.push(from_cargo(None, &format!("test failed: {message}")));
        }
    }
    diagnostics
}

#[derive(serde::Deserialize)]
struct StructuredErrorEnvelope {
    schema: String,
    success: Option<bool>,
    exit_code: Option<i64>,
    verdict: Option<String>,
    status: Option<String>,
    verification_attribution: Option<String>,
    abstention_reason: Option<Value>,
    timed_out: Option<bool>,
    error: Option<StructuredEeError>,
    known_blocker: Option<StructuredRchBlocker>,
    #[serde(default)]
    degraded_codes: Vec<String>,
    stderr_tail: Option<String>,
}

#[derive(serde::Deserialize)]
struct StructuredEeError {
    code: String,
    message: String,
}

#[derive(serde::Deserialize)]
struct StructuredRchBlocker {
    schema: Option<String>,
    blocker_kind: Option<String>,
}

/// Read one complete error document. Typed deserialization rejects duplicate
/// schema, success, code and blocker fields rather than choosing the last one.
/// Neither a nested example nor a valid prefix of truncated JSON is evidence.
fn structured_error_envelope(text: &str) -> Option<StructuredErrorEnvelope> {
    if text.len() > MAX_SCANNED_OUTPUT_BYTES || !text.trim_start().starts_with('{') {
        return None;
    }
    serde_json::from_str(text).ok()
}

fn stable_error_code(code: &str) -> bool {
    (1..=128).contains(&code.len())
        && code.as_bytes()[0].is_ascii_alphabetic()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Infer the same native fingerprint from a command's complete structured
/// diagnostic that CASS import records. Public readers can reuse this before
/// their free-text fallback, so imported errors and later logs share a key.
pub(crate) fn structured_error_diagnostics(text: &str) -> Vec<CanonicalDiagnostic> {
    match traceback::decode(text) {
        Ok(Some(diagnostics)) => return diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::nextest::decode(text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::node::decode(text) {
        Ok(Some(decoded)) => return decoded.output.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::python::decode(text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match test_coverage::javascript::inspect_terminal(text) {
        Ok(Some(decoded)) => return decoded.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match typescript::decode(text) {
        Ok(Some(diagnostics)) => return diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match cargo_text::decode(text) {
        Ok(Some(diagnostics)) => return diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    match compiler::inspect(text) {
        Ok(Some(output)) => return output.diagnostics,
        Err(()) => return Vec::new(),
        Ok(None) => {}
    }
    let Some(envelope) = structured_error_envelope(text) else {
        return Vec::new();
    };
    match envelope.schema.as_str() {
        "ee.error.v2" if envelope.success != Some(true) => envelope
            .error
            .filter(|error| stable_error_code(&error.code) && !error.message.trim().is_empty())
            .map(|error| {
                let message = crate::policy::redact_secret_like_content(&error.message).content;
                vec![from_ee_error(&error.code, &message)]
            })
            .unwrap_or_default(),
        "ee.rch.verify.v1" if envelope.success == Some(false) => {
            let kind = envelope
                .known_blocker
                .as_ref()
                .filter(|blocker| blocker.schema.as_deref() == Some("ee.rch.known_blocker.v1"))
                .and_then(|blocker| blocker.blocker_kind.as_deref())
                .filter(|kind| stable_error_code(kind))
                .or_else(|| rch_blocker_kind(&envelope.degraded_codes));
            let Some(kind) = kind else {
                return Vec::new();
            };
            let message = envelope
                .stderr_tail
                .as_deref()
                .and_then(|tail| tail.lines().map(str::trim).find(|line| !line.is_empty()))
                .unwrap_or(kind);
            let message = crate::policy::redact_secret_like_content(message).content;
            // These verifier envelopes identify a blocker kind, but do not
            // declare a diagnostic stage. Do not invent one from command_kind.
            vec![from_rch_blocker(kind, "", &message)]
        }
        _ => Vec::new(),
    }
}

/// Older verifier reports predate typed known_blocker records. Recognize only
/// the explicit blocker codes emitted by scripts/rch_verify.sh, in that
/// producer's priority order; generic remote-command failure is not a class.
fn rch_blocker_kind(codes: &[String]) -> Option<&'static str> {
    [
        (
            "rch_verify_cargo_workspace_inheritance_blocked",
            "cargo_workspace_inheritance",
        ),
        (
            "rch_verify_cargo_path_dependency_version_blocked",
            "cargo_path_dependency_version",
        ),
        (
            "rch_verify_client_daemon_version_skew",
            "client_daemon_version_skew",
        ),
        (
            "rch_verify_remote_checkout_incomplete",
            "remote_checkout_incomplete",
        ),
        ("rch_verify_worker_disk_full", "worker_disk_full"),
        (
            "rch_verify_all_workers_preflight_failed",
            "all_workers_preflight_failed",
        ),
        (
            "rch_verify_worker_health_threshold_blocked",
            "worker_health_threshold",
        ),
        (
            "rch_verify_remote_transport_timeout",
            "remote_transport_timeout",
        ),
        ("rch_verify_capacity_or_timeout", "capacity_or_timeout"),
        ("rch_verify_no_worker_capacity", "no_worker_capacity"),
        ("rch_verify_topology_blocked", "topology_blocked"),
        (
            "rch_verify_local_fallback_refused",
            "local_fallback_refused",
        ),
    ]
    .into_iter()
    .find_map(|(code, kind)| {
        codes
            .iter()
            .any(|observed| observed == code)
            .then_some(kind)
    })
}

/// The native envelope itself can contradict an optimistic tool exit. Even a
/// failure with no supported diagnostic code must never certify another fix.
fn structured_error_reports_failure(text: &str) -> bool {
    if let Ok(Some(output)) = compiler::inspect(text) {
        return output.failed;
    }
    #[derive(serde::Deserialize)]
    struct Status {
        schema: String,
        success: Option<bool>,
    }
    if text.len() > MAX_SCANNED_OUTPUT_BYTES || !text.trim_start().starts_with('{') {
        return false;
    }
    serde_json::from_str::<Status>(text).is_ok_and(|status| {
        status.schema == "ee.error.v2"
            || (status.schema == "ee.rch.verify.v1" && status.success == Some(false))
    })
}

/// A successful wrapper can print a refusal or an abstention. Inspect native
/// completion at the end of an invocation without latching an incomplete JSON
/// chunk as failure while more bytes are still arriving.
fn structured_output_allows_completion(text: &str) -> bool {
    // A malformed native report is not a clean run, even when its wrapper
    // claims exit zero. Quiet stdout still requires independent completion.
    if !matches!(typescript::decode(text), Ok(None)) {
        return false;
    }
    if text.len() > MAX_SCANNED_OUTPUT_BYTES {
        return false;
    }
    match compiler::inspect(text) {
        Ok(Some(output)) => return output.allows_completion,
        Err(()) => return false,
        Ok(None) => {}
    }
    let start = text.trim_start();
    if !start.starts_with(['{', '[']) {
        return true;
    }
    if start.starts_with('[') {
        // Unrecognized arrays remain ordinary data. Recognized checker arrays
        // above must validate completely and cannot prove an empty analysis.
        return serde_json::from_str::<Value>(text).is_ok();
    }
    #[derive(serde::Deserialize)]
    struct Schema {
        schema: Option<String>,
    }
    let Ok(schema) = serde_json::from_str::<Schema>(text) else {
        // This also rejects duplicate schema fields before any map parser can
        // hide a native failure behind a second, unrelated schema value.
        return false;
    };
    match schema.schema.as_deref() {
        Some("ee.error.v2") => false,
        Some("ee.rch.verify.v1") => structured_error_envelope(text).is_some_and(|envelope| {
            envelope.success == Some(true)
                && envelope.exit_code == Some(0)
                && envelope
                    .verdict
                    .as_deref()
                    .is_none_or(|verdict| verdict == "passed")
                && envelope
                    .status
                    .as_deref()
                    .is_none_or(|status| status == "remote_pass")
                && envelope
                    .verification_attribution
                    .as_deref()
                    .is_none_or(|attribution| !attribution.starts_with("not_run"))
                && envelope.abstention_reason.is_none()
                && envelope.timed_out != Some(true)
                && envelope.known_blocker.is_none()
                && rch_blocker_kind(&envelope.degraded_codes).is_none()
                && !envelope.degraded_codes.iter().any(|code| {
                    matches!(
                        code.as_str(),
                        "rch_verify_remote_command_failed"
                            | "rch_verify_local_fallback_detected"
                            | "rch_verify_remote_marker_missing"
                            | "rch_verify_not_offloaded"
                            | "rch_verify_build_admission_denied"
                            | "rch_verify_known_blocker_active"
                            | "rch_verify_proof_broker_reuse_existing"
                    ) || (code.starts_with("rch_verify_proof_broker_")
                        && !matches!(
                            code.as_str(),
                            "rch_verify_proof_broker_bypassed"
                                | "rch_verify_proof_broker_source_state_mismatch"
                        ))
                })
        }),
        Some("ee.response.v2") => structured_error_envelope(text)
            .is_some_and(|envelope| envelope.success == Some(true) && envelope.error.is_none()),
        _ => true,
    }
}

/// The line an agent would read first in a failing output: the first rustc
/// error (with the `-->` location that follows it), else the first failing
/// test or panic. Secret-redacted; never the whole log.
fn symptom_line(output: &ToolOutput) -> Option<String> {
    match traceback::decode(&output.text) {
        Ok(Some(diagnostics)) => {
            return diagnostics
                .first()
                .map(|diagnostic| diagnostic.message_template.clone());
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    match test_coverage::nextest::decode(&output.text) {
        Ok(Some(decoded)) => {
            return decoded
                .diagnostics
                .first()
                .map(|diagnostic| diagnostic.message_template.clone());
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    match test_coverage::node::decode(&output.text) {
        Ok(Some(decoded)) => {
            return decoded
                .output
                .diagnostics
                .first()
                .map(|diagnostic| diagnostic.message_template.clone());
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    match test_coverage::python::decode(&output.text) {
        Ok(Some(decoded)) => return decoded.symptom,
        Err(()) => return None,
        Ok(None) => {}
    }
    match test_coverage::javascript::inspect_terminal(&output.text) {
        Ok(Some(decoded)) => {
            return decoded
                .diagnostics
                .first()
                .map(|diagnostic| diagnostic.message_template.clone());
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    match typescript::decode(&output.text) {
        Ok(Some(diagnostics)) => {
            return diagnostics.first().map(|diagnostic| {
                format!(
                    "{}: {}",
                    diagnostic.layered_key().key,
                    diagnostic.message_template
                )
            });
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    match cargo_text::decode(&output.text) {
        Ok(Some(diagnostics)) => {
            return diagnostics
                .first()
                .and_then(|diagnostic| cargo_text::symptom(&output.text, diagnostic));
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    if output.text.trim_start().starts_with(['{', '[']) {
        // Native structured errors have a useful masked description even when
        // their raw envelope is not admissible reader content. Cards show that
        // description, never the schema, private verifier paths or raw tails.
        return structured_error_diagnostics(&output.text)
            .first()
            .map(|diagnostic| {
                format!(
                    "{}: {}",
                    diagnostic.layered_key().key,
                    diagnostic.message_template
                )
            });
    }
    match compiler::inspect(&output.text) {
        Ok(Some(decoded)) => {
            return decoded
                .diagnostics
                .first()
                .map(|diagnostic| diagnostic.message_template.clone());
        }
        Err(()) => return None,
        Ok(None) => {}
    }
    let text = bounded(&output.text);
    let lines = text.lines().map(str::trim).collect::<Vec<_>>();
    let line = if let Some(index) = lines
        .iter()
        .position(|line| rustc_error_line(line).is_some())
    {
        let location = lines[index + 1..lines.len().min(index + 3)]
            .iter()
            .find_map(|line| line.strip_prefix("--> "));
        match location {
            Some(location) => format!("{} ({})", lines[index], location.trim()),
            None => lines[index].to_owned(),
        }
    } else {
        (*lines.iter().find(|line| {
            (line.starts_with("test ") && line.ends_with("FAILED")) || line.contains("panicked at")
        })?)
        .to_owned()
    };
    Some(crate::policy::redact_secret_like_content(&line).content)
}

fn bounded(text: &str) -> &str {
    if text.len() <= MAX_SCANNED_OUTPUT_BYTES {
        return text;
    }
    let mut end = MAX_SCANNED_OUTPUT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `error[E0277]: the trait bound ...` -> (`E0277`, `the trait bound ...`).
fn rustc_error_line(line: &str) -> Option<(&str, &str)> {
    let start = line.find("error[E")? + "error[".len();
    let rest = &line[start..];
    let end = rest.find(']')?;
    let code = &rest[..end];
    if code.len() != 5 || !code[1..].bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let message = rest[end + 1..].trim_start_matches(':').trim();
    Some((code, message))
}

#[cfg(test)]
#[path = "cass_error_recall_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "cass_error_recall_proof_tests.rs"]
mod proof_tests;

#[cfg(test)]
#[path = "cass_error_recall_write_tests.rs"]
mod write_tests;

#[cfg(test)]
#[path = "cass_error_recall_libtest_store_tests.rs"]
mod libtest_store_tests;

#[cfg(test)]
#[path = "cass_error_recall_stream_tests.rs"]
mod stream_tests;

#[cfg(test)]
#[path = "cass_error_recall_stream_store_tests.rs"]
mod stream_store_tests;

#[cfg(test)]
#[path = "cass_error_recall_typescript_store_tests.rs"]
mod typescript_store_tests;

#[cfg(test)]
#[path = "cass_error_recall_cargo_store_tests.rs"]
mod cargo_store_tests;

#[cfg(test)]
mod source_index_intake_tests {
    use super::*;
    use crate::core::incident_card::proof;
    use crate::core::incident_card::proof::tests::{Fixture, TestResult, WS};
    use crate::db::{CreateEvidenceSpanInput, CreateSessionInput, EvidenceProducerKind};
    use crate::models::{EvidenceId, SessionId};

    #[test]
    fn multiple_incidents_share_source_lookup_and_keep_idempotent_proofs() -> TestResult {
        let fixture = Fixture::new_public(true)?;
        let templates = fixture
            .db
            .list_evidence_spans_for_session(&fixture.session)?;
        assert_eq!(templates.len(), 5);
        let session_id = SessionId::from_uuid(uuid::Uuid::from_u128(0x17600)).to_string();
        fixture.db.insert_session(
            &session_id,
            &CreateSessionInput {
                workspace_id: WS.to_owned(),
                cass_session_id: "/sessions/indexed-incidents.jsonl".to_owned(),
                source_path: None,
                agent_name: Some("claude_code".to_owned()),
                model: None,
                started_at: None,
                ended_at: None,
                message_count: 20,
                token_count: None,
                content_hash: format!("blake3:{}", blake3::hash(b"indexed-incidents").to_hex()),
                metadata_json: None,
            },
        )?;
        for episode in 0_u32..4 {
            for (offset, template) in templates.iter().enumerate() {
                let line = episode * 5 + u32::try_from(offset)? + 1;
                let mut record: Value = serde_json::from_str(&template.excerpt)?;
                let block = &mut record["message"]["content"][0];
                for key in ["id", "tool_use_id"] {
                    if let Some(original) = block.get(key).and_then(Value::as_str) {
                        block[key] = Value::String(format!("{original}-{episode}"));
                    }
                }
                let excerpt = record.to_string();
                let id = EvidenceId::from_uuid(uuid::Uuid::from_u128(0x18000 + u128::from(line)))
                    .to_string();
                fixture.db.insert_evidence_span(
                    &id,
                    &CreateEvidenceSpanInput {
                        workspace_id: WS.to_owned(),
                        session_id: session_id.clone(),
                        memory_id: None,
                        producer_kind: EvidenceProducerKind::CassImport,
                        cass_span_id: format!("{session_id}:{line}"),
                        span_kind: template.span_kind.clone(),
                        start_line: line,
                        end_line: line,
                        start_byte: None,
                        end_byte: None,
                        role: template.role.clone(),
                        content_hash: format!(
                            "blake3:{}",
                            blake3::hash(excerpt.as_bytes()).to_hex()
                        ),
                        excerpt,
                        metadata_json: None,
                        inherited_redaction_classes: Vec::new(),
                    },
                )?;
            }
        }
        let before = fixture.db.list_evidence_spans_for_session(&session_id)?;
        let session = fixture.db.get_session(&session_id)?.ok_or("session")?;
        let arcs = session_failure_arcs(WS, &session, &before);
        assert_eq!(arcs.len(), 4);
        assert!(arcs.iter().all(|arc| arc.resolution.is_some()));
        let first = record_session_error_recall(&fixture.db, WS, &session_id)?;
        assert_eq!(first.failures_seen, 4);
        assert_eq!(first.resolved_failures, 4);
        assert_eq!(first.incident_cards_recorded, 4);
        let second = record_session_error_recall(&fixture.db, WS, &session_id)?;
        assert_eq!(second.failures_seen, first.failures_seen);
        assert_eq!(second.resolved_failures, first.resolved_failures);
        assert_eq!(second.incident_cards_recorded, 0);
        let proofs = proof::session_proofs(&fixture.db, WS, None, &session_id)?;
        for arc in &arcs {
            let expected =
                crate::core::incident_card::draft_incident_card(WS, &session_id, &before, arc)
                    .ok_or("linear card")?;
            let stored = fixture
                .db
                .get_evidence_span(&expected.id)?
                .ok_or("stored card")?;
            assert!(stored.matches_screened_input(&expected.input)?);
            assert!(proofs.claims.contains(&proof::Claim {
                failure: arc.failure_id.clone(),
                target: expected.id,
                card: true,
            }));
        }
        let after = fixture.db.list_evidence_spans_for_session(&session_id)?;
        assert_eq!(after.len(), before.len() + 4);
        for original in &before {
            let current = after
                .iter()
                .find(|span| span.id == original.id)
                .ok_or("source")?;
            assert_eq!(current.excerpt, original.excerpt);
            assert_eq!(current.content_hash, original.content_hash);
            assert_eq!(current.metadata_json, original.metadata_json);
            assert_eq!(current.start_line, original.start_line);
            assert_eq!(current.end_line, original.end_line);
        }
        Ok(())
    }
}
