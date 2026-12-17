# Typed Evidence Outcomes and 0.19.0 -> 0.20.1 Reconciliation

This document reconciles the current `0.20.1` library and packaged CLI behavior
against the historical `0.19.0` isolated-workspace observations and defines the
exit-code-independent typed outcome contract (`ee.evidence_outcome.v1` and
`ee.proof.outcome_view.v1`).

## Typed Outcome Contract

Every memory and proof surface exports a structured `TypedEvidenceOutcome`
(`ee.evidence_outcome.v1`) independent of process exit codes:

- **`status`**: `verified`, `observed`, `empty`, `missing_store`, `not_found`,
  `abstained`, `conflicting`, `already_recorded`, `stale_source`, `failed`,
  `in_flight`, or `unknown`.
- **`coverage`**: `complete`, `incomplete`, or `unknown`. Whenever
  `incompleteCoverageReasons` is non-empty, `coverage` cannot be `complete`,
  `verified` is forced to `false`, and empty/abstained/unvalidated states
  preserve an explicit `unknown` rather than claiming verified absence.
- **`sourceValidity`**: `valid`, `missing_anchor`, `stale`, `invalid`,
  `not_applicable`, or `unknown`.
- **`runIdentity`**: stable identifiers (`runId`, `fingerprintId`,
  `workspaceId`, `entityId`, `sourceHash`, `commandHash`, `idempotencyKey`).
- **`verified`**: `true` only when independently validated with complete
  coverage and valid sources (never `true` for unverified memory claims,
  missing/stale anchors, or unvalidated proof admission verdicts).
- **`passiveReadOnly`**: `true` on all passive read surfaces (`resume`,
  `orient`, `pack --read-only`, `ask --read-only`, `why`, `proof admit`,
  `proof status`). Passive reads never execute proofs or mutate workspace
  evidence stores.

## Reconciliation Matrix: 0.19.0 Historical Fixtures vs. 0.20.1

| Fixture | 0.19.0 Observed Behavior | 0.20.1 CLI Behavior | 0.20.1 Typed Outcome (`ee.evidence_outcome.v1`) | Intentional Version Changes |
| --- | --- | --- | --- | --- |
| `resume` before `init` | Exited `0` with `resume_no_session_evidence`; did not create `.ee/`. | Still exits `0` with `resume_no_session_evidence` and creates no `.ee/`. Now also emits `continuityState: "missing"`, `evidenceLedger`, and `scopeEnforcement` (strict `--embedded` disables adjacent-store discovery). | `status: missing_store`, `coverage: incomplete`, `sourceValidity: unknown`, `verified: false`, `reasonCodes` includes `resume_no_session_evidence` and `store_uninitialized`. | Additive epistemic ledger and strict `--embedded` scope added while retaining exit `0` and all 8 required `ee.resume.v1` keys. |
| `orient --fast` and `pack --read-only` (and `ask`, `why`) before `init` | Exited `10` (`workspace_store_missing`); created no `.ee/`. | Unchanged: exits `10` (`ProcessExitCode::WorkspaceStoreMissing`) with error code `workspace_store_missing` and zero filesystem writes. | `status: missing_store`, `coverage: incomplete`, `sourceValidity: unknown`, `verified: false`, `reasonCodes: ["workspace_store_missing"]`. | Preserved; library callers now receive identical `WorkspaceStoreMissing` / `TypedEvidenceOutcome` parity without relying on exit code `10`. |
| Initialized empty workspace (`pack --read-only`, `resume`, `ask --read-only`) | `pack --read-only` exited `0` with `0` selected items. | `pack --read-only` exits `0` with `0` items; `resume` exits `0` with `continuityState: "empty"`; `ask --read-only` exits `0` with `abstained: true` and `0` candidates scanned. Zero mutations in read-only mode. | `status: empty`, `coverage: complete` (for complete lexical inspection), `sourceValidity: not_applicable`, `verified: false` (no non-use proof). Under incomplete coverage (e.g., offline semantic fallback on non-empty corpus abstention), `status` becomes `unknown`. | Explicit distinction between uninitialized (`missing_store`), complete empty (`empty`), and incomplete coverage (`unknown`). |
| `pack --read-only` (and `why`) with missing source anchor | `pack` exited `0` and returned 1 hit with `memory_drift_source_missing`. | Preserved: `pack --read-only` exits `0`, returns the hit with `freshnessFacets` marking the missing anchor and emits `memory_drift_source_missing` in `degraded[]`; `why` surfaces `provenanceHealth.health: "missing"`. | `status: stale_source`, `sourceValidity: missing_anchor`, `verified: false`, `reasonCodes` includes `memory_drift_source_missing`. | Current verification is explicitly withheld via `verified: false` and `sourceValidity: missing_anchor` across both library and CLI. |
| `remember` same-key retry vs. changed-payload conflict | Same-key retry returned `already_recorded` without reinforcement; changed payload exited `1` with `remember_idempotency_conflict`. | Preserved: same-key retry exits `0` with `status: "already_recorded"`, `reinforced: false`, `persisted: false`, and unchanged memory/reinforcement counts; changed payload exits `1` (`ProcessExitCode::Usage`) with `remember_idempotency_conflict` and zero DB mutation. | Retry: `status: already_recorded`, `runIdentity.idempotencyKey` + `entityId`. Conflict: `status: conflicting`, `sourceValidity: invalid`, `reasonCodes: ["remember_idempotency_conflict"]`. | Preserved; exported as `RememberOutcome::typed_outcome()` and `TypedEvidenceOutcome::from_domain_error()`. |
| Proof broker admission (`proof admit`, `proof status`) | Broker admission only reported `wait_for_inflight`, `dispatch_allowed`, or `reuse_existing` without validating the referenced run record. | Now invokes the shared library evaluator (`evaluate_proof_admission` / `evaluate_proof_status`), accepts optional `--runs-json` and `--evidence-json`, and emits additive `ledgerVerification`, `outcome`, `proofSucceeded`, and `proofExecutionTriggered: false`. | `wait_for_inflight` -> `in_flight` (`proofSucceeded: false`); `dispatch_allowed` -> `unknown` / `not_executed` (`proofSucceeded: false`); `reuse_existing` -> `verified` (`proofSucceeded: true`) ONLY when the referenced run record exists and passes independent validation, otherwise `unknown` (`missing_run_record`) or `failed` (`verified_failed` / `rejected_unusable`). | Intentional additive enrichment separating admission policy from independently validated verification ledger outcomes. |

## Passive Read Non-Execution Guarantee

Passive reads (`resume`, `orient`, `pack --read-only`, `ask --read-only`,
`why`, `proof admit`, and `proof status`) never spawn `cargo`, `rch`, `lake`,
`tlc`, `scripts/rch_verify.sh`, or any proof-verification command. Proof
execution remains strictly confined to explicit verification entry points.
