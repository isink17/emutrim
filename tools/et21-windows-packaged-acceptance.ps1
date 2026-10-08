[CmdletBinding()]
param(
    [switch] $ValidatePackage,
    [switch] $PreflightOnly,
    [switch] $RunAcceptance,
    [string] $PackageZip,
    [string] $PackageSidecar,
    [string] $ExpectedExecutableSha256,
    [string] $PreflightExecutable,
    [string] $ExpectedPreflightExecutableSha256,
    [string] $EvidenceParent,
    [string] $AuthorityConfig,
    [string] $RuntimePlan,
    [string] $AuthorizationFile
)

$ErrorActionPreference = 'Stop'
$script:Et21RepoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$script:Et21AttemptId = [guid]::NewGuid().ToString('N')

function Get-ET21FullPath([string] $Path) {
    return [IO.Path]::GetFullPath((Resolve-Path -LiteralPath $Path).Path)
}

function Get-ET21Hash([string] $Path) {
    return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

function Write-ET21CreateOnly([string] $Path, [string] $Text) {
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($Text)
    $stream = [IO.File]::Open($Path, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $stream.Write($bytes, 0, $bytes.Length) } finally { $stream.Dispose() }
}

function Assert-ET21Mode {
    param([bool] $Validate, [bool] $Preflight, [bool] $Acceptance)
    if (@(@($Validate, $Preflight, $Acceptance) | Where-Object { $_ }).Count -ne 1) {
        throw 'Select exactly one mode: -ValidatePackage, -PreflightOnly, or -RunAcceptance.'
    }
}

function ConvertTo-ET21WindowsArgument([string] $Value) {
    if ($Value.Length -gt 0 -and $Value -notmatch '[\s"]') { return $Value }
    $builder = [Text.StringBuilder]::new('"')
    $slashes = 0
    foreach ($character in $Value.ToCharArray()) {
        if ($character -eq '\') { $slashes++; continue }
        if ($character -eq '"') {
            [void]$builder.Append(('\' * (($slashes * 2) + 1)))
            [void]$builder.Append('"')
        } else {
            if ($slashes -gt 0) { [void]$builder.Append(('\' * $slashes)) }
            [void]$builder.Append($character)
        }
        $slashes = 0
    }
    if ($slashes -gt 0) { [void]$builder.Append(('\' * ($slashes * 2))) }
    [void]$builder.Append('"')
    return $builder.ToString()
}

function Test-ET21ArchiveEntries {
    param([string[]] $Names)
    $expected = @('emutrim.exe', 'LICENSE', 'README.md', 'THIRD_PARTY_NOTICES.md')
    $seen = [Collections.Generic.HashSet[string]]::new([StringComparer]::Ordinal)
    $seenFolded = [Collections.Generic.HashSet[string]]::new([StringComparer]::OrdinalIgnoreCase)
    foreach ($name in $Names) {
        if ([string]::IsNullOrWhiteSpace($name) -or $name.Contains('\') -or $name.Contains(':') -or $name.StartsWith('/') -or $name.Contains([char]0)) {
            throw "Unsafe package entry path: $name"
        }
        $parts = $name.Split('/')
        if (@($parts | Where-Object { $_ -eq '' -or $_ -eq '.' -or $_ -eq '..' }).Count -gt 0) { throw "Unsafe package entry path: $name" }
        if (-not $seenFolded.Add($name)) { throw "Duplicate package entry: $name" }
        [void]$seen.Add($name)
    }
    if ($Names.Count -ne $expected.Count -or @($expected | Where-Object { -not $seen.Contains($_) }).Count -gt 0) {
        throw "Package must contain exactly: $($expected -join ', ')"
    }
}

function Assert-ET21ExtractedExecutable {
    param([string] $Executable, [string] $ExtractionRoot)
    $exe = [IO.Path]::GetFullPath($Executable)
    $root = [IO.Path]::GetFullPath($ExtractionRoot).TrimEnd('\') + '\'
    if (-not $exe.StartsWith($root, [StringComparison]::OrdinalIgnoreCase) -or [IO.Path]::GetFileName($exe) -cne 'emutrim.exe') {
        throw "Executable is not the exact extracted package binary: $exe"
    }
    $dev = [IO.Path]::GetFullPath((Join-Path $script:Et21RepoRoot 'target\release\emutrim.exe'))
    if ($exe -ieq $dev -or $exe.StartsWith([IO.Path]::GetFullPath($script:Et21RepoRoot).TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) {
        throw 'Refusing a development-checkout executable path.'
    }
}

function Assert-ET21Sidecar {
    param([string] $Zip, [string] $Sidecar)
    $text = Get-Content -LiteralPath $Sidecar -Raw
    $expected = [regex]::Match($text, '(?im)^\s*([0-9a-f]{64})\s+\*?(.+?)\s*$')
    if (-not $expected.Success -or [IO.Path]::GetFileName($expected.Groups[2].Value) -cne [IO.Path]::GetFileName($Zip)) { throw 'Package SHA256 sidecar does not bind this ZIP filename and digest.' }
    $actual = Get-ET21Hash $Zip
    if ($actual -cne $expected.Groups[1].Value.ToLowerInvariant()) { throw 'Package SHA256 does not match sidecar.' }
    return $actual
}

function Invoke-ET21Native {
    param([string] $File, [string[]] $Arguments, [string] $LogPath, [int] $TimeoutSeconds = 30, [string] $WorkingDirectory, [hashtable] $Environment)
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = [IO.Path]::GetFullPath($File)
    $start.WorkingDirectory = if ($WorkingDirectory) { $WorkingDirectory } else { Split-Path -Parent $start.FileName }
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.Arguments = (@($Arguments | ForEach-Object { ConvertTo-ET21WindowsArgument ([string]$_) }) -join ' ')
    if ($Environment) { foreach ($key in $Environment.Keys) { $start.EnvironmentVariables[$key] = [string]$Environment[$key] } }
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    if (-not $process.Start()) { throw "Could not start exact executable: $File" }
    $outTask = $process.StandardOutput.ReadToEndAsync()
    $errTask = $process.StandardError.ReadToEndAsync()
    if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
        try { $process.Kill() } catch { }
        throw "Command exceeded ${TimeoutSeconds}s: $File $($Arguments -join ' ')"
    }
    $process.WaitForExit()
    $stdout = $outTask.GetAwaiter().GetResult()
    $stderr = $errTask.GetAwaiter().GetResult()
    Write-ET21CreateOnly -Path $LogPath -Text ("STDOUT`r`n$stdout`r`nSTDERR`r`n$stderr`r`nEXIT=$($process.ExitCode)`r`n")
    return [pscustomobject]@{ ExitCode=$process.ExitCode; Output=$stdout; Error=$stderr; Pid=$process.Id }
}

function New-ET21EvidenceRoot {
    param([string] $Parent, [string] $Mode)
    if (-not $Parent) { $Parent = Join-Path $env:LOCALAPPDATA 'EmuTrim\ET-21-evidence' }
    $parentFull = [IO.Path]::GetFullPath($Parent)
    [IO.Directory]::CreateDirectory($parentFull) | Out-Null
    $path = Join-Path $parentFull "$Mode-$script:Et21AttemptId"
    if (Test-Path -LiteralPath $path) { throw "Unique evidence path already exists: $path" }
    New-Item -ItemType Directory -Path $path -ErrorAction Stop | Out-Null
    return $path
}

function Save-ET21Evidence {
    param([string] $Root, $Report)
    $Report.finished_utc = [DateTime]::UtcNow.ToString('o')
    $jsonPath = Join-Path $Root 'evidence.json'
    $mdPath = Join-Path $Root 'evidence.md'
    Write-ET21CreateOnly $jsonPath ($Report | ConvertTo-Json -Depth 20)
    $lines = @('# ET-21 Windows packaged acceptance evidence', '', "- Result: $($Report.result)", "- Attempt: $($Report.attempt_id)", "- Source SHA: $($Report.source_sha)", "- Package version: $($Report.package_version)", "- ZIP SHA-256: $($Report.package_sha256)", "- Executable SHA-256: $($Report.executable_sha256)", "- Extraction: $($Report.extraction_path)", "- Runtime launched: $($Report.emulator_launches)", '', 'Full observations and command logs are adjacent.')
    Write-ET21CreateOnly $mdPath ($lines -join "`r`n")
    $entries = Get-ChildItem -LiteralPath $Root -File | Sort-Object Name | ForEach-Object { [ordered]@{ path=$_.Name; sha256=(Get-ET21Hash $_.FullName); length=$_.Length } }
    Write-ET21CreateOnly (Join-Path $Root 'SHA256SUMS.json') (@{ schema=1; files=@($entries); manifest_excludes_itself=$true } | ConvertTo-Json -Depth 8)
}

function Invoke-ET21PackageValidation {
    param([string] $ZipPath, [string] $SidecarPath, [string] $ExeHash, [string] $EvidenceParentPath)
    if (-not $ZipPath -or -not $SidecarPath -or -not $ExeHash) { throw 'Package validation requires -PackageZip, -PackageSidecar, and -ExpectedExecutableSha256.' }
    $zip = Get-ET21FullPath $ZipPath
    $sidecar = Get-ET21FullPath $SidecarPath
    $evidence = New-ET21EvidenceRoot $EvidenceParentPath 'package-validation'
    $report = [ordered]@{ schema=1; attempt_id=$script:Et21AttemptId; started_utc=[DateTime]::UtcNow.ToString('o'); evidence_path=$evidence; source_sha=$null; runner_source_sha=$null; package_version='development-fixture-not-v1.0-rc'; package_sha256=$null; sidecar_sha256=(Get-ET21Hash $sidecar); executable_sha256=$null; archive_entries=@(); extraction_path=$null; commands=@(); emulator_launches=0; result='PACKAGE_VALIDATION_FAILED'; errors=@() }
    try {
        $report.runner_source_sha = (git -C $script:Et21RepoRoot rev-parse HEAD).Trim()
        $report.source_sha = (git -C $script:Et21RepoRoot rev-list -n 1 v0.7.0).Trim()
        $report.package_sha256 = Assert-ET21Sidecar $zip $sidecar
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [IO.Compression.ZipFile]::OpenRead($zip)
        try {
            $names = @($archive.Entries | ForEach-Object { $_.FullName })
            Test-ET21ArchiveEntries $names
            $extract = Join-Path $evidence 'extracted-package'
            if (Test-Path -LiteralPath $extract) { throw "Extraction path already exists: $extract" }
            [IO.Directory]::CreateDirectory($extract) | Out-Null
            foreach ($entry in $archive.Entries) {
                $destination = Join-Path $extract $entry.FullName
                $fullDestination = [IO.Path]::GetFullPath($destination)
                $prefix = [IO.Path]::GetFullPath($extract).TrimEnd('\') + '\'
                if (-not $fullDestination.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) { throw "Archive entry escapes extraction root: $($entry.FullName)" }
                $input = $entry.Open()
                try {
                    $output = [IO.File]::Open($fullDestination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
                    try { $input.CopyTo($output) } finally { $output.Dispose() }
                } finally { $input.Dispose() }
            }
        } finally { $archive.Dispose() }
        $exe = Join-Path $extract 'emutrim.exe'
        Assert-ET21ExtractedExecutable -Executable $exe -ExtractionRoot $extract
        $actualExeHash = Get-ET21Hash $exe
        $report.executable_sha256 = $actualExeHash
        if ($actualExeHash -cne $ExeHash.ToLowerInvariant()) { throw 'Extracted executable SHA256 does not match the expected package identity.' }
        $report.archive_entries = @(Get-ChildItem -LiteralPath $extract -File | Sort-Object Name | ForEach-Object { [ordered]@{ name=$_.Name; sha256=(Get-ET21Hash $_.FullName); length=$_.Length } })
        $report.extraction_path = $extract
        $version = Invoke-ET21Native $exe @('--version') (Join-Path $evidence 'version.log') 30
        if ($version.ExitCode -ne 0 -or $version.Output -notmatch '^emutrim 0\.7\.0\s*$') { throw 'Packaged --version did not report the 0.7.0 development fixture.' }
        $help = Invoke-ET21Native $exe @('--help') (Join-Path $evidence 'help.log') 30
        if ($help.ExitCode -ne 0 -or $help.Output -notmatch 'Usage|usage') { throw 'Packaged --help failed.' }
        $managedRoot = Join-Path $evidence 'managed-root-fixture'
        $root = Invoke-ET21Native $exe @('managed','root') (Join-Path $evidence 'managed-root.log') 30 $null @{ EMUTRIM_HOME=$managedRoot }
        if ($root.ExitCode -ne 0 -or $root.Output -notmatch [regex]::Escape($managedRoot)) { throw 'Packaged managed root did not honor the isolated smoke-test value.' }
        $report.package_version = '0.7.0 (development fixture; not v1.0 release candidate)'
        $report.commands = @('--version','--help','managed root')
        $report.result = 'PACKAGE_VALIDATION_PASS'
    } catch {
        $report.errors += $_.Exception.Message
    } finally {
        Save-ET21Evidence $evidence $report
    }
    [pscustomobject]$report
}

function Get-ET21KnownFolderLocalAppData {
    if (-not ('ET21.KnownFolder' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class ET21KnownFolder {
  [DllImport("shell32.dll", CharSet=CharSet.Unicode, PreserveSig=true)]
  private static extern int SHGetKnownFolderPath(ref Guid folderId, uint flags, IntPtr token, out IntPtr path);
  [DllImport("ole32.dll")] private static extern void CoTaskMemFree(IntPtr value);
  public static string LocalAppData() {
    Guid id = new Guid("F1B32785-6FBA-4FCF-9D55-7B8E7F157091"); IntPtr p;
    int hr=SHGetKnownFolderPath(ref id,0,IntPtr.Zero,out p);
    if(hr<0) Marshal.ThrowExceptionForHR(hr);
    try { return Marshal.PtrToStringUni(p); } finally { CoTaskMemFree(p); }
  }
}
'@
    }
    return [ET21KnownFolder]::LocalAppData()
}

function Get-ET21NativeProcessObservation {
    param([uint32] $ProcessId, [string] $JobGeneration)
    if (-not ('ET21.NativeObserver' -as [type])) {
        Add-Type -TypeDefinition @'
namespace ET21 {
using System;
using System.Runtime.InteropServices;
public static class NativeObserver {
  [StructLayout(LayoutKind.Sequential)] private struct FT { public uint Low; public uint High; }
  [StructLayout(LayoutKind.Sequential)] private struct JobAccounting { public long User; public long Kernel; public long PeriodUser; public long PeriodKernel; public uint Faults; public uint Total; public uint Active; public uint Terminated; }
  public sealed class Observation { public bool ok; public uint pid; public ulong creation_ticks; public string state; public string generation; public bool? job_member; public uint? active_processes; public string stage; public int win32_error; }
  [DllImport("kernel32.dll", SetLastError=true)] private static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
  [DllImport("kernel32.dll", SetLastError=true)] private static extern bool GetProcessTimes(IntPtr process, out FT creation, out FT exit, out FT kernel, out FT user);
  [DllImport("kernel32.dll", SetLastError=true)] private static extern uint WaitForSingleObject(IntPtr handle, uint milliseconds);
  [DllImport("kernel32.dll", SetLastError=true)] private static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] private static extern IntPtr OpenJobObject(uint access, bool inherit, string name);
  [DllImport("kernel32.dll", SetLastError=true)] private static extern bool QueryInformationJobObject(IntPtr job, int infoClass, out JobAccounting info, uint length, IntPtr returned);
  [DllImport("kernel32.dll")] private static extern bool CloseHandle(IntPtr handle);
  public static Observation Observe(uint pid, string generation) {
    var result=new Observation(); result.pid=pid; result.generation=generation;
    IntPtr process=OpenProcess(0x1000|0x00100000,false,pid);
    if(process==IntPtr.Zero){result.stage="OpenProcess";result.win32_error=Marshal.GetLastWin32Error();return result;}
    try {
      FT c,e,k,u;
      if(!GetProcessTimes(process,out c,out e,out k,out u)){result.stage="GetProcessTimes";result.win32_error=Marshal.GetLastWin32Error();return result;}
      result.creation_ticks=((ulong)c.High<<32)|c.Low;
      uint wait=WaitForSingleObject(process,0);
      if(wait==0) result.state="exited"; else if(wait==0x102) result.state="running"; else {result.stage="WaitForSingleObject";result.win32_error=Marshal.GetLastWin32Error();return result;}
      if(!String.IsNullOrEmpty(generation)) {
        if(generation.Length!=32){result.stage="InvalidJobGeneration";result.win32_error=87;return result;}
        IntPtr job=OpenJobObject(0x0004,false,"Local\\EmuTrim-v1-"+generation);
        if(job==IntPtr.Zero){result.stage="OpenJobObject";result.win32_error=Marshal.GetLastWin32Error();return result;}
        try { bool member; if(!IsProcessInJob(process,job,out member)){result.stage="IsProcessInJob";result.win32_error=Marshal.GetLastWin32Error();return result;} result.job_member=member;
          JobAccounting accounting; if(!QueryInformationJobObject(job,1,out accounting,(uint)Marshal.SizeOf(typeof(JobAccounting)),IntPtr.Zero)){result.stage="QueryInformationJobObject";result.win32_error=Marshal.GetLastWin32Error();return result;} result.active_processes=accounting.Active;
        } finally { CloseHandle(job); }
      }
      result.ok=true; return result;
    } finally { CloseHandle(process); }
  }
}
}
'@
    }
    return [ET21.NativeObserver]::Observe($ProcessId, $JobGeneration)
}

function Get-ET21ReservationSnapshot {
    param([string] $Root)
    $snapshot = [ordered]@{ root=$Root; exists=(Test-Path -LiteralPath $Root -PathType Container); files=@{} }
    if (-not $snapshot.exists) { return $snapshot }
    $manifestPath = Join-Path $Root 'manifest.json'
    $manifest = if (Test-Path -LiteralPath $manifestPath -PathType Leaf) { Get-Content -LiteralPath $manifestPath -Raw | ConvertFrom-Json -ErrorAction Stop } else { $null }
    foreach ($file in Get-ChildItem -LiteralPath $Root -File | Sort-Object Name) {
        $item = [ordered]@{ sha256=(Get-ET21Hash $file.FullName); length=$file.Length; last_write_utc=$file.LastWriteTimeUtc.ToString('o') }
        if ($file.Name -eq 'manifest.json') { $item.registered_file_identity_checked_by_production_observer=$true }
        elseif ($file.Name -match '^(\d+)\.lock$' -and $manifest) {
            $port = [int]$Matches[1]
            $index = [int](($port - 5554) / 2)
            if ($index -lt 0 -or $index -ge @($manifest.pairs).Count) { throw "Reservation file is outside the registered port range: $($file.Name)" }
            $item.file_identity = $manifest.pairs[$index] | ConvertTo-Json -Compress
            $item.record = Get-Content -LiteralPath $file.FullName -Raw | ConvertFrom-Json -ErrorAction Stop
        }
        $snapshot.files[$file.Name] = $item
    }
    return $snapshot
}

function Assert-ET21ReservationUnchanged {
    param($Before, $After, [string] $SelectedName)
    if ($Before.files.Count -ne $After.files.Count) { throw 'Unexpected reservation file-set change.' }
    foreach ($name in $Before.files.Keys) {
        if ($name -eq $SelectedName) { continue }
        if (-not $After.files.Contains($name) -or $Before.files[$name].sha256 -cne $After.files[$name].sha256) { throw "Unexpected reservation change: $name" }
    }
    foreach ($name in $After.files.Keys) { if (-not $Before.files.Contains($name)) { throw "Unexpected reservation addition: $name" } }
}

function Assert-ET21PairAuthority {
    param($Config, $Snapshot, [string] $RecordName)
    if ($Config.mode -cne 'AuthorizedRetiredPair' -or $Config.approved -ne $true -or [string]::IsNullOrWhiteSpace([string]$Config.authorization_id)) { throw 'Authorized RETIRED pair mode requires explicit approval and authorization_id.' }
    if ([int]$Config.console_port -ne 5574 -or [int]$Config.adb_port -ne 5575) { throw 'Only the explicitly proposed 5574/5575 pair may be described by this runner.' }
    if (-not $Config.expected_record_sha256 -or -not $Config.expected_file_identity) { throw 'Pair authority must include exact expected record SHA256 and registered file identity.' }
    if (-not $Snapshot.files.Contains($RecordName)) { throw 'Expected reservation record is absent.' }
    if ($Snapshot.files[$RecordName].sha256 -cne [string]$Config.expected_record_sha256 -or $Snapshot.files[$RecordName].file_identity -cne ($Config.expected_file_identity | ConvertTo-Json -Compress)) { throw 'Reservation record identity/hash mismatch.' }
    if ($Snapshot.files[$RecordName].record.state -cne 'RETIRED' -or [int]$Snapshot.files[$RecordName].record.port -ne 5574) { throw 'Approved pair record is not the exact RETIRED 5574 authority.' }
}

function Assert-ET21JobIdentity {
    param($Observation, [string] $ExpectedGeneration, [uint32] $ExpectedPid, [uint64] $ExpectedCreationTicks)
    if (-not $Observation.ok -or [string]$Observation.generation -cne $ExpectedGeneration -or [uint32]$Observation.pid -ne $ExpectedPid -or [uint64]$Observation.creation_ticks -ne $ExpectedCreationTicks -or $Observation.job_member -ne $true) {
        throw 'Wrong Job/process identity; refusing ownership claim.'
    }
}

function Get-ET21PostStopProcessState {
    param($Observation, [uint32] $ExpectedProcessId, [uint64] $CreationTicks)
    if ($null -eq $Observation -or -not $Observation.ok) { return 'observation_error' }
    if ([uint32]$Observation.pid -ne $ExpectedProcessId -or [uint64]$Observation.creation_ticks -ne $CreationTicks) { return 'identity_mismatch' }
    if ($Observation.state -ceq 'running') { return 'running_after_stop' }
    if ($Observation.state -ceq 'exited') { return 'terminated' }
    return 'unknown'
}

function Assert-ET21HelperStopProof {
    param($BeforeStop, $AfterStop, [DateTime] $StopStartedUtc, [DateTime] $StopFinishedUtc, [bool] $ConsoleClean, [bool] $AdbClean)
    Assert-ET21JobIdentity $BeforeStop ([string]$BeforeStop.generation) ([uint32]$BeforeStop.pid) ([uint64]$BeforeStop.creation_ticks)
    $state = Get-ET21PostStopProcessState $AfterStop ([uint32]$BeforeStop.pid) ([uint64]$BeforeStop.creation_ticks)
    if ($state -ne 'terminated') { throw "Owned helper did not terminate after stop: $state" }
    if ($null -eq $AfterStop.active_processes -or [uint32]$AfterStop.active_processes -ne 0) { throw 'Post-stop Job accounting is absent or nonzero.' }
    if (-not $ConsoleClean -or -not $AdbClean) { throw 'Console or ADB cleanup is incomplete.' }
    return [ordered]@{ helper_pid=$BeforeStop.pid; creation_ticks=$BeforeStop.creation_ticks; job_generation=$BeforeStop.generation; job_member_before=$BeforeStop.job_member; process_state_after=$state; stop_started_utc=$StopStartedUtc.ToUniversalTime().ToString('o'); stop_finished_utc=$StopFinishedUtc.ToUniversalTime().ToString('o'); post_stop_job_active_processes=$AfterStop.active_processes; console_cleanup=$ConsoleClean; adb_cleanup=$AdbClean }
}

function New-ET21FailureEvidence {
    param($PrimaryError, $FailureStage, $Cleanup, $ReservationAfter, $UnrelatedProcess, $ArtifactPath)
    if (-not $FailureStage -or $null -eq $Cleanup -or $null -eq $ReservationAfter -or $null -eq $UnrelatedProcess) { throw 'Failure evidence is incomplete.' }
    if (Test-Path -LiteralPath $ArtifactPath) { throw 'Failure evidence path already exists.' }
    $evidence = [ordered]@{ schema=1; captured_utc=[DateTime]::UtcNow.ToString('o'); failure_stage=$FailureStage; primary_error=$PrimaryError; cleanup=$Cleanup; reservation_postcondition=$ReservationAfter; unrelated_process_survived=$UnrelatedProcess }
    Write-ET21CreateOnly $ArtifactPath ($evidence | ConvertTo-Json -Depth 12)
    return $evidence
}

function Add-ET21LaunchAttempt {
    param([string] $CounterPath, [string] $ScenarioId, [int] $Budget)
    $count = 0
    if (Test-Path -LiteralPath $CounterPath -PathType Leaf) {
        $count = @(Get-Content -LiteralPath $CounterPath | Where-Object { $_ }).Count
    }
    if ($count -ge $Budget) { throw 'Durable emulator launch budget is exhausted.' }
    $row = @{ scenario=$ScenarioId; attempt=$count + 1; started_utc=[DateTime]::UtcNow.ToString('o') } | ConvertTo-Json -Compress
    $mode = if (Test-Path -LiteralPath $CounterPath) { [IO.FileMode]::Append } else { [IO.FileMode]::CreateNew }
    $stream = [IO.File]::Open($CounterPath, $mode, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    try {
        $bytes = [Text.UTF8Encoding]::new($false).GetBytes($row + "`r`n")
        $stream.Write($bytes, 0, $bytes.Length)
        $stream.Flush($true)
    } finally { $stream.Dispose() }
}

function Assert-ET21IndependentProfileAuthority {
    param($Config, [string] $Sid, [string] $KnownFolder)
    if ($Config.mode -cne 'IndependentProfile' -or [string]::IsNullOrWhiteSpace([string]$Config.expected_sid) -or [string]::IsNullOrWhiteSpace([string]$Config.expected_local_app_data) -or [string]::IsNullOrWhiteSpace([string]$Config.reference_sid) -or [string]::IsNullOrWhiteSpace([string]$Config.reference_local_app_data)) { throw 'Independent profile mode requires expected and reference SID and Known Folder identities.' }
    if ($Config.expected_sid -ceq $Config.reference_sid -or [IO.Path]::GetFullPath([string]$Config.expected_local_app_data) -ieq [IO.Path]::GetFullPath([string]$Config.reference_local_app_data)) { throw 'Independent profile authority does not identify a separate Windows token and profile.' }
    if ($Sid -cne [string]$Config.expected_sid -or [IO.Path]::GetFullPath($KnownFolder) -ine [IO.Path]::GetFullPath([string]$Config.expected_local_app_data)) { throw 'Current token/profile does not match independent-profile authority.' }
}

function Get-ET21PreflightObservation {
    param([string] $Executable, [string] $EvidenceRoot, [string] $AuthorityConfigPath)
    if (-not $IsWindows -and [Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) { throw 'Windows preflight requires Windows.' }
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $known = Get-ET21KnownFolderLocalAppData
    $reservationRoot = Join-Path $known 'EmuTrim\reservations-v1'
    $before = Get-ET21ReservationSnapshot $reservationRoot
    $script:preflightPartial = [ordered]@{ token_sid=$sid; known_folder_local_app_data=$known; reservation_namespace=$before; reservation_snapshot_before=$before; emulator_launches=0 }
    $devices = Invoke-ET21Native $Executable @('devices','--json') (Join-Path $EvidenceRoot 'devices-json.log') 60
    if ($devices.ExitCode -ne 0) { throw 'Packaged devices inventory failed; reservation/ADB ownership is unknown.' }
    $envelope = $devices.Output | ConvertFrom-Json -ErrorAction Stop
    if ($envelope.ok -ne $true -or $envelope.data.reservation_error) { throw 'Production reservation observer rejected the namespace or file identity.' }
    $inventory = $envelope.data
    $managed = Invoke-ET21Native $Executable @('managed','root') (Join-Path $EvidenceRoot 'managed-root-preflight.log') 30
    if ($managed.ExitCode -ne 0) { throw 'Could not resolve EmuTrim managed root.' }
    $managedPath = [regex]::Match($managed.Output, '(?m)^root\s+(.+?)\s*$').Groups[1].Value
    if (-not $managedPath) { throw 'Managed root output was not recognized.' }
    $sdk = Join-Path $managedPath 'managed\sdk'
    $emulator = Join-Path $sdk 'emulator\emulator.exe'
    $adb = Join-Path $sdk 'platform-tools\adb.exe'
    $authority = $null
    $verifiedBefore = Get-ET21ReservationSnapshot $reservationRoot
    Assert-ET21ReservationUnchanged $before $verifiedBefore ''
    if ($AuthorityConfigPath) {
        $authority = Get-Content -LiteralPath $AuthorityConfigPath -Raw | ConvertFrom-Json -ErrorAction Stop
        if ($authority.mode -eq 'IndependentProfile') { Assert-ET21IndependentProfileAuthority $authority $sid $known }
        elseif ($authority.mode -eq 'AuthorizedRetiredPair') { Assert-ET21PairAuthority $authority $verifiedBefore '5574.lock' }
        else { throw 'Unknown reservation authority mode.' }
    }
    $processes = @(Get-CimInstance Win32_Process | Where-Object {
        $_.Name -match '(?i)^(emulator|qemu|shutdown-helper).*\.exe$' -or
        ($_.Name -ieq 'powershell.exe' -and $_.CommandLine -match 'Get-CimInstance Win32_Process' -and $_.CommandLine -match '\-kill\s+')
    } | ForEach-Object {
        $observation = Get-ET21NativeProcessObservation ([uint32]$_.ProcessId) ''
        [ordered]@{ pid=$_.ProcessId; parent_pid=$_.ParentProcessId; name=$_.Name; executable_path=$_.ExecutablePath; command_line=$_.CommandLine; creation_ticks=$observation.creation_ticks; state=$observation.state; observation_ok=$observation.ok; observation_stage=$observation.stage; observation_error=$observation.win32_error; job_membership='not bound without a reservation Job generation' }
    })
    $reservationJobs = @()
    foreach ($entry in $verifiedBefore.files.GetEnumerator()) {
        $record = $entry.Value.record
        if ($record -and $record.state -ne 'RETIRED' -and $record.windows_job -and $record.windows_job.process_id) {
            $job = $record.windows_job
            $observation = Get-ET21NativeProcessObservation ([uint32]$job.process_id) ([string]$job.generation)
            $reservationJobs += [ordered]@{ record=$entry.Key; expected_generation=$job.generation; expected_pid=$job.process_id; expected_creation_ticks=$job.process_creation_ticks; observation=$observation }
        }
    }
    $tcpListeners = @()
    if (Get-Command Get-NetTCPConnection -ErrorAction SilentlyContinue) { $tcpListeners = @(Get-NetTCPConnection -State Listen -ErrorAction Stop | Where-Object { $_.LocalPort -ge 5554 -and $_.LocalPort -le 5682 } | ForEach-Object { [ordered]@{ local_address=$_.LocalAddress; local_port=$_.LocalPort; pid=$_.OwningProcess } }) }
    $os = Get-CimInstance Win32_OperatingSystem
    $avds = @($inventory.avds)
    $managedAvds = @($avds | Where-Object { $_.ownership -eq 'managed' })
    $avdConfig = @()
    foreach ($avd in $managedAvds) {
        $configPath = [string]$avd.config_path
        if ($configPath -and (Test-Path -LiteralPath $configPath -PathType Leaf)) {
            $content = Get-Content -LiteralPath $configPath
            $ram = [regex]::Match(($content -join "`n"), '(?m)^hw\.ramSize=(\d+)').Groups[1].Value
            $image = [regex]::Match(($content -join "`n"), '(?m)^image\.sysdir\.1=(.+)').Groups[1].Value
            $imagePath = if ($image) { Join-Path (Join-Path $sdk 'system-images') $image } else { $null }
            $avdConfig += [ordered]@{ name=$avd.name; ownership=$avd.ownership; state=$avd.state; config_path=$configPath; ram_mb=$ram; image_path=$imagePath; image_exists=($imagePath -and (Test-Path -LiteralPath $imagePath -PathType Container)); android_image_page_size='unknown; not inferred from host page size' }
        } else { throw "Managed AVD configuration path is missing or ambiguous: $($avd.name)" }
    }
    $probe = [Net.Sockets.TcpClient]::new()
    $adbServer = 'not listening'
    try { $probe.Connect('127.0.0.1',5037); $adbServer='listening'; } catch { } finally { $probe.Dispose() }
    $whpx = [ordered]@{ verified=$false; exit_code=$null; output='managed Emulator executable unavailable' }
    if (Test-Path -LiteralPath $emulator -PathType Leaf) {
        $accel = Invoke-ET21Native $emulator @('-accel-check') (Join-Path $EvidenceRoot 'emulator-accel-check.log') 30
        $whpx = [ordered]@{ exit_code=$accel.ExitCode; output=$accel.Output; verified=($accel.ExitCode -eq 0 -and $accel.Output -match '(?i)WHPX.*(usable|installed|available)') }
    }
    if (Test-Path -LiteralPath $adb -PathType Leaf) { $null = Invoke-ET21Native $adb @('version') (Join-Path $EvidenceRoot 'adb-version.log') 20 }
    $blockers = [Collections.Generic.List[string]]::new()
    if (-not $authority) { $blockers.Add('No explicit independent-profile or authorized RETIRED-pair authority was supplied.') }
    if (-not (Test-Path -LiteralPath $emulator -PathType Leaf) -or -not (Test-Path -LiteralPath $adb -PathType Leaf)) { $blockers.Add('Managed SDK Emulator/ADB executable identity is unavailable.') }
    if (-not $inventory.adb_available) { $blockers.Add('ADB target inventory is unavailable.') }
    if (@($inventory.targets | Where-Object { $_.identity -notin @('emulator') }).Count -gt 0) { $blockers.Add('ADB inventory contains physical or ambiguous targets.') }
    if ($processes.Count -gt 0) { $blockers.Add('Existing Emulator/QEMU/helper process requires explicit ownership resolution.') }
    if (@($processes | Where-Object { -not $_.observation_ok }).Count -gt 0) { $blockers.Add('Native process identity observation failed for an existing Emulator/QEMU/helper.') }
    if (@($reservationJobs | Where-Object { -not $_.observation.ok -or $_.observation.job_member -ne $true -or [uint64]$_.observation.creation_ticks -ne [uint64]$_.expected_creation_ticks }).Count -gt 0) { $blockers.Add('A reservation Job/process identity is ambiguous or does not match its persisted identity.') }
    if ($tcpListeners.Count -gt 0) { $blockers.Add('One or more supported Emulator ports are already listening.') }
    if (-not $whpx.verified) { $blockers.Add('WHPX acceleration was not positively verified.') }
    if (@($avdConfig | Where-Object { -not $_.ram_mb -or -not $_.image_exists -or $_.android_image_page_size -eq 'unknown; not inferred from host page size' }).Count -gt 0) { $blockers.Add('Managed AVD RAM, system image, or Android page-size configuration is incomplete.') }
    if ($authority -and -not $authority.expected_avd_name) { $blockers.Add('Authority config does not bind an exact managed AVD name.') }
    if ($authority -and $authority.expected_avd_name -and @($avdConfig | Where-Object { $_.name -ceq [string]$authority.expected_avd_name -and $_.ownership -eq 'managed' -and $_.state -eq 'stopped' }).Count -ne 1) { $blockers.Add('The exact authority-bound managed AVD is not uniquely present and stopped.') }
    $report = [ordered]@{
        token_sid=$sid; known_folder_local_app_data=$known; reservation_namespace=$before; production_observer='passed; validates manifest and registered file identity'; reservation_snapshot_before=$before
        managed_root=$managedPath; managed_avds=$avdConfig; sdk_root=$sdk; emulator_path=$emulator; emulator_sha256=$(if(Test-Path -LiteralPath $emulator){Get-ET21Hash $emulator}else{$null}); adb_path=$adb; adb_sha256=$(if(Test-Path -LiteralPath $adb){Get-ET21Hash $adb}else{$null}); adb_server=$adbServer; adb_inventory=$inventory
        host=[ordered]@{ caption=$os.Caption; version=$os.Version; build=$os.BuildNumber; host_page_size_bytes=[Environment]::SystemPageSize }
        whpx=$whpx; host_configuration='read-only inventory only; no host setting changed'; ports_listening=$tcpListeners; processes=$processes; reservation_jobs=$reservationJobs; conflicting_jobs=$reservationJobs;
        ram_image_configuration=$avdConfig; authority_mode=$(if($authority){$authority.mode}else{'none'}); runtime_ready=($blockers.Count -eq 0); runtime_blockers=@($blockers)
    }
    $after = Get-ET21ReservationSnapshot $reservationRoot
    Assert-ET21ReservationUnchanged $before $after ''
    $report.reservation_snapshot_after=$after
    return $report
}

function Invoke-ET21Preflight {
    param([string] $ExecutablePath, [string] $ExpectedHash, [string] $EvidenceParentPath, [string] $AuthorityConfigPath)
    if (-not $ExecutablePath -or -not $ExpectedHash) { throw '-PreflightOnly requires an explicit -PreflightExecutable and -ExpectedPreflightExecutableSha256.' }
    $executable = Get-ET21FullPath $ExecutablePath
    if ((Get-ET21Hash $executable) -cne $ExpectedHash.ToLowerInvariant()) { throw 'Preflight executable hash mismatch.' }
    $evidence = New-ET21EvidenceRoot $EvidenceParentPath 'preflight'
    $report = [ordered]@{ schema=1; attempt_id=$script:Et21AttemptId; started_utc=[DateTime]::UtcNow.ToString('o'); evidence_path=$evidence; source_sha=(git -C $script:Et21RepoRoot rev-parse HEAD).Trim(); preflight_executable=$executable; preflight_executable_sha256=$ExpectedHash.ToLowerInvariant(); runtime_cli_version=$null; package_version='not applicable to read-only host preflight'; emulator_launches=0; result='PREFLIGHT_FAILED'; errors=@(); observations=$null }
    try {
        $version = Invoke-ET21Native $executable @('--version') (Join-Path $evidence 'preflight-version.log') 20
        if ($version.ExitCode -ne 0) { throw 'Preflight executable --version failed.' }
        $report.runtime_cli_version = $version.Output.Trim()
        $report.observations = Get-ET21PreflightObservation $executable $evidence $AuthorityConfigPath
        if ($report.observations.runtime_ready) { $report.result = 'PREFLIGHT_ONLY_PASS' }
        else { $report.result = 'PREFLIGHT_BLOCKED'; $report.errors = @($report.observations.runtime_blockers) }
    } catch { $report.errors += $_.Exception.Message; $report.observations = $script:preflightPartial }
    Save-ET21Evidence $evidence $report
    [pscustomobject]$report
}

function Invoke-ET21ScenarioPlan {
    param($Scenarios, [string[]] $ApprovedScenarios, [int] $ApprovedLaunchCount, [int] $MaxLaunchCount, [scriptblock] $Executor, [string] $CounterPath)
    if (-not $ApprovedScenarios -or $ApprovedLaunchCount -lt 0 -or $ApprovedLaunchCount -gt $MaxLaunchCount) { throw 'An explicit scenario list and bounded launch count are required.' }
    $selected = @($Scenarios | Where-Object { $ApprovedScenarios -ccontains $_.id })
    if ($selected.Count -ne $ApprovedScenarios.Count) { throw 'Approved scenario list contains an unknown or duplicate scenario.' }
    $declaredLaunches = ($selected | Measure-Object -Property launches -Sum).Sum
    if ($null -eq $declaredLaunches) { $declaredLaunches=0 }
    if ($declaredLaunches -ne $ApprovedLaunchCount) { throw 'Approved launch count does not equal scenario launch budget.' }
    $results = [Collections.Generic.List[object]]::new()
    $failed = $false
    foreach ($scenario in $selected) {
        if ($failed) { $results.Add([pscustomobject]@{ id=$scenario.id; status='blocked_after_failure' }); continue }
        foreach ($dependency in $scenario.dependencies) {
            if (@($results | Where-Object { $_.id -eq $dependency -and $_.status -eq 'pass' }).Count -ne 1) { $failed=$true; break }
        }
        if ($failed) { $results.Add([pscustomobject]@{id=$scenario.id;status='blocked_dependency'}); continue }
        if ($scenario.launches -gt 0) {
            Add-ET21LaunchAttempt $CounterPath $scenario.id $ApprovedLaunchCount
        }
        $result = & $Executor $scenario
        $results.Add([pscustomobject]@{ id=$scenario.id; status=$(if($result){'pass'}else{'fail'}); launches=$scenario.launches })
        if (-not $result) { $failed=$true }
    }
    return @($results)
}

function Invoke-ET21Acceptance {
    param([string] $ZipPath, [string] $SidecarPath, [string] $ExeHash, [string] $EvidenceParentPath, [string] $PlanPath, [string] $AuthPath)
    if (-not $PlanPath -or -not $AuthPath) { throw 'Acceptance requires a reviewed -RuntimePlan and -AuthorizationFile.' }
    $auth = Get-Content -LiteralPath $AuthPath -Raw | ConvertFrom-Json -ErrorAction Stop
    if ($auth.approved -ne $true -or [string]::IsNullOrWhiteSpace([string]$auth.authorization_id) -or -not $auth.baseline_identity -or -not $auth.scenarios -or $null -eq $auth.launch_count) { throw 'Runtime authorization must name its approval, baseline identity, exact scenarios, and launch count.' }
    $plan = Get-Content -LiteralPath $PlanPath -Raw | ConvertFrom-Json -ErrorAction Stop
    if ($plan.baseline_identity -cne $auth.baseline_identity) { throw 'Runtime baseline identity does not match approved baseline.' }
    throw 'Runtime execution intentionally disabled in this implementation wave; no Emulator launch is authorized.'
}

function Invoke-ET21Main {
    Assert-ET21Mode ([bool]$ValidatePackage) ([bool]$PreflightOnly) ([bool]$RunAcceptance)
    if ($ValidatePackage) { $result = Invoke-ET21PackageValidation $PackageZip $PackageSidecar $ExpectedExecutableSha256 $EvidenceParent }
    elseif ($PreflightOnly) { $result = Invoke-ET21Preflight $PreflightExecutable $ExpectedPreflightExecutableSha256 $EvidenceParent $AuthorityConfig }
    else { $result = Invoke-ET21Acceptance $PackageZip $PackageSidecar $ExpectedExecutableSha256 $EvidenceParent $RuntimePlan $AuthorizationFile }
    Write-Output "$($result.result) Evidence: $($result.evidence_path)"
    if ($result.result -notmatch '_PASS$') { exit 1 }
    exit 0
}

if ($MyInvocation.InvocationName -ne '.') { Invoke-ET21Main }
