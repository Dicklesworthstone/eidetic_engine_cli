# fm-state_files-workspace-identity-mismatch

Label: **GUIDANCE-ONLY**

This P0 `state_files` case puts a valid copy of another workspace's database
under the selected root. Doctor must preserve its original binding, report
EE-E103 and leave the local index absent.

[Repair specification](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-workspace-identity-mismatch)
