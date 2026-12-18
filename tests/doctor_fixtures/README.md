# Doctor Fixture Suite

This directory holds per-failure-mode fixtures for the `ee doctor --fix`
surface. Each fixture has:

- `README.md` with the failure-mode id, severity, subsystem, and repair-spec source.
- `corrupt.sh` to build an isolated corrupt workspace state.
- `assert.sh` to validate the fixture state and, when explicitly enabled, run the public doctor flow.

The shell drivers retain their evidence under the chosen temporary root.
The reservation fixture creates a disposable Git repository inside its
workspace. The Rust contract test `tests/doctor_fixtures_contract.rs` validates the triplets, the
labels and the repair specs against `docs/doctor/` (see
[`docs/doctor/README.md`](../../docs/doctor/README.md) for the labels, the spec
fields and the scored population in `docs/doctor/failure_mode_scores.jsonl`).

Run an individual fixture with a native binary in a fresh, isolated workspace.

```bash
(
  set -euo pipefail
  umask 077
  source scripts/lib/e2e_tmproot.sh
  TMPDIR="$(e2e_temp_root)"
  export TMPDIR
  scratch="$(mktemp -d "$TMPDIR/doctor-example.XXXXXX")"
  ee_isolate_data_dirs "$scratch/runtime"
  export EE_DOCTOR_FIXTURE_TARGET="$scratch/workspace"
  export EE_DOCTOR_FIXTURE_BINARY=/path/to/ee
  export EE_DOCTOR_FIXTURE_RUN_EE=1
  fixture=tests/doctor_fixtures/fm-state_files-sqlite-wal-shm-sidecar-drift
  "$fixture/corrupt.sh" && "$fixture/assert.sh"
)
```

Standalone setup requires an empty target. Setup, assertions and conditions
use the target's `.fixture_baseline` for private home and XDG directories.
They clear inherited database, workspace, index, Git and CASS paths before
applying any deliberate fixture overrides. Use a fresh target for each case
and keep it in place between setup and assertions.

The WAL example requires the real binary and checks that Doctor preserves
disputed state. A guidance-only result has no repair to undo. The safety
harness sets the same flag and binary for `scripts/verify-undo.sh`.

`run_all.sh` runs the undo suite with `EE_DOCTOR_FIXTURE_RUN_EE=1`.
Each counting script checks the manifest against the fixture directories
before setup. Standalone invocations get a fresh workspace root. An explicit
`EE_DOCTOR_FIXTURE_ROOT` must have room for new per-fixture directories.
The safety wrapper uses a separate child directory for each phase and
passes its selected `EE_SAFETY_HARNESS_FIXTURE_DIR` to the scripts.

Run all five phases against the binary built from a committed source export
with the focused integration test. The test checks strict mode, the phase
events and the parent home directory. It runs separately from the fast
wiring checks because it creates real stores for each phase.

```bash
scripts/rch_verify.sh --pinned-franken-stack --treeish HEAD -- \
  cargo test --locked --test integration_a_d \
  doctor_safety_harness_wiring::strict_doctor_safety_harness -- --ignored --exact
```

The shared helper requires one successful doctor response with `posture: ok`,
`healthy: true`, a nonempty `coreChecks` array containing only `ok` checks, and
no actionable checks. A successful process exit alone is insufficient.
Undo must identify the repaired run and account for all its actions without
skips or errors. It also compares a digest of regular-file paths **and their
contents** against the baseline captured by `corrupt.sh`. The digest uses the
audit and capture exclusions in `lib.sh`. It does not check permissions, symlinks, or empty
directories. Baselines made by the old filename-only helper must be recaptured.

Repeat diagnosis requires two successful reports with nonempty core checks
and unchanged workspace bytes after each read. Repeat repair checks distinct
run IDs, matching exit codes (0 for complete, 6 for partial), stable guidance
and zero further repairs. In both invalid TOML cases, quarantine removes the
cause of the database guidance. The next fix must have zero results.
The contention check requires a live lock holder
and a single `doctor_concurrency_lost` refusal at startup with exit 2.

Run the assertion-helper regression controls directly.

```bash
python3 tests/doctor_fixtures/assertion_contract.py
```

`scripts/run-safety-harness.sh` also executes these controls before running the
per-FM harnesses. They use a doctor test double to plant unhealthy/missing
reports, unsuccessful process exits, and incomplete byte restoration, alongside
valid round trips. They retain their workspaces and receipts under temporary
scratch, or under `EE_DOCTOR_ASSERTION_TEST_ROOT` when provided.

`scripts/verify-crash-recovery.sh` launches the selected binary in a private
workspace. It requires a SIGKILL exit and a matching run record still marked
`running`. A first process that finishes before interruption fails the check
even if its retry succeeds. This exercises interruption during the doctor
lifecycle. The empty workspace cannot demonstrate recovery of a half-written
database. The Python controls exercise the harness separately with a test double.

The suite remains incomplete (bd-2oh15): `fm-search_indexes-index_missing` now
initializes a real workspace, requires a healthy baseline, preserves the index
by moving it aside, and requires a real `EE-E300` diagnostic. Since the
option-A doctor index repair, its `assert.sh` asserts the full repair round
trip, verified against a real doctor in both directions. The shared content
digest excludes `ee.db-shm` and checks `ee.write.lock` by its semantics
(present, epoch >= baseline); everything else stays byte-compared.
`doctor_fixture_assert_guidance_only` checks failure modes whose repair doctor
can only describe (the truncated-database fixture uses it). The fixtures
labelled REPAIR, GUIDANCE-ONLY and NOT-DETECTED in `manifest.json` build their
named corruption for real (NOT-DETECTED and PINNED-DEFECT pin a gap and are not
coverage).
Both UNCLASSIFIED and UNRESOLVED counts are pinned to zero in `lib.sh`.
Only the two OUT-OF-SCOPE fixtures still write markers alone. The graph
fixtures verify guidance for missing and stale snapshots. A limited CASS
binary is a healthy advisory that causes no fixer dispatch.

The shared helper checks the full core health report after a completed fix.
Each fixture must separately demonstrate its own detector and repair. Fixture
IDs are not valid `doctor --only` selectors.
