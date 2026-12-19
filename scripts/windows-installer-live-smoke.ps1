[CmdletBinding()]
param(
    [string] $RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path,
    [string] $Repo = "Dicklesworthstone/eidetic_engine_cli",
    [string] $Version = "latest",
    [string] $ArtifactRoot = (Join-Path ([System.IO.Path]::GetTempPath()) "ee-windows-installer-live-smoke"),
    [string] $InstallRoot = (Join-Path ([System.IO.Path]::GetTempPath()) "ee-windows-installer-live"),
    [string] $LogPath = (Join-Path ([System.IO.Path]::GetTempPath()) "ee-windows-installer-live-smoke.jsonl"),
    [switch] $ResetLog
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ResolvedTag = ""
$InstallerUrl = ""
$DownloadedInstallerHash = ""
$InstallerOutputPath = ""
$InstalledBinary = ""
$CargoPathSuppressed = $false
$enteredSandbox = $false

# Resolve caller-relative paths before running children outside the caller's workspace.
$ArtifactRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ArtifactRoot)
$InstallRoot = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallRoot)
$LogPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($LogPath)
$logDir = Split-Path -Parent $LogPath
if (-not [string]::IsNullOrWhiteSpace($logDir)) {
    New-Item -ItemType Directory -Force -Path $logDir | Out-Null
}
if ($ResetLog) {
    [System.IO.File]::WriteAllText($LogPath, "", [System.Text.Encoding]::UTF8)
}
New-Item -ItemType Directory -Force -Path $ArtifactRoot | Out-Null
New-Item -ItemType Directory -Force -Path $InstallRoot | Out-Null

$originalProcessEnv = @{}
# The published installer and the subsequent CLI calls must both use the
# sandbox, even if the caller has selected a database, index or workspace.
$inheritedOverrides = @([Environment]::GetEnvironmentVariables("Process").Keys | Where-Object {
    $_ -match '^(EE_|CASS_|XDG_)' -and $_ -notin @("EE_EMBED_MODEL_DIR", "EE_EMBED_DOWNLOAD")
})
$sandboxDirs = @("APPDATA", "LOCALAPPDATA", "TEMP", "USERPROFILE", "XDG_DATA_HOME", "XDG_CONFIG_HOME",
                 "XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR", "CARGO_HOME", "RUSTUP_HOME")
foreach ($name in $inheritedOverrides + $sandboxDirs + @("TMP", "TMPDIR", "HOME", "PATH", "NO_COLOR",
                                                        "EE_EMBED_MODEL_DIR", "EE_INSTALL_SEMANTIC_SMOKE")) {
    $originalProcessEnv[$name] = [Environment]::GetEnvironmentVariable($name, "Process")
}

function Restore-ProcessEnv {
    foreach ($entry in $originalProcessEnv.GetEnumerator()) {
        if ($null -eq $entry.Value) {
            [Environment]::SetEnvironmentVariable($entry.Key, [NullString]::Value, "Process")
        } else {
            [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, "Process")
        }
    }
}

function ConvertTo-DisplayPath {
    param([string] $Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return "" }
    $runnerTemp = [Environment]::GetEnvironmentVariable("RUNNER_TEMP", "Process")
    if (-not [string]::IsNullOrWhiteSpace($runnerTemp) -and $Path.StartsWith($runnerTemp, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $Path.Replace($runnerTemp, "[RUNNER_TEMP]")
    }
    return $Path
}

function Write-LiveSmokeEvent {
    param(
        [Parameter(Mandatory = $true)][string] $Phase,
        [Parameter(Mandatory = $true)][ValidateSet("pass", "fail")][string] $Result,
        [string] $Diagnosis = "",
        [hashtable] $Details = @{}
    )

    $event = [ordered]@{
        schema = "ee.test_event.v1"
        kind = "windows_installer_live_smoke"
        bead_id = "bd-3tprq.4"
        related_bead_ids = @("bd-3tprq.4", "bd-3tprq", "bd-1et0v.24")
        surface = "install_ps1_live_release_smoke"
        phase = $Phase
        result = $Result
        repository = $Repo
        version = $ResolvedTag
        powershell_version = $PSVersionTable.PSVersion.ToString()
        os = [System.Environment]::OSVersion.VersionString
        repo_root = ConvertTo-DisplayPath -Path $RepoRoot
        artifact_root = ConvertTo-DisplayPath -Path $ArtifactRoot
        install_root = ConvertTo-DisplayPath -Path $InstallRoot
        installed_binary = ConvertTo-DisplayPath -Path $InstalledBinary
        installer_url = $InstallerUrl
        installer_sha256 = $DownloadedInstallerHash
        installer_output_artifact = ConvertTo-DisplayPath -Path $InstallerOutputPath
        cargo_path_suppressed = $CargoPathSuppressed
        first_failure_diagnosis = $Diagnosis
        details = $Details
    }
    $event | ConvertTo-Json -Compress -Depth 8 | Add-Content -LiteralPath $LogPath -Encoding utf8
}

function Fail-Smoke {
    param([string] $Phase, [string] $Diagnosis, [hashtable] $Details = @{})
    Write-LiveSmokeEvent -Phase $Phase -Result "fail" -Diagnosis $Diagnosis -Details $Details
    throw $Diagnosis
}

function Resolve-ReleaseTag {
    if ($Version -ne "latest") {
        if ($Version.StartsWith("v")) { return $Version }
        return "v$Version"
    }

    $headers = @{ "User-Agent" = "ee-windows-installer-live-smoke" }
    if (-not [string]::IsNullOrWhiteSpace($env:GH_TOKEN)) {
        $headers["Authorization"] = "Bearer $env:GH_TOKEN"
        $headers["X-GitHub-Api-Version"] = "2022-11-28"
    }
    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -Headers $headers -TimeoutSec 60
    $tag = [string] $release.tag_name
    if ([string]::IsNullOrWhiteSpace($tag)) {
        throw "latest release response did not include tag_name"
    }
    return $tag
}

function Remove-RustFromProcessPath {
    if ([string]::IsNullOrWhiteSpace($env:PATH)) { return }
    $kept = New-Object "System.Collections.Generic.List[string]"
    foreach ($segment in ($env:PATH -split ";")) {
        if ([string]::IsNullOrWhiteSpace($segment)) { continue }
        $lower = $segment.ToLowerInvariant()
        if ($lower.Contains("\.cargo\bin") -or $lower.Contains("\.rustup") -or $lower.Contains("\cargo\bin") -or $lower.Contains("\rustup")) {
            $script:CargoPathSuppressed = $true
            continue
        }
        $kept.Add($segment) | Out-Null
    }
    $env:PATH = ($kept -join ";")
}

function Find-PowerShellHost {
    $pwsh = Get-Command "pwsh" -ErrorAction SilentlyContinue
    if ($pwsh) { return $pwsh.Source }
    $powershell = Get-Command "powershell" -ErrorAction SilentlyContinue
    if ($powershell) { return $powershell.Source }
    throw "neither pwsh nor powershell is available"
}

function Invoke-LiveSmokeJson {
    param([string]$Phase, [string]$Expected, [string[]]$Arguments)
    $stderr = Join-Path $ArtifactRoot "$Phase.stderr.txt"
    try {
        $output = @(& $InstalledBinary @Arguments --json 2> $stderr)
        $code = $LASTEXITCODE
    } catch {
        Fail-Smoke -Phase $Phase -Diagnosis "Could not run ee $Expected"
    }
    if ($code -ne 0) {
        Fail-Smoke -Phase $Phase -Diagnosis "ee $Expected exited $code" -Details @{ exit_code = $code }
    }
    try {
        $body = $output -join "`n"
        $response = $body | ConvertFrom-Json -ErrorAction Stop
        if (-not $body.TrimStart().StartsWith("{") -or $response.schema -isnot [string] -or
            $response.schema -cne "ee.response.v2" -or $response.success -isnot [bool] -or
            -not $response.success -or $null -ne $response.PSObject.Properties["error"] -or
            $response.data -isnot [pscustomobject]) { throw "invalid response" }
        $data = $response.data
        if ($Expected -ne "model status" -and ($data.command -isnot [string] -or $data.command -cne $Expected)) {
            throw "wrong command"
        }
        # Keep missing fields inside the phase's failure report under StrictMode.
        switch ($Expected) {
            "init" {
                if ($data.status -isnot [string] -or $data.status -cne "created" -or
                    $data.actionErrors -isnot [array] -or $data.actionErrors.Count) { throw "workspace creation" }
            }
            "remember" {
                if ($data.persisted -isnot [bool] -or -not $data.persisted -or
                    $data.memoryId -isnot [string] -or -not $data.memoryId) { throw "memory persistence" }
            }
            "index_rebuild" {
                if ($data.status -isnot [string] -or $data.status -cne "success" -or
                    $data.errors -isnot [array] -or $data.errors.Count -or
                    ($data.memories_indexed -isnot [int] -and $data.memories_indexed -isnot [long]) -or
                    $data.memories_indexed -ne 1) { throw "index rebuild" }
            }
            "model status" {
                $ready = $data.modelLifecycle.semanticReadiness
                if ($data.schema -isnot [string] -or $data.schema -cne "ee.model.status.v2" -or
                    $ready.state -isnot [string] -or $ready.mode -isnot [string] -or
                    $ready.selectedModelId -isnot [string] -or [string]::IsNullOrWhiteSpace($ready.selectedModelId)) {
                    throw "model status"
                }
            }
        }
        return $response
    } catch {
        Fail-Smoke -Phase $Phase -Diagnosis "ee $Expected did not return a successful JSON response"
    }
}

try {
    if ([string]::IsNullOrWhiteSpace($env:WINDIR)) {
        Fail-Smoke -Phase "preflight" -Diagnosis "windows-installer-live-smoke.ps1 must run on Windows"
    }

    if ($env:EE_EMBED_MODEL_DIR) {
        $env:EE_EMBED_MODEL_DIR = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:EE_EMBED_MODEL_DIR)
    }
    foreach ($name in $inheritedOverrides) {
        [Environment]::SetEnvironmentVariable($name, [NullString]::Value, "Process")
    }
    $sandbox = Join-Path $ArtifactRoot ("smoke-" + [guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $sandbox | Out-Null
    foreach ($name in $sandboxDirs) {
        $dir = New-Item -ItemType Directory -Path (Join-Path $sandbox $name)
        [Environment]::SetEnvironmentVariable($name, $dir.FullName, "Process")
    }
    $env:HOME = $env:USERPROFILE
    $env:TMP = $env:TEMP
    $env:TMPDIR = $env:TEMP
    $env:NO_COLOR = "1"
    Push-Location -LiteralPath $sandbox
    $enteredSandbox = $true
    Remove-RustFromProcessPath

    Write-LiveSmokeEvent -Phase "preflight" -Result "pass" -Details @{
        isolated_environment = $true
        cargo_path_suppressed = $CargoPathSuppressed
    }

    try {
        $ResolvedTag = Resolve-ReleaseTag
    } catch {
        Fail-Smoke -Phase "resolve_release" -Diagnosis "failed to resolve latest release: $($_.Exception.Message)"
    }
    Write-LiveSmokeEvent -Phase "resolve_release" -Result "pass"

    if ($Version -eq "latest" -and $ResolvedTag -ceq "v0.13.0") {
        Fail-Smoke -Phase "release_trust_policy" -Diagnosis "Historical Sigstore verification requires an explicit -Version v0.13.0; latest resolution cannot select that root."
    }
    $verifierName = if ($ResolvedTag -ceq "v0.13.0") { "cosign" } else { "minisign" }
    if (-not (Get-Command $verifierName -ErrorAction SilentlyContinue)) {
        Fail-Smoke -Phase "release_trust_policy" -Diagnosis "$verifierName must be installed before the live smoke. The smoke never opts out of signature verification."
    }
    Write-LiveSmokeEvent -Phase "release_trust_policy" -Result "pass" -Details @{
        verifier = $verifierName
        allow_unverified = $false
        release_root = if ($ResolvedTag -ceq "v0.13.0") { "historical_actions_v0130" } else { "minisign_epoch2" }
    }

    $InstallerUrl = "https://github.com/$Repo/releases/download/$ResolvedTag/install.ps1"
    $installerPath = Join-Path $ArtifactRoot "install.ps1"
    try {
        Invoke-WebRequest -Uri $InstallerUrl -UseBasicParsing -OutFile $installerPath -TimeoutSec 60 -UserAgent "ee-windows-installer-live-smoke"
        $DownloadedInstallerHash = (Get-FileHash -Path $installerPath -Algorithm SHA256).Hash.ToLowerInvariant()
    } catch {
        Fail-Smoke -Phase "download_installer" -Diagnosis "failed to download release install.ps1 with Invoke-WebRequest -OutFile: $($_.Exception.Message)"
    }
    Write-LiveSmokeEvent -Phase "download_installer" -Result "pass" -Details @{
        used_outfile = $true
    }

    $installBin = Join-Path $InstallRoot "bin"
    New-Item -ItemType Directory -Force -Path $installBin | Out-Null
    $InstalledBinary = Join-Path $installBin "ee.exe"
    $InstallerOutputPath = Join-Path $ArtifactRoot "installer-output.txt"
    $env:EE_INSTALL_SEMANTIC_SMOKE = "require"
    $psExe = Find-PowerShellHost
    # A temporary USERPROFILE cannot redirect the persistent user PATH or
    # the host's PowerShell profile. Never retry without this switch.
    $tokens = $null
    $parseErrors = $null
    $installer = [System.Management.Automation.Language.Parser]::ParseFile($installerPath, [ref]$tokens, [ref]$parseErrors)
    if ($parseErrors.Count -or $null -eq $installer.ParamBlock -or
        "NoShellIntegration" -notin @($installer.ParamBlock.Parameters | ForEach-Object { $_.Name.VariablePath.UserPath })) {
        Fail-Smoke -Phase "invoke_installer" -Diagnosis "Release installer must parse and support -NoShellIntegration for an isolated install"
    }
    $installerArgs = @(
        "-NoLogo",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        $installerPath,
        "-Version",
        $ResolvedTag,
        "-InstallDir",
        $installBin,
        "-Verify",
        "-NoConfigure",
        "-NoShellIntegration",
        "-Force"
    )
    $installerOutput = @(& $psExe @installerArgs 2>&1)
    $installerExitCode = $LASTEXITCODE
    [System.IO.File]::WriteAllLines($InstallerOutputPath, [string[]] @($installerOutput | ForEach-Object { [string] $_ }), [System.Text.Encoding]::UTF8)
    if ($installerExitCode -ne 0) {
        $tail = (@($installerOutput | Select-Object -Last 20) -join " | ")
        Fail-Smoke -Phase "invoke_installer" -Diagnosis "release installer exited $installerExitCode; tail: $tail" -Details @{
            exit_code = $installerExitCode
        }
    }
    $signatureMarker = if ($ResolvedTag -ceq "v0.13.0") {
        "Historical Sigstore signature verified: v0.13.0"
    } else {
        "Minisign signature verified (epoch2): ee-x86_64-pc-windows-msvc.tar.xz"
    }
    $installerText = $installerOutput -join "`n"
    if ($installerText.IndexOf($signatureMarker, [System.StringComparison]::Ordinal) -lt 0 -or
        $installerText -match 'skips release signature verification|skipping Sigstore signature verification') {
        Fail-Smoke -Phase "release_signature" -Diagnosis "Published installer did not report successful verification under the selected release root. Older warning-only installers cannot satisfy this smoke."
    }
    Write-LiveSmokeEvent -Phase "release_signature" -Result "pass" -Details @{
        verifier = $verifierName
        signature_verification_reported = $true
        allow_unverified = $false
    }
    Write-LiveSmokeEvent -Phase "invoke_installer" -Result "pass" -Details @{
        exit_code = $installerExitCode
        install_dir = ConvertTo-DisplayPath -Path $installBin
        verify_flag = $true
        no_configure_flag = $true
        no_shell_integration_flag = $true
    }

    if (-not (Test-Path -LiteralPath $InstalledBinary -PathType Leaf)) {
        Fail-Smoke -Phase "verify_binary_version" -Diagnosis "installed ee.exe was not found at $(ConvertTo-DisplayPath -Path $InstalledBinary)"
    }
    $expectedVersion = $ResolvedTag.TrimStart("v")
    $versionOutput = @(& $InstalledBinary --version 2>$null)
    $versionExitCode = $LASTEXITCODE
    $versionText = ($versionOutput -join "`n")
    $expectedPattern = '^\s*ee\s+v?' + [regex]::Escape($expectedVersion) + '\s*$'
    if ($versionExitCode -ne 0 -or $versionOutput.Count -ne 1 -or $versionText -cnotmatch $expectedPattern) {
        Fail-Smoke -Phase "verify_binary_version" -Diagnosis "ee --version did not report $expectedVersion; exit=$versionExitCode output=$versionText" -Details @{
            exit_code = $versionExitCode
            output = $versionText
        }
    }
    Write-LiveSmokeEvent -Phase "verify_binary_version" -Result "pass" -Details @{
        expected_version = $expectedVersion
        output = $versionText
    }

    $doctor = Invoke-LiveSmokeJson "doctor_json" "doctor" @("doctor")
    Write-LiveSmokeEvent -Phase "doctor_json" -Result "pass" -Details @{
        exit_code = 0
        schema = $doctor.schema
    }

    $semanticWorkspace = Join-Path $sandbox "semantic-first-use-workspace"
    New-Item -ItemType Directory -Path $semanticWorkspace | Out-Null
    $null = Invoke-LiveSmokeJson "semantic_first_use_init" "init" @("init", "--workspace", $semanticWorkspace)
    $null = Invoke-LiveSmokeJson "semantic_first_use_remember" "remember" @(
        "remember", "--workspace", $semanticWorkspace, "--level", "semantic", "--kind", "fact", "--tags", "install-smoke,semantic",
        "Windows live installer semantic first-use smoke memory for bundled model2vec retrieval.")
    $null = Invoke-LiveSmokeJson "semantic_first_use_rebuild" "index_rebuild" @("index", "rebuild", "--workspace", $semanticWorkspace)

    $model = Invoke-LiveSmokeJson "semantic_model_status" "model status" @("model", "status", "--workspace", $semanticWorkspace)
    $readiness = $model.data.modelLifecycle.semanticReadiness
    if ($readiness.state -cne "available" -or $readiness.mode -cne "semantic") {
        Fail-Smoke -Phase "semantic_model_status" -Diagnosis "semantic first-use smoke did not reach available/semantic readiness" -Details @{
            state = [string] $readiness.state
            mode = [string] $readiness.mode
        }
    }
    Write-LiveSmokeEvent -Phase "semantic_model_status" -Result "pass" -Details @{
        state = [string] $readiness.state
        mode = [string] $readiness.mode
        selected_model_id = [string] $readiness.selectedModelId
    }
} finally {
    try { if ($enteredSandbox) { Pop-Location } } finally { Restore-ProcessEnv }
}
