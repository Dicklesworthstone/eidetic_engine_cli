#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Exercise actual signed removal and offline catch-up in isolated stores.
if [[ "${1:-}" == --live-removals && $# == 1 ]]; then
  : "${EE_EXPECTED_COMMIT:?supply the full candidate commit}"
  : "${EE_EXPECTED_SHA256:?supply the candidate executable digest}"
  exec bash "$SCRIPT_DIR/e2e_overhaul/mesh_local_two_node_demo.sh" --live-removals
elif (( $# )); then
  echo 'usage: e2e_mesh_replay_convergence.sh [--live-removals]' >&2
  exit 2
fi

# shellcheck source=scripts/lib/mesh_e2e_outcomes.sh
source "$SCRIPT_DIR/lib/mesh_e2e_outcomes.sh"

surface="mesh_replay_convergence"
scenarios=(
  event_hash_and_range_summary_are_deterministic
  missed_ranges_and_out_of_order_batches
  partition_then_rejoin_converges
  conflicting_revisions_are_explicit
  tombstone_and_validity_propagate
  peer_restart_rehydrates_durable_log
)

for scenario in "${scenarios[@]}"; do
  mesh_e2e_emit_scheduled "$surface" "$scenario"
done

rch_bin="${RCH_BIN:-rch}"
if ! command -v "$rch_bin" >/dev/null 2>&1; then
  mesh_e2e_emit_skipped "$surface" "RCH binary not found; refusing to run mesh replay convergence cargo test locally" "${scenarios[@]}"
  exit 2
fi

mesh_e2e_run_with_outcomes "$surface" "${scenarios[@]}" -- \
  env RCH_REQUIRE_REMOTE=1 "$rch_bin" exec -- cargo test --locked --test integration_g_m mesh_replay_convergence:: -- --nocapture
