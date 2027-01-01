#Requires -Version 5.1
# Unit tests for the pure helpers of scripts/install.ps1 (no Pester).
# Dot-sources the installer with SFOLTIRE_NO_MAIN=1. Exit 1 on any failure.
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

$tmpRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("sfoltire-install-tests-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmpRoot -Force | Out-Null
$env:LOCALAPPDATA = $tmpRoot
$env:USERPROFILE = $tmpRoot
$env:SFOLTIRE_NO_MAIN = '1'

try {
    $installPath = Join-Path (Split-Path -Parent $PSScriptRoot) 'install.ps1'
    . $installPath -NoMain -NonInteractive
    $ErrorActionPreference = 'Continue'
    if (-not (Get-Command New-PgPassword -ErrorAction SilentlyContinue)) {
        Write-Host '[fail] dot-source defines New-PgPassword'
        exit 1
    }
    if (-not (Get-Command Install-NativeStack -ErrorAction SilentlyContinue)) {
        Write-Host '[fail] dot-source defines Install-NativeStack'
        exit 1
    }

    # Password generator: length, charset and class coverage over samples.
    $passwordsOk = $true
    for ($i = 0; $i -lt 5; $i++) {
        $candidate = New-PgPassword
        if ($candidate.Length -ne 24) { $passwordsOk = $false }
        if ($candidate -notmatch '^[A-Za-z0-9]{24}$') { $passwordsOk = $false }
        if ($candidate -notmatch '(?=.*[A-Z])(?=.*[a-z])(?=.*\d)') { $passwordsOk = $false }
    }
    Check 'New-PgPassword: 24 chars, alnum, upper+lower+digit' $passwordsOk

    # URL encoding and DATABASE_URL assembly.
    Check 'ConvertTo-UrlComponent encodes @ : / space' `
        ((ConvertTo-UrlComponent -Value 'p@ss:word/x y') -eq 'p%40ss%3Aword%2Fx%20y')
    Check 'Get-DatabaseUrl assembles encoded URL' `
        ((Get-DatabaseUrl -User 'sfoltire' -Password 'a@b:c' -Port 5433 -Database 'sfoltire') -eq
            'postgres://sfoltire:a%40b%3Ac@127.0.0.1:5433/sfoltire')

    # PG data-dir detection.
    $pgData = Join-Path $tmpRoot 'pgdata'
    New-Item -ItemType Directory -Path $pgData -Force | Out-Null
    Check 'Test-PgDataInitialized: false without PG_VERSION' (-not (Test-PgDataInitialized -PgDataPath $pgData))
    New-Item -ItemType File -Path (Join-Path $pgData 'PG_VERSION') -Force | Out-Null
    Check 'Test-PgDataInitialized: true with PG_VERSION' (Test-PgDataInitialized -PgDataPath $pgData)

    # Idempotent postgresql.conf append.
    $conf = Join-Path $tmpRoot 'postgresql.conf'
    Set-Content -Path $conf -Encoding ASCII -Value @('#port = 5432', 'max_connections = 100')
    $first = Add-PgConfigLine -Path $conf -Key 'port' -Line 'port = 5433'
    $second = Add-PgConfigLine -Path $conf -Key 'port' -Line 'port = 5433'
    $portLines = @(Get-Content -Path $conf | Where-Object { $_ -notmatch '^\s*#' -and $_ -match '^\s*port\s*=' })
    Check 'Add-PgConfigLine: first append adds, second is a no-op' ($first -and -not $second -and $portLines.Count -eq 1)

    # pgvector layout assertion (both directions).
    $pgRoot = Join-Path $tmpRoot 'pgsql'
    $libDir = Join-Path $pgRoot 'lib'
    $extDir = Join-Path (Join-Path $pgRoot 'share') 'extension'
    New-Item -ItemType Directory -Path $libDir -Force | Out-Null
    New-Item -ItemType Directory -Path $extDir -Force | Out-Null
    New-Item -ItemType File -Path (Join-Path $libDir 'vector.dll') -Force | Out-Null
    New-Item -ItemType File -Path (Join-Path $extDir 'vector.control') -Force | Out-Null
    Check 'Assert-PgVectorLayout: passes on a complete layout' (Assert-PgVectorLayout -PgRootPath $pgRoot)
    $emptyRoot = Join-Path $tmpRoot 'empty-pgsql'
    New-Item -ItemType Directory -Path $emptyRoot -Force | Out-Null
    $threw = $false
    try { Assert-PgVectorLayout -PgRootPath $emptyRoot | Out-Null } catch { $threw = $true }
    Check 'Assert-PgVectorLayout: throws on an incomplete layout' $threw

    # Argument quoting.
    Check 'Format-NativeArgument: plain arg untouched' ((Format-NativeArgument -Value 'plain') -eq 'plain')
    Check 'Format-NativeArgument: space is quoted' ((Format-NativeArgument -Value 'a b') -eq '"a b"')
    Check 'Format-NativeArgument: embedded quote escaped' ((Format-NativeArgument -Value 'a"b') -eq '"a\"b"')
    Check 'Format-NativeArgument: trailing backslash doubled' `
        ((Format-NativeArgument -Value 'C:\a b\') -eq '"C:\a b\\"')
    Check 'Format-NativeArgument: interior backslashes kept single' `
        ((Format-NativeArgument -Value 'C:\a b\c') -eq '"C:\a b\c"')

    # Elevation decision matrix.
    Check 'Resolve-AdminDecision: non-admin continues' `
        ((Resolve-AdminDecision -IsAdmin $false -Choice '2') -eq 'continue')
    Check 'Resolve-AdminDecision: admin + 1 de-elevates' `
        ((Resolve-AdminDecision -IsAdmin $true -Choice '1') -eq 'de-elevate')
    Check 'Resolve-AdminDecision: admin + 2 aborts' `
        ((Resolve-AdminDecision -IsAdmin $true -Choice '2') -eq 'abort')
    Check 'Resolve-AdminDecision: admin + empty aborts' `
        ((Resolve-AdminDecision -IsAdmin $true -Choice '') -eq 'abort')

    # Extension statements are idempotent by construction.
    $statements = (Get-PgExtensionStatements) -join "`n"
    Check 'Get-PgExtensionStatements: IF NOT EXISTS vector + pg_trgm' `
        (($statements -match 'CREATE EXTENSION IF NOT EXISTS vector;') -and
            ($statements -match 'CREATE EXTENSION IF NOT EXISTS pg_trgm;'))

    # .env reading: last assignment wins, quotes stripped.
    $envFile = Join-Path $tmpRoot '.env'
    Set-Content -Path $envFile -Encoding ASCII -Value @(
        'DATABASE_URL=postgres://old:old@127.0.0.1:5432/old'
        'DATABASE_URL="postgres://sfoltire:pw@127.0.0.1:5433/sfoltire"'
    )
    Check 'Get-EnvValue: last wins, quotes stripped' `
        ((Get-EnvValue -Path $envFile -Key 'DATABASE_URL') -eq 'postgres://sfoltire:pw@127.0.0.1:5433/sfoltire')

    # .env defaults: Set-EnvDefault writes only when the key is absent, so an
    # explicit user value (e.g. SFOLTIRE_UPSTREAM_MAX_CTX=<window>) survives.
    $defaultFile = Join-Path $tmpRoot '.env.defaults'
    Set-Content -Path $defaultFile -Encoding ASCII -Value 'SFOLTIRE_UPSTREAM_MAX_CTX=65536'
    $keptExisting = Set-EnvDefault -Path $defaultFile -Key 'SFOLTIRE_UPSTREAM_MAX_CTX' -Value '0'
    Check 'Set-EnvDefault: absent-key default written' `
        ((Set-EnvDefault -Path $defaultFile -Key 'SFOLTIRE_NEW_DEFAULT' -Value '1') -and
            ((Get-EnvValue -Path $defaultFile -Key 'SFOLTIRE_NEW_DEFAULT') -eq '1'))
    Check 'Set-EnvDefault: existing value preserved (no clobber)' `
        ((-not $keptExisting) -and
            ((Get-EnvValue -Path $defaultFile -Key 'SFOLTIRE_UPSTREAM_MAX_CTX') -eq '65536'))
    $missingFile = Join-Path $tmpRoot '.env.missing'
    Check 'Set-EnvDefault: false when the env file does not exist' `
        (-not (Set-EnvDefault -Path $missingFile -Key 'SFOLTIRE_UPSTREAM_MAX_CTX' -Value '0'))

    # initdb argv: '--pwfile' and its path are separate tokens (regression:
    # the old '--pwfile=' + path form split into two array elements and
    # initdb rejected the path as a surplus positional argument on Win11).
    $initArgs = @(Get-InitDbArguments -DataDirPath 'C:\a b\pgdata' -PwFilePath 'C:\a b\x.pwfile' -User 'sfoltire')
    Check 'Get-InitDbArguments: --pwfile is its own token' ($initArgs[4] -eq '--pwfile')
    Check 'Get-InitDbArguments: pwfile path is the next token' ($initArgs[5] -eq 'C:\a b\x.pwfile')
    $initText = ($initArgs | ForEach-Object { Format-NativeArgument -Value "$_" }) -join ' '
    Check 'initdb command line quotes the pwfile path' ($initText.Contains('--pwfile "C:\a b\x.pwfile"'))
    Check 'initdb command line quotes the data dir' ($initText.Contains('-D "C:\a b\pgdata"'))

    # Optional-tools catalog: no winget PostgreSQL, exactly one LLM pick group.
    $catalog = @(Get-ToolCatalog)
    $catalogIds = @($catalog | ForEach-Object { $_.Id })
    Check 'tool catalog has no PostgreSQL.PostgreSQL.17' ($catalogIds -notcontains 'PostgreSQL.PostgreSQL.17')
    $llmGroup = @($catalog | Where-Object { $_.Group -match 'LLM runtime' })
    Check 'tool catalog LLM group is llama.cpp/Ollama/LM Studio' (
        ($llmGroup.Count -eq 3) -and
        ($llmGroup.Name -contains 'llama.cpp') -and
        ($llmGroup.Name -contains 'Ollama') -and
        ($llmGroup.Name -contains 'LM Studio'))

    # Recorded external tools: registration dedupes and persists ids.
    Register-ExternalTool -Id 'Docker.DockerDesktop' -Name 'Docker Desktop'
    Register-ExternalTool -Id 'Docker.DockerDesktop' -Name 'Docker Desktop'
    Register-ExternalTool -Id 'ggml.llamacpp' -Name 'llama.cpp'
    $recorded = @(Get-RecordedExternalTools -Path $InstalledToolsFile)
    Check 'recorded tools dedupe by id' ($recorded.Count -eq 2)
    Check 'recorded tools keep ids and names' (
        (($recorded | ForEach-Object { $_.Id }) -contains 'ggml.llamacpp') -and
        (($recorded | ForEach-Object { $_.Name }) -contains 'Docker Desktop'))

    # winget fallback: a missing App Installer is asked about once, never by
    # package, and the non-interactive default only prints the official URL.
    if (-not (Get-Command 'winget' -ErrorAction SilentlyContinue)) {
        Check 'Initialize-WingetFallback: false without winget' (-not (Initialize-WingetFallback))
        Check 'Install-WingetPackage: no install attempt without winget' `
            (-not (Install-WingetPackage -Id 'Test.Package' -Name 'Test' -Url 'https://example.invalid'))
    }

    # winget fallback: a failed Install-AppInstaller degrades once (prints the
    # official URL) instead of looping back into the same prompt.
    if (-not (Get-Command 'winget' -ErrorAction SilentlyContinue)) {
        $script:WingetFallbackOk = $null
        $script:WingetPromptCount = 0
        $origReadChoice = (Get-Command Read-Choice).ScriptBlock
        $origInstallAppInstaller = (Get-Command Install-AppInstaller).ScriptBlock
        function Install-AppInstaller { return $false }
        function Read-Choice { param([string]$Prompt, [string]$Default = '') $script:WingetPromptCount++; if ($script:WingetPromptCount -le 1) { return 'i' } return 's' }
        $wingetResult = @(Initialize-WingetFallback 6>&1)
        $wingetText = (($wingetResult | Where-Object { $_ -is [System.Management.Automation.InformationRecord] } | ForEach-Object { [string]$_.MessageData }) -join "`n")
        $wingetReturns = @($wingetResult | Where-Object { $_ -isnot [System.Management.Automation.InformationRecord] })
        Check 'Initialize-WingetFallback: failed install returns false' `
            (($wingetReturns.Count -ge 1) -and (-not [bool]$wingetReturns[-1]))
        Check 'Initialize-WingetFallback: failed install does not re-prompt (no loop)' `
            ($script:WingetPromptCount -eq 1)
        Check 'Initialize-WingetFallback: failed install prints the official download URL' `
            ($wingetText -match 'aka\.ms/getwinget')
        Set-Item -Path Function:Read-Choice -Value $origReadChoice
        Set-Item -Path Function:Install-AppInstaller -Value $origInstallAppInstaller
        $script:WingetFallbackOk = $null
    }

    # llama.cpp release asset preference: portable CPU zip, then AVX2, never CUDA.
    $picked = Select-LlamaCppAsset -Assets @(
        [pscustomobject]@{ name = 'llama-b1-bin-win-cuda-x64.zip' }
        [pscustomobject]@{ name = 'llama-b1-bin-win-cpu-x64.zip' }
        [pscustomobject]@{ name = 'llama-b1-bin-win-avx2-x64.zip' })
    Check 'Select-LlamaCppAsset: portable CPU zip wins' ($picked.name -eq 'llama-b1-bin-win-cpu-x64.zip')
    $pickedAvx = Select-LlamaCppAsset -Assets @(
        [pscustomobject]@{ name = 'llama-b1-bin-win-cuda-x64.zip' }
        [pscustomobject]@{ name = 'llama-b1-bin-win-avx2-x64.zip' })
    Check 'Select-LlamaCppAsset: AVX2 fallback' ($pickedAvx.name -eq 'llama-b1-bin-win-avx2-x64.zip')

    # GPU/runtime zips must never win, even via the generic fallback (the old
    # 3rd fallback `bin-win-.*x64\.zip$` matched cudart-llama-bin-win-cuda-*).
    Check 'Select-LlamaCppAsset: CUDA runtime zip alone returns null' `
        ($null -eq (Select-LlamaCppAsset -Assets @(
            [pscustomobject]@{ name = 'cudart-llama-bin-win-cuda-12.4-x64.zip' })))
    Check 'Select-LlamaCppAsset: vulkan/rocm/sycl zips never win' `
        ($null -eq (Select-LlamaCppAsset -Assets @(
            [pscustomobject]@{ name = 'llama-b1-bin-win-vulkan-x64.zip' },
            [pscustomobject]@{ name = 'llama-b1-bin-win-rocm-10.0-x64.zip' },
            [pscustomobject]@{ name = 'llama-b1-bin-win-sycl-x64.zip' })))
    Check 'Select-LlamaCppAsset: anchored fallback still accepts a non-GPU llama zip' `
        ((Select-LlamaCppAsset -Assets @(
            [pscustomobject]@{ name = 'llama-b1-bin-win-cpu-avx2-x64.zip' })).name -eq 'llama-b1-bin-win-cpu-avx2-x64.zip')

    # Release iteration: /releases/latest only carries nightly-tag.txt, so the
    # lookup walks recent releases and takes the first CPU zip. Stubs shadow
    # Invoke-RestMethod/Get-File in this scope and are restored afterwards.
    $env:TEMP = $tmpRoot
    # Keep the extraction target inside the test temp dir, never a real profile.
    $origInstallDir = $InstallDir
    $InstallDir = Join-Path $tmpRoot 'llama-install'
    $origGetFile = (Get-Command Get-File).ScriptBlock
    function Invoke-RestMethod {
        param([string]$Uri, [switch]$UseBasicParsing, $Headers)
        # Reality today: /releases/latest carries only nightly-tag.txt (no zips);
        # the zip assets live in the recent-releases feed.
        if ($Uri -match 'releases/latest') {
            return @([pscustomobject]@{ tag_name = 'v1.1.1'; assets = @([pscustomobject]@{ name = 'nightly-tag.txt' }) })
        }
        return $script:LlamaReleasesStub
    }
    function Get-File { param([string]$Url, [string]$Out) $script:LlamaDownloadedUrls += $Url; throw 'stub: download intercepted' }
    $script:LlamaDownloadedUrls = @()
    $script:LlamaReleasesStub = @(
        [pscustomobject]@{ tag_name = 'b13359'; assets = @([pscustomobject]@{ name = 'nightly-tag.txt' }) },
        [pscustomobject]@{ tag_name = 'b13358'; assets = @(
            [pscustomobject]@{ name = 'cudart-llama-bin-win-cuda-12.4-x64.zip' },
            [pscustomobject]@{ name = 'llama-b13358-bin-win-cpu-x64.zip'; size = 26MB; digest = ('sha256:' + ('a' * 64)); browser_download_url = 'https://example.invalid/llama-b13358-bin-win-cpu-x64.zip' }) })
    $null = Install-LlamaCppZip
    Check 'Install-LlamaCppZip: nightly-only release skipped, CPU zip of next release downloaded' `
        (($script:LlamaDownloadedUrls.Count -eq 1) -and
            ($script:LlamaDownloadedUrls[0] -eq 'https://example.invalid/llama-b13358-bin-win-cpu-x64.zip'))
    $script:LlamaReleasesStub = @(
        [pscustomobject]@{ tag_name = 'b13359'; assets = @(
            [pscustomobject]@{ name = 'cudart-llama-bin-win-cuda-12.4-x64.zip'; size = 373MB; browser_download_url = 'https://example.invalid/cudart.zip' }) })
    $script:LlamaDownloadedUrls = @()
    $cudaOnlyResult = Install-LlamaCppZip
    Check 'Install-LlamaCppZip: CUDA-only release downloads nothing and returns null' `
        (($script:LlamaDownloadedUrls.Count -eq 0) -and ($null -eq $cudaOnlyResult))

    # Missing digest (and no companion checksum asset) must fail closed without downloading.
    $script:LlamaReleasesStub = @(
        [pscustomobject]@{ tag_name = 'b13358'; assets = @(
            [pscustomobject]@{ name = 'llama-b13358-bin-win-cpu-x64.zip'; size = 26MB; browser_download_url = 'https://example.invalid/no-digest.zip' }) })
    $script:LlamaDownloadedUrls = @()
    $noDigestResult = Install-LlamaCppZip
    Check 'Install-LlamaCppZip: missing digest fails closed without downloading' `
        (($script:LlamaDownloadedUrls.Count -eq 0) -and ($null -eq $noDigestResult))

    # Mismatched digest must delete the downloaded zip and return null without extracting.
    function Get-File {
        param([string]$Url, [string]$Out)
        $script:LlamaDownloadedUrls += $Url
        Set-Content -Path $Out -Value 'tampered-zip-bytes' -Encoding ASCII
    }
    $script:LlamaReleasesStub = @(
        [pscustomobject]@{ tag_name = 'b13358'; assets = @(
            [pscustomobject]@{ name = 'llama-b13358-bin-win-cpu-x64.zip'; size = 26MB; digest = ('sha256:' + ('b' * 64)); browser_download_url = 'https://example.invalid/bad-digest.zip' }) })
    $script:LlamaDownloadedUrls = @()
    $badDigestResult = Install-LlamaCppZip
    $badZipPath = Join-Path $env:TEMP 'llama-b13358-bin-win-cpu-x64.zip'
    Check 'Install-LlamaCppZip: digest mismatch deletes zip and returns null' `
        (($script:LlamaDownloadedUrls.Count -eq 1) -and ($null -eq $badDigestResult) -and (-not (Test-Path $badZipPath)))

    Remove-Item -Path Function:Invoke-RestMethod -Force
    Set-Item -Path Function:Get-File -Value $origGetFile
    $InstallDir = $origInstallDir

    # Test-Sha256 strictness: valid space & `*` binary mode, dot-escaping, and delete-on-failure.
    $shaDir = Join-Path $tmpRoot 'sha-tests'
    New-Item -ItemType Directory -Path $shaDir -Force | Out-Null
    $sampleFile = Join-Path $shaDir 'sfoltire-windows-x86_64.zip'
    Set-Content -Path $sampleFile -Value 'sample payload' -NoNewline -Encoding ASCII
    $sampleHash = Get-Sha256 -Path $sampleFile
    $sumsSpace = Join-Path $shaDir 'SHA256SUMS.space.txt'
    Set-Content -Path $sumsSpace -Value "$sampleHash  sfoltire-windows-x86_64.zip" -Encoding ASCII
    $okSpace = $true
    try { Test-Sha256 -File $sampleFile -Sums $sumsSpace } catch { $okSpace = $false }
    Check 'Test-Sha256: accepts valid 64-hex (space)' ($okSpace -and (Test-Path $sampleFile))

    $sumsStar = Join-Path $shaDir 'SHA256SUMS.star.txt'
    Set-Content -Path $sumsStar -Value ("$($sampleHash.ToUpperInvariant()) *sfoltire-windows-x86_64.zip") -Encoding ASCII
    $okStar = $true
    try { Test-Sha256 -File $sampleFile -Sums $sumsStar } catch { $okStar = $false }
    Check 'Test-Sha256: accepts valid 64-hex (* binary + uppercase)' ($okStar -and (Test-Path $sampleFile))

    $sumsDot = Join-Path $shaDir 'SHA256SUMS.dot.txt'
    Set-Content -Path $sumsDot -Value "$sampleHash  sfoltire-windows-x86_64Xzip" -Encoding ASCII
    $dotThrew = $false
    try { Test-Sha256 -File $sampleFile -Sums $sumsDot } catch { $dotThrew = $true }
    Check 'Test-Sha256: rejects dot-confused name and deletes file' ($dotThrew -and (-not (Test-Path $sampleFile)))

    Set-Content -Path $sampleFile -Value 'tampered' -NoNewline -Encoding ASCII
    $mismatchThrew = $false
    try { Test-Sha256 -File $sampleFile -Sums $sumsSpace } catch { $mismatchThrew = $true }
    Check 'Test-Sha256: mismatch throws and deletes file' ($mismatchThrew -and (-not (Test-Path $sampleFile)))

    # Stop-before-replace: with nothing running from $InstallDir it is a no-op
    # success (the live-stop path is covered by the Win11 VM run).
    Check 'Stop-RunningInstalledBinaries: no-op success when nothing runs' `
        (Stop-RunningInstalledBinaries)

    # Invoke-Init must return a single pure [bool]: the interactive child is
    # launched via Start-Process -NoNewWindow (console I/O, zero pipeline
    # capture), so its stdout (inline prompts without a trailing newline) can
    # never pollute the function's return value. Root cause being pinned:
    # `& $exe init` inside a captured call swallows all child stdout into the
    # return array on PowerShell 5.1. Windows-only: the fake gateway is a .bat.
    if ($env:OS -eq 'Windows_NT') {
        $initRoot = Join-Path $tmpRoot 'invoke-init'
        New-Item -ItemType Directory -Path $initRoot -Force | Out-Null
        $origGatewayExe = $GatewayExe
        $origInstallDir = $InstallDir
        $origTestInteractiveHost = (Get-Command Test-InteractiveHost).ScriptBlock
        try {
            # Fake gateway: writes a prompt WITHOUT a trailing newline to stdout
            # and exits 0 (same as a wizard cancelled with q).
            $fakeExe = Join-Path $initRoot 'fake-init.bat'
            Set-Content -Path $fakeExe -Encoding ASCII -Value @(
                '@echo off'
                '<nul set /p "=type q to cancel: "'
                'exit /b 0'
            )
            # .env exists beforehand and is NOT rewritten: the wizard was canceled.
            $envPath = Join-Path $initRoot '.env'
            Set-Content -Path $envPath -Encoding ASCII -Value 'SFOLTIRE_TEST=1'
            $InstallDir = $initRoot
            $GatewayExe = $fakeExe
            # The dot-sourced installer runs with -NonInteractive
            # (Test-InteractiveHost is false -> early return). Override it so the
            # Start-Process path actually executes.
            function Test-InteractiveHost { return $true }
            $initResult = Invoke-Init
            Check 'Invoke-Init: returns a single [bool], not an array polluted by child stdout' `
                (($initResult -is [bool]) -and ($initResult -isnot [array]) -and (-not $initResult))

            # .env IS rewritten during the run: the wizard completed.
            $fakeExe2 = Join-Path $initRoot 'fake-init-write.bat'
            Set-Content -Path $fakeExe2 -Encoding ASCII -Value @(
                '@echo off'
                'echo SFOLTIRE_TEST=2>"' + $envPath + '"'
                'exit /b 0'
            )
            $GatewayExe = $fakeExe2
            $initResult2 = Invoke-Init
            Check 'Invoke-Init: .env rewritten during run returns [bool] true' `
                (($initResult2 -is [bool]) -and ($initResult2 -isnot [array]) -and ($initResult2))

            # Crash case (JD-A-001): the child exits non-zero WITHOUT touching
            # .env. Invoke-Init must still return a single pure [bool] $false
            # (the .env rewrite stays the only success signal); the exit code
            # only refines the user-facing warning, never the [bool] contract.
            $fakeExe3 = Join-Path $initRoot 'fake-init-crash.bat'
            Set-Content -Path $fakeExe3 -Encoding ASCII -Value @(
                '@echo off'
                'exit /b 3'
            )
            $GatewayExe = $fakeExe3
            $initResult3 = Invoke-Init
            Check 'Invoke-Init: crashed child (exit 3, .env untouched) still returns [bool] false' `
                (($initResult3 -is [bool]) -and ($initResult3 -isnot [array]) -and (-not $initResult3))
        } finally {
            Set-Item -Path Function:Test-InteractiveHost -Value $origTestInteractiveHost
            $GatewayExe = $origGatewayExe
            $InstallDir = $origInstallDir
            Remove-Item -Path $initRoot -Recurse -Force -ErrorAction SilentlyContinue
        }
    } else {
        Write-Host '[skip] Invoke-Init single-[bool] tests (Windows-only .bat fake gateway)'
    }

    # Summary formatting.
    $summary = Format-NativeSummary -InstallDirPath $InstallDir -PgDataPath $PgDataDir -Port 5433 -WebUiUrl 'http://127.0.0.1:8083'
    Check 'Format-NativeSummary mentions port, data dir and uninstall' `
        (($summary -match '5433') -and ($summary -match 'pgdata') -and ($summary -match 'uninstall'))

    # Option [3] upgrade smoothness: skip `sfoltire init` cleanly when `.env` already exists (default N).
    Check 'Resolve-BinaryInitDecision: fresh install without .env runs init' `
        ((Resolve-BinaryInitDecision -EnvExists $false -ConfirmAnswer 'n') -eq 'run_init')
    Check 'Resolve-BinaryInitDecision: existing .env + default N skips init cleanly' `
        ((Resolve-BinaryInitDecision -EnvExists $true -ConfirmAnswer 'n') -eq 'skip_init')
    Check 'Resolve-BinaryInitDecision: existing .env + explicit y re-runs init' `
        ((Resolve-BinaryInitDecision -EnvExists $true -ConfirmAnswer 'y') -eq 'run_init')
    Check 'Resolve-BinaryInitDecision: existing .env + b returns back' `
        ((Resolve-BinaryInitDecision -EnvExists $true -ConfirmAnswer 'b') -eq 'back')

    # Full Option [3] (`Install-Binary`) upgrade simulation with existing `.env`:
    # must NOT invoke `Invoke-Init` when default 'n' is answered.
    $opt3Root = Join-Path $tmpRoot 'opt3-upgrade'
    New-Item -ItemType Directory -Path $opt3Root -Force | Out-Null
    $origInstallDir3 = $InstallDir
    $origGatewayExe3 = $GatewayExe
    $origTrayExe3 = $TrayExe
    $origGetLatestTag3 = (Get-Command Get-LatestTag).ScriptBlock
    $origGetFile3 = (Get-Command Get-File).ScriptBlock
    $origReadConfirm3 = (Get-Command Read-Confirm).ScriptBlock
    $origAddUserPath3 = (Get-Command Add-UserPath).ScriptBlock
    $origInstallShortcuts3 = (Get-Command Install-Shortcuts).ScriptBlock
    $origInvokeInit3 = (Get-Command Invoke-Init).ScriptBlock
    $origTestDbReady3 = (Get-Command Test-DatabaseReady).ScriptBlock
    $origInvokeNativeNoPipe3 = (Get-Command Invoke-NativeNoPipe).ScriptBlock
    $origInvokeMigrate3 = (Get-Command Invoke-MigrateStep).ScriptBlock
    try {
        $InstallDir = Join-Path $opt3Root 'install'
        New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
        $GatewayExe = Join-Path $InstallDir 'sfoltire.exe'
        $TrayExe = Join-Path $InstallDir 'sfoltire-tray.exe'
        Set-Content -Path (Join-Path $InstallDir '.env') -Value 'SFOLTIRE_UPSTREAM=http://127.0.0.1:8080/v1' -Encoding ASCII

        $pkgStage = Join-Path $opt3Root 'pkg'
        New-Item -ItemType Directory -Path $pkgStage -Force | Out-Null
        Set-Content -Path (Join-Path $pkgStage 'sfoltire.exe') -Value 'fake-gateway-bin' -Encoding ASCII
        Set-Content -Path (Join-Path $pkgStage 'sfoltire-tray.exe') -Value 'fake-tray-bin' -Encoding ASCII
        $zipAsset = Join-Path $opt3Root 'sfoltire-windows-x86_64.zip'
        Compress-Archive -Path "$pkgStage/*" -DestinationPath $zipAsset -Force
        $zipSha = Get-Sha256 -Path $zipAsset

        $script:InvokeInitCalled = $false
        $script:MigrateCalled = $false
        function Get-LatestTag { return 'v0.2.1' }
        function Get-File {
            param([string]$Url, [string]$Out)
            if ($Url -like '*SHA256SUMS.txt') {
                Set-Content -Path $Out -Value "$zipSha  sfoltire-windows-x86_64.zip" -Encoding ASCII
            } else {
                Copy-Item -Path $zipAsset -Destination $Out -Force
            }
        }
        function Add-UserPath { param([string]$Dir) }
        function Install-Shortcuts { }
        function Test-DatabaseReady { return $true }
        function Invoke-MigrateStep {
            param([string]$GatewayExePath, [string]$WorkingDirectory, [string]$Label = 'sfoltire migrate')
            $script:MigrateCalled = $true
            return [pscustomobject]@{ Ok = $true; ExitCode = 0; Reason = '' }
        }
        function Invoke-Init { $script:InvokeInitCalled = $true; return $false }
        function Read-Confirm { param([string]$Prompt, [string]$Default = 'n') return 'n' }

        Install-Binary | Out-Null
        Check 'Install-Binary (Option [3]): skips Invoke-Init when .env exists and user keeps default N' `
            ((-not $script:InvokeInitCalled) -and $script:MigrateCalled -and (Test-Path $GatewayExe))
    } finally {
        $InstallDir = $origInstallDir3
        $GatewayExe = $origGatewayExe3
        $TrayExe = $origTrayExe3
        Set-Item -Path Function:Get-LatestTag -Value $origGetLatestTag3
        Set-Item -Path Function:Get-File -Value $origGetFile3
        Set-Item -Path Function:Read-Confirm -Value $origReadConfirm3
        Set-Item -Path Function:Add-UserPath -Value $origAddUserPath3
        Set-Item -Path Function:Install-Shortcuts -Value $origInstallShortcuts3
        Set-Item -Path Function:Invoke-Init -Value $origInvokeInit3
        Set-Item -Path Function:Test-DatabaseReady -Value $origTestDbReady3
        Set-Item -Path Function:Invoke-NativeNoPipe -Value $origInvokeNativeNoPipe3
        Set-Item -Path Function:Invoke-MigrateStep -Value $origInvokeMigrate3
    }

    # Low disk-space (< 2 GB = 2048 MB) & RAM (< 8 GB = 8192 MB) preflight checks.
    Check 'Test-DiskSpaceStatus: < 2048 MB flagged as low' `
        ((Test-DiskSpaceStatus -FreeMb 1500 -RequiredMb 2048) -eq 'low')
    Check 'Test-DiskSpaceStatus: >= 2048 MB returns ok' `
        ((Test-DiskSpaceStatus -FreeMb 2048 -RequiredMb 2048) -eq 'ok')
    Check 'Test-DiskSpaceStatus: negative free space returns unknown' `
        ((Test-DiskSpaceStatus -FreeMb -1 -RequiredMb 2048) -eq 'unknown')
    Check 'Test-RamStatus: < 8192 MB flagged as low' `
        ((Test-RamStatus -RamMb 4096 -AdvisoryMb 8192) -eq 'low')
    Check 'Test-RamStatus: >= 8192 MB returns ok' `
        ((Test-RamStatus -RamMb 16384 -AdvisoryMb 8192) -eq 'ok')

    # WT_SESSION / NO_COLOR Braille vs ASCII fallback & Ready box formatting.
    Check 'Test-UnicodeBannerSupported: Windows Terminal (WT_SESSION set, no NO_COLOR) enables Braille' `
        (Test-UnicodeBannerSupported -HasNoColor $false -WtSession 'wt-guid-1234' -TermProgram '' -OutputRedirected $false)
    Check 'Test-UnicodeBannerSupported: legacy conhost (no WT_SESSION) falls back to ASCII' `
        (-not (Test-UnicodeBannerSupported -HasNoColor $false -WtSession '' -TermProgram '' -OutputRedirected $false))
    Check 'Test-UnicodeBannerSupported: NO_COLOR forces ASCII even inside WT_SESSION' `
        (-not (Test-UnicodeBannerSupported -HasNoColor $true -WtSession 'wt-guid-1234' -TermProgram 'vscode' -OutputRedirected $false))
    Check 'Test-UnicodeBannerSupported: redirected output forces ASCII' `
        (-not (Test-UnicodeBannerSupported -HasNoColor $false -WtSession 'wt-guid-1234' -TermProgram '' -OutputRedirected $true))

    $brailleBanner = Format-Banner -Unicode $true
    $asciiBanner = Format-Banner -Unicode $false
    Check 'Format-Banner: Unicode mode contains Braille mark (U+280F)' `
        ($brailleBanner.Contains([string][char]0x280F))
    Check 'Format-Banner: ASCII fallback contains | S | and zero Braille' `
        ($asciiBanner.Contains('| S |') -and (-not $asciiBanner.Contains([string][char]0x280F)))
    $readyBox = Format-ReadyBox -Mode 'Full Native' -WebUiUrl 'http://127.0.0.1:8083' -UpstreamUrl 'http://127.0.0.1:8080/v1' -ElapsedSeconds 9 -Unicode $false
    Check 'Format-ReadyBox: displays Web UI and exact /v1 proxy URL' `
        ($readyBox.Contains('http://127.0.0.1:8083') -and $readyBox.Contains('http://127.0.0.1:8083/v1'))

    # 1-Enter mode resolver (-Auto vs -Manual vs prompt default).
    Check 'Resolve-InstallMode: defaults to 1-Enter prompt' `
        ((Resolve-InstallMode -EnvMode '') -eq 'prompt')
    Check 'Resolve-InstallMode: -Auto selects auto' `
        ((Resolve-InstallMode -AutoFlag $true -EnvMode '') -eq 'auto')
    Check 'Resolve-InstallMode: -Manual selects manual' `
        ((Resolve-InstallMode -ManualFlag $true -EnvMode '') -eq 'manual')
    Check 'Resolve-InstallMode: SFOLTIRE_INSTALL_MODE=auto selects auto' `
        ((Resolve-InstallMode -EnvMode 'auto') -eq 'auto')
    Check 'Resolve-InstallMode: -Docker selects docker' `
        ((Resolve-InstallMode -DockerFlag $true -EnvMode '') -eq 'docker')
    Check 'Resolve-InstallMode: SFOLTIRE_INSTALL_MODE=docker selects docker' `
        ((Resolve-InstallMode -EnvMode 'docker') -eq 'docker')

    $nativeSum = Format-NativeSummary -InstallDirPath 'C:\sfoltire' -PgDataPath 'C:\data\pgdata' -Port 5433 -WebUiUrl 'http://127.0.0.1:8083'
    Check 'Format-NativeSummary: surfaces 1-click Web UI embedder install hint' `
        ($nativeSum.Contains('1024d local embedder') -and $nativeSum.Contains('Settings'))

    $dkEnv = Join-Path $tmpRoot 'docker-pw.env'
    Set-Content -Path $dkEnv -Encoding ASCII -Value "DATABASE_URL=postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire`nSFOLTIRE_PG_PASSWORD=CHANGE_ME"
    $rotated = Set-DockerEnvPassword -EnvPath $dkEnv
    $rotPw = Get-EnvValue -Path $dkEnv -Key 'SFOLTIRE_PG_PASSWORD'
    $rotDb = Get-EnvValue -Path $dkEnv -Key 'DATABASE_URL'
    Check 'Set-DockerEnvPassword: rotates CHANGE_ME in password and DATABASE_URL' `
        ($rotated -and $rotPw.Length -eq 24 -and ($rotPw -ne 'CHANGE_ME') -and $rotDb.Contains($rotPw) -and (-not $rotDb.Contains('CHANGE_ME')))
    $rotatedAgain = Set-DockerEnvPassword -EnvPath $dkEnv
    Check 'Set-DockerEnvPassword: preserves an already-configured password' `
        ((-not $rotatedAgain) -and ((Get-EnvValue -Path $dkEnv -Key 'SFOLTIRE_PG_PASSWORD') -eq $rotPw))

    # Ollama-bundled llama-server must never be selected as the standalone embedder.
    Check 'Test-IsOllamaBundledLlamaServer: rejects Ollama bundled path (case-insensitive)' `
        ((Test-IsOllamaBundledLlamaServer -Path 'C:\Users\x\AppData\Local\Programs\OLLAMA\Lib\Ollama\llama-server.exe') -and
            (Test-IsOllamaBundledLlamaServer -Path 'C:/Account/x/Programs/Ollama/lib/ollama/llama-server.exe'))
    Check 'Test-IsOllamaBundledLlamaServer: accepts standalone llama-server path' `
        (-not (Test-IsOllamaBundledLlamaServer -Path 'C:\sfoltire\llama\llama-server.exe'))
    $origLocalAppDataLlama = $env:LOCALAPPDATA
    $origInstallDirOllama = $InstallDir
    $origPathEnvLlama = $env:PATH
    try {
        $ollamaAppData = Join-Path $tmpRoot 'ollama-appdata'
        $ollamaExeDir = Join-Path $ollamaAppData 'Programs\Ollama\lib\ollama'
        New-Item -ItemType Directory -Path $ollamaExeDir -Force | Out-Null
        Set-Content -Path (Join-Path $ollamaExeDir 'llama-server.exe') -Value 'ollama-llama' -Encoding ASCII
        $env:LOCALAPPDATA = $ollamaAppData
        $env:PATH = ''
        $InstallDir = Join-Path $ollamaAppData 'Programs\sfoltire'
        $foundOllama = Get-LlamaServer
        Check 'Get-LlamaServer: skips Ollama bundled llama-server' ($null -eq $foundOllama)
        $standaloneDir = Join-Path $InstallDir 'llama'
        New-Item -ItemType Directory -Path $standaloneDir -Force | Out-Null
        $standaloneExe = Join-Path $standaloneDir 'llama-server.exe'
        Set-Content -Path $standaloneExe -Value 'standalone-llama' -Encoding ASCII
        $foundStandalone = Get-LlamaServer
        Check 'Get-LlamaServer: picks standalone llama-server when present' ($foundStandalone -eq $standaloneExe)
    } finally {
        $env:LOCALAPPDATA = $origLocalAppDataLlama
        $env:PATH = $origPathEnvLlama
        $InstallDir = $origInstallDirOllama
    }

    # Positive end-to-end `Install-LlamaCppZip` SHA-256 `digest` verification & extraction.
    $llamaOkRoot = Join-Path $tmpRoot 'llama-digest-ok'
    New-Item -ItemType Directory -Path $llamaOkRoot -Force | Out-Null
    $origInstallDirLlama = $InstallDir
    $origGetFileLlama = (Get-Command Get-File).ScriptBlock
    try {
        $InstallDir = Join-Path $llamaOkRoot 'install'
        $llamaStage = Join-Path $llamaOkRoot 'stage'
        New-Item -ItemType Directory -Path $llamaStage -Force | Out-Null
        Set-Content -Path (Join-Path $llamaStage 'llama-server.exe') -Value 'fake-llama-server' -Encoding ASCII
        $validLlamaZip = Join-Path $llamaOkRoot 'llama-b13792-bin-win-cpu-x64.zip'
        Compress-Archive -Path "$llamaStage/*" -DestinationPath $validLlamaZip -Force
        $validLlamaSha = Get-Sha256 -Path $validLlamaZip

        Check 'Get-AssetSha256Digest: extracts lowercase 64-hex from sha256:... digest' `
            ((Get-AssetSha256Digest -Asset ([pscustomobject]@{ digest = "sha256:$($validLlamaSha.ToUpperInvariant())" })) -eq $validLlamaSha)

        function Invoke-RestMethod {
            param([string]$Uri, [switch]$UseBasicParsing, $Headers)
            return @(
                [pscustomobject]@{
                    tag_name = 'b13792'
                    assets = @(
                        [pscustomobject]@{
                            name = 'llama-b13792-bin-win-cpu-x64.zip'
                            size = 26MB
                            digest = "sha256:$validLlamaSha"
                            browser_download_url = 'https://example.invalid/llama-b13792-bin-win-cpu-x64.zip'
                        }
                    )
                }
            )
        }
        function Get-File {
            param([string]$Url, [string]$Out)
            Copy-Item -Path $validLlamaZip -Destination $Out -Force
        }
        $extractedExe = Install-LlamaCppZip
        Check 'Install-LlamaCppZip: valid GitHub sha256 digest verifies and extracts llama-server.exe' `
            (($null -ne $extractedExe) -and (Test-Path $extractedExe))
    } finally {
        if (Test-Path Function:Invoke-RestMethod) { Remove-Item -Path Function:Invoke-RestMethod -Force }
        Set-Item -Path Function:Get-File -Value $origGetFileLlama
        $InstallDir = $origInstallDirLlama
    }

    # Get-File download path: curl.exe flags, temp cleanup, PS 5.1 fallback.
    $curlArgs = @(Get-CurlDownloadArguments -Url 'https://example.invalid/m.gguf' -Out 'C:\x\m.gguf.part')
    $oIndex = [array]::IndexOf($curlArgs, '-o')
    Check 'Get-CurlDownloadArguments: -fL --progress-bar --retry, -o <tmp>, URL last' `
        (($curlArgs -contains '-fL') -and ($curlArgs -contains '--progress-bar') -and ($curlArgs -contains '--retry') -and
            ($oIndex -ge 0) -and ($curlArgs[$oIndex + 1] -eq 'C:\x\m.gguf.part') -and
            ($curlArgs[-1] -eq 'https://example.invalid/m.gguf'))
    $resolvedCurl = Get-CurlExePath
    Check 'Get-CurlExePath: returns null or a real curl.exe path' `
        (($null -eq $resolvedCurl) -or ((Split-Path -Leaf $resolvedCurl) -eq 'curl.exe'))

    $installAst = [System.Management.Automation.Language.Parser]::ParseFile($installPath, [ref]$null, [ref]$null)
    $bareCurl = @($installAst.FindAll({
                param($node)
                ($node -is [System.Management.Automation.Language.CommandAst]) -and
                    (@('curl', 'wget') -contains $node.GetCommandName())
            }, $true))
    Check 'install.ps1: never invokes bare curl/wget (Invoke-WebRequest aliases in PS 5.1)' ($bareCurl.Count -eq 0)

    $dlRoot = Join-Path $tmpRoot 'download-tests'
    New-Item -ItemType Directory -Path $dlRoot -Force | Out-Null
    $origCurlPath = (Get-Command Get-CurlExePath).ScriptBlock
    $origCurlInvoke = (Get-Command Invoke-CurlDownload).ScriptBlock
    try {
        $script:CurlCalls = @()
        $script:CurlExit = 0
        function Get-CurlExePath { return 'C:\Windows\System32\curl.exe' }
        function Invoke-CurlDownload {
            param([string]$CurlExe, [string[]]$Arguments)
            $script:CurlCalls += , @($CurlExe, $Arguments)
            $target = $Arguments[[array]::IndexOf($Arguments, '-o') + 1]
            Set-Content -Path $target -Value 'payload' -Encoding ASCII
            return $script:CurlExit
        }
        $okOut = Join-Path $dlRoot 'ok.bin'
        $okThrew = $false
        try { Get-File -Url 'https://example.invalid/ok.bin' -Out $okOut } catch { $okThrew = $true }
        $okCall = $script:CurlCalls[0]
        Check 'Get-File: curl.exe success moves temp file into place' `
            ((-not $okThrew) -and (Test-Path $okOut) -and (-not (Test-Path "$okOut.part")))
        Check 'Get-File: invokes curl.exe (not bare curl) with -fL --progress-bar -o <tmp>' `
            (($script:CurlCalls.Count -eq 1) -and ((Split-Path -Leaf $okCall[0]) -eq 'curl.exe') -and
                ($okCall[1] -contains '-fL') -and ($okCall[1] -contains '--progress-bar') -and
                ($okCall[1][[array]::IndexOf($okCall[1], '-o') + 1] -eq "$okOut.part"))

        $script:CurlExit = 22
        $badOut = Join-Path $dlRoot 'bad.bin'
        $badThrew = $false
        try { Get-File -Url 'https://example.invalid/bad.bin' -Out $badOut } catch { $badThrew = $true }
        Check 'Get-File: curl.exe nonzero exit throws and deletes the .part temp file' `
            ($badThrew -and (-not (Test-Path "$badOut.part")) -and (-not (Test-Path $badOut)))

        function Get-CurlExePath { return $null }
        $script:IwrProgress = $null
        $script:CurlCalls = @()
        function Invoke-WebRequest {
            param([string]$Uri, [string]$OutFile, [switch]$UseBasicParsing)
            $script:IwrProgress = $ProgressPreference
            Set-Content -Path $OutFile -Value 'payload' -Encoding ASCII
        }
        $ProgressPreference = 'Continue'
        $fbOut = Join-Path $dlRoot 'fallback.bin'
        $fbThrew = $false
        try { Get-File -Url 'https://example.invalid/fallback.bin' -Out $fbOut } catch { $fbThrew = $true }
        Check 'Get-File: no curl.exe falls back to Invoke-WebRequest with SilentlyContinue progress' `
            ((-not $fbThrew) -and ($script:CurlCalls.Count -eq 0) -and ($script:IwrProgress -eq 'SilentlyContinue') -and
                (Test-Path $fbOut) -and (-not (Test-Path "$fbOut.part")))
        Check 'Get-File: fallback restores the caller ProgressPreference' ($ProgressPreference -eq 'Continue')
        $ProgressPreference = 'SilentlyContinue'
    } finally {
        if (Test-Path Function:Invoke-WebRequest) { Remove-Item -Path Function:Invoke-WebRequest -Force }
        Set-Item -Path Function:Get-CurlExePath -Value $origCurlPath
        Set-Item -Path Function:Invoke-CurlDownload -Value $origCurlInvoke
    }

    # Fast tar.exe extraction wiring + Expand-Archive fallback.
    $tarArgs = @(Get-TarExtractArguments -ZipPath 'C:\a b\pg.zip' -DestDir 'C:\a b\dest')
    Check 'Get-TarExtractArguments: -xf <zip> -C <dest>' `
        (($tarArgs.Count -eq 4) -and ($tarArgs[0] -eq '-xf') -and ($tarArgs[1] -eq 'C:\a b\pg.zip') -and
            ($tarArgs[2] -eq '-C') -and ($tarArgs[3] -eq 'C:\a b\dest'))
    $zipRoot = Join-Path $tmpRoot 'zip-fallback'
    $zipStage = Join-Path $zipRoot 'stage'
    $zipDest = Join-Path $zipRoot 'dest'
    New-Item -ItemType Directory -Path $zipStage -Force | Out-Null
    Set-Content -Path (Join-Path $zipStage 'sample.txt') -Value 'zip-fallback-ok' -Encoding ASCII
    $fallbackZip = Join-Path $zipRoot 'sample.zip'
    Compress-Archive -Path "$zipStage/*" -DestinationPath $fallbackZip -Force
    $origGetTarExe = (Get-Command Get-TarExePath).ScriptBlock
    $origWriteInfoZip = (Get-Command Write-Info).ScriptBlock
    $origWriteOkZip = (Get-Command Write-Ok).ScriptBlock
    $origWriteWarnZip = (Get-Command Write-Warn).ScriptBlock
    try {
        $script:ZipInfo = @()
        $script:ZipOk = @()
        $script:ZipWarn = @()
        function Write-Info { param([string]$Text) $script:ZipInfo += $Text }
        function Write-Ok { param([string]$Text) $script:ZipOk += $Text }
        function Write-Warn { param([string]$Text) $script:ZipWarn += $Text }
        function Get-TarExePath { return $null }
        $zipUsedTar = Expand-ZipFast -ZipPath $fallbackZip -DestDir $zipDest -Label 'sfoltire-windows-x86_64.zip'
        Check 'Expand-ZipFast: falls back to Expand-Archive when tar.exe is missing' `
            ((-not $zipUsedTar) -and (Test-Path (Join-Path $zipDest 'sample.txt')))
        $zipInfoText = (@($script:ZipInfo) -join "`n")
        Check 'Expand-ZipFast: Expand-Archive fallback prints no-progress notice and clean label' `
            (($zipInfoText -match 'this may take 1-2 minutes with no progress bar') -and
                ($zipInfoText -notmatch 'extracting with Expand-Archive: extracting') -and
                (@($script:ZipOk) -match '^extracted sfoltire-windows-x86_64\.zip \(Expand-Archive\)$'))

        # Real tar extraction through ProcessStartInfo (no duplicate "extracting").
        $tarForTest = & $origGetTarExe
        if (-not $tarForTest) {
            $tarCmdTest = Get-Command 'tar' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($tarCmdTest) { $tarForTest = [string]$tarCmdTest.Source }
        }
        if ($tarForTest) {
            $tarArchive = Join-Path $zipRoot 'tar-sample.zip'
            & $tarForTest -cf $tarArchive -C $zipStage 'sample.txt' *> $null
            Check 'Expand-ZipFast: real tar archive created for test' (Test-Path $tarArchive)
            $tarDest = Join-Path $zipRoot 'tar-dest'
            $script:ZipInfo = @()
            $script:ZipOk = @()
            $script:ZipWarn = @()
            function Get-TarExePath { param() return $script:TarForTestPath }
            $script:TarForTestPath = $tarForTest
            $tarUsed = Expand-ZipFast -ZipPath $tarArchive -DestDir $tarDest -Label 'sfoltire-windows-x86_64.zip'
            $tarText = ((@($script:ZipInfo) + @($script:ZipOk) + @($script:ZipWarn)) -join "`n")
            Check 'Expand-ZipFast: real tar extraction succeeds with exact exit 0 and clean label' `
                ($tarUsed -and (Test-Path (Join-Path $tarDest 'sample.txt')))
            Check 'Expand-ZipFast: tar output has no duplicate "extracted extracting"' `
                (($tarText -match 'sfoltire-windows-x86_64\.zip') -and
                    ($tarText -notmatch 'extract(?:ing|ed)\s+extracting'))
        } else {
            Check 'Expand-ZipFast: real tar extraction (tar unavailable on host)' $false
        }
    } finally {
        Set-Item -Path Function:Get-TarExePath -Value $origGetTarExe
        Set-Item -Path Function:Write-Info -Value $origWriteInfoZip
        Set-Item -Path Function:Write-Ok -Value $origWriteOkZip
        Set-Item -Path Function:Write-Warn -Value $origWriteWarnZip
    }

    # Pinned PG17 detection: skip download/extract only when both binaries are
    # already installed at the pinned 17.12 minor version.
    Check 'Test-PgVersionText: matches pinned PostgreSQL 17.12' `
        (Test-PgVersionText -VersionText 'postgres (PostgreSQL) 17.12' -ExpectedVersion '17.12')
    Check 'Resolve-PgInstallAction: skip when both binaries exist at pinned version' `
        ((Resolve-PgInstallAction -PgCtlExists $true -PostgresExists $true `
                -VersionText 'pg_ctl (PostgreSQL) 17.12' -ExpectedVersion '17.12') -eq 'skip')
    Check 'Resolve-PgInstallAction: different minor version reinstalls' `
        ((Resolve-PgInstallAction -PgCtlExists $true -PostgresExists $true `
                -VersionText 'postgres (PostgreSQL) 17.11' -ExpectedVersion '17.12') -eq 'install')
    Check 'Resolve-PgInstallAction: missing postgres.exe reinstalls' `
        ((Resolve-PgInstallAction -PgCtlExists $true -PostgresExists $false `
                -VersionText 'postgres (PostgreSQL) 17.12' -ExpectedVersion '17.12') -eq 'install')

    # Spinner formatting + exit-code capture (including non-empty numeric code).
    Check 'Format-SpinnerLine: exact single-line spinner format' `
        ((Format-SpinnerLine -Label 'extracting PostgreSQL 17' -Seconds 12) -eq '  --  extracting PostgreSQL 17... / 12s')
    $origWriteOkSpin = (Get-Command Write-Ok).ScriptBlock
    $origWriteWarnSpin = (Get-Command Write-Warn).ScriptBlock
    $origWriteInfoSpin = (Get-Command Write-Info).ScriptBlock
    try {
        $script:SpinOk = @()
        $script:SpinWarn = @()
        function Write-Ok { param([string]$Text) $script:SpinOk += $Text }
        function Write-Warn { param([string]$Text) $script:SpinWarn += $Text }
        function Write-Info { param([string]$Text) }
        $hostExe = (Get-Process -Id $PID).Path
        $spinProc0 = Start-Process -FilePath $hostExe -ArgumentList @('-NoProfile', '-Command', 'exit 0') -PassThru -NoNewWindow
        $spinCode0 = Wait-ProcessWithSpinner -Process $spinProc0 -Label 'spinner ok' -Interactive $false
        Check 'Wait-ProcessWithSpinner: exit 0 returns exact int 0 (never null/-1) and prints [ok] <label> (Xs)' `
            (($spinCode0 -is [int]) -and ($spinCode0 -eq 0) -and ($spinCode0 -ne -1) -and
                (@($script:SpinOk) -match '^spinner ok \([0-9]+s\)$'))
        $spinProc7 = Start-Process -FilePath $hostExe -ArgumentList @('-NoProfile', '-Command', 'exit 7') -PassThru -NoNewWindow
        $spinCode7 = Wait-ProcessWithSpinner -Process $spinProc7 -Label 'spinner fail' -Interactive $false
        Check 'Wait-ProcessWithSpinner: nonzero exit is captured as exact int 7 (never null/-1)' `
            (($spinCode7 -is [int]) -and ($spinCode7 -eq 7) -and ($spinCode7 -ne -1))

        $okArgs = (Format-NativeArgument -Value '-NoProfile') + ' ' + (Format-NativeArgument -Value '-Command') + ' ' + (Format-NativeArgument -Value 'exit 0')
        $trackedOk = Invoke-TrackedProcess -FilePath $hostExe -Arguments $okArgs -Label 'tracked ok' -Interactive $false
        Check 'Invoke-TrackedProcess: exit 0 returns exact int 0 (ProcessStartInfo + temp-file redirect)' `
            (($trackedOk.ExitCode -is [int]) -and ($trackedOk.ExitCode -eq 0) -and ($trackedOk.ExitCode -ne -1))
        $errChild = Join-Path $tmpRoot 'fail-stderr.ps1'
        Set-Content -Path $errChild -Encoding ASCII -Value @(
            "[Console]::Error.WriteLine('sfoltire-captured-stderr-boom')"
            'exit 7'
        )
        $failArgs = (Format-NativeArgument -Value '-NoProfile') + ' ' + (Format-NativeArgument -Value '-File') + ' ' + (Format-NativeArgument -Value $errChild)
        $script:SpinWarn = @()
        $trackedFail = Invoke-TrackedProcess -FilePath $hostExe -Arguments $failArgs -Label 'tracked fail' -Interactive $false
        Check 'Invoke-TrackedProcess: exact exit 7 and captured stderr tail is surfaced' `
            (($trackedFail.ExitCode -is [int]) -and ($trackedFail.ExitCode -eq 7) -and ($trackedFail.ExitCode -ne -1) -and
                ($trackedFail.StdErrTail -match 'sfoltire-captured-stderr-boom') -and
                (@($script:SpinWarn) -match 'sfoltire-captured-stderr-boom'))
    } finally {
        Set-Item -Path Function:Write-Ok -Value $origWriteOkSpin
        Set-Item -Path Function:Write-Warn -Value $origWriteWarnSpin
        Set-Item -Path Function:Write-Info -Value $origWriteInfoSpin
    }

    # Honest extension failure: psql exit 2 (password auth failed) or any other
    # nonzero exit must never print [ok] extensions ensured.
    $extRoot = Join-Path $tmpRoot 'pg-ext-fail'
    New-Item -ItemType Directory -Path (Join-Path $extRoot 'bin') -Force | Out-Null
    Set-Content -Path (Join-Path $extRoot 'bin\psql.exe') -Value 'stub' -Encoding ASCII
    $origPgRootTest = $PgRoot
    $origInvokeQuietTest = (Get-Command Invoke-NativeQuiet).ScriptBlock
    $origWriteOkExt = (Get-Command Write-Ok).ScriptBlock
    $origWriteWarnExt = (Get-Command Write-Warn).ScriptBlock
    $origWriteInfoExt = (Get-Command Write-Info).ScriptBlock
    try {
        $PgRoot = $extRoot
        $script:ExtOk = @()
        $script:ExtWarn = @()
        $script:QuietExit = 2
        function Invoke-NativeQuiet { param([scriptblock]$Command) return $script:QuietExit }
        function Write-Ok { param([string]$Text) $script:ExtOk += $Text }
        function Write-Warn { param([string]$Text) $script:ExtWarn += $Text }
        function Write-Info { param([string]$Text) }
        $extAuth = Ensure-PgDatabaseAndExtensions -ExistingUrl 'postgres://sfoltire:bad@127.0.0.1:5433/sfoltire'
        Check 'Ensure-PgDatabaseAndExtensions: exit 2 flags auth failure and no [ok] extensions' `
            ((-not $extAuth.Ok) -and $extAuth.AuthFailed -and ($extAuth.ExitCode -eq 2) -and
                (-not (@($script:ExtOk) -match 'extensions ensured')))
        $script:ExtOk = @()
        $script:QuietExit = 1
        $extOther = Ensure-PgDatabaseAndExtensions -ExistingUrl 'postgres://sfoltire:bad@127.0.0.1:5433/sfoltire'
        Check 'Ensure-PgDatabaseAndExtensions: non-auth failure prints no [ok] extensions' `
            ((-not $extOther.Ok) -and (-not $extOther.AuthFailed) -and
                (-not (@($script:ExtOk) -match 'extensions ensured')))
    } finally {
        $PgRoot = $origPgRootTest
        Set-Item -Path Function:Invoke-NativeQuiet -Value $origInvokeQuietTest
        Set-Item -Path Function:Write-Ok -Value $origWriteOkExt
        Set-Item -Path Function:Write-Warn -Value $origWriteWarnExt
        Set-Item -Path Function:Write-Info -Value $origWriteInfoExt
    }

    # Migrate exit-code capture + Setup incomplete box (never Ready on failure).
    $warnNull = Format-MigrateExitWarning -ExitCode $null
    Check 'Format-MigrateExitWarning: null exit code renders as -1, never blank' `
        (($warnNull -match 'exited with -1;') -and ($warnNull -notmatch 'with\s*;'))
    Check 'Format-MigrateExitWarning: keeps numeric exit code' `
        ((Format-MigrateExitWarning -ExitCode 3) -match 'exited with 3;')
    Check 'Resolve-NativeExitCode: empty/null becomes non-empty -1' `
        (((Resolve-NativeExitCode -ExitCode $null) -eq -1) -and
            ((Resolve-NativeExitCode -ExitCode '') -eq -1) -and
            ((Resolve-NativeExitCode -ExitCode 7) -eq 7))
    $missingMigrate = Invoke-MigrateStep -GatewayExePath (Join-Path $tmpRoot 'missing-sfoltire.exe') -WorkingDirectory $tmpRoot
    Check 'Invoke-MigrateStep: missing binary fails honestly with non-empty exit code' `
        ((-not $missingMigrate.Ok) -and ($missingMigrate.ExitCode -eq -1) -and ($missingMigrate.Reason.Length -gt 0))
    $incompleteBox = Format-SetupIncompleteBox -Reason 'sfoltire migrate failed (exit 3)' -LogDir (Join-Path $tmpRoot 'logs')
    Check 'Format-SetupIncompleteBox: shows Setup incomplete, logs and retry hint' `
        (($incompleteBox -match 'Setup incomplete') -and ($incompleteBox -match 'postgres\.log') -and
            ($incompleteBox -match 'sfoltire\.log') -and ($incompleteBox -match 'How to retry'))
    Check 'Resolve-SetupStatus: migrate failure => incomplete (no Ready)' `
        ((Resolve-SetupStatus -Failures @('sfoltire migrate failed (exit 3)') -DbOk $true) -eq 'incomplete')
    Check 'Resolve-SetupStatus: health db.ok false => incomplete (no Ready)' `
        ((Resolve-SetupStatus -Failures @('health check did not confirm db.ok within 8s') -DbOk $false) -eq 'incomplete')
    Check 'Resolve-SetupStatus: clean + db.ok => ready' `
        ((Resolve-SetupStatus -Failures @() -DbOk $true) -eq 'ready')
    $nativeFlowText = (Get-Command Install-NativeStack).ScriptBlock.ToString()
    Check 'Install-NativeStack: incomplete box gates Ready banner' `
        (($nativeFlowText.IndexOf('Resolve-SetupStatus') -ge 0) -and
            ($nativeFlowText.IndexOf('Format-SetupIncompleteBox') -ge 0) -and
            ($nativeFlowText.IndexOf('Resolve-SetupStatus') -lt $nativeFlowText.IndexOf("Format-ReadyBox -Mode 'Full Native'")))

    # Auto-flow embedder matches the Web UI `harrier-q4` preset.
    $autoPreset = Get-AutoEmbedderPreset
    Check 'Get-AutoEmbedderPreset: Harrier Q4_K_M (Web UI harrier-q4), pooling last' `
        (($autoPreset.Quant -eq 'Q4_K_M') -and ($autoPreset.Repo -eq 'SuperPauly/harrier-oss-v1-0.6b-gguf') -and ($autoPreset.Pooling -eq 'last'))
    $nativeText = (Get-Command Install-NativeStack).ScriptBlock.ToString()
    Check 'Install-NativeStack: auto embedder path uses Get-AutoEmbedderPreset, no hardcoded Q8_0' `
        ($nativeText.Contains('Get-AutoEmbedderPreset') -and (-not $nativeText.Contains('Q8_0')))
} finally {
    Remove-Item -Path $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item Env:SFOLTIRE_NO_MAIN -ErrorAction SilentlyContinue
}

if ($script:Failures -gt 0) {
    Write-Host "FAILURES: $script:Failures"
    exit 1
}
Write-Host 'all install-native tests passed'
