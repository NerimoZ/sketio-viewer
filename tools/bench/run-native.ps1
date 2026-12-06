# Run under native Windows x64. Creates disposable fixtures, app state and output CSV.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Baseline,
      [Parameter(Mandatory)][string]$Candidate,
      [string]$OutDir = (Join-Path ([IO.Path]::GetTempPath()) ("sketio-bench-" + [Guid]::NewGuid())),
      [ValidateRange(1,50)][int]$Runs = 7,
      [switch]$Extended,
      [switch]$Trace,
      [switch]$FailOnRegression)
$ErrorActionPreference = 'Stop'
$Baseline = (Resolve-Path -LiteralPath $Baseline).Path
$Candidate = (Resolve-Path -LiteralPath $Candidate).Path
$OutDir = [IO.Path]::GetFullPath($OutDir)
if ((Test-Path -LiteralPath $OutDir) -and @(Get-ChildItem -Force -LiteralPath $OutDir).Count) {
    throw "Choose a new or empty result directory."
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$probe = Join-Path $OutDir 'sketio-probe.exe'
$cc = Get-Command gcc -ErrorAction SilentlyContinue
if ($cc) {
    & $cc.Source -O2 -municode (Join-Path $PSScriptRoot 'probe.c') -o $probe -lpsapi
} elseif ((Get-Command cl -ErrorAction SilentlyContinue)) {
    & cl /nologo /std:c11 /O2 /DUNICODE /D_UNICODE (Join-Path $PSScriptRoot 'probe.c') "/Fe:$probe" "/Fo:$OutDir\probe.obj" user32.lib psapi.lib
} else {
    $finder=Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $install=if(Test-Path $finder) { & $finder -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath }
    if(!$install){throw 'Run in x64 Native Tools for VS, or install MinGW-w64 GCC on PATH.'}
    $vars=Join-Path $install 'VC/Auxiliary/Build/vcvars64.bat'
    & cmd /d /c "call `"$vars`" >nul && cl /nologo /std:c11 /O2 /utf-8 `"$PSScriptRoot/probe.c`" /Fe:`"$probe`" /Fo:`"$OutDir/probe.obj`" user32.lib psapi.lib"
}
if ($LASTEXITCODE -ne 0) { throw 'Could not compile Windows probe.'}
$csv = Join-Path $OutDir 'samples.csv'
'type,build,bytes,probe_run,window_ms,full_ready_ms,edit_save_ms,working_set_bytes,peak_commit_bytes,ok,fixture,pass' | Out-File -LiteralPath $csv -Encoding ascii
function New-Fixture([string]$Name,[int]$Size,[string]$Line) {
    $b=[Text.Encoding]::UTF8.GetBytes($Line); $tail=[Text.Encoding]::ASCII.GetBytes('EOF marker #123456');
    $body = New-Object byte[] $Size
    # Double the filled slice to avoid generating lines in an interpreted loop.
    [Array]::Copy($b,$body,$b.Length)
    $at=$b.Length; while ($at -lt $Size-$tail.Length) {
        $k=[Math]::Min($at, $Size-$tail.Length-$at)
        [Buffer]::BlockCopy($body,0,$body,$at,$k); $at+=$k
    }
    # The pattern and tail are ASCII, so truncating the pattern is always valid UTF-8.
    [Array]::Copy($tail,0,$body,$Size-$tail.Length,$tail.Length)
    $file=Join-Path $OutDir $Name; [IO.File]::WriteAllBytes($file,$body);return $file
}
$plain="First marker. Sketio viewer performance test, with words, numbers 0123456789, and a normal line width.`r`n"
$md="# Chapter`r`n`r`nSimple text with **bold**, *italic*, and a link.`r`n- item [link](https://example.org)`r`n`r`n"
$fixtures=@(
    (New-Fixture 'tiny.txt' 4096 $plain),
    (New-Fixture 'medium.txt' 4194304 $plain),
    (New-Fixture 'large.txt' 16777216 $plain),
    (New-Fixture 'markdown.md' 65536 $md)
)
# An actual multibyte UTF-8 corpus. Both edited ends are plain ASCII to keep byte assertions simple.
$unicode=Join-Path $OutDir 'unicode.txt'
[IO.File]::WriteAllText($unicode,("A" + (("Скетч Zürich " + [char]::ConvertFromUtf32(0x1f642) + "`r`n") * 2048) + "EOF marker #123456"),(New-Object Text.UTF8Encoding($false)))
$fixtures += $unicode
function Invoke-Sample($exe,$label,$file,$pass) {
    $result=@(& $probe $exe $file 1 $label)
    $code=$LASTEXITCODE
    foreach($line in $result){
        if($line.StartsWith('run,')) {($line.Trim()+','+[IO.Path]::GetFileName($file)+','+$pass) | Out-File -LiteralPath $csv -Encoding ascii -Append}
    }
    if ($code -ne 0) { throw "Probe failed on $label $file pass $pass, code $code" }
}
foreach($file in $fixtures){
    # Discard pass 0 (both warmups); alternate order on every measured pass.
    for($p=0;$p -le $Runs;$p++){
        if($p%2 -eq 0){Invoke-Sample $Baseline 'baseline' $file $p; Invoke-Sample $Candidate 'candidate' $file $p}
        else {Invoke-Sample $Candidate 'candidate' $file $p; Invoke-Sample $Baseline 'baseline' $file $p}
    }
}
if($Extended) {
    $file=New-Fixture 'capacity64.txt' (64MB) $plain
    Invoke-Sample $Candidate 'candidate' $file 0
    for($p=1;$p -le $Runs;$p++){Invoke-Sample $Candidate 'candidate' $file $p}
}
function Median($v){$v=@($v|Sort-Object); $m=[int][math]::Floor($v.Count/2);if($v.Count%2){return $v[$m]};return ($v[$m-1]+$v[$m])/2}
$rows=@(Import-Csv $csv | Where-Object {([int]$_.pass) -gt 0 -and $_.ok -eq '1'})
$summary=@($rows | Group-Object fixture,build | ForEach-Object {
    [pscustomobject]@{fixture=$_.Group[0].fixture;build=$_.Group[0].build; n=$_.Count;
    window_ms=Median @($_.Group | ForEach-Object {[double]::Parse($_.window_ms,[cultureinfo]::InvariantCulture)});
    full_ready_ms=Median @($_.Group | ForEach-Object {[double]::Parse($_.full_ready_ms,[cultureinfo]::InvariantCulture)});
    edit_save_ms=Median @($_.Group | ForEach-Object {[double]::Parse($_.edit_save_ms,[cultureinfo]::InvariantCulture)})}
})
$verdict = @(foreach ($name in @('medium.txt','large.txt')) {
    $base = @($rows | Where-Object {$_.fixture -eq $name -and $_.build -eq 'baseline'})
    $candidateRows = @($rows | Where-Object {$_.fixture -eq $name -and $_.build -eq 'candidate'})
    $deltas = @(); $ratios = @()
    foreach ($b in $base) {
        $match = @($candidateRows | Where-Object {$_.pass -eq $b.pass})
        if ($match.Count -ne 1) { throw "Missing or ambiguous paired sample for $name, pass $($b.pass)." }
        $oldMs = [double]::Parse($b.full_ready_ms,[cultureinfo]::InvariantCulture)
        $newMs = [double]::Parse($match[0].full_ready_ms,[cultureinfo]::InvariantCulture)
        if ($oldMs -le 0 -or $newMs -le 0) { throw "Invalid full-ready sample: $name" }
        $deltas += $newMs-$oldMs
        $ratios += $newMs/$oldMs
    }
    if ($deltas.Count -ne $Runs -or $candidateRows.Count -ne $Runs) { throw "Incomplete paired comparison: $name" }
    $delta = Median $deltas
    $ratio = Median $ratios
    [pscustomobject]@{fixture=$name;n=$deltas.Count;median_paired_delta_ms=$delta;
                      median_paired_ratio=$ratio;regressed=($delta -gt 15 -and $ratio -gt 1.15)}
})
@{results=$summary; regression_gate=$verdict; baseline_bytes=(Get-Item $Baseline).Length; candidate_bytes=(Get-Item $Candidate).Length;
baseline_sha256=(Get-FileHash $Baseline).Hash; candidate_sha256=(Get-FileHash $Candidate).Hash;
os=[Environment]::OSVersion.VersionString; cpu=(Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name);
logical_processors=[Environment]::ProcessorCount; runner_image=$env:ImageOS; runner_image_version=$env:ImageVersion;
method='Alternating per fixture after warmup. Fresh process, warm filesystem cache; visible window and full document text verified; edit/save verified byte-for-byte.'} |
 ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 (Join-Path $OutDir 'summary.json')
$summary | Format-Table

$verdict | Format-Table
if ($Trace) {
    $traceFile = Join-Path $OutDir 'startup-large.trace'
    $previous = $env:SKETIO_TRACE_STARTUP
    try {
        $env:SKETIO_TRACE_STARTUP = $traceFile
        & $probe $Candidate (Join-Path $OutDir 'large.txt') 1 trace | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'Diagnostic startup trace probe failed.' }
        if (!(Test-Path -LiteralPath $traceFile)) { throw 'Candidate did not emit the opted-in startup trace.' }
    } finally { $env:SKETIO_TRACE_STARTUP = $previous }
}
if ($FailOnRegression -and @($verdict | Where-Object regressed).Count) {
    throw 'Native full-ready startup regression exceeds both 15% and 15 ms; artifacts retain all measurements.'
}
