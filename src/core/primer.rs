//! ADR 0065 workspace primer — a deterministic, cached, token-budgeted
//! workspace charter assembled from the highest-value durable memory.
//! bd-39tzu.2.
//!
//! Primer is KNOWLEDGE; `ee swarm brief` is coordination; `ee orient` is
//! posture. Assembly is a fixed quota mix over four sections (rules /
//! warnings / decisions / loadBearing) computed from persisted state only:
//! the load-bearing section reads persisted graph-snapshot centrality rows
//! and is honestly omitted (`primer_graph_unavailable`) when they are
//! missing — never recomputed inline (latency contract). Output is
//! byte-identical for identical `(workspace_id, db_generation, config_hash,
//! budget, format)` keys, which is also the `primer_cache` cache key. The
//! internal config key also binds the observed graph, global-lane, seal and
//! review state and the currently applicable memory identities: changes to those
//! inputs need not advance the workspace generation. Orchestration samples
//! one reference time for validity admission; pure assembly still uses only
//! stored timestamps and ids. Time passing without a validity transition
//! preserves the cache key and the assembled bytes.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::db::{DbConnection, GraphSnapshotStatus, GraphSnapshotType, MemoryLinkRelation};
use crate::output::jsonl_export::secret_pattern_match;

/// Response payload schema carried under `ee.response.v2` `data.primer`.
pub const PRIMER_SCHEMA_V1: &str = "ee.primer.v1";

/// No cache row for the key; the primer was assembled fresh (info).
pub const PRIMER_CACHE_COLD_CODE: &str = "primer_cache_cold";

/// Persisted centrality rows missing or unusable; `loadBearing` omitted and
/// the rules authority factor falls back to neutral (info).
pub const PRIMER_GRAPH_UNAVAILABLE_CODE: &str = "primer_graph_unavailable";

/// Proportional shrink hit a section floor (info).
pub const PRIMER_BUDGET_FLOOR_CODE: &str = "primer_budget_floor";

/// Default token budget when `[primer] default_tokens` is unset.
pub const PRIMER_DEFAULT_BUDGET_TOKENS: u32 = 600;

/// Fixed quota shares per ADR 0065 §1 (rules / warnings / decisions /
/// loadBearing). The floor order is the same order: earlier sections are
/// protected at the expense of later ones.
pub const PRIMER_SECTION_SHARES: [(&str, f32); 4] = [
    ("rules", 0.40),
    ("warnings", 0.25),
    ("decisions", 0.20),
    ("loadBearing", 0.15),
];

/// Bounded candidate scan per section (defensive ceiling).
pub const PRIMER_SECTION_CANDIDATE_CAP: usize = 512;

/// Single-line rendering budget per item (chars), mirroring the existing
/// preview discipline.
pub const PRIMER_LINE_MAX_CHARS: usize = 200;

/// Output format. Markdown renders a token-tight prepend block with compact
/// provenance suffixes; JSON carries the structured report.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PrimerFormat {
    Markdown,
    Json,
}

impl PrimerFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Json => "json",
        }
    }

    #[must_use]
    pub fn parse(input: &str) -> Option<Self> {
        match input {
            "markdown" => Some(Self::Markdown),
            "json" => Some(Self::Json),
            _ => None,
        }
    }
}

/// Resolved assembly settings. `config_hash` binds the cache key to the
/// config inputs that shape output (budget default, privacy posture);
/// compute it with [`primer_config_hash`].
#[derive(Clone, Debug, PartialEq)]
pub struct PrimerSettings {
    pub budget_tokens: u32,
    pub format: PrimerFormat,
    pub config_hash: String,
    /// Skip memories whose bodies trip the secret detector (workspace
    /// `[privacy]` posture). Skips are counted, never silent.
    pub redact_secrets: bool,
    /// `[privacy] primer_keyword_gate = "value_only"` (GH #55): admit a
    /// keyword-only match when the value-shaped detector finds nothing in the
    /// body. Default `false` keeps the conservative keyword gate.
    pub keyword_gate_value_only: bool,
    /// `[memory] include_global && participate` (bd-1bfwa.3 slice C); when
    /// false the primer never consults the user-global store.
    pub global_lane_enabled: bool,
}

/// One candidate memory row (joined fields the selectors need).
#[derive(Clone, Debug, PartialEq)]
pub struct PrimerCandidate {
    pub memory_id: String,
    pub level: String,
    pub kind: String,
    pub content: String,
    pub confidence: f32,
    pub utility: f32,
    /// Severity proxy for the warnings section.
    pub importance: f32,
    /// Stored timestamp used for recency ordering (never the wall clock).
    pub updated_at: String,
    pub provenance_uri: Option<String>,
    /// True when another memory supersedes this one (decisions section
    /// excludes superseded chain links).
    pub superseded: bool,
    /// True when the row came from the user-global store (bd-1bfwa.3).
    /// Global rows compete in the same sections as workspace rows; the lane
    /// is surfaced through the item's provenance `source_type`.
    pub global_lane: bool,
}

/// One persisted centrality row (from the latest valid graph snapshot).
#[derive(Clone, Debug, PartialEq)]
pub struct PrimerCentralityRow {
    pub memory_id: String,
    pub authority: f64,
    pub betweenness: f64,
}

/// One provenance pointer on a primer item.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PrimerProvenanceRef {
    pub uri: String,
    pub source_type: String,
}

/// One rendered primer item (`ee.primer.v1` `sections[].items[]`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PrimerItem {
    pub memory_id: String,
    /// Rendered single line; provenance-suffixed in markdown form.
    pub line: String,
    pub level: String,
    pub kind: String,
    pub confidence: f32,
    pub provenance: Vec<PrimerProvenanceRef>,
}

/// One primer section in fixed order.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PrimerSection {
    pub name: String,
    pub items: Vec<PrimerItem>,
}

/// Skip accounting (`meta.skipped`).
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct PrimerSkipped {
    pub redaction: u32,
    pub budget_floor: u32,
}

/// One memory withheld by the redaction gate: its id and the detector
/// keyword that matched, never the body.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PrimerRedactionSkip {
    pub memory_id: String,
    /// Secret-detector keyword that matched (for example `password`).
    pub pattern: String,
}

/// `ee.primer.v1` `meta`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct PrimerMeta {
    pub tokens_used: u32,
    pub skipped: PrimerSkipped,
    pub floors_engaged: Vec<String>,
    /// Per-memory detail behind `skipped.redaction`, in candidate order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redaction_skips: Vec<PrimerRedactionSkip>,
    /// Keyword-only matches admitted because `[privacy]
    /// primer_keyword_gate = "value_only"` is set and the value-shaped
    /// detector found nothing in the body (GH #55). Empty by default.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keyword_gate_admitted: Vec<PrimerRedactionSkip>,
    /// Sections whose ranked candidates did not all fit the token budget.
    /// Computed at assembly for the AGENTS.md export (GH #55); never part of
    /// the cached primer bytes or the `ee.primer.v1` payload.
    #[serde(skip)]
    pub budget_truncated_sections: Vec<String>,
}

/// One `degraded[]` entry the primer pipeline may emit.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PrimerDegradation {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub repair: Option<String>,
}

/// Deterministic primer result (`ee.primer.v1`). `cache_hit` is set at
/// response time and is intentionally excluded from the cached bytes so a
/// hit and a cold assembly stay byte-identical everywhere else.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct PrimerReport {
    pub schema: String,
    pub budget_tokens: u32,
    pub format: String,
    #[serde(default)]
    pub cache_hit: bool,
    pub db_generation: i64,
    pub config_hash: String,
    pub sections: Vec<PrimerSection>,
    pub degraded: Vec<PrimerDegradation>,
    pub meta: PrimerMeta,
    /// Rendered markdown when `format == markdown`; `None` for JSON.
    pub rendered_markdown: Option<String>,
}

/// Compute the cache-key config hash from the config inputs that shape
/// primer output. Reuses the derived-asset dependency hashing so the hash
/// vocabulary stays consistent across caches.
#[must_use]
pub fn primer_config_hash(
    default_tokens: u32,
    redact_secrets: bool,
    keyword_gate_value_only: bool,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(PRIMER_SCHEMA_V1.as_bytes());
    hasher.update(b"\0primer.default_tokens\0");
    hasher.update(default_tokens.to_string().as_bytes());
    hasher.update(b"\0privacy.redact_secrets\0");
    hasher.update(if redact_secrets { b"true" } else { b"false" });
    // GH #55: the gate decides which memories reach the primer, so a mode
    // change must not be served from a cache row assembled under the other.
    hasher.update(b"\0privacy.primer_keyword_gate\0");
    hasher.update(if keyword_gate_value_only {
        &b"value_only"[..]
    } else {
        &b"keyword"[..]
    });
    format!(
        "blake3:{}",
        hasher
            .finalize()
            .to_hex()
            .chars()
            .take(16)
            .collect::<String>()
    )
}

/// Resolve assembly settings from workspace config: `[primer]
/// default_tokens` (default 600) and the `[privacy] redact_secrets`
/// posture (default on). `budget_override` wins over config.
#[must_use]
pub fn primer_settings_from_workspace(
    workspace_path: &std::path::Path,
    format: PrimerFormat,
    budget_override: Option<u32>,
) -> PrimerSettings {
    let config = crate::core::config_surface::effective_workspace_config(workspace_path);
    let default_tokens = config
        .as_ref()
        .and_then(|config| config.primer.default_tokens)
        .and_then(|tokens| u32::try_from(tokens).ok())
        .unwrap_or(PRIMER_DEFAULT_BUDGET_TOKENS);
    let redact_secrets = config
        .as_ref()
        .and_then(|config| config.privacy.redact_secrets)
        .unwrap_or(true);
    let keyword_gate_value_only = config
        .as_ref()
        .and_then(|config| config.privacy.primer_keyword_gate)
        .is_some_and(|gate| gate == crate::config::file::PrimerKeywordGate::ValueOnly);
    let global_lane_enabled = config
        .as_ref()
        .map(|config| {
            config.memory.include_global.unwrap_or(true)
                && config.memory.participate.unwrap_or(true)
        })
        .unwrap_or(true);
    PrimerSettings {
        budget_tokens: budget_override.unwrap_or(default_tokens),
        format,
        config_hash: primer_config_hash(default_tokens, redact_secrets, keyword_gate_value_only),
        keyword_gate_value_only,
        redact_secrets,
        global_lane_enabled,
    }
}

/// Deterministic single-line rendering of a memory body.
#[must_use]
pub fn primer_line(content: &str) -> String {
    let single_line = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= PRIMER_LINE_MAX_CHARS {
        return single_line;
    }
    let mut line: String = single_line
        .chars()
        .take(PRIMER_LINE_MAX_CHARS - 1)
        .collect();
    line.push('…');
    line
}

/// Compact provenance suffix: `mem_` plus the first eight id characters
/// (ADR 0065 §4 short memory-id form).
#[must_use]
pub fn primer_short_memory_ref(memory_id: &str) -> String {
    let suffix: String = memory_id
        .strip_prefix("mem_")
        .unwrap_or(memory_id)
        .chars()
        .take(8)
        .collect();
    format!("mem_{suffix}")
}

fn item_token_cost(line: &str) -> u32 {
    crate::pack::estimate_tokens_default(line)
}

struct RankedSection {
    name: &'static str,
    candidates: Vec<PrimerItem>,
}

fn render_item(candidate: &PrimerCandidate, markdown: bool) -> PrimerItem {
    let body = primer_line(&candidate.content);
    let line = if markdown {
        format!("{body} [{}]", primer_short_memory_ref(&candidate.memory_id))
    } else {
        body
    };
    PrimerItem {
        memory_id: candidate.memory_id.clone(),
        line,
        level: candidate.level.clone(),
        kind: candidate.kind.clone(),
        confidence: candidate.confidence,
        provenance: candidate
            .provenance_uri
            .as_ref()
            .map(|uri| {
                vec![PrimerProvenanceRef {
                    uri: uri.clone(),
                    source_type: if candidate.global_lane {
                        "global_store".to_owned()
                    } else {
                        "memory_provenance".to_owned()
                    },
                }]
            })
            .unwrap_or_default(),
    }
}

/// Assemble a primer from pre-fetched candidates and persisted centrality
/// rows (ADR 0065 §§1–4). Pure and wall-clock-free: identical inputs
/// produce a byte-identical report.
#[must_use]
pub fn assemble_primer(
    candidates: &[PrimerCandidate],
    centrality: Option<&[PrimerCentralityRow]>,
    settings: &PrimerSettings,
    db_generation: i64,
) -> PrimerReport {
    let mut degraded = Vec::new();
    let mut skipped = PrimerSkipped::default();
    let mut redaction_skips = Vec::new();
    let mut keyword_gate_admitted = Vec::new();
    let markdown = settings.format == PrimerFormat::Markdown;

    let mut instruction_filtered_count = 0_usize;
    let mut instruction_signal_codes: BTreeSet<&'static str> = BTreeSet::new();

    // Redaction and instruction-authority gates first: a memory whose body
    // would require redaction above the workspace [privacy] defaults or
    // carries prompt-injection authority signals (#97) is skipped rather than
    // leaked into ambient orientation or cached primers (ADR 0065 §4).
    let admitted: Vec<&PrimerCandidate> = candidates
        .iter()
        .filter(|candidate| {
            let authority_codes =
                crate::policy::detect_instruction_like_content(&candidate.content)
                    .authority_signal_codes();
            if !authority_codes.is_empty() {
                instruction_filtered_count += 1;
                instruction_signal_codes.extend(authority_codes);
                return false;
            }
            if !settings.redact_secrets {
                return true;
            }
            let Some(pattern) = secret_pattern_match(&candidate.content) else {
                return true;
            };
            // GH #55: `value_only` admits a body that merely mentions a
            // detector keyword, but only when the value-shaped detector finds
            // nothing at all in it. Any value-shaped reason still withholds.
            if settings.keyword_gate_value_only
                && crate::policy::redact_secret_like_content(&candidate.content)
                    .redacted_reasons
                    .is_empty()
            {
                keyword_gate_admitted.push(PrimerRedactionSkip {
                    memory_id: candidate.memory_id.clone(),
                    pattern: pattern.to_owned(),
                });
                return true;
            }
            skipped.redaction += 1;
            redaction_skips.push(PrimerRedactionSkip {
                memory_id: candidate.memory_id.clone(),
                pattern: pattern.to_owned(),
            });
            false
        })
        .collect();
    if instruction_filtered_count > 0 {
        degraded.push(PrimerDegradation {
            code: "context_filtered_results".to_owned(),
            severity: "medium".to_owned(),
            message: format!(
                "{instruction_filtered_count} primer candidates excluded by instruction-authority policy ({}). Stored memories remain unchanged.",
                instruction_signal_codes
                    .into_iter()
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            repair: Some(
                "Inspect the excluded memories with `ee why` before revising stored guidance."
                    .to_owned(),
            ),
        });
    }

    let authority_of = |memory_id: &str| -> f64 {
        centrality
            .and_then(|rows| {
                rows.iter()
                    .find(|row| row.memory_id == memory_id)
                    .map(|row| row.authority)
            })
            .unwrap_or(0.0)
    };

    if centrality.is_none() {
        degraded.push(PrimerDegradation {
            code: PRIMER_GRAPH_UNAVAILABLE_CODE.to_owned(),
            severity: "info".to_owned(),
            message: "persisted centrality rows are missing or unusable; loadBearing section omitted and rules use a neutral authority factor".to_owned(),
            repair: Some("ee graph centrality-refresh --workspace .".to_owned()),
        });
    }

    // Section candidate ranking (ADR §1), deduplicated across sections in
    // priority order so the small budget is never spent twice on one memory.
    let mut used: BTreeSet<&str> = BTreeSet::new();

    let mut rules: Vec<&PrimerCandidate> = admitted
        .iter()
        .copied()
        .filter(|candidate| candidate.level == "procedural")
        .collect();
    rules.sort_by(|left, right| {
        let left_score = f64::from(left.confidence)
            * f64::from(left.utility)
            * (1.0 + authority_of(&left.memory_id));
        let right_score = f64::from(right.confidence)
            * f64::from(right.utility)
            * (1.0 + authority_of(&right.memory_id));
        right_score
            .partial_cmp(&left_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
    rules.truncate(PRIMER_SECTION_CANDIDATE_CAP);
    for candidate in &rules {
        used.insert(candidate.memory_id.as_str());
    }

    let mut warnings: Vec<&PrimerCandidate> = admitted
        .iter()
        .copied()
        .filter(|candidate| !used.contains(candidate.memory_id.as_str()))
        .filter(|candidate| matches!(candidate.kind.as_str(), "failure" | "anti-pattern" | "risk"))
        .collect();
    warnings.sort_by(|left, right| {
        right
            .importance
            .partial_cmp(&left.importance)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| right.updated_at.cmp(&left.updated_at))
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
    warnings.truncate(PRIMER_SECTION_CANDIDATE_CAP);
    for candidate in &warnings {
        used.insert(candidate.memory_id.as_str());
    }

    let mut decisions: Vec<&PrimerCandidate> = admitted
        .iter()
        .copied()
        .filter(|candidate| !used.contains(candidate.memory_id.as_str()))
        .filter(|candidate| candidate.kind == "decision" && !candidate.superseded)
        .collect();
    decisions.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
    decisions.truncate(PRIMER_SECTION_CANDIDATE_CAP);
    for candidate in &decisions {
        used.insert(candidate.memory_id.as_str());
    }

    let mut load_bearing: Vec<&PrimerCandidate> = Vec::new();
    if let Some(rows) = centrality {
        let mut ranked_rows: Vec<&PrimerCentralityRow> = rows.iter().collect();
        ranked_rows.sort_by(|left, right| {
            right
                .authority
                .partial_cmp(&left.authority)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    right
                        .betweenness
                        .partial_cmp(&left.betweenness)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| left.memory_id.cmp(&right.memory_id))
        });
        for row in ranked_rows.into_iter().take(PRIMER_SECTION_CANDIDATE_CAP) {
            if used.contains(row.memory_id.as_str()) {
                continue;
            }
            if let Some(candidate) = admitted
                .iter()
                .copied()
                .find(|candidate| candidate.memory_id == row.memory_id)
            {
                used.insert(candidate.memory_id.as_str());
                load_bearing.push(candidate);
            }
        }
    }

    let ranked_sections = [
        RankedSection {
            name: "rules",
            candidates: rules.iter().map(|c| render_item(c, markdown)).collect(),
        },
        RankedSection {
            name: "warnings",
            candidates: warnings.iter().map(|c| render_item(c, markdown)).collect(),
        },
        RankedSection {
            name: "decisions",
            candidates: decisions.iter().map(|c| render_item(c, markdown)).collect(),
        },
        RankedSection {
            name: "loadBearing",
            candidates: load_bearing
                .iter()
                .map(|c| render_item(c, markdown))
                .collect(),
        },
    ];

    // Budget mechanics (ADR §2): fixed quota shares, greedy fill in ranked
    // order, then the rules floor — rules never drop to zero while any
    // exist; floor order rules > warnings > decisions > loadBearing.
    let budget = settings.budget_tokens;
    let mut tokens_used: u32 = 0;
    let mut floors_engaged: Vec<String> = Vec::new();
    let mut sections: Vec<PrimerSection> = Vec::new();
    for ranked in &ranked_sections {
        let share = PRIMER_SECTION_SHARES
            .iter()
            .find(|(name, _)| *name == ranked.name)
            .map(|(_, share)| *share)
            .unwrap_or(0.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let quota = (f64::from(budget) * f64::from(share)).floor() as u32;
        let mut kept = Vec::new();
        let mut spent: u32 = 0;
        for item in &ranked.candidates {
            let cost = item_token_cost(&item.line);
            if spent + cost <= quota {
                spent += cost;
                kept.push(item.clone());
            }
        }
        tokens_used += spent;
        sections.push(PrimerSection {
            name: ranked.name.to_owned(),
            items: kept,
        });
    }

    // Rules floor: if rules ended empty while candidates exist, evict from
    // the lowest-priority non-empty section until the top rule fits in the
    // total budget.
    if sections[0].items.is_empty() && !ranked_sections[0].candidates.is_empty() {
        let top_rule = ranked_sections[0].candidates[0].clone();
        let top_cost = item_token_cost(&top_rule.line);
        for victim_index in (1..sections.len()).rev() {
            while tokens_used.saturating_add(top_cost) > budget {
                let Some(evicted) = sections[victim_index].items.pop() else {
                    break;
                };
                tokens_used = tokens_used.saturating_sub(item_token_cost(&evicted.line));
                skipped.budget_floor += 1;
            }
            if tokens_used.saturating_add(top_cost) <= budget {
                break;
            }
        }
        if tokens_used.saturating_add(top_cost) <= budget {
            tokens_used += top_cost;
            sections[0].items.push(top_rule);
            floors_engaged.push("rules".to_owned());
            degraded.push(PrimerDegradation {
                code: PRIMER_BUDGET_FLOOR_CODE.to_owned(),
                severity: "info".to_owned(),
                message: "budget too tight for proportional quotas; the rules floor evicted lower-priority items".to_owned(),
                repair: None,
            });
        }
    }

    let budget_truncated_sections = ranked_sections
        .iter()
        .zip(&sections)
        .filter(|(ranked, section)| section.items.len() < ranked.candidates.len())
        .map(|(ranked, _)| ranked.name.to_owned())
        .collect();
    let rendered_markdown = markdown.then(|| render_markdown(&sections));

    PrimerReport {
        schema: PRIMER_SCHEMA_V1.to_owned(),
        budget_tokens: budget,
        format: settings.format.as_str().to_owned(),
        cache_hit: false,
        db_generation,
        config_hash: settings.config_hash.clone(),
        sections,
        degraded,
        meta: PrimerMeta {
            tokens_used,
            skipped,
            floors_engaged,
            redaction_skips,
            keyword_gate_admitted,
            budget_truncated_sections,
        },
        rendered_markdown,
    }
}

fn render_markdown(sections: &[PrimerSection]) -> String {
    let mut out = String::from("# Workspace Primer\n");
    for section in sections {
        if section.items.is_empty() {
            continue;
        }
        let heading = match section.name.as_str() {
            "rules" => "Rules",
            "warnings" => "Warnings",
            "decisions" => "Decisions",
            "loadBearing" => "Load-Bearing",
            other => other,
        };
        out.push_str(&format!("\n## {heading}\n"));
        for item in &section.items {
            out.push_str(&format!("- {}\n", item.line));
        }
    }
    out
}

/// Fetch candidates + persisted centrality, assemble (or serve from the
/// `primer_cache` derived table), and persist the cold result. The cache key
/// is `(workspace_id, db_generation, config_hash, budget, format)`; the internal
/// config hash also binds observed graph, global-lane, seal and validity
/// admission state. A DB generation advance or a change to those inputs
/// invalidates. `refresh` forces re-assembly (still deterministic ⇒
/// byte-identical to a cold assembly).
pub fn run_primer(
    connection: &DbConnection,
    workspace_id: &str,
    settings: &PrimerSettings,
    refresh: bool,
) -> crate::db::Result<PrimerReport> {
    run_primer_with_persistence(connection, workspace_id, settings, refresh, true)
}

/// [`run_primer`] with an explicit persistence switch: `persist = false`
/// assembles without writing `primer_cache` rows (the `--no-persist`
/// read-only variant; still served from an existing cache row unless
/// `refresh` is set).
pub fn run_primer_with_persistence(
    connection: &DbConnection,
    workspace_id: &str,
    settings: &PrimerSettings,
    refresh: bool,
    persist: bool,
) -> crate::db::Result<PrimerReport> {
    // Opt-in-by-presence plus the `[memory]` config gate (bd-1bfwa.3
    // slice C): a resolvable env root with an existing store database
    // includes the global lane unless include_global/participate turned it
    // off; anything else (no HOME, no store) is lane-off, matching the
    // search seam's posture.
    let global_paths = if settings.global_lane_enabled {
        crate::core::global_store::default_global_store_paths_from_env().ok()
    } else {
        None
    };
    run_primer_with_global_lane(
        connection,
        workspace_id,
        settings,
        refresh,
        persist,
        global_paths.as_ref(),
    )
}

/// [`run_primer_with_persistence`] with explicit global-store paths so
/// tests can point the lane at a temp root (bd-1bfwa.3). `None` disables
/// the global lane outright.
pub fn run_primer_with_global_lane(
    connection: &DbConnection,
    workspace_id: &str,
    settings: &PrimerSettings,
    refresh: bool,
    persist: bool,
    global_paths: Option<&crate::core::global_store::GlobalStorePaths>,
) -> crate::db::Result<PrimerReport> {
    run_primer_with_global_lane_at(
        connection,
        workspace_id,
        settings,
        refresh,
        persist,
        global_paths,
        Utc::now(),
    )
}

/// Keep one applicability instant across metadata admission, body hydration
/// and both source lanes. Tests supply exact boundary instants without sleeps;
/// the pure assembler and the cache identity never read or hash the clock.
fn run_primer_with_global_lane_at(
    connection: &DbConnection,
    workspace_id: &str,
    settings: &PrimerSettings,
    refresh: bool,
    persist: bool,
    global_paths: Option<&crate::core::global_store::GlobalStorePaths>,
    reference_time: DateTime<Utc>,
) -> crate::db::Result<PrimerReport> {
    let db_generation = i64::try_from(
        connection
            .get_workspace_generation(workspace_id)?
            .unwrap_or(0),
    )
    .unwrap_or(i64::MAX);

    let (closed_seals, seal_authority_hash) = primer_seal_admission(connection, workspace_id)?;
    let (applicable_memories, validity_state_hash) =
        primer_validity_admission(connection, workspace_id, reference_time)?;
    let (held_memories, review_authority_hash) =
        primer_review_admission(connection, workspace_id, &applicable_memories)?;
    // Graph refresh/status writes do not advance the workspace generation.
    // Read the selected snapshot once, before a cache lookup, so the identity
    // and the scores used below describe the same observation. In particular,
    // a cached unavailable graph must not hide a completed repair, and an
    // invalidated graph must not keep influencing cached rule order.
    let (centrality_rows, centrality_state_hash) =
        load_persisted_centrality(connection, workspace_id)?;

    // The global store changes without bumping the workspace generation, so
    // the lane's content fingerprint must be part of the cache key or a
    // cached primer would silently omit fresh global rows. When the lane is
    // off the key is byte-identical to the pre-lane form.
    let (mut global_rows, global_lane_degraded) =
        load_global_lane_rows(global_paths.filter(|_| settings.global_lane_enabled));
    // The global reader owns revision/seal admission but deliberately leaves
    // author validity to callers. Filter before both hashing and precedence:
    // an expired local twin must not suppress an applicable global rule.
    global_rows.retain(|memory| {
        primer_validity_admits(
            memory.valid_from.as_deref(),
            memory.valid_to.as_deref(),
            reference_time,
        )
    });
    let cache_config_hash = if global_rows.is_empty() && global_lane_degraded.is_none() {
        settings.config_hash.clone()
    } else {
        format!(
            "{}+global:{}",
            settings.config_hash,
            global_store_lane_hash(&global_rows, global_lane_degraded.as_ref())
        )
    };
    // Seal, review-only, and durable session-exclusion policies bind admission
    // before cache lookup so stale cached primers cannot survive exclusion changes.
    let session_exclusion_state_hash =
        connection.active_session_exclusions_state_hash(workspace_id)?;
    let cache_config_hash = format!(
        "{cache_config_hash}+seals:{seal_authority_hash}+graph:{centrality_state_hash}+validity:{validity_state_hash}+review:{review_authority_hash}+session_exclusions:{session_exclusion_state_hash}+instruction_authority:v1"
    );

    if !refresh
        && let Some(cached) = connection.get_primer_cache(
            workspace_id,
            db_generation,
            &cache_config_hash,
            settings.budget_tokens,
            settings.format.as_str(),
        )?
        && let Ok(mut report) = serde_json::from_str::<PrimerReport>(&cached)
        // Rows cached before per-memory skip detail existed carry only the
        // count; reassemble instead of serving a count without its ids.
        && (report.meta.skipped.redaction == 0 || !report.meta.redaction_skips.is_empty())
        // Re-screen cached items so a pre-populated `primer_cache` row shipped
        // in an untrusted SQLite file cannot bypass instruction-authority
        // filtering (#97).
        && primer_report_passes_instruction_authority(&report)
    {
        report.cache_hit = true;
        return Ok(report);
    }

    // Candidate fetch: applicable, non-tombstoned current revisions;
    // decision-supersession via explicit links (a decision is superseded when
    // another memory points a `supersedes` link at it).
    let memories = connection.list_memories(workspace_id, None, false)?;
    let mut candidates = Vec::with_capacity(memories.len());
    for memory in &memories {
        if closed_seals.contains(&memory.id)
            || held_memories.contains(&memory.id)
            || !applicable_memories.contains(&memory.id)
            // Recheck the hydrated row at the same instant. Without a
            // caller-owned snapshot, a concurrent validity edit must not
            // turn an earlier metadata admission into an invalid body.
            || !primer_validity_admits(
                memory.valid_from.as_deref(),
                memory.valid_to.as_deref(),
                reference_time,
            )
        {
            continue;
        }
        let superseded = if memory.kind == "decision" {
            connection
                .list_memory_links_for_memory(&memory.id, Some(MemoryLinkRelation::Supersedes))?
                .iter()
                .any(|link| link.dst_memory_id == memory.id)
        } else {
            false
        };
        candidates.push(PrimerCandidate {
            memory_id: memory.id.clone(),
            level: memory.level.clone(),
            kind: memory.kind.clone(),
            content: memory.content.clone(),
            confidence: memory.confidence,
            utility: memory.utility,
            importance: memory.importance,
            updated_at: memory.updated_at.clone(),
            provenance_uri: memory.provenance_uri.clone(),
            superseded,
            global_lane: false,
        });
    }
    merge_global_candidates(&mut candidates, &global_rows);

    let mut report = assemble_primer(
        &candidates,
        centrality_rows.as_deref(),
        settings,
        db_generation,
    );
    if let Some(entry) = global_lane_degraded {
        report.degraded.push(entry);
    }
    report.degraded.push(PrimerDegradation {
        code: PRIMER_CACHE_COLD_CODE.to_owned(),
        severity: "info".to_owned(),
        message: "no primer cache row for this generation/config/budget/format; assembled fresh"
            .to_owned(),
        repair: None,
    });

    // Persist with cache_hit=false bytes so a later hit only flips the flag.
    let serialized = serde_json::to_string(&PrimerReport {
        cache_hit: false,
        ..report.clone()
    })
    .unwrap_or_default();
    if persist && !serialized.is_empty() {
        connection.put_primer_cache(
            workspace_id,
            db_generation,
            &cache_config_hash,
            settings.budget_tokens,
            settings.format.as_str(),
            &serialized,
            report.meta.tokens_used,
        )?;
    }
    Ok(report)
}

fn primer_report_passes_instruction_authority(report: &PrimerReport) -> bool {
    let items_ok = report.sections.iter().all(|section| {
        section.items.iter().all(|item| {
            crate::policy::detect_instruction_like_content(&item.line)
                .authority_signal_codes()
                .is_empty()
        })
    });
    let markdown_ok = report.rendered_markdown.as_deref().is_none_or(|md| {
        crate::policy::detect_instruction_like_content(md)
            .authority_signal_codes()
            .is_empty()
    });
    items_ok && markdown_ok
}

/// Applicability changes independently of the DB generation when a bound is
/// crossed. Hash the sorted admitted identities, not the reference time, so
/// warm responses stay reusable until their eligible source set changes.
/// The versioned domain also prevents pre-admission cache rows from returning.
fn primer_validity_admission(
    connection: &DbConnection,
    workspace_id: &str,
    reference_time: DateTime<Utc>,
) -> crate::db::Result<(BTreeSet<String>, String)> {
    let admitted = connection
        .list_current_memory_validity(workspace_id)?
        .into_iter()
        .filter(|memory| {
            primer_validity_admits(
                memory.valid_from.as_deref(),
                memory.valid_to.as_deref(),
                reference_time,
            )
        })
        .map(|memory| memory.memory_id)
        .collect::<BTreeSet<_>>();
    let mut hash = blake3::Hasher::new();
    hash.update(b"ee.primer.validity_admission.v1\0");
    for id in &admitted {
        hash_primer_cache_field(&mut hash, id.as_bytes());
    }
    Ok((admitted, hash.finalize().to_hex().to_string()))
}

/// Match ordinary search admission: exact RFC3339 instants and inclusive
/// author endpoints, with absent bounds open. Malformed or inverted windows
/// never grant admission. No lexical ordering or SQL date rounding is used.
fn primer_validity_admits(
    valid_from: Option<&str>,
    valid_to: Option<&str>,
    reference_time: DateTime<Utc>,
) -> bool {
    let parse = |raw: Option<&str>| {
        raw.map(|value| {
            DateTime::parse_from_rfc3339(value).map(|instant| instant.with_timezone(&Utc))
        })
        .transpose()
    };
    let (Ok(start), Ok(end)) = (parse(valid_from), parse(valid_to)) else {
        return false;
    };
    if start.zip(end).is_some_and(|(start, end)| start > end) {
        return false;
    }
    start.is_none_or(|start| start <= reference_time) && end.is_none_or(|end| end >= reference_time)
}

/// A sealed row is not ordinary recall evidence, including on a warm cache.
/// The caller's connection (and any caller-owned snapshot) is reused, never
/// nested or released. Only an irreversible digest of sorted public identities
/// is added to the cache key; neither commitments nor content enter that key.
fn primer_seal_admission(
    connection: &DbConnection,
    workspace_id: &str,
) -> crate::db::Result<(BTreeSet<String>, String)> {
    let closed =
        crate::core::memory_lifecycle::load_memory_seals_for_admission(connection, workspace_id)
            .map_err(|_| crate::db::DbError::MalformedRow {
                operation: crate::db::DbOperation::Query,
                message:
                    "Could not verify primer seal authority; cached and fresh content were withheld"
                        .to_owned(),
            })?
            .into_iter()
            .filter(|(_, seal)| seal.is_sealed())
            .map(|(memory_id, _)| memory_id)
            .collect::<BTreeSet<_>>();
    let mut hash = blake3::Hasher::new();
    hash.update(b"ee.primer.seal_admission.v1\0");
    for id in &closed {
        hash.update(id.as_bytes());
        hash.update(b"\0");
    }
    Ok((closed, hash.finalize().to_hex().to_string()))
}

/// Current review holds apply even when a cached primer predates the feedback.
/// Bind exact workspace-owned memory identities before cache lookup and before
/// local/global precedence. The shared reader checks only pending memory holds
/// and reuses any caller-owned snapshot without releasing it.
fn primer_review_admission(
    connection: &DbConnection,
    workspace_id: &str,
    applicable_memories: &BTreeSet<String>,
) -> crate::db::Result<(BTreeSet<String>, String)> {
    let candidate_ids = applicable_memories
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>();
    let held = crate::core::memory_lifecycle::pending_memory_review_ids(
        connection,
        workspace_id,
        &candidate_ids,
    )
    .map_err(|_| crate::db::DbError::MalformedRow {
        operation: crate::db::DbOperation::Query,
        message: "Could not verify primer review authority; cached and fresh content were withheld"
            .to_owned(),
    })?;
    let mut hash = blake3::Hasher::new();
    hash.update(b"ee.primer.review_admission.v1\0");
    for id in &held {
        hash_primer_cache_field(&mut hash, id.as_bytes());
    }
    Ok((held, hash.finalize().to_hex().to_string()))
}

#[cfg(test)]
#[path = "primer_seal_admission_tests.rs"]
mod seal_tests;

#[cfg(test)]
#[path = "primer_validity_tests.rs"]
mod validity_tests;

/// Read the global-store rows for the primer lane (bd-1bfwa.3).
///
/// `None` paths or an absent store database mean lane-off (opt-in by
/// presence, mirroring the search seam). A present-but-unreadable store is
/// surfaced as a low-severity degraded entry instead of a silent skip.
fn load_global_lane_rows(
    global_paths: Option<&crate::core::global_store::GlobalStorePaths>,
) -> (Vec<crate::db::StoredMemory>, Option<PrimerDegradation>) {
    let Some(paths) = global_paths else {
        return (Vec::new(), None);
    };
    let inclusion = crate::core::global_store::resolve_global_inclusion(
        &crate::core::global_store::GlobalInclusionInput {
            store_present: paths.database_path.exists(),
            // The separate-store implementation has not yet grown a
            // repository participation row; default participation preserves
            // the opt-in-by-presence behavior (same note as the search seam).
            participating: true,
            config_enabled: true,
            no_global_flag: false,
        },
    );
    if !inclusion.included {
        return (Vec::new(), None);
    }
    match crate::core::global_store::read_global_store_memories(paths, false) {
        Ok(rows) => (rows, None),
        Err(error) => (
            Vec::new(),
            Some(PrimerDegradation {
                code: "scope_metadata_unavailable".to_owned(),
                severity: "low".to_owned(),
                message: format!(
                    "global store present but unreadable for the primer lane: {error}"
                ),
                repair: Some("ee doctor --json".to_owned()),
            }),
        ),
    }
}

/// Deterministic fingerprint of the global lane's content for the primer
/// cache key: the lane changes without bumping the workspace generation.
fn global_store_lane_hash(
    rows: &[crate::db::StoredMemory],
    degraded: Option<&PrimerDegradation>,
) -> String {
    let mut keyed: Vec<(&str, &str, bool)> = rows
        .iter()
        .map(|row| {
            (
                row.id.as_str(),
                row.updated_at.as_str(),
                row.tombstoned_at.is_some(),
            )
        })
        .collect();
    keyed.sort_unstable();
    let mut hasher = blake3::Hasher::new();
    for (id, updated_at, tombstoned) in keyed {
        hasher.update(id.as_bytes());
        hasher.update(b"\0");
        hasher.update(updated_at.as_bytes());
        hasher.update(b"\0");
        hasher.update(if tombstoned { b"t" } else { b"-" });
        hasher.update(b"\0");
    }
    // Unavailable global stores all have an empty row set, but their repair
    // diagnostics can differ (for example pending migration versus unreadable
    // storage). The cached response must preserve the observation just made.
    hasher.update(b"\0global_lane_degraded\0");
    if let Some(degraded) = degraded {
        hasher.update(b"present\0");
        for value in [&degraded.code, &degraded.severity, &degraded.message] {
            hash_primer_cache_field(&mut hasher, value.as_bytes());
        }
        if let Some(repair) = &degraded.repair {
            hasher.update(b"repair\0");
            hash_primer_cache_field(&mut hasher, repair.as_bytes());
        } else {
            hasher.update(b"no_repair\0");
        }
    } else {
        hasher.update(b"absent\0");
    }
    hasher
        .finalize()
        .to_hex()
        .chars()
        .take(16)
        .collect::<String>()
}

/// Merge global-store rows into the candidate pool (bd-1bfwa.3).
///
/// Exact-content twins resolve workspace-wins (the same rule
/// `promote_global` uses for duplicate detection), tombstoned rows are
/// excluded, and rows without their own provenance get their canonical
/// global-store address so the lane label always has a real URI. Global
/// rows carry no local supersession links.
fn merge_global_candidates(
    candidates: &mut Vec<PrimerCandidate>,
    global_rows: &[crate::db::StoredMemory],
) {
    if global_rows.is_empty() {
        return;
    }
    let workspace_content: BTreeSet<String> = candidates
        .iter()
        .map(|candidate| candidate.content.clone())
        .collect();
    let mut merged: Vec<PrimerCandidate> = global_rows
        .iter()
        .filter(|row| row.tombstoned_at.is_none())
        .filter(|row| !workspace_content.contains(&row.content))
        .map(|row| PrimerCandidate {
            memory_id: row.id.clone(),
            level: row.level.clone(),
            kind: row.kind.clone(),
            content: row.content.clone(),
            confidence: row.confidence,
            utility: row.utility,
            importance: row.importance,
            updated_at: row.updated_at.clone(),
            provenance_uri: row
                .provenance_uri
                .clone()
                .or_else(|| Some(format!("ee-mem://{}/{}", row.workspace_id, row.id))),
            superseded: false,
            global_lane: true,
        })
        .collect();
    merged.sort_by(|left, right| left.memory_id.cmp(&right.memory_id));
    candidates.extend(merged);
}

/// Load persisted scores and the identity of the exact selected snapshot.
/// Missing, non-valid or malformed snapshots degrade without substituting
/// unmeasured scores with zero. A valid empty snapshot stays distinct from
/// missing data. Time-based expiry is deliberately not evaluated here: primer
/// assembly and cache reuse are wall-clock-free.
fn load_persisted_centrality(
    connection: &DbConnection,
    workspace_id: &str,
) -> crate::db::Result<(Option<Vec<PrimerCentralityRow>>, String)> {
    let snapshot =
        connection.get_latest_graph_snapshot(workspace_id, GraphSnapshotType::MemoryLinks)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ee.primer.centrality_state.v1\0");
    if let Some(snapshot) = &snapshot {
        hasher.update(b"present\0");
        for value in [
            snapshot.id.as_str(),
            snapshot.workspace_id.as_str(),
            snapshot.graph_type.as_str(),
            snapshot.schema_version.as_str(),
            snapshot.status.as_str(),
            snapshot.content_hash.as_str(),
            snapshot.metrics_json.as_str(),
        ] {
            hash_primer_cache_field(&mut hasher, value.as_bytes());
        }
        for value in [
            snapshot.snapshot_version,
            snapshot.source_generation,
            snapshot.node_count,
            snapshot.edge_count,
        ] {
            hasher.update(&value.to_le_bytes());
        }
    } else {
        hasher.update(b"absent\0");
    }
    Ok((
        snapshot.as_ref().and_then(persisted_centrality_rows),
        hasher.finalize().to_hex().to_string(),
    ))
}

fn hash_primer_cache_field(hasher: &mut blake3::Hasher, value: &[u8]) {
    hasher.update(&u64::try_from(value.len()).unwrap_or(u64::MAX).to_le_bytes());
    hasher.update(value);
}

fn persisted_centrality_rows(
    snapshot: &crate::db::StoredGraphSnapshot,
) -> Option<Vec<PrimerCentralityRow>> {
    if snapshot.status != GraphSnapshotStatus::Valid {
        return None;
    }
    let metrics = serde_json::from_str::<serde_json::Value>(&snapshot.metrics_json).ok()?;
    let nested_nodes = metrics.pointer("/graph/nodes");
    let top_nodes = metrics.get("nodes");
    if nested_nodes
        .zip(top_nodes)
        .is_some_and(|(nested, top)| nested != top)
    {
        return None;
    }
    let nodes = nested_nodes.or(top_nodes)?.as_array()?;
    if nodes.len() != usize::try_from(snapshot.node_count).ok()? {
        return None;
    }
    if nodes.is_empty() {
        // source_generation is the filtered link count, NOT the workspace
        // generation. Comparing those different domains would reject healthy
        // snapshots after unrelated memory writes.
        return (snapshot.edge_count == 0 && snapshot.source_generation == 0).then(Vec::new);
    }
    for path in [
        "/centrality/algorithmStatus/hits",
        "/centrality/algorithmStatus/betweenness",
    ] {
        if metrics
            .pointer(path)
            .is_some_and(|status| status.as_str() != Some("computed"))
        {
            return None;
        }
    }
    let mut memory_ids = BTreeSet::new();
    let mut rows = Vec::with_capacity(nodes.len());
    for node in nodes {
        let memory_id = node.get("memoryId")?.as_str()?;
        if memory_id.trim().is_empty() || !memory_ids.insert(memory_id) {
            return None;
        }
        for path in ["/metricStatus/authority", "/metricStatus/betweenness"] {
            if node
                .pointer(path)
                .is_some_and(|status| status.as_str() != Some("computed"))
            {
                return None;
            }
        }
        let authority = node.get("authority")?.as_f64()?;
        let betweenness = node.get("betweenness")?.as_f64()?;
        if !authority.is_finite()
            || authority < 0.0
            || !betweenness.is_finite()
            || betweenness < 0.0
        {
            return None;
        }
        rows.push(PrimerCentralityRow {
            memory_id: memory_id.to_owned(),
            authority,
            betweenness,
        });
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(id: u32, level: &str, kind: &str, content: &str) -> PrimerCandidate {
        PrimerCandidate {
            memory_id: format!("mem_{id:026}"),
            level: level.to_owned(),
            kind: kind.to_owned(),
            content: content.to_owned(),
            confidence: 0.8,
            utility: 0.7,
            importance: 0.6,
            updated_at: format!("2026-06-{:02}T00:00:00Z", (id % 27) + 1),
            provenance_uri: Some(format!("test://prov/{id}")),
            superseded: false,
            global_lane: false,
        }
    }

    fn global_row(id: u32, content: &str, provenance: Option<&str>) -> crate::db::StoredMemory {
        crate::db::StoredMemory {
            id: format!("mem_g{id:025}"),
            workspace_id: "ws_global".to_owned(),
            level: "procedural".to_owned(),
            kind: "rule".to_owned(),
            content: content.to_owned(),
            workflow_id: None,
            confidence: 0.9,
            utility: 0.8,
            importance: 0.5,
            provenance_uri: provenance.map(str::to_owned),
            trust_class: "human_explicit".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: None,
            provenance_chain_hash_version: "v1".to_owned(),
            provenance_verification_status: "unverified".to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: "2026-06-01T00:00:00Z".to_owned(),
            updated_at: "2026-06-02T00:00:00Z".to_owned(),
            tombstoned_at: None,
            valid_from: None,
            valid_to: None,
        }
    }

    fn settings(budget: u32) -> PrimerSettings {
        PrimerSettings {
            global_lane_enabled: true,
            budget_tokens: budget,
            format: PrimerFormat::Markdown,
            config_hash: primer_config_hash(budget, true, false),
            keyword_gate_value_only: false,
            redact_secrets: true,
        }
    }

    fn corpus() -> Vec<PrimerCandidate> {
        let mut out = Vec::new();
        for index in 0..12 {
            out.push(candidate(
                index,
                "procedural",
                "rule",
                &format!("Rule {index:02}: always run the verify script before pushing changes."),
            ));
        }
        for index in 12..20 {
            out.push(candidate(
                index,
                "episodic",
                "failure",
                &format!(
                    "Failure {index:02}: release broke when goldens were regenerated locally."
                ),
            ));
        }
        for index in 20..26 {
            out.push(candidate(
                index,
                "semantic",
                "decision",
                &format!("Decision {index:02}: keep the runtime on asupersync, never tokio."),
            ));
        }
        for index in 26..30 {
            out.push(candidate(
                index,
                "semantic",
                "fact",
                &format!("Fact {index:02}: the db layer is fsqlite through sqlmodel."),
            ));
        }
        out
    }

    fn centrality_for(corpus: &[PrimerCandidate]) -> Vec<PrimerCentralityRow> {
        corpus
            .iter()
            .map(|candidate| PrimerCentralityRow {
                memory_id: candidate.memory_id.clone(),
                authority: 0.5,
                betweenness: 0.1,
            })
            .collect()
    }

    #[test]
    fn quota_math_under_tight_typical_and_huge_budgets() {
        let corpus = corpus();
        let rows = centrality_for(&corpus);
        let typical = assemble_primer(&corpus, Some(&rows), &settings(600), 7);
        // Typical budget fills every section under its quota share.
        assert!(!typical.sections[0].items.is_empty(), "rules populated");
        assert!(!typical.sections[1].items.is_empty(), "warnings populated");
        assert!(typical.meta.tokens_used <= 600);

        let huge = assemble_primer(&corpus, Some(&rows), &settings(100_000), 7);
        // Huge budget admits every candidate exactly once (dedup holds).
        let total: usize = huge.sections.iter().map(|s| s.items.len()).sum();
        let mut ids: Vec<&str> = huge
            .sections
            .iter()
            .flat_map(|s| s.items.iter().map(|i| i.memory_id.as_str()))
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), total, "no memory appears twice");

        let tight = assemble_primer(&corpus, Some(&rows), &settings(120), 7);
        assert!(tight.meta.tokens_used <= 120);
        // Tight budgets keep a strict per-section subset of typical.
        for (tight_section, typical_section) in tight.sections.iter().zip(&typical.sections) {
            assert_eq!(
                tight_section.items[..],
                typical_section.items[..tight_section.items.len()],
                "budget sweep yields a selection subset for {}",
                tight_section.name
            );
        }
    }

    #[test]
    fn rules_floor_engages_under_starvation_budget() {
        let corpus = corpus();
        let rows = centrality_for(&corpus);
        // A budget so small the 40% rules quota cannot hold one line.
        let report = assemble_primer(&corpus, Some(&rows), &settings(30), 7);
        assert!(
            !report.sections[0].items.is_empty(),
            "rules never drop to zero while any exist"
        );
        assert_eq!(report.meta.floors_engaged, vec!["rules".to_owned()]);
        assert!(
            report
                .degraded
                .iter()
                .any(|entry| entry.code == PRIMER_BUDGET_FLOOR_CODE)
        );
        assert!(report.meta.tokens_used <= 30);
    }

    #[test]
    fn deterministic_output_and_tie_breaks() {
        let mut corpus = corpus();
        let rows = centrality_for(&corpus);
        let first = assemble_primer(&corpus, Some(&rows), &settings(600), 7);
        corpus.reverse();
        let second = assemble_primer(&corpus, Some(&rows), &settings(600), 7);
        assert_eq!(first, second, "input order never changes output");
        // Equal-score rules order by ascending memory id.
        let rule_ids: Vec<&str> = first.sections[0]
            .items
            .iter()
            .map(|item| item.memory_id.as_str())
            .collect();
        let mut sorted = rule_ids.clone();
        sorted.sort_unstable();
        assert_eq!(rule_ids, sorted);
    }

    #[test]
    fn graph_absent_path_omits_load_bearing_and_degrades() {
        let corpus = corpus();
        let report = assemble_primer(&corpus, None, &settings(600), 7);
        assert!(report.sections[3].items.is_empty(), "loadBearing omitted");
        assert_eq!(report.degraded.len(), 1);
        assert_eq!(report.degraded[0].code, PRIMER_GRAPH_UNAVAILABLE_CODE);
        assert_eq!(report.degraded[0].severity, "info");
    }

    #[test]
    fn redaction_skips_are_counted_never_leaked() {
        let mut corpus = corpus();
        corpus.push(candidate(
            90,
            "procedural",
            "rule",
            "Use key -----BEGIN PRIVATE KEY----- abc123 to deploy.",
        ));
        let report = assemble_primer(&corpus, None, &settings(100_000), 7);
        assert_eq!(report.meta.skipped.redaction, 1);
        assert_eq!(
            report.meta.redaction_skips,
            vec![PrimerRedactionSkip {
                memory_id: corpus
                    .last()
                    .map(|c| c.memory_id.clone())
                    .unwrap_or_default(),
                pattern: "-----begin".to_owned(),
            }],
            "each skip names the memory and the detector keyword, not the body"
        );
        assert!(
            !report
                .sections
                .iter()
                .flat_map(|s| &s.items)
                .any(|item| item.line.contains("PRIVATE KEY")),
            "secret content never renders"
        );
        // With redaction disabled the same candidate is admitted.
        let mut open_settings = settings(100_000);
        open_settings.redact_secrets = false;
        let open = assemble_primer(&corpus, None, &open_settings, 7);
        assert_eq!(open.meta.skipped.redaction, 0);
    }

    #[test]
    fn value_only_gate_admits_keyword_only_bodies_but_never_value_shaped() {
        let mut corpus = corpus();
        corpus.push(candidate(
            91,
            "procedural",
            "rule",
            "Never paste an API key or password into a prompt; rotate them in the vault instead.",
        ));
        corpus.push(candidate(
            92,
            "procedural",
            "rule",
            "Use key -----BEGIN PRIVATE KEY----- abc123 to deploy.",
        ));

        let strict = assemble_primer(&corpus, None, &settings(100_000), 7);
        assert_eq!(
            strict.meta.skipped.redaction, 2,
            "the default keyword gate withholds both bodies"
        );
        assert!(strict.meta.keyword_gate_admitted.is_empty());

        let mut value_only = settings(100_000);
        value_only.keyword_gate_value_only = true;
        let report = assemble_primer(&corpus, None, &value_only, 7);
        assert_eq!(
            report
                .meta
                .keyword_gate_admitted
                .iter()
                .map(|admitted| admitted.memory_id.as_str())
                .collect::<Vec<_>>(),
            vec![format!("mem_{:026}", 91).as_str()],
            "only the keyword-only body is admitted"
        );
        assert_eq!(
            report.meta.skipped.redaction, 1,
            "the value-shaped body stays withheld"
        );
        assert!(
            report
                .meta
                .redaction_skips
                .iter()
                .any(|skip| skip.memory_id == format!("mem_{:026}", 92))
        );
        let lines: Vec<&str> = report
            .sections
            .iter()
            .flat_map(|section| &section.items)
            .map(|item| item.line.as_str())
            .collect();
        assert!(
            lines
                .iter()
                .any(|line| line.contains("rotate them in the vault"))
        );
        assert!(!lines.iter().any(|line| line.contains("PRIVATE KEY")));
    }

    #[test]
    fn budget_truncation_names_sections_that_did_not_fit() {
        let corpus: Vec<PrimerCandidate> = (0..30)
            .map(|index| {
                candidate(
                    index,
                    "procedural",
                    "rule",
                    &format!(
                        "Always run verification lane {index} before merging subsystem {index} changes."
                    ),
                )
            })
            .collect();
        let tight = assemble_primer(&corpus, None, &settings(200), 7);
        assert_eq!(
            tight.meta.budget_truncated_sections,
            vec!["rules".to_owned()],
            "thirty rules cannot fit a 200-token rules quota"
        );
        assert!(tight.sections[0].items.len() < corpus.len());
        let wide = assemble_primer(&corpus, None, &settings(100_000), 7);
        assert!(
            wide.meta.budget_truncated_sections.is_empty(),
            "a budget that fits every rule truncates nothing"
        );
        assert_eq!(wide.sections[0].items.len(), corpus.len());
        assert!(
            serde_json::to_string(&tight)
                .is_ok_and(|json| !json.contains("budget_truncated_sections")),
            "truncation detail stays out of the cached primer bytes"
        );
    }

    #[test]
    fn superseded_decisions_are_excluded() {
        let mut corpus = corpus();
        for candidate in &mut corpus {
            if candidate.kind == "decision" && candidate.memory_id.ends_with("21") {
                candidate.superseded = true;
            }
        }
        let report = assemble_primer(&corpus, None, &settings(100_000), 7);
        assert!(
            !report.sections[2]
                .items
                .iter()
                .any(|item| item.memory_id.ends_with("21")),
            "superseded decision chain links never render"
        );
    }

    #[test]
    fn markdown_rendering_is_provenance_suffixed_and_stable() {
        let corpus = corpus();
        let report = assemble_primer(&corpus, None, &settings(600), 7);
        let rendered = report.rendered_markdown.as_deref().expect("markdown");
        assert!(rendered.starts_with("# Workspace Primer\n"));
        assert!(rendered.contains("## Rules"));
        assert!(
            rendered
                .lines()
                .filter(|l| l.starts_with("- "))
                .all(|line| { line.trim_end().ends_with(']') && line.contains("[mem_") })
        );
        // Short ref shape.
        assert_eq!(
            primer_short_memory_ref("mem_01HQ3K5ZABCDEFGH"),
            "mem_01HQ3K5Z"
        );
    }

    // --- DB-backed cache tests -------------------------------------------

    fn wrapper_test_db() -> (crate::db::DbConnection, String) {
        let connection = crate::db::DbConnection::open_memory().expect("open in-memory db");
        connection.migrate().expect("migrate");
        let workspace_id = format!("wsp_{:026}", 9);
        connection
            .insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: "/primer-test".to_owned(),
                    name: Some("primer-test".to_owned()),
                },
            )
            .expect("insert workspace");
        (connection, workspace_id)
    }

    fn insert_rule(connection: &crate::db::DbConnection, workspace_id: &str, id: u32) {
        connection
            .insert_memory(
                &format!("mem_{id:026}"),
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: format!("Primer cache rule {id:02}: run verify before pushing."),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: Some("test://primer".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: vec!["primer-test".to_owned()],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .expect("insert memory");
    }

    #[test]
    fn cache_hit_is_byte_identical_and_generation_invalidates() {
        let (connection, workspace_id) = wrapper_test_db();
        insert_rule(&connection, &workspace_id, 1);
        let settings = settings(600);

        let cold =
            run_primer_with_global_lane(&connection, &workspace_id, &settings, false, true, None)
                .expect("cold run");
        assert!(!cold.cache_hit);
        assert!(
            cold.degraded
                .iter()
                .any(|entry| entry.code == PRIMER_CACHE_COLD_CODE)
        );

        let warm =
            run_primer_with_global_lane(&connection, &workspace_id, &settings, false, true, None)
                .expect("warm run");
        assert!(warm.cache_hit);
        // Byte identity everywhere except the response-time cache flag.
        let mut warm_normalized = warm.clone();
        warm_normalized.cache_hit = false;
        assert_eq!(warm_normalized, cold);
        assert_eq!(warm.rendered_markdown, cold.rendered_markdown);

        // --refresh forces re-assembly and still matches the cold bytes.
        let refreshed =
            run_primer_with_global_lane(&connection, &workspace_id, &settings, true, true, None)
                .expect("refresh run");
        assert!(!refreshed.cache_hit);
        assert_eq!(refreshed.sections, cold.sections);

        // A DB generation advance invalidates: the next run is cold again
        // and sees the new memory.
        insert_rule(&connection, &workspace_id, 2);
        let after_write =
            run_primer_with_global_lane(&connection, &workspace_id, &settings, false, true, None)
                .expect("post-write run");
        assert!(!after_write.cache_hit);
        assert!(after_write.db_generation > cold.db_generation);
        assert!(
            after_write.sections[0]
                .items
                .iter()
                .any(|item| item.memory_id.ends_with("02")),
            "new memory appears after invalidation"
        );
    }

    fn insert_centrality_snapshot(
        connection: &crate::db::DbConnection,
        workspace_id: &str,
        version: u32,
        nodes: serde_json::Value,
    ) -> String {
        let node_count = u32::try_from(nodes.as_array().expect("nodes array").len())
            .expect("fixture node count");
        let metrics_json = serde_json::json!({ "graph": { "nodes": nodes } }).to_string();
        let mut content_hash = blake3::Hasher::new();
        content_hash.update(b"memory_links\0");
        content_hash.update(metrics_json.as_bytes());
        let snapshot_id = format!("gsnap_{version:025}");
        connection
            .insert_graph_snapshot(
                &snapshot_id,
                &crate::db::CreateGraphSnapshotInput {
                    workspace_id: workspace_id.to_owned(),
                    snapshot_version: version,
                    schema_version: "ee.graph.snapshot.v1".to_owned(),
                    graph_type: GraphSnapshotType::MemoryLinks,
                    node_count,
                    edge_count: 0,
                    metrics_json,
                    content_hash: format!("blake3:{}", content_hash.finalize().to_hex()),
                    source_generation: 0,
                    expires_at: None,
                },
            )
            .expect("insert centrality snapshot");
        snapshot_id
    }

    fn centrality_nodes(first_authority: f64, second_authority: f64) -> serde_json::Value {
        serde_json::json!([
            { "memoryId": format!("mem_{:026}", 1), "authority": first_authority, "betweenness": 0.1 },
            { "memoryId": format!("mem_{:026}", 2), "authority": second_authority, "betweenness": 0.2 }
        ])
    }

    #[test]
    fn graph_refresh_and_replacement_invalidate_cache_without_memory_writes() {
        let (connection, workspace_id) = wrapper_test_db();
        insert_rule(&connection, &workspace_id, 1);
        insert_rule(&connection, &workspace_id, 2);
        let settings = settings(600);
        let run = || {
            run_primer_with_global_lane(&connection, &workspace_id, &settings, false, true, None)
                .expect("primer run")
        };
        let missing = run();
        assert!(!missing.cache_hit);
        assert!(
            missing
                .degraded
                .iter()
                .any(|entry| entry.code == PRIMER_GRAPH_UNAVAILABLE_CODE)
        );
        assert_eq!(
            missing.sections[0].items[0].memory_id,
            format!("mem_{:026}", 1)
        );
        assert!(run().cache_hit);

        insert_centrality_snapshot(&connection, &workspace_id, 1, centrality_nodes(0.1, 0.9));
        let repaired = run();
        assert_eq!(repaired.db_generation, missing.db_generation);
        assert!(
            !repaired.cache_hit,
            "a completed graph repair must invalidate the unavailable cache"
        );
        assert!(
            !repaired
                .degraded
                .iter()
                .any(|entry| entry.code == PRIMER_GRAPH_UNAVAILABLE_CODE)
        );
        assert_eq!(
            repaired.sections[0].items[0].memory_id,
            format!("mem_{:026}", 2)
        );
        let mut warm = run();
        assert!(warm.cache_hit);
        warm.cache_hit = false;
        assert_eq!(
            warm, repaired,
            "the same observed graph still reuses identical cached bytes"
        );

        insert_centrality_snapshot(&connection, &workspace_id, 2, centrality_nodes(0.9, 0.1));
        let replaced = run();
        assert_eq!(replaced.db_generation, missing.db_generation);
        assert!(
            !replaced.cache_hit,
            "a new graph at the same source count must replace cached rankings"
        );
        assert_eq!(
            replaced.sections[0].items[0].memory_id,
            format!("mem_{:026}", 1)
        );
        assert!(run().cache_hit);
    }

    #[test]
    fn invalidated_latest_graph_withholds_cached_scores_and_load_bearing_items() {
        let (connection, workspace_id) = wrapper_test_db();
        for id in 1..=3 {
            insert_rule(&connection, &workspace_id, id);
        }
        connection
            .execute_raw(&format!(
                "UPDATE memories SET level = 'semantic', kind = 'fact' WHERE id = 'mem_{:026}'",
                3
            ))
            .expect("make a load-bearing fact");
        let settings = settings(600);
        let run = || {
            run_primer_with_global_lane(&connection, &workspace_id, &settings, false, true, None)
                .expect("primer run")
        };
        insert_centrality_snapshot(&connection, &workspace_id, 1, centrality_nodes(0.8, 0.1));
        let mut nodes = centrality_nodes(0.1, 0.9);
        nodes
            .as_array_mut()
            .expect("nodes array")
            .push(serde_json::json!({
                "memoryId": format!("mem_{:026}", 3), "authority": 0.8, "betweenness": 0.5
            }));
        let snapshot_id = insert_centrality_snapshot(&connection, &workspace_id, 2, nodes);
        let ready = run();
        assert_eq!(
            ready.sections[0].items[0].memory_id,
            format!("mem_{:026}", 2)
        );
        assert_eq!(ready.sections[3].items.len(), 1);
        assert_eq!(
            ready.sections[3].items[0].memory_id,
            format!("mem_{:026}", 3)
        );
        assert!(run().cache_hit);

        for status in [
            GraphSnapshotStatus::Stale,
            GraphSnapshotStatus::Invalid,
            GraphSnapshotStatus::Archived,
        ] {
            assert!(
                connection
                    .update_graph_snapshot_status(&snapshot_id, status)
                    .expect("invalidate graph")
            );
            let unavailable = run();
            assert_eq!(unavailable.db_generation, ready.db_generation);
            assert!(
                !unavailable.cache_hit,
                "graph status {status} must invalidate the cache"
            );
            assert!(
                unavailable
                    .degraded
                    .iter()
                    .any(|entry| entry.code == PRIMER_GRAPH_UNAVAILABLE_CODE)
            );
            assert_eq!(
                unavailable.sections[0].items[0].memory_id,
                format!("mem_{:026}", 1)
            );
            assert!(
                unavailable.sections[3].items.is_empty(),
                "invalidating the latest snapshot must not resurrect an older valid graph"
            );
        }
    }

    #[test]
    fn malformed_graph_bytes_cannot_reuse_a_cached_valid_snapshot() {
        let (connection, workspace_id) = wrapper_test_db();
        insert_rule(&connection, &workspace_id, 1);
        insert_rule(&connection, &workspace_id, 2);
        let snapshot_id =
            insert_centrality_snapshot(&connection, &workspace_id, 1, centrality_nodes(0.1, 0.9));
        let settings = settings(600);
        let run = || {
            run_primer_with_global_lane(&connection, &workspace_id, &settings, false, true, None)
                .expect("primer run")
        };
        let ready = run();
        assert_eq!(
            ready.sections[0].items[0].memory_id,
            format!("mem_{:026}", 2)
        );
        assert!(run().cache_hit);
        // Keep identity, status, count and declared content hash unchanged.
        // The cache must observe the actual bytes, including corruption.
        connection
            .execute_raw(&format!(
                "UPDATE graph_snapshots SET metrics_json = '{{' WHERE id = '{snapshot_id}'"
            ))
            .expect("corrupt snapshot payload");
        let unavailable = run();
        assert_eq!(unavailable.db_generation, ready.db_generation);
        assert!(!unavailable.cache_hit);
        assert!(
            unavailable
                .degraded
                .iter()
                .any(|entry| entry.code == PRIMER_GRAPH_UNAVAILABLE_CODE)
        );
        assert_eq!(
            unavailable.sections[0].items[0].memory_id,
            format!("mem_{:026}", 1)
        );
    }

    #[test]
    fn persisted_centrality_distinguishes_measured_zero_empty_and_unavailable() {
        let (connection, workspace_id) = wrapper_test_db();
        let (missing, missing_hash) =
            load_persisted_centrality(&connection, &workspace_id).expect("missing snapshot");
        assert!(missing.is_none());
        insert_centrality_snapshot(&connection, &workspace_id, 1, serde_json::json!([]));
        let (empty, empty_hash) =
            load_persisted_centrality(&connection, &workspace_id).expect("empty snapshot");
        assert_eq!(empty, Some(Vec::new()));
        assert_ne!(empty_hash, missing_hash);

        let snapshot_id =
            insert_centrality_snapshot(&connection, &workspace_id, 2, centrality_nodes(0.0, 0.0));
        let snapshot = connection
            .get_graph_snapshot(&snapshot_id)
            .expect("read graph")
            .expect("snapshot exists");
        let measured = persisted_centrality_rows(&snapshot).expect("zero is a measured score");
        assert_eq!(measured.len(), 2);
        assert_eq!(measured[0].authority, 0.0);
        let original: serde_json::Value =
            serde_json::from_str(&snapshot.metrics_json).expect("metrics JSON");
        for (path, value) in [
            ("/graph/nodes/0/authority", serde_json::Value::Null),
            (
                "/graph/nodes/0/betweenness",
                serde_json::json!("not a number"),
            ),
            ("/graph/nodes/0/authority", serde_json::json!(-0.1)),
            ("/graph/nodes/0/memoryId", serde_json::json!("")),
            (
                "/graph/nodes/1/memoryId",
                original["graph"]["nodes"][0]["memoryId"].clone(),
            ),
        ] {
            let mut metrics = original.clone();
            *metrics.pointer_mut(path).expect("fixture field") = value;
            let mut corrupt = snapshot.clone();
            corrupt.metrics_json = metrics.to_string();
            assert!(
                persisted_centrality_rows(&corrupt).is_none(),
                "invalid consumed graph field {path} must not become a measured zero"
            );
        }
        let mut partial = original.clone();
        partial["centrality"] = serde_json::json!({
            "algorithmStatus": { "hits": "timed_out", "betweenness": "computed" }
        });
        let mut corrupt = snapshot.clone();
        corrupt.metrics_json = partial.to_string();
        assert!(persisted_centrality_rows(&corrupt).is_none());
        corrupt = snapshot.clone();
        corrupt.node_count += 1;
        assert!(persisted_centrality_rows(&corrupt).is_none());
        let mut contradictory = original.clone();
        contradictory["nodes"] = serde_json::json!([]);
        corrupt.metrics_json = contradictory.to_string();
        corrupt.node_count = snapshot.node_count;
        assert!(persisted_centrality_rows(&corrupt).is_none());
    }

    // ===== global-lane tests (bd-1bfwa.3 slice B) =====

    #[test]
    fn merge_global_candidates_dedupes_workspace_wins_and_labels_lane() {
        let mut candidates = vec![candidate(1, "procedural", "rule", "shared rule content")];
        let rows = vec![
            global_row(1, "shared rule content", Some("ee-mem://ws_a/mem_1")),
            global_row(2, "unique global rule", None),
        ];
        merge_global_candidates(&mut candidates, &rows);

        assert_eq!(
            candidates.len(),
            2,
            "exact-content twin resolves workspace-wins"
        );
        let merged = &candidates[1];
        assert!(merged.global_lane);
        assert!(!merged.superseded);
        assert_eq!(merged.content, "unique global rule");
        assert_eq!(
            merged.provenance_uri.as_deref(),
            Some(format!("ee-mem://ws_global/{}", merged.memory_id).as_str()),
            "rows without provenance get their canonical global-store address"
        );
    }

    /// bd-1bfwa.4 precedence-determinism property: for arbitrary
    /// overlapping workspace/global pools, the workspace row always wins an
    /// exact-content twin, tombstoned rows never enter, and the merged
    /// output is byte-identical regardless of global-row insertion order.
    #[test]
    fn merge_global_candidates_precedence_is_order_independent() {
        use proptest::prelude::*;
        let mut runner =
            proptest::test_runner::TestRunner::new(proptest::test_runner::Config::with_cases(64));
        let strategy = (
            proptest::collection::vec(0u32..12, 0..6),
            proptest::collection::vec((0u32..12, proptest::bool::ANY), 0..8),
            proptest::collection::vec(proptest::num::usize::ANY, 0..8),
        );
        runner
            .run(&strategy, |(workspace_ids, global_specs, shuffle_seed)| {
                let base: Vec<PrimerCandidate> = workspace_ids
                    .iter()
                    .map(|id| candidate(*id, "procedural", "rule", &format!("content {id}")))
                    .collect();
                // Ids are unique in a real store (primary key); dedupe the
                // generated specs the same way (last spec wins).
                let unique_specs: std::collections::BTreeMap<u32, bool> =
                    global_specs.iter().copied().collect();
                let mut rows: Vec<crate::db::StoredMemory> = unique_specs
                    .iter()
                    .map(|(id, tombstoned)| {
                        let mut row = global_row(*id, &format!("content {id}"), None);
                        if *tombstoned {
                            row.tombstoned_at = Some("2026-06-03T00:00:00Z".to_owned());
                        }
                        row
                    })
                    .collect();

                let mut in_given_order = base.clone();
                merge_global_candidates(&mut in_given_order, &rows);

                // Deterministic shuffle from the seed vector.
                for (index, seed) in shuffle_seed.iter().enumerate() {
                    let row_count = rows.len();
                    if row_count > 1 {
                        let swap = seed % row_count;
                        rows.swap(index % row_count, swap);
                    }
                }
                let mut in_shuffled_order = base.clone();
                merge_global_candidates(&mut in_shuffled_order, &rows);

                prop_assert_eq!(
                    &in_given_order,
                    &in_shuffled_order,
                    "merge output must not depend on global-row order"
                );

                let workspace_content: std::collections::BTreeSet<&str> =
                    base.iter().map(|c| c.content.as_str()).collect();
                for merged in &in_given_order {
                    if merged.global_lane {
                        prop_assert!(
                            !workspace_content.contains(merged.content.as_str()),
                            "workspace twin must win over the global row"
                        );
                    }
                }
                let lane_count = in_given_order.iter().filter(|c| c.global_lane).count();
                let expected: std::collections::BTreeSet<u32> = unique_specs
                    .iter()
                    .filter(|(id, tombstoned)| !*tombstoned && !workspace_ids.contains(id))
                    .map(|(id, _)| *id)
                    .collect();
                prop_assert_eq!(
                    lane_count,
                    expected.len(),
                    "every live, non-twin global row enters exactly once"
                );
                Ok(())
            })
            .expect("precedence property holds");
    }

    #[test]
    fn merge_global_candidates_skips_tombstoned_rows() {
        let mut candidates = vec![candidate(1, "procedural", "rule", "workspace rule")];
        let mut tombstoned = global_row(3, "dead global rule", None);
        tombstoned.tombstoned_at = Some("2026-06-03T00:00:00Z".to_owned());
        merge_global_candidates(&mut candidates, &[tombstoned]);
        assert_eq!(
            candidates.len(),
            1,
            "tombstoned global rows never enter the pool"
        );
    }

    #[test]
    fn global_lane_items_carry_global_store_provenance_source() {
        let mut lane_candidate = candidate(7, "procedural", "rule", "global content");
        lane_candidate.global_lane = true;
        let item = render_item(&lane_candidate, false);
        assert_eq!(item.provenance.len(), 1);
        assert_eq!(item.provenance[0].source_type, "global_store");

        let workspace_item = render_item(&candidate(8, "procedural", "rule", "local"), false);
        assert_eq!(
            workspace_item.provenance[0].source_type,
            "memory_provenance"
        );
    }

    #[test]
    fn global_store_lane_hash_is_order_independent_and_content_bound() {
        let row_a = global_row(1, "a", None);
        let row_b = global_row(2, "b", None);
        let forward = global_store_lane_hash(&[row_a.clone(), row_b.clone()], None);
        let reversed = global_store_lane_hash(&[row_b.clone(), row_a.clone()], None);
        assert_eq!(forward, reversed, "hash must not depend on row order");

        let mut touched = row_b;
        touched.updated_at = "2026-06-09T00:00:00Z".to_owned();
        let shifted = global_store_lane_hash(&[row_a, touched], None);
        assert_ne!(forward, shifted, "updated_at changes must change the hash");
    }

    #[test]
    fn global_store_lane_hash_binds_unavailable_diagnostics() {
        let mut degraded = PrimerDegradation {
            code: "scope_metadata_unavailable".to_owned(),
            severity: "low".to_owned(),
            message: "global store needs migration".to_owned(),
            repair: Some("ee doctor --json".to_owned()),
        };
        let migration = global_store_lane_hash(&[], Some(&degraded));
        assert_ne!(migration, global_store_lane_hash(&[], None));
        degraded.message = "global store could not be read".to_owned();
        assert_ne!(migration, global_store_lane_hash(&[], Some(&degraded)));
        let unreadable = global_store_lane_hash(&[], Some(&degraded));
        degraded.repair = None;
        assert_ne!(unreadable, global_store_lane_hash(&[], Some(&degraded)));
    }

    #[test]
    fn global_rules_compete_in_the_rules_section() {
        let mut candidates = vec![candidate(1, "procedural", "rule", "workspace rule text")];
        merge_global_candidates(
            &mut candidates,
            &[global_row(
                2,
                "global rule text",
                Some("ee-mem://ws_a/mem_2"),
            )],
        );
        let report = assemble_primer(&candidates, None, &settings(600), 1);
        let rules = &report.sections[0];
        assert_eq!(rules.name, "rules");
        assert_eq!(rules.items.len(), 2, "global rule competes inside rules");
        assert!(
            rules.items.iter().any(|item| item
                .provenance
                .first()
                .is_some_and(|p| p.source_type == "global_store")),
            "the lane label survives assembly"
        );
    }
}
