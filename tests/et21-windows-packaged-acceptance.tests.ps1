$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\tools\et21-windows-packaged-acceptance.ps1')
Add-Type -AssemblyName System.IO.Compression.FileSystem

function New-ET21SyntheticCommandRunner([string] $Fault) {
    return {
        param($file,$arguments,$log,$timeout,$environment,$lifecycle)
        $output=''; $exit=0
        if ($arguments[0] -ceq '--version') { $output='emutrim 0.7.0' }
        elseif ($arguments[0] -ceq '-version') { $output='Android Emulator 37.2.12.0 build 16428233' }
        elseif ($arguments[0] -ceq '-accel-check') { $output='WHPX is usable' }
        elseif ($arguments[0] -ceq 'version') { $output='Android Debug Bridge version 1.0.41' }
        elseif ($arguments[0] -ceq 'devices') { $output='List of devices attached' }
        elseif ($arguments[0] -ceq 'doctor') { $output=@{ok=$true;data=@{failures=0;checks=@(@{name='avd_config';status='ok'},@{name='system_image';status='ok'},@{name='image';status='ok'},@{name='ram';status='ok';message='RAM: 4096 MB compatible'})}} | ConvertTo-Json -Compress -Depth 6 }
        elseif ($arguments[0] -ceq 'start' -and $Fault -ceq 'start-timeout') { throw 'Command timed out; synthetic unresolved child identity preserved.' }
        elseif ($arguments[0] -ceq 'start' -and $Fault -ceq 'start-failure') { $exit=7; $output='synthetic start failure' }
        elseif ($arguments[0] -ceq 'status') { $output=@{ok=($Fault -cne 'status-failure');data=@{serial='emulator-5574';identity='emulator';boot_complete=$true}} | ConvertTo-Json -Compress; if($Fault -ceq 'status-failure'){$exit=9} }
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

$validEntries = @('emutrim.exe','LICENSE','README.md','THIRD_PARTY_NOTICES.md')
Assert-ET21Test 'managed root parses labeled one-line output' {
    $root = Get-ET21ManagedRootFromOutput 'root C:\Users\Example User\.emutrim-testlab managed C:\Users\Example User\.emutrim-testlab\managed sdk C:\Users\Example User\.emutrim-testlab\managed\sdk'
    if ($root -cne 'C:\Users\Example User\.emutrim-testlab') { throw "Unexpected managed root: $root" }
}
Assert-ET21Test 'package integrity exact four entries' { Test-ET21ArchiveEntries $validEntries }
Assert-ET21Test 'archive traversal refused' { Assert-ET21Throws { Test-ET21ArchiveEntries @('emutrim.exe','../escape','LICENSE','THIRD_PARTY_NOTICES.md') } 'Unsafe package entry' }
    Assert-ET21Test 'archive duplicate refused' { Assert-ET21Throws { Test-ET21ArchiveEntries @('emutrim.exe','emutrim.exe','LICENSE','THIRD_PARTY_NOTICES.md') } 'Duplicate' }
    Assert-ET21Test 'archive case alias refused' { Assert-ET21Throws { Test-ET21ArchiveEntries @('emutrim.exe','LICENSE','README.md','third_party_notices.md') } 'exactly' }

$temp = Join-Path ([IO.Path]::GetTempPath()) "et21-synthetic-$([guid]::NewGuid().ToString('N'))"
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

    $baseline = [pscustomobject]@{ emulator_version='37.2.12.0'; build='16428233'; executable_sha256='653dfa9797ea524723c3eef98fd532776de9a056a1de2ef389dce782ab92037d'; executable_path='C:\Users\Ivan\.emutrim-testlab\managed\sdk\emulator\emulator.exe'; managed_sdk_path='C:\Users\Ivan\.emutrim-testlab\managed\sdk' }
    $auth = [pscustomobject]@{ approved=$true; authorization_id='synthetic-owner-authorization'; owner_authorization_id='owner-approved-2026-10-08-emulator-37.2.12-control'; owner_authorization_scope='provisional-only'; owner_approved_scenarios=@('ET4_CONTROL_START_STOP'); owner_launch_budget=1; baseline_identity=$baseline; scenarios=@('ET4_CONTROL_START_STOP'); launch_count=1; managed_root=(Join-Path $temp 'managed') }
    $plan = [pscustomobject]@{ baseline_identity=$baseline; max_launch_count=1; scenarios=@([pscustomobject]@{id='ET4_CONTROL_START_STOP';launches=1;dependencies=@()}) }
    $auth | Add-Member -NotePropertyName source_sha -NotePropertyValue ((git -C $script:Et21RepoRoot rev-parse HEAD).Trim())
    $plan | Add-Member -NotePropertyName source_sha -NotePropertyValue ((git -C $script:Et21RepoRoot rev-parse HEAD).Trim())
    Assert-ET21Test 'exact CONTROL authorization and plan accepted' { Assert-ET21ControlPlan $plan $auth }
    Assert-ET21Test 'approved 37.2.12 baseline accepted' { Assert-ET21Baseline $baseline }
    Assert-ET21Test 'arbitrary executable hash rejected' { $bad=$baseline | Select-Object *; $bad.executable_sha256='0'*64; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong build rejected' { $bad=$baseline | Select-Object *; $bad.build='16416033'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong version rejected' { $bad=$baseline | Select-Object *; $bad.emulator_version='37.2.11.0'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong executable path rejected' { $bad=$baseline | Select-Object *; $bad.executable_path='C:\synthetic\emulator.exe'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'wrong managed SDK identity rejected' { $bad=$baseline | Select-Object *; $bad.managed_sdk_path='C:\synthetic\sdk'; Assert-ET21Throws { Assert-ET21Baseline $bad } 'baseline' }
    Assert-ET21Test 'caller supplied arbitrary owner approval rejected' { $bad=$auth | Select-Object *; $bad.owner_authorization_id='caller-invented-approval'; Assert-ET21Throws { Assert-ET21ControlPlan $plan $bad } 'Owner authorization' }
    $avdRoot='C:\synthetic\.emutrim-testlab';$avdPath=Join-Path $avdRoot 'managed\avd\ControlAvd.avd'
    $avdAuthority=[pscustomobject]@{expected_avd_name='ControlAvd';expected_avd_path=$avdPath}
    $avdInventory=[pscustomobject]@{data=[pscustomobject]@{testlab_root=$avdRoot;testlab_avds=@([pscustomobject]@{name='ControlAvd';origin='managed';state='unknown';config_path=(Join-Path $avdPath 'config.ini')})}}
    Assert-ET21Test 'exact managed-root AVD identity accepted despite unknown inventory state' { $selected=Assert-ET21ManagedControlAvd $avdInventory $avdAuthority $avdRoot; if($selected.name -cne 'ControlAvd'){throw 'Wrong managed AVD selected.'} }
    Assert-ET21Test 'wrong managed-root AVD identity rejected' { $bad=$avdInventory|Select-Object *;$bad.data=[pscustomobject]@{testlab_root='C:\synthetic\other';testlab_avds=$avdInventory.data.testlab_avds};Assert-ET21Throws { Assert-ET21ManagedControlAvd $bad $avdAuthority $avdRoot } 'managed root' }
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
    $global:Et21TestRuntimeObserver = { param($phase,$context) switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$global:Et21SyntheticRuntime};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPostflight};default{throw "unexpected observer phase: $phase"}} }
    Assert-ET21Test 'full CONTROL executor rejects package substitution before commands' {
        $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" ('0'*64) (Join-Path $temp 'evidence-substitution')
        if($report.emulator_launches -ne 0 -or $report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH'){throw 'Substituted package entered executor.'}
    }
    Assert-ET21Test 'full CONTROL executor follows synthetic start/status/stop proof flow' {
        $evidenceParent=Join-Path $temp 'evidence-pass';[IO.Directory]::CreateDirectory($evidenceParent)|Out-Null
        $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $evidenceParent
        if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_PASS' -or $report.emulator_launches -ne 1 -or $report.scenario.commands.Count -lt 10 -or @($report.scenario.commands | Where-Object { $_.arguments -contains 'start' }).Count -ne 1){throw "Synthetic executor incomplete or command evidence missing: $($report.result) count=$($report.scenario.commands.Count) startCount=$(@($report.scenario.commands | Where-Object { $_.arguments -contains 'start' }).Count) errors=$($report.errors -join "; ")"}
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
    Assert-ET21Test 'full executor refuses an unauthorized SDK Emulator substitution' {
        $runtimeEmulator=Join-Path $auth.managed_root 'managed\sdk\emulator\emulator.exe';$original=[IO.File]::ReadAllBytes($runtimeEmulator)
        try{[IO.File]::WriteAllText($runtimeEmulator,'different emulator build');$parent=Join-Path $temp 'evidence-sdk-substitution';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'CONTROL_RUNTIME_BLOCKED_BEFORE_LAUNCH' -or $report.emulator_launches -ne 0){throw 'Unauthorized SDK Emulator substitution reached start.'}}
        finally{[IO.File]::WriteAllBytes($runtimeEmulator,$original)}
    }

    foreach($fault in @('start-failure','start-timeout','status-failure','stop-failure')) {
        Assert-ET21Test "full executor fails closed on $fault" {
            $script:Et21CommandRunner=New-ET21SyntheticCommandRunner $fault
            $parent=Join-Path $temp "evidence-$fault"; [IO.Directory]::CreateDirectory($parent)|Out-Null
            $report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent
            if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL' -or $report.emulator_launches -ne 1){throw "Expected post-launch failure: $($report.result), $($report.errors -join '; ')"}
            if($fault -in @('status-failure','stop-failure') -and -not $report.failure_cleanup.attempted){throw 'Failure cleanup did not attempt authenticated stop after exact runtime identity was observed.'}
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
        $old=$global:Et21TestRuntimeObserver;$oldRunner=$script:Et21CommandRunner;$baseRunner=New-ET21SyntheticCommandRunner '';$calls=[pscustomobject]@{stops=0};$script:Et21CommandRunner={param($file,$arguments,$log,$timeout,$environment,$lifecycle)if($arguments[0] -ceq 'stop'){$calls.stops++};& $baseRunner $file $arguments $log $timeout $environment $lifecycle}.GetNewClosure()
        $global:Et21TestRuntimeObserver={param($phase,$context) switch($phase){'prestart'{$global:Et21SyntheticPreflight};'started'{$script:Et21ControlRuntime=$global:Et21SyntheticRuntime;throw 'synthetic topology observer failure'};'negative-control'{$global:Et21SyntheticNegativeControl};'poststop'{$global:Et21SyntheticPostflight}}}
        try{$parent=Join-Path $temp 'evidence-started-observer-failure';[IO.Directory]::CreateDirectory($parent)|Out-Null;$report=Test-ET21AcceptanceControlFlow $plan $auth $packageZip "$packageZip.sha256" $exeHash $parent;if($report.result -ne 'ET21_SYNTHETIC_EXECUTOR_FAIL' -or $report.emulator_launches -ne 1 -or -not $report.failure_cleanup.attempted -or $report.failure_cleanup.exit_code -ne 0 -or $calls.stops -ne 1){throw "Observer failure cleanup incomplete: result=$($report.result), cleanup=$($report.failure_cleanup | ConvertTo-Json -Compress -Depth 5), stopCount=$($calls.stops)"}}
        finally{$global:Et21TestRuntimeObserver=$old;$script:Et21CommandRunner=$oldRunner}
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
