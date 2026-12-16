#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

# Compare Doctor and the migration preview on the same copy before and
# after one edit. The routing warning alone cannot establish content drift.
FM="fm-schema_migrations-shard-fanout-catalog-hash-mismatch"
trap 'printf "%s setup failed at line %s\n" "$FM" "$LINENO" >&2' ERR
target="$(doctor_fixture_target)"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
command -v "$ee_bin" >/dev/null
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
export EE_SHARD_FANOUT_ENABLED=0
doctor_fixture_healthy_store "$FM" "$target" "$ee_bin"
"$ee_bin" maintenance wal-checkpoint --workspace "$target" --mode truncate --json > "$base/checkpoint.json"

mkdir -p "$base/shard-root/shards"
printf 'export EE_SHARD_FANOUT_ENABLED=1\nexport EE_SHARDS_DIR=%q\n' "$base/shard-root/shards" > "$base/env.sh"
# shellcheck disable=SC1091
. "$base/env.sh"
"$ee_bin" migrate shard-fanout --workspace "$target" --json > "$base/shard-migrate.json"
jq -e --arg root "$EE_SHARDS_DIR" '
    .schema == "ee.response.v2" and .success == true and
    .data.apply.outcome == "applied" and .data.apply.shardRoot == $root and
    .data.apply.routingMode == "legacy" and .data.apply.catalogRowsWritten == 1 and
    (.data.apply.workspaces | length == 1)
' "$base/shard-migrate.json" >/dev/null
catalog="$base/shard-root/catalog.db"
shard="$(jq -er '.data.apply.workspaces[0].shardPath' "$base/shard-migrate.json")"
test -f "$catalog"
[[ "${shard%/*}" == "$EE_SHARDS_DIR" && -f "$shard" && ! -L "$shard" ]]
printf '%s\n' "${shard#"$target/"}" > "$base/shard-path"
"$ee_bin" migrate shard-fanout --workspace "$target" --dry-run --json > "$base/plan-before.json"
jq -e '.success and .data.dryRun and .data.plan.blockers == []' "$base/plan-before.json" >/dev/null
doctor_fixture_sha256 "$catalog" > "$base/catalog.before"
cp -p "$shard" "$base/shard.migrated.db"
"$ee_bin" doctor --workspace "$target" --full --json > "$base/doctor-before.json"
test "$(doctor_fixture_sha256 "$catalog")" = "$(cat "$base/catalog.before")"
test "$(doctor_fixture_sha256 "$shard")" = "$(doctor_fixture_sha256 "$base/shard.migrated.db")"
python3 -BI - "$shard" <<'PY'
import sqlite3
import sys
from contextlib import closing
from pathlib import Path

with closing(sqlite3.connect(Path(sys.argv[1]).as_uri() + "?mode=rw", uri=True)) as db:
    with db:
        changed = db.execute(
            "UPDATE memories SET content = content || ' [tampered after migration]' "
            "WHERE rowid = (SELECT MIN(rowid) FROM memories)"
        )
        if changed.rowcount != 1:
            raise SystemExit("expected exactly one changed memory")
PY

doctor_fixture_corrupt "$FM" "P0" "schema_migrations"
if [ "$(doctor_fixture_sha256 "$shard")" = "$(doctor_fixture_sha256 "$base/shard.migrated.db")" ]; then
    printf 'shard fixture: the shard bytes did not change after the tamper\n' >&2
    exit 1
fi
printf 'changed one memory in the isolated shard\n' >&2
