# fm-graph_subsystem-snapshot-missing

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-graph_subsystem-snapshot-missing` |
| Severity | P1 |
| Subsystem | graph_subsystem |
| Repair spec | [`docs/doctor/repair-specs/graph_subsystem.md#fm-graph_subsystem-snapshot-missing`](../../../docs/doctor/repair-specs/graph_subsystem.md#fm-graph_subsystem-snapshot-missing) |

Label: **GUIDANCE-ONLY**

An empty graph needs no snapshot. After linking two memories, verify that
the store contains one link and no snapshots. The full report must show
`EE-E304` with status `not_found` before and after `--fix`. Doctor records a
refresh recommendation and leaves the store unchanged.
