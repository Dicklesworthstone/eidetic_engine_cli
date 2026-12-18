#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
FM="fm-workspace_config-nested-ee-markers"
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != "1" ]; then
    printf '%s assertion requires EE_DOCTOR_FIXTURE_RUN_EE=1; marker-only checks are insufficient\n' "$FM" >&2
    exit 2
fi
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
doctor_fixture_pin_binary
ee_bin="$EE_DOCTOR_FIXTURE_BINARY"
base="$target/.fixture_baseline"
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"
unset EE_WORKSPACE
child="$target/nested/child"
if [[ ! -f "$base/child-path" || -L "$base/child-path" || -L "$target/nested" ||
      -L "$child" || ! -d "$child/.ee" || -L "$child/.ee" || -L "$child/.ee/ee.db" ]] ||
   ! printf 'nested/child\n' | cmp -s - "$base/child-path"; then
    printf 'fixture assert: invalid nested workspace under %s\n' "$target" >&2
    exit 1
fi

# Independent witness: from inside the nested store, ee's own resolution still
# sees two markers in the ancestry, and the nearest one (the child) wins.
(cd "$child" && "$ee_bin" --json workspace resolve) > "$base/resolve-assert.json"
if ! doctor_fixture_check_resolution "$base/resolve-assert.json" "$child" "$target" discovered; then
    printf 'fixture assert: %s witness lost: resolve from the child no longer reports workspace_nested_markers; see %s\n' \
        "$FM" "$base/resolve-assert.json" >&2
    exit 1
fi
# doctor runs on the OUTER workspace, from inside the nested one: the most
# favourable position for it to notice the nesting.
cd "$child" || exit 2
doctor_fixture_assert_pinned_gap "$FM" "-"
test -d "$child/.ee"
