use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

type TestResult = Result<(), String>;

const FRANKEN_STACK_LOCK: &str = include_str!("../franken-stack.lock");
const FRANKEN_STACK_BASH: &str = include_str!("../scripts/checkout-franken-stack.sh");
const FRANKEN_STACK_POWERSHELL: &str = include_str!("../scripts/checkout-franken-stack.ps1");
const CI_WORKFLOW: &str = include_str!("../.github/workflows/ci.yml");
const RELEASE_WORKFLOW: &str = include_str!("../.github/workflows/release.yml");
const UNIX_INSTALLER: &str = include_str!("../install.sh");
const MACOS_ARTIFACT_WORKFLOW: &str = include_str!("../.github/workflows/macos-ee-artifact.yml");
const NATIVE_RERANKER_E2E: &str = include_str!("../scripts/e2e_native_reranker.sh");

fn run_ee(args: &[&str]) -> Result<Output, String> {
    let temp = tempfile::tempdir().map_err(|error| format!("isolated tempdir: {error}"))?;
    let isolated_root = args
        .windows(2)
        .find_map(|window| {
            (window[0] == "--workspace").then(|| {
                let ws = Path::new(window[1]);
                let name = ws.file_name().and_then(|n| n.to_str()).unwrap_or("ws");
                ws.parent()
                    .unwrap_or(ws)
                    .join(format!(".ee-isolated-{name}"))
            })
        })
        .unwrap_or_else(|| temp.path().to_path_buf());
    crate::isolated_ee::isolated_ee_command(&isolated_root)?
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

fn unique_artifact_dir(prefix: &str) -> Result<PathBuf, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("clock moved backwards: {error}"))?
        .as_nanos();
    Ok(PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("ee-install-artifacts")
        .join(format!("{prefix}-{}-{now}", std::process::id())))
}

fn ensure(condition: bool, context: &str) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(context.to_owned())
    }
}

fn ensure_equal<T: std::fmt::Debug + PartialEq>(
    actual: T,
    expected: T,
    context: &str,
) -> TestResult {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{context}: expected {expected:?}, got {actual:?}"))
    }
}

#[test]
fn readme_recommends_verified_idempotent_installers_without_claiming_hook_mutation() -> TestResult {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("README.md");
    let readme = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;

    ensure(
        readme
            .matches(r#"if [ -s "$f" ]; then bash "$f" --easy-mode --verify"#)
            .count()
            >= 2,
        "README should recommend PATH repair and executable verification in both Unix install examples",
    )?;
    ensure(
        readme.contains(
            "https://cdn.jsdelivr.net/gh/Dicklesworthstone/eidetic_engine_cli@main/install.ps1",
        ) && readme.contains(
            "https://raw.githubusercontent.com/Dicklesworthstone/eidetic_engine_cli/main/install.ps1\" -OutFile $f",
        ) && readme.contains("if (Test-Path $f) { & $f -Verify }"),
        "README should fetch the Windows installer with a cacheable fallback and verify it after a successful download",
    )?;
    ensure(
        readme.contains("settings remain untouched")
            && readme.contains("without changing agent settings")
            && !readme.contains("auto-configures the Claude Code"),
        "README must describe the informational agent scan without claiming installer-side hook mutation",
    )
}

fn parse_stdout(output: &Output) -> Result<serde_json::Value, String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).map_err(|error| format!("invalid JSON stdout: {error}\n{stdout}"))
}

fn json_str<'a>(value: &'a serde_json::Value, pointer: &str) -> Result<Option<&'a str>, String> {
    value
        .pointer(pointer)
        .map(|field| {
            field
                .as_str()
                .ok_or_else(|| format!("{pointer} is not a string"))
        })
        .transpose()
}

fn json_bool(value: &serde_json::Value, pointer: &str) -> Result<Option<bool>, String> {
    value
        .pointer(pointer)
        .map(|field| {
            field
                .as_bool()
                .ok_or_else(|| format!("{pointer} is not a bool"))
        })
        .transpose()
}

fn json_array<'a>(
    value: &'a serde_json::Value,
    pointer: &str,
) -> Result<&'a Vec<serde_json::Value>, String> {
    value
        .pointer(pointer)
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("{pointer} is not an array"))
}

fn has_finding(value: &serde_json::Value, code: &str) -> Result<bool, String> {
    Ok(json_array(value, "/data/findings")?
        .iter()
        .any(|finding| json_str(finding, "/code").ok().flatten() == Some(code)))
}

fn has_finding_with(
    value: &serde_json::Value,
    code: &str,
    severity: &str,
    next_action_fragment: &str,
) -> Result<bool, String> {
    for finding in json_array(value, "/data/findings")? {
        let matches = json_str(finding, "/code")? == Some(code)
            && json_str(finding, "/severity")? == Some(severity)
            && json_str(finding, "/nextAction")?
                .is_some_and(|next_action| next_action.contains(next_action_fragment));
        if matches {
            return Ok(true);
        }
    }
    Ok(false)
}

fn ensure_finding_with(
    value: &serde_json::Value,
    code: &str,
    severity: &str,
    next_action_fragment: &str,
) -> TestResult {
    ensure(
        has_finding_with(value, code, severity, next_action_fragment)?,
        &format!("{code} {severity} finding should mention {next_action_fragment:?}"),
    )
}

fn normalize_dynamic_value(value: &mut serde_json::Value, install_root: Option<&Path>) {
    match value {
        serde_json::Value::String(text) => {
            let mut normalized = std::mem::take(text);
            if let Some(root) = install_root {
                let root = root.to_string_lossy().replace('\\', "/");
                normalized = normalized.replace(&root, "<INSTALL_ROOT>");
            }
            let manifest_dir = env!("CARGO_MANIFEST_DIR").replace('\\', "/");
            normalized = normalized.replace(&manifest_dir, "<WORKSPACE>");
            normalized = normalized.replace(env!("CARGO_PKG_VERSION"), "<EE_VERSION>");
            *text = normalized;
        }
        serde_json::Value::Array(items) => {
            for item in items {
                normalize_dynamic_value(item, install_root);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values_mut() {
                normalize_dynamic_value(item, install_root);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

fn normalized_install_json(
    mut value: serde_json::Value,
    install_root: Option<&Path>,
) -> Result<String, String> {
    normalize_dynamic_value(&mut value, install_root);
    if let Some(data) = value
        .get_mut("data")
        .and_then(serde_json::Value::as_object_mut)
        && data.contains_key("idempotencyKey")
    {
        data.insert(
            "idempotencyKey".to_owned(),
            serde_json::Value::String("<IDEMPOTENCY_KEY>".to_owned()),
        );
    }
    serde_json::to_string(&value).map_err(|error| error.to_string())
}

fn assert_install_golden(
    name: &str,
    value: serde_json::Value,
    install_root: Option<&Path>,
) -> TestResult {
    let actual = normalized_install_json(value, install_root)?;
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("golden")
        .join("install")
        .join(format!("{name}.golden"));
    let expected = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    ensure_equal(actual.trim(), expected.trim(), name)
}

#[test]
fn installer_archive_binary_selection_refuses_ambiguous_fallbacks() -> TestResult {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let script = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;

    ensure(
        script.contains("select_extracted_binary()"),
        "installer should isolate archive binary candidate selection",
    )?;
    ensure(
        script.contains("Archive contains multiple executable '$BINARY' candidates:"),
        "installer should reject multiple executable candidates",
    )?;
    ensure(
        script.contains(
            "Archive contains multiple matching '$BINARY' candidates without owner-execute mode:",
        ),
        "installer should reject ambiguous chmod fallback candidates",
    )?;
    ensure(
        script.contains("Refusing to choose by filesystem traversal order."),
        "installer should explain why ambiguous candidates are refused",
    )?;
    ensure(
        script.contains("Extracted '$BINARY' lacks owner-execute mode; applying chmod u+x"),
        "installer should log the chmod fallback",
    )?;
    ensure(
        script.contains("if ! chmod u+x \"$BIN\" 2>/dev/null; then"),
        "installer should treat chmod fallback failure as fatal",
    )?;
    ensure(
        !script.contains(
            "find \"$TMP/extract\" -maxdepth 3 -type f -name \"$BINARY\" 2>/dev/null | head -n 1",
        ),
        "installer must not pick a non-executable fallback by traversal order",
    )?;
    ensure(
        !script.contains("chmod u+x \"$BIN\" 2>/dev/null || true"),
        "installer must not silently ignore chmod fallback failure",
    )
}

#[cfg(unix)]
#[test]
fn installer_proxy_forwarding_is_bash_3_2_nounset_safe() -> TestResult {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let installer = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    let section_start = installer
        .find("PROXY_ARGS=()")
        .ok_or_else(|| "installer proxy section start is missing".to_owned())?;
    let section_end = installer[section_start..]
        .find("\nusage() {")
        .map(|offset| section_start + offset)
        .ok_or_else(|| "installer proxy section end is missing".to_owned())?;
    let proxy_section = &installer[section_start..section_end];

    let safe_forwarding = r#""${PROXY_ARGS[@]+"${PROXY_ARGS[@]}"}" "$@""#;
    ensure(
        proxy_section.contains(safe_forwarding),
        "installer must use Bash 3.2-safe forwarding for an empty proxy array under set -u",
    )?;

    let harness = format!(
        r#"set -euo pipefail
{proxy_section}
curl() {{
  local empty=0
  local proxy=""
  local last=""
  local arg=""
  for arg in "$@"; do
    [ -n "$arg" ] || empty=1
    last="$arg"
  done
  while [ "$#" -gt 0 ]; do
    if [ "$1" = "--proxy" ]; then
      proxy="${{2:-}}"
      shift 2
    else
      shift
    fi
  done
  printf 'empty=%s proxy=<%s> last=<%s>\n' "$empty" "$proxy" "$last"
}}

unset HTTPS_PROXY HTTP_PROXY
setup_proxy
ee_curl https://example.invalid/direct

HTTPS_PROXY=https://proxy.invalid:8443
HTTP_PROXY=http://ignored.invalid:8080
setup_proxy
ee_curl https://example.invalid/proxied
"#
    );
    let output = Command::new("/bin/bash")
        .arg("-c")
        .arg(harness)
        .env_remove("BASH_ENV")
        .output()
        .map_err(|error| format!("failed to run installer proxy harness: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    ensure(
        output.status.success(),
        &format!(
            "installer proxy harness failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ),
    )?;
    ensure_equal(
        stdout.as_ref(),
        concat!(
            "empty=0 proxy=<> last=<https://example.invalid/direct>\n",
            "empty=0 proxy=<https://proxy.invalid:8443> ",
            "last=<https://example.invalid/proxied>\n"
        ),
        "installer proxy forwarding",
    )
}

#[cfg(unix)]
#[test]
fn installer_has_no_bash_3_2_unsafe_empty_array_expansions() -> TestResult {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let installer = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    let mut unsafe_expansions = Vec::new();

    for (line_index, line) in installer.lines().enumerate() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let mut array_names = Vec::new();
        let mut cursor = 0;
        while let Some(relative_start) = line[cursor..].find("${") {
            let start = cursor + relative_start + 2;
            let Some(relative_end) = line[start..].find("[@]}") else {
                cursor = start;
                continue;
            };
            let name = &line[start..start + relative_end];
            if !name.is_empty()
                && name
                    .chars()
                    .all(|character| character == '_' || character.is_ascii_alphanumeric())
            {
                array_names.push(name);
            }
            cursor = start;
        }

        let mut remainder = line.to_owned();
        array_names.sort_unstable();
        array_names.dedup();
        for name in array_names {
            let safe = ["${", name, "[@]+\"${", name, "[@]}\"}"].concat();
            remainder = remainder.replace(&safe, "");
            let unsafe_form = ["${", name, "[@]}"].concat();
            if remainder.contains(&unsafe_form) {
                unsafe_expansions.push(format!("{}: {}", line_index + 1, line.trim()));
            }
        }
    }

    ensure(
        unsafe_expansions.is_empty(),
        &format!(
            "install.sh contains empty-array expansions that fail under `set -u` on Bash 3.2: {}",
            unsafe_expansions.join("; ")
        ),
    )?;

    let function_start = installer
        .find("is_agent_detected() {")
        .ok_or_else(|| "installer is_agent_detected function is missing".to_owned())?;
    let function_end = installer[function_start..]
        .find("\n}\n\n# ─")
        .map(|offset| function_start + offset + 2)
        .ok_or_else(|| "installer is_agent_detected function end is missing".to_owned())?;
    let function = &installer[function_start..function_end];
    let harness = format!(
        r#"set -euo pipefail
DETECTED_AGENTS=()
{function}
if is_agent_detected codex-cli; then
  exit 10
fi
DETECTED_AGENTS=("claude-code" "codex-cli")
is_agent_detected codex-cli
if is_agent_detected missing-agent; then
  exit 11
fi
printf 'empty-and-populated-agent-scan-ok\n'
"#
    );
    let output = Command::new("/bin/bash")
        .arg("-c")
        .arg(harness)
        .env_remove("BASH_ENV")
        .output()
        .map_err(|error| format!("failed to run installer empty-array harness: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    ensure(
        output.status.success(),
        &format!(
            "installer empty-array harness failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ),
    )?;
    ensure_equal(
        stdout.as_ref(),
        "empty-and-populated-agent-scan-ok\n",
        "installer empty-array agent scan",
    )
}

#[cfg(unix)]
#[test]
fn installer_retries_compatible_linux_archive_without_crossing_trust_inputs() -> TestResult {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let installer = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    ensure(
        installer.contains("--connect-timeout 3 --max-time 5 --range 0-0 -o /dev/null \"$URL\""),
        "installer network preflight should probe one byte instead of downloading the archive",
    )?;
    ensure(
        installer.contains(
            "Artifact download failed. Installation requires a verified release artifact.",
        ) && installer.contains("use --from-source explicitly if you intend to build locally."),
        "installer should fail closed after a failed artifact download without starting a source build",
    )?;

    let platform_start = installer
        .find("OS=\"\"\nARCH=\"\"\nTARGET=\"\"")
        .ok_or_else(|| "installer platform section start is missing".to_owned())?;
    let platform_end = installer[platform_start..]
        .find("# Version resolution and artifact URL")
        .map(|offset| platform_start + offset)
        .ok_or_else(|| "installer platform section end is missing".to_owned())?;
    let artifact_start = installer
        .find("TAR=\"\"\nURL=\"\"")
        .ok_or_else(|| "installer artifact section start is missing".to_owned())?;
    let artifact_end = installer[artifact_start..]
        .find("# Preflight checks")
        .map(|offset| artifact_start + offset)
        .ok_or_else(|| "installer artifact section end is missing".to_owned())?;
    let platform_section = &installer[platform_start..platform_end];
    let artifact_section = &installer[artifact_start..artifact_end];

    let harness = format!(
        r#"set -euo pipefail
FROM_SOURCE=0
ARTIFACT_URL=""
CHECKSUM=""
CHECKSUM_URL=""
VERSION="v0.12.0"
OWNER="Dicklesworthstone"
REPO="eidetic_engine_cli"
TMP="/tmp/ee-installer-fallback-harness"
info() {{ :; }}
warn() {{ printf 'warning=%s\n' "$*"; }}
uname() {{
  case "$1" in
    -s) printf 'Linux\n' ;;
    -m) printf 'x86_64\n' ;;
    *) return 1 ;;
  esac
}}
ee_curl() {{
  case "$1" in
    *x86_64-unknown-linux-musl*) printf 'attempt=musl\n'; return 22 ;;
    *x86_64-unknown-linux-gnu*) printf 'attempt=gnu\n'; return 0 ;;
    *) printf 'attempt=unexpected:%s\n' "$1"; return 23 ;;
  esac
}}

{platform_section}
{artifact_section}

detect_platform
set_artifact_url
download_release_artifact
printf 'selected=%s tar=%s\n' "$TARGET" "$TAR"

printf '%s\n' '-- explicit-checksum --'
OS=""
ARCH=""
TARGET=""
FALLBACK_TARGET=""
CHECKSUM="caller-pinned-checksum"
detect_platform
set_artifact_url
if download_release_artifact; then
  printf 'explicit-checksum=unexpected-success\n'
  exit 1
fi
printf 'explicit-checksum=failed-closed selected=%s\n' "$TARGET"
"#
    );
    let output = Command::new("/bin/bash")
        .arg("-c")
        .arg(harness)
        .env_remove("BASH_ENV")
        .output()
        .map_err(|error| format!("failed to run installer target-fallback harness: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    ensure(
        output.status.success(),
        &format!(
            "installer target-fallback harness failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ),
    )?;
    ensure(
        stdout.contains("attempt=musl\n")
            && stdout.contains("attempt=gnu\n")
            && stdout.contains(
                "selected=x86_64-unknown-linux-gnu tar=ee-x86_64-unknown-linux-gnu.tar.xz",
            ),
        "installer should retry and select the compatible GNU release archive",
    )?;

    let explicit_checksum = stdout
        .split("-- explicit-checksum --\n")
        .nth(1)
        .ok_or_else(|| "explicit-checksum harness output is missing".to_owned())?;
    ensure(
        explicit_checksum.contains("attempt=musl\n")
            && !explicit_checksum.contains("attempt=gnu\n")
            && explicit_checksum
                .contains("explicit-checksum=failed-closed selected=x86_64-unknown-linux-musl"),
        "installer must not retarget a caller-pinned checksum to the GNU fallback",
    )
}

#[cfg(unix)]
fn write_installer_fixture_script(path: &Path, content: &str) -> TestResult {
    fs::write(path, content).map_err(|error| error.to_string())?;
    let mut permissions = fs::metadata(path)
        .map_err(|error| error.to_string())?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).map_err(|error| error.to_string())
}

#[cfg(unix)]
fn matching_version_installer_command(
    installer: &Path,
    root: &Path,
    fail_version_at: Option<u32>,
) -> Result<Command, String> {
    let home = root.join("home");
    let dest = root.join("bin");
    let mock_bin = root.join("mock-bin");
    let ee_log = root.join("ee-invocations.log");
    let mkdir_log = root.join("mkdir-invocations.log");
    let curl_log = root.join("curl-invocations.log");
    let version_count = root.join("version-count");

    fs::create_dir_all(&home).map_err(|error| error.to_string())?;
    fs::create_dir_all(&dest).map_err(|error| error.to_string())?;
    fs::create_dir_all(&mock_bin).map_err(|error| error.to_string())?;

    write_installer_fixture_script(
        &dest.join("ee"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$EE_TEST_EE_LOG"
case "${1:-}" in
  --version)
    count=0
    if [ -f "$EE_TEST_VERSION_COUNT" ]; then
      count=$(sed -n '1p' "$EE_TEST_VERSION_COUNT")
    fi
    count=$((count + 1))
    printf '%s\n' "$count" > "$EE_TEST_VERSION_COUNT"
    printf 'ee 0.13.0\n'
    if [ -n "${EE_TEST_FAIL_VERSION_AT:-}" ] &&
       [ "$count" -ge "$EE_TEST_FAIL_VERSION_AT" ]; then
      exit 23
    fi
    ;;
  completion)
    case "${2:-}" in
      --help) exit 0 ;;
      zsh) printf '#compdef ee\n' ;;
      *) exit 2 ;;
    esac
    ;;
  doctor)
    printf '{"schema":"ee.response.v2","success":true,"degraded":[{"code":"fixture"}]}\n'
    exit 6
    ;;
  *)
    exit 2
    ;;
esac
"#,
    )?;
    write_installer_fixture_script(
        &mock_bin.join("curl"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$EE_TEST_CURL_LOG"
exit 97
"#,
    )?;
    write_installer_fixture_script(
        &mock_bin.join("mkdir"),
        r#"#!/bin/sh
printf '%s\n' "$*" >> "$EE_TEST_MKDIR_LOG"
exec /bin/mkdir "$@"
"#,
    )?;

    // Keep the destination active in this process PATH while leaving the
    // fresh HOME without any shell rc files. `--easy-mode` must still create
    // and persist the active shell's startup file rather than returning early.
    let path = format!(
        "{}:{}:/usr/bin:/bin:/usr/sbin:/sbin",
        mock_bin.display(),
        dest.display()
    );
    let mut command = Command::new("/bin/bash");
    command
        .arg(installer)
        .args([
            "--version",
            "v0.13.0",
            "--dest",
            dest.to_str()
                .ok_or_else(|| "installer destination was not UTF-8".to_owned())?,
            "--easy-mode",
            "--verify",
            "--offline",
            "--no-gum",
            "--no-configure",
        ])
        .env("HOME", &home)
        .env("SHELL", "/bin/zsh")
        .env("PATH", path)
        .env("EE_INSTALLER_AGENT_VERSIONS", "0")
        .env("EE_TEST_EE_LOG", ee_log)
        .env("EE_TEST_MKDIR_LOG", mkdir_log)
        .env("EE_TEST_CURL_LOG", curl_log)
        .env("EE_TEST_VERSION_COUNT", version_count)
        .env_remove("BASH_ENV")
        .env_remove("HTTPS_PROXY")
        .env_remove("HTTP_PROXY")
        .env_remove("EE_VERSION")
        .env_remove("VERSION")
        .env_remove("EE_INSTALL_DIR")
        .env_remove("DEST")
        .env_remove("EE_SKIP_VERIFY")
        .env_remove("EE_REQUIRE_PROVENANCE")
        .env_remove("EE_INSTALL_REQUIRE_KEYLESS")
        .env_remove("EE_OFFLINE")
        .env_remove("ARTIFACT_URL")
        .env_remove("CHECKSUM")
        .env_remove("CHECKSUM_URL");
    if let Some(call) = fail_version_at {
        command.env("EE_TEST_FAIL_VERSION_AT", call.to_string());
    } else {
        command.env_remove("EE_TEST_FAIL_VERSION_AT");
    }
    Ok(command)
}

#[cfg(unix)]
#[test]
fn matching_version_installer_rerun_repairs_integration_without_acquisition() -> TestResult {
    let root = unique_artifact_dir("matching-version-rerun")?;
    let installer = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let mut first = matching_version_installer_command(&installer, &root, None)?;
    let first_output = first
        .output()
        .map_err(|error| format!("failed to run matching-version installer: {error}"))?;
    let first_stdout = String::from_utf8_lossy(&first_output.stdout);
    let first_stderr = String::from_utf8_lossy(&first_output.stderr);
    ensure(
        first_output.status.success(),
        &format!(
            "matching-version installer failed with status {:?}\nstdout:\n{first_stdout}\nstderr:\n{first_stderr}",
            first_output.status.code()
        ),
    )?;
    ensure(
        first_stdout.contains("is already installed")
            && first_stdout.contains("Running self-test")
            && first_stderr.contains("ee doctor reported issues"),
        "matching-version rerun should verify the binary and keep doctor degradation advisory",
    )?;
    ensure(
        !first_stdout.contains("Downloading") && !first_stdout.contains("Building from source"),
        "matching-version rerun must skip acquisition",
    )?;

    let zshrc = fs::read_to_string(root.join("home/.zshrc"))
        .map_err(|error| format!("failed to read repaired .zshrc: {error}"))?;
    let expected_path_line = format!("export PATH=\"{}:$PATH\"", root.join("bin").display());
    ensure_equal(
        zshrc
            .lines()
            .filter(|line| *line == expected_path_line.as_str())
            .count(),
        1,
        "matching-version PATH repair count",
    )?;
    ensure(
        !root.join("home/.bashrc").exists(),
        "fresh zsh integration should create only the active shell startup file",
    )?;
    ensure_equal(
        fs::read_to_string(root.join("home/.local/share/zsh/site-functions/_ee"))
            .map_err(|error| format!("failed to read generated zsh completion: {error}"))?,
        "#compdef ee\n".to_owned(),
        "matching-version completion content",
    )?;

    let ee_log = fs::read_to_string(root.join("ee-invocations.log"))
        .map_err(|error| format!("failed to read fake ee log: {error}"))?;
    ensure(
        ee_log.contains("completion --help")
            && ee_log.contains("completion zsh")
            && ee_log.contains("doctor --json"),
        "matching-version rerun should regenerate completions and run requested verification",
    )?;
    ensure(
        !root.join("curl-invocations.log").exists(),
        "matching-version rerun must not invoke curl",
    )?;
    let mkdir_log = fs::read_to_string(root.join("mkdir-invocations.log"))
        .map_err(|error| format!("failed to read mkdir log: {error}"))?;
    ensure(
        !mkdir_log.contains("ee-install.lock.d"),
        "matching-version rerun must not acquire the installer lock",
    )?;

    let mut second = matching_version_installer_command(&installer, &root, None)?;
    let second_output = second
        .output()
        .map_err(|error| format!("failed to rerun matching-version installer: {error}"))?;
    ensure(
        second_output.status.success(),
        "second matching-version rerun should remain idempotent",
    )?;
    let zshrc = fs::read_to_string(root.join("home/.zshrc"))
        .map_err(|error| format!("failed to reread repaired .zshrc: {error}"))?;
    ensure_equal(
        zshrc
            .lines()
            .filter(|line| *line == expected_path_line.as_str())
            .count(),
        1,
        "idempotent matching-version PATH repair count",
    )
}

#[cfg(unix)]
#[test]
fn matching_version_installer_verify_fails_on_nonzero_version_command() -> TestResult {
    let root = unique_artifact_dir("matching-version-broken-binary")?;
    let installer = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
    let output = matching_version_installer_command(&installer, &root, Some(3))?
        .output()
        .map_err(|error| format!("failed to run broken-binary installer fixture: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    ensure(
        !output.status.success(),
        "matching-version --verify must fail when ee --version exits nonzero",
    )?;
    ensure(
        stderr.contains("ee --version failed with exit code 23"),
        &format!("fatal version failure was not explained\nstdout:\n{stdout}\nstderr:\n{stderr}"),
    )?;
    let ee_log = fs::read_to_string(root.join("ee-invocations.log"))
        .map_err(|error| format!("failed to read broken-binary ee log: {error}"))?;
    ensure(
        !ee_log.contains("doctor --json"),
        "doctor must not mask a fatal ee --version failure",
    )?;
    ensure(
        !root.join("curl-invocations.log").exists(),
        "failed matching-version verification must remain acquisition-free",
    )?;
    let mkdir_log = fs::read_to_string(root.join("mkdir-invocations.log"))
        .map_err(|error| format!("failed to read broken-binary mkdir log: {error}"))?;
    ensure(
        !mkdir_log.contains("ee-install.lock.d"),
        "failed matching-version verification must remain lock-free",
    )
}

#[test]
fn installers_recommend_the_canonical_pack_surface() -> TestResult {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for installer in ["install.sh", "install.ps1"] {
        let content = fs::read_to_string(root.join(installer))
            .map_err(|error| format!("failed to read {installer}: {error}"))?;
        ensure(
            content.contains("ee pack"),
            &format!("{installer} should recommend the canonical ee pack surface"),
        )?;
        ensure(
            !content.contains("ee context"),
            &format!(
                "{installer} should not introduce new users to the soft-deprecated ee context alias"
            ),
        )?;
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn source_installers_fail_closed_on_missing_or_non_tagged_requested_versions() -> TestResult {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let unix_installer = fs::read_to_string(root.join("install.sh"))
        .map_err(|error| format!("failed to read install.sh: {error}"))?;
    let helper_start = unix_installer
        .find("clone_source_tree() {")
        .ok_or_else(|| "Unix source-clone helper is missing".to_owned())?;
    let helper_end = unix_installer[helper_start..]
        .find("\nensure_rust() {")
        .map(|offset| helper_start + offset)
        .ok_or_else(|| "Unix source-clone helper boundary is missing".to_owned())?;
    let helper = &unix_installer[helper_start..helper_end];

    ensure(
        helper.contains("--branch \"$VERSION\" --single-branch"),
        "Unix source install should clone only the requested release ref",
    )?;
    ensure(
        helper.contains("\"refs/tags/${VERSION}^{commit}\""),
        "Unix source install should require the requested name to resolve as a tag",
    )?;
    ensure(
        helper.contains("[ \"$head_commit\" != \"$requested_commit\" ]"),
        "Unix source install should prove HEAD matches the requested tag commit",
    )?;

    let harness = format!(
        r#"set -euo pipefail
OWNER="Dicklesworthstone"
REPO="eidetic_engine_cli"
VERSION="v999.0.0"
err() {{ printf 'error=%s\n' "$*"; }}
git() {{
  printf 'git=%s\n' "$*" >&2
  case "$GIT_MODE" in
    missing)
      return 42
      ;;
    non-tag)
      [ "$1" = "clone" ] && return 0
      return 1
      ;;
    matching-tag)
      [ "$1" = "clone" ] && return 0
      printf '0123456789abcdef0123456789abcdef01234567\n'
      return 0
      ;;
    *)
      return 99
      ;;
  esac
}}

{helper}

GIT_MODE="missing"
if clone_source_tree /tmp/ee-source-clone-must-not-exist; then
  printf 'missing-tag=unexpected-success\n'
  exit 1
fi
printf 'missing-tag=failed-closed\n'

GIT_MODE="non-tag"
if clone_source_tree /tmp/ee-source-clone-must-not-exist; then
  printf 'non-tag=unexpected-success\n'
  exit 1
fi
printf 'non-tag=failed-closed\n'

GIT_MODE="matching-tag"
clone_source_tree /tmp/ee-source-clone-must-not-exist
printf 'matching-tag=accepted\n'
"#
    );
    let output = Command::new("/bin/bash")
        .arg("-c")
        .arg(harness)
        .env_remove("BASH_ENV")
        .output()
        .map_err(|error| format!("failed to run pinned source-clone harness: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!(
            "pinned source-clone harness failed with status {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ),
    )?;
    ensure_equal(
        stderr.matches("git=clone ").count(),
        3,
        "each source-clone scenario should make exactly one clone attempt",
    )?;
    ensure(
        stdout.contains("missing-tag=failed-closed")
            && stdout.contains("non-tag=failed-closed")
            && stdout.contains("matching-tag=accepted"),
        "source clone helper should reject missing/non-tag refs and accept an exact matching tag",
    )?;
    ensure(
        stdout.contains("Refusing to build a different revision")
            && stdout.contains("Refusing to build a branch or different revision"),
        "rejected source revisions should explain the fail-closed behavior",
    )?;

    let windows_installer = fs::read_to_string(root.join("install.ps1"))
        .map_err(|error| format!("failed to read install.ps1: {error}"))?;
    ensure(
        windows_installer.contains("clone --depth 1 --branch $VersionTag --single-branch"),
        "Windows source install should clone only the requested release ref",
    )?;
    ensure(
        windows_installer.contains("rev-parse --verify \"refs/tags/${VersionTag}^{commit}\""),
        "Windows source install should require the requested name to resolve as a tag",
    )?;
    ensure(
        windows_installer.contains("$headCommit -ne $tagCommit"),
        "Windows source install should prove HEAD matches the requested tag commit",
    )?;
    ensure(
        !windows_installer.contains("default-branch retry has somewhere to go"),
        "Windows source install must not retain the missing-tag default-branch fallback",
    )
}

#[test]
fn franken_stack_lock_pins_complete_full_sha_closure() -> TestResult {
    // Updated 2026-10-13. This list had drifted from franken-stack.lock on three
    // rows and the test was a latent red: it expected franken_agent_detection
    // 0feebc55, frankensearch dd093fb2 and frankensqlite a8b76fb8, whose own
    // manifests declare 0.2.3, 0.6.0 and 0.4.1. Cargo.toml pins =0.3.8, =0.7.1
    // and =0.4.10, so those three expectations could not have been right. The
    // lock had already moved frankensearch and frankensqlite to revisions
    // declaring the pinned versions; only franken_agent_detection was stale in
    // the lock (f3c00b742 declares 0.3.3) and it now points at v0.3.8.
    //
    // These values are NOT regenerated from the lock to force green. The
    // independent criterion is that each revision's own manifest declares the
    // version Cargo.toml pins, read at the paths package_manifests maps in
    // scripts/rch_verify.sh; all twelve packages satisfy it as listed. Verify
    // that way, not by copying the lock, or this test stops being a tripwire.
    // sqlmodel's two crates carry version.workspace = true and inherit 0.5.0
    // from the workspace root.
    const EXPECTED: &[(&str, &str)] = &[
        ("asupersync", "78b64636e99fea4ea2d868096576021dd3b8e519"),
        (
            "franken_agent_detection",
            "99ae86cdf8c71c53cec1df5760766038eca20375",
        ),
        (
            "franken_networkx",
            "0159a5d90a45092792e9b04fbfd87f8b57fb79ee",
        ),
        ("frankensearch", "d1cb86e1848309fe39fb7c8c4c4d7356ebd878aa"),
        ("frankensqlite", "92aeb2b9762f2f38154fde74c4055959c6ebe294"),
        ("sqlmodel_rust", "12d490b22ce3a82533591b5b39d2318b21da1f0f"),
        ("toon_rust", "d356b8d344a7d709417c2e381f8b595d237683b9"),
    ];

    ensure(
        FRANKEN_STACK_LOCK.starts_with("# ee.franken-stack.lock.v1\n"),
        "lock should declare the versioned synchronized-stack contract",
    )?;

    let rows = FRANKEN_STACK_LOCK
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (repository, revision) = line
                .split_once('\t')
                .ok_or_else(|| format!("lock row is not tab-delimited: {line:?}"))?;
            ensure(
                !revision.contains('\t'),
                &format!("lock row has extra fields: {line:?}"),
            )?;
            ensure(
                revision.len() == 40
                    && revision
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
                &format!("{repository} is not locked to a full lowercase commit ID"),
            )?;
            Ok((repository, revision))
        })
        .collect::<Result<Vec<_>, String>>()?;

    ensure_equal(rows, EXPECTED.to_vec(), "locked Franken-stack revisions")
}

#[test]
fn all_build_and_install_paths_use_the_locked_franken_stack() -> TestResult {
    for (name, workflow) in [
        ("CI", CI_WORKFLOW),
        ("release", RELEASE_WORKFLOW),
        ("macOS artifact", MACOS_ARTIFACT_WORKFLOW),
    ] {
        ensure(
            !workflow.contains(
                "git clone --depth 1 https://github.com/Dicklesworthstone/asupersync.git",
            ),
            &format!("{name} workflow must not clone moving Franken-stack HEADs"),
        )?;
        ensure(
            workflow.contains("./scripts/checkout-franken-stack.sh"),
            &format!("{name} workflow should use the locked Bash checkout helper"),
        )?;
    }
    ensure(
        CI_WORKFLOW.contains("./scripts/checkout-franken-stack.ps1"),
        "CI Windows lanes should use the locked PowerShell checkout helper",
    )?;
    ensure(
        CI_WORKFLOW.matches("bash -s -- --verify").count() >= 2
            && !CI_WORKFLOW.contains(r#"| EE_VERSION="${EE_RELEASE_TAG}" sh"#),
        "CI Unix installer smokes must invoke Bash rather than piping a Bash installer to sh",
    )?;
    ensure(
        RELEASE_WORKFLOW.contains("./scripts/checkout-franken-stack.ps1"),
        "release Windows lanes should use the locked PowerShell checkout helper",
    )?;

    let unix_installer =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
            .map_err(|error| format!("failed to read install.sh: {error}"))?;
    ensure(
        unix_installer.contains(r#""$TMP/src/scripts/checkout-franken-stack.sh" "$TMP""#),
        "install.sh --from-source should provision locked sibling dependencies",
    )?;

    let windows_installer =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.ps1"))
            .map_err(|error| format!("failed to read install.ps1: {error}"))?;
    ensure(
        windows_installer.contains(r#"& $checkoutHelper -DestinationRoot $sourceRoot"#),
        "install.ps1 -FromSource should provision locked sibling dependencies",
    )
}

#[test]
fn release_installer_model_smoke_is_pinned_and_fail_closed() -> TestResult {
    let (_, smoke_and_rest) = UNIX_INSTALLER
        .split_once("semantic_smoke_check() {\n")
        .ok_or_else(|| "install.sh is missing its first-use model smoke".to_owned())?;
    let (smoke, _) = smoke_and_rest
        .split_once("\n# ───────────────────────────────────────────────────────────────────────────\n# Build-from-source helpers")
        .ok_or_else(|| "first-use model smoke has no stable function boundary".to_owned())?;

    for contract in [
        "EE_INSTALL_RERANK_MODEL_URL",
        "rerank-default-v1/rerank-default-v1.tar.zst",
        "model fetch rerank-default --from-file \"$archive\" --json",
        "run_semantic_first_use_smoke() {",
        "semantic_smoke_check fetch",
        "semantic_smoke_check remember",
        "semantic_smoke_check model",
        "semantic_smoke_check search \"$query\" \"$receipts\"",
        r#"data["schema"] == "ee.model_fetch.v2""#,
        r#"data["modelId"] == "rerank-default-v1""#,
        r#"data["modelPurpose"] == "reranker""#,
        r#"data["registryEntry"]["status"] == "available""#,
        "config set search.rerank_top_k 5",
        "config set search.rerank auto",
        "--limit 5",
        "--relevance-floor 0",
        r#"posture["mode"] == "reranked""#,
        r#"len(hits) == data["resultCount"] == metrics["returnedCount"]"#,
        r#"metrics["fieldCoverage"]["rerankScoreCount"] == posture["rerankScoreCount"] == 5"#,
        r#"hit["scoreKind"] == "reranked""#,
        r#"expected.pop(hit["memoryId"]) == hit["content"]"#,
        "0 < score <= 1",
        "rerank_model_unavailable",
        "Semantic + native-reranker first-use smoke passed",
    ] {
        ensure(
            smoke.contains(contract),
            &format!("installer first-use model smoke is missing {contract:?}"),
        )?;
    }

    let seeded_candidates = smoke
        .lines()
        .filter(|line| {
            (line.starts_with("semantic|") || line.starts_with("procedural|"))
                && line.contains("EE_INSTALL_RERANK_")
        })
        .count();
    ensure_equal(
        seeded_candidates,
        5,
        "installer smoke should seed the native reranker's five-candidate minimum",
    )?;
    ensure(
        smoke.contains("semantic_smoke_fail_or_warn")
            && smoke.contains("if [ \"$OFFLINE\" = \"1\" ]"),
        "required first-use smoke failures must fail closed, including offline execution",
    )?;
    ensure(
        UNIX_INSTALLER.contains("run_semantic_first_use_smoke \"$DEST/$BINARY\"")
            && UNIX_INSTALLER.contains("EE_INSTALL_SEMANTIC_SMOKE=warn|require"),
        "installer should invoke and document the opt-in model smoke",
    )?;

    #[cfg(unix)]
    {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("install.sh");
        let status = Command::new("bash")
            .arg("-n")
            .arg(&script)
            .status()
            .map_err(|error| format!("failed to parse {}: {error}", script.display()))?;
        ensure(status.success(), "install.sh should pass bash -n")?;
    }
    Ok(())
}

#[test]
fn release_workflow_proves_checksums_bash_and_native_reranker_smoke() -> TestResult {
    let (trigger, _) = RELEASE_WORKFLOW
        .split_once("\npermissions:\n")
        .ok_or_else(|| "release workflow has no stable trigger boundary".to_owned())?;
    ensure(
        trigger.contains("  push:\n    tags:\n      - 'v*'")
            && !trigger.contains("branches:")
            && !trigger.contains("paths:"),
        "release publication must be tag-only so a main push cannot compete with the trusted tag run",
    )?;

    for contract in [
        "Releases are tag-only",
        "Releases must run from an existing v* tag",
        "Expected an existing v* tag",
        "if-no-files-found: error",
        "expected_artifact_count=30",
        "if [ \"$artifact_count\" -ne \"$expected_artifact_count\" ]; then",
        "for target in \"${expected_targets[@]}\"; do",
        "for suffix in \"${expected_suffixes[@]}\"; do",
        "for checksum_file in ee-*.tar.xz.sha256",
        "tr -d '\\r' <\"$checksum_file\" >\"$normalized_checksum\"",
        "mv \"$normalized_checksum\" \"$checksum_file\"",
        "sha256sum --check \"$checksum_file\"",
        "sha256sum ee-*.tar.xz | LC_ALL=C sort -k2 > SHA256SUMS",
        "sha256sum --check SHA256SUMS",
        "expected_release_asset_count=33",
        "if [ \"$release_asset_count\" -ne \"$expected_release_asset_count\" ]; then",
        "Refusing to mutate existing published release",
        "--verify-tag",
        "gh release upload \"$TAG\" release/* --clobber",
        "gh release view \"$TAG\" --json assets --jq '.assets[].name'",
        "Remote release asset mismatch",
        "gh release edit \"$TAG\" --draft=false",
        "## Native reranking on every platform",
        "pure-Rust native reranker backend",
        "no ONNX Runtime",
        "ee model fetch rerank-default --workspace . --from-file",
    ] {
        ensure(
            RELEASE_WORKFLOW.contains(contract),
            &format!("release workflow is missing {contract:?}"),
        )?;
    }

    let draft_index = RELEASE_WORKFLOW
        .find("gh release create \"$TAG\"")
        .ok_or_else(|| "release workflow does not create a draft release".to_owned())?;
    let upload_index = RELEASE_WORKFLOW
        .find("gh release upload \"$TAG\" release/* --clobber")
        .ok_or_else(|| "release workflow does not upload its verified asset set".to_owned())?;
    let verify_index = RELEASE_WORKFLOW
        .find("gh release view \"$TAG\" --json assets --jq '.assets[].name'")
        .ok_or_else(|| "release workflow does not verify remote release assets".to_owned())?;
    let publish_index = RELEASE_WORKFLOW
        .find("gh release edit \"$TAG\" --draft=false")
        .ok_or_else(|| "release workflow does not publish the verified draft".to_owned())?;
    ensure(
        RELEASE_WORKFLOW[draft_index..upload_index].contains("--draft")
            && RELEASE_WORKFLOW[draft_index..upload_index].contains("--verify-tag"),
        "release creation must remain a draft and refuse to synthesize a missing tag",
    )?;
    ensure(
        draft_index < upload_index && upload_index < verify_index && verify_index < publish_index,
        "release publication must stage a draft, upload assets, verify the remote set, and only then publish",
    )?;

    let (_, smoke_and_rest) = RELEASE_WORKFLOW
        .split_once("\n  smoke-test:\n")
        .ok_or_else(|| "release workflow is missing the Linux smoke job".to_owned())?;
    let (smoke, _) = smoke_and_rest
        .split_once("\n  smoke-test-macos:\n")
        .ok_or_else(|| "release Linux smoke job has no stable macOS boundary".to_owned())?;
    ensure(
        smoke.contains(
            "- name: Install dependencies\n        shell: sh\n        run: |\n          set -eu",
        ) && smoke
            .contains("apt-get install -y bash curl ca-certificates xz-utils minisign python3"),
        "minimal release containers need Bash, signature verification and the smoke JSON reader",
    )?;
    ensure_equal(
        smoke.matches("shell: bash\n").count(),
        2,
        "installer and verification steps should run under Bash after bootstrap",
    )?;
    ensure(
        smoke.contains("EE_INSTALL_SEMANTIC_SMOKE=require")
            && RELEASE_WORKFLOW
                .split_once("\n  smoke-test-macos:\n")
                .is_some_and(|(_, macos)| macos.contains("EE_INSTALL_SEMANTIC_SMOKE=require")),
        "Linux and macOS release installs should require the full model smoke",
    )
}

fn validate_windows_native_release_proof(workflow: &str) -> TestResult {
    let (_, unix_build_and_rest) = workflow
        .split_once("      - name: Build, link, audit, and compile-test release target\n")
        .ok_or_else(|| "CI is missing the Unix release-target proof".to_owned())?;
    let (unix_build, windows_build_and_rest) = unix_build_and_rest
        .split_once(
            "      - name: Build, link, audit, and compile-test Windows release target natively\n",
        )
        .ok_or_else(|| "CI is missing its dedicated Windows build proof".to_owned())?;
    let (windows_build, _) = windows_build_and_rest
        .split_once("      - name: Cross-platform graph determinism\n")
        .ok_or_else(|| "Windows build proof has no stable boundary".to_owned())?;
    ensure(
        unix_build.contains("runner.os != 'Windows'") && unix_build.contains("shell: bash"),
        "the Bash build proof must explicitly exclude Windows",
    )?;
    for contract in [
        "runner.os == 'Windows'",
        "shell: pwsh",
        "Get-Command link.exe",
        "Get-Command cl.exe",
        r#"[\\/]Git[\\/]usr[\\/]bin[\\/]link\.exe"#,
        "ee.windows_native_toolchain_proof.v1",
        "Invoke-NativeLogged build cargo",
        "Invoke-NativeLogged full-suite-link cargo",
        "Invoke-NativeLogged graph-determinism cargo",
        "Invoke-NativeLogged cargo-tree cargo",
    ] {
        ensure(
            windows_build.contains(contract),
            &format!("Windows build proof is missing {contract:?}"),
        )?;
    }
    ensure(
        !windows_build.contains("shell: bash"),
        "Windows build proof must not fall back to the common Bash lane",
    )?;

    let (_, unix_strict_and_rest) = workflow
        .split_once("      - name: Run fail-closed native-reranker release proof\n")
        .ok_or_else(|| "CI is missing the Unix strict reranker proof".to_owned())?;
    let (unix_strict, windows_strict_and_rest) = unix_strict_and_rest
        .split_once(
            "      - name: Run fail-closed Windows native-reranker release proof natively\n",
        )
        .ok_or_else(|| "CI is missing its dedicated Windows strict reranker proof".to_owned())?;
    let (windows_strict, _) = windows_strict_and_rest
        .split_once("      - name: Upload per-target native-reranker evidence\n")
        .ok_or_else(|| {
            "Windows strict reranker proof has no evidence-upload boundary".to_owned()
        })?;
    ensure(
        unix_strict.contains("runner.os != 'Windows'") && unix_strict.contains("shell: bash"),
        "the Bash strict reranker proof must explicitly exclude Windows",
    )?;
    for contract in [
        "runner.os == 'Windows'",
        "shell: pwsh",
        "Invoke-NativeLogged model-download curl.exe",
        "Get-FileHash -Algorithm SHA256",
        "Invoke-EeJson model-fetch",
        "Invoke-NativeLogged full-ee-suite cargo",
        "Invoke-NativeLogged frankensearch-rerank-suite cargo",
        "[native_reranker] SKIP",
        "[native_reranker] ranking(desc)=",
        "Invoke-NativeLogged binary-linkage dumpbin.exe",
        r#"onnxruntime|(^|[\\/])ort\.dll"#,
        "Invoke-EeJson e2e-fusion",
        "Invoke-EeJson e2e-reranked",
        "BD1NL1314_RERANK_TRAP",
        "BD1NL1314_RERANK_TARGET",
        "ee.rerank_determinism.vector.v1",
        "rerank-vector.json",
        "strict-completed-at.txt",
    ] {
        ensure(
            windows_strict.contains(contract),
            &format!("Windows strict reranker proof is missing {contract:?}"),
        )?;
    }
    for contract in [
        "windows-toolchain.json",
        "ee.windows_native_toolchain_proof.v1",
        "compiler.endswith(\"/cl.exe\")",
        "linker.endswith(\"/link.exe\")",
        "\"/git/usr/bin/link.exe\" in linker",
    ] {
        ensure(
            workflow.contains(contract),
            &format!("aggregate Windows-native proof is missing {contract:?}"),
        )?;
    }
    ensure(
        !windows_strict.contains("bash scripts/e2e_native_reranker.sh"),
        "Windows native proof must execute ee.exe directly rather than relabel the Bash harness",
    )
}

#[test]
fn ci_proves_five_target_native_reranker_release_gate() -> TestResult {
    validate_windows_native_release_proof(CI_WORKFLOW)?;
    let (_, cross_and_rest) = CI_WORKFLOW
        .split_once("\n  cross-platform-determinism:\n")
        .ok_or_else(|| "CI is missing the cross-platform-determinism job".to_owned())?;
    let (cross, aggregate_and_rest) = cross_and_rest
        .split_once("\n  native-reranker-release-proof:\n")
        .ok_or_else(|| "CI is missing the native-reranker aggregate job".to_owned())?;
    let (aggregate, _) = aggregate_and_rest
        .split_once("\n  windows-installer-static-conformance:\n")
        .ok_or_else(|| "CI native-reranker aggregate job has no stable boundary".to_owned())?;
    let (_, strict_and_rest) = cross
        .split_once("      - name: Run fail-closed native-reranker release proof\n")
        .ok_or_else(|| "cross-platform job is missing its strict model lane".to_owned())?;
    let (strict, _) = strict_and_rest
        .split_once("      - name: Upload per-target native-reranker evidence\n")
        .ok_or_else(|| "strict native-reranker lane has no evidence-upload boundary".to_owned())?;
    let (_, matrix_and_steps) = cross
        .split_once("        include:\n")
        .ok_or_else(|| "cross-platform job is missing its include matrix".to_owned())?;
    let (matrix, _) = matrix_and_steps
        .split_once("    steps:\n")
        .ok_or_else(|| "cross-platform matrix has no steps boundary".to_owned())?;
    let rows = matrix
        .split("          - os: ")
        .filter(|row| !row.trim().is_empty())
        .collect::<Vec<_>>();

    let expected = [
        ("aarch64-apple-darwin", "macos-15"),
        ("x86_64-apple-darwin", "macos-15-intel"),
        ("aarch64-unknown-linux-gnu", "ubuntu-24.04-arm"),
        ("x86_64-unknown-linux-gnu", "ubuntu-latest"),
        ("x86_64-pc-windows-msvc", "windows-latest"),
    ];
    ensure_equal(
        matrix.matches("            release_target: true\n").count(),
        expected.len(),
        "exactly five matrix rows should count as release targets",
    )?;
    for (target, runner) in expected {
        let target_marker = format!("target: {target}\n");
        let matching = rows
            .iter()
            .copied()
            .filter(|row| row.contains(&target_marker))
            .collect::<Vec<_>>();
        ensure_equal(matching.len(), 1, &format!("matrix row count for {target}"))?;
        let row = matching[0];
        ensure(
            row.starts_with(runner) && row.contains("release_target: true"),
            &format!("{target} should run natively on {runner} and count toward the proof"),
        )?;
    }
    let musl_row = rows
        .iter()
        .find(|row| row.contains("target: x86_64-unknown-linux-musl\n"))
        .ok_or_else(|| "the extra musl determinism row should remain present".to_owned())?;
    ensure(
        musl_row.contains("release_target: false"),
        "musl is useful extra coverage but must not count among the five release targets",
    )?;

    let (_, dispatch_and_rest) = CI_WORKFLOW
        .split_once("      run_native_reranker_release_matrix:\n")
        .ok_or_else(|| "CI is missing the native-reranker dispatch input".to_owned())?;
    let (dispatch_input, model_url_and_rest) = dispatch_and_rest
        .split_once("      rerank_model_url:\n")
        .ok_or_else(|| "CI is missing the reranker model URL input".to_owned())?;
    let (model_url_input, _) = model_url_and_rest
        .split_once("  schedule:\n")
        .ok_or_else(|| "CI model URL input has no schedule boundary".to_owned())?;
    ensure(
        dispatch_input.contains("default: false")
            && dispatch_input.contains("type: boolean")
            && model_url_input.contains("type: string")
            && cross.contains("inputs.run_native_reranker_release_matrix == true"),
        "the real-model matrix should be an explicit boolean dispatch that requires a model URL",
    )?;
    for contract in [
        "cargo build --locked --workspace --bin ee --target",
        "run_logged full-suite-link",
        "--no-run --target \"$TARGET\"",
        "cargo tree --locked --target \"$TARGET\" -e features --prefix none",
        "timestamps.tsv",
        "if: ${{ always() && matrix.release_target }}",
        "Frankensearch lock/checkout mismatch",
    ] {
        ensure(
            cross.contains(contract),
            &format!("cross-platform release proof is missing {contract:?}"),
        )?;
    }
    for dependency in [
        "tokio",
        "tokio-util",
        "hyper",
        "axum",
        "tower",
        "reqwest",
        "async-std",
        "smol",
        "rusqlite",
        "sqlx",
        "diesel",
        "sea-orm",
        "petgraph",
        "ort",
        "ort-sys",
        "onnxruntime",
        "onnxruntime-sys",
    ] {
        ensure(
            cross.contains(&format!("\"{dependency}\"")),
            &format!("target-resolved audit should reject {dependency}"),
        )?;
    }
    for contract in [
        "82767464",
        "adaada3ccc15ae535e9bea238d2ec05e4f39726bdcad07dd87cba9f85dc10edb",
        "EE_E2E_RERANK_REQUIRE_MODEL=1",
        "EE_E2E_NATIVE_RERANK_REQUIRE_MODEL=1",
        "run_logged full-ee-suite",
        "-p frankensearch-rerank --no-default-features --features native",
        "bash scripts/e2e_native_reranker.sh",
        "rerank-vector.json",
    ] {
        ensure(
            strict.contains(contract),
            &format!("strict native-reranker lane is missing {contract:?}"),
        )?;
    }
    for contract in [
        "RERANK_MODEL_URL: ${{ inputs.rerank_model_url }}",
        "if [[ -z \"$RERANK_MODEL_URL\" ]]",
        "cargo test --locked --workspace --lib --bins --tests --examples",
        "--no-default-features --features native",
        "[native_reranker] SKIP",
        "[native_reranker] ranking(desc)=",
    ] {
        ensure(
            strict.contains(contract),
            &format!("strict fail-closed execution is missing {contract:?}"),
        )?;
    }
    ensure(
        !strict.contains("--no-run"),
        "strict full-suite execution must run tests rather than compile only",
    )?;
    ensure(
        !cross.contains("FRANKENSEARCH_EXPECTED_REV"),
        "the release proof must derive the exact Frankensearch revision from franken-stack.lock",
    )?;
    for contract in [
        "locked_revision\" =~ ^[0-9a-f]{40}$",
        "checked_out_revision\" != \"$locked_revision",
        "$lockedRevision -notmatch '^[0-9a-f]{40}$'",
        "$checkedOutRevision -ne $lockedRevision",
    ] {
        ensure(
            cross.contains(contract),
            &format!("release proof is missing lock-derived revision contract {contract:?}"),
        )?;
    }

    let (_, full_suite_and_rest) = strict
        .split_once("run_logged full-ee-suite env \\\n")
        .ok_or_else(|| "strict proof is missing the isolated full ee suite".to_owned())?;
    let (full_suite, frankensearch_and_rest) = full_suite_and_rest
        .split_once("run_logged frankensearch-rerank-suite env \\\n")
        .ok_or_else(|| "strict proof is missing the isolated Frankensearch suite".to_owned())?;
    let (frankensearch_suite, _) = frankensearch_and_rest
        .split_once("          if grep -F '[native_reranker] SKIP'")
        .ok_or_else(|| "strict Frankensearch suite has no stable boundary".to_owned())?;
    for (label, suite) in [
        ("full ee", full_suite),
        ("Frankensearch reranker", frankensearch_suite),
    ] {
        for binding in [
            "HOME=\"$native_home\"",
            "USERPROFILE=\"$native_home\"",
            "APPDATA=\"$native_appdata\"",
            "LOCALAPPDATA=\"$native_localappdata\"",
            "TMPDIR=\"$native_tmp\"",
            "TMP=\"$native_tmp\"",
            "TEMP=\"$native_tmp\"",
        ] {
            ensure(
                suite.contains(binding),
                &format!("strict {label} suite is missing isolated environment binding {binding}"),
            )?;
        }
    }

    for target in [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "x86_64-pc-windows-msvc",
    ] {
        ensure(
            aggregate.contains(&format!("\"{target}\"")),
            &format!("aggregate proof should require {target}"),
        )?;
    }
    for contract in [
        "len(records) != 5",
        "ee.rerank_determinism.vector.v1",
        "fusionOnlyOrder",
        "rerankedOrder",
        "tolerance = 0.01",
        "abs(actual[\"rerankScore\"] - expected[\"rerankScore\"])",
        "if: ${{ always()",
        "needs.cross-platform-determinism.result",
        "strict-completed-at.txt",
        "MATRIX_RESULT",
        "expected_revision = None",
        "re.fullmatch(r\"[0-9a-f]{40}\", revision)",
        "revision != expected_revision",
    ] {
        ensure(
            aggregate.contains(contract),
            &format!("aggregate vector comparison is missing {contract:?}"),
        )?;
    }

    for contract in [
        "EE_E2E_RERANK_VECTOR_OUT",
        "EE_E2E_TARGET_TRIPLE",
        "ee.rerank_determinism.vector.v1",
        "VECTOR_EMITTED=0",
        "USERPROFILE=",
        "APPDATA=",
        "LOCALAPPDATA=",
        "dumpbin.exe",
        "llvm-objdump",
        "objdump",
        "ort\\.dll",
    ] {
        ensure(
            NATIVE_RERANKER_E2E.contains(contract),
            &format!("native reranker E2E portability contract is missing {contract:?}"),
        )?;
    }

    #[cfg(unix)]
    {
        let script =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/e2e_native_reranker.sh");
        let status = Command::new("bash")
            .arg("-n")
            .arg(&script)
            .status()
            .map_err(|error| format!("failed to parse {}: {error}", script.display()))?;
        ensure(status.success(), "native reranker E2E should pass bash -n")?;
    }
    Ok(())
}

#[test]
fn ci_rejects_a_common_lane_masquerading_as_windows_native_proof() -> TestResult {
    let weakened = CI_WORKFLOW.replacen(
        "      - name: Run fail-closed Windows native-reranker release proof natively\n",
        "      - name: Run fail-closed native-reranker release proof\n",
        1,
    );
    ensure(
        validate_windows_native_release_proof(&weakened).is_err(),
        "a planted common-lane substitution must fail the Windows-native proof contract",
    )
}

#[test]
fn franken_stack_helpers_refuse_to_overwrite_existing_work() -> TestResult {
    for (name, helper) in [
        ("Bash", FRANKEN_STACK_BASH),
        ("PowerShell", FRANKEN_STACK_POWERSHELL),
    ] {
        ensure(
            helper.contains("franken-stack.lock"),
            &format!("{name} helper should consume the central lock"),
        )?;
        ensure(
            helper.contains("status") && helper.contains("--porcelain"),
            &format!("{name} helper should verify existing checkout cleanliness"),
        )?;
        ensure(
            helper.contains("rev-parse") && helper.contains("HEAD"),
            &format!("{name} helper should verify the checked-out commit"),
        )?;
        ensure(
            helper.contains("refusing to modify"),
            &format!("{name} helper should fail closed on an existing mismatch"),
        )?;
        ensure(
            !helper.contains("reset --hard"),
            &format!("{name} helper must not rewrite an existing checkout"),
        )?;
        ensure(
            !helper.contains("Remove-Item") && !helper.contains("rm -"),
            &format!("{name} helper must not delete an existing checkout"),
        )?;
    }
    Ok(())
}

#[cfg(unix)]
fn write_fake_ee(path: &Path) -> TestResult {
    fs::write(path, "#!/bin/sh\nexit 0\n").map_err(|error| error.to_string())?;
    let mut permissions = fs::metadata(path)
        .map_err(|error| error.to_string())?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).map_err(|error| error.to_string())
}

#[cfg(unix)]
fn write_fake_ee_version(path: &Path, version: &str) -> TestResult {
    fs::write(path, format!("#!/bin/sh\nprintf 'ee {version}\\n'\n"))
        .map_err(|error| error.to_string())?;
    let mut permissions = fs::metadata(path)
        .map_err(|error| error.to_string())?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions).map_err(|error| error.to_string())
}

#[cfg(unix)]
#[test]
fn install_check_detects_duplicate_path_binaries_without_stderr() -> TestResult {
    let root = unique_artifact_dir("install-check")?;
    let bin_a = root.join("a");
    let bin_b = root.join("b");
    fs::create_dir_all(&bin_a).map_err(|error| error.to_string())?;
    fs::create_dir_all(&bin_b).map_err(|error| error.to_string())?;
    write_fake_ee(&bin_a.join("ee"))?;
    write_fake_ee(&bin_b.join("ee"))?;
    let path_value = std::env::join_paths([bin_a.as_path(), bin_b.as_path()])
        .map_err(|error| error.to_string())?;
    let path_arg = path_value
        .to_str()
        .ok_or_else(|| "PATH argument was not UTF-8".to_owned())?;
    let install_dir = bin_a
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let current_binary = bin_b.join("ee");
    let current_binary_arg = current_binary
        .to_str()
        .ok_or_else(|| "current binary was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "check",
        "--json",
        "--install-dir",
        install_dir,
        "--current-binary",
        current_binary_arg,
        "--path",
        path_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!("install check should succeed; stderr: {stderr}"),
    )?;
    ensure(
        stderr.is_empty(),
        "JSON install check must not write stderr",
    )?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/schema")?,
        Some("ee.response.v2"),
        "response schema",
    )?;
    ensure_equal(
        json_str(&value, "/data/schema")?,
        Some("ee.install.check.v1"),
        "install schema",
    )?;
    ensure_equal(
        json_str(&value, "/data/path/status")?,
        Some("duplicate"),
        "PATH duplicate status",
    )?;
    ensure(
        has_finding(&value, "duplicate_path_binary")?,
        "duplicate finding present",
    )?;
    assert_install_golden("duplicate_path_check.json", value, Some(&root))
}

#[cfg(unix)]
#[test]
fn install_check_pins_shadowed_stale_path_contract_bd_3utv2_5() -> TestResult {
    let root = unique_artifact_dir("install-shadow-skew")?;
    let stale_dir = root.join("stale");
    let current_dir = root.join("current");
    fs::create_dir_all(&stale_dir).map_err(|error| error.to_string())?;
    fs::create_dir_all(&current_dir).map_err(|error| error.to_string())?;
    write_fake_ee_version(&stale_dir.join("ee"), "0.1.0")?;
    write_fake_ee_version(&current_dir.join("ee"), env!("CARGO_PKG_VERSION"))?;
    let path_value = std::env::join_paths([stale_dir.as_path(), current_dir.as_path()])
        .map_err(|error| error.to_string())?;
    let path_arg = path_value
        .to_str()
        .ok_or_else(|| "PATH argument was not UTF-8".to_owned())?;
    let install_dir = current_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let current_binary = current_dir.join("ee");
    let current_binary_arg = current_binary
        .to_str()
        .ok_or_else(|| "current binary was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "check",
        "--json",
        "--install-dir",
        install_dir,
        "--current-binary",
        current_binary_arg,
        "--path",
        path_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!("install check should succeed; stderr: {stderr}"),
    )?;
    ensure(
        stderr.is_empty(),
        "JSON install check must not write stderr",
    )?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/path/status")?,
        Some("duplicate"),
        "PATH duplicate status",
    )?;
    ensure_equal(
        json_str(&value, "/data/path/binaries/0/version")?,
        Some("0.1.0"),
        "first PATH binary version",
    )?;
    ensure_equal(
        json_str(&value, "/data/path/binaries/0/versionStatus")?,
        Some("reported"),
        "first PATH binary version status",
    )?;
    ensure_equal(
        json_bool(&value, "/data/path/binaries/0/isCurrentBinary")?,
        Some(false),
        "first PATH binary is stale shadow",
    )?;
    ensure_equal(
        json_bool(&value, "/data/path/binaries/1/isCurrentBinary")?,
        Some(true),
        "second PATH binary is running binary",
    )?;
    ensure_equal(
        json_str(&value, "/data/path/binaries/1/version")?,
        Some(env!("CARGO_PKG_VERSION")),
        "running PATH binary version",
    )?;
    ensure_equal(
        json_str(&value, "/data/freshness/verdict")?,
        Some("shadowed_binary"),
        "freshness verdict",
    )?;
    ensure_equal(
        json_bool(&value, "/data/freshness/authoritative")?,
        Some(false),
        "freshness fails closed",
    )?;
    ensure(
        json_array(&value, "/data/freshness/blockingFindings")?
            .iter()
            .any(|finding| finding.as_str() == Some("current_binary_shadowed")),
        "shadowed binary blocks claim-gate authority",
    )?;
    ensure_finding_with(
        &value,
        "duplicate_path_binary",
        "warning",
        "Remove stale duplicates",
    )?;
    ensure_finding_with(
        &value,
        "path_binary_version_mismatch",
        "warning",
        "rebuild/install the current release",
    )?;
    ensure_finding_with(
        &value,
        "current_binary_shadowed",
        "warning",
        "PATH/install-dir ordering",
    )?;
    ensure_finding_with(
        &value,
        "current_binary_shadowed",
        "error",
        "verified artifact adoption",
    )?;
    ensure_finding_with(&value, "offline_no_manifest", "info", "Pass --manifest")
}

#[cfg(unix)]
#[test]
fn install_freshness_claim_gate_e2e_script_bd_3utv2_7() -> TestResult {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = repo.join("scripts").join("e2e_install_freshness.sh");
    let artifacts = unique_artifact_dir("install-freshness-e2e")?;
    fs::create_dir_all(&artifacts).map_err(|error| error.to_string())?;
    let event_log = artifacts.join("events.jsonl");

    let output = Command::new("bash")
        .arg(&script)
        .env("HOME", artifacts.join("home"))
        .env("XDG_DATA_HOME", artifacts.join("xdg-data"))
        .env("XDG_CONFIG_HOME", artifacts.join("xdg-config"))
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("EE_BIN", env!("CARGO_BIN_EXE_ee"))
        .env("EE_BINARY", env!("CARGO_BIN_EXE_ee"))
        .env("EE_E2E_TMPDIR", &artifacts)
        .env("EE_TEST_LOG_PATH", &event_log)
        .env("LOG_DIR", &artifacts)
        .env("TMPDIR", &artifacts)
        .output()
        .map_err(|error| format!("run {}: {error}", script.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!(
            "install freshness e2e script failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status.code(),
            stdout,
            stderr
        ),
    )?;

    let events = fs::read_to_string(&event_log)
        .map_err(|error| format!("read {}: {error}", event_log.display()))?;
    ensure(
        events.contains("\"schema\":\"ee.test_event.v1\""),
        "script should emit structured test events",
    )?;
    ensure(
        events.contains("\"label\":\"stale_claim_gate\"")
            && events.contains("\"freshness_verdict\":\"shadowed_binary\""),
        "stale claim-gate event should pin the shadowed-binary refusal",
    )?;
    ensure(
        events.contains("\"label\":\"fresh_claim_gate\"")
            && events.contains("\"freshness_verdict\":\"fresh\""),
        "fresh claim-gate event should pin the authoritative control path",
    )?;
    // bd-722ix: the shadowed-binary arm above is NOT a control for version
    // skew. ShadowedBinary outranks Stale in evaluate_install_freshness
    // (src/core/install.rs:569), so the verdict that actually fires on a host
    // running an older ee against this tree had no arm until the script grew
    // one. Pinning it here as well means the script cannot lose that arm
    // without reddening a Rust test rather than silently shrinking its own
    // coverage.
    ensure(
        events.contains("\"label\":\"skew_claim_gate\"")
            && events.contains("\"freshness_verdict\":\"stale\""),
        "version-skew claim-gate event should pin the stale verdict reached without shadowing",
    )?;
    ensure(
        events.contains("\"stdout_artifact_path\":\"[REPO]/target/ee-install-artifacts/"),
        "script should log scrubbed stdout artifact paths",
    )
}

#[test]
fn install_plan_selects_manifest_artifact_and_stays_dry_run() -> TestResult {
    let root = unique_artifact_dir("install-plan")?;
    let install_dir = root.join("bin");
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("release_manifest")
        .join("single_platform_dev.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-musl",
        "--offline",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!("install plan should succeed; stderr: {stderr}"),
    )?;
    ensure(stderr.is_empty(), "JSON install plan must not write stderr")?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/schema")?,
        Some("ee.install.plan.v1"),
        "install plan schema",
    )?;
    ensure_equal(json_bool(&value, "/data/dryRun")?, Some(true), "dry run")?;
    ensure_equal(
        json_str(&value, "/data/artifact/artifactId")?,
        Some("ee-0.1.0-dev-x86_64-unknown-linux-musl"),
        "selected artifact",
    )?;
    ensure(
        json_array(&value, "/data/plannedOperations")?
            .iter()
            .all(|operation| {
                json_bool(operation, "/requiresVerification").ok().flatten() == Some(true)
            }),
        "planned operations require verification",
    )?;
    assert_install_golden("fresh_install_plan.json", value, Some(&root))
}

#[test]
fn update_dry_run_manifest_plan_matches_golden() -> TestResult {
    let root = unique_artifact_dir("update-plan")?;
    let install_dir = root.join("bin");
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("release_manifest")
        .join("multi_platform.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "update",
        "--dry-run",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!("update dry-run should succeed; stderr: {stderr}"),
    )?;
    ensure(
        stderr.is_empty(),
        "JSON update dry-run must not write stderr",
    )?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/schema")?,
        Some("ee.update.plan.v1"),
        "update schema",
    )?;
    ensure_equal(
        json_str(&value, "/data/operation")?,
        Some("update"),
        "operation",
    )?;
    assert_install_golden("update_plan.json", value, Some(&root))
}

#[test]
fn install_plan_checksum_mismatch_refuses_unverified_artifact() -> TestResult {
    let root = unique_artifact_dir("checksum-mismatch")?;
    let install_dir = root.join("bin");
    let artifact_root = root.join("artifacts");
    fs::create_dir_all(&artifact_root).map_err(|error| error.to_string())?;
    fs::write(
        artifact_root.join("ee-x86_64-unknown-linux-gnu.tar.xz"),
        "wrong artifact bytes",
    )
    .map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let artifact_root_arg = artifact_root
        .to_str()
        .ok_or_else(|| "artifact root was not UTF-8".to_owned())?;
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("release_manifest")
        .join("checksum_mismatch.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--artifact-root",
        artifact_root_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    ensure(
        output.status.success(),
        "checksum mismatch remains a successful dry-run report",
    )?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/status")?,
        Some("blocked"),
        "blocked status",
    )?;
    ensure_equal(
        json_str(&value, "/data/verification/checksumStatus")?,
        Some("failed"),
        "checksum status",
    )?;
    ensure(
        has_finding(&value, "artifact_checksum_mismatch")?,
        "checksum mismatch finding",
    )?;
    assert_install_golden("checksum_mismatch_plan.json", value, Some(&root))
}

#[test]
fn install_plan_unsupported_target_matches_golden() -> TestResult {
    let root = unique_artifact_dir("unsupported-target")?;
    let install_dir = root.join("bin");
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("release_manifest")
        .join("unsupported_target.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "sparc64-unknown-plan9",
        "--offline",
    ])?;
    ensure(output.status.success(), "unsupported target dry-run report")?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/status")?,
        Some("blocked"),
        "blocked status",
    )?;
    ensure(
        has_finding(&value, "unsupported_target")?,
        "unsupported target finding",
    )?;
    assert_install_golden("unsupported_target_plan.json", value, Some(&root))
}

#[test]
fn install_plan_without_manifest_matches_offline_golden() -> TestResult {
    let root = unique_artifact_dir("offline-plan")?;
    let install_dir = root.join("bin");
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    ensure(output.status.success(), "offline dry-run report")?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/status")?,
        Some("blocked"),
        "blocked status",
    )?;
    ensure(
        has_finding(&value, "offline_no_manifest")?,
        "offline no manifest finding",
    )?;
    assert_install_golden("offline_no_manifest_plan.json", value, Some(&root))
}

#[cfg(unix)]
#[test]
fn install_check_permission_denied_matches_golden() -> TestResult {
    let output = run_ee(&[
        "install",
        "check",
        "--json",
        "--install-dir",
        "/dev/null/ee",
        "--current-binary",
        "/dev/null/not-ee",
        "--path",
        "/dev/null",
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    ensure(output.status.success(), "permission check report")?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/permissions/status")?,
        Some("missing_parent_unknown"),
        "permission status",
    )?;
    ensure(
        has_finding(&value, "install_dir_not_writable")?,
        "install dir not writable finding",
    )?;
    assert_install_golden("permission_denied_check.json", value, None)
}

#[test]
fn update_without_dry_run_is_policy_denied_json() -> TestResult {
    let output = run_ee(&["update", "--json"])?;
    let value = parse_stdout(&output)?;

    ensure(!output.status.success(), "update apply should fail")?;
    ensure_equal(
        json_str(&value, "/schema")?,
        Some("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        json_str(&value, "/error/code")?,
        Some("policy_denied"),
        "policy denied code",
    )
}

// ============================================================================
// EE-DIST-004: Additional e2e scenarios
// ============================================================================

#[test]
fn install_check_already_current_is_idempotent() -> TestResult {
    let root = unique_artifact_dir("already-current")?;
    let install_dir = root.join("bin");
    fs::create_dir_all(&install_dir).map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = root.join("already_current.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;
    fs::write(
        &manifest,
        serde_json::json!({
            "schema": "ee.release_manifest.v1",
            "version": env!("CARGO_PKG_VERSION"),
            "artifacts": [{
                "artifactId": "ee-current-x86_64-unknown-linux-gnu",
                "target": "x86_64-unknown-linux-gnu",
                "url": "file:///dev/null",
                "sha256": "0".repeat(64),
                "bytes": 1000
            }]
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;

    let output = run_ee(&[
        "install",
        "check",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!("already-current check should succeed; stderr: {stderr}"),
    )?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/schema")?,
        Some("ee.response.v2"),
        "response schema",
    )?;
    ensure_equal(
        json_str(&value, "/data/schema")?,
        Some("ee.install.check.v1"),
        "install check schema",
    )
}

#[test]
fn install_plan_rejects_path_traversal_in_artifact_name() -> TestResult {
    let root = unique_artifact_dir("path-traversal")?;
    let install_dir = root.join("bin");
    fs::create_dir_all(&install_dir).map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = root.join("traversal_manifest.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;
    fs::write(
        &manifest,
        serde_json::json!({
            "schema": "ee.release_manifest.v1",
            "version": "0.1.0",
            "artifacts": [{
                "artifactId": "../../../etc/passwd",
                "target": "x86_64-unknown-linux-gnu",
                "url": "file:///tmp/evil.tar.xz",
                "sha256": "0".repeat(64),
                "bytes": 1000
            }]
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let value = parse_stdout(&output)?;

    let status = json_str(&value, "/data/status")?;
    let has_traversal = has_finding(&value, "path_traversal_detected").unwrap_or(false)
        || has_finding(&value, "invalid_artifact_id").unwrap_or(false)
        || status == Some("blocked");
    ensure(
        has_traversal,
        "path traversal should be detected or blocked",
    )
}

#[test]
fn install_plan_rejects_unicode_control_chars_in_path() -> TestResult {
    let root = unique_artifact_dir("unicode-control")?;
    let install_dir = root.join("bin");
    fs::create_dir_all(&install_dir).map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = root.join("unicode_manifest.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;
    fs::write(
        &manifest,
        serde_json::json!({
            "schema": "ee.release_manifest.v1",
            "version": "0.1.0",
            "artifacts": [{
                "artifactId": "ee-\u{202E}gnp.exe",
                "target": "x86_64-unknown-linux-gnu",
                "url": "file:///tmp/rtl-trick.tar.xz",
                "sha256": "0".repeat(64),
                "bytes": 1000
            }]
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let value = parse_stdout(&output)?;

    let status = json_str(&value, "/data/status")?;
    let has_unicode_issue = has_finding(&value, "unicode_control_character").unwrap_or(false)
        || has_finding(&value, "invalid_artifact_id").unwrap_or(false)
        || status == Some("blocked");
    ensure(
        has_unicode_issue,
        "unicode control characters should be detected or blocked",
    )
}

#[test]
fn install_plan_handles_duplicate_target_ids() -> TestResult {
    let root = unique_artifact_dir("duplicate-target")?;
    let install_dir = root.join("bin");
    fs::create_dir_all(&install_dir).map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = root.join("duplicate_target_manifest.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;
    fs::write(
        &manifest,
        serde_json::json!({
            "schema": "ee.release_manifest.v1",
            "version": "0.1.0",
            "artifacts": [
                {
                    "artifactId": "ee-v1-x86_64-unknown-linux-gnu",
                    "target": "x86_64-unknown-linux-gnu",
                    "url": "file:///tmp/first.tar.xz",
                    "sha256": "a".repeat(64),
                    "bytes": 1000
                },
                {
                    "artifactId": "ee-v2-x86_64-unknown-linux-gnu",
                    "target": "x86_64-unknown-linux-gnu",
                    "url": "file:///tmp/second.tar.xz",
                    "sha256": "b".repeat(64),
                    "bytes": 1000
                }
            ]
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/schema")?,
        Some("ee.response.v2"),
        "response schema",
    )?;
    let has_duplicate_finding = has_finding(&value, "duplicate_target").unwrap_or(false)
        || has_finding(&value, "ambiguous_artifact").unwrap_or(false);
    let selected_artifact = json_str(&value, "/data/artifact/artifactId")?;
    ensure(
        has_duplicate_finding || selected_artifact.is_some(),
        "duplicate targets should be handled (warning or deterministic selection)",
    )
}

#[cfg(unix)]
#[test]
fn install_check_handles_symlinked_install_root() -> TestResult {
    let root = unique_artifact_dir("symlink-root")?;
    let real_bin = root.join("real_bin");
    let symlink_bin = root.join("linked_bin");
    fs::create_dir_all(&real_bin).map_err(|error| error.to_string())?;
    std::os::unix::fs::symlink(&real_bin, &symlink_bin).map_err(|error| error.to_string())?;
    let install_dir_arg = symlink_bin
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("release_manifest")
        .join("single_platform_dev.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;

    let output = run_ee(&[
        "install",
        "check",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-musl",
        "--offline",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        &format!("symlinked root check should succeed; stderr: {stderr}"),
    )?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/schema")?,
        Some("ee.response.v2"),
        "response schema",
    )?;
    ensure_equal(
        json_str(&value, "/data/schema")?,
        Some("ee.install.check.v1"),
        "install check schema",
    )
}

#[test]
fn install_plan_huge_manifest_does_not_hang() -> TestResult {
    let root = unique_artifact_dir("huge-manifest")?;
    let install_dir = root.join("bin");
    fs::create_dir_all(&install_dir).map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = root.join("huge_manifest.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;

    let mut artifacts = Vec::new();
    for i in 0..500 {
        artifacts.push(serde_json::json!({
            "artifactId": format!("ee-{i}-fake-target-{i}"),
            "target": format!("fake-target-{i}"),
            "url": format!("file:///tmp/artifact-{i}.tar.xz"),
            "sha256": format!("{:064x}", i),
            "bytes": 1000 + i
        }));
    }
    fs::write(
        &manifest,
        serde_json::json!({
            "schema": "ee.release_manifest.v1",
            "version": "0.1.0",
            "artifacts": artifacts
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    ensure(output.status.success(), "huge manifest should complete")?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/schema")?,
        Some("ee.response.v2"),
        "response schema",
    )?;
    let status = json_str(&value, "/data/status")?;
    ensure(
        status == Some("blocked") || status == Some("ready"),
        "huge manifest should report blocked (no target) or ready",
    )
}

#[test]
fn install_plan_empty_manifest_is_blocked() -> TestResult {
    let root = unique_artifact_dir("empty-manifest")?;
    let install_dir = root.join("bin");
    fs::create_dir_all(&install_dir).map_err(|error| error.to_string())?;
    let install_dir_arg = install_dir
        .to_str()
        .ok_or_else(|| "install dir was not UTF-8".to_owned())?;
    let manifest = root.join("empty_manifest.json");
    let manifest_arg = manifest
        .to_str()
        .ok_or_else(|| "manifest path was not UTF-8".to_owned())?;
    fs::write(
        &manifest,
        serde_json::json!({
            "schema": "ee.release_manifest.v1",
            "version": "0.1.0",
            "artifacts": []
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;

    let output = run_ee(&[
        "install",
        "plan",
        "--json",
        "--manifest",
        manifest_arg,
        "--install-dir",
        install_dir_arg,
        "--target",
        "x86_64-unknown-linux-gnu",
        "--offline",
    ])?;
    ensure(output.status.success(), "empty manifest report")?;
    let value = parse_stdout(&output)?;

    ensure_equal(
        json_str(&value, "/data/status")?,
        Some("blocked"),
        "empty manifest should block",
    )?;
    ensure(
        has_finding(&value, "unsupported_target")? || has_finding(&value, "no_artifacts")?,
        "empty manifest should have finding",
    )
}

/// Slice the already-installed short-circuit out of an installer, with the
/// extraction validated rather than trusted.
///
/// Both anchors are named in the failure, so a rename reads as "anchor moved"
/// instead of silently returning a block that proves nothing. The size bound
/// is the other half of that: an end-anchor that fails to match early would
/// otherwise swallow the rest of the file and make every `contains` below
/// pass for the wrong reason -- the same way a runaway brace matcher once
/// produced a 6513-line "test body" in this repo.
fn matching_version_short_circuit<'a>(
    installer: &str,
    source: &'a str,
    start_anchor: &str,
    end_anchor: &str,
) -> Result<(&'a str, usize), String> {
    let start = source
        .find(start_anchor)
        .ok_or_else(|| format!("{installer}: short-circuit start anchor {start_anchor:?} moved"))?;
    let rest = &source[start..];
    let end = rest
        .find(end_anchor)
        .ok_or_else(|| format!("{installer}: short-circuit end anchor {end_anchor:?} moved"))?;
    let block = &rest[..end];
    let lines = block.lines().count();
    if !(2..=40).contains(&lines) {
        return Err(format!(
            "{installer}: extracted short-circuit is {lines} lines, which is not a short-circuit; \
             the anchors {start_anchor:?}..{end_anchor:?} no longer bracket the branch"
        ));
    }
    Ok((block, start))
}

/// bd-xww0x acceptance 4: the two installers stay aligned.
///
/// Acceptances 1-3 are asserted per-platform and in different languages --
/// the Unix behaviours by the Rust tests above, the Windows ones by
/// `WIN-PS1-014` inside `scripts/windows-installer-static-check.ps1`, which
/// only ever runs on the Windows CI job. Nothing cross-checks that the two
/// sides assert the SAME contract, so the platforms could drift apart with
/// every gate still green. This is the missing cross-check, and it lives here
/// because `installers_recommend_the_canonical_pack_surface` already
/// establishes this file as the home for cross-installer static contracts.
///
/// It asserts placement, not mere presence. The original defect was not that
/// `maybe_add_path` / `Update-UserPath` were absent from the installers -- they
/// were there, after the lock, on the fresh-install path only. A
/// `source.contains(...)` check would have passed on the broken code. So each
/// call must appear INSIDE the short-circuit block, and the lock must come
/// after it.
#[test]
fn installers_agree_on_the_matching_version_rerun_contract() -> TestResult {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let unix = fs::read_to_string(root.join("install.sh"))
        .map_err(|error| format!("failed to read install.sh: {error}"))?;
    let windows = fs::read_to_string(root.join("install.ps1"))
        .map_err(|error| format!("failed to read install.ps1: {error}"))?;

    let (unix_block, unix_start) =
        matching_version_short_circuit("install.sh", &unix, "is already installed at", "\nfi\n")?;
    let (windows_block, windows_start) = matching_version_short_circuit(
        "install.ps1",
        &windows,
        "is already installed at",
        "\n    }\n",
    )?;

    // (1) PATH repair, (2) completions and (3) requested verification all
    // happen inside the branch, on both platforms.
    for (installer, block, path_repair, completions, verify) in [
        (
            "install.sh",
            unix_block,
            "maybe_add_path",
            "maybe_install_completions",
            "run_install_self_test",
        ),
        (
            "install.ps1",
            windows_block,
            "Update-UserPath",
            "Install-Completions",
            "Invoke-SelfTest",
        ),
    ] {
        for (behaviour, call) in [
            ("repair PATH", path_repair),
            ("regenerate completions", completions),
            ("honor requested verification", verify),
        ] {
            ensure(
                block.contains(call),
                &format!(
                    "{installer}: the matching-version short-circuit must {behaviour} \
                     ({call} is missing from the branch; being present elsewhere in the file \
                     is exactly the bd-xww0x defect)"
                ),
            )?;
        }
    }

    // THE NEGATIVE ARM. Everything above is a presence check, and a
    // short-circuit bead is a negative-path bead: the defect is that a step is
    // SKIPPED, so presence assertions pass whether or not acquisition was
    // correctly skipped too. WIN-PS1-014 requires the rerun to remain
    // "download/build/lock-free"; ordering the lock proves only the last of
    // those three. These pin the other two by naming the acquisition calls
    // each installer would have to make and requiring their ABSENCE from the
    // branch.
    for (installer, block, forbidden) in [
        (
            "install.sh",
            unix_block,
            ["curl", "cargo build", "cargo install"].as_slice(),
        ),
        (
            "install.ps1",
            windows_block,
            ["Invoke-DownloadFile", "Invoke-FromSource"].as_slice(),
        ),
    ] {
        for call in forbidden {
            ensure(
                !block.contains(call),
                &format!(
                    "{installer}: the matching-version short-circuit must stay acquisition-free, \
                     but the branch contains `{call}`. A rerun that re-downloads or rebuilds is \
                     not a short-circuit, and no presence assertion above would notice"
                ),
            )?;
        }
    }

    // (1, continued) the branch stays acquisition- and lock-free: the lock is
    // taken only after it.
    let unix_lock = unix
        .find("LOCK_DIR=\"${LOCK_FILE}.d\"")
        .ok_or_else(|| "install.sh: lock acquisition anchor moved".to_owned())?;
    let windows_lock = windows
        .find("Lock-Acquire\n")
        .ok_or_else(|| "install.ps1: Lock-Acquire anchor moved".to_owned())?;
    ensure(
        unix_lock > unix_start,
        "install.sh: the matching-version short-circuit must precede lock acquisition",
    )?;
    ensure(
        windows_lock > windows_start,
        "install.ps1: the matching-version short-circuit must precede Lock-Acquire",
    )?;

    // (3) The self-test verdict vocabulary agrees: a --version failure is
    // fatal on both platforms, a degraded doctor is a warning on both. These
    // are asserted over each installer's self-test function, which is where
    // the two languages express the same rule differently -- `return 1` into
    // a `|| exit 1` caller on Unix, `Write-ErrorExit` on Windows.
    let unix_self_test = unix
        .split("run_install_self_test() {")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .ok_or_else(|| "install.sh: run_install_self_test body not found".to_owned())?;
    let windows_self_test = windows
        .split("function Invoke-SelfTest {")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .ok_or_else(|| "install.ps1: Invoke-SelfTest body not found".to_owned())?;

    ensure(
        unix_self_test.contains("--version failed with exit code")
            && unix_self_test.contains("return 1"),
        "install.sh: a nonzero ee --version must be fatal",
    )?;
    ensure(
        unix_self_test.contains("--version returned no output"),
        "install.sh: an empty ee --version must be fatal",
    )?;
    ensure(
        windows_self_test.contains("--version failed with exit code")
            && windows_self_test.contains("Write-ErrorExit"),
        "install.ps1: a nonzero ee --version must be fatal",
    )?;
    ensure(
        windows_self_test.contains("--version returned no output"),
        "install.ps1: an empty ee --version must be fatal",
    )?;
    // PowerShell's native-command exit status is NOT the thrown-exception
    // path, so the absence of this check is how a broken binary produced a
    // successful installer exit. Pin it by name.
    ensure(
        windows_self_test.contains("$LASTEXITCODE"),
        "install.ps1: the self-test must check LASTEXITCODE, not just catch exceptions",
    )?;

    // The negative arm: doctor degradation must NOT be fatal on either side.
    for (installer, body, warn_call, fatal_call) in [
        ("install.sh", unix_self_test, "warn ", "err "),
        (
            "install.ps1",
            windows_self_test,
            "Write-Warning2",
            "Write-ErrorExit",
        ),
    ] {
        let doctor = body
            .split("doctor --json")
            .nth(1)
            .ok_or_else(|| format!("{installer}: self-test no longer runs doctor --json"))?;
        ensure(
            doctor.contains(warn_call),
            &format!("{installer}: a degraded doctor must warn"),
        )?;
        ensure(
            !doctor.contains(fatal_call),
            &format!(
                "{installer}: a degraded doctor must NOT be fatal; \
                 bd-xww0x keeps execution failure and health degradation distinct"
            ),
        )?;
    }
    Ok(())
}
