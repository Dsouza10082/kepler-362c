# Builds Kepler and installs it for the current user with a Start menu shortcut.
[CmdletBinding()]
param([string]$Destination = (Join-Path $env:LOCALAPPDATA 'Programs\Kepler-362c'))

Set-StrictMode -Version 3.0
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

Push-Location $root
try {
    $env:CARGO_TARGET_DIR = Join-Path $root 'target'
    & cargo.exe '+1.100.0-x86_64-pc-windows-gnu' build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'The release build failed.' }
} finally { Pop-Location }

$exe = Join-Path $Destination 'kepler-362c.exe'
if (Get-Process -Name 'kepler-362c' -ErrorAction SilentlyContinue) {
    throw 'Quit Kepler before installing the new version.'
}
New-Item -ItemType Directory -Force -Path $Destination | Out-Null
Copy-Item -LiteralPath (Join-Path $root 'target\release\kepler-362c.exe') -Destination $exe -Force
$icon = Join-Path $Destination 'kepler.ico'
Copy-Item -LiteralPath (Join-Path $root 'assets\animation\src-tauri\icons\icon.ico') -Destination $icon -Force

$menu = Join-Path ([Environment]::GetFolderPath('Programs')) 'Kepler-362c.lnk'
$shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($menu)
$shortcut.TargetPath = $exe
$shortcut.WorkingDirectory = $Destination
$shortcut.IconLocation = $icon
$shortcut.Save()
Write-Output $exe
