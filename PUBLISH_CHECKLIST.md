# Publish Checklist

Package `eidetic-engine` installs the `ee` binary. See the
[publication history](UPGRADE_LOG.md#cratesio-publication-follow-through).
Keep all work private until the owner approves the exact candidate.

## Prepare a private candidate

1. Fix one clean commit on `main`. Record the full SHA, tree, proposed version,
   both lockfiles and the pinned nightly toolchain. Use DSR directly for the
   platform workflows and packaging. Never dispatch GitHub Actions.

   **Owner decision required for #95.** The manifest declares `MIT` and the
   repository's `LICENSE` includes an additional rider. Record the owner's
   written disposition before changing the terms or package metadata. Block
   publication while they disagree. Compare the staged crate's actual license
   bytes and normalized manifest with the approved source.

2. Resolve required and optional registry dependencies. Verify the packaged
   dependency graph has no sibling paths or unpublished patches. On a DSR
   worker inspect `cargo package --list`, run the package leak check, run
   `cargo publish --dry-run --no-verify` and separately compile the extracted
   registry-only crate. A packaging dry run cannot establish a working build.
   Keep registry credentials off build workers and out of files and logs.

3. Run formatting, dependency inspection, the pinned RCH all-targets check,
   Clippy with warnings denied, both library runs and every Cargo test target
   on that commit. Keep feature and platform coverage explicit. Record
   failures, ignored cases and unavailable inputs. Keep each pinned
   RCH verification JSON receipt and both of its terminal streams. Supply its
   `receiptPath` in the capsule manifest stage entry along with the stage log
   and full candidate commit. Verify the Rust inventory from the candidate tree.

   Keep the static log as the `static` stage. On the verification worker,
   run the private candidate with an independently pinned CASS executable.
   Keep the generated `summary.json` as the `real-corpus` stage. Retain its
   private run root through verification so the verifier can check the session
   and evidence snapshots against the generated judgments. Keep that directory
   out of published assets.

   ```bash
   ./scripts/verify.sh --static-only > "$static_log" 2>&1
   python3 scripts/real_shape_corpus/probe.py --ee "$candidate_binary" \
     --real-cass "$cass_binary" --cass-sha256 "$cass_sha256" \
     --target-records 4009 --keep --enforce --enforce-latency --qualify-retention \
     --out "$corpus_output"
   ```

   The emulator is diagnostic only. This run measures 200 publications at
   one scale. Require the remaining cross-scale write slope, cold and warm
   hook timings and authenticated five-job recovery comparison in the release
   evidence. Stop if any required measurement is missing or report-only.

## Stage and verify privately

4. Use DSR to build all six archives from the same commit. Run
   `scripts/release_binary_probe.sh` with `--output release-probe-{target}.json`
   in a fresh private directory. Retain the JSON and its sibling
   `release-probe-{target}.near-tie/` together
   for each of the five native targets (macOS arm64 and x86_64, Linux arm64
   and x86_64 GNU, Linux x86_64 musl). Windows MSVC is compile-only.
   Bind the Windows archive and `ee.exe` digest without claiming runtime
   success. In the candidate manifest record `dsrManifestPath`, each binary's
   `path` and `archivePath`, and each native `probePath`. Each native probe
   must pass all 15 entries in `ee.native_release_checks.v1`, including the
   neural backend precondition. The capsule verifier recomputes the near-tie
   result from the saved responses and binds the event log digest. Keep the
   raw captures private.

5. Follow the [release signing policy](docs/security/release-signing.md).
   Check the installer scripts, archive hashes, signed `SHA256SUMS`, signed
   asset manifest and signed per-target provenance against the pinned epoch2
   key and release-specific trusted comments. Exercise both installers with
   their strict provenance options. Compare actual source, lockfiles and
   binary digests against the statements. A checksum alone cannot authenticate
   a publisher. Do not describe unsigned metadata as signed provenance.

6. Populate the private capsule after collecting the inputs. Verify it and the
   full staging directory before requesting approval.

   ```bash
   python3 scripts/lib/emit_proof_capsule.py --populate-candidate \
     --candidate-manifest "$candidate_manifest" --out "$capsule"
   python3 scripts/lib/emit_proof_capsule.py --verify-capsule "$capsule" \
     --expected-sha "$release_commit" --verify-logs --verify-rch-policy
   python3 scripts/lib/emit_proof_capsule.py --verify-capsule "$capsule" \
     --expected-sha "$release_commit" --expected-version "$release_version" \
     --dsr-manifest "$dsr_manifest" --staging-dir "$stage_dir"
   ```

## Obtain written authorization

7. Record explicit human approval in `bd-reality-core-convergence-1azkt.20`
   for the exact commit, version, tag, release notes, asset digests and named
   channels. Stop if the candidate changes or any requested channel lacks
   approval. Neither the capsule nor this checklist authorizes publication.

## Publish approved channels

8. Only for the approved channels, create and push the release tag, publish
   the staged assets through DSR and run the authorized `cargo publish --no-verify`
   from the trusted publishing environment. Verify every public asset before
   updating the four Homebrew archive URLs and hashes.
9. Download the public crate. Verify checksum, source commit, license,
   included files and manifest. Use DSR for a fresh
   `cargo +nightly install eidetic-engine --locked --version "=$release_version"`.
   Exercise init, remember, search, pack and why in a new workspace.

## Published evidence

[v0.20.0](https://github.com/Dicklesworthstone/eidetic_engine_cli/releases/tag/v0.20.0)
lists the signed asset manifest and six SLSA-format provenance documents with
minisign `.minisig` sidecars. Use `--require-provenance` or `-RequireProvenance`
to check them. An authenticated statement alone establishes no SLSA build level.
The v0.17.0–v0.19.0 archives and checksum lists have signatures without those
provenance documents.
