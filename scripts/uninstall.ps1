#Requires -Version 5.1
<#
.SYNOPSIS
  sfoltire uninstaller for Windows 10, Windows 11 and Windows 10/11 LTSC.

.DESCRIPTION
  One line (inspect first if you prefer):
    irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.ps1 | iex

  Local run:
    powershell -ExecutionPolicy Bypass -File .\scripts\uninstall.ps1

  Stops only the processes sfoltire itself started (tray, gateway, the
  portable PostgreSQL it installed and a tray-managed llama-server), removes
  harness entries, Start Menu shortcuts and the user PATH entry, and deletes
  the install directory. User data (%LOCALAPPDATA%\sfoltire: pgdata, logs,
  .env) is KEPT unless you confirm the [y/N] prompt (default No), pass -Yes,
  or pass -Purge. Re-running it when nothing is installed is harmless.

.PARAMETER Purge
  Delete the user data directory too, without asking.

.PARAMETER Yes
  Answer yes to every confirmation prompt (including deleting user data).

.PARAMETER KeepData
  Never delete the user data directory, even with -Yes.

.PARAMETER NonInteractive
  Never prompt. Destructive steps run only with -Yes or -Purge.

.PARAMETER NoMain
  Only define the functions; do not touch the console. Used by the tests.

  When this script is piped through `iex`, parameters cannot be passed
  directly; set $env:SFOLTIRE_UNINSTALL_PURGE, $env:SFOLTIRE_UNINSTALL_YES,
  $env:SFOLTIRE_UNINSTALL_KEEP_DATA or
  $env:SFOLTIRE_UNINSTALL_NONINTERACTIVE to '1' instead.
#>
[CmdletBinding()]
param(
    [switch]$Purge,
    [switch]$Yes,
    [switch]$KeepData,
    [switch]$NonInteractive,
    [switch]$NoMain
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
} catch {
    Write-Verbose "TLS 1.2 is not available on this .NET build: $_"
}

# The tests dot-source this file on hosts without a Windows profile.
if (-not $env:LOCALAPPDATA) {
    $env:LOCALAPPDATA = Join-Path ([System.IO.Path]::GetTempPath()) 'sfoltire-localappdata'
}

# Flags from the environment (the `irm | iex` path cannot take parameters).
if ($env:SFOLTIRE_UNINSTALL_PURGE -eq '1') { $Purge = $true }
if ($env:SFOLTIRE_UNINSTALL_YES -eq '1') { $Yes = $true }
if ($env:SFOLTIRE_UNINSTALL_KEEP_DATA -eq '1') { $KeepData = $true }
if ($env:SFOLTIRE_UNINSTALL_NONINTERACTIVE -eq '1') { $NonInteractive = $true }

$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\sfoltire'
$DataDir = Join-Path $env:LOCALAPPDATA 'sfoltire'
$GatewayExe = Join-Path $InstallDir 'sfoltire.exe'
$TrayExe = Join-Path $InstallDir 'sfoltire-tray.exe'
# Tools installed BY our installer (recorded by install.ps1). Only these are
# ever offered for removal below - never tools the user already had.
$InstalledToolsFile = Join-Path $DataDir 'installed-by-sfoltire.json'

# --- output ----------------------------------------------------------------
function Write-Step {
    param([string]$Text)
    Write-Host ''
    Write-Host "== $Text =="
}

function Write-Ok {
    param([string]$Text)
    Write-Host "  [ok] $Text"
}

function Write-Warn {
    param([string]$Text)
    Write-Host "  [!!] $Text"
}

function Write-Info {
    param([string]$Text)
    Write-Host "  -- $Text"
}

function Write-Fail {
    param([string]$Text)
    Write-Host "  [fail] $Text"
}

# --- input -----------------------------------------------------------------
function Test-UninstallInteractive {
    if ($NonInteractive) { return $false }
    return -not [Console]::IsInputRedirected
}

function Read-Choice {
    param([string]$Prompt, [string]$Default = '')
    if (-not (Test-UninstallInteractive)) {
        return $Default
    }
    try {
        $value = Read-Host $Prompt
        if ([string]::IsNullOrWhiteSpace($value)) { return $Default }
        return $value.Trim()
    } catch {
        return $Default
    }
}

# --- pure path helpers (unit-tested) ----------------------------------------
function Resolve-UninstallPaths {
    return [pscustomobject]@{
        InstallDir   = $InstallDir
        DataDir      = $DataDir
        PgDataDir    = Join-Path $DataDir 'pgdata'
        PgCtl        = Join-Path (Join-Path (Join-Path $InstallDir 'pgsql') 'bin') 'pg_ctl.exe'
        GatewayExe   = $GatewayExe
        TrayExe      = $TrayExe
        EmbedderJson = Join-Path $InstallDir 'embedder.json'
        DockerDir    = Join-Path $DataDir 'docker'
    }
}

# The user PATH without the given entries: trimmed, de-duplicated, order kept.
function Get-UserPathWithout {
    param(
        [string]$PathValue,
        [string[]]$Entries
    )
    $remove = @()
    foreach ($entry in @($Entries)) {
        if ($entry) { $remove += $entry.Trim().TrimEnd('\') }
    }
    $kept = @()
    foreach ($part in @($PathValue -split ';')) {
        $trimmed = $part.Trim()
        if (-not $trimmed) { continue }
        # Normalise trailing separators (but keep a drive root like C:\ intact).
        while ($trimmed.Length -gt 3 -and $trimmed.EndsWith('\')) {
            $trimmed = $trimmed.Substring(0, $trimmed.Length - 1)
        }
        if ($remove -contains $trimmed) { continue }
        if ($kept -contains $trimmed) { continue }
        $kept += $trimmed
    }
    return ($kept -join ';')
}

function Test-SafeDeletePath {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return $false }
    $full = $null
    try {
        $full = [System.IO.Path]::GetFullPath($Path)
    } catch {
        return $false
    }
    if (-not $full) { return $false }
    # Never a drive root or every well-known system location.
    if ($full -eq [System.IO.Path]::GetPathRoot($full)) { return $false }
    $sep = [System.IO.Path]::DirectorySeparatorChar
    if ($env:USERPROFILE -and ($full.TrimEnd($sep) -eq $env:USERPROFILE.TrimEnd($sep))) { return $false }
    foreach ($known in @(
            (Join-Path $env:SystemRoot 'System32'),
            $env:SystemRoot,
            $env:ProgramFiles
        )) {
        if ($known -and ($full.TrimEnd($sep) -eq $known.TrimEnd($sep))) { return $false }
    }
    # Only the two sfoltire roots (or paths below them) may be deleted.
    foreach ($root in @($InstallDir, $DataDir)) {
        $rootFull = [System.IO.Path]::GetFullPath($root).TrimEnd($sep)
        if ($full -eq $rootFull) { return $true }
        if ($full.StartsWith($rootFull + $sep)) { return $true }
    }
    return $false
}

# Tools our installer recorded (winget ids). Accepts the object form the
# installer writes plus a plain array of id strings.
function Get-RecordedExternalTools {
    param([string]$Path)
    $entries = @()
    if (-not (Test-Path $Path)) { return $entries }
    try {
        $parsed = Get-Content -Path $Path -Raw | ConvertFrom-Json
        foreach ($item in @($parsed)) {
            if ($null -eq $item) { continue }
            if ($item -is [string]) {
                $entries += [pscustomobject]@{ Id = $item; Name = $item }
            } elseif ($item.id) {
                $name = if ($item.name) { [string]$item.name } else { [string]$item.id }
                $entries += [pscustomobject]@{ Id = [string]$item.id; Name = $name }
            }
        }
    } catch {
        Write-Warn "could not read $Path; ignoring recorded tools"
    }
    return $entries
}

function Set-RecordedExternalTools {
    param([string]$Path, [object[]]$Entries)
    if ($Entries.Count -eq 0) {
        Remove-Item -Path $Path -Force -ErrorAction SilentlyContinue
        return
    }
    $objects = @($Entries | ForEach-Object { [pscustomobject]@{ id = $_.Id; name = $_.Name } })
    $json = ConvertTo-Json -InputObject $objects -Depth 3
    [System.IO.File]::WriteAllText($Path, $json, (New-Object System.Text.UTF8Encoding($false)))
}

# --- process helpers ---------------------------------------------------------
function Invoke-NativeQuiet {
    param([scriptblock]$Command)
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & $Command *> $null
        return $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previous
    }
}

# Quote one argument the way CommandLineToArgvW expects it.
function Format-NativeArgument {
    param([string]$Value)
    if ($null -eq $Value) { return '""' }
    if ($Value -notmatch '[\s"]') { return $Value }
    $builder = New-Object System.Text.StringBuilder
    [void]$builder.Append('"')
    $backslashes = 0
    foreach ($ch in $Value.ToCharArray()) {
        if ($ch -eq '\') {
            $backslashes++
            continue
        }
        if ($ch -eq '"') {
            [void]$builder.Append('\', ($backslashes * 2) + 1)
            [void]$builder.Append('"')
        } else {
            [void]$builder.Append('\', $backslashes)
            [void]$builder.Append($ch)
        }
        $backslashes = 0
    }
    [void]$builder.Append('\', $backslashes * 2)
    [void]$builder.Append('"')
    return $builder.ToString()
}

# Run a daemonizing native command (pg_ctl stop) with stdout/stderr
# redirected to temp disk files via cmd.exe, never pipes, so no detached
# process can inherit an open pipe handle and block the caller waiting for
# EOF. Verified on a real Win11 VM (PowerShell 5.1): Start-Process -Wait
# (with or without -RedirectStandardOutput) waits for stream EOF too and
# hangs; cmd.exe /c also silently refuses a quoted program path. Working
# form: bare exe leaf + WorkingDirectory, launched without -Wait, then
# WaitForExit with a bound. Returns the exit code (-1 on timeout).
function Invoke-NativeNoPipe {
    param(
        [string]$FilePath,
        [string[]]$Arguments
    )
    $outFile = Join-Path $env:TEMP ("sfoltire-" + [guid]::NewGuid().ToString('N') + '.out.log')
    $errFile = Join-Path $env:TEMP ("sfoltire-" + [guid]::NewGuid().ToString('N') + '.err.log')
    try {
        $quoted = ($Arguments | ForEach-Object { Format-NativeArgument -Value "$_" }) -join ' '
        $cmdLine = '{0} {1} >"{2}" 2>"{3}"' -f (Split-Path -Leaf $FilePath), $quoted, $outFile, $errFile
        $process = Start-Process -FilePath 'cmd.exe' -ArgumentList "/c $cmdLine" -WorkingDirectory (Split-Path -Parent $FilePath) -PassThru -WindowStyle Hidden
        # Poll instead of a single 90s WaitForExit so elapsed-seconds ticks keep
        # rendering while the native command runs (a silent minute looks frozen).
        $started = Get-Date
        $tick = 15
        $exited = $false
        while (-not $exited) {
            $exited = $process.WaitForExit(1000)
            if ($exited) { break }
            $elapsed = [int]((Get-Date) - $started).TotalSeconds
            if ($elapsed -ge 90) { break }
            if ($elapsed -ge $tick) {
                Write-Info "native command still running... ${elapsed}s"
                $tick += 15
            }
        }
        if (-not $exited) {
            Write-Warn "native command timed out after 90s; killing cmd pid $($process.Id)"
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
            return -1
        }
        return $process.ExitCode
    } finally {
        Remove-Item -Path $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
}

function Stop-InstalledProcess {
    param([string]$Name, [string]$ExePath)
    $stopped = $false
    foreach ($process in @(Get-Process -Name $Name -ErrorAction SilentlyContinue)) {
        try {
            if ($process.Path -eq $ExePath) {
                Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
                $stopped = $true
            }
        } catch {
            Write-Warn "could not stop $($process.ProcessName) (pid $($process.Id))"
        }
    }
    return $stopped
}

function Wait-ProcessesGone {
    param([string]$Name, [int]$Seconds = 10)
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        if (-not (Get-Process -Name $Name -ErrorAction SilentlyContinue)) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

# Stop only a llama-server started from the exact command recorded in
# embedder.json. A user's own llama-server (any other path) is never touched.
function Stop-ManagedEmbedder {
    param([string]$EmbedderJson)
    if (-not (Test-Path $EmbedderJson)) { return }
    $command = $null
    try {
        $parsed = Get-Content -Path $EmbedderJson -Raw | ConvertFrom-Json
        $command = $parsed.command
    } catch {
        Write-Warn "could not read $EmbedderJson; leaving any llama-server alone"
        return
    }
    if (-not $command) { return }
    Stop-InstalledProcess -Name 'llama-server' -ExePath $command | Out-Null
    Write-Ok "stopped tray-managed embedder ($command), if it was running"
}

# --- uninstall steps ---------------------------------------------------------
function Remove-UserPathEntry {
    param([string]$Dir)
    $current = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $current) { return }
    $updated = Get-UserPathWithout -PathValue $current -Entries @($Dir)
    if ($updated -eq $current) {
        Write-Info "$Dir is not on the user PATH"
        return
    }
    [Environment]::SetEnvironmentVariable('Path', $updated, 'User')
    Write-Ok "removed $Dir from the user PATH"
}

function Remove-Tree {
    param([string]$Path, [string]$Label)
    if (-not (Test-Path $Path)) {
        Write-Info "$Label already gone: $Path"
        return
    }
    if (-not (Test-SafeDeletePath -Path $Path)) {
        Write-Warn "refusing to delete $Path (outside the sfoltire directories)"
        return
    }
    try {
        Remove-Item -Path $Path -Recurse -Force -ErrorAction Stop
        Write-Ok "deleted $Label ($Path)"
    } catch {
        Write-Warn "could not delete $Path`: $($_.Exception.Message)"
    }
}

function Test-EveryDeleteConfirmed {
    return ($Yes -or $Purge)
}

function Find-SfoltireComposeFile {
    param(
        [string]$DataRoot,
        [string]$DockerSubDir = '',
        [string]$WorkingDir = (Get-Location).Path
    )
    $names = @('docker-compose.yml', 'compose.yml', 'docker-compose.yaml', 'compose.yaml')
    $ownedDirs = @()
    if (-not [string]::IsNullOrWhiteSpace($DataRoot)) { $ownedDirs += $DataRoot }
    if (-not [string]::IsNullOrWhiteSpace($DockerSubDir)) { $ownedDirs += $DockerSubDir }
    foreach ($base in $ownedDirs) {
        foreach ($name in $names) {
            $candidate = Join-Path $base $name
            if (Test-Path $candidate) { return $candidate }
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($WorkingDir)) {
        foreach ($name in $names) {
            $candidate = Join-Path $WorkingDir $name
            if (Test-Path $candidate) {
                try {
                    $content = Get-Content -Path $candidate -Raw -ErrorAction SilentlyContinue
                    if ($content -match 'sfoltire') { return $candidate }
                } catch {
                    Write-Verbose "could not inspect ${candidate}: $_"
                }
            }
        }
    }
    return $null
}

function Invoke-DockerDownOffer {
    param(
        [string]$DataRoot,
        [string]$ComposeDir
    )
    $composeFile = Find-SfoltireComposeFile -DataRoot $DataRoot -DockerSubDir $ComposeDir
    if (-not $composeFile) { return }
    $dir = Split-Path -Parent $composeFile
    if (-not (Get-Command 'docker' -ErrorAction SilentlyContinue)) {
        Write-Info "a Compose stack exists at $dir but docker is not on PATH; left untouched"
        return
    }
    $doDown = $false
    if (Test-EveryDeleteConfirmed) {
        $doDown = $true
    } elseif (Test-UninstallInteractive) {
        $answer = Read-Choice -Prompt "stop & remove sfoltire Docker containers in ${dir}? [Y/n]" -Default 'y'
        $doDown = ($answer -notmatch '^(n|no|b|back)$')
    } else {
        Write-Info "non-interactive: leaving the Compose stack in $dir untouched (run 'docker compose down' yourself)"
        return
    }
    if (-not $doDown) {
        Write-Info 'Compose stack left running'
        return
    }
    $deleteVolumes = $false
    if (-not $KeepData) {
        if ($Purge) {
            $deleteVolumes = $true
        } elseif (Test-UninstallInteractive) {
            $v1 = Read-Choice -Prompt "also delete Docker volumes in ${dir} (deletes the database volume)? [y/N]" -Default 'n'
            if ($v1 -match '^(y|yes)$') {
                $v2 = Read-Choice -Prompt 'really delete the Docker database volume? Last confirmation. [y/N]' -Default 'n'
                $deleteVolumes = ($v2 -match '^(y|yes)$')
            }
        }
    } else {
        Write-Info '-KeepData: keeping Docker volumes'
    }
    try {
        Push-Location $dir
        if ($deleteVolumes) {
            & docker compose down -v
            Write-Ok "Compose stack stopped and volumes removed ($dir)"
        } else {
            & docker compose down
            Write-Ok "Compose stack stopped ($dir, volumes kept)"
        }
    } catch {
        Write-Warn "docker compose down failed: $($_.Exception.Message)"
    } finally {
        Pop-Location
    }
}

function Invoke-Uninstall {
    $paths = Resolve-UninstallPaths
    Write-Step 'Uninstall sfoltire (Windows)'
    # Capture recorded tools NOW: step 7 may delete the data dir (and the
    # tracking file inside it) before the step-9 offer below.
    $recordedTools = @(Get-RecordedExternalTools -Path $InstalledToolsFile)

    # 0) Confirming the uninstall itself defaults to Yes: Enter proceeds.
    #    (User data further down keeps its safe [y/N] default.)
    if (-not (Test-EveryDeleteConfirmed) -and (Test-UninstallInteractive)) {
        $answer = Read-Choice -Prompt 'uninstall sfoltire from this machine? [Y/n]' -Default 'y'
        if ($answer -match '^(n|no|b|back)$') {
            Write-Info 'uninstall canceled; nothing was changed'
            return
        }
    }

    # 1) Graceful process stop: tray first (it owns the gateway), then gateway.
    Stop-InstalledProcess -Name 'sfoltire-tray' -ExePath $paths.TrayExe | Out-Null
    Stop-InstalledProcess -Name 'sfoltire' -ExePath $paths.GatewayExe | Out-Null
    if (Wait-ProcessesGone -Name 'sfoltire-tray') {
        Write-Ok 'sfoltire-tray stopped'
    }
    if (Wait-ProcessesGone -Name 'sfoltire') {
        Write-Ok 'sfoltire stopped'
    }

    # 2) Managed PostgreSQL: clean fast stop only, never a hard kill. Ours only:
    #    both the cluster marker and our pg_ctl.exe must exist.
    $pgVersion = Join-Path $paths.PgDataDir 'PG_VERSION'
    if ((Test-Path $pgVersion) -and (Test-Path $paths.PgCtl)) {
        $code = Invoke-NativeNoPipe -FilePath $paths.PgCtl -Arguments @('stop', '-D', $paths.PgDataDir, '-m', 'fast', '-w', '-t', '15')
        if ($code -eq 0) {
            Write-Ok 'portable PostgreSQL stopped cleanly (pg_ctl stop -m fast)'
        } else {
            Write-Warn "pg_ctl stop exited with $code; if PostgreSQL is stuck, stop it from its own bin directory"
        }
    } else {
        Write-Info 'no managed portable PostgreSQL found; nothing to stop'
    }
    Stop-ManagedEmbedder -EmbedderJson $paths.EmbedderJson
    Stop-ManagedEmbedder -EmbedderJson (Join-Path $paths.DataDir 'embedder.json')

    # 3) Harness entries (MCP + Agent Skill), sfoltire entries only.
    if (Test-Path $paths.GatewayExe) {
        $code = Invoke-NativeQuiet {
            & $paths.GatewayExe integrate --uninstall --all
        }
        if ($code -eq 0) {
            Write-Ok 'harness entries removed (integrate --uninstall --all)'
        } else {
            Write-Warn "integrate --uninstall exited with $code"
        }
    } else {
        Write-Info 'sfoltire.exe not found; skipping harness cleanup'
    }

    # 4) Start Menu + Startup shortcuts.
    if (Test-Path $paths.TrayExe) {
        try {
            # --quiet: never block on the tray's modal MessageBox.
            $process = Start-Process -FilePath $paths.TrayExe -ArgumentList '--uninstall-shortcuts', '--quiet' -Wait -PassThru
            if ($process.ExitCode -eq 0) {
                Write-Ok 'Start Menu shortcuts removed'
            } else {
                Write-Warn "tray shortcut removal exited with $($process.ExitCode)"
            }
        } catch {
            Write-Warn "could not run the tray shortcut helper: $($_.Exception.Message)"
        }
    } else {
        Write-Info 'sfoltire-tray.exe not found; skipping shortcut removal'
    }

    # 5) User PATH (only our entry).
    Remove-UserPathEntry -Dir $paths.InstallDir

    # 6) Install directory (binaries, portable pgsql, launchers, embedder.json).
    #    Removing sfoltire itself defaults to Yes, like the gate above.
    $deleteInstall = (Test-EveryDeleteConfirmed)
    if (-not $deleteInstall -and (Test-UninstallInteractive)) {
        $answer = Read-Choice -Prompt "delete $($paths.InstallDir) ? [Y/n]" -Default 'y'
        $deleteInstall = ($answer -notmatch '^(n|no|b|back)$')
    }
    if ($deleteInstall) {
        Remove-Tree -Path $paths.InstallDir -Label 'install directory'
    } else {
        Write-Info "kept: $($paths.InstallDir)"
    }

    # 7) Docker Compose stack (MUST run BEFORE deleting DataDir, where docker-compose.yml lives).
    Invoke-DockerDownOffer -DataRoot $paths.DataDir -ComposeDir $paths.DockerDir

    # 8) User data: pgdata, logs, .env, models, cache. Never without explicit yes.
    $deleteData = $false
    if ($Purge -and -not $KeepData) {
        $deleteData = $true
    } elseif ($Yes -and -not $KeepData) {
        $deleteData = $true
    } elseif ((Test-UninstallInteractive) -and -not $KeepData) {
        $answer = Read-Choice -Prompt "also delete user data in $($paths.DataDir) (pgdata, logs, .env, models)? [y/N] (default: keep data)" -Default 'n'
        $deleteData = ($answer -match '^(y|yes)$')
    }
    if ($deleteData) {
        Remove-Tree -Path $paths.DataDir -Label 'user data directory'
    } else {
        Write-Info "kept user data: $($paths.DataDir) (re-run with -Purge to remove it)"
    }

    # 9) External tools OUR installer installed (recorded at install time):
    #    offer removal. Tools the user already had are never listed or touched.
    $recorded = $recordedTools
    if ($recorded.Count -gt 0) {
        $labels = ($recorded | ForEach-Object { "$($_.Name) ($($_.Id))" }) -join ', '
        $removeTools = $false
        if ($Yes -or $Purge) {
            $removeTools = $true
        } elseif (Test-UninstallInteractive) {
            $answer = Read-Choice -Prompt "also uninstall external tools installed by sfoltire ($labels)? [y/N]" -Default 'n'
            $removeTools = ($answer -match '^(y|yes)$')
        }
        if ($removeTools) {
            if (Get-Command 'winget' -ErrorAction SilentlyContinue) {
                $remaining = @()
                foreach ($tool in $recorded) {
                    Write-Info "winget uninstall -e --id $($tool.Id)"
                    $wingetArgs = @('uninstall', '-e', '--id', $tool.Id, '--silent',
                        '--accept-source-agreements', '--accept-package-agreements')
                    try {
                        $process = Start-Process -FilePath 'winget' -ArgumentList $wingetArgs -Wait -PassThru -NoNewWindow
                        if ($process.ExitCode -eq 0) {
                            Write-Ok "uninstalled $($tool.Name)"
                        } else {
                            Write-Warn "winget uninstall of $($tool.Name) exited with $($process.ExitCode); keeping it recorded"
                            $remaining += $tool
                        }
                    } catch {
                        Write-Warn "could not uninstall $($tool.Name): $($_.Exception.Message)"
                        $remaining += $tool
                    }
                }
                Set-RecordedExternalTools -Path $InstalledToolsFile -Entries $remaining
            } else {
                Write-Warn "winget is not available; remove these tools manually: $labels"
            }
        } else {
            Write-Info "kept external tools installed by sfoltire: $labels"
        }
    }

    Write-Step 'Uninstall sfoltire finished'
    Write-Info 'your other harnesses, models and PostgreSQL installs were not touched'
}

if ($NoMain -or $env:SFOLTIRE_NO_MAIN -eq '1') {
    return
}
Invoke-Uninstall
