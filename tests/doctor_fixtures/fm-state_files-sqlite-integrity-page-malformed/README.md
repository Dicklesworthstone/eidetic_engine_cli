# fm-state_files-sqlite-integrity-page-malformed

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-state_files-sqlite-integrity-page-malformed` |
| Severity | P0 |
| Subsystem | state_files |
| Repair spec | [`docs/doctor/repair-specs/state_files.md#fm-state_files-sqlite-integrity-page-malformed`](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-sqlite-integrity-page-malformed) |

## Round-trip contract

Label: **GUIDANCE-ONLY**

1. `corrupt.sh` requires an empty `EE_DOCTOR_FIXTURE_TARGET`. It builds a
   healthy workspace and checkpoints its database in `.fixture_baseline/`.
   A new copy has one byte changed on the root page of `idx_memories_kind`.
   The store header, schema and workspace row remain readable.
2. `assert.sh` requires `EE_DOCTOR_FIXTURE_RUN_EE=1`. It confirms that SQLite
   detects corruption and that Doctor reports `blocked` and `EE-E202`.
   When another workspace addresses the same store, its fix plan must still
   report corruption and withhold initialization and index rebuilding.
3. Both `ee migrate shard-fanout --dry-run` and apply must refuse the
   damaged source before creating a rollback image, catalog or shard.
4. `ee doctor --fix` must exit 6 and record one manual `database_corrupted`
   finding. The workspace content digest and SQLite diagnosis must remain
   unchanged and no index rebuild may be scheduled.

The integration test in `tests/doctor_fixtures_contract.rs` supplies
`EE_DOCTOR_FIXTURE_BINARY` from Cargo and runs both scripts in fresh storage.
Python's SQLite module checks the fixture independently of the CLI.
