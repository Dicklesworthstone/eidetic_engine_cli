# fm-state_files-invalid-database-header

Label: **GUIDANCE-ONLY**

This P0 `state_files` case changes only the first byte of a checkpointed
database copy. Doctor should report a header error, leave the damaged file
intact and withhold index repairs.

[Repair specification](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-invalid-database-header)
