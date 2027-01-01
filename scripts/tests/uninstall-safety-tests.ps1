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

    # .env preservation alongside kept pgdata during uninstall.
    $keepInstall = Join-Path $tmpRoot 'uninstall-keep-install'
    $keptDataDir = Join-Path $tmpRoot 'uninstall-keep-data'
    New-Item -ItemType Directory -Path $keepInstall, (Join-Path $keptDataDir 'pgdata') -Force | Out-Null
    $envContent = "DATABASE_URL=postgres://sfoltire:pw@127.0.0.1:5433/sfoltire`nSFOLTIRE_TEST=1"
    Set-Content -Path (Join-Path $keepInstall '.env') -Value $envContent -Encoding ASCII
    $savedEnv = Save-EnvToDataDir -EnvPath (Join-Path $keepInstall '.env') -DataDirPath $keptDataDir
    Check 'Save-EnvToDataDir: copies matching .env alongside kept pgdata' (
        ($savedEnv -eq (Join-Path $keptDataDir '.env')) -and
        (Test-Path (Join-Path $keptDataDir '.env')) -and
        (((Get-Content -Raw -Path (Join-Path $keptDataDir '.env')).Trim()) -eq $envContent.Trim()))
    $untouchedData = Join-Path $tmpRoot 'uninstall-untouched-data'
    New-Item -ItemType Directory -Path (Join-Path $untouchedData 'pgdata') -Force | Out-Null
    Set-Content -Path (Join-Path $untouchedData '.env') -Value 'DATABASE_URL=postgres://kept:pw@127.0.0.1:5433/sfoltire' -Encoding ASCII
    $keptEnv = Save-EnvToDataDir -EnvPath (Join-Path $tmpRoot 'no-such-install\.env') -DataDirPath $untouchedData
    Check 'Save-EnvToDataDir: keeps existing data-dir .env untouched when install .env is gone' (
        ($keptEnv -eq (Join-Path $untouchedData '.env')) -and
        ((Get-Content -Raw -Path (Join-Path $untouchedData '.env')) -match 'kept:pw'))

    # Fast delete command line + spinner helpers.
    $rmdirArgs = Get-RmdirArguments -Path 'C:\Users\x\Programs\sfoltire'
    Check 'Get-RmdirArguments: cmd.exe /c rmdir /s /q "<path>"' (
        $rmdirArgs -eq '/c rmdir /s /q "C:\Users\x\Programs\sfoltire"')
    Check 'Format-SpinnerLine: exact single-line spinner format' (
        (Format-SpinnerLine -Label 'deleting C:\x' -Seconds 12) -eq '  --  deleting C:\x... / 12s')
    $hostExe = (Get-Process -Id $PID).Path
    $spinProc0 = Start-Process -FilePath $hostExe -ArgumentList @('-NoProfile', '-Command', 'exit 0') -PassThru -NoNewWindow
    $spinCode0 = Wait-ProcessWithSpinner -Process $spinProc0 -Label 'spin ok' -Interactive $false
    Check 'Wait-ProcessWithSpinner: exit 0 returns exact int 0 (never null/-1)' (($spinCode0 -is [int]) -and ($spinCode0 -eq 0) -and ($spinCode0 -ne -1))
    $spinProc5 = Start-Process -FilePath $hostExe -ArgumentList @('-NoProfile', '-Command', 'exit 5') -PassThru -NoNewWindow
    $spinCode5 = Wait-ProcessWithSpinner -Process $spinProc5 -Label 'spin fail' -Interactive $false
    Check 'Wait-ProcessWithSpinner: nonzero exit is captured as exact int 5 (never null/-1)' (($spinCode5 -is [int]) -and ($spinCode5 -eq 5) -and ($spinCode5 -ne -1))

    $origWriteWarnTrack = (Get-Command Write-Warn).ScriptBlock
    try {
        $script:UnTrackedWarn = @()
        function Write-Warn { param([string]$Text) $script:UnTrackedWarn += $Text }
        $okArgs = (Format-NativeArgument -Value '-NoProfile') + ' ' + (Format-NativeArgument -Value '-Command') + ' ' + (Format-NativeArgument -Value 'exit 0')
        $trackedOk = Invoke-TrackedProcess -FilePath $hostExe -Arguments $okArgs -Label 'tracked ok' -Interactive $false
        Check 'Invoke-TrackedProcess: exit 0 returns exact int 0' (($trackedOk.ExitCode -is [int]) -and ($trackedOk.ExitCode -eq 0) -and ($trackedOk.ExitCode -ne -1))
        $failChild = Join-Path $tmpRoot 'fail-stderr.ps1'
        Set-Content -Path $failChild -Encoding ASCII -Value @(
            "[Console]::Error.WriteLine('sfoltire-uninstall-stderr-boom')"
            'exit 7'
        )
        $failArgs = (Format-NativeArgument -Value '-NoProfile') + ' ' + (Format-NativeArgument -Value '-File') + ' ' + (Format-NativeArgument -Value $failChild)
        $trackedFail = Invoke-TrackedProcess -FilePath $hostExe -Arguments $failArgs -Label 'tracked fail' -Interactive $false
        Check 'Invoke-TrackedProcess: exact exit 7 and captured stderr tail is surfaced' `
            (($trackedFail.ExitCode -is [int]) -and ($trackedFail.ExitCode -eq 7) -and ($trackedFail.ExitCode -ne -1) -and
                ($trackedFail.StdErrTail -match 'sfoltire-uninstall-stderr-boom') -and
                (@($script:UnTrackedWarn) -match 'sfoltire-uninstall-stderr-boom'))
    } finally {
        Set-Item -Path Function:Write-Warn -Value $origWriteWarnTrack
    }
    $safeTree = Join-Path $paths.DataDir 'delete-me'
    $safeNested = Join-Path $safeTree 'nested'
    New-Item -ItemType Directory -Path $safeNested -Force | Out-Null
    Set-Content -Path (Join-Path $safeNested 'file.txt') -Value 'x' -Encoding ASCII
    Remove-Tree -Path $safeTree -Label 'test tree'
    Check 'Remove-Tree: deletes safe directory (fast rmdir or fallback)' (-not (Test-Path $safeTree))
    $outsideTree = Join-Path $tmpRoot 'someone-else'
    New-Item -ItemType Directory -Path $outsideTree -Force | Out-Null
    Set-Content -Path (Join-Path $outsideTree 'keep.txt') -Value 'keep' -Encoding ASCII
    Remove-Tree -Path $outsideTree -Label 'outside tree'
    Check 'Remove-Tree: refuses path outside sfoltire roots' (Test-Path (Join-Path $outsideTree 'keep.txt'))

    # Managed embedder safety: never kill a llama-server lacking the configured
    # --port/model, even if it shares the configured executable path.
    Check 'Get-ArgumentValue: extracts --port and --model from embedder args' (
        ((Get-ArgumentValue -Arguments @('--model', 'C:\models\harrier.gguf', '--port', '8082') -Name '--port') -eq '8082') -and
        ((Get-ArgumentValue -Arguments @('--model', 'C:\models\harrier.gguf', '--port', '8082') -Name '--model') -eq 'C:\models\harrier.gguf'))
    Check 'Test-EmbedderProcessMatch: matches configured command + --port + model' (
        Test-EmbedderProcessMatch -ExpectedCommand 'C:\sfoltire\llama\llama-server.exe' `
            -ExecutablePath 'C:\sfoltire\llama\llama-server.exe' `
            -CommandLine '"C:\sfoltire\llama\llama-server.exe" --model "C:\models\harrier.gguf" --host 127.0.0.1 --port 8082 --embeddings' `
            -Port 8082 -Model 'C:\models\harrier.gguf')
    Check 'Test-EmbedderProcessMatch: refuses llama-server lacking --port' (
        -not (Test-EmbedderProcessMatch -ExpectedCommand 'C:\sfoltire\llama\llama-server.exe' `
                -ExecutablePath 'C:\sfoltire\llama\llama-server.exe' `
                -CommandLine '"C:\sfoltire\llama\llama-server.exe" --model "C:\models\harrier.gguf" --host 127.0.0.1 --port 11434' `
                -Port 8082 -Model 'C:\models\harrier.gguf'))
    Check 'Test-EmbedderProcessMatch: refuses Ollama bundled path even with matching port' (
        -not (Test-EmbedderProcessMatch -ExpectedCommand 'C:\sfoltire\llama\llama-server.exe' `
                -ExecutablePath 'C:\Users\x\AppData\Local\Programs\Ollama\lib\ollama\llama-server.exe' `
                -CommandLine '"C:\Users\x\AppData\Local\Programs\Ollama\lib\ollama\llama-server.exe" --model "C:\models\harrier.gguf" --port 8082' `
                -Port 8082 -Model 'C:\models\harrier.gguf'))
    Check 'Test-EmbedderProcessMatch: refuses wrong model with matching port' (
        -not (Test-EmbedderProcessMatch -ExpectedCommand 'C:\sfoltire\llama\llama-server.exe' `
                -ExecutablePath 'C:\sfoltire\llama\llama-server.exe' `
                -CommandLine '"C:\sfoltire\llama\llama-server.exe" --model "C:\models\other.gguf" --port 8082' `
                -Port 8082 -Model 'C:\models\harrier.gguf'))

    $embJson = Join-Path $tmpRoot 'embedder.json'
    Set-Content -Path $embJson -Encoding ASCII -Value '{"command":"C:\\sfoltire\\llama\\llama-server.exe","args":["--model","C:\\models\\harrier.gguf","--host","127.0.0.1","--port","8082","--embeddings"],"port":8082}'
    $origGetProcessCmdLine = (Get-Command Get-ProcessCommandLine).ScriptBlock
    try {
        $script:StoppedIds = @()
        $script:ProcPath = 'C:\sfoltire\llama\llama-server.exe'
        $script:ProcCmdLine = '"C:\sfoltire\llama\llama-server.exe" --model C:\models\harrier.gguf --port 11434'
        function Get-Process {
            param([string]$Name, $ErrorAction)
            return @([pscustomobject]@{ Id = 4242; Path = $script:ProcPath })
        }
        function Get-ProcessCommandLine { param([int]$ProcessId) return $script:ProcCmdLine }
        function Stop-Process { param([int]$Id, [switch]$Force, $ErrorAction) $script:StoppedIds += $Id }
        Stop-ManagedEmbedder -EmbedderJson $embJson
        Check 'Stop-ManagedEmbedder: does not kill llama-server lacking embedder --port' ($script:StoppedIds.Count -eq 0)
        $script:ProcCmdLine = '"C:\sfoltire\llama\llama-server.exe" --model C:\models\harrier.gguf --host 127.0.0.1 --port 8082 --embeddings --pooling last'
        Stop-ManagedEmbedder -EmbedderJson $embJson
        Check 'Stop-ManagedEmbedder: stops matching configured embedder' (
            ($script:StoppedIds.Count -eq 1) -and ($script:StoppedIds[0] -eq 4242))
    } finally {
        Remove-Item Function:Get-Process -Force -ErrorAction SilentlyContinue
        Remove-Item Function:Stop-Process -Force -ErrorAction SilentlyContinue
        Set-Item -Path Function:Get-ProcessCommandLine -Value $origGetProcessCmdLine
    }
} finally {
    Remove-Item -Path $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item Env:SFOLTIRE_NO_MAIN -ErrorAction SilentlyContinue
}

if ($script:Failures -gt 0) {
    Write-Host "FAILURES: $script:Failures"
    exit 1
}
Write-Host 'all uninstall safety tests passed'
