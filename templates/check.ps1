<#
.SYNOPSIS
    Checks the plugin template (templates\prestissimo-plugin) on this PC, against this repo's SDK.

.DESCRIPTION
    1. Copies the template to %TEMP%\prs-template\plugin, with its SDK dependency pointed at this
       repo's crates\plugin by path, in place of the plugin-api-v1 tag.
    2. Runs its tests and builds its DLL through build.ps1.
    3. Loads the DLL as Prestissimo would, with the probe_plugin example of prestissimo-pluginhost,
       which says "loaded example 0.1.0, first screen list".
    4. Checks the scripts read: bash -n on each .sh file, PowerShell's parser on each .ps1 file,
       and no action in the workflows but GitHub's attest-build-provenance.
    5. Sets the version to 1.0.0 in a copy, and checks that cargo build --release --locked
       refuses the Cargo.lock from before, and takes the one a plain cargo build then writes.
       Then runs .github\scripts\check-release.sh against fixture manifests, Cargo.toml and
       Cargo.lock files with a stub gh: a good release (and one in single quotes), a tag that is
       not the version, bad ids, API 2, no author, no description, each of the template's
       placeholders (the id, the author, the description and the repository, and the template's
       manifest unchanged), no Cargo.lock, a version set after the last build (and one built since), a
       package renamed after the last build, a version from a workspace, a repository not made
       from the template, and no topic.

    Step 2 builds a fresh copy of the template, which has no Cargo.lock, so cargo fetches the
    template's crates from crates.io unless it has them already. Nothing else reaches outside this
    PC. bash is Git for Windows' bash, found beside git (the bash on PATH may be WSL's). Exits 0
    when every check passes, and 1 otherwise.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File templates\check.ps1 > $env:TEMP\prs-template.txt 2>&1
#>

# Works in Windows PowerShell 5.1 and PowerShell 7. Failures are counted, not thrown, so every
# check runs.
$ErrorActionPreference = 'Continue'

$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$template = Join-Path $PSScriptRoot 'prestissimo-plugin'
$build = Join-Path $repo 'build.ps1'
# This check builds a copy in %TEMP% with --manifest-path and --target-dir: build.ps1 builds those
# here, never on a remote build machine. Only these runs go without the variable: the caller's
# own setting is never changed.
function Invoke-LocalBuild {
    $before = $env:PRESTISSIMO_BUILD_HOST
    $env:PRESTISSIMO_BUILD_HOST = $null
    try { & $build @args }
    finally { $env:PRESTISSIMO_BUILD_HOST = $before }
}
$work = Join-Path $env:TEMP 'prs-template'
$copy = Join-Path $work 'plugin'
$script:failed = 0

function Write-Pass([string]$what) { Write-Host "ok: $what" }
function Write-Fail([string]$what) {
    Write-Host "FAIL: $what"
    $script:failed++
}

# A Windows path as Git's bash reads it: C:/Users/...
function ConvertTo-Posix([string]$path) { return $path -replace '\\', '/' }

# Runs a program, and gives its exit code, stdout and stderr.
function Invoke-Captured([string]$file, [string]$arguments, [hashtable]$environment, [string]$directory) {
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $file
    $info.Arguments = $arguments
    $info.UseShellExecute = $false
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    if ($directory) { $info.WorkingDirectory = $directory }
    if ($environment) {
        foreach ($key in $environment.Keys) { $info.EnvironmentVariables[$key] = [string]$environment[$key] }
    }
    $process = [System.Diagnostics.Process]::Start($info)
    $out = $process.StandardOutput.ReadToEndAsync()
    $err = $process.StandardError.ReadToEndAsync()
    $process.WaitForExit()
    return [pscustomobject]@{ Code = $process.ExitCode; Out = $out.Result; Err = $err.Result }
}

# Writes text with LF line endings and no BOM, as bash wants it.
function Write-Lf([string]$path, [string]$text) {
    [System.IO.File]::WriteAllText($path, $text.Replace("`r`n", "`n"))
}

# Git for Windows' bash: beside git, or where Git for Windows installs.
$bash = $null
$git = Get-Command git -ErrorAction SilentlyContinue
if ($git) {
    $candidate = Join-Path (Split-Path (Split-Path $git.Source)) 'bin\bash.exe'
    if (Test-Path -LiteralPath $candidate) { $bash = $candidate }
}
if (-not $bash -and (Test-Path -LiteralPath 'C:\Program Files\Git\bin\bash.exe')) { $bash = 'C:\Program Files\Git\bin\bash.exe' }
if (-not $bash) {
    Write-Host 'Git for Windows is not installed, so there is no bash to check the scripts with.'
    exit 1
}

Write-Host "== 1. The template, copied to $copy, with the SDK from this repo"
New-Item -ItemType Directory -Force -Path $copy | Out-Null
# Everything but target goes, so the build reuses what it built last time.
Get-ChildItem -LiteralPath $copy -Force | Where-Object { $_.Name -ne 'target' } | Remove-Item -Recurse -Force
Get-ChildItem -LiteralPath $template -Force | Copy-Item -Destination $copy -Recurse -Force
$cargoToml = Join-Path $copy 'Cargo.toml'
$toml = [System.IO.File]::ReadAllText($cargoToml)
$tagged = 'git = "https://github.com/latticelabs-au/prestissimo", tag = "plugin-api-v1"'
$found = ([regex]::Matches($toml, [regex]::Escape($tagged))).Count
if ($found -eq 2) {
    $sdk = ConvertTo-Posix (Join-Path $repo 'crates\plugin')
    Write-Lf $cargoToml $toml.Replace($tagged, "path = `"$sdk`"")
    Write-Pass 'the SDK dependency and dev-dependency are on the plugin-api-v1 tag, here pointed at crates\plugin'
} else {
    Write-Fail "Cargo.toml names the SDK on the plugin-api-v1 tag $found times, not twice (the dependency and the dev-dependency)."
}

Write-Host '== 2. Its tests, and its DLL'
Invoke-LocalBuild test --release --manifest-path $cargoToml
if ($LASTEXITCODE -eq 0) { Write-Pass "the template's tests pass" } else { Write-Fail "the template's tests failed (exit code $LASTEXITCODE)." }
Invoke-LocalBuild build --release --manifest-path $cargoToml
$dll = Join-Path $copy 'target\release\example.dll'
if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $dll)) { Write-Pass 'the template builds example.dll' } else { Write-Fail "the template did not build $dll (exit code $LASTEXITCODE)." }

Write-Host '== 3. The DLL, loaded as Prestissimo loads it'
Invoke-LocalBuild build --release -p prestissimo-pluginhost --example probe_plugin
$probe = Join-Path $repo 'target\release\examples\probe_plugin.exe'
$plugins = Join-Path $work 'plugins'
if (Test-Path -LiteralPath $plugins) { Remove-Item -LiteralPath $plugins -Recurse -Force }
New-Item -ItemType Directory -Force -Path (Join-Path $plugins 'example') | Out-Null
if ((Test-Path -LiteralPath $probe) -and (Test-Path -LiteralPath $dll)) {
    Copy-Item -LiteralPath (Join-Path $copy 'manifest.toml') -Destination (Join-Path $plugins 'example\manifest.toml')
    Copy-Item -LiteralPath $dll -Destination (Join-Path $plugins 'example\example.dll')
    $probed = Invoke-Captured $probe "`"$plugins`"" $null $null
    Write-Host $probed.Out.TrimEnd()
    if ($probed.Err) { Write-Host $probed.Err.TrimEnd() }
    if ($probed.Code -eq 0 -and $probed.Out -match 'loaded example 0\.1\.0, first screen list') { Write-Pass 'the probe loaded it, and its mode showed a list' } else { Write-Fail "the probe said otherwise (exit code $($probed.Code))." }
} else {
    Write-Fail 'the probe or the DLL is missing, so nothing was probed.'
}

Write-Host '== 4. The scripts and workflows read'
foreach ($sh in @(Get-ChildItem -LiteralPath $template -Recurse -Force -Filter '*.sh')) {
    $read = Invoke-Captured $bash "-n `"$(ConvertTo-Posix $sh.FullName)`"" $null $null
    if ($read.Code -eq 0) { Write-Pass "bash -n $($sh.Name)" } else { Write-Fail "bash -n $($sh.Name): $($read.Err.Trim())" }
    if ([System.IO.File]::ReadAllText($sh.FullName).Contains("`r")) { Write-Fail "$($sh.Name) has CRLF line endings: bash on GitHub's runners wants LF." }
}
foreach ($ps1 in @(Get-ChildItem -LiteralPath $template -Recurse -Force -Filter '*.ps1')) {
    $tokens = $null
    $errors = $null
    [System.Management.Automation.Language.Parser]::ParseFile($ps1.FullName, [ref]$tokens, [ref]$errors) | Out-Null
    if ($errors.Count -eq 0) { Write-Pass "PowerShell reads $($ps1.Name)" } else { Write-Fail "PowerShell cannot read $($ps1.Name): $($errors[0].Message)" }
}
$attests = 0
foreach ($yml in @(Get-ChildItem -LiteralPath (Join-Path $template '.github\workflows') -Filter '*.yml')) {
    foreach ($line in [System.IO.File]::ReadAllLines($yml.FullName)) {
        if ($line -match '^\s*(-\s*)?uses:\s*(\S+)') {
            $action = $Matches[2]
            if ($action -eq 'actions/attest-build-provenance@v2') { $attests++ } else { Write-Fail "$($yml.Name) uses $action, but the workflows clone with git and use no action but attest-build-provenance." }
        }
    }
}
if ($attests -eq 1) { Write-Pass 'the workflows use no action but attest-build-provenance, once' } else { Write-Fail "attest-build-provenance is used $attests times, not once." }

Write-Host '== 5. check-release.sh, against fixture manifests and a stub gh'
$release = Join-Path $work 'release'
if (Test-Path -LiteralPath $release) { Remove-Item -LiteralPath $release -Recurse -Force }
New-Item -ItemType Directory -Force -Path $release | Out-Null
$stub = Join-Path $release 'gh-stub.sh'
Write-Lf $stub @'
#!/usr/bin/env bash
# Stands in for gh: answers `gh api repos/<this repo> --jq '<the template, then the topics>'`
# with STUB_TEMPLATE on its first line and STUB_TOPICS, one a line, and fails anything else.
if [ "$1" = api ] && [ "$2" = "repos/$GITHUB_REPOSITORY" ] && [ "$3" = --jq ] && [ "$4" = '(.template_repository.full_name // ""), .topics[]' ]; then
    echo "$STUB_TEMPLATE"
    for topic in $STUB_TOPICS; do echo "$topic"; done
    exit 0
fi
echo "gh-stub: not expected: $*" >&2
exit 1
'@
$checkRelease = ConvertTo-Posix (Join-Path $template '.github\scripts\check-release.sh')
$templateManifest = [System.IO.File]::ReadAllText((Join-Path $template 'manifest.toml')).Replace("`r`n", "`n")
$placeholder = 'repository = "https://github.com/your-github-name/your-plugin-repo"'
$placeholders = @('id = "example"', 'author = "your-github-name"', 'description = "Say in one line what your plugin does"', $placeholder)
foreach ($line in $placeholders) {
    if ($templateManifest.Contains($line)) { Write-Pass "the template's manifest has the placeholder $line, which the check refuses below" } else { Write-Fail "the template's manifest has no line $line." }
}
# As an author fills it in: an id, an author and a description of their own, and this
# repository's own address.
$goodRepository = 'repository = "https://github.com/someone/prestissimo-example"'
$goodManifest = $templateManifest.Replace('id = "example"', 'id = "recent"').Replace('author = "your-github-name"', 'author = "someone"').Replace('description = "Say in one line what your plugin does"', 'description = "Lists what you played, newest first"').Replace($placeholder, $goodRepository)
$quoted = $goodManifest.Replace('name = "Example"', "name = 'Example'").Replace('version = "0.1.0"', "version = '0.1.0'").Replace('repository = "https://github.com/someone/prestissimo-example"', "repository = 'https://github.com/Someone/prestissimo-example/'")
$templateRepo = 'latticelabs-au/prestissimo-plugin'

# Cargo.toml as the template has it, and Cargo.lock as cargo wrote it in step 2: the package at
# 0.1.0 in both.
$templateCargo = [System.IO.File]::ReadAllText((Join-Path $template 'Cargo.toml')).Replace("`r`n", "`n")
$cargoVersion = 'version = "0.1.0"'
$lockAt = 'name = "prestissimo-example"' + "`n" + 'version = '
$builtLock = Join-Path $copy 'Cargo.lock'
$lock = ''
if (Test-Path -LiteralPath $builtLock) { $lock = [System.IO.File]::ReadAllText($builtLock).Replace("`r`n", "`n") }
if ($templateCargo.Contains($cargoVersion) -and $lock.Contains($lockAt + '"0.1.0"')) { Write-Pass "Cargo.toml and step 2's Cargo.lock have prestissimo-example at 0.1.0" } else { Write-Fail "Cargo.toml has no line $cargoVersion, or step 2 wrote no Cargo.lock with prestissimo-example at 0.1.0." }

# The version set to 1.0.0 in a copy, built as the release builds it. Cargo refuses step 2's
# Cargo.lock with --locked; a plain build writes the new version into Cargo.lock, as the README
# says to, and then --locked takes it. The cases below give check-release.sh both.
$bumped = Join-Path $release 'bumped'
New-Item -ItemType Directory -Force -Path $bumped | Out-Null
Copy-Item -LiteralPath (Join-Path $copy 'src') -Destination $bumped -Recurse
$bumpedToml = Join-Path $bumped 'Cargo.toml'
$bumpedLock = Join-Path $bumped 'Cargo.lock'
Write-Lf $bumpedToml ([System.IO.File]::ReadAllText($cargoToml).Replace("`r`n", "`n").Replace($cargoVersion, 'version = "1.0.0"'))
Write-Lf $bumpedLock $lock
# Its own target, kept between runs, so the DLL step 3 probed is never touched.
$bumpedTarget = Join-Path $work 'target-bumped'
Invoke-LocalBuild build --release --locked --manifest-path $bumpedToml --target-dir $bumpedTarget
if ($LASTEXITCODE -ne 0) { Write-Pass "cargo build --release --locked refuses a Cargo.lock from before the version was set (exit code $LASTEXITCODE)" } else { Write-Fail 'cargo build --release --locked took a Cargo.lock from before the version was set.' }
Invoke-LocalBuild build --release --manifest-path $bumpedToml --target-dir $bumpedTarget
$rebuiltLock = [System.IO.File]::ReadAllText($bumpedLock).Replace("`r`n", "`n")
if ($LASTEXITCODE -eq 0 -and $rebuiltLock.Contains($lockAt + '"1.0.0"')) { Write-Pass 'cargo build writes the new version into Cargo.lock' } else { Write-Fail "cargo build did not write prestissimo-example 1.0.0 into Cargo.lock (exit code $LASTEXITCODE)." }
Invoke-LocalBuild build --release --locked --manifest-path $bumpedToml --target-dir $bumpedTarget
if ($LASTEXITCODE -eq 0) { Write-Pass 'cargo build --release --locked takes that Cargo.lock' } else { Write-Fail "cargo build --release --locked refused the Cargo.lock cargo build wrote (exit code $LASTEXITCODE)." }
$oneManifest = $goodManifest.Replace('version = "0.1.0"', 'version = "1.0.0"')
$oneCargo = $templateCargo.Replace($cargoVersion, 'version = "1.0.0"')
$again = 'Run cargo build, commit Cargo.lock, and move the tag to that commit: git tag -f v1.0.0, then git push -f origin v1.0.0.'

# name, tag, manifest, topics, whether Cargo.lock is there, and what it must say (empty: it passes).
# Cargo and CargoLock give Cargo.toml and Cargo.lock, when not the template's and step 2's.
$cases = @(
    @{ Name = 'a good release'; Tag = 'v0.1.0'; Manifest = $goodManifest; Topics = 'rust prestissimo-plugin'; Lock = $true; Says = '' },
    @{ Name = 'a good release in single quotes'; Tag = 'v0.1.0'; Manifest = $quoted; Topics = 'prestissimo-plugin'; Lock = $true; Says = '' },
    @{ Name = "the template's manifest unchanged"; Tag = 'v0.1.0'; Manifest = $templateManifest; Topics = 'prestissimo-plugin'; Lock = $true; Says = "manifest.toml still has the template's id, example." },
    @{ Name = "the template's id"; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('id = "recent"', 'id = "example"'); Topics = 'prestissimo-plugin'; Lock = $true; Says = "manifest.toml still has the template's id, example. Set id to your plugin's own id, and the lib name in Cargo.toml with it." },
    @{ Name = "the template's author"; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('author = "someone"', 'author = "Your-GitHub-Name"'); Topics = 'prestissimo-plugin'; Lock = $true; Says = "manifest.toml still has the template's author, your-github-name. Set author to your name or your GitHub name." },
    @{ Name = "the template's description"; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('description = "Lists what you played, newest first"', 'description = "Say in one line what your plugin does."'); Topics = 'prestissimo-plugin'; Lock = $true; Says = "manifest.toml still has the template's description. Set description to one line on what your plugin does." },
    @{ Name = "the template's placeholder repository"; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace($goodRepository, $placeholder); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'manifest.toml says repository = "https://github.com/your-github-name/your-plugin-repo", but this repository is https://github.com/someone/prestissimo-example. Set repository = "https://github.com/someone/prestissimo-example"' },
    @{ Name = 'no author'; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace("author = `"someone`"`n", ''); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'manifest.toml has no author.' },
    @{ Name = 'no description'; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('description = "Lists what you played, newest first"', 'description = ""'); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'manifest.toml has no description.' },
    @{ Name = 'not made from the template'; Tag = 'v0.1.0'; Manifest = $goodManifest; Topics = 'prestissimo-plugin'; Lock = $true; Template = ''; Says = 'This repository was not made with "Use this template" on latticelabs-au/prestissimo-plugin, so the plugin list will not take it' },
    @{ Name = 'a tag that is not the version'; Tag = 'v0.2.0'; Manifest = $goodManifest; Topics = 'prestissimo-plugin'; Lock = $true; Says = 'The tag is v0.2.0, but manifest.toml says version 0.1.0. Tag the release v0.1.0, or set version = "0.2.0" in manifest.toml and tag again.' },
    @{ Name = 'a bad id'; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('id = "recent"', 'id = "My Plugin"'); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'manifest.toml has the id "My Plugin", but an id is lowercase letters, digits, - and _ only' },
    @{ Name = 'an id Windows uses'; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('id = "recent"', 'id = "com1"'); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'manifest.toml has the id "com1", which Prestissimo or Windows uses itself.' },
    @{ Name = 'API 2'; Tag = 'v0.1.0'; Manifest = $goodManifest.Replace('api = 1', 'api = 2'); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'manifest.toml says api = 2, but Prestissimo speaks plugin API 1. Set api = 1' },
    @{ Name = 'no Cargo.lock'; Tag = 'v0.1.0'; Manifest = $goodManifest; Topics = 'prestissimo-plugin'; Lock = $false; Says = 'Cargo.lock is not in the repository, but the release builds with --locked, so that it builds what you tested. Run cargo build, commit Cargo.lock, and move the tag to that commit: git tag -f v0.1.0, then git push -f origin v0.1.0.' },
    @{ Name = 'a version set after the last build'; Tag = 'v1.0.0'; Manifest = $oneManifest; Cargo = $oneCargo; Topics = 'prestissimo-plugin'; Lock = $true; Says = "Cargo.lock has prestissimo-example at version 0.1.0, but Cargo.toml says version 1.0.0, so the build with --locked would stop. $again" },
    @{ Name = 'a version set, then built'; Tag = 'v1.0.0'; Manifest = $oneManifest; Cargo = $oneCargo; CargoLock = $rebuiltLock; Topics = 'prestissimo-plugin'; Lock = $true; Says = '' },
    @{ Name = 'a package renamed after the last build'; Tag = 'v0.1.0'; Manifest = $goodManifest; Cargo = $templateCargo.Replace('name = "prestissimo-example"', 'name = "prestissimo-recent"'); Topics = 'prestissimo-plugin'; Lock = $true; Says = 'Cargo.lock has no prestissimo-recent, the package Cargo.toml names, so the build with --locked would stop. Run cargo build, commit Cargo.lock, and move the tag to that commit' },
    @{ Name = "a version from a workspace, left to the build"; Tag = 'v0.1.0'; Manifest = $goodManifest; Cargo = $templateCargo.Replace($cargoVersion, 'version.workspace = true'); Topics = 'prestissimo-plugin'; Lock = $true; Says = '' },
    @{ Name = 'no topic'; Tag = 'v0.1.0'; Manifest = $goodManifest; Topics = 'rust'; Lock = $true; Says = 'Add the topic prestissimo-plugin to this repository, so the plugin list finds it.' }
)
$n = 0
foreach ($case in $cases) {
    $n++
    $dir = Join-Path $release "case$n"
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Write-Lf (Join-Path $dir 'manifest.toml') $case.Manifest
    Write-Lf (Join-Path $dir 'Cargo.toml') $(if ($case.ContainsKey('Cargo')) { $case.Cargo } else { $templateCargo })
    if ($case.Lock) { Write-Lf (Join-Path $dir 'Cargo.lock') $(if ($case.ContainsKey('CargoLock')) { $case.CargoLock } else { $lock }) }
    $output = Join-Path $dir 'github-output.txt'
    Write-Lf $output ''
    $environment = @{
        GITHUB_REF_NAME = $case.Tag
        GITHUB_REPOSITORY = 'someone/prestissimo-example'
        GITHUB_OUTPUT = (ConvertTo-Posix $output)
        GH = (ConvertTo-Posix $stub)
        STUB_TOPICS = $case.Topics
        STUB_TEMPLATE = $(if ($case.ContainsKey('Template')) { $case.Template } else { $templateRepo })
    }
    $ran = Invoke-Captured $bash "`"$checkRelease`"" $environment $dir
    $said = ($ran.Out + $ran.Err).Trim()
    $written = [System.IO.File]::ReadAllText($output)
    if ($case.Says -eq '') {
        if ($ran.Code -eq 0 -and $written -match '(?m)^id=recent$' -and $written -match '(?m)^dll=recent\.dll$') { Write-Pass "$($case.Name) passes: $said" } else { Write-Fail "$($case.Name) did not pass (exit code $($ran.Code)): $said" }
    } else {
        if ($ran.Code -ne 0 -and $said.Contains($case.Says) -and $written.Trim() -eq '') { Write-Pass "$($case.Name) fails: $said" } else { Write-Fail "$($case.Name) did not fail as it should (exit code $($ran.Code)): $said" }
    }
}

if ($script:failed -eq 0) {
    Write-Host 'The template checks passed.'
    exit 0
}
Write-Host "$($script:failed) template checks failed."
exit 1
