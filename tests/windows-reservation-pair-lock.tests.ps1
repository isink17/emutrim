$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..'))
$temp = Join-Path ([IO.Path]::GetTempPath()) ('emutrim-pair-lock-' + [guid]::NewGuid().ToString('N'))
[IO.Directory]::CreateDirectory($temp) | Out-Null
$children = [Collections.Generic.List[object]]::new()

function Invoke-Tool([string] $File, [string[]] $Arguments) {
    $psi = [Diagnostics.ProcessStartInfo]::new(); $psi.FileName = $File; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.Arguments = ($Arguments -join ' ')
    $p = [Diagnostics.Process]::new(); $p.StartInfo = $psi
    if (-not $p.Start()) { throw "Could not start $File" }
    $out = $p.StandardOutput.ReadToEndAsync(); $err = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit(30000)) { throw "$File timed out" }
    [pscustomobject]@{ Process=$p; ExitCode=$p.ExitCode; Output=$out.GetAwaiter().GetResult(); Error=$err.GetAwaiter().GetResult() }
}

function Convert-Arg([string] $Value) { '"' + $Value.Replace('"','\"') + '"' }

function Start-HeadlessProcess([string] $File, [string[]] $Arguments) {
    $psi = [Diagnostics.ProcessStartInfo]::new(); $psi.FileName = $File; $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $psi.Arguments = (@($Arguments | ForEach-Object { Convert-Arg ([string]$_) }) -join ' ')
    $process = [Diagnostics.Process]::new(); $process.StartInfo = $psi
    if (-not $process.Start()) { throw "Could not start headless process: $File" }
    [pscustomobject]@{ Process=$process; OutputTask=$process.StandardOutput.ReadToEndAsync(); ErrorTask=$process.StandardError.ReadToEndAsync() }
}

try {
    $cl = Get-Command cl.exe -ErrorAction Stop
    $sources = @(
        [pscustomobject]@{ Name='et21'; Path=(Join-Path $root 'tools\et21-windows-native-observer.c'); Text=$null },
        [pscustomobject]@{ Name='et22'; Path=(Join-Path $root 'tools\et22-windows-runtime-acceptance.ps1'); Text=$null }
    )
    $sources[0].Text = Get-Content -Raw -LiteralPath $sources[0].Path
    $embedded = Get-Content -Raw -LiteralPath $sources[1].Path
    $match = [regex]::Match($embedded, '(?s)\$source\s*=\s*@''\r?\n(?<c>.*?)\r?\n''@')
    if (-not $match.Success) { throw 'Could not extract ET-22 embedded observer source.' }
    $sources[1].Text = $match.Groups['c'].Value
    $fixture = Join-Path $temp 'fixture.lock'; [IO.File]::WriteAllBytes($fixture, [byte[]]::new(16386))
    $missing = Join-Path $temp 'missing.lock'
    $holderScriptPath = Join-Path $temp 'lock-holder.ps1'
    [IO.File]::WriteAllText($holderScriptPath, '$s=[IO.File]::Open($args[0],[IO.FileMode]::Open,[IO.FileAccess]::ReadWrite,[IO.FileShare]::ReadWrite);try{$s.Lock([int64]$args[1],1);[IO.File]::WriteAllText($args[2],"READY");while($true){Start-Sleep -Seconds 1}}finally{$s.Unlock([int64]$args[1],1);$s.Dispose()}', [Text.Encoding]::Unicode)
    foreach ($source in $sources) {
        $c = Join-Path $temp ($source.Name + '.c'); $obj = Join-Path $temp ($source.Name + '.obj'); $exe = Join-Path $temp ($source.Name + '.exe')
        [IO.File]::WriteAllText($c, $source.Text, [Text.Encoding]::ASCII)
        $compiled = Invoke-Tool $cl.Source @('/nologo','/TC','/W4','/WX','/O2','/MT',('/Fo:' + $obj),('/Fe:' + $exe),$c)
        if ($compiled.ExitCode -ne 0) { throw "$($source.Name) compile failed: $($compiled.Error)" }
        function Observe([string] $Path) {
            $r = Invoke-Tool $exe @('pair-lock',(Convert-Arg $Path)); if ($r.ExitCode -ne 0) { throw "$($source.Name) observer execution failed" }
            $lines = @($r.Output -split "`r?`n" | Where-Object { $_ }); if ($lines.Count -ne 1) { throw "$($source.Name) invalid output" }
            $o = $lines[0] | ConvertFrom-Json; if ($o.ok -isnot [bool] -or $o.locked -isnot [bool]) { throw "$($source.Name) invalid booleans" }; $o | Add-Member -NotePropertyName observer_pid -NotePropertyValue $r.Process.Id; return $o
        }
        $free = Observe $fixture
        $holderMarker = Join-Path $temp ($source.Name + '-holder.ready')
        $holder = Start-HeadlessProcess (Get-Command powershell.exe).Source @('-NoProfile','-File',$holderScriptPath,$fixture,'16384',$holderMarker)
        $children.Add($holder); $ready = $false
        for($i=0;$i -lt 60;$i++){ Start-Sleep -Milliseconds 50; if(Test-Path -LiteralPath $holderMarker){ $ready=$true; break } }
        if(-not $ready){ throw "$($source.Name) lock holder did not become ready" }
        $held = Observe $fixture
        $released = $null
        if(-not $holder.Process.HasExited){$holder.Process.Kill();$holder.Process.WaitForExit(5000)}; $holder.OutputTask.GetAwaiter().GetResult() | Out-Null; $holder.ErrorTask.GetAwaiter().GetResult() | Out-Null; $released = Observe $fixture
        $zeroMarker = Join-Path $temp ($source.Name + '-zero.ready'); $zeroHolder = Start-HeadlessProcess (Get-Command powershell.exe).Source @('-NoProfile','-File',$holderScriptPath,$fixture,'0',$zeroMarker)
        $children.Add($zeroHolder); $ready = $false; for($i=0;$i -lt 60;$i++){Start-Sleep -Milliseconds 50;if(Test-Path -LiteralPath $zeroMarker){$ready=$true;break}}; if(-not $ready){throw "$($source.Name) byte-zero holder did not become ready"}; $zero = Observe $fixture; if(-not $zeroHolder.Process.HasExited){$zeroHolder.Process.Kill();$zeroHolder.Process.WaitForExit(5000)}; $zeroHolder.OutputTask.GetAwaiter().GetResult() | Out-Null; $zeroHolder.ErrorTask.GetAwaiter().GetResult() | Out-Null
        $adjMarker = Join-Path $temp ($source.Name + '-adj.ready'); $adjHolder = Start-HeadlessProcess (Get-Command powershell.exe).Source @('-NoProfile','-File',$holderScriptPath,$fixture,'16385',$adjMarker)
        $children.Add($adjHolder); $ready = $false; for($i=0;$i -lt 60;$i++){Start-Sleep -Milliseconds 50;if(Test-Path -LiteralPath $adjMarker){$ready=$true;break}}; if(-not $ready){throw "$($source.Name) adjacent-byte holder did not become ready"}; $adjacent = Observe $fixture; if(-not $adjHolder.Process.HasExited){$adjHolder.Process.Kill();$adjHolder.Process.WaitForExit(5000)}; $adjHolder.OutputTask.GetAwaiter().GetResult() | Out-Null; $adjHolder.ErrorTask.GetAwaiter().GetResult() | Out-Null
        $missingResult = Invoke-Tool $exe @('pair-lock',(Convert-Arg $missing)); if ($missingResult.ExitCode -ne 0){throw "$($source.Name) missing fixture execution failed"}; $missingObservation=$missingResult.Output.Trim()|ConvertFrom-Json
        if($free.locked -or -not $held.locked -or $released.locked -or $zero.locked -or $adjacent.locked -or $missingObservation.ok){throw "$($source.Name) pair-lock assertions failed"}
        if($held.observer_pid -eq $holder.Process.Id){throw "$($source.Name) observer and lock holder PID unexpectedly matched"}
        Write-Output ("PASS {0}: free={1} held={2} released={3} byte0={4} byte16385={5} missing_ok={6} holder_pid={7} observer_pid={8}" -f $source.Name,$free.locked,$held.locked,$released.locked,$zero.locked,$adjacent.locked,$missingObservation.ok,$holder.Process.Id,$held.observer_pid)
    }
} finally {
    foreach($child in $children){ if($child -and $child.Process -and -not $child.Process.HasExited){$child.Process.Kill();$child.Process.WaitForExit(5000)}; if($child -and $child.OutputTask){$child.OutputTask.GetAwaiter().GetResult() | Out-Null}; if($child -and $child.ErrorTask){$child.ErrorTask.GetAwaiter().GetResult() | Out-Null}; if($child -and $child.Process){$child.Process.Dispose()} }
    if(Test-Path -LiteralPath $temp){Remove-Item -LiteralPath $temp -Recurse -Force}
}
