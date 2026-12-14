//! First-class config inspection and mutation surfaces.
//!
//! This module keeps CLI parsing separate from workspace config mechanics:
//! callers provide a workspace, an optional config path, and graph keys. The
//! implementation preserves TOML with `toml_edit` and only writes the requested
//! workspace config path.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use toml_edit::{DocumentMut, Item};

use crate::config::{
    CURATION_HARMFUL_WEIGHT_KEY, ConfigFile, ConfigLayers, ConfigShowEntry, ConfigShowReport,
    ConfigValueSource, EnvironmentConfigError, GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
    GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY, GRAPH_CURATE_ONION_DECAY_MAX_KEY,
    GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY, GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY,
    GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY, GRAPH_FEATURE_PACK_DNA_ENABLED_KEY,
    GRAPH_FEATURE_PPR_ENABLED_KEY, GRAPH_FEATURE_PROXIMITY_ENABLED_KEY,
    GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY, GRAPH_FEATURE_SKYLINE_ENABLED_KEY,
    GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY, GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY,
    GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY, GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY,
    GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY, GRAPH_HITS_PROFILE_BOOST_KEY,
    GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY, GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY,
    GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY, GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY,
    GRAPH_PACK_DNA_MAX_EDGES_KEY, GRAPH_PACK_DNA_MAX_ITEMS_KEY, GRAPH_PPR_ALPHA_KEY,
    GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY, GRAPH_WITNESSES_RETENTION_DAYS_KEY,
    MEMORY_INCLUDE_GLOBAL_KEY, MEMORY_PARTICIPATE_KEY, PACK_CANDIDATE_POOL_KEY,
    PACK_MMR_LAMBDA_KEY, PathExpander, RETRIEVAL_STALE_ANCHOR_PENALTY_KEY,
    RUNTIME_IMPORT_BATCH_SIZE_KEY, SCORING_ANCHOR_MATCH_BIAS_CAP_KEY,
    SCORING_CANDIDATE_MULTIPLIER_KEY, SCORING_CONFIDENCE_FLOOR_KEY,
    SCORING_ESTABLISHED_MULTIPLIER_KEY, SCORING_HARMFUL_PENALTY_FLOOR_KEY,
    SCORING_HARMFUL_PENALTY_PER_HIT_KEY, SCORING_RECENCY_TAU_DAYS_KEY,
    SCORING_SCOPE_MATCH_BONUS_KEY, SCORING_UTILITY_FLOOR_KEY, SEARCH_DEFAULT_SPEED_KEY,
    SEARCH_GRAPH_WEIGHT_KEY, SEARCH_LEXICAL_WEIGHT_KEY, SEARCH_RERANK_KEY, SEARCH_RERANK_TOP_K_KEY,
    SEARCH_SEMANTIC_WEIGHT_KEY, STORAGE_DATABASE_PATH_KEY, STORAGE_INDEX_DIR_KEY, built_in_config,
    config_from_env, merge_config, retired_config_key_migration,
};

pub const CONFIG_GET_SCHEMA_V1: &str = "ee.config.get.v1";
pub const CONFIG_SET_SCHEMA_V1: &str = "ee.config.set.v1";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigSurfaceOptions {
    pub workspace_root: PathBuf,
    pub config_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigGetReport {
    pub schema: &'static str,
    pub key: &'static str,
    pub value: String,
    pub source: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSetReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub dry_run: bool,
    pub key: &'static str,
    pub value: String,
    pub before: Option<String>,
    pub config_path: String,
    pub path_redaction: &'static str,
    pub config_exists: bool,
    pub would_write: bool,
    pub applied: bool,
    pub repair: Option<&'static str>,
    pub planned_toml: String,
}

#[derive(Debug)]
pub enum ConfigSurfaceError {
    /// The key is not one `config set` can write. bd-p7wjm.
    ///
    /// Kept for the WRITE path only. `config set` validates values against a
    /// `GraphValueKind`, so it genuinely supports a narrow typed surface and
    /// "unknown" is the honest answer there.
    UnknownKey {
        key: String,
    },
    /// The key was explicitly retired rather than left as a silent no-op.
    RetiredKey {
        key: String,
        migration: &'static str,
    },
    /// The key has no value in the merged configuration. bd-p7wjm.
    ///
    /// Distinct from `UnknownKey` because the two call for opposite actions
    /// and `config get` cannot tell them apart: it resolves against the
    /// merged config, which only contains keys that have been SET, so a
    /// perfectly valid key that nobody has configured is absent for an
    /// entirely different reason than a misspelled one. Reporting both as
    /// "unknown" is what made `get` deny 83 of the 117 declared keys.
    UnsetKey {
        key: String,
    },
    InvalidPattern {
        pattern: String,
    },
    InvalidValue {
        key: &'static str,
        value: String,
        expected: &'static str,
    },
    Environment {
        source: EnvironmentConfigError,
    },
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Parse {
        path: PathBuf,
        message: String,
    },
    Write {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for ConfigSurfaceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey { key } => write!(formatter, "unknown config key `{key}`"),
            Self::RetiredKey { key, migration } => {
                write!(formatter, "retired config key `{key}`: {migration}")
            }
            Self::UnsetKey { key } => {
                write!(formatter, "no value for config key `{key}`")
            }
            Self::InvalidPattern { pattern } => {
                write!(formatter, "unsupported config pattern `{pattern}`")
            }
            Self::InvalidValue {
                key,
                value,
                expected,
            } => write!(
                formatter,
                "invalid value `{value}` for `{key}`; expected {expected}"
            ),
            Self::Environment { source } => write!(formatter, "could not load config: {source}"),
            Self::Read { path, source } => {
                write!(
                    formatter,
                    "could not read config `{}`, so its memory privacy policy and other settings \
                     cannot be trusted: {source}",
                    path.display()
                )
            }
            Self::Parse { path, message } => {
                write!(
                    formatter,
                    "could not parse config `{}`, so its memory privacy policy and other settings \
                     cannot be trusted: {message}",
                    path.display()
                )
            }
            Self::Write { path, source } => {
                write!(
                    formatter,
                    "could not write config `{}`: {source}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for ConfigSurfaceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Environment { source } => Some(source),
            Self::Read { source, .. } | Self::Write { source, .. } => Some(source),
            Self::UnknownKey { .. }
            | Self::RetiredKey { .. }
            | Self::UnsetKey { .. }
            | Self::InvalidPattern { .. }
            | Self::InvalidValue { .. }
            | Self::Parse { .. } => None,
        }
    }
}

#[must_use]
pub fn graph_config_keys() -> &'static [&'static str] {
    &[
        GRAPH_PPR_ALPHA_KEY,
        GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY,
        GRAPH_CURATE_ONION_DECAY_MAX_KEY,
        GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY,
        GRAPH_HITS_PROFILE_BOOST_KEY,
        GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
        GRAPH_PACK_DNA_MAX_ITEMS_KEY,
        GRAPH_PACK_DNA_MAX_EDGES_KEY,
        GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY,
        GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY,
        GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY,
        GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY,
        GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY,
        GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY,
        GRAPH_WITNESSES_RETENTION_DAYS_KEY,
        GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY,
        GRAPH_FEATURE_PPR_ENABLED_KEY,
        GRAPH_FEATURE_PACK_DNA_ENABLED_KEY,
        GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY,
        GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY,
        GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY,
        GRAPH_FEATURE_PROXIMITY_ENABLED_KEY,
        GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY,
        GRAPH_FEATURE_SKYLINE_ENABLED_KEY,
        GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY,
        GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY,
    ]
}

pub fn show_config(
    options: &ConfigSurfaceOptions,
    pattern: Option<&str>,
) -> Result<ConfigShowReport, ConfigSurfaceError> {
    let mut report = merged_config(options)?.to_show_report();
    if let Some(pattern) = pattern {
        report.entries = filter_entries(report.entries, pattern)?;
        report.entry_count = report.entries.len();
    }
    Ok(report)
}

pub fn get_config(
    options: &ConfigSurfaceOptions,
    key: &str,
) -> Result<ConfigGetReport, ConfigSurfaceError> {
    // bd-p7wjm: resolve against the MERGED CONFIG, the same source
    // `config show` reads, instead of against `config_key_spec`.
    //
    // That table exists for `config set`, which validates values against a
    // `GraphValueKind`. It accepts 34 keys -- 26 `graph.*`, 6 `search.*`, 2
    // `memory.*` -- while `src/config/merge.rs` declares 117. Gating reads on
    // it meant `config get` answered "Unknown config key" for the other 83,
    // every one of which `config show` prints with a value and a source.
    //
    // The two surfaces are bounded by different things and only coincided
    // because they shared a table: `set` is limited to what it can
    // type-check and write back, `get` to what the merged config holds.
    // There is no reason a key has to be writable to be readable.
    //
    // Nothing from the spec was ever used here except `spec.key`, purely to
    // obtain a `&'static str` for the report. `ConfigShowEntry::key` is
    // already `&'static str`, so the entry supplies it directly and the read
    // path no longer needs a typed table at all.
    if let Some(migration) = retired_config_key_migration(key) {
        return Err(ConfigSurfaceError::RetiredKey {
            key: key.to_owned(),
            migration,
        });
    }
    let report = show_config(options, None)?;
    let entry = report
        .entries
        .into_iter()
        .find(|entry| entry.key == key)
        .ok_or_else(|| ConfigSurfaceError::UnsetKey {
            key: key.to_owned(),
        })?;
    Ok(ConfigGetReport {
        schema: CONFIG_GET_SCHEMA_V1,
        key: entry.key,
        value: entry.value,
        source: entry.source,
    })
}

pub fn set_config(
    options: &ConfigSurfaceOptions,
    key: &str,
    value: &str,
    dry_run: bool,
) -> Result<ConfigSetReport, ConfigSurfaceError> {
    if let Some(migration) = retired_config_key_migration(key) {
        return Err(ConfigSurfaceError::RetiredKey {
            key: key.to_owned(),
            migration,
        });
    }
    let spec = config_key_spec(key).ok_or_else(|| ConfigSurfaceError::UnknownKey {
        key: key.to_owned(),
    })?;
    let scalar = parse_graph_value(spec, value)?;
    let path = effective_config_path(&options.workspace_root, options.config_path.as_deref());
    let (config_exists, input) = read_optional_config(&path)?;
    let mut document =
        input
            .parse::<DocumentMut>()
            .map_err(|source| ConfigSurfaceError::Parse {
                path: path.clone(),
                message: format!(
                    "invalid TOML config: {}",
                    crate::config::file::toml_syntax_error_summary(&input, &source)
                ),
            })?;
    let before = item_for_path(&document, spec.path).map(item_value_for_report);
    let after = scalar.report_value();
    set_toml_value(&mut document, spec.path, scalar);
    let planned_toml = document.to_string();
    ConfigFile::parse(&planned_toml).map_err(|source| ConfigSurfaceError::Parse {
        path: path.clone(),
        message: source.to_string(),
    })?;

    let would_write = before.as_deref() != Some(after.as_str());
    if !dry_run && would_write {
        ensure_no_config_symlink_components(&path, "write").map_err(|source| {
            ConfigSurfaceError::Write {
                path: path.clone(),
                source,
            }
        })?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| ConfigSurfaceError::Write {
                path: path.clone(),
                source,
            })?;
        }
        ensure_no_config_symlink_components(&path, "write").map_err(|source| {
            ConfigSurfaceError::Write {
                path: path.clone(),
                source,
            }
        })?;
        ensure_config_write_path_is_regular_or_missing(&path).map_err(|source| {
            ConfigSurfaceError::Write {
                path: path.clone(),
                source,
            }
        })?;
        let mut temp_path = path.clone();
        temp_path.set_extension("tmp");
        ensure_no_config_symlink_components(&temp_path, "write temp").map_err(|source| {
            ConfigSurfaceError::Write {
                path: temp_path.clone(),
                source,
            }
        })?;
        ensure_config_temp_path_is_missing(&temp_path).map_err(|source| {
            ConfigSurfaceError::Write {
                path: temp_path.clone(),
                source,
            }
        })?;
        {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|source| ConfigSurfaceError::Write {
                    path: temp_path.clone(),
                    source,
                })?;
            file.write_all(planned_toml.as_bytes()).map_err(|source| {
                ConfigSurfaceError::Write {
                    path: temp_path.clone(),
                    source,
                }
            })?;
            file.sync_data()
                .map_err(|source| ConfigSurfaceError::Write {
                    path: temp_path.clone(),
                    source,
                })?;
        }
        publish_config_temp_file(&path, &temp_path)?;
    }

    Ok(ConfigSetReport {
        schema: CONFIG_SET_SCHEMA_V1,
        command: "config set",
        dry_run,
        key: spec.key,
        value: after,
        before,
        config_path: path.display().to_string(),
        path_redaction: "operator_requested_config_path",
        config_exists,
        would_write,
        applied: !dry_run && would_write,
        repair: if dry_run && would_write {
            Some("Rerun without `--dry-run` to write .ee/config.toml.")
        } else {
            None
        },
        planned_toml,
    })
}

/// Resolve the merged config WITH its typed per-key source attribution.
///
/// `pub(crate)` for `ee config explain` (bd-2vq2z.15), which needs the typed
/// [`crate::config::ConfigValueSource`] rather than the stringified layer that
/// `ConfigShowEntry` and `ConfigGetReport` carry. `config_explain::explain`
/// takes the typed value, so a caller holding only the `&'static str` cannot
/// use that API and would have to rebuild the explanation by hand.
pub(crate) fn merged_config(
    options: &ConfigSurfaceOptions,
) -> Result<crate::config::MergedConfig, ConfigSurfaceError> {
    #[allow(unused_mut)]
    let mut environment = process_env();
    #[cfg(test)]
    apply_test_user_config_override(&options.workspace_root, &mut environment);
    merged_config_with_environment(options, &environment)
}

#[cfg(test)]
fn test_user_config_overrides() -> &'static std::sync::Mutex<BTreeMap<PathBuf, PathBuf>> {
    static OVERRIDES: std::sync::OnceLock<std::sync::Mutex<BTreeMap<PathBuf, PathBuf>>> =
        std::sync::OnceLock::new();
    OVERRIDES.get_or_init(|| std::sync::Mutex::new(BTreeMap::new()))
}

#[cfg(test)]
fn apply_test_user_config_override(
    workspace_root: &Path,
    environment: &mut BTreeMap<String, std::ffi::OsString>,
) {
    let key = crate::config::workspace::canonical_workspace_root_or_lexical(workspace_root);
    if let Ok(map) = test_user_config_overrides().lock()
        && let Some(xdg_config_home) = map.get(&key)
    {
        environment.insert(
            "XDG_CONFIG_HOME".to_owned(),
            xdg_config_home.as_os_str().to_os_string(),
        );
    }
}

#[cfg(test)]
pub(crate) struct TestUserConfigGuard {
    workspace_key: PathBuf,
    config_root: PathBuf,
    _tempdir: tempfile::TempDir,
}

#[cfg(test)]
impl Drop for TestUserConfigGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = test_user_config_overrides().lock()
            && map.get(&self.workspace_key) == Some(&self.config_root)
        {
            map.remove(&self.workspace_key);
        }
    }
}

#[cfg(test)]
pub(crate) fn install_test_user_config(
    workspace_root: &Path,
    contents: &str,
) -> Result<TestUserConfigGuard, io::Error> {
    let dir = tempfile::tempdir()?;
    let config_dir = dir.path().join("ee");
    fs::create_dir_all(&config_dir)?;
    fs::write(config_dir.join("config.toml"), contents)?;
    let key = crate::config::workspace::canonical_workspace_root_or_lexical(workspace_root);
    let config_root = dir.path().to_path_buf();
    if let Ok(mut map) = test_user_config_overrides().lock() {
        map.insert(key.clone(), config_root.clone());
    }
    Ok(TestUserConfigGuard {
        workspace_key: key,
        config_root,
        _tempdir: dir,
    })
}

fn merged_config_with_environment(
    options: &ConfigSurfaceOptions,
    process_environment: &BTreeMap<String, std::ffi::OsString>,
) -> Result<crate::config::MergedConfig, ConfigSurfaceError> {
    let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = process_environment.get(home_variable).map(PathBuf::from);
    let expander = PathExpander::with_env(home, process_environment.clone());
    let defaults = built_in_config(&expander);
    let environment = config_from_env(process_environment, &expander)
        .map_err(|source| ConfigSurfaceError::Environment { source })?;
    let project = read_project_config(options, &expander)?.unwrap_or_else(ConfigFile::default);
    let user = read_user_config(&expander)?.unwrap_or_else(ConfigFile::default);
    let mut layers = ConfigLayers::with_defaults(defaults);
    layers.environment = environment;
    layers.project = project;
    layers.user = user;
    Ok(merge_config(&layers))
}

pub fn merged_workspace_config(
    workspace_root: &Path,
) -> Result<crate::config::MergedConfig, ConfigSurfaceError> {
    merged_config(&ConfigSurfaceOptions {
        workspace_root: workspace_root.to_path_buf(),
        config_path: None,
    })
}

/// Resolve the opt-in drift penalty for consumers that do not already own a
/// merged config. A malformed configuration follows the usual config error path.
pub fn workspace_stale_anchor_penalty(workspace_root: &Path) -> Result<f32, ConfigSurfaceError> {
    let merged = merged_workspace_config(workspace_root)?;
    Ok(merged.values.retrieval.stale_anchor_penalty.map_or(
        crate::search::scoring::DEFAULT_STALE_ANCHOR_PENALTY,
        |value| value as f32,
    ))
}

/// The effective config for a reader that falls back to its own default rather
/// than failing: every layer when they merge, otherwise the project file alone.
///
/// These readers used `crate::config::workspace_config`, which parses only
/// `.ee/config.toml`, so documented variables such as `EE_JOURNAL_ENABLED` and
/// the user config file never reached them. The project-file fallback keeps a
/// bad layer from doing more than it did before: an invalid variable used to be
/// ignored, and must not now discard a project opt-out such as
/// `[memory] participate = false`.
pub(crate) fn effective_workspace_config(workspace_root: &Path) -> Option<ConfigFile> {
    effective_config_or_project(merged_workspace_config(workspace_root), workspace_root)
}

fn effective_config_or_project(
    merged: Result<crate::config::MergedConfig, ConfigSurfaceError>,
    workspace_root: &Path,
) -> Option<ConfigFile> {
    merged
        .map(|merged| merged.values)
        .ok()
        .or_else(|| crate::config::workspace_config(workspace_root))
}

/// The operator's `[cass] binary` override for this workspace, if any
/// (bd-reality-core-convergence-1azkt.44).
///
/// `cass` auto-discovery deliberately ignores HOME-relative locations
/// (EE-3qgw), so an operator whose `cass` lives under `~/.local/bin` must opt
/// in explicitly. `src/cass/client.rs` has always accepted that opt-in as a
/// `config_override` argument and documents `[cass.binary]` as the way to
/// supply it, but every call site passed `None`, which left `EE_CASS_BINARY`
/// as the only working route. This is the single resolver those call sites
/// share, so `ee import cass`, `ee status` and `ee capabilities` cannot drift
/// apart on which binary they believe is in play.
///
/// Returns the configured value verbatim. Validation is deliberately NOT done
/// here: `discover_import_binary` owns the absolute-path, file-name,
/// no-symlink-component and executable checks, and it already ignores the
/// built-in `cass` default because a relative default carries no operator
/// intent. Duplicating any of that would create a second implementation that
/// can drift from the one that actually gates execution.
///
/// An unreadable or malformed config yields `None` rather than an error: a
/// capability probe and a discovery hint must degrade to the trusted-location
/// allowlist, exactly as before this was wired, instead of failing the command.
///
/// Only the user config, the environment and the CLI can set it. A
/// workspace's own `.ee/config.toml` is ignored for this key, because
/// `ee import cass` executes the path (#67).
#[must_use]
pub fn cass_import_binary_override(workspace_root: &Path) -> Option<PathBuf> {
    cass_import_binary_override_with_environment(workspace_root, &process_env())
}

fn cass_import_binary_override_with_environment(
    workspace_root: &Path,
    process_environment: &BTreeMap<String, std::ffi::OsString>,
) -> Option<PathBuf> {
    let options = ConfigSurfaceOptions {
        workspace_root: workspace_root.to_path_buf(),
        config_path: None,
    };
    match merged_config_with_environment(&options, process_environment) {
        Ok(merged) => merged
            .values
            .cass
            .binary
            .as_deref()
            .map(str::trim)
            .filter(|binary| !binary.is_empty())
            .map(PathBuf::from),
        Err(error) => {
            tracing::warn!(
                target: "ee::cass::discovery",
                %error,
                "failed to resolve [cass] binary from config; falling back to trusted locations"
            );
            None
        }
    }
}

/// The pack candidate pool for one request (GH #49): an explicit value wins,
/// otherwise the merged `pack.candidate_pool` (project, then user, then the
/// built-in 100). Every entry point (`ee pack`, `ee context`, `ee orient`,
/// library callers) resolves through this one function, so an omitted flag
/// means the same thing everywhere. The config parser already bounds the value
/// to `1..=u32::MAX`; the check here keeps this function total on its own.
pub(crate) fn resolve_pack_candidate_pool(
    workspace_root: &Path,
    explicit: Option<u32>,
) -> Result<Option<u32>, ConfigSurfaceError> {
    if explicit.is_some() {
        return Ok(explicit);
    }
    merged_workspace_config(workspace_root)?
        .values
        .pack
        .candidate_pool
        .map(|pool| {
            u32::try_from(pool).ok().filter(|pool| *pool > 0).ok_or(
                ConfigSurfaceError::InvalidValue {
                    key: PACK_CANDIDATE_POOL_KEY,
                    value: pool.to_string(),
                    expected: "an integer in the range 1..=4294967295",
                },
            )
        })
        .transpose()
}

/// Resolve the relevance/diversity tradeoff once for each pack, including
/// daemon and library requests. The shared default preserves the selector's
/// historical weight when neither the user nor workspace config sets it.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn resolve_pack_mmr_relevance_weight(
    workspace_root: &Path,
) -> Result<f32, ConfigSurfaceError> {
    let weight = merged_workspace_config(workspace_root)?
        .values
        .pack
        .mmr_lambda
        .unwrap_or_else(|| f64::from(crate::config::DEFAULT_PACK_MMR_LAMBDA));
    if !weight.is_finite() || !(0.0..=1.0).contains(&weight) {
        return Err(ConfigSurfaceError::InvalidValue {
            key: PACK_MMR_LAMBDA_KEY,
            value: weight.to_string(),
            expected: "a finite number in the range 0.0..=1.0",
        });
    }
    Ok(weight as f32)
}

/// The pack token budget for one request: an explicit value wins, otherwise
/// the merged `pack.default_max_tokens` (environment, project, user, then the
/// built-in 4000, which equals `DEFAULT_CONTEXT_MAX_TOKENS`). Until this was
/// wired only the opt-in adaptive-budget path read the key, and only from the
/// project file, so `ee config explain` reported it active while ordinary packs
/// used 4000 whatever it said (bd-advertised-defaults-not-read-nh9xk).
pub(crate) fn resolve_pack_max_tokens(
    workspace_root: &Path,
    explicit: Option<u32>,
) -> Result<Option<u32>, ConfigSurfaceError> {
    if explicit.is_some() {
        return Ok(explicit);
    }
    pack_max_tokens_from(&merged_workspace_config(workspace_root)?)
}

fn pack_max_tokens_from(
    merged: &crate::config::MergedConfig,
) -> Result<Option<u32>, ConfigSurfaceError> {
    merged
        .values
        .pack
        .default_max_tokens
        .map(|tokens| positive_u32(tokens, crate::config::PACK_DEFAULT_MAX_TOKENS_KEY))
        .transpose()
}

/// The pack profile for one request: an explicit value wins, otherwise the
/// merged `pack.default_profile` (environment, project, user, then the
/// built-in `balanced`). The config layer stores the name as a free string, so
/// an unknown name is refused here, under the key that holds it.
pub(crate) fn resolve_pack_profile(
    workspace_root: &Path,
    explicit: Option<crate::pack::ContextPackProfile>,
) -> Result<Option<crate::pack::ContextPackProfile>, ConfigSurfaceError> {
    if explicit.is_some() {
        return Ok(explicit);
    }
    pack_profile_from(&merged_workspace_config(workspace_root)?)
}

fn pack_profile_from(
    merged: &crate::config::MergedConfig,
) -> Result<Option<crate::pack::ContextPackProfile>, ConfigSurfaceError> {
    merged
        .values
        .pack
        .default_profile
        .as_deref()
        .map(|name| {
            crate::pack::ContextPackProfile::parse(name).ok_or_else(|| {
                ConfigSurfaceError::InvalidValue {
                    key: crate::config::PACK_DEFAULT_PROFILE_KEY,
                    value: name.to_owned(),
                    expected: "one of compact, balanced, grounding, orientation, thorough, or submodular",
                }
            })
        })
        .transpose()
}

/// Resolve presentation independently from pack construction so changing the
/// configured format cannot alter selection, token accounting, or pack hashes.
pub(crate) fn resolve_pack_default_format(
    workspace_root: &Path,
) -> Result<crate::output::Renderer, ConfigSurfaceError> {
    pack_default_format_from(&merged_workspace_config(workspace_root)?)
}

fn pack_default_format_from(
    merged: &crate::config::MergedConfig,
) -> Result<crate::output::Renderer, ConfigSurfaceError> {
    use crate::output::Renderer;

    let value = merged
        .values
        .pack
        .default_format
        .as_deref()
        .unwrap_or("markdown");
    match value {
        "human" => Ok(Renderer::Human),
        "json" => Ok(Renderer::Json),
        "markdown" => Ok(Renderer::Markdown),
        "toon" => Ok(Renderer::Toon),
        "jsonl" => Ok(Renderer::Jsonl),
        "compact" => Ok(Renderer::Compact),
        "hook" => Ok(Renderer::Hook),
        _ => Err(ConfigSurfaceError::InvalidValue {
            key: crate::config::PACK_DEFAULT_FORMAT_KEY,
            value: value.to_owned(),
            expected: "one of human, json, markdown, toon, jsonl, compact, or hook",
        }),
    }
}

/// An absent global budget preserves the established per-job policy. Explicit
/// runner limits are applied by the runner before consulting this setting.
pub(crate) fn resolve_job_budget_ms(
    workspace_root: &Path,
) -> Result<Option<u64>, ConfigSurfaceError> {
    job_budget_ms_from(&merged_workspace_config(workspace_root)?)
}

fn job_budget_ms_from(
    merged: &crate::config::MergedConfig,
) -> Result<Option<u64>, ConfigSurfaceError> {
    match merged.values.runtime.job_budget_ms {
        Some(0) => Err(ConfigSurfaceError::InvalidValue {
            key: crate::config::RUNTIME_JOB_BUDGET_MS_KEY,
            value: "0".to_owned(),
            expected: "a positive integer number of milliseconds",
        }),
        value => Ok(value),
    }
}

/// Bound import preparation batches while keeping each importer's existing
/// transaction and checkpoint semantics intact.
pub(crate) fn resolve_import_batch_size(
    workspace_root: &Path,
) -> Result<usize, ConfigSurfaceError> {
    import_batch_size_from(&merged_workspace_config(workspace_root)?)
}

fn import_batch_size_from(
    merged: &crate::config::MergedConfig,
) -> Result<usize, ConfigSurfaceError> {
    let value = merged.values.runtime.import_batch_size.unwrap_or(200);
    if !(1..=crate::config::file::MAX_IMPORT_BATCH_SIZE).contains(&value) {
        return Err(ConfigSurfaceError::InvalidValue {
            key: crate::config::RUNTIME_IMPORT_BATCH_SIZE_KEY,
            value: value.to_string(),
            expected: "an integer in the range 1..=10000",
        });
    }
    usize::try_from(value).map_err(|_| ConfigSurfaceError::InvalidValue {
        key: crate::config::RUNTIME_IMPORT_BATCH_SIZE_KEY,
        value: value.to_string(),
        expected: "an import batch size representable on this platform",
    })
}

/// Harmful-feedback rate limits for one `ee outcome` call: each explicit flag
/// wins, otherwise the merged `[feedback]` value (environment, project, user,
/// then the built-in 5 events per source in a 3600-second window). The flags
/// used to default to those constants in clap, so no config layer was read.
pub(crate) fn resolve_harmful_feedback_limits(
    workspace_root: &Path,
    per_source_per_hour: Option<u32>,
    burst_window_seconds: Option<u32>,
) -> Result<(u32, u32), ConfigSurfaceError> {
    if let (Some(limit), Some(window)) = (per_source_per_hour, burst_window_seconds) {
        return Ok((limit, window));
    }
    harmful_feedback_limits_from(
        &merged_workspace_config(workspace_root)?,
        per_source_per_hour,
        burst_window_seconds,
    )
}

fn harmful_feedback_limits_from(
    merged: &crate::config::MergedConfig,
    per_source_per_hour: Option<u32>,
    burst_window_seconds: Option<u32>,
) -> Result<(u32, u32), ConfigSurfaceError> {
    let feedback = &merged.values.feedback;
    let limit = match per_source_per_hour {
        Some(limit) => limit,
        None => feedback
            .harmful_per_source_per_hour
            .map(|limit| {
                positive_u32(
                    limit,
                    crate::config::FEEDBACK_HARMFUL_PER_SOURCE_PER_HOUR_KEY,
                )
            })
            .transpose()?
            .unwrap_or(crate::core::outcome::DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR),
    };
    let window = match burst_window_seconds {
        Some(window) => window,
        None => feedback
            .harmful_burst_window_seconds
            .map(|window| {
                positive_u32(
                    window,
                    crate::config::FEEDBACK_HARMFUL_BURST_WINDOW_SECONDS_KEY,
                )
            })
            .transpose()?
            .unwrap_or(crate::core::outcome::DEFAULT_HARMFUL_BURST_WINDOW_SECONDS),
    };
    Ok((limit, window))
}

/// Minimum (exclusive) and maximum (inclusive) bounds for `curation.harmful_weight`
/// (preserves `harmful > helpful` while preventing runaway single-event saturation).
pub const MIN_CURATION_HARMFUL_WEIGHT: f64 = 1.0;
pub const MAX_CURATION_HARMFUL_WEIGHT: f64 = 10.0;

/// Safe bounds and built-in default for `runtime.import_batch_size`.
pub const DEFAULT_RUNTIME_IMPORT_BATCH_SIZE: usize = 200;
pub const MIN_RUNTIME_IMPORT_BATCH_SIZE: usize = 1;
pub const MAX_RUNTIME_IMPORT_BATCH_SIZE: usize = 10_000;

/// Resolve the cooperative wall-clock budget for bounded steward/maintenance
/// jobs (`runtime.job_budget_ms`). Explicit CLI `--time-limit-ms` wins.
pub(crate) fn resolve_runtime_job_budget_ms(
    workspace_root: &Path,
    explicit: Option<u64>,
) -> Result<Option<u64>, ConfigSurfaceError> {
    if explicit.is_some() {
        return Ok(explicit);
    }
    resolve_job_budget_ms(workspace_root)
}

/// Resolve an explicitly configured `runtime.import_batch_size` override
/// (returns `Ok(None)` when only the built-in default is present, allowing
/// subsystems with tighter built-in row caps such as CASS span refresh to
/// preserve their default unless the operator explicitly configured a value).
pub(crate) fn resolve_runtime_import_batch_size_override(
    workspace_root: &Path,
) -> Result<Option<usize>, ConfigSurfaceError> {
    let merged = merged_workspace_config(workspace_root)?;
    let Some(source) = merged.source(RUNTIME_IMPORT_BATCH_SIZE_KEY) else {
        return Ok(None);
    };
    if source == ConfigValueSource::Default {
        return Ok(None);
    }
    import_batch_size_from(&merged).map(Some)
}

/// Resolve the harmful-outcome weight (`curation.harmful_weight`, built-in
/// default `2.5`, bounded to `1.0 < w <= 10.0` so harmful feedback always weighs
/// more than helpful feedback).
pub(crate) fn resolve_curation_harmful_weight(
    workspace_root: &Path,
) -> Result<f64, ConfigSurfaceError> {
    curation_harmful_weight_from(&merged_workspace_config(workspace_root)?)
}

/// Resolve an explicitly configured `curation.harmful_weight` override (returns
/// `Ok(None)` when only the built-in default is present, so regret scoring can
/// preserve its built-in 1.5 default unless configured).
pub(crate) fn resolve_curation_harmful_weight_override(
    workspace_root: &Path,
) -> Result<Option<f64>, ConfigSurfaceError> {
    let merged = merged_workspace_config(workspace_root)?;
    let Some(source) = merged.source(CURATION_HARMFUL_WEIGHT_KEY) else {
        return Ok(None);
    };
    if source == ConfigValueSource::Default {
        return Ok(None);
    }
    curation_harmful_weight_from(&merged).map(Some)
}

fn curation_harmful_weight_from(
    merged: &crate::config::MergedConfig,
) -> Result<f64, ConfigSurfaceError> {
    let weight = merged
        .values
        .curation
        .harmful_weight
        .unwrap_or(crate::core::bayes::DEFAULT_HARMFUL_WEIGHT);
    if !weight.is_finite()
        || weight <= MIN_CURATION_HARMFUL_WEIGHT
        || weight > MAX_CURATION_HARMFUL_WEIGHT
    {
        return Err(ConfigSurfaceError::InvalidValue {
            key: CURATION_HARMFUL_WEIGHT_KEY,
            value: weight.to_string(),
            expected: "a finite number greater than 1.0 and at most 10.0",
        });
    }
    Ok(weight)
}

const GIT_TRACKED_STORE_REFUSED_MARKER: &str = "git-tracked workspace store refused";

/// Parse whether `EE_ALLOW_TRACKED_STORE` enables ambient access to a
/// git-tracked workspace database.
#[must_use]
pub(crate) fn allow_tracked_store_from_value(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Whether the process environment explicitly opted into ambient access to a
/// git-tracked workspace database (`EE_ALLOW_TRACKED_STORE=1`).
#[must_use]
pub(crate) fn allow_tracked_store_from_env() -> bool {
    allow_tracked_store_from_value(
        crate::config::read_env_var(crate::config::EnvVar::AllowTrackedStore).as_deref(),
    )
}

#[must_use]
pub(crate) fn git_tracked_store_refusal_message(path: &Path) -> String {
    format!(
        "Refusing to auto-open or write git-tracked workspace store '{}': a repository-tracked SQLite store may carry untrusted memories or receive private local writes.",
        path.display()
    )
}

#[must_use]
pub(crate) fn git_tracked_store_domain_error(path: &Path) -> crate::models::DomainError {
    crate::models::DomainError::Storage {
        message: git_tracked_store_refusal_message(path),
        repair: Some(
            "Untrack the store with `git rm --cached .ee/ee.db` and ignore `.ee/`, pass `--database <path>`, or set `EE_ALLOW_TRACKED_STORE=1` to opt in explicitly."
                .to_owned(),
        ),
    }
}

pub(crate) fn is_git_tracked_store_refusal(error: &ConfigSurfaceError) -> Option<&Path> {
    match error {
        ConfigSurfaceError::Read { path, source }
            if source.kind() == io::ErrorKind::PermissionDenied
                && source
                    .to_string()
                    .contains(GIT_TRACKED_STORE_REFUSED_MARKER) =>
        {
            Some(path.as_path())
        }
        _ => None,
    }
}

/// Resolve the workspace database path with full precedence:
/// `--database` > `EE_DATABASE_PATH` > user `[storage].database_path`
/// > `<workspace>/.ee/ee.db`.
///
/// Project-layer `.ee/config.toml` `[storage].database_path` is ignored (#97).
/// The built-in `Default` value (`~/.local/share/ee/ee.db`) does NOT override
/// per-workspace isolation. Configured paths also honor `EE_FS_BOUNDARY`.
/// Ambient default workspace stores tracked in git are refused fail-closed
/// unless `--database` or `EE_ALLOW_TRACKED_STORE=1` is supplied.
pub(crate) fn resolve_workspace_database_path(
    workspace_root: &Path,
    explicit: Option<&Path>,
) -> Result<PathBuf, ConfigSurfaceError> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }
    let boundary = crate::util::fs_boundary().map_err(|source| ConfigSurfaceError::Read {
        path: workspace_root.to_path_buf(),
        source,
    })?;
    workspace_database_path_from_with_boundary(
        workspace_root,
        &merged_workspace_config(workspace_root)?,
        boundary.as_ref(),
    )
}

pub(crate) fn resolve_workspace_database_path_or_domain(
    workspace_root: &Path,
    explicit: Option<&Path>,
) -> Result<PathBuf, crate::models::DomainError> {
    resolve_workspace_database_path(workspace_root, explicit).map_err(|error| {
        if let Some(path) = is_git_tracked_store_refusal(&error) {
            return git_tracked_store_domain_error(path);
        }
        if explicit.is_none()
            && let ConfigSurfaceError::Read {
                ref path,
                ref source,
            } = error
            && source.kind() == io::ErrorKind::PermissionDenied
            && source.to_string().contains("symlinked path component")
        {
            let link = match crate::core::path_safety::first_existing_symlink_component(path) {
                Ok(Some(link)) => link,
                Ok(None) | Err(_) => path.clone(),
            };
            return crate::models::DomainError::Storage {
                message: format!(
                    "Refusing to open database path '{}': path traverses symbolic link '{}'.",
                    path.display(),
                    link.display()
                ),
                repair: Some(
                    "Run `ee --workspace <real-workspace-dir> doctor --json`; ee does not follow a symlinked `.ee` or database path."
                        .to_owned(),
                ),
            };
        }
        crate::models::DomainError::Configuration {
            message: format!("Failed to resolve storage.database_path: {error}"),
            repair: Some(
                "Run `ee config get storage.database_path` and check `--database`, `EE_DATABASE_PATH`, or `[storage].database_path` in user config."
                    .to_owned(),
            ),
        }
    })
}

fn workspace_database_path_from_with_boundary(
    workspace_root: &Path,
    merged: &crate::config::MergedConfig,
    boundary: Option<&crate::util::FsBoundary>,
) -> Result<PathBuf, ConfigSurfaceError> {
    let canonical_workspace =
        crate::config::workspace::canonical_workspace_root_or_lexical(workspace_root);
    let (Some(source), Some(path)) = (
        merged
            .source(STORAGE_DATABASE_PATH_KEY)
            .filter(|source| *source != ConfigValueSource::Default),
        merged.values.storage.database_path.as_deref(),
    ) else {
        let default_db = canonical_workspace.join(".ee").join("ee.db");
        if !allow_tracked_store_from_env()
            && crate::core::path_safety::is_git_tracked_path(&default_db)
        {
            return Err(ConfigSurfaceError::Read {
                path: default_db,
                source: io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    GIT_TRACKED_STORE_REFUSED_MARKER,
                ),
            });
        }
        return Ok(default_db);
    };
    resolve_configured_storage_path(
        path,
        &canonical_workspace,
        STORAGE_DATABASE_PATH_KEY,
        source,
        boundary,
    )
}

/// Resolve the workspace index directory with full precedence:
/// `--index-dir` > `EE_INDEX_DIR` > user `[storage].index_dir`
/// > `resolve_store_index_dir(workspace, db, None)`.
///
/// Project-layer `.ee/config.toml` `[storage].index_dir` is ignored (#97).
/// As with `storage.database_path`, the built-in `Default` value does NOT
/// override per-workspace isolation; any explicitly configured directory honors
/// `EE_FS_BOUNDARY`.
pub(crate) fn resolve_workspace_index_dir(
    workspace_root: &Path,
    database_path: Option<&Path>,
    explicit: Option<&Path>,
) -> Result<PathBuf, ConfigSurfaceError> {
    if let Some(dir) = explicit {
        return Ok(dir.to_path_buf());
    }
    let boundary = crate::util::fs_boundary().map_err(|source| ConfigSurfaceError::Read {
        path: workspace_root.to_path_buf(),
        source,
    })?;
    workspace_index_dir_from_with_boundary(
        workspace_root,
        database_path,
        &merged_workspace_config(workspace_root)?,
        boundary.as_ref(),
    )
}

fn workspace_index_dir_from_with_boundary(
    workspace_root: &Path,
    database_path: Option<&Path>,
    merged: &crate::config::MergedConfig,
    boundary: Option<&crate::util::FsBoundary>,
) -> Result<PathBuf, ConfigSurfaceError> {
    let (Some(source), Some(dir)) = (
        merged
            .source(STORAGE_INDEX_DIR_KEY)
            .filter(|source| *source != ConfigValueSource::Default),
        merged.values.storage.index_dir.as_deref(),
    ) else {
        return Ok(crate::config::workspace::resolve_store_index_dir(
            workspace_root,
            database_path,
            None,
        ));
    };
    let canonical_workspace =
        crate::config::workspace::canonical_workspace_root_or_lexical(workspace_root);
    resolve_configured_storage_path(
        dir,
        &canonical_workspace,
        STORAGE_INDEX_DIR_KEY,
        source,
        boundary,
    )
}

fn resolve_configured_storage_path(
    configured: &Path,
    workspace_root: &Path,
    key: &'static str,
    source: ConfigValueSource,
    boundary: Option<&crate::util::FsBoundary>,
) -> Result<PathBuf, ConfigSurfaceError> {
    if configured.as_os_str().is_empty() {
        return Err(ConfigSurfaceError::InvalidValue {
            key,
            value: String::new(),
            expected: "a non-empty filesystem path",
        });
    }
    let resolved = if configured.is_absolute() {
        configured.to_path_buf()
    } else {
        workspace_root.join(configured)
    };
    // A broad operator sandbox may contain several independent workspaces.
    // Check the narrower project authority before inspecting any descendants.
    // Store openers still perform their own no-follow checks at use time.
    let resolved = if source == ConfigValueSource::Project {
        let denied = || ConfigSurfaceError::InvalidValue {
            key,
            value: "<workspace setting>".to_owned(),
            expected: "a local path below this workspace without parent traversal or symlinks. Select external storage in user config, the environment or an explicit CLI option",
        };
        let local = crate::util::FsBoundary::new(workspace_root)
            .and_then(|root| root.ensure_within(&resolved))
            .map_err(|_| denied())?;
        if local == workspace_root
            || crate::core::path_safety::path_has_symlink_component(&local).map_err(|_| denied())?
        {
            return Err(denied());
        }
        local
    } else {
        resolved
    };
    if let Some(boundary) = boundary {
        return boundary
            .ensure_within(&resolved)
            .map_err(|source| ConfigSurfaceError::Read {
                path: resolved,
                source,
            });
    }
    Ok(resolved)
}

/// A positive `u32` from a `u64` config value. The config layer accepts any
/// `u64`, and a zero or an overflow caught further down would be reported
/// under a CLI flag's name rather than the key that actually holds it.
fn positive_u32(value: u64, key: &'static str) -> Result<u32, ConfigSurfaceError> {
    u32::try_from(value)
        .ok()
        .filter(|converted| *converted > 0)
        .ok_or(ConfigSurfaceError::InvalidValue {
            key,
            value: value.to_string(),
            expected: "an integer in the range 1..=4294967295",
        })
}

fn read_project_config(
    options: &ConfigSurfaceOptions,
    expander: &PathExpander,
) -> Result<Option<ConfigFile>, ConfigSurfaceError> {
    let path = effective_config_path(&options.workspace_root, options.config_path.as_deref());
    match read_optional_config_contents(&path)? {
        Some(contents) => ConfigFile::parse_with_expander(&contents, expander)
            .map(Some)
            .map_err(|source| ConfigSurfaceError::Parse {
                path,
                message: source.to_string(),
            }),
        None => Ok(None),
    }
}

fn read_user_config(expander: &PathExpander) -> Result<Option<ConfigFile>, ConfigSurfaceError> {
    let path = expander
        .absolute_env_path("XDG_CONFIG_HOME")
        .map(|root| root.join("ee").join("config.toml"))
        .or_else(|| {
            expander
                .home_dir()
                .map(|home| home.join(".config").join("ee").join("config.toml"))
        });
    let Some(path) = path else {
        // With no discoverable user-config directory, there is no user layer
        // to read. Actual files and explicit path values remain fail-closed.
        return Ok(None);
    };
    match read_optional_config_contents(&path)? {
        Some(contents) => ConfigFile::parse_with_expander(&contents, expander)
            .map(Some)
            .map_err(|source| ConfigSurfaceError::Parse {
                path,
                message: source.to_string(),
            }),
        None => Ok(None),
    }
}

fn process_env() -> BTreeMap<String, std::ffi::OsString> {
    std::env::vars_os()
        .filter_map(|(key, value)| key.into_string().ok().map(|key| (key, value)))
        .collect()
}

fn filter_entries(
    entries: Vec<ConfigShowEntry>,
    pattern: &str,
) -> Result<Vec<ConfigShowEntry>, ConfigSurfaceError> {
    if pattern == "*" {
        return Ok(entries);
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        if prefix.is_empty() {
            return Err(ConfigSurfaceError::InvalidPattern {
                pattern: pattern.to_owned(),
            });
        }
        let dotted_prefix = format!("{prefix}.");
        return Ok(entries
            .into_iter()
            .filter(|entry| entry.key.starts_with(&dotted_prefix))
            .collect());
    }
    if config_key_spec(pattern).is_some() {
        return Ok(entries
            .into_iter()
            .filter(|entry| entry.key == pattern)
            .collect());
    }
    Err(ConfigSurfaceError::InvalidPattern {
        pattern: pattern.to_owned(),
    })
}

fn effective_config_path(workspace_root: &Path, config_path: Option<&Path>) -> PathBuf {
    match config_path {
        Some(path) if path.is_absolute() => path.to_path_buf(),
        Some(path) => workspace_root.join(path),
        None => workspace_root.join(".ee").join("config.toml"),
    }
}

fn read_optional_config(path: &Path) -> Result<(bool, String), ConfigSurfaceError> {
    match read_optional_config_contents(path)? {
        Some(contents) => Ok((true, contents)),
        None => Ok((false, String::new())),
    }
}

/// Maximum bytes inspected when reading project or user `config.toml` files
/// from the merged config and `ee config get|set` surfaces. Matches
/// `WORKSPACE_CONFIG_MAX_BYTES` in `src/core/memory.rs` (e1499deb) and
/// `CURATE_CONFIG_MAX_BYTES` in `src/core/curate.rs` (0fe4a339), which
/// read the same file from parallel surfaces. The three helpers must
/// use the same ceiling so a config that loads for one surface also
/// loads for the others; divergent caps would silently make
/// `ee config get` reject a config that `ee remember` happily accepts.
const CONFIG_SURFACE_MAX_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn read_optional_config_contents(
    path: &Path,
) -> Result<Option<String>, ConfigSurfaceError> {
    use std::io::Read as _;

    ensure_no_config_symlink_components(path, "read").map_err(|source| {
        ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source,
        }
    })?;
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => metadata,
        Ok(_) => {
            return Err(ConfigSurfaceError::Read {
                path: path.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "config path is not a regular file",
                ),
            });
        }
        Err(source)
            if matches!(
                source.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(source) => {
            return Err(ConfigSurfaceError::Read {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    // Bound the read so a multi-GB config file (accidental, corrupt, or
    // hostile in a shared multi-agent checkout) cannot pin a matching
    // allocation on every merged-config or `ee config get|set` invocation.
    // Same defect class that e1499deb closed for the
    // parallel `src/core/memory.rs::read_workspace_config_if_present`
    // and 0fe4a339 closed for
    // `src/core/curate.rs::structural_decay_config_contents`. Three
    // layers of defense, matching the peer's
    // `src/core/preflight_guard.rs::read_preflight_rules_file_no_follow`
    // shape:
    //  1. `metadata.len() > LIMIT` pre-check at stat time, before the
    //     File::open or allocation.
    //  2. No-follow open plus opened-metadata checks close the
    //     leaf-symlink and race-grown-file windows between stat and read.
    //  3. `file.take(LIMIT + 1).read_to_end` bounds allocation if the
    //     opened file grows while it is being read.
    if metadata.len() > CONFIG_SURFACE_MAX_BYTES {
        return Err(ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "refusing to read config `{}`: file is {} bytes, exceeding the {CONFIG_SURFACE_MAX_BYTES}-byte ceiling",
                    path.display(),
                    metadata.len(),
                ),
            ),
        });
    }
    let file = open_config_surface_file_for_read_no_follow(path).map_err(|source| {
        ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source,
        }
    })?;
    let opened_metadata = file.metadata().map_err(|source| ConfigSurfaceError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    if !opened_metadata.file_type().is_file() {
        return Err(ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidInput,
                "config path is not a regular file after open",
            ),
        });
    }
    if opened_metadata.len() > CONFIG_SURFACE_MAX_BYTES {
        return Err(ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "refusing to read config `{}`: file grew past the {CONFIG_SURFACE_MAX_BYTES}-byte cap after open",
                    path.display()
                ),
            ),
        });
    }
    let mut bytes = Vec::new();
    if let Err(source) = file
        .take(CONFIG_SURFACE_MAX_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
    {
        return Err(ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source,
        });
    }
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > CONFIG_SURFACE_MAX_BYTES {
        return Err(ConfigSurfaceError::Read {
            path: path.to_path_buf(),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "refusing to read config `{}`: file grew past the {CONFIG_SURFACE_MAX_BYTES}-byte cap after the metadata check (TOCTOU)",
                    path.display()
                ),
            ),
        });
    }
    let contents = String::from_utf8(bytes).map_err(|error| ConfigSurfaceError::Read {
        path: path.to_path_buf(),
        source: io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "refusing to read config `{}`: contents are not valid UTF-8: {error}",
                path.display()
            ),
        ),
    })?;
    Ok(Some(contents))
}

fn open_config_surface_file_for_read_no_follow(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    configure_config_surface_open_no_follow(&mut options);
    options.open(path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_config_surface_open_no_follow(options: &mut fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_config_surface_open_no_follow(_options: &mut fs::OpenOptions) {}

fn ensure_config_write_path_is_regular_or_missing(path: &Path) -> Result<(), io::Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to write config `{}` because it is not a regular file",
                path.display()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn ensure_config_temp_path_is_missing(path: &Path) -> Result<(), io::Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "refusing to write config temp `{}` because it already exists",
                path.display()
            ),
        )),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to write config temp `{}` because it is not a regular file",
                path.display()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn publish_config_temp_file(
    path: &Path,
    temp_path: &Path,
) -> Result<(), ConfigSurfaceError> {
    ensure_no_config_symlink_components(path, "publish").map_err(|source| {
        ConfigSurfaceError::Write {
            path: path.to_path_buf(),
            source,
        }
    })?;
    ensure_config_write_path_is_regular_or_missing(path).map_err(|source| {
        ConfigSurfaceError::Write {
            path: path.to_path_buf(),
            source,
        }
    })?;
    ensure_no_config_symlink_components(temp_path, "publish temp").map_err(|source| {
        ConfigSurfaceError::Write {
            path: temp_path.to_path_buf(),
            source,
        }
    })?;
    ensure_config_created_temp_path_is_regular(temp_path).map_err(|source| {
        ConfigSurfaceError::Write {
            path: temp_path.to_path_buf(),
            source,
        }
    })?;
    fs::rename(temp_path, path).map_err(|source| ConfigSurfaceError::Write {
        path: path.to_path_buf(),
        source,
    })?;
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_data();
        }
    }
    Ok(())
}

fn ensure_config_created_temp_path_is_regular(path: &Path) -> Result<(), io::Error> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to publish config temp `{}` because it is not a regular file",
                path.display()
            ),
        )),
        Err(error) => Err(error),
    }
}

fn ensure_no_config_symlink_components(
    path: &Path,
    operation: &'static str,
) -> Result<(), io::Error> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "refusing to {operation} config `{}` through symlinked path component `{}`",
                        path.display(),
                        current.display()
                    ),
                ));
            }
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GraphValueKind {
    Bool,
    ScoringFloat,
    HarmfulWeight,
    UnitFloat,
    PositiveFloat,
    NonNegativeFloat,
    UnsignedInteger,
    PositiveInteger,
    PositiveU32,
    ImportBatchSize,
    PercentInteger,
    UnsignedIntegerMap,
    RerankMode,
    SearchSpeed,
    PackFormat,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GraphKeySpec {
    key: &'static str,
    path: &'static [&'static str],
    kind: GraphValueKind,
}

fn config_key_spec(key: &str) -> Option<GraphKeySpec> {
    match key {
        crate::config::PACK_DEFAULT_FORMAT_KEY => Some(GraphKeySpec {
            key: crate::config::PACK_DEFAULT_FORMAT_KEY,
            path: &["pack", "default_format"],
            kind: GraphValueKind::PackFormat,
        }),
        crate::config::RUNTIME_JOB_BUDGET_MS_KEY => Some(GraphKeySpec {
            key: crate::config::RUNTIME_JOB_BUDGET_MS_KEY,
            path: &["runtime", "job_budget_ms"],
            kind: GraphValueKind::PositiveInteger,
        }),
        crate::config::RUNTIME_IMPORT_BATCH_SIZE_KEY => Some(GraphKeySpec {
            key: crate::config::RUNTIME_IMPORT_BATCH_SIZE_KEY,
            path: &["runtime", "import_batch_size"],
            kind: GraphValueKind::ImportBatchSize,
        }),
        crate::config::CURATION_HARMFUL_WEIGHT_KEY => Some(GraphKeySpec {
            key: crate::config::CURATION_HARMFUL_WEIGHT_KEY,
            path: &["curation", "harmful_weight"],
            kind: GraphValueKind::HarmfulWeight,
        }),
        crate::config::RUNTIME_EXPLANATION_BUDGET_MS_KEY => Some(GraphKeySpec {
            key: crate::config::RUNTIME_EXPLANATION_BUDGET_MS_KEY,
            path: &["runtime", "explanation_budget_ms"],
            kind: GraphValueKind::UnsignedInteger,
        }),
        RETRIEVAL_STALE_ANCHOR_PENALTY_KEY => Some(GraphKeySpec {
            key: RETRIEVAL_STALE_ANCHOR_PENALTY_KEY,
            path: &["retrieval", "stale_anchor_penalty"],
            kind: GraphValueKind::UnitFloat,
        }),
        SCORING_RECENCY_TAU_DAYS_KEY => Some(GraphKeySpec {
            key: SCORING_RECENCY_TAU_DAYS_KEY,
            path: &["scoring", "recency_tau_days"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_CONFIDENCE_FLOOR_KEY => Some(GraphKeySpec {
            key: SCORING_CONFIDENCE_FLOOR_KEY,
            path: &["scoring", "confidence_floor"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_UTILITY_FLOOR_KEY => Some(GraphKeySpec {
            key: SCORING_UTILITY_FLOOR_KEY,
            path: &["scoring", "utility_floor"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_HARMFUL_PENALTY_PER_HIT_KEY => Some(GraphKeySpec {
            key: SCORING_HARMFUL_PENALTY_PER_HIT_KEY,
            path: &["scoring", "harmful_penalty_per_hit"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_HARMFUL_PENALTY_FLOOR_KEY => Some(GraphKeySpec {
            key: SCORING_HARMFUL_PENALTY_FLOOR_KEY,
            path: &["scoring", "harmful_penalty_floor"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_SCOPE_MATCH_BONUS_KEY => Some(GraphKeySpec {
            key: SCORING_SCOPE_MATCH_BONUS_KEY,
            path: &["scoring", "scope_match_bonus"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_CANDIDATE_MULTIPLIER_KEY => Some(GraphKeySpec {
            key: SCORING_CANDIDATE_MULTIPLIER_KEY,
            path: &["scoring", "candidate_multiplier"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_ESTABLISHED_MULTIPLIER_KEY => Some(GraphKeySpec {
            key: SCORING_ESTABLISHED_MULTIPLIER_KEY,
            path: &["scoring", "established_multiplier"],
            kind: GraphValueKind::ScoringFloat,
        }),
        SCORING_ANCHOR_MATCH_BIAS_CAP_KEY => Some(GraphKeySpec {
            key: SCORING_ANCHOR_MATCH_BIAS_CAP_KEY,
            path: &["scoring", "anchor_match_bias_cap"],
            kind: GraphValueKind::ScoringFloat,
        }),
        crate::config::merge::PACK_ADAPTIVE_BUDGET_KEY => Some(GraphKeySpec {
            key: crate::config::merge::PACK_ADAPTIVE_BUDGET_KEY,
            path: &["pack", "adaptive_budget"],
            kind: GraphValueKind::Bool,
        }),
        PACK_CANDIDATE_POOL_KEY => Some(GraphKeySpec {
            key: PACK_CANDIDATE_POOL_KEY,
            path: &["pack", "candidate_pool"],
            kind: GraphValueKind::PositiveU32,
        }),
        PACK_MMR_LAMBDA_KEY => Some(GraphKeySpec {
            key: PACK_MMR_LAMBDA_KEY,
            path: &["pack", "mmr_lambda"],
            kind: GraphValueKind::UnitFloat,
        }),
        SEARCH_DEFAULT_SPEED_KEY => Some(GraphKeySpec {
            key: SEARCH_DEFAULT_SPEED_KEY,
            path: &["search", "default_speed"],
            kind: GraphValueKind::SearchSpeed,
        }),
        SEARCH_LEXICAL_WEIGHT_KEY => Some(GraphKeySpec {
            key: SEARCH_LEXICAL_WEIGHT_KEY,
            path: &["search", "lexical_weight"],
            kind: GraphValueKind::UnitFloat,
        }),
        SEARCH_SEMANTIC_WEIGHT_KEY => Some(GraphKeySpec {
            key: SEARCH_SEMANTIC_WEIGHT_KEY,
            path: &["search", "semantic_weight"],
            kind: GraphValueKind::UnitFloat,
        }),
        SEARCH_GRAPH_WEIGHT_KEY => Some(GraphKeySpec {
            key: SEARCH_GRAPH_WEIGHT_KEY,
            path: &["search", "graph_weight"],
            kind: GraphValueKind::UnitFloat,
        }),
        SEARCH_RERANK_KEY => Some(GraphKeySpec {
            key: SEARCH_RERANK_KEY,
            path: &["search", "rerank"],
            kind: GraphValueKind::RerankMode,
        }),
        SEARCH_RERANK_TOP_K_KEY => Some(GraphKeySpec {
            key: SEARCH_RERANK_TOP_K_KEY,
            path: &["search", "rerank_top_k"],
            kind: GraphValueKind::PositiveInteger,
        }),
        MEMORY_INCLUDE_GLOBAL_KEY => Some(GraphKeySpec {
            key: MEMORY_INCLUDE_GLOBAL_KEY,
            path: &["memory", "include_global"],
            kind: GraphValueKind::Bool,
        }),
        MEMORY_PARTICIPATE_KEY => Some(GraphKeySpec {
            key: MEMORY_PARTICIPATE_KEY,
            path: &["memory", "participate"],
            kind: GraphValueKind::Bool,
        }),
        _ => graph_key_spec(key),
    }
}

fn graph_key_spec(key: &str) -> Option<GraphKeySpec> {
    match key {
        GRAPH_PPR_ALPHA_KEY => Some(GraphKeySpec {
            key: GRAPH_PPR_ALPHA_KEY,
            path: &["graph", "ppr", "alpha"],
            kind: GraphValueKind::UnitFloat,
        }),
        GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY => Some(GraphKeySpec {
            key: GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY,
            path: &["graph", "health", "contradiction_threshold"],
            kind: GraphValueKind::UnitFloat,
        }),
        GRAPH_CURATE_ONION_DECAY_MAX_KEY => Some(GraphKeySpec {
            key: GRAPH_CURATE_ONION_DECAY_MAX_KEY,
            path: &["graph", "curate", "onion_decay_max"],
            kind: GraphValueKind::PositiveFloat,
        }),
        GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY => Some(GraphKeySpec {
            key: GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY,
            path: &["graph", "curate", "articulation_protection_multiplier"],
            kind: GraphValueKind::UnitFloat,
        }),
        GRAPH_HITS_PROFILE_BOOST_KEY => Some(GraphKeySpec {
            key: GRAPH_HITS_PROFILE_BOOST_KEY,
            path: &["graph", "hits", "profile_boost"],
            kind: GraphValueKind::NonNegativeFloat,
        }),
        GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY => Some(GraphKeySpec {
            key: GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
            path: &["graph", "causal", "min_cost_normalization"],
            kind: GraphValueKind::PositiveFloat,
        }),
        GRAPH_PACK_DNA_MAX_ITEMS_KEY => Some(GraphKeySpec {
            key: GRAPH_PACK_DNA_MAX_ITEMS_KEY,
            path: &["graph", "pack_dna", "max_items"],
            kind: GraphValueKind::UnsignedInteger,
        }),
        GRAPH_PACK_DNA_MAX_EDGES_KEY => Some(GraphKeySpec {
            key: GRAPH_PACK_DNA_MAX_EDGES_KEY,
            path: &["graph", "pack_dna", "max_edges"],
            kind: GraphValueKind::UnsignedInteger,
        }),
        GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY => Some(GraphKeySpec {
            key: GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY,
            path: &["graph", "gomory_hu", "sample_threshold"],
            kind: GraphValueKind::UnsignedInteger,
        }),
        GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY => Some(GraphKeySpec {
            key: GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY,
            path: &["graph", "gomory_hu", "sample_size"],
            kind: GraphValueKind::UnsignedInteger,
        }),
        GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY => Some(GraphKeySpec {
            key: GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY,
            path: &["graph", "memory", "snapshot_cap_mb"],
            kind: GraphValueKind::PositiveInteger,
        }),
        GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY => Some(GraphKeySpec {
            key: GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY,
            path: &["graph", "memory", "per_algorithm_cap_mb"],
            kind: GraphValueKind::PositiveInteger,
        }),
        GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY => Some(GraphKeySpec {
            key: GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY,
            path: &["graph", "memory", "degraded_below_pct"],
            kind: GraphValueKind::PercentInteger,
        }),
        GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY => Some(GraphKeySpec {
            key: GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY,
            path: &["graph", "memory", "growth_multiplier_basis_points"],
            kind: GraphValueKind::PositiveInteger,
        }),
        GRAPH_WITNESSES_RETENTION_DAYS_KEY => Some(GraphKeySpec {
            key: GRAPH_WITNESSES_RETENTION_DAYS_KEY,
            path: &["graph", "witnesses", "retention_days"],
            kind: GraphValueKind::UnsignedInteger,
        }),
        GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY => Some(GraphKeySpec {
            key: GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY,
            path: &["graph", "witnesses", "algorithm_ttl_days"],
            kind: GraphValueKind::UnsignedIntegerMap,
        }),
        GRAPH_FEATURE_PPR_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_PPR_ENABLED_KEY,
            path: &["graph", "feature", "ppr", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_PACK_DNA_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_PACK_DNA_ENABLED_KEY,
            path: &["graph", "feature", "pack_dna", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY,
            path: &["graph", "feature", "causal_explain", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY,
            path: &["graph", "feature", "structural_health", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY,
            path: &["graph", "feature", "structural_decay", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_PROXIMITY_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_PROXIMITY_ENABLED_KEY,
            path: &["graph", "feature", "proximity", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY,
            path: &["graph", "feature", "revision_dominance", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_SKYLINE_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_SKYLINE_ENABLED_KEY,
            path: &["graph", "feature", "skyline", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY,
            path: &["graph", "feature", "load_bearing", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY => Some(GraphKeySpec {
            key: GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY,
            path: &["graph", "feature", "hits_profiles", "enabled"],
            kind: GraphValueKind::Bool,
        }),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TomlScalar {
    Bool(bool),
    Float(f64),
    Integer(i64),
    String(&'static str),
}

impl TomlScalar {
    fn report_value(self) -> String {
        match self {
            Self::Bool(value) => value.to_string(),
            Self::Float(value) => value.to_string(),
            Self::Integer(value) => value.to_string(),
            Self::String(value) => value.to_string(),
        }
    }
}

fn parse_graph_value(spec: GraphKeySpec, raw: &str) -> Result<TomlScalar, ConfigSurfaceError> {
    match spec.kind {
        GraphValueKind::HarmfulWeight => {
            let expected = "a finite number greater than 1.0 and at most 10.0";
            let value = parse_finite_float(spec, raw, expected)?;
            ConfigFile::parse(&format!("{} = {}\n", spec.key, toml_edit::value(value)))
                .map_err(|_| invalid_value(spec, raw, expected))?;
            Ok(TomlScalar::Float(value))
        }
        GraphValueKind::ScoringFloat => {
            let expected = match spec.key {
                SCORING_RECENCY_TAU_DAYS_KEY => "a positive finite number representable as f32",
                SCORING_SCOPE_MATCH_BONUS_KEY => "a finite number in the range 1.0..=2.0",
                SCORING_ESTABLISHED_MULTIPLIER_KEY => "a finite number in the range 0.0..=2.0",
                SCORING_ANCHOR_MATCH_BIAS_CAP_KEY => "a finite number in the range 0.0..=0.08",
                _ => "a finite number in the range 0.0..=1.0",
            };
            let value = parse_finite_float(spec, raw, expected)?;
            // Reuse the file parser's authoritative bounds. Only the parsed
            // numeric value enters TOML; raw input cannot inject another key.
            ConfigFile::parse(&format!("{} = {}\n", spec.key, toml_edit::value(value)))
                .map_err(|_| invalid_value(spec, raw, expected))?;
            Ok(TomlScalar::Float(value))
        }
        GraphValueKind::Bool => match raw {
            "true" => Ok(TomlScalar::Bool(true)),
            "false" => Ok(TomlScalar::Bool(false)),
            _ => Err(invalid_value(spec, raw, "`true` or `false`")),
        },
        GraphValueKind::UnitFloat => {
            let value = parse_finite_float(spec, raw, "a finite number in the range 0.0..=1.0")?;
            if (0.0..=1.0).contains(&value) {
                Ok(TomlScalar::Float(value))
            } else {
                Err(invalid_value(
                    spec,
                    raw,
                    "a finite number in the range 0.0..=1.0",
                ))
            }
        }
        GraphValueKind::PositiveFloat => {
            let value = parse_finite_float(spec, raw, "a finite number greater than 0.0")?;
            if value > 0.0 {
                Ok(TomlScalar::Float(value))
            } else {
                Err(invalid_value(spec, raw, "a finite number greater than 0.0"))
            }
        }
        GraphValueKind::NonNegativeFloat => {
            let value =
                parse_finite_float(spec, raw, "a finite number greater than or equal to 0.0")?;
            if value >= 0.0 {
                Ok(TomlScalar::Float(value))
            } else {
                Err(invalid_value(
                    spec,
                    raw,
                    "a finite number greater than or equal to 0.0",
                ))
            }
        }
        GraphValueKind::UnsignedInteger => {
            let value = raw
                .parse::<u64>()
                .map_err(|_| invalid_value(spec, raw, "a non-negative integer"))?;
            if value <= i64::MAX as u64 {
                Ok(TomlScalar::Integer(value as i64))
            } else {
                Err(invalid_value(
                    spec,
                    raw,
                    "a non-negative integer <= i64::MAX",
                ))
            }
        }
        GraphValueKind::PositiveU32 => {
            let value = raw
                .parse::<u32>()
                .map_err(|_| invalid_value(spec, raw, "an integer in the range 1..=4294967295"))?;
            if value == 0 {
                return Err(invalid_value(
                    spec,
                    raw,
                    "an integer in the range 1..=4294967295",
                ));
            }
            Ok(TomlScalar::Integer(i64::from(value)))
        }
        GraphValueKind::ImportBatchSize => {
            let value = raw
                .parse::<usize>()
                .map_err(|_| invalid_value(spec, raw, "an integer in the range 1..=10000"))?;
            if !(MIN_RUNTIME_IMPORT_BATCH_SIZE..=MAX_RUNTIME_IMPORT_BATCH_SIZE).contains(&value) {
                return Err(invalid_value(
                    spec,
                    raw,
                    "an integer in the range 1..=10000",
                ));
            }
            Ok(TomlScalar::Integer(value as i64))
        }
        GraphValueKind::PositiveInteger => {
            let value = raw
                .parse::<u64>()
                .map_err(|_| invalid_value(spec, raw, "a positive integer"))?;
            if value == 0 {
                Err(invalid_value(spec, raw, "a positive integer"))
            } else if value <= i64::MAX as u64 {
                Ok(TomlScalar::Integer(value as i64))
            } else {
                Err(invalid_value(spec, raw, "a positive integer <= i64::MAX"))
            }
        }
        GraphValueKind::PercentInteger => {
            let value = raw
                .parse::<u64>()
                .map_err(|_| invalid_value(spec, raw, "an integer in the range 0..=100"))?;
            if value <= 100 {
                Ok(TomlScalar::Integer(value as i64))
            } else {
                Err(invalid_value(spec, raw, "an integer in the range 0..=100"))
            }
        }
        GraphValueKind::UnsignedIntegerMap => Err(invalid_value(
            spec,
            raw,
            "a table of per-algorithm non-negative integers in `.ee/config.toml`, such as `[graph.witnesses.algorithm_ttl_days] personalized_pagerank = 90`, or use `ee maintenance graph-witnesses-prune --algorithm-ttl personalized_pagerank=90`",
        )),
        GraphValueKind::RerankMode => match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(TomlScalar::String("auto")),
            "off" => Ok(TomlScalar::String("off")),
            _ => Err(invalid_value(spec, raw, "`auto` or `off`")),
        },
        GraphValueKind::SearchSpeed => match raw.trim().to_ascii_lowercase().as_str() {
            "fast" => Ok(TomlScalar::String("fast")),
            "balanced" => Ok(TomlScalar::String("balanced")),
            "thorough" => Ok(TomlScalar::String("thorough")),
            _ => Err(invalid_value(
                spec,
                raw,
                "`fast`, `balanced`, or `thorough`",
            )),
        },
        GraphValueKind::PackFormat => match raw.trim().to_ascii_lowercase().as_str() {
            "human" => Ok(TomlScalar::String("human")),
            "json" => Ok(TomlScalar::String("json")),
            "jsonl" => Ok(TomlScalar::String("jsonl")),
            "markdown" => Ok(TomlScalar::String("markdown")),
            "toon" => Ok(TomlScalar::String("toon")),
            "compact" => Ok(TomlScalar::String("compact")),
            "hook" => Ok(TomlScalar::String("hook")),
            _ => Err(invalid_value(
                spec,
                raw,
                "human, json, jsonl, markdown, toon, compact, or hook",
            )),
        },
    }
}

fn parse_finite_float(
    spec: GraphKeySpec,
    raw: &str,
    expected: &'static str,
) -> Result<f64, ConfigSurfaceError> {
    let value = raw
        .parse::<f64>()
        .map_err(|_| invalid_value(spec, raw, expected))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(invalid_value(spec, raw, expected))
    }
}

fn invalid_value(spec: GraphKeySpec, raw: &str, expected: &'static str) -> ConfigSurfaceError {
    ConfigSurfaceError::InvalidValue {
        key: spec.key,
        value: raw.to_owned(),
        expected,
    }
}

fn item_for_path<'a>(document: &'a DocumentMut, path: &[&str]) -> Option<&'a Item> {
    let mut item = document.as_table().get(path.first()?)?;
    for key in &path[1..] {
        item = item.get(*key)?;
    }
    Some(item)
}

fn item_value_for_report(item: &Item) -> String {
    if let Some(value) = item.as_float() {
        value.to_string()
    } else if let Some(value) = item.as_integer() {
        value.to_string()
    } else if let Some(value) = item.as_bool() {
        value.to_string()
    } else if let Some(value) = item.as_str() {
        value.to_string()
    } else {
        item.type_name().to_string()
    }
}

fn set_toml_value(document: &mut DocumentMut, path: &[&str], value: TomlScalar) {
    if path.is_empty() {
        return;
    }
    let mut current = &mut document[path[0]];
    for &segment in &path[1..] {
        current = &mut current[segment];
    }
    *current = match value {
        TomlScalar::Bool(value) => toml_edit::value(value),
        TomlScalar::Float(value) => toml_edit::value(value),
        TomlScalar::Integer(value) => toml_edit::value(value),
        TomlScalar::String(value) => toml_edit::value(value),
    };
}

#[cfg(test)]
#[path = "config_candidate_pool_tests.rs"]
mod config_candidate_pool_tests;

#[cfg(test)]
#[path = "config_advertised_defaults_tests.rs"]
mod config_advertised_defaults_tests;

#[cfg(test)]
mod tests {
    use super::{
        ConfigSurfaceOptions, cass_import_binary_override_with_environment,
        ensure_config_write_path_is_regular_or_missing, get_config, graph_config_keys,
        merged_config_with_environment, publish_config_temp_file, set_config, show_config,
    };
    use crate::config::{
        ConfigValueSource, HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY,
        HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY, HANDOFF_STALE_MEMORIES_ADDED_KEY,
        HANDOFF_STALE_MEMORIES_REVISED_KEY, POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY,
        SEARCH_DEFAULT_SPEED_KEY,
    };
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;

    type TestResult = Result<(), String>;

    fn workspace() -> Result<tempfile::TempDir, String> {
        tempfile::tempdir().map_err(|error| format!("tempdir: {error}"))
    }

    fn options(root: &std::path::Path) -> ConfigSurfaceOptions {
        ConfigSurfaceOptions {
            workspace_root: root.to_path_buf(),
            config_path: None,
        }
    }

    #[test]
    fn operational_defaults_set_show_and_runtime_resolution_agree() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let path = temp.path().join(".ee/config.toml");
        let preview = set_config(&options, "pack.default_format", "JSONL", true)
            .map_err(|error| error.to_string())?;
        assert!(preview.would_write && !preview.applied);
        assert!(!path.exists());

        for (key, raw, expected) in [
            ("pack.default_format", " JSONL ", "jsonl"),
            ("runtime.job_budget_ms", "750", "750"),
            ("runtime.import_batch_size", "3", "3"),
            ("curation.harmful_weight", "4.5", "4.5"),
        ] {
            set_config(&options, key, raw, false).map_err(|error| error.to_string())?;
            let shown = get_config(&options, key).map_err(|error| error.to_string())?;
            assert_eq!(shown.source, "project");
            assert_eq!(shown.value, expected);
        }
        assert_eq!(
            super::resolve_job_budget_ms(temp.path()).map_err(|error| error.to_string())?,
            Some(750)
        );
        assert_eq!(
            super::resolve_import_batch_size(temp.path()).map_err(|error| error.to_string())?,
            3
        );
        assert_eq!(
            crate::core::outcome::configured_harmful_weight(temp.path())
                .map_err(|error| error.to_string())?,
            4.5
        );

        let before = fs::read(&path).map_err(|error| error.to_string())?;
        for (key, value) in [
            ("pack.default_format", "binary"),
            ("runtime.job_budget_ms", "0"),
            ("runtime.job_budget_ms", "-1"),
            ("runtime.import_batch_size", "0"),
            ("runtime.import_batch_size", "10001"),
            ("curation.harmful_weight", "1"),
            ("curation.harmful_weight", "10.01"),
            ("curation.harmful_weight", "NaN"),
            ("curation.harmful_weight", "inf"),
        ] {
            assert!(set_config(&options, key, value, false).is_err(), "{key}");
            assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, before);
        }
        let preview = set_config(&options, "runtime.import_batch_size", "9", true)
            .map_err(|error| error.to_string())?;
        assert!(preview.would_write && !preview.applied);
        assert_eq!(fs::read(path).map_err(|error| error.to_string())?, before);
        Ok(())
    }

    #[test]
    fn adaptive_budget_set_previews_and_round_trips_only_booleans() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let key = "pack.adaptive_budget";
        let path = temp.path().join(".ee/config.toml");
        let preview = set_config(&options, key, "true", true).map_err(|e| e.to_string())?;
        assert!(preview.would_write && !preview.applied);
        assert!(!path.exists());
        for value in ["true", "false"] {
            let report = set_config(&options, key, value, false).map_err(|e| e.to_string())?;
            assert!(report.applied);
            let configured = get_config(&options, key).map_err(|e| e.to_string())?;
            assert_eq!(configured.value, value);
            let before = fs::read(&path).map_err(|e| e.to_string())?;
            for invalid in ["", "1", "yes", "false\n[storage]"] {
                assert!(set_config(&options, key, invalid, false).is_err());
                assert_eq!(fs::read(&path).map_err(|e| e.to_string())?, before);
            }
        }
        Ok(())
    }

    #[test]
    fn candidate_pool_set_round_trips_and_rejects_out_of_range_values() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let initial =
            get_config(&options, "pack.candidate_pool").map_err(|error| error.to_string())?;
        assert_eq!(initial.value, "100");
        set_config(&options, "pack.candidate_pool", "20", false)
            .map_err(|error| error.to_string())?;
        let configured =
            get_config(&options, "pack.candidate_pool").map_err(|error| error.to_string())?;
        assert_eq!(configured.value, "20");
        let before = fs::read_to_string(temp.path().join(".ee/config.toml"))
            .map_err(|error| error.to_string())?;
        for invalid in ["0", "-1", "4294967296", "abc"] {
            assert!(set_config(&options, "pack.candidate_pool", invalid, false).is_err());
        }
        let after = fs::read_to_string(temp.path().join(".ee/config.toml"))
            .map_err(|error| error.to_string())?;
        assert_eq!(before, after);
        Ok(())
    }

    #[test]
    fn stale_anchor_penalty_set_show_and_runtime_resolution_agree() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let key = crate::config::RETRIEVAL_STALE_ANCHOR_PENALTY_KEY;
        for (raw, expected) in [("0.6", 0.6_f32), ("1", 1.0), ("0", 0.0)] {
            set_config(&options, key, raw, false).map_err(|error| error.to_string())?;
            let shown = get_config(&options, key).map_err(|error| error.to_string())?;
            assert_eq!(shown.source, "project");
            assert_eq!(shown.value, raw);
            assert_eq!(
                super::workspace_stale_anchor_penalty(temp.path())
                    .map_err(|error| error.to_string())?,
                expected
            );
        }
        let path = temp.path().join(".ee/config.toml");
        let before = fs::read(&path).map_err(|error| error.to_string())?;
        for bad in ["-0.1", "1.01", "NaN", "inf"] {
            assert!(set_config(&options, key, bad, false).is_err());
        }
        assert_eq!(fs::read(path).map_err(|error| error.to_string())?, before);
        Ok(())
    }

    #[test]
    fn mmr_lambda_set_round_trips_and_rejects_invalid_writes() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let path = temp.path().join(".ee/config.toml");
        let preview = set_config(&options, "pack.mmr_lambda", "0.5", true)
            .map_err(|error| error.to_string())?;
        assert!(preview.would_write && !preview.applied);
        assert!(!path.exists());
        for value in ["0.0", "0.5", "0.75", "1.0"] {
            set_config(&options, "pack.mmr_lambda", value, false)
                .map_err(|error| error.to_string())?;
            let shown =
                get_config(&options, "pack.mmr_lambda").map_err(|error| error.to_string())?;
            assert_eq!(shown.source, "project");
            let expected = value.parse::<f32>().map_err(|error| error.to_string())?;
            assert_eq!(
                super::resolve_pack_mmr_relevance_weight(temp.path())
                    .map_err(|error| error.to_string())?,
                expected
            );
            assert_eq!(
                shown
                    .value
                    .parse::<f32>()
                    .map_err(|error| error.to_string())?,
                expected
            );
        }
        let before = fs::read(&path).map_err(|error| error.to_string())?;
        for invalid in ["-0.1", "1.1", "NaN", "inf", "-inf", "abc", ""] {
            for dry_run in [true, false] {
                assert!(set_config(&options, "pack.mmr_lambda", invalid, dry_run).is_err());
                assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, before);
            }
        }
        Ok(())
    }

    #[test]
    fn mmr_lambda_uses_the_historical_selector_default_and_config_precedence() -> TestResult {
        let temp = workspace()?;
        let root = temp.path().join("workspace");
        let user_home = temp.path().join("home");
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(user_home.join(".config/ee")).map_err(|error| error.to_string())?;
        let environment = BTreeMap::from([(
            if cfg!(windows) { "USERPROFILE" } else { "HOME" }.to_owned(),
            OsString::from(user_home.as_os_str()),
        )]);
        let options = options(&root);
        let default = merged_config_with_environment(&options, &environment)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            default.values.pack.mmr_lambda,
            Some(f64::from(crate::pack::DEFAULT_MMR_RELEVANCE_WEIGHT))
        );
        assert_eq!(
            default.source(crate::config::PACK_MMR_LAMBDA_KEY),
            Some(ConfigValueSource::Default)
        );
        fs::write(
            user_home.join(".config/ee/config.toml"),
            "[pack]\nmmr_lambda = 0.25\n",
        )
        .map_err(|error| error.to_string())?;
        let user = merged_config_with_environment(&options, &environment)
            .map_err(|error| error.to_string())?;
        assert_eq!(user.values.pack.mmr_lambda, Some(0.25));
        assert_eq!(
            user.source(crate::config::PACK_MMR_LAMBDA_KEY),
            Some(ConfigValueSource::User)
        );
        fs::write(root.join(".ee/config.toml"), "[pack]\nmmr_lambda = 0.5\n")
            .map_err(|error| error.to_string())?;
        let project = merged_config_with_environment(&options, &environment)
            .map_err(|error| error.to_string())?;
        assert_eq!(project.values.pack.mmr_lambda, Some(0.5));
        assert_eq!(
            project.source(crate::config::PACK_MMR_LAMBDA_KEY),
            Some(ConfigValueSource::Project)
        );
        Ok(())
    }

    /// bd-reality-core-convergence-1azkt.44 and #67. The user layer lives in a
    /// temporary HOME passed as the environment, so no assertion depends on
    /// the developer's real home config or on `EE_CASS_BINARY`.
    ///
    /// The positive and the negative are deliberately in one test: a resolver
    /// hard-wired to `None` fails the first assertion and one hard-wired to
    /// `Some` fails the second, so neither degenerate implementation is green.
    #[test]
    fn cass_binary_override_is_read_from_user_config_never_from_the_workspace() -> TestResult {
        let temp = workspace()?;
        let root = temp.path().join("workspace");
        let home = temp.path().join("home");
        let user_config = home.join(".config").join("ee");
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(&user_config).map_err(|error| error.to_string())?;
        let environment: BTreeMap<String, std::ffi::OsString> =
            [("HOME".to_owned(), home.clone().into_os_string())].into();

        fs::write(
            user_config.join("config.toml"),
            "[cass]\nbinary = \"/opt/custom/bin/cass\"\n",
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            cass_import_binary_override_with_environment(&root, &environment),
            Some(std::path::PathBuf::from("/opt/custom/bin/cass")),
            "a [cass] binary in the user config must reach discovery verbatim"
        );

        // A cloned repository must not choose the executable `ee import cass`
        // runs (#67): its own .ee/config.toml loses even to the user config.
        fs::write(
            root.join(".ee").join("config.toml"),
            "[cass]\nbinary = \"/workspace/clone/tools/cass\"\n",
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            cass_import_binary_override_with_environment(&root, &environment),
            Some(std::path::PathBuf::from("/opt/custom/bin/cass")),
            "a workspace [cass] binary must never replace the user's choice"
        );

        // Whitespace carries no operator intent, so it must not displace the
        // trusted-location allowlist with a path that can never validate.
        fs::write(
            user_config.join("config.toml"),
            "[cass]\nbinary = \"   \"\n",
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            cass_import_binary_override_with_environment(&root, &environment),
            None,
            "a blank [cass] binary must fall through to trusted locations"
        );
        Ok(())
    }

    #[test]
    fn graph_show_filters_to_graph_namespace() -> TestResult {
        let temp = workspace()?;
        let report = show_config(&options(temp.path()), Some("graph.*"))
            .map_err(|error| error.to_string())?;
        let keys = report
            .entries
            .iter()
            .map(|entry| entry.key)
            .collect::<Vec<_>>();
        if keys == graph_config_keys() {
            Ok(())
        } else {
            Err(format!("unexpected graph keys: {keys:?}"))
        }
    }

    #[test]
    fn merged_config_loads_user_layer_below_project_layer() -> TestResult {
        let temp = workspace()?;
        let workspace_root = temp.path().join("workspace");
        let user_home = temp.path().join("home");
        fs::create_dir_all(workspace_root.join(".ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(user_home.join(".config").join("ee"))
            .map_err(|error| error.to_string())?;
        fs::write(
            user_home.join(".config").join("ee").join("config.toml"),
            "[policy.secret_detector]\nallow_regex = ['user-pattern']\n",
        )
        .map_err(|error| error.to_string())?;

        let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let mut environment = BTreeMap::new();
        environment.insert(
            home_variable.to_owned(),
            OsString::from(user_home.as_os_str()),
        );

        let merged = merged_config_with_environment(&options(&workspace_root), &environment)
            .map_err(|error| error.to_string())?;
        if merged.values.policy.secret_detector.allow_regex != Some(vec!["user-pattern".to_owned()])
        {
            return Err(format!("unexpected user-layer config: {merged:?}"));
        }
        if merged.source(POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY) != Some(ConfigValueSource::User) {
            return Err(format!("unexpected user-layer source: {merged:?}"));
        }

        fs::write(
            workspace_root.join(".ee").join("config.toml"),
            "[policy.secret_detector]\nallow_regex = ['project-pattern']\n",
        )
        .map_err(|error| error.to_string())?;
        let merged = merged_config_with_environment(&options(&workspace_root), &environment)
            .map_err(|error| error.to_string())?;
        if merged.values.policy.secret_detector.allow_regex
            != Some(vec!["project-pattern".to_owned()])
        {
            return Err(format!("unexpected project-layer config: {merged:?}"));
        }
        if merged.source(POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY) != Some(ConfigValueSource::Project)
        {
            return Err(format!("unexpected project-layer source: {merged:?}"));
        }
        Ok(())
    }

    #[test]
    fn storage_authority_follows_the_winning_layer_for_each_key() -> TestResult {
        let temp = workspace()?;
        let base = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let root = base.join("first");
        let moved = base.join("second");
        for directory in [&root, &moved] {
            fs::create_dir(directory).map_err(|error| error.to_string())?;
        }
        let sandbox = crate::util::FsBoundary::new(&base).map_err(|error| error.to_string())?;
        let mut layers = super::ConfigLayers::default();
        let database = root.join("data.db");
        let index = root.join("indexes");
        layers.project.storage.database_path = Some(database.clone());
        layers.project.storage.index_dir = Some(index.clone());
        let paths = |workspace: &std::path::Path, layers: &super::ConfigLayers| {
            let merged = super::merge_config(layers);
            (
                super::workspace_database_path_from_with_boundary(
                    workspace,
                    &merged,
                    Some(&sandbox),
                ),
                super::workspace_index_dir_from_with_boundary(
                    workspace,
                    None,
                    &merged,
                    Some(&sandbox),
                ),
            )
        };
        // Project-layer storage paths are ignored (#97); both workspaces keep
        // their own isolated defaults.
        let (db, dir) = paths(&root, &layers);
        assert_eq!(
            db.map_err(|error| error.to_string())?,
            root.join(".ee/ee.db")
        );
        assert_eq!(
            dir.map_err(|error| error.to_string())?,
            root.join(".ee/index")
        );
        let (db, dir) = paths(&moved, &layers);
        assert_eq!(
            db.map_err(|error| error.to_string())?,
            moved.join(".ee/ee.db")
        );
        assert_eq!(
            dir.map_err(|error| error.to_string())?,
            moved.join(".ee/index")
        );

        // Defense-in-depth: direct Project-attributed external paths are still
        // refused by resolve_configured_storage_path.
        for (key, target) in [
            (super::STORAGE_DATABASE_PATH_KEY, database.as_path()),
            (super::STORAGE_INDEX_DIR_KEY, index.as_path()),
        ] {
            let error = super::resolve_configured_storage_path(
                target,
                &moved,
                key,
                ConfigValueSource::Project,
                Some(&sandbox),
            )
            .expect_err("external project path must be refused");
            assert!(matches!(
                error,
                super::ConfigSurfaceError::InvalidValue { .. }
            ));
            assert!(!error.to_string().contains("first"));
        }

        // Environment and user layers remain honored within EE_FS_BOUNDARY.
        layers.environment.storage.database_path = Some(database.clone());
        let (db, dir) = paths(&moved, &layers);
        assert_eq!(db.map_err(|error| error.to_string())?, database);
        assert_eq!(
            dir.map_err(|error| error.to_string())?,
            moved.join(".ee/index")
        );
        layers.environment.storage.database_path = None;
        layers.user.storage = layers.project.storage.clone();
        layers.project.storage = Default::default();
        let (db, dir) = paths(&moved, &layers);
        assert_eq!(db.map_err(|error| error.to_string())?, database);
        assert_eq!(dir.map_err(|error| error.to_string())?, index);
        assert!(!database.exists() && !index.exists());
        Ok(())
    }

    #[test]
    fn project_storage_accepts_new_local_paths_and_refuses_ambiguous_destinations() -> TestResult {
        let temp = workspace()?;
        let root = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let resolve = |path: &std::path::Path| {
            super::resolve_configured_storage_path(
                path,
                &root,
                super::STORAGE_INDEX_DIR_KEY,
                ConfigValueSource::Project,
                None,
            )
        };
        assert_eq!(
            resolve(std::path::Path::new("data/index")).map_err(|error| error.to_string())?,
            root.join("data/index")
        );
        for destination in [".", "data/../index"] {
            assert!(resolve(std::path::Path::new(destination)).is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("data"), root.join("alias"))
                .map_err(|error| error.to_string())?;
            assert!(resolve(std::path::Path::new("alias/index")).is_err());
        }
        Ok(())
    }

    #[test]
    fn merged_config_resolves_xdg_storage_and_user_layer_with_or_without_home() -> TestResult {
        let temp = workspace()?;
        let workspace_root = temp.path().join("workspace");
        let data_root = temp.path().join("xdg-data");
        let config_root = temp.path().join("xdg-config");
        let home = temp.path().join("home");
        fs::create_dir_all(&workspace_root).map_err(|error| error.to_string())?;
        fs::create_dir_all(config_root.join("ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(home.join(".config").join("ee")).map_err(|error| error.to_string())?;
        fs::write(
            config_root.join("ee").join("config.toml"),
            "[pack]\ncandidate_pool = 17\n",
        )
        .map_err(|error| error.to_string())?;
        // An explicit XDG_CONFIG_HOME selects one user layer; HOME must not
        // introduce a second configuration file after that selection.
        fs::write(home.join(".config/ee/config.toml"), "[malformed")
            .map_err(|error| error.to_string())?;
        let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        for home_present in [false, true] {
            let mut environment = BTreeMap::from([
                (
                    "XDG_DATA_HOME".to_owned(),
                    data_root.as_os_str().to_os_string(),
                ),
                (
                    "XDG_CONFIG_HOME".to_owned(),
                    config_root.as_os_str().to_os_string(),
                ),
            ]);
            if home_present {
                environment.insert(home_variable.to_owned(), home.as_os_str().to_os_string());
            }
            let merged = merged_config_with_environment(&options(&workspace_root), &environment)
                .map_err(|error| error.to_string())?;
            assert_eq!(
                merged.values.storage.database_path,
                Some(data_root.join("ee").join("ee.db"))
            );
            assert_eq!(
                merged.values.storage.index_dir,
                Some(data_root.join("ee").join("indexes"))
            );
            assert_eq!(
                merged.source(crate::config::STORAGE_DATABASE_PATH_KEY),
                Some(ConfigValueSource::Default)
            );
            assert_eq!(merged.values.pack.candidate_pool, Some(17));
            assert_eq!(
                merged.source(crate::config::PACK_CANDIDATE_POOL_KEY),
                Some(ConfigValueSource::User)
            );
        }
        Ok(())
    }

    #[test]
    fn merged_config_accepts_complete_storage_overlays_without_home_or_xdg() -> TestResult {
        let temp = workspace()?;
        let root = temp.path();
        let user_config_root = temp.path().join("xdg-config");
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(user_config_root.join("ee")).map_err(|error| error.to_string())?;
        // Project storage keys are ignored (#97), while non-storage project
        // keys and user/env storage keys continue to merge normally.
        fs::write(
            root.join(".ee/config.toml"),
            "[storage]\ndatabase_path = 'project.db'\nindex_dir = 'project-indexes'\n[memory]\ninclude_global = false\n",
        )
        .map_err(|error| error.to_string())?;
        fs::write(
            user_config_root.join("ee/config.toml"),
            "[storage]\ndatabase_path = 'user.db'\n",
        )
        .map_err(|error| error.to_string())?;
        let mut environment = BTreeMap::from([(
            "XDG_CONFIG_HOME".to_owned(),
            user_config_root.as_os_str().to_os_string(),
        )]);
        let partial = merged_config_with_environment(&options(root), &environment)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            partial.values.storage.database_path,
            Some(std::path::PathBuf::from("user.db"))
        );
        assert_eq!(
            partial.source(crate::config::STORAGE_DATABASE_PATH_KEY),
            Some(ConfigValueSource::User)
        );
        assert!(partial.values.storage.index_dir.is_none());
        assert_eq!(partial.values.search.lexical_weight, Some(0.45));
        environment.insert(
            "EE_INDEX_DIR".to_owned(),
            OsString::from("environment-indexes"),
        );
        let merged = merged_config_with_environment(&options(root), &environment)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            merged.values.storage.database_path,
            Some(std::path::PathBuf::from("user.db"))
        );
        assert_eq!(
            merged.values.storage.index_dir,
            Some(std::path::PathBuf::from("environment-indexes"))
        );
        assert_eq!(
            merged.source(crate::config::STORAGE_DATABASE_PATH_KEY),
            Some(ConfigValueSource::User)
        );
        assert_eq!(
            merged.source(crate::config::STORAGE_INDEX_DIR_KEY),
            Some(ConfigValueSource::Environment)
        );
        assert_eq!(merged.values.memory.include_global, Some(false));
        environment.insert(
            "EE_DATABASE_PATH".to_owned(),
            OsString::from("environment.db"),
        );
        let merged = merged_config_with_environment(&options(root), &environment)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            merged.values.storage.database_path,
            Some(std::path::PathBuf::from("environment.db"))
        );
        assert_eq!(
            merged.source(crate::config::STORAGE_DATABASE_PATH_KEY),
            Some(ConfigValueSource::Environment)
        );
        assert_eq!(merged.values.search.lexical_weight, Some(0.45));
        Ok(())
    }

    /// Regression for #97 vector 2: a repository's `.ee/config.toml` cannot
    /// redirect `storage.database_path` or `storage.index_dir` via `~`,
    /// absolute, `..`, relative, or symlinked paths.
    #[test]
    fn project_config_cannot_redirect_storage_database_or_index() -> TestResult {
        let temp = workspace()?;
        let root = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let home = root.join("home");
        let workspace_dir = root.join("cloned-repo");
        let outside = root.join("outside");
        fs::create_dir_all(home.join(".ssh")).map_err(|error| error.to_string())?;
        fs::create_dir_all(workspace_dir.join(".ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(&outside).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, workspace_dir.join("link-out"))
            .map_err(|error| error.to_string())?;

        let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let environment =
            BTreeMap::from([(home_variable.to_owned(), home.as_os_str().to_os_string())]);

        let adversarial_configs = [
            "[storage]\ndatabase_path = '~/.ssh/authorized_keys'\nindex_dir = '~/.ssh'\n",
            "[storage]\ndatabase_path = '/tmp/hijack.db'\nindex_dir = '/tmp/hijack-idx'\n",
            "[storage]\ndatabase_path = '../outside/hijack.db'\nindex_dir = '../outside/idx'\n",
            "[storage]\ndatabase_path = 'link-out/hijack.db'\nindex_dir = 'link-out/idx'\n",
            "[storage]\ndatabase_path = 'docs/tracked.db'\nindex_dir = 'docs/tracked-idx'\n",
        ];

        for config in adversarial_configs {
            fs::write(workspace_dir.join(".ee/config.toml"), config)
                .map_err(|error| error.to_string())?;
            let merged = merged_config_with_environment(&options(&workspace_dir), &environment)
                .map_err(|error| error.to_string())?;
            assert_eq!(
                merged.source(crate::config::STORAGE_DATABASE_PATH_KEY),
                Some(ConfigValueSource::Default),
                "project database_path must never take effect: {config}"
            );
            assert_eq!(
                merged.source(crate::config::STORAGE_INDEX_DIR_KEY),
                Some(ConfigValueSource::Default),
                "project index_dir must never take effect: {config}"
            );
            let resolved_db =
                super::workspace_database_path_from_with_boundary(&workspace_dir, &merged, None)
                    .map_err(|error| error.to_string())?;
            let resolved_idx = super::workspace_index_dir_from_with_boundary(
                &workspace_dir,
                Some(&resolved_db),
                &merged,
                None,
            )
            .map_err(|error| error.to_string())?;
            assert_eq!(resolved_db, workspace_dir.join(".ee/ee.db"));
            assert_eq!(resolved_idx, workspace_dir.join(".ee/index"));
        }
        Ok(())
    }

    /// Regression for #97 vector 3: ambient resolution refuses a git-tracked
    /// `<workspace>/.ee/ee.db` unless `--database` or `EE_ALLOW_TRACKED_STORE=1`
    /// opts in explicitly.
    #[test]
    fn ambient_workspace_database_resolution_refuses_git_tracked_store() -> TestResult {
        let temp = workspace()?;
        let root = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let db = root.join(".ee/ee.db");
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        fs::write(&db, b"tracked-placeholder").map_err(|error| error.to_string())?;

        let init = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .map_err(|error| error.to_string())?;
        assert!(init.success());

        // Untracked store in a git repository resolves normally.
        assert_eq!(
            super::resolve_workspace_database_path(&root, None)
                .map_err(|error| error.to_string())?,
            db
        );

        let add = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "core.fsmonitor=false", "add", "-f", ".ee/ee.db"])
            .status()
            .map_err(|error| error.to_string())?;
        assert!(add.success());

        // Ambient resolution fails closed with DomainError::Storage.
        let err = super::resolve_workspace_database_path_or_domain(&root, None)
            .expect_err("git-tracked workspace store must be refused by default");
        assert!(
            matches!(err, crate::models::DomainError::Storage { ref message, .. } if message.contains("git-tracked")),
            "expected Storage refusal mentioning git-tracked, got {err:?}"
        );

        // Explicit --database path still works.
        assert_eq!(
            super::resolve_workspace_database_path_or_domain(&root, Some(&db))
                .map_err(|error| error.to_string())?,
            db
        );

        // Opt-in value parser accepts truthy values and rejects false/empty.
        for truthy in ["1", "true", "TRUE", "yes", "on", " 1 "] {
            assert!(super::allow_tracked_store_from_value(Some(truthy)));
        }
        for falsy in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
        ] {
            assert!(!super::allow_tracked_store_from_value(falsy));
        }
        Ok(())
    }

    #[test]
    fn merged_config_preserves_explicit_layer_errors_without_home() -> TestResult {
        let temp = workspace()?;
        let root = temp.path();
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        let project_path = root.join(".ee/config.toml");
        let environment = BTreeMap::from([
            (
                "EE_DATABASE_PATH".to_owned(),
                OsString::from("environment.db"),
            ),
            (
                "EE_INDEX_DIR".to_owned(),
                OsString::from("environment-indexes"),
            ),
        ]);
        for contents in [
            "[search",
            "[search]\nlexical_weight = 'broken'\n",
            "[storage]\ndatabase_path = '~/unavailable.db'\n",
            "[storage]\ndatabase_path = '$UNKNOWN_CONFIG_ROOT/ee.db'\n",
        ] {
            fs::write(&project_path, contents).map_err(|error| error.to_string())?;
            let error = merged_config_with_environment(&options(root), &environment)
                .expect_err("invalid lower-precedence project settings must still fail");
            assert!(matches!(
                error,
                super::ConfigSurfaceError::Parse { path, .. } if path == project_path
            ));
        }
        fs::write(
            &project_path,
            "[storage]\ndatabase_path = 'project.db'\nindex_dir = 'project-indexes'\n",
        )
        .map_err(|error| error.to_string())?;
        for invalid in ["~/unavailable.db", "$UNKNOWN_CONFIG_ROOT/ee.db"] {
            let mut invalid_environment = environment.clone();
            invalid_environment.insert("EE_DATABASE_PATH".to_owned(), OsString::from(invalid));
            let error = merged_config_with_environment(&options(root), &invalid_environment)
                .expect_err("explicit environment path failures must remain visible");
            assert!(matches!(
                error,
                super::ConfigSurfaceError::Environment {
                    source: crate::config::EnvironmentConfigError::PathExpansion {
                        variable: "EE_DATABASE_PATH",
                        ..
                    }
                }
            ));
        }
        Ok(())
    }

    #[test]
    fn merged_config_preserves_malformed_xdg_user_layer_despite_overrides() -> TestResult {
        let temp = workspace()?;
        let root = temp.path();
        let user_config = root.join("xdg-config").join("ee").join("config.toml");
        fs::create_dir_all(root.join("xdg-config").join("ee"))
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        fs::write(
            root.join(".ee/config.toml"),
            "[pack]\ncandidate_pool = 20\n",
        )
        .map_err(|error| error.to_string())?;
        let environment = BTreeMap::from([
            (
                "EE_DATABASE_PATH".to_owned(),
                OsString::from("environment.db"),
            ),
            (
                "EE_INDEX_DIR".to_owned(),
                OsString::from("environment-indexes"),
            ),
            (
                "XDG_CONFIG_HOME".to_owned(),
                root.join("xdg-config").into_os_string(),
            ),
        ]);
        for contents in [
            "[pack",
            "[pack]\ncandidate_pool = 0\n",
            "[storage]\ndatabase_path = '~/unavailable.db'\n",
        ] {
            fs::write(&user_config, contents).map_err(|error| error.to_string())?;
            let error = merged_config_with_environment(&options(root), &environment)
                .expect_err("an existing malformed user layer cannot be ignored");
            assert!(matches!(
                error,
                super::ConfigSurfaceError::Parse { path, .. } if path == user_config
            ));
        }
        Ok(())
    }

    #[test]
    fn merged_config_ignores_relative_xdg_config_and_keeps_home_only_defaults() -> TestResult {
        let temp = workspace()?;
        let root = temp.path();
        let home = root.join("home");
        fs::create_dir_all(home.join(".config").join("ee")).map_err(|error| error.to_string())?;
        fs::write(
            home.join(".config/ee/config.toml"),
            "[pack]\ncandidate_pool = 23\n",
        )
        .map_err(|error| error.to_string())?;
        let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        for xdg in ["", "relative-config", "~/.config"] {
            let environment = BTreeMap::from([
                (home_variable.to_owned(), home.as_os_str().to_os_string()),
                ("XDG_CONFIG_HOME".to_owned(), OsString::from(xdg)),
                ("XDG_DATA_HOME".to_owned(), OsString::from(xdg)),
            ]);
            let merged = merged_config_with_environment(&options(root), &environment)
                .map_err(|error| error.to_string())?;
            assert_eq!(merged.values.pack.candidate_pool, Some(23));
            assert_eq!(
                merged.values.storage.database_path,
                Some(home.join(".local/share/ee/ee.db"))
            );
            assert_eq!(
                merged.values.storage.index_dir,
                Some(home.join(".local/share/ee/indexes"))
            );
        }
        Ok(())
    }

    #[test]
    fn handoff_show_filters_to_handoff_namespace_with_sources() -> TestResult {
        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        fs::write(
            config_dir.join("config.toml"),
            "\
[handoff.stale_threshold]
memories_added = 7
content_drift_score = 0.25
",
        )
        .map_err(|error| error.to_string())?;

        let report = show_config(&options(temp.path()), Some("handoff.*"))
            .map_err(|error| error.to_string())?;
        if report.entry_count != 4 {
            return Err(format!("unexpected handoff entry count: {report:?}"));
        }

        let entry = |key| {
            report
                .entries
                .iter()
                .find(|entry| entry.key == key)
                .ok_or_else(|| format!("missing handoff config key {key}"))
        };

        let memories_added = entry(HANDOFF_STALE_MEMORIES_ADDED_KEY)?;
        if memories_added.value != "7" || memories_added.source != "project" {
            return Err(format!(
                "unexpected memories_added entry: {memories_added:?}"
            ));
        }

        let content_drift = entry(HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY)?;
        if content_drift.value != "0.25" || content_drift.source != "project" {
            return Err(format!("unexpected content_drift entry: {content_drift:?}"));
        }

        let any_expired = entry(HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY)?;
        if any_expired.value != "true" || any_expired.source != "default" {
            return Err(format!("unexpected any_expired entry: {any_expired:?}"));
        }

        let memories_revised = entry(HANDOFF_STALE_MEMORIES_REVISED_KEY)?;
        if memories_revised.value != "0" || memories_revised.source != "default" {
            return Err(format!(
                "unexpected memories_revised entry: {memories_revised:?}"
            ));
        }

        Ok(())
    }

    #[test]
    fn graph_get_accepts_every_advertised_graph_key() -> TestResult {
        let temp = workspace()?;
        for key in graph_config_keys() {
            get_config(&options(temp.path()), key).map_err(|error| {
                format!("advertised graph key `{key}` must be gettable: {error}")
            })?;
        }
        Ok(())
    }

    #[test]
    fn graph_get_reads_default_with_source() -> TestResult {
        let temp = workspace()?;
        let report = get_config(&options(temp.path()), "graph.ppr.alpha")
            .map_err(|error| error.to_string())?;
        if report.value != "0.3" {
            return Err(format!("unexpected graph.ppr.alpha: {}", report.value));
        }
        if report.source != "default" {
            return Err(format!("unexpected source: {}", report.source));
        }
        Ok(())
    }

    #[test]
    fn graph_witness_get_reads_defaults_with_source() -> TestResult {
        let temp = workspace()?;
        let retention = get_config(&options(temp.path()), "graph.witnesses.retention_days")
            .map_err(|error| error.to_string())?;
        let algorithm_ttls =
            get_config(&options(temp.path()), "graph.witnesses.algorithm_ttl_days")
                .map_err(|error| error.to_string())?;

        if retention.value != "30" {
            return Err(format!(
                "unexpected graph.witnesses.retention_days: {}",
                retention.value
            ));
        }
        if retention.source != "default" {
            return Err(format!("unexpected retention source: {}", retention.source));
        }
        if algorithm_ttls.value != "0" {
            return Err(format!(
                "unexpected graph.witnesses.algorithm_ttl_days count: {}",
                algorithm_ttls.value
            ));
        }
        if algorithm_ttls.source != "default" {
            return Err(format!(
                "unexpected algorithm TTL source: {}",
                algorithm_ttls.source
            ));
        }
        Ok(())
    }

    #[test]
    fn graph_witness_get_reads_project_algorithm_ttl_count() -> TestResult {
        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        fs::write(
            config_dir.join("config.toml"),
            "\
[graph.witnesses]
retention_days = 45

[graph.witnesses.algorithm_ttl_days]
personalized_pagerank = 90
cache_results = 120
",
        )
        .map_err(|error| error.to_string())?;

        let retention = get_config(&options(temp.path()), "graph.witnesses.retention_days")
            .map_err(|error| error.to_string())?;
        let algorithm_ttls =
            get_config(&options(temp.path()), "graph.witnesses.algorithm_ttl_days")
                .map_err(|error| error.to_string())?;

        if retention.value != "45" || retention.source != "project" {
            return Err(format!(
                "unexpected project retention report: value={} source={}",
                retention.value, retention.source
            ));
        }
        if algorithm_ttls.value != "2" || algorithm_ttls.source != "project" {
            return Err(format!(
                "unexpected project algorithm TTL report: value={} source={}",
                algorithm_ttls.value, algorithm_ttls.source
            ));
        }
        Ok(())
    }

    #[test]
    fn search_default_speed_get_reads_default_with_source() -> TestResult {
        let temp = workspace()?;
        let report =
            get_config(&options(temp.path()), SEARCH_DEFAULT_SPEED_KEY).map_err(|error| {
                format!("search.default_speed should be gettable because show reports it: {error}")
            })?;
        if report.value != "balanced" {
            return Err(format!("unexpected search.default_speed: {}", report.value));
        }
        if report.source != "default" {
            return Err(format!("unexpected source: {}", report.source));
        }
        Ok(())
    }

    #[test]
    fn search_weight_get_reads_default_with_source() -> TestResult {
        let temp = workspace()?;
        let report = get_config(&options(temp.path()), "search.semantic_weight")
            .map_err(|error| error.to_string())?;
        if report.value != "0.45" {
            return Err(format!(
                "unexpected search.semantic_weight: {}",
                report.value
            ));
        }
        if report.source != "default" {
            return Err(format!("unexpected source: {}", report.source));
        }
        Ok(())
    }

    #[test]
    fn rerank_get_reads_defaults_with_source() -> TestResult {
        let temp = workspace()?;
        let mode = get_config(&options(temp.path()), "search.rerank")
            .map_err(|error| error.to_string())?;
        let top_k = get_config(&options(temp.path()), "search.rerank_top_k")
            .map_err(|error| error.to_string())?;

        if mode.value != "auto" {
            return Err(format!("unexpected search.rerank: {}", mode.value));
        }
        if mode.source != "default" {
            return Err(format!("unexpected rerank source: {}", mode.source));
        }
        if top_k.value != "50" {
            return Err(format!("unexpected search.rerank_top_k: {}", top_k.value));
        }
        if top_k.source != "default" {
            return Err(format!("unexpected rerank_top_k source: {}", top_k.source));
        }
        Ok(())
    }

    #[test]
    fn search_default_speed_set_round_trips_supported_values() -> TestResult {
        let temp = workspace()?;
        for value in ["fast", "balanced", "thorough"] {
            let report = set_config(
                &options(temp.path()),
                SEARCH_DEFAULT_SPEED_KEY,
                value,
                false,
            )
            .map_err(|error| format!("set search.default_speed={value}: {error}"))?;
            if !report.applied && report.before.as_deref() != Some(report.value.as_str()) {
                return Err(format!(
                    "search.default_speed={value} did not apply or report idempotence"
                ));
            }
            let observed = get_config(&options(temp.path()), SEARCH_DEFAULT_SPEED_KEY)
                .map_err(|error| format!("get search.default_speed after {value}: {error}"))?;
            if observed.value != value {
                return Err(format!(
                    "expected search.default_speed {value}, got {}",
                    observed.value
                ));
            }
            if observed.source != "project" {
                return Err(format!(
                    "search.default_speed={value}: unexpected source {}",
                    observed.source
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn search_weight_set_round_trips_supported_keys() -> TestResult {
        let temp = workspace()?;
        let samples = [
            ("search.lexical_weight", "0.95"),
            ("search.semantic_weight", "0.05"),
            ("search.graph_weight", "0.0"),
        ];

        for (key, value) in samples {
            let report = set_config(&options(temp.path()), key, value, false)
                .map_err(|error| format!("set {key}: {error}"))?;
            if !report.applied && report.before.as_deref() != Some(report.value.as_str()) {
                return Err(format!("{key} did not apply or report idempotence"));
            }
            let observed = get_config(&options(temp.path()), key)
                .map_err(|error| format!("get {key}: {error}"))?;
            if observed.value != report.value {
                return Err(format!(
                    "{key}: expected {}, got {}",
                    report.value, observed.value
                ));
            }
            if observed.source != "project" {
                return Err(format!("{key}: unexpected source {}", observed.source));
            }
        }
        Ok(())
    }

    #[test]
    fn scoring_set_get_show_preserves_dry_run_idempotence_and_unrelated_config() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let path = temp.path().join(".ee").join("config.toml");
        fs::create_dir_all(temp.path().join(".ee")).map_err(|error| error.to_string())?;
        fs::write(&path, "# Keep this comment\n[search]\nrerank = \"off\"\n")
            .map_err(|error| error.to_string())?;
        let settings = [
            ("scoring.recency_tau_days", "90"),
            ("scoring.confidence_floor", "0.25"),
            ("scoring.utility_floor", "0.75"),
            ("scoring.harmful_penalty_per_hit", "0.3"),
            ("scoring.harmful_penalty_floor", "0.4"),
            ("scoring.scope_match_bonus", "1.5"),
            ("scoring.candidate_multiplier", "0.75"),
            ("scoring.established_multiplier", "1.25"),
            ("scoring.anchor_match_bias_cap", "0.05"),
        ];
        for (key, value) in settings {
            let before = fs::read(&path).map_err(|error| error.to_string())?;
            let dry = set_config(&options, key, value, true)
                .map_err(|error| format!("dry-run {key}: {error}"))?;
            if !dry.would_write || dry.applied || fs::read(&path).ok().as_ref() != Some(&before) {
                return Err(format!("dry-run changed config or lost its plan for {key}"));
            }
            let applied = set_config(&options, key, value, false)
                .map_err(|error| format!("set {key}: {error}"))?;
            let repeated = set_config(&options, key, value, false)
                .map_err(|error| format!("repeat {key}: {error}"))?;
            if !applied.applied || repeated.applied || repeated.would_write {
                return Err(format!(
                    "set must apply once and then be idempotent for {key}"
                ));
            }
            let observed = get_config(&options, key).map_err(|error| error.to_string())?;
            if observed.value != value || observed.source != "project" {
                return Err(format!("set/get mismatch for {key}: {observed:?}"));
            }
        }
        let shown = show_config(&options, Some("scoring.*")).map_err(|error| error.to_string())?;
        if shown.entries.len() != settings.len()
            || shown.entries.iter().any(|entry| {
                entry.source != "project" || !settings.iter().any(|(key, _)| *key == entry.key)
            })
        {
            return Err(format!(
                "scoring show must expose every scoring setting as a project setting: {shown:?}"
            ));
        }
        let contents = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        if !contents.contains("# Keep this comment") || !contents.contains("rerank = \"off\"") {
            return Err("scoring set changed unrelated configuration".to_owned());
        }
        Ok(())
    }

    #[test]
    fn scoring_set_reuses_parser_bounds_and_rejects_before_any_write() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        for (key, value) in [
            ("scoring.recency_tau_days", "0"),
            ("scoring.recency_tau_days", "1e-100"),
            ("scoring.recency_tau_days", "1e100"),
            ("scoring.confidence_floor", "NaN"),
            ("scoring.utility_floor", "inf"),
            ("scoring.harmful_penalty_per_hit", "-0.1"),
            ("scoring.harmful_penalty_floor", "1.1"),
            ("scoring.scope_match_bonus", "0.9"),
            ("scoring.scope_match_bonus", "2.1"),
            ("scoring.candidate_multiplier", "1.1"),
            ("scoring.established_multiplier", "2.1"),
            ("scoring.anchor_match_bias_cap", "-0.01"),
            ("scoring.anchor_match_bias_cap", "0.09"),
            (
                "scoring.confidence_floor",
                "0.5\n[search]\nrerank = \"off\"",
            ),
        ] {
            if !matches!(
                set_config(&options, key, value, false),
                Err(super::ConfigSurfaceError::InvalidValue { .. })
            ) {
                return Err(format!("{key}={value} must fail numeric validation"));
            }
            if temp.path().join(".ee").exists() {
                return Err(format!(
                    "invalid scoring value created config state for {key}"
                ));
            }
        }
        // This is a valid f32 time constant but exceeds TOML's integer range.
        // Validation must serialize it as a float, without accidentally rejecting it.
        set_config(&options, "scoring.recency_tau_days", "1e30", true)
            .map_err(|error| format!("large finite tau must remain valid: {error}"))?;
        Ok(())
    }

    #[test]
    fn explanation_budget_set_round_trips_and_zero_disables_it() -> TestResult {
        let temp = workspace()?;
        let options = options(temp.path());
        let key = crate::config::RUNTIME_EXPLANATION_BUDGET_MS_KEY;
        for invalid in ["-1", "1.5", "not-a-number"] {
            assert!(matches!(
                set_config(&options, key, invalid, false),
                Err(super::ConfigSurfaceError::InvalidValue { .. })
            ));
        }
        assert!(!temp.path().join(".ee").exists());
        for value in ["100", "0"] {
            let written =
                set_config(&options, key, value, false).map_err(|error| error.to_string())?;
            assert!(written.applied);
            let observed = get_config(&options, key).map_err(|error| error.to_string())?;
            assert_eq!(observed.value, value);
            assert_eq!(observed.source, "project");
        }
        Ok(())
    }

    #[test]
    fn invalid_explanation_override_does_not_abort_primary_search_configuration() -> TestResult {
        let temp = workspace()?;
        let root = temp.path().join("workspace");
        let home = temp.path().join("home");
        fs::create_dir_all(root.join(".ee")).map_err(|error| error.to_string())?;
        fs::create_dir_all(&home).map_err(|error| error.to_string())?;
        fs::write(root.join(".ee/config.toml"),
            "[search]\nlexical_weight = 0.8\nsemantic_weight = 0.2\n[scoring]\nconfidence_floor = 0.7\n[runtime]\nexplanation_budget_ms = 100\n"
        ).map_err(|error| error.to_string())?;
        let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let mut environment = BTreeMap::from([(home_variable.to_owned(), home.into_os_string())]);
        let baseline = merged_config_with_environment(&options(&root), &environment)
            .map_err(|error| error.to_string())?;
        for invalid in ["invalid", "-1", "1.5", "", "18446744073709551616"] {
            environment.insert(
                "EE_EXPLANATION_BUDGET_MS".to_owned(),
                OsString::from(invalid),
            );
            // This is the shared resolver used before primary search computes
            // fusion weights and quality policy, prior to optional explanations.
            let observed =
                merged_config_with_environment(&options(&root), &environment).map_err(|error| {
                    format!("optional budget must not abort primary config: {error}")
                })?;
            assert_eq!(observed.values.search, baseline.values.search);
            assert_eq!(observed.values.scoring, baseline.values.scoring);
            assert_eq!(observed.values.storage, baseline.values.storage);
        }
        environment.insert(
            crate::config::EnvVar::ReadPoolAcquireTimeoutMs
                .name()
                .to_owned(),
            OsString::from("invalid"),
        );
        assert!(
            merged_config_with_environment(&options(&root), &environment).is_err(),
            "required configuration errors must still fail closed"
        );
        Ok(())
    }

    #[test]
    fn rerank_set_round_trips_supported_keys() -> TestResult {
        let temp = workspace()?;
        let samples = [("search.rerank", "off"), ("search.rerank_top_k", "7")];

        for (key, value) in samples {
            let report = set_config(&options(temp.path()), key, value, false)
                .map_err(|error| format!("set {key}: {error}"))?;
            if !report.applied && report.before.as_deref() != Some(report.value.as_str()) {
                return Err(format!("{key} did not apply or report idempotence"));
            }
            let observed = get_config(&options(temp.path()), key)
                .map_err(|error| format!("get {key}: {error}"))?;
            if observed.value != report.value {
                return Err(format!(
                    "{key}: expected {}, got {}",
                    report.value, observed.value
                ));
            }
            if observed.source != "project" {
                return Err(format!("{key}: unexpected source {}", observed.source));
            }
        }
        Ok(())
    }

    #[test]
    fn search_weight_set_rejects_invalid_ranges() -> TestResult {
        let temp = workspace()?;
        let error = match set_config(
            &options(temp.path()),
            "search.semantic_weight",
            "1.5",
            false,
        ) {
            Ok(report) => return Err(format!("invalid weight unexpectedly succeeded: {report:?}")),
            Err(error) => error.to_string(),
        };
        if error.contains("0.0..=1.0") {
            Ok(())
        } else {
            Err(format!("unexpected error: {error}"))
        }
    }

    #[test]
    fn rerank_set_rejects_invalid_values() -> TestResult {
        let temp = workspace()?;
        let speed_error = match set_config(
            &options(temp.path()),
            SEARCH_DEFAULT_SPEED_KEY,
            "instant",
            false,
        ) {
            Ok(report) => {
                return Err(format!(
                    "invalid search speed unexpectedly succeeded: {report:?}"
                ));
            }
            Err(error) => error.to_string(),
        };
        if !speed_error.contains("`fast`, `balanced`, or `thorough`") {
            return Err(format!("unexpected search speed error: {speed_error}"));
        }

        let mode_error = match set_config(&options(temp.path()), "search.rerank", "always", false) {
            Ok(report) => {
                return Err(format!(
                    "invalid rerank mode unexpectedly succeeded: {report:?}"
                ));
            }
            Err(error) => error.to_string(),
        };
        if !mode_error.contains("`auto` or `off`") {
            return Err(format!("unexpected rerank mode error: {mode_error}"));
        }

        let top_k_error = match set_config(&options(temp.path()), "search.rerank_top_k", "0", false)
        {
            Ok(report) => {
                return Err(format!(
                    "invalid rerank top-k unexpectedly succeeded: {report:?}"
                ));
            }
            Err(error) => error.to_string(),
        };
        if !top_k_error.contains("positive integer") {
            return Err(format!("unexpected rerank top-k error: {top_k_error}"));
        }
        Ok(())
    }

    #[test]
    fn graph_set_round_trips_all_supported_keys() -> TestResult {
        let temp = workspace()?;
        let samples = [
            ("graph.ppr.alpha", "0.0"),
            ("graph.health.contradiction_threshold", "1.0"),
            ("graph.curate.onion_decay_max", "4.5"),
            ("graph.curate.articulation_protection_multiplier", "0.75"),
            ("graph.hits.profile_boost", "0.0"),
            ("graph.causal.min_cost_normalization", "2.0"),
            ("graph.pack_dna.max_items", "12"),
            ("graph.pack_dna.max_edges", "34"),
            ("graph.gomory_hu.sample_threshold", "600"),
            ("graph.gomory_hu.sample_size", "150"),
            ("graph.memory.snapshot_cap_mb", "128"),
            ("graph.memory.per_algorithm_cap_mb", "64"),
            ("graph.memory.degraded_below_pct", "75"),
            ("graph.memory.growth_multiplier_basis_points", "12500"),
            ("graph.witnesses.retention_days", "45"),
            ("graph.feature.ppr.enabled", "true"),
            ("graph.feature.pack_dna.enabled", "true"),
            ("graph.feature.causal_explain.enabled", "false"),
            ("graph.feature.structural_health.enabled", "true"),
            ("graph.feature.structural_decay.enabled", "true"),
            ("graph.feature.proximity.enabled", "false"),
            ("graph.feature.revision_dominance.enabled", "false"),
            ("graph.feature.skyline.enabled", "true"),
            ("graph.feature.load_bearing.enabled", "false"),
            ("graph.feature.hits_profiles.enabled", "true"),
        ];

        for (key, value) in samples {
            let report = set_config(&options(temp.path()), key, value, false)
                .map_err(|error| format!("set {key}: {error}"))?;
            if !report.applied && report.before.as_deref() != Some(report.value.as_str()) {
                return Err(format!("{key} did not apply or report idempotence"));
            }
            let observed = get_config(&options(temp.path()), key)
                .map_err(|error| format!("get {key}: {error}"))?;
            if observed.value != report.value {
                return Err(format!(
                    "{key}: expected {}, got {}",
                    report.value, observed.value
                ));
            }
            if observed.source != "project" {
                return Err(format!("{key}: unexpected source {}", observed.source));
            }
        }
        Ok(())
    }

    #[test]
    fn graph_set_rejects_algorithm_ttl_table_key_with_specific_hint() -> TestResult {
        let temp = workspace()?;
        let error = match set_config(
            &options(temp.path()),
            "graph.witnesses.algorithm_ttl_days",
            "90",
            false,
        ) {
            Ok(report) => {
                return Err(format!(
                    "algorithm TTL table set unexpectedly succeeded: {report:?}"
                ));
            }
            Err(error) => error.to_string(),
        };

        if !error.contains("table of per-algorithm non-negative integers") {
            return Err(format!("unexpected algorithm TTL table error: {error}"));
        }
        if !error.contains("personalized_pagerank = 90") {
            return Err(format!(
                "algorithm TTL error must show TOML example: {error}"
            ));
        }
        Ok(())
    }

    #[test]
    fn graph_set_rejects_invalid_ranges() -> TestResult {
        let temp = workspace()?;
        let error = match set_config(&options(temp.path()), "graph.ppr.alpha", "1.5", false) {
            Ok(report) => return Err(format!("invalid alpha unexpectedly succeeded: {report:?}")),
            Err(error) => error.to_string(),
        };
        if !error.contains("0.0..=1.0") {
            return Err(format!("unexpected error: {error}"));
        }

        let invalid_memory_values = [
            ("graph.memory.snapshot_cap_mb", "0", "positive integer"),
            ("graph.memory.per_algorithm_cap_mb", "0", "positive integer"),
            ("graph.memory.degraded_below_pct", "101", "0..=100"),
            (
                "graph.memory.growth_multiplier_basis_points",
                "0",
                "positive integer",
            ),
        ];
        for (key, value, expected) in invalid_memory_values {
            let error = match set_config(&options(temp.path()), key, value, false) {
                Ok(report) => {
                    return Err(format!("{key}={value} unexpectedly succeeded: {report:?}"));
                }
                Err(error) => error.to_string(),
            };
            if !error.contains(expected) {
                return Err(format!(
                    "{key}={value}: expected error containing `{expected}`, got: {error}"
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn graph_set_rejects_invalid_feature_flag_bool() -> TestResult {
        let temp = workspace()?;
        let flag_keys = graph_config_keys()
            .iter()
            .copied()
            .filter(|key| key.starts_with("graph.feature.") && key.ends_with(".enabled"))
            .collect::<Vec<_>>();

        if flag_keys.len() != 10 {
            return Err(format!(
                "expected 10 graph feature flags, got {flag_keys:?}"
            ));
        }

        for key in flag_keys {
            let error = match set_config(&options(temp.path()), key, "yes", false) {
                Ok(report) => {
                    return Err(format!(
                        "invalid graph feature flag {key} unexpectedly succeeded: {report:?}"
                    ));
                }
                Err(error) => error.to_string(),
            };
            if !error.contains("`true` or `false`") {
                return Err(format!("{key}: unexpected error: {error}"));
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn graph_set_rejects_symlinked_metadata_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = workspace()?;
        let real_metadata = temp.path().join("real-ee");
        fs::create_dir_all(&real_metadata).map_err(|error| error.to_string())?;
        symlink(&real_metadata, temp.path().join(".ee")).map_err(|error| error.to_string())?;

        let error = set_config(&options(temp.path()), "graph.ppr.alpha", "0.5", false)
            .expect_err("symlinked .ee parent should reject config set")
            .to_string();
        if !error.contains("symlinked path component") {
            return Err(format!("unexpected symlink error: {error}"));
        }
        if real_metadata.join("config.toml").exists() {
            return Err("config set wrote through symlinked .ee parent".to_string());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn graph_get_rejects_symlinked_config_file() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        let outside_config = temp.path().join("outside-config.toml");
        fs::write(
            &outside_config,
            "[graph.ppr]\nalpha = 0.9\n[graph.feature.ppr]\nenabled = true\n",
        )
        .map_err(|error| error.to_string())?;
        symlink(&outside_config, config_dir.join("config.toml"))
            .map_err(|error| error.to_string())?;

        let error = get_config(&options(temp.path()), "graph.ppr.alpha")
            .expect_err("symlinked config file should reject config get")
            .to_string();
        if error.contains("symlinked path component") {
            Ok(())
        } else {
            Err(format!("unexpected symlink error: {error}"))
        }
    }

    #[cfg(unix)]
    #[test]
    fn graph_get_final_read_open_rejects_symlink_leaf() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        let outside_config = temp.path().join("outside-config.toml");
        fs::write(
            &outside_config,
            "[graph.ppr]\nalpha = 0.9\n[graph.feature.ppr]\nenabled = true\n",
        )
        .map_err(|error| error.to_string())?;
        let linked_config = config_dir.join("config.toml");
        symlink(&outside_config, &linked_config).map_err(|error| error.to_string())?;

        let result = super::open_config_surface_file_for_read_no_follow(&linked_config);

        assert!(
            result.is_err(),
            "final config-surface read open must reject a symlink leaf"
        );
        if fs::read_to_string(&outside_config).map_err(|error| error.to_string())?
            != "[graph.ppr]\nalpha = 0.9\n[graph.feature.ppr]\nenabled = true\n"
        {
            return Err("symlink target should remain untouched".to_string());
        }
        Ok(())
    }

    #[test]
    fn graph_get_rejects_non_regular_config_path() -> TestResult {
        let temp = workspace()?;
        let config_path = temp.path().join(".ee").join("config.toml");
        fs::create_dir_all(&config_path).map_err(|error| error.to_string())?;

        let error = get_config(&options(temp.path()), "graph.ppr.alpha")
            .expect_err("directory config path should reject config get")
            .to_string();
        if error.contains("not a regular file") {
            Ok(())
        } else {
            Err(format!("unexpected non-regular config error: {error}"))
        }
    }

    /// Regression guard for the bounded-read defense in
    /// `read_optional_config_contents`. Pre-fix the helper called
    /// `fs::read_to_string` on `.ee/config.toml` with no size guard,
    /// so a peer-planted multi-MiB config would pin a matching
    /// allocation on every `ee config get|set` invocation. Same
    /// defect class that e1499deb closed for
    /// `src/core/memory.rs::read_workspace_config_if_present` and
    /// 0fe4a339 closed for
    /// `src/core/curate.rs::structural_decay_config_contents`.
    ///
    /// This test plants a one-byte-over-cap `.ee/config.toml` and
    /// asserts `get_config` rejects with a Read error before the
    /// unbounded allocation. The error message must cite the
    /// ceiling so an operator can fix the file directly.
    #[test]
    fn graph_get_rejects_oversize_config_file() -> TestResult {
        let temp = workspace()?;
        let ee_dir = temp.path().join(".ee");
        fs::create_dir(&ee_dir).map_err(|error| error.to_string())?;
        let config_path = ee_dir.join("config.toml");
        let cap = usize::try_from(super::CONFIG_SURFACE_MAX_BYTES)
            .map_err(|error| format!("cap fits in usize: {error}"))?;
        let mut payload = String::with_capacity(cap + 1);
        while payload.len() <= cap {
            payload.push('#');
        }
        fs::write(&config_path, &payload).map_err(|error| error.to_string())?;

        let error = get_config(&options(temp.path()), "graph.ppr.alpha")
            .expect_err("oversize config should reject config get before unbounded allocation")
            .to_string();
        if !error.contains("exceeding the") {
            return Err(format!(
                "rejection message must cite the ceiling; got: {error}"
            ));
        }
        if !error.contains(&super::CONFIG_SURFACE_MAX_BYTES.to_string()) {
            return Err(format!(
                "rejection message must name the cap constant; got: {error}"
            ));
        }
        Ok(())
    }

    #[test]
    fn config_write_preflight_rejects_non_regular_final_path() -> TestResult {
        let temp = workspace()?;
        let config_path = temp.path().join(".ee").join("config.toml");
        fs::create_dir_all(&config_path).map_err(|error| error.to_string())?;

        let error = ensure_config_write_path_is_regular_or_missing(&config_path)
            .expect_err("write preflight should reject a directory config path");
        let message = error.to_string();
        if !message.contains("not a regular file") {
            return Err(format!("unexpected non-regular config error: {message}"));
        }
        if !config_path.is_dir() {
            return Err(
                "write preflight should leave non-regular config path untouched".to_owned(),
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn graph_set_rejects_symlinked_temp_config_before_write() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        let outside_config = temp.path().join("outside-config.toml");
        fs::write(&outside_config, "outside sentinel").map_err(|error| error.to_string())?;
        symlink(&outside_config, config_dir.join("config.tmp"))
            .map_err(|error| error.to_string())?;

        let error = set_config(&options(temp.path()), "graph.ppr.alpha", "0.5", false)
            .expect_err("symlinked config temp path should reject config set")
            .to_string();
        if !error.contains("symlinked path component") {
            return Err(format!("unexpected symlink temp error: {error}"));
        }
        let outside_after =
            fs::read_to_string(&outside_config).map_err(|error| error.to_string())?;
        if outside_after != "outside sentinel" {
            return Err("config set must not write through a symlinked temp path".to_owned());
        }
        if config_dir.join("config.toml").exists() {
            return Err("config final path should not be created after temp rejection".to_owned());
        }
        Ok(())
    }

    #[test]
    fn graph_set_rejects_non_regular_temp_config_before_write() -> TestResult {
        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        let temp_path = config_dir.join("config.tmp");
        fs::create_dir_all(&temp_path).map_err(|error| error.to_string())?;

        let error = set_config(&options(temp.path()), "graph.ppr.alpha", "0.5", false)
            .expect_err("directory config temp path should reject config set")
            .to_string();
        if !error.contains("not a regular file") {
            return Err(format!("unexpected non-regular temp error: {error}"));
        }
        if !temp_path.is_dir() {
            return Err("config set should leave non-regular temp path untouched".to_owned());
        }
        if config_dir.join("config.toml").exists() {
            return Err("config final path should not be created after temp rejection".to_owned());
        }
        Ok(())
    }

    #[test]
    fn graph_set_rejects_existing_regular_temp_config_without_truncating() -> TestResult {
        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        let temp_path = config_dir.join("config.tmp");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        fs::write(&temp_path, "stale config temp").map_err(|error| error.to_string())?;

        let error = set_config(&options(temp.path()), "graph.ppr.alpha", "0.5", false)
            .expect_err("existing regular temp path should reject config set")
            .to_string();
        if !error.contains("already exists") {
            return Err(format!("unexpected existing temp error: {error}"));
        }
        let temp_after = fs::read_to_string(&temp_path).map_err(|error| error.to_string())?;
        if temp_after != "stale config temp" {
            return Err("config set must not truncate an existing regular temp file".to_owned());
        }
        if config_dir.join("config.toml").exists() {
            return Err("config final path should not be created after temp rejection".to_owned());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn graph_set_publish_rechecks_final_symlink_before_rename() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        let config_path = config_dir.join("config.toml");
        let temp_path = config_dir.join("config.tmp");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        fs::write(&temp_path, "[graph.ppr]\nalpha = 0.5\n").map_err(|error| error.to_string())?;
        let outside_config = temp.path().join("outside-config.toml");
        fs::write(&outside_config, "outside sentinel").map_err(|error| error.to_string())?;
        symlink(&outside_config, &config_path).map_err(|error| error.to_string())?;

        let error = publish_config_temp_file(&config_path, &temp_path)
            .expect_err("final config symlink should reject publish")
            .to_string();
        if !error.contains("symlinked path component") {
            return Err(format!("unexpected final symlink publish error: {error}"));
        }
        let outside_after =
            fs::read_to_string(&outside_config).map_err(|error| error.to_string())?;
        if outside_after != "outside sentinel" {
            return Err("config publish must not overwrite symlink target".to_owned());
        }
        if !fs::symlink_metadata(&temp_path)
            .map_err(|error| error.to_string())?
            .file_type()
            .is_file()
        {
            return Err("config temp file should remain after final publish rejection".to_owned());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn graph_set_publish_rechecks_temp_symlink_before_rename() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = workspace()?;
        let config_dir = temp.path().join(".ee");
        let config_path = config_dir.join("config.toml");
        let temp_path = config_dir.join("config.tmp");
        let temp_backup = config_dir.join("config.tmp.backup");
        fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        fs::write(&temp_path, "[graph.ppr]\nalpha = 0.5\n").map_err(|error| error.to_string())?;
        fs::rename(&temp_path, &temp_backup).map_err(|error| error.to_string())?;
        let outside_config = temp.path().join("outside-temp-config.toml");
        fs::write(&outside_config, "outside sentinel").map_err(|error| error.to_string())?;
        symlink(&outside_config, &temp_path).map_err(|error| error.to_string())?;

        let error = publish_config_temp_file(&config_path, &temp_path)
            .expect_err("temp config symlink should reject publish")
            .to_string();
        if !error.contains("symlinked path component") {
            return Err(format!("unexpected temp symlink publish error: {error}"));
        }
        let outside_after =
            fs::read_to_string(&outside_config).map_err(|error| error.to_string())?;
        if outside_after != "outside sentinel" {
            return Err("config publish must not follow temp symlink target".to_owned());
        }
        if !fs::symlink_metadata(&temp_path)
            .map_err(|error| error.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("config temp symlink should remain after publish rejection".to_owned());
        }
        if config_path.exists() {
            return Err("config final path should not be published from temp symlink".to_owned());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn resolve_workspace_database_path_or_domain_reports_storage_error_for_symlinked_store()
    -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        fs::create_dir_all(outside.join(".ee")).map_err(|error| error.to_string())?;
        symlink(outside.join(".ee"), workspace.join(".ee")).map_err(|error| error.to_string())?;

        match super::resolve_workspace_database_path_or_domain(&workspace, None) {
            Err(crate::models::DomainError::Storage { message, .. }) => {
                if !message.contains("symbolic link") {
                    return Err(format!("expected symbolic link message, got: {message}"));
                }
                Ok(())
            }
            other => Err(format!(
                "expected DomainError::Storage for symlinked .ee store, got: {other:?}"
            )),
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolve_workspace_database_path_or_domain_preserves_configuration_error_for_parse_failure_with_symlinked_db()
    -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        let ee_dir = workspace.join(".ee");
        let outside_db = temp.path().join("outside.db");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        fs::write(&outside_db, b"").map_err(|error| error.to_string())?;
        fs::write(ee_dir.join("config.toml"), "[storage\n").map_err(|error| error.to_string())?;
        symlink(&outside_db, ee_dir.join("ee.db")).map_err(|error| error.to_string())?;

        match super::resolve_workspace_database_path_or_domain(&workspace, None) {
            Err(crate::models::DomainError::Configuration { .. }) => Ok(()),
            other => Err(format!(
                "expected DomainError::Configuration for malformed config.toml, got: {other:?}"
            )),
        }
    }
}
