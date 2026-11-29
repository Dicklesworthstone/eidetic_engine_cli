//! Support-bundle perf compare adapter coverage for mwjq.7.
//!
//! These tests use small synthetic bundles and verify only normalized summaries:
//! source hashes, section presence, profile labels, redaction posture, and stable
//! degradation codes. Raw bundle contents must not appear in compare output.

use std::fs;
use std::path::PathBuf;

use ee::core::perf_forensics::{
    check_perf_budget_report, compare_artifact_summary_files, compare_normalized_artifacts,
};
use ee::core::support_bundle::{
    BundleManifest, ManifestEntry, SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
    summarize_bundle_for_perf_compare,
};
use ee::models::{
    ArtifactDegradationSeverity, ArtifactKind, RedactionPosture, SummaryDegradationCode,
};
use insta::assert_snapshot;
use serde::Serialize;
use serde_json::{Value, json};

type TestResult = Result<(), String>;

const PROFILE_EVIDENCE_FILE: &str = "profile_evidence.json";
const SCALE_BENCHMARK_SUMMARY_FILE: &str = "scale_benchmark_summary.json";
const SCALE_FIXTURE_MANIFEST_FILE: &str = "scale_fixture_manifest.json";
const CACHE_REPORTS_FILE: &str = "scale_cache_reports.json";
const WRITE_QUEUE_REPORT_FILE: &str = "scale_write_queue_report.json";
const PERFORMANCE_EXPLAIN_SAMPLES_FILE: &str = "scale_performance_explain_samples.json";
const TRIAGE_SUMMARY_FILE: &str = "scale_triage_summary.json";
const SWARM_REPLAY_SUMMARY_FILE: &str = "swarm_replay_summary.json";
const SWARM_BRIEF_SUMMARY_FILE: &str = "swarm_brief_summary.json";
const MANIFEST_FILE: &str = "manifest.json";

struct SyntheticBundle {
    _tempdir: tempfile::TempDir,
    path: PathBuf,
}

struct FileSpec {
    path: &'static str,
    content: String,
    declared_content: Option<String>,
    redacted: bool,
}

fn profile_evidence(profile: &str) -> String {
    json!({
        "schema": "ee.support_bundle.profile_evidence.v1",
        "redactionStatus": "profile_name_only",
        "profile": {
            "activeProfile": profile,
            "recommendedProfile": profile,
            "effectiveProfile": profile,
            "source": "test_fixture",
            "confidence": "high",
            "reasons": ["synthetic support bundle"]
        }
    })
    .to_string()
}

fn complete_files(profile: &str) -> Vec<FileSpec> {
    vec![
        FileSpec {
            path: PROFILE_EVIDENCE_FILE,
            content: profile_evidence(profile),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: SCALE_BENCHMARK_SUMMARY_FILE,
            content: json!({
                "schema": "ee.support_bundle.scale_benchmark_summary.v1",
                "swarmSmokeReports": [
                    {
                        "schema": "ee.swarm_contention.report.v1",
                        "scenario": "mixed_read_write_contention",
                        "processCount": 4,
                        "successCount": 4,
                        "failureCount": 0,
                        "totalDurationMs": 42
                    }
                ]
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: SCALE_FIXTURE_MANIFEST_FILE,
            content: json!({
                "schema": "ee.support_bundle.scale_fixture_manifest.v1",
                "manifest": {"fixtures": ["portable", "swarm"]}
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: CACHE_REPORTS_FILE,
            content: json!({
                "schema": "ee.support_bundle.scale_cache_reports.v1",
                "database": {"memoryCount": 12}
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: WRITE_QUEUE_REPORT_FILE,
            content: json!({
                "schema": "ee.support_bundle.write_queue_report.v1",
                "status": "not_attached"
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: PERFORMANCE_EXPLAIN_SAMPLES_FILE,
            content: json!({
                "schema": "ee.support_bundle.performance_explain_samples.v1",
                "sampleCount": 2,
                "samples": [
                    {"contentHash": "hash-a"},
                    {"contentHash": "hash-b"}
                ]
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: TRIAGE_SUMMARY_FILE,
            content: json!({
                "schema": "ee.support_bundle.scale_triage.v1",
                "ownerSignals": []
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        // Perf compare has required both swarm sections since 88e18ac50 and
        // bb7bdbb65; a bundle without them is degraded, not complete.
        FileSpec {
            path: SWARM_REPLAY_SUMMARY_FILE,
            content: json!({
                "schema": "ee.support_bundle.swarm_replay_summary.v1",
                "status": "available",
                "counts": {
                    "summarizedReplayCount": 1,
                    "omittedReplayCount": 0,
                    "malformedReplayCount": 0
                }
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
        FileSpec {
            path: SWARM_BRIEF_SUMMARY_FILE,
            content: json!({
                "schema": "ee.support_bundle.swarm_brief_summary.v1",
                "resourcePressurePosture": "low",
                "counts": {
                    "readyWorkCount": 3,
                    "blockedWorkCount": 1,
                    "activeConflictCount": 0,
                    "degradedCount": 0
                }
            })
            .to_string(),
            declared_content: None,
            redacted: true,
        },
    ]
}

fn write_bundle(
    name: &str,
    schema: &str,
    files: Vec<FileSpec>,
    redaction_applied: bool,
) -> Result<SyntheticBundle, String> {
    let tempdir = tempfile::Builder::new()
        .prefix("ee-support-bundle-perf-")
        .tempdir()
        .map_err(|error| format!("tempdir: {error}"))?;
    let path = tempdir.path().join(name);
    fs::create_dir_all(&path).map_err(|error| format!("create bundle dir: {error}"))?;

    let mut entries = Vec::new();
    for file in files {
        fs::write(path.join(file.path), &file.content)
            .map_err(|error| format!("write {}: {error}", file.path))?;
        let declared_content = file.declared_content.as_deref().unwrap_or(&file.content);
        entries.push(ManifestEntry {
            path: file.path.to_owned(),
            size_bytes: file.content.len() as u64,
            content_hash: hash(declared_content),
            redacted: file.redacted,
        });
    }
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let total_size_bytes = entries
        .iter()
        .fold(0u64, |total, entry| total.saturating_add(entry.size_bytes));

    let manifest = BundleManifest {
        schema: schema.to_owned(),
        bundle_id: name.to_owned(),
        created_at: "2026-05-08T00:00:00Z".to_owned(),
        workspace_path: "/redacted/workspace".to_owned(),
        ee_version: "0.1.0-test".to_owned(),
        files: entries,
        total_size_bytes,
        redaction_applied,
        redaction_reasons: vec!["synthetic_redaction".to_owned()],
    };
    let manifest_json = serde_json::to_string_pretty(&manifest)
        .map_err(|error| format!("manifest json: {error}"))?;
    fs::write(path.join(MANIFEST_FILE), manifest_json)
        .map_err(|error| format!("write manifest: {error}"))?;

    Ok(SyntheticBundle {
        _tempdir: tempdir,
        path,
    })
}

fn hash(content: &str) -> String {
    blake3::hash(content.as_bytes()).to_hex().to_string()
}

fn metric_value(summary: &ee::models::ArtifactSummary, metric: &str) -> Result<f64, String> {
    summary
        .metrics
        .get(metric)
        .and_then(|value| value.value)
        .ok_or_else(|| format!("missing metric {metric}"))
}

fn has_degradation(
    summary: &ee::models::ArtifactSummary,
    code: SummaryDegradationCode,
    field_fragment: &str,
) -> bool {
    summary.degraded.iter().any(|degradation| {
        degradation.code == code
            && degradation
                .field_path
                .as_deref()
                .is_some_and(|field| field.contains(field_fragment))
    })
}

fn snapshot_value<T: Serialize>(value: &T) -> Result<String, String> {
    let mut value = serde_json::to_value(value).map_err(|error| error.to_string())?;
    scrub_snapshot_value(&mut value);
    serde_json::to_string_pretty(&value).map_err(|error| error.to_string())
}

fn scrub_snapshot_value(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for (key, child) in object.iter_mut() {
                scrub_snapshot_value(child);
                scrub_value_for_key(key, child);
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub_snapshot_value(item);
            }
        }
        Value::String(text) => {
            *text = scrub_string(text);
        }
        Value::Number(_) | Value::Bool(_) | Value::Null => {}
    }
}

fn scrub_value_for_key(key: &str, value: &mut Value) {
    let normalized = key.to_ascii_lowercase();
    if normalized.contains("hash") {
        if value.is_string() {
            *value = Value::String("[HASH]".to_owned());
        }
    } else if normalized == "sourcepath" && value.is_string() {
        *value = Value::String("[BUNDLE_PATH]".to_owned());
    }
}

fn looks_like_timestamp(text: &str) -> bool {
    text.len() >= 20
        && text.as_bytes().get(4) == Some(&b'-')
        && text.as_bytes().get(7) == Some(&b'-')
        && text.as_bytes().get(10) == Some(&b'T')
        && (text.ends_with('Z') || text.contains("+00:00"))
}

fn scrub_string(text: &str) -> String {
    if looks_like_timestamp(text) {
        return "[TIMESTAMP]".to_owned();
    }

    let mut output = String::with_capacity(text.len());
    let mut hex_run = String::new();
    let mut changed = false;

    for character in text.chars() {
        if character.is_ascii_hexdigit() {
            hex_run.push(character);
        } else {
            if hex_run.len() >= 32 {
                output.push_str("[HASH]");
                changed = true;
            } else {
                output.push_str(&hex_run);
            }
            hex_run.clear();
            output.push(character);
        }
    }

    if hex_run.len() >= 32 {
        output.push_str("[HASH]");
        changed = true;
    } else {
        output.push_str(&hex_run);
    }

    if changed { output } else { text.to_owned() }
}

#[test]
fn complete_bundle_summarizes_redacted_sections_and_hashes() -> TestResult {
    let bundle = write_bundle(
        "complete-portable",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        complete_files("portable"),
        true,
    )?;

    let summary =
        summarize_bundle_for_perf_compare(&bundle.path).map_err(|error| error.message())?;

    assert_eq!(summary.artifact_kind, ArtifactKind::SupportBundleManifest);
    assert_eq!(summary.redaction, RedactionPosture::Redacted);
    assert_eq!(
        summary
            .profile
            .as_ref()
            .map(|profile| profile.profile_name.as_str()),
        Some("portable")
    );
    assert!(summary.degraded.is_empty());
    assert_eq!(summary.content_hash, summary.observed_hash);
    assert_eq!(
        metric_value(&summary, "section.profile_evidence.present")?,
        1.0
    );
    assert_eq!(
        metric_value(&summary, "section.benchmark_summary.present")?,
        1.0
    );
    assert_eq!(
        metric_value(&summary, "section.cache_reports.present")?,
        1.0
    );
    assert_eq!(
        metric_value(&summary, "performance_explain.sample_count")?,
        2.0
    );
    assert_eq!(
        metric_value(&summary, "swarm_contention.report_count")?,
        1.0
    );

    let rendered = serde_json::to_string(&summary).map_err(|error| error.to_string())?;
    assert!(
        !rendered.contains("sk_live"),
        "summary must not include raw secret-like bundle content"
    );
    assert_snapshot!("support_bundle_complete_summary", snapshot_value(&summary)?);

    Ok(())
}

#[test]
fn partial_bundle_reports_missing_sections_with_repairs() -> TestResult {
    let bundle = write_bundle(
        "partial-portable",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        vec![FileSpec {
            path: PROFILE_EVIDENCE_FILE,
            content: profile_evidence("portable"),
            declared_content: None,
            redacted: true,
        }],
        true,
    )?;

    let summary =
        summarize_bundle_for_perf_compare(&bundle.path).map_err(|error| error.message())?;

    assert_eq!(
        metric_value(&summary, "section.profile_evidence.present")?,
        1.0
    );
    assert_eq!(
        metric_value(&summary, "section.cache_reports.present")?,
        0.0
    );
    assert!(has_degradation(
        &summary,
        SummaryDegradationCode::MissingMetric,
        CACHE_REPORTS_FILE
    ));
    assert!(summary.degraded.iter().all(|degradation| {
        degradation
            .repair
            .as_deref()
            .is_some_and(|repair| !repair.is_empty())
    }));
    assert_snapshot!("support_bundle_partial_summary", snapshot_value(&summary)?);

    Ok(())
}

#[test]
fn tampered_bundle_reports_hash_mismatch_before_comparison() -> TestResult {
    let mut files = complete_files("workstation");
    for file in &mut files {
        if file.path == CACHE_REPORTS_FILE {
            file.declared_content = Some(
                json!({
                    "schema": "ee.support_bundle.scale_cache_reports.v1",
                    "database": {"memoryCount": 999}
                })
                .to_string(),
            );
        }
    }
    let bundle = write_bundle(
        "tampered-workstation",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        files,
        true,
    )?;

    let summary =
        summarize_bundle_for_perf_compare(&bundle.path).map_err(|error| error.message())?;

    assert_ne!(summary.content_hash, summary.observed_hash);
    assert!(has_degradation(
        &summary,
        SummaryDegradationCode::TamperedHash,
        CACHE_REPORTS_FILE
    ));
    assert!(summary.degraded.iter().any(|degradation| {
        degradation.code == SummaryDegradationCode::TamperedHash
            && degradation.severity == ArtifactDegradationSeverity::High
    }));
    assert_snapshot!(
        "support_bundle_tampered_hash_summary",
        snapshot_value(&summary)?
    );

    Ok(())
}

#[test]
fn mismatched_profile_bundles_degrade_compare_confidence() -> TestResult {
    let baseline = write_bundle(
        "baseline-portable",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        complete_files("portable"),
        true,
    )?;
    let candidate = write_bundle(
        "candidate-swarm",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        complete_files("swarm"),
        true,
    )?;
    let baseline_summary =
        summarize_bundle_for_perf_compare(&baseline.path).map_err(|error| error.message())?;
    let candidate_summary =
        summarize_bundle_for_perf_compare(&candidate.path).map_err(|error| error.message())?;

    let report = compare_normalized_artifacts(&baseline_summary, &candidate_summary);

    assert!(report.degraded.iter().any(|degradation| {
        degradation.code == "profile_mismatch"
            && degradation.affected_field.as_deref() == Some("profile")
    }));
    let rendered = serde_json::to_string(&report).map_err(|error| error.to_string())?;
    assert!(
        !rendered.contains("mixed_read_write_contention"),
        "compare output must not copy raw support-bundle report contents"
    );
    assert_snapshot!(
        "support_bundle_profile_mismatch_compare",
        snapshot_value(&report)?
    );

    Ok(())
}

/// `ee perf compare` and `ee perf budget check` take support bundle directories
/// directly. Before this, only these tests called the adapter, and both
/// commands refused a directory.
#[test]
fn perf_compare_and_budget_check_read_support_bundle_directories() -> TestResult {
    let baseline = write_bundle(
        "baseline-portable",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        complete_files("portable"),
        true,
    )?;
    let candidate = write_bundle(
        "candidate-swarm",
        SUPPORT_BUNDLE_MANIFEST_SCHEMA_V1,
        complete_files("swarm"),
        true,
    )?;

    let from_directories = compare_artifact_summary_files(&baseline.path, &candidate.path)
        .map_err(|error| error.message())?;
    let from_summaries = compare_normalized_artifacts(
        &summarize_bundle_for_perf_compare(&baseline.path).map_err(|error| error.message())?,
        &summarize_bundle_for_perf_compare(&candidate.path).map_err(|error| error.message())?,
    );
    assert_eq!(
        snapshot_value(&from_directories)?,
        snapshot_value(&from_summaries)?,
        "comparing two bundle directories must equal comparing their adapter summaries"
    );

    let matching =
        check_perf_budget_report("portable", &baseline.path).map_err(|error| error.message())?;
    assert_eq!(
        matching.artifact.artifact_id, "support-bundle:baseline-portable",
        "budget check must summarize the bundle, not refuse the directory"
    );
    assert_eq!(matching.artifact.profile.as_deref(), Some("portable"));
    assert!(
        !matching
            .degraded
            .iter()
            .any(|degradation| degradation.code == "profile_mismatch"),
        "a portable bundle checked against portable must not report a profile mismatch"
    );
    let mismatched =
        check_perf_budget_report("swarm", &baseline.path).map_err(|error| error.message())?;
    assert!(
        mismatched
            .degraded
            .iter()
            .any(|degradation| degradation.code == "profile_mismatch"),
        "a portable bundle checked against swarm must report a profile mismatch"
    );

    Ok(())
}

#[test]
fn unsupported_bundle_manifest_version_is_inconclusive() -> TestResult {
    let bundle = write_bundle(
        "unsupported-version",
        "ee.support_bundle.manifest.v0",
        complete_files("portable"),
        true,
    )?;

    let summary =
        summarize_bundle_for_perf_compare(&bundle.path).map_err(|error| error.message())?;

    assert!(has_degradation(
        &summary,
        SummaryDegradationCode::StaleSchemaVersion,
        "manifest.schema"
    ));
    assert!(summary.degraded.iter().any(|degradation| {
        degradation.code == SummaryDegradationCode::StaleSchemaVersion
            && degradation.severity == ArtifactDegradationSeverity::High
    }));

    Ok(())
}
