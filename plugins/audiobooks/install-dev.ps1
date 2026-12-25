<#
.SYNOPSIS
    Builds the Audiobooks plugin and installs it on this PC, for development.

.DESCRIPTION
    Builds the plugin through the repository's build.ps1 (build --release -p prestissimo-audiobooks),
    then copies manifest.toml and target\release\audiobooks.dll (target\x86_64-pc-windows-msvc\release
    when PRESTISSIMO_BUILD_HOST is set and the build ran on the build machine) into
    %LOCALAPPDATA%\prestissimo\plugins\audiobooks\, where Prestissimo finds it at its next start.

    Windows keeps a loaded plugin's DLL locked until the program that loaded it exits, so this
    refuses while any Prestissimo runs (prestissimo.exe or prs.exe: the player, which runs on
    after its window closes). It never ends one itself.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File plugins\audiobooks\install-dev.ps1
#>

# Works in Windows PowerShell 5.1 and PowerShell 7.
$ErrorActionPreference = 'Stop'

$plugin = $PSScriptRoot
$repo = (Resolve-Path -LiteralPath (Join-Path $plugin '..\..')).Path
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
# A remote build (PRESTISSIMO_BUILD_HOST set, see build.ps1) puts the DLL under the target triple.
$dll = if ($env:PRESTISSIMO_BUILD_HOST) { Join-Path $repo 'target\x86_64-pc-windows-msvc\release\audiobooks.dll' } else { Join-Path $target 'release\audiobooks.dll' }
$manifest = Join-Path $plugin 'manifest.toml'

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
$folder = Join-Path $env:LOCALAPPDATA 'prestissimo\plugins\audiobooks'

Write-Host 'Building the Audiobooks plugin...'
# build.ps1 runs cargo with Start-Process, so cargo's output never passes through PowerShell's
# error stream, and its exit code comes back as $LASTEXITCODE.
& (Join-Path $repo 'build.ps1') build --release -p prestissimo-audiobooks
if ($LASTEXITCODE -ne 0) {
    Write-Host "The build failed (exit code $LASTEXITCODE): nothing was installed."
    exit 1
}
if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) {
    Write-Host "The build finished but $dll is not there: nothing was installed."
    exit 1
}

# A Prestissimo started during the build would hold the old DLL.
Assert-NoPrestissimo

New-Item -ItemType Directory -Force -Path $folder | Out-Null
Copy-Item -LiteralPath $manifest -Destination (Join-Path $folder 'manifest.toml') -Force
Copy-Item -LiteralPath $dll -Destination (Join-Path $folder 'audiobooks.dll') -Force

foreach ($name in @('manifest.toml', 'audiobooks.dll')) {
    $file = Get-Item -LiteralPath (Join-Path $folder $name)
    Write-Host ('{0}  {1:N0} bytes' -f $file.FullName, $file.Length)
}
Write-Host 'Installed. Start Prestissimo, or `prestissimo audiobooks` to start in its mode.'
