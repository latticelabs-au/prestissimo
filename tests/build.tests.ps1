# Tests for build.ps1's remote mode, Windows PowerShell 5.1 compatible, no modules needed. Run
# from the repository root:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tests\build.tests.ps1
# Nothing reaches a network: build.ps1 is dot-sourced (its main part does not run) and only its
# pure functions are checked, with temporary folders and one throwaway git repository.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 2.0

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$buildScript = Join-Path (Split-Path -Parent $here) 'build.ps1'

# build.ps1 must parse without errors (PowerShell 7 only syntax fails here in 5.1).
$tokens = $null
$parseErrors = $null
[void][System.Management.Automation.Language.Parser]::ParseFile($buildScript, [ref]$tokens, [ref]$parseErrors)

. $buildScript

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

# The temp folder in its long form: %TEMP% is often a short (8.3) name, which the case check below
# must see as the same folder.
$script:TempRoot = Join-Path (Resolve-BuildDiskCase ([IO.Path]::GetTempPath())) ('prestissimo-build-tests-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $script:TempRoot | Out-Null

try {
    # -- the script itself ------------------------------------------------------------------
    Assert-True ($parseErrors.Count -eq 0) "build.ps1 parses in PowerShell $($PSVersionTable.PSVersion) ($($parseErrors | ForEach-Object { $_.Message }))"
    $text = [IO.File]::ReadAllText($buildScript)
    Assert-True (-not $text.Contains([string][char]0x2014)) 'build.ps1 has no em dash'
    Assert-True ($text -notmatch '(?m)^\s*#.*PRESTISSIMO_BUILD_HOST\s*=') 'build.ps1 holds no host name'

    # -- path mirroring ---------------------------------------------------------------------
    Assert-Equal '/Users/me/src/prestissimo' (ConvertTo-BuildMirrorPath 'C:\Users\me\src\prestissimo') 'the drive letter goes, slashes turn'
    Assert-Equal '/Users/me/src/prestissimo' (ConvertTo-BuildMirrorPath 'd:/Users/me//src/prestissimo/') 'any drive, forward slashes and doubled or trailing ones are fine'
    Assert-Equal '/a/b/c' (ConvertTo-BuildMirrorPath 'C:\a\b\c') 'three folders are enough'
    Assert-Equal '/Users/me/My Work/p' (ConvertTo-BuildMirrorPath 'C:\Users\me\My Work\p') 'spaces stay'
    Assert-Throws { ConvertTo-BuildMirrorPath 'C:\Users\me' } '*at least 3 folders*' 'two folders are refused'
    Assert-Throws { ConvertTo-BuildMirrorPath 'C:\' } '*at least 3 folders*' 'a drive root is refused'
    Assert-Throws { ConvertTo-BuildMirrorPath 'C:\Users' } '*at least 3 folders*' 'one folder is refused'
    Assert-Throws { ConvertTo-BuildMirrorPath 'Users\me\src\p' } '*on a drive*' 'a relative path is refused'
    Assert-Throws { ConvertTo-BuildMirrorPath '\\server\share\a\b' } '*on a drive*' 'a network path is refused'
    Assert-Throws { ConvertTo-BuildMirrorPath 'C:\Users\me\..\x\y' } '*unsafe part*' 'a .. part is refused'
    Assert-Throws { ConvertTo-BuildMirrorPath "C:\Users\me\a`nb\c" } '*unsafe part*' 'a control character is refused'

    Assert-Equal 'C:\Users\me\src\p' (ConvertFrom-BuildMirrorPath '/Users/me/src/p' '/Users/me/src/p' 'C:\Users\me\src\p') 'the mirror itself maps to the root'
    Assert-Equal 'C:\Users\me\src\p\target\x\a.exe' (ConvertFrom-BuildMirrorPath '/Users/me/src/p/target/x/a.exe' '/Users/me/src/p' 'C:\Users\me\src\p') 'a path below it maps below the root'
    Assert-Throws { ConvertFrom-BuildMirrorPath '/Users/me/src/p2/x' '/Users/me/src/p' 'C:\Users\me\src\p' } '*is not under*' 'a sibling folder with the same start is not below it'
    Assert-Throws { ConvertFrom-BuildMirrorPath '/Users/me/src/p/../q' '/Users/me/src/p' 'C:\Users\me\src\p' } '*..*' 'a path that climbs out is refused'

    # The root as the disk spells it, whatever case it was typed in.
    $caseRoot = Join-Path $script:TempRoot 'CaseTest\Mixed Dir\Sub'
    New-Item -ItemType Directory -Path $caseRoot | Out-Null
    $typed = $caseRoot.ToLowerInvariant() + '\'
    Assert-Equal $caseRoot (Resolve-BuildDiskCase $typed) 'a root typed in lower case gets the disk''s own letter case'
    Assert-Equal $caseRoot (Resolve-BuildDiskCase $caseRoot) 'a root already right stays'
    Assert-Equal ($caseRoot + '\Nope') (Resolve-BuildDiskCase ($caseRoot.ToLowerInvariant() + '\Nope')).Replace($caseRoot.ToLowerInvariant(), $caseRoot) 'a part that is not there is kept as typed'
    Assert-Equal (ConvertTo-BuildMirrorPath $caseRoot) (ConvertTo-BuildMirrorPath (Resolve-BuildDiskCase $typed)) 'so lower and upper case roots share one mirror'

    # -- which passes `test` makes ---------------------------------------------------------------
    foreach ($case in @(
            @{ Args = @('test', '--release', '-p', 'x'); Doc = $true; Only = $false; Name = 'a plain test run has the doc pass' },
            @{ Args = @('test', '--workspace', '--no-fail-fast', 'name'); Doc = $true; Only = $false; Name = 'a workspace run too' },
            @{ Args = @('test', '--test', 'ui'); Doc = $false; Only = $false; Name = '--test NAME names a target' },
            @{ Args = @('test', '--test=ui'); Doc = $false; Only = $false; Name = '--test=NAME names a target' },
            @{ Args = @('test', '--bin=x'); Doc = $false; Only = $false; Name = '--bin=NAME names a target' },
            @{ Args = @('test', '--example=x'); Doc = $false; Only = $false; Name = '--example=NAME names a target' },
            @{ Args = @('test', '--bench=x'); Doc = $false; Only = $false; Name = '--bench=NAME names a target' },
            @{ Args = @('test', '-p', 'x', '--lib'); Doc = $false; Only = $false; Name = '--lib names a target' },
            @{ Args = @('test', '--all-targets'); Doc = $false; Only = $false; Name = '--all-targets leaves doc tests out' },
            @{ Args = @('test', '--no-run', '-p', 'x'); Doc = $false; Only = $false; Name = '--no-run runs nothing, so no doc pass' },
            @{ Args = @('test', '--doc', '-p', 'x'); Doc = $true; Only = $true; Name = '--doc alone is only the doc pass' },
            @{ Args = @('build', '--release'); Doc = $false; Only = $false; Name = 'build has no doc pass' }
        )) {
        $passes = Get-BuildPasses (Split-BuildArguments $case.Args)
        Assert-Equal $case.Doc $passes.DocPass ($case.Name + ': doc pass')
        Assert-Equal $case.Only $passes.DocOnly ($case.Name + ': doc only')
    }
    Assert-Throws { Get-BuildPasses (Split-BuildArguments @('test', '--doc', '--no-run', '-p', 'x')) } '*cannot skip running doc tests*' '--doc with --no-run is refused, as cargo does'
    Assert-Equal '-p|x' ((Get-BuildPasses (Split-BuildArguments @('test', '--doc', '-p', 'x'))).PlainArgs -join '|') '--doc is taken out of the build arguments'

    # -- quoting ------------------------------------------------------------------------------
    Assert-Equal "'plain'" (ConvertTo-BashQuote 'plain') 'a bash word is single quoted'
    Assert-Equal "'it'\''s'" (ConvertTo-BashQuote "it's") 'a single quote is closed, escaped and reopened'
    Assert-Equal "'a b `$HOME `"x`"'" (ConvertTo-BashQuote 'a b $HOME "x"') 'nothing else is special in single quotes'
    Assert-Equal 'plain' (ConvertTo-WinArg 'plain') 'a plain Windows argument is unchanged'
    Assert-Equal '""' (ConvertTo-WinArg '') 'an empty one is a pair of quotes'
    Assert-Equal '"a b"' (ConvertTo-WinArg 'a b') 'blanks get quotes'
    Assert-Equal '"say \"hi\""' (ConvertTo-WinArg 'say "hi"') 'quotes are escaped'
    Assert-Equal '"C:\dir with space\\"' (ConvertTo-WinArg 'C:\dir with space\') 'a trailing backslash is doubled before the closing quote'
    Assert-Equal '"a\\\"b"' (ConvertTo-WinArg 'a\"b') 'backslashes before a quote are doubled'
    $cmd = Get-BuildRemoteCommand 'echo "$1"' @('x y', "it's")
    Assert-Equal "bash -c 'echo `"`$1`"' prs 'x y' 'it'\''s'" $cmd 'the remote command quotes the script and every argument'

    # The Windows quoting survives a real process start: a child PowerShell reads back what we sent.
    $echo = Join-Path $script:TempRoot 'echo.ps1'
    [IO.File]::WriteAllText($echo, 'param() [IO.File]::WriteAllText($args[0], ($args[1..($args.Count - 1)] -join [char]0))')
    $odd = @('plain', 'two words', 'say "hi"', 'back\slash\', 'a\"b', '', "it's", 'line1' + "`n" + 'line2', '$HOME `x`')
    $outFile = Join-Path $script:TempRoot 'echoed.txt'
    $code = Invoke-BuildNative -File 'powershell.exe' -Arguments (@('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $echo, $outFile) + $odd)
    Assert-Equal 0 $code 'the echo child ran'
    Assert-Equal ($odd -join [char]0) ([IO.File]::ReadAllText($outFile)) 'awkward arguments reach a child process unchanged'

    # Files go in and out of a child byte for byte, after the first line it skips (a tar archive must
    # not gain a byte order mark).
    $cat = Join-Path $script:TempRoot 'cat.ps1'
    [IO.File]::WriteAllText($cat, '$i = [Console]::OpenStandardInput(); $o = [Console]::OpenStandardOutput(); do { $b = $i.ReadByte() } while ($b -ne 10 -and $b -ne -1); $i.CopyTo($o); $o.Flush()')
    $bytes = New-Object byte[] 300000
    for ($i = 0; $i -lt $bytes.Length; $i++) { $bytes[$i] = $i % 256 }
    $inFile = Join-Path $script:TempRoot 'in.bin'
    $outBin = Join-Path $script:TempRoot 'out.bin'
    [IO.File]::WriteAllBytes($inFile, $bytes)
    $code = Invoke-BuildNative -File 'powershell.exe' -Arguments @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $cat) -StdinFile $inFile -StdoutFile $outBin
    Assert-Equal 0 $code 'the copying child ran'
    Assert-Equal $bytes.Length ([IO.File]::ReadAllBytes($outBin).Length) 'binary input and output keep their length'
    Assert-True ([Linq.Enumerable]::SequenceEqual([byte[]]$bytes, [byte[]][IO.File]::ReadAllBytes($outBin))) 'and every byte'
    Assert-Equal 3 (Invoke-BuildNative -File 'cmd.exe' -Arguments @('/c', 'exit 3')) 'the exit code comes back'

    # -- host name ------------------------------------------------------------------------
    Assert-True (Test-BuildHostName 'buildbox') 'a plain host name'
    Assert-True (Test-BuildHostName 'me@build-box.example.org') 'user@host'
    Assert-True (-not (Test-BuildHostName '-oProxyCommand=x')) 'an option is no host'
    Assert-True (-not (Test-BuildHostName 'a b')) 'a blank is no host'
    Assert-True (-not (Test-BuildHostName 'a;b')) 'a semicolon is no host'
    Assert-True (-not (Test-BuildHostName '')) 'nothing is no host'

    # -- cargo arguments --------------------------------------------------------------------
    $a = Split-BuildArguments @('test', '--release', '--workspace', '--no-fail-fast')
    Assert-Equal 'test' $a.Subcommand 'the subcommand'
    Assert-Equal '--release|--workspace|--no-fail-fast' ($a.BuildArgs -join '|') 'cargo flags stay'
    Assert-True $a.NoFailFast '--no-fail-fast is noticed'
    Assert-Equal 0 $a.Filters.Count 'no filter'
    Assert-Equal 0 $a.ProgramArgs.Count 'no program arguments'

    $a = Split-BuildArguments @('test', '--release', '-p', 'prestissimo-tui', '--test', 'ui', 'search', '--', '--ignored', '--nocapture', '--test-threads=1')
    Assert-Equal '--release|-p|prestissimo-tui|--test|ui' ($a.BuildArgs -join '|') 'flag values are not filters'
    Assert-Equal 'search' ($a.Filters -join '|') 'a bare word is the test filter'
    Assert-Equal '--ignored|--nocapture|--test-threads=1' ($a.ProgramArgs -join '|') 'what follows -- goes to the test programs'
    Assert-True (-not $a.NoFailFast) 'no --no-fail-fast'

    $a = Split-BuildArguments @('test', '--release', '-p', 'prestissimo-tui', '--lib', 'app::', '--', '--exact')
    Assert-Equal '--release|-p|prestissimo-tui|--lib' ($a.BuildArgs -join '|') '--lib is a flag with no value'
    Assert-Equal 'app::' ($a.Filters -join '|') 'a path filter'

    $a = Split-BuildArguments @('test', '--package=x', '-F', 'demo', '--features=y', 'name')
    Assert-Equal '--package=x|-F|demo|--features=y' ($a.BuildArgs -join '|') 'name=value and short flags with values'
    Assert-Equal 'name' ($a.Filters -join '|') 'the filter after them'

    $a = Split-BuildArguments @('test', 'a', '--', 'b', '--', 'c')
    Assert-Equal 'a' ($a.Filters -join '|') 'a filter before --'
    Assert-Equal 'b|--|c' ($a.ProgramArgs -join '|') 'a second -- is the programs'' own'

    $a = Split-BuildArguments @('build', '--release', '-p', 'prestissimo-audiobooks')
    Assert-Equal 'build' $a.Subcommand 'build'
    Assert-Equal '--release|-p|prestissimo-audiobooks' ($a.BuildArgs -join '|') 'build flags'
    $a = Split-BuildArguments @('test', '--no-run', '--workspace')
    Assert-True $a.NoRun '--no-run is noticed'
    Assert-Equal '--workspace' ($a.BuildArgs -join '|') 'and left for the script to add once'
    $a = Split-BuildArguments @()
    Assert-Equal '' $a.Subcommand 'no arguments, no subcommand'

    # -- cargo's messages -------------------------------------------------------------------
    Assert-Equal 'prestissimo-tui 0.2.1' (ConvertFrom-CargoPackageId 'path+file:///Users/me/p/crates/tui#prestissimo-tui@0.2.1' | ForEach-Object { "$($_.Name) $($_.Version)" }) 'a path package id'
    Assert-Equal 'tui 0.2.1' (ConvertFrom-CargoPackageId 'path+file:///Users/me/p/crates/tui#0.2.1' | ForEach-Object { "$($_.Name) $($_.Version)" }) 'a path package id without a name takes the folder'
    Assert-Equal 'serde 1.0.1' (ConvertFrom-CargoPackageId 'registry+https://github.com/rust-lang/crates.io-index#serde@1.0.1' | ForEach-Object { "$($_.Name) $($_.Version)" }) 'a registry id'
    Assert-Equal 'old 0.1.0' (ConvertFrom-CargoPackageId 'old 0.1.0 (path+file:///x/y)' | ForEach-Object { "$($_.Name) $($_.Version)" }) 'the old id format'

    $m = '/Users/me/src/p'
    $lines = @(
        'warning: not json',
        ('{"reason":"compiler-artifact","package_id":"path+file://{0}/crates/tui#prestissimo-tui@0.2.1","manifest_path":"{0}/crates/tui/Cargo.toml","target":{"kind":["lib"],"name":"prestissimo_tui","src_path":"{0}/crates/tui/src/lib.rs"},"profile":{"test":true},"filenames":["{0}/target/x86_64-pc-windows-msvc/release/deps/prestissimo_tui-aa.exe"],"executable":"{0}/target/x86_64-pc-windows-msvc/release/deps/prestissimo_tui-aa.exe"}').Replace('{0}', $m),
        ('{"reason":"compiler-artifact","package_id":"path+file://{0}/crates/tui#prestissimo-tui@0.2.1","manifest_path":"{0}/crates/tui/Cargo.toml","target":{"kind":["test"],"name":"ui","src_path":"{0}/crates/tui/tests/ui.rs"},"profile":{"test":true},"filenames":["{0}/target/x86_64-pc-windows-msvc/release/deps/ui-bb.exe"],"executable":"{0}/target/x86_64-pc-windows-msvc/release/deps/ui-bb.exe"}').Replace('{0}', $m),
        ('{"reason":"compiler-artifact","package_id":"path+file://{0}/crates/tui#prestissimo-tui@0.2.1","manifest_path":"{0}/crates/tui/Cargo.toml","target":{"kind":["bin"],"name":"prestissimo","src_path":"{0}/crates/tui/src/main.rs"},"profile":{"test":false},"filenames":["{0}/target/x86_64-pc-windows-msvc/release/prestissimo.exe"],"executable":"{0}/target/x86_64-pc-windows-msvc/release/prestissimo.exe"}').Replace('{0}', $m),
        ('{"reason":"compiler-artifact","package_id":"path+file://{0}/crates/fx#prestissimo-plugin-fixture@0.1.0","manifest_path":"{0}/crates/fx/Cargo.toml","target":{"kind":["cdylib"],"name":"prestissimo_plugin_fixture","src_path":"{0}/crates/fx/src/lib.rs"},"profile":{"test":false},"filenames":["{0}/target/x86_64-pc-windows-msvc/release/deps/prestissimo_plugin_fixture.dll","{0}/target/x86_64-pc-windows-msvc/release/deps/prestissimo_plugin_fixture.dll.lib"],"executable":null}').Replace('{0}', $m),
        ('{"reason":"compiler-artifact","package_id":"path+file://{0}/crates/pm#pm@0.1.0","manifest_path":"{0}/crates/pm/Cargo.toml","target":{"kind":["proc-macro"],"name":"pm","src_path":"x"},"profile":{"test":false},"filenames":["{0}/target/release/deps/libpm.so"],"executable":null}').Replace('{0}', $m),
        ('{"reason":"build-script-executed","package_id":"x","out_dir":"{0}/target/x86_64-pc-windows-msvc/release/build/ring-cc/out"}').Replace('{0}', $m)
    )
    $found = Read-BuildArtifacts -Lines $lines -Mirror $m
    Assert-Equal 2 $found.Programs.Count 'two test programs'
    Assert-Equal 'unit' (($found.Programs[0].TargetName -replace 'prestissimo_tui', 'unit')) 'the library tests come before the integration tests'
    Assert-Equal 'ui' $found.Programs[1].TargetName 'the integration test next'
    Assert-Equal 'prestissimo-tui' $found.Programs[0].Package 'its package'
    $want = @(
        'target/x86_64-pc-windows-msvc/release/deps/prestissimo_tui-aa.exe',
        'target/x86_64-pc-windows-msvc/release/deps/ui-bb.exe',
        'target/x86_64-pc-windows-msvc/release/prestissimo.exe',
        'target/x86_64-pc-windows-msvc/release/deps/prestissimo_plugin_fixture.dll',
        'target/x86_64-pc-windows-msvc/release/build/ring-cc/out'
    )
    Assert-Equal ($want -join '|') ($found.Bring -join '|') 'programs, DLLs and out folders come back; no import libraries or proc macros'
    Assert-Equal 1 $found.Bins.Count 'one binary is known for CARGO_BIN_EXE_*'
    $elsewhere = '{"reason":"compiler-artifact","package_id":"path+file:///mnt/cache/p/crates/tui#prestissimo-tui@0.2.1","manifest_path":"/mnt/cache/p/crates/tui/Cargo.toml","target":{"kind":["bin"],"name":"prestissimo","src_path":"x"},"profile":{"test":false},"filenames":["/mnt/cache/target/release/prestissimo.exe"],"executable":"/mnt/cache/target/release/prestissimo.exe"}'
    Assert-Throws { Read-BuildArtifacts -Lines @($elsewhere) -Mirror $m } '*outside /Users/me/src/p*' 'a program built outside the mirror is an error, not silently dropped'
    Assert-Throws { Read-BuildArtifacts -Lines @('{"reason":"build-script-executed","package_id":"x","out_dir":"/elsewhere/out"}') -Mirror $m } '*outside /Users/me/src/p*' 'a build script folder outside the mirror is an error too'
    $docLines = @("PRS-DOC`taaaa1111.exe`tprestissimo-plugin`t$m/crates/plugin", "PRS-DOC`tbbbb2222.exe`tprestissimo-plugin`t$m/crates/plugin")
    $found = Read-BuildArtifacts -Lines $docLines -Mirror $m
    Assert-Equal 2 $found.Programs.Count 'each doc test program is a program to run'
    Assert-Equal 'doctest' $found.Programs[0].Kinds[0] 'marked as a doc test'
    Assert-Equal "$m/crates/plugin/Cargo.toml" $found.Programs[0].ManifestPath 'with its package''s manifest'
    Assert-Equal "$m/target/prestissimo-doctests/aaaa1111.exe|$m/target/prestissimo-doctests/bbbb2222.exe" (($found.Programs | ForEach-Object { $_.Executable }) -join '|') 'kept in the doc test folder'
    Assert-Equal 'target/prestissimo-doctests/aaaa1111.exe|target/prestissimo-doctests/bbbb2222.exe' ($found.Bring -join '|') 'and brought back'
    Assert-Throws { Read-BuildArtifacts -Lines @("PRS-DOC`t..%2f.exe`tp`t$m/x") -Mirror $m } '*Cannot read the doc test line*' 'a doc test file name is plain'
    Assert-Throws { Read-BuildArtifacts -Lines @("PRS-DOC`ta.exe`tp`t/etc") -Mirror $m } '*is not under*' 'a doc test package folder is under the mirror'

    $pkg = '{"name":"prestissimo-tui","version":"0.2.1-beta.1+b","authors":["A <a@x>","B"],"description":"d","license":"AGPL-3.0-only","rust_version":"1.80","readme":null}' | ConvertFrom-Json
    $env1 = Get-BuildPackageEnvironment -Package $pkg -ManifestDir 'C:\p\crates\tui'
    Assert-Equal 'prestissimo-tui' $env1['CARGO_PKG_NAME'] 'CARGO_PKG_NAME'
    Assert-Equal '0.2.1-beta.1+b' $env1['CARGO_PKG_VERSION'] 'CARGO_PKG_VERSION'
    Assert-Equal '0|2|1|beta.1' ($env1['CARGO_PKG_VERSION_MAJOR'] + '|' + $env1['CARGO_PKG_VERSION_MINOR'] + '|' + $env1['CARGO_PKG_VERSION_PATCH'] + '|' + $env1['CARGO_PKG_VERSION_PRE']) 'the version parts'
    Assert-Equal 'A <a@x>:B' $env1['CARGO_PKG_AUTHORS'] 'authors join with a colon'
    Assert-Equal '' $env1['CARGO_PKG_README'] 'a null field is empty'
    Assert-Equal 'C:\p\crates\tui' $env1['CARGO_MANIFEST_DIR'] 'CARGO_MANIFEST_DIR'

    # -- what comes back --------------------------------------------------------------------
    $root = Join-Path $script:TempRoot 'tree'
    New-Item -ItemType Directory -Path (Join-Path $root 'target\x') | Out-Null
    $same = Join-Path $root 'target\x\same.exe'
    $diffSize = Join-Path $root 'target\x\size.exe'
    $diffTime = Join-Path $root 'target\x\time.exe'
    [IO.File]::WriteAllText($same, 'abc')
    [IO.File]::WriteAllText($diffSize, 'abcd')
    [IO.File]::WriteAllText($diffTime, 'abc')
    $stamp = [datetime]'2026-01-02T03:04:05Z'
    foreach ($f in @($same, $diffSize, $diffTime)) { [IO.File]::SetLastWriteTimeUtc($f, $stamp) }
    $unix = ([DateTimeOffset]$stamp).ToUnixTimeSeconds()
    $stale = Get-BuildStaleFiles -StatLines @(
        "3 $unix target/x/same.exe",
        "3 $unix target/x/size.exe",
        "3 $($unix + 1) target/x/time.exe",
        "3 $unix target/x/missing.exe",
        "5 $unix target/x/with space.dll",
        'junk'
    ) -Root $root
    Assert-Equal 'target/x/size.exe|target/x/time.exe|target/x/missing.exe|target/x/with space.dll' ($stale -join '|') 'only changed, newer or missing files are copied back'

    # Of the tree to copy, only what the build machine does not already have, as it is.
    [IO.File]::WriteAllText((Join-Path $root 'target\x\new.exe'), 'n')
    $ticks = [IO.File]::GetLastWriteTimeUtc($same).Ticks
    $changed = Get-BuildChangedFiles -Files @('target/x/same.exe', 'target/x/size.exe', 'target/x/time.exe', 'target/x/new.exe') -RemoteStatLines @(
        "3 $ticks target/x/same.exe",
        "3 $ticks target/x/size.exe",
        "3 $($ticks + 1) target/x/time.exe",
        'bad line'
    ) -Root $root
    Assert-Equal 'target/x/size.exe|target/x/time.exe|target/x/new.exe' ($changed -join '|') 'a file the build machine has unchanged is not sent again, and a time off by one tick counts as changed'

    # A case-only rename is a new file for the build machine, which tells case apart.
    $caseTree = Join-Path $script:TempRoot 'casetree'
    New-Item -ItemType Directory -Path $caseTree | Out-Null
    [IO.File]::WriteAllText((Join-Path $caseTree 'foo.rs'), 'abc')
    $listed = @(Get-BuildListLines -Files @('foo.rs') -Root $caseTree)
    $oldName = @($listed | ForEach-Object { $_.Replace(' foo.rs', ' Foo.rs') })
    Assert-Equal 'foo.rs' (@(Get-BuildChangedFiles -Files @('foo.rs') -RemoteStatLines $oldName -Root $caseTree) -join '|') 'foo.rs is sent when the list has only Foo.rs'
    Assert-Equal 0 @(Get-BuildChangedFiles -Files @('foo.rs') -RemoteStatLines $listed -Root $caseTree).Count 'and not when the list has foo.rs'

    # A same-size edit within the same second as the listed time still counts.
    $quick = Join-Path $caseTree 'quick.rs'
    [IO.File]::WriteAllText($quick, 'one')
    [IO.File]::SetLastWriteTimeUtc($quick, [datetime]::new(2026, 1, 2, 3, 4, 5, [DateTimeKind]::Utc))
    $quickList = @(Get-BuildListLines -Files @('quick.rs') -Root $caseTree)
    [IO.File]::WriteAllText($quick, 'two')
    [IO.File]::SetLastWriteTimeUtc($quick, [datetime]::new(2026, 1, 2, 3, 4, 5, 600, [DateTimeKind]::Utc))
    Assert-Equal 'quick.rs' (@(Get-BuildChangedFiles -Files @('quick.rs') -RemoteStatLines $quickList -Root $caseTree) -join '|') 'an edit of the same size, 0.6 s later in the same second, is sent'

    # -- the tree to copy ---------------------------------------------------------------------
    $repo = Join-Path $script:TempRoot 'repo'
    New-Item -ItemType Directory -Path (Join-Path $repo 'sub') | Out-Null
    [IO.File]::WriteAllText((Join-Path $repo '.gitignore'), "/target`n*.log`n")
    [IO.File]::WriteAllText((Join-Path $repo 'tracked.txt'), 't')
    [IO.File]::WriteAllText((Join-Path $repo 'gone.txt'), 'g')
    [IO.File]::WriteAllText((Join-Path $repo 'sub\kept file.txt'), 'k')
    & git -C $repo init -q 2>$null
    & git -C $repo -c user.name=t -c user.email=t@example.com add -A 2>$null
    & git -C $repo -c user.name=t -c user.email=t@example.com commit -q -m init 2>$null
    Remove-Item -LiteralPath (Join-Path $repo 'gone.txt')
    [IO.File]::WriteAllText((Join-Path $repo 'untracked.txt'), 'u')
    New-Item -ItemType Directory -Path (Join-Path $repo 'target') | Out-Null
    [IO.File]::WriteAllText((Join-Path $repo 'target\x.exe'), 'x')
    [IO.File]::WriteAllText((Join-Path $repo 'run.log'), 'l')
    $files = Get-BuildSyncFiles $repo
    Assert-Equal '.gitignore|sub/kept file.txt|tracked.txt|untracked.txt' ($files -join '|') 'tracked and untracked files, not ignored ones, not deleted ones'
    & git -C $repo add -f target/x.exe 2>$null
    $files = Get-BuildSyncFiles $repo
    Assert-Equal '.gitignore|sub/kept file.txt|tracked.txt|untracked.txt' ($files -join '|') 'a file force-added under target is still never sent'

    # -- the list kept on the build machine, the clock, flags that cannot go remote ---------------
    $stampLines = Get-BuildListLines -Files @('tracked.txt', 'sub/kept file.txt') -Root $repo
    $stampTicks = [IO.File]::GetLastWriteTimeUtc((Join-Path $repo 'tracked.txt')).Ticks
    Assert-Equal "1 $stampTicks tracked.txt" $stampLines[0] 'a list line is size, time (in ticks) and path'
    Assert-True ($stampLines[1].EndsWith(' sub/kept file.txt')) 'a path with a space stays whole'
    Assert-Equal 0 @(Get-BuildChangedFiles -Files @('tracked.txt', 'sub/kept file.txt') -RemoteStatLines $stampLines -Root $repo).Count 'a file matching its list line is not sent again'
    Assert-Equal 2700 (Get-BuildClockOffsetMs -RemoteMs 1002700 -BeforeMs 999900 -AfterMs 1000100) 'the clock offset is the remote time minus the midpoint'
    Assert-Equal '--manifest-path' (Get-BuildRefusedFlag @('--release', '--manifest-path', 'C:\x\Cargo.toml')) 'a manifest path cannot go remote'
    Assert-Equal '--target-dir' (Get-BuildRefusedFlag @('--target-dir=C:\t')) 'a target dir cannot either, in the = form'
    Assert-Equal '--target' (Get-BuildRefusedFlag @('--target', 'x')) '--target cannot'
    Assert-True ($null -eq (Get-BuildRefusedFlag @('--release', '-p', 'prestissimo-library', '--no-fail-fast'))) 'ordinary flags go'

    # -- the scripts for the build machine -----------------------------------------------------
    Assert-True ($script:BuildStatScript.Contains('[ -d "$1" ] || exit 0')) 'a mirror that is not there yet lists nothing'
    foreach ($name in 'BuildPrepareScript', 'BuildUnpackScript', 'BuildStatScript', 'BuildPackScript') {
        Assert-True ((Get-Variable -Scope Script -Name $name).Value.Contains('IFS= read -r _')) "$name skips the first line of its input"
    }
    Assert-True ($script:BuildPrepareScript.Contains('fewer than 3 components')) 'the build machine also refuses a short mirror path'
    Assert-True ($script:BuildPrepareScript.Contains('-lt $((need * 1048576))')) 'the build machine is checked for free space'
    Assert-True ($script:BuildPrepareScript.Contains('target|target/*')) 'the deletion pass skips the target folder'
    Assert-True ($script:BuildUnpackScript.Contains('touch')) 'changed files get the build machine''s own time'
    Assert-True ($script:BuildRunScript.Contains('PRS-LOCK-CHANGED')) 'a Cargo.lock the build rewrote is noticed'
    Assert-True ($script:BuildMinFreeGB -eq 10) 'the free space needed is 10 GB'
    foreach ($name in 'BuildPrepareScript', 'BuildUnpackScript', 'BuildPrevScript') {
        Assert-True ((Get-Variable -Scope Script -Name $name).Value -notmatch 'rm\s+-\w*r') "$name removes no folder tree"
    }
    Assert-True ($script:BuildRunScript -notmatch 'rm\s+-\w*r') 'the build script removes nothing'
    Assert-True ($script:BuildRunScript.Contains('export CARGO_TARGET_DIR="$m/target"')) 'the build goes to the mirror''s own target folder'
    Assert-True ($script:BuildRunScript.Contains('export CARGO_BUILD_BUILD_DIR="$m/target"')) 'the intermediate build folder is the mirror''s too'
    Assert-True ($script:BuildRunScript.Contains('mktemp -t prs-doc-runner')) 'the doc test runner is in a temp path (TMPDIR honoured), refused when it has spaces (cargo splits a runner on spaces)'
    Assert-True ($script:BuildRunScript.Contains('RUNNER="/bin/sh $r"')) 'the runner goes through /bin/sh, so a noexec temp folder works'
    Assert-True ($script:BuildRunScript -notmatch 'doc-runner\.sh') 'and not in the mirror'
    Assert-True ($script:BuildRunScript -match "(?s)grep -q 'no library targets found'.*?grep -v 'no library targets found'") 'a skipped doc pass does not print cargo''s error line'
    Assert-True ($script:BuildRunScript.Contains('unset CARGO_BUILD_TARGET_DIR')) 'whatever the build machine''s settings say'
    Assert-True ($script:BuildRunScript.Contains('pwd -P')) 'a mirror reached through a symbolic link is refused'
    Assert-True ($script:BuildPrepareScript.Contains('pwd -P')) 'the copy refuses it too'
    Assert-True ($script:BuildRunScript.Contains('CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER')) 'doc tests go to a runner that keeps their programs'
    Assert-True ($script:BuildRunScript.Contains('doc test') -or $script:BuildRunScript.Contains('prestissimo-doctests')) 'the runner keeps them in the doc test folder'
    Assert-True ($script:BuildRunScript.Contains('XWIN_ACCEPT_LICENSE=1')) 'the licence is accepted'
    Assert-True ($script:BuildRunScript.Contains('RUSTUP_TOOLCHAIN=$2')) 'the toolchain is pinned'

    # -- the copy, run for real in a local bash (skipped when there is none) ----------------------
    $git = Get-Command git -ErrorAction SilentlyContinue
    $bash = $null
    if ($git) {
        $dir = Split-Path $git.Source -Parent
        while ($dir -and -not $bash) {
            foreach ($c in @((Join-Path $dir 'bin\bash.exe'), (Join-Path $dir 'usr\bin\bash.exe'))) { if (Test-Path -LiteralPath $c) { $bash = $c; break } }
            $dir = Split-Path $dir -Parent
        }
    }
    $tarExe = Join-Path $env:SystemRoot 'System32\tar.exe'
    if ($bash -and (Test-Path -LiteralPath $tarExe)) {
        $mirrorWin = Join-Path $script:TempRoot 'mirror\a\b'
        $mirrorPosix = '/' + (($mirrorWin -replace '^[A-Za-z]:', '') -replace '\\', '/').TrimStart('/')
        $mirrorPosix = (& $bash -c "cygpath -u '$($mirrorWin -replace '\\', '/')'") | Select-Object -First 1
        $src = Join-Path $script:TempRoot 'src'
        New-Item -ItemType Directory -Path $src | Out-Null
        $run = {
            param($Text, $Arguments, $StdinFile, $StdoutFile)
            Invoke-BuildNative -File $bash -Arguments (@('-c', $Text, 'prs') + $Arguments) -StdinFile $StdinFile -StdoutFile $StdoutFile
        }
        $sync = {
            param($names)
            $w = Join-Path $script:TempRoot ('w' + [guid]::NewGuid().ToString('N'))
            New-Item -ItemType Directory -Path $w | Out-Null
            Sync-BuildTree -Root $src -Files $names -Mirror $mirrorPosix -Tar $tarExe -Work $w -Run $run
        }
        $put = { param($rel, $text) $f = Join-Path $src $rel.Replace('/', '\'); New-Item -ItemType Directory -Force -Path (Split-Path $f) | Out-Null; [IO.File]::WriteAllText($f, $text) }
        & $put 'a.txt' 'one'
        & $put 'docs/notes' 'a file'
        & $put 'keep/x.rs' 'x'
        $old = [datetime]'2020-01-01T00:00:00Z'
        foreach ($f in Get-ChildItem -LiteralPath $src -Recurse -File) { $f.LastWriteTimeUtc = $old }
        $changed = @(& $sync @('a.txt', 'docs/notes', 'keep/x.rs'))
        Assert-Equal 3 $changed.Count 'the first copy sends everything'
        $remoteA = Join-Path $mirrorWin 'a.txt'
        Assert-True ((Get-Item -LiteralPath $remoteA).LastWriteTimeUtc -gt [datetime]::UtcNow.AddMinutes(-5)) 'a sent file gets the build machine''s time, not the PC''s old one (cargo would call it fresh)'
        $kept = (Get-Item -LiteralPath (Join-Path $mirrorWin 'keep\x.rs')).LastWriteTimeUtc
        New-Item -ItemType Directory -Force -Path (Join-Path $mirrorWin 'target') | Out-Null
        [IO.File]::WriteAllText((Join-Path $mirrorWin 'target\built.o'), 'o')
        Assert-Equal 0 @(& $sync @('a.txt', 'docs/notes', 'keep/x.rs')).Count 'nothing changed, nothing is sent'
        Assert-Equal $kept.Ticks (Get-Item -LiteralPath (Join-Path $mirrorWin 'keep\x.rs')).LastWriteTimeUtc.Ticks 'an unchanged file keeps its time'
        # A file becomes a folder (and later the reverse): the copy still goes through.
        Remove-Item -LiteralPath (Join-Path $src 'docs\notes')
        & $put 'docs/notes/one.md' 'n'
        Assert-Equal 1 @(& $sync @('a.txt', 'docs/notes/one.md', 'keep/x.rs')).Count 'a file replaced by a folder is copied'
        Assert-True (Test-Path -LiteralPath (Join-Path $mirrorWin 'docs\notes\one.md') -PathType Leaf) 'the folder is there'
        Remove-Item -LiteralPath (Join-Path $src 'docs\notes') -Recurse
        & $put 'docs/notes' 'a file again'
        Assert-Equal 1 @(& $sync @('a.txt', 'docs/notes', 'keep/x.rs')).Count 'a folder replaced by a file is copied'
        Assert-True (Test-Path -LiteralPath (Join-Path $mirrorWin 'docs\notes') -PathType Leaf) 'the file is there'
        # A file that is gone is removed there; the target folder is not touched.
        Remove-Item -LiteralPath (Join-Path $src 'keep\x.rs')
        @(& $sync @('a.txt', 'docs/notes')) | Out-Null
        Assert-True (-not (Test-Path -LiteralPath (Join-Path $mirrorWin 'keep\x.rs'))) 'a deleted file is deleted there'
        Assert-True (Test-Path -LiteralPath (Join-Path $mirrorWin 'target\built.o')) 'the target folder is left alone'
    }
    else { Write-Host 'skipped: the copy test needs Git for Windows'' bash and tar.exe' }

    # -- speed of the pure parts -----------------------------------------------------------------
    # A 50,000-line stat listing (far more than a real build) must be read well inside a second.
    $big = New-Object System.Collections.Generic.List[string]
    for ($i = 0; $i -lt 50000; $i++) { $big.Add("100 $unix target/x/f$i.o") }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $staleBig = Get-BuildStaleFiles -StatLines $big.ToArray() -Root $root
    $watch.Stop()
    Assert-Equal 50000 $staleBig.Count 'all 50,000 missing files are listed'
    Assert-True ($watch.ElapsedMilliseconds -lt 5000) "50,000 stat lines took $($watch.ElapsedMilliseconds) ms (budget 5000 ms)"
}
finally {
    Remove-Item -LiteralPath $script:TempRoot -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host "$($script:Passed) passed, $($script:Failed) failed"
if ($script:Failed -gt 0) { exit 1 }
exit 0
