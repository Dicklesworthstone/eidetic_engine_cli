# Team Confederation Quickstart

Personas: Hana (origin, trusted teammate) and Priya (joiner on a second
host). Both already run local `ee`. Neither command below requires
the daemon. JSON is the agent-facing surface.

## Cold path

```bash
# Hana — create the origin team and mint a one-use invite
ee team create --name "Analysts" --workspace . --json
ee team invite --workspace . --json
# or pin the locator: ee team invite --endpoint "$HANA_ADDR" --workspace . --json
# Only after interruption, resume with data.inviteId
ee team invite --wait --resume "$INVITE_ID" --workspace . --json

# Priya — paste at the hidden Unix terminal prompt for each command
ee team join --dry-run --workspace . --json
ee team join --workspace . --json

# Either side — status, members, health
ee team status --workspace . --json
ee team members list --workspace . --json
ee team doctor --workspace . --json

# Encrypted credential recovery (separate from redacted `ee backup`)
printf '%s\n' "$PASSPHRASE" | ee team credentials backup --passphrase-stdin --workspace . --json
printf '%s\n' "$PASSPHRASE" | ee team credentials restore --input .ee/keys/mesh-credential-backup/credentials.backup.v1.json --passphrase-stdin --workspace . --json

# Change the live hello port without rewriting genesis or pair keys
ee team port show --workspace . --json
ee team port migrate --to 41999 --confirm --workspace . --json
# then restart the responder; it binds the folded team port unless --port or EE_MESH_HELLO_PORT is set
ee mesh hello-responder run --workspace .
# unset EE_MESH_HELLO_PORT if it still pins the previous port
# status.members[] carry reachability + lastSeenAt (Hana: synced 4m ago)
# status.pendingInvites[] carries inviteId for ee team revoke --invite-id
```

Hana shares only `data.inviteCode` over a private channel. Keep that
terminal open while `data.waiting` is true. The command prints one JSON
object before waiting. A later failure goes to stderr and exits nonzero.
Use `--wait` to wait even with a broker or `--no-wait` to require an
acknowledged broker route. The default is 72 hours. Use `--ttl 30m` for a
shorter window. Any admitted holder can redeem the code once. A label
such as `--for Priya` does not restrict access. Revoke unused invites.

For automation, pipe one line to `ee team join --invite-stdin --json`.
Keep codes out of arguments, environment variables and logs. The local
preview checks the code and its embedded expiry. Only a real join can
confirm revocation, prior use, server-side expiry and authorization.

If Priya sees `team_join_incomplete` (exit 6), the grant is saved. Check
`error.details.firstSync.failure` and make sure Hana's responder is running.
Retry the join from the same workspace with the original invite on stdin.
Keep any custom `--database` and `--name` options. Priya can proceed once
the command exits zero and `data.firstSync.phase` is `first_sync_complete`.

Share metadata first. Bodies are a separate, confirm-gated publication.

```bash
# Hana — preview is token-free and deterministic
ee team share history --workspace . --json
ee team share bodies --workspace . --json

# Hana — publish only after preview; consume a robot token via stdin
ee team share bodies --issue-token --workspace . --json
ee team share bodies --confirm --token-stdin --workspace . --json

# Already-redacted origin bytes are a distinct signed representation.
# Switching an exact publication to already_redacted is refused; unshare first.
ee team share bodies --representation already_redacted --workspace . --json
ee team share bodies --issue-token --representation already_redacted --workspace . --json
ee team share bodies --confirm --token-stdin --representation already_redacted --workspace . --json

# Priya — fetch a published body through the authenticated session
ee team fetch body --key "$CACHE_KEY" --workspace . --json

# Priya — or let steward apply pending BodyFetch, hydrate stubs, and index
ee team steward once --workspace . --json

# Unified recall: teammate text is now a local memory with attribution
ee search "Acme Corp" --memory-scope team --workspace . --json
ee pack "Acme Corp" --memory-scope team --workspace . --json
ee team activity --as-of "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --workspace . --json
ee team activity --project acme-analysis --as-of "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --workspace . --json
ee team activity --member Priya --as-of "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --workspace . --json
ee team activity --since 2026-08-13T00:00:00Z --as-of "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --workspace . --json
ee team activity --limit 100 --cursor "$NEXT" --as-of "$(date -u +%Y-%m-%dT%H:%M:%SZ)" --workspace . --json
# search/pack/ask/why carry teamProvenance; activity lists member + project + origin time + bodyAvailable
```

To stop serving bodies from this workspace, run
`ee team unshare bodies --confirm --workspace . --json`. The original
memories stay local. A cache entry marked `invalidated_pending_purge`
cannot be fetched. Its file may still exist. Steward can record `evicted`
once it verifies the file is absent and flushes the cache directory.
Unsharing does not erase copies already held by teammates.

Pause fences network exchange without deleting membership. Resume
reopens it. Leave is a self-removal, not a tombstone of origin history.

```bash
ee team pause --workspace . --json
ee team resume --confirm --workspace . --json
ee team leave --confirm --workspace . --json
```

## Remove a peer

Use the peer's member ID from `ee team members list`. In a terminal, run
`ee team members remove --member-id "$MEMBER_ID"`, check the review, and
type `yes` to confirm. For automation, review the JSON first and save its
`data.previewHash` as `PREVIEW_HASH`.

```bash
ee team members remove --member-id "$MEMBER_ID" --preview --workspace . --json
ee team members remove --member-id "$MEMBER_ID" --preview-hash "$PREVIEW_HASH" --workspace . --json
```

Check the target nodes, signing keys, origin cutoffs, remaining members,
routes and pending invitations. Removal disables those routes and revokes
pending invitations. A stale review returns `team_member_removal_preview_stale`.
Review the new state before retrying. The receipt lists members still
awaiting acknowledgement. Offline members can remain exposed until they
apply the event. Already-synced copies remain on the removed machine.
Other members keep their shares.

## Identity (optional)

Tailnet-attested membership is the default trusted-team arm. OIDC
device-code is the secretless-public-client arm.

```bash
ee team idp require --tailnet-attested --workspace . --json
ee team idp status --workspace . --json
ee team idp device --execute --ca-bundle "$PINNED_CA" --workspace . --json
ee team idp attest --id-token - --discovery-json "$DISCOVERY" --ca-bundle "$PINNED_CA" --workspace . --json
```

`idp attest` verifies that discovery document against the hash recorded by
`idp set`, then fetches keys only from its HTTPS `jwks_uri`. Caller-supplied
JWKS documents and arbitrary key URLs are rejected.

## Operations

Foreground steward is enough for a two-node lab. `ee team create` /
`ee team join` turn mesh on unless it was explicitly disabled. After
join, inbound listen is `ee mesh hello-responder run --workspace .`
(loads enrolled peers). Tailscale LocalAPI is used when present;
otherwise the owner binds loopback and answers WhoIs from the enrolled
endpoint. User-scoped install is optional and never requires root; the
loaded daemon starts that owner when mesh is on and peers exist.

```bash
ee team steward once --workspace . --json
ee mesh hello-responder run --workspace . --json
ee team projects reconcile --workspace . --json
ee team revoke --all-before-floor --workspace . --json
ee daemon install --workspace . --confirm --json          # write launchd / systemd --user unit
ee daemon install --workspace . --confirm --load --json   # also load the supervisor
```

## Custom port and multi-user limits

- The origin responder owns **one** TCP port for every registered
  workspace on the host. A second user cannot bind a second responder.
- Override the port only through the documented mesh config; do not
  start a second `ee` listener by hand.
- Windows stores team credentials through the reviewed SID/DACL/reparse
  adapter and listens inbound on TeamJoin TCP
  (`ee mesh hello-responder run`). Same-user control is loopback TCP
  plus an owner-only
  `%LOCALAPPDATA%\eidetic-engine\mesh-responder.control` endpoint
  (`ee mesh hello-responder status|register`). Tailscale LocalAPI
  WhoIs stays Unix. launchd/systemd install stays Unix; Windows
  user-task install is `ee daemon install`.

Repair commands always come from `ee team doctor --json`.
