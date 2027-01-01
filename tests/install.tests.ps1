# Tests for install.ps1, Windows PowerShell 5.1 compatible, no modules needed. Run from the
# repository root:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tests\install.tests.ps1
# Nothing real is touched: install.ps1 is dot-sourced (its main part does not run), the user
# PATH is only ever a string here, the registry writers are replaced by stubs that fail the test,
# and every folder is a fresh temporary one.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$installScript = Join-Path (Split-Path -Parent $here) 'install.ps1'

# install.ps1 must parse without errors (PowerShell 7 only syntax fails here in 5.1).
$tokens = $null
$parseErrors = $null
[void][System.Management.Automation.Language.Parser]::ParseFile($installScript, [ref]$tokens, [ref]$parseErrors)

. $installScript

# The real functions that start or look at processes, kept for the one test section that uses real
# processes (the safety net below replaces their names).
$script:RealStartDetached = ${function:Start-PrestissimoDetached}
$script:RealGetRunningPlayer = ${function:Get-PrestissimoRunningPlayer}
$script:RealQuickCommand = ${function:Invoke-PrestissimoQuickCommand}

# Safety net: nothing below may write the real PATH, touch the Run key or a running prestissimo-relay,
# or look for or start a player or the starter.
function Set-PrestissimoUserPath { throw 'a test tried to write the user PATH' }
function Get-PrestissimoUserPath { throw 'a test tried to read the user PATH' }
function Send-PrestissimoEnvironmentChange { throw 'a test tried to broadcast an environment change' }
function Get-PrestissimoRunValue { throw 'a test tried to read the Run key' }
function Set-PrestissimoRunValue { throw 'a test tried to change the Run key' }
function Remove-PrestissimoRunValue { throw 'a test tried to change the Run key' }
function Stop-PrestissimoRelay { throw 'a test tried to stop prestissimo-relay' }
function Start-PrestissimoRelay { throw 'a test tried to start prestissimo-relay' }
function Start-PrestissimoStarter { throw 'a test tried to start the player for claude.ai' }
function Get-PrestissimoRunningPlayer { throw 'a test tried to look for a running player' }
function Start-PrestissimoPlayer { throw 'a test tried to start the player' }
function Start-PrestissimoDetached { throw 'a test tried to start a program' }
function Invoke-PrestissimoQuickCommand { throw 'a test tried to run a program' }
function Test-PrestissimoElevated { throw 'a test tried to read whether it runs as an administrator' }

$script:Passed = 0
$script:Failed = 0

function Assert-Equal {
    param($Expected, $Actual, [string]$Name)
    if ([string]$Expected -ceq [string]$Actual) { $script:Passed++ }
    else {
        $script:Failed++
        Write-Host "FAIL: $Name" -ForegroundColor Red
        Write-Host "  expected: $Expected"
        Write-Host "  actual:   $Actual"
    }
}

function Assert-True {
    param([bool]$Condition, [string]$Name)
    if ($Condition) { $script:Passed++ }
    else {
        $script:Failed++
        Write-Host "FAIL: $Name" -ForegroundColor Red
    }
}

function Assert-Throws {
    param([scriptblock]$Block, [string]$Like, [string]$Name)
    try {
        & $Block
        $script:Failed++
        Write-Host "FAIL: $Name (nothing was thrown)" -ForegroundColor Red
    }
    catch {
        if ($_.Exception.Message -like $Like) { $script:Passed++ }
        else {
            $script:Failed++
            Write-Host "FAIL: $Name (threw: $($_.Exception.Message))" -ForegroundColor Red
        }
    }
}

function New-TestFolder {
    param([string]$Name)
    $dir = Join-Path $script:TempRoot $Name
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    return $dir
}

function New-FakePrograms {
    param([string]$Dir, [string]$Content)
    foreach ($name in @('prestissimo.exe', 'prestissimo-engine.exe', 'prestissimo-mcp.exe', 'prestissimo-start.exe')) {
        [IO.File]::WriteAllText((Join-Path $Dir $name), "$Content $name")
    }
}

$script:TempRoot = Join-Path ([IO.Path]::GetTempPath()) ('prestissimo-install-tests-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $script:TempRoot | Out-Null

try {
    # -- the script itself ------------------------------------------------------------------
    Assert-True ($parseErrors.Count -eq 0) "install.ps1 parses in PowerShell $($PSVersionTable.PSVersion) ($($parseErrors | ForEach-Object { $_.Message }))"
    Assert-True (-not (Test-Path variable:script:PrestissimoMainRan)) 'dot-sourcing install.ps1 does not run its main part'
    Assert-Equal 'C:\Users\x\AppData\Local\Programs\prestissimo' $(
        $saved = $env:LOCALAPPDATA
        try { $env:LOCALAPPDATA = 'C:\Users\x\AppData\Local'; Get-PrestissimoDefaultInstallDir } finally { $env:LOCALAPPDATA = $saved }
    ) 'the default install folder is under LOCALAPPDATA\Programs'
    $text = [IO.File]::ReadAllText($installScript)
    Assert-True (-not $text.Contains([string][char]0x2014)) 'install.ps1 has no em dash'
    Assert-True (-not $text.Contains('Machine')) 'install.ps1 never touches the machine environment'
    # Secrets are the programs' alone: prestissimo-secrets keeps them encrypted to the user's Windows
    # account (DPAPI), reads a plain one from an earlier release and encrypts it. The installer never
    # opens one itself; it checks the sign-in through `prestissimo setup --check`, which does all that.
    foreach ($secret in @('user-token.txt', 'relay.json', 'relay-setup.json', 'secrets.json', 'ProtectedData', 'CryptUnprotectData')) {
        Assert-True (-not $text.Contains($secret)) "install.ps1 never reads or writes a secret itself ($secret)"
    }
    Assert-True ($text.Contains("'prestissimo.exe') setup --check")) 'the installer checks the sign-in through prestissimo setup --check'

    # -- PATH strings -----------------------------------------------------------------------
    $dir = 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo'
    Assert-True (Test-PrestissimoPathEntry "C:\a;$dir;C:\b" $dir) 'an entry is found'
    Assert-True (Test-PrestissimoPathEntry 'C:\a;C:\USERS\JANE DOE\APPDATA\LOCAL\PROGRAMS\PRESTISSIMO\' $dir) 'case and a trailing backslash do not matter'
    Assert-True (Test-PrestissimoPathEntry "`"$dir`";C:\a" $dir) 'quotes do not matter'
    Assert-True (-not (Test-PrestissimoPathEntry 'C:\a;C:\Users\Jane Doe\AppData\Local\Programs\prestissimo2' $dir)) 'a longer folder name is another folder'
    Assert-True (-not (Test-PrestissimoPathEntry '' $dir)) 'an empty PATH holds nothing'

    Assert-Equal $dir (Get-PrestissimoPathWithEntry '' $dir) 'an empty PATH becomes the entry'
    Assert-Equal "C:\a;%USERPROFILE%\bin;$dir" (Get-PrestissimoPathWithEntry 'C:\a;%USERPROFILE%\bin' $dir) 'the entry goes at the end, variables stay unexpanded'
    Assert-Equal "C:\a;$dir" (Get-PrestissimoPathWithEntry 'C:\a;' $dir) 'no doubled separator'
    $already = "C:\a;$($dir.ToUpper())\;C:\b"
    Assert-Equal $already (Get-PrestissimoPathWithEntry $already $dir) 'a PATH that has it is unchanged'

    Assert-Equal 'C:\a;C:\b' (Get-PrestissimoPathWithoutEntry "C:\a;$dir;C:\b;$dir\" $dir) 'every copy is removed'
    Assert-Equal 'C:\a;;%X%\y' (Get-PrestissimoPathWithoutEntry "C:\a;;$dir;%X%\y" $dir) 'everything else stays as it was'
    Assert-Equal 'C:\a' (Get-PrestissimoPathWithoutEntry 'C:\a' $dir) 'a PATH without it is unchanged'
    Assert-Equal '' (Get-PrestissimoPathWithoutEntry $dir $dir) 'the only entry leaves an empty PATH'
    Assert-Equal '' (Get-PrestissimoPathWithoutEntry '' $dir) 'an empty PATH stays empty'
    $original = 'C:\Windows;%LOCALAPPDATA%\Microsoft\WindowsApps;D:\tools'
    Assert-Equal $original (Get-PrestissimoPathWithoutEntry (Get-PrestissimoPathWithEntry $original $dir) $dir) 'adding then removing gives the original back'

    # Largest plausible PATH: 2,000 entries (about 100 KB, three times the 32,767-character limit
    # of an environment variable). Adding and removing must stay well under a second.
    $entries = New-Object System.Collections.Generic.List[string]
    for ($i = 0; $i -lt 2000; $i++) { $entries.Add("C:\Program Files\Vendor $i\Some Tool\bin") }
    $big = [string]::Join(';', $entries.ToArray())
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $withIt = Get-PrestissimoPathWithEntry $big $dir
    $withoutIt = Get-PrestissimoPathWithoutEntry $withIt $dir
    $again = Get-PrestissimoPathWithEntry $withIt $dir
    $watch.Stop()
    Assert-Equal "$big;$dir" $withIt 'a 2,000-entry PATH gains the entry'
    Assert-Equal $big $withoutIt 'a 2,000-entry PATH loses it again'
    Assert-Equal $withIt $again 'a 2,000-entry PATH is not changed twice'
    Assert-True ($watch.ElapsedMilliseconds -lt 1000) "2,000-entry PATH edits took $($watch.ElapsedMilliseconds) ms (budget 1000 ms)"

    # -- next steps -----------------------------------------------------------------------
    # `powershell -File .\install.ps1` runs in a child process, so the window it was typed in
    # keeps its old PATH: the steps say to open a new terminal, and give prestissimo.exe's full path.
    $steps = (Get-PrestissimoNextSteps -TokenOk $false -TargetDir $dir) -join "`n"
    Assert-True ($steps.Contains('Open a new terminal window first')) 'the next steps start in a new terminal'
    Assert-True ($steps.Contains("& `"$dir\prestissimo.exe`" setup")) 'the next steps give the full path for this window'
    Assert-True ($steps.Contains('  prestissimo setup ')) 'without a working token, the next steps start with prestissimo setup'
    Assert-True (-not $steps.Contains('If another terminal')) 'no hint that this window already finds am'
    $steps = (Get-PrestissimoNextSteps -TokenOk $true -TargetDir $dir) -join "`n"
    Assert-True (-not $steps.Contains('  prestissimo setup ')) 'with a working token, prestissimo setup is not a step'
    Assert-True ($steps.Contains("& `"$dir\prestissimo.exe`"")) 'the full path starts the player'
    Assert-True (-not $steps.Contains("prestissimo.exe`" setup")) 'and does not run setup'

    # -- where the programs come from -----------------------------------------------------
    $checkout = New-TestFolder 'checkout'
    [IO.File]::WriteAllText((Join-Path $checkout 'Cargo.toml'), '[workspace]')
    [IO.File]::WriteAllText((Join-Path $checkout 'build.ps1'), '')
    $download = New-TestFolder 'download'
    Assert-Equal (Join-Path $checkout 'target\release') (Get-PrestissimoSourceDir $checkout) 'a source checkout installs target\release'
    Assert-Equal $download (Get-PrestissimoSourceDir $download) 'a download installs the programs next to the script'
    $localDir = Join-Path $checkout 'target\release'
    $remoteDir = Join-Path $checkout 'target\x86_64-pc-windows-msvc\release'
    New-Item -ItemType Directory -Force -Path $localDir, $remoteDir | Out-Null
    New-FakePrograms $localDir 'local'
    New-FakePrograms $remoteDir 'remote'
    # Every program of a folder gets one time, as a build that relinks them all would.
    $setTimes = { param($dir, $time) foreach ($n in $script:PrestissimoPrograms) { (Get-Item -LiteralPath (Join-Path $dir $n)).LastWriteTimeUtc = [datetime]$time } }
    & $setTimes $localDir '2026-01-01T00:00:00Z'
    & $setTimes $remoteDir '2026-01-02T00:00:00Z'
    Assert-Equal $remoteDir (Get-PrestissimoSourceDir $checkout) 'a newer remote build is the one installed'
    & $setTimes $localDir '2026-01-03T00:00:00Z'
    Assert-Equal $localDir (Get-PrestissimoSourceDir $checkout) 'a newer local build is the one installed'
    # Only a program other than prestissimo.exe is newer: a remote build that relinked mcp alone.
    (Get-Item -LiteralPath (Join-Path $remoteDir 'prestissimo-mcp.exe')).LastWriteTimeUtc = [datetime]'2026-01-04T00:00:00Z'
    Assert-Equal $remoteDir (Get-PrestissimoSourceDir $checkout) 'a remote build that only relinked another program is the newer one'
    Remove-Item -LiteralPath (Join-Path $localDir 'prestissimo-start.exe')
    Assert-Equal $remoteDir (Get-PrestissimoSourceDir $checkout) 'a folder missing a program is not used'
    Remove-Item -LiteralPath $localDir, $remoteDir -Recurse -Force

    # -- copying the programs -------------------------------------------------------------
    $source = New-TestFolder 'source'
    $target = Join-Path $script:TempRoot 'Programs\prestissimo'
    New-FakePrograms $source 'v1'
    # An older release's prestissimo-relay.exe is in the folder: this release has none.
    New-Item -ItemType Directory -Force -Path $target | Out-Null
    [IO.File]::WriteAllText((Join-Path $target 'prestissimo-relay.exe'), 'v0 prestissimo-relay.exe')
    Install-PrestissimoFiles -SourceDir $source -TargetDir $target
    foreach ($name in @('prestissimo.exe', 'prestissimo-engine.exe', 'prestissimo-mcp.exe', 'prestissimo-start.exe')) {
        Assert-Equal "v1 $name" ([IO.File]::ReadAllText((Join-Path $target $name))) "$name is installed"
    }
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'prestissimo-relay.exe'))) 'an older release''s prestissimo-relay.exe is removed: the relay runs inside the player'
    New-FakePrograms $source 'v2'
    [IO.File]::WriteAllText((Join-Path $target 'prestissimo.exe.old-20260101000000000'), 'leftover')
    Install-PrestissimoFiles -SourceDir $source -TargetDir $target
    Assert-Equal 'v2 prestissimo.exe' ([IO.File]::ReadAllText((Join-Path $target 'prestissimo.exe'))) 'a reinstall replaces the programs'
    Assert-Equal 'v2 prestissimo.exe' ([IO.File]::ReadAllText((Join-Path $target 'prs.exe'))) 'prs is the same program as prestissimo, also after a reinstall'
    Assert-Equal 5 @(Get-ChildItem -LiteralPath $target).Count 'leftovers of an earlier install are cleaned up (four programs and prs)'

    $incomplete = New-TestFolder 'incomplete'
    [IO.File]::WriteAllText((Join-Path $incomplete 'prestissimo.exe'), 'x')
    $nowhere = Join-Path $script:TempRoot 'never-created'
    Assert-Throws { Install-PrestissimoFiles -SourceDir $incomplete -TargetDir $nowhere } '*prestissimo-engine.exe is missing*' 'a missing program stops the install'
    Assert-True (-not (Test-Path -LiteralPath $nowhere)) 'a stopped install creates nothing'

    # A running program cannot be deleted but is renamed out of the way. A copy of PING.EXE
    # stands in for a running prestissimo.exe.
    $running = Join-Path $script:TempRoot 'Running\prestissimo'
    New-Item -ItemType Directory -Force -Path $running | Out-Null
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\PING.EXE') -Destination (Join-Path $running 'prestissimo.exe')
    $ping = Start-Process -FilePath (Join-Path $running 'prestissimo.exe') -ArgumentList '-n', '30', '127.0.0.1' -WindowStyle Hidden -PassThru
    try {
        Start-Sleep -Milliseconds 300
        Install-PrestissimoFiles -SourceDir $source -TargetDir $running
        Assert-Equal 'v2 prestissimo.exe' ([IO.File]::ReadAllText((Join-Path $running 'prestissimo.exe'))) 'a running prestissimo.exe is replaced'
        Assert-Equal 1 @(Get-ChildItem -LiteralPath $running -Filter 'prestissimo.exe.old-*').Count 'the running one was renamed out of the way'
    }
    finally {
        Stop-Process -Id $ping.Id -Force -ErrorAction SilentlyContinue
        $ping.WaitForExit(5000) | Out-Null
    }

    # -- the claude.ai relay Worker's source --------------------------------------------------
    $relayRoot = New-TestFolder 'relay-checkout'
    Assert-True ($null -eq (Get-PrestissimoRelaySource $relayRoot)) 'no relay folder, no relay source'
    $relaySource = Join-Path $relayRoot 'relay'
    foreach ($dir in @('src', 'test', 'node_modules\wrangler', 'node_modules\.bin', '.wrangler\state', 'dist', 'src\node_modules\x')) {
        New-Item -ItemType Directory -Force -Path (Join-Path $relaySource $dir) | Out-Null
    }
    $relayFiles = @{
        'package.json' = '{}'; 'package-lock.json' = '{}'; 'wrangler.jsonc' = '{}'; 'README.md' = 'relay';
        'src\index.ts' = 'export default {}'; 'test\link.test.ts' = 'test'; '.gitignore' = 'node_modules/';
        '.dev.vars.example' = 'RELAY_SECRET='; '.dev.vars' = 'RELAY_SECRET=a-real-local-secret';
        '.dev.vars.production' = 'RELAY_SECRET=another'; '.env' = 'X=1'; '.env.local' = 'Y=2';
        'node_modules\wrangler\package.json' = '{}'; '.wrangler\state\kv.sqlite' = 'state'; 'dist\index.js' = 'built';
        'src\node_modules\x\y.js' = 'nested'
    }
    foreach ($name in $relayFiles.Keys) { [IO.File]::WriteAllText((Join-Path $relaySource $name), $relayFiles[$name]) }
    $old = (Get-Date).AddDays(-30)
    (Get-Item -LiteralPath (Join-Path $relaySource 'package-lock.json')).LastWriteTime = $old
    Assert-Equal $relaySource (Get-PrestissimoRelaySource $relayRoot) 'the relay source is found'

    $installed = Join-Path $script:TempRoot 'Programs\relay-target'
    New-Item -ItemType Directory -Force -Path (Join-Path $installed 'relay\node_modules\wrangler') | Out-Null
    [IO.File]::WriteAllText((Join-Path $installed 'relay\node_modules\wrangler\package.json'), 'installed by prestissimo connect')
    [IO.File]::WriteAllText((Join-Path $installed 'relay\stale.ts'), 'from an older prestissimo')
    Install-PrestissimoRelay -SourceDir $relaySource -TargetDir $installed
    $r = Join-Path $installed 'relay'
    foreach ($kept in @('package.json', 'package-lock.json', 'wrangler.jsonc', 'README.md', 'src\index.ts', 'test\link.test.ts', '.gitignore', '.dev.vars.example')) {
        Assert-True (Test-Path -LiteralPath (Join-Path $r $kept) -PathType Leaf) "the relay's $kept is installed"
    }
    foreach ($skipped in @('.dev.vars', '.dev.vars.production', '.env', '.env.local', '.wrangler', 'dist', 'src\node_modules')) {
        Assert-True (-not (Test-Path -LiteralPath (Join-Path $r $skipped))) "the relay's $skipped is not installed"
    }
    Assert-Equal 'installed by prestissimo connect' ([IO.File]::ReadAllText((Join-Path $r 'node_modules\wrangler\package.json'))) 'the packages prestissimo connect installed are kept'
    Assert-Equal 1 @(Get-ChildItem -LiteralPath (Join-Path $r 'node_modules') -Recurse -File).Count 'nothing of the source node_modules is copied'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $r 'stale.ts'))) 'files of an older install are replaced'
    Assert-True ([Math]::Abs(((Get-Item -LiteralPath (Join-Path $r 'package-lock.json')).LastWriteTime - $old).TotalSeconds) -lt 2) 'file times are kept (prestissimo connect compares them)'
    $text = ''
    foreach ($f in @(Get-ChildItem -LiteralPath $r -Recurse -File -Force)) { $text += [IO.File]::ReadAllText($f.FullName) }
    Assert-True (-not $text.Contains('a-real-local-secret')) 'no local secret reaches the install folder'

    Assert-True (Test-PrestissimoRelaySkipped 'node_modules') 'node_modules is skipped'
    Assert-True (Test-PrestissimoRelaySkipped '.env.production') '.env variants are skipped'
    Assert-True (-not (Test-PrestissimoRelaySkipped '.env.example')) 'templates are kept'
    Assert-True (-not (Test-PrestissimoRelaySkipped 'environment.ts')) 'names that only start like .env are kept'

    # Largest plausible source: a fully installed relay (5,000 package files) beside 300 source
    # files. The packages are never walked into, so the copy stays well under a few seconds.
    $bigRoot = New-TestFolder 'relay-big'
    $big = Join-Path $bigRoot 'relay'
    for ($d = 0; $d -lt 50; $d++) {
        $pkg = Join-Path $big "node_modules\pkg$d"
        New-Item -ItemType Directory -Force -Path $pkg | Out-Null
        for ($i = 0; $i -lt 100; $i++) { [IO.File]::WriteAllText((Join-Path $pkg "f$i.js"), 'x') }
    }
    for ($d = 0; $d -lt 10; $d++) {
        $src = Join-Path $big "src\area$d"
        New-Item -ItemType Directory -Force -Path $src | Out-Null
        for ($i = 0; $i -lt 30; $i++) { [IO.File]::WriteAllText((Join-Path $src "m$i.ts"), 'export {}') }
    }
    [IO.File]::WriteAllText((Join-Path $big 'package.json'), '{}')
    $bigTarget = Join-Path $script:TempRoot 'Programs\relay-big-target'
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Install-PrestissimoRelay -SourceDir $big -TargetDir $bigTarget
    $watch.Stop()
    Assert-Equal 301 @(Get-ChildItem -LiteralPath (Join-Path $bigTarget 'relay') -Recurse -File).Count 'every source file and no package file is installed'
    Assert-True ($watch.ElapsedMilliseconds -lt 10000) "installing the relay beside 5,000 package files took $($watch.ElapsedMilliseconds) ms (budget 10000 ms)"

    # -- the Run values: the player's for claude.ai, and the one an older release left for prestissimo-relay
    $dir = 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo'
    Assert-True (Test-PrestissimoRunValueOurs "`"$dir\prestissimo-start.exe`"" $dir) 'the quoted prestissimo-start.exe of this install is ours'
    Assert-True (Test-PrestissimoRunValueOurs "`"$($dir.ToUpper())\PRESTISSIMO-START.EXE`"" $dir) 'case does not matter'
    Assert-True (Test-PrestissimoRunValueOurs 'C:\prestissimo\prestissimo-start.exe --flag' 'C:\prestissimo') 'an unquoted path with arguments'
    Assert-True (-not (Test-PrestissimoRunValueOurs "`"D:\other\prestissimo-start.exe`"" $dir)) 'another install is not ours'
    Assert-True (-not (Test-PrestissimoRunValueOurs "`"$dir\prestissimo.exe`"" $dir)) 'another program is not ours'
    Assert-True (-not (Test-PrestissimoRunValueOurs '' $dir)) 'no value is not ours'
    Assert-True (-not (Test-PrestissimoRunValueOurs "`"$dir\prestissimo-start.exe" $dir)) 'a broken quote is not ours'
    Assert-True (Test-PrestissimoRunValueOurs "`"$dir\prestissimo-relay.exe`"" $dir 'prestissimo-relay.exe') 'an older release''s value for prestissimo-relay.exe of this install is told the same way'
    Assert-True (-not (Test-PrestissimoRunValueOurs "`"$dir\prestissimo-relay.exe`"" $dir)) 'and is not the player''s'
    Assert-Equal "`"$dir\prestissimo-start.exe`"" (Get-PrestissimoRunCommand -TargetDir $dir) 'the player''s value runs the starter, quoted'
    Assert-Equal 'prestissimo' $script:PrestissimoRunValue 'the value prestissimo connect claude-web sets (crates/tui/src/setup.rs, RUN_VALUE)'
    Assert-Equal 'prestissimo-relay' $script:PrestissimoOldRunValue 'the value an older release set (OLD_RUN_VALUE)'

    # An older release's value for this install's prestissimo-relay is replaced by the player's; one for
    # another folder's, or none, is left alone. The registry is a table here.
    $script:RunTable = @{}
    & {
        function Get-PrestissimoRunValue { param([string]$Name) return $script:RunTable[$Name] }
        function Set-PrestissimoRunValue { param([string]$Name, [string]$Value) $script:RunTable[$Name] = $Value }
        function Remove-PrestissimoRunValue { param([string]$Name) $script:RunTable.Remove($Name) }
        Assert-True (-not (Update-PrestissimoRunValue -TargetDir $dir)) 'no older value, nothing to replace'
        Assert-Equal 0 $script:RunTable.Count 'and nothing is set'
        $script:RunTable['prestissimo-relay'] = '"D:\other\prestissimo-relay.exe"'
        Assert-True (-not (Update-PrestissimoRunValue -TargetDir $dir)) 'another folder''s value is left alone'
        Assert-Equal '"D:\other\prestissimo-relay.exe"' $script:RunTable['prestissimo-relay'] 'as it was'
        $script:RunTable['prestissimo-relay'] = "`"$dir\prestissimo-relay.exe`""
        Assert-True (Update-PrestissimoRunValue -TargetDir $dir) 'this install''s older value is replaced'
        Assert-True (-not $script:RunTable.ContainsKey('prestissimo-relay')) 'the older value is gone'
        Assert-Equal "`"$dir\prestissimo-start.exe`"" $script:RunTable['prestissimo'] 'and Windows starts the player at sign-in instead'
    }

    # -- an update while an older release's prestissimo-relay runs -------------------------------
    # Stop-PrestissimoRelay, Start-PrestissimoRelay, Start-PrestissimoStarter and Update-PrestissimoRunValue
    # are replaced, inside each block only, by stubs that record what happened (no real
    # prestissimo-relay is stopped or started, and no Run value is touched).
    $update = New-TestFolder 'update-source'
    New-FakePrograms $update 'v3'
    $updateTarget = Join-Path $script:TempRoot 'Programs\update-target'
    New-Item -ItemType Directory -Force -Path $updateTarget | Out-Null
    [IO.File]::WriteAllText((Join-Path $updateTarget 'prestissimo-relay.exe'), 'v2 prestissimo-relay.exe')
    $events = New-Object System.Collections.Generic.List[string]
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) $events.Add('stop'); return $true }
        function Start-PrestissimoRelay { param([string]$TargetDir) $events.Add('start-relay') }
        function Update-PrestissimoRunValue { param([string]$TargetDir) $events.Add('run-value'); return $true }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @() }
        function Test-PrestissimoElevated { return $false }
        function Start-PrestissimoStarter { param([string]$TargetDir) $events.Add('start-player-for-claude') }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource $relaySource | Out-Null
    }
    Assert-Equal 'stop,run-value,start-player-for-claude' ($events -join ',') 'an older prestissimo-relay is stopped, its sign-in entry replaced, and the player started for claude.ai'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $updateTarget 'prestissimo-relay.exe'))) 'its program is removed'
    Assert-Equal 'v3 prestissimo-start.exe' ([IO.File]::ReadAllText((Join-Path $updateTarget 'prestissimo-start.exe'))) 'the starter is in place'
    Assert-True (Test-Path -LiteralPath (Join-Path $updateTarget 'relay\package.json') -PathType Leaf) 'and the relay Worker'

    # With a player running too: the new player takes over from it (and starts its relay); nothing
    # else is started.
    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) $events.Add('stop'); return $true }
        function Start-PrestissimoRelay { param([string]$TargetDir) $events.Add('start-relay') }
        function Update-PrestissimoRunValue { param([string]$TargetDir) $events.Add('run-value'); return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @(1234) }
        function Test-PrestissimoElevated { return $false }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player') }
        function Start-PrestissimoStarter { param([string]$TargetDir) $events.Add('start-player-for-claude') }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'stop,run-value,start-player' ($events -join ',') 'with a player running, the new player takes over and runs the relay'

    # A copy that fails before the programs are all in place starts the older prestissimo-relay again,
    # as it was, and no player.
    [IO.File]::WriteAllText((Join-Path $updateTarget 'prestissimo-relay.exe'), 'v2 prestissimo-relay.exe')
    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) $events.Add('stop'); return $true }
        function Start-PrestissimoRelay { param([string]$TargetDir) $events.Add('start-relay') }
        function Update-PrestissimoRunValue { param([string]$TargetDir) $events.Add('run-value'); return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @() }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) throw 'the copy failed' }
        function Start-PrestissimoStarter { param([string]$TargetDir) $events.Add('start-player-for-claude') }
        try { Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource $relaySource | Out-Null }
        catch { $events.Add("threw: $($_.Exception.Message)") }
    }
    Assert-Equal 'stop,start-relay,threw: the copy failed' ($events -join ',') 'a failed copy leaves claude.ai linked through the older prestissimo-relay, then reports the failure'

    # The programs are in place but the relay Worker's copy fails: the player is started all the same.
    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) $events.Add('stop'); return $true }
        function Start-PrestissimoRelay { param([string]$TargetDir) $events.Add('start-relay') }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @() }
        function Test-PrestissimoElevated { return $false }
        function Install-PrestissimoRelay { param([string]$SourceDir, [string]$TargetDir) throw 'the relay copy failed' }
        function Start-PrestissimoStarter { param([string]$TargetDir) $events.Add('start-player-for-claude') }
        try { Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource $relaySource | Out-Null }
        catch { $events.Add("threw: $($_.Exception.Message)") }
    }
    Assert-Equal 'stop,start-player-for-claude,threw: the relay copy failed' ($events -join ',') 'a failed relay Worker copy still starts the player for claude.ai, then reports the failure'

    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) $events.Add('stop'); return $true }
        function Start-PrestissimoRelay { param([string]$TargetDir) $events.Add('start-relay') }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @() }
        try { Update-PrestissimoInstallFolder -SourceDir $incomplete -TargetDir $updateTarget -RelaySource $relaySource | Out-Null }
        catch { $events.Add("threw: $($_.Exception.Message)") }
    }
    Assert-True (($events -join ',') -like 'threw: prestissimo-engine.exe is missing*') "a missing program stops the update before prestissimo-relay is touched ($($events -join ','))"

    # No older prestissimo-relay running and no player: nothing is started.
    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) $events.Add('stop'); return $false }
        function Start-PrestissimoRelay { param([string]$TargetDir) $events.Add('start-relay') }
        function Update-PrestissimoRunValue { param([string]$TargetDir) $events.Add('run-value'); return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @() }
        function Start-PrestissimoStarter { param([string]$TargetDir) $events.Add('start-player-for-claude') }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'stop,run-value' ($events -join ',') 'with nothing running, nothing is started'

    # A Run value that cannot be updated does not fail the install.
    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) $events.Add('run-value'); throw 'access denied' }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) return @() }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'run-value' ($events -join ',') 'a Run value that cannot be updated is said, and the install goes on'

    # -- which processes are players of this install ------------------------------------------
    # The rule runs on plain records (Name, ExecutablePath, CommandLine); no real process is looked at.
    $pdir = 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo'
    function New-FakeProcess {
        param([string]$Name, [string]$Path, [string]$CommandLine)
        return [pscustomobject]@{ Name = $Name; ExecutablePath = $Path; CommandLine = $CommandLine }
    }
    function Get-FakePlayerCount {
        param($Record)
        return @(Select-PrestissimoPlayerProcess -TargetDir $pdir -Processes @($Record)).Count
    }
    Assert-Equal 1 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`" --headless")) 'a headless prestissimo.exe from the install folder is a player'
    Assert-Equal 1 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`" --headless --ready ready-1")) 'a player with more arguments after --headless is a player'
    Assert-Equal 1 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "$pdir\prestissimo.exe --headless")) 'an unquoted command line is a player'
    Assert-Equal 1 (Get-FakePlayerCount (New-FakeProcess 'prs.exe' "$pdir\prs.exe" "`"$pdir\prs.exe`" --headless --ready ready-1")) 'a headless prs.exe from the install folder is a player (a window started with prs starts it so)'
    Assert-Equal 1 (Get-FakePlayerCount (New-FakeProcess 'PRS.EXE' "$($pdir.ToUpper())\PRS.EXE" "$($pdir.ToUpper())\PRS.EXE --headless")) 'case does not matter'
    Assert-Equal 1 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`" --ready ready-1 --headless")) '--headless as the last word is a player'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`"")) 'a window (no --headless) is not a player'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prs.exe' "$pdir\prs.exe" "`"$pdir\prs.exe`" audiobooks")) 'a window started on a plugin is not a player'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' 'D:\other\prestissimo.exe' '"D:\other\prestissimo.exe" --headless')) 'a player from another folder is not ours'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "${pdir}2\prestissimo.exe" "`"${pdir}2\prestissimo.exe`" --headless")) 'a player from a folder with a longer name is not ours'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`" --headless-x")) '--headless-x is not --headless'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`" x--headless")) 'x--headless is not --headless'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" $null)) 'a process whose command line cannot be read is not a player'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo.exe' $null "prestissimo.exe --headless")) 'a process whose path cannot be read is not a player'
    Assert-Equal 0 (Get-FakePlayerCount (New-FakeProcess 'prestissimo-engine.exe' "$pdir\prestissimo-engine.exe" "`"$pdir\prestissimo-engine.exe`" serve --headless")) 'another program of the install is not a player'
    $mixed = @(
        (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`""),
        (New-FakeProcess 'prestissimo.exe' "$pdir\prestissimo.exe" "`"$pdir\prestissimo.exe`" --headless"),
        (New-FakeProcess 'prs.exe' "$pdir\prs.exe" "`"$pdir\prs.exe`" --headless")
    )
    Assert-Equal 2 @(Select-PrestissimoPlayerProcess -TargetDir $pdir -Processes $mixed).Count 'every player is found among other processes'
    Assert-Equal 0 @(Select-PrestissimoPlayerProcess -TargetDir $pdir -Processes @()).Count 'no processes, no player'
    Assert-Equal 0 @(Select-PrestissimoPlayerProcess -TargetDir $pdir -Processes $null).Count 'no list, no player'

    # -- an install while a player runs ------------------------------------------------------
    # Get-PrestissimoRunningPlayer, Install-PrestissimoFiles, Start-PrestissimoPlayer and
    # Test-PrestissimoElevated are replaced, inside each block only, by stubs that record what happened.
    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) $events.Add('find'); return @(1234) }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) $events.Add('install') }
        function Test-PrestissimoElevated { return $false }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player') }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'find,install,start-player' ($events -join ',') 'a running player is noted before the copy and started once after it'

    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) $events.Add('find'); return @() }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) $events.Add('install') }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player') }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'find,install' ($events -join ',') 'with no player running, none is started'

    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) $events.Add('find'); return @(1234) }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) $events.Add('install'); throw 'the copy failed' }
        function Test-PrestissimoElevated { return $false }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player') }
        try { Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null }
        catch { $events.Add("threw: $($_.Exception.Message)") }
    }
    Assert-Equal 'find,install,threw: the copy failed' ($events -join ',') 'a copy of the programs that failed leaves the running player alone'

    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) $events.Add('find'); return @(1234) }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) $events.Add('install') }
        function Install-PrestissimoRelay { param([string]$SourceDir, [string]$TargetDir) $events.Add('relay-source'); throw 'the relay copy failed' }
        function Test-PrestissimoElevated { return $false }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player') }
        try { Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource $relaySource | Out-Null }
        catch { $events.Add("threw: $($_.Exception.Message)") }
    }
    Assert-Equal 'find,install,relay-source,start-player,threw: the relay copy failed' ($events -join ',') 'the programs are in place, so a failed relay Worker copy still starts the new player'

    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) $events.Add('find'); return @(1234) }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) $events.Add('install') }
        function Test-PrestissimoElevated { $events.Add('elevated?'); return $true }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player') }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'find,install,elevated?' ($events -join ',') 'an installer that runs as an administrator starts no player'

    $events.Clear()
    & {
        function Stop-PrestissimoRelay { param([string]$TargetDir) return $false }
        function Update-PrestissimoRunValue { param([string]$TargetDir) return $false }
        function Get-PrestissimoRunningPlayer { param([string]$TargetDir) $events.Add('find'); return @(1234) }
        function Install-PrestissimoFiles { param([string]$SourceDir, [string]$TargetDir) $events.Add('install') }
        function Test-PrestissimoElevated { return $false }
        function Start-PrestissimoPlayer { param([string]$TargetDir) $events.Add('start-player'); throw 'no start' }
        Update-PrestissimoInstallFolder -SourceDir $update -TargetDir $updateTarget -RelaySource '' | Out-Null
    }
    Assert-Equal 'find,install,start-player' ($events -join ',') 'a player that cannot be started does not fail the install'

    # -- starting a program apart from the installer: what is asked of WMI ------------------------------
    # The two CIM cmdlets are replaced, inside each block only, by stubs that record the call and answer
    # with the next return value of the queue. Win32_Process.Create puts the program in the WMI provider
    # host's job and gives it that host's environment unless the call says otherwise, so the call must
    # ask to break away from the job (16777216), start a new process group (512), and carry the
    # installer's own environment as Unicode (1024).
    $env:PRESTISSIMO_INSTALL_TEST = 'spaced value=with equals'
    try {
        $environment = @(Get-PrestissimoEnvironmentBlock)
        $expectedEnvironment = @(foreach ($item in Get-ChildItem -Path env:) { $item.Name + '=' + $item.Value })
        # Names only in a message: the values of an environment can be secrets.
        $missingFromBlock = @($expectedEnvironment | Where-Object { $environment -cnotcontains $_ } | ForEach-Object { $_.Substring(0, $_.IndexOf('=')) })
        Assert-Equal 0 $missingFromBlock.Count "the environment block holds every variable of this process (missing: $($missingFromBlock -join ', '))"
        Assert-Equal $expectedEnvironment.Count $environment.Count 'and each only once'
        Assert-True ($environment -ccontains 'PRESTISSIMO_INSTALL_TEST=spaced value=with equals') 'a value that holds a space and an equals sign is kept whole'
        $orderBroken = @()
        for ($i = 1; $i -lt $environment.Count; $i++) {
            $before = $environment[$i - 1].Substring(0, $environment[$i - 1].IndexOf('='))
            $after = $environment[$i].Substring(0, $environment[$i].IndexOf('='))
            if ([StringComparer]::OrdinalIgnoreCase.Compare($before, $after) -gt 0) { $orderBroken += "$before > $after" }
        }
        Assert-Equal 0 $orderBroken.Count "the block is sorted by name, as Windows asks ($($orderBroken -join ', '))"
    }
    finally { Remove-Item -LiteralPath Env:\PRESTISSIMO_INSTALL_TEST -ErrorAction SilentlyContinue }

    $sent = New-Object System.Collections.Generic.List[object]
    $answers = New-Object System.Collections.Generic.Queue[int]
    $env:PRESTISSIMO_INSTALL_TEST = 'spaced value=with equals'
    try {
        $answers.Enqueue(0)
        $sent.Clear()
        & {
            function New-CimInstance { [CmdletBinding()] param([string]$ClassName, [switch]$ClientOnly, [hashtable]$Property) return [pscustomobject]@{ ClassName = $ClassName; Property = $Property } }
            function Invoke-CimMethod {
                [CmdletBinding()] param([string]$ClassName, [string]$MethodName, [hashtable]$Arguments)
                $sent.Add($Arguments)
                return [pscustomobject]@{ ReturnValue = $answers.Dequeue() }
            }
            & $script:RealStartDetached -FilePath 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo\prestissimo.exe' -Arguments '--headless' -WorkingDirectory 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo'
        }
        Assert-Equal 1 $sent.Count 'a program that starts is asked of WMI once'
        if ($sent.Count -ge 1) {
            $call = $sent[0]
            $startup = $call['ProcessStartupInformation']
            Assert-Equal '"C:\Users\Jane Doe\AppData\Local\Programs\prestissimo\prestissimo.exe" --headless' $call['CommandLine'] 'the program is quoted and its arguments follow'
            Assert-Equal 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo' $call['CurrentDirectory'] 'it starts in the install folder'
            Assert-Equal 'Win32_ProcessStartup' $startup.ClassName 'the start-up settings are a Win32_ProcessStartup'
            Assert-Equal 0 $startup.Property['ShowWindow'] 'it has no window'
            Assert-True ($startup.Property['CreateFlags'] -is [uint32]) 'the creation flags are a uint32'
            Assert-Equal ([uint32](16777216 -bor 512 -bor 1024)) $startup.Property['CreateFlags'] 'it breaks away from the WMI provider host job, gets a process group of its own and a Unicode environment'
            $givenEnvironment = @($startup.Property['EnvironmentVariables'])
            Assert-True ($startup.Property['EnvironmentVariables'] -is [string[]]) 'the environment is a list of strings'
            Assert-True ($givenEnvironment -ccontains 'PRESTISSIMO_INSTALL_TEST=spaced value=with equals') 'the installer''s own environment goes to the program (a variable set here is there)'
            Assert-Equal @(Get-PrestissimoEnvironmentBlock).Count $givenEnvironment.Count 'all of it'
        }

        # A job that forbids breaking away refuses the flag (access denied): start it inside that job then,
        # as spawn_detached does. Any other answer is an error and is not tried again.
        $answers.Enqueue(2); $answers.Enqueue(0)
        $sent.Clear()
        & {
            function New-CimInstance { [CmdletBinding()] param([string]$ClassName, [switch]$ClientOnly, [hashtable]$Property) return [pscustomobject]@{ ClassName = $ClassName; Property = $Property } }
            function Invoke-CimMethod {
                [CmdletBinding()] param([string]$ClassName, [string]$MethodName, [hashtable]$Arguments)
                $sent.Add($Arguments)
                return [pscustomobject]@{ ReturnValue = $answers.Dequeue() }
            }
            & $script:RealStartDetached -FilePath 'C:\p\prestissimo.exe' -Arguments '--headless' -WorkingDirectory 'C:\p'
        }
        Assert-Equal 2 $sent.Count 'a refused breakaway is tried once more'
        if ($sent.Count -eq 2) {
            Assert-Equal ([uint32](16777216 -bor 512 -bor 1024)) $sent[0]['ProcessStartupInformation'].Property['CreateFlags'] 'the first try asks to break away'
            Assert-Equal ([uint32](512 -bor 1024)) $sent[1]['ProcessStartupInformation'].Property['CreateFlags'] 'the second does not'
            Assert-Equal $sent[0]['CommandLine'] $sent[1]['CommandLine'] 'both start the same program'
            Assert-Equal @($sent[0]['ProcessStartupInformation'].Property['EnvironmentVariables']).Count @($sent[1]['ProcessStartupInformation'].Property['EnvironmentVariables']).Count 'with the same environment'
        }

        $answers.Enqueue(2); $answers.Enqueue(2)
        $sent.Clear()
        Assert-Throws {
            & {
                function New-CimInstance { [CmdletBinding()] param([string]$ClassName, [switch]$ClientOnly, [hashtable]$Property) return [pscustomobject]@{ ClassName = $ClassName; Property = $Property } }
                function Invoke-CimMethod {
                    [CmdletBinding()] param([string]$ClassName, [string]$MethodName, [hashtable]$Arguments)
                    $sent.Add($Arguments)
                    return [pscustomobject]@{ ReturnValue = $answers.Dequeue() }
                }
                & $script:RealStartDetached -FilePath 'C:\p\prestissimo.exe' -WorkingDirectory 'C:\p'
            }
        } '*did not start*code 2*' 'access denied with and without the breakaway is an error'
        Assert-Equal 2 $sent.Count 'and it was tried twice, no more'

        $answers.Enqueue(9)
        $sent.Clear()
        Assert-Throws {
            & {
                function New-CimInstance { [CmdletBinding()] param([string]$ClassName, [switch]$ClientOnly, [hashtable]$Property) return [pscustomobject]@{ ClassName = $ClassName; Property = $Property } }
                function Invoke-CimMethod {
                    [CmdletBinding()] param([string]$ClassName, [string]$MethodName, [hashtable]$Arguments)
                    $sent.Add($Arguments)
                    return [pscustomobject]@{ ReturnValue = $answers.Dequeue() }
                }
                & $script:RealStartDetached -FilePath 'C:\p\missing.exe' -WorkingDirectory 'C:\p'
            }
        } '*did not start*code 9*' 'a program that is not there is an error'
        Assert-Equal 1 $sent.Count 'and is not tried again without the breakaway'
        Assert-Equal 0 $answers.Count 'every answer of the stub was used'
    }
    finally { Remove-Item -LiteralPath Env:\PRESTISSIMO_INSTALL_TEST -ErrorAction SilentlyContinue }

    # -- real processes: looking for a player, and starting a program apart from the installer ------------
    Add-Type -Namespace PrestissimoTest -Name Job -MemberDefinition '[DllImport("kernel32.dll", SetLastError = true)] public static extern bool IsProcessInJob(IntPtr process, IntPtr job, out bool result);'
    # A copy of CMD.EXE named prestissimo.exe (and prs.exe) stands in for a running player: its command
    # line ends with --headless. They live in a folder of their own, so a real player is never found.
    $realDir = New-TestFolder 'RealPlayers'
    foreach ($name in @('prestissimo.exe', 'prs.exe')) {
        $stand = Join-Path $realDir $name
        Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\cmd.exe') -Destination $stand
        $proc = Start-Process -FilePath $stand -ArgumentList '/c ping -n 8 127.0.0.1 >nul & rem --headless' -WindowStyle Hidden -PassThru
        try {
            $reported = $null
            for ($i = 0; $i -lt 50 -and -not $reported; $i++) {
                $record = Get-CimInstance -ClassName Win32_Process -Filter "ProcessId = $($proc.Id)"
                if ($record -and $record.ExecutablePath) { $reported = $record.ExecutablePath } else { Start-Sleep -Milliseconds 100 }
            }
            Assert-True ([bool]$reported) "Windows reports the path of a running $name"
            if ($reported) {
                $found = @(& $script:RealGetRunningPlayer -TargetDir (Split-Path -Parent $reported))
                Assert-Equal 1 $found.Count "the lookup finds a running headless $name of the install folder"
                if ($found.Count -eq 1) { Assert-Equal $proc.Id $found[0].ProcessId "and it is the one started here ($name)" }
                Assert-Equal 0 @(& $script:RealGetRunningPlayer -TargetDir (Join-Path $realDir 'elsewhere')).Count "$name of another folder is not found"
            }
        }
        finally {
            Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
            $proc.WaitForExit(5000) | Out-Null
        }
    }

    # A copy of PING.EXE stands in for the player, started by the real Start-PrestissimoDetached: it runs,
    # is not a child of this process, is in no job (WMI's provider host job would hold it to its quotas),
    # and a program Windows cannot start is an error. An error of the start is a failure of the test, not
    # the end of the run.
    $apart = New-TestFolder 'Apart'
    $apartName = 'apart-' + [guid]::NewGuid().ToString('N').Substring(0, 8) + '.exe'
    $apartExe = Join-Path $apart $apartName
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\PING.EXE') -Destination $apartExe
    $apartError = $null
    try { & $script:RealStartDetached -FilePath $apartExe -Arguments '-n 20 127.0.0.1' -WorkingDirectory $apart }
    catch { $apartError = $_.Exception.Message }
    Assert-True ($null -eq $apartError) "the real Start-PrestissimoDetached starts a program ($apartError)"
    $started = @()
    if ($null -eq $apartError) {
        for ($i = 0; $i -lt 50 -and $started.Count -eq 0; $i++) {
            $started = @(Get-CimInstance -ClassName Win32_Process -Filter "Name = '$apartName'")
            if ($started.Count -eq 0) { Start-Sleep -Milliseconds 100 }
        }
    }
    try {
        if ($null -eq $apartError) {
            Assert-Equal 1 $started.Count 'a program started apart from the installer runs'
        }
        if ($started.Count -eq 1) {
            Assert-True ($started[0].ParentProcessId -ne $PID) 'and is not a child of the installer'
            Assert-True ($started[0].CommandLine -like '*127.0.0.1') 'and it got its arguments'
            $handle = Get-Process -Id $started[0].ProcessId
            $inJob = $true
            $asked = [PrestissimoTest.Job]::IsProcessInJob($handle.Handle, [IntPtr]::Zero, [ref]$inJob)
            Assert-True $asked 'Windows says whether it is in a job'
            Assert-True ($asked -and -not $inJob) 'and it is in no job (it broke away from the WMI provider host job)'
        }
    }
    finally {
        foreach ($p in $started) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
    }
    Assert-Throws { & $script:RealStartDetached -FilePath (Join-Path $apart 'missing.exe') -WorkingDirectory $apart } '*did not start*' 'a program Windows cannot start is an error'

    # The started program gets this installer's environment, not the WMI provider host's. The player builds
    # its control pipe name from USERNAME and finds its token and data under APPDATA and LOCALAPPDATA, and
    # the relay refuses to start without APPDATA. A copy of CMD.EXE writes `set` to a file.
    $envName = 'env-' + [guid]::NewGuid().ToString('N').Substring(0, 8) + '.exe'
    $envExe = Join-Path $apart $envName
    $envFile = Join-Path $apart 'environment.txt'
    Copy-Item -LiteralPath (Join-Path $env:SystemRoot 'System32\cmd.exe') -Destination $envExe
    $env:PRESTISSIMO_INSTALL_TEST = 'spaced value=with equals'
    try {
        $envError = $null
        try { & $script:RealStartDetached -FilePath $envExe -Arguments "/c set > `"$envFile`"" -WorkingDirectory $apart }
        catch { $envError = $_.Exception.Message }
        Assert-True ($null -eq $envError) "the real Start-PrestissimoDetached starts a copy of CMD.EXE ($envError)"
        if ($null -eq $envError) {
            for ($i = 0; $i -lt 100 -and @(Get-CimInstance -ClassName Win32_Process -Filter "Name = '$envName'").Count -gt 0; $i++) { Start-Sleep -Milliseconds 100 }
            Assert-True (Test-Path -LiteralPath $envFile -PathType Leaf) 'the started program wrote its environment'
            if (Test-Path -LiteralPath $envFile -PathType Leaf) {
                $oem = [Text.Encoding]::GetEncoding([Globalization.CultureInfo]::CurrentCulture.TextInfo.OEMCodePage)
                $seen = @{}
                foreach ($line in [IO.File]::ReadAllLines($envFile, $oem)) {
                    $at = $line.IndexOf('=')
                    if ($at -gt 0) { $seen[$line.Substring(0, $at)] = $line.Substring($at + 1) }
                }
                # Names only in a message: the values are the user's.
                foreach ($name in @('USERNAME', 'APPDATA', 'LOCALAPPDATA', 'PRESTISSIMO_INSTALL_TEST')) {
                    $expected = [Environment]::GetEnvironmentVariable($name)
                    Assert-True ($seen.ContainsKey($name) -and ($seen[$name] -ceq $expected)) "the started program has this installer's $name"
                }
            }
        }
    }
    finally {
        Remove-Item -LiteralPath Env:\PRESTISSIMO_INSTALL_TEST -ErrorAction SilentlyContinue
        foreach ($p in @(Get-CimInstance -ClassName Win32_Process -Filter "Name = '$envName'")) { Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue }
    }

    # -- uninstalling ---------------------------------------------------------------------
    Install-PrestissimoRelay -SourceDir $relaySource -TargetDir $target
    New-Item -ItemType Directory -Force -Path (Join-Path $target 'relay\node_modules\wrangler') | Out-Null
    [IO.File]::WriteAllText((Join-Path $target 'relay\node_modules\wrangler\package.json'), '{}')
    [IO.File]::WriteAllText((Join-Path $target 'notes.txt'), 'the user put this here')
    [IO.File]::WriteAllText((Join-Path $target 'prestissimo-relay.exe'), 'left by an older release')
    Assert-True (-not (Uninstall-PrestissimoFiles -TargetDir $target)) 'a folder holding other files stays'
    Assert-True (Test-Path -LiteralPath (Join-Path $target 'notes.txt')) 'files prestissimo did not put there are kept'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'prestissimo.exe'))) 'the programs are removed'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'prestissimo-start.exe'))) 'the starter is removed'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'prestissimo-relay.exe'))) 'an older release''s prestissimo-relay is removed too'
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $target 'relay'))) 'the relay folder (its packages too) is removed'
    Remove-Item -LiteralPath (Join-Path $target 'notes.txt')
    Assert-True (Uninstall-PrestissimoFiles -TargetDir $target) 'an emptied folder is removed'
    Assert-True (-not (Test-Path -LiteralPath $target)) 'the install folder is gone'
    Assert-True (Uninstall-PrestissimoFiles -TargetDir $target) 'uninstalling twice is fine'
    Assert-True (Uninstall-PrestissimoFiles -TargetDir $running) 'leftovers of a running program are removed too'

    # -- user data ------------------------------------------------------------------------
    $roaming = New-TestFolder 'Roaming\prestissimo'
    $local = New-TestFolder 'Local\prestissimo'
    [IO.File]::WriteAllText((Join-Path $roaming 'user-token.txt'), 'not a real token')
    [IO.File]::WriteAllText((Join-Path $local 'library.db'), 'x')
    $other = New-TestFolder 'Roaming\Important'
    Assert-Throws { Remove-PrestissimoData -Folders @($other) } '*not a prestissimo folder*' 'only folders named prestissimo are deleted'
    Assert-True (Test-Path -LiteralPath $other) 'the other folder is untouched'
    Remove-PrestissimoData -Folders @($roaming, $local, (Join-Path $script:TempRoot 'Missing\prestissimo'))
    Assert-True (-not (Test-Path -LiteralPath $roaming) -and -not (Test-Path -LiteralPath $local)) '-RemoveData deletes both data folders'

    # -- the one-line install (irm ... | iex) ------------------------------------------------------
    Assert-Equal 'web' (Get-PrestissimoInstallMode '') 'run through iex (no script folder): download the release'
    $checkout = New-TestFolder 'checkout'
    [IO.File]::WriteAllText((Join-Path $checkout 'Cargo.toml'), '[workspace]')
    [IO.File]::WriteAllText((Join-Path $checkout 'build.ps1'), '')
    Assert-Equal 'source' (Get-PrestissimoInstallMode $checkout) 'a source checkout builds'
    $unpacked = New-TestFolder 'unpacked'
    New-FakePrograms $unpacked 'v1'
    Assert-Equal 'folder' (Get-PrestissimoInstallMode $unpacked) 'the programs beside the script are installed as they are'
    $lonely = New-TestFolder 'lonely'
    Assert-Equal 'web' (Get-PrestissimoInstallMode $lonely) 'install.ps1 alone downloads the release'
    $hash = 'a' * 64
    Assert-Equal $hash.ToUpperInvariant() (Get-PrestissimoExpectedHash "$hash  prestissimo-windows-x64.zip`n") 'the hash of a sha256sum line'
    Assert-Equal $hash.ToUpperInvariant() (Get-PrestissimoExpectedHash ([string][char]0xFEFF + $hash)) 'a byte order mark and a bare hash'
    Assert-Equal '' (Get-PrestissimoExpectedHash '<html>Not Found</html>') 'a page that is no checksum gives none (the install stops)'
    Assert-Equal '' (Get-PrestissimoExpectedHash '') 'nothing gives none'

    # -- the Start menu entry ------------------------------------------------------------------
    $dir = 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo'
    $wt = 'C:\Users\Jane Doe\AppData\Local\Microsoft\WindowsApps\wt.exe'
    $spec = Get-PrestissimoShortcutSpec -TargetDir $dir -WindowsTerminal $wt
    Assert-Equal $wt $spec.Target 'with Windows Terminal the entry starts it'
    Assert-Equal "-w new --title Prestissimo `"$dir\prestissimo.exe`"" $spec.Arguments 'in a new window running prestissimo (quoted path)'
    $spec = Get-PrestissimoShortcutSpec -TargetDir $dir -WindowsTerminal ''
    Assert-Equal "$dir\prestissimo.exe" $spec.Target 'without Windows Terminal it starts prestissimo itself'
    Assert-Equal '' $spec.Arguments 'with no arguments'
    $lnkDir = New-TestFolder 'StartMenu'
    $lnk = Join-Path $lnkDir 'Prestissimo.lnk'
    Install-PrestissimoShortcut -TargetDir $dir -ShortcutPath $lnk -WindowsTerminal $wt
    $read = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
    Assert-Equal $wt $read.TargetPath 'the saved entry points at Windows Terminal'
    Assert-Equal "-w new --title Prestissimo `"$dir\prestissimo.exe`"" $read.Arguments 'with the arguments that open prestissimo'
    Remove-PrestissimoShortcut -ShortcutPath $lnk
    Assert-True (-not (Test-Path -LiteralPath $lnk)) 'uninstalling removes the entry'
    Remove-PrestissimoShortcut -ShortcutPath $lnk
    Assert-True $true 'removing it twice is fine'

    # -- why a program would not start -----------------------------------------------------------
    # The sentences are the Rust ones: the file that holds them is read here, and a test in that
    # crate reads install.ps1, so a sentence or a code that differs fails one of the two.
    $failureText = [IO.File]::ReadAllText((Join-Path (Split-Path -Parent $here) 'crates\protocol\src\failure.rs'))
    $rustSentence = @{}
    foreach ($m in [regex]::Matches($failureText, '(?m)^pub const ([A-Z_]+): &str = "([^"]*)";\s*$')) { $rustSentence[$m.Groups[1].Value] = $m.Groups[2].Value }
    $rustCode = @{}
    foreach ($m in [regex]::Matches($failureText, '(?m)^pub const (STATUS_[A-Z_]+): u32 = 0x([0-9A-Fa-f_]+);')) { $rustCode[$m.Groups[1].Value] = '0x' + ($m.Groups[2].Value -replace '_', '').ToUpperInvariant() }
    $namedExits = @([regex]::Matches($failureText, '(?m)^\s*\((STATUS_[A-Z_]+), ([A-Z_]+)\),\s*$'))
    Assert-True ($namedExits.Count -ge 5) "the named exit codes are read from the Rust file ($($namedExits.Count))"
    foreach ($m in $namedExits) {
        $hex = $rustCode[$m.Groups[1].Value]
        $sentence = $rustSentence[$m.Groups[2].Value]
        Assert-True (-not [string]::IsNullOrEmpty($sentence)) "the Rust sentence for $hex is found"
        Assert-Equal $sentence (Get-PrestissimoExitSentence ([Convert]::ToInt64($hex.Substring(2), 16))) "the sentence for $hex is the Rust one"
    }
    # As PowerShell holds a program's exit code: a signed number, so a failure code is negative.
    Assert-Equal $rustSentence['MISSING_DLL'] (Get-PrestissimoExitSentence -1073741515) 'a missing DLL (0xC0000135, as $LASTEXITCODE has it) says a DLL is missing'
    Assert-True ($rustSentence['MISSING_DLL'].Contains('Reinstall Prestissimo')) 'and what to do'
    Assert-Equal $rustSentence['CRASHED'] (Get-PrestissimoExitSentence -1073741819) 'a crash (0xC0000005)'
    foreach ($code in @(1, 101, -1073741510, 0)) {
        $hex = ConvertTo-PrestissimoExitHex $code
        Assert-Equal ($rustSentence['OTHER_EXIT'].Replace('{code}', $hex)) (Get-PrestissimoExitSentence $code) "any other code ($hex) is given in hex"
    }
    Assert-Equal '0x00000001' (ConvertTo-PrestissimoExitHex 1) 'one is eight digits'
    Assert-Equal '0xFFFFFFFF' (ConvertTo-PrestissimoExitHex -1) 'minus one is as Windows has it'
    Assert-Equal '0xC0000135' (ConvertTo-PrestissimoExitHex 3221225781) 'a code above the signed range'

    # A program Windows will not start at all fails the call that starts it, with an error number
    # instead of an exit code: its sentences are the Rust ones too.
    $rustError = @{}
    foreach ($m in [regex]::Matches($failureText, '(?m)^pub const (ERROR_[A-Z_]+): i32 = ([0-9]+);')) { $rustError[$m.Groups[1].Value] = [int]$m.Groups[2].Value }
    $namedSpawns = @([regex]::Matches($failureText, '(?m)^\s*\((ERROR_[A-Z_]+), ([A-Z_]+)\),\s*$'))
    Assert-True ($namedSpawns.Count -ge 15) "the named start errors are read from the Rust file ($($namedSpawns.Count))"
    foreach ($m in $namedSpawns) {
        $number = $rustError[$m.Groups[1].Value]
        $sentence = $rustSentence[$m.Groups[2].Value]
        Assert-True ((-not [string]::IsNullOrEmpty($sentence)) -and ($null -ne $number)) "the Rust sentence for error $number is found"
        Assert-Equal $sentence (Get-PrestissimoSpawnSentence $number) "the sentence for error $number is the Rust one"
    }
    Assert-Equal $rustSentence['DAMAGED_FILE'] (Get-PrestissimoSpawnSentence 193) 'a file that is not a program for this PC (193) is a damaged file'
    # A security program that refuses a file (access denied, a virus found or removed) is told to be
    # allowed in Windows Security or the program.
    foreach ($number in @(5, 225, 226)) {
        Assert-Equal $rustSentence['ACCESS_DENIED'] (Get-PrestissimoSpawnSentence $number) "error $number is a security program's block"
        Assert-True ($rustError.Values -contains $number) "the Rust file names error $number"
    }
    Assert-True ($rustSentence['ACCESS_DENIED'].Contains('Allow Prestissimo in Windows Security')) 'a security program: allow Prestissimo, not reinstall alone'
    Assert-True ($rustSentence['ACCESS_DENIED'].Contains('Protection history')) 'and where in Windows Security'
    Assert-True ($rustSentence['ACCESS_DENIED'].Contains('A security program likely blocked it.')) 'the cause is the likeliest one, not a fact'
    Assert-True (-not $rustSentence['ACCESS_DENIED'].Contains('Smart App Control')) 'a security program is not Smart App Control'
    # Smart App Control or a policy refuses it (a signature or hash that does not check, group
    # policy or AppLocker, Smart App Control or App Control: the policy violation and each
    # reputation check that said no): Smart App Control cannot allow one app, so the words say what
    # is true and doable.
    foreach ($number in @(577, 1260, 4551, 4556, 4557, 4558, 4559, 4580, 4581, 4582)) {
        Assert-Equal $rustSentence['POLICY_BLOCKED'] (Get-PrestissimoSpawnSentence $number) "error $number is a policy's block"
        Assert-True ($rustError.Values -contains $number) "the Rust file names error $number"
    }
    Assert-True ($rustSentence['POLICY_BLOCKED'].Contains('Smart App Control cannot allow one app')) 'a policy: Smart App Control cannot allow one app'
    Assert-True ($rustSentence['POLICY_BLOCKED'].Contains('turn it off in Windows Security (App & browser control)')) 'turn it off'
    Assert-True ($rustSentence['POLICY_BLOCKED'].Contains('ask whoever manages this PC')) 'or ask whoever manages the PC'
    Assert-True (-not $rustSentence['POLICY_BLOCKED'].Contains('Allow Prestissimo')) 'a policy is not told to allow Prestissimo, which would do nothing'
    Assert-Equal $rustSentence['ACCESS_DENIED'] (Get-PrestissimoExitSentence -1073741790) 'the exit code for a refused start (0xC0000022) is a security program'
    foreach ($number in @(2, 3, 87)) {
        Assert-Equal ($rustSentence['SPAWN_REFUSED'].Replace('{code}', [string]$number)) (Get-PrestissimoSpawnSentence $number) "any other error ($number) is given by its number"
    }
    Assert-Equal ($rustSentence['SPAWN_REFUSED'].Replace('{code}', 'unknown')) (Get-PrestissimoSpawnSentence $null) 'an error with no number says unknown'
    Assert-Equal 225 (Get-PrestissimoNativeError (New-Object System.ComponentModel.Win32Exception 225)) 'the number of a Windows error'
    Assert-Equal 193 (Get-PrestissimoNativeError (New-Object System.InvalidOperationException 'wrapped', (New-Object System.ComponentModel.Win32Exception 193))) 'and inside another exception'
    Assert-True ($null -eq (Get-PrestissimoNativeError (New-Object System.InvalidOperationException 'no number'))) 'an exception with none has none'

    # The installer's check starts each installed program once with a quick command that runs no
    # player, and names the first that would not start. The command is stubbed here, by program name.
    $checkDir = 'C:\Users\Jane Doe\AppData\Local\Programs\prestissimo'
    $script:QuickCalls = New-Object System.Collections.Generic.List[string]
    $script:QuickResult = @{}
    function Invoke-PrestissimoQuickCommand {
        param([string]$Program, [string[]]$Arguments)
        $script:QuickCalls.Add("$Program $($Arguments -join ' ')".TrimEnd())
        $result = 0
        $name = Split-Path -Leaf $Program
        if ($script:QuickResult.ContainsKey($name)) { $result = $script:QuickResult[$name] }
        if ($result -is [System.Exception]) { throw $result }
        return $result
    }
    Assert-Equal '' (Get-PrestissimoStartProblem -TargetDir $checkDir) 'programs that run are no problem'
    Assert-Equal 4 $script:QuickCalls.Count 'every installed program is started once'
    Assert-Equal "$checkDir\prestissimo.exe plugin list" $script:QuickCalls[0] 'prestissimo runs its plugin list'
    Assert-Equal "$checkDir\prestissimo-engine.exe" $script:QuickCalls[1] 'the engine runs with no command, which only says its usage'
    Assert-Equal "$checkDir\prestissimo-mcp.exe" $script:QuickCalls[2] 'the MCP server runs, and ends as its input is closed'
    Assert-Equal "$checkDir\prestissimo-start.exe --check" $script:QuickCalls[3] 'the starter runs its check, which starts nothing'
    Assert-True ((@($script:PrestissimoStartChecks | ForEach-Object { $_.Name }) -join ',') -eq (@($script:PrestissimoPrograms) -join ','))  'the checks are the installed programs, in order'

    $script:QuickResult = @{ 'prestissimo.exe' = -1073741515 }
    $script:QuickCalls.Clear()
    Assert-Equal "prestissimo.exe would not start. $($rustSentence['MISSING_DLL'])" (Get-PrestissimoStartProblem -TargetDir $checkDir) 'a program that cannot find a DLL is told by name, with the sentence for its code'
    Assert-Equal 1 $script:QuickCalls.Count 'and the rest are not asked'
    $script:QuickResult = @{ 'prestissimo.exe' = -1073741701 }
    Assert-Equal "prestissimo.exe would not start. $($rustSentence['DAMAGED_FILE'])" (Get-PrestissimoStartProblem -TargetDir $checkDir) 'a damaged program file (0xC000007B)'
    $script:QuickResult = @{ 'prestissimo.exe' = 1 }
    Assert-True ((Get-PrestissimoStartProblem -TargetDir $checkDir).StartsWith('prestissimo.exe would not start. Prestissimo stopped with code 0x00000001. ')) 'any other non-zero exit of prestissimo gives its code'

    # The other programs are named when they cannot load, and left alone when they end with a code
    # of their own (the engine says its usage and exits 1; the MCP server finds no client). The
    # starter's check ends with 0 when all is well, so any other code is a problem.
    $script:QuickResult = @{ 'prestissimo-engine.exe' = 1; 'prestissimo-mcp.exe' = 1 }
    Assert-Equal '' (Get-PrestissimoStartProblem -TargetDir $checkDir) 'an ordinary exit of the other programs is no problem'
    $script:QuickResult = @{ 'prestissimo-start.exe' = 2 }
    Assert-True ((Get-PrestissimoStartProblem -TargetDir $checkDir).StartsWith('prestissimo-start.exe would not start. Prestissimo stopped with code 0x00000002. ')) 'a starter that refuses its check gives its code'
    foreach ($name in @('prestissimo-engine.exe', 'prestissimo-mcp.exe', 'prestissimo-start.exe')) {
        $script:QuickResult = @{ $name = -1073741515 }
        Assert-Equal "$name would not start. $($rustSentence['MISSING_DLL'])" (Get-PrestissimoStartProblem -TargetDir $checkDir) "$name that cannot find a DLL is named"
        $script:QuickResult = @{ $name = -1073741819 }
        Assert-Equal "$name would not start. $($rustSentence['CRASHED'])" (Get-PrestissimoStartProblem -TargetDir $checkDir) "$name that crashes as it starts is named"
    }

    # A program Windows would not start at all: the sentence for the error's number, from inside the
    # exception however it is wrapped.
    foreach ($m in $namedSpawns) {
        $number = $rustError[$m.Groups[1].Value]
        $script:QuickResult = @{ 'prestissimo-mcp.exe' = (New-Object System.ComponentModel.Win32Exception $number) }
        Assert-Equal "prestissimo-mcp.exe would not start. $($rustSentence[$m.Groups[2].Value])" (Get-PrestissimoStartProblem -TargetDir $checkDir) "error $number is told with its sentence"
    }
    $script:QuickResult = @{ 'prestissimo.exe' = (New-Object System.InvalidOperationException 'Exception calling "Start"', (New-Object System.ComponentModel.Win32Exception 5)) }
    Assert-Equal "prestissimo.exe would not start. $($rustSentence['ACCESS_DENIED'])" (Get-PrestissimoStartProblem -TargetDir $checkDir) 'access denied inside another exception'
    $script:QuickResult = @{ 'prestissimo-engine.exe' = (New-Object System.ComponentModel.Win32Exception 2) }
    $problem = Get-PrestissimoStartProblem -TargetDir $checkDir
    Assert-Equal ('prestissimo-engine.exe would not start. ' + $rustSentence['SPAWN_REFUSED'].Replace('{code}', '2')) $problem 'an error with no sentence of its own is given by its number'
    $script:QuickResult = @{ 'prestissimo.exe' = (New-Object System.InvalidOperationException 'Access is denied') }
    $problem = Get-PrestissimoStartProblem -TargetDir $checkDir
    Assert-True ($problem.Contains('(error unknown)') -and $problem.Contains('security program')) 'an exception with no number says so'
    Assert-True (-not $problem.Contains([string][char]0x2014)) 'no em dash'
    function Invoke-PrestissimoQuickCommand { throw 'a test tried to run a program' }

    # The real command reads the exit code of a real program, negative as Windows gives a failure.
    $cmdExe = Join-Path $env:SystemRoot 'System32\cmd.exe'
    Assert-Equal -1073741515 (& $script:RealQuickCommand -Program $cmdExe -Arguments @('/c', 'exit', '-1073741515')) 'the real command gives the exit code of a program that could not load'
    Assert-Equal 0 (& $script:RealQuickCommand -Program $cmdExe -Arguments @('/c', 'exit', '0')) 'and 0 for one that ran'
    # Its input is closed, so a program that reads it ends (findstr finds no line in none and says
    # 1) and is not waited out.
    $findstr = Join-Path $env:SystemRoot 'System32\findstr.exe'
    $began = Get-Date
    Assert-Equal 1 (& $script:RealQuickCommand -Program $findstr -Arguments @('x')) 'a program that reads its input ends as it is closed'
    Assert-True (((Get-Date) - $began).TotalSeconds -lt 8) 'and is not waited out'
    # A program that is not there is an error with its number.
    $threw = $null
    try { & $script:RealQuickCommand -Program (Join-Path $script:TempRoot 'no-such-program.exe') -Arguments @() }
    catch { $threw = $_.Exception }
    Assert-Equal 2 (Get-PrestissimoNativeError $threw) 'a program that is not there is Windows error 2'
}
finally {
    Remove-Item -LiteralPath $script:TempRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "$($script:Passed) passed, $($script:Failed) failed"
if ($script:Failed -gt 0) { exit 1 }
exit 0
