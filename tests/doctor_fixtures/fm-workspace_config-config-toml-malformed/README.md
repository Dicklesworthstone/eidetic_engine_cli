# fm-workspace_config-config-toml-malformed

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-workspace_config-config-toml-malformed` |
| Severity | P1 |
| Subsystem | workspace_config |
| Repair spec | [`docs/doctor/repair-specs/workspace_config.md#fm-workspace_config-config-toml-malformed`](../../../docs/doctor/repair-specs/workspace_config.md#fm-workspace_config-config-toml-malformed) |

## Round-trip contract

Per `bd-2oh15`, the fixture lifecycle is:

1. `corrupt.sh` builds an isolated corrupt workspace at
   `$EE_DOCTOR_FIXTURE_TARGET` and writes the marker
   `.ee/doctor-fixtures/fm-workspace_config-config-toml-malformed.json`, plus a baseline
   `.fixture_baseline/before.sha256`.
2. `assert.sh` requires EE-E101 for the malformed `.ee/config.toml`.
   Doctor quarantines the file by rename. It also records guidance for
   the database it could not inspect with the invalid configuration.
   Expect two actions and exit 6 with `completed_partial`.
3. A fresh diagnosis must be healthy. Undo restores the damaged
   configuration byte for byte and Doctor must report EE-E101 again.

## Wiring status

Label: **REPAIR**. The [safety harness](../README.md) also checks the
second fix on a separate copy. It must record zero actions.
