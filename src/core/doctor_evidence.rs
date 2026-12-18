//! Read-only diagnostic evidence collectors and pre-application precondition
//! revalidation for evidence-gated doctor findings.
//!
//! Every collector inspects workspace-local state without mutating files or
//! following symbolic links. Every evidence-gated dispatch revalidates its
//! live workspace precondition before `doctor_runtime::mutate` runs.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use sha2::{Digest as _, Sha256};

use crate::config::{ConfigFile, ConfigParseError};
use crate::core::beads_integrity::is_benign_beads_merge_base_artifact;
use crate::core::doctor_fixers::{
    BeadsTrackerAuthority, FixEvidence, reservation_marker_in_workspace_scope,
};
use crate::core::doctor_runtime::DoctorRuntimeError;
use crate::db::DbConnection;
use crate::models::error_codes;

use super::{CheckResult, CheckSeverity, doctor_database_path};

const MAX_MARKER_BYTES: u64 = 64 * 1024;
const MAX_YAML_BYTES: u64 = 64 * 1024;
const MAX_BACKUP_MANIFEST_BYTES: u64 = 512 * 1024;
const BACKUP_OWED_SCHEMA_V1: &str = "ee.doctor.backup_owed.v1";

#[cfg(unix)]
fn open_read_only_no_follow(path: &Path) -> io::Result<File> {
    use rustix::fs::OFlags;
    use std::os::unix::fs::OpenOptionsExt as _;

    OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
}

#[cfg(not(unix))]
fn open_read_only_no_follow(path: &Path) -> io::Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "symbolic link refused",
        ));
    }
    File::open(path)
}

fn check_no_symlinks_under_workspace(
    workspace_root: &Path,
    target: &Path,
) -> Result<(), DoctorRuntimeError> {
    let canonical_ws = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let rel = target
        .strip_prefix(workspace_root)
        .or_else(|_| target.strip_prefix(&canonical_ws))
        .map_err(|_| DoctorRuntimeError::BlastRadiusExceeded {
            path: target.to_path_buf(),
            allowed_roots: vec![canonical_ws.clone()],
        })?;
    let mut current = canonical_ws;
    for component in rel.components() {
        match component {
            Component::Normal(segment) => {
                current.push(segment);
                match fs::symlink_metadata(&current) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(DoctorRuntimeError::SymlinkedRunRoot { path: current });
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(source) => {
                        return Err(DoctorRuntimeError::Io {
                            context: format!("inspect {}", current.display()),
                            source,
                        });
                    }
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(DoctorRuntimeError::BlastRadiusExceeded {
                    path: target.to_path_buf(),
                    allowed_roots: vec![workspace_root.to_path_buf()],
                });
            }
        }
    }
    Ok(())
}

fn read_bounded_regular_file(
    workspace_root: &Path,
    path: &Path,
    max_bytes: u64,
) -> Result<Vec<u8>, DoctorRuntimeError> {
    check_no_symlinks_under_workspace(workspace_root, path)?;
    let file = open_read_only_no_follow(path).map_err(|source| DoctorRuntimeError::Io {
        context: format!("open {}", path.display()),
        source,
    })?;
    let meta = file.metadata().map_err(|source| DoctorRuntimeError::Io {
        context: format!("stat {}", path.display()),
        source,
    })?;
    if !meta.is_file() {
        return Err(DoctorRuntimeError::Io {
            context: format!("inspect {}", path.display()),
            source: io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file"),
        });
    }
    if meta.len() > max_bytes {
        return Err(DoctorRuntimeError::Io {
            context: format!("read {}", path.display()),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file exceeds bounded limit of {max_bytes} bytes"),
            ),
        });
    }
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| DoctorRuntimeError::Io {
            context: format!("read {}", path.display()),
            source,
        })?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(DoctorRuntimeError::Io {
            context: format!("read {}", path.display()),
            source: io::Error::new(
                io::ErrorKind::InvalidData,
                format!("file grew past bounded limit of {max_bytes} bytes"),
            ),
        });
    }
    Ok(bytes)
}

fn hash_file_blake3_no_follow(
    workspace_root: &Path,
    path: &Path,
) -> Result<String, DoctorRuntimeError> {
    check_no_symlinks_under_workspace(workspace_root, path)?;
    let mut file = open_read_only_no_follow(path).map_err(|source| DoctorRuntimeError::Io {
        context: format!("open {}", path.display()),
        source,
    })?;
    let meta = file.metadata().map_err(|source| DoctorRuntimeError::Io {
        context: format!("stat {}", path.display()),
        source,
    })?;
    if !meta.is_file() {
        return Err(DoctorRuntimeError::Io {
            context: format!("inspect {}", path.display()),
            source: io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file"),
        });
    }
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0_u8; 8192];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|source| DoctorRuntimeError::Io {
                context: format!("hash {}", path.display()),
                source,
            })?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

fn hash_file_blake3_and_sha256_no_follow(
    workspace_root: &Path,
    path: &Path,
) -> Result<(String, String), DoctorRuntimeError> {
    check_no_symlinks_under_workspace(workspace_root, path)?;
    let mut file = open_read_only_no_follow(path).map_err(|source| DoctorRuntimeError::Io {
        context: format!("open {}", path.display()),
        source,
    })?;
    let meta = file.metadata().map_err(|source| DoctorRuntimeError::Io {
        context: format!("stat {}", path.display()),
        source,
    })?;
    if !meta.is_file() {
        return Err(DoctorRuntimeError::Io {
            context: format!("inspect {}", path.display()),
            source: io::Error::new(io::ErrorKind::InvalidInput, "expected a regular file"),
        });
    }
    let mut b3 = blake3::Hasher::new();
    let mut sha = Sha256::new();
    let mut buf = [0_u8; 8192];
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|source| DoctorRuntimeError::Io {
                context: format!("hash {}", path.display()),
                source,
            })?;
        if read == 0 {
            break;
        }
        b3.update(&buf[..read]);
        sha.update(&buf[..read]);
    }
    let b3_hex = b3.finalize().to_hex().to_string();
    let sha_bytes = sha.finalize();
    let mut sha_hex = String::with_capacity(64);
    for byte in sha_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut sha_hex, "{byte:02x}");
    }
    Ok((b3_hex, sha_hex))
}

fn workspace_binding_matches(workspace_root: &Path, declared: &str) -> bool {
    let trimmed = declared.trim();
    if trimmed.is_empty() {
        return false;
    }
    let declared_path = Path::new(trimmed);
    if declared_path == workspace_root {
        return true;
    }
    let canonical_ws = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    if declared_path == canonical_ws {
        return true;
    }
    declared_path
        .canonicalize()
        .ok()
        .is_some_and(|canonical_declared| canonical_declared == canonical_ws)
}

// ============================================================================
// 1. Format-preserving workspace config edits (FM-WC-08)
// ============================================================================

pub(super) fn retired_config_rewrite_summary(key: &str, migration: &str) -> String {
    match key {
        "storage.jsonl_export" => {
            "remove retired key storage.jsonl_export (use explicit ee export or ee backup create)"
                .to_owned()
        }
        "runtime.daemon" => {
            "remove retired key runtime.daemon (start explicitly with ee daemon start)".to_owned()
        }
        "curation.decay_half_life_days" => {
            "replace retired key curation.decay_half_life_days with [learn.decay].default_half_life_days"
                .to_owned()
        }
        _ => format!("update retired key {key}: {migration}"),
    }
}

pub(super) fn config_atomic_rewrite_evidence(
    workspace_path: &Path,
    config_path: &Path,
    contents: &str,
    retired_key: &str,
    migration: &str,
) -> FixEvidence {
    let config_blake3 = blake3::hash(contents.as_bytes()).to_hex().to_string();
    let canonical_ws = workspace_path
        .canonicalize()
        .unwrap_or_else(|_| workspace_path.to_path_buf());
    let target = if config_path.is_absolute() {
        config_path.to_path_buf()
    } else {
        canonical_ws.join(config_path)
    };
    FixEvidence::WorkspaceConfigAtomicRewrite {
        config_path: target,
        config_blake3,
        retired_key: retired_key.to_owned(),
        summary: retired_config_rewrite_summary(retired_key, migration),
    }
}

// ============================================================================
// 2. Beads JSONL drift detector (FM-SF-02)
// ============================================================================

#[derive(Clone, Debug, Eq, PartialEq)]
struct BeadsRowSummary {
    status: String,
    updated_at: String,
}

// br stores UTC as +00:00 in SQLite and emits Z in JSONL. Compare instants
// while retaining the original text for the database fingerprint.
fn beads_update_order(db: &str, jsonl: &str) -> Option<Ordering> {
    let db = DateTime::parse_from_rfc3339(db).ok()?;
    let jsonl = DateTime::parse_from_rfc3339(jsonl).ok()?;
    Some(db.cmp(&jsonl))
}

#[derive(Clone, Debug)]
enum BeadsInspection {
    Synchronized,
    Drift {
        authority: BeadsTrackerAuthority,
        expected_row_count: usize,
        jsonl_row_count: usize,
        jsonl_blake3: String,
        db_fingerprint: String,
        drift_reason: String,
        message: String,
        repair: &'static str,
    },
    UnsafeOrUnreadable(String),
}

fn beads_config_declares_jsonl_authority(
    workspace_root: &Path,
    beads_dir: &Path,
) -> Result<bool, String> {
    let config_path = beads_dir.join("config.yaml");
    match fs::symlink_metadata(&config_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!(
                "Beads config at {} is a symbolic link and cannot be trusted.",
                config_path.display()
            ));
        }
        Ok(meta) if !meta.is_file() => return Ok(false),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "Cannot inspect Beads config at {}: {error}",
                config_path.display()
            ));
        }
    }
    let bytes = read_bounded_regular_file(workspace_root, &config_path, MAX_YAML_BYTES).map_err(
        |error| {
            format!(
                "Cannot read Beads config {}: {error}",
                config_path.display()
            )
        },
    )?;
    let text = String::from_utf8(bytes).map_err(|error| {
        format!(
            "Beads config {} is not UTF-8: {error}",
            config_path.display()
        )
    })?;
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase().replace('-', "_");
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_ascii_lowercase();
        let is_jsonl_authority = matches!(
            (key.as_str(), value.as_str()),
            ("no_db", "true" | "1" | "yes")
                | ("jsonl_only", "true" | "1" | "yes")
                | ("authority", "jsonl" | "jsonl_authoritative")
                | ("source_of_truth", "jsonl" | "jsonl_authoritative")
                | ("sync_mode", "jsonl" | "jsonl_only" | "jsonl_authoritative")
        );
        if is_jsonl_authority {
            return Ok(true);
        }
    }
    Ok(false)
}

fn find_non_benign_beads_merge_artifacts(beads_dir: &Path) -> Result<Vec<String>, String> {
    let mut artifacts = Vec::new();
    let entries = fs::read_dir(beads_dir)
        .map_err(|error| format!("Cannot list {}: {error}", beads_dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("Read entry under {}: {error}", beads_dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = format!(".beads/{name}");
        if is_benign_beads_merge_base_artifact(&rel) {
            continue;
        }
        let is_merge_artifact = name.ends_with(".orig")
            || name.ends_with(".rej")
            || name.contains(".merge_artifact")
            || name.ends_with(".conflict");
        if is_merge_artifact {
            artifacts.push(rel);
        }
    }
    artifacts.sort();
    Ok(artifacts)
}

fn read_beads_jsonl_rows(
    workspace_root: &Path,
    jsonl_path: &Path,
) -> Result<BTreeMap<String, BeadsRowSummary>, String> {
    check_no_symlinks_under_workspace(workspace_root, jsonl_path)
        .map_err(|error| error.to_string())?;
    let file = open_read_only_no_follow(jsonl_path)
        .map_err(|error| format!("open {}: {error}", jsonl_path.display()))?;
    let reader = BufReader::new(file);
    let mut rows = BTreeMap::new();
    for (idx, line_result) in reader.lines().enumerate() {
        let line = line_result
            .map_err(|error| format!("read {} line {}: {error}", jsonl_path.display(), idx + 1))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let parsed: JsonValue = serde_json::from_str(trimmed).map_err(|error| {
            format!(
                "invalid JSON in {} at line {}: {error}",
                jsonl_path.display(),
                idx + 1
            )
        })?;
        let Some(object) = parsed.as_object() else {
            return Err(format!(
                "{} line {} is not a JSON object",
                jsonl_path.display(),
                idx + 1
            ));
        };
        let Some(id) = object
            .get("id")
            .and_then(JsonValue::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return Err(format!(
                "{} line {} is missing an issue id",
                jsonl_path.display(),
                idx + 1
            ));
        };
        let status = object
            .get("status")
            .and_then(JsonValue::as_str)
            .unwrap_or("open")
            .to_owned();
        let updated_at = object
            .get("updated_at")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        if rows
            .insert(id.to_owned(), BeadsRowSummary { status, updated_at })
            .is_some()
        {
            return Err(format!(
                "{} line {} repeats an issue id",
                jsonl_path.display(),
                idx + 1
            ));
        }
    }
    Ok(rows)
}

fn db_table_exists(conn: &DbConnection, table_name: &str) -> bool {
    conn.query(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        &[sqlmodel_core::Value::Text(table_name.to_owned())],
    )
    .ok()
    .is_some_and(|rows| !rows.is_empty())
}

fn read_beads_kv_table(conn: &DbConnection, table_name: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if !db_table_exists(conn, table_name) {
        return map;
    }
    let sql = format!("SELECT key, value FROM {table_name}");
    if let Ok(rows) = conn.query(&sql, &[]) {
        for row in rows {
            if let (Some(key), Some(val)) = (
                row.get(0).and_then(|v| v.as_str()),
                row.get(1).and_then(|v| v.as_str()),
            ) {
                map.insert(key.to_owned(), val.to_owned());
            }
        }
    }
    map
}

fn read_beads_dirty_ids(conn: &DbConnection) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    if !db_table_exists(conn, "dirty_issues") {
        return ids;
    }
    if let Ok(rows) = conn.query("SELECT issue_id FROM dirty_issues", &[]) {
        for row in rows {
            if let Some(id) = row.get(0).and_then(|v| v.as_str()) {
                ids.insert(id.to_owned());
            }
        }
    }
    ids
}

fn compute_beads_db_fingerprint(
    db_rows: &BTreeMap<String, BeadsRowSummary>,
    needs_flush: bool,
    dirty_ids: &BTreeSet<String>,
    jsonl_unimported: bool,
    jsonl_authoritative_config: bool,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(if needs_flush {
        b"flush=1;"
    } else {
        b"flush=0;"
    });
    hasher.update(if jsonl_unimported {
        b"unimported=1;"
    } else {
        b"unimported=0;"
    });
    hasher.update(if jsonl_authoritative_config {
        b"jsonl_auth=1;"
    } else {
        b"jsonl_auth=0;"
    });
    for (id, row) in db_rows {
        hasher.update(id.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(row.status.as_bytes());
        hasher.update(b"\x1f");
        hasher.update(row.updated_at.as_bytes());
        hasher.update(b"\n");
    }
    for dirty in dirty_ids {
        hasher.update(b"dirty:");
        hasher.update(dirty.as_bytes());
        hasher.update(b"\n");
    }
    hasher.finalize().to_hex().to_string()
}

fn inspect_beads_tracker(workspace_root: &Path) -> Option<BeadsInspection> {
    let beads_dir = workspace_root.join(".beads");
    let dir_meta = match fs::symlink_metadata(&beads_dir) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Cannot inspect Beads directory at {}: {error}",
                beads_dir.display()
            )));
        }
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Some(BeadsInspection::UnsafeOrUnreadable(format!(
            "Beads path at {} is not a real workspace directory; refusing automatic drift dispatch.",
            beads_dir.display()
        )));
    }

    let db_path = beads_dir.join("beads.db");
    let jsonl_path = beads_dir.join("issues.jsonl");
    let db_meta = match fs::symlink_metadata(&db_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Beads database at {} is a symbolic link; refusing drift dispatch.",
                db_path.display()
            )));
        }
        Ok(meta) if meta.is_file() => Some(meta),
        Ok(_) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Beads database path {} is not a regular file.",
                db_path.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Cannot inspect {}: {error}",
                db_path.display()
            )));
        }
    };
    let jsonl_meta = match fs::symlink_metadata(&jsonl_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Beads export at {} is a symbolic link; refusing drift dispatch.",
                jsonl_path.display()
            )));
        }
        Ok(meta) if meta.is_file() => Some(meta),
        Ok(_) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Beads export path {} is not a regular file.",
                jsonl_path.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Cannot inspect {}: {error}",
                jsonl_path.display()
            )));
        }
    };

    if db_meta.is_none() {
        return Some(BeadsInspection::Synchronized);
    }

    let jsonl_authoritative_yaml =
        match beads_config_declares_jsonl_authority(workspace_root, &beads_dir) {
            Ok(flag) => flag,
            Err(reason) => return Some(BeadsInspection::UnsafeOrUnreadable(reason)),
        };
    let merge_artifacts = match find_non_benign_beads_merge_artifacts(&beads_dir) {
        Ok(list) => list,
        Err(reason) => return Some(BeadsInspection::UnsafeOrUnreadable(reason)),
    };

    let conn = match DbConnection::open_file_read_only(&db_path) {
        Ok(conn) => conn,
        Err(error) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Beads database at {} could not be opened read-only: {error}",
                db_path.display()
            )));
        }
    };
    let integrity_ok = conn.check_integrity().ok().is_some_and(|res| res.passed);
    if !integrity_ok {
        return Some(BeadsInspection::Drift {
            authority: BeadsTrackerAuthority::Ambiguous,
            expected_row_count: 0,
            jsonl_row_count: 0,
            jsonl_blake3: String::new(),
            db_fingerprint: String::new(),
            drift_reason: "beads_db_integrity_failed".to_owned(),
            message: format!(
                "Beads database at {} failed integrity_check; refusing to infer that exporting DB to JSONL is safe.",
                db_path.display()
            ),
            repair: "br doctor --json",
        });
    }
    if !db_table_exists(&conn, "issues") {
        return Some(BeadsInspection::UnsafeOrUnreadable(format!(
            "Beads database at {} has no issues table.",
            db_path.display()
        )));
    }

    let metadata = read_beads_kv_table(&conn, "metadata");
    let config_table = read_beads_kv_table(&conn, "config");
    let dirty_ids = read_beads_dirty_ids(&conn);

    let needs_flush = metadata
        .get("needs_flush")
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    let jsonl_unimported = metadata
        .get("jsonl_unimported_source")
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1");
    let jsonl_authoritative_db_cfg = config_table.iter().any(|(k, v)| {
        let key = k.to_ascii_lowercase().replace('-', "_");
        let val = v.trim().to_ascii_lowercase();
        matches!(
            (key.as_str(), val.as_str()),
            ("no_db", "true" | "1" | "yes")
                | ("jsonl_only", "true" | "1" | "yes")
                | ("authority", "jsonl" | "jsonl_authoritative")
                | ("sync_mode", "jsonl" | "jsonl_only" | "jsonl_authoritative")
        )
    });
    let jsonl_authoritative = jsonl_authoritative_yaml || jsonl_authoritative_db_cfg;

    let (jsonl_blake3, jsonl_sha256) = if jsonl_meta.is_some() {
        match hash_file_blake3_and_sha256_no_follow(workspace_root, &jsonl_path) {
            Ok(pair) => pair,
            Err(error) => {
                return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                    "Cannot hash {}: {error}",
                    jsonl_path.display()
                )));
            }
        }
    } else {
        ("absent".to_owned(), String::new())
    };

    // Fast path for large synchronized repos: if metadata's SHA-256 matches
    // the on-disk JSONL, no flush/dirty/unimported flags are set, and no merge
    // artifacts exist, avoid loading tens of thousands of JSONL rows.
    if jsonl_meta.is_some()
        && merge_artifacts.is_empty()
        && !needs_flush
        && dirty_ids.is_empty()
        && !jsonl_unimported
        && metadata
            .get("jsonl_content_hash")
            .is_some_and(|recorded| !recorded.is_empty() && recorded == &jsonl_sha256)
    {
        return Some(BeadsInspection::Synchronized);
    }

    let db_rows = match conn.query("SELECT id, status, updated_at FROM issues", &[]) {
        Ok(rows) => {
            let mut map = BTreeMap::new();
            for row in rows {
                let Some(id) = row.get(0).and_then(|v| v.as_str()) else {
                    continue;
                };
                let status = row
                    .get(1)
                    .and_then(|v| v.as_str())
                    .unwrap_or("open")
                    .to_owned();
                let updated_at = row.get(2).and_then(|v| v.as_str()).unwrap_or("").to_owned();
                map.insert(id.to_owned(), BeadsRowSummary { status, updated_at });
            }
            map
        }
        Err(error) => {
            return Some(BeadsInspection::UnsafeOrUnreadable(format!(
                "Cannot query Beads issues table at {}: {error}",
                db_path.display()
            )));
        }
    };

    let db_fingerprint = compute_beads_db_fingerprint(
        &db_rows,
        needs_flush,
        &dirty_ids,
        jsonl_unimported,
        jsonl_authoritative,
    );

    if !merge_artifacts.is_empty() {
        return Some(BeadsInspection::Drift {
            authority: BeadsTrackerAuthority::Ambiguous,
            expected_row_count: db_rows.len(),
            jsonl_row_count: 0,
            jsonl_blake3,
            db_fingerprint,
            drift_reason: format!("merge_artifacts_present:{}", merge_artifacts.join(",")),
            message: format!(
                "Beads tracker has unresolved merge artifacts ({}); authority is ambiguous and JSONL rewrite guidance is withheld.",
                merge_artifacts.join(", ")
            ),
            repair: "br doctor --json",
        });
    }

    let jsonl_rows = if jsonl_meta.is_some() {
        match read_beads_jsonl_rows(workspace_root, &jsonl_path) {
            Ok(rows) => rows,
            Err(parse_err) => {
                return Some(BeadsInspection::Drift {
                    authority: BeadsTrackerAuthority::Ambiguous,
                    expected_row_count: db_rows.len(),
                    jsonl_row_count: 0,
                    jsonl_blake3,
                    db_fingerprint,
                    drift_reason: "jsonl_parse_error".to_owned(),
                    message: format!(
                        "Beads JSONL export has a parse error ({parse_err}); authority cannot be inferred from row counts alone."
                    ),
                    repair: "br doctor --json",
                });
            }
        }
    } else {
        BTreeMap::new()
    };

    let mut jsonl_only = 0usize;
    let mut db_only = 0usize;
    let mut jsonl_newer_updates = 0usize;
    let mut db_newer_updates = 0usize;
    let mut ambiguous_row_diffs = 0usize;

    for (id, jrow) in &jsonl_rows {
        match db_rows.get(id) {
            None => jsonl_only += 1,
            Some(drow) => match beads_update_order(&drow.updated_at, &jrow.updated_at) {
                Some(Ordering::Less) => jsonl_newer_updates += 1,
                Some(Ordering::Greater) => db_newer_updates += 1,
                Some(Ordering::Equal) if drow.status == jrow.status => {}
                Some(Ordering::Equal)
                    if drow.status == "tombstone" || dirty_ids.contains(id) || needs_flush =>
                {
                    db_newer_updates += 1;
                }
                Some(Ordering::Equal) | None => ambiguous_row_diffs += 1,
            },
        }
    }
    for id in db_rows.keys() {
        if !jsonl_rows.contains_key(id) {
            db_only += 1;
        }
    }

    let any_content_diff = jsonl_only > 0
        || db_only > 0
        || jsonl_newer_updates > 0
        || db_newer_updates > 0
        || ambiguous_row_diffs > 0
        || (jsonl_meta.is_none() && !db_rows.is_empty());

    if !any_content_diff && !needs_flush && dirty_ids.is_empty() && !jsonl_unimported {
        return Some(BeadsInspection::Synchronized);
    }

    // Establish authority first: a JSONL-authoritative workspace or unimported
    // JSONL changes MUST NEVER authorize exporting DB over JSONL.
    if jsonl_authoritative {
        return Some(BeadsInspection::Drift {
            authority: BeadsTrackerAuthority::JsonlAuthoritative,
            expected_row_count: db_rows.len(),
            jsonl_row_count: jsonl_rows.len(),
            jsonl_blake3,
            db_fingerprint,
            drift_reason: "jsonl_authoritative_workspace".to_owned(),
            message: format!(
                "Beads workspace is JSONL-authoritative (jsonl={} rows, db={} rows); refusing DB-to-JSONL export guidance. Reconcile from JSONL instead.",
                jsonl_rows.len(),
                db_rows.len()
            ),
            repair: "br sync --import-only",
        });
    }

    if ambiguous_row_diffs > 0 {
        return Some(BeadsInspection::Drift {
            authority: BeadsTrackerAuthority::Ambiguous,
            expected_row_count: db_rows.len(),
            jsonl_row_count: jsonl_rows.len(),
            jsonl_blake3,
            db_fingerprint,
            drift_reason: format!("ambiguous_row_diffs:{ambiguous_row_diffs}"),
            message: format!(
                "Cannot establish update order for {ambiguous_row_diffs} Beads issue(s). Check timestamps and conflicting statuses before synchronizing."
            ),
            repair: "br doctor --json",
        });
    }

    if jsonl_unimported || jsonl_only > 0 || jsonl_newer_updates > 0 {
        let two_way = db_only > 0 || db_newer_updates > 0 || !dirty_ids.is_empty() || needs_flush;
        let authority = if two_way {
            BeadsTrackerAuthority::Ambiguous
        } else {
            BeadsTrackerAuthority::JsonlAuthoritative
        };
        return Some(BeadsInspection::Drift {
            authority,
            expected_row_count: db_rows.len(),
            jsonl_row_count: jsonl_rows.len(),
            jsonl_blake3,
            db_fingerprint,
            drift_reason: if two_way {
                "two_way_divergence".to_owned()
            } else {
                "jsonl_has_unimported_changes".to_owned()
            },
            message: if two_way {
                format!(
                    "Beads DB ({} rows) and JSONL ({} rows) have two-way divergence (jsonl_only={}, db_only={}); refusing DB-to-JSONL export guidance.",
                    db_rows.len(),
                    jsonl_rows.len(),
                    jsonl_only,
                    db_only
                )
            } else {
                format!(
                    "Beads JSONL export has unimported changes (jsonl={} rows, db={} rows, jsonl_only={}, jsonl_newer={}); import JSONL instead of flushing DB over it.",
                    jsonl_rows.len(),
                    db_rows.len(),
                    jsonl_only,
                    jsonl_newer_updates
                )
            },
            repair: if two_way {
                "br doctor --json"
            } else {
                "br sync --import-only"
            },
        });
    }

    // Never infer that a database export is safe from a row count alone:
    // require positive DB-authority evidence (needs_flush, dirty_issues,
    // verified newer DB status/tombstone update, or missing JSONL export).
    let positive_db_authority = needs_flush
        || !dirty_ids.is_empty()
        || db_newer_updates > 0
        || (jsonl_meta.is_none() && !db_rows.is_empty());

    if !positive_db_authority {
        return Some(BeadsInspection::Drift {
            authority: BeadsTrackerAuthority::Ambiguous,
            expected_row_count: db_rows.len(),
            jsonl_row_count: jsonl_rows.len(),
            jsonl_blake3,
            db_fingerprint,
            drift_reason: "row_count_difference_without_authority_proof".to_owned(),
            message: format!(
                "Beads DB has {} row(s) while JSONL has {} row(s), but neither needs_flush, dirty_issues, nor newer DB updates establish DB authority; refusing to infer DB export safety from row count alone.",
                db_rows.len(),
                jsonl_rows.len()
            ),
            repair: "br doctor --json",
        });
    }

    let drift_reason = format!(
        "db_authoritative_ahead:db_rows={},jsonl_rows={},db_only={},db_newer={},dirty={},needs_flush={}",
        db_rows.len(),
        jsonl_rows.len(),
        db_only,
        db_newer_updates,
        dirty_ids.len(),
        needs_flush
    );
    Some(BeadsInspection::Drift {
        authority: BeadsTrackerAuthority::DatabaseAuthoritative,
        expected_row_count: db_rows.len(),
        jsonl_row_count: jsonl_rows.len(),
        jsonl_blake3,
        db_fingerprint,
        drift_reason,
        message: format!(
            "Beads JSONL export drifted behind the authoritative database (expected {} row(s) in DB, observed {} in JSONL; db_only={}, db_newer={}, dirty={}, needs_flush={}).",
            db_rows.len(),
            jsonl_rows.len(),
            db_only,
            db_newer_updates,
            dirty_ids.len(),
            needs_flush
        ),
        repair: "br sync --flush-only",
    })
}

pub(super) fn maybe_check_beads_tracker(workspace_path: Option<&Path>) -> Option<CheckResult> {
    let workspace = workspace_path?;
    match inspect_beads_tracker(workspace)? {
        BeadsInspection::Synchronized => Some(
            CheckResult::ok(
                "beads_tracker",
                "Beads tracker database and JSONL export are synchronized.",
            )
            .advisory(),
        ),
        BeadsInspection::UnsafeOrUnreadable(message) => {
            let mut check = CheckResult::ok("beads_tracker", message).advisory();
            check.severity = CheckSeverity::Warning;
            check.repair = Some("br doctor --json");
            Some(check)
        }
        BeadsInspection::Drift {
            authority,
            expected_row_count,
            jsonl_row_count,
            jsonl_blake3,
            db_fingerprint,
            drift_reason,
            message,
            repair,
        } => {
            if authority == BeadsTrackerAuthority::DatabaseAuthoritative {
                let mut check =
                    CheckResult::warning("beads_tracker", message, error_codes::BEADS_JSONL_DRIFT)
                        .advisory()
                        .with_fix_evidence(FixEvidence::BeadsJsonlDrift {
                            authority,
                            expected_row_count,
                            jsonl_row_count,
                            jsonl_blake3,
                            db_fingerprint,
                            drift_reason,
                        });
                check.repair = Some(repair);
                Some(check)
            } else {
                // Non-DB-authoritative or ambiguous drift must NOT dispatch
                // `beads_jsonl_drift` / `RewriteJsonl`.
                let mut check = CheckResult::ok("beads_tracker", message).advisory();
                check.severity = CheckSeverity::Warning;
                check.repair = Some(repair);
                Some(check)
            }
        }
    }
}

// ============================================================================
// 3. Stale reservation marker detector (FM-AC-01)
// ============================================================================

#[derive(Clone, Debug)]
struct ParsedReservationMarker {
    path: PathBuf,
    blake3: String,
    holder_agent: String,
    path_pattern: String,
    expires_at: String,
    expires_utc: DateTime<Utc>,
    exclusive: bool,
    externally_owned: bool,
    workspace_bound: bool,
}

fn parse_reservation_marker(
    workspace_root: &Path,
    marker_path: &Path,
) -> Result<ParsedReservationMarker, DoctorRuntimeError> {
    if reservation_marker_in_workspace_scope(workspace_root, marker_path).is_none() {
        return Err(DoctorRuntimeError::BlastRadiusExceeded {
            path: marker_path.to_path_buf(),
            allowed_roots: vec![workspace_root.to_path_buf()],
        });
    }
    let bytes = read_bounded_regular_file(workspace_root, marker_path, MAX_MARKER_BYTES)?;
    let blake3 = blake3::hash(&bytes).to_hex().to_string();
    let parsed: JsonValue =
        serde_json::from_slice(&bytes).map_err(|error| DoctorRuntimeError::PreconditionFailed {
            finding: "agent_coordination_stale_lease",
            path: marker_path.to_path_buf(),
            reason: format!("reservation marker is not valid JSON: {error}"),
        })?;
    let Some(object) = parsed.as_object() else {
        return Err(DoctorRuntimeError::PreconditionFailed {
            finding: "agent_coordination_stale_lease",
            path: marker_path.to_path_buf(),
            reason: "reservation marker must be a JSON object".to_owned(),
        });
    };

    let workspace_bound = match object
        .get("project_key")
        .or_else(|| object.get("workspace"))
        .or_else(|| object.get("workspace_path"))
    {
        Some(JsonValue::String(declared)) => workspace_binding_matches(workspace_root, declared),
        Some(_) => false,
        None => true,
    };

    let externally_owned = object
        .get("externally_owned")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        || object
            .get("externallyOwned")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)
        || object
            .get("owner_scope")
            .or_else(|| object.get("ownerScope"))
            .and_then(JsonValue::as_str)
            .is_some_and(|scope| scope.eq_ignore_ascii_case("external"));

    let exclusive = object
        .get("exclusive")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);

    let holder_agent = object
        .get("holder_agent")
        .or_else(|| object.get("holderAgent"))
        .or_else(|| object.get("holder"))
        .or_else(|| object.get("agent_name"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| DoctorRuntimeError::PreconditionFailed {
            finding: "agent_coordination_stale_lease",
            path: marker_path.to_path_buf(),
            reason: "reservation marker is missing holder_agent".to_owned(),
        })?
        .to_owned();

    let path_pattern = object
        .get("path_pattern")
        .or_else(|| object.get("pathPattern"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| DoctorRuntimeError::PreconditionFailed {
            finding: "agent_coordination_stale_lease",
            path: marker_path.to_path_buf(),
            reason: "reservation marker is missing path_pattern".to_owned(),
        })?
        .to_owned();

    let expires_at = object
        .get("expires_at")
        .or_else(|| object.get("expiresAt"))
        .or_else(|| object.get("expires_ts"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| DoctorRuntimeError::PreconditionFailed {
            finding: "agent_coordination_stale_lease",
            path: marker_path.to_path_buf(),
            reason: "reservation marker is missing expires_at".to_owned(),
        })?
        .to_owned();

    let expires_utc = DateTime::parse_from_rfc3339(&expires_at)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|error| DoctorRuntimeError::PreconditionFailed {
            finding: "agent_coordination_stale_lease",
            path: marker_path.to_path_buf(),
            reason: format!("reservation marker has invalid RFC3339 expires_at: {error}"),
        })?;

    Ok(ParsedReservationMarker {
        path: marker_path.to_path_buf(),
        blake3,
        holder_agent,
        path_pattern,
        expires_at,
        expires_utc,
        exclusive,
        externally_owned,
        workspace_bound,
    })
}

pub(super) fn maybe_check_agent_coordination(workspace_path: Option<&Path>) -> Option<CheckResult> {
    let workspace = workspace_path?;
    let canonical_ws = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let now = Utc::now();
    let local_dir = canonical_ws.join(".ee").join("file_reservations");
    let external_dir = canonical_ws.join(".agent-mail").join("file_reservations");

    let mut saw_any_dir = false;
    let mut live_count = 0usize;
    let mut external_count = 0usize;
    let mut refused_reasons: Vec<String> = Vec::new();
    let mut first_eligible: Option<ParsedReservationMarker> = None;

    // External `.agent-mail/file_reservations` markers sit outside doctor's
    // `.ee` blast radius and are always treated as externally owned.
    if let Ok(meta) = fs::symlink_metadata(&external_dir) {
        saw_any_dir = true;
        if meta.is_dir() && !meta.file_type().is_symlink() {
            if let Ok(read_dir) = fs::read_dir(&external_dir) {
                for entry in read_dir.filter_map(Result::ok) {
                    if entry.path().extension().is_some_and(|ext| ext == "json") {
                        external_count += 1;
                    }
                }
            }
        } else {
            refused_reasons.push(format!(
                "refused non-directory or symlinked external reservation directory {}",
                external_dir.display()
            ));
        }
    }

    for dir in [&local_dir] {
        let meta = match fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                saw_any_dir = true;
                refused_reasons.push(format!("cannot inspect {}: {error}", dir.display()));
                continue;
            }
        };
        saw_any_dir = true;
        if check_no_symlinks_under_workspace(&canonical_ws, dir).is_err() || !meta.is_dir() {
            refused_reasons.push(format!(
                "refused non-directory or symlinked reservation directory {}",
                dir.display()
            ));
            continue;
        }
        let Ok(read_dir) = fs::read_dir(dir) else {
            refused_reasons.push(format!("cannot read {}", dir.display()));
            continue;
        };
        let mut paths: Vec<PathBuf> = read_dir
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();

        for path in paths {
            match parse_reservation_marker(&canonical_ws, &path) {
                Ok(parsed) => {
                    if !parsed.workspace_bound {
                        refused_reasons.push(format!(
                            "reservation marker {} is bound to another workspace",
                            path.display()
                        ));
                    } else if parsed.externally_owned {
                        external_count += 1;
                    } else if parsed.expires_utc > now {
                        live_count += 1;
                    } else if parsed.exclusive && first_eligible.is_none() {
                        first_eligible = Some(parsed);
                    }
                }
                Err(DoctorRuntimeError::SymlinkedRunRoot { path }) => {
                    refused_reasons.push(format!(
                        "symlinked reservation marker {} refused as out-of-scope",
                        path.display()
                    ));
                }
                Err(error) => {
                    refused_reasons.push(format!(
                        "unusable reservation marker {}: {error}",
                        path.display()
                    ));
                }
            }
        }
    }

    if !saw_any_dir {
        return None;
    }

    if let Some(stale) = first_eligible {
        return Some(
            CheckResult::warning(
                "agent_coordination",
                format!(
                    "Expired exclusive reservation marker {} held by {} on '{}' expired at {}. Opt-in --fix quarantines this stale workspace marker with a reversible receipt.",
                    stale.path.display(),
                    stale.holder_agent,
                    stale.path_pattern,
                    stale.expires_at
                ),
                error_codes::AGENT_COORDINATION_STALE_LEASE,
            )
            .advisory()
            .with_fix_evidence(FixEvidence::AgentCoordinationStaleLease {
                reservation_marker: stale.path,
                marker_blake3: stale.blake3,
                holder_agent: stale.holder_agent,
                path_pattern: stale.path_pattern,
                expires_at: stale.expires_at,
                externally_owned: false,
            }),
        );
    }

    if !refused_reasons.is_empty() {
        let mut check = CheckResult::ok(
            "agent_coordination",
            format!(
                "Workspace reservation markers require manual review (no automatic quarantine dispatched): {}",
                refused_reasons.join("; ")
            ),
        )
        .advisory();
        check.severity = CheckSeverity::Warning;
        check.repair = Some(
            "Inspect out-of-scope or malformed reservation markers manually without modifying other workspaces.",
        );
        return Some(check);
    }

    Some(
        CheckResult::ok(
            "agent_coordination",
            format!(
                "No stale workspace reservation markers require quarantine ({live_count} active lease(s), {external_count} externally owned lease(s) preserved)."
            ),
        )
        .advisory(),
    )
}

// ============================================================================
// 4. Snapshot backup owed detector (FM-SF-03)
// ============================================================================

#[derive(Clone, Debug)]
struct BackupOwedSpec {
    label: String,
    reason: String,
    source_db_path: PathBuf,
    source_db_blake3: String,
    marker_path: Option<PathBuf>,
    marker_blake3: Option<String>,
}

fn backup_label_already_satisfied(
    workspace_root: &Path,
    expected_label: &str,
    source_db_path: &Path,
) -> bool {
    let backups_dir = workspace_root.join(".ee").join("backups");
    if check_no_symlinks_under_workspace(workspace_root, &backups_dir).is_err() {
        return false;
    }
    let db_mtime = fs::symlink_metadata(source_db_path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from);
    let Ok(entries) = fs::read_dir(&backups_dir) else {
        return false;
    };
    for entry in entries.filter_map(Result::ok) {
        let dir = entry.path();
        if check_no_symlinks_under_workspace(workspace_root, &dir).is_err() || !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("manifest.json");
        let records_path = dir.join("records.jsonl");
        if check_no_symlinks_under_workspace(workspace_root, &manifest_path).is_err()
            || check_no_symlinks_under_workspace(workspace_root, &records_path).is_err()
            || !records_path.is_file()
        {
            continue;
        }
        let Ok(bytes) =
            read_bounded_regular_file(workspace_root, &manifest_path, MAX_BACKUP_MANIFEST_BYTES)
        else {
            continue;
        };
        let Ok(manifest) = serde_json::from_slice::<JsonValue>(&bytes) else {
            continue;
        };
        let label_matches = manifest
            .get("label")
            .and_then(JsonValue::as_str)
            .is_some_and(|label| label == expected_label);
        if !label_matches {
            continue;
        }
        let verification_corrupt = manifest
            .pointer("/verification/status")
            .and_then(JsonValue::as_str)
            .is_some_and(|status| status == "corrupt" || status == "failed");
        if verification_corrupt {
            continue;
        }
        if let Some(db_mtime) = db_mtime {
            let created_ok = manifest
                .get("createdAt")
                .and_then(JsonValue::as_str)
                .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
                .map(|ts| ts.with_timezone(&Utc))
                .is_some_and(|created| created >= db_mtime);
            if !created_ok {
                continue;
            }
        }
        return true;
    }
    false
}

fn inspect_backup_owed_marker(
    workspace_root: &Path,
) -> Result<Option<BackupOwedSpec>, DoctorRuntimeError> {
    let marker_path = workspace_root.join(".ee").join("backup-owed.json");
    match fs::symlink_metadata(&marker_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(DoctorRuntimeError::SymlinkedRunRoot { path: marker_path });
        }
        Ok(meta) if !meta.is_file() => {
            return Err(DoctorRuntimeError::PreconditionFailed {
                finding: "snapshot_backup_owed",
                path: marker_path,
                reason: "backup-owed marker is not a regular file".to_owned(),
            });
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(DoctorRuntimeError::Io {
                context: format!("inspect {}", marker_path.display()),
                source,
            });
        }
    }

    let bytes = read_bounded_regular_file(workspace_root, &marker_path, MAX_MARKER_BYTES)?;
    let marker_blake3 = blake3::hash(&bytes).to_hex().to_string();
    let parsed: JsonValue =
        serde_json::from_slice(&bytes).map_err(|error| DoctorRuntimeError::PreconditionFailed {
            finding: "snapshot_backup_owed",
            path: marker_path.clone(),
            reason: format!("backup-owed marker is not valid JSON: {error}"),
        })?;
    let Some(object) = parsed.as_object() else {
        return Err(DoctorRuntimeError::PreconditionFailed {
            finding: "snapshot_backup_owed",
            path: marker_path,
            reason: "backup-owed marker must be a JSON object".to_owned(),
        });
    };
    if object.get("schema").and_then(JsonValue::as_str) != Some(BACKUP_OWED_SCHEMA_V1) {
        return Err(DoctorRuntimeError::PreconditionFailed {
            finding: "snapshot_backup_owed",
            path: marker_path,
            reason: format!("backup-owed marker must declare schema {BACKUP_OWED_SCHEMA_V1}"),
        });
    }
    if let Some(declared_ws) = object
        .get("workspace")
        .or_else(|| object.get("workspacePath"))
        .and_then(JsonValue::as_str)
    {
        if !workspace_binding_matches(workspace_root, declared_ws) {
            return Err(DoctorRuntimeError::BlastRadiusExceeded {
                path: marker_path,
                allowed_roots: vec![workspace_root.to_path_buf()],
            });
        }
    }
    let label = object
        .get("label")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| {
            !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
        })
        .ok_or_else(|| DoctorRuntimeError::PreconditionFailed {
            finding: "snapshot_backup_owed",
            path: marker_path.clone(),
            reason: "backup-owed marker is missing a valid non-empty label".to_owned(),
        })?
        .to_owned();
    let reason = object
        .get("reason")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| DoctorRuntimeError::PreconditionFailed {
            finding: "snapshot_backup_owed",
            path: marker_path.clone(),
            reason: "backup-owed marker is missing a non-empty reason".to_owned(),
        })?
        .to_owned();

    let source_db_path = doctor_database_path(workspace_root).map_err(|(_code, reason)| {
        DoctorRuntimeError::PreconditionFailed {
            finding: "snapshot_backup_owed",
            path: workspace_root.to_path_buf(),
            reason: format!("database path resolution failed: {reason}"),
        }
    })?;
    let source_db_blake3 = hash_file_blake3_no_follow(workspace_root, &source_db_path)?;

    Ok(Some(BackupOwedSpec {
        label,
        reason,
        source_db_path,
        source_db_blake3,
        marker_path: Some(marker_path),
        marker_blake3: Some(marker_blake3),
    }))
}

pub(super) fn maybe_check_snapshot_backup_owed(
    workspace_path: Option<&Path>,
    database_check: &CheckResult,
) -> Option<CheckResult> {
    let workspace = workspace_path?;
    let spec = match inspect_backup_owed_marker(workspace) {
        Ok(Some(spec)) => Some(spec),
        Ok(None) => {
            // Also detect a naturally owed pre-rebuild backup when sqlite_master
            // row-order compatibility issues are observed on an otherwise readable store.
            let sqlite_master_rebuild_needed = database_check.error_code
                == Some(error_codes::DATABASE_CORRUPTED)
                && database_check.repair == Some("ee backup create --workspace .");
            if sqlite_master_rebuild_needed {
                let source_db_path = doctor_database_path(workspace).ok()?;
                let version = DbConnection::open_file_read_only(&source_db_path)
                    .ok()
                    .and_then(|conn| conn.schema_version().ok().flatten())
                    .unwrap_or(0);
                hash_file_blake3_no_follow(workspace, &source_db_path)
                    .ok()
                    .map(|source_db_blake3| BackupOwedSpec {
                        label: format!("pre-rebuild-sqlite-master-v{version}"),
                        reason: "sqlite_master row-order compatibility rebuild".to_owned(),
                        source_db_path,
                        source_db_blake3,
                        marker_path: None,
                        marker_blake3: None,
                    })
            } else {
                None
            }
        }
        Err(error) => {
            let mut check = CheckResult::ok(
                "snapshot_backup",
                format!(
                    "Snapshot backup obligation marker requires manual review (no backup label invented): {error}"
                ),
            )
            .advisory();
            check.severity = CheckSeverity::Warning;
            check.repair = Some("ee backup list --workspace . --json");
            return Some(check);
        }
    }?;

    if backup_label_already_satisfied(workspace, &spec.label, &spec.source_db_path) {
        return Some(
            CheckResult::ok(
                "snapshot_backup",
                format!(
                    "Required pre-mutation snapshot backup '{}' is already present for {}.",
                    spec.label,
                    spec.source_db_path.display()
                ),
            )
            .advisory(),
        );
    }

    Some(
        CheckResult::warning(
            "snapshot_backup",
            format!(
                "Snapshot backup '{}' is owed before {} (source database {}).",
                spec.label,
                spec.reason,
                spec.source_db_path.display()
            ),
            error_codes::SNAPSHOT_BACKUP_OWED,
        )
        .advisory()
        .with_fix_evidence(FixEvidence::SnapshotBackupOwed {
            label: spec.label,
            reason: spec.reason,
            source_db_path: spec.source_db_path,
            source_db_blake3: spec.source_db_blake3,
            marker_path: spec.marker_path,
            marker_blake3: spec.marker_blake3,
        }),
    )
}

// ============================================================================
// 5. Pre-application workspace & evidence precondition revalidation
// ============================================================================

/// Revalidate that the workspace and actual precondition established at plan
/// time still hold immediately before `doctor_runtime::mutate` executes.
/// Refuses cleanly on source drift, renewed leases, changed authority, or
/// out-of-scope targets without mutating the workspace.
pub(crate) fn revalidate_fix_evidence(
    workspace_root: &Path,
    evidence: &FixEvidence,
) -> Result<(), DoctorRuntimeError> {
    let canonical_ws = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    match evidence {
        FixEvidence::SchemaMigration {
            current_version,
            target_version,
        } => {
            let db_path = doctor_database_path(&canonical_ws).map_err(|(_code, reason)| {
                DoctorRuntimeError::PreconditionFailed {
                    finding: "schema_migration_pending",
                    path: canonical_ws.clone(),
                    reason: format!("database path resolution failed: {reason}"),
                }
            })?;
            let conn = DbConnection::open_file_read_only(&db_path).map_err(|error| {
                DoctorRuntimeError::PreconditionFailed {
                    finding: "schema_migration_pending",
                    path: db_path.clone(),
                    reason: format!("database cannot be reopened for revalidation: {error}"),
                }
            })?;
            let needs =
                conn.needs_migration()
                    .map_err(|error| DoctorRuntimeError::PreconditionFailed {
                        finding: "schema_migration_pending",
                        path: db_path.clone(),
                        reason: format!("migration state could not be revalidated: {error}"),
                    })?;
            if !needs {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "schema_migration_pending",
                    path: db_path,
                    reason: "schema migrations are no longer pending".to_owned(),
                });
            }
            let observed = conn.schema_version().ok().flatten().unwrap_or(0);
            if observed != *current_version {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "schema_migration_pending",
                    path: db_path,
                    reason: format!(
                        "schema version changed after planning (planned v{current_version} -> {target_version}, observed v{observed})"
                    ),
                });
            }
            Ok(())
        }
        FixEvidence::BeadsJsonlDrift {
            authority,
            expected_row_count,
            jsonl_blake3,
            db_fingerprint,
            ..
        } => {
            let jsonl_path = canonical_ws.join(".beads").join("issues.jsonl");
            if *authority != BeadsTrackerAuthority::DatabaseAuthoritative {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "beads_jsonl_drift",
                    path: jsonl_path,
                    reason: "tracker authority is not database-authoritative".to_owned(),
                });
            }
            match inspect_beads_tracker(&canonical_ws) {
                Some(BeadsInspection::Drift {
                    authority: live_authority,
                    expected_row_count: live_count,
                    jsonl_blake3: live_jsonl_blake3,
                    db_fingerprint: live_db_fp,
                    ..
                }) => {
                    if live_authority != BeadsTrackerAuthority::DatabaseAuthoritative {
                        return Err(DoctorRuntimeError::PreconditionFailed {
                            finding: "beads_jsonl_drift",
                            path: jsonl_path,
                            reason: format!(
                                "tracker authority changed after planning to {live_authority:?}"
                            ),
                        });
                    }
                    if live_count != *expected_row_count
                        || live_jsonl_blake3 != *jsonl_blake3
                        || live_db_fp != *db_fingerprint
                    {
                        return Err(DoctorRuntimeError::PreconditionFailed {
                            finding: "beads_jsonl_drift",
                            path: jsonl_path,
                            reason: format!(
                                "tracker source changed after planning (planned rows={expected_row_count}, observed rows={live_count})"
                            ),
                        });
                    }
                    Ok(())
                }
                Some(BeadsInspection::Synchronized) => {
                    Err(DoctorRuntimeError::PreconditionFailed {
                        finding: "beads_jsonl_drift",
                        path: jsonl_path,
                        reason: "Beads JSONL drift was already resolved after planning".to_owned(),
                    })
                }
                Some(BeadsInspection::UnsafeOrUnreadable(reason)) => {
                    Err(DoctorRuntimeError::PreconditionFailed {
                        finding: "beads_jsonl_drift",
                        path: jsonl_path,
                        reason,
                    })
                }
                None => Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "beads_jsonl_drift",
                    path: jsonl_path,
                    reason: ".beads directory disappeared after planning".to_owned(),
                }),
            }
        }
        FixEvidence::WorkspaceConfigAtomicRewrite {
            config_path,
            config_blake3,
            retired_key,
            ..
        } => {
            let expected_path = canonical_ws.join(".ee").join("config.toml");
            if config_path != &expected_path
                && config_path != &workspace_root.join(".ee/config.toml")
            {
                return Err(DoctorRuntimeError::BlastRadiusExceeded {
                    path: config_path.clone(),
                    allowed_roots: vec![canonical_ws.join(".ee")],
                });
            }
            check_no_symlinks_under_workspace(&canonical_ws, &expected_path)?;
            let contents = match crate::config::read_workspace_config_contents(&canonical_ws) {
                Ok(Some(contents)) => contents,
                Ok(None) => {
                    return Err(DoctorRuntimeError::PreconditionFailed {
                        finding: "workspace_config_atomic_rewrite_needed",
                        path: expected_path,
                        reason: "workspace config disappeared or became unreadable after planning"
                            .to_owned(),
                    });
                }
                Err(error) => {
                    return Err(DoctorRuntimeError::PreconditionFailed {
                        finding: "workspace_config_atomic_rewrite_needed",
                        path: expected_path,
                        reason: format!(
                            "workspace config read failed during revalidation: {error}"
                        ),
                    });
                }
            };
            let observed_hash = blake3::hash(contents.as_bytes()).to_hex().to_string();
            if observed_hash != *config_blake3 {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "workspace_config_atomic_rewrite_needed",
                    path: expected_path,
                    reason: "workspace config changed after planning".to_owned(),
                });
            }
            match ConfigFile::parse(&contents) {
                Err(ConfigParseError::RetiredKey { key, .. }) if key == *retired_key => Ok(()),
                _ => Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "workspace_config_atomic_rewrite_needed",
                    path: expected_path,
                    reason: format!(
                        "retired key '{retired_key}' is no longer the active parse condition"
                    ),
                }),
            }
        }
        FixEvidence::AgentCoordinationStaleLease {
            reservation_marker,
            marker_blake3,
            externally_owned,
            ..
        } => {
            if *externally_owned {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "agent_coordination_stale_lease",
                    path: reservation_marker.clone(),
                    reason: "external leases are externally owned and cannot be quarantined"
                        .to_owned(),
                });
            }
            let parsed = parse_reservation_marker(workspace_root, reservation_marker)?;
            if !parsed.workspace_bound {
                return Err(DoctorRuntimeError::BlastRadiusExceeded {
                    path: reservation_marker.clone(),
                    allowed_roots: vec![canonical_ws],
                });
            }
            if parsed.externally_owned {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "agent_coordination_stale_lease",
                    path: reservation_marker.clone(),
                    reason: "reservation marker is now externally owned".to_owned(),
                });
            }
            if parsed.expires_utc > Utc::now() {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "agent_coordination_stale_lease",
                    path: reservation_marker.clone(),
                    reason: format!(
                        "reservation lease was renewed (expires_at={}) and is now live",
                        parsed.expires_at
                    ),
                });
            }
            if parsed.blake3 != *marker_blake3 {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "agent_coordination_stale_lease",
                    path: reservation_marker.clone(),
                    reason: "reservation marker changed on disk after planning".to_owned(),
                });
            }
            if !parsed.exclusive {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "agent_coordination_stale_lease",
                    path: reservation_marker.clone(),
                    reason: "reservation marker is no longer an exclusive lease".to_owned(),
                });
            }
            Ok(())
        }
        FixEvidence::SnapshotBackupOwed {
            label,
            source_db_path,
            source_db_blake3,
            marker_path,
            marker_blake3,
            ..
        } => {
            let expected_db = doctor_database_path(&canonical_ws).map_err(|(_code, reason)| {
                DoctorRuntimeError::PreconditionFailed {
                    finding: "snapshot_backup_owed",
                    path: canonical_ws.clone(),
                    reason: format!("database path resolution failed: {reason}"),
                }
            })?;
            let raw_expected_db = doctor_database_path(workspace_root).ok();
            if source_db_path != &expected_db && raw_expected_db.as_ref() != Some(source_db_path) {
                return Err(DoctorRuntimeError::BlastRadiusExceeded {
                    path: source_db_path.clone(),
                    allowed_roots: vec![canonical_ws.join(".ee")],
                });
            }
            let observed_db_hash = hash_file_blake3_no_follow(&canonical_ws, &expected_db)?;
            if observed_db_hash != *source_db_blake3 {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "snapshot_backup_owed",
                    path: expected_db,
                    reason: "source database changed after planning".to_owned(),
                });
            }
            if let Some(expected_marker_hash) = marker_blake3.as_deref() {
                let Some(marker) = marker_path.as_deref() else {
                    return Err(DoctorRuntimeError::PreconditionFailed {
                        finding: "snapshot_backup_owed",
                        path: expected_db,
                        reason: "backup obligation marker path is missing".to_owned(),
                    });
                };
                let live = inspect_backup_owed_marker(&canonical_ws)?.ok_or_else(|| {
                    DoctorRuntimeError::PreconditionFailed {
                        finding: "snapshot_backup_owed",
                        path: marker.to_path_buf(),
                        reason: "backup obligation marker disappeared after planning".to_owned(),
                    }
                })?;
                if live.marker_blake3.as_deref() != Some(expected_marker_hash)
                    || live.label != *label
                {
                    return Err(DoctorRuntimeError::PreconditionFailed {
                        finding: "snapshot_backup_owed",
                        path: marker.to_path_buf(),
                        reason: "backup obligation marker changed after planning".to_owned(),
                    });
                }
            }
            if backup_label_already_satisfied(&canonical_ws, label, &expected_db) {
                return Err(DoctorRuntimeError::PreconditionFailed {
                    finding: "snapshot_backup_owed",
                    path: expected_db,
                    reason: format!("snapshot backup '{label}' was already created after planning"),
                });
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Ordering, beads_update_order};

    #[test]
    fn beads_update_order_compares_instants_across_offsets_and_precision() {
        let db = "2026-12-18T10:39:58.951755678+00:00";
        for (export, expected) in [
            ("2026-12-18T10:39:58.951755678Z", Ordering::Equal),
            ("2026-12-18T05:39:58.951755678-05:00", Ordering::Equal),
            ("2026-12-18T10:39:58Z", Ordering::Greater),
            ("2026-12-18T05:39:58.951755679-05:00", Ordering::Less),
        ] {
            assert_eq!(beads_update_order(db, export), Some(expected));
            assert_eq!(beads_update_order(export, db), Some(expected.reverse()));
        }
    }

    #[test]
    fn beads_update_order_requires_two_valid_timestamps() {
        let valid = "2026-12-18T10:39:58Z";
        for invalid in ["", "invalid", "2026-12-18T10:39:58"] {
            assert_eq!(beads_update_order(valid, invalid), None);
            assert_eq!(beads_update_order(invalid, valid), None);
        }
    }
}
