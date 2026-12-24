# Creates the storage engine folder Kepler builds from: the Xtended Windows engine tree
# plus its Windows patches, in ..\..\TACFLOW\tac-db.
#
# Needs the xtended_agent Windows branch in ..\..\TACFLOW\xtended_agent and a tacdb clone
# that holds the tree named in third_party\tacdb\CORE_TREE.
[CmdletBinding()]
param([Parameter(Mandatory = $true)][string]$TacdbRepo)

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'
$projects = Join-Path (Split-Path -Parent $PSScriptRoot) '..\..\TACFLOW'
$sync = Join-Path $projects 'xtended_agent\integrations\tacflow\scripts\tacdb-sync.ps1'
if (-not (Test-Path -LiteralPath $sync)) {
    throw "Check out the xtended_agent Windows branch at $projects\xtended_agent first."
}
$out = Join-Path $projects 'tac-db'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File $sync -Mode Materialize `
    -Reference (Resolve-Path -LiteralPath $TacdbRepo).Path -Out $out
if ($LASTEXITCODE -ne 0) { throw 'Could not create the storage engine folder.' }
