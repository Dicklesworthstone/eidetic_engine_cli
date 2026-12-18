#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM=fm-state_files-invalid-database-header
target="$(ee_storage_root "$(doctor_fixture_target)")"
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
doctor_fixture_seed_image "$FM" "$target"
python3 -BI - "$base/seed.db" "$target/.ee/ee.db" <<'PY'
import shutil
import sys

with open(sys.argv[1], "rb") as source, open(sys.argv[2], "xb") as damaged:
    if source.read(16) != b"SQLite format 3\x00":
        raise SystemExit("expected a healthy SQLite signature")
    damaged.write(b"XQLite format 3\x00")
    shutil.copyfileobj(source, damaged)
PY
doctor_fixture_corrupt "$FM" P0 state_files
