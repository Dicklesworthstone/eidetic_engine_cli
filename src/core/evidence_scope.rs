//! Strict caller-supplied evidence scope and epistemic continuity ledger.
//!
//! Shared across `core::resume`, `core::task_frame`, and `core::handoff` so
//! heuristic session grouping, passive task frames, handoff capsules, and
//! adjacent-store discovery remain bound to one explicit authorization
//! boundary.
//!
//! Invariants:
//! - In embedded mode (`ScopeExecutionMode::Embedded`), implicit expansion,
//!   adjacent-store discovery, ancestor directory crawling, ambient registry
//!   reads, and ambient subprocess probes are unconditionally forbidden.
//! - `observed`, `inferred`, `missing`, and `conflicting` evidence stay
//!   structurally distinct; plausible heuristics are never promoted to
//!   established continuity.
//! - `missing` (uninitialized), `empty` (initialized with zero in-scope hits),
//!   `stale` (branch or generation drift), and `unknown` (withdrawn/withheld
//!   evidence) remain distinct continuity states.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::core::memory_scope::memory_producer_agent;
use crate::core::task_frame::TaskFrameRecord;
use crate::db::{StoredEvidenceSpan, StoredMemory};
use crate::models::DomainError;

/// Wire schema identifier for a strict caller-supplied evidence scope.
pub const EVIDENCE_SCOPE_SCHEMA_V1: &str = "ee.evidence_scope.v1";
/// Wire schema identifier for the structured evidence ledger.
pub const EVIDENCE_LEDGER_SCHEMA_V1: &str = "ee.evidence_ledger.v1";
/// Wire schema identifier for scope enforcement posture metadata.
pub const SCOPE_ENFORCEMENT_SCHEMA_V1: &str = "ee.scope_enforcement.v1";

const LOCAL_GIT_HEAD_MAX_BYTES: u64 = 512;

/// Execution posture governing ambient discovery and implicit expansion.
#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ScopeExecutionMode {
    /// Interactive operator mode where implicit expansion may be explicitly enabled.
    #[default]
    Standard,
    /// Host-governed embedded mode. Unconditionally disables adjacent-store
    /// discovery, ancestor crawling, ambient workspace registry lookups,
    /// ambient CLI probes, and latest-capsule directory scanning.
    Embedded,
}

impl ScopeExecutionMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Embedded => "embedded",
        }
    }
}

impl FromStr for ScopeExecutionMode {
    type Err = DomainError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "standard" => Ok(Self::Standard),
            "embedded" => Ok(Self::Embedded),
            _ => Err(DomainError::Usage {
                message: format!("Unknown evidence scope execution mode `{raw}`."),
                repair: Some("Use `standard` or `embedded`.".to_owned()),
            }),
        }
    }
}

/// Source classes eligible to enter a scoped resume or handoff projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizedSourceKind {
    /// Durable workspace memories (episodic, semantic, procedural).
    Memories,
    /// Admitted native transcript sessions and evidence spans.
    Transcripts,
    /// Passive recorded task frames.
    TaskFrames,
    /// Passive active-focus state.
    Focus,
    /// Explicit handoff capsule artifact.
    HandoffCapsule,
    /// Optional ambient coordination summaries (disabled in embedded mode).
    CoordinationSummaries,
}

impl AuthorizedSourceKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Memories => "memories",
            Self::Transcripts => "transcripts",
            Self::TaskFrames => "task_frames",
            Self::Focus => "focus",
            Self::HandoffCapsule => "handoff_capsule",
            Self::CoordinationSummaries => "coordination_summaries",
        }
    }

    /// Standard local evidence sources for `ee resume`.
    #[must_use]
    pub fn local_resume_defaults() -> BTreeSet<Self> {
        BTreeSet::from([Self::Memories, Self::Transcripts, Self::TaskFrames])
    }

    /// Standard local evidence sources for `ee handoff` (excludes ambient
    /// coordination subprocess probes by default).
    #[must_use]
    pub fn local_handoff_defaults() -> BTreeSet<Self> {
        BTreeSet::from([
            Self::Memories,
            Self::Transcripts,
            Self::TaskFrames,
            Self::Focus,
            Self::HandoffCapsule,
        ])
    }
}

impl FromStr for AuthorizedSourceKind {
    type Err = DomainError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "memories" | "memory" => Ok(Self::Memories),
            "transcripts" | "transcript" | "evidence" => Ok(Self::Transcripts),
            "task_frames" | "task_frame" | "tasks" => Ok(Self::TaskFrames),
            "focus" => Ok(Self::Focus),
            "handoff_capsule" | "capsule" | "handoff" => Ok(Self::HandoffCapsule),
            "coordination_summaries" | "coordination" | "swarm_brief" => {
                Ok(Self::CoordinationSummaries)
            }
            _ => Err(DomainError::Usage {
                message: format!("Unknown authorized source kind `{raw}`."),
                repair: Some(
                    "Use one or more of: memories, transcripts, task_frames, focus, handoff_capsule, coordination_summaries."
                        .to_owned(),
                ),
            }),
        }
    }
}

/// Explicit caller-supplied source allowlist.
///
/// An empty `source_kinds` set authorizes zero source classes (fail-closed).
/// Any `Some(set)` ID/path/URI allowlist restricts admission strictly to entries
/// present in `set`; `Some(empty)` admits zero items of that category.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizedSources {
    pub source_kinds: BTreeSet<AuthorizedSourceKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_paths: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_ids: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_ids: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_ids: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_frame_ids: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_uris: Option<BTreeSet<String>>,
}

impl AuthorizedSources {
    /// Fail-closed empty authorization set.
    #[must_use]
    pub fn none() -> Self {
        Self::default()
    }

    /// Standard local evidence sources for resume (`memories`, `transcripts`, `task_frames`).
    #[must_use]
    pub fn local_resume() -> Self {
        Self {
            source_kinds: AuthorizedSourceKind::local_resume_defaults(),
            ..Self::default()
        }
    }

    /// Standard local evidence sources for handoff (`memories`, `transcripts`,
    /// `task_frames`, `focus`, `handoff_capsule`).
    #[must_use]
    pub fn local_handoff() -> Self {
        Self {
            source_kinds: AuthorizedSourceKind::local_handoff_defaults(),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_source_kinds(
        mut self,
        kinds: impl IntoIterator<Item = AuthorizedSourceKind>,
    ) -> Self {
        self.source_kinds = kinds.into_iter().collect();
        self
    }

    #[must_use]
    pub fn with_store_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        self.store_paths = Some(
            paths
                .into_iter()
                .map(|path| canonical_store_path_key(path.as_ref()))
                .collect(),
        );
        self
    }

    #[must_use]
    pub fn with_session_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.session_ids = Some(
            ids.into_iter()
                .map(Into::into)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        );
        self
    }

    #[must_use]
    pub fn with_memory_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.memory_ids = Some(
            ids.into_iter()
                .map(Into::into)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        );
        self
    }

    #[must_use]
    pub fn with_evidence_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.evidence_ids = Some(
            ids.into_iter()
                .map(Into::into)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        );
        self
    }

    #[must_use]
    pub fn with_task_frame_ids<I, S>(mut self, ids: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.task_frame_ids = Some(
            ids.into_iter()
                .map(Into::into)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        );
        self
    }

    #[must_use]
    pub fn with_source_uris<I, S>(mut self, uris: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.source_uris = Some(
            uris.into_iter()
                .map(Into::into)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
                .collect(),
        );
        self
    }
}

/// How a caller's `principal` filters records lacking explicit principal metadata.
#[derive(
    Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalMatchPolicy {
    /// Reject any record attributed to a different principal; admit matching
    /// principal records and unattributed workspace-owned records.
    #[default]
    MatchAttributed,
    /// Fail closed unless the record explicitly carries a principal matching
    /// `EvidenceScope::principal`.
    RequireAttributed,
}

/// Explicit frozen clock and temporal cut for deterministic, time-bounded reads.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceTimeCut {
    /// Inclusive upper timestamp bound and frozen clock `now`.
    pub as_of: DateTime<Utc>,
    /// Optional inclusive lower timestamp bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<DateTime<Utc>>,
}

impl EvidenceTimeCut {
    #[must_use]
    pub const fn at(as_of: DateTime<Utc>) -> Self {
        Self {
            as_of,
            not_before: None,
        }
    }

    #[must_use]
    pub const fn window(not_before: DateTime<Utc>, as_of: DateTime<Utc>) -> Self {
        Self {
            as_of,
            not_before: Some(not_before),
        }
    }

    #[must_use]
    pub fn contains(&self, timestamp: DateTime<Utc>) -> bool {
        timestamp <= self.as_of
            && self
                .not_before
                .is_none_or(|not_before| timestamp >= not_before)
    }

    #[must_use]
    pub fn validity_active(
        &self,
        valid_from: Option<DateTime<Utc>>,
        valid_to: Option<DateTime<Utc>>,
    ) -> bool {
        valid_from.is_none_or(|from| from <= self.as_of)
            && valid_to.is_none_or(|to| to > self.as_of)
    }

    #[must_use]
    pub fn as_of_rfc3339(&self) -> String {
        format_utc(self.as_of)
    }

    #[must_use]
    pub fn not_before_rfc3339(&self) -> Option<String> {
        self.not_before.map(format_utc)
    }
}

/// Strict caller-supplied scope binding workspace identity, branch or
/// generation, authorized sources, principal, and time cut.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceScope {
    pub schema: String,
    pub mode: ScopeExecutionMode,
    pub workspace_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    pub authorized_sources: AuthorizedSources,
    pub principal: String,
    #[serde(default)]
    pub principal_policy: PrincipalMatchPolicy,
    pub time_cut: EvidenceTimeCut,
    pub allow_implicit_expansion: bool,
}

/// Admission outcome for a single candidate record evaluated against [`EvidenceScope`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScopeRecordDecision {
    Admitted,
    OutOfBranch,
    OutOfGeneration,
    Denied,
}

/// Reconciliation outcome comparing a capsule/artifact scope against a caller scope.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceScopeReconciliation {
    pub workspace_mismatch: bool,
    pub principal_mismatch: bool,
    pub branch_changed: bool,
    pub generation_changed: bool,
    pub time_cut_violation: bool,
    pub unauthorized_sources: Vec<String>,
}

impl EvidenceScopeReconciliation {
    #[must_use]
    pub fn has_hard_conflict(&self) -> bool {
        self.workspace_mismatch || self.principal_mismatch || self.time_cut_violation
    }

    #[must_use]
    pub fn has_staleness(&self) -> bool {
        self.branch_changed || self.generation_changed
    }

    #[must_use]
    pub fn is_clean(&self) -> bool {
        !self.has_hard_conflict() && !self.has_staleness() && self.unauthorized_sources.is_empty()
    }
}

impl EvidenceScope {
    /// Construct a strict embedded-mode scope (implicit expansion unconditionally disabled).
    #[must_use]
    pub fn strict_embedded(
        workspace_id: impl Into<String>,
        branch: Option<String>,
        generation: Option<u64>,
        authorized_sources: AuthorizedSources,
        principal: impl Into<String>,
        time_cut: EvidenceTimeCut,
    ) -> Self {
        Self {
            schema: EVIDENCE_SCOPE_SCHEMA_V1.to_owned(),
            mode: ScopeExecutionMode::Embedded,
            workspace_id: workspace_id.into().trim().to_owned(),
            workspace_fingerprint: None,
            repository_fingerprint: None,
            branch: normalize_optional_str(branch),
            generation,
            authorized_sources,
            principal: principal.into().trim().to_owned(),
            principal_policy: PrincipalMatchPolicy::MatchAttributed,
            time_cut,
            allow_implicit_expansion: false,
        }
    }

    /// Construct a strict standard-mode scope with implicit expansion disabled by default.
    #[must_use]
    pub fn strict_standard(
        workspace_id: impl Into<String>,
        branch: Option<String>,
        generation: Option<u64>,
        authorized_sources: AuthorizedSources,
        principal: impl Into<String>,
        time_cut: EvidenceTimeCut,
    ) -> Self {
        Self {
            schema: EVIDENCE_SCOPE_SCHEMA_V1.to_owned(),
            mode: ScopeExecutionMode::Standard,
            workspace_id: workspace_id.into().trim().to_owned(),
            workspace_fingerprint: None,
            repository_fingerprint: None,
            branch: normalize_optional_str(branch),
            generation,
            authorized_sources,
            principal: principal.into().trim().to_owned(),
            principal_policy: PrincipalMatchPolicy::MatchAttributed,
            time_cut,
            allow_implicit_expansion: false,
        }
    }

    #[must_use]
    pub fn with_workspace_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.workspace_fingerprint = normalize_optional_str(Some(fingerprint.into()));
        self
    }

    #[must_use]
    pub fn with_repository_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.repository_fingerprint = normalize_optional_str(Some(fingerprint.into()));
        self
    }

    #[must_use]
    pub const fn with_principal_policy(mut self, policy: PrincipalMatchPolicy) -> Self {
        self.principal_policy = policy;
        self
    }

    #[must_use]
    pub const fn with_allow_implicit_expansion(mut self, allow: bool) -> Self {
        self.allow_implicit_expansion = allow;
        self
    }

    /// Whether adjacent-store discovery, ancestor crawling, ambient registry
    /// scans, or ambient coordination probes may run under this scope.
    /// Embedded mode ALWAYS returns `false`.
    #[must_use]
    pub const fn implicit_expansion_allowed(&self) -> bool {
        matches!(self.mode, ScopeExecutionMode::Standard) && self.allow_implicit_expansion
    }

    /// Validate that every mandatory dimension of the strict caller scope is well-formed.
    pub fn validate_strict(&self) -> Result<(), DomainError> {
        if self.schema != EVIDENCE_SCOPE_SCHEMA_V1 {
            return Err(DomainError::Usage {
                message: format!(
                    "Unsupported evidence scope schema `{}`; expected `{EVIDENCE_SCOPE_SCHEMA_V1}`.",
                    self.schema
                ),
                repair: Some("Construct the evidence scope using EvidenceScope::strict_embedded or strict_standard.".to_owned()),
            });
        }
        if self.workspace_id.trim().is_empty() {
            return Err(DomainError::Usage {
                message: "Strict evidence scope requires a non-empty workspace_id.".to_owned(),
                repair: Some(
                    "Supply --scope-workspace-id or EvidenceScope::workspace_id.".to_owned(),
                ),
            });
        }
        if let Some(branch) = &self.branch
            && branch.trim().is_empty()
        {
            return Err(DomainError::Usage {
                message: "Evidence scope `branch` cannot be blank when provided.".to_owned(),
                repair: Some(
                    "Supply a non-empty branch name or omit branch and supply generation."
                        .to_owned(),
                ),
            });
        }
        if self.branch.is_none() && self.generation.is_none() {
            return Err(DomainError::Usage {
                message:
                    "Strict evidence scope requires either `branch` or `generation` (or both)."
                        .to_owned(),
                repair: Some(
                    "Supply --scope-branch <branch> and/or --scope-generation <n>.".to_owned(),
                ),
            });
        }
        if self.principal.trim().is_empty() {
            return Err(DomainError::Usage {
                message: "Strict evidence scope requires a non-empty principal.".to_owned(),
                repair: Some("Supply --scope-principal <principal>.".to_owned()),
            });
        }
        if let Some(not_before) = self.time_cut.not_before
            && not_before > self.time_cut.as_of
        {
            return Err(DomainError::Usage {
                message: "Evidence scope `time_cut.not_before` cannot exceed `time_cut.as_of`."
                    .to_owned(),
                repair: Some("Set --scope-not-before <= --scope-as-of.".to_owned()),
            });
        }
        if matches!(self.mode, ScopeExecutionMode::Embedded) && self.allow_implicit_expansion {
            return Err(DomainError::PolicyDenied {
                message: "Implicit expansion and adjacent-store discovery are forbidden in embedded mode."
                    .to_owned(),
                repair: Some("Set allow_implicit_expansion = false for embedded mode.".to_owned()),
            });
        }
        Ok(())
    }

    /// Canonical BLAKE3 digest of this scope (order-independent JSON encoding).
    #[must_use]
    pub fn scope_hash(&self) -> String {
        let value = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        let canonical = canonical_json_bytes(&value);
        format!("blake3:{}", blake3::hash(canonical.as_bytes()).to_hex())
    }

    /// Verify that the addressed canonical workspace path matches this scope's workspace identity.
    pub fn verify_workspace_path(&self, canonical_workspace: &Path) -> Result<(), DomainError> {
        let addressed_id = crate::core::workspace::stable_workspace_id(canonical_workspace);
        if addressed_id != self.workspace_id {
            return Err(DomainError::PolicyDenied {
                message: format!(
                    "Addressed workspace identity `{addressed_id}` does not match caller evidence scope workspace `{}`.",
                    self.workspace_id
                ),
                repair: Some(
                    "Address the exact workspace authorized by the caller's evidence scope."
                        .to_owned(),
                ),
            });
        }
        if let Some(expected_fp) = self.workspace_fingerprint.as_deref() {
            let actual_fp = crate::config::workspace_fingerprint(canonical_workspace);
            if !actual_fp.eq_ignore_ascii_case(expected_fp) {
                return Err(DomainError::PolicyDenied {
                    message: format!(
                        "Addressed workspace fingerprint `{actual_fp}` does not match caller evidence scope fingerprint `{expected_fp}`."
                    ),
                    repair: Some("Verify workspace path canonicalization matches the bound scope fingerprint.".to_owned()),
                });
            }
        }
        Ok(())
    }

    /// Check whether a database or sidecar file path is authorized before opening it.
    #[must_use]
    pub fn allows_store_path(&self, store_path: &Path) -> bool {
        let Some(allowed) = &self.authorized_sources.store_paths else {
            return true;
        };
        let key = canonical_store_path_key(store_path);
        if allowed.contains(&key) {
            return true;
        }
        // Allow sibling state files (e.g. `.ee/task_frames.json`) residing in
        // the exact `.ee` directory of an authorized `ee.db` store.
        if let Some(parent) = store_path.parent() {
            let parent_db = canonical_store_path_key(&parent.join("ee.db"));
            if allowed.contains(&parent_db) {
                return true;
            }
        }
        false
    }

    #[must_use]
    pub fn allows_source_kind(&self, kind: AuthorizedSourceKind) -> bool {
        if matches!(self.mode, ScopeExecutionMode::Embedded)
            && kind == AuthorizedSourceKind::CoordinationSummaries
        {
            return false;
        }
        self.authorized_sources.source_kinds.contains(&kind)
    }

    /// Check whether a candidate principal satisfies this scope's principal policy.
    #[must_use]
    pub fn allows_principal(&self, candidate: Option<&str>) -> bool {
        let expected = self.principal.trim();
        match candidate.map(str::trim).filter(|value| !value.is_empty()) {
            Some(actual) => actual == expected,
            None => matches!(self.principal_policy, PrincipalMatchPolicy::MatchAttributed),
        }
    }

    /// Evaluate whether a memory row and its tags fall inside this strict evidence scope.
    #[must_use]
    pub fn evaluate_memory(&self, memory: &StoredMemory, tags: &[String]) -> ScopeRecordDecision {
        if !self.allows_source_kind(AuthorizedSourceKind::Memories) {
            return ScopeRecordDecision::Denied;
        }
        if memory.workspace_id != self.workspace_id {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_ids) = &self.authorized_sources.memory_ids
            && !allowed_ids.contains(&memory.id)
        {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_sessions) = &self.authorized_sources.session_ids {
            let has_allowed_session = tags
                .iter()
                .filter(|tag| tag.starts_with("session-"))
                .any(|tag| allowed_sessions.contains(tag));
            if !has_allowed_session {
                return ScopeRecordDecision::Denied;
            }
        }
        if let Some(allowed_uris) = &self.authorized_sources.source_uris {
            let matches_uri = memory
                .provenance_uri
                .as_deref()
                .is_some_and(|uri| allowed_uris.contains(uri));
            if !matches_uri {
                return ScopeRecordDecision::Denied;
            }
        }
        let principal = extract_memory_principal(memory, tags);
        if !self.allows_principal(principal.as_deref()) {
            return ScopeRecordDecision::Denied;
        }
        let Some(created_at) = parse_rfc3339_utc(&memory.created_at) else {
            return ScopeRecordDecision::Denied;
        };
        if !self.time_cut.contains(created_at) {
            return ScopeRecordDecision::Denied;
        }
        let valid_from = memory.valid_from.as_deref().and_then(parse_rfc3339_utc);
        let valid_to = memory.valid_to.as_deref().and_then(parse_rfc3339_utc);
        if memory.valid_from.is_some() && valid_from.is_none() {
            return ScopeRecordDecision::Denied;
        }
        if memory.valid_to.is_some() && valid_to.is_none() {
            return ScopeRecordDecision::Denied;
        }
        if !self.time_cut.validity_active(valid_from, valid_to) {
            return ScopeRecordDecision::Denied;
        }
        if let (Some(expected_branch), Some(record_branch)) =
            (self.branch.as_deref(), extract_memory_branch(tags))
            && record_branch != expected_branch
        {
            return ScopeRecordDecision::OutOfBranch;
        }
        ScopeRecordDecision::Admitted
    }

    /// Evaluate whether a native transcript session falls inside this strict evidence scope.
    #[must_use]
    pub fn evaluate_transcript_session(
        &self,
        session_id: &str,
        workspace_id: &str,
        session_principal: Option<&str>,
        session_branch: Option<&str>,
        started_at: Option<DateTime<Utc>>,
        ended_at: Option<DateTime<Utc>>,
    ) -> ScopeRecordDecision {
        if !self.allows_source_kind(AuthorizedSourceKind::Transcripts) {
            return ScopeRecordDecision::Denied;
        }
        if workspace_id != self.workspace_id {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_sessions) = &self.authorized_sources.session_ids
            && !allowed_sessions.contains(session_id)
        {
            return ScopeRecordDecision::Denied;
        }
        if !self.allows_principal(session_principal) {
            return ScopeRecordDecision::Denied;
        }
        if let Some(started) = started_at
            && started > self.time_cut.as_of
        {
            return ScopeRecordDecision::Denied;
        }
        if let Some(activity) = ended_at.or(started_at)
            && !self.time_cut.contains(activity)
        {
            return ScopeRecordDecision::Denied;
        }
        if let (Some(expected_branch), Some(record_branch)) =
            (self.branch.as_deref(), session_branch)
            && record_branch != expected_branch
        {
            return ScopeRecordDecision::OutOfBranch;
        }
        ScopeRecordDecision::Admitted
    }

    /// Evaluate whether a transcript evidence span falls inside this strict evidence scope.
    #[must_use]
    pub fn evaluate_evidence_span(&self, span: &StoredEvidenceSpan) -> ScopeRecordDecision {
        if !self.allows_source_kind(AuthorizedSourceKind::Transcripts) {
            return ScopeRecordDecision::Denied;
        }
        if span.workspace_id != self.workspace_id {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_sessions) = &self.authorized_sources.session_ids
            && !allowed_sessions.contains(&span.session_id)
        {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_evidence) = &self.authorized_sources.evidence_ids
            && !allowed_evidence.contains(&span.id)
        {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_uris) = &self.authorized_sources.source_uris {
            let uri = span.canonical_provenance_uri();
            if !allowed_uris.contains(&uri) {
                return ScopeRecordDecision::Denied;
            }
        }
        let Some(created_at) = parse_rfc3339_utc(&span.created_at) else {
            return ScopeRecordDecision::Denied;
        };
        if !self.time_cut.contains(created_at) {
            return ScopeRecordDecision::Denied;
        }
        ScopeRecordDecision::Admitted
    }

    /// Evaluate whether a passive task frame falls inside this strict evidence scope.
    #[must_use]
    pub fn evaluate_task_frame(&self, frame: &TaskFrameRecord) -> ScopeRecordDecision {
        if !self.allows_source_kind(AuthorizedSourceKind::TaskFrames) {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_frames) = &self.authorized_sources.task_frame_ids
            && !allowed_frames.contains(&frame.id)
        {
            return ScopeRecordDecision::Denied;
        }
        if !self.allows_principal(Some(&frame.actor)) {
            return ScopeRecordDecision::Denied;
        }
        if let Some(allowed_uris) = &self.authorized_sources.source_uris {
            let matches_source = allowed_uris.contains(&frame.source)
                || frame
                    .evidence_links
                    .iter()
                    .any(|link| allowed_uris.contains(&format!("{}:{}", link.kind, link.id)));
            if !matches_source {
                return ScopeRecordDecision::Denied;
            }
        }
        let Some(created_at) = parse_rfc3339_utc(&frame.created_at) else {
            return ScopeRecordDecision::Denied;
        };
        let Some(updated_at) = parse_rfc3339_utc(&frame.updated_at) else {
            return ScopeRecordDecision::Denied;
        };
        if !self.time_cut.contains(created_at) || !self.time_cut.contains(updated_at) {
            return ScopeRecordDecision::Denied;
        }
        if let (Some(expected_branch), Some(frame_branch)) =
            (self.branch.as_deref(), frame.branch.as_deref())
            && frame_branch != expected_branch
        {
            return ScopeRecordDecision::OutOfBranch;
        }
        if let (Some(expected_gen), Some(frame_gen)) = (self.generation, frame.generation)
            && frame_gen != expected_gen
        {
            return ScopeRecordDecision::OutOfGeneration;
        }
        ScopeRecordDecision::Admitted
    }

    /// Reconcile a previously captured scope (for example from a handoff capsule)
    /// against this caller's active scope.
    #[must_use]
    pub fn reconcile_with(&self, captured: &Self) -> EvidenceScopeReconciliation {
        let mut reconciliation = EvidenceScopeReconciliation::default();
        if captured.workspace_id != self.workspace_id {
            reconciliation.workspace_mismatch = true;
        }
        if let (Some(expected_fp), Some(captured_fp)) = (
            self.workspace_fingerprint.as_deref(),
            captured.workspace_fingerprint.as_deref(),
        ) && !expected_fp.eq_ignore_ascii_case(captured_fp)
        {
            reconciliation.workspace_mismatch = true;
        }
        if captured.principal.trim() != self.principal.trim() {
            reconciliation.principal_mismatch = true;
        }
        if let (Some(expected_branch), Some(captured_branch)) =
            (self.branch.as_deref(), captured.branch.as_deref())
            && expected_branch != captured_branch
        {
            reconciliation.branch_changed = true;
        }
        if let (Some(expected_gen), Some(captured_gen)) = (self.generation, captured.generation)
            && expected_gen != captured_gen
        {
            reconciliation.generation_changed = true;
        }
        if captured.time_cut.as_of > self.time_cut.as_of {
            reconciliation.time_cut_violation = true;
        }
        for kind in &captured.authorized_sources.source_kinds {
            if !self.allows_source_kind(*kind) {
                reconciliation
                    .unauthorized_sources
                    .push(kind.as_str().to_owned());
            }
        }
        reconciliation.unauthorized_sources.sort();
        reconciliation.unauthorized_sources.dedup();
        reconciliation
    }
}

/// Distinct epistemic continuity state of a resume or handoff result.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuityState {
    /// Directly observed, authorized, in-scope evidence is present without
    /// scope staleness or unresolved contradictions.
    Observed,
    /// Only heuristic/inferred continuity is present (e.g., write-time gap
    /// clustering); NOT established continuity.
    InferredOnly,
    /// Authorized in-scope evidence contains unresolved contradictions,
    /// competing active frames, or conflicting scope assertions.
    Conflicting,
    /// Addressed workspace or store is uninitialized (distinct from `Empty`).
    Missing,
    /// Initialized workspace matched scope cleanly with zero admissible records
    /// and no withdrawals or withheld sources (e.g. empty search).
    Empty,
    /// Workspace branch or generation changed relative to scope, or stored
    /// records belong to a prior branch/generation.
    Stale,
    /// Continuity cannot be established because evidence was withdrawn,
    /// excluded, sealed, or scope provenance could not be verified.
    Unknown,
}

impl ContinuityState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::InferredOnly => "inferred_only",
            Self::Conflicting => "conflicting",
            Self::Missing => "missing",
            Self::Empty => "empty",
            Self::Stale => "stale",
            Self::Unknown => "unknown",
        }
    }

    #[must_use]
    pub const fn establishes_continuity(self) -> bool {
        matches!(self, Self::Observed)
    }
}

/// Four-way evidence classification required by the scoped continuity contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceClass {
    Observed,
    Inferred,
    Missing,
    Conflicting,
}

impl EvidenceClass {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Inferred => "inferred",
            Self::Missing => "missing",
            Self::Conflicting => "conflicting",
        }
    }
}

/// Verifiable, redaction-safe citation for one evidence entry.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCitation {
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// One structured item inside [`EvidenceLedger`].
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceEntry {
    pub code: String,
    pub source_kind: String,
    pub summary: String,
    pub explanation: String,
    pub continuity_established: bool,
    pub citations: Vec<EvidenceCitation>,
}

impl EvidenceEntry {
    pub fn canonicalize(&mut self) {
        self.citations.sort();
        self.citations.dedup();
    }
}

/// Structured evidence ledger preserving `observed`, `inferred`, `missing`,
/// and `conflicting` evidence as distinct, deterministically ordered results.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceLedger {
    pub schema: String,
    pub continuity_state: ContinuityState,
    pub continuity_established: bool,
    pub observed: Vec<EvidenceEntry>,
    pub inferred: Vec<EvidenceEntry>,
    pub missing: Vec<EvidenceEntry>,
    pub conflicting: Vec<EvidenceEntry>,
}

impl EvidenceLedger {
    #[must_use]
    pub fn new(continuity_state: ContinuityState) -> Self {
        Self {
            schema: EVIDENCE_LEDGER_SCHEMA_V1.to_owned(),
            continuity_state,
            continuity_established: continuity_state.establishes_continuity(),
            observed: Vec::new(),
            inferred: Vec::new(),
            missing: Vec::new(),
            conflicting: Vec::new(),
        }
    }

    pub fn canonicalize(&mut self) {
        for list in [
            &mut self.observed,
            &mut self.inferred,
            &mut self.missing,
            &mut self.conflicting,
        ] {
            for entry in list.iter_mut() {
                entry.canonicalize();
            }
            list.sort();
            list.dedup();
        }
        self.continuity_established =
            self.continuity_state.establishes_continuity() && !self.observed.is_empty();
    }
}

/// Explicit record of scope enforcement and ambient discovery posture.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeEnforcementSummary {
    pub schema: String,
    pub mode: ScopeExecutionMode,
    pub strict_scope_applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_hash: Option<String>,
    pub implicit_expansion_disabled: bool,
    pub ambient_discovery_performed: bool,
    pub adjacent_stores_opened: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_branch: Option<String>,
    pub branch_changed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<u64>,
    pub generation_changed: bool,
    pub time_cut_as_of: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_cut_not_before: Option<String>,
}

impl ScopeEnforcementSummary {
    #[must_use]
    pub fn unscoped(
        now: DateTime<Utc>,
        ambient_discovery_performed: bool,
        adjacent_stores_opened: usize,
        observed_branch: Option<String>,
        observed_generation: Option<u64>,
    ) -> Self {
        Self {
            schema: SCOPE_ENFORCEMENT_SCHEMA_V1.to_owned(),
            mode: ScopeExecutionMode::Standard,
            strict_scope_applied: false,
            scope_hash: None,
            implicit_expansion_disabled: false,
            ambient_discovery_performed,
            adjacent_stores_opened,
            expected_branch: None,
            observed_branch,
            branch_changed: false,
            expected_generation: None,
            observed_generation,
            generation_changed: false,
            time_cut_as_of: format_utc(now),
            time_cut_not_before: None,
        }
    }

    #[must_use]
    pub fn from_scope(
        scope: &EvidenceScope,
        ambient_discovery_performed: bool,
        adjacent_stores_opened: usize,
        observed_branch: Option<String>,
        observed_generation: Option<u64>,
        branch_changed: bool,
        generation_changed: bool,
    ) -> Self {
        Self {
            schema: SCOPE_ENFORCEMENT_SCHEMA_V1.to_owned(),
            mode: scope.mode,
            strict_scope_applied: true,
            scope_hash: Some(scope.scope_hash()),
            implicit_expansion_disabled: !scope.implicit_expansion_allowed(),
            ambient_discovery_performed,
            adjacent_stores_opened,
            expected_branch: scope.branch.clone(),
            observed_branch,
            branch_changed,
            expected_generation: scope.generation,
            observed_generation,
            generation_changed,
            time_cut_as_of: scope.time_cut.as_of_rfc3339(),
            time_cut_not_before: scope.time_cut.not_before_rfc3339(),
        }
    }
}

/// Extract principal attribution from memory tags (`principal:`, `actor:`, `agent:`)
/// or from `trust_subclass` / `provenance_uri`.
#[must_use]
pub fn extract_memory_principal(memory: &StoredMemory, tags: &[String]) -> Option<String> {
    let from_tags = tags
        .iter()
        .filter_map(|tag| {
            tag.strip_prefix("principal:")
                .or_else(|| tag.strip_prefix("actor:"))
                .or_else(|| tag.strip_prefix("agent:"))
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .min();
    from_tags.or_else(|| memory_producer_agent(memory))
}

/// Extract explicit `branch:<name>` tag from a memory's tags.
#[must_use]
pub fn extract_memory_branch(tags: &[String]) -> Option<String> {
    tags.iter()
        .filter_map(|tag| {
            tag.strip_prefix("branch:")
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .min()
}

/// Extract principal attribution from session `metadata_json` or `agent_name`.
#[must_use]
pub fn extract_session_principal(
    agent_name: Option<&str>,
    metadata_json: Option<&str>,
) -> Option<String> {
    if let Some(raw) = metadata_json
        && let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(raw)
    {
        for key in ["principal", "actor", "agent"] {
            if let Some(value) = map
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                return Some(value.to_owned());
            }
        }
    }
    agent_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Extract branch attribution from session `metadata_json`.
#[must_use]
pub fn extract_session_branch(metadata_json: Option<&str>) -> Option<String> {
    let raw = metadata_json?;
    let serde_json::Value::Object(map) = serde_json::from_str::<serde_json::Value>(raw).ok()?
    else {
        return None;
    };
    for key in ["branch", "gitBranch", "git_branch"] {
        if let Some(value) = map
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Some(value.to_owned());
        }
    }
    None
}

/// Read the checked-out git branch strictly from `<workspace>/.git/HEAD` without
/// spawning a subprocess or crawling parent directories.
#[must_use]
pub fn read_local_git_branch_no_crawl(workspace_path: &Path) -> Option<String> {
    let git_dir = workspace_path.join(".git");
    let git_meta = fs::symlink_metadata(&git_dir).ok()?;
    if !git_meta.file_type().is_dir() {
        return None;
    }
    let head_path = git_dir.join("HEAD");
    let head_meta = fs::symlink_metadata(&head_path).ok()?;
    if !head_meta.file_type().is_file() || head_meta.len() > LOCAL_GIT_HEAD_MAX_BYTES {
        return None;
    }
    let mut open_options = OpenOptions::new();
    open_options.read(true);
    #[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let mut file = open_options.open(&head_path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut content = String::new();
    (&mut file)
        .take(LOCAL_GIT_HEAD_MAX_BYTES.saturating_add(1))
        .read_to_string(&mut content)
        .ok()?;
    if content.len() as u64 > LOCAL_GIT_HEAD_MAX_BYTES {
        return None;
    }
    parse_git_head_content(&content)
}

#[must_use]
pub fn parse_git_head_content(content: &str) -> Option<String> {
    let line = content.lines().next()?.trim();
    if line.is_empty() {
        return None;
    }
    if let Some(branch) = line.strip_prefix("ref: refs/heads/") {
        let branch = branch.trim();
        return (!branch.is_empty()).then(|| branch.to_owned());
    }
    if let Some(reference) = line.strip_prefix("ref:") {
        let reference = reference.trim();
        return (!reference.is_empty()).then(|| reference.to_owned());
    }
    if (line.len() == 40 || line.len() == 64) && line.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(format!("detached:{}", &line[..12]));
    }
    None
}

#[must_use]
pub fn canonical_store_path_key(path: &Path) -> String {
    let resolved = crate::config::workspace::canonical_workspace_root_or_lexical(path);
    resolved.to_string_lossy().into_owned()
}

#[must_use]
pub fn parse_rfc3339_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

#[must_use]
pub fn format_utc(timestamp: DateTime<Utc>) -> String {
    timestamp.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn normalize_optional_str(value: Option<String>) -> Option<String> {
    value.and_then(|inner| {
        let trimmed = inner.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

fn canonical_json_bytes(value: &serde_json::Value) -> String {
    let canonical = canonicalize_json(value);
    serde_json::to_string(&canonical).unwrap_or_else(|_| "null".to_owned())
}

fn canonicalize_json(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let sorted: BTreeMap<String, serde_json::Value> = map
                .iter()
                .map(|(key, val)| (key.clone(), canonicalize_json(val)))
                .collect();
            let mut out = serde_json::Map::new();
            for (key, val) in sorted {
                out.insert(key, val);
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json).collect())
        }
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .expect("valid RFC3339 timestamp")
            .with_timezone(&Utc)
    }

    #[test]
    fn validate_strict_rejects_missing_dimensions_and_embedded_expansion() {
        let base = EvidenceScope::strict_embedded(
            "ws_01",
            Some("main".to_owned()),
            Some(3),
            AuthorizedSources::local_resume(),
            "agent-alpha",
            EvidenceTimeCut::at(ts("2026-10-15T12:00:00Z")),
        );
        assert!(base.validate_strict().is_ok());

        let mut bad_schema = base.clone();
        bad_schema.schema = "ee.other.v1".to_owned();
        assert!(matches!(
            bad_schema.validate_strict(),
            Err(DomainError::Usage { .. })
        ));

        let mut blank_ws = base.clone();
        blank_ws.workspace_id = "   ".to_owned();
        assert!(matches!(
            blank_ws.validate_strict(),
            Err(DomainError::Usage { .. })
        ));

        let mut no_branch_or_gen = base.clone();
        no_branch_or_gen.branch = None;
        no_branch_or_gen.generation = None;
        assert!(matches!(
            no_branch_or_gen.validate_strict(),
            Err(DomainError::Usage { .. })
        ));

        let mut blank_principal = base.clone();
        blank_principal.principal = String::new();
        assert!(matches!(
            blank_principal.validate_strict(),
            Err(DomainError::Usage { .. })
        ));

        let mut inverted_window = base.clone();
        inverted_window.time_cut =
            EvidenceTimeCut::window(ts("2026-10-15T13:00:00Z"), ts("2026-10-15T12:00:00Z"));
        assert!(matches!(
            inverted_window.validate_strict(),
            Err(DomainError::Usage { .. })
        ));

        let expanded_embedded = base.with_allow_implicit_expansion(true);
        assert!(matches!(
            expanded_embedded.validate_strict(),
            Err(DomainError::PolicyDenied { .. })
        ));
        assert!(!expanded_embedded.implicit_expansion_allowed());
    }

    #[test]
    fn embedded_mode_always_denies_coordination_summaries() {
        let scope = EvidenceScope::strict_embedded(
            "ws_01",
            Some("main".to_owned()),
            None,
            AuthorizedSources::none().with_source_kinds([
                AuthorizedSourceKind::Memories,
                AuthorizedSourceKind::CoordinationSummaries,
            ]),
            "agent-alpha",
            EvidenceTimeCut::at(ts("2026-10-15T12:00:00Z")),
        );
        assert!(scope.allows_source_kind(AuthorizedSourceKind::Memories));
        assert!(!scope.allows_source_kind(AuthorizedSourceKind::CoordinationSummaries));
    }

    #[test]
    fn parse_git_head_content_handles_branches_refs_detached_and_invalid() {
        assert_eq!(
            parse_git_head_content("ref: refs/heads/main\n").as_deref(),
            Some("main")
        );
        assert_eq!(
            parse_git_head_content("ref: refs/heads/feat/strict-scope\n").as_deref(),
            Some("feat/strict-scope")
        );
        assert_eq!(
            parse_git_head_content("ref: refs/tags/v1.0.0\n").as_deref(),
            Some("refs/tags/v1.0.0")
        );
        assert_eq!(
            parse_git_head_content("0123456789abcdef0123456789abcdef01234567\n").as_deref(),
            Some("detached:0123456789ab")
        );
        assert_eq!(parse_git_head_content("   \n"), None);
        assert_eq!(parse_git_head_content("not-a-valid-head"), None);
    }

    #[test]
    fn reconcile_with_flags_workspace_principal_branch_generation_time_and_sources() {
        let active = EvidenceScope::strict_embedded(
            "ws_alpha",
            Some("feature".to_owned()),
            Some(9),
            AuthorizedSources::local_resume(),
            "agent-alpha",
            EvidenceTimeCut::at(ts("2026-10-15T12:00:00Z")),
        );
        let captured = EvidenceScope::strict_embedded(
            "ws_beta",
            Some("main".to_owned()),
            Some(8),
            AuthorizedSources::local_handoff(),
            "agent-beta",
            EvidenceTimeCut::at(ts("2026-10-15T12:05:00Z")),
        );
        let rec = active.reconcile_with(&captured);
        assert!(rec.workspace_mismatch);
        assert!(rec.principal_mismatch);
        assert!(rec.branch_changed);
        assert!(rec.generation_changed);
        assert!(rec.time_cut_violation);
        assert!(rec.has_hard_conflict());
        assert!(rec.has_staleness());
        assert!(!rec.is_clean());
        assert_eq!(
            rec.unauthorized_sources,
            vec!["focus".to_owned(), "handoff_capsule".to_owned()]
        );
    }

    #[test]
    fn scope_mode_and_source_kind_from_str_round_trip() {
        assert_eq!(
            "embedded".parse::<ScopeExecutionMode>().ok(),
            Some(ScopeExecutionMode::Embedded)
        );
        assert_eq!(
            "standard".parse::<ScopeExecutionMode>().ok(),
            Some(ScopeExecutionMode::Standard)
        );
        assert!("invalid".parse::<ScopeExecutionMode>().is_err());

        for kind in [
            AuthorizedSourceKind::Memories,
            AuthorizedSourceKind::Transcripts,
            AuthorizedSourceKind::TaskFrames,
            AuthorizedSourceKind::Focus,
            AuthorizedSourceKind::HandoffCapsule,
            AuthorizedSourceKind::CoordinationSummaries,
        ] {
            assert_eq!(
                kind.as_str().parse::<AuthorizedSourceKind>().ok(),
                Some(kind)
            );
        }
        assert!("unknown_kind".parse::<AuthorizedSourceKind>().is_err());
    }
}
