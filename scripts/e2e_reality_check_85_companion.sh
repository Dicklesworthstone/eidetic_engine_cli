#!/usr/bin/env bash
# Companion E2E and cross-surface twin-sweep verification suite for
# bd-reality-core-convergence-1azkt.85 (.75, .77, .78, .80, and .81).
#
# Modes:
#   scripts/e2e_reality_check_85_companion.sh --mutation-only [--event-log <path>]
#   scripts/e2e_reality_check_85_companion.sh --e2e-only --ee-bin <path> [--event-log <path>]
#   scripts/e2e_reality_check_85_companion.sh --ee-bin <path> [--event-log <path>]
#
# Structured logging: emits ee.test_event.v1 JSONL lines with
#   scenario_id, bead_id, arm, command, exit_code, elapsed_ms,
#   assertions_passed, assertions_failed, artifact_sha256.
# Control markers (namespaced per AGENTS.md / bd-2phcw):
#   EE_RC20261120_85_MUTATION_RC=
#   EE_RC20261120_85_E2E_RC=
#   EE_RC20261120_85_RC=

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

MODE="full"
EE_BIN_ARG=""
EVENT_LOG="${EE_TEST_LOG_PATH:-}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --mutation-only)
      MODE="mutation"
      shift
      ;;
    --e2e-only)
      MODE="e2e"
      shift
      ;;
    --ee-bin)
      shift
      if [ "$#" -eq 0 ]; then
        echo "error: --ee-bin requires a path" >&2
        exit 2
      fi
      EE_BIN_ARG="$1"
      shift
      ;;
    --event-log)
      shift
      if [ "$#" -eq 0 ]; then
        echo "error: --event-log requires a path" >&2
        exit 2
      fi
      EVENT_LOG="$1"
      shift
      ;;
    -h|--help)
      sed -n '2,18p' "$0"
      exit 0
      ;;
    *)
      echo "error: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

exec python3 - "$REPO_ROOT" "$MODE" "$EE_BIN_ARG" "$EVENT_LOG" <<'PY'
import hashlib
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

repo_root = Path(sys.argv[1]).resolve()
mode = sys.argv[2]
ee_bin_arg = sys.argv[3]
event_log_arg = sys.argv[4]

events = []
failures = []


def sha256_bytes(data: bytes) -> str:
    return "sha256:" + hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    if not path.is_file():
        return sha256_bytes(b"")
    return sha256_bytes(path.read_bytes())


def emit_event(
    scenario_id: str,
    bead_id: str,
    arm: str,
    command: str,
    exit_code: int,
    elapsed_ms: int,
    assertions_passed: int,
    assertions_failed: int,
    artifact_sha256: str,
    detail: str = "",
):
    row = {
        "schema": "ee.test_event.v1",
        "surface": "reality_check_85_companion",
        "scenario_id": scenario_id,
        "bead_id": bead_id,
        "arm": arm,
        "command": command,
        "exit_code": exit_code,
        "elapsed_ms": elapsed_ms,
        "assertions_passed": assertions_passed,
        "assertions_failed": assertions_failed,
        "artifact_sha256": artifact_sha256,
        "status": "ok" if assertions_failed == 0 else "failed",
        "detail": detail,
    }
    events.append(row)
    tag = "PASS" if assertions_failed == 0 else "FAIL"
    print(
        f"[{tag}] {bead_id} {scenario_id} ({arm}) rc={exit_code} {elapsed_ms}ms "
        f"pass={assertions_passed} fail={assertions_failed} :: {detail}"
    )


def run_cmd_gate(scenario_id, bead_id, arm, cmd, check_fn=None, cwd=None):
    t0 = time.monotonic()
    proc = subprocess.run(
        cmd,
        cwd=str(cwd or repo_root),
        capture_output=True,
        text=True,
    )
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    passed = 0
    failed = 0
    notes = []
    if proc.returncode == 0:
        passed += 1
        notes.append("rc=0")
    else:
        failed += 1
        notes.append(f"rc={proc.returncode} (expected 0)")
    if check_fn is not None and proc.returncode == 0:
        ok, c_pass, c_fail, detail = check_fn(proc)
        passed += c_pass
        failed += c_fail
        if not ok and c_fail == 0:
            failed += 1
        notes.append(detail)
    elif proc.returncode != 0:
        tail = (proc.stderr or proc.stdout or "").strip()[-400:]
        if tail:
            notes.append(f"tail={tail}")
    digest = sha256_bytes((proc.stdout + "\n" + proc.stderr).encode("utf-8", errors="replace"))
    summary = "; ".join(notes)
    if failed > 0:
        failures.append((scenario_id, summary))
    emit_event(
        scenario_id=scenario_id,
        bead_id=bead_id,
        arm=arm,
        command=" ".join(cmd),
        exit_code=proc.returncode,
        elapsed_ms=elapsed_ms,
        assertions_passed=passed,
        assertions_failed=failed,
        artifact_sha256=digest,
        detail=summary,
    )
    return failed == 0, proc


def run_mutation_part():
    # .75 static + mutation twins
    run_cmd_gate(
        "75_degraded_repair_actionability_clean",
        "bd-reality-core-convergence-1azkt.75",
        "positive",
        ["python3", "scripts/check-degraded-repair-actionability.py"],
    )
    run_cmd_gate(
        "75_degraded_repair_actionability_self_test",
        "bd-reality-core-convergence-1azkt.75",
        "negative",
        ["python3", "scripts/check-degraded-repair-actionability.py", "--self-test"],
    )
    run_cmd_gate(
        "75_open_coded_success_clean",
        "bd-reality-core-convergence-1azkt.75",
        "positive",
        ["python3", "scripts/check-open-coded-success-baseline.py"],
    )
    run_cmd_gate(
        "75_open_coded_success_self_test",
        "bd-reality-core-convergence-1azkt.75",
        "negative",
        ["python3", "scripts/check-open-coded-success-baseline.py", "--self-test"],
    )

    # .77 dependency contract matrix static + planted drift negative twin
    run_cmd_gate(
        "77_contract_drift_radar_strict",
        "bd-reality-core-convergence-1azkt.77",
        "positive",
        ["bash", "scripts/contract-drift-radar.sh", "--strict"],
    )
    run_cmd_gate(
        "77_contract_drift_radar_self_test",
        "bd-reality-core-convergence-1azkt.77",
        "negative",
        ["bash", "scripts/contract-drift-radar.sh", "--self-test"],
    )

    # .78 doc-governance invariants + 18-arm positive/negative self-test
    run_cmd_gate(
        "78_doc_governance_clean",
        "bd-reality-core-convergence-1azkt.78",
        "positive",
        ["python3", "scripts/check-doc-governance-invariants.py"],
    )
    run_cmd_gate(
        "78_doc_governance_self_test",
        "bd-reality-core-convergence-1azkt.78",
        "negative",
        ["python3", "scripts/check-doc-governance-invariants.py", "--self-test"],
    )

    # .81 forbidden-deps strict fuzz lock + stale fuzz lock exit-4 negative twin
    def _check_strict_fuzz_json(proc):
        payload = json.loads(proc.stdout)
        root_status = (payload.get("root") or {}).get("status")
        fuzz_status = (payload.get("fuzz") or {}).get("status")
        ok = root_status == "audited" and fuzz_status == "audited"
        return (
            ok,
            2 if ok else 0,
            0 if ok else 1,
            f"root.status={root_status} fuzz.status={fuzz_status}",
        )

    run_cmd_gate(
        "81_forbidden_deps_strict_fuzz_lock",
        "bd-reality-core-convergence-1azkt.81",
        "positive",
        ["bash", "scripts/check-forbidden-deps.sh", "--strict-fuzz-lock", "--json"],
        check_fn=_check_strict_fuzz_json,
    )
    run_cmd_gate(
        "81_forbidden_deps_self_test_stale_fuzz_exit_4",
        "bd-reality-core-convergence-1azkt.81",
        "negative",
        ["bash", "scripts/check-forbidden-deps.sh", "--self-test"],
    )

    # e2e execution coverage self-check (.85 AC #3)
    run_cmd_gate(
        "85_e2e_execution_coverage_clean",
        "bd-reality-core-convergence-1azkt.85",
        "positive",
        ["python3", "scripts/check-e2e-execution-coverage.py"],
    )


def parse_cargo_toml_truth(cargo_toml_path: Path):
    text = cargo_toml_path.read_text(encoding="utf-8")
    tru_version = None
    in_deps = False
    in_features = False
    features = set()
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("["):
            in_deps = line == "[dependencies]"
            in_features = line == "[features]"
            continue
        if in_deps and (line.startswith("tru") or 'package = "tru"' in line):
            m = re.search(r'version\s*=\s*"([^"]+)"', line)
            if m:
                tru_version = m.group(1).lstrip("=^~")
            else:
                m2 = re.match(r'^tru\s*=\s*"([^"]+)"', line)
                if m2:
                    tru_version = m2.group(1).lstrip("=^~")
        elif in_features and "=" in line:
            name = line.split("=", 1)[0].strip()
            if name and name != "default":
                features.add(name)
    return tru_version, features


def isolated_env(sandbox_root: Path, extra=None):
    home = sandbox_root / "home"
    xdg_cfg = sandbox_root / "xdg-config"
    xdg_data = sandbox_root / "xdg-data"
    xdg_cache = sandbox_root / "xdg-cache"
    xdg_state = sandbox_root / "xdg-state"
    runtime = sandbox_root / "run"
    tmp = sandbox_root / "tmp"
    for d in (home, xdg_cfg, xdg_data, xdg_cache, xdg_state, runtime, tmp):
        d.mkdir(mode=0o700, parents=True, exist_ok=True)
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "XDG_CONFIG_HOME": str(xdg_cfg),
        "XDG_DATA_HOME": str(xdg_data),
        "XDG_CACHE_HOME": str(xdg_cache),
        "XDG_STATE_HOME": str(xdg_state),
        "XDG_RUNTIME_DIR": str(runtime),
        "TMPDIR": str(tmp),
        "EE_EMBED_DOWNLOAD": "off",
        "EE_FS_BOUNDARY": str(sandbox_root),
    }
    if extra:
        for k, v in extra.items():
            if v is None:
                env.pop(k, None)
            else:
                env[k] = str(v)
    return env


def run_ee_case(
    ee_bin: str,
    args,
    env,
    expected_rc,
    scenario_id: str,
    bead_id: str,
    arm: str,
    check_fn=None,
    expected_schema=None,
    artifact_path: Path = None,
):
    t0 = time.monotonic()
    proc = subprocess.run([ee_bin, *args], env=env, capture_output=True, text=True)
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    passed = 0
    failed = 0
    notes = []
    if isinstance(expected_rc, (tuple, list, set)):
        rc_ok = proc.returncode in expected_rc
    elif expected_rc == "nonzero":
        rc_ok = proc.returncode != 0
    else:
        rc_ok = proc.returncode == expected_rc
    if rc_ok:
        passed += 1
        notes.append(f"rc={proc.returncode}")
    else:
        failed += 1
        notes.append(f"rc={proc.returncode} (expected {expected_rc})")

    parsed = None
    want_schema = expected_schema
    if want_schema is None:
        want_schema = "ee.response.v2" if expected_rc == 0 else "ee.error.v2"
    try:
        parsed = json.loads(proc.stdout)
        if parsed.get("schema") == want_schema:
            passed += 1
        else:
            failed += 1
            notes.append(f"schema={parsed.get('schema')} != {want_schema}")
    except Exception as exc:
        failed += 1
        notes.append(f"stdout not JSON: {exc}; tail={proc.stdout[-250:]!r}")

    stderr_stripped = proc.stderr.strip()
    if stderr_stripped.startswith("{") and '"schema":' in stderr_stripped:
        failed += 1
        notes.append("JSON envelope leaked on stderr")
    else:
        passed += 1

    if failed == 0 and check_fn is not None:
        ok, c_pass, c_fail, detail = check_fn(parsed, proc)
        passed += c_pass
        failed += c_fail
        if not ok and c_fail == 0:
            failed += 1
        notes.append(detail)

    digest = (
        sha256_file(artifact_path)
        if artifact_path is not None
        else sha256_bytes(proc.stdout.encode("utf-8", errors="replace"))
    )
    summary = "; ".join(notes)
    if failed > 0:
        failures.append((scenario_id, summary))
    emit_event(
        scenario_id=scenario_id,
        bead_id=bead_id,
        arm=arm,
        command="ee " + " ".join(str(a) for a in args),
        exit_code=proc.returncode,
        elapsed_ms=elapsed_ms,
        assertions_passed=passed,
        assertions_failed=failed,
        artifact_sha256=digest,
        detail=summary,
    )
    return failed == 0, parsed


def run_e2e_part(ee_bin: str):
    with tempfile.TemporaryDirectory(prefix="ee-rc85-") as raw_tmp:
        root = Path(raw_tmp).resolve()
        sandbox = root / "sandbox"
        outside = root / "outside-boundary"
        sandbox.mkdir(parents=True, exist_ok=True)
        outside.mkdir(parents=True, exist_ok=True)

        ws = sandbox / "workspace"
        ws.mkdir(parents=True, exist_ok=True)
        env = isolated_env(sandbox)

        # ------------------------------------------------------------------
        # 1. .75 EE_FS_BOUNDARY positive loop + negative boundary escape twin
        # ------------------------------------------------------------------
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "init"],
            env,
            0,
            "75_boundary_init",
            "bd-reality-core-convergence-1azkt.75",
            "positive",
        )
        run_ee_case(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "remember",
                "Always verify EE_FS_BOUNDARY enforcement across all CLI surfaces.",
                "--kind",
                "fact",
                "--tags",
                "rc85,boundary",
            ],
            env,
            0,
            "75_boundary_remember",
            "bd-reality-core-convergence-1azkt.75",
            "positive",
        )
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "search", "EE_FS_BOUNDARY enforcement"],
            env,
            0,
            "75_boundary_search",
            "bd-reality-core-convergence-1azkt.75",
            "positive",
        )
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "pack", "EE_FS_BOUNDARY enforcement"],
            env,
            0,
            "75_boundary_pack",
            "bd-reality-core-convergence-1azkt.75",
            "positive",
        )
        backup_dir = sandbox / "backups"
        backup_dir.mkdir(parents=True, exist_ok=True)
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "backup", "create", "--output-dir", str(backup_dir)],
            env,
            0,
            "75_boundary_backup_create",
            "bd-reality-core-convergence-1azkt.75",
            "positive",
        )
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "doctor"],
            env,
            0,
            "75_boundary_doctor",
            "bd-reality-core-convergence-1azkt.75",
            "positive",
            check_fn=lambda j, _: (
                not any(outside.iterdir()),
                1 if not any(outside.iterdir()) else 0,
                0 if not any(outside.iterdir()) else 1,
                "zero files created outside EE_FS_BOUNDARY",
            ),
        )

        # Negative twin: target DB outside EE_FS_BOUNDARY via EE_DATABASE_PATH
        escape_db = outside / "escaped.db"
        escape_env = isolated_env(sandbox, {"EE_DATABASE_PATH": str(escape_db)})
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "search", "boundary escape probe"],
            escape_env,
            "nonzero",
            "75_boundary_escape_refused",
            "bd-reality-core-convergence-1azkt.75",
            "negative",
            check_fn=lambda j, _: (
                bool((j.get("error") or {}).get("repair")) and not escape_db.exists(),
                2 if (bool((j.get("error") or {}).get("repair")) and not escape_db.exists()) else 0,
                0 if (bool((j.get("error") or {}).get("repair")) and not escape_db.exists()) else 1,
                f"error.code={(j.get('error') or {}).get('code')} repair_present={bool((j.get('error') or {}).get('repair'))} escape_db_exists={escape_db.exists()}",
            ),
        )

        # ------------------------------------------------------------------
        # 2. .77 capabilities vs diag dependencies vs version vs Cargo.toml
        # ------------------------------------------------------------------
        cargo_tru_version, cargo_features = parse_cargo_toml_truth(repo_root / "Cargo.toml")
        _, cap_json = run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "capabilities"],
            env,
            0,
            "77_capabilities_json",
            "bd-reality-core-convergence-1azkt.77",
            "positive",
        )
        _, ver_json = run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "version"],
            env,
            0,
            "77_version_json",
            "bd-reality-core-convergence-1azkt.77",
            "positive",
        )
        _, dep_json = run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "diag", "dependencies"],
            env,
            0,
            "77_diag_dependencies_json",
            "bd-reality-core-convergence-1azkt.77",
            "positive",
        )

        if cap_json and ver_json and dep_json:
            t0 = time.monotonic()
            c_pass = 0
            c_fail = 0
            notes = []

            cap_data = cap_json.get("data") or {}
            ver_data = ver_json.get("data") or {}
            dep_data = dep_json.get("data") or {}

            cap_features = {f["name"] for f in (cap_data.get("features") or [])}
            ver_features = {f["name"] for f in (ver_data.get("features") or [])}
            if cap_features == cargo_features == ver_features:
                c_pass += 1
            else:
                c_fail += 1
                notes.append(
                    f"feature mismatch cap={sorted(cap_features)} ver={sorted(ver_features)} cargo={sorted(cargo_features)}"
                )
            for phantom in ("embed-quality", "mesh"):
                if phantom not in cap_features:
                    c_pass += 1
                else:
                    c_fail += 1
                    notes.append(f"phantom feature leaked: {phantom}")
            for required in ("graph", "differential-networkx", "science-analytics"):
                if required in cap_features:
                    c_pass += 1
                else:
                    c_fail += 1
                    notes.append(f"required feature missing: {required}")

            entries = dep_data.get("entries") or []
            tru_entries = [e for e in entries if e.get("name") in ("toon_rust", "tru")]
            if len(tru_entries) == 1:
                src = tru_entries[0].get("source") or {}
                src_kind = src.get("kind")
                src_ver = src.get("version")
                src_path = str(src.get("path") or "")
                if (
                    src_kind == "registry"
                    and src_ver == cargo_tru_version
                    and src_ver != "0.2.3"
                    and "/data/projects/" not in src_path
                ):
                    c_pass += 1
                else:
                    c_fail += 1
                    notes.append(
                        f"tru source lie: kind={src_kind} ver={src_ver} expected={cargo_tru_version} path={src_path}"
                    )
            else:
                c_fail += 1
                notes.append(f"expected 1 toon_rust entry, found {len(tru_entries)}")

            # Check no /data/projects/ lies in capabilities contract fields or diag deps.
            # Exclude runtime-echoed envOverrides (which reflect this test's own EE_FS_BOUNDARY
            # under a worker TMPDIR) and host PATH binaries discovery so a worker checkout under
            # /data/projects/ cannot cause a false positive.
            cap_contract_view = {
                k: v for k, v in cap_data.items() if k not in ("envOverrides", "binaries")
            }
            cap_blob = json.dumps(cap_contract_view)
            dep_blob = json.dumps(dep_data)
            cap_leak = "/data/projects/" in cap_blob
            dep_leak = "/data/projects/" in dep_blob
            if not cap_leak and not dep_leak:
                c_pass += 1
            else:
                c_fail += 1
                notes.append(
                    f"/data/projects/ path leaked in capabilities_contract={cap_leak} diag_dependencies={dep_leak}"
                )

            # Check unimplemented[] has zero obsolete v0.2/v0.3 strings and zero closed tracking beads
            unimpl = cap_data.get("unimplemented") or []
            bad_horizon = [
                u for u in unimpl if re.search(r"\bv0\.[23]\b", str(u.get("shipTarget") or ""))
            ]
            if not bad_horizon:
                c_pass += 1
            else:
                c_fail += 1
                notes.append(f"obsolete v0.2/v0.3 shipTarget in unimplemented: {bad_horizon}")

            beads_jsonl = repo_root / ".beads" / "issues.jsonl"
            tracked_beads = [u.get("trackingBead") for u in unimpl if u.get("trackingBead")]
            if tracked_beads and beads_jsonl.is_file():
                closed_ids = set()
                for line in beads_jsonl.read_text(encoding="utf-8").splitlines():
                    if not line.strip():
                        continue
                    rec = json.loads(line)
                    if rec.get("status") == "closed":
                        closed_ids.add(rec.get("id"))
                stale_beads = [bid for bid in tracked_beads if bid in closed_ids]
                if not stale_beads:
                    c_pass += 1
                else:
                    c_fail += 1
                    notes.append(f"closed trackingBead in unimplemented: {stale_beads}")
            else:
                c_pass += 1

            detail = (
                f"tru={cargo_tru_version} registry, features={len(cap_features)} exact match"
                if c_fail == 0
                else "; ".join(notes)
            )
            if c_fail > 0:
                failures.append(("77_cross_surface_parity", detail))
            emit_event(
                scenario_id="77_cross_surface_parity",
                bead_id="bd-reality-core-convergence-1azkt.77",
                arm="positive",
                command="cross-surface-compare(capabilities, version, diag dependencies, Cargo.toml)",
                exit_code=0 if c_fail == 0 else 1,
                elapsed_ms=int((time.monotonic() - t0) * 1000),
                assertions_passed=c_pass,
                assertions_failed=c_fail,
                artifact_sha256=sha256_bytes((cap_blob + dep_blob).encode("utf-8")),
                detail=detail,
            )

        # ------------------------------------------------------------------
        # 3. .80 Claude Code & Codex legacy hook deduplication twin sweep
        # ------------------------------------------------------------------
        wrappers_fixture = json.loads(
            (repo_root / "tests" / "fixtures" / "released_ee_hook_wrappers.json").read_text(
                encoding="utf-8"
            )
        )
        legacy_pre_edit_scripts = [
            w["script"]
            for w in wrappers_fixture.get("wrappers", [])
            if w.get("snippetId") == "ee-ambient-pre-edit-recall"
        ][:2]
        assert len(legacy_pre_edit_scripts) == 2, (
            "expected at least 2 released pre-edit wrappers in released_ee_hook_wrappers.json"
        )

        def run_hook_twin(target_name: str, matcher: str, settings_file: Path):
            settings_file.parent.mkdir(parents=True, exist_ok=True)
            custom_hook_cmd = "echo user-custom-hook-preserved-rc85"
            legacy_cmd_1 = f"python3 -c {shlex.quote(legacy_pre_edit_scripts[0])} '/legacy/v010/ee'"
            legacy_cmd_2 = f"python3 -c {shlex.quote(legacy_pre_edit_scripts[1])} '/legacy/v013/ee'"
            legacy_fixture = {
                "hooks": {
                    "PreToolUse": [
                        {
                            "matcher": matcher,
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": legacy_cmd_1,
                                }
                            ],
                        },
                        {
                            "matcher": matcher,
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": legacy_cmd_2,
                                }
                            ],
                        },
                        {
                            "matcher": matcher,
                            "hooks": [
                                {
                                    "type": "command",
                                    "command": custom_hook_cmd,
                                }
                            ],
                        },
                    ]
                }
            }
            settings_file.write_text(
                json.dumps(legacy_fixture, indent=2) + "\n", encoding="utf-8"
            )
            pre_sha = sha256_file(settings_file)

            # Status detects legacy unmanaged duplicates (Claude Code is default target of ee hook status)
            if target_name == "claude-code":
                run_ee_case(
                    ee_bin,
                    [
                        "--workspace",
                        str(ws),
                        "--json",
                        "hook",
                        "status",
                        "--settings-path",
                        str(settings_file),
                        "--ee-binary",
                        ee_bin,
                    ],
                    env,
                    0,
                    f"80_{target_name}_status_detects_legacy_duplicates",
                    "bd-reality-core-convergence-1azkt.80",
                    "positive",
                    artifact_path=settings_file,
                    check_fn=lambda j, _: _check_hook_dups(j, expect_dups=True),
                )

            # --print reports planned deduplication without modifying settings
            run_ee_case(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "hook",
                    target_name,
                    "--print",
                    "--settings-path",
                    str(settings_file),
                    "--ee-binary",
                    ee_bin,
                ],
                env,
                0,
                f"80_{target_name}_print_readonly",
                "bd-reality-core-convergence-1azkt.80",
                "positive",
                artifact_path=settings_file,
                check_fn=lambda j, _: _check_print_reports_dups_and_readonly(
                    j, settings_file, pre_sha
                ),
            )

            # --install deduplicates legacy entries and preserves custom user hook
            run_ee_case(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "hook",
                    target_name,
                    "--install",
                    "--settings-path",
                    str(settings_file),
                    "--ee-binary",
                    ee_bin,
                ],
                env,
                0,
                f"80_{target_name}_install_deduplicates",
                "bd-reality-core-convergence-1azkt.80",
                "positive",
                artifact_path=settings_file,
                check_fn=lambda j, _: _check_installed_settings(
                    settings_file, custom_hook_cmd
                ),
            )
            post_install_sha = sha256_file(settings_file)

            # Second --install is idempotent (identical SHA-256)
            run_ee_case(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "hook",
                    target_name,
                    "--install",
                    "--settings-path",
                    str(settings_file),
                    "--ee-binary",
                    ee_bin,
                ],
                env,
                0,
                f"80_{target_name}_install_idempotent",
                "bd-reality-core-convergence-1azkt.80",
                "positive",
                artifact_path=settings_file,
                check_fn=lambda j, _: (
                    sha256_file(settings_file) == post_install_sha,
                    1 if sha256_file(settings_file) == post_install_sha else 0,
                    0 if sha256_file(settings_file) == post_install_sha else 1,
                    f"idempotent sha={post_install_sha[:18]}",
                ),
            )

            # Negative twin: zero permissionDecision / deny command-denial hooks
            installed_text = settings_file.read_text(encoding="utf-8")
            advisory_ok = (
                "permissionDecision" not in installed_text
                and '"deny"' not in installed_text
            )
            if not advisory_ok:
                failures.append((f"80_{target_name}_advisory_only", "found deny/permissionDecision"))
            emit_event(
                scenario_id=f"80_{target_name}_advisory_only_negative",
                bead_id="bd-reality-core-convergence-1azkt.80",
                arm="negative",
                command=f"inspect-advisory-only({settings_file.name})",
                exit_code=0 if advisory_ok else 1,
                elapsed_ms=1,
                assertions_passed=1 if advisory_ok else 0,
                assertions_failed=0 if advisory_ok else 1,
                artifact_sha256=post_install_sha,
                detail="zero permissionDecision or deny directives in installed hooks",
            )

            if target_name == "claude-code":
                run_ee_case(
                    ee_bin,
                    [
                        "--workspace",
                        str(ws),
                        "--json",
                        "hook",
                        "status",
                        "--settings-path",
                        str(settings_file),
                        "--ee-binary",
                        ee_bin,
                    ],
                    env,
                    0,
                    f"80_{target_name}_status_clean_after_install",
                    "bd-reality-core-convergence-1azkt.80",
                    "positive",
                    artifact_path=settings_file,
                    check_fn=lambda j, _: _check_hook_dups(j, expect_dups=False),
                )

            # --undo restores exact pre-migration bytes
            run_ee_case(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "hook",
                    target_name,
                    "--undo",
                    "--settings-path",
                    str(settings_file),
                    "--ee-binary",
                    ee_bin,
                ],
                env,
                0,
                f"80_{target_name}_undo_exact_restore",
                "bd-reality-core-convergence-1azkt.80",
                "positive",
                artifact_path=settings_file,
                check_fn=lambda j, _: (
                    sha256_file(settings_file) == pre_sha,
                    1 if sha256_file(settings_file) == pre_sha else 0,
                    0 if sha256_file(settings_file) == pre_sha else 1,
                    f"restored_sha={sha256_file(settings_file)[:18]} expected={pre_sha[:18]}",
                ),
            )

        def _extract_install_audit(j):
            data = j.get("data") or {}
            if "installAudit" in data:
                return data.get("installAudit") or {}
            return (data.get("harnessInstall") or {}).get("installAudit") or {}

        def _check_print_reports_dups_and_readonly(j, settings_file: Path, pre_sha: str):
            unchanged = sha256_file(settings_file) == pre_sha
            audit = _extract_install_audit(j)
            dup_hooks = audit.get("duplicateHookCount") or 0
            ok = unchanged and dup_hooks >= 1
            return (
                ok,
                2 if ok else 0,
                0 if ok else 1,
                f"unchanged={unchanged} planned_dup_hooks={dup_hooks}",
            )

        def _check_hook_dups(j, expect_dups: bool):
            audit = _extract_install_audit(j)
            dup_hooks = audit.get("duplicateHookCount")
            dup_events = audit.get("duplicateEventCount")
            findings = audit.get("findings") or []
            if expect_dups:
                dup_finding = next((f for f in findings if f.get("code") == "duplicate_hook"), None)
                legacy_cnt = ((dup_finding or {}).get("hookCounts") or {}).get("legacyUnmanagedCount", 0)
                repair_present = bool((dup_finding or {}).get("repair"))
                ok = (
                    (dup_hooks or 0) >= 1
                    and (dup_events or 0) >= 1
                    and legacy_cnt >= 2
                    and repair_present
                )
                return (
                    ok,
                    4 if ok else 0,
                    0 if ok else 1,
                    f"dupEvents={dup_events} dupHooks={dup_hooks} legacy={legacy_cnt} repair={repair_present}",
                )
            ok = dup_hooks == 0 and dup_events == 0
            return (
                ok,
                2 if ok else 0,
                0 if ok else 1,
                f"dupEvents={dup_events} dupHooks={dup_hooks}",
            )

        def _check_installed_settings(settings_file: Path, custom_cmd: str):
            raw = settings_file.read_text(encoding="utf-8")
            data = json.loads(raw)
            pre_tool_use = (data.get("hooks") or {}).get("PreToolUse") or []
            managed_marker = "ee-managed-harness-hook:bd-u875s.4"
            ee_managed_count = 0
            for entry in pre_tool_use:
                if entry.get("eeManaged") == managed_marker:
                    ee_managed_count += 1
                else:
                    for h in entry.get("hooks") or []:
                        if h.get("eeManaged") == managed_marker:
                            ee_managed_count += 1
            legacy_left = "/legacy/v010/ee" in raw or "/legacy/v013/ee" in raw
            custom_kept = custom_cmd in raw
            ok = ee_managed_count == 1 and (not legacy_left) and custom_kept
            return (
                ok,
                3 if ok else 0,
                0 if ok else 1,
                f"eeManaged={ee_managed_count} legacyLeft={legacy_left} customKept={custom_kept}",
            )

        run_hook_twin(
            "claude-code",
            "Edit|Write|MultiEdit|NotebookEdit",
            sandbox / "home" / ".claude" / "settings.json",
        )
        run_hook_twin(
            "codex",
            "Edit|Write|apply_patch",
            sandbox / "home" / ".codex" / "hooks.json",
        )

        # ------------------------------------------------------------------
        # 4. .81 EE_EMBED_MODEL_DIR abandoned staging reclamation + preservation
        # ------------------------------------------------------------------
        model_dir = sandbox / "models"
        model_dir.mkdir(parents=True, exist_ok=True)

        # Spawn and reap a short-lived process to guarantee a dead PID
        reaped = subprocess.Popen(["true"])
        dead_pid = reaped.pid
        reaped.wait()
        live_pid = os.getpid()

        old_ts = time.time() - (26 * 3600)
        empty_abandoned = []
        for idx in (1, 2, 3):
            d = model_dir / f".potion-multilingual-128M-download-{dead_pid}-000000000000000{idx}"
            d.mkdir(parents=True, exist_ok=True)
            os.utime(d, (old_ts, old_ts))
            empty_abandoned.append(d)

        aged_nonempty = model_dir / f".potion-multilingual-128M-download-{dead_pid}-0000000000000004"
        aged_nonempty.mkdir(parents=True, exist_ok=True)
        partial_file = aged_nonempty / "partial.bin"
        partial_file.write_bytes(b"partial-weights-rc85")
        os.utime(partial_file, (old_ts, old_ts))
        os.utime(aged_nonempty, (old_ts, old_ts))

        fresh_active = model_dir / f".potion-multilingual-128M-download-{live_pid}-0000000000000005"
        fresh_active.mkdir(parents=True, exist_ok=True)
        fresh_marker = fresh_active / "inflight.tmp"
        fresh_marker.write_bytes(b"live-download")

        valid_installed = model_dir / "potion-multilingual-128M"
        valid_installed.mkdir(parents=True, exist_ok=True)
        installed_marker = valid_installed / "config.json"
        installed_marker.write_text('{"valid":true}\n', encoding="utf-8")
        installed_sha = sha256_file(installed_marker)

        model_env = isolated_env(
            sandbox,
            {
                "EE_EMBED_MODEL_DIR": str(model_dir),
                "EE_DOCTOR_BLAST_RADIUS": None,
            },
        )

        # Positive detect in ee doctor --full --json (exact counts + bytes + EE-E305)
        def _check_doctor_staging_finding(j, _):
            data = j.get("data") or {}
            checks = data.get("checks") or data.get("actionable") or []
            staging_chk = next(
                (chk for chk in checks if chk.get("name") == "model_staging_dirs"),
                None,
            )
            err_code = (staging_chk or {}).get("errorCode") or (staging_chk or {}).get("code")
            if isinstance(err_code, dict):
                err_code = err_code.get("id")
            msg = str((staging_chk or {}).get("message") or "")
            counts_ok = (
                "4 abandoned" in msg
                and "3 empty" in msg
                and "1 non-empty" in msg
                and "20 bytes" in msg
            )
            ok = staging_chk is not None and err_code == "EE-E305" and counts_ok
            return (
                ok,
                3 if ok else 0,
                0 if ok else 1,
                f"check={(staging_chk or {}).get('name')} code={err_code} msg={msg!r}",
            )

        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "doctor", "--full"],
            model_env,
            0,
            "81_doctor_detects_abandoned_staging_dirs",
            "bd-reality-core-convergence-1azkt.81",
            "positive",
            check_fn=_check_doctor_staging_finding,
        )

        # Negative twin: narrowed EE_DOCTOR_BLAST_RADIUS refuses external model dir reclaim (exit 7)
        narrow_env = isolated_env(
            sandbox,
            {
                "EE_EMBED_MODEL_DIR": str(model_dir),
                "EE_DOCTOR_BLAST_RADIUS": str(ws / ".ee"),
            },
        )
        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "doctor", "--fix"],
            narrow_env,
            7,
            "81_doctor_fix_narrow_blast_radius_refuses",
            "bd-reality-core-convergence-1azkt.81",
            "negative",
            expected_schema="ee.error.v2",
            check_fn=lambda j, _: (
                all(d.exists() for d in empty_abandoned) and aged_nonempty.exists(),
                2 if (all(d.exists() for d in empty_abandoned) and aged_nonempty.exists()) else 0,
                0 if (all(d.exists() for d in empty_abandoned) and aged_nonempty.exists()) else 1,
                "denied doctor --fix left all staging dirs untouched",
            ),
        )

        # Positive reclaim: removes 3 empty + 1 aged dead-PID dirs, preserves fresh active + valid installed
        def _check_reclaim(j, _):
            fixers = (j.get("data") or {}).get("fixerResults") or []
            rec = next(
                (f for f in fixers if f.get("findingCode") == "model_staging_dirs_abandoned"),
                None,
            )
            outcome_ok = (rec or {}).get("outcome") == "applied"
            empties_gone = all(not d.exists() for d in empty_abandoned)
            aged_gone = not aged_nonempty.exists()
            fresh_kept = fresh_active.exists() and fresh_marker.exists()
            valid_kept = valid_installed.exists() and sha256_file(installed_marker) == installed_sha
            ok = outcome_ok and empties_gone and aged_gone and fresh_kept and valid_kept
            return (
                ok,
                5 if ok else 0,
                0 if ok else 1,
                f"outcome={(rec or {}).get('outcome')} empties_gone={empties_gone} "
                f"aged_gone={aged_gone} fresh_kept={fresh_kept} valid_kept={valid_kept}",
            )

        run_ee_case(
            ee_bin,
            ["--workspace", str(ws), "--json", "doctor", "--fix"],
            model_env,
            0,
            "81_doctor_fix_reclaims_abandoned_and_preserves_live",
            "bd-reality-core-convergence-1azkt.81",
            "positive",
            check_fn=_check_reclaim,
        )


if mode in ("full", "mutation"):
    run_mutation_part()

if mode in ("full", "e2e"):
    ee_bin = (
        ee_bin_arg
        or os.environ.get("EE_BIN")
        or os.environ.get("EE_BINARY")
        or shutil.which("ee")
        or ""
    )
    if not ee_bin or not os.access(ee_bin, os.X_OK):
        failures.append(("e2e_binary_missing", f"no executable ee binary provided (got {ee_bin!r})"))
        emit_event(
            scenario_id="e2e_binary_missing",
            bead_id="bd-reality-core-convergence-1azkt.85",
            arm="positive",
            command="resolve ee binary",
            exit_code=2,
            elapsed_ms=0,
            assertions_passed=0,
            assertions_failed=1,
            artifact_sha256=sha256_bytes(b""),
            detail="provide --ee-bin <path> or set EE_BIN",
        )
    else:
        run_e2e_part(ee_bin)

if event_log_arg:
    log_path = Path(event_log_arg)
    log_path.parent.mkdir(parents=True, exist_ok=True)
    with log_path.open("w", encoding="utf-8") as fh:
        for row in events:
            fh.write(json.dumps(row, sort_keys=True) + "\n")

rc = 0 if not failures else 1
total_pass = sum(e["assertions_passed"] for e in events)
total_fail = sum(e["assertions_failed"] for e in events)
print(
    f"summary: mode={mode} scenarios={len(events)} assertions_passed={total_pass} "
    f"assertions_failed={total_fail} failures={len(failures)}"
)
if failures:
    for sid, detail in failures:
        print(f"  FAILURE {sid}: {detail}", file=sys.stderr)

if mode == "mutation":
    print(f"EE_RC20261120_85_MUTATION_RC={rc}")
elif mode == "e2e":
    print(f"EE_RC20261120_85_E2E_RC={rc}")
print(f"EE_RC20261120_85_RC={rc}")
sys.exit(rc)
PY
