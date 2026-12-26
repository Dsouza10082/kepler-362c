# Materialize the pinned Windows engine from a read-only storage clone.
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$TacdbRepo)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$windows = Join-Path $root 'vendor\xtended\windows'
$tree = (Get-Content -Raw -LiteralPath (Join-Path $windows 'CORE_TREE')).Trim()
$patch = Join-Path $windows 'stdio.patch'
$source = (Resolve-Path -LiteralPath $TacdbRepo).Path
$out = Join-Path $root '..\..\TACFLOW\tac-db'
if ($tree -cnotmatch '^[0-9a-f]{40}$') { throw 'Invalid storage tree.' }
if (Test-Path -LiteralPath $out) { throw "Destination already exists. Keep it intact: $out" }
$type = & git -C $source cat-file -t $tree
if ($LASTEXITCODE -ne 0 -or $type -ne 'tree') { throw 'The clone needs the pinned storage tree and full history.' }

$temp = Join-Path ([System.IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$stage = Join-Path $temp 'engine'
$archive = Join-Path $temp 'source.tar'
New-Item -ItemType Directory -Path $stage -Force | Out-Null
try {
    & git -C $source archive --format=tar "--output=$archive" $tree
    if ($LASTEXITCODE -ne 0) { throw 'Could not export the storage tree.' }
    & tar.exe -xf $archive -C $stage
    if ($LASTEXITCODE -ne 0) { throw 'Could not unpack the storage tree.' }
    & git -C $stage apply --no-index --unidiff-zero --whitespace=nowarn $patch
    if ($LASTEXITCODE -ne 0) { throw 'Could not apply the Windows bridge changes.' }
    if (-not (Test-Path -LiteralPath (Join-Path $stage 'cmd\tacdb\bridge_stdio_windows.go'))) {
        throw 'Incomplete Windows bridge.'
    }
    New-Item -ItemType Directory -Force -Path (Split-Path -Parent $out) | Out-Null
    Move-Item -LiteralPath $stage -Destination $out
} finally {
    Remove-Item -LiteralPath $temp -Recurse -Force
}
Write-Output $out
