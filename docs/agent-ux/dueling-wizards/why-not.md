# Explain a pack decision with `ee why-not`

When a search hit is missing from a pack, pass its ID and the original task
to `ee why-not`. The command runs the packer again without saving a pack.
It reports whether the target was selected and which decisions it could
observe. A search rank alone cannot tell you why an item missed the pack.

Bead lineage: `bd-1n0np.1` (feature), `bd-1n0np.1.2` (CLI surface + core handler),
`bd-1n0np.1.4` (authoritative vs reconstructed honesty contract).

## Command

```bash
ee why-not "$ENTITY_ID" --task "$TASK" --workspace . --json
```

| Flag | Purpose |
|---|---|
| `$ENTITY_ID` | Supply an actual memory (`mem_`), rule (`rule_`) or evidence span (`ev_`) ID. |
| `--task "<task>"` | The task/query the hypothetical context pack is built for (required). |
| `--profile <p>` | Retrieval profile (`compact`, `balanced`, `grounding`, `orientation`, `thorough`, `submodular`). |
| `--max-tokens <N>` | Token budget for the hypothetical pack (defaults to the pack default). |
| `--candidate-pool <N>` | Candidate pool size for retrieval. |
| `--max-results <N>` | Limit the total number of selected items. |
| `--as-of <RFC3339>` | Pin the pack decision time. This does not restore an earlier store or index. |
| `--relevance-floor <N>` | Match the original cutoff in [0, 1]. Omit this when the original request used adaptive filtering. An explicit zero disables that cutoff. |
| `--task-path <path>` | Repeat for each workspace-relative task target. |
| `--bead-id <id>` | Match the pack's local Bead affinity. |
| `--database <path>` | Defaults to `<workspace>/.ee/ee.db`. |

To identify gaps for the whole task, omit the entity ID and pass `--gaps`.
That produces a coverage report with a different shape.

The command uses hybrid retrieval and the default swarm memory scope. If
the original pack used a different scope or a filter you cannot pass here,
use `ee pack replay <pack-id> --json` for its saved selection ledger.

## JSON contract

Check `success` in the `ee.response.v2` envelope, then read `data.schema`.
Memory reports use [v1](../../schemas/ee.why_not_selected.v1.json) and
`memoryId`. Rules and evidence use [v2](../../schemas/ee.why_not_selected.v2.json)
with `entity.kind` and `entity.id`. Both omit the target body.

First check `selected`. An included target has `primaryReason` set to
`selected`. Read the original pack for its rank and section.

For an omission, `reasonSource` tells you what the packer could establish.
A value of `authoritative` means the run observed the decision. A value of
`reconstructed` means the target did not surface and the explanation is an
inference. Inspect `degraded` for index problems before changing the task.

| `primaryReason` | What to check |
|---|---|
| `represented_by_other_item` | Inspect `representedBy.id` and `representativeSelected`. A duplicate's representative can itself miss the final pack. |
| `excluded_by_policy` | Read the v2 `message`. An eligible neighboring message can depend on intervening tool records that the packer could no longer verify after a redacted restore. |
| `omitted_by_score_floor` | Check the original relevance cutoff. To test its effect, repeat both commands with `--relevance-floor 0`. |
| `omitted_by_candidate_pool` | In v2, compare `candidatePoolCutoff.rank` with `candidatePoolCutoff.limit`. A rank of 109 with a limit of 96 means retrieval scored the item but trimmed it before pack selection. Try a larger `--candidate-pool` on both commands. A wider pool can change ranking, and later filters and budgets still apply. |
| `omitted_by_token_budget` | Use `tokenBudgetFrontier.requiredAdditionalTokens`, when present, as an estimate. Repeat the pack to confirm inclusion because a new budget can change competing selections. |

## Worked example

The cutoff uses the pack's own ordering after visibility checks, scoring
and corroboration across sessions. A repeated question can give up its slot
to a corroborated reply. The decision is the same whether you save the pack
or pass `--read-only`. A separate search with a different limit can return
a different order.

```bash
TASK="prepare release"
instant=$(date -u +%Y-%m-%dT%H:%M:%SZ)
ee pack "$TASK" --workspace . --read-only --as-of "$instant" --max-tokens 1600 --json
ee why-not "$ENTITY_ID" --task "$TASK" --workspace . --as-of "$instant" --max-tokens 1600 --json \
  | jq -e 'select(.success) | .data | {selected, primaryReason, reasonSource, representativeSelected}'
```

For an evidence span whose duplicate made the pack, the projection looks like this.

```json
{
  "selected": false,
  "primaryReason": "represented_by_other_item",
  "reasonSource": "authoritative",
  "representativeSelected": true
}
```

## See also

- [`insights-onboarding.md`](../insights-onboarding.md) — `ee why` and graph-derived explanation surfaces.
- [`adaptive-pack-budget.md`](../adaptive-pack-budget.md) — how the token budget that `ee why-not` reasons against is computed.
