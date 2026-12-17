//! bd-rvrj2: the one way a test should spawn the `ee` binary.
//!
//! `ee` resolves its data dir from `XDG_DATA_HOME`, else `HOME/.local/share`,
//! and keeps the embedding-model cache, the global store and the catalog there.
//! A spawn that inherits the runner's environment therefore reads whatever
//! state the worker happens to hold, and the same test can give a different
//! verdict on a different host (measured on bd-rvrj2: the same worker and
//! binary emit different degradation codes with and without host state).
//!
//! `isolated_ee_command` gives every spawn its own HOME and XDG dirs under a
//! caller-owned root, turns model downloads off, and drops the workspace
//! and storage selectors, so the verdict depends only on what the test itself set up.
//! It also drops every inherited variable that selects an embedding model or
//! backend, so without an opt-in the verdict is the same whether or not the
//! host holds a model.
//!
//! Neural is opt-in (bd-rvrj2 A2): a test that needs the real semantic model
//! calls `isolated_ee_command_with_model` (or `model_fixture_root`, when it
//! lays the model out itself), which takes the model from the fixture named by
//! `EE_EMBED_MODEL_FIXTURE_DIR` and fails with a named reason when the runner
//! has not provisioned one. This file is the only test code that reads that
//! variable.
//!
//! The guard in `tests/ee_spawn_isolation_contract.rs` counts spawns that do
//! not isolate and holds them to a shrink-only baseline.

#![allow(dead_code)]

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The opt-in to the real embedding model: a pre-provisioned cache root that
/// holds `potion-multilingual-128M/` (the layout CI builds in
/// `.ci/model-fixture`).
pub const MODEL_FIXTURE_ENV: &str = "EE_EMBED_MODEL_FIXTURE_DIR";

/// Files `isolated_ee_command_with_model` requires under the fixture, where
/// `EE_EMBED_MODEL_DIR` looks for them. `ee` verifies the full model manifest
/// itself when it loads.
pub const MODEL_FIXTURE_FILES: [&str; 2] = [
    "potion-multilingual-128M/model.safetensors",
    "potion-multilingual-128M/tokenizer.json",
];

/// Inherited variables that select an embedding model or backend. The
/// isolated command removes them; a caller may still set one explicitly
/// after building the command.
pub const MODEL_SELECTION_ENV: [&str; 9] = [
    "EE_EMBED_BACKEND",
    "EE_EMBED_MODEL_DIR",
    "EE_EMBED_MODEL_PATH",
    "EE_EMBED_REMOTE_URL",
    "EE_EMBED_REMOTE_API_KEY",
    "EE_EMBED_REMOTE_MODEL",
    "EE_EMBED_REMOTE_DIMENSION",
    MODEL_FIXTURE_ENV,
    "EE_RERANK_MODEL_FIXTURE_DIR",
];

/// Inputs needed by a Bash or Python test driver before it sets up its own
/// isolated workspace. Preserve the independent source stamp for RCH exports.
pub fn driver_environment() -> impl Iterator<Item = (&'static str, OsString)> {
    [
        "PATH",
        "SystemRoot",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "EE_VERIFICATION_SOURCE_COMMIT",
    ]
    .into_iter()
    .filter_map(|key| std::env::var_os(key).map(|value| (key, value)))
}

/// Build a `Command` for the `ee` binary whose data, config, cache and state
/// dirs live under `root` (created if absent). Callers add `--workspace` and
/// arguments as usual.
pub fn isolated_ee_command(root: &Path) -> Result<Command, String> {
    if root.as_os_str().is_empty()
        || root
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(format!("invalid isolated ee root: {}", root.display()));
    }
    // A caller may change the child's cwd after constructing the command.
    // Resolve relative roots now, before creating the directories.
    let root = std::path::absolute(root).map_err(|error| error.to_string())?;
    if root.parent().is_none() {
        return Err("cannot isolate ee at the filesystem root".to_owned());
    }
    // Match ee_storage_root for macOS temporary directories. Never resolve
    // the full fixture path, which could hide a link supplied by the test.
    #[cfg(target_os = "macos")]
    let root = {
        let mut path = root;
        for (alias, target) in [("/tmp", "/private/tmp"), ("/var", "/private/var")] {
            let alias = Path::new(alias);
            if let Ok(rest) = path.strip_prefix(alias)
                && alias.is_symlink()
                && alias.canonicalize().is_ok_and(|p| p == Path::new(target))
            {
                path = Path::new(target).join(rest);
                break;
            }
        }
        path
    };
    let home = root.join("home");
    let data = root.join("xdg-data");
    let config = root.join("xdg-config");
    let cache = root.join("xdg-cache");
    let state = root.join("xdg-state");
    let runtime = root.join("xdg-runtime");
    let tmp = root.join("tmp");
    let roots = [&home, &data, &config, &cache, &state, &runtime, &tmp];
    // As in ee_isolate_data_dirs, reject links in reused fixture directories
    // before creating anything. mkdir -p alone succeeds on directory links.
    let stores = [&data, &config, &cache, &state, &runtime].map(|dir| dir.join("ee"));
    let prefixes = root.ancestors().collect::<Vec<_>>();
    for dir in prefixes
        .into_iter()
        .rev()
        .chain(roots.map(PathBuf::as_path))
        .chain(stores.iter().map(PathBuf::as_path))
    {
        match std::fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                return Err(format!(
                    "expected an isolated directory at {}",
                    dir.display()
                ));
            }
            Err(error) => {
                return Err(format!(
                    "inspect isolated ee dir {}: {error}",
                    dir.display()
                ));
            }
        }
    }
    let mut dirs = std::fs::DirBuilder::new();
    dirs.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        dirs.mode(0o700);
    }
    for dir in roots {
        dirs.create(dir)
            .map_err(|error| format!("create isolated ee dir {}: {error}", dir.display()))?;
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_ee"));
    command
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_CACHE_HOME", &cache)
        .env("XDG_STATE_HOME", &state)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("TMPDIR", &tmp)
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("NO_COLOR", "1");
    // Explicit storage paths outrank the isolated defaults. Keep this in
    // sync with ee_clear_storage_overrides in scripts/lib/e2e_tmproot.sh.
    // A fixture can still opt in by setting its own paths on the command.
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_PREFIX",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_GRAFT_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_TEMPLATE_DIR",
        // ee forwards the archive selector to cass and treats an explicit
        // binary as trusted. Neither should come from the test runner.
        "CASS_DATA_DIR",
        "CASS_DB_PATH",
        "EE_CASS_BINARY",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "EE_PROFILE",
        "EE_WORKSPACE",
        "EE_DATABASE_PATH",
        "EE_INDEX_DIR",
        "EE_WORKSPACE_REGISTRY",
        "EE_SHARDS_DIR",
        "EE_ALLOW_TRACKED_STORE",
        "EE_REFLECTION_HMAC_KEY_PATH",
        "EE_REFLECTION_HMAC_KEY_ID",
        "EE_FLIGHT_RECORDER_DIR",
        "EE_AMBIENT_CONTEXT_STATE_DIR",
        "EE_L2_PACK_CACHE_DIR",
    ] {
        command.env_remove(key);
    }
    for key in MODEL_SELECTION_ENV {
        command.env_remove(key);
    }
    Ok(command)
}

/// A temp dir to use as the cwd of a spawn that names no workspace
/// (bd-uuaa3).
///
/// With no `--workspace` and no `EE_WORKSPACE`, `ee` walks up from its cwd to
/// the first ancestor holding a `.ee/` directory (`find_workspace_via_walk_up`
/// in src/cli/mod.rs). A spawn that inherits cargo's cwd reads the checkout's
/// own store that way, and rch roots temp dirs under the checkout, so a cwd
/// from `tempfile::tempdir()` reaches the same store. This one is made under
/// `/tmp` where that exists. If any ancestor still holds a `.ee/`, it returns
/// an error naming that ancestor, so the stray store cannot quietly become
/// the test's input.
pub fn outside_workspace_tempdir() -> Result<tempfile::TempDir, String> {
    let system_tmp = Path::new("/tmp");
    let parent = if system_tmp.is_dir() {
        system_tmp.to_path_buf()
    } else {
        std::env::temp_dir()
    };
    let dir = tempfile::Builder::new()
        .prefix("ee-no-workspace-")
        .tempdir_in(&parent)
        .map_err(|error| format!("create a temp dir under {}: {error}", parent.display()))?;
    // The physical path is the one `ee` walks: /tmp is a symlink on macOS.
    let physical = dir
        .path()
        .canonicalize()
        .unwrap_or_else(|_| dir.path().to_path_buf());
    if let Some(store_root) = physical
        .ancestors()
        .find(|ancestor| ancestor.join(".ee").is_dir())
    {
        return Err(format!(
            "{} is under {}, whose .ee/ workspace discovery would find",
            physical.display(),
            store_root.display()
        ));
    }
    Ok(dir)
}

/// The model fixture root named by `EE_EMBED_MODEL_FIXTURE_DIR`, for a test
/// that lays the model out itself. Calling this is how a test says it needs
/// the real model.
pub fn model_fixture_root() -> Result<PathBuf, String> {
    model_fixture_root_from(std::env::var_os(MODEL_FIXTURE_ENV).as_deref())
}

/// [`model_fixture_root`] with the variable's value passed in, so the opt-in
/// can be exercised without touching the process environment.
pub fn model_fixture_root_from(fixture: Option<&OsStr>) -> Result<PathBuf, String> {
    let fixture = fixture
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            format!(
                "this test needs the real embedding model: set {MODEL_FIXTURE_ENV} to a \
                 pre-provisioned potion-multilingual-128M fixture"
            )
        })?;
    if !fixture.is_dir() {
        return Err(format!(
            "{MODEL_FIXTURE_ENV}={} is not a directory",
            fixture.display()
        ));
    }
    Ok(fixture)
}

/// [`isolated_ee_command`] plus the real embedding model, taken from the
/// fixture named by `EE_EMBED_MODEL_FIXTURE_DIR`.
pub fn isolated_ee_command_with_model(root: &Path) -> Result<Command, String> {
    isolated_ee_command_with_model_from(root, std::env::var_os(MODEL_FIXTURE_ENV).as_deref())
}

/// [`isolated_ee_command_with_model`] with the variable's value passed in.
pub fn isolated_ee_command_with_model_from(
    root: &Path,
    fixture: Option<&OsStr>,
) -> Result<Command, String> {
    let fixture = model_fixture_root_from(fixture)?;
    for file in MODEL_FIXTURE_FILES {
        if !fixture.join(file).is_file() {
            return Err(format!(
                "{MODEL_FIXTURE_ENV}={} is missing {file}",
                fixture.display()
            ));
        }
    }
    let mut command = isolated_ee_command(root)?;
    command.env("EE_EMBED_MODEL_DIR", &fixture);
    Ok(command)
}
