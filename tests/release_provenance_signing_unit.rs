use std::{fs, path::PathBuf};

const MINISIGN_EPOCH2_PUBLIC_KEY: &str =
    "RWTQGPeLsnm9G7VFdFWkkcRi3wJK/PqsYxWC+oLNN74W9IjBxRU1Xu70";
const HISTORICAL_CERT_IDENTITY: &str = "https://github.com/Dicklesworthstone/eidetic_engine_cli/.github/workflows/release.yml@refs/tags/v0.13.0";
const HISTORICAL_CERT_ISSUER: &str = "https://token.actions.githubusercontent.com";

fn repo_file(path: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
    fs::read_to_string(&path).unwrap_or_else(|err| {
        panic!("failed to read {}: {err}", path.display());
    })
}

fn assert_contains(haystack: &str, needle: &str) {
    assert!(
        haystack.contains(needle),
        "expected release signing contract to contain {needle:?}"
    );
}

fn assert_order(haystack: &str, first: &str, second: &str) {
    let first_index = haystack
        .find(first)
        .unwrap_or_else(|| panic!("expected to find first marker {first:?}"));
    let second_index = haystack
        .find(second)
        .unwrap_or_else(|| panic!("expected to find second marker {second:?}"));
    assert!(
        first_index < second_index,
        "expected {first:?} to appear before {second:?}"
    );
}

#[test]
fn both_installers_pin_the_committed_minisign_epoch2_root() {
    let public_key = repo_file("signing/minisign-epoch2.pub");
    assert_contains(&public_key, "1BBD79B28BF718D0");
    assert_eq!(
        public_key.lines().nth(1),
        Some(MINISIGN_EPOCH2_PUBLIC_KEY),
        "the epoch2 key must not change without an explicit rotation"
    );

    for path in ["install.sh", "install.ps1"] {
        let installer = repo_file(path);
        assert_contains(&installer, MINISIGN_EPOCH2_PUBLIC_KEY);
        assert_contains(&installer, ".minisig");
        assert_contains(&installer, "eidetic_engine_cli");
    }
}

#[test]
fn historical_sigstore_exception_uses_an_exact_release_identity() {
    for path in ["install.sh", "install.ps1"] {
        let installer = repo_file(path);
        assert_contains(&installer, HISTORICAL_CERT_IDENTITY);
        assert_contains(&installer, HISTORICAL_CERT_ISSUER);
        assert_contains(&installer, "--certificate-identity");
        assert_contains(&installer, "--insecure-ignore-tlog=false");
        for forbidden in [
            "--certificate-identity-regexp",
            "https://github.com/login/oauth",
            "jeff141421@gmail",
            "EE_RELEASE_SIGNING_PUBLIC_KEY",
            "Sigstore verified via pinned-key fallback",
        ] {
            assert!(
                !installer.contains(forbidden),
                "{path} must not retain an alternate release trust root: {forbidden}"
            );
        }
    }
}

#[test]
fn release_signature_and_provenance_checks_precede_archive_extraction() {
    let installer = repo_file("install.sh");
    let checksum = "verify_checksum \"$TMP/$TAR\" \"$CHECKSUM\"";
    let signature = "verify_release_signature \"$TMP/$TAR\" \"$URL\"";
    let provenance = "verify_provenance_bundle \"$TMP/$TAR\" \"$URL\"";

    assert_order(&installer, checksum, signature);
    assert_order(&installer, signature, provenance);
    assert_order(&installer, provenance, "info \"Extracting\"");
    assert_contains(&installer, "ALLOW_UNVERIFIED=0");
    assert_contains(&installer, "--allow-unverified");
    assert_contains(&installer, "EE_SKIP_VERIFY=1 is retired.");
    assert!(
        !installer.contains("EE_LAST_KNOWN_GOOD_TAG"),
        "failed discovery must not select an old release implicitly"
    );
}

#[test]
fn required_provenance_keeps_schema_and_artifact_bindings() {
    let installer = repo_file("install.sh");
    for needle in [
        "--require-provenance",
        "EE_REQUIRE_PROVENANCE",
        "https://in-toto.io/Statement/v1",
        "https://slsa.dev/provenance/v1",
        "releaseTag",
        "target",
        "git+https://github.com/Dicklesworthstone/eidetic_engine_cli",
        "file://Cargo.lock",
        "blake3",
        "gitCommit",
        "sourceCommit",
        "sourceRepository",
        "buildType",
        "builder",
    ] {
        assert_contains(&installer, needle);
    }
}

#[test]
fn staging_gate_reuses_installer_verification_without_a_skip_path() {
    let gate = repo_file("scripts/e2e_release_provenance.sh");
    for needle in [
        "--static",
        "--asset-dir",
        "--version",
        "--verify-signature",
        "REQUIRE_PROVENANCE=1",
        "ALLOW_UNVERIFIED=0",
        "verify_checksum \"$artifact\" \"$checksum\"",
        "verify_release_signature \"$artifact\" \"$artifact\"",
        "verify_provenance_bundle \"$artifact\" \"$artifact\"",
        "signing/minisign-epoch2.pub",
    ] {
        assert_contains(&gate, needle);
    }
    assert!(
        !gate.contains("signature verification skipped"),
        "the staging gate must refuse a missing verifier"
    );
}

#[test]
fn release_signing_policy_documents_the_root_and_lifecycle() {
    let doc = repo_file("docs/security/release-signing.md");
    for needle in [
        "signing/minisign-epoch2.pub",
        "--allow-unverified",
        "--require-provenance",
        "v0.13.0",
        ".minisig",
    ] {
        assert_contains(&doc, needle);
    }
    let policy = doc.to_ascii_lowercase();
    for term in ["custody", "rotation", "revocation"] {
        assert_contains(&policy, term);
    }
}

#[test]
fn resilience_suite_requires_real_crypto_and_signed_negative_controls() {
    let harness = repo_file("tests/test_install_sh_resilience.sh");
    for needle in [
        "generate_test_key",
        "sign_fixture",
        "verify_minisign_signature",
        "verify_release_signature",
        "verify_provenance_bundle",
        "wrong-key",
        "wrong-version",
        "wrong-target",
        "invalid-lock-digest",
        "contradictory-source",
        "without_verifier",
        "no mock-success fallback",
    ] {
        assert_contains(&harness, needle);
    }
}
