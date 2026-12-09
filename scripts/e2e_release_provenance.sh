#!/usr/bin/env bash
# Release signature and provenance gate for a DSR staging directory.
# Asset-dir mode executes the shipped installer's actual verification helpers.
# Transport is local; no GitHub Actions service or network access is involved.
set -euo pipefail

MODE="static"
ASSET_DIR=""
RELEASE_VERSION=""
REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"

usage() {
  cat <<'EOF'
Usage: scripts/e2e_release_provenance.sh [--static]
       scripts/e2e_release_provenance.sh --asset-dir DIR --version vX.Y.Z [--verify-signature]

  --static            Check in-repo signing and installer contracts (default)
  --asset-dir DIR     Verify archives and signed provenance in a staging directory
  --version vX.Y.Z    Expected release tag, independently supplied by the caller
  --verify-signature  Explicitly request the always-required signature checks

Asset-dir mode requires the verifier and never falls back to checksum-only
verification. Public keys and expected versions are not read from the assets.
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --static) MODE="static"; shift ;;
    --asset-dir|--version)
      if [ $# -lt 2 ] || [ -z "$2" ] || [[ "$2" == -* ]]; then
        echo "missing value for $1" >&2
        exit 2
      fi
      if [ "$1" = "--asset-dir" ]; then
        MODE="asset-dir"
        ASSET_DIR="$2"
      else
        RELEASE_VERSION="$2"
      fi
      shift 2
      ;;
    --verify-signature) shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

require_contains() {
  if ! grep -qF -- "$2" "$1"; then
    echo "missing release-signing contract in $1: $2" >&2
    exit 1
  fi
}

static_contract() {
  local installer="$REPO_ROOT/install.sh"
  local windows_installer="$REPO_ROOT/install.ps1"
  local signing_doc="$REPO_ROOT/docs/security/release-signing.md"
  local public_key
  public_key="$(awk 'NR == 2 { print; exit }' "$REPO_ROOT/signing/minisign-epoch2.pub")"
  if [ -z "$public_key" ]; then
    echo "missing committed minisign epoch2 public key" >&2
    exit 1
  fi
  require_contains "$installer" "$public_key"
  require_contains "$windows_installer" "$public_key"
  require_contains "$installer" '--allow-unverified'
  require_contains "$windows_installer" 'AllowUnverified'
  require_contains "$installer" '--require-provenance'
  require_contains "$windows_installer" 'RequireProvenance'
  require_contains "$installer" 'verify_release_signature "$TMP/$TAR" "$URL"'
  require_contains "$installer" 'verify_provenance_bundle "$TMP/$TAR" "$URL"'
  require_contains "$installer" 'verify_minisign_signature'
  require_contains "$installer" 'https://slsa.dev/provenance/v1'
  require_contains "$installer" '.provenance.json'
  require_contains "$installer" '.minisig'
  require_contains "$signing_doc" 'signing/minisign-epoch2.pub'
  require_contains "$signing_doc" '--allow-unverified'
  require_contains "$signing_doc" '--require-provenance'
  require_contains "$REPO_ROOT/README.md" '--allow-unverified'
  require_contains "$REPO_ROOT/README.md" '--require-provenance'
}

validate_asset_dir() {
  if [ ! -d "$ASSET_DIR" ]; then
    echo "asset directory not found: $ASSET_DIR" >&2
    exit 2
  fi
  if [[ ! "$RELEASE_VERSION" =~ ^v[0-9]+\.[0-9]+\.[0-9]+([+-][A-Za-z0-9.-]+)?$ ]]; then
    echo "--asset-dir requires --version vX.Y.Z (the expected release tag)" >&2
    exit 2
  fi
  if ! command -v python3 >/dev/null 2>&1; then
    echo "python3 is required for provenance JSON validation" >&2
    exit 2
  fi

  local dir main_flow_line
  dir="$(cd "$ASSET_DIR" && pwd)"
  main_flow_line="$(awk '/^# Main flow$/ { print NR; exit }' "$REPO_ROOT/install.sh")"
  if [ -z "$main_flow_line" ]; then
    echo "cannot locate install.sh's main-flow boundary" >&2
    exit 1
  fi
  # This function is called without arguments: sourcing cannot interpret the
  # gate's own flags. Stop before the installer's top-level installation.
  # shellcheck disable=SC1090
  source <(head -n "$((main_flow_line - 1))" "$REPO_ROOT/install.sh")
  VERSION="$RELEASE_VERSION"
  REQUIRE_PROVENANCE=1
  ALLOW_UNVERIFIED=0
  REQUIRE_KEYLESS=0
  NO_CHECKSUM=0
  TMP="$(mktemp -d)"

  # Replace transport only. Trust roots, authenticated comments, crypto, and
  # provenance validation remain exactly the installer's implementation.
  fetch_or_classify_absence() {
    EE_FETCH_CLASSIFICATION="unknown"
    if [ ! -f "$1" ]; then
      EE_FETCH_CLASSIFICATION="absent"
      return 1
    fi
    cp "$1" "$2"
  }

  local artifact checksum count=0
  for artifact in "$dir"/ee-*.tar.xz; do
    if [ ! -f "$artifact" ]; then
      echo "no ee-*.tar.xz artifacts found in $dir" >&2
      exit 1
    fi
    if [ ! -f "$artifact.sha256" ]; then
      echo "missing checksum sidecar for $artifact" >&2
      exit 1
    fi
    checksum="$(awk 'NR == 1 { print $1; exit }' "$artifact.sha256")"
    verify_checksum "$artifact" "$checksum"
    verify_release_signature "$artifact" "$artifact"
    verify_provenance_bundle "$artifact" "$artifact"
    count=$((count + 1))
  done
  printf 'Verified %s release archives and signed provenance for %s.\n' "$count" "$VERSION"
  printf 'Verification evidence retained at %s\n' "$TMP"
}

case "$MODE" in
  static) static_contract; echo "release signing static contract passed" ;;
  asset-dir) validate_asset_dir ;;
  *) echo "invalid mode: $MODE" >&2; exit 2 ;;
esac
