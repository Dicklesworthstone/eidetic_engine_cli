#!/usr/bin/env bash
# Exercise the shipped install.sh functions, not a second implementation.
# Network calls are stubbed; signature verification uses real minisign.
# Usage: bash tests/test_install_sh_resilience.sh
# Requires: bash, curl, python3, minisign, tar, and xz.
set -uo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
INSTALL_SH="$REPO_ROOT/install.sh"
HARNESS_TMP="$(mktemp -d "${TMPDIR:-/tmp}/ee-install-tests.XXXXXXXX")" || exit 1
PASS_COUNT=0
FAIL_COUNT=0
CASE_NUMBER=0
LAST_LOG=""

assert_result() {
  local description="$1" status="$2"
  if [ "$status" -eq 0 ]; then
    printf 'PASS: %s\n' "$description"
    PASS_COUNT=$((PASS_COUNT + 1))
  else
    printf 'FAIL: %s (evidence: %s)\n' "$description" "$LAST_LOG"
    FAIL_COUNT=$((FAIL_COUNT + 1))
  fi
}

expect_result() {
  local expected="$1" description="$2" status result=1
  shift 2
  CASE_NUMBER=$((CASE_NUMBER + 1))
  LAST_LOG="$HARNESS_TMP/case-$CASE_NUMBER.log"
  "$@" > "$LAST_LOG" 2>&1
  status=$?
  if [ "$expected" = success ] && [ "$status" -eq 0 ]; then result=0; fi
  if [ "$expected" = failure ] && [ "$status" -ne 0 ]; then result=0; fi
  assert_result "$description" "$result"
}

load_real_install_sh_functions() {
  local main_flow_line
  main_flow_line="$(awk '/^# Main flow$/ { print NR; exit }' "$INSTALL_SH")"
  if [ -z "$main_flow_line" ]; then
    echo "FAIL: install.sh main-flow boundary is missing" >&2
    exit 1
  fi
  # Source real definitions and default argument validation, without running
  # top-level installation. This function is always called without arguments.
  # Bash 3.2 can silently read zero bytes when sourcing a pipe.
  local definitions="$HARNESS_TMP/installer-functions.sh"
  if [ ! -f "$definitions" ]; then
    head -n "$((main_flow_line - 1))" "$INSTALL_SH" > "$definitions" || exit 1
  fi
  # shellcheck disable=SC1090
  source "$definitions" || exit 1
  set +e
}

load_real_install_sh_functions

echo "=== Release payload selection ==="
test_payload() (
  local layout="$1" sub
  TMP="$HARNESS_TMP/archive $layout"
  sub="$TMP/extract/"$'wrapped\nrelease'
  mkdir -p "$sub" || exit 1
  case "$layout" in
    missing) ;;
    empty) : > "$sub/ee" || exit 1 ;;
    symlink) ln -s "$INSTALL_SH" "$sub/ee" || exit 1 ;;
    *) printf 'payload\n' > "$sub/ee" || exit 1 ;;
  esac
  case "$layout" in
    executable|empty|mixed|duplicate) chmod 700 "$sub/ee" || exit 1 ;;
  esac
  case "$layout" in
    mixed|duplicate|two_plain) printf 'other\n' > "$TMP/extract/ee" || exit 1 ;;
    hardlink) ln "$sub/ee" "$TMP/extract/other" || exit 1 ;;
    partial) find() {
      if [[ "$1" == "$TMP/extract" ]]; then printf '%s\0' "$sub/ee"; return 1; fi
      command find "$@"
    } ;;
  esac
  if [[ "$layout" == duplicate ]]; then chmod 700 "$TMP/extract/ee" || exit 1; fi
  if select_extracted_binary; then
    [[ "$layout" == executable || "$layout" == repair ]] || exit 1
    [[ "$BIN" == "$sub/ee" && -x "$BIN" && "$(cat "$BIN")" == payload ]]
  else
    if [[ "$layout" == hardlink && -x "$TMP/extract/other" ]]; then exit 1; fi
    [[ "$layout" != executable && "$layout" != repair && -z "$BIN" ]]
  fi
)
for layout in executable repair empty missing duplicate mixed two_plain symlink hardlink partial; do
  expect_result success "release payload selection: $layout" test_payload "$layout"
done

test_digest_path() (
  local artifact="$HARNESS_TMP/"$'nested\narchive\\name'
  printf 'abc' > "$artifact" || exit 1
  [[ "$(file_sha256 "$artifact")" == ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad ]]
)
expect_result success "archive digest independent of filename escaping" test_digest_path

test_archive_members() (
  local layout="$1"
  TMP="$HARNESS_TMP/member $layout"
  TAR="test.tar.xz"
  mkdir -p "$TMP/a" "$TMP/b" || exit 1
  printf 'first' > "$TMP/a/ee" || exit 1
  printf 'second' > "$TMP/b/ee" || exit 1
  set -- -C "$TMP/a" ee
  if [[ "$layout" == repeated ]]; then set -- "$@" -C "$TMP/b" ee; fi
  COPYFILE_DISABLE=1 tar -cf - "$@" | xz -c >"$TMP/$TAR" || exit 1
  if extract_release_archive; then
    [[ "$layout" == single && -x "$BIN" && "$(cat "$BIN")" == first ]]
  else
    [[ "$layout" == repeated && ! -e "$TMP/extract/ee" ]]
  fi
)
expect_result success "a single archive member reaches installation" test_archive_members single
expect_result success "a repeated archive path fails before extraction" test_archive_members repeated

test_destination() (
  local root="$HARNESS_TMP/destination $1" status=0
  mkdir -p "$root/home" "$root/bin" || exit 1
  case "$1" in
    directory) mkdir "$root/bin/ee" || exit 1 ;;
    dangling) ln -s "$root/missing" "$root/bin/ee" || exit 1 ;;
    linked)
      printf '#!/bin/sh\necho invoked >> "$HOME/log"\necho "ee 0.20.1"\n' > "$root/other" || exit 1
      chmod 700 "$root/other" && ln -s "$root/other" "$root/bin/ee" || exit 1 ;;
  esac
  env -i PATH="$PATH" HOME="$root/home" TMPDIR="$root" EE_INSTALLER_AGENT_VERSIONS=0 \
    "$BASH" "$INSTALL_SH" --version v0.20.1 --dest "$root/bin" --offline --no-gum --no-configure \
    > "$root/log" 2>&1 || status=$?
  cat "$root/log"
  [[ "$status" == 1 && ! -e "$root/home/log" && ! -e "$root/bin/ee/ee" ]] &&
    grep -qF "Expected a regular file or an unused path at $root/bin/ee" "$root/log"
)
for layout in directory dangling linked; do
  expect_result success "reject $layout destination before executing it" test_destination "$layout"
done

echo "=== Semantic smoke isolation ==="
test_smoke_isolation() (
  local parent="$HARNESS_TMP/physical $1"
  mkdir -p "$parent/scratch" || exit 1
  parent=$(CDPATH='' cd -P -- "$parent" && pwd -P) || exit 1
  ln -s "$parent" "$HARNESS_TMP/alias $1" || exit 1
  TMP="$HARNESS_TMP/alias $1/scratch"
  local observer="$parent/scratch/observe"
  if [[ "$1" == warn ]]; then
    # Reuse allocates its own scratch below the same aliased parent.
    export TMPDIR="$HARNESS_TMP/alias $1"
    TMP=""
  fi
  export HOME="$parent/parent" XDG_DATA_HOME="$parent/parent/data"
  export EE_DATABASE_PATH="$HOME/parent.db" EE_INDEX_DIR="$HOME/index" EE_MAX_OUTPUT_TOKENS=3
  export EE_EMBED_MODEL_DIR="$parent/explicit cache" EE_EMBED_DOWNLOAD=off
  export EE_INSTALL_SEMANTIC_SMOKE="$1"
  ee_curl() { return 0; }
  # Observe the installer child, then deliberately fail the fetch. No model
  # download or synthetic retrieval success is needed to check the boundary.
  cat > "$observer" <<'CHILD'
#!/usr/bin/env bash
set -eu
base=${0%/*}
base=${base%/*}
for root in "$HOME" "$USERPROFILE" "$XDG_DATA_HOME" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" \
            "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR" "$TMPDIR"; do
  [[ "$root" == "$base/"* && "$root" != "$base/parent"* && -d "$root" ]] || exit 1
done
[[ -z "${EE_DATABASE_PATH+set}${EE_INDEX_DIR+set}${EE_MAX_OUTPUT_TOKENS+set}" ]] || exit 1
[[ "$EE_EMBED_DOWNLOAD" == off ]] || exit 1
if [[ "$1" == init && "$EE_EMBED_MODEL_DIR" == "$base/explicit cache" ]]; then
  printf 'init\n' >> "$base/observations"
  echo '{"schema":"ee.response.v2","success":true,"data":{"command":"init","status":"created","dryRun":false,"actionErrors":[]}}'
elif [[ "$3" == model && "$4" == fetch && -z "${EE_EMBED_MODEL_DIR+set}" ]]; then
  printf 'fetch\n' >> "$base/observations"
  exit 1
else
  exit 1
fi
CHILD
  chmod +x "$observer" || exit 1
  result=0
  OFFLINE=0 run_semantic_first_use_smoke "$observer" || result=$?
  [[ "$result" == "$2" && "$(cat "$parent/observations")" == $'init\nfetch' &&
     "$EE_DATABASE_PATH" == "$parent/parent/parent.db" && ! -e "$parent/parent" ]]
)
expect_result success "required smoke isolates child storage and propagates a fetch failure" test_smoke_isolation require 1
expect_result success "optional smoke isolates child storage and warns on fetch failure" test_smoke_isolation warn 0

test_diagnostic_only_fetch() (
  TMP="$HARNESS_TMP/diagnostic-only"
  mkdir -p "$TMP" || exit 1
  ee_curl() { return 0; }
  semantic_smoke_ee() {
    case "$2" in
      init) echo '{"schema":"ee.response.v2","success":true,"data":{"command":"init","status":"created","dryRun":false,"actionErrors":[]}}' ;;
      --workspace)
        echo '{"success":false}'
        echo '{"success":true,"schema":"ee.model_fetch.v2","modelId":"rerank-default-v1","modelPurpose":"reranker","registryEntry":{"status":"available"}}' >&2 ;;
      *) return 1 ;;
    esac
  }
  local status=0
  OFFLINE=0 EE_INSTALL_SEMANTIC_SMOKE=require run_semantic_first_use_smoke ee > "$TMP/log" 2>&1 || status=$?
  cat "$TMP/log"
  [[ "$status" == 1 ]] && grep -qF 'model fetch did not return an available reranker' "$TMP/log"
)
expect_result success "a diagnostic cannot supply the missing model fetch result" test_diagnostic_only_fetch

test_model_status() {
  local schema="$1" selected="$2"
  printf '{"schema":"ee.response.v2","success":true,"data":{"schema":"%s","modelLifecycle":{"semanticReadiness":{"state":"available","mode":"semantic","selectedModelId":%s}}}}\n' \
    "$schema" "$selected" | semantic_smoke_check model
}
expect_result success "semantic status identifies a model" test_model_status ee.model.status.v2 '"mdl_fixture"'
expect_result failure "another command cannot supply model status" test_model_status ee.model.list.v1 '"mdl_fixture"'
expect_result failure "semantic status without a model" test_model_status ee.model.status.v2 null
expect_result failure "semantic status with a blank model" test_model_status ee.model.status.v2 '" "'

test_smoke_receipts() (
  local fault="$1" root="$HARNESS_TMP/receipts $1"
  mkdir -p "$root" || exit 1
  # Exercise the shipped JSON reader on isolated response documents. A
  # fixture proves rejection behavior only, never actual model availability.
  python3 -IBS - "$root" "$fault" <<'PY' || exit 1
import json
import sys
from pathlib import Path

root, fault = Path(sys.argv[1]), sys.argv[2]
hits = []
for n in range(5):
    memory = "mem_%026d" % n
    content = "seed %d" % n
    write = dict(command="remember", memoryId=memory, content=content, level="semantic", kind="fact",
                 persisted=True, dry_run=False, indexStatus="indexed")
    (root / str(n)).write_text(json.dumps(dict(schema="ee.response.v2", success=True, data=write)))
    hits.append(dict(memoryId=memory, docId=memory, content=content, source="reranked",
                     scoreKind="reranked", score=1 - n / 10, rerankScore=1 - n / 10))
posture = dict(schema="ee.rerank_posture.v1", mode="reranked", configured="auto", available=True,
               scoreKind="reranked", topK=5, rerankScoreCount=5, degradedCode=None)
data = dict(command="search", query="query", status="success", embed_backend="neural_local", errors=[],
            resultCount=5, results=hits, rerank=posture, degraded=[],
            metrics=dict(returnedCount=5, fieldCoverage=dict(rerankScoreCount=5)))
response = dict(schema="ee.response.v2", success=True, data=data, degraded=[])
if fault == "duplicate":
    hits[-1] = hits[0]
elif fault == "foreign":
    hits[0]["memoryId"] = hits[0]["docId"] = "mem_" + "1" * 26
elif fault == "content":
    hits[0]["content"] = hits[1]["content"]
elif fault == "misplaced":
    data["rerankScore"] = hits[0].pop("rerankScore")
elif fault == "boolean":
    hits[0]["rerankScore"] = True
elif fault == "zero":
    hits[0]["score"] = hits[0]["rerankScore"] = 0
elif fault == "source":
    hits[0]["source"] = "lexical"
elif fault == "score":
    hits[0]["score"] = 0.5
elif fault == "error":
    response["error"] = dict(code="bad_config")
elif fault == "nested":
    response["success"], data["success"] = False, True
elif fault == "fallback":
    data["embed_backend"] = "hash"
elif fault == "count":
    data["metrics"]["fieldCoverage"]["rerankScoreCount"] = 4
elif fault == "float_count":
    data["resultCount"] = 5.0
elif fault == "degraded":
    data["degraded"] = [dict(code="rerank_model_unavailable")]
elif fault == "envelope":
    response["degraded"] = [dict(code="rerank_model_unavailable")]
elif fault == "nonfinite":
    data["elapsedMs"] = float("nan")
text = json.dumps(response)
if fault == "repeated":
    text = '{"success": false, ' + text[1:]
(root / "search").write_text(text + (" extra" if fault == "trailing" else ""))
PY
  local n
  for n in 0 1 2 3 4; do
    semantic_smoke_check remember semantic fact "seed $n" < "$root/$n" >> "$root/seeds" || exit 1
  done
  if semantic_smoke_check search query "$root/seeds" < "$root/search"; then
    [[ "$fault" == valid ]]
  else
    [[ "$fault" != valid ]]
  fi
)
for fault in valid duplicate foreign content misplaced boolean zero nested fallback count float_count degraded trailing \
             source score error envelope nonfinite repeated; do
  expect_result success "reranked results match five writes ($fault)" test_smoke_receipts "$fault"
done

test_matching_smoke() (
  local mode="$1" expected="$2" root="$HARNESS_TMP/matching $1" status=0
  mkdir -p "$root/bin" "$root/home" || exit 1
  cat > "$root/bin/ee" <<'CHILD'
#!/usr/bin/env bash
case "$1" in
  --version) echo "ee 0.20.1" ;;
  completion) echo "# completion" ;;
  *) exit 1 ;;
esac
CHILD
  chmod +x "$root/bin/ee" || exit 1
  # A user can verify an admin-installed copy without replacing it.
  chmod a-w "$root/bin" || exit 1
  env -i PATH="$root/bin:$PATH" HOME="$root/home" TMPDIR="$root" \
    EE_INSTALLER_AGENT_VERSIONS=0 EE_INSTALL_SEMANTIC_SMOKE="$mode" \
    "$BASH" "$INSTALL_SH" --version v0.20.1 --dest "$root/bin" --offline --no-gum --no-configure \
    > "$root/log" 2>&1 || status=$?
  chmod u+w "$root/bin" || exit 1
  cat "$root/log"
  [[ "$status" == "$expected" ]] || exit 1
  grep -qF "is already installed at $root/bin/ee" "$root/log" || exit 1
  if [[ "$mode" == 0 ]]; then
    ! grep -qF 'Semantic first-use smoke' "$root/log"
  else
    grep -qF 'Semantic first-use smoke requires network access' "$root/log"
  fi
)
expect_result success "matching version honors a required offline smoke" test_matching_smoke require 1
expect_result success "matching version warns when the optional smoke is offline" test_matching_smoke warn 0
expect_result success "matching version skips unrequested smoke" test_matching_smoke 0 0

test_startup_repair() (
  local scenario="$1" root="$HARNESS_TMP/startup $1"
  local dir="local bin" rc="$root/home/.bashrc"
  case "$scenario" in
    literal) dir="literal \$HOME \"quoted\" \\folder '!" ;;
    colon) dir="two:entries" ;;
    newline) dir=$'two\nlines' ;;
  esac
  mkdir -p "$root/home" "$root/$dir" || exit 1
  cat > "$root/$dir/ee" <<'CHILD'
#!/bin/sh
[ "$1" = --version ] || exit 2
echo 'ee 0.20.1'
CHILD
  chmod +x "$root/$dir/ee" || exit 1
  case "$scenario" in
    mention) printf '# example %s\n' "$root/$dir" > "$rc" ;;
    prefix) printf "export PATH=\"%s-old:\$PATH\"\n" "$root/$dir" > "$rc" ;;
    partial) printf 'export EE_TEST_RC=kept' > "$rc" ;;
    symlink|hardlink)
      printf '# shared\n' > "$root/shared" || exit 1
      if [[ "$scenario" == symlink ]]; then
        ln -s "$root/shared" "$rc" || exit 1
      else
        ln "$root/shared" "$rc" || exit 1
      fi ;;
  esac
  cd "$root" || exit 1
  local pass
  for pass in 1 2; do
    env -i PATH="$PATH" HOME="$root/home" TMPDIR="$root" SHELL="$BASH" \
      EE_INSTALLER_AGENT_VERSIONS=0 "$BASH" "$INSTALL_SH" --version v0.20.1 \
      --dest "$dir" --easy-mode --offline --no-gum --no-configure > "$root/log-$pass" 2>&1 || exit 1
    grep -qF "is already installed at $root/$dir/ee" "$root/log-$pass" || exit 1
  done
  case "$scenario" in
    symlink|hardlink) [[ "$(cat "$root/shared")" == '# shared' && "$rc" -ef "$root/shared" ]]; exit $? ;;
    colon|newline) [[ ! -e "$rc" ]]; exit $? ;;
  esac
  # Resolve the executable from a different directory in a fresh shell.
  cd "$root/home" || exit 1
  env -i PATH=/usr/bin:/bin HOME="$PWD" "$BASH" --norc --noprofile -s -- "$rc" "$root/$dir" "$scenario" <<'RELOAD'
    source "$1" || exit 1
    [[ "$(command -v ee)" == "$2/ee" && "$PATH" != "$2:$2:"* ]] || exit 1
    [[ "$3" != partial || "$EE_TEST_RC" == kept ]]
RELOAD
)
for scenario in mention prefix partial literal relative symlink hardlink colon newline; do
  expect_result success "persistent PATH repair ($scenario)" test_startup_repair "$scenario"
done

test_version_identity() (
  DEST="$HARNESS_TMP/version"
  BINARY=ee
  mkdir -p "$DEST" || exit 1
  cat > "$DEST/$BINARY" <<'CHILD'
#!/usr/bin/env bash
printf '%s\n' "$TEST_VERSION"
CHILD
  chmod +x "$DEST/$BINARY" || exit 1
  export TEST_VERSION
  for TEST_VERSION in 'ee 0.20.1' 'v0.20.1' '0.20.1'; do
    check_installed_version v0.20.1 || exit 1
  done
  for TEST_VERSION in 'ee 0.20.10' 'ee 0.20.1+dev' 'tree 0.20.1' 'ee 0.20.1-beta'; do
    if check_installed_version v0.20.1; then exit 1; fi
  done
  TEST_VERSION='ee 0.20.1-beta' check_installed_version v0.20.1-beta
)
expect_result success "reruns require the exact installed version and executable" test_version_identity

test_installer_child_output() (
  DEST="$HARNESS_TMP/child output"
  BINARY=ee
  VERSION=v0.20.1
  export XDG_DATA_HOME="$DEST/data"
  local target="$XDG_DATA_HOME/zsh/site-functions/_ee"
  mkdir -p "$(dirname "$target")" || exit 1
  cat > "$DEST/$BINARY" <<'CHILD'
#!/usr/bin/env bash
case "$1" in
  --version)
    case "$CASE" in
      stderr) echo 'ee 0.20.1' >&2 ;;
      stale) echo 'ee 0.20.1-beta' ;;
      multiline) printf 'ee 0.20.1\nextra\n' ;;
      *) echo 'ee 0.20.1' ;;
    esac ;;
  completion)
    [[ "$2" != --help ]] || exit 0
    case "$CASE" in
      partial) echo 'unfinished'; exit 14 ;;
      empty) exit 0 ;;
      whitespace) echo '  ' ;;
      *) echo '#compdef ee' ;;
    esac ;;
  doctor) exit 6 ;;
  *) exit 19 ;;
esac
CHILD
  chmod +x "$DEST/$BINARY" || exit 1
  export CASE
  for CASE in stderr stale multiline; do
    if run_install_self_test; then echo "accepted invalid version: $CASE"; exit 1; fi
  done
  CASE=valid run_install_self_test || exit 1
  printf 'previous\n' > "$target" || exit 1
  for CASE in partial empty whitespace; do
    if install_completions_for_shell zsh; then echo "accepted invalid completion: $CASE"; exit 1; fi
    [[ "$(cat "$target")" == previous ]] || exit 1
  done
  CASE=valid install_completions_for_shell zsh || exit 1
  [[ "$(cat "$target")" == '#compdef ee' ]] || exit 1
  local bash_target="$XDG_DATA_HOME/bash-completion/completions/ee"
  local fish_target="$DEST/config/fish/completions/ee.fish"
  export XDG_CONFIG_HOME="$DEST/config"
  mkdir -p "$(dirname "$bash_target")" "$(dirname "$fish_target")" || exit 1
  printf 'unrelated\n' > "$DEST/other" || exit 1
  ln -s "$DEST/other" "$bash_target" && ln "$DEST/other" "$fish_target" || exit 1
  if CASE=valid install_completions_for_shell bash; then exit 1; fi
  if CASE=valid install_completions_for_shell fish; then exit 1; fi
  [[ "$(cat "$DEST/other")" == unrelated ]]
)
expect_result success "verify checks stdout and completions preserve working scripts and links" test_installer_child_output

echo "=== Release discovery ==="
OWNER="Dicklesworthstone"
REPO="eidetic_engine_cli"
TARGET="aarch64-unknown-linux-gnu"
FALLBACK_TARGET=""
FROM_SOURCE=0
ARTIFACT_URL=""
VERSION=""

ee_curl() {
  local arg
  for arg in "$@"; do
    case "$arg" in
      *releases/latest)
        printf '%s' '{"tag_name":"v0.19.0","draft":false,"prerelease":false,"assets":[{"name":"ee-x86_64-unknown-linux-gnu.tar.xz"}]}'
        return 0
        ;;
      *'releases?per_page=20')
        printf '%s' '[{"tag_name":"v0.20.0-rc1","draft":false,"prerelease":true,"assets":[{"name":"ee-aarch64-unknown-linux-gnu.tar.xz"}]},{"tag_name":"v0.20.0-draft","draft":true,"prerelease":false,"assets":[{"name":"ee-aarch64-unknown-linux-gnu.tar.xz"}]},{"tag_name":"v0.18.0","draft":false,"prerelease":false,"assets":[{"name":"ee-aarch64-unknown-linux-gnu.tar.xz"}]}]'
        return 0
        ;;
    esac
  done
  return 1
}

expect_result success "release discovery finds a stable platform artifact" resolve_version
discovery_log="$LAST_LOG"
expect_result success "draft and prerelease artifacts are not selected" test "$VERSION" = "v0.18.0"
expect_result success "missing latest platform artifact is disclosed" grep -qi 'does not include' "$discovery_log"

VERSION=""
ee_curl() { return 1; }
expect_result failure "unavailable release discovery refuses an implicit old release" resolve_version
discovery_log="$LAST_LOG"
expect_result success "failed discovery leaves the release version unresolved" test -z "$VERSION"
expect_result success "failed discovery gives an explicit version selection hint" grep -q -- '--version' "$discovery_log"

VERSION=""
ee_curl() {
  local arg
  for arg in "$@"; do
    case "$arg" in
      *releases/latest)
        printf '%s' '{"tag_name":"v0.13.0","draft":false,"prerelease":false,"assets":[{"name":"ee-aarch64-unknown-linux-gnu.tar.xz"}]}'
        return 0
        ;;
      *'releases?per_page=20')
        printf '%s' '[{"tag_name":"v0.13.0","draft":false,"prerelease":false,"assets":[{"name":"ee-aarch64-unknown-linux-gnu.tar.xz"}]}]'
        return 0
        ;;
    esac
  done
  return 1
}
expect_result failure "network discovery cannot activate the historical Sigstore exception" resolve_version
discovery_log="$LAST_LOG"
expect_result success "rejected historical discovery leaves the version unresolved" test -z "$VERSION"
expect_result success "historical discovery explains the required explicit selection" grep -q -- '--version' "$discovery_log"
VERSION="v0.13.0"
ee_curl() { printf '%s\n' unexpected-network-call > "$HARNESS_TMP/historical-network-call"; return 1; }
expect_result success "explicit historical selection remains available" resolve_version
expect_result success "explicit historical selection does not perform discovery" test ! -e "$HARNESS_TMP/historical-network-call"

echo "=== HTTP retry classification ==="
load_real_install_sh_functions
STUB_DIR="$HARNESS_TMP/curl-stub"
CURL_COUNTER_FILE="$HARNESS_TMP/curl-count"
mkdir -p "$STUB_DIR"
cat > "$STUB_DIR/curl" <<'STUB'
#!/usr/bin/env bash
set -uo pipefail
count=0
if [ -s "$EE_TEST_CURL_COUNTER_FILE" ]; then count="$(cat "$EE_TEST_CURL_COUNTER_FILE")"; fi
count=$((count + 1))
printf '%s' "$count" > "$EE_TEST_CURL_COUNTER_FILE"
hdr_file=""
out_file=""
while [ $# -gt 0 ]; do
  case "$1" in
    -D) hdr_file="$2"; shift 2 ;;
    -o) out_file="$2"; shift 2 ;;
    *) shift ;;
  esac
done
write_status() {
  local status="$1"
  shift
  {
    printf 'HTTP/1.1 %s Status\r\n' "$status"
    local header
    for header in "$@"; do printf '%s\r\n' "$header"; done
    printf '\r\n'
  } > "$hdr_file"
}
succeed() {
  write_status 200
  if [ -n "$out_file" ]; then
    printf 'stub-ok-body\n' > "$out_file"
  else
    printf 'stub-ok-body\n'
  fi
  exit 0
}
case "$EE_TEST_SCENARIO" in
  429_then_200)
    if [ "$count" -eq 1 ]; then write_status 429 'Retry-After: 2'; exit 22; fi
    succeed
    ;;
  503_then_200)
    if [ "$count" -le 2 ]; then write_status 503; exit 22; fi
    succeed
    ;;
  404_fatal) write_status 404; exit 22 ;;
  *) exit 99 ;;
esac
STUB
chmod +x "$STUB_DIR/curl"

run_curl_scenario() {
  : > "$CURL_COUNTER_FILE"
  EE_TEST_SCENARIO="$1" EE_TEST_CURL_COUNTER_FILE="$CURL_COUNTER_FILE" \
    PATH="$STUB_DIR:$PATH" ee_curl "https://example.invalid/test"
}
PROXY_ARGS=()
start_ts="$(date +%s)"
expect_result success "HTTP 429 retries and eventually succeeds" run_curl_scenario 429_then_200
elapsed=$(( $(date +%s) - start_ts ))
expect_result success "HTTP 429 made two attempts" test "$(cat "$CURL_COUNTER_FILE")" -eq 2
expect_result success "Retry-After: 2 was honored" test "$elapsed" -ge 2
expect_result success "HTTP 503 retries with backoff" run_curl_scenario 503_then_200
expect_result success "HTTP 503 made three attempts" test "$(cat "$CURL_COUNTER_FILE")" -eq 3
expect_result failure "HTTP 404 fails immediately" run_curl_scenario 404_fatal
expect_result success "HTTP 404 made exactly one attempt" test "$(cat "$CURL_COUNTER_FILE")" -eq 1

echo "=== Real minisign release signatures and provenance ==="
# A caller-controlled environment value must not replace the built-in root.
export EE_RELEASE_MINISIGN_PUBLIC_KEY="untrusted-environment-key"
load_real_install_sh_functions

run_signature_matrix() {
  local minisign_bin python_bin crypto artifact_name artifact signature
  minisign_bin="$(command -v minisign)"
  python_bin="$(command -v python3)"
  if [ -z "$minisign_bin" ] || [ -z "$python_bin" ]; then
    assert_result "real crypto tests require minisign and python3 (no mock-success fallback)" 1
    return
  fi
  crypto="$HARNESS_TMP/crypto"
  mkdir -p "$crypto/valid" "$crypto/contents" "$crypto/downloads" "$crypto/no-verifier"
  artifact_name="ee-x86_64-unknown-linux-gnu.tar.xz"
  artifact="$crypto/valid/$artifact_name"
  signature="$artifact.minisig"
  printf '#!/bin/sh\nprintf "ee 0.19.0\\n"\n' > "$crypto/contents/ee"
  chmod +x "$crypto/contents/ee"
  if ! tar -cJf "$artifact" -C "$crypto/contents" ee; then
    assert_result "create a real archive fixture" 1
    return
  fi

  generate_test_key() {
    # Minisign 2 defaults to SLH-DSA; the production epoch2 root is Ed25519.
    case "$("$minisign_bin" -v 2>&1)" in
      'minisign 0.'*|'minisign 1.'*)
        "$minisign_bin" -G -W -p "$1.pub" -s "$1.key"
        ;;
      *)
        "$minisign_bin" -G -E -W -p "$1.pub" -s "$1.key"
        ;;
    esac
  }
  if ! generate_test_key "$crypto/test" > "$crypto/keygen.log" 2>&1 \
      || ! generate_test_key "$crypto/other" >> "$crypto/keygen.log" 2>&1; then
    assert_result "generate temporary Ed25519 fixture keys" 1
    return
  fi

  local production_key test_key
  production_key="$(awk 'NR == 2 { print; exit }' "$REPO_ROOT/signing/minisign-epoch2.pub")"
  expect_result success "the committed epoch2 root overrides caller-supplied environment values" \
    test "$EE_RELEASE_MINISIGN_PUBLIC_KEY" = "$production_key"
  test_key="$(awk 'NR == 2 { print; exit }' "$crypto/test.pub")"
  # Only the extracted test shell changes the pin. No production environment
  # override or installer argument can install this temporary fixture key.
  EE_RELEASE_MINISIGN_PUBLIC_KEY="$test_key"
  VERSION="v0.19.0"
  REQUIRE_KEYLESS=0
  REQUIRE_PROVENANCE=0
  ALLOW_UNVERIFIED=0
  QUIET=0
  TMP="$crypto/downloads"

  sign_fixture() {
    "$minisign_bin" -S -s "$crypto/test.key" -m "$1" -x "$2" -t "$3" \
      > "$crypto/sign.log" 2>&1
  }
  if ! sign_fixture "$artifact" "$signature" "eidetic_engine_cli $VERSION ($artifact_name)"; then
    assert_result "sign a real archive fixture" 1
    return
  fi
  expect_result success "a real signature binds the expected key, release, and archive name" \
    verify_minisign_signature "$artifact" "$signature"

  mkdir -p "$crypto/tampered"
  cp "$artifact" "$crypto/tampered/$artifact_name"
  printf 'tampered archive bytes\n' >> "$crypto/tampered/$artifact_name"
  expect_result success "a replaced checksum alone accepts replaced archive bytes (negative control)" \
    verify_checksum "$crypto/tampered/$artifact_name" "$(file_sha256 "$crypto/tampered/$artifact_name")"
  expect_result failure "the unchanged signature rejects those replaced archive bytes" \
    verify_minisign_signature "$crypto/tampered/$artifact_name" "$signature"

  local tampered_digest
  tampered_digest="$(file_sha256 "$crypto/tampered/$artifact_name")"
  expect_result failure "checksum mismatch rejects the staged archive" \
    verify_checksum "$crypto/tampered/$artifact_name" "$(file_sha256 "$artifact")"
  expect_result success "checksum failure preserves the staged archive bytes" \
    test "$(file_sha256 "$crypto/tampered/$artifact_name")" = "$tampered_digest"

  mkdir -p "$crypto/checksum-mismatch"
  cp "$artifact" "$crypto/checksum-mismatch/$artifact_name"
  printf '%s  %s\n' "$tampered_digest" "$artifact_name" > "$crypto/checksum-mismatch/$artifact_name.sha256"
  expect_result failure "the staging gate rejects a mismatched checksum" \
    bash "$REPO_ROOT/scripts/e2e_release_provenance.sh" --asset-dir "$crypto/checksum-mismatch" --version "$VERSION"
  local gate_log="$LAST_LOG"
  expect_result success "the staging gate reports the checksum failure" grep -qi 'Checksum verification FAILED' "$gate_log"
  expect_result success "the staging gate preserves its input archive on failure" \
    test "$(file_sha256 "$crypto/checksum-mismatch/$artifact_name")" = "$(file_sha256 "$artifact")"

  if ! "$minisign_bin" -S -s "$crypto/other.key" -m "$artifact" \
      -x "$crypto/wrong-key.minisig" -t "eidetic_engine_cli $VERSION ($artifact_name)" \
      > "$crypto/other-sign.log" 2>&1; then
    assert_result "sign the wrong-key negative control" 1
    return
  fi
  expect_result failure "a valid signature from another key is rejected" \
    verify_minisign_signature "$artifact" "$crypto/wrong-key.minisig"
  if ! sign_fixture "$artifact" "$crypto/wrong-version.minisig" "eidetic_engine_cli v0.18.0 ($artifact_name)"; then
    assert_result "sign the wrong-version negative control" 1
    return
  fi
  expect_result failure "an authenticated comment for another release version is rejected" \
    verify_minisign_signature "$artifact" "$crypto/wrong-version.minisig"
  if ! sign_fixture "$artifact" "$crypto/wrong-target.minisig" "eidetic_engine_cli $VERSION (ee-aarch64-apple-darwin.tar.xz)"; then
    assert_result "sign the wrong-target negative control" 1
    return
  fi
  expect_result failure "an authenticated comment for another archive target is rejected" \
    verify_minisign_signature "$artifact" "$crypto/wrong-target.minisig"

  # Replace transport only. Successful crypto assertions still run minisign.
  local fixture_dir="$crypto/valid" fetch_mode="present"
  fetch_or_classify_absence() {
    EE_FETCH_CLASSIFICATION="unknown"
    if [ "$fetch_mode" = "network-error" ]; then return 1; fi
    if [ "$fetch_mode" = "absent" ] || [ ! -f "$fixture_dir/$(basename "$1")" ]; then
      EE_FETCH_CLASSIFICATION="absent"
      return 1
    fi
    cp "$fixture_dir/$(basename "$1")" "$2"
  }
  local artifact_url="https://example.invalid/releases/$VERSION/$artifact_name"
  expect_result success "release verification fetches and verifies a real minisign proof" \
    verify_release_signature "$artifact" "$artifact_url"
  fetch_mode="absent"
  ALLOW_UNVERIFIED=1
  expect_result failure "missing proof is fatal even with --allow-unverified when the verifier exists" \
    verify_release_signature "$artifact" "$artifact_url"
  fetch_mode="network-error"
  expect_result failure "signature download errors cannot trigger checksum-only installation" \
    verify_release_signature "$artifact" "$artifact_url"
  fetch_mode="present"
  fixture_dir="$crypto/tampered"
  cp "$signature" "$fixture_dir/$artifact_name.minisig"
  expect_result failure "--allow-unverified never bypasses an invalid signature" \
    verify_release_signature "$fixture_dir/$artifact_name" "$artifact_url"
  fixture_dir="$crypto/valid"

  local helper
  for helper in basename cp cat mktemp awk grep head tail python3; do
    ln -s "$(command -v "$helper")" "$crypto/no-verifier/$helper"
  done
  without_verifier() { PATH="$crypto/no-verifier" "$@"; }
  ALLOW_UNVERIFIED=0
  expect_result failure "missing verifier refuses installation by default" \
    without_verifier verify_release_signature "$artifact" "$artifact_url"
  ALLOW_UNVERIFIED=1
  expect_result success "explicit --allow-unverified permits a missing verifier" \
    without_verifier verify_release_signature "$artifact" "$artifact_url"
  local optout_log="$LAST_LOG"
  expect_result success "the exception visibly discloses skipped authentication" \
    grep -qiE 'unverified|not verified|not authenticated|skipp' "$optout_log"
  ALLOW_UNVERIFIED=0

  local provenance_name="ee-x86_64-unknown-linux-gnu.provenance.json"
  make_provenance_fixture() {
    "$python_bin" - "$artifact" "$2" "$VERSION" "$1" <<'PY'
import hashlib
import json
import pathlib
import sys

artifact, output = map(pathlib.Path, sys.argv[1:3])
version, mode = sys.argv[3:5]
source_commit = "a" * 40
repository = "Dicklesworthstone/eidetic_engine_cli"
data = {
    "_type": "https://in-toto.io/Statement/v1",
    "predicateType": "https://slsa.dev/provenance/v1",
    "subject": [{"name": artifact.name, "digest": {"sha256": hashlib.sha256(artifact.read_bytes()).hexdigest()}}],
    "predicate": {
        "buildDefinition": {
            "buildType": f"https://github.com/{repository}/dsr/v1",
            "externalParameters": {"releaseTag": version, "target": "x86_64-unknown-linux-gnu"},
            "resolvedDependencies": [
                {"uri": f"git+https://github.com/{repository}", "digest": {"gitCommit": source_commit}},
                {"uri": "file://Cargo.lock", "digest": {"blake3": "b" * 64}},
            ],
        },
        "runDetails": {
            "builder": {"id": "https://github.com/Dicklesworthstone/doodlestein_self_releaser"},
            "metadata": {"sourceCommit": source_commit, "sourceRepository": repository},
        },
    },
}
definition = data["predicate"]["buildDefinition"]
if mode == "wrong-subject":
    data["subject"][0]["name"] = "ee-aarch64-apple-darwin.tar.xz"
elif mode == "wrong-digest":
    data["subject"][0]["digest"]["sha256"] = "0" * 64
elif mode == "wrong-tag":
    definition["externalParameters"]["releaseTag"] = "v0.18.0"
elif mode == "wrong-target":
    definition["externalParameters"]["target"] = "aarch64-apple-darwin"
elif mode == "wrong-source":
    definition["resolvedDependencies"][0]["uri"] = "git+https://example.invalid/other/repository"
elif mode == "invalid-source-digest":
    definition["resolvedDependencies"][0]["digest"]["gitCommit"] = "not-a-git-commit"
elif mode == "invalid-lock-digest":
    definition["resolvedDependencies"][1]["digest"]["blake3"] = "not-a-lock-digest"
elif mode == "multiple-subjects":
    data["subject"].append(data["subject"][0].copy())
elif mode == "wrong-statement-type":
    data["_type"] = "https://example.invalid/Statement/v1"
elif mode == "missing-builder":
    data["predicate"]["runDetails"]["builder"]["id"] = ""
elif mode == "missing-build-type":
    definition["buildType"] = ""
elif mode == "contradictory-source":
    data["predicate"]["runDetails"]["metadata"]["sourceCommit"] = "c" * 40
elif mode != "valid":
    raise SystemExit(f"unknown fixture mode: {mode}")
output.write_text(json.dumps(data), encoding="utf-8")
PY
    if [ "$?" -ne 0 ]; then return 1; fi
    sign_fixture "$2" "$2.minisig" "eidetic_engine_cli $VERSION ($provenance_name)"
  }

  REQUIRE_PROVENANCE=1
  if ! make_provenance_fixture valid "$crypto/valid/$provenance_name"; then
    assert_result "create and sign valid provenance fixture" 1
    return
  fi
  expect_result success "signed provenance binds archive, tag, target, source, and lock digest" \
    verify_provenance_bundle "$artifact" "$artifact_url"
  local mode
  for mode in wrong-subject wrong-digest wrong-tag wrong-target wrong-source \
      invalid-source-digest invalid-lock-digest multiple-subjects \
      wrong-statement-type missing-builder missing-build-type contradictory-source; do
    fixture_dir="$crypto/provenance-$mode"
    mkdir -p "$fixture_dir"
    if ! make_provenance_fixture "$mode" "$fixture_dir/$provenance_name"; then
      assert_result "create and sign provenance negative control: $mode" 1
      continue
    fi
    expect_result failure "correctly signed provenance with $mode is rejected" \
      verify_provenance_bundle "$artifact" "$artifact_url"
  done
  fixture_dir="$crypto/valid"
  fetch_mode="absent"
  expect_result failure "strict provenance refuses a missing statement" \
    verify_provenance_bundle "$artifact" "$artifact_url"
  fetch_mode="present"
  expect_result failure "strict provenance refuses a missing verifier" \
    without_verifier verify_provenance_bundle "$artifact" "$artifact_url"
  REQUIRE_PROVENANCE=0
}

run_signature_matrix

echo "=== Argument safety ==="
expect_result failure "legacy --no-verify cannot disable checksums" bash "$INSTALL_SH" --no-verify
expect_result failure "legacy EE_SKIP_VERIFY=1 cannot disable checksums" env EE_SKIP_VERIFY=1 bash "$INSTALL_SH"
expect_result failure "provenance enforcement cannot be combined with an authentication opt-out" \
  bash "$INSTALL_SH" --allow-unverified --require-provenance
expect_result failure "keyless enforcement cannot be combined with an authentication opt-out" \
  env EE_INSTALL_REQUIRE_KEYLESS=1 bash "$INSTALL_SH" --allow-unverified

printf '=== Summary: %s passed, %s failed ===\n' "$PASS_COUNT" "$FAIL_COUNT"
printf 'Evidence retained at %s\n' "$HARNESS_TMP"
[ "$FAIL_COUNT" -eq 0 ]
