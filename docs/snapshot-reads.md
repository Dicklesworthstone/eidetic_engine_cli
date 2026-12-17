# Historical `Snapshot(n)` Reads Across Records, Indexes, Graph, and Pack Cache

## Overview

`--read-fence snapshot:<N>` (and the library entry points in `ee::core::snapshot_store`)
replays a verified immutable historical workspace cut at generation `N` across
`search`, `pack` / `context` (batch, `--stream`, and `--query-file`), and `why`.

Key invariants:

1. **Immutable record cut selection**: `ee diag store-integrity --capture-snapshot`
   (or `capture_workspace_snapshot`) checkpoints the workspace database and stores
   an immutable generation-`N` SQLite copy at `<store_dir>/snapshots/gen-<N:020>/records/ee.db`
   pinned by BLAKE3 digest in `manifest.json` (`ee.workspace_snapshot.v1`).
   `records/ee.db` is never mutated after capture.
2. **Never substitute live records**: If generation `N` was never captured, has been
   compacted (`ee diag store-integrity --compact-snapshot <N>` /
   `compact_workspace_snapshot`), or fails digest/generation verification, all
   retrieval surfaces fail closed with exit code `6` (`UnsatisfiedDegradedMode`),
   `degraded[0].code = "snapshot_unavailable"`, and
   `data.readFence.verdict = "snapshot_unavailable"` before emitting any output
   file or stream frame.
3. **Derived asset compatibility and bounded reconstruction**: Search index, graph
   snapshot, and pack cache assets are accepted only when their recorded generation
   equals `N` and matches the immutable cut and present authorization digest.
   When derived assets are missing or mixed across generations (for example an old
   index at `N-1` alongside a newer graph and pack cache at `N+1`), `resolve_workspace_snapshot`
   rebuilds generation-`N` derived views strictly from eligible generation-`N`
   source records inside `views/<auth_digest_prefix>/` when permitted and within
   `SnapshotRebuildPolicy` bounds (`max_source_records`, `max_rebuild_bytes`), or
   fails closed with `snapshot_unavailable` (`rebuild_disallowed` /
   `rebuild_over_budget`) before any partial stream is emitted.
4. **Present authorization and withdrawals remain in force**: Every `Snapshot(N)`
   read loads `PresentAuthorizationOverlay` from the live workspace store (durable
   session exclusions, denied evidence spans, pending/rejected quarantine holds,
   workspace `source_access_withdrawals.json`, and any caller `EvidenceScope`)
   before serving or reconstructing derived views. Withdrawn sources are stripped
   from the derived view without mutating the immutable record cut.
5. **Scope-bound and authorization-epoch-bound cursors**: Both `PaginationCursor`
   (`ee pack --query-file` and `run_snapshot_pack`) and `ee.cursor.v1` continuation
   cursors (`--max-output-tokens` + `--cursor`) bind authorized scope, present
   authorization/withdrawal digest, and pinned snapshot generation. Withdrawing
   source access mid-pagination or replaying a cursor under another scope fails
   closed instead of accepting a stale grant.
