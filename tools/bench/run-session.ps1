# Windows-only isolated no-argument session/draft benchmark. Uses synthetic files only.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Baseline,
      [Parameter(Mandatory)][string]$Candidate,
      [Parameter(Mandatory)][string]$Probe,
      [string]$OutDir = (Join-Path ([IO.Path]::GetTempPath()) ("sketio-session-bench-" + [Guid]::NewGuid())),
      [ValidateRange(1,20)][int]$Runs = 5)
$ErrorActionPreference = 'Stop'
$Baseline = (Resolve-Path -LiteralPath $Baseline).Path
$Candidate = (Resolve-Path -LiteralPath $Candidate).Path
$Probe = (Resolve-Path -LiteralPath $Probe).Path
$OutDir = [IO.Path]::GetFullPath($OutDir)
if ((Test-Path -LiteralPath $OutDir) -and @(Get-ChildItem -Force -LiteralPath $OutDir).Count) {
    throw 'Choose a new or empty result directory.'
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$csv = Join-Path $OutDir 'session-samples.csv'
'type,build,draft_or_session_bytes,probe_run,window_ms,start_ready_ms,edit_save_ms,working_set_bytes,peak_commit_bytes,ok,switch_full_ready_ms,scenario,pass' | Out-File -LiteralPath $csv -Encoding ascii

$plain = [Text.Encoding]::ASCII.GetBytes("First marker. Synthetic line with words and numbers 0123456789, and a normal line width.`r`n")
$tail = [Text.Encoding]::ASCII.GetBytes('EOF marker #123456')
$doc = [byte[]]::new(16MB)
[Array]::Copy($plain,$doc,$plain.Length)
$at = $plain.Length
while ($at -lt $doc.Length - $tail.Length) {
    $count = [Math]::Min($at,$doc.Length-$at-$tail.Length)
    [Buffer]::BlockCopy($doc,0,$doc,$at,$count)
    $at += $count
}
[Array]::Copy($tail,0,$doc,$doc.Length-$tail.Length,$tail.Length)
$edit = [byte[]]$doc.Clone()
$edit[2] = [byte][char]'D'
$expected = Join-Path $OutDir 'expected.txt'
[IO.File]::WriteAllBytes($expected,$edit)
$utf8 = [Text.UTF8Encoding]::new($false)

function Session-Tab([string]$Path,[string]$Id) {
    return @{id=$Id; path=@($Path.ToCharArray() | ForEach-Object {[int]$_}); position=@(0,0)}
}
function Run-Sample([string]$Exe,[string]$Build,[string]$Scenario,[int]$Pass) {
    $work = Join-Path $OutDir ("$Build-$Scenario-$Pass")
    $profile = Join-Path $work 'profile'
    $settings = Join-Path $profile 'Sketio Documents Viewer'
    New-Item -ItemType Directory -Force -Path $settings | Out-Null
    $large = Join-Path $work 'large.txt'
    [IO.File]::WriteAllBytes($large,$doc)
    $id = 'perftest-large'
    if ($Scenario -ne 'clean-session') {
        # The candidate, not an imitation serializer, creates the recovery data.
        # Probe verifies the original is untouched and close completes gracefully.
        & $Probe $Exe $large 1 $Build $profile '--seed-draft' | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Draft fixture setup failed: $Scenario pass $Pass" }
        $drafts = @(Get-ChildItem -LiteralPath (Join-Path $settings 'drafts') -Filter '*.draft')
        if ($drafts.Count -ne 1) { throw "Expected one real draft: $Scenario pass $Pass" }
        $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($drafts[0].FullName))
        try {
            if ([Text.Encoding]::ASCII.GetString($reader.ReadBytes(8)) -ne 'SKDRAFT1') {
                throw 'Unknown recovery format.'
            }
            $length = $reader.ReadUInt32()
            if ($length -lt 1 -or $length -gt 256) { throw 'Invalid recovery tab ID.' }
            $id = $utf8.GetString($reader.ReadBytes([int]$length))
        } finally { $reader.Dispose() }
    }
    $tabs = @((Session-Tab $large $id)); $active = 0
    $probeArgs = @($Exe,$large,'1',$Build,$profile)
    if ($Scenario -ne 'clean-session') { $probeArgs += $expected }
    if ($Scenario -eq 'inactive-draft') {
        $small = Join-Path $work 'active.txt'
        [IO.File]::WriteAllText($small,'Known active document. Large edited draft is on the other tab.',$utf8)
        $tabs += Session-Tab $small 'perftest-small'
        $active = 1
        $probeArgs += $small
    }
    $session = @{tabs=$tabs;active=$active;zoom=100} | ConvertTo-Json -Compress -Depth 5
    [IO.File]::WriteAllText((Join-Path $settings 'session.json'),$session,$utf8)
    $result = @(& $Probe @probeArgs)
    $exitCode = $LASTEXITCODE
    foreach ($line in $result) {
        if ($line.StartsWith('run,')) { ($line.Trim()+','+$Scenario+','+$Pass) | Out-File -LiteralPath $csv -Encoding ascii -Append }
    }
    if ($exitCode -ne 0) { throw "Probe failed: $Build $Scenario pass $Pass" }
}
for ($pass=0;$pass -le $Runs;$pass++) {
    if ($pass%2 -eq 0) {
        Run-Sample $Baseline baseline clean-session $pass
        Run-Sample $Candidate candidate clean-session $pass
    } else {
        Run-Sample $Candidate candidate clean-session $pass
        Run-Sample $Baseline baseline clean-session $pass
    }
    Run-Sample $Candidate candidate active-draft $pass
    Run-Sample $Candidate candidate inactive-draft $pass
}
function Median($v) {
    $v=@($v|Sort-Object)
    $m=[int][Math]::Floor($v.Count/2)
    if($v.Count%2){return $v[$m]}
    return ($v[$m-1]+$v[$m])/2
}
function Measure-Column($rows,$name) {
    $v=@($rows | ForEach-Object {[double]::Parse($_.$name,[cultureinfo]::InvariantCulture)} | Where-Object {$_ -ge 0})
    if($v.Count){return (Median $v)}
}
$rows = @(Import-Csv $csv | Where-Object {([int]$_.pass) -gt 0 -and $_.ok -eq '1'})
$summary = @($rows | Group-Object scenario,build | ForEach-Object {
    [pscustomobject]@{
        scenario=$_.Group[0].scenario; build=$_.Group[0].build; n=$_.Count;
        window_ms=(Measure-Column $_.Group 'window_ms');
        start_ready_ms=(Measure-Column $_.Group 'start_ready_ms');
        switch_full_ready_ms=(Measure-Column $_.Group 'switch_full_ready_ms')
    }
})
@{results=$summary; os=[Environment]::OSVersion.VersionString;
  cpu=(Get-CimInstance Win32_Processor | Select-Object -First 1 -ExpandProperty Name);
  logical_processors=[Environment]::ProcessorCount; runner_image=$env:ImageOS; runner_image_version=$env:ImageVersion;
  baseline_sha256=(Get-FileHash $Baseline).Hash; candidate_sha256=(Get-FileHash $Candidate).Hash;
  method='No arguments; persisted synthetic profile. Clean 16 MiB paired on the same host; real candidate drafts. Inactive case measures smaller active file at startup, then separately full switch to 16 MiB draft. One discarded warmup.'} |
 ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8 (Join-Path $OutDir 'session-summary.json')
$summary | Format-Table
