#!/usr/bin/env bash
# Companion no-mock E2E and mutation-twin verification suite for the
# 2026-12-02 reality-check convergence cluster (.95, .96, .97, .98, .100).
#
# Bead: bd-reality-core-convergence-1azkt.101
#
# Usage:
#   scripts/e2e_reality_check_convergence.sh --mutation-only [--event-log <path>]
#   scripts/e2e_reality_check_convergence.sh --e2e-only --ee-bin <path> [--event-log <path>]
#   scripts/e2e_reality_check_convergence.sh --ee-bin <path> [--event-log <path>]
#
# Modes:
#   --mutation-only   Run Part 1 (all 9 static/hygiene/governance gates and
#                     their positive+negative mutation self-test arms). Emits
#                     EE_RC20261202_101_MUTATION_RC=<0|1>.
#   --e2e-only        Run Part 2 alone (black-box no-mock CLI E2E against
#                     `--ee-bin`, suitable for git-less/.beads-less remote RCH
#                     workers when Part 1 runs locally). Emits
#                     EE_RC20261202_101_E2E_RC=<0|1>.
#   --ee-bin <path>   Run Part 1 AND Part 2 (black-box no-mock CLI E2E against
#                     a single compiled nightly-2026-12-02 ee binary covering
#                     V135 recorder links + backup/restore, freshness_sweep,
#                     .98 wired vs retired config keys, outcome calibration,
#                     pack/why --cards, write_immune hold + whitelist, and
#                     query_miss_cluster zero-raw-query privacy). Emits
#                     EE_RC20261202_101_RC=<0|1>.
#
# Policy:
# - Never invokes local cargo build/test/check/clippy (only cargo fmt --check).
# - Never invokes hosted GitHub Actions (DSR-only policy).
# - Never emits private fleet identifiers.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

MUTATION_ONLY="false"
E2E_ONLY="false"
EE_BIN_ARG="${EE_BIN:-}"
EVENT_LOG=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --mutation-only)
            MUTATION_ONLY="true"
            shift
            ;;
        --e2e-only)
            E2E_ONLY="true"
            shift
            ;;
        --ee-bin)
            if [ "$#" -lt 2 ]; then
                echo "error: --ee-bin requires a path argument" >&2
                exit 2
            fi
            EE_BIN_ARG="$2"
            shift 2
            ;;
        --event-log)
            if [ "$#" -lt 2 ]; then
                echo "error: --event-log requires a path argument" >&2
                exit 2
            fi
            EVENT_LOG="$2"
            shift 2
            ;;
        -h|--help)
            sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if [ "$MUTATION_ONLY" = "true" ] && [ "$E2E_ONLY" = "true" ]; then
    echo "error: --mutation-only and --e2e-only cannot be combined" >&2
    exit 2
fi

exec python3 - "$REPO_ROOT" "$MUTATION_ONLY" "$E2E_ONLY" "$EE_BIN_ARG" "$EVENT_LOG" <<'PY'
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time

REPO_ROOT = pathlib.Path(sys.argv[1]).resolve()
MUTATION_ONLY = sys.argv[2] == "true"
E2E_ONLY = sys.argv[3] == "true"
EE_BIN = sys.argv[4].strip()
EVENT_LOG = sys.argv[5].strip()

events = []
failures = []


def emit_event(surface, case_id, arm, exit_code, elapsed_ms, status, summary, workspace):
    row = {
        "schema": "ee.test_event.v1",
        "beadId": "bd-reality-core-convergence-1azkt.101",
        "surface": surface,
        "caseId": case_id,
        "arm": arm,
        "status": status,
        "exitCode": exit_code,
        "elapsedMs": elapsed_ms,
        "assertionSummary": summary,
        "workspace": str(workspace),
    }
    events.append(row)
    line = json.dumps(row, separators=(",", ":"))
    print(line, flush=True)
    if EVENT_LOG:
        log_path = pathlib.Path(EVENT_LOG)
        log_path.parent.mkdir(parents=True, exist_ok=True)
        with log_path.open("a", encoding="utf-8") as fh:
            fh.write(line + "\n")


def run_gate(case_id, arm, argv, check_fn=None):
    t0 = time.monotonic()
    proc = subprocess.run(
        argv,
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
    )
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    ok = proc.returncode == 0
    summary = f"cmd={' '.join(argv)} rc={proc.returncode}"
    if ok and check_fn is not None:
        check_ok, detail = check_fn(proc)
        ok = check_ok
        summary = f"{summary}; {detail}"
    if not ok:
        tail = (proc.stderr or proc.stdout or "").strip().splitlines()[-4:]
        summary = f"{summary}; tail={' | '.join(tail)}"
        failures.append((case_id, summary))
    emit_event(
        "mutation_static_gate",
        case_id,
        arm,
        proc.returncode,
        elapsed_ms,
        "ok" if ok else "failed",
        summary,
        REPO_ROOT,
    )
    return ok


def run_part1_mutation_gates():
    run_gate("fmt_check_clean", "positive", ["cargo", "fmt", "--check"])
    run_gate("include_fmt_clean", "positive", ["bash", "scripts/check-include-fmt.sh"])
    run_gate(
        "include_fmt_mutation_twins",
        "negative",
        ["bash", "scripts/check-include-fmt.sh", "--self-test"],
    )
    run_gate(
        "boundary_inventory_clean",
        "positive",
        ["python3", "scripts/check-boundary-inventory-coverage.py"],
    )
    run_gate(
        "boundary_inventory_mutation_twins",
        "negative",
        ["python3", "scripts/check-boundary-inventory-coverage.py", "--self-test"],
    )
    run_gate(
        "degraded_repair_actionability_clean",
        "positive",
        ["python3", "scripts/check-degraded-repair-actionability.py"],
    )
    run_gate(
        "degraded_repair_actionability_mutation_twins",
        "negative",
        ["python3", "scripts/check-degraded-repair-actionability.py", "--self-test"],
    )
    run_gate(
        "open_coded_success_clean",
        "positive",
        ["python3", "scripts/check-open-coded-success-baseline.py"],
    )
    run_gate(
        "open_coded_success_mutation_twins",
        "negative",
        ["python3", "scripts/check-open-coded-success-baseline.py", "--self-test"],
    )
    run_gate(
        "readme_invariants_clean",
        "positive",
        ["python3", "scripts/check-readme-invariants.py"],
    )
    run_gate(
        "readme_invariants_mutation_twins",
        "negative",
        ["python3", "scripts/check-readme-invariants.py", "--self-test"],
    )
    run_gate(
        "pinned_definitions_clean",
        "positive",
        ["bash", "scripts/check-pinned-definitions.sh"],
    )
    run_gate(
        "pinned_definitions_mutation_twins",
        "negative",
        ["bash", "scripts/check-pinned-definitions.sh", "--self-test"],
    )
    run_gate(
        "doc_governance_clean",
        "positive",
        ["python3", "scripts/check-doc-governance-invariants.py"],
    )
    run_gate(
        "doc_governance_mutation_twins",
        "negative",
        ["python3", "scripts/check-doc-governance-invariants.py", "--self-test"],
    )
    run_gate(
        "ci_proof_lane_hygiene_clean",
        "positive",
        ["bash", "scripts/ci_proof_lane_hygiene.sh", "--json"],
        check_fn=lambda p: _check_hygiene_json(p.stdout),
    )
    run_gate(
        "ci_proof_lane_snapshot_mutation_twins",
        "negative",
        ["bash", "scripts/ci_proof_lane_snapshot_fixture_test.sh"],
    )
    run_gate(
        "contract_drift_radar_strict",
        "positive",
        ["bash", "scripts/contract-drift-radar.sh", "--strict"],
    )
    run_gate(
        "fleet_identifier_census_clean",
        "positive",
        ["python3", "scripts/check-fleet-identifier-census.py"],
    )


def _check_hygiene_json(stdout):
    try:
        payload = json.loads(stdout)
    except Exception as exc:
        return False, f"invalid JSON from ci_proof_lane_hygiene.sh: {exc}"
    summary = payload.get("summary") or {}
    highest = (
        summary.get("highestSeverity")
        or summary.get("highest_severity")
        or payload.get("highestSeverity")
        or payload.get("highest_severity")
        or ""
    )
    findings = payload.get("findings") or []
    probe_failed = [
        f
        for f in findings
        if f.get("verdict") == "surface_probe_failed"
        or f.get("code") in ("surface_probe_failed", "proof_lane_surface_probe_missing")
    ]
    if probe_failed:
        return False, f"surface_probe_failed still present: {probe_failed}"
    if findings and not highest:
        return False, f"missing summary.highestSeverity with {len(findings)} findings"
    if highest in ("warning", "medium", "high", "critical"):
        return False, f"highestSeverity={highest} must be below medium/warning"
    return True, f"highestSeverity={highest or 'none'} findings={len(findings)}"


def isolated_env(sandbox_root, extra=None):
    home = sandbox_root / "home"
    xdg_cfg = sandbox_root / "xdg-config"
    xdg_data = sandbox_root / "xdg-data"
    xdg_cache = sandbox_root / "xdg-cache"
    xdg_state = sandbox_root / "xdg-state"
    runtime = sandbox_root / "run"
    tmp = sandbox_root / "tmp"
    for d in (home, xdg_cfg, xdg_data, xdg_cache, xdg_state, runtime, tmp):
        d.mkdir(mode=0o700, parents=True, exist_ok=True)
    env = dict(
        PATH=os.environ.get("PATH", "/usr/bin:/bin"),
        HOME=str(home),
        XDG_CONFIG_HOME=str(xdg_cfg),
        XDG_DATA_HOME=str(xdg_data),
        XDG_CACHE_HOME=str(xdg_cache),
        XDG_STATE_HOME=str(xdg_state),
        XDG_RUNTIME_DIR=str(runtime),
        TMPDIR=str(tmp),
        EE_EMBED_DOWNLOAD="off",
        EE_FS_BOUNDARY=str(sandbox_root),
    )
    if extra:
        env.update(extra)
    return env


def run_ee_json(
    ee_bin,
    args,
    env,
    expected_rc,
    case_id,
    arm,
    surface,
    workspace,
    check_fn=None,
    expected_schema=None,
):
    t0 = time.monotonic()
    proc = subprocess.run([ee_bin, *args], env=env, capture_output=True, text=True)
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    ok = proc.returncode == expected_rc
    parsed = None
    notes = [f"rc={proc.returncode} (expected {expected_rc})"]
    # Cross-surface JSON/stderr purity check (bd-p1b4e)
    try:
        parsed = json.loads(proc.stdout)
        want_schema = expected_schema or ("ee.response.v2" if expected_rc == 0 else "ee.error.v2")
        if parsed.get("schema") != want_schema:
            ok = False
            notes.append(f"schema={parsed.get('schema')} != {want_schema}")
    except Exception as exc:
        ok = False
        notes.append(f"stdout not pure JSON: {exc}")
    stderr_stripped = proc.stderr.strip()
    if stderr_stripped.startswith("{") and '"schema":' in stderr_stripped:
        ok = False
        notes.append("JSON envelope leaked onto stderr")
    if ok and check_fn is not None:
        check_ok, detail = check_fn(parsed, proc)
        if not check_ok:
            ok = False
        notes.append(detail)
    summary = "; ".join(notes)
    if not ok:
        failures.append((case_id, summary))
    emit_event(
        surface,
        case_id,
        arm,
        proc.returncode,
        elapsed_ms,
        "ok" if ok else "failed",
        summary,
        workspace,
    )
    return ok, parsed


def run_part2_cli_e2e(ee_bin):
    with tempfile.TemporaryDirectory(prefix="ee-rc101-") as raw_tmp:
        sandbox = pathlib.Path(raw_tmp).resolve()
        ws = sandbox / "ws"
        ws.mkdir(parents=True, exist_ok=True)
        # Git -C still honors inherited GIT_DIR, GIT_INDEX_FILE and user
        # configuration. Isolate the baseline commit before touching Git.
        env = isolated_env(sandbox)
        # Initialize ws as a real git repo with one baseline commit so
        # freshness_sweep's bounded-to-git-changed precondition runs live.
        (ws / "README.md").write_text("# rc101 workspace\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(ws), "init", "-q", "-b", "main"], env=env, check=True)
        subprocess.run(["git", "-C", str(ws), "add", "README.md"], env=env, check=True)
        subprocess.run(
            [
                "git",
                "-C",
                str(ws),
                "-c",
                "user.name=ee test",
                "-c",
                "user.email=ee@example.test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "rc101 baseline",
            ],
            env=env,
            check=True,
        )

        # 2a. Init + Remember + Pack + Recorder links + Backup/Restore
        run_ee_json(
            ee_bin,
            ["--workspace", str(ws), "--json", "init"],
            env,
            0,
            "e2e_init",
            "positive",
            "cli_e2e_core",
            ws,
        )
        ok_mem, mem_json = run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "remember",
                "Anchor freshness and recorder links must survive backup restore.",
                "--level",
                "semantic",
                "--kind",
                "fact",
            ],
            env,
            0,
            "e2e_remember",
            "positive",
            "cli_e2e_core",
            ws,
        )
        mem_id = (
            (mem_json or {}).get("data", {}).get("memoryId")
            or (mem_json or {}).get("data", {}).get("memory_id")
            or ""
        )
        if not mem_id:
            failures.append(("e2e_remember_id", f"missing memoryId in {mem_json}"))
            emit_event(
                "cli_e2e_core",
                "e2e_remember_id",
                "positive",
                1,
                0,
                "failed",
                "remember did not return data.memoryId",
                ws,
            )

        run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "--cards",
                "full",
                "pack",
                "recorder links backup restore",
            ],
            env,
            0,
            "e2e_pack_cards_full",
            "positive",
            "cli_e2e_cards",
            ws,
        )

        # Verify --cards none vs --cards full on `ee why` (bd-edh3n)
        if mem_id:
            run_ee_json(
                ee_bin,
                ["--workspace", str(ws), "--json", "why", mem_id, "--cards", "none"],
                env,
                0,
                "e2e_why_cards_none",
                "negative",
                "cli_e2e_cards",
                ws,
                check_fn=lambda j, _: (
                    "cards" not in (j.get("data") or {}),
                    f"cards_present={'cards' in (j.get('data') or {})}",
                ),
            )
            run_ee_json(
                ee_bin,
                ["--workspace", str(ws), "--json", "why", mem_id, "--cards", "full"],
                env,
                0,
                "e2e_why_cards_full",
                "positive",
                "cli_e2e_cards",
                ws,
                check_fn=lambda j, _: (
                    bool((j.get("data") or {}).get("cards")),
                    f"cards_len={len((j.get('data') or {}).get('cards') or [])}",
                ),
            )

        # Record a helpful outcome to obtain a real persisted fb_* artifact ID for recorder links.
        fb_id = ""
        if mem_id:
            _, fb_json = run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "outcome",
                    mem_id,
                    "--signal",
                    "helpful",
                    "--reason",
                    "rc101 persisted feedback artifact for recorder link",
                ],
                env,
                0,
                "e2e_outcome_seed_artifact",
                "positive",
                "cli_e2e_recorder_links",
                ws,
            )
            fb_id = ((fb_json or {}).get("data") or {}).get("event", {}).get("id") or ""
        if not fb_id:
            failures.append(("e2e_outcome_seed_artifact_id", "missing data.event.id from ee outcome"))
            emit_event(
                "cli_e2e_recorder_links",
                "e2e_outcome_seed_artifact_id",
                "positive",
                1,
                0,
                "failed",
                "ee outcome did not return data.event.id",
                ws,
            )

        _, rec_json = run_ee_json(
            ee_bin,
            ["--workspace", str(ws), "--json", "recorder", "start", "--agent-id", "rc101-agent"],
            env,
            0,
            "e2e_recorder_start",
            "positive",
            "cli_e2e_recorder_links",
            ws,
            expected_schema="ee.recorder.start.v1",
        )
        run_id = (
            (rec_json or {}).get("runId")
            or ((rec_json or {}).get("data") or {}).get("runId")
            or ""
        )
        if not run_id:
            failures.append(("e2e_recorder_start_id", f"missing runId in {rec_json}"))
            emit_event(
                "cli_e2e_recorder_links",
                "e2e_recorder_start_id",
                "positive",
                1,
                0,
                "failed",
                "ee recorder start did not return runId",
                ws,
            )

        # Storeless recorder link dry-run preview (rfm-040): must succeed without
        # creating `.ee` or `.ee/ee.db`.
        dry_ws = sandbox / "ws_recorder_dry_run"
        dry_ws.mkdir(parents=True, exist_ok=True)
        run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(dry_ws),
                "--json",
                "recorder",
                "link",
                "add",
                "run_rc101_dry",
                "--type",
                "context_pack",
                "--artifact-id",
                "pack_rc101_dry",
                "--dry-run",
            ],
            env,
            0,
            "e2e_recorder_link_add_dry_run_storeless",
            "positive",
            "cli_e2e_recorder_links",
            dry_ws,
            check_fn=lambda j, _: (
                j.get("data", {}).get("schema") == "ee.recorder.links.v2"
                and j.get("data", {}).get("dryRun") is True
                and not (dry_ws / ".ee").exists(),
                f"schema={j.get('data', {}).get('schema')} dryRun={j.get('data', {}).get('dryRun')} ee_exists={(dry_ws / '.ee').exists()}",
            ),
        )
        if run_id and fb_id:
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "recorder",
                    "link",
                    "add",
                    run_id,
                    "--type",
                    "outcome",
                    "--artifact-id",
                    fb_id,
                    "--metadata",
                    '{"phase":"rc101"}',
                ],
                env,
                0,
                "e2e_recorder_link_add",
                "positive",
                "cli_e2e_recorder_links",
                ws,
            )
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "recorder",
                    "link",
                    "add",
                    run_id,
                    "--type",
                    "outcome",
                    "--artifact-id",
                    fb_id,
                    "--metadata",
                    '{"phase":"rc101"}',
                ],
                env,
                0,
                "e2e_recorder_link_add_replay",
                "positive",
                "cli_e2e_recorder_links",
                ws,
                check_fn=lambda j, _: (
                    bool(j.get("data", {}).get("replayed") is True),
                    f"replayed={j.get('data', {}).get('replayed')}",
                ),
            )
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "recorder",
                    "link",
                    "add",
                    run_id,
                    "--type",
                    "outcome",
                    "--artifact-id",
                    fb_id,
                    "--metadata",
                    '{"phase":"conflict"}',
                ],
                env,
                1,
                "e2e_recorder_link_add_conflict_refused",
                "negative",
                "cli_e2e_recorder_links",
                ws,
            )
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "recorder",
                    "links",
                    "list",
                    "--run-id",
                    run_id,
                    "--limit",
                    "100",
                ],
                env,
                0,
                "e2e_recorder_links_list_by_run",
                "positive",
                "cli_e2e_recorder_links",
                ws,
                check_fn=lambda j, _: (
                    len(j.get("data", {}).get("links") or []) >= 1,
                    f"links={len(j.get('data', {}).get('links') or [])}",
                ),
            )
            backup_dir = sandbox / "backups"
            backup_dir.mkdir(parents=True, exist_ok=True)
            _, bk_json = run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "backup",
                    "create",
                    "--output-dir",
                    str(backup_dir),
                ],
                env,
                0,
                "e2e_backup_create",
                "positive",
                "cli_e2e_recorder_links",
                ws,
            )
            backup_path = ((bk_json or {}).get("data") or {}).get("backupPath") or ""
            if not backup_path:
                failures.append(("e2e_backup_create_path", f"missing data.backupPath in {bk_json}"))
                emit_event(
                    "cli_e2e_recorder_links",
                    "e2e_backup_create_path",
                    "positive",
                    1,
                    0,
                    "failed",
                    "backup create did not return data.backupPath",
                    ws,
                )
            else:
                run_ee_json(
                    ee_bin,
                    ["--workspace", str(ws), "--json", "backup", "verify", backup_path],
                    env,
                    0,
                    "e2e_backup_verify",
                    "positive",
                    "cli_e2e_recorder_links",
                    ws,
                )
                side_ws = sandbox / "restored-side"
                run_ee_json(
                    ee_bin,
                    [
                        "--workspace",
                        str(ws),
                        "--json",
                        "backup",
                        "restore",
                        backup_path,
                        "--side-path",
                        str(side_ws),
                    ],
                    env,
                    0,
                    "e2e_backup_restore_side",
                    "positive",
                    "cli_e2e_recorder_links",
                    ws,
                )
                run_ee_json(
                    ee_bin,
                    [
                        "--workspace",
                        str(side_ws),
                        "--json",
                        "recorder",
                        "links",
                        "list",
                        "--type",
                        "outcome",
                        "--artifact-id",
                        fb_id,
                        "--limit",
                        "100",
                    ],
                    env,
                    0,
                    "e2e_recorder_links_survive_restore",
                    "positive",
                    "cli_e2e_recorder_links",
                    side_ws,
                    check_fn=lambda j, _: (
                        len(j.get("data", {}).get("links") or []) >= 1,
                        f"restored_links={len(j.get('data', {}).get('links') or [])}",
                    ),
                )

        # 2b. Freshness sweep dry-run / apply / maintenance parity / storeless repair
        run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "job",
                "run",
                "freshness_sweep",
                "--item-limit",
                "500",
                "--dry-run",
            ],
            env,
            0,
            "e2e_freshness_sweep_dry_run",
            "positive",
            "cli_e2e_freshness",
            ws,
        )
        run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "maintenance",
                "run",
                "--job",
                "freshness_sweep",
                "--item-limit",
                "500",
            ],
            env,
            0,
            "e2e_maintenance_freshness_sweep",
            "positive",
            "cli_e2e_freshness",
            ws,
        )
        storeless = sandbox / "storeless-ws"
        storeless.mkdir(parents=True, exist_ok=True)
        run_ee_json(
            ee_bin,
            ["--workspace", str(storeless), "--json", "search", "missing store probe"],
            env,
            10,
            "e2e_storeless_exit_10",
            "negative",
            "cli_e2e_freshness",
            storeless,
        )

        # 2c. Config .98: retired keys refused + wired keys active
        for retired_key in (
            "storage.jsonl_export",
            "runtime.daemon",
            "curation.decay_half_life_days",
            "trust.default_class",
        ):
            run_ee_json(
                ee_bin,
                ["--workspace", str(ws), "--json", "config", "get", retired_key],
                env,
                2,
                f"e2e_retired_key_{retired_key.replace('.', '_')}",
                "negative",
                "cli_e2e_config_98",
                ws,
                check_fn=lambda j, _: (
                    "retired" in (j.get("error", {}).get("message") or "").lower()
                    and bool(j.get("error", {}).get("repair")),
                    f"msg={j.get('error', {}).get('message')}",
                ),
            )
        run_ee_json(
            ee_bin,
            ["--workspace", str(ws), "--json", "config", "set", "pack.default_format", "json"],
            env,
            0,
            "e2e_config_set_pack_default_format",
            "positive",
            "cli_e2e_config_98",
            ws,
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(ws), "pack", "recorder links"],
            env,
            0,
            "e2e_pack_honors_default_format_json",
            "positive",
            "cli_e2e_config_98",
            ws,
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(ws), "--json", "config", "set", "curation.harmful_weight", "4.5"],
            env,
            0,
            "e2e_config_set_harmful_weight",
            "positive",
            "cli_e2e_config_98",
            ws,
        )
        _, fresh_mem_json = run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "remember",
                "Fresh unrated memory for harmful_weight posterior check.",
                "--level",
                "semantic",
                "--kind",
                "fact",
            ],
            env,
            0,
            "e2e_remember_harmful_weight_target",
            "positive",
            "cli_e2e_config_98",
            ws,
        )
        hw_mem_id = (
            ((fresh_mem_json or {}).get("data") or {}).get("memoryId")
            or ((fresh_mem_json or {}).get("data") or {}).get("memory_id")
            or ""
        )
        if not hw_mem_id:
            failures.append(("e2e_harmful_weight_mem_id", "missing memoryId for harmful_weight target"))
        else:
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(ws),
                    "--json",
                    "outcome",
                    hw_mem_id,
                    "--signal",
                    "harmful",
                    "--reason",
                    "rc101 harmful_weight verification",
                ],
                env,
                0,
                "e2e_outcome_honors_harmful_weight",
                "positive",
                "cli_e2e_config_98",
                ws,
                check_fn=lambda j, _: (
                    isinstance(((j.get("data") or {}).get("confidence") or {}).get("after"), (int, float))
                    and float(j["data"]["confidence"]["after"]) < 0.11,
                    f"confidence.after={((j.get('data') or {}).get('confidence') or {}).get('after')}",
                ),
            )

        # Verify curation.harmful_weight = 4.5 also applies when a quarantined harmful feedback
        # event is released from quarantine (rfm-043)
        qhw_ws = sandbox / "quarantine-harmful-weight-ws"
        qhw_ws.mkdir(parents=True, exist_ok=True)
        run_ee_json(
            ee_bin,
            ["--workspace", str(qhw_ws), "--json", "init"],
            env,
            0,
            "e2e_qhw_init",
            "positive",
            "cli_e2e_config_98",
            qhw_ws,
        )
        (qhw_ws / ".ee" / "config.toml").write_text(
            "[feedback]\nharmful_per_source_per_hour = 1\n\n[curation]\nharmful_weight = 4.5\n",
            encoding="utf-8",
        )
        qhw_ids = []
        for idx in (1, 2):
            _, rem = run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(qhw_ws),
                    "--json",
                    "remember",
                    f"rfm043 quarantine release target memory {idx} for harmful weight verification.",
                    "--level",
                    "semantic",
                    "--kind",
                    "fact",
                ],
                env,
                0,
                f"e2e_qhw_remember_{idx}",
                "positive",
                "cli_e2e_config_98",
                qhw_ws,
            )
            qhw_ids.append(str(((rem or {}).get("data") or {}).get("memoryId") or ""))
        if all(qhw_ids):
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(qhw_ws),
                    "--json",
                    "outcome",
                    qhw_ids[0],
                    "--signal",
                    "harmful",
                    "--source-id",
                    "rc101-qhw-source",
                    "--reason",
                    "rfm043 fill harmful burst budget",
                ],
                env,
                0,
                "e2e_qhw_first_harmful_accepted",
                "positive",
                "cli_e2e_config_98",
                qhw_ws,
            )
            _, q_out = run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(qhw_ws),
                    "--json",
                    "outcome",
                    qhw_ids[1],
                    "--signal",
                    "harmful",
                    "--source-id",
                    "rc101-qhw-source",
                    "--reason",
                    "rfm043 trigger harmful burst quarantine",
                ],
                env,
                0,
                "e2e_qhw_second_harmful_quarantined",
                "negative",
                "cli_e2e_config_98",
                qhw_ws,
                check_fn=lambda j, _: (
                    (j.get("data") or {}).get("status") == "feedback_quarantined"
                    and bool(((j.get("data") or {}).get("quarantine") or {}).get("id")),
                    f"status={(j.get('data') or {}).get('status')} quarantine.id={((j.get('data') or {}).get('quarantine') or {}).get('id')}",
                ),
            )
            qhw_qid = str((((q_out or {}).get("data") or {}).get("quarantine") or {}).get("id") or "")
            if qhw_qid:
                run_ee_json(
                    ee_bin,
                    ["--workspace", str(qhw_ws), "--json", "outcome", "quarantine", "release", qhw_qid],
                    env,
                    0,
                    "e2e_qhw_quarantine_release_applies_configured_weight",
                    "positive",
                    "cli_e2e_config_98",
                    qhw_ws,
                    check_fn=lambda j, _: (
                        (j.get("data") or {}).get("status") == "released"
                        and bool((j.get("data") or {}).get("feedbackEventId")),
                        f"status={(j.get('data') or {}).get('status')} feedbackEventId={(j.get('data') or {}).get('feedbackEventId')}",
                    ),
                )
                run_ee_json(
                    ee_bin,
                    ["--workspace", str(qhw_ws), "--json", "why", qhw_ids[1]],
                    env,
                    0,
                    "e2e_qhw_released_posterior_honors_harmful_weight",
                    "positive",
                    "cli_e2e_config_98",
                    qhw_ws,
                    check_fn=lambda j, _: (
                        isinstance(((j.get("data") or {}).get("bayesPosterior") or {}).get("beta"), (int, float))
                        and abs(float(j["data"]["bayesPosterior"]["beta"]) - 5.0) < 1e-6,
                        f"bayesPosterior.beta={((j.get('data') or {}).get('bayesPosterior') or {}).get('beta')}",
                    ),
                )
            else:
                failures.append(("e2e_qhw_quarantine_id", "2nd harmful outcome missing quarantineId"))

        # Verify runtime.import_batch_size = 1 validates the full JSONL input and commits atomically (rfm-042)
        jsonl_ws = sandbox / "jsonl-batch-ws"
        jsonl_ws.mkdir(parents=True, exist_ok=True)
        run_ee_json(
            ee_bin,
            ["--workspace", str(jsonl_ws), "--json", "init"],
            env,
            0,
            "e2e_jsonl_batch_init",
            "positive",
            "cli_e2e_config_98",
            jsonl_ws,
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(jsonl_ws), "--json", "config", "set", "runtime.import_batch_size", "1"],
            env,
            0,
            "e2e_jsonl_batch_config_set",
            "positive",
            "cli_e2e_config_98",
            jsonl_ws,
        )
        jsonl_header = json.dumps(
            {
                "schema": "ee.export.header.v1",
                "format_version": 1,
                "created_at": "2026-12-03T00:00:00Z",
                "workspace_id": "wsp_01234567890123456789012345",
                "workspace_path": "/source",
                "export_scope": "memories",
                "redaction_level": "none",
                "record_count": 3,
                "ee_version": "0.20.0",
                "hostname": None,
                "export_id": "exp-rc101-batch-001",
                "import_source": "native",
                "trust_level": "validated",
                "checksum": None,
                "signature": None,
                "source_schema_version": None,
            }
        )
        jsonl_memories = [
            json.dumps(
                {
                    "schema": "ee.export.memory.v1",
                    "memory_id": f"mem_0000000000000000000000042{idx}",
                    "workspace_id": "wsp_01234567890123456789012345",
                    "level": "semantic",
                    "kind": "fact",
                    "content": f"Atomic batch import memory {idx} for rfm-042 verification.",
                    "importance": 0.8,
                    "confidence": 0.9,
                    "utility": 0.7,
                    "created_at": f"2026-12-03T00:00:0{idx}Z",
                    "updated_at": None,
                    "expires_at": None,
                    "source_agent": "rc101-agent",
                    "provenance_uri": "ee-export://rc101-batch",
                    "superseded_by": None,
                    "supersedes": None,
                    "redacted": False,
                    "redaction_reason": None,
                }
            )
            for idx in (1, 2, 3)
        ]
        jsonl_footer = json.dumps(
            {
                "schema": "ee.export.footer.v1",
                "export_id": "exp-rc101-batch-001",
                "completed_at": "2026-12-03T00:01:00Z",
                "total_records": 5,
                "memory_count": 3,
                "link_count": 0,
                "tag_count": 0,
                "audit_count": 0,
                "checksum": None,
                "success": True,
                "error_message": None,
            }
        )
        bad_jsonl = sandbox / "bad-atomic-batch.jsonl"
        bad_jsonl.write_text(
            "\n".join([jsonl_header, jsonl_memories[0], jsonl_memories[1], "{not-valid-json"]) + "\n",
            encoding="utf-8",
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(jsonl_ws), "--json", "import", "jsonl", "--source", str(bad_jsonl)],
            env,
            5,
            "e2e_jsonl_batch_late_invalid_rejected",
            "negative",
            "cli_e2e_config_98",
            jsonl_ws,
            expected_schema="ee.response.v2",
            check_fn=lambda j, _: (
                (j.get("data") or {}).get("status") == "rejected"
                and int((j.get("data") or {}).get("memoriesImported", -1)) == 0
                and len((j.get("data") or {}).get("issues") or []) >= 1,
                f"status={(j.get('data') or {}).get('status')} memoriesImported={(j.get('data') or {}).get('memoriesImported')} issues={len((j.get('data') or {}).get('issues') or [])}",
            ),
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(jsonl_ws), "--json", "memory", "list"],
            env,
            0,
            "e2e_jsonl_batch_no_partial_import",
            "positive",
            "cli_e2e_config_98",
            jsonl_ws,
            check_fn=lambda j, _: (
                len(((j.get("data") or {}).get("memories") or [])) == 0,
                f"memories_after_failed_import={len(((j.get('data') or {}).get('memories') or []))}",
            ),
        )
        good_jsonl = sandbox / "good-atomic-batch.jsonl"
        good_jsonl.write_text(
            "\n".join([jsonl_header, *jsonl_memories, jsonl_footer]) + "\n",
            encoding="utf-8",
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(jsonl_ws), "--json", "import", "jsonl", "--source", str(good_jsonl)],
            env,
            0,
            "e2e_jsonl_batch_valid_import",
            "positive",
            "cli_e2e_config_98",
            jsonl_ws,
            check_fn=lambda j, _: (
                int((j.get("data") or {}).get("memoriesImported", 0)) == 3,
                f"memoriesImported={(j.get('data') or {}).get('memoriesImported')}",
            ),
        )

        # Verify EE_DATABASE_PATH / EE_INDEX_DIR redirect + EE_FS_BOUNDARY escape refusal (.98)
        alt_ws = sandbox / "alt-storage-ws"
        alt_ws.mkdir(parents=True, exist_ok=True)
        alt_db = sandbox / "alt-store" / "redirected.db"
        alt_idx = sandbox / "alt-index"
        alt_env = dict(
            env,
            EE_DATABASE_PATH=str(alt_db),
            EE_INDEX_DIR=str(alt_idx),
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(alt_ws), "--json", "init"],
            alt_env,
            0,
            "e2e_storage_env_redirect_init",
            "positive",
            "cli_e2e_config_98",
            alt_ws,
            check_fn=lambda j, _: (
                alt_db.is_file() and alt_idx.is_dir() and not (alt_ws / ".ee" / "ee.db").exists(),
                f"alt_db={alt_db.is_file()} alt_idx={alt_idx.is_dir()} default_absent={not (alt_ws / '.ee' / 'ee.db').exists()}",
            ),
        )
        escaped_db = sandbox.parent / f"ee-rc101-escape-{os.getpid()}.db"
        escape_env = dict(env, EE_DATABASE_PATH=str(escaped_db))
        run_ee_json(
            ee_bin,
            ["--workspace", str(alt_ws), "--json", "init"],
            escape_env,
            2,
            "e2e_storage_env_boundary_escape_refused",
            "negative",
            "cli_e2e_config_98",
            alt_ws,
            check_fn=lambda j, _: (
                j.get("success") is False and not escaped_db.exists(),
                f"success={j.get('success')} escaped_db_absent={not escaped_db.exists()}",
            ),
            expected_schema="ee.response.v2",
        )

        # 2d. Outcome calibration + learn gaps (zero raw query text persistence)
        run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "outcome",
                "calibration",
                "--since",
                "2020-01-01T00:00:00Z",
                "--until",
                "2099-01-01T00:00:00Z",
                "--honesty",
            ],
            env,
            0,
            "e2e_outcome_calibration_honesty",
            "positive",
            "cli_e2e_reconciled_100",
            ws,
        )
        sentinel_secret = "rc101_unique_miss_token_never_persist_9917"
        run_ee_json(
            ee_bin,
            [
                "--workspace",
                str(ws),
                "--json",
                "ask",
                f"What is {sentinel_secret}?",
            ],
            env,
            0,
            "e2e_miss_ask",
            "positive",
            "cli_e2e_reconciled_100",
            ws,
            check_fn=lambda j, _: (
                (j.get("data") or {}).get("abstained") is True,
                f"abstained={(j.get('data') or {}).get('abstained')}",
            ),
        )
        run_ee_json(
            ee_bin,
            ["--workspace", str(ws), "--json", "learn", "gaps"],
            env,
            0,
            "e2e_learn_gaps_zero_raw_query",
            "negative",
            "cli_e2e_reconciled_100",
            ws,
            check_fn=lambda j, p: (
                int(
                    j.get("scannedMissCount")
                    or (j.get("data") or {}).get("scannedMissCount")
                    or 0
                )
                >= 1
                and sentinel_secret not in p.stdout,
                f"scannedMissCount={j.get('scannedMissCount', (j.get('data') or {}).get('scannedMissCount'))} zero_raw_query={sentinel_secret not in p.stdout}",
            ),
            expected_schema="ee.learn.gaps.v1",
        )

        # 2e. Cross-process write_immune burst + isolation + release (qnc87)
        wi_ws = sandbox / "wi-ws"
        wi_ws.mkdir(parents=True, exist_ok=True)
        run_ee_json(
            ee_bin,
            ["--workspace", str(wi_ws), "--json", "init"],
            env,
            0,
            "e2e_write_immune_init",
            "positive",
            "cli_e2e_write_immune",
            wi_ws,
        )
        (wi_ws / ".ee" / "config.toml").write_text(
            '[feedback]\nwrite_immune_writes_per_hour = 3\nwrite_immune_source_whitelist = ["exempt-bot"]\n',
            encoding="utf-8",
        )
        burst_env = dict(env, EE_AGENT_NAME="rc101-burst")
        whitelist_env = dict(env, EE_AGENT_NAME="exempt-bot")
        for idx in range(1, 5):
            run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(wi_ws),
                    "--json",
                    "remember",
                    f"rc101exempt{idx} distinct whitelisted content item {idx}",
                    "--level",
                    "semantic",
                    "--kind",
                    "fact",
                ],
                whitelist_env,
                0,
                f"e2e_write_immune_whitelist_{idx}",
                "positive",
                "cli_e2e_write_immune",
                wi_ws,
                check_fn=lambda j, _: (
                    "write_immune_hold" not in (j.get("data") or {}),
                    "whitelisted source never held",
                ),
            )
        quarantine_id = ""
        for idx in range(1, 5):
            _, wi_json = run_ee_json(
                ee_bin,
                [
                    "--workspace",
                    str(wi_ws),
                    "--json",
                    "remember",
                    f"rc101burst{idx} distinct burst content item {idx}",
                    "--level",
                    "semantic",
                    "--kind",
                    "fact",
                ],
                burst_env,
                0,
                f"e2e_write_immune_burst_{idx}",
                "positive" if idx < 4 else "negative",
                "cli_e2e_write_immune",
                wi_ws,
                check_fn=(
                    (lambda j, _: ("write_immune_hold" not in (j.get("data") or {}), "within ceiling"))
                    if idx < 4
                    else (
                        lambda j, _: (
                            bool(((j.get("data") or {}).get("write_immune_hold") or {}).get("quarantine_id")),
                            f"hold={((j.get('data') or {}).get('write_immune_hold'))}",
                        )
                    )
                ),
            )
            if idx == 4:
                quarantine_id = (((wi_json or {}).get("data") or {}).get("write_immune_hold") or {}).get("quarantine_id") or ""
        if not quarantine_id:
            failures.append(("e2e_write_immune_quarantine_id", "4th burst write missing quarantine_id"))
        else:
            run_ee_json(
                ee_bin,
                ["--workspace", str(wi_ws), "--json", "outcome", "quarantine", "release", quarantine_id],
                env,
                0,
                "e2e_write_immune_release",
                "positive",
                "cli_e2e_write_immune",
                wi_ws,
                check_fn=lambda j, _: (
                    (j.get("data") or {}).get("status") == "released"
                    and (j.get("data") or {}).get("feedbackEventId") is None,
                    f"status={(j.get('data') or {}).get('status')} feedbackEventId={(j.get('data') or {}).get('feedbackEventId')}",
                ),
            )


def main():
    if not E2E_ONLY:
        run_part1_mutation_gates()
    if MUTATION_ONLY:
        rc = 0 if not failures else 1
        print(f"EE_RC20261202_101_MUTATION_RC={rc}", flush=True)
        sys.exit(rc)

    marker = "EE_RC20261202_101_E2E_RC" if E2E_ONLY else "EE_RC20261202_101_RC"
    if not EE_BIN or not os.path.isfile(EE_BIN) or not os.access(EE_BIN, os.X_OK):
        emit_event(
            "cli_e2e_preflight",
            "ee_bin_required",
            "negative",
            2,
            0,
            "failed",
            f"executable --ee-bin / EE_BIN required for full companion suite (got: {EE_BIN!r}); pass --mutation-only for Part 1 alone",
            REPO_ROOT,
        )
        print(f"{marker}=1", flush=True)
        sys.exit(2)

    run_part2_cli_e2e(EE_BIN)
    rc = 0 if not failures else 1
    print(f"{marker}={rc}", flush=True)
    sys.exit(rc)


if __name__ == "__main__":
    main()
PY
