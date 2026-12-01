# ADR 0005: CASS Is The Raw Session Source

Status: accepted
Date: 2026-04-29

## Context

Coding-agent session history already exists in `coding_agent_session_search`
(`cass`). `ee` should learn from that history without duplicating its raw store
or binding to unstable internal database details.

## Decision

`ee` consumes CASS through stable robot/JSON commands. CASS remains the raw
session source. `ee` imports evidence spans, provenance, candidates, and derived
memories, but it does not duplicate the raw session store or depend on bare
interactive CASS output.

## Consequences

Session ingestion is adapter-driven and testable. Imported memory can point back
to exact session provenance. If CASS is unavailable, explicit `ee remember`,
`ee search`, and `ee context` workflows continue in degraded mode.

The CASS adapter must preserve budgets, cancellation, schema-version checks, and
subprocess cleanup.

## Screening upgrades and retained history (2026-10-08, issues #65 and #66)

A screened excerpt is a representation of source evidence. Its content hash
authenticates that representation, not the bytes removed by screening. New CASS
imports compute a transient BLAKE3 digest and byte length over the complete
`cass view` line before decoding, redaction, or bounding, then authenticate them
with the store's protected key. The optional `cassSource` member of canonical
evidence security metadata retains a versioned keyed commitment, its key ID,
the complete byte length and the excerpt-producer version. It does not retain
the unkeyed complete-line digest. The storage boundary validates the producer,
schema, field types, commitment and bounds, and copies no raw source or source
path into this member. Existing 13-field security metadata and historical V1
source commitments remain readable without rewriting them.

Refresh still requires the same session, source locator, line range, kind, and
role, and verifies the retained excerpt's own hash. If an import-time source
commitment exists, the new complete source must match it even when the screened
excerpts are identical. This detects edits hidden by credential redaction or
text truncation. A matching source may have a different screened representation;
refresh preserves the original evidence identity, excerpt, security posture,
links, timestamps, and provenance. It adds a stable
`cass.evidence.screening_reconciled` audit naming both representation hashes and
the actual basis of the source proof. New reconciliation records use
`ee.cass.screening_reconciliation.v2` with a keyed `sourceCommitment`, rather
than a public complete-line hash. The checkpoint's source-snapshot fingerprint
also incorporates keyed proof under `ee.cass.refresh_snapshot.v3`. This audit,
added evidence, session checkpoint and publication job commit atomically.
Repeated imports reuse the same audit and pending publication work.

v0.17.0 did not retain complete-source commitments for ordinary rows. A clean
excerpt can prove the complete retained source only when it cannot be an old
truncation or normalization result. The old byte cap and its three-byte UTF-8
retreat interval are excluded. Canonically serialized JSON objects and
newline-joined object streams are also excluded: v0.17.0 could compress an
oversized object containing insignificant whitespace or escaped characters
into a short canonical object without adding a truncation marker; later
producers on main could do the same for JSONL windows. A source that was
originally canonical has the same stored representation and cannot be
distinguished after the fact. Malformed or noncanonical JSON and ordinary text
below the ambiguous byte interval can still provide a complete-source proof
when clean and unmarked. A strict historical importer-generated withholding
envelope with its matching redaction class can also retain a complete-source
digest. A byte-identical current canonical source may be retained without
claiming proof about older, potentially normalized bytes. The audit distinguishes
these legacy cases from an import-time commitment; no recovered proof is written
back into historical provenance.

Old redacted excerpts and truncated prefixes cannot prove discarded bytes.
Replaying the old screener, comparing normalized JSON, trusting a session hash
derived from path/mtime/size, or installing today's digest as an old commitment
would conceal this gap. Such sessions are explicitly refused with
`cass_refresh_history_unverifiable`. Confirmed source edits or missing retained
lines use `cass_refresh_history_changed` and `cass_refresh_history_missing`.
No evidence, session checkpoint, publication job or reconciliation audit is
written for a refused session.

These three history refusals do not prevent later sessions from importing.
The existing report schema adds the per-session status `refused`, with
`refusalCode` and `repair` present only for refused sessions. The run reports
`completed_with_refusals` and a `cass_import_history_refused` degradation;
`sessionsSkipped` includes those refusals. The import ledger remains `failed`
with the first refusal and records the successfully committed counts. Other
storage failures remain fatal. Review original source backups before retrying
unverifiable history; `--since` can scope subsequent work to newer sessions.

New malformed encoded-JSON withholding envelopes carry an explicit
`[REDACTED:<reason>]` marker alongside their reason, without a `sourceDigest`
field. Their complete-source proof resides in keyed `cassSource` metadata.
Historical digest-bearing envelopes remain immutable and retain their legacy
verification rules. Both forms preserve the inherited redaction-class contract
without restoring rejected content.

Verification lives in `policy::ingestion::store_tests`, the CASS import and
refresh library tests, and `db::tests::cass_source_commitment_*`: real database
and subprocess imports cover old/new representations, subsequent sessions,
hidden source edits, duplicate-free retries, privacy and transaction rollback.

## Private source commitments and key recovery (issue #71)

A public hash of a complete line can let someone who has the screened excerpt
test guesses for a removed email address, credential or other low-entropy
value. New imports use `ee.cass.source.v2`: `contentHash` contains
`blake3-keyed:<64 lowercase hexadecimal characters>`, `keyId` identifies the
verification key, and `byteLength` and `excerptProducerVersion` retain their
bounded source/projection meanings. The unchanged field name `contentHash`
does not make the V2 value a public digest.

The MAC uses the existing `StoreAuthRoot` with the separate
`ee.store_auth.cass_source.commitment.v2` purpose domain. Its message binds the
stable original session ID, canonical upstream-locator hash, transient full-line
digest and exact byte length. It deliberately omits the mutable workspace ID:
an authorized restore can remap the workspace while preserving the session and
locator. Import and rescreen callers must still validate the evidence row's
current workspace/session relationship. Possessing another store's key, changing
the locator, or changing any complete-source byte cannot authenticate the
original claim.

Verification accepts the current key and up to four retained retired keys. An
absent root or a commitment key ID outside that window produces
`cass_source_commitment_key_unavailable`; it is not evidence of a matching
source. An established V2 import never silently creates a replacement root to
repair that condition. Rescreening a V2 claim likewise requires the original
proof and key, and can be retried after authorized key recovery. Neither
operation may install today's observation as a replacement historical commitment.

Ordinary backups exclude secret key material. Use the existing encrypted
`ee backup keys export` and `ee backup keys import` operations separately when
preserving or recovering the source store's authentication keys, then retry the
failed import or rescreen operation. The recovered key set must contain the
commitment's `keyId`; creating a fresh root or rotating again cannot recover an
evicted key. Preserve an appropriate key export before rotation moves required
historical keys outside the verification window.

This change prevents new per-line source proofs from exposing unkeyed digests
through CASS evidence metadata, reconciliation audits, importer-generated
withholding markers or checkpoint source proofs. It does **not** remove the
public commitments already present in immutable V1 evidence, old audits,
historical `sourceMetadataHash` values or existing exports. Those require a
separate, explicit migration/export strategy. The pre-existing CASS-provided
whole-session `content_hash` contract also remains unchanged; issue #71
acknowledges that weaker guessing oracle. This is a repair to new per-line
proofs and their verification paths, not a claim that all of issue #71 is closed.

## Derivation and search publication recovery

Error-recall completion belongs to the committed session snapshot and the
extractor/card versions. Its durable marker cannot stand in for search-index
publication: a derivation upgrade or an interrupted import may add fingerprints,
repair links and incident cards after the source snapshot's job completed.

Derivations that submit index-affecting records therefore own a separate,
deterministic publication job. That job and the completion audit commit together.
An unchanged retry reconciles the same job even when the recorder previously
committed its cards before the audit failed, or when a completed derivation's
job was lost. The job does not change the source checkpoint identity. The import
report includes pending derived work so the normal coalesced publisher processes
it along with any pending source jobs.

The existing reentrant database writer fence covers the completion check,
recorder transaction and final job/audit transaction. Concurrent importers cannot
both pass the completion check and then update fingerprints after the first
attempt has already been published. The recorder retains its own transaction;
the final completion still revalidates the source snapshot. Recovery preserves
running publishers' leases and does not restart completed healthy work.

## Oversized Transcript Recovery (issue #82)

`cass view --json` may pretty-print a transcript's entire `content` string on
one physical stdout line. The ordinary 1 MiB line limit rejected real tool
output before the ingestion screener could quarantine it. Transcript capture
therefore uses a separate, fixed **8 MiB physical-line limit**, including JSON
syntax and escaping. The ordinary streaming decoder remains capped at 1 MiB.

The larger capture window does not enlarge the ingestion scan budget. Complete
decoded content over **1 MiB** still becomes an
`external_ingestion_oversized` quarantine marker. New CASS markers contain no
public complete-source hash. Line identity remains on the evidence row; keyed
complete-source proof and byte length live in its metadata. Subsequent valid
records in the same session remain eligible for search and packs. Stored source
commitments and refresh validation accept up to 8 MiB so a retry can prove the
same source without restoring rejected content.

The reader allocates at most the selected line limit plus two delimiter bytes
and hands off through a two-item bounded queue. Each supervisor iteration
drains only a finite batch before checking the child and timeout. The existing
100 MiB page/session stdout limits, 100 MiB retained-evidence limit, stderr
capture limit, timeout, process-group termination and child reaping remain in
force. These are separate bounded allocations, not a 100 MiB process-RSS quota.

A line beyond 8 MiB cannot be safely shortened or dropped: it may be only part
of a JSON envelope, and an incomplete record cannot provide a source
commitment. The importer refuses the **whole affected session** before its
transaction, with `refusalCode: cass_view_oversized`. The same refusal applies
when individually valid lines exhaust the session output or retained-evidence
budget. Both budgets are scoped to the transcript being captured.
Existing history stays untouched and later sessions continue. The report uses
`completed_with_refusals`, counts the refusal in `sessionsSkipped`, and emits
the existing `cass_import_history_refused` degradation. The ledger keeps the
first refusal, the committed partial counts, and structured subprocess
diagnostics when the line reader reports the cap.
Malformed JSON, invalid UTF-8, mismatched source paths, other resource-cap
errors, timeouts and storage failures retain their error behavior.

The first stdout failure remains authoritative during reader cleanup. An
aggregate-limit or handler failure must not be replaced by a later oversized
line from the same subprocess. The first failure identifies which limit or
parser check stopped admission. The supervisor starts cleanup immediately
after the first failure, then drains the bounded queue without admitting more
records or changing the original error.

There is intentionally no configurable or unlimited cap in this fix. A fixed
8 MiB recovery window accommodates the reported 1,136,663-byte line and common
JSON escape expansion without multiplying caller-controlled allocation limits.
Any future configuration must remain view-specific, validate a nonzero value
against a fixed ceiling, and keep parser, source-commitment and refresh bounds
consistent; a global override would weaken unrelated CASS surfaces.

Regression coverage lives in `cass::process::tests`, `cass::import::tests`,
`cass::import::refresh::tests::oversized_transcripts`, and
`db::tests::cass_source_commitment_*`. Fixtures are generated at test time and
cover the reported-size pretty-printed record, JSONL without a final newline,
later valid records, unaffected sessions, over-budget refusal, unchanged
history on retry, invalid responses and bounded subprocess supervision.

## Structured transcript redaction

Structured credential screening preserves complete PEM boundaries inside
JSON strings. A matching footer ends the replacement before following prose
and JSON syntax, while incomplete, mismatched, nested or cross-field blocks
remain withheld. The existing input-size, record-count, unique-key and parser
depth checks still apply.

Redaction applies credential matches within validated JSON strings and keys.
The original whole-record scan retains provider context from neighboring fields;
decoded string and key/value scans resolve escaped newlines and credential
boundaries before any replacement. YAML block secrets stop before subsequent
repair prose, and a URL cannot consume the JSON envelope or borrow a password
from a neighboring email field. Ambiguous crossings remain withheld. Quoted
JSON inside a string stays text. The resulting records must retain unique
keys and their original authority, and instruction screening sees the complete
repaired content. Only complete canonical placeholders remain unchanged on
subsequent plain-text screening. A marker with an attached credential suffix,
an unknown marker class, or an incomplete marker is still screened. A marker
elsewhere in the same compact JSON record cannot suppress entropy screening
of an unrelated value. Provider-specific placeholders produced before generic
key/value screening retain their class, while URL passwords require the exact
URL-password placeholder.

Newly captured CASS excerpts use producer version 5;
refresh preserves older retained evidence and its original producer version.
The evidence admission verdict revision also advances, invalidating old
positive verdicts and the reader projections bound to them. Existing rows
must pass the corrected screening policy before search, pack or derivation
can reuse their content.
Real-import regressions cover PEM and YAML secrets and URL/email combinations
below and above the retained excerpt limit, both CASS wire formats, the full
original source commitment, subsequent records, an unaffected session and
unchanged retries. Marker regressions also cover forged credential suffixes,
unrelated high-entropy values, and exact placeholders that must stay searchable.

## Rejected Alternatives

- Directly reading CASS internals without a stable robot contract.
- Maintaining a second raw session database inside `ee`.
- Treating CASS as mandatory for all memory workflows.
- Parsing human-oriented CASS TUI output.

## Verification

- CASS contract fixtures pin `capabilities`, `search --robot`, `view --json`,
  and `expand --json` outputs.
- Unknown CASS schema versions return `external_adapter_schema_mismatch`.
- Degradation tests prove CASS absence is reported and explicit memories still
  work.

