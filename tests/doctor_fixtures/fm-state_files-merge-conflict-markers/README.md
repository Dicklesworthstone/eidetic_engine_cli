# fm-state_files-merge-conflict-markers

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-state_files-merge-conflict-markers` |
| Severity | P1 |
| Subsystem | state_files |
| Repair spec | [`docs/doctor/repair-specs/state_files.md#fm-state_files-merge-conflict-markers`](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-merge-conflict-markers) |

## Round-trip contract

Per `bd-2oh15`, the fixture lifecycle is:

1. `corrupt.sh` builds an isolated corrupt workspace at
   `$EE_DOCTOR_FIXTURE_TARGET` and writes the marker
   `.ee/doctor-fixtures/fm-state_files-merge-conflict-markers.json`, plus a baseline
   `.fixture_baseline/before.sha256`.
2. `assert.sh` requires Doctor to report EE-E101 for the conflict markers
   in `.ee/config.toml`. The first fix quarantines the file by rename and
   records database guidance. The original inspection could not select
   the database, so the command exits 6 with `completed_partial`.
3. A fresh diagnosis must be healthy. Undo must restore the original
   bytes and reproduce EE-E101.

## Wiring status

Label: **REPAIR**. The [safety harness](../README.md) also checks that a
second fix has no actions in a separate repeat-repair run.
