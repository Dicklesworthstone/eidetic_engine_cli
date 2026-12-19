#!/usr/bin/env bash
# Unit checks for scripts/lib/ee_binary_resolution.sh.
#
# This test is intentionally shell-only: it stubs cargo and jq so it can prove
# target-directory resolution without starting a Cargo build.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# shellcheck source=scripts/lib/ee_binary_resolution.sh
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh"

assert_eq() {
    local actual="${1:?actual required}"
    local expected="${2:?expected required}"
    local label="${3:?label required}"

    if [ "$actual" != "$expected" ]; then
        printf 'FAIL %s\nexpected: %s\nactual:   %s\n' "$label" "$expected" "$actual" >&2
        exit 1
    fi
    printf 'ok %s\n' "$label"
}

# assert_eq cannot express "produced nothing": its `${1:?actual required}` aborts
# on an empty first argument, so an emptiness check written with it fails for the
# wrong reason. The silent cases matter here -- a warning that also fires when
# nothing is wrong is noise, and noise is how a warning gets ignored -- so they
# get an assertion that can actually represent empty.
assert_silent() {
    local actual="${1-}"
    local label="${2:?label required}"

    if [ -n "$actual" ]; then
        printf 'FAIL %s\nexpected: (no output)\nactual:   %s\n' "$label" "$actual" >&2
        exit 1
    fi
    printf 'ok %s\n' "$label"
}

SCRATCH_PARENT="$(cd "${TMPDIR:-/tmp}" && pwd -P)"
SCRATCH_ROOT="$(mktemp -d "$SCRATCH_PARENT/ee-binary-resolution-test.XXXXXXXX")"
FAKE_BIN="$SCRATCH_ROOT/bin"
mkdir -p "$FAKE_BIN"

# With automatic export, a parent shell can pass a source guard to a new
# interpreter without the functions it guards. Start with no imported functions.
env -i PATH="$PATH" _EE_TMPROOT_SOURCED=1 HOME="$SCRATCH_ROOT/parent" \
    EE_DATABASE_PATH="$SCRATCH_ROOT/parent.db" EE_INDEX_DIR="$SCRATCH_ROOT/parent-index" \
    "$BASH" -su -- "$REPO_ROOT/scripts/lib/e2e_tmproot.sh" "$SCRATCH_ROOT/fresh-shell" <<'BASH'
source "$1" || exit 1
ee_isolate_data_dirs "$2" || exit 1
[[ "$HOME" == "$2/home" && "$XDG_DATA_HOME" == "$2/xdg/data" &&
   -z "${EE_DATABASE_PATH+set}" && -z "${EE_INDEX_DIR+set}" ]]
BASH
printf 'ok fresh shell isolates storage despite an inherited source guard\n'

# Every storage override wins over HOME and XDG in the CLI. Keep model
# fixtures accessible while discarding paths into the parent environment.
(
    export EE_WORKSPACE="$SCRATCH_ROOT/parent" USERPROFILE="$SCRATCH_ROOT/parent-home"
    export EE_PROFILE=invalid-parent-profile
    export EE_JSON=1 EE_AGENT_MODE=1 EE_HOOK_MODE=1 EE_OUTPUT_FORMAT=json EE_FORMAT=json
    export TOON_DEFAULT_FORMAT=json EE_DISABLE_TOON=1 EE_MAX_OUTPUT_TOKENS=3 EE_MAX_TOKENS=invalid
    export CASS_DATA_DIR="$SCRATCH_ROOT/parent-cass" CASS_DB_PATH="$SCRATCH_ROOT/parent-cass.db"
    export EE_CASS_BINARY="$SCRATCH_ROOT/parent-bin/cass"
    export CODEX_HOME="$SCRATCH_ROOT/parent-codex" CLAUDE_CONFIG_DIR="$SCRATCH_ROOT/parent-claude"
    export EE_DATABASE_PATH="$SCRATCH_ROOT/parent.db" EE_INDEX_DIR="$SCRATCH_ROOT/parent-index"
    export EE_WORKSPACE_REGISTRY="$SCRATCH_ROOT/parent-registry" EE_SHARDS_DIR="$SCRATCH_ROOT/parent-shards"
    export EE_DEMO_EVIDENCE_ROOT="$SCRATCH_ROOT/parent-demos" EE_SHARD_FANOUT_ENABLED=1
    export EE_SCIENCE_BACKEND_PATH="$SCRATCH_ROOT/parent-backend"
    export EE_MESH_ENABLED=1 EE_MESH_MODE=cache
    export EE_TAILSCALE_BINARY_OVERRIDE="$SCRATCH_ROOT/parent-bin/tailscale"
    export EE_TAILSCALE_PROBE_SOCKET_OVERRIDE="$SCRATCH_ROOT/parent.sock"
    export EE_FLIGHT_RECORDER_DIR=parent EE_L2_PACK_CACHE_DIR=parent EE_AMBIENT_CONTEXT_STATE_DIR=parent
    export EE_L2_PACK_CACHE_BYTES=invalid EE_L2_PACK_CACHE_DISABLE=invalid
    export EE_ALLOW_TRACKED_STORE=1 EE_REFLECTION_HMAC_KEY_PATH=parent EE_REFLECTION_HMAC_KEY_ID=parent
    export EE_EMBED_MODEL_FIXTURE_DIR="$SCRATCH_ROOT/models"
    export EE_EMBED_BACKEND=remote EE_EMBED_REMOTE_URL=http://127.0.0.1:1
    export EE_EMBED_REMOTE_MODEL=synthetic EE_EMBED_REMOTE_DIMENSION=128
    export EE_EMBED_REMOTE_API_KEY=synthetic EE_EMBED_DOWNLOAD=auto
    export EE_EMBED_MODEL_PATH="$SCRATCH_ROOT/host-fault" XDG_RUNTIME_DIR="$SCRATCH_ROOT/host-runtime"
    export GIT_DIR=parent GIT_COMMON_DIR=parent GIT_WORK_TREE=parent GIT_OBJECT_DIRECTORY=parent
    export GIT_CONFIG_GLOBAL=parent GIT_CONFIG_PARAMETERS=parent GIT_CONFIG_COUNT=1
    unset EE_EMBED_MODEL_DIR
    ee_isolate_data_dirs "$SCRATCH_ROOT/child"
    assert_eq "$USERPROFILE" "$HOME" "isolate the platform home"
    assert_eq "$XDG_RUNTIME_DIR" "$SCRATCH_ROOT/child/xdg/run" "private runtime root"
    assert_eq "$EE_L2_PACK_CACHE_DIR" "$XDG_CACHE_HOME/ee/pack-l2" "private pack cache root"
    for dir in "$HOME" "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR"; do
        [[ "$dir" == "$SCRATCH_ROOT/child/"* && -d "$dir" ]] || exit 1
    done
    for var in EE_PROFILE EE_WORKSPACE EE_DATABASE_PATH EE_INDEX_DIR EE_WORKSPACE_REGISTRY EE_SHARDS_DIR \
        EE_JSON EE_AGENT_MODE EE_HOOK_MODE EE_OUTPUT_FORMAT EE_FORMAT TOON_DEFAULT_FORMAT \
        EE_DISABLE_TOON EE_MAX_OUTPUT_TOKENS EE_MAX_TOKENS \
        EE_DEMO_EVIDENCE_ROOT EE_SHARD_FANOUT_ENABLED EE_SCIENCE_BACKEND_PATH \
        EE_MESH_ENABLED EE_MESH_MODE EE_TAILSCALE_BINARY_OVERRIDE EE_TAILSCALE_PROBE_SOCKET_OVERRIDE \
        CASS_DATA_DIR CASS_DB_PATH EE_CASS_BINARY CODEX_HOME CLAUDE_CONFIG_DIR \
        GIT_DIR GIT_COMMON_DIR GIT_WORK_TREE GIT_OBJECT_DIRECTORY GIT_CONFIG_GLOBAL GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT \
        EE_ALLOW_TRACKED_STORE EE_REFLECTION_HMAC_KEY_PATH EE_REFLECTION_HMAC_KEY_ID \
        EE_FLIGHT_RECORDER_DIR EE_L2_PACK_CACHE_BYTES EE_L2_PACK_CACHE_DISABLE EE_AMBIENT_CONTEXT_STATE_DIR \
        EE_EMBED_BACKEND EE_EMBED_REMOTE_URL EE_EMBED_REMOTE_MODEL \
        EE_EMBED_REMOTE_DIMENSION EE_EMBED_REMOTE_API_KEY EE_EMBED_MODEL_PATH; do
        if [[ -n "${!var+x}" ]]; then
            printf 'FAIL inherited override %s\n' "$var" >&2
            exit 1
        fi
    done
    assert_eq "$EE_EMBED_MODEL_DIR" "$EE_EMBED_MODEL_FIXTURE_DIR" "isolated model fixture"
    CASS_DATA_DIR="$SCRATCH_ROOT/child/cass" EE_CASS_BINARY="$SCRATCH_ROOT/bin/cass" \
        bash -c '[[ "$CASS_DATA_DIR" == "$1/child/cass" && "$EE_CASS_BINARY" == "$1/bin/cass" ]]' _ "$SCRATCH_ROOT"
    assert_eq "$EE_EMBED_DOWNLOAD" off "ignore host download policy"
    EE_OUTPUT_FORMAT=toon EE_MAX_OUTPUT_TOKENS=500 "$BASH" -su <<'BASH'
[[ "$EE_OUTPUT_FORMAT" == toon && "$EE_MAX_OUTPUT_TOKENS" == 500 &&
   -z "${EE_DISABLE_TOON+set}" && -z "${EE_JSON+set}" ]]
BASH
    printf 'ok output format and budget can be selected after isolation\n'
    EE_EMBED_MODEL_PATH="$SCRATCH_ROOT/child/missing" \
        bash -c '[[ "$EE_EMBED_MODEL_PATH" == "$1" ]]' _ "$SCRATCH_ROOT/child/missing"
    export EE_EMBED_MODEL_DIR="$SCRATCH_ROOT/explicit"
    ee_isolate_data_dirs "$SCRATCH_ROOT/epic" --hidden
    assert_eq "$EE_EMBED_MODEL_DIR" "$SCRATCH_ROOT/explicit" "preserve explicit local model"
    assert_eq "$HOME" "$SCRATCH_ROOT/epic/.home" "overhaul hidden home"
    assert_eq "$XDG_CONFIG_HOME" "$SCRATCH_ROOT/epic/.xdg/config" "overhaul hidden config"
    assert_eq "$XDG_RUNTIME_DIR" "$SCRATCH_ROOT/epic/.xdg/run" "overhaul hidden runtime"
    assert_eq "$EE_L2_PACK_CACHE_DIR" "$SCRATCH_ROOT/epic/.xdg/cache/ee/pack-l2" "overhaul private pack cache"
)

# A hook can export an absolute index path. Exercise the same Git calls as
# the freshness fixtures and verify where the staged file actually lands.
(
    repo="$SCRATCH_ROOT/git-fixture"
    export GIT_INDEX_FILE="$SCRATCH_ROOT/parent.index"
    ee_isolate_data_dirs "$repo"
    git -C "$repo" init -q -b main
    printf 'fixture\n' > "$repo/README.md"
    git -C "$repo" add README.md
    [[ ! -e "$SCRATCH_ROOT/parent.index" && -f "$repo/.git/index" ]] || exit 1
    assert_eq "$(git -C "$repo" ls-files)" README.md "fixture Git writes only its own index"
)

if [[ -L /tmp && /tmp -ef /private/tmp ]]; then
    (
        mac_root="$(mktemp -d /tmp/ee-runtime.XXXXXX)"
        ee_isolate_data_dirs "$mac_root"
        assert_eq "$XDG_CONFIG_HOME" "/private$mac_root/xdg/config" "avoid a symlink in the macOS config path"
    )
fi

(
    export HOME="$SCRATCH_ROOT/host" XDG_DATA_HOME="$SCRATCH_ROOT/host-data" EE_EMBED_DOWNLOAD=auto
    HOME=prefix XDG_DATA_HOME=prefix EE_EMBED_DOWNLOAD=auto EE_L2_PACK_CACHE_DIR=prefix \
        ee_isolate_data_dirs "$SCRATCH_ROOT/prefix"
    assert_eq "$HOME" "$SCRATCH_ROOT/prefix/home" "function assignment cannot restore parent HOME"
    assert_eq "$XDG_DATA_HOME" "$SCRATCH_ROOT/prefix/xdg/data" "function assignment cannot restore parent data"
    assert_eq "$EE_EMBED_DOWNLOAD" off "function assignment cannot restore downloads"
    assert_eq "$(printenv EE_L2_PACK_CACHE_DIR)" "$XDG_CACHE_HOME/ee/pack-l2" "child inherits private pack cache after prefix"
)

if command -v zsh >/dev/null 2>&1; then
    rc=0
    EE_E2E_TMPDIR="$SCRATCH_ROOT" HOME="$SCRATCH_ROOT/host" EE_DATABASE_PATH="$SCRATCH_ROOT/parent.db" \
        zsh -fc '
            source "$1/scripts/lib/ee_binary_resolution.sh" || exit 1
            _ee_isolate_version_probe
            [[ "$HOME" == "$EE_E2E_TMPDIR"/ee-version.*/home && -d "$HOME" ]] || exit 1
            [[ "$USERPROFILE" == "$HOME" && -d "$XDG_CONFIG_HOME" && -z "${EE_DATABASE_PATH+set}" ]]
        ' _ "$REPO_ROOT" || rc=$?
    assert_eq "$rc" 0 "zsh version probe isolates home and clears parent storage"
fi

for var in HOME USERPROFILE XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME XDG_STATE_HOME EE_WORKSPACE EE_DATABASE_PATH EE_INDEX_DIR \
    EE_JSON EE_AGENT_MODE EE_HOOK_MODE EE_OUTPUT_FORMAT EE_FORMAT TOON_DEFAULT_FORMAT \
    EE_DISABLE_TOON EE_MAX_OUTPUT_TOKENS EE_MAX_TOKENS \
    EE_DEMO_EVIDENCE_ROOT EE_SHARD_FANOUT_ENABLED EE_SCIENCE_BACKEND_PATH \
    EE_MESH_ENABLED EE_MESH_MODE EE_TAILSCALE_BINARY_OVERRIDE EE_TAILSCALE_PROBE_SOCKET_OVERRIDE \
    CASS_DATA_DIR CASS_DB_PATH EE_CASS_BINARY CODEX_HOME CLAUDE_CONFIG_DIR \
    EE_L2_PACK_CACHE_DIR EE_L2_PACK_CACHE_BYTES EE_L2_PACK_CACHE_DISABLE \
    GIT_INDEX_FILE XDG_RUNTIME_DIR EE_PROFILE EE_EMBED_BACKEND EE_EMBED_REMOTE_API_KEY EE_EMBED_MODEL_PATH EE_EMBED_DOWNLOAD; do
    rc=0
    (
        set +e
        readonly "$var"
        ee_isolate_data_dirs "$SCRATCH_ROOT/readonly-$var"
        exit 0
    ) 2>"$SCRATCH_ROOT/readonly-$var.err" || rc=$?
    assert_eq "$rc" 3 "refuse read-only $var before a child can inherit it"
done

for link in root root-dot home xdg xdg/config xdg/data/ee xdg/cache/ee/pack-l2 xdg/run xdg/run/ee \
    .home .xdg .xdg/state .xdg/cache/ee .xdg/cache/ee/pack-l2 .xdg/run; do
    case_dir="$(mktemp -d "$SCRATCH_ROOT/isolation.XXXXXX")"
    target="$case_dir/outside"
    workspace="$case_dir/ws"
    mkdir "$target"
    if [[ "$link" = root || "$link" = root-dot ]]; then
        ln -s "$target" "$workspace"
    else
        mkdir -p "$(dirname "$workspace/$link")"
        ln -s "$target" "$workspace/$link"
    fi
    layout=""
    if [[ "$link" == .* ]]; then layout=--hidden; fi
    suffix="//"
    if [ "$link" = root-dot ]; then suffix="//.//./."; layout=--hidden; fi
    rc=0
    (
        set +e
        ee_isolate_data_dirs "$workspace$suffix" "$layout"
        exit 0
    ) 2>"$case_dir/isolation.err" || rc=$?
    assert_eq "$rc" 3 "reject linked $link before launch"
    assert_silent "$(find "$target" -mindepth 1 -print)" "linked $link destination unchanged"
done

(
    clean_root="$(mktemp -d "$SCRATCH_ROOT/real.XXXXXX")"
    ee_isolate_data_dirs "$clean_root//.//./."
    assert_eq "$HOME" "$clean_root/home" "normalize a real directory with trailing dots"
    assert_eq "$XDG_DATA_HOME" "$clean_root/xdg/data" "use normalized data path"
)

(
    base="$(mktemp -d "$SCRATCH_ROOT/parent.XXXXXX")"
    mkdir -p "$base/other/child" "$base/work"
    ln -s "$base/other/child" "$base/work/linked"
    for layout in normal --hidden; do
        rc=0
        (ee_isolate_data_dirs "$base/work/linked//./missing/nested" "$layout") \
            2>"$base/ancestor-$layout.err" || rc=$?
        assert_eq "$rc" 3 "reject linked workspace ancestor ($layout)"
        entries="$(find "$base/other/child" -mindepth 1 -print)" || exit 1
        assert_silent "$entries" "no directories created below linked ancestor ($layout)"
    done
    rc=0
    (ee_isolate_data_dirs "$base/work/linked/../.") 2>"$base/parent.err" || rc=$?
    assert_eq "$rc" 3 "reject parent traversal through a linked workspace"
    assert_silent "$(find "$base/other" -mindepth 1 ! -name child -print)" "linked parent untouched"

    cd "$base/work" || exit 1
    here="$PWD"
    rc=0
    (ee_isolate_data_dirs linked/missing) 2>"$base/relative-link.err" || rc=$?
    assert_eq "$rc" 3 "refuse relative workspace through a linked ancestor"
    entries="$(find "$base/other/child" -mindepth 1 -print)" || exit 1
    assert_silent "$entries" "relative link target untouched"
    rc=0
    (PWD="$base/other"; ee_isolate_data_dirs relative) 2>"$base/stale.err" || rc=$?
    assert_eq "$rc" 3 "refuse relative storage with a stale PWD"
    assert_silent "$(find "$base/other" -mindepth 1 ! -name child -print)" "stale PWD untouched"
    ee_isolate_data_dirs "real parent//./missing/nested" --hidden
    [[ "$HOME" -ef "$here/real parent/missing/nested/.home" ]] || exit 1
    [[ "$XDG_CONFIG_HOME" -ef "$here/real parent/missing/nested/.xdg/config" ]] || exit 1
    ee_isolate_data_dirs relative
    cd "$base/other" || exit 1
    assert_eq "$HOME" "$here/relative/home" "relative home survives a directory change"
    assert_eq "$XDG_CONFIG_HOME" "$here/relative/xdg/config" "relative config survives a directory change"
    [[ -d "$HOME" && -d "$XDG_CONFIG_HOME" ]] || exit 1
)

cat >"$FAKE_BIN/cargo" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
if [ "$#" -ge 1 ] && [ "$1" = "metadata" ]; then
    printf '{"target_directory":"/fixture/cargo-metadata-target"}\n'
    exit 0
fi
printf 'unexpected cargo invocation: %s\n' "$*" >&2
exit 2
SH

cat >"$FAKE_BIN/jq" <<'SH'
#!/usr/bin/env bash
set -euo pipefail
cat >/dev/null
printf '/fixture/cargo-metadata-target\n'
SH

chmod +x "$FAKE_BIN/cargo" "$FAKE_BIN/jq"

explicit_binary="$(
    EE_BINARY="/custom/bin/ee" \
        CARGO_TARGET_DIR="/external/target" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary release
)"
assert_eq "$explicit_binary" "/custom/bin/ee" "explicit EE_BINARY wins"

cargo_target_binary="$(
    unset EE_BINARY
    CARGO_TARGET_DIR="/Volumes/USBNVME16TB/temp_agent_space/cargo-target" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary debug
)"
assert_eq \
    "$cargo_target_binary" \
    "/Volumes/USBNVME16TB/temp_agent_space/cargo-target/debug/ee" \
    "CARGO_TARGET_DIR determines debug binary"

metadata_binary="$(
    unset EE_BINARY CARGO_TARGET_DIR
    PATH="$FAKE_BIN:$PATH" ee_resolve_binary release
)"
assert_eq \
    "$metadata_binary" \
    "/fixture/cargo-metadata-target/release/ee" \
    "cargo metadata target_directory fallback"

fallback_binary="$(
    unset EE_BINARY CARGO_TARGET_DIR
    PATH="/nonexistent" ee_resolve_binary debug
)"
assert_eq "$fallback_binary" "$REPO_ROOT/target/debug/ee" "repo target fallback"

printf 'scratch retained for audit: %s\n' "$SCRATCH_ROOT"

# ---------------------------------------------------------------------------
# bd-smxdr: staleness guard. Resolution alone never caught the real defect --
# a stage can resolve a real, executable binary that is two minor versions
# behind and still report PASS. These arms pin the refusal AND the acceptance:
# an over-broad guard that refuses everything would also "fix" the symptom
# while breaking every stage, so the current-binary arm is load-bearing.
# ---------------------------------------------------------------------------

GUARD_BIN_DIR="$SCRATCH_ROOT/guard"
mkdir -p "$GUARD_BIN_DIR"

guard_source_version="$(ee_source_version)"
if [ -z "$guard_source_version" ]; then
    printf 'FAIL ee_source_version returned empty; Cargo.toml parse broke\n' >&2
    exit 1
fi
printf 'ok ee_source_version reads Cargo.toml (%s)\n' "$guard_source_version"

# A version-only protocol fixture cannot prove source identity.
cat >"$GUARD_BIN_DIR/ee-current" <<SH
#!/bin/sh
echo "ee $guard_source_version"
SH

# A binary two minor versions behind is the measured real-world case.
cat >"$GUARD_BIN_DIR/ee-stale" <<'SH'
#!/bin/sh
echo "ee 0.14.2"
SH

# A binary that prints nothing usable must not be treated as current.
cat >"$GUARD_BIN_DIR/ee-mute" <<'SH'
#!/bin/sh
exit 0
SH

chmod +x "$GUARD_BIN_DIR/ee-current" "$GUARD_BIN_DIR/ee-stale" "$GUARD_BIN_DIR/ee-mute"

guard_verdict() {
    local diagnostic
    diagnostic="$(mktemp "$SCRATCH_ROOT/guard-diagnostic.XXXXXX")"
    if ee_require_current_binary "$1" "guard-test" 2>"$diagnostic"; then
        printf 'accepted\n'
    else
        printf 'refused\n'
    fi
}

assert_eq "$(guard_verdict "$GUARD_BIN_DIR/ee-current")" "refused" \
    "same-version-only fixture is refused without source provenance"
assert_eq "$(guard_verdict "$GUARD_BIN_DIR/ee-stale")" "refused" \
    "stale binary is refused (bd-smxdr countermetric)"
assert_eq "$(guard_verdict "$GUARD_BIN_DIR/ee-mute")" "refused" \
    "binary with unreadable version is refused, not assumed current"
assert_eq "$(guard_verdict "$GUARD_BIN_DIR/does-not-exist")" "refused" \
    "missing binary is refused"

# Path/version diagnostics must remain visible on the source-refusal path.
guard_pass_log="$(ee_require_current_binary "$GUARD_BIN_DIR/ee-current" "guard-test" 2>&1 >/dev/null || true)"
case "$guard_pass_log" in
    *"ee_binary=$GUARD_BIN_DIR/ee-current"*"binary_version=$guard_source_version"*"source_version=$guard_source_version"*)
        printf 'ok source-refusal path still records binary path and both versions\n'
        ;;
    *)
        printf 'FAIL source-refusal path did not record provenance\nactual: %s\n' "$guard_pass_log" >&2
        exit 1
        ;;
esac

# These are protocol unit tests, not evidence that a real candidate was built.
# Real Git repositories make the independent-source side of the check genuine;
# the executable below deliberately serves controlled malformed responses.
python3 - "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh" "$SCRATCH_ROOT" <<'PY'
import json
import os
from pathlib import Path
import subprocess
import sys

library, scratch = Path(sys.argv[1]), Path(sys.argv[2])
fixture = scratch / "source-identity"
fixture.mkdir()
clean_env = dict(os.environ)
for key in list(clean_env):
    if key.startswith("GIT_") or key.startswith("EE_VERIFICATION_"):
        clean_env.pop(key)

def git(root, *args):
    result = subprocess.run(
        ["git", "-C", str(root), "-c", "user.name=Identity Test", "-c",
         "user.email=identity@example.invalid", "-c", "commit.gpgsign=false", *args],
        env=clean_env, capture_output=True, text=True, check=True,
    )
    return result.stdout.strip()

def repository(name):
    root = fixture / name
    root.mkdir()
    (root / "Cargo.toml").write_text('[package]\nname = "ee"\nversion = "0.18.0"\n')
    git(root, "init", "--initial-branch=main")
    git(root, "add", "--", "Cargo.toml")
    git(root, "commit", "-m", name)
    return root, git(root, "rev-parse", "HEAD")

root, expected = repository("candidate")
foreign_root, foreign_commit = repository("foreign")
payload_path = fixture / "payload.json"
binary = fixture / "protocol-fixture"
binary.write_text('#!/bin/sh\ncat "$EE_SOURCE_IDENTITY_UNIT_PAYLOAD"\n')
binary.chmod(0o755)

def envelope(commit=expected):
    return {
        "schema": "ee.response.v2", "success": True,
        "data": {
            "command": "version", "schema": "ee.version.provenance.v1",
            "version": "0.18.0",
            "source": {"gitCommit": commit, "gitDirty": False, "state": "clean"},
        },
    }

def check(label, payload, accepted, *, env_extra=None, repo=root, executable=binary, needle=None):
    payload_path.write_text(json.dumps(payload))
    env = dict(clean_env, EE_SOURCE_IDENTITY_UNIT_PAYLOAD=str(payload_path))
    env.update(env_extra or {})
    result = subprocess.run(
        ["bash", "-c", 'source "$1"; REPO_ROOT="$2"; ee_require_binary_source_identity "$3" unit',
         "identity-unit", str(library), str(repo), str(executable)],
        env=env, capture_output=True, text=True, timeout=20,
    )
    (fixture / f"{label}.stdout").write_text(result.stdout)
    (fixture / f"{label}.stderr").write_text(result.stderr)
    if (result.returncode == 0) != accepted or (needle and needle not in result.stderr):
        raise SystemExit(f"FAIL {label}: rc={result.returncode}\n{result.stdout}\n{result.stderr}")
    print(f"ok source identity unit: {label}")

check("clean-match", envelope(), True)
check("stale-commit", envelope(foreign_commit), False)
# GIT_DIR plus GIT_WORK_TREE can make `git -C candidate` report the foreign
# HEAD and still compare identical file bytes as clean. Ignore that override.
foreign_env = {"GIT_DIR": str(foreign_root / ".git"), "GIT_WORK_TREE": str(root)}
check("foreign-git-cannot-nominate-source", envelope(foreign_commit), False, env_extra=foreign_env)
check("matching-source-survives-foreign-git-env", envelope(), True, env_extra=foreign_env)
check("conflicting-export", envelope(), False,
      env_extra={"EE_VERIFICATION_SOURCE_COMMIT": foreign_commit})
export = root / "export"
export.mkdir()
(export / "Cargo.toml").write_bytes((root / "Cargo.toml").read_bytes())
check("enclosing-repository-is-not-export-identity", envelope(), False, repo=export)
check("independent-export", envelope(), True, repo=export,
      env_extra={"EE_VERIFICATION_SOURCE_COMMIT": expected})
check("malformed-expected-commit", envelope(), False, repo=export,
      env_extra={"EE_VERIFICATION_SOURCE_COMMIT": "short-sha"})
for label, key, value in [
    ("null-commit", "gitCommit", None),
    ("dirty-build", "gitDirty", True),
    ("string-dirty-flag", "gitDirty", "false"),
    ("unknown-state", "state", "unknown"),
]:
    payload = envelope()
    payload["data"]["source"][key] = value
    check(label, payload, False)
for label, key, value in [
    ("wrong-command", "command", "search"),
    ("wrong-version-schema", "schema", "ee.search.v1"),
    ("conflicting-json-version", "version", "0.14.2"),
]:
    payload = envelope()
    payload["data"][key] = value
    check(label, payload, False)
for label, payload in [("null-envelope", None), ("array-envelope", []),
                       ("null-data", {"success": True, "data": None}),
                       ("unsuccessful-envelope", {**envelope(), "success": False})]:
    check(label, payload, False)
hang = fixture / "hanging-provenance"
hang.write_text('#!/bin/sh\nexec sleep 30\n')
hang.chmod(0o755)
check("bounded-provenance", envelope(), False, executable=hang, needle="timed out")
os.utime(root / "Cargo.toml", None)
check("fresh-source-mtime", envelope(), True)
(root / "Cargo.toml").write_text('[package]\nname = "changed"\nversion = "0.18.0"\n')
check("modified-tracked-input", envelope(), False)
PY

# Genuine-artifact controls are opt-in because this shell-only suite must not
# compile locally. The caller supplies an independently exported source tree
# and its commit; neither expectation is read from the executable under test.
if [ -n "${EE_IDENTITY_TEST_MATCHING_BIN:-}" ]; then
    : "${EE_IDENTITY_TEST_SOURCE_ROOT:?supply the matching committed source export}"
    : "${EE_IDENTITY_TEST_SOURCE_COMMIT:?supply the independently known export commit}"
    : "${EE_IDENTITY_TEST_STALE_SOURCE_ROOT:?supply the newer committed source export}"
    : "${EE_IDENTITY_TEST_STALE_SOURCE_COMMIT:?supply its independently known commit}"
    (
        REPO_ROOT="$EE_IDENTITY_TEST_SOURCE_ROOT"
        export EE_VERIFICATION_SOURCE_COMMIT="$EE_IDENTITY_TEST_SOURCE_COMMIT"
        ee_require_current_binary "$EE_IDENTITY_TEST_MATCHING_BIN" real-matching-source
        printf 'ok genuine matching source binary is accepted\n'
        # The same executable and semver, a different independently expected
        # commit: a semver-only guard fails this control.
        REPO_ROOT="$EE_IDENTITY_TEST_STALE_SOURCE_ROOT"
        export EE_VERIFICATION_SOURCE_COMMIT="$EE_IDENTITY_TEST_STALE_SOURCE_COMMIT"
        if ee_require_current_binary "$EE_IDENTITY_TEST_MATCHING_BIN" real-stale-source; then
            printf 'FAIL same-version stale source was admitted\n' >&2
            exit 1
        fi
        printf 'ok genuine same-version stale source binary is refused\n'
        REPO_ROOT="$EE_IDENTITY_TEST_SOURCE_ROOT"
        unset EE_VERIFICATION_SOURCE_COMMIT
        if ee_require_current_binary "$EE_IDENTITY_TEST_MATCHING_BIN" missing-source-expectation; then
            printf 'FAIL unknown source expectation was admitted\n' >&2
            exit 1
        fi
        printf 'ok missing independent source identity is refused\n'
    )
else
    printf 'UNMEASURED genuine source-identity controls: supply EE_IDENTITY_TEST_MATCHING_BIN and its independent source export\n'
fi

# ---------------------------------------------------------------------------
# bd-udjrq: wrong-PLATFORM guard. The staleness arms above all assume the
# binary runs. Measured on the Mac dev host 2026-09-18, it did not: the shared
# Cargo target directory held Linux x86-64 ELF `debug/ee` and `release/ee`
# (the RCH-E327 wrong-platform-artifact class), `[ -x ]` accepted both because
# the executable BIT was set, and scripts/e2e_session_budget.sh reported 15
# assert_fails whose single cause was `exec format error` behind exit 126.
#
# Both arms are load-bearing. A guard that refuses every binary would also
# silence those 15 failures, so the acceptance arm is what stops the refusal
# from becoming a blanket one -- and the stale-binary arm below pins the
# distinction the guard must NOT collapse: a stale binary RUNS, and is
# rejected later, by version, with a different message.
# ---------------------------------------------------------------------------

PLATFORM_BIN_DIR="$SCRATCH_ROOT/platform"
mkdir -p "$PLATFORM_BIN_DIR"

# A file with the executable bit set and a header no kernel will load. Built
# from garbage rather than copied from the real ELF so the fixture is invalid
# on Linux CI too, where a genuine x86-64 ELF would simply run.
printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000not-a-real-binary' \
    >"$PLATFORM_BIN_DIR/ee-foreign"
chmod +x "$PLATFORM_BIN_DIR/ee-foreign"

if [ ! -x "$PLATFORM_BIN_DIR/ee-foreign" ]; then
    printf 'FAIL fixture setup: ee-foreign is not marked executable, so the\n' >&2
    printf '     arm below would pass for the wrong reason (-x, not format).\n' >&2
    exit 1
fi
printf 'ok fixture ee-foreign has the executable bit set (refusal must come from format)\n'

platform_verdict() {
    if ee_binary_executes_here "$1"; then printf 'executes\n'; else printf 'refused\n'; fi
}

assert_eq "$(platform_verdict "$PLATFORM_BIN_DIR/ee-foreign")" "refused" \
    "binary with the executable bit but an unloadable format is refused"
assert_eq "$(platform_verdict "$GUARD_BIN_DIR/ee-current")" "executes" \
    "current binary still executes (platform guard is not over-broad)"
assert_eq "$(platform_verdict "$GUARD_BIN_DIR/ee-stale")" "executes" \
    "a STALE binary executes -- the platform guard must not absorb the version check"
assert_eq "$(platform_verdict "$GUARD_BIN_DIR/does-not-exist")" "refused" \
    "missing binary is refused"

# The refusal has to name the real cause. "could not determine both binary and
# source versions" was the message this case produced before the guard existed,
# and it sends a reader looking for a version bug instead of a foreign binary.
platform_log="$(ee_require_current_binary "$PLATFORM_BIN_DIR/ee-foreign" "platform-test" 2>&1 >/dev/null || true)"
case "$platform_log" in
    *"format foreign to"*"cannot execute on this host"*)
        printf 'ok refusal names the format, not a missing version\n'
        ;;
    *)
        printf 'FAIL wrong-platform refusal did not name the format cause\nactual: %s\n' \
            "$platform_log" >&2
        exit 1
        ;;
esac

# Counterpart: the STALE refusal must still read as a version problem, or the
# two diagnoses have been merged into one unhelpful message.
stale_log="$(ee_require_current_binary "$GUARD_BIN_DIR/ee-stale" "platform-test" 2>&1 >/dev/null || true)"
case "$stale_log" in
    *"refusing STALE binary"*) printf 'ok stale refusal still reads as a version problem\n' ;;
    *)
        printf 'FAIL stale refusal lost its version wording\nactual: %s\n' "$stale_log" >&2
        exit 1
        ;;
esac

# ---------------------------------------------------------------------------
# bd-3vuhv: a preset EE_BINARY whose profile contradicts the requested one must
# ANNOUNCE itself. The silence was the defect -- shared.sh:33 asked for release,
# received a debug build, and could not tell. Measured on an RCH worker,
# `ee init`: release 6.18s mean (n=5) vs debug 62.3s mean (n=2), so a 60s budget
# calibrated for release fires against debug and reports a timeout, not a
# profile.
# ---------------------------------------------------------------------------

# 1. THE PATH MUST STILL BE CLEAN. The warning goes to stderr; if it ever
#    reached stdout every caller's `$(...)` would capture it as part of the path,
#    turning an advisory into a broken harness.
mismatch_path="$(
    EE_BINARY="/repo/.rch-target/debug/ee" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary release 2>/dev/null
)"
assert_eq "$mismatch_path" "/repo/.rch-target/debug/ee" \
    "mismatch still returns EE_BINARY verbatim on clean stdout"

# 2. AND IT MUST ACTUALLY WARN. A silent pass here is the original defect.
mismatch_log="$(
    EE_BINARY="/repo/.rch-target/debug/ee" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary release 2>&1 >/dev/null
)"
case "$mismatch_log" in
    *"PROFILE MISMATCH"*"requested release"*"debug build"*)
        printf 'ok profile mismatch is announced with both profiles named\n'
        ;;
    *)
        printf 'FAIL profile mismatch was not announced\nactual: %s\n' "$mismatch_log" >&2
        exit 1
        ;;
esac

# 3. THE OPPOSITE DIRECTION TOO, so the check is not keyed to one profile.
reverse_log="$(
    EE_BINARY="/repo/target/release/ee" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary debug 2>&1 >/dev/null
)"
case "$reverse_log" in
    *"PROFILE MISMATCH"*"requested debug"*"release build"*)
        printf 'ok reverse mismatch (release binary, debug requested) is announced\n'
        ;;
    *)
        printf 'FAIL reverse mismatch was not announced\nactual: %s\n' "$reverse_log" >&2
        exit 1
        ;;
esac

# 4. NEGATIVE CONTROL -- AGREEMENT MUST BE SILENT. A warning that fires on the
#    correct case is noise, and noise is how a warning gets ignored.
agree_log="$(
    EE_BINARY="/repo/target/release/ee" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary release 2>&1 >/dev/null
)"
assert_silent "$agree_log" "matching profile produces no warning"

# 5. NEGATIVE CONTROL -- AN UNKNOWN PROFILE IS NOT A MISMATCH. A custom path
#    carries no Cargo profile segment; guessing one would warn on every such
#    caller and train readers to ignore the message.
custom_log="$(
    EE_BINARY="/custom/bin/ee" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary release 2>&1 >/dev/null
)"
assert_silent "$custom_log" "path with no profile segment produces no warning"

# 6. NEGATIVE CONTROL -- NO PROFILE REQUESTED, NO PROMISE TO BREAK. `${1:-debug}`
#    cannot tell "asked for debug" from "asked for nothing"; only the first is a
#    claim worth checking, so a bare call must stay quiet.
implicit_log="$(
    EE_BINARY="/repo/target/release/ee" \
        PATH="$FAKE_BIN:$PATH" \
        ee_resolve_binary 2>&1 >/dev/null
)"
assert_silent "$implicit_log" "no explicit profile requested produces no warning"

# 7-10. CANDIDATE BINARY IDENTITY (1azkt.5 bullet 5, "hash"). Four states, four
#    distinct exit codes. The changed arm is the one that matters: before this
#    function, verify.sh hashed the binary once and NOTHING compared it, so a
#    rebuild partway through a run (scripts/verify.sh:1923 runs
#    `cargo build --locked --bin ee`) silently split the run across two
#    binaries. Each arm is driven by a real file on disk, not a stub, so the
#    hashing path itself is exercised.
identity_dir="$(mktemp -d "${TMPDIR:-/tmp}/ee-identity.XXXXXX")"
identity_bin="$identity_dir/ee"
printf 'binary-contents-v1\n' >"$identity_bin"
chmod +x "$identity_bin"

identity_baseline="$(ee_binary_sha256 "$identity_bin")"
assert_eq "${#identity_baseline}" "64" "ee_binary_sha256 returns a sha256"

# 7. UNCHANGED -> 0.
set +e
ee_assert_binary_identity_unchanged "$identity_bin" "$identity_baseline" "selftest" >/dev/null 2>&1
identity_same_rc=$?
set -e
assert_eq "$identity_same_rc" "0" "identical binary reports unchanged"

# 8. CHANGED -> 1, AND THE MESSAGE NAMES BOTH DIGESTS. A code alone would not
#    tell a reader which two binaries the run straddled.
printf 'binary-contents-v2-DIFFERENT\n' >"$identity_bin"
set +e
identity_changed_log="$(
    ee_assert_binary_identity_unchanged "$identity_bin" "$identity_baseline" "selftest" 2>&1 >/dev/null
)"
identity_changed_rc=$?
set -e
assert_eq "$identity_changed_rc" "1" "modified binary reports changed"
case "$identity_changed_log" in
    *"$identity_baseline"*) ;;
    *) printf 'FAIL changed message must quote the baseline digest\n%s\n' "$identity_changed_log" >&2; exit 1 ;;
esac
case "$identity_changed_log" in
    *CANDIDATE\ BINARY\ CHANGED*) ;;
    *) printf 'FAIL changed message must say so in words\n%s\n' "$identity_changed_log" >&2; exit 1 ;;
esac

# 9. An absent file cannot be hashed. Keep both the baseline and the changed
# fixture and address a missing sibling to exercise the same read failure.
set +e
ee_assert_binary_identity_unchanged "$identity_dir/absent" "$identity_baseline" "selftest" >/dev/null 2>&1
identity_gone_rc=$?
set -e
assert_eq "$identity_gone_rc" "2" "unhashable binary is distinct from changed"

# 10. NO BASELINE -> 3, NOT 0. Absent evidence must not read as agreement; this
#     is the arm that stops the whole check passing vacuously when the caller
#     never recorded a digest.
set +e
ee_assert_binary_identity_unchanged "/nonexistent/ee" "" "selftest" >/dev/null 2>&1
identity_nobase_rc=$?
set -e
assert_eq "$identity_nobase_rc" "3" "absent baseline is distinct from unchanged"

# 11-14. TARGET TRIPLE (1azkt.5 bullet 5, "target"). Four states, four codes.
#    The "unknown" arm is the one worth having: a binary built without
#    EE_BUILD_TARGET has no target to conflict with, and reporting that as a
#    mismatch sends a reader hunting a cross-compile that never happened.
set +e
ee_assert_target_triple_matches_host \
    "aarch64-apple-darwin" "aarch64-apple-darwin" "/fake/ee" "selftest" >/dev/null 2>&1
triple_match_rc=$?
set -e
assert_eq "$triple_match_rc" "0" "identical triples match"

set +e
triple_mismatch_log="$(
    ee_assert_target_triple_matches_host \
        "x86_64-unknown-linux-gnu" "aarch64-apple-darwin" "/fake/ee" "selftest" 2>&1 >/dev/null
)"
triple_mismatch_rc=$?
set -e
assert_eq "$triple_mismatch_rc" "1" "differing triples are a mismatch"
case "$triple_mismatch_log" in
    *x86_64-unknown-linux-gnu*aarch64-apple-darwin*|*aarch64-apple-darwin*x86_64-unknown-linux-gnu*) ;;
    *) printf 'FAIL mismatch message must quote BOTH triples\n%s\n' "$triple_mismatch_log" >&2; exit 1 ;;
esac

set +e
ee_assert_target_triple_matches_host \
    "unknown" "aarch64-apple-darwin" "/fake/ee" "selftest" >/dev/null 2>&1
triple_unknown_rc=$?
set -e
assert_eq "$triple_unknown_rc" "2" "unknown target is distinct from a mismatch"

# EMPTY-WORLD ARM: an empty host reference must not read as agreement with an
# empty binary value. Without this, a `rustc` that prints nothing would make the
# whole check pass by comparing "" to "".
set +e
ee_assert_target_triple_matches_host "" "" "/fake/ee" "selftest" >/dev/null 2>&1
triple_empty_rc=$?
set -e
assert_eq "$triple_empty_rc" "3" "two empty values are not a match"

# 15-17. SUPPORTED TARGET OS (1azkt.5 bullet 1, "platform"). Membership, not
#    equality: the manifest declares a SET and the binary names one element.
set +e
ee_assert_target_os_supported "linux" "macos linux" "selftest" >/dev/null 2>&1
os_ok_rc=$?
set -e
assert_eq "$os_ok_rc" "0" "declared OS is supported"

set +e
os_bad_log="$(ee_assert_target_os_supported "windows" "macos linux" "selftest" 2>&1 >/dev/null)"
os_bad_rc=$?
set -e
assert_eq "$os_bad_rc" "1" "undeclared OS is refused"
case "$os_bad_log" in
    *windows*macos\ linux*) ;;
    *) printf 'FAIL message must name the actual OS AND the declared set\n%s\n' "$os_bad_log" >&2; exit 1 ;;
esac

# EMPTY-WORLD ARM: an empty declared set must not accept everything. Without
# this, a manifest whose key was renamed would silently support all platforms.
set +e
ee_assert_target_os_supported "linux" "" "selftest" >/dev/null 2>&1
os_empty_rc=$?
set -e
assert_eq "$os_empty_rc" "3" "empty declared set is not blanket support"

# NEGATIVE CONTROL -- a SUBSTRING of a declared entry is not a member. "linu"
# must not pass because "linux" is declared; a naive `case` glob would accept it.
set +e
ee_assert_target_os_supported "linu" "macos linux" "selftest" >/dev/null 2>&1
os_sub_rc=$?
set -e
assert_eq "$os_sub_rc" "1" "substring of a declared OS is not a member"

# 18-22. BUILD FEATURES (1azkt.5 bullet 5, "features"; bd-sb2pl). This property
#    had ZERO arms until now -- measured 2026-10-18, 36 arms in this file and
#    none touching the feature comparison, while hash, triple and OS had four
#    each. It was also the only one of the four whose comparison was an inline
#    chain in verify.sh, and those two facts are the same fact.
set +e
feat_match_rc=0
ee_assert_feature_set_matches_manifest \
    "fts5 graph json" "fts5 graph json" "/fake/ee" "selftest" >/dev/null 2>&1
feat_match_rc=$?
set -e
assert_eq "$feat_match_rc" "0" "identical feature sets match"

set +e
feat_diff_log="$(
    ee_assert_feature_set_matches_manifest \
        "fts5 json" "fts5 graph json" "/fake/ee" "selftest" 2>&1 >/dev/null
)"
feat_diff_rc=$?
set -e
assert_eq "$feat_diff_rc" "1" "differing feature sets are a mismatch"
# The message must carry BOTH sets. A code alone cannot tell a reader WHICH
# feature is missing, which is the only actionable part of the refusal.
case "$feat_diff_log" in
    *"fts5 graph json"*"fts5 json"*|*"fts5 json"*"fts5 graph json"*) ;;
    *) printf 'FAIL feature mismatch must quote BOTH sets\n%s\n' "$feat_diff_log" >&2; exit 1 ;;
esac

# THE bd-sb2pl ARM. `default = []` in Cargo.toml MATCHES verify.sh's regex, so
# the helper exits 0 having printed nothing and the old guard -- which tested
# exit status only -- accepted it. Against a binary with no features enabled,
# "" == "" compared equal and the check certified a binary it never examined.
# This is the arm that makes an absent expectation a refusal instead of a pass.
set +e
ee_assert_feature_set_matches_manifest "" "" "/fake/ee" "selftest" >/dev/null 2>&1
feat_empty_rc=$?
set -e
assert_eq "$feat_empty_rc" "3" "empty expectation is not a match with an empty binary"

# AND IT MUST NOT BE A BLANKET EMPTINESS RULE. An empty ACTUAL is a legitimate
# reading -- a --no-default-features build genuinely enables nothing -- so
# against a real expectation it is a MISMATCH (1), not an unreadable world (3).
# Collapsing these two would turn the most interesting failure the check can
# catch into "not checked", which is how a guard stops guarding.
set +e
feat_none_log="$(
    ee_assert_feature_set_matches_manifest \
        "" "fts5 graph" "/fake/ee" "selftest" 2>&1 >/dev/null
)"
feat_none_rc=$?
set -e
assert_eq "$feat_none_rc" "1" "featureless binary vs a real expectation is a mismatch"
# ...and it must be READABLE: an empty side printed as nothing gives
# "actual (/fake/ee): " with a blank where the answer goes.
case "$feat_none_log" in
    *'<none>'*) ;;
    *) printf 'FAIL empty actual must render as <none>\n%s\n' "$feat_none_log" >&2; exit 1 ;;
esac

# NEGATIVE CONTROL -- a SUBSET is not a match. The sibling OS check matches by
# token and needed an arm proving "linu" is not "linux"; the equality here must
# likewise refuse a binary carrying only some of the declared features.
set +e
ee_assert_feature_set_matches_manifest \
    "fts5" "fts5 graph" "/fake/ee" "selftest" >/dev/null 2>&1
feat_subset_rc=$?
set -e
assert_eq "$feat_subset_rc" "1" "a subset of the declared features is not a match"

# 23-24. ee_resolve_fixture_binary PROVENANCE. This function had NO arms at
#    all, and it is the one every fixture harness calls. Measured 2026-10-18:
#    on a host whose built binaries are the wrong platform it falls back to
#    PATH `ee` and printed
#        <label>: ee_binary=ee origin=path_fallback
#    while that binary was FOUR minor versions stale. The origin said where
#    the binary came from and nothing said what it was, so a harness ran
#    against superseded code with no signal in its own log.
fixture_dir="$(mktemp -d "${TMPDIR:-/tmp}/ee-fixture-resolve.XXXXXX")"
fixture_bin="$fixture_dir/ee"
cat >"$fixture_bin" <<'SH'
#!/bin/sh
set -eu
[ -z "${EE_DATABASE_PATH+x}" ] && [ -z "${EE_INDEX_DIR+x}" ] || exit 1
for dir in "$HOME" "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" "$XDG_STATE_HOME"; do
    case "$dir" in
        "$EE_E2E_TMPDIR"/ee-version.*/*) [ -d "$dir" ] || exit 1 ;;
        *) exit 1 ;;
    esac
done
echo "ee 9.9.9"
SH
chmod +x "$fixture_bin"

export EE_E2E_TMPDIR="$fixture_dir"
fixture_prov="$(
    export EE_DATABASE_PATH=parent EE_INDEX_DIR=parent
    EE_DATABASE_PATH=inner EE_INDEX_DIR=inner ee_resolve_fixture_binary selftest "$fixture_bin" 2>&1 >/dev/null
)"
case "$fixture_prov" in
    *"version=9.9.9"*) printf 'ok %s\n' "provenance line names the resolved VERSION" ;;
    *) printf 'FAIL provenance must carry version=\n%s\n' "$fixture_prov" >&2; exit 1 ;;
esac

# THE STDOUT ARM IS LOAD-BEARING. Every caller does
# `bin="$(ee_resolve_fixture_binary ...)"`, so one stray byte on stdout -- a
# provenance field printed to the wrong stream -- becomes part of the path
# and breaks the harness rather than the message.
fixture_out="$(ee_resolve_fixture_binary selftest "$fixture_bin" 2>/dev/null)"
assert_eq "$fixture_out" "$fixture_bin" "resolver returns ONLY the path on stdout"
(
    export EE_DATABASE_PATH=parent EE_INDEX_DIR=parent
    if ee_require_current_binary "$fixture_bin" selftest 2>"$fixture_dir/probe.log"; then
        printf 'FAIL stale probe accepted\n' >&2
        exit 1
    fi
    grep -Fq 'binary_version=9.9.9' "$fixture_dir/probe.log"
    assert_eq "$EE_DATABASE_PATH" parent "provenance probe leaves caller storage intact"
)

# 25-27. bd-r6t36: PATH fallback currency enforcement.
#    When no built binary can execute here and no caller override is set,
#    origin=path_fallback must refuse a stale PATH `ee` by default (returning a
#    non-executable sentinel path so callers skip with exit 3 instead of
#    certifying a stale binary), accept a current PATH `ee`, and honor
#    EE_ALLOW_STALE_PATH_FALLBACK=1 when explicitly requested.
empty_target_dir="$(mktemp -d "${TMPDIR:-/tmp}/ee-empty-target.XXXXXX")"
stale_path_dir="$(mktemp -d "${TMPDIR:-/tmp}/ee-stale-path.XXXXXX")"
printf '#!/bin/sh\necho "ee 0.14.2"\n' >"$stale_path_dir/ee"
chmod +x "$stale_path_dir/ee"

stale_fallback_prov="$(
    CARGO_TARGET_DIR="$empty_target_dir" EE_BINARY="" EE_DOCTOR_FIXTURE_BINARY="" \
        PATH="$stale_path_dir:$PATH" \
        ee_resolve_fixture_binary selftest 2>&1 >/dev/null
)"
case "$stale_fallback_prov" in
    *"origin=path_fallback"*currency=stale*REFUSING\ non-current\ PATH\ fallback*)
        printf 'ok %s\n' "stale PATH fallback logs currency=stale and refusal" ;;
    *)
        printf 'FAIL stale PATH fallback must log currency=stale and refusal\n%s\n' "$stale_fallback_prov" >&2
        exit 1 ;;
esac

stale_fallback_out="$(
    CARGO_TARGET_DIR="$empty_target_dir" EE_BINARY="" EE_DOCTOR_FIXTURE_BINARY="" \
        PATH="$stale_path_dir:$PATH" \
        ee_resolve_fixture_binary selftest 2>/dev/null
)"
if command -v "$stale_fallback_out" >/dev/null 2>&1; then
    printf 'FAIL stale PATH fallback must not resolve to an executable binary (%s)\n' "$stale_fallback_out" >&2
    exit 1
fi
printf 'ok %s\n' "stale PATH fallback returns non-executable sentinel path"

allow_stale_out="$(
    CARGO_TARGET_DIR="$empty_target_dir" EE_BINARY="" EE_DOCTOR_FIXTURE_BINARY="" \
        EE_ALLOW_STALE_PATH_FALLBACK=1 PATH="$stale_path_dir:$PATH" \
        ee_resolve_fixture_binary selftest 2>/dev/null
)"
assert_eq "$allow_stale_out" "ee" "EE_ALLOW_STALE_PATH_FALLBACK=1 permits explicit stale fallback"

current_path_dir="$(mktemp -d "${TMPDIR:-/tmp}/ee-current-path.XXXXXX")"
current_src_ver="$(ee_source_version)"
printf '#!/bin/sh\necho "ee %s"\n' "$current_src_ver" >"$current_path_dir/ee"
chmod +x "$current_path_dir/ee"
current_fallback_out="$(
    CARGO_TARGET_DIR="$empty_target_dir" EE_BINARY="" EE_DOCTOR_FIXTURE_BINARY="" \
        PATH="$current_path_dir:$PATH" \
        ee_resolve_fixture_binary selftest 2>/dev/null
)"
assert_eq "$current_fallback_out" "ee" "current PATH fallback resolves cleanly when version matches Cargo.toml"
