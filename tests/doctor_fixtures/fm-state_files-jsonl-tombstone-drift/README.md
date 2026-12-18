# fm-state_files-jsonl-tombstone-drift

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-state_files-jsonl-tombstone-drift` |
| Severity | P1 |
| Subsystem | state_files |
| Repair spec | [`docs/doctor/repair-specs/state_files.md#fm-state_files-jsonl-tombstone-drift`](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-jsonl-tombstone-drift) |

## Round-trip contract

1. `corrupt.sh` creates a private two-issue tracker with `br`, tombstones one
   issue and verifies the synchronized export. It then restores the earlier
   export and requires a hash or sync warning from `br doctor`.
2. `assert.sh` uses `sqlite3 -readonly` and jq to confirm that the same issue
   is deleted in SQLite and live in JSONL. Both files still contain two rows.
   The untouched issue may use different spellings of UTC in the two stores.
3. `ee doctor --full` must report advisory `EE-E210` with healthy core checks
   before and after `--fix`. The only action records guidance to export
   the authoritative database. Both files must remain byte-identical.

Label: **GUIDANCE-ONLY**

This fixture runs under the [safety harness](../README.md)
with `EE_DOCTOR_FIXTURE_RUN_EE=1`. It requires `br`, `sqlite3` and jq.
