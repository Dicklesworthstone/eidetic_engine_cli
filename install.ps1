<#
.SYNOPSIS
    Installs the ee (Eidetic Engine) CLI on Windows.

.DESCRIPTION
    Downloads and verifies a signed release of ee, then installs it to a
    user-writable directory (default %LOCALAPPDATA%\ee\bin). SHA256 and release
    signature verification are required by default. New releases use the pinned
    minisign epoch2 key; only the historical v0.13.0 release uses Sigstore.
    A missing verifier is fatal unless -AllowUnverified is explicitly set.
    Missing or invalid signatures remain fatal whenever the verifier is present.
    -RequireProvenance / EE_REQUIRE_PROVENANCE=1 additionally requires a signed
    SLSA v1 provenance statement bound to the archive, release tag, and target.

    Mirrors the structure of the POSIX install.sh: branded header, platform
    detection, preflight checks, atomic locking, download + checksum + signature,
    extraction, install, user-PATH update, self-test, and a summary block with
    detected agents and uninstall instructions.

.PARAMETER Version
    Specific version to install (e.g. "0.1.0"). Defaults to latest GitHub release.

.PARAMETER InstallDir
    Installation directory. Defaults to "$env:LOCALAPPDATA\ee\bin".

.PARAMETER ArtifactUrl
    Override the tarball download URL. Requires an explicit Version.

.PARAMETER Checksum
    Use this SHA256 instead of fetching <url>.sha256.

.PARAMETER Force
    Reinstall even when the same version is already present.

.PARAMETER Verify
    Run `ee --version` and `ee doctor --json` after install.

.PARAMETER Quiet
    Suppress non-error output.

.PARAMETER NoConfigure
    Skip agent integration instructions.

.PARAMETER NoShellIntegration
    Leave the user PATH and PowerShell profile directory unchanged. Use this
    for temporary installs, then call ee.exe by its installed path.

.PARAMETER NoVerify
    Removed: checksum verification cannot be skipped. Use AllowUnverified only
    to explicitly accept a missing signature verifier.

.PARAMETER AllowUnverified
    Allow installation only when the selected signature verifier is missing.
    SHA256 remains mandatory. If a verifier is present, signature verification
    still runs and any missing or invalid proof fails. Cannot be combined with
    RequireProvenance or EE_INSTALL_REQUIRE_KEYLESS=1.

.PARAMETER RequireProvenance
    Require and validate the separately signed SLSA v1 provenance JSON in addition
    to the mandatory archive signature. Missing verifier, provenance, signature,
    or mismatched provenance fields fail the install. Default off.

.PARAMETER Offline
    Skip network preflight checks.

.PARAMETER FromSource
    Build from source via git + cargo instead of downloading.

.EXAMPLE
    # One-liner: download the current installer to a file, then run it. Keeping
    # the script inspectable also avoids fragile Invoke-Expression/content-type
    # behavior.
    # Fetch from the jsDelivr mirror first, falling back to raw.githubusercontent.com.
    # Do NOT append a cache-busting query string: a unique URL per request defeats
    # the CDN, forces an origin fetch every time, and is the pattern that got a real
    # client HTTP 429 from raw.githubusercontent.com. Pin a commit SHA in the path
    # instead if you need an exact revision -- immutable AND cacheable.
    $f = Join-Path $env:TEMP 'install-ee.ps1'
    try {
      Invoke-WebRequest -UseBasicParsing "https://cdn.jsdelivr.net/gh/Dicklesworthstone/eidetic_engine_cli@main/install.ps1" -OutFile $f
    } catch {
      Invoke-WebRequest -UseBasicParsing "https://raw.githubusercontent.com/Dicklesworthstone/eidetic_engine_cli/main/install.ps1" -OutFile $f
    }
    if (Test-Path $f) { & $f -Verify } else { Write-Error "Installer download failed - retry in a few minutes" }

.EXAMPLE
    .\install.ps1 -Version 0.1.0 -Verify

.NOTES
    Requires PowerShell 5.1+. Tested on Windows 10/11 and PowerShell 7+.
    Repository: https://github.com/Dicklesworthstone/eidetic_engine_cli
#>

[CmdletBinding()]
param(
    [string]$Version,
    [string]$InstallDir,
    [string]$ArtifactUrl,
    [string]$Checksum,
    [string]$ChecksumUrl,
    [switch]$Force,
    [switch]$Verify,
    [switch]$Quiet,
    [switch]$NoConfigure,
    [switch]$NoShellIntegration,
    [switch]$NoVerify,
    [switch]$AllowUnverified,
    [switch]$RequireProvenance,
    [switch]$Offline,
    [switch]$FromSource
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Honor legacy environment variables for parity with install.sh.
if (-not $Version    -and $env:EE_VERSION)     { $Version    = $env:EE_VERSION }
if (-not $InstallDir -and $env:EE_INSTALL_DIR) { $InstallDir = $env:EE_INSTALL_DIR }
if (-not $NoVerify   -and $env:EE_SKIP_VERIFY -eq "1") { $NoVerify = [switch]::Present }
if (-not $RequireProvenance -and $env:EE_REQUIRE_PROVENANCE -eq "1") { $RequireProvenance = [switch]::Present }
$Script:RequireHistoricalKeyless = $env:EE_INSTALL_REQUIRE_KEYLESS -eq "1"

$Script:RepoOwner   = "Dicklesworthstone"
$Script:RepoName    = "eidetic_engine_cli"

$Script:BinaryName  = "ee.exe"
$Script:ProjectName = "ee (Eidetic Engine)"

# Trust anchors are part of this installer, never environment overrides or
# keys fetched beside the artifact. No failed signature may select another root.
$Script:MinisignPublicKey = "RWTQGPeLsnm9G7VFdFWkkcRi3wJK/PqsYxWC+oLNN74W9IjBxRU1Xu70"
$Script:HistoricalSigstoreTag = "v0.13.0"
$Script:CosignIdentity = "https://github.com/Dicklesworthstone/eidetic_engine_cli/.github/workflows/release.yml@refs/tags/v0.13.0"
$Script:CosignOidcIssuer     = "https://token.actions.githubusercontent.com"

# Lock file (atomic via mkdir-equivalent: New-Item -ItemType Directory).
$Script:LockDir = Join-Path $env:TEMP "ee-install.lock.d"

# ───────────────────────────────────────────────────────────────────────────
# Output helpers
# ───────────────────────────────────────────────────────────────────────────

function Test-IsAnsiCapable {
    if ($env:NO_COLOR) { return $false }
    if ($env:TERM -match "(?i)dumb") { return $false }
    if ($Host.UI.RawUI.ForegroundColor -is [ConsoleColor]) { return $true }
    return $false
}
$Script:Color = Test-IsAnsiCapable

function Write-Info {
    param([string]$Message)
    if ($Quiet) { return }
    if ($Script:Color) {
        Write-Host "→ " -ForegroundColor Cyan -NoNewline
        Write-Host $Message
    } else {
        Write-Host "-> $Message"
    }
}

function Write-Ok {
    param([string]$Message)
    if ($Quiet) { return }
    if ($Script:Color) {
        Write-Host "✓ " -ForegroundColor Green -NoNewline
        Write-Host $Message
    } else {
        Write-Host "[ok] $Message"
    }
}

function Write-Warning2 {
    param([string]$Message)
    if ($Quiet) { return }
    if ($Script:Color) {
        Write-Host "⚠ " -ForegroundColor Yellow -NoNewline
        Write-Host $Message
    } else {
        Write-Warning $Message
    }
}

function Write-ErrorExit {
    param([string]$Message)
    if ($Script:Color) {
        Write-Host "✗ " -ForegroundColor Red -NoNewline
        Write-Host $Message
    } else {
        Write-Host "[error] $Message"
    }
    exit 1
}

function Write-Header {
    if ($Quiet) { return }
    Write-Host ""
    if ($Script:Color) {
        Write-Host "ee installer" -ForegroundColor Green
        Write-Host "Durable, local-first, explainable memory for coding agents" -ForegroundColor DarkGray
    } else {
        Write-Host "ee installer"
        Write-Host "Durable, local-first, explainable memory for coding agents"
    }
    Write-Host ""
}

# ───────────────────────────────────────────────────────────────────────────
# Proxy
# ───────────────────────────────────────────────────────────────────────────

function Get-ProxyUri {
    if ($env:HTTPS_PROXY) { return $env:HTTPS_PROXY }
    if ($env:HTTP_PROXY)  { return $env:HTTP_PROXY }
    return $null
}

function Invoke-DownloadFile {
    param(
        [Parameter(Mandatory=$true)][string]$Url,
        [Parameter(Mandatory=$true)][string]$OutFile,
        [int]$TimeoutSec = 60
    )
    $params = @{
        Uri             = $Url
        OutFile         = $OutFile
        UseBasicParsing = $true
        TimeoutSec      = $TimeoutSec
        UserAgent       = "ee-installer/1.0"
    }
    $proxy = Get-ProxyUri
    if ($proxy) { $params.Proxy = $proxy }

    $oldProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"
    try {
        Invoke-WebRequest @params | Out-Null
    } finally {
        $ProgressPreference = $oldProgress
    }
}

function Invoke-GetString {
    param([Parameter(Mandatory=$true)][string]$Url, [int]$TimeoutSec = 30)
    $params = @{
        Uri             = $Url
        UseBasicParsing = $true
        TimeoutSec      = $TimeoutSec
        UserAgent       = "ee-installer/1.0"
    }
    $proxy = Get-ProxyUri
    if ($proxy) { $params.Proxy = $proxy }

    $oldProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"
    try {
        return (Invoke-WebRequest @params).Content
    } finally {
        $ProgressPreference = $oldProgress
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Platform detection
# ───────────────────────────────────────────────────────────────────────────

function Get-PlatformTarget {
    $arch = $env:PROCESSOR_ARCHITECTURE
    if (-not $arch) { $arch = "AMD64" }
    switch ($arch) {
        "AMD64" { return "x86_64-pc-windows-msvc" }
        "x86"   { Write-ErrorExit "Unsupported architecture: 32-bit Windows is not in the release asset matrix." }
        "ARM64" { Write-ErrorExit "Unsupported architecture: Windows ARM64 is not in the release asset matrix yet." }
        default { Write-ErrorExit "Unsupported architecture: $arch" }
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Agent detection (informational only)
# ───────────────────────────────────────────────────────────────────────────

function Get-DetectedAgents {
    $agents = New-Object System.Collections.Generic.List[string]
    if ((Test-Path "$env:USERPROFILE\.claude") -or (Get-Command claude -ErrorAction SilentlyContinue)) {
        $agents.Add("Claude Code") | Out-Null
    }
    if ((Test-Path "$env:USERPROFILE\.codex") -or (Get-Command codex -ErrorAction SilentlyContinue)) {
        $agents.Add("Codex CLI") | Out-Null
    }
    if ((Test-Path "$env:USERPROFILE\.gemini") -or (Test-Path "$env:USERPROFILE\.gemini-cli") -or (Get-Command gemini -ErrorAction SilentlyContinue)) {
        $agents.Add("Gemini CLI") | Out-Null
    }
    if (Get-Command aider -ErrorAction SilentlyContinue) {
        $agents.Add("Aider") | Out-Null
    }
    if ((Get-Command copilot -ErrorAction SilentlyContinue) -or (Test-Path "$env:USERPROFILE\.copilot")) {
        $agents.Add("GitHub Copilot CLI") | Out-Null
    }
    if (Test-Path "$env:USERPROFILE\.continue") {
        $agents.Add("Continue") | Out-Null
    }
    if ((Test-Path "$env:USERPROFILE\.cursor") -or (Get-Command cursor -ErrorAction SilentlyContinue)) {
        $agents.Add("Cursor IDE") | Out-Null
    }
    return ,$agents
}

function Show-DetectedAgents {
    param([System.Collections.Generic.List[string]]$Agents)
    if ($Quiet) { return }
    if ($Agents.Count -eq 0) {
        Write-Info "No AI coding agents detected"
        return
    }
    Write-Host ""
    if ($Script:Color) {
        Write-Host "Detected AI Coding Agents:" -ForegroundColor White
    } else {
        Write-Host "Detected AI Coding Agents:"
    }
    foreach ($a in $Agents) {
        if ($Script:Color) {
            Write-Host "  ✓ " -ForegroundColor Green -NoNewline
            Write-Host $a
        } else {
            Write-Host "  [v] $a"
        }
    }
    Write-Host ""
}

# ───────────────────────────────────────────────────────────────────────────
# Version resolution
# ───────────────────────────────────────────────────────────────────────────

function Invoke-GitHubApi {
    param([string]$Uri)
    $params = @{
        Uri             = $Uri
        UseBasicParsing = $true
        UserAgent       = "ee-installer/1.0"
        TimeoutSec      = 30
    }
    $proxy = Get-ProxyUri
    if ($proxy) { $params.Proxy = $proxy }
    return Invoke-RestMethod @params
}

# Resolve the newest release that actually ships an asset for THIS platform.
#
# Observed defect (2026-08-17): ee v0.13.1 published only
# ee-aarch64-apple-darwin and ee-x86_64-unknown-linux-gnu -- no Windows asset
# at all. `/releases/latest` still returns v0.13.1, so a Windows install
# resolved that tag and then died at download time with a 404. The crash took
# down the whole enclosing setup run, so skills never got installed.
#
# A release that does not carry your platform's tarball is not a candidate for
# your platform. Walk back to the newest one that does, and say so loudly --
# never silently install something older than the user asked for.
function Get-LatestVersion {
    $target = Get-PlatformTarget
    $tarballName = "ee-$target.tar.xz"
    Write-Info "Resolving latest version carrying $tarballName..."

    $latestTag = $null
    try {
        $latestTag = (Invoke-GitHubApi "https://api.github.com/repos/$Script:RepoOwner/$Script:RepoName/releases/latest").tag_name
    }
    catch {
        Write-Warning2 "Could not read /releases/latest: $_"
    }

    # Enumerate recent releases newest-first and pick the first with our asset.
    $releases = $null
    try {
        $releases = Invoke-GitHubApi "https://api.github.com/repos/$Script:RepoOwner/$Script:RepoName/releases?per_page=20"
    }
    catch {
        Write-Warning2 "Could not enumerate releases: $_"
    }

    # Three states, not two. (1) A scanned release ships this asset -- return
    # below. (2) The scan genuinely covered real data and none of it ships
    # the asset -- a real finding, worth the confident warning. (3) The scan
    # produced nothing reliable: enumeration threw (caught above, $releases
    # stays $null), OR it came back empty, OR it came back non-empty but
    # PARTIAL/degraded.
    #
    # PowerShell's own array falsiness already handles the fully-empty case:
    # `if ($releases)` below is $false for a zero-element array, so an empty
    # response never even enters this block and falls straight through to
    # "Proceeding with $latestTag" instead of the confident warning. That is
    # correct behavior, but it is accidental -- a product of PowerShell
    # language semantics, not a deliberate check -- so it is called out here
    # rather than left for the next editor to delete the `if` and lose it.
    # (install.sh does not get this for free: bash's `[ -n "$releases_json" ]`
    # tests non-empty STRING, and "[]" is a non-empty string, so bash needed
    # an explicit records-seen counter to catch the same case.)
    #
    # What array-falsiness does NOT catch is a non-empty but PARTIAL list --
    # measured 2026-08-17: an unauthenticated /releases?per_page=20 call
    # returned an empty array to one host while an authenticated call from
    # another machine listed six releases for the same repo at the same
    # time; a degraded response can just as easily come back truncated
    # rather than fully empty, which would still be truthy here and still
    # walk the loop below to a false "no stable release ships this" verdict.
    #
    # Cross-check against /releases/latest to catch that case too: a
    # healthy, complete per_page=20 scan sorted newest-first ALWAYS contains
    # whatever /releases/latest calls newest, as its first entry. If
    # $latestTag is not present anywhere in $releases, the enumeration is
    # incomplete -- unknown, not confirmed absent -- and must not render as
    # the confident warning.
    if ($releases) {
        # Skip drafts AND prereleases. /releases/latest excludes prereleases by
        # definition, so enumerating /releases (which includes them) must filter
        # them out too -- otherwise this "fallback" could silently install a
        # prerelease that the previous code path would never have chosen, which
        # would be a worse regression than the missing-asset crash it fixes.
        $sawLatestTagInList = $false
        foreach ($rel in $releases) {
            if ($latestTag -and $rel.tag_name -eq $latestTag) { $sawLatestTagInList = $true }
            if ($rel.draft -or $rel.prerelease) { continue }
            $names = @($rel.assets | ForEach-Object { $_.name })
            if ($names -contains $tarballName) {
                if ($latestTag -and $rel.tag_name -ne $latestTag) {
                    Write-Warning2 "Latest release $latestTag does not include $tarballName."
                    Write-Warning2 "Falling back to $($rel.tag_name), the newest stable release that does."
                    Write-Warning2 "This is an upstream release-matrix gap, not a problem with your machine."
                }
                return $rel.tag_name
            }
        }
        if ($latestTag -and -not $sawLatestTagInList) {
            Write-Warning2 "Release enumeration looks incomplete (missing $latestTag, the release /releases/latest reports as newest); treating asset presence as unknown rather than confirmed absent."
        } else {
            Write-Warning2 "No stable release in the last 20 ships $tarballName."
        }
    }

    # Enumeration failed or found nothing: fall back to whatever /latest said
    # rather than refusing outright, so a transient API problem cannot block a
    # user who may already have a working asset there.
    if ($latestTag) {
        Write-Warning2 "Proceeding with $latestTag; if its $tarballName is absent the download will fail."
        return $latestTag
    }

    # An API outage must not select an older release and its historical trust
    # root. A caller who deliberately wants an old release can name its tag.
    Write-ErrorExit "Could not resolve any release carrying $tarballName. Refusing an automatic downgrade.`nUse -Version vX.Y.Z to install a specific tag."
}

function ConvertTo-TagName {
    param([string]$Version)
    if ($Version.StartsWith("v")) { return $Version }
    return "v$Version"
}

# ───────────────────────────────────────────────────────────────────────────
# Preflight
# ───────────────────────────────────────────────────────────────────────────

function Test-DiskSpace {
    param([string]$Path, [int]$MinMb = 20)
    $parent = if (Test-Path $Path) { $Path } else { Split-Path -Parent $Path }
    if (-not $parent -or -not (Test-Path $parent)) { return }
    try {
        $drive = (Get-Item $parent).PSDrive
        if ($drive) {
            $freeMb = [math]::Floor($drive.Free / 1MB)
            if ($freeMb -lt $MinMb) {
                Write-ErrorExit "Insufficient disk space on $($drive.Name): need >= ${MinMb}MB, have ${freeMb}MB"
            }
        }
    } catch {
        Write-Warning2 "Could not determine disk space for ${parent}: $_"
    }
}

function Test-WritePermission {
    param([string]$Dir)
    if (-not (Test-Path -LiteralPath $Dir)) {
        try {
            New-Item -ItemType Directory -Path $Dir -Force -ErrorAction Stop | Out-Null
        } catch {
            Write-ErrorExit "Cannot create $Dir`: $_"
        }
    }
    try {
        # Never truncate an existing file in a user-selected directory.
        $directory = (Get-Item -LiteralPath $Dir -ErrorAction Stop).FullName
        $probe = Join-Path $directory ([IO.Path]::GetRandomFileName())
        $stream = [IO.File]::Open($probe, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write)
        $stream.Dispose()
        Remove-Item -LiteralPath $probe -ErrorAction SilentlyContinue
    } catch {
        Write-ErrorExit "No write permission to ${Dir}: $_"
    }
}

function Test-Network {
    param([string]$Url)
    if ($Offline) { Write-Info "Offline mode; skipping network preflight"; return }
    if (-not $Url) { return }
    try {
        $params = @{
            Uri             = $Url
            Method          = "Head"
            UseBasicParsing = $true
            TimeoutSec      = 5
            UserAgent       = "ee-installer/1.0"
        }
        $proxy = Get-ProxyUri
        if ($proxy) { $params.Proxy = $proxy }
        Invoke-WebRequest @params -ErrorAction Stop | Out-Null
    } catch {
        Write-Warning2 "Network preflight failed for ${Url}: $($_.Exception.Message). Continuing; download may fail."
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Lock
# ───────────────────────────────────────────────────────────────────────────

# Track whether THIS process owns the lock. Lock-Release must not delete
# a lock another installer holds, e.g., when Lock-Acquire fails because
# someone else got there first.
$Script:LockOwned = $false

function Lock-Acquire {
    # Atomic acquisition. PowerShell's `New-Item -ItemType Directory` without
    # -Force on an existing dir is rejected by the FileSystem provider, so
    # exactly one of two racing installers wins. The prior "Test-Path then
    # New-Item -Force" pattern had an explicit TOCTOU where both racers
    # could pass the existence test and then both `-Force`-succeed. (Note:
    # this is still not as tight as bash's kernel-level mkdir(2), but it is
    # the strongest portable PowerShell primitive without dropping to P/Invoke.)
    $acquired = $false
    try {
        New-Item -ItemType Directory -Path $Script:LockDir -ErrorAction Stop | Out-Null
        $acquired = $true
    } catch {
        # Existing lock: check if stale (owner process is gone). If stale,
        # remove and retry once.
        $pidFile = Join-Path $Script:LockDir "pid"
        if (Test-Path $pidFile) {
            $oldPid = (Get-Content $pidFile -ErrorAction SilentlyContinue) -as [int]
            if ($oldPid -and -not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) {
                Remove-Item -Recurse -Force $Script:LockDir -ErrorAction SilentlyContinue
                try {
                    New-Item -ItemType Directory -Path $Script:LockDir -ErrorAction Stop | Out-Null
                    $acquired = $true
                } catch {
                    # Race with another installer that grabbed the freshly-
                    # released lock between our Remove-Item and New-Item.
                    # Fall through to the "another installer is running" branch.
                }
            }
        }
    }
    if (-not $acquired) {
        # Do NOT set LockOwned and do NOT attempt to remove $LockDir: it
        # belongs to another live installer (or a stale-PID lock that the
        # retry above failed to recover). Lock-Release will be a no-op.
        Write-ErrorExit "Another ee installer appears to be running (lock $Script:LockDir). Re-run after it finishes."
    }
    # Record ownership before attempting any further work. Two mechanisms
    # then guarantee the lock dir is released on every exit path:
    #   (a) For uncaught exceptions in Main (anything throw-shaped), Main's
    #       `finally { Lock-Release }` runs first (and Lock-Release honors
    #       this flag), and the script-level `catch { ... }` at the bottom
    #       of this file also rechecks the flag as a belt-and-suspenders.
    #   (b) For an explicit `exit` (e.g., Write-ErrorExit), PowerShell runs
    #       `finally` blocks of currently-active try statements but does NOT
    #       trigger `catch` blocks — so any code path that calls exit while
    #       holding the lock MUST clean up the lock dir explicitly before
    #       exiting. The inner catch below is the only such path in this
    #       function and does exactly that.
    $Script:LockOwned = $true
    try {
        $PID | Out-File -Encoding ASCII -FilePath (Join-Path $Script:LockDir "pid")
    } catch {
        # We own the lock dir but failed to write the pid file. Clean up
        # explicitly because the global script-level catch won't run on
        # `exit`, and the next installer's stale-PID recovery is gated on
        # the pid file existing — a pid-less orphan lock would block forever.
        Remove-Item -Recurse -Force $Script:LockDir -ErrorAction SilentlyContinue
        $Script:LockOwned = $false
        Write-ErrorExit "Could not write pid file in installer lock ${Script:LockDir}: $_"
    }
}

function Lock-Release {
    # Only release a lock this process owns. The previous version would
    # delete the lock dir of a different installer if Main reached the
    # `finally` block after Lock-Acquire reported "another installer is
    # running" — a real risk because we cannot guarantee Lock-Acquire is
    # always called outside the outer try.
    if ($Script:LockOwned -and (Test-Path $Script:LockDir)) {
        Remove-Item -Recurse -Force $Script:LockDir -ErrorAction SilentlyContinue
        $Script:LockOwned = $false
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Already-installed
# ───────────────────────────────────────────────────────────────────────────

function Test-VersionOutput {
    param([string[]]$Lines, [string]$TargetVersion)
    # Untagged source builds still need a valid version. A prerelease
    # must never satisfy a request for the stable version.
    if ($null -eq $Lines -or $Lines.Count -ne 1 -or
        $Lines[0] -cnotmatch '^[ \t]*(?:ee[ \t]+)?v?([0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?)[ \t]*$') {
        return $false
    }
    $installed = $Matches[1]
    return (-not $TargetVersion -or $installed -ceq ($TargetVersion -creplace '^v', ''))
}

function Assert-InstallFileTarget {
    param([string]$Path)
    # Check before invoking an existing binary as well as before writing.
    # Copy-Item and Set-Content can otherwise modify a different file via a link.
    try {
        $target = Get-Item -LiteralPath $Path -Force -ErrorAction Stop
    } catch [System.Management.Automation.ItemNotFoundException] {
        return
    }
    $linkType = $target.PSObject.Properties["LinkType"]
    if ($target -isnot [IO.FileInfo] -or ($target.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
        ($null -ne $linkType -and $linkType.Value)) {
        throw "Expected a regular file at $Path"
    }
}

function Test-InstalledVersion {
    param([string]$BinaryPath, [string]$TargetVersion)
    if (-not (Test-Path -LiteralPath $BinaryPath -PathType Leaf)) { return $false }
    Assert-InstallFileTarget -Path $BinaryPath
    try {
        $versionOutput = @(& $BinaryPath --version 2>$null)
        $versionExitCode = $LASTEXITCODE
        if ($versionExitCode -ne 0) { return $false }
        return Test-VersionOutput -Lines $versionOutput -TargetVersion $TargetVersion
    } catch {
        return $false
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Verification
# ───────────────────────────────────────────────────────────────────────────

function Test-Sha256 {
    param([string]$FilePath, [string]$ExpectedHash)
    Write-Info "Verifying SHA256 checksum..."
    $actual = (Get-FileHash -Path $FilePath -Algorithm SHA256).Hash.ToLower()
    $expected = $ExpectedHash.ToLower()
    if ($actual -ne $expected) {
        Write-ErrorExit "Checksum mismatch! Expected: $expected, Got: $actual"
    }
    Write-Ok "Checksum verified: $($actual.Substring(0, 16))..."
}

function Get-ReleaseVerifier {
    param([string]$VersionTag)
    $verifierName = if ($VersionTag -ceq $Script:HistoricalSigstoreTag) { "cosign" } else { "minisign" }
    $verifier = Get-Command $verifierName -ErrorAction SilentlyContinue
    if ($verifier) { return $verifier }

    if ($AllowUnverified -and -not $RequireProvenance -and -not $Script:RequireHistoricalKeyless) {
        # This security warning must survive -Quiet and warning preferences.
        [Console]::Error.WriteLine("WARNING: $verifierName not found; -AllowUnverified skips release signature verification. SHA256 is still required, but does not authenticate the publisher.")
        return $null
    }
    $hint = if ($verifierName -eq "minisign") {
        "Install minisign from https://jedisct1.github.io/minisign/ and put it on PATH."
    } else {
        "Install cosign from https://github.com/sigstore/cosign and put it on PATH."
    }
    Write-ErrorExit "$verifierName not found. $hint An explicit -AllowUnverified permits only a missing verifier; it never bypasses an invalid signature or required provenance."
}

function Get-RequiredReleaseProof {
    param([string]$Url, [string]$OutFile, [string]$Description)
    try {
        Invoke-DownloadFile -Url $Url -OutFile $OutFile
    } catch {
        $statusCode = $null
        if ($_.Exception.PSObject.Properties.Name -contains 'Response' -and $_.Exception.Response) {
            $response = $_.Exception.Response
            if ($response.PSObject.Properties.Name -contains 'StatusCode') {
                $statusCode = [int]$response.StatusCode
            }
        }
        if ($statusCode -eq 404) {
            Write-ErrorExit "$Description does not exist at $Url (HTTP 404). Signature verification cannot be skipped."
        }
        Write-ErrorExit "Could not fetch $Description at $Url ($($_.Exception.Message)); this is not a confirmed-absent 404. Refusing an unverified install."
    }
}

function Test-Minisign {
    param([string]$FilePath, [string]$SignaturePath, [string]$VersionTag)
    $stderrPath = Join-Path (Split-Path -Parent $SignaturePath) "minisign-verification.stderr.txt"
    # -Q prints only the authenticated trusted comment. Never parse the raw
    # signature's comment before verifying both signatures with the pinned key.
    try {
        $trustedComment = @(& minisign -V -Q -m $FilePath -P $Script:MinisignPublicKey -x $SignaturePath 2> $stderrPath)
        $verificationExitCode = $LASTEXITCODE
    } catch {
        Write-ErrorExit "Minisign signature verification failed: $($_.Exception.Message)"
    }
    if ($verificationExitCode -ne 0) {
        Write-ErrorExit "Minisign signature verification failed for $([System.IO.Path]::GetFileName($FilePath)). Refusing an unverified install."
    }
    $expectedComment = "eidetic_engine_cli $VersionTag ($([System.IO.Path]::GetFileName($FilePath)))"
    if ($trustedComment.Count -ne 1 -or [string]$trustedComment[0] -cne $expectedComment) {
        Write-ErrorExit "Minisign trusted comment does not match the requested release tag and artifact: $expectedComment"
    }
    Write-Ok "Minisign signature verified (epoch2): $([System.IO.Path]::GetFileName($FilePath))"
}

function Test-Sigstore {
    param([string]$FilePath, [string]$BundlePath, [string]$VersionTag)
    if ($VersionTag -cne $Script:HistoricalSigstoreTag) {
        Write-ErrorExit "Sigstore is allowed only for the historical release $Script:HistoricalSigstoreTag."
    }
    $cosignArgs = @(
        "verify-blob",
        "--bundle", $BundlePath,
        "--insecure-ignore-tlog=false",
        "--certificate-identity", $Script:CosignIdentity,
        "--certificate-oidc-issuer",     $Script:CosignOidcIssuer,
        $FilePath
    )
    $output = & cosign @cosignArgs 2>&1
    if ($LASTEXITCODE -ne 0) {
        Write-ErrorExit "Historical Sigstore signature verification failed: $output"
    }
    Write-Ok "Historical Sigstore signature verified: $VersionTag"
}

function Test-ReleaseSignature {
    param([string]$FilePath, [string]$ArtifactUrl, [string]$VersionTag)
    if (-not (Get-ReleaseVerifier -VersionTag $VersionTag)) { return $false }

    if ($VersionTag -ceq $Script:HistoricalSigstoreTag) {
        $proofUrl = "$ArtifactUrl.sigstore.json"
        $proofPath = "$FilePath.sigstore.json"
        Get-RequiredReleaseProof -Url $proofUrl -OutFile $proofPath -Description "Historical Sigstore bundle"
        Test-Sigstore -FilePath $FilePath -BundlePath $proofPath -VersionTag $VersionTag
    } else {
        $proofUrl = "$ArtifactUrl.minisig"
        $proofPath = "$FilePath.minisig"
        Get-RequiredReleaseProof -Url $proofUrl -OutFile $proofPath -Description "Minisign signature"
        Test-Minisign -FilePath $FilePath -SignaturePath $proofPath -VersionTag $VersionTag
    }
    return $true
}

function Get-ProvenanceField {
    param([object]$Value, [string]$Name)
    if ($null -eq $Value) { return $null }
    $property = $Value.PSObject.Properties[$Name]
    if ($null -eq $property) { return $null }
    return ,$property.Value
}

function Get-ProvenanceString {
    param([object]$Value, [string]$Name)
    $field = Get-ProvenanceField $Value $Name
    if ($field -isnot [string]) { return $null }
    return $field
}

function Test-ProvenanceDocument {
    param([string]$ProvenancePath, [string]$TarballPath, [string]$VersionTag, [string]$Target)
    try {
        $jsonText = Get-Content -LiteralPath $ProvenancePath -Raw
        # PowerShell 5.1 unwraps a top-level one-element JSON array. Reject that
        # shape before parsing so it cannot impersonate a statement object.
        if ($jsonText -isnot [string] -or $jsonText.TrimStart([char]0xfeff) -cnotmatch '^\s*\{') {
            Write-ErrorExit "Provenance must be a JSON object."
        }
        $data = $jsonText | ConvertFrom-Json -ErrorAction Stop
    } catch {
        Write-ErrorExit "Provenance is not valid JSON: $($_.Exception.Message)"
    }
    if ((Get-ProvenanceString $data "_type") -cne "https://in-toto.io/Statement/v1") {
        Write-ErrorExit "Provenance statement type is not in-toto v1."
    }
    if ((Get-ProvenanceString $data "predicateType") -cne "https://slsa.dev/provenance/v1") {
        Write-ErrorExit "Provenance predicateType is not SLSA v1."
    }
    $subjects = Get-ProvenanceField $data "subject"
    if ($subjects -isnot [array] -or $subjects.Count -ne 1) {
        Write-ErrorExit "Provenance must contain exactly one archive subject."
    }
    $artifactName = [System.IO.Path]::GetFileName($TarballPath)
    if ($artifactName -cne "ee-$Target.tar.xz") {
        Write-ErrorExit "Provenance target does not match the canonical archive filename."
    }
    if ((Get-ProvenanceString $subjects[0] "name") -cne $artifactName) {
        Write-ErrorExit "Provenance subject name does not match the downloaded artifact."
    }
    $actualSha256 = (Get-FileHash -LiteralPath $TarballPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $subjectDigest = Get-ProvenanceField $subjects[0] "digest"
    if ((Get-ProvenanceString $subjectDigest "sha256") -cne $actualSha256) {
        Write-ErrorExit "Provenance subject sha256 does not match the downloaded artifact."
    }

    $predicate = Get-ProvenanceField $data "predicate"
    $buildDefinition = Get-ProvenanceField $predicate "buildDefinition"
    $buildType = Get-ProvenanceField $buildDefinition "buildType"
    if ($buildType -isnot [string] -or [string]::IsNullOrWhiteSpace($buildType)) {
        Write-ErrorExit "Provenance is missing its build type."
    }
    $parameters = Get-ProvenanceField $buildDefinition "externalParameters"
    if ((Get-ProvenanceString $parameters "releaseTag") -cne $VersionTag) {
        Write-ErrorExit "Provenance releaseTag does not match the requested release."
    }
    if ((Get-ProvenanceString $parameters "target") -cne $Target) {
        Write-ErrorExit "Provenance target does not match the downloaded artifact."
    }
    $dependencies = Get-ProvenanceField $buildDefinition "resolvedDependencies"
    if ($dependencies -isnot [array]) {
        Write-ErrorExit "Provenance resolvedDependencies must be an array."
    }
    $sourceCommits = @()
    $cargoLockCount = 0
    foreach ($dependency in $dependencies) {
        if ($dependency -isnot [pscustomobject]) {
            Write-ErrorExit "Provenance resolvedDependencies must contain only objects."
        }
        $uri = Get-ProvenanceString $dependency "uri"
        $digest = Get-ProvenanceField $dependency "digest"
        if ($uri -ceq "git+https://github.com/Dicklesworthstone/eidetic_engine_cli") {
            $sourceCommit = Get-ProvenanceField $digest "gitCommit"
            if ($sourceCommit -isnot [string] -or $sourceCommit -cnotmatch '^(?:[0-9a-f]{40}|[0-9a-f]{64})$') {
                Write-ErrorExit "Provenance source gitCommit must be a lowercase 40- or 64-character commit SHA."
            }
            $sourceCommits += $sourceCommit
        }
        if ($uri -ceq "file://Cargo.lock") {
            $lockDigest = Get-ProvenanceField $digest "blake3"
            if ($lockDigest -isnot [string] -or $lockDigest -cnotmatch '^[0-9a-f]{64}$') {
                Write-ErrorExit "Provenance Cargo.lock blake3 must be a lowercase 64-character digest."
            }
            $cargoLockCount++
        }
    }
    if ($sourceCommits.Count -ne 1) {
        Write-ErrorExit "Provenance must name exactly one source git commit dependency for the official repository."
    }
    if ($cargoLockCount -ne 1) {
        Write-ErrorExit "Provenance must name exactly one Cargo.lock blake3 dependency."
    }
    $runDetails = Get-ProvenanceField $predicate "runDetails"
    $builder = Get-ProvenanceField $runDetails "builder"
    $builderId = Get-ProvenanceField $builder "id"
    if ($builderId -isnot [string] -or [string]::IsNullOrWhiteSpace($builderId)) {
        Write-ErrorExit "Provenance is missing its builder identity."
    }
    $metadata = Get-ProvenanceField $runDetails "metadata"
    if ($null -ne $runDetails.PSObject.Properties["metadata"]) {
        if ($metadata -isnot [pscustomobject]) {
            Write-ErrorExit "Provenance metadata must be an object when present."
        }
        if ($null -ne $metadata.PSObject.Properties["sourceCommit"] -and
            (Get-ProvenanceString $metadata "sourceCommit") -cne $sourceCommits[0]) {
            Write-ErrorExit "Provenance metadata sourceCommit does not match the source dependency."
        }
        if ($null -ne $metadata.PSObject.Properties["sourceRepository"] -and
            (Get-ProvenanceString $metadata "sourceRepository") -cne "Dicklesworthstone/eidetic_engine_cli") {
            Write-ErrorExit "Provenance metadata sourceRepository does not match the official repository."
        }
    }
    Write-Ok "Signed SLSA provenance verified for $artifactName"
}

function Test-ReleaseProvenance {
    param([string]$TarballPath, [string]$ArtifactUrl, [string]$VersionTag, [string]$Target)
    if (-not $RequireProvenance) { return }
    $provenanceUrl = if ($ArtifactUrl.EndsWith(".tar.xz", [StringComparison]::Ordinal)) {
        $ArtifactUrl.Substring(0, $ArtifactUrl.Length - 7) + ".provenance.json"
    } else {
        "$ArtifactUrl.provenance.json"
    }
    $provenanceName = [System.IO.Path]::GetFileName($TarballPath) -creplace '\.tar\.xz$', '.provenance.json'
    if ($provenanceName -ceq [System.IO.Path]::GetFileName($TarballPath)) { $provenanceName += ".provenance.json" }
    $provenancePath = Join-Path (Split-Path -Parent $TarballPath) $provenanceName
    Get-RequiredReleaseProof -Url $provenanceUrl -OutFile $provenancePath -Description "SLSA provenance JSON"
    if (-not (Test-ReleaseSignature -FilePath $provenancePath -ArtifactUrl $provenanceUrl -VersionTag $VersionTag)) {
        Write-ErrorExit "Required provenance was not signature-verified."
    }
    Test-ProvenanceDocument -ProvenancePath $provenancePath -TarballPath $TarballPath -VersionTag $VersionTag -Target $Target
}

# ───────────────────────────────────────────────────────────────────────────
# Extraction
# ───────────────────────────────────────────────────────────────────────────

function Expand-Tarball {
    param([string]$TarballPath, [string]$DestDir)
    Write-Info "Extracting $([System.IO.Path]::GetFileName($TarballPath))..."
    if (-not (Test-Path $DestDir)) {
        New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    }

    # Strategy 1: bsdtar (built into Windows 10 1803+) handles .tar.xz natively.
    $tarCmd = Get-Command tar -ErrorAction SilentlyContinue
    if ($tarCmd) {
        & tar -xJf $TarballPath -C $DestDir | Out-Null
        if ($LASTEXITCODE -eq 0) {
            return
        }
        # Some Windows tars don't have xz; try the dual-tool approach.
        $xz = Get-Command xz -ErrorAction SilentlyContinue
        if ($xz) {
            $decompressed = Join-Path (Split-Path -Parent $TarballPath) ([System.IO.Path]::GetFileNameWithoutExtension($TarballPath))
            # Windows PowerShell redirects native stdout as text. Let xz
            # write the decompressed TAR directly to preserve binary bytes.
            & $xz.Path -d -k $TarballPath
            if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $decompressed -PathType Leaf)) {
                & tar -xf $decompressed -C $DestDir
                $tarExitCode = $LASTEXITCODE
                Remove-Item -LiteralPath $decompressed -ErrorAction SilentlyContinue
                if ($tarExitCode -eq 0) { return }
            }
        }
    }

    # Strategy 2: 7-Zip.
    $sevenZip = Get-Command 7z -ErrorAction SilentlyContinue
    if (-not $sevenZip) {
        $sevenZip = Get-Command "$env:ProgramFiles\7-Zip\7z.exe" -ErrorAction SilentlyContinue
    }
    if ($sevenZip) {
        $tarPath = Join-Path (Split-Path -Parent $TarballPath) ([System.IO.Path]::GetFileNameWithoutExtension($TarballPath))
        & $sevenZip.Path x $TarballPath "-o$(Split-Path -Parent $TarballPath)" -y | Out-Null
        if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $tarPath -PathType Leaf)) {
            & $sevenZip.Path x $tarPath "-o$DestDir" -y | Out-Null
            $tarExitCode = $LASTEXITCODE
            Remove-Item -LiteralPath $tarPath -ErrorAction SilentlyContinue
            if ($tarExitCode -eq 0) { return }
        }
    }

    Write-ErrorExit "xz decompression unavailable. Install bsdtar (Windows 10 1803+ ships one), or 7-Zip from https://7-zip.org/."
}

function Install-ReleasePayload {
    param([string]$PayloadDir, [string]$BinaryPath)
    # A previous ee.exe in the destination says nothing about this archive.
    $entries = @(Get-ChildItem -LiteralPath $PayloadDir -Recurse -Force -ErrorAction Stop)
    foreach ($entry in $entries) {
        if ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            throw "Unexpected link in release archive"
        }
    }
    $binaries = @($entries | Where-Object { $_.Name -eq $Script:BinaryName })
    if ($binaries.Count -ne 1 -or $binaries[0].PSIsContainer -or $binaries[0].Length -eq 0) {
        throw "Expected exactly one nonempty $Script:BinaryName in release archive"
    }
    Assert-InstallFileTarget -Path $BinaryPath
    Copy-Item -LiteralPath $binaries[0].FullName -Destination $BinaryPath -Force -ErrorAction Stop
}

# ───────────────────────────────────────────────────────────────────────────
# PATH
# ───────────────────────────────────────────────────────────────────────────

function Update-UserPath {
    param([string]$Dir)
    $current = [Environment]::GetEnvironmentVariable("PATH", "User")
    $segments = if ($current) { $current -split ";" } else { @() }
    if ($segments -contains $Dir) {
        Write-Info "$Dir already in user PATH"
        return
    }
    Write-Info "Adding $Dir to user PATH..."
    $newPath = if ($current) { "$current;$Dir" } else { $Dir }
    [Environment]::SetEnvironmentVariable("PATH", $newPath, "User")
    $env:PATH = "$env:PATH;$Dir"
    Write-Ok "PATH updated. Restart your terminal for new sessions to pick it up."
}

function Install-Completions {
    param([string]$BinaryPath)
    try {
        $helpOut = & $BinaryPath completion --help 2>&1
        if ($LASTEXITCODE -ne 0) {
            Write-Info "Shell completions: skipped (not supported in this build)"
            return
        }
    } catch {
        Write-Info "Shell completions: skipped (not supported in this build)"
        return
    }
    try {
        # Wait for successful, nonempty output before touching a working profile.
        $generated = @(& $BinaryPath completion powershell 2>$null)
        $completionExitCode = $LASTEXITCODE
        if ($completionExitCode -ne 0) {
            Write-Warning2 "Failed to write PowerShell completions (exit code $completionExitCode)"
            return
        }
        if ([string]::IsNullOrWhiteSpace(($generated -join "`n"))) {
            Write-Warning2 "PowerShell completion generation returned no output"
            return
        }
        $profileDir = Split-Path -Parent $PROFILE
        if (-not (Test-Path -LiteralPath $profileDir)) {
            New-Item -ItemType Directory -Path $profileDir -Force | Out-Null
        }
        $target = Join-Path $profileDir "ee-completion.ps1"
        Assert-InstallFileTarget -Path $target
        Set-Content -LiteralPath $target -Value $generated -Encoding UTF8 -ErrorAction Stop
        Write-Ok "PowerShell completions written to $target"
        Write-Info "Add this to your `$PROFILE: . `"$target`""
    } catch {
        Write-Warning2 "Failed to write PowerShell completions: $_"
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Self-test
# ───────────────────────────────────────────────────────────────────────────

function Invoke-SelfTest {
    param([string]$BinaryPath, [string]$TargetVersion)
    Write-Info "Running self-test"
    try {
        $versionOutput = @(& $BinaryPath --version 2>$null)
        $versionExitCode = $LASTEXITCODE
    } catch {
        Write-ErrorExit "Failed to run ee --version: $_"
    }
    if ($versionExitCode -ne 0) {
        Write-ErrorExit "ee --version failed with exit code $versionExitCode"
    }
    if ([string]::IsNullOrWhiteSpace(($versionOutput -join "`n"))) {
        Write-ErrorExit "ee --version returned no output"
    }
    if (-not (Test-VersionOutput -Lines $versionOutput -TargetVersion $TargetVersion)) {
        Write-ErrorExit "ee --version did not report a valid version matching the install request"
    }
    Write-Host "  $versionOutput"
    try {
        $doctor = & $BinaryPath doctor --json 2>&1
        if ($LASTEXITCODE -eq 0) {
            Write-Ok "ee doctor: pass"
        } else {
            Write-Warning2 "ee doctor reported issues — inspect with: ee doctor --json | ConvertFrom-Json"
        }
    } catch {
        Write-Warning2 "ee doctor returned non-JSON output (this is OK for first run)"
    }
}

function Get-InstallSemanticSmokeMode {
    if ([string]::IsNullOrWhiteSpace($env:EE_INSTALL_SEMANTIC_SMOKE)) { return "0" }
    return $env:EE_INSTALL_SEMANTIC_SMOKE.ToLowerInvariant()
}

function Test-InstallSemanticSmokeEnabled {
    $mode = Get-InstallSemanticSmokeMode
    return @("1", "true", "yes", "warn", "warning", "require", "required", "fail").Contains($mode)
}

function Test-InstallSemanticSmokeRequired {
    $mode = Get-InstallSemanticSmokeMode
    return @("1", "true", "yes", "require", "required", "fail").Contains($mode)
}

function Complete-SemanticSmokeFailure {
    param([string] $Message)
    if (Test-InstallSemanticSmokeRequired) {
        Write-ErrorExit $Message
    }
    Write-Warning2 $Message
}

function Read-SemanticSmokeResult {
    param([string]$Body, [string]$Operation)
    # ConvertFrom-Json can unwrap a one-element array in the pipeline.
    if (-not $Body.TrimStart().StartsWith("{")) { throw "Expected one ee response" }
    $response = $Body | ConvertFrom-Json -ErrorAction Stop
    if ($response.schema -isnot [string] -or $response.schema -cne "ee.response.v2" -or
        $response.success -isnot [bool] -or -not $response.success -or
        $null -ne $response.PSObject.Properties["error"] -or $response.data -isnot [pscustomobject]) {
        throw "Invalid ee response"
    }
    $data = $response.data
    if ($Operation -eq "model status") {
        if ($data.schema -isnot [string] -or $data.schema -cne "ee.model.status.v2") {
            throw "Expected model status"
        }
    } elseif ($data.command -isnot [string] -or $data.command -cne $Operation.Replace(" ", "_")) {
        throw "Unexpected ee command"
    }
    return $data
}

function Test-SemanticSmokeHit {
    param($Data, [string]$MemoryId)
    if (-not $MemoryId -or $Data.status -isnot [string] -or $Data.status -cne "success" -or
        $Data.errors -isnot [array] -or $Data.errors.Count -ne 0 -or
        $Data.request.sourceMode -isnot [string] -or $Data.request.sourceMode -cne "semantic_only" -or
        $Data.request.strictSourceMode -isnot [bool] -or -not $Data.request.strictSourceMode -or
        ($Data.resultCount -isnot [int] -and $Data.resultCount -isnot [long]) -or $Data.resultCount -ne 1 -or
        $Data.results -isnot [array] -or $Data.results.Count -ne 1) { return $false }
    $hit = $Data.results[0]
    if ($hit.memoryId -isnot [string] -or $hit.memoryId -cne $MemoryId -or
        $hit.docId -isnot [string] -or $hit.docId -cne $MemoryId -or
        $hit.source -isnot [string] -or $hit.source -cnotin @("semantic_fast", "semantic_quality")) { return $false }
    $semantic = if ($hit.source -ceq "semantic_fast") { $hit.fastScore } else { $hit.qualityScore }
    foreach ($score in @($hit.score, $semantic)) {
        if (($score -isnot [double] -and $score -isnot [int] -and $score -isnot [long]) -or
            [double]::IsNaN($score) -or [double]::IsInfinity($score)) { return $false }
    }
    return $true
}

function Invoke-SemanticFirstUseSmoke {
    param([string]$BinaryPath, [string]$SmokeRoot)
    if (-not (Test-InstallSemanticSmokeEnabled)) { return }

    Write-Info "Running semantic first-use smoke (EE_INSTALL_SEMANTIC_SMOKE=$(Get-InstallSemanticSmokeMode))"
    $stage = "workspace setup"
    try {
        # Explicit database and index settings override --workspace. Give only
        # the child a private profile and retain deliberate model inputs.
        $workspace = Join-Path $SmokeRoot "semantic-first-use-workspace"
        $info = [Diagnostics.ProcessStartInfo]::new()
        $info.FileName = (Get-Item -LiteralPath $BinaryPath -ErrorAction Stop).FullName
        $info.WorkingDirectory = (New-Item -ItemType Directory -Path $workspace -ErrorAction Stop).FullName
        $info.UseShellExecute = $false
        $info.RedirectStandardOutput = $true
        $info.RedirectStandardError = $true
        $info.StandardOutputEncoding = [Text.Encoding]::UTF8
        $info.EnvironmentVariables.Clear()
        foreach ($key in @("PATH", "SystemRoot", "WINDIR", "SystemDrive", "ComSpec", "PATHEXT",
                           "EE_EMBED_DOWNLOAD", "HTTPS_PROXY", "HTTP_PROXY",
                           "NO_PROXY", "SSL_CERT_FILE", "SSL_CERT_DIR")) {
            $value = [Environment]::GetEnvironmentVariable($key)
            if ($value) { $info.EnvironmentVariables[$key] = $value }
        }
        if ($env:EE_EMBED_MODEL_DIR) {
            # Resolve a relative cache before the child changes directory.
            $info.EnvironmentVariables["EE_EMBED_MODEL_DIR"] = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($env:EE_EMBED_MODEL_DIR)
        }
        foreach ($key in @("USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "XDG_DATA_HOME",
                           "XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR")) {
            $dir = Join-Path $SmokeRoot $key
            $info.EnvironmentVariables[$key] = (New-Item -ItemType Directory -Path $dir -ErrorAction Stop).FullName
        }
        $info.EnvironmentVariables["HOME"] = $info.EnvironmentVariables["USERPROFILE"]
        $info.EnvironmentVariables["TMP"] = $info.EnvironmentVariables["TEMP"]
        $info.EnvironmentVariables["TMPDIR"] = $info.EnvironmentVariables["TEMP"]

        # All arguments are constants. Paths with spaces stay out of the
        # command line, including on Windows PowerShell 5.1.
        $memoryId = $null
        $retrieved = $false
        :smoke foreach ($command in @(
            'init --workspace . --json',
            'remember --workspace . --level semantic --kind fact --tags "install-smoke,semantic" --json "Release installer semantic first-use smoke memory for bundled model2vec retrieval."',
            'index rebuild --workspace . --json',
            'model status --workspace . --json',
            'search --workspace . --source-mode semantic_only --strict-source-mode --limit 1 --relevance-floor 0 --json "bundled model2vec retrieval"'
        )) {
            $operation = ($command -split ' --', 2)[0]
            $stage = "ee $operation"
            $info.Arguments = $command
            $child = [Diagnostics.Process]::Start($info)
            try {
                # Drain both pipes concurrently. Diagnostics never enter JSON.
                $drain = $child.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
                $body = $child.StandardOutput.ReadToEnd()
                $child.WaitForExit()
                $null = $drain.GetAwaiter().GetResult()
                if ($child.ExitCode -ne 0) { throw "exit $($child.ExitCode)" }
            } finally {
                $child.Dispose()
            }
            $data = Read-SemanticSmokeResult -Body $body -Operation $operation
            switch ($operation) {
                "init" {
                    if ($data.status -isnot [string] -or $data.status -cne "created" -or
                        $data.actionErrors -isnot [array] -or $data.actionErrors.Count) { throw "Workspace not created" }
                }
                "remember" {
                    if ($data.persisted -isnot [bool] -or -not $data.persisted -or
                        $data.memoryId -isnot [string] -or $data.memoryId -cnotmatch '^mem_[0-7][0-9A-HJKMNP-TV-Z]{25}$') {
                        throw "Memory not persisted"
                    }
                    $memoryId = $data.memoryId
                }
                "index rebuild" {
                    if ($data.status -isnot [string] -or $data.status -cne "success" -or
                        $data.errors -isnot [array] -or $data.errors.Count -or
                        ($data.memories_indexed -isnot [int] -and $data.memories_indexed -isnot [long]) -or
                        $data.memories_indexed -ne 1) {
                        throw "Smoke memory not indexed"
                    }
                }
                "model status" {
                    $readiness = $data.modelLifecycle.semanticReadiness
                    if ($readiness.state -isnot [string] -or $readiness.state -cne "available" -or
                        $readiness.mode -isnot [string] -or $readiness.mode -cne "semantic" -or
                        $readiness.selectedModelId -isnot [string] -or [string]::IsNullOrWhiteSpace($readiness.selectedModelId)) {
                        break smoke
                    }
                }
                "search" {
                    $retrieved = Test-SemanticSmokeHit -Data $data -MemoryId $memoryId
                    if (-not $retrieved) { throw "Semantic search did not return the smoke memory" }
                }
            }
        }
    } catch {
        Complete-SemanticSmokeFailure "Semantic first-use smoke failed during $stage"
        return
    }
    if ($retrieved) {
        Write-Ok "Semantic first-use smoke: model status is semantic/available and search returned the saved memory"
    } else {
        Complete-SemanticSmokeFailure "Semantic first-use smoke did not reach semanticReadiness.state=available mode=semantic"
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Build-from-source path
# ───────────────────────────────────────────────────────────────────────────

function Invoke-FromSource {
    param([string]$DestDir, [string]$BinaryName, [string]$VersionTag)
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        Write-ErrorExit "git not found — required for -FromSource"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Write-ErrorExit "cargo not found — install Rust nightly via https://rustup.rs/ before using -FromSource"
    }
    $sourceRoot = Join-Path $env:TEMP "ee-source-$([guid]::NewGuid().ToString('N'))"
    $src = Join-Path $sourceRoot "eidetic_engine_cli"
    New-Item -ItemType Directory -Path $sourceRoot | Out-Null
    try {
        Write-Info "Cloning $Script:RepoOwner/$Script:RepoName ..."
        if ($VersionTag) {
            & git -c core.longpaths=true clone --depth 1 --branch $VersionTag --single-branch "https://github.com/$Script:RepoOwner/$Script:RepoName.git" $src 2>&1 | Out-Null
            if ($LASTEXITCODE -ne 0) {
                Write-ErrorExit "Could not clone requested release tag $VersionTag. Refusing to build a different revision; verify the version and try again."
            }

            # --branch accepts a branch as well as a tag. Prove that the
            # requested name is an exact release tag and that the checked-out
            # HEAD resolves to that tag's commit before compiling anything.
            $tagCommit = (& git -C $src rev-parse --verify "refs/tags/${VersionTag}^{commit}" 2>$null) -join ""
            if ($LASTEXITCODE -ne 0 -or -not $tagCommit) {
                Write-ErrorExit "Requested source revision $VersionTag is not an exact release tag. Refusing to build a branch or different revision."
            }
            $headCommit = (& git -C $src rev-parse --verify HEAD 2>$null) -join ""
            if ($LASTEXITCODE -ne 0 -or -not $headCommit -or $headCommit -ne $tagCommit) {
                Write-ErrorExit "Source checkout for $VersionTag does not match its release tag. Refusing to build an unverified revision."
            }
        } else {
            & git -c core.longpaths=true clone --depth 1 "https://github.com/$Script:RepoOwner/$Script:RepoName.git" $src 2>&1 | Out-Null
        }
        if ($LASTEXITCODE -ne 0) {
            Write-ErrorExit "git clone failed."
        }
        Write-Info "Checking whether locked source dependencies are needed ..."
        $checkoutHelper = Join-Path $src "scripts\checkout-franken-stack.ps1"
        if (-not (Test-Path -LiteralPath $checkoutHelper -PathType Leaf)) {
            Write-ErrorExit "Source checkout is missing $checkoutHelper"
        }
        & $checkoutHelper -DestinationRoot $sourceRoot

        Write-Info "Building ee (release profile)…"
        Push-Location $src
        try {
            & cargo build --release --locked
            if ($LASTEXITCODE -ne 0) {
                Write-ErrorExit "cargo build failed."
            }
        } finally {
            Pop-Location
        }

        # CARGO_TARGET_DIR may redirect the build output away from the
        # in-tree default. Probe the in-tree path first; if missing, ask
        # cargo where the binary landed.
        $built = Join-Path $src "target\release\$BinaryName"
        if (-not (Test-Path $built)) {
            Push-Location $src
            try {
                $meta = (& cargo metadata --no-deps --format-version 1 2>$null) -join ""
                if ($meta -and $meta -match '"target_directory":"([^"]+)"') {
                    $candidate = Join-Path $Matches[1] "release\$BinaryName"
                    if (Test-Path $candidate) { $built = $candidate }
                }
            } finally {
                Pop-Location
            }
        }
        if (-not (Test-Path $built)) {
            Write-ErrorExit "Build produced no $BinaryName at $built"
        }
        $target = Join-Path $DestDir $BinaryName
        Assert-InstallFileTarget -Path $target
        Copy-Item -LiteralPath $built -Destination $target -Force -ErrorAction Stop
        Write-Ok "Installed to $DestDir\$BinaryName (built from source)"
    } finally {
        Remove-Item -Recurse -Force $sourceRoot -ErrorAction SilentlyContinue
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Agent integration instructions
# ───────────────────────────────────────────────────────────────────────────

function Show-AgentIntegration {
    param(
        [System.Collections.Generic.List[string]]$Agents,
        [string]$BinaryPath
    )
    if ($NoConfigure -or $Quiet) { return }
    if ($Agents.Count -eq 0) { return }

    Write-Host ""
    if ($Script:Color) {
        Write-Host "Agent integration" -ForegroundColor Magenta
        Write-Host "ee is harness-agnostic — wire it into your agents at your own pace." -ForegroundColor DarkGray
    } else {
        Write-Host "Agent integration"
        Write-Host "ee is harness-agnostic — wire it into your agents at your own pace."
    }
    Write-Host ""

    if ($Agents -contains "Claude Code") {
        if ($Script:Color) { Write-Host "  -> Claude Code" -ForegroundColor Cyan } else { Write-Host "  -> Claude Code" }
        Write-Host "      Before substantial work:"
        Write-Host "        ee pack `"<task>`" --workspace . --max-tokens 4000 --format markdown"
        Write-Host "      Before editing a known path:"
        Write-Host "        ee recall --path <path> --workspace . --budget-tokens 400 --format markdown"
        Write-Host ""
    }
    if ($Agents -contains "Codex CLI") {
        if ($Script:Color) { Write-Host "  -> Codex CLI" -ForegroundColor Cyan } else { Write-Host "  -> Codex CLI" }
        Write-Host "      Before substantial work:"
        Write-Host "        ee pack `"<task>`" --workspace . --json"
        Write-Host ""
    }
    if ($Agents -contains "Gemini CLI") {
        if ($Script:Color) { Write-Host "  -> Gemini CLI" -ForegroundColor Cyan } else { Write-Host "  -> Gemini CLI" }
        Write-Host "      Before substantial work:"
        Write-Host "        ee pack `"<task>`" --workspace . --json"
        Write-Host ""
    }
    if ($Agents -contains "Cursor IDE") {
        if ($Script:Color) { Write-Host "  -> Cursor IDE" -ForegroundColor Cyan } else { Write-Host "  -> Cursor IDE" }
        Write-Host "      Before substantial work:"
        Write-Host "        ee pack `"<task>`" --workspace . --json"
        Write-Host ""
    }
    # Wrap in @() so a 0- or 1-match Where-Object result is always an array:
    # under Set-StrictMode -Version Latest, `.Count` on a scalar/$null throws
    # "property 'Count' cannot be found" — which previously reported a spurious
    # "Installation failed" after the binary was already installed.
    $other = @(@("Aider", "Continue", "GitHub Copilot CLI") | Where-Object { $Agents -contains $_ })
    if ($other.Count -gt 0) {
        if ($Script:Color) { Write-Host "  -> Aider / Continue / Copilot CLI" -ForegroundColor Cyan } else { Write-Host "  -> Aider / Continue / Copilot CLI" }
        Write-Host "      Call ee directly from your prompt setup:"
        Write-Host "        ee pack `"<task>`" --workspace . --json"
        Write-Host ""
    }
}

# ───────────────────────────────────────────────────────────────────────────
# Final summary
# ───────────────────────────────────────────────────────────────────────────

function Show-Summary {
    param([string]$BinaryPath, [string]$VersionTag, [string]$Target)
    if ($Quiet) { return }
    Write-Host ""
    if ($Script:Color) {
        Write-Host "ee is installed!" -ForegroundColor Green
    } else {
        Write-Host "ee is installed!"
    }
    Write-Host ""
    Write-Host "  Binary:     $BinaryPath"
    if ($VersionTag) { Write-Host "  Version:    $VersionTag" }
    Write-Host "  Target:     $Target"
    $invoke = "ee"
    if ($NoShellIntegration) {
        $invoke = "& '" + $BinaryPath.Replace("'", "''") + "'"
        Write-Host "  PATH and PowerShell profile unchanged. Use the installed path in place of ee."
    }
    Write-Host ""
    Write-Host "  Get started:"
    Write-Host "    $invoke init --workspace ."
    Write-Host "    $invoke pack `"<task>`" --workspace . --max-tokens 4000"
    Write-Host "    $invoke --help"
    Write-Host ""
    Write-Host "  Inspect health: $invoke doctor --json"
    Write-Host "  Uninstall:      Remove-Item -LiteralPath '$($BinaryPath.Replace("'", "''"))'"
    Write-Host "                  (config in %APPDATA%\ee\ persists; remove manually if desired)"
}

# ───────────────────────────────────────────────────────────────────────────
# Main
# ───────────────────────────────────────────────────────────────────────────

function Main {
    if ($NoVerify) {
        Write-ErrorExit "-NoVerify / EE_SKIP_VERIFY=1 is no longer supported: SHA256 verification cannot be skipped. Use -AllowUnverified only to explicitly accept a missing signature verifier."
    }
    if ($env:EE_INSTALL_REQUIRE_KEYLESS -and $env:EE_INSTALL_REQUIRE_KEYLESS -cnotmatch '^[01]$') {
        Write-ErrorExit "EE_INSTALL_REQUIRE_KEYLESS must be 0 or 1."
    }
    if ($AllowUnverified -and ($RequireProvenance -or $Script:RequireHistoricalKeyless)) {
        Write-ErrorExit "-AllowUnverified cannot be combined with -RequireProvenance / EE_REQUIRE_PROVENANCE=1 or EE_INSTALL_REQUIRE_KEYLESS=1."
    }
    if ($FromSource -and ($RequireProvenance -or $Script:RequireHistoricalKeyless)) {
        Write-ErrorExit "Required release verification cannot be combined with -FromSource: a source build has no signed release artifact to verify."
    }
    if ($ArtifactUrl -and -not $Version -and -not $FromSource) {
        Write-ErrorExit "-ArtifactUrl requires an explicit -Version to bind the release signature to the requested tag."
    }
    Write-Header

    # Agent scan first (informational only).
    $agents = Get-DetectedAgents
    Show-DetectedAgents -Agents $agents

    # Platform.
    $target = Get-PlatformTarget
    Write-Info "Platform: Windows / $target"

    # Default install dir.
    if (-not $InstallDir) {
        $InstallDir = Join-Path $env:LOCALAPPDATA "ee\bin"
    }
    Write-Info "Install directory: $InstallDir"

    # Version.
    if ($FromSource) {
        if (-not $Version) { $Version = "" }
    } else {
        if (-not $Version -and -not $ArtifactUrl) {
            $Version = Get-LatestVersion
            if ($Version -ceq $Script:HistoricalSigstoreTag) {
                Write-ErrorExit "Historical Sigstore releases require an explicit -Version $Script:HistoricalSigstoreTag. Refusing to select the historical trust root automatically."
            }
        }
    }
    if ($Version) { $Version = ConvertTo-TagName $Version }
    if ($Version) { Write-Info "Version: $Version" }
    if ($Script:RequireHistoricalKeyless -and $Version -cne $Script:HistoricalSigstoreTag) {
        Write-ErrorExit "EE_INSTALL_REQUIRE_KEYLESS=1 is supported only for the historical release $Script:HistoricalSigstoreTag. New releases require minisign epoch2."
    }

    # Asset URL.
    $tarballName  = "ee-$target.tar.xz"
    $sha256Name   = "$tarballName.sha256"
    $effectiveUrl = if ($ArtifactUrl) {
        $ArtifactUrl
    } elseif ($Version) {
        "https://github.com/$Script:RepoOwner/$Script:RepoName/releases/download/$Version/$tarballName"
    } else {
        $null
    }

    $binaryPath = Join-Path $InstallDir $Script:BinaryName

    # Already-installed short-circuit. Acquisition and locking stay skipped,
    # but idempotent shell integration and explicit verification still run.
    $reuse = -not $FromSource -and -not $Force -and -not $RequireProvenance -and
        -not $Script:RequireHistoricalKeyless -and $Version -and
        (Test-InstalledVersion -BinaryPath $binaryPath -TargetVersion $Version)
    if ($reuse) {
        Write-Ok "$Script:ProjectName $Version is already installed at $binaryPath"
        Write-Info "Use -Force to reinstall"
        if (-not $NoShellIntegration) {
            Update-UserPath -Dir $InstallDir
            Install-Completions -BinaryPath $binaryPath
        }
        if ($Verify) { Invoke-SelfTest -BinaryPath $binaryPath -TargetVersion $Version }
        if (-not (Test-InstallSemanticSmokeEnabled)) { return }
    }

    # Lock.
    if (-not $reuse) {
        Write-Info "Running preflight checks"
        Test-DiskSpace -Path $InstallDir -MinMb 20
        Test-WritePermission -Dir $InstallDir
        Test-Network -Url $effectiveUrl
        Lock-Acquire
    }
    try {
        try {
            $tempDir = Join-Path $env:TEMP "ee-install-$([guid]::NewGuid().ToString('N'))"
            New-Item -ItemType Directory -Path $tempDir -ErrorAction Stop | Out-Null
        } catch {
            if (-not $reuse) { throw }
            Complete-SemanticSmokeFailure "Semantic first-use smoke could not create a temporary directory"
            return
        }

        try {
            if ($reuse) {
                Invoke-SemanticFirstUseSmoke -BinaryPath $binaryPath -SmokeRoot $tempDir
                return
            }
            if ($FromSource) {
                Invoke-FromSource -DestDir $InstallDir -BinaryName $Script:BinaryName -VersionTag $Version
            } else {
                $tarballPath  = Join-Path $tempDir $tarballName
                $sha256Path   = Join-Path $tempDir $sha256Name

                Write-Info "Downloading $effectiveUrl"
                try {
                    Invoke-DownloadFile -Url $effectiveUrl -OutFile $tarballPath
                } catch {
                    Write-ErrorExit "Artifact download failed: $($_.Exception.Message). Refusing an automatic source build. Use -FromSource explicitly if you intend to build from source."
                }

                if (-not $Checksum) {
                    if (-not $ChecksumUrl) { $ChecksumUrl = "$effectiveUrl.sha256" }
                    Write-Info "Fetching checksum from $ChecksumUrl"
                    try {
                        Invoke-DownloadFile -Url $ChecksumUrl -OutFile $sha256Path
                        $Checksum = ((Get-Content $sha256Path -Raw).Trim() -split "\s+")[0]
                    } catch {
                        Write-ErrorExit "Could not fetch checksum: $($_.Exception.Message)"
                    }
                }
                Test-Sha256 -FilePath $tarballPath -ExpectedHash $Checksum
                $signatureVerified = Test-ReleaseSignature -FilePath $tarballPath -ArtifactUrl $effectiveUrl -VersionTag $Version
                if ($RequireProvenance -and -not $signatureVerified) {
                    Write-ErrorExit "Required archive signature was not verified."
                }
                Test-ReleaseProvenance -TarballPath $tarballPath -ArtifactUrl $effectiveUrl -VersionTag $Version -Target $target

                $payloadDir = Join-Path $tempDir "payload"
                New-Item -ItemType Directory -Path $payloadDir -ErrorAction Stop | Out-Null
                Expand-Tarball -TarballPath $tarballPath -DestDir $payloadDir
                Install-ReleasePayload -PayloadDir $payloadDir -BinaryPath $binaryPath
                Write-Ok "Installed to $binaryPath"
            }

            if (-not $NoShellIntegration) {
                Update-UserPath -Dir $InstallDir
                Install-Completions -BinaryPath $binaryPath
            }
            if ($Verify) { Invoke-SelfTest -BinaryPath $binaryPath -TargetVersion $Version }
            Invoke-SemanticFirstUseSmoke -BinaryPath $binaryPath -SmokeRoot $tempDir
            Show-AgentIntegration -Agents $agents -BinaryPath $binaryPath
            Show-Summary -BinaryPath $binaryPath -VersionTag $Version -Target $target
        }
        finally {
            Remove-Item -LiteralPath $tempDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    finally {
        if (-not $reuse) { Lock-Release }
    }
}

try {
    Main
} catch {
    Write-Host ""
    Write-Host "Installation failed: $_" -ForegroundColor Red
    # Only release a lock we own. The previous version unconditionally
    # deleted $Script:LockDir if it existed — that could clobber another
    # installer's live lock when Main died for unrelated reasons before
    # Lock-Acquire ran.
    if ($Script:LockOwned -and (Test-Path $Script:LockDir)) {
        Remove-Item -Recurse -Force $Script:LockDir -ErrorAction SilentlyContinue
    }
    exit 1
}
