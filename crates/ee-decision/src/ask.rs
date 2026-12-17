//! Pure extractive answer composition, validation, and `ee.ask.v1` JSON
//! serialization matching `eidetic-engine`'s `ee ask --json` surface.
//!
//! Extractiveness invariant: every emitted answer sentence MUST byte-equal a
//! cited span of an admitted eligible record. Hidden or ineligible records are
//! stripped at admission BEFORE scanning, scoring, clustering, nearest-evidence
//! hints, counterfactual hints, or error formatting.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::memory::{
    ContradictionEdge, MemoryRecord, TrustClass, admit_eligible_records, trust_tilt_str,
};
use crate::outcomes::{
    EvidenceCoverageState, OutcomeRunIdentity, SourceValidityState, TypedEvidenceOutcome,
    TypedOutcomeStatus,
};
use crate::ports::{
    ByteAccountant, CancellationToken, CandidateSearch, DecisionClock, EligibleRecordSource,
};
use crate::wire::{DecisionError, validate_wire_version};

/// Response data schema identifier matching `ee ask --json` (`ee.ask.v1`).
pub const ASK_SCHEMA_V1: &str = "ee.ask.v1";

/// Query assist sub-schema matching `ee ask --json`.
pub const QUERY_ASSIST_SCHEMA_V1: &str = "ee.query_assist.v1";

/// Default minimum confidence threshold below which the engine abstains.
pub const ASK_MIN_CONFIDENCE_DEFAULT: f32 = 0.55;

/// Calibration posture reported in `ee.ask.v1`.
pub const ASK_CONFIDENCE_CALIBRATION_STATUS: &str = "heuristic_uncalibrated";

/// Stable score-kind identifier reported in `ee.ask.v1`.
pub const ASK_CONFIDENCE_SCORE_KIND: &str = "ask_span_heuristic_v1";

/// Default maximum number of evidence spans emitted in the answer.
pub const ASK_MAX_EVIDENCE_DEFAULT: usize = 3;

/// Defensive ceiling on distinct admitted records scanned.
pub const ASK_CANDIDATE_SCAN_CAP: usize = 512;

/// Degradation codes matching `src/core/ask.rs`.
pub const DEGRADED_NO_ANSWER: &str = "no_confident_answer";
pub const DEGRADED_SEMANTIC: &str = "ask_semantic_degraded";
pub const DEGRADED_CONFLICT: &str = "ask_conflicting_evidence";
pub const DEGRADED_EXTRACTIVENESS: &str = "ask_extractiveness_violated";

const SPAN_W3_TRUST: f32 = 0.20;
const CLUSTER_SIMILARITY_THRESHOLD: f32 = 0.72;
const CORROBORATION_CAP: f32 = 1.3_f32;
const CONTRADICTION_PENALTY: f32 = 0.40;

const STOPWORDS: &[&str] = &[
    "a", "an", "the", "is", "are", "was", "were", "be", "been", "being", "have", "has", "had",
    "do", "does", "did", "will", "would", "could", "should", "may", "might", "shall", "can", "to",
    "of", "in", "for", "on", "with", "at", "by", "from", "as", "or", "and", "but", "not", "it",
    "its", "this", "that", "these", "those", "so", "if", "then", "than", "also", "up", "into",
    "about", "such", "only", "each", "what", "which", "who", "whom", "whose", "when", "where",
    "why", "how", "must", "need",
];

const NEGATION_WORDS: &[&str] = &[
    "not",
    "never",
    "no",
    "neither",
    "nor",
    "cannot",
    "can't",
    "won't",
    "doesn't",
    "isn't",
    "aren't",
    "wasn't",
    "weren't",
    "didn't",
    "don't",
    "impossible",
    "incorrect",
    "wrong",
    "false",
    "invalid",
];

/// Portable extractive answer request.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskRequest {
    pub question: String,
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f32,
    #[serde(default = "default_max_evidence")]
    pub max_evidence: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_confidence: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

const fn default_min_confidence() -> f32 {
    ASK_MIN_CONFIDENCE_DEFAULT
}

const fn default_max_evidence() -> usize {
    ASK_MAX_EVIDENCE_DEFAULT
}

impl Default for AskRequest {
    fn default() -> Self {
        Self {
            question: String::new(),
            min_confidence: ASK_MIN_CONFIDENCE_DEFAULT,
            max_evidence: ASK_MAX_EVIDENCE_DEFAULT,
            require_confidence: None,
            workspace_id: None,
        }
    }
}

/// One scored span from an eligible memory record.
#[derive(Clone, Debug, PartialEq)]
pub struct AskSpan {
    pub memory_id: String,
    pub support_group: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub text: String,
    pub score: f32,
    pub trust_class: String,
    pub memory_confidence: f32,
    pub provenance_uri: Option<String>,
}

/// One citation entry matching `ee.ask.v1`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskCitation {
    pub index: usize,
    pub memory_id: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub text: String,
    pub provenance_uri: Option<String>,
    pub trust_class: String,
    pub confidence: f32,
}

/// One side of a conflicting answer (`ee.ask.v1`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskSide {
    pub label: String,
    pub answer_text: String,
    pub citations: Vec<AskCitation>,
}

/// Sub-threshold span surfaced in abstention mode (`ee.ask.v1`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskNearestEvidence {
    pub memory_id: String,
    pub byte_start: usize,
    pub byte_end: usize,
    pub text: String,
    pub score: f32,
}

/// Confidence score components (`ee.ask.v1`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskConfidenceComponents {
    pub top_span_score: f32,
    pub corroboration: f32,
    pub contradiction_penalty: f32,
}

/// Portable extractive answer report matching `src/core/ask.rs::AskReport`.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskReport {
    pub question: String,
    pub abstained: bool,
    pub answer_text: Option<String>,
    pub confidence: f32,
    pub confidence_components: AskConfidenceComponents,
    pub citations: Vec<AskCitation>,
    pub sides: Option<Vec<AskSide>>,
    pub nearest_evidence: Option<Vec<AskNearestEvidence>>,
    pub counterfactual_hint: Option<String>,
    pub semantic_degraded: bool,
    pub conflict_detected: bool,
    pub conflict_link: Option<ContradictionEdge>,
    pub extractiveness_violated: bool,
    pub candidates_scanned: usize,
}

impl AskReport {
    /// Derive the canonical `ee.evidence_outcome.v1` outcome matching
    /// `src/core/ask.rs::AskReport::typed_outcome`.
    #[must_use]
    pub fn typed_outcome(
        &self,
        workspace_id: Option<&str>,
        extra_incomplete_reasons: &[&str],
    ) -> TypedEvidenceOutcome {
        let mut reason_codes = Vec::new();
        let mut incomplete = Vec::new();

        if self.semantic_degraded {
            reason_codes.push(DEGRADED_SEMANTIC.to_owned());
            incomplete.push(DEGRADED_SEMANTIC.to_owned());
        }
        if self.conflict_detected {
            reason_codes.push(DEGRADED_CONFLICT.to_owned());
        }
        if self.extractiveness_violated {
            reason_codes.push(DEGRADED_EXTRACTIVENESS.to_owned());
        }
        if self.abstained {
            reason_codes.push(DEGRADED_NO_ANSWER.to_owned());
        }
        if self.candidates_scanned >= ASK_CANDIDATE_SCAN_CAP {
            reason_codes.push("ask_candidate_scan_capped".to_owned());
            incomplete.push("ask_candidate_scan_capped".to_owned());
        }
        for reason in extra_incomplete_reasons {
            if !reason.trim().is_empty() {
                reason_codes.push((*reason).to_owned());
                incomplete.push((*reason).to_owned());
            }
        }

        let coverage = if incomplete.is_empty() {
            EvidenceCoverageState::Complete
        } else {
            EvidenceCoverageState::Incomplete
        };
        let source_validity = if self.extractiveness_violated {
            SourceValidityState::Invalid
        } else if self.citations.is_empty() && self.sides.is_none() {
            SourceValidityState::NotApplicable
        } else {
            SourceValidityState::Valid
        };
        let status = if self.extractiveness_violated {
            TypedOutcomeStatus::Failed
        } else if self.conflict_detected {
            TypedOutcomeStatus::Conflicting
        } else if self.abstained {
            if coverage != EvidenceCoverageState::Complete {
                TypedOutcomeStatus::Unknown
            } else if self.candidates_scanned == 0 {
                TypedOutcomeStatus::Empty
            } else {
                TypedOutcomeStatus::Abstained
            }
        } else {
            TypedOutcomeStatus::Observed
        };
        let entity_id = (self.citations.len() == 1).then(|| self.citations[0].memory_id.clone());
        let run_identity = OutcomeRunIdentity {
            workspace_id: workspace_id.map(str::to_owned),
            entity_id,
            ..OutcomeRunIdentity::default()
        };

        TypedEvidenceOutcome::new("ask", status, coverage, source_validity, true)
            .with_run_identity(run_identity)
            .with_reason_codes(reason_codes)
            .with_incomplete_coverage_reasons(incomplete)
    }

    /// Verify the extractiveness invariant against the admitted record map.
    pub fn validate_extractiveness(&self, records: &[MemoryRecord]) -> Result<(), DecisionError> {
        let map: BTreeMap<&str, &str> = records
            .iter()
            .filter(|r| r.eligibility.is_eligible())
            .map(|r| (r.id.as_str(), r.content.as_str()))
            .collect();
        for citation in &self.citations {
            verify_citation_extractiveness(citation, &map)?;
        }
        if let Some(sides) = &self.sides {
            for side in sides {
                for citation in &side.citations {
                    verify_citation_extractiveness(citation, &map)?;
                }
            }
        }
        Ok(())
    }
}

fn verify_citation_extractiveness(
    citation: &AskCitation,
    map: &BTreeMap<&str, &str>,
) -> Result<(), DecisionError> {
    let Some(&source) = map.get(citation.memory_id.as_str()) else {
        return Err(DecisionError::ExtractivenessViolation {
            message: "citation references a record absent from the eligible corpus".to_owned(),
        });
    };
    let Some(slice) = source.get(citation.byte_start..citation.byte_end) else {
        return Err(DecisionError::ExtractivenessViolation {
            message: "citation byte range is invalid for the eligible source record".to_owned(),
        });
    };
    if slice != citation.text.as_str() {
        return Err(DecisionError::ExtractivenessViolation {
            message: "citation text does not byte-equal the eligible source span".to_owned(),
        });
    }
    Ok(())
}

/// Normalize identifier tokens matching `src/core/ask.rs::tokenize_for_ask`.
#[must_use]
pub fn tokenize_for_ask(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut tokens: Vec<String> = lower
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
        .filter(|tok| {
            tok.len() > 1
                && tok.chars().any(|ch| ch.is_alphanumeric() || ch == '_')
                && !STOPWORDS.contains(tok)
        })
        .map(str::to_owned)
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

/// Pure lexical span scoring formula matching `src/core/ask.rs::score_span`.
#[must_use]
pub fn score_span_lexical(
    question_terms: &[String],
    span_text: &str,
    record_confidence: f32,
    trust_class: TrustClass,
) -> f32 {
    let span_terms = tokenize_for_ask(span_text);
    let lexical = 0.5 * question_coverage(question_terms, &span_terms)
        + 0.5 * jaccard_similarity(question_terms, &span_terms);
    let tilt = trust_class.ask_trust_tilt();
    (0.80 * lexical + SPAN_W3_TRUST * (record_confidence * tilt)).clamp(0.0, 1.0)
}

fn jaccard_similarity(a: &[String], b: &[String]) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let set_a: BTreeSet<&str> = a.iter().map(String::as_str).collect();
    let set_b: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    let intersection = set_a.intersection(&set_b).count();
    let union = set_a.union(&set_b).count();
    if union == 0 {
        0.0
    } else {
        intersection as f32 / union as f32
    }
}

fn question_coverage(question_terms: &[String], span_terms: &[String]) -> f32 {
    if question_terms.is_empty() {
        return 0.0;
    }
    let span: BTreeSet<&str> = span_terms.iter().map(String::as_str).collect();
    let covered = question_terms
        .iter()
        .filter(|term| span.contains(term.as_str()))
        .count();
    covered as f32 / question_terms.len() as f32
}

/// Segment text into sentence/code spans matching `src/core/ask.rs::segment_spans`.
#[must_use]
pub fn segment_spans(content: &str) -> Vec<(usize, usize)> {
    segment_spans_inner(content, false)
}

/// Segment answer-bearing spans (excluding standalone questions) matching
/// `src/core/ask.rs::answer_spans`.
#[must_use]
pub fn answer_spans(content: &str) -> Vec<(usize, usize)> {
    segment_spans_inner(content, true)
}

fn segment_spans_inner(content: &str, omit_questions: bool) -> Vec<(usize, usize)> {
    let bytes = content.as_bytes();
    let mut spans = Vec::new();
    let mut prose_start = 0;
    let mut line_start = 0;
    let mut fence: Option<(usize, u8, usize)> = None;

    while line_start < bytes.len() {
        let next_line = advance_to_newline(bytes, line_start);
        if let Some((marker, width, tail)) = ask_fence_line(bytes, line_start, next_line) {
            if let Some((block_start, opening_marker, opening_width)) = fence {
                if marker == opening_marker
                    && width >= opening_width
                    && bytes[tail..next_line]
                        .iter()
                        .all(|&byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
                {
                    push_span(&mut spans, content, block_start, next_line);
                    prose_start = next_line;
                    fence = None;
                }
            } else if marker != b'`' || !bytes[tail..next_line].contains(&b'`') {
                segment_ask_prose(&mut spans, content, prose_start, line_start, omit_questions);
                fence = Some((line_start, marker, width));
            }
        }
        line_start = next_line;
    }

    if let Some((block_start, _, _)) = fence {
        push_span(&mut spans, content, block_start, bytes.len());
    } else {
        segment_ask_prose(
            &mut spans,
            content,
            prose_start,
            bytes.len(),
            omit_questions,
        );
    }
    spans
}

fn ask_fence_line(bytes: &[u8], start: usize, end: usize) -> Option<(u8, usize, usize)> {
    let mut marker_start = start;
    while marker_start < end && bytes[marker_start] == b' ' {
        marker_start += 1;
    }
    if marker_start - start > 3 || marker_start == end {
        return None;
    }
    let marker = bytes[marker_start];
    if !matches!(marker, b'`' | b'~') {
        return None;
    }
    let mut tail = marker_start;
    while tail < end && bytes[tail] == marker {
        tail += 1;
    }
    let width = tail - marker_start;
    (width >= 3).then_some((marker, width, tail))
}

fn segment_ask_prose(
    spans: &mut Vec<(usize, usize)>,
    content: &str,
    start: usize,
    end: usize,
    omit_questions: bool,
) {
    let bytes = content.as_bytes();
    let mut paragraph_start = start;
    let mut line_start = start;
    while line_start < end {
        let next_line = advance_to_newline(bytes, line_start).min(end);
        if content[line_start..next_line].trim().is_empty() {
            segment_ask_sentences(spans, content, paragraph_start, line_start, omit_questions);
            paragraph_start = next_line;
        } else if ask_list_content_start(bytes, line_start, next_line).is_some()
            && paragraph_start < line_start
        {
            segment_ask_sentences(spans, content, paragraph_start, line_start, omit_questions);
            paragraph_start = line_start;
        }
        line_start = next_line;
    }
    segment_ask_sentences(spans, content, paragraph_start, end, omit_questions);
}

fn ask_list_content_start(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut i = start;
    while i < end && bytes[i] == b' ' {
        i += 1;
    }
    if i - start > 3 || i == end {
        return None;
    }
    if matches!(bytes[i], b'-' | b'*' | b'+') {
        i += 1;
    } else {
        let digits = i;
        while i < end && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == digits || i - digits > 9 || i == end || !matches!(bytes[i], b'.' | b')') {
            return None;
        }
        i += 1;
    }
    if i == end || !matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        return None;
    }
    while i < end && matches!(bytes[i], b' ' | b'\t') {
        i += 1;
    }
    Some(i)
}

fn ask_inline_code_ends(bytes: &[u8], start: usize, end: usize) -> BTreeMap<usize, usize> {
    let mut runs = Vec::new();
    let mut i = start;
    while i < end {
        if bytes[i] == b'`' {
            let run_start = i;
            while i < end && bytes[i] == b'`' {
                i += 1;
            }
            runs.push((run_start, i));
        } else {
            i += 1;
        }
    }
    let mut next_by_width = BTreeMap::new();
    let mut closers = BTreeMap::new();
    for (run_start, run_end) in runs.into_iter().rev() {
        if let Some(closer_end) = next_by_width.insert(run_end - run_start, run_end) {
            closers.insert(run_start, closer_end);
        }
    }
    closers
}

fn ask_byte_is_escaped(bytes: &[u8], start: usize, position: usize) -> bool {
    let slashes = bytes[start..position]
        .iter()
        .rev()
        .take_while(|&&byte| byte == b'\\')
        .count();
    slashes % 2 == 1
}

fn segment_ask_sentences(
    spans: &mut Vec<(usize, usize)>,
    content: &str,
    start: usize,
    end: usize,
    omit_questions: bool,
) {
    let bytes = content.as_bytes();
    let code_ends = ask_inline_code_ends(bytes, start, end);
    let mut span_start = start;
    let mut i = ask_list_content_start(bytes, start, end).unwrap_or(start);
    while i < end {
        if bytes[i] == b'`' {
            if !ask_byte_is_escaped(bytes, start, i)
                && let Some(&code_end) = code_ends.get(&i)
            {
                i = code_end;
                continue;
            }
            while i < end && bytes[i] == b'`' {
                i += 1;
            }
            continue;
        }
        if omit_questions
            && let Some(tail) = content[i..end].strip_prefix(['?', '？', '؟'])
            && !ask_byte_is_escaped(bytes, start, i)
        {
            let rest = tail.trim_start_matches(ask_question_punctuation);
            i = end - rest.len();
            if rest.is_empty() || rest.starts_with(char::is_whitespace) {
                i = end - rest.trim_start().len();
                span_start = i;
            }
            continue;
        }
        if matches!(bytes[i], b'.' | b'!' | b'?')
            && !ask_byte_is_escaped(bytes, start, i)
            && !(bytes[i] == b'.' && is_abbreviation_end(content, i))
        {
            let remainder = &content[i + 1..end];
            let following = remainder.trim_start();
            if following.len() != remainder.len()
                && (omit_questions || following.chars().next().is_none_or(char::is_uppercase))
            {
                push_span(spans, content, span_start, i + 1);
                i = end - following.len();
                span_start = i;
                continue;
            }
        }
        i += char_len_at(bytes, i);
    }
    push_span(spans, content, span_start, end);
}

fn ask_question_punctuation(ch: char) -> bool {
    matches!(ch, '?' | '？' | '؟' | '!' | '！' | '.' | '…' | '。')
        || matches!(ch, '"' | '\'' | '”' | '’' | '»' | '」' | '』')
        || matches!(ch, ')' | ']' | '}' | '*' | '_')
}

fn push_span(spans: &mut Vec<(usize, usize)>, content: &str, start: usize, end: usize) {
    let slice = &content[start..end];
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        return;
    }
    let leading = slice.len() - slice.trim_start().len();
    let trimmed_start = start + leading;
    let trimmed_end = trimmed_start + trimmed.len();
    if trimmed_start < trimmed_end && trimmed_end <= content.len() {
        spans.push((trimmed_start, trimmed_end));
    }
}

fn advance_to_newline(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    if i < bytes.len() { i + 1 } else { i }
}

fn char_len_at(bytes: &[u8], i: usize) -> usize {
    let b = bytes[i];
    if b < 0x80 {
        1
    } else if b < 0xE0 {
        2
    } else if b < 0xF0 {
        3
    } else {
        4
    }
}

fn is_abbreviation_end(text: &str, pos: usize) -> bool {
    const ABBREVS: &[&str] = &["e.g", "i.e", "vs", "etc", "Mr", "Mrs", "Dr", "Prof", "St"];
    for abbrev in ABBREVS {
        let alen = abbrev.len();
        if pos >= alen && text.get(pos - alen..pos) == Some(*abbrev) {
            return true;
        }
    }
    false
}

fn has_negation(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    NEGATION_WORDS.iter().any(|&neg| {
        lower
            .split(|c: char| !c.is_alphabetic() && c != '\'')
            .any(|token| token == neg)
    })
}

fn numeric_literals(text: &str) -> Vec<String> {
    text.split(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`'
            )
    })
    .filter(|token| token.chars().any(char::is_numeric))
    .map(|token| token.trim_end_matches(['.', '!', '?']).to_owned())
    .collect()
}

fn same_conflict_topic(left: &[String], right: &[String]) -> bool {
    let shared = left
        .iter()
        .filter(|term| right.binary_search(term).is_ok())
        .count();
    shared >= 2 && jaccard_similarity(left, right) >= 0.5
}

fn same_numeric_context(left: &str, right: &str) -> bool {
    let l = numeric_literals(left);
    let r = numeric_literals(right);
    l.is_empty() || r.is_empty() || l == r
}

fn texts_conflict(left: &str, right: &str) -> bool {
    has_negation(left) != has_negation(right)
        && same_numeric_context(left, right)
        && same_conflict_topic(&tokenize_for_ask(left), &tokenize_for_ask(right))
}

fn cluster_spans(spans: &[AskSpan]) -> Vec<AskSpan> {
    let terms: Vec<Vec<String>> = spans.iter().map(|s| tokenize_for_ask(&s.text)).collect();
    let negated: Vec<bool> = spans.iter().map(|s| has_negation(&s.text)).collect();
    let literals: Vec<Vec<String>> = spans.iter().map(|s| numeric_literals(&s.text)).collect();

    let mut order: Vec<usize> = (0..spans.len()).collect();
    order.sort_by(|&l, &r| {
        spans[r]
            .score
            .total_cmp(&spans[l].score)
            .then_with(|| spans[l].memory_id.cmp(&spans[r].memory_id))
            .then_with(|| spans[l].byte_start.cmp(&spans[r].byte_start))
    });

    let mut assigned = vec![false; spans.len()];
    let mut representatives = Vec::new();
    for seed in order {
        if assigned[seed] {
            continue;
        }
        assigned[seed] = true;
        let mut supporting_groups = BTreeSet::from([spans[seed].support_group.as_str()]);
        for other in 0..spans.len() {
            if assigned[other] || negated[seed] != negated[other] {
                continue;
            }
            if literals[seed] != literals[other] {
                continue;
            }
            let sim = jaccard_similarity(&terms[seed], &terms[other]);
            if sim >= CLUSTER_SIMILARITY_THRESHOLD {
                assigned[other] = true;
                supporting_groups.insert(spans[other].support_group.as_str());
            }
        }
        let corroboration =
            (1.0 + 0.1 * (supporting_groups.len() as f32).ln()).min(CORROBORATION_CAP);
        let mut representative = spans[seed].clone();
        representative.score = (representative.score * corroboration).clamp(0.0, 1.0);
        representatives.push(representative);
    }

    representatives.sort_by(|l, r| {
        r.score
            .total_cmp(&l.score)
            .then_with(|| l.memory_id.cmp(&r.memory_id))
    });
    representatives
}

fn explicit_conflict(
    request: &AskRequest,
    contradictions: &[ContradictionEdge],
    ranked_spans: &[AskSpan],
) -> Option<(ContradictionEdge, Vec<AskSpan>)> {
    let mut best_by_memory: BTreeMap<&str, &AskSpan> = BTreeMap::new();
    for span in ranked_spans {
        best_by_memory
            .entry(span.memory_id.as_str())
            .or_insert(span);
    }
    let mut links: Vec<&ContradictionEdge> = contradictions
        .iter()
        .filter(|link| {
            matches!(link.source.as_str(), "human" | "agent")
                && link.confidence.is_finite()
                && (request.min_confidence..=1.0).contains(&link.confidence)
                && link.src_memory_id != link.dst_memory_id
        })
        .collect();
    links.sort_by(|a, b| {
        a.id.cmp(&b.id)
            .then_with(|| a.src_memory_id.cmp(&b.src_memory_id))
            .then_with(|| a.dst_memory_id.cmp(&b.dst_memory_id))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| b.confidence.total_cmp(&a.confidence))
    });
    let anchor = ranked_spans.first()?;
    if anchor.score < request.min_confidence {
        return None;
    }
    for link in links {
        let other_id = if link.src_memory_id == anchor.memory_id {
            &link.dst_memory_id
        } else if link.dst_memory_id == anchor.memory_id {
            &link.src_memory_id
        } else {
            continue;
        };
        let Some(other) = best_by_memory.get(other_id.as_str()) else {
            continue;
        };
        let anchor_trust = anchor.memory_confidence * trust_tilt_str(&anchor.trust_class);
        let other_trust = other.memory_confidence * trust_tilt_str(&other.trust_class);
        let score = anchor
            .score
            .min(link.confidence)
            .min(anchor_trust)
            .min(other_trust);
        if score.is_finite() && score >= request.min_confidence {
            let mut opposing = (*other).clone();
            opposing.score = score;
            return Some((link.clone(), vec![anchor.clone(), opposing]));
        }
    }
    None
}

fn compose_answer(
    clusters: &[AskSpan],
    max_n: usize,
    content_map: &BTreeMap<&str, &str>,
) -> Result<(String, Vec<AskCitation>), &'static str> {
    let mut answer_parts = Vec::new();
    let mut citations = Vec::new();
    for (idx, span) in clusters.iter().take(max_n).enumerate() {
        let index = idx + 1;
        let original = content_map
            .get(span.memory_id.as_str())
            .copied()
            .unwrap_or("");
        let Some(original_text) = original.get(span.byte_start..span.byte_end) else {
            return Err("extractiveness: span range is not a valid slice of the source");
        };
        if original_text != span.text.as_str() {
            return Err("extractiveness: emitted span does not byte-equal source");
        }
        answer_parts.push(format!("[{index}] {}", span.text));
        citations.push(AskCitation {
            index,
            memory_id: span.memory_id.clone(),
            byte_start: span.byte_start,
            byte_end: span.byte_end,
            text: span.text.clone(),
            provenance_uri: span.provenance_uri.clone(),
            trust_class: span.trust_class.clone(),
            confidence: span.memory_confidence,
        });
    }
    Ok((answer_parts.join(" "), citations))
}

/// Evaluate an extractive question over injected eligible records, clock,
/// search scorer, cancellation token, and byte accountant.
pub fn evaluate_ask_with_ports(
    request: &AskRequest,
    source: &dyn EligibleRecordSource,
    clock: &dyn DecisionClock,
    search: &dyn CandidateSearch,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<AskReport, DecisionError> {
    cancel.check("ask.start")?;
    if !request.min_confidence.is_finite() || !(0.0..=1.0).contains(&request.min_confidence) {
        return Err(DecisionError::InvalidInput {
            message: "ask min_confidence must be finite and within 0.0..=1.0".to_owned(),
        });
    }

    let admitted = admit_eligible_records(source.records(), clock, cancel)?;
    let candidates = &admitted.records;
    let candidates_scanned = candidates.len();
    let question_terms = tokenize_for_ask(&request.question);
    let max_n = request.max_evidence.max(1);
    let semantic_degraded = search.is_semantic_degraded();

    let content_map: BTreeMap<&str, &str> = candidates
        .iter()
        .map(|r| (r.id.as_str(), r.content.as_str()))
        .collect();

    let mut all_spans = Vec::new();
    for record in candidates.iter().take(ASK_CANDIDATE_SCAN_CAP) {
        cancel.check("ask.score_spans")?;
        accountant.charge(record.content.len() as u64, "ask_candidate_scan")?;
        let support_group = record
            .evidence_group_key
            .clone()
            .unwrap_or_else(|| record.id.clone());
        for (start, end) in answer_spans(&record.content) {
            let text = record.content[start..end].to_owned();
            let score = search
                .score_span(
                    &question_terms,
                    &text,
                    record.confidence,
                    record.trust_class,
                )
                .clamp(0.0, 1.0);
            all_spans.push(AskSpan {
                memory_id: record.id.clone(),
                support_group: support_group.clone(),
                byte_start: start,
                byte_end: end,
                text,
                score,
                trust_class: record.trust_class.as_str().to_owned(),
                memory_confidence: record.confidence,
                provenance_uri: record.provenance_uri.clone(),
            });
        }
    }

    all_spans.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.memory_id.cmp(&b.memory_id))
            .then_with(|| a.byte_start.cmp(&b.byte_start))
    });

    cancel.check("ask.cluster")?;
    let (conflict_link, mut clusters) =
        match explicit_conflict(request, source.contradictions(), &all_spans) {
            Some((link, sides)) => (Some(link), sides),
            None => (None, cluster_spans(&all_spans)),
        };

    let top_span_score = clusters.first().map_or(0.0, |s| s.score);
    clusters.retain(|span| span.score >= request.min_confidence);
    let conflict_detected = conflict_link.is_some()
        || clusters.first().is_some_and(|anchor| {
            clusters
                .iter()
                .skip(1)
                .any(|s| texts_conflict(&anchor.text, &s.text))
        });
    let contradiction_penalty = if conflict_detected {
        CONTRADICTION_PENALTY
    } else {
        0.0
    };
    let top_raw_score = all_spans.first().map_or(0.0, |s| s.score);
    let corroboration = if top_raw_score > 0.0 {
        (top_span_score / top_raw_score).clamp(1.0, CORROBORATION_CAP)
    } else {
        1.0
    };
    let confidence = (top_span_score * (1.0 - contradiction_penalty)).clamp(0.0, 1.0);
    let confidence_components = AskConfidenceComponents {
        top_span_score,
        corroboration,
        contradiction_penalty,
    };

    cancel.check("ask.compose")?;
    let report = if (!conflict_detected && confidence < request.min_confidence)
        || clusters.is_empty()
    {
        let nearest_evidence: Vec<AskNearestEvidence> = all_spans
            .iter()
            .take(max_n.min(3))
            .map(|s| AskNearestEvidence {
                memory_id: s.memory_id.clone(),
                byte_start: s.byte_start,
                byte_end: s.byte_end,
                text: s.text.clone(),
                score: s.score,
            })
            .collect();
        let counterfactual_hint = if nearest_evidence.is_empty() {
            format!(
                "the corpus has no stored answer evidence for {}",
                request.question.trim()
            )
        } else {
            let sample = nearest_evidence
                .first()
                .map(|e| e.text.chars().take(80).collect::<String>())
                .unwrap_or_default();
            format!(
                "no memory reaches the confidence threshold for \"{}\"; nearest evidence: \"{}…\"",
                request.question.trim(),
                sample
            )
        };
        AskReport {
            question: request.question.clone(),
            abstained: true,
            answer_text: None,
            confidence,
            confidence_components,
            citations: Vec::new(),
            sides: None,
            nearest_evidence: Some(nearest_evidence),
            counterfactual_hint: Some(counterfactual_hint),
            semantic_degraded,
            conflict_detected,
            conflict_link: None,
            extractiveness_violated: false,
            candidates_scanned,
        }
    } else if conflict_detected && clusters.len() >= 2 {
        let (affirming, negating, first_label, second_label) = if conflict_link.is_some() {
            (
                vec![clusters[0].clone()],
                vec![clusters[1].clone()],
                "query_match",
                "linked_opposition",
            )
        } else {
            let anchor_terms = tokenize_for_ask(&clusters[0].text);
            let related: Vec<&AskSpan> = clusters
                .iter()
                .filter(|span| {
                    same_numeric_context(&clusters[0].text, &span.text)
                        && same_conflict_topic(&anchor_terms, &tokenize_for_ask(&span.text))
                })
                .collect();
            (
                related
                    .iter()
                    .filter(|s| !has_negation(&s.text))
                    .map(|s| (**s).clone())
                    .collect(),
                related
                    .iter()
                    .filter(|s| has_negation(&s.text))
                    .map(|s| (**s).clone())
                    .collect(),
                "affirming",
                "negating",
            )
        };
        let compose_side = |side_spans: &[AskSpan], label: &str| -> Result<AskSide, &'static str> {
            let (answer_text, citations) = compose_answer(side_spans, max_n, &content_map)?;
            Ok(AskSide {
                label: label.to_owned(),
                answer_text,
                citations,
            })
        };
        let sides = match (
            compose_side(&affirming, first_label),
            compose_side(&negating, second_label),
        ) {
            (Ok(first), Ok(second)) => vec![first, second],
            _ => {
                return Err(DecisionError::ExtractivenessViolation {
                    message: "extractiveness invariant failed while composing conflict sides"
                        .to_owned(),
                });
            }
        };
        AskReport {
            question: request.question.clone(),
            abstained: false,
            answer_text: None,
            confidence,
            confidence_components,
            citations: Vec::new(),
            sides: Some(sides),
            nearest_evidence: None,
            counterfactual_hint: None,
            semantic_degraded,
            conflict_detected: true,
            conflict_link,
            extractiveness_violated: false,
            candidates_scanned,
        }
    } else {
        match compose_answer(&clusters, max_n, &content_map) {
            Ok((answer_text, citations)) => AskReport {
                question: request.question.clone(),
                abstained: false,
                answer_text: Some(answer_text),
                confidence,
                confidence_components,
                citations,
                sides: None,
                nearest_evidence: None,
                counterfactual_hint: None,
                semantic_degraded,
                conflict_detected: false,
                conflict_link: None,
                extractiveness_violated: false,
                candidates_scanned,
            },
            Err(reason) => {
                return Err(DecisionError::ExtractivenessViolation {
                    message: reason.to_owned(),
                });
            }
        }
    };

    let serialized = ask_data_json(&report);
    let encoded_len = serde_json::to_vec(&serialized)
        .map_err(|err| DecisionError::InvalidInput {
            message: format!("failed to serialize ee.ask.v1 payload: {err}"),
        })?
        .len() as u64;
    accountant.charge(encoded_len, "ask_response_payload")?;
    Ok(report)
}

/// Serialize an [`AskReport`] into the exact `ee.ask.v1` JSON object emitted by
/// `ee ask --json` (`src/core/ask.rs::ask_data_json`).
#[must_use]
pub fn ask_data_json(report: &AskReport) -> JsonValue {
    let mut obj = json!({
        "schema": ASK_SCHEMA_V1,
        "question": report.question,
        "abstained": report.abstained,
        "answerText": report.answer_text,
        "confidence": report.confidence,
        "confidenceCalibration": {
            "status": ASK_CONFIDENCE_CALIBRATION_STATUS,
            "calibrated": false,
            "scoreKind": ASK_CONFIDENCE_SCORE_KIND,
            "calibrationId": JsonValue::Null,
        },
        "confidenceComponents": {
            "topSpanScore": report.confidence_components.top_span_score,
            "corroboration": report.confidence_components.corroboration,
            "contradictionPenalty": report.confidence_components.contradiction_penalty,
        },
        "citations": report.citations.iter().map(citation_to_json).collect::<Vec<_>>(),
        "sides": report.sides.as_ref().map(|sides| {
            sides.iter().map(side_to_json).collect::<Vec<_>>()
        }),
        "nearestEvidence": report.nearest_evidence.as_ref().map(|ne| {
            ne.iter().map(nearest_evidence_to_json).collect::<Vec<_>>()
        }),
        "counterfactualHint": report.counterfactual_hint,
        "candidatesScanned": report.candidates_scanned,
    });

    if report.semantic_degraded {
        obj["_semanticDegraded"] = JsonValue::Bool(true);
    }
    if report.conflict_detected {
        obj["_conflictDetected"] = JsonValue::Bool(true);
    }
    if let Some(link) = &report.conflict_link {
        obj["conflictLink"] = json!({
            "id": link.id,
            "srcMemoryId": link.src_memory_id,
            "dstMemoryId": link.dst_memory_id,
            "confidence": link.confidence,
            "source": link.source,
        });
    }
    if let Some(query_assist) = ask_query_assist_json(report) {
        obj["queryAssist"] = query_assist;
    }
    if let Ok(outcome) = serde_json::to_value(report.typed_outcome(None, &[])) {
        obj["evidenceOutcome"] = outcome;
    }
    obj
}

/// Validate a serialized `ee.ask.v1` wire payload, rejecting unknown wire
/// schema versions cleanly.
pub fn validate_ask_wire_json(payload: &JsonValue) -> Result<(), DecisionError> {
    let schema = payload
        .get("schema")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    validate_wire_version(schema, ASK_SCHEMA_V1)
}

fn citation_to_json(c: &AskCitation) -> JsonValue {
    json!({
        "index": c.index,
        "memoryId": c.memory_id,
        "span": {"byteStart": c.byte_start, "byteEnd": c.byte_end},
        "text": c.text,
        "provenanceUri": c.provenance_uri,
        "trustClass": c.trust_class,
        "confidence": c.confidence,
    })
}

fn side_to_json(s: &AskSide) -> JsonValue {
    json!({
        "label": s.label,
        "answerText": s.answer_text,
        "citations": s.citations.iter().map(citation_to_json).collect::<Vec<_>>(),
    })
}

fn nearest_evidence_to_json(ne: &AskNearestEvidence) -> JsonValue {
    json!({
        "memoryId": ne.memory_id,
        "span": {"byteStart": ne.byte_start, "byteEnd": ne.byte_end},
        "text": ne.text,
        "score": ne.score,
    })
}

fn ask_query_assist_json(report: &AskReport) -> Option<JsonValue> {
    if !report.abstained || report.extractiveness_violated {
        return None;
    }
    let nearest_evidence = report.nearest_evidence.as_deref().unwrap_or_default();
    let weak_result_reason = if nearest_evidence.is_empty() {
        "empty_results"
    } else {
        "no_confident_answer"
    };
    Some(json!({
        "schema": QUERY_ASSIST_SCHEMA_V1,
        "mode": "compact",
        "weakResultReason": weak_result_reason,
        "candidateCount": report.candidates_scanned,
        "droppedBelowFloor": 0,
        "relevanceFloor": JsonValue::Null,
        "reformulations": ask_query_assist_reformulations(&report.question, nearest_evidence),
        "didYouMean": nearest_evidence.iter().take(3).map(ask_query_assist_did_you_mean_json).collect::<Vec<_>>(),
        "captureTemplate": ask_query_assist_capture_template_json(&report.question),
    }))
}

fn ask_query_assist_did_you_mean_json(evidence: &AskNearestEvidence) -> JsonValue {
    json!({
        "memoryId": &evidence.memory_id,
        "score": evidence.score,
        "source": "ask_nearest_evidence",
        "candidateStatus": "below_confidence_threshold",
        "content": &evidence.text,
        "span": {
            "byteStart": evidence.byte_start,
            "byteEnd": evidence.byte_end,
        },
        "why": "Nearest extracted evidence span did not reach the ask confidence threshold.",
    })
}

fn ask_query_assist_reformulations(
    question: &str,
    nearest_evidence: &[AskNearestEvidence],
) -> Vec<JsonValue> {
    let Some(first) = nearest_evidence.first() else {
        return Vec::new();
    };
    let question_terms: BTreeSet<String> = ask_query_assist_terms(question).into_iter().collect();
    let evidence_terms: Vec<String> = ask_query_assist_terms(&first.text)
        .into_iter()
        .filter(|term| !question_terms.contains(term))
        .take(4)
        .collect();
    if evidence_terms.is_empty() {
        return Vec::new();
    }
    let normalized_question = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let query = if normalized_question.is_empty() {
        evidence_terms.join(" ")
    } else {
        format!("{normalized_question} {}", evidence_terms.join(" "))
    };
    vec![json!({
        "query": query,
        "strategy": "nearest_evidence_terms",
        "rationale": "Adds terms from the nearest ask evidence span that was below the confidence threshold.",
        "matchedDocId": &first.memory_id,
        "matchedMemoryId": &first.memory_id,
    })]
}

fn ask_query_assist_capture_template_json(question: &str) -> JsonValue {
    let clean_question = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let content = if clean_question.is_empty() {
        "TODO: capture the missing memory this ask query needs.".to_owned()
    } else {
        format!("TODO: capture memory needed for ask query: {clean_question}")
    };
    let command = format!(
        "ee remember --level semantic --kind note --tags query-gap,ask-miss --json {}",
        ask_shell_quote(&content)
    );
    json!({
        "level": "semantic",
        "kind": "note",
        "tags": ["query-gap", "ask-miss"],
        "content": &content,
        "command": command,
        "rationale": "Capture this missing demand explicitly so ee learn gaps can cluster repeated misses.",
    })
}

fn ask_query_assist_terms(text: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut terms = Vec::new();
    for token in text
        .to_lowercase()
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|t| !t.is_empty())
    {
        if (token.is_ascii() && token.len() < 3) || ask_query_assist_stopword(token) {
            continue;
        }
        let owned = token.to_owned();
        if seen.insert(owned.clone()) {
            terms.push(owned);
        }
    }
    terms
}

fn ask_query_assist_stopword(token: &str) -> bool {
    matches!(
        token,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "into"
            | "your"
            | "you"
            | "are"
            | "was"
            | "were"
            | "has"
            | "have"
            | "had"
            | "not"
            | "but"
            | "does"
            | "exist"
            | "memory"
            | "query"
            | "ask"
    )
}

fn ask_shell_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
