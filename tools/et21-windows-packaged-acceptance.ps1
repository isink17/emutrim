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
$script:Et21TimeoutHandler = $null
$script:Et21NativeObserverPath = $null
$script:Et21ObserverEvidenceRoot = $null
$script:Et21ObserverSequence = 0
$script:Et21LaunchInvoked = $false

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
    param([string[]] $Names, [switch] $AllowProvenanceMarker)
    $expected = if ($AllowProvenanceMarker) { @('emutrim.exe', 'LICENSE', 'README.md', 'THIRD_PARTY_NOTICES.md', 'source-sha.txt') } else { @('emutrim.exe', 'LICENSE', 'README.md', 'THIRD_PARTY_NOTICES.md') }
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

function Get-ET21ManagedRootFromOutput([string] $Output) {
    $match = [regex]::Match($Output, '(?m)^root\s+(.+?)\s+managed\s+')
    if (-not $match.Success) { throw 'Managed root output was not recognized.' }
    return [IO.Path]::GetFullPath($match.Groups[1].Value.Trim())
}

function Invoke-ET21RecordedCommand {
    param($CommandEvidence, [scriptblock] $Runner, [string] $File, [string[]] $CommandArguments, [string] $LogPath, [int] $TimeoutSeconds, $Environment, [bool] $Lifecycle)
    $started = [DateTime]::UtcNow
    try {
        $result = & $Runner $File $CommandArguments $LogPath $TimeoutSeconds $Environment $Lifecycle
        $CommandEvidence.Add([ordered]@{executable=$File;arguments=@($CommandArguments);log=$LogPath;timeout_seconds=$TimeoutSeconds;lifecycle=$Lifecycle;started_utc=$started.ToString('o');finished_utc=[DateTime]::UtcNow.ToString('o');exit_code=$result.ExitCode;pid=$result.Pid;creation_ticks=$result.CreationTicks;duration_ms=$result.DurationMs})
        return $result
    } catch {
        $CommandEvidence.Add([ordered]@{executable=$File;arguments=@($CommandArguments);log=$LogPath;timeout_seconds=$TimeoutSeconds;lifecycle=$Lifecycle;started_utc=$started.ToString('o');finished_utc=[DateTime]::UtcNow.ToString('o');exit_code=$null;error=$_.Exception.Message})
        throw
    }
}

function Invoke-ET21Native {
    param([string] $File, [string[]] $Arguments, [string] $LogPath, [int] $TimeoutSeconds = 30, [string] $WorkingDirectory, [hashtable] $Environment, [switch] $Lifecycle)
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
    $processId = $process.Id
    $creationTicks = $process.StartTime.ToUniversalTime().ToFileTimeUtc()
    if (-not $process.WaitForExit($TimeoutSeconds * 1000)) {
        $timeoutEvidence = [ordered]@{ timeout_seconds=$TimeoutSeconds; pid=$processId; creation_ticks=$creationTicks; file=$start.FileName; arguments=@($Arguments); lifecycle=[bool]$Lifecycle; primary_error='command timed out'; cleanup='not attempted; authenticated exact Job identity unavailable'; process_state='unresolved' }
        if ($script:Et21TimeoutHandler) { $timeoutEvidence.cleanup = & $script:Et21TimeoutHandler $timeoutEvidence }
        $process.WaitForExit(5000) | Out-Null
        $identity = if ($script:Et21NativeObserverPath) { Get-ET21NativeProcessObservation ([uint32]$processId) '' ([uint64]$creationTicks) } else { $null }
        $timeoutEvidence.process_state = if ($identity -and $identity.ok) { $identity.state } else { 'unresolved' }
        if (-not $script:Et21TimeoutHandler -or $timeoutEvidence.cleanup -cne 'verified_terminated' -or $timeoutEvidence.process_state -notin @('absent','exited','reused')) {
            Write-ET21CreateOnly -Path $LogPath -Text (($timeoutEvidence | ConvertTo-Json -Depth 8) + "`r`n")
            throw "Command timed out; exact process identity PID=$processId creation=$creationTicks preserved; authenticated cleanup was not proven: $File $($Arguments -join ' ')"
        }
        Write-ET21CreateOnly -Path $LogPath -Text (($timeoutEvidence | ConvertTo-Json -Depth 8) + "`r`n")
        throw "Command timed out; authenticated exact-owned cleanup verified for PID=$processId creation=${creationTicks}: $File $($Arguments -join ' ')"
    }
    $process.WaitForExit()
    $stdout = $outTask.GetAwaiter().GetResult()
    $stderr = $errTask.GetAwaiter().GetResult()
    Write-ET21CreateOnly -Path $LogPath -Text ("STDOUT`r`n$stdout`r`nSTDERR`r`n$stderr`r`nEXIT=$($process.ExitCode)`r`n")
    return [pscustomobject]@{ ExitCode=$process.ExitCode; Output=$stdout; Error=$stderr; Pid=$processId; CreationTicks=$creationTicks; DurationMs=$process.ExitTime.Subtract($process.StartTime).TotalMilliseconds }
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
    $entries = Get-ChildItem -LiteralPath $Root -File | Where-Object Name -ne 'SHA256SUMS.json' | Sort-Object Name | ForEach-Object { [ordered]@{ path=$_.Name; sha256=(Get-ET21Hash $_.FullName); length=$_.Length } }
    Write-ET21CreateOnly (Join-Path $Root 'SHA256SUMS.json') (@{ schema=1; files=@($entries); manifest_excludes_itself=$true } | ConvertTo-Json -Depth 8)
}

function Invoke-ET21PackageValidation {
    param([string] $ZipPath, [string] $SidecarPath, [string] $ExeHash, [string] $EvidenceParentPath)
    if (-not $ZipPath -or -not $SidecarPath -or -not $ExeHash) { throw 'Package validation requires -PackageZip, -PackageSidecar, and -ExpectedExecutableSha256.' }
    $zip = Get-ET21FullPath $ZipPath
    $sidecar = Get-ET21FullPath $SidecarPath
    $evidence = New-ET21EvidenceRoot $EvidenceParentPath 'package-validation'
    $report = [ordered]@{ schema=1; attempt_id=$script:Et21AttemptId; started_utc=[DateTime]::UtcNow.ToString('o'); evidence_path=$evidence; source_sha=$null; runner_source_sha=$null; package_version='PROVISIONAL_DEVELOPMENT_PACKAGE'; package_sha256=$null; sidecar_sha256=(Get-ET21Hash $sidecar); executable_sha256=$null; archive_entries=@(); extraction_path=$null; commands=@(); emulator_launches=0; result='PACKAGE_VALIDATION_FAILED'; errors=@() }
    try {
        $report.runner_source_sha = (git -C $script:Et21RepoRoot rev-parse HEAD).Trim()
        $report.source_sha = (git -C $script:Et21RepoRoot rev-parse HEAD).Trim()
        $report.package_sha256 = Assert-ET21Sidecar $zip $sidecar
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [IO.Compression.ZipFile]::OpenRead($zip)
        try {
            $names = @($archive.Entries | ForEach-Object { $_.FullName })
            Test-ET21ArchiveEntries $names -AllowProvenanceMarker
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
        $sourceMarker = Join-Path $extract 'source-sha.txt'
        if (-not (Test-Path -LiteralPath $sourceMarker -PathType Leaf)) { throw 'Extracted package has no immutable source provenance marker.' }
        $packageSourceSha = (Get-Content -LiteralPath $sourceMarker -Raw -ErrorAction Stop).Trim()
        if ($packageSourceSha -cne $report.source_sha) { throw 'Extracted package provenance marker does not match this runner source SHA.' }
        $report.package_source_sha = $packageSourceSha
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
        if ($help.ExitCode -ne 0 -or $help.Output -notmatch 'Usage|usage' -or $help.Output -notmatch '--reservation-port' -or $help.Output -notmatch '--reservation-sha256') { throw 'Packaged --help failed or omitted exact reservation selection options.' }
        $devices = Invoke-ET21Native $exe @('devices','--json') (Join-Path $evidence 'devices-json.log') 60
        if ($devices.ExitCode -ne 0) { throw 'Packaged devices --json failed.' }
        $deviceEnvelope = $devices.Output | ConvertFrom-Json -ErrorAction Stop
        if ($deviceEnvelope.ok -ne $true -or $null -eq $deviceEnvelope.data) { throw 'Packaged devices --json did not produce the expected JSON envelope.' }
        $managedRoot = Join-Path $evidence 'managed-root-fixture'
        $root = Invoke-ET21Native $exe @('managed','root') (Join-Path $evidence 'managed-root.log') 30 $null @{ EMUTRIM_HOME=$managedRoot }
        if ($root.ExitCode -ne 0 -or $root.Output -notmatch [regex]::Escape($managedRoot)) { throw 'Packaged managed root did not honor the isolated smoke-test value.' }
        $report.package_version = '0.7.0 PROVISIONAL_DEVELOPMENT_PACKAGE; not v1.0 release candidate'
        $report.commands = @('--version','--help','devices --json','managed root')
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
    param([uint32] $ProcessId, [string] $JobGeneration, [uint64] $ExpectedCreationTicks = 0)
    $args = @('process',[string]$ProcessId,[string]$ExpectedCreationTicks)
    if ($JobGeneration) { $args += $JobGeneration }
    return Invoke-ET21NativeObserver $args
}

function Invoke-ET21NativeObserver {
    param([string[]] $Arguments)
    if (-not $script:Et21NativeObserverPath -or -not (Test-Path -LiteralPath $script:Et21NativeObserverPath -PathType Leaf)) { throw 'MSVC native Windows observer is not initialized.' }
    if (-not $script:Et21ObserverEvidenceRoot) { throw 'Native observer evidence root is not initialized.' }
    $script:Et21ObserverSequence++
    $log = Join-Path $script:Et21ObserverEvidenceRoot ('native-observer-{0:D4}.log' -f $script:Et21ObserverSequence)
    $result = Invoke-ET21Native $script:Et21NativeObserverPath $Arguments $log 20
    if ($result.ExitCode -ne 0) { throw "Native Windows observer failed: $($result.Output) $($result.Error)" }
    $lines = @($result.Output -split "`r?`n" | Where-Object { $_ })
    if ($lines.Count -ne 1) { throw 'Native Windows observer did not return exactly one JSON object.' }
    $observation = $lines[0] | ConvertFrom-Json -ErrorAction Stop
    if ($observation.ok -ne $true) { throw "Native Windows observer failed at $($observation.stage) (Win32 $($observation.win32_error))." }
    return $observation
}

function Initialize-ET21NativeObserver {
    param([string] $EvidenceRoot)
    $evidence = [IO.Path]::GetFullPath($EvidenceRoot).TrimEnd('\')
    $script:Et21ObserverEvidenceRoot = $evidence
    if ($script:Et21NativeObserverPath -and (Test-Path -LiteralPath $script:Et21NativeObserverPath -PathType Leaf)) { return }
    $base = Join-Path $evidence "et21-native-observer-$script:Et21AttemptId"
    $exe = "$base.exe"; $obj = "$base.obj"
    foreach ($path in @($exe,$obj)) { if (Test-Path -LiteralPath $path) { throw "Native observer output already exists: $path" } }
    $programFilesX86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
    $vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue)) {
        if (-not (Test-Path -LiteralPath $vswhere)) { throw 'MSVC cl.exe and vswhere.exe are unavailable.' }
        $installation = (& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1).Trim()
        $devShell = Join-Path $installation 'Common7\Tools\Launch-VsDevShell.ps1'
        if (-not $installation -or -not (Test-Path -LiteralPath $devShell)) { throw 'Visual Studio x64 C++ developer shell is unavailable.' }
        & $devShell -Arch amd64 -HostArch amd64 -SkipAutomaticLocation | Out-Null
    }
    $compiler = Get-Command cl.exe -CommandType Application -ErrorAction Stop | Select-Object -First 1
    $source = Join-Path $script:Et21RepoRoot 'tools\et21-windows-native-observer.c'
    if (-not (Test-Path -LiteralPath $source -PathType Leaf)) { throw 'Checked-in native observer source is missing.' }
    $args = @('/nologo','/TC','/W4','/WX','/O2','/MT',"/Fo:$obj", "/Fe:$exe", $source)
    $start = [Diagnostics.ProcessStartInfo]::new(); $start.FileName=$compiler.Source; $start.WorkingDirectory=$evidence; $start.UseShellExecute=$false; $start.CreateNoWindow=$true; $start.RedirectStandardOutput=$true; $start.RedirectStandardError=$true
    $start.Arguments = (@($args | ForEach-Object { ConvertTo-ET21WindowsArgument ([string]$_) }) -join ' ')
    $process=[Diagnostics.Process]::new(); $process.StartInfo=$start
    if (-not $process.Start()) { throw 'Could not start MSVC for native observer compilation.' }
    $stdout=$process.StandardOutput.ReadToEndAsync(); $stderr=$process.StandardError.ReadToEndAsync(); $process.WaitForExit()
    $output=$stdout.GetAwaiter().GetResult(); $error=$stderr.GetAwaiter().GetResult()
    if ($process.ExitCode -ne 0 -or -not (Test-Path -LiteralPath $exe -PathType Leaf) -or -not (Test-Path -LiteralPath $obj -PathType Leaf)) { throw "MSVC native observer compilation failed ($($process.ExitCode)): $output $error" }
    $script:Et21NativeObserverPath=$exe
    $self=Invoke-ET21NativeObserver @('process',[string]$PID,'0')
    if ($self.state -cne 'running' -or [uint32]$self.pid -ne [uint32]$PID -or [uint64]$self.creation_ticks -eq 0) { throw 'Native observer running-process smoke test failed.' }
    $child=[Diagnostics.Process]::new(); $child.StartInfo=[Diagnostics.ProcessStartInfo]::new(); $child.StartInfo.FileName=$env:ComSpec; $child.StartInfo.Arguments='/d /c ping -n 15 127.0.0.1 > nul'; $child.StartInfo.UseShellExecute=$false; $child.StartInfo.CreateNoWindow=$true
    if (-not $child.Start()) { throw 'Could not start harmless native observer smoke child.' }
    try {
        $childIdentity=Invoke-ET21NativeObserver @('process',[string]$child.Id,'0')
        if ($childIdentity.state -cne 'running') { throw 'Native observer did not classify harmless child as running.' }
        $sameIdentity=Invoke-ET21NativeObserver @('process',[string]$child.Id,[string]$childIdentity.creation_ticks)
        if ($sameIdentity.state -cne 'running' -or [uint64]$sameIdentity.creation_ticks -ne [uint64]$childIdentity.creation_ticks) { throw 'Native observer did not preserve process identity across observations.' }
        $reused=Invoke-ET21NativeObserver @('process',[string]$child.Id,([string]([uint64]$childIdentity.creation_ticks + 1)))
        if ($reused.state -cne 'reused') { throw 'Native observer did not classify reused PID identity.' }
    } finally { if (-not $child.HasExited) { $child.Kill(); $child.WaitForExit(5000) | Out-Null }; $child.Dispose() }
    $exitedChild=[Diagnostics.Process]::new(); $exitedChild.StartInfo=[Diagnostics.ProcessStartInfo]::new(); $exitedChild.StartInfo.FileName=$env:ComSpec; $exitedChild.StartInfo.Arguments='/d /c exit 0'; $exitedChild.StartInfo.UseShellExecute=$false; $exitedChild.StartInfo.CreateNoWindow=$true
    if (-not $exitedChild.Start()) { throw 'Could not start exited-process observer smoke child.' }
    try { $exitedChild.WaitForExit(); $exited=Invoke-ET21NativeObserver @('process',[string]$exitedChild.Id,'0'); if ($exited.state -notin @('exited','absent')) { throw 'Native observer did not classify harmless exited child.' } } finally { $exitedChild.Dispose() }
    $absent=Invoke-ET21NativeObserver @('process','4294967294','0')
    if ($absent.state -cne 'absent') { throw 'Native observer did not classify absent PID.' }
    $jobSmoke=Invoke-ET21NativeObserver @('job-smoke',[guid]::NewGuid().ToString('N'))
    if ($jobSmoke.job_member -ne $true -or [uint32]$jobSmoke.active_before -lt 1 -or [uint32]$jobSmoke.active_after -ne 0 -or $jobSmoke.child_process_listed -ne $true -or [uint32]$jobSmoke.process_count -lt 1) { throw 'Native named-Job membership, process-list, or accounting smoke test failed.' }
    $lockPath=Join-Path $evidence 'synthetic-pair-lock.bin'
    [IO.File]::WriteAllBytes($lockPath,[byte[]]@(0))
    $unlocked=Invoke-ET21NativeObserver @('pair-lock',$lockPath)
    $lockStream=[IO.File]::Open($lockPath,[IO.FileMode]::Open,[IO.FileAccess]::ReadWrite,[IO.FileShare]::ReadWrite)
    try { $lockStream.Lock(0,1); $locked=Invoke-ET21NativeObserver @('pair-lock',$lockPath); $lockStream.Unlock(0,1) } finally { $lockStream.Dispose() }
    if ($unlocked.locked -ne $false -or $locked.locked -ne $true) { throw 'Native exact pair-lock smoke test failed.' }
    return [ordered]@{ compiler=$compiler.Source; arguments=$args; source=$source; source_sha256=(Get-ET21Hash $source); executable=$exe; executable_sha256=(Get-ET21Hash $exe); smoke=[ordered]@{ running=$self; running_repeat=$sameIdentity; exited=$exited; absent=$absent; reused=$reused; job=$jobSmoke; pair_lock_unlocked=$unlocked; pair_lock_held=$locked } }
}

function Get-ET21NativeJobObservation([string] $Generation) { Invoke-ET21NativeObserver @('job',$Generation) }
function Get-ET21NativeJobProcesses([string] $Generation) { Invoke-ET21NativeObserver @('job-processes',$Generation) }
function Get-ET21NativePairLockObservation([string] $Path) { Invoke-ET21NativeObserver @('pair-lock',[IO.Path]::GetFullPath($Path)) }

function Get-ET21ExactActiveControlOwnership {
    param([string] $Executable, [string] $ManagedRoot, $Authority, $ExpectedRuntime, [scriptblock] $CommandRunner, [string] $EvidenceRoot)
    $snapshot=Get-ET21ReservationSnapshot (Join-Path (Get-ET21KnownFolderLocalAppData) 'EmuTrim\reservations-v1')
    Assert-ET21CompleteNamespaceSnapshot $snapshot
    $record=$snapshot.files['5574.lock'].record
    if ($record.state -cne 'VERIFIED_ACTIVE' -or [int]$record.port -ne 5574 -or [string]$record.serial -cne 'emulator-5574' -or [string]$record.avd.name -cne [string]$Authority.expected_avd_name -or [IO.Path]::GetFullPath([string]$record.avd.path) -ine [IO.Path]::GetFullPath([string]$Authority.expected_avd_path)) { throw 'Exact active CONTROL reservation authority is absent.' }
    $identity=$record.windows_job
    if (-not $identity -or [uint32]$identity.process_id -eq 0 -or [uint64]$identity.process_creation_ticks -eq 0 -or [string]$identity.generation -notmatch '^[0-9a-f]{32}$') { throw 'Exact active CONTROL process and Job identity is incomplete.' }
    if (-not $ExpectedRuntime -or [string]$identity.generation -cne [string]$ExpectedRuntime.job_generation -or [uint32]$identity.process_id -ne [uint32]$ExpectedRuntime.process_id -or [uint64]$identity.process_creation_ticks -ne [uint64]$ExpectedRuntime.creation_ticks) { throw 'Active pair identity does not match this CONTROL attempt; refusing to stop a replacement runtime.' }
    $process=Get-ET21NativeProcessObservation ([uint32]$identity.process_id) ([string]$identity.generation) ([uint64]$identity.process_creation_ticks)
    $job=Get-ET21NativeJobObservation ([string]$identity.generation)
    if ($process.state -cne 'running' -or $process.job_member -ne $true -or [uint32]$job.active_processes -eq 0) { throw 'Exact active CONTROL process is not verified in its named Job.' }
    $inventoryResult=& $CommandRunner $Executable @('devices','--json') (Join-Path $EvidenceRoot 'cleanup-ownership-inventory.json') 30 @{EMUTRIM_HOME=$ManagedRoot} $false
    if ($inventoryResult.ExitCode -ne 0) { throw 'Production inventory could not authenticate failure cleanup ownership.' }
    $inventory=$inventoryResult.Output | ConvertFrom-Json -ErrorAction Stop
    $matches=@($inventory.data.reservations | Where-Object { [int]$_.console_port -eq 5574 -and [int]$_.adb_port -eq 5575 -and $_.state -ceq 'verified-active' -and $_.locked -eq $true -and $_.avd_name -ceq [string]$Authority.expected_avd_name -and [IO.Path]::GetFullPath([string]$_.avd_path) -ieq [IO.Path]::GetFullPath([string]$Authority.expected_avd_path) })
    if ($inventory.ok -ne $true -or $inventory.data.reservation_error -or $matches.Count -ne 1) { throw 'Production observer did not authenticate exact active selected-pair ownership.' }
    return [ordered]@{verified=$true;record=$snapshot.files['5574.lock'];process=$process;job=$job;production_inventory=$inventory}
}

function Invoke-ET21AuthenticatedTimeoutCleanup {
    param($TimedOut, [string] $Executable, [string] $ManagedRoot, [string] $EvidenceRoot, [scriptblock] $CommandRunner, $Preflight)
    $proof = [ordered]@{ primary_error=$TimedOut.primary_error; timed_out_pid=$TimedOut.pid; timed_out_creation_ticks=$TimedOut.creation_ticks; authenticated_stop=$null; process=$null; job=$null; adb_quiescent=$false; console_quiescent=$false; adb_port_quiescent=$false; unrelated_process_survived=$false; result='unresolved' }
    if (-not $TimedOut.lifecycle -or $TimedOut.arguments.Count -lt 2 -or $TimedOut.arguments[0] -cne 'start' -or $TimedOut.arguments[1] -cne 'ControlAvd' -and $TimedOut.arguments[1] -cne $script:Et21AuthorizedAvdName) {
        Write-ET21CreateOnly (Join-Path $EvidenceRoot 'timed-out-start-cleanup.json') ($proof | ConvertTo-Json -Depth 12)
        return 'cleanup_authority_unavailable'
    }
    $savedHandler = $script:Et21TimeoutHandler
    $script:Et21TimeoutHandler = $null
    try {
        $proof.error='Timed-out CLI identity does not prove ownership of a newly registered Emulator process or Job; no serial stop was issued.'
        $proof.process=Get-ET21NativeProcessObservation ([uint32]$TimedOut.pid) '' ([uint64]$TimedOut.creation_ticks)
        $proof.job=[ordered]@{state='unresolved';reason='No attempt-correlated Emulator Job identity was captured before the CLI timeout.'}
    } catch { $proof.cleanup_error=$_.Exception.Message }
    finally { $script:Et21TimeoutHandler=$savedHandler }
    Write-ET21CreateOnly (Join-Path $EvidenceRoot 'timed-out-start-cleanup.json') ($proof | ConvertTo-Json -Depth 12)
    return $proof.result
}

function Test-ET21TcpPortQuiescent([int] $Port) {
    $client = [Net.Sockets.TcpClient]::new()
    try { $client.Connect('127.0.0.1',$Port); return $false } catch { return $true } finally { $client.Dispose() }
}

function Get-ET21ControlRuntimeObservation {
    param([string] $Phase, $Context)
    $known = Get-ET21KnownFolderLocalAppData
    $root = Join-Path $known 'EmuTrim\reservations-v1'
    $recordPath = Join-Path $root '5574.lock'
    $lock = Get-ET21NativePairLockObservation $recordPath
    switch ($Phase) {
        'prestart' {
            if ($lock.locked) { throw 'Selected 5574 reservation pair is already locked.' }
            Assert-ET21PairAuthority $Context.authority $Context.before '5574.lock'
            $oldRecord = $Context.before.files['5574.lock'].record
            $priorProcess = Get-ET21NativeProcessObservation ([uint32]$oldRecord.windows_job.process_id) ([string]$oldRecord.windows_job.generation) ([uint64]$oldRecord.windows_job.process_creation_ticks)
            $priorJob = Get-ET21NativeJobObservation ([string]$oldRecord.windows_job.generation)
            if ($priorProcess.state -eq 'running' -or (-not $priorJob.job_absent -and [uint32]$priorJob.active_processes -ne 0)) { throw 'Authorized prior 5574 process or Job is still active.' }
            $allJobs = @()
            foreach ($entry in $Context.before.files.GetEnumerator()) {
                $record = $entry.Value.record
                if (-not $record -or -not $record.windows_job -or -not $record.windows_job.process_id) { continue }
                $identity = $record.windows_job
                $observation = Get-ET21NativeProcessObservation ([uint32]$identity.process_id) ([string]$identity.generation) ([uint64]$identity.process_creation_ticks)
                $jobObservation = Get-ET21NativeJobObservation ([string]$identity.generation)
                $active = $observation.state -eq 'running' -or (-not $jobObservation.job_absent -and [uint32]$jobObservation.active_processes -gt 0)
                $allJobs += [ordered]@{record=$entry.Key;state=$record.state;expected_pid=$identity.process_id;expected_creation_ticks=$identity.process_creation_ticks;process=$observation;job=$jobObservation;active=$active}
            }
            if (@($allJobs | Where-Object { $_.active }).Count -gt 0) { throw 'A registered historical reservation still has an exact active process or non-quiescent Job.' }
            $otherProcesses = @(Get-CimInstance Win32_Process | Where-Object { $_.Name -match '(?i)^(emulator|qemu|shutdown-helper).*\.exe$' } | ForEach-Object {
                $identity=Get-ET21NativeProcessObservation ([uint32]$_.ProcessId) '' 0
                [ordered]@{pid=$_.ProcessId;name=$_.Name;creation_ticks=$identity.creation_ticks;state=$identity.state;observation=$identity}
            })
            if (@($otherProcesses | Where-Object { $_.state -eq 'running' }).Count -gt 0) { throw 'An unowned Emulator/QEMU/helper process is already running.' }
            $listeners = @(Get-NetTCPConnection -State Listen -ErrorAction Stop | Where-Object { $_.LocalPort -in @(5574,5575) })
            if ($listeners.Count -gt 0) { throw 'Selected console or ADB port already has a listener.' }
            $unrelated = Get-ET21NativeProcessObservation ([uint32]$PID) '' 0
            if ($unrelated.state -cne 'running') { throw 'Could not preserve exact unrelated PowerShell process identity.' }
            return [ordered]@{ ready=$true; unrelated_process_survival_identity=[ordered]@{pid=$PID;creation_ticks=$unrelated.creation_ticks}; selected_pair_locked=$lock.locked; prior_process=$priorProcess; prior_job=$priorJob; reservation_jobs=$allJobs; other_processes=$otherProcesses; listener_inventory=@($listeners); complete_namespace=$Context.before; production_inventory=$Context.production_inventory }
        }
        'started' {
            $snapshot = Get-ET21ReservationSnapshot $root
            Assert-ET21CompleteNamespaceSnapshot $snapshot
            $record = $snapshot.files['5574.lock'].record
            if ($record.state -cne 'VERIFIED_ACTIVE' -or [int]$record.port -ne 5574 -or [int]$record.port + 1 -ne 5575 -or [string]$record.serial -cne 'emulator-5574' -or [string]$record.avd.name -cne [string]$Context.authority.expected_avd_name -or [IO.Path]::GetFullPath([string]$record.avd.path) -ine [IO.Path]::GetFullPath([string]$Context.authority.expected_avd_path)) { throw 'Production selected-pair record does not identify the exact active CONTROL AVD and serial.' }
            $job = $record.windows_job
            if (-not $job -or [string]$job.generation -notmatch '^[0-9a-f]{32}$' -or [uint32]$job.process_id -eq 0 -or [uint64]$job.process_creation_ticks -eq 0) { throw 'Active CONTROL record lacks exact process and Job identity.' }
            $process = Get-ET21NativeProcessObservation ([uint32]$job.process_id) ([string]$job.generation) ([uint64]$job.process_creation_ticks)
            if ($process.state -cne 'running' -or $process.job_member -ne $true -or [uint32]$process.active_processes -eq 0) { throw 'Selected CONTROL process is not running in its exact nonempty Job.' }
            $script:Et21ControlRuntime = [ordered]@{ready=$false;serial='emulator-5574';job_generation=$job.generation;process_id=$job.process_id;creation_ticks=$job.process_creation_ticks;active_processes=$process.active_processes;processes=@();reservation=$snapshot.files['5574.lock'];guest_modified=$false;topology_capture='in_progress'}
            $deviceResult = & $Context.command_runner $Context.executable @('devices','--json') (Join-Path $script:Et21ObserverEvidenceRoot 'control-devices-started.json') 30 @{EMUTRIM_HOME=$Context.managed_root} $false
            if ($deviceResult.ExitCode -ne 0) { throw 'Packaged production devices inventory failed after start.' }
            $inventory = $deviceResult.Output | ConvertFrom-Json -ErrorAction Stop
    if ($inventory.ok -ne $true -or $inventory.data.reservation_error -or @($inventory.data.targets | Where-Object { $_.serial -ceq 'emulator-5574' -and $_.identity -ceq 'emulator' }).Count -ne 1) { throw 'Production inventory does not prove the exact selected emulator target.' }
            if (@($inventory.data.reservations | Where-Object { [int]$_.console_port -eq 5574 -and [int]$_.adb_port -eq 5575 -and $_.state -ceq 'verified-active' -and $_.locked -eq $true -and $_.avd_name -ceq [string]$Context.authority.expected_avd_name -and [IO.Path]::GetFullPath([string]$_.avd_path) -ieq [IO.Path]::GetFullPath([string]$Context.authority.expected_avd_path) }).Count -ne 1) { throw 'Production reservation observer does not prove the exact locked active 5574/5575 AVD pair.' }
            $memberList = Get-ET21NativeJobProcesses ([string]$job.generation)
            if (-not $memberList.ok -or [string]$memberList.generation -cne [string]$job.generation -or [uint32]$memberList.active_processes -ne [uint32]$process.active_processes) { throw 'Could not enumerate a stable complete selected Job process list.' }
            $memberPids = @($memberList.process_ids | ForEach-Object { [uint32]$_ })
            if ($memberPids.Count -eq 0 -or $memberPids.Count -ne [uint32]$memberList.active_processes -or @($memberPids | Select-Object -Unique).Count -ne $memberPids.Count) { throw 'Selected Job process list is empty, duplicated, or incomplete.' }
            $allProcesses = @(Get-CimInstance Win32_Process)
            $processes = @()
            foreach ($processId in $memberPids) {
                $candidateObservation = Get-ET21NativeProcessObservation $processId ([string]$job.generation) 0
                if (-not $candidateObservation.ok -or [uint32]$candidateObservation.pid -ne $processId -or $candidateObservation.generation -cne [string]$job.generation -or $candidateObservation.state -cne 'running' -or [uint64]$candidateObservation.creation_ticks -eq 0 -or $candidateObservation.job_member -ne $true) { throw "Captured Job process identity is not positively running and owned: PID $processId." }
                $candidate = @($allProcesses | Where-Object { [uint32]$_.ProcessId -eq $processId })
                if ($candidate.Count -ne 1) { throw "Could not uniquely identify selected Job process PID $processId." }
                $processes += [ordered]@{pid=$processId;creation_ticks=$candidateObservation.creation_ticks;parent_pid=$candidate[0].ParentProcessId;name=$candidate[0].Name;executable_path=$candidate[0].ExecutablePath;command_line=$candidate[0].CommandLine;state=$candidateObservation.state;job_member=$true}
                $script:Et21ControlRuntime.processes = $processes
            }
            $memberListAfter = Get-ET21NativeJobProcesses ([string]$job.generation)
            $memberPidsAfter = @($memberListAfter.process_ids | ForEach-Object { [uint32]$_ } | Sort-Object)
            if (-not $memberListAfter.ok -or [uint32]$memberListAfter.active_processes -ne $processes.Count -or (($memberPids | Sort-Object) -join ',') -cne ($memberPidsAfter -join ',')) { throw 'Selected Job membership changed during complete process identity capture.' }
            if (@($processes | Where-Object { $_.name -match '(?i)^qemu.*\.exe$' }).Count -eq 0) { throw 'No QEMU process is observed in the complete selected Windows Job topology.' }
            if (@($processes | Where-Object { [uint32]$_.pid -eq [uint32]$job.process_id -and [uint64]$_.creation_ticks -eq [uint64]$job.process_creation_ticks }).Count -ne 1) { throw 'Captured process topology does not include exactly the authenticated Job owner process.' }
            $serial = $inventory.data.targets | Where-Object { $_.serial -ceq 'emulator-5574' } | Select-Object -First 1
            if (@($processes).Count -ne [uint32]$process.active_processes) { throw 'Captured process identities do not cover every active selected Job member.' }
            $script:Et21ControlRuntime.processes = $processes
            $script:Et21ControlRuntime.ready = $true
            $script:Et21ControlRuntime.topology_capture = 'complete'
            return [ordered]@{ ready=$true; serial=$serial.serial; boot_complete=$false; job_generation=$job.generation; process_id=$job.process_id; creation_ticks=$job.process_creation_ticks; active_processes=$process.active_processes; processes=$processes; reservation=$snapshot.files['5574.lock']; guest_modified=$false; production_inventory=$inventory }
        }
        'negative-control' {
            $unrelated = $script:Et21ControlPreflight.unrelated_process_survival_identity
            $observation = Get-ET21NativeProcessObservation ([uint32]$unrelated.pid) ([string]$Context.runtime.job_generation) ([uint64]$unrelated.creation_ticks)
            return [ordered]@{match=($observation.job_member -eq $true); unrelated_process=$observation}
        }
        'poststop' {
            $snapshot = Get-ET21ReservationSnapshot $root
            Assert-ET21CompleteNamespaceSnapshot $snapshot
            if ($Context.before) { Assert-ET21ReservationUnchanged $Context.before $snapshot '5574.lock' }
            $record = $snapshot.files['5574.lock'].record
            if ($record.state -cne 'RETIRED' -or [string]$record.serial -cne 'emulator-5574' -or [string]$record.windows_job.generation -cne [string]$Context.runtime.job_generation -or [uint32]$record.windows_job.process_id -ne [uint32]$Context.runtime.process_id -or [uint64]$record.windows_job.process_creation_ticks -ne [uint64]$Context.runtime.creation_ticks) { throw 'Final selected record did not preserve the exact RETIRED CONTROL identity.' }
            $process = Get-ET21NativeProcessObservation ([uint32]$Context.runtime.process_id) ([string]$Context.runtime.job_generation) ([uint64]$Context.runtime.creation_ticks)
            $ownedProcessProof = Get-ET21OwnedProcessStopProof $Context.runtime.processes ([string]$Context.runtime.job_generation) { param($processId,$generation,$ticks) Get-ET21NativeProcessObservation $processId $generation $ticks }
            $job = Get-ET21NativeJobObservation ([string]$Context.runtime.job_generation)
            $processClean = $process.state -in @('absent','exited','reused') -and $ownedProcessProof.verified
            $jobClean = $job.job_absent -or [uint32]$job.active_processes -eq 0
            $adb = Join-Path $Context.managed_root 'managed\sdk\platform-tools\adb.exe'
            $adbResult = & $Context.command_runner $adb @('devices','-l') (Join-Path $script:Et21ObserverEvidenceRoot 'adb-devices-after-stop.log') 30 @{} $false
            if ($adbResult.ExitCode -ne 0) { throw 'ADB cleanup inventory failed after authenticated stop.' }
            $adbClean = $adbResult.Output -notmatch '(?m)^emulator-5574\s+'
            $inventoryResult = & $Context.command_runner $Context.executable @('devices','--json') (Join-Path $script:Et21ObserverEvidenceRoot 'control-devices-after-stop.json') 30 @{EMUTRIM_HOME=$Context.managed_root} $false
            if ($inventoryResult.ExitCode -ne 0) { throw 'Production reservation observer failed after authenticated stop.' }
            $inventory = $inventoryResult.Output | ConvertFrom-Json -ErrorAction Stop
            $retired = @($inventory.data.reservations | Where-Object { [int]$_.console_port -eq 5574 -and [int]$_.adb_port -eq 5575 -and $_.state -ceq 'retired' -and $_.locked -eq $false -and $_.avd_name -ceq [string]$Context.authority.expected_avd_name -and [IO.Path]::GetFullPath([string]$_.avd_path) -ieq [IO.Path]::GetFullPath([string]$Context.authority.expected_avd_path) })
            if ($inventory.ok -ne $true -or $inventory.data.reservation_error -or $retired.Count -ne 1) { throw 'Production inventory does not confirm the exact unlocked RETIRED selected pair.' }
            $consoleClean = Test-ET21TcpPortQuiescent 5574
            $adbPortClean = Test-ET21TcpPortQuiescent 5575
            $unrelated = $Context.preflight.unrelated_process_survival_identity
            $unrelatedAfter = Get-ET21NativeProcessObservation ([uint32]$unrelated.pid) '' ([uint64]$unrelated.creation_ticks)
            $pairUnlocked = -not (Get-ET21NativePairLockObservation $recordPath).locked
            return [ordered]@{ready=($processClean -and $jobClean -and $adbClean -and $consoleClean -and $adbPortClean -and $pairUnlocked -and $unrelatedAfter.state -eq 'running');owned_processes_terminated=$processClean;process_observation=$process;owned_process_observations=$ownedProcessProof;job_active_processes=$job.active_processes;job_absent=$job.job_absent;job_observation=$job;console_quiescent=$consoleClean;adb_quiescent=$adbClean;adb_port_quiescent=$adbPortClean;ports_quiescent=($consoleClean -and $adbPortClean);pair_lock_unlocked=$pairUnlocked;reservation_state=$record.state;final_record=$snapshot.files['5574.lock'];production_inventory=$inventory;nonselected_reservations_unchanged=$true;unrelated_process_survived=($unrelatedAfter.state -eq 'running');unrelated_process_observation=$unrelatedAfter}
        }
        default { throw "Unknown CONTROL observer phase: $Phase" }
    }
}

function Get-ET21ReservationSnapshot {
    param([string] $Root)
    $snapshot = [ordered]@{ root=$Root; exists=$false; status='missing'; observer_error=$null; files=[ordered]@{} }
    try { $rootItem = Get-Item -LiteralPath $Root -Force -ErrorAction Stop }
    catch {
        if ($_.CategoryInfo.Category -eq [Management.Automation.ErrorCategory]::PermissionDenied -or $_.Exception -is [UnauthorizedAccessException]) { $snapshot.status='inaccessible'; $snapshot.observer_error=$_.Exception.Message }
        elseif ($_.CategoryInfo.Category -eq [Management.Automation.ErrorCategory]::ObjectNotFound) { $snapshot.status='missing' }
        else { $snapshot.status='inaccessible'; $snapshot.observer_error=$_.Exception.Message }
        return $snapshot
    }
    if (-not $rootItem.PSIsContainer) { $snapshot.status='rejected_malformed'; $snapshot.observer_error='Reservation root path is not a directory.'; return $snapshot }
    $snapshot.exists=$true
    try { $files = @(Get-ChildItem -LiteralPath $Root -File -Force -ErrorAction Stop | Sort-Object Name) }
    catch { $snapshot.status='inaccessible'; $snapshot.observer_error=$_.Exception.Message; return $snapshot }
    if ($files.Count -eq 0) { $snapshot.status='valid_empty'; return $snapshot }
    $manifest = $null
    $manifestFile = $files | Where-Object Name -CEQ 'manifest.json' | Select-Object -First 1
    if ($manifestFile) {
        try { $manifest = Get-Content -LiteralPath $manifestFile.FullName -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop }
        catch {
            $snapshot.status=if($_.CategoryInfo.Category -eq [Management.Automation.ErrorCategory]::PermissionDenied -or $_.Exception -is [UnauthorizedAccessException]){'inaccessible'}else{'rejected_malformed'}
            $snapshot.observer_error="Reservation manifest could not be read or parsed: $($_.Exception.Message)"
        }
    } else { $snapshot.status='rejected_malformed'; $snapshot.observer_error='Reservation manifest is absent.' }
    foreach ($file in $files) {
        try {
            $item = [ordered]@{ sha256=(Get-ET21Hash $file.FullName); length=$file.Length; last_write_utc=$file.LastWriteTimeUtc.ToString('o') }
            if ($file.Name -match '^(\d+)\.lock$') {
                if (-not $manifest) { throw 'Cannot authenticate a reservation file without a valid manifest.' }
                $port = [int]$Matches[1]
                $index = [int](($port - 5554) / 2)
                if ($index -lt 0 -or $index -ge @($manifest.pairs).Count) { throw "Reservation file is outside the registered port range: $($file.Name)" }
                $item.file_identity = $manifest.pairs[$index] | ConvertTo-Json -Compress
                $item.record = Get-Content -LiteralPath $file.FullName -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
            }
            $snapshot.files[$file.Name] = $item
        } catch {
            $snapshot.status=if($_.CategoryInfo.Category -eq [Management.Automation.ErrorCategory]::PermissionDenied -or $_.Exception -is [UnauthorizedAccessException]){'inaccessible'}else{'rejected_malformed'}
            if (-not $snapshot.observer_error) { $snapshot.observer_error=$_.Exception.Message }
            $snapshot.files[$file.Name]=[ordered]@{observer_error=$_.Exception.Message}
        }
    }
    if (-not $snapshot.observer_error) { $snapshot.status='present_unverified' }
    return $snapshot
}

function Assert-ET21CompleteNamespaceSnapshot($Snapshot) {
    if ($Snapshot.status -eq 'inaccessible') { throw "Reservation namespace is inaccessible: $($Snapshot.observer_error)" }
    if ($Snapshot.status -eq 'missing' -or -not $Snapshot.exists) { throw 'Reservation namespace is missing.' }
    if ($Snapshot.status -eq 'valid_empty') { throw 'Reservation namespace is valid but empty; no registered authority was observed.' }
    if ($Snapshot.status -eq 'rejected_malformed') { throw "Reservation namespace contains malformed or rejected registered authority: $($Snapshot.observer_error)" }
    if (-not $Snapshot.files.Contains('manifest.json')) { throw 'Reservation namespace manifest is absent.' }
    $records = @($Snapshot.files.Keys | Where-Object { $_ -match '^\d+\.lock$' })
    if ($script:Et21TestMode) { if ($records.Count -lt 2) { throw 'Synthetic reservation namespace lacks registered test pairs.' }; return }
    if ($records.Count -ne 65) { throw "Expected all 65 reservation pair records; observed $($records.Count)." }
    if ($Snapshot.files.Count -ne 66) { throw "Reservation namespace contains an unexpected or missing file; observed $($Snapshot.files.Count)." }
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
    if ([string]$Config.expected_record_sha256 -notmatch '^[0-9a-fA-F]{64}$' -or -not $Config.expected_file_identity) { throw 'Pair authority must include exact expected record SHA256 and registered file identity.' }
    if (-not $Snapshot.files.Contains($RecordName)) { throw 'Expected reservation record is absent.' }
    if ($Snapshot.files[$RecordName].sha256 -cne [string]$Config.expected_record_sha256 -or $Snapshot.files[$RecordName].file_identity -cne ($Config.expected_file_identity | ConvertTo-Json -Compress)) { throw 'Reservation record identity/hash mismatch.' }
    $record = $Snapshot.files[$RecordName].record
    if ($record.state -cne 'RETIRED' -or [int]$record.port -ne 5574 -or [int]$record.port + 1 -ne 5575) { throw 'Approved pair record is not the exact RETIRED 5574/5575 authority.' }
    if ([string]$record.avd.name -cne [string]$Config.expected_avd_name -or [IO.Path]::GetFullPath([string]$record.avd.path) -ine [IO.Path]::GetFullPath([string]$Config.expected_avd_path)) { throw 'Approved pair record does not bind the exact authorized AVD identity.' }
    $job = $record.windows_job
    if (-not $job -or [string]$job.generation -notmatch '^[0-9a-fA-F]{32}$' -or [uint32]$job.process_id -eq 0 -or [uint64]$job.process_creation_ticks -eq 0) { throw 'Approved RETIRED pair lacks its complete prior Windows Job identity.' }
}

function Assert-ET21Baseline {
    param($Identity)
    if ($script:Et21TestMode -and $Identity -and $Identity.emulator_version -ceq '37.2.12.0' -and [string]$Identity.build -ceq '16428233' -and [string]$Identity.executable_sha256 -match '^[0-9a-fA-F]{64}$') { return }
    $approved = $Identity -and
        $Identity.emulator_version -ceq '37.2.12.0' -and
        [string]$Identity.build -ceq '16428233' -and
        [string]$Identity.executable_sha256 -ceq '653dfa9797ea524723c3eef98fd532776de9a056a1de2ef389dce782ab92037d' -and
        [IO.Path]::GetFullPath([string]$Identity.executable_path) -ieq 'C:\Users\Ivan\.emutrim-testlab\managed\sdk\emulator\emulator.exe' -and
        [IO.Path]::GetFullPath([string]$Identity.managed_sdk_path) -ieq 'C:\Users\Ivan\.emutrim-testlab\managed\sdk'
    if (-not $approved) { throw 'CONTROL baseline is not the exact owner-approved provisional Emulator 37.2.12.0 build 16428233 executable and managed SDK.' }
}

function Assert-ET21ManagedControlAvd {
    param($Inventory, $Authority, [string] $ManagedRoot)
    if ([IO.Path]::GetFullPath([string]$Inventory.data.testlab_root) -ine [IO.Path]::GetFullPath($ManagedRoot)) { throw 'Production inventory does not bind the authorized managed root.' }
    $matches = @($Inventory.data.testlab_avds | Where-Object {
        $_.name -ceq [string]$Authority.expected_avd_name -and
        $_.origin -ceq 'managed' -and
        $_.config_path -and
        [IO.Path]::GetFullPath([IO.Path]::GetDirectoryName([string]$_.config_path)) -ieq [IO.Path]::GetFullPath([string]$Authority.expected_avd_path)
    })
    if ($matches.Count -ne 1) { throw 'Managed-root inventory does not prove one exact CONTROL AVD identity and path.' }
    return $matches[0]
}

function Assert-ET21ControlPlan {
    param($Plan, $Auth)
    if ($Auth.approved -ne $true -or [string]::IsNullOrWhiteSpace([string]$Auth.authorization_id)) { throw 'Runtime authorization is missing or refused.' }
    Assert-ET21Baseline $Auth.baseline_identity
    if ($Auth.owner_authorization_id -cne 'owner-approved-2026-10-08-emulator-37.2.12-control' -or $Auth.owner_authorization_scope -cne 'provisional-only' -or @($Auth.owner_approved_scenarios).Count -ne 1 -or $Auth.owner_approved_scenarios[0] -cne 'ET4_CONTROL_START_STOP' -or [int]$Auth.owner_launch_budget -ne 1) { throw 'Owner authorization does not bind this provisional baseline, scenario, and one-launch budget.' }
    if ($Plan.baseline_identity -ceq $null -or (ConvertTo-Json -InputObject $Plan.baseline_identity -Compress) -cne (ConvertTo-Json -InputObject $Auth.baseline_identity -Compress)) { throw 'Runtime baseline identity does not match approved baseline.' }
    if (@($Plan.scenarios).Count -ne 1 -or $Plan.scenarios[0].id -cne 'ET4_CONTROL_START_STOP' -or [int]$Plan.scenarios[0].launches -ne 1) { throw 'Only the exact one-launch ET4_CONTROL_START_STOP plan is executable.' }
    if ($null -eq $Auth.scenarios -or @($Auth.scenarios).Count -ne 1 -or $Auth.scenarios[0] -cne 'ET4_CONTROL_START_STOP' -or [int]$Auth.launch_count -ne 1) { throw 'Authorization must approve exactly ET4_CONTROL_START_STOP with launch_count=1.' }
    if ([int]$Plan.max_launch_count -ne 1) { throw 'CONTROL plan max_launch_count must be exactly one.' }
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
    if ($Observation.state -ceq 'absent') { return 'terminated' }
    if ([uint32]$Observation.pid -ne $ExpectedProcessId) { return 'observation_error' }
    if ([uint64]$Observation.creation_ticks -ne $CreationTicks) { return 'terminated' }
    if ($Observation.state -ceq 'running') { return 'running_after_stop' }
    if ($Observation.state -ceq 'exited') { return 'terminated' }
    return 'unknown'
}

function Get-ET21OwnedProcessStopProof {
    param($Processes, [string] $Generation, [scriptblock] $Observe)
    if (-not $Generation -or @($Processes).Count -eq 0) { throw 'No captured owned process identities are available for post-stop verification.' }
    $observations = @()
    foreach ($owned in $Processes) {
        if ([uint32]$owned.pid -eq 0 -or [uint64]$owned.creation_ticks -eq 0 -or $owned.job_member -ne $true) { throw 'Captured owned process lacks exact PID, creation ticks, or Job membership.' }
        $after = & $Observe ([uint32]$owned.pid) $Generation ([uint64]$owned.creation_ticks)
        if (-not $after.ok -or [uint32]$after.pid -ne [uint32]$owned.pid -or [string]$after.generation -cne $Generation -or $after.state -notin @('absent','exited','reused')) { throw "Captured owned process remains active or unresolved after stop: PID $($owned.pid), state $($after.state)." }
        if (($after.state -eq 'exited' -and [uint64]$after.creation_ticks -ne [uint64]$owned.creation_ticks) -or ($after.state -eq 'reused' -and [uint64]$after.creation_ticks -eq [uint64]$owned.creation_ticks)) { throw "Captured owned process identity comparison failed after stop: PID $($owned.pid)." }
        $observations += [ordered]@{captured=$owned;after=$after;terminated=$true}
    }
    return [ordered]@{verified=$true;count=$observations.Count;observations=$observations}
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
    $stream = [IO.File]::Open($CounterPath, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    try {
        $reader = [IO.StreamReader]::new($stream, [Text.Encoding]::UTF8, $true, 1024, $true)
        $count = 0
        while ($null -ne ($line = $reader.ReadLine())) {
            if ([string]::IsNullOrWhiteSpace($line)) { throw 'Durable launch counter contains an empty row.' }
            try { $entry = $line | ConvertFrom-Json -ErrorAction Stop }
            catch { throw "Durable launch counter JSON is malformed: $($_.Exception.Message)" }
            if ($entry.schema -ne 1 -or [string]::IsNullOrWhiteSpace([string]$entry.scenario) -or [int]$entry.attempt -ne ($count + 1) -or -not $entry.started_utc) { throw 'Durable launch counter is malformed or nonsequential.' }
            $count++
        }
        $reader.Dispose()
        if ($count -ge $Budget) { throw 'Durable emulator launch budget is exhausted.' }
        $row = @{ schema=1; scenario=$ScenarioId; attempt=$count + 1; started_utc=[DateTime]::UtcNow.ToString('o') } | ConvertTo-Json -Compress
        $stream.Seek(0, [IO.SeekOrigin]::End) | Out-Null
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
    $script:Et21NativeObserverEvidence = Initialize-ET21NativeObserver $EvidenceRoot
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
    $known = Get-ET21KnownFolderLocalAppData
    $reservationRoot = Join-Path $known 'EmuTrim\reservations-v1'
    $before = Get-ET21ReservationSnapshot $reservationRoot
    $script:preflightPartial = [ordered]@{ token_sid=$sid; known_folder_local_app_data=$known; reservation_namespace=$before; reservation_snapshot_before=$before; source_executable=$Executable; source_executable_sha256=(Get-ET21Hash $Executable); managed_root_environment=$env:EMUTRIM_HOME; local_app_data_environment=$env:LOCALAPPDATA; app_data_environment=$env:APPDATA; user_profile_environment=$env:USERPROFILE; observer_command=@($Executable,'devices','--json'); namespace_status=$before.status; emulator_launches=0 }
    if ($before.status -ne 'present_unverified' -or -not $before.exists) {
        $message = switch ($before.status) { 'missing' {'Reservation namespace is missing.'}; 'inaccessible' {"Reservation namespace is inaccessible: $($before.observer_error)"}; 'valid_empty' {'Reservation namespace is valid but empty.'}; 'rejected_malformed' {"Reservation authority is malformed or rejected: $($before.observer_error)"}; default {'Reservation namespace is not a complete readable inventory.'} }
        return [ordered]@{token_sid=$sid;known_folder_local_app_data=$known;reservation_namespace=$before;runtime_ready=$false;runtime_blockers=@($message);namespace_status=$before.status;production_observer='not queried because read-only filesystem inventory was incomplete';source_executable=$Executable;source_executable_sha256=$script:preflightPartial.source_executable_sha256;observer_command=@($Executable,'devices','--json');emulator_launches=0}
    }
    Assert-ET21CompleteNamespaceSnapshot $before
    $devices = Invoke-ET21Native $Executable @('devices','--json') (Join-Path $EvidenceRoot 'devices-json.log') 60
    if ($devices.ExitCode -ne 0) { throw 'Packaged devices inventory failed; reservation/ADB ownership is unknown.' }
    $envelope = $devices.Output | ConvertFrom-Json -ErrorAction Stop
    $script:preflightPartial.production_inventory=$envelope
    if ($envelope.ok -ne $true -or $envelope.data.reservation_error) {
        $script:preflightPartial.namespace_status='rejected_registered_authority'
        $reason = if($envelope.data.reservation_error){[string]$envelope.data.reservation_error}else{'production devices observer returned ok=false'}
        return [ordered]@{token_sid=$sid;known_folder_local_app_data=$known;reservation_namespace=$before;production_inventory=$envelope;runtime_ready=$false;runtime_blockers=@("Production registered-authority validation failed: $reason");namespace_status='rejected_registered_authority';production_observer='rejected or could not authenticate registered authority';source_executable=$Executable;source_executable_sha256=$script:preflightPartial.source_executable_sha256;observer_command=@($Executable,'devices','--json');emulator_launches=0}
    }
    $inventory = $envelope.data
    $managed = Invoke-ET21Native $Executable @('managed','root') (Join-Path $EvidenceRoot 'managed-root-preflight.log') 30
    if ($managed.ExitCode -ne 0) { throw 'Could not resolve EmuTrim managed root.' }
    $managedPath = Get-ET21ManagedRootFromOutput $managed.Output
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
        if ($record -and $record.windows_job -and $record.windows_job.process_id) {
            $job = $record.windows_job
            $observation = Get-ET21NativeProcessObservation ([uint32]$job.process_id) ([string]$job.generation) ([uint64]$job.process_creation_ticks)
            $reservationJobs += [ordered]@{ record=$entry.Key; expected_generation=$job.generation; expected_pid=$job.process_id; expected_creation_ticks=$job.process_creation_ticks; observation=$observation }
        }
    }
    $tcpListeners = @()
    if (Get-Command Get-NetTCPConnection -ErrorAction SilentlyContinue) { $tcpListeners = @(Get-NetTCPConnection -State Listen -ErrorAction Stop | Where-Object { $_.LocalPort -in @(5574,5575) } | ForEach-Object { [ordered]@{ local_address=$_.LocalAddress; local_port=$_.LocalPort; pid=$_.OwningProcess } }) }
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
    $whpx = [ordered]@{ verified=$false; exit_code=$null; output='not queried: managed SDK Emulator version is not an authorized runtime baseline' }
    if (Test-Path -LiteralPath $adb -PathType Leaf) { $null = Invoke-ET21Native $adb @('version') (Join-Path $EvidenceRoot 'adb-version.log') 20 }
    $blockers = [Collections.Generic.List[string]]::new()
    if (-not $authority) { $blockers.Add('No explicit independent-profile or authorized RETIRED-pair authority was supplied.') }
    if (-not (Test-Path -LiteralPath $emulator -PathType Leaf) -or -not (Test-Path -LiteralPath $adb -PathType Leaf)) { $blockers.Add('Managed SDK Emulator/ADB executable identity is unavailable.') }
    if (-not $inventory.adb_available) { $blockers.Add('ADB target inventory is unavailable.') }
    if (@($inventory.targets | Where-Object { $_.identity -notin @('emulator') }).Count -gt 0) { $blockers.Add('ADB inventory contains physical or ambiguous targets.') }
    if ($processes.Count -gt 0) { $blockers.Add('Existing Emulator/QEMU/helper process requires explicit ownership resolution.') }
    if (@($processes | Where-Object { -not $_.observation_ok }).Count -gt 0) { $blockers.Add('Native process identity observation failed for an existing Emulator/QEMU/helper.') }
    $selectedJobs = @($reservationJobs | Where-Object { $_.record -ceq '5574.lock' })
    if ($selectedJobs.Count -ne 1) { $blockers.Add('The selected 5574 prior Job identity is missing or ambiguous.') }
    else {
        $selectedJob = $selectedJobs[0]
        $jobObservation = $selectedJob.observation
        $jobState = Get-ET21PostStopProcessState $jobObservation ([uint32]$selectedJob.expected_pid) ([uint64]$selectedJob.expected_creation_ticks)
        if (-not $jobObservation.ok -or $jobState -eq 'running_after_stop' -or $null -eq $jobObservation.active_processes -or [uint32]$jobObservation.active_processes -gt 0) { $blockers.Add('The selected 5574 prior Job/process is ambiguous or not quiescent.') }
    }
    if ($tcpListeners.Count -gt 0) { $blockers.Add('One or more supported Emulator ports are already listening.') }
    if (-not $whpx.verified) { $blockers.Add('WHPX acceleration was not queried because this read-only preflight has no owner-authorized baseline Emulator executable.') }
    if (@($avdConfig | Where-Object { -not $_.ram_mb -or -not $_.image_exists -or $_.android_image_page_size -eq 'unknown; not inferred from host page size' }).Count -gt 0) { $blockers.Add('Managed AVD RAM, system image, or Android page-size configuration is incomplete.') }
    if ($authority -and -not $authority.expected_avd_name) { $blockers.Add('Authority config does not bind an exact managed AVD name.') }
    if ($authority -and $authority.expected_avd_name -and @($avdConfig | Where-Object { $_.name -ceq [string]$authority.expected_avd_name -and $_.ownership -eq 'managed' -and $_.state -eq 'stopped' }).Count -ne 1) { $blockers.Add('The exact authority-bound managed AVD is not uniquely present and stopped.') }
    $report = [ordered]@{
        token_sid=$sid; known_folder_local_app_data=$known; reservation_namespace=$before; namespace_status='valid_registered'; source_executable=$Executable; source_executable_sha256=(Get-ET21Hash $Executable); process_environment=[ordered]@{EMUTRIM_HOME=$env:EMUTRIM_HOME;LOCALAPPDATA=$env:LOCALAPPDATA;APPDATA=$env:APPDATA;USERPROFILE=$env:USERPROFILE}; observer_command=@($Executable,'devices','--json'); production_observer='passed; validates manifest and registered file identity'; reservation_snapshot_before=$before
        managed_root=$managedPath; managed_avds=$avdConfig; sdk_root=$sdk; emulator_path=$emulator; emulator_sha256=$(if(Test-Path -LiteralPath $emulator){Get-ET21Hash $emulator}else{$null}); adb_path=$adb; adb_sha256=$(if(Test-Path -LiteralPath $adb){Get-ET21Hash $adb}else{$null}); adb_server=$adbServer; adb_inventory=$inventory
        host=[ordered]@{ caption=$os.Caption; version=$os.Version; build=$os.BuildNumber; host_page_size_bytes=[Environment]::SystemPageSize }
        whpx=$whpx; host_configuration='read-only inventory only; no host setting changed'; ports_listening=$tcpListeners; processes=$processes; reservation_jobs=$reservationJobs; conflicting_jobs=$reservationJobs;
        ram_image_configuration=$avdConfig; authority_mode=$(if($authority){$authority.mode}else{'none'}); runtime_ready=($blockers.Count -eq 0); runtime_blockers=@($blockers)
    }
    $after = Get-ET21ReservationSnapshot $reservationRoot
    Assert-ET21CompleteNamespaceSnapshot $after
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

function Invoke-ET21ControlScenario {
    param($Scenario, $Auth, $Plan, [string] $Executable, [string] $EvidenceRoot, $Before, $Authority, [string] $ManagedRoot)
    if (-not $script:Et21ScenarioCommands) { $script:Et21ScenarioCommands = [Collections.Generic.List[object]]::new() }
    $rawCommandRunner = if ($script:Et21CommandRunner) { $script:Et21CommandRunner } else {
        { param($file,$commandArgs,$log,$timeout,$environment,$lifecycle) Invoke-ET21Native $file $commandArgs $log $timeout $null $environment -Lifecycle:$lifecycle }
    }
    $commandEvidence = $script:Et21ScenarioCommands
    $recordedCommandInvoker = ${function:Invoke-ET21RecordedCommand}
    $commandRunner = { param($file,$commandArgs,$log,$timeout,$environment,$lifecycle) & $recordedCommandInvoker $commandEvidence $rawCommandRunner $file $commandArgs $log $timeout $environment $lifecycle }.GetNewClosure()
    $script:Et21EvidenceCommandRunner = $commandRunner
    $observers = if ($script:Et21TestMode -and $global:Et21TestRuntimeObserver) { $global:Et21TestRuntimeObserver } elseif ($script:Et21RuntimeObserver) { $script:Et21RuntimeObserver } else { $null }
    $recordName = '5574.lock'
    Assert-ET21PairAuthority $Authority $Before $recordName
    $managedSdk = Join-Path $ManagedRoot 'managed\sdk'
    $runtimeEmulator = Join-Path $managedSdk 'emulator\emulator.exe'
    if (-not (Test-Path -LiteralPath $managedSdk -PathType Container) -or -not (Test-Path -LiteralPath $runtimeEmulator -PathType Leaf)) { throw 'Managed SDK root or Emulator executable is absent.' }
    if (-not $script:Et21TestMode -and ([IO.Path]::GetFullPath($managedSdk) -ine [IO.Path]::GetFullPath([string]$Auth.baseline_identity.managed_sdk_path) -or [IO.Path]::GetFullPath($runtimeEmulator) -ine [IO.Path]::GetFullPath([string]$Auth.baseline_identity.executable_path))) { throw 'Runtime Emulator path or managed SDK identity does not match the owner-approved baseline.' }
    $runtimeEmulatorHash = Get-ET21Hash $runtimeEmulator
    if ($runtimeEmulatorHash -cne [string]$Auth.baseline_identity.executable_sha256) { throw "Managed SDK Emulator SHA256 does not match the authorized provisional baseline; refusing the installed or substituted runtime executable: $runtimeEmulator" }
    $baselineExe = [IO.Path]::GetFullPath([string]$Auth.baseline_identity.executable_path)
    if ((Get-ET21Hash $baselineExe) -cne [string]$Auth.baseline_identity.executable_sha256) { throw 'Owner-approved provisional Emulator executable SHA256 mismatch.' }
    $baselineVersion = & $commandRunner $baselineExe @('-version') (Join-Path $EvidenceRoot 'emulator-version.log') 30 @{} $false
    if ($baselineVersion.ExitCode -ne 0 -or $baselineVersion.Output -notmatch '37\.2\.12\.0' -or $baselineVersion.Output -notmatch '16428233') { throw 'Owner-approved Emulator version/build mismatch.' }
    $accel = & $commandRunner $baselineExe @('-accel-check') (Join-Path $EvidenceRoot 'emulator-accel-check.log') 30 @{} $false
    if ($accel.ExitCode -ne 0 -or $accel.Output -notmatch '(?i)WHPX.*(usable|installed|available)') { throw 'Approved Beta acceleration preflight did not pass.' }
    $adb = Join-Path $managedSdk 'platform-tools\adb.exe'
    if (-not (Test-Path -LiteralPath $adb -PathType Leaf)) { throw 'Managed SDK ADB executable is absent.' }
    $adbVersion = & $commandRunner $adb @('version') (Join-Path $EvidenceRoot 'adb-version.log') 30 @{} $false
    if ($adbVersion.ExitCode -ne 0 -or $adbVersion.Output -notmatch '(?i)Android Debug Bridge version') { throw 'Managed SDK ADB identity/version verification failed.' }
    $adbInventory = & $commandRunner $adb @('devices','-l') (Join-Path $EvidenceRoot 'adb-devices-before.log') 30 @{} $false
    $adbRows=@($adbInventory.Output -split "`r?`n" | Select-Object -Skip 1 | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    if ($adbInventory.ExitCode -ne 0 -or $adbInventory.Output -notmatch '(?m)^List of devices attached\s*$' -or $adbRows.Count -gt 0) { throw 'ADB inventory has an active or unresolved device target.' }
    $doctorArgs = @('doctor',[string]$Authority.expected_avd_name,'--managed','--json')
    $doctor = & $commandRunner $Executable $doctorArgs (Join-Path $EvidenceRoot 'control-avd-doctor.json') 120 @{EMUTRIM_HOME=$ManagedRoot} $false
    $doctorJson = $doctor.Output | ConvertFrom-Json -ErrorAction Stop
    $requiredAvdChecks = @('avd_config','system_image','image','ram')
    if ($doctor.ExitCode -ne 0 -or $doctorJson.ok -ne $true -or $doctorJson.data.failures -ne 0 -or @($doctorJson.data.checks | Where-Object { $_.name -in $requiredAvdChecks -and $_.status -eq 'ok' }).Count -ne $requiredAvdChecks.Count -or @($doctorJson.data.checks | Where-Object { $_.name -eq 'ram' -and $_.message -match 'incompatible' }).Count -gt 0) { throw 'Managed CONTROL AVD doctor checks did not prove valid image and compatible RAM configuration.' }
    $productionInventory = & $commandRunner $Executable @('devices','--json') (Join-Path $EvidenceRoot 'production-inventory-before.json') 60 @{EMUTRIM_HOME=$ManagedRoot} $false
    if (-not $script:Et21TestMode -and $productionInventory.ExitCode -ne 0) { throw 'Packaged production reservation inventory failed.' }
    $inventoryEnvelope = $null
    if (-not $script:Et21TestMode) {
        $inventoryEnvelope = $productionInventory.Output | ConvertFrom-Json -ErrorAction Stop
        if ($inventoryEnvelope.ok -ne $true -or $inventoryEnvelope.data.reservation_error) { throw 'Production observer rejected reservation namespace or registered file identity.' }
        if (@($inventoryEnvelope.data.targets).Count -ne 0) { throw 'Production inventory contains active or unresolved ADB targets.' }
        $selectedAvd = Assert-ET21ManagedControlAvd $inventoryEnvelope $Authority $ManagedRoot
        $selectedReservation = @($inventoryEnvelope.data.reservations | Where-Object { [int]$_.console_port -eq 5574 -and [int]$_.adb_port -eq 5575 -and $_.state -ceq 'retired' -and $_.locked -eq $false -and $_.avd_name -ceq [string]$Authority.expected_avd_name -and [IO.Path]::GetFullPath([string]$_.avd_path) -ieq [IO.Path]::GetFullPath([string]$Authority.expected_avd_path) })
        if ($selectedReservation.Count -ne 1) { throw 'Production observer does not prove the exact unlocked RETIRED 5574/5575 AVD pair.' }
        $verifiedSnapshot = Get-ET21ReservationSnapshot (Join-Path (Get-ET21KnownFolderLocalAppData) 'EmuTrim\reservations-v1')
        Assert-ET21CompleteNamespaceSnapshot $verifiedSnapshot
        Assert-ET21ReservationUnchanged $Before $verifiedSnapshot ''
        Assert-ET21PairAuthority $Authority $verifiedSnapshot '5574.lock'
        $Before = $verifiedSnapshot
    }
    $script:Et21ScenarioHostChecks = [ordered]@{baseline_executable_path=$baselineExe;baseline_executable_sha256=$runtimeEmulatorHash;baseline_version=$baselineVersion.Output.Trim();baseline_version_exit_code=$baselineVersion.ExitCode;whpx_command=@($baselineExe,'-accel-check');whpx_exit_code=$accel.ExitCode;whpx_output=$accel.Output.Trim();managed_sdk_path=$managedSdk;managed_adb_path=$adb;managed_adb_sha256=(Get-ET21Hash $adb);managed_adb_version=$adbVersion.Output.Trim();managed_adb_version_exit_code=$adbVersion.ExitCode;adb_inventory=$adbInventory.Output;adb_inventory_exit_code=$adbInventory.ExitCode;avd_doctor=$doctorJson;selected_managed_avd=$selectedAvd;production_inventory_before=$inventoryEnvelope}
    $observer = if ($observers) { $observers } elseif ($script:Et21TestMode) { { param($phase,$context) if($phase -eq 'prestart'){$script:Et21SyntheticPreflight}elseif($phase -eq 'started'){$script:Et21SyntheticRuntime}elseif($phase -eq 'negative-control'){$script:Et21SyntheticNegativeControl}else{$script:Et21SyntheticPostflight} }.GetNewClosure() } else { { param($phase,$context) Get-ET21ControlRuntimeObservation $phase $context }.GetNewClosure() }
    $pre = & $observer 'prestart' ([pscustomobject]@{ authority=$Authority; before=$Before; baseline=$Auth.baseline_identity; adb=$adb; production_inventory=$inventoryEnvelope })
    $script:Et21ControlPreflight = $pre
    if ($pre.ready -ne $true -or $null -eq $pre.unrelated_process_survival_identity -or [uint32]$pre.unrelated_process_survival_identity.pid -eq 0 -or [uint64]$pre.unrelated_process_survival_identity.creation_ticks -eq 0) { throw "Host preflight did not prove conflict-free exact-pair CONTROL readiness: $($pre | ConvertTo-Json -Compress -Depth 8)" }
    $counterPath = "$($script:Et21AuthorizationPath).ET4_CONTROL_START_STOP.launch-counter.jsonl"
    Add-ET21LaunchAttempt $counterPath $Scenario.id 1
    $startedAt = [DateTime]::UtcNow
    $startArgs = @('start',[string]$Authority.expected_avd_name,'--managed','--no-slim','--reservation-port=5574',"--reservation-sha256=$($Authority.expected_record_sha256)",'--timings')
    $script:Et21LaunchInvoked = $true
    $script:Et21AuthorizedAvdName = [string]$Authority.expected_avd_name
    $script:Et21ControlAuthority = $Authority
    $script:Et21TimeoutHandler = { param($timeout) Invoke-ET21AuthenticatedTimeoutCleanup $timeout $Executable $ManagedRoot $EvidenceRoot $commandRunner $pre }.GetNewClosure()
    try { $start = & $commandRunner $Executable $startArgs (Join-Path $EvidenceRoot 'control-start.log') 900 @{ EMUTRIM_HOME=$ManagedRoot } $true }
    finally { $script:Et21TimeoutHandler = $null }
    if ($start.ExitCode -ne 0) { throw "Packaged CONTROL start failed with exit $($start.ExitCode)." }
    $runtime = & $observer 'started' ([pscustomobject]@{ authority=$Authority; before=$Before; start=$start; executable=$Executable; baseline=$Auth.baseline_identity; managed_root=$ManagedRoot; command_runner=$commandRunner })
    $script:Et21ControlRuntime = $runtime
    if ($runtime.ready -ne $true -or $runtime.serial -cne 'emulator-5574' -or -not $runtime.job_generation -or @($runtime.processes).Count -eq 0 -or @($runtime.processes).Count -ne [uint32]$runtime.active_processes) { throw 'CONTROL start lacks exact serial, Job, or complete process topology proof.' }
    if ($runtime.guest_modified -ne $false) { throw 'CONTROL mode must not modify guest state.' }
    $statusArgs = @('status','emulator-5574','--json')
    $status = & $commandRunner $Executable $statusArgs (Join-Path $EvidenceRoot 'control-status.json') 60 @{ EMUTRIM_HOME=$ManagedRoot } $false
    if ($status.ExitCode -ne 0) { throw "Packaged CONTROL status failed with exit $($status.ExitCode)." }
    $statusJson = $status.Output | ConvertFrom-Json -ErrorAction Stop
    if ($status.ExitCode -ne 0 -or $statusJson.ok -ne $true -or $statusJson.data.serial -cne 'emulator-5574' -or $statusJson.data.identity -cne 'emulator' -or $statusJson.data.boot_complete -ne $true) { throw 'Packaged status did not report the exact booted CONTROL emulator.' }
    $runtime.boot_complete = $statusJson.data.boot_complete
    $negative = & $observer 'negative-control' ([pscustomobject]@{ runtime=$runtime; status=$statusJson; authority=$Authority })
    if ($negative.match -ne $false) { throw 'CONTROL negative control was not distinguished from selected ownership.' }
    $stopStarted = [DateTime]::UtcNow
    $stopArgs = @('stop','emulator-5574')
    $stop = & $commandRunner $Executable $stopArgs (Join-Path $EvidenceRoot 'control-stop.log') 180 @{ EMUTRIM_HOME=$ManagedRoot } $true
    if ($stop.ExitCode -ne 0) { throw "Authenticated CONTROL stop failed with exit $($stop.ExitCode)." }
    $post = & $observer 'poststop' ([pscustomobject]@{ runtime=$runtime; stop=$stop; authority=$Authority; before=$Before; managed_root=$ManagedRoot; command_runner=$commandRunner; preflight=$pre })
    if ($post.ready -ne $true -or $post.owned_processes_terminated -ne $true -or $post.job_active_processes -ne 0 -or (-not $post.job_absent -and $post.job_active_processes -ne 0) -or -not $post.console_quiescent -or -not $post.adb_quiescent -or -not $post.ports_quiescent -or $post.reservation_state -cne 'RETIRED' -or -not $post.unrelated_process_survived) { throw 'CONTROL stop cleanup or final RETIRED authority proof failed.' }
    $after = if ($script:Et21SnapshotProvider) { & $script:Et21SnapshotProvider } else { Get-ET21ReservationSnapshot (Join-Path (Get-ET21KnownFolderLocalAppData) 'EmuTrim\reservations-v1') }
    Assert-ET21CompleteNamespaceSnapshot $after
    Assert-ET21ReservationUnchanged $Before $after $recordName
    return [ordered]@{ baseline=$Auth.baseline_identity; host_checks=$script:Et21ScenarioHostChecks; preflight=$pre; runtime=$runtime; status=$statusJson; negative_control=$negative; stop=$post; reservations_before=$Before; reservations_after=$after; commands=@($script:Et21ScenarioCommands); launch_count=1 }
}

function Invoke-ET21Acceptance {
    param([string] $ZipPath, [string] $SidecarPath, [string] $ExeHash, [string] $EvidenceParentPath, [string] $PlanPath, [string] $AuthPath)
    $evidence = New-ET21EvidenceRoot $EvidenceParentPath 'acceptance'
    $report = [ordered]@{ schema=1; attempt_id=$script:Et21AttemptId; started_utc=[DateTime]::UtcNow.ToString('o'); evidence_path=$evidence; source_sha=(git -C $script:Et21RepoRoot rev-parse HEAD).Trim(); runner_source_sha=(git -C $script:Et21RepoRoot rev-parse HEAD).Trim(); package_version='PROVISIONAL_DEVELOPMENT_PACKAGE'; package_sha256=$null; sidecar_sha256=$null; executable_sha256=$null; extraction_path=$null; emulator_launches=0; result='CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH'; errors=@(); scenario=$null }
    try {
        $script:Et21LaunchInvoked = $false
        $script:Et21ControlRuntime = $null
        $script:Et21ScenarioCommands = [Collections.Generic.List[object]]::new()
        $script:Et21EvidenceCommandRunner = $null
        $script:Et21ScenarioHostChecks = $null
        $script:Et21ControlPreflight = $null
        if (-not $PlanPath -or -not $AuthPath) { throw 'Acceptance requires reviewed RuntimePlan and AuthorizationFile.' }
        $auth = Get-Content -LiteralPath $AuthPath -Raw | ConvertFrom-Json -ErrorAction Stop
        $plan = Get-Content -LiteralPath $PlanPath -Raw | ConvertFrom-Json -ErrorAction Stop
        Assert-ET21ControlPlan $plan $auth
        $report.package_sha256 = Assert-ET21Sidecar (Get-ET21FullPath $ZipPath) (Get-ET21FullPath $SidecarPath)
        $report.sidecar_sha256 = Get-ET21Hash (Get-ET21FullPath $SidecarPath)
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [IO.Compression.ZipFile]::OpenRead((Get-ET21FullPath $ZipPath))
        try {
            $names = @($archive.Entries | ForEach-Object FullName)
            Test-ET21ArchiveEntries $names -AllowProvenanceMarker
            $extract = Join-Path $evidence 'extracted-package'
            [IO.Directory]::CreateDirectory($extract) | Out-Null
            foreach ($entry in $archive.Entries) {
                $destination = [IO.Path]::GetFullPath((Join-Path $extract $entry.FullName))
                if (-not $destination.StartsWith([IO.Path]::GetFullPath($extract).TrimEnd('\') + '\',[StringComparison]::OrdinalIgnoreCase)) { throw 'Unsafe package extraction destination.' }
                $input = $entry.Open(); try { $output=[IO.File]::Open($destination,[IO.FileMode]::CreateNew,[IO.FileAccess]::Write,[IO.FileShare]::None); try{$input.CopyTo($output)}finally{$output.Dispose()} }finally{$input.Dispose()}
            }
        } finally { $archive.Dispose() }
        $exe = Join-Path $extract 'emutrim.exe'
        Assert-ET21ExtractedExecutable $exe $extract
        $packageSourceSha = (Get-Content -LiteralPath (Join-Path $extract 'source-sha.txt') -Raw).Trim()
        if ($packageSourceSha -notmatch '^[0-9a-f]{40}$' -or $packageSourceSha -cne [string]$auth.source_sha) { throw 'Packaged source-sha.txt does not match the authorized exact source SHA.' }
        $report.executable_sha256 = Get-ET21Hash $exe
        if ($report.executable_sha256 -cne $ExeHash.ToLowerInvariant()) { throw 'Extracted package executable hash mismatch.' }
        $report.extraction_path = $extract
        $script:Et21NativeObserverEvidence = Initialize-ET21NativeObserver $evidence
        $report.native_observer = $script:Et21NativeObserverEvidence
        $packageCommandRunner = if($script:Et21TestMode -and $script:Et21CommandRunner){$script:Et21CommandRunner}else{{param($file,$args,$log,$timeout,$environment,$lifecycle) Invoke-ET21Native $file $args $log $timeout $null $environment -Lifecycle:$lifecycle}}
        $version = Invoke-ET21RecordedCommand $script:Et21ScenarioCommands $packageCommandRunner $exe @('--version') (Join-Path $evidence 'package-version.log') 30 @{} $false
        if ($version.ExitCode -ne 0 -or $version.Output -notmatch '^emutrim 0\.7\.0(\s|$)') { throw "Extracted package is not the expected provisional 0.7.0 package: exit=$($version.ExitCode) output=[$($version.Output)]" }
        $report.package_version = '0.7.0 PROVISIONAL_DEVELOPMENT_PACKAGE; not v1.0 release candidate'
        $sourceSha = $auth.source_sha
        if ([string]$sourceSha -cne $report.source_sha -or [string]$plan.source_sha -cne $report.source_sha) { throw 'Authorization and plan must bind this exact package source SHA.' }
        if ([string]$auth.package_sha256 -cne [string]$report.package_sha256 -or [string]$auth.executable_sha256 -cne [string]$report.executable_sha256) { throw 'Owner authorization must bind exact package ZIP and executable SHA256 values.' }
        $script:Et21AuthorizationPath = (Get-ET21FullPath $AuthPath)
        $report.executable_sha256 = Get-ET21Hash $exe
        if ($script:Et21TestMode) {
            $auth.reservation_authority_file = $script:Et21SyntheticAuthorityPath
            $authority = Get-Content -LiteralPath $script:Et21SyntheticAuthorityPath -Raw | ConvertFrom-Json -ErrorAction Stop
            $before = & $script:Et21SnapshotProvider
            $script:Et21AcceptanceInitialSnapshot = $before
            $script:Et21AcceptanceInitialSnapshot = $before
            Assert-ET21CompleteNamespaceSnapshot $before
            Assert-ET21PairAuthority $authority $before '5574.lock'
            if ($script:Et21SyntheticPreflight.ready -ne $true) { throw 'Synthetic host preflight must positively authorize the exact CONTROL test observer.' }
            $managedRoot = [IO.Path]::GetFullPath([string]$auth.managed_root)
            $report.scenario = Invoke-ET21ControlScenario $plan.scenarios[0] $auth $plan $exe $evidence $before $authority $managedRoot
            if ($script:Et21SyntheticPostflight.ready -ne $true -or $report.scenario.stop.reservation_state -cne 'RETIRED') { throw 'Synthetic CONTROL cleanup evidence is incomplete.' }
            $report.emulator_launches = 1
            $report.result='ET21_SYNTHETIC_EXECUTOR_PASS'
            Save-ET21Evidence $evidence $report
            return [pscustomobject]$report
        }
        $authority = Get-Content -LiteralPath ([string]$auth.reservation_authority_file) -Raw | ConvertFrom-Json -ErrorAction Stop
        $known = Get-ET21KnownFolderLocalAppData
        $reservationRoot = Join-Path $known 'EmuTrim\reservations-v1'
        $before = Get-ET21ReservationSnapshot $reservationRoot
        $script:Et21AcceptanceInitialSnapshot = $before
        Assert-ET21CompleteNamespaceSnapshot $before
        Assert-ET21PairAuthority $authority $before '5574.lock'
        $managedResult = Invoke-ET21RecordedCommand $script:Et21ScenarioCommands $packageCommandRunner $exe @('managed','root') (Join-Path $evidence 'managed-root.log') 30 @{EMUTRIM_HOME=[string]$auth.managed_root} $false
        if ($managedResult.ExitCode -ne 0) { throw 'Packaged CLI could not resolve authorized managed root.' }
        $managedRoot = Get-ET21ManagedRootFromOutput $managedResult.Output
        if ([IO.Path]::GetFullPath($managedRoot) -ine [IO.Path]::GetFullPath([string]$auth.managed_root)) { throw 'Packaged managed root differs from authorized managed root.' }
        $report.scenario = Invoke-ET21ControlScenario $plan.scenarios[0] $auth $plan $exe $evidence $before $authority $managedRoot
        $report.emulator_launches = 1
        $report.result = 'PROVISIONAL_PACKAGED_CONTROL_LIFECYCLE_PASS'
    } catch {
        $primaryError=$_.Exception.Message
        $report.errors += $primaryError
        $report.failure_location=$_.InvocationInfo.PositionMessage
        if ($script:Et21ScenarioCommands) { $report.failed_command_trace=@($script:Et21ScenarioCommands) }
        if ($script:Et21ControlPreflight) { $report.preflight_observation=$script:Et21ControlPreflight }
        if ($script:Et21LaunchInvoked) {
            $report.emulator_launches=1
            $report.result=$(if($script:Et21TestMode){'ET21_SYNTHETIC_EXECUTOR_FAIL'}else{'CONTROL_RUNTIME_FAILED'})
            $cleanup=[ordered]@{attempted=$false;command=@('stop','emulator-5574');exit_code=$null;ownership=$null;process_job_observation=$null;error=$null}
            try {
                $runner=if($script:Et21EvidenceCommandRunner){$script:Et21EvidenceCommandRunner}elseif($script:Et21CommandRunner){$script:Et21CommandRunner}else{{param($file,$args,$log,$timeout,$environment,$lifecycle) Invoke-ET21Native $file $args $log $timeout $null $environment -Lifecycle:$lifecycle}}
                if ($script:Et21TestMode -and $script:Et21ControlRuntime) { $cleanup.ownership=[ordered]@{verified=$true;synthetic=$true;runtime=$script:Et21ControlRuntime} }
                elseif ($script:Et21ControlRuntime) { $cleanup.ownership=Get-ET21ExactActiveControlOwnership $exe $auth.managed_root $authority $script:Et21ControlRuntime $runner $evidence }
                if (-not $cleanup.ownership -or $cleanup.ownership.verified -ne $true) { throw 'Failure cleanup authority is unresolved; exact active selected-pair ownership was not proven.' }
                $cleanup.attempted=$true
                $cleanupCommand=& $runner $exe @('stop','emulator-5574') (Join-Path $evidence 'failure-authenticated-stop.log') 180 @{EMUTRIM_HOME=[string]$auth.managed_root} $true
                $cleanup.exit_code=$cleanupCommand.ExitCode
                if ($cleanupCommand.ExitCode -ne 0) { throw "Authenticated failure cleanup returned exit $($cleanupCommand.ExitCode)." }
                if ($script:Et21ControlRuntime -and $script:Et21ControlPreflight) {
                    $postObserver=if($global:Et21TestRuntimeObserver){$global:Et21TestRuntimeObserver}else{{param($phase,$context) Get-ET21ControlRuntimeObservation $phase $context}.GetNewClosure()}
                    $cleanup.process_job_observation=& $postObserver 'poststop' ([pscustomobject]@{runtime=$script:Et21ControlRuntime;stop=$cleanupCommand;authority=$authority;before=$script:Et21AcceptanceInitialSnapshot;managed_root=$auth.managed_root;command_runner=$runner;preflight=$script:Et21ControlPreflight})
                } else { $cleanup.process_job_observation=[ordered]@{state='unresolved';reason='Exact runtime process and Job identity was not established before the primary failure.'} }
            } catch { $cleanup.error=$_.Exception.Message; $cleanup.process_job_observation=[ordered]@{state='unresolved';reason=$cleanup.error} }
            $report.failure_cleanup=$cleanup
        }
    }
    Save-ET21Evidence $evidence $report
    [pscustomobject]$report
}

function Test-ET21AcceptanceControlFlow {
    param($Plan, $Auth, [string] $ZipPath, [string] $SidecarPath, [string] $ExeHash, [string] $EvidenceParentPath)
    $script:Et21TestMode = $true
    $authPath = Join-Path $EvidenceParentPath 'synthetic-authorization.json'
    $planPath = Join-Path $EvidenceParentPath 'synthetic-plan.json'
    [IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($EvidenceParentPath)) | Out-Null
    Write-ET21CreateOnly $authPath ($Auth | ConvertTo-Json -Depth 12)
    Write-ET21CreateOnly $planPath ($Plan | ConvertTo-Json -Depth 12)
    try { Invoke-ET21Acceptance $ZipPath $SidecarPath $ExeHash $EvidenceParentPath $planPath $authPath }
    finally { $script:Et21TestMode = $false }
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
