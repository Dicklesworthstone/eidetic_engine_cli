//! Versioned named context profile resolution from bounded, caller-approved sources.
//!
//! Named context profiles let query-file and library callers reproduce
//! workspace-specific pack selection policies without silently falling back to
//! a built-in profile or discovering unapproved files outside the explicit
//! boundary.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::models::{
    CONTEXT_PROFILE_SCHEMA_V1, ContextProfile, ContextProfileHitsBoostWeights, ContextProfileName,
    ContextProfileObjective, ContextProfileSectionMix,
};

/// Schema version for a named context profile reference (`output.profileRef`).
pub const CONTEXT_PROFILE_REF_SCHEMA_V1: &str = "ee.context.profile_ref.v1";

/// Schema version for a bounded named context profile definition file.
pub const CONTEXT_PROFILE_SET_SCHEMA_V1: &str = "ee.context.profile_set.v1";

/// Canonical policy digest domain tag for resolved named context profiles.
pub const CONTEXT_PROFILE_POLICY_DIGEST_SCHEMA_V1: &str = "ee.context.profile.policy.v1";

/// Maximum file size accepted for a named context profile set (64 KiB).
pub const NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES: u64 = 64 * 1024;

/// Maximum number of profile definitions permitted in one profile set file.
pub const NAMED_CONTEXT_PROFILE_MAX_ENTRIES: usize = 64;

/// Maximum `extends` chain depth before refusing as an excessive reference chain.
pub const NAMED_CONTEXT_PROFILE_MAX_INHERITANCE_DEPTH: usize = 8;

/// Maximum length of a named context profile identifier.
pub const NAMED_CONTEXT_PROFILE_NAME_MAX_LEN: usize = 64;

const MAX_DISPLAY_NAME_LEN: usize = 128;
const MAX_DESCRIPTION_LEN: usize = 512;
const DEFAULT_BUILTIN_CANDIDATE_POOL: u32 = 64;

const ALLOWED_REF_KEYS: &[&str] = &["version", "name", "source"];
const ALLOWED_SET_KEYS: &[&str] = &["schema", "profiles"];
const ALLOWED_PROFILE_KEYS: &[&str] = &[
    "schema",
    "name",
    "displayName",
    "extends",
    "objective",
    "sectionMix",
    "hitsBoostWeights",
    "defaultCandidatePool",
    "maxTokens",
    "candidatePool",
    "maxCandidatePool",
    "description",
    "builtin",
];
const ALLOWED_SECTION_MIX_KEYS: &[&str] = &[
    "proceduralRulesBps",
    "decisionsBps",
    "failuresBps",
    "evidenceBps",
    "artifactsBps",
    "totalBps",
];
const ALLOWED_HITS_KEYS: &[&str] = &["authority", "hub"];

/// Versioned reference to a named context profile inside an approved source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamedContextProfileRef {
    pub version: String,
    pub name: String,
    pub source: String,
}

impl NamedContextProfileRef {
    /// Construct a `ee.context.profile_ref.v1` reference.
    #[must_use]
    pub fn v1(name: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            version: CONTEXT_PROFILE_REF_SCHEMA_V1.to_owned(),
            name: name.into(),
            source: source.into(),
        }
    }
}

/// Caller-supplied input to resolve a named context profile before retrieval.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedContextProfileInput {
    pub reference: NamedContextProfileRef,
    /// Optional explicit file path approved by the caller (e.g., CLI `--profile-source`).
    /// When set, ONLY this exact file is accepted and workspace `.ee/` discovery is disabled.
    pub approved_source: Option<PathBuf>,
}

impl NamedContextProfileInput {
    #[must_use]
    pub fn new(reference: NamedContextProfileRef, approved_source: Option<PathBuf>) -> Self {
        Self {
            reference,
            approved_source,
        }
    }
}

/// Allowed budget ceilings that a named context profile may tighten but never increase.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContextProfileBudgetCeiling {
    pub max_tokens: u32,
    pub candidate_pool: u32,
}

/// Origin category for an effective context profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextProfileOriginKind {
    Builtin,
    ApprovedFile,
}

impl ContextProfileOriginKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::ApprovedFile => "approved_file",
        }
    }
}

/// Provenance of an effective context profile exposed to callers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextProfileOrigin {
    pub kind: ContextProfileOriginKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_schema: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inheritance_chain: Vec<String>,
}

/// Copy-only selection policy subset consumed directly by the pack assembly engine.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResolvedContextProfilePolicy {
    pub base_profile: ContextProfileName,
    pub objective: ContextProfileObjective,
    pub section_mix: ContextProfileSectionMix,
}

impl ResolvedContextProfilePolicy {
    #[must_use]
    pub const fn builtin(profile: ContextProfileName) -> Self {
        let builtin = ContextProfile::builtin(profile);
        Self {
            base_profile: profile,
            objective: builtin.objective,
            section_mix: builtin.section_mix,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        self.base_profile.as_str()
    }
}

/// Fully validated, resolved context profile ready for retrieval, packing, caching, and deltas.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedContextProfile {
    pub name: String,
    pub display_name: String,
    pub base_profile: ContextProfileName,
    pub objective: ContextProfileObjective,
    pub section_mix: ContextProfileSectionMix,
    pub hits_boost_weights: ContextProfileHitsBoostWeights,
    pub default_candidate_pool: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens_cap: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_pool_cap: Option<u32>,
    pub origin: ContextProfileOrigin,
    pub policy_digest: String,
}

impl Eq for ResolvedContextProfile {}

impl ResolvedContextProfile {
    /// Construct the resolved representation of a built-in profile.
    #[must_use]
    pub fn builtin(profile: ContextProfileName) -> Self {
        let spec = ContextProfile::builtin(profile);
        let hits = profile.hits_boost_weights();
        let origin = ContextProfileOrigin {
            kind: ContextProfileOriginKind::Builtin,
            source: None,
            reference_version: None,
            source_schema: None,
            inheritance_chain: Vec::new(),
        };
        let policy_digest = compute_context_profile_policy_digest(
            spec.name.as_str(),
            &origin,
            spec.objective,
            spec.section_mix,
            hits,
            spec.default_candidate_pool,
            None,
            None,
        );
        Self {
            name: spec.name.as_str().to_owned(),
            display_name: spec.display_name.to_owned(),
            base_profile: profile,
            objective: spec.objective,
            section_mix: spec.section_mix,
            hits_boost_weights: hits,
            default_candidate_pool: spec.default_candidate_pool,
            max_tokens_cap: None,
            candidate_pool_cap: None,
            origin,
            policy_digest,
        }
    }

    #[must_use]
    pub const fn selection_policy(&self) -> ResolvedContextProfilePolicy {
        ResolvedContextProfilePolicy {
            base_profile: self.base_profile,
            objective: self.objective,
            section_mix: self.section_mix,
        }
    }

    #[must_use]
    pub const fn is_named(&self) -> bool {
        matches!(self.origin.kind, ContextProfileOriginKind::ApprovedFile)
    }

    /// Render machine-readable effective profile and origin metadata for pack responses.
    #[must_use]
    pub fn metadata_json(&self) -> JsonValue {
        let mut obj = serde_json::Map::new();
        obj.insert("name".to_owned(), json!(self.name));
        obj.insert("displayName".to_owned(), json!(self.display_name));
        obj.insert("baseProfile".to_owned(), json!(self.base_profile.as_str()));
        obj.insert("objective".to_owned(), json!(self.objective.as_str()));
        obj.insert("sectionMix".to_owned(), self.section_mix.data_json());
        obj.insert(
            "hitsBoostWeights".to_owned(),
            self.hits_boost_weights.data_json(),
        );
        obj.insert(
            "defaultCandidatePool".to_owned(),
            json!(self.default_candidate_pool),
        );
        if let Some(cap) = self.max_tokens_cap {
            obj.insert("maxTokensCap".to_owned(), json!(cap));
        }
        if let Some(cap) = self.candidate_pool_cap {
            obj.insert("candidatePoolCap".to_owned(), json!(cap));
        }
        obj.insert("policyDigest".to_owned(), json!(self.policy_digest));
        obj.insert(
            "origin".to_owned(),
            json!({
                "kind": self.origin.kind.as_str(),
                "source": self.origin.source,
                "referenceVersion": self.origin.reference_version,
                "sourceSchema": self.origin.source_schema,
                "inheritanceChain": self.origin.inheritance_chain,
            }),
        );
        JsonValue::Object(obj)
    }
}

/// Stable failure category for named context profile validation and resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NamedContextProfileErrorKind {
    UnknownVersion,
    UnknownProfile,
    SourceNotFound,
    SourceUnapproved,
    MalformedSource,
    ProfileCycle,
    InvalidProfile,
    BudgetIncrease,
}

impl NamedContextProfileErrorKind {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::UnknownVersion => "ERR_UNKNOWN_CONTEXT_PROFILE_VERSION",
            Self::UnknownProfile => "ERR_UNKNOWN_CONTEXT_PROFILE",
            Self::SourceNotFound => "ERR_CONTEXT_PROFILE_SOURCE_NOT_FOUND",
            Self::SourceUnapproved => "ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED",
            Self::MalformedSource => "ERR_MALFORMED_CONTEXT_PROFILE",
            Self::ProfileCycle => "ERR_CONTEXT_PROFILE_CYCLE",
            Self::InvalidProfile => "ERR_INVALID_CONTEXT_PROFILE",
            Self::BudgetIncrease => "ERR_CONTEXT_PROFILE_BUDGET_INCREASE",
        }
    }
}

/// Typed refusal returned whenever a named context profile cannot be safely resolved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NamedContextProfileError {
    pub kind: NamedContextProfileErrorKind,
    pub message: String,
    pub repair: String,
}

impl NamedContextProfileError {
    #[must_use]
    pub fn new(
        kind: NamedContextProfileErrorKind,
        message: impl Into<String>,
        repair: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            message: message.into(),
            repair: repair.into(),
        }
    }

    #[must_use]
    pub const fn code(&self) -> &'static str {
        self.kind.code()
    }
}

impl fmt::Display for NamedContextProfileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code(), self.message)
    }
}

impl std::error::Error for NamedContextProfileError {}

/// Parse and validate an `ee.context.profile_ref.v1` object from a query document.
///
/// # Errors
///
/// Returns [`NamedContextProfileError`] if the object has unknown keys, an
/// unsupported version, an invalid name, or an omitted/unsafe source path.
pub fn parse_named_context_profile_ref(
    value: &JsonValue,
) -> Result<NamedContextProfileRef, NamedContextProfileError> {
    let Some(object) = value.as_object() else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            "output.profileRef must be a JSON object.",
            format!(
                "Use {{\"version\": \"{CONTEXT_PROFILE_REF_SCHEMA_V1}\", \"name\": \"<profile>\", \"source\": \".ee/context-profiles.json\"}}."
            ),
        ));
    };

    for key in object.keys() {
        if !ALLOWED_REF_KEYS.contains(&key.as_str()) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Unknown field 'output.profileRef.{key}'."),
                "Keep only version, name, and source on output.profileRef.",
            ));
        }
    }

    let version = object
        .get("version")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::UnknownVersion,
                "output.profileRef.version is required.",
                format!("Set output.profileRef.version to \"{CONTEXT_PROFILE_REF_SCHEMA_V1}\"."),
            )
        })?;
    if version != CONTEXT_PROFILE_REF_SCHEMA_V1 {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::UnknownVersion,
            format!("Unsupported output.profileRef.version '{version}'."),
            format!("Set output.profileRef.version to \"{CONTEXT_PROFILE_REF_SCHEMA_V1}\"."),
        ));
    }

    let raw_name = object
        .get("name")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .ok_or_else(|| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                "output.profileRef.name must be a non-empty string.",
                "Set output.profileRef.name to a named profile defined in the approved source.",
            )
        })?;
    validate_named_profile_identifier(raw_name, "output.profileRef.name")?;

    let raw_source = object
        .get("source")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceUnapproved,
                "output.profileRef.source is required; implicit profile discovery is not permitted.",
                "Set output.profileRef.source to a regular file under '.ee/' or match an explicit --profile-source.",
            )
        })?;
    validate_raw_source_token(raw_source, "output.profileRef.source")?;

    Ok(NamedContextProfileRef {
        version: version.to_owned(),
        name: raw_name.to_owned(),
        source: raw_source.to_owned(),
    })
}

/// Resolve and validate a named context profile before retrieval executes.
///
/// # Errors
///
/// Returns [`NamedContextProfileError`] when the reference version is unknown,
/// the source is unapproved/missing/symlinked/oversized/malformed, the profile
/// name is absent, an `extends` cycle or depth overflow exists, any policy field
/// is invalid, or the definition attempts to increase the caller's budget ceiling.
pub fn resolve_named_context_profile(
    workspace_root: &Path,
    input: &NamedContextProfileInput,
    budget_ceiling: ContextProfileBudgetCeiling,
) -> Result<ResolvedContextProfile, NamedContextProfileError> {
    if input.reference.version.trim() != CONTEXT_PROFILE_REF_SCHEMA_V1 {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::UnknownVersion,
            format!(
                "Unsupported named context profile reference version '{}'.",
                input.reference.version
            ),
            format!("Use version \"{CONTEXT_PROFILE_REF_SCHEMA_V1}\"."),
        ));
    }
    let name = input.reference.name.trim();
    validate_named_profile_identifier(name, "profileRef.name")?;
    let source_token = input.reference.source.trim();
    validate_raw_source_token(source_token, "profileRef.source")?;

    if budget_ceiling.max_tokens == 0 || budget_ceiling.candidate_pool == 0 {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            "Budget ceiling for context profile resolution must be positive.",
            "Provide positive max_tokens and candidate_pool limits.",
        ));
    }

    let approved_file = resolve_approved_profile_source(
        workspace_root,
        source_token,
        input.approved_source.as_deref(),
    )?;
    let raw_bytes = read_bounded_profile_file(&approved_file.disk_path)?;
    let content = String::from_utf8(raw_bytes).map_err(|error| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Named context profile source '{}' is not valid UTF-8 JSON: {error}",
                approved_file.display_origin
            ),
            "Save the context profile set as valid UTF-8 JSON.",
        )
    })?;

    let root: JsonValue = serde_json::from_str(&content).map_err(|error| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Malformed named context profile JSON in '{}': {error}",
                approved_file.display_origin
            ),
            "Fix JSON syntax errors in the approved context profile set file.",
        )
    })?;
    let root_obj = root.as_object().ok_or_else(|| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Named context profile source '{}' must be a JSON object.",
                approved_file.display_origin
            ),
            format!(
                "Use {{\"schema\": \"{CONTEXT_PROFILE_SET_SCHEMA_V1}\", \"profiles\": {{...}}}}."
            ),
        )
    })?;

    for key in root_obj.keys() {
        if !ALLOWED_SET_KEYS.contains(&key.as_str()) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::MalformedSource,
                format!(
                    "Unknown top-level field '{key}' in context profile source '{}'.",
                    approved_file.display_origin
                ),
                "Keep only 'schema' and 'profiles' at the top level of the profile set file.",
            ));
        }
    }

    let schema = root_obj
        .get("schema")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::UnknownVersion,
                format!(
                    "Context profile source '{}' is missing required 'schema'.",
                    approved_file.display_origin
                ),
                format!("Set \"schema\": \"{CONTEXT_PROFILE_SET_SCHEMA_V1}\"."),
            )
        })?;
    if schema != CONTEXT_PROFILE_SET_SCHEMA_V1 {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::UnknownVersion,
            format!(
                "Unsupported context profile source schema '{schema}' in '{}'.",
                approved_file.display_origin
            ),
            format!("Set \"schema\": \"{CONTEXT_PROFILE_SET_SCHEMA_V1}\"."),
        ));
    }

    let profiles_map = root_obj
        .get("profiles")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::MalformedSource,
                format!(
                    "Context profile source '{}' must contain a 'profiles' object.",
                    approved_file.display_origin
                ),
                "Define named profiles as key-value entries under \"profiles\".",
            )
        })?;

    if profiles_map.len() > NAMED_CONTEXT_PROFILE_MAX_ENTRIES {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Context profile source '{}' defines {} profiles, exceeding the limit of {}.",
                approved_file.display_origin,
                profiles_map.len(),
                NAMED_CONTEXT_PROFILE_MAX_ENTRIES
            ),
            format!(
                "Keep at most {NAMED_CONTEXT_PROFILE_MAX_ENTRIES} profile definitions per approved source file."
            ),
        ));
    }

    if !profiles_map.contains_key(name) {
        let mut available: Vec<&str> = profiles_map.keys().map(String::as_str).collect();
        available.sort_unstable();
        let repair = if available.is_empty() {
            format!(
                "Add a '{name}' definition under \"profiles\" in '{}'.",
                approved_file.display_origin
            )
        } else {
            let preview: Vec<&str> = available.into_iter().take(8).collect();
            format!(
                "Use one of the profiles defined in '{}' ({}) or define '{name}' there.",
                approved_file.display_origin,
                preview.join(", ")
            )
        };
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::UnknownProfile,
            format!(
                "Named context profile '{name}' was not found in approved source '{}'.",
                approved_file.display_origin
            ),
            repair,
        ));
    }

    let mut visiting = Vec::new();
    let mut chain = Vec::new();
    let resolved_entry = resolve_profile_entry(
        name,
        profiles_map,
        &approved_file.display_origin,
        &mut visiting,
        &mut chain,
    )?;

    enforce_budget_ceiling(name, &resolved_entry, budget_ceiling)?;

    let base_profile = resolved_entry
        .base_profile
        .unwrap_or(match resolved_entry.objective {
            ContextProfileObjective::FacilityLocation => ContextProfileName::Submodular,
            ContextProfileObjective::MmrRedundancy => ContextProfileName::Balanced,
        });
    let origin = ContextProfileOrigin {
        kind: ContextProfileOriginKind::ApprovedFile,
        source: Some(approved_file.display_origin),
        reference_version: Some(CONTEXT_PROFILE_REF_SCHEMA_V1.to_owned()),
        source_schema: Some(CONTEXT_PROFILE_SET_SCHEMA_V1.to_owned()),
        inheritance_chain: chain,
    };
    let policy_digest = compute_context_profile_policy_digest(
        name,
        &origin,
        resolved_entry.objective,
        resolved_entry.section_mix,
        resolved_entry.hits_boost_weights,
        resolved_entry.default_candidate_pool,
        resolved_entry.max_tokens_cap,
        resolved_entry.candidate_pool_cap,
    );

    Ok(ResolvedContextProfile {
        name: name.to_owned(),
        display_name: resolved_entry.display_name,
        base_profile,
        objective: resolved_entry.objective,
        section_mix: resolved_entry.section_mix,
        hits_boost_weights: resolved_entry.hits_boost_weights,
        default_candidate_pool: resolved_entry.default_candidate_pool,
        max_tokens_cap: resolved_entry.max_tokens_cap,
        candidate_pool_cap: resolved_entry.candidate_pool_cap,
        origin,
        policy_digest,
    })
}

struct ApprovedProfileFile {
    disk_path: PathBuf,
    display_origin: String,
}

#[derive(Clone, Debug)]
struct ResolvedProfileEntry {
    display_name: String,
    base_profile: Option<ContextProfileName>,
    objective: ContextProfileObjective,
    section_mix: ContextProfileSectionMix,
    hits_boost_weights: ContextProfileHitsBoostWeights,
    default_candidate_pool: u32,
    explicit_default_candidate_pool: Option<u32>,
    max_tokens_cap: Option<u32>,
    candidate_pool_cap: Option<u32>,
}

fn resolve_profile_entry(
    name: &str,
    profiles: &serde_json::Map<String, JsonValue>,
    display_origin: &str,
    visiting: &mut Vec<String>,
    chain: &mut Vec<String>,
) -> Result<ResolvedProfileEntry, NamedContextProfileError> {
    if let Some(cycle_start) = visiting.iter().position(|entry| entry == name) {
        let mut cycle_path: Vec<&str> =
            visiting[cycle_start..].iter().map(String::as_str).collect();
        cycle_path.push(name);
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::ProfileCycle,
            format!(
                "Circular context profile reference detected in '{display_origin}': {}.",
                cycle_path.join(" -> ")
            ),
            "Break the extends cycle so each named profile inherits acyclically from a base profile.",
        ));
    }

    if visiting.len() >= NAMED_CONTEXT_PROFILE_MAX_INHERITANCE_DEPTH {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::ProfileCycle,
            format!(
                "Context profile inheritance depth exceeds maximum of {NAMED_CONTEXT_PROFILE_MAX_INHERITANCE_DEPTH} while resolving '{name}' in '{display_origin}'."
            ),
            "Flatten the profile extends hierarchy to at most 8 levels.",
        ));
    }

    let raw_entry = profiles.get(name).ok_or_else(|| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::UnknownProfile,
            format!("Referenced context profile '{name}' does not exist in '{display_origin}'."),
            "Ensure every extends target names a built-in profile or a profile in the same approved source.",
        )
    })?;

    let entry_obj = raw_entry.as_object().ok_or_else(|| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{name}' in '{display_origin}' must be a JSON object."),
            "Define each profile entry as a JSON object with objective and sectionMix (or extends).",
        )
    })?;

    for key in entry_obj.keys() {
        if !ALLOWED_PROFILE_KEYS.contains(&key.as_str()) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Unknown field '{key}' in named context profile '{name}'."),
                "Remove unsupported fields from the context profile definition.",
            ));
        }
    }

    if let Some(schema_val) = entry_obj.get("schema") {
        let Some(schema_str) = schema_val.as_str().map(str::trim) else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}'.schema must be a string."),
                format!("Set \"schema\": \"{CONTEXT_PROFILE_SCHEMA_V1}\" or omit it."),
            ));
        };
        if schema_str != CONTEXT_PROFILE_SCHEMA_V1 {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::UnknownVersion,
                format!("Unsupported schema '{schema_str}' on named context profile '{name}'."),
                format!("Use \"{CONTEXT_PROFILE_SCHEMA_V1}\"."),
            ));
        }
    }

    if let Some(inline_name) = entry_obj.get("name") {
        let Some(inline_name_str) = inline_name.as_str().map(str::trim) else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}'.name must be a string matching its key."),
                format!("Set \"name\": \"{name}\" or omit it."),
            ));
        };
        if inline_name_str != name {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile key '{name}' disagrees with embedded name '{inline_name_str}'."),
                format!(
                    "Make the embedded name match '{name}' or remove the redundant name field."
                ),
            ));
        }
    }

    if let Some(builtin_val) = entry_obj.get("builtin") {
        match builtin_val.as_bool() {
            Some(false) => {}
            _ => {
                return Err(NamedContextProfileError::new(
                    NamedContextProfileErrorKind::InvalidProfile,
                    format!(
                        "Named profile '{name}' in '{display_origin}' cannot set builtin=true."
                    ),
                    "Set \"builtin\": false or omit the builtin field on file-defined profiles.",
                ));
            }
        }
    }

    if let Some(desc_val) = entry_obj.get("description") {
        let Some(desc_str) = desc_val.as_str() else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}'.description must be a string."),
                "Use a short string description or omit the description field.",
            ));
        };
        if desc_str.len() > MAX_DESCRIPTION_LEN || desc_str.chars().any(char::is_control) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!(
                    "Profile '{name}'.description must be at most {MAX_DESCRIPTION_LEN} printable bytes."
                ),
                "Shorten the profile description and remove control characters.",
            ));
        }
    }

    visiting.push(name.to_owned());
    chain.push(name.to_owned());

    let parent: Option<ResolvedProfileEntry> = if let Some(extends_val) = entry_obj.get("extends") {
        let Some(parent_name) = extends_val
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}'.extends must be a non-empty profile name string."),
                "Set extends to a built-in profile name or another profile key in the same approved source.",
            ));
        };
        if parent_name.contains('/') || parent_name.contains('\\') || parent_name.contains("..") {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceUnapproved,
                format!(
                    "Profile '{name}'.extends '{parent_name}' cannot reference an external path; cross-file discovery is forbidden."
                ),
                "Reference a built-in profile name or a sibling profile key in the same approved file.",
            ));
        }
        if profiles.contains_key(parent_name) {
            Some(resolve_profile_entry(
                parent_name,
                profiles,
                display_origin,
                visiting,
                chain,
            )?)
        } else if let Some(builtin_parent) = parse_builtin_profile_with_aliases(parent_name) {
            chain.push(builtin_parent.as_str().to_owned());
            let spec = ContextProfile::builtin(builtin_parent);
            Some(ResolvedProfileEntry {
                display_name: spec.display_name.to_owned(),
                base_profile: Some(builtin_parent),
                objective: spec.objective,
                section_mix: spec.section_mix,
                hits_boost_weights: builtin_parent.hits_boost_weights(),
                default_candidate_pool: spec.default_candidate_pool,
                explicit_default_candidate_pool: None,
                max_tokens_cap: None,
                candidate_pool_cap: None,
            })
        } else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::UnknownProfile,
                format!(
                    "Profile '{name}' extends unknown profile '{parent_name}' (not defined in '{display_origin}' or built-in profiles)."
                ),
                "Point extends to an existing profile in the same approved source or a built-in profile (compact, balanced, grounding, orientation, thorough, submodular).",
            ));
        }
    } else {
        None
    };

    visiting.pop();

    let display_name = if let Some(display_val) = entry_obj.get("displayName") {
        let Some(display_str) = display_val
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}'.displayName must be a non-empty string."),
                "Provide a non-empty displayName or omit it.",
            ));
        };
        if display_str.len() > MAX_DISPLAY_NAME_LEN || display_str.chars().any(char::is_control) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!(
                    "Profile '{name}'.displayName must be at most {MAX_DISPLAY_NAME_LEN} printable bytes."
                ),
                "Use a concise printable displayName.",
            ));
        }
        display_str.to_owned()
    } else {
        name.to_owned()
    };

    let objective = if let Some(obj_val) = entry_obj.get("objective") {
        let Some(obj_str) = obj_val.as_str() else {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}'.objective must be a string."),
                "Set objective to 'mmr_redundancy' or 'facility_location'.",
            ));
        };
        ContextProfileObjective::parse(obj_str).ok_or_else(|| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Profile '{name}' specifies unsupported objective '{obj_str}'."),
                "Use 'mmr_redundancy' or 'facility_location'.",
            )
        })?
    } else if let Some(parent) = &parent {
        parent.objective
    } else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{name}' is missing required field 'objective'."),
            "Specify 'objective' ('mmr_redundancy' or 'facility_location') or inherit it via 'extends'.",
        ));
    };

    let section_mix = if let Some(mix_val) = entry_obj.get("sectionMix") {
        parse_section_mix(name, mix_val)?
    } else if let Some(parent) = &parent {
        parent.section_mix
    } else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{name}' is missing required field 'sectionMix'."),
            "Specify 'sectionMix' totaling 10000 basis points or inherit it via 'extends'.",
        ));
    };

    let hits_boost_weights = if let Some(hits_val) = entry_obj.get("hitsBoostWeights") {
        parse_hits_boost_weights(name, hits_val)?
    } else if let Some(parent) = &parent {
        parent.hits_boost_weights
    } else {
        ContextProfileHitsBoostWeights::NONE
    };

    let own_default_pool = parse_optional_positive_u32(
        entry_obj,
        "defaultCandidatePool",
        name,
        "Set defaultCandidatePool to a positive integer that does not exceed the caller's candidate pool ceiling.",
    )?;
    if let (Some(child_pool), Some(parent_entry)) = (own_default_pool, &parent)
        && child_pool > parent_entry.default_candidate_pool
    {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::BudgetIncrease,
            format!(
                "Named context profile '{name}' attempts to increase defaultCandidatePool from {} (inherited) to {child_pool}.",
                parent_entry.default_candidate_pool
            ),
            "Keep child defaultCandidatePool at or below its inherited parent profile.",
        ));
    }
    let default_candidate_pool = own_default_pool
        .or_else(|| parent.as_ref().map(|entry| entry.default_candidate_pool))
        .unwrap_or(DEFAULT_BUILTIN_CANDIDATE_POOL);
    let explicit_default_candidate_pool = own_default_pool.or_else(|| {
        parent
            .as_ref()
            .and_then(|entry| entry.explicit_default_candidate_pool)
    });

    let own_max_tokens = parse_optional_positive_u32(
        entry_obj,
        "maxTokens",
        name,
        "Set maxTokens to a positive integer at or below the caller's token budget ceiling.",
    )?;
    let max_tokens_cap = match (
        own_max_tokens,
        parent.as_ref().and_then(|entry| entry.max_tokens_cap),
    ) {
        (Some(child), Some(parent_cap)) if child > parent_cap => {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::BudgetIncrease,
                format!(
                    "Named context profile '{name}' attempts to increase maxTokens from {parent_cap} (inherited) to {child}."
                ),
                "A named profile may only keep or tighten an inherited maxTokens cap.",
            ));
        }
        (Some(child), _) => Some(child),
        (None, parent_cap) => parent_cap,
    };

    let own_pool_cap_a = parse_optional_positive_u32(
        entry_obj,
        "candidatePool",
        name,
        "Set candidatePool to a positive integer at or below the caller's candidate pool ceiling.",
    )?;
    let own_pool_cap_b = parse_optional_positive_u32(
        entry_obj,
        "maxCandidatePool",
        name,
        "Set maxCandidatePool to a positive integer at or below the caller's candidate pool ceiling.",
    )?;
    let own_pool_cap = match (own_pool_cap_a, own_pool_cap_b) {
        (Some(a), Some(b)) if a != b => {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!(
                    "Profile '{name}' sets conflicting candidatePool ({a}) and maxCandidatePool ({b})."
                ),
                "Specify only one candidate pool cap field on the profile.",
            ));
        }
        (Some(a), _) => Some(a),
        (None, b) => b,
    };
    let candidate_pool_cap = match (
        own_pool_cap,
        parent.as_ref().and_then(|entry| entry.candidate_pool_cap),
    ) {
        (Some(child), Some(parent_cap)) if child > parent_cap => {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::BudgetIncrease,
                format!(
                    "Named context profile '{name}' attempts to increase candidatePool from {parent_cap} (inherited) to {child}."
                ),
                "A named profile may only keep or tighten an inherited candidatePool cap.",
            ));
        }
        (Some(child), _) => Some(child),
        (None, parent_cap) => parent_cap,
    };

    let base_profile = parent.and_then(|entry| entry.base_profile);

    Ok(ResolvedProfileEntry {
        display_name,
        base_profile,
        objective,
        section_mix,
        hits_boost_weights,
        default_candidate_pool,
        explicit_default_candidate_pool,
        max_tokens_cap,
        candidate_pool_cap,
    })
}

fn enforce_budget_ceiling(
    name: &str,
    entry: &ResolvedProfileEntry,
    ceiling: ContextProfileBudgetCeiling,
) -> Result<(), NamedContextProfileError> {
    if let Some(requested_tokens) = entry.max_tokens_cap
        && requested_tokens > ceiling.max_tokens
    {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::BudgetIncrease,
            format!(
                "Named context profile '{name}' requests maxTokens={requested_tokens}, which exceeds the allowed token budget ceiling of {}.",
                ceiling.max_tokens
            ),
            format!(
                "Reduce maxTokens in profile '{name}' to at most {} or raise the caller/workspace token budget.",
                ceiling.max_tokens
            ),
        ));
    }

    if let Some(requested_pool) = entry.candidate_pool_cap
        && requested_pool > ceiling.candidate_pool
    {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::BudgetIncrease,
            format!(
                "Named context profile '{name}' requests candidatePool={requested_pool}, which exceeds the allowed candidate pool ceiling of {}.",
                ceiling.candidate_pool
            ),
            format!(
                "Reduce candidatePool in profile '{name}' to at most {} or raise the caller/workspace candidate pool budget.",
                ceiling.candidate_pool
            ),
        ));
    }

    if let Some(declared_default_pool) = entry.explicit_default_candidate_pool
        && declared_default_pool > ceiling.candidate_pool
    {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::BudgetIncrease,
            format!(
                "Named context profile '{name}' declares defaultCandidatePool={declared_default_pool}, which exceeds the allowed candidate pool ceiling of {}.",
                ceiling.candidate_pool
            ),
            format!(
                "Set defaultCandidatePool in profile '{name}' to at most {} or omit it to inherit the caller's pool limit.",
                ceiling.candidate_pool
            ),
        ));
    }

    Ok(())
}

fn parse_builtin_profile_with_aliases(value: &str) -> Option<ContextProfileName> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("wide") {
        return Some(ContextProfileName::Thorough);
    }
    ContextProfileName::parse(trimmed)
}

fn parse_section_mix(
    profile_name: &str,
    value: &JsonValue,
) -> Result<ContextProfileSectionMix, NamedContextProfileError> {
    let Some(obj) = value.as_object() else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.sectionMix must be a JSON object."),
            "Provide proceduralRulesBps, decisionsBps, failuresBps, evidenceBps, and artifactsBps totaling 10000.",
        ));
    };

    for key in obj.keys() {
        if !ALLOWED_SECTION_MIX_KEYS.contains(&key.as_str()) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Unknown field '{key}' in profile '{profile_name}'.sectionMix."),
                "Use only proceduralRulesBps, decisionsBps, failuresBps, evidenceBps, and artifactsBps.",
            ));
        }
    }

    let procedural_rules_bps = parse_bps_field(obj, "proceduralRulesBps", profile_name)?;
    let decisions_bps = parse_bps_field(obj, "decisionsBps", profile_name)?;
    let failures_bps = parse_bps_field(obj, "failuresBps", profile_name)?;
    let evidence_bps = parse_bps_field(obj, "evidenceBps", profile_name)?;
    let artifacts_bps = parse_bps_field(obj, "artifactsBps", profile_name)?;

    let mix = ContextProfileSectionMix::new(
        procedural_rules_bps,
        decisions_bps,
        failures_bps,
        evidence_bps,
        artifacts_bps,
    );
    if !mix.is_normalized() {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!(
                "Profile '{profile_name}'.sectionMix totals {} basis points, expected 10000.",
                mix.total_bps()
            ),
            "Adjust the five section basis-point weights so they sum to exactly 10000.",
        ));
    }

    if let Some(total_val) = obj.get("totalBps")
        && total_val.as_u64() != Some(10_000)
    {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.sectionMix.totalBps must equal 10000 when present."),
            "Set totalBps to 10000 or omit it.",
        ));
    }

    Ok(mix)
}

fn parse_bps_field(
    obj: &serde_json::Map<String, JsonValue>,
    field: &str,
    profile_name: &str,
) -> Result<u16, NamedContextProfileError> {
    let Some(val) = obj.get(field) else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.sectionMix.{field} is required."),
            format!("Provide integer basis points 0..=10000 for {field}."),
        ));
    };
    let Some(raw) = val.as_u64() else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.sectionMix.{field} must be a non-negative integer."),
            format!("Provide an integer in 0..=10000 for {field}."),
        ));
    };
    if raw > 10_000 {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!(
                "Profile '{profile_name}'.sectionMix.{field} value {raw} exceeds 10000 basis points."
            ),
            format!("Provide an integer in 0..=10000 for {field}."),
        ));
    }
    Ok(raw as u16)
}

fn parse_hits_boost_weights(
    profile_name: &str,
    value: &JsonValue,
) -> Result<ContextProfileHitsBoostWeights, NamedContextProfileError> {
    let Some(obj) = value.as_object() else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.hitsBoostWeights must be a JSON object."),
            "Use {\"authority\": 0.5, \"hub\": 0.0} with finite weights in 0.0..=1.0 summing to <= 1.0.",
        ));
    };

    for key in obj.keys() {
        if !ALLOWED_HITS_KEYS.contains(&key.as_str()) {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::InvalidProfile,
                format!("Unknown field '{key}' in profile '{profile_name}'.hitsBoostWeights."),
                "Use only 'authority' and 'hub' in hitsBoostWeights.",
            ));
        }
    }

    let authority = parse_unit_weight_field(obj, "authority", profile_name)?;
    let hub = parse_unit_weight_field(obj, "hub", profile_name)?;
    if f64::from(authority) + f64::from(hub) > 1.0 + 1e-6 {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!(
                "Profile '{profile_name}'.hitsBoostWeights authority ({authority}) + hub ({hub}) exceeds 1.0."
            ),
            "Keep authority + hub <= 1.0 so HITS blending stays within [0.0, 1.0].",
        ));
    }

    Ok(ContextProfileHitsBoostWeights { authority, hub })
}

fn parse_unit_weight_field(
    obj: &serde_json::Map<String, JsonValue>,
    field: &str,
    profile_name: &str,
) -> Result<f32, NamedContextProfileError> {
    let Some(val) = obj.get(field) else {
        return Ok(0.0);
    };
    let Some(raw) = val.as_f64() else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.hitsBoostWeights.{field} must be a number."),
            format!("Set {field} to a finite number in 0.0..=1.0."),
        ));
    };
    if !raw.is_finite() || !(0.0..=1.0).contains(&raw) {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!(
                "Profile '{profile_name}'.hitsBoostWeights.{field} value {raw} is outside 0.0..=1.0."
            ),
            format!("Set {field} to a finite number in 0.0..=1.0."),
        ));
    }
    Ok(raw as f32)
}

fn parse_optional_positive_u32(
    obj: &serde_json::Map<String, JsonValue>,
    field: &str,
    profile_name: &str,
    repair: &str,
) -> Result<Option<u32>, NamedContextProfileError> {
    let Some(val) = obj.get(field) else {
        return Ok(None);
    };
    let Some(raw) = val.as_u64() else {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("Profile '{profile_name}'.{field} must be a positive integer."),
            repair,
        ));
    };
    if raw == 0 || raw > u64::from(u32::MAX) {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!(
                "Profile '{profile_name}'.{field} must be between 1 and {}.",
                u32::MAX
            ),
            repair,
        ));
    }
    Ok(Some(raw as u32))
}

fn validate_named_profile_identifier(
    name: &str,
    field: &str,
) -> Result<(), NamedContextProfileError> {
    if name.is_empty() || name.len() > NAMED_CONTEXT_PROFILE_NAME_MAX_LEN {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("{field} must be 1..={NAMED_CONTEXT_PROFILE_NAME_MAX_LEN} characters long."),
            "Use a lowercase identifier like 'workspace_grounding' or 'team-compact'.",
        ));
    }
    if name == "custom" {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!("{field} cannot be the reserved selector token 'custom'."),
            "Use a concrete named profile identifier defined in the approved source.",
        ));
    }
    let bytes = name.as_bytes();
    let starts_alnum = bytes
        .first()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_chars = bytes.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-' | b'.')
    });
    if !starts_alnum || !valid_chars {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::InvalidProfile,
            format!(
                "{field} '{name}' contains invalid characters; expected lowercase ASCII [a-z0-9][a-z0-9._-]*."
            ),
            "Rename the profile using lowercase ASCII letters, digits, '.', '_', or '-'.",
        ));
    }
    Ok(())
}

fn validate_raw_source_token(source: &str, field: &str) -> Result<(), NamedContextProfileError> {
    if source.is_empty() || source.chars().any(char::is_control) {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceUnapproved,
            format!("{field} must be a non-empty path without control characters."),
            "Provide a direct regular file path under '.ee/' or match --profile-source.",
        ));
    }
    let path = Path::new(source);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceUnapproved,
            format!("{field} '{source}' contains parent directory traversal ('..')."),
            "Use a direct path without '..' components.",
        ));
    }
    Ok(())
}

fn resolve_approved_profile_source(
    workspace_root: &Path,
    source_token: &str,
    caller_approved_source: Option<&Path>,
) -> Result<ApprovedProfileFile, NamedContextProfileError> {
    let requested = Path::new(source_token);

    if let Some(approved) = caller_approved_source {
        if approved.as_os_str().is_empty()
            || approved
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceUnapproved,
                format!(
                    "Caller-approved profile source '{}' is unsafe.",
                    approved.display()
                ),
                "Pass a direct regular file path without '..' components to --profile-source.",
            ));
        }

        let approved_abs = lexical_absolute(workspace_root, approved);
        let requested_abs = lexical_absolute(workspace_root, requested);
        let same_path = requested_abs == approved_abs
            || (!requested.is_absolute()
                && !approved.is_absolute()
                && normalized_relative_display(requested) == normalized_relative_display(approved));
        if !same_path {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceUnapproved,
                format!(
                    "Named profile source '{source_token}' does not match caller-approved profile source '{}'; discovery outside the approved source is forbidden.",
                    approved.display()
                ),
                "Set output.profileRef.source to the exact caller-approved --profile-source file.",
            ));
        }

        validate_regular_non_symlink_leaf(&approved_abs, source_token)?;
        return Ok(ApprovedProfileFile {
            disk_path: approved_abs,
            display_origin: source_token.to_owned(),
        });
    }

    // Default bounded workspace source: ONLY direct relative paths under `.ee/`.
    if requested.is_absolute() {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceUnapproved,
            format!(
                "Named profile source '{source_token}' is an absolute path outside the workspace '.ee/' boundary."
            ),
            "Use a workspace-relative path under '.ee/' (for example '.ee/context-profiles.json') or pass --profile-source to explicitly approve an external file.",
        ));
    }

    let mut clean_components: Vec<String> = Vec::new();
    for component in requested.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(part) => {
                let Some(text) = part.to_str() else {
                    return Err(NamedContextProfileError::new(
                        NamedContextProfileErrorKind::SourceUnapproved,
                        format!("Named profile source '{source_token}' is not valid UTF-8."),
                        "Use a UTF-8 relative path under '.ee/'.",
                    ));
                };
                clean_components.push(text.to_owned());
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(NamedContextProfileError::new(
                    NamedContextProfileErrorKind::SourceUnapproved,
                    format!(
                        "Named profile source '{source_token}' escapes the workspace '.ee/' boundary."
                    ),
                    "Use a direct relative path under '.ee/' without '..' or root prefixes.",
                ));
            }
        }
    }

    if clean_components.len() < 2 || clean_components[0] != ".ee" {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceUnapproved,
            format!(
                "Named profile source '{source_token}' is outside the approved workspace '.ee/' directory; implicit discovery outside '.ee/' is forbidden."
            ),
            "Place the profile set under '.ee/' (for example '.ee/context-profiles.json') or approve a specific path via --profile-source.",
        ));
    }

    // Walk every component inside workspace_root without following any symlink.
    let mut cursor = workspace_root.to_path_buf();
    for (idx, part) in clean_components.iter().enumerate() {
        cursor.push(part);
        let meta = fs::symlink_metadata(&cursor).map_err(|error| {
            NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceNotFound,
                format!(
                    "Named context profile source '{}' not found ({error}).",
                    clean_components.join("/")
                ),
                format!(
                    "Create '{}' with schema \"{CONTEXT_PROFILE_SET_SCHEMA_V1}\" or point output.profileRef.source to an existing approved file.",
                    clean_components.join("/")
                ),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceUnapproved,
                format!(
                    "Named context profile source '{}' traverses symlink '{}', which is refused.",
                    clean_components.join("/"),
                    part
                ),
                "Use a direct regular file inside '.ee/' without symlinks.",
            ));
        }
        let is_last = idx + 1 == clean_components.len();
        if is_last {
            if !meta.is_file() {
                return Err(NamedContextProfileError::new(
                    NamedContextProfileErrorKind::MalformedSource,
                    format!(
                        "Named context profile source '{}' is not a regular file.",
                        clean_components.join("/")
                    ),
                    "Point output.profileRef.source to a regular JSON file.",
                ));
            }
            if meta.len() > NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES {
                return Err(NamedContextProfileError::new(
                    NamedContextProfileErrorKind::MalformedSource,
                    format!(
                        "Named context profile source '{}' is {} bytes, exceeding the {} byte limit.",
                        clean_components.join("/"),
                        meta.len(),
                        NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES
                    ),
                    "Keep the context profile set file within 64 KiB.",
                ));
            }
        } else if !meta.is_dir() {
            return Err(NamedContextProfileError::new(
                NamedContextProfileErrorKind::SourceNotFound,
                format!(
                    "Named context profile source directory component '{}' is not a directory.",
                    part
                ),
                "Store named profiles inside a regular '.ee/' directory.",
            ));
        }
    }

    Ok(ApprovedProfileFile {
        disk_path: cursor,
        display_origin: clean_components.join("/"),
    })
}

fn validate_regular_non_symlink_leaf(
    disk_path: &Path,
    display_origin: &str,
) -> Result<(), NamedContextProfileError> {
    let meta = fs::symlink_metadata(disk_path).map_err(|error| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceNotFound,
            format!("Approved context profile source '{display_origin}' not found ({error})."),
            "Verify the --profile-source / output.profileRef.source file exists before retrying.",
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceUnapproved,
            format!(
                "Approved context profile source '{display_origin}' is a symlink and is refused."
            ),
            "Pass a canonical regular file path without symlinks.",
        ));
    }
    if !meta.is_file() {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!("Approved context profile source '{display_origin}' is not a regular file."),
            "Pass a regular JSON file as the profile source.",
        ));
    }
    if meta.len() > NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Approved context profile source '{display_origin}' is {} bytes, exceeding the {} byte limit.",
                meta.len(),
                NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES
            ),
            "Keep the context profile set file within 64 KiB.",
        ));
    }
    Ok(())
}

fn read_bounded_profile_file(path: &Path) -> Result<Vec<u8>, NamedContextProfileError> {
    let file = fs::File::open(path).map_err(|error| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::SourceNotFound,
            format!(
                "Failed to open named context profile source '{}': {error}",
                path.display()
            ),
            "Check file existence and permissions and retry.",
        )
    })?;
    let mut limited = file.take(NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES + 1);
    let mut bytes = Vec::new();
    limited.read_to_end(&mut bytes).map_err(|error| {
        NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Failed to read named context profile source '{}': {error}",
                path.display()
            ),
            "Ensure the profile file is readable UTF-8 JSON.",
        )
    })?;
    if bytes.len() as u64 > NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES {
        return Err(NamedContextProfileError::new(
            NamedContextProfileErrorKind::MalformedSource,
            format!(
                "Named context profile source exceeds the {NAMED_CONTEXT_PROFILE_FILE_MAX_BYTES} byte limit."
            ),
            "Keep the context profile set file within 64 KiB.",
        ));
    }
    Ok(bytes)
}

fn lexical_absolute(workspace_root: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        workspace_root.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        if !matches!(component, Component::CurDir) {
            normalized.push(component.as_os_str());
        }
    }
    normalized
}

fn normalized_relative_display(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        if !matches!(component, Component::CurDir) {
            normalized.push(component.as_os_str());
        }
    }
    normalized
}

#[allow(clippy::too_many_arguments)]
fn compute_context_profile_policy_digest(
    name: &str,
    origin: &ContextProfileOrigin,
    objective: ContextProfileObjective,
    section_mix: ContextProfileSectionMix,
    hits_boost_weights: ContextProfileHitsBoostWeights,
    default_candidate_pool: u32,
    max_tokens_cap: Option<u32>,
    candidate_pool_cap: Option<u32>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(
        &mut hasher,
        "schema",
        CONTEXT_PROFILE_POLICY_DIGEST_SCHEMA_V1.as_bytes(),
    );
    hash_labeled_bytes(&mut hasher, "name", name.as_bytes());
    hash_labeled_bytes(&mut hasher, "origin.kind", origin.kind.as_str().as_bytes());
    hash_labeled_optional_bytes(
        &mut hasher,
        "origin.source",
        origin.source.as_deref().map(str::as_bytes),
    );
    hash_labeled_bytes(&mut hasher, "objective", objective.as_str().as_bytes());
    hash_labeled_u64(
        &mut hasher,
        "section_mix.procedural_rules_bps",
        u64::from(section_mix.procedural_rules_bps),
    );
    hash_labeled_u64(
        &mut hasher,
        "section_mix.decisions_bps",
        u64::from(section_mix.decisions_bps),
    );
    hash_labeled_u64(
        &mut hasher,
        "section_mix.failures_bps",
        u64::from(section_mix.failures_bps),
    );
    hash_labeled_u64(
        &mut hasher,
        "section_mix.evidence_bps",
        u64::from(section_mix.evidence_bps),
    );
    hash_labeled_u64(
        &mut hasher,
        "section_mix.artifacts_bps",
        u64::from(section_mix.artifacts_bps),
    );
    hash_labeled_u64(
        &mut hasher,
        "hits.authority_bits",
        u64::from(canonical_f32_bits(hits_boost_weights.authority)),
    );
    hash_labeled_u64(
        &mut hasher,
        "hits.hub_bits",
        u64::from(canonical_f32_bits(hits_boost_weights.hub)),
    );
    hash_labeled_u64(
        &mut hasher,
        "default_candidate_pool",
        u64::from(default_candidate_pool),
    );
    hash_labeled_optional_u64(&mut hasher, "max_tokens_cap", max_tokens_cap.map(u64::from));
    hash_labeled_optional_u64(
        &mut hasher,
        "candidate_pool_cap",
        candidate_pool_cap.map(u64::from),
    );
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn canonical_f32_bits(value: f32) -> u32 {
    if value == 0.0 {
        0.0_f32.to_bits()
    } else {
        value.to_bits()
    }
}

fn hash_labeled_bytes(hasher: &mut blake3::Hasher, label: &str, value: &[u8]) {
    hasher.update(&(label.len() as u64).to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

fn hash_labeled_u64(hasher: &mut blake3::Hasher, label: &str, value: u64) {
    hash_labeled_bytes(hasher, label, &value.to_le_bytes());
}

fn hash_labeled_optional_u64(hasher: &mut blake3::Hasher, label: &str, value: Option<u64>) {
    match value {
        Some(v) => {
            hash_labeled_bytes(hasher, label, &[1]);
            hash_labeled_u64(hasher, &format!("{label}.value"), v);
        }
        None => {
            hash_labeled_bytes(hasher, label, &[0]);
        }
    }
}

fn hash_labeled_optional_bytes(hasher: &mut blake3::Hasher, label: &str, value: Option<&[u8]>) {
    match value {
        Some(bytes) => {
            hash_labeled_bytes(hasher, label, &[1]);
            hash_labeled_bytes(hasher, &format!("{label}.value"), bytes);
        }
        None => {
            hash_labeled_bytes(hasher, label, &[0]);
        }
    }
}

/// Deterministic helper listing distinct keys validated across all supported built-ins.
#[must_use]
pub fn builtin_profile_alias_names() -> BTreeSet<&'static str> {
    let mut set = BTreeSet::new();
    for profile in ContextProfileName::all() {
        set.insert(profile.as_str());
    }
    set.insert("wide");
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), String>;

    fn write_profile_set(path: &Path, body: &str) -> TestResult {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(path, body).map_err(|error| error.to_string())
    }

    fn default_ceiling() -> ContextProfileBudgetCeiling {
        ContextProfileBudgetCeiling {
            max_tokens: 4_000,
            candidate_pool: 64,
        }
    }

    #[test]
    fn resolves_named_equivalents_of_builtins_and_extends_chains() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ws = temp.path();
        write_profile_set(
            &ws.join(".ee/context-profiles.json"),
            r#"{
              "schema": "ee.context.profile_set.v1",
              "profiles": {
                "named_grounding": {
                  "schema": "ee.context.profile.v1",
                  "displayName": "Named Grounding",
                  "objective": "mmr_redundancy",
                  "sectionMix": {
                    "proceduralRulesBps": 3000,
                    "decisionsBps": 2000,
                    "failuresBps": 2000,
                    "evidenceBps": 2000,
                    "artifactsBps": 1000
                  },
                  "hitsBoostWeights": {
                    "authority": 0.5,
                    "hub": 0.0
                  },
                  "defaultCandidatePool": 64
                },
                "child_grounding": {
                  "extends": "named_grounding",
                  "maxTokens": 2000
                },
                "wide_alias_child": {
                  "extends": "wide"
                }
              }
            }"#,
        )?;

        let input = NamedContextProfileInput::new(
            NamedContextProfileRef::v1("named_grounding", ".ee/context-profiles.json"),
            None,
        );
        let resolved = resolve_named_context_profile(ws, &input, default_ceiling())
            .map_err(|error| error.to_string())?;
        let builtin = ContextProfile::builtin(ContextProfileName::Grounding);
        assert_eq!(resolved.name, "named_grounding");
        assert_eq!(resolved.objective, builtin.objective);
        assert_eq!(resolved.section_mix, builtin.section_mix);
        assert_eq!(
            resolved.hits_boost_weights,
            ContextProfileName::Grounding.hits_boost_weights()
        );
        assert_eq!(resolved.origin.kind, ContextProfileOriginKind::ApprovedFile);
        assert_eq!(
            resolved.origin.source.as_deref(),
            Some(".ee/context-profiles.json")
        );
        assert!(resolved.policy_digest.starts_with("blake3:"));

        let child_input = NamedContextProfileInput::new(
            NamedContextProfileRef::v1("child_grounding", ".ee/context-profiles.json"),
            None,
        );
        let child = resolve_named_context_profile(ws, &child_input, default_ceiling())
            .map_err(|error| error.to_string())?;
        assert_eq!(child.max_tokens_cap, Some(2_000));
        assert_eq!(
            child.origin.inheritance_chain,
            vec!["child_grounding", "named_grounding"]
        );
        assert_ne!(child.policy_digest, resolved.policy_digest);

        let wide_child = resolve_named_context_profile(
            ws,
            &NamedContextProfileInput::new(
                NamedContextProfileRef::v1("wide_alias_child", ".ee/context-profiles.json"),
                None,
            ),
            default_ceiling(),
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            wide_child.section_mix,
            ContextProfile::builtin(ContextProfileName::Thorough).section_mix
        );
        assert_eq!(wide_child.base_profile, ContextProfileName::Thorough);
        Ok(())
    }

    #[test]
    fn refuses_unknown_names_missing_files_cycles_invalid_values_and_budget_increases() -> TestResult
    {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ws = temp.path();

        // Missing file
        let missing = resolve_named_context_profile(
            ws,
            &NamedContextProfileInput::new(
                NamedContextProfileRef::v1("missing_one", ".ee/context-profiles.json"),
                None,
            ),
            default_ceiling(),
        );
        assert_eq!(
            missing.err().map(|error| error.kind),
            Some(NamedContextProfileErrorKind::SourceNotFound)
        );

        write_profile_set(
            &ws.join(".ee/context-profiles.json"),
            r#"{
              "schema": "ee.context.profile_set.v1",
              "profiles": {
                "cycle_a": { "extends": "cycle_b" },
                "cycle_b": { "extends": "cycle_a" },
                "self_cycle": { "extends": "self_cycle" },
                "bad_mix": {
                  "objective": "mmr_redundancy",
                  "sectionMix": {
                    "proceduralRulesBps": 5000,
                    "decisionsBps": 1000,
                    "failuresBps": 1000,
                    "evidenceBps": 1000,
                    "artifactsBps": 1000
                  }
                },
                "bad_objective": {
                  "objective": "invented_objective",
                  "sectionMix": {
                    "proceduralRulesBps": 2000,
                    "decisionsBps": 2000,
                    "failuresBps": 2000,
                    "evidenceBps": 2000,
                    "artifactsBps": 2000
                  }
                },
                "bad_hits": {
                  "extends": "balanced",
                  "hitsBoostWeights": { "authority": 0.7, "hub": 0.6 }
                },
                "over_tokens": {
                  "extends": "balanced",
                  "maxTokens": 8000
                },
                "over_pool": {
                  "extends": "balanced",
                  "candidatePool": 128
                },
                "over_default_pool": {
                  "extends": "balanced",
                  "defaultCandidatePool": 128
                },
                "parent_tight": {
                  "extends": "balanced",
                  "maxTokens": 1500
                },
                "child_widens_parent": {
                  "extends": "parent_tight",
                  "maxTokens": 2500
                },
                "claims_builtin": {
                  "extends": "balanced",
                  "builtin": true
                }
              }
            }"#,
        )?;

        for (profile_name, expected_kind) in [
            (
                "unknown_profile",
                NamedContextProfileErrorKind::UnknownProfile,
            ),
            // Must never silently fall back to built-in when absent from approved source
            ("balanced", NamedContextProfileErrorKind::UnknownProfile),
            ("cycle_a", NamedContextProfileErrorKind::ProfileCycle),
            ("self_cycle", NamedContextProfileErrorKind::ProfileCycle),
            ("bad_mix", NamedContextProfileErrorKind::InvalidProfile),
            (
                "bad_objective",
                NamedContextProfileErrorKind::InvalidProfile,
            ),
            ("bad_hits", NamedContextProfileErrorKind::InvalidProfile),
            ("over_tokens", NamedContextProfileErrorKind::BudgetIncrease),
            ("over_pool", NamedContextProfileErrorKind::BudgetIncrease),
            (
                "over_default_pool",
                NamedContextProfileErrorKind::BudgetIncrease,
            ),
            (
                "child_widens_parent",
                NamedContextProfileErrorKind::BudgetIncrease,
            ),
            (
                "claims_builtin",
                NamedContextProfileErrorKind::InvalidProfile,
            ),
        ] {
            let err = resolve_named_context_profile(
                ws,
                &NamedContextProfileInput::new(
                    NamedContextProfileRef::v1(profile_name, ".ee/context-profiles.json"),
                    None,
                ),
                default_ceiling(),
            )
            .expect_err(&format!("{profile_name} must fail closed"));
            assert_eq!(
                err.kind, expected_kind,
                "unexpected kind for {profile_name}: {err}"
            );
            assert!(!err.repair.is_empty(), "{profile_name} must provide repair");
        }
        Ok(())
    }

    #[test]
    fn prevents_implicit_discovery_outside_approved_source() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ws = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&ws).map_err(|error| error.to_string())?;
        fs::create_dir_all(&outside).map_err(|error| error.to_string())?;

        let valid_body = r#"{
          "schema": "ee.context.profile_set.v1",
          "profiles": {
            "team_policy": { "extends": "balanced" }
          }
        }"#;
        write_profile_set(&ws.join("profiles.json"), valid_body)?;
        write_profile_set(&ws.join(".ee/context-profiles.json"), valid_body)?;
        write_profile_set(&outside.join("approved.json"), valid_body)?;

        // 1. Missing source in profileRef is refused (no implicit discovery)
        let missing_source = parse_named_context_profile_ref(&json!({
            "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
            "name": "team_policy"
        }))
        .expect_err("omitted source must fail");
        assert_eq!(
            missing_source.kind,
            NamedContextProfileErrorKind::SourceUnapproved
        );

        // 2. File in workspace root (outside .ee/) is refused without explicit approval
        let outside_dot_ee = resolve_named_context_profile(
            &ws,
            &NamedContextProfileInput::new(
                NamedContextProfileRef::v1("team_policy", "profiles.json"),
                None,
            ),
            default_ceiling(),
        )
        .expect_err("workspace root file outside .ee/ must be refused");
        assert_eq!(
            outside_dot_ee.kind,
            NamedContextProfileErrorKind::SourceUnapproved
        );

        // 3. Absolute external path is refused unless explicitly approved by caller
        let outside_abs = outside.join("approved.json");
        let outside_str = outside_abs
            .to_str()
            .ok_or_else(|| "utf8 outside path".to_owned())?;
        let unapproved_abs = resolve_named_context_profile(
            &ws,
            &NamedContextProfileInput::new(
                NamedContextProfileRef::v1("team_policy", outside_str),
                None,
            ),
            default_ceiling(),
        )
        .expect_err("unapproved external absolute path must be refused");
        assert_eq!(
            unapproved_abs.kind,
            NamedContextProfileErrorKind::SourceUnapproved
        );

        // 4. With explicit caller-approved source, ONLY that source is permitted
        let approved_ok = resolve_named_context_profile(
            &ws,
            &NamedContextProfileInput::new(
                NamedContextProfileRef::v1("team_policy", outside_str),
                Some(outside_abs.clone()),
            ),
            default_ceiling(),
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(approved_ok.name, "team_policy");

        let mismatched_with_approved = resolve_named_context_profile(
            &ws,
            &NamedContextProfileInput::new(
                NamedContextProfileRef::v1("team_policy", ".ee/context-profiles.json"),
                Some(outside_abs.clone()),
            ),
            default_ceiling(),
        )
        .expect_err("different source must be refused when caller pinned approved_source");
        assert_eq!(
            mismatched_with_approved.kind,
            NamedContextProfileErrorKind::SourceUnapproved
        );

        // 5. Symlink inside .ee/ pointing outside is refused
        #[cfg(unix)]
        {
            let link_path = ws.join(".ee/linked-profiles.json");
            std::os::unix::fs::symlink(&outside_abs, &link_path)
                .map_err(|error| error.to_string())?;
            let symlink_err = resolve_named_context_profile(
                &ws,
                &NamedContextProfileInput::new(
                    NamedContextProfileRef::v1("team_policy", ".ee/linked-profiles.json"),
                    None,
                ),
                default_ceiling(),
            )
            .expect_err("symlinked profile source must be refused");
            assert_eq!(
                symlink_err.kind,
                NamedContextProfileErrorKind::SourceUnapproved
            );
        }

        Ok(())
    }

    #[test]
    fn policy_digest_changes_whenever_definition_changes() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ws = temp.path();
        let path = ws.join(".ee/context-profiles.json");
        let input = NamedContextProfileInput::new(
            NamedContextProfileRef::v1("team_policy", ".ee/context-profiles.json"),
            None,
        );

        write_profile_set(
            &path,
            r#"{
              "schema": "ee.context.profile_set.v1",
              "profiles": {
                "team_policy": { "extends": "balanced" }
              }
            }"#,
        )?;
        let first = resolve_named_context_profile(ws, &input, default_ceiling())
            .map_err(|error| error.to_string())?;

        write_profile_set(
            &path,
            r#"{
              "schema": "ee.context.profile_set.v1",
              "profiles": {
                "team_policy": { "extends": "compact" }
              }
            }"#,
        )?;
        let second = resolve_named_context_profile(ws, &input, default_ceiling())
            .map_err(|error| error.to_string())?;

        assert_ne!(
            first.policy_digest, second.policy_digest,
            "changing the definition under the same name must rotate policy_digest"
        );
        Ok(())
    }
}
