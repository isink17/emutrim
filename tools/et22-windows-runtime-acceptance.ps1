[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[0-9a-f]{40}$')]
    [string] $ExpectedSha,

    [string] $ManagedRoot = (Join-Path $env:USERPROFILE '.emutrim-testlab'),
    [string] $AvdName,
    [int] $ReservationPort,
    [string] $ReservationSha256,
    [switch] $PreflightOnly,
    [switch] $RunRuntime,
    [switch] $RunReuseRuntime
)

$ErrorActionPreference = 'Stop'
$syntheticOnly = $env:ET22_SYNTHETIC_TESTS -eq '1'
$script:attemptId = [guid]::NewGuid().ToString('N')
$script:mode = if ($syntheticOnly) { 'synthetic' } elseif ($PreflightOnly) { 'preflight' } elseif ($RunReuseRuntime) { 'reuse-runtime' } elseif ($RunRuntime) { 'runtime' } else { 'inspection' }
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$report = $null
function Get-PostStopProcessClassification {
    param([uint32] $ExpectedPid, [uint64] $ExpectedCreationTicks, $Observation)
    if ($null -eq $Observation -or $null -eq $Observation.ok) { return 'malformed_native_json' }
    if (-not $Observation.ok) {
        if ($Observation.stage -eq 'OpenProcess' -and $null -ne $Observation.win32_error -and [uint32]$Observation.win32_error -eq 87) { return 'absent' }
        return 'observation_error'
    }
    if ($null -eq $Observation.pid -or $null -eq $Observation.creation_ticks -or $null -eq $Observation.state) { return 'malformed_native_json' }
    if ([uint32]$Observation.pid -ne $ExpectedPid -or [uint64]$Observation.creation_ticks -eq 0) { return 'malformed_native_json' }
    if ([uint64]$Observation.creation_ticks -ne $ExpectedCreationTicks) { return 'pid_reused' }
    switch ([string]$Observation.state) {
        'running' { return 'EXACT_OWNED_PROCESS_STILL_RUNNING_AFTER_RETIREMENT' }
        'exited' { return 'exited_object_still_observable' }
        default { return 'malformed_native_json' }
    }
}
$binary = Join-Path $repo 'target\release\emutrim.exe'
$evidenceRoot = Join-Path (Join-Path $ManagedRoot 'evidence') "$script:mode-$ExpectedSha-$script:attemptId"
if (Test-Path -LiteralPath $evidenceRoot) { throw "Unique evidence path already exists: $evidenceRoot" }
$null = New-Item -ItemType Directory -Path $evidenceRoot
$started = $false
$cleanupAuthorized = $false
$script:activeLogPrefix = ''
$report = [ordered]@{
    schema = 1
    started_utc = [DateTime]::UtcNow.ToString('o')
    git_sha = $null
    binary_sha256 = $null
    windows = $null
    msvc = $null
    local_app_data_security = 'not_checked'
    job_probe = 'not_checked'
    probe_source_path = $null
    probe_executable_path = $null
    probe_executable_sha256 = $null
    probe_executable_length = $null
    probe_compile_command = $null
    probe_compile_output = @()
    probe_process_pid = $null
    probe_creation_ticks = $null
    managed_root = $ManagedRoot
    sdk_root = $null
    initial_inventory = $null
    preflight_target_inventory = $null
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
    reuse_cycles = @()
    starting_pair_authorities = @()
    current_starting_authority = $null
    launch_process = $null
    job_active_processes = $null
    process_topology = @()
    post_stop_process_observations = @()
    topology_observation_attempts = @()
    job_active_processes_after_topology = $null
    negative_control = $null
    console_owner_pid = $null
    console_owner_creation_ticks = $null
    qemu_pid = $null
    status_output = $null
    stop_output = $null
    inventory_after = $null
    job_quiescence = 'not_checked'
    result = 'preflight_incomplete'
    errors = [System.Collections.Generic.List[string]]::new()
    evidence_mode = $script:mode
    attempt_id = $script:attemptId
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
    $log = Join-Path $evidenceRoot "$($script:activeLogPrefix)$Name.log"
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
    $json = $report | ConvertTo-Json -Depth 12
    $archivePair = 'unselected'
    if ($report.reuse_cycles.Count -gt 0) { $archivePair = [string]$report.reuse_cycles[0].console_port }
    elseif ($report.serial -match '^emulator-(\d+)$') { $archivePair = $Matches[1] }
    $archivePrefix = "et22-$script:mode-$ExpectedSha-$archivePair-$script:attemptId"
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
        'The harness never directly edits reservation records. On Windows, an authenticated production stop may retire the exact matching reservation.'
    )
    if ($RunReuseRuntime) {
        foreach ($cycle in $report.reuse_cycles) {
            $lines += "- Cycle $($cycle.cycle): pair $($cycle.console_port)/$($cycle.adb_port), generation $($cycle.job_generation), post-stop $($cycle.post_stop_record.state)"
        }
        if ($report.reuse_cycles.Count -eq 2) { $lines += "- Reuse generation inequality: $($report.reuse_cycles[1].job_generation) != $($report.reuse_cycles[0].job_generation)" }
        $lines += '- The harness did not sample transient RESERVED; proof is RETIRED generation A before cycle 2 and VERIFIED_ACTIVE generation B after successful start, with B different from A.'
    }
    Write-CreateOnlyEvidence -Path (Join-Path $evidenceRoot "$archivePrefix.json") -Text $json
    Write-CreateOnlyEvidence -Path (Join-Path $evidenceRoot "$archivePrefix.md") -Text ($lines -join "`r`n")
}

function Write-CreateOnlyEvidence {
    param([string] $Path, [string] $Text)
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($Text)
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $stream.Write($bytes, 0, $bytes.Length) } finally { $stream.Dispose() }
}

function Read-ExactReservationRecord {
    param([int] $Port, [string] $Serial, [string] $ExpectedAvdName)
    $path = Join-Path (Join-Path $env:LOCALAPPDATA 'EmuTrim\reservations-v1') "$Port.lock"
    if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Registered reservation file is missing: $path" }
    $record = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json -ErrorAction Stop
    if ([int]$record.port -ne $Port -or [string]$record.serial -cne $Serial) { throw "Reservation identity mismatch for exact pair $Port." }
    if ($ExpectedAvdName -and [string]$record.avd.name -cne $ExpectedAvdName) { throw "Reservation AVD identity mismatch for exact pair $Port." }
    return [pscustomobject]@{ Record=$record; Sha256=(Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash; Path=$path }
}

function Get-ReservationNamespaceSnapshot {
    $root = Join-Path $env:LOCALAPPDATA 'EmuTrim\reservations-v1'
    $manifestPath = Join-Path $root 'manifest.json'
    if (-not (Test-Path -LiteralPath $manifestPath -PathType Leaf)) { throw 'Reservation manifest is missing during failure snapshot.' }
    $snapshot = [ordered]@{manifest_sha256=(Get-FileHash -LiteralPath $manifestPath -Algorithm SHA256).Hash;records=@{}}
    foreach ($port in 5554..5682 | Where-Object { $_ % 2 -eq 0 }) {
        $path = Join-Path $root "$port.lock"
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Reservation record $port.lock is missing during failure snapshot." }
        $record = Get-Content -LiteralPath $path -Raw | ConvertFrom-Json -ErrorAction Stop
        $snapshot.records[[string]$port] = [ordered]@{sha256=(Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash;state=$record.state;serial=$record.serial;windows_job=$record.windows_job}
    }
    return $snapshot
}

function Assert-RetiredRecord {
    param($Read, $ActiveRecord)
    $record = $Read.Record
    if ($record.state -cne 'RETIRED' -or $record.port -ne $ActiveRecord.port -or $record.serial -cne $ActiveRecord.serial -or $record.avd.name -cne $ActiveRecord.avd.name -or $record.avd.path -cne $ActiveRecord.avd.path -or
        $record.windows_job.generation -cne $ActiveRecord.windows_job.generation -or [uint32]$record.windows_job.process_id -ne [uint32]$ActiveRecord.windows_job.process_id -or
        [uint64]$record.windows_job.process_creation_ticks -ne [uint64]$ActiveRecord.windows_job.process_creation_ticks) {
        throw 'Post-stop RETIRED record does not retain the exact active reservation and Job audit identity.'
    }
}

function Test-SameLauncherIdentity($A, $B) {
    return ([uint32]$A.pid -eq [uint32]$B.pid -and [uint64]$A.creation_ticks -eq [uint64]$B.creation_ticks)
}

function Assert-SamePair($Cycle1, $Cycle2) {
    if ([int]$Cycle1.console_port -ne [int]$Cycle2.console_port -or [string]$Cycle1.serial -cne [string]$Cycle2.serial) { throw 'Cycle 2 did not reuse the exact cycle 1 pair.' }
}

function Assert-ModeSelection {
    param([bool] $Preflight, [bool] $Runtime, [bool] $ReuseRuntime)
    if (@($Preflight,$Runtime,$ReuseRuntime | Where-Object { $_ }).Count -gt 1) { throw 'Choose exactly one of -PreflightOnly, -RunRuntime, or -RunReuseRuntime.' }
}

function Assert-NewRuntimeIdentity {
    param([string] $PreviousGeneration, [string] $NewGeneration, $PreviousLauncher, $NewLauncher)
    if ([string]::IsNullOrWhiteSpace($NewGeneration) -or $NewGeneration -ceq $PreviousGeneration) { throw 'Runtime reused a previous Job generation.' }
    if ([uint32]$NewLauncher.pid -eq 0 -or [uint64]$NewLauncher.creation_ticks -eq 0 -or (Test-SameLauncherIdentity $PreviousLauncher $NewLauncher)) { throw 'Runtime reused or failed to establish a new exact launcher identity.' }
}

function Assert-CycleEntry {
    param([int] $CycleIndex, [bool] $CycleOneComplete)
    if ($CycleIndex -eq 2 -and -not $CycleOneComplete) { throw 'Cycle 2 cannot start before cycle 1 completes every acceptance gate.' }
}

function Assert-Throws {
    param([scriptblock] $Action, [string] $ExpectedText)
    try { & $Action; throw 'Synthetic assertion expected an exception.' }
    catch {
        if ($_.Exception.Message -eq 'Synthetic assertion expected an exception.') { throw }
        if ($_.Exception.Message -notlike "*$ExpectedText*") { throw "Synthetic assertion received an unexpected exception: $($_.Exception.Message)" }
    }
}

function Assert-PairLockAvailable {
    param([int] $Port, [string] $Path)
    $observation = Invoke-NativeJobProbe -Arguments @('pair-lock', $Path)
    if ($observation.ok -isnot [bool] -or $observation.ok -ne $true) { throw "Could not establish current pair lock state for $Port at $($observation.stage) (Win32 $($observation.win32_error))." }
    if ($null -eq $observation.locked -or $observation.locked -isnot [bool]) { throw "Pair lock observation for $Port is malformed." }
    if ($observation.locked) { throw "Reservation pair $Port is held by another cooperating process." }
    return $observation
}

function Test-AuthenticatedRetiredPreState {
    param($Record, [string] $Sha256, [string] $AvdPath, $InventoryReservation)
    $historicalSha = '62763468F321AB86D40745D0A08AB6377175CD4417998648509716A21B2E0C03'
    return ($Sha256 -ceq $historicalSha -and [int]$Record.schema_version -eq 1 -and $Record.state -ceq 'RETIRED' -and [int]$Record.port -eq 5574 -and
        [string]$Record.serial -ceq 'emulator-5574' -and [string]$Record.avd.name -ceq 'EmuTrim_Managed' -and
        (ConvertTo-ComparableLocalWindowsPath ([string]$Record.avd.path)) -ieq (ConvertTo-ComparableLocalWindowsPath $AvdPath) -and
        [string]$Record.windows_job.generation -ceq '4657515c0bcf47b6040a9b2ff4c8be51' -and [uint32]$Record.windows_job.process_id -eq 28712 -and [uint64]$Record.windows_job.process_creation_ticks -eq [uint64]134359044710715888 -and
        [int]$InventoryReservation.console_port -eq 5574 -and [int]$InventoryReservation.adb_port -eq 5575 -and
        $InventoryReservation.state -ceq 'retired' -and $InventoryReservation.quarantined -eq $false -and
        [string]$InventoryReservation.avd_name -ceq 'EmuTrim_Managed' -and
        (ConvertTo-ComparableLocalWindowsPath ([string]$InventoryReservation.avd_path)) -ieq (ConvertTo-ComparableLocalWindowsPath $AvdPath))
}

function Assert-NamespaceDiff($Before, $After, [int] $SelectedPort, $ExpectedRetired) {
    if ($Before.manifest -cne $After.manifest) { throw 'Reservation manifest changed during runtime.' }
    foreach ($key in $Before.records.Keys) {
        if ([int]$key -ne $SelectedPort -and $Before.records[$key].sha256 -cne $After.records[$key].sha256) { throw "Unselected reservation record changed: $key.lock" }
    }
    $final = $After.records[[string]$SelectedPort]
    $expected = $ExpectedRetired.Record
    if ($final.state -cne 'RETIRED' -or $final.sha256 -cne $ExpectedRetired.Sha256 -or $final.serial -cne $expected.serial -or $final.avd_name -cne $expected.avd.name -or $final.avd_path -cne $expected.avd.path -or
        $final.windows_job.generation -cne $expected.windows_job.generation -or [uint32]$final.windows_job.process_id -ne [uint32]$expected.windows_job.process_id -or
        [uint64]$final.windows_job.process_creation_ticks -ne [uint64]$expected.windows_job.process_creation_ticks) { throw 'Final selected pair does not retain the exact cycle 2 RETIRED audit identity.' }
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

function Invoke-NativeJobProbe {
    param([Parameter(Mandatory = $true)][string[]] $Arguments)
    $result = Invoke-NativeCaptured -File $script:probeExecutablePath -Arguments $Arguments
    if ($result.ExitCode -ne 0) { throw "Native Job probe failed ($($result.ExitCode)): $($result.Output -join ' ')" }
    if ($result.Output.Count -ne 1) { throw "Native Job probe returned $($result.Output.Count) lines; expected one JSON object." }
    try { $observation = $result.Output[0] | ConvertFrom-Json -ErrorAction Stop }
    catch { throw "Native Job probe returned malformed JSON: $($result.Output -join ' ')" }
    if ($observation.ok -isnot [bool]) { throw 'Native Job probe JSON has no Boolean ok field.' }
    return $observation
}

function Initialize-JobProbe {
    $evidenceFull = [IO.Path]::GetFullPath($evidenceRoot).TrimEnd('\')
    $basePath = Join-Path $evidenceFull "et22-job-probe-$ExpectedSha-$script:attemptId"
    $script:probeSourcePath = [IO.Path]::GetFullPath("$basePath.c")
    $objectPath = [IO.Path]::GetFullPath("$basePath.obj")
    $script:probeExecutablePath = [IO.Path]::GetFullPath("$basePath.exe")
    $evidencePrefix = $evidenceFull + '\'
    foreach ($path in @($script:probeSourcePath, $objectPath, $script:probeExecutablePath)) {
        if (-not $path.StartsWith($evidencePrefix, [StringComparison]::OrdinalIgnoreCase) -or [IO.Path]::GetDirectoryName($path) -ine $evidenceFull) { throw "Native probe path escapes evidence root: $path" }
        $systemTemp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
        if ($path.StartsWith($systemTemp, [StringComparison]::OrdinalIgnoreCase)) { throw "Native probe path is beneath system Temp: $path" }
        if (Test-Path -LiteralPath $path) { throw "Unique native probe artifact already exists: $path" }
    }
    $source = @'
#define _WIN32_WINNT 0x0601
#include <windows.h>
#include <stdio.h>
#include <stdint.h>
#include <wchar.h>
#include <stdlib.h>
static int invalid(void) { fwprintf(stderr, L"invalid arguments\n"); return 2; }
static int process_observation(DWORD pid) {
    HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid);
    if (!process) { printf("{\"ok\":false,\"stage\":\"OpenProcess\",\"win32_error\":%lu}\n", GetLastError()); return 0; }
    FILETIME creation, exited, kernel, user;
    if (!GetProcessTimes(process, &creation, &exited, &kernel, &user)) { DWORD e=GetLastError(); CloseHandle(process); printf("{\"ok\":false,\"stage\":\"GetProcessTimes\",\"win32_error\":%lu}\n", e); return 0; }
    ULARGE_INTEGER ticks; ticks.LowPart=creation.dwLowDateTime; ticks.HighPart=creation.dwHighDateTime;
    DWORD wait=WaitForSingleObject(process,0);
    if (wait==WAIT_FAILED) { DWORD e=GetLastError(); CloseHandle(process); printf("{\"ok\":false,\"stage\":\"WaitForSingleObject\",\"win32_error\":%lu}\n",e); return 0; }
    if (wait!=WAIT_TIMEOUT && wait!=WAIT_OBJECT_0) { CloseHandle(process); printf("{\"ok\":false,\"stage\":\"WaitForSingleObject\",\"wait_result\":%lu}\n",wait); return 0; }
    if (wait==WAIT_OBJECT_0) {
        DWORD exit_code=0;
        if (!GetExitCodeProcess(process,&exit_code)) { DWORD e=GetLastError(); CloseHandle(process); printf("{\"ok\":false,\"stage\":\"GetExitCodeProcess\",\"win32_error\":%lu}\n",e); return 0; }
        CloseHandle(process);
        printf("{\"ok\":true,\"pid\":%lu,\"creation_ticks\":\"%llu\",\"state\":\"exited\",\"exit_code\":%lu}\n",pid,(unsigned long long)ticks.QuadPart,exit_code); return 0;
    }
    CloseHandle(process);
    printf("{\"ok\":true,\"pid\":%lu,\"creation_ticks\":\"%llu\",\"state\":\"running\"}\n",pid,(unsigned long long)ticks.QuadPart); return 0;
}
static int pair_lock_observation(const wchar_t *path) {
    // Must match RESERVATION_LOCK_OFFSET in src/reservation/acquisition_windows.rs.
    const DWORD RESERVATION_LOCK_OFFSET=16*1024;
    const DWORD RESERVATION_LOCK_LENGTH=1;
    HANDLE file=CreateFileW(path,GENERIC_READ|GENERIC_WRITE,FILE_SHARE_READ|FILE_SHARE_WRITE|FILE_SHARE_DELETE,NULL,OPEN_EXISTING,FILE_FLAG_OPEN_REPARSE_POINT,NULL);
    if (file==INVALID_HANDLE_VALUE) { DWORD e=GetLastError(); printf("{\"ok\":false,\"stage\":\"CreateFileW\",\"win32_error\":%lu}\n",e); return 0; }
    OVERLAPPED overlapped={0};
    overlapped.Offset=RESERVATION_LOCK_OFFSET;
    if (!LockFileEx(file,LOCKFILE_FAIL_IMMEDIATELY|LOCKFILE_EXCLUSIVE_LOCK,0,RESERVATION_LOCK_LENGTH,0,&overlapped)) {
        DWORD e=GetLastError(); CloseHandle(file);
        if (e==ERROR_LOCK_VIOLATION) { printf("{\"ok\":true,\"locked\":true}\n"); return 0; }
        printf("{\"ok\":false,\"stage\":\"LockFileEx\",\"win32_error\":%lu}\n",e); return 0;
    }
    if (!UnlockFileEx(file,0,RESERVATION_LOCK_LENGTH,0,&overlapped)) { DWORD e=GetLastError(); CloseHandle(file); printf("{\"ok\":false,\"stage\":\"UnlockFileEx\",\"win32_error\":%lu}\n",e); return 0; }
    CloseHandle(file); printf("{\"ok\":true,\"locked\":false}\n"); return 0;
}
static int parse_pid(const wchar_t *text, DWORD *pid) {
    wchar_t *end=NULL; unsigned long value;
    if (!text || !*text || *text==L'-') return 0;
    value=wcstoul(text,&end,10); if (!end || *end || value==0 || value>MAXDWORD) return 0; *pid=(DWORD)value; return 1;
}
static int valid_generation(const wchar_t *s) {
    if (!s || wcslen(s)!=32) return 0;
    for (int i=0;i<32;i++) if (!((s[i]>=L'0'&&s[i]<=L'9')||(s[i]>=L'a'&&s[i]<=L'f'))) return 0; return 1;
}
static HANDLE open_job(const wchar_t *generation) {
    wchar_t name[64]; swprintf_s(name,_countof(name),L"Local\\EmuTrim-v1-%ls",generation); return OpenJobObjectW(JOB_OBJECT_QUERY,FALSE,name);
}
static int job_observation(const wchar_t *generation) {
    HANDLE job=open_job(generation); if (!job) { printf("{\"ok\":false,\"stage\":\"OpenJobObject\",\"win32_error\":%lu}\n",GetLastError()); return 0; }
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION info;
    if (!QueryInformationJobObject(job,JobObjectBasicAccountingInformation,&info,sizeof(info),NULL)) { DWORD e=GetLastError(); CloseHandle(job); printf("{\"ok\":false,\"stage\":\"QueryInformationJobObject\",\"win32_error\":%lu}\n",e); return 0; }
    CloseHandle(job); printf("{\"ok\":true,\"active_processes\":%lu}\n",(unsigned long)info.ActiveProcesses); return 0;
}
static int job_process_observation(const wchar_t *generation,DWORD pid) {
    HANDLE job=open_job(generation); if (!job) { printf("{\"ok\":false,\"stage\":\"OpenJobObject\",\"win32_error\":%lu}\n",GetLastError()); return 0; }
    HANDLE process=OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION,FALSE,pid);
    if (!process) { DWORD e=GetLastError(); CloseHandle(job); printf("{\"ok\":false,\"stage\":\"OpenProcess\",\"win32_error\":%lu}\n",e); return 0; }
    FILETIME creation,exited,kernel,user; BOOL member=FALSE;
    if (!GetProcessTimes(process,&creation,&exited,&kernel,&user)) { DWORD e=GetLastError(); CloseHandle(process); CloseHandle(job); printf("{\"ok\":false,\"stage\":\"GetProcessTimes\",\"win32_error\":%lu}\n",e); return 0; }
    if (!IsProcessInJob(process,job,&member)) { DWORD e=GetLastError(); CloseHandle(process); CloseHandle(job); printf("{\"ok\":false,\"stage\":\"IsProcessInJob\",\"win32_error\":%lu}\n",e); return 0; }
    ULARGE_INTEGER ticks; ticks.LowPart=creation.dwLowDateTime; ticks.HighPart=creation.dwHighDateTime; CloseHandle(process); CloseHandle(job);
    printf("{\"ok\":true,\"pid\":%lu,\"creation_ticks\":\"%llu\",\"job_member\":%s}\n",pid,(unsigned long long)ticks.QuadPart,member?"true":"false"); return 0;
}
int wmain(int argc,wchar_t **argv) {
    if (argc==3 && _wcsicmp(argv[1],L"process")==0) { DWORD pid; if (!parse_pid(argv[2],&pid)) return invalid(); return process_observation(pid); }
    if (argc==3 && _wcsicmp(argv[1],L"pair-lock")==0) return pair_lock_observation(argv[2]);
    if (argc==3 && _wcsicmp(argv[1],L"job")==0) { if (!valid_generation(argv[2])) return invalid(); return job_observation(argv[2]); }
    if (argc==4 && _wcsicmp(argv[1],L"job-process")==0) { DWORD pid; if (!valid_generation(argv[2])||!parse_pid(argv[3],&pid)) return invalid(); return job_process_observation(argv[2],pid); }
    return invalid();
}
'@
    Set-Content -LiteralPath $script:probeSourcePath -Value $source -Encoding ascii
    $compileArgs = @('/nologo','/TC','/W4','/WX','/O2','/MT',"/Fo:$objectPath", "/Fe:$script:probeExecutablePath", $script:probeSourcePath)
    $report.probe_compile_command = [ordered]@{ executable=$report.msvc.compiler; arguments=$compileArgs }
    $compile = Invoke-NativeCaptured -File $report.msvc.compiler -Arguments $compileArgs
    $report.probe_compile_output = @($compile.Output)
    if ($compile.ExitCode -ne 0) { throw "Native Job probe compilation failed ($($compile.ExitCode)): $($compile.Output -join ' ')" }
    if (-not (Test-Path -LiteralPath $script:probeExecutablePath -PathType Leaf) -or -not (Test-Path -LiteralPath $objectPath -PathType Leaf)) { throw 'Native probe compiler returned success without EXE/OBJ outputs.' }
    $exe = Get-Item -LiteralPath $script:probeExecutablePath
    $report.probe_source_path = $script:probeSourcePath
    $report.probe_executable_path = $script:probeExecutablePath
    $report.probe_executable_sha256 = (Get-FileHash -LiteralPath $script:probeExecutablePath -Algorithm SHA256).Hash
    $report.probe_executable_length = [long]$exe.Length
    $first = Invoke-NativeJobProbe -Arguments @('process',[string]$PID)
    $second = Invoke-NativeJobProbe -Arguments @('process',[string]$PID)
        if (-not $first.ok -or -not $second.ok -or [uint32]$first.pid -ne [uint32]$PID -or [uint32]$second.pid -ne [uint32]$PID) { throw 'Native process smoke test did not observe the current PowerShell PID.' }
    $firstTicks = [uint64]$first.creation_ticks; $secondTicks = [uint64]$second.creation_ticks
    if ($firstTicks -eq 0 -or $firstTicks -ne $secondTicks -or $first.state -cne 'running' -or $second.state -cne 'running') { throw 'Native process smoke test did not return running with stable nonzero creation ticks.' }
    $report.probe_smoke_first = $first
    $report.probe_smoke_second = $second
    $child = [Diagnostics.Process]::new()
    $child.StartInfo = [Diagnostics.ProcessStartInfo]::new()
    $child.StartInfo.FileName = $env:ComSpec
    $child.StartInfo.Arguments = '/d /c exit 0'
    $child.StartInfo.UseShellExecute = $false
    $child.StartInfo.CreateNoWindow = $true
    if (-not $child.Start()) { throw 'Native exited-process smoke child did not start.' }
    try {
        $child.WaitForExit()
        $exitedFirst = Invoke-NativeJobProbe -Arguments @('process',[string]$child.Id)
        if ($exitedFirst.ok) {
            $exitedSecond = Invoke-NativeJobProbe -Arguments @('process',[string]$child.Id)
            if ($exitedFirst.state -cne 'exited' -or $exitedSecond.state -cne 'exited' -or
                [uint64]$exitedFirst.creation_ticks -eq 0 -or [uint64]$exitedFirst.creation_ticks -ne [uint64]$exitedSecond.creation_ticks) {
                throw 'Native exited-process smoke test did not preserve the same signaled process identity.'
            }
            $report.probe_exited_smoke = @($exitedFirst,$exitedSecond)
        } elseif ($exitedFirst.stage -eq 'OpenProcess' -and [uint32]$exitedFirst.win32_error -eq 87) {
            $report.probe_exited_smoke = [ordered]@{ result='process object disappeared'; observation=$exitedFirst }
        } else { throw "Native exited-process smoke observation failed at $($exitedFirst.stage) (Win32 $($exitedFirst.win32_error))." }
    } finally { $child.Dispose() }
    $report.job_probe = 'PASS'; $report.probe_process_pid = [int]$PID; $report.probe_creation_ticks = $firstTicks
}

if ($syntheticOnly) {
    try {
        Assert-ModeSelection -Preflight $false -Runtime $false -ReuseRuntime $false
        Assert-Throws { Assert-ModeSelection -Preflight $true -Runtime $true -ReuseRuntime $false } 'Choose exactly one'
        Assert-CycleEntry -CycleIndex 1 -CycleOneComplete $false
        Assert-Throws { Assert-CycleEntry -CycleIndex 2 -CycleOneComplete $false } 'cannot start before cycle 1'
        Assert-CycleEntry -CycleIndex 2 -CycleOneComplete $true
        $oldLauncher = [pscustomobject]@{pid=77;creation_ticks=[uint64]100}
        $newLauncher = [pscustomobject]@{pid=77;creation_ticks=[uint64]101}
        Assert-NewRuntimeIdentity -PreviousGeneration ('a' * 32) -NewGeneration ('b' * 32) -PreviousLauncher $oldLauncher -NewLauncher $newLauncher
        Assert-Throws { Assert-NewRuntimeIdentity -PreviousGeneration ('a' * 32) -NewGeneration ('a' * 32) -PreviousLauncher $oldLauncher -NewLauncher $newLauncher } 'Job generation'
        Assert-Throws { Assert-NewRuntimeIdentity -PreviousGeneration ('a' * 32) -NewGeneration ('b' * 32) -PreviousLauncher $oldLauncher -NewLauncher $oldLauncher } 'launcher identity'

        $running = [pscustomobject]@{ok=$true;pid=42;creation_ticks='100';state='running'}
        $exited = [pscustomobject]@{ok=$true;pid=42;creation_ticks='100';state='exited';exit_code=0}
        $assertions = @(
            @([pscustomobject]@{ok=$false;stage='OpenProcess';win32_error=87},'absent'),
            @($running,'EXACT_OWNED_PROCESS_STILL_RUNNING_AFTER_RETIREMENT'),
            @($exited,'exited_object_still_observable'),
            @([pscustomobject]@{ok=$true;pid=42;creation_ticks='101';state='running'},'pid_reused'),
            @([pscustomobject]@{ok=$false;stage='OpenProcess';win32_error=5},'observation_error'),
            @([pscustomobject]@{ok=$false;stage='GetProcessTimes';win32_error=5},'observation_error'),
            @([pscustomobject]@{ok=$false;stage='WaitForSingleObject';win32_error=6},'observation_error'),
            @([pscustomobject]@{ok=$false;stage='WaitForSingleObject';wait_result=128},'observation_error'),
            @([pscustomobject]@{ok=$true;pid=42},'malformed_native_json')
        )
        foreach ($assertion in $assertions) {
            $actual = Get-PostStopProcessClassification -ExpectedPid 42 -ExpectedCreationTicks 100 -Observation $assertion[0]
            if ($actual -cne $assertion[1]) { throw "Synthetic classifier mismatch: expected $($assertion[1]), got $actual." }
        }
        Assert-Throws { $null = '{"ok":' | ConvertFrom-Json -ErrorAction Stop } ''

        $avdPath = '\\?\C:\Users\Ivan\.emutrim-testlab\managed\avd\EmuTrim_Managed.avd'
        $retiredRecord = [pscustomobject]@{schema_version=1;state='RETIRED';port=5574;serial='emulator-5574';avd=[pscustomobject]@{name='EmuTrim_Managed';path=$avdPath};windows_job=[pscustomobject]@{generation='4657515c0bcf47b6040a9b2ff4c8be51';process_id=28712;process_creation_ticks=[uint64]134359044710715888}}
        $inventoryRetired = [pscustomobject]@{console_port=5574;adb_port=5575;state='retired';quarantined=$false;avd_name='EmuTrim_Managed';avd_path=$avdPath}
        $retiredSha = '62763468F321AB86D40745D0A08AB6377175CD4417998648509716A21B2E0C03'
        if (-not (Test-AuthenticatedRetiredPreState -Record $retiredRecord -Sha256 $retiredSha -AvdPath $avdPath -InventoryReservation $inventoryRetired)) { throw 'Synthetic current RETIRED authority was refused.' }
        if (Test-AuthenticatedRetiredPreState -Record $retiredRecord -Sha256 ('0' * 64) -AvdPath $avdPath -InventoryReservation $inventoryRetired) { throw 'Synthetic mismatched RETIRED hash was accepted.' }
        $activeRecord = [pscustomobject]@{port=5574;serial='emulator-5574';avd=[pscustomobject]@{name='EmuTrim_Managed';path=$avdPath};windows_job=$retiredRecord.windows_job}
        Assert-RetiredRecord -Read ([pscustomobject]@{Record=$retiredRecord}) -ActiveRecord $activeRecord
        $retiredRecord.state = 'SAFE_ABORT'
        Assert-Throws { Assert-RetiredRecord -Read ([pscustomobject]@{Record=$retiredRecord}) -ActiveRecord $activeRecord } 'Post-stop RETIRED'
        $retiredRecord.state = 'RETIRED'
        $before = [pscustomobject]@{manifest='m';records=@{'5574'=[pscustomobject]@{sha256='old'};'5572'=[pscustomobject]@{sha256='same'}}}
        $after = [pscustomobject]@{manifest='m';records=@{'5574'=[pscustomobject]@{sha256='new';state='RETIRED';serial=$activeRecord.serial;avd_name='EmuTrim_Managed';avd_path=$avdPath;windows_job=$activeRecord.windows_job};'5572'=[pscustomobject]@{sha256='same'}}}
        $expected = [pscustomobject]@{Record=$retiredRecord;Sha256='new'}
        Assert-NamespaceDiff -Before $before -After $after -SelectedPort 5574 -ExpectedRetired $expected
        $after.records['5572'].sha256 = 'changed'
        Assert-Throws { Assert-NamespaceDiff -Before $before -After $after -SelectedPort 5574 -ExpectedRetired $expected } 'Unselected reservation record changed'

        $report.msvc = Initialize-MsvcEnvironment
        Initialize-JobProbe
        if ((Get-PostStopProcessClassification -ExpectedPid $report.probe_process_pid -ExpectedCreationTicks $report.probe_creation_ticks -Observation $report.probe_smoke_first) -ne 'EXACT_OWNED_PROCESS_STILL_RUNNING_AFTER_RETIREMENT') { throw 'Compiled native probe running-process fixture failed.' }
        $exitedObservation = @($report.probe_exited_smoke | Where-Object { $_.ok }) | Select-Object -First 1
        if ($exitedObservation -and (Get-PostStopProcessClassification -ExpectedPid $exitedObservation.pid -ExpectedCreationTicks ([uint64]$exitedObservation.creation_ticks) -Observation $exitedObservation) -ne 'exited_object_still_observable') { throw 'Compiled native probe exited-process fixture failed.' }

        $lockFixturePath = Join-Path $evidenceRoot 'pair-lock-fixture.lock'
        $fixtureStream = [IO.File]::Open($lockFixturePath,[IO.FileMode]::CreateNew,[IO.FileAccess]::ReadWrite,([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete))
        try {
            $fixtureStream.SetLength(16386)
            $freeObservation = Invoke-NativeJobProbe -Arguments @('pair-lock',$lockFixturePath)
            if (-not $freeObservation.ok -or $freeObservation.locked) { throw 'Compiled pair-lock probe failed the unlocked fixture.' }
            if ($fixtureStream.Length -lt 16385) { throw 'Pair-lock fixture is shorter than the production lock offset.' }
            $fixtureStream.Lock(16384,1)
            $heldObservation = Invoke-NativeJobProbe -Arguments @('pair-lock',$lockFixturePath)
            if (-not $heldObservation.ok -or -not $heldObservation.locked) { throw 'Compiled pair-lock probe failed the held fixture.' }
            $fixtureStream.Unlock(16384,1)
            $releasedObservation = Invoke-NativeJobProbe -Arguments @('pair-lock',$lockFixturePath)
            if (-not $releasedObservation.ok -or $releasedObservation.locked) { throw 'Compiled pair-lock probe failed the released fixture.' }
            $fixtureStream.Lock(0,1)
            $zeroObservation = Invoke-NativeJobProbe -Arguments @('pair-lock',$lockFixturePath)
            $fixtureStream.Unlock(0,1)
            $fixtureStream.Lock(16385,1)
            $adjacentObservation = Invoke-NativeJobProbe -Arguments @('pair-lock',$lockFixturePath)
            $fixtureStream.Unlock(16385,1)
            if ($zeroObservation.locked -or $adjacentObservation.locked) { throw 'Compiled pair-lock probe reported a boundary byte as the production lock.' }
        } finally { $fixtureStream.Dispose() }
        $report.harness_self_checks = @('mode exclusivity','running/exited process classification','PID reuse','unavailable PID','query/wait errors','malformed native JSON','exact running process rejection','current RETIRED authority identity','prior Job generation inequality','launcher PID and creation tick inequality','post-stop RETIRED identity','reservation namespace diff','cycle 2 blocked after cycle 1 failure','pair lock free/held fixtures')
        $report.pair_lock_fixtures = [ordered]@{unheld=$freeObservation;held=$heldObservation;released=$releasedObservation;byte_zero=$zeroObservation;adjacent=$adjacentObservation}
        $report.result = 'ET22_SYNTHETIC_CLASSIFIER_PASS'
        Write-Output $report.result
    } catch {
        $report.result = 'ET22_SYNTHETIC_FAILED'
        $report.errors.Add($_.Exception.Message)
        Write-Error $_
    } finally {
        try { Save-Evidence } catch { Write-Warning "Could not save synthetic evidence: $($_.Exception.Message)" }
    }
    if ($report.result -ne 'ET22_SYNTHETIC_CLASSIFIER_PASS') { exit 1 }
    exit 0
}

try {
    Assert-ModeSelection -Preflight ([bool]$PreflightOnly) -Runtime ([bool]$RunRuntime) -ReuseRuntime ([bool]$RunReuseRuntime)
    if ($RunRuntime -or $RunReuseRuntime) {
        if ($ReservationPort -lt 5554 -or $ReservationPort -gt 5682 -or $ReservationPort % 2 -ne 0) { throw 'Native qualification requires an explicit supported even ReservationPort.' }
        if ($ReservationSha256 -notmatch '^[0-9a-fA-F]{64}$') { throw 'Native qualification requires the exact selected reservation SHA256.' }
    }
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
        if ([string]::IsNullOrWhiteSpace($branch)) { throw 'Source branch identity was empty.' }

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

        if ($PreflightOnly -or (-not $RunRuntime -and -not $RunReuseRuntime)) {
            if (-not (Test-Path -LiteralPath $adb -PathType Leaf)) { throw "ADB executable unavailable for authoritative preflight target observation: $adb" }
            $adbDevices = Invoke-NativeCaptured -File $adb -Arguments @('devices')
            $adbDevices.Output | Set-Content -LiteralPath (Join-Path $evidenceRoot 'preflight-adb-devices.log') -Encoding utf8
            if ($adbDevices.ExitCode -ne 0) { throw "ADB target observation failed ($($adbDevices.ExitCode))." }
            $freshInventory = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'preflight-confirmed-devices')
            if ($freshInventory.reservation_error) { throw "Preflight reservation/security validation failed: $($freshInventory.reservation_error)" }
            if (-not $freshInventory.adb_available -or @($freshInventory.targets).Count -ne 0) { throw 'Preflight did not prove an available ADB observation with zero targets.' }
            $preflightName = $AvdName
            if (-not $preflightName) {
                if (@($freshInventory.testlab_avds).Count -ne 1) { throw 'Preflight requires exactly one managed AVD or an explicit -AvdName.' }
                $preflightName = [string]$freshInventory.testlab_avds[0].name
            }
            $preflightAvd = @($freshInventory.avds | Where-Object { $_.name -eq $preflightName -and $_.origin -eq 'managed' -and $_.ownership -eq 'managed' })
            if ($preflightAvd.Count -ne 1 -or $preflightAvd[0].state -ne 'stopped') { throw 'Preflight did not positively prove the selected managed AVD is stopped.' }
            if (@(Get-CimInstance Win32_Process | Where-Object { $_.Name -match '(?i)^(emulator|qemu).*\.exe$' -and $_.CommandLine -match [regex]::Escape($preflightName) }).Count -gt 0) { throw 'Matching Emulator/QEMU process exists during preflight.' }
            $report.preflight_target_inventory = [ordered]@{ adb_available=$freshInventory.adb_available; target_count=@($freshInventory.targets).Count; avd_name=$preflightName; avd_state=$preflightAvd[0].state }
            $report.initial_inventory.devices = $freshInventory
            Initialize-JobProbe
            $report.result = 'PREFLIGHT_ONLY_PASS'
            return
        }

        Initialize-JobProbe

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
        if ($RunReuseRuntime -and @(Get-CimInstance Win32_Process | Where-Object { $_.Name -match '(?i)^(emulator|qemu).*\.exe$' -and $_.CommandLine -match [regex]::Escape($AvdName) }).Count -gt 0) { throw 'Matching Emulator/QEMU process exists before runtime launch.' }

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
        if (@($inventory.targets).Count -ne 0) { throw 'Runtime acceptance requires zero ADB targets before launch.' }
        if ($report.avd.state -eq 'running') { throw 'Selected managed AVD is already running; script will not adopt it.' }
        if (-not (Test-Path -LiteralPath $managedAdb)) { throw "Managed ADB missing: $managedAdb" }
        if ($report.adb -notmatch 'Android Debug Bridge version') { $report.adb = ((Invoke-NativeCaptured -File $adb -Arguments @('version')).Output -join "`n").Trim() }
        $devicesResult = Invoke-NativeCaptured -File $managedAdb -Arguments @('devices')
        if ($devicesResult.ExitCode -ne 0) { throw "Managed ADB server/device query failed ($($devicesResult.ExitCode))." }
        $devices = $devicesResult.Output -join "`n"
        if ($devices -match '(?m)^\S+\s+(device|offline|unauthorized|bootloader|recovery|sideload|no permissions|connecting)\s*$') { throw 'An ADB transport is already online or unresolved; runtime mutation refused.' }

        $reusePort = $null
        $cycleCount = if ($RunReuseRuntime) { 2 } else { 1 }
        $namespaceRoot = Join-Path $env:LOCALAPPDATA 'EmuTrim\reservations-v1'
        $namespaceBefore = [ordered]@{ manifest=(Get-FileHash -LiteralPath (Join-Path $namespaceRoot 'manifest.json') -Algorithm SHA256).Hash; records=@{} }
        foreach ($pairPort in 5554..5682 | Where-Object { $_ % 2 -eq 0 }) {
            $pairPath = Join-Path $namespaceRoot "$pairPort.lock"
            if (-not (Test-Path -LiteralPath $pairPath -PathType Leaf)) { throw "Registered reservation file missing during namespace snapshot: $pairPath" }
            $pairRecord = Get-Content -LiteralPath $pairPath -Raw | ConvertFrom-Json -ErrorAction Stop
            if ([int]$pairRecord.port -ne $pairPort -or [string]$pairRecord.serial -cne "emulator-$pairPort") { throw "Invalid exact reservation record in namespace snapshot: $pairPath" }
            $namespaceBefore.records[[string]$pairPort] = [ordered]@{ sha256=(Get-FileHash -LiteralPath $pairPath -Algorithm SHA256).Hash; state=$pairRecord.state; serial=$pairRecord.serial; avd_name=$pairRecord.avd.name; avd_path=$pairRecord.avd.path; windows_job=$pairRecord.windows_job; record=$pairRecord }
        }
        $report.namespace_before = $namespaceBefore
        $authenticatedPreRetired = $null
        $cycleOneComplete = $false
        $startingPairAuthorities = @{}
        if ($RunReuseRuntime) {
            $eligiblePairs = @($inventory.reservations | Where-Object { $_.state -in @('retired','safe-abort','safe_abort') })
            if ($ReservationPort -gt 0) { $eligiblePairs = @($eligiblePairs | Where-Object { [int]$_.console_port -eq $ReservationPort }) }
            if ($eligiblePairs.Count -eq 0) { throw 'Production inventory has no SAFE_ABORT or RETIRED pair eligible for reuse acceptance.' }
            if ($ReservationPort -gt 0 -and $ReservationSha256 -notmatch '^[0-9a-fA-F]{64}$') { throw 'An explicit reservation port requires its exact record SHA256 authority.' }
            foreach ($eligible in $eligiblePairs) {
                $candidatePort = [int]$eligible.console_port
                $candidate = $namespaceBefore.records[[string]$candidatePort]
                if ($null -eq $candidate -or [string]$candidate.serial -cne "emulator-$candidatePort") { throw "Production eligible pair $candidatePort is absent from the exact namespace snapshot." }
                $candidatePath = Join-Path $namespaceRoot "$candidatePort.lock"
                $candidateRead = Read-ExactReservationRecord -Port $candidatePort -Serial "emulator-$candidatePort"
                if ($candidateRead.Sha256 -cne $candidate.sha256 -or ($ReservationSha256 -and $candidateRead.Sha256 -cne $ReservationSha256) -or $eligible.quarantined -ne $false -or [int]$eligible.adb_port -ne ($candidatePort + 1)) { throw "Production eligibility and exact record binding disagree for pair $candidatePort." }
                if ($candidate.record.avd.name -and [string]$candidate.record.avd.name -cne $AvdName) { throw "Eligible pair $candidatePort is bound to a different AVD." }
                if ($candidate.record.avd.path -and (ConvertTo-ComparableLocalWindowsPath ([string]$candidate.record.avd.path)) -ine (ConvertTo-ComparableLocalWindowsPath (Split-Path $selectedAvd.config_path -Parent))) { throw "Eligible pair $candidatePort has a different AVD path." }
                if ($candidate.state -ceq 'RETIRED') {
                    $retiredMatches = $ReservationPort -and $candidate.sha256 -ceq $ReservationSha256 -and
                        [int]$candidate.record.port -eq $candidatePort -and [string]$candidate.record.serial -ceq "emulator-$candidatePort" -and
                        $candidate.record.avd.name -ceq $AvdName -and
                        (ConvertTo-ComparableLocalWindowsPath ([string]$candidate.record.avd.path)) -ieq (ConvertTo-ComparableLocalWindowsPath (Split-Path $selectedAvd.config_path -Parent)) -and
                        $candidate.record.windows_job -and [string]$candidate.record.windows_job.generation -match '^[0-9a-fA-F]{32}$' -and
                        [uint32]$candidate.record.windows_job.process_id -gt 0 -and [uint64]$candidate.record.windows_job.process_creation_ticks -gt 0
                    if (-not $retiredMatches) { throw "RETIRED pair $candidatePort does not match the explicit durable authority." }
                    $generation = [string]$candidate.record.windows_job.generation
                    $previousJob = Invoke-NativeJobProbe -Arguments @('job', $generation)
                    if ($previousJob.ok) {
                        if ([uint32]$previousJob.active_processes -ne 0) { throw "Previous RETIRED Job $generation still has active processes." }
                    } elseif ($previousJob.stage -ne 'OpenJobObject' -or [uint32]$previousJob.win32_error -ne 2) {
                        throw "Previous RETIRED Job $generation could not be proven absent or quiescent."
                    }
                } elseif ($candidate.state -cne 'SAFE_ABORT') { throw "Production eligible pair $candidatePort has unsupported exact record state $($candidate.state)." }
                $listeners = @(Get-NetTCPConnection -State Listen -LocalPort @($candidatePort,($candidatePort + 1)) -ErrorAction SilentlyContinue)
                if ($listeners.Count -gt 0) { throw "Console or ADB listener exists for eligible pair $candidatePort." }
                $lockObservation = Assert-PairLockAvailable -Port $candidatePort -Path $candidatePath
                $startingAuthority = [ordered]@{
                    port=$candidatePort; serial="emulator-$candidatePort"; state=$candidate.state
                    record_sha256=$candidate.sha256; pair_lock=$lockObservation
                    previous_job_generation=$candidate.record.windows_job.generation
                    previous_launcher_pid=$candidate.record.windows_job.process_id
                    previous_launcher_creation_ticks=[string]$candidate.record.windows_job.process_creation_ticks
                    classification=if ($candidate.state -ceq 'RETIRED') {'CURRENT_DURABLE_RETIRED_AUTHORITY_VERIFIED'} else {'SAFE_ABORT'}
                }
                $startingPairAuthorities[[string]$candidatePort] = [pscustomobject]$startingAuthority
                $report.starting_pair_authorities += [pscustomobject]$startingAuthority
            }
        }
        for ($cycleIndex = 1; $cycleIndex -le $cycleCount; $cycleIndex++) {
        Assert-CycleEntry -CycleIndex $cycleIndex -CycleOneComplete $cycleOneComplete
        $script:activeLogPrefix = if ($RunReuseRuntime) { "reuse-cycle$cycleIndex-" } else { '' }
        $report.process_topology = @(); $report.topology_observation_attempts = @(); $report.reservation = $null; $report.stop_output = $null; $report.status_output = $null; $report.serial = $null
        $report.start_output = $null; $report.start_cli_exited = $false
        if ($RunReuseRuntime -and $cycleIndex -eq 2) {
            $retiredBefore = Read-ExactReservationRecord -Port $reusePort -Serial "emulator-$reusePort" -ExpectedAvdName $AvdName
            if ($retiredBefore.Sha256 -cne $report.reuse_cycles[0].post_stop_record_sha256 -or $retiredBefore.Record.state -cne 'RETIRED' -or $retiredBefore.Record.windows_job.generation -cne $report.reuse_cycles[0].job_generation) { throw 'Cycle 1 RETIRED authority changed before cycle 2.' }
            $betweenNamespace = Get-ReservationNamespaceSnapshot
            if ($betweenNamespace.manifest_sha256 -cne $namespaceBefore.manifest) { throw 'Reservation manifest changed between reuse cycles.' }
            foreach ($key in $namespaceBefore.records.Keys) {
                $expectedHash = if ([int]$key -eq $reusePort) { $report.reuse_cycles[0].post_stop_record_sha256 } else { $namespaceBefore.records[$key].sha256 }
                if ($betweenNamespace.records[$key].sha256 -cne $expectedHash) { throw "Reservation record $key.lock changed unexpectedly between reuse cycles." }
            }
            $report.between_cycle_namespace = $betweenNamespace
            $between = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'between-cycle-devices')
            if (-not $between.adb_available -or $between.targets.Count -ne 0) { throw 'Between-cycle ADB inventory is unavailable or nonempty.' }
            if (Get-NetTCPConnection -State Listen -LocalPort $reusePort -ErrorAction SilentlyContinue) { throw 'Between-cycle console listener remains.' }
            $betweenJob = Invoke-NativeJobProbe -Arguments @('job', [string]$report.reuse_cycles[0].job_generation)
            if ($betweenJob.ok) {
                if ([uint32]$betweenJob.active_processes -ne 0) { throw 'Cycle 1 Job has active processes between reuse cycles.' }
            } elseif ($betweenJob.stage -ne 'OpenJobObject' -or [uint32]$betweenJob.win32_error -ne 2) { throw 'Cycle 1 Job is neither absent nor positively quiescent between reuse cycles.' }
            $report.between_cycle_job = $betweenJob
            foreach ($captured in $report.reuse_cycles[0].process_topology) {
                $observation = Invoke-NativeJobProbe -Arguments @('process', [string]$captured.pid)
                $classification = Get-PostStopProcessClassification -ExpectedPid ([uint32]$captured.pid) -ExpectedCreationTicks ([uint64]$captured.creation_ticks) -Observation $observation
                if ($classification -in @('EXACT_OWNED_PROCESS_STILL_RUNNING_AFTER_RETIREMENT','observation_error','malformed_native_json')) { throw "Cycle 1 captured process $($captured.pid) is not proven stopped between reuse cycles: $classification." }
            }
            $managedAdbNow = Join-Path (Join-Path $ManagedRoot 'managed\sdk') 'platform-tools\adb.exe'
            $adbNow = Invoke-NativeCaptured -File $managedAdbNow -Arguments @('devices')
            if ($adbNow.ExitCode -ne 0 -or ($adbNow.Output -join "`n") -match '(?m)^\S+\s+(device|offline|unauthorized|bootloader|recovery|sideload|no permissions|connecting)\s*$') { throw 'Between-cycle managed ADB observation failed or found an ADB target.' }
            if (@(Get-CimInstance Win32_Process | Where-Object { $_.Name -match '(?i)^(emulator|qemu).*\.exe$' -and $_.CommandLine -match [regex]::Escape($AvdName) }).Count -gt 0) { throw 'Between-cycle matching Emulator/QEMU process remains.' }
            $managedBetween = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'between-cycle-managed-state')
            $managedState = @($managedBetween.avds | Where-Object { $_.name -eq $AvdName -and $_.origin -eq 'managed' -and $_.ownership -eq 'managed' })
            if ($managedState.Count -ne 1 -or $managedState[0].state -ne 'stopped') { throw 'Between-cycle managed AVD is not positively stopped.' }
        }
        $cycleReservationSha = if ($RunReuseRuntime -and $cycleIndex -eq 2) { [string]$report.reuse_cycles[0].post_stop_record_sha256 } else { $ReservationSha256 }
        $startOutput = Invoke-EmuTrim -Arguments @('start', $AvdName, '--managed', '--headless', '--no-slim', "--reservation-port=$ReservationPort", "--reservation-sha256=$cycleReservationSha", '--timings') -Name 'start'
        $started = $true
        $report.start_cli_exited = $true
        $report.start_output = $startOutput
        $report.console_authentication = 'PASS via production start verification of exact console identity'
        $serialMatch = [regex]::Match($startOutput, '(?m)emulator-(\d+)')
        if (-not $serialMatch.Success) { throw 'Start output did not contain exact emulator serial; refusing further actions.' }
        $serial = $serialMatch.Value
        $report.serial = $serial

        $port = [int]$serialMatch.Groups[1].Value
        if ($port -ne $ReservationPort) { $started=$false; throw "Production start selected unauthorized pair $port/$($port + 1); no cleanup was attempted without authenticated ownership." }
        if ($RunReuseRuntime) {
            $oldPrefix = $script:activeLogPrefix
            $script:activeLogPrefix = "reuse-cycle$cycleIndex-port$port-"
            foreach ($log in @(Get-ChildItem -LiteralPath $evidenceRoot -File -Filter "$oldPrefix*")) {
                $newName = $log.Name.Replace($oldPrefix, $script:activeLogPrefix)
                $newPath = Join-Path $evidenceRoot $newName
                if (Test-Path -LiteralPath $newPath) { throw "Port-specific cycle log already exists: $newPath" }
                Move-Item -LiteralPath $log.FullName -Destination $newPath
            }
        }
        if ($RunReuseRuntime) {
            if ($cycleIndex -eq 1) {
                $reusePort = $port
                $prior = $namespaceBefore.records[[string]$port]
                if ($null -eq $prior -or -not $startingPairAuthorities.ContainsKey([string]$port)) { throw "Cycle 1 selected pair $port without a fully verified eligible starting authority." }
                if ($prior.state -ceq 'SAFE_ABORT') { $authenticatedPreRetired = $null }
                elseif ($prior.state -ceq 'RETIRED') {
                    $authority = $startingPairAuthorities[[string]$port]
                    if ($authority.classification -cne 'CURRENT_DURABLE_RETIRED_AUTHORITY_VERIFIED') { throw 'Cycle 1 RETIRED pre-state was not classified as current durable authority.' }
                    $authenticatedPreRetired = [pscustomobject]@{ generation=[string]$prior.record.windows_job.generation; launcher_identity=[pscustomobject]@{pid=[uint32]$prior.record.windows_job.process_id;creation_ticks=[uint64]$prior.record.windows_job.process_creation_ticks}; sha256=$prior.sha256; classification=$authority.classification }
                    $report.current_starting_authority = $authority.classification
                } else { throw "Cycle 1 selected pair $port was $($prior.state); only SAFE_ABORT or the specifically authenticated 5574 RETIRED authority is eligible." }
            } elseif ($port -ne $reusePort -or $serial -cne "emulator-$reusePort") {
                $started=$false
                throw "Same-pair reuse failed: cycle 2 selected $port/$serial after cycle 1 selected $reusePort; ownership was not authenticated, so no cleanup was attempted."
            }
        }
        $postStartInventory = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'post-start-devices')
        if ($postStartInventory.reservation_error) { throw "Post-start reservation validation failed: $($postStartInventory.reservation_error)" }
        $observedReservation = @($postStartInventory.reservations | Where-Object console_port -eq $port)
        if ($observedReservation.Count -ne 1 -or $observedReservation[0].state -ne 'verified-active') { throw 'Post-start inventory did not show exactly one VERIFIED_ACTIVE reservation.' }
        $report.reservation_inventory = $observedReservation[0]
        $authority = Join-Path $env:LOCALAPPDATA 'EmuTrim\reservations-v1'
        $readActive = Read-ExactReservationRecord -Port $port -Serial $serial -ExpectedAvdName $AvdName
        $recordPath = $readActive.Path
        $record = $readActive.Record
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
        if ($RunReuseRuntime -and $cycleIndex -eq 1 -and $authenticatedPreRetired) {
            $launcherA = [pscustomobject]@{pid=[uint32]$record.windows_job.process_id;creation_ticks=[uint64]$record.windows_job.process_creation_ticks}
            Assert-NewRuntimeIdentity -PreviousGeneration $authenticatedPreRetired.generation -NewGeneration $record.windows_job.generation -PreviousLauncher $authenticatedPreRetired.launcher_identity -NewLauncher $launcherA
        }
        if ($RunReuseRuntime -and $cycleIndex -eq 2) {
            $launcherB = [pscustomobject]@{ pid=[uint32]$record.windows_job.process_id; creation_ticks=[uint64]$record.windows_job.process_creation_ticks }
            Assert-NewRuntimeIdentity -PreviousGeneration $report.reuse_cycles[0].job_generation -NewGeneration $record.windows_job.generation -PreviousLauncher $report.reuse_cycles[0].launcher_identity -NewLauncher $launcherB
        }

        $generation = [string]$record.windows_job.generation
        $jobObservation = Invoke-NativeJobProbe -Arguments @('job', $generation)
        if (-not $jobObservation.ok) { throw "Exact Job query failed at $($jobObservation.stage) (Win32 $($jobObservation.win32_error))." }
        $report.job_active_processes = [uint32]$jobObservation.active_processes
        if ($report.job_active_processes -eq 0) { throw 'Exact Job has no active members immediately after start.' }
        $recordedLauncherPid = [uint32]$record.windows_job.process_id
        $topologyLimit = 3
        $stableTopology = $false
        $launcherWasLive = $true
        for ($attempt = 1; $attempt -le $topologyLimit -and -not $stableTopology; $attempt++) {
            $attemptEvidence = [ordered]@{ attempt=$attempt; result='IN_PROGRESS'; candidate_pids=@(); vanished_pids=@(); newly_appearing_pids=@(); listener_pid=$null; listener_changes=@(); listener_probe=$null; qemu_candidate_pids=@() }
            $report.topology_observation_attempts += $attemptEvidence
            $pids = @(Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,CreationDate)
            $launcherProcess = $null
            if ($launcherWasLive) {
                $launcherObservation = Invoke-NativeJobProbe -Arguments @('job-process', $generation, [string]$recordedLauncherPid)
                if (-not $launcherObservation.ok) {
                    if ($launcherObservation.stage -ne 'OpenProcess' -or [uint32]$launcherObservation.win32_error -ne 87) { throw "Recorded launcher probe failed at $($launcherObservation.stage) (Win32 $($launcherObservation.win32_error))." }
                    $launcherWasLive = $false
                    $report.launch_process = [ordered]@{ state='exited'; pid=$recordedLauncherPid; creation_ticks=[uint64]$record.windows_job.process_creation_ticks }
                    $attemptEvidence.vanished_pids += [int]$recordedLauncherPid
                    $attemptEvidence.result='STALE_LAUNCHER_SNAPSHOT'
                    if ($attempt -lt $topologyLimit) { Start-Sleep -Milliseconds 50 }
                    continue
                } else {
                    $actualCreationTicks = [uint64]$launcherObservation.creation_ticks
                    if ($actualCreationTicks -ne [uint64]$record.windows_job.process_creation_ticks) { throw 'Recorded launcher PID is live with different Win32 GetProcessTimes creation ticks.' }
                    if (-not $launcherObservation.job_member) { throw 'Live recorded launcher is not a member of exact Job.' }
                    $launcherProcess = $pids | Where-Object ProcessId -eq $recordedLauncherPid | Select-Object -First 1
                    $report.launch_process = [ordered]@{ state='live'; pid=$recordedLauncherPid; creation_ticks=$actualCreationTicks }
                }
            }
            $qemuCandidates = @($pids | Where-Object { $_.Name -match '(?i)qemu' -and $_.CommandLine -match [regex]::Escape($AvdName) })
            $attemptEvidence.qemu_candidate_pids = @($qemuCandidates | ForEach-Object { [int]$_.ProcessId })
            if ($qemuCandidates.Count -eq 0) { $attemptEvidence.result='NO_QEMU_CANDIDATE'; continue }
            $listener = @(Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique)
            if ($listener.Count -ne 1) { $attemptEvidence.result='LISTENER_NOT_UNIQUE'; $attemptEvidence.listener_pid=@($listener); continue }
            $attemptEvidence.listener_pid = [int]$listener[0]
            $relatedIds = [System.Collections.Generic.HashSet[int]]::new()
            if ($launcherProcess) { [void]$relatedIds.Add([int]$recordedLauncherPid) }
            foreach ($proc in $qemuCandidates) { [void]$relatedIds.Add([int]$proc.ProcessId) }
            $changed = $true
            while ($changed) { $changed = $false; foreach ($proc in $pids) { if ($relatedIds.Contains([int]$proc.ParentProcessId) -and $relatedIds.Add([int]$proc.ProcessId)) { $changed = $true } } }
            [void]$relatedIds.Add([int]$listener[0])
            $related = @($pids | Where-Object { $relatedIds.Contains([int]$_.ProcessId) })
            $attemptEvidence.candidate_pids = @($related | ForEach-Object { [int]$_.ProcessId })
            $topology = [System.Collections.Generic.List[object]]::new()
            $stale = $false
            foreach ($proc in $related) {
                $observation = Invoke-NativeJobProbe -Arguments @('job-process', $generation, [string]$proc.ProcessId)
                if (-not $observation.ok) {
                    if ($observation.stage -eq 'OpenProcess' -and [uint32]$observation.win32_error -eq 87) { $attemptEvidence.vanished_pids += [int]$proc.ProcessId; $stale=$true; break }
                    throw "Related PID $($proc.ProcessId) probe failed at $($observation.stage) (Win32 $($observation.win32_error)); containment is unproven."
                }
                if (-not $observation.job_member) { throw "Related live PID $($proc.ProcessId) is outside exact Job; containment failure." }
                $topology.Add([pscustomobject]@{ pid=[int]$proc.ProcessId; parent_pid=[int]$proc.ParentProcessId; image=$proc.Name; executable=$proc.ExecutablePath; command_line=$proc.CommandLine; creation=$proc.CreationDate; creation_ticks=[uint64]$observation.creation_ticks; exact_job_member=$true })
            }
            if ($stale) { $attemptEvidence.result='STALE_PROCESS_SNAPSHOT'; if ($attempt -lt $topologyLimit) { Start-Sleep -Milliseconds 50 }; continue }
            $listenerAfter = @(Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique)
            if ($listenerAfter.Count -ne 1 -or [int]$listenerAfter[0] -ne [int]$listener[0]) { $attemptEvidence.result='STALE_LISTENER'; $attemptEvidence.listener_changes=@($listenerAfter); if ($attempt -lt $topologyLimit) { Start-Sleep -Milliseconds 50 }; continue }
            $consoleProbe = Invoke-NativeJobProbe -Arguments @('process', [string]$listener[0])
            $consoleRow = @($topology | Where-Object { [int]$_.pid -eq [int]$listener[0] } | Select-Object -First 1)
            $attemptEvidence.listener_probe = [ordered]@{ ok=[bool]$consoleProbe.ok; stage=$consoleProbe.stage; win32_error=$consoleProbe.win32_error; creation_ticks=$consoleProbe.creation_ticks; topology_row_count=$consoleRow.Count; topology_creation_ticks=if ($consoleRow.Count -eq 1) { [uint64]$consoleRow[0].creation_ticks } else { $null } }
            if (-not $consoleProbe.ok -or $consoleRow.Count -ne 1 -or [uint64]$consoleProbe.creation_ticks -ne [uint64]$consoleRow[0].creation_ticks) { $attemptEvidence.result='STALE_LISTENER_IDENTITY'; if ($attempt -lt $topologyLimit) { Start-Sleep -Milliseconds 50 }; continue }
            $secondPids = @(Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,Name,ExecutablePath,CommandLine,CreationDate)
            $secondLauncher = $null
            if ($launcherWasLive) { $secondLauncher = $secondPids | Where-Object ProcessId -eq $recordedLauncherPid | Select-Object -First 1 }
            $secondQemu = @($secondPids | Where-Object { $_.Name -match '(?i)qemu' -and $_.CommandLine -match [regex]::Escape($AvdName) })
            $secondIds = [System.Collections.Generic.HashSet[int]]::new()
            if ($secondLauncher) { [void]$secondIds.Add([int]$recordedLauncherPid) }
            foreach ($proc in $secondQemu) { [void]$secondIds.Add([int]$proc.ProcessId) }
            $changed = $true
            while ($changed) { $changed=$false; foreach ($proc in $secondPids) { if ($secondIds.Contains([int]$proc.ParentProcessId) -and $secondIds.Add([int]$proc.ProcessId)) { $changed=$true } } }
            [void]$secondIds.Add([int]$listener[0])
            $secondRelated = @($secondPids | Where-Object { $secondIds.Contains([int]$_.ProcessId) })
            $probedIds = [System.Collections.Generic.HashSet[int]]::new()
            foreach ($row in $topology) { [void]$probedIds.Add([int]$row.pid) }
            $newIds = @($secondRelated | Where-Object { -not $probedIds.Contains([int]$_.ProcessId) } | ForEach-Object { [int]$_.ProcessId })
            $attemptEvidence.newly_appearing_pids = $newIds
            $listenerFinal = @(Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique)
            if ($secondQemu.Count -eq 0 -or $listenerFinal.Count -ne 1 -or [int]$listenerFinal[0] -ne [int]$listener[0] -or -not ($secondRelated | Where-Object { [int]$_.ProcessId -eq [int]$listener[0] }) -or $newIds.Count -gt 0) {
                $attemptEvidence.result='STALE_SECOND_SNAPSHOT'
                if ($listenerFinal.Count -ne 1 -or [int]$listenerFinal[0] -ne [int]$listener[0]) { $attemptEvidence.listener_changes=@($listenerFinal) }
                if ($attempt -lt $topologyLimit) { Start-Sleep -Milliseconds 50 }; continue
            }
            if ($launcherWasLive -and -not $secondLauncher) { $attemptEvidence.result='STALE_LAUNCHER_SNAPSHOT'; if ($attempt -lt $topologyLimit) { Start-Sleep -Milliseconds 50 }; continue }
            $attemptEvidence.result='STABLE'
            $report.process_topology = @($topology)
            $stableTopology = $true
        }
        if (-not $stableTopology) { $report.result='TOPOLOGY_OBSERVATION_UNSTABLE'; throw "Could not obtain a stable process topology after $topologyLimit bounded observations; containment remains unproven." }
        $topology = @($report.process_topology)
        $listener = @([int]$report.topology_observation_attempts[-1].listener_pid)
        $launchIdentity = $topology | Where-Object pid -eq $recordedLauncherPid | Select-Object -First 1
        $consoleIdentity = $topology | Where-Object pid -eq $listener[0] | Select-Object -First 1
        if ($launcherWasLive -and (-not $launchIdentity -or [uint64]$launchIdentity.creation_ticks -ne [uint64]$record.windows_job.process_creation_ticks -or -not $launchIdentity.exact_job_member)) { throw 'Live launcher identity or Job membership changed during topology capture.' }
        if (-not $consoleIdentity -or -not $consoleIdentity.exact_job_member) { throw 'Console listener owner is not a member of exact Job.' }
        if (-not ($topology | Where-Object { $_.image -match '(?i)qemu' -and $_.exact_job_member })) { throw 'No positively identified QEMU process inside exact Job.' }
        $report.console_owner_pid = [int]$listener[0]
        $report.console_owner_creation_ticks = [uint64]$consoleIdentity.creation_ticks
        $report.qemu_pid = [int](($topology | Where-Object { $_.image -match '(?i)qemu' -and $_.exact_job_member } | Select-Object -First 1).pid)
        $jobAfterTopology = Invoke-NativeJobProbe -Arguments @('job', $generation)
        if (-not $jobAfterTopology.ok -or [uint32]$jobAfterTopology.active_processes -eq 0) { throw 'Exact Job has no positively observed active processes after stable topology capture.' }
        $report.job_active_processes_after_topology = [uint32]$jobAfterTopology.active_processes
        $self = Invoke-NativeJobProbe -Arguments @('job-process', $generation, [string]$PID)
        if (-not $self.ok -or [uint32]$self.pid -ne [uint32]$PID -or [uint64]$self.creation_ticks -eq 0 -or [bool]$self.job_member) { throw 'Unrelated PowerShell negative Job membership control failed.' }
        $report.negative_control = $self

        $report.status_output = Invoke-EmuTrim -Arguments @('status', $serial, '--json') -Name 'status'
        $statusData = ConvertFrom-EmuTrimJson $report.status_output
        if ($statusData.serial -ne $serial -or $statusData.avd_name -ne $AvdName -or $statusData.identity -ne 'emulator' -or $statusData.ownership -ne 'managed' -or $statusData.boot_completed -ne $true) {
            throw 'Exact serial status did not prove managed AVD identity and boot completion.'
        }
        $listenerAfterAuth = @(Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess -Unique)
        if ($listenerAfterAuth.Count -ne 1 -or [int]$listenerAfterAuth[0] -ne $report.console_owner_pid) { throw 'Console listener owner changed during status authentication.' }
        $listenerObservation = Invoke-NativeJobProbe -Arguments @('process', [string]$listenerAfterAuth[0])
        if (-not $listenerObservation.ok -or [uint32]$listenerObservation.pid -ne [uint32]$listenerAfterAuth[0] -or [uint64]$listenerObservation.creation_ticks -ne [uint64]$report.console_owner_creation_ticks) { throw 'Console listener process identity changed or became unavailable during status authentication.' }
        $cleanupAuthorized = $true
        $report.stop_output = Invoke-EmuTrim -Arguments @('stop', $serial) -Name 'stop'
        $started = $false
        $after = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'post-stop-devices')
        $report.inventory_after = $after
        if (-not $after.adb_available) { throw 'ADB observation unavailable after stop; serial disappearance is unknown.' }
        if ($after.targets | Where-Object serial -eq $serial) { throw 'Exact ADB serial remains after stop.' }
        if (Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue) { throw "Console listener remains on port $port after stop." }
        $postStopProcesses = @()
        foreach ($captured in $report.process_topology) {
            $capturedPid = [uint32]$captured.pid
            $capturedTicks = [uint64]$captured.creation_ticks
            $observation = Invoke-NativeJobProbe -Arguments @('process', [string]$capturedPid)
            $classification = Get-PostStopProcessClassification -ExpectedPid $capturedPid -ExpectedCreationTicks $capturedTicks -Observation $observation
            $postStopProcesses += [pscustomobject][ordered]@{pid=$capturedPid;expected_creation_ticks=[string]$capturedTicks;actual_creation_ticks=if ($observation.ok) {[string]$observation.creation_ticks} else {$null};state=if ($observation.ok) {[string]$observation.state} else {$null};stage=if ($observation.ok) {$null} else {[string]$observation.stage};win32_error=if ($observation.ok -or $null -eq $observation.win32_error) {$null} else {[uint32]$observation.win32_error};wait_result=if ($null -eq $observation.wait_result) {$null} else {[uint32]$observation.wait_result};classification=$classification}
            $report.post_stop_process_observations = @($postStopProcesses)
            if ($classification -eq 'EXACT_OWNED_PROCESS_STILL_RUNNING_AFTER_RETIREMENT') { throw 'EXACT_OWNED_PROCESS_STILL_RUNNING_AFTER_RETIREMENT' }
            if ($classification -in @('observation_error','malformed_native_json')) { throw "Could not safely classify captured process PID $capturedPid after stop: $classification." }
        }
        $jobAfterStop = Invoke-NativeJobProbe -Arguments @('job', $generation)
        if (-not $jobAfterStop.ok) {
            if ($jobAfterStop.stage -ne 'OpenJobObject' -or [uint32]$jobAfterStop.win32_error -ne 2) { throw "Exact Job query failed after stop at $($jobAfterStop.stage) (Win32 $($jobAfterStop.win32_error)); quiescence unknown." }
            $report.job_quiescence = 'exact named Job absent after stop (record retained for review)'
        } else {
            $report.job_quiescence = "active_processes=$($jobAfterStop.active_processes)"
            if ([uint32]$jobAfterStop.active_processes -ne 0) { throw 'Exact Job still has active processes after stop.' }
        }
        $retired = Read-ExactReservationRecord -Port $port -Serial $serial -ExpectedAvdName $AvdName
        Assert-RetiredRecord -Read $retired -ActiveRecord $record
        $postInventory = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'post-stop-inventory')
        if ($postInventory.reservation_error) { throw "Post-stop reservation inspection failed: $($postInventory.reservation_error)" }
        $retiredRows = @($postInventory.reservations | Where-Object { $_.console_port -eq $port -and $_.state -eq 'retired' -and -not $_.quarantined })
        if ($retiredRows.Count -ne 1) { throw 'Post-stop inventory did not report the exact pair retired and not quarantined.' }
        if ($postInventory.targets.Count -ne 0) { throw 'ADB target inventory is not empty after stop.' }
        $stoppedAvd = @($postInventory.avds | Where-Object { $_.name -eq $AvdName -and $_.origin -eq 'managed' -and $_.ownership -eq 'managed' })
        if ($stoppedAvd.Count -ne 1 -or $stoppedAvd[0].state -ne 'stopped') { throw 'Managed AVD is not positively stopped after stop.' }
        if (@(Get-CimInstance Win32_Process | Where-Object { $_.Name -match '(?i)^(emulator|qemu).*\.exe$' -and $_.CommandLine -match [regex]::Escape($AvdName) }).Count -gt 0) { throw 'Matching Emulator/QEMU process remains after stop.' }
        $report.reuse_cycles += [pscustomobject][ordered]@{
            cycle=$cycleIndex; serial=$serial; console_port=$port; adb_port=($port+1)
            pre_record_state=if ($cycleIndex -eq 1) { $namespaceBefore.records[[string]$port].state } else { 'RETIRED' }
            pre_record_sha256=if ($cycleIndex -eq 1) { $namespaceBefore.records[[string]$port].sha256 } else { $report.reuse_cycles[0].post_stop_record_sha256 }
            start_output=$startOutput; boot_completed=[bool]$statusData.boot_completed
            active_record=$record; active_record_sha256=$readActive.Sha256
            job_generation=$generation; launcher_pid=$recordedLauncherPid; launcher_creation_ticks=[uint64]$record.windows_job.process_creation_ticks
            launcher_identity=[pscustomobject]@{pid=$recordedLauncherPid;creation_ticks=[uint64]$record.windows_job.process_creation_ticks}
            job_active_processes_initial=$report.job_active_processes
            topology_observation_attempts=$report.topology_observation_attempts; process_topology=$report.process_topology
            console_owner_pid=$report.console_owner_pid; console_owner_creation_ticks=$report.console_owner_creation_ticks; qemu_pid=$report.qemu_pid
            qemu_job_membership=([bool]($report.process_topology | Where-Object { $_.pid -eq $report.qemu_pid -and $_.exact_job_member })); console_owner_job_membership=([bool]($report.process_topology | Where-Object { $_.pid -eq $report.console_owner_pid -and $_.exact_job_member }))
            negative_control=$report.negative_control; job_active_processes_after_topology=$report.job_active_processes_after_topology
            status_output=$report.status_output; stop_output=$report.stop_output; post_stop_record=$retired.Record
            post_stop_record_sha256=$retired.Sha256; post_stop_inventory=$retiredRows[0]
            job_quiescence=$report.job_quiescence; post_stop_adb='exact serial absent'; post_stop_listener='absent'
            post_stop_process_observations=$postStopProcesses
            post_stop_processes='all captured exact processes terminated, absent, or PID-reused'
        }
        if ($cycleIndex -eq 1) { $cycleOneComplete = $true }
        if (-not $RunReuseRuntime) { $report.result = 'RUNTIME_EVIDENCE_CAPTURED_WITH_RETIREMENT' }
        }
        if ($RunReuseRuntime) {
            if ($report.reuse_cycles.Count -ne 2 -or $report.reuse_cycles[0].job_generation -ceq $report.reuse_cycles[1].job_generation -or
                (Test-SameLauncherIdentity $report.reuse_cycles[0].launcher_identity $report.reuse_cycles[1].launcher_identity)) {
                throw 'Two-cycle same-pair reuse identity proof failed.'
            }
            Assert-SamePair $report.reuse_cycles[0] $report.reuse_cycles[1]
            $namespaceAfter = [ordered]@{ manifest=(Get-FileHash -LiteralPath (Join-Path $namespaceRoot 'manifest.json') -Algorithm SHA256).Hash; records=@{} }
            foreach ($pairPort in 5554..5682 | Where-Object { $_ % 2 -eq 0 }) {
                $pairPath = Join-Path $namespaceRoot "$pairPort.lock"
                $afterHash = (Get-FileHash -LiteralPath $pairPath -Algorithm SHA256).Hash
                $afterRecord = Get-Content -LiteralPath $pairPath -Raw | ConvertFrom-Json -ErrorAction Stop
                $namespaceAfter.records[[string]$pairPort] = [ordered]@{sha256=$afterHash;state=$afterRecord.state;serial=$afterRecord.serial;avd_name=$afterRecord.avd.name;avd_path=$afterRecord.avd.path;windows_job=$afterRecord.windows_job}
            }
            Assert-NamespaceDiff $namespaceBefore $namespaceAfter $reusePort ([pscustomobject]@{Record=$report.reuse_cycles[1].post_stop_record;Sha256=$report.reuse_cycles[1].post_stop_record_sha256})
            $report.namespace_after = $namespaceAfter
            $report.result = 'RUNTIME_RETIREMENT_REUSE_PROVEN'
        }
    } finally { Pop-Location }
} catch {
    if ($report.result -ne 'TOPOLOGY_OBSERVATION_UNSTABLE') { $report.result = if (-not $RunRuntime -and -not $RunReuseRuntime) { 'PREFLIGHT_FAILED' } else { 'BLOCKED' } }
    $firstFailure = $_.Exception.Message
    $report.errors.Add($firstFailure)
    if ($RunRuntime -or $RunReuseRuntime) {
        try {
            $report.failure_snapshot_before_cleanup = Get-ReservationNamespaceSnapshot
            if ($report.serial -match '^emulator-(\d+)$') {
                $failurePort = [int]$Matches[1]
                $failureRecord = Read-ExactReservationRecord -Port $failurePort -Serial $report.serial -ExpectedAvdName $AvdName
                $report.failure_current_record_before_cleanup = [ordered]@{path=$failureRecord.Path;sha256=$failureRecord.Sha256;record=$failureRecord.Record}
            }
        } catch { $report.errors.Add("Failure-state snapshot before cleanup failed: $($_.Exception.Message)") }
    }
    if ($started -and $cleanupAuthorized -and $report.serial -and -not $report.stop_output) {
        try { $report.stop_output = Invoke-EmuTrim -Arguments @('stop', $report.serial) -Name 'cleanup-stop-after-failure' }
        catch { $report.errors.Add("Exact-serial cleanup stop failed: $($_.Exception.Message)") }
    } elseif ($started -and -not $cleanupAuthorized) {
        $report.errors.Add('Unresolved safety incident: runtime identity was not fully authenticated; no cleanup stop was issued.')
    }
    if ($RunRuntime -or $RunReuseRuntime) {
        try {
            $report.failure_snapshot_after_cleanup = Get-ReservationNamespaceSnapshot
            if ($report.serial -match '^emulator-(\d+)$') {
                $failurePort = [int]$Matches[1]
                $failureRecord = Read-ExactReservationRecord -Port $failurePort -Serial $report.serial -ExpectedAvdName $AvdName
                $report.failure_current_record_after_cleanup = [ordered]@{path=$failureRecord.Path;sha256=$failureRecord.Sha256;record=$failureRecord.Record}
            }
        } catch { $report.errors.Add("Failure-state snapshot after cleanup failed: $($_.Exception.Message)") }
    }
    Write-Host "BLOCKED: $firstFailure" -ForegroundColor Red
} finally {
    try { Save-Evidence } catch { Write-Warning "Could not save evidence: $($_.Exception.Message)" }
}

if ($report.result -in @('BLOCKED','PREFLIGHT_FAILED')) { exit 1 }
