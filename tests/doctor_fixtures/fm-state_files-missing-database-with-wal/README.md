# fm-state_files-missing-database-with-wal

Label: **GUIDANCE-ONLY**

This P0 `state_files` case compares fresh setup with a surviving write-ahead
log from a populated database. The main file must stay absent. Doctor should
direct the operator to backups and preserve every byte of the WAL.

[Repair specification](../../../docs/doctor/repair-specs/state_files.md#fm-state_files-missing-database-with-wal)
