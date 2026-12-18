# fm-state_files-orphaned-pid-write-lock

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-state_files-orphaned-pid-write-lock` |
| Severity | P1 |
| Subsystem | state_files |
| Repair spec | [`docs/doctor/repair-specs/state_files.md#fm-state_files-orphaned-pid-write-lock`](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-orphaned-pid-write-lock) |

## Round-trip contract

Per `bd-2oh15`, the fixture lifecycle is:

1. `corrupt.sh` builds an isolated corrupt workspace at
   `$EE_DOCTOR_FIXTURE_TARGET` and writes the marker
   `.ee/doctor-fixtures/fm-state_files-orphaned-pid-write-lock.json`, plus a baseline
   `.fixture_baseline/before.sha256`.
2. `assert.sh` requires `EE_DOCTOR_FIXTURE_RUN_EE=1` and a binary in
   `EE_DOCTOR_FIXTURE_BINARY` (it exits 2 without them). It starts the
   holder that `corrupt.sh` wrote (`.fixture_baseline/hold-write-lock.py`: an
   exclusive `flock(2)` on `.ee/ee.write.lock`, then no progress). It stops the
   holder before returning, so no process outlives the fixture. Its
   independent witness is a second non-blocking flock being refused. `ee
   doctor` must report posture `blocked` with `database` `EE-E201` (locked,
   "write lock is currently held") without waiting for the writer. It then runs
   `doctor_fixture_assert_guidance_only` in `lib.sh`: an unscoped
   `ee doctor --fix` exits 6 recording only `database_locked` manual guidance
   (never `database_corrupted` or `database_unavailable`), and the lock is
   still reported afterwards. With the holder stopped, doctor is healthy and
   the content digest is unchanged. The fixture records elapsed time and requires
   both the initial probe and the fix-plus-follow-up phase to finish within 30 s;
   entering even one 38 s stagnant-writer wait fails this regression. The fixture
   needs `python3` on `PATH`.

The fixture retains its evidence under the isolated workspace. The writer
releases the lock when it exits. No repair or undo is needed.

## Wiring status

Label: **GUIDANCE-ONLY** (repair spec and `manifest.json`; PINNED-DEFECT
bd-ixxzq until its classifier fix). The orphan as named self-heals: the kernel
releases a flock when its process dies. So the fixture is re-scoped to a LIVE
holder that makes no progress (bd-2oh15 c9984/c9986). Doctor now reports that
held lock as `EE-E201` and records wait-for-the-writer guidance; nothing is
repaired, which is correct for an undamaged store.
There is no per-FM fix: `ee doctor --fix --only <id>` is a usage error,
because `--fix` declares a conflict with `--only`.
`scripts/verify-undo.sh` runs this fixture with `EE_DOCTOR_FIXTURE_RUN_EE=1`
using the binary selected by the safety harness.
`scripts/verify-idempotence.sh`, `scripts/verify-metamorphic.sh` and
`scripts/verify-concurrency.sh` run every doctor call through `condition.sh`,
which starts the holder, confirms the lock is held, and stops it afterwards. If the holder cannot take the lock, the run
counts as `condition_not_applied` and the harness fails.
