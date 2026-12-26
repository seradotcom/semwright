# Semwright one-command installer for Windows (x64 and ARM64).
#
#   irm https://semwright.com/install.ps1 | iex
#
# What it does, in order, and nothing else:
#   1. picks the release ZIP for this CPU from GitHub Releases;
#   2. checks it against the release SHA256SUMS before extracting anything (integrity of
#      the download, not proof of publisher identity);
#   3. runs the bundle's own receipt-checked Install-Semwright.ps1 into
#      %LOCALAPPDATA%\Programs\Semwright (per user, no admin). Program files stay apart from
#      %LOCALAPPDATA%\Semwright, where the broker keeps its runtime, state and cache; a
#      receipt-owned install left there by an earlier version is removed once the AI apps
#      point at the new one, and its configuration, history and drivers are kept;
#   4. runs `semwright setup` (observe-only config, never overwrites);
#   5. registers Semwright in the MCP clients it finds (`semwright connect --detected`).
#
# It never asks for administrator rights, never edits PATH, the registry,
# services or security settings, and never changes the execution policy.
# The MCP entry starts the broker on demand with the observe-only policy.
#
# Environment: SEMWRIGHT_VERSION, SEMWRIGHT_NO_CONNECT=1, SEMWRIGHT_REPO.
& {
    Set-StrictMode -Version Latest
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

    $Repo = if ($env:SEMWRIGHT_REPO) { $env:SEMWRIGHT_REPO } else { 'seradotcom/semwright' }
    $Principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
    if ($Principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Run this installer from a normal (not elevated) PowerShell window.'
    }
    if (-not $env:LOCALAPPDATA) { throw 'LOCALAPPDATA is required.' }

    $Arch = switch ($env:PROCESSOR_ARCHITECTURE) {
        'AMD64' { 'x86_64' }
        'ARM64' { 'arm64' }
        default { throw "Unsupported CPU: $($env:PROCESSOR_ARCHITECTURE)" }
    }
    if ($env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') { $Arch = 'arm64' }

    $Version = $env:SEMWRIGHT_VERSION
    if (-not $Version) {
        $Latest = Invoke-RestMethod -UseBasicParsing "https://api.github.com/repos/$Repo/releases/latest"
        $Version = [string]$Latest.tag_name
    }
    $Version = $Version.TrimStart('v')
    if ($Version -notmatch '^[0-9A-Za-z.+-]+$') { throw "Invalid version: $Version" }

    # Program files only. %LOCALAPPDATA%\Semwright belongs to the broker (runtime, state, cache).
    $Prefix = Join-Path $env:LOCALAPPDATA 'Programs\Semwright'
    $Legacy = Join-Path $env:LOCALAPPDATA 'Semwright'
    $LegacyInstalled = Test-Path -LiteralPath (Join-Path $Legacy '.semwright-install-receipt')
    $Cli = Join-Path $Prefix 'bin\semwright.exe'
    $Installed = $null
    if (Test-Path -LiteralPath $Cli) {
        $Installed = ((& $Cli --version) -split '\s+')[-1]
    }

    function Remove-ReceiptInstall([string]$Path) {
        # Stop only this installation's own broker before removing its files.
        $Daemon = Join-Path $Path 'bin\semwrightd.exe'
        Get-Process -Name semwrightd -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $Daemon } | Stop-Process
        Start-Sleep -Seconds 1
        # Removes only unchanged receipt-owned files and refuses otherwise.
        & (Join-Path $Path 'Uninstall-Semwright.ps1') | Out-Null
    }

    if ($Installed -eq $Version) {
        Write-Host "Semwright $Version is already installed in $Prefix."
    } else {
        $Asset = "semwright-$Version-windows-$Arch.zip"
        $Base = "https://github.com/$Repo/releases/download/v$Version"
        $Work = Join-Path ([IO.Path]::GetTempPath()) ("semwright-install-" + [Guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $Work | Out-Null
        try {
            Write-Host "Downloading Semwright $Version for Windows $Arch..."
            Invoke-WebRequest -UseBasicParsing "$Base/SHA256SUMS" -OutFile (Join-Path $Work 'SHA256SUMS')
            Invoke-WebRequest -UseBasicParsing "$Base/$Asset" -OutFile (Join-Path $Work $Asset)
            $Expected = $null
            foreach ($Line in [IO.File]::ReadAllLines((Join-Path $Work 'SHA256SUMS'))) {
                if ($Line -match '^([0-9a-fA-F]{64})\s+\*?(\S+)$' -and $Matches[2] -eq $Asset) {
                    $Expected = $Matches[1].ToLowerInvariant()
                }
            }
            if (-not $Expected) { throw "$Asset is not listed in SHA256SUMS." }
            $Actual = (Get-FileHash -LiteralPath (Join-Path $Work $Asset) -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($Actual -ne $Expected) { throw "Checksum mismatch for $Asset; nothing was installed." }
            Write-Host "Download integrity checked (SHA-256 $Actual)."
            $Extract = Join-Path $Work 'x'
            Expand-Archive -LiteralPath (Join-Path $Work $Asset) -DestinationPath $Extract
            $Bundle = @(Get-ChildItem -LiteralPath $Extract -Directory)[0].FullName
            $Installer = Join-Path $Bundle 'Install-Semwright.ps1'
            if (-not (Test-Path -LiteralPath $Installer)) { throw 'Unexpected bundle layout.' }

            if (Test-Path -LiteralPath $Prefix) {
                if (-not (Test-Path -LiteralPath (Join-Path $Prefix 'Uninstall-Semwright.ps1'))) {
                    throw "$Prefix exists but is not a Semwright install; move it away and retry."
                }
                Write-Host "Upgrading from $(if ($Installed) { $Installed } else { 'an unknown version' })..."
                Remove-ReceiptInstall $Prefix
                if (Test-Path -LiteralPath $Prefix) {
                    throw "$Prefix still holds files that are not part of Semwright; move them away and retry."
                }
            }
            try {
                & $Installer -Prefix $Prefix | Out-Null
            } catch [System.Management.Automation.PSSecurityException] {
                throw ("Windows blocked the bundled installer script because of your PowerShell execution policy. " +
                    "This installer does not change or bypass that policy. Allow local scripts for your user " +
                    "(for example: Set-ExecutionPolicy -Scope CurrentUser RemoteSigned) or use an " +
                    "organization-approved method, then run this command again.")
            }
            Write-Host "Installed in $Prefix."
        } finally {
            Remove-Item -LiteralPath $Work -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    # Windows PowerShell 5.1 turns any stderr line of a native command into a terminating
    # error under 'Stop', even when it is redirected. Judge these calls by exit code only.
    # -HideOutput drops the CLI's normal output but keeps its errors on screen.
    function Invoke-Cli([string[]]$Arguments, [switch]$Quiet, [switch]$HideOutput) {
        $Previous = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        try {
            # Out-Host keeps the CLI's output out of this function's return value.
            if ($Quiet) { & $Cli @Arguments *> $null }
            elseif ($HideOutput) { & $Cli @Arguments | Out-Null }
            else { & $Cli @Arguments | Out-Host }
            return ($LASTEXITCODE -eq 0)
        } finally {
            $ErrorActionPreference = $Previous
        }
    }

    # Native exit codes never stop this script by themselves, so check this one.
    if (-not (Invoke-Cli @('setup') -HideOutput)) {
        throw ("semwright setup failed (exit code $LASTEXITCODE), so Semwright is not ready. " +
            "Run & `"$Cli`" setup to see why, then run this installer again.")
    }
    Write-Host 'Created the observe-only configuration (existing files were kept).'

    # Older releases have no `connect`.
    $CanConnect = Invoke-Cli @('connect', '--help') -Quiet
    $Connected = $false
    if ($env:SEMWRIGHT_NO_CONNECT -ne '1') {
        if ($CanConnect) {
            Write-Host ''
            Write-Host 'Connecting the AI apps found on this computer:'
            $Connected = Invoke-Cli @('connect', '--detected')
        } else {
            Write-Host "Semwright $Version cannot edit MCP clients yet. Follow these steps:"
            & $Cli setup
        }
    }

    if ($LegacyInstalled) {
        # Only once the AI apps point at the new location; otherwise they would lose Semwright.
        if ($Connected) {
            try {
                Remove-ReceiptInstall $Legacy
                Write-Host "Removed the previous program files from $Legacy (configuration, history and drivers were kept)."
            } catch {
                Write-Warning "The previous install in $Legacy was left in place: $($_.Exception.Message)"
            }
        } else {
            Write-Host "The previous install in $Legacy was kept because your AI apps may still use it."
            Write-Host "Remove it later with: & `"$(Join-Path $Legacy 'Uninstall-Semwright.ps1')`""
        }
    }

    Write-Host ''
    Write-Host 'Semwright is ready.'
    if ($Connected) {
        Write-Host 'Restart your AI app, then ask it: "Use Semwright to check what it can do on this computer."'
    }
    if ($CanConnect) { Write-Host "Connect another app later: & `"$Cli`" connect --help" }
    Write-Host 'No permissions were granted. Semwright starts in observe-only mode.'
    Write-Host "Uninstall: & `"$(Join-Path $Prefix 'Uninstall-Semwright.ps1')`""
}
