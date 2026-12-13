#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Use the same real first-sync exchange as the recovery test. The extended
# run also drives a terminal and an enrolled broker in the isolated root.
# Set EE_BINARY, EE_EXPECTED_COMMIT and EE_EXPECTED_SHA256 from the pinned
# build. Require exit zero and 17 ee.test_event.v1 records in order through
# "complete" (15 arms). EE_TEST_LOG_PATH must be fresh when supplied.
if [[ "${1:-}" == --live-invites && $# == 1 ]]; then
  : "${EE_EXPECTED_COMMIT:?supply the full candidate commit}"
  : "${EE_EXPECTED_SHA256:?supply the candidate executable digest}"
  exec bash "$SCRIPT_DIR/e2e_overhaul/mesh_local_two_node_demo.sh" --live-invites
elif (( $# )); then
  echo 'usage: e2e_mesh_peer_enrollment.sh [--live-invites]' >&2
  exit 2
fi

# shellcheck source=scripts/lib/mesh_e2e_outcomes.sh
source "$SCRIPT_DIR/lib/mesh_e2e_outcomes.sh"

surface="mesh_peer_enrollment"
scenarios=(
  pair
  deny
  rotate
  revoke
  unknown_peer
)

mesh_e2e_emit_note "$surface" "matrix" "peer enrollment fixture loaded"
for scenario in "${scenarios[@]}"; do
  case "$scenario" in
    pair) command='ee mesh peer add --profile body-allowed --yes --json' ;;
    deny) command='ee mesh peer add --profile body-allowed --responder-capability mesh:metadata --yes --json' ;;
    rotate) command='ee mesh peer rotate peer_... --public-key-fingerprint blake3:rotated --json' ;;
    revoke) command='ee mesh peer revoke peer_... --json' ;;
    unknown_peer) command='ee mesh peer unknown-attempt --tailscale-node-key nodekey:unknown --json' ;;
  esac
  mesh_e2e_emit_scheduled "$surface" "$scenario" "$command"
done

if [[ ! -x scripts/rch_verify.sh ]]; then
  mesh_e2e_emit_skipped "$surface" "scripts/rch_verify.sh not found; refusing to run mesh peer enrollment cargo test locally" "${scenarios[@]}"
  exit 2
fi

mesh_e2e_run_with_outcomes "$surface" "${scenarios[@]}" -- \
  env RCH_REQUIRE_REMOTE=1 scripts/rch_verify.sh --pinned-franken-stack --treeish HEAD --bead-id bd-1x87h --summary --no-write -- cargo test --locked --test integration_g_m mesh_peer_enrollment:: -- --nocapture
