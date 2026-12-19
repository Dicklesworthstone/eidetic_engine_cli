#!/usr/bin/env python3
"""Emit, populate, and cryptographically verify ee.release_candidate_proof.v1 capsules.

Supports four modes:
1. Skeleton mode (used by scripts/rch_run.sh for single-command dispatches):
   emit_proof_capsule.py --log L --base SHA --dirty N --host H --run-exit E
                         --command C --out PATH
   Always emits `completeness.populated = false` with structured
   `completeness.unestablished` objects `{item, reason, blockedBy}`.

2. Candidate population mode (bd-reality-core-convergence-1azkt.76):
   emit_proof_capsule.py --populate-candidate --candidate-manifest M [--out PATH]
   Ingests a manifest and hashes the supplied stage logs, candidate binaries,
   and evidence. Native entries can bind their staged archive and probe too.
   `completeness.populated` describes the evidence declared in that manifest.

3. Cryptographic verification mode (bd-reality-core-convergence-1azkt.76):
   emit_proof_capsule.py --verify-capsule PATH --expected-sha SHA
                         [--expected-binary BIN] [--verify-logs]
   Recomputes `capsuleHash` over every field except `capsuleHash` and
   `generatedAt`, validates recursively against the committed schema, and fails
   closed (`EE_CAPSULE_RC=1`, exit 1) on tamper, SHA mismatch, missing stages,
   or `completeness.populated != true`.
   With --release-archive PATH --release-probe PATH --expected-version VERSION,
   it checks stage log evidence, the candidate's committed lockfiles, and the
   native archive, executable and probe bytes for that target.
   With --verify-rch-policy it requires the committed Rust stage inventory,
   with matching pinned RCH receipts and their retained terminal streams.
   With --dsr-manifest PATH --staging-dir PATH --expected-version VERSION, it
   applies the committed Rust, auxiliary and archive policies at private DSR
   staging. The Windows binding establishes packaging only.

4. Self-test mode:
   emit_proof_capsule.py --self-test
"""

from __future__ import annotations

import argparse
import collections
import datetime
import hashlib
import hmac
import json
import math
import pathlib
import platform
import re
import subprocess
import sys
import tarfile
from typing import Any

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[1]
SCHEMA = REPO / "docs" / "schemas" / "ee.release_candidate_proof.v1.json"

HEX40_RE = re.compile(r"^[0-9a-f]{40}$")
HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
RFC3339_RE = re.compile(
    r"^\d{4}-\d{2}-\d{2}[Tt]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:[Zz]|[+-]\d{2}:\d{2})$"
)
ZERO_SHA40 = "0" * 40
RELEASE_PROBE_SCHEMA = "ee.release_probe.v1"
NATIVE_INVENTORY = "ee.native_release_checks.v1"
CORPUS_PROBE_SCHEMA = "ee.real_corpus_probe.v2"
CORPUS_GRADING_SCHEMA = "ee.real_shape_cass.grading.v2"
CORPUS_MANIFEST_SCHEMA = "ee.real_shape_cass.manifest.v2"
CORPUS_JUDGMENTS_SCHEMA = "ee.real_shape_cass.judgments.v2"
RELEASE_PROBE_CHECKS = {
    "neural_backend_active": "precondition",
    "walking_skeleton": "check",
    "search_deterministic_parallel": "check",
    "pack_deterministic_parallel": "check",
    "ask_direct_hit": "check",
    "rule_searchable": "check",
    "rule_packs_beside_source": "check",
    "unrelated_query_abstains": "check",
    "status_doctor_agree": "check",
    "model_missing_fallback": "check",
    "model_receipt_fresh": "check",
    "learn_loop_applies": "check",
    "concurrent_writes_intact": "check",
    "target_triple_matches": "check",
    "pack_near_tie_determinism": "check",
}


def _reject_json_constant(const: str) -> Any:
    raise ValueError(f"invalid non-standard JSON constant {const!r}")


def _unique_json_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("JSON object has duplicate fields")
    return result


def _is_strict_int(value: Any) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)

sys.path.insert(0, str(HERE))
sys.path.insert(1, str(HERE.parent))


def _unestablished(item: str, reason: str, blocked_by: str | None = None) -> dict[str, Any]:
    return {"item": item, "reason": reason, "blockedBy": blocked_by}


def _tool_version(binary: str) -> str | None:
    try:
        out = subprocess.run(
            [binary, "--version"], capture_output=True, text=True, timeout=30
        )
        return out.stdout.strip() or None
    except (FileNotFoundError, subprocess.TimeoutExpired):
        return None


def _resolve_commit_sha(base: str, repo_root: pathlib.Path) -> tuple[str, bool]:
    """Return (40-hex commit, resolved_cleanly)."""
    candidate = base.strip().lower()
    if HEX40_RE.fullmatch(candidate):
        return candidate, True
    rev = "HEAD" if not base.strip() or base.strip() == "unknown" else base.strip()
    try:
        out = subprocess.run(
            ["git", "rev-parse", "--verify", f"{rev}^{{commit}}"],
            cwd=str(repo_root),
            capture_output=True,
            text=True,
            timeout=10,
        )
        resolved = out.stdout.strip().lower()
        if out.returncode == 0 and HEX40_RE.fullmatch(resolved):
            return resolved, True
    except (FileNotFoundError, subprocess.TimeoutExpired):
        pass
    return ZERO_SHA40, False


def _sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def _sha256_bytes(payload: bytes) -> str:
    return hashlib.sha256(payload).hexdigest()


def _committed_blob(repo_root: pathlib.Path, commit: str, path: str) -> bytes:
    if not HEX40_RE.fullmatch(commit) or commit == ZERO_SHA40:
        raise ValueError("expected a full candidate commit SHA")
    command = ["git", "show", "--no-textconv", f"{commit}^{{commit}}:{path}"]
    result = subprocess.run(command, cwd=repo_root, capture_output=True, timeout=10)
    if result.returncode != 0:
        raise ValueError(f"could not read {path} from the candidate tree")
    return result.stdout


def verify_candidate_tree(
    capsule: dict[str, Any], repo_root: pathlib.Path, expected_version: str
) -> list[str]:
    try:
        import tomllib
    except ModuleNotFoundError:
        return ["candidate tree verification requires Python 3.11 or later"]

    commit = capsule["source"]["commit"]
    try:
        cargo_manifest = tomllib.loads(_committed_blob(repo_root, commit, "Cargo.toml").decode())
        cargo_lock = _sha256_bytes(_committed_blob(repo_root, commit, "Cargo.lock"))
        franken_lock = _sha256_bytes(_committed_blob(repo_root, commit, "franken-stack.lock"))
    except (OSError, ValueError, subprocess.TimeoutExpired) as exc:
        return [str(exc)]
    if cargo_manifest.get("package", {}).get("version") != expected_version:
        return ["expected release version differs from candidate Cargo.toml"]
    dependencies = capsule["effectiveDependencies"]
    expected = {
        "cargoLockSha256": cargo_lock,
        "frankenStackLockSha256": franken_lock,
        "lockfileHash": franken_lock,
    }
    return [
        f"candidate tree {field} differs from capsule"
        for field, digest in expected.items()
        if dependencies.get(field) != digest
    ]


def _archive_executable_sha256(archive: pathlib.Path, executable_name: str) -> str:
    executable_sha = None
    with tarfile.open(archive, mode="r|xz") as contents:
        for member in contents:
            name = pathlib.PurePosixPath(member.name)
            if name.name != executable_name:
                continue
            if (
                executable_sha is not None
                or not member.isfile()
                or name.is_absolute()
                or ".." in name.parts
            ):
                raise ValueError(f"expected exactly one regular {executable_name} member")
            handle = contents.extractfile(member)
            if handle is None:
                raise ValueError(f"could not read {executable_name} member")
            with handle:
                digest = hashlib.sha256()
                for chunk in iter(lambda: handle.read(65536), b""):
                    digest.update(chunk)
                executable_sha = digest.hexdigest()
    if executable_sha is None:
        raise ValueError(f"archive contains no {executable_name} member")
    return executable_sha


def validate_native_probe(probe_bytes: bytes, captures: pathlib.Path) -> tuple[dict, str]:
    """Used by both the native producer and the independent staging pass."""
    from release_pack_determinism import STAGE, grade

    probe = json.loads(
        probe_bytes, parse_constant=_reject_json_constant, object_pairs_hook=_unique_json_object,
    )
    if not isinstance(probe, dict) or probe.get("schema") != RELEASE_PROBE_SCHEMA:
        raise ValueError("invalid release probe schema")
    if probe.get("inventory") != NATIVE_INVENTORY:
        raise ValueError("release probe lacks the required native inventory version")
    checks = probe.get("checks")
    if not isinstance(checks, list):
        raise ValueError("release probe lacks its check inventory")
    observations = {}
    for row in checks:
        if not isinstance(row, dict):
            raise ValueError("invalid release probe check")
        check_id = row.get("id")
        if not isinstance(check_id, str) or check_id not in RELEASE_PROBE_CHECKS or check_id in observations:
            raise ValueError("release probe contains an unknown or duplicate check")
        if row.get("kind") != RELEASE_PROBE_CHECKS[check_id] or row.get("pass") is not True:
            raise ValueError(f"release probe check {check_id} did not pass")
        observed = row.get("observed")
        if not isinstance(observed, str) or not observed.strip():
            raise ValueError(f"release probe check {check_id} did not retain an observation")
        if check_id == "neural_backend_active" and observed != "embed_backend=neural_local":
            raise ValueError("release probe did not observe the neural backend")
        observations[check_id] = observed
    missing = RELEASE_PROBE_CHECKS.keys() - observations.keys()
    if missing:
        raise ValueError(f"release probe omitted mandatory checks: {sorted(missing)}")
    if probe.get("verdict") != "pass" or probe.get("failed") != []:
        raise ValueError("release probe did not report a complete pass")

    identity = probe.get("binary")
    if not isinstance(identity, dict) or identity.get("gitDirty") is not False:
        raise ValueError("release probe must report a clean executable")
    # The observation is a summary, never a substitute for the per-command
    # captures. Grade those again before trusting any reported outcome.
    try:
        observed = json.loads(observations[STAGE], parse_constant=_reject_json_constant,
                              object_pairs_hook=_unique_json_object)
        events = captures / "events.jsonl"
        if captures.is_symlink() or events.is_symlink() or not events.is_file():
            raise ValueError("expected a regular near-tie event log")
        digest = _sha256_file(events)
        actual = grade(captures, require_complete=True)
        if _sha256_file(events) != digest:
            raise ValueError("near-tie event log changed while grading")
    except (OSError, ValueError, KeyError, TypeError, IndexError, AttributeError, OverflowError) as exc:
        raise ValueError(f"invalid near-tie captures: {exc}") from exc
    if (actual["pass"] is not True
            or json.dumps(actual, sort_keys=True) != json.dumps(observed, sort_keys=True)
            or actual["sourceCommit"] != identity.get("gitCommit")
            or actual["binarySha256"] != identity.get("sha256")
            or actual["targetTriple"] != identity.get("targetTriple")
            or actual["version"] != identity.get("version")
            or actual["gitDirty"] is not False):
        raise ValueError("near-tie evidence does not match the native probe")
    return probe, digest


def native_release_artifact_bindings(
    binary: dict[str, Any], archive: pathlib.Path, probe_path: pathlib.Path, commit: str
) -> dict[str, str]:
    """Validate the full native probe and return digests over the staged bytes."""
    target = binary["target"]
    if archive.name != f"ee-{target}.tar.xz":
        raise ValueError(f"archive filename does not match target {target}")
    if probe_path.is_symlink() or not probe_path.is_file():
        raise ValueError("expected a regular native probe receipt")
    probe_bytes = probe_path.read_bytes()
    probe, digest = validate_native_probe(probe_bytes, probe_path.with_suffix(".near-tie"))
    identity = probe["binary"]
    expected = {"gitCommit": commit, "version": binary["version"], "targetTriple": target}
    if any(identity.get(field) != value for field, value in expected.items()):
        raise ValueError("release probe executable source, version or target differs from candidate")

    archive_sha = _sha256_file(archive)
    archive_receipt = probe.get("archive")
    if not isinstance(archive_receipt, dict) or archive_receipt.get("sha256") != archive_sha:
        raise ValueError("staged archive SHA-256 differs from release probe")
    executable_sha = _archive_executable_sha256(archive, "ee")
    if executable_sha != identity.get("sha256") or executable_sha != binary["sha256"]:
        raise ValueError("archived executable SHA-256 differs from probe or candidate binary")
    return {"archiveSha256": archive_sha, "probeSha256": _sha256_bytes(probe_bytes),
            "nearTieEventsSha256": digest}


def compute_capsule_hash(capsule: dict[str, Any]) -> str:
    """Content address of every field except capsuleHash and generatedAt."""
    hash_input = {
        key: value
        for key, value in capsule.items()
        if key not in ("capsuleHash", "generatedAt")
    }
    encoded = json.dumps(
        hash_input, sort_keys=True, separators=(",", ":"), allow_nan=False
    ).encode("utf-8")
    return hashlib.blake2b(encoded, digest_size=32).hexdigest()


def host_cfg_label() -> str:
    system = platform.system().lower()
    family = "unix" if system in {"darwin", "linux", "freebsd"} else system
    return f"target_family={family}, target_os={system}"


def classify_terminator(run_exit: int, no_verdict_cause: str | None) -> str:
    """Classify a dispatched verdict's terminator (bd-reality-core-convergence-1azkt.70)."""
    if run_exit == 124 or no_verdict_cause == "TIMEOUT":
        return "timeout"
    if (
        run_exit in (130, 137, 143)
        or (128 < run_exit <= 192)
        or no_verdict_cause == "CANCELLED"
    ):
        return "signal"
    if (
        no_verdict_cause in ("NOT_RUN", "INFRA_ERROR")
        or run_exit == 3
        or (70 <= run_exit <= 79)
    ):
        return "infra_refusal"
    return "product_verdict"


def build_capsule(
    log: pathlib.Path | None,
    base: str,
    dirty: int,
    host: str | None,
    run_exit: int,
    command: str,
    repo_root: pathlib.Path = REPO,
) -> dict[str, Any]:
    from grade_test_log import parse, strip_ansi  # noqa: F401  (same directory)

    unestablished: list[dict[str, Any]] = []
    results: list[dict[str, Any]] = []

    commit_sha, commit_resolved = _resolve_commit_sha(base, repo_root)
    if not commit_resolved:
        unestablished.append(
            _unestablished(
                "source.commit",
                f"could not resolve 40-hex commit SHA from base {base!r}",
            )
        )

    pairs: list[dict[str, Any]] = []
    problems: list[str] = []
    announced_targets: list[str] = []
    if log is not None and log.is_file():
        pairs, problems, announced_targets = parse(
            log.read_text(errors="replace").splitlines()
        )
    else:
        unestablished.append(
            _unestablished("results", "no readable log was supplied")
        )

    for pair in pairs:
        reconciles = pair["announced"] == pair["counted"]
        if pair["announced"] == 0 or not reconciles:
            status, cause = "INFRA_ERROR", "NOT_RUN"
        elif run_exit == 124:
            status, cause = "TIMEOUT", "TIMEOUT"
        elif run_exit in (130, 143):
            status, cause = "CANCELLED", "CANCELLED"
        elif run_exit == 137 or (128 < run_exit <= 192):
            status, cause = "INFRA_ERROR", "INFRA_ERROR"
        elif pair["verdict"] == "ok" and pair["failed"] == 0 and run_exit == 0:
            status, cause = "PASS", None
        else:
            status, cause = "FAIL", None
        results.append(
            {
                "stage": pair["target"],
                "status": status,
                "exitCode": run_exit,
                "target": pair["target"],
                "announced": pair["announced"],
                "executed": pair["counted"],
                "workerHost": host,
                "noVerdictCause": cause,
                "terminatorClass": classify_terminator(run_exit, cause),
            }
        )
    for problem in problems:
        results.append(
            {
                "stage": "unattributed",
                "status": "INFRA_ERROR",
                "noVerdictCause": "NOT_RUN",
                "terminatorClass": classify_terminator(run_exit, "NOT_RUN"),
                "reason": problem,
                "workerHost": host,
            }
        )

    if len(announced_targets) > 1:
        unestablished.append(
            _unestablished(
                "results[].stage/target",
                f"{len(announced_targets)} targets announced in one log "
                f"({', '.join(announced_targets)}), so each summary's attribution to "
                "a target is ADVISORY -- cargo interleaves `Running` lines under "
                "`-j N` and nothing in the log binds a summary to a target. "
                "Dispatch one target per invocation when per-target attribution "
                "has to be established.",
            )
        )

    if host is None:
        unestablished.append(
            _unestablished(
                "results[].workerHost",
                "the run log did not name a worker; a verdict without a host is reported, not reproducible",
            )
        )

    local_host = platform.node().split(".")[0]
    run_was_remote = host is not None and host != local_host
    if run_was_remote:
        evaluated_cfg = None
        unestablished.append(
            _unestablished(
                "toolchain.evaluatedUnderCfg",
                f"the tests ran on {host}, not on this machine ({local_host}), so the cfg set they were evaluated under is not knowable here.",
            )
        )
    else:
        evaluated_cfg = host_cfg_label()
    if dirty:
        unestablished.append(
            _unestablished(
                "source.treeish",
                f"the tree carried {dirty} uncommitted file(s), so this verdict is bound to a working state rather than to a commit",
            )
        )

    for item, reason, blocked_by in (
        ("effectiveDependencies.siblingPins", "not resolved by this emitter", None),
        ("binaries", "no candidate binary was hashed by this run", None),
        ("testInventory", "no cross-shard logical-test inventory was computed", None),
        ("performance.samples", "this emitter records no timing samples", None),
        ("evidenceHashes", "no evidence artifacts were hashed", None),
        (
            "runIdentifiers.hostedCi",
            "hosted workflows are disabled (bd-hvlm2), so there is no hosted run id to bind -- recorded as null, never invented",
            "bd-hvlm2",
        ),
        (
            "manifest.manifestHash",
            "this run did not execute through scripts/verify.sh, so no manifest governed it.",
            "bd-pnj3s",
        ),
    ):
        unestablished.append(_unestablished(item, reason, blocked_by))

    franken_lock = repo_root / "franken-stack.lock"
    cargo_lock = repo_root / "Cargo.lock"
    franken_lock_hash = _sha256_file(franken_lock) if franken_lock.is_file() else None
    cargo_lock_hash = _sha256_file(cargo_lock) if cargo_lock.is_file() else None
    lock_hash = franken_lock_hash or cargo_lock_hash
    if lock_hash is None:
        unestablished.append(
            _unestablished(
                "effectiveDependencies.lockfileHash",
                "neither franken-stack.lock nor Cargo.lock was present to hash",
            )
        )

    capsule: dict[str, Any] = {
        "schema": "ee.release_candidate_proof.v1",
        "capsuleHash": ZERO_SHA40 + "0" * 24,
        "generatedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "completeness": {"populated": False, "unestablished": unestablished},
        "source": {"treeish": base, "commit": commit_sha, "dirty": bool(dirty)},
        "effectiveDependencies": {
            "lockfileHash": lock_hash,
            "cargoLockSha256": cargo_lock_hash,
            "frankenStackLockSha256": franken_lock_hash,
            "siblingPins": [],
        },
        "toolchain": {
            "rustc": _tool_version("rustc") or "unknown",
            "cargo": _tool_version("cargo") or "unknown",
            "channel": "unknown",
            "target": platform.machine(),
            "evaluatedUnderCfg": evaluated_cfg,
        },
        "manifest": {"stageCount": len(results), "manifestHash": None},
        "binaries": [],
        "testInventory": {"logicalTests": None, "shards": []},
        "results": results,
        "performance": {"samples": []},
        "runIdentifiers": {"rch": command, "hostedCi": None},
        "evidenceHashes": [],
    }
    capsule["capsuleHash"] = compute_capsule_hash(capsule)
    return capsule


def populate_candidate_capsule(
    candidate_manifest: dict[str, Any],
    repo_root: pathlib.Path = REPO,
    base_override: str | None = None,
    dirty_override: int | None = None,
) -> dict[str, Any]:
    """Assemble a candidate proof capsule from verified stage/binary inputs."""
    unestablished: list[dict[str, Any]] = []

    raw_base = base_override if base_override is not None else str(candidate_manifest.get("base", ""))
    commit_sha, commit_resolved = _resolve_commit_sha(raw_base, repo_root)
    if not commit_resolved or commit_sha == ZERO_SHA40:
        unestablished.append(
            _unestablished(
                "source.commit",
                f"candidate base {raw_base!r} is not a valid 40-hex commit SHA",
            )
        )

    if dirty_override is not None:
        dirty_val: Any = dirty_override
        dirty = bool(dirty_val)
    else:
        raw_dirty = candidate_manifest.get("dirty", 0)
        if raw_dirty is None:
            dirty_val = 0
            dirty = False
        elif isinstance(raw_dirty, bool):
            dirty_val = int(raw_dirty)
            dirty = raw_dirty
        elif _is_strict_int(raw_dirty) and raw_dirty >= 0:
            dirty_val = raw_dirty
            dirty = bool(raw_dirty)
        else:
            dirty_val = raw_dirty
            dirty = True
            unestablished.append(
                _unestablished(
                    "source.dirty",
                    f"invalid dirty value {raw_dirty!r}; expected non-negative integer or boolean",
                )
            )
    if dirty and not any(u["item"] == "source.dirty" for u in unestablished):
        unestablished.append(
            _unestablished(
                "source.dirty",
                f"working tree reported dirty={dirty_val}; candidate requires a clean tree",
            )
        )

    def lock_hash_for(path: str) -> str | None:
        try:
            return _sha256_bytes(_committed_blob(repo_root, commit_sha, path))
        except (OSError, ValueError, subprocess.TimeoutExpired):
            lock_path = repo_root / path
            return _sha256_file(lock_path) if lock_path.is_file() else None

    cargo_lock_hash = lock_hash_for("Cargo.lock")
    franken_lock_hash = lock_hash_for("franken-stack.lock")
    lock_hash = franken_lock_hash or cargo_lock_hash
    if lock_hash is None:
        unestablished.append(
            _unestablished(
                "effectiveDependencies.lockfileHash",
                "neither franken-stack.lock nor Cargo.lock exists under repo root",
            )
        )

    raw_manifest_path = candidate_manifest.get("manifestPath")
    manifest_rel = (
        raw_manifest_path
        if isinstance(raw_manifest_path, str) and raw_manifest_path
        else "scripts/verify-budget.toml"
    )
    if raw_manifest_path is not None and not isinstance(raw_manifest_path, str):
        unestablished.append(
            _unestablished(
                "manifest.manifestPath",
                f"manifestPath must be a string, got {type(raw_manifest_path).__name__}",
            )
        )
    manifest_file = (
        pathlib.Path(manifest_rel)
        if pathlib.Path(manifest_rel).is_absolute()
        else (repo_root / manifest_rel)
    )
    raw_required_stages = candidate_manifest.get("requiredStages", [])
    if isinstance(raw_required_stages, list) and all(
        isinstance(s, str) for s in raw_required_stages
    ):
        required_stages = list(raw_required_stages)
    else:
        required_stages = []
        unestablished.append(
            _unestablished(
                "manifest.requiredStages",
                "requiredStages must be a list of strings",
            )
        )
    if manifest_file.is_file():
        manifest_payload = {
            "manifestPath": manifest_rel,
            "verifyBudgetSha256": _sha256_file(manifest_file),
            "requiredStages": sorted(required_stages),
        }
        manifest_hash = _sha256_bytes(
            json.dumps(
                manifest_payload, sort_keys=True, separators=(",", ":"), allow_nan=False
            ).encode("utf-8")
        )
    else:
        manifest_hash = None
        unestablished.append(
            _unestablished(
                "manifest.manifestHash",
                f"verification manifest file missing: {manifest_rel}",
            )
        )

    binaries: list[dict[str, Any]] = []
    raw_binaries = candidate_manifest.get("binaries", [])
    if not isinstance(raw_binaries, list):
        unestablished.append(
            _unestablished(
                "binaries",
                f"binaries must be a list, got {type(raw_binaries).__name__}",
            )
        )
        raw_binaries = []
    for idx, entry in enumerate(raw_binaries):
        if not isinstance(entry, dict):
            unestablished.append(
                _unestablished(f"binaries[{idx}]", "binary entry must be an object")
            )
            continue
        raw_path_val = entry.get("path", "")
        if not isinstance(raw_path_val, str):
            unestablished.append(
                _unestablished(
                    f"binaries[{idx}].path",
                    f"binary path must be a string, got {type(raw_path_val).__name__}",
                )
            )
            continue
        raw_path = raw_path_val
        bin_path = (
            pathlib.Path(raw_path)
            if pathlib.Path(raw_path).is_absolute()
            else (repo_root / raw_path)
        )
        if not raw_path or not bin_path.is_file():
            unestablished.append(
                _unestablished(
                    f"binaries[{idx}]",
                    f"candidate binary file missing: {raw_path!r}",
                )
            )
            continue
        computed_sha = _sha256_file(bin_path)
        declared_sha = entry.get("sha256")
        if declared_sha is not None and (
            not isinstance(declared_sha, str) or declared_sha.lower() != computed_sha
        ):
            unestablished.append(
                _unestablished(
                    f"binaries[{idx}].sha256",
                    f"binary SHA-256 mismatch for {raw_path}: declared {declared_sha}, actual {computed_sha}",
                )
            )
            continue
        bin_obj: dict[str, Any] = {
            "path": raw_path,
            "sha256": computed_sha,
            "version": str(entry.get("version") or "unknown"),
            "target": str(entry.get("target") or platform.machine()),
        }
        if isinstance(entry.get("features"), list):
            bin_obj["features"] = [str(f) for f in entry["features"]]
        archive_path, probe_path = entry.get("archivePath"), entry.get("probePath")
        if archive_path is not None or probe_path is not None:
            try:
                if not isinstance(archive_path, str) or not archive_path:
                    raise ValueError("archivePath is required for artifact bindings")
                archive = repo_root / archive_path
                if probe_path is None:
                    executable = "ee.exe" if bin_obj["target"].endswith("-windows-msvc") else "ee"
                    if _archive_executable_sha256(archive, executable) != computed_sha:
                        raise ValueError("archive executable differs from the candidate binary")
                    bin_obj["archiveSha256"] = _sha256_file(archive)
                else:
                    if not isinstance(probe_path, str) or not probe_path:
                        raise ValueError("probePath must name the native probe receipt")
                    bin_obj.update(native_release_artifact_bindings(
                        bin_obj, archive, repo_root / probe_path, commit_sha,
                    ))
            except (OSError, EOFError, ValueError, tarfile.TarError) as exc:
                unestablished.append(_unestablished(f"binaries[{idx}].archive", str(exc)))
        binaries.append(bin_obj)
    if not binaries:
        unestablished.append(
            _unestablished("binaries", "at least one verified candidate binary is required")
        )

    evidence_hashes: list[dict[str, str]] = []
    repo_resolved = repo_root.resolve()
    raw_evidence_paths = candidate_manifest.get("evidencePaths", [])
    if not isinstance(raw_evidence_paths, list):
        unestablished.append(
            _unestablished(
                "evidenceHashes",
                f"evidencePaths must be a list of strings, got {type(raw_evidence_paths).__name__}",
            )
        )
        raw_evidence_paths = []
    for raw_ev in raw_evidence_paths:
        if not isinstance(raw_ev, str):
            unestablished.append(
                _unestablished(
                    "evidenceHashes",
                    f"evidence path must be a string, got {type(raw_ev).__name__}",
                )
            )
            continue
        rel_str = raw_ev
        rel_posix = pathlib.PurePosixPath(rel_str)
        if (
            not rel_str
            or rel_str.startswith("/")
            or pathlib.Path(rel_str).is_absolute()
            or ".." in rel_posix.parts
            or "\\" in rel_str
        ):
            unestablished.append(
                _unestablished(
                    "evidenceHashes",
                    f"evidence path must stay repo-relative without traversal, got {rel_str!r}",
                )
            )
            continue
        ev_path = (repo_root / rel_str).resolve()
        try:
            ev_path.relative_to(repo_resolved)
        except ValueError:
            unestablished.append(
                _unestablished(
                    "evidenceHashes",
                    f"evidence path resolves outside repo root: {rel_str!r}",
                )
            )
            continue
        if not ev_path.is_file():
            unestablished.append(
                _unestablished(
                    "evidenceHashes",
                    f"evidence artifact missing on disk: {rel_str}",
                )
            )
            continue
        evidence_hashes.append({"path": rel_str, "sha256": _sha256_file(ev_path)})

    raw_approved_ignored = candidate_manifest.get("approvedIgnoredStages", [])
    if isinstance(raw_approved_ignored, list) and all(
        isinstance(s, str) for s in raw_approved_ignored
    ):
        approved_ignored = set(raw_approved_ignored)
    else:
        approved_ignored = set()
        unestablished.append(
            _unestablished(
                "manifest.approvedIgnoredStages",
                "approvedIgnoredStages must be a list of strings",
            )
        )
    raw_stages = candidate_manifest.get("stages", [])
    if not isinstance(raw_stages, list):
        unestablished.append(
            _unestablished(
                "results",
                f"stages must be a list, got {type(raw_stages).__name__}",
            )
        )
        raw_stages = []
    results: list[dict[str, Any]] = []
    shards: list[dict[str, Any]] = []
    logical_tests = 0
    seen_stages: set[str] = set()

    for idx, st in enumerate(raw_stages):
        if not isinstance(st, dict):
            unestablished.append(
                _unestablished(f"results[{idx}]", "stage entry must be an object")
            )
            continue
        stage_name = str(st.get("stage", "")).strip()
        if not stage_name:
            unestablished.append(
                _unestablished(f"results[{idx}].stage", "stage name is missing")
            )
            continue
        if stage_name in seen_stages:
            unestablished.append(
                _unestablished(
                    f"results[{idx}].stage",
                    f"duplicate stage name {stage_name!r} in candidate stages",
                )
            )
            continue
        seen_stages.add(stage_name)

        stage_commit = st.get("commit") or st.get("headSha")
        if stage_commit is not None and str(stage_commit).lower() != commit_sha:
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].commit",
                    f"stage {stage_name} ran at {stage_commit}, expected single candidate SHA {commit_sha}",
                )
            )

        status = str(st.get("status", "")).upper()
        exit_code = st.get("exitCode")
        no_verdict_cause = st.get("noVerdictCause")
        terminator_class = st.get("terminatorClass") or classify_terminator(
            int(exit_code) if _is_strict_int(exit_code) else 1,
            no_verdict_cause,
        )

        log_path_str = st.get("logPath")
        declared_log_sha = st.get("logSha256")
        computed_log_sha: str | None = None
        if log_path_str:
            lp = (
                pathlib.Path(str(log_path_str))
                if pathlib.Path(str(log_path_str)).is_absolute()
                else (repo_root / str(log_path_str))
            )
            if not lp.is_file():
                unestablished.append(
                    _unestablished(
                        f"results[{stage_name}].logPath",
                        f"stage {stage_name} log file missing on disk: {log_path_str}",
                    )
                )
            else:
                computed_log_sha = _sha256_file(lp)
                if declared_log_sha and str(declared_log_sha).lower() != computed_log_sha:
                    unestablished.append(
                        _unestablished(
                            f"results[{stage_name}].logSha256",
                            f"stage {stage_name} log SHA-256 mismatch: declared {declared_log_sha}, actual {computed_log_sha}",
                        )
                    )
        else:
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].logPath",
                    f"stage {stage_name} omitted logPath so log digest cannot be verified",
                )
            )

        announced = st.get("announced")
        executed = st.get("executed")
        failed = st.get("failed")
        ignored = st.get("ignored")

        if status != "PASS":
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].status",
                    f"stage {stage_name} status is {status!r}, expected 'PASS'",
                )
            )
        if not _is_strict_int(exit_code) or exit_code != 0:
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].exitCode",
                    f"stage {stage_name} exitCode is {exit_code!r}, expected 0",
                )
            )
        if terminator_class != "product_verdict":
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].terminatorClass",
                    f"stage {stage_name} terminatorClass is {terminator_class!r}, expected 'product_verdict'",
                )
            )
        if no_verdict_cause is not None:
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].noVerdictCause",
                    f"stage {stage_name} carries noVerdictCause={no_verdict_cause!r}",
                )
            )
        if failed is not None and (not _is_strict_int(failed) or failed != 0):
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].failed",
                    f"test stage {stage_name} reported failed={failed!r}",
                )
            )
        if (
            ignored is not None
            and (not _is_strict_int(ignored) or ignored != 0)
            and stage_name not in approved_ignored
        ):
            unestablished.append(
                _unestablished(
                    f"results[{stage_name}].ignored",
                    f"test stage {stage_name} reported unapproved ignored={ignored!r}",
                )
            )
        if announced is not None or executed is not None:
            if not _is_strict_int(announced) or announced <= 0:
                unestablished.append(
                    _unestablished(
                        f"results[{stage_name}].announced",
                        f"test stage {stage_name} has invalid/zero announced count: {announced!r}",
                    )
                )
            elif not _is_strict_int(executed) or executed != announced:
                unestablished.append(
                    _unestablished(
                        f"results[{stage_name}].executed",
                        f"test stage {stage_name} executed={executed!r} != announced={announced!r}",
                    )
                )
            else:
                logical_tests += announced
                shards.append({"name": stage_name, "tests": announced})

        row: dict[str, Any] = {
            "stage": stage_name,
            "status": status or "INFRA_ERROR",
            "exitCode": exit_code if _is_strict_int(exit_code) else None,
            "durationSeconds": st.get("durationSeconds"),
            "attempts": st.get("attempts"),
            "reason": st.get("reason"),
            "target": st.get("target"),
            "announced": announced,
            "executed": executed,
            "filteredOut": st.get("filteredOut"),
            "failed": failed,
            "ignored": ignored,
            "logPath": str(log_path_str) if log_path_str else None,
            "logSha256": computed_log_sha or declared_log_sha,
            "workerHost": st.get("workerHost") or candidate_manifest.get("host"),
            "noVerdictCause": no_verdict_cause,
            "terminatorClass": terminator_class,
        }
        if isinstance(stage_commit, str) and HEX40_RE.fullmatch(stage_commit):
            row["commit"] = stage_commit
        receipt_path = st.get("receiptPath")
        if receipt_path is not None:
            receipt = repo_root / receipt_path if isinstance(receipt_path, str) else None
            if not receipt or not receipt.is_file():
                unestablished.append(_unestablished(
                    f"results[{stage_name}].receiptPath", "native receipt could not be read",
                ))
            else:
                row["receiptPath"] = receipt_path
                row["receiptSha256"] = _sha256_file(receipt)
        results.append(row)

    if not results:
        unestablished.append(
            _unestablished("results", "at least one executed stage result is required")
        )
    if logical_tests <= 0 or not shards or logical_tests != sum(s["tests"] for s in shards):
        unestablished.append(
            _unestablished(
                "testInventory.logicalTests",
                "at least one executed test stage with announced == executed > 0 is required",
            )
        )
    for req_stage in required_stages:
        if req_stage not in seen_stages:
            unestablished.append(
                _unestablished(
                    f"results[{req_stage}]",
                    f"mandatory stage {req_stage!r} is missing from candidate results",
                )
            )

    raw_tc = candidate_manifest.get("toolchain")
    tc_in = raw_tc if isinstance(raw_tc, dict) else {}
    default_host = candidate_manifest.get("host")
    local_host = platform.node().split(".")[0]
    evaluated_cfg = tc_in.get("evaluatedUnderCfg")
    if evaluated_cfg is None and (default_host is None or default_host == local_host):
        evaluated_cfg = host_cfg_label()
    toolchain: dict[str, Any] = {
        "rustc": str(tc_in.get("rustc") or _tool_version("rustc") or "unknown"),
        "cargo": str(tc_in.get("cargo") or _tool_version("cargo") or "unknown"),
        "channel": str(tc_in.get("channel") or "nightly"),
        "target": str(tc_in.get("target") or platform.machine()),
        "evaluatedUnderCfg": evaluated_cfg,
    }
    if isinstance(tc_in.get("features"), list):
        toolchain["features"] = [str(f) for f in tc_in["features"]]

    sibling_pins: list[dict[str, Any]] = []
    raw_sibling_pins = candidate_manifest.get("siblingPins", [])
    if isinstance(raw_sibling_pins, list):
        for pin in raw_sibling_pins:
            if isinstance(pin, dict) and "crate" in pin and "resolved" in pin:
                sibling_pins.append(
                    {
                        "crate": str(pin["crate"]),
                        "resolved": str(pin["resolved"]),
                        "path": pin.get("path"),
                    }
                )

    raw_run_ids = candidate_manifest.get("runIdentifiers")
    run_ids_in = raw_run_ids if isinstance(raw_run_ids, dict) else {}
    run_identifiers = {
        "rch": run_ids_in.get("rch"),
        "hostedCi": None,
    }
    dsr_path = candidate_manifest.get("dsrManifestPath")
    if dsr_path is not None:
        path = repo_root / dsr_path if isinstance(dsr_path, str) else None
        if not path or not path.is_file():
            unestablished.append(_unestablished("runIdentifiers.dsrManifestSha256", "DSR manifest could not be read"))
        else:
            run_identifiers["dsrManifestSha256"] = _sha256_file(path)
    raw_perf_samples = candidate_manifest.get("performanceSamples", [])
    perf_samples = (
        [sample for sample in raw_perf_samples if isinstance(sample, dict)]
        if isinstance(raw_perf_samples, list)
        else []
    )

    capsule: dict[str, Any] = {
        "schema": "ee.release_candidate_proof.v1",
        "capsuleHash": ZERO_SHA40 + "0" * 24,
        "generatedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "completeness": {
            "populated": False,
            "unestablished": unestablished,
        },
        "source": {
            "treeish": str(candidate_manifest.get("treeish") or commit_sha),
            "commit": commit_sha,
            "dirty": dirty,
        },
        "effectiveDependencies": {
            "lockfileHash": lock_hash,
            "cargoLockSha256": cargo_lock_hash,
            "frankenStackLockSha256": franken_lock_hash,
            "siblingPins": sibling_pins,
        },
        "toolchain": toolchain,
        "manifest": {
            "stageCount": len(results),
            "manifestHash": manifest_hash,
            "manifestPath": manifest_rel,
        },
        "binaries": binaries,
        "testInventory": {
            "logicalTests": logical_tests,
            "shards": shards,
        },
        "results": results,
        "performance": {"samples": perf_samples},
        "runIdentifiers": run_identifiers,
        "evidenceHashes": evidence_hashes,
    }

    schema_problems = validate(capsule)
    for prob in schema_problems:
        unestablished.append(_unestablished("schema", prob))

    capsule["completeness"]["populated"] = len(unestablished) == 0
    capsule["capsuleHash"] = compute_capsule_hash(capsule)
    return capsule


def _matches_json_type(value: Any, expected: str) -> bool:
    if expected == "null":
        return value is None
    if expected == "boolean":
        return isinstance(value, bool)
    if expected == "integer":
        return isinstance(value, int) and not isinstance(value, bool)
    if expected == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if expected == "string":
        return isinstance(value, str)
    if expected == "array":
        return isinstance(value, list)
    if expected == "object":
        return isinstance(value, dict)
    return True


def _validate_node(
    value: Any, spec: dict[str, Any], path: str, problems: list[str]
) -> None:
    if "const" in spec and value != spec["const"]:
        problems.append(f"{path}: expected const {spec['const']!r}, got {value!r}")
        return

    if "type" in spec:
        allowed_types = (
            spec["type"] if isinstance(spec["type"], list) else [spec["type"]]
        )
        if not any(_matches_json_type(value, t) for t in allowed_types):
            problems.append(
                f"{path}: expected type {allowed_types}, got {type(value).__name__}"
            )
            return

    if "enum" in spec and value not in spec["enum"]:
        problems.append(f"{path}: value {value!r} not in enum {spec['enum']!r}")

    if isinstance(value, str):
        if "pattern" in spec and not re.fullmatch(spec["pattern"], value):
            problems.append(
                f"{path}: value {value!r} does not match pattern {spec['pattern']!r}"
            )
        if spec.get("format") == "date-time":
            if not RFC3339_RE.fullmatch(value):
                problems.append(f"{path}: invalid RFC3339 date-time {value!r}")
            else:
                try:
                    dt = datetime.datetime.fromisoformat(value.replace("Z", "+00:00"))
                    if dt.tzinfo is None:
                        problems.append(f"{path}: RFC3339 date-time missing timezone {value!r}")
                except ValueError:
                    problems.append(f"{path}: invalid RFC3339/ISO date-time {value!r}")

    if isinstance(value, (int, float)) and not isinstance(value, bool):
        if isinstance(value, float) and (math.isnan(value) or math.isinf(value)):
            problems.append(f"{path}: non-finite number {value!r} not permitted in JSON")
        elif "minimum" in spec and value < spec["minimum"]:
            problems.append(f"{path}: value {value} < minimum {spec['minimum']}")

    if isinstance(value, dict):
        for req in spec.get("required", []):
            if req not in value:
                problems.append(f"{path}: missing required field {req!r}")
        props = spec.get("properties") or {}
        if spec.get("additionalProperties") is False:
            for key in value:
                if key not in props:
                    problems.append(
                        f"{path}.{key}: field not permitted by additionalProperties:false"
                    )
        for key, child_spec in props.items():
            if key in value:
                _validate_node(value[key], child_spec, f"{path}.{key}", problems)

    if isinstance(value, list) and "items" in spec:
        item_spec = spec["items"]
        for idx, item in enumerate(value):
            _validate_node(item, item_spec, f"{path}[{idx}]", problems)


def validate(capsule: dict[str, Any]) -> list[str]:
    """Full recursive validation against the committed JSON Schema."""
    if not isinstance(capsule, dict):
        return ["capsule root must be a JSON object"]
    try:
        schema = json.loads(SCHEMA.read_text(encoding="utf-8"), object_pairs_hook=_unique_json_object)
    except (OSError, ValueError) as exc:
        return [f"could not read proof capsule schema: {exc}"]
    problems: list[str] = []
    _validate_node(capsule, schema, "$", problems)
    return problems


def verify_capsule(
    capsule: dict[str, Any],
    expected_sha: str,
    expected_binary: pathlib.Path | None = None,
    verify_logs: bool = False,
    repo_root: pathlib.Path = REPO,
    approved_ignored_stages: set[str] | None = None,
) -> list[str]:
    """Fail-closed cryptographic + completeness verification of a proof capsule."""
    problems = validate(capsule)
    if problems:
        return problems

    expected_sha_norm = expected_sha.strip().lower()
    if not HEX40_RE.fullmatch(expected_sha_norm):
        return [f"expected_sha {expected_sha!r} is not a 40-hex commit SHA"]

    actual_hash = str(capsule.get("capsuleHash", ""))
    recomputed_hash = compute_capsule_hash(capsule)
    if not hmac.compare_digest(actual_hash, recomputed_hash):
        problems.append(
            f"capsuleHash mismatch: recorded {actual_hash}, recomputed {recomputed_hash}"
        )

    completeness = capsule["completeness"]
    if completeness.get("populated") is not True:
        problems.append("completeness.populated is not true (unpopulated skeleton refused)")
    if completeness.get("unestablished"):
        problems.append(
            f"completeness.unestablished is non-empty ({len(completeness['unestablished'])} item(s))"
        )

    source = capsule["source"]
    if source.get("dirty") is not False:
        problems.append("source.dirty must be false")
    commit = str(source.get("commit", "")).lower()
    if commit == ZERO_SHA40:
        problems.append("source.commit cannot be the zero placeholder SHA")
    elif commit != expected_sha_norm:
        problems.append(
            f"source.commit {commit} does not match expected SHA {expected_sha_norm}"
        )

    if not capsule["effectiveDependencies"].get("lockfileHash"):
        problems.append("effectiveDependencies.lockfileHash must be non-null when populated")
    if not capsule["manifest"].get("manifestHash"):
        problems.append("manifest.manifestHash must be non-null when populated")

    test_inv = capsule["testInventory"]
    logical_tests = test_inv.get("logicalTests")
    shards = test_inv.get("shards") or []
    if not _is_strict_int(logical_tests) or logical_tests <= 0:
        problems.append(f"testInventory.logicalTests must be > 0 when populated, got {logical_tests!r}")
    if not shards:
        problems.append("testInventory.shards must be non-empty when populated")
    shard_map: dict[str, int] = {}
    for s_idx, shard in enumerate(shards):
        s_name = shard.get("name", "")
        s_tests = shard.get("tests")
        if not isinstance(s_name, str) or not s_name.strip():
            problems.append(f"testInventory.shards[{s_idx}].name must be non-empty")
        elif s_name in shard_map:
            problems.append(f"testInventory.shards[{s_name!r}] is duplicated")
        elif not _is_strict_int(s_tests) or s_tests <= 0:
            problems.append(f"testInventory.shards[{s_name!r}].tests must be > 0, got {s_tests!r}")
        else:
            shard_map[s_name] = s_tests
    if _is_strict_int(logical_tests) and shards and sum(shard_map.values()) != logical_tests:
        problems.append(
            f"testInventory.logicalTests ({logical_tests}) != sum(shards[].tests) ({sum(shard_map.values())})"
        )

    approved_ignored = approved_ignored_stages or set()
    results = capsule["results"]
    if not results:
        problems.append("results[] must be non-empty")
    seen_stages: set[str] = set()
    test_stage_counts: dict[str, int] = {}
    for idx, row in enumerate(results):
        raw_stage = row.get("stage", "")
        stage = raw_stage if isinstance(raw_stage, str) and raw_stage.strip() else f"#{idx}"
        if not isinstance(raw_stage, str) or not raw_stage.strip():
            problems.append(f"results[{idx}].stage must be a non-empty string")
        elif raw_stage in seen_stages:
            problems.append(f"results[{raw_stage}] is duplicated in results[]")
        else:
            seen_stages.add(raw_stage)
        if row.get("status") != "PASS":
            problems.append(f"results[{stage}].status is {row.get('status')!r}, want 'PASS'")
        exit_code = row.get("exitCode")
        if not _is_strict_int(exit_code) or exit_code != 0:
            problems.append(f"results[{stage}].exitCode is {exit_code!r}, want 0")
        if row.get("terminatorClass") != "product_verdict":
            problems.append(
                f"results[{stage}].terminatorClass is {row.get('terminatorClass')!r}, want 'product_verdict'"
            )
        if row.get("noVerdictCause") is not None:
            problems.append(
                f"results[{stage}].noVerdictCause must be null, got {row.get('noVerdictCause')!r}"
            )
        failed = row.get("failed")
        if failed is not None and (not _is_strict_int(failed) or failed != 0):
            problems.append(f"results[{stage}].failed is {failed!r}, want 0")
        ignored = row.get("ignored")
        if (
            ignored is not None
            and (not _is_strict_int(ignored) or ignored != 0)
            and stage not in approved_ignored
        ):
            problems.append(
                f"results[{stage}].ignored is {ignored!r} without approval"
            )
        announced = row.get("announced")
        executed = row.get("executed")
        if announced is not None or executed is not None:
            if not _is_strict_int(announced) or announced <= 0:
                problems.append(f"results[{stage}].announced must be > 0, got {announced!r}")
            elif not _is_strict_int(executed) or executed != announced:
                problems.append(
                    f"results[{stage}].executed ({executed!r}) != announced ({announced!r})"
                )
            elif isinstance(raw_stage, str) and raw_stage.strip():
                test_stage_counts[raw_stage] = announced
        log_sha = row.get("logSha256")
        log_path = row.get("logPath")
        if not log_sha:
            problems.append(f"results[{stage}].logSha256 must be non-null when populated")
        if log_path is not None:
            lp = (
                pathlib.Path(str(log_path))
                if pathlib.Path(str(log_path)).is_absolute()
                else (repo_root / str(log_path))
            )
            if lp.is_file():
                actual_log_sha = _sha256_file(lp)
                if not log_sha or not hmac.compare_digest(str(log_sha), actual_log_sha):
                    problems.append(
                        f"results[{stage}].logSha256 mismatch for {log_path}: recorded {log_sha!r}, actual {actual_log_sha}"
                    )
            elif verify_logs:
                problems.append(f"results[{stage}].logPath missing on disk: {log_path}")
        elif verify_logs:
            problems.append(f"results[{stage}].logPath must be non-null under --verify-logs")

    if shard_map != test_stage_counts:
        problems.append(
            f"testInventory.shards ({shard_map}) does not match executed test stages ({test_stage_counts})"
        )

    for ev_idx, ev in enumerate(capsule.get("evidenceHashes", [])):
        ev_rel = ev.get("path", "")
        if (
            not isinstance(ev_rel, str)
            or not ev_rel
            or ev_rel.startswith("/")
            or pathlib.Path(ev_rel).is_absolute()
            or ".." in pathlib.PurePosixPath(ev_rel).parts
            or "\\" in ev_rel
        ):
            problems.append(f"evidenceHashes[{ev_idx}].path {ev_rel!r} is invalid or uses traversal")

    binaries = capsule["binaries"]
    if not binaries:
        problems.append("binaries[] must be non-empty")
    for binary in binaries:
        if "probeSha256" in binary or "nearTieEventsSha256" in binary:
            for field in ("archiveSha256", "probeSha256", "nearTieEventsSha256"):
                if field not in binary:
                    problems.append(f"native probe binding missing {field}")
    if expected_binary is not None:
        if not expected_binary.is_file():
            problems.append(f"expected binary does not exist: {expected_binary}")
        else:
            want_sha = _sha256_file(expected_binary)
            if not any(
                hmac.compare_digest(str(b.get("sha256", "")), want_sha) for b in binaries
            ):
                problems.append(
                    f"expected binary {expected_binary} SHA-256 {want_sha} not present in capsule binaries[]"
                )

    return problems


def verify_release_artifact(
    capsule: dict[str, Any], archive: pathlib.Path, probe: pathlib.Path, expected_version: str
) -> list[str]:
    """Additional checks for the exact bytes addressed by a staging directory."""
    matching = [
        binary for binary in capsule["binaries"]
        if archive.name == f"ee-{binary['target']}.tar.xz"
    ]
    if len(matching) != 1:
        return ["staged archive must have exactly one matching target in the proof capsule"]
    binary = matching[0]
    if binary["version"] != expected_version:
        return ["staged binary version differs from the expected release version"]
    try:
        bindings = native_release_artifact_bindings(binary, archive, probe, capsule["source"]["commit"])
    except (OSError, EOFError, ValueError, tarfile.TarError) as exc:
        return [str(exc)]
    return [
        f"candidate capsule {field} does not bind the staged evidence"
        for field, digest in bindings.items()
        if binary.get(field) != digest
    ]


def verify_libtest_cases(
    lines: list[str], result: dict[str, Any], stage: str, *, selective: bool,
) -> None:
    """Reconcile one libtest run without crediting echoed or adjacent output."""
    from grade_test_log import complete_summary, strip_ansi

    # parse() uses one-based line numbers and tolerates old summaries without
    # selection counts. Release evidence must establish that nothing vanished.
    end = result["line"] - 1
    if not complete_summary(lines[end]):
        raise ValueError("libtest summary lacks explicit selection counts or includes benchmarks")
    names = []
    for raw in lines[result["announce_line"]:end]:
        case = re.fullmatch(r"test (\S+)(?: - should panic)? \.\.\. (.*)", strip_ansi(raw).strip())
        if case:
            if case[2] != "ok":
                raise ValueError("libtest contains a non-passing case despite the success summary")
            names.append(case[1])
    passed = set(names)
    if not passed or len(passed) != len(names) or len(passed) != result["passed"]:
        raise ValueError("distinct named executions do not match the libtest pass count")
    required_cases = set(REQUIRED_RUST_CASES.get(stage, ()))
    if stage in TRACKER_CASES:
        required_cases.add(TRACKER_CASES[stage])
    missing = required_cases - passed
    if missing:
        reason = " (check tracker access under GH #94)" if TRACKER_CASES.get(stage) in missing else ""
        raise ValueError(f"missing executed Rust cases {sorted(missing)}{reason}")
    # The MCP module filter and the helper exercised by its parent in a
    # private workspace are the only allowed reductions on either path.
    if selective:
        if not all(case.startswith("mcp::") for case in passed):
            raise ValueError("MCP receipt includes cases outside the declared module filter")
        selection_ok = result["filtered"] > 0
    else:
        selection_ok = result["filtered"] == int(stage == "e2e_graceful_degradation")
    if not selection_ok:
        raise ValueError("libtest filtered count differs from the selection policy")


def verify_retained_test_counts(
    capsule: dict[str, Any], repo_root: pathlib.Path,
) -> list[str]:
    from grade_test_log import RUNNING_TARGET, cargo_binary_matches, parse, strip_ansi

    problems = []
    unit_sources = {"lib": "src/lib.rs", "mcp-lib": "src/lib.rs", "bin-ee": "src/main.rs"}
    commit = capsule["source"]["commit"]
    for row in capsule["results"]:
        stage = row["stage"]
        if row.get("commit") != commit:
            problems.append(f"stage {stage} did not name the full candidate commit")
        target = row.get("target")
        if row.get("announced") is None and row.get("executed") is None:
            if (stage in unit_sources or stage in REQUIRED_RUST_CASES or stage in TRACKER_CASES
                    or (isinstance(target, str) and target.endswith(".rs"))):
                problems.append(f"stage {stage} lacks required test counts")
            continue
        log_path = repo_root / row["logPath"]
        try:
            lines = log_path.read_text(encoding="utf-8", errors="replace").splitlines()
        except OSError as exc:
            problems.append(f"stage {stage} log could not be read: {exc.strerror}")
            continue
        pairs, parse_errors, targets = parse(lines)
        if parse_errors or len(pairs) != 1 or len(targets) != 1:
            problems.append(f"stage {stage} needs one complete, attributable libtest result")
            continue
        running = [match for line in lines if (match := RUNNING_TARGET.match(strip_ansi(line)))]
        # Use the same explicit Cargo names as the pinned invocations. A
        # matching source label alone cannot identify the test executable.
        unit_source = unit_sources.get(stage)
        if (
            len(running) != 1 or running[0]["what"].replace("\\", "/") != target
            or (unit_source is not None and target != unit_source)
            or not cargo_binary_matches(targets[0], "ee" if unit_source else stage)
        ):
            problems.append(f"stage {stage} did not execute its declared test target")
        actual = pairs[0]
        try:
            verify_libtest_cases(lines, actual, stage, selective=stage == "mcp-lib")
        except ValueError as exc:
            problems.append(f"stage {stage}: {exc}")
        # A missing optional field never authorizes a reduction in coverage.
        reported_filter = row.get("filteredOut")
        if reported_filter is None:
            reported_filter = 0
        if (
            actual["verdict"] != "ok"
            or not all(_is_strict_int(row.get(key)) for key in ("announced", "executed"))
            or actual["passed"] != row.get("announced")
            or actual["passed"] != row.get("executed")
            or actual["announced"] != actual["passed"]
            or actual["failed"] != 0
            or actual["ignored"] != 0
            or not _is_strict_int(reported_filter)
            or reported_filter != actual["filtered"]
        ):
            problems.append(f"stage {stage} reported counts differ from its retained libtest result")
    return problems


# GH #94 / bd-pinned-bundle-drops-beads-9wg57. A worker that cannot see
# the candidate tracker cannot establish these results. Keep the upstream
# transfer policy intact. Local mirrors cannot provide these Rust verdicts.
TRACKER_CASES = {
    "integration_a_d": "bridge_staleness_gate::bridge_completion_validator_inspects_live_repository_read_only",
    "integration_e_f": "fleet_identifier_guard::no_private_fleet_identifiers_are_published",
    "integration_n_r": "readme_invariant_manifest_schema::readme_invariant_manifest_schema_is_pinned",
    "integration_s_z": "swarm_schema_lifecycle::swarm_schema_availability_matches_bead_state",
}
# Plan §4. The promoted-rule loop spans two targets and the eighth
# scenario requires real processes. A nonempty shard alone cannot prove it.
REQUIRED_RUST_CASES = {
    # Both src/lib.rs and src/main.rs produce ee-<hash> test executables.
    # Require behavior unique to the CLI as well as the Cargo source label.
    "bin-ee": (
        "tests::explicit_machine_output_flag_detection_stops_at_separator",
        "tests::env_output_injection_preserves_explicit_renderer_precedence",
    ),
    # The core shard must exercise both retrieval of the saved rule and
    # the persisted effect of feedback on the selected rule alone.
    "e2e_core_workflow": (
        "core_workflow_init_remember_search_context_why",
        "feedback_trace_recovers_the_saved_update_only_for_the_chosen_rule",
    ),
    "integration_north_star": (
        "north_star_context_e2e::north_star_1_release_context_includes_verification_rules",
        "north_star_context_e2e::north_star_2_async_migration_context_is_json_and_mentions_cx",
        "north_star_context_e2e::north_star_3_promoted_ci_rule_is_retrievable",
        "north_star_context_e2e::north_star_3b_pack_surfaces_promoted_rule",
        "north_star_context_e2e::north_star_4_onboarding_context_includes_conventions",
        "north_star_context_e2e::north_star_5_cleanup_context_warns_about_dangers",
        "north_star_context_e2e::north_star_6_degraded_mode_uses_lexical_fallback",
    ),
    "integration_e_f": ("e2e_north_star_distillation::north_star_procedural_distillation_full_chain_review_curate_apply",),
    "e2e_multi_agent_writers": ("eight_agents_persist_all_remember_writes_without_leaking_locks",),
    "e2e_graceful_degradation": ("multiprocess_write_after_source_snapshot_is_present_or_explicitly_stale",),
}


def required_rch_commands(
    policy: dict[str, Any], cargo_manifest: dict[str, Any],
) -> dict[str, tuple[list[str], str | None, bool]]:
    if (
        policy.get("schema") != "ee.release_rch_policy.v1"
        or policy.get("inventory") != "cargo_manifest"
        or set(policy) != {"schema", "inventory", "target_features"}
        or cargo_manifest.get("package", {}).get("autotests") is not False
    ):
        raise ValueError("RCH qualification requires a complete explicit Cargo test inventory")
    features = policy["target_features"]
    if (
        not isinstance(features, dict)
        or features.get("mcp_parity") != "mcp"
        or features.get("networkx_differential") != "differential-networkx"
    ):
        raise ValueError("RCH policy must enable MCP parity and differential graph execution")
    available = cargo_manifest.get("features", {})
    defaults = available.get("default", [])
    if not isinstance(defaults, list) or "graph" not in defaults:
        raise ValueError("differential graph execution requires the graph feature")
    # The release ships a single ee executable. A changed entry point or
    # another binary needs its own reviewed invocation and evidence.
    bins = cargo_manifest.get("bin")
    if not isinstance(bins, list) or len(bins) != 1:
        raise ValueError("RCH qualification requires the single declared ee binary")
    for entry, path in ((cargo_manifest.get("lib"), "src/lib.rs"), (bins[0], "src/main.rs")):
        if (not isinstance(entry, dict) or entry.get("name") != "ee" or entry.get("path") != path
                or entry.get("harness", True) is not True or entry.get("test", True) is not True
                or entry.get("required-features")):
            raise ValueError(f"RCH qualification requires the default ee test harness at {path}")
    test_cmd = ["cargo", "test", "--locked"]
    commands = {
        "all-targets-check": (["cargo", "check", "--locked", "--all-targets"], None, False),
        "clippy": (["cargo", "clippy", "--locked", "--all-targets", "--", "-D", "warnings"], None, False),
        "lib": ([*test_cmd, "--lib", "--", "--include-ignored"], "src/lib.rs", False),
        "bin-ee": ([*test_cmd, "--bin", "ee", "--", "--include-ignored"], "src/main.rs", False),
        "mcp-lib": ([*test_cmd, "--features", "mcp", "--lib", "mcp::", "--", "--include-ignored"], "src/lib.rs", True),
    }
    paths = set()
    tests = cargo_manifest.get("test")
    if not isinstance(tests, list) or not tests:
        raise ValueError("candidate manifest has no test targets")
    for test in tests:
        target, path = test.get("name"), test.get("path")
        if (
            not isinstance(target, str) or not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]*", target)
            or target in commands or not isinstance(path, str) or path in paths
            or not re.fullmatch(r"tests/(?:[A-Za-z0-9_-]+/)*[A-Za-z0-9_-]+\.rs", path)
            or test.get("harness", True) is not True
        ):
            raise ValueError(f"invalid or duplicate Cargo test target {target!r} at {path!r}")
        paths.add(path)
        flags = []
        enabled = set(defaults)
        if target in features:
            feature = features[target]
            if not isinstance(feature, str) or feature not in available:
                raise ValueError(f"unknown feature for {target}")
            flags = ["--features", feature]
            enabled.add(feature)
        if not set(test.get("required-features", [])).issubset(enabled):
            raise ValueError(f"RCH policy cannot execute all required features for {target}")
        command = [*test_cmd, *flags, "--test", target, "--", "--include-ignored"]
        # The parent launches this helper with a private workspace and
        # --ignored --exact. Running the helper on its own has no valid input.
        if target == "e2e_graceful_degradation":
            command += ["--skip", "multiprocess_snapshot_writer_helper"]
        commands[target] = (command, path, False)
    names = {test["name"] for test in tests}
    missing = (set(features) | set(TRACKER_CASES)) - names
    missing.update(REQUIRED_RUST_CASES.keys() - commands.keys())
    if missing:
        raise ValueError(f"required RCH targets absent from Cargo manifest: {sorted(missing)}")
    return commands


def verify_pinned_command(receipt: dict[str, Any], command: list[str], commit: str) -> None:
    """Match rch_verify.sh's command_string and committed-tree build stamps."""
    env = receipt.get("remote_env")
    if (receipt.get("command") != command or receipt.get("command_kind") != f"cargo_{command[1]}"
            or not isinstance(env, list)
            or any(not isinstance(item, str) or "=" not in item for item in env)):
        raise ValueError("RCH command differs from committed qualification policy")
    # A negative provenance control can deliberately override these stamps.
    # Neither a duplicate override nor a build for another tree qualifies.
    for name, expected in (("EE_VERIFICATION_SOURCE_COMMIT", commit), ("VERGEN_GIT_SHA", commit),
                           ("VERGEN_GIT_DIRTY", "false")):
        if [v for v in env if v.startswith(name + "=")] != [f"{name}={expected}"]:
            raise ValueError(f"RCH build stamp differs from candidate: {name}")
    text = " ".join([*env, *command])
    if receipt.get("command_text") != text or receipt.get("command_hash") != _sha256_bytes(text.encode()):
        raise ValueError("RCH command text or digest differs from recorded invocation")


def verify_rch_stage(
    row: dict[str, Any], command: list[str], test_target: str | None, selective: bool,
    source: dict[str, str], repo_root: pathlib.Path,
) -> None:
    from grade_test_log import RUNNING_TARGET, cargo_binary_matches, parse, strip_ansi

    def checked_bytes(path: str, digest: str) -> bytes:
        content = (repo_root / path).read_bytes()
        if _sha256_bytes(content) != digest:
            raise ValueError("retained evidence SHA-256 mismatch")
        return content

    receipt = json.loads(
        checked_bytes(row["receiptPath"], row["receiptSha256"]),
        parse_constant=_reject_json_constant, object_pairs_hook=_unique_json_object,
    )
    if row.get("commit") != source["commit"] or receipt.get("resolved_commit") != source["commit"]:
        raise ValueError("RCH receipt was not bound to the candidate commit")
    if receipt.get("git_tree") != source["tree"] or receipt.get("verification_attribution") != "pinned_franken_stack":
        raise ValueError("RCH receipt did not use the candidate's pinned source tree")
    verify_pinned_command(receipt, command, source["commit"])
    # error_codes is a regex scan of the output tail, including printed
    # examples and earlier attempts. The terminal wrapper status is decisive.
    if (
        receipt.get("schema") != "ee.rch.verify.v1"
        or receipt.get("status") != "remote_pass"
        or receipt.get("source_materialization") != "git_archive_with_pinned_franken_stack"
        or receipt.get("success") is not True
        or not _is_strict_int(receipt.get("exit_code"))
        or receipt["exit_code"] != 0
        or receipt.get("verdict") != "passed"
        or receipt.get("timed_out") is not False
        or receipt.get("remote_required") is not True
        or receipt.get("remote_source_materialized") is not True
        or receipt.get("would_offload") is not True
        or not isinstance(receipt.get("worker_id"), str) or not receipt["worker_id"].strip()
    ):
        raise ValueError("RCH receipt lacks a completed remote pass")
    stack = receipt["franken_stack"]
    if (
        stack.get("status") != "pinned"
        or stack.get("remote_source_verified") is not True
        or stack.get("cargo_lock_unchanged") is not True
        or stack.get("cargo_lock_hash") != f"sha256:{source['cargo_lock']}"
        or stack.get("lock_hash") != f"sha256:{source['franken_lock']}"
    ):
        raise ValueError("RCH receipt did not verify the candidate lockfiles")
    # The wrapper totals both attempts. Verify both pairs, but credit only
    # the final one so a prior pass cannot supply a missing retry result.
    attempts: dict[str, dict[str, bytes]] = {"primary": {}}
    for artifact in receipt["artifacts"]:
        attempt = artifact["attempt"]
        kind = artifact["kind"]
        if attempt not in ("primary", "retry") or kind not in ("stdout", "stderr"):
            raise ValueError("RCH receipt contains ambiguous terminal output")
        pair = attempts.setdefault(attempt, {})
        if kind in pair:
            raise ValueError("RCH receipt contains ambiguous terminal output")
        output = checked_bytes(artifact["path"], artifact["sha256"])
        if not _is_strict_int(artifact["bytes"]) or len(output) != artifact["bytes"]:
            raise ValueError("RCH terminal output size differs from its receipt")
        pair[kind] = output
    outputs = attempts.get("retry", attempts["primary"])
    if any(pair.keys() != {"stdout", "stderr"} for pair in attempts.values()) or not any(outputs.values()):
        raise ValueError("RCH receipt did not retain both terminal streams")
    for kind in ("stdout", "stderr"):
        total = receipt.get(f"{kind}_bytes")
        if not _is_strict_int(total) or total != sum(len(pair[kind]) for pair in attempts.values()):
            raise ValueError("RCH stream total differs from retained attempts")

    if test_target is None:
        if row.get("announced") is not None or row.get("executed") is not None:
            raise ValueError("non-test RCH stage declared test counts")
        return

    lines = b"\n".join((outputs["stderr"], outputs["stdout"])).decode("utf-8", "replace").splitlines()
    pairs, problems, targets = parse(lines)
    running = [match["what"].replace("\\", "/") for line in lines if (match := RUNNING_TARGET.match(strip_ansi(line)))]
    if (problems or len(pairs) != 1 or len(targets) != 1 or running != [test_target]
            or row.get("target") != test_target):
        raise ValueError("RCH receipt lacks one complete result for the required libtest target")
    # A correct source label can accompany the wrong executable. Use the
    # pinned invocation, not the receipt's self-reported stage name.
    binary = command[command.index("--test") + 1] if "--test" in command else "ee"
    if not cargo_binary_matches(targets[0], binary):
        raise ValueError(f"RCH test executable does not match {binary}")
    stage = row["stage"]
    actual = pairs[0]
    verify_libtest_cases(lines, actual, stage, selective=selective)
    if (
        actual["announced"] <= 0
        or actual["verdict"] != "ok"
        or actual["failed"] != 0
        or actual["ignored"] != 0
        or not all(_is_strict_int(row.get(field)) for field in ("announced", "executed", "filteredOut"))
        or actual["passed"] != actual["announced"]
        or actual["passed"] != row.get("executed")
        or actual["announced"] != row.get("announced")
        or actual["filtered"] != row.get("filteredOut")
    ):
        raise ValueError("RCH test coverage differs from the declared counts or selection policy")


def verify_release_rch_policy(capsule: dict[str, Any], repo_root: pathlib.Path) -> list[str]:
    try:
        import tomllib
    except ModuleNotFoundError:
        return ["RCH policy verification requires Python 3.11 or later"]

    commit = capsule["source"]["commit"]
    try:
        tree = subprocess.run(
            ["git", "rev-parse", "--verify", f"{commit}^{{tree}}"],
            cwd=repo_root, capture_output=True, text=True, check=True, timeout=10,
        ).stdout.strip()
        source = {
            "commit": commit, "tree": tree,
            "cargo_lock": _sha256_bytes(_committed_blob(repo_root, commit, "Cargo.lock")),
            "franken_lock": _sha256_bytes(_committed_blob(repo_root, commit, "franken-stack.lock")),
        }
        policy = tomllib.loads(_committed_blob(repo_root, commit, "scripts/verify-budget.toml").decode())
        cargo_manifest = tomllib.loads(_committed_blob(repo_root, commit, "Cargo.toml").decode())
        required = required_rch_commands(policy.get("release_rch", {}), cargo_manifest)
    except (AttributeError, OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        return [f"could not load release RCH policy: {exc}"]

    results = {row["stage"]: row for row in capsule["results"]}
    if len(results) != len(capsule["results"]):
        return ["duplicate candidate stage in RCH evidence"]
    problems = [
        f"undeclared RCH test stage {name}"
        for name, row in results.items()
        if name not in required and row.get("announced") is not None
    ]
    for stage, (command, target, selective) in required.items():
        if stage not in results:
            reason = f" including {TRACKER_CASES[stage]} (GH #94)" if stage in TRACKER_CASES else ""
            problems.append(f"RCH qualification requires missing stage {stage}{reason}")
            continue
        try:
            verify_rch_stage(results[stage], command, target, selective, source, repo_root)
        except (AttributeError, OSError, KeyError, TypeError, ValueError) as exc:
            problems.append(f"RCH stage {stage} refused: {exc}")
    return problems


def verify_dsr_artifacts(
    capsule: dict[str, Any], manifest: dict[str, Any], policy: dict[str, Any],
    staging_dir: pathlib.Path, version: str,
) -> list[str]:
    if policy.get("schema") != "ee.release_artifact_policy.v1":
        return ["candidate does not declare the required release target policy"]
    native = policy.get("native")
    compile_only = policy.get("compile_only")
    # v1 describes five POSIX probes and one MSVC archive. The committed
    # policy selects the targets. A missing receipt can never change a role.
    if (
        not isinstance(native, list) or len(native) != 5
        or not all(isinstance(t, str) and re.fullmatch(r"[a-z0-9_]+(?:-[a-z0-9_]+)+", t) for t in native)
        or not isinstance(compile_only, dict) or set(compile_only) != {"x86_64-pc-windows-msvc"}
        or not all(isinstance(reason, str) and reason.strip() for reason in compile_only.values())
    ):
        return ["candidate has an incomplete or unsupported release target policy"]
    all_targets = set(native) | set(compile_only)
    if len(all_targets) != len(native) + len(compile_only):
        return ["candidate release target policy has a duplicate target"]
    if (
        manifest.get("schema_version") != "1.0.0"
        or manifest.get("tool") != "ee"
        or manifest.get("version") != f"v{version}"
        or manifest.get("source", {}).get("git_sha") != capsule["source"]["commit"]
        or manifest.get("status") != "success"
        or manifest.get("publishable") is not True
        or manifest.get("build_purpose") != "release"
        or capsule["runIdentifiers"].get("hostedCi") is not None
    ):
        return ["DSR manifest did not report a completed release build for the candidate source and version"]

    expected_archives = {f"ee-{target}.tar.xz": target for target in all_targets}
    archive_suffixes = (".tar.xz", ".tar.gz", ".zip")
    staged = {
        path.name for path in staging_dir.glob("ee-*")
        if path.name.endswith(archive_suffixes)
    }
    if staged != expected_archives.keys():
        missing = sorted(expected_archives.keys() - staged)
        unexpected = sorted(staged - expected_archives.keys())
        return [f"staged archive coverage differs from candidate policy (missing={missing}, extra={unexpected})"]
    binaries = {binary["target"]: binary for binary in capsule["binaries"]}
    if set(binaries) != all_targets or len(binaries) != len(capsule["binaries"]):
        return ["capsule must bind exactly one binary for every committed release target"]

    for target in compile_only:
        if {"probeSha256", "nearTieEventsSha256"} & binaries[target].keys():
            return [f"compile-only target {target} cannot claim native evidence"]
    expected_receipts = {
        f"release-probe-{target}{suffix}" for target in native for suffix in (".json", ".near-tie")
    }
    for path in staging_dir.glob("release-probe-*"):
        if path.name.endswith((".json", ".near-tie")) and path.name not in expected_receipts:
            return [f"unexpected native evidence in staging: {path.name}"]

    manifest_by_name = {}
    for record in manifest["artifacts"]:
        name = record["name"]
        if name.endswith(archive_suffixes) and name not in expected_archives:
            return [f"DSR manifest has an unexpected archive: {name}"]
        if name in expected_archives:
            if name in manifest_by_name:
                return [f"DSR manifest has duplicate records for {name}"]
            manifest_by_name[name] = record
    missing = expected_archives.keys() - manifest_by_name.keys()
    if missing:
        return [f"DSR manifest missing candidate archives: {sorted(missing)}"]

    problems = []
    for name, target in sorted(expected_archives.items()):
        archive = staging_dir / name
        record = manifest_by_name[name]
        binary = binaries[target]
        reported_target = record.get("target_triple")
        # Native receipts independently report the triple. The Windows
        # compile-only disposition needs that observation from DSR itself.
        target_matches = reported_target == target or (reported_target is None and target in native)
        if (
            archive.is_symlink()
            or not archive.is_file()
            or binary["version"] != version
            or not target_matches
            or record.get("archive_format") != "tar.xz"
            or not _is_strict_int(record.get("size_bytes"))
            or record["size_bytes"] != archive.stat().st_size
            or record.get("sha256") != binary.get("archiveSha256")
        ):
            problems.append(f"DSR manifest lacks exact candidate archive binding for {target}")
            continue
        if target in native:
            probe = staging_dir / f"release-probe-{target}.json"
            problems.extend(f"{target}: {problem}" for problem in verify_release_artifact(capsule, archive, probe, version))
            continue
        try:
            if _sha256_file(archive) != binary["archiveSha256"]:
                raise ValueError("compiled archive SHA-256 differs from DSR and capsule")
            if _archive_executable_sha256(archive, "ee.exe") != binary["sha256"]:
                raise ValueError("compiled executable SHA-256 differs from capsule")
        except (OSError, EOFError, ValueError, tarfile.TarError) as exc:
            problems.append(f"{target}: {exc}")
    return problems


def verify_dsr_staging(
    capsule: dict[str, Any], manifest_path: pathlib.Path, staging_dir: pathlib.Path,
    version: str, repo_root: pathlib.Path,
) -> list[str]:
    import tomllib

    try:
        commit = capsule["source"]["commit"]
        budget = tomllib.loads(_committed_blob(repo_root, commit, "scripts/verify-budget.toml").decode())
        if not manifest_path.is_file():
            return ["DSR build manifest must be a regular file"]
        raw = manifest_path.read_bytes()
        if _sha256_bytes(raw) != capsule["runIdentifiers"].get("dsrManifestSha256"):
            return ["DSR build manifest bytes differ from the candidate capsule"]
        manifest = json.loads(raw, parse_constant=_reject_json_constant, object_pairs_hook=_unique_json_object)
        return verify_dsr_artifacts(capsule, manifest, budget.get("release_artifacts", {}), staging_dir, version)
    except (AttributeError, OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as exc:
        return [f"could not verify DSR staging: {exc}"]


def verify_auxiliary_stages(capsule: dict[str, Any], repo_root: pathlib.Path) -> list[str]:
    import tomllib

    commit = capsule["source"]["commit"]
    rows = {row["stage"]: row for row in capsule["results"]}
    for stage in ("static", "real-corpus"):
        if stage not in rows:
            return [f"DSR staging requires the {stage} verification stage"]
    try:
        budget = tomllib.loads(_committed_blob(repo_root, commit, "scripts/verify-budget.toml").decode())
        policy = budget.get("release_aux", {})
        if policy.get("schema") != "ee.release_aux_policy.v1":
            return ["candidate is missing its auxiliary release qualification policy"]
        static_log = (repo_root / rows["static"]["logPath"]).read_text(encoding="utf-8")
        verify_static_receipt(static_log, commit, policy["static_stages"])

        corpus_file = repo_root / rows["real-corpus"]["logPath"]
        corpus = json.loads(
            corpus_file.read_bytes(), parse_constant=_reject_json_constant,
            object_pairs_hook=_unique_json_object,
        )
        verify_corpus_receipt(corpus, capsule, policy, repo_root)
    except (AttributeError, OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError) as exc:
        return [f"auxiliary release qualification refused: {exc}"]
    return []


def verify_static_receipt(log: str, commit: str, required: list[str]) -> None:
    prefix = "EE_STATIC_QUALIFICATION="
    receipts = [line[len(prefix):] for line in log.splitlines() if line.startswith(prefix)]
    if len(receipts) != 1 or not required or len(required) != len(set(required)):
        raise ValueError("expected one completed static receipt and distinct required checks")
    receipt = json.loads(receipts[0], parse_constant=_reject_json_constant, object_pairs_hook=_unique_json_object)
    if receipt.get("schema") != "ee.static_qualification.v1" or receipt.get("commit") != commit:
        raise ValueError("static receipt did not identify the candidate commit")
    rows = receipt["stages"]
    incomplete = ("FAIL ", "TRACKED_RED ", "INFRA_ERROR ", "TIMEOUT ", "CANCELLED ", "ENV_UNRUNNABLE ", "SKIP ")
    if any(row.startswith(incomplete) for row in rows):
        raise ValueError("static receipt includes an unsuccessful stage")
    passed = [row for row in rows if row.startswith("PASS ")]
    if not _is_strict_int(receipt.get("passed")) or len(passed) != receipt["passed"]:
        raise ValueError("static receipt pass total differs from its stage rows")
    for stage in required:
        if sum(row.startswith(f"PASS {stage} (") for row in passed) != 1:
            raise ValueError(f"static receipt lacks one completed pass for {stage}")


def verify_real_cass_import(
    report: dict[str, Any], policy: dict[str, Any], repo_root: pathlib.Path,
) -> None:
    """Bind the measured indexer, its private corpus and the import populations."""
    if report.get("cass_mode") != "real" or not isinstance(report.get("real_index"), dict):
        raise ValueError("release qualification requires real CASS indexing")
    index = report["real_index"]
    root = report.get("root")
    version = policy.get("corpus_cass_version")
    binary = repo_root / report["cass"]
    if (
        index.get("schema") != "ee.real_shape_cass.real_index.v1"
        or index.get("indexer") != "real"
        or not isinstance(version, str) or not version
        or index.get("pinned_cass_version") != version or index.get("cass_version") != version
        or index.get("version_drift") is not False
        or index.get("path_policy") != "basename_cass_no_symlink"
        or not isinstance(root, str) or not root or index.get("data_dir") != root
        or index.get("corpus") != str(pathlib.Path(root) / "corpus")
        or binary.name != "cass" or binary.is_symlink() or not binary.is_file()
        or index.get("binary_sha256") != _sha256_file(binary)
    ):
        raise ValueError("real CASS executable, version or index identity differs from the probe")
    imported = report["import"]
    admission = imported["admission"]
    if (
        not all(_is_strict_int(n) and n > 0 for n in (
            index.get("sessions"), index.get("conversations"), index.get("messages"),
            index.get("hits"), imported.get("sessions"), imported.get("spans"),
            admission.get("admitted"), admission.get("quarantined"),
        ))
        or not (index["sessions"] == index["conversations"] == imported["sessions"])
        or imported["sessions"] > imported["spans"]
        or imported["spans"] != report["corpus"]["total_records"]
        or admission["admitted"] + admission["quarantined"] != imported["spans"]
    ):
        raise ValueError("real CASS index, imported sessions, spans and admission totals disagree")


def verify_retention_samples(samples: list[dict[str, Any]], observed: dict[str, Any]) -> None:
    """A small retained set is meaningless if publishing stopped."""
    from real_shape_corpus.probe import retention_inventory_ok

    if not isinstance(samples, list) or len(samples) != 200:
        raise ValueError("retention requires 200 consecutive writes")
    previous = -1
    peak = 0
    for number, item in enumerate(samples, 1):
        if not isinstance(item, dict):
            raise ValueError(f"missing publication at write {number}")
        generation, retained, elapsed = item.get("generation"), item.get("retained"), item.get("seconds")
        if (
            not _is_strict_int(item.get("write")) or item["write"] != number
            or not _is_strict_int(generation) or not previous < generation < 2 ** 64
            or not _is_strict_int(retained) or not 0 <= retained <= 2
            or not retention_inventory_ok(samples, number - 1)
            or type(elapsed) not in (float, int) or not 0 < elapsed < math.inf
        ):
            raise ValueError(f"invalid publication or retention at write {number}")
        previous = generation
        peak = max(peak, retained)
    if (not isinstance(observed, dict) or not all(_is_strict_int(v) for v in observed.values())
            or observed != {"writes": len(samples), "peak": peak}):
        raise ValueError("retention summary differs from published generations")


def verify_hook_and_recovery(observations: dict[str, Any], imported: dict[str, Any]) -> None:
    """Check the additional release observations independently of pass flags."""
    hooks = observations.get("real_corpus_hook_budget")
    if hooks is not None:
        if (not isinstance(hooks, dict) or not _is_strict_int(hooks.get("spans"))
                or not 5000 <= hooks["spans"] < 5100 or hooks["spans"] != imported["spans"]):
            raise ValueError("hook timings require the 5k-span workload")
        for surface in ("session_start_orient", "pre_edit_recall"):
            for state, limit in (("cold_seconds", 1), ("warm_seconds", 0.3)):
                elapsed = hooks[surface][state]
                if type(elapsed) not in (int, float) or not 0 < elapsed <= limit:
                    raise ValueError(f"missing or over-budget hook timing for {surface} {state}")
                delivery = hooks[surface].get(state.removesuffix("_seconds"))
                if not isinstance(delivery, dict) or delivery.get("delivered") is not True:
                    raise ValueError(f"missing hook lesson for {surface} {state}")
    recovery = observations.get("real_corpus_recovered_state")
    if recovery is not None:
        if not isinstance(recovery, dict) or recovery.get("authenticated") is not True:
            raise ValueError("recovery lacks authenticated restore evidence")
        before, restored = recovery["before"], recovery["restored"]
        for field in ("admitted", "quarantined"):
            if any(not _is_strict_int(phase.get(field)) or phase[field] != imported["admission"][field]
                   for phase in (before, restored)):
                raise ValueError(f"recovery changed the {field} population")
        for job in ("ingest", "retrieve", "pack", "learn", "maintain"):
            digest = before[job]
            if (not isinstance(digest, str) or not HEX64_RE.fullmatch(digest)
                    or digest == "0" * 64 or restored[job] != digest):
                raise ValueError(f"missing or different recovered evidence for {job}")


def _recovery_reductions(recovery: dict[str, Any], mode: str) -> dict[str, int]:
    """Recompute transitions from both inventories. Redaction can only move spans to denied."""
    inventory = recovery[mode]["inventory"]
    revisions = recovery[mode]["export"]["changed_revisions"]
    if not _is_strict_int(revisions):
        raise ValueError("invalid recovery revision count")
    changes = {}
    for surface in ("Search", "Pack"):
        before, after = inventory["source" + surface], inventory["exported" + surface]
        for counts in (before, after):
            if (set(counts) != {"admitted", "quarantined", "denied"}
                    or any(not _is_strict_int(n) or n < 0 for n in counts.values())
                    or sum(counts.values()) != recovery["source_spans_checked"]):
                raise ValueError("inconsistent recovery admission population")
        if before != recovery["none"]["inventory"]["source" + surface]:
            raise ValueError("recovery modes disagree about source admission")
        for decision in ("admitted", "quarantined"):
            delta = before[decision] - after[decision]
            if delta < 0:
                raise ValueError("backup promoted evidence")
            if delta:
                changes[f"{surface.lower()}.{decision}.denied"] = delta
        if not after["denied"] - before["denied"] <= revisions <= after["denied"]:
            raise ValueError("recovery revisions disagree with denied evidence")
    return changes


def verify_recovery_commands(recovery: dict[str, Any], query_ids: list[str]) -> dict[str, str]:
    """Require one successful observation per store and operation, including both pack attempts."""
    from real_shape_corpus.probe import recovery_pack_clock

    if (recovery.get("operating_profile") != "workstation"
            or not _is_strict_int(recovery.get("candidate_pool")) or recovery["candidate_pool"] != 96
            or not _is_strict_int(recovery.get("pack_tokens")) or recovery["pack_tokens"] != 1600):
        raise ValueError("recovery did not use the fixed workload")
    pack_limits = dict(candidate_pool=96, pack_tokens=1600)
    clock = recovery_pack_clock(recovery.get("as_of"))
    search_profile = dict(operating_profile="workstation", profile_source="workspace_config")
    expected = {}
    for mode in ("none", "minimal"):
        arm = recovery[mode]
        export = arm["export"]
        reductions = _recovery_reductions(recovery, mode)
        reduced = bool(reductions)
        if (any(not _is_strict_int(export.get(k)) or export[k] != 0
                for k in ("added", "missing", "unexpected_revisions", "unexplained_transitions"))
                or _judgment_digest(export["transitions"]) != _judgment_digest(reductions)
                or (mode == "none" and (reduced or export["changed_revisions"]))
                or arm["verify_issues"] != (["backup_evidence_admission_reduced"] if reduced else [])):
            raise ValueError("inconsistent recovery export or admission reduction")
        restored = arm["restore"]
        if (_judgment_digest(restored) != _judgment_digest(dict(
                missing=0, added=0, changed_revisions=0, transitions={},
                unexpected_revisions=0, unexplained_transitions=0))):
            raise ValueError("restored inventory differs from its export")
        expected[f"{mode}.create"] = expected[f"{mode}.inventory"] = "completed"
        expected[f"{mode}.verify"] = "degraded" if reduced else "verified"
        expected[f"{mode}.restore"] = "degraded" if reduced else "completed"
    for store in ("source", "none", "minimal"):
        for surface in ("pack", "search"):
            count = recovery["checked_evidence"][store][surface]
            if not _is_strict_int(count) or count <= 0:
                raise ValueError("missing positive recovery evidence control")
        expected[f"{store}.rebuild"] = "success"
        for query in query_ids:
            expected[f"{store}.search.{query}"] = ("success", "no_results")
            for attempt in (1, 2):
                # Successful pack responses have no data.status.
                expected[f"{store}.pack.{query}.{attempt}"] = None
    commands = recovery.get("commands")
    if not isinstance(commands, list) or len(commands) != len(expected):
        raise ValueError("incomplete recovery command coverage")
    search_status = {}
    for command in commands:
        phase, seconds = command["phase"], command["seconds"]
        if not isinstance(phase, str) or phase not in expected:
            raise ValueError("unexpected or repeated recovery command")
        operation = phase.partition(".")[2].partition(".")[0]
        status = expected.pop(phase)
        allowed = status if operation == "search" else (status,)
        if (command["status"] not in allowed
                or not _is_strict_int(command["exit"]) or command["exit"] != 0 or "error_code" in command
                or type(seconds) not in (float, int) or not 0 <= seconds < math.inf):
            raise ValueError("inconsistent recovery command outcome")
        if operation == "search":
            search_status[phase] = command["status"]
        if operation in ("pack", "search"):
            required = pack_limits if operation == "pack" else search_profile
            actual = {key: command.get(key) for key in required}
            if _judgment_digest(actual) != _judgment_digest(required):
                raise ValueError("recovery command used a different profile or budget")
        if operation == "pack" and (not _is_strict_int(command.get("recency_minute"))
                                    or any(command.get(k) != v for k, v in clock.items())):
            raise ValueError("recovery pack clock disagrees with the fixed time")
    return search_status


def verify_recovery_comparisons(recovery: dict[str, Any], query_ids: list[str], spans: int) -> None:
    """A diagnostic comparison can contradict, but never replace, authenticated recovery."""
    if not isinstance(recovery, dict) or "repeat_mismatch" in recovery or any(
        not _is_strict_int(recovery.get(key)) or recovery[key] != 0
        for key in ("divergent", "search_divergent")
    ):
        raise ValueError("recovery comparison is incomplete or diverged")
    if not _is_strict_int(recovery.get("source_spans_checked")) or recovery["source_spans_checked"] != spans:
        raise ValueError("recovery did not check the complete inspected source")
    search_status = verify_recovery_commands(recovery, query_ids)
    required = {(query, mode) for query in query_ids for mode in ("none", "minimal")}
    rows = recovery.get("comparisons")
    if not isinstance(rows, list) or len(rows) != len(required):
        raise ValueError("recovery lacks both comparisons for every query")
    components = {"ranked", "citations", "versions", "scores", "omissions", "candidates"}
    no_losses = _judgment_digest({
        group: dict(items=0, versioned=0) for group in ("withheld", "still_admitted", "non_evidence")
    })
    sources = {}
    # Each query runs twice for packs and once for search. Both modes
    # share the same source observations, so count that store only once.
    totals = dict(pack=0, search=0)
    for row in rows:
        key = row.get("query_id"), row.get("mode")
        if key not in required:
            raise ValueError("unexpected or duplicate recovery query and mode")
        required.remove(key)
        source = row["source_digests"]
        search = row["search"]
        for store, field in (("source", "source"), (key[1], "restored")):
            count = search[field + "_count"]
            if (search_status[f"{store}.search.{key[0]}"] != ("success" if count else "no_results")
                    or (count == 0) != (search[field + "_digest"] == _judgment_digest([[], {}]))):
                raise ValueError("recovery search status disagrees with results")
        # Rank agreement alone cannot establish that the same concepts or
        # versions survived. In particular, one lost and one gained concept
        # leave the total unchanged.
        concepts = row.get("required_concepts")
        if not isinstance(concepts, dict):
            raise ValueError("missing recovery concept comparison")
        needed, supported = concepts.get("required"), concepts.get("source")
        if (not _is_strict_int(needed) or needed <= 0
                or not _is_strict_int(supported) or not 0 <= supported <= needed
                or _judgment_digest(concepts) != _judgment_digest(dict(
                    required=needed, source=supported, restored=supported, lost=0, gained=0,
                    lost_with_admitted_source_hit=0, lost_only_withheld_source_hits=0,
                    concept_version_pairs_lost=0, concept_version_pairs_gained=0))
                or _judgment_digest(row.get("missing_by_eligibility")) != no_losses
                or any(not _is_strict_int(row.get(field)) or row[field] != 0
                       for field in ("distinct_versions_lost", "distinct_versions_gained"))):
            raise ValueError("recovery lost or changed concept, version or eligibility evidence")
        # Both restores use the same source query. Matching each restore to
        # a different baseline cannot establish repeatability.
        baseline = (source, row["source_count"], row["source_evidence"], needed, supported,
                    search["source_digest"], search["source_count"], search["source_evidence"])
        if sources.setdefault(key[0], baseline) != baseline:
            raise ValueError("recovery modes disagree about the source query")
        if (row.get("different") != [] or row.get("first_observed_difference", "missing") is not None
                or row.get("admitted_omission_ranks") != []
                or row.get("version_multiset_changed") is not False
                or _judgment_digest(search.get("changed_scores")) != _judgment_digest(
                    dict(lexicalScore=0, fastScore=0, relevanceScore=0, score=0))
                or not _is_strict_int(search.get("shared")) or search["shared"] != search["source_count"]
                or not isinstance(source, dict) or set(source) != components
                or row["restored_digests"] != source
                or search["source_digest"] != search["restored_digest"]
                or any(not isinstance(d, str) or not HEX64_RE.fullmatch(d) or d == "0" * 64
                       for d in (*source.values(), search["source_digest"]))):
            raise ValueError("recovery summary disagrees with retained pack or search digests")
        for surface, comparison in (("pack", row), ("search", search)):
            if (any(not _is_strict_int(comparison.get(k)) or comparison[k] < 0
                    for k in ("source_count", "restored_count", "missing", "added",
                              "source_evidence", "restored_evidence"))
                    or comparison["source_count"] != comparison["restored_count"]
                    or comparison["source_evidence"] != comparison["restored_evidence"]
                    or comparison["source_evidence"] > comparison["source_count"]
                    or comparison["missing"] or comparison["added"]
                    or comparison.get("first_rank_delta", "missing") is not None):
                raise ValueError("recovery summary disagrees with result counts or order")
            # Only evidence spans contribute support. A single span can
            # support several concepts, but an empty set cannot support any.
            if surface == "pack" and supported and not comparison["source_evidence"]:
                raise ValueError("recovery reports concept support without selected evidence")
            if key[1] == "none":
                totals[surface] += comparison["source_evidence"] * (2 if surface == "pack" else 1)
    if any(recovery["checked_evidence"][store] != totals for store in ("source", "none", "minimal")):
        raise ValueError("recovery evidence totals disagree with observed results")


def _judgment_digest(value: Any) -> str:
    # Compare canonical JSON, including the distinction between true and 1.
    return _sha256_bytes(json.dumps(value, sort_keys=True, separators=(",", ":"),
                                    allow_nan=False).encode())


def _corpus_witnesses(report: dict[str, Any]) -> tuple[dict, list, dict, dict]:
    """Rejoin the private snapshots without trusting the probe's label sets."""
    from real_shape_corpus import probe

    root = pathlib.Path(report["root"])
    supply = report["grading"]["supply"]

    def read(path: pathlib.Path) -> dict:
        if path.is_symlink() or not path.is_file() or not path.resolve().is_relative_to(root.resolve()):
            raise ValueError("missing or indirect corpus witness")
        return probe.strict_json(path.read_bytes())

    def rows(name: str, table: str, count: int) -> list:
        # Hash the bytes actually parsed, even if the file changes during replay.
        try:
            envelope, digest = probe.read_observations(root / (name + ".json"))
            if digest != supply[name + "_sha256"]:
                raise ValueError(f"changed {table} witness")
            return probe.inspection_rows(envelope, table, count, root / "ws")
        except probe.Harness as exc:
            raise ValueError(f"invalid {table} witness") from exc

    corpus = root / "corpus"
    manifest = read(corpus / "manifest.json")
    judgments = read(corpus / "judgments.json")["retrieval"]
    roster = _judgment_digest(judgments)
    if (roster != "6f36e084194a54bab0c980f4ea67871b0c736adddf16d16c33f71efa6aade190"
            or roster != supply["judgments_sha256"] or manifest["schema"] != CORPUS_MANIFEST_SCHEMA
            or manifest["seed"] != report["corpus"]["seed"]
            or manifest["workspace"] != str(root / "ws")):
        raise ValueError("corpus roster, seed or workspace changed")
    files = [p for p in corpus.rglob("*") if p.is_file()]
    digest = hashlib.blake2b(digest_size=32)
    for path in sorted(files, key=lambda p: (str(p.parent), p.name)):
        if path.is_symlink() or not path.resolve().is_relative_to(corpus.resolve()):
            raise ValueError("indirect fixture source")
        digest.update(str(path.relative_to(corpus)).encode())
        digest.update(path.read_bytes())
    if digest.hexdigest() != report["corpus"]["digest"]:
        raise ValueError("changed corpus or authored labels")

    expected = {entry["path"]: entry["message_count"] for entry in manifest["sessions"]}
    sessions = rows("sessions", "sessions", report["import"]["sessions"])
    sources = {s["id"]: str(pathlib.Path(s["source_path"]).relative_to(root)) for s in sessions}
    if (len(sources) != len(sessions) or len(set(sources.values())) != len(sessions)
            or len(expected) != len(manifest["sessions"]) or set(sources.values()) != expected.keys()
            or sources != report["grading"]["session_sources"]
            or len({s["workspace_id"] for s in sessions}) != 1
            or any(s["source_path"] != s["cass_session_id"] for s in sessions)):
        raise ValueError("session sources do not match the authored fixture")
    # CASS may project several transcript records into a single message.
    # Source line bounds come from the authored records, never message counts
    # reported by the connector.
    spans = report["import"]["spans"]
    if (spans != sum(expected.values()) or spans != supply["spans"]
            or supply["exit"] != 0 or not _is_strict_int(supply["exit"])):
        raise ValueError("evidence inventory does not cover the corpus")
    by_id, bindings, locations = {}, {}, set()
    for row in rows("evidence", "evidence_spans", spans):
        sid, eid = row["session_id"], row["id"]
        path, start, end = sources[sid], row["start_line"], row["end_line"]
        policy = probe.strict_json(row["metadata_json"])
        if (row["workspace_id"] != sessions[0]["workspace_id"] or eid in by_id
                or not re.fullmatch(r"ev_[0-7][0-9A-HJKMNP-TV-Z]{25}", eid)
                or not _is_strict_int(start) or not _is_strict_int(end)
                or not 1 <= start == end <= expected[path] or (path, start) in locations
                or row["producer_kind"] != "cass_import"
                or not re.fullmatch(r"blake3:[0-9a-f]{64}", row["content_hash"])
                or row["canonical_excerpt_hash"] != row["content_hash"]
                or any(not _is_strict_int(row[k]) or not 0 < row[k] < 2**32
                       for k in ("canonical_provenance_revision", "security_policy_epoch"))
                or any(row[k] not in ("admitted", "quarantined", "denied")
                       for k in ("search_eligibility", "pack_eligibility"))):
            raise ValueError("unverified source, coordinate or evidence binding")
        binding = dict(producerKind=row["producer_kind"], canonicalExcerptHash=row["content_hash"],
                       canonicalProvenanceRevision=row["canonical_provenance_revision"],
                       securityPolicyEpoch=row["security_policy_epoch"],
                       searchEligibility=row["search_eligibility"], packEligibility=row["pack_eligibility"])
        if (policy["schema"] != "ee.evidence.security_metadata.v1"
                or _judgment_digest(binding) != _judgment_digest({k: policy[k] for k in binding})):
            raise ValueError("evidence policy disagrees with stored decision")
        bindings[eid] = dict(binding, sessionId=sid, startLine=start, endLine=end, contentHash=row["content_hash"])
        if binding["packEligibility"] == "admitted":
            bindings[eid]["excerpt"] = row["excerpt"]
        locations.add((path, start))
        by_id[eid] = [path, start, end]
    if _judgment_digest(probe.inventory_metadata(bindings)) != supply["inventory_sha256"]:
        raise ValueError("evidence inventory digest mismatch")
    for stage in ("search", "pack"):
        population = collections.Counter(row[stage + "Eligibility"] for row in bindings.values())
        if _judgment_digest(population) != _judgment_digest(supply["admission"][stage]):
            raise ValueError("incorrect eligibility totals")
    return manifest, judgments, by_id, bindings


def verify_concept_coverage(report: dict[str, Any]) -> tuple[dict, dict]:
    """Derive admission and observed coverage independently of the probe."""
    manifest, judgments, by_id, bindings = _corpus_witnesses(report)
    totals = _grade_evidence(report["per_query"], manifest["label_instances"], judgments, by_id, bindings)
    if _judgment_digest(totals) != _judgment_digest(report["metrics"]["eligible_concepts"]):
        raise ValueError("aggregate concept counts disagree with retained evidence")
    return totals, bindings


def _grade_evidence(queries: list, instances: dict, judgments: list, by_id: dict, bindings: dict) -> dict:
    by_line = collections.defaultdict(set)
    for label, occurrences in instances.items():
        for instance in occurrences:
            by_line[(instance["path"], instance["line"])].add(label)
    allowed = {"search": {}, "pack": {}}
    sessions = {b.get("sessionId") for b in bindings.values() if b.get("sessionId")}
    for eid, (path, start, end) in by_id.items():
        for stage in allowed:
            if bindings[eid][stage + "Eligibility"] == "admitted":
                allowed[stage][eid] = set().union(*(by_line[path, line] for line in range(start, end + 1)))
    actual = {q["id"]: q for q in queries}
    if len(actual) != len(queries) or set(actual) != {q["id"] for q in judgments}:
        raise ValueError("incorrect concept query roster")
    totals = {}
    for stage in ("search", "pack", "citation"):
        admitted = allowed["search" if stage == "search" else "pack"]
        available = set().union(*admitted.values())
        counts = dict(eligible=0, excluded=0, missing=0, covered=0, repeat_slots=0, no_supply=0,
                      single=dict(tasks=0, complete=0), multi=dict(tasks=0, complete=0))
        for query in judgments:
            q = actual[query["id"]]
            required = set(query["relevant"])
            if (q["query"] != query["query"] or q["split"] != query["split"]
                    or q["relevant_labels"] != sorted(required)
                    or q["distractor_labels"] != sorted(set(query["distractors"]) | {
                        "distract_lunch", "distract_espresso"})):
                raise ValueError("query or judgments changed")
            if stage == "search":
                ids, locs, labels = q["search_top_ids"], q["search_top_locators"], q["search_top_labels"]
                if len(ids) > 5:
                    raise ValueError("search coverage exceeds five ranks")
            elif stage == "pack":
                ids = q["pack_evidence_ids"]
                locs = [i["locator"] for i in q["pack_items"]]
                labels = [i["labels"] for i in q["pack_items"]]
            else:
                ids, locs, labels = q["citation_ids"], q["citation_locators"], None
                if not isinstance(q["concepts"]["abstained"], bool):
                    raise ValueError("missing abstention decision")
            if (not isinstance(ids, list) or len(ids) != len(locs)
                    or (labels is not None and (len(ids) != len(labels) or len(set(ids)) != len(ids)))):
                raise ValueError("duplicate or incomplete concept evidence")
            reached, repeats = set(), 0
            for rank, eid in enumerate(ids):
                if stage == "search" and eid in sessions:
                    if locs[rank] is not None or labels[rank] != []:
                        raise ValueError("session summary claimed evidence")
                    continue
                if (eid not in admitted or _judgment_digest(locs[rank]) != _judgment_digest(by_id[eid])
                        or (labels is not None and labels[rank] != sorted(admitted[eid]))):
                    raise ValueError("unsupported label, evidence locator or admission")
                if stage == "citation" and q["concepts"]["abstained"]:
                    continue
                hits = required.intersection(admitted[eid])
                repeats += int(bool(hits) and not hits.difference(reached))
                reached |= hits
            eligible = required & available
            observed = dict(covered=sorted(reached), missing=sorted(eligible - reached),
                            excluded=sorted(required - available), eligible=sorted(eligible),
                            complete=not (eligible - reached) if eligible else None, repeat_slots=repeats)
            if _judgment_digest(observed) != _judgment_digest(q["concepts"][stage]):
                raise ValueError("per-task concept judgment disagrees with evidence")
            for key in ("covered", "missing", "eligible", "excluded"):
                counts[key] += len(observed[key])
            counts["repeat_slots"] += repeats
            if eligible:
                group = counts["single" if len(eligible) == 1 else "multi"]
                group["tasks"] += 1
                group["complete"] += int(not (eligible - reached))
            else:
                counts["no_supply"] += 1
        totals[stage] = counts
    return totals


def _verify_concept_floors(totals: dict, checks: list) -> None:
    for stage in ("search", "pack"):
        name = f"real_corpus_{stage}_concept_completeness"
        counts = totals[stage]
        single, multi = counts["single"], counts["multi"]
        observed = [row["observed"] for row in checks if row["check"] == name]
        if (not single["tasks"] or 2 * single["complete"] < single["tasks"]
                or not multi["complete"] or _judgment_digest(observed) != _judgment_digest([counts])):
            raise ValueError(f"insufficient or inconsistent {stage} concept coverage")


def _verify_search_scores(rows: list, queries: list, metrics: dict) -> None:
    """Score the verified source labels, keeping seeded copies out of original-only recall."""
    from real_shape_corpus import probe

    n = len(queries)
    if not n:
        raise ValueError("empty search roster")
    original_distractors = equivalent_distractors = hits = 0
    for row, query in zip(rows, queries, strict=True):
        relevant = set(query["relevant"])
        if not relevant:
            raise ValueError("missing positive judgment for search scoring")
        distractors = set(query["distractors"])
        ranks = row["search_top_10_labels"]
        rr, gain = probe.rank_quality_at_10(ranks, relevant)
        original = set().union(*row["search_top_original_labels"])
        equivalent = set().union(*ranks[:5])
        recall = len(original & relevant) / len(relevant)
        equivalent_recall = len(equivalent & relevant) / len(relevant)
        expected = dict(recall_at_5=recall, equivalent_recall_at_5=equivalent_recall,
                        reciprocal_rank_at_10=rr, ndcg_at_10=gain)
        if _judgment_digest({k: row[k] for k in expected}) != _judgment_digest(expected):
            raise ValueError(f"incorrect search scores for {query['id']}")
        hits += bool(equivalent & relevant)
        original_distractors += len(original & distractors)
        equivalent_distractors += len(equivalent & (distractors | {"distract_lunch", "distract_espresso"}))

    # Use the producer's sum over the verified scores in roster order.
    def mean(field):
        return sum(row[field] for row in rows) / n

    for name, expected in (
        ("recall_at_5", dict(mean=round(mean("recall_at_5"), 4), queries=n,
                             distractors_in_top5=original_distractors, label_scope="original_records_only")),
        ("equivalent_recall_at_5", dict(mean=round(mean("equivalent_recall_at_5"), 4), queries=n,
                                        distractors_in_top5=equivalent_distractors)),
        ("equivalent_hit_at_5", dict(value=round(hits / n, 4))),
        ("mrr_at_10", dict(mean=mean("reciprocal_rank_at_10"), queries=n, split="all")),
        ("ndcg_at_10", dict(mean=mean("ndcg_at_10"), queries=n, split="all")),
    ):
        if _judgment_digest({k: metrics[name][k] for k in expected}) != _judgment_digest(expected):
            raise ValueError(f"incorrect aggregate {name}")


def _verify_pack_times(latency: dict, times: list) -> None:
    if not times or any(type(t) not in (int, float) or not 0 < t < math.inf for t in times):
        raise ValueError("missing or invalid per-query pack latency")
    expected = dict(pack_p50_seconds=sorted(times)[len(times) // 2], pack_max_seconds=round(max(times), 3))
    if _judgment_digest({k: latency[k] for k in expected}) != _judgment_digest(expected):
        raise ValueError("pack latency differs from query timings")


def verify_measurements(report: dict, observations: dict, bindings: dict | None = None) -> None:
    """Replay private CLI observations. The summary is a claim, never the input to scoring."""
    from real_shape_corpus import probe

    def same(actual, expected, name):
        if _judgment_digest(actual) != _judgment_digest(expected):
            raise ValueError(f"{name} differs from retained measurements")

    try:
        root = pathlib.Path(report["root"])
        manifest, _ = probe.read_observations(root / "corpus" / "manifest.json")
        judgments = probe.generate.build_judgments(manifest["labels"])
        recorded, _ = probe.read_observations(root / "corpus" / "judgments.json")
        same(recorded, judgments, "authored judgments")
        queries = judgments["retrieval"]
        rows = report["per_query"]
        same([q["id"] for q in rows], [q["id"] for q in queries], "query order")
        metrics = report["metrics"]
        # A policy may omit concept scoring. Search, packs, citations and
        # proposals still need the same independently inspected inventory.
        if bindings is None:
            bindings = _corpus_witnesses(report)[3]
        measure, remaining = probe.retained_measurements(report)
        sources = report["grading"]["session_sources"]
        counts = {row["path"]: row["message_count"] for row in manifest["sessions"]}
        labels = probe.label_index(manifest["label_instances"])
        originals = probe.label_index({label: [loc] for label, loc in manifest["labels"].items()})
        maximum = report["grading"]["pack_tokens"]
        if not _is_strict_int(maximum) or maximum <= 0:
            raise ValueError("invalid pack budget")

        def pack(name, query):
            code, payload, seconds = measure(name, ["pack", query, "--max-tokens", str(maximum)])
            items = probe.measured_rows("pack", code, payload, "")
            locations = probe.observed_locations("pack", items, bindings, sources, counts)
            data = payload["data"]
            same(data["request"]["query"], query, "pack task")
            same(data["pack"]["query"], query, "packed query")
            same(data["request"]["maxTokens"], maximum, "requested token budget")
            useful, used = probe.pack_token_counts(data, items, maximum)
            return items, locations, seconds, useful, used, payload

        scenarios = {row["path"]: row["scenario"] for row in manifest["sessions"]}
        credited = packed = scenario_hits = answered = relevant_answers = 0
        pack_count = on_topic = on_scenario = 0
        search_times, pack_times = [], []
        for row, query in zip(rows, queries, strict=True):
            code, payload, elapsed = measure("search." + query["id"], ["search", query["query"], "--limit", "10"])
            hits = probe.measured_rows("search", code, payload, "")
            if len(hits) > 10:
                raise ValueError("search exceeded the measured window")
            locations = probe.observed_locations("search", hits, bindings, sources, counts)
            same(payload["data"]["query"], query["query"], "search task")
            same(row["search_seconds"], elapsed, "search time")
            search_times.append(elapsed)
            same(row["search_top_locators"], locations[:5], "search locations")
            same(row["search_top_original_labels"],
                 [sorted(probe.labels_hit(loc, originals)) for loc in locations[:5]], "original search labels")
            same(row["search_top_10_labels"], [sorted(probe.labels_hit(loc, labels)) for loc in locations],
                 "search rankings")
            same(row["search_top_ids"], [hit["docId"] for hit in hits[:5]], "search identities")
            items, pack_locs, seconds, useful, used, response = pack("pack." + query["id"], query["query"])
            pack_times.append(seconds)
            same(row["pack_seconds"], seconds, "pack time")
            same(row["pack_degraded"], sorted(probe.degraded_codes(response.get("degraded"))), "pack degradation")
            relevant = {manifest["labels"][k]["slug"] for k in query["relevant"]}
            paths = {manifest["labels"][k]["path"] for k in query["relevant"]}
            same([item.get("evidenceSpanId") for item in items], row["pack_evidence_ids"], "evidence")
            if "eligible_concepts" in metrics or "concepts" in row:
                held_out = relevant & probe.REPLICATION_INCIDENTS
                if held_out and held_out != relevant:
                    raise ValueError("query mixes incident partitions")
                same(row["concepts"]["incident_split"], "replication" if held_out else "development",
                     "incident partition")
            for item, loc, reported in zip(items, pack_locs, row["pack_items"], strict=True):
                content = item["content"]
                expected = dict(locator=loc, tokens=item["estimatedTokens"], preview=content[:120],
                                chars=len(content), scaffold=round(probe.scaffold_ratio(content), 3),
                                original_labels=sorted(probe.labels_hit(loc, originals)),
                                labels=sorted(probe.labels_hit(loc, labels)))
                same({k: reported[k] for k in expected}, expected, "packed item")
                pack_count += 1
                on_topic += loc is not None and loc[0] in paths
                on_scenario += loc is not None and scenarios[loc[0]] in relevant
            scenario_hits += any(loc is not None and scenarios[loc[0]] in relevant for loc in locations[:5])
            credited += useful
            packed += used
            _, response, seconds = measure("ask." + query["id"], ["ask", query["query"]])
            citations, cited = probe.observed_ask(
                response, query["query"], bindings, sources, counts, root / "corpus")
            abstained = response["data"]["abstained"]
            same(row["ask_seconds"], seconds, "Ask wall time")
            if "eligible_concepts" in metrics or "concepts" in row:
                same(row["concepts"]["abstained"], abstained, "Ask decision")
            same(row["citation_ids"], [c.get("evidenceId") for c in citations], "Ask evidence")
            same(row["citation_locators"], cited, "Ask locations")
            if not abstained:
                answered += 1
                relevant_answers += any(probe.labels_hit(loc, labels) & set(query["relevant"]) for loc in cited)
        negatives = judgments["negative_queries"]
        if not queries or not negatives or not pack_count:
            raise ValueError("missing positive queries, negative queries or packed items")
        _verify_search_scores(rows, queries, metrics)
        same(metrics["pack_precision"]["value"], round(on_topic / pack_count, 4), "pack session precision")
        same(metrics["pack_precision"]["items_per_pack"], round(pack_count / len(queries), 2), "items per pack")
        same(metrics["pack_scenario_precision"]["value"], round(on_scenario / pack_count, 4), "pack scenarios")
        _verify_pack_times(metrics["TTFUC"], pack_times)
        abstentions = flagged = 0
        for index, question in enumerate(negatives):
            _, response, _ = measure(f"negative.ask.{index}", ["ask", question])
            probe.observed_ask(response, question, bindings, sources, counts, root / "corpus")
            abstentions += response["data"]["abstained"]
            code, response, _ = measure(f"negative.search.{index}", ["search", question])
            hits = probe.measured_rows("search", code, response, "")
            same(response["data"]["query"], question, "negative search task")
            probe.observed_locations("search", hits, bindings, sources, counts)
            codes = probe.degraded_codes([response.get("degraded"), response["data"].get("degraded")])
            flagged += not hits or bool(codes & {"weak_query_recall", "no_relevant_results",
                                                 "weak_semantic_evidence", "low_recall_after_floor"})
        same(metrics["ask"], dict(answered_rate=round(answered / len(queries), 4),
                                  cited_relevant_rate=round(relevant_answers / len(queries), 4),
                                  negative_abstain_rate=round(abstentions / len(negatives), 4)), "Ask rates")
        same(metrics["negative_query_flag_rate"], {"value": flagged / len(negatives)}, "negative search flags")
        same(metrics["search_latency"]["p50_seconds"], round(sorted(search_times)[len(queries) // 2], 3),
             "median search time")
        same(metrics["scenario_hit_at_5"]["value"], round(scenario_hits / len(queries), 4), "scenario hits")
        if not packed or 20 * credited < 19 * packed:
            raise ValueError("insufficient useful pack tokens")
        same(metrics["UTR"], probe.token_ratio(credited, packed), "useful-token ratio")
        learning = probe.learn_metrics(measure, manifest, sources, judgments, bindings)
        if not learning["PAP"].get("proposals") or any("status" in row for row in learning["detail"]):
            raise ValueError("incomplete judged proposal population")
        same(report["learn"], learning, "judged arcs")
        same(metrics["PAP"], learning["PAP"], "proposal quality")
        probe.verified_write_point(report, measure)
        if "real_corpus_retention" in observations:
            states = remaining.pop("retention.index")
            if not isinstance(states, list) or len(states) != 202:
                raise ValueError("retention requires a baseline, 200 publications and a post-read inventory")
            same(metrics["retention"], probe.measure_retention(measure, iter(states).__next__),
                 "retained publications")

        if "real_corpus_latency" in observations:
            first = queries[0]
            latency = metrics["TTFUC"]
            for state in ("cold_seconds", "warm_seconds"):
                _, pack_locs, seconds, _, _, response = pack("first_pack." + state, first["query"])
                same(latency[state], seconds, "first-use wall time")
                same(latency[state.removesuffix("_seconds") + "_path"], probe.first_pack_path(response["data"]),
                     "first-use retrieval path")
                if not any(probe.labels_hit(loc, labels) & set(first["relevant"]) for loc in pack_locs):
                    raise ValueError("first-use pack lacks relevant evidence")
            if latency.get("useful") is not True:
                raise ValueError("missing first-use evidence")
            same(metrics["post_workload_profiles"], probe.read_profiles(measure, first["query"], maximum),
                 "post-workload read profiles")
        if "real_corpus_hook_budget" in observations:
            hooks = metrics["hooks"]
            same(hooks, observations["real_corpus_hook_budget"], "hook observation")
            replay = probe.measure_hooks(measure, report["workspace"], report["import"]["spans"])
            same(hooks, replay, "hook delivery and wall time")
        if remaining:
            raise ValueError("unexpected retained measurement")
    except (probe.Harness, OSError, KeyError, IndexError, TypeError, AttributeError) as exc:
        raise ValueError("missing or inconsistent corpus measurement") from exc


def verify_write_cost(report: dict, policy: dict, repo_root: pathlib.Path) -> None:
    from real_shape_corpus import probe

    wcs = report["metrics"]["WCS"]
    try:
        paths = [ref["path"] for ref in wcs["runs"]]
        verified = probe.cross_scale_cost(report, paths)
        if (_judgment_digest(verified) != _judgment_digest(dict(slope=wcs["slope"], runs=wcs["runs"]))
                or verified["slope"] > 0.15):
            raise ValueError("write-cost slope or run bindings differ from retained measurements")
        for ref in verified["runs"]:
            other, digest = probe.read_observations(pathlib.Path(ref["path"]))
            if digest != ref["sha256"]:
                raise ValueError("write-cost report changed during verification")
            verify_real_cass_import(other, policy, repo_root)
            verify_concept_coverage(other)
    except (probe.Harness, OSError, KeyError, TypeError, AttributeError) as exc:
        raise ValueError("missing or inconsistent write-cost measurements") from exc


def _verify_pack_latency(latency: dict, observed: dict, spans: int) -> None:
    """Apply the wall-clock limits independently of the producer's verdict."""
    if (not _is_strict_int(spans) or not 5000 <= spans < 5100
            or latency.get("useful") is not True or latency.get("units") != "seconds"
            or latency.get("process") != "fresh_cli_per_call"
            or latency.get("cache") != "first_then_repeat_no_eviction"
            or _judgment_digest(latency) != _judgment_digest(observed)):
        raise ValueError("inconsistent first-use timing cohort")
    for field, limit in (("pack_p50_seconds", 2), ("cold_seconds", 2), ("warm_seconds", 0.4)):
        elapsed = latency.get(field)
        if type(elapsed) not in (int, float) or not 0 < elapsed <= limit:
            raise ValueError(f"missing or over-budget pack timing for {field}")


def _verify_proposal_quality(pap: dict, observed: dict) -> None:
    if (not all(type(pap[key]) in (float, int) and 0.7 <= pap[key] <= 1 for key in ("precision", "recall"))
            or not _is_strict_int(pap["polluted"]) or pap["polluted"] != 0
            or _judgment_digest(observed) != _judgment_digest({
                key: pap[key] for key in ("precision", "recall", "polluted")
            })):
        raise ValueError("invalid or inconsistent proposal quality")


def verify_corpus_receipt(
    report: dict[str, Any], capsule: dict[str, Any], policy: dict[str, Any], repo_root: pathlib.Path,
) -> None:
    source = report.get("candidate_identity", {}).get("source", {})
    if (
        report.get("schema") != CORPUS_PROBE_SCHEMA
        or report.get("mode") != "enforce"
        or report.get("harness_error") or report.get("harness_error_code")
        or report.get("plausible_irrelevant_control")
        or source.get("gitCommit") != capsule["source"]["commit"]
        or source.get("gitDirty") is not False
    ):
        raise ValueError("corpus receipt lacks an enforced run on the clean candidate")
    binary_sha = _sha256_file(repo_root / report["ee"])
    if not any(binary["sha256"] == binary_sha for binary in capsule["binaries"]):
        raise ValueError("corpus executable digest differs from the candidate binaries")
    verify_real_cass_import(report, policy, repo_root)
    import_summary = report["import"]
    spans = import_summary["spans"]
    query_ids = [row["id"] for row in report["per_query"]]
    if (
        not _is_strict_int(spans) or spans < policy["corpus_min_spans"]
        or not all(isinstance(item, str) and item.strip() for item in query_ids)
        or len(set(query_ids)) != len(query_ids) or len(query_ids) < policy["corpus_min_queries"]
    ):
        raise ValueError("corpus receipt has incomplete span or query coverage")
    verify_corpus_grading(report, policy)
    enforced = report["enforced_checks"]
    checks = [row for row in enforced["checks"] if row.get("state") == "enforce"]
    ids = {row["check"] for row in checks}
    required = policy["corpus_checks"]
    if not isinstance(required, list) or not required or len(required) != len(set(required)):
        raise ValueError("missing or duplicate candidate corpus requirements")
    missing = set(required) - ids
    if missing:
        raise ValueError(f"missing enforced corpus outcomes: {sorted(missing)}")
    bindings = None
    score_concepts = "eligible_concepts" in report["metrics"] or any(
        name.endswith("_concept_completeness") for name in ids)
    replay_required = score_concepts or bool({
        "real_corpus_pack_usefulness_utr", "real_corpus_hook_budget", "real_corpus_wcs_slope",
        "real_corpus_retention", "real_corpus_learn_quality", "real_corpus_latency",
    } & ids)
    if replay_required:
        if (report["candidate_identity"].get("binary_sha256") != binary_sha
                or report["grading"].get("probe_sha256") != _sha256_bytes(_committed_blob(
                    repo_root, source["gitCommit"], "scripts/real_shape_corpus/probe.py"))):
            raise ValueError("candidate executable or probe differs from the measured run")
    if score_concepts:
        totals, bindings = verify_concept_coverage(report)
        _verify_concept_floors(totals, checks)
    if (
        not _is_strict_int(enforced.get("failed_count")) or enforced["failed_count"] != 0
        or enforced.get("failures") != []
        or not _is_strict_int(enforced.get("enforced_count"))
        or len(ids) != len(checks) or len(checks) != enforced.get("enforced_count")
        or len({row["check"] for row in enforced["checks"]}) != len(enforced["checks"])
        or any(row.get("passed") is not True or row.get("observed") is None for row in checks)
    ):
        raise ValueError("corpus receipt did not pass every required enforce check")
    observations = {row["check"]: row["observed"] for row in checks}
    verify_hook_and_recovery(observations, import_summary)
    if "real_corpus_latency" in observations:
        _verify_pack_latency(report["metrics"]["TTFUC"], observations["real_corpus_latency"], spans)
    if "real_corpus_learn_quality" in observations:
        _verify_proposal_quality(report["metrics"]["PAP"], observations["real_corpus_learn_quality"])
    # An extra enforced claim needs the same witnesses as a mandatory one.
    if replay_required:
        verify_measurements(report, observations, bindings)
    if "real_corpus_wcs_slope" in observations:
        verify_write_cost(report, policy, repo_root)
    if "recovery" in report:
        verify_recovery_comparisons(report["recovery"], query_ids, spans)
        requirements = {row["id"]: row["relevant_label_count"] for row in report["per_query"]}
        if any(row["required_concepts"]["required"] != requirements[row["query_id"]]
               for row in report["recovery"]["comparisons"]):
            raise ValueError("recovery comparison used different query requirements")
        admission = report["grading"]["supply"]["admission"]
        for surface in ("pack", "search"):
            expected = dict(admitted=0, quarantined=0, denied=0)
            expected.update(admission[surface])
            source_counts = report["recovery"]["none"]["inventory"]["source" + surface.title()]
            if _judgment_digest(source_counts) != _judgment_digest(expected):
                raise ValueError("recovery source admission differs from the inspected evidence")
    if "real_corpus_retention" in observations:
        verify_retention_samples(report["metrics"].get("retention"), observations["real_corpus_retention"])
    # Check the numeric observation as well as the producer's decision.
    metrics = report["metrics"]
    far = metrics["FAR"]
    if "real_corpus_admission_far" in observations and 20 * far["distractor_items"] > far["packed_items"]:
        raise ValueError("unrounded distractor fraction exceeds the admission limit")
    if "real_corpus_pack_relevance_survival" in observations:
        precision = metrics["pack_exact_precision"]["value"]
        coverage = metrics["pack_query_coverage"]
        observed = observations["real_corpus_pack_relevance_survival"]
        if (precision < 0.05 or 20 * far["relevant_items"] < far["packed_items"]
                or not isinstance(observed, dict)
                or type(observed.get("pack_exact_precision")) not in (int, float)
                or not all(_is_strict_int(observed.get(k)) for k in ("queries", "relevant_queries"))
                or observed != {"pack_exact_precision": precision, "queries": coverage["queries"],
                                "relevant_queries": coverage["relevant_queries"]}):
            raise ValueError("pack relevance differs from its item counts or misses the precision floor")
    for name, metric, field, lower, upper in (
        ("real_corpus_pack_usefulness_utr", "UTR", "value", 0.95, 1),
        ("real_corpus_admission_far", "FAR", "value", 0, 0.05),
        ("real_corpus_scenario_hit_at_5", "scenario_hit_at_5", "value", 0.85, 1),
        ("real_corpus_wcs_slope", "WCS", "slope", -math.inf, 0.15),
    ):
        if name in observations:
            value = metrics[metric][field]
            if (type(value) not in (float, int) or not math.isfinite(value)
                    or not lower <= value <= upper or type(observations[name]) not in (int, float)
                    or observations[name] != value):
                raise ValueError(f"invalid or inconsistent corpus observation {name}")
    if "real_corpus_top5_no_distractors" in observations and (
        any(not _is_strict_int(n) or n != 0 for n in (
            observations["real_corpus_top5_no_distractors"],
            metrics["equivalent_recall_at_5"]["distractors_in_top5"],
        ))
        or any(set(labels) & set(row["distractor_labels"])
               for row in report["per_query"] for labels in row["search_top_labels"])
    ):
        raise ValueError("top-five distractor evidence is inconsistent")


def verify_corpus_grading(report: dict[str, Any], policy: dict[str, Any]) -> None:
    """Bind scale qualification to exact concepts and independently count queries.

    Original-only labels and same-scenario hits cannot establish this contract.
    Recompute the bounded numerators from retained item judgments so duplicates
    or a forged aggregate cannot replace coverage of a missing task.
    """
    grading = report.get("grading")
    if not isinstance(grading, dict) or any(
        grading.get(key) != expected
        for key, expected in (
            ("schema", CORPUS_GRADING_SCHEMA),
            ("label_scope", "exact_equivalent_records"),
            ("identity_join", "stored_session_source_path"),
        )
    ):
        raise ValueError("corpus receipt lacks exact-equivalent record grading")
    corpus = report.get("corpus")
    if (
        not isinstance(corpus, dict)
        or corpus.get("manifest_schema") != CORPUS_MANIFEST_SCHEMA
        or corpus.get("judgments_schema") != CORPUS_JUDGMENTS_SCHEMA
        or not _is_strict_int(corpus.get("seed"))
        or not _is_strict_int(corpus.get("total_records"))
        or corpus["total_records"] < max(1, policy["corpus_min_spans"])
        or corpus.get("digest_algorithm") != "blake2b-256"
        or not isinstance(corpus.get("digest"), str)
        or not HEX64_RE.fullmatch(corpus["digest"])
        or corpus["digest"] == "0" * 64
    ):
        raise ValueError("corpus receipt lacks its fixture or judgments")

    def labels(value: Any, field: str) -> set[str]:
        if (
            not isinstance(value, list)
            or any(not isinstance(label, str) or not label for label in value)
            or len(value) != len(set(value))
        ):
            raise ValueError(f"corpus receipt has invalid or duplicate {field}")
        return set(value)

    def count(value: Any, expected: int, field: str) -> None:
        if not _is_strict_int(value) or value != expected:
            raise ValueError(f"corpus receipt {field} differs from its query judgments")

    def ratio(value: Any, expected: float, field: str) -> None:
        if (
            isinstance(value, bool) or not isinstance(value, (int, float))
            or not math.isfinite(value) or not 0.0 <= value <= 1.0
            or not math.isclose(value, expected, rel_tol=0.0, abs_tol=0.00005)
        ):
            raise ValueError(f"corpus receipt {field} differs from its query judgments")

    rows = report["per_query"]
    query_ids = set()
    recall = []
    packed_items = relevant_items = distractor_items = relevant_queries = 0
    for row in rows:
        query_id = row.get("id")
        if not isinstance(query_id, str) or not query_id or query_id in query_ids:
            raise ValueError("corpus receipt has missing or duplicate query identities")
        query_ids.add(query_id)
        relevant = labels(row.get("relevant_labels"), "relevant_labels")
        distractors = labels(row.get("distractor_labels"), "distractor_labels")
        if not relevant:
            raise ValueError("corpus receipt has a query without positive judgments")
        count(row.get("relevant_label_count"), len(relevant), "relevant_label_count")
        top_labels = row.get("search_top_labels")
        if not isinstance(top_labels, list) or len(top_labels) > 5:
            raise ValueError("corpus receipt lacks bounded top-five label judgments")
        if "search_top_10_labels" in row:
            rankings = row["search_top_10_labels"]
            if not isinstance(rankings, list) or len(rankings) > 10 or rankings[:5] != top_labels:
                raise ValueError("top-five judgments differ from the retained search ranking")
        retrieved = set()
        for hit_labels in top_labels:
            retrieved.update(labels(hit_labels, "search_top_labels") & relevant)
        count(row.get("retrieved_relevant_label_count"), len(retrieved),
              "retrieved_relevant_label_count")
        recall.append(len(retrieved) / len(relevant))

        items = row.get("pack_items")
        if not isinstance(items, list):
            raise ValueError("corpus receipt lacks per-query pack item judgments")
        packed_labels = set()
        locators = set()
        for item in items:
            item_labels = labels(item.get("labels"), "pack item labels")
            item_relevant = labels(item.get("relevant_labels"), "pack item relevant_labels")
            if item_relevant != item_labels & relevant:
                raise ValueError("corpus receipt credits an unjudged pack item")
            classification = item.get("classification")
            expected_classification = (
                "distractor" if item_labels & distractors else
                "relevant" if item_relevant else
                "other_labeled" if item_labels else "unlabeled"
            )
            if classification != expected_classification:
                raise ValueError("corpus receipt pack classification conflicts with its labels")
            locator = item.get("locator")
            if locator is not None or item_labels:
                if (
                    not isinstance(locator, list) or len(locator) != 3
                    or not isinstance(locator[0], str) or not locator[0]
                    or not _is_strict_int(locator[1]) or locator[1] < 1
                    or not _is_strict_int(locator[2]) or locator[2] < locator[1]
                ):
                    raise ValueError("corpus receipt lacks an exact pack item locator")
                key = tuple(locator)
                if key in locators:
                    raise ValueError("corpus receipt repeats a pack item locator within a query")
                locators.add(key)
            packed_labels.update(item_relevant)
            packed_items += 1
            relevant_items += bool(item_relevant)
            distractor_items += classification == "distractor"
        if labels(row.get("pack_relevant_labels"), "pack_relevant_labels") != packed_labels:
            raise ValueError("corpus receipt pack query numerator differs from its item judgments")
        relevant_queries += bool(packed_labels)

    if not rows or packed_items == 0:
        raise ValueError("corpus receipt has no measured queries or pack items")
    metrics = report["metrics"]
    coverage = metrics["pack_query_coverage"]
    count(coverage.get("queries"), len(rows), "pack_query_coverage.queries")
    count(coverage.get("relevant_queries"), relevant_queries, "pack_query_coverage.relevant_queries")
    ratio(coverage.get("value"), relevant_queries / len(rows), "pack_query_coverage.value")
    ratio(metrics["pack_exact_precision"].get("value"), relevant_items / packed_items,
          "pack_exact_precision.value")
    ratio(metrics["equivalent_recall_at_5"].get("mean"), sum(recall) / len(rows),
          "equivalent_recall_at_5.mean")
    far = metrics["FAR"]
    count(far.get("packed_items"), packed_items, "FAR.packed_items")
    count(far.get("relevant_items"), relevant_items, "FAR.relevant_items")
    count(far.get("distractor_items"), distractor_items, "FAR.distractor_items")
    ratio(far.get("value"), distractor_items / packed_items, "FAR.value")
    if relevant_queries < max(1, (len(rows) + 1) // 2):
        raise ValueError("corpus receipt has insufficient exact-equivalent pack query coverage")


GREEN_LOG = """     Running unittests src/lib.rs (target/debug/deps/ee-aaa)
running 4 tests
test sample::first ... ok
test sample::second ... ok
test sample::third ... ok
test sample::fourth - should panic ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
"""
ZERO_LOG = """     Running unittests src/lib.rs (target/debug/deps/ee-aaa)
running 0 tests
test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 99 filtered out
"""
MULTI_TARGET_LOG = """     Running unittests src/lib.rs (target/debug/deps/ee-aaa)
     Running tests/contracts.rs (target/debug/deps/contracts-bbb)
running 1 test
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
running 1 test
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
"""


def _near_tie_test_captures(root: pathlib.Path, identity: dict) -> str:
    """Small, fully replayable input for the offline receipt mutation tests."""
    from release_pack_determinism import (
        Capture, EXPIRY_QUERY, MODES, PHRASES, RUNS, SERIAL, STAGE, grade,
    )

    writer = Capture(pathlib.Path(__file__), root.with_suffix(".fixture-index"), root)
    reference = "2026-01-01T00:00:00+00:00"
    minute = int(datetime.datetime.fromisoformat(reference).timestamp()) // 60
    expiry = "2026-01-01T00:20:00+00:00"
    writer.record("input", dict(binarySha256=identity["sha256"], reference=reference, expiry=expiry,
                                 query="release artifact checksum", maxTokens=420, candidatePool=40))
    for state in ("before", "after"):
        writer.record(state + "-files", {"ee.db": "a" * 64})

    pids = {}

    def start(label, args):
        pids[label] = len(pids) + 1
        writer.event("command_start", {"label": label, "pid": pids[label]},
                     command="ee", args=args)

    def record(label, data, args=None, parallel=False):
        if not parallel:
            start(label, args or [label])
        out, err = root / f"{label}.json", root / f"{label}.stderr"
        schema = "ee.explain.performance.v1" if label.endswith("-route") else "ee.response.v2"
        out.write_text(json.dumps(dict(schema=schema, success=True, data=data)), encoding="utf-8")
        err.touch()
        writer.event("command_end", {"label": label, "pid": pids[label]}, exit_code=0, elapsed_ms=1,
                     stdout_hash="sha256:" + _sha256_file(out), stderr_hash="sha256:" + _sha256_file(err))

    record("version", dict(version=identity["version"], build=dict(targetTriple=identity["targetTriple"]),
                           source=dict(gitCommit=identity["gitCommit"], gitDirty=False)))
    record("init", {})
    record("model", {}, ["model", "fetch", "embedding-default"])
    ids = [f"mem_{n:026d}" for n in range(len(PHRASES))]
    remember = ["--level", "procedural", "--kind", "rule", "--defer-index", "--no-auto-link"]
    for n, mid in enumerate(ids):
        text = f"Verify the release artifact checksum, then {PHRASES[n]} before handoff."
        record(f"seed-{n}", dict(memoryId=mid), ["remember", text, *remember])
    record("seed-expiry", dict(memoryId="expiry"),
           ["remember", EXPIRY_QUERY, "--valid-to", expiry, *remember])
    record("rebuild", {}, ["index", "rebuild", "--index-dir", "index"])
    status_args = ["index", "status", "--index-dir", "index"]
    record("before", dict(health="ready", dbGeneration=1, indexGeneration=1), status_args)
    pack = dict(items=[dict(memoryId=mid, section="procedural_rules", why="test",
                            provenance=["fixture"], scores={}) for mid in ids[:2]],
                skipped=[ids[2]], hash="fixed", text="fixture")
    for mode, options in MODES.items():
        source = "lexical" if mode == "instant" else "hybrid"
        record(mode + "-search", dict(results=[dict(docId=mid, lexicalScore=1) for mid in ids],
                                      metrics=dict(sourceModeApplied=source)),
               ["search", "release artifact checksum", "--index-dir", "index", "--limit", "40", *options])
        pack_args = ["--index-dir", "index", "--read-only", "--no-lens",
                     "--max-tokens", "420", "--candidate-pool", "40", *options]
        record(mode + "-route", dict(search=dict(usesEmbeddings=mode == "hybrid",
                                                 embedBackend="neural_local",
                                                 metrics=dict(sourceCounts={source: len(ids)}))),
               ["pack", "release artifact checksum", *pack_args, "--explain-performance"])
        for form in ("live", "historical"):
            args = ["pack", "release artifact checksum", *pack_args]
            if form == "historical":
                args.extend(["--as-of", reference])
            for n in range(RUNS):
                if n == SERIAL:
                    for r in range(SERIAL, RUNS):
                        start(f"{mode}-{form}-{r}", args)
                request = dict(query="release artifact checksum", maxTokens=420, candidatePool=40,
                               recencyReferenceUnixMinute=minute + int(form == "live" and n >= SERIAL))
                record(f"{mode}-{form}-{n}", dict(request=request, pack=pack), args, n >= SERIAL)
        expiry_args = ["pack", EXPIRY_QUERY, *pack_args, "--as-of"]
        record(mode + "-before-expiry", dict(pack=dict(items=[dict(memoryId="expiry")], hash="a")),
               [*expiry_args, "2026-01-01T00:19:59+00:00"])
        record(mode + "-after-expiry", dict(pack=dict(items=[], hash="b")),
               [*expiry_args, "2026-01-01T00:20:01+00:00"])
    record("after", dict(health="ready", dbGeneration=1, indexGeneration=1), status_args)
    result = grade(root, require_complete=False)
    writer.event("assert_ok", dict(label=STAGE, expected="pass", actual=result))
    return json.dumps(result, sort_keys=True)


def self_test() -> int:
    import copy
    import shutil
    import tempfile
    import tomllib

    failures = 0

    def check(name: str, condition: bool) -> None:
        nonlocal failures
        if condition:
            print(f"  [self-test] OK   {name}")
        else:
            print(f"  [self-test] FAIL {name}")
            failures += 1

    sha_a = "a" * 40
    sha_b = "b" * 40

    with tempfile.TemporaryDirectory() as directory:
        root = pathlib.Path(directory)
        green = root / "green.log"
        green.write_text(GREEN_LOG, encoding="utf-8")
        zero = root / "zero.log"
        zero.write_text(ZERO_LOG, encoding="utf-8")

        capsule = build_capsule(green, sha_a, 0, "worker-a", 0, "rch exec ...")
        check("skeleton green run validates recursively against schema", not validate(capsule))
        check("skeleton capsuleHash is 64 lowercase hex chars", bool(HEX64_RE.fullmatch(capsule["capsuleHash"])))
        check("skeleton populated is false", capsule["completeness"]["populated"] is False)
        check("skeleton unestablished contains schema objects", all(isinstance(u, dict) and "item" in u and "reason" in u for u in capsule["completeness"]["unestablished"]))
        check("host is recorded", capsule["results"][0]["workerHost"] == "worker-a")
        check("announced is recorded", capsule["results"][0]["announced"] == 4)
        check("remote run does not claim local cfg", capsule["toolchain"]["evaluatedUnderCfg"] is None)
        check(
            "unestablished names evaluatedUnderCfg",
            any(u["item"] == "toolchain.evaluatedUnderCfg" for u in capsule["completeness"]["unestablished"]),
        )
        local = build_capsule(green, sha_a, 0, platform.node().split(".")[0], 0, "x")
        check("local run records cfg", bool(local["toolchain"]["evaluatedUnderCfg"]))
        check("hostedCi is null", capsule["runIdentifiers"]["hostedCi"] is None)
        check("green run reports PASS", capsule["results"][0]["status"] == "PASS")

        single_caveat = [
            u for u in capsule["completeness"]["unestablished"] if u["item"] == "results[].stage/target"
        ]
        check("single-target log does not emit multi-target advisory", single_caveat == [])

        multi = root / "multi.log"
        multi.write_text(MULTI_TARGET_LOG, encoding="utf-8")
        multi_capsule = build_capsule(multi, sha_a, 0, "worker-a", 0, "rch exec ...")
        multi_caveat = [
            u for u in multi_capsule["completeness"]["unestablished"] if u["item"] == "results[].stage/target"
        ]
        check(
            "multi-target log names targets in advisory object",
            len(multi_caveat) == 1
            and "2 targets announced" in multi_caveat[0]["reason"]
            and "target/debug/deps/ee-aaa" in multi_caveat[0]["reason"]
            and "target/debug/deps/contracts-bbb" in multi_caveat[0]["reason"],
        )
        check("multi-target capsule validates against schema", not validate(multi_capsule))

        vacuous = build_capsule(zero, sha_a, 0, "worker-a", 0, "rch exec ...")
        check("zero-test run is not PASS", vacuous["results"][0]["status"] != "PASS")
        check("zero-test run carries noVerdictCause=NOT_RUN", vacuous["results"][0]["noVerdictCause"] == "NOT_RUN")
        check("green run terminatorClass is product_verdict", capsule["results"][0]["terminatorClass"] == "product_verdict")
        check("zero-test run terminatorClass is infra_refusal", vacuous["results"][0]["terminatorClass"] == "infra_refusal")
        timed_out = build_capsule(green, sha_a, 0, "worker-a", 124, "rch exec ...")
        check(
            "exit 124 classifies terminator as timeout",
            timed_out["results"][0]["terminatorClass"] == "timeout"
            and timed_out["results"][0]["status"] == "TIMEOUT",
        )
        killed = build_capsule(green, sha_a, 0, "worker-a", 137, "rch exec ...")
        check(
            "exit 137 classifies terminator as signal",
            killed["results"][0]["terminatorClass"] == "signal"
            and killed["results"][0]["status"] == "INFRA_ERROR",
        )

        # capsuleHash covers every field except capsuleHash & generatedAt.
        same_again = copy.deepcopy(capsule)
        same_again["generatedAt"] = "2026-01-01T00:00:00+00:00"
        check(
            "capsuleHash ignores generatedAt",
            compute_capsule_hash(same_again) == capsule["capsuleHash"],
        )
        moved = build_capsule(green, sha_b, 0, "worker-a", 0, "rch exec ...")
        check("capsuleHash changes when commit changes", capsule["capsuleHash"] != moved["capsuleHash"])
        dirty = build_capsule(green, sha_a, 3, "worker-a", 0, "rch exec ...")
        check(
            "dirty tree is named in unestablished",
            any(u["item"] == "source.treeish" for u in dirty["completeness"]["unestablished"]),
        )
        check("capsuleHash changes when dirty changes", capsule["capsuleHash"] != dirty["capsuleHash"])

        # Negative validation checks: short commit SHA and legacy string unestablished must fail.
        bad_sha = copy.deepcopy(capsule)
        bad_sha["source"]["commit"] = "abc123"
        check("validate() rejects non-40-hex source.commit", bool(validate(bad_sha)))

        # Candidate population + cryptographic verification (.76).
        cand_repo = root / "repo"
        (cand_repo / "scripts").mkdir(parents=True)
        (cand_repo / "Cargo.lock").write_text("cargo-lock-content\n", encoding="utf-8")
        (cand_repo / "franken-stack.lock").write_text("franken-lock-content\n", encoding="utf-8")
        (cand_repo / "scripts" / "verify-budget.toml").write_text("total_expected_seconds = 608\n", encoding="utf-8")
        bin_path = root / "ee-candidate"
        bin_path.write_bytes(b"fake-ee-binary-bytes")
        ev_rel = "scripts/verify-budget.toml"
        log_path = root / "stage-lib.log"
        log_path.write_text(GREEN_LOG, encoding="utf-8")

        manifest = {
            "base": sha_a,
            "treeish": "main",
            "dirty": 0,
            "host": "worker-01",
            "toolchain": {
                "rustc": "rustc 1.90.0-nightly",
                "cargo": "cargo 1.90.0-nightly",
                "channel": "nightly",
                "target": "x86_64-unknown-linux-gnu",
                "features": ["fts5", "json", "embed-fast", "lexical-bm25", "graph"],
                "evaluatedUnderCfg": "target_family=unix, target_os=linux",
            },
            "manifestPath": "scripts/verify-budget.toml",
            "requiredStages": ["lib"],
            "binaries": [
                {
                    "path": str(bin_path),
                    "version": "0.19.0",
                    "target": "x86_64-unknown-linux-gnu",
                    "features": ["fts5", "json"],
                }
            ],
            "siblingPins": [{"crate": "fsqlite", "resolved": "=0.4.10", "path": None}],
            "stages": [
                {
                    "stage": "lib",
                    "status": "PASS",
                    "exitCode": 0,
                    "terminatorClass": "product_verdict",
                    "target": "src/lib.rs",
                    "announced": 4,
                    "executed": 4,
                    "failed": 0,
                    "ignored": 0,
                    "workerHost": "worker-01",
                    "logPath": str(log_path),
                    "logSha256": _sha256_file(log_path),
                    "commit": sha_a,
                    "durationSeconds": 1.25,
                    "attempts": 1,
                }
            ],
            "evidencePaths": [ev_rel],
            "runIdentifiers": {"rch": "rch-run-1"},
        }
        populated = populate_candidate_capsule(manifest, repo_root=cand_repo)
        check("populated candidate validates recursively", not validate(populated))
        check("populated candidate sets populated=true", populated["completeness"]["populated"] is True)
        check(
            "verify_capsule passes valid populated candidate",
            not verify_capsule(populated, sha_a, expected_binary=bin_path, verify_logs=True, repo_root=cand_repo),
        )
        check("native verification parses retained libtest", not verify_retained_test_counts(populated, cand_repo))
        for label, launch, valid in (
            ("different executable", "src/lib.rs (target/debug/deps/other-aaa)", False),
            ("trailing text", "src/lib.rs (target/debug/deps/ee-aaa) incomplete", False),
            ("path suffix", "src/lib.rs (target/ee-aaa)/other-bbb)", False),
            ("Windows paths", r"src\lib.rs (C:\Build (test)\deps\ee-aaa.exe)", True),
        ):
            log_path.write_text(GREEN_LOG.replace("src/lib.rs (target/debug/deps/ee-aaa)", launch), encoding="utf-8")
            check(f"native launch checks {label}", (not verify_retained_test_counts(populated, cand_repo)) == valid)
        log_path.write_text(GREEN_LOG.replace("0 filtered out", "8 filtered out"), encoding="utf-8")
        for count in (None, 8):
            partial = copy.deepcopy(populated)
            partial["results"][0]["filteredOut"] = count
            check(f"native full suite refuses filtered tests with reported count {count}",
                  bool(verify_retained_test_counts(partial, cand_repo)))
        log_path.write_text(GREEN_LOG, encoding="utf-8")
        no_counts = copy.deepcopy(populated)
        no_counts["results"][0].update(announced=None, executed=None)
        check("native test cannot opt out by omitting both counts",
              bool(verify_retained_test_counts(no_counts, cand_repo)))
        for field, value in (("commit", sha_b), ("announced", 12), ("announced", None),
                             ("filteredOut", 0.0), ("target", "tests/contracts.rs")):
            forged = copy.deepcopy(populated)
            forged["results"][0][field] = value
            check(f"native verification rejects stage {field} mismatch",
                  bool(verify_retained_test_counts(forged, cand_repo)))
        log_path.write_text(ZERO_LOG, encoding="utf-8")
        check("native verification rejects zero-result log", bool(verify_retained_test_counts(populated, cand_repo)))
        log_path.write_text(GREEN_LOG, encoding="utf-8")

        # Explicit answers for three questions, independent of the probe and
        # its generated label sets. The adjacent third line is withheld.
        coordinates = {"both": ["a", 1, 2], "denied": ["a", 3, 3],
                       **{str(n): ["b", n, n] for n in range(1, 6)}}
        instances = {"diagnosis": [dict(path="a", line=1)], "withheld": [dict(path="a", line=3)],
                     "lesson": [dict(path="a", line=2)] + [dict(path="b", line=n) for n in range(1, 6)]}
        bindings = {k: dict(searchEligibility="admitted", packEligibility="admitted", sessionId="sess_test")
                    for k in coordinates}
        bindings["denied"] = dict(searchEligibility="denied", packEligibility="denied")
        questions, answers = [], []
        for qid, required, found, excluded in (
            ("a", ["diagnosis", "lesson"], ["diagnosis", "lesson"], []),
            ("b", ["lesson"], ["lesson"], []),
            ("c", ["withheld"], [], ["withheld"]),
        ):
            identity = dict(query=qid, id=qid, split="evaluation")
            questions.append(dict(identity, relevant=required, distractors=[]))
            verdict = dict(eligible=found, covered=found, missing=[], excluded=excluded,
                           repeat_slots=0, complete=True if found else None)
            labels = ["diagnosis", "lesson"]
            answers.append(dict(identity, relevant_labels=required,
                                distractor_labels=["distract_espresso", "distract_lunch"],
                                search_top_ids=["both"], search_top_labels=[labels],
                                search_top_locators=[coordinates["both"]], pack_evidence_ids=["both"],
                                pack_items=[dict(locator=coordinates["both"], labels=labels)],
                                citation_ids=["both"], citation_locators=[coordinates["both"]],
                                concepts=dict(search=verdict, pack=verdict, citation=verdict, abstained=False)))
        totals = _grade_evidence(answers, instances, questions, coordinates, bindings)
        expected = dict(eligible=3, covered=3, missing=0, excluded=1, repeat_slots=0, no_supply=1,
                        multi=dict(tasks=1, complete=1), single=dict(tasks=1, complete=1))
        check("independent zero, one and two-concept controls", totals == dict(
            search=expected, pack=expected, citation=expected))
        # The copy at rank two earns reciprocal rank but no original recall.
        # Rank three repeats it. The second query misses all ten positions.
        ranked = [
            dict(search_top_original_labels=[[], [], []], search_top_10_labels=[[], ["a"], ["a"]],
                 recall_at_5=0.0, equivalent_recall_at_5=1.0, reciprocal_rank_at_10=0.5, ndcg_at_10=1 / math.log2(3)),
            dict(search_top_original_labels=[], search_top_10_labels=[], recall_at_5=0.0,
                 equivalent_recall_at_5=0.0, reciprocal_rank_at_10=0.0, ndcg_at_10=0.0),
        ]
        roster = [dict(id=k, relevant=[k], distractors=[]) for k in ("a", "b")]
        scores = dict(recall_at_5=dict(mean=0.0, queries=2, distractors_in_top5=0, label_scope="original_records_only"),
                      equivalent_recall_at_5=dict(mean=0.5, queries=2, distractors_in_top5=0),
                      equivalent_hit_at_5=dict(value=0.5), mrr_at_10=dict(mean=0.25, queries=2, split="all"),
                      ndcg_at_10=dict(mean=0.5 / math.log2(3), queries=2, split="all"))
        _verify_search_scores(ranked, roster, scores)
        check("ranking credits an equivalent once and includes the empty query", True)
        for key, field, value in (
            (0, "search_top_original_labels", [[], ["a"], []]), (0, "equivalent_recall_at_5", True),
            (0, "reciprocal_rank_at_10", 1.0), (0, "ndcg_at_10", 1.0), (1, "recall_at_5", 1.0),
            ("recall_at_5", "mean", 0.5), ("equivalent_recall_at_5", "distractors_in_top5", False),
            ("equivalent_hit_at_5", "value", 1.0), ("mrr_at_10", "queries", 1),
            ("ndcg_at_10", "split", "evaluation"), ("ndcg_at_10", "mean", 1.0),
        ):
            altered_rows, altered_scores = copy.deepcopy((ranked, scores))
            (altered_rows if isinstance(key, int) else altered_scores)[key][field] = value
            try:
                _verify_search_scores(altered_rows, roster, altered_scores)
            except ValueError:
                check(f"reject altered score {key}.{field}", True)
            else:
                check(f"reject altered score {key}.{field}", False)
        checks = [dict(check=f"real_corpus_{stage}_concept_completeness", observed=expected)
                  for stage in ("search", "pack")]
        _verify_concept_floors(totals, checks)
        mixed = copy.deepcopy(answers)
        mixed[0]["search_top_ids"].append("sess_test")
        mixed[0]["search_top_labels"].append([])
        mixed[0]["search_top_locators"].append(None)
        check("session summary has no concept credit",
              _grade_evidence(mixed, instances, questions, coordinates, bindings) == totals)
        mixed[0]["search_top_labels"][-1] = ["diagnosis"]
        try:
            _grade_evidence(mixed, instances, questions, coordinates, bindings)
        except ValueError as exc:
            check("session summary cannot claim a concept", "session summary" in str(exc))
        else:
            check("session summary cannot claim a concept", False)
        crowded = copy.deepcopy(answers)
        ids = [str(n) for n in range(1, 6)]
        crowded[0].update(search_top_ids=ids, search_top_labels=[["lesson"]] * 5,
                          search_top_locators=[coordinates[k] for k in ids])
        crowded[0]["concepts"]["search"] = dict(eligible=["diagnosis", "lesson"], excluded=[],
                                                missing=["diagnosis"], covered=["lesson"],
                                                complete=False, repeat_slots=4)
        totals = _grade_evidence(crowded, instances, questions, coordinates, bindings)
        try:
            _verify_concept_floors(totals, [dict(row, observed=totals[stage])
                                           for stage, row in zip(("search", "pack"), checks)])
        except ValueError as exc:
            check("independent duplicate-only control fails", "search concept coverage" in str(exc))
        else:
            check("independent duplicate-only control fails", False)
        for label, ids, locs in (("shifted", ["both"], [["a", 2, 3]]),
                                 ("denied", ["denied"], [["a", 3, 3]]),
                                 ("absent", ["other"], [["a", 1, 2]])):
            changed = copy.deepcopy(answers)
            changed[0].update(search_top_ids=ids, search_top_locators=locs)
            try:
                _grade_evidence(changed, instances, questions, coordinates, bindings)
            except ValueError as exc:
                check(f"independent {label} evidence rejected", "unsupported label" in str(exc))
            else:
                check(f"independent {label} evidence rejected", False)

        static = {
            "schema": "ee.static_qualification.v1", "commit": sha_a, "passed": 2,
            "stages": ["PASS Formatting (1s; budget OK)", "PASS Vision (1s; budget OK)"],
        }
        cass = root / "cass"
        cass.write_bytes(b"fixture CASS executable")
        corpus = {
            "schema": CORPUS_PROBE_SCHEMA, "mode": "enforce", "ee": str(bin_path),
            "candidate_identity": {"source": {"gitCommit": sha_a, "gitDirty": False}},
            "cass_mode": "real", "cass": str(cass), "root": str(root),
            "real_index": {
                "schema": "ee.real_shape_cass.real_index.v1", "indexer": "real",
                "pinned_cass_version": "0.8.0", "cass_version": "0.8.0", "version_drift": False,
                "path_policy": "basename_cass_no_symlink", "data_dir": str(root),
                "corpus": str(root / "corpus"), "binary_sha256": _sha256_file(cass),
                "sessions": 2, "conversations": 2, "messages": 4, "hits": 1,
            },
            "corpus": {
                "manifest_schema": CORPUS_MANIFEST_SCHEMA,
                "judgments_schema": CORPUS_JUDGMENTS_SCHEMA,
                "seed": 43, "total_records": 4, "digest": "c" * 64,
                "digest_algorithm": "blake2b-256",
            },
            "grading": {
                "schema": CORPUS_GRADING_SCHEMA,
                "label_scope": "exact_equivalent_records",
                "identity_join": "stored_session_source_path",
            },
            "import": {"sessions": 2, "spans": 4, "admission": {"admitted": 3, "quarantined": 1}},
            "per_query": [{
                "id": name, "relevant_labels": [name], "relevant_label_count": 1,
                "distractor_labels": ["distractor"],
                "retrieved_relevant_label_count": 1, "search_top_labels": [[name]],
                "pack_relevant_labels": [name],
                "pack_items": [{
                    "labels": [name], "relevant_labels": [name], "classification": "relevant",
                    "locator": [f"{name}.jsonl", 1, 1],
                }],
            } for name in ("one", "two")],
            "metrics": {
                "pack_query_coverage": {"queries": 2, "relevant_queries": 2, "value": 1.0},
                "pack_exact_precision": {"value": 1.0},
                "equivalent_recall_at_5": {"mean": 1.0},
                "FAR": {"packed_items": 2, "relevant_items": 2, "distractor_items": 0, "value": 0.0},
            },
            "enforced_checks": {
                "enforced_count": 1, "failed_count": 0, "failures": [],
                "checks": [{"check": "test-corpus", "state": "enforce", "observed": 1, "passed": True}],
            },
        }
        auxiliary = {"corpus_min_spans": 4, "corpus_min_queries": 2, "corpus_checks": ["test-corpus"],
                     "corpus_cass_version": "0.8.0"}
        verify_static_receipt("EE_STATIC_QUALIFICATION=" + json.dumps(static), sha_a, ["Formatting", "Vision"])
        verify_corpus_receipt(corpus, populated, auxiliary, cand_repo)
        check("static and enforce-mode corpus receipts bind the candidate", True)
        log = "printf 'EE_STATIC_QUALIFICATION=" + json.dumps(static) + "'"
        try:
            verify_static_receipt(log, sha_a, ["Formatting", "Vision"])
        except ValueError:
            check("static receipt rejects an echoed producer command", True)
        else:
            check("static receipt rejects an echoed producer command", False)
        try:
            verify_corpus_receipt(dict(corpus, mode="report"), populated, auxiliary, cand_repo)
        except ValueError:
            check("corpus qualification rejects report mode", True)
        else:
            check("corpus qualification rejects report mode", False)

        def corpus_refused(name: str, forged: dict[str, Any]) -> None:
            try:
                verify_corpus_receipt(forged, populated, auxiliary, cand_repo)
            except (AttributeError, KeyError, TypeError, ValueError):
                check(name, True)
            else:
                check(name, False)

        unsupported_quality = copy.deepcopy(corpus)
        unsupported_quality["metrics"]["UTR"] = {"value": 1.0, "packed_chars": 5000}
        unsupported_quality["enforced_checks"]["checks"].append(
            dict(check="real_corpus_pack_usefulness_utr", state="enforce", passed=True, observed=1.0))
        unsupported_quality["enforced_checks"]["enforced_count"] += 1
        try:
            verify_corpus_receipt(unsupported_quality, populated, auxiliary, cand_repo)
        except ValueError as exc:
            check("standalone usefulness requires a bound candidate before replay",
                  "candidate executable or probe differs" in str(exc))
        else:
            check("standalone usefulness requires a bound candidate before replay", False)
        unsupported_slope = copy.deepcopy(corpus)
        unsupported_slope["metrics"]["WCS"] = {"slope": 0.0}
        unsupported_slope["enforced_checks"]["checks"].append(
            dict(check="real_corpus_wcs_slope", state="enforce", passed=True, observed=0.0))
        unsupported_slope["enforced_checks"]["enforced_count"] += 1
        corpus_refused("a supplied zero slope cannot replace three measured scales", unsupported_slope)

        corpus_refused("corpus qualification rejects original-only v1 receipts",
                       dict(corpus, schema="ee.real_corpus_probe.v1"))
        corpus_refused("corpus qualification rejects missing grading identity",
                       {key: value for key, value in corpus.items() if key != "grading"})
        corpus_refused("corpus qualification rejects missing CASS mode",
                       {key: value for key, value in corpus.items() if key != "cass_mode"})
        corpus_refused("emulator cannot establish release qualification", dict(corpus, cass_mode="emulator"))
        for field, value in (
            ("indexer", "emulator"), ("version_drift", True), ("cass_version", "9.0.0"),
            ("binary_sha256", "0" * 64), ("sessions", True), ("conversations", 1),
            ("messages", 0), ("hits", 0), ("data_dir", "other"), ("path_policy", None),
        ):
            forged = copy.deepcopy(corpus)
            forged["real_index"][field] = value
            corpus_refused(f"release rejects wrong real index {field}", forged)
        for field, value in (("sessions", 1), ("spans", 5), ("admission", {"admitted": 2, "quarantined": 1})):
            forged = copy.deepcopy(corpus)
            forged["import"][field] = value
            corpus_refused(f"release reconciles import {field}", forged)
        forged = copy.deepcopy(corpus)
        forged["enforced_checks"]["checks"].append({"check": "test-corpus", "state": "report"})
        corpus_refused("report-only duplicate cannot shadow a required check", forged)
        qualified = copy.deepcopy(corpus)
        qualified["metrics"]["retention"] = [
            {"write": i, "retained": min(i, 2), "seconds": 0.1, "generation": i + 1,
             "retained_generations": [i, i - 1][:min(i, 2)], "index_logical_bytes": 1024,
             "retained_logical_bytes": min(i, 2) * 1024}
            for i in range(1, 201)
        ]
        qualified["enforced_checks"]["checks"].append({
            "check": "real_corpus_retention", "state": "enforce", "passed": True,
            "observed": {"writes": 200, "peak": 2},
        })
        qualified["enforced_checks"]["enforced_count"] += 1
        def check_series(receipt, label, *, valid=False):
            try:
                verify_retention_samples(receipt["metrics"]["retention"],
                                         receipt["enforced_checks"]["checks"][-1]["observed"])
            except ValueError:
                check(label, not valid)
            else:
                check(label, valid)

        check_series(qualified, "200 advancing publications within the retained limit pass", valid=True)
        prefilled = copy.deepcopy(qualified)
        prefilled["metrics"]["retention"][0].update(
            retained=2, retained_generations=[1, 0], retained_logical_bytes=1536,
        )
        check_series(prefilled, "first write can displace an index with existing history", valid=True)
        prefilled["metrics"]["retention"][1]["retained_logical_bytes"] = 1024 + 1536
        check_series(prefilled, "second write cannot keep all bytes after dropping a generation")
        forged = copy.deepcopy(qualified)
        forged["metrics"]["retention"][1]["retained_logical_bytes"] += 1
        check_series(forged, "second write must preserve the sole baseline copy's size")
        for count in (0, 1):
            forged = copy.deepcopy(qualified)
            forged["metrics"]["retention"][-1].update(
                retained=count, retained_generations=[200][:count], retained_logical_bytes=count * 1024,
            )
            check_series(forged, f"last publication cannot drop to {count} rollback points")
        corpus_refused("retention summary alone cannot qualify without retained writes", qualified)
        forged = copy.deepcopy(qualified)
        forged["enforced_checks"]["checks"][-1]["observed"]["writes"] = 200.0
        check_series(forged, "retention rejects a non-integer observation")
        for key, value in (("write", 1), ("generation", 3), ("retained", 3), ("seconds", False),
                           ("retained_generations", [200, 198]), ("index_logical_bytes", True),
                           ("retained_logical_bytes", 0), ("retained_logical_bytes", 2049)):
            forged = copy.deepcopy(qualified)
            forged["metrics"]["retention"][-1][key] = value
            check_series(forged, f"retention rejects bad {key} despite a pass flag")
        qualified["metrics"]["retention"].pop()
        check_series(qualified, "retention refuses a truncated progression")
        measured = copy.deepcopy(corpus)
        for row, elapsed in zip(measured["per_query"], (0.1, 2.0)):
            row.update(pack_seconds=elapsed, search_top_10_labels=copy.deepcopy(row["search_top_labels"]))
        pap = {"precision": 1.0, "recall": 0.75, "polluted": 0}
        latency = dict(pack_p50_seconds=2.0, pack_max_seconds=2.0, cold_seconds=2.0, warm_seconds=0.4,
                       useful=True, process="fresh_cli_per_call", cache="first_then_repeat_no_eviction", units="seconds")
        times = [row["pack_seconds"] for row in measured["per_query"]]
        _verify_pack_times(latency, times)
        _verify_pack_latency(latency, dict(latency), 5000)
        _verify_proposal_quality(pap, dict(pap))
        check("reconciled per-query timing at the exact budget passes", True)
        for name, outcome in (("learn_quality", pap), ("latency", latency)):
            unsupported = copy.deepcopy(corpus)
            unsupported["metrics"]["PAP" if name == "learn_quality" else "TTFUC"] = outcome
            unsupported["enforced_checks"]["checks"].append(
                dict(check="real_corpus_" + name, state="enforce", passed=True, observed=outcome))
            unsupported["enforced_checks"]["enforced_count"] += 1
            corpus_refused(f"optional {name} cannot qualify from a summary alone", unsupported)
        for label, invalid in (
            ("missing timing", lambda: _verify_pack_times(latency, [None, 2.0])),
            ("wrong median", lambda: _verify_pack_times(latency, [0.1, 1.8])),
            ("wrong maximum", lambda: _verify_pack_times(dict(latency, pack_max_seconds=3), times)),
            ("different reported timing", lambda: _verify_pack_latency(latency, dict(latency, warm_seconds=0.1), 5000)),
            ("wrong scale", lambda: _verify_pack_latency(latency, latency, 4999)),
            ("boolean pollution", lambda: _verify_proposal_quality(pap, dict(pap, polluted=False))),
        ):
            try:
                invalid()
            except ValueError:
                check("release refuses " + label, True)
            else:
                check("release refuses " + label, False)
        for key, value in (("pack_p50_seconds", 2.00001), ("cold_seconds", 2.00001), ("warm_seconds", 0.40001),
                           ("warm_seconds", True), ("useful", False), ("units", "ms"), ("cache", "unknown"),
                           ("process", "daemon")):
            wrong = dict(latency, **{key: value})
            try:
                _verify_pack_latency(wrong, dict(wrong), 5000)
            except ValueError:
                check(f"release refuses {key}={value}", True)
            else:
                check(f"release refuses {key}={value}", False)
        measured["metrics"]["equivalent_recall_at_5"]["distractors_in_top5"] = 0
        digests = {name: _sha256_bytes(name.encode()) for name in (
            "ranked", "citations", "versions", "scores", "omissions", "candidates"
        )}
        counts = dict(source_count=1, restored_count=1, source_evidence=1, restored_evidence=1,
                      missing=0, added=0, first_rank_delta=None)
        search_digest = _sha256_bytes(b"search")
        unchanged = dict(missing=0, added=0, changed_revisions=0, transitions={},
                         unexpected_revisions=0, unexplained_transitions=0)
        phases = {
            "none.create": "completed", "none.verify": "verified", "none.restore": "completed",
            "none.inventory": "completed", "minimal.create": "completed", "minimal.verify": "degraded",
            "minimal.restore": "degraded", "minimal.inventory": "completed",
        }
        stores = ("source", "none", "minimal")
        original_counts = dict(admitted=3, quarantined=1, denied=0)
        measured["grading"]["supply"] = {"admission": {
            stage: dict(admitted=3, quarantined=1) for stage in ("pack", "search")}}
        reduced_counts = dict(admitted=3, quarantined=0, denied=1)
        inventory = dict(sourceSearch=original_counts, sourcePack=original_counts,
                         exportedSearch=original_counts, exportedPack=original_counts)
        for store in stores:
            phases[f"{store}.rebuild"] = "success"
            for query in ("one", "two"):
                phases[f"{store}.pack.{query}.1"] = phases[f"{store}.pack.{query}.2"] = None
                phases[f"{store}.search.{query}"] = "success"
        pack_receipt = dict(candidate_pool=96, pack_tokens=1600, recency_minute=29953654,
                            reference_time="blake3:b058869133a1f62a7e38dab54a43077ec3ef20f1cce9f86e915004e452e72496")
        measured["recovery"] = {
            "as_of": "2026-12-14T03:34:08.609+00:00",
            "operating_profile": "workstation", "candidate_pool": 96, "pack_tokens": 1600,
            "divergent": 0, "search_divergent": 0, "source_spans_checked": 4,
            "checked_evidence": {store: dict(pack=4, search=2) for store in stores},
            "commands": [dict(phase=phase, status=status, exit=0, seconds=0.1,
                              **(pack_receipt if ".pack." in phase else
                                 dict(operating_profile="workstation", profile_source="workspace_config")
                                 if ".search." in phase else {}))
                         for phase, status in phases.items()],
            "none": dict(export=unchanged, restore=unchanged, verify_issues=[], inventory=inventory),
            "minimal": dict(
                inventory=dict(inventory, exportedSearch=reduced_counts, exportedPack=reduced_counts),
                export=dict(unchanged, changed_revisions=1, transitions={
                    "pack.quarantined.denied": 1, "search.quarantined.denied": 1,
                }), restore=unchanged, verify_issues=["backup_evidence_admission_reduced"],
            ),
            "comparisons": [
                dict(counts, query_id=q, mode=mode, different=[], admitted_omission_ranks=[], source_digests=digests,
                     first_observed_difference=None, distinct_versions_lost=0, distinct_versions_gained=0,
                     missing_by_eligibility={group: dict(items=0, versioned=0)
                                             for group in ("withheld", "still_admitted", "non_evidence")},
                     required_concepts=dict(required=1, source=1, restored=1, lost=0, gained=0,
                                            lost_with_admitted_source_hit=0, lost_only_withheld_source_hits=0,
                                            concept_version_pairs_lost=0, concept_version_pairs_gained=0),
                     restored_digests=dict(digests), version_multiset_changed=False,
                     search=dict(counts, source_digest=search_digest, restored_digest=search_digest, shared=1,
                                 changed_scores=dict(lexicalScore=0, fastScore=0, relevanceScore=0, score=0)))
                for q in ("one", "two") for mode in ("none", "minimal")
            ],
        }
        for name, value in (
            ("pack_relevance_survival", {"pack_exact_precision": 1.0, "queries": 2, "relevant_queries": 2}),
            ("top5_no_distractors", 0),
        ):
            measured["enforced_checks"]["checks"].append({
                "check": "real_corpus_" + name, "state": "enforce", "passed": True, "observed": value,
            })
            measured["enforced_checks"]["enforced_count"] += 1
        verify_corpus_receipt(measured, populated, auxiliary, cand_repo)
        check("recovery and distractor witnesses agree", True)
        negative = copy.deepcopy(measured)
        recovery = negative["recovery"]
        for command in recovery["commands"]:
            if command["phase"].endswith(".search.two"):
                command["status"] = "no_results"
        for counts_checked in recovery["checked_evidence"].values():
            counts_checked["search"] = 1
        empty_digest = _judgment_digest([[], {}])
        for row in recovery["comparisons"]:
            if row["query_id"] == "two":
                row["search"].update(source_count=0, restored_count=0, shared=0, source_evidence=0,
                                     restored_evidence=0, source_digest=empty_digest, restored_digest=empty_digest)
        verify_corpus_receipt(negative, populated, auxiliary, cand_repo)
        check("negative search retained alongside a positive control", True)
        next(c for c in recovery["commands"] if c["phase"] == "source.search.two")["status"] = "success"
        corpus_refused("success cannot stand in for an empty search", negative)
        split = copy.deepcopy(measured)
        other = split["recovery"]["comparisons"][1]
        other["source_digests"] = other["restored_digests"] = dict(digests, ranked="e" * 64)
        corpus_refused("both recovery modes must use one source ranking", split)
        mismatched = copy.deepcopy(measured)
        for row in mismatched["recovery"]["comparisons"]:
            row["required_concepts"]["required"] = 2
        corpus_refused("recovery must use the measured query requirements", mismatched)
        unsupported = copy.deepcopy(measured)
        for row in unsupported["recovery"]["comparisons"]:
            if row["query_id"] == "one":
                row["source_evidence"] = row["restored_evidence"] = 0
        for totals in unsupported["recovery"]["checked_evidence"].values():
            totals["pack"] = 2
        corpus_refused("recovery cannot support a concept with no evidence", unsupported)
        for row in unsupported["recovery"]["comparisons"]:
            if row["query_id"] == "one":
                row["required_concepts"].update(source=0, restored=0)
        verify_corpus_receipt(unsupported, populated, auxiliary, cand_repo)
        check("a recovery query without support can have zero selected evidence", True)
        for label, path, value in (
            ("recovery drift", ("recovery", "divergent"), 1),
            ("missing recovery clock", ("recovery", "as_of"), None),
            ("invalid recovery clock", ("recovery", "as_of"), "not-an-instant"),
            ("naive recovery clock", ("recovery", "as_of"), "2026-12-14T03:34:08.609"),
            ("different millisecond", ("recovery", "as_of"), "2026-12-14T03:34:08.610+00:00"),
            ("wrong pack minute", ("recovery", "commands", 9, "recency_minute"), 29953655),
            ("float pack minute", ("recovery", "commands", 9, "recency_minute"), 29953654.0),
            ("missing repeat clock", ("recovery", "commands", 10, "reference_time"), None),
            ("different operating profile", ("recovery", "operating_profile"), "portable"),
            ("unbound candidate pool", ("recovery", "candidate_pool"), None),
            ("different token budget", ("recovery", "pack_tokens"), 800),
            ("capped first pack", ("recovery", "commands", 9, "candidate_pool"), 48),
            ("float repeat budget", ("recovery", "commands", 10, "pack_tokens"), 1600.0),
            ("missing search profile", ("recovery", "commands", 11, "operating_profile"), None),
            ("uncontrolled search profile", ("recovery", "commands", 11, "profile_source"), "host_probe"),
            ("unstable pack", ("recovery", "repeat_mismatch"), {"store": "source"}),
            ("search drift", ("recovery", "search_divergent"), 1),
            ("empty recovery", ("recovery", "comparisons"), []),
            ("duplicate mode", ("recovery", "comparisons", 1, "mode"), "none"),
            ("hidden pack drift", ("recovery", "comparisons", 0, "restored_digests", "ranked"), "f" * 64),
            ("hidden search drift", ("recovery", "comparisons", 1, "search", "restored_digest"), "e" * 64),
            ("hidden missing row", ("recovery", "comparisons", 0, "missing"), 1),
            ("hidden admitted loss", ("recovery", "comparisons", 0, "admitted_omission_ranks"), [1]),
            ("hidden withheld loss", ("recovery", "comparisons", 0, "missing_by_eligibility", "withheld", "items"), 1),
            ("lost required fact", ("recovery", "comparisons", 0, "required_concepts", "lost"), 1),
            ("boolean support", ("recovery", "comparisons", 0, "required_concepts", "restored"), True),
            ("mixed versions", ("recovery", "comparisons", 0, "required_concepts", "concept_version_pairs_gained"), 1),
            ("version loss", ("recovery", "comparisons", 0, "distinct_versions_lost"), 1),
            ("boolean version gain", ("recovery", "comparisons", 0, "distinct_versions_gained"), False),
            ("missed repeat evidence", ("recovery", "checked_evidence", "minimal", "pack"), 2),
            ("inflated search evidence", ("recovery", "checked_evidence", "source", "search"), 3),
            ("boolean evidence", ("recovery", "comparisons", 0, "source_evidence"), True),
            ("unverified hit", ("recovery", "comparisons", 0, "search", "restored_evidence"), 0),
            ("unrelated source inventory", ("grading", "supply", "admission", "search"), reduced_counts),
            ("unchecked source span", ("recovery", "source_spans_checked"), 3),
            ("missing positive control", ("recovery", "checked_evidence", "none", "pack"), 0),
            ("changed restore", ("recovery", "minimal", "restore", "changed_revisions"), 1),
            ("unexplained denial", ("recovery", "minimal", "export", "unexplained_transitions"), 1),
            ("wrong denial counts", ("recovery", "minimal", "export", "transitions"), {}),
            ("fabricated revision count", ("recovery", "minimal", "export", "changed_revisions"), 0),
            ("extra revisions", ("recovery", "minimal", "export", "changed_revisions"), 2),
            ("boolean revisions", ("recovery", "minimal", "export", "changed_revisions"), True),
            ("swapped source population", ("recovery", "minimal", "inventory", "sourceSearch"), reduced_counts),
            ("promoted evidence", ("recovery", "minimal", "inventory", "exportedPack"),
             dict(admitted=4, quarantined=0, denied=0)),
            ("unreported reduction", ("recovery", "minimal", "verify_issues"), []),
            ("hidden degraded verify", ("recovery", "commands", 5, "status"), "verified"),
            ("missing repeat", ("recovery", "commands"), measured["recovery"]["commands"][:-1]),
            ("duplicate command", ("recovery", "commands", 2, "phase"), "none.create"),
            ("failed command", ("recovery", "commands", 1, "exit"), 3),
            ("boolean exit", ("recovery", "commands", 1, "exit"), False),
            ("invalid duration", ("recovery", "commands", 0, "seconds"), float("nan")),
            ("inconsistent versions", ("recovery", "comparisons", 0, "version_multiset_changed"), True),
            ("hidden score delta", ("recovery", "comparisons", 0, "search", "changed_scores", "score"), 1),
            ("error code without prose", ("harness_error_code",), "recovery_selection_drift"),
            ("contradictory search ranks", ("per_query", 1, "search_top_10_labels"), [["distractor"]]),
            ("boolean distractors", ("enforced_checks", "checks", 2, "observed"), False),
            ("wrong precision", ("enforced_checks", "checks", 1, "observed", "pack_exact_precision"), 0),
            ("wrong coverage", ("enforced_checks", "checks", 1, "observed", "relevant_queries"), 1),
        ):
            forged = copy.deepcopy(measured)
            parent = forged
            for key in path[:-1]:
                parent = parent[key]
            parent[path[-1]] = value
            corpus_refused("release refuses " + label, forged)
        diluted = copy.deepcopy(measured)
        diluted["per_query"][0]["pack_items"].extend(
            {"labels": [], "relevant_labels": [], "classification": "unlabeled"} for _ in range(39)
        )
        diluted["metrics"]["FAR"]["packed_items"] = 41
        diluted["metrics"]["pack_exact_precision"]["value"] = round(2 / 41, 4)
        diluted["enforced_checks"]["checks"][1]["observed"]["pack_exact_precision"] = round(2 / 41, 4)
        verify_corpus_grading(diluted, auxiliary)
        corpus_refused("correctly reported precision below the release floor", diluted)
        hooks = {"spans": 5000, **{surface: dict(cold_seconds=1, warm_seconds=0.3,
                                               cold=dict(delivered=True), warm=dict(delivered=True))
                                    for surface in ("session_start_orient", "pre_edit_recall")}}
        state = {job: _sha256_bytes(job.encode()) for job in ("ingest", "retrieve", "pack", "learn", "maintain")}
        state.update(corpus["import"]["admission"])
        extra = {"real_corpus_hook_budget": hooks,
                 "real_corpus_recovered_state": {"authenticated": True, "before": state, "restored": dict(state)}}
        hook_import = dict(corpus["import"], spans=5000)
        verify_hook_and_recovery(extra, hook_import)
        check("both hook budgets and all five restored job digests agree", True)
        try:
            verify_hook_and_recovery(extra, corpus["import"])
        except ValueError:
            check("hook population matches the measured store", True)
        else:
            check("hook population matches the measured store", False)
        for label, path, value in (
            ("empty cold orient", ("real_corpus_hook_budget", "session_start_orient", "cold"), {}),
            ("empty repeat recall", ("real_corpus_hook_budget", "pre_edit_recall", "warm"), {"delivered": False}),
            ("slow cold orient", ("real_corpus_hook_budget", "session_start_orient", "cold_seconds"), 1.01),
            ("slow warm recall", ("real_corpus_hook_budget", "pre_edit_recall", "warm_seconds"), 0.31),
            ("restore admission drift", ("real_corpus_recovered_state", "restored", "admitted"), 0),
            ("different pack", ("real_corpus_recovered_state", "restored", "pack"), "f" * 64),
        ):
            altered = copy.deepcopy(extra)
            altered[path[0]][path[1]][path[2]] = value
            try:
                verify_hook_and_recovery(altered, hook_import)
            except ValueError:
                check(f"release refuses {label}", True)
            else:
                check(f"release refuses {label}", False)
        for field, value in (
            ("manifest_schema", "ee.real_shape_cass.manifest.v1"),
            ("judgments_schema", "ee.real_shape_cass.judgments.v1"),
            ("digest", ""), ("digest_algorithm", "sha256"),
            ("seed", True), ("total_records", 0),
        ):
            forged = copy.deepcopy(corpus)
            forged["corpus"][field] = value
            corpus_refused(f"corpus qualification rejects invalid fixture {field}", forged)
        forged = copy.deepcopy(corpus)
        forged["per_query"][1]["id"] = "one"
        corpus_refused("corpus qualification rejects duplicated query contributions", forged)
        forged = copy.deepcopy(corpus)
        forged["per_query"][0]["pack_relevant_labels"].append("one")
        corpus_refused("corpus qualification rejects repeated positive concepts", forged)
        forged = copy.deepcopy(corpus)
        forged["per_query"][0]["pack_items"] *= 10
        forged["metrics"]["FAR"].update({"packed_items": 11, "relevant_items": 11})
        corpus_refused("corpus qualification rejects duplicate item inflation", forged)
        forged = copy.deepcopy(corpus)
        forged["per_query"][1]["pack_relevant_labels"] = []
        forged["per_query"][1]["pack_items"] = []
        forged["metrics"]["FAR"].update({"packed_items": 1, "relevant_items": 1})
        corpus_refused("corpus qualification rejects unobserved query coverage", forged)
        forged = copy.deepcopy(corpus)
        forged["per_query"][0]["retrieved_relevant_label_count"] = 2
        corpus_refused("corpus qualification rejects an inflated retrieval numerator", forged)
        forged = copy.deepcopy(corpus)
        forged["per_query"][0]["pack_items"][0]["labels"] = ["unjudged"]
        corpus_refused("corpus qualification rejects unjudged pack relevance", forged)
        for metric, field in (
            ("pack_exact_precision", "value"), ("equivalent_recall_at_5", "mean"),
            ("pack_query_coverage", "value"), ("FAR", "relevant_items"),
        ):
            forged = copy.deepcopy(corpus)
            forged["metrics"][metric][field] = 0
            corpus_refused(f"corpus qualification recomputes {metric}.{field}", forged)
        reordered = copy.deepcopy(corpus)
        reordered["per_query"].reverse()
        verify_corpus_receipt(reordered, populated, auxiliary, cand_repo)
        check("exact-equivalent corpus acceptance is query-order independent", True)
        mixed = copy.deepcopy(corpus)
        mixed["per_query"][0]["pack_items"][0]["labels"].append("distractor")
        mixed["per_query"][0]["pack_items"][0]["classification"] = "distractor"
        mixed["metrics"]["FAR"].update({"distractor_items": 1, "value": 0.5})
        verify_corpus_receipt(mixed, populated, auxiliary, cand_repo)
        check("wide evidence counts both relevant and distractor concepts", True)
        mixed["per_query"][0]["pack_items"][0]["classification"] = "relevant"
        mixed["metrics"]["FAR"].update({"distractor_items": 0, "value": 0.0})
        corpus_refused("corpus qualification rejects hidden mixed-span distractors", mixed)

        odd = copy.deepcopy(corpus)
        third = copy.deepcopy(odd["per_query"][1])
        third["id"] = "three"
        third["pack_relevant_labels"] = []
        third["pack_items"] = []
        odd["per_query"].append(third)
        odd["metrics"]["pack_query_coverage"].update(
            {"queries": 3, "relevant_queries": 2, "value": round(2 / 3, 4)})
        verify_corpus_receipt(odd, populated, auxiliary, cand_repo)
        check("odd query counts require at least half the queries rounded up", True)
        odd["per_query"][1]["pack_relevant_labels"] = []
        odd["per_query"][1]["pack_items"] = []
        odd["metrics"]["pack_query_coverage"].update(
            {"relevant_queries": 1, "value": round(1 / 3, 4)})
        odd["metrics"]["FAR"].update({"packed_items": 1, "relevant_items": 1})
        corpus_refused("corpus qualification rejects rounded-down odd query coverage", odd)

        policy = {
            "schema": "ee.release_rch_policy.v1", "inventory": "cargo_manifest",
            "target_features": {"mcp_parity": "mcp", "networkx_differential": "differential-networkx"},
        }
        names = ["contracts", "mcp_parity", "networkx_differential", "newly_declared_test",
                 *sorted((TRACKER_CASES.keys() | REQUIRED_RUST_CASES.keys()) - {"bin-ee"})]
        config = {
            "package": {"autotests": False},
            "lib": {"name": "ee", "path": "src/lib.rs"},
            "bin": [{"name": "ee", "path": "src/main.rs"}],
            "features": {"default": ["graph"], "graph": [], "mcp": [], "differential-networkx": []},
            "test": [{"name": target, "path": f"tests/{target}.rs"} for target in names],
        }
        commands = required_rch_commands(policy, config)
        check("RCH inventory automatically requires every new test target",
              set(commands) == {"all-targets-check", "clippy", "lib", "bin-ee", "mcp-lib", *names})
        check("RCH requires a separate unfiltered CLI harness",
              commands["bin-ee"] == (["cargo", "test", "--locked", "--bin", "ee", "--", "--include-ignored"],
                                     "src/main.rs", False))
        check("RCH runs the ignored cases and the required feature profiles",
              all("--include-ignored" in argv for argv, target, _ in commands.values() if target)
              and commands["networkx_differential"][0][3:5] == ["--features", "differential-networkx"]
              and commands["mcp_parity"][0][3:5] == ["--features", "mcp"]
              and commands["e2e_graceful_degradation"][0][-2:] == ["--skip", "multiprocess_snapshot_writer_helper"])
        for label, altered_policy, altered_config in (
            ("auto-discovered targets", policy, dict(config, package={"autotests": True})),
            ("missing CLI", policy, dict(config, bin=[])),
            ("unreviewed second CLI", policy, dict(config, bin=[
                *config["bin"], {"name": "extra", "path": "src/bin/extra.rs"},
            ])),
            ("library in place of CLI", policy, dict(config, bin=[config["lib"]])),
            ("disabled CLI tests", policy, dict(config, bin=[dict(config["bin"][0], test=False)])),
            ("disabled library harness", policy, dict(config, lib=dict(config["lib"], harness=False))),
            ("test using CLI stage name", policy, dict(config, test=[
                *config["test"], {"name": "bin-ee", "path": "tests/collision.rs"},
            ])),
            ("duplicate name", policy, dict(config, test=config["test"] + [config["test"][0]])),
            ("orphan feature mapping", policy, dict(config, test=config["test"][2:])),
            ("disabled graph feature", policy, dict(config, features={"default": []})),
            ("obsolete subset policy", dict(policy, targets=["contracts"]), config),
            ("missing feature requirement", dict(policy, target_features={}), config),
            ("unknown test feature", policy, dict(config, test=[
                dict(config["test"][0], **{"required-features": ["missing"]}), *config["test"][1:],
            ])),
        ):
            try:
                required_rch_commands(altered_policy, altered_config)
            except ValueError:
                check("RCH refuses " + label, True)
            else:
                check("RCH refuses " + label, False)
        command, test_target, selective = commands["lib"]
        split_log = GREEN_LOG.splitlines(keepends=True)
        streams = []
        for kind, content in (("stderr", split_log[0]), ("stdout", "".join(split_log[1:]))):
            path = root / f"stage-{kind}.log"
            data = content.encode()
            path.write_bytes(data)
            streams.append({"kind": kind, "path": str(path), "attempt": "primary",
                            "sha256": _sha256_bytes(data), "bytes": len(data)})
        source = {"commit": sha_a, "tree": sha_b, "cargo_lock": "c" * 64, "franken_lock": "d" * 64}
        env = [f"EE_VERIFICATION_SOURCE_COMMIT={sha_a}", f"VERGEN_GIT_SHA={sha_a}",
               f"VERGEN_GIT_DESCRIBE=rch-verify-{sha_a}", "VERGEN_GIT_DIRTY=false"]

        def invocation(args, overrides=None):
            if overrides is None:
                overrides = env
            text = " ".join([*overrides, *args])
            return dict(command=args, command_text=text, command_hash=_sha256_bytes(text.encode()),
                        command_kind="cargo_test", remote_env=overrides)

        receipt = {
            "schema": "ee.rch.verify.v1", **invocation(command), "resolved_commit": sha_a,
            "status": "remote_pass", "source_materialization": "git_archive_with_pinned_franken_stack",
            "stderr_bytes": streams[0]["bytes"], "stdout_bytes": streams[1]["bytes"],
            "git_tree": sha_b, "verification_attribution": "pinned_franken_stack", "success": True,
            "exit_code": 0, "verdict": "passed", "timed_out": False, "remote_required": True,
            "would_offload": True, "remote_source_materialized": True, "worker_id": "worker-01",
            "artifacts": streams,
            "franken_stack": {
                "status": "pinned", "remote_source_verified": True, "cargo_lock_unchanged": True,
                "cargo_lock_hash": f"sha256:{source['cargo_lock']}", "lock_hash": f"sha256:{source['franken_lock']}",
            },
        }
        receipt_path = root / "rch-receipt.json"
        row = copy.deepcopy(populated["results"][0])
        row.update(receiptPath=str(receipt_path), filteredOut=0)

        def rch_problem(candidate_receipt):
            receipt_path.write_text(json.dumps(candidate_receipt), encoding="utf-8")
            row["receiptSha256"] = _sha256_file(receipt_path)
            try:
                verify_rch_stage(row, command, test_target, selective, source, cand_repo)
            except (KeyError, ValueError) as exc:
                return str(exc)
            return None

        check("retained RCH receipt reconciles source and test output", rch_problem(receipt) is None)
        for label, changed, expected in (
            ("negative status despite pass fields", {"status": "remote_failure"}, "remote pass"),
            ("blank worker", {"worker_id": " "}, "remote pass"),
            ("unverified source", {"source_materialization": "none"}, "remote pass"),
            ("different command kind", {"command_kind": "cargo_check"}, "command differs"),
            ("different recorded command", {"command_text": receipt["command_text"] + " --no-run"}, "command text"),
            ("stale command hash", {"command_hash": "0" * 64}, "command text"),
            ("missing source stamp", invocation(command, env[1:]), "build stamp"),
            ("duplicate build stamp", invocation(command, [*env, "VERGEN_GIT_DIRTY=true"]), "build stamp"),
            ("stale build SHA", invocation(command, [item.replace(sha_a, sha_b) for item in env]), "build stamp"),
            ("different stream total", {"stderr_bytes": 0}, "stream total"),
            ("unknown attempt", {"artifacts": [*streams, dict(streams[0], attempt="other")]}, "ambiguous"),
        ):
            check("RCH refuses " + label, expected in (rch_problem(dict(receipt, **changed)) or ""))
        # Only the retry actually ran tests. Reversing the two attempts
        # preserves every byte and digest but leaves no qualifying final run.
        primary = []
        for kind, content in (("stderr", b"transport unavailable\n"), ("stdout", b"")):
            path = root / f"primary-{kind}.log"
            path.write_bytes(content)
            primary.append(dict(kind=kind, attempt="primary", path=str(path),
                                sha256=_sha256_bytes(content), bytes=len(content)))
        retry = [dict(item, attempt="retry") for item in streams]
        both = dict(receipt, artifacts=[*primary, *retry],
                    stderr_bytes=primary[0]["bytes"] + receipt["stderr_bytes"])
        check("RCH reconciles both attempts", rch_problem(both) is None)
        swapped = [*streams, *(dict(item, attempt="retry") for item in primary)]
        check("RCH refuses earlier success with empty retry", "complete result" in (
            rch_problem(dict(both, artifacts=swapped)) or ""))
        for label, partial in (("primary", primary[1:] + retry), ("retry", primary + retry[:1])):
            check(f"RCH refuses incomplete {label}", "both terminal streams" in (
                rch_problem(dict(both, artifacts=partial)) or ""))
        # Keep lengths and digests valid so each refusal tests the transcript,
        # rather than a stale checksum on the synthetic fixture.
        def replace_stream(index, text):
            data = text.encode()
            stream = streams[index]
            pathlib.Path(stream["path"]).write_bytes(data)
            stream.update(sha256=_sha256_bytes(data), bytes=len(data))
            receipt[stream["kind"] + "_bytes"] = len(data)

        def replace_stdout(text):
            replace_stream(1, text)

        command, test_target, selective = commands["bin-ee"]
        receipt.update(invocation(command))
        row.update(stage="bin-ee", target=test_target)
        check("RCH refuses a library launch for the CLI", "libtest target" in (rch_problem(receipt) or ""))
        replace_stream(0, split_log[0].replace("src/lib.rs", "src/main.rs"))
        check("RCH refuses relabelled library tests for the CLI", "missing executed" in (rch_problem(receipt) or ""))
        cli_capsule = dict(populated, results=[row])
        cli_launch = split_log[0].replace("src/lib.rs", "src/main.rs")
        transcript = "".join(split_log[1:])
        log_path.write_text(cli_launch + transcript, encoding="utf-8")
        check("native log refuses relabelled library tests for the CLI",
              bool(verify_retained_test_counts(cli_capsule, cand_repo)))
        cli_log = transcript.replace("sample::first", "tests::explicit_machine_output_flag_detection_stops_at_separator")
        cli_log = cli_log.replace("sample::second", "tests::env_output_injection_preserves_explicit_renderer_precedence")
        replace_stdout(cli_log)
        check("RCH accepts distinct named CLI tests", rch_problem(receipt) is None)
        log_path.write_text(cli_launch + cli_log, encoding="utf-8")
        check("native log accepts distinct named CLI tests", not verify_retained_test_counts(cli_capsule, cand_repo))
        log_path.write_text(GREEN_LOG, encoding="utf-8")
        replace_stdout(transcript)

        command, test_target, selective = commands["contracts"]
        receipt.update(invocation(command))
        row.update(stage="contracts", target=test_target)
        launch = "     Running tests/contracts.rs (target/debug/deps/contracts-bbb)\n"
        replace_stream(0, launch)
        check("RCH accepts a matching contracts executable", rch_problem(receipt) is None)
        replace_stream(0, launch.replace("/contracts-bbb", "/pack_quality_contracts-bbb"))
        check("RCH rejects a substituted contracts executable", "test executable" in (rch_problem(receipt) or ""))
        command, test_target, selective = commands["lib"]
        receipt.update(invocation(command))
        row.update(stage="lib", target=test_target)
        replace_stream(0, split_log[0].replace("ee-aaa", "contracts-bbb"))
        check("RCH rejects a substituted library executable", "test executable" in (rch_problem(receipt) or ""))
        replace_stream(0, split_log[0])

        first = "test sample::first ... ok\n"
        for label, changed, expected in (
            ("summary only", split_log[1] + split_log[-1], "named executions"),
            ("duplicate success", transcript.replace("sample::first", "sample::second"), "named executions"),
            ("echoed success", transcript.replace(first, "echo " + first), "named executions"),
            ("success before announcement", first + transcript.replace(first, ""), "named executions"),
            ("success after summary", transcript.replace(first, "") + first, "named executions"),
            ("contradictory failure", transcript.replace(first, first + "test sample::extra ... FAILED\n"),
             "non-passing case"),
            ("contradictory ignore", transcript.replace(first, first + "test sample::extra ... ignored\n"),
             "non-passing case"),
            ("extra summary fields", transcript.replace("filtered out", "filtered out; 1 failed"),
             "selection counts"),
            ("missing filter count", transcript.replace("; 0 filtered out", ""), "selection counts"),
            ("nonzero measured", transcript.replace("0 measured", "1 measured"), "selection counts"),
        ):
            replace_stdout(changed)
            check(f"RCH refuses {label}", expected in (rch_problem(receipt) or ""))
            log_path.write_text(split_log[0] + changed, encoding="utf-8")
            check(f"native log refuses {label}", bool(verify_retained_test_counts(populated, cand_repo)))
        log_path.write_text(GREEN_LOG, encoding="utf-8")
        command, test_target, selective = commands["mcp-lib"]
        receipt.update(invocation(command))
        row.update(stage="mcp-lib", filteredOut=10)
        mcp_log = transcript.replace("0 filtered out", "10 filtered out").replace("sample::", "mcp::")
        replace_stdout(mcp_log)
        check("RCH accepts named MCP executions", rch_problem(receipt) is None)
        mcp_capsule = dict(populated, results=[row])
        log_path.write_text(split_log[0] + mcp_log, encoding="utf-8")
        check("native log accepts declared MCP filter", not verify_retained_test_counts(mcp_capsule, cand_repo))
        del row["filteredOut"]
        check("native log requires the MCP reduction to be recorded",
              bool(verify_retained_test_counts(mcp_capsule, cand_repo)))
        row["filteredOut"] = 10
        replace_stdout(mcp_log.replace("mcp::first", "other_mcp::first"))
        check("RCH refuses unrelated MCP names", "module filter" in (rch_problem(receipt) or ""))
        log_path.write_text(split_log[0] + mcp_log.replace("mcp::first", "other_mcp::first"), encoding="utf-8")
        check("native log refuses unrelated MCP names", bool(verify_retained_test_counts(mcp_capsule, cand_repo)))
        log_path.write_text(GREEN_LOG, encoding="utf-8")
        command, test_target, selective = commands["lib"]
        receipt.update(invocation(command))
        replace_stdout(transcript)
        row.update(stage="lib", filteredOut=False)
        check("RCH refuses boolean filtered count", "selection policy" in (rch_problem(receipt) or ""))
        row["filteredOut"] = 0
        for stage in sorted(TRACKER_CASES.keys() | REQUIRED_RUST_CASES.keys()):
            row["stage"] = stage
            check(f"RCH requires a named execution for {stage}",
                  "missing executed Rust case" in (rch_problem(receipt) or ""))
        row["stage"] = "lib"
        bad_command = dict(receipt, command=[*command, "--no-run"])
        check("RCH policy rejects a compile-only test invocation", "command differs" in (rch_problem(bad_command) or ""))
        timed_out = dict(receipt, timed_out=True)
        check("RCH policy rejects timeout despite pass fields", "remote pass" in (rch_problem(timed_out) or ""))
        pathlib.Path(streams[1]["path"]).write_text("forged output\n", encoding="utf-8")
        check("RCH policy rejects replaced terminal output", "SHA-256 mismatch" in (rch_problem(receipt) or ""))

        # Native release receipts bind the archive member bytes and every
        # named check in the retained receipt.
        archive = root / "ee-x86_64-unknown-linux-gnu.tar.xz"
        probe_path = root / "release-probe-x86_64-unknown-linux-gnu.json"
        with tarfile.open(archive, mode="w:xz") as output:
            output.add(bin_path, arcname="ee")
        probe = {
            "schema": RELEASE_PROBE_SCHEMA,
            "inventory": "ee.native_release_checks.v1",
            "verdict": "pass",
            "failed": [],
            "archive": {"sha256": _sha256_file(archive)},
            "binary": {
                "gitCommit": sha_a,
                "gitDirty": False,
                "version": "0.19.0",
                "targetTriple": "x86_64-unknown-linux-gnu",
                "sha256": _sha256_file(bin_path),
            },
            "checks": [
                {
                    "id": check_id, "kind": kind, "pass": True,
                    "observed": "embed_backend=neural_local" if kind == "precondition" else "ok",
                }
                for check_id, kind in RELEASE_PROBE_CHECKS.items()
            ],
        }
        reviewed = dict.fromkeys((
            "walking_skeleton", "search_deterministic_parallel", "pack_deterministic_parallel",
            "ask_direct_hit", "rule_searchable", "rule_packs_beside_source",
            "unrelated_query_abstains", "status_doctor_agree", "model_missing_fallback",
            "model_receipt_fresh", "learn_loop_applies", "concurrent_writes_intact",
            "target_triple_matches", "pack_near_tie_determinism",
        ), "check")
        reviewed["neural_backend_active"] = "precondition"
        check("reviewed 15 native checks and kinds", reviewed == RELEASE_PROBE_CHECKS)
        evidence = probe_path.with_suffix(".near-tie")
        near = next(row for row in probe["checks"] if row["id"] == "pack_near_tie_determinism")
        near["observed"] = _near_tie_test_captures(evidence, probe["binary"])
        events = [json.loads(line) for line in (evidence / "events.jsonl").read_text().splitlines()]
        # The positive fixture deliberately repeats identical response bytes.
        # Vary only the process or command evidence, leaving all judgments intact.
        for label, expected in (
            ("missing-terminal", "terminal near-tie assertion"),
            ("reused-process", "repeated process"),
            ("wrong-end", "process mismatch"),
            ("wrong-search", "unexpected command for hybrid-search"),
            ("wrong-expiry", "unexpected command for instant-before-expiry"),
        ):
            changed_events = copy.deepcopy(events)
            if label == "missing-terminal":
                changed_events.pop()
            first = next(row["fields"]["pid"] for row in changed_events
                         if row["fields"]["label"] == "instant-live-0")
            for row in changed_events:
                name = row["fields"]["label"]
                if name == "instant-live-1" and (label == "reused-process"
                        or (label == "wrong-end" and row["kind"] == "command_end")):
                    row["fields"]["pid"] = first
                if row["kind"] == "command_start" and (
                        (label == "wrong-search" and name == "hybrid-search")
                        or (label == "wrong-expiry" and name == "instant-before-expiry")):
                    row["args"][-1] = "changed"
            variant = shutil.copytree(evidence, root / label, ignore=shutil.ignore_patterns("events.jsonl"))
            (variant / "events.jsonl").write_text(
                "".join(json.dumps(row) + "\n" for row in changed_events), encoding="utf-8")
            try:
                validate_native_probe(json.dumps(probe).encode(), variant)
            except ValueError as exc:
                check(f"near-tie refuses {label}", expected in str(exc))
            else:
                check(f"near-tie refuses {label}", False)
        for label, replacement, expected in (
            ("omitted", [], "omitted mandatory checks"),
            ("duplicate", [near, near], "unknown or duplicate"),
            ("unknown", [dict(near, id="unreviewed")], "unknown or duplicate"),
            ("wrong kind", [dict(near, kind="precondition")], "did not pass"),
            ("failed", [dict(near, **{"pass": False})], "did not pass"),
            ("empty observation", [dict(near, observed=" ")], "did not retain"),
            ("invented result", [dict(near, observed='{"pass":true}')], "does not match"),
        ):
            changed = dict(probe, checks=[row for row in probe["checks"] if row is not near] + replacement)
            try:
                validate_native_probe(json.dumps(changed).encode(), evidence)
            except ValueError as exc:
                check(f"near-tie refuses {label}", expected in str(exc))
            else:
                check(f"near-tie refuses {label}", False)
        probe_path.write_text(json.dumps(probe), encoding="utf-8")
        bound_manifest = copy.deepcopy(manifest)
        bound_manifest["binaries"][0].update(archivePath=str(archive), probePath=str(probe_path))
        bound = populate_candidate_capsule(bound_manifest, repo_root=cand_repo)
        check("native archive and receipt bind during population", not verify_capsule(bound, sha_a))
        lost_digest = copy.deepcopy(bound)
        lost_digest["binaries"][0].pop("nearTieEventsSha256")
        lost_digest["capsuleHash"] = compute_capsule_hash(lost_digest)
        check("native probe cannot lose the repeated capture binding",
              "native probe binding missing nearTieEventsSha256" in verify_capsule(lost_digest, sha_a))
        check("native staging validates exact bytes", not verify_release_artifact(bound, archive, probe_path, "0.19.0"))
        check("staging refuses an unbound capsule", bool(verify_release_artifact(populated, archive, probe_path, "0.19.0")))
        check("staging refuses wrong operator version", bool(verify_release_artifact(bound, archive, probe_path, "0.19.1")))
        win_bin = root / "ee.exe"
        win_bin.write_bytes(b"compile-only control bytes")
        win_target = "x86_64-pc-windows-msvc"
        win_archive = root / f"ee-{win_target}.tar.xz"
        with tarfile.open(win_archive, mode="w:xz") as output:
            output.add(win_bin, arcname="ee.exe")
        bound_manifest["binaries"].append({
            "path": str(win_bin), "archivePath": str(win_archive), "target": win_target, "version": "0.19.0",
        })
        # Use the actual target inventory. Give every native target a distinct
        # executable, archive, receipt and fully replayable command history.
        artifact_policy = tomllib.loads((REPO / "scripts/verify-budget.toml").read_text())["release_artifacts"]
        native_targets = {
            "aarch64-apple-darwin", "x86_64-apple-darwin", "aarch64-unknown-linux-gnu",
            "x86_64-unknown-linux-gnu", "x86_64-unknown-linux-musl",
        }
        check("reviewed five native targets and one Windows packaging target",
              set(artifact_policy["native"]) == native_targets and set(artifact_policy["compile_only"]) == {win_target})
        for target in sorted(native_targets - {probe["binary"]["targetTriple"]}):
            executable = root / f"candidate-{target}"
            executable.write_bytes(target.encode())
            path = root / f"ee-{target}.tar.xz"
            with tarfile.open(path, mode="w:xz") as output:
                output.add(executable, arcname="ee")
            receipt_path = root / f"release-probe-{target}.json"
            receipt = copy.deepcopy(probe)
            receipt["binary"].update(targetTriple=target, sha256=_sha256_file(executable))
            receipt["archive"]["sha256"] = _sha256_file(path)
            stage = next(row for row in receipt["checks"] if row["id"] == "pack_near_tie_determinism")
            stage["observed"] = _near_tie_test_captures(receipt_path.with_suffix(".near-tie"), receipt["binary"])
            receipt_path.write_text(json.dumps(receipt), encoding="utf-8")
            bound_manifest["binaries"].append({
                "path": str(executable), "archivePath": str(path), "probePath": str(receipt_path),
                "target": target, "version": "0.19.0",
            })
        dsr_manifest = {
            "schema_version": "1.0.0", "tool": "ee", "version": "v0.19.0",
            "source": {"git_sha": sha_a}, "status": "success", "publishable": True,
            "build_purpose": "release", "artifacts": [],
        }
        for entry in bound_manifest["binaries"]:
            path = pathlib.Path(entry["archivePath"])
            dsr_manifest["artifacts"].append({
                "name": path.name, "target_triple": entry["target"], "archive_format": "tar.xz",
                "size_bytes": path.stat().st_size, "sha256": _sha256_file(path),
            })
        dsr_path = root / "dsr.json"
        dsr_path.write_text(json.dumps(dsr_manifest), encoding="utf-8")
        bound_manifest["dsrManifestPath"] = str(dsr_path)
        release = populate_candidate_capsule(bound_manifest, repo_root=cand_repo)
        check("six-target capsule validates with retained stage log and manifest digest",
              not verify_capsule(release, sha_a, verify_logs=True, repo_root=cand_repo)
              and release["runIdentifiers"].get("dsrManifestSha256") == _sha256_file(dsr_path))

        def staging(*, cap=release, build=dsr_manifest, policy=artifact_policy, directory=root):
            return "\n".join(verify_dsr_artifacts(cap, build, policy, directory, "0.19.0"))

        check("DSR staging replays five probes and verifies compiled Windows bytes", not staging())
        check("DSR staging rejects a partial build",
              "completed release build" in staging(build=dict(dsr_manifest, status="partial")))
        check("DSR staging rejects omitted capsule target", "exactly one binary" in staging(cap=bound))
        check("DSR staging rejects unknown policy revision",
              "required release target policy" in staging(policy=dict(artifact_policy, schema="unknown")))
        check("DSR staging rejects reassigned compile-only role", "unsupported" in staging(
            policy=dict(artifact_policy, compile_only={"x86_64-unknown-linux-musl": "no probe"})))
        targets = artifact_policy["native"]
        check("DSR staging rejects duplicate target",
              "duplicate target" in staging(policy=dict(artifact_policy, native=[*targets[:-1], targets[0]])))
        artifacts = dsr_manifest["artifacts"]
        win_record = next(row for row in artifacts if row["target_triple"] == win_target)
        for label, records, expected in (
            ("missing Windows row", [row for row in artifacts if row is not win_record], "missing candidate archives"),
            ("duplicate Windows row", [*artifacts, win_record], "duplicate records"),
            ("extra archive", [*artifacts, dict(win_record, name="ee-other.tar.xz")], "unexpected archive"),
        ):
            check(f"DSR staging rejects {label}", expected in staging(build=dict(dsr_manifest, artifacts=records)))
        for field, value in (("target_triple", "x86_64-unknown-linux-gnu"), ("target_triple", None),
                             ("size_bytes", 0), ("sha256", "0" * 64)):
            records = [dict(row, **{field: value}) if row is win_record else row for row in artifacts]
            check(f"DSR staging rejects wrong Windows {field}",
                  f"archive binding for {win_target}" in staging(build=dict(dsr_manifest, artifacts=records)))
        changed = copy.deepcopy(release)
        windows = next(row for row in changed["binaries"] if row["target"] == win_target)
        windows["sha256"] = "0" * 64
        check("DSR staging rehashes ee.exe", "compiled executable SHA-256 differs" in staging(cap=changed))
        windows.update(sha256=_sha256_file(win_bin), probeSha256="a" * 64, nearTieEventsSha256="b" * 64)
        check("DSR staging rejects Windows native claim", "cannot claim native evidence" in staging(cap=changed))
        subset = root / "partial-stage"
        subset.mkdir()
        for target in native_targets:
            name = f"ee-{target}.tar.xz"
            shutil.copyfile(root / name, subset / name)
        check("DSR staging requires Windows archive", f"missing=['{win_archive.name}']" in staging(directory=subset))
        without_stage = dict(probe, checks=[row for row in probe["checks"] if row is not near])
        probe_path.write_text(json.dumps(without_stage), encoding="utf-8")
        check("DSR staging requires native near-tie evidence",
              "omitted mandatory checks: ['pack_near_tie_determinism']" in staging())
        probe_path.write_text(json.dumps(probe), encoding="utf-8")
        (root / f"release-probe-{win_target}.json").write_text(json.dumps(probe), encoding="utf-8")
        check("DSR staging rejects stray Windows probe", "unexpected native evidence" in staging())
        for name, change in (
            ("failed check", lambda receipt: receipt["checks"][0].update({"pass": False})),
            ("unobserved backend", lambda receipt: receipt["checks"][0].update(observed="embed_backend=hash_fallback")),
            ("duplicate check", lambda receipt: receipt["checks"].append(receipt["checks"][0])),
            ("absent check", lambda receipt: receipt["checks"].pop()),
            ("null dirty bit", lambda receipt: receipt["binary"].update(gitDirty=None)),
            ("wrong executable digest", lambda receipt: receipt["binary"].update(sha256="0" * 64)),
        ):
            broken = copy.deepcopy(probe)
            change(broken)
            probe_path.write_text(json.dumps(broken), encoding="utf-8")
            check(f"native staging refuses {name}", bool(verify_release_artifact(bound, archive, probe_path, "0.19.0")))
        probe_path.write_text(json.dumps(probe, indent=2), encoding="utf-8")
        check("native staging detects changed probe bytes", verify_release_artifact(bound, archive, probe_path, "0.19.0") == [
            "candidate capsule probeSha256 does not bind the staged evidence"
        ])
        with tarfile.open(archive, mode="w:xz") as output:
            output.add(probe_path, arcname="ee")
        probe["archive"]["sha256"] = _sha256_file(archive)
        probe_path.write_text(json.dumps(probe), encoding="utf-8")
        check("staging rehashes the archive member", verify_release_artifact(bound, archive, probe_path, "0.19.0") == [
            "archived executable SHA-256 differs from probe or candidate binary"
        ])

        # Negative verification controls:
        check(
            "verify_capsule refuses unpopulated skeleton",
            bool(verify_capsule(capsule, sha_a, repo_root=cand_repo)),
        )
        check(
            "verify_capsule refuses wrong expected SHA",
            bool(verify_capsule(populated, sha_b, expected_binary=bin_path, repo_root=cand_repo)),
        )
        tampered = copy.deepcopy(populated)
        tampered["results"][0]["workerHost"] = "worker-99"
        check(
            "verify_capsule detects capsule tampering via capsuleHash",
            bool(verify_capsule(tampered, sha_a, expected_binary=bin_path, repo_root=cand_repo)),
        )
        other_bin = root / "other-ee"
        other_bin.write_bytes(b"different-binary")
        check(
            "verify_capsule rejects mismatched expected binary",
            bool(verify_capsule(populated, sha_a, expected_binary=other_bin, repo_root=cand_repo)),
        )
        dirty_manifest = copy.deepcopy(manifest)
        dirty_manifest["dirty"] = 1
        dirty_cand = populate_candidate_capsule(dirty_manifest, repo_root=cand_repo)
        check(
            "populate_candidate forces populated=false on dirty tree",
            dirty_cand["completeness"]["populated"] is False,
        )
        missing_stage_manifest = copy.deepcopy(manifest)
        missing_stage_manifest["requiredStages"] = ["lib", "contracts"]
        missing_stage_cand = populate_candidate_capsule(missing_stage_manifest, repo_root=cand_repo)
        check(
            "populate_candidate forces populated=false when mandatory stage missing",
            missing_stage_cand["completeness"]["populated"] is False,
        )

        # Fresh-Eyes Pass 1 (.76) hardened negative controls:
        zero_test_manifest = copy.deepcopy(manifest)
        zero_test_manifest["stages"][0].pop("announced", None)
        zero_test_manifest["stages"][0].pop("executed", None)
        zero_test_cand = populate_candidate_capsule(zero_test_manifest, repo_root=cand_repo)
        check(
            "populate_candidate forces populated=false when logicalTests == 0",
            zero_test_cand["completeness"]["populated"] is False,
        )

        dup_stage_manifest = copy.deepcopy(manifest)
        dup_stage_manifest["stages"].append(copy.deepcopy(manifest["stages"][0]))
        dup_stage_cand = populate_candidate_capsule(dup_stage_manifest, repo_root=cand_repo)
        check(
            "populate_candidate forces populated=false on duplicate stage names",
            dup_stage_cand["completeness"]["populated"] is False,
        )

        traversal_manifest = copy.deepcopy(manifest)
        traversal_manifest["evidencePaths"] = ["../escape.txt"]
        traversal_cand = populate_candidate_capsule(traversal_manifest, repo_root=cand_repo)
        check(
            "populate_candidate rejects .. traversal in evidencePaths",
            traversal_cand["completeness"]["populated"] is False,
        )

        bool_exit_manifest = copy.deepcopy(manifest)
        bool_exit_manifest["stages"][0]["exitCode"] = False
        bool_exit_cand = populate_candidate_capsule(bool_exit_manifest, repo_root=cand_repo)
        check(
            "populate_candidate rejects bool exitCode=False",
            bool_exit_cand["completeness"]["populated"] is False,
        )

        zero_tests_cap = copy.deepcopy(populated)
        zero_tests_cap["testInventory"] = {"logicalTests": 0, "shards": []}
        zero_tests_cap["results"][0]["announced"] = None
        zero_tests_cap["results"][0]["executed"] = None
        zero_tests_cap["capsuleHash"] = compute_capsule_hash(zero_tests_cap)
        check(
            "verify_capsule rejects logicalTests == 0",
            bool(verify_capsule(zero_tests_cap, sha_a, expected_binary=bin_path, repo_root=cand_repo)),
        )

        shard_sum_cap = copy.deepcopy(populated)
        shard_sum_cap["testInventory"]["logicalTests"] = 99
        shard_sum_cap["capsuleHash"] = compute_capsule_hash(shard_sum_cap)
        check(
            "verify_capsule rejects shard sum != logicalTests",
            bool(verify_capsule(shard_sum_cap, sha_a, expected_binary=bin_path, repo_root=cand_repo)),
        )

        dup_stage_cap = copy.deepcopy(populated)
        dup_stage_cap["results"].append(copy.deepcopy(populated["results"][0]))
        dup_stage_cap["capsuleHash"] = compute_capsule_hash(dup_stage_cap)
        check(
            "verify_capsule rejects duplicate stage names",
            bool(verify_capsule(dup_stage_cap, sha_a, expected_binary=bin_path, repo_root=cand_repo)),
        )

        null_log_cap = copy.deepcopy(populated)
        null_log_cap["results"][0]["logPath"] = None
        null_log_cap["results"][0]["logSha256"] = None
        null_log_cap["capsuleHash"] = compute_capsule_hash(null_log_cap)
        check(
            "verify_capsule rejects logPath=null under --verify-logs",
            bool(verify_capsule(null_log_cap, sha_a, expected_binary=bin_path, verify_logs=True, repo_root=cand_repo)),
        )

        ignored_cap = copy.deepcopy(populated)
        ignored_cap["results"][0]["ignored"] = 2
        ignored_cap["capsuleHash"] = compute_capsule_hash(ignored_cap)
        check(
            "verify_capsule rejects unapproved ignored > 0",
            bool(verify_capsule(ignored_cap, sha_a, expected_binary=bin_path, repo_root=cand_repo)),
        )
        check(
            "verify_capsule allows approved ignored stage when explicitly listed",
            not verify_capsule(
                ignored_cap,
                sha_a,
                expected_binary=bin_path,
                repo_root=cand_repo,
                approved_ignored_stages={"lib"},
            ),
        )

        bad_dt_cap = copy.deepcopy(populated)
        bad_dt_cap["generatedAt"] = "2026-11-21"
        check("validate() rejects date-only generatedAt", bool(validate(bad_dt_cap)))
        bad_dt_cap["generatedAt"] = "2026-11-21T00:00:00"
        check("validate() rejects naive generatedAt without timezone", bool(validate(bad_dt_cap)))

        nan_cap = copy.deepcopy(populated)
        nan_cap["performance"]["samples"] = [{"metric": "x", "value": float("nan"), "unit": "ms"}]
        check("validate() rejects NaN sample values", bool(validate(nan_cap)))

        malformed_manifest = root / "malformed.json"
        malformed_manifest.write_text("{bad json", encoding="utf-8")
        proc_bad = subprocess.run(
            [
                sys.executable,
                str(pathlib.Path(__file__).resolve()),
                "--populate-candidate",
                "--candidate-manifest",
                str(malformed_manifest),
            ],
            capture_output=True,
            text=True,
            timeout=30,
        )
        check("CLI --populate-candidate rejects malformed JSON cleanly", proc_bad.returncode != 0)
        list_manifest = root / "list.json"
        list_manifest.write_text("[1, 2, 3]", encoding="utf-8")
        proc_list = subprocess.run(
            [
                sys.executable,
                str(pathlib.Path(__file__).resolve()),
                "--populate-candidate",
                "--candidate-manifest",
                str(list_manifest),
            ],
            capture_output=True,
            text=True,
            timeout=30,
        )
        check("CLI --populate-candidate rejects non-object manifest cleanly", proc_list.returncode != 0)

        malformed_fields_cap = populate_candidate_capsule(
            {
                "base": sha_a,
                "dirty": "not-an-int",
                "stages": "not-a-list",
                "binaries": {"path": "x"},
                "evidencePaths": [123, "nonexistent.txt"],
                "requiredStages": "lib",
                "approvedIgnoredStages": 42,
            },
            repo_root=cand_repo,
        )
        check(
            "populate_candidate_capsule rejects malformed field types cleanly without traceback",
            malformed_fields_cap["completeness"]["populated"] is False
            and not validate(malformed_fields_cap)
            and len(malformed_fields_cap["completeness"]["unestablished"]) >= 5,
        )

    if failures:
        print(f"[emit-proof-capsule] SELF-TEST FAILED: {failures} arm(s)")
        return 1
    print("[emit-proof-capsule] self-test: all arms passed")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(add_help=True)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--populate-candidate", action="store_true")
    parser.add_argument("--candidate-manifest")
    parser.add_argument("--verify-capsule")
    parser.add_argument("--expected-sha")
    parser.add_argument("--expected-binary")
    parser.add_argument("--release-archive", type=pathlib.Path)
    parser.add_argument("--release-probe", type=pathlib.Path)
    parser.add_argument("--expected-version")
    parser.add_argument("--dsr-manifest", type=pathlib.Path)
    parser.add_argument("--staging-dir", type=pathlib.Path)
    parser.add_argument("--verify-logs", action="store_true")
    parser.add_argument("--verify-rch-policy", action="store_true")
    parser.add_argument("--repo-root")
    parser.add_argument("--log")
    parser.add_argument("--base", default="unknown")
    parser.add_argument("--dirty", type=int, default=0)
    parser.add_argument("--host")
    parser.add_argument("--run-exit", type=int, default=0)
    parser.add_argument("--command", default="")
    parser.add_argument("--out")
    args = parser.parse_args()

    repo_root = pathlib.Path(args.repo_root).resolve() if args.repo_root else REPO
    artifact_args = (args.release_archive, args.release_probe, args.expected_version)
    dsr_args = (args.dsr_manifest, args.staging_dir, args.expected_version)
    artifact_check = args.release_archive is not None or args.release_probe is not None
    dsr_check = args.dsr_manifest is not None or args.staging_dir is not None
    if artifact_check and (not args.verify_capsule or not all(artifact_args) or dsr_check):
        parser.error("--release-archive, --release-probe and --expected-version require one another and --verify-capsule")
    if dsr_check and (args.self_test or args.populate_candidate):
        parser.error("DSR staging verification cannot be combined with another mode")
    if dsr_check and (not args.verify_capsule or not all(dsr_args)):
        parser.error("--dsr-manifest, --staging-dir and --expected-version require one another and --verify-capsule")
    if args.expected_version and not (artifact_check or dsr_check):
        parser.error("--expected-version requires archive or DSR staging verification")
    if args.verify_rch_policy and not args.verify_capsule:
        parser.error("--verify-rch-policy requires --verify-capsule")

    if args.self_test:
        return self_test()

    if args.verify_capsule:
        if not args.expected_sha:
            print("[emit-proof-capsule] --verify-capsule requires --expected-sha", file=sys.stderr)
            print("EE_CAPSULE_RC=1")
            return 1
        cap_path = pathlib.Path(args.verify_capsule)
        if not cap_path.is_file():
            print(f"[emit-proof-capsule] capsule not found: {cap_path}", file=sys.stderr)
            print("EE_CAPSULE_RC=1")
            return 1
        try:
            capsule = json.loads(
                cap_path.read_text(encoding="utf-8"),
                parse_constant=_reject_json_constant,
                object_pairs_hook=_unique_json_object,
            )
        except Exception as exc:
            print(f"[emit-proof-capsule] invalid capsule JSON: {exc}", file=sys.stderr)
            print("EE_CAPSULE_RC=1")
            return 1
        if not isinstance(capsule, dict):
            print("[emit-proof-capsule] capsule root must be a JSON object", file=sys.stderr)
            print("EE_CAPSULE_RC=1")
            return 1
        exp_bin = pathlib.Path(args.expected_binary) if args.expected_binary else None
        problems = verify_capsule(
            capsule,
            args.expected_sha,
            expected_binary=exp_bin,
            verify_logs=args.verify_logs or artifact_check or dsr_check,
            repo_root=repo_root,
        )
        if not problems and (artifact_check or dsr_check):
            problems = verify_candidate_tree(capsule, repo_root, args.expected_version)
            if not problems:
                problems = verify_retained_test_counts(capsule, repo_root)
            if not problems and artifact_check:
                problems = verify_release_artifact(capsule, *artifact_args)
        if not problems and (args.verify_rch_policy or dsr_check):
            problems = verify_release_rch_policy(capsule, repo_root)
        if not problems and dsr_check:
            problems = verify_auxiliary_stages(capsule, repo_root)
        if not problems and dsr_check:
            problems = verify_dsr_staging(capsule, *dsr_args, repo_root)
        if problems:
            for prob in problems:
                print(f"[emit-proof-capsule] VERIFY FAILED: {prob}", file=sys.stderr)
            print("EE_CAPSULE_RC=1")
            return 1
        print(
            f"[emit-proof-capsule] verified {cap_path} sha={capsule['source']['commit']} "
            f"stages={len(capsule['results'])} hash={capsule['capsuleHash']}"
        )
        print("EE_CAPSULE_RC=0")
        return 0

    if args.populate_candidate:
        if not args.candidate_manifest:
            print(
                "[emit-proof-capsule] --populate-candidate requires --candidate-manifest",
                file=sys.stderr,
            )
            return 1
        manifest_path = pathlib.Path(args.candidate_manifest)
        if not manifest_path.is_file():
            print(
                f"[emit-proof-capsule] candidate manifest not found: {manifest_path}",
                file=sys.stderr,
            )
            return 1
        try:
            manifest_data = json.loads(
                manifest_path.read_text(encoding="utf-8"),
                parse_constant=_reject_json_constant,
            )
        except Exception as exc:
            print(f"[emit-proof-capsule] invalid candidate manifest JSON: {exc}", file=sys.stderr)
            return 1
        if not isinstance(manifest_data, dict):
            print("[emit-proof-capsule] candidate manifest root must be a JSON object", file=sys.stderr)
            return 1
        base_override = args.base if args.base != "unknown" else None
        dirty_override = args.dirty if args.dirty != 0 else None
        capsule = populate_candidate_capsule(
            manifest_data,
            repo_root=repo_root,
            base_override=base_override,
            dirty_override=dirty_override,
        )
    else:
        capsule = build_capsule(
            pathlib.Path(args.log) if args.log else None,
            args.base,
            args.dirty,
            args.host,
            args.run_exit,
            args.command,
            repo_root=repo_root,
        )

    problems = validate(capsule)
    if problems:
        for problem in problems:
            print(f"[emit-proof-capsule] INVALID: {problem}", file=sys.stderr)
        return 1
    text = json.dumps(capsule, indent=2, allow_nan=False) + "\n"
    if args.out:
        out_path = pathlib.Path(args.out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(text, encoding="utf-8")
        print(f"[emit-proof-capsule] wrote {args.out}")
    else:
        print(text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
