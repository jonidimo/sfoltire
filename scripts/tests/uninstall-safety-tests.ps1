#Requires -Version 5.1
# Safety unit tests for scripts/uninstall.ps1 (no Pester dependency).
# Dot-sources the uninstaller with SFOLTIRE_NO_MAIN=1 and exercises the pure
# path helpers against a throw-away LOCALAPPDATA. Exit 1 on any failure.
$ErrorActionPreference = 'Continue'
$script:Failures = 0

function Check {
    param([string]$Name, [bool]$Condition)
    if ($Condition) {
        Write-Host "[ok] $Name"
    } else {
        Write-Host "[fail] $Name"
        $script:Failures++
    }
}

$tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("sfoltire-uninstall-tests-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmpRoot -Force | Out-Null
$env:LOCALAPPDATA = $tmpRoot
$env:USERPROFILE = $tmpRoot
$env:SystemRoot = Join-Path $tmpRoot 'Windows'
$env:SFOLTIRE_NO_MAIN = '1'

try {
    $uninstallPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'uninstall.ps1'
    . $uninstallPath
    if (-not (Get-Command Resolve-UninstallPaths -ErrorAction SilentlyContinue)) {
        Write-Host '[fail] dot-source defines Resolve-UninstallPaths'
        exit 1
    }

    $paths = Resolve-UninstallPaths
    Check 'install dir lives under LOCALAPPDATA Programs' ($paths.InstallDir -like "$tmpRoot*Programs*sfoltire")
    Check 'data dir lives under LOCALAPPDATA sfoltire' ($paths.DataDir -like "$tmpRoot*sfoltire")
    Check 'pgdata path resolved' ($paths.PgDataDir -like '*pgdata')
    Check 'pg_ctl path resolved' ($paths.PgCtl -like '*pgsql*pg_ctl.exe')

    $without = Get-UserPathWithout -PathValue 'C:\Tools;C:\Windows\;C:\Tools;;D:\Apps' -Entries @('C:\Tools')
    Check 'PATH removal keeps order and drops duplicates/blanks' ($without -eq 'C:\Windows;D:\Apps')

    $withoutNone = Get-UserPathWithout -PathValue 'C:\Tools;C:\Windows' -Entries @('C:\Missing')
    Check 'PATH without our entry is unchanged' ($withoutNone -eq 'C:\Tools;C:\Windows')

    Check 'safe delete: install dir allowed' (Test-SafeDeletePath -Path $paths.InstallDir)
    Check 'safe delete: data dir allowed' (Test-SafeDeletePath -Path $paths.DataDir)
    Check 'safe delete: pgdata child allowed' (Test-SafeDeletePath -Path $paths.PgDataDir)
    Check 'safe delete: empty denied' (-not (Test-SafeDeletePath -Path ''))
    Check 'safe delete: home denied' (-not (Test-SafeDeletePath -Path $env:USERPROFILE))
    Check 'safe delete: drive root denied' (-not (Test-SafeDeletePath -Path ([System.IO.Path]::GetPathRoot($tmpRoot))))
    Check 'safe delete: System32 denied' (-not (Test-SafeDeletePath -Path (Join-Path $env:SystemRoot 'System32')))
    Check 'safe delete: Windows dir denied' (-not (Test-SafeDeletePath -Path $env:SystemRoot))
    $outside = Join-Path $tmpRoot 'someone-else'
    Check 'safe delete: sibling outside roots denied' (-not (Test-SafeDeletePath -Path $outside))
    $parent = Split-Path -Parent $paths.InstallDir
    Check 'safe delete: install parent denied' (-not (Test-SafeDeletePath -Path $parent))

    # Recorded external tools: object form and plain-string form both parse;
    # a missing/corrupt file yields no entries (nothing offered for removal).
    $recordedFile = Join-Path $tmpRoot 'installed-by-sfoltire.json'
    Set-Content -Path $recordedFile -Encoding ASCII -Value '[{"id":"Docker.DockerDesktop","name":"Docker Desktop"},{"id":"Gyan.FFmpeg","name":"FFmpeg"}]'
    $recorded = @(Get-RecordedExternalTools -Path $recordedFile)
    Check 'recorded tools: object form parsed' (
        ($recorded.Count -eq 2) -and (($recorded | ForEach-Object { $_.Id }) -contains 'Gyan.FFmpeg'))
    Set-Content -Path $recordedFile -Encoding ASCII -Value '["ggml.llamacpp"]'
    $recordedStrings = @(Get-RecordedExternalTools -Path $recordedFile)
    Check 'recorded tools: string form parsed' (
        ($recordedStrings.Count -eq 1) -and ($recordedStrings[0].Id -eq 'ggml.llamacpp'))
    Check 'recorded tools: missing file yields none' (
        @(Get-RecordedExternalTools -Path (Join-Path $tmpRoot 'nope.json')).Count -eq 0)

    # Find-SfoltireComposeFile: finds DataDir\docker-compose.yml first and ignores unrelated CWD compose files.
    $cData = Join-Path $tmpRoot 'compose-data'
    $cForeign = Join-Path $tmpRoot 'compose-foreign'
    $cSfoltireCwd = Join-Path $tmpRoot 'compose-sfoltire-cwd'
    New-Item -ItemType Directory -Path $cData, $cForeign, $cSfoltireCwd -Force | Out-Null
    Set-Content -Path (Join-Path $cForeign 'docker-compose.yml') -Encoding ASCII -Value "services:`n  web:`n"
    Set-Content -Path (Join-Path $cSfoltireCwd 'docker-compose.yml') -Encoding ASCII -Value "services:`n  sfoltire:`n"
    Check 'Find-SfoltireComposeFile: ignores unrelated CWD compose file' (
        $null -eq (Find-SfoltireComposeFile -DataRoot $cData -WorkingDir $cForeign))
    Check 'Find-SfoltireComposeFile: accepts sfoltire CWD compose file' (
        (Find-SfoltireComposeFile -DataRoot $cData -WorkingDir $cSfoltireCwd) -eq (Join-Path $cSfoltireCwd 'docker-compose.yml'))
    Set-Content -Path (Join-Path $cData 'docker-compose.yml') -Encoding ASCII -Value "services:`n  sfoltire:`n"
    Check 'Find-SfoltireComposeFile: prefers DataDir\docker-compose.yml over CWD' (
        (Find-SfoltireComposeFile -DataRoot $cData -WorkingDir $cSfoltireCwd) -eq (Join-Path $cData 'docker-compose.yml'))
} finally {
    Remove-Item -Path $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item Env:SFOLTIRE_NO_MAIN -ErrorAction SilentlyContinue
}

if ($script:Failures -gt 0) {
    Write-Host "FAILURES: $script:Failures"
    exit 1
}
Write-Host 'all uninstall safety tests passed'
