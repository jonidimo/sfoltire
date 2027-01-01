#Requires -Version 5.1
<#
.SYNOPSIS
  sfoltire installer for Windows 10, Windows 11 and Windows 10/11 LTSC.

.DESCRIPTION
  One line (inspect first if you prefer):
    irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex

  Local run:
    powershell -ExecutionPolicy Bypass -File .\scripts\install.ps1

  The native binary path installs under %LOCALAPPDATA%\Programs\sfoltire and
  needs no Administrator rights. Docker Desktop / WSL2 Engine and the LTSC
  helper say when they need elevation; the installer never elevates silently.

  Every menu and prompt accepts `b` (back) and the main menu accepts `q` (quit).

.PARAMETER NonInteractive
  Never prompt; print the detection header and exit.

.PARAMETER Native
  Run the full native stack (portable PostgreSQL 17 + pgvector + embedder +
  binaries) without opening the menu. Used by the de-elevation helper.

.PARAMETER Docker
  Run the Full Docker Stack directly without opening the menu.

.PARAMETER Auto
  Run the recommended full native setup automatically without opening the menu.

.PARAMETER Manual
  Skip the 1-Enter recommended prompt and open the full numbered menu directly.

.PARAMETER NoMain
  Only define the functions; do not touch the console. Used by the tests.
#>
[CmdletBinding()]
param(
    [switch]$NonInteractive,
    [switch]$Auto,
    [switch]$Manual,
    [switch]$Native,
    [switch]$Docker,
    [switch]$Update,
    [switch]$NoMain
)

$ErrorActionPreference = 'Stop'
# Invoke-WebRequest is dramatically faster on PowerShell 5.1 without the bar.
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

$Repo = 'jonidimo/sfoltire'
$RawBase = "https://raw.githubusercontent.com/$Repo/main"
$ApiLatest = "https://api.github.com/repos/$Repo/releases/latest"
$InstallDir = Join-Path $env:LOCALAPPDATA 'Programs\sfoltire'
$DataDir = Join-Path $env:LOCALAPPDATA 'sfoltire'
$GatewayExe = Join-Path $InstallDir 'sfoltire.exe'
$TrayExe = Join-Path $InstallDir 'sfoltire-tray.exe'
$WebUi = 'http://127.0.0.1:8083'
$DockerDesktopUrl = 'https://www.docker.com/products/docker-desktop/'
$LlamaCppUrl = 'https://github.com/ggml-org/llama.cpp/releases'
$ComposeUrl = 'https://docs.docker.com/compose/install/'

# Portable PostgreSQL 17 for the no-Docker native stack. The archive ships
# CRLF-free `pgsql/` at its root; pgvector comes from our own release asset.
$PgMinor = '17.12'
$PgZipName = "postgresql-$PgMinor-1-windows-x64-binaries.zip"
$PgZipUrl = "https://get.enterprisedb.com/postgresql/$PgZipName"
$PgZipSha256 = 'a2cd8a774389347b70be7748ac4a37ef43cb6ee539c5fc3e85ae264b15e4a04c'
$PgPort = 5433
$PgUser = 'sfoltire'
$PgDatabase = 'sfoltire'
$PgRoot = Join-Path $InstallDir 'pgsql'
$PgDataDir = Join-Path $DataDir 'pgdata'
$PgLogDir = Join-Path $DataDir 'logs'
$PgVectorAsset = 'sfoltire-pgvector-pg17-win64.zip'
# External tools THIS installer installed via winget (package ids). The
# uninstaller offers to remove exactly these - never pre-existing tools.
$InstalledToolsFile = Join-Path $DataDir 'installed-by-sfoltire.json'
$script:LastAnswerBack = $false
$VcRedistUrl = 'https://aka.ms/vs/17/release/vc_redist.x64.exe'
$UninstallUrl = "$RawBase/scripts/uninstall.ps1"

# --- output & visual theme (pure ASCII source for PS 5.1 locale safety) ----
function Initialize-ConsoleEncoding {
    try {
        if (-not [Console]::IsOutputRedirected) {
            [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
        }
    } catch {
        Write-Verbose "could not set Console.OutputEncoding: $_"
    }
}

function Test-UnicodeBannerSupported {
    param(
        [bool]$HasNoColor = (Test-Path Env:NO_COLOR),
        [string]$WtSession = $env:WT_SESSION,
        [string]$TermProgram = $env:TERM_PROGRAM,
        [bool]$OutputRedirected = $false
    )
    if ($HasNoColor) { return $false }
    if ($OutputRedirected) { return $false }
    if (-not [string]::IsNullOrWhiteSpace($WtSession)) { return $true }
    if ($TermProgram -match '^(vscode|WezTerm|Alacritty|WarpTerminal|mintty)$') { return $true }
    return $false
}

function Format-Banner {
    param([bool]$Unicode = $false)
    if ($Unicode) {
        $tl = [char]0x256D; $tr = [char]0x256E; $bl = [char]0x2570; $br = [char]0x256F
        $hz = ([string][char]0x2500) * 3; $vt = [char]0x2502
        $brMark = [char]0x280F; $dot = [char]0x00B7; $arr = [char]0x2192
        return @(
            "  $tl$hz$tr"
            "  $vt $brMark $vt  sfoltire  $dot  offline context gateway & truth ledger"
            "  $bl$hz$br  Your AI App $arr sfoltire (:8083) $arr Your Local AI"
        ) -join "`n"
    }
    return @(
        '  +---+'
        '  | S |  sfoltire  -  offline context gateway & truth ledger'
        '  +---+  Your AI App -> sfoltire (:8083) -> Your Local AI'
    ) -join "`n"
}

function Format-ReadyBox {
    param(
        [string]$Mode = 'Full Native',
        [string]$WebUiUrl = 'http://127.0.0.1:8083',
        [string]$UpstreamUrl = 'http://127.0.0.1:8080/v1',
        [int]$ElapsedSeconds = 0,
        [bool]$Unicode = $false
    )
    $proxyUrl = "$WebUiUrl/v1"
    $mcpUrl = "$WebUiUrl/mcp"
    $elapsedTag = if ($ElapsedSeconds -gt 0) { " ($Mode - ${ElapsedSeconds}s)" } else { " ($Mode)" }
    if ($Unicode) {
        $tl = [char]0x256D; $tr = [char]0x256E; $bl = [char]0x2570; $br = [char]0x256F
        $ml = [char]0x251C; $mr = [char]0x2524; $vt = [char]0x2502
        $bar = ([string][char]0x2500) * 62
        return @(
            "  $tl$bar$tr"
            "  $vt  Ready$elapsedTag"
            "  $ml$bar$mr"
            "  $vt  Web UI       : $WebUiUrl"
            "  $vt  OpenAI Proxy : $proxyUrl"
            "  $vt                 (paste into OpenCode / Pi / Cherry Studio)"
            "  $vt  Claude Code  : $WebUiUrl  +  MCP $mcpUrl"
            "  $vt  Upstream LLM : $UpstreamUrl"
            "  $bl$bar$br"
        ) -join "`n"
    }
    return @(
        '  +--------------------------------------------------------------+'
        "  |  Ready$elapsedTag"
        '  +--------------------------------------------------------------+'
        "  |  Web UI       : $WebUiUrl"
        "  |  OpenAI Proxy : $proxyUrl"
        '  |                 (paste into OpenCode / Pi / Cherry Studio)'
        "  |  Claude Code  : $WebUiUrl  +  MCP $mcpUrl"
        "  |  Upstream LLM : $UpstreamUrl"
        '  +--------------------------------------------------------------+'
    ) -join "`n"
}

function Write-Step {
    param([string]$Text)
    Write-Host ""
    if (Test-Path Env:NO_COLOR) {
        Write-Host "== $Text =="
    } else {
        Write-Host "== $Text ==" -ForegroundColor Cyan
    }
}
function Write-StepNumber {
    param([int]$Current, [int]$Total, [string]$Text)
    Write-Host ""
    if (Test-Path Env:NO_COLOR) {
        Write-Host "[$Current/$Total] $Text"
    } else {
        Write-Host "[$Current/$Total] $Text" -ForegroundColor Cyan
    }
}
function Write-Ok {
    param([string]$Text)
    if (Test-Path Env:NO_COLOR) { Write-Host "  [ok] $Text" }
    else { Write-Host "  [ok] $Text" -ForegroundColor Green }
}
function Write-Warn {
    param([string]$Text)
    if (Test-Path Env:NO_COLOR) { Write-Host "  [!!] $Text" }
    else { Write-Host "  [!!] $Text" -ForegroundColor Yellow }
}
function Write-Info {
    param([string]$Text)
    if (Test-Path Env:NO_COLOR) { Write-Host "  --  $Text" }
    else { Write-Host "  --  $Text" -ForegroundColor DarkGray }
}
function Write-Fail {
    param([string]$Text)
    if (Test-Path Env:NO_COLOR) { Write-Host "error: $Text" }
    else { Write-Host "error: $Text" -ForegroundColor Red }
}

function Test-InteractiveHost {
    if ($NonInteractive) { return $false }
    return -not [Console]::IsInputRedirected
}

function Resolve-NativeExitCode {
    param([object]$ExitCode)
    if ($null -eq $ExitCode) { return -1 }
    $text = "$ExitCode".Trim()
    if ($text -eq '') { return -1 }
    $parsed = 0
    if ([int]::TryParse($text, [ref]$parsed)) { return $parsed }
    return -1
}

function Format-SpinnerLine {
    param([string]$Label, [int]$Seconds)
    return "  --  ${Label}... / ${Seconds}s"
}

function Wait-ProcessWithSpinner {
    param(
        [System.Diagnostics.Process]$Process,
        [string]$Label,
        [int]$PollMilliseconds = 250,
        [bool]$Interactive = (Test-InteractiveHost)
    )
    $started = Get-Date
    $lastPrinted = -1
    try { $null = $Process.Handle } catch { }
    if ($Interactive) {
        $line = Format-SpinnerLine -Label $Label -Seconds 0
        Write-Host -NoNewline ("`r" + $line)
        $lastPrinted = 0
    } else {
        Write-Info "$Label..."
    }
    while (-not $Process.WaitForExit($PollMilliseconds)) {
        if ($Interactive) {
            $elapsed = [int]((Get-Date) - $started).TotalSeconds
            if ($elapsed -ne $lastPrinted) {
                $line = Format-SpinnerLine -Label $Label -Seconds $elapsed
                Write-Host -NoNewline ("`r" + $line)
                $lastPrinted = $elapsed
            }
        }
    }
    # Windows PowerShell 5.1 (.NET 4.8): after WaitForExit(ms) returns true,
    # force the full parameterless WaitForExit and Refresh before reading
    # ExitCode; otherwise ExitCode can still be null -> bogus -1.
    $null = $Process.WaitForExit()
    $Process.Refresh()
    $exitCode = Resolve-NativeExitCode -ExitCode $Process.ExitCode
    $elapsed = [int]((Get-Date) - $started).TotalSeconds
    if ($Interactive) {
        $width = [Math]::Max(80, (Format-SpinnerLine -Label $Label -Seconds $elapsed).Length + 2)
        Write-Host -NoNewline ("`r" + (' ' * $width) + "`r")
    }
    if ($exitCode -eq 0) {
        Write-Ok "$Label ($($elapsed)s)"
    } else {
        Write-Warn "$Label failed (exit $exitCode, $($elapsed)s)"
    }
    return $exitCode
}

function Get-ProcessOutputTail {
    param(
        [string]$Path,
        [int]$MaxLines = 20,
        [int]$MaxChars = 4000
    )
    if (-not $Path -or -not [System.IO.File]::Exists($Path)) { return '' }
    try {
        $text = [System.IO.File]::ReadAllText($Path)
    } catch {
        return ''
    }
    if (-not $text) { return '' }
    $lines = @($text -split "`r?`n")
    if ($lines.Count -gt $MaxLines) {
        $lines = @($lines[($lines.Count - $MaxLines)..($lines.Count - 1)])
    }
    $tail = ($lines -join "`n").Trim()
    if ($tail.Length -gt $MaxChars) {
        $tail = $tail.Substring($tail.Length - $MaxChars)
    }
    return $tail
}

function Write-ProcessFailureTail {
    param(
        [string]$Label,
        [string]$StdOutTail = '',
        [string]$StdErrTail = ''
    )
    if ($StdErrTail) {
        Write-Warn "$Label stderr tail:"
        foreach ($line in @($StdErrTail -split "`n")) { Write-Warn "  $line" }
    }
    if ($StdOutTail) {
        Write-Warn "$Label stdout tail:"
        foreach ($line in @($StdOutTail -split "`n")) { Write-Warn "  $line" }
    }
}

# Launch a process with ProcessStartInfo (UseShellExecute=false,
# CreateNoWindow=true), cache Handle immediately (PS 5.1 ExitCode bug),
# redirect stdout/stderr to temp files (no pipes, no console collision),
# drive Wait-ProcessWithSpinner, and print output tails on nonzero exit.
function Invoke-TrackedProcess {
    param(
        [string]$FilePath,
        [string]$Arguments = '',
        [string]$WorkingDirectory = '',
        [string]$Label,
        [int]$PollMilliseconds = 250,
        [bool]$Interactive = (Test-InteractiveHost)
    )
    $tempRoot = $env:TEMP
    if (-not $tempRoot) { $tempRoot = [System.IO.Path]::GetTempPath() }
    $outFile = Join-Path $tempRoot ("sfoltire-proc-" + [guid]::NewGuid().ToString('N') + '.out.log')
    $errFile = Join-Path $tempRoot ("sfoltire-proc-" + [guid]::NewGuid().ToString('N') + '.err.log')
    try {
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $comspec = $env:ComSpec
        if (-not $comspec -and $env:SystemRoot) {
            $candidate = Join-Path $env:SystemRoot 'cmd.exe'
            if (Test-Path -LiteralPath $candidate -PathType Leaf) { $comspec = $candidate }
        }
        if ($comspec) {
            $inner = '"' + $FilePath + '"'
            if ($Arguments) { $inner += ' ' + $Arguments }
            $psi.FileName = $comspec
            $psi.Arguments = '/d /s /c "' + $inner + ' > "' + $outFile + '" 2> "' + $errFile + '""'
        } else {
            # POSIX shell fallback so portable pwsh tests can exercise this path.
            $sq = { param([string]$Text) "'" + $Text.Replace("'", "'\''") + "'" }
            $inner = (& $sq $FilePath)
            if ($Arguments) { $inner += ' ' + $Arguments }
            $shellCommand = $inner + ' > ' + (& $sq $outFile) + ' 2> ' + (& $sq $errFile)
            $psi.FileName = '/bin/sh'
            if ($psi.PSObject.Properties['ArgumentList']) {
                [void]$psi.ArgumentList.Add('-c')
                [void]$psi.ArgumentList.Add($shellCommand)
            } else {
                $psi.Arguments = '-c ' + (& $sq $shellCommand)
            }
        }
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        if ($WorkingDirectory) { $psi.WorkingDirectory = $WorkingDirectory }
        $process = [System.Diagnostics.Process]::Start($psi)
        if (-not $process) { throw "could not start $FilePath" }
        try {
            $null = $process.Handle
            $exitCode = Wait-ProcessWithSpinner -Process $process -Label $Label -PollMilliseconds $PollMilliseconds -Interactive $Interactive
        } finally {
            $process.Dispose()
        }
        $exitCode = Resolve-NativeExitCode -ExitCode $exitCode
        $outTail = Get-ProcessOutputTail -Path $outFile
        $errTail = Get-ProcessOutputTail -Path $errFile
        if ($exitCode -ne 0) {
            Write-ProcessFailureTail -Label $Label -StdOutTail $outTail -StdErrTail $errTail
        }
        return [pscustomobject]@{
            ExitCode = $exitCode
            StdOutTail = $outTail
            StdErrTail = $errTail
        }
    } finally {
        Remove-Item -LiteralPath $outFile -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $errFile -Force -ErrorAction SilentlyContinue
    }
}

function Format-MigrateExitWarning {
    param([object]$ExitCode)
    $code = Resolve-NativeExitCode -ExitCode $ExitCode
    return "sfoltire migrate exited with $code; check DATABASE_URL in .env and re-run migrate"
}

function Format-SetupIncompleteBox {
    param(
        [string]$Reason = 'setup did not finish',
        [string]$LogDir = $PgLogDir,
        [string]$RetryHint = 'fix the cause above and re-run the installer (or menu option 1)'
    )
    $postgresLog = Join-Path $LogDir 'postgres.log'
    $gatewayLog = Join-Path $LogDir 'sfoltire.log'
    return @(
        '  +--------------------------------------------------------------+'
        '  |  Setup incomplete'
        '  +--------------------------------------------------------------+'
        "  |  What failed  : $Reason"
        "  |  postgres log : $postgresLog"
        "  |  gateway log  : $gatewayLog"
        "  |  How to retry : $RetryHint"
        '  +--------------------------------------------------------------+'
    ) -join "`n"
}

function Resolve-SetupStatus {
    param(
        [string[]]$Failures = @(),
        [bool]$DbOk = $false
    )
    $list = @($Failures | Where-Object { $_ })
    if (($list.Count -eq 0) -and $DbOk) { return 'ready' }
    return 'incomplete'
}

function Test-Command {
    param([string]$Name)
    return [bool](Get-Command $Name -ErrorAction SilentlyContinue)
}

function Test-Port {
    param([string]$ComputerName = '127.0.0.1', [int]$Port)
    try {
        $client = New-Object System.Net.Sockets.TcpClient
        $async = $client.BeginConnect($ComputerName, $Port, $null, $null)
        if (-not $async.AsyncWaitHandle.WaitOne(400)) {
            $client.Close()
            return $false
        }
        $client.EndConnect($async)
        $client.Close()
        return $true
    } catch {
        return $false
    }
}

# --- input -----------------------------------------------------------------
function Read-Choice {
    param([string]$Prompt, [string]$Default = '')
    # Remember whether the LAST answer was an explicit back, so Show-Menu can
    # return immediately instead of pausing after a `b` exit. Any later
    # non-back answer clears it (internal step-backs that continue working
    # still end with a normal pause).
    if (-not (Test-InteractiveHost)) {
        $script:LastAnswerBack = ($Default -match '^(b|back)$')
        return $Default
    }
    try {
        $value = Read-Host $Prompt
        if ([string]::IsNullOrWhiteSpace($value)) {
            $script:LastAnswerBack = ($Default -match '^(b|back)$')
            return $Default
        }
        $script:LastAnswerBack = ($value.Trim() -match '^(b|back)$')
        return $value.Trim()
    } catch {
        $script:LastAnswerBack = $false
        return $Default
    }
}

function Read-Confirm {
    param([string]$Prompt, [string]$Default = 'n')
    $suffix = if ($Default -match '^(y|yes)$') { '[Y/n, b=back]' } else { '[y/N, b=back]' }
    return Read-Choice -Prompt "$Prompt $suffix" -Default $Default
}

function Wait-Menu {
    if (-not (Test-InteractiveHost)) { return 'quit' }
    $answer = Read-Choice -Prompt 'press Enter to continue (b = back to the menu, q = quit)' -Default ''
    if ($answer -match '^(q|quit)$') { return 'quit' }
    return 'continue'
}

# --- downloads / verification ----------------------------------------------
# Windows PowerShell 5.1 redraws the Invoke-WebRequest progress bar per chunk,
# which slows a 610 MB GGUF download 10x-30x even on a fast link. Downloads
# therefore prefer the built-in curl.exe (Windows 10 1803+), whose own
# progress bar costs nothing. Resolve the real executable: bare `curl` is an
# Invoke-WebRequest alias in PS 5.1 and must never be used.
function Get-CurlExePath {
    $cmd = Get-Command curl.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd -and $cmd.Source) { return [string]$cmd.Source }
    if ($env:SystemRoot) {
        $candidate = Join-Path $env:SystemRoot 'System32\curl.exe'
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    return $null
}

function Get-CurlDownloadArguments {
    param([string]$Url, [string]$Out)
    return @('-fL', '--progress-bar', '--retry', '3', '--retry-delay', '2', '-o', $Out, $Url)
}

# Runs curl.exe attached to the console (no pipe, no stderr capture) so its
# progress bar renders live; -o keeps stdout empty, so the only output is the
# exit code.
function Invoke-CurlDownload {
    param([string]$CurlExe, [string[]]$Arguments)
    & $CurlExe @Arguments
    return $LASTEXITCODE
}

# Download $Url to $Out through a temp file that is moved into place only on
# success (and deleted on any failure), so a partial download never shadows a
# real file. SHA-256 verification stays with the callers.
function Get-File {
    param([string]$Url, [string]$Out)
    $tmpFile = "$Out.part"
    Remove-Item -LiteralPath $tmpFile -Force -ErrorAction SilentlyContinue
    try {
        $curlExe = Get-CurlExePath
        $exitCode = $null
        if ($curlExe) {
            try {
                $exitCode = Invoke-CurlDownload -CurlExe $curlExe -Arguments (Get-CurlDownloadArguments -Url $Url -Out $tmpFile)
            } catch {
                # curl.exe present but not launchable (AV block, broken file).
                Write-Warn "curl.exe could not run ($($_.Exception.Message)); falling back to Invoke-WebRequest"
                $curlExe = $null
            }
        }
        if ($curlExe) {
            if ($exitCode -ne 0) {
                throw "download failed (curl.exe exit $exitCode): $Url"
            }
        } else {
            # No curl.exe (Windows 10 < 1803): hide the PS 5.1 progress bar so
            # Invoke-WebRequest runs at full network speed.
            $prev = $ProgressPreference
            $ProgressPreference = 'SilentlyContinue'
            try {
                Invoke-WebRequest -Uri $Url -OutFile $tmpFile -UseBasicParsing
            } finally {
                $ProgressPreference = $prev
            }
        }
        if (-not (Test-Path -LiteralPath $tmpFile -PathType Leaf)) {
            throw "download produced no file: $Url"
        }
        Move-Item -LiteralPath $tmpFile -Destination $Out -Force
    } catch {
        Remove-Item -LiteralPath $tmpFile -Force -ErrorAction SilentlyContinue
        throw
    }
}

function Get-FileWithBackup {
    param([string]$Url, [string]$Out)
    if (Test-Path $Out) {
        if (-not (Test-Path "$Out.bak")) { Copy-Item -Path $Out -Destination "$Out.bak" -Force }
        Write-Warn "updating $Out (backup: $Out.bak)"
    }
    Get-File -Url $Url -Out $Out
}

function Set-EnvValue {
    param([string]$Path, [string]$Key, [string]$Value)
    if (-not (Test-Path $Path)) { return $false }
    if (-not (Test-Path "$Path.bak")) { Copy-Item -Path $Path -Destination "$Path.bak" -Force }
    $lines = @(Get-Content -Path $Path)
    $matched = $false
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match "^$([regex]::Escape($Key))=") {
            $lines[$i] = "$Key=$Value"
            $matched = $true
        }
    }
    if (-not $matched) { $lines = @($lines) + "$Key=$Value" }
    [System.IO.File]::WriteAllLines($Path, [string[]]$lines)
    return $true
}

# Write a default only when the key is absent, so an explicit user value (for
# example a manual SFOLTIRE_UPSTREAM_MAX_CTX=<window>) is never clobbered.
function Set-EnvDefault {
    param([string]$Path, [string]$Key, [string]$Value)
    if (Get-EnvValue -Path $Path -Key $Key) { return $false }
    return [bool](Set-EnvValue -Path $Path -Key $Key -Value $Value)
}

# Run a native command with stdout/stderr discarded without tripping
# $ErrorActionPreference = 'Stop' (Windows PowerShell 5.1 turns redirected native
# stderr into terminating NativeCommandError records). Returns the exit code.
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

# Run a native command with its stdout/stderr going straight to the console
# (CONIN$/CONOUT$): Start-Process -NoNewWindow inherits the parent console and
# -Wait blocks until the child exits, so inline prompts that lack a trailing
# newline render immediately. NEVER use a pipeline (`| Out-Host`) for this:
# pipes buffer inline prompts lacking `\n`, and a captured pipeline swallows
# all child stdout into the return value (PowerShell 5.1 root cause of the
# hung Option [3] screen: `& $GatewayExe init` inside a function whose return
# value callers capture). Returns the exit code.
function Invoke-NativeConsole {
    param(
        [string]$FilePath,
        [string]$WorkingDirectory,
        [string[]]$Arguments
    )
    $process = Start-Process -FilePath $FilePath -ArgumentList $Arguments `
        -WorkingDirectory $WorkingDirectory -NoNewWindow -Wait -PassThru
    return $process.ExitCode
}

# Run a daemonizing native command (pg_ctl start) with stdout/stderr
# redirected to temp disk files via cmd.exe, never pipes: the detached
# postgres.exe would inherit open pipe handles and block the caller waiting
# for EOF. Verified on a real Win11 VM (PowerShell 5.1): Start-Process -Wait
# (with or without -RedirectStandardOutput) waits for stream EOF too and
# hangs; cmd.exe /c also silently refuses a quoted program path. Working
# form: bare exe leaf + WorkingDirectory, launched without -Wait, then
# WaitForExit with a bound. Returns the exit code (-1 on timeout); the temp
# files are always deleted.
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

function Get-Sha256 {
    param([string]$Path)
    return (Get-FileHash -Path $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Assert-Sha256Digest {
    param(
        [string]$File,
        [string]$Expected,
        [string]$Label = ""
    )
    $name = if ($Label) { $Label } else { Split-Path -Leaf $File }
    $norm = if ($null -ne $Expected) { $Expected.Trim().ToLowerInvariant() } else { "" }
    if ($norm -notmatch '^[0-9a-f]{64}$') {
        Remove-Item -Path $File -Force -ErrorAction SilentlyContinue
        throw "invalid SHA-256 digest for $name (got '$norm')"
    }
    $actual = (Get-Sha256 -Path $File).Trim().ToLowerInvariant()
    if ($actual -notmatch '^[0-9a-f]{64}$' -or $norm -ne $actual) {
        Remove-Item -Path $File -Force -ErrorAction SilentlyContinue
        throw "SHA-256 mismatch for $name (expected $norm, got $actual)"
    }
    Write-Ok "SHA-256 verified: $name"
}

function Test-Sha256 {
    param([string]$File, [string]$Sums)
    $name = Split-Path -Leaf $File
    $pattern = "\s+\*?$([regex]::Escape($name))\r?$"
    $line = Get-Content -Path $Sums | Where-Object { $_ -match $pattern } | Select-Object -First 1
    if (-not $line) {
        Remove-Item -Path $File -Force -ErrorAction SilentlyContinue
        throw "no checksum for $name in SHA256SUMS.txt"
    }
    $expected = ($line.Trim() -split '\s+')[0].ToLowerInvariant()
    Assert-Sha256Digest -File $File -Expected $expected -Label $name
}

function Test-Sha256Value {
    param([string]$File, [string]$ChecksumFile)
    $name = Split-Path -Leaf $File
    $line = Get-Content -Path $ChecksumFile | Where-Object { $_.Trim() } | Select-Object -First 1
    if (-not $line) {
        Remove-Item -Path $File -Force -ErrorAction SilentlyContinue
        throw "empty checksum file for $name"
    }
    $expected = ($line.Trim() -split '\s+')[0].ToLowerInvariant()
    Assert-Sha256Digest -File $File -Expected $expected -Label $name
}

function Assert-AuthenticodeValid {
    param(
        [string]$Path,
        [string]$Label = ""
    )
    $name = if ($Label) { $Label } else { Split-Path -Leaf $Path }
    $sig = Get-AuthenticodeSignature -FilePath $Path
    if (-not $sig -or $sig.Status -ne 'Valid') {
        Remove-Item -Path $Path -Force -ErrorAction SilentlyContinue
        $status = if ($sig) { $sig.Status } else { 'Unknown' }
        throw "Authenticode signature check failed for $name (status: $status)"
    }
    Write-Ok "Authenticode signature valid: $name"
}

function Get-LatestTag {
    $headers = @{ 'User-Agent' = 'sfoltire-installer' }
    $release = Invoke-RestMethod -Uri $ApiLatest -Headers $headers -UseBasicParsing
    return $release.tag_name
}

# --- detection -------------------------------------------------------------
# Pure classification so the build/edition mapping can be tested without a
# Windows registry. Two independent axes:
#   IsLtsc          - it IS an LTSC edition, by EditionId/ProductName only
#                     (EnterpriseS / "LTSC"): true for Windows 10 LTSC
#                     2016/2019/2021 and Windows 11 LTSC 2024, false for a
#                     consumer 21H2 (build 19044) or any Pro/Home SKU.
#   NeedsWsl2Helper - Docker Desktop cannot install here: it requires
#                     Windows 10 22H2 (build 19045+) or Windows 11 23H2
#                     (build 22631+). Windows 11 LTSC 2024 (26100) runs
#                     Docker Desktop fine, so it needs no helper.
# Display name: build >= 22000 is Windows 11 (the registry ProductName of
# Windows 11 installs often still says Windows 10).
function Resolve-WindowsInfo {
    param(
        [int]$Build,
        [string]$ProductName,
        [string]$DisplayVersion,
        [string]$EditionId
    )
    if (-not $ProductName) { $ProductName = 'Windows' }
    if ($Build -ge 22000) {
        $ProductName = $ProductName -replace 'Windows 10', 'Windows 11'
    }
    $edition = ($ProductName + ' ' + $EditionId).ToUpperInvariant()
    $isLtsc = $edition.Contains('LTSC') -or $edition.Contains('ENTERPRISES')
    $needsWsl2Helper = ($Build -lt 19045) -or
        (($Build -ge 22000) -and ($Build -lt 22631))
    return [pscustomobject]@{
        Build = $Build
        ProductName = $ProductName
        DisplayVersion = $DisplayVersion
        EditionId = $EditionId
        IsLtsc = [bool]$isLtsc
        NeedsWsl2Helper = [bool]$needsWsl2Helper
    }
}

function Get-WindowsInfo {
    $build = 0
    $product = 'Windows'
    $display = ''
    $edition = ''
    try {
        $key = 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion'
        $item = Get-ItemProperty -Path $key
        if ($item.CurrentBuildNumber) { $build = [int]$item.CurrentBuildNumber }
        if ($item.ProductName) { $product = [string]$item.ProductName }
        if ($item.DisplayVersion) { $display = [string]$item.DisplayVersion }
        if ($item.EditionID) { $edition = [string]$item.EditionID }
    } catch {
        $build = 0
    }
    if ($build -eq 0) {
        $build = [int][Environment]::OSVersion.Version.Build
    }
    return Resolve-WindowsInfo -Build $build -ProductName $product -DisplayVersion $display -EditionId $edition
}

function Get-LlmPort {
    $found = @()
    foreach ($port in @(8080, 1234, 11434, 5000)) {
        if (Test-Port -Port $port) { $found += $port }
    }
    return $found
}

function Get-Harness {
    $found = @()
    $homeDir = if ($env:USERPROFILE) { $env:USERPROFILE } elseif ($env:HOME) { $env:HOME } else { $env:LOCALAPPDATA }
    if (-not $homeDir) { return $found }
    if ((Test-Path (Join-Path $homeDir '.config\opencode\opencode.json')) -or
        (Test-Path (Join-Path $homeDir '.config\opencode\opencode.jsonc')) -or
        ($env:LOCALAPPDATA -and (Test-Path (Join-Path $env:LOCALAPPDATA 'opencode'))) -or
        (Test-Command 'opencode')) {
        $found += 'opencode'
    }
    if ((Test-Path (Join-Path $homeDir '.claude.json')) -or
        (Test-Path (Join-Path $homeDir '.claude')) -or
        (Test-Command 'claude')) {
        $found += 'claude'
    }
    if ((Test-Path (Join-Path $homeDir '.pi\agent')) -or (Test-Command 'pi')) { $found += 'pi' }
    if ((Test-Path (Join-Path $homeDir '.gentle-shell\agent')) -or
        (Test-Path (Join-Path $homeDir '.gentle-shell')) -or
        (Test-Command 'gentle-shell')) {
        $found += 'gentle-shell'
    }
    if (Test-Path (Join-Path $homeDir '.hermes\config.yaml')) { $found += 'hermes' }
    if ((Test-Path (Join-Path $homeDir '.cursor\mcp.json')) -or
        (Test-Path (Join-Path $homeDir '.cursor'))) {
        $found += 'cursor'
    }
    if (Test-Path (Join-Path $homeDir '.gemini\antigravity')) { $found += 'antigravity' }
    if ((Test-Path (Join-Path $homeDir '.lmstudio\mcp.json')) -or
        (Test-Path (Join-Path $homeDir '.lmstudio'))) {
        $found += 'lmstudio'
    }
    if (Test-Path (Join-Path (Get-Location) '.minagent')) { $found += 'minagent' }
    return $found
}

$Windows = Get-WindowsInfo
$IsLtsc = $Windows.IsLtsc
$NeedsWsl2Helper = $Windows.NeedsWsl2Helper

function Test-DiskSpaceStatus {
    param(
        [long]$FreeMb,
        [long]$RequiredMb = 2048
    )
    if ($FreeMb -lt 0) { return 'unknown' }
    if ($FreeMb -lt $RequiredMb) { return 'low' }
    return 'ok'
}

function Test-RamStatus {
    param(
        [long]$RamMb,
        [long]$AdvisoryMb = 8192
    )
    if ($RamMb -le 0) { return 'unknown' }
    if ($RamMb -lt $AdvisoryMb) { return 'low' }
    return 'ok'
}

function Format-GbFromMb {
    param([long]$Mb)
    if ($Mb -le 0) { return 'n/a' }
    return ('{0:N1} GB' -f ($Mb / 1024.0))
}

function Get-SystemRamMb {
    try {
        if (Get-Command 'Get-CimInstance' -ErrorAction SilentlyContinue) {
            $cs = Get-CimInstance -ClassName Win32_ComputerSystem -ErrorAction Stop
            if ($cs -and $cs.TotalPhysicalMemory) {
                return [long][math]::Round([double]$cs.TotalPhysicalMemory / 1MB)
            }
        }
    } catch {
        Write-Verbose "Get-CimInstance RAM probe unavailable: $_"
    }
    return [long]0
}

function Get-FreeDiskMb {
    param([string]$TargetPath = $InstallDir)
    try {
        $qualifier = Split-Path -Qualifier $TargetPath -ErrorAction Stop
        if ($qualifier) {
            $driveName = $qualifier.TrimEnd(':', '\')
            $drive = Get-PSDrive -Name $driveName -ErrorAction Stop
            if ($null -ne $drive.Free) {
                return [long][math]::Floor([double]$drive.Free / 1MB)
            }
        }
    } catch {
        Write-Verbose "Get-PSDrive probe unavailable: $_"
    }
    return [long]-1
}

function Resolve-InstallMode {
    param(
        [bool]$AutoFlag = $false,
        [bool]$ManualFlag = $false,
        [bool]$UpdateFlag = $false,
        [bool]$NativeFlag = $false,
        [bool]$DockerFlag = $false,
        [string]$EnvMode = $env:SFOLTIRE_INSTALL_MODE
    )
    if ($UpdateFlag) { return 'update' }
    if ($NativeFlag) { return 'native' }
    if ($DockerFlag) { return 'docker' }
    if ($AutoFlag) { return 'auto' }
    if ($ManualFlag) { return 'manual' }
    if (-not [string]::IsNullOrWhiteSpace($EnvMode)) {
        $norm = $EnvMode.Trim().ToLowerInvariant()
        if ($norm -in @('auto', 'manual', 'update', 'native', 'docker')) { return $norm }
    }
    return 'prompt'
}

function Format-PreflightCard {
    param(
        [string]$OsArch,
        [string]$RamDisk,
        [string]$DockerPg,
        [string]$LlmHarnesses
    )
    $row1 = ('  {0,-16} {1,-36} {2,-16} {3}' -f 'OS / ARCH', $OsArch, 'RAM / DISK FREE', $RamDisk)
    $row2 = ('  {0,-16} {1,-36} {2,-16} {3}' -f 'DOCKER / PG17', $DockerPg, 'LLM / HARNESSES', $LlmHarnesses)
    return ($row1 + "`n" + $row2)
}

$script:PreflightFreeDiskMb = [long]-1
$script:PreflightDiskState = 'unknown'
$script:PreflightRamMb = [long]0
$script:PreflightRamState = 'unknown'

function Show-Header {
    Initialize-ConsoleEncoding
    $redirected = $false
    try { $redirected = [Console]::IsOutputRedirected } catch { $redirected = $false }
    $unicode = Test-UnicodeBannerSupported -OutputRedirected $redirected
    Write-Host ''
    if (Test-Path Env:NO_COLOR) {
        Write-Host (Format-Banner -Unicode $unicode)
    } else {
        Write-Host (Format-Banner -Unicode $unicode) -ForegroundColor Cyan
    }

    $name = $Windows.ProductName
    if ($Windows.DisplayVersion -and -not $name.Contains($Windows.DisplayVersion)) {
        $name = "$name $($Windows.DisplayVersion)"
    }
    $archLabel = if ([Environment]::Is64BitOperatingSystem) { 'x64' } else { 'x86' }
    $ltscTag = if ($IsLtsc) { ' LTSC' } else { '' }
    $osCell = "$name ($($Windows.Build)$ltscTag) / $archLabel"

    $script:PreflightRamMb = Get-SystemRamMb
    $script:PreflightFreeDiskMb = Get-FreeDiskMb -TargetPath $InstallDir
    $script:PreflightDiskState = Test-DiskSpaceStatus -FreeMb $script:PreflightFreeDiskMb -RequiredMb 2048
    $script:PreflightRamState = Test-RamStatus -RamMb $script:PreflightRamMb -AdvisoryMb 8192
    $ramDiskCell = ("{0} RAM / {1} free" -f (Format-GbFromMb -Mb $script:PreflightRamMb), (Format-GbFromMb -Mb $script:PreflightFreeDiskMb))

    $dockerPart = 'Docker none'
    if (Test-Command 'docker') {
        if (Test-DockerDaemon) { $dockerPart = 'Docker up' }
        else { $dockerPart = 'Docker stopped' }
    }
    $pgPorts = @()
    foreach ($port in @(5432, 5433)) {
        if (Test-Port -Port $port) { $pgPorts += ":$port" }
    }
    $pgPart = if ($pgPorts.Count -gt 0) { 'PG ' + ($pgPorts -join ' ') }
    elseif (Test-PgDataInitialized -PgDataPath $PgDataDir) { 'portable PG17 ready' }
    else { 'portable PG17 bundled' }
    $dockerPgCell = "$dockerPart | $pgPart"

    $llm = @(Get-LlmPort)
    $llmPart = if ($llm.Count -gt 0) {
        $names = @()
        foreach ($port in $llm) {
            $label = switch ($port) {
                1234 { 'LM Studio' }
                8080 { 'llama.cpp' }
                11434 { 'Ollama' }
                5000 { 'TabbyAPI' }
                default { 'LLM' }
            }
            $names += "$label`:$port"
        }
        $names -join ', '
    } else {
        'LLM none'
    }
    $harnesses = @(Get-Harness)
    $harnessPart = if ($harnesses.Count -gt 0) { $harnesses -join ' ' } else { 'no harness' }
    $llmHarnessCell = "$llmPart | $harnessPart"

    Write-Host ''
    Write-Host (Format-PreflightCard -OsArch $osCell -RamDisk $ramDiskCell -DockerPg $dockerPgCell -LlmHarnesses $llmHarnessCell)
    if (Test-Port -Port 8082) {
        Write-Info 'embedder already listening on :8082'
    }
    if ($script:PreflightDiskState -eq 'low') {
        Write-Warn ("low disk space: {0} free (< 2.0 GB recommended for portable PostgreSQL 17 + embedder weights)" -f (Format-GbFromMb -Mb $script:PreflightFreeDiskMb))
    }
    if ($script:PreflightRamState -eq 'low') {
        Write-Info ("advisory: {0} total RAM detected (< 8.0 GB; prefer Q4_K_M embedder or /u/<alias>/v1 upstream)" -f (Format-GbFromMb -Mb $script:PreflightRamMb))
    }
}

# --- shared steps ----------------------------------------------------------
function Add-UserPath {
    param([string]$Dir)
    $current = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $current) { $current = '' }
    $parts = @($current -split ';' | Where-Object { $_ -and $_.Trim() })
    if ($parts -contains $Dir) {
        Write-Info "$Dir is already on the user PATH"
        return
    }
    $updated = (@($parts) + $Dir) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $updated, 'User')
    $env:Path = "$env:Path;$Dir"
    Write-Ok "added $Dir to the user PATH (new terminals pick it up)"
}

function Test-IsAdmin {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Open-WebUi {
    Start-Process $WebUi
}

function Start-Tray {
    if (-not (Test-Path $TrayExe)) {
        Write-Info 'sfoltire-tray.exe is not installed yet; run the native binary option first'
        return $false
    }
    try {
        $process = Start-Process -FilePath $TrayExe -PassThru
        # The tray is a long-running GUI process: it must not exit right away.
        Start-Sleep -Milliseconds 700
        if ($process.HasExited) {
            Write-Warn "sfoltire tray exited right away (exit code $($process.ExitCode))"
            return $false
        }
        Write-Ok 'sfoltire tray started (status icon in the notification area)'
        return $true
    } catch {
        Write-Warn "could not start the tray: $($_.Exception.Message)"
        return $false
    }
}

# sfoltire-tray.exe is a GUI-subsystem binary: `&` returns immediately and
# leaves $LASTEXITCODE null. Start-Process -Wait -PassThru gives the real code.
function Install-Shortcuts {
    if (-not (Test-Path $TrayExe)) {
        Write-Warn 'sfoltire-tray.exe not found; skipping Start Menu shortcuts'
        return
    }
    # --quiet: never block the console installer on the tray's modal
    # MessageBox. Without it, Start-Process -Wait sits until a mouse click
    # dismisses the box (and the console appears hung afterwards).
    Write-Info 'installing Start Menu shortcuts'
    try {
        $process = Start-Process -FilePath $TrayExe -ArgumentList '--install-shortcuts', '--quiet' -Wait -PassThru
    } catch {
        Write-Warn "could not run the tray shortcut helper: $($_.Exception.Message)"
        return
    }
    if ($null -eq $process.ExitCode) {
        Write-Warn 'tray shortcut install did not report an exit code'
    } elseif ($process.ExitCode -ne 0) {
        Write-Warn "tray shortcut install exited with $($process.ExitCode)"
    } else {
        Write-Ok 'Start Menu shortcuts installed'
    }
}

function Invoke-Init {
    if (-not (Test-Path $GatewayExe)) {
        Write-Warn 'sfoltire.exe is not installed; run the native binary option first'
        return $false
    }
    if (-not (Test-InteractiveHost)) {
        Write-Info "no terminal: run `"$GatewayExe init`" later"
        return $false
    }
    # `sfoltire init` exits 0 also when the user cancels with q, so detect a
    # completed wizard by whether .env was (re)written during the run.
    # (.NET IO, not Get-Item: Get-Item skips dotfiles on Unix hosts.)
    $envPath = Join-Path $InstallDir '.env'
    $before = $null
    if ([System.IO.File]::Exists($envPath)) {
        $before = [System.IO.File]::GetLastWriteTimeUtc($envPath)
    }
    # Interactive child: launch via Start-Process -NoNewWindow so sfoltire.exe
    # writes directly to CONIN$/CONOUT$ (prompts visible, stdin interactive) and
    # nothing lands in this function's output stream. Never use `& $exe` here:
    # callers capture Invoke-Init's return value, and a captured pipeline
    # swallows ALL of the child's stdout into it (PowerShell 5.1), which both
    # blanks the console and makes `return $false` evaluate truthy.
    # The exit code is captured in $rc and used ONLY to refine the user-facing
    # message (a crashed init exits non-zero, a clean cancel exits 0); the
    # [bool] success signal stays the .env rewrite below.
    $rc = Invoke-NativeConsole -FilePath $GatewayExe -WorkingDirectory $InstallDir -Arguments @('init')
    if ($rc -ne 0) {
        Write-Warn "init exited with code $rc (crashed or aborted; not a clean cancel)"
    }
    if ([System.IO.File]::Exists($envPath)) {
        $after = [System.IO.File]::GetLastWriteTimeUtc($envPath)
        return [bool]($null -eq $before -or $after -ne $before)
    }
    return $false
}

function Invoke-Integrate {
    if (-not (Test-Path $GatewayExe)) {
        $cmd = Get-Command 'sfoltire.exe' -ErrorAction SilentlyContinue
        if ($cmd) {
            # Same interactive-child treatment as Invoke-Init: `sfoltire
            # integrate` prompts on stdin (selection: ...) with an inline prompt
            # lacking a trailing newline. Route its stdout straight to the
            # console so no pipeline capture can swallow it or buffer the prompt.
            # The exit code is captured in $rc and only used for the warning
            # below; it never changes Invoke-Integrate's control flow.
            $rc = Invoke-NativeConsole -FilePath $cmd.Source -WorkingDirectory (Split-Path -Parent $cmd.Source) -Arguments @('integrate')
            if ($rc -ne 0) {
                Write-Warn "integrate exited with code $rc"
            }
            return
        }
        Write-Warn 'sfoltire is not installed; run the native binary option first'
        return
    }
    $rc = Invoke-NativeConsole -FilePath $GatewayExe -WorkingDirectory $InstallDir -Arguments @('integrate')
    if ($rc -ne 0) {
        Write-Warn "integrate exited with code $rc"
    }
}

# `sfoltire doctor` returns 2 only when DATABASE_URL is unreachable or auth
# fails; 1 means warnings (embedder/upstream) and 0 means ready.
function Test-DatabaseReady {
    if (-not (Test-Path $GatewayExe)) { return $true }
    Push-Location $InstallDir
    try {
        $code = Invoke-NativeQuiet { & $GatewayExe doctor }
    } finally {
        Pop-Location
    }
    return ($code -ne 2)
}

# --- winget / dependencies -------------------------------------------------
function Update-SessionPath {
    try {
        $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
        $user = [Environment]::GetEnvironmentVariable('Path', 'User')
        $parts = @()
        if ($machine) { $parts += $machine }
        if ($user) { $parts += $user }
        if ($parts.Count -gt 0) { $env:Path = ($parts -join ';') }
    } catch {
        Write-Verbose "could not refresh PATH: $_"
    }
}

# Recorded external tools (winget ids WE installed). Read back by the
# uninstaller, which offers to remove exactly these and nothing else.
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

function Register-ExternalTool {
    param([string]$Id, [string]$Name)
    if (-not $Id) { return }
    $entries = @(Get-RecordedExternalTools -Path $InstalledToolsFile)
    foreach ($entry in $entries) {
        if ($entry.Id -eq $Id) { return }
    }
    $entries += [pscustomobject]@{ id = $Id; name = $Name }
    $dir = Split-Path -Parent $InstalledToolsFile
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $json = ConvertTo-Json -InputObject @($entries) -Depth 3
    [System.IO.File]::WriteAllText($InstalledToolsFile, $json, (New-Object System.Text.UTF8Encoding($false)))
    Write-Info "recorded externally installed tool: $Id ($InstalledToolsFile)"
}

# App Installer (which ships winget) is missing from some LTSC / debloated
# images. Installing the official msixbundle is a per-user operation and does
# not need Administrator rights.
function Install-AppInstaller {
    $bundle = Join-Path $env:TEMP 'Microsoft.DesktopAppInstaller.msixbundle'
    try {
        Get-File -Url 'https://aka.ms/getwinget' -Out $bundle
        Assert-AuthenticodeValid -Path $bundle -Label 'Microsoft.DesktopAppInstaller.msixbundle'
        Add-AppxPackage -Path $bundle -ErrorAction Stop
        Update-SessionPath
        if (Test-Command 'winget') {
            Write-Ok 'App Installer (winget) installed'
            return $true
        }
        Write-Warn 'App Installer was installed but winget is not on PATH yet; open a new terminal and re-run'
        return $false
    } catch {
        Write-Warn "could not install App Installer: $($_.Exception.Message)"
        Write-Info 'download it manually: https://aka.ms/getwinget'
        return $false
    } finally {
        Remove-Item -Path $bundle -Force -ErrorAction SilentlyContinue
    }
}

# Ask once per run. Without winget the caller continues to a direct download
# (llama.cpp zip) or prints the official URL instead of prompting per package.
function Initialize-WingetFallback {
    if (Test-Command 'winget') { return $true }
    if ($null -ne $script:WingetFallbackOk) { return [bool]$script:WingetFallbackOk }
    Write-Warn 'winget is not installed on this system (App Installer is missing)'
    while ($true) {
        $choice = Read-Choice -Prompt 'winget is not installed; attempt to install winget (App Installer) or open the official download URL? [i=install, o=open URL, s=skip]' -Default 'o'
        if ($choice -match '^(i|install)$') {
            $script:WingetFallbackOk = Install-AppInstaller
            if ($script:WingetFallbackOk) { return $true }
            # Install-AppInstaller failed (e.g. Windows 10 LTSC missing Store
            # or VCLibs): degrade cleanly instead of looping back into the
            # same prompt forever.
            Write-Info 'App Installer could not be installed on this system'
            Write-Info 'official download: https://aka.ms/getwinget'
            Write-Info 'releases page: https://github.com/microsoft/winget-cli/releases/latest'
            $script:WingetFallbackOk = $false
            return $false
        }
        if ($choice -match '^(o|open)$') {
            if (Test-InteractiveHost) {
                try { Start-Process 'https://aka.ms/getwinget' | Out-Null } catch { Write-Verbose "could not open the browser: $_" }
            }
            Write-Info 'official download: https://aka.ms/getwinget'
            $script:WingetFallbackOk = $false
            return $false
        }
        if ($choice -match '^(s|skip|b|back)$') {
            $script:WingetFallbackOk = $false
            return $false
        }
        Write-Warn 'choose i, o or s'
    }
}

function Install-WingetPackage {
    param([string]$Id, [string]$Name, [string]$Url, [bool]$Record = $true)
    if (-not (Initialize-WingetFallback)) {
        Write-Info "winget unavailable: install $Name manually from $Url"
        return $false
    }
    Write-Info "running: winget install -e --id $Id --silent"
    $wingetArgs = @(
        'install', '-e', '--id', $Id,
        '--silent',
        '--accept-source-agreements',
        '--accept-package-agreements'
    )
    try {
        $process = Start-Process -FilePath 'winget' -ArgumentList $wingetArgs -Wait -PassThru -NoNewWindow
    } catch {
        Write-Warn "could not start winget: $($_.Exception.Message)"
        Write-Info "official download: $Url"
        return $false
    }
    if ($process.ExitCode -eq 0) {
        Update-SessionPath
        Write-Ok "$Name installed"
        if ($Record) { Register-ExternalTool -Id $Id -Name $Name }
        return $true
    }
    Write-Warn "winget exited with code $($process.ExitCode)"
    Write-Info "official download: $Url"
    return $false
}

function Install-DockerDesktop {
    Write-Info 'Docker Desktop needs Windows 10 22H2+ or Windows 11; LTSC uses the WSL2 engine instead.'
    $installed = Install-WingetPackage -Id 'Docker.DockerDesktop' -Name 'Docker Desktop' -Url $DockerDesktopUrl
    if ($installed) {
        Write-Info 'start Docker Desktop once from the Start menu; the engine and Compose are bundled'
        Write-Info "official page: $DockerDesktopUrl"
    }
    return $installed
}

# `docker` on PATH only proves the CLI exists. The daemon decides whether
# `docker compose up` can work, so probe `docker info` with a hard bound.
function Test-DockerDaemon {
    $dockerCmd = Get-Command 'docker' -ErrorAction SilentlyContinue
    if (-not $dockerCmd) { return $false }
    $outFile = Join-Path $env:TEMP ("sfoltire-docker-info-" + [guid]::NewGuid().ToString('N') + '.out.log')
    $errFile = Join-Path $env:TEMP ("sfoltire-docker-info-" + [guid]::NewGuid().ToString('N') + '.err.log')
    try {
        $process = Start-Process -FilePath $dockerCmd.Source -ArgumentList 'info' -RedirectStandardOutput $outFile -RedirectStandardError $errFile -PassThru -WindowStyle Hidden
        if (-not $process.WaitForExit(5000)) {
            Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
            return $false
        }
        return ($process.ExitCode -eq 0)
    } catch {
        return $false
    } finally {
        Remove-Item -Path $outFile, $errFile -Force -ErrorAction SilentlyContinue
    }
}

# Installed-but-not-running (the common first-run state): offer to launch
# Docker Desktop and wait, fall back to the WSL2 engine, or go back. The
# Docker stack NEVER runs compose before this returns $true.
function Resolve-DockerDaemon {
    if (Test-DockerDaemon) { return $true }
    while ($true) {
        Write-Warn 'Docker is installed but the daemon is not responding (docker info failed)'
        Write-Host '  1) Launch Docker Desktop now and wait up to 90s for the engine'
        Write-Host '     (if Docker Desktop shows a first-run prompt, accept it)'
        Write-Host '  2) Use Docker Engine in WSL2 instead'
        Write-Host '  b) back'
        $choice = Read-Choice -Prompt 'choose [1-2, b]' -Default 'b'
        if ($choice -match '^(b|back)$') { return $false }
        switch ($choice) {
            '1' {
                $desktop = Join-Path $env:ProgramFiles 'Docker\Docker\Docker Desktop.exe'
                if (Test-Path $desktop) {
                    Write-Info "starting $desktop (accept its first-run prompt if shown)"
                    try {
                        Start-Process -FilePath $desktop | Out-Null
                    } catch {
                        Write-Warn "could not start Docker Desktop: $($_.Exception.Message)"
                    }
                } else {
                    Write-Warn "Docker Desktop executable not found at $desktop; start the Docker engine manually, then re-run this option"
                }
                $deadline = (Get-Date).AddSeconds(90)
                $attemptStart = Get-Date
                $desktopStart = Get-Date
                $nextTick = 15
                $desktopExited = $false
                while ((Get-Date) -lt $deadline) {
                    if (Test-DockerDaemon) {
                        Write-Ok 'Docker daemon is responding'
                        return $true
                    }
                    # Docker Desktop owns the daemon: if the GUI exited (first-run
                    # prompt dismissed, crash, license dialog), waiting the full
                    # 90s is pointless. Give it 10s to register as a process.
                    if (((Get-Date) - $attemptStart).TotalSeconds -ge 10 -and
                        -not (Get-Process -Name 'Docker Desktop' -ErrorAction SilentlyContinue)) {
                        Write-Warn 'Docker Desktop is no longer running; start it from the Start menu and re-run this option'
                        $desktopExited = $true
                        break
                    }
                    Start-Sleep -Seconds 2
                    if (((Get-Date) - $desktopStart).TotalSeconds -ge $nextTick) {
                        Write-Info ("still waiting for the Docker daemon... {0}s" -f [int](Get-Date).Subtract($desktopStart).TotalSeconds)
                        $nextTick += 15
                    }
                }
                if (-not $desktopExited) {
                    Write-Warn 'Docker daemon did not come online within 90s; start Docker Desktop and re-run this option'
                }
            }
            '2' {
                Install-Wsl2DockerEngine | Out-Null
                if (Test-DockerDaemon) {
                    Write-Ok 'Docker daemon is responding (WSL2 engine)'
                    return $true
                }
                Write-Warn 'the WSL2 engine is not reachable from the Windows docker CLI yet; run the stack inside the distro: wsl -d Ubuntu-24.04'
                return $false
            }
            default { Write-Warn 'choose 1, 2 or b' }
        }
    }
}

function Install-UbuntuRootfs {
    $rootfsName = 'ubuntu-noble-wsl-amd64-wsl.rootfs.tar.gz'
    $rootfs = Join-Path $env:TEMP $rootfsName
    $sums = Join-Path $env:TEMP ("ubuntu-noble-SHA256SUMS-" + [guid]::NewGuid().ToString('N'))
    try {
        Get-File -Url 'https://cloud-images.ubuntu.com/wsl/noble/current/SHA256SUMS' -Out $sums
        if (-not (Test-Path $rootfs)) {
            Write-Info 'downloading the Ubuntu 24.04 (noble) WSL rootfs (~300 MB)'
            Get-File -Url "https://cloud-images.ubuntu.com/wsl/noble/current/$rootfsName" -Out $rootfs
        }
        Test-Sha256 -File $rootfs -Sums $sums
    } finally {
        Remove-Item -Path $sums -Force -ErrorAction SilentlyContinue
    }
    $distroDir = Join-Path $env:LOCALAPPDATA 'WSL\Ubuntu-24.04'
    New-Item -ItemType Directory -Path $distroDir -Force | Out-Null
    $code = Invoke-NativeQuiet { & wsl.exe --import Ubuntu-24.04 $distroDir $rootfs --version 2 }
    if ($code -ne 0) {
        Write-Warn "wsl --import exited with code $code"
        return $false
    }
    Write-Ok 'Ubuntu 24.04 imported into WSL2'
    return $true
}

function Install-DockerEngineInWsl {
    Write-Info 'installing Docker Engine inside Ubuntu-24.04'
    $code = Invoke-NativeQuiet {
        & wsl.exe -d Ubuntu-24.04 -u root -- bash -c "apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y docker.io iptables"
    }
    if ($code -ne 0) {
        Write-Warn "installing docker.io inside Ubuntu failed (exit $code)"
        Write-Info 'open it with: wsl -d Ubuntu-24.04'
        return $false
    }
    $null = Invoke-NativeQuiet { & wsl.exe -d Ubuntu-24.04 -u root -- update-alternatives --set iptables /usr/sbin/iptables-legacy }
    $null = Invoke-NativeQuiet { & wsl.exe -d Ubuntu-24.04 -u root -- update-alternatives --set ip6tables /usr/sbin/ip6tables-legacy }
    $service = Invoke-NativeQuiet { & wsl.exe -d Ubuntu-24.04 -u root -- service docker start }
    if ($service -ne 0) {
        Write-Warn 'could not start the Docker service inside Ubuntu'
        Write-Info 'start it later with: wsl -d Ubuntu-24.04 (service docker start)'
        return $false
    }
    Write-Ok 'Docker Engine ready inside Ubuntu-24.04'
    Write-Info 'run the stack from inside the distro: wsl -d Ubuntu-24.04'
    return $true
}

function Install-Wsl2DockerEngine {
    Write-Step 'Docker Engine in WSL2'
    if (-not (Test-Command 'wsl')) {
        Write-Warn 'wsl.exe was not found'
        Write-Info 'install WSL2: https://learn.microsoft.com/windows/wsl/install'
        return $false
    }
    if (-not (Test-IsAdmin)) {
        Write-Warn 'enabling WSL2 needs Administrator'
        Write-Info 'right-click PowerShell, choose "Run as administrator", then choose this option again'
        return $false
    }
    $distroReady = (Invoke-NativeQuiet { & wsl.exe -d Ubuntu-24.04 -- true }) -eq 0
    if (-not $distroReady) {
        Write-Info 'installing Ubuntu-24.04 through wsl --install'
        $install = Invoke-NativeQuiet { & wsl.exe --install -d Ubuntu-24.04 --no-launch }
        if ($install -ne 0) {
            Write-Warn "wsl --install exited with code $install; trying the Ubuntu rootfs import"
            if (-not (Install-UbuntuRootfs)) { return $false }
        } else {
            Write-Ok 'Ubuntu-24.04 installed in WSL2'
        }
        $distroReady = (Invoke-NativeQuiet { & wsl.exe -d Ubuntu-24.04 -- true }) -eq 0
        if (-not $distroReady) {
            Write-Warn 'the distro is not ready yet; a reboot may be required'
            return $false
        }
    } else {
        Write-Ok 'Ubuntu-24.04 is already available in WSL2'
    }
    return (Install-DockerEngineInWsl)
}

function Install-DockerComposePlugin {
    Write-Step 'Docker Compose plugin'
    $dir = Join-Path $env:USERPROFILE '.docker\cli-plugins'
    New-Item -ItemType Directory -Path $dir -Force | Out-Null
    $exe = Join-Path $dir 'docker-compose.exe'
    $tmp = Join-Path $env:TEMP ("docker-compose-" + [guid]::NewGuid().ToString('N') + '.exe')
    $sha = "$tmp.sha256"
    try {
        Get-File -Url 'https://github.com/docker/compose/releases/latest/download/docker-compose-windows-x86_64.exe' -Out $tmp
        Get-File -Url 'https://github.com/docker/compose/releases/latest/download/docker-compose-windows-x86_64.exe.sha256' -Out $sha
        Test-Sha256Value -File $tmp -ChecksumFile $sha
        Copy-Item -Path $tmp -Destination $exe -Force
        Write-Ok "installed $exe"
        return $true
    } catch {
        Write-Warn "could not install the Compose plugin: $($_.Exception.Message)"
        Write-Info "official download: $ComposeUrl"
        return $false
    } finally {
        Remove-Item -Path $tmp, $sha -Force -ErrorAction SilentlyContinue
    }
}

# --- native portable PostgreSQL (pure helpers) ---------------------------
# Everything in this block is side-effect free (or temp-file only) so the
# tests in scripts/tests/install-native-tests.ps1 can exercise it on any host.

function New-PgPassword {
    $alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789'
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        while ($true) {
            $bytes = New-Object byte[] 96
            $rng.GetBytes($bytes)
            $builder = New-Object System.Text.StringBuilder
            foreach ($byte in $bytes) {
                if ($byte -ge 248) { continue }
                [void]$builder.Append($alphabet[$byte % 62])
                if ($builder.Length -ge 24) { break }
            }
            $candidate = $builder.ToString()
            if ($candidate -match '(?=.*[A-Z])(?=.*[a-z])(?=.*\d)') { return $candidate }
        }
    } finally {
        $rng.Dispose()
    }
}

function ConvertTo-UrlComponent {
    param([string]$Value)
    return [System.Uri]::EscapeDataString($Value)
}

function Get-DatabaseUrl {
    param(
        [string]$User,
        [string]$Password,
        [int]$Port,
        [string]$Database
    )
    $encoded = ConvertTo-UrlComponent -Value $Password
    return "postgres://$User`:$encoded@127.0.0.1:$Port/$Database"
}

function Get-EnvValue {
    param([string]$Path, [string]$Key)
    if (-not (Test-Path $Path)) { return $null }
    $value = $null
    foreach ($line in @(Get-Content -Path $Path)) {
        if ($line -match "^$([regex]::Escape($Key))=(.*)$") {
            $value = $Matches[1].Trim()
        }
    }
    if ($value -and (($value.StartsWith('"') -and $value.EndsWith('"')) -or
            ($value.StartsWith("'") -and $value.EndsWith("'")))) {
        $value = $value.Substring(1, $value.Length - 2)
    }
    return $value
}

function Test-PgDataInitialized {
    param([string]$PgDataPath)
    return [System.IO.File]::Exists((Join-Path $PgDataPath 'PG_VERSION'))
}

function Test-PgVersionText {
    param([string]$VersionText, [string]$ExpectedVersion = $PgMinor)
    if ([string]::IsNullOrWhiteSpace($VersionText)) { return $false }
    $pattern = '(^|[^0-9.])' + [regex]::Escape($ExpectedVersion) + '([^0-9.]|$)'
    return [bool]($VersionText -match $pattern)
}

function Resolve-PgInstallAction {
    param(
        [bool]$PgCtlExists,
        [bool]$PostgresExists,
        [string]$VersionText,
        [string]$ExpectedVersion = $PgMinor
    )
    if ($PgCtlExists -and $PostgresExists -and
        (Test-PgVersionText -VersionText $VersionText -ExpectedVersion $ExpectedVersion)) {
        return 'skip'
    }
    return 'install'
}

function Get-PgBinaryVersionText {
    param([string]$ExePath)
    if (-not (Test-Path -LiteralPath $ExePath -PathType Leaf)) { return '' }
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $output = & $ExePath --version 2>$null
        if ($null -eq $output) { return '' }
        return (($output | ForEach-Object { "$_" }) -join ' ').Trim()
    } catch {
        return ''
    } finally {
        $ErrorActionPreference = $previous
    }
}

function Get-PgRootInstallAction {
    param([string]$PgRootPath, [string]$ExpectedVersion = $PgMinor)
    $bin = Join-Path $PgRootPath 'bin'
    $pgCtl = Join-Path $bin 'pg_ctl.exe'
    $postgres = Join-Path $bin 'postgres.exe'
    $hasCtl = Test-Path -LiteralPath $pgCtl -PathType Leaf
    $hasPostgres = Test-Path -LiteralPath $postgres -PathType Leaf
    $versionText = ''
    if ($hasCtl -and $hasPostgres) {
        $versionText = Get-PgBinaryVersionText -ExePath $postgres
    }
    return Resolve-PgInstallAction -PgCtlExists $hasCtl -PostgresExists $hasPostgres `
        -VersionText $versionText -ExpectedVersion $ExpectedVersion
}

function Get-PgExtensionStatements {
    return @(
        'CREATE EXTENSION IF NOT EXISTS vector;',
        'CREATE EXTENSION IF NOT EXISTS pg_trgm;'
    )
}

# Append a postgresql.conf line unless an uncommented KEY= already exists.
function Add-PgConfigLine {
    param(
        [string]$Path,
        [string]$Key,
        [string]$Line
    )
    if (-not (Test-Path $Path)) { throw "postgresql.conf not found: $Path" }
    $pattern = "^\s*$([regex]::Escape($Key))\s*="
    $existing = @(Get-Content -Path $Path | Where-Object { $_ -notmatch '^\s*#' -and $_ -match $pattern })
    if ($existing.Count -gt 0) { return $false }
    [System.IO.File]::AppendAllText($Path, "$Line`r`n")
    return $true
}

function Assert-PgVectorLayout {
    param([string]$PgRootPath)
    $dll = Join-Path (Join-Path $PgRootPath 'lib') 'vector.dll'
    $control = Join-Path (Join-Path (Join-Path $PgRootPath 'share') 'extension') 'vector.control'
    $missing = @()
    if (-not (Test-Path $dll)) { $missing += $dll }
    if (-not (Test-Path $control)) { $missing += $control }
    if ($missing.Count -gt 0) {
        throw "pgvector layout incomplete under $PgRootPath`: missing $($missing -join ', ')"
    }
    return $true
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

function Get-TarExePath {
    $cmd = Get-Command tar.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd -and $cmd.Source) { return [string]$cmd.Source }
    if ($env:SystemRoot) {
        $candidate = Join-Path $env:SystemRoot 'System32\tar.exe'
        if (Test-Path -LiteralPath $candidate -PathType Leaf) { return $candidate }
    }
    return $null
}

function Get-TarExtractArguments {
    param([string]$ZipPath, [string]$DestDir)
    return @('-xf', $ZipPath, '-C', $DestDir)
}

function Expand-ZipFast {
    param(
        [string]$ZipPath,
        [string]$DestDir,
        [string]$Label = ''
    )
    if (-not $Label) { $Label = (Split-Path -Leaf $ZipPath) }
    New-Item -ItemType Directory -Path $DestDir -Force | Out-Null
    $tarExe = Get-TarExePath
    if ($tarExe) {
        $tarArgs = Get-TarExtractArguments -ZipPath $ZipPath -DestDir $DestDir
        $argLine = ($tarArgs | ForEach-Object { Format-NativeArgument -Value "$_" }) -join ' '
        try {
            $tarResult = Invoke-TrackedProcess -FilePath $tarExe -Arguments $argLine -Label "extracting $Label"
            $tarExitCode = Resolve-NativeExitCode -ExitCode $tarResult.ExitCode
            if ($tarExitCode -eq 0) { return $true }
            Write-Warn "tar.exe exited with $tarExitCode; falling back to Expand-Archive"
        } catch {
            Write-Warn "tar.exe could not start ($($_.Exception.Message)); falling back to Expand-Archive"
        }
    } else {
        Write-Info "tar.exe not found; using Expand-Archive (slower)"
    }
    Write-Info "extracting $Label with Expand-Archive (this may take 1-2 minutes with no progress bar)..."
    Expand-Archive -Path $ZipPath -DestinationPath $DestDir -Force
    Write-Ok "extracted $Label (Expand-Archive)"
    return $false
}

# initdb argv as separate tokens. '--pwfile' and its path MUST stay two
# elements: the old `'--pwfile=' + (quoted path)` form inside an array literal
# was bound by PowerShell as two elements ('--pwfile=' and '<path>'), so
# initdb rejected the path as a surplus positional argument (verified live
# on Windows 11 / PS 5.1). Pure so the tests can pin the token split.
function Get-InitDbArguments {
    param(
        [string]$DataDirPath,
        [string]$PwFilePath,
        [string]$User
    )
    return @('-D', $DataDirPath, '-U', $User, '--pwfile', $PwFilePath,
        '--encoding=UTF8', '--locale=C', '--auth=scram-sha-256')
}

# PostgreSQL refuses elevated tokens; decide what the installer may do.
function Resolve-AdminDecision {
    param(
        [bool]$IsAdmin,
        [string]$Choice
    )
    if (-not $IsAdmin) { return 'continue' }
    switch ($Choice) {
        '1' { return 'de-elevate' }
        default { return 'abort' }
    }
}

function Format-NativeSummary {
    param(
        [string]$InstallDirPath,
        [string]$PgDataPath,
        [int]$Port,
        [string]$WebUiUrl
    )
    $lines = @(
        'sfoltire native stack is ready:'
        "  binaries:      $InstallDirPath"
        "  postgres data: $PgDataPath (port $Port)"
        "  web ui:        $WebUiUrl"
        "  embedder:      if skipped, install a 1024d local embedder in 1 click at $WebUiUrl -> Settings"
        '  uninstall:     installer menu [u], the Uninstall sfoltire shortcut, or scripts/uninstall.ps1'
    )
    return ($lines -join "`n")
}

function Set-DockerEnvPassword {
    param([string]$EnvPath)
    if (-not (Test-Path $EnvPath)) { return $false }
    $curPw = Get-EnvValue -Path $EnvPath -Key 'SFOLTIRE_PG_PASSWORD'
    if ([string]::IsNullOrWhiteSpace($curPw) -or ($curPw -eq 'CHANGE_ME')) {
        $newPw = New-PgPassword
        if (-not (Set-EnvValue -Path $EnvPath -Key 'SFOLTIRE_PG_PASSWORD' -Value $newPw)) {
            return $false
        }
        $curDb = Get-EnvValue -Path $EnvPath -Key 'DATABASE_URL'
        if ($curDb -and $curDb.Contains('CHANGE_ME')) {
            $encPw = [System.Uri]::EscapeDataString($newPw)
            Set-EnvValue -Path $EnvPath -Key 'DATABASE_URL' -Value ($curDb.Replace('CHANGE_ME', $encPw)) | Out-Null
        }
        return $true
    }
    return $false
}

# --- stopping a live install before replacing its binaries -----------------
# Replacing sfoltire.exe/sfoltire-tray.exe while they run fails with a
# Windows file-in-use error, so upgrading over a live install stops exactly
# the processes launched from $InstallDir (never a same-named binary from
# elsewhere). Tray first, with a ~3s grace window so its supervisor can shut
# down the managed gateway/PostgreSQL itself; then the gateway directly.
function Test-InstalledProcessRunning {
    param([string]$Name, [string]$ExePath)
    foreach ($process in @(Get-Process -Name $Name -ErrorAction SilentlyContinue)) {
        try {
            if ($process.Path -eq $ExePath) { return $true }
        } catch {
            Write-Verbose "could not inspect $($process.ProcessName) (pid $($process.Id)): $_"
        }
    }
    return $false
}

function Wait-InstalledProcessGone {
    param([string]$Name, [string]$ExePath, [double]$Seconds = 3)
    $deadline = (Get-Date).AddSeconds($Seconds)
    while ((Get-Date) -lt $deadline) {
        if (-not (Test-InstalledProcessRunning -Name $Name -ExePath $ExePath)) { return $true }
        Start-Sleep -Milliseconds 250
    }
    return (-not (Test-InstalledProcessRunning -Name $Name -ExePath $ExePath))
}

function Stop-RunningInstalledBinaries {
    foreach ($process in @(Get-Process -Name 'sfoltire-tray' -ErrorAction SilentlyContinue)) {
        try {
            if ($process.Path -eq $TrayExe) {
                Write-Info "stopping running sfoltire-tray (pid $($process.Id)) before replacing binaries"
                Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            }
        } catch {
            Write-Warn "could not stop sfoltire-tray (pid $($process.Id)): $($_.Exception.Message)"
        }
    }
    $null = Wait-InstalledProcessGone -Name 'sfoltire-tray' -ExePath $TrayExe -Seconds 3
    foreach ($process in @(Get-Process -Name 'sfoltire' -ErrorAction SilentlyContinue)) {
        try {
            if ($process.Path -eq $GatewayExe) {
                Write-Info "stopping running sfoltire gateway (pid $($process.Id)) before replacing binaries"
                Stop-Process -Id $process.Id -ErrorAction SilentlyContinue
            }
        } catch {
            Write-Warn "could not stop sfoltire gateway (pid $($process.Id)): $($_.Exception.Message)"
        }
    }
    $null = Wait-InstalledProcessGone -Name 'sfoltire' -ExePath $GatewayExe -Seconds 3
    if ((Test-InstalledProcessRunning -Name 'sfoltire-tray' -ExePath $TrayExe) -or
        (Test-InstalledProcessRunning -Name 'sfoltire' -ExePath $GatewayExe)) {
        Write-Warn "sfoltire is still running from $InstallDir; close it (tray Quit) and re-run"
        return $false
    }
    return $true
}

# Decide whether Option [3] (`Install-Binary`) should run `sfoltire init`,
# skip it cleanly (preserving an existing `.env` during upgrades), or go back.
function Resolve-BinaryInitDecision {
    param(
        [bool]$EnvExists,
        [string]$ConfirmAnswer = 'n'
    )
    if (-not $EnvExists) { return 'run_init' }
    if ($ConfirmAnswer -match '^(b|back)$') { return 'back' }
    if ($ConfirmAnswer -match '^(y|yes)$') { return 'run_init' }
    return 'skip_init'
}

# --- native binary + tray ----------------------------------------------
function Install-Binary {
    Write-StepNumber -Current 1 -Total 4 -Text 'Download & verify native binary + system tray'
    $flowStarted = Get-Date
    $tag = Get-LatestTag
    if (-not $tag) { throw 'GitHub returned no release tag' }
    Write-Ok "latest release: $tag"
    $asset = 'sfoltire-windows-x86_64.zip'
    $tmp = Join-Path $env:TEMP ("sfoltire-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    $trayWasRunning = Test-InstalledProcessRunning -Name 'sfoltire-tray' -ExePath $TrayExe
    try {
        $base = "https://github.com/$Repo/releases/download/$tag"
        $asset = 'sfoltire-windows-x86_64.zip'
        Write-Info "downloading $asset (the sfoltire release binary)..."
        Get-File -Url "$base/$asset" -Out (Join-Path $tmp $asset)
        Get-File -Url "$base/SHA256SUMS.txt" -Out (Join-Path $tmp 'SHA256SUMS.txt')
        Test-Sha256 -File (Join-Path $tmp $asset) -Sums (Join-Path $tmp 'SHA256SUMS.txt')
        # Stop a live install before its binaries are replaced (file-in-use).
        if (-not (Stop-RunningInstalledBinaries)) {
            throw "sfoltire is still running from $InstallDir; close it (tray Quit) and re-run"
        }
        $null = Expand-ZipFast -ZipPath (Join-Path $tmp $asset) -DestDir $tmp -Label $asset
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        foreach ($name in @('sfoltire.exe', 'sfoltire-tray.exe', '.env.example', 'README.md')) {
            $source = Join-Path $tmp $name
            if (Test-Path $source) {
                Copy-Item -Path $source -Destination (Join-Path $InstallDir $name) -Force
            }
        }
    } finally {
        Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (-not (Test-Path $GatewayExe)) {
        Write-Fail "$GatewayExe was not extracted from $asset"
        return
    }
    Write-Ok "installed $InstallDir"
    Add-UserPath -Dir $InstallDir
    Install-Shortcuts

    Write-StepNumber -Current 2 -Total 4 -Text 'Configuration (.env) & database check'
    Write-Info 'note: option [3] expects an existing local or LAN Postgres; option [1] upgrades an existing Full Native install and keeps pgdata'
    $envPath = Join-Path $InstallDir '.env'
    $envExists = [System.IO.File]::Exists($envPath)
    $confirmInit = 'n'
    if ($envExists) {
        $confirmInit = Read-Confirm -Prompt "Re-run sfoltire init wizard? (existing $envPath found)" -Default 'n'
    }
    $initDecision = Resolve-BinaryInitDecision -EnvExists $envExists -ConfirmAnswer $confirmInit
    if ($initDecision -eq 'back') { return }
    if ($initDecision -eq 'run_init') {
        if (-not (Invoke-Init)) {
            Write-Warn 'init was canceled or did not finish; returning to the menu'
            return
        }
    } else {
        Write-Ok "keeping existing $envPath (skipped sfoltire init)"
        $migrateFailed = $false
        $migCode = 0
        if (Test-DatabaseReady) {
            Write-Info 'running sfoltire migrate'
            $migResult = Invoke-MigrateStep -GatewayExePath $GatewayExe -WorkingDirectory $InstallDir -Label 'sfoltire migrate'
            $migCode = Resolve-NativeExitCode -ExitCode $migResult.ExitCode
            if ($migResult.Ok -and ($migCode -eq 0)) {
                Write-Ok 'sfoltire migrate finished'
            } else {
                $migrateFailed = $true
                Write-Warn (Format-MigrateExitWarning -ExitCode $migCode)
            }
        }
        if ($trayWasRunning) {
            Start-Tray | Out-Null
            if ($migrateFailed) {
                $box = Format-SetupIncompleteBox -Reason "sfoltire migrate failed (exit $migCode)" -LogDir $PgLogDir
                Write-Host ''
                if (Test-Path Env:NO_COLOR) { Write-Host $box } else { Write-Host $box -ForegroundColor Yellow }
                Write-Host ''
                return
            }
            $elapsedSec = [int]((Get-Date) - $flowStarted).TotalSeconds
            $redirected = $false
            try { $redirected = [Console]::IsOutputRedirected } catch { $redirected = $false }
            $unicode = Test-UnicodeBannerSupported -OutputRedirected $redirected
            $upNow = Get-EnvValue -Path $envPath -Key 'SFOLTIRE_UPSTREAM'
            if (-not $upNow) { $upNow = 'configured in .env' }
            Write-Host ''
            Write-Host (Format-ReadyBox -Mode 'Native Upgrade' -WebUiUrl $WebUi -UpstreamUrl $upNow -ElapsedSeconds $elapsedSec -Unicode $unicode)
            return
        }
    }

    Write-StepNumber -Current 3 -Total 4 -Text 'Coding harnesses & local embedder'
    $step = 0
    while ($true) {
        if ($step -eq 0) {
            $harnesses = @(Get-Harness)
            if ($harnesses.Count -eq 0) {
                Write-Info 'no coding harness detected; run "sfoltire integrate" later to connect one'
            } else {
                $answer = Read-Confirm ("connect detected coding harnesses (" + ($harnesses -join ', ') + ") now?")
                if ($answer -match '^(b|back)$') { return }
                if ($answer -match '^(y|yes)$') { Invoke-Integrate }
            }
            $step = 1
            continue
        }

        if ($step -eq 1) {
            if (-not (Test-Port -Port 8082)) {
                $answer = Read-Confirm 'no embedder is listening on :8082: set one up now?'
                if ($answer -match '^(b|back)$') { $step = 0; continue }
                if ($answer -match '^(y|yes)$') { Install-Embedder }
            }
            $step = 2
            continue
        }

        Write-StepNumber -Current 4 -Total 4 -Text 'Launch system tray & Web UI'
        $dbReady = Test-DatabaseReady
        if (-not $dbReady) {
            Write-Warn 'PostgreSQL is not reachable with the current DATABASE_URL'
            Write-Info "the tray will stay red until the database is up (check $InstallDir\.env)"
            Write-Host '  1) launch the Docker stack now (brings PostgreSQL 17 + pgvector; installs Docker Desktop first if needed)'
            Write-Host '  2) start the tray anyway (it will stay red until the DB is up)'
            Write-Host '  b) back'
            $choice = Read-Choice -Prompt 'choose [1-2, b]' -Default 'b'
            if ($choice -match '^(b|back)$') { $step = 1; continue }
            if ($choice -eq '1') {
                Install-DockerStack
                return
            }
            if ($choice -eq '2') {
                Start-Tray | Out-Null
                Open-WebUi
                return
            }
            Write-Warn 'choose 1, 2 or b'
            continue
        }

        $defaultStart = if ($trayWasRunning) { 'y' } else { 'n' }
        $answer = Read-Confirm -Prompt 'start the tray and open the Web UI?' -Default $defaultStart
        if ($answer -match '^(b|back)$') { $step = 1; continue }
        if ($answer -match '^(y|yes)$') {
            Start-Tray | Out-Null
            Open-WebUi
            $elapsedSec = [int]((Get-Date) - $flowStarted).TotalSeconds
            $redirected = $false
            try { $redirected = [Console]::IsOutputRedirected } catch { $redirected = $false }
            $unicode = Test-UnicodeBannerSupported -OutputRedirected $redirected
            $upNow = Get-EnvValue -Path $envPath -Key 'SFOLTIRE_UPSTREAM'
            if (-not $upNow) { $upNow = 'configured in .env' }
            Write-Host ''
            Write-Host (Format-ReadyBox -Mode 'Native Binary + Tray' -WebUiUrl $WebUi -UpstreamUrl $upNow -ElapsedSeconds $elapsedSec -Unicode $unicode)
        }
        return
    }
}

# --- Docker Compose stack ----------------------------------------------
function Install-DockerStack {
    Write-Step 'Docker Compose stack'
    while (-not (Test-Command 'docker')) {
        Write-Warn 'docker is not installed'
        if ($NeedsWsl2Helper) {
            Write-Host '  1) install Docker Engine in WSL2 (no Docker Desktop)'
            Write-Host '  b) back'
            $choice = Read-Choice -Prompt 'choose [1, b]' -Default 'b'
            if ($choice -match '^(b|back)$') { return }
            if ($choice -eq '1') {
                Install-Wsl2DockerEngine | Out-Null
            } else {
                Write-Warn 'choose 1 or b'
            }
        } else {
            Write-Host '  1) install Docker Desktop now (recommended)'
            Write-Host "     official page: $DockerDesktopUrl"
            Write-Host '  2) install Docker Engine in WSL2 (no Docker Desktop)'
            Write-Host '  b) back'
            $choice = Read-Choice -Prompt 'choose [1-2, b]' -Default 'b'
            if ($choice -match '^(b|back)$') { return }
            switch ($choice) {
                '1' { Install-DockerDesktop | Out-Null }
                '2' { Install-Wsl2DockerEngine | Out-Null }
                default { Write-Warn 'choose 1, 2 or b' }
            }
        }
        if (-not (Test-Command 'docker')) {
            Write-Info 'docker is still not on PATH; start Docker Desktop (or open a new terminal) and re-run the Docker stack option'
            return
        }
    }

    # CLI present does not mean the engine is up (fresh Docker Desktop install):
    # never reach `docker compose up` until `docker info` actually succeeds.
    if (-not (Resolve-DockerDaemon)) { return }

    $composeCode = Invoke-NativeQuiet { & docker compose version }
    if ($composeCode -ne 0) {
        Write-Warn 'the Docker Compose plugin is missing (docker compose version failed)'
        $answer = Read-Confirm 'install the Compose plugin into the user profile now?'
        if ($answer -match '^(b|back)$') { return }
        if ($answer -match '^(y|yes)$') {
            Install-DockerComposePlugin | Out-Null
        }
        if ((Invoke-NativeQuiet { & docker compose version }) -ne 0) {
            Write-Warn 'docker compose is still unavailable'
            return
        }
    }

    $flowStarted = Get-Date
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
    Get-FileWithBackup -Url "$RawBase/docker-compose.yml" -Out (Join-Path $DataDir 'docker-compose.yml')
    New-Item -ItemType Directory -Path (Join-Path $DataDir 'docker') -Force | Out-Null
    Get-FileWithBackup -Url "$RawBase/docker/init.sql" -Out (Join-Path $DataDir 'docker\init.sql')
    Write-Ok "saved $(Join-Path $DataDir 'docker-compose.yml') (+ docker\init.sql)"
    $envFile = Join-Path $DataDir '.env'
    $envPreexisting = Test-Path $envFile
    if ($envPreexisting) {
        Write-Warn "$envFile already exists; keeping it"
    } else {
        Get-File -Url "$RawBase/.env.example" -Out $envFile
        Write-Ok "saved $envFile"
        if (Set-DockerEnvPassword -EnvPath $envFile) {
            Write-Ok "generated random SFOLTIRE_PG_PASSWORD in $envFile"
        }
    }
    $llm = Get-LlmPort
    $suggestion = 'http://host.docker.internal:8080/v1'
    if ($llm.Count -gt 0) {
        $suggestion = "http://host.docker.internal:$($llm[0])/v1"
    }
    Write-Info 'use host.docker.internal for a local LLM, or http://<LAN-IP>:<port>/v1 for a LAN host'

    $chosenUpstream = $suggestion
    $step = 0
    while ($true) {
        if ($step -eq 0) {
            $upstream = Read-Choice -Prompt "SFOLTIRE_UPSTREAM [$suggestion]" -Default $suggestion
            if ($upstream -match '^(b|back)$') { return }
            $chosenUpstream = $upstream
            if (Set-EnvValue -Path $envFile -Key 'SFOLTIRE_UPSTREAM' -Value $upstream) {
                Write-Ok "SFOLTIRE_UPSTREAM=$upstream (backup: .env.bak)"
            } else {
                Write-Warn "could not update $envFile"
            }
            $step = 1
            continue
        }
        $answer = Read-Confirm 'start the tray in External Monitor mode?'
        if ($answer -match '^(b|back)$') { $step = 0; continue }
        if ($answer -match '^(y|yes)$') { Start-Tray | Out-Null }
        break
    }

    if ((Test-Port -Port 8082) -and (-not $envPreexisting) -and (-not (Get-EnvValue -Path $envFile -Key 'SFOLTIRE_EMBED_PORT'))) {
        Set-EnvValue -Path $envFile -Key 'SFOLTIRE_EMBED_PORT' -Value '8085' | Out-Null
        Write-Info 'port :8082 is already in use on this host; mapped bundled Docker embedder to :8085 (SFOLTIRE_EMBED_PORT=8085)'
    }

    Write-Info 'pulling images; the first boot downloads ~373 MB of Harrier-0.6B ONNX weights'
    Push-Location $DataDir
    try {
        $null = Invoke-NativeQuiet { & docker compose pull }
        & docker compose up -d
        if ($LASTEXITCODE -ne 0) {
            Write-Warn 'docker compose up failed; check Docker Desktop / Engine'
            return
        }
    } finally {
        Pop-Location
    }
    Write-Info 'waiting for the Web UI health check (up to 30s)...'
    $dockerDbOk = $false
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline) {
        try {
            $health = Invoke-RestMethod -Uri "$WebUi/health" -TimeoutSec 2 -UseBasicParsing
            if (($health.db_ok -eq $true) -or ($health.db.ok -eq $true)) { $dockerDbOk = $true; break }
        } catch {
            # Still starting; keep polling until the deadline.
        }
        Start-Sleep -Milliseconds 1000
    }
    if ($dockerDbOk) {
        Write-Ok "stack is healthy (db_ok=true): $WebUi"
    } else {
        Write-Warn "stack started on $WebUi but health check did not confirm db_ok within 30s; run 'docker compose logs sfoltire' in $DataDir"
    }
    $elapsedSec = [int]((Get-Date) - $flowStarted).TotalSeconds
    $redirected = $false
    try { $redirected = [Console]::IsOutputRedirected } catch { $redirected = $false }
    $unicode = Test-UnicodeBannerSupported -OutputRedirected $redirected
    Write-Host ''
    Write-Host (Format-ReadyBox -Mode 'Docker Compose' -WebUiUrl $WebUi -UpstreamUrl $chosenUpstream -ElapsedSeconds $elapsedSec -Unicode $unicode)
    Open-WebUi
}

# --- [6] WSL2 helper: WSL2 + Ubuntu + Docker Engine -------------------------
function Enable-Wsl2Stack {
    $helperName = if ($IsLtsc) { 'Windows 10/11 LTSC helper' } else { 'WSL2 + Docker Engine helper' }
    Write-Step "$helperName`: WSL2 + Ubuntu + Docker Engine"
    if (-not $NeedsWsl2Helper) {
        Write-Warn 'this helper is only offered on builds that cannot run Docker Desktop (before Windows 10 22H2 / Windows 11 23H2)'
        return
    }
    if (-not (Test-IsAdmin)) {
        Write-Warn 'this option needs Administrator'
        Write-Info 'right-click PowerShell, choose "Run as administrator", then run the installer again'
        return
    }

    if ($Windows.Build -lt 22000) {
        Write-Info 'enabling Microsoft-Windows-Subsystem-Linux and VirtualMachinePlatform'
        & dism.exe /online /enable-feature /featurename:Microsoft-Windows-Subsystem-Linux /all /norestart
        if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 3010) {
            Write-Warn "dism failed with exit code $LASTEXITCODE"
            return
        }
        & dism.exe /online /enable-feature /featurename:VirtualMachinePlatform /all /norestart
        if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 3010) {
            Write-Warn "dism failed with exit code $LASTEXITCODE"
            return
        }
        if (Test-Path 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending') {
            Write-Warn 'a reboot is required to finish enabling WSL2'
            Write-Info 'reboot, then run the installer again and pick the WSL2 helper'
            return
        }

        $msi = Join-Path $env:TEMP 'wsl_update_x64.msi'
        Write-Info 'downloading the WSL2 kernel update'
        Get-File -Url 'https://wslstorestorage.blob.core.windows.net/wslblob/wsl_update_x64.msi' -Out $msi
        Assert-AuthenticodeValid -Path $msi -Label 'wsl_update_x64.msi'
        $msiProcess = Start-Process msiexec.exe -ArgumentList "/i `"$msi`" /quiet /norestart" -Wait -PassThru
        Remove-Item -Path $msi -Force -ErrorAction SilentlyContinue
        if ($msiProcess.ExitCode -ne 0 -and $msiProcess.ExitCode -ne 3010) {
            Write-Warn "the WSL2 kernel MSI failed with exit code $($msiProcess.ExitCode)"
            return
        }
        Write-Ok 'WSL2 kernel installed'

        $wslVersion = Invoke-NativeQuiet { & wsl.exe --set-default-version 2 }
        if ($wslVersion -ne 0) {
            Write-Warn 'could not set the WSL default version to 2'
            return
        }
    } else {
        # Windows 11 LTSC already ships the newer wsl.exe; do not touch DISM.
        $install = Invoke-NativeQuiet { & wsl.exe --install --no-distribution }
        if ($install -ne 0) {
            Write-Warn "wsl --install --no-distribution exited with code $install"
            Write-Info 'enable the "Windows Subsystem for Linux" optional feature and retry'
            return
        }
        $null = Invoke-NativeQuiet { & wsl.exe --set-default-version 2 }
    }

    if (-not (Install-UbuntuRootfs)) { return }
    Install-DockerEngineInWsl | Out-Null
}

# --- [4] local embedder ----------------------------------------------------
# Ollama bundles its own llama-server.exe under ...\Ollama\lib\ollama\. That
# binary is owned by Ollama and must never be picked up as the standalone
# sfoltire embedder (or killed by the uninstaller).
function Test-IsOllamaBundledLlamaServer {
    param([string]$Path)
    if ([string]::IsNullOrWhiteSpace($Path)) { return $false }
    $normalized = $Path.Replace('/', '\')
    return ($normalized -match '(?i)\\Ollama\\lib\\ollama\\')
}

function Get-LlamaServer {
    foreach ($name in @('llama-server', 'llama-server.exe')) {
        $cmd = Get-Command $name -ErrorAction SilentlyContinue
        if ($cmd) {
            $source = $cmd.Source
            if (-not $source) { $source = $cmd.Path }
            if ($source -and (-not (Test-IsOllamaBundledLlamaServer -Path $source))) {
                return $source
            }
        }
    }
    $roots = @(
        (Join-Path $InstallDir 'llama'),
        $InstallDir,
        (Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Packages'),
        (Join-Path $env:LOCALAPPDATA 'Programs')
    )
    foreach ($root in $roots) {
        if (-not (Test-Path $root)) { continue }
        $hit = Get-ChildItem -Path $root -Filter 'llama-server.exe' -Recurse -Depth 6 -ErrorAction SilentlyContinue |
            Where-Object { -not (Test-IsOllamaBundledLlamaServer -Path $_.FullName) } |
            Select-Object -First 1
        if ($hit) { return $hit.FullName }
    }
    return $null
}

function Select-LlamaCppAsset {
    # Prefer the portable CPU build (no AVX2 requirement), then AVX2, then any
    # CPU-only Windows x64 zip. GPU/runtime builds (CUDA, Vulkan, ...) are
    # deliberately skipped: the generic fallback below must never match them.
    param($Assets)
    $list = @($Assets)
    # Matches any GPU/runtime zip name in any casing.
    $gpuPattern = '(?i)(cuda|cudart|vulkan|sycl|hip|rocm|opencl|kompute)'
    $asset = $list | Where-Object { $_.name -match '^llama-.*bin-win-cpu-x64\.zip$' } | Select-Object -First 1
    if (-not $asset) {
        $asset = $list | Where-Object { $_.name -match '^llama-.*bin-win-avx2-x64\.zip$' } | Select-Object -First 1
    }
    if (-not $asset) {
        # Generic Windows x64 zip fallback, but anchored to llama- zips and
        # filtered through the GPU exclusion: 'cudart-llama-bin-win-cuda-*'
        # runtime zips must never be picked here.
        $asset = $list | Where-Object {
            $_.name -match '^llama-.*bin-win-.*x64\.zip$' -and $_.name -notmatch $gpuPattern
        } | Select-Object -First 1
    }
    return $asset
}

function Get-AssetSha256Digest {
    param($Asset)
    if ($null -eq $Asset) { return $null }
    if ($Asset.PSObject.Properties['digest'] -and $Asset.digest -match '^sha256:([0-9a-fA-F]{64})$') {
        return $Matches[1].ToLowerInvariant()
    }
    return $null
}

function Install-LlamaCppZip {
    # No winget (LTSC / debloated image): fetch the official Windows x64 CPU
    # build straight from ggml-org/llama.cpp and keep it under <install>\llama.
    $dest = Join-Path $InstallDir 'llama'
    New-Item -ItemType Directory -Path $dest -Force | Out-Null
    try {
        Write-Info 'querying recent llama.cpp releases (GitHub API)'
        # /releases/latest only carries the nightly tag file (no zip assets),
        # so iterate the 10 most recent releases newest-first and take the
        # first one whose assets include a Windows x64 CPU zip.
        $releases = Invoke-RestMethod -Uri 'https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10' -UseBasicParsing -Headers @{ 'User-Agent' = 'sfoltire-installer' }
        $asset = $null
        $matchedRelease = $null
        foreach ($release in @($releases)) {
            $candidate = Select-LlamaCppAsset -Assets $release.assets
            if ($candidate) {
                $asset = $candidate
                $matchedRelease = $release
                break
            }
        }
        if (-not $asset) { throw 'no recent llama.cpp release has a Windows x64 CPU zip asset' }
        $expectedSha = Get-AssetSha256Digest -Asset $asset
        $companionAsset = $null
        if (-not $expectedSha -and $matchedRelease -and $matchedRelease.assets) {
            $companionAsset = @($matchedRelease.assets) | Where-Object {
                $_.name -eq ($asset.name + '.sha256') -or $_.name -like 'SHA256SUMS*'
            } | Select-Object -First 1
        }
        if (-not $expectedSha -and -not $companionAsset) {
            Write-Warn "GitHub Releases API omitted a sha256 digest and checksum asset for $($asset.name)"
            throw "no verifiable SHA-256 digest or checksum asset for $($asset.name)"
        }
        $zip = Join-Path $env:TEMP $asset.name
        Write-Info "downloading $($asset.name) (~$([math]::Round($asset.size / 1MB)) MB)"
        Get-File -Url $asset.browser_download_url -Out $zip
        try {
            if ($expectedSha) {
                Assert-Sha256Digest -File $zip -Expected $expectedSha -Label $asset.name
            } else {
                $sumFile = Join-Path $env:TEMP ("llama-sha-" + [guid]::NewGuid().ToString('N') + '.txt')
                try {
                    Get-File -Url $companionAsset.browser_download_url -Out $sumFile
                    if ($companionAsset.name -like 'SHA256SUMS*') {
                        Test-Sha256 -File $zip -Sums $sumFile
                    } else {
                        Test-Sha256Value -File $zip -ChecksumFile $sumFile
                    }
                } finally {
                    Remove-Item -Path $sumFile -Force -ErrorAction SilentlyContinue
                }
            }
        } catch {
            Remove-Item -Path $zip -Force -ErrorAction SilentlyContinue
            throw
        }
        $null = Expand-ZipFast -ZipPath $zip -DestDir $dest -Label $asset.name
        Remove-Item -Path $zip -Force -ErrorAction SilentlyContinue
        $exe = Get-ChildItem -Path $dest -Filter 'llama-server.exe' -Recurse -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $exe) { throw 'llama-server.exe was not found after extracting the archive' }
        Write-Ok "llama.cpp installed: $($exe.FullName)"
        return $exe.FullName
    } catch {
        Write-Warn "could not download llama.cpp: $($_.Exception.Message)"
        Write-Info "official release: $LlamaCppUrl"
        return $null
    }
}

function Install-LlamaCpp {
    $existing = Get-LlamaServer
    if ($existing) {
        Write-Ok "llama.cpp already installed: $existing"
        return $true
    }
    if (-not (Test-Command 'winget')) {
        $answer = Read-Confirm "llama.cpp is missing and winget is unavailable: download the official Windows x64 CPU build into $InstallDir\llama now?"
        if ($answer -match '^(b|back)$') { return $null }
        if ($answer -match '^(y|yes)$') {
            $exe = Install-LlamaCppZip
            if ($exe) { return $true }
            return $false
        }
        Write-Info "official release: $LlamaCppUrl"
        return $false
    }
    $answer = Read-Confirm 'llama.cpp is missing: install it with winget now?'
    if ($answer -match '^(b|back)$') { return $null }
    if ($answer -match '^(y|yes)$') {
        $ok = Install-WingetPackage -Id 'ggml.llamacpp' -Name 'llama.cpp' -Url $LlamaCppUrl
        if ($ok) {
            $existing = Get-LlamaServer
            if ($existing) { return $true }
            Write-Warn 'llama.cpp was installed but llama-server.exe is not visible yet'
            Write-Info 'open a new terminal or re-run this option after the PATH refreshes'
            return $false
        }
    } else {
        Write-Info "official release: $LlamaCppUrl"
    }
    return $false
}

function ConvertFrom-HfModel {
    param([string]$Text)
    $value = $Text.Trim()
    if (-not $value) { return $null }
    $repo = ''
    $quant = 'Q8_0'
    if ($value -match '^https?://(www\.)?huggingface\.co/(.+)$') {
        $path = $Matches[2]
        $path = ($path -split '[?#]')[0].Trim('/')
        $parts = $path -split '/'
        if ($parts.Count -lt 2) { return $null }
        $second = $parts[1]
        if ($second -match '^([^:]+):([^:]+)$') {
            $repo = "$($parts[0])/$($Matches[1])"
            $quant = $Matches[2]
        } else {
            $repo = "$($parts[0])/$second"
        }
    } elseif ($value -match '^([^:\s]+/[^:\s]+):([^:\s]+)$') {
        $repo = $Matches[1]
        $quant = $Matches[2]
    } elseif ($value -match '^[^/\s]+/[^/\s]+$') {
        $repo = $value
    } else {
        return $null
    }
    return [pscustomobject]@{ Repo = $repo; Quant = $quant }
}

# Auto-flow embedder: mirrors the Web UI's recommended `harrier-q4` preset
# (Q4_K_M, ~373 MB) instead of Q8_0 (~610 MB). Q8_0 stays selectable in the
# manual picker (option [4]).
function Get-AutoEmbedderPreset {
    return [pscustomobject]@{
        Label = 'harrier-oss-v1-0.6b'
        Repo = 'SuperPauly/harrier-oss-v1-0.6b-gguf'
        Quant = 'Q4_K_M'
        Pooling = 'last'
        Url = 'https://huggingface.co/microsoft/harrier-oss-v1-0.6b'
    }
}

function Select-EmbeddingModel {
    :model while ($true) {
        Write-Host ''
        Write-Host '  Embedding models (all 1024d, compatible with halfvec(1024)):'
        Write-Host '  1) microsoft/harrier-oss-v1-0.6b  (recommended)'
        Write-Host '     1024d, fast multilingual - Q8_0 ~604 MB / Q4_K_M ~373 MB - pooling last'
        Write-Host '     https://huggingface.co/microsoft/harrier-oss-v1-0.6b'
        Write-Host '  2) Qwen/Qwen3-Embedding-0.6B'
        Write-Host '     1024d, 100+ languages - Q8_0 ~639 MB - pooling last'
        Write-Host '     https://huggingface.co/Qwen/Qwen3-Embedding-0.6B'
        Write-Host '  3) BAAI/bge-m3'
        Write-Host '     1024d, 100+ languages - Q8_0 ~610 MB - pooling cls'
        Write-Host '     https://huggingface.co/BAAI/bge-m3'
        Write-Host '  4) custom Hugging Face URL or org/repo:quant'
        Write-Host '  b) back'
        $choice = Read-Choice -Prompt 'choose [1-4, b]' -Default '1'
        if ($choice -match '^(b|back)$') { return $null }
        switch ($choice) {
            '1' {
                $quant = Read-Choice -Prompt 'quant [Q8_0] (Q4_K_M is smaller)' -Default 'Q8_0'
                if ($quant -match '^(b|back)$') { continue model }
                if ($quant -notmatch '^(Q8_0|Q4_K_M)$') {
                    Write-Warn 'choose Q8_0 or Q4_K_M'
                    continue model
                }
                return [pscustomobject]@{
                    Label = 'harrier-oss-v1-0.6b'
                    Repo = 'SuperPauly/harrier-oss-v1-0.6b-gguf'
                    Quant = $quant
                    Pooling = 'last'
                    Url = 'https://huggingface.co/microsoft/harrier-oss-v1-0.6b'
                }
            }
            '2' {
                return [pscustomobject]@{
                    Label = 'Qwen3-Embedding-0.6B'
                    Repo = 'Qwen/Qwen3-Embedding-0.6B-GGUF'
                    Quant = 'Q8_0'
                    Pooling = 'last'
                    Url = 'https://huggingface.co/Qwen/Qwen3-Embedding-0.6B'
                }
            }
            '3' {
                return [pscustomobject]@{
                    Label = 'bge-m3'
                    Repo = 'cstr/bge-m3-GGUF'
                    Quant = 'Q8_0'
                    Pooling = 'cls'
                    Url = 'https://huggingface.co/BAAI/bge-m3'
                }
            }
            '4' {
                $custom = Read-Choice -Prompt 'HF URL or org/repo:quant' -Default ''
                if ($custom -match '^(b|back)$') { continue model }
                $parsed = ConvertFrom-HfModel -Text $custom
                if (-not $parsed) {
                    Write-Warn 'unrecognized reference; use https://huggingface.co/org/repo or org/repo:quant'
                    continue model
                }
                $pooling = Read-Choice -Prompt 'pooling [last] (last/cls/mean)' -Default 'last'
                if ($pooling -match '^(b|back)$') { continue model }
                if ($pooling -notmatch '^(last|cls|mean)$') {
                    Write-Warn 'choose last, cls or mean'
                    continue model
                }
                return [pscustomobject]@{
                    Label = $parsed.Repo
                    Repo = $parsed.Repo
                    Quant = $parsed.Quant
                    Pooling = $pooling
                    Url = "https://huggingface.co/$($parsed.Repo)"
                }
            }
            default { Write-Warn 'choose 1-4 or b' }
        }
    }
}

function Write-EmbedderLauncher {
    param(
        [string]$Directory,
        [string]$LlamaExe,
        [string]$Repo,
        [string]$Quant,
        [string]$Pooling,
        [string]$Label
    )
    New-Item -ItemType Directory -Path $Directory -Force | Out-Null
    $path = Join-Path $Directory 'start-embedder.cmd'
    $llama = if ($LlamaExe) { $LlamaExe } else { 'llama-server' }
    $content = @"
@echo off
setlocal
rem sfoltire local embedder: $Label (${Repo}:${Quant}, pooling $Pooling)
set "LLAMA=$llama"
if not exist "%LLAMA%" (
  where llama-server >nul 2>&1
  if errorlevel 1 (
    echo llama-server was not found. Install llama.cpp first:
    echo   winget install -e --id ggml.llamacpp
    exit /b 1
  )
  set "LLAMA=llama-server"
)
"%LLAMA%" -hf ${Repo}:${Quant} --embedding --pooling $Pooling --port 8082 --host 127.0.0.1
"@
    Set-Content -Path $path -Value $content -Encoding ASCII
    Write-Ok "wrote $path"
    return $path
}

function Get-PrimaryEnvPath {
    $native = Join-Path $InstallDir '.env'
    $docker = Join-Path $DataDir '.env'
    if (Test-Path $native) { return $native }
    if (Test-Path $docker) { return $docker }
    if (Test-Path $GatewayExe) { return $native }
    return $docker
}

function Set-EmbedderEnv {
    param([string]$Path, [string]$Url)
    if (-not (Test-Path $Path)) {
        New-Item -ItemType File -Path $Path -Force | Out-Null
    }
    Set-EnvValue -Path $Path -Key 'SFOLTIRE_EMBED_URL' -Value $Url | Out-Null
    Set-EnvValue -Path $Path -Key 'SFOLTIRE_EMBED_MODEL' -Value 'auto' | Out-Null
    Set-EnvValue -Path $Path -Key 'SFOLTIRE_EMBED_DIM' -Value '1024' | Out-Null
    Write-Ok "updated $Path (SFOLTIRE_EMBED_URL=$Url, SFOLTIRE_EMBED_MODEL=auto)"
}

function Install-Embedder {
    Write-Step 'Local embedder (llama.cpp)'
    $llama = Get-LlamaServer
    if (-not $llama) {
        while (-not $llama) {
            Write-Warn 'llama-server (llama.cpp) was not found on PATH'
            Write-Host '  1) install llama.cpp now (winget, or the official CPU zip when winget is unavailable)'
            Write-Host '  2) show the official release page'
            Write-Host '  b) back'
            $choice = Read-Choice -Prompt 'choose [1-2, b]' -Default '1'
            if ($choice -match '^(b|back)$') { return }
            switch ($choice) {
                '1' {
                    $installed = Install-LlamaCpp
                    if ($null -eq $installed) { return }
                    if ($installed) { $llama = Get-LlamaServer }
                }
                '2' { Start-Process $LlamaCppUrl | Out-Null }
                default { Write-Warn 'choose 1, 2 or b' }
            }
        }
    } else {
        Write-Ok "llama-server: $llama"
    }

    $model = Select-EmbeddingModel
    if ($null -eq $model) { return }

    $envPath = Get-PrimaryEnvPath
    $envDir = Split-Path -Parent $envPath
    $launcher = Write-EmbedderLauncher -Directory $envDir -LlamaExe $llama -Repo $model.Repo -Quant $model.Quant -Pooling $model.Pooling -Label $model.Label

    $url = 'http://127.0.0.1:8082'
    if ($envDir -eq $DataDir) {
        $url = 'http://host.docker.internal:8082'
        Write-Info 'Docker stack environment detected: using host.docker.internal:8082'
    }
    Set-EmbedderEnv -Path $envPath -Url $url
    Write-Info "model page: $($model.Url)"

    $answer = Read-Confirm 'start the embedder now? (the first run downloads the model)' -Default 'y'
    if ($answer -match '^(b|back)$') { return }
    if ($answer -match '^(y|yes)$') {
        try {
            Start-Process -FilePath 'cmd.exe' -ArgumentList @('/c', "`"$launcher`"") -WindowStyle Minimized | Out-Null
            Write-Ok 'embedder starting (first run downloads the model)'
        } catch {
            Write-Warn "could not start the embedder: $($_.Exception.Message)"
            Write-Info "start it later: $launcher"
        }
    } else {
        Write-Info "start it later: $launcher"
    }
}

# --- [6] install missing tools ---------------------------------------------
# Grouped, with exactly ONE LLM runtime to pick from (never all three at
# once). No standalone PostgreSQL here: the winget build lacks pgvector;
# menu [1] already provides portable PG17 + pgvector.
function Get-ToolCatalog {
    return @(
        [pscustomobject]@{
            Name = 'llama.cpp'
            Id = 'ggml.llamacpp'
            Url = $LlamaCppUrl
            Group = 'LLM runtime (pick ONE)'
            Present = { [bool](Get-LlamaServer) }
        },
        [pscustomobject]@{
            Name = 'Ollama'
            Id = 'Ollama.Ollama'
            Url = 'https://ollama.com/download'
            Group = 'LLM runtime (pick ONE)'
            Present = { (Test-Command 'ollama') }
        },
        [pscustomobject]@{
            Name = 'LM Studio'
            Id = 'ElementLabs.LMStudio'
            Url = 'https://lmstudio.ai/'
            Group = 'LLM runtime (pick ONE)'
            Present = {
                (Test-Command 'lms') -or
                (Test-Path (Join-Path $env:LOCALAPPDATA 'LM-Studio')) -or
                (Test-Path (Join-Path $env:LOCALAPPDATA 'Programs\LM Studio'))
            }
        },
        [pscustomobject]@{
            Name = 'FFmpeg'
            Id = 'Gyan.FFmpeg'
            Url = 'https://ffmpeg.org/download.html'
            Group = 'Media'
            Present = { (Test-Command 'ffmpeg') }
        },
        [pscustomobject]@{
            Name = 'Docker Desktop'
            Id = 'Docker.DockerDesktop'
            Url = $DockerDesktopUrl
            Group = 'Container'
            Present = { (Test-Command 'docker') }
        }
    )
}

function Install-MissingTools {
    Write-Step 'Install missing tools'
    $catalog = Get-ToolCatalog
    $installedNow = @{}
    while ($true) {
        $missing = @()
        foreach ($tool in $catalog) {
            if ($installedNow.ContainsKey($tool.Name)) { continue }
            if (-not (& $tool.Present)) { $missing += $tool }
        }
        if ($missing.Count -eq 0) {
            Write-Ok 'all catalogued tools are installed'
            return
        }
        Write-Info 'missing tools (LLM runtime: pick ONE of llama.cpp / Ollama / LM Studio):'
        $index = 1
        $lastGroup = ''
        foreach ($tool in $missing) {
            if ($tool.Group -ne $lastGroup) {
                Write-Host "  [$($tool.Group)]"
                $lastGroup = $tool.Group
            }
            Write-Host ("    {0}) {1}  ({2})" -f $index, $tool.Name, $tool.Id)
            $index++
        }
        Write-Host '  b) back'
        $choice = Read-Choice -Prompt "choose [1-$($missing.Count), b]" -Default 'b'
        if ($choice -match '^(b|back)$') { return }
        $number = 0
        if (-not [int]::TryParse($choice, [ref]$number)) {
            Write-Warn "choose 1-$($missing.Count) or b"
            continue
        }
        if ($number -lt 1 -or $number -gt $missing.Count) {
            Write-Warn "choose 1-$($missing.Count) or b"
            continue
        }
        $tool = $missing[$number - 1]
        if (Install-WingetPackage -Id $tool.Id -Name $tool.Name -Url $tool.Url) {
            $installedNow[$tool.Name] = $true
        }
    }
}

# --- full native stack (portable PostgreSQL 17, no Docker, no admin) -----
function Test-VcRuntime {
    $roots = @()
    if ($env:SystemRoot) { $roots += (Join-Path $env:SystemRoot 'System32') }
    $pgBin = Join-Path $PgRoot 'bin'
    if (Test-Path $pgBin) { $roots += $pgBin }
    foreach ($dll in @('vcruntime140.dll', 'vcruntime140_1.dll')) {
        $found = $false
        foreach ($root in $roots) {
            if (Test-Path (Join-Path $root $dll)) { $found = $true; break }
        }
        if (-not $found) { return $false }
    }
    return $true
}

function Ensure-VcRuntime {
    if (Test-VcRuntime) {
        Write-Ok 'Microsoft Visual C++ runtime (x64) found'
        return $true
    }
    Write-Warn 'vcruntime140.dll / vcruntime140_1.dll not found: the portable PostgreSQL binaries need the Microsoft Visual C++ Redistributable (x64)'
    $answer = Read-Confirm 'install it now with winget (Microsoft.VCRedist.2015+.x64)?'
    if ($answer -match '^(b|back)$') { return $false }
    $installed = $false
    if ($answer -match '^(y|yes)$') {
        # Not recorded: the uninstaller must never offer to remove the VC++
        # runtime that PostgreSQL itself depends on.
        $installed = Install-WingetPackage -Id 'Microsoft.VCRedist.2015+.x64' -Name 'Microsoft Visual C++ Redistributable x64' -Url $VcRedistUrl -Record $false
    }
    if (-not $installed) {
        $answer = Read-Confirm "download and run vc_redist.x64.exe (/install /quiet /norestart) from $VcRedistUrl ?"
        if ($answer -match '^(b|back)$') { return $false }
        if ($answer -match '^(y|yes)$') {
            $exe = Join-Path $env:TEMP ("vc_redist-" + [guid]::NewGuid().ToString('N') + '.exe')
            try {
                Get-File -Url $VcRedistUrl -Out $exe
                Assert-AuthenticodeValid -Path $exe -Label 'vc_redist.x64.exe'
                $process = Start-Process -FilePath $exe -ArgumentList '/install', '/quiet', '/norestart' -Wait -PassThru
                if ($process.ExitCode -eq 0 -or $process.ExitCode -eq 1638) {
                    Write-Ok 'Visual C++ Redistributable installed'
                    $installed = $true
                } else {
                    Write-Warn "vc_redist exited with $($process.ExitCode)"
                }
            } catch {
                Write-Warn "could not run vc_redist: $($_.Exception.Message)"
            } finally {
                Remove-Item -Path $exe -Force -ErrorAction SilentlyContinue
            }
        }
    }
    if (Test-VcRuntime) { return $true }
    Write-Warn 'Visual C++ runtime still missing; install it and re-run Full Native Install'
    return $installed
}

# Re-run the native install under a de-elevated (non-admin) token so initdb
# and pg_ctl pass PostgreSQL's own elevation refusal. The bootstrap script
# lives in TEMP and is always deleted afterwards.
function Invoke-DeElevatedNative {
    param([switch]$AutoFlow)
    $modeArg = if ($AutoFlow) { '-Auto' } else { '-Native' }
    $scriptPath = $null
    if ($PSScriptRoot) {
        $candidate = Join-Path $PSScriptRoot 'install.ps1'
        if (Test-Path $candidate) { $scriptPath = $candidate }
    }
    $bootstrap = Join-Path $env:TEMP ("sfoltire-native-" + [guid]::NewGuid().ToString('N') + '.ps1')
    try {
        if ($scriptPath) {
            $escaped = $scriptPath.Replace("'", "''")
            $content = @(
                "`$ErrorActionPreference = 'Stop'"
                'try {'
                "    & '$escaped' $modeArg"
                '    exit 0'
                '} catch {'
                '    Write-Host "native install failed: $_"'
                '    exit 1'
                '}'
            )
        } else {
            $content = @(
                "`$ErrorActionPreference = 'Stop'"
                "`$ProgressPreference = 'SilentlyContinue'"
                "`$tmp = Join-Path `$env:TEMP ('sfoltire-install-' + [guid]::NewGuid().ToString('N') + '.ps1')"
                "Invoke-WebRequest -Uri '$RawBase/scripts/install.ps1' -OutFile `$tmp -UseBasicParsing"
                'try {'
                "    & `$tmp $modeArg"
                '    exit 0'
                '} catch {'
                '    Write-Host "native install failed: $_"'
                '    exit 1'
                '} finally {'
                '    Remove-Item -Path $tmp -Force -ErrorAction SilentlyContinue'
                '}'
            )
        }
        Set-Content -Path $bootstrap -Value $content -Encoding ASCII
        Write-Info 're-running the PostgreSQL steps under a de-elevated token (runas /trustlevel)...'
        $runasCommand = "powershell -NoProfile -ExecutionPolicy Bypass -File `"$bootstrap`""
        $process = Start-Process -FilePath 'runas.exe' -ArgumentList "/trustlevel:0x20000 `"$runasCommand`"" -Wait -PassThru
        if ($process.ExitCode -eq 0) {
            Write-Ok 'de-elevated native install finished'
            return $true
        }
        Write-Warn "de-elevated run exited with $($process.ExitCode)"
        return $false
    } catch {
        Write-Warn "could not start the de-elevated run: $($_.Exception.Message)"
        return $false
    } finally {
        Remove-Item -Path $bootstrap -Force -ErrorAction SilentlyContinue
    }
}

function Install-ReleaseBinaries {
    $tag = Get-LatestTag
    if (-not $tag) { throw 'GitHub returned no release tag' }
    Write-Ok "latest release: $tag"
    $tmp = Join-Path $env:TEMP ("sfoltire-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $tmp -Force | Out-Null
    try {
        $base = "https://github.com/$Repo/releases/download/$tag"
        $asset = 'sfoltire-windows-x86_64.zip'
        Write-Info "downloading $asset (the sfoltire release binary)..."
        Get-File -Url "$base/$asset" -Out (Join-Path $tmp $asset)
        Write-Info "downloading $PgVectorAsset (pgvector for PostgreSQL 17)..."
        Get-File -Url "$base/$PgVectorAsset" -Out (Join-Path $tmp $PgVectorAsset)
        Get-File -Url "$base/SHA256SUMS.txt" -Out (Join-Path $tmp 'SHA256SUMS.txt')
        Test-Sha256 -File (Join-Path $tmp $asset) -Sums (Join-Path $tmp 'SHA256SUMS.txt')
        Test-Sha256 -File (Join-Path $tmp $PgVectorAsset) -Sums (Join-Path $tmp 'SHA256SUMS.txt')
        # Stop a live install before its binaries are replaced (file-in-use).
        if (-not (Stop-RunningInstalledBinaries)) {
            throw "sfoltire is still running from $InstallDir; close it (tray Quit) and re-run"
        }
        $null = Expand-ZipFast -ZipPath (Join-Path $tmp $asset) -DestDir $tmp -Label $asset
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        foreach ($name in @('sfoltire.exe', 'sfoltire-tray.exe', 'README.md')) {
            $source = Join-Path $tmp $name
            if (Test-Path $source) {
                Copy-Item -Path $source -Destination (Join-Path $InstallDir $name) -Force
            }
        }
        # Never clobber an edited .env.example on upgrade.
        $exampleSource = Join-Path $tmp '.env.example'
        $exampleDest = Join-Path $InstallDir '.env.example'
        if ((Test-Path $exampleSource) -and -not (Test-Path $exampleDest)) {
            Copy-Item -Path $exampleSource -Destination $exampleDest -Force
        }
        # pgvector lands in lib/ + share/extension/ under pgsql\ (built by our
        # own release workflow; a later Expand-Archive of PostgreSQL merges
        # around it because the EDB zip ships no vector.dll).
        New-Item -ItemType Directory -Path $PgRoot -Force | Out-Null
        $null = Expand-ZipFast -ZipPath (Join-Path $tmp $PgVectorAsset) -DestDir $PgRoot -Label $PgVectorAsset
    } finally {
        Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
    if (-not (Test-Path $GatewayExe)) {
        throw "$GatewayExe was not extracted from the release asset"
    }
    Write-Ok "installed $InstallDir"
    Add-UserPath -Dir $InstallDir
}

function Get-EmbedderModelFile {
    param(
        [string]$Repo,
        [string]$Quant,
        [string]$ModelsDir
    )
    New-Item -ItemType Directory -Path $ModelsDir -Force | Out-Null
    $info = $null
    try {
        $info = Invoke-RestMethod -Uri "https://huggingface.co/api/models/$Repo`?blobs=true" -UseBasicParsing
    } catch {
        Write-Warn "could not query the model repo $Repo`: $($_.Exception.Message)"
        return $null
    }
    $ggufSiblings = @($info.siblings | Where-Object { $_.rfilename -like '*.gguf' })
    if ($ggufSiblings.Count -eq 0) {
        Write-Warn "no .gguf file found in $Repo"
        return $null
    }
    $sibling = $ggufSiblings |
        Where-Object { $_.rfilename -match [regex]::Escape($Quant) } |
        Sort-Object { $_.rfilename.Length } |
        Select-Object -First 1
    if (-not $sibling -and $ggufSiblings.Count -eq 1) { $sibling = $ggufSiblings[0] }
    if (-not $sibling) {
        $names = @($ggufSiblings | ForEach-Object { $_.rfilename })
        Write-Warn "no $Quant build found in $Repo (files: $($names -join ', '))"
        return $null
    }
    $expectedSha = $null
    if ($sibling.PSObject.Properties['lfs'] -and $sibling.lfs -and $sibling.lfs.PSObject.Properties['sha256'] -and $sibling.lfs.sha256) {
        $expectedSha = [string]$sibling.lfs.sha256
    } elseif ($sibling.PSObject.Properties['sha256'] -and $sibling.sha256) {
        $expectedSha = [string]$sibling.sha256
    }
    if (-not $expectedSha -or $expectedSha.Trim() -notmatch '^[0-9a-fA-F]{64}$') {
        Write-Warn "no verifiable SHA-256 digest published for $($sibling.rfilename) in $Repo; aborting download"
        return $null
    }
    $expectedSha = $expectedSha.Trim().ToLowerInvariant()
    $pick = $sibling.rfilename
    $leaf = ($pick -split '/')[-1]
    $out = Join-Path $ModelsDir $leaf
    if ((Test-Path $out) -and ((Get-Sha256 -Path $out) -eq $expectedSha)) {
        Write-Ok "using cached embedder model (SHA-256 verified): $out"
        return $out
    }
    $part = "$out.part"
    Remove-Item -Path $part -Force -ErrorAction SilentlyContinue
    Write-Info "downloading embedder model $leaf (the first run can take several minutes)..."
    Get-File -Url "https://huggingface.co/$Repo/resolve/main/$pick" -Out $part
    Assert-Sha256Digest -File $part -Expected $expectedSha -Label $leaf
    Move-Item -Path $part -Destination $out -Force
    Write-Ok "downloaded embedder model: $out"
    return $out
}

function Write-EmbedderJson {
    param(
        [string]$Path,
        [string]$Command,
        [string]$ModelPath,
        [string]$Pooling
    )
    $config = [pscustomobject]@{
        command = $Command
        args = @('--model', $ModelPath, '--host', '127.0.0.1', '--port', '8082', '--embeddings', '--pooling', $Pooling)
        port = 8082
    }
    $json = $config | ConvertTo-Json -Depth 5
    [System.IO.File]::WriteAllText($Path, $json, (New-Object System.Text.UTF8Encoding($false)))
    Write-Ok "wrote $Path (tray-managed embedder)"
}

function Start-PgIfNeeded {
    if (Test-Port -Port $PgPort) {
        Write-Info "PostgreSQL is already listening on :$PgPort"
        return $true
    }
    $pgCtl = Join-Path (Join-Path $PgRoot 'bin') 'pg_ctl.exe'
    if (-not (Test-Path $pgCtl)) {
        Write-Warn "pg_ctl.exe not found: $pgCtl"
        return $false
    }
    New-Item -ItemType Directory -Path $PgLogDir -Force | Out-Null
    $log = Join-Path $PgLogDir 'postgres.log'
    $code = Invoke-NativeNoPipe -FilePath $pgCtl -Arguments @('start', '-D', $PgDataDir, '-l', $log, '-w', '-t', '20')
    if (($code -eq 0) -and (Test-Port -Port $PgPort)) {
        Write-Ok "portable PostgreSQL started on :$PgPort (log: $log)"
        return $true
    }
    Write-Warn "could not start PostgreSQL (pg_ctl exit $code); see $log"
    return $false
}

function Initialize-PgCluster {
    param(
        [string]$InitDbExe,
        [string]$DataDirPath,
        [string]$Password,
        [string]$User,
        [int]$Port = $PgPort
    )
    $pwFile = Join-Path $env:TEMP ("sfoltire-pg-" + [guid]::NewGuid().ToString('N') + '.pwfile')
    try {
        [System.IO.File]::WriteAllText($pwFile, $Password, (New-Object System.Text.UTF8Encoding($false)))
        $initArgs = (Get-InitDbArguments -DataDirPath $DataDirPath -PwFilePath $pwFile -User $User |
            ForEach-Object { Format-NativeArgument -Value "$_" }) -join ' '
        $initResult = Invoke-TrackedProcess -FilePath $InitDbExe -Arguments $initArgs -Label 'initializing PostgreSQL 17 cluster'
        $initExitCode = Resolve-NativeExitCode -ExitCode $initResult.ExitCode
        if ($initExitCode -ne 0) {
            if (Test-Path -LiteralPath $DataDirPath) {
                Remove-Item -Path $DataDirPath -Recurse -Force -ErrorAction SilentlyContinue
                Write-Warn "removed the half-created $DataDirPath; fix the cause above and re-run"
            }
            throw "initdb failed with exit code $initExitCode"
        }
    } finally {
        Remove-Item -Path $pwFile -Force -ErrorAction SilentlyContinue
    }
    Write-Ok "initialized PostgreSQL cluster in $DataDirPath (UTF8/C locale)"
    $confPath = Join-Path $DataDirPath 'postgresql.conf'
    Add-PgConfigLine -Path $confPath -Key 'port' -Line "port = $Port" | Out-Null
    Add-PgConfigLine -Path $confPath -Key 'listen_addresses' -Line "listen_addresses = '127.0.0.1'" | Out-Null
}

function Stop-PgForReset {
    $pgCtl = Join-Path (Join-Path $PgRoot 'bin') 'pg_ctl.exe'
    if (-not (Test-Path -LiteralPath $pgCtl -PathType Leaf)) { return }
    $code = Invoke-NativeNoPipe -FilePath $pgCtl -Arguments @('stop', '-D', $PgDataDir, '-m', 'fast', '-w', '-t', '20')
    if ($code -eq 0) {
        Write-Ok 'stopped portable PostgreSQL before moving pgdata aside'
    } else {
        Write-Warn "pg_ctl stop before reset exited with $code"
    }
}

function Ensure-PgDatabaseAndExtensions {
    param(
        [string]$Password,
        [string]$ExistingUrl
    )
    $pgBin = Join-Path $PgRoot 'bin'
    $psql = Join-Path $pgBin 'psql.exe'
    if (-not (Test-Path $psql)) {
        $reason = "psql.exe not found: $psql"
        Write-Warn $reason
        return [pscustomobject]@{ Ok = $false; AuthFailed = $false; ExitCode = 1; Reason = $reason }
    }
    $previousPgPassword = $env:PGPASSWORD
    $failures = @()
    $authFailed = $false
    $lastExitCode = 0
    try {
        if ($Password) {
            $env:PGPASSWORD = $Password
            $createdb = Join-Path $pgBin 'createdb.exe'
            if (Test-Path $createdb) {
                $code = Invoke-NativeQuiet {
                    & $createdb -h 127.0.0.1 -p $PgPort -U $PgUser $PgDatabase
                }
                $code = Resolve-NativeExitCode -ExitCode $code
                if ($code -eq 0) {
                    Write-Ok "database $PgDatabase created"
                } elseif ($code -eq 2) {
                    $authFailed = $true
                    $lastExitCode = $code
                    $msg = "database check failed: password authentication failed (createdb exit $code)"
                    Write-Warn $msg
                    $failures += $msg
                } else {
                    Write-Info "database $PgDatabase already exists (createdb exit $code)"
                }
            }
            if (-not $authFailed) {
                foreach ($database in @($PgDatabase, 'template1')) {
                    foreach ($statement in @(Get-PgExtensionStatements)) {
                        $code = Invoke-NativeQuiet {
                            & $psql -h 127.0.0.1 -p $PgPort -U $PgUser -d $database -v ON_ERROR_STOP=1 -c $statement
                        }
                        $code = Resolve-NativeExitCode -ExitCode $code
                        if ($code -ne 0) {
                            if ($code -eq 2) { $authFailed = $true }
                            $lastExitCode = $code
                            $msg = "extension step failed in $database`: $statement (exit $code)"
                            Write-Warn $msg
                            $failures += $msg
                        }
                    }
                }
            }
            if ($failures.Count -eq 0) {
                Write-Ok 'extensions vector + pg_trgm ensured in sfoltire and template1'
            }
        } elseif ($ExistingUrl) {
            foreach ($statement in @(Get-PgExtensionStatements)) {
                $code = Invoke-NativeQuiet {
                    & $psql $ExistingUrl -v ON_ERROR_STOP=1 -c $statement
                }
                $code = Resolve-NativeExitCode -ExitCode $code
                if ($code -ne 0) {
                    if ($code -eq 2) { $authFailed = $true }
                    $lastExitCode = $code
                    $msg = "extension step failed: $statement (exit $code)"
                    Write-Warn $msg
                    $failures += $msg
                }
                $code = Invoke-NativeQuiet {
                    & $psql $ExistingUrl template1 -v ON_ERROR_STOP=1 -c $statement
                }
                $code = Resolve-NativeExitCode -ExitCode $code
                if ($code -ne 0) {
                    if ($code -eq 2) { $authFailed = $true }
                    $lastExitCode = $code
                    $msg = "extension step failed in template1: $statement (exit $code)"
                    Write-Warn $msg
                    $failures += $msg
                }
            }
            if ($failures.Count -eq 0) {
                Write-Ok 'extensions vector + pg_trgm ensured (existing DATABASE_URL)'
            }
        } else {
            $reason = 'no database password available; skipping database/extension setup (set DATABASE_URL in .env, then re-run)'
            Write-Warn $reason
            return [pscustomobject]@{ Ok = $false; AuthFailed = $false; ExitCode = 1; Reason = $reason }
        }
    } finally {
        if ($null -eq $previousPgPassword) {
            Remove-Item Env:PGPASSWORD -ErrorAction SilentlyContinue
        } else {
            $env:PGPASSWORD = $previousPgPassword
        }
    }
    return [pscustomobject]@{
        Ok         = ($failures.Count -eq 0)
        AuthFailed = $authFailed
        ExitCode   = $lastExitCode
        Reason     = ($failures -join '; ')
    }
}

function Invoke-UninstallChoice {
    $local = $null
    if ($PSScriptRoot) {
        $candidate = Join-Path $PSScriptRoot 'uninstall.ps1'
        if (Test-Path $candidate) { $local = $candidate }
    }
    $tmpFile = $null
    try {
        if (-not $local) {
            $tmpFile = Join-Path $env:TEMP ("sfoltire-uninstall-" + [guid]::NewGuid().ToString('N') + '.ps1')
            Get-File -Url $UninstallUrl -Out $tmpFile
            $local = $tmpFile
        }
        $process = Start-Process -FilePath 'powershell.exe' -ArgumentList "-NoProfile -ExecutionPolicy Bypass -File `"$local`"" -Wait -PassThru
        if ($process.ExitCode -ne 0) {
            Write-Warn "uninstall.ps1 exited with $($process.ExitCode)"
        }
    } catch {
        Write-Warn "could not run the uninstaller: $($_.Exception.Message)"
        Write-Info "run it manually: irm $UninstallUrl | iex"
    } finally {
        if ($tmpFile) { Remove-Item -Path $tmpFile -Force -ErrorAction SilentlyContinue }
    }
}

function Invoke-MigrateStep {
    param(
        [string]$GatewayExePath,
        [string]$WorkingDirectory,
        [string]$Label = 'sfoltire migrate'
    )
    if (-not (Test-Path -LiteralPath $GatewayExePath -PathType Leaf)) {
        return [pscustomobject]@{
            Ok = $false
            ExitCode = -1
            Reason = "sfoltire.exe not found at $GatewayExePath"
        }
    }
    try {
        $result = Invoke-TrackedProcess -FilePath $GatewayExePath -Arguments 'migrate' -WorkingDirectory $WorkingDirectory -Label $Label
        $exitCode = Resolve-NativeExitCode -ExitCode $result.ExitCode
        return [pscustomobject]@{
            Ok = ($exitCode -eq 0)
            ExitCode = $exitCode
            Reason = if ($exitCode -eq 0) { '' } else { Format-MigrateExitWarning -ExitCode $exitCode }
        }
    } catch {
        return [pscustomobject]@{
            Ok = $false
            ExitCode = -1
            Reason = "could not run sfoltire migrate: $($_.Exception.Message)"
        }
    }
}

function Install-NativeStack {
    param([switch]$AutoFlow)
    $flowStarted = Get-Date
    Write-Step 'Full native install (portable PostgreSQL 17, no Docker, no admin)'
    if (-not [Environment]::Is64BitOperatingSystem) {
        Write-Fail 'the portable stack needs 64-bit Windows'
        return
    }
    $freeMb = Get-FreeDiskMb -TargetPath $InstallDir
    $diskStatus = Test-DiskSpaceStatus -FreeMb $freeMb -RequiredMb 2048
    if ($diskStatus -eq 'low') {
        Write-Warn ("less than 2.0 GB free disk space detected ({0} free)" -f (Format-GbFromMb -Mb $freeMb))
        if (Test-InteractiveHost) {
            $diskAns = Read-Confirm -Prompt 'free disk space is below 2.0 GB; continue anyway?' -Default 'n'
            if ($diskAns -notmatch '^(y|yes)$') { return }
        } else {
            Write-Fail 'insufficient disk space (< 2.0 GB free); free disk space and re-run'
            return
        }
    }
    if (-not (Ensure-VcRuntime)) { return }
    if (Test-IsAdmin) {
        Write-Warn 'this session is elevated: PostgreSQL initdb/pg_ctl refuse Administrator tokens'
        Write-Host '  1) continue through a de-elevated token (runas /trustlevel, no credentials)'
        Write-Host '  2) abort and re-run from a normal (non-Administrator) PowerShell'
        Write-Host '  b) back'
        $defaultAdminChoice = if ($AutoFlow) { '1' } else { '2' }
        $choice = Read-Choice -Prompt 'choose [1-2, b]' -Default $defaultAdminChoice
        if ($choice -match '^(b|back)$') { return }
        $decision = Resolve-AdminDecision -IsAdmin $true -Choice $choice
        if ($decision -eq 'de-elevate') {
            Invoke-DeElevatedNative -AutoFlow:$AutoFlow | Out-Null
            return
        }
        Write-Info 'aborted: open a normal PowerShell (not Administrator) and run the installer again'
        return
    }

    if ((Test-Port -Port $PgPort) -and (-not (Test-PgDataInitialized -PgDataPath $PgDataDir)) -and (Test-InteractiveHost)) {
        $pgAns = Read-Confirm -Prompt "port 127.0.0.1:$PgPort is already in use by another PostgreSQL server; continue anyway?" -Default 'n'
        if ($pgAns -notmatch '^(y|yes)$') { return }
    }

    # Step 1/4 - release binaries + pgvector asset (SHA-256 verified first).
    Write-StepNumber -Current 1 -Total 4 -Text 'sfoltire binaries + precompiled pgvector'
    Install-ReleaseBinaries

    # Step 2/4 - portable PostgreSQL 17 (pinned EDB zip, SHA-256 verified).
    Write-StepNumber -Current 2 -Total 4 -Text 'Portable PostgreSQL 17 cluster & extensions'
    $pgInstallAction = Get-PgRootInstallAction -PgRootPath $PgRoot -ExpectedVersion $PgMinor
    if ($pgInstallAction -eq 'skip') {
        Write-Ok "portable PostgreSQL $PgMinor already installed in $PgRoot (skipping download/extract)"
    } else {
        $cacheDir = Join-Path $DataDir 'cache'
        New-Item -ItemType Directory -Path $cacheDir -Force | Out-Null
        $cacheFile = Join-Path $cacheDir $PgZipName
        $needPgDownload = $true
        if (Test-Path -LiteralPath $cacheFile -PathType Leaf) {
            Write-Info "verifying SHA-256 of cached $PgZipName (~386 MB archive)..."
            if ((Get-Sha256 -Path $cacheFile) -eq $PgZipSha256) {
                Write-Ok "SHA-256 verified: $PgZipName (cached)"
                $needPgDownload = $false
            } else {
                Write-Warn "cached $PgZipName failed SHA-256 expectation; re-downloading"
                Remove-Item -LiteralPath $cacheFile -Force -ErrorAction SilentlyContinue
            }
        }
        if ($needPgDownload) {
            $partFile = "$cacheFile.part"
            Remove-Item -LiteralPath $partFile -Force -ErrorAction SilentlyContinue
            Write-Info "downloading $PgZipName (~386 MB, the portable PostgreSQL 17 binaries)..."
            Get-File -Url $PgZipUrl -Out $partFile
            Write-Info "verifying SHA-256 of downloaded $PgZipName (386 MB archive)..."
            Assert-Sha256Digest -File $partFile -Expected $PgZipSha256 -Label $PgZipName
            Move-Item -LiteralPath $partFile -Destination $cacheFile -Force
        }
        $null = Expand-ZipFast -ZipPath $cacheFile -DestDir $InstallDir -Label "PostgreSQL $PgMinor"
    }
    $pgBin = Join-Path $PgRoot 'bin'
    $initdb = Join-Path $pgBin 'initdb.exe'
    if (-not (Test-Path $initdb)) {
        throw "initdb.exe not found after extracting $PgZipName (expected $initdb)"
    }
    Assert-PgVectorLayout -PgRootPath $PgRoot | Out-Null
    Write-Ok "pgvector layout OK under $PgRoot"

    $envPath = Join-Path $InstallDir '.env'
    $pgDataInitialized = Test-PgDataInitialized -PgDataPath $PgDataDir
    $envExistedBefore = [System.IO.File]::Exists($envPath)
    $preservedEnv = Join-Path $DataDir '.env'
    if ((-not $envExistedBefore) -and $pgDataInitialized -and [System.IO.File]::Exists($preservedEnv)) {
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        Copy-Item -LiteralPath $preservedEnv -Destination $envPath -Force
        $envExistedBefore = $true
        Write-Ok "reused preserved .env from $preservedEnv (matches kept pgdata)"
    }
    if (-not $envExistedBefore) {
        $examplePath = Join-Path $InstallDir '.env.example'
        if (Test-Path $examplePath) {
            Copy-Item -Path $examplePath -Destination $envPath -Force
            Write-Info "created $envPath from .env.example"
        } else {
            New-Item -ItemType File -Path $envPath -Force | Out-Null
        }
    }
    $pgPassword = $null
    $freshCluster = -not $pgDataInitialized
    if ($freshCluster) {
        $pgPassword = New-PgPassword
        Initialize-PgCluster -InitDbExe $initdb -DataDirPath $PgDataDir -Password $pgPassword -User $PgUser
    } else {
        Write-Info "existing PostgreSQL data found in $PgDataDir; preserving it untouched"
    }
    Start-PgIfNeeded | Out-Null

    $existingUrl = $null
    if (Test-Path $envPath) { $existingUrl = Get-EnvValue -Path $envPath -Key 'DATABASE_URL' }
    $setupFailures = @()
    if ($freshCluster) {
        $pgSetup = Ensure-PgDatabaseAndExtensions -Password $pgPassword
    } else {
        $pgSetup = Ensure-PgDatabaseAndExtensions -ExistingUrl $existingUrl
    }
    if (-not $pgSetup.Ok) {
        if ($pgSetup.AuthFailed) {
            Write-Fail "PostgreSQL rejected the password from DATABASE_URL (psql exit $($pgSetup.ExitCode)): existing pgdata and .env do not match"
            if (Test-InteractiveHost) {
                Write-Host '  1) Move old pgdata aside (pgdata.bak-<ts>) and initialize a fresh matching cluster'
                Write-Host '  2) Keep existing pgdata and abort so I can fix DATABASE_URL'
                Write-Host '  b) Back'
                $authChoice = Read-Choice -Prompt 'choose [1-2, b]' -Default '2'
            } else {
                $authChoice = '2'
            }
            if ($authChoice -match '^(b|back)$') { return }
            if ($authChoice -eq '1') {
                Stop-PgForReset
                if (Test-Path -LiteralPath $PgDataDir) {
                    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
                    $pgBackup = "$PgDataDir.bak-$stamp"
                    Move-Item -LiteralPath $PgDataDir -Destination $pgBackup -Force
                    Write-Warn "moved old pgdata aside to $pgBackup"
                }
                $freshCluster = $true
                $pgPassword = New-PgPassword
                Initialize-PgCluster -InitDbExe $initdb -DataDirPath $PgDataDir -Password $pgPassword -User $PgUser
                Start-PgIfNeeded | Out-Null
                $pgSetup = Ensure-PgDatabaseAndExtensions -Password $pgPassword
                if (-not $pgSetup.Ok) {
                    $setupFailures += "PostgreSQL extensions were not ensured (exit $($pgSetup.ExitCode)): $($pgSetup.Reason)"
                }
            } else {
                $reason = 'PostgreSQL password authentication failed against existing pgdata; fix DATABASE_URL in .env and re-run'
                Write-Warn $reason
                Write-Host ''
                $box = Format-SetupIncompleteBox -Reason $reason -LogDir $PgLogDir
                if (Test-Path Env:NO_COLOR) { Write-Host $box } else { Write-Host $box -ForegroundColor Yellow }
                return
            }
        } else {
            $setupFailures += "PostgreSQL extensions were not ensured (exit $($pgSetup.ExitCode)): $($pgSetup.Reason)"
        }
    }

    # Step 3/4 - optional local embedder (tray-managed llama-server).
    Write-StepNumber -Current 3 -Total 4 -Text 'Local embedder (optional)'
    $embedAnswer = 'n'
    if (Test-Port -Port 8082) {
        Write-Ok 'embedder already listening on :8082'
    } elseif ($AutoFlow -and (-not (Test-InteractiveHost))) {
        Write-Info 'non-interactive auto install: skipping interactive embedder picker (configure later via install.ps1 -Manual -> [4])'
    } elseif ($AutoFlow) {
        $llamaReady = Get-LlamaServer
        if ($llamaReady -and (-not (Test-Path (Join-Path $InstallDir 'embedder.json')))) {
            $auto = Get-AutoEmbedderPreset
            Write-Info "auto-selecting recommended embedder microsoft/harrier-oss-v1-0.6b ($($auto.Quant) ~373 MB, 1024d)"
            Write-EmbedderLauncher -Directory $InstallDir -LlamaExe $llamaReady -Repo $auto.Repo -Quant $auto.Quant -Pooling $auto.Pooling -Label $auto.Label | Out-Null
            $modelPath = Get-EmbedderModelFile -Repo $auto.Repo -Quant $auto.Quant -ModelsDir (Join-Path $DataDir 'models')
            if ($modelPath) {
                Write-EmbedderJson -Path (Join-Path $InstallDir 'embedder.json') -Command $llamaReady -ModelPath $modelPath -Pooling $auto.Pooling
            }
            Set-EmbedderEnv -Path $envPath -Url 'http://127.0.0.1:8082'
        } elseif (-not (Test-Path (Join-Path $InstallDir 'embedder.json'))) {
            $embedAnswer = Read-Confirm 'set up a local embedder (Harrier-0.6B on :8082 via llama-server) now?' -Default 'y'
        } else {
            Write-Ok 'keeping existing tray-managed embedder.json'
        }
    } else {
        $embedAnswer = Read-Confirm 'set up a local embedder (llama-server on :8082) now?' -Default 'y'
    }
    if ($embedAnswer -match '^(b|back)$') {
        Write-Info 'skipping the embedder step'
    } elseif ($embedAnswer -match '^(y|yes)$') {
        $llama = Get-LlamaServer
        if (-not $llama) {
            if ($AutoFlow -and (-not (Test-Command 'winget'))) {
                $null = Install-LlamaCppZip
            } else {
                $installed = Install-LlamaCpp
                if (-not $installed -and $AutoFlow) { $null = Install-LlamaCppZip }
            }
            $llama = Get-LlamaServer
        }
        if ($llama) {
            $model = if ($AutoFlow) {
                Get-AutoEmbedderPreset
            } else {
                Select-EmbeddingModel
            }
            if ($null -ne $model) {
                Write-EmbedderLauncher -Directory $InstallDir -LlamaExe $llama -Repo $model.Repo -Quant $model.Quant -Pooling $model.Pooling -Label $model.Label | Out-Null
                $modelPath = Get-EmbedderModelFile -Repo $model.Repo -Quant $model.Quant -ModelsDir (Join-Path $DataDir 'models')
                if ($modelPath) {
                    Write-EmbedderJson -Path (Join-Path $InstallDir 'embedder.json') -Command $llama -ModelPath $modelPath -Pooling $model.Pooling
                } else {
                    Write-Warn 'tray-managed embedder.json not written (model file unresolved); start-embedder.cmd still works'
                }
                Set-EmbedderEnv -Path $envPath -Url 'http://127.0.0.1:8082'
            }
        } else {
            Write-Warn 'llama-server not available; skipping the embedder (set SFOLTIRE_EMBED_URL later)'
        }
    } elseif (-not $AutoFlow -and (-not (Test-Port -Port 8082))) {
        $staleJson = Join-Path $InstallDir 'embedder.json'
        if (Test-Path $staleJson) {
            Remove-Item -Path $staleJson -Force -ErrorAction SilentlyContinue
            Write-Info 'removed stale embedder.json (tray will not auto-start an embedder)'
        }
    }

    # Step 4/4 - .env + migrate + shortcuts + tray + health + harnesses.
    Write-StepNumber -Current 4 -Total 4 -Text 'Configuration, migrate, shortcuts & launch'
    if (-not (Test-Path $envPath)) {
        New-Item -ItemType File -Path $envPath -Force | Out-Null
    }
    if ($freshCluster) {
        $dbUrl = Get-DatabaseUrl -User $PgUser -Password $pgPassword -Port $PgPort -Database $PgDatabase
        Set-EnvValue -Path $envPath -Key 'DATABASE_URL' -Value $dbUrl | Out-Null
        Set-EnvValue -Path $envPath -Key 'SFOLTIRE_PG_PASSWORD' -Value $pgPassword | Out-Null
        Write-Ok "wrote DATABASE_URL for the new cluster (password generated and kept only in .env)"
    } elseif ($existingUrl) {
        Write-Info 'keeping the existing DATABASE_URL (password preserved)'
    } else {
        Write-Warn "no DATABASE_URL found in $envPath`: set it before migrate can reach PostgreSQL"
    }
    $llmPorts = @(Get-LlmPort)
    $localLlmPort = if ($llmPorts.Count -gt 0) { $llmPorts[0] } else { 8080 }
    if (($llmPorts.Count -gt 1) -and (Test-InteractiveHost)) {
        $pickedPort = Read-Choice -Prompt ("multiple local LLM ports detected (" + ($llmPorts -join ', ') + ") - pick primary port [$localLlmPort]") -Default "$localLlmPort"
        $parsedPort = 0
        if ([int]::TryParse($pickedPort, [ref]$parsedPort) -and $parsedPort -gt 0) {
            $localLlmPort = $parsedPort
        }
    }
    $upstreamNow = Get-EnvValue -Path $envPath -Key 'SFOLTIRE_UPSTREAM'
    if ($envExistedBefore -and $upstreamNow -and ($upstreamNow -notmatch 'host\.docker\.internal') -and $AutoFlow -and (Test-InteractiveHost)) {
        $upPick = Read-Choice -Prompt "existing .env found: keep SFOLTIRE_UPSTREAM [$upstreamNow] (Enter = keep, or paste new URL)" -Default $upstreamNow
        if ($upPick -and ($upPick -ne $upstreamNow) -and ($upPick -notmatch '^(b|back)$')) {
            Set-EnvValue -Path $envPath -Key 'SFOLTIRE_UPSTREAM' -Value $upPick | Out-Null
            $upstreamNow = $upPick
            Write-Ok "SFOLTIRE_UPSTREAM=$upPick"
        }
    } elseif ((-not $upstreamNow) -or ($upstreamNow -match 'host\.docker\.internal')) {
        # Native install: the gateway and the LLM share this machine, so a
        # Docker-only hostname would never resolve. Keep any explicit LAN URL.
        $upstreamNow = "http://127.0.0.1:$localLlmPort/v1"
        Set-EnvValue -Path $envPath -Key 'SFOLTIRE_UPSTREAM' -Value $upstreamNow | Out-Null
        Write-Ok "SFOLTIRE_UPSTREAM=$upstreamNow"
    }
    # 0 = auto-detect: the gateway probes the upstream context window at boot
    # instead of trusting a hardcoded ceiling. Only written when absent, so an
    # explicit SFOLTIRE_UPSTREAM_MAX_CTX=<window> in .env is preserved.
    if (Set-EnvDefault -Path $envPath -Key 'SFOLTIRE_UPSTREAM_MAX_CTX' -Value '0') {
        Write-Ok 'SFOLTIRE_UPSTREAM_MAX_CTX=0 (auto-detect)'
    }
    if (Test-Path $GatewayExe) {
        Write-Info "running sfoltire migrate (the first run creates the schema; this can take a while)..."
        $migrateResult = Invoke-MigrateStep -GatewayExePath $GatewayExe -WorkingDirectory $InstallDir -Label 'sfoltire migrate'
        $migrateExitCode = Resolve-NativeExitCode -ExitCode $migrateResult.ExitCode
        if ($migrateResult.Ok -and ($migrateExitCode -eq 0)) {
            Write-Ok 'sfoltire migrate finished'
        } else {
            Write-Warn (Format-MigrateExitWarning -ExitCode $migrateExitCode)
            $setupFailures += "sfoltire migrate failed (exit $migrateExitCode)"
        }
    } else {
        Write-Warn "sfoltire.exe not found at $GatewayExe; skipping migrate"
        $setupFailures += "sfoltire.exe not found at $GatewayExe; migrate was not run"
    }
    Install-Shortcuts
    Start-Tray | Out-Null
    Write-Info 'waiting for the Web UI health check (up to 8s)...'
    $dbOk = $false
    $deadline = (Get-Date).AddSeconds(8)
    while ((Get-Date) -lt $deadline) {
        try {
            $health = Invoke-RestMethod -Uri "$WebUi/health" -TimeoutSec 2 -UseBasicParsing
            if ($health.db.ok -eq $true) { $dbOk = $true; break }
        } catch {
            # Still starting; keep polling until the deadline.
        }
        Start-Sleep -Milliseconds 500
    }
    if ($dbOk) {
        Write-Ok 'Web UI healthy (db.ok)'
    } else {
        Write-Warn 'health check did not confirm db.ok within 8s; the tray may still be starting'
        $setupFailures += 'health check did not confirm db.ok within 8s'
    }
    $setupStatus = Resolve-SetupStatus -Failures $setupFailures -DbOk $dbOk
    if ($setupStatus -ne 'ready') {
        $reasons = @($setupFailures | Where-Object { $_ })
        if ($reasons.Count -eq 0) { $reasons += 'setup did not finish' }
        Write-Host ''
        $box = Format-SetupIncompleteBox -Reason ($reasons -join '; ') -LogDir $PgLogDir
        if (Test-Path Env:NO_COLOR) { Write-Host $box } else { Write-Host $box -ForegroundColor Yellow }
        Write-Host ''
        return
    }
    $harnesses = @(Get-Harness)
    if ($harnesses.Count -eq 0) {
        Write-Info 'no coding harness detected; run "sfoltire integrate" after installing your client'
    } else {
        $answer = Read-Confirm ("connect detected coding harnesses (" + ($harnesses -join ', ') + ") now?")
        if ($answer -match '^(y|yes)$') { Invoke-Integrate }
    }
    if ($dbOk) {
        Open-WebUi
    }
    $pgPassword = $null
    $elapsedSec = [int]((Get-Date) - $flowStarted).TotalSeconds
    $redirected = $false
    try { $redirected = [Console]::IsOutputRedirected } catch { $redirected = $false }
    $unicode = Test-UnicodeBannerSupported -OutputRedirected $redirected
    $finalUpstream = Get-EnvValue -Path $envPath -Key 'SFOLTIRE_UPSTREAM'
    if (-not $finalUpstream) { $finalUpstream = "http://127.0.0.1:$localLlmPort/v1" }
    Write-Host ''
    Write-Host (Format-ReadyBox -Mode 'Full Native' -WebUiUrl $WebUi -UpstreamUrl $finalUpstream -ElapsedSeconds $elapsedSec -Unicode $unicode)
    Write-Host ''
    Write-Host (Format-NativeSummary -InstallDirPath $InstallDir -PgDataPath $PgDataDir -Port $PgPort -WebUiUrl $WebUi)
}

# --- update ----------------------------------------------------------------
function Update-Sfoltire {
    Write-Step 'Update sfoltire'
    $updated = $false
    $dockerComposePath = Join-Path $DataDir 'docker-compose.yml'
    $hasNative = Test-Path $GatewayExe
    $hasDocker = Test-Path $dockerComposePath

    if ($hasNative -or (-not $hasDocker)) {
        $tag = Get-LatestTag
        if (-not $tag) { throw 'GitHub returned no release tag' }
        Write-Ok "latest release: $tag"
        $tmp = Join-Path $env:TEMP ("sfoltire-update-" + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $tmp -Force | Out-Null
        $includePgVector = Test-Path $PgRoot
        try {
            $base = "https://github.com/$Repo/releases/download/$tag"
            $asset = 'sfoltire-windows-x86_64.zip'
            Write-Info "downloading $asset and SHA256SUMS.txt..."
            Get-File -Url "$base/$asset" -Out (Join-Path $tmp $asset)
            Get-File -Url "$base/SHA256SUMS.txt" -Out (Join-Path $tmp 'SHA256SUMS.txt')
            if ($includePgVector) {
                Write-Info "downloading $PgVectorAsset..."
                Get-File -Url "$base/$PgVectorAsset" -Out (Join-Path $tmp $PgVectorAsset)
            }
            # Verify SHA-256 BEFORE stopping any running binaries.
            Test-Sha256 -File (Join-Path $tmp $asset) -Sums (Join-Path $tmp 'SHA256SUMS.txt')
            if ($includePgVector) {
                Test-Sha256 -File (Join-Path $tmp $PgVectorAsset) -Sums (Join-Path $tmp 'SHA256SUMS.txt')
            }
            $trayWasRunning = @(Get-Process -Name 'sfoltire-tray' -ErrorAction SilentlyContinue).Count -gt 0
            if (-not (Stop-RunningInstalledBinaries)) {
                throw "sfoltire is still running from $InstallDir; close it (tray Quit) and re-run"
            }
            $null = Expand-ZipFast -ZipPath (Join-Path $tmp $asset) -DestDir $tmp -Label $asset
            New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
            foreach ($name in @('sfoltire.exe', 'sfoltire-tray.exe', 'README.md')) {
                $source = Join-Path $tmp $name
                if (Test-Path $source) {
                    Copy-Item -Path $source -Destination (Join-Path $InstallDir $name) -Force
                }
            }
            if ($includePgVector) {
                $null = Expand-ZipFast -ZipPath (Join-Path $tmp $PgVectorAsset) -DestDir $PgRoot -Label $PgVectorAsset
                Write-Ok "updated pgvector in $PgRoot"
            }
        } finally {
            Remove-Item -Path $tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
        Write-Ok "updated binaries in $InstallDir to $tag (.env and pgdata preserved)"
        if (Test-Path $PgDataDir) {
            Start-PgIfNeeded | Out-Null
        }
        $envPath = Join-Path $InstallDir '.env'
        if ((Test-Path $envPath) -and (Test-Path $GatewayExe)) {
            Write-Info 'running sfoltire migrate'
            $migrateResult = Invoke-MigrateStep -GatewayExePath $GatewayExe -WorkingDirectory $InstallDir -Label 'sfoltire migrate'
            $migrateExitCode = Resolve-NativeExitCode -ExitCode $migrateResult.ExitCode
            if ($migrateResult.Ok -and ($migrateExitCode -eq 0)) {
                Write-Ok 'sfoltire migrate finished'
            } else {
                Write-Warn (Format-MigrateExitWarning -ExitCode $migrateExitCode)
            }
        }
        Install-Shortcuts
        if ($trayWasRunning) {
            Start-Tray | Out-Null
        }
        $updated = $true
    }

    if ($hasDocker) {
        if (Test-DockerDaemon) {
            Write-Info "updating Docker Compose stack in $DataDir (preserving .env)"
            Get-FileWithBackup -Url "$RawBase/docker-compose.yml" -Out $dockerComposePath
            New-Item -ItemType Directory -Path (Join-Path $DataDir 'docker') -Force | Out-Null
            Get-FileWithBackup -Url "$RawBase/docker/init.sql" -Out (Join-Path $DataDir 'docker\init.sql')
            Push-Location $DataDir
            try {
                & docker compose pull
                if ($LASTEXITCODE -ne 0) { throw "docker compose pull failed (exit $LASTEXITCODE)" }
                & docker compose up -d
                if ($LASTEXITCODE -ne 0) { throw "docker compose up -d failed (exit $LASTEXITCODE)" }
            } finally {
                Pop-Location
            }
            Write-Ok 'Docker stack updated (.env preserved)'
            $updated = $true
        } else {
            Write-Warn "Docker Compose stack found in $DataDir, but Docker daemon is not running"
        }
    }

    if (-not $updated) {
        Write-Warn 'nothing to update'
    }
}

# --- menu ------------------------------------------------------------------
function Show-Menu {
    while ($true) {
        Write-Host ''
        Write-Host '  1) Full Native Install (NO Docker, NO Admin: sfoltire + portable PostgreSQL 17 + pgvector + tray + optional embedder)'
        Write-Host '  2) Full Docker Stack (Docker Desktop / WSL2 engine)'
        Write-Host '  3) Native Binary + Tray Only (requires existing local or LAN PostgreSQL 17 + pgvector)'
        Write-Host '  4) Local Embedder (llama.cpp + embedding model picker)'
        Write-Host '  5) Connect / integrate coding harnesses only (MCP + Agent Skill)'
        Write-Host '  6) Install Optional Tools (LLM runtime - pick one, FFmpeg, Docker Desktop)'
        if ($NeedsWsl2Helper) {
            $helperName = if ($IsLtsc) { 'Windows 10/11 LTSC helper' } else { 'WSL2 + Docker Engine helper' }
            Write-Host "  7) $helperName`: enable WSL2 + Ubuntu + Docker Engine (needs admin)"
        }
        Write-Host '  p) Update sfoltire (upgrade binaries / Docker stack, keep .env & pgdata)'
        Write-Host '  u) Uninstall sfoltire'
        Write-Host '  0) Exit'
        $max = if ($NeedsWsl2Helper) { 7 } else { 6 }
        $choice = Read-Choice -Prompt "choose [0-$max, p, u]" -Default '0'
        if ($choice -match '^(b|back)$') {
            Write-Info 'already at the main menu'
            continue
        }
        $script:LastAnswerBack = $false
        switch ($choice) {
            '1' { try { Install-NativeStack } catch { Write-Fail $_.Exception.Message } }
            '2' { try { Install-DockerStack } catch { Write-Fail $_.Exception.Message } }
            '3' { try { Install-Binary } catch { Write-Fail $_.Exception.Message } }
            '4' { try { Install-Embedder } catch { Write-Fail $_.Exception.Message } }
            '5' { try { Invoke-Integrate } catch { Write-Fail $_.Exception.Message } }
            '6' { try { Install-MissingTools } catch { Write-Fail $_.Exception.Message } }
            '7' {
                if ($NeedsWsl2Helper) {
                    try { Enable-Wsl2Stack } catch { Write-Fail $_.Exception.Message }
                } else {
                    Write-Warn "choose 0-$max, p or u"
                }
            }
            'p' { try { Update-Sfoltire } catch { Write-Fail $_.Exception.Message } }
            'u' { try { Invoke-UninstallChoice } catch { Write-Fail $_.Exception.Message } }
            '0' { return }
            default { Write-Warn "choose 0-$max, p or u" }
        }
        # An explicit `b` exit returns to the menu immediately: the pause is
        # only for options that actually ran and produced output to read.
        if ($script:LastAnswerBack) { continue }
        if ((Wait-Menu) -eq 'quit') { return }
        if (-not (Test-InteractiveHost)) { return }
    }
}

if ($NoMain -or $env:SFOLTIRE_NO_MAIN -eq '1') {
    return
}
$installMode = Resolve-InstallMode -AutoFlag $Auto -ManualFlag $Manual -UpdateFlag $Update -NativeFlag $Native -DockerFlag $Docker
if ($installMode -eq 'update') {
    Initialize-ConsoleEncoding
    Update-Sfoltire
    return
}
if ($installMode -eq 'native') {
    Initialize-ConsoleEncoding
    Install-NativeStack
    return
}
if ($installMode -eq 'docker') {
    Initialize-ConsoleEncoding
    Install-DockerStack
    return
}
Show-Header
if ($installMode -eq 'auto') {
    Install-NativeStack -AutoFlow
    return
}
if (-not (Test-InteractiveHost)) {
    Write-Info 'non-interactive input: pass -Auto, -Native, -Docker, or -Update, or run in a console for the menu.'
    return
}
if ($installMode -eq 'prompt') {
    Write-Host ''
    if (Test-Path Env:NO_COLOR) {
        Write-Host '  Choose how to install sfoltire:'
        Write-Host '    [1] Full Native Install (portable PostgreSQL 17 + pgvector + tray, no Docker, no Admin)  [recommended]'
        Write-Host '    [2] Full Docker Stack   (Docker Desktop / WSL2 engine + bundled Harrier-0.6B embedder)'
    } else {
        Write-Host '  Choose how to install sfoltire:' -ForegroundColor White
        Write-Host '    [1] Full Native Install (portable PostgreSQL 17 + pgvector + tray, no Docker, no Admin)  [recommended]' -ForegroundColor Cyan
        Write-Host '    [2] Full Docker Stack   (Docker Desktop / WSL2 engine + bundled Harrier-0.6B embedder)' -ForegroundColor Gray
    }
    Write-Host ''
    $quick = Read-Choice -Prompt '  Press [Enter] for [1] Native (recommended), [2] Docker, [m] menu, [u] uninstall, [q] quit' -Default 'auto'
    if ($quick -match '^(q|quit|0)$') { return }
    if ($quick -match '^(u|uninstall)$') {
        try { Invoke-UninstallChoice } catch { Write-Fail $_.Exception.Message }
        return
    }
    $openMenuAfterRecovery = $false
    if ($quick -match '^(auto|a|y|yes|1|n|native)$') {
        try {
            Install-NativeStack -AutoFlow
            return
        } catch {
            Write-Fail $_.Exception.Message
            Write-Host ''
            Write-Host '  Next step: [s] Switch to Docker Stack, [m] Open full menu, [q] Quit'
            $recov = Read-Choice -Prompt '  Choose [s/m/q] (Enter = m)' -Default 'm'
            if ($recov -match '^(s|switch)$') {
                try { Install-DockerStack } catch { Write-Fail $_.Exception.Message }
                return
            }
            if ($recov -match '^(q|quit|0)$') { return }
            $openMenuAfterRecovery = $true
        }
    } elseif ($quick -match '^(2|d|docker)$') {
        try {
            Install-DockerStack
            return
        } catch {
            Write-Fail $_.Exception.Message
            Write-Host ''
            Write-Host '  Next step: [s] Switch to Full Native Install (no Docker), [m] Open full menu, [q] Quit'
            $recov = Read-Choice -Prompt '  Choose [s/m/q] (Enter = m)' -Default 'm'
            if ($recov -match '^(s|switch)$') {
                try { Install-NativeStack -AutoFlow } catch { Write-Fail $_.Exception.Message }
                return
            }
            if ($recov -match '^(q|quit|0)$') { return }
            $openMenuAfterRecovery = $true
        }
    }
    if (-not $openMenuAfterRecovery -and $quick -notmatch '^(m|menu|manual)$') {
        # Allow direct numeric shortcut (`3`..`7`, `p`) straight from the prompt too.
        switch ($quick) {
            '3' { try { Install-Binary } catch { Write-Fail $_.Exception.Message }; return }
            '4' { try { Install-Embedder } catch { Write-Fail $_.Exception.Message }; return }
            '5' { try { Invoke-Integrate } catch { Write-Fail $_.Exception.Message }; return }
            '6' { try { Install-MissingTools } catch { Write-Fail $_.Exception.Message }; return }
            '7' { if ($NeedsWsl2Helper) { try { Enable-Wsl2Stack } catch { Write-Fail $_.Exception.Message }; return } }
            'p' { try { Update-Sfoltire } catch { Write-Fail $_.Exception.Message }; return }
        }
    }
}
Show-Menu
