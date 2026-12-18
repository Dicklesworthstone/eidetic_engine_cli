# cass_integration repair specs

Repair specs for the `cass_integration` fixtures under `tests/doctor_fixtures/`.
Labels, fields and the coverage rule are defined in
[`docs/doctor/README.md`](../README.md).

## fm-cass_integration-cass_not_found

- **Label:** GUIDANCE-ONLY (report-only)
- **Severity:** P1. Scored P1 as `pop-cass-absent` in `docs/doctor/failure_mode_scores.jsonl`: cass is an optional integration, and its absence disables session import only. The manifest said P0 until the bd-2oh15 c9891 ruling (the rubric governs).
- **Detector:** `cass` reports EE-E506, in `doctor --full` only. Concise doctor shows nothing.
- **Real trigger:** The failure is environmental. `corrupt.sh` records, in `.fixture_baseline/path-without-cass`, the current `PATH` with every directory holding a `cass` executable removed; doctor runs under that `PATH`.
- **Repair:** None. EE-E506 has no dispatch in `doctor_fix_json`, so `--fix` reports 0 actions.
- **Undo:** Not applicable: nothing is written.
- **Oracle:** `doctor_fixture_assert_report_only` for `cass` EE-E506 in full mode: detected before and after `--fix`, 0 actions.
- **Negative control:** `corrupt.sh` refuses to run if `jq` or `shasum` would also disappear from the reduced `PATH`, so the finding cannot come from a broken environment.
- **Pinned sha:** 9188a0661, measured on the ab83e3f23 release binary.

## fm-cass_integration-cass_unavailable-contract-mismatch

- **Label:** GUIDANCE-ONLY
- **Severity:** P1. Scored P1 as `pop-cass-contract_mismatch`.
- **Detector:** The full `cass` advisory carries EE-E507, `cass_limited` and severity `ok`.
- **Real trigger:** Set `EE_CASS_BINARY` to an executable with a disallowed basename. The executable leaves evidence if invoked.
- **Repair:** The full report recommends `cass health`. Dispatch skips healthy checks before resolving their fixer, so `--fix` records zero actions.
- **Undo:** No change to restore. Check the original store digest.
- **Oracle:** Require EE-E507 before and after the fix, a healthy core, no fixer results and no execution of the rejected path.
- **Negative control:** With no CASS binary on PATH and no override, the same workspace reports EE-E506.
- **Pinned sha:** Verified with 0.20.1 at `31bd1e1ff5` under Bash 3.2 and 5.
