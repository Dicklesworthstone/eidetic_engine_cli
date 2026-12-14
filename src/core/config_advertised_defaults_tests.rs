//! Every config layer reaches the readers of `pack.default_max_tokens`,
//! `pack.default_profile` and `[feedback]` (bd-advertised-defaults-not-read-nh9xk).
//! Each key and its `EE_*` variable was documented as an override while
//! nothing read it.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use crate::pack::ContextPackProfile;
use std::ffi::OsString;

/// Merge built-ins, an optional project file and the given variables, with an
/// empty home so no real user config can leak in.
fn layered(project: Option<&str>, variables: &[(&str, &str)]) -> crate::config::MergedConfig {
    layered_with_user(project, None, variables)
}

fn layered_with_user(
    project: Option<&str>,
    user: Option<&str>,
    variables: &[(&str, &str)],
) -> crate::config::MergedConfig {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(workspace.join(".ee")).unwrap();
    fs::create_dir_all(&home).unwrap();
    if let Some(contents) = user {
        let user_dir = home.join(".config/ee");
        fs::create_dir_all(&user_dir).unwrap();
        fs::write(user_dir.join("config.toml"), contents).unwrap();
    }
    if let Some(contents) = project {
        fs::write(workspace.join(".ee/config.toml"), contents).unwrap();
    }
    let mut environment = BTreeMap::from([(
        if cfg!(windows) { "USERPROFILE" } else { "HOME" }.to_owned(),
        OsString::from(home.as_os_str()),
    )]);
    for (name, value) in variables {
        environment.insert((*name).to_owned(), OsString::from(*value));
    }
    merged_config_with_environment(
        &ConfigSurfaceOptions {
            workspace_root: workspace,
            config_path: None,
        },
        &environment,
    )
    .unwrap()
}

#[test]
fn advertised_pack_format_reads_project_and_user_layers() {
    use crate::output::Renderer;

    assert_eq!(
        pack_default_format_from(&layered(None, &[])).unwrap(),
        Renderer::Markdown
    );
    let user = "[pack]\ndefault_format = \"json\"\n";
    assert_eq!(
        pack_default_format_from(&layered_with_user(None, Some(user), &[])).unwrap(),
        Renderer::Json,
    );
    assert_eq!(
        pack_default_format_from(&layered_with_user(
            Some("[pack]\ndefault_format = \"human\"\n"),
            Some(user),
            &[],
        ))
        .unwrap(),
        Renderer::Human,
    );
}

#[test]
fn advertised_runtime_limits_read_layers_and_preserve_job_policy_by_default() {
    let defaults = layered(None, &[]);
    assert_eq!(job_budget_ms_from(&defaults).unwrap(), None);
    assert_eq!(import_batch_size_from(&defaults).unwrap(), 200);
    let user = "[runtime]\njob_budget_ms = 12000\nimport_batch_size = 3\n";
    let merged = layered_with_user(None, Some(user), &[]);
    assert_eq!(job_budget_ms_from(&merged).unwrap(), Some(12000));
    assert_eq!(import_batch_size_from(&merged).unwrap(), 3);
    let merged = layered_with_user(
        Some("[runtime]\njob_budget_ms = 2\nimport_batch_size = 1\n"),
        Some(user),
        &[],
    );
    assert_eq!(job_budget_ms_from(&merged).unwrap(), Some(2));
    assert_eq!(import_batch_size_from(&merged).unwrap(), 1);
}

#[test]
fn advertised_default_max_tokens_reads_every_layer() {
    // The built-in must equal the selector's own default, or wiring the key
    // would have moved every pack that never configured it.
    assert_eq!(
        pack_max_tokens_from(&layered(None, &[])).unwrap(),
        Some(crate::pack::DEFAULT_CONTEXT_MAX_TOKENS)
    );
    let project = "[pack]\ndefault_max_tokens = 2500\n";
    assert_eq!(
        pack_max_tokens_from(&layered(Some(project), &[])).unwrap(),
        Some(2500)
    );
    assert_eq!(
        pack_max_tokens_from(&layered(Some(project), &[("EE_MAX_TOKENS", "1800")])).unwrap(),
        Some(1800)
    );
    for raw in ["0", "4294967296"] {
        let error = pack_max_tokens_from(&layered(
            Some(&format!("[pack]\ndefault_max_tokens = {raw}\n")),
            &[],
        ))
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(crate::config::PACK_DEFAULT_MAX_TOKENS_KEY),
            "{raw}: {error}"
        );
    }
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve_pack_max_tokens(temp.path(), Some(77)).unwrap(),
        Some(77)
    );
}

#[test]
fn advertised_default_profile_reads_every_layer() {
    assert_eq!(
        pack_profile_from(&layered(None, &[])).unwrap(),
        Some(ContextPackProfile::Balanced)
    );
    let project = "[pack]\ndefault_profile = \"thorough\"\n";
    assert_eq!(
        pack_profile_from(&layered(Some(project), &[])).unwrap(),
        Some(ContextPackProfile::Thorough)
    );
    assert_eq!(
        pack_profile_from(&layered(Some(project), &[("EE_PROFILE", "compact")])).unwrap(),
        Some(ContextPackProfile::Compact)
    );
    let error = pack_profile_from(&layered(
        Some("[pack]\ndefault_profile = \"verbose\"\n"),
        &[],
    ))
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains(crate::config::PACK_DEFAULT_PROFILE_KEY),
        "{error}"
    );
    let temp = tempfile::tempdir().unwrap();
    assert_eq!(
        resolve_pack_profile(temp.path(), Some(ContextPackProfile::Grounding)).unwrap(),
        Some(ContextPackProfile::Grounding)
    );
}

#[test]
fn advertised_default_harmful_feedback_limits_read_every_layer() {
    assert_eq!(
        harmful_feedback_limits_from(&layered(None, &[]), None, None).unwrap(),
        (
            crate::core::outcome::DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR,
            crate::core::outcome::DEFAULT_HARMFUL_BURST_WINDOW_SECONDS
        )
    );
    let project =
        "[feedback]\nharmful_per_source_per_hour = 9\nharmful_burst_window_seconds = 600\n";
    assert_eq!(
        harmful_feedback_limits_from(&layered(Some(project), &[]), None, None).unwrap(),
        (9, 600)
    );
    assert_eq!(
        harmful_feedback_limits_from(
            &layered(Some(project), &[("EE_HARMFUL_PER_SOURCE_PER_HOUR", "2")]),
            None,
            None
        )
        .unwrap(),
        (2, 600)
    );
    // Each flag overrides only its own limit.
    assert_eq!(
        harmful_feedback_limits_from(&layered(Some(project), &[]), Some(3), None).unwrap(),
        (3, 600)
    );
    let error = harmful_feedback_limits_from(
        &layered(Some("[feedback]\nharmful_burst_window_seconds = 0\n"), &[]),
        None,
        None,
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains(crate::config::FEEDBACK_HARMFUL_BURST_WINDOW_SECONDS_KEY),
        "{error}"
    );
}

#[test]
fn effective_workspace_config_reads_every_layer_and_falls_back_to_the_project() {
    // Built-ins must equal the constants these readers fell back to, or the
    // switch from the project file alone moves every workspace without config.
    let built_in =
        effective_config_or_project(Ok(layered(None, &[])), Path::new("/nonexistent")).unwrap();
    assert_eq!(built_in.journal.enabled, Some(true));
    assert_eq!(
        built_in.journal.retention_days,
        Some(crate::core::journal::JOURNAL_DEFAULT_RETENTION_DAYS)
    );
    assert_eq!(
        built_in
            .curation
            .duplicate_similarity
            .map(|value| value as f32),
        Some(crate::core::memory::REMEMBER_DEFAULT_DUPLICATE_SIMILARITY)
    );
    assert_eq!(
        built_in.decide.revisit_warning_days,
        Some(crate::core::decide::DEFAULT_REVISIT_WARNING_DAYS)
    );
    assert_eq!(
        built_in.learn.cluster_coherence_threshold,
        Some(crate::curate::cluster_coherence::DEFAULT_CLUSTER_COHERENCE_THRESHOLD)
    );
    assert_eq!(
        built_in.primer.default_tokens,
        Some(u64::from(crate::core::primer::PRIMER_DEFAULT_BUDGET_TOKENS))
    );
    assert_eq!(built_in.privacy.redact_secrets, Some(true));
    assert_eq!(built_in.memory.include_global, Some(true));
    assert_eq!(built_in.memory.participate, Some(true));

    let project = "[journal]\nenabled = true\nretention_days = 30\n";
    let layered_values = effective_config_or_project(
        Ok(layered(Some(project), &[("EE_JOURNAL_ENABLED", "false")])),
        Path::new("/nonexistent"),
    )
    .unwrap();
    assert_eq!(layered_values.journal.enabled, Some(false));
    assert_eq!(layered_values.journal.retention_days, Some(30));

    // A bad variable fails the merge. The reader must then see the project
    // file, as it did before, not the permissive built-in participation.
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("workspace");
    let home = temp.path().join("home");
    fs::create_dir_all(workspace.join(".ee")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(
        workspace.join(".ee/config.toml"),
        "[memory]\nparticipate = false\n",
    )
    .unwrap();
    let environment = BTreeMap::from([
        (
            if cfg!(windows) { "USERPROFILE" } else { "HOME" }.to_owned(),
            OsString::from(home.as_os_str()),
        ),
        (
            "EE_ADAPTIVE_NOISY_P99_MS".to_owned(),
            OsString::from("many"),
        ),
    ]);
    let failed = merged_config_with_environment(
        &ConfigSurfaceOptions {
            workspace_root: workspace.clone(),
            config_path: None,
        },
        &environment,
    );
    assert!(failed.is_err(), "the bad variable must fail the merge");
    let fallback = effective_config_or_project(failed, &workspace).unwrap();
    assert_eq!(fallback.memory.participate, Some(false));
    assert_eq!(fallback.journal.enabled, None);
}

/// Every config leaf key declared by `config_key_policy` MUST have either a
/// verified runtime consumer source file or an explicit tracked deferral bead.
/// This mechanical guard prevents silent parsed-but-unread config keys from
/// re-entering the codebase (bd-reality-core-convergence-1azkt.98).
const CONSUMED_CONFIG_KEYS: &[(&str, &str)] = &[
    // [storage]
    ("storage.database_path", "src/core/config_surface.rs"),
    ("storage.index_dir", "src/core/config_surface.rs"),
    ("storage.read_pool.size", "src/core/context.rs"),
    (
        "storage.read_pool.idle_timeout_seconds",
        "src/core/context.rs",
    ),
    (
        "storage.read_pool.max_pin_duration_seconds",
        "src/core/context.rs",
    ),
    (
        "storage.read_pool.acquire_timeout_ms",
        "src/core/context.rs",
    ),
    ("storage.read_pool.pin_snapshot", "src/core/context.rs"),
    // [runtime]
    ("runtime.job_budget_ms", "src/steward/mod.rs"),
    ("runtime.explanation_budget_ms", "src/cli/mod.rs"),
    ("runtime.import_batch_size", "src/core/jsonl_import.rs"),
    // [write]
    ("write.group_commit_enabled", "src/core/write_owner.rs"),
    ("write.batch_window_ms", "src/core/write_owner.rs"),
    ("write.max_batch_size", "src/core/write_owner.rs"),
    ("write.max_inflight_bytes", "src/core/write_owner.rs"),
    // [cass]
    ("cass.enabled", "src/core/config_surface.rs"),
    ("cass.binary", "src/core/config_surface.rs"),
    ("cass.since", "src/cli/mod.rs"),
    ("cass.subprocess_timeout_secs", "src/cli/mod.rs"),
    // [search]
    ("search.default_speed", "src/core/search.rs"),
    ("search.lexical_weight", "src/core/search.rs"),
    ("search.semantic_weight", "src/core/search.rs"),
    ("search.graph_weight", "src/core/search.rs"),
    ("search.rerank", "src/core/search.rs"),
    ("search.rerank_top_k", "src/core/search.rs"),
    ("search.query_miss_retention_days", "src/core/search.rs"),
    ("search.lexical_ram_tier.enabled", "src/core/search.rs"),
    (
        "search.lexical_ram_tier.request_hugepages",
        "src/core/search.rs",
    ),
    (
        "search.lexical_ram_tier.populate_on_open",
        "src/core/search.rs",
    ),
    // [retrieval]
    ("retrieval.stale_anchor_penalty", "src/core/recall.rs"),
    // [scoring]
    ("scoring.recency_tau_days", "src/core/search.rs"),
    ("scoring.confidence_floor", "src/core/search.rs"),
    ("scoring.utility_floor", "src/core/search.rs"),
    ("scoring.harmful_penalty_per_hit", "src/core/search.rs"),
    ("scoring.harmful_penalty_floor", "src/core/search.rs"),
    ("scoring.scope_match_bonus", "src/core/search.rs"),
    ("scoring.candidate_multiplier", "src/core/search.rs"),
    ("scoring.established_multiplier", "src/core/search.rs"),
    ("scoring.anchor_match_bias_cap", "src/core/search.rs"),
    // [pack]
    ("pack.default_profile", "src/core/config_surface.rs"),
    ("pack.default_format", "src/cli/mod.rs"),
    ("pack.default_max_tokens", "src/core/config_surface.rs"),
    ("pack.adaptive_budget", "src/core/context.rs"),
    ("pack.mmr_lambda", "src/core/context.rs"),
    ("pack.candidate_pool", "src/cli/mod.rs"),
    ("pack.memory_tier_admission", "src/core/context.rs"),
    ("pack.lod_full_basis_points", "src/core/context.rs"),
    (
        "pack.lod_truncated_preview_basis_points",
        "src/core/context.rs",
    ),
    ("pack.lod_link_only_basis_points", "src/core/context.rs"),
    ("pack.baseline_ledger_max_rows", "src/core/context.rs"),
    // [task_lens]
    ("task_lens.overrides", "src/core/context.rs"),
    // [handoff]
    ("handoff.stale_threshold.memories_added", "src/cli/mod.rs"),
    (
        "handoff.stale_threshold.any_expired_in_pack",
        "src/cli/mod.rs",
    ),
    (
        "handoff.stale_threshold.content_drift_score",
        "src/cli/mod.rs",
    ),
    ("handoff.stale_threshold.memories_revised", "src/cli/mod.rs"),
    // [cache.pack_l2]
    ("cache.pack_l2.enabled", "src/core/context.rs"),
    ("cache.pack_l2.directory", "src/core/context.rs"),
    ("cache.pack_l2.max_bytes", "src/core/context.rs"),
    ("cache.pack_l2.max_age_days", "src/core/context.rs"),
    // [mesh]
    ("mesh.enabled", "src/mesh/mod.rs"),
    ("mesh.command_mode", "src/mesh/mod.rs"),
    (
        "mesh.last_containment_schema",
        "src/mesh/emergency_disable.rs",
    ),
    ("mesh.peer_group_bindings", "src/mesh/team.rs"),
    ("mesh.peer_policies", "src/mesh/team.rs"),
    // [swarm.adaptive]
    ("swarm.adaptive.enabled", "src/daemon/adaptive_scheduler.rs"),
    (
        "swarm.adaptive.prefetch_top_k",
        "src/daemon/adaptive_scheduler.rs",
    ),
    (
        "swarm.adaptive.prefetch_budget_ms",
        "src/daemon/adaptive_scheduler.rs",
    ),
    (
        "swarm.adaptive.similarity_threshold",
        "src/daemon/adaptive_scheduler.rs",
    ),
    (
        "swarm.adaptive.noisy_neighbor_p99_ms",
        "src/daemon/adaptive_scheduler.rs",
    ),
    (
        "swarm.adaptive.noisy_neighbor_backoff_ms",
        "src/daemon/adaptive_scheduler.rs",
    ),
    // [graph]
    ("graph.ppr.alpha", "src/graph/ppr.rs"),
    (
        "graph.health.contradiction_threshold",
        "src/graph/health.rs",
    ),
    ("graph.curate.onion_decay_max", "src/graph/decay.rs"),
    (
        "graph.curate.articulation_protection_multiplier",
        "src/graph/decay.rs",
    ),
    ("graph.hits.profile_boost", "src/graph/hits.rs"),
    ("graph.causal.min_cost_normalization", "src/graph/causal.rs"),
    ("graph.pack_dna.max_items", "src/graph/pack_dna.rs"),
    ("graph.pack_dna.max_edges", "src/graph/pack_dna.rs"),
    ("graph.gomory_hu.sample_threshold", "src/graph/gomory_hu.rs"),
    ("graph.gomory_hu.sample_size", "src/graph/gomory_hu.rs"),
    ("graph.memory.snapshot_cap_mb", "src/graph/scale_policy.rs"),
    (
        "graph.memory.per_algorithm_cap_mb",
        "src/graph/scale_policy.rs",
    ),
    (
        "graph.memory.degraded_below_pct",
        "src/graph/scale_policy.rs",
    ),
    (
        "graph.memory.growth_multiplier_basis_points",
        "src/graph/scale_policy.rs",
    ),
    ("graph.witnesses.retention_days", "src/steward/mod.rs"),
    ("graph.witnesses.algorithm_ttl_days", "src/steward/mod.rs"),
    ("graph.feature.ppr.enabled", "src/cli/mod.rs"),
    ("graph.feature.pack_dna.enabled", "src/cli/mod.rs"),
    ("graph.feature.causal_explain.enabled", "src/cli/mod.rs"),
    ("graph.feature.structural_health.enabled", "src/cli/mod.rs"),
    ("graph.feature.structural_decay.enabled", "src/cli/mod.rs"),
    ("graph.feature.proximity.enabled", "src/cli/mod.rs"),
    ("graph.feature.revision_dominance.enabled", "src/cli/mod.rs"),
    ("graph.feature.skyline.enabled", "src/core/status.rs"),
    ("graph.feature.load_bearing.enabled", "src/cli/mod.rs"),
    ("graph.feature.hits_profiles.enabled", "src/cli/mod.rs"),
    // [curation]
    ("curation.duplicate_similarity", "src/core/memory.rs"),
    ("curation.harmful_weight", "src/core/outcome.rs"),
    ("curation.specificity_min", "src/curate/mod.rs"),
    // [journal]
    ("journal.enabled", "src/core/journal.rs"),
    ("journal.retention_days", "src/core/journal.rs"),
    // [primer]
    ("primer.default_tokens", "src/core/primer.rs"),
    // [decide]
    ("decide.revisit_warning_days", "src/core/decide.rs"),
    // [learn]
    (
        "learn.cluster_coherence_threshold",
        "src/curate/cluster_coherence.rs",
    ),
    ("learn.decay.demote_threshold", "src/policy/memory_decay.rs"),
    ("learn.decay.forget_threshold", "src/policy/memory_decay.rs"),
    (
        "learn.decay.working_half_life_days",
        "src/policy/memory_decay.rs",
    ),
    (
        "learn.decay.episodic_event_half_life_days",
        "src/policy/memory_decay.rs",
    ),
    (
        "learn.decay.episodic_failure_half_life_days",
        "src/policy/memory_decay.rs",
    ),
    (
        "learn.decay.semantic_fact_half_life_days",
        "src/policy/memory_decay.rs",
    ),
    (
        "learn.decay.procedural_rule_half_life_days",
        "src/policy/memory_decay.rs",
    ),
    (
        "learn.decay.default_half_life_days",
        "src/policy/memory_decay.rs",
    ),
    // [feedback]
    (
        "feedback.harmful_per_source_per_hour",
        "src/core/outcome.rs",
    ),
    (
        "feedback.harmful_burst_window_seconds",
        "src/core/outcome.rs",
    ),
    (
        "feedback.write_immune_writes_per_hour",
        "src/core/write_owner.rs",
    ),
    (
        "feedback.write_immune_near_duplicate_ratio",
        "src/core/write_owner.rs",
    ),
    (
        "feedback.write_immune_source_whitelist",
        "src/core/write_owner.rs",
    ),
    // [redaction]
    ("redaction.defaults.export", "src/cli/mod.rs"),
    ("redaction.defaults.handoff_create", "src/cli/mod.rs"),
    ("redaction.defaults.context_json", "src/cli/mod.rs"),
    ("redaction.defaults.support_bundle", "src/cli/mod.rs"),
    // [policy]
    ("policy.secret_detector.allow_phrases", "src/policy/mod.rs"),
    ("policy.secret_detector.allow_regex", "src/policy/mod.rs"),
    ("policy.output_redaction.enabled", "src/policy/mod.rs"),
    // [privacy]
    ("privacy.redact_secrets", "src/policy/mod.rs"),
    ("privacy.redaction_classes", "src/policy/mod.rs"),
    ("privacy.primer_keyword_gate", "src/core/primer.rs"),
    // [trust]
    ("trust.prompt_injection_guard", "src/core/outcome.rs"),
    // [profile]
    ("profile.selected", "src/core/profile.rs"),
    (
        "profile.budgets.search_candidate_limit",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.search_concurrent_index_readers",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.search_stale_index_tolerance",
        "src/core/profile.rs",
    ),
    ("profile.budgets.pack_max_tokens", "src/core/profile.rs"),
    (
        "profile.budgets.pack_max_candidate_memories",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.pack_explanation_verbosity",
        "src/core/profile.rs",
    ),
    ("profile.budgets.cache_memory_cap_mb", "src/core/profile.rs"),
    ("profile.budgets.cache_entry_cap", "src/core/profile.rs"),
    (
        "profile.budgets.cache_hotset_prewarm_limit",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.write_spool_queue_cap",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.write_spool_batch_cap",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.write_spool_retry_budget",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.steward_maintenance_window_ms",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.steward_graph_refresh_budget",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.steward_daemon_prewarm",
        "src/core/profile.rs",
    ),
    ("profile.budgets.verification_recipe", "src/core/profile.rs"),
    (
        "profile.budgets.verification_target_dir_posture",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.verification_timeout_class",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.verification_heavy_strategy",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.diagnostics_support_bundle_profile",
        "src/core/profile.rs",
    ),
    (
        "profile.budgets.diagnostics_redaction",
        "src/core/profile.rs",
    ),
    // [memory]
    ("memory.include_global", "src/core/memory_scope.rs"),
    ("memory.participate", "src/core/memory_scope.rs"),
];

/// Keys explicitly awaiting owner decision in a tracked bead; must never grow
/// without an explicit bead ID.
const TRACKED_DEFERRED_CONFIG_KEYS: &[(&str, &str)] = &[];

fn verify_config_consumption_contract(
    declared: &std::collections::BTreeSet<String>,
) -> Result<(), String> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut accounted = std::collections::BTreeSet::new();
    for &(key, consumer_path) in CONSUMED_CONFIG_KEYS {
        if !accounted.insert(key.to_owned()) {
            return Err(format!("duplicate entry in CONSUMED_CONFIG_KEYS: {key}"));
        }
        if !manifest_dir.join(consumer_path).is_file() {
            return Err(format!(
                "consumer source path `{consumer_path}` for `{key}` does not exist"
            ));
        }
    }
    for &(key, bead_id) in TRACKED_DEFERRED_CONFIG_KEYS {
        if bead_id.trim().is_empty() {
            return Err(format!("deferred key `{key}` must name a tracking bead"));
        }
        if !accounted.insert(key.to_owned()) {
            return Err(format!(
                "key `{key}` appears in both CONSUMED_CONFIG_KEYS and TRACKED_DEFERRED_CONFIG_KEYS"
            ));
        }
    }
    let unconsumed: Vec<&String> = declared.difference(&accounted).collect();
    if !unconsumed.is_empty() {
        return Err(format!(
            "parsed config keys lack a verified runtime consumer or tracked deferral: {unconsumed:?}"
        ));
    }
    let stale: Vec<&String> = accounted.difference(declared).collect();
    if !stale.is_empty() {
        return Err(format!(
            "config consumption inventory contains keys no longer declared in config_key_policy: {stale:?}"
        ));
    }
    for &retired in crate::config::RETIRED_CONFIG_KEYS {
        if declared.contains(retired) {
            return Err(format!(
                "retired config key `{retired}` must not remain declared in config_key_policy"
            ));
        }
    }
    Ok(())
}

#[test]
fn every_declared_config_leaf_key_has_a_runtime_consumer_or_tracked_deferral() {
    let declared = crate::config::file::all_declared_config_leaf_keys();
    assert!(
        !declared.is_empty(),
        "config_key_policy must yield declared leaf keys"
    );
    verify_config_consumption_contract(&declared)
        .unwrap_or_else(|error| panic!("config consumption contract failed: {error}"));
}

#[test]
fn unconsumed_config_key_contract_fails_closed_for_synthetic_knob() {
    let mut declared = crate::config::file::all_declared_config_leaf_keys();
    declared.insert("synthetic.unconsumed_knob".to_owned());
    let error = verify_config_consumption_contract(&declared)
        .expect_err("synthetic unconsumed key must fail the mechanical config contract");
    assert!(
        error.contains("synthetic.unconsumed_knob"),
        "failure must name the unconsumed key: {error}"
    );
}

#[test]
fn pack_default_format_reads_every_layer_and_rejects_invalid_values() {
    use crate::output::Renderer;

    assert_eq!(
        pack_default_format_from(&layered(None, &[])).unwrap(),
        Renderer::Markdown
    );
    assert_eq!(
        pack_default_format_from(&layered(Some("[pack]\ndefault_format = \"json\"\n"), &[]))
            .unwrap(),
        Renderer::Json
    );
    assert_eq!(
        pack_default_format_from(&layered(Some("[pack]\ndefault_format = \"toon\"\n"), &[]))
            .unwrap(),
        Renderer::Toon
    );
    for invalid in ["xml", "mermaid"] {
        let parse_err =
            crate::config::ConfigFile::parse(&format!("[pack]\ndefault_format = \"{invalid}\"\n"))
                .unwrap_err();
        assert!(
            parse_err
                .to_string()
                .contains(crate::config::PACK_DEFAULT_FORMAT_KEY),
            "{parse_err}"
        );
    }
    let mut bad_merged = layered(None, &[]);
    bad_merged.values.pack.default_format = Some("xml".to_owned());
    let err = pack_default_format_from(&bad_merged).unwrap_err();
    assert!(
        err.to_string()
            .contains(crate::config::PACK_DEFAULT_FORMAT_KEY),
        "{err}"
    );
}

#[test]
fn runtime_job_budget_ms_honors_precedence_and_preserves_builtin_job_defaults() {
    assert_eq!(
        job_budget_ms_from(&layered(None, &[])).unwrap(),
        None,
        "built-in default must yield None so each JobType retains its own default budget"
    );
    assert_eq!(
        job_budget_ms_from(&layered(Some("[runtime]\njob_budget_ms = 1234\n"), &[])).unwrap(),
        Some(1234)
    );
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir_all(temp.path().join(".ee")).unwrap();
    fs::write(
        temp.path().join(".ee/config.toml"),
        "[runtime]\njob_budget_ms = 1234\n",
    )
    .unwrap();
    assert_eq!(
        resolve_runtime_job_budget_ms(temp.path(), Some(99)).unwrap(),
        Some(99),
        "explicit CLI --time-limit-ms must override project config"
    );
    assert_eq!(
        resolve_runtime_job_budget_ms(temp.path(), None).unwrap(),
        Some(1234)
    );
    let parse_err = crate::config::ConfigFile::parse("[runtime]\njob_budget_ms = 0\n").unwrap_err();
    assert!(
        parse_err
            .to_string()
            .contains(crate::config::RUNTIME_JOB_BUDGET_MS_KEY),
        "{parse_err}"
    );
    let mut bad_merged = layered(None, &[]);
    bad_merged.values.runtime.job_budget_ms = Some(0);
    let err = job_budget_ms_from(&bad_merged).unwrap_err();
    assert!(
        err.to_string()
            .contains(crate::config::RUNTIME_JOB_BUDGET_MS_KEY),
        "{err}"
    );
}

#[test]
fn runtime_import_batch_size_chunks_jsonl_import_and_rejects_out_of_range() {
    assert_eq!(
        import_batch_size_from(&layered(None, &[])).unwrap(),
        DEFAULT_RUNTIME_IMPORT_BATCH_SIZE
    );
    assert_eq!(
        import_batch_size_from(&layered(Some("[runtime]\nimport_batch_size = 7\n"), &[])).unwrap(),
        7
    );
    let parse_err =
        crate::config::ConfigFile::parse("[runtime]\nimport_batch_size = 10001\n").unwrap_err();
    assert!(
        parse_err
            .to_string()
            .contains(crate::config::RUNTIME_IMPORT_BATCH_SIZE_KEY),
        "{parse_err}"
    );
    let mut bad_merged = layered(None, &[]);
    bad_merged.values.runtime.import_batch_size = Some(10_001);
    let err = import_batch_size_from(&bad_merged).unwrap_err();
    assert!(
        err.to_string()
            .contains(crate::config::RUNTIME_IMPORT_BATCH_SIZE_KEY),
        "{err}"
    );

    // End-to-end outcome-inverting check on real JSONL import: batch_size = 2
    // splits 5 memories into [2, 2, 1], whereas batch_size = 5 commits [5].
    for (configured_batch, expected_chunks) in [(2_usize, vec![2_usize, 2, 1]), (5, vec![5])] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("ws");
        let init = crate::core::init::init_workspace(&crate::core::init::InitOptions {
            workspace_path: workspace.clone(),
            dry_run: false,
            repair_plan: false,
            force: false,
            allow_symlink: false,
            skip_boilerplate: true,
        });
        assert_eq!(init.status, crate::core::init::InitStatus::Created);
        fs::write(
            workspace.join(".ee/config.toml"),
            format!("[runtime]\nimport_batch_size = {configured_batch}\n"),
        )
        .unwrap();

        let source_path = temp.path().join("memories.jsonl");
        let mut lines = vec![
            r#"{"schema":"ee.export.header.v1","format_version":1,"created_at":"2026-12-03T00:00:00Z","workspace_id":"wsp_01234567890123456789012345","workspace_path":"/source","export_scope":"memories","redaction_level":"none","record_count":6,"ee_version":"0.19.0","hostname":null,"export_id":"exp-batch-001","import_source":"native","trust_level":"validated","checksum":null,"signature":null,"source_schema_version":null}"#.to_owned(),
        ];
        for idx in 1_u128..=5 {
            let mem_id = crate::models::MemoryId::from_uuid(uuid::Uuid::from_u128(
                (configured_batch as u128) * 100 + idx,
            ))
            .to_string();
            lines.push(format!(
                r#"{{"schema":"ee.export.memory.v1","memory_id":"{mem_id}","workspace_id":"wsp_01234567890123456789012345","level":"semantic","kind":"fact","content":"Batch chunking proof memory {idx} for runtime.import_batch_size.","importance":0.8,"confidence":0.9,"utility":0.7,"created_at":"2026-12-03T00:00:0{idx}Z","updated_at":null,"expires_at":null,"source_agent":"TestAgent","provenance_uri":"ee-export://fixture","superseded_by":null,"supersedes":null,"redacted":false,"redaction_reason":null}}"#
            ));
        }
        lines.push(
            r#"{"schema":"ee.export.footer.v1","export_id":"exp-batch-001","completed_at":"2026-12-03T00:01:00Z","total_records":7,"memory_count":5,"link_count":0,"tag_count":0,"audit_count":0,"checksum":null,"success":true,"error_message":null}"#.to_owned(),
        );
        fs::write(&source_path, lines.join("\n") + "\n").unwrap();

        let _ = crate::core::jsonl_import::take_jsonl_import_batch_measurements();
        let report = crate::core::jsonl_import::import_jsonl_records(
            &crate::core::jsonl_import::JsonlImportOptions {
                workspace_path: workspace.clone(),
                database_path: None,
                source_path,
                dry_run: false,
            },
        )
        .unwrap();
        assert_eq!(report.status, "completed", "{:?}", report.issues);
        assert_eq!(report.memories_imported, 5);
        let observed = crate::core::jsonl_import::take_jsonl_import_batch_measurements();
        assert_eq!(
            observed, expected_chunks,
            "runtime.import_batch_size={configured_batch} must control actual JSONL insert batch chunks"
        );
    }
}

#[test]
fn curation_harmful_weight_changes_live_outcome_posterior_and_regret_config() {
    assert!(
        (curation_harmful_weight_from(&layered(None, &[])).unwrap()
            - crate::core::bayes::DEFAULT_HARMFUL_WEIGHT)
            .abs()
            < 1e-12
    );
    let parse_err =
        crate::config::ConfigFile::parse("[curation]\nharmful_weight = 0.5\n").unwrap_err();
    assert!(
        parse_err
            .to_string()
            .contains(crate::config::CURATION_HARMFUL_WEIGHT_KEY),
        "{parse_err}"
    );
    let mut bad_merged = layered(None, &[]);
    bad_merged.values.curation.harmful_weight = Some(1.0);
    let err = curation_harmful_weight_from(&bad_merged).unwrap_err();
    assert!(
        err.to_string()
            .contains(crate::config::CURATION_HARMFUL_WEIGHT_KEY),
        "{err}"
    );

    // Real FrankenSQLite outcome comparison: default (2.5) vs configured (4.5).
    for (config_toml, expected_weight, expected_regret_weight) in [
        (None, crate::core::bayes::DEFAULT_HARMFUL_WEIGHT, 1.5_f64),
        (Some("[curation]\nharmful_weight = 4.5\n"), 4.5_f64, 4.5_f64),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("ws");
        let init = crate::core::init::init_workspace(&crate::core::init::InitOptions {
            workspace_path: workspace.clone(),
            dry_run: false,
            repair_plan: false,
            force: false,
            allow_symlink: false,
            skip_boilerplate: true,
        });
        assert_eq!(init.status, crate::core::init::InitStatus::Created);
        if let Some(toml) = config_toml {
            fs::write(workspace.join(".ee/config.toml"), toml).unwrap();
        }
        let regret = crate::curate::regret::RegretScoringConfig::for_workspace(&workspace).unwrap();
        assert!(
            (regret.harmful_weight - expected_regret_weight).abs() < 1e-12,
            "expected regret harmful_weight={expected_regret_weight}, got {}",
            regret.harmful_weight
        );

        let remembered =
            crate::core::memory::remember_memory(&crate::core::memory::RememberMemoryOptions {
                workspace_path: &workspace,
                database_path: None,
                content: "Configured harmful_weight changes Beta posterior beta increment.",
                workflow_id: None,
                level: "semantic",
                kind: "fact",
                tags: None,
                confidence: 0.8,
                source: None,
                allow_secret_mention: false,
                valid_from: None,
                valid_to: None,
                dry_run: false,
                auto_link: false,
                propose_candidates: false,
            })
            .unwrap();
        let memory_id = remembered.memory_id.to_string();
        let db_path = workspace.join(".ee/ee.db");
        let conn = crate::db::DbConnection::open_file(&db_path).unwrap();
        let (prior_alpha, prior_beta) = conn
            .get_memory_bayes_posterior(&memory_id)
            .unwrap()
            .unwrap();
        drop(conn);

        let report =
            crate::core::outcome::record_outcome(&crate::core::outcome::OutcomeRecordOptions {
                database_path: &db_path,
                target_type: "memory".to_owned(),
                target_id: memory_id.clone(),
                workspace_id: None,
                signal: "harmful".to_owned(),
                weight: None,
                source_type: "agent_inference".to_owned(),
                source_id: Some("test-agent".to_owned()),
                reason: Some("proving curation.harmful_weight wiring".to_owned()),
                evidence_json: None,
                session_id: None,
                event_id: None,
                actor: Some("test".to_owned()),
                agent_name: None,
                dry_run: false,
                harmful_per_source_per_hour: 10,
                harmful_burst_window_seconds: 3600,
                prompt_injection_guard: false,
            })
            .unwrap();
        assert_eq!(
            report.status,
            crate::core::outcome::OutcomeRecordStatus::Recorded
        );

        let conn = crate::db::DbConnection::open_file(&db_path).unwrap();
        let (after_alpha, after_beta) = conn
            .get_memory_bayes_posterior(&memory_id)
            .unwrap()
            .unwrap();
        assert!((after_alpha - prior_alpha).abs() < 1e-12);
        assert!(
            ((after_beta - prior_beta) - expected_weight).abs() < 1e-12,
            "expected beta delta {expected_weight}, got {}",
            after_beta - prior_beta
        );
    }
}

#[test]
fn storage_database_path_and_index_dir_honor_precedence_and_fs_boundary() {
    let temp = tempfile::tempdir().unwrap();
    let sandbox = temp.path().join("sandbox");
    let workspace = sandbox.join("ws");
    let outside = temp.path().join("outside");
    fs::create_dir_all(workspace.join(".ee")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let canonical_sandbox = crate::config::workspace::canonical_workspace_root_or_lexical(&sandbox);
    let canonical_ws = crate::config::workspace::canonical_workspace_root_or_lexical(&workspace);
    let boundary = crate::util::FsBoundary::new(&canonical_sandbox).unwrap();

    // Built-in default keeps per-workspace isolation.
    let default_merged = layered(None, &[]);
    assert_eq!(
        workspace_database_path_from_with_boundary(&workspace, &default_merged, Some(&boundary))
            .unwrap(),
        canonical_ws.join(".ee/ee.db")
    );
    assert_eq!(
        workspace_index_dir_from_with_boundary(&workspace, None, &default_merged, Some(&boundary))
            .unwrap(),
        canonical_ws.join(".ee/index")
    );

    // Project config cannot redirect storage paths (#97); workspace keeps its
    // default isolated store even when .ee/config.toml specifies [storage].
    let project =
        "[storage]\ndatabase_path = \".ee/alt/custom.db\"\nindex_dir = \".ee/alt-index\"\n";
    let project_merged = layered(Some(project), &[]);
    assert_eq!(
        workspace_database_path_from_with_boundary(&workspace, &project_merged, Some(&boundary))
            .unwrap(),
        canonical_ws.join(".ee/ee.db")
    );
    assert_eq!(
        workspace_index_dir_from_with_boundary(&workspace, None, &project_merged, Some(&boundary))
            .unwrap(),
        canonical_ws.join(".ee/index")
    );

    // Env overrides default storage paths within EE_FS_BOUNDARY.
    let env_db = canonical_sandbox.join("env-store/ee.db");
    let env_idx = canonical_sandbox.join("env-index");
    let env_merged = layered(
        Some(project),
        &[
            ("EE_DATABASE_PATH", env_db.to_str().unwrap()),
            ("EE_INDEX_DIR", env_idx.to_str().unwrap()),
        ],
    );
    assert_eq!(
        workspace_database_path_from_with_boundary(&workspace, &env_merged, Some(&boundary))
            .unwrap(),
        canonical_sandbox.join("env-store/ee.db")
    );
    assert_eq!(
        workspace_index_dir_from_with_boundary(&workspace, None, &env_merged, Some(&boundary))
            .unwrap(),
        canonical_sandbox.join("env-index")
    );

    // EE_FS_BOUNDARY escape fails closed for both database_path and index_dir.
    let escaped_db = outside.join("escape.db");
    let escaped_idx = outside.join("escape-index");
    let escaped_merged = layered(
        None,
        &[
            ("EE_DATABASE_PATH", escaped_db.to_str().unwrap()),
            ("EE_INDEX_DIR", escaped_idx.to_str().unwrap()),
        ],
    );
    assert!(
        workspace_database_path_from_with_boundary(&workspace, &escaped_merged, Some(&boundary))
            .is_err(),
        "EE_DATABASE_PATH escaping EE_FS_BOUNDARY must fail closed"
    );
    assert!(
        workspace_index_dir_from_with_boundary(&workspace, None, &escaped_merged, Some(&boundary))
            .is_err(),
        "EE_INDEX_DIR escaping EE_FS_BOUNDARY must fail closed"
    );
}

#[test]
fn retired_config_keys_fail_closed_with_actionable_migration_hints() {
    let cases = [
        (
            "storage.jsonl_export",
            "[storage]\njsonl_export = true\n",
            "ee export",
        ),
        (
            "runtime.daemon",
            "[runtime]\ndaemon = true\n",
            "ee daemon start",
        ),
        (
            "curation.decay_half_life_days",
            "[curation]\ndecay_half_life_days = 60\n",
            "[learn.decay]",
        ),
        (
            "trust.default_class",
            "[trust]\ndefault_class = \"agent_assertion\"\n",
            "ADR 0009",
        ),
    ];
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().join("ws");
    fs::create_dir_all(workspace.join(".ee")).unwrap();
    let options = ConfigSurfaceOptions {
        workspace_root: workspace,
        config_path: None,
    };
    for (key, toml_text, expected_hint) in cases {
        let parse_err = crate::config::ConfigFile::parse(toml_text).unwrap_err();
        match parse_err {
            crate::config::ConfigParseError::RetiredKey {
                key: found,
                migration,
            } => {
                assert_eq!(found, key);
                assert!(
                    migration.contains(expected_hint),
                    "{key} migration hint `{migration}` must mention `{expected_hint}`"
                );
            }
            other => panic!("expected RetiredKey for {key}, got {other:?}"),
        }
        let get_err = get_config(&options, key).unwrap_err();
        assert!(
            matches!(
                get_err,
                ConfigSurfaceError::RetiredKey {
                    key: ref found,
                    migration
                } if found == key && migration.contains(expected_hint)
            ),
            "get_config({key}) must return RetiredKey with hint `{expected_hint}`, got {get_err:?}"
        );
        let set_err = set_config(&options, key, "true", true).unwrap_err();
        assert!(
            matches!(
                set_err,
                ConfigSurfaceError::RetiredKey {
                    key: ref found,
                    migration
                } if found == key && migration.contains(expected_hint)
            ),
            "set_config({key}) must return RetiredKey with hint `{expected_hint}`, got {set_err:?}"
        );
    }
}
