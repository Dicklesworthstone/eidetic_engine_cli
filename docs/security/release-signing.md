# Release Signing Policy

## Decision for issue #96

New releases use **the existing minisign epoch2 Ed25519 key as their single
release signing root**. Both installers refuse an unauthenticated release by
default, including when the selected verifier is absent. This is decision
**A + (i)** from [issue #96](https://github.com/Dicklesworthstone/eidetic_engine_cli/issues/96).
DSR performs release work; GitHub Actions must never be enabled or used.

This document records the acceptance policy and the required key ceremony. It
does not assert that a private-key custody audit, a rotation, release staging,
or publication authorization has occurred. Private staging remains `.7`;
explicit authorization of the exact candidate/tag/assets/channels remains `.20`;
publication and post-public inspection remain `.27` and `.21`.

| Considered root | Decision |
|---|---|
| Minisign epoch2 | Selected: already signs the v0.17.0–v0.19.0 artifacts and works from a DSR signing stage without OIDC. |
| Pinned cosign key plus required transparency logging | Not a fallback for new releases. It retains long-lived-key custody and rotation obligations while adding cosign/log dependencies. |
| Maintainer OIDC keyless identity | Not a root for new releases. It needs an identity flow and does not establish the prohibited Actions build identity. |

## Pinned public key

The canonical public key is committed in `signing/minisign-epoch2.pub` and
embedded identically in `install.sh` and `install.ps1`:

```text
untrusted comment: minisign public key 1BBD79B28BF718D0
RWTQGPeLsnm9G7VFdFWkkcRi3wJK/PqsYxWC+oLNN74W9IjBxRU1Xu70
```

The full public key is the trust pin. `1BBD79B28BF718D0` is a key identifier,
not a substitute for checking the complete key. Installers never fetch a
replacement trust key from the release being verified. A signature from an
unrelated minisign key, the old `signing/cosign.pub` key, or the maintainer OAuth
identity cannot satisfy the new-release policy.

Epoch2 continues to use Ed25519 and `.minisig`. [Minisign 2.0.0](https://github.com/jedisct1/minisign/releases/tag/2.0.0)
changed new-key defaults to SLH-DSA and `.minisig2`; this decision does not
migrate the algorithm or generate a new key. Use explicit key paths. Existing
Ed25519 keys remain supported; a deliberate future Ed25519 key generation with
minisign 2 uses `-G -E`.

## Installer acceptance

SHA-256 verification is required for every downloaded or local release archive.
The normal verifier is `minisign`. An explicitly requested `v0.13.0` uses the
historical cosign policy below. Verification happens before extraction or
execution of the downloaded payload.

| Condition | Default | Explicit `--allow-unverified` / `-AllowUnverified` |
|---|---|---|
| Selected verifier available, valid signature and signed release context | Check SHA-256 and signature, then proceed. | Same checks; the flag does not disable an available verifier. |
| Selected verifier absent | Refuse with a verifier installation hint. | Check SHA-256, warn that authenticity was not verified, then proceed. The warning is not hidden by quiet mode. |
| Verifier available, signature missing, malformed, wrong-key, or invalid | Refuse. | Refuse. |
| Correct signature but wrong signed version or payload basename | Refuse. | Refuse. |
| Missing or mismatched required SHA-256 | Refuse. | Refuse. |
| `--require-provenance` / `-RequireProvenance` and verifier or signed provenance missing | Refuse. | Refuse; the flags cannot be combined. |

The old `--no-verify`, `-NoVerify`, and `EE_SKIP_VERIFY=1` bypasses are rejected
with guidance to the narrower explicit opt-out. They no longer disable checksum
verification. `EE_REQUIRE_PROVENANCE=1` has the same strict semantics as the
provenance flag. No failed release lookup or download silently changes the
requested release to `v0.13.0` or switches to a source build.
An overridden `--artifact-url` / `-ArtifactUrl` requires an explicit version so
the signed tag is checked against a caller-selected release identity.

For minisign, the authenticated trusted comment must match exactly:

```text
eidetic_engine_cli VERSION (payloadBasename)
```

`VERSION` is the normalized release tag, such as `v0.19.0`, and
`payloadBasename` is the archive or provenance filename being checked. For
example, the archive context is
`eidetic_engine_cli v0.19.0 (ee-x86_64-unknown-linux-gnu.tar.xz)`.
The untrusted comment is never used as version or filename evidence. A valid
signature for a different release or artifact is not accepted merely because
the download path has the expected name.

The repository installers implement this policy; existing release-attached
installer scripts are immutable historical versions and are not retroactively
changed. Until updated scripts are published in an authorized release, run the
installers from a reviewed checkout. Verification of an archive does not
authenticate a script or verifier that the operator downloaded and executed
without first trusting it.

## Signing and manual verification

Only the isolated signing stage receives access to the private key. Build
workers and the publication stage do not need it. After the authorized staging
candidate is frozen, sign its exact bytes with the existing epoch2 key:

```bash
# Set these to the reviewed staging inputs and the custodian's protected key.
RELEASE_TAG=v0.19.0
ARTIFACT=ee-x86_64-unknown-linux-gnu.tar.xz
minisign -S -s "$EE_RELEASE_SIGNING_SECRET_KEY" -m "$ARTIFACT" \
  -x "${ARTIFACT}.minisig" \
  -t "eidetic_engine_cli ${RELEASE_TAG} (${ARTIFACT})"
```

`EE_RELEASE_SIGNING_SECRET_KEY` here is a signing-stage example variable, not
an installer setting. Never put private-key bytes, passwords, or real signing
host identifiers in the repository, release metadata, logs, or command line.
An unattended stage needs explicitly provisioned access/unlocking; encryption
at rest does not protect a key from a compromised process that can unlock it.

Verify using an already trusted copy of the public key and a trusted verifier:

```bash
minisign -V -m ee-x86_64-unknown-linux-gnu.tar.xz \
  -x ee-x86_64-unknown-linux-gnu.tar.xz.minisig \
  -P RWTQGPeLsnm9G7VFdFWkkcRi3wJK/PqsYxWC+oLNN74W9IjBxRU1Xu70
```

The CLI verifies the authenticated comment but does not enforce Eidetic's
version/filename policy itself. Check the displayed trusted comment against
the exact requested tag and basename; the installers enforce that comparison.
The pure-Rust [rsign2](https://github.com/jedisct1/rsign2) package offers a manual
equivalent through its `rsign verify` command. It has different CLI arguments;
do not assume it is a drop-in executable with minisign's flags.

## Required next-release artifact set (`.7` / `.27`)

Private staging must contain and validate:

- Each `ee-{target}.tar.xz`, its `.sha256`, and its epoch2 `.minisig`.
- `SHA256SUMS` and `SHA256SUMS.minisig`, covering the exact staged payloads.
- `install.sh`, `install.ps1`, and a signed asset manifest
  `ee-v{version}-manifest.json` plus `.minisig`, binding the release tag,
  source commit/tree, targets, filenames, and artifact digests.
- Per-target `ee-{target}.provenance.json` and
  `ee-{target}.provenance.json.minisig` under the same epoch2 key. Use the same
  exact trusted-comment convention for the provenance filename.
- The per-target `release-probe-{target}.json` evidence required by
  `scripts/release_binary_probe.sh --verify-release-dir`, with native/emulated
  or compile-only posture stated truthfully. No SBOM is claimed or generated.

Normal installation authenticates the archive and checks its checksum. Strict
provenance mode additionally authenticates the provenance JSON and requires:

- `_type` equal to `https://in-toto.io/Statement/v1` and `predicateType` equal
  to `https://slsa.dev/provenance/v1`.
- Exactly one subject with the archive's basename and matching SHA-256 digest.
- `buildDefinition.externalParameters.releaseTag` equal to the requested
  version and `target` matching the archive target.
- Exactly one source dependency URI equal to
  `git+https://github.com/Dicklesworthstone/eidetic_engine_cli` with a
  40- or 64-character lowercase hexadecimal `gitCommit`, plus exactly one
  `file://Cargo.lock` dependency with a 64-character lowercase hexadecimal
  BLAKE3 digest.
- Nonempty `buildDefinition.buildType` and `runDetails.builder.id`. If metadata
  also supplies `sourceCommit` or `sourceRepository`, it must agree with the
  authenticated source dependency.

An archive signature alone cannot satisfy strict provenance. Missing, malformed,
incorrectly signed, or mismatched required provenance fails closed. These checks
validate the authenticated statement's shape and consistency; they do not query
a separate source of truth to prove how the binary was actually built.

The staging producer must bind actual build inputs and results, not copy
self-reported binary fields into an assertion and call that independent build
evidence. Minisign-signed SLSA-format JSON is authenticated metadata; it does not
by itself establish a SLSA build level, reproducibility, or builder isolation.
This is a next-release contract, not a claim that the current DSR flow already
produces every required file. `.7` and `.27` stay open until their execution
and authorization criteria are met.

## Historical releases

The verified release inventory distinguishes signature mechanisms:

| Release | Published signature/provenance assets |
|---|---|
| `v0.13.0` | 12 `.sigstore.json` bundles and 6 `.provenance.json` files; no `.minisig`. |
| `v0.16.0` | No `.minisig` assets. |
| `v0.17.0`, `v0.18.0`, `v0.19.0` | Seven `.minisig` files per release: six archives plus `SHA256SUMS`; no Sigstore bundles or SLSA provenance JSON. |

Only an explicit request for the exact historical tag **`v0.13.0`** selects
keyless verification with `cosign`, the exact identity
`https://github.com/Dicklesworthstone/eidetic_engine_cli/.github/workflows/release.yml@refs/tags/v0.13.0`,
and issuer `https://token.actions.githubusercontent.com`. Transparency-log
verification is required (`--insecure-ignore-tlog=false`). There is no version
range, branch-ref identity, OAuth identity, or pinned-cosign-key fallback.

`EE_INSTALL_REQUIRE_KEYLESS=1` is retained only for that exact historical
release and is rejected for new releases; it cannot combine with the unverified
opt-out. It is not a way to obtain or authorize new Actions builds. The archived
workflow definitions and `signing/cosign.pub` remain historical records, not
active alternative trust roots.

v0.17.0–v0.19.0 can satisfy archive authentication with the current installer
and minisign; they cannot satisfy strict provenance because the required
provenance assets are absent. A checksum-only release such as v0.16.0 is not
promoted to authenticated status by the new policy.

## Key custody and ceremony

Before the next release, the custodian must record the following without
publishing secrets or private fleet identifiers:

1. The public key, its full fingerprint, the responsible role, and the known
   generation/rotation history. The existing epoch2 filename is not evidence
   that an epoch1-to-epoch2 ceremony occurred; document missing history honestly.
2. Proof of possession: sign a fresh challenge and verify it independently
   against the committed epoch2 key. A public-key file alone proves no custody.
3. Where custody is enforced (protected signing stage or supported hardware),
   who may authorize signing, and how access is limited. Private-key files must
   have owner-only permissions; secrets must not be copied to ordinary workers.
4. Encrypted backup and recovery arrangements, and a completed recovery check.
   Do not claim hardware-backed or multi-person custody unless it is implemented.
5. A dry-run signature and consumer verification of the exact artifact set,
   followed by the separately recorded `.20` publication authorization.

Minisign has no online CA or transparency-log dependency in this policy. The
trade-off is that Eidetic operates key distribution, rotation, revocation, and
recovery itself. The concerns recorded in `bd-3anfz` still apply to a long-lived
minisign key; changing the signature format does not remove them.

## Rotation

Routine rotation requires a reviewable record naming the old and new complete
keys, reason, activation release, and which historical releases remain accepted.
While the old key is known healthy, sign that transition record with both keys,
publish it through an established trusted channel, and update both installer
pins and the committed public-key file in one reviewed change on `main`.
Record the responsible approvals; do not invent approvers or require a PR as
the only review mechanism.

Test both accepted and rejected epochs. Any overlap must be explicitly bounded
by release identity; retired keys must not become a generic fallback for new
artifacts. Keep the rotation record and public historical keys available. A
new public key downloaded beside an artifact cannot authorize its own rotation.

## Revocation and recovery

If epoch2 private-key compromise is suspected:

1. Stop new release signing and publication, isolate the signing stage, and
   preserve evidence. Do not switch to GitHub Actions.
2. Identify affected artifact digests and the last independently established
   good release. A signer-controlled timestamp is not independent proof that
   an artifact predates compromise.
3. Distribute replacement trust through an independently trusted channel or an
   already provisioned recovery root, and remove the compromised key from new
   release acceptance in both installers. A transition signed only by the
   compromised key is insufficient because an attacker can sign one too.
4. Record the revocation, affected releases, replacement key, and recovery
   instructions publicly. Offline clients need a trusted policy update; a
   valid mathematical signature does not learn that its key was revoked.

Signatures also do not establish that a release is the newest one. The exact
signed tag check prevents substituting another release for a requested tag;
updater downgrade/freshness policy remains a separate requirement. The trusted
comment is authenticated signer input, not an external timestamping service.
