#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Command, Output},
    str::FromStr,
};

use chrono::{DateTime, Duration, Utc};
use ee::models::{MemoryId, ProvenanceUri, RedactionLevel, UnitScore};
use ee::obs::strip_volatile_fields;
use ee::pack::{
    ArenaMode, ContextPackProfile, DEFAULT_MMR_RELEVANCE_WEIGHT, PackAssemblyOptions,
    PackCandidate, PackCandidateInput, PackDraft, PackProvenance, PackSection, TokenBudget,
    assemble_draft, assemble_draft_with_profile_and_options_seeded,
};
use ee::runtime::determinism::Deterministic;
use ee::search::parse_search_query;
use proptest::prelude::*;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const REGRESSION_FIXTURE_SCHEMA: &str = "ee.proptest.regression.v1";
const REGRESSION_FIXTURE_CAPTURED_AT: &str = "1970-01-01T00:00:00Z";
const REGRESSION_FIXTURE_DIR: &str = "tests/fixtures/proptest_regressions";
const PROPTEST_RUN_EVENT_SCHEMA: &str = "ee.test_event.v1";
const PROPTEST_RUN_EVENT_KIND: &str = "proptest_run";
const PROPTEST_AXIS_COUNT: usize = 6;

fn section_for(index: usize) -> PackSection {
    match index % 5 {
        0 => PackSection::ProceduralRules,
        1 => PackSection::Decisions,
        2 => PackSection::Failures,
        3 => PackSection::Evidence,
        _ => PackSection::Artifacts,
    }
}

fn memory_id(index: usize) -> MemoryId {
    MemoryId::from_uuid(Uuid::from_u128(index as u128 + 1))
}

fn unit_score(raw: u16) -> Result<UnitScore, String> {
    UnitScore::parse(f32::from(raw) / 1000.0).map_err(|error| format!("{error:?}"))
}

fn provenance(index: usize) -> Result<PackProvenance, String> {
    let uri = ProvenanceUri::from_str(&format!("file://property-pack-{index}.md#L1"))
        .map_err(|error| format!("{error:?}"))?;
    PackProvenance::new(uri, "property evidence").map_err(|error| format!("{error:?}"))
}

fn candidate_from_spec(
    index: usize,
    tokens: u32,
    relevance: u16,
    utility: u16,
    content_shape: u8,
) -> Result<PackCandidate, String> {
    let content = match content_shape % 4 {
        0 => "Shared property-test memory content.".to_string(),
        1 => format!("Property-test memory content {index}."),
        2 => format!("Property-test memory references /tmp/ee-pack-{index}/target/debug."),
        _ => format!("Property-test credential placeholder password=redact-me-{index}."),
    };
    PackCandidate::new(PackCandidateInput {
        memory_id: memory_id(index),
        section: section_for(index),
        content,
        estimated_tokens: tokens,
        relevance: unit_score(relevance)?,
        utility: unit_score(utility)?,
        provenance: vec![provenance(index)?],
        why: format!("Property-test candidate {index} matches the query."),
    })
    .map_err(|error| format!("{error:?}"))
}

fn candidates_from_specs(specs: Vec<(u32, u16, u16, u8)>) -> Result<Vec<PackCandidate>, String> {
    let mut candidates = Vec::with_capacity(specs.len());
    for (index, (tokens, relevance, utility, content_shape)) in specs.into_iter().enumerate() {
        candidates.push(candidate_from_spec(
            index,
            tokens,
            relevance,
            utility,
            content_shape,
        )?);
    }
    Ok(candidates)
}

fn candidate_specs() -> impl Strategy<Value = Vec<(u32, u16, u16, u8)>> {
    prop::collection::vec((1_u32..=250, 0_u16..=1000, 0_u16..=1000, 0_u8..=7), 0..32)
}

fn profile_for(raw: u8) -> ContextPackProfile {
    match raw % 4 {
        0 => ContextPackProfile::Compact,
        1 => ContextPackProfile::Balanced,
        2 => ContextPackProfile::Thorough,
        _ => ContextPackProfile::Submodular,
    }
}

fn redaction_level_for(raw: usize) -> RedactionLevel {
    RedactionLevel::all()[raw % RedactionLevel::all().len()]
}

/// bd-rvrj2 / bd-j3reo: each workspace gets its own ee data dir, so a verdict
/// never depends on the model or global store the host holds. Every workspace
/// in this file is a TempDir, so the data dir goes INSIDE it and is removed
/// with it; a sibling path would outlive the TempDir and leak. The helper
/// module is declared once, in tests/suites/integration_property.rs.
fn ee_command(workspace: &Path) -> Result<Command, String> {
    super::isolated_ee::isolated_ee_command(&workspace.join(".isolated-ee-data"))
}

fn run_ee(workspace: &Path, args: &[String]) -> Result<Output, String> {
    ee_command(workspace)?
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

/// Why an `ee` spawn did not yield output (bd-gjj6t).
///
/// A command cancelled by its own wall-clock deadline did not complete: it says
/// nothing about the property under test, so it must never count as a pass or
/// as a determinism failure. Every other failure stays an ordinary failure.
#[derive(Debug)]
enum EeFailure {
    DidNotComplete(String),
    Failed(String),
}

impl From<String> for EeFailure {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// The one admissible "did not complete" state: a non-zero exit code AND an
/// `ee.error.v2` envelope on stdout AND `error.code == "cancelled"` AND
/// `error.details.cancelKind == "deadline"`. The message text is never read.
/// A zero exit, a signal (no exit code), any other code or cancel kind, or
/// unparseable output is not it.
fn is_deadline_cancellation(exit_code: Option<i32>, stdout: &str) -> bool {
    if !exit_code.is_some_and(|code| code != 0) {
        return false;
    }
    let Ok(envelope) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        return false;
    };
    envelope.get("schema").and_then(serde_json::Value::as_str) == Some("ee.error.v2")
        && envelope
            .pointer("/error/code")
            .and_then(serde_json::Value::as_str)
            == Some("cancelled")
        && envelope
            .pointer("/error/details/cancelKind")
            .and_then(serde_json::Value::as_str)
            == Some("deadline")
}

/// Run `ee` and classify a failure. `site` names setup vs measured calls.
fn run_ee_checked(
    workspace: &Path,
    args: &[String],
    context: &str,
    site: &str,
) -> Result<String, EeFailure> {
    let started = std::time::Instant::now();
    let output = run_ee(workspace, args)?;
    let elapsed_ms = started.elapsed().as_millis();
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let report = format!(
            "{site} call `{context}` exit={:?} elapsed_ms={elapsed_ms} stdout={} stderr={}",
            output.status.code(),
            stdout,
            String::from_utf8_lossy(&output.stderr)
        );
        return Err(if is_deadline_cancellation(output.status.code(), &stdout) {
            EeFailure::DidNotComplete(report)
        } else {
            EeFailure::Failed(format!("{context} failed: {report}"))
        });
    }
    String::from_utf8(output.stdout)
        .map_err(|error| EeFailure::Failed(format!("{context}: stdout not UTF-8: {error}")))
}

fn init_cli_workspace(workspace: &Path) -> Result<(), EeFailure> {
    run_ee_checked(
        workspace,
        &["init".to_string(), "--json".to_string()],
        "ee init",
        "setup",
    )
    .map(|_| ())
}

fn remember_cli_memory(workspace: &Path, content: &str) -> Result<(), EeFailure> {
    run_ee_checked(
        workspace,
        &[
            "remember".to_string(),
            content.to_string(),
            "--level".to_string(),
            "procedural".to_string(),
            "--kind".to_string(),
            "rule".to_string(),
            "--json".to_string(),
        ],
        "ee remember",
        "setup",
    )
    .map(|_| ())
}

fn context_memory_content(index: usize, content_shape: u8) -> String {
    match content_shape % 4 {
        0 => format!("Run cargo fmt before release candidate {index}."),
        1 => format!("Database index rebuild finished before release candidate {index}."),
        2 => format!("Context pack failure {index}: stale index was repaired deterministically."),
        _ => format!("Agent handoff decision {index}: preserve provenance before pack assembly."),
    }
}

fn write_context_config(
    workspace: &Path,
    read_pool_size: u64,
    pin_snapshot: bool,
) -> Result<(), String> {
    let ee_dir = workspace.join(".ee");
    fs::create_dir_all(&ee_dir).map_err(|error| format!("create {}: {error}", ee_dir.display()))?;
    let config = format!(
        "[storage.read_pool]\nsize = {read_pool_size}\nidle_timeout_seconds = 30\npin_snapshot = {pin_snapshot}\n\n[graph.feature.ppr]\nenabled = false\n\n[graph.feature.pack_dna]\nenabled = false\n\n[graph.feature.proximity]\nenabled = false\n"
    );
    let path = ee_dir.join("config.toml");
    fs::write(&path, config).map_err(|error| format!("write {}: {error}", path.display()))
}

fn setup_context_tuple_workspace(
    workspace: &Path,
    memory_shapes: &[u8],
    read_pool_size: u64,
    pin_snapshot: bool,
) -> Result<(), EeFailure> {
    init_cli_workspace(workspace)?;
    write_context_config(workspace, read_pool_size, pin_snapshot)?;
    for (index, content_shape) in memory_shapes.iter().enumerate() {
        remember_cli_memory(workspace, &context_memory_content(index, *content_shape))?;
    }
    Ok(())
}

fn copy_dir_all(source: &Path, destination: &Path) -> Result<(), String> {
    fs::create_dir_all(destination)
        .map_err(|error| format!("create {}: {error}", destination.display()))?;
    for entry in
        fs::read_dir(source).map_err(|error| format!("read {}: {error}", source.display()))?
    {
        let entry = entry.map_err(|error| format!("read {} entry: {error}", source.display()))?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let metadata = fs::symlink_metadata(&source_path)
            .map_err(|error| format!("metadata {}: {error}", source_path.display()))?;
        if metadata.file_type().is_symlink() {
            return Err(format!(
                "refusing to copy symlinked context tuple fixture path {}",
                source_path.display()
            ));
        }
        if metadata.is_dir() {
            copy_dir_all(&source_path, &destination_path)?;
        } else if metadata.is_file() {
            fs::copy(&source_path, &destination_path).map_err(|error| {
                format!(
                    "copy {} to {}: {error}",
                    source_path.display(),
                    destination_path.display()
                )
            })?;
        }
    }
    Ok(())
}

fn context_query_for(raw: u8) -> &'static str {
    match raw % 4 {
        0 => "prepare release",
        1 => "database index release",
        2 => "stale index repair",
        _ => "agent handoff provenance",
    }
}

fn context_cli_args(
    query: &str,
    profile: ContextPackProfile,
    max_tokens: u32,
    candidate_pool: u32,
    no_coverage_fill: bool,
    no_rendered_text: bool,
    no_skipped: bool,
    no_meta: bool,
) -> Vec<String> {
    // `ee pack` (the surface that replaced the removed `ee context` command)
    // does not expose a `--redaction` flag, so the redaction axis is no longer
    // varied through the CLI here.
    let mut args = vec![
        "pack".to_string(),
        query.to_string(),
        "--max-tokens".to_string(),
        max_tokens.to_string(),
        "--candidate-pool".to_string(),
        candidate_pool.to_string(),
        "--profile".to_string(),
        profile.as_str().to_string(),
        // All three calls decide validity and recency at the same instant,
        // after the last fixture memory was committed.
        "--as-of".to_string(),
        Utc::now().to_rfc3339(),
        "--json".to_string(),
    ];
    if no_coverage_fill {
        args.push("--no-coverage-fill".to_string());
    }
    if no_rendered_text {
        args.push("--no-rendered-text".to_string());
    }
    if no_skipped {
        args.push("--no-skipped".to_string());
    }
    if no_meta {
        args.push("--no-meta".to_string());
    }
    args
}

fn args_with_copied_store(args: &[String], copied_workspace: &Path) -> Vec<String> {
    let mut copied_args = args.to_vec();
    copied_args.push("--database".to_string());
    copied_args.push(
        copied_workspace
            .join(".ee")
            .join("ee.db")
            .display()
            .to_string(),
    );
    copied_args.push("--index-dir".to_string());
    copied_args.push(
        copied_workspace
            .join(".ee")
            .join("index")
            .display()
            .to_string(),
    );
    copied_args
}

fn canonicalize_json(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonicalize_json).collect())
        }
        serde_json::Value::Object(object) => {
            let mut entries = object.into_iter().collect::<Vec<_>>();
            entries.sort_by(|(left, _), (right, _)| left.cmp(right));
            let mut sorted = serde_json::Map::new();
            for (key, value) in entries {
                sorted.insert(key, canonicalize_json(value));
            }
            serde_json::Value::Object(sorted)
        }
        other => other,
    }
}

fn context_canonical_json_bytes(workspace: &Path, args: &[String]) -> Result<Vec<u8>, EeFailure> {
    let stdout = run_ee_checked(workspace, args, "ee context", "measured")?;
    let mut value: serde_json::Value = serde_json::from_str(&stdout)
        .map_err(|error| format!("context stdout not JSON: {error}"))?;
    // Independent stores allocate their own IDs for the same canonical pack.
    let id = value
        .pointer_mut("/data/ledgerPackId")
        .ok_or_else(|| "persisting pack must return a ledger ID".to_owned())?;
    id.as_str()
        .ok_or_else(|| "ledger ID must be a string".to_owned())?
        .parse::<ee::models::PackId>()
        .map_err(|error| format!("invalid ledger ID: {error}"))?;
    *id = serde_json::json!("[PACK_ID]");
    strip_volatile_fields(&mut value);
    // bd-j3reo / bd-4w1up: strip_volatile_fields does not apply the registered
    // timing channel (src/obs/volatile_fields.rs, bd-8ig10). The wall-clock
    // degradation is appended after pack.hash is computed and carries the
    // measured milliseconds into degraded[] and the rendered pack.text. The
    // shared envelope helper drops it and fails, rather than passing silently,
    // when an entry survives or a bullet is left behind. SLO measurements were
    // already normalized by strip_volatile_fields above.
    let timing = ee::obs::normalize_pack_envelope_timing(&mut value)?;
    if timing.timing_entries_dropped != usize::from(timing.timing_entries_present) {
        return Err(EeFailure::Failed(format!(
            "context envelope must carry at most one timing entry and drop exactly it: {timing:?}"
        )));
    }
    let value = canonicalize_json(value);
    serde_json::to_vec(&value).map_err(|error| EeFailure::Failed(error.to_string()))
}

fn pack_options() -> impl Strategy<Value = PackAssemblyOptions> {
    (
        any::<bool>(),
        any::<bool>(),
        0_usize..RedactionLevel::all().len(),
    )
        .prop_map(
            |(include_coverage_fill, output_redaction_enabled, redaction_level_raw)| {
                PackAssemblyOptions {
                    include_coverage_fill,
                    include_anti_pattern_first: true,
                    output_redaction_enabled,
                    redaction_level: redaction_level_for(redaction_level_raw),
                    lod_budget_shares: None,
                    mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
                    relevance_floor: None,
                    arena_mode: ArenaMode::Disabled,
                }
            },
        )
}

fn determinism_seed() -> impl Strategy<Value = u64> {
    prop_oneof![
        Just(0),
        Just(1),
        Just(42),
        Just(0xdead_beef),
        Just(u64::MAX),
        any::<u64>(),
    ]
}

fn deterministic_reordered<T>(mut values: Vec<T>, seed: u64) -> Vec<T> {
    let mut indexed = values.drain(..).enumerate().collect::<Vec<_>>();
    indexed.sort_by_key(|(index, _)| stable_test_word(seed ^ *index as u64));
    indexed.into_iter().map(|(_, value)| value).collect()
}

fn stable_test_word(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

fn draft_bytes(draft: &PackDraft) -> Vec<u8> {
    format!("{draft:#?}").into_bytes()
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
struct DeterminismRegressionFixture {
    schema: String,
    captured_at: String,
    last_verified_at: String,
    seed: u64,
    input: serde_json::Value,
    input_hash: String,
    expected_hash: String,
    observed_hash_run1: String,
    observed_hash_run2: String,
    first_diff_byte_offset: usize,
    first_diff_window: DeterminismDiffWindow,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
struct DeterminismDiffWindow {
    expected: String,
    observed: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
struct DeterminismProptestRunEvent {
    schema: String,
    kind: String,
    axes_count: usize,
    cases_sampled: usize,
    cases_passed: usize,
    cases_failed: usize,
    new_regressions: Vec<String>,
    stale_regressions_flagged: Vec<String>,
    elapsed_seconds: f64,
    budget_seconds: f64,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
struct DeterminismRegressionInput {
    workspace_state: String,
    index_state: String,
    config: DeterminismRegressionConfig,
    query: String,
    seed: u64,
    candidate_specs: Vec<DeterminismRegressionCandidateSpec>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
struct DeterminismRegressionConfig {
    profile: String,
    max_tokens: u32,
    include_coverage_fill: bool,
    include_anti_pattern_first: bool,
    output_redaction_enabled: bool,
    redaction_level: String,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Serialize)]
struct DeterminismRegressionCandidateSpec {
    estimated_tokens: u32,
    relevance_raw: u16,
    utility_raw: u16,
    content_shape: u8,
}

fn regression_fixture_for_mismatch(
    seed: u64,
    input: &[u8],
    expected: &[u8],
    observed: &[u8],
) -> Option<DeterminismRegressionFixture> {
    let first_diff_byte_offset = first_diff_byte_offset(expected, observed)?;
    let input_hash = hash_bytes(input);
    Some(DeterminismRegressionFixture {
        schema: REGRESSION_FIXTURE_SCHEMA.to_string(),
        captured_at: REGRESSION_FIXTURE_CAPTURED_AT.to_string(),
        last_verified_at: REGRESSION_FIXTURE_CAPTURED_AT.to_string(),
        seed,
        input: regression_input_payload(input),
        input_hash: input_hash.clone(),
        expected_hash: hash_bytes(expected),
        observed_hash_run1: hash_bytes(expected),
        observed_hash_run2: hash_bytes(observed),
        first_diff_byte_offset,
        first_diff_window: DeterminismDiffWindow {
            expected: diff_window(expected, first_diff_byte_offset),
            observed: diff_window(observed, first_diff_byte_offset),
        },
    })
}

fn regression_input_payload(input: &[u8]) -> serde_json::Value {
    serde_json::from_slice(input).unwrap_or_else(|_| {
        serde_json::json!({
            "raw": String::from_utf8_lossy(input),
            "raw_hex": hex_encode(input),
        })
    })
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn hex_decode(value: &str) -> Result<Vec<u8>, String> {
    if !value.len().is_multiple_of(2) {
        return Err(format!("hex value {value:?} has odd length"));
    }

    let mut output = Vec::with_capacity(value.len() / 2);
    for pair in value.as_bytes().as_chunks::<2>().0 {
        let high = hex_value(pair[0])
            .ok_or_else(|| format!("hex value {value:?} contains non-hex digit"))?;
        let low = hex_value(pair[1])
            .ok_or_else(|| format!("hex value {value:?} contains non-hex digit"))?;
        output.push((high << 4) | low);
    }
    Ok(output)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn regression_input_for_pack_case(
    query: String,
    budget: TokenBudget,
    profile: ContextPackProfile,
    options: PackAssemblyOptions,
    seed: u64,
    specs: &[(u32, u16, u16, u8)],
) -> Result<serde_json::Value, String> {
    let input = DeterminismRegressionInput {
        workspace_state: "synthetic_pack_candidates.v1".to_string(),
        index_state: "derived_from_candidate_specs.v1".to_string(),
        config: DeterminismRegressionConfig {
            profile: format!("{profile:?}"),
            max_tokens: budget.max_tokens(),
            include_coverage_fill: options.include_coverage_fill,
            include_anti_pattern_first: options.include_anti_pattern_first,
            output_redaction_enabled: options.output_redaction_enabled,
            redaction_level: format!("{:?}", options.redaction_level),
        },
        query,
        seed,
        candidate_specs: specs
            .iter()
            .map(
                |(estimated_tokens, relevance_raw, utility_raw, content_shape)| {
                    DeterminismRegressionCandidateSpec {
                        estimated_tokens: *estimated_tokens,
                        relevance_raw: *relevance_raw,
                        utility_raw: *utility_raw,
                        content_shape: *content_shape,
                    }
                },
            )
            .collect(),
    };

    serde_json::to_value(input).map_err(|error| error.to_string())
}

fn regression_fixture_for_pack_case_mismatch(
    query: String,
    budget: TokenBudget,
    profile: ContextPackProfile,
    options: PackAssemblyOptions,
    seed: u64,
    specs: &[(u32, u16, u16, u8)],
    expected: &[u8],
    observed: &[u8],
) -> Result<Option<DeterminismRegressionFixture>, String> {
    let input = regression_input_for_pack_case(query, budget, profile, options, seed, specs)?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    Ok(regression_fixture_for_mismatch(
        seed,
        &input_bytes,
        expected,
        observed,
    ))
}

fn persist_pack_case_regression_if_mismatch(
    dir: &Path,
    query: String,
    budget: TokenBudget,
    profile: ContextPackProfile,
    options: PackAssemblyOptions,
    seed: u64,
    specs: &[(u32, u16, u16, u8)],
    expected: &[u8],
    observed: &[u8],
) -> Result<Option<PathBuf>, String> {
    if expected == observed {
        return Ok(None);
    }
    let fixture = regression_fixture_for_pack_case_mismatch(
        query, budget, profile, options, seed, specs, expected, observed,
    )?
    .ok_or_else(|| "regression fixture mismatch unexpectedly had no byte diff".to_owned())?;
    persist_regression_fixture(dir, &fixture).map(Some)
}

fn parse_regression_redaction_level(value: &str) -> Result<RedactionLevel, String> {
    RedactionLevel::all()
        .iter()
        .copied()
        .find(|level| {
            value.eq_ignore_ascii_case(level.as_str())
                || value.eq_ignore_ascii_case(&format!("{level:?}"))
        })
        .ok_or_else(|| format!("unsupported regression redaction level {value:?}"))
}

fn replay_pack_case_input_bytes(input: &serde_json::Value) -> Result<Vec<u8>, String> {
    let input: DeterminismRegressionInput =
        serde_json::from_value(input.clone()).map_err(|error| error.to_string())?;
    if input.workspace_state != "synthetic_pack_candidates.v1" {
        return Err(format!(
            "unsupported regression workspace_state {:?}",
            input.workspace_state
        ));
    }
    if input.index_state != "derived_from_candidate_specs.v1" {
        return Err(format!(
            "unsupported regression index_state {:?}",
            input.index_state
        ));
    }

    let profile = ContextPackProfile::parse(&input.config.profile)
        .ok_or_else(|| format!("unsupported regression profile {:?}", input.config.profile))?;
    let budget = TokenBudget::new(input.config.max_tokens).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: input.config.include_coverage_fill,
        include_anti_pattern_first: input.config.include_anti_pattern_first,
        output_redaction_enabled: input.config.output_redaction_enabled,
        redaction_level: parse_regression_redaction_level(&input.config.redaction_level)?,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };
    let specs = input
        .candidate_specs
        .iter()
        .map(|spec| {
            (
                spec.estimated_tokens,
                spec.relevance_raw,
                spec.utility_raw,
                spec.content_shape,
            )
        })
        .collect::<Vec<_>>();
    let candidates = candidates_from_specs(specs)?;
    let draft = assemble_draft_with_profile_and_options_seeded(
        profile,
        input.query,
        budget,
        candidates,
        options,
        &Deterministic::from_seed(input.seed),
    )
    .map_err(|error| format!("{error:?}"))?;
    Ok(draft_bytes(&draft))
}

fn verify_regression_fixture_replay(
    fixture: &DeterminismRegressionFixture,
) -> Result<String, String> {
    let replayed = replay_pack_case_input_bytes(&fixture.input)?;
    let replayed_hash = hash_bytes(&replayed);
    if replayed_hash != fixture.expected_hash {
        return Err(format!(
            "fixture {} expected_hash {} does not match replay hash {}",
            fixture.input_hash, fixture.expected_hash, replayed_hash
        ));
    }
    validate_regression_fixture_diff_window(fixture, &replayed)?;
    Ok(replayed_hash)
}

fn validate_regression_fixture_diff_window(
    fixture: &DeterminismRegressionFixture,
    replayed_expected: &[u8],
) -> Result<(), String> {
    if fixture.first_diff_byte_offset > replayed_expected.len() {
        return Err(format!(
            "fixture {} first_diff_byte_offset {} is beyond replayed expected length {}",
            fixture.input_hash,
            fixture.first_diff_byte_offset,
            replayed_expected.len()
        ));
    }

    let expected_window = diff_window(replayed_expected, fixture.first_diff_byte_offset);
    if fixture.first_diff_window.expected != expected_window {
        return Err(format!(
            "fixture {} first_diff_window.expected {:?} does not match replay window {:?}",
            fixture.input_hash, fixture.first_diff_window.expected, expected_window
        ));
    }

    if fixture.first_diff_window.expected == fixture.first_diff_window.observed {
        return Err(format!(
            "fixture {} first_diff_window observed bytes must differ from expected bytes",
            fixture.input_hash
        ));
    }

    Ok(())
}

fn verify_loaded_regression_fixture_replays(dir: &Path) -> Result<Vec<String>, String> {
    let fixtures = load_regression_fixtures(dir)?;
    let mut replay_hashes = Vec::with_capacity(fixtures.len());
    for fixture in &fixtures {
        replay_hashes.push(verify_regression_fixture_replay(fixture)?);
    }
    replay_hashes.sort();
    Ok(replay_hashes)
}

fn regression_fixture_file_name(input_hash: &str) -> Result<String, String> {
    let input_hash_hex = input_hash
        .strip_prefix("blake3:")
        .ok_or_else(|| format!("input_hash {input_hash:?} must start with blake3:"))?;
    if input_hash_hex.len() < 16 {
        return Err(format!(
            "input_hash {input_hash:?} is too short for regression fixture file name"
        ));
    }
    if !input_hash_hex
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(format!(
            "input_hash {input_hash:?} must contain only lowercase hex digits"
        ));
    }
    Ok(format!("{}.json", &input_hash_hex[..16]))
}

fn serialize_regression_fixture(fixture: &DeterminismRegressionFixture) -> Result<String, String> {
    Ok(serde_json::to_string_pretty(fixture).map_err(|error| error.to_string())? + "\n")
}

fn reject_symlinked_regression_fixture_dir(dir: &Path, operation: &str) -> Result<(), String> {
    reject_symlinked_regression_fixture_path_components(dir, operation)?;
    let metadata = fs::symlink_metadata(dir)
        .map_err(|error| format!("metadata {}: {error}", dir.display()))?;
    if metadata.file_type().is_symlink() {
        return Err(format!(
            "{operation} {}: regression fixture directory is a symlink",
            dir.display()
        ));
    }
    Ok(())
}

fn reject_existing_symlinked_regression_fixture_path(
    path: &Path,
    operation: &str,
) -> Result<(), String> {
    reject_symlinked_regression_fixture_path_components(path, operation)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(format!(
            "{operation} {}: regression fixture path is a symlink",
            path.display()
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("metadata {}: {error}", path.display())),
    }
}

fn reject_symlinked_regression_fixture_path_components(
    path: &Path,
    operation: &str,
) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "{operation} {}: regression fixture path traverses symlinked component {}",
                    path.display(),
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                break;
            }
            Err(error) => return Err(format!("metadata {}: {error}", current.display())),
        }
    }
    Ok(())
}

fn persist_regression_fixture(
    dir: &Path,
    fixture: &DeterminismRegressionFixture,
) -> Result<PathBuf, String> {
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;
    validate_regression_fixture_metadata(&file_name, fixture)
        .map_err(|error| format!("refusing to write invalid regression fixture: {error}"))?;
    reject_symlinked_regression_fixture_path_components(dir, "write")?;
    fs::create_dir_all(dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    reject_symlinked_regression_fixture_dir(dir, "write")?;
    let path = dir.join(file_name);
    reject_existing_symlinked_regression_fixture_path(&path, "write")?;
    fs::write(&path, serialize_regression_fixture(fixture)?)
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    Ok(path)
}

fn write_corrupt_regression_fixture_for_test(
    dir: &Path,
    fixture: &DeterminismRegressionFixture,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|error| format!("create {}: {error}", dir.display()))?;
    let path = dir.join(regression_fixture_file_name(&fixture.input_hash)?);
    fs::write(&path, serialize_regression_fixture(fixture)?)
        .map_err(|error| format!("write {}: {error}", path.display()))?;
    Ok(path)
}

fn load_regression_fixtures(dir: &Path) -> Result<Vec<DeterminismRegressionFixture>, String> {
    reject_symlinked_regression_fixture_path_components(dir, "read")?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    reject_symlinked_regression_fixture_dir(dir, "read")?;

    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| format!("read {}: {error}", dir.display()))? {
        let entry = entry.map_err(|error| format!("read {} entry: {error}", dir.display()))?;
        let path = entry.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        reject_existing_symlinked_regression_fixture_path(&path, "read")?;
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("non-utf8 fixture path: {}", path.display()))?
            .to_string();
        let content = fs::read_to_string(&path)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        entries.push((file_name, content));
    }

    parse_regression_fixture_entries(entries)
}

fn parse_regression_fixture_entries(
    mut entries: Vec<(String, String)>,
) -> Result<Vec<DeterminismRegressionFixture>, String> {
    entries.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut fixtures = Vec::with_capacity(entries.len());
    for (file_name, content) in entries {
        if !file_name.ends_with(".json") {
            continue;
        }
        let fixture: DeterminismRegressionFixture = serde_json::from_str(&content)
            .map_err(|error| format!("parse {file_name}: {error}"))?;
        if fixture.schema != REGRESSION_FIXTURE_SCHEMA {
            return Err(format!(
                "parse {file_name}: unsupported schema {}",
                fixture.schema
            ));
        }
        let expected_file_name = regression_fixture_file_name(&fixture.input_hash)?;
        if file_name != expected_file_name {
            return Err(format!(
                "parse {file_name}: fixture input_hash maps to {expected_file_name}"
            ));
        }
        validate_regression_fixture_metadata(&file_name, &fixture)?;
        fixtures.push(fixture);
    }
    Ok(fixtures)
}

fn validate_regression_fixture_metadata(
    file_name: &str,
    fixture: &DeterminismRegressionFixture,
) -> Result<(), String> {
    let captured_at =
        parse_fixture_timestamp(&format!("{file_name} captured_at"), &fixture.captured_at)?;
    let last_verified_at = parse_fixture_timestamp(
        &format!("{file_name} last_verified_at"),
        &fixture.last_verified_at,
    )?;
    if last_verified_at < captured_at {
        return Err(format!(
            "parse {file_name}: last_verified_at {} predates captured_at {}",
            fixture.last_verified_at, fixture.captured_at
        ));
    }
    if fixture.observed_hash_run1 != fixture.expected_hash {
        return Err(format!(
            "parse {file_name}: observed_hash_run1 {} must equal expected_hash {}",
            fixture.observed_hash_run1, fixture.expected_hash
        ));
    }
    if fixture.observed_hash_run2 == fixture.expected_hash {
        return Err(format!(
            "parse {file_name}: observed_hash_run2 must differ from expected_hash for a persisted mismatch"
        ));
    }
    if fixture.input.get("raw").is_some() {
        validate_raw_regression_input_hash(file_name, fixture)?;
    } else if fixture.input.get("raw_hex").is_some() {
        return Err(format!(
            "parse {file_name}: raw_hex regression input requires raw preview"
        ));
    } else {
        validate_structured_regression_input_hash(file_name, fixture)?;
    }
    if let Some(input_seed) = fixture
        .input
        .get("seed")
        .and_then(serde_json::Value::as_u64)
    {
        if fixture.seed != input_seed {
            return Err(format!(
                "parse {file_name}: fixture seed {} does not match input seed {}",
                fixture.seed, input_seed
            ));
        }
    }
    Ok(())
}

fn validate_structured_regression_input_hash(
    file_name: &str,
    fixture: &DeterminismRegressionFixture,
) -> Result<(), String> {
    let input_bytes = serde_json::to_vec(&fixture.input).map_err(|error| {
        format!("parse {file_name}: serialize regression input for hash check: {error}")
    })?;
    let actual_input_hash = hash_bytes(&input_bytes);
    if fixture.input_hash != actual_input_hash {
        return Err(format!(
            "parse {file_name}: input_hash {} does not match stored input hash {}",
            fixture.input_hash, actual_input_hash
        ));
    }
    Ok(())
}

fn validate_raw_regression_input_hash(
    file_name: &str,
    fixture: &DeterminismRegressionFixture,
) -> Result<(), String> {
    reject_raw_regression_input_structured_fields(file_name, fixture)?;
    let raw = fixture
        .input
        .get("raw")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| format!("parse {file_name}: raw regression input must be a string"))?;
    let raw_bytes = if let Some(raw_hex) = fixture.input.get("raw_hex") {
        let raw_hex = raw_hex.as_str().ok_or_else(|| {
            format!("parse {file_name}: raw regression input raw_hex must be a string")
        })?;
        let decoded = hex_decode(raw_hex)
            .map_err(|error| format!("parse {file_name}: invalid raw_hex: {error}"))?;
        let decoded_preview = String::from_utf8_lossy(&decoded);
        if decoded_preview.as_ref() != raw {
            return Err(format!(
                "parse {file_name}: raw regression input preview does not match raw_hex bytes"
            ));
        }
        decoded
    } else {
        raw.as_bytes().to_vec()
    };

    let actual_input_hash = hash_bytes(&raw_bytes);
    if fixture.input_hash != actual_input_hash {
        return Err(format!(
            "parse {file_name}: input_hash {} does not match raw input hash {}",
            fixture.input_hash, actual_input_hash
        ));
    }
    Ok(())
}

fn reject_raw_regression_input_structured_fields(
    file_name: &str,
    fixture: &DeterminismRegressionFixture,
) -> Result<(), String> {
    const STRUCTURED_FIELDS: &[&str] = &[
        "workspace_state",
        "index_state",
        "config",
        "query",
        "seed",
        "candidate_specs",
    ];

    let mut unexpected_fields = STRUCTURED_FIELDS
        .iter()
        .filter(|field| fixture.input.get(**field).is_some())
        .copied()
        .collect::<Vec<_>>();
    unexpected_fields.sort_unstable();

    if unexpected_fields.is_empty() {
        return Ok(());
    }

    Err(format!(
        "parse {file_name}: raw regression input must not include structured replay fields: {}",
        unexpected_fields.join(", ")
    ))
}

fn stale_regression_fixture_hashes(
    fixtures: &[DeterminismRegressionFixture],
    now: &str,
    stale_after_days: i64,
) -> Result<Vec<String>, String> {
    if stale_after_days < 0 {
        return Err(format!(
            "stale_after_days {stale_after_days} must be non-negative"
        ));
    }
    let now_timestamp = parse_fixture_timestamp("now", now)?;
    let stale_after = Duration::days(stale_after_days);
    let mut stale = Vec::new();
    for fixture in fixtures {
        let last_verified_at =
            parse_fixture_timestamp(&fixture.input_hash, &fixture.last_verified_at)?;
        if now_timestamp < last_verified_at {
            return Err(format!(
                "now {now} predates fixture {} last_verified_at {}",
                fixture.input_hash, fixture.last_verified_at
            ));
        }
        if now_timestamp.signed_duration_since(last_verified_at) > stale_after {
            stale.push(fixture.input_hash.clone());
        }
    }
    stale.sort();
    Ok(stale)
}

fn refresh_regression_fixture_verification(
    fixtures: &[DeterminismRegressionFixture],
    verified_at: &str,
) -> Result<Vec<DeterminismRegressionFixture>, String> {
    let verified_at_timestamp = parse_fixture_timestamp("verified_at", verified_at)?;
    let mut refreshed = fixtures.to_vec();
    for fixture in &mut refreshed {
        let captured_at_timestamp = parse_fixture_timestamp(
            &format!("{} captured_at", fixture.input_hash),
            &fixture.captured_at,
        )?;
        if verified_at_timestamp < captured_at_timestamp {
            return Err(format!(
                "verified_at {verified_at} predates fixture {} captured_at {}",
                fixture.input_hash, fixture.captured_at
            ));
        }
        let last_verified_at_timestamp = parse_fixture_timestamp(
            &format!("{} last_verified_at", fixture.input_hash),
            &fixture.last_verified_at,
        )?;
        if verified_at_timestamp < last_verified_at_timestamp {
            return Err(format!(
                "verified_at {verified_at} predates fixture {} last_verified_at {}",
                fixture.input_hash, fixture.last_verified_at
            ));
        }
        fixture.last_verified_at = verified_at.to_string();
    }
    refreshed.sort_by(|left, right| left.input_hash.cmp(&right.input_hash));
    Ok(refreshed)
}

fn parse_fixture_timestamp(label: &str, value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|error| format!("parse {label} timestamp {value:?}: {error}"))
}

fn proptest_run_event(
    cases_sampled: usize,
    cases_failed: usize,
    new_regressions: &[DeterminismRegressionFixture],
    mut stale_regressions_flagged: Vec<String>,
    elapsed_seconds: f64,
    budget_seconds: f64,
) -> Result<DeterminismProptestRunEvent, String> {
    if cases_failed > cases_sampled {
        return Err(format!(
            "cases_failed {cases_failed} exceeds cases_sampled {cases_sampled}"
        ));
    }
    if !elapsed_seconds.is_finite() || elapsed_seconds < 0.0 {
        return Err(format!("invalid elapsed_seconds {elapsed_seconds}"));
    }
    if !budget_seconds.is_finite() || budget_seconds < 0.0 {
        return Err(format!("invalid budget_seconds {budget_seconds}"));
    }

    let mut new_regressions = new_regressions
        .iter()
        .map(|fixture| fixture.input_hash.clone())
        .collect::<Vec<_>>();
    new_regressions.sort();
    new_regressions.dedup();
    stale_regressions_flagged.sort();
    stale_regressions_flagged.dedup();

    Ok(DeterminismProptestRunEvent {
        schema: PROPTEST_RUN_EVENT_SCHEMA.to_string(),
        kind: PROPTEST_RUN_EVENT_KIND.to_string(),
        axes_count: PROPTEST_AXIS_COUNT,
        cases_sampled,
        cases_passed: cases_sampled - cases_failed,
        cases_failed,
        new_regressions,
        stale_regressions_flagged,
        elapsed_seconds,
        budget_seconds,
    })
}

fn regression_fixture_preflight_event(
    dir: &Path,
    now: &str,
    stale_after_days: i64,
    elapsed_seconds: f64,
    budget_seconds: f64,
) -> Result<DeterminismProptestRunEvent, String> {
    let fixtures = load_regression_fixtures(dir)?;
    for fixture in &fixtures {
        verify_regression_fixture_replay(fixture)?;
    }
    let stale_regressions_flagged =
        stale_regression_fixture_hashes(&fixtures, now, stale_after_days)?;
    proptest_run_event(
        fixtures.len(),
        0,
        &[],
        stale_regressions_flagged,
        elapsed_seconds,
        budget_seconds,
    )
}

fn hash_bytes(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

fn first_diff_byte_offset(left: &[u8], right: &[u8]) -> Option<usize> {
    let shared_len = left.len().min(right.len());
    for index in 0..shared_len {
        if left[index] != right[index] {
            return Some(index);
        }
    }
    (left.len() != right.len()).then_some(shared_len)
}

fn diff_window(bytes: &[u8], offset: usize) -> String {
    let start = offset.saturating_sub(16);
    let end = bytes.len().min(offset.saturating_add(17));
    String::from_utf8_lossy(&bytes[start..end]).into_owned()
}

#[test]
fn seeded_pack_assembly_replays_edge_seeds_and_option_axes() -> Result<(), String> {
    let specs = vec![
        (12, 980, 700, 1),
        (18, 920, 600, 0),
        (24, 850, 900, 2),
        (15, 810, 500, 3),
        (21, 760, 650, 5),
    ];
    let candidates = candidates_from_specs(specs)?;
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let profiles = [
        ContextPackProfile::Compact,
        ContextPackProfile::Balanced,
        ContextPackProfile::Thorough,
        ContextPackProfile::Submodular,
    ];
    let option_axes = [
        PackAssemblyOptions::default(),
        PackAssemblyOptions {
            include_coverage_fill: false,
            ..PackAssemblyOptions::default()
        },
        PackAssemblyOptions {
            output_redaction_enabled: false,
            redaction_level: RedactionLevel::None,
            ..PackAssemblyOptions::default()
        },
        PackAssemblyOptions {
            redaction_level: RedactionLevel::Strict,
            ..PackAssemblyOptions::default()
        },
    ];

    for seed in [0, 1, 42, 0xdead_beef, u64::MAX] {
        for profile in profiles {
            for options in option_axes {
                let first = assemble_draft_with_profile_and_options_seeded(
                    profile,
                    "property pack deterministic edge seed",
                    budget,
                    candidates.clone(),
                    options,
                    &Deterministic::from_seed(seed),
                )
                .map_err(|error| format!("{error:?}"))?;
                let replay = assemble_draft_with_profile_and_options_seeded(
                    profile,
                    "property pack deterministic edge seed",
                    budget,
                    candidates.clone(),
                    options,
                    &Deterministic::from_seed(seed),
                )
                .map_err(|error| format!("{error:?}"))?;
                let reordered = assemble_draft_with_profile_and_options_seeded(
                    profile,
                    "property pack deterministic edge seed",
                    budget,
                    deterministic_reordered(candidates.clone(), seed),
                    options,
                    &Deterministic::from_seed(seed),
                )
                .map_err(|error| format!("{error:?}"))?;

                assert_eq!(draft_bytes(&first), draft_bytes(&replay));
                assert_eq!(draft_bytes(&first), draft_bytes(&reordered));
            }
        }
    }

    Ok(())
}

#[test]
fn determinism_regression_fixture_metadata_is_stable() -> Result<(), String> {
    let input = br#"{"query":"release","profile":"compact","seed":42}"#;
    let expected = br#"{"pack":{"hash":"blake3:expected","items":[1,2]}}"#;
    let observed = br#"{"pack":{"hash":"blake3:observed","items":[1,2]}}"#;

    let first = regression_fixture_for_mismatch(42, input, expected, observed)
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let replay = regression_fixture_for_mismatch(42, input, expected, observed)
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    assert_eq!(first, replay);
    assert_eq!(first.schema, "ee.proptest.regression.v1");
    assert_eq!(first.captured_at, REGRESSION_FIXTURE_CAPTURED_AT);
    assert_eq!(first.last_verified_at, REGRESSION_FIXTURE_CAPTURED_AT);
    assert_eq!(first.seed, 42);
    assert_eq!(first.input["query"], "release");
    assert_eq!(first.input["profile"], "compact");
    let file_name = regression_fixture_file_name(&first.input_hash)?;
    assert!(file_name.ends_with(".json"));
    assert_eq!(file_name.len(), 21);
    assert_ne!(first.expected_hash, first.observed_hash_run2);
    assert_eq!(first.expected_hash, first.observed_hash_run1);
    assert!(first.first_diff_byte_offset > 0);
    assert!(first.first_diff_window.expected.contains("expected"));
    assert!(first.first_diff_window.observed.contains("observed"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_handles_prefix_drift() -> Result<(), String> {
    let fixture = regression_fixture_for_mismatch(
        7,
        b"input",
        b"same-prefix-left",
        b"same-prefix-left-and-longer",
    )
    .ok_or_else(|| "fixture should detect length drift".to_owned())?;

    assert_eq!(fixture.first_diff_byte_offset, b"same-prefix-left".len());
    assert_eq!(fixture.input["raw"], "input");
    assert_eq!(fixture.first_diff_window.expected, "same-prefix-left");
    assert!(fixture.first_diff_window.observed.ends_with("-and-longer"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_json_roundtrips() -> Result<(), String> {
    let fixture = regression_fixture_for_mismatch(99, b"input", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let rendered = serialize_regression_fixture(&fixture)?;
    let parsed: DeterminismRegressionFixture =
        serde_json::from_str(&rendered).map_err(|error| error.to_string())?;

    assert_eq!(parsed, fixture);
    assert!(rendered.ends_with('\n'));
    Ok(())
}

#[test]
fn determinism_regression_fixture_captures_structured_pack_input() -> Result<(), String> {
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3)];
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: false,
        include_anti_pattern_first: true,
        output_redaction_enabled: true,
        redaction_level: RedactionLevel::Strict,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };

    let fixture = regression_fixture_for_pack_case_mismatch(
        "structured replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
        br#"{"pack":{"hash":"blake3:expected"}}"#,
        br#"{"pack":{"hash":"blake3:observed"}}"#,
    )?
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let replay = regression_fixture_for_pack_case_mismatch(
        "structured replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
        br#"{"pack":{"hash":"blake3:expected"}}"#,
        br#"{"pack":{"hash":"blake3:observed"}}"#,
    )?
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    assert_eq!(fixture, replay);
    assert_eq!(
        fixture.input["workspace_state"],
        "synthetic_pack_candidates.v1"
    );
    assert_eq!(
        fixture.input["index_state"],
        "derived_from_candidate_specs.v1"
    );
    assert_eq!(fixture.input["query"], "structured replay");
    assert_eq!(fixture.input["seed"], 42);
    assert_eq!(fixture.input["config"]["profile"], "Balanced");
    assert_eq!(fixture.input["config"]["max_tokens"], 64);
    assert_eq!(fixture.input["config"]["include_coverage_fill"], false);
    assert_eq!(fixture.input["config"]["include_anti_pattern_first"], true);
    assert_eq!(fixture.input["config"]["output_redaction_enabled"], true);
    assert_eq!(fixture.input["config"]["redaction_level"], "Strict");
    assert_eq!(fixture.input["candidate_specs"][0]["estimated_tokens"], 8);
    assert_eq!(fixture.input["candidate_specs"][1]["content_shape"], 3);
    Ok(())
}

#[test]
fn determinism_regression_fixture_replays_structured_pack_input() -> Result<(), String> {
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: true,
        include_anti_pattern_first: true,
        output_redaction_enabled: true,
        redaction_level: RedactionLevel::Strict,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };
    let input = regression_input_for_pack_case(
        "structured replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let first = replay_pack_case_input_bytes(&input)?;
    let replay = replay_pack_case_input_bytes(&input)?;
    let fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &first,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    assert_eq!(first, replay);
    assert_eq!(fixture.expected_hash, hash_bytes(&replay));
    assert_eq!(fixture.input, input);
    Ok(())
}

#[test]
fn determinism_regression_fixture_persists_pack_case_mismatches_only() -> Result<(), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: true,
        include_anti_pattern_first: true,
        output_redaction_enabled: true,
        redaction_level: RedactionLevel::Strict,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };
    let input = regression_input_for_pack_case(
        "persisted mismatch".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
    )?;
    let expected = replay_pack_case_input_bytes(&input)?;

    let no_mismatch = persist_pack_case_regression_if_mismatch(
        tempdir.path(),
        "persisted mismatch".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
        &expected,
        &expected,
    )?;
    assert!(no_mismatch.is_none());
    assert!(load_regression_fixtures(tempdir.path())?.is_empty());

    let path = persist_pack_case_regression_if_mismatch(
        tempdir.path(),
        "persisted mismatch".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
        &expected,
        b"synthetic nondeterministic output",
    )?
    .ok_or_else(|| "mismatched pack case should persist a regression fixture".to_owned())?;

    let persisted_fixtures = load_regression_fixtures(tempdir.path())?;
    let expected_file_name = regression_fixture_file_name(&persisted_fixtures[0].input_hash)?;
    assert_eq!(
        path.file_name().and_then(|name| name.to_str()),
        Some(expected_file_name.as_str())
    );
    assert_eq!(
        verify_loaded_regression_fixture_replays(tempdir.path())?,
        vec![hash_bytes(&expected)]
    );
    Ok(())
}

#[test]
fn determinism_regression_fixture_verifies_replayed_expected_hash() -> Result<(), String> {
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: true,
        include_anti_pattern_first: true,
        output_redaction_enabled: true,
        redaction_level: RedactionLevel::Strict,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };
    let input = regression_input_for_pack_case(
        "structured replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let replayed = replay_pack_case_input_bytes(&input)?;
    let mut fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &replayed,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    assert_eq!(
        verify_regression_fixture_replay(&fixture)?,
        fixture.expected_hash
    );

    fixture.expected_hash = hash_bytes(b"wrong expected bytes");
    let error = verify_regression_fixture_replay(&fixture)
        .expect_err("mismatched expected_hash should reject regression replay");

    assert!(error.contains("expected_hash"));
    assert!(error.contains(&fixture.input_hash));
    Ok(())
}

#[test]
fn determinism_regression_fixture_replay_rejects_diff_window_drift() -> Result<(), String> {
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let input = regression_input_for_pack_case(
        "diff window checked replay".to_string(),
        TokenBudget::new(64).map_err(|error| format!("{error:?}"))?,
        ContextPackProfile::Balanced,
        PackAssemblyOptions {
            include_coverage_fill: true,
            include_anti_pattern_first: true,
            output_redaction_enabled: true,
            redaction_level: RedactionLevel::Strict,
            lod_budget_shares: None,
            mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
            relevance_floor: None,
            arena_mode: ArenaMode::Disabled,
        },
        42,
        &specs,
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let replayed = replay_pack_case_input_bytes(&input)?;
    let mut fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &replayed,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    fixture.first_diff_window.expected = "stale expected window".to_string();
    let expected_window_error = verify_regression_fixture_replay(&fixture)
        .expect_err("stale expected diff window should reject regression replay");
    assert!(expected_window_error.contains("first_diff_window.expected"));
    assert!(expected_window_error.contains(&fixture.input_hash));

    fixture.first_diff_window.expected = diff_window(&replayed, fixture.first_diff_byte_offset);
    fixture.first_diff_window.observed = fixture.first_diff_window.expected.clone();
    let observed_window_error = verify_regression_fixture_replay(&fixture)
        .expect_err("identical expected/observed diff windows should be rejected");
    assert!(observed_window_error.contains("observed bytes must differ"));
    assert!(observed_window_error.contains(&fixture.input_hash));

    fixture.first_diff_window.observed = "synthetic nondeterministic output".to_string();
    fixture.first_diff_byte_offset = replayed.len() + 1;
    let offset_error = verify_regression_fixture_replay(&fixture)
        .expect_err("out-of-bounds diff offset should reject regression replay");
    assert!(offset_error.contains("first_diff_byte_offset"));
    assert!(offset_error.contains(&fixture.input_hash));
    Ok(())
}

#[test]
fn determinism_regression_fixture_verifies_loaded_replay_hashes() -> Result<(), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let input = regression_input_for_pack_case(
        "loaded structured replay".to_string(),
        TokenBudget::new(64).map_err(|error| format!("{error:?}"))?,
        ContextPackProfile::Balanced,
        PackAssemblyOptions {
            include_coverage_fill: true,
            include_anti_pattern_first: true,
            output_redaction_enabled: true,
            redaction_level: RedactionLevel::Strict,
            lod_budget_shares: None,
            mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
            relevance_floor: None,
            arena_mode: ArenaMode::Disabled,
        },
        42,
        &specs,
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let replayed = replay_pack_case_input_bytes(&input)?;
    let mut fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &replayed,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let expected_hash = fixture.expected_hash.clone();

    persist_regression_fixture(tempdir.path(), &fixture)?;
    assert_eq!(
        verify_loaded_regression_fixture_replays(tempdir.path())?,
        vec![expected_hash.clone()]
    );

    fixture.expected_hash = hash_bytes(b"wrong expected bytes");
    fixture.observed_hash_run1 = fixture.expected_hash.clone();
    write_corrupt_regression_fixture_for_test(tempdir.path(), &fixture)?;
    let error = verify_loaded_regression_fixture_replays(tempdir.path())
        .expect_err("loaded fixtures should reject replay hash drift");

    assert!(error.contains("expected_hash"));
    assert!(error.contains(&fixture.input_hash));
    assert_ne!(expected_hash, fixture.expected_hash);
    Ok(())
}

#[test]
fn determinism_regression_fixture_replay_rejects_unknown_input_shape() -> Result<(), String> {
    let mut input = regression_input_for_pack_case(
        "structured replay".to_string(),
        TokenBudget::new(64).map_err(|error| format!("{error:?}"))?,
        ContextPackProfile::Balanced,
        PackAssemblyOptions::default(),
        42,
        &[(8, 900, 700, 1)],
    )?;
    input["workspace_state"] = serde_json::json!("external_workspace.v1");

    let error = replay_pack_case_input_bytes(&input)
        .expect_err("unexpected workspace state should not replay as synthetic candidates");

    assert!(error.contains("unsupported regression workspace_state"));
    assert!(error.contains("external_workspace.v1"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_replays_sorted_json_entries() -> Result<(), String> {
    let first = regression_fixture_for_mismatch(1, b"first-input", b"expected-a", b"observed-a")
        .ok_or_else(|| "first fixture should detect mismatch".to_owned())?;
    let second = regression_fixture_for_mismatch(2, b"second-input", b"expected-b", b"observed-b")
        .ok_or_else(|| "second fixture should detect mismatch".to_owned())?;
    let first_name = regression_fixture_file_name(&first.input_hash)?;
    let second_name = regression_fixture_file_name(&second.input_hash)?;
    let mut expected = vec![
        (first_name.clone(), first.clone()),
        (second_name.clone(), second.clone()),
    ];
    expected.sort_by(|(left, _), (right, _)| left.cmp(right));
    let expected = expected
        .into_iter()
        .map(|(_, fixture)| fixture)
        .collect::<Vec<_>>();

    let loaded = parse_regression_fixture_entries(vec![
        ("ignored.txt".to_string(), "{}".to_string()),
        (second_name, serialize_regression_fixture(&second)?),
        (first_name, serialize_regression_fixture(&first)?),
    ])?;

    assert_eq!(loaded, expected);
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_hash_filename_drift() -> Result<(), String> {
    let fixture = regression_fixture_for_mismatch(5, b"hash-drift", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    let error = parse_regression_fixture_entries(vec![(
        "0000000000000000.json".to_string(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("fixture filename should match input hash prefix");

    assert!(error.contains("0000000000000000.json"));
    let expected_name = regression_fixture_file_name(&fixture.input_hash)?;
    assert!(error.contains(&expected_name));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_short_input_hash() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"short-hash", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.input_hash = "blake3:short".to_string();

    let error = parse_regression_fixture_entries(vec![(
        "0000000000000000.json".to_string(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("short input_hash should be rejected before filename comparison");

    assert!(error.contains("too short"));
    assert!(error.contains("blake3:short"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_missing_input_hash_scheme() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"scheme", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.input_hash = fixture.input_hash.trim_start_matches("blake3:").to_string();

    let error = parse_regression_fixture_entries(vec![(
        "0000000000000000.json".to_string(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("input_hash without blake3 scheme should be rejected before filename comparison");

    assert!(error.contains("must start with blake3:"));
    assert!(error.contains(&fixture.input_hash));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_non_hex_input_hash() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"non-hex", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.input_hash = "blake3:not-a-hex-prefix".to_string();

    let error = parse_regression_fixture_entries(vec![(
        "0000000000000000.json".to_string(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("non-hex input_hash should be rejected before filename comparison");

    assert!(error.contains("must contain only lowercase hex digits"));
    assert!(error.contains("blake3:not-a-hex-prefix"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_raw_input_hash_drift() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"raw-hash", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;

    assert_eq!(fixture.input["raw"], "raw-hash");
    assert_eq!(fixture.input["raw_hex"], hex_encode(b"raw-hash"));

    // Keep the preview consistent with the changed bytes so validation reaches
    // the recorded input hash instead of rejecting the preview first.
    fixture.input["raw"] = serde_json::json!("tampered");
    fixture.input["raw_hex"] = serde_json::json!(hex_encode(b"tampered"));
    let hash_error = parse_regression_fixture_entries(vec![(
        file_name.clone(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("raw fixture bytes must match the recorded input hash");
    assert!(hash_error.contains("raw input hash"));

    fixture.input["raw_hex"] = serde_json::json!(hex_encode(b"raw-hash"));
    fixture.input["raw"] = serde_json::json!("tampered raw preview");
    let preview_error = parse_regression_fixture_entries(vec![(
        file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("raw fixture preview must match raw_hex bytes");
    assert!(preview_error.contains("preview does not match raw_hex"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_raw_structured_field_mix() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"raw-hybrid", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;
    fixture.input["seed"] = serde_json::json!(fixture.seed);
    fixture.input["candidate_specs"] = serde_json::json!([]);
    fixture.input["workspace_state"] = serde_json::json!("synthetic_pack_candidates.v1");

    let error = parse_regression_fixture_entries(vec![(
        file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("raw fallback fixtures must not masquerade as structured replay inputs");

    assert!(error.contains("raw regression input must not include structured replay fields"));
    assert!(error.contains("candidate_specs"));
    assert!(error.contains("seed"));
    assert!(error.contains("workspace_state"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_raw_hex_without_preview() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"raw-hex-only", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.input = serde_json::json!({
        "raw_hex": hex_encode(b"raw-hex-only"),
    });
    let input_bytes = serde_json::to_vec(&fixture.input).map_err(|error| error.to_string())?;
    fixture.input_hash = hash_bytes(&input_bytes);
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;

    let error = parse_regression_fixture_entries(vec![(
        file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("raw_hex fallback fixtures require the raw preview field");

    assert!(error.contains("raw_hex regression input requires raw preview"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_malformed_raw_payload() -> Result<(), String> {
    let mut fixture =
        regression_fixture_for_mismatch(6, b"raw-malformed", b"expected", b"observed")
            .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    fixture.input = serde_json::json!({
        "raw": 42,
    });
    let input_bytes = serde_json::to_vec(&fixture.input).map_err(|error| error.to_string())?;
    fixture.input_hash = hash_bytes(&input_bytes);
    let raw_file_name = regression_fixture_file_name(&fixture.input_hash)?;
    let raw_error = parse_regression_fixture_entries(vec![(
        raw_file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("raw fallback fixtures require a string preview");
    assert!(raw_error.contains("raw regression input must be a string"));

    fixture.input = serde_json::json!({
        "raw": "raw-malformed",
        "raw_hex": 42,
    });
    let input_bytes = serde_json::to_vec(&fixture.input).map_err(|error| error.to_string())?;
    fixture.input_hash = hash_bytes(&input_bytes);
    let raw_hex_type_file_name = regression_fixture_file_name(&fixture.input_hash)?;
    let raw_hex_type_error = parse_regression_fixture_entries(vec![(
        raw_hex_type_file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("raw_hex must be a string when present");
    assert!(raw_hex_type_error.contains("raw regression input raw_hex must be a string"));

    for (raw_hex, expected_error) in [
        ("not-hex", "has odd length"),
        ("not-hex!", "contains non-hex digit"),
    ] {
        fixture.input = serde_json::json!({
            "raw": "raw-malformed",
            "raw_hex": raw_hex,
        });
        let input_bytes = serde_json::to_vec(&fixture.input).map_err(|error| error.to_string())?;
        fixture.input_hash = hash_bytes(&input_bytes);
        let raw_hex_value_file_name = regression_fixture_file_name(&fixture.input_hash)?;
        let raw_hex_value_error = parse_regression_fixture_entries(vec![(
            raw_hex_value_file_name,
            serialize_regression_fixture(&fixture)?,
        )])
        .expect_err("raw_hex must contain valid hex bytes");
        assert!(raw_hex_value_error.contains("invalid raw_hex"));
        assert!(
            raw_hex_value_error.contains(expected_error),
            "{raw_hex_value_error}"
        );
    }
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_structured_input_hash_drift() -> Result<(), String>
{
    let input = regression_input_for_pack_case(
        "hash checked replay".to_string(),
        TokenBudget::new(64).map_err(|error| format!("{error:?}"))?,
        ContextPackProfile::Balanced,
        PackAssemblyOptions::default(),
        42,
        &[(8, 900, 700, 1)],
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let expected = replay_pack_case_input_bytes(&input)?;
    let mut fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &expected,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;
    fixture.input["query"] = serde_json::json!("tampered query");

    let error = parse_regression_fixture_entries(vec![(
        file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("structured input drift should reject persisted fixtures");

    assert!(error.contains("input_hash"));
    assert!(error.contains("stored input hash"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_run_hash_drift() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(6, b"run-hash", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;
    fixture.observed_hash_run1 = hash_bytes(b"different first run");

    let first_run_error = parse_regression_fixture_entries(vec![(
        file_name.clone(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("run1 hash must match expected hash");
    assert!(first_run_error.contains("observed_hash_run1"));

    fixture.observed_hash_run1 = fixture.expected_hash.clone();
    fixture.observed_hash_run2 = fixture.expected_hash.clone();
    let second_run_error = parse_regression_fixture_entries(vec![(
        file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("run2 hash must preserve the mismatched observation");
    assert!(second_run_error.contains("observed_hash_run2"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_seed_drift() -> Result<(), String> {
    let input = regression_input_for_pack_case(
        "seed checked replay".to_string(),
        TokenBudget::new(64).map_err(|error| format!("{error:?}"))?,
        ContextPackProfile::Balanced,
        PackAssemblyOptions::default(),
        42,
        &[(8, 900, 700, 1)],
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let expected = replay_pack_case_input_bytes(&input)?;
    let mut fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &expected,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;
    fixture.seed = 99;

    let error = parse_regression_fixture_entries(vec![(
        file_name,
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("fixture seed should match the structured replay input seed");

    assert!(error.contains("fixture seed 99"));
    assert!(error.contains("input seed 42"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_rejects_time_order_drift() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(7, b"time-order", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let file_name = regression_fixture_file_name(&fixture.input_hash)?;
    fixture.captured_at = "2026-05-17T00:00:00Z".to_string();
    fixture.last_verified_at = "2026-05-16T23:59:59Z".to_string();

    let error = parse_regression_fixture_entries(vec![(
        file_name.clone(),
        serialize_regression_fixture(&fixture)?,
    )])
    .expect_err("loaded fixture metadata should reject impossible timestamp order");

    assert!(error.contains(&file_name));
    assert!(error.contains("last_verified_at 2026-05-16T23:59:59Z"));
    assert!(error.contains("captured_at 2026-05-17T00:00:00Z"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn determinism_regression_fixture_loader_rejects_symlinked_fixture_file() -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let outside = tempdir.path().join("outside.json");
    let fixture = regression_fixture_for_mismatch(7, b"symlinked", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fs::write(&outside, serialize_regression_fixture(&fixture)?)
        .map_err(|error| error.to_string())?;
    let symlink_path = tempdir
        .path()
        .join(regression_fixture_file_name(&fixture.input_hash)?);
    symlink(&outside, &symlink_path).map_err(|error| error.to_string())?;

    let error = load_regression_fixtures(tempdir.path())
        .expect_err("symlinked fixture files should not be followed");

    assert!(
        error.contains(&format!(
            "regression fixture path traverses symlinked component {}",
            symlink_path.display()
        )),
        "{error}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn determinism_regression_fixture_loader_rejects_symlinked_fixture_dir() -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let real_dir = tempdir.path().join("real-fixtures");
    fs::create_dir(&real_dir).map_err(|error| error.to_string())?;
    let symlink_dir = tempdir.path().join("linked-fixtures");
    symlink(&real_dir, &symlink_dir).map_err(|error| error.to_string())?;

    let error = load_regression_fixtures(&symlink_dir)
        .expect_err("symlinked fixture directories should not be followed");

    assert!(
        error.contains(&format!(
            "regression fixture path traverses symlinked component {}",
            symlink_dir.display()
        )),
        "{error}"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn determinism_regression_fixture_loader_rejects_symlinked_parent_component() -> Result<(), String>
{
    use std::os::unix::fs::symlink;

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let real_parent = tempdir.path().join("real-parent");
    fs::create_dir(&real_parent).map_err(|error| error.to_string())?;
    let linked_parent = tempdir.path().join("linked-parent");
    symlink(&real_parent, &linked_parent).map_err(|error| error.to_string())?;
    let fixture_dir = linked_parent.join("proptest-regressions");

    let error = load_regression_fixtures(&fixture_dir)
        .expect_err("symlinked fixture parent components should not be followed");

    assert!(error.contains("symlinked component"));
    assert!(error.contains(&linked_parent.display().to_string()));
    assert!(
        !real_parent.join("proptest-regressions").exists(),
        "loader should not create or traverse the real parent"
    );
    Ok(())
}

#[test]
fn determinism_regression_fixture_loader_tolerates_missing_dir() -> Result<(), String> {
    let missing = Path::new("tests/fixtures/proptest_regressions");
    if missing.exists() {
        return Ok(());
    }

    let loaded = load_regression_fixtures(missing)?;
    assert!(loaded.is_empty());
    Ok(())
}

#[test]
fn determinism_regression_fixture_persists_to_stable_file_name() -> Result<(), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let fixture = regression_fixture_for_mismatch(
        123,
        br#"{"query":"stable writeback","seed":123}"#,
        br#"{"pack":{"items":["a"]}}"#,
        br#"{"pack":{"items":["b"]}}"#,
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    let first_path = persist_regression_fixture(tempdir.path(), &fixture)?;
    let second_path = persist_regression_fixture(tempdir.path(), &fixture)?;
    let expected_name = regression_fixture_file_name(&fixture.input_hash)?;

    assert_eq!(first_path, second_path);
    assert_eq!(
        first_path.file_name().and_then(|name| name.to_str()),
        Some(expected_name.as_str())
    );

    let loaded = load_regression_fixtures(tempdir.path())?;
    assert_eq!(loaded, vec![fixture]);
    Ok(())
}

#[test]
fn determinism_regression_fixture_persist_rejects_invalid_metadata() -> Result<(), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let mut fixture =
        regression_fixture_for_mismatch(124, b"invalid-persist", b"expected", b"observed")
            .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let path = tempdir
        .path()
        .join(regression_fixture_file_name(&fixture.input_hash)?);
    fixture.observed_hash_run2 = fixture.expected_hash.clone();

    let error = persist_regression_fixture(tempdir.path(), &fixture)
        .expect_err("persist should reject invalid fixture metadata before writing");

    assert!(error.contains("refusing to write invalid regression fixture"));
    assert!(error.contains("observed_hash_run2"));
    assert!(
        !path.exists(),
        "invalid regression fixture metadata must not be written"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn determinism_regression_fixture_persist_rejects_symlinked_fixture_dir() -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let real_dir = tempdir.path().join("real-fixtures");
    fs::create_dir(&real_dir).map_err(|error| error.to_string())?;
    let symlink_dir = tempdir.path().join("linked-fixtures");
    symlink(&real_dir, &symlink_dir).map_err(|error| error.to_string())?;
    let fixture = regression_fixture_for_mismatch(124, b"symlinked-dir", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    let error = persist_regression_fixture(&symlink_dir, &fixture)
        .expect_err("persist should reject symlinked fixture directories");

    assert!(
        error.contains(&format!(
            "regression fixture path traverses symlinked component {}",
            symlink_dir.display()
        )),
        "{error}"
    );
    assert!(
        !real_dir
            .join(regression_fixture_file_name(&fixture.input_hash)?)
            .exists(),
        "persist must not write a fixture through the symlinked directory"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn determinism_regression_fixture_persist_rejects_symlinked_parent_component() -> Result<(), String>
{
    use std::os::unix::fs::symlink;

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let real_parent = tempdir.path().join("real-parent");
    fs::create_dir(&real_parent).map_err(|error| error.to_string())?;
    let linked_parent = tempdir.path().join("linked-parent");
    symlink(&real_parent, &linked_parent).map_err(|error| error.to_string())?;
    let fixture_dir = linked_parent.join("proptest-regressions");
    let fixture =
        regression_fixture_for_mismatch(126, b"symlinked-parent", b"expected", b"observed")
            .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    let error = persist_regression_fixture(&fixture_dir, &fixture)
        .expect_err("persist should reject symlinked fixture parent components");

    assert!(error.contains("symlinked component"));
    assert!(error.contains(&linked_parent.display().to_string()));
    assert!(
        !real_parent.join("proptest-regressions").exists(),
        "persist must not create fixture directories through a symlinked parent"
    );
    Ok(())
}

#[cfg(unix)]
#[test]
fn determinism_regression_fixture_persist_rejects_symlinked_fixture_file() -> Result<(), String> {
    use std::os::unix::fs::symlink;

    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let outside = tempdir.path().join("outside.json");
    fs::write(&outside, "{}\n").map_err(|error| error.to_string())?;
    let fixture = regression_fixture_for_mismatch(125, b"symlinked-file", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let symlink_path = tempdir
        .path()
        .join(regression_fixture_file_name(&fixture.input_hash)?);
    symlink(&outside, &symlink_path).map_err(|error| error.to_string())?;

    let error = persist_regression_fixture(tempdir.path(), &fixture)
        .expect_err("persist should reject symlinked fixture files");

    assert!(
        error.contains(&format!(
            "regression fixture path traverses symlinked component {}",
            symlink_path.display()
        )),
        "{error}"
    );
    assert_eq!(
        fs::read_to_string(&outside).map_err(|error| error.to_string())?,
        "{}\n",
        "persist must not overwrite the symlink target"
    );
    Ok(())
}

#[test]
fn determinism_regression_fixture_staleness_detection_is_stable() -> Result<(), String> {
    let mut fresh =
        regression_fixture_for_mismatch(1, b"fresh", b"expected-fresh", b"observed-fresh")
            .ok_or_else(|| "fresh fixture should detect mismatch".to_owned())?;
    fresh.last_verified_at = "2026-05-01T00:00:00Z".to_string();

    let mut stale =
        regression_fixture_for_mismatch(2, b"stale", b"expected-stale", b"observed-stale")
            .ok_or_else(|| "stale fixture should detect mismatch".to_owned())?;
    stale.last_verified_at = "2026-01-01T00:00:00Z".to_string();

    let stale_hashes =
        stale_regression_fixture_hashes(&[fresh, stale.clone()], "2026-05-16T00:00:00Z", 90)?;

    assert_eq!(stale_hashes, vec![stale.input_hash]);
    Ok(())
}

#[test]
fn determinism_regression_fixture_staleness_rejects_invalid_timestamp() -> Result<(), String> {
    let mut fixture = regression_fixture_for_mismatch(3, b"invalid-date", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.last_verified_at = "not-a-date".to_string();

    let error = stale_regression_fixture_hashes(&[fixture], "2026-05-16T00:00:00Z", 90)
        .expect_err("invalid fixture timestamp should be rejected");

    assert!(error.contains("not-a-date"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_staleness_rejects_clock_regression() -> Result<(), String> {
    let mut fixture =
        regression_fixture_for_mismatch(4, b"clock-regression", b"expected", b"observed")
            .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.last_verified_at = "2026-05-17T00:00:00Z".to_string();

    let error =
        stale_regression_fixture_hashes(std::slice::from_ref(&fixture), "2026-05-16T23:59:59Z", 90)
            .expect_err("staleness checks should reject a regressed runner clock");

    assert!(error.contains("now 2026-05-16T23:59:59Z predates fixture"));
    assert!(error.contains(&fixture.input_hash));
    assert!(error.contains("last_verified_at 2026-05-17T00:00:00Z"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_staleness_rejects_negative_window() -> Result<(), String> {
    let fixture = regression_fixture_for_mismatch(4, b"negative-window", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;

    let error = stale_regression_fixture_hashes(&[fixture], "2026-05-16T00:00:00Z", -1)
        .expect_err("negative staleness windows should be rejected");

    assert!(error.contains("stale_after_days -1 must be non-negative"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_refreshes_last_verified_at_stably() -> Result<(), String> {
    let second =
        regression_fixture_for_mismatch(2, b"second-refresh", b"expected-two", b"observed-two")
            .ok_or_else(|| "second fixture should detect mismatch".to_owned())?;
    let first =
        regression_fixture_for_mismatch(1, b"first-refresh", b"expected-one", b"observed-one")
            .ok_or_else(|| "first fixture should detect mismatch".to_owned())?;
    let refreshed = refresh_regression_fixture_verification(
        &[second.clone(), first.clone()],
        "2026-05-16T12:00:00Z",
    )?;

    let mut expected_hashes = vec![first.input_hash, second.input_hash];
    expected_hashes.sort();
    let refreshed_hashes = refreshed
        .iter()
        .map(|fixture| fixture.input_hash.clone())
        .collect::<Vec<_>>();

    assert_eq!(refreshed_hashes, expected_hashes);
    assert!(
        refreshed
            .iter()
            .all(|fixture| fixture.last_verified_at == "2026-05-16T12:00:00Z")
    );
    assert!(
        refreshed
            .iter()
            .all(|fixture| fixture.captured_at == REGRESSION_FIXTURE_CAPTURED_AT)
    );
    Ok(())
}

#[test]
fn determinism_regression_fixture_refresh_rejects_invalid_dates() -> Result<(), String> {
    let fixture = regression_fixture_for_mismatch(4, b"refresh-invalid", b"expected", b"observed")
        .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    let verified_at_error =
        refresh_regression_fixture_verification(std::slice::from_ref(&fixture), "not-a-date")
            .expect_err("invalid verification timestamp should be rejected");
    assert!(verified_at_error.contains("verified_at timestamp"));

    let mut invalid_fixture = fixture;
    invalid_fixture.last_verified_at = "also-not-a-date".to_string();
    let fixture_error = refresh_regression_fixture_verification(
        std::slice::from_ref(&invalid_fixture),
        "2026-05-16T12:00:00Z",
    )
    .expect_err("invalid existing fixture timestamp should be rejected");
    assert!(fixture_error.contains("also-not-a-date"));
    Ok(())
}

#[test]
fn determinism_regression_fixture_refresh_rejects_time_regression() -> Result<(), String> {
    let mut fixture =
        regression_fixture_for_mismatch(5, b"refresh-regression", b"expected", b"observed")
            .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.captured_at = "2026-05-16T00:00:00Z".to_string();
    fixture.last_verified_at = "2026-05-17T00:00:00Z".to_string();

    let captured_at_error = refresh_regression_fixture_verification(
        std::slice::from_ref(&fixture),
        "2026-05-15T23:59:59Z",
    )
    .expect_err("refresh should not predate fixture capture time");
    assert!(captured_at_error.contains("captured_at"));
    assert!(captured_at_error.contains("2026-05-16T00:00:00Z"));

    let last_verified_at_error = refresh_regression_fixture_verification(
        std::slice::from_ref(&fixture),
        "2026-05-16T12:00:00Z",
    )
    .expect_err("refresh should not move last_verified_at backward");
    assert!(last_verified_at_error.contains("last_verified_at"));
    assert!(last_verified_at_error.contains("2026-05-17T00:00:00Z"));
    Ok(())
}

#[test]
fn determinism_proptest_run_event_is_stable_and_sorted() -> Result<(), String> {
    let second =
        regression_fixture_for_mismatch(2, b"second", b"expected-second", b"observed-second")
            .ok_or_else(|| "second fixture should detect mismatch".to_owned())?;
    let first = regression_fixture_for_mismatch(1, b"first", b"expected-first", b"observed-first")
        .ok_or_else(|| "first fixture should detect mismatch".to_owned())?;

    let event = proptest_run_event(
        1024,
        3,
        &[second.clone(), first.clone(), second.clone()],
        vec![
            second.input_hash.clone(),
            first.input_hash.clone(),
            second.input_hash.clone(),
        ],
        12.5,
        60.0,
    )?;
    let rendered = serde_json::to_string(&event).map_err(|error| error.to_string())?;
    let replay: DeterminismProptestRunEvent =
        serde_json::from_str(&rendered).map_err(|error| error.to_string())?;

    let mut expected_hashes = vec![first.input_hash, second.input_hash];
    expected_hashes.sort();
    assert_eq!(event, replay);
    assert_eq!(event.schema, "ee.test_event.v1");
    assert_eq!(event.kind, "proptest_run");
    assert_eq!(event.axes_count, 6);
    assert_eq!(event.cases_sampled, 1024);
    assert_eq!(event.cases_passed, 1021);
    assert_eq!(event.cases_failed, 3);
    assert_eq!(event.new_regressions, expected_hashes);
    assert_eq!(event.stale_regressions_flagged, event.new_regressions);
    Ok(())
}

#[test]
fn determinism_proptest_run_event_rejects_impossible_counts_and_times() -> Result<(), String> {
    let count_error = proptest_run_event(1, 2, &[], Vec::new(), 0.0, 60.0)
        .expect_err("failed cases above sampled cases should be rejected");
    assert!(count_error.contains("cases_failed 2 exceeds cases_sampled 1"));

    let elapsed_error = proptest_run_event(1, 0, &[], Vec::new(), f64::NAN, 60.0)
        .expect_err("non-finite elapsed time should be rejected");
    assert!(elapsed_error.contains("invalid elapsed_seconds"));

    let budget_error = proptest_run_event(1, 0, &[], Vec::new(), 1.0, -1.0)
        .expect_err("negative budget should be rejected");
    assert!(budget_error.contains("invalid budget_seconds"));
    Ok(())
}

#[test]
fn determinism_preflight_event_replays_loaded_fixtures_and_flags_stale() -> Result<(), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: true,
        include_anti_pattern_first: true,
        output_redaction_enabled: true,
        redaction_level: RedactionLevel::Strict,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };

    let fresh_input = regression_input_for_pack_case(
        "fresh preflight replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
    )?;
    let stale_input = regression_input_for_pack_case(
        "stale preflight replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        99,
        &specs,
    )?;
    let fresh_bytes = serde_json::to_vec(&fresh_input).map_err(|error| error.to_string())?;
    let stale_bytes = serde_json::to_vec(&stale_input).map_err(|error| error.to_string())?;
    let fresh_expected = replay_pack_case_input_bytes(&fresh_input)?;
    let stale_expected = replay_pack_case_input_bytes(&stale_input)?;

    let mut fresh = regression_fixture_for_mismatch(
        42,
        &fresh_bytes,
        &fresh_expected,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fresh fixture should detect mismatch".to_owned())?;
    fresh.last_verified_at = "2026-05-01T00:00:00Z".to_string();
    let mut stale = regression_fixture_for_mismatch(
        99,
        &stale_bytes,
        &stale_expected,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "stale fixture should detect mismatch".to_owned())?;
    stale.last_verified_at = "2026-01-01T00:00:00Z".to_string();

    persist_regression_fixture(tempdir.path(), &stale)?;
    persist_regression_fixture(tempdir.path(), &fresh)?;
    let event =
        regression_fixture_preflight_event(tempdir.path(), "2026-05-16T00:00:00Z", 90, 0.25, 60.0)?;

    assert_eq!(event.schema, "ee.test_event.v1");
    assert_eq!(event.kind, "proptest_run");
    assert_eq!(event.cases_sampled, 2);
    assert_eq!(event.cases_passed, 2);
    assert_eq!(event.cases_failed, 0);
    assert!(event.new_regressions.is_empty());
    assert_eq!(event.stale_regressions_flagged, vec![stale.input_hash]);
    Ok(())
}

#[test]
fn determinism_preflight_event_rejects_replay_hash_drift_before_sampling() -> Result<(), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let specs = vec![(8, 900, 700, 1), (13, 500, 950, 3), (5, 650, 875, 2)];
    let budget = TokenBudget::new(64).map_err(|error| format!("{error:?}"))?;
    let options = PackAssemblyOptions {
        include_coverage_fill: true,
        include_anti_pattern_first: true,
        output_redaction_enabled: true,
        redaction_level: RedactionLevel::Strict,
        lod_budget_shares: None,
        mmr_relevance_weight: DEFAULT_MMR_RELEVANCE_WEIGHT,
        relevance_floor: None,
        arena_mode: ArenaMode::Disabled,
    };
    let input = regression_input_for_pack_case(
        "drifted preflight replay".to_string(),
        budget,
        ContextPackProfile::Balanced,
        options,
        42,
        &specs,
    )?;
    let input_bytes = serde_json::to_vec(&input).map_err(|error| error.to_string())?;
    let expected = replay_pack_case_input_bytes(&input)?;
    let mut fixture = regression_fixture_for_mismatch(
        42,
        &input_bytes,
        &expected,
        b"synthetic nondeterministic output",
    )
    .ok_or_else(|| "fixture should detect mismatch".to_owned())?;
    fixture.expected_hash = hash_bytes(b"stale expected bytes");
    fixture.observed_hash_run1 = fixture.expected_hash.clone();

    write_corrupt_regression_fixture_for_test(tempdir.path(), &fixture)?;
    let error =
        regression_fixture_preflight_event(tempdir.path(), "2026-05-16T00:00:00Z", 90, 0.25, 60.0)
            .expect_err("preflight should reject replay drift before emitting an event");

    assert!(error.contains("expected_hash"));
    assert!(error.contains(&fixture.input_hash));
    Ok(())
}

#[test]
fn determinism_regression_fixtures_replay_before_sampling() -> Result<(), String> {
    verify_loaded_regression_fixture_replays(Path::new(REGRESSION_FIXTURE_DIR)).map(|_| ())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1024))]

    #[test]
    fn query_parser_never_panics_on_arbitrary_bytes(data in prop::collection::vec(any::<u8>(), 0..4096)) {
        let input = String::from_utf8_lossy(&data);
        let parsed = parse_search_query(&input);
        let printed = parsed.to_string();
        let reparsed = parse_search_query(&printed);

        prop_assert_eq!(reparsed, parsed);
    }

    #[test]
    fn query_parser_parse_print_roundtrips(chars in prop::collection::vec(any::<char>(), 0..512)) {
        let input: String = chars.into_iter().collect();
        let parsed = parse_search_query(&input);
        let printed = parsed.to_string();
        let reparsed = parse_search_query(&printed);

        prop_assert_eq!(reparsed, parsed);
    }

    #[test]
    fn pack_selection_respects_token_budget(
        budget_raw in 1_u32..=400,
        specs in candidate_specs(),
    ) {
        let budget = TokenBudget::new(budget_raw)
            .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        let candidates = candidates_from_specs(specs).map_err(TestCaseError::fail)?;

        let draft = assemble_draft("property pack budget", budget, candidates)
            .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        let selected_tokens: u32 = draft.items.iter().map(|item| item.estimated_tokens).sum();

        prop_assert_eq!(draft.used_tokens, selected_tokens);
        prop_assert!(draft.used_tokens <= budget.max_tokens());
        prop_assert_eq!(draft.selection_audit.budget_used, draft.used_tokens);
        prop_assert_eq!(draft.selection_audit.budget_limit, budget.max_tokens());
        prop_assert_eq!(
            draft.selection_audit.selected_count,
            draft.items.len(),
        );
        prop_assert_eq!(
            draft.selection_audit.omitted_count,
            draft.omitted.len(),
        );
        for item in &draft.items {
            prop_assert!(item.estimated_tokens > 0);
        }
        for omission in &draft.omitted {
            prop_assert!(omission.estimated_tokens > 0);
        }
        for step in &draft.selection_audit.steps {
            prop_assert!(step.objective_value.is_finite());
            prop_assert!(step.token_cost > 0);
        }
    }

    #[test]
    fn seeded_pack_assembly_replays_byte_identical_output(
        budget_raw in 1_u32..=400,
        seed in determinism_seed(),
        profile_raw in any::<u8>(),
        options in pack_options(),
        query_suffix in "[a-z0-9 _-]{0,48}",
        specs in candidate_specs(),
    ) {
        let budget = TokenBudget::new(budget_raw)
            .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        let specs_for_fixture = specs.clone();
        let candidates = candidates_from_specs(specs).map_err(TestCaseError::fail)?;
        let query = format!("property pack determinism {query_suffix}");
        let profile = profile_for(profile_raw);

        let first = assemble_draft_with_profile_and_options_seeded(
            profile,
            query.clone(),
            budget,
            candidates.clone(),
            options,
            &Deterministic::from_seed(seed),
        )
        .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        let replay = assemble_draft_with_profile_and_options_seeded(
            profile,
            query.clone(),
            budget,
            candidates.clone(),
            options,
            &Deterministic::from_seed(seed),
        )
        .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        let reordered = assemble_draft_with_profile_and_options_seeded(
            profile,
            query.clone(),
            budget,
            deterministic_reordered(candidates, seed),
            options,
            &Deterministic::from_seed(seed),
        )
        .map_err(|error| TestCaseError::fail(format!("{error:?}")))?;
        let first_bytes = draft_bytes(&first);
        let replay_bytes = draft_bytes(&replay);
        let reordered_bytes = draft_bytes(&reordered);

        persist_pack_case_regression_if_mismatch(
            Path::new(REGRESSION_FIXTURE_DIR),
            query.clone(),
            budget,
            profile,
            options,
            seed,
            &specs_for_fixture,
            &first_bytes,
            &replay_bytes,
        )
        .map_err(TestCaseError::fail)?;
        prop_assert_eq!(&first_bytes, &replay_bytes);

        persist_pack_case_regression_if_mismatch(
            Path::new(REGRESSION_FIXTURE_DIR),
            query,
            budget,
            profile,
            options,
            seed,
            &specs_for_fixture,
            &first_bytes,
            &reordered_bytes,
        )
        .map_err(TestCaseError::fail)?;
        prop_assert_eq!(first_bytes, reordered_bytes);
    }
}

/// bd-gjj6t: map one classified `ee` failure onto proptest. A deadline
/// cancellation did not complete: it is counted, printed with its site,
/// elapsed time and raw output, and REJECTED, so proptest neither shrinks it
/// nor counts it as a pass. Any other failure fails the case.
fn replay_case_error(
    case: usize,
    did_not_complete: &std::sync::atomic::AtomicUsize,
    failure: EeFailure,
) -> TestCaseError {
    match failure {
        EeFailure::DidNotComplete(report) => {
            did_not_complete.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            eprintln!("F5 DID-NOT-COMPLETE case {case}: {report}");
            TestCaseError::reject(format!("did not complete (deadline): {report}"))
        }
        EeFailure::Failed(message) => TestCaseError::fail(message),
    }
}

#[test]
fn context_pack_json_replays_across_copied_store_tuple() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut config = ProptestConfig::with_cases(16);
    // bd-gjj6t: at most 3 did-not-complete cases. A host that cannot finish a
    // pack inside ee's 60 s runtime budget then ends fast, with proptest's
    // distinct "Too many global rejects", never with a determinism verdict.
    config.max_global_rejects = 3;
    config.source_file = Some(file!());
    config.test_name = Some(concat!(
        module_path!(),
        "::context_pack_json_replays_across_copied_store_tuple"
    ));
    let mut runner = proptest::test_runner::TestRunner::new(config);
    let cases = AtomicUsize::new(0);
    let did_not_complete = AtomicUsize::new(0);
    let strategy = (
        prop::collection::vec(0_u8..=7, 1..=6),
        any::<u8>(),
        any::<u8>(),
        64_u32..=512,
        1_u32..=16,
        1_u64..=2,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
    );
    let result = runner.run(
        &strategy,
        |(
            memory_shapes,
            query_raw,
            profile_raw,
            max_tokens,
            candidate_pool,
            read_pool_size,
            pin_snapshot,
            no_coverage_fill,
            no_rendered_text,
            no_skipped,
            no_meta,
        )| {
            let case = cases.fetch_add(1, Ordering::SeqCst) + 1;
            let source =
                tempfile::tempdir().map_err(|error| TestCaseError::fail(error.to_string()))?;
            let clone =
                tempfile::tempdir().map_err(|error| TestCaseError::fail(error.to_string()))?;
            setup_context_tuple_workspace(
                source.path(),
                &memory_shapes,
                read_pool_size,
                pin_snapshot,
            )
            .map_err(|failure| replay_case_error(case, &did_not_complete, failure))?;
            copy_dir_all(&source.path().join(".ee"), &clone.path().join(".ee"))
                .map_err(TestCaseError::fail)?;

            let query = context_query_for(query_raw);
            let profile = profile_for(profile_raw);
            let args = context_cli_args(
                query,
                profile,
                max_tokens,
                candidate_pool,
                no_coverage_fill,
                no_rendered_text,
                no_skipped,
                no_meta,
            );

            let copied_args = args_with_copied_store(&args, clone.path());
            let source_bytes = context_canonical_json_bytes(source.path(), &args)
                .map_err(|failure| replay_case_error(case, &did_not_complete, failure))?;

            // Pack hash v7 binds the canonical database address. Restore the
            // untouched snapshot at that address for full byte equality. Keep
            // the first run's store separate, including its new ledger row.
            let store = source.path().join(".ee");
            fs::rename(&store, source.path().join("first-run"))
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            copy_dir_all(&clone.path().join(".ee"), &store).map_err(TestCaseError::fail)?;
            let clone_bytes = context_canonical_json_bytes(source.path(), &args)
                .map_err(|failure| replay_case_error(case, &did_not_complete, failure))?;

            if let Some(offset) = first_diff_byte_offset(&source_bytes, &clone_bytes) {
                return Err(TestCaseError::fail(format!(
                    "same-address replay differs at {offset}: {:?} vs {:?}",
                    diff_window(&source_bytes, offset),
                    diff_window(&clone_bytes, offset)
                )));
            }
            prop_assert_eq!(hash_bytes(&source_bytes), hash_bytes(&clone_bytes));
            prop_assert_eq!(&source_bytes, &clone_bytes);

            // A byte copy at a different address retains the same ordered
            // selections, but must never inherit the original store identity.
            let moved_bytes = context_canonical_json_bytes(source.path(), &copied_args)
                .map_err(|failure| replay_case_error(case, &did_not_complete, failure))?;
            let pack = |bytes: &[u8]| -> Result<serde_json::Value, TestCaseError> {
                let mut value: serde_json::Value = serde_json::from_slice(bytes)
                    .map_err(|error| TestCaseError::fail(error.to_string()))?;
                Ok(value["data"]["pack"].take())
            };
            let original = pack(&source_bytes)?;
            let moved = pack(&moved_bytes)?;
            prop_assert!(original["items"].is_array());
            prop_assert_eq!(&original["items"], &moved["items"]);
            prop_assert!(original["hash"].is_string() && moved["hash"].is_string());
            prop_assert_ne!(&original["hash"], &moved["hash"]);
            Ok(())
        },
    );
    eprintln!(
        "F5 cases run: {}, did-not-complete (deadline) rejections: {}",
        cases.load(Ordering::SeqCst),
        did_not_complete.load(Ordering::SeqCst)
    );
    if let Err(error) = result {
        panic!("{error}");
    }
}

/// bd-gjj6t control inputs: (name, exit code, stdout, expected DID-NOT-COMPLETE).
const DEADLINE_CANCEL_JSON: &str = r#"{"schema":"ee.error.v2","error":{"code":"cancelled","message":"Deadline exceeded.","severity":"low","details":{"cancelKind":"deadline","cancelClass":"budget_exhausted"}}}"#;

fn classifier_samples() -> Vec<(&'static str, Option<i32>, String, bool)> {
    vec![
        (
            "deadline cancellation",
            Some(1),
            DEADLINE_CANCEL_JSON.to_owned(),
            true,
        ),
        (
            "user cancellation",
            Some(1),
            DEADLINE_CANCEL_JSON.replace(r#""cancelKind":"deadline""#, r#""cancelKind":"user""#),
            false,
        ),
        (
            "storage error",
            Some(3),
            r#"{"schema":"ee.error.v2","error":{"code":"storage","message":"database query returned malformed row"}}"#
                .to_owned(),
            false,
        ),
        (
            "budget_exhausted code without a cancel",
            Some(1),
            r#"{"schema":"ee.error.v2","error":{"code":"budget_exhausted","details":{"cancelKind":"deadline"}}}"#
                .to_owned(),
            false,
        ),
        (
            "unparseable output",
            Some(1),
            "Deadline exceeded.".to_owned(),
            false,
        ),
        (
            "zero exit with the same JSON",
            Some(0),
            DEADLINE_CANCEL_JSON.to_owned(),
            false,
        ),
        (
            "killed by a signal (no exit code) with the same JSON",
            None,
            DEADLINE_CANCEL_JSON.to_owned(),
            false,
        ),
    ]
}

/// Every sample the classifier gets wrong, by name.
fn classifier_mismatches(classifier: fn(Option<i32>, &str) -> bool) -> Vec<&'static str> {
    classifier_samples()
        .into_iter()
        .filter(|(_, code, stdout, expected)| classifier(*code, stdout) != *expected)
        .map(|(name, ..)| name)
        .collect()
}

fn stub_never_did_not_complete(_code: Option<i32>, _stdout: &str) -> bool {
    false
}

fn stub_always_did_not_complete(_code: Option<i32>, _stdout: &str) -> bool {
    true
}

/// bd-gjj6t controls, seen red BY BEHAVIOUR: a stub that never answers
/// DID-NOT-COMPLETE must get the deadline case wrong; a stub that always does
/// must get every negative wrong; the real classifier must get none wrong.
#[test]
fn deadline_classifier_controls_red_with_stubs_green_with_real() {
    let never = classifier_mismatches(stub_never_did_not_complete);
    eprintln!("RED control (stub: never DID-NOT-COMPLETE) mismatches: {never:?}");
    assert_eq!(never, ["deadline cancellation"], "stub-never red control");

    let always = classifier_mismatches(stub_always_did_not_complete);
    eprintln!("RED control (stub: always DID-NOT-COMPLETE) mismatches: {always:?}");
    assert_eq!(
        always,
        [
            "user cancellation",
            "storage error",
            "budget_exhausted code without a cancel",
            "unparseable output",
            "zero exit with the same JSON",
            "killed by a signal (no exit code) with the same JSON",
        ],
        "stub-always red control"
    );

    let real = classifier_mismatches(is_deadline_cancellation);
    eprintln!("GREEN (real classifier) mismatches: {real:?}");
    assert!(real.is_empty(), "real classifier mismatches: {real:?}");
}
