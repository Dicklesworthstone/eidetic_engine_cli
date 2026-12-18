# fm-graph_subsystem-snapshot-stale

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-graph_subsystem-snapshot-stale` |
| Severity | P1 |
| Subsystem | graph_subsystem |
| Repair spec | [`docs/doctor/repair-specs/graph_subsystem.md#fm-graph_subsystem-snapshot-stale`](../../../docs/doctor/repair-specs/graph_subsystem.md#fm-graph_subsystem-snapshot-stale) |

Label: **GUIDANCE-ONLY**

Publish a one-link snapshot, add another link and rebuild the search index.
The store must retain both links and its generation-one snapshot. The full
report must show `EE-E304` with status `stale` before and after `--fix`.
Doctor records one refresh recommendation and leaves the database unchanged.
