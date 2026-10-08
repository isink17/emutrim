$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '..\tools\et21-windows-packaged-acceptance.ps1')

$script:failures = [Collections.Generic.List[string]]::new()
function Assert-ET21Test([string] $Name, [scriptblock] $Body) {
    try { & $Body; Write-Output "PASS $Name" } catch { $script:failures.Add("$Name : $($_.Exception.Message)"); Write-Output "FAIL $Name : $($_.Exception.Message)" }
}
function Assert-ET21Throws([scriptblock] $Body, [string] $Expected) {
    try { & $Body } catch { if ($_.Exception.Message -match $Expected) { return }; throw }
    throw "Expected failure containing: $Expected"
}

$validEntries = @('emutrim.exe','LICENSE','README.md','THIRD_PARTY_NOTICES.md')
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

    $before = [ordered]@{ exists=$true; files=@{ '5574.lock'=@{sha256='hash-a';file_identity='{"volume":1}'}; '5576.lock'=@{sha256='hash-b';file_identity='{"volume":2}'} } }
    $denied = [pscustomobject]@{ mode='AuthorizedRetiredPair';approved=$false;authorization_id='';console_port=5574;adb_port=5575;expected_record_sha256='hash-a';expected_file_identity=[pscustomobject]@{volume=1} }
    Assert-ET21Test 'unauthorized pair refused' { Assert-ET21Throws { Assert-ET21PairAuthority $denied $before '5574.lock' } 'requires explicit approval' }
    $approved = [pscustomobject]@{ mode='AuthorizedRetiredPair';approved=$true;authorization_id='synthetic-approval';console_port=5574;adb_port=5575;expected_record_sha256='wrong';expected_file_identity=[pscustomobject]@{volume=1} }
    Assert-ET21Test 'reservation identity mismatch refused' { Assert-ET21Throws { Assert-ET21PairAuthority $approved $before '5574.lock' } 'identity/hash mismatch' }

    $wrongJob = [pscustomobject]@{ok=$true;generation='generation-b';pid=41;creation_ticks='900';job_member=$true}
    Assert-ET21Test 'wrong Job identity refused' { Assert-ET21Throws { Assert-ET21JobIdentity $wrongJob 'generation-a' 41 900 } 'Wrong Job/process identity' }
    $after = [ordered]@{ files=@{ '5574.lock'=@{sha256='mutated-selected'}; '5576.lock'=@{sha256='unexpected-change'} } }
    Assert-ET21Test 'unexpected reservation change refused' { Assert-ET21Throws { Assert-ET21ReservationUnchanged $before $after '5574.lock' } 'Unexpected reservation change' }
    $added = [ordered]@{ files=@{ '5574.lock'=@{sha256='hash-a';file_identity='{"volume":1}'}; '5576.lock'=@{sha256='hash-b';file_identity='{"volume":2}'}; '5580.lock'=@{sha256='new'} } }
    Assert-ET21Test 'unexpected reservation addition refused' { Assert-ET21Throws { Assert-ET21ReservationUnchanged $before $added '' } 'file-set change' }

    $running = [pscustomobject]@{ok=$true;pid=41;creation_ticks='900';state='running'}
    $terminated = [pscustomobject]@{ok=$true;pid=41;creation_ticks='900';state='exited'}
    if ((Get-ET21PostStopProcessState $running 41 900) -ne 'running_after_stop') { throw 'Running helper after stop was accepted.' }
    Write-Output 'PASS running helper after stop detected'
    if ((Get-ET21PostStopProcessState $terminated 41 900) -ne 'terminated') { throw 'Terminated process object was not preserved as terminated.' }
    Write-Output 'PASS already-terminated process object classified'
    $jobBefore = [pscustomobject]@{ok=$true;generation='generation-a';pid=41;creation_ticks='900';job_member=$true}
    $jobAfter = [pscustomobject]@{ok=$true;pid=41;creation_ticks='900';state='exited';active_processes=0}
    $stopProof = Assert-ET21HelperStopProof $jobBefore $jobAfter ([DateTime]::UtcNow) ([DateTime]::UtcNow) $true $true
    if ($stopProof.post_stop_job_active_processes -ne 0) { throw 'Post-stop helper accounting was not recorded.' }
    Write-Output 'PASS ET-20 helper stop evidence fields validated'

    Assert-ET21Test 'exhausted launch budget blocks attempt' { Assert-ET21Throws { Add-ET21LaunchAttempt (Join-Path $temp 'budget.jsonl') 'synthetic' 0 } 'budget is exhausted' }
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
