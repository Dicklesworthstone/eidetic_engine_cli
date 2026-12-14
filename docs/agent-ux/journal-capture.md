# Agent Journal Capture

`ee journal` is the working-tier capture lane for observations that are useful
to review later but are not yet durable memory. It is append-only by default,
redacted before storage, and intentionally excluded from the search index until
a reviewed distillation or remember command promotes the evidence.

## Decision Table

| Need | Use | Why |
|---|---|---|
| Raw observation during a live session | `ee journal append` | Low-friction capture without claiming the text is durable guidance. |
| Confirmed rule, fact, decision, or failure lesson | `ee remember` | Writes a durable searchable memory with provenance and scoring. |
| Repeated missed demand from search or ask | `ee learn gaps` | Clusters retained query misses into capture templates. |
| Command timing, degraded codes, and run metadata | `ee recorder` / flight recorder | Keeps workload telemetry separate from memory content. |
| Existing memory was corroborated | `ee remember --reinforce` or `ee outcome` | Avoids duplicate memories and records bounded evidence. |

## Hook-Fed Capture

After upgrading, refresh the managed Claude Code hooks once. The settings
file contains a copy of the hook command, so replacing the binary alone
leaves the installed parser unchanged. Refreshing hooks from v0.20.0 also
moves failure capture from the success event to the failure event. If you
installed with `--settings-path`, use the same path for both commands.

```bash
ee hook claude-code --print --workspace . --json
ee hook claude-code --install --workspace . --json
```

Claude Code runs the Bash journal hook on `PostToolUseFailure`. The hook
reads `tool_input.command`, takes the exit code from the first line of
`error` (for example, `Exit code 2`), and sends the remaining lines as
`stderrTail`. If the shell could not start and the failure event carries a
diagnostic without an exit-code line, the hook preserves that diagnostic
with `exitCode: null`. It skips events marked `is_interrupt: true` and
successful Claude Bash calls. Codex continues to use `PostToolUse` and the
structured `tool_response` status. Claude documents these failure payloads
in its [hooks reference](https://code.claude.com/docs/en/hooks#posttoolusefailure).

After a failed Bash command, check `ee journal list --workspace . --json`
for a `command_failure` entry with source `hook`, the diagnostic in
`structured.stderrTail`, and `structured.exitCode` when the process returned
an exit status.

Harness hooks should use the journal for ephemeral observations:

```bash
ee journal append "RCH proof failed with artifact rsync timeout on worker worker-04." \
  --workspace . \
  --source hook \
  --session "$SESSION_ID" \
  --agent "$AGENT_NAME" \
  --json
```

For batches, write one JSON object per line and pipe it through stdin:

```bash
printf '%s\n' \
  '{"body":"RCH retry passed after rsync exclusion.","kind":"observation","sessionKey":"session-42"}' \
  '{"body":"Pack item 2 cited stale release policy.","kind":"surprise","sessionKey":"session-42"}' \
  | ee journal append --workspace . --stdin --source hook --json
```

Set `--source hook` on the invocation and include `sessionKey` in each JSONL
object to keep observations available to session-scoped distillation. Encode
command output as JSON instead of interpolating it into shell arguments; this
preserves quotes, newlines, and other command-output characters.

Each line succeeds or fails independently. Inspect `results[]` and retry only
failed entries. Each successful append receives a fresh journal id, so
resending an accepted line creates another observation even when its content
and metadata are identical. If a response is interrupted, inspect
`ee journal list --workspace . --session "$SESSION_ID" --json` before replaying
the batch.

Distillation proposal ids are deterministic for the same reviewed evidence.
`journal distill --apply` marks consumed entries as distilled, and later runs
skip those entries instead of creating duplicate candidates from them.

### Large Command Failures

Capture the complete command in `cmd` and stderr in `stderrTail`. The journal
screens both inputs before shortening them, so a secret or instruction-risk
cue in an omitted part is still evaluated. Stored command evidence keeps a
UTF-8 prefix of at most 2 KiB; stored stderr keeps a UTF-8 suffix of at most
2 KiB, preserving the final diagnostic lines.

The entire structured JSON sidecar is limited to 8 KiB, including escaped
characters and metadata. If needed, command and stderr share the remaining
encoded-byte budget equally and reuse the other field's unused share. Both
can therefore be shorter than 2 KiB. Session identifiers, working directories,
and paths retain their validation limits; oversized metadata is an error
instead of a silently changed identifier or path.

Successful capture reports `truncated: true` and the informational
`journal_entry_truncated` code whenever the body or these evidence fields
were shortened. This can happen with a short, unchanged body. Byte counts
labeled `Body counts` in the message refer only to the body. Body evidence
retains its existing 16 KiB UTF-8 prefix limit after screening.

### Daemon Writes

For a single append, `--daemon-write` can use the daemon's write owner to
batch transactions. The CLI fixes the selected database before contacting
the daemon, including any `--database` or `EE_DATABASE_PATH` override.
The daemon accepts the request only when that database matches its own
configured store. Receipt lookup and direct fallback keep the same database
and entry id, so a retry cannot copy an observation into a different store.

This route requires the `ee.daemon.write_journal.v2` method and the
`ee.daemon.journal_storage_binding.v1` capability. Older daemons and daemons
using a different store fall back to a direct append. A missing selected
database fails before a daemon write is attempted. JSONL batches continue
to use the direct path.

## End-Of-Session Flush

End a session by reviewing the journal before writing durable memory:

```bash
ee journal distill --workspace . --session "$SESSION_ID" --dry-run --json
```

Read `data.proposals[]`, `data.abstentions[]`, and `data.degraded[]`.
`distill_no_candidates` is an honest empty result, not a failure. If proposals
look grounded, apply them as curation candidates:

```bash
ee journal distill --workspace . --session "$SESSION_ID" --apply --json
ee curate candidates --workspace . --json
```

Candidates still require ordinary curation review. The journal distiller does
not silently promote observations into procedural rules or permanent facts.

## Durable Memory And Reinforcement

Use `ee remember` only after the observation is stable enough to retrieve later:

```bash
ee remember "RCH verification must use scripts/rch_verify.sh, not local cargo." \
  --workspace . \
  --level procedural \
  --kind rule \
  --json
```

When the text corroborates an existing nearby memory, prefer reinforcement:

```bash
ee remember "RCH verification must use scripts/rch_verify.sh, not local cargo." \
  --workspace . \
  --reinforce \
  --json
```

For curated imports, batch durable writes through JSONL:

```bash
printf '%s\n' \
  '{"content":"Use br show before editing a claimed bead.","level":"procedural","kind":"rule"}' \
  '{"content":"RCH sync failures should be retried after checking worker health.","level":"episodic","kind":"failure"}' \
  | ee remember --batch --stdin --workspace . --json
```

## Grade The Pack You Used

When a pack item materially helped or misled the work, grade the specific pack
item rather than the whole session:

```bash
ee outcome --pack <pack-id> --item <n> \
  --workspace . \
  --signal helpful \
  --reason "Included the RCH-only verification rule before edits." \
  --json
```

Use `harmful` when the item caused wasted work or pointed at stale instructions.
Inspect the feedback trail later with:

```bash
ee outcome trace <memory-id> --workspace . --json
ee audit timeline --target <memory-id> --workspace . --json
```

## Config And Retention

Journal capture is controlled by:

```toml
[journal]
enabled = true
retention_days = 14
```

`EE_JOURNAL_ENABLED` and `EE_JOURNAL_RETENTION_DAYS` override those keys.
When capture is disabled, journal commands report `journal_disabled`.
`retention_days` is enforced only by the explicit opt-in `journal_retention`
(alias `journal-retention`) steward job (`ee maintenance run journal_retention
--workspace . --dry-run` / without `--dry-run`), which tombstones expired rows
(never deletes them) with one `journal.retention.tombstone` audit row per entry;
ordinary journal commands and background daemon ticks never prune the journal.

## Anti-Patterns

| Anti-pattern | Use instead |
|---|---|
| Promoting every note directly to procedural memory | Journal first, then distill and curate repeated evidence. |
| Treating raw journal entries as search results | Remember or apply curation candidates when evidence should be retrievable. |
| Recording pack feedback against a guessed memory id | Use `ee outcome --pack <pack-id> --item <n>`. |
| Running local Cargo just to validate docs or memory capture | Use the project verification lane required by the active task, usually RCH. |
