#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;
use std::{env, fs};

type TestResult = Result<(), String>;

pub struct GoldenTest {
    name: String,
    category: String,
}

impl GoldenTest {
    #[must_use]
    pub fn new(category: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            category: category.into(),
        }
    }

    fn golden_path(&self) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("golden")
            .join(&self.category)
            .join(format!("{}.golden", self.name))
    }

    pub fn assert_eq(&self, actual: &str) -> TestResult {
        let update_mode = env::var("UPDATE_GOLDEN").is_ok();

        if update_mode {
            self.update_golden(actual)?;
            return Ok(());
        }

        let expected = self.load_golden()?;
        if actual == expected {
            Ok(())
        } else {
            Err(self.format_diff(&expected, actual))
        }
    }

    fn load_golden(&self) -> Result<String, String> {
        let path = self.golden_path();
        fs::read_to_string(&path).map_err(|error| {
            format!(
                "Golden file not found: {}\nRun with UPDATE_GOLDEN=1 to create it.\nError: {}",
                path.display(),
                error
            )
        })
    }

    fn update_golden(&self, content: &str) -> TestResult {
        let path = self.golden_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "Failed to create golden directory {}: {}",
                    parent.display(),
                    error
                )
            })?;
        }
        fs::write(&path, content).map_err(|error| {
            format!("Failed to write golden file {}: {}", path.display(), error)
        })?;
        eprintln!("Updated golden file: {}", path.display());
        Ok(())
    }

    fn format_diff(&self, expected: &str, actual: &str) -> String {
        let expected_lines: Vec<&str> = expected.lines().collect();
        let actual_lines: Vec<&str> = actual.lines().collect();

        let mut diff = String::new();
        diff.push_str(&format!(
            "Golden test '{}::{}' failed.\n",
            self.category, self.name
        ));
        diff.push_str(&format!("Golden file: {}\n", self.golden_path().display()));
        diff.push_str("Run with UPDATE_GOLDEN=1 to update the golden file.\n\n");

        diff.push_str("--- expected\n");
        diff.push_str("+++ actual\n\n");

        let max_lines = expected_lines.len().max(actual_lines.len());
        for i in 0..max_lines {
            let exp = expected_lines.get(i);
            let act = actual_lines.get(i);
            match (exp, act) {
                (Some(e), Some(a)) if e == a => {
                    diff.push_str(&format!("  {}\n", e));
                }
                (Some(e), Some(a)) => {
                    diff.push_str(&format!("- {}\n", e));
                    diff.push_str(&format!("+ {}\n", a));
                }
                (Some(e), None) => {
                    diff.push_str(&format!("- {}\n", e));
                }
                (None, Some(a)) => {
                    diff.push_str(&format!("+ {}\n", a));
                }
                (None, None) => {}
            }
        }

        diff
    }
}

pub fn assert_golden(category: &str, name: &str, actual: &str) -> TestResult {
    GoldenTest::new(category, name).assert_eq(actual)
}

pub fn assert_json_golden(category: &str, name: &str, actual: &str) -> TestResult {
    let normalized = normalize_json_for_comparison(actual);
    GoldenTest::new(category, format!("{}.json", name)).assert_eq(&normalized)
}

fn normalize_json_for_comparison(json: &str) -> String {
    let mut normalized = json.trim().to_string();
    normalized.push('\n');
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;
    use ee::core::audit::{
        AuditDiffReport, AuditShowReport, AuditTimelineEntry, AuditTimelineReport,
        AuditVerifyReport, LinkedSnapshot, TimelinePagination, VerificationIssue,
    };
    use ee::core::curate::{CurateReviewAction, CurateReviewOptions, review_curation_candidate};
    use ee::core::swarm_brief::{
        SWARM_BRIEF_REDACTION_STATUS, SWARM_BRIEF_SCHEMA_V1, SwarmBriefAgentInventorySummary,
        SwarmBriefBead, SwarmBriefBeadsDependencyCycleSummary, SwarmBriefBvPick,
        SwarmBriefBvSummary, SwarmBriefCommit, SwarmBriefDegradation, SwarmBriefDirtyFile,
        SwarmBriefFileReservation, SwarmBriefHostProfileSummary, SwarmBriefRecommendation,
        SwarmBriefReport, SwarmBriefResourcePressureHint, SwarmBriefSourceFreshness,
        SwarmBriefSourceKind, SwarmBriefSourceProvenance, SwarmBriefSourceSnapshot,
        SwarmBriefSourceStatus, apply_swarm_brief_advice, parse_agent_mail_snapshot_json,
        parse_beads_json, parse_git_log,
    };
    use ee::db::{
        CreateCurationCandidateInput, CreateMemoryInput, CreateMemoryLinkInput,
        CreatePackItemInput, CreatePackRecordInput, CreateWorkspaceInput, DbConnection,
        MemoryLinkRelation, MemoryLinkSource, StoredAuditEntry,
    };
    use ee::models::{ProducerMetadata, WorkspaceId};
    use ee::output;
    use ee::policy::{SharePreviewCandidate, SharePreviewInput, build_share_preview};
    use ee::steward::{JobType, ManualRunner, RunOutcome, RunnerOptions};
    use std::path::Path;
    use std::process::{Command, Output};
    use std::sync::{Mutex, MutexGuard};
    use std::time::{SystemTime, UNIX_EPOCH};

    type TestResult = Result<(), String>;
    const DOCTOR_GOLDEN_WORKSPACE: &str = "tests/fixtures";
    const MISSING_GOLDEN_WORKSPACE: &str = "tests/fixtures/missing-ee-workspace";
    static SEARCH_WORKFLOW_LOCK: Mutex<()> = Mutex::new(());

    fn lock_search_workflow() -> MutexGuard<'static, ()> {
        SEARCH_WORKFLOW_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ee_binary_path() -> Result<PathBuf, String> {
        let cargo_path = PathBuf::from(env!(concat!("CARGO_BIN_", "EXE_ee")));
        if cargo_path.exists() {
            return Ok(cargo_path);
        }

        let current_exe = env::current_exe()
            .map_err(|error| format!("failed to resolve current test binary: {error}"))?;
        let debug_dir = current_exe.parent().and_then(Path::parent).ok_or_else(|| {
            format!(
                "failed to resolve debug directory from test binary {}",
                current_exe.display()
            )
        })?;
        let sibling = debug_dir.join("ee");
        if sibling.exists() {
            Ok(sibling)
        } else {
            Err(format!(
                "ee binary not found at {} or {}",
                cargo_path.display(),
                sibling.display()
            ))
        }
    }

    // Both plain helpers drop an inherited EE_WORKSPACE (bd-uuaa3): an exported
    // one would redirect every spawn that names no workspace, and no test here
    // can set it itself, since unsafe_code is forbidden.
    fn run_ee(args: &[&str]) -> Result<Output, String> {
        Command::new(ee_binary_path()?)
            .args(args)
            .env_remove("EE_WORKSPACE")
            .output()
            .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
    }

    thread_local! {
        /// The empty HOME the last deterministic-probe child ran with (raw and
        /// canonical spellings). `scrub_environment_paths` scrubs it to `<home>`.
        static ISOLATED_GOLDEN_HOME: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    fn run_ee_with_deterministic_external_probes(args: &[&str]) -> Result<Output, String> {
        let isolated_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/missing-ee-workspace/no-bin");
        let isolated_runtime_dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/.runtime");
        let isolated_home = tempfile::tempdir()
            .map_err(|error| format!("failed to create isolated HOME: {error}"))?;
        let mut spellings = vec![isolated_home.path().to_string_lossy().into_owned()];
        if let Ok(canonical) = isolated_home.path().canonicalize() {
            let canonical = canonical.to_string_lossy().into_owned();
            if !spellings.contains(&canonical) {
                spellings.push(canonical);
            }
        }
        // Longest first, so /private/var/.. is not half-rewritten through /var/..
        spellings.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
        ISOLATED_GOLDEN_HOME.with(|home| *home.borrow_mut() = spellings);
        let mut command = Command::new(ee_binary_path()?);
        command
            .args(args)
            .env("PATH", isolated_path)
            .env("XDG_RUNTIME_DIR", isolated_runtime_dir)
            .env("HOME", isolated_home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_CACHE_HOME");
        for (name, _) in env::vars_os() {
            if name.to_string_lossy().starts_with("EE_") {
                command.env_remove(name);
            }
        }
        command
            .output()
            .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
    }

    fn run_ee_with_isolated_workspace_discovery(
        args: &[&str],
        current_dir: &Path,
        registry_path: &Path,
    ) -> Result<Output, String> {
        let mut command = Command::new(ee_binary_path()?);
        command.args(args).current_dir(current_dir);
        for (name, _) in env::vars_os() {
            if name.to_string_lossy().starts_with("EE_") {
                command.env_remove(name);
            }
        }
        command
            .env("EE_WORKSPACE_REGISTRY", registry_path)
            .output()
            .map_err(|error| format!("failed to run isolated ee {}: {error}", args.join(" ")))
    }

    fn run_ee_offline(args: &[&str]) -> Result<Output, String> {
        Command::new(ee_binary_path()?)
            .env("EE_EMBED_DOWNLOAD", "off")
            .env_remove("EE_WORKSPACE")
            .args(args)
            .output()
            .map_err(|error| format!("failed to run offline ee {}: {error}", args.join(" ")))
    }

    fn unique_artifact_dir(prefix: &str) -> Result<PathBuf, String> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("clock moved backwards: {error}"))?
            .as_nanos();
        Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("ee-golden-artifacts")
            .join(format!("{prefix}-{}-{now}", std::process::id())))
    }

    fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }

    fn ensure_equal<T>(actual: &T, expected: &T, context: &str) -> TestResult
    where
        T: std::fmt::Debug + PartialEq,
    {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{context}: expected {expected:?}, got {actual:?}"))
        }
    }

    fn assert_status_json_golden(category: &str, name: &str, actual: &str) -> TestResult {
        let test = GoldenTest::new(category, name);
        if env::var("UPDATE_GOLDEN").is_ok() {
            return Ok(());
        }
        let expected = test.load_golden()?;
        let expected = serde_json::from_str::<serde_json::Value>(&expected)
            .map_err(|error| format!("parse deterministic status golden: {error}"))?;
        let mut actual = serde_json::from_str::<serde_json::Value>(actual)
            .map_err(|error| format!("parse live status JSON: {error}"))?;
        scrub_environment_paths(&mut actual);
        if expected
            .pointer("/data/workspace/repositoryRoot")
            .is_some_and(serde_json::Value::is_null)
            && actual
                .pointer("/data/workspace/repositoryRoot")
                .is_some_and(serde_json::Value::is_string)
        {
            ensure_equal(
                &actual["data"]["workspace"]["repositoryRoot"],
                &serde_json::json!("<workspace>"),
                "status workspace repositoryRoot in git checkout",
            )?;
            ensure_equal(
                &actual["data"]["workspace"]["subprojectPath"],
                &serde_json::json!("tests/fixtures"),
                "status workspace subprojectPath in git checkout",
            )?;
            actual["data"]["workspace"]["scopeKind"] = serde_json::json!("standalone");
            actual["data"]["workspace"]["repositoryRoot"] = serde_json::Value::Null;
            actual["data"]["workspace"]["repositoryFingerprint"] = serde_json::Value::Null;
            actual["data"]["workspace"]["subprojectPath"] = serde_json::Value::Null;
            actual["data"]["workspace"]["diagnostics"] = serde_json::json!([]);
        }
        ensure_status_typed_subtrees(&expected, "deterministic status golden")?;
        ensure_status_typed_subtrees(&actual, "live status response")?;
        ensure_same_json_shape(&actual, &expected, "/")?;
        ensure_equal_pointers(
            &actual,
            &expected,
            &[
                "/data/posture",
                "/data/capabilities",
                "/data/verificationPosture",
                "/data/verificationLedger",
                "/data/degraded",
                "/degraded",
            ],
            "status",
        )
    }

    fn assert_doctor_json_golden(category: &str, name: &str, actual: &str) -> TestResult {
        let test = GoldenTest::new(category, name);
        let expected = test.load_golden()?;
        let mut expected = serde_json::from_str::<serde_json::Value>(&expected)
            .map_err(|error| format!("parse deterministic doctor golden: {error}"))?;
        let mut actual = serde_json::from_str::<serde_json::Value>(actual)
            .map_err(|error| format!("parse live doctor JSON: {error}"))?;
        normalize_doctor_platform_variants(&mut expected);
        scrub_environment_paths(&mut actual);
        ee::obs::normalize_workspace_daemon_socket_paths_in_json(&mut actual);
        normalize_doctor_platform_variants(&mut actual);
        scrub_package_version_prose(&mut actual, env!("CARGO_PKG_VERSION"));
        ensure_doctor_typed_subtrees(&expected, "deterministic doctor golden")?;
        ensure_doctor_typed_subtrees(&actual, "live doctor response")?;

        if env::var("UPDATE_GOLDEN").is_ok() {
            ensure(
                cfg!(target_os = "linux"),
                "doctor golden updates must run on Linux, which owns the canonical contract",
            )?;
            for pointer in [
                "/data/posture",
                "/data/healthy",
                "/data/advisories",
                "/data/checks",
                "/degraded",
            ] {
                let replacement = actual
                    .pointer(pointer)
                    .cloned()
                    .ok_or_else(|| format!("live doctor response is missing {pointer}"))?;
                *expected
                    .pointer_mut(pointer)
                    .ok_or_else(|| format!("doctor golden is missing {pointer}"))? = replacement;
            }
            let updated = serde_json::to_string(&expected)
                .map_err(|error| format!("serialize deterministic doctor golden: {error}"))?
                + "\n";
            return test.update_golden(&updated);
        }

        ensure_same_json_shape(&actual, &expected, "/")?;
        ensure_equal_pointers(
            &actual,
            &expected,
            &[
                "/data/posture",
                "/data/healthy",
                "/data/advisories",
                "/data/checks",
                "/degraded",
            ],
            "doctor",
        )
    }

    // bd-9si0r. Agent goldens used to pin the release version as a literal, so
    // every Cargo.toml bump turned them red and each repair looked like a golden
    // regeneration. The goldens now store the `<scrubbed:eeVersion>` sentinel,
    // but only after the LIVE output is checked to carry the compiled package
    // version: a stale or wrong version still fails. Each helper takes the
    // version as a parameter so a test can simulate a release bump.

    const EE_VERSION_SENTINEL: &str = "<scrubbed:eeVersion>";

    /// `/data/version` must equal `package_version`; it is then replaced by the
    /// sentinel. Absent `/data/version` is left alone.
    fn scrub_live_package_version(
        value: &mut serde_json::Value,
        package_version: &str,
    ) -> TestResult {
        let Some(version) = value.pointer_mut("/data/version") else {
            return Ok(());
        };
        ensure(
            version.as_str() == Some(package_version),
            format!(
                "live /data/version {version} must equal the package version {package_version}"
            ),
        )?;
        *version = serde_json::Value::String(EE_VERSION_SENTINEL.to_owned());
        Ok(())
    }

    /// Byte-preserving form for compact goldens compared as raw stdout: the one
    /// `"version":"<package_version>"` occurrence is replaced, nothing else.
    fn scrub_live_package_version_text(
        stdout: &str,
        package_version: &str,
    ) -> Result<String, String> {
        let mut value: serde_json::Value = serde_json::from_str(stdout)
            .map_err(|error| format!("parse live JSON for version scrub: {error}"))?;
        if value.pointer("/data/version").is_none() {
            return Ok(stdout.to_owned());
        }
        scrub_live_package_version(&mut value, package_version)?;
        let needle = format!("\"version\":\"{package_version}\"");
        ensure(
            stdout.matches(&needle).count() == 1,
            format!("expected exactly one {needle} in the live output"),
        )?;
        Ok(stdout.replacen(
            &needle,
            &format!("\"version\":\"{EE_VERSION_SENTINEL}\""),
            1,
        ))
    }

    /// Doctor's install-posture advisory quotes the running, source, and
    /// installed versions in prose ("running version 0.15.2; ...").
    fn scrub_package_version_prose(value: &mut serde_json::Value, package_version: &str) {
        match value {
            serde_json::Value::String(text) => {
                let needle = format!("version {package_version}");
                if text.contains(&needle) {
                    *text = text.replace(&needle, &format!("version {EE_VERSION_SENTINEL}"));
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    scrub_package_version_prose(item, package_version);
                }
            }
            serde_json::Value::Object(map) => {
                for item in map.values_mut() {
                    scrub_package_version_prose(item, package_version);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn simulated_version_bump_keeps_agent_goldens_green_but_content_change_reds() -> TestResult {
        // A release bump changes the compiled version AND the live output
        // together. Render each golden as a binary at a version it never saw
        // would print, and the scrubbed result must equal the golden bytes.
        let bumped = "99.1.0";
        for name in ["agent_docs.json", "health_unavailable.json"] {
            let golden = GoldenTest::new("agent", name).load_golden()?;
            ensure(
                golden.contains(&format!("\"version\":\"{EE_VERSION_SENTINEL}\""))
                    && !golden.contains(env!("CARGO_PKG_VERSION")),
                format!("agent/{name} golden must store the sentinel, not a release literal"),
            )?;
            let live_at_bump = golden.replacen(EE_VERSION_SENTINEL, bumped, 1);
            ensure(
                scrub_live_package_version_text(&live_at_bump, bumped)? == golden,
                format!("agent/{name}: a pure version bump must stay green"),
            )?;
            // A binary reporting the wrong version is still red.
            ensure(
                scrub_live_package_version_text(&live_at_bump, "99.2.0").is_err(),
                format!("agent/{name}: a stale live version must fail"),
            )?;
            // A real content change in the same file is still red.
            let changed = live_at_bump.replacen(
                "\"schema\":\"ee.response.v2\"",
                "\"schema\":\"ee.response.v3\"",
                1,
            );
            ensure(
                changed != live_at_bump,
                format!("agent/{name}: content-change control did not apply"),
            )?;
            ensure(
                scrub_live_package_version_text(&changed, bumped)? != golden,
                format!("agent/{name}: a content change must still red"),
            )?;
        }

        let doctor = GoldenTest::new("agent", "doctor.json").load_golden()?;
        let expected: serde_json::Value =
            serde_json::from_str(&doctor).map_err(|error| error.to_string())?;
        ensure(
            !doctor.contains(env!("CARGO_PKG_VERSION")),
            "agent/doctor.json golden must not carry a release literal",
        )?;
        let mut live: serde_json::Value = serde_json::from_str(&doctor.replace(
            &format!("version {EE_VERSION_SENTINEL}"),
            &format!("version {bumped}"),
        ))
        .map_err(|error| error.to_string())?;
        ensure(live != expected, "doctor bump simulation did not apply")?;
        scrub_package_version_prose(&mut live, bumped);
        ensure(
            live == expected,
            "doctor prose: a pure version bump must stay green",
        )
    }

    /// Keep the Linux doctor contract exact while making the same golden
    /// portable to targets whose public doctor output intentionally reports
    /// different NUMA and daemon-socket capabilities.
    fn normalize_doctor_platform_variants(value: &mut serde_json::Value) {
        normalize_doctor_platform_variants_for_target(
            value,
            cfg!(target_os = "linux"),
            cfg!(target_os = "windows"),
        );
    }

    fn normalize_doctor_platform_variants_for_target(
        value: &mut serde_json::Value,
        preserve_linux_exact: bool,
        windows_paths: bool,
    ) {
        if preserve_linux_exact {
            return;
        }

        if windows_paths {
            normalize_windows_doctor_strings(value);
        }

        if let Some(checks) = value
            .pointer_mut("/data/checks")
            .and_then(serde_json::Value::as_array_mut)
        {
            for check in checks {
                let Some(name) = check
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .filter(|name| {
                        is_platform_specific_doctor_check(name)
                            || (windows_paths
                                && matches!(
                                    *name,
                                    "state_directory_permissions" | "state_file_permissions"
                                ))
                    })
                    .map(str::to_owned)
                else {
                    continue;
                };
                *check = serde_json::json!({
                    "name": name,
                    "platformVariant": "<normalized:platform-specific-doctor-check>",
                });
            }
        }

        if let Some(advisories) = value
            .pointer_mut("/data/advisories")
            .and_then(serde_json::Value::as_array_mut)
        {
            advisories.retain(|advisory| {
                !advisory
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(is_platform_specific_doctor_check)
            });
        }
    }

    fn is_platform_specific_doctor_check(name: &str) -> bool {
        matches!(name, "graph_numa_pin" | "daemon_socket_reachable")
    }

    fn normalize_windows_doctor_strings(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                for child in fields.values_mut() {
                    normalize_windows_doctor_strings(child);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    normalize_windows_doctor_strings(child);
                }
            }
            serde_json::Value::String(text) => {
                *text = text.replace('\\', "/").replace("ee.exe", "ee");
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    /// Compare every stable field and report ALL drift, with both values.
    ///
    /// The earlier form stopped at the first mismatched pointer and printed
    /// only its name, so a red said which field moved but not what it moved
    /// to, and every later field went unchecked. That made it impossible to
    /// tell a stale golden from a product regression without re-running with a
    /// debugger (bd-j4njd). Pass and fail are unchanged; only the report is.
    fn ensure_equal_pointers(
        actual: &serde_json::Value,
        expected: &serde_json::Value,
        pointers: &[&str],
        context: &str,
    ) -> TestResult {
        let render = |value: Option<&serde_json::Value>| {
            value.map_or_else(
                || "<absent>".to_owned(),
                |value| serde_json::to_string(value).unwrap_or_else(|error| error.to_string()),
            )
        };
        let drifted: Vec<String> = pointers
            .iter()
            .filter(|pointer| actual.pointer(pointer) != expected.pointer(pointer))
            .map(|pointer| {
                format!(
                    "{context}: stable field {pointer} drifted from its golden contract\n  expected: {}\n  actual:   {}",
                    render(expected.pointer(pointer)),
                    render(actual.pointer(pointer)),
                )
            })
            .collect();
        ensure(drifted.is_empty(), drifted.join("\n"))
    }

    fn scrub_environment_paths(value: &mut serde_json::Value) {
        scrub_rch_target_paths(value);
        let mut replacements = Vec::new();
        ISOLATED_GOLDEN_HOME.with(|home| {
            for spelling in home.borrow().iter() {
                replacements.push((spelling.clone(), "<home>"));
            }
        });
        if let Ok(current_exe) = env::current_exe()
            && let Some(target_dir) = current_exe
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
        {
            replacements.push((
                target_dir.to_string_lossy().into_owned(),
                "<cargoTargetDir>",
            ));
        }
        if let Some(target_dir) = env::var_os("CARGO_TARGET_DIR") {
            replacements.push((
                target_dir.to_string_lossy().into_owned(),
                "<cargoTargetDir>",
            ));
        }
        replacements.push((env!("CARGO_MANIFEST_DIR").to_owned(), "<workspace>"));
        if let Some(home) = env::var_os("HOME") {
            replacements.push((home.to_string_lossy().into_owned(), "<home>"));
        }
        replacements.push((
            "<cargoTargetDir>/release/ee".to_owned(),
            "<cargoTargetDir>/debug/ee",
        ));
        scrub_string_leaves(value, &replacements);
    }

    fn scrub_rch_target_paths(value: &mut serde_json::Value) {
        let target_prefix = format!("{}/.rch-target-", env!("CARGO_MANIFEST_DIR"));
        scrub_rch_target_path_leaves(value, &target_prefix);
    }

    fn scrub_rch_target_path_leaves(value: &mut serde_json::Value, target_prefix: &str) {
        match value {
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    scrub_rch_target_path_leaves(child, target_prefix);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    scrub_rch_target_path_leaves(child, target_prefix);
                }
            }
            serde_json::Value::String(text) => {
                let mut search_from = 0;
                while let Some(relative_start) = text[search_from..].find(target_prefix) {
                    let start = search_from + relative_start;
                    let target_name_start = start + target_prefix.len();
                    let Some(relative_end) = text[target_name_start..].find('/') else {
                        break;
                    };
                    let end = target_name_start + relative_end;
                    text.replace_range(start..end, "<cargoTargetDir>");
                    search_from = start + "<cargoTargetDir>".len();
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    fn scrub_string_leaves(value: &mut serde_json::Value, replacements: &[(String, &str)]) {
        match value {
            serde_json::Value::Object(map) => {
                for child in map.values_mut() {
                    scrub_string_leaves(child, replacements);
                }
            }
            serde_json::Value::Array(items) => {
                for child in items {
                    scrub_string_leaves(child, replacements);
                }
            }
            serde_json::Value::String(text) => {
                for (prefix, replacement) in replacements {
                    if !prefix.is_empty() {
                        *text = text.replace(prefix, replacement);
                    }
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    fn ensure_same_json_shape(
        actual: &serde_json::Value,
        expected: &serde_json::Value,
        pointer: &str,
    ) -> TestResult {
        match (actual, expected) {
            (serde_json::Value::Object(actual), serde_json::Value::Object(expected)) => {
                ensure(
                    actual.len() == expected.len()
                        && expected.keys().all(|key| actual.contains_key(key)),
                    format!("JSON object keys drifted at {pointer}"),
                )?;
                for (key, expected_value) in expected {
                    let child_pointer = format!("{}/{}", pointer.trim_end_matches('/'), key);
                    ensure_same_json_shape(
                        actual
                            .get(key)
                            .ok_or_else(|| format!("missing key {key} at {pointer}"))?,
                        expected_value,
                        &child_pointer,
                    )?;
                }
                Ok(())
            }
            (serde_json::Value::Array(actual), serde_json::Value::Array(expected)) => {
                let Some(expected_item) = expected.first() else {
                    return Ok(());
                };
                for (index, actual_item) in actual.iter().enumerate() {
                    ensure_same_json_shape(
                        actual_item,
                        expected.get(index).unwrap_or(expected_item),
                        &format!("{pointer}/{index}"),
                    )?;
                }
                Ok(())
            }
            (serde_json::Value::Null, serde_json::Value::Null)
            | (serde_json::Value::Bool(_), serde_json::Value::Bool(_))
            | (serde_json::Value::Number(_), serde_json::Value::Number(_))
            | (serde_json::Value::String(_), serde_json::Value::String(_)) => Ok(()),
            _ => Err(format!("JSON value type drifted at {pointer}")),
        }
    }

    #[test]
    fn json_shape_compares_corresponding_array_items() -> TestResult {
        let value = serde_json::json!([
            {"reason": null},
            {"reason": "storage_not_initialized"}
        ]);

        ensure_same_json_shape(&value, &value, "/")
    }

    #[test]
    fn doctor_platform_normalization_preserves_linux_and_canonicalizes_windows() -> TestResult {
        let original = serde_json::json!({
            "data": {
                "checks": [
                    {
                        "name": "graph_numa_pin",
                        "tier": "advisory",
                        "severity": "warning",
                        "message": "Graph NUMA pinning is unavailable on this platform."
                    },
                    {
                        "name": "daemon_socket_reachable",
                        "tier": "advisory",
                        "severity": "ok",
                        "message": "Unix-domain daemon sockets are not supported on this platform."
                    },
                    {
                        "name": "workspace",
                        "tier": "core",
                        "severity": "ok",
                        "message": "C:\\repo\\target\\debug\\ee.exe checked C:\\repo"
                    }
                ],
                "advisories": [
                    {
                        "name": "graph_numa_pin",
                        "severity": "warning",
                        "message": "Platform-specific optimization warning."
                    },
                    {
                        "name": "cass",
                        "severity": "warning",
                        "message": "Keep this advisory exact."
                    }
                ]
            }
        });

        let mut linux = original.clone();
        normalize_doctor_platform_variants_for_target(&mut linux, true, true);
        ensure_equal(
            &linux,
            &original,
            "Linux doctor normalization must preserve the full public contract",
        )?;

        let mut windows = original;
        normalize_doctor_platform_variants_for_target(&mut windows, false, true);
        let platform_sentinel = serde_json::json!({
            "name": "graph_numa_pin",
            "platformVariant": "<normalized:platform-specific-doctor-check>",
        });
        ensure_equal(
            &windows.pointer("/data/checks/0"),
            &Some(&platform_sentinel),
            "non-Linux NUMA details are canonicalized",
        )?;
        ensure_equal(
            &windows
                .pointer("/data/checks/1/platformVariant")
                .and_then(serde_json::Value::as_str),
            &Some("<normalized:platform-specific-doctor-check>"),
            "non-Unix daemon details are canonicalized",
        )?;
        ensure_equal(
            &windows
                .pointer("/data/checks/2/message")
                .and_then(serde_json::Value::as_str),
            &Some("C:/repo/target/debug/ee checked C:/repo"),
            "Windows separators and executable suffix are representation-only",
        )?;
        ensure_equal(
            &windows
                .pointer("/data/advisories/0/name")
                .and_then(serde_json::Value::as_str),
            &Some("cass"),
            "unrelated advisories remain exact after platform filtering",
        )?;
        ensure_equal(
            &windows
                .pointer("/data/advisories")
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            &Some(1),
            "platform-specific advisory duplicates are removed",
        )
    }

    fn ensure_status_typed_subtrees(value: &serde_json::Value, context: &str) -> TestResult {
        for pointer in [
            "/data/workspace",
            "/data/qos",
            "/data/rchWorkerPressure",
            "/data/verificationPosture",
            "/data/verificationLedger",
            "/data/hostCalibration",
            "/data/search",
            "/data/shardFanout",
        ] {
            ensure(
                value
                    .pointer(pointer)
                    .is_some_and(serde_json::Value::is_object),
                format!("{context}: {pointer} must remain an object"),
            )?;
        }
        ensure(
            value
                .pointer("/data/agentInventory/summary/totalCount")
                .is_some_and(serde_json::Value::is_number),
            format!("{context}: agent inventory totalCount must remain numeric"),
        )
    }

    fn ensure_doctor_typed_subtrees(value: &serde_json::Value, context: &str) -> TestResult {
        for pointer in [
            "/data/qos",
            "/data/rchWorkerPressure",
            "/data/verificationPosture",
            "/data/verificationLedger",
            "/data/hostCalibration",
        ] {
            ensure(
                value
                    .pointer(pointer)
                    .is_some_and(serde_json::Value::is_object),
                format!("{context}: {pointer} must remain an object"),
            )?;
        }
        for pointer in ["/data/advisories", "/data/checks"] {
            ensure(
                value
                    .pointer(pointer)
                    .is_some_and(serde_json::Value::is_array),
                format!("{context}: {pointer} must remain an array"),
            )?;
        }
        let checks = value
            .pointer("/data/checks")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("{context}: checks array missing"))?;
        for (index, check) in checks.iter().enumerate() {
            ensure(
                check
                    .get("severity")
                    .is_some_and(serde_json::Value::is_string),
                format!("{context}: check {index} severity must remain a string"),
            )?;
            ensure(
                check
                    .get("message")
                    .is_some_and(serde_json::Value::is_string),
                format!("{context}: check {index} message must remain a string"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn bayes_golden_fixtures_pin_backfill_and_outcome_contracts() -> TestResult {
        let fixtures = [
            (
                "jeffreys_default_backfill",
                include_str!("fixtures/golden/bayes/jeffreys_default_backfill.json"),
                "default_jeffreys",
                "migration.bayes_v1.applied",
            ),
            (
                "utility_derived_backfill",
                include_str!("fixtures/golden/bayes/utility_derived_backfill.json"),
                "from_utility",
                "memory.bayes_posterior_updated",
            ),
            (
                "feedback_replay_backfill",
                include_str!("fixtures/golden/bayes/feedback_replay_backfill.json"),
                "from_feedback_events",
                "memory.bayes_posterior_updated",
            ),
            (
                "outcome_update",
                include_str!("fixtures/golden/bayes/outcome_update.json"),
                "outcome_update",
                "outcome.bayes_update",
            ),
        ];

        for (name, raw, mode, action) in fixtures {
            let parsed: serde_json::Value = serde_json::from_str(raw)
                .map_err(|error| format!("{name} fixture must parse as JSON: {error}"))?;
            ensure_equal(
                &parsed["schema"],
                &serde_json::json!("ee.bayes.golden.v1"),
                &format!("{name} schema"),
            )?;
            ensure_equal(
                &parsed["mode"],
                &serde_json::json!(mode),
                &format!("{name} mode"),
            )?;
            ensure_equal(
                &parsed["audit"]["action"],
                &serde_json::json!(action),
                &format!("{name} audit action"),
            )?;
            ensure(
                parsed["memories"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()),
                format!("{name} has at least one memory fixture"),
            )?;
            ensure_equal(
                &parsed["memories"][0]["bayesPosterior"]["schema"],
                &serde_json::json!("ee.bayes.posterior.v1"),
                &format!("{name} posterior schema"),
            )?;
        }

        let why_snapshot = include_str!("snapshots/why_with_bayes_posterior.snap");
        ensure(
            why_snapshot.contains("ee.bayes.posterior.v1"),
            "why snapshot pins the posterior schema",
        )?;
        ensure(
            why_snapshot.contains("\"credibleInterval90\""),
            "why snapshot pins ci90 output",
        )
    }

    fn ensure_json_number_close(
        actual: &serde_json::Value,
        expected: &serde_json::Value,
        tolerance: f64,
        context: &str,
    ) -> TestResult {
        let actual_number = actual
            .as_f64()
            .ok_or_else(|| format!("{context}: actual value must be numeric, got {actual:?}"))?;
        let expected_number = expected.as_f64().ok_or_else(|| {
            format!("{context}: expected value must be numeric, got {expected:?}")
        })?;

        ensure(
            (actual_number - expected_number).abs() <= tolerance,
            format!(
                "{context}: expected {expected_number:?} within {tolerance}, got {actual_number:?}"
            ),
        )
    }

    fn ensure_contains(haystack: &str, needle: &str, context: &str) -> TestResult {
        ensure(
            haystack.contains(needle),
            format!("{context}: expected to contain {needle:?}, got {haystack:?}"),
        )
    }

    fn swarm_source_ready(
        source: SwarmBriefSourceKind,
        command: Option<(&'static str, &'static [&'static str])>,
        item_count: usize,
    ) -> SwarmBriefSourceSnapshot {
        let provenance = match command {
            Some((program, args)) => SwarmBriefSourceProvenance::command(program, args),
            None => SwarmBriefSourceProvenance::local_probe(),
        };
        SwarmBriefSourceSnapshot::ready(source, provenance, item_count)
    }

    fn swarm_source_degraded(
        source: SwarmBriefSourceKind,
        code: &str,
        message: &str,
        repair: &str,
    ) -> SwarmBriefSourceSnapshot {
        SwarmBriefSourceSnapshot {
            source,
            status: SwarmBriefSourceStatus::Degraded,
            freshness: SwarmBriefSourceFreshness::unknown(),
            provenance: SwarmBriefSourceProvenance::local_probe(),
            item_count: 0,
            degraded: vec![SwarmBriefDegradation::warning(
                source,
                code,
                message,
                Some(repair.to_string()),
            )],
        }
    }

    fn swarm_source_degraded_with_freshness(
        source: SwarmBriefSourceKind,
        code: &str,
        freshness_state: &'static str,
        message: &str,
        repair: &str,
    ) -> SwarmBriefSourceSnapshot {
        let mut snapshot = swarm_source_degraded(source, code, message, repair);
        snapshot.freshness = SwarmBriefSourceFreshness {
            observed_at: Some("2026-05-14T05:20:52Z".to_string()),
            age_seconds: None,
            stale_after_seconds: None,
            state: freshness_state,
        };
        snapshot
    }

    fn swarm_source_unavailable(
        source: SwarmBriefSourceKind,
        code: &str,
        message: &str,
        repair: &str,
    ) -> SwarmBriefSourceSnapshot {
        SwarmBriefSourceSnapshot::unavailable(
            source,
            SwarmBriefSourceProvenance::local_probe(),
            SwarmBriefDegradation::warning(source, code, message, Some(repair.to_string())),
        )
    }

    fn swarm_bead(id: &str, title: &str, status: &str) -> SwarmBriefBead {
        SwarmBriefBead {
            id: id.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            priority: Some(1),
            assignee: None,
            issue_type: None,
            created_at: None,
            updated_at: None,
            latest_comment_at: None,
            comment_count: 0,
            source_bucket: status.to_string(),
        }
    }

    fn base_swarm_brief_report() -> SwarmBriefReport {
        let mut report = SwarmBriefReport::empty(Path::new("."));
        report.sources = vec![
            swarm_source_ready(SwarmBriefSourceKind::AgentInventory, None, 1),
            swarm_source_ready(SwarmBriefSourceKind::AgentMail, None, 1),
            swarm_source_ready(
                SwarmBriefSourceKind::Beads,
                Some((
                    "br",
                    &[
                        "ready",
                        "--limit",
                        "0",
                        "--json",
                        "--no-auto-import",
                        "--no-auto-flush",
                        "--allow-stale",
                    ],
                )),
                1,
            ),
            swarm_source_ready(
                SwarmBriefSourceKind::Bv,
                Some(("bv", &["--robot-triage", "--robot-triage-by-track"])),
                1,
            ),
            swarm_source_ready(
                SwarmBriefSourceKind::Git,
                Some((
                    "git",
                    &["status", "--short", "--branch", "--untracked-files=all"],
                )),
                1,
            ),
            swarm_source_ready(SwarmBriefSourceKind::HostProfile, None, 1),
            swarm_source_ready(SwarmBriefSourceKind::MemoryDrift, None, 1),
            swarm_source_ready(
                SwarmBriefSourceKind::Rch,
                Some(("rch", &["status", "--json"])),
                1,
            ),
            swarm_source_ready(SwarmBriefSourceKind::Toolchain, None, 1),
        ];
        report.host_profile = Some(SwarmBriefHostProfileSummary {
            recommended_profile: "workstation".to_string(),
            confidence: "high".to_string(),
            host_class: "workstation".to_string(),
            calibration_freshness: "fresh".to_string(),
            target_dir_posture: "external".to_string(),
            topology_warnings: Vec::new(),
            repair_action_kinds: Vec::new(),
            budget_delta_count: 5,
            logical_cores: Some(16),
            memory_total_bytes: Some(64 * 1024 * 1024 * 1024),
            memory_available_bytes: Some(48 * 1024 * 1024 * 1024),
            rch_hint_configured: true,
        });
        report.agent_inventory = Some(SwarmBriefAgentInventorySummary {
            status: "ready".to_string(),
            detected_count: 1,
            total_count: 1,
        });
        report
    }

    fn finalize_swarm_brief_case(mut report: SwarmBriefReport) -> SwarmBriefReport {
        apply_swarm_brief_advice(&mut report);
        report.finalize();
        report
    }

    fn replace_swarm_source(report: &mut SwarmBriefReport, replacement: SwarmBriefSourceSnapshot) {
        report
            .sources
            .retain(|source| source.source != replacement.source);
        report.sources.push(replacement);
    }

    fn swarm_recommendation_case_json(
        recommendation: &SwarmBriefRecommendation,
    ) -> serde_json::Value {
        serde_json::json!({
            "id": recommendation.id,
            "kind": recommendation.kind,
            "severity": recommendation.severity,
            "confidence": recommendation.confidence,
            "reasonCodes": recommendation.reason_codes,
            "evidence": recommendation.evidence,
            "suggestedCommands": recommendation.suggested_commands,
            "mustNotDo": recommendation.must_not_do,
        })
    }

    fn swarm_liveness_evidence_case_json(evidence: &[String]) -> Vec<String> {
        evidence
            .iter()
            .map(|item| {
                if item.starts_with("last_activity_age_seconds:")
                    && item != "last_activity_age_seconds:unknown"
                {
                    "last_activity_age_seconds:<present>".to_string()
                } else {
                    item.clone()
                }
            })
            .collect()
    }

    fn swarm_brief_contract_case(
        name: &str,
        report: SwarmBriefReport,
    ) -> Result<serde_json::Value, String> {
        let report = finalize_swarm_brief_case(report);
        let degraded_codes = report
            .degraded
            .iter()
            .map(|degradation| degradation.code.clone())
            .collect::<Vec<_>>();
        ensure_sorted_strings(&degraded_codes, &format!("{name} degraded code ordering"))?;
        let recommendation_ids = report
            .recommendations
            .iter()
            .map(|recommendation| recommendation.id.clone())
            .collect::<Vec<_>>();
        ensure_sorted_strings(
            &recommendation_ids,
            &format!("{name} recommendation id ordering"),
        )?;
        let ready_pressure_ids = report
            .ready_reservation_pressure
            .iter()
            .map(|pressure| pressure.bead_id.clone())
            .collect::<Vec<_>>();
        ensure_sorted_strings(
            &ready_pressure_ids,
            &format!("{name} ready reservation pressure ordering"),
        )?;
        let liveness_ids = report
            .stalled_bead_liveness
            .iter()
            .map(|liveness| liveness.bead_id.clone())
            .collect::<Vec<_>>();
        ensure_sorted_strings(
            &liveness_ids,
            &format!("{name} stalled bead liveness ordering"),
        )?;

        let mut case = serde_json::json!({
            "case": name,
            "schema": report.schema,
            "workspace": report.workspace,
            "redactionStatus": report.redaction_status,
            "sources": report.sources.iter().map(|source| {
                serde_json::json!({
                    "source": source.source.as_str(),
                    "status": source.status.as_str(),
                    "freshness": source.freshness.state,
                    "itemCount": source.item_count,
                    "command": source.provenance.command,
                    "sideEffectFree": source.provenance.side_effect_free,
                    "redaction": source.provenance.redaction,
                    "degradedCodes": source.degraded.iter().map(|item| item.code.clone()).collect::<Vec<_>>(),
                })
            }).collect::<Vec<_>>(),
            "degraded": report.degraded.iter().map(|degradation| {
                serde_json::json!({
                    "source": degradation.source.as_str(),
                    "code": degradation.code,
                    "severity": degradation.severity,
                    "message": degradation.message,
                    "repair": degradation.repair,
                })
            }).collect::<Vec<_>>(),
            "fileSurfaceRisks": report.file_surface_risks.iter().map(|risk| {
                serde_json::json!({
                    "pathPattern": risk.path_pattern,
                    "gitStatusBuckets": risk.git_status_buckets,
                    "reservationHolders": risk.reservation_holders,
                    "relatedBeadIds": risk.related_bead_ids,
                    "severity": risk.severity,
                    "score": risk.score,
                    "riskFactors": risk.risk_factors,
                    "evidence": risk.evidence,
                    "suggestedCommands": risk.suggested_commands,
                })
            }).collect::<Vec<_>>(),
            "readyReservationPressure": report.ready_reservation_pressure.iter().map(|pressure| {
                serde_json::json!({
                    "beadId": pressure.bead_id,
                    "title": pressure.title,
                    "priority": pressure.priority,
                    "action": pressure.action,
                    "severity": pressure.severity,
                    "likelySurfaces": pressure.likely_surfaces,
                    "reservationHolders": pressure.reservation_holders,
                    "exclusiveReservationCount": pressure.exclusive_reservation_count,
                    "sharedReservationCount": pressure.shared_reservation_count,
                    "earliestExpiresAt": pressure.earliest_expires_at,
                    "maxRiskScore": pressure.max_risk_score,
                    "riskFactors": pressure.risk_factors,
                    "evidence": pressure.evidence,
                    "suggestedCommands": pressure.suggested_commands,
                })
            }).collect::<Vec<_>>(),
            "stalledBeadLiveness": report.stalled_bead_liveness.iter().map(|liveness| {
                serde_json::json!({
                    "beadId": liveness.bead_id,
                    "title": liveness.title,
                    "assignee": liveness.assignee,
                    "priority": liveness.priority,
                    "posture": liveness.posture,
                    "action": liveness.action,
                    "severity": liveness.severity,
                    "lastActivityAt": liveness.last_activity_at,
                    "ageSecondsPresent": liveness.age_seconds.is_some(),
                    "evidenceSources": liveness.evidence_sources,
                    "evidence": swarm_liveness_evidence_case_json(&liveness.evidence),
                    "suggestedCommands": liveness.suggested_commands,
                    "mustNotDo": liveness.must_not_do,
                })
            }).collect::<Vec<_>>(),
            "recommendations": report
                .recommendations
                .iter()
                .map(swarm_recommendation_case_json)
                .collect::<Vec<_>>(),
        });
        if let Some(cycles) = &report.beads.dependency_cycle_summary {
            case.as_object_mut()
                .ok_or_else(|| format!("{name} contract case must serialize to object"))?
                .insert(
                    "beadsDependencyCycleSummary".to_string(),
                    serde_json::json!({
                        "count": cycles.count,
                        "examples": &cycles.examples,
                    }),
                );
        }
        Ok(case)
    }

    fn ensure_sorted_strings(values: &[String], context: &str) -> TestResult {
        ensure(
            values.windows(2).all(|window| window[0] <= window[1]),
            format!("{context}: expected sorted values, got {values:?}"),
        )
    }

    fn agent_mail_snapshot_parser_case(
        name: &str,
        input: &str,
    ) -> Result<serde_json::Value, String> {
        let snapshot = parse_agent_mail_snapshot_json(input)?;
        Ok(serde_json::json!({
            "case": name,
            "fileReservations": &snapshot.file_reservations,
            "agents": &snapshot.agents,
            "inbox": &snapshot.inbox,
            "threads": &snapshot.threads,
            "degraded": snapshot
                .degraded
                .iter()
                .map(|degradation| serde_json::json!({
                    "code": &degradation.code,
                    "source": degradation.source.as_str(),
                    "severity": degradation.severity,
                    "message": &degradation.message,
                    "repair": &degradation.repair,
                }))
                .collect::<Vec<_>>(),
        }))
    }

    fn swarm_brief_contract_cases() -> Result<Vec<serde_json::Value>, String> {
        let mut all_sources = base_swarm_brief_report();
        all_sources.beads.ready.push(swarm_bead(
            "eidetic_engine_cli-pdav",
            "[swarm-brief][contracts] Freeze schema and goldens",
            "ready",
        ));
        all_sources.bv = Some(SwarmBriefBvSummary {
            actionable_count: Some(1),
            blocked_count: Some(0),
            in_progress_count: Some(0),
            track_count: Some(1),
            top_picks: vec![SwarmBriefBvPick {
                id: "eidetic_engine_cli-pdav".to_string(),
                title: "[swarm-brief][contracts] Freeze schema and goldens".to_string(),
                score_milli: Some(970),
                action_hint: None,
                blocked_by: Vec::new(),
            }],
        });
        all_sources.recent_commits.push(SwarmBriefCommit {
            hash: "aaaaaaaaaaaa".to_string(),
            authored_at_epoch_seconds: Some(1_778_351_000),
            subject: "implement swarm brief contract".to_string(),
        });

        let no_ready_work = base_swarm_brief_report();

        let mut reservation_conflict = base_swarm_brief_report();
        reservation_conflict.beads.ready.push(swarm_bead(
            "eidetic_engine_cli-u7r5",
            "[swarm-brief][advisor] Add non-overlap recommendations",
            "ready",
        ));
        reservation_conflict
            .file_reservations
            .push(SwarmBriefFileReservation {
                path_pattern: "src/core/swarm_brief.rs".to_string(),
                holder: "IndigoBrook".to_string(),
                exclusive: true,
                expires_at: Some("2026-05-09T20:00:00Z".to_string()),
            });

        let mut dirty_conflict = base_swarm_brief_report();
        dirty_conflict.beads.ready.push(swarm_bead(
            "eidetic_engine_cli-u7r5",
            "[swarm-brief][advisor] Add non-overlap recommendations",
            "ready",
        ));
        dirty_conflict.dirty_files.push(SwarmBriefDirtyFile {
            path: "src/core/swarm_brief.rs".to_string(),
            status: "M".to_string(),
        });

        let mut stale_in_progress = base_swarm_brief_report();
        let mut stale_bead = swarm_bead(
            "eidetic_engine_cli-w0xy",
            "[vision-coverage][graph] Implement graph centrality and graph refresh surfaces",
            "in_progress",
        );
        stale_bead.updated_at = Some("2026-05-01T12:00:00.123456Z".to_string());
        stale_bead.comment_count = 1;
        stale_bead.latest_comment_at = Some("2026-05-01T13:00:00.654321Z".to_string());
        stale_in_progress.beads.in_progress.push(stale_bead);

        let mut bv_unavailable = base_swarm_brief_report();
        replace_swarm_source(
            &mut bv_unavailable,
            swarm_source_unavailable(
                SwarmBriefSourceKind::Bv,
                "bv_unavailable",
                "bv --robot-triage timed out before returning graph-aware recommendations.",
                "bv --robot-triage --robot-triage-by-track",
            ),
        );

        let mut agent_mail_unavailable = base_swarm_brief_report();
        replace_swarm_source(
            &mut agent_mail_unavailable,
            swarm_source_unavailable(
                SwarmBriefSourceKind::AgentMail,
                "agent_mail_unavailable",
                "Agent Mail snapshot was unavailable, so reservations and unread mail are unknown.",
                "Provide --agent-mail-snapshot with a redacted snapshot file.",
            ),
        );

        let mut beads_stale_locked = base_swarm_brief_report();
        replace_swarm_source(
            &mut beads_stale_locked,
            swarm_source_degraded(
                SwarmBriefSourceKind::Beads,
                "beads_unavailable",
                "Beads JSON was stale or locked during read-only collection.",
                "br ready --limit 0 --json --no-auto-import --no-auto-flush --allow-stale",
            ),
        );

        let mut beads_tracker_stale = base_swarm_brief_report();
        replace_swarm_source(
            &mut beads_tracker_stale,
            swarm_source_degraded_with_freshness(
                SwarmBriefSourceKind::Beads,
                "beads_tracker_stale",
                "stale",
                "Beads JSONL is newer than the local database; bucket reads may lag coordination history.",
                "br sync --import-only",
            ),
        );

        let mut beads_db_newer = base_swarm_brief_report();
        replace_swarm_source(
            &mut beads_db_newer,
            swarm_source_degraded_with_freshness(
                SwarmBriefSourceKind::Beads,
                "beads_tracker_stale",
                "stale",
                "Beads database is newer than JSONL; exported tracker files may lag coordination history.",
                "br sync --flush-only",
            ),
        );

        let mut beads_dependency_cycles = base_swarm_brief_report();
        replace_swarm_source(
            &mut beads_dependency_cycles,
            swarm_source_ready(
                SwarmBriefSourceKind::Beads,
                Some((
                    "br",
                    &[
                        "ready",
                        "--limit",
                        "0",
                        "--json",
                        "--no-auto-import",
                        "--no-auto-flush",
                        "--allow-stale",
                    ],
                )),
                3,
            ),
        );
        beads_dependency_cycles.beads.dependency_cycle_summary =
            Some(SwarmBriefBeadsDependencyCycleSummary {
                count: 2,
                examples: vec![
                    vec![
                        "bd-7g8".to_string(),
                        "bd-uvcc".to_string(),
                        "bd-7g8".to_string(),
                    ],
                    vec![
                        "bd-lp4p".to_string(),
                        "bd-z6kq".to_string(),
                        "bd-lp4p".to_string(),
                    ],
                ],
            });

        let mut rch_unavailable = base_swarm_brief_report();
        replace_swarm_source(
            &mut rch_unavailable,
            swarm_source_unavailable(
                SwarmBriefSourceKind::Rch,
                "rch_unavailable",
                "RCH status was unavailable, so remote build pressure is unknown.",
                "rch status --json",
            ),
        );

        let mut rch_worker_topology_blocked = base_swarm_brief_report();
        replace_swarm_source(
            &mut rch_worker_topology_blocked,
            swarm_source_unavailable(
                SwarmBriefSourceKind::Rch,
                "rch_worker_topology_blocked",
                "RCH-E327 worker topology blocked remote-required verification; selected worker: worker-c; root metadata redacted; remote workers may be visible but this workspace cannot be mapped.",
                "Inspect RCH worker path mapping; remote workers are visible but this workspace cannot be mapped.",
            ),
        );

        let mut rch_remote_required_fallback_prevented = base_swarm_brief_report();
        replace_swarm_source(
            &mut rch_remote_required_fallback_prevented,
            swarm_source_unavailable(
                SwarmBriefSourceKind::Rch,
                "rch_remote_required_fallback_prevented",
                "RCH_REQUIRE_REMOTE prevented local fallback, so this Cargo gate has no valid remote evidence.",
                "Fix remote worker availability or unset the remote-required guard only with explicit approval.",
            ),
        );

        let mut high_resource_pressure = base_swarm_brief_report();
        high_resource_pressure
            .resource_pressure
            .push(SwarmBriefResourcePressureHint {
                source: SwarmBriefSourceKind::Rch,
                level: "high".to_string(),
                message: "rch queue depth: 9".to_string(),
            });
        high_resource_pressure.host_profile = Some(SwarmBriefHostProfileSummary {
            recommended_profile: "constrained".to_string(),
            confidence: "high".to_string(),
            host_class: "constrained".to_string(),
            calibration_freshness: "fresh".to_string(),
            target_dir_posture: "shared".to_string(),
            topology_warnings: Vec::new(),
            repair_action_kinds: Vec::new(),
            budget_delta_count: 5,
            logical_cores: Some(2),
            memory_total_bytes: Some(4 * 1024 * 1024 * 1024),
            memory_available_bytes: Some(512 * 1024 * 1024),
            rch_hint_configured: true,
        });

        let mut workspace_ambiguity = base_swarm_brief_report();
        workspace_ambiguity.workspace = "ambiguous-workspace".to_string();
        replace_swarm_source(
            &mut workspace_ambiguity,
            swarm_source_unavailable(
                SwarmBriefSourceKind::Git,
                "workspace_ambiguous",
                "Workspace selection matched multiple candidate roots.",
                "Pass an explicit --workspace path.",
            ),
        );

        let mut secret_redaction = base_swarm_brief_report();
        secret_redaction.beads.ready = parse_beads_json(
            r#"[{"id":"eidetic_engine_cli-secret","title":"Use token ghp_abcdefghijklmnopqrstuvwxyz1234567890 in swarm brief","status":"open","priority":1}]"#,
            "ready",
        )?;
        let mail_snapshot = parse_agent_mail_snapshot_json(
            r#"{
                "file_reservations": [
                    {"path_pattern":"src/core/swarm_brief.rs","holder":"Agent ghp_abcdefghijklmnopqrstuvwxyz1234567890","exclusive":true,"expires_ts":"2026-05-09T20:00:00Z"}
                ],
                "threads": [
                    {"thread_id":"eidetic_engine_cli-secret","subject":"token ghp_abcdefghijklmnopqrstuvwxyz1234567890","message_count":2,"body_md":"raw secret body"}
                ]
            }"#,
        )?;
        secret_redaction.file_reservations = mail_snapshot.file_reservations;
        secret_redaction.threads = mail_snapshot.threads;
        secret_redaction.recent_commits = parse_git_log(
            "bbbbbbbbbbbbbbbb\x1f1778352000\x1favoid token ghp_abcdefghijklmnopqrstuvwxyz1234567890\n",
        );

        Ok(vec![
            swarm_brief_contract_case("all_sources_available", all_sources)?,
            swarm_brief_contract_case("no_ready_work", no_ready_work)?,
            swarm_brief_contract_case("active_reservation_conflict", reservation_conflict)?,
            swarm_brief_contract_case("dirty_worktree_conflict", dirty_conflict)?,
            swarm_brief_contract_case("stale_in_progress_bead", stale_in_progress)?,
            swarm_brief_contract_case("bv_unavailable", bv_unavailable)?,
            swarm_brief_contract_case("agent_mail_unavailable", agent_mail_unavailable)?,
            swarm_brief_contract_case("beads_stale_locked", beads_stale_locked)?,
            swarm_brief_contract_case("rch_unavailable", rch_unavailable)?,
            swarm_brief_contract_case("beads_tracker_stale", beads_tracker_stale)?,
            swarm_brief_contract_case("beads_db_newer", beads_db_newer)?,
            swarm_brief_contract_case("beads_dependency_cycles", beads_dependency_cycles)?,
            swarm_brief_contract_case("rch_worker_topology_blocked", rch_worker_topology_blocked)?,
            swarm_brief_contract_case(
                "rch_remote_required_fallback_prevented",
                rch_remote_required_fallback_prevented,
            )?,
            swarm_brief_contract_case("high_resource_pressure", high_resource_pressure)?,
            swarm_brief_contract_case("workspace_ambiguity", workspace_ambiguity)?,
            swarm_brief_contract_case("secret_redaction", secret_redaction)?,
        ])
    }

    #[test]
    fn swarm_brief_contract_matrix_matches_golden() -> TestResult {
        let cases = swarm_brief_contract_cases()?;
        ensure_equal(&cases.len(), &17, "swarm brief contract case count")?;
        let matrix = serde_json::json!({
            "schema": "ee.swarm.brief.contract_matrix.v1",
            "payloadSchema": SWARM_BRIEF_SCHEMA_V1,
            "redactionStatus": SWARM_BRIEF_REDACTION_STATUS,
            "cases": cases,
        });
        let pretty = serde_json::to_string_pretty(&matrix)
            .map_err(|error| format!("failed to serialize swarm brief matrix: {error}"))?
            + "\n";

        ensure(
            !pretty.contains("ghp_"),
            "swarm brief golden must not expose GitHub-like tokens",
        )?;
        ensure(
            !pretty.contains("body_md") && !pretty.contains("raw secret body"),
            "swarm brief golden must not expose Agent Mail bodies",
        )?;
        assert_golden("swarm", "brief_contract_matrix.json", &pretty)
    }

    #[test]
    fn agent_mail_snapshot_parser_matrix_matches_golden() -> TestResult {
        let cases = vec![
            agent_mail_snapshot_parser_case(
                "full_snapshot_aliases",
                r#"{
                    "reservations": [
                        {"pattern":"src/core/swarm_brief.rs","agent":"Agent ghp_abcdefghijklmnopqrstuvwxyz1234567890","exclusive":true,"expires_at":"2026-06-05T00:00:00Z"},
                        {"path_pattern":"docs/swarm/coordination_snapshot.md","owner":"BeigeHollow","exclusive":false,"expires_ts":"2026-06-05T01:00:00Z"}
                    ],
                    "agentInventory": [
                        {"mailbox":"BlueFortress","lastActiveTs":"2026-06-04T22:00:00Z"},
                        {"agent_name":"AmberLake","last_active_ts":"2026-06-04T21:00:00Z"}
                    ],
                    "mailboxes": [
                        {"agent":"BlueFortress","unread":2,"ackRequired":1,"body_md":"raw secret body"},
                        {"mailbox":"AmberLake","unread_count":0,"ack_required_count":0}
                    ],
                    "threads": [
                        {"id":"bd-6qcwh.3","subject":"Pin snapshot ghp_abcdefghijklmnopqrstuvwxyz1234567890","messageCount":4,"lastActivityAt":"2026-06-04T22:30:00Z","body_md":"raw secret body"},
                        {"thread_id":"bd-6qcwh.2","subject":"Producer lane","message_count":2,"last_activity_at":"2026-06-04T22:15:00Z"}
                    ]
                }"#,
            )?,
            agent_mail_snapshot_parser_case(
                "health_only_snapshot",
                r#"{
                    "schema": "ee.swarm.coordination_health.v1",
                    "fallback_active": true,
                    "mcp_http_reachable": false,
                    "am_agents_list_ok": true,
                    "am_send_single_recipient_ok": true,
                    "am_send_multi_recipient_ok": true
                }"#,
            )?,
            agent_mail_snapshot_parser_case(
                "semantic_readiness_failed",
                r#"{
                    "healthLevel": "green",
                    "semantic_readiness": {
                        "status": "fail",
                        "reason": "database disk image is malformed"
                    }
                }"#,
            )?,
            agent_mail_snapshot_parser_case(
                "recovery_corrupt_semantic_ok",
                r#"{
                    "schema": "ee.swarm.coordination_health.v1",
                    "health_level": "green",
                    "semantic_readiness": {
                        "status": "ok"
                    },
                    "recovery": {
                        "mode": "corrupt",
                        "next_action": "Run am doctor repair --yes or restore from /Users/example/.local/share/mcp_agent_mail/storage.sqlite3 after B-tree page 283 failed",
                        "bundle_path": "/Users/example/.local/share/mcp_agent_mail/doctor/forensics/storage.sqlite3/reconstruct-20260602_030410_115"
                    }
                }"#,
            )?,
            agent_mail_snapshot_parser_case("missing_optional_arrays", r#"{}"#)?,
        ];
        let matrix = serde_json::json!({
            "schema": "ee.agent_mail_snapshot.parser_matrix.v1",
            "redactionStatus": SWARM_BRIEF_REDACTION_STATUS,
            "cases": cases,
        });
        let pretty = serde_json::to_string_pretty(&matrix)
            .map_err(|error| format!("failed to serialize Agent Mail snapshot matrix: {error}"))?
            + "\n";

        ensure(
            !pretty.contains("ghp_"),
            "Agent Mail snapshot parser golden must not expose GitHub-like tokens",
        )?;
        ensure(
            !pretty.contains("body_md") && !pretty.contains("raw secret body"),
            "Agent Mail snapshot parser golden must not expose mail bodies",
        )?;
        assert_golden("swarm", "agent_mail_snapshot_parser_matrix.json", &pretty)
    }

    #[test]
    fn agent_mail_snapshot_parser_rejects_malformed_json() -> TestResult {
        let error = match parse_agent_mail_snapshot_json("{") {
            Ok(_) => return Err("malformed Agent Mail snapshot JSON should be rejected".into()),
            Err(error) => error,
        };
        ensure(
            error.contains("Agent Mail snapshot JSON could not be parsed"),
            format!("unexpected malformed Agent Mail snapshot error: {error}"),
        )
    }

    fn compute_stable_workspace_id(path: &Path) -> String {
        let hash = blake3::hash(format!("workspace:{}", path.to_string_lossy()).as_bytes());
        let mut bytes = [0_u8; 16];
        for (target, source) in bytes.iter_mut().zip(hash.as_bytes().iter().copied()) {
            *target = source;
        }
        WorkspaceId::from_uuid(uuid::Uuid::from_bytes(bytes)).to_string()
    }

    fn audit_entry(
        id: &str,
        timestamp: &str,
        surface: &str,
        mutation_kind: &str,
        prev_row_hash: Option<&str>,
        this_row_hash: &str,
    ) -> AuditTimelineEntry {
        AuditTimelineEntry {
            id: id.to_owned(),
            timestamp: timestamp.to_owned(),
            actor: Some("cod_2".to_owned()),
            surface: surface.to_owned(),
            mutation_kind: mutation_kind.to_owned(),
            before_hash: None,
            after_hash: Some(format!("blake3:{id}:after")),
            prev_row_hash: prev_row_hash.map(str::to_owned),
            this_row_hash: Some(this_row_hash.to_owned()),
            workspace_id: Some("wsp_auditgolden0000000000001".to_owned()),
            shard_id: None,
            target_type: Some(surface.to_owned()),
            target_id: Some(format!("{surface}_auditgolden0000000001")),
            producer: ProducerMetadata::audit_actor(Some("cod_2"), Some(timestamp)),
            details: Some(serde_json::json!({ "source": "golden" })),
        }
    }

    fn assert_agent_stdout_golden(args: &[&str], name: &str, expect_success: bool) -> TestResult {
        let output = if matches!(name, "status.json" | "doctor.json") {
            run_ee_with_deterministic_external_probes(args)?
        } else {
            run_ee(args)?
        };
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("stdout was not UTF-8 for ee {}: {error}", args.join(" ")))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("stderr was not UTF-8 for ee {}: {error}", args.join(" ")))?;

        ensure(
            output.status.success() == expect_success,
            format!(
                "ee {} exit status mismatch: got {:?}, stderr: {stderr}",
                args.join(" "),
                output.status.code()
            ),
        )?;
        ensure(
            stderr.is_empty(),
            format!("ee {} must keep diagnostics out of stderr", args.join(" ")),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("ee {} stdout must start with JSON data", args.join(" ")),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("ee {} stdout must end with a newline", args.join(" ")),
        )?;

        if name == "status.json" {
            assert_status_json_golden("status", "status_json", &stdout)
        } else if name == "doctor.json" {
            assert_doctor_json_golden("agent", "doctor.json", &stdout)
        } else {
            let scrubbed = scrub_live_package_version_text(&stdout, env!("CARGO_PKG_VERSION"))?;
            assert_golden("agent", name, &scrubbed)
        }
    }

    fn run_json_stdout(args: &[&str], expect_success: bool) -> Result<serde_json::Value, String> {
        parse_json_stdout(args, run_ee(args)?, expect_success)
    }

    fn run_json_stdout_offline(
        args: &[&str],
        expect_success: bool,
    ) -> Result<serde_json::Value, String> {
        parse_json_stdout(args, run_ee_offline(args)?, expect_success)
    }

    fn parse_json_stdout(
        args: &[&str],
        output: Output,
        expect_success: bool,
    ) -> Result<serde_json::Value, String> {
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("stdout was not UTF-8 for ee {}: {error}", args.join(" ")))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("stderr was not UTF-8 for ee {}: {error}", args.join(" ")))?;

        ensure(
            output.status.success() == expect_success,
            format!(
                "ee {} exit status mismatch: got {:?}, stderr: {stderr}",
                args.join(" "),
                output.status.code()
            ),
        )?;
        ensure(
            stderr.is_empty(),
            format!("ee {} must keep diagnostics out of stderr", args.join(" ")),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("ee {} stdout must start with JSON data", args.join(" ")),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("ee {} stdout must end with a newline", args.join(" ")),
        )?;

        serde_json::from_str(&stdout)
            .map_err(|error| format!("ee {} stdout must be JSON: {error}", args.join(" ")))
    }

    fn write_deterministic_retrieval_config(workspace: &Path) -> TestResult {
        let config_dir = workspace.join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| {
            format!(
                "failed to create config directory {}: {error}",
                config_dir.display()
            )
        })?;
        fs::write(
            config_dir.join("config.toml"),
            "[profile]\nselected = \"workstation\"\n\n[search]\nrerank = \"off\"\n\n[cache.pack_l2]\nenabled = false\n",
        )
        .map_err(|error| format!("failed to write deterministic retrieval config: {error}"))
    }

    fn seed_search_workspace(workspace: &Path, database: &Path) -> TestResult {
        if let Some(parent) = database.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create database parent {}: {error}",
                    parent.display()
                )
            })?;
        }
        write_deterministic_retrieval_config(workspace)?;

        let connection = DbConnection::open_file(database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                "wsp_searchjson0000000000000001",
                &CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("search-json-contract".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                "mem_00000000000000000000000001",
                &CreateMemoryInput {
                    workspace_id: "wsp_searchjson0000000000000001".to_string(),
                    level: "procedural".to_string(),
                    kind: "rule".to_string(),
                    content: "Run cargo fmt --check before release.".to_string(),
                    workflow_id: None,
                    confidence: 0.92,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: Some("file://AGENTS.md#L164-173".to_string()),
                    trust_class: "human_explicit".to_string(),
                    trust_subclass: Some("project-rule".to_string()),
                    valid_from: Some("2026-04-29T12:00:00+00:00".to_string()),
                    valid_to: None,
                    tags: vec!["cargo".to_string(), "formatting".to_string()],
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(
                "UPDATE memories SET created_at = '2026-04-29T12:00:00+00:00', updated_at = '2026-04-29T12:00:00+00:00' WHERE id = 'mem_00000000000000000000000001'",
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    fn seed_graph_query_workspace(workspace: &Path, database: &Path) -> TestResult {
        if let Some(parent) = database.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "failed to create database parent {}: {error}",
                    parent.display()
                )
            })?;
        }
        write_deterministic_retrieval_config(workspace)?;

        let connection = DbConnection::open_file(database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                "wsp_querygraph0000000000000001",
                &CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("query-graph-contract".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                "mem_00000000000000000000000101",
                &CreateMemoryInput {
                    workspace_id: "wsp_querygraph0000000000000001".to_string(),
                    level: "semantic".to_string(),
                    kind: "fact".to_string(),
                    content: "Graph anchor memory for release planning.".to_string(),
                    workflow_id: None,
                    confidence: 0.91,
                    utility: 0.72,
                    importance: 0.66,
                    provenance_uri: Some("file://docs/query-schema.md#L221".to_string()),
                    trust_class: "agent_validated".to_string(),
                    trust_subclass: Some("golden-fixture".to_string()),
                    valid_from: Some("2026-05-08T12:00:00+00:00".to_string()),
                    valid_to: None,
                    tags: vec!["graph".to_string(), "release".to_string()],
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                "mem_00000000000000000000000102",
                &CreateMemoryInput {
                    workspace_id: "wsp_querygraph0000000000000001".to_string(),
                    level: "procedural".to_string(),
                    kind: "rule".to_string(),
                    content: "Neighbor selected only through supports edge.".to_string(),
                    workflow_id: None,
                    confidence: 0.88,
                    utility: 0.84,
                    importance: 0.71,
                    provenance_uri: Some("file://docs/query-schema.md#L230".to_string()),
                    trust_class: "agent_validated".to_string(),
                    trust_subclass: Some("golden-fixture".to_string()),
                    valid_from: Some("2026-05-08T12:00:00+00:00".to_string()),
                    valid_to: None,
                    tags: vec!["graph".to_string(), "release".to_string()],
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(
                "UPDATE memories SET created_at = '2026-05-08T12:00:00+00:00', updated_at = '2026-05-08T12:00:00+00:00' WHERE id IN ('mem_00000000000000000000000101', 'mem_00000000000000000000000102')",
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory_link(
                "link_00000000000000000000000101",
                &CreateMemoryLinkInput {
                    src_memory_id: "mem_00000000000000000000000101".to_string(),
                    dst_memory_id: "mem_00000000000000000000000102".to_string(),
                    relation: MemoryLinkRelation::Supports,
                    weight: 0.93,
                    confidence: 0.89,
                    directed: true,
                    evidence_count: 2,
                    last_reinforced_at: Some("2026-05-08T12:01:00+00:00".to_string()),
                    source: MemoryLinkSource::Agent,
                    created_by: Some("golden-query-graph".to_string()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    fn seed_pack_selection(database: &Path) -> TestResult {
        let connection = DbConnection::open_file(database).map_err(|error| error.to_string())?;
        connection
            .execute_raw(
                "INSERT INTO pack_records (id, workspace_id, query, profile, max_tokens, used_tokens, item_count, omitted_count, pack_hash, degraded_json, created_at, created_by) VALUES ('pack_00000000000000000000000001', 'wsp_searchjson0000000000000001', 'format before release', 'compact', 4000, 8, 1, 0, 'blake3:test-pack-hash', NULL, '2026-04-29T12:01:00+00:00', 'golden-test')",
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(
                "INSERT INTO pack_items (pack_id, memory_id, rank, section, estimated_tokens, relevance, utility, why, diversity_key) VALUES ('pack_00000000000000000000000001', 'mem_00000000000000000000000001', 1, 'procedural_rules', 8, 0.91, 0.8, 'Selected because the memory matches release-formatting work.', 'procedural:rule:cargo')",
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    fn seed_verified_pack_selection(database: &Path) -> TestResult {
        let connection = DbConnection::open_file(database).map_err(|error| error.to_string())?;
        let pack_id = "pack_00000000000000000000000001";
        connection
            .insert_pack_record_at(
                pack_id,
                &CreatePackRecordInput {
                    task_paths: Vec::new(),
                    workspace_id: "wsp_searchjson0000000000000001".to_owned(),
                    query: "format before release".to_owned(),
                    profile: "compact".to_owned(),
                    max_tokens: 4000,
                    used_tokens: 8,
                    item_count: 1,
                    omitted_count: 0,
                    pack_hash: fixture_blake3_hash("golden-why-pack"),
                    degraded_json: None,
                    created_by: Some("golden-test".to_owned()),
                },
                &[CreatePackItemInput {
                    pack_id: pack_id.to_owned(),
                    memory_id: "mem_00000000000000000000000001".to_owned(),
                    rank: 1,
                    section: "procedural_rules".to_owned(),
                    estimated_tokens: 8,
                    relevance: 0.91,
                    utility: 0.8,
                    combined_score: None,
                    attempt_family_multiplicity: None,
                    why: "Selected because the memory matches release-formatting work.".to_owned(),
                    diversity_key: Some("procedural:rule:cargo".to_owned()),
                    provenance_json: r#"{"schema":"ee.pack_item.provenance.v1","entries":[]}"#
                        .to_owned(),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: Some("project-rule".to_owned()),
                }],
                &[],
                "2026-04-29T12:01:00+00:00",
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    fn sql_text(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    fn sql_json(value: Option<&serde_json::Value>) -> Result<String, String> {
        value
            .map_or_else(
                || Ok("NULL".to_string()),
                |json| serde_json::to_string(json).map(|raw| sql_text(&raw)),
            )
            .map_err(|error| format!("failed to serialize fixture JSON: {error}"))
    }

    struct PackFixtureInput<'a> {
        id: &'a str,
        pack_hash: &'a str,
        ledger_hash: Option<&'a str>,
        ledger_json: Option<serde_json::Value>,
        degraded_json: Option<serde_json::Value>,
        created_at: &'a str,
        rank: u32,
        relevance: f32,
        utility: f32,
        why: &'a str,
    }

    fn insert_pack_fixture(connection: &DbConnection, input: PackFixtureInput<'_>) -> TestResult {
        let ledger_json_sql = sql_json(input.ledger_json.as_ref())?;
        let degraded_json_sql = sql_json(input.degraded_json.as_ref())?;
        let ledger_hash_sql = input
            .ledger_hash
            .map_or_else(|| "NULL".to_string(), sql_text);
        connection
            .execute_raw(&format!(
                "INSERT INTO pack_records (id, workspace_id, query, profile, max_tokens, used_tokens, item_count, omitted_count, pack_hash, degraded_json, ledger_json, ledger_hash, created_at, created_by) VALUES ({}, 'wsp_searchjson0000000000000001', 'format before release', 'compact', 4000, 8, 1, 0, {}, {}, {}, {}, {}, 'golden-test')",
                sql_text(input.id),
                sql_text(input.pack_hash),
                degraded_json_sql,
                ledger_json_sql,
                ledger_hash_sql,
                sql_text(input.created_at),
            ))
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(&format!(
                "INSERT INTO pack_items (pack_id, memory_id, rank, section, estimated_tokens, relevance, utility, why, diversity_key, provenance_json, trust_class, trust_subclass) VALUES ({}, 'mem_00000000000000000000000001', {}, 'procedural_rules', 8, {}, {}, {}, 'procedural:rule:cargo', '{{\"schema\":\"ee.pack_item.provenance.v1\",\"entries\":[]}}', 'human_explicit', 'project-rule')",
                sql_text(input.id),
                input.rank,
                input.relevance,
                input.utility,
                sql_text(input.why),
            ))
            .map_err(|error| error.to_string())
    }

    struct PackFixtureLedgerInput<'a> {
        pack_id: &'a str,
        pack_hash: &'a str,
        created_at: &'a str,
        rank: u32,
        relevance: f32,
        utility: f32,
        redaction_classes: &'a [&'a str],
        search_index: serde_json::Value,
        graph_snapshot: serde_json::Value,
        degraded: Vec<serde_json::Value>,
    }

    fn pack_fixture_score(value: f32) -> Result<serde_json::Value, String> {
        let encoded = serde_json::to_string(&value).map_err(|error| error.to_string())?;
        serde_json::from_str(&encoded).map_err(|error| error.to_string())
    }

    fn fixture_blake3_hash(label: &str) -> String {
        format!("blake3:{}", blake3::hash(label.as_bytes()).to_hex())
    }

    fn pack_fixture_ledger(
        input: PackFixtureLedgerInput<'_>,
    ) -> Result<(serde_json::Value, String), String> {
        let relevance = pack_fixture_score(input.relevance)?;
        let utility = pack_fixture_score(input.utility)?;
        let query_hash = format!("blake3:{}", blake3::hash(b"format before release").to_hex());
        let why_hash = format!(
            "blake3:{}",
            blake3::hash(b"Selected because the memory matches release-formatting work.").to_hex()
        );
        let provenance_hash = format!(
            "blake3:{}",
            blake3::hash(br#"{"schema":"ee.pack_item.provenance.v1","entries":[]}"#).to_hex()
        );
        let provenance_redacted = !input.redaction_classes.is_empty();
        let mut ledger = serde_json::json!({
            "schema": "ee.pack_replay_ledger.v1",
            "packId": input.pack_id,
            "packHash": input.pack_hash,
            "workspaceId": "wsp_searchjson0000000000000001",
            "createdAt": input.created_at,
            "createdBy": "golden-test",
            "commandSurface": "golden-test",
            "request": {
                "query": {
                    "hash": query_hash,
                    "redacted": false,
                    "redactionReasons": [],
                    "text": "format before release",
                    "redactedText": null
                },
                "profile": "compact",
                "maxTokens": 4000
            },
            "database": {
                "schemaVersion": 40,
                "generation": 40
            },
            "derivedAssets": {
                "searchIndex": input.search_index,
                "graphSnapshot": input.graph_snapshot
            },
            "candidateCounts": {
                "selected": 1,
                "omitted": 0,
                "candidatePool": 1
            },
            "selectedItems": [{
                "memoryId": "mem_00000000000000000000000001",
                "rank": input.rank,
                "section": "procedural_rules",
                "estimatedTokens": 8,
                "scores": {
                    "relevance": relevance,
                    "utility": utility
                },
                "why": {
                    "hash": why_hash,
                    "redacted": false,
                    "redactionReasons": [],
                    "text": "Selected because the memory matches release-formatting work.",
                    "redactedText": null
                },
                "diversityKey": "procedural:rule:cargo",
                "trustClass": "human_explicit",
                "trustSubclass": "project-rule",
                "provenance": {
                    "hash": provenance_hash,
                    "redacted": provenance_redacted,
                    "redactionReasons": input.redaction_classes
                },
                "redactionClasses": input.redaction_classes,
                "freshness": "unavailable"
            }],
            "omittedItems": [],
            "degraded": input.degraded
        });
        let canonical_core = serde_json::to_string(&ledger).map_err(|error| error.to_string())?;
        let ledger_hash = format!(
            "blake3:{}",
            blake3::hash(canonical_core.as_bytes()).to_hex()
        );
        let object = ledger
            .as_object_mut()
            .ok_or_else(|| "pack fixture ledger core must be an object".to_owned())?;
        object.insert(
            "ledgerHash".to_owned(),
            serde_json::Value::String(ledger_hash.clone()),
        );
        Ok((ledger, ledger_hash))
    }

    fn seed_pack_replay_fixtures(database: &Path) -> TestResult {
        let connection = DbConnection::open_file(database).map_err(|error| error.to_string())?;
        let unavailable_asset = serde_json::json!({"status": "not_recorded", "manifestHash": null});
        let available_search = serde_json::json!({
            "status": "available",
            "manifestHash": fixture_blake3_hash("search-v2")
        });
        let stale_graph = serde_json::json!({
            "status": "stale",
            "manifestHash": fixture_blake3_hash("graph-old")
        });
        let base_pack_hash = fixture_blake3_hash("pack-base");
        let ranking_pack_hash = fixture_blake3_hash("pack-ranking");
        let redaction_pack_hash = fixture_blake3_hash("pack-redaction");
        let degraded_pack_hash = fixture_blake3_hash("pack-degraded");

        let (base_ledger, base_ledger_hash) = pack_fixture_ledger(PackFixtureLedgerInput {
            pack_id: "pack_00000000000000000000000011",
            pack_hash: &base_pack_hash,
            created_at: "2026-04-29T12:01:00+00:00",
            rank: 1,
            relevance: 0.91,
            utility: 0.80,
            redaction_classes: &[],
            search_index: unavailable_asset.clone(),
            graph_snapshot: unavailable_asset.clone(),
            degraded: Vec::new(),
        })?;
        insert_pack_fixture(
            &connection,
            PackFixtureInput {
                id: "pack_00000000000000000000000011",
                pack_hash: &base_pack_hash,
                ledger_hash: Some(&base_ledger_hash),
                ledger_json: Some(base_ledger),
                degraded_json: None,
                created_at: "2026-04-29T12:01:00+00:00",
                rank: 1,
                relevance: 0.91,
                utility: 0.80,
                why: "Selected because the memory matches release-formatting work.",
            },
        )?;

        let (ranking_ledger, ranking_ledger_hash) = pack_fixture_ledger(PackFixtureLedgerInput {
            pack_id: "pack_00000000000000000000000012",
            pack_hash: &ranking_pack_hash,
            created_at: "2026-04-29T12:02:00+00:00",
            rank: 2,
            relevance: 0.84,
            utility: 0.70,
            redaction_classes: &[],
            search_index: unavailable_asset.clone(),
            graph_snapshot: unavailable_asset.clone(),
            degraded: Vec::new(),
        })?;
        insert_pack_fixture(
            &connection,
            PackFixtureInput {
                id: "pack_00000000000000000000000012",
                pack_hash: &ranking_pack_hash,
                ledger_hash: Some(&ranking_ledger_hash),
                ledger_json: Some(ranking_ledger),
                degraded_json: None,
                created_at: "2026-04-29T12:02:00+00:00",
                rank: 2,
                relevance: 0.84,
                utility: 0.70,
                why: "Selected after ranking changed.",
            },
        )?;

        let (redaction_ledger, redaction_ledger_hash) =
            pack_fixture_ledger(PackFixtureLedgerInput {
                pack_id: "pack_00000000000000000000000013",
                pack_hash: &redaction_pack_hash,
                created_at: "2026-04-29T12:03:00+00:00",
                rank: 1,
                relevance: 0.91,
                utility: 0.80,
                redaction_classes: &["anthropic_api_key"],
                search_index: unavailable_asset.clone(),
                graph_snapshot: unavailable_asset.clone(),
                degraded: Vec::new(),
            })?;
        insert_pack_fixture(
            &connection,
            PackFixtureInput {
                id: "pack_00000000000000000000000013",
                pack_hash: &redaction_pack_hash,
                ledger_hash: Some(&redaction_ledger_hash),
                ledger_json: Some(redaction_ledger),
                degraded_json: None,
                created_at: "2026-04-29T12:03:00+00:00",
                rank: 1,
                relevance: 0.91,
                utility: 0.80,
                why: "Selected after redaction classification changed.",
            },
        )?;

        let degraded = serde_json::json!([{
            "code": "context_graph_snapshot_stale",
            "message": "Graph snapshot was stale during pack selection.",
            "severity": "medium"
        }]);
        let (degraded_ledger, degraded_ledger_hash) =
            pack_fixture_ledger(PackFixtureLedgerInput {
                pack_id: "pack_00000000000000000000000014",
                pack_hash: &degraded_pack_hash,
                created_at: "2026-04-29T12:04:00+00:00",
                rank: 1,
                relevance: 0.91,
                utility: 0.80,
                redaction_classes: &[],
                search_index: available_search,
                graph_snapshot: stale_graph,
                degraded: degraded.as_array().cloned().unwrap_or_default(),
            })?;
        insert_pack_fixture(
            &connection,
            PackFixtureInput {
                id: "pack_00000000000000000000000014",
                pack_hash: &degraded_pack_hash,
                ledger_hash: Some(&degraded_ledger_hash),
                ledger_json: Some(degraded_ledger),
                degraded_json: Some(degraded),
                created_at: "2026-04-29T12:04:00+00:00",
                rank: 1,
                relevance: 0.91,
                utility: 0.80,
                why: "Selected with degraded graph evidence.",
            },
        )?;

        connection.close().map_err(|error| error.to_string())
    }

    fn assert_pack_command_golden(
        workspace: &Path,
        database: &Path,
        pack_args: &[&str],
        golden_name: &str,
    ) -> TestResult {
        let workspace_arg = workspace.to_string_lossy().into_owned();
        let database_arg = database.to_string_lossy().into_owned();
        let mut args = vec!["--json", "--workspace", workspace_arg.as_str(), "pack"];
        args.extend_from_slice(pack_args);
        args.extend_from_slice(&["--database", database_arg.as_str()]);

        let output = run_ee(&args)?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("pack stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("pack stderr was not UTF-8: {error}"))?;
        ensure(
            output.status.success(),
            format!("ee {} should succeed; stderr: {stderr}", args.join(" ")),
        )?;
        ensure(
            stderr.is_empty(),
            format!(
                "ee {} stderr must be empty, got: {stderr:?}",
                args.join(" ")
            ),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("ee {} stdout must start with JSON", args.join(" ")),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("ee {} stdout must end with newline", args.join(" ")),
        )?;
        assert_golden("pack", golden_name, &stdout)
    }

    #[test]
    fn pack_replay_available_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("pack-replay-available")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        seed_search_workspace(&workspace, &database)?;
        seed_pack_replay_fixtures(&database)?;

        assert_pack_command_golden(
            &workspace,
            &database,
            &["replay", "pack_00000000000000000000000011"],
            "pack_replay_available.json",
        )
    }

    #[test]
    fn pack_replay_missing_ledger_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("pack-replay-missing-ledger")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        seed_search_workspace(&workspace, &database)?;
        seed_pack_selection(&database)?;

        assert_pack_command_golden(
            &workspace,
            &database,
            &["replay", "pack_00000000000000000000000001"],
            "pack_replay_missing_ledger.json",
        )
    }

    #[test]
    fn pack_diff_no_change_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("pack-diff-no-change")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        seed_search_workspace(&workspace, &database)?;
        seed_pack_replay_fixtures(&database)?;

        assert_pack_command_golden(
            &workspace,
            &database,
            &[
                "diff",
                "pack_00000000000000000000000011",
                "pack_00000000000000000000000011",
            ],
            "pack_diff_no_change.json",
        )
    }

    #[test]
    fn pack_diff_ranking_change_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("pack-diff-ranking")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        seed_search_workspace(&workspace, &database)?;
        seed_pack_replay_fixtures(&database)?;

        assert_pack_command_golden(
            &workspace,
            &database,
            &[
                "diff",
                "pack_00000000000000000000000011",
                "pack_00000000000000000000000012",
            ],
            "pack_diff_ranking_change.json",
        )
    }

    #[test]
    fn pack_diff_redaction_change_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("pack-diff-redaction")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        seed_search_workspace(&workspace, &database)?;
        seed_pack_replay_fixtures(&database)?;

        assert_pack_command_golden(
            &workspace,
            &database,
            &[
                "diff",
                "pack_00000000000000000000000011",
                "pack_00000000000000000000000013",
            ],
            "pack_diff_redaction_change.json",
        )
    }

    #[test]
    fn pack_diff_degraded_assets_match_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("pack-diff-degraded-assets")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        seed_search_workspace(&workspace, &database)?;
        seed_pack_replay_fixtures(&database)?;

        assert_pack_command_golden(
            &workspace,
            &database,
            &[
                "diff",
                "pack_00000000000000000000000011",
                "pack_00000000000000000000000014",
            ],
            "pack_diff_degraded_assets.json",
        )
    }

    fn build_search_index(workspace: &Path, database: &Path, index_dir: &Path) -> TestResult {
        build_search_index_expect(workspace, database, index_dir, 1)
    }

    fn build_search_index_expect(
        workspace: &Path,
        database: &Path,
        index_dir: &Path,
        expected_documents: u32,
    ) -> TestResult {
        let output = Command::new(ee_binary_path()?)
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .arg("--json")
            .arg("--workspace")
            .arg(workspace)
            .arg("index")
            .arg("rebuild")
            .arg("--database")
            .arg(database)
            .arg("--index-dir")
            .arg(index_dir)
            .output()
            .map_err(|error| format!("failed to run offline index rebuild: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("index rebuild stderr was not UTF-8: {error}"))?;
        ensure(
            output.status.success(),
            format!("offline index rebuild should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("offline index rebuild stderr must be empty, got: {stderr:?}"),
        )?;
        let report: serde_json::Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("offline index rebuild stdout was not JSON: {error}"))?;
        ensure_equal(
            &report["data"]["memories_indexed"],
            &serde_json::json!(expected_documents),
            "indexed document count",
        )
    }

    #[test]
    fn golden_path_uses_manifest_dir_and_category() -> TestResult {
        let test = GoldenTest::new("status", "json_output");
        let path = test.golden_path();
        let path_str = path.to_string_lossy();
        ensure_contains(&path_str, "tests/fixtures/golden/status", "path structure")?;
        ensure_contains(&path_str, "json_output.golden", "file name")
    }

    #[test]
    fn format_diff_shows_line_differences() -> TestResult {
        let test = GoldenTest::new("test", "diff");
        let expected = "line1\nline2\nline3";
        let actual = "line1\nchanged\nline3";
        let diff = test.format_diff(expected, actual);
        ensure_contains(&diff, "- line2", "removed line")?;
        ensure_contains(&diff, "+ changed", "added line")?;
        ensure_contains(&diff, "  line1", "unchanged line")
    }

    #[test]
    fn audit_json_contracts_match_goldens() -> TestResult {
        let first = audit_entry(
            "audit_golden_000000000000000001",
            "2026-05-06T13:00:00Z",
            "memory",
            "memory.create",
            None,
            "blake3:row-1",
        );
        let second = audit_entry(
            "audit_golden_000000000000000002",
            "2026-05-06T13:05:00Z",
            "rule",
            "rule.protect",
            Some("blake3:row-1"),
            "blake3:row-2",
        );

        assert_json_golden(
            "audit",
            "verify_empty",
            &AuditVerifyReport {
                schema: "ee.audit.verify.v1".to_owned(),
                integrity_ok: true,
                rows: 0,
                last_hash: None,
                first_break: None,
                issues: vec![],
                shard_count: 0,
                broken_shard_count: 0,
                shards: vec![],
            }
            .to_json(),
        )?;

        assert_json_golden(
            "audit",
            "timeline_single",
            &AuditTimelineReport {
                schema: "ee.audit.timeline.v1".to_owned(),
                entries: vec![first.clone()],
                pagination: TimelinePagination {
                    total_count: 1,
                    returned_count: 1,
                    has_more: false,
                    next_cursor: None,
                },
                degraded: vec![],
            }
            .to_json(),
        )?;

        assert_json_golden(
            "audit",
            "timeline_filtered_window",
            &AuditTimelineReport {
                schema: "ee.audit.timeline.v1".to_owned(),
                entries: vec![second.clone()],
                pagination: TimelinePagination {
                    total_count: 1,
                    returned_count: 1,
                    has_more: true,
                    next_cursor: Some("2".to_owned()),
                },
                degraded: vec![],
            }
            .to_json(),
        )?;

        assert_json_golden(
            "audit",
            "show_single",
            &AuditShowReport {
                schema: "ee.audit.show.v1".to_owned(),
                row: first.clone(),
                linked_snapshot: LinkedSnapshot {
                    target_type: Some("memory".to_owned()),
                    target_id: Some("memory_auditgolden0000000001".to_owned()),
                    found: true,
                    snapshot_hash: Some("blake3:memory-snapshot".to_owned()),
                    snapshot: Some(serde_json::json!({
                        "id": "memory_auditgolden0000000001",
                        "level": "procedural"
                    })),
                },
                hash_chain_valid: true,
            }
            .to_json(),
        )?;

        assert_json_golden(
            "audit",
            "diff_multi",
            &AuditDiffReport {
                schema: "ee.audit.diff.v1".to_owned(),
                from: "2026-05-06T13:00:00Z".to_owned(),
                to: "2026-05-06T13:10:00Z".to_owned(),
                entries: vec![first, second],
                row_count: 2,
            }
            .to_json(),
        )?;

        assert_json_golden(
            "audit",
            "verify_window",
            &AuditVerifyReport {
                schema: "ee.audit.verify.v1".to_owned(),
                integrity_ok: true,
                rows: 1,
                last_hash: Some("blake3:row-2".to_owned()),
                first_break: None,
                issues: vec![],
                shard_count: 0,
                broken_shard_count: 0,
                shards: vec![],
            }
            .to_json(),
        )?;

        assert_json_golden(
            "audit",
            "verify_chain_break",
            &AuditVerifyReport {
                schema: "ee.audit.verify.v1".to_owned(),
                integrity_ok: false,
                rows: 2,
                last_hash: Some("blake3:row-2".to_owned()),
                first_break: Some("audit_golden_000000000000000002".to_owned()),
                issues: vec![VerificationIssue {
                    code: "row_hash_mismatch".to_owned(),
                    audit_id: Some("audit_golden_000000000000000002".to_owned()),
                    shard_id: None,
                    message: "row audit_golden_000000000000000002 hash mismatch: stored blake3:row-2, recomputed blake3:tampered".to_owned(),
                }],
                shard_count: 0,
                broken_shard_count: 0,
                shards: vec![],
            }
            .to_json(),
        )
    }

    #[test]
    fn agent_status_json_matches_golden() -> TestResult {
        assert_agent_stdout_golden(
            &[
                "--workspace",
                DOCTOR_GOLDEN_WORKSPACE,
                "--fields",
                "standard",
                "status",
                "--json",
            ],
            "status.json",
            true,
        )
    }

    #[test]
    fn agent_doctor_json_matches_golden() -> TestResult {
        assert_agent_stdout_golden(
            &[
                "--workspace",
                DOCTOR_GOLDEN_WORKSPACE,
                "--fields",
                "full",
                "doctor",
                "--full",
                "--json",
            ],
            "doctor.json",
            true,
        )
    }

    #[test]
    fn agent_docs_json_matches_golden() -> TestResult {
        assert_agent_stdout_golden(&["--agent-docs"], "agent_docs.json", true)
    }

    #[test]
    fn agent_health_unavailable_json_matches_golden() -> TestResult {
        assert_agent_stdout_golden(
            &["--json", "--workspace", MISSING_GOLDEN_WORKSPACE, "health"],
            "health_unavailable.json",
            true,
        )
    }

    #[test]
    fn agent_search_unavailable_json_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("search-unavailable")?;
        let workspace = artifact_dir.join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--json")
            .arg("--workspace")
            .arg(&workspace)
            .arg("search")
            .arg("format-before-release")
            .output()
            .map_err(|error| format!("failed to run ee search --json: {error}"))?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("search stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("search stderr was not UTF-8: {error}"))?;

        ensure(
            !output.status.success(),
            format!("search should fail without a database; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("search JSON diagnostics must stay out of stderr, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("search stdout must start with JSON data, got: {stdout:?}"),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("search stdout must end with a newline, got: {stdout:?}"),
        )?;

        let normalized = normalize_context_pack_artifact_paths(&stdout);
        assert_golden("agent", "search_unavailable.json", &normalized)
    }

    /// An empty workspace for the gate16 preflight probes (bd-uuaa3). Without
    /// `--workspace` they resolved to the checkout cargo runs in, so `preflight
    /// run` wrote `.ee/preflight_runs.json` there and `show`/`close` read
    /// whatever run store the checkout held. Their assertions are the empty-store
    /// ones, so a fresh directory states that precondition instead of assuming it.
    fn gate16_empty_workspace() -> Result<(tempfile::TempDir, String), String> {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = tempdir.path().to_string_lossy().into_owned();
        Ok((tempdir, workspace))
    }

    #[test]
    fn gate16_preflight_run_json_matches_golden() -> TestResult {
        let (_tempdir, workspace) = gate16_empty_workspace()?;
        let value = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace,
                "preflight",
                "run",
                "deploy production database migration",
            ],
            true,
        )?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "preflight run response schema",
        )?;
        ensure_equal(
            &value["success"],
            &serde_json::json!(true),
            "preflight run success flag",
        )?;
        ensure_equal(
            &value["data"]["degraded"][0]["code"],
            &serde_json::json!("preflight_evidence_unavailable"),
            "preflight run degraded code",
        )?;
        ensure_equal(
            &value["data"]["next_action"],
            &serde_json::json!("collect_preflight_evidence_or_use_risk_review_skill"),
            "preflight run next action",
        )
    }

    #[test]
    fn gate16_preflight_show_json_matches_golden() -> TestResult {
        let (_tempdir, workspace) = gate16_empty_workspace()?;
        let value = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace,
                "preflight",
                "show",
                "pf_gate16_contract",
            ],
            false,
        )?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.error.v2"),
            "preflight show error schema",
        )?;
        ensure_equal(
            &value["error"]["code"],
            &serde_json::json!("not_found"),
            "preflight show error code",
        )?;
        ensure_equal(
            &value["error"]["details"]["id"],
            &serde_json::json!("pf_gate16_contract"),
            "preflight show error id",
        )
    }

    #[test]
    fn gate16_preflight_close_json_matches_golden() -> TestResult {
        let (_tempdir, workspace) = gate16_empty_workspace()?;
        let value = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace,
                "preflight",
                "close",
                "pf_gate16_contract",
                "--cleared",
                "--reason",
                "gate 16 reviewed",
                "--task-outcome",
                "success",
                "--feedback",
                "helped",
                "--dry-run",
            ],
            false,
        )?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.error.v2"),
            "preflight close error schema",
        )?;
        ensure_equal(
            &value["error"]["code"],
            &serde_json::json!("not_found"),
            "preflight close error code",
        )?;
        ensure_equal(
            &value["error"]["details"]["id"],
            &serde_json::json!("pf_gate16_contract"),
            "preflight close error id",
        )
    }

    #[test]
    fn gate16_tripwire_list_json_matches_golden() -> TestResult {
        let value = run_json_stdout(
            &[
                "--json",
                "--workspace",
                MISSING_GOLDEN_WORKSPACE,
                "tripwire",
                "list",
                "--state",
                "triggered",
                "--include-disarmed",
            ],
            true,
        )?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.tripwire.list.v1"),
            "tripwire list schema",
        )?;
        ensure_equal(
            &value["total_count"],
            &serde_json::json!(0),
            "tripwire list total count",
        )?;
        ensure_equal(
            &value["filters_applied"],
            &serde_json::json!(["state=triggered"]),
            "tripwire list filters",
        )
    }

    #[test]
    fn gate16_tripwire_check_json_matches_golden() -> TestResult {
        let value = run_json_stdout(
            &[
                "--json",
                "--workspace",
                MISSING_GOLDEN_WORKSPACE,
                "tripwire",
                "check",
                "tw_004",
                "--task-outcome",
                "success",
                "--dry-run",
            ],
            true,
        )?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.tripwire.check.v1"),
            "tripwire check schema",
        )?;
        ensure_equal(
            &value["result"],
            &serde_json::json!("not_found"),
            "tripwire check result",
        )?;
        ensure_equal(
            &value["degraded"][0]["code"],
            &serde_json::json!("tripwire_inputs_incomplete"),
            "tripwire check degraded code",
        )?;
        ensure_equal(
            &value["dry_run"],
            &serde_json::json!(true),
            "tripwire check preserves dry-run intent",
        )?;
        ensure(
            value["details"].is_string(),
            "tripwire check reports why persisted inputs are unavailable",
        )?;
        ensure_equal(
            &value["mutation_posture"],
            &serde_json::json!("no_persisted_tripwire"),
            "tripwire check mutation posture",
        )
    }

    #[test]
    fn agent_search_json_returns_indexed_memory() -> TestResult {
        let _search_workflow = lock_search_workflow();
        let artifact_dir = unique_artifact_dir("search-json")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        let index_dir = workspace.join(".ee").join("index");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;
        build_search_index(&workspace, &database, &index_dir)?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .env("EE_L2_PACK_CACHE_DISABLE", "1")
            .arg("--json")
            .arg("--workspace")
            .arg(&workspace)
            .arg("search")
            .arg("format before release")
            .arg("--as-of")
            .arg("2026-04-29T12:00:00Z")
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .output()
            .map_err(|error| format!("failed to run ee search --json: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("search stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("search stderr was not UTF-8: {error}"))?;

        // Print STDOUT too. The assertion immediately below REQUIRES stderr to
        // be empty, so reporting only stderr here can never carry the reason:
        // under `--json` the structured error envelope goes to stdout by
        // design. The sibling of this message in
        // tests/search_deterministic_golden.rs failed on bd-hwye2 as
        // "search --json should succeed; stderr: " -- an empty string -- while
        // the cause sat unread in stdout.
        ensure(
            output.status.success(),
            format!(
                "search --json should succeed; exit {:?}; stderr: {stderr}; stdout: {}",
                output.status.code(),
                if stdout.trim().is_empty() {
                    "<empty>".to_owned()
                } else {
                    stdout.chars().take(600).collect::<String>()
                }
            ),
        )?;
        ensure(
            stderr.is_empty(),
            format!("search --json stderr must be empty, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("search stdout must start with JSON data, got: {stdout:?}"),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("search stdout must end with a newline, got: {stdout:?}"),
        )?;

        let value: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "search schema",
        )?;
        ensure_equal(
            &value["success"],
            &serde_json::json!(true),
            "search success",
        )?;
        ensure_equal(
            &value["data"]["command"],
            &serde_json::json!("search"),
            "search command",
        )?;
        ensure_equal(
            &value["data"]["status"],
            &serde_json::json!("success"),
            "search status",
        )?;
        ensure_equal(
            &value["data"]["resultCount"],
            &serde_json::json!(1),
            "search result count",
        )?;
        ensure_equal(
            &value["data"]["results"][0]["docId"],
            &serde_json::json!("mem_00000000000000000000000001"),
            "search result memory id",
        )?;
        ensure_equal(
            &value["data"]["results"][0]["memoryId"],
            &serde_json::json!("mem_00000000000000000000000001"),
            "search result canonical memory id",
        )?;
        let scoring = &value["data"]["results"][0]["metadata"]["qualityScoring"];
        ensure_equal(
            &scoring["schema"],
            &serde_json::json!("ee.search.quality_scoring.v1"),
            "search quality scoring is exposed in extensible metadata",
        )?;
        ensure_equal(
            &scoring["referenceTime"],
            &serde_json::json!("2026-04-29T12:00:00Z"),
            "search quality scoring uses the fixed fixture clock",
        )?;
        ensure_json_number_close(
            &scoring["components"]["finalScore"],
            &serde_json::json!(0.9936),
            0.000_001,
            "observed confidence, utility and scope affect production ranking",
        )?;
        ensure_equal(
            &value["data"]["metrics"]["requestedLimit"],
            &serde_json::json!(10),
            "search metrics requested limit",
        )?;
        ensure_equal(
            &value["data"]["metrics"]["returnedCount"],
            &serde_json::json!(1),
            "search metrics returned count",
        )?;
        ensure_equal(
            &value["data"]["metrics"]["errorCount"],
            &serde_json::json!(0),
            "search metrics error count",
        )?;
        ensure_json_number_close(
            &value["data"]["metrics"]["scoreDistribution"]["top"],
            &value["data"]["results"][0]["relevanceScore"],
            0.000_001,
            "search metrics top relevance",
        )?;
        let source = value["data"]["results"][0]["source"]
            .as_str()
            .ok_or_else(|| "search result source must be a string".to_string())?;
        let source_count_key = match source {
            "semantic_fast" => "semanticFast",
            "semantic_quality" => "semanticQuality",
            other => other,
        };
        ensure_equal(
            &value["data"]["metrics"]["sourceCounts"][source_count_key],
            &serde_json::json!(1),
            "search metrics source count",
        )
    }

    #[test]
    fn agent_context_json_returns_indexed_memory() -> TestResult {
        let _search_workflow = lock_search_workflow();
        let artifact_dir = unique_artifact_dir("context-json")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        let index_dir = workspace.join(".ee").join("index");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;
        build_search_index(&workspace, &database, &index_dir)?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            // Isolate the user-global memory store. Unset, ee resolves it
            // from HOME/.local/share/ee, so the WORKER's own store leaked in:
            // on a host holding one at an old schema, the pack gains a
            // global_lane_migration_required degradation and every count and
            // snapshot digest derived from degraded[] moves. Two different RCH
            // workers have
            // one; the workers bd-8ig10 was verified on did not
            // (bd-context-pack-golden-stale-and-load-sensitive-8ig10).
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .env("EE_L2_PACK_CACHE_DISABLE", "1")
            .arg("--json")
            .arg("--workspace")
            .arg(&workspace)
            .arg("pack")
            .arg("format before release")
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .arg("--profile")
            .arg("compact")
            .arg("--max-tokens")
            .arg("4000")
            .arg("--candidate-pool")
            .arg("10")
            .arg("--as-of")
            .arg("2026-04-29T12:00:00Z")
            .output()
            .map_err(|error| format!("failed to run ee context --json: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("context stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("context stderr was not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!("context --json should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("context --json stderr must be empty, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("context stdout must start with JSON data, got: {stdout:?}"),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("context stdout must end with a newline, got: {stdout:?}"),
        )?;

        let value: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "context schema",
        )?;
        ensure_equal(
            &value["success"],
            &serde_json::json!(true),
            "context success",
        )?;
        ensure_equal(
            &value["data"]["command"],
            &serde_json::json!("pack"),
            "context command",
        )?;
        ensure_equal(
            &value["data"]["request"]["query"],
            &serde_json::json!("format before release"),
            "context request query",
        )?;
        ensure_equal(
            &value["data"]["request"]["profile"],
            &serde_json::json!("compact"),
            "context request profile",
        )?;
        ensure_equal(
            &value["data"]["request"]["candidatePool"],
            &serde_json::json!(10),
            "context request candidate pool",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["schema"],
            &serde_json::json!("ee.rerank_posture.v1"),
            "context production rerank schema",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["configured"],
            &serde_json::json!("off"),
            "context configured rerank mode",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["advisory"],
            &serde_json::Value::Null,
            "context disabled reranker has no false advisory",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["advisorySummary"]["scope"],
            &serde_json::json!("response"),
            "context production rerank advisory scope",
        )?;
        ensure_equal(
            &value["data"]["pack"]["meta"]["algorithm"]["objective"],
            &serde_json::json!("mmr_redundancy"),
            "context algorithm objective",
        )?;
        // Bead bd-2pe1z (A1 phase 2): selectionAudit.steps[] is gone;
        // the per-item rank trace is now inline on items[]. Read from the
        // canonical items[] location instead.
        ensure_equal(
            &value["data"]["pack"]["items"][0]["memoryId"],
            &serde_json::json!("mem_00000000000000000000000001"),
            "canonical first-item memory id",
        )?;

        let items = value["data"]["pack"]["items"]
            .as_array()
            .ok_or_else(|| "context pack items must be an array".to_string())?;
        ensure_equal(&items.len(), &1_usize, "context item count")?;
        ensure_equal(
            &items[0]["memoryId"],
            &serde_json::json!("mem_00000000000000000000000001"),
            "context item memory id",
        )?;
        ensure_contains(
            items[0]["content"].as_str().unwrap_or_default(),
            "cargo fmt --check",
            "context item content",
        )?;

        let provenance = items[0]["provenance"]
            .as_array()
            .ok_or_else(|| "context item provenance must be an array".to_string())?;
        ensure(
            !provenance.is_empty(),
            "context item provenance must be present",
        )?;

        let normalized = normalize_context_pack_json(&stdout)?;
        assert_golden("agent", "context_pack.json", &normalized)
    }

    #[test]
    fn agent_pack_query_file_json_matches_context_pack_golden() -> TestResult {
        let _search_workflow = lock_search_workflow();
        let artifact_dir = unique_artifact_dir("pack-query-file-json")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        let index_dir = workspace.join(".ee").join("index");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;
        build_search_index(&workspace, &database, &index_dir)?;
        let query_file = workspace.join("context.eeq.json");
        fs::write(
            &query_file,
            r#"{
              "version": "ee.query.v1",
              "query": {"text": "format before release", "mode": "hybrid"},
              "time": {
                "after": "2026-04-29T12:00:00+00:00",
                "before": "2026-04-29T12:00:00+00:00"
              },
              "asOf": "2026-04-29T12:00:00+00:00",
              "temporalValidity": {
                "posture": "strict",
                "referenceTime": "2026-04-29T12:00:00+00:00"
              },
              "budget": {"maxTokens": 4000, "candidatePool": 10, "maxResults": 1},
              "output": {"format": "json", "profile": "compact", "explain": true}
            }"#,
        )
        .map_err(|error| error.to_string())?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--workspace")
            .arg(&workspace)
            .arg("pack")
            .arg("build")
            .arg("--query-file")
            .arg(&query_file)
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .output()
            .map_err(|error| format!("failed to run ee pack --query-file: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("pack query-file stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("pack query-file stderr was not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!("pack query-file should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("pack query-file stderr must be empty, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("pack query-file stdout must start with JSON data, got: {stdout:?}"),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("pack query-file stdout must end with a newline, got: {stdout:?}"),
        )?;

        let value: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "pack query-file schema",
        )?;
        ensure_equal(
            &value["data"]["request"]["query"],
            &serde_json::json!("format before release"),
            "pack query-file query",
        )?;
        ensure_equal(
            &value["data"]["request"]["profile"],
            &serde_json::json!("compact"),
            "pack query-file profile",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["schema"],
            &serde_json::json!("ee.rerank_posture.v1"),
            "query-file production rerank schema",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["configured"],
            &serde_json::json!("off"),
            "query-file configured rerank mode",
        )?;
        ensure_equal(
            &value["data"]["rerank"]["advisory"],
            &serde_json::Value::Null,
            "query-file disabled reranker has no false advisory",
        )?;
        ensure(
            value.pointer("/data/pack/selectionAudit").is_some(),
            "pack build output must include selectionAudit",
        )?;
        ensure(
            value.pointer("/data/pack/selectionCertificate").is_none(),
            "pack build output must omit deprecated selectionCertificate by default",
        )?;
        ensure(
            value
                .pointer("/data/pack/meta/algorithm/guaranteeStatus")
                .is_none(),
            "pack build output must omit guaranteeStatus",
        )?;

        let legacy_output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_LEGACY_SELECTION_CERTIFICATE", "1")
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--workspace")
            .arg(&workspace)
            .arg("pack")
            .arg("build")
            .arg("--query-file")
            .arg(&query_file)
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .output()
            .map_err(|error| format!("failed to run legacy ee pack build --query-file: {error}"))?;
        let legacy_stdout = String::from_utf8(legacy_output.stdout)
            .map_err(|error| format!("legacy pack query-file stdout was not UTF-8: {error}"))?;
        let legacy_stderr = String::from_utf8(legacy_output.stderr)
            .map_err(|error| format!("legacy pack query-file stderr was not UTF-8: {error}"))?;
        ensure(
            legacy_output.status.success(),
            format!("legacy pack query-file should succeed; stderr: {legacy_stderr}"),
        )?;
        ensure(
            legacy_stderr.is_empty(),
            format!("legacy pack query-file stderr must be empty, got: {legacy_stderr:?}"),
        )?;
        let legacy_value: serde_json::Value =
            serde_json::from_str(&legacy_stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &legacy_value["data"]["pack"]["deprecation"]["deprecatedField"],
            &serde_json::json!("selectionCertificate"),
            "legacy selectionCertificate deprecation field",
        )?;
        ensure_equal(
            &legacy_value["data"]["pack"]["deprecation"]["replacementField"],
            &serde_json::json!("selectionAudit"),
            "legacy selectionCertificate replacement field",
        )?;
        ensure(
            legacy_value
                .pointer("/data/pack/selectionCertificate/algorithmId")
                .is_some(),
            "legacy pack output must include selectionCertificate when opted in",
        )?;
        ensure(
            legacy_value
                .pointer("/data/pack/selectionCertificate/guaranteeStatus")
                .is_none(),
            "legacy pack output must still omit guaranteeStatus",
        )?;

        let normalized = normalize_context_pack_json(&stdout)?;
        assert_golden("agent", "query_file_context_pack.json", &normalized)
    }

    #[test]
    fn agent_pack_query_file_graph_hints_match_context_pack_golden() -> TestResult {
        let _search_workflow = lock_search_workflow();
        let artifact_dir = unique_artifact_dir("pack-query-file-graph")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        let index_dir = workspace.join(".ee").join("index");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_graph_query_workspace(&workspace, &database)?;
        build_search_index_expect(&workspace, &database, &index_dir, 2)?;
        let query_file = workspace.join("graph.eeq.json");
        fs::write(
            &query_file,
            r#"{
              "version": "ee.query.v1",
              "query": {"text": "graph anchor release", "mode": "hybrid"},
              "asOf": "2026-05-08T12:00:00Z",
              "graph": {
                "seedMemories": ["mem_00000000000000000000000101"],
                "traversal": "outbound",
                "maxHops": 1,
                "linkTypes": ["supports"],
                "includeOrphans": false
              },
              "budget": {"maxTokens": 4000, "candidatePool": 10, "maxResults": 2},
              "output": {"format": "json", "profile": "compact", "explain": true}
            }"#,
        )
        .map_err(|error| error.to_string())?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--workspace")
            .arg(&workspace)
            .arg("pack")
            .arg("--query-file")
            .arg(&query_file)
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .output()
            .map_err(|error| format!("failed to run ee pack graph query-file: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("pack graph query-file stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("pack graph query-file stderr was not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!("pack graph query-file should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("pack graph query-file stderr must be empty, got: {stderr:?}"),
        )?;

        let value: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "pack graph query-file schema",
        )?;
        ensure_equal(
            &value["data"]["pack"]["items"][0]["memoryId"],
            &serde_json::json!("mem_00000000000000000000000101"),
            "graph seed item rank",
        )?;
        ensure_equal(
            &value["data"]["pack"]["items"][1]["memoryId"],
            &serde_json::json!("mem_00000000000000000000000102"),
            "graph neighbor item rank",
        )?;

        let normalized = normalize_context_pack_json(&stdout)?;
        assert_golden("agent", "query_file_graph_context_pack.json", &normalized)
    }

    #[test]
    fn agent_context_markdown_returns_formatted_pack() -> TestResult {
        let _search_workflow = lock_search_workflow();
        let artifact_dir = unique_artifact_dir("context-markdown")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        let index_dir = workspace.join(".ee").join("index");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;
        build_search_index(&workspace, &database, &index_dir)?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            // User-global store isolated for the same reason as the JSON twin.
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .env("EE_L2_PACK_CACHE_DISABLE", "1")
            .arg("--format")
            .arg("markdown")
            .arg("--workspace")
            .arg(&workspace)
            .arg("pack")
            .arg("format before release")
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .arg("--profile")
            .arg("compact")
            .arg("--max-tokens")
            .arg("4000")
            .arg("--as-of")
            .arg("2026-04-29T12:00:00Z")
            .output()
            .map_err(|error| format!("failed to run ee context --format markdown: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("context markdown stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("context markdown stderr was not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!("context --format markdown should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("context --format markdown stderr must be empty, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('#'),
            format!("context markdown must start with # header, got: {stdout:?}"),
        )?;
        ensure_contains(&stdout, "Context Pack:", "should have pack header")?;
        ensure_contains(&stdout, "format before release", "should have query")?;
        ensure_contains(&stdout, "cargo fmt --check", "should have memory content")?;

        let normalized = normalize_context_pack_text(&stdout);
        assert_golden("agent", "context_pack.md", &normalized)
    }

    #[test]
    fn agent_context_markdown_provenance_hash_stability_and_artifact_logging() -> TestResult {
        let _search_workflow = lock_search_workflow();
        let artifact_dir = unique_artifact_dir("context-md-provenance")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        let index_dir = workspace.join(".ee").join("index");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;
        build_search_index(&workspace, &database, &index_dir)?;

        // Run context --json twice to verify pack hash stability (determinism).
        let run_context_json = || {
            Command::new(env!("CARGO_BIN_EXE_ee"))
                .env("EE_EMBED_DOWNLOAD", "off")
                .env(
                    "EE_EMBED_MODEL_DIR",
                    workspace.join(".ee").join("empty-model-cache"),
                )
                .env(
                    "XDG_DATA_HOME",
                    workspace.join(".ee").join("empty-user-data"),
                )
                .env("EE_L2_PACK_CACHE_DISABLE", "1")
                .arg("--json")
                .arg("--workspace")
                .arg(&workspace)
                .arg("pack")
                .arg("format before release")
                .arg("--database")
                .arg(&database)
                .arg("--index-dir")
                .arg(&index_dir)
                .arg("--profile")
                .arg("compact")
                .arg("--max-tokens")
                .arg("4000")
                .output()
        };

        let output1 = run_context_json()
            .map_err(|error| format!("first context --json run failed: {error}"))?;
        ensure(
            output1.status.success(),
            format!(
                "first context --json should succeed; stderr: {}",
                String::from_utf8_lossy(&output1.stderr)
            ),
        )?;

        let stdout1 = String::from_utf8(output1.stdout)
            .map_err(|error| format!("first context stdout not UTF-8: {error}"))?;
        let json1: serde_json::Value =
            serde_json::from_str(&stdout1).map_err(|error| error.to_string())?;
        let hash1 = json1["data"]["pack"]["hash"]
            .as_str()
            .ok_or_else(|| "first run missing pack hash".to_string())?;

        let output2 = run_context_json()
            .map_err(|error| format!("second context --json run failed: {error}"))?;
        ensure(
            output2.status.success(),
            format!(
                "second context --json should succeed; stderr: {}",
                String::from_utf8_lossy(&output2.stderr)
            ),
        )?;

        let stdout2 = String::from_utf8(output2.stdout)
            .map_err(|error| format!("second context stdout not UTF-8: {error}"))?;
        let json2: serde_json::Value =
            serde_json::from_str(&stdout2).map_err(|error| error.to_string())?;
        let hash2 = json2["data"]["pack"]["hash"]
            .as_str()
            .ok_or_else(|| "second run missing pack hash".to_string())?;

        ensure_equal(&hash1, &hash2, "pack hash determinism")?;
        ensure(
            hash1.starts_with("blake3:"),
            format!("pack hash must be blake3 prefixed, got: {hash1}"),
        )?;

        // Run context --format markdown and verify provenance elements.
        let output_md = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env("EE_EMBED_DOWNLOAD", "off")
            .env(
                "EE_EMBED_MODEL_DIR",
                workspace.join(".ee").join("empty-model-cache"),
            )
            .env("EE_L2_PACK_CACHE_DISABLE", "1")
            .arg("--format")
            .arg("markdown")
            .arg("--workspace")
            .arg(&workspace)
            .arg("pack")
            .arg("format before release")
            .arg("--database")
            .arg(&database)
            .arg("--index-dir")
            .arg(&index_dir)
            .arg("--profile")
            .arg("compact")
            .arg("--max-tokens")
            .arg("4000")
            .output()
            .map_err(|error| format!("context --format markdown failed: {error}"))?;

        let stdout_md = String::from_utf8(output_md.stdout)
            .map_err(|error| format!("markdown stdout not UTF-8: {error}"))?;

        ensure(
            output_md.status.success(),
            format!(
                "context --format markdown should succeed; stderr: {}",
                String::from_utf8_lossy(&output_md.stderr)
            ),
        )?;

        // Verify markdown contains provenance section.
        ensure_contains(&stdout_md, "**Provenance:**", "markdown provenance header")?;
        ensure_contains(
            &stdout_md,
            "file://AGENTS.md",
            "markdown provenance file reference",
        )?;

        // Verify selection rationale (the "Why:" section).
        ensure_contains(
            &stdout_md,
            "**Why:**",
            "markdown selection rationale header",
        )?;
        // Bead bd-17c65.1.3 (A3) — per-item why is now a one-line
        // reason starting "matched '<query>' via <source>". The old
        // "Deterministic retrieval explanation..." paragraph moved to
        // pack-level metadata.
        ensure_contains(
            &stdout_md,
            "matched '",
            "markdown selection rationale (A3 one-liner shape)",
        )?;
        ensure_contains(
            &stdout_md,
            "relevance ",
            "markdown selection rationale relevance score",
        )?;

        // Verify trust class is documented.
        ensure_contains(&stdout_md, "**Trust:**", "markdown trust header")?;
        ensure_contains(&stdout_md, "human_explicit", "markdown trust class")?;

        // Verify artifact logging: pack_records table should have entries.
        // Use list_pack_records_for_memory which returns pack records that include the test memory.
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let pack_history = connection
            .list_pack_records_for_memory("mem_00000000000000000000000001", 10)
            .map_err(|error| format!("failed to list pack records: {error}"))?;
        ensure(
            !pack_history.is_empty(),
            "pack_records should have entries for the test memory",
        )?;

        // Verify the pack record has expected fields.
        let (pack_record, pack_item) = &pack_history[0];
        ensure_equal(
            &pack_record.query,
            &"format before release".to_string(),
            "pack record query",
        )?;
        ensure_equal(
            &pack_record.profile,
            &"compact".to_string(),
            "pack record profile",
        )?;
        ensure(
            pack_record.pack_hash.starts_with("blake3:"),
            format!(
                "pack record hash must be blake3 prefixed, got: {}",
                pack_record.pack_hash
            ),
        )?;

        // Verify pack item links memory correctly.
        ensure_equal(
            &pack_item.memory_id,
            &"mem_00000000000000000000000001".to_string(),
            "pack item memory id",
        )?;
        ensure_equal(
            &pack_item.section,
            &"procedural_rules".to_string(),
            "pack item section",
        )?;
        ensure(
            !pack_item.why.is_empty(),
            "pack item why (selection rationale) must be populated",
        )?;

        connection.close().map_err(|error| error.to_string())?;

        Ok(())
    }

    #[test]
    fn share_preview_json_contracts_match_goldens() -> TestResult {
        let metadata_only = [SharePreviewCandidate {
            memory_id: "mem_sharepreview00000000000001",
            entity_revision: "2026-08-07T20:00:00Z",
            level: "procedural",
            kind: "rule",
            trust_class: "agent_validated",
            material_lane: "metadata",
            redaction_class: "metadata_only",
            policy_action: "allow",
            content_preview: "Metadata lane only.",
            estimated_bytes: 24,
            body_bytes: 0,
            embedding_bytes: 0,
        }];
        let body_allowed = [
            metadata_only[0],
            SharePreviewCandidate {
                memory_id: "mem_sharepreview00000000000001",
                entity_revision: "2026-08-07T20:00:00Z",
                level: "procedural",
                kind: "rule",
                trust_class: "agent_validated",
                material_lane: "body",
                redaction_class: "body_allowed",
                policy_action: "allow",
                content_preview: "Redacted body lane example.",
                estimated_bytes: 64,
                body_bytes: 64,
                embedding_bytes: 0,
            },
        ];
        let embedding_denied = [
            metadata_only[0],
            SharePreviewCandidate {
                memory_id: "mem_sharepreview00000000000001",
                entity_revision: "2026-08-07T20:00:00Z",
                level: "procedural",
                kind: "rule",
                trust_class: "agent_validated",
                material_lane: "embedding",
                redaction_class: "embedding_denied",
                policy_action: "deny",
                content_preview: "Embedding lane denied.",
                estimated_bytes: 0,
                body_bytes: 0,
                embedding_bytes: 0,
            },
        ];

        for (name, candidates) in [
            ("preview_metadata_only", metadata_only.as_slice()),
            ("preview_body_allowed", body_allowed.as_slice()),
            ("preview_embedding_denied", embedding_denied.as_slice()),
        ] {
            let report = build_share_preview(&SharePreviewInput {
                target_peer_id: "peer_alpha",
                candidates,
                consent_required: true,
                max_examples: 0,
            });
            let json = serde_json::to_string(&report).map_err(|error| error.to_string())?;
            assert_json_golden("share", name, &json)?;
        }

        Ok(())
    }

    #[test]
    fn agent_curate_review_dry_run_returns_preview_without_mutation() -> TestResult {
        let artifact_dir = unique_artifact_dir("curate-dry-run")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(workspace.join(".ee")).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        // Compute workspace_id using the same algorithm as stable_workspace_id.
        let workspace_id = compute_stable_workspace_id(&workspace);

        // Set up database with migrations.
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;

        // Insert workspace with the correct stable ID.
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("curate-dry-run-test".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;

        // Insert a memory that the curation candidate targets.
        connection
            .insert_memory(
                "mem_00000000000000curatedry001",
                &CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "procedural".to_string(),
                    kind: "guideline".to_string(),
                    content: "Original memory content for curation test.".to_string(),
                    workflow_id: None,
                    confidence: 0.6,
                    utility: 0.7,
                    importance: 0.5,
                    provenance_uri: Some("file://test.md#L1-5".to_string()),
                    trust_class: "agent_assertion".to_string(),
                    trust_subclass: None,
                    valid_from: None,
                    valid_to: None,
                    tags: vec!["curation-test".to_string()],
                },
            )
            .map_err(|error| error.to_string())?;

        // Insert a curation candidate proposing a confidence boost.
        connection
            .insert_curation_candidate(
                "curate_00000000000000000drytest01",
                &CreateCurationCandidateInput {
                    workspace_id: workspace_id.clone(),
                    candidate_type: "promote".to_string(),
                    target_memory_id: Some("mem_00000000000000curatedry001".to_string()),
                    proposed_content: None,
                    proposed_confidence: Some(0.85),
                    proposed_trust_class: Some("agent_validated".to_string()),
                    source_type: "feedback_event".to_string(),
                    source_id: Some("test-feedback-001".to_string()),
                    reason: "Multiple positive signals indicate higher confidence warranted."
                        .to_string(),
                    confidence: 0.8,
                    status: Some("pending".to_string()),
                    created_at: Some("2026-04-30T10:00:00+00:00".to_string()),
                    ttl_expires_at: None,
                    derivation_source_refs_json: None,
                    derivation_metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())?;

        connection.close().map_err(|error| error.to_string())?;

        // Run curate accept with --dry-run to verify preview behavior.
        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--json")
            .arg("--workspace")
            .arg(&workspace)
            .arg("curate")
            .arg("accept")
            .arg("curate_00000000000000000drytest01")
            .arg("--dry-run")
            .arg("--database")
            .arg(&database)
            .output()
            .map_err(|error| format!("failed to run ee curate accept --dry-run: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("curate accept stdout not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("curate accept stderr not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!(
                "curate accept --dry-run should succeed; exit={:?} stdout={stdout} stderr={stderr}",
                output.status.code()
            ),
        )?;
        ensure(
            stderr.is_empty(),
            format!("curate accept --dry-run stderr must be empty, got: {stderr:?}"),
        )?;

        // Parse JSON output and verify preview fields.
        let json: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &json["schema"],
            &serde_json::json!("ee.response.v2"),
            "curate accept schema",
        )?;
        ensure_equal(
            &json["success"],
            &serde_json::json!(true),
            "curate accept success",
        )?;
        ensure_equal(
            &json["data"]["command"],
            &serde_json::json!("curate accept"),
            "curate accept command",
        )?;

        // Verify key fields match the expected curate review response structure.
        ensure_equal(
            &json["data"]["candidateId"],
            &serde_json::json!("curate_00000000000000000drytest01"),
            "curate accept candidate id",
        )?;

        // Verify dry-run indicator is present.
        ensure_equal(
            &json["data"]["dryRun"],
            &serde_json::json!(true),
            "curate accept dry-run flag",
        )?;

        // Verify mutation.persisted is false (confirming dry-run did not persist).
        ensure_equal(
            &json["data"]["mutation"]["persisted"],
            &serde_json::json!(false),
            "curate accept mutation.persisted",
        )?;

        // Verify mutation shows what would change.
        ensure_equal(
            &json["data"]["mutation"]["fromStatus"],
            &serde_json::json!("pending"),
            "curate accept mutation.fromStatus",
        )?;
        ensure_equal(
            &json["data"]["mutation"]["toStatus"],
            &serde_json::json!("approved"),
            "curate accept mutation.toStatus",
        )?;

        // Verify NO mutation occurred: re-open database and check candidate status.
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let candidate = connection
            .get_curation_candidate(&workspace_id, "curate_00000000000000000drytest01")
            .map_err(|error| format!("failed to get candidate: {error}"))?
            .ok_or_else(|| "candidate not found".to_string())?;

        // Status should still be "pending", not "approved".
        ensure_equal(
            &candidate.status,
            &"pending".to_string(),
            "candidate status after dry-run",
        )?;
        // Review state should still be "new", not "accepted".
        ensure_equal(
            &candidate.review_state,
            &"new".to_string(),
            "candidate review_state after dry-run",
        )?;
        // reviewed_at should be None since no actual review happened.
        ensure(
            candidate.reviewed_at.is_none(),
            format!(
                "candidate reviewed_at should be None after dry-run, got: {:?}",
                candidate.reviewed_at
            ),
        )?;

        connection.close().map_err(|error| error.to_string())?;

        Ok(())
    }

    #[test]
    fn curate_review_with_reason_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("curate-review-reason")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(workspace.join(".ee")).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        let workspace_id = compute_stable_workspace_id(&workspace);
        let memory_id = "mem_00000000000000000000004201";
        let accept_id = "curate_00000000000000000000000001";
        let reject_id = "curate_00000000000000000000000002";
        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace.to_string_lossy().into_owned(),
                    name: Some("curate-review-reason-test".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "procedural".to_string(),
                    kind: "guideline".to_string(),
                    content: "Use explicit reasons when reviewing curation candidates.".to_string(),
                    workflow_id: None,
                    confidence: 0.6,
                    utility: 0.7,
                    importance: 0.5,
                    provenance_uri: Some("file://curate-review-reason.md#L1".to_string()),
                    trust_class: "agent_assertion".to_string(),
                    trust_subclass: None,
                    valid_from: None,
                    valid_to: None,
                    tags: vec!["curation-test".to_string()],
                },
            )
            .map_err(|error| error.to_string())?;

        for (candidate_id, candidate_reason) in [
            (accept_id, "Accept candidate fixture."),
            (reject_id, "Reject candidate fixture."),
        ] {
            connection
                .insert_curation_candidate(
                    candidate_id,
                    &CreateCurationCandidateInput {
                        workspace_id: workspace_id.clone(),
                        candidate_type: "promote".to_string(),
                        target_memory_id: Some(memory_id.to_string()),
                        proposed_content: None,
                        proposed_confidence: Some(0.82),
                        proposed_trust_class: Some("agent_validated".to_string()),
                        source_type: "feedback_event".to_string(),
                        source_id: Some(format!("golden-{candidate_id}")),
                        reason: candidate_reason.to_string(),
                        confidence: 0.76,
                        status: Some("pending".to_string()),
                        created_at: Some("2026-05-01T00:00:02Z".to_string()),
                        ttl_expires_at: None,
                        derivation_source_refs_json: None,
                        derivation_metadata_json: None,
                    },
                )
                .map_err(|error| error.to_string())?;
        }

        let accept = review_curation_candidate(&CurateReviewOptions {
            workspace_path: &workspace,
            database_path: Some(&database),
            candidate_id: accept_id,
            action: CurateReviewAction::Accept,
            actor: Some("agent-1"),
            dry_run: false,
            snoozed_until: None,
            reason: Some("human validated"),
            merge_into_candidate_id: None,
        })
        .map_err(|error| error.to_string())?;
        let reject = review_curation_candidate(&CurateReviewOptions {
            workspace_path: &workspace,
            database_path: Some(&database),
            candidate_id: reject_id,
            action: CurateReviewAction::Reject,
            actor: Some("agent-1"),
            dry_run: false,
            snoozed_until: None,
            reason: Some("duplicate of accepted rule"),
            merge_into_candidate_id: None,
        })
        .map_err(|error| error.to_string())?;

        let accept_audit_id = accept
            .mutation
            .audit_id
            .as_deref()
            .ok_or_else(|| "accept audit id must be present".to_string())?;
        let reject_audit_id = reject
            .mutation
            .audit_id
            .as_deref()
            .ok_or_else(|| "reject audit id must be present".to_string())?;
        let accept_audit = connection
            .get_audit(accept_audit_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "accept audit row missing".to_string())?;
        let reject_audit = connection
            .get_audit(reject_audit_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "reject audit row missing".to_string())?;

        let golden = serde_json::json!({
            "schema": "ee.curate.review_reason_golden.v1",
            "accept": {
                "response": curate_review_response_projection(&accept)?,
                "audit": curate_review_audit_projection(&accept_audit)?,
            },
            "reject": {
                "response": curate_review_response_projection(&reject)?,
                "audit": curate_review_audit_projection(&reject_audit)?,
            },
        });
        let pretty = serde_json::to_string_pretty(&golden)
            .map_err(|error| format!("failed to serialize curate review golden: {error}"))?
            + "\n";
        assert_golden("curate", "review_with_reason.json", &pretty)
    }

    fn curate_review_response_projection(
        report: &ee::core::curate::CurateReviewReport,
    ) -> Result<serde_json::Value, String> {
        let response: serde_json::Value =
            serde_json::from_str(&output::render_curate_review_json(report))
                .map_err(|error| format!("curate review response JSON parse failed: {error}"))?;
        Ok(serde_json::json!({
            "schema": response["schema"],
            "success": response["success"],
            "data": {
                "schema": response["data"]["schema"],
                "command": response["data"]["command"],
                "candidateId": response["data"]["candidateId"],
                "dryRun": response["data"]["dryRun"],
                "durableMutation": response["data"]["durableMutation"],
                "review": {
                    "status": response["data"]["review"]["status"],
                    "decision": response["data"]["review"]["decision"],
                    "action": response["data"]["review"]["action"],
                },
                "mutation": {
                    "fromStatus": response["data"]["mutation"]["fromStatus"],
                    "toStatus": response["data"]["mutation"]["toStatus"],
                    "fromReviewState": response["data"]["mutation"]["fromReviewState"],
                    "toReviewState": response["data"]["mutation"]["toReviewState"],
                    "persisted": response["data"]["mutation"]["persisted"],
                    "reviewedBy": response["data"]["mutation"]["reviewedBy"],
                    "reviewedAtPresent": response["data"]["mutation"]["reviewedAt"].is_string(),
                    "auditIdPresent": response["data"]["mutation"]["auditId"].is_string(),
                }
            }
        }))
    }

    fn curate_review_audit_projection(
        audit: &StoredAuditEntry,
    ) -> Result<serde_json::Value, String> {
        let details: serde_json::Value = serde_json::from_str(
            audit
                .details
                .as_deref()
                .ok_or_else(|| "curate review audit details missing".to_string())?,
        )
        .map_err(|error| format!("curate review audit details parse failed: {error}"))?;
        Ok(serde_json::json!({
            "actor": audit.actor.as_deref(),
            "action": &audit.action,
            "targetType": audit.target_type.as_deref(),
            "targetId": audit.target_id.as_deref(),
            "details": {
                "candidateId": details["candidateId"],
                "action": details["action"],
                "fromStatus": details["fromStatus"],
                "toStatus": details["toStatus"],
                "fromReviewState": details["fromReviewState"],
                "toReviewState": details["toReviewState"],
                "decision": details["decision"],
                "reason": details["reason"],
            }
        }))
    }

    #[test]
    fn rate_distortion_report_to_json_golden() -> TestResult {
        use ee::pack::{RateDistortionReport, SectionBudgetReport};

        let mut report = RateDistortionReport::new(4000, 3200).with_candidates(10, 5);
        report.add_section(
            SectionBudgetReport::new("procedural_rules", 1200, 1000).with_candidates(4),
        );
        report.add_section(SectionBudgetReport::new("evidence", 800, 600).with_candidates(3));
        let json = report.to_json();

        let value: serde_json::Value =
            serde_json::from_str(&json).map_err(|error| error.to_string())?;
        ensure(
            value["schema"].as_str().is_some(),
            "rate distortion JSON must have schema field",
        )?;
        ensure(
            value["budgetTokens"].as_u64() == Some(4000),
            "rate distortion JSON budgetTokens must be 4000",
        )?;
        ensure(
            value["usedTokens"].as_u64() == Some(3200),
            "rate distortion JSON usedTokens must be 3200",
        )?;
        ensure(
            value["slackTokens"].as_u64() == Some(800),
            "rate distortion JSON slackTokens must be 800",
        )?;
        ensure(
            value["sections"]
                .as_array()
                .is_some_and(|arr| arr.len() == 2),
            "rate distortion JSON must have 2 sections",
        )?;

        let pretty =
            serde_json::to_string_pretty(&value).map_err(|error| error.to_string())? + "\n";
        assert_golden("pack", "rate_distortion_report.json", &pretty)
    }

    #[test]
    fn section_budget_report_to_json_golden() -> TestResult {
        use ee::pack::SectionBudgetReport;

        let section =
            SectionBudgetReport::new("test \"quoted\" name", 1000, 750).with_candidates(3);
        let json = section.to_json();

        let value: serde_json::Value =
            serde_json::from_str(&json).map_err(|error| error.to_string())?;
        ensure(
            value["name"].as_str() == Some("test \"quoted\" name"),
            "section JSON must properly escape quotes in name",
        )?;
        ensure(
            value["quotaTokens"].as_u64() == Some(1000),
            "section JSON quotaTokens must be 1000",
        )?;
        ensure(
            value["usedTokens"].as_u64() == Some(750),
            "section JSON usedTokens must be 750",
        )?;
        ensure(
            value["slackTokens"].as_u64() == Some(250),
            "section JSON slackTokens must be 250",
        )?;

        let pretty =
            serde_json::to_string_pretty(&value).map_err(|error| error.to_string())? + "\n";
        assert_golden("pack", "section_budget_report.json", &pretty)
    }

    #[test]
    fn steward_garbage_collection_output_matches_golden() -> TestResult {
        const WORKSPACE_ID: &str = "wsp_00000000000000000000001001";
        const MEMORY_A: &str = "mem_00000000000000000000001001";
        const MEMORY_B: &str = "mem_00000000000000000000001002";

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = tempdir.path();
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let database_path = ee_dir.join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: Some("steward-gc-golden".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        for memory_id in [MEMORY_A, MEMORY_B] {
            connection
                .insert_memory(
                    memory_id,
                    &CreateMemoryInput {
                        workspace_id: WORKSPACE_ID.to_owned(),
                        level: "procedural".to_owned(),
                        kind: "rule".to_owned(),
                        content: format!("steward golden memory {memory_id}"),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.7,
                        importance: 0.6,
                        provenance_uri: Some("test://steward-golden".to_owned()),
                        trust_class: "agent_validated".to_owned(),
                        trust_subclass: None,
                        tags: vec!["steward-golden".to_owned()],
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
        }
        let mut link = CreateMemoryLinkInput {
            src_memory_id: MEMORY_A.to_owned(),
            dst_memory_id: MEMORY_B.to_owned(),
            relation: MemoryLinkRelation::Related,
            weight: 1.0,
            confidence: 1.0,
            directed: false,
            evidence_count: 1,
            last_reinforced_at: None,
            source: MemoryLinkSource::Auto,
            created_by: Some("steward-golden-test".to_owned()),
            metadata_json: Some(r#"{"schema":"test.steward_golden.auto_link"}"#.to_owned()),
        };
        connection
            .insert_memory_link("link_00000000000000000000001001", &link)
            .map_err(|error| error.to_string())?;
        link.source = MemoryLinkSource::Agent;
        link.relation = MemoryLinkRelation::Supports;
        connection
            .insert_memory_link("link_00000000000000000000001002", &link)
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let mut runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(workspace_path.to_path_buf())
                .with_database_path(database_path.clone())
                .with_workspace_id(WORKSPACE_ID),
        );
        let result = runner.run_job_type(
            JobType::GarbageCollection,
            Some("golden steward garbage collection".to_owned()),
        );
        ensure(
            result.outcome == RunOutcome::Success,
            "garbage collection should succeed",
        )?;
        let mut details = result
            .details
            .ok_or_else(|| "garbage collection details missing".to_owned())?;
        details["databasePath"] = serde_json::json!("<workspace>/.ee/ee.db");
        let pretty =
            serde_json::to_string_pretty(&details).map_err(|error| error.to_string())? + "\n";
        assert_json_golden("steward", "manual_runner_garbage_collection", &pretty)
    }

    /// bd-1oep7: the `ee.steward.consolidation_pass.v1` details contract.
    /// Two exact duplicates yield one deduplicated pending Consolidate
    /// candidate; near-but-not-eligible controls (different wording, different
    /// kind) never enter the plan. Volatile leaves (database path, run-local
    /// candidate id, float objective) are scrubbed after being cross-checked
    /// against the persisted rows.
    #[test]
    fn steward_consolidation_pass_output_matches_golden() -> TestResult {
        const WORKSPACE_ID: &str = "wsp_00000000000000000000001101";
        const SURVIVOR: &str = "mem_00000000000000000000001101";
        const DUPLICATE: &str = "mem_00000000000000000000001102";
        const NEAR_MISS_CONTROL: &str = "mem_00000000000000000000001103";
        const KIND_CONTROL: &str = "mem_00000000000000000000001104";
        const CASE_WHITESPACE_CONTROL: &str = "mem_00000000000000000000001105";

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = tempdir.path();
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let database_path = ee_dir.join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: Some("steward-consolidation-golden".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        let seed_memory = |memory_id: &str,
                           kind: &str,
                           content: &str,
                           confidence: f32,
                           utility: f32,
                           importance: f32|
         -> TestResult {
            connection
                .insert_memory(
                    memory_id,
                    &CreateMemoryInput {
                        workspace_id: WORKSPACE_ID.to_owned(),
                        level: "semantic".to_owned(),
                        kind: kind.to_owned(),
                        content: content.to_owned(),
                        workflow_id: None,
                        confidence,
                        utility,
                        importance,
                        provenance_uri: Some("test://steward-consolidation-golden".to_owned()),
                        trust_class: "agent_validated".to_owned(),
                        trust_subclass: None,
                        tags: vec!["consolidation-golden".to_owned()],
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())
        };
        seed_memory(
            SURVIVOR,
            "fact",
            "Zephyr quill consolidation golden survivor rule.",
            0.75,
            0.5,
            0.5,
        )?;
        seed_memory(
            DUPLICATE,
            "fact",
            "Zephyr quill consolidation golden survivor rule.",
            0.5,
            0.25,
            0.25,
        )?;
        seed_memory(
            CASE_WHITESPACE_CONTROL,
            "fact",
            "  zephyr   QUILL consolidation golden survivor rule. ",
            0.5,
            0.25,
            0.25,
        )?;
        seed_memory(
            NEAR_MISS_CONTROL,
            "fact",
            "Zephyr quill consolidation golden survivor guideline.",
            0.5,
            0.25,
            0.25,
        )?;
        seed_memory(
            KIND_CONTROL,
            "decision",
            "Zephyr quill consolidation golden survivor rule.",
            0.5,
            0.25,
            0.25,
        )?;
        connection.close().map_err(|error| error.to_string())?;

        let mut runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(workspace_path.to_path_buf())
                .with_database_path(database_path.clone())
                .with_workspace_id(WORKSPACE_ID)
                .with_as_of("2026-08-01T00:00:00Z"),
        );
        let result = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("golden steward consolidation pass".to_owned()),
        );
        ensure(
            result.outcome == RunOutcome::Success,
            "consolidation pass should succeed",
        )?;
        let mut details = result
            .details
            .ok_or_else(|| "consolidation pass details missing".to_owned())?;

        // Cross-check the scrubbed leaves against the persisted row before
        // replacing them with placeholders.
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let candidates = connection
            .list_curation_candidates(WORKSPACE_ID, Some("consolidate"), Some("pending"), None)
            .map_err(|error| error.to_string())?;
        // Carry the observation, not just the expectation. This row failed on
        // the pinned lane 2026-10-31 and the message named only what it wanted,
        // so the log could not say whether consolidation produced ZERO
        // candidates (the four seeds no longer pair) or MORE than one (a
        // control was absorbed) -- opposite causes with opposite repairs, and
        // the fixture seeds exactly one eligible pair plus two deliberate
        // near-miss controls ("guideline" against "rule", and the same text at
        // a different level). Absorption eligibility was deliberately narrowed
        // after this golden was last regenerated on 2026-08-07, by fce4ebc9b
        // ("preserve distinct commands and code during absorption") and
        // 5b8d2e09a ("preserve applicability and retrieval metadata"), so
        // which direction this moved is the whole diagnosis.
        ensure(
            candidates.len() == 1,
            format!(
                "expected exactly one deduplicated pending consolidate candidate, got {}: {:?}",
                candidates.len(),
                candidates
                    .iter()
                    .map(|candidate| (
                        candidate.id.as_str(),
                        candidate.candidate_type.as_str(),
                        candidate.status.as_str(),
                        candidate.target_memory_id.as_deref(),
                        candidate.reason.as_str(),
                    ))
                    .collect::<Vec<_>>()
            ),
        )?;
        let candidate_id = candidates
            .first()
            .map(|candidate| candidate.id.clone())
            .ok_or_else(|| "candidate row missing".to_owned())?;
        ensure(
            details["candidateIds"] == serde_json::json!([candidate_id]),
            "details candidateIds must match the persisted candidate row",
        )?;
        ensure(
            candidates
                .first()
                .and_then(|candidate| candidate.source_id.as_deref())
                == Some(SURVIVOR),
            "survivor must win the consolidation preference ordering",
        )?;
        ensure(
            candidates
                .first()
                .and_then(|candidate| candidate.target_memory_id.as_deref())
                == Some(DUPLICATE),
            "duplicate must be the absorb target",
        )?;
        let objective = details["selector"]["objectiveValue"]
            .as_f64()
            .ok_or_else(|| "selector objectiveValue missing".to_owned())?;
        ensure(
            objective.is_finite() && objective > 1.0,
            "selector objective must be a finite positive score",
        )?;
        connection.close().map_err(|error| error.to_string())?;

        details["databasePath"] = serde_json::json!("<workspace>/.ee/ee.db");
        details["candidateIds"] = serde_json::json!(["<candidate>"]);
        details["selector"]["objectiveValue"] = serde_json::json!("<objective>");
        let pretty =
            serde_json::to_string_pretty(&details).map_err(|error| error.to_string())? + "\n";
        assert_json_golden("steward", "manual_runner_consolidation_pass", &pretty)
    }

    fn normalize_context_pack_json(json: &str) -> Result<String, String> {
        let mut value: serde_json::Value = serde_json::from_str(json)
            .map_err(|error| format!("pack golden output must be JSON: {error}"))?;
        let id = value
            .pointer_mut("/data/ledgerPackId")
            .ok_or_else(|| "persisting pack must return a ledger ID".to_owned())?;
        id.as_str()
            .ok_or_else(|| "ledger ID must be a string".to_owned())?
            .parse::<ee::models::PackId>()
            .map_err(|error| format!("invalid ledger ID: {error}"))?;
        *id = serde_json::json!("[PACK_ID]");
        normalize_context_pack_snapshot_identity(&mut value)?;
        if !ee::obs::normalize_pack_slo_measurements(&mut value)? {
            return Err("pack golden output missing producer SLO measurements".to_owned());
        }

        // ...and the degradation DERIVED from the same clock, which the line
        // above does not reach (bd-context-pack-golden-stale-and-load-sensitive-8ig10).
        //
        // `normalize_pack_slo_measurements` strips the SLO's own timing fields.
        // It does not touch `degraded[]`, so `pack_assembly_elapsed_over_budget`
        // was asserted by this golden while the measurement that produces it was
        // scrubbed -- the volatile channel defined one field short. The golden
        // hard-codes `degradationCount: 2`, which reads 2 on an idle worker and
        // 3 on a loaded one, so the test was load-sensitive BY CONSTRUCTION and
        // would flap independently of any staleness.
        //
        // BEFORE the string pass, deliberately: the markdown bullet for this
        // degradation is matched on its message shape, and it must be removed
        // while the text is still the renderer's output rather than a scrubbed
        // derivative of it.
        //
        // Regenerating without this would freeze "pack assembly ALWAYS exceeds
        // its elapsed budget" into the contract -- a property the source
        // explicitly says is not reproducible.
        //
        // bd-4w1up: through the shared envelope helper, which also fails when an
        // entry survives or a timing bullet is left in any string.
        let timing = ee::obs::normalize_pack_envelope_timing(&mut value)?;
        if timing.timing_entries_dropped != usize::from(timing.timing_entries_present) {
            return Err(format!(
                "pack golden output must carry at most one timing entry and drop exactly it: {timing:?}"
            ));
        }

        normalize_context_pack_json_strings(&mut value);

        if let Some(data) = value.get_mut("data") {
            if let Some(pack) = data.get_mut("pack") {
                if pack.get("elapsedMs").is_some() {
                    pack["elapsedMs"] = serde_json::json!(0.0);
                }
                if pack.get("hash").is_some() {
                    pack["hash"] = serde_json::json!("blake3:normalized-context-pack-hash");
                }
            }
        }

        serde_json::to_string_pretty(&value)
            .map(|serialized| serialized + "\n")
            .map_err(|error| error.to_string())
    }

    fn normalize_context_pack_snapshot_identity(value: &mut serde_json::Value) -> TestResult {
        fn canonical_digest(value: &str) -> bool {
            value.strip_prefix("blake3:").is_some_and(|hex| {
                hex.len() == 64
                    && hex
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
        }

        let pack = value
            .pointer_mut("/data/pack")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("pack golden must contain a pack object")?;
        let hash = pack
            .get("hash")
            .and_then(serde_json::Value::as_str)
            .ok_or("pack golden must contain a finalized hash")?
            .to_owned();
        let identity = pack
            .get_mut("snapshotIdentity")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("pack golden must contain snapshot identity")?;
        if !canonical_digest(&hash)
            || identity.get("digest").and_then(serde_json::Value::as_str) != Some(hash.as_str())
            || identity.get("version").and_then(serde_json::Value::as_u64) != Some(7)
            || identity
                .get("inputSchema")
                .and_then(serde_json::Value::as_str)
                != Some("ee.pack.hash_input.v7")
            || identity
                .get("componentDigestsAvailableLocally")
                .and_then(serde_json::Value::as_bool)
                != Some(true)
        {
            return Err("pack golden must carry a matching canonical v7 identity".to_owned());
        }
        let components = identity
            .get_mut("components")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("pack golden must contain component digests")?;
        let names = [
            "request",
            "referenceTime",
            "qualityScoring",
            "items",
            "omitted",
            "degraded",
            "coordination",
            "renderedText",
            "effectiveConfig",
            "storeScopes",
        ];
        if components.len() != names.len() {
            return Err("pack golden must contain exactly the declared v7 components".to_owned());
        }
        for (index, name) in names.into_iter().enumerate() {
            if !components
                .get(name)
                .and_then(serde_json::Value::as_str)
                .is_some_and(canonical_digest)
            {
                return Err(format!(
                    "pack golden has a missing or malformed {name} digest"
                ));
            }
            // These wire-shape goldens already normalize the pack hash and
            // footer. Normalize its opaque component values consistently, after
            // validating the real values. The independent numerical v7 vector
            // and delivered-text regressions retain exact identity coverage.
            let placeholder = format!("{:x}", index + 1).repeat(64);
            components.insert(
                name.to_owned(),
                serde_json::json!(format!("blake3:{placeholder}")),
            );
        }
        identity.insert(
            "digest".to_owned(),
            serde_json::json!("blake3:normalized-context-pack-hash"),
        );
        Ok(())
    }

    fn normalize_context_pack_json_strings(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(text) => {
                *text = normalize_context_pack_text(text);
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    normalize_context_pack_json_strings(item);
                }
            }
            serde_json::Value::Object(fields) => {
                for item in fields.values_mut() {
                    normalize_context_pack_json_strings(item);
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    fn normalize_context_pack_text(text: &str) -> String {
        // The markdown twin of the timing scrub in normalize_context_pack_json.
        // That one reached the JSON golden and the markdown embedded in it, but
        // not this path, so context_pack.md.golden still read "3 degraded
        // signals" plus a millisecond bullet on a loaded worker and 2 without it
        // on an idle one (bd-context-pack-golden-stale-and-load-sensitive-8ig10).
        // First, while the text is still the renderer's output.
        let (timing_scrubbed, _dropped) = ee::obs::normalize_pack_timing_markdown(text);
        let mut normalized = normalize_context_pack_artifact_paths(&timing_scrubbed);
        normalized = normalize_context_pack_hash_comments(&normalized);
        normalized = normalize_context_pack_workspace_ids(&normalized);
        normalized
    }

    fn normalize_context_pack_workspace_ids(text: &str) -> String {
        const PREFIX: &str = "wsp_";
        const ULID_LEN: usize = 26;

        let mut normalized = String::with_capacity(text.len());
        let mut remaining = text;
        while let Some(offset) = remaining.find(PREFIX) {
            normalized.push_str(&remaining[..offset]);
            let candidate_start = offset + PREFIX.len();
            let candidate_end = candidate_start + ULID_LEN;
            let Some(candidate) = remaining.get(candidate_start..candidate_end) else {
                normalized.push_str(&remaining[offset..]);
                return normalized;
            };
            if candidate
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            {
                normalized.push_str("<ee-golden-pack-workspace-id>");
                remaining = &remaining[candidate_end..];
            } else {
                normalized.push_str(PREFIX);
                remaining = &remaining[candidate_start..];
            }
        }
        normalized.push_str(remaining);
        normalized
    }

    fn normalize_context_pack_artifact_paths(text: &str) -> String {
        let marker = format!("{}/target/ee-golden-artifacts/", env!("CARGO_MANIFEST_DIR"));
        let mut normalized = text.to_owned();
        while let Some(start) = normalized.find(&marker) {
            let suffix_start = start + marker.len();
            let Some(workspace_offset) = normalized[suffix_start..].find("/workspace") else {
                break;
            };
            let end = suffix_start + workspace_offset + "/workspace".len();
            normalized.replace_range(start..end, "<ee-golden-workspace>");
        }
        normalized
    }

    fn normalize_context_pack_hash_comments(text: &str) -> String {
        let mut normalized = text.to_owned();
        let marker = "<!-- pack.hash: blake3:";
        while let Some(start) = normalized.find(marker) {
            let Some(end_offset) = normalized[start..].find("-->") else {
                break;
            };
            let end = start + end_offset + "-->".len();
            normalized.replace_range(
                start..end,
                "<!-- pack.hash: normalized-context-pack-hash -->",
            );
        }
        normalized
    }

    fn normalize_why_json_for_golden(json: &str) -> Result<String, String> {
        const AUDIT_CHAIN_HASH: &str =
            "blake3:0000000000000000000000000000000000000000000000000000000000000001";
        const ATTESTATION_BUNDLE_HASH: &str =
            "blake3:0000000000000000000000000000000000000000000000000000000000000002";

        let mut value: serde_json::Value =
            serde_json::from_str(json).map_err(|error| error.to_string())?;
        // bd-9si0r. The version is scrubbed, but ledgerHash below is NOT: it is a
        // content hash over the selection ledger core, which carries
        // schema_version and generation = latest_schema_version()
        // (src/db/mod.rs, the pack selection ledger builder). A migration
        // therefore changes it for a real reason, and the migration must
        // re-emit this golden.
        scrub_live_package_version(&mut value, env!("CARGO_PKG_VERSION"))?;
        let audit_chain_hashes = value
            .pointer("/data/attestationBundle/evidenceManifest/chainHashes")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>();

        normalize_why_audit_chain_hashes(&mut value, &audit_chain_hashes, AUDIT_CHAIN_HASH);
        if let Some(bundle_hash) = value.pointer_mut("/data/attestationBundle/bundleHash") {
            *bundle_hash = serde_json::Value::String(ATTESTATION_BUNDLE_HASH.to_owned());
        }
        if let Some(hashes) = value
            .pointer_mut("/data/attestationBundle/hashManifest/hashes")
            .and_then(serde_json::Value::as_array_mut)
        {
            hashes.sort_by(|left, right| left.as_str().cmp(&right.as_str()));
        }

        serde_json::to_string_pretty(&value)
            .map(|normalized| normalized + "\n")
            .map_err(|error| error.to_string())
    }

    fn normalize_why_audit_chain_hashes(
        value: &mut serde_json::Value,
        audit_chain_hashes: &[String],
        replacement: &str,
    ) {
        match value {
            serde_json::Value::String(text) => {
                if audit_chain_hashes.iter().any(|hash| hash == text) {
                    *text = replacement.to_owned();
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    normalize_why_audit_chain_hashes(item, audit_chain_hashes, replacement);
                }
            }
            serde_json::Value::Object(fields) => {
                for item in fields.values_mut() {
                    normalize_why_audit_chain_hashes(item, audit_chain_hashes, replacement);
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            }
        }
    }

    #[test]
    fn agent_why_json_explains_pack_selected_memory() -> TestResult {
        let artifact_dir = unique_artifact_dir("why-json")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;
        seed_verified_pack_selection(&database)?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--json")
            .arg("--workspace")
            .arg(&workspace)
            .arg("why")
            .arg("mem_00000000000000000000000001")
            .arg("--database")
            .arg(&database)
            .output()
            .map_err(|error| format!("failed to run ee why --json: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("why stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("why stderr was not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!("why --json should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("why --json stderr must be empty, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("why stdout must start with JSON data, got: {stdout:?}"),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("why stdout must end with a newline, got: {stdout:?}"),
        )?;

        let value: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "why schema",
        )?;
        ensure_equal(&value["success"], &serde_json::json!(true), "why success")?;
        ensure_equal(
            &value["data"]["command"],
            &serde_json::json!("why"),
            "why command",
        )?;
        ensure_equal(
            &value["data"]["found"],
            &serde_json::json!(true),
            "why found",
        )?;
        ensure_equal(
            &value["data"]["selection"]["latestPackSelection"]["packId"],
            &serde_json::json!("pack_00000000000000000000000001"),
            "why latest pack id",
        )?;
        ensure_equal(
            &value["data"]["selection"]["latestPackSelection"]["rank"],
            &serde_json::json!(1),
            "why latest pack rank",
        )?;

        let normalized = normalize_why_json_for_golden(&stdout)?;
        assert_golden("agent", "why_selected.json", &normalized)
    }

    #[test]
    fn agent_outcome_json_records_feedback_and_audit() -> TestResult {
        let artifact_dir = unique_artifact_dir("outcome-json")?;
        let workspace = artifact_dir.join("workspace");
        let database = workspace.join(".ee").join("ee.db");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;

        seed_search_workspace(&workspace, &database)?;

        let output = Command::new(env!("CARGO_BIN_EXE_ee"))
            .env(
                "XDG_DATA_HOME",
                workspace.join(".ee").join("empty-user-data"),
            )
            .arg("--json")
            .arg("--workspace")
            .arg(&workspace)
            .arg("outcome")
            .arg("mem_00000000000000000000000001")
            .arg("--database")
            .arg(&database)
            .arg("--signal")
            .arg("helpful")
            .arg("--source-type")
            .arg("human_explicit")
            .arg("--source-id")
            .arg("golden-run")
            .arg("--reason")
            .arg("The memory prevented a release workflow mistake.")
            .arg("--evidence-json")
            .arg(r#"{"outcome":"success","redacted":true}"#)
            .arg("--event-id")
            .arg("fb_31234567890123456789012345")
            .arg("--actor")
            .arg("golden-test")
            .output()
            .map_err(|error| format!("failed to run ee outcome --json: {error}"))?;

        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("outcome stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("outcome stderr was not UTF-8: {error}"))?;

        ensure(
            output.status.success(),
            format!("outcome --json should succeed; stderr: {stderr}"),
        )?;
        ensure(
            stderr.is_empty(),
            format!("outcome --json stderr must be empty, got: {stderr:?}"),
        )?;
        ensure(
            stdout.starts_with('{'),
            format!("outcome stdout must start with JSON data, got: {stdout:?}"),
        )?;
        ensure(
            stdout.ends_with('\n'),
            format!("outcome stdout must end with a newline, got: {stdout:?}"),
        )?;
        ensure(
            !stdout.contains(r#""redacted""#),
            "outcome output must not echo evidence JSON keys",
        )?;

        let value: serde_json::Value =
            serde_json::from_str(&stdout).map_err(|error| error.to_string())?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.response.v2"),
            "outcome schema",
        )?;
        ensure_equal(
            &value["success"],
            &serde_json::json!(true),
            "outcome success",
        )?;
        ensure_equal(
            &value["data"]["command"],
            &serde_json::json!("outcome"),
            "outcome command",
        )?;
        ensure_equal(
            &value["data"]["status"],
            &serde_json::json!("recorded"),
            "outcome status",
        )?;
        ensure_equal(
            &value["degraded"],
            &value["data"]["degraded"],
            "outcome top-level degraded mirrors data",
        )?;
        ensure_equal(
            &value["data"]["event"]["id"],
            &serde_json::json!("fb_31234567890123456789012345"),
            "outcome event id",
        )?;
        ensure_equal(
            &value["data"]["event"]["evidenceJsonPresent"],
            &serde_json::json!(true),
            "outcome evidence presence",
        )?;
        ensure_equal(
            &value["data"]["feedback"]["totalCount"],
            &serde_json::json!(1),
            "outcome feedback count",
        )?;

        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let event = connection
            .get_feedback_event("fb_31234567890123456789012345")
            .map_err(|error| error.to_string())?;
        ensure(event.is_some(), "feedback event must be durable")?;
        let audit = connection
            .list_audit_by_target("memory", "mem_00000000000000000000000001", None)
            .map_err(|error| error.to_string())?;
        // One helpful outcome writes exactly two memory-target audit rows:
        // the feedback record plus the ADR 0032 Bayes posterior update —
        // every memory carries a Jeffreys prior (V041), so a helpful signal
        // always moves the posterior and must be audited (no silent
        // memory mutation). A trust-class transition row would be a third
        // entry; human_explicit memories must not transition here.
        ensure_equal(&audit.len(), &2_usize, "outcome audit row count")?;
        let mut actions: Vec<&str> = audit.iter().map(|row| row.action.as_str()).collect();
        actions.sort_unstable();
        ensure_equal(
            &actions,
            &vec![
                ee::db::audit_actions::FEEDBACK_RECORD,
                ee::db::audit_actions::OUTCOME_BAYES_UPDATE,
            ],
            "outcome audit actions",
        )?;

        let normalized = normalize_outcome_json(&stdout);
        assert_golden("agent", "outcome_recorded.json", &normalized)
    }

    #[test]
    fn agent_feedback_hardening_binary_flow_protects_and_reviews_quarantine() -> TestResult {
        let artifact_dir = unique_artifact_dir("feedback-hardening")?;
        let workspace = artifact_dir.join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;
        let workspace_arg = workspace.to_string_lossy().into_owned();
        let database = workspace.join(".ee").join("ee.db");
        let database_arg = database.to_string_lossy().into_owned();

        run_json_stdout(&["--json", "--workspace", &workspace_arg, "init"], true)?;

        let remember = run_json_stdout_offline(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "remember",
                "Run cargo fmt --check before release.",
                "--level",
                "procedural",
                "--kind",
                "rule",
                "--source",
                "file://AGENTS.md#L164-173",
                "--confidence",
                "0.92",
            ],
            true,
        )?;
        let memory_id = remember["data"]["memory_id"]
            .as_str()
            .ok_or_else(|| "remember response missing memory_id".to_string())?
            .to_owned();

        let rule_add = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "rule",
                "add",
                "Require distinct harmful sources before rule inversion.",
                "--database",
                &database_arg,
                "--source-memory",
                &memory_id,
                "--maturity",
                "candidate",
                "--actor",
                "golden-test",
            ],
            true,
        )?;
        let rule_id = rule_add["data"]["ruleId"]
            .as_str()
            .ok_or_else(|| "rule add response missing ruleId".to_string())?
            .to_owned();

        let protected = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "rule",
                "protect",
                &rule_id,
                "--database",
                &database_arg,
                "--actor",
                "golden-test",
            ],
            true,
        )?;
        ensure_equal(
            &protected["data"]["status"],
            &serde_json::json!("updated"),
            "rule protect status",
        )?;
        ensure_equal(
            &protected["data"]["protected"],
            &serde_json::json!(true),
            "rule protect marker",
        )?;
        ensure_equal(
            &protected["data"]["previousProtected"],
            &serde_json::json!(false),
            "rule protect previous marker",
        )?;
        ensure(
            protected["data"]["auditId"].is_string(),
            "rule protect audit id must be present",
        )?;

        let first_harmful = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "outcome",
                &memory_id,
                "--database",
                &database_arg,
                "--signal",
                "harmful",
                "--source-type",
                "outcome_observed",
                "--source-id",
                "golden-source",
                "--reason",
                "First harmful signal stays live.",
                "--event-id",
                "fb_41234567890123456789012345",
                "--actor",
                "golden-test",
                "--harmful-per-source-per-hour",
                "1",
            ],
            true,
        )?;
        ensure_equal(
            &first_harmful["data"]["status"],
            &serde_json::json!("recorded"),
            "first harmful status",
        )?;

        let quarantined = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "outcome",
                &memory_id,
                "--database",
                &database_arg,
                "--signal",
                "harmful",
                "--source-type",
                "outcome_observed",
                "--source-id",
                "golden-source",
                "--reason",
                "Second harmful signal must be quarantined.",
                "--evidence-json",
                r#"{"fixture":"feedback-hardening"}"#,
                "--event-id",
                "fb_51234567890123456789012345",
                "--actor",
                "golden-test",
                "--harmful-per-source-per-hour",
                "1",
            ],
            true,
        )?;
        ensure_equal(
            &quarantined["data"]["status"],
            &serde_json::json!("feedback_quarantined"),
            "second harmful status",
        )?;
        ensure_equal(
            &quarantined["data"]["feedback"]["totalCount"],
            &serde_json::json!(1),
            "quarantined event must not affect live feedback count",
        )?;
        ensure_equal(
            &quarantined["degraded"],
            &quarantined["data"]["degraded"],
            "quarantine top-level degraded mirrors data",
        )?;
        ensure_equal(
            &quarantined["degraded"][0]["code"],
            &serde_json::json!("harmful_burst_quarantine"),
            "quarantine degraded code",
        )?;
        let quarantine_id = quarantined["data"]["quarantine"]["id"]
            .as_str()
            .ok_or_else(|| "quarantined response missing quarantine id".to_string())?
            .to_owned();
        ensure(
            quarantine_id.starts_with("fq_"),
            "quarantine id must use feedback quarantine prefix",
        )?;

        let pending = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "outcome",
                "quarantine",
                "list",
                "--database",
                &database_arg,
            ],
            true,
        )?;
        ensure_equal(
            &pending["data"]["queueDepth"],
            &serde_json::json!(1),
            "pending quarantine depth",
        )?;
        ensure_equal(
            &pending["data"]["records"][0]["id"],
            &serde_json::json!(quarantine_id),
            "pending quarantine id",
        )?;
        ensure(
            pending["data"]["records"][0]["rawEventHash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("blake3:")),
            "pending quarantine raw event hash",
        )?;

        let released = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "outcome",
                "quarantine",
                "release",
                &quarantine_id,
                "--database",
                &database_arg,
                "--actor",
                "golden-test",
            ],
            true,
        )?;
        ensure_equal(
            &released["data"]["status"],
            &serde_json::json!("released"),
            "quarantine release status",
        )?;
        ensure_equal(
            &released["data"]["feedbackEventId"],
            &serde_json::json!("fb_51234567890123456789012345"),
            "released feedback event id",
        )?;
        ensure(
            released["data"]["auditId"].is_string(),
            "quarantine release audit id must be present",
        )?;

        let connection = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
        let feedback = connection
            .list_feedback_events_for_target("memory", &memory_id)
            .map_err(|error| error.to_string())?;
        ensure_equal(&feedback.len(), &2_usize, "released feedback count")?;
        let released_rows = connection
            .list_feedback_quarantine(
                pending["data"]["workspaceId"]
                    .as_str()
                    .ok_or_else(|| "pending list missing workspaceId".to_string())?,
                Some("released"),
            )
            .map_err(|error| error.to_string())?;
        ensure_equal(
            &released_rows.len(),
            &1_usize,
            "released quarantine row count",
        )
    }

    #[test]
    fn agent_situation_adopt_json_matches_golden() -> TestResult {
        let artifact_dir = unique_artifact_dir("situation-adopt-json")?;
        let workspace = artifact_dir.join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;
        let workspace_arg = workspace.to_string_lossy().into_owned();
        run_json_stdout(&["--json", "--workspace", &workspace_arg, "init"], true)?;

        let adopt_args = [
            "--json",
            "--workspace",
            &workspace_arg,
            "situation",
            "adopt",
            "fix the failing release workflow gate",
            "--adopted-by",
            "golden-agent",
            "--reason",
            "golden conformance",
            "--evidence-id",
            "cass-session://incident-release#L1-L3",
            "--as-of",
            "2026-06-11T00:00:00Z",
        ];
        let output = run_ee(&adopt_args)?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("adopt stdout was not UTF-8: {error}"))?;
        ensure(output.status.success(), "situation adopt should succeed")?;

        // Repeated adoption must keep the byte-identical envelope except
        // for posture, proving response-envelope stability under the
        // idempotent path.
        let repeat = run_ee(&adopt_args)?;
        let repeat_stdout = String::from_utf8(repeat.stdout)
            .map_err(|error| format!("repeat adopt stdout was not UTF-8: {error}"))?;
        ensure(
            repeat_stdout.replace("already_exists", "adopted") == stdout,
            "repeat adoption must differ from first adoption only by posture",
        )?;

        let normalized = normalize_situation_adopt_json(&stdout);
        assert_golden("situation", "adopt_recorded.json", &normalized)
    }

    #[test]
    fn agent_situation_adopt_without_init_reports_storage_error() -> TestResult {
        let artifact_dir = unique_artifact_dir("situation-adopt-no-init")?;
        let workspace = artifact_dir.join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;
        let workspace_arg = workspace.to_string_lossy().into_owned();

        let output = run_ee(&[
            "--json",
            "--workspace",
            &workspace_arg,
            "situation",
            "adopt",
            "fix the failing release workflow gate",
        ])?;
        ensure(
            !output.status.success(),
            "adopt without init must not succeed",
        )?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("error stdout was not UTF-8: {error}"))?;
        let value: serde_json::Value = serde_json::from_str(&stdout)
            .map_err(|error| format!("error envelope must be JSON: {error}"))?;
        ensure_equal(
            &value["schema"],
            &serde_json::json!("ee.error.v2"),
            "adopt storage error schema",
        )?;
        ensure(
            value["error"]["repair"]
                .as_str()
                .is_some_and(|repair| repair.contains("ee init")),
            "storage error must point at ee init as the repair",
        )
    }

    fn adopt_golden_workspace(prefix: &str) -> Result<(PathBuf, String, String), String> {
        let artifact_dir = unique_artifact_dir(prefix)?;
        let workspace = artifact_dir.join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| {
            format!(
                "failed to create workspace {}: {error}",
                workspace.display()
            )
        })?;
        let workspace_arg = workspace.to_string_lossy().into_owned();
        run_json_stdout(&["--json", "--workspace", &workspace_arg, "init"], true)?;
        let adopted = run_json_stdout(
            &[
                "--json",
                "--workspace",
                &workspace_arg,
                "situation",
                "adopt",
                "fix the failing release workflow gate",
                "--adopted-by",
                "golden-agent",
                "--reason",
                "golden conformance",
                "--evidence-id",
                "cass-session://incident-release#L1-L3",
                "--as-of",
                "2026-06-11T00:00:00Z",
            ],
            true,
        )?;
        let situation_id = adopted["data"]["situationId"]
            .as_str()
            .ok_or("adopt must report a situation id")?
            .to_owned();
        Ok((workspace, workspace_arg, situation_id))
    }

    #[test]
    fn agent_situation_show_json_matches_golden() -> TestResult {
        let (_workspace, workspace_arg, situation_id) =
            adopt_golden_workspace("situation-show-json")?;
        let output = run_ee(&[
            "--json",
            "--workspace",
            &workspace_arg,
            "situation",
            "show",
            &situation_id,
        ])?;
        ensure(output.status.success(), "situation show should succeed")?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("show stdout was not UTF-8: {error}"))?;
        let normalized = normalize_situation_read_json(&stdout);
        assert_golden("situation", "show_recorded.json", &normalized)
    }

    #[test]
    fn agent_situation_explain_json_matches_golden() -> TestResult {
        let (_workspace, workspace_arg, situation_id) =
            adopt_golden_workspace("situation-explain-json")?;
        let output = run_ee(&[
            "--json",
            "--workspace",
            &workspace_arg,
            "situation",
            "explain",
            &situation_id,
        ])?;
        ensure(output.status.success(), "situation explain should succeed")?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("explain stdout was not UTF-8: {error}"))?;
        let normalized = normalize_situation_read_json(&stdout);
        assert_golden("situation", "explain_recorded.json", &normalized)
    }

    fn normalize_situation_read_json(json: &str) -> String {
        let mut value: serde_json::Value = match serde_json::from_str(json) {
            Ok(parsed) => parsed,
            Err(_) => return json.to_string(),
        };

        if let Some(data) = value.get_mut("data") {
            // The situation id derives from the temp workspace path via
            // the adoption fingerprint; everything else is deterministic
            // through the fixed task text and --as-of timestamp.
            if let Some(id) = data.get_mut("situationId") {
                *id = serde_json::json!("sit_DYNAMIC");
            }
        }

        serde_json::to_string_pretty(&value).unwrap_or_else(|_| json.to_string()) + "\n"
    }

    fn normalize_situation_adopt_json(json: &str) -> String {
        let mut value: serde_json::Value = match serde_json::from_str(json) {
            Ok(parsed) => parsed,
            Err(_) => return json.to_string(),
        };

        if let Some(data) = value.get_mut("data") {
            // The workspace scope and the fingerprint-derived situation id
            // both depend on the temp workspace path; the build version
            // tracks Cargo.toml. Everything else is deterministic via
            // --as-of and the fixed task text.
            if let Some(scope) = data.get_mut("workspaceScope") {
                *scope = serde_json::json!("<scrubbed:workspaceScope>");
            }
            if let Some(id) = data.get_mut("situationId") {
                *id = serde_json::json!("sit_DYNAMIC");
            }
            if let Some(build) = data.get_mut("buildVersion") {
                *build = serde_json::json!("<scrubbed:eeVersion>");
            }
        }

        serde_json::to_string_pretty(&value).unwrap_or_else(|_| json.to_string()) + "\n"
    }

    fn normalize_outcome_json(json: &str) -> String {
        let mut value: serde_json::Value = match serde_json::from_str(json) {
            Ok(v) => v,
            Err(_) => return json.to_string(),
        };

        if let Some(audit_id) = value
            .get_mut("data")
            .and_then(|data| data.get_mut("event"))
            .and_then(|event| event.get_mut("auditId"))
        {
            *audit_id = serde_json::json!("audit_DYNAMIC");
        }

        if let Some(job_id) = value
            .get_mut("data")
            .and_then(|data| data.get_mut("indexRepair"))
            .and_then(|repair| repair.get_mut("jobId"))
        {
            *job_id = serde_json::json!("sidx_DYNAMIC");
        }

        // Scrub the binary version so Cargo.toml bumps cannot re-break
        // this golden (same convention as scrub_status_volatile_fields).
        if let Some(version) = value
            .get_mut("data")
            .and_then(|data| data.get_mut("version"))
        {
            *version = serde_json::json!("<scrubbed:eeVersion>");
        }

        serde_json::to_string_pretty(&value).unwrap_or_else(|_| json.to_string()) + "\n"
    }

    #[test]
    fn agent_context_unavailable_json_matches_golden() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        fs::create_dir_all(tempdir.path().join(".git"))
            .map_err(|error| format!("create isolated git marker: {error}"))?;
        let registry_path = tempdir.path().join("registry-must-stay-absent.db");
        let raw_workspace = "never-created/../missing-ee-workspace";
        let args = [
            "--json",
            "--workspace",
            raw_workspace,
            "pack",
            "prepare-release",
        ];
        let output =
            run_ee_with_isolated_workspace_discovery(&args, tempdir.path(), &registry_path)?;
        let stdout = String::from_utf8(output.stdout)
            .map_err(|error| format!("isolated pack stdout was not UTF-8: {error}"))?;
        let stderr = String::from_utf8(output.stderr)
            .map_err(|error| format!("isolated pack stderr was not UTF-8: {error}"))?;
        ensure(
            output.status.code() == Some(10),
            format!(
                "isolated workspace miss must exit 10, got {:?}: {stderr}",
                output.status.code()
            ),
        )?;
        ensure(
            stderr.is_empty(),
            "isolated JSON miss must keep stderr empty",
        )?;

        let mut value: serde_json::Value = serde_json::from_str(&stdout)
            .map_err(|error| format!("isolated workspace miss was not JSON: {error}"))?;
        let isolated_root = tempdir
            .path()
            .canonicalize()
            .map_err(|error| format!("canonicalize isolated golden root: {error}"))?;
        let expected_workspace = isolated_root.join("missing-ee-workspace");
        let expected_store = expected_workspace.join(".ee").join("ee.db");
        ensure(
            value.pointer("/error/code") == Some(&serde_json::json!("workspace_store_missing"))
                && value.pointer("/error/details/addressedWorkspacePath")
                    == Some(&serde_json::json!(expected_workspace))
                && value.pointer("/error/details/addressedStorePath")
                    == Some(&serde_json::json!(expected_store))
                && value.pointer("/error/details/storeDiscovery/outcome")
                    == Some(&serde_json::json!("complete"))
                && value
                    .pointer("/error/details/storeDiscovery/nearbyStores")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty),
            format!("isolated workspace miss contract drifted: {value}"),
        )?;
        let recovery = value
            .pointer("/error/details/recovery")
            .and_then(serde_json::Value::as_array)
            .ok_or("isolated workspace miss must include recovery actions")?;
        // No env action since 260227264: workspace commands never read EE_DATABASE_PATH
        // (bd-env-store-override-advertised-not-read-p6iqy). With no populated store nearby
        // to retarget to, re-checking the address comes first and init second.
        ensure(
            recovery.len() == 2
                && recovery[0]["kind"] == serde_json::json!("flag")
                && recovery[1]["kind"] == serde_json::json!("seed")
                && recovery[1]["command"]
                    == serde_json::json!(format!(
                        "ee init --workspace {}",
                        expected_workspace.display()
                    )),
            format!("isolated workspace miss recovery ordering drifted: {recovery:?}"),
        )?;
        ensure(
            !expected_workspace.exists() && !registry_path.exists(),
            "real-binary golden must not create the addressed workspace or registry",
        )?;

        scrub_string_leaves(
            &mut value,
            &[(
                isolated_root.to_string_lossy().into_owned(),
                "<isolatedRoot>",
            )],
        );
        let normalized = serde_json::to_string_pretty(&value)
            .map_err(|error| format!("serialize normalized workspace miss: {error}"))?
            + "\n";
        assert_golden("agent", "context_unavailable.json", &normalized)
    }

    #[test]
    fn agent_api_version_unavailable_json_matches_golden() -> TestResult {
        assert_agent_stdout_golden(
            &["--json", "api-version"],
            "api_version_unavailable.json",
            false,
        )
    }

    // =========================================================================
    // Degradation Matrix Contract Tests (EE-311)
    // =========================================================================

    fn degradation_matrix_json() -> Result<String, String> {
        use ee::models::degradation::ALL_DEGRADATION_CODES;

        let codes: Vec<serde_json::Value> = ALL_DEGRADATION_CODES
            .iter()
            .map(|code| {
                serde_json::json!({
                    "id": code.id,
                    "subsystem": code.subsystem.as_str(),
                    "severity": code.severity.as_str(),
                    "description": code.description,
                    "behavior_change": code.behavior_change,
                    "auto_recoverable": code.auto_recoverable,
                    "repair": code.repair,
                })
            })
            .collect();

        let matrix = serde_json::json!({
            "schema": "ee.degradation_matrix.v1",
            "count": codes.len(),
            "codes": codes,
        });

        let mut json = serde_json::to_string_pretty(&matrix)
            .map_err(|error| format!("degradation matrix JSON serialization failed: {error}"))?;
        json.push('\n');
        Ok(json)
    }

    #[test]
    fn degradation_matrix_matches_golden() -> TestResult {
        let json = degradation_matrix_json()?;
        assert_golden("degradation", "matrix.json", &json)
    }

    #[test]
    fn degradation_matrix_all_codes_have_required_fields() -> TestResult {
        use ee::models::degradation::{ALL_DEGRADATION_CODES, DegradationSeverity};

        for code in ALL_DEGRADATION_CODES {
            ensure(!code.id.is_empty(), format!("code {:?} has empty id", code))?;
            ensure(
                code.id.starts_with('D'),
                format!("code {} id must start with 'D'", code.id),
            )?;
            ensure(
                !code.description.is_empty(),
                format!("code {} has empty description", code.id),
            )?;
            ensure(
                !code.behavior_change.is_empty(),
                format!("code {} has empty behavior_change", code.id),
            )?;
            ensure(
                DegradationSeverity::parse(code.severity.as_str()) == Some(code.severity),
                format!(
                    "code {} has noncanonical severity {}",
                    code.id,
                    code.severity.as_str()
                ),
            )?;
            ensure(
                code.severity.as_str() != "advisory",
                format!("code {} still uses retired advisory severity", code.id),
            )?;
        }
        Ok(())
    }

    #[test]
    fn degradation_matrix_ids_are_unique() -> TestResult {
        use ee::models::degradation::ALL_DEGRADATION_CODES;
        use std::collections::HashSet;

        let mut seen = HashSet::new();
        for code in ALL_DEGRADATION_CODES {
            ensure(
                seen.insert(code.id),
                format!("duplicate degradation code id: {}", code.id),
            )?;
        }
        Ok(())
    }

    #[test]
    fn degradation_matrix_ids_are_sorted_by_number() -> TestResult {
        use ee::models::degradation::ALL_DEGRADATION_CODES;

        let numbers: Vec<u16> = ALL_DEGRADATION_CODES.iter().map(|c| c.number()).collect();
        for window in numbers.windows(2) {
            ensure(
                window[0] <= window[1],
                format!(
                    "degradation codes out of order: D{:03} > D{:03}",
                    window[0], window[1]
                ),
            )?;
        }
        Ok(())
    }

    #[test]
    fn degradation_matrix_honesty_checks_pass() -> TestResult {
        use ee::core::degraded_honesty::validate_all_codes;

        let report = validate_all_codes();
        if report.passed {
            Ok(())
        } else {
            let failures: Vec<String> = report
                .checks
                .iter()
                .filter(|c| !c.passed)
                .map(|c| {
                    format!(
                        "{}: {} (code: {:?})",
                        c.check_name,
                        c.issue.as_deref().unwrap_or("no details"),
                        c.code_id
                    )
                })
                .collect();
            Err(format!(
                "Honesty check failed with {} issues:\n{}",
                report.issue_count,
                failures.join("\n")
            ))
        }
    }

    #[test]
    fn degradation_matrix_repair_commands_are_valid() -> TestResult {
        use ee::core::degraded_honesty::validate_repair_command;
        use ee::models::degradation::ALL_DEGRADATION_CODES;

        for code in ALL_DEGRADATION_CODES {
            if let Some(repair) = code.repair {
                let result = validate_repair_command(repair);
                ensure(
                    result.passed,
                    format!(
                        "code {} has invalid repair command '{}': {}",
                        code.id,
                        repair,
                        result.issue.unwrap_or_default()
                    ),
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn degradation_matrix_subsystem_coverage() -> TestResult {
        use ee::models::degradation::{ALL_DEGRADATION_CODES, DegradedSubsystem};
        use std::collections::HashSet;

        let expected_subsystems = [
            DegradedSubsystem::Search,
            DegradedSubsystem::Storage,
            DegradedSubsystem::Cass,
            DegradedSubsystem::Graph,
            DegradedSubsystem::Pack,
            DegradedSubsystem::Curate,
            DegradedSubsystem::Policy,
            DegradedSubsystem::Network,
            DegradedSubsystem::Science,
        ];

        let covered: HashSet<&str> = ALL_DEGRADATION_CODES
            .iter()
            .map(|c| c.subsystem.as_str())
            .collect();

        for subsystem in &expected_subsystems {
            ensure(
                covered.contains(subsystem.as_str()),
                format!("subsystem {} has no degradation codes", subsystem.as_str()),
            )?;
        }
        Ok(())
    }
}
