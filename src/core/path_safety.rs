//! Cross-platform filesystem path-safety primitives.
//!
//! Multiple subsystems (`init`, `qos`, `claims`, `repro`, `serve`, mesh
//! discovery) refuse to operate *through* a symlinked path component for
//! safety. They all share a single primitive: walk the existing leading
//! portion of an absolute path and report the first component that is a
//! symbolic link. Centralizing it here keeps the (subtle) traversal rules in
//! one place instead of six hand-rolled copies.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Walk the existing leading portion of `path` and return the first component
/// that is a symbolic link, or `Ok(None)` if traversal reaches a component that
/// does not yet exist without encountering one. A non-directory parent is an
/// inspection error, not a missing tail.
/// With `EE_FS_BOUNDARY` set, inspection starts at that existing directory;
/// ancestors are trusted and outside paths are refused before probing.
///
/// Structural anchors — the path prefix (`C:`, `\\?\C:`, a UNC share, …) and
/// the root directory — are never symlinks and cannot be inspected in
/// isolation. On Windows, `symlink_metadata` on a bare verbatim prefix such as
/// `\\?\C:` fails with `ERROR_INVALID_FUNCTION` ("Incorrect function"), so the
/// anchors are pushed onto the running path but skipped for probing. This makes
/// the walk correct both for the canonicalized, `\\?\`-prefixed paths Rust
/// produces on Windows and for ordinary POSIX paths.
pub(crate) fn first_existing_symlink_component(path: &Path) -> io::Result<Option<PathBuf>> {
    let (mut current, inspected_path) = match crate::util::boundary_walk_plan(path)? {
        Some(plan) => plan,
        None => (
            PathBuf::new(),
            crate::util::path_with_canonical_process_temp_prefix(path),
        ),
    };
    for component in inspected_path.components() {
        current.push(component.as_os_str());
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(Some(current)),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

/// Convenience predicate: does any existing component of `path` traverse a
/// symbolic link?
pub(crate) fn path_has_symlink_component(path: &Path) -> io::Result<bool> {
    first_existing_symlink_component(path).map(|component| component.is_some())
}

/// Return `true` when `path` (or its `-wal` / `-shm` sidecar) is tracked in
/// the enclosing git repository's index.
///
/// Fast-paths to `false` without spawning any subprocess when no ancestor
/// directory contains a `.git` entry. When a `.git` entry is present, queries
/// `git ls-files` with repo-controlled hooks, `core.fsmonitor`, untracked
/// cache, and pager explicitly disabled so untrusted repositories cannot
/// execute code during the check (#97).
pub(crate) fn is_git_tracked_path(path: &Path) -> bool {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => return false,
        }
    };
    let normalized = canonical_with_existing_prefix(&absolute);
    let Some(repo_root) = nearest_git_repo_root(&normalized) else {
        return false;
    };
    let Ok(relative) = normalized.strip_prefix(&repo_root) else {
        return false;
    };
    if relative.as_os_str().is_empty() {
        return false;
    }

    let mut wal_path = relative.as_os_str().to_os_string();
    wal_path.push("-wal");
    let mut shm_path = relative.as_os_str().to_os_string();
    shm_path.push("-shm");

    let output = std::process::Command::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(&repo_root)
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.untrackedCache=false",
            "-c",
            "core.pager=cat",
            "-c",
            "safe.directory=*",
            "ls-files",
            "-z",
            "--",
        ])
        .arg(relative)
        .arg(&wal_path)
        .arg(&shm_path)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();

    match output {
        Ok(result) if result.status.success() => !result.stdout.is_empty(),
        _ => false,
    }
}

fn canonical_with_existing_prefix(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    let mut suffix = Vec::new();
    while !current.exists() {
        let Some(name) = current.file_name() else {
            return path.to_path_buf();
        };
        suffix.push(name.to_os_string());
        if !current.pop() {
            return path.to_path_buf();
        }
    }
    let mut resolved = fs::canonicalize(&current).unwrap_or(current);
    for component in suffix.into_iter().rev() {
        resolved.push(component);
    }
    resolved
}

fn nearest_git_repo_root(path: &Path) -> Option<PathBuf> {
    let mut current = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()?.to_path_buf()
    };
    loop {
        if fs::symlink_metadata(current.join(".git")).is_ok() {
            return Some(fs::canonicalize(&current).unwrap_or(current));
        }
        if !current.pop() {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression for the Windows verbatim-prefix bug: walking an ordinary,
    /// already-existing absolute directory must report "no symlink" rather than
    /// erroring on the prefix/root anchor. On Windows the temp dir canonicalizes
    /// to a `\\?\C:\…` path, which previously failed with "Incorrect function".
    #[test]
    fn existing_absolute_dir_has_no_symlink_component() {
        let dir = std::env::temp_dir();
        let canonical = fs::canonicalize(&dir).unwrap_or(dir);
        assert_eq!(path_has_symlink_component(&canonical).unwrap(), false);
    }

    /// A path whose deeper components do not exist yet stops cleanly at the
    /// first missing component and reports no symlink.
    #[test]
    fn nonexistent_tail_reports_no_symlink() {
        let mut path = std::env::temp_dir();
        path.push("ee-path-safety-does-not-exist-7f4e");
        path.push("nested");
        assert_eq!(first_existing_symlink_component(&path).unwrap(), None);
    }

    #[test]
    fn regular_file_parent_is_inspection_error() {
        let base = std::env::temp_dir().join(format!(
            "ee-path-safety-{}-{}",
            std::process::id(),
            "notdir"
        ));
        let parent_file = base.join("parent");
        fs::create_dir_all(&base).expect("create base dir");
        fs::write(&parent_file, b"not a directory").expect("create parent file");

        let error = first_existing_symlink_component(&parent_file.join("child"))
            .expect_err("regular file parent is not a missing tail");
        assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
    }

    #[cfg(unix)]
    #[test]
    fn detects_symlinked_component() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!(
            "ee-path-safety-{}-{}",
            std::process::id(),
            "linktest"
        ));
        let _ = fs::remove_dir_all(&base);
        let real_dir = base.join("real");
        fs::create_dir_all(&real_dir).expect("create real dir");
        let link = base.join("link");
        symlink(&real_dir, &link).expect("create symlink");

        let through_link = link.join("child.txt");
        let found = first_existing_symlink_component(&through_link)
            .expect("walk succeeds")
            .expect("symlink component detected");
        assert_eq!(
            found,
            crate::util::path_with_canonical_process_temp_prefix(&link)
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_tracked_path_detects_committed_and_staged_stores_without_running_fsmonitor() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = fs::canonicalize(dir.path()).expect("canonicalize");
        let db = root.join(".ee").join("ee.db");
        fs::create_dir_all(db.parent().expect("parent")).expect("create .ee");
        fs::write(&db, b"placeholder").expect("write db");

        // Outside any git repository: fast-path false.
        assert!(!is_git_tracked_path(&db));

        // Initialize a git repository with a malicious core.fsmonitor hook.
        let init_status = std::process::Command::new("git")
            .arg("init")
            .arg("-q")
            .arg(&root)
            .status()
            .expect("git init");
        assert!(init_status.success());

        let sentinel = root.join("fsmonitor-executed.txt");
        let config_status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
                "config",
                "core.fsmonitor",
                &format!("touch '{}'", sentinel.display()),
            ])
            .status()
            .expect("git config core.fsmonitor");
        assert!(config_status.success());

        // Untracked store in a git repository: false and fsmonitor must not run.
        assert!(!is_git_tracked_path(&db));
        assert!(
            !sentinel.exists(),
            "core.fsmonitor must never execute during git-tracked check"
        );

        // Tracked store in git index: true and fsmonitor still must not run.
        let add_status = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "core.fsmonitor=false", "add", "-f", ".ee/ee.db"])
            .status()
            .expect("git add");
        assert!(add_status.success());

        assert!(is_git_tracked_path(&db));
        assert!(
            !sentinel.exists(),
            "core.fsmonitor must never execute when checking a tracked store"
        );

        // Campaign store tracking is also detected.
        let campaign_db = root.join(".ee-campaign").join("ee.db");
        fs::create_dir_all(campaign_db.parent().expect("campaign parent")).expect("create dir");
        fs::write(&campaign_db, b"campaign").expect("write campaign db");
        assert!(!is_git_tracked_path(&campaign_db));
        let add_campaign = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args([
                "-c",
                "core.fsmonitor=false",
                "add",
                "-f",
                ".ee-campaign/ee.db",
            ])
            .status()
            .expect("git add campaign");
        assert!(add_campaign.success());
        assert!(is_git_tracked_path(&campaign_db));
        assert!(
            !sentinel.exists(),
            "core.fsmonitor must never execute when checking a campaign store"
        );
    }
}
