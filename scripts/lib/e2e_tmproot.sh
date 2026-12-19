#!/usr/bin/env bash
# bd-mfqa2 — THE resolver for the e2e temp root. One implementation.
#
# WHY IT IS ITS OWN FILE. Sixteen e2e scripts each re-implemented this default,
# and the reason the twelve standalone ones could not simply use the shared
# version is that it lived inside scripts/lib/e2e_harness.sh — sourcing which
# also brings logging, assertion counters, EE_BIN resolution and traps that a
# standalone script never asked for. So the choice looked like "duplicate the
# logic" or "adopt a whole harness", and twelve scripts picked duplication.
#
# This file is the third option and it is deliberately TINY: no state, no traps,
# no output on source. e2e_harness.sh sources it too, so there is exactly
# one implementation with two entry points rather than a rival helper beside the
# one it was written to replace.
#
# THE RULE IT ENCODES. /private/tmp is a macOS convention. It also EXISTS on the
# Linux fleet — root-owned and unwritable — so `[ -d /private/tmp ]` is true
# precisely where the path cannot be used, and scripts that gated on existence
# died at their first mktemp having executed ZERO assertions (bd-13y74). The
# ExFAT-avoidance reason for preferring /private/tmp on macOS is real
# (bd-2vq2z); it is a PLATFORM preference, not a universal default.
#
# NON-EMPTY IS LOAD-BEARING. An empty root is what let a cleanup guard's
# `"${EE_E2E_TMPDIR%/}"/*` collapse to the pattern `/*`, which matches every
# absolute path (fixed at 081e766fc). Callers may interpolate this value into
# patterns. Callers must stop on failure before using any derived path.

# Define the helpers on every source. With set -a, a child can inherit a
# "sourced" variable without inheriting the functions that isolate its store.

# e2e_temp_root — print the temp root this host should use.
#   1. an explicit EE_E2E_TMPDIR always wins (caller's choice is never overridden)
#   2. macOS prefers /private/tmp when it exists
#   3. everything else takes TMPDIR, then /tmp
# On success prints an absolute, non-root path with no trailing slash.
e2e_temp_root() {
    local root="${EE_E2E_TMPDIR:-}"
    if [ -z "$root" ]; then
        if [[ "$(uname -s 2>/dev/null || printf 'unknown')" == Darwin && -d /private/tmp ]]; then
            root="/private/tmp"
        else
            root="${TMPDIR:-/tmp}"
        fi
    fi
    ee_storage_root "$root"
}

# Clear the roots before exporting them again. Otherwise Bash can restore
# a parent's value on return from HOME=... ee_isolate_data_dirs.
# Tests that select a pack profile, remote embeddings or downloads opt in
# after setup. An inherited EE_PROFILE can even make a default pack fail.
# Reset renderer_requested_by_env and token limits too. A parent shell can
# otherwise turn a human-output assertion into JSON or truncate a successful
# response before the test sees it. Tests can opt in after isolation.
# Keep explicit local model directories and fixtures available.
ee_clear_storage_overrides() {
    local key
    # Git hooks pass repository-local overrides to children. Even git -C
    # inside a fresh fixture can stage into the caller's index. Clear the
    # local paths and config inputs here without requiring Git for setup.
    # ee forwards CASS_DATA_DIR as --data-dir. Reset inherited archives,
    # binary trust and connector roots before a test selects its own fixture.
    # Demo evidence bypasses XDG when its root is set. Select any intentional
    # shard routing, science backend or fake Tailscale paths after isolation.
    for key in HOME USERPROFILE XDG_DATA_HOME XDG_CONFIG_HOME XDG_CACHE_HOME XDG_STATE_HOME \
        CASS_DATA_DIR CASS_DB_PATH EE_CASS_BINARY CODEX_HOME CLAUDE_CONFIG_DIR \
        GIT_DIR GIT_COMMON_DIR GIT_WORK_TREE GIT_IMPLICIT_WORK_TREE GIT_PREFIX GIT_INDEX_FILE \
        GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_GRAFT_FILE GIT_SHALLOW_FILE \
        GIT_CONFIG GIT_CONFIG_GLOBAL GIT_CONFIG_SYSTEM GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT GIT_TEMPLATE_DIR \
        XDG_RUNTIME_DIR EE_EMBED_MODEL_PATH EE_EMBED_BACKEND EE_EMBED_DOWNLOAD \
        EE_EMBED_REMOTE_API_KEY EE_EMBED_REMOTE_URL \
        EE_EMBED_REMOTE_MODEL EE_EMBED_REMOTE_DIMENSION \
        EE_WORKSPACE EE_DATABASE_PATH EE_INDEX_DIR EE_WORKSPACE_REGISTRY EE_SHARDS_DIR EE_PROFILE \
        EE_JSON EE_AGENT_MODE EE_HOOK_MODE EE_OUTPUT_FORMAT EE_FORMAT TOON_DEFAULT_FORMAT \
        EE_DISABLE_TOON EE_MAX_OUTPUT_TOKENS EE_MAX_TOKENS \
        EE_DEMO_EVIDENCE_ROOT EE_SHARD_FANOUT_ENABLED EE_SCIENCE_BACKEND_PATH \
        EE_MESH_ENABLED EE_MESH_MODE EE_TAILSCALE_BINARY_OVERRIDE EE_TAILSCALE_PROBE_SOCKET_OVERRIDE \
        EE_ALLOW_TRACKED_STORE EE_REFLECTION_HMAC_KEY_PATH EE_REFLECTION_HMAC_KEY_ID \
        EE_FLIGHT_RECORDER_DIR EE_AMBIENT_CONTEXT_STATE_DIR \
        EE_L2_PACK_CACHE_DIR EE_L2_PACK_CACHE_BYTES EE_L2_PACK_CACHE_DISABLE; do
        # On Bash 3.2, unsetting a command-prefix assignment to a function
        # can expose a second, inherited value with the same name.
        unset "$key" || exit 3
        # In zsh HOME stays a special parameter even when unset, so
        # typeset -p HOME can succeed without a value to clear.
        if [[ "$key" == HOME && -z "${HOME+set}" ]]; then
            continue
        fi
        if typeset -p "$key" >/dev/null 2>&1; then
            unset "$key" || exit 3
            if typeset -p "$key" >/dev/null 2>&1; then
                printf 'Cannot isolate storage override %s\n' "$key" >&2
                exit 3
            fi
        fi
    done
}

# Validate before mktemp or mkdir. Printing a path for command substitution
# would silently drop trailing newlines and could select another directory.
ee_storage_root() {
    local root="${1:-}"
    if [[ -z "$root" || "$root" == *$'\n'* ]]; then
        printf 'Cannot use an empty or multiline ee test storage path.\n' >&2
        return 3
    fi
    # HOME and the XDG paths must keep naming this workspace after a child
    # changes directory. Refuse a stale or manually overridden PWD.
    if [[ "$root" != /* ]]; then
        if [[ "${PWD:-}" != /* || "$PWD" == *$'\n'* || ! "$PWD" -ef . ]]; then
            printf 'Cannot resolve relative ee test storage from this directory.\n' >&2
            return 3
        fi
        root="${PWD%/}/$root"
    fi
    # Match the CLI's spelling of the DB path even with interior // and /./.
    # Never collapse .. across a possible link, or follow it with realpath.
    local rest="${root#/}/" part
    root=""
    while [[ -n "$rest" ]]; do
        part="${rest%%/*}"
        rest="${rest#*/}"
        case "$part" in
            ""|.) continue ;;
            ..)
                printf 'Cannot isolate ee test storage through a parent component.\n' >&2
                return 3
                ;;
            *) root="$root/$part" ;;
        esac
    done
    if [[ -z "$root" ]]; then
        printf 'Cannot use the filesystem root for ee test storage.\n' >&2
        return 3
    fi
    # The CLI refuses even a missing config file below a symlink. Expand
    # only verified macOS system aliases, never a link in the test layout.
    if [[ "$root/" == /tmp/* && -L /tmp && /tmp -ef /private/tmp ]] \
        || [[ "$root/" == /var/* && -L /var && /var -ef /private/var ]]; then
        root="/private$root"
    fi
    # The leaf may not exist yet. Check each prefix before mkdir -p can
    # follow a link above it, including links before a /./ or repeated slash.
    local dir="$root"
    while [[ -n "$dir" ]]; do
        if [ -L "$dir" ]; then
            printf 'Cannot isolate ee storage through a symbolic link: %s\n' "$dir" >&2
            return 3
        fi
        dir="${dir%/*}"
    done
    printf '%s' "$root"
}

# ee_isolate_data_dirs <root_dir> [--hidden] — Redirect home, XDG storage and
# runtime paths. Turn off downloads and remove inherited model fault injection.
ee_isolate_data_dirs() {
    local root dir
    root="$(ee_storage_root "${1:-}")" || exit 3
    local home_dir="$root/home" xdg_dir="$root/xdg"
    if [ "${2:-}" = --hidden ]; then
        home_dir="$root/.home"
        xdg_dir="$root/.xdg"
    fi
    # A reused workspace may already contain directory links. Check the
    # entire layout before mkdir can follow one and create files elsewhere.
    for dir in "$home_dir" "$xdg_dir" "$xdg_dir/data" "$xdg_dir/config" \
        "$xdg_dir/cache" "$xdg_dir/state" "$xdg_dir/data/ee" "$xdg_dir/config/ee" \
        "$xdg_dir/cache/ee" "$xdg_dir/cache/ee/pack-l2" "$xdg_dir/state/ee" \
        "$xdg_dir/run" "$xdg_dir/run/ee"; do
        if [ -L "$dir" ]; then
            printf 'Cannot isolate ee storage through a symbolic link: %s\n' "$dir" >&2
            exit 3
        fi
    done
    mkdir -p "$home_dir" "$xdg_dir/data" "$xdg_dir/config" "$xdg_dir/cache" "$xdg_dir/state" || exit 3
    (umask 077 && mkdir -p "$xdg_dir/run") || exit 3
    ee_clear_storage_overrides
    if [ -z "${EE_EMBED_MODEL_DIR:-}" ] && [ -n "${EE_EMBED_MODEL_FIXTURE_DIR:-}" ]; then
        export EE_EMBED_MODEL_DIR="$EE_EMBED_MODEL_FIXTURE_DIR" || exit 3
    fi
    # Callers may disable errexit or invoke setup in an if condition.
    # A read-only inherited root must stop the test before the first ee.
    export HOME="$home_dir" || exit 3
    export USERPROFILE="$home_dir" || exit 3
    export XDG_DATA_HOME="$xdg_dir/data" || exit 3
    export XDG_CONFIG_HOME="$xdg_dir/config" || exit 3
    export XDG_CACHE_HOME="$xdg_dir/cache" || exit 3
    # The pack cache defaults to shared /dev/shm or the caller's temp
    # directory, independent of HOME and XDG_CACHE_HOME.
    export EE_L2_PACK_CACHE_DIR="$xdg_dir/cache/ee/pack-l2" || exit 3
    export XDG_STATE_HOME="$xdg_dir/state" || exit 3
    export XDG_RUNTIME_DIR="$xdg_dir/run" || exit 3
    export EE_EMBED_DOWNLOAD=off || exit 3
}
