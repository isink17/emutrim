[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[0-9a-f]{40}$')]
    [string] $ExpectedSha,

    [string] $ManagedRoot = (Join-Path $env:USERPROFILE '.emutrim-testlab'),
    [string] $AvdName,
    [switch] $PreflightOnly,
    [switch] $RunRuntime
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$binary = Join-Path $repo 'target\release\emutrim.exe'
$evidenceRoot = Join-Path $ManagedRoot 'evidence'
$null = New-Item -ItemType Directory -Path $evidenceRoot -Force
$started = $false
$report = [ordered]@{
    schema = 1
    started_utc = [DateTime]::UtcNow.ToString('o')
    git_sha = $null
    binary_sha256 = $null
    windows = $null
    msvc = $null
    local_app_data_security = 'not_checked'
    managed_root = $ManagedRoot
    sdk_root = $null
    initial_inventory = $null
    avd = $null
    adb = $null
    emulator = $null
    acceleration = $null
    license_status = 'not checked'
    managed_setup_status = $null
    console_authentication = 'not_checked'
    inventory_before = $null
    start_output = $null
    start_cli_exited = $false
    serial = $null
    reservation_inventory = $null
    reservation = $null
    launch_process = $null
    job_active_processes = $null
    process_topology = @()
    console_owner_pid = $null
    console_owner_creation_ticks = $null
    qemu_pid = $null
    status_output = $null
    stop_output = $null
    inventory_after = $null
    job_quiescence = 'not_checked'
    result = 'preflight_incomplete'
    errors = [System.Collections.Generic.List[string]]::new()
}

function Invoke-NativeCaptured {
    param([string] $File, [string[]] $Arguments)
    $previousErrorActionPreference = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        try {
            $records = @(& $File @Arguments 2>&1)
            $exitCode = $LASTEXITCODE
        } catch {
            throw [System.InvalidOperationException]::new(
                "Could not start native command: $File $($Arguments -join ' ')",
                $_.Exception
            )
        }
    } finally {
        $ErrorActionPreference = $previousErrorActionPreference
    }

    $output = @($records | ForEach-Object { [string]$_ })
    return [pscustomobject]@{ ExitCode = $exitCode; Output = $output }
}

function Invoke-Checked {
    param([string] $File, [string[]] $Arguments, [string] $LogPath)
    $result = Invoke-NativeCaptured -File $File -Arguments $Arguments
    $result.Output | Set-Content -LiteralPath $LogPath -Encoding utf8
    $result.Output | Write-Output
    if ($result.ExitCode -ne 0) {
        throw "Command failed ($($result.ExitCode)): $File $($Arguments -join ' '); see $LogPath"
    }
}

function Invoke-EmuTrim {
    param([string[]] $Arguments, [string] $Name)
    $log = Join-Path $evidenceRoot "$Name.log"
    $result = Invoke-NativeCaptured -File $binary -Arguments $Arguments
    $result.Output | Set-Content -LiteralPath $log -Encoding utf8
    if ($result.ExitCode -ne 0) { throw "EmuTrim $($Arguments -join ' ') failed ($($result.ExitCode)); see $log" }
    return ($result.Output -join "`n")
}

function ConvertFrom-EmuTrimJson {
    param([string] $Text)
    $envelope = $Text | ConvertFrom-Json
    if ($null -eq $envelope.ok) { throw 'EmuTrim JSON envelope is malformed.' }
    if (-not $envelope.ok) { throw "EmuTrim JSON command failed: $($envelope.error.message)" }
    return $envelope.data
}

function ConvertTo-ComparableLocalWindowsPath {
    param([Parameter(Mandatory = $true)][string] $Path)

    if ([string]::IsNullOrWhiteSpace($Path)) { throw 'Windows path is empty.' }
    $value = $Path
    if ($value.StartsWith('\\?\', [StringComparison]::Ordinal)) {
        if ($value.Length -lt 7 -or -not [char]::IsLetter($value[4]) -or $value[5] -ne ':' -or $value[6] -ne '\') {
            throw "Unsupported extended Windows path form: $Path"
        }
        $value = $value.Substring(4)
    } elseif ($value.StartsWith('\\.\', [StringComparison]::Ordinal) -or $value.StartsWith('\??\', [StringComparison]::Ordinal)) {
        throw "Unsupported Windows device path form: $Path"
    }

    if ($value.Length -lt 3 -or -not [char]::IsLetter($value[0]) -or $value[1] -ne ':' -or $value[2] -ne '\') {
        throw "Expected absolute local-drive Windows path: $Path"
    }
    $full = [IO.Path]::GetFullPath($value)
    if ($full.Length -lt 3 -or -not [char]::IsLetter($full[0]) -or $full[1] -ne ':' -or $full[2] -ne '\') {
        throw "Expected absolute local-drive Windows path: $Path"
    }
    return $full
}

function Save-Evidence {
    $report.finished_utc = [DateTime]::UtcNow.ToString('o')
    New-Item -ItemType Directory -Path $evidenceRoot -Force | Out-Null
    $json = $report | ConvertTo-Json -Depth 12
    Set-Content -LiteralPath (Join-Path $evidenceRoot 'et22-runtime-evidence.json') -Value $json -Encoding utf8
    $lines = @(
        '# ET-22 Windows runtime evidence',
        '',
        "- Result: $($report.result)",
        "- Git SHA: $($report.git_sha)",
        "- Binary SHA-256: $($report.binary_sha256)",
        "- Windows: $($report.windows)",
        "- MSVC: $($report.msvc | ConvertTo-Json -Compress)",
        "- LocalAppData invariant: $($report.local_app_data_security)",
        "- Managed root: $($report.managed_root)",
        "- Managed SDK: $($report.sdk_root)",
        "- AVD: $($report.avd | ConvertTo-Json -Compress)",
        "- ADB: $($report.adb)",
        "- Emulator: $($report.emulator)",
        "- Acceleration: $($report.acceleration)",
        "- Licenses: $($report.license_status)",
        "- Console authentication: $($report.console_authentication)",
        "- Serial: $($report.serial)",
        "- Reservation: $($report.reservation | ConvertTo-Json -Compress)",
        "- Job quiescence: $($report.job_quiescence)",
        '',
        'Process topology and raw command output are in the JSON report and adjacent logs.',
        'This script never edits or retires reservation records.'
    )
    Set-Content -LiteralPath (Join-Path $evidenceRoot 'et22-runtime-evidence.md') -Value $lines -Encoding utf8
}

function Get-MsvcTool {
    param([string] $Name)
    return Get-Command -Name $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
}

function Get-BoundedDiagnostic {
    param([object[]] $Output, [int] $Limit = 512)
    $text = (($Output | ForEach-Object { [string]$_ }) -join ' ').Trim()
    $text = $text -replace '\s+', ' '
    if ($text.Length -gt $Limit) { return $text.Substring(0, $Limit) }
    return $text
}

function Initialize-MsvcEnvironment {
    $installation = $env:VSINSTALLDIR
    $devShell = $null
    $vcvars64 = $null
    $devShellDiagnostic = $null
    $mode = $null

    $cl = Get-MsvcTool 'cl.exe'
    $link = Get-MsvcTool 'link.exe'
    if ($cl -and $link) {
        $mode = 'existing-environment'
    } else {
        $programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
        $vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (-not (Test-Path -LiteralPath $vswhere)) {
            throw "Visual Studio installation discovery failed: vswhere.exe missing at $vswhere; cl.exe/link.exe are not both available in the existing environment."
        }
        $vsResult = Invoke-NativeCaptured -File $vswhere -Arguments @('-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath')
        $vsOutput = $vsResult.Output
        $vsExitCode = $vsResult.ExitCode
        if ($vsExitCode -ne 0) {
            throw "Visual Studio installation discovery failed: vswhere.exe returned exit code $vsExitCode."
        }
        $installation = (($vsOutput | ForEach-Object { [string]$_ }) | Select-Object -First 1).Trim()
        if (-not $installation) {
            throw 'Visual Studio Build Tools missing: vswhere found no x64 C++ tool installation.'
        }

        $devShell = Join-Path $installation 'Common7\Tools\Launch-VsDevShell.ps1'
        $vcvars64 = Join-Path $installation 'VC\Auxiliary\Build\vcvars64.bat'
        if (Test-Path -LiteralPath $devShell) {
            try {
                $devShellOutput = @(& $devShell -Arch amd64 -HostArch amd64 -SkipAutomaticLocation 2>&1)
                $cl = Get-MsvcTool 'cl.exe'
                $link = Get-MsvcTool 'link.exe'
                if ($cl -and $link) {
                    $mode = 'Launch-VsDevShell'
                } else {
                    $devShellDiagnostic = Get-BoundedDiagnostic $devShellOutput
                    if (-not $devShellDiagnostic) { $devShellDiagnostic = 'Developer Shell returned without resolving both cl.exe and link.exe.' }
                }
            } catch {
                $devShellDiagnostic = Get-BoundedDiagnostic @($_.Exception.Message)
            }
        } else {
            $devShellDiagnostic = "Developer Shell script missing at $devShell."
        }

        if (-not $mode) {
            if (-not (Test-Path -LiteralPath $vcvars64)) {
                throw "Developer Shell failed ($devShellDiagnostic); vcvars64.bat missing at $vcvars64."
            }

            $wrapperPath = Join-Path ([IO.Path]::GetTempPath()) "emutrim-et22-vcvars-$([guid]::NewGuid().ToString('N')).cmd"
            $vcvarsKey = "EMUTRIM_ET22_VCVARS_$([guid]::NewGuid().ToString('N'))"
            $wrapper = '@echo off' + [Environment]::NewLine +
                ('call "%' + $vcvarsKey + '%" >nul') + [Environment]::NewLine +
                'if errorlevel 1 exit /b %errorlevel%' + [Environment]::NewLine +
                'set' + [Environment]::NewLine
            $vcvarsOutput = @()
            $vcvarsExitCode = $null
            try {
                [IO.File]::WriteAllText($wrapperPath, $wrapper, [Text.Encoding]::ASCII)
                [Environment]::SetEnvironmentVariable($vcvarsKey, $vcvars64, 'Process')
                $cmdArgument = '"' + $wrapperPath + '"'
                $vcvarsResult = Invoke-NativeCaptured -File $env:ComSpec -Arguments @('/d', '/c', $cmdArgument)
                $vcvarsOutput = $vcvarsResult.Output
                $vcvarsExitCode = $vcvarsResult.ExitCode
            } catch {
                $devShellDiagnostic = Get-BoundedDiagnostic @($devShellDiagnostic, $_.Exception.Message)
            } finally {
                [Environment]::SetEnvironmentVariable($vcvarsKey, $null, 'Process')
                if (Test-Path -LiteralPath $wrapperPath) { Remove-Item -LiteralPath $wrapperPath -Force -ErrorAction SilentlyContinue }
            }

            if ($null -eq $vcvarsExitCode) {
                throw "Developer Shell failed ($devShellDiagnostic); vcvars64 wrapper could not run."
            }
            if ($vcvarsExitCode -ne 0) {
                throw "Developer Shell failed ($devShellDiagnostic); vcvars64.bat returned exit code $vcvarsExitCode."
            }

            foreach ($line in $vcvarsOutput) {
                $entry = [string]$line
                if (-not $entry -or $entry.StartsWith('=')) { continue }
                $separator = $entry.IndexOf('=')
                if ($separator -le 0) { continue }
                $name = $entry.Substring(0, $separator)
                if ($name -ieq $vcvarsKey -or $name -match '[\x00-\x1F=]') { continue }
                [Environment]::SetEnvironmentVariable($name, $entry.Substring($separator + 1), 'Process')
            }

            $cl = Get-MsvcTool 'cl.exe'
            $link = Get-MsvcTool 'link.exe'
            if (-not $cl -or -not $link) {
                throw "Developer Shell failed ($devShellDiagnostic); vcvars64.bat completed but cl.exe/link.exe remain unresolved."
            }
            $mode = 'vcvars64'
        }
    }

    if (-not $cl -or -not $link) {
        throw "MSVC initialization mode $mode did not resolve both cl.exe and link.exe."
    }
    if (-not $installation -and $env:VSINSTALLDIR) { $installation = $env:VSINSTALLDIR }
    if (-not $installation) {
        $programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
        $vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
        if (Test-Path -LiteralPath $vswhere) {
            $vsResult = Invoke-NativeCaptured -File $vswhere -Arguments @('-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath')
            if ($vsResult.ExitCode -eq 0) { $installation = ($vsResult.Output | Select-Object -First 1).Trim() }
        }
    }
    if ($installation) {
        if (-not $devShell) { $devShell = Join-Path $installation 'Common7\Tools\Launch-VsDevShell.ps1' }
        if (-not $vcvars64) {
            $candidate = Join-Path $installation 'VC\Auxiliary\Build\vcvars64.bat'
            if (Test-Path -LiteralPath $candidate) { $vcvars64 = $candidate }
        }
    }

    return [ordered]@{
        installation = $installation
        initialization_mode = $mode
        developer_shell = $devShell
        developer_shell_diagnostic = $devShellDiagnostic
        vcvars64 = $vcvars64
        link = $link.Source
        link_file_version = (Get-Item -LiteralPath $link.Source).VersionInfo.FileVersion
        compiler = $cl.Source
        compiler_file_version = (Get-Item -LiteralPath $cl.Source).VersionInfo.FileVersion
        vscmd_ver = $env:VSCMD_VER
    }
}

try {
    if ($PreflightOnly -and $RunRuntime) { throw 'Choose either -PreflightOnly or -RunRuntime, not both.' }
    if (-not [Environment]::Is64BitOperatingSystem -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
        throw 'ET-22 runtime acceptance requires Windows x86_64 / AMD64.'
    }
    $os = Get-CimInstance Win32_OperatingSystem
    $report.windows = "$($os.Caption), version $($os.Version), build $($os.BuildNumber), $env:PROCESSOR_ARCHITECTURE"

    Push-Location $repo
    try {
        $branchResult = Invoke-NativeCaptured -File 'git' -Arguments @('rev-parse', '--abbrev-ref', 'HEAD')
        if ($branchResult.ExitCode -ne 0) { throw "Git branch query failed ($($branchResult.ExitCode))." }
        $branch = ($branchResult.Output -join "`n").Trim()
        $shaResult = Invoke-NativeCaptured -File 'git' -Arguments @('rev-parse', 'HEAD')
        if ($shaResult.ExitCode -ne 0) { throw "Git SHA query failed ($($shaResult.ExitCode))." }
        $sha = ($shaResult.Output -join "`n").Trim()
        $report.git_sha = $sha
        if ($sha -ne $ExpectedSha) { throw "Wrong Git SHA: expected $ExpectedSha, found $sha." }
        $worktreeDiff = Invoke-NativeCaptured -File 'git' -Arguments @('diff', '--quiet')
        if ($worktreeDiff.ExitCode -gt 1) { throw "Git worktree diff check failed ($($worktreeDiff.ExitCode))." }
        $worktreeDirty = $worktreeDiff.ExitCode -ne 0
        $indexDiff = Invoke-NativeCaptured -File 'git' -Arguments @('diff', '--cached', '--quiet')
        if ($indexDiff.ExitCode -gt 1) { throw "Git index diff check failed ($($indexDiff.ExitCode))." }
        $indexDirty = $indexDiff.ExitCode -ne 0
        if ($worktreeDirty -or $indexDirty) {
            throw 'Tracked worktree/index must be clean. Untracked files are preserved and allowed.'
        }
        if ($branch -ne 'feature/et-22-windows-launch-integration') { throw "Unexpected branch: $branch" }

        $report.msvc = Initialize-MsvcEnvironment

        $env:EMUTRIM_HOME = $ManagedRoot
        $checks = @(
            ,@('cargo', @('fmt', '--check'))
            ,@('cargo', @('test', '--locked'))
            ,@('cargo', @('clippy', '--locked', '--all-targets', '--all-features', '--', '-D', 'warnings'))
            ,@('cargo', @('build', '--release', '--locked'))
            ,@('git', @('diff', '--check'))
        )
        foreach ($check in $checks) {
            Invoke-Checked -File $check[0] -Arguments $check[1] -LogPath (Join-Path $evidenceRoot (($check[1][0] -replace '[^a-zA-Z0-9-]', '-') + '.log')) | Out-Null
        }
        if (-not (Test-Path -LiteralPath $binary)) { throw "Release binary missing: $binary" }
        $report.binary_sha256 = (Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash

        $lab = Invoke-EmuTrim -Arguments @('managed', 'root') -Name 'managed-root'
        if (-not $lab.Contains($ManagedRoot)) { throw "EmuTrim managed root did not match requested test root: $lab" }

        # Production reservation inspection applies the exact LocalAppData owner/DACL invariant.
        $inventoryText = Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'preflight-devices'
        $inventory = ConvertFrom-EmuTrimJson $inventoryText
        if ($inventory.reservation_error) { throw "LocalAppData/reservation security invariant failed: $($inventory.reservation_error)" }
        $report.local_app_data_security = 'PASS via production reservation inspection'
        $preSetup = [ordered]@{
            managed_status = Invoke-EmuTrim -Arguments @('managed', 'status') -Name 'pre-setup-managed-status'
            external_avds = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('list-avds', '--json') -Name 'pre-setup-avds')
            managed_avds = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('list-avds', '--managed', '--json') -Name 'pre-setup-managed-avds')
            devices = $inventory
        }
        $report.initial_inventory = $preSetup

        $sdkCandidates = @()
        if ($env:ANDROID_SDK_ROOT) { $sdkCandidates += $env:ANDROID_SDK_ROOT }
        if ($env:ANDROID_HOME) { $sdkCandidates += $env:ANDROID_HOME }
        $sdkCandidates += (Join-Path $env:LOCALAPPDATA 'Android\Sdk')
        $sdkCandidates += (Join-Path $ManagedRoot 'managed\sdk')
        $sdk = $sdkCandidates | Where-Object {
            (Test-Path -LiteralPath (Join-Path $_ 'cmdline-tools\latest\bin\sdkmanager.bat')) -or
            (Test-Path -LiteralPath (Join-Path $_ 'cmdline-tools\latest\bin\sdkmanager'))
        } | Select-Object -First 1
        if (-not $sdk) { throw 'Android SDK manager unavailable; expected cmdline-tools\latest\bin\sdkmanager.bat or managed SDK bootstrap.' }
        $report.sdk_root = $sdk
        $adb = Join-Path $sdk 'platform-tools\adb.exe'
        if (Test-Path -LiteralPath $adb) { $report.adb = ((Invoke-NativeCaptured -File $adb -Arguments @('version')).Output -join "`n").Trim() }

        if ($PreflightOnly -or -not $RunRuntime) {
            $report.result = 'PREFLIGHT_ONLY_PASS'
            return
        }

        $report.managed_setup_status = Invoke-EmuTrim -Arguments @('managed', 'setup') -Name 'managed-setup'
        $report.license_status = 'setup succeeded; no automated license acceptance used'
        $statusText = Invoke-EmuTrim -Arguments @('managed', 'status') -Name 'managed-status'
        $report.sdk_root = Join-Path $ManagedRoot 'managed\sdk'
        $sdk = $report.sdk_root
        $emulator = Join-Path $sdk 'emulator\emulator.exe'
        if (-not (Test-Path -LiteralPath $emulator)) { throw "Managed Emulator missing: $emulator" }
        $report.emulator = ((Invoke-NativeCaptured -File $emulator -Arguments @('-version')).Output -join "`n").Trim()
        $managedAdb = Join-Path $sdk 'platform-tools\adb.exe'
        if (-not (Test-Path -LiteralPath $managedAdb)) { throw "Managed ADB missing: $managedAdb" }
        $report.adb = ((Invoke-NativeCaptured -File $managedAdb -Arguments @('version')).Output -join "`n").Trim()
        $accelResult = Invoke-NativeCaptured -File $emulator -Arguments @('-accel-check')
        $accelCode = $accelResult.ExitCode
        $report.acceleration = [ordered]@{ output = ($accelResult.Output -join "`n"); exit_code = $accelCode }
        $accelResult.Output | Set-Content -LiteralPath (Join-Path $evidenceRoot 'accel-check.log') -Encoding utf8
        if ($accelCode -ne 0 -or ($report.acceleration.output -notmatch '(?i)(WHPX|Windows Hypervisor Platform).*(usable|installed|available)')) {
            throw 'Managed Emulator acceleration check did not positively confirm usable WHPX.'
        }

        $adbServer = [System.Net.Sockets.TcpClient]::new()
        $adbServerPresent = $false
        try { $adbServer.Connect('127.0.0.1', 5037); $adbServerPresent = $true } catch { $adbServerPresent = $false }
        finally { $adbServer.Dispose() }
        if (-not $adbServerPresent) {
            $adbStartResult = Invoke-NativeCaptured -File $managedAdb -Arguments @('start-server')
            $adbStartCode = $adbStartResult.ExitCode
            $adbStartResult.Output | Set-Content -LiteralPath (Join-Path $evidenceRoot 'adb-start-server.log') -Encoding utf8
            if ($adbStartCode -ne 0) { throw "Managed ADB server start failed ($adbStartCode)." }
        }

        $runtimeInventory = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'runtime-pre-start-inventory')
        if ($runtimeInventory.reservation_error) { throw "Reservation/security validation failed before launch: $($runtimeInventory.reservation_error)" }
        if (-not $runtimeInventory.adb_available) { throw 'EmuTrim ADB inventory is unavailable; runtime target state is unknown.' }
        $testlabAvds = @($runtimeInventory.testlab_avds)
        if (-not $AvdName) {
            if ($testlabAvds.Count -ne 1) { throw 'Pass -AvdName when managed testlab AVD inventory is not exactly one.' }
            $AvdName = [string]$testlabAvds[0].name
        }
        $testlabCandidates = @($testlabAvds | Where-Object { $_.name -eq $AvdName -and $_.ownership -eq 'managed' })
        if ($testlabCandidates.Count -ne 1) { throw "Expected exactly one managed testlab AVD named $AvdName; found $($testlabCandidates.Count)." }
        $testlabAvd = $testlabCandidates[0]
        if ([string]::IsNullOrWhiteSpace([string]$testlabAvd.config_path)) { throw "Managed testlab AVD $AvdName has no config path." }
        try { $testlabConfigPath = [IO.Path]::GetFullPath([string]$testlabAvd.config_path) }
        catch { throw "Could not normalize managed testlab AVD config path for ${AvdName}: $($_.Exception.Message)" }

        $stateCandidates = @($runtimeInventory.avds | Where-Object {
            $_.name -eq $AvdName -and $_.origin -eq 'managed' -and $_.ownership -eq 'managed'
        })
        if ($stateCandidates.Count -ne 1) { throw "Expected exactly one managed state-bearing AVD named $AvdName; found $($stateCandidates.Count)." }
        $selectedAvd = $stateCandidates[0]
        if ([string]::IsNullOrWhiteSpace([string]$selectedAvd.config_path)) { throw "State-bearing managed AVD $AvdName has no config path." }
        try { $stateConfigPath = [IO.Path]::GetFullPath([string]$selectedAvd.config_path) }
        catch { throw "Could not normalize state-bearing AVD config path for ${AvdName}: $($_.Exception.Message)" }
        if (-not [string]::Equals($testlabConfigPath, $stateConfigPath, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Managed testlab and state-bearing AVD config paths differ for $AvdName."
        }
        if (-not [string]::IsNullOrWhiteSpace([string]$testlabAvd.api) -and
            -not [string]::IsNullOrWhiteSpace([string]$selectedAvd.api) -and
            [string]$testlabAvd.api -ne [string]$selectedAvd.api) {
            throw "Managed testlab and state-bearing AVD API metadata differ for $AvdName."
        }
        $external = @(ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('list-avds', '--json') -Name 'all-avds'))
        if ($external.name -contains $AvdName) { throw "AVD name is ambiguous with external inventory: $AvdName" }
        if ($selectedAvd.state -ne 'stopped') { throw "Selected managed AVD state is not positively stopped: $($selectedAvd.state)" }
        $imageLine = (Get-Content -LiteralPath $selectedAvd.config_path | Where-Object { $_ -match '^image\.sysdir\.1=' } | Select-Object -First 1)
        if (-not $imageLine) { throw 'Managed AVD config has no image.sysdir.1; image identity unknown.' }
        $report.avd = [ordered]@{
            name = $selectedAvd.name
            api = $selectedAvd.api
            abi = ((($imageLine -split '=',2)[1] -replace '\\','/') -split '/')[-1]
            image = ($imageLine -split '=',2)[1]
            config_path = $selectedAvd.config_path
            state = $selectedAvd.state
        }

        $report.inventory_before = [ordered]@{
            devices = $inventory
            external_avds = $external
            managed_avds = $testlabAvds
            managed_status = $statusText
            adb_version = $report.adb
            emulator_version = $report.emulator
            windows = $report.windows
        }
        $report.inventory_before = $runtimeInventory
        $inventory = $runtimeInventory
        $physical = @($inventory.targets | Where-Object { $_.identity -eq 'physical' -and $_.state -in @('device','offline','unauthorized') })
        if ($physical.Count -gt 0) { throw 'Physical ADB target present; runtime mutation refused. Disconnect it before acceptance.' }
        if ($inventory.targets | Where-Object identity -in @('unknown') ) { throw 'Unknown ADB target present; runtime mutation refused.' }
        if ($report.avd.state -eq 'running') { throw 'Selected managed AVD is already running; script will not adopt it.' }
        if (-not (Test-Path -LiteralPath $managedAdb)) { throw "Managed ADB missing: $managedAdb" }
        if ($report.adb -notmatch 'Android Debug Bridge version') { $report.adb = ((Invoke-NativeCaptured -File $adb -Arguments @('version')).Output -join "`n").Trim() }
        $devicesResult = Invoke-NativeCaptured -File $managedAdb -Arguments @('devices')
        if ($devicesResult.ExitCode -ne 0) { throw "Managed ADB server/device query failed ($($devicesResult.ExitCode))." }
        $devices = $devicesResult.Output -join "`n"
        if ($devices -match '(?m)^emulator-\d+\s+device\s*$') { throw 'An emulator transport is already online; runtime mutation refused.' }

        $startOutput = Invoke-EmuTrim -Arguments @('start', $AvdName, '--managed', '--headless', '--no-slim', '--timings') -Name 'start'
        $started = $true
        $report.start_cli_exited = $true
        $report.start_output = $startOutput
        $report.console_authentication = 'PASS via production start verification of exact console identity'
        $serialMatch = [regex]::Match($startOutput, '(?m)emulator-(\d+)')
        if (-not $serialMatch.Success) { throw 'Start output did not contain exact emulator serial; refusing further actions.' }
        $serial = $serialMatch.Value
        $report.serial = $serial

        $port = [int]$serialMatch.Groups[1].Value
        $postStartInventory = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'post-start-devices')
        if ($postStartInventory.reservation_error) { throw "Post-start reservation validation failed: $($postStartInventory.reservation_error)" }
        $observedReservation = @($postStartInventory.reservations | Where-Object console_port -eq $port)
        if ($observedReservation.Count -ne 1 -or $observedReservation[0].state -ne 'verified-active') { throw 'Post-start inventory did not show exactly one VERIFIED_ACTIVE reservation.' }
        $report.reservation_inventory = $observedReservation[0]
        $authority = Join-Path $env:LOCALAPPDATA 'EmuTrim\reservations-v1'
        $recordPath = Join-Path $authority ("{0}.lock" -f $port)
        if (-not (Test-Path -LiteralPath $recordPath -PathType Leaf)) { throw "Exact durable reservation record is missing: $recordPath" }
        try {
            $record = Get-Content -LiteralPath $recordPath -Raw | ConvertFrom-Json
        } catch {
            throw "Exact durable reservation record is unreadable or malformed: $recordPath"
        }
        if ($record.port -ne $port -or $record.serial -cne $serial -or $record.avd.name -cne $AvdName) {
            throw 'Durable reservation identity does not match selected console port, serial, or AVD name.'
        }
        if ($record.state -cne 'VERIFIED_ACTIVE' -or [string]::IsNullOrEmpty([string]$record.windows_job.generation) -or $null -eq $record.windows_job.process_id -or [uint32]$record.windows_job.process_id -eq 0 -or $null -eq $record.windows_job.process_creation_ticks -or [uint64]$record.windows_job.process_creation_ticks -eq 0) {
            throw 'Durable reservation lacks VERIFIED_ACTIVE state or complete Windows Job/process identity.'
        }
        $report.reservation_record_path = $recordPath
        $expectedAvdPath = ConvertTo-ComparableLocalWindowsPath (Split-Path $selectedAvd.config_path -Parent)
        $recordedAvdPath = ConvertTo-ComparableLocalWindowsPath ([string]$record.avd.path)
        if (-not [string]::Equals($recordedAvdPath, $expectedAvdPath, [StringComparison]::OrdinalIgnoreCase)) { throw 'Durable reservation AVD path does not match selected managed AVD.' }
        $report.reservation = $record

        $jobSource = @'
using System;
using System.Runtime.InteropServices;
public static class Et22JobProbe {
  [StructLayout(LayoutKind.Sequential)] public struct Accounting { public long TotalUserTime; public long TotalKernelTime; public long ThisPeriodTotalUserTime; public long ThisPeriodTotalKernelTime; public uint TotalPageFaultCount; public uint TotalProcesses; public uint ActiveProcesses; public uint TotalTerminatedProcesses; }
  [StructLayout(LayoutKind.Sequential)] public struct FileTime { public uint Low; public uint High; }
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] public static extern IntPtr OpenJobObject(uint access, bool inherit, string name);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool QueryInformationJobObject(IntPtr job, int infoClass, out Accounting info, uint length, IntPtr returned);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
  [DllImport("kernel32.dll", SetLastError=true)] private static extern bool GetProcessTimes(IntPtr process, out FileTime creation, out FileTime exit, out FileTime kernel, out FileTime user);
  [DllImport("kernel32.dll")] public static extern bool CloseHandle(IntPtr handle);
  public static bool TryGetCreationTicks(IntPtr process, out ulong ticks, out int error) {
    ticks = 0;
    error = 0;
    FileTime creation, exit, kernel, user;
    if (!GetProcessTimes(process, out creation, out exit, out kernel, out user)) {
      error = Marshal.GetLastWin32Error();
      return false;
    }
    ticks = ((ulong)creation.High << 32) | creation.Low;
    return true;
  }
}
'@
        Add-Type -TypeDefinition $jobSource -ErrorAction Stop
        $jobName = "Local\EmuTrim-v1-$($record.windows_job.generation)"
        $job = [Et22JobProbe]::OpenJobObject(0x0004, $false, $jobName)
        if ($job -eq [IntPtr]::Zero) { throw "Exact persistent Job did not reopen (Win32 $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))." }
        try {
            $account = [Et22JobProbe+Accounting]::new()
            if (-not [Et22JobProbe]::QueryInformationJobObject($job, 1, [ref]$account, [Runtime.InteropServices.Marshal]::SizeOf($account), [IntPtr]::Zero)) { throw 'Exact Job accounting query failed.' }
            $report.job_active_processes = [uint32]$account.ActiveProcesses
            if ($account.ActiveProcesses -eq 0) { throw 'Exact Job has no active members immediately after start.' }
            $pids = @(Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,CreationDate)
            $recordedLauncherPid = [uint32]$record.windows_job.process_id
            $launcherHandle = [Et22JobProbe]::OpenProcess(0x1000, $false, $recordedLauncherPid)
            if ($launcherHandle -eq [IntPtr]::Zero) {
                $openError = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
                if ($openError -ne 87) { throw "Could not open recorded launcher PID $recordedLauncherPid (Win32 $openError)." }
                $report.launch_process = [ordered]@{ state='exited'; pid=$record.windows_job.process_id; creation_ticks=$record.windows_job.process_creation_ticks }
                $launcherProcess = $null
            } else {
                try {
                    $actualCreationTicks = [uint64]0
                    $timeError = 0
                    if (-not [Et22JobProbe]::TryGetCreationTicks($launcherHandle, [ref]$actualCreationTicks, [ref]$timeError)) { throw "GetProcessTimes failed for recorded launcher PID $recordedLauncherPid (Win32 $timeError)." }
                    if ($actualCreationTicks -ne [uint64]$record.windows_job.process_creation_ticks) {
                        $launcherProcess = $pids | Where-Object ProcessId -eq $recordedLauncherPid | Select-Object -First 1
                        $currentMember = $false
                        if (-not [Et22JobProbe]::IsProcessInJob($launcherHandle, $job, [ref]$currentMember)) { throw "Job membership query failed for reused launcher PID $recordedLauncherPid." }
                        $launcherImage = $null
                        $launcherExecutable = $null
                        $launcherCommandLine = $null
                        $launcherCimCreation = $null
                        if ($launcherProcess) {
                            $launcherImage = $launcherProcess.Name
                            $launcherExecutable = $launcherProcess.ExecutablePath
                            $launcherCommandLine = $launcherProcess.CommandLine
                            $launcherCimCreation = [string]$launcherProcess.CreationDate
                        }
                        $report.launch_process = [ordered]@{
                            state = 'pid_reused'
                            pid = $recordedLauncherPid
                            expected_creation_ticks = [uint64]$record.windows_job.process_creation_ticks
                            actual_creation_ticks = $actualCreationTicks
                            image = $launcherImage
                            executable = $launcherExecutable
                            command_line = $launcherCommandLine
                            cim_creation = $launcherCimCreation
                            exact_job_member = $currentMember
                        }
                        throw 'Recorded launcher PID is live with different Win32 GetProcessTimes creation ticks.'
                    }
                    $report.launch_process = [ordered]@{ state='live'; pid=$recordedLauncherPid; creation_ticks=$actualCreationTicks }
                    $launcherProcess = $pids | Where-Object ProcessId -eq $recordedLauncherPid | Select-Object -First 1
                } finally { [void][Et22JobProbe]::CloseHandle($launcherHandle) }
            }
            $relatedIds = [System.Collections.Generic.HashSet[int]]::new()
            if ($launcherProcess) { [void]$relatedIds.Add([int]$record.windows_job.process_id) }
            foreach ($proc in $pids) {
                if ($proc.Name -match '(?i)qemu' -and $proc.CommandLine -match [regex]::Escape($AvdName)) {
                    [void]$relatedIds.Add([int]$proc.ProcessId)
                }
            }
            $changed = $true
            while ($changed) {
                $changed = $false
                foreach ($proc in $pids) {
                    if ($relatedIds.Contains([int]$proc.ParentProcessId) -and $relatedIds.Add([int]$proc.ProcessId)) { $changed = $true }
                }
            }
            $listener = @(Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique)
            if ($listener.Count -ne 1) { throw "Expected exactly one console listener owner for port $port; found $($listener.Count)." }
            [void]$relatedIds.Add([int]$listener[0])
            $related = @($pids | Where-Object { $relatedIds.Contains([int]$_.ProcessId) })
            $topology = foreach ($proc in $related) {
                $handle = [Et22JobProbe]::OpenProcess(0x1000, $false, [uint32]$proc.ProcessId)
                if ($handle -eq [IntPtr]::Zero) {
                    $openError = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
                    throw "Could not open related process PID $($proc.ProcessId) for identity/topology (Win32 $openError)."
                }
                try {
                    $creationTicks = [uint64]0
                    $timeError = 0
                    if (-not [Et22JobProbe]::TryGetCreationTicks($handle, [ref]$creationTicks, [ref]$timeError)) { throw "GetProcessTimes failed for related process PID $($proc.ProcessId) (Win32 $timeError)." }
                    $member = $false
                    if (-not [Et22JobProbe]::IsProcessInJob($handle, $job, [ref]$member)) { throw "Job membership query failed for PID $($proc.ProcessId)." }
                    [pscustomobject]@{ pid=$proc.ProcessId; parent_pid=$proc.ParentProcessId; image=$proc.Name; executable=$proc.ExecutablePath; command_line=$proc.CommandLine; creation=$proc.CreationDate; creation_ticks=$creationTicks; exact_job_member=$member }
                } finally { [void][Et22JobProbe]::CloseHandle($handle) }
            }
            $report.process_topology = @($topology)
            $launchIdentity = $topology | Where-Object pid -eq $record.windows_job.process_id | Select-Object -First 1
            $consoleIdentity = $topology | Where-Object pid -eq $listener[0] | Select-Object -First 1
            if ($launcherProcess -and (-not $launchIdentity -or [uint64]$launchIdentity.creation_ticks -ne [uint64]$record.windows_job.process_creation_ticks)) { throw 'Recorded launcher identity changed during topology capture.' }
            if ($launcherProcess -and (-not $launchIdentity -or -not $launchIdentity.exact_job_member)) { throw 'Live recorded launcher is not a member of exact Job.' }
            if (-not $consoleIdentity -or -not $consoleIdentity.exact_job_member) { throw 'Console listener owner is not a member of exact Job.' }
            if (-not ($topology | Where-Object { $_.image -match '(?i)qemu' -and $_.exact_job_member })) { throw 'No positively identified QEMU process inside exact Job.' }
            if ($topology | Where-Object { $_.exact_job_member -ne $true }) { throw 'A related launch descendant is outside exact Job.' }
            $report.console_owner_pid = [int]$listener[0]
            $report.console_owner_creation_ticks = [uint64]$consoleIdentity.creation_ticks
            $report.qemu_pid = [int](($topology | Where-Object { $_.image -match '(?i)qemu' -and $_.exact_job_member } | Select-Object -First 1).pid)
            $self = [Et22JobProbe]::OpenProcess(0x1000, $false, [uint32]$PID)
            if ($self -eq [IntPtr]::Zero) { throw 'Could not open unrelated PowerShell process for negative Job membership control.' }
            try {
                $unrelatedMember = $false
                if (-not [Et22JobProbe]::IsProcessInJob($self, $job, [ref]$unrelatedMember)) { throw 'Unrelated-process Job membership query failed.' }
                if ($unrelatedMember) { throw 'Unrelated PowerShell process is a member of launch Job.' }
            } finally { [void][Et22JobProbe]::CloseHandle($self) }
        } finally { [void][Et22JobProbe]::CloseHandle($job) }

        $report.status_output = Invoke-EmuTrim -Arguments @('status', $serial, '--json') -Name 'status'
        $statusData = ConvertFrom-EmuTrimJson $report.status_output
        if ($statusData.serial -ne $serial -or $statusData.avd_name -ne $AvdName -or $statusData.identity -ne 'emulator' -or $statusData.ownership -ne 'managed' -or $statusData.boot_completed -ne $true) {
            throw 'Exact serial status did not prove managed AVD identity and boot completion.'
        }
        $listenerAfterAuth = @(Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique)
        if ($listenerAfterAuth.Count -ne 1 -or [int]$listenerAfterAuth[0] -ne $report.console_owner_pid) { throw 'Console listener owner changed during status authentication.' }
        $listenerHandle = [Et22JobProbe]::OpenProcess(0x1000, $false, [uint32]$listenerAfterAuth[0])
        if ($listenerHandle -eq [IntPtr]::Zero) { throw "Could not reopen console listener PID $($listenerAfterAuth[0]) after status (Win32 $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))." }
        try {
            $listenerTicks = [uint64]0
            $timeError = 0
            if (-not [Et22JobProbe]::TryGetCreationTicks($listenerHandle, [ref]$listenerTicks, [ref]$timeError)) { throw "GetProcessTimes failed for console listener after status (Win32 $timeError)." }
            if ($listenerTicks -ne [uint64]$report.console_owner_creation_ticks) { throw 'Console listener PID was reused during status authentication.' }
        } finally { [void][Et22JobProbe]::CloseHandle($listenerHandle) }
        $report.stop_output = Invoke-EmuTrim -Arguments @('stop', $serial) -Name 'stop'
        $after = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'post-stop-devices')
        $report.inventory_after = $after
        if (-not $after.adb_available) { throw 'ADB observation unavailable after stop; serial disappearance is unknown.' }
        if ($after.targets | Where-Object serial -eq $serial) { throw 'Exact ADB serial remains after stop.' }
        if (Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue) { throw "Console listener remains on port $port after stop." }
        $stillAlive = @()
        foreach ($captured in $report.process_topology) {
            $capturedPid = [uint32]$captured.pid
            $capturedTicks = [uint64]$captured.creation_ticks
            $handle = [Et22JobProbe]::OpenProcess(0x1000, $false, $capturedPid)
            if ($handle -eq [IntPtr]::Zero) {
                $openError = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
                if ($openError -eq 87) { continue }
                throw "Could not observe captured process PID $capturedPid after stop (Win32 $openError)."
            }
            try {
                $actualTicks = [uint64]0
                $timeError = 0
                if (-not [Et22JobProbe]::TryGetCreationTicks($handle, [ref]$actualTicks, [ref]$timeError)) { throw "GetProcessTimes failed for captured PID $capturedPid after stop (Win32 $timeError)." }
                if ($actualTicks -eq $capturedTicks) { $stillAlive += $capturedPid }
            } finally { [void][Et22JobProbe]::CloseHandle($handle) }
        }
        if ($stillAlive.Count -gt 0) { throw "Owned process(es) remain after stop: $($stillAlive -join ', ')." }
        $job = [Et22JobProbe]::OpenJobObject(0x0004, $false, $jobName)
        if ($job -eq [IntPtr]::Zero) {
            $openError = [Runtime.InteropServices.Marshal]::GetLastWin32Error()
            if ($openError -ne 2) { throw "Exact Job open failed after stop with Win32 error $openError; quiescence unknown." }
            $report.job_quiescence = 'exact named Job absent after stop (record retained for review)'
        } else {
            try {
                $account = [Et22JobProbe+Accounting]::new()
                if (-not [Et22JobProbe]::QueryInformationJobObject($job, 1, [ref]$account, [Runtime.InteropServices.Marshal]::SizeOf($account), [IntPtr]::Zero)) { throw 'Post-stop exact Job accounting query failed.' }
                $report.job_quiescence = "active_processes=$($account.ActiveProcesses)"
                if ($account.ActiveProcesses -ne 0) { throw 'Exact Job still has active processes after stop.' }
            } finally { [void][Et22JobProbe]::CloseHandle($job) }
        }
        $report.result = 'RUNTIME_EVIDENCE_CAPTURED_NO_RETIREMENT'
    } finally { Pop-Location }
} catch {
    $report.result = if (-not $RunRuntime) { 'PREFLIGHT_FAILED' } else { 'BLOCKED' }
    $report.errors.Add($_.Exception.Message)
    if ($started -and $report.serial -and -not $report.stop_output) {
        try { $report.stop_output = Invoke-EmuTrim -Arguments @('stop', $report.serial) -Name 'cleanup-stop-after-failure' }
        catch { $report.errors.Add("Exact-serial cleanup stop failed: $($_.Exception.Message)") }
    }
    Write-Host "BLOCKED: $($_.Exception.Message)" -ForegroundColor Red
} finally {
    try { Save-Evidence } catch { Write-Warning "Could not save evidence: $($_.Exception.Message)" }
}

if ($report.result -in @('BLOCKED','PREFLIGHT_FAILED')) { exit 1 }
