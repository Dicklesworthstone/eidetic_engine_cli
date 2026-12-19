[CmdletBinding()]
param(
    [string] $RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path,
    [string] $ArtifactRoot = (Join-Path ([System.IO.Path]::GetTempPath()) "ee-windows-installer-mocked-flow"),
    [string] $LogPath = (Join-Path ([System.IO.Path]::GetTempPath()) "ee-windows-installer-mocked-flow.jsonl"),
    [switch] $ResetLog,
    [switch] $ExtractionOnly,
    [switch] $VerificationOnly
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$installPath = Join-Path $RepoRoot "install.ps1"
$logDir = Split-Path -Parent $LogPath
if (-not [string]::IsNullOrWhiteSpace($logDir)) {
    New-Item -ItemType Directory -Force -Path $logDir | Out-Null
}
if ($ResetLog) {
    [System.IO.File]::WriteAllText($LogPath, "", [System.Text.Encoding]::UTF8)
}
New-Item -ItemType Directory -Force -Path $ArtifactRoot | Out-Null

if (-not $VerificationOnly -and [string]::IsNullOrWhiteSpace($env:WINDIR)) {
    throw "Full installer and extraction checks must run on Windows; use -VerificationOnly for portable real-signature checks."
}

$scriptHash = ""
if (Test-Path $installPath) {
    $scriptHash = (Get-FileHash -Path $installPath -Algorithm SHA256).Hash.ToLowerInvariant()
}

$failures = New-Object "System.Collections.Generic.List[string]"
$originalProcessEnv = @{}
foreach ($name in @("APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "USERPROFILE", "PATH", "PSModulePath", "EE_REQUIRE_PROVENANCE", "EE_SKIP_VERIFY", "EE_INSTALL_REQUIRE_KEYLESS", "EE_INSTALL_SEMANTIC_SMOKE", "EE_MOCK_COSIGN_LOG", "EE_MOCK_MINISIGN_LOG", "EE_MOCK_VERIFIER_EXIT", "EE_MOCK_RELEASE_TAG", "NO_COLOR")) {
    $originalProcessEnv[$name] = [Environment]::GetEnvironmentVariable($name, "Process")
}

function Set-ProcessEnv {
    param([string] $Name, [string] $Value)
    [Environment]::SetEnvironmentVariable($Name, $Value, "Process")
}

function Restore-Environment {
    foreach ($entry in $originalProcessEnv.GetEnumerator()) {
        if ($null -eq $entry.Value) {
            [Environment]::SetEnvironmentVariable($entry.Key, [NullString]::Value, "Process")
        } else {
            [Environment]::SetEnvironmentVariable($entry.Key, $entry.Value, "Process")
        }
    }
}

function Text-Contains {
    param([string] $Haystack, [string] $Needle)
    return $Haystack.IndexOf($Needle, [System.StringComparison]::OrdinalIgnoreCase) -ge 0
}

function Write-FlowEvent {
    param(
        [string]$ScenarioId,
        [ValidateSet("pass", "fail")][string]$Result,
        [int]$ExpectedExitCode,
        [int]$ActualExitCode,
        [hashtable]$MockedInputs,
        [string[]]$RequiredOutput,
        [string[]]$ForbiddenOutput,
        [bool]$ExpectedVerifierInvocation,
        [bool]$ActualVerifierInvocation,
        [string]$StdoutArtifact = "",
        [string]$FirstFailureDiagnosis = ""
    )
    [ordered]@{
        schema = "ee.test_event.v1"
        kind = "windows_installer_mocked_flow"
        bead_id = "bd-3tprq.3"
        related_bead_ids = @("bd-3tprq.3", "bd-3tprq.5")
        surface = "install_ps1_mocked_verification_flow"
        scenario_id = $ScenarioId
        result = $Result
        powershell_version = $PSVersionTable.PSVersion.ToString()
        os = [System.Environment]::OSVersion.VersionString
        script_hash = $scriptHash
        expected_exit_code = $ExpectedExitCode
        actual_exit_code = $ActualExitCode
        mocked_inputs = $MockedInputs
        required_output_markers = $RequiredOutput
        forbidden_output_markers = $ForbiddenOutput
        expected_verifier_invoked = $ExpectedVerifierInvocation
        actual_verifier_invoked = $ActualVerifierInvocation
        stdout_artifact = $StdoutArtifact
        first_failure_diagnosis = $FirstFailureDiagnosis
    } | ConvertTo-Json -Compress -Depth 8 | Add-Content -Path $LogPath -Encoding utf8
    if ($Result -eq "fail") { $failures.Add("$ScenarioId : $FirstFailureDiagnosis") | Out-Null }
}

function Find-Python {
    foreach ($candidate in @("python", "python3")) {
        $cmd = Get-Command $candidate -ErrorAction SilentlyContinue
        if ($cmd) {
            return [pscustomobject]@{ Exe = $cmd.Source; PrefixArgs = @() }
        }
    }
    $py = Get-Command "py" -ErrorAction SilentlyContinue
    if ($py) {
        return [pscustomobject]@{ Exe = $py.Source; PrefixArgs = @("-3") }
    }
    throw "python is required to serve loopback installer fixtures"
}

function Get-FreeLoopbackPort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Parse("127.0.0.1"), 0)
    try {
        $listener.Start()
        return ([System.Net.IPEndPoint] $listener.LocalEndpoint).Port
    } finally {
        $listener.Stop()
    }
}

function Start-FixtureServer {
    param([Parameter(Mandatory = $true)][string] $Root)

    $python = Find-Python
    $port = Get-FreeLoopbackPort
    $stdoutPath = Join-Path $Root "fixture-server.stdout.txt"
    $stderrPath = Join-Path $Root "fixture-server.stderr.txt"
    $serverArgs = @($python.PrefixArgs) + @("-m", "http.server", [string] $port, "--bind", "127.0.0.1", "--directory", $Root)
    $process = Start-Process -FilePath $python.Exe -ArgumentList $serverArgs -PassThru -WindowStyle Hidden -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath
    $probeUrl = "http://127.0.0.1:$port/ee-x86_64-pc-windows-msvc.tar.xz"
    for ($attempt = 0; $attempt -lt 40; $attempt++) {
        try {
            Invoke-WebRequest -Uri $probeUrl -UseBasicParsing -TimeoutSec 2 | Out-Null
            return [pscustomobject]@{ Process = $process; Port = $port; BaseUrl = "http://127.0.0.1:$port" }
        } catch {
            Start-Sleep -Milliseconds 250
        }
    }
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    throw "local fixture HTTP server did not become ready"
}

function New-BaseArtifact {
    $baseRoot = Join-Path $ArtifactRoot "base"
    $payloadRoot = Join-Path $baseRoot "payload"
    New-Item -ItemType Directory -Force -Path $payloadRoot | Out-Null
    $payloadExe = ""
    if (-not [string]::IsNullOrWhiteSpace($env:WINDIR)) {
        $whereExe = Join-Path $env:WINDIR "System32\where.exe"
        if (Test-Path $whereExe) {
            $payloadExe = $whereExe
        }
    }
    if ([string]::IsNullOrWhiteSpace($payloadExe)) {
        $payloadExe = (Get-Process -Id $PID).Path
    }
    if ([string]::IsNullOrWhiteSpace($payloadExe) -or -not (Test-Path $payloadExe)) {
        $pwsh = Get-Command "pwsh" -ErrorAction SilentlyContinue
        if (-not $pwsh) { throw "could not locate current PowerShell executable for ee.exe payload" }
        $payloadExe = $pwsh.Source
    }
    Copy-Item $payloadExe (Join-Path $payloadRoot "ee.exe") -Force

    $tarballName = "ee-x86_64-pc-windows-msvc.tar.xz"
    $tarballPath = Join-Path $baseRoot $tarballName
    $tar = Get-Command "tar" -ErrorAction SilentlyContinue
    if (-not $tar) { throw "tar is required to create installer fixture archive" }
    & $tar.Source -cJf $tarballPath -C $payloadRoot "ee.exe" | Out-Null
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $tarballPath)) {
        throw "tar failed to create $tarballName"
    }
    $checksum = (Get-FileHash -Path $tarballPath -Algorithm SHA256).Hash.ToLowerInvariant()
    return [pscustomobject]@{ TarballName = $tarballName; TarballPath = $tarballPath; Checksum = $checksum }
}

function Invoke-RealExtractionChecks {
    param([Parameter(Mandatory = $true)][pscustomobject] $BaseArtifact)

    $sevenZip = Get-Command (Join-Path $env:ProgramFiles "7-Zip\7z.exe") -ErrorAction SilentlyContinue
    if (-not $sevenZip) { $sevenZip = Get-Command 7z -ErrorAction SilentlyContinue }
    if (-not $sevenZip) { throw "actual 7-Zip is required for -ExtractionOnly" }

    # Load only the canonical extractor, never installer setup or PATH updates.
    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($installPath, [ref] $tokens, [ref] $parseErrors)
    if ($parseErrors.Count -ne 0) { throw "install.ps1 failed to parse" }
    $extractor = $ast.Find({
        param($node)
        $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq "Expand-Tarball"
    }, $true)
    if ($null -eq $extractor) { throw "install.ps1 has no Expand-Tarball function" }
    Invoke-Expression $extractor.Extent.Text
    function Write-Info { param([string] $Message) Write-Host $Message }
    function Write-ErrorExit { param([string] $Message) throw $Message }
    # Retain owned intermediates for diagnosis; cleanup is not qualified here.
    function Remove-Item {
        param([string] $LiteralPath, [string] $ErrorAction)
        Write-Host "Retained extraction intermediate: $LiteralPath"
    }
    function Write-ExtractionPass {
        param([string] $ScenarioId, [string] $BinaryHash = "", [string] $ObservedError = "")
        [ordered]@{
            schema = "ee.test_event.v1"
            kind = "windows_installer_real_extraction"
            scenario_id = $ScenarioId
            result = "pass"
            powershell_version = $PSVersionTable.PSVersion.ToString()
            script_hash = $scriptHash
            archive_sha256 = $BaseArtifact.Checksum
            payload_kind = "local_windows_executable_fixture"
            available_seven_zip = $sevenZip.Source
            binary_sha256 = $BinaryHash
            observed_error = $ObservedError
            cleanup_qualified = $false
            installer_setup_invoked = $false
        } | ConvertTo-Json -Compress | Add-Content -Path $LogPath -Encoding utf8
    }

    $savedPath = $env:PATH
    try {
        $env:PATH = Split-Path -Parent $sevenZip.Source
        if (Get-Command tar, xz -ErrorAction SilentlyContinue) {
            throw "7-Zip fallback isolation failed: tar or xz is still available"
        }
        $expectedHash = (Get-FileHash -LiteralPath (Join-Path $ArtifactRoot "base\payload\ee.exe") -Algorithm SHA256).Hash
        $validRoot = Join-Path $ArtifactRoot "real-extraction-valid"
        New-Item -ItemType Directory -Path $validRoot | Out-Null
        $validArchive = Join-Path $validRoot $BaseArtifact.TarballName
        Copy-Item -LiteralPath $BaseArtifact.TarballPath -Destination $validArchive
        $validDest = Join-Path $validRoot "extracted"
        Expand-Tarball -TarballPath $validArchive -DestDir $validDest
        $actualHash = (Get-FileHash -LiteralPath (Join-Path $validDest "ee.exe") -Algorithm SHA256).Hash
        if ($actualHash -ne $expectedHash) { throw "7-Zip extraction changed the actual payload bytes" }
        $tarName = [System.IO.Path]::GetFileNameWithoutExtension($BaseArtifact.TarballName)
        $validTar = Join-Path $validRoot $tarName
        if (-not (Test-Path -LiteralPath $validTar -PathType Leaf)) {
            throw "7-Zip did not produce the TAR named after the downloaded target archive"
        }
        Write-ExtractionPass -ScenarioId "seven_zip_actual_binary_bytes" -BinaryHash $actualHash.ToLowerInvariant()

        # A real, valid XZ stream whose payload is invalid TAR must fail stage two.
        $badTarRoot = Join-Path $ArtifactRoot "real-extraction-invalid-tar"
        New-Item -ItemType Directory -Path $badTarRoot | Out-Null
        $badTar = Join-Path $badTarRoot $tarName
        [System.IO.File]::WriteAllBytes($badTar, [byte[]] @(0, 255, 17, 128, 42, 99, 0, 1))
        $badTarArchive = Join-Path $badTarRoot $BaseArtifact.TarballName
        & $sevenZip.Source a -txz $badTarArchive $badTar | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "7-Zip failed to create the invalid-TAR control" }
        & $sevenZip.Source t $badTarArchive | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "invalid-TAR control must contain a valid XZ stream" }
        $badTarDest = Join-Path $badTarRoot "extracted"
        $observedError = ""
        try { Expand-Tarball -TarballPath $badTarArchive -DestDir $badTarDest }
        catch { $observedError = $_.Exception.Message }
        if ($observedError -notlike "xz decompression unavailable.*" -or
            (Test-Path -LiteralPath (Join-Path $badTarDest "ee.exe"))) {
            throw "invalid TAR was not rejected by the canonical extraction failure path: $observedError"
        }
        Write-ExtractionPass -ScenarioId "seven_zip_invalid_tar_rejected" -ObservedError $observedError

        # A stale valid TAR cannot turn a failed first-stage XZ extraction into success.
        $badXzRoot = Join-Path $ArtifactRoot "real-extraction-invalid-xz"
        New-Item -ItemType Directory -Path $badXzRoot | Out-Null
        $badXz = Join-Path $badXzRoot $BaseArtifact.TarballName
        [System.IO.File]::WriteAllBytes($badXz, [byte[]] @(0, 255, 17, 128, 42, 99, 0, 1))
        Copy-Item -LiteralPath $validTar -Destination (Join-Path $badXzRoot $tarName)
        $badXzDest = Join-Path $badXzRoot "extracted"
        $observedError = ""
        try { Expand-Tarball -TarballPath $badXz -DestDir $badXzDest }
        catch { $observedError = $_.Exception.Message }
        if ($observedError -notlike "xz decompression unavailable.*" -or
            (Test-Path -LiteralPath (Join-Path $badXzDest "ee.exe"))) {
            throw "invalid XZ with stale TAR was not rejected by the canonical extraction failure path: $observedError"
        }
        Write-ExtractionPass -ScenarioId "seven_zip_invalid_xz_with_stale_tar_rejected" -ObservedError $observedError

        # Exercise the real default tool order too, including GNU tar on hosts
        # where it precedes Windows bsdtar. Its errors must allow fallback.
        $env:PATH = $originalProcessEnv["PATH"]
        Get-Command tar, xz, 7z -ErrorAction SilentlyContinue | Format-Table Name, Source | Out-Host
        $defaultRoot = Join-Path $ArtifactRoot "real-extraction-default-path"
        New-Item -ItemType Directory -Path $defaultRoot | Out-Null
        $defaultArchive = Join-Path $defaultRoot $BaseArtifact.TarballName
        Copy-Item -LiteralPath $BaseArtifact.TarballPath -Destination $defaultArchive
        $defaultDest = Join-Path $defaultRoot "extracted"
        Expand-Tarball -TarballPath $defaultArchive -DestDir $defaultDest
        $defaultHash = (Get-FileHash -LiteralPath (Join-Path $defaultDest "ee.exe") -Algorithm SHA256).Hash
        if ($defaultHash -ne $expectedHash) { throw "default-PATH extraction changed the actual payload bytes" }
        Write-ExtractionPass -ScenarioId "default_path_actual_binary_bytes" -BinaryHash $defaultHash.ToLowerInvariant()
    } finally {
        $env:PATH = $savedPath
    }
    Write-Host "Windows installer actual extraction checks passed (4 scenarios). Log: $LogPath"
}

function Invoke-RealVerificationChecks {
    # Exercise the canonical verifier functions without running Main, changing
    # user PATH, executing a downloaded payload, or requiring a Windows host.
    # Only the cryptographic fixture key is substituted; the static guard checks
    # that the production installer embeds signing/minisign-epoch2.pub exactly.
    $tokens = $null
    $parseErrors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile($installPath, [ref]$tokens, [ref]$parseErrors)
    if (@($parseErrors).Count -ne 0) { throw "install.ps1 failed to parse" }
    foreach ($name in @("Test-VersionOutput", "Test-InstalledVersion", "Assert-InstallFileTarget",
                        "Read-SemanticSmokeResult", "Test-SemanticSmokeHit", "Install-ReleasePayload",
                        "Test-Sha256", "Get-ReleaseVerifier", "Get-RequiredReleaseProof", "Test-Minisign",
                        "Test-Sigstore", "Test-ReleaseSignature", "Get-ProvenanceField", "Get-ProvenanceString",
                        "Test-ProvenanceDocument", "Test-ReleaseProvenance")) {
        $definition = $ast.Find({
            param($node)
            $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name
        }, $true)
        if ($null -eq $definition) { throw "Missing canonical verification function: $name" }
        Invoke-Expression $definition.Extent.Text
    }
    foreach ($name in @("Script:MinisignPublicKey", "Script:HistoricalSigstoreTag", "Script:CosignIdentity", "Script:CosignOidcIssuer")) {
        $assignment = $ast.Find({
            param($node)
            $node -is [System.Management.Automation.Language.AssignmentStatementAst] -and
                $node.Left -is [System.Management.Automation.Language.VariableExpressionAst] -and
                $node.Left.VariablePath.UserPath -eq $name
        }, $true)
        if ($null -eq $assignment) { throw "Missing canonical trust anchor: $name" }
        Invoke-Expression $assignment.Extent.Text
    }
    function Write-Info { param([string]$Message) }
    function Write-Ok { param([string]$Message) }
    function Write-ErrorExit { param([string]$Message) throw $Message }

    if (-not (Test-VersionOutput -Lines @("ee 0.20.1") -TargetVersion "v0.20.1") -or
        -not (Test-VersionOutput -Lines @("ee 0.20.1-beta") -TargetVersion "v0.20.1-beta") -or
        -not (Test-VersionOutput -Lines @("ee 0.20.1") -TargetVersion "") -or
        (Test-VersionOutput -Lines @("ee 0.20.1", "extra") -TargetVersion "v0.20.1") -or
        (Test-VersionOutput -Lines @() -TargetVersion "v0.20.1")) {
        throw "Installer version checks must require one valid version line"
    }
    foreach ($wrong in @("tree 0.20.1", "ee 0.20.10", "ee 0.20.1-beta", "ee 0.20.1+dev")) {
        if (Test-VersionOutput -Lines @($wrong) -TargetVersion "v0.20.1") {
            throw "Installer accepted a different release: $wrong"
        }
    }

    $search = @'
{"schema":"ee.response.v2","success":true,"data":{"command":"search","status":"success","errors":[],
 "request":{"sourceMode":"semantic_only","strictSourceMode":true},"resultCount":1,
 "results":[{"memoryId":"saved","docId":"saved","source":"semantic_fast","score":0.5,"fastScore":0.5}]}}
'@
    $result = Read-SemanticSmokeResult $search "search"
    if (-not (Test-SemanticSmokeHit $result "saved") -or (Test-SemanticSmokeHit $result "other")) {
        throw "Semantic retrieval must identify the memory written by this install"
    }
    foreach ($bad in @("[$search]", $search.Replace('"success":true', '"success":false'),
                       $search.Replace('"data":', '"error":{},"data":'), $search.Replace('"search"', '"remember"'))) {
        $refused = $false
        try { Read-SemanticSmokeResult $bad "search" | Out-Null } catch { $refused = $true }
        if (-not $refused) { throw "Installer accepted an invalid search envelope" }
    }
    foreach ($bad in @($search.Replace('semantic_fast', 'lexical'), $search.Replace('strictSourceMode":true', 'strictSourceMode":false'),
                       $search.Replace('"fastScore":0.5', '"fastScore":null'), $search.Replace('resultCount":1', 'resultCount":true'))) {
        if (Test-SemanticSmokeHit (Read-SemanticSmokeResult $bad "search") "saved") {
            throw "Installer accepted inconsistent semantic retrieval evidence"
        }
    }

    $minisign = Microsoft.PowerShell.Core\Get-Command minisign -ErrorAction SilentlyContinue
    if (-not $minisign) { throw "Real minisign is required for -VerificationOnly; put minisign on PATH." }
    $runRoot = Join-Path $ArtifactRoot ("verification-" + [guid]::NewGuid().ToString("N"))
    $fixtureRoot = Join-Path $runRoot "served"
    $downloadRoot = Join-Path $runRoot "downloaded"
    New-Item -ItemType Directory -Path $fixtureRoot, $downloadRoot | Out-Null
    # Reusing a destination must never let an old executable stand in for a
    # missing archive member, or make another program's directory disposable.
    $Script:BinaryName = "ee.exe"
    $destination = Join-Path $runRoot "installed"
    $other = Join-Path $destination "unrelated"
    $payloadDir = Join-Path $runRoot "payload"
    $wrapped = Join-Path $payloadDir "wrapped"
    New-Item -ItemType Directory -Path $other, $wrapped -Force | Out-Null
    $targetExe = Join-Path $destination "ee.exe"
    $otherExe = Join-Path $other "ee.exe"
    [IO.File]::WriteAllText($targetExe, "prior")
    [IO.File]::WriteAllText($otherExe, "other")
    foreach ($layout in @("missing", "empty", "duplicate")) {
        if ($layout -eq "empty") { [IO.File]::WriteAllText((Join-Path $payloadDir "ee.exe"), "") }
        if ($layout -eq "duplicate") {
            [IO.File]::WriteAllText((Join-Path $payloadDir "ee.exe"), "one")
            [IO.File]::WriteAllText((Join-Path $wrapped "ee.exe"), "two")
        }
        $refused = $false
        try { Install-ReleasePayload $payloadDir $targetExe } catch { $refused = $_.Exception.Message -match "exactly one" }
        if (-not $refused -or [IO.File]::ReadAllText($targetExe) -cne "prior") {
            throw "A $layout payload was accepted or changed an existing installation"
        }
    }
    $single = Join-Path $runRoot "single"
    $nested = New-Item -ItemType Directory -Path (Join-Path $single "subdirectory") -Force
    [IO.File]::WriteAllText((Join-Path $nested.FullName "ee.exe"), "release")
    Install-ReleasePayload $single $targetExe
    if ([IO.File]::ReadAllText($targetExe) -cne "release" -or [IO.File]::ReadAllText($otherExe) -cne "other") {
        throw "A nested release must replace only the intended executable"
    }
    New-Item -ItemType Directory -Path (Join-Path $single "ee.exe") -ErrorAction Stop | Out-Null
    $refused = $false
    try { Install-ReleasePayload $single $targetExe } catch { $refused = $_.Exception.Message -match "exactly one" }
    if (-not $refused) { throw "A directory and a file named ee.exe are ambiguous" }

    $linked = Join-Path $destination "linked.exe"
    New-Item -ItemType HardLink -Path $linked -Target $otherExe -ErrorAction Stop | Out-Null
    foreach ($operation in @("probe", "replace")) {
        $refused = $false
        try {
            if ($operation -eq "probe") {
                $null = Test-InstalledVersion -BinaryPath $linked -TargetVersion "v0.20.1"
            } else {
                Install-ReleasePayload $nested.FullName $linked
            }
        } catch { $refused = $_.Exception.Message -match "regular file" }
        if (-not $refused -or [IO.File]::ReadAllText($otherExe) -cne "other") {
            throw "A hard-linked executable must be rejected before $operation"
        }
    }

    $secretKey = Join-Path $runRoot "fixture.key"
    $publicKey = Join-Path $runRoot "fixture.pub"
    # Match the Unix fixtures. Minisign 0.x and 1.x generate Ed25519 by
    # default and do not accept the explicit selection used in 2.x.
    $minisignVersion = & $minisign.Source -v 2>&1
    $keygen = @("-G", "-W")
    if (($minisignVersion -join " ") -notmatch '^minisign [01]\.') { $keygen += "-E" }
    & $minisign.Source @keygen -s $secretKey -p $publicKey | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Could not generate disposable Ed25519 fixture key" }
    $Script:MinisignPublicKey = @(Get-Content -LiteralPath $publicKey)[1].Trim()
    $Script:RequireHistoricalKeyless = $false
    $AllowUnverified = $false
    $RequireProvenance = $false
    $Quiet = $true
    $versionTag = "v0.20.0"
    $target = "x86_64-pc-windows-msvc"
    $archiveName = "ee-$target.tar.xz"
    $archivePath = Join-Path $downloadRoot $archiveName
    $payload = [byte[]]@(0, 255, 17, 128, 42, 99, 0, 1, 71, 83)
    [System.IO.File]::WriteAllBytes($archivePath, $payload)
    $archiveHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    $signaturePath = Join-Path $fixtureRoot "$archiveName.minisig"
    $archiveUrl = "https://fixture.invalid/$archiveName"
    $Script:PortableVerifierMissing = $false
    $Script:PortableProofMissing = $false
    $Script:PortableCosignInvocations = 0
    $Script:PortableCosignArgs = @()
    $Script:PortableCaseCount = 0

    function Get-Command {
        param([string]$Name, [string]$ErrorAction)
        if ($Script:PortableVerifierMissing -and $Name -in @("minisign", "cosign")) { return $null }
        return Microsoft.PowerShell.Core\Get-Command -Name $Name -ErrorAction SilentlyContinue
    }
    function cosign {
        param([Parameter(ValueFromRemainingArguments=$true)][string[]]$CosignArgs)
        $Script:PortableCosignInvocations++
        $Script:PortableCosignArgs = $CosignArgs
        $global:LASTEXITCODE = 0
    }
    function Invoke-DownloadFile {
        param([string]$Url, [string]$OutFile)
        if ($Script:PortableProofMissing) { throw "fixture proof unavailable" }
        $name = [System.IO.Path]::GetFileName(([Uri]$Url).AbsolutePath)
        $source = Join-Path $fixtureRoot $name
        if (-not (Test-Path -LiteralPath $source)) { throw "fixture proof missing: $name" }
        Copy-Item -LiteralPath $source -Destination $OutFile -Force
    }
    function Sign-Fixture {
        param([string]$PayloadPath, [string]$ProofPath, [string]$Comment)
        & $minisign.Source -S -W -s $secretKey -m $PayloadPath -x $ProofPath -t $Comment | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Could not sign disposable fixture" }
    }
    function Invoke-VerificationCase {
        param([string]$Name, [scriptblock]$Action, [string]$ExpectedFailure = "")
        $observed = ""
        try { & $Action | Out-Null } catch { $observed = $_.Exception.Message }
        $passed = if ($ExpectedFailure) { $observed -match $ExpectedFailure } else { -not $observed }
        $diagnosis = if ($passed) { "" } else { "Expected failure pattern '$ExpectedFailure'; observed '$observed'." }
        [ordered]@{
            schema = "ee.test_event.v1"
            kind = "windows_installer_real_verification"
            scenario_id = $Name
            result = if ($passed) { "pass" } else { "fail" }
            powershell_version = $PSVersionTable.PSVersion.ToString()
            script_hash = $scriptHash
            cryptography = "real_minisign_ed25519_disposable_fixture_key"
            installer_main_invoked = $false
            observed_error = $observed
            first_failure_diagnosis = $diagnosis
        } | ConvertTo-Json -Compress -Depth 5 | Add-Content -Path $LogPath -Encoding utf8
        $Script:PortableCaseCount++
        if (-not $passed) { $failures.Add("$Name : $diagnosis") | Out-Null }
    }

    Sign-Fixture $archivePath $signaturePath "eidetic_engine_cli $versionTag ($archiveName)"
    Invoke-VerificationCase "wrong_checksum_rejected" {
        Test-Sha256 $archivePath ("0" * 64)
    } "Checksum mismatch"
    Invoke-VerificationCase "checksum_verification_preserves_input" {
        if (-not (Test-Path -LiteralPath $archivePath)) { throw "Checksum verification deleted the input artifact" }
        Test-Sha256 $archivePath $archiveHash
    }
    Invoke-VerificationCase "valid_archive_signature" {
        if (-not (Test-ReleaseSignature $archivePath $archiveUrl $versionTag)) { throw "Valid signature was not verified" }
    }
    $Script:PortableVerifierMissing = $true
    Invoke-VerificationCase "missing_verifier_default_refuses" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "minisign not found"
    $AllowUnverified = $true
    Invoke-VerificationCase "explicit_missing_verifier_exception" {
        if (Test-ReleaseSignature $archivePath $archiveUrl $versionTag) { throw "Missing verifier was reported as verified" }
    }
    $RequireProvenance = $true
    Invoke-VerificationCase "required_provenance_never_skips_verifier" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "minisign not found"
    $RequireProvenance = $false
    $Script:PortableVerifierMissing = $false
    $Script:PortableProofMissing = $true
    Invoke-VerificationCase "optout_does_not_skip_missing_signature" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "Refusing an unverified install"
    $Script:PortableProofMissing = $false
    [System.IO.File]::WriteAllBytes($archivePath, [byte[]]@(9, 8, 7, 6))
    Invoke-VerificationCase "tampered_archive_rejected_with_optout" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "Minisign signature verification failed"
    [System.IO.File]::WriteAllBytes($archivePath, $payload)
    $AllowUnverified = $false
    Sign-Fixture $archivePath $signaturePath "eidetic_engine_cli v0.19.0 ($archiveName)"
    Invoke-VerificationCase "signed_wrong_release_tag_rejected" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "trusted comment does not match"
    Sign-Fixture $archivePath $signaturePath "eidetic_engine_cli $versionTag (another-target.tar.xz)"
    Invoke-VerificationCase "signed_wrong_artifact_name_rejected" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "trusted comment does not match"
    Sign-Fixture $archivePath $signaturePath "eidetic_engine_cli $versionTag ($archiveName)"
    $correctKey = $Script:MinisignPublicKey
    $otherSecretKey = Join-Path $runRoot "other-fixture.key"
    $otherPublicKey = Join-Path $runRoot "other-fixture.pub"
    & $minisign.Source @keygen -s $otherSecretKey -p $otherPublicKey | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Could not generate wrong-key control" }
    $Script:MinisignPublicKey = @(Get-Content -LiteralPath $otherPublicKey)[1].Trim()
    Invoke-VerificationCase "wrong_key_rejected_without_cosign_fallback" {
        Test-ReleaseSignature $archivePath $archiveUrl $versionTag
    } "Minisign signature verification failed"
    $Script:MinisignPublicKey = $correctKey
    Invoke-VerificationCase "modern_release_never_tries_historical_root" {
        if ($Script:PortableCosignInvocations -ne 0) { throw "Modern release attempted historical cosign fallback" }
    }
    [System.IO.File]::WriteAllText((Join-Path $fixtureRoot "$archiveName.sigstore.json"), "{}", [System.Text.Encoding]::UTF8)
    Invoke-VerificationCase "historical_root_exact_identity_and_log_policy" {
        if (-not (Test-ReleaseSignature $archivePath $archiveUrl "v0.13.0")) { throw "Historical path was not selected" }
        $identityIndex = [Array]::IndexOf($Script:PortableCosignArgs, "--certificate-identity")
        $issuerIndex = [Array]::IndexOf($Script:PortableCosignArgs, "--certificate-oidc-issuer")
        if ($identityIndex -lt 0 -or $Script:PortableCosignArgs[$identityIndex + 1] -cne $Script:CosignIdentity -or
            $issuerIndex -lt 0 -or $Script:PortableCosignArgs[$issuerIndex + 1] -cne $Script:CosignOidcIssuer -or
            $Script:PortableCosignArgs -notcontains "--insecure-ignore-tlog=false") {
            throw "Historical verification did not pass the exact certificate identity, issuer, and tlog requirement"
        }
    }

    $provenanceName = "ee-$target.provenance.json"
    $provenancePath = Join-Path $fixtureRoot $provenanceName
    $validProvenance = [ordered]@{
        _type = "https://in-toto.io/Statement/v1"
        predicateType = "https://slsa.dev/provenance/v1"
        subject = @([ordered]@{ name = $archiveName; digest = @{ sha256 = $archiveHash } })
        predicate = [ordered]@{
            buildDefinition = [ordered]@{
                buildType = "https://example.invalid/fixture-build/v1"
                externalParameters = @{ releaseTag = $versionTag; target = $target }
                resolvedDependencies = @(
                    @{ uri = "git+https://github.com/Dicklesworthstone/eidetic_engine_cli"; digest = @{ gitCommit = ("a" * 40) } },
                    @{ uri = "file://Cargo.lock"; digest = @{ blake3 = ("b" * 64) } }
                )
            }
            runDetails = @{ builder = @{ id = "https://example.invalid/fixture-builder" }; metadata = @{ sourceRepository = "Dicklesworthstone/eidetic_engine_cli"; sourceCommit = ("a" * 40) } }
        }
    }
    $validJson = $validProvenance | ConvertTo-Json -Depth 12
    $RequireProvenance = $true
    $mutations = @(
        @{ Name = "valid_signed_provenance"; Error = ""; Mutate = { param($doc) } },
        @{ Name = "wrong_subject_digest"; Error = "subject sha256 does not match"; Mutate = { param($doc) $doc.subject[0].digest.sha256 = "0" * 64 } },
        @{ Name = "wrong_subject_name"; Error = "subject name does not match"; Mutate = { param($doc) $doc.subject[0].name = "another-target.tar.xz" } },
        @{ Name = "multiple_subjects"; Error = "exactly one archive subject"; Mutate = { param($doc) $doc.subject = @($doc.subject[0], $doc.subject[0]) } },
        @{ Name = "wrong_provenance_release"; Error = "releaseTag does not match"; Mutate = { param($doc) $doc.predicate.buildDefinition.externalParameters.releaseTag = "v0.19.0" } },
        @{ Name = "wrong_provenance_target"; Error = "target does not match"; Mutate = { param($doc) $doc.predicate.buildDefinition.externalParameters.target = "aarch64-apple-darwin" } },
        @{ Name = "wrong_source_repository"; Error = "exactly one source git commit"; Mutate = { param($doc) $doc.predicate.buildDefinition.resolvedDependencies[0].uri = "git+https://example.invalid/unrelated" } },
        @{ Name = "malformed_source_commit"; Error = "40- or 64-character commit SHA"; Mutate = { param($doc) $doc.predicate.buildDefinition.resolvedDependencies[0].digest.gitCommit = "untrusted" } },
        @{ Name = "missing_cargo_lock"; Error = "exactly one Cargo.lock"; Mutate = { param($doc) $doc.predicate.buildDefinition.resolvedDependencies = @($doc.predicate.buildDefinition.resolvedDependencies[0]) } },
        @{ Name = "duplicate_cargo_lock"; Error = "exactly one Cargo.lock"; Mutate = { param($doc) $doc.predicate.buildDefinition.resolvedDependencies += $doc.predicate.buildDefinition.resolvedDependencies[1] } },
        @{ Name = "nonobject_dependency"; Error = "contain only objects"; Mutate = { param($doc) $doc.predicate.buildDefinition.resolvedDependencies += "not-an-object" } },
        @{ Name = "null_metadata"; Error = "metadata must be an object"; Mutate = { param($doc) $doc.predicate.runDetails.metadata = $null } },
        @{ Name = "missing_builder"; Error = "missing its builder identity"; Mutate = { param($doc) $doc.predicate.runDetails.builder.id = "" } },
        @{ Name = "mismatched_source_metadata"; Error = "metadata sourceCommit does not match"; Mutate = { param($doc) $doc.predicate.runDetails.metadata.sourceCommit = "c" * 40 } },
        @{ Name = "array_release_tag_is_not_a_string"; Error = "releaseTag does not match"; Mutate = { param($doc) $doc.predicate.buildDefinition.externalParameters.releaseTag = @($versionTag) } }
    )
    foreach ($mutation in $mutations) {
        $document = $validJson | ConvertFrom-Json
        & $mutation.Mutate $document
        [System.IO.File]::WriteAllText($provenancePath, ($document | ConvertTo-Json -Depth 12), [System.Text.Encoding]::UTF8)
        Sign-Fixture $provenancePath "$provenancePath.minisig" "eidetic_engine_cli $versionTag ($provenanceName)"
        Invoke-VerificationCase $mutation.Name {
            Test-ReleaseProvenance $archivePath $archiveUrl $versionTag $target
        } $mutation.Error
    }
    [System.IO.File]::WriteAllText($provenancePath, ("[" + $validJson + "]"), [System.Text.Encoding]::UTF8)
    Sign-Fixture $provenancePath "$provenancePath.minisig" "eidetic_engine_cli $versionTag ($provenanceName)"
    Invoke-VerificationCase "signed_root_array_is_not_statement_object" {
        Test-ReleaseProvenance $archivePath $archiveUrl $versionTag $target
    } "must be a JSON object"
    [System.IO.File]::WriteAllText($provenancePath, "{not-json", [System.Text.Encoding]::UTF8)
    Sign-Fixture $provenancePath "$provenancePath.minisig" "eidetic_engine_cli $versionTag ($provenanceName)"
    Invoke-VerificationCase "signed_malformed_json" {
        Test-ReleaseProvenance $archivePath $archiveUrl $versionTag $target
    } "not valid JSON"
    if ($failures.Count -gt 0) { throw "Real verification checks failed: $($failures -join '; ')" }
    Write-Host "Portable Windows verification checks passed ($Script:PortableCaseCount scenarios). Log: $LogPath"
}

function New-FakeCosign {
    param([Parameter(Mandatory = $true)][string] $ModuleRoot)

    $moduleDir = Join-Path $ModuleRoot "cosign"
    New-Item -ItemType Directory -Force -Path $moduleDir | Out-Null
    $modulePath = Join-Path $moduleDir "cosign.psm1"
    $manifestPath = Join-Path $moduleDir "cosign.psd1"
    $moduleContent = @'
function cosign {
    param(
        [Parameter(ValueFromRemainingArguments = $true)]
        [string[]] $CosignArgs
    )

    $logPath = [Environment]::GetEnvironmentVariable("EE_MOCK_COSIGN_LOG", "Process")
    if (-not [string]::IsNullOrWhiteSpace($logPath)) {
        [System.IO.File]::AppendAllText($logPath, (($CosignArgs -join " ") + [Environment]::NewLine), [System.Text.Encoding]::UTF8)
    }
    $global:LASTEXITCODE = 0
}

Export-ModuleMember -Function cosign
'@
    $manifestContent = @"
@{
    RootModule = 'cosign.psm1'
    ModuleVersion = '0.0.0'
    GUID = '63d89d52-94e8-474a-9c0f-cdce597c2f23'
    FunctionsToExport = @('cosign')
    CmdletsToExport = @()
    VariablesToExport = @()
    AliasesToExport = @()
}
"@
    [System.IO.File]::WriteAllText($modulePath, $moduleContent, [System.Text.Encoding]::UTF8)
    [System.IO.File]::WriteAllText($manifestPath, $manifestContent, [System.Text.Encoding]::UTF8)
}

function New-FakeMinisign {
    param([Parameter(Mandatory=$true)][string]$ModuleRoot)
    $moduleDir = Join-Path $ModuleRoot "minisign"
    New-Item -ItemType Directory -Force -Path $moduleDir | Out-Null
    $moduleContent = @'
function minisign {
    param([Parameter(ValueFromRemainingArguments=$true)][string[]]$MinisignArgs)
    $logPath = [Environment]::GetEnvironmentVariable("EE_MOCK_MINISIGN_LOG", "Process")
    [System.IO.File]::AppendAllText($logPath, (($MinisignArgs -join " ") + [Environment]::NewLine), [System.Text.Encoding]::UTF8)
    $global:LASTEXITCODE = [int]$env:EE_MOCK_VERIFIER_EXIT
    if ($global:LASTEXITCODE -ne 0) { return }
    $payloadIndex = [Array]::IndexOf($MinisignArgs, "-m")
    $keyIndex = [Array]::IndexOf($MinisignArgs, "-P")
    if ($payloadIndex -lt 0 -or $keyIndex -lt 0 -or
        $MinisignArgs[$keyIndex + 1] -cne "RWTQGPeLsnm9G7VFdFWkkcRi3wJK/PqsYxWC+oLNN74W9IjBxRU1Xu70" -or
        $MinisignArgs -notcontains "-V" -or $MinisignArgs -notcontains "-Q") {
        $global:LASTEXITCODE = 9
        return
    }
    $name = [System.IO.Path]::GetFileName($MinisignArgs[$payloadIndex + 1])
    Write-Output "eidetic_engine_cli $env:EE_MOCK_RELEASE_TAG ($name)"
}
Export-ModuleMember -Function minisign
'@
    $manifestContent = @'
@{
    RootModule = 'minisign.psm1'
    ModuleVersion = '0.0.0'
    GUID = '547c9557-915c-4420-859a-cee861af4d95'
    FunctionsToExport = @('minisign')
    CmdletsToExport = @()
    VariablesToExport = @()
    AliasesToExport = @()
}
'@
    [System.IO.File]::WriteAllText((Join-Path $moduleDir "minisign.psm1"), $moduleContent, [System.Text.Encoding]::UTF8)
    [System.IO.File]::WriteAllText((Join-Path $moduleDir "minisign.psd1"), $manifestContent, [System.Text.Encoding]::UTF8)
}

function New-ScenarioFiles {
    param([pscustomobject]$BaseArtifact, [pscustomobject]$Scenario)
    $root = Join-Path $ArtifactRoot $Scenario.Id
    New-Item -ItemType Directory -Force -Path $root | Out-Null
    Copy-Item $BaseArtifact.TarballPath (Join-Path $root $BaseArtifact.TarballName) -Force
    $extension = if ($Scenario.Version -ceq "v0.13.0") { ".sigstore.json" } else { ".minisig" }
    if ($Scenario.ProofAvailable) {
        [System.IO.File]::WriteAllText((Join-Path $root "$($BaseArtifact.TarballName)$extension"), "mock-signature", [System.Text.Encoding]::UTF8)
    }
    if ($Scenario.ProvenanceVariant) {
        $provenance = [ordered]@{
            _type = "https://in-toto.io/Statement/v1"
            predicateType = "https://slsa.dev/provenance/v1"
            subject = @(@{ name = $BaseArtifact.TarballName; digest = @{ sha256 = $BaseArtifact.Checksum } })
            predicate = @{
                buildDefinition = @{
                    buildType = "https://example.invalid/mock-build/v1"
                    externalParameters = @{ releaseTag = $Scenario.Version; target = "x86_64-pc-windows-msvc" }
                    resolvedDependencies = @(
                        @{ uri = "git+https://github.com/Dicklesworthstone/eidetic_engine_cli"; digest = @{ gitCommit = ("a" * 40) } },
                        @{ uri = "file://Cargo.lock"; digest = @{ blake3 = ("b" * 64) } }
                    )
                }
                runDetails = @{ builder = @{ id = "https://example.invalid/mock-builder" } }
            }
        }
        if ($Scenario.ProvenanceVariant -eq "bad_digest") { $provenance.subject[0].digest.sha256 = "0" * 64 }
        $provenanceName = "ee-x86_64-pc-windows-msvc.provenance.json"
        [System.IO.File]::WriteAllText((Join-Path $root $provenanceName), ($provenance | ConvertTo-Json -Depth 12), [System.Text.Encoding]::UTF8)
        [System.IO.File]::WriteAllText((Join-Path $root "$provenanceName$extension"), "mock-signature", [System.Text.Encoding]::UTF8)
    }
    return $root
}

function Invoke-MockedScenario {
    param([pscustomobject]$Scenario, [pscustomobject]$BaseArtifact)
    $scenarioRoot = New-ScenarioFiles -BaseArtifact $BaseArtifact -Scenario $Scenario
    $server = $null
    try {
        $server = Start-FixtureServer -Root $scenarioRoot
        $installRoot = Join-Path $scenarioRoot "install-root"
        $appData = Join-Path $scenarioRoot "appdata"
        $localAppData = Join-Path $scenarioRoot "localappdata"
        $userProfile = Join-Path $scenarioRoot "userprofile"
        $tempRoot = Join-Path $scenarioRoot "tmp"
        New-Item -ItemType Directory -Force -Path $installRoot, $appData, $localAppData, $userProfile, $tempRoot | Out-Null
        if ($Scenario.AgentMarker) { New-Item -ItemType Directory -Force -Path (Join-Path $userProfile ".codex") | Out-Null }
        $mockBin = Join-Path $scenarioRoot "mock-bin"
        New-Item -ItemType Directory -Force -Path $mockBin | Out-Null
        if ($Scenario.FakeVerifier -eq "minisign") { New-FakeMinisign -ModuleRoot $mockBin }
        if ($Scenario.FakeVerifier -eq "cosign") { New-FakeCosign -ModuleRoot $mockBin }
        $verifierLog = Join-Path $scenarioRoot "verifier-invocations.txt"
        $windowsPath = @(
            (Join-Path $env:WINDIR "System32"),
            $env:WINDIR,
            (Join-Path $env:WINDIR "System32\WindowsPowerShell\v1.0"),
            $PSHOME
        ) -join ";"
        Set-ProcessEnv -Name "APPDATA" -Value $appData
        Set-ProcessEnv -Name "LOCALAPPDATA" -Value $localAppData
        Set-ProcessEnv -Name "TEMP" -Value $tempRoot
        Set-ProcessEnv -Name "TMP" -Value $tempRoot
        Set-ProcessEnv -Name "USERPROFILE" -Value $userProfile
        Set-ProcessEnv -Name "PATH" -Value $windowsPath
        # Only the deliberate verifier fixture and standard PowerShell modules
        # are discoverable; installed host verifiers must not affect a scenario.
        $modulePaths = @($mockBin, (Join-Path $PSHOME "Modules"))
        Set-ProcessEnv -Name "PSModulePath" -Value ($modulePaths -join ";")
        Set-ProcessEnv -Name "NO_COLOR" -Value "1"
        Set-ProcessEnv -Name "EE_MOCK_COSIGN_LOG" -Value $verifierLog
        Set-ProcessEnv -Name "EE_MOCK_MINISIGN_LOG" -Value $verifierLog
        Set-ProcessEnv -Name "EE_MOCK_VERIFIER_EXIT" -Value ([string]$Scenario.VerifierExitCode)
        Set-ProcessEnv -Name "EE_MOCK_RELEASE_TAG" -Value $Scenario.Version
        Set-ProcessEnv -Name "EE_INSTALL_REQUIRE_KEYLESS" -Value $null
        Set-ProcessEnv -Name "EE_REQUIRE_PROVENANCE" -Value $(if ($Scenario.EnvRequireProvenance) { "1" } else { $null })
        Set-ProcessEnv -Name "EE_SKIP_VERIFY" -Value $(if ($Scenario.EnvSkipVerify) { "1" } else { $null })
        # The payload exercises acquisition only. Never run an inherited
        # model smoke or persist fixture paths in a real user profile.
        Set-ProcessEnv -Name "EE_INSTALL_SEMANTIC_SMOKE" -Value "0"

        $artifactName = if ($Scenario.ArtifactMissing) { "missing.tar.xz" } else { $BaseArtifact.TarballName }
        $artifactUrl = "$($server.BaseUrl)/$artifactName"
        $checksum = if ($Scenario.BadChecksum) { "0" * 64 } else { $BaseArtifact.Checksum }
        $childArgs = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $installPath,
            "-Version", $Scenario.Version, "-ArtifactUrl", $artifactUrl,
            "-InstallDir", $installRoot, "-Checksum", $checksum, "-Force", "-Offline", "-NoShellIntegration")
        if ($Scenario.NoVerify) { $childArgs += "-NoVerify" }
        if ($Scenario.AllowUnverified) { $childArgs += "-AllowUnverified" }
        if ($Scenario.RequireProvenanceSwitch) { $childArgs += "-RequireProvenance" }
        if ($Scenario.NoConfigure) { $childArgs += "-NoConfigure" }
        if ($Scenario.Quiet) { $childArgs += "-Quiet" }
        $powerShellExe = (Get-Process -Id $PID).Path
        $outputObjects = & $powerShellExe @childArgs *>&1
        $exitCode = $LASTEXITCODE
        $outputText = ($outputObjects | Out-String)
        $stdoutPath = Join-Path $scenarioRoot "installer-output.txt"
        [System.IO.File]::WriteAllText($stdoutPath, $outputText, [System.Text.Encoding]::UTF8)

        $diagnostics = New-Object "System.Collections.Generic.List[string]"
        if ($exitCode -ne $Scenario.ExpectedExitCode) { $diagnostics.Add("expected exit $($Scenario.ExpectedExitCode), got $exitCode") | Out-Null }
        foreach ($marker in $Scenario.RequiredOutput) {
            if (-not (Text-Contains $outputText $marker)) { $diagnostics.Add("missing output marker: $marker") | Out-Null }
        }
        foreach ($marker in $Scenario.ForbiddenOutput) {
            if (Text-Contains $outputText $marker) { $diagnostics.Add("forbidden output marker present: $marker") | Out-Null }
        }
        $actualVerifier = (Test-Path $verifierLog) -and ((Get-Content -Raw -Path $verifierLog).Trim().Length -gt 0)
        if ($actualVerifier -ne $Scenario.ExpectVerifierInvocation) { $diagnostics.Add("unexpected signature-verifier invocation state: $actualVerifier") | Out-Null }
        $installed = Test-Path -LiteralPath (Join-Path $installRoot "ee.exe")
        if ($installed -ne ($Scenario.ExpectedExitCode -eq 0)) { $diagnostics.Add("unexpected installed-binary state: $installed") | Out-Null }
        $event = @{
            ScenarioId = $Scenario.Id
            Result = if ($diagnostics.Count -eq 0) { "pass" } else { "fail" }
            ExpectedExitCode = $Scenario.ExpectedExitCode
            ActualExitCode = $exitCode
            MockedInputs = @{
                fake_verifier = $Scenario.FakeVerifier
                signature_available = $Scenario.ProofAvailable
                allow_unverified = $Scenario.AllowUnverified
                provenance_variant = $Scenario.ProvenanceVariant
                external_network = $false
                local_rust_compile = $false
                cryptography_mocked = $true
            }
            RequiredOutput = $Scenario.RequiredOutput
            ForbiddenOutput = $Scenario.ForbiddenOutput
            ExpectedVerifierInvocation = $Scenario.ExpectVerifierInvocation
            ActualVerifierInvocation = $actualVerifier
            StdoutArtifact = [System.IO.Path]::GetFileName($stdoutPath)
            FirstFailureDiagnosis = $diagnostics -join "; "
        }
        Write-FlowEvent @event
    } finally {
        if ($server -and $server.Process -and -not $server.Process.HasExited) { Stop-Process -Id $server.Process.Id -Force -ErrorAction SilentlyContinue }
        Restore-Environment
    }
}

if (-not (Test-Path $installPath)) {
    throw "install.ps1 is missing from $RepoRoot"
}

if ($VerificationOnly) {
    Invoke-RealVerificationChecks
    exit 0
}

if ($ExtractionOnly) {
    $savedPath = $env:PATH
    try {
        # Prefer Windows bsdtar for fixture creation; GNU tar treats C: as a host.
        $env:PATH = "$(Join-Path $env:WINDIR 'System32');$savedPath"
        $baseArtifact = New-BaseArtifact
        Invoke-RealExtractionChecks -BaseArtifact $baseArtifact
    } finally {
        $env:PATH = $savedPath
    }
    exit 0
}

$baseArtifact = New-BaseArtifact
function New-FlowScenario {
    param([string]$Id, [hashtable]$Overrides)
    $values = @{
        Id = $Id
        Version = "v0.20.0"
        FakeVerifier = ""
        ProofAvailable = $false
        VerifierExitCode = 0
        NoVerify = $false
        EnvSkipVerify = $false
        AllowUnverified = $false
        RequireProvenanceSwitch = $false
        EnvRequireProvenance = $false
        ProvenanceVariant = ""
        AgentMarker = $false
        NoConfigure = $true
        Quiet = $false
        ArtifactMissing = $false
        BadChecksum = $false
        ExpectedExitCode = 1
        ExpectVerifierInvocation = $false
        RequiredOutput = @()
        ForbiddenOutput = @("Installed to", "Extracting")
    }
    foreach ($entry in $Overrides.GetEnumerator()) { $values[$entry.Key] = $entry.Value }
    return [pscustomobject]$values
}
$scenarios = @(
    (New-FlowScenario "default_missing_minisign_refuses" @{
        RequiredOutput = @("Checksum verified", "minisign not found")
    }),
    (New-FlowScenario "default_missing_signature_refuses" @{
        FakeVerifier = "minisign"; RequiredOutput = @("Minisign signature does not exist", "HTTP 404")
    }),
    (New-FlowScenario "default_minisign_signature_verified" @{
        FakeVerifier = "minisign"; ProofAvailable = $true; ExpectedExitCode = 0; ExpectVerifierInvocation = $true
        RequiredOutput = @("Checksum verified", "Minisign signature verified", "Installed to"); ForbiddenOutput = @("skips release signature verification")
    }),
    (New-FlowScenario "explicit_missing_verifier_exception" @{
        AllowUnverified = $true; ExpectedExitCode = 0
        RequiredOutput = @("Checksum verified", "-AllowUnverified skips release signature verification", "Installed to"); ForbiddenOutput = @("Minisign signature verified")
    }),
    (New-FlowScenario "quiet_does_not_hide_unverified_warning" @{
        AllowUnverified = $true; Quiet = $true; ExpectedExitCode = 0
        RequiredOutput = @("-AllowUnverified skips release signature verification"); ForbiddenOutput = @("Minisign signature verified")
    }),
    (New-FlowScenario "optout_does_not_skip_available_verifier" @{
        FakeVerifier = "minisign"; ProofAvailable = $true; VerifierExitCode = 1; AllowUnverified = $true; ExpectVerifierInvocation = $true
        RequiredOutput = @("Minisign signature verification failed")
    }),
    (New-FlowScenario "optout_does_not_skip_missing_proof" @{
        FakeVerifier = "minisign"; AllowUnverified = $true
        RequiredOutput = @("Minisign signature does not exist")
    }),
    (New-FlowScenario "required_provenance_rejects_optout" @{
        AllowUnverified = $true; RequireProvenanceSwitch = $true
        RequiredOutput = @("-AllowUnverified cannot be combined")
    }),
    (New-FlowScenario "required_signed_provenance_validated" @{
        FakeVerifier = "minisign"; ProofAvailable = $true; RequireProvenanceSwitch = $true; ProvenanceVariant = "valid"
        ExpectedExitCode = 0; ExpectVerifierInvocation = $true
        RequiredOutput = @("Signed SLSA provenance verified", "Installed to"); ForbiddenOutput = @("skips release signature verification")
    }),
    (New-FlowScenario "signed_wrong_provenance_digest_rejected" @{
        FakeVerifier = "minisign"; ProofAvailable = $true; RequireProvenanceSwitch = $true; ProvenanceVariant = "bad_digest"; ExpectVerifierInvocation = $true
        RequiredOutput = @("Provenance subject sha256 does not match")
    }),
    (New-FlowScenario "env_required_provenance_missing_json_refuses" @{
        FakeVerifier = "minisign"; ProofAvailable = $true; EnvRequireProvenance = $true; ExpectVerifierInvocation = $true
        RequiredOutput = @("SLSA provenance JSON does not exist")
    }),
    (New-FlowScenario "removed_noverify_refuses" @{
        NoVerify = $true; RequiredOutput = @("-NoVerify / EE_SKIP_VERIFY=1 is no longer supported")
    }),
    (New-FlowScenario "removed_skip_verify_env_refuses" @{
        EnvSkipVerify = $true; RequiredOutput = @("-NoVerify / EE_SKIP_VERIFY=1 is no longer supported")
    }),
    (New-FlowScenario "explicit_historical_sigstore" @{
        Version = "v0.13.0"; FakeVerifier = "cosign"; ProofAvailable = $true; ExpectedExitCode = 0; ExpectVerifierInvocation = $true
        RequiredOutput = @("Historical Sigstore signature verified", "Installed to"); ForbiddenOutput = @("Minisign signature verified")
    }),
    (New-FlowScenario "modern_release_never_uses_cosign_fallback" @{
        FakeVerifier = "cosign"; ProofAvailable = $true; RequiredOutput = @("minisign not found")
    }),
    (New-FlowScenario "download_failure_never_builds_from_source" @{
        ArtifactMissing = $true; RequiredOutput = @("Refusing an automatic source build"); ForbiddenOutput = @("Building ee", "Cloning", "Installed to")
    }),
    (New-FlowScenario "checksum_remains_required_under_optout" @{
        AllowUnverified = $true; BadChecksum = $true; RequiredOutput = @("Checksum mismatch")
    }),
    (New-FlowScenario "agent_integration_codex_no_other_matches_strict" @{
        FakeVerifier = "minisign"; ProofAvailable = $true; AgentMarker = $true; NoConfigure = $false; ExpectedExitCode = 0; ExpectVerifierInvocation = $true
        RequiredOutput = @("Agent integration", "Codex CLI", "Installed to"); ForbiddenOutput = @("Installation failed")
    })
)

try {
    foreach ($scenario in $scenarios) {
        Invoke-MockedScenario -Scenario $scenario -BaseArtifact $baseArtifact
    }
} finally {
    Restore-Environment
}

if ($failures.Count -gt 0) {
    $message = "Windows installer mocked flow conformance failed: $($failures -join '; ')"
    Write-Error $message
    exit 1
}

Write-Host "Windows installer mocked flow conformance passed. Log: $LogPath"
