use serde_json::Value;
use toml_edit::{DocumentMut, Item};

type TestResult<T = ()> = Result<T, String>;

const CONTEXT_BENCH: &str = include_str!("../benches/context.rs");
const BENCH_SCRIPT: &str = include_str!("../scripts/bench.sh");
const E2E_SCRIPT: &str = include_str!("../scripts/e2e_overhaul/pack_cache_l2.sh");
const ZSTD_DICTIONARY_E2E_SCRIPT: &str =
    include_str!("../scripts/e2e_overhaul/zstd_pack_dictionary.sh");
const L2_CORRUPTION_FIXTURE: &str =
    include_str!("fixtures/failure_modes/l2_pack_cache_corruption.json");
const L2_UNAVAILABLE_FIXTURE: &str =
    include_str!("fixtures/failure_modes/l2_pack_cache_unavailable.json");
const BUDGETS_TOML: &str = include_str!("../benches/budgets.toml");
const PERF_BASELINE: &str = include_str!("../benches/baselines/perf_v0_2.json");

fn budgets_manifest() -> TestResult<DocumentMut> {
    BUDGETS_TOML
        .parse::<DocumentMut>()
        .map_err(|error| format!("invalid benches/budgets.toml: {error}"))
}

fn toml_f64(value: &Item, key: &str) -> TestResult<f64> {
    let field = value
        .get(key)
        .and_then(Item::as_value)
        .ok_or_else(|| format!("missing TOML scalar `{key}`"))?;
    field
        .as_float()
        .or_else(|| field.as_integer().map(|integer| integer as f64))
        .ok_or_else(|| format!("TOML scalar `{key}` must be numeric"))
}

fn canonical_pack_failure_fixture_setup(source: &str, label: &str) -> TestResult<String> {
    let fixture: Value =
        serde_json::from_str(source).map_err(|error| format!("invalid {label} JSON: {error}"))?;
    let surfaces = fixture
        .get("surfaces")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{label} must declare surfaces"))?;
    if surfaces.len() != 1 || surfaces[0].as_str() != Some("pack") {
        return Err(format!(
            "{label} must target only canonical pack, got {surfaces:?}"
        ));
    }

    let trigger = fixture
        .get("trigger")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{label} must declare trigger"))?;
    let invocation = trigger
        .get("invocation")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{label} trigger must declare invocation"))?;
    if invocation
        != "ee pack 'prepare release' --workspace . --as-of \"$PACK_AS_OF\" --source-mode lexical_only --candidate-pool 24 --read-only --json"
    {
        return Err(format!(
            "{label} must read the pinned lexical pack, got {invocation:?}"
        ));
    }

    trigger
        .get("setup_commands")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{label} trigger must declare setup_commands"))?
        .iter()
        .map(|command| {
            command
                .as_str()
                .ok_or_else(|| format!("{label} setup commands must be strings"))
        })
        .collect::<TestResult<Vec<_>>>()
        .map(|commands| commands.join("\n"))
}

#[test]
fn l2_warm_context_cache_benchmark_is_registered() -> TestResult {
    for expected in [
        "L2_WARM_BENCH_GROUP: &str = \"ee_context_pack_l2_warm\"",
        "L2_WARM_BENCH_OPERATION: &str = \"ee_context_pack_l2_warm\"",
        "L2_CONCURRENT_IDENTICAL_REQUESTS: usize = 4",
        "L2_EXPECTED_FRESH_ASSEMBLIES: usize = 1",
        "L2_EXPECTED_WARM_HITS: usize =",
        "PackL2Cache",
        "seed_l2_warm_cache",
        "bench_context_l2_warm_cache",
        "criterion_group!",
    ] {
        if !CONTEXT_BENCH.contains(expected) {
            return Err(format!("benches/context.rs missing `{expected}`"));
        }
    }

    for expected in [
        "run_context_l2_warm_bench()",
        "cargo bench --locked --bench \"$bench\" -- ee_context_pack_l2_warm",
        "append_measured_ms \"$key\"",
    ] {
        if !BENCH_SCRIPT.contains(expected) {
            return Err(format!("scripts/bench.sh missing `{expected}`"));
        }
    }

    // Check the call site. A function definition alone leaves the bench idle.
    let lines: Vec<_> = BENCH_SCRIPT.lines().map(str::trim).collect();
    let call = "run_context_l2_warm_bench";
    if lines.iter().filter(|&&line| line == call).count() != 1
        || !lines
            .windows(3)
            .any(|window| window == ["case \"$PROFILE\" in", "nightly|stress)", call])
    {
        return Err("warm L2 benchmark must run only for nightly and stress".to_owned());
    }

    Ok(())
}

#[test]
fn zstd_pack_dictionary_benchmark_is_registered() -> TestResult {
    for expected in [
        "ZSTD_PACK_DICTIONARY_BENCH_GROUP: &str = \"ee_context_zstd_pack_dictionary\"",
        "ZSTD_PACK_DICTIONARY_OPERATION: &str = \"ee_context_zstd_pack_dictionary_l2\"",
        "ZSTD_PACK_DICTIONARY_SAMPLE_COUNT: usize = 96",
        "train_pack_compression_dictionary",
        "PackL2CompressionDictionary",
        "seed_zstd_pack_dictionary_cache",
        "bench_context_zstd_pack_dictionary",
        "zstd_pack_dictionary_benchmark_contract_matches_e2e_gate",
        "criterion_group!",
    ] {
        if !CONTEXT_BENCH.contains(expected) {
            return Err(format!("benches/context.rs missing `{expected}`"));
        }
    }

    Ok(())
}

#[test]
fn arena_workspace_reuse_context_benchmark_is_registered() -> TestResult {
    for expected in [
        "ARENA_MODE_BENCH_GROUP: &str = \"ee_context_arena_mode\"",
        "ARENA_MODE_BENCH_OPERATION: &str = \"ee_context_arena_workspace_reuse\"",
        "ARENA_MODE_EXPECTED_WORKSPACE_FRESH_ALLOCATIONS: u64 = 1",
        "PackArenaWorkspace",
        "PackArenaWorkspaceKey",
        "bench_context_arena_mode",
        "ArenaMode::WorkspaceReuse",
        "criterion_group!",
    ] {
        if !CONTEXT_BENCH.contains(expected) {
            return Err(format!("benches/context.rs missing `{expected}`"));
        }
    }

    for expected in [
        "run_context_arena_mode_bench()",
        "filter=\"/workspace_reuse\"",
        "cargo bench --locked --bench \"$bench\" -- \"$filter\" $BENCH_ARGS",
        "append_result \"$key\" \"measured\"",
    ] {
        if !BENCH_SCRIPT.contains(expected) {
            return Err(format!("scripts/bench.sh missing `{expected}`"));
        }
    }

    Ok(())
}

#[cfg(unix)]
fn check_dictionary_proof(event: &Value) -> TestResult {
    let fields = &event["fields"];
    let p50 = fields["p50_cache_hit_latency_ms"]
        .as_u64()
        .unwrap_or_default();
    let p95 = fields["p95_cache_hit_latency_ms"]
        .as_u64()
        .unwrap_or_default();
    if event["status"] != "passed"
        || event["exitCode"] != 0
        || p50 == 0
        || p95 < p50
        || [
            "pack_hash_unchanged",
            "ledger_hash_unchanged",
            "rendered_json_unchanged",
            "markdown_output_unchanged",
            "missing_dictionary_fallback_specific",
            "corrupt_dictionary_fallback_specific",
        ]
        .iter()
        .any(|field| fields[*field] != true)
    {
        return Err(format!("invalid dictionary proof: {event}"));
    }
    Ok(())
}

// L2 needs Unix file identity. Other platforms deliberately bypass replay.
#[cfg(unix)]
fn run_l2_scenario(test_id: &str, required: &[&str]) -> TestResult {
    use std::{fs, process::Command};

    let script = match test_id {
        "pack_cache_l2" => "scripts/e2e_overhaul/pack_cache_l2.sh",
        "zstd_pack_dictionary" => "scripts/e2e_overhaul/zstd_pack_dictionary.sh",
        "j6_failure_modes" => "scripts/e2e_overhaul/failure_modes.sh",
        _ => return Err(format!("unknown cache scenario {test_id}")),
    };
    let root = tempfile::Builder::new()
        .prefix("ee-pack-l2-")
        .tempdir()
        .map_err(|error| error.to_string())?
        .keep()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let log = root.join("events.jsonl");
    let witness = root.join("binary");
    let caller = root.join("caller");
    let binary = env!("CARGO_BIN_EXE_ee");
    // Available memory can cross a profile threshold between processes. The
    // operating profile is part of the L2 key, even with a fixed pool. One
    // allowed CPU selects Constrained on Linux without modifying the parent.
    // A workspace profile in config.toml would disable replay altogether.
    let output = Command::new("python3")
        .args([
            "-BI",
            "-c",
            r#"
import os, sys
if sys.platform == "linux":
    os.sched_setaffinity(0, {min(os.sched_getaffinity(0))})
os.execvp("bash", ["bash", sys.argv[1]])
"#,
        ])
        .arg(script)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_clear()
        .envs(crate::isolated_ee::driver_environment())
        .envs((test_id == "j6_failure_modes").then_some((
            "EE_FAILURE_MODE_FILTER",
            "l2_pack_cache_corruption,l2_pack_cache_unavailable",
        )))
        .env("HOME", &root)
        .env("USERPROFILE", &root)
        .env("TMPDIR", &root)
        .env("EE_AGENT_BUILD_ROOT", root.join("unused"))
        .env("EE_E2E_TMPDIR", &root)
        .env("EE_E2E_KEEP_WORKSPACE", "1")
        .env("EE_E2E_INIT_TIMEOUT_SECONDS", "180")
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("EE_BINARY", binary)
        .env("EE_BINARY_WITNESS", &witness)
        .env("EE_TEST_LOG_PATH", &log)
        .env("EE_AGENT_NAME", "unrelated-agent")
        .env("EE_DATABASE_PATH", caller.join("db"))
        .env("EE_L2_PACK_CACHE_DIR", caller.join("cache"))
        .env("EE_L2_PACK_CACHE_DISABLE", "invalid")
        .env("EE_L2_PACK_CACHE_BYTES", "invalid")
        .output()
        .map_err(|error| format!("launch L2 scenario: {error}"))?;
    if caller.try_exists().map_err(|error| error.to_string())? {
        return Err(format!("{test_id} wrote to {}", caller.display()));
    }
    if !output.status.success() {
        let events = fs::read_to_string(&log).unwrap_or_default();
        let failure = events
            .lines()
            .rev()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find(|event| event["test_id"] == test_id && event["kind"] == "assert_fail");
        return Err(format!(
            "{test_id} failed in {} ({}), assertion={failure:?}, stderr={}",
            root.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    if fs::read_to_string(&witness).map_err(|error| error.to_string())? != binary {
        return Err("L2 scenario resolved a different binary".to_owned());
    }

    // An early exit 0 or an unrelated corpus assertion cannot prove a hit.
    let mut required = required.to_vec();
    let mut proofs = 0;
    let events = fs::read_to_string(&log).map_err(|error| error.to_string())?;
    for line in events.lines() {
        let event: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
        if event["schema"] != "ee.test_event.v1" || event["test_id"] != test_id {
            continue;
        }
        match event["kind"].as_str() {
            Some("assert_ok") => {
                required.retain(|label| event["fields"]["label"] != *label);
            }
            Some("assert_fail" | "assert_skip") => return Err(format!("{test_id}: {event}")),
            Some("zstd_pack_dictionary_perf_proof") => {
                check_dictionary_proof(&event)?;
                proofs += 1;
            }
            _ => {}
        }
    }
    if test_id == "zstd_pack_dictionary" && proofs != 1 {
        return Err(format!(
            "expected one dictionary proof in {}",
            log.display()
        ));
    }
    if !required.is_empty() {
        return Err(format!(
            "missing assertions in {}: {required:?}",
            log.display()
        ));
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn l2_pack_cache_e2e_harness_covers_runtime_contract() -> TestResult {
    let expected = [
        "pack_cache_l2_isolated_root",
        "pack_cache_l2_seed_private_recall",
        "pack_cache_l2_seed_writes_cache_file",
        "pack_cache_l2_hit_1_private_entry",
        "pack_cache_l2_hit_2_private_entry",
        "pack_cache_l2_hit_3_private_entry",
        "pack_cache_l2_hit_1_matches_seed",
        "pack_cache_l2_hit_2_matches_seed",
        "pack_cache_l2_hit_3_matches_seed",
        "pack_cache_l2_corruption_degraded_code",
        "pack_cache_l2_corruption_private_recall",
        "pack_cache_l2_unavailable_degraded_code",
        "pack_cache_l2_unavailable_private_recall",
        "pack_cache_l2_context_alias_degraded_code",
        "pack_cache_l2_context_alias_pack_hash_parity",
        "pack_cache_l2_context_alias_writes_no_cache_file",
    ];
    run_l2_scenario("pack_cache_l2", &expected)
}

#[cfg(unix)]
#[test]
fn l2_failure_catalog_exercises_both_private_fallbacks() -> TestResult {
    run_l2_scenario(
        "j6_failure_modes",
        &[
            "j6_l2_pack_cache_corruption_code_present",
            "j6_l2_pack_cache_corruption_severity",
            "j6_l2_pack_cache_corruption_message_contains",
            "j6_l2_pack_cache_corruption_repair_contains",
            "j6_l2_pack_cache_unavailable_code_present",
            "j6_l2_pack_cache_unavailable_severity",
            "j6_l2_pack_cache_unavailable_message_contains",
            "j6_l2_pack_cache_unavailable_repair_contains",
        ],
    )
}

#[cfg(unix)]
#[test]
#[ignore = "requires zstd with training support and b3sum"]
fn zstd_pack_dictionary_replays_the_cli_writer_entry() -> TestResult {
    let expected = [
        "zstd_pack_dictionary_isolated_root",
        "zstd_pack_dictionary_cli_roundtrip",
        "zstd_pack_dictionary_hit",
        "zstd_pack_dictionary_sample_1",
        "zstd_pack_dictionary_sample_2",
        "zstd_pack_dictionary_sample_3",
        "zstd_pack_dictionary_ledger_hash_unchanged",
        "zstd_pack_dictionary_missing_dictionary_specific_fallback",
        "zstd_pack_dictionary_corrupt_dictionary_specific_fallback",
    ];
    run_l2_scenario("zstd_pack_dictionary", &expected)
}

#[test]
fn l2_pack_cache_reserves_context_for_alias_parity() -> TestResult {
    let context_invocations = E2E_SCRIPT
        .lines()
        .filter(|line| {
            line.contains("\"$EE_BINARY\" context \"$QUERY\"")
                || line.contains("ee_workspace context \"$QUERY\"")
        })
        .collect::<Vec<_>>();
    if context_invocations.len() != 1 {
        return Err(format!(
            "pack_cache_l2.sh must contain exactly one non-cache deprecated-context parity invocation, found {}: {context_invocations:?}",
            context_invocations.len()
        ));
    }
    let alias_block = concat!(
        "EE_L2_PACK_CACHE_DIR=\"$ALIAS_CACHE_ROOT\" \\\n",
        "    \"$EE_BINARY\" context \"$QUERY\""
    );
    if !E2E_SCRIPT.contains(alias_block) {
        return Err(
            "the sole context invocation must use the dedicated alias cache root".to_owned(),
        );
    }
    if E2E_SCRIPT.matches(" pack \"$QUERY\"").count() < 4 {
        return Err(
            "pack_cache_l2.sh must drive seed, hit, corruption, and unavailable-cache cases through ee pack"
                .to_owned(),
        );
    }

    Ok(())
}

#[test]
fn zstd_pack_dictionary_e2e_harness_covers_dictionary_contract() -> TestResult {
    for expected in [
        "zstd_pack_dictionary",
        "EE_L2_PACK_CACHE_DIR",
        "\"$EE_BINARY\" pack \"$QUERY\"",
        "zstd --train",
        "ee.pack.l2_cache.entry.v2",
        "dictionaryId",
        "compressedByteLen",
        "uncompressedByteLen",
        "compression_dictionary_missing",
        "compression_dictionary_corrupt",
        "l2_pack_cache_corruption",
        "zstd_pack_dictionary_perf_proof",
        "pack_hash_unchanged",
        "ledger_hash_unchanged",
        "rendered_json_unchanged",
        "markdown_output_unchanged",
        "missing_dictionary_fallback_specific",
        "corrupt_dictionary_fallback_specific",
    ] {
        if !ZSTD_DICTIONARY_E2E_SCRIPT.contains(expected) {
            return Err(format!(
                "scripts/e2e_overhaul/zstd_pack_dictionary.sh missing `{expected}`"
            ));
        }
    }

    if ZSTD_DICTIONARY_E2E_SCRIPT
        .lines()
        .any(|line| line.contains("\"$EE_BINARY\" context \"$QUERY\""))
    {
        return Err(
            "zstd_pack_dictionary.sh must not drive L2 cache cases through deprecated ee context"
                .to_owned(),
        );
    }
    if ZSTD_DICTIONARY_E2E_SCRIPT
        .matches("\"$EE_BINARY\" pack \"$QUERY\"")
        .count()
        < 7
    {
        return Err(
            "zstd_pack_dictionary.sh must drive every cache and rendering probe through ee pack"
                .to_owned(),
        );
    }

    Ok(())
}

#[test]
fn l2_corruption_fixture_targets_a_seeded_canonical_entry() -> TestResult {
    let setup = canonical_pack_failure_fixture_setup(
        L2_CORRUPTION_FIXTURE,
        "l2_pack_cache_corruption fixture",
    )?;
    for expected in [
        "ee pack 'prepare release' --workspace . --as-of \"$PACK_AS_OF\" --source-mode lexical_only --candidate-pool 24 --json",
        "CACHE_ENTRY=\"$(find \"$EE_L2_PACK_CACHE_DIR\"",
        "test -f \"$CACHE_ENTRY\"",
        "${CACHE_ENTRY#\"$EE_L2_PACK_CACHE_DIR/\"}",
        "> \"$CORRUPT_PATH\"",
        "EE_L2_PACK_CACHE_DIR=\"$CACHE_ROOT/corrupt\"",
    ] {
        if !setup.contains(expected) {
            return Err(format!(
                "l2 corruption fixture must preserve the seed and reuse its key, missing {expected:?}"
            ));
        }
    }
    if setup.contains("bad.json")
        || setup.contains("<workspace>")
        || setup.contains("> \"$CACHE_ENTRY\"")
    {
        return Err(
            "l2 corruption fixture must write only to the private copy of the key".to_owned(),
        );
    }

    Ok(())
}

#[test]
fn l2_unavailable_fixture_uses_canonical_pack_and_a_real_file_root() -> TestResult {
    let setup = canonical_pack_failure_fixture_setup(
        L2_UNAVAILABLE_FIXTURE,
        "l2_pack_cache_unavailable fixture",
    )?;
    for expected in [
        "l2-cache-root-is-file",
        "EE_L2_PACK_CACHE_DIR",
        "EE_L2_PACK_CACHE_DISABLE=0",
    ] {
        if !setup.contains(expected) {
            return Err(format!(
                "l2 unavailable fixture must bind canonical pack to a deterministic non-directory cache root; missing `{expected}`"
            ));
        }
    }
    if setup.contains("/root/ee-pack-cache") {
        return Err(
            "l2 unavailable fixture must not rely on host user permissions for failure".to_owned(),
        );
    }

    Ok(())
}

#[test]
fn l2_warm_context_cache_budget_and_baseline_are_present() -> TestResult {
    let budgets = budgets_manifest()?;
    let profiles = budgets
        .get("profiles")
        .and_then(Item::as_table)
        .ok_or_else(|| "budgets manifest missing [profiles] table".to_owned())?;
    for profile in ["nightly", "stress"] {
        let benches = profiles
            .get(profile)
            .and_then(|item| item.get("benches"))
            .and_then(Item::as_value)
            .and_then(|value| value.as_array())
            .ok_or_else(|| format!("profile `{profile}` missing benches array"))?;
        if !benches
            .iter()
            .any(|entry| entry.as_str() == Some("context_l2_warm"))
        {
            return Err(format!(
                "profile `{profile}` must include context_l2_warm in the perf gate"
            ));
        }
    }

    let operations = budgets
        .get("operations")
        .and_then(Item::as_table)
        .ok_or_else(|| "budgets manifest missing [operations] table".to_owned())?;
    let operation = operations
        .get("ee_context_pack_l2_warm")
        .ok_or_else(|| "budgets manifest missing ee_context_pack_l2_warm".to_owned())?;
    let p50 = toml_f64(operation, "p50_ms_max")?;
    let p99 = toml_f64(operation, "p99_ms_max")?;
    if !(p50 > 0.0 && p99 >= p50) {
        return Err(format!(
            "L2 warm cache budget must be positive and monotonic, got p50={p50}, p99={p99}"
        ));
    }

    let baseline: Value = serde_json::from_str(PERF_BASELINE)
        .map_err(|error| format!("invalid perf_v0_2 baseline JSON: {error}"))?;
    let operation = baseline
        .pointer("/operations/ee_context_pack_l2_warm")
        .ok_or_else(|| "perf baseline missing operations.ee_context_pack_l2_warm".to_owned())?;
    for field in [
        "p50_ms",
        "p99_ms",
        "tolerance_pct_p50",
        "tolerance_pct_p99",
        "unstable",
    ] {
        if operation.get(field).is_none() {
            return Err(format!("L2 warm cache baseline missing `{field}`"));
        }
    }
    for scale in ["warm_hit_json", "4_concurrent_identical_requests"] {
        if operation.pointer(&format!("/scales/{scale}")).is_none() {
            return Err(format!("L2 warm cache baseline missing scale `{scale}`"));
        }
    }

    Ok(())
}

#[test]
fn arena_workspace_reuse_budget_and_baseline_are_present() -> TestResult {
    let budgets = budgets_manifest()?;
    let profiles = budgets
        .get("profiles")
        .and_then(Item::as_table)
        .ok_or_else(|| "budgets manifest missing [profiles] table".to_owned())?;
    for profile in ["nightly", "stress"] {
        let benches = profiles
            .get(profile)
            .and_then(|item| item.get("benches"))
            .and_then(Item::as_value)
            .and_then(|value| value.as_array())
            .ok_or_else(|| format!("profile `{profile}` missing benches array"))?;
        if !benches
            .iter()
            .any(|entry| entry.as_str() == Some("context_arena_mode"))
        {
            return Err(format!(
                "profile `{profile}` must include context_arena_mode in the perf gate"
            ));
        }
    }

    let operations = budgets
        .get("operations")
        .and_then(Item::as_table)
        .ok_or_else(|| "budgets manifest missing [operations] table".to_owned())?;
    let operation = operations
        .get("ee_context_arena_workspace_reuse")
        .ok_or_else(|| "budgets manifest missing ee_context_arena_workspace_reuse".to_owned())?;
    let p50 = toml_f64(operation, "p50_ms_max")?;
    let p99 = toml_f64(operation, "p99_ms_max")?;
    if !(p50 > 0.0 && p99 >= p50) {
        return Err(format!(
            "arena workspace reuse budget must be positive and monotonic, got p50={p50}, p99={p99}"
        ));
    }

    let baseline: Value = serde_json::from_str(PERF_BASELINE)
        .map_err(|error| format!("invalid perf_v0_2 baseline JSON: {error}"))?;
    let operation = baseline
        .pointer("/operations/ee_context_arena_workspace_reuse")
        .ok_or_else(|| {
            "perf baseline missing operations.ee_context_arena_workspace_reuse".to_owned()
        })?;
    for field in [
        "p50_ms",
        "p99_ms",
        "tolerance_pct_p50",
        "tolerance_pct_p99",
        "unstable",
    ] {
        if operation.get(field).is_none() {
            return Err(format!("arena workspace reuse baseline missing `{field}`"));
        }
    }
    for scale in ["fixture_coverage_fill", "fixture_provenance_heavy"] {
        if operation.pointer(&format!("/scales/{scale}")).is_none() {
            return Err(format!(
                "arena workspace reuse baseline missing scale `{scale}`"
            ));
        }
    }

    Ok(())
}
