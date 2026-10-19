$ErrorActionPreference = 'Stop'

function Get-FunctionText([string] $Path, [string] $Name) {
    $tokens = $null; $errors = $null
    $ast = [System.Management.Automation.Language.Parser]::ParseFile((Resolve-Path -LiteralPath $Path), [ref]$tokens, [ref]$errors)
    if ($errors.Count) { throw "Could not parse $Path" }
    $node = $ast.Find({ param($item) $item -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $item.Name -eq $Name }, $true)
    if (-not $node) { throw "Function not found: $Name" }
    return $node.Extent.Text
}

function Invoke-Isolated([string] $Definitions, [string] $Test) {
    $runspace = [RunspaceFactory]::CreateRunspace(); $runspace.Open()
    try {
        $pipeline = [PowerShell]::Create(); $pipeline.Runspace = $runspace
        [void]$pipeline.AddScript($Definitions + "`r`n" + $Test)
        $async = $pipeline.BeginInvoke()
        if (-not $async.AsyncWaitHandle.WaitOne(30000)) { throw 'Isolated negative test timed out.' }
        $output = $pipeline.EndInvoke($async)
        if ($pipeline.HadErrors) { throw (($pipeline.Streams.Error | Out-String).Trim()) }
        return @($output)
    } finally { if ($pipeline) { $pipeline.Dispose() }; $runspace.Dispose() }
}

$et21Path = Join-Path $PSScriptRoot '..\tools\et21-windows-packaged-acceptance.ps1'
$et22Path = Join-Path $PSScriptRoot '..\tools\et22-windows-runtime-acceptance.ps1'
$et21Definitions = (Get-FunctionText $et21Path 'Invoke-ET21NativeObserver') + "`r`n" + (Get-FunctionText $et21Path 'Test-ET21PairLockState')
$et22Definitions = (Get-FunctionText $et22Path 'Invoke-NativeJobProbe') + "`r`n" + (Get-FunctionText $et22Path 'Assert-PairLockAvailable')

$et21Test = @'
$script:Et21NativeObserverPath = Join-Path ([IO.Path]::GetTempPath()) ('negative-' + [guid]::NewGuid().ToString('N') + '.exe'); [IO.File]::WriteAllText($script:Et21NativeObserverPath,'fixture')
$script:Et21ObserverEvidenceRoot = [IO.Path]::GetTempPath(); $script:Et21ObserverSequence = 0; $script:case = ''
function Invoke-ET21Native { param($File,$Arguments,$Log,$Timeout) switch($script:case) {
    'valid-free' { [pscustomobject]@{ExitCode=0;Output='{"ok":true,"locked":false}';Error=''} }
    'valid-held' { [pscustomobject]@{ExitCode=0;Output='{"ok":true,"locked":true}';Error=''} }
    'ok-false' { [pscustomobject]@{ExitCode=0;Output='{"ok":false,"locked":false}';Error=''} }
    'missing-ok' { [pscustomobject]@{ExitCode=0;Output='{"locked":false}';Error=''} }
    'number-ok' { [pscustomobject]@{ExitCode=0;Output='{"ok":1,"locked":false}';Error=''} }
    'string-ok' { [pscustomobject]@{ExitCode=0;Output='{"ok":"true","locked":false}';Error=''} }
    'missing-locked' { [pscustomobject]@{ExitCode=0;Output='{"ok":true}';Error=''} }
    'bad-locked' { [pscustomobject]@{ExitCode=0;Output='{"ok":true,"locked":"false"}';Error=''} }
    'null-locked' { [pscustomobject]@{ExitCode=0;Output='{"ok":true,"locked":null}';Error=''} }
    'malformed' { [pscustomobject]@{ExitCode=0;Output='{bad';Error=''} }
    'empty' { [pscustomobject]@{ExitCode=0;Output='';Error=''} }
    'multiple' { [pscustomobject]@{ExitCode=0;Output="{`"ok`":true,`"locked`":false}`n{`"ok`":true,`"locked`":false}";Error=''} }
    'nonzero' { [pscustomobject]@{ExitCode=7;Output='';Error='failure'} }
    'timeout' { throw 'synthetic timeout' }
} }
function AssertThrows([scriptblock]$Action,[string]$Label='case') { $failed=$false; try { & $Action } catch { $failed=$true }; if(-not $failed){throw "$Label expected rejection"} }
$accepted = @('valid-free','valid-held','missing-locked','bad-locked','null-locked'); foreach($case in $accepted){$script:case=$case;$observation=Invoke-ET21NativeObserver @('pair-lock','fixture');if($case -eq 'valid-free' -and $observation.locked){throw 'free observation was not accepted correctly'};if($case -eq 'valid-held' -and (Test-ET21PairLockState $observation $false)){throw 'held observation reached availability gate'};if($case -in @('missing-locked','bad-locked','null-locked') -and (Test-ET21PairLockState $observation $false)){throw "$case reached availability gate"}}
foreach($case in @('ok-false','missing-ok','number-ok','string-ok','malformed','empty','multiple','nonzero','timeout')){$script:case=$case;AssertThrows { Invoke-ET21NativeObserver @('pair-lock','fixture') } $case}
$script:Et21NativeObserverPath = $null; AssertThrows { Invoke-ET21NativeObserver @('pair-lock','fixture') } 'uninitialized'
foreach($value in @([pscustomobject]@{ok=$true;locked=$false},[pscustomobject]@{ok=$true;locked=$true})) { if(-not (Test-ET21PairLockState $value $value.locked)){throw 'valid pair-lock decision rejected'} }
foreach($value in @([pscustomobject]@{ok=$false;locked=$false},[pscustomobject]@{ok='true';locked=$false},[pscustomobject]@{ok=$true;locked=0},[pscustomobject]@{ok=$true;locked=$null})) { if(Test-ET21PairLockState $value $false){throw 'malformed pair-lock decision accepted'} }
Write-Output 'PASS ET21 negative consumer cases'
'@

$et22Test = @'
$script:probeExecutablePath = 'synthetic-observer.exe'; $script:case = ''
function Invoke-NativeCaptured { param($File,$Arguments) switch($script:case) {
    'valid-free' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":false}')} }
    'valid-held' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":true}')} }
    'ok-false' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":false,"locked":false}')} }
    'missing-ok' { [pscustomobject]@{ExitCode=0;Output=@('{"locked":false}')} }
    'number-ok' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":1,"locked":false}')} }
    'string-ok' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":"true","locked":false}')} }
    'missing-locked' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true}')} }
    'bad-locked' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":"false"}')} }
    'zero-locked' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":0}')} }
    'one-locked' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":1}')} }
    'null-locked' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":null}')} }
    'malformed' { [pscustomobject]@{ExitCode=0;Output=@('{bad')} }
    'empty' { [pscustomobject]@{ExitCode=0;Output=@()} }
    'multiple' { [pscustomobject]@{ExitCode=0;Output=@('{"ok":true,"locked":false}','{"ok":true,"locked":false}')} }
    'nonzero' { [pscustomobject]@{ExitCode=7;Output=@('')} }
    'start-failure' { throw 'synthetic start failure' }
    'timeout' { throw 'synthetic timeout' }
} }
function AssertThrows([scriptblock]$Action,[string]$Label='case') { $failed=$false; try { & $Action } catch { $failed=$true }; if(-not $failed){throw "$Label expected rejection"} }
$script:case='valid-free'; if(-not (Assert-PairLockAvailable 5574 'fixture').ok){throw 'free observation was not accepted'}
$script:case='valid-held'; AssertThrows { Assert-PairLockAvailable 5574 'fixture' } 'valid-held'
foreach($case in @('ok-false','missing-ok','number-ok','string-ok','missing-locked','bad-locked','zero-locked','one-locked','null-locked','malformed','empty','multiple','nonzero','start-failure','timeout')){$script:case=$case;AssertThrows { Assert-PairLockAvailable 5574 'fixture' } $case}
Write-Output 'PASS ET22 negative consumer cases'
'@

Invoke-Isolated $et21Definitions $et21Test
Invoke-Isolated $et22Definitions $et22Test
Write-Output 'PAIR_LOCK_NEGATIVE_TESTS_PASS'
