# data_size_tiers Evaluation Fixture

Fixture ID: `fx.data_size_tiers.v1`

Scenarios:

- `usr_context_small_workspace`
- `usr_context_medium_workspace`
- `usr_context_large_workspace`
- `usr_context_query_file_pack`

This fixture defines deterministic small, medium, and large memory-source
profiles for context-packing evaluation. It is intentionally compact: the
source file stores stable generation profiles instead of hundreds of repeated
memory records.

Count positions from one in each declared ID range. The seed occupies the
first position and keeps its own content and judgments. Every
`distractor_every` positions, generate a related but unhelpful note. On
the remaining multiples of `relevant_every`, use the primary template and
attach the tier's expected queries. Fill the rest with background text.
A zero period disables that schedule. For example, the tenth medium row
is a distractor even though ten is also divisible by two.

| Standalone tier | Seed | Relevant generated | Distractors | Background |
|---|---:|---:|---:|---:|
| Small | 1 | 5 | 0 | 0 |
| Medium | 1 | 24 | 12 | 23 |
| Large | 1 | 172 | 85 | 342 |

The query-file case combines the tiers in order. Existing IDs keep their
first assignment. Later tiers retain their original positions when they
extend the range.

The expected agent-facing signal is that `ee context ... --json` behaves
predictably as the memory set grows:

- small tier: all relevant memories fit with full provenance
- medium tier: section quotas and redundancy suppression are visible
- large tier: budget truncation is explained and provenance is preserved
- query-file pack: the same expectation schema covers `ee.query.v1` input

Generated run artifacts belong under
`target/ee-e2e/data_size_tiers/<run-id>/`.
