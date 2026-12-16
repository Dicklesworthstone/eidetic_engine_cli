# fm-state_files-sqlite-wal-shm-sidecar-drift

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-state_files-sqlite-wal-shm-sidecar-drift` |
| Severity | P0 |
| Subsystem | state_files |
| Repair spec | [`docs/doctor/repair-specs/state_files.md#fm-state_files-sqlite-wal-shm-sidecar-drift`](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-sqlite-wal-shm-sidecar-drift) |

Label: **GUIDANCE-ONLY**

Run the [fixture commands](../README.md) in an empty, disposable target.
`corrupt.sh` records two memories in one workspace and saves the populated
WAL before the first checkpoint. The healthy checkpointed store must show
both memory IDs and agree with the published index. Pairing a copy of its
main file with the first WAL must hide only the second ID and put the
visible database generation behind that same index.

`assert.sh` requires `EE_DOCTOR_FIXTURE_RUN_EE=1`. It checks the database
and index for EE-E207 before and after `doctor --fix`. The repair command
must exit 6 with manual guidance and preserve both files and the index.
Both a preview and a direct truncate checkpoint must also exit 6, report
the generation conflict and leave the same bytes intact. The two healthy
checkpoints during setup exercise the successful path.
There is no repair to undo. The original pair and reports remain under
`.fixture_baseline`. A valid old WAL with no independent newer generation
is outside the scope of this detector.
