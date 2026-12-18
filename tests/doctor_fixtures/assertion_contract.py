#!/usr/bin/env python3
"""Exercise the shell assertion oracle, not doctor repairs, with a test double.

Run directly or through scripts/run-safety-harness.sh. All workspaces and command
receipts are retained; EE_DOCTOR_ASSERTION_TEST_ROOT selects their parent.
"""

from copy import deepcopy
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest


HERE = Path(__file__).resolve().parent
FM = "fm-workspace_config-config-toml-malformed"
CORRUPT = b"broken = [\n"
REPAIRED = b"[workspace]\nname = 'repaired'\n"


def doctor_double():
    """Model independent report, process-exit, and byte-restoration outcomes."""
    scenario = json.loads(Path(os.environ["DOCTOR_ASSERTION_SCENARIO"]).read_text())
    args = sys.argv[2:]
    workspace = Path(args[args.index("--workspace") + 1])
    phase = next((flag for flag in ("--fix", "--only", "--undo") if flag in args), "report")
    with Path(os.environ["DOCTOR_ASSERTION_CALLS"]).open("a", encoding="utf-8") as handle:
        handle.write(json.dumps({"phase": phase, "args": args}) + "\n")
    exit_code = scenario.get("exits", {}).get(phase, 0)
    if exit_code and not (phase == "--fix" and "fix_data" in scenario and exit_code == 6):
        return exit_code
    if phase == "--fix" and "fix_data" in scenario:
        # Guidance-only mode: the double reports what the scenario says the
        # fixers did, and changes the workspace only when told to.
        if scenario.get("create_path"):
            (workspace / scenario["create_path"]).mkdir(parents=True)
        print(json.dumps({"schema": "ee.response.v2", "success": True,
                          "data": scenario["fix_data"], "degraded": []}))
        return exit_code
    if phase == "--fix":
        (workspace / ".ee/config.toml").write_bytes(REPAIRED)
        marker = scenario.get("doctor_lock", "ee.doctor.persistent_lock.v1\n")
        if marker is not None:
            with (workspace / ".ee/.doctor.lock").open("xb") as lock:
                lock.write(marker.encode())
        if scenario.get("extra_file"):
            (workspace / "unexpected-file").write_bytes(b"not restored\n")
        if scenario.get("excluded_noise"):
            for name in (".doctor/run.json", ".fixture_baseline/capture.json",
                         ".ee/doctor-fixtures/noise.json", ".assert.stdout",
                         ".assert.stderr", "._sidecar", ".ee/ee.db-shm"):
                path = workspace / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b"audit-only noise\n")
        if scenario.get("wal_changed"):
            # A source write that lands only in the WAL: undo does not
            # restore it, so the round trip must fail.
            (workspace / ".ee/ee.db-wal").write_bytes(b"source frame written by the fix\n")
        if "write_lock" in scenario:
            (workspace / ".ee/ee.write.lock").write_bytes(scenario["write_lock"].encode())
        if scenario.get("write_lock_missing"):
            # Move aside (never unlink) into the excluded run directory.
            moved = workspace / ".doctor/moved-write.lock"
            moved.parent.mkdir(parents=True, exist_ok=True)
            os.replace(workspace / ".ee/ee.write.lock", moved)
        data = {"schema": "ee.doctor.fix_summary.v1", "actionCount": 1,
                "status": scenario.get("fix_status", "completed_ok"),
                "fixerDispatchPending": False, "unresolvedCoreCheckCount": 0,
                "unresolvedCoreChecks": [], "fixerResultCount": 1, "attemptedFixerCount": 1,
                "failedFixerCount": 0, "skippedFixerCount": 0, "guidanceOnlyFixerCount": 0,
                "fixerResults": [{"findingCode": "config_malformed",
                                  "outcome": "applied", "actionSequence": 1}]}
        if not scenario.get("missing_run_id"):
            data["runId"] = "assertion-control"
    elif phase in ("--only", "report"):
        print(scenario["report"])
        return 0
    else:
        if not scenario.get("wrong_bytes"):
            (workspace / ".ee/config.toml").write_bytes(CORRUPT)
        data = {"schema": "ee.doctor.undo_summary.v1", "runId": "assertion-control",
                "status": "undone", "actionsUndone": 1, "actionsSkipped": 0,
                "firstError": None, "firstErrorCode": None}
        data.update(scenario.get("undo_changes", {}))
    print(json.dumps({"schema": "ee.response.v2", "success": True,
                      "data": data, "degraded": []}))
    return 0


class AssertionContract(unittest.TestCase):
    def setUp(self):
        evidence_root = os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT")
        if evidence_root:
            Path(evidence_root).mkdir(parents=True, exist_ok=True)
        self.root = Path(tempfile.mkdtemp(prefix=self._testMethodName + "-", dir=evidence_root))
        # Parent names matching exclusions cannot make both manifests empty.
        self.workspace = self.root / ".fixture_baseline" / "workspace"
        (self.workspace / ".ee").mkdir(parents=True)
        (self.workspace / ".ee/config.toml").write_bytes(CORRUPT)
        # Real bytes and awkward filenames must survive a correct undo too.
        (self.workspace / "binary file\nwith newline").write_bytes(bytes(range(256)))
        # A real store carries a monotonic write-lock epoch (20 digits + LF).
        (self.workspace / ".ee/ee.write.lock").write_bytes(b"00000000000000000005\n")
        self.scenario = {}
        self.report = {
            "schema": "ee.response.v2", "success": True, "degraded": [],
            "data": {"command": "doctor", "mode": "concise", "posture": "ok",
                     "healthy": True, "actionable": [], "coreChecks": [
                         {"name": "workspace_config", "tier": "core",
                          "severity": "ok", "message": "configuration parses"}]}}
        double = self.root / "doctor-double"
        double.write_text("#!/usr/bin/env bash\nexec " + shlex.quote(sys.executable)
                          + " " + shlex.quote(str(Path(__file__).resolve()))
                          + ' --probe "$@"\n')
        double.chmod(0o700)
        self.env = dict(os.environ, EE_DOCTOR_FIXTURE_TARGET=str(self.workspace),
                        EE_DOCTOR_FIXTURE_RUN_EE="1", EE_DOCTOR_FIXTURE_BINARY=str(double),
                        DOCTOR_ASSERTION_SCENARIO=str(self.root / "scenario.json"),
                        DOCTOR_ASSERTION_CALLS=str(self.root / "calls.jsonl"))
        # The oracle under test is lib.sh, driven through a marker-only fixture
        # pair. Write that pair here (the exact marker-only template, sourcing
        # the real lib.sh) rather than borrowing a manifest fixture, which stops
        # being marker-only the day it is built for real (bd-2oh15).
        self.fixture_dir = self.root / "fixture"
        self.fixture_dir.mkdir()
        for name, helper in (("corrupt.sh", "doctor_fixture_corrupt"),
                             ("assert.sh", "doctor_fixture_assert")):
            (self.fixture_dir / name).write_text(
                "#!/usr/bin/env bash\nset -euo pipefail\n"
                f". {shlex.quote(str(HERE / 'lib.sh'))}\n"
                f'{helper} "{FM}" "P1" "workspace_config"\n')
        prepared = self.run_script("corrupt.sh")
        self.assertEqual(prepared.returncode, 0, prepared.stderr)

    def run_script(self, name):
        # Negative controls intentionally return nonzero. Retain and assert
        # that status below; never interpolate the command into a shell string.
        result = subprocess.run(["bash", str(self.fixture_dir / name)], env=self.env,
                                capture_output=True, text=True, timeout=30,
                                shell=False, check=False)
        (self.root / (name + ".receipt.json")).write_text(json.dumps({
            "command": ["bash", str(self.fixture_dir / name)], "exit": result.returncode,
            "stdout": result.stdout, "stderr": result.stderr}, indent=2) + "\n")
        return result

    def assert_outcome(self, rejected, message=None):
        self.scenario.setdefault("report", json.dumps(self.report))
        (self.root / "scenario.json").write_text(json.dumps(self.scenario))
        result = self.run_script("assert.sh")
        print(f"{self._testMethodName}: helper exit={result.returncode}; evidence={self.root}",
              flush=True)
        if rejected:
            self.assertNotEqual(result.returncode, 0, "false green: " + result.stderr)
            if message:
                self.assertIn(message, result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def test_healthy_report_and_restored_bytes_pass(self):
        self.assert_outcome(False)
        self.assertEqual((self.workspace / ".ee/config.toml").read_bytes(), CORRUPT)
        calls = [json.loads(row)["phase"] for row in
                 (self.root / "calls.jsonl").read_text().splitlines()]
        self.assertEqual(calls, ["--fix", "report", "--undo"])

    def test_unhealthy_report_is_rejected(self):
        self.report["data"].update(posture="blocked", healthy=False)
        self.report["data"]["coreChecks"][0]["severity"] = "error"
        self.assert_outcome(True, "post-fix health")

    def test_degraded_report_is_rejected(self):
        self.report["data"].update(posture="degraded_recoverable", healthy=False)
        self.report["data"]["coreChecks"][0]["severity"] = "warning"
        self.assert_outcome(True, "post-fix health")

    def test_non_ok_check_under_ok_topline_is_rejected(self):
        self.report["data"]["coreChecks"][0]["severity"] = "error"
        self.assert_outcome(True, "post-fix health")

    def test_empty_check_population_is_rejected(self):
        self.report["data"]["coreChecks"] = []
        self.assert_outcome(True, "post-fix health")

    def test_missing_health_is_rejected(self):
        self.report["data"].pop("healthy")
        self.assert_outcome(True, "post-fix health")

    def test_empty_report_is_rejected(self):
        self.scenario["report"] = ""
        self.assert_outcome(True, "post-fix health")

    def test_malformed_report_is_rejected(self):
        self.scenario["report"] = "{not-json"
        self.assert_outcome(True, "post-fix health")

    def test_multiple_reports_are_rejected(self):
        self.scenario["report"] = '{}\n' + json.dumps(self.report)
        self.assert_outcome(True, "post-fix health")

    def test_changed_contents_at_same_path_are_rejected(self):
        self.scenario["wrong_bytes"] = True
        self.assert_outcome(True, "undo contents")

    def test_added_filename_is_rejected(self):
        self.scenario["extra_file"] = True
        self.assert_outcome(True, "undo contents")

    def test_audit_and_capture_noise_is_excluded(self):
        self.scenario["excluded_noise"] = True
        self.assert_outcome(False)

    def test_source_wal_change_is_rejected(self):
        # ee.db-shm is excluded and ee.write.lock is classified; the WAL holds
        # source frames and must stay byte-compared.
        self.scenario["wal_changed"] = True
        self.assert_outcome(True, "undo contents")

    def test_write_lock_epoch_advance_is_accepted(self):
        self.scenario["write_lock"] = "00000000000000000007\n"
        self.assert_outcome(False)

    def test_maximum_write_lock_epoch_is_accepted(self):
        self.scenario["write_lock"] = "18446744073709551615\n"
        self.assert_outcome(False)

    def test_overflowing_write_lock_epoch_is_rejected(self):
        self.scenario["write_lock"] = "18446744073709551616\n"
        self.assert_outcome(True, "missing or unreadable")

    def test_nul_terminated_write_lock_is_rejected(self):
        self.scenario["write_lock"] = "00000000000000000007\0"
        self.assert_outcome(True, "missing or unreadable")

    def test_completed_repair_must_leave_the_doctor_lock(self):
        self.scenario["doctor_lock"] = None
        self.assert_outcome(True, "missing or unsafe .doctor.lock")

    def test_doctor_lock_marker_must_match_exactly(self):
        self.scenario["doctor_lock"] = "ee.doctor.persistent_lock.v1\nextra\n"
        self.assert_outcome(True, ".doctor.lock does not match")

    def test_linked_doctor_lock_cannot_supply_the_marker(self):
        external = self.root / "external-marker"
        external.write_bytes(b"ee.doctor.persistent_lock.v1\n")
        (self.workspace / ".ee/.doctor.lock").symlink_to(external)
        self.scenario["doctor_lock"] = None
        self.assert_outcome(True, "missing or unsafe .doctor.lock")

    def test_write_lock_epoch_regression_is_rejected(self):
        self.scenario["write_lock"] = "00000000000000000003\n"
        self.assert_outcome(True, "went backwards")

    def test_invalid_saved_epoch_cannot_hide_a_regression(self):
        (self.workspace / ".fixture_baseline/write-lock.before").write_bytes(b"0\n")
        self.scenario["write_lock"] = "00000000000000000003\n"
        self.assert_outcome(True, "invalid write-lock baseline")

    def test_link_to_live_epoch_cannot_supply_the_baseline(self):
        before = self.workspace / ".fixture_baseline/write-lock.before"
        before.rename(self.root / "original-epoch")
        before.symlink_to(self.workspace / ".ee/ee.write.lock")
        self.assert_outcome(True, "unsafe write-lock baseline")

    def test_absent_marker_must_be_exact_even_without_a_live_lock(self):
        (self.workspace / ".ee/ee.write.lock").rename(self.root / "original-lock")
        (self.workspace / ".fixture_baseline/write-lock.before").write_bytes(b"absent\n\n")
        self.assert_outcome(True, "invalid write-lock baseline")

    def test_unreadable_write_lock_is_rejected(self):
        self.scenario["write_lock"] = "not-an-epoch\n"
        self.assert_outcome(True, "missing or unreadable")

    def test_short_write_lock_is_rejected(self):
        # 20 digits with no trailing newline is not the stored format.
        self.scenario["write_lock"] = "00000000000000000009"
        self.assert_outcome(True, "missing or unreadable")

    def test_missing_write_lock_is_rejected(self):
        self.scenario["write_lock_missing"] = True
        self.assert_outcome(True, "missing or unreadable")

    def test_lock_created_when_absent_at_baseline_is_rejected(self):
        # Move the seeded lock out of the workspace (never unlink), then take
        # a fresh baseline that records it as absent.
        os.replace(self.workspace / ".ee/ee.write.lock", self.root / "moved-baseline.lock")
        prepared = self.run_script("corrupt.sh")
        self.assertEqual(prepared.returncode, 0, prepared.stderr)
        self.scenario["write_lock"] = "00000000000000000001\n"
        self.assert_outcome(True, "absent at the baseline")

    def test_nonzero_fix_exit_is_rejected(self):
        self.scenario["exits"] = {"--fix": 9}
        self.assertEqual(self.assert_outcome(True).returncode, 9)

    def test_nonzero_report_exit_is_rejected(self):
        self.scenario["exits"] = {"report": 7}
        self.assertEqual(self.assert_outcome(True).returncode, 7)

    def test_nonzero_undo_exit_is_rejected(self):
        self.scenario["exits"] = {"--undo": 5}
        self.assertEqual(self.assert_outcome(True).returncode, 5)

    def test_undo_receipt_for_another_run_is_rejected(self):
        self.scenario["undo_changes"] = {"runId": "other"}
        self.assert_outcome(True, "undo receipt")

    def test_undo_skipping_a_recorded_action_is_rejected(self):
        self.scenario["undo_changes"] = {"actionsUndone": 0, "actionsSkipped": 1}
        self.assert_outcome(True, "undo receipt")

    def test_error_beside_healthy_report_is_rejected(self):
        self.report["error"] = {"code": "doctor_runtime_io"}
        self.assert_outcome(True, "post-fix health")

    def test_missing_run_id_is_rejected(self):
        self.scenario["missing_run_id"] = True
        self.assert_outcome(True, "missing completed fix receipt")

    def test_partial_fix_cannot_claim_a_successful_repair(self):
        self.scenario["fix_status"] = "completed_partial"
        self.assert_outcome(True, "missing completed fix receipt")


GUIDANCE_FM = "fm-search_indexes-index_missing"


class GuidanceOnlyContract(unittest.TestCase):
    """doctor_fixture_assert_guidance_only (bd-2oh15 decision C): the fix must
    record guidance, never claim a repair, and leave the finding in place."""

    def setUp(self):
        evidence_root = os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT")
        if evidence_root:
            Path(evidence_root).mkdir(parents=True, exist_ok=True)
        self.root = Path(tempfile.mkdtemp(prefix=self._testMethodName + "-", dir=evidence_root))
        self.workspace = self.root / "workspace"
        (self.workspace / ".ee").mkdir(parents=True)
        self.scenario = {
            "exits": {"--fix": 6},
            "fix_data": {
                "schema": "ee.doctor.fix_summary.v1", "runId": "guidance-control",
                "status": "completed_partial", "fixerDispatchPending": True,
                "actionCount": 1, "fixerResultCount": 1, "attemptedFixerCount": 1,
                "failedFixerCount": 0, "skippedFixerCount": 0,
                "unresolvedCoreCheckCount": 1,
                "unresolvedCoreChecks": [{"name": "search_index", "errorCode": "EE-E300"}],
                "guidanceOnlyFixerCount": 1,
                "fixerResults": [{"findingCode": "search_index_missing",
                                  "operation": "run_index_rebuild",
                                  "outcome": "guidance_recorded", "actionSequence": 1}]},
        }
        self.report = {
            "schema": "ee.response.v2", "success": True, "degraded": [],
            "data": {"command": "doctor", "posture": "degraded_recoverable",
                     "healthy": False, "actionable": [
                         {"name": "search_index", "tier": "core",
                          "severity": "warning", "errorCode": "EE-E300"}]}}
        double = self.root / "doctor-double"
        double.write_text("#!/usr/bin/env bash\nexec " + shlex.quote(sys.executable)
                          + " " + shlex.quote(str(Path(__file__).resolve()))
                          + ' --probe "$@"\n')
        double.chmod(0o700)
        self.env = dict(os.environ, EE_DOCTOR_FIXTURE_TARGET=str(self.workspace),
                        EE_DOCTOR_FIXTURE_RUN_EE="1", EE_DOCTOR_FIXTURE_BINARY=str(double),
                        DOCTOR_ASSERTION_SCENARIO=str(self.root / "scenario.json"),
                        DOCTOR_ASSERTION_CALLS=str(self.root / "calls.jsonl"))
        marker = self.run_helper("doctor_fixture_corrupt", GUIDANCE_FM, "P1", "search_indexes")
        self.assertEqual(marker.returncode, 0, marker.stderr)

    def run_helper(self, helper, *args):
        return subprocess.run(
            ["bash", "-c", 'set -euo pipefail; source "$1"; shift; "$@"',
             "guidance-control", str(HERE / "lib.sh"), helper, *args],
            env=self.env, capture_output=True, text=True, timeout=30, shell=False, check=False)

    def assert_outcome(self, rejected, message=None):
        self.scenario.setdefault("report", json.dumps(self.report))
        (self.root / "scenario.json").write_text(json.dumps(self.scenario))
        result = self.run_helper("doctor_fixture_assert_guidance_only", GUIDANCE_FM,
                                 "search_index_missing", "search_index", "EE-E300", ".ee/index")
        (self.root / "assert.receipt.json").write_text(json.dumps({
            "exit": result.returncode, "stdout": result.stdout,
            "stderr": result.stderr}, indent=2) + "\n")
        print(f"{self._testMethodName}: helper exit={result.returncode}; evidence={self.root}",
              flush=True)
        if rejected:
            self.assertNotEqual(result.returncode, 0, "false green: " + result.stderr)
            if message:
                self.assertIn(message, result.stderr)
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def test_guidance_recorded_and_unchanged_finding_pass(self):
        self.assert_outcome(False)
        calls = [json.loads(row)["phase"] for row in
                 (self.root / "calls.jsonl").read_text().splitlines()]
        self.assertEqual(calls, ["--fix", "report"])

    def test_zero_exit_cannot_hide_required_core_recovery(self):
        self.scenario["exits"]["--fix"] = 0
        self.assert_outcome(True, "must exit 6")

    def test_completed_ok_cannot_hide_required_core_recovery(self):
        self.scenario["fix_data"]["status"] = "completed_ok"
        self.assert_outcome(True, "guidance_recorded")

    def test_pending_flag_cannot_disagree_with_required_core_recovery(self):
        self.scenario["fix_data"]["fixerDispatchPending"] = False
        self.assert_outcome(True, "guidance_recorded")

    def test_required_core_check_must_remain_in_the_summary(self):
        self.scenario["fix_data"]["unresolvedCoreChecks"] = []
        self.assert_outcome(True, "guidance_recorded")

    def test_applied_outcome_is_rejected(self):
        self.scenario["fix_data"]["fixerResults"][0]["outcome"] = "applied"
        self.assert_outcome(True, "guidance_recorded")

    def test_applied_beside_guidance_is_rejected(self):
        self.scenario["fix_data"]["fixerResults"].append(
            {"findingCode": "search_index_missing", "operation": "run_index_rebuild",
             "outcome": "applied", "actionSequence": 2})
        self.assert_outcome(True, "guidance_recorded")

    def test_missing_finding_result_is_rejected(self):
        self.scenario["fix_data"]["fixerResults"] = []
        self.assert_outcome(True, "guidance_recorded")

    def test_zero_guidance_count_is_rejected(self):
        self.scenario["fix_data"]["guidanceOnlyFixerCount"] = 0
        self.assert_outcome(True, "guidance_recorded")

    def test_cleared_finding_is_rejected(self):
        self.report["data"].update(posture="ok", healthy=True, actionable=[])
        self.assert_outcome(True, "no longer reports")

    def test_other_error_code_is_rejected(self):
        self.report["data"]["actionable"][0]["errorCode"] = "EE-E301"
        self.assert_outcome(True, "no longer reports")

    def test_created_index_is_rejected(self):
        self.scenario["create_path"] = ".ee/index"
        self.assert_outcome(True, "created .ee/index")

    def test_nonzero_fix_exit_is_rejected(self):
        self.scenario["exits"] = {"--fix": 9}
        self.assertEqual(self.assert_outcome(True).returncode, 9)

    def test_empty_report_is_rejected(self):
        self.scenario["report"] = ""
        self.assert_outcome(True, "no longer reports")

    def test_multiple_reports_are_rejected(self):
        self.scenario["report"] = '{}\n' + json.dumps(self.report)
        self.assert_outcome(True, "no longer reports")

    def test_marker_only_mode_is_refused(self):
        self.env["EE_DOCTOR_FIXTURE_RUN_EE"] = "0"
        self.assertEqual(self.assert_outcome(True, "marker-only").returncode, 2)

    def blocked_store(self, *, split=False, rebuild=False):
        repair = "ee backup list --workspace ."
        checks = [
            {"name": "database", "tier": "core", "severity": "error",
             "errorCode": "EE-E202", "repair": repair},
            {"name": "search_index", "tier": "core", "severity": "warning",
             "errorCode": "EE-E202"}]
        self.report["data"].update(posture="blocked", actionable=checks,
                                   coreChecks=deepcopy(checks))
        before, after = self.root / "before.json", self.root / "after.json"
        before.write_text((json.dumps(self.report) + "\n") * (2 if split else 1))
        if rebuild:
            checks[1]["repair"] = "ee index rebuild"
        after.write_text("" if split else json.dumps(self.report))
        return self.run_helper("doctor_fixture_assert_store_blocked", "EE-E202",
                               repair, before, after)

    def test_blocked_store_accepts_two_independent_reports(self):
        result = self.blocked_store()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_second_before_cannot_replace_missing_after(self):
        self.assertNotEqual(self.blocked_store(split=True).returncode, 0)

    def test_blocked_store_cannot_recommend_rebuild_after_fix(self):
        self.assertNotEqual(self.blocked_store(rebuild=True).returncode, 0)

    def manual_store(self, *, mode="manual", exit_code=6):
        check = {"name": "database", "errorCode": "EE-E103", "tier": "core",
                 "severity": "error"}
        self.report["data"].update(posture="blocked", actionable=[check], coreChecks=[check])
        self.scenario["report"] = json.dumps(self.report)
        self.scenario["exits"]["--fix"] = exit_code
        self.scenario["fix_data"].update(
            actionCount=0, fixerResultCount=0, attemptedFixerCount=0,
            guidanceOnlyFixerCount=0, fixerResults=[],
            unresolvedCoreChecks=[dict(check, fixMode=mode, fixFinding=None)])
        (self.root / "scenario.json").write_text(json.dumps(self.scenario))
        return self.run_helper("doctor_fixture_assert_report_only",
                               "fm-state_files-workspace-identity-mismatch",
                               "database", "EE-E103", "concise", "-")

    def test_manual_store_requires_no_dispatch(self):
        result = self.manual_store()
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_undispatched_check_cannot_claim_auto_repair(self):
        self.assertNotEqual(self.manual_store(mode="auto_repair").returncode, 0)

    def test_manual_store_cannot_exit_successfully(self):
        self.assertNotEqual(self.manual_store(exit_code=0).returncode, 0)


class UntestedRatchetContract(unittest.TestCase):
    """doctor_fixture_untested_ratchet (bd-2oh15): the one UNTESTED pin every
    counting sub-harness enforces. The real tree must sit exactly at the pin;
    a planted extra untested fixture, and a pin left above reality, must both
    be rejected."""

    def setUp(self):
        evidence_root = os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT")
        if evidence_root:
            Path(evidence_root).mkdir(parents=True, exist_ok=True)
        self.root = Path(tempfile.mkdtemp(prefix=self._testMethodName + "-", dir=evidence_root))
        self.manifest = json.loads((HERE / "manifest.json").read_text())

    def ratchet(self, src, *, stale_pin=False):
        command = ["bash", "-c", 'set -euo pipefail; source "$1"; '
                   'if [ "$3" = stale ]; then DOCTOR_FIXTURE_PIN_UNCLASSIFIED=1; fi; '
                   'doctor_fixture_untested_ratchet ratchet-control "$2"',
                   "ratchet-control", str(HERE / "lib.sh"), str(src),
                   "stale" if stale_pin else "actual"]
        result = subprocess.run(command, capture_output=True, text=True, timeout=60,
                                shell=False, check=False)
        (self.root / "ratchet.receipt.json").write_text(json.dumps({
            "exit": result.returncode, "stdout": result.stdout,
            "stderr": result.stderr}, indent=2) + "\n")
        print(f"{self._testMethodName}: ratchet exit={result.returncode}; evidence={self.root}",
              flush=True)
        return result

    def planted(self, relabel):
        """A fixture source whose manifest relabels ONE fixture, with an empty
        directory per fixture (the ratchet counts directories by label)."""
        src = self.root / "src"
        src.mkdir()
        manifest = deepcopy(self.manifest)
        old, new = relabel
        victim = next(f for f in manifest["fixtures"] if f["label"] == old)
        victim["label"] = new
        (src / "manifest.json").write_text(json.dumps(manifest))
        for fixture in manifest["fixtures"]:
            (src / fixture["id"]).mkdir()
        return src

    def test_real_tree_sits_exactly_at_the_pin(self):
        result = self.ratchet(HERE)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("UNCLASSIFIED (not tested, pin", result.stderr)

    def test_planted_extra_unclassified_is_rejected(self):
        result = self.ratchet(self.planted(("REPAIR", "UNCLASSIFIED")))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("ratchet exceeded", result.stderr)

    def test_planted_extra_unresolved_is_rejected(self):
        result = self.ratchet(self.planted(("NOT-DETECTED", "UNRESOLVED")))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("ratchet exceeded", result.stderr)

    def test_classified_fixture_with_unlowered_pin_is_rejected(self):
        result = self.ratchet(HERE, stale_pin=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("pin is stale", result.stderr)

    def test_new_out_of_scope_id_cannot_satisfy_the_pin(self):
        # Neither untested count changes. The exact-id set must reject it.
        result = self.ratchet(self.planted(("GUIDANCE-ONLY", "OUT-OF-SCOPE")))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("OUT-OF-SCOPE set changed", result.stderr)

    def test_dropping_a_pinned_out_of_scope_id_is_rejected(self):
        result = self.ratchet(self.planted(("OUT-OF-SCOPE", "UNCLASSIFIED")))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("OUT-OF-SCOPE set changed", result.stderr)

    def test_real_tree_prints_the_out_of_scope_line(self):
        result = self.ratchet(HERE)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("OUT-OF-SCOPE (not doctor failure modes; never run, never a pass)",
                      result.stderr)


CRASH_HARNESS = HERE.parent.parent / "scripts" / "verify-crash-recovery.sh"
GUIDANCE_ONLY_FIX = {
    "schema": "ee.response.v2", "success": True, "degraded": [],
    "data": {"schema": "ee.doctor.fix_summary.v1", "status": "completed_partial",
             "runId": "retry-control", "unresolvedCoreCheckCount": 2,
             "actionCount": 1, "fixerDispatchPending": True,
             "fixerResultCount": 1, "attemptedFixerCount": 1, "guidanceOnlyFixerCount": 1,
             "failedFixerCount": 0, "skippedFixerCount": 0,
             "unresolvedCoreChecks": [
                 {"name": "database", "severity": "error", "errorCode": "EE-E200",
                  "fixMode": "auto_guidance", "fixFinding": "database_missing"},
                 {"name": "search_index", "severity": "error", "errorCode": "EE-E300",
                  "fixMode": "manual", "fixFinding": None}],
             "fixerResults": [{"findingCode": "database_missing", "operation": "manual",
                               "outcome": "guidance_recorded", "actionSequence": 1}]}}


class CountingHarnessContract(unittest.TestCase):
    """Run the actual counting scripts with independent stdout, exit and write controls."""

    generic_id = "fm-assertion-control"

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="counting-",
                                         dir=os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT")))
        self.src = self.root / "source"
        self.src.mkdir()
        fixtures = json.loads((HERE / "manifest.json").read_text())["fixtures"]
        self.entries = [row for row in fixtures
                        if row["label"] in ("UNCLASSIFIED", "UNRESOLVED", "OUT-OF-SCOPE")]
        for row in self.entries:
            (self.src / row["id"]).mkdir()
        self.case = {"id": self.generic_id, "label": "REPAIR"}
        self.entries.append(self.case)
        self.double = self.root / "ee-double"
        self.double.write_text(
            '#!/usr/bin/env bash\nset -eu\n'
            'if [ "$1" = "--version" ]; then echo "ee test-double"; exit 0; fi\n'
            '[ "$1" = doctor ] && [ "$2" = --workspace ] || exit 64\n'
            'run=1; if [ -f "$CONTROL/called" ]; then run=2; fi\n'
            'echo "$HOME $TMPDIR" >> "$CONTROL/called"\n'
            'if [ -f "$CONTROL/write-$run" ]; then echo changed >> "$3/.ee/ee.db-wal"; fi\n'
            'echo "diagnostic on stderr" >&2\n'
            'cat "$CONTROL/out-$run"\nexit "$(cat "$CONTROL/exit-$run")"\n')
        self.double.chmod(0o700)
        self.report = {"schema": "ee.response.v2", "success": True,
                       "data": {"command": "doctor", "posture": "ok", "healthy": True,
                                "actionable": [], "coreChecks": [
                                    {"name": "database", "tier": "core", "severity": "ok"}]}}
        self.first = GUIDANCE_ONLY_FIX
        self.second = deepcopy(self.first)
        self.second["data"]["runId"] = "different-run"
        self.chosen = self.root / "chosen"
        self.inherited = self.root / "inherited"
        self.chosen.mkdir()
        self.inherited.mkdir()

    def check_script(self, script, runs, *, passes=False, write=None, target=None, setup_error=False):
        corrupt = self.src / self.case["id"] / "corrupt.sh"
        corrupt.parent.mkdir()
        corrupt.write_text('#!/usr/bin/env bash\nmkdir "$EE_DOCTOR_FIXTURE_TARGET/.ee"\n')
        corrupt.chmod(0o700)
        (self.src / "manifest.json").write_text(json.dumps({"fixtures": self.entries}))
        for index, (body, rc) in enumerate(runs, 1):
            (self.root / f"out-{index}").write_text(
                body if isinstance(body, str) else json.dumps(body))
            (self.root / f"exit-{index}").write_text(str(rc))
        if write:
            (self.root / f"write-{write}").touch()
        env = dict(os.environ, CONTROL=str(self.root), EE_DOCTOR_FIXTURE_BINARY=str(self.double),
                   EE_DOCTOR_FIXTURES_SRC=str(self.src), EE_DOCTOR_FIXTURE_ROOT=str(target or ""),
                   EE_E2E_TMPDIR=str(self.chosen), TMPDIR=str(self.inherited))
        result = subprocess.run(["bash", str(CRASH_HARNESS.with_name(f"verify-{script}.sh"))],
                                env=env, capture_output=True, text=True, timeout=30, check=False)
        (self.root / "stderr").write_text(result.stderr)
        self.assertEqual(result.returncode == 0, passes, f"{self.root}\n{result.stderr}")
        self.assertEqual(list(self.inherited.iterdir()), [])
        if setup_error:
            self.assertFalse((self.root / "called").exists(), result.stderr)
            return
        calls = (self.root / "called").read_text().splitlines()
        self.assertEqual(len(calls), len(runs), result.stderr)
        self.assertTrue(all(line.startswith(str(self.chosen) + "/") and
                            line.endswith(" " + str(self.chosen)) for line in calls), calls)

    def test_key_order_has_no_effect(self):
        self.check_script("metamorphic", [(self.report, 0), (json.dumps(self.report, sort_keys=True), 0)],
                          passes=True)

    def test_empty_output_cannot_pass(self):
        self.check_script("metamorphic", [("", 0)] * 2)

    def test_identical_failures_cannot_pass(self):
        self.check_script("metamorphic", [(self.report, 9)] * 2)

    def test_identical_error_reports_cannot_pass(self):
        self.check_script("metamorphic", [({"schema": "ee.error.v2"}, 0)] * 2)

    def test_empty_core_checks_cannot_pass(self):
        self.report["data"]["coreChecks"] = []
        self.check_script("metamorphic", [(self.report, 0)] * 2)

    def test_changed_finding_cannot_pass(self):
        before = json.dumps(self.report)
        self.report["data"]["coreChecks"][0]["message"] = "different"
        self.check_script("metamorphic", [(before, 0), (self.report, 0)])

    def test_multiple_documents_cannot_pass(self):
        self.check_script("metamorphic", [("{}\n" + json.dumps(self.report), 0)] * 2)

    def test_first_diagnosis_cannot_change_the_store(self):
        self.check_script("metamorphic", [(self.report, 0)] * 2, write=1)

    def test_second_diagnosis_cannot_change_the_store(self):
        self.check_script("metamorphic", [(self.report, 0)] * 2, write=2)

    def test_guidance_only_repeat(self):
        self.check_script("idempotence", [(self.first, 6), (self.second, 6)], passes=True)

    def test_first_failed_fix_cannot_pass(self):
        self.check_script("idempotence", [(self.first, 9), (self.second, 6)])

    def test_exit_zero_for_pending_repair_cannot_pass(self):
        self.check_script("idempotence", [(self.first, 6), (self.second, 0)])

    def test_same_run_twice_cannot_pass(self):
        self.check_script("idempotence", [(self.first, 6)] * 2)

    def test_missing_action_count_cannot_pass(self):
        self.second["data"].pop("actionCount")
        self.check_script("idempotence", [(self.first, 6), (self.second, 6)])

    def test_changed_guidance_cannot_pass(self):
        self.second["data"]["fixerResults"][0]["findingCode"] = "different"
        self.check_script("idempotence", [(self.first, 6), (self.second, 6)])

    def quarantine_runs(self, fixture=FM):
        self.case["id"] = fixture
        first = deepcopy(self.first)
        first["data"].update(
            actionCount=2, fixerResultCount=2, attemptedFixerCount=2,
            fixerResults=[{"findingCode": "workspace_config_malformed_toml",
                           "operation": "quarantine_by_rename", "outcome": "applied",
                           "actionSequence": 1},
                          {"findingCode": "database_unavailable", "operation": "manual",
                           "outcome": "guidance_recorded", "actionSequence": 2}],
            unresolvedCoreChecks=[
                {"name": "database", "errorCode": "EE-E207", "fixMode": "auto_guidance",
                 "fixFinding": "database_unavailable"},
                {"name": "search_index", "errorCode": "EE-E207", "fixMode": "manual",
                 "fixFinding": None}])
        second = deepcopy(self.second)
        second["data"].update(
            status="completed_ok", actionCount=0, fixerResultCount=0, attemptedFixerCount=0,
            fixerResults=[], guidanceOnlyFixerCount=0, fixerDispatchPending=False,
            unresolvedCoreCheckCount=0, unresolvedCoreChecks=[])
        return [(first, 6), (second, 0)]

    def test_quarantine_clears_transient_guidance(self):
        self.check_script("idempotence", self.quarantine_runs(), passes=True)

    def test_quarantine_exception_requires_the_exact_blocked_probes(self):
        runs = self.quarantine_runs()
        runs[0][0]["data"]["unresolvedCoreChecks"][1]["errorCode"] = "EE-E300"
        self.check_script("idempotence", runs)

    def test_quarantine_cannot_leave_the_same_guidance(self):
        first, _ = self.quarantine_runs()
        self.check_script("idempotence", [first, (self.second, 6)])

    def test_quarantine_exception_cannot_apply_to_another_fixture(self):
        self.check_script("idempotence", self.quarantine_runs(self.generic_id))

    def test_applied_batch_then_zero_action_repeat(self):
        complete = dict(self.first["data"], status="completed_ok", unresolvedCoreChecks=[],
                        fixerDispatchPending=False, unresolvedCoreCheckCount=0, guidanceOnlyFixerCount=0)
        first = dict(self.first, data=dict(complete, actionCount=16, fixerResults=[
            {"findingCode": "search_index_stale", "outcome": "applied", "actionSequence": 16}]))
        second = dict(self.first, data=dict(complete, runId="second", actionCount=0, fixerResults=[],
                                            attemptedFixerCount=0, fixerResultCount=0))
        self.check_script("idempotence", [(first, 0), (second, 0)], passes=True)

    def test_lock_refusal_allows_separate_stderr(self):
        refusal = {"schema": "ee.error.v2", "error": {
            "code": "doctor_concurrency_lost", "details": {"phase": "start"}}}
        self.check_script("concurrency", [(refusal, 2)], passes=True)

    def test_lock_refusal_with_wrong_exit_cannot_pass(self):
        refusal = {"schema": "ee.error.v2", "error": {
            "code": "doctor_concurrency_lost", "details": {"phase": "start"}}}
        self.check_script("concurrency", [(refusal, 9)])

    def test_second_fix_cannot_change_store(self):
        self.check_script("idempotence", [(self.first, 6), (self.second, 6)], write=2)

    def test_missing_manifest_directory_prevents_work(self):
        self.entries.append({"id": "fm-missing", "label": "REPAIR"})
        self.check_script("metamorphic", [(self.report, 0)] * 2, setup_error=True)

    def test_duplicate_manifest_id_prevents_work(self):
        self.entries.append(self.entries[-1])
        self.check_script("idempotence", [(self.first, 6), (self.second, 6)], setup_error=True)

    def test_occupied_target_is_untouched(self):
        target = self.root / "occupied"
        (target / self.generic_id).mkdir(parents=True)
        self.check_script("metamorphic", [(self.report, 0)] * 2, target=target, setup_error=True)
        self.assertEqual(list((target / self.generic_id).iterdir()), [])

    def test_linked_ancestor_is_refused(self):
        link = self.root / "alias"
        link.symlink_to(self.inherited)
        self.check_script("metamorphic", [(self.report, 0)] * 2, target=link / "target", setup_error=True)


class CrashRecoveryContract(unittest.TestCase):
    """scripts/verify-crash-recovery.sh (bd-2oh15 ruling c10026): a retry that
    exits 6 passes ONLY in the admissible guidance-only state -- no error
    envelope, every unresolved core check guidance-class, every fixer receipt
    guidance_recorded, and store bytes unchanged. A doctor double stands in for
    ee, so these controls verify the harness, not doctor."""

    def setUp(self):
        evidence_root = os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT")
        if evidence_root:
            Path(evidence_root).mkdir(parents=True, exist_ok=True)
        self.root = Path(tempfile.mkdtemp(prefix=self._testMethodName + "-", dir=evidence_root))
        self.double = self.root / "ee-double"
        self.double.write_text(
            "#!/usr/bin/env bash\n"
            'if [ "$1" = "--version" ]; then echo "ee test-double"; exit 0; fi\n'
            'ws=""; prev=""; for a in "$@"; do [ "$prev" = "--workspace" ] && ws="$a"; prev="$a"; done\n'
            # Publish the first run atomically, then stay alive for SIGKILL.
            # Only the retry may write into the store under test.
            'set -- "$TMPDIR"/ee-doctor-crash-work.*/store-before-retry.sha256\n'
            'if [ ! -f "$1" ]; then\n'
            '  [ "$DOUBLE_START" = "yes" ] || exit 0\n'
            '  dir="$ws/.doctor/runs/first"\n'
            '  mkdir -p "$dir" || exit 1\n'
            '  printf \'%s\\n\' \'{"schema":"ee.doctor.run_state.v2","run_id":"first",'
            '"status":"running","dry_run":false}\' > "$dir/pending" || exit 1\n'
            '  mv "$dir/pending" "$dir/state.json" || exit 1\n'
            '  exec sleep 15\n'
            'fi\n'
            'if [ -n "${DOUBLE_WRITE:-}" ]; then printf x > "$ws/.ee/$DOUBLE_WRITE"; fi\n'
            'cat "$DOUBLE_BODY"\n'
            'exit "$DOUBLE_EXIT"\n')
        self.double.chmod(0o700)

    def run_harness(self, body, exit_code, write=None, start=True):
        (self.root / "body.json").write_text(body if isinstance(body, str) else json.dumps(body))
        # The explicit scratch root wins. Its basename must not hide store
        # changes from the relative-path digest.
        scratch = self.root / ".doctor"
        scratch.mkdir()
        inherited = self.root / "inherited"
        inherited.mkdir()
        env = dict(os.environ, EE_DOCTOR_FIXTURE_BINARY=str(self.double),
                   DOUBLE_BODY=str(self.root / "body.json"), DOUBLE_EXIT=str(exit_code),
                   DOUBLE_START="yes" if start else "no", DOUBLE_WRITE=write or "",
                   TMPDIR=str(inherited), EE_E2E_TMPDIR=str(scratch))
        result = subprocess.run(["bash", str(CRASH_HARNESS)], env=env, capture_output=True,
                                text=True, timeout=60, shell=False, check=False)
        self.assertEqual(list(inherited.iterdir()), [])
        self.assertEqual(len(list(scratch.glob("ee-doctor-crash-work.*/run2.json"))), 1)
        (self.root / "harness.receipt.json").write_text(json.dumps({
            "exit": result.returncode, "stdout": result.stdout,
            "stderr": result.stderr}, indent=2) + "\n")
        print(f"{self._testMethodName}: harness exit={result.returncode}; evidence={self.root}",
              flush=True)
        return result

    def fix_with(self, **changes):
        body = deepcopy(GUIDANCE_ONLY_FIX)
        body["data"].update(changes)
        return body

    def test_guidance_only_exit_6_passes(self):
        result = self.run_harness(GUIDANCE_ONLY_FIX, 6)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("interrupted running doctor", result.stderr)
        self.assertIn("PASS (retry exit=6)", result.stderr)

    def test_retry_without_an_interruption_is_not_crash_recovery(self):
        result = self.run_harness(GUIDANCE_ONLY_FIX, 6, start=False)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("no interrupted running doctor", result.stderr)

    def assert_rejected_retry(self, body, exit_code=6):
        result = self.run_harness(body, exit_code)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("interrupted running doctor", result.stderr)
        self.assertIn(f"unexpected retry result (exit={exit_code},", result.stderr)

    def test_non_guidance_unresolved_entry_fails(self):
        checks = deepcopy(GUIDANCE_ONLY_FIX["data"]["unresolvedCoreChecks"])
        checks[1]["fixMode"] = "auto_repair"
        self.assert_rejected_retry(self.fix_with(unresolvedCoreChecks=checks))

    def test_error_envelope_with_exit_6_fails(self):
        body = {"schema": "ee.error.v2",
                "error": {"code": "doctor_runtime_io", "message": "build doctor index repair"}}
        self.assert_rejected_retry(body)

    def test_non_guidance_fixer_receipt_fails(self):
        receipts = [{"findingCode": "search_index_missing", "operation": "run_index_rebuild",
                     "outcome": "applied", "actionSequence": 1}]
        self.assert_rejected_retry(self.fix_with(fixerResults=receipts, guidanceOnlyFixerCount=0))

    def test_empty_unresolved_set_with_exit_6_fails(self):
        self.assert_rejected_retry(self.fix_with(unresolvedCoreChecks=[], unresolvedCoreCheckCount=0))

    def test_unrelated_guidance_cannot_cover_a_finding(self):
        self.assert_rejected_retry(self.fix_with(fixerResults=[
            {"findingCode": "unrelated", "operation": "manual",
             "outcome": "guidance_recorded", "actionSequence": 1}]))

    def test_wrong_attempt_count_is_rejected(self):
        self.assert_rejected_retry(self.fix_with(attemptedFixerCount=0))

    def test_missing_retry_id_is_rejected(self):
        self.assert_rejected_retry(self.fix_with(runId=""))

    def test_interrupted_receipt_cannot_prove_a_retry(self):
        self.assert_rejected_retry(self.fix_with(runId="first"))

    def test_inconsistent_retry_counts_are_rejected(self):
        self.assert_rejected_retry(self.fix_with(actionCount=0))

    def test_conflicting_start_lock_is_an_expected_refusal(self):
        body = {"schema": "ee.error.v2", "error": {
            "code": "doctor_concurrency_lost", "details": {"phase": "start"}}}
        result = self.run_harness(body, 2)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS (retry exit=2)", result.stderr)

    def test_lock_loss_after_start_is_rejected(self):
        self.assert_rejected_retry({"schema": "ee.error.v2", "error": {
            "code": "doctor_concurrency_lost", "details": {"phase": "finish"}}}, 2)

    def test_configuration_error_is_not_a_lock_conflict(self):
        self.assert_rejected_retry({"schema": "ee.error.v2", "error": {
            "code": "doctor_blast_radius_env_invalid", "details": {"phase": "start"}}}, 2)

    def test_unsafe_run_root_is_an_expected_refusal(self):
        body = {"schema": "ee.error.v2", "error": {"code": "doctor_run_root_symlink_refused"}}
        result = self.run_harness(body, 7)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS (retry exit=7)", result.stderr)

    def test_unrelated_policy_denial_fails(self):
        self.assert_rejected_retry({"schema": "ee.error.v2", "error": {"code": "policy"}}, 7)

    def test_store_byte_change_with_exit_6_fails(self):
        result = self.run_harness(GUIDANCE_ONLY_FIX, 6, write="ee.db")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("changed store bytes", result.stderr)

    def test_completed_retry_still_passes(self):
        body = self.fix_with(status="completed_ok", unresolvedCoreChecks=[],
                             actionCount=0, fixerDispatchPending=False,
                             unresolvedCoreCheckCount=0, guidanceOnlyFixerCount=0,
                             fixerResults=[{"findingCode": "search_index_stale",
                                            "operation": "run_index_rebuild",
                                            "outcome": "idempotent_noop"}])
        result = self.run_harness(body, 0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("PASS (retry exit=0)", result.stderr)

    def test_runtime_io_crash_still_fails(self):
        body = {"schema": "ee.error.v2", "error": {"code": "doctor_runtime_io"}}
        self.assert_rejected_retry(body, 3)


class StandaloneIsolationContract(unittest.TestCase):
    """Observe the first child of each standalone entry point, before any recovery."""

    SHARD = "fm-schema_migrations-shard-fanout-catalog-hash-mismatch"
    AMBIGUOUS = "fm-state_files-workspace-ambiguous-multiple-candidates"
    NESTED = "fm-workspace_config-nested-ee-markers"
    NO_CASS = "fm-cass_integration-cass_not_found"

    def setUp(self):
        self.root = Path(tempfile.mkdtemp(
            prefix="standalone-", dir=os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT"))).resolve()
        self.target = self.root / "worker's workspace"
        self.base = self.target / ".fixture_baseline"
        self.outside = self.root / "unrelated"
        self.outside.mkdir()
        self.probe = self.root / "first-child"
        self.probe.write_text(
            '#!/usr/bin/env bash\n'
            'printf "%s\\n" "$HOME" "$USERPROFILE" "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" '
            '"$XDG_CACHE_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR" "$EE_EMBED_DOWNLOAD" '
            '"${EE_CASS_BINARY:-}" > "$CONTROL/observed"\n'
            'for name in EE_DATABASE_PATH EE_WORKSPACE EE_INDEX_DIR EE_SHARDS_DIR '
            'GIT_INDEX_FILE CASS_DATA_DIR; do\n'
            '    if [ -n "${!name}" ]; then exit 45; fi\n'
            'done\nexit 46\n')
        self.probe.chmod(0o700)
        self.env = dict(PATH=os.environ["PATH"], CONTROL=str(self.root),
                        HOME=str(self.outside), XDG_CONFIG_HOME=str(self.outside),
                        EE_DOCTOR_FIXTURE_TARGET=self.target.name,
                        EE_DOCTOR_FIXTURE_BINARY=str(self.probe), EE_DOCTOR_FIXTURE_RUN_EE="1",
                        EE_EMBED_DOWNLOAD="on")
        for name in ("EE_DATABASE_PATH", "EE_WORKSPACE", "EE_INDEX_DIR", "EE_SHARDS_DIR",
                     "GIT_INDEX_FILE", "CASS_DATA_DIR", "EE_CASS_BINARY"):
            self.env[name] = str(self.outside / name)

    def run_entry(self, fixture, entry, *args):
        return subprocess.run(["bash", str(HERE / fixture / entry), *args], cwd=self.root,
                              env=self.env, capture_output=True, text=True, timeout=60, check=False)

    def check_child(self, result, cass=""):
        self.assertEqual(result.returncode, 46, result.stderr)
        self.assertEqual((self.root / "observed").read_text().splitlines(), [
            str(self.base / "home"), str(self.base / "home"),
            *(str(self.base / "xdg" / name) for name in ("data", "config", "cache", "state", "run")),
            "off", cass])
        self.assertEqual(list(self.outside.iterdir()), [])

    def test_setup_isolates_before_init(self):
        self.check_child(self.run_entry(FM, "corrupt.sh"))

    def test_missing_index_uses_the_same_setup(self):
        self.check_child(self.run_entry("fm-search_indexes-index_missing", "corrupt.sh"))

    def test_assertion_isolates_before_diagnosis(self):
        fixture = "fm-state_files-empty-or-truncated-database"
        self.base.mkdir(parents=True)
        markers = self.target / ".ee/doctor-fixtures"
        markers.mkdir(parents=True)
        (markers / f"{fixture}.json").write_text("{}")
        self.check_child(self.run_entry(fixture, "assert.sh"))

    def test_condition_restores_only_its_deliberate_override(self):
        self.base.mkdir(parents=True)
        selected = self.base / "not-cass"
        selected.write_text("#!/bin/sh\nexit 1\n")
        selected.chmod(0o700)
        result = self.run_entry("fm-cass_integration-cass_unavailable-contract-mismatch",
                                "condition.sh", str(self.probe))
        self.check_child(result, str(selected))

    def shard_condition(self, *, linked=False, outside=False, extra=""):
        directory = self.base / "shard-root/shards"
        directory.mkdir(parents=True)
        shard = directory / "wsp_test.db"
        if linked:
            other = self.outside / "other.db"
            other.touch()
            shard.symlink_to(other)
        else:
            shard.touch()
        relative = shard.relative_to(self.target)
        if outside:
            (self.outside / "other.db").touch()
            relative = Path("../unrelated/other.db")
        (self.base / "shard-path").write_text(f"{relative}\n")
        quoted = subprocess.check_output(["bash", "-c", 'LC_ALL=C printf "%q" "$1"', "quote", str(directory)],
                                         text=True, env=self.env, timeout=30)
        (self.base / "env.sh").write_text(
            f"export EE_SHARD_FANOUT_ENABLED=1\nexport EE_SHARDS_DIR={quoted}\n{extra}")
        return self.run_entry(self.SHARD, "condition.sh", "bash", "-c",
                              'printf "%s\\n" "$EE_SHARDS_DIR" "$EE_SHARD_FANOUT_ENABLED" "${EE_DATABASE_PATH:-}"')

    def test_shard_condition_passes_only_the_local_shard_directory(self):
        result = self.shard_condition()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [str(self.base / "shard-root/shards"), "1", ""])

    def test_shard_condition_refuses_a_linked_database(self):
        result = self.shard_condition(linked=True)
        self.assertEqual(result.returncode, 97, result.stderr)
        self.assertEqual(result.stdout, "")

    def test_shard_condition_refuses_a_traversing_marker(self):
        result = self.shard_condition(outside=True)
        self.assertEqual(result.returncode, 97, result.stderr)
        self.assertEqual(result.stdout, "")

    def test_shard_condition_never_executes_the_saved_environment(self):
        result = self.shard_condition(extra='echo sourced\nexport EE_DATABASE_PATH="$CONTROL/unrelated/db"\n')
        self.assertEqual(result.returncode, 97, result.stderr)
        self.assertEqual(result.stdout, "")

    def test_workspace_condition_never_executes_a_linked_environment(self):
        other = self.base / "other-workspace"
        (other / ".ee").mkdir(parents=True)
        foreign = self.outside / "env.sh"
        foreign.write_text(f'echo sourced\nexport EE_WORKSPACE={shlex.quote(str(other))}\n')
        (self.base / "env.sh").symlink_to(foreign)
        result = self.run_entry(self.AMBIGUOUS, "condition.sh", str(self.probe))
        self.assertEqual(result.returncode, 97, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertFalse((self.root / "observed").exists())

    def test_workspace_conflict_binds_both_roots_to_one_successful_resolution(self):
        other = str(self.base / "other-workspace")
        diagnostic = dict(code="workspace_explicit_environment_conflict", selectedRoot=str(self.target),
                          selectedSource="explicit", conflictingSource="environment", conflictingRoot=other)
        data = dict(schema="ee.workspace.resolve.v1", command="workspace resolve", source="explicit",
                    root=str(self.target), diagnostics=[diagnostic])
        body = dict(schema="ee.response.v2", success=True, data=data)
        for number, reports in enumerate((
                [body], [body, body], [dict(body, error={})], [dict(body, success=False)],
                [dict(body, data=dict(data, diagnostics=[dict(diagnostic, conflictingRoot=str(self.outside))]))],
                [dict(body, data=dict(data, diagnostics=[dict(diagnostic, selectedRoot=other)]))])):
            with self.subTest(number=number):
                report = self.root / f"resolve-{number}.json"
                report.write_text("".join(json.dumps(row) + "\n" for row in reports))
                result = subprocess.run(
                    ["bash", "-c", '. "$1"; doctor_fixture_check_resolution "$2" "$3" "$4"',
                     "resolve", str(HERE / "lib.sh"), str(report), str(self.target), other],
                    cwd=self.root, env=self.env, capture_output=True, text=True, timeout=30, check=False)
                self.assertEqual(result.returncode == 0, number == 0, result.stderr)

    def test_linked_parent_and_multiline_target_refused_before_creation(self):
        alias = self.root / "alias"
        alias.symlink_to(self.outside)
        for target in ("alias/nested", "unrelated/nested\n", "unrelated/../another"):
            with self.subTest(target=target):
                self.env["EE_DOCTOR_FIXTURE_TARGET"] = target
                result = self.run_entry(FM, "corrupt.sh")
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertFalse((self.root / "observed").exists())
                self.assertEqual(list(self.outside.iterdir()), [])
                self.assertFalse((self.root / "another").exists())

    def test_nonempty_target_is_refused_before_isolation(self):
        self.target.mkdir()
        keep = self.target / ".occupied"
        keep.write_text("retain")
        result = self.run_entry(FM, "corrupt.sh")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(list(self.target.iterdir()), [keep])
        self.assertEqual(keep.read_text(), "retain")
        self.assertFalse((self.root / "observed").exists())

    def test_assertion_refuses_linked_baseline_before_writing_reports(self):
        self.target.mkdir()
        self.base.symlink_to(self.outside)
        result = self.run_entry(FM, "assert.sh")
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(list(self.outside.iterdir()), [])
        self.assertFalse((self.root / "observed").exists())

    def prepare_witness(self, fixture):
        self.base.mkdir(parents=True)
        markers = self.target / ".ee/doctor-fixtures"
        markers.mkdir(parents=True)
        (markers / f"{fixture}.json").write_text("{}")

    def test_nested_witness_keeps_selected_binary_after_cd(self):
        self.prepare_witness(self.NESTED)
        (self.base / "child-path").write_text("nested/child\n")
        (self.target / "nested/child/.ee").mkdir(parents=True)
        self.env["EE_DOCTOR_FIXTURE_BINARY"] = "./first-child"
        self.check_child(self.run_entry(self.NESTED, "assert.sh"))

    def test_nested_witness_refuses_traversal_before_resolution(self):
        self.prepare_witness(self.NESTED)
        (self.base / "child-path").write_text("../unrelated\n")
        (self.target / "nested/child/.ee").mkdir(parents=True)
        result = self.run_entry(self.NESTED, "assert.sh")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertFalse((self.base / "resolve-assert.json").exists())
        self.assertFalse((self.root / "observed").exists())

    def test_nested_witness_refuses_linked_parent_before_resolution(self):
        self.prepare_witness(self.NESTED)
        (self.base / "child-path").write_text("nested/child\n")
        (self.outside / "child/.ee").mkdir(parents=True)
        (self.target / "nested").symlink_to(self.outside)
        result = self.run_entry(self.NESTED, "assert.sh")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertFalse((self.root / "observed").exists())

    def test_nested_resolution_requires_both_markers_in_order(self):
        child = str(self.target / "nested/child")
        outer = str(self.target)
        diagnostic = dict(code="workspace_nested_markers", selectedRoot=child, selectedSource="discovered",
                          conflictingSource="discovered", conflictingRoot=outer, markerRoots=[child, outer])
        data = dict(schema="ee.workspace.resolve.v1", command="workspace resolve", source="discovered",
                    root=child, markerPresent=True, diagnostics=[diagnostic])
        body = dict(schema="ee.response.v2", success=True, data=data)
        for number, reports in enumerate((
                [body], [body, body], [dict(body, success=False)], [dict(body, error={})],
                [dict(body, data=dict(data, root=outer))], [dict(body, data=dict(data, markerPresent=False))],
                [dict(body, data=dict(data, diagnostics=[dict(diagnostic, markerRoots=[outer, child])]))],
                [dict(body, data=dict(data, diagnostics=[dict(diagnostic, conflictingRoot=str(self.outside))]))])):
            with self.subTest(number=number):
                report = self.root / f"nested-{number}.json"
                report.write_text("".join(json.dumps(row) + "\n" for row in reports))
                result = subprocess.run(
                    ["bash", "-c", '. "$1"; doctor_fixture_check_resolution "$2" "$3" "$4" discovered',
                     "resolve", str(HERE / "lib.sh"), str(report), child, outer],
                    cwd=self.root, env=self.env, capture_output=True, text=True, timeout=30, check=False)
                self.assertEqual(result.returncode == 0, number == 0, result.stderr)

    def prepare_cass_path(self):
        self.prepare_witness(self.NO_CASS)
        cass = self.root / "cass"
        cass.write_text("#!/bin/sh\nexit 1\n")
        cass.chmod(0o700)
        expected = ":".join(d for d in self.env["PATH"].split(":")
                            if d.startswith("/") and not os.access(Path(d) / "cass", os.X_OK))
        self.env["PATH"] = f"{self.root}:.:relative::{self.env['PATH']}"
        return expected

    def test_cass_condition_filters_caller_path_and_preserves_exit(self):
        expected = self.prepare_cass_path()
        (self.base / "path-without-cass").write_text(expected + "\n")
        result = self.run_entry(self.NO_CASS, "condition.sh", "bash", "-c",
                                'printf "%s\\n" "$PATH" "${EE_CASS_BINARY:-}"; exit 42')
        self.assertEqual(result.returncode, 42, result.stderr)
        self.assertEqual(result.stdout.splitlines(), [expected, ""])

    def test_cass_witnesses_never_use_changed_or_linked_search_paths(self):
        expected = self.prepare_cass_path()
        receipt = self.base / "path-without-cass"
        saved = self.outside / "saved"
        saved.write_text(expected + "\n")
        for path in (f"{self.outside}:{expected}\n", expected + "\nextra\n", None):
            if path is None:
                receipt.rename(self.root / "extra-line")
                receipt.symlink_to(saved)
            else:
                receipt.write_text(path)
            for entry in ("condition.sh", "assert.sh"):
                with self.subTest(entry=entry, linked=path is None):
                    result = self.run_entry(self.NO_CASS, entry, str(self.probe))
                    self.assertEqual(result.returncode, 97, result.stderr)
                    self.assertFalse((self.root / "observed").exists())


class ConditionContract(unittest.TestCase):
    """doctor_fixture_under_condition (bd-2oh15 ruling t2250 R2): a fixture
    whose damage is outside the store's bytes runs every doctor call through
    its condition.sh. Without one, the command runs as given. With one, the
    command runs under the condition and its status comes back, and a
    condition that could not be applied returns 97, which a harness must never
    count as a pass."""

    def setUp(self):
        evidence_root = os.environ.get("EE_DOCTOR_ASSERTION_TEST_ROOT")
        if evidence_root:
            Path(evidence_root).mkdir(parents=True, exist_ok=True)
        self.root = Path(tempfile.mkdtemp(prefix=self._testMethodName + "-", dir=evidence_root))
        self.fm_dir = self.root / "fm-condition-double"
        self.fm_dir.mkdir()
        self.target = self.root / "target"
        self.target.mkdir()

    def under(self, *command):
        script = ('set -euo pipefail; source "$1"; shift; '
                  'status=0; doctor_fixture_under_condition "$@" || status=$?; '
                  'printf "status=%s\\n" "$status"')
        result = subprocess.run(
            ["bash", "-c", script, "condition-control", str(HERE / "lib.sh"),
             str(self.fm_dir), str(self.target), *command],
            capture_output=True, text=True, timeout=60, shell=False, check=False)
        (self.root / "condition.receipt.json").write_text(json.dumps({
            "exit": result.returncode, "stdout": result.stdout,
            "stderr": result.stderr}, indent=2) + "\n")
        print(f"{self._testMethodName}: stdout={result.stdout.strip()!r}; evidence={self.root}",
              flush=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def condition(self, body):
        (self.fm_dir / "condition.sh").write_text(
            "#!/usr/bin/env bash\nset -euo pipefail\n" + body)

    def test_without_condition_the_command_runs_as_given(self):
        out = self.under("bash", "-c", 'printf "ran target=%s\\n" "${EE_DOCTOR_FIXTURE_TARGET:-unset}"; exit 6')
        self.assertIn("ran target=unset", out)
        self.assertIn("status=6", out)

    def test_condition_applies_and_passes_the_status_through(self):
        self.condition('export FIXTURE_CONDITION=applied\n'
                       'printf "condition target=%s\\n" "$EE_DOCTOR_FIXTURE_TARGET"\n'
                       'exec "$@"\n')
        out = self.under("bash", "-c", 'printf "ran %s\\n" "${FIXTURE_CONDITION:-missing}"; exit 6')
        self.assertIn(f"condition target={self.target}", out)
        self.assertIn("ran applied", out)
        self.assertIn("status=6", out)

    def test_condition_not_applied_returns_97_and_skips_the_command(self):
        self.condition('printf "condition: not applied\\n" >&2\nexit 97\n')
        out = self.under("bash", "-c", 'printf "ran anyway\\n"')
        self.assertNotIn("ran anyway", out)
        self.assertIn("status=97", out)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--probe"]:
        sys.exit(doctor_double())
    unittest.main(verbosity=2)
