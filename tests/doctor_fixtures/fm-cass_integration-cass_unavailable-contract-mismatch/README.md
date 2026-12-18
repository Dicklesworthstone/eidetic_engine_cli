# fm-cass_integration-cass_unavailable-contract-mismatch

| Field | Value |
| --- | --- |
| Failure-mode id | `fm-cass_integration-cass_unavailable-contract-mismatch` |
| Severity | P1 |
| Subsystem | cass_integration |
| Repair spec | [`docs/doctor/repair-specs/cass_integration.md#fm-cass_integration-cass_unavailable-contract-mismatch`](../../../docs/doctor/repair-specs/cass_integration.md#fm-cass_integration-cass_unavailable-contract-mismatch) |

Label: **GUIDANCE-ONLY**

First confirm that absent CASS reports `EE-E506`. Then point `EE_CASS_BINARY`
at an executable with a disallowed name. The full report must show the
`cass_limited` advisory (`EE-E507`) while core health stays green. The fixture
checks that the executable never runs, the store stays intact and `--fix`
dispatches no fixers.
