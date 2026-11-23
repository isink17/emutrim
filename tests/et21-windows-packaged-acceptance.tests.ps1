$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\tools\et21-windows-packaged-acceptance.ps1')
$script:Et21TestMode = $true
Add-Type -AssemblyName System.IO.Compression.FileSystem


function New-ET21SyntheticCommandRunner([string] $Fault, [string] $PackageVersion = '1.0.0') {
    return {
        param($file,$arguments,$log,$timeout,$environment,$lifecycle)
        $output=''; $exit=0
        if ($arguments[0] -ceq '--version') { $output="emutrim $PackageVersion" }
        elseif ($arguments[0] -ceq '-version') { $output='Android Emulator 37.2.12.0 build 16428233' }
        elseif ($arguments[0] -ceq '-accel-check') { $output="accel:`r`n0`r`nWHPX(10.0.26200) is installed and usable.`r`naccel`r`n" }
        elseif ($arguments[0] -ceq 'version') { $output='Android Debug Bridge version 1.0.41' }
        elseif ($arguments[0] -ceq 'devices') {
            if($arguments -contains '--json'){$output=$global:Et21SyntheticInventoryJson}
            else {
                if($Fault -eq 'adb-exception' -or $Fault -eq 'adb-timeout'){throw "synthetic ADB $Fault"}
                if($Fault -eq 'adb-malformed'){$output='unexpected inventory'}
                elseif($Fault -eq 'adb-row'){$output="List of devices attached`r`nemulator-5574 device product:sdk_gphone"}
                else{$output='List of devices attached'}
                if($Fault -eq 'adb-failure'){$exit=9}
            }
        }
        elseif ($arguments[0] -ceq 'doctor') {
            if($Fault -eq 'doctor-10061'){$exit=10061;$output='connect failed (10061)'}
            elseif($Fault -eq 'doctor-malformed'){$output='{not-json'}
            else {
                $checks=@(@{name='avd_config';status='ok'},@{name='system_image';status='ok';message=('system image: '+$global:Et21SyntheticImageRoot)},@{name='image';status='ok';message='image: API 37 / ABI x86_64 / tag google_apis / pages not tagged 16 KB'},@{name='ram';status='ok';message='RAM: 4096 MB compatible'})
                if($Fault -eq 'doctor-missing-check'){$checks=@($checks|Where-Object name -ne 'ram')}
                if($Fault -eq 'doctor-check-failure'){$checks[1].status='failed'}
                $failures=if($Fault -eq 'doctor-failure-count'){1}else{0}
                $output=@{ok=$true;data=@{failures=$failures;checks=$checks}} | ConvertTo-Json -Compress -Depth 6
            }
        }
        elseif ($arguments[0] -ceq 'start' -and $Fault -ceq 'start-timeout') { throw 'Command timed out; synthetic unresolved child identity preserved.' }
        elseif ($arguments[0] -ceq 'start' -and $Fault -ceq 'start-failure') { $exit=7; $output='synthetic start failure' }
        elseif ($arguments[0] -ceq 'status') { $output=@{ok=($Fault -cne 'status-failure');data=@{serial='emulator-5574';identity='emulator';boot_completed=$true}} | ConvertTo-Json -Compress; if($Fault -ceq 'status-failure'){$exit=9} }
        elseif ($arguments[0] -ceq 'stop' -and $Fault -ceq 'stop-failure') { $exit=8; $output='synthetic stop failure' }
        else { $output='ok' }
        [pscustomobject]@{ExitCode=$exit;Output=$output;Error='';Pid=900;CreationTicks=1000;DurationMs=1}
    }.GetNewClosure()
}

$script:failures = [Collections.Generic.List[string]]::new()
function Assert-ET21Test([string] $Name, [scriptblock] $Body) {
    try { & $Body; Write-Output "PASS $Name" } catch { $script:failures.Add("$Name : $($_.Exception.Message)"); Write-Output "FAIL $Name : $($_.Exception.Message)" }
}
function Assert-ET21Throws([scriptblock] $Body, [string] $Expected) {
    try { & $Body } catch { if ($_.Exception.Message -match $Expected) { return }; throw }
    throw "Expected failure containing: $Expected"
}

$validStatus = '{"ok":true,"data":{"serial":"emulator-5574","identity":"emulator","boot_completed":true}}' | ConvertFrom-Json
Assert-ET21Test 'status accepts canonical boot_completed Boolean true' { Assert-ET21ControlStatus $validStatus 'emulator-5574' }
Assert-ET21Test 'status rejects boot_completed false' { $x=$validStatus | Select-Object *;$x.data=$validStatus.data | Select-Object *;$x.data.boot_completed=$false;Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'exact booted' }
Assert-ET21Test 'status rejects missing boot_completed' { $x='{"ok":true,"data":{"serial":"emulator-5574","identity":"emulator"}}' | ConvertFrom-Json;Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'data is incomplete' }
Assert-ET21Test 'status rejects null boot_completed' { $x='{"ok":true,"data":{"serial":"emulator-5574","identity":"emulator","boot_completed":null}}' | ConvertFrom-Json;Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'exact booted' }
Assert-ET21Test 'status rejects string boot_completed' { $x='{"ok":true,"data":{"serial":"emulator-5574","identity":"emulator","boot_completed":"true"}}' | ConvertFrom-Json;Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'exact booted' }
Assert-ET21Test 'status rejects wrong serial' { $x=$validStatus | Select-Object *;$x.data=$validStatus.data | Select-Object *;$x.data.serial='emulator-5576';Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'exact booted' }
Assert-ET21Test 'status rejects wrong identity' { $x=$validStatus | Select-Object *;$x.data=$validStatus.data | Select-Object *;$x.data.identity='device';Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'exact booted' }
Assert-ET21Test 'status rejects invalid response envelope' { $x='{"data":{"serial":"emulator-5574","identity":"emulator","boot_completed":true}}' | ConvertFrom-Json;Assert-ET21Throws { Assert-ET21ControlStatus $x 'emulator-5574' } 'envelope is invalid' }
Assert-ET21Test 'fully qualified path syntax accepts drive, UNC and extended-length forms' {
    foreach($path in @('C:\tools\emutrim.exe','\\server\share\emutrim.exe','\\?\C:\tools\emutrim.exe','\\?\UNC\server\share\emutrim.exe')) { if(-not (Test-ET21FullyQualifiedWindowsPath $path)){throw "Qualified Windows path rejected: $path"} }
}
Assert-ET21Test 'fully qualified path syntax rejects ordinary, drive-relative and root-relative forms' {
    foreach($path in @($null,'','emutrim.exe','folder\emutrim.exe','C:emutrim.exe','\emutrim.exe','\\server')) { if(Test-ET21FullyQualifiedWindowsPath $path){throw "Non-qualified Windows path accepted: [$path]"} }
}
Assert-ET21Test 'poststop executable requires existing packaged emutrim.exe' {
    $root=Join-Path ([IO.Path]::GetTempPath()) ('et21-poststop-executable-'+[guid]::NewGuid().ToString('N'));[IO.Directory]::CreateDirectory($root)|Out-Null
    try {
        $exe=Join-Path $root 'emutrim.exe';[IO.File]::WriteAllText($exe,'synthetic packaged executable')
        if((Assert-ET21PostStopExecutable $exe) -cne $exe){throw 'Poststop executable path was changed.'}
        Assert-ET21Throws { Assert-ET21PostStopExecutable $null } 'exact packaged'
        Assert-ET21Throws { Assert-ET21PostStopExecutable '' } 'exact packaged'
        Assert-ET21Throws { Assert-ET21PostStopExecutable 'emutrim.exe' } 'exact packaged'
        Assert-ET21Throws { Assert-ET21PostStopExecutable 'C:emutrim.exe' } 'exact packaged'
        Assert-ET21Throws { Assert-ET21PostStopExecutable '\emutrim.exe' } 'exact packaged'
        Assert-ET21Throws { Assert-ET21PostStopExecutable (Join-Path $root 'missing.exe') } 'exact packaged'
        $wrong=Join-Path $root 'emulator.exe';[IO.File]::WriteAllText($wrong,'synthetic emulator executable')
        Assert-ET21Throws { Assert-ET21PostStopExecutable $wrong } 'exact packaged'
    } finally { Remove-Item -LiteralPath $root -Recurse -Force }
}
Assert-ET21Test 'synthetic start timeout preserves classification without issuing a serial stop' {
    $root=Join-Path ([IO.Path]::GetTempPath()) ('et21-timeout-cleanup-'+[guid]::NewGuid().ToString('N'));[IO.Directory]::CreateDirectory($root)|Out-Null
    $savedObserver=(Get-Item Function:\Get-ET21NativeProcessObservation).ScriptBlock;$savedHandler=$script:Et21TimeoutHandler;$calls=[Collections.Generic.List[object]]::new()
    Set-Item Function:\Get-ET21NativeProcessObservation -Value { param($processId,$generation,$ticks) $calls.Add([pscustomobject]@{pid=$processId;generation=$generation;ticks=$ticks});[pscustomobject]@{ok=$true;pid=$processId;creation_ticks=$ticks;state='running';job_member=$false} }.GetNewClosure()
    $runner={param($file,$arguments,$log,$timeout,$environment,$lifecycle)$calls.Add([pscustomobject]@{file=$file;arguments=@($arguments)});[pscustomobject]@{ExitCode=0;Output='';Error=''}}.GetNewClosure()
    try {
        $timeout=[pscustomobject]@{primary_error='command timed out';pid=410;creation_ticks=9100;lifecycle=$true;arguments=@('start','ControlAvd')}
        $result=Invoke-ET21AuthenticatedTimeoutCleanup $timeout 'C:\synthetic\emutrim.exe' $root $root $runner $null
        $proof=Get-Content -Raw -LiteralPath (Join-Path $root 'timed-out-start-cleanup.json') | ConvertFrom-Json
        if($result -cne 'unresolved' -or $proof.result -cne 'unresolved' -or $proof.primary_error -cne 'command timed out' -or $proof.timed_out_pid -ne 410 -or [uint64]$proof.timed_out_creation_ticks -ne 9100 -or $null -ne $proof.authenticated_stop -or $calls.Count -ne 1 -or $calls[0].pid -ne 410 -or $calls[0].ticks -ne 9100){throw "Synthetic timeout classification or no-stop behavior changed: result=$result proof=$($proof|ConvertTo-Json -Compress -Depth 4) calls=$($calls.Count)"}
    } finally { Set-Item Function:\Get-ET21NativeProcessObservation -Value $savedObserver;$script:Et21TimeoutHandler=$savedHandler;Remove-Item -LiteralPath $root -Recurse -Force }
}

Assert-ET21Test 'native pair-lock constants match Rust reservation contract' {
    $rust = Get-Content -Raw -LiteralPath (Join-Path $script:Et21RepoRoot 'src\reservation\acquisition_windows.rs')
    $et21 = Get-Content -Raw -LiteralPath (Join-Path $script:Et21RepoRoot 'tools\et21-windows-native-observer.c')
    $et22 = Get-Content -Raw -LiteralPath (Join-Path $script:Et21RepoRoot 'tools\et22-windows-runtime-acceptance.ps1')
    $rustMatch = [regex]::Match($rust, 'RESERVATION_LOCK_OFFSET:\s*u32\s*=\s*(\d+)\s*\*\s*(\d+)')
    if (-not $rustMatch.Success) { throw 'Could not read the Rust reservation lock expression.' }
    $expectedOffset = [uint32]$rustMatch.Groups[1].Value * [uint32]$rustMatch.Groups[2].Value
    foreach ($source in @($et21,$et22)) {
        $offsetMatch = [regex]::Match($source, 'RESERVATION_LOCK_OFFSET\s*=\s*(\d+)\s*\*\s*(\d+)')
        $lengthMatch = [regex]::Match($source, 'RESERVATION_LOCK_LENGTH\s*=\s*(\d+)')
        if (-not $offsetMatch.Success -or ([uint32]$offsetMatch.Groups[1].Value * [uint32]$offsetMatch.Groups[2].Value) -ne $expectedOffset -or -not $lengthMatch.Success -or [uint32]$lengthMatch.Groups[1].Value -ne 1) { throw 'Native pair-lock constants do not match the evaluated Rust contract.' }
        if ($source -notmatch 'LockFileEx[\s\S]{0,300}RESERVATION_LOCK_LENGTH' -or $source -notmatch 'UnlockFileEx[\s\S]{0,300}RESERVATION_LOCK_LENGTH') { throw 'Both native lock paths must use the named length constant.' }
    }
}

$validEntries = @('emutrim.exe','LICENSE','README.md','THIRD_PARTY_NOTICES.md')
Assert-ET21Test 'managed root parses labeled one-line output' {
    $root = Get-ET21ManagedRootFromOutput 'root C:\Users\Example User\.emutrim-testlab managed C:\Users\Example User\.emutrim-testlab\managed sdk C:\Users\Example User\.emutrim-testlab\managed\sdk'
    if ($root -cne 'C:\Users\Example User\.emutrim-testlab') { throw "Unexpected managed root: $root" }
}
Assert-ET21Test 'managed root parses packaged multiline output' {
    $root = Get-ET21ManagedRootFromOutput "managed root: C:\Users\Example User\.emutrim-testlab`r`nmanaged C:\Users\Example User\.emutrim-testlab\managed"
    if ($root -cne 'C:\Users\Example User\.emutrim-testlab') { throw "Unexpected packaged managed root: $root" }
}
Assert-ET21Test 'managed root rejects missing, duplicate, and empty identities' {
    foreach ($output in @('', "managed root: C:\one`nmanaged root: C:\two", 'managed root:')) {
        Assert-ET21Throws { Get-ET21ManagedRootFromOutput $output } 'Managed root output'
    }
}
Assert-ET21Test 'package integrity exact four entries' { Test-ET21ArchiveEntries $validEntries }
Assert-ET21Test 'archive traversal refused' { Assert-ET21Throws { Test-ET21ArchiveEntries @('emutrim.exe','../escape','LICENSE','THIRD_PARTY_NOTICES.md') } 'Unsafe package entry' }
    Assert-ET21Test 'archive duplicate refused' { Assert-ET21Throws { Test-ET21ArchiveEntries @('emutrim.exe','emutrim.exe','LICENSE','THIRD_PARTY_NOTICES.md') } 'Duplicate' }
    Assert-ET21Test 'archive case alias refused' { Assert-ET21Throws { Test-ET21ArchiveEntries @('emutrim.exe','LICENSE','README.md','third_party_notices.md') } 'exactly' }

$temp = Join-Path ([IO.Path]::GetTempPath()) "et21-synthetic-$([guid]::NewGuid().ToString('N'))"

Assert-ET21Test 'native observer rejects OpenProcess access denied' {
    $savedInvokerItem=Get-Item Function:\Invoke-ET21Native -ErrorAction SilentlyContinue
    $savedInvokerExists=$null -ne $savedInvokerItem
    $savedInvoker=if($savedInvokerExists){$savedInvokerItem.ScriptBlock}else{$null}
    $savedNativeObserverPathItem=Get-Variable Et21NativeObserverPath -Scope Script -ErrorAction SilentlyContinue
    $savedObserverEvidenceRootItem=Get-Variable Et21ObserverEvidenceRoot -Scope Script -ErrorAction SilentlyContinue
    $savedObserverSequenceItem=Get-Variable Et21ObserverSequence -Scope Script -ErrorAction SilentlyContinue
    $savedNativeObserverPathExists=$null -ne $savedNativeObserverPathItem
    $savedObserverEvidenceRootExists=$null -ne $savedObserverEvidenceRootItem
    $savedObserverSequenceExists=$null -ne $savedObserverSequenceItem
    $savedNativeObserverPath=if($savedNativeObserverPathExists){$savedNativeObserverPathItem.Value}else{$null}
    $savedObserverEvidenceRoot=if($savedObserverEvidenceRootExists){$savedObserverEvidenceRootItem.Value}else{$null}
    $savedObserverSequence=if($savedObserverSequenceExists){$savedObserverSequenceItem.Value}else{$null}
    $fixture=Join-Path $temp 'native-observer-fixture';[IO.Directory]::CreateDirectory($fixture)|Out-Null
    $marker=Join-Path $fixture 'synthetic-observer.exe';[IO.File]::WriteAllText($marker,'synthetic marker')
    $calls=[Collections.Generic.List[object]]::new()
    try {
        Set-Item Function:\Invoke-ET21Native -Value { param($file,$arguments,$log,$timeout) $calls.Add([pscustomobject]@{file=$file;arguments=$arguments;log=$log;timeout=$timeout});[pscustomobject]@{ExitCode=0;Output='{"ok":false,"stage":"OpenProcess","operation":"OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|SYNCHRONIZE)","pid":24912,"expected_creation_ticks":"134358520129062354","generation":null,"win32_error":5}';Error=''} }.GetNewClosure()
        $script:Et21NativeObserverPath=$marker;$script:Et21ObserverEvidenceRoot=$fixture;$script:Et21ObserverSequence=0
        Assert-ET21Throws { Invoke-ET21NativeObserver @('process','24912','134358520129062354') } 'OpenProcess.*Win32 5'
        if($calls.Count -ne 1 -or $calls[0].file -cne $marker){throw 'Injected native observer mock was not invoked.'}
    } finally {
        if($savedInvokerExists){Set-Item Function:\Invoke-ET21Native -Value $savedInvoker}else{Remove-Item Function:\Invoke-ET21Native -ErrorAction SilentlyContinue}
        if($savedNativeObserverPathExists){$script:Et21NativeObserverPath=$savedNativeObserverPath}else{Remove-Variable Et21NativeObserverPath -Scope Script -ErrorAction SilentlyContinue}
        if($savedObserverEvidenceRootExists){$script:Et21ObserverEvidenceRoot=$savedObserverEvidenceRoot}else{Remove-Variable Et21ObserverEvidenceRoot -Scope Script -ErrorAction SilentlyContinue}
        if($savedObserverSequenceExists){$script:Et21ObserverSequence=$savedObserverSequence}else{Remove-Variable Et21ObserverSequence -Scope Script -ErrorAction SilentlyContinue}
    }
}

Assert-ET21Test 'native observer fixture cleanup restores values after failure' {
    $pathExists=$null -ne (Get-Variable Et21NativeObserverPath -Scope Script -ErrorAction SilentlyContinue)
    $rootExists=$null -ne (Get-Variable Et21ObserverEvidenceRoot -Scope Script -ErrorAction SilentlyContinue)
    $sequenceExists=$null -ne (Get-Variable Et21ObserverSequence -Scope Script -ErrorAction SilentlyContinue)
    $path=if($pathExists){(Get-Variable Et21NativeObserverPath -Scope Script).Value}else{$null}
    $root=if($rootExists){(Get-Variable Et21ObserverEvidenceRoot -Scope Script).Value}else{$null}
    $sequence=if($sequenceExists){(Get-Variable Et21ObserverSequence -Scope Script).Value}else{$null}
    $function=(Get-Item Function:\Invoke-ET21Native).ScriptBlock
    try {
        try { Set-Item Function:\Invoke-ET21Native -Value { 'leaked mock' }; & { $script:Et21NativeObserverPath='leak-path';$script:Et21ObserverEvidenceRoot='leak-root';$script:Et21ObserverSequence=0;throw 'synthetic fixture failure' } } catch { }
    } finally {
        if($pathExists){$script:Et21NativeObserverPath=$path}else{Remove-Variable Et21NativeObserverPath -Scope Script -ErrorAction SilentlyContinue}
        if($rootExists){$script:Et21ObserverEvidenceRoot=$root}else{Remove-Variable Et21ObserverEvidenceRoot -Scope Script -ErrorAction SilentlyContinue}
        if($sequenceExists){$script:Et21ObserverSequence=$sequence}else{Remove-Variable Et21ObserverSequence -Scope Script -ErrorAction SilentlyContinue}
        Set-Item Function:\Invoke-ET21Native -Value $function
    }
    $afterFunction=(Get-Item Function:\Invoke-ET21Native).ScriptBlock
    if(($afterFunction.ToString()) -cne $function.ToString()){throw 'Mocked native observer function leaked after failure.'}
    foreach($item in @(@('Et21NativeObserverPath',$pathExists,$path),@('Et21ObserverEvidenceRoot',$rootExists,$root),@('Et21ObserverSequence',$sequenceExists,$sequence))){$v=Get-Variable $item[0] -Scope Script -ErrorAction SilentlyContinue;if(($null -ne $v) -ne $item[1] -or ($item[1] -and $v.Value -cne $item[2])){throw "Fixture variable leaked: $($item[0])"}}
}

Assert-ET21Test 'native observer diagnostics retain requested PID, expected creation, access rights, stage, and error fields' {
    $source=[IO.File]::ReadAllText((Join-Path $script:Et21RepoRoot 'tools\et21-windows-native-observer.c'))
    $normalized=$source -replace '\s+',' '
    foreach($literal in @('OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|SYNCHRONIZE)','\"pid\":%lu','\"expected_creation_ticks\":\"%llu\"','\"operation\":\"OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION|SYNCHRONIZE)\"','\"generation\":null','\"win32_error\":%lu','\"stage\":\"OpenProcess\"')) { if(-not $normalized.Contains($literal)){throw "Native diagnostic field missing: $literal"} }
}

Assert-ET21Test 'preflight source orders managed ADB inventory before doctor and binds both to managed identity' {
    $source=[IO.File]::ReadAllText((Join-Path $script:Et21RepoRoot 'tools\et21-windows-packaged-acceptance.ps1'))
    $start=$source.IndexOf('function Get-ET21PreflightObservation')
    $end=$source.IndexOf('function Invoke-ET21Preflight', $start)
    if($start -lt 0 -or $end -le $start){throw 'Preflight function source was not found.'}
    $body=$source.Substring($start,$end-$start)
    $adbPath=$body.IndexOf('$adb = Join-Path $sdk ''platform-tools\adb.exe''')
    $adbInventory=$body.IndexOf("@('devices','-l')")
    $doctor=$body.IndexOf('Get-ET21ManagedAvdAcceptanceEvidence')
    if($adbPath -lt 0 -or $adbInventory -lt $adbPath -or $doctor -le $adbInventory){throw 'Preflight does not prove managed ADB inventory before doctor evaluation.'}
    if($body.IndexOf('$adbInventoryResult = Invoke-ET21Native $adb') -lt 0){throw 'Managed ADB inventory is not invoked through the managed executable path.'}
}
    $sdkRoot=Join-Path $temp 'sdk';$imageRoot=Join-Path $sdkRoot 'system-images\android-37\google_apis\x86_64';[IO.Directory]::CreateDirectory($imageRoot)|Out-Null;[IO.File]::WriteAllText((Join-Path $imageRoot 'source.properties'),"Pkg.Revision=1`nAndroidVersion.ApiLevel=37`nSystemImage.Abi=x86_64`nSystemImage.TagId=google_apis`n")
    Assert-ET21Test 'image SDK-relative and prefixed slash forms resolve' {foreach($v in @('system-images\android-37\google_apis\x86_64','system-images/android-37/google_apis/x86_64','android-37/google_apis/x86_64')){if((Resolve-ET21ManagedSystemImage $sdkRoot $v).path -ine $imageRoot){throw 'resolution failed'}}}
    Assert-ET21Test 'missing, traversal and outside system image paths block' {Assert-ET21Throws {Resolve-ET21ManagedSystemImage $sdkRoot 'missing\x86_64'} 'missing';Assert-ET21Throws {Resolve-ET21ManagedSystemImage $sdkRoot '..\outside'} 'traversal';Assert-ET21Throws {Resolve-ET21ManagedSystemImage $sdkRoot (Join-Path $temp 'outside')} 'outside'}
    Assert-ET21Test 'system image junction escape blocks' { $link=Join-Path $sdkRoot 'system-images\escape';New-Item -ItemType Junction -Path $link -Target $temp -ErrorAction Stop|Out-Null;Assert-ET21Throws {Resolve-ET21ManagedSystemImage $sdkRoot 'system-images\escape'} 'reparse' }
    $avdDir=Join-Path $temp 'A.avd';[IO.Directory]::CreateDirectory($avdDir)|Out-Null;$config=Join-Path $avdDir 'config.ini';$valid="image.sysdir.1=system-images/android-37/google_apis/x86_64/`ntarget=android-37`nabi.type=x86_64`ntag.id=google_apis`nhw.ramSize=4096`n";[IO.File]::WriteAllText($config,$valid);$avd=[pscustomobject]@{config_path=$config;name='A';state='stopped'};$cfg=Get-ET21ManagedAvdConfiguration $avd $sdkRoot
    Assert-ET21Test 'CONTROL accepts trailing-separator SDK image and doctor-compatible 4096 MB without numeric guest page size' {$d=[pscustomobject]@{ok=$true;data=[pscustomobject]@{failures=0;checks=@([pscustomobject]@{name='avd_config';status='ok'},[pscustomobject]@{name='system_image';status='ok';message="system image: $imageRoot"},[pscustomobject]@{name='image';status='ok';message='image: API 37 / ABI x86_64 / tag google_apis / pages not tagged 16 KB'},[pscustomobject]@{name='ram';status='ok';message='RAM: 4096 MB compatible'})}};$x=Get-ET21ManagedAvdDoctorEvidence 0 $d $cfg;if(-not $x.ready -or $x.page_size_required_for_control -or $null -ne $x.guest_page_size_bytes -or $x.page_size_tagging -cne 'not_tagged_16_kb' -or $x.ram_mb -ne 4096){throw "CONTROL evidence gate incorrect: $($x.blockers -join '; ')"}}
    Assert-ET21Test 'malformed config invalid RAM doctor failure and image mismatch block' {[IO.File]::WriteAllText($config,"badline`n$valid");Assert-ET21Throws {Get-ET21ManagedAvdConfiguration $avd $sdkRoot} 'malformed';[IO.File]::WriteAllText($config,$valid.Replace('4096','bad'));Assert-ET21Throws {Get-ET21ManagedAvdConfiguration $avd $sdkRoot} 'RAM';[IO.File]::WriteAllText($config,$valid);$cfg=Get-ET21ManagedAvdConfiguration $avd $sdkRoot;$checks=@([pscustomobject]@{name='avd_config';status='ok'},[pscustomobject]@{name='system_image';status='ok';message="system image: $imageRoot"},[pscustomobject]@{name='image';status='ok';message='image: API 37 / ABI x86_64 / tag google_apis / pages not tagged 16 KB'},[pscustomobject]@{name='ram';status='ok';message='RAM: 4096 MB compatible'});$d=[pscustomobject]@{ok=$true;data=[pscustomobject]@{failures=0;checks=$checks}};if((Get-ET21ManagedAvdDoctorEvidence 0 $d $cfg -Require16Kb).ready){throw 'required tag accepted without proof'};$cfg.ram_mb=8192;if((Get-ET21ManagedAvdDoctorEvidence 0 $d $cfg).ready){throw 'non-4096 RAM accepted'};$cfg.ram_mb=4096;$checks[2].message='image: API 37 / ABI x86_64 / tag google_apis / pages unknown';if((Get-ET21ManagedAvdDoctorEvidence 0 $d $cfg).ready){throw 'unrecognized page-tag evidence accepted'};$checks[2].message='image: API 37 / ABI x86_64 / tag google_apis / pages not tagged 16 KB';$checks[1].message='system image: C:\outside';if((Get-ET21ManagedAvdDoctorEvidence 0 $d $cfg).ready){throw 'image mismatch accepted'};$d.data.failures=1;if((Get-ET21ManagedAvdDoctorEvidence 1 $d $cfg).ready){throw 'doctor failure accepted'};$d=[pscustomobject]@{ok=$true;data=[pscustomobject]@{checks=$checks}};if((Get-ET21ManagedAvdDoctorEvidence 0 $d $cfg).ready){throw 'missing failure count accepted'}}
    Assert-ET21Test 'WHPX accepts preserved multiline positive output and rejects malformed output' {foreach($v in @("accel:`r`n0`r`nWHPX(10.0.26200) is installed and usable.`r`naccel`r`n",'accel: 0, WHPX(10.0) is installed and usable.')){if(-not (Test-ET21ApprovedWHPXOutput $v)){throw 'documented positive rejected'}};foreach($v in @('WHPX unavailable','accel: 0','accel:`n1`nWHPX(10.0) is installed and usable.','accel:`n0`nWHPX status unknown','')){if(Test-ET21ApprovedWHPXOutput $v){throw 'negative accepted'}}}
    Assert-ET21Test 'baseline helper rejects executable hash, build, version and WHPX substitutions' {
        $exe=Join-Path $temp 'probe-emulator.exe';[IO.File]::WriteAllText($exe,'synthetic approved binary');$identity=[pscustomobject]@{emulator_version='37.2.12.0';build='16428233';executable_sha256=(Get-ET21Hash $exe);executable_path=$exe;managed_sdk_path=$temp}
        $oldTestMode=$script:Et21TestMode;$script:Et21TestMode=$true
        try {
            $runner={param($file,$commandArgs,$log,$timeout,$environment,$lifecycle)$out=if($commandArgs[0] -ceq '-version'){'Android Emulator version 37.2.12.0 (build_id 16428233)'}else{"accel:`r`n0`r`nWHPX(10.0.26200) is installed and usable.`r`naccel`r`n"};if($global:Et21BaselineFault -eq 'version'){$out='Android Emulator version 37.2.11.0 (build_id 16416033)'};if($global:Et21BaselineFault -eq 'accel'){$out='accel: 1, WHPX is not usable'};if($global:Et21BaselineFault -eq 'malformed'){$out='WHPX maybe available'};[pscustomobject]@{ExitCode=$(if($global:Et21BaselineFault -eq 'exit') {9}else{0});Output=$out;Error=''}}.GetNewClosure()
            $global:Et21BaselineFault='';$good=Get-ET21ApprovedBaselineObservation $identity $runner $temp -AllowSynthetic;if(-not $good.ready){throw "approved identity rejected: $($good.blockers -join '; ') version=$($good.version_command | ConvertTo-Json -Compress) accel=$($good.accel_command | ConvertTo-Json -Compress)"}
            foreach($fault in @('version','accel','malformed','exit')){$global:Et21BaselineFault=$fault;if((Get-ET21ApprovedBaselineObservation $identity $runner $temp -AllowSynthetic).ready){throw "$fault failure accepted"}}
            $identity.executable_sha256='0'*64;if((Get-ET21ApprovedBaselineObservation $identity $runner $temp -AllowSynthetic).ready){throw 'wrong executable hash accepted'}
            $identity.executable_sha256=Get-ET21Hash $exe;$identity.build='1';if((Get-ET21ApprovedBaselineObservation $identity $runner $temp -AllowSynthetic).ready){throw 'wrong build accepted'}
        } finally {$script:Et21TestMode=$oldTestMode;$global:Et21BaselineFault=$null}
    }
    Assert-ET21Test 'missing and substituted baseline identities block' {Assert-ET21Throws {Assert-ET21Baseline $null} 'exact owner-approved';$b=[pscustomobject]@{emulator_version='37.2.12.0';build='1';executable_sha256='0'*64;executable_path='C:\bad\emulator.exe';managed_sdk_path='C:\bad'};Assert-ET21Throws {Assert-ET21Baseline $b} 'exact owner-approved'}
[IO.Directory]::CreateDirectory($temp) | Out-Null
try {
    Assert-ET21Test 'development checkout binary path refused' {
        Assert-ET21Throws { Assert-ET21ExtractedExecutable (Join-Path $script:Et21RepoRoot 'tools\emutrim.exe') (Join-Path $script:Et21RepoRoot 'tools') } 'development-checkout'
    }
    Assert-ET21Test 'wrong extracted binary path refused' { Assert-ET21Throws { Assert-ET21ExtractedExecutable (Join-Path $temp 'emutrim.exe') (Join-Path $temp 'other') } 'exact extracted' }
    $zip = Join-Path $temp 'fixture.zip'; $sidecar = "$zip.sha256"
    [IO.File]::WriteAllText($zip,'synthetic package')
    [IO.File]::WriteAllText($sidecar,('0' * 64) + '  fixture.zip')
    Assert-ET21Test 'sidecar mismatch refused' { Assert-ET21Throws { Assert-ET21Sidecar $zip $sidecar | Out-Null } 'does not match' }
    Assert-ET21Test 'mode exclusivity enforced' { Assert-ET21Throws { Assert-ET21Mode $true $true $false } 'exactly one mode' }
    Assert-ET21Test 'candidate package validation uses runner temporary evidence root' {
        $workflow = Get-Content -LiteralPath (Join-Path $script:Et21RepoRoot '.github\workflows\release-candidate.yml') -Raw
        if ($workflow -notmatch '\$env:RUNNER_TEMP.*et21-package-validation' -or $workflow -notmatch '\$\{\{ runner\.temp \}\}/et21-package-validation') {
            throw 'Candidate package validation is not rooted in runner temporary storage.'
        }
        if ($workflow.Contains("EvidenceParent (Join-Path `$PWD 'candidate-evidence')")) {
            throw 'Candidate package evidence still targets the development checkout.'
        }
        if ($workflow -notmatch 'name: windows-release-candidate' -or $workflow -notmatch 'name: windows-candidate-diagnostics') {
            throw 'Windows candidate package and diagnostics artifacts are not separated.'
        }
        $diagnosticsMarker = 'name: windows-candidate-diagnostics'
        $diagnosticsStart = $workflow.IndexOf($diagnosticsMarker, [StringComparison]::Ordinal)
        if ($diagnosticsStart -lt 0 -or $diagnosticsStart -ne $workflow.LastIndexOf($diagnosticsMarker, [StringComparison]::Ordinal)) {
            throw 'Expected exactly one Windows diagnostics artifact boundary.'
        }
        $candidateBlock = $workflow.Substring(0, $diagnosticsStart)
        if ($candidateBlock.Contains('${{ runner.temp }}/et21-package-validation')) {
            throw 'Windows candidate package artifact still includes temporary diagnostics.'
        }
        $candidateUpload = [regex]::Match($candidateBlock, '(?ms)- uses: actions/upload-artifact@v4\s*(?<body>.*?)(?=\r?\n\s*- uses: actions/upload-artifact@v4)').Groups['body'].Value
        if ($candidateUpload -match 'if:\s*\$\{\{\s*always\(\)\s*\}\}') {
            throw 'Failed Windows staging can still upload a candidate artifact.'
        }
        if ($candidateUpload -notmatch 'name: windows-release-candidate[\s\S]*?if-no-files-found: error') {
            throw 'Windows candidate upload does not fail closed on missing files.'
        }
    }

    $baseline = [pscustomobject]@{ emulator_version='37.2.12.0'; build='16428233'; executable_sha256='653dfa9797ea524723c3eef98fd532776de9a056a1de2ef389dce782ab92037d'; executable_path='C:\Users\Ivan\.emutrim-testlab\managed\sdk\emulator\emulator.exe'; managed_sdk_path='C:\Users\Ivan\.emutrim-testlab\managed\sdk' }
    $auth = [pscustomobject]@{ approved=$true; authorization_id='synthetic-owner-authorization'; owner_authorization_id='owner-approved-2026-10-08-emulator-37.2.12-control'; legacy_synthetic=$true; owner_authorization_scope='provisional-only'; owner_approved_scenarios=@('ET4_CONTROL_START_STOP'); owner_launch_budget=1; baseline_identity=$baseline; scenarios=@('ET4_CONTROL_START_STOP'); launch_count=1; managed_root=(Join-Path $temp 'managed') }
    $plan = [pscustomobject]@{ baseline_identity=$baseline; max_launch_count=1; scenarios=@([pscustomobject]@{id='ET4_CONTROL_START_STOP';launches=1;dependencies=@()}) }
    $auth | Add-Member -NotePropertyName source_sha -NotePropertyValue ((git -C $script:Et21RepoRoot rev-parse HEAD).Trim())
    $plan | Add-Member -NotePropertyName source_sha -NotePropertyValue ((git -C $script:Et21RepoRoot rev-parse HEAD).Trim())
    Assert-ET21Test 'exact CONTROL authorization and plan accepted' { Assert-ET21ControlPlan $plan $auth }
    $currentAuth = $auth | ConvertTo-Json -Depth 12 | ConvertFrom-Json
    $currentAuth.owner_authorization_id = 'current-owner-confirmation-2026-10-16'
    $currentAuth | Add-Member -NotePropertyName approval_document_digest -NotePropertyValue ('a' * 64) -Force
    $currentAuth | Add-Member -NotePropertyName proposal_digest -NotePropertyValue ('b' * 64) -Force
    $currentAuth | Add-Member -NotePropertyName approval_contract_version -NotePropertyValue 1 -Force
    $currentAuth | Add-Member -NotePropertyName owner_confirmation -NotePropertyValue 'explicit-owner-confirmation' -Force
    $currentAuth | Add-Member -NotePropertyName runtime_binding -NotePropertyValue ([pscustomobject]@{source_sha=$auth.source_sha;package_sha256=('c'*64);executable_sha256=('d'*64);sid='S-1-5-21-synthetic';local_app_data='C:\synthetic\AppData\Local';managed_root=$auth.managed_root;managed_sdk_path=$baseline.managed_sdk_path;emulator_path=$baseline.executable_path;emulator_sha256=$baseline.executable_sha256;avd_name='ControlAvd';avd_path='C:\synthetic\ControlAvd.avd';manifest_sha256=('e'*64);console_port=5576;adb_port=5577;record_sha256=('f'*64);file_identity='{"volume":1}';initial_state='SAFE_ABORT';scenario='ET4_CONTROL_START_STOP';launch_budget=1;max_simultaneous_emulators=1;cleanup_policy='authenticated-stop-only'}) -Force
    $proposalPath=Join-Path $temp 'current-owner-proposal.json';[IO.File]::WriteAllText($proposalPath,([ordered]@{schema=1;runtime_binding=$currentAuth.runtime_binding}|ConvertTo-Json -Depth 12))
    $proposalDigest=Get-ET21Hash $proposalPath;$currentAuth | Add-Member -NotePropertyName proposal_digest -NotePropertyValue $proposalDigest -Force;$currentAuth | Add-Member -NotePropertyName proposal_document_path -NotePropertyValue $proposalPath -Force
    $approvalPath=Join-Path $temp 'current-owner-approval.json';[IO.File]::WriteAllText($approvalPath,([ordered]@{schema=1;decision='approve';approval_method='manual-owner-checkpoint';owner_statement='I approve this exact synthetic proposal.';confirmed_at='2026-10-16T00:00:00Z';scope='ET4_CONTROL_START_STOP';proposal_digest=$proposalDigest}|ConvertTo-Json -Depth 12))
    $currentAuth | Add-Member -NotePropertyName approval_document_path -NotePropertyValue $approvalPath -Force;$currentAuth.approval_document_digest=Get-ET21Hash $approvalPath
    $plan | Add-Member -NotePropertyName proposal_digest -NotePropertyValue $proposalDigest -Force
    $plan | Add-Member -NotePropertyName runtime_binding -NotePropertyValue $currentAuth.runtime_binding -Force
    Assert-ET21Test 'current-owner approval bound to the exact proposal is accepted' { Assert-ET21ControlPlan $plan $currentAuth }
    Assert-ET21Test 'current-owner approval rejects altered proposal digest' { $bad=$currentAuth | ConvertTo-Json -Depth 12 | ConvertFrom-Json; $bad.proposal_digest='0'*64; Assert-ET21Throws { Assert-ET21ControlPlan $plan $bad } 'proposal-bound' }
    Assert-ET21Test 'current-owner approval rejects altered runtime binding' { $bad=$plan | ConvertTo-Json -Depth 12 | ConvertFrom-Json; $bad.runtime_binding.console_port=5578; Assert-ET21Throws { Assert-ET21ControlPlan $bad $currentAuth } 'binding differs' }
    Assert-ET21Test 'current-owner approval rejects incomplete confirmation' { $bad=$currentAuth | ConvertTo-Json -Depth 12 | ConvertFrom-Json; $bad.owner_confirmation=''; Assert-ET21Throws { Assert-ET21ControlPlan $plan $bad } 'explicit' }
    Assert-ET21Test 'current-owner approval rejects changed approval bytes' { $original=Get-Content $approvalPath -Raw;try{[IO.File]::WriteAllText($approvalPath,$original.Replace('"approve"','"deny"'));Assert-ET21Throws { Assert-ET21ControlPlan $plan $currentAuth } 'proposal-bound'}finally{[IO.File]::WriteAllText($approvalPath,$original)} }
    Assert-ET21Test 'current-owner approval rejects changed proposal bytes' { $original=Get-Content $proposalPath -Raw;try{[IO.File]::WriteAllText($proposalPath,$original.Replace('ET4_CONTROL_START_STOP','RESET'));Assert-ET21Throws { Assert-ET21ControlPlan $plan $currentAuth } 'proposal-bound'}finally{[IO.File]::WriteAllText($proposalPath,$original)} }
    Assert-ET21Test 'automated approval receipt is rejected' { $original=Get-Content $approvalPath -Raw;try{[IO.File]::WriteAllText($approvalPath,$original.Replace('manual-owner-checkpoint','automated-run'));Assert-ET21Throws { Assert-ET21ControlPlan $plan $currentAuth } 'proposal-bound'}finally{[IO.File]::WriteAllText($approvalPath,$original)} }
    Assert-ET21Test 'historical owner ID does not bypass current-owner validation outside synthetic legacy mode' {
        $old=$script:Et21TestMode
        try {
            $script:Et21TestMode=$false
            Assert-ET21Throws { Assert-ET21CurrentOwnerApproval $auth $plan } 'separate approval'
        } finally { $script:Et21TestMode=$old }
    }
    Assert-ET21Test 'approval-file fields alone do not complete the live owner checkpoint' {
        $old=$script:Et21TestMode
        $readHost=Get-Item Function:\Read-Host -ErrorAction SilentlyContinue
        try {
            $script:Et21TestMode=$false
            Set-Item Function:\Read-Host -Value { param($Prompt) '' }
            Assert-ET21Throws { Confirm-ET21OwnerCheckpoint $currentAuth $plan } 'Owner-operated confirmation'
        } finally { if($readHost){Set-Item Function:\Read-Host -Value $readHost.ScriptBlock}else{Remove-Item Function:\Read-Host -ErrorAction SilentlyContinue}; $script:Et21TestMode=$old }
    }
    Assert-ET21Test 'legacy approval cannot authorize a non-synthetic current path' { $bad=$auth | ConvertTo-Json -Depth 12 | ConvertFrom-Json;$bad.legacy_synthetic=$false;Assert-ET21Throws { Assert-ET21ControlPlan $plan $bad } 'separate approval' }
    Assert-ET21Test 'approved 37.2.12 baseline accepted' { Assert-ET21Baseline $baseline }
    Assert-ET21Test 'arbitrary executable hash rejected' { $bad=$baseline | Select-Object *; $bad.executable_sha256='0'*64; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong build rejected' { $bad=$baseline | Select-Object *; $bad.build='16416033'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong version rejected' { $bad=$baseline | Select-Object *; $bad.emulator_version='37.2.11.0'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong executable path rejected' { $bad=$baseline | Select-Object *; $bad.executable_path='C:\synthetic\emulator.exe'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong managed SDK identity rejected' { $bad=$baseline | Select-Object *; $bad.managed_sdk_path='C:\synthetic\sdk'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'caller supplied arbitrary owner approval rejected' { $bad=$auth | Select-Object *; $bad.owner_authorization_id='caller-invented-approval'; Assert-ET21Throws { Assert-ET21ControlPlan $plan $bad } 'Owner authorization' }
    $avdRoot='C:\synthetic\.emutrim-testlab';$avdPath=Join-Path $avdRoot 'managed\avd\ControlAvd.avd'
    $avdAuthority=[pscustomobject]@{expected_avd_name='ControlAvd';expected_avd_path=$avdPath}
    $managedInventoryAvd=[pscustomobject]@{name='ControlAvd';origin='managed';state='unknown';api='37';ram_mb=4096;config_path=(Join-Path $avdPath 'config.ini')}
    $runtimeInventoryAvd=[pscustomobject]@{name='ControlAvd';origin='managed';state='stopped';api='37';ram_mb=4096;config_path=(Join-Path $avdPath 'config.ini')}
    $avdInventory=[pscustomobject]@{data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@($managedInventoryAvd);avds=@($runtimeInventoryAvd)}}
    Assert-ET21Test 'managed AVD check uses exact stopped runtime identity despite test-lab unknown state' { $selected=Assert-ET21ManagedControlAvd $avdInventory $avdAuthority $avdRoot; if($selected.name -cne 'ControlAvd' -or $selected.state -cne 'stopped'){throw 'Wrong managed runtime AVD or state selected.'} }
    Assert-ET21Test 'managed-root AVD identity canonicalizes extended prefix and mixed separators' {
        $originalPath=$avdAuthority.expected_avd_path;$originalConfig=$avdInventory.data.testlab_avds[0].config_path
        try{$avdAuthority.expected_avd_path='\\?\'+$avdPath;$avdInventory.data.testlab_avds[0].config_path=$avdPath.Replace('\','/')+'/config.ini';$selected=Assert-ET21ManagedControlAvd $avdInventory $avdAuthority $avdRoot;if($selected.name -cne 'ControlAvd'){throw 'Equivalent canonical AVD path was not selected.'}}
        finally{$avdAuthority.expected_avd_path=$originalPath;$avdInventory.data.testlab_avds[0].config_path=$originalConfig}
    }
    Assert-ET21Test 'managed AVD state blocks missing ambiguous or running runtime identities' {
        $missing=$avdInventory|Select-Object *;$missing.data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@($managedInventoryAvd);avds=@()};Assert-ET21Throws {Assert-ET21ManagedControlAvd $missing $avdAuthority $avdRoot} 'Runtime inventory'
        $ambiguous=$avdInventory|Select-Object *;$ambiguous.data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@($managedInventoryAvd);avds=@($runtimeInventoryAvd,$runtimeInventoryAvd)};Assert-ET21Throws {Assert-ET21ManagedControlAvd $ambiguous $avdAuthority $avdRoot} 'Runtime inventory'
        $running=$avdInventory|Select-Object *;$running.data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@($managedInventoryAvd);avds=@(($runtimeInventoryAvd|Select-Object *))};$running.data.avds[0].state='running';$inventory=[pscustomobject]@{ok=$true;data=[pscustomobject]@{reservation_error=$null;targets=@();testlab_root=$avdRoot;testlab_avds=$running.data.testlab_avds;avds=$running.data.avds;reservations=@([pscustomobject]@{console_port=5574;adb_port=5575;state='retired';locked=$false;avd_name='ControlAvd';avd_path=$avdPath})}};Assert-ET21Throws {Assert-ET21RetiredPairInventory $inventory ([pscustomobject]@{expected_avd_name='ControlAvd';expected_avd_path=$avdPath}) $avdRoot} 'not stopped'
        $mismatch=$avdInventory|Select-Object *;$mismatch.data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@($managedInventoryAvd);avds=@(($runtimeInventoryAvd|Select-Object *))};$mismatch.data.avds[0].ram_mb=2048;Assert-ET21Throws {Assert-ET21ManagedControlAvd $mismatch $avdAuthority $avdRoot} 'disagree'
        foreach($field in @('api','ram_mb')){foreach($source in @('testlab_avds','avds')){$incomplete=$avdInventory|Select-Object *;$incomplete.data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@(($managedInventoryAvd|Select-Object *));avds=@(($runtimeInventoryAvd|Select-Object *))};$rows=$incomplete.data.$source; $rows[0].$field=$null;Assert-ET21Throws {Assert-ET21ManagedControlAvd $incomplete $avdAuthority $avdRoot} 'incomplete API or RAM'}}
    }
    Assert-ET21Test 'wrong managed-root AVD identity rejected' { $bad=$avdInventory|Select-Object *;$bad.data=[pscustomobject]@{testlab_root='C:\synthetic\other';testlab_avds=$avdInventory.data.testlab_avds};Assert-ET21Throws { Assert-ET21ManagedControlAvd $bad $avdAuthority $avdRoot } 'managed root' }
    Assert-ET21Test 'retired inventory leaves lock proof to native observer and requires stopped AVD' { $badInventory=[pscustomobject]@{ok=$true;data=[pscustomobject]@{reservation_error=$null;targets=@();testlab_root=$avdRoot;testlab_avds=@([pscustomobject]@{name='ControlAvd';origin='managed';api='37';ram_mb=4096;state='unknown';config_path=(Join-Path $avdPath 'config.ini')});avds=@([pscustomobject]@{name='ControlAvd';origin='managed';api='37';ram_mb=4096;state='running';config_path=(Join-Path $avdPath 'config.ini')});reservations=@([pscustomobject]@{console_port=5574;adb_port=5575;state='retired';locked=$null;avd_name='ControlAvd';avd_path=$avdPath})}};Assert-ET21Throws { Assert-ET21RetiredPairInventory $badInventory ([pscustomobject]@{expected_avd_name='ControlAvd';expected_avd_path=$avdPath}) $avdRoot } 'not stopped';$badInventory.data.avds[0].state='stopped';$selected=Assert-ET21RetiredPairInventory $badInventory ([pscustomobject]@{expected_avd_name='ControlAvd';expected_avd_path=$avdPath}) $avdRoot;if($selected.reservation.locked -ne $null){throw 'Nullable native lock-query evidence was not preserved.'} }
    Assert-ET21Test 'native pair-lock evidence accepts only exact successful boolean observations' { if(-not (Test-ET21PairLockState ([pscustomobject]@{ok=$true;locked=$false}) $false) -or -not (Test-ET21PairLockState ([pscustomobject]@{ok=$true;locked=$true}) $true)){throw 'Exact native lock observations were rejected.'};foreach($observation in @([pscustomobject]@{ok=$true;locked=$null},[pscustomobject]@{ok=$false;locked=$false},[pscustomobject]@{ok=$false;locked=$true},[pscustomobject]@{ok=$true;locked='false'},[pscustomobject]@{ok=$true;locked=0},[pscustomobject]@{ok='true';locked=$true})) {if((Test-ET21PairLockState $observation $false) -or (Test-ET21PairLockState $observation $true)){throw 'Unknown, failed, or malformed native lock observation was accepted.'}};if(Test-ET21PairLockState ([pscustomobject]@{ok=$true;locked=$false}) $true -or Test-ET21PairLockState ([pscustomobject]@{ok=$true;locked=$true}) $false){throw 'Wrong native lock state was accepted.'} }
    Assert-ET21Test 'post-start ownership accepts released transient reservation lock' { $source=Get-Content -LiteralPath (Join-Path $script:Et21RepoRoot 'tools\et21-windows-packaged-acceptance.ps1') -Raw; if($source -match "verified-active.{0,300}locked -eq \\$true"){throw 'Post-start ownership still requires the transient reservation lock.'}; if($source -notmatch 'transient acquisition lock was released'){throw 'Post-start ownership does not retain an explicit released-lock proof.'} }
    Assert-ET21Test 'unexpected scenario rejected' { $bad=$plan | Select-Object *; $bad.scenarios=@([pscustomobject]@{id='RESET';launches=1;dependencies=@()}); Assert-ET21Throws { Assert-ET21ControlPlan $bad $auth } 'exact one-launch' }
    Assert-ET21Test 'wrong launch budget rejected' { $bad=$auth | Select-Object *; $bad.launch_count=2; Assert-ET21Throws { Assert-ET21ControlPlan $plan $bad } 'launch_count=1' }
    Assert-ET21Test 'complete executor requires affirmative owner authorization' {
        $bad=$auth | Select-Object *; $bad.approved=$false
        $parent=Join-Path $temp 'evidence-authorization';[IO.Directory]::CreateDirectory($parent)|Out-Null
        $report=Test-ET21AcceptanceControlFlow $plan $bad $packageZip "$packageZip.sha256" ('0'*64) $parent
        if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw 'Unapproved execution reached launch.'}
    }

    $packageDir = Join-Path $temp 'fixture-package'; [IO.Directory]::CreateDirectory($packageDir) | Out-Null
    [IO.File]::WriteAllText((Join-Path $packageDir 'emutrim.exe'),'synthetic executable')
    foreach($name in @('LICENSE','README.md','THIRD_PARTY_NOTICES.md')){[IO.File]::WriteAllText((Join-Path $packageDir $name),'fixture')}
    [IO.File]::WriteAllText((Join-Path $packageDir 'source-sha.txt'),((git -C $script:Et21RepoRoot rev-parse HEAD).Trim()))
    $packageZip = Join-Path $temp 'package.zip'; [IO.Compression.ZipFile]::CreateFromDirectory($packageDir,$packageZip)
    $packageHash = Get-ET21Hash $packageZip
    [IO.File]::WriteAllText("$packageZip.sha256", "$packageHash  package.zip`n", [Text.Encoding]::ASCII)
    $exeHash = Get-ET21Hash (Join-Path $packageDir 'emutrim.exe')
    $auth | Add-Member -NotePropertyName package_sha256 -NotePropertyValue $packageHash -Force
    $auth | Add-Member -NotePropertyName executable_sha256 -NotePropertyValue $exeHash -Force
    $pairRecord = [pscustomobject]@{schema_version=1;state='RETIRED';port=5574;serial='emulator-5574';avd=[pscustomobject]@{name='ControlAvd';path=(Join-Path $temp 'ControlAvd.avd')};windows_job=[pscustomobject]@{generation=('a'*32);process_id=501;process_creation_ticks=900}}
    $before = [ordered]@{ exists=$true; files=[ordered]@{} }
    $before.files['manifest.json'] = @{sha256=('c'*64);length=1}
    for($port=5554;$port -le 5682;$port+=2){$name="$port.lock";$record=$pairRecord;if($port -ne 5574){$record=[pscustomobject]@{schema_version=1;state="VERIFIED_ACTIVE";port=$port;serial="emulator-$port";avd=[pscustomobject]@{name="History$port";path=(Join-Path $temp "History$port.avd")};windows_job=$pairRecord.windows_job}};$before.files[$name]=@{sha256=$(if($port -eq 5574){"a"*64}else{"{0:x64}" -f $port});file_identity="{`"volume`":1}";record=$record}}
    $authorityPath = Join-Path $temp 'synthetic-authority.json'
    $authority = [pscustomobject]@{mode='AuthorizedRetiredPair';approved=$true;authorization_id='synthetic-owner-authorization';console_port=5574;adb_port=5575;expected_record_sha256=('a'*64);expected_file_identity=[pscustomobject]@{volume=1};expected_avd_name='ControlAvd';expected_avd_path=$pairRecord.avd.path}
    $auth | Add-Member -NotePropertyName reservation_authority_file -NotePropertyValue $authorityPath
    $auth.managed_root = Join-Path $temp 'managed'
    $authority | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $authorityPath
    $auth.baseline_identity.executable_path = (Join-Path $temp 'synthetic-emulator.exe')
    [IO.File]::WriteAllText($auth.baseline_identity.executable_path,'synthetic emulator')
    $auth.baseline_identity.executable_sha256 = Get-ET21Hash $auth.baseline_identity.executable_path
    $syntheticSdk=Join-Path $auth.managed_root 'managed\sdk';[IO.Directory]::CreateDirectory((Join-Path $syntheticSdk 'emulator'))|Out-Null;[IO.Directory]::CreateDirectory((Join-Path $syntheticSdk 'platform-tools'))|Out-Null
    Copy-Item -LiteralPath $auth.baseline_identity.executable_path -Destination (Join-Path $syntheticSdk 'emulator\emulator.exe')
    [IO.File]::WriteAllText((Join-Path $syntheticSdk 'platform-tools\adb.exe'),'synthetic adb')
    $authority | Add-Member -NotePropertyName expected_sid -NotePropertyValue 'S-1-5-21-synthetic' -Force
    $authority | Add-Member -NotePropertyName expected_local_app_data -NotePropertyValue $temp -Force
    $authority | Add-Member -NotePropertyName managed_root -NotePropertyValue $auth.managed_root -Force
    $authority | Add-Member -NotePropertyName expected_sdk_root -NotePropertyValue $syntheticSdk -Force
    $authority | Add-Member -NotePropertyName expected_executable_path -NotePropertyValue (Join-Path $syntheticSdk 'emulator\emulator.exe') -Force
    $authority | Add-Member -NotePropertyName expected_namespace_manifest_sha256 -NotePropertyValue ('c'*64) -Force
    $authority | Add-Member -NotePropertyName source_sha -NotePropertyValue $auth.source_sha -Force
    $authority | Add-Member -NotePropertyName package_sha256 -NotePropertyValue $auth.package_sha256 -Force
    $authority | Add-Member -NotePropertyName executable_sha256 -NotePropertyValue $auth.executable_sha256 -Force
    $authority | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $authorityPath
    $syntheticAvdPath=$pairRecord.avd.path;[IO.Directory]::CreateDirectory($syntheticAvdPath)|Out-Null
    $global:Et21SyntheticImageRoot=Join-Path $syntheticSdk 'system-images\android-37\google_apis\x86_64';[IO.Directory]::CreateDirectory($global:Et21SyntheticImageRoot)|Out-Null
    $nl=[Environment]::NewLine
    [IO.File]::WriteAllText((Join-Path $global:Et21SyntheticImageRoot 'source.properties'),('Pkg.Revision=1'+$nl+'AndroidVersion.ApiLevel=37'+$nl+'SystemImage.Abi=x86_64'+$nl+'SystemImage.TagId=google_apis'+$nl))
    [IO.File]::WriteAllText((Join-Path $syntheticAvdPath 'config.ini'),('image.sysdir.1=system-images/android-37/google_apis/x86_64'+$nl+'target=android-37'+$nl+'abi.type=x86_64'+$nl+'tag.id=google_apis'+$nl+'hw.ramSize=4096'+$nl))
    $global:Et21SyntheticInventoryJson=@{ok=$true;data=@{reservation_error=$null;targets=@();testlab_root=$auth.managed_root;testlab_avds=@(@{name='ControlAvd';origin='managed';api='37';ram_mb=4096;config_path=(Join-Path $syntheticAvdPath 'config.ini');state='unknown'});avds=@(@{name='ControlAvd';origin='managed';api='37';ram_mb=4096;config_path=(Join-Path $syntheticAvdPath 'config.ini');state='stopped'});reservations=@(@{console_port=5574;adb_port=5575;state='retired';locked=$null;avd_name='ControlAvd';avd_path=$syntheticAvdPath})}}|ConvertTo-Json -Compress -Depth 8
    $before.root=Join-Path $temp 'synthetic-reservations'
    Assert-ET21Test 'shared production prestart accepts clear exact RETIRED pair and blocks running AVD' {
        $names=@('Get-ET21NativePairLockObservation','Get-ET21NativeProcessObservation','Get-ET21NativeJobObservation','Get-CimInstance','Get-NetTCPConnection');$saved=@{}
        foreach($name in $names){$item=Get-Item "Function:\$name" -ErrorAction SilentlyContinue;$saved[$name]=if($item){$item.ScriptBlock}else{$null}}
        $oldMode=$script:Et21TestMode;$script:Et21TestMode=$true
        try {
            Set-Item Function:\Get-ET21NativePairLockObservation -Value {param($path)[pscustomobject]@{ok=($global:Et21PrestartFault -ne 'lock-observation-error');locked=$(if($global:Et21PrestartFault -eq 'locked'){$true}elseif($global:Et21PrestartFault -eq 'unknown'){$null}else{$false})}}
            Set-Item Function:\Get-ET21NativeProcessObservation -Value {param($processId,$generation,$ticks)if($global:Et21PrestartFault -eq 'access-denied'){[pscustomobject]@{ok=$false;pid=$processId;generation=$generation;creation_ticks=$ticks;state='unresolved';error='OpenProcess access denied'}}else{[pscustomobject]@{ok=$true;pid=$processId;generation=$generation;creation_ticks=$(if($ticks){$ticks}else{777});state=$(if($processId -eq 501 -and $global:Et21PrestartFault -eq 'active-process'){'running'}elseif($processId -eq 501){'exited'}else{'running'});job_member=$false}}}
            Set-Item Function:\Get-ET21NativeJobObservation -Value {param($generation)[pscustomobject]@{ok=$true;generation=$generation;job_absent=$true;active_processes=0}}
            Set-Item Function:\Get-CimInstance -Value {param($ClassName) if($global:Et21PrestartFault -eq 'unowned-process'){@([pscustomobject]@{Name='qemu-system-x86_64.exe';ProcessId=902;CommandLine='qemu'})}elseif($global:Et21PrestartFault -eq 'shutdown-helper'){@([pscustomobject]@{Name='powershell.exe';ProcessId=902;CommandLine="powershell.exe -NoProfile -NonInteractive -Command Get-CimInstance Win32_Process; emulator.exe -kill\s+5574"})}else{@()}}
            Set-Item Function:\Get-NetTCPConnection -Value {param($State,$ErrorAction) if($global:Et21PrestartFault -eq 'listener'){@([pscustomobject]@{LocalPort=5574;OwningProcess=902})}else{@()}}
            $context=[pscustomobject]@{authority=$authority;before=$before;production_inventory=(ConvertFrom-Json $global:Et21SyntheticInventoryJson);managed_root=$auth.managed_root}
            $ready=Get-ET21ControlPrestartObservation $context
            if(-not $ready.ready -or $ready.blockers.Count -ne 0 -or $ready.unrelated_process_survival_identity.pid -ne $PID){throw "clear prestart did not pass: $($ready.blockers -join '; ')"}
            foreach($fault in @('active-process','access-denied','unowned-process','shutdown-helper','listener','locked','unknown','lock-observation-error')){$global:Et21PrestartFault=$fault;$blocked=Get-ET21ControlPrestartObservation $context;if($blocked.ready){throw "$fault conflict passed shared prestart gate"}}
            $global:Et21PrestartFault=$null
            $badInventory=ConvertFrom-Json $global:Et21SyntheticInventoryJson;$badInventory.data.avds[0].state='running';$context.production_inventory=$badInventory
            $blocked=Get-ET21ControlPrestartObservation $context
            if($blocked.ready -or -not ($blocked.blockers -join ';' -match 'not stopped')){throw 'running AVD passed shared prestart gate'}
        } finally {
            $script:Et21TestMode=$oldMode
            $global:Et21PrestartFault=$null
            foreach($name in $names){if($saved[$name]){Set-Item "Function:\$name" -Value $saved[$name]}else{Remove-Item "Function:\$name" -ErrorAction SilentlyContinue}}
        }
    }
    Assert-ET21Test 'native command runner forwards environment hashtable and lifecycle flag' {
        $runner=New-ET21NativeCommandRunner;$log=Join-Path $temp 'native-runner-environment.log';$environment=@{ET21_SYNTHETIC_RUNNER_TOKEN='bound'}
        $result=& $runner $env:ComSpec @('/d','/c','echo %ET21_SYNTHETIC_RUNNER_TOKEN%') $log 10 $environment $false
        if($result.ExitCode -ne 0 -or $result.Output.Trim() -cne 'bound'){throw "Native runner argument binding failed: exit=$($result.ExitCode), output='$($result.Output)'"}
    }
    Assert-ET21Test 'native runner resolves in child PowerShell script scope' {
        $source = [IO.File]::ReadAllText((Join-Path $script:Et21RepoRoot 'tools\et21-windows-packaged-acceptance.ps1'))
        $entry = "if (`$MyInvocation.InvocationName -ne '.') { Invoke-ET21Main }"
        if (-not $source.Contains($entry)) { throw 'Acceptance entrypoint changed.' }
        $probe = @'
$ErrorActionPreference = 'Stop'
$runner = New-ET21NativeCommandRunner
$log = Join-Path $PSScriptRoot 'scope-native.log'
$trace = [Collections.Generic.List[object]]::new()
$envBefore = $env:ET21_SCOPE_TOKEN
$result = Invoke-ET21RecordedCommand $trace $runner $env:ComSpec @('/d','/c','echo %ET21_SCOPE_TOKEN%') $log 12 @{ET21_SCOPE_TOKEN='child-only'} $true
if ($result.ExitCode -ne 0 -or $result.Output.Trim() -cne 'child-only' -or $env:ET21_SCOPE_TOKEN -cne $envBefore) { throw 'Native invocation or environment scope mismatch.' }
if ($trace.Count -ne 1 -or $trace[0].timeout_seconds -ne 12 -or $trace[0].lifecycle -ne $true -or $trace[0].arguments[2] -cne 'echo %ET21_SCOPE_TOKEN%' -or -not (Test-Path -LiteralPath $log)) { throw 'Recorded command evidence mismatch.' }
function Get-ET21ControlRuntimeObservation { param($phase,$context) return "$phase-$($context.marker)" }
$observer = New-ET21RuntimeObserver
if ((& $observer 'started' @{marker='observed'}) -cne 'started-observed') { throw 'Started observer callback mismatch.' }
if ((& $observer 'poststop' @{marker='observed'}) -cne 'poststop-observed') { throw 'Poststop observer callback mismatch.' }
$cleanupRoot = Join-Path $PSScriptRoot 'scope-cleanup'
[IO.Directory]::CreateDirectory($cleanupRoot) | Out-Null
$cleanup = New-ET21TimeoutCleanupHandler 'C:\synthetic\emutrim.exe' $PSScriptRoot $cleanupRoot $runner $null
$savedHandler = $script:Et21TimeoutHandler
try {
    function Get-ET21NativeProcessObservation { param($processId,$generation,$ticks) throw 'observer must not run for unauthorized timeout' }
    $timedOut = [pscustomobject]@{primary_error='timeout';pid=41;creation_ticks=900;lifecycle=$false;arguments=@()}
    $cleanupResult = & $cleanup $timedOut
    if ($cleanupResult -cne 'cleanup_authority_unavailable') { throw "Non-lifecycle timeout was not refused: $cleanupResult" }
    $cleanupEvidence = Get-Content -Raw -LiteralPath (Join-Path $cleanupRoot 'timed-out-start-cleanup.json') | ConvertFrom-Json
    if ($cleanupEvidence.authenticated_stop -ne $null -or $cleanupEvidence.result -cne 'unresolved' -or $cleanupEvidence.cleanup_error) { throw 'Unauthorized timeout cleanup proof was incomplete.' }
    if ($script:Et21TimeoutHandler -ne $savedHandler) { throw 'Timeout handler was not restored after unauthorized cleanup.' }
} finally { Remove-Item Function:\Get-ET21NativeProcessObservation -ErrorAction SilentlyContinue }
$wrongArgsRoot = Join-Path $PSScriptRoot 'scope-wrong-arguments-cleanup'
[IO.Directory]::CreateDirectory($wrongArgsRoot) | Out-Null
$wrongArgsCleanup = New-ET21TimeoutCleanupHandler 'C:\synthetic\emutrim.exe' $PSScriptRoot $wrongArgsRoot $runner $null
$wrongArgsResult = & $wrongArgsCleanup ([pscustomobject]@{primary_error='timeout';pid=42;creation_ticks=901;lifecycle=$true;arguments=@('start','WrongAvd')})
$wrongArgsEvidence = Get-Content -Raw -LiteralPath (Join-Path $wrongArgsRoot 'timed-out-start-cleanup.json') | ConvertFrom-Json
if ($wrongArgsResult -cne 'cleanup_authority_unavailable' -or $wrongArgsEvidence.cleanup_error -or $wrongArgsEvidence.authenticated_stop -ne $null) { throw "Wrong-argument timeout was not refused: $wrongArgsResult" }
$missingArgsRoot = Join-Path $PSScriptRoot 'scope-missing-arguments-cleanup'
[IO.Directory]::CreateDirectory($missingArgsRoot) | Out-Null
$missingArgsCleanup = New-ET21TimeoutCleanupHandler 'C:\synthetic\emutrim.exe' $PSScriptRoot $missingArgsRoot $runner $null
$missingArgsResult = & $missingArgsCleanup ([pscustomobject]@{primary_error='timeout';pid=45;creation_ticks=904;lifecycle=$true;arguments=@('start')})
$missingArgsEvidence = Get-Content -Raw -LiteralPath (Join-Path $missingArgsRoot 'timed-out-start-cleanup.json') | ConvertFrom-Json
if ($missingArgsResult -cne 'cleanup_authority_unavailable' -or $missingArgsEvidence.cleanup_error -or $missingArgsEvidence.authenticated_stop -ne $null) { throw "Missing-argument timeout was not refused: $missingArgsResult" }
$nonStartRoot = Join-Path $PSScriptRoot 'scope-non-start-cleanup'
[IO.Directory]::CreateDirectory($nonStartRoot) | Out-Null
$nonStartCleanup = New-ET21TimeoutCleanupHandler 'C:\synthetic\emutrim.exe' $PSScriptRoot $nonStartRoot $runner $null
$nonStartResult = & $nonStartCleanup ([pscustomobject]@{primary_error='timeout';pid=46;creation_ticks=905;lifecycle=$true;arguments=@('status','ControlAvd')})
$nonStartEvidence = Get-Content -Raw -LiteralPath (Join-Path $nonStartRoot 'timed-out-start-cleanup.json') | ConvertFrom-Json
if ($nonStartResult -cne 'cleanup_authority_unavailable' -or $nonStartEvidence.cleanup_error -or $nonStartEvidence.authenticated_stop -ne $null) { throw "Non-start timeout was not refused: $nonStartResult" }
$recognizedRoot = Join-Path $PSScriptRoot 'scope-recognized-cleanup'
[IO.Directory]::CreateDirectory($recognizedRoot) | Out-Null
$observed = $null
function Get-ET21NativeProcessObservation { param($processId,$generation,$ticks) $script:observed=[pscustomobject]@{pid=$processId;generation=$generation;ticks=$ticks}; return [pscustomobject]@{ok=$true;pid=$processId;creation_ticks=$ticks;state='running';job_member=$false} }
$recognizedCleanup = New-ET21TimeoutCleanupHandler 'C:\synthetic\emutrim.exe' $PSScriptRoot $recognizedRoot $runner $null
$recognizedResult = & $recognizedCleanup ([pscustomobject]@{primary_error='timeout';pid=43;creation_ticks=902;lifecycle=$true;arguments=@('start','ControlAvd')})
$recognizedEvidence = Get-Content -Raw -LiteralPath (Join-Path $recognizedRoot 'timed-out-start-cleanup.json') | ConvertFrom-Json
if ($recognizedResult -cne 'unresolved' -or $recognizedEvidence.cleanup_error -or $recognizedEvidence.authenticated_stop -ne $null -or $observed.pid -ne 43 -or $observed.ticks -ne 902 -or $script:Et21TimeoutHandler -ne $savedHandler) { throw 'Recognized unowned timeout cleanup did not preserve exact observer evidence.' }
Remove-Item Function:\Get-ET21NativeProcessObservation -ErrorAction SilentlyContinue
$resolutionRoot = Join-Path $PSScriptRoot 'scope-resolution-error-cleanup'
[IO.Directory]::CreateDirectory($resolutionRoot) | Out-Null
$resolutionCleanup = New-ET21TimeoutCleanupHandler 'C:\synthetic\emutrim.exe' $PSScriptRoot $resolutionRoot $runner $null
$resolutionResult = & $resolutionCleanup ([pscustomobject]@{primary_error='timeout';pid=44;creation_ticks=903;lifecycle=$true;arguments=@('start','ControlAvd')})
$resolutionEvidence = Get-Content -Raw -LiteralPath (Join-Path $resolutionRoot 'timed-out-start-cleanup.json') | ConvertFrom-Json
if ($resolutionResult -cne 'unresolved' -or $resolutionEvidence.cleanup_error -notmatch 'Get-ET21NativeProcessObservation' -or $resolutionEvidence.authenticated_stop -ne $null) { throw 'Nested timeout-observer resolution error was not recorded.' }
Write-Output 'SCRIPT_SCOPE_PASS'
'@
        $copy = Join-Path $temp 'scope-runner.ps1'
        [IO.File]::WriteAllText($copy, $source.Replace($entry,$probe), [Text.UTF8Encoding]::new($false))
        $wrapper = Join-Path $temp 'scope-wrapper.ps1'
        [IO.File]::WriteAllText($wrapper, "& '$copy'", [Text.UTF8Encoding]::new($false))
        $child = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $output = & $child -NoProfile -NonInteractive -File $wrapper 2>&1
        if ($LASTEXITCODE -ne 0 -or ($output -join "`n") -notmatch 'SCRIPT_SCOPE_PASS') { throw "Script-scope regression failed: $output" }
    }
    $auth.baseline_identity.managed_sdk_path = $syntheticSdk
    $auth.baseline_identity.executable_path = Join-Path $syntheticSdk 'emulator\emulator.exe'
    $auth.baseline_identity.executable_sha256 = Get-ET21Hash $auth.baseline_identity.executable_path
    $plan.baseline_identity = $auth.baseline_identity
    $script:Et21CommandRunner = New-ET21SyntheticCommandRunner ''
    $script:Et21RuntimeObserver = $null
    $script:Et21SnapshotProvider = { $before }.GetNewClosure()
    $script:Et21SyntheticAuthorityPath = $authorityPath
    $script:Et21SyntheticPreflight = [pscustomobject]@{ready=$true;unrelated_process_survival_identity=[pscustomobject]@{pid=700;creation_ticks=7000}}
    $script:Et21SyntheticRuntime = [pscustomobject]@{ready=$true;serial='emulator-5574';boot_complete=$true;job_generation=('b'*32);active_processes=1;processes=@(@{pid=900;creation_ticks=1000;job_member=$true});guest_modified=$false}
    $script:Et21SyntheticNegativeControl = [pscustomobject]@{match=$false}
    $script:Et21SyntheticPostflight = [pscustomobject]@{ready=$true;owned_processes_terminated=$true;job_active_processes=0;job_absent=$true;console_quiescent=$true;adb_quiescent=$true;ports_quiescent=$true;reservation_state='RETIRED';unrelated_process_survived=$true}
    $syntheticPreflight=$script:Et21SyntheticPreflight; $syntheticRuntime=$script:Et21SyntheticRuntime; $syntheticNegative=$script:Et21SyntheticNegativeControl; $syntheticPostflight=$script:Et21SyntheticPostflight
    $global:Et21SyntheticPreflight=$syntheticPreflight; $global:Et21SyntheticRuntime=$syntheticRuntime; $global:Et21SyntheticNegativeControl=$syntheticNegative; $global:Et21SyntheticPostflight=$syntheticPostflight
    $global:Et21SyntheticPoststopContexts = [Collections.Generic.List[object]]::new()
    $global:Et21TestRuntimeObserver = { param($phase,$context) switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$global:Et21SyntheticRuntime};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPoststopContexts.Add($context);$global:Et21SyntheticPostflight};default{throw "unexpected observer phase: $phase"}} }

    foreach($fault in @('adb-failure','adb-malformed','adb-row','adb-exception','adb-timeout','doctor-10061','doctor-malformed','doctor-missing-check','doctor-check-failure','doctor-failure-count')) {
        Assert-ET21Test "CONTROL ADB/doctor fails closed on $fault" {
            $oldRunner=$script:Et21CommandRunner
            try {
                $script:Et21CommandRunner=New-ET21SyntheticCommandRunner $fault
                $parent=Join-Path $temp "evidence-order-$fault";[IO.Directory]::CreateDirectory($parent)|Out-Null
                $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent
                if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw "Fault $fault was accepted: result=$($report.result), launches=$($report.emulator_launches), errors=$($report.errors -join '; ')"}
            } finally { $script:Et21CommandRunner=$oldRunner }
        }
    }
    Assert-ET21Test 'CONTROL managed ADB identity, inventory ordering, and valid empty inventory are proven' {
        $calls=[Collections.Generic.List[object]]::new();$oldRunner=$script:Et21CommandRunner
        try {
            $base=New-ET21SyntheticCommandRunner ''
            $script:Et21CommandRunner={param($file,$arguments,$log,$timeout,$environment,$lifecycle)$calls.Add([pscustomobject]@{file=$file;arguments=@($arguments);environment=$environment});& $base $file $arguments $log $timeout $environment $lifecycle}.GetNewClosure()
            $parent=Join-Path $temp 'evidence-adb-order';[IO.Directory]::CreateDirectory($parent)|Out-Null
            $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent
            $adbCalls=@($report.scenario.commands|Where-Object {$_.executable -like '*platform-tools*adb.exe'})
            if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_PASS' -or $adbCalls.Count -ne 2 -or -not (@($adbCalls|Where-Object {$_.arguments -join ' ' -ceq 'version'})) -or -not (@($adbCalls|Where-Object {$_.arguments -join ' ' -ceq 'devices -l'}))){throw 'Managed ADB identity or invocation evidence was incomplete.'}
            $doctorIndex=@($report.scenario.commands|ForEach-Object {$_.arguments -join ' '}|Select-String -Pattern '^doctor ' | Select-Object -First 1).LineNumber
            $devicesIndex=@($report.scenario.commands|ForEach-Object {$_.arguments -join ' '}|Select-String -Pattern '^devices -l$' | Select-Object -First 1).LineNumber
            if($devicesIndex -ge $doctorIndex){throw "ADB inventory did not precede doctor: devices=$devicesIndex doctor=$doctorIndex"}
        } finally { $script:Et21CommandRunner=$oldRunner }
    }
    Assert-ET21Test 'CONTROL successful inventory does not override failed port readiness' {
        $old=$global:Et21TestRuntimeObserver;$oldRunner=$script:Et21CommandRunner
        try {
            $script:Et21CommandRunner=New-ET21SyntheticCommandRunner ''
            $global:Et21TestRuntimeObserver={param($phase,$context) if($phase -ceq 'prestart'){$x=$global:Et21SyntheticPreflight|Select-Object *;$x.ready=$false;$x.blockers=@('synthetic port readiness failed');$x}else{switch($phase){'started'{$global:Et21SyntheticRuntime};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPostflight}}}}
            $parent=Join-Path $temp 'evidence-port-readiness';[IO.Directory]::CreateDirectory($parent)|Out-Null
            $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent
            if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw "Failed port readiness was overridden by successful inventory: result=$($report.result), launches=$($report.emulator_launches), errors=$($report.errors -join '; ')"}
        } finally {$global:Et21TestRuntimeObserver=$old;$script:Et21CommandRunner=$oldRunner}
    }
    Assert-ET21Test 'full CONTROL executor rejects package substitution before commands' {
        $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" ('0'*64) (Join-Path $temp 'evidence-substitution')
        if($report.emulator_launches -ne 0 -or $report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH'){throw 'Substituted package entered executor.'}
    }
    Assert-ET21Test 'full CONTROL executor follows synthetic start/status/stop proof flow' {
        $global:Et21SyntheticPoststopContexts.Clear()
        $evidenceParent=Join-Path $temp 'evidence-pass';[IO.Directory]::CreateDirectory($evidenceParent)|Out-Null
        $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $evidenceParent
        $startEvidence=@($report.scenario.commands | Where-Object { $_.arguments -contains 'start' }); if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_PASS' -or $report.emulator_launches -ne 1 -or $report.scenario.commands.Count -lt 10 -or $startEvidence.Count -ne 1 -or @($startEvidence[0].arguments | Where-Object { $_ -like '--reservation-port=*' }).Count -ne 1 -or @($startEvidence[0].arguments | Where-Object { $_ -like '--reservation-sha256=*' }).Count -ne 1){throw "Synthetic executor incomplete or unbound start evidence: $($report.result) count=$($report.scenario.commands.Count) startCount=$($startEvidence.Count) errors=$($report.errors -join "; "); failure_location=$($report.failure_location)"}
        $expectedExe=Join-Path $report.extraction_path 'emutrim.exe';if($global:Et21SyntheticPoststopContexts.Count -ne 1 -or $global:Et21SyntheticPoststopContexts[0].executable -cne $expectedExe){throw 'Normal poststop did not receive the exact packaged executable.'}
    }
    Assert-ET21Test 'active package version accepts exact 1.0.0' {
        $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash (Join-Path $temp 'evidence-version-1.0.0')
        if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_PASS' -or $report.package_version -ne '1.0.0'){throw "Exact 1.0.0 package was not accepted: result=$($report.result), version=$($report.package_version), errors=$($report.errors -join '; ')"}
    }
    Assert-ET21Test 'active package version rejects historical 0.7.0' {
        $oldRunner=$script:Et21CommandRunner
        try {
            $script:Et21CommandRunner=New-ET21SyntheticCommandRunner '' '0.7.0'
            $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash (Join-Path $temp 'evidence-version-0.7.0')
            if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0 -or -not ($report.errors -join '; ' -match 'expected 1.0.0')){throw "Historical package version was accepted: result=$($report.result), launches=$($report.emulator_launches), errors=$($report.errors -join '; ')"}
        } finally { $script:Et21CommandRunner=$oldRunner }
    }
    Assert-ET21Test 'active package version rejects unexpected trailing output' {
        $oldRunner=$script:Et21CommandRunner
        try {
            $script:Et21CommandRunner=New-ET21SyntheticCommandRunner '' '1.0.0 garbage'
            $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash (Join-Path $temp 'evidence-version-trailing-output')
            if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0 -or -not ($report.errors -join '; ' -match 'expected 1.0.0')){throw "Unexpected trailing package version output was accepted: result=$($report.result), launches=$($report.emulator_launches), errors=$($report.errors -join '; ')"}
        } finally { $script:Et21CommandRunner=$oldRunner }
    }
    Assert-ET21Test 'full CONTROL executor rejects package SHA256 sidecar mismatch before commands' {
        $badSidecar=Join-Path $temp 'bad-package.sha256';[IO.File]::WriteAllText($badSidecar,('0'*64)+'  package.zip')
        $parent=Join-Path $temp 'evidence-bad-sidecar';[IO.Directory]::CreateDirectory($parent)|Out-Null
        $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip $badSidecar $exeHash $parent
        if($report.emulator_launches -ne 0 -or $report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH'){throw 'Bad package sidecar reached the executor.'}
    }
    Assert-ET21Test 'full CONTROL executor requires owner-bound package bytes' {
        $bad=$auth | Select-Object *;$bad.package_sha256='0'*64
        $parent=Join-Path $temp 'evidence-owner-package-mismatch';[IO.Directory]::CreateDirectory($parent)|Out-Null
        $report=Test-ET21AcceptanceControlFlow $plan $bad $packageZip "$packageZip.sha256" $exeHash $parent
        if($report.emulator_launches -ne 0 -or $report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH'){throw 'Package without owner-bound ZIP hash was accepted.'}
    }
    Assert-ET21Test 'full executor rejects reservation authority hash mismatch before launch' {
        $original=$authority.expected_record_sha256; $authority.expected_record_sha256='b'*64; $authority | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $authorityPath
        try{$parent=Join-Path $temp 'evidence-selected-pair';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw 'Mismatched selected pair reached launch.'}}
        finally{$authority.expected_record_sha256=$original;$authority | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $authorityPath}
    }
    Assert-ET21Test 'full executor rejects reservation manifest hash mismatch before launch' {
        $original=$authority.expected_namespace_manifest_sha256; $authority.expected_namespace_manifest_sha256='d'*64; $authority | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $authorityPath
        try{$parent=Join-Path $temp 'evidence-manifest-mismatch';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw 'Mismatched manifest reached launch.'}}
        finally{$authority.expected_namespace_manifest_sha256=$original;$authority | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $authorityPath}
    }
    Assert-ET21Test 'full executor refuses an unauthorized SDK Emulator substitution' {
        $runtimeEmulator=Join-Path $auth.managed_root 'managed\sdk\emulator\emulator.exe';$original=[IO.File]::ReadAllBytes($runtimeEmulator)
        try{[IO.File]::WriteAllText($runtimeEmulator,'different emulator build');$parent=Join-Path $temp 'evidence-sdk-substitution';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw 'Unauthorized SDK Emulator substitution reached start.'}}
        finally{[IO.File]::WriteAllBytes($runtimeEmulator,$original)}
    }

    foreach($fault in @('start-failure','start-timeout','status-failure','stop-failure')) {
        Assert-ET21Test "full executor fails closed on $fault" {
            $baseRunner=New-ET21SyntheticCommandRunner $fault;$calls=[pscustomobject]@{stops=0};$script:Et21CommandRunner={param($file,$arguments,$log,$timeout,$environment,$lifecycle)if($arguments[0] -ceq 'stop'){$calls.stops++};& $baseRunner $file $arguments $log $timeout $environment $lifecycle}.GetNewClosure()
            $parent=Join-Path $temp "evidence-$fault"; [IO.Directory]::CreateDirectory($parent)|Out-Null
            $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent
            if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL' -or $report.emulator_launches -ne 1){throw "Expected post-launch failure: $($report.result), $($report.errors -join '; ')"}
            if($fault -in @('status-failure','stop-failure') -and -not $report.failure_cleanup.attempted){throw 'Failure cleanup did not attempt authenticated stop after exact runtime identity was observed.'}
            if($fault -eq 'start-failure' -and ($calls.stops -ne 0 -or $report.failure_cleanup.attempted)){throw 'Failure cleanup stopped a runtime without captured ownership.'}
            if($fault -eq 'stop-failure' -and ($report.result -match '_PASS$' -or $report.failure_cleanup.process_job_observation.state -cne 'unresolved' -or -not $report.failure_cleanup.error)){throw 'Failed authenticated cleanup was not retained as unresolved.'}
        }
    }
    $script:Et21CommandRunner=New-ET21SyntheticCommandRunner ''
    Assert-ET21Test 'full executor blocks conflicting preflight process' {
        $old=$global:Et21TestRuntimeObserver
        $global:Et21TestRuntimeObserver={param($phase,$context) if($phase -ceq 'prestart'){$x=$global:Et21SyntheticPreflight | Select-Object *;$x.ready=$false;$x}else{switch($phase){'started'{$global:Et21SyntheticRuntime};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPostflight}}}}
        try{$parent=Join-Path $temp 'evidence-conflict';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw 'Conflicting preflight allowed a launch.'}}finally{$global:Et21TestRuntimeObserver=$old}
    }
    Assert-ET21Test 'full executor rejects incomplete process evidence' {
        $old=$global:Et21TestRuntimeObserver
        $global:Et21TestRuntimeObserver={param($phase,$context) switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$x=$global:Et21SyntheticRuntime | Select-Object *;$x.processes=@();$x};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPostflight}}}
        try{$parent=Join-Path $temp 'evidence-incomplete';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL' -or $report.emulator_launches -ne 1){throw "Incomplete evidence result=$($report.result), errors=$($report.errors -join '; ')"}}finally{$global:Et21TestRuntimeObserver=$old}
    }
    Assert-ET21Test 'started observer failure after owner identity triggers authenticated cleanup' {
        $old=$global:Et21TestRuntimeObserver;$oldRunner=$script:Et21CommandRunner;$baseRunner=New-ET21SyntheticCommandRunner '';$calls=[pscustomobject]@{stops=0};$global:Et21FailurePoststopContext=$null;$script:Et21CommandRunner={param($file,$arguments,$log,$timeout,$environment,$lifecycle)if($arguments[0] -ceq 'stop'){$calls.stops++};& $baseRunner $file $arguments $log $timeout $environment $lifecycle}.GetNewClosure()
        $global:Et21TestRuntimeObserver={param($phase,$context) switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$script:Et21ControlRuntime=$global:Et21SyntheticRuntime;throw 'synthetic topology observer failure'};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21FailurePoststopContext=$context;$global:Et21SyntheticPostflight}}}
        try{$parent=Join-Path $temp 'evidence-started-observer-failure';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL' -or $report.emulator_launches -ne 1 -or -not $report.failure_cleanup.attempted -or $report.failure_cleanup.exit_code -ne 0 -or $report.failure_cleanup.ownership.verified -ne $true -or -not $report.failure_cleanup.ownership.synthetic -or $calls.stops -ne 1){throw "Observer failure cleanup incomplete: result=$($report.result), cleanup=$($report.failure_cleanup | ConvertTo-Json -Compress -Depth 5), stopCount=$($calls.stops)"};$expectedExe=Join-Path $report.extraction_path 'emutrim.exe';if($global:Et21FailurePoststopContext.executable -cne $expectedExe){throw 'Failure cleanup poststop did not receive the exact packaged executable.'}}
        finally{$global:Et21TestRuntimeObserver=$old;$script:Et21CommandRunner=$oldRunner;$global:Et21FailurePoststopContext=$null}
    }
    Assert-ET21Test 'failure cleanup rejects invalid exact ownership before issuing stop' {
        $oldObserver=$global:Et21TestRuntimeObserver;$oldRunner=$script:Et21CommandRunner;$oldTestMode=$script:Et21TestMode;$savedOwnership=(Get-Item Function:\Get-ET21ExactActiveControlOwnership).ScriptBlock;$baseRunner=New-ET21SyntheticCommandRunner '';$calls=[pscustomobject]@{stops=0;checks=0}
        $script:Et21CommandRunner={param($file,$arguments,$log,$timeout,$environment,$lifecycle)if($arguments[0] -ceq 'stop'){$calls.stops++};& $baseRunner $file $arguments $log $timeout $environment $lifecycle}.GetNewClosure()
        Set-Item Function:\Get-ET21ExactActiveControlOwnership -Value { param($executable,$managedRoot,$authority,$runtime,$runner,$evidenceRoot) $calls.checks++;[ordered]@{verified=$false;reason='synthetic exact-identity mismatch'} }.GetNewClosure()
        $global:Et21TestRuntimeObserver={param($phase,$context) switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$script:Et21ControlRuntime=$global:Et21SyntheticRuntime;$script:Et21TestMode=$false;throw 'synthetic failure after exact runtime capture'};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPostflight}}}
        try{$parent=Join-Path $temp 'evidence-invalid-cleanup-ownership';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -match '_PASS$' -or $report.failure_cleanup.attempted -or $report.failure_cleanup.ownership.verified -ne $false -or $calls.checks -ne 1 -or $calls.stops -ne 0){throw "Invalid cleanup ownership was accepted: result=$($report.result), cleanup=$($report.failure_cleanup|ConvertTo-Json -Compress -Depth 5), calls=$($calls|ConvertTo-Json -Compress)"}}
        finally{$global:Et21TestRuntimeObserver=$oldObserver;$script:Et21CommandRunner=$oldRunner;$script:Et21TestMode=$oldTestMode;Set-Item Function:\Get-ET21ExactActiveControlOwnership -Value $savedOwnership}
    }
    Assert-ET21Test 'full executor rejects unexpected nonselected reservation mutation' {
        $old=$script:Et21SnapshotProvider;$calls=[pscustomobject]@{count=0};$stableBefore=$before
        $script:Et21SnapshotProvider={ $calls.count++;if($calls.count -eq 1){return $stableBefore};$after=[ordered]@{exists=$true;files=[ordered]@{}};foreach($key in $stableBefore.files.Keys){$after.files[$key]=$stableBefore.files[$key]};$after.files['5576.lock']=@{sha256='unexpected-mutation'};$after }.GetNewClosure()
        try{$parent=Join-Path $temp 'evidence-nonselected-mutation';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL' -or $report.emulator_launches -ne 1){throw "Unexpected nonselected mutation reached success: result=$($report.result) errors=$($report.errors -join '; ') calls=$($calls.count)"}}
        finally{$script:Et21SnapshotProvider=$old}
    }
    foreach($fault in @('nonquiescent-job','unrelated-process-dead')) {
        Assert-ET21Test "full executor rejects $fault after stop" {
            $old=$global:Et21TestRuntimeObserver;$global:Et21ObserverFault=$fault
            $global:Et21TestRuntimeObserver={param($phase,$context) if($phase -ceq 'poststop'){$x=$global:Et21SyntheticPostflight | Select-Object *;if($global:Et21ObserverFault -ceq 'nonquiescent-job'){$x.job_active_processes=1}else{$x.unrelated_process_survived=$false};$x}else{switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$global:Et21SyntheticRuntime};'negative-control'{$global:Et21SyntheticNegativeControl}}}}
            try{$parent=Join-Path $temp "evidence-$fault";[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL'){throw "Unsafe postcondition accepted: $($report.result)"}}finally{$global:Et21TestRuntimeObserver=$old;$global:Et21ObserverFault=$null}
        }
    }

    $before.files['5574.lock'].sha256 = 'a'*64
    $denied = [pscustomobject]@{ mode='AuthorizedRetiredPair';approved=$false;authorization_id='';console_port=5574;adb_port=5575;expected_record_sha256='hash-a';expected_file_identity=[pscustomobject]@{volume=1} }
    Assert-ET21Test 'unauthorized pair refused' { Assert-ET21Throws { Assert-ET21PairAuthority $denied $before '5574.lock' } 'requires explicit approval' }
    $approved = [pscustomobject]@{ mode='AuthorizedRetiredPair';approved=$true;authorization_id='synthetic-approval';console_port=5574;adb_port=5575;expected_record_sha256=('0'*64);expected_file_identity=[pscustomobject]@{volume=1};expected_avd_name='ControlAvd';expected_avd_path=(Join-Path $temp 'ControlAvd.avd') }
    Assert-ET21Test 'reservation identity mismatch refused' { Assert-ET21Throws { Assert-ET21PairAuthority $approved $before '5574.lock' } 'identity/hash mismatch' }
    $alternateRecord = [pscustomobject]@{schema_version=1;state='SAFE_ABORT';port=5576;serial='emulator-5576';avd=$null;windows_job=$null}
    $alternate = [ordered]@{ files=[ordered]@{} }; foreach($key in $before.files.Keys){$alternate.files[$key]=$before.files[$key]}; $alternate.files['5576.lock']=@{sha256=('b'*64);file_identity='{"volume":1}';record=$alternateRecord}
    $alternateAuthority = [pscustomobject]@{mode='AuthorizedSelectedPair';approved=$true;authorization_id='synthetic-alternate';console_port=5576;adb_port=5577;permitted_initial_states=@('SAFE_ABORT');expected_record_sha256=('b'*64);expected_file_identity=[pscustomobject]@{volume=1};expected_avd_name='ControlAvd';expected_avd_path=$pairRecord.avd.path}
    Assert-ET21Test 'explicit alternate SAFE_ABORT authority accepted and quarantine refused' { Assert-ET21PairAuthority $alternateAuthority $alternate '5576.lock'; $alternateRecord.state='QUARANTINED'; Assert-ET21Throws { Assert-ET21PairAuthority $alternateAuthority $alternate '5576.lock' } 'authorized SAFE_ABORT' }
    $alternateRecord.state='SAFE_ABORT'
    $unknownInventory = ConvertFrom-Json $global:Et21SyntheticInventoryJson
    $unknownInventory.data.reservations = @(@{console_port=5576;adb_port=5577;state='unknown';quarantined=$false;avd_name=$null;avd_path=$null})
    $unknownInventory.data.testlab_root=$auth.managed_root; $unknownInventory.data.avds=@(@{name='ControlAvd';origin='managed';state='stopped';api='37';ram_mb=4096;config_path=(Join-Path $syntheticAvdPath 'config.ini')}); $unknownInventory.data.testlab_avds=$unknownInventory.data.avds
    Assert-ET21Test 'fresh null SAFE_ABORT reconciles production unknown state' { $selected=Assert-ET21RetiredPairInventory $unknownInventory $alternateAuthority $auth.managed_root $alternate; if($selected.reservation.state -cne 'unknown' -or $selected.reservation.avd_name -ne $null){throw 'Fresh unknown SAFE_ABORT was not preserved as null-AVD evidence.'} }
    Assert-ET21Test 'unknown inventory rejects non-fresh raw metadata' { $bad=$alternateRecord|Select-Object *;$bad.avd=[pscustomobject]@{name='Historical';path=$pairRecord.avd.path};$badSnapshot=[ordered]@{files=[ordered]@{'5576.lock'=@{record=$bad}}};Assert-ET21Throws { Assert-ET21RetiredPairInventory $unknownInventory $alternateAuthority $auth.managed_root $badSnapshot } 'fresh SAFE_ABORT' }
    Assert-ET21Test 'unknown inventory rejects missing raw proof' { $missing=[ordered]@{files=[ordered]@{}};Assert-ET21Throws { Assert-ET21RetiredPairInventory $unknownInventory $alternateAuthority $auth.managed_root $missing } 'fresh SAFE_ABORT' }

    $wrongJob = [pscustomobject]@{ok=$true;generation='generation-b';pid=41;creation_ticks='900';job_member=$true}
    Assert-ET21Test 'wrong Job identity refused' { Assert-ET21Throws { Assert-ET21JobIdentity $wrongJob 'generation-a' 41 900 } 'Wrong Job/process identity' }
    $after = [ordered]@{ files=[ordered]@{} }; foreach($key in $before.files.Keys){$after.files[$key]=$before.files[$key]}; $after.files['5574.lock']=@{sha256='mutated-selected'}; $after.files['5576.lock']=@{sha256='unexpected-change'}
    Assert-ET21Test 'unexpected reservation change refused' { Assert-ET21Throws { Assert-ET21ReservationUnchanged $before $after '5574.lock' } 'Unexpected reservation change' }
    $after = [ordered]@{ files=[ordered]@{} }; foreach($key in $before.files.Keys){$after.files[$key]=$before.files[$key]}; $after.files['5574.lock']=@{sha256='mutated-selected'}; $after.files['5576.lock']=@{sha256='unexpected-change'}
    $added = [ordered]@{ files=[ordered]@{} }; foreach($key in $before.files.Keys){$added.files[$key]=$before.files[$key]}; $added.files['unexpected.lock']=@{sha256='unexpected-addition'}
    Assert-ET21Test 'unexpected reservation addition refused' { Assert-ET21Throws { Assert-ET21ReservationUnchanged $before $added '' } 'file-set change' }

    $running = [pscustomobject]@{ok=$true;pid=41;creation_ticks='900';state='running'}
    $terminated = [pscustomobject]@{ok=$true;pid=41;creation_ticks='900';state='exited'}
    if ((Get-ET21PostStopProcessState $running 41 900) -ne 'running_after_stop') { throw 'Running helper after stop was accepted.' }
    Write-Output 'PASS running helper after stop detected'
    if ((Get-ET21PostStopProcessState $terminated 41 900) -ne 'terminated') { throw 'Terminated process object was not preserved as terminated.' }
    Write-Output 'PASS already-terminated process object classified'
    $absent = [pscustomobject]@{ok=$true;pid=41;creation_ticks=0;state='absent'}
    if ((Get-ET21PostStopProcessState $absent 41 900) -ne 'terminated') { throw 'Absent process was not accepted as stopped.' }
    Write-Output 'PASS absent process classified'
    $reused = [pscustomobject]@{ok=$true;pid=41;creation_ticks=901;state='running'}
    if ((Get-ET21PostStopProcessState $reused 41 900) -ne 'terminated') { throw 'Reused PID was not separated from the captured process.' }
    Write-Output 'PASS reused PID classified'
    $observationError = [pscustomobject]@{ok=$false;pid=41;creation_ticks=0;state=$null}
    if ((Get-ET21PostStopProcessState $observationError 41 900) -ne 'observation_error') { throw 'Native observation failure was accepted.' }
    Write-Output 'PASS native observation failure rejected'
    if ((Get-ET21PostStopProcessState $running 41 900) -ne 'running_after_stop') { throw 'Exact running process was accepted as stopped.' }
    Write-Output 'PASS exact process still running rejected'
    $capturedProcesses = @(@{pid=41;creation_ticks=900;job_member=$true},@{pid=42;creation_ticks=901;job_member=$true})
    $proof = Get-ET21OwnedProcessStopProof $capturedProcesses 'generation-a' { param($processId,$generation,$ticks) [pscustomobject]@{ok=$true;pid=$processId;generation=$generation;creation_ticks=$ticks;state='exited'} }
    if (-not $proof.verified -or $proof.count -ne 2) { throw 'Every captured owned process was not checked.' }
    Assert-ET21Throws { Get-ET21OwnedProcessStopProof $capturedProcesses 'generation-a' { param($processId,$generation,$ticks) [pscustomobject]@{ok=$true;pid=$processId;generation=$generation;creation_ticks=$ticks;state=$(if($processId -eq 42){'running'}else{'exited'})} } } 'remains active'
    Assert-ET21Throws { Get-ET21OwnedProcessStopProof @(@{pid=41;creation_ticks=900;job_member=$false}) 'generation-a' { param($processId,$generation,$ticks) $terminated } } 'Job membership'
    Write-Output 'PASS every captured owned process verified after stop'
    $jobBefore = [pscustomobject]@{ok=$true;generation='generation-a';pid=41;creation_ticks='900';job_member=$true}
    $jobAfter = [pscustomobject]@{ok=$true;pid=41;creation_ticks='900';state='exited';active_processes=0}
    $stopProof = Assert-ET21HelperStopProof $jobBefore $jobAfter ([DateTime]::UtcNow) ([DateTime]::UtcNow) $true $true
    if ($stopProof.post_stop_job_active_processes -ne 0) { throw 'Post-stop helper accounting was not recorded.' }
    Write-Output 'PASS ET-20 helper stop evidence fields validated'

    Assert-ET21Test 'exhausted launch budget blocks attempt' { Assert-ET21Throws { Add-ET21LaunchAttempt (Join-Path $temp 'budget.jsonl') 'synthetic' 0 } 'budget is exhausted' }
    Assert-ET21Test 'interrupted durable launch counter consumes its one attempt' {
        $counter=Join-Path $temp 'recovery.jsonl';Add-ET21LaunchAttempt $counter 'ET4_CONTROL_START_STOP' 1
        Assert-ET21Throws { Add-ET21LaunchAttempt $counter 'ET4_CONTROL_START_STOP' 1 } 'budget is exhausted'
        if((Get-Content -LiteralPath $counter).Count -ne 1){throw 'Interrupted recovery duplicated a durable launch attempt.'}
    }
    Assert-ET21Test 'partial durable launch counter fails closed' {
        $counter=Join-Path $temp 'partial-counter.jsonl';[IO.File]::WriteAllText($counter,'{"schema":1,"scenario":"ET4_CONTROL_START_STOP","attempt":1')
        Assert-ET21Throws { Add-ET21LaunchAttempt $counter 'ET4_CONTROL_START_STOP' 1 } 'JSON'
    }
    Assert-ET21Test 'namespace observer distinguishes missing and valid empty' {
        $missing=Get-ET21ReservationSnapshot (Join-Path $temp 'missing-namespace')
        $emptyPath=Join-Path $temp 'empty-namespace';[IO.Directory]::CreateDirectory($emptyPath)|Out-Null;$empty=Get-ET21ReservationSnapshot $emptyPath
        if($missing.status -cne 'missing' -or $empty.status -cne 'valid_empty'){throw "Namespace classifications wrong: $($missing.status), $($empty.status)"}
    }
    Assert-ET21Test 'namespace observer distinguishes malformed registered authority' {
        $badPath=Join-Path $temp 'malformed-namespace';[IO.Directory]::CreateDirectory($badPath)|Out-Null;[IO.File]::WriteAllText((Join-Path $badPath 'manifest.json'),'{')
        $bad=Get-ET21ReservationSnapshot $badPath
        if($bad.status -cne 'rejected_malformed' -or -not $bad.observer_error){throw 'Malformed registered authority was not distinguished.'}
    }

    Assert-ET21Test 'timed-out lifecycle child uses exact authenticated cleanup and preserves timeout' {
        $log=Join-Path $temp 'timeout-success.log';$childPath=Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $script:Et21TimeoutHandler={param($evidence)$process=Get-Process -Id ([int]$evidence.pid) -ErrorAction Stop;if($process.StartTime.ToUniversalTime().ToFileTimeUtc() -ne [long]$evidence.creation_ticks){return 'identity_mismatch'};$process.Kill();$process.WaitForExit();'verified_terminated'}.GetNewClosure()
        try{Assert-ET21Throws { Invoke-ET21Native $childPath @('-NoProfile','-Command','Start-Sleep -Seconds 30') $log 1 $temp @{} -Lifecycle } 'Command timed out'}finally{$script:Et21TimeoutHandler=$null}
        $evidence=Get-Content -LiteralPath $log -Raw | ConvertFrom-Json
        if($evidence.primary_error -cne 'command timed out' -or $evidence.cleanup -cne 'verified_terminated' -or $evidence.process_state -notin @('exited','absent','reused')){throw 'Timeout cleanup or primary-error evidence was incomplete.'}
    }
    Assert-ET21Test 'timed-out lifecycle without cleanup authority remains unresolved' {
        $log=Join-Path $temp 'timeout-unresolved.log';$global:Et21TimeoutEvidenceRoot=$temp;$global:Et21SyntheticCliRunner=New-ET21SyntheticCommandRunner ''; $cleanupFunction=(Get-Command Invoke-ET21AuthenticatedTimeoutCleanup -CommandType Function).ScriptBlock; $childIdentity=[pscustomobject]@{pid=0;creation_ticks=0}
        $script:Et21TimeoutHandler={param($evidence)$childIdentity.pid=$evidence.pid;$childIdentity.creation_ticks=$evidence.creation_ticks;$syntheticStart=[ordered]@{timeout_seconds=$evidence.timeout_seconds;pid=$evidence.pid;creation_ticks=$evidence.creation_ticks;file=$evidence.file;arguments=@('start','ControlAvd');lifecycle=$true;primary_error=$evidence.primary_error};& $cleanupFunction $syntheticStart 'C:\synthetic\emutrim.exe' $global:Et21TimeoutEvidenceRoot $global:Et21TimeoutEvidenceRoot $global:Et21SyntheticCliRunner $null}.GetNewClosure()
        try {
            Assert-ET21Throws { Invoke-ET21Native (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') @('-NoProfile','-Command','Start-Sleep -Seconds 30') $log 1 $temp @{} -Lifecycle } 'cleanup was not proven'
            $evidence=Get-Content -LiteralPath $log -Raw | ConvertFrom-Json
            if($evidence.primary_error -cne 'command timed out' -or $evidence.cleanup -cne 'unresolved' -or $evidence.process_state -cne 'running'){throw 'Unresolved timeout diagnostic did not preserve the still-running exact child.'}
            $cleanup=Get-Content -LiteralPath (Join-Path $temp 'timed-out-start-cleanup.json') -Raw | ConvertFrom-Json
            if($cleanup.result -ne 'unresolved' -or $cleanup.authenticated_stop -ne $null -or $cleanup.error -notmatch 'no serial stop was issued'){throw 'Production timeout cleanup did not fail closed without attempt-correlated Job identity.'}
        } finally {
            $script:Et21TimeoutHandler=$null
            $global:Et21TimeoutEvidenceRoot=$null;$global:Et21SyntheticCliRunner=$null
            if($childIdentity.pid){$child=Get-Process -Id ([int]$childIdentity.pid) -ErrorAction SilentlyContinue;if($child -and $child.StartTime.ToUniversalTime().ToFileTimeUtc() -eq [long]$childIdentity.creation_ticks){$child.Kill();$child.WaitForExit()}}
        }
    }
    $scenarios = @(
        [pscustomobject]@{id='first';dependencies=@();launches=0},
        [pscustomobject]@{id='later';dependencies=@();launches=0}
    )
    $called = [Collections.Generic.List[string]]::new()
    $results = Invoke-ET21ScenarioPlan $scenarios @('first','later') 0 0 { param($scenario) $called.Add($scenario.id); return $false } (Join-Path $temp 'launches.jsonl')
    if ($called.Count -ne 1 -or $results[1].status -ne 'blocked_after_failure') { throw 'A failed scenario did not block later execution.' }
    Write-Output 'PASS failed scenario blocks later scenarios'
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force
}

if ($script:failures.Count -gt 0) { $script:failures | Write-Error; exit 1 }
Write-Output 'ET21_SYNTHETIC_TESTS_PASS'
