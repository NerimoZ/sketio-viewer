# Exercises the actual x64 Windows viewer with a disposable profile and files.
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Candidate,
      [string]$OutDir = (Join-Path ([IO.Path]::GetTempPath()) ("sketio-workspace-" + [Guid]::NewGuid())))
$ErrorActionPreference = 'Stop'
$Candidate = (Resolve-Path -LiteralPath $Candidate).Path
$OutDir = [IO.Path]::GetFullPath($OutDir)
New-Item -ItemType Directory -Path $OutDir | Out-Null
$probe = Join-Path $OutDir 'workspace-probe.exe'
$source = Join-Path $PSScriptRoot 'workspace_probe.c'
$gcc = Get-Command gcc -ErrorAction SilentlyContinue
if ($gcc) {
    & $gcc.Source -O2 -Wall -Wextra -Werror -municode $source -o $probe
} elseif ((Get-Command cl -ErrorAction SilentlyContinue)) {
    & cl /nologo /std:c11 /O2 /D_CRT_SECURE_NO_WARNINGS $source "/Fe:$probe" "/Fo:$OutDir\workspace-probe.obj" user32.lib
} else {
    throw 'Install x64 MinGW-w64 or run this in the x64 Visual Studio Native Tools prompt.'
}
if ($LASTEXITCODE -ne 0) { throw 'Could not compile the workspace probe.' }
& $probe $Candidate $OutDir
if ($LASTEXITCODE -ne 0) { throw "Workspace probe failed: $LASTEXITCODE" }
