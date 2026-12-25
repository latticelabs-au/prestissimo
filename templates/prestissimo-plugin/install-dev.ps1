<#
.SYNOPSIS
    Builds this plugin and installs it on this PC, for development.

.DESCRIPTION
    Reads the plugin's id (and its dll, when set) from manifest.toml, builds it with
    cargo build --release, then copies manifest.toml and the DLL into
    %LOCALAPPDATA%\prestissimo\plugins\<id>\, where Prestissimo finds it at its next start.

    Windows keeps a loaded plugin's DLL locked until the program that loaded it exits, so this
    refuses while any Prestissimo runs (prestissimo.exe or prs.exe: the player, which runs on
    after its window closes). It never ends one itself.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File install-dev.ps1
#>

# Works in Windows PowerShell 5.1 and PowerShell 7.
$ErrorActionPreference = 'Stop'

$plugin = $PSScriptRoot
$manifest = Join-Path $plugin 'manifest.toml'

# A flat `key = "value"` line of manifest.toml, or nothing.
function Get-ManifestValue([string]$key) {
    foreach ($line in (Get-Content -LiteralPath $manifest)) {
        if ($line -match '^\s*\[') { break }
        if ($line -match ('^\s*' + $key + '\s*=\s*"([^"]*)"')) { return $Matches[1] }
    }
    return $null
}

$id = Get-ManifestValue 'id'
if (-not $id -or $id -notmatch '^[a-z0-9][a-z0-9_-]{0,63}$') {
    Write-Host "manifest.toml has no id Prestissimo takes: give it one of lowercase letters, digits, - and _, starting with a letter or digit."
    exit 1
}
$dllName = Get-ManifestValue 'dll'
if (-not $dllName) { $dllName = "$id.dll" }
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $plugin 'target' }
$dll = Join-Path $target "release\$dllName"

# Stops with a sentence when a Prestissimo runs: prestissimo.exe, or prs.exe (the installer's
# short name for it, the same program).
function Assert-NoPrestissimo {
    $running = @(Get-Process -Name 'prestissimo', 'prs' -ErrorAction SilentlyContinue)
    if ($running.Count -gt 0) {
        Write-Host 'Prestissimo is running, and Windows keeps a loaded plugin locked: quit it (q in its window, or Quit from its icon by the clock; closing the window leaves it running), then run this again.'
        exit 1
    }
}

Assert-NoPrestissimo

if (-not $env:LOCALAPPDATA -or -not [System.IO.Path]::IsPathRooted($env:LOCALAPPDATA)) {
    Write-Host 'LOCALAPPDATA is not set to a full path, so Prestissimo has no plugins folder here.'
    exit 1
}
$folder = Join-Path $env:LOCALAPPDATA "prestissimo\plugins\$id"

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    Write-Host 'Rust is not installed: get it from https://rustup.rs (the MSVC toolchain).'
    exit 1
}

Write-Host "Building $id..."
# Start-Process keeps cargo's output out of PowerShell's error stream, and gives its exit code.
# Cargo runs in the plugin's folder, so no path with spaces goes through its arguments.
$build = Start-Process -FilePath $cargo.Source -ArgumentList @('build', '--release') -WorkingDirectory $plugin -NoNewWindow -PassThru
$null = $build.Handle   # keeps ExitCode readable after exit
$build.WaitForExit()
if ($build.ExitCode -ne 0) {
    Write-Host "The build failed (exit code $($build.ExitCode)): nothing was installed."
    exit 1
}
if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
    Write-Host "The build finished but $dll is not there: name the lib in Cargo.toml after the id, or set dll in manifest.toml. Nothing was installed."
    exit 1
}

# A Prestissimo started during the build would hold the old DLL.
Assert-NoPrestissimo

New-Item -ItemType Directory -Force -Path $folder | Out-Null
Copy-Item -LiteralPath $manifest -Destination (Join-Path $folder 'manifest.toml') -Force
Copy-Item -LiteralPath $dll -Destination (Join-Path $folder $dllName) -Force

foreach ($name in @('manifest.toml', $dllName)) {
    $file = Get-Item -LiteralPath (Join-Path $folder $name)
    Write-Host ('{0}  {1:N0} bytes' -f $file.FullName, $file.Length)
}
Write-Host "Installed. Start Prestissimo, or ``prestissimo $id`` to start in its mode."
