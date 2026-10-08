[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[0-9a-f]{40}$')]
    [string] $ExpectedSha,

    [string] $ManagedRoot = (Join-Path $env:USERPROFILE '.emutrim-testlab'),
    [string] $AvdName,
    [switch] $PreflightOnly,
    [switch] $RunRuntime,
    [switch] $RunReuseRuntime
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$binary = Join-Path $repo 'target\release\emutrim.exe'
$evidenceRoot = Join-Path $ManagedRoot 'evidence'
$null = New-Item -ItemType Directory -Path $evidenceRoot -Force
$started = $false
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
    launch_process = $null
    job_active_processes = $null
    process_topology = @()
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
    New-Item -ItemType Directory -Path $evidenceRoot -Force | Out-Null
    $json = $report | ConvertTo-Json -Depth 12
    $jsonName = if ($RunReuseRuntime) { 'et22-reuse-runtime-evidence.json' } else { 'et22-runtime-evidence.json' }
    $markdownName = if ($RunReuseRuntime) { 'et22-reuse-runtime-evidence.md' } else { 'et22-runtime-evidence.md' }
    Set-Content -LiteralPath (Join-Path $evidenceRoot $jsonName) -Value $json -Encoding utf8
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
    Set-Content -LiteralPath (Join-Path $evidenceRoot $markdownName) -Value $lines -Encoding utf8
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
    if ($null -eq $observation.ok) { throw 'Native Job probe JSON has no ok field.' }
    return $observation
}

function Initialize-JobProbe {
    $evidenceFull = [IO.Path]::GetFullPath($evidenceRoot).TrimEnd('\')
    $basePath = Join-Path $evidenceFull "et22-job-probe-$ExpectedSha"
    $script:probeSourcePath = [IO.Path]::GetFullPath("$basePath.c")
    $objectPath = [IO.Path]::GetFullPath("$basePath.obj")
    $script:probeExecutablePath = [IO.Path]::GetFullPath("$basePath.exe")
    $evidencePrefix = $evidenceFull + '\'
    foreach ($path in @($script:probeSourcePath, $objectPath, $script:probeExecutablePath)) {
        if (-not $path.StartsWith($evidencePrefix, [StringComparison]::OrdinalIgnoreCase) -or [IO.Path]::GetDirectoryName($path) -ine $evidenceFull) { throw "Native probe path escapes evidence root: $path" }
        $systemTemp = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\'
        if ($path.StartsWith($systemTemp, [StringComparison]::OrdinalIgnoreCase)) { throw "Native probe path is beneath system Temp: $path" }
        if (Test-Path -LiteralPath $path) {
            $existing = Get-Item -LiteralPath $path -Force
            if ($existing.PSIsContainer) { throw "Native probe artifact is not a regular file: $path" }
            Remove-Item -LiteralPath $path -Force -ErrorAction Stop
        }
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
    HANDLE process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, FALSE, pid);
    if (!process) { printf("{\"ok\":false,\"stage\":\"OpenProcess\",\"win32_error\":%lu}\n", GetLastError()); return 0; }
    FILETIME creation, exited, kernel, user;
    if (!GetProcessTimes(process, &creation, &exited, &kernel, &user)) { DWORD e=GetLastError(); CloseHandle(process); printf("{\"ok\":false,\"stage\":\"GetProcessTimes\",\"win32_error\":%lu}\n", e); return 0; }
    ULARGE_INTEGER ticks; ticks.LowPart=creation.dwLowDateTime; ticks.HighPart=creation.dwHighDateTime; CloseHandle(process);
    printf("{\"ok\":true,\"pid\":%lu,\"creation_ticks\":\"%llu\"}\n", pid, (unsigned long long)ticks.QuadPart); return 0;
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
    if ($firstTicks -eq 0 -or $firstTicks -ne $secondTicks) { throw 'Native process smoke test returned zero or unstable creation ticks.' }
    $report.probe_smoke_first = $first
    $report.probe_smoke_second = $second
    $report.job_probe = 'PASS'; $report.probe_process_pid = [int]$PID; $report.probe_creation_ticks = $firstTicks
}

try {
    if (@([bool]$PreflightOnly,[bool]$RunRuntime,[bool]$RunReuseRuntime | Where-Object { $_ }).Count -gt 1) { throw 'Choose exactly one of -PreflightOnly, -RunRuntime, or -RunReuseRuntime.' }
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
        if ($report.avd.state -eq 'running') { throw 'Selected managed AVD is already running; script will not adopt it.' }
        if (-not (Test-Path -LiteralPath $managedAdb)) { throw "Managed ADB missing: $managedAdb" }
        if ($report.adb -notmatch 'Android Debug Bridge version') { $report.adb = ((Invoke-NativeCaptured -File $adb -Arguments @('version')).Output -join "`n").Trim() }
        $devicesResult = Invoke-NativeCaptured -File $managedAdb -Arguments @('devices')
        if ($devicesResult.ExitCode -ne 0) { throw "Managed ADB server/device query failed ($($devicesResult.ExitCode))." }
        $devices = $devicesResult.Output -join "`n"
        if ($devices -match '(?m)^emulator-\d+\s+device\s*$') { throw 'An emulator transport is already online; runtime mutation refused.' }

        $reusePort = $null
        $cycleCount = if ($RunReuseRuntime) { 2 } else { 1 }
        $namespaceRoot = Join-Path $env:LOCALAPPDATA 'EmuTrim\reservations-v1'
        $namespaceBefore = [ordered]@{ manifest=(Get-FileHash -LiteralPath (Join-Path $namespaceRoot 'manifest.json') -Algorithm SHA256).Hash; records=@{} }
        foreach ($pairPort in 5554..5682 | Where-Object { $_ % 2 -eq 0 }) {
            $pairPath = Join-Path $namespaceRoot "$pairPort.lock"
            if (-not (Test-Path -LiteralPath $pairPath -PathType Leaf)) { throw "Registered reservation file missing during namespace snapshot: $pairPath" }
            $pairRecord = Get-Content -LiteralPath $pairPath -Raw | ConvertFrom-Json -ErrorAction Stop
            if ([int]$pairRecord.port -ne $pairPort -or [string]$pairRecord.serial -cne "emulator-$pairPort") { throw "Invalid exact reservation record in namespace snapshot: $pairPath" }
            $namespaceBefore.records[[string]$pairPort] = [ordered]@{ sha256=(Get-FileHash -LiteralPath $pairPath -Algorithm SHA256).Hash; state=$pairRecord.state; serial=$pairRecord.serial; avd_name=$pairRecord.avd.name; avd_path=$pairRecord.avd.path; windows_job=$pairRecord.windows_job }
        }
        $report.namespace_before = $namespaceBefore
        for ($cycleIndex = 1; $cycleIndex -le $cycleCount; $cycleIndex++) {
        $script:activeLogPrefix = if ($RunReuseRuntime) { "reuse-cycle$cycleIndex-" } else { '' }
        $report.process_topology = @(); $report.topology_observation_attempts = @(); $report.reservation = $null; $report.stop_output = $null; $report.status_output = $null; $report.serial = $null
        $report.start_output = $null; $report.start_cli_exited = $false
        if ($RunReuseRuntime -and $cycleIndex -eq 2) {
            $retiredBefore = Read-ExactReservationRecord -Port $reusePort -Serial "emulator-$reusePort" -ExpectedAvdName $AvdName
            if ($retiredBefore.Sha256 -cne $report.reuse_cycles[0].post_stop_record_sha256 -or $retiredBefore.Record.state -cne 'RETIRED' -or $retiredBefore.Record.windows_job.generation -cne $report.reuse_cycles[0].job_generation) { throw 'Cycle 1 RETIRED authority changed before cycle 2.' }
            $between = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'between-cycle-devices')
            if (-not $between.adb_available -or $between.targets.Count -ne 0) { throw 'Between-cycle ADB inventory is unavailable or nonempty.' }
            if (Get-NetTCPConnection -State Listen -LocalPort $reusePort -ErrorAction SilentlyContinue) { throw 'Between-cycle console listener remains.' }
            $managedAdbNow = Join-Path (Join-Path $ManagedRoot 'managed\sdk') 'platform-tools\adb.exe'
            $adbNow = Invoke-NativeCaptured -File $managedAdbNow -Arguments @('devices')
            if ($adbNow.ExitCode -ne 0 -or ($adbNow.Output -join "`n") -match '(?m)^emulator-\d+\s+device\s*$') { throw 'Between-cycle managed ADB observation failed or found an emulator target.' }
            if (@(Get-CimInstance Win32_Process | Where-Object { $_.Name -match '(?i)^(emulator|qemu).*\.exe$' -and $_.CommandLine -match [regex]::Escape($AvdName) }).Count -gt 0) { throw 'Between-cycle matching Emulator/QEMU process remains.' }
            $managedBetween = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'between-cycle-managed-state')
            $managedState = @($managedBetween.avds | Where-Object { $_.name -eq $AvdName -and $_.origin -eq 'managed' -and $_.ownership -eq 'managed' })
            if ($managedState.Count -ne 1 -or $managedState[0].state -ne 'stopped') { throw 'Between-cycle managed AVD is not positively stopped.' }
        }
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
        if ($RunReuseRuntime) {
            if ($cycleIndex -eq 1) {
                $reusePort = $port
                $prior = $namespaceBefore.records[[string]$port]
                if ($prior.state -cne 'SAFE_ABORT') { throw "Cycle 1 selected pair $port was $($prior.state), expected SAFE_ABORT; no historical or unexplained RETIRED state is accepted." }
            } elseif ($port -ne $reusePort -or $serial -cne "emulator-$reusePort") {
                try { $null = Invoke-EmuTrim -Arguments @('stop', $serial) -Name 'wrong-pair-cleanup-stop'; $started = $false } catch { $report.errors.Add("Exact-serial cleanup of wrong cycle-2 pair failed: $($_.Exception.Message)") }
                throw "Same-pair reuse failed: cycle 2 selected $port/$serial after cycle 1 selected $reusePort."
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
        if ($RunReuseRuntime -and $cycleIndex -eq 2) {
            if ($record.windows_job.generation -ceq $report.reuse_cycles[0].job_generation) { throw 'Cycle 2 reused cycle 1 Job generation.' }
            $launcherB = [pscustomobject]@{ pid=[uint32]$record.windows_job.process_id; creation_ticks=[uint64]$record.windows_job.process_creation_ticks }
            if (Test-SameLauncherIdentity $report.reuse_cycles[0].launcher_identity $launcherB) { throw 'Cycle 2 reused the exact cycle 1 launcher identity.' }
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
        $report.stop_output = Invoke-EmuTrim -Arguments @('stop', $serial) -Name 'stop'
        $started = $false
        $after = ConvertFrom-EmuTrimJson (Invoke-EmuTrim -Arguments @('devices', '--json') -Name 'post-stop-devices')
        $report.inventory_after = $after
        if (-not $after.adb_available) { throw 'ADB observation unavailable after stop; serial disappearance is unknown.' }
        if ($after.targets | Where-Object serial -eq $serial) { throw 'Exact ADB serial remains after stop.' }
        if (Get-NetTCPConnection -State Listen -LocalPort $port -ErrorAction SilentlyContinue) { throw "Console listener remains on port $port after stop." }
        $stillAlive = @()
        foreach ($captured in $report.process_topology) {
            $capturedPid = [uint32]$captured.pid
            $capturedTicks = [uint64]$captured.creation_ticks
            $observation = Invoke-NativeJobProbe -Arguments @('process', [string]$capturedPid)
            if (-not $observation.ok) { if ($observation.stage -eq 'OpenProcess' -and [uint32]$observation.win32_error -eq 87) { continue }; throw "Could not observe captured process PID $capturedPid after stop at $($observation.stage) (Win32 $($observation.win32_error))." }
            if ([uint32]$observation.pid -ne $capturedPid -or [uint64]$observation.creation_ticks -eq 0) { throw "Malformed process identity observation for captured PID $capturedPid after stop." }
            if ([uint64]$observation.creation_ticks -eq $capturedTicks) { $stillAlive += $capturedPid }
        }
        if ($stillAlive.Count -gt 0) { throw "Owned process(es) remain after stop: $($stillAlive -join ', ')." }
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
            post_stop_processes='all captured identities absent'
        }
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
