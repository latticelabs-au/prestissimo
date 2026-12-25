# Checks that the release zip is one install.ps1 installs. It unpacks the zip with Expand-Archive
# (Windows PowerShell 5.1, as install.ps1 does), then asks install.ps1's own functions whether
# the result is a release folder, whether its checksum file is one it accepts, and puts the
# programs and the relay Worker into a temporary install folder with its own file steps. No PATH,
# registry, Start menu or running program is touched: only folders under the temporary folder.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File .github\scripts\check-release-zip.ps1 -Dist dist
#
# -Dist is the folder package-release.py wrote the zip and its .sha256 file to.
param(
    [Parameter(Mandatory = $true)][string]$Dist
)

$ErrorActionPreference = 'Stop'

# install.ps1 runs nothing when dot-sourced: this only defines its functions and variables.
. (Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) 'install.ps1')

$zip = Join-Path (Resolve-Path -LiteralPath $Dist).Path $script:PrestissimoPackage
$sumFile = "$zip.sha256"
foreach ($file in @($zip, $sumFile)) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "$file is missing." }
}

$work = Join-Path ([IO.Path]::GetTempPath()) ('prestissimo-zip-check-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $work | Out-Null
try {
    # The checksum, read the way Get-PrestissimoRelease reads it.
    $expected = Get-PrestissimoExpectedHash ([IO.File]::ReadAllText($sumFile))
    $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    if ($expected -eq '') { throw "install.ps1 finds no SHA-256 in $sumFile." }
    if ($expected -ne $actual) { throw "$sumFile says $expected and the zip is $actual." }

    # The unpacking, as Get-PrestissimoRelease does it.
    $files = Join-Path $work 'files'
    Expand-Archive -LiteralPath $zip -DestinationPath $files -Force

    $mode = Get-PrestissimoInstallMode $files
    if ($mode -ne 'folder') { throw "install.ps1 takes the unpacked zip for mode '$mode', not 'folder'." }
    Assert-PrestissimoProgramsPresent -SourceDir $files
    $relay = Get-PrestissimoRelaySource $files
    if ($null -eq $relay) { throw 'install.ps1 finds no relay Worker (relay\package.json) in the unpacked zip.' }
    foreach ($name in @('install.ps1', 'README.md', 'LICENSE', 'NOTICE-MPL.md')) {
        if (-not (Test-Path -LiteralPath (Join-Path $files $name) -PathType Leaf)) { throw "$name is missing in the unpacked zip." }
    }
    $bad = @(Get-ChildItem -LiteralPath $relay -Recurse -Force | Where-Object { Test-PrestissimoRelaySkipped $_.Name })
    if ($bad.Count -gt 0) { throw "The relay folder holds what install.ps1 never installs: $($bad.FullName -join ', ')" }

    # The file steps of an install, into a folder of its own.
    $target = Join-Path $work 'install'
    Install-PrestissimoFiles -SourceDir $files -TargetDir $target
    Install-PrestissimoRelay -SourceDir $relay -TargetDir $target
    foreach ($name in @($script:PrestissimoPrograms) + @('prs.exe', 'relay\package.json', 'relay\wrangler.jsonc')) {
        if (-not (Test-Path -LiteralPath (Join-Path $target $name) -PathType Leaf)) { throw "The install has no $name." }
    }

    Write-Host "$script:PrestissimoPackage is a release install.ps1 installs: mode folder, checksum $actual, relay Worker and programs in place."
}
finally {
    Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
}
