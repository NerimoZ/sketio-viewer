# Times the first usable file in a multi-file Windows launch, not completion of
# lazy background tabs. Separate app profiles, warm cache, synthetic data.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Baseline,
      [Parameter(Mandatory)][string]$Candidate,
      [Parameter(Mandatory)][string]$Probe,
      [Parameter(Mandatory)][string]$OutDir,
      [ValidateRange(1,20)][int]$Runs = 5)
$ErrorActionPreference = 'Stop'
$Baseline = (Resolve-Path -LiteralPath $Baseline).Path
$Candidate = (Resolve-Path -LiteralPath $Candidate).Path
$Probe = (Resolve-Path -LiteralPath $Probe).Path
$OutDir = [IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Path $OutDir | Out-Null
$first = Join-Path $OutDir 'first.txt'
$encoding = [Text.Encoding]::ASCII
$firstBytes = $encoding.GetBytes((("A small active document with local text." + "`r`n") * 96) + 'EOF marker')
$line = $encoding.GetBytes("A background document: 0123456789 and normal text.`r`n")
$buffer = [byte[]]::new(16MB)
[Array]::Copy($line,0,$buffer,0,$line.Length)
for ($at = $line.Length; $at -lt $buffer.Length; $at += $n) {
    $n = [Math]::Min($at,$buffer.Length-$at)
    [Buffer]::BlockCopy($buffer,0,$buffer,$at,$n)
}
$extra = @(1..4 | ForEach-Object {
    $name = Join-Path $OutDir ("background-$_.txt")
    [IO.File]::WriteAllBytes($name,$buffer)
    $name
})
$csv = Join-Path $OutDir 'batch-samples.csv'
'type,build,active_bytes,probe_run,window_ms,active_ready_ms,edit_save_ms,working_set_bytes,peak_commit_bytes,ok,switch_full_ready_ms,pass' | Out-File -LiteralPath $csv -Encoding ascii
function Sample([string]$App,[string]$Label,[int]$Pass) {
    $profile = Join-Path $OutDir ("$Label-$Pass-profile")
    New-Item -ItemType Directory -Path $profile | Out-Null
    [IO.File]::WriteAllBytes($first,$firstBytes)
    $params = @($App,$first,'1',$Label,$profile,'--batch') + $extra
    $row = @(& $Probe @params)
    $code = $LASTEXITCODE
    foreach ($line in $row) {
        if ($line.StartsWith('run,')) { ($line.Trim()+','+$Pass) | Out-File -LiteralPath $csv -Encoding ascii -Append }
    }
    if ($code -ne 0) { throw "Batch probe failed: $Label pass $Pass, exit $code" }
}
for ($pass = 0; $pass -le $Runs; ++$pass) {
    if ($pass%2 -eq 0) { Sample $Baseline baseline $pass; Sample $Candidate candidate $pass }
    else { Sample $Candidate candidate $pass; Sample $Baseline baseline $pass }
}
$rows = @(Import-Csv $csv | Where-Object {([int]$_.pass) -gt 0 -and $_.ok -eq '1'})
$summary = @($rows | Group-Object build | ForEach-Object {
    $v = @($_.Group | ForEach-Object {[double]::Parse($_.active_ready_ms,[cultureinfo]::InvariantCulture)} | Sort-Object)
    $at = [int][math]::Floor($v.Count/2)
    $median = if ($v.Count%2) {$v[$at]} else {($v[$at-1]+$v[$at])/2}
    [pscustomobject]@{build=$_.Name; n=$v.Count; active_ready_ms=$median; background_files=4; background_mib_each=16}
})
ConvertTo-Json -InputObject $summary -Depth 4 | Set-Content -Encoding utf8 (Join-Path $OutDir 'batch-summary.json')
$summary | Format-Table
