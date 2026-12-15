//! End-to-end and library contract tests for versioned named context profiles
//! (`output.profile = "custom"` + `output.profileRef`, `ee.context.profile_ref.v1`).
//!
//! Covers:
//! 1. Named equivalents of all built-in profiles (plus `extends` chains and inline
//!    definitions) match built-in ordered records, explanations, and token/byte
//!    charges across both CLI query-file and library execution paths while exposing
//!    the effective profile name and origin.
//! 2. L2 pack cache invalidation and `--since` delta safety (`context_delta_profile_policy_drift`)
//!    when a named profile definition changes, while preserving built-in aliases (`wide` -> `thorough`).
//! 3. Pre-retrieval typed actionable refusals on storeless workspaces for unknown names,
//!    missing files, cycles, invalid values, attempted budget increases, and implicit
//!    discovery outside caller-approved sources.

use std::fs;
use std::path::Path;
use std::process::Output;

use ee::core::context::{
    ContextPackError, ContextPackOptions, ContextPackOutputOptions, run_context_pack,
    run_context_pack_with_named_profile,
};
use ee::core::named_context_profile::{
    CONTEXT_PROFILE_REF_SCHEMA_V1, CONTEXT_PROFILE_SET_SCHEMA_V1, NamedContextProfileInput,
    NamedContextProfileRef,
};
use ee::core::search::SearchSourceMode;
use ee::models::{MemoryScope, QueryFilters, RedactionLevel};
use ee::pack::ContextPackProfile;
use ee::search::SpeedMode;
use serde_json::{Value, json};
use tempfile::TempDir;

type TestResult = Result<(), String>;

fn run_ee(workspace: &Path, args: &[&str]) -> Result<Output, String> {
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| format!("workspace path is not UTF-8: {}", workspace.display()))?;
    let mut full_args = vec!["--workspace", workspace_arg, "--json"];
    full_args.extend_from_slice(args);
    let isolated_root = workspace
        .parent()
        .unwrap_or(workspace)
        .join(".ee-isolated-env");

    let mut cmd = crate::isolated_ee::isolated_ee_command(&isolated_root)?;
    if std::env::var_os("EE_READ_POOL_MAX_PIN_SECONDS").is_none() {
        cmd.env("EE_READ_POOL_MAX_PIN_SECONDS", "180");
    }
    cmd.args(full_args)
        .output()
        .map_err(|error| format!("spawn ee {}: {error}", args.join(" ")))
}

fn parse_success_json(output: Output, label: &str) -> Result<Value, String> {
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("{label} stdout UTF-8: {error}"))?;
    let stderr = String::from_utf8(output.stderr)
        .map_err(|error| format!("{label} stderr UTF-8: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{label} failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ));
    }
    if !stderr.is_empty() {
        return Err(format!("{label} JSON mode wrote stderr:\n{stderr}"));
    }
    serde_json::from_str(&stdout).map_err(|error| format!("{label} stdout JSON: {error}\n{stdout}"))
}

fn parse_error_json(output: Output, label: &str) -> Result<Value, String> {
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("{label} stdout UTF-8: {error}"))?;
    let stderr = String::from_utf8(output.stderr)
        .map_err(|error| format!("{label} stderr UTF-8: {error}"))?;
    if output.status.success() {
        return Err(format!(
            "{label} unexpectedly succeeded\nstdout:\n{stdout}\nstderr:\n{stderr}"
        ));
    }
    if !stderr.is_empty() {
        return Err(format!("{label} JSON error mode wrote stderr:\n{stderr}"));
    }
    serde_json::from_str(&stdout)
        .map_err(|error| format!("{label} error stdout JSON: {error}\n{stdout}"))
}

fn seed_multi_section_workspace() -> Result<(TempDir, std::path::PathBuf), String> {
    let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace).map_err(|error| format!("create workspace dir: {error}"))?;

    let init = run_ee(&workspace, &["init"])?;
    parse_success_json(init, "ee init")?;

    let memories: &[(&str, &str, &str, &str)] = &[
        (
            "procedural",
            "rule",
            "release,checklist",
            "Release deployment rule alpha: verify database schema checksum and migration dry-run before promoting artifacts to production.",
        ),
        (
            "procedural",
            "convention",
            "release,ops",
            "Release deployment convention beta: run smoke verification checks and capture rollback commands in the change log before cutover.",
        ),
        (
            "procedural",
            "playbook-step",
            "release,deploy",
            "Release deployment playbook step gamma: drain background queues cleanly and confirm zero in-flight writes prior to swapping binaries.",
        ),
        (
            "semantic",
            "decision",
            "release,architecture",
            "Release deployment decision delta: use deterministic staged rollouts with immutable configuration snapshots to isolate regressions.",
        ),
        (
            "semantic",
            "decision",
            "release,policy",
            "Release deployment decision epsilon: bind policy digests into pack caches and delta baselines so changed ranking rules never bridge stale state.",
        ),
        (
            "episodic",
            "failure",
            "release,incident",
            "Release deployment failure zeta: unverified config drift caused silent profile fallback during canary rollout and dropped critical failure warnings.",
        ),
        (
            "episodic",
            "risk",
            "release,incident",
            "Release deployment risk eta: oversized context budgets without explicit ceilings can crowd out procedural checklists on constrained agent runs.",
        ),
        (
            "semantic",
            "fact",
            "release,evidence",
            "Release deployment evidence theta: measured p99 retrieval latency stays below 40ms under lexical fallback when candidate pool is bounded at 64.",
        ),
        (
            "semantic",
            "fact",
            "release,evidence",
            "Release deployment evidence iota: audit logs record exact section quotas, item token estimates, and explanation strings for replay verification.",
        ),
        (
            "procedural",
            "command",
            "release,artifact",
            "Release deployment command kappa: run status and verification digest checks against the staged release manifest prior to publication.",
        ),
    ];

    for (index, (level, kind, tags, content)) in memories.iter().enumerate() {
        let out = run_ee(
            &workspace,
            &[
                "remember", "--level", level, "--kind", kind, "--tags", tags, content,
            ],
        )?;
        parse_success_json(out, &format!("remember memory {index}"))?;
    }

    Ok((temp, workspace))
}

fn write_json_file(path: &Path, value: &Value) -> Result<String, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create parent dir {}: {error}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(value)
        .map_err(|error| format!("serialize {}: {error}", path.display()))?;
    fs::write(path, text).map_err(|error| format!("write {}: {error}", path.display()))?;
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("non-UTF-8 path {}", path.display()))
}

fn library_options(
    workspace: &Path,
    profile: Option<ContextPackProfile>,
    max_tokens: Option<u32>,
    as_of: Option<chrono::DateTime<chrono::Utc>>,
) -> ContextPackOptions {
    ContextPackOptions {
        no_global: true,
        task_paths: Vec::new(),
        workspace_path: workspace.to_path_buf(),
        database_path: None,
        index_dir: None,
        query: "release deployment checklist failure decision evidence".to_owned(),
        bead_id: None,
        speed: SpeedMode::Default,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        filters: QueryFilters::default(),
        profile,
        max_tokens,
        candidate_pool: Some(64),
        max_results: None,
        include_tombstoned: false,
        as_of,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: None,
        redaction_level: RedactionLevel::Minimal,
        memory_scope: MemoryScope::Workspace,
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: ee::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: ContextPackOutputOptions::default(),
        persist_pack: false,
        baseline_write: None,
        no_lod: false,
    }
}

fn extract_ordered_pack_projection(response: &Value) -> Result<Value, String> {
    let items = response
        .pointer("/data/pack/items")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("missing data.pack.items in {response}"))?;
    let projected_items: Vec<Value> = items
        .iter()
        .map(|item| {
            let content = item["content"].as_str().unwrap_or("");
            json!({
                "memoryId": item["memoryId"],
                "rank": item["rank"],
                "section": item["section"],
                "content": content,
                "contentBytes": content.len(),
                "estimatedTokens": item["estimatedTokens"],
                "why": item["why"],
                "scores": item["scores"],
            })
        })
        .collect();
    let audit = response
        .pointer("/data/pack/selectionAudit")
        .ok_or_else(|| "missing data.pack.selectionAudit".to_owned())?;
    let budget = response
        .pointer("/data/pack/budget")
        .ok_or_else(|| "missing data.pack.budget".to_owned())?;
    Ok(json!({
        "items": projected_items,
        "budget": budget,
        "selectionAudit": {
            "objective": audit["objective"],
            "algorithmId": audit["algorithmId"],
            "candidateCount": audit["candidateCount"],
            "selectedCount": audit["selectedCount"],
            "omittedCount": audit["omittedCount"],
            "budgetLimit": audit["budgetLimit"],
            "budgetUsed": audit["budgetUsed"],
            "totalObjectiveValue": audit["totalObjectiveValue"],
        }
    }))
}

#[test]
fn named_equivalents_of_builtins_match_ordered_records_explanations_and_budgets_cli_and_library()
-> TestResult {
    let (temp, workspace) = seed_multi_section_workspace()?;
    // Pin a single post-seed reference timestamp so recency decay is identical
    // between the built-in and named invocations regardless of wall-clock duration.
    let fixed_as_of = chrono::Utc::now();
    let fixed_as_of_str = fixed_as_of.to_rfc3339();

    let profile_set_path = workspace.join(".ee").join("context-profiles.json");
    write_json_file(
        &profile_set_path,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": {
                "named_compact": {
                    "extends": "compact",
                    "displayName": "Named Compact"
                },
                "named_compact_derived": {
                    "extends": "named_compact",
                    "displayName": "Named Compact Derived"
                },
                "named_balanced": {
                    "extends": "balanced"
                },
                "named_grounding": {
                    "objective": "mmr_redundancy",
                    "sectionMix": {
                        "proceduralRulesBps": 3000,
                        "decisionsBps": 2000,
                        "failuresBps": 2000,
                        "evidenceBps": 2000,
                        "artifactsBps": 1000,
                        "totalBps": 10000
                    },
                    "hitsBoostWeights": {
                        "authority": 0.5,
                        "hub": 0.0
                    }
                },
                "named_orientation": {
                    "extends": "orientation"
                },
                "named_thorough": {
                    "extends": "wide"
                },
                "named_submodular": {
                    "extends": "submodular"
                },
                "tight_budget_compact": {
                    "extends": "compact",
                    "maxTokens": 180,
                    "candidatePool": 16
                }
            }
        }),
    )?;

    let cases: &[(&str, ContextPackProfile, &str)] = &[
        ("compact", ContextPackProfile::Compact, "named_compact"),
        (
            "compact",
            ContextPackProfile::Compact,
            "named_compact_derived",
        ),
        ("balanced", ContextPackProfile::Balanced, "named_balanced"),
        (
            "grounding",
            ContextPackProfile::Grounding,
            "named_grounding",
        ),
        (
            "orientation",
            ContextPackProfile::Orientation,
            "named_orientation",
        ),
        ("thorough", ContextPackProfile::Thorough, "named_thorough"),
        (
            "submodular",
            ContextPackProfile::Submodular,
            "named_submodular",
        ),
    ];

    for (builtin_name, builtin_enum, named_name) in cases {
        let builtin_query_path = write_json_file(
            &temp.path().join(format!("q_builtin_{named_name}.eeq.json")),
            &json!({
                "version": "ee.query.v1",
                "query": { "text": "release deployment checklist failure decision evidence" },
                "asOf": fixed_as_of_str,
                "budget": { "maxTokens": 450, "candidatePool": 64 },
                "output": { "profile": builtin_name, "format": "json" }
            }),
        )?;
        let named_query_path = write_json_file(
            &temp.path().join(format!("q_named_{named_name}.eeq.json")),
            &json!({
                "version": "ee.query.v1",
                "query": { "text": "release deployment checklist failure decision evidence" },
                "asOf": fixed_as_of_str,
                "budget": { "maxTokens": 450, "candidatePool": 64 },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": named_name,
                        "source": ".ee/context-profiles.json"
                    },
                    "format": "json"
                }
            }),
        )?;

        let builtin_out = parse_success_json(
            run_ee(
                &workspace,
                &[
                    "pack",
                    "build",
                    "--query-file",
                    &builtin_query_path,
                    "--source-mode",
                    "lexical_only",
                    "--no-global",
                    "--read-only",
                ],
            )?,
            &format!("builtin cli {builtin_name}"),
        )?;
        let named_out = parse_success_json(
            run_ee(
                &workspace,
                &[
                    "pack",
                    "build",
                    "--query-file",
                    &named_query_path,
                    "--source-mode",
                    "lexical_only",
                    "--no-global",
                    "--read-only",
                ],
            )?,
            &format!("named cli {named_name}"),
        )?;

        let builtin_proj = extract_ordered_pack_projection(&builtin_out)?;
        let named_proj = extract_ordered_pack_projection(&named_out)?;
        if builtin_proj != named_proj {
            return Err(format!(
                "CLI parity mismatch between built-in '{builtin_name}' and named '{named_name}':\nbuiltin={builtin_proj}\nnamed={named_proj}"
            ));
        }

        let item_count = named_proj["items"].as_array().map_or(0, Vec::len);
        if item_count == 0 {
            return Err(format!(
                "named profile '{named_name}' selected zero items on seeded workspace"
            ));
        }

        // Built-in preserves existing wire shape; named exposes effective profile + origin.
        if builtin_out
            .pointer("/data/request/profile")
            .and_then(Value::as_str)
            != Some(*builtin_name)
        {
            return Err(format!(
                "unexpected built-in request.profile for {builtin_name}"
            ));
        }
        if builtin_out.pointer("/data/request/profileOrigin").is_some() {
            return Err(format!(
                "built-in profile {builtin_name} must not emit profileOrigin"
            ));
        }
        if named_out
            .pointer("/data/request/profile")
            .and_then(Value::as_str)
            != Some(*named_name)
        {
            return Err(format!(
                "named request.profile expected {named_name}, got {:?}",
                named_out.pointer("/data/request/profile")
            ));
        }
        if named_out
            .pointer("/data/request/profileOrigin/origin/kind")
            .and_then(Value::as_str)
            != Some("approved_file")
        {
            return Err(format!(
                "named profileOrigin.origin.kind missing or wrong for {named_name}: {:?}",
                named_out.pointer("/data/request/profileOrigin")
            ));
        }
        if named_out
            .pointer("/data/request/profileOrigin/origin/source")
            .and_then(Value::as_str)
            != Some(".ee/context-profiles.json")
        {
            return Err(format!(
                "named profileOrigin.origin.source wrong for {named_name}: {:?}",
                named_out.pointer("/data/request/profileOrigin")
            ));
        }
        if named_out
            .pointer("/data/pack/meta/profile/name")
            .and_then(Value::as_str)
            != Some(*named_name)
        {
            return Err(format!(
                "data.pack.meta.profile.name wrong for {named_name}: {:?}",
                named_out.pointer("/data/pack/meta/profile")
            ));
        }

        // Library path parity: run_context_pack vs run_context_pack_with_named_profile.
        let lib_builtin = run_context_pack(&library_options(
            &workspace,
            Some(*builtin_enum),
            Some(450),
            Some(fixed_as_of),
        ))
        .map_err(|error| format!("lib builtin {builtin_name}: {error}"))?;
        let named_input = NamedContextProfileInput::new(
            NamedContextProfileRef::v1(*named_name, ".ee/context-profiles.json"),
            None,
        );
        let lib_named = run_context_pack_with_named_profile(
            &library_options(&workspace, None, Some(450), Some(fixed_as_of)),
            &named_input,
        )
        .map_err(|error| format!("lib named {named_name}: {error}"))?;

        let lib_builtin_items: Vec<_> = lib_builtin
            .data
            .pack
            .items
            .iter()
            .map(|item| {
                (
                    item.memory_id,
                    item.rank,
                    item.section,
                    item.content.clone(),
                    item.content.len(),
                    item.estimated_tokens,
                    item.why.clone(),
                )
            })
            .collect();
        let lib_named_items: Vec<_> = lib_named
            .data
            .pack
            .items
            .iter()
            .map(|item| {
                (
                    item.memory_id,
                    item.rank,
                    item.section,
                    item.content.clone(),
                    item.content.len(),
                    item.estimated_tokens,
                    item.why.clone(),
                )
            })
            .collect();
        if lib_builtin_items != lib_named_items {
            return Err(format!(
                "library item parity mismatch for built-in '{builtin_name}' vs named '{named_name}'"
            ));
        }
        if lib_builtin.data.pack.used_tokens != lib_named.data.pack.used_tokens
            || lib_builtin.data.pack.budget.max_tokens() != lib_named.data.pack.budget.max_tokens()
            || lib_builtin.data.pack.selection_audit.objective
                != lib_named.data.pack.selection_audit.objective
            || lib_builtin.data.pack.selection_audit.algorithm_id
                != lib_named.data.pack.selection_audit.algorithm_id
            || lib_builtin.data.pack.selection_audit.selected_count
                != lib_named.data.pack.selection_audit.selected_count
            || lib_builtin.data.pack.selection_audit.omitted_count
                != lib_named.data.pack.selection_audit.omitted_count
        {
            return Err(format!(
                "library audit/budget parity mismatch for '{builtin_name}' vs '{named_name}'"
            ));
        }
        if lib_named.data.request.effective_profile_name() != *named_name {
            return Err(format!(
                "library effective_profile_name mismatch: {}",
                lib_named.data.request.effective_profile_name()
            ));
        }
        let resolved_named =
            lib_named.data.request.named_profile().ok_or_else(|| {
                format!("library response missing named_profile for {named_name}")
            })?;
        if resolved_named.origin.source.as_deref() != Some(".ee/context-profiles.json") {
            return Err(format!(
                "library named_profile origin source mismatch: {:?}",
                resolved_named.origin
            ));
        }
    }

    // Legacy `ee pack --query-file` + budget tightening + explicit external `--profile-source`.
    let external_profile_file = temp.path().join("approved-external-profiles.json");
    let external_profile_arg = write_json_file(
        &external_profile_file,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": {
                "ext_tight": {
                    "extends": "compact",
                    "maxTokens": 180,
                    "candidatePool": 16
                }
            }
        }),
    )?;
    let external_query_path = write_json_file(
        &temp.path().join("q_external_tight.eeq.json"),
        &json!({
            "version": "ee.query.v1",
            "query": { "text": "release deployment checklist failure decision evidence" },
            "budget": { "maxTokens": 450, "candidatePool": 64 },
            "output": {
                "profile": "custom",
                "profileRef": {
                    "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                    "name": "ext_tight",
                    "source": external_profile_arg
                },
                "format": "json"
            }
        }),
    )?;
    let ext_out = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "--query-file",
                &external_query_path,
                "--profile-source",
                &external_profile_arg,
                "--source-mode",
                "lexical_only",
                "--no-global",
                "--read-only",
            ],
        )?,
        "legacy ee pack --query-file with --profile-source",
    )?;
    if ext_out
        .pointer("/data/request/maxTokens")
        .and_then(Value::as_u64)
        != Some(180)
        || ext_out
            .pointer("/data/request/candidatePool")
            .and_then(Value::as_u64)
            != Some(16)
    {
        return Err(format!(
            "budget tightening was not applied: maxTokens={:?}, candidatePool={:?}",
            ext_out.pointer("/data/request/maxTokens"),
            ext_out.pointer("/data/request/candidatePool")
        ));
    }

    // Verify `ee config explain pack.default_profile` accurately describes built-ins + named profiles.
    let explain = parse_success_json(
        run_ee(&workspace, &["config", "explain", "pack.default_profile"])?,
        "config explain pack.default_profile",
    )?;
    if explain.pointer("/data/status").and_then(Value::as_str) != Some("active") {
        return Err(format!(
            "pack.default_profile should be active in config explain: {explain}"
        ));
    }
    let caveat = explain
        .pointer("/data/caveat")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !caveat.contains("output.profileRef") {
        return Err(format!(
            "pack.default_profile caveat should mention output.profileRef: {caveat}"
        ));
    }

    Ok(())
}

#[test]
fn named_profile_definition_change_invalidates_l2_cache_and_refuses_cross_policy_delta()
-> TestResult {
    let (temp, workspace) = seed_multi_section_workspace()?;

    // Enable persistent L2 pack cache so we prove policy digest changes invalidate cached entries.
    fs::write(
        workspace.join(".ee").join("config.toml"),
        "[cache.pack_l2]\nenabled = true\n",
    )
    .map_err(|error| format!("write .ee/config.toml: {error}"))?;

    let profile_file = workspace.join(".ee").join("context-profiles.json");
    write_json_file(
        &profile_file,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": {
                "team_policy": {
                    "objective": "mmr_redundancy",
                    "sectionMix": {
                        "proceduralRulesBps": 7000,
                        "decisionsBps": 1000,
                        "failuresBps": 500,
                        "evidenceBps": 1000,
                        "artifactsBps": 500,
                        "totalBps": 10000
                    },
                    "maxTokens": 320
                }
            }
        }),
    )?;

    let query_path = write_json_file(
        &temp.path().join("q_team_policy.eeq.json"),
        &json!({
            "version": "ee.query.v1",
            "query": { "text": "release deployment checklist failure decision evidence" },
            "budget": { "maxTokens": 800, "candidatePool": 64 },
            "output": {
                "profile": "custom",
                "profileRef": {
                    "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                    "name": "team_policy",
                    "source": ".ee/context-profiles.json"
                },
                "format": "json"
            }
        }),
    )?;

    let run_a1 = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &query_path,
                "--source-mode",
                "lexical_only",
                "--no-global",
            ],
        )?,
        "team_policy v1 initial build",
    )?;
    let hash_a = run_a1
        .pointer("/data/pack/hash")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing data.pack.hash on run A1".to_owned())?
        .to_owned();
    let digest_a = run_a1
        .pointer("/data/request/profileOrigin/policyDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing policyDigest on run A1".to_owned())?
        .to_owned();
    if run_a1
        .pointer("/data/pack/selectionAudit/objective")
        .and_then(Value::as_str)
        != Some("mmr_redundancy")
    {
        return Err(format!("expected mmr_redundancy on run A1: {run_a1}"));
    }
    if run_a1
        .pointer("/data/request/maxTokens")
        .and_then(Value::as_u64)
        != Some(320)
    {
        return Err(format!("expected maxTokens=320 on run A1: {run_a1}"));
    }

    // Same definition -> safe same-policy delta against hash_a.
    let delta_same_a = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &query_path,
                "--since",
                &hash_a,
                "--source-mode",
                "lexical_only",
                "--no-global",
                "--read-only",
            ],
        )?,
        "team_policy v1 same-policy delta",
    )?;
    if delta_same_a["schema"].as_str() != Some("ee.context.delta.v2") {
        return Err(format!(
            "unchanged named profile should emit ee.context.delta.v2, got: {delta_same_a}"
        ));
    }
    if delta_same_a
        .pointer("/data/priorFeatureFlagSetHash")
        .and_then(Value::as_str)
        != Some(digest_a.as_str())
        || delta_same_a
            .pointer("/data/newFeatureFlagSetHash")
            .and_then(Value::as_str)
            != Some(digest_a.as_str())
    {
        return Err(format!(
            "same-policy delta should carry matching policy digest {digest_a}: {delta_same_a}"
        ));
    }

    // Now edit ONLY the definition of `team_policy` in place (same profile name, same source path).
    write_json_file(
        &profile_file,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": {
                "team_policy": {
                    "objective": "facility_location",
                    "sectionMix": {
                        "proceduralRulesBps": 1000,
                        "decisionsBps": 1000,
                        "failuresBps": 6000,
                        "evidenceBps": 1500,
                        "artifactsBps": 500,
                        "totalBps": 10000
                    },
                    "maxTokens": 500
                }
            }
        }),
    )?;

    // Next build must miss L2 cache, compute a new policyDigest and pack hash, and use the new policy.
    let run_b = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &query_path,
                "--source-mode",
                "lexical_only",
                "--no-global",
            ],
        )?,
        "team_policy v2 build after definition change",
    )?;
    let hash_b = run_b
        .pointer("/data/pack/hash")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing data.pack.hash on run B".to_owned())?
        .to_owned();
    let digest_b = run_b
        .pointer("/data/request/profileOrigin/policyDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing policyDigest on run B".to_owned())?
        .to_owned();
    if digest_b == digest_a {
        return Err("policyDigest did not change after editing team_policy definition".to_owned());
    }
    if hash_b == hash_a {
        return Err(
            "pack hash did not change (stale L2 cache hit) after editing team_policy".to_owned(),
        );
    }
    if run_b
        .pointer("/data/pack/selectionAudit/objective")
        .and_then(Value::as_str)
        != Some("facility_location")
    {
        return Err(format!("expected facility_location on run B: {run_b}"));
    }
    if run_b
        .pointer("/data/request/maxTokens")
        .and_then(Value::as_u64)
        != Some(500)
    {
        return Err(format!("expected maxTokens=500 on run B: {run_b}"));
    }

    // `--since <hash_a>` under updated definition B MUST refuse cross-policy delta and fall back to full pack.
    let cross_policy = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &query_path,
                "--since",
                &hash_a,
                "--source-mode",
                "lexical_only",
                "--no-global",
                "--read-only",
            ],
        )?,
        "team_policy v2 cross-policy delta against v1 hash",
    )?;
    if cross_policy["schema"].as_str() != Some("ee.response.v2") {
        return Err(format!(
            "cross-policy --since must fall back to full ee.response.v2 pack, got: {cross_policy}"
        ));
    }
    let has_drift_code = cross_policy
        .pointer("/data/degraded")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry.get("code").and_then(Value::as_str)
                    == Some("context_delta_profile_policy_drift")
            })
        });
    if !has_drift_code {
        return Err(format!(
            "cross-policy fallback missing context_delta_profile_policy_drift degradation: {cross_policy}"
        ));
    }
    if cross_policy
        .pointer("/data/request/profileOrigin/policyDigest")
        .and_then(Value::as_str)
        != Some(digest_b.as_str())
    {
        return Err("cross-policy fallback did not serve updated policy B".to_owned());
    }

    // Same-policy delta against hash_b succeeds.
    let delta_same_b = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &query_path,
                "--since",
                &hash_b,
                "--source-mode",
                "lexical_only",
                "--no-global",
                "--read-only",
            ],
        )?,
        "team_policy v2 same-policy delta",
    )?;
    if delta_same_b["schema"].as_str() != Some("ee.context.delta.v2") {
        return Err(format!(
            "same-policy delta against hash_b should emit ee.context.delta.v2, got: {delta_same_b}"
        ));
    }

    // Built-in alias check: `wide` continues to resolve identically to `thorough`.
    let alias_as_of = chrono::Utc::now().to_rfc3339();
    let wide_q = write_json_file(
        &temp.path().join("q_wide.eeq.json"),
        &json!({
            "version": "ee.query.v1",
            "query": { "text": "release deployment checklist failure decision evidence" },
            "asOf": alias_as_of,
            "budget": { "maxTokens": 450, "candidatePool": 64 },
            "output": { "profile": "wide", "format": "json" }
        }),
    )?;
    let thorough_q = write_json_file(
        &temp.path().join("q_thorough.eeq.json"),
        &json!({
            "version": "ee.query.v1",
            "query": { "text": "release deployment checklist failure decision evidence" },
            "asOf": alias_as_of,
            "budget": { "maxTokens": 450, "candidatePool": 64 },
            "output": { "profile": "thorough", "format": "json" }
        }),
    )?;
    let wide_out = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &wide_q,
                "--source-mode",
                "lexical_only",
                "--no-global",
                "--read-only",
            ],
        )?,
        "built-in alias wide",
    )?;
    let thorough_out = parse_success_json(
        run_ee(
            &workspace,
            &[
                "pack",
                "build",
                "--query-file",
                &thorough_q,
                "--source-mode",
                "lexical_only",
                "--no-global",
                "--read-only",
            ],
        )?,
        "built-in thorough",
    )?;
    if wide_out
        .pointer("/data/request/profile")
        .and_then(Value::as_str)
        != Some("thorough")
    {
        return Err(format!(
            "wide alias must still resolve to thorough: {wide_out}"
        ));
    }
    if extract_ordered_pack_projection(&wide_out)?
        != extract_ordered_pack_projection(&thorough_out)?
    {
        return Err("wide alias diverged from thorough built-in".to_owned());
    }

    Ok(())
}

#[test]
fn named_profile_refusals_fail_before_retrieval_and_prevent_implicit_discovery() -> TestResult {
    // Storeless, uninitialized workspace: no `.ee/ee.db` or `.ee/index/`.
    // Every refusal below MUST fire before retrieval/DB open (never ERR_WORKSPACE_NOT_INITIALIZED).
    let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let workspace = temp.path().join("storeless_workspace");
    fs::create_dir_all(workspace.join(".ee"))
        .map_err(|error| format!("create storeless .ee dir: {error}"))?;

    // Valid profile file placed inside `.ee/` with cyclic, invalid, and over-budget entries.
    let ee_profiles = workspace.join(".ee").join("context-profiles.json");
    write_json_file(
        &ee_profiles,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": {
                "valid_compact": { "extends": "compact" },
                "cycle_a": { "extends": "cycle_b" },
                "cycle_b": { "extends": "cycle_a" },
                "self_loop": { "extends": "self_loop" },
                "bad_mix": {
                    "objective": "mmr_redundancy",
                    "sectionMix": {
                        "proceduralRulesBps": 2000,
                        "decisionsBps": 2000,
                        "failuresBps": 2000,
                        "evidenceBps": 2000,
                        "artifactsBps": 1000
                    }
                },
                "bad_objective": {
                    "objective": "unknown_algo",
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
                    "hitsBoostWeights": { "authority": 0.8, "hub": 0.5 }
                },
                "forged_builtin": {
                    "extends": "compact",
                    "builtin": true
                },
                "over_tokens": {
                    "extends": "balanced",
                    "maxTokens": 9000
                },
                "over_pool": {
                    "extends": "balanced",
                    "candidatePool": 256
                },
                "over_default_pool": {
                    "extends": "balanced",
                    "defaultCandidatePool": 256
                }
            }
        }),
    )?;

    // Malformed JSON file inside `.ee/`.
    fs::write(workspace.join(".ee").join("malformed.json"), "{not-json")
        .map_err(|error| format!("write malformed.json: {error}"))?;

    // Unapproved file at workspace root (outside `.ee/`).
    write_json_file(
        &workspace.join("profiles.json"),
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": { "root_profile": { "extends": "compact" } }
        }),
    )?;

    // External file outside workspace.
    let external_file = temp.path().join("external-profiles.json");
    let external_file_str = write_json_file(
        &external_file,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": { "ext_profile": { "extends": "compact" } }
        }),
    )?;

    // Separate approved file for mismatch test with `--profile-source`.
    let pinned_file = temp.path().join("pinned-profiles.json");
    let pinned_file_str = write_json_file(
        &pinned_file,
        &json!({
            "schema": CONTEXT_PROFILE_SET_SCHEMA_V1,
            "profiles": { "pinned_only": { "extends": "compact" } }
        }),
    )?;

    let cases: Vec<(&str, Value, Option<&str>, &str)> = vec![
        (
            "bare_custom_without_profile_ref",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": { "profile": "custom" }
            }),
            None,
            "ERR_UNSUPPORTED_FEATURE",
        ),
        (
            "builtin_and_profile_ref_conflict",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "balanced",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "valid_compact",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_INVALID_CONTEXT_PROFILE",
        ),
        (
            "unknown_profile_ref_version",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": "ee.context.profile_ref.v99",
                        "name": "valid_compact",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_UNKNOWN_CONTEXT_PROFILE_VERSION",
        ),
        (
            "implicit_discovery_omitted_source",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "valid_compact"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED",
        ),
        (
            "implicit_discovery_workspace_root_outside_ee",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "root_profile",
                        "source": "profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED",
        ),
        (
            "implicit_discovery_external_without_profile_source_flag",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "ext_profile",
                        "source": external_file_str
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED",
        ),
        (
            "parent_traversal_source",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "root_profile",
                        "source": ".ee/../profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED",
        ),
        (
            "pinned_profile_source_blocks_ee_discovery",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "valid_compact",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            Some(pinned_file_str.as_str()),
            "ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED",
        ),
        (
            "missing_source_file",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "valid_compact",
                        "source": ".ee/does-not-exist.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_SOURCE_NOT_FOUND",
        ),
        (
            "malformed_source_json",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "valid_compact",
                        "source": ".ee/malformed.json"
                    }
                }
            }),
            None,
            "ERR_MALFORMED_CONTEXT_PROFILE",
        ),
        (
            "unknown_profile_name",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "no_such_profile",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_UNKNOWN_CONTEXT_PROFILE",
        ),
        (
            "builtin_name_absent_from_file_does_not_silently_fallback",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "balanced",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_UNKNOWN_CONTEXT_PROFILE",
        ),
        (
            "extends_cycle_two_node",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "cycle_a",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_CYCLE",
        ),
        (
            "extends_self_cycle",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "self_loop",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_CYCLE",
        ),
        (
            "invalid_section_mix_sum",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "bad_mix",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_INVALID_CONTEXT_PROFILE",
        ),
        (
            "invalid_objective",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "bad_objective",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_INVALID_CONTEXT_PROFILE",
        ),
        (
            "invalid_hits_weights",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "bad_hits",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_INVALID_CONTEXT_PROFILE",
        ),
        (
            "forged_builtin_flag",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "forged_builtin",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_INVALID_CONTEXT_PROFILE",
        ),
        (
            "attempted_max_tokens_increase",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "budget": { "maxTokens": 2000, "candidatePool": 64 },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "over_tokens",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_BUDGET_INCREASE",
        ),
        (
            "attempted_candidate_pool_increase",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "budget": { "maxTokens": 2000, "candidatePool": 64 },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "over_pool",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_BUDGET_INCREASE",
        ),
        (
            "attempted_default_candidate_pool_increase",
            json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "budget": { "maxTokens": 2000, "candidatePool": 64 },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "over_default_pool",
                        "source": ".ee/context-profiles.json"
                    }
                }
            }),
            None,
            "ERR_CONTEXT_PROFILE_BUDGET_INCREASE",
        ),
    ];

    for (label, doc, profile_source_flag, expected_code) in cases {
        let q_path = write_json_file(&temp.path().join(format!("refusal_{label}.eeq.json")), &doc)?;
        let mut cli_args = vec!["pack", "build", "--query-file", q_path.as_str()];
        if let Some(source_flag) = profile_source_flag {
            cli_args.push("--profile-source");
            cli_args.push(source_flag);
        }
        let err_json = parse_error_json(run_ee(&workspace, &cli_args)?, label)?;
        if err_json["schema"].as_str() != Some("ee.error.v2") {
            return Err(format!("{label}: expected ee.error.v2, got {err_json}"));
        }
        let actual_code = err_json.pointer("/error/code").and_then(Value::as_str);
        if actual_code != Some(expected_code) {
            return Err(format!(
                "{label}: expected error code {expected_code}, got {actual_code:?} (full: {err_json})"
            ));
        }
        let repair = err_json
            .pointer("/error/repair")
            .and_then(Value::as_str)
            .unwrap_or("");
        if repair.trim().is_empty() {
            return Err(format!(
                "{label}: error must include actionable repair hint"
            ));
        }
    }

    // Unix symlink escape check: symlink inside `.ee/` pointing to external file must be refused.
    #[cfg(unix)]
    {
        let symlink_path = workspace.join(".ee").join("symlinked-profiles.json");
        std::os::unix::fs::symlink(&external_file, &symlink_path)
            .map_err(|error| format!("create symlink: {error}"))?;
        let symlink_q = write_json_file(
            &temp.path().join("refusal_symlink.eeq.json"),
            &json!({
                "version": "ee.query.v1",
                "query": { "text": "release" },
                "output": {
                    "profile": "custom",
                    "profileRef": {
                        "version": CONTEXT_PROFILE_REF_SCHEMA_V1,
                        "name": "ext_profile",
                        "source": ".ee/symlinked-profiles.json"
                    }
                }
            }),
        )?;
        let symlink_err = parse_error_json(
            run_ee(&workspace, &["pack", "build", "--query-file", &symlink_q])?,
            "symlink_inside_ee",
        )?;
        if symlink_err.pointer("/error/code").and_then(Value::as_str)
            != Some("ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED")
        {
            return Err(format!(
                "symlink_inside_ee: expected ERR_CONTEXT_PROFILE_SOURCE_UNAPPROVED, got {symlink_err}"
            ));
        }
    }

    // Library path also fails closed BEFORE DB open on the storeless workspace.
    let lib_err = run_context_pack_with_named_profile(
        &library_options(&workspace, None, Some(2000), None),
        &NamedContextProfileInput::new(
            NamedContextProfileRef::v1("missing_profile", ".ee/context-profiles.json"),
            None,
        ),
    )
    .err()
    .ok_or_else(|| "library missing_profile must fail on storeless workspace".to_owned())?;
    match lib_err {
        ContextPackError::NamedProfile(profile_err) => {
            if profile_err.code() != "ERR_UNKNOWN_CONTEXT_PROFILE" {
                return Err(format!(
                    "library expected ERR_UNKNOWN_CONTEXT_PROFILE, got {}",
                    profile_err.code()
                ));
            }
        }
        other => {
            return Err(format!(
                "library must refuse named profile BEFORE workspace store lookup, got {other:?}"
            ));
        }
    }

    // Confirm zero store side effects were created on the storeless workspace.
    if workspace.join(".ee").join("ee.db").exists() {
        return Err("refused named-profile requests must never create .ee/ee.db".to_owned());
    }

    Ok(())
}
