# Builds with rustup's MSVC toolchain at below-normal priority, using half the CPU threads, so a
# build never competes with a game or saturates the PC. Set CARGO_BUILD_JOBS to override.
# Usage: .\build.ps1 <cargo args...>   e.g. .\build.ps1 test --release -p prestissimo-library
# (Plain $args on purpose: a param() block would make PowerShell swallow -p as -PipelineVariable.)
#
# Remote mode: with PRESTISSIMO_BUILD_HOST set (an ssh destination, such as user@build-box), `build`
# and `test` run on that Linux machine instead. The tree is copied there (tracked and untracked
# files that git does not ignore) to the same path minus the drive letter, built in place with
# cargo-xwin for x86_64-pc-windows-msvc, and the programs and DLLs come back to
# target\x86_64-pc-windows-msvc\<profile>. `test` then runs the test programs here, at
# below-normal priority. Doc tests are compiled there too (each runnable example is brought back
# and run here like the rest). Needs only what Windows ships: ssh.exe and tar.exe. docs: CLAUDE.md.
#
# Works in Windows PowerShell 5.1. The functions are pure where they can be: tests\build.tests.ps1
# dot-sources this file (its main part does not run then) and checks them with no network.

$script:BuildTriple = 'x86_64-pc-windows-msvc'
$script:BuildMinFreeGB = 10
$script:BuildSyncList = '.prestissimo-sync-list'

# -- pure helpers ---------------------------------------------------------------------------

# The build machine's path for a Windows path: no drive letter, forward slashes. Windows reads
# such a path as the same folder on the current drive, which is what the test programs' baked-in
# paths need. Refuses a path with fewer than 3 folders below the drive (a mirror is never a
# whole home folder or a drive) and any '.' or '..' part.
function ConvertTo-BuildMirrorPath {
    param([string]$Path)
    if ($Path -notmatch '^[A-Za-z]:[\\/]') { throw "Remote build needs a path on a drive, not '$Path'." }
    $parts = @($Path.Substring(3) -split '[\\/]+' | Where-Object { $_ -ne '' })
    if ($parts.Count -lt 3) { throw "Remote build refuses '$Path': a mirrored path needs at least 3 folders below the drive." }
    foreach ($part in $parts) {
        if ($part -eq '.' -or $part -eq '..' -or $part -match '[\x00-\x1f]') { throw "Remote build refuses '$Path': it has an unsafe part." }
    }
    return '/' + ($parts -join '/')
}

# The local path of a build machine path under the mirror (the reverse of the above).
function ConvertFrom-BuildMirrorPath {
    param([string]$Remote, [string]$Mirror, [string]$Root)
    if ($Remote -eq $Mirror) { return $Root }
    if (-not $Remote.StartsWith($Mirror + '/')) { throw "'$Remote' is not under $Mirror." }
    $rest = $Remote.Substring($Mirror.Length + 1)
    if ($rest -match '(^|/)\.\.(/|$)') { throw "'$Remote' has a '..' part." }
    return (Join-Path $Root $rest.Replace('/', '\'))
}

# The path as the disk spells it. The build machine tells letter case apart and Windows does not,
# so a root typed in lower case must not become a second mirror of the same tree.
function Resolve-BuildDiskCase {
    param([string]$Path)
    $full = [IO.Path]::GetFullPath($Path)
    $root = [IO.Path]::GetPathRoot($full)
    $current = $root.ToUpperInvariant()
    foreach ($segment in @($full.Substring($root.Length) -split '[\\/]+' | Where-Object { $_ -ne '' })) {
        $name = $segment
        try {
            # A pattern with no wildcard matches one entry, by its long or its short (8.3) name.
            $hits = @([IO.DirectoryInfo]::new($current).GetFileSystemInfos($segment))
            if ($hits.Count -ge 1) { $name = $hits[0].Name }
        }
        catch { }
        $current = Join-Path $current $name
    }
    return $current
}

# One word for a POSIX shell.
function ConvertTo-BashQuote {
    param([string]$Text)
    return "'" + $Text.Replace("'", "'\''") + "'"
}

# One argument of a Windows command line (the CommandLineToArgvW rules).
function ConvertTo-WinArg {
    param([string]$Text)
    if ($Text -eq '') { return '""' }
    if ($Text -notmatch '[\s"]') { return $Text }
    $t = [regex]::Replace($Text, '(\\*)"', '$1$1\"')
    $t = [regex]::Replace($t, '(\\+)$', '$1$1')
    return '"' + $t + '"'
}

# The remote command that runs a bash script with arguments: bash -c '<script>' prs 'a' 'b'.
function Get-BuildRemoteCommand {
    param([string]$Script, [string[]]$Arguments)
    $words = @('bash', '-c', (ConvertTo-BashQuote $Script), 'prs')
    foreach ($a in $Arguments) { $words += (ConvertTo-BashQuote $a) }
    return ($words -join ' ')
}

# A host name or user@host for ssh. Never starts with '-', so it cannot be taken for an option.
function Test-BuildHostName {
    param([string]$Name)
    return ($Name -match '^[A-Za-z0-9_][A-Za-z0-9_.@:\-\[\]]*$')
}

# Cargo flags that take the next argument as their value.
$script:BuildValueFlags = @('-p', '--package', '--exclude', '--test', '--bin', '--example', '--bench', '--features', '-F',
    '--target', '--profile', '-j', '--jobs', '--manifest-path', '--target-dir', '--message-format', '--color', '--config',
    '-Z', '--lockfile-path', '--artifact-dir', '--build-dir')

# Splits `build.ps1` arguments the way cargo reads them. Before a '--': cargo's flags (BuildArgs)
# and, for `test`, the test name filters (Filters). After it: the test programs' arguments.
function Split-BuildArguments {
    param([string[]]$CargoArgs)
    $build = New-Object System.Collections.Generic.List[string]
    $filters = New-Object System.Collections.Generic.List[string]
    $prog = New-Object System.Collections.Generic.List[string]
    $noFailFast = $false
    $noRun = $false
    $sub = ''
    if ($CargoArgs.Count -gt 0) { $sub = $CargoArgs[0] }
    $afterDash = $false
    $i = 1
    while ($i -lt $CargoArgs.Count) {
        $a = $CargoArgs[$i]
        if ($afterDash) { $prog.Add($a) }
        elseif ($a -eq '--') { $afterDash = $true }
        elseif ($a -eq '--no-run') { $noRun = $true }
        elseif ($a.StartsWith('-')) {
            if ($a -eq '--no-fail-fast') { $noFailFast = $true }
            $build.Add($a)
            if ($script:BuildValueFlags -contains $a -and $i + 1 -lt $CargoArgs.Count) {
                $i++
                $build.Add($CargoArgs[$i])
            }
        }
        elseif ($sub -eq 'test') { $filters.Add($a) }
        else { $build.Add($a) }
        $i++
    }
    return [pscustomobject]@{
        Subcommand = $sub
        BuildArgs  = $build.ToArray()
        Filters    = $filters.ToArray()
        ProgramArgs = $prog.ToArray()
        NoFailFast = $noFailFast
        NoRun      = $noRun
    }
}

# What `test` runs on the build machine. Doc tests are built in a pass of their own (`--doc`,
# which cargo does not take together with --no-run or with a target flag), so that pass runs
# unless --no-run is given or the arguments name targets (`--test x` and `--test=x` alike).
# With --doc alone there is no other pass. PlainArgs are the build arguments without --doc.
$script:BuildTargetFlags = @('--lib', '--bin', '--bins', '--test', '--tests', '--example', '--examples', '--bench', '--benches', '--all-targets')
function Get-BuildPasses {
    param($Parsed)
    $isTest = ($Parsed.Subcommand -eq 'test')
    $docOnly = ($isTest -and ($Parsed.BuildArgs -contains '--doc'))
    if ($docOnly -and $Parsed.NoRun) { throw 'cargo cannot skip running doc tests with --no-run (remote build refuses it too, as cargo does).' }
    $plain = @($Parsed.BuildArgs | Where-Object { $_ -ne '--doc' })
    $targeted = @($plain | Where-Object { $script:BuildTargetFlags -contains ($_ -split '=', 2)[0] }).Count -gt 0
    return [pscustomobject]@{
        DocOnly   = $docOnly
        DocPass   = ($isTest -and -not $Parsed.NoRun -and ($docOnly -or -not $targeted))
        PlainArgs = $plain
    }
}

# Cargo flags that name a place on this PC or change where the build puts things. The build
# machine cannot use them (it sees a copy of the repository, builds for one target into its own
# target folder), so remote mode refuses them. Returns the first one found, else $null.
$script:BuildRefusedFlags = @('--manifest-path', '--target-dir', '--target', '--artifact-dir', '--build-dir', '--lockfile-path', '--config')
function Get-BuildRefusedFlag {
    param([string[]]$BuildArgs)
    foreach ($a in $BuildArgs) {
        $name = ($a -split '=', 2)[0]
        if ($script:BuildRefusedFlags -contains $name) { return $name }
    }
    return $null
}

# The package name and version in a cargo package id (both the current and the old format).
function ConvertFrom-CargoPackageId {
    param([string]$Id)
    if ($Id -match '#(?:([^@#]+)@)?([^@#]+)$') {
        $name = $Matches[1]
        $version = $Matches[2]
        if (-not $name) {
            $beforeHash = $Id.Substring(0, $Id.LastIndexOf('#')).TrimEnd('/')
            $name = $beforeHash.Substring($beforeHash.LastIndexOf('/') + 1)
        }
        return [pscustomobject]@{ Name = $name; Version = $version }
    }
    if ($Id -match '^(\S+) (\S+) \(') { return [pscustomobject]@{ Name = $Matches[1]; Version = $Matches[2] } }
    throw "Cannot read the package id '$Id'."
}

# The CARGO_PKG_* variables cargo sets for a package's programs, from `cargo metadata`.
function Get-BuildPackageEnvironment {
    param($Package, [string]$ManifestDir)
    function Field($o, $n) {
        if ($o.PSObject.Properties.Name -contains $n -and $null -ne $o.$n) { return [string]$o.$n }
        return ''
    }
    $version = Field $Package 'version'
    $core = $version
    $pre = ''
    $plus = $core.IndexOf('+')
    if ($plus -ge 0) { $core = $core.Substring(0, $plus) }
    $dash = $core.IndexOf('-')
    if ($dash -ge 0) { $pre = $core.Substring($dash + 1); $core = $core.Substring(0, $dash) }
    $nums = @($core.Split('.'))
    while ($nums.Count -lt 3) { $nums += '0' }
    $authors = ''
    if ($Package.PSObject.Properties.Name -contains 'authors' -and $Package.authors) { $authors = (@($Package.authors) -join ':') }
    return [ordered]@{
        CARGO_MANIFEST_DIR = $ManifestDir
        CARGO_PKG_NAME = (Field $Package 'name')
        CARGO_PKG_VERSION = $version
        CARGO_PKG_VERSION_MAJOR = $nums[0]
        CARGO_PKG_VERSION_MINOR = $nums[1]
        CARGO_PKG_VERSION_PATCH = $nums[2]
        CARGO_PKG_VERSION_PRE = $pre
        CARGO_PKG_AUTHORS = $authors
        CARGO_PKG_DESCRIPTION = (Field $Package 'description')
        CARGO_PKG_HOMEPAGE = (Field $Package 'homepage')
        CARGO_PKG_REPOSITORY = (Field $Package 'repository')
        CARGO_PKG_LICENSE = (Field $Package 'license')
        CARGO_PKG_LICENSE_FILE = (Field $Package 'license_file')
        CARGO_PKG_RUST_VERSION = (Field $Package 'rust_version')
        CARGO_PKG_README = (Field $Package 'readme')
    }
}

# What the build machine's cargo reported (one JSON message a line, the artifact and
# build-script ones): the test programs to run, and the files and folders to bring back (the
# programs, the DLLs, the build scripts' out folders), as paths relative to the mirror.
function Read-BuildArtifacts {
    param([string[]]$Lines, [string]$Mirror)
    $programs = New-Object System.Collections.Generic.List[object]
    $bring = New-Object System.Collections.Generic.List[string]
    $bins = @{}
    $prefix = $Mirror + '/'
    function Relative($p) {
        if (-not $p.StartsWith($prefix) -or $p -match '(^|/)\.\.(/|$)') { return $null }
        return $p.Substring($prefix.Length)
    }
    $docCount = 0
    foreach ($line in $Lines) {
        if ($line.StartsWith("PRS-DOC`t")) {
            # A doc test program the build machine kept: file, package, package folder.
            $f = $line.Split("`t")
            if ($f.Count -ne 4 -or $f[1] -notmatch '^[A-Za-z0-9]+\.exe$') { throw "Cannot read the doc test line '$line'." }
            $dir = $f[3]
            if (-not ($dir -eq $Mirror -or $dir.StartsWith($prefix)) -or $dir -match '(^|/)\.\.(/|$)') { throw "The doc test package folder '$dir' is not under $Mirror." }
            $docCount++
            $exeRel = 'target/prestissimo-doctests/' + $f[1]
            $bring.Add($exeRel)
            $programs.Add([pscustomobject]@{
                Package      = $f[2]
                ManifestPath = $dir + '/Cargo.toml'
                TargetName   = ('doctest-{0:D4}' -f $docCount)
                Kinds        = @('doctest')
                Class        = 4
                SrcPath      = ''
                Executable   = $Mirror + '/' + $exeRel
            })
            continue
        }
        if ($line -notmatch '^\s*\{') { continue }
        $m = $line | ConvertFrom-Json
        if ($m.reason -eq 'build-script-executed') {
            $rel = Relative ([string]$m.out_dir)
            if (-not $rel) { throw "A build script's out folder '$($m.out_dir)' is outside $Mirror, so it cannot be brought back. The build machine must build in place at that path (not through a symbolic link, and with no other target or build folder)." }
            $bring.Add($rel)
            continue
        }
        if ($m.reason -ne 'compiler-artifact') { continue }
        $kinds = @($m.target.kind)
        if ($kinds -contains 'custom-build' -or $kinds -contains 'proc-macro') { continue }
        $files = New-Object System.Collections.Generic.List[string]
        if ($m.executable) { $files.Add([string]$m.executable) }
        foreach ($f in @($m.filenames)) { if ($f) { $files.Add([string]$f) } }
        foreach ($f in $files) {
            if ($f -match '(?i)\.(exe|dll)$') {
                $rel = Relative $f
                # The build machine builds in the mirror (its target folder is set to it). A program
                # anywhere else would be dropped, and a build with nothing brought back would look done.
                if (-not $rel) { throw "The build put '$f' outside $Mirror, so it cannot be brought back. The build machine must build in place at that path (not through a symbolic link, and with no other target folder)." }
                $bring.Add($rel)
            }
        }
        if ($m.executable -and $m.profile.test) {
            $class = 3
            if ($kinds -contains 'test') { $class = 2 }
            elseif ($kinds -contains 'bin') { $class = 1 }
            elseif ($kinds -contains 'lib' -or $kinds -contains 'rlib' -or $kinds -contains 'cdylib') { $class = 0 }
            $programs.Add([pscustomobject]@{
                Package      = (ConvertFrom-CargoPackageId $m.package_id).Name
                ManifestPath = [string]$m.manifest_path
                TargetName   = [string]$m.target.name
                Kinds        = $kinds
                Class        = $class
                SrcPath      = [string]$m.target.src_path
                Executable   = [string]$m.executable
            })
        }
        elseif ($m.executable -and $kinds -contains 'bin') {
            $bins[[string]$m.manifest_path + '|' + [string]$m.target.name] = [string]$m.executable
        }
    }
    $sorted = @($programs | Sort-Object -Property @{ Expression = 'Package' }, @{ Expression = 'Class' }, @{ Expression = 'TargetName' } -Unique)
    $unique = New-Object System.Collections.Generic.List[string]
    $seen = @{}
    foreach ($b in $bring) { if (-not $seen.ContainsKey($b)) { $seen[$b] = $true; $unique.Add($b) } }
    return [pscustomobject]@{ Programs = $sorted; Bring = $unique.ToArray(); Bins = $bins }
}

# From the build machine's `size mtime path` lines: the paths whose local copy under Root is
# missing or differs in size or modification time (to the second). Only those are copied back.
function Get-BuildStaleFiles {
    param([string[]]$StatLines, [string]$Root)
    $stale = New-Object System.Collections.Generic.List[string]
    $prefix = $Root.TrimEnd('\') + '\'
    foreach ($line in $StatLines) {
        $parts = $line.Split(' ', 3)
        if ($parts.Count -ne 3) { continue }
        $size = 0L
        $mtime = 0L
        if (-not [int64]::TryParse($parts[0], [ref]$size) -or -not [int64]::TryParse($parts[1], [ref]$mtime)) { continue }
        $rel = $parts[2]
        $info = [System.IO.FileInfo]::new($prefix + $rel.Replace('/', '\'))
        if (-not $info.Exists -or $info.Length -ne $size -or ([DateTimeOffset]$info.LastWriteTimeUtc).ToUnixTimeSeconds() -ne $mtime) {
            $stale.Add($rel)
        }
    }
    return $stale.ToArray()
}

# The `size time path` value of a local file: its size and its modification time in ticks (not
# rounded: a same-size edit a moment after the listed one must still count as a change).
function Get-BuildFileKey {
    param([string]$Path)
    $info = [System.IO.FileInfo]::new($Path)
    return [string]$info.Length + ' ' + [string]$info.LastWriteTimeUtc.Ticks
}

# Of the files under Root, those the `size time path` lines (this PC's values, as last sent) do
# not match: not there, another size, or another modification time. Only those are sent, so
# cargo sees only what really changed. Paths are compared letter for letter, as the build
# machine does: a rename that only changes the case is a new file there.
function Get-BuildChangedFiles {
    param([string[]]$Files, [string[]]$RemoteStatLines, [string]$Root)
    $have = New-Object 'System.Collections.Generic.Dictionary[string,string]' ([StringComparer]::Ordinal)
    foreach ($line in $RemoteStatLines) {
        $parts = $line.Split(' ', 3)
        if ($parts.Count -eq 3) { $have[$parts[2]] = $parts[0] + ' ' + $parts[1] }
    }
    $prefix = $Root.TrimEnd('\') + '\'
    $changed = New-Object System.Collections.Generic.List[string]
    foreach ($rel in $Files) {
        $key = Get-BuildFileKey ($prefix + $rel.Replace('/', '\'))
        $kept = $null
        if (-not $have.TryGetValue($rel, [ref]$kept) -or $kept -ne $key) { $changed.Add($rel) }
    }
    return $changed.ToArray()
}

# The `size time path` lines (this PC's size and modification time) kept on the build machine as
# the list of what it was sent. What changed is decided against this list, not against the build
# machine's own file times, which are set when a file arrives.
function Get-BuildListLines {
    param([string[]]$Files, [string]$Root)
    $prefix = $Root.TrimEnd('\') + '\'
    $lines = New-Object System.Collections.Generic.List[string]
    foreach ($rel in $Files) {
        $lines.Add((Get-BuildFileKey ($prefix + $rel.Replace('/', '\'))) + ' ' + $rel)
    }
    return $lines.ToArray()
}

# How far the build machine's clock is ahead of this one, in ms, from its time (ms since 1970)
# and this PC's time just before and after asking.
function Get-BuildClockOffsetMs {
    param([int64]$RemoteMs, [int64]$BeforeMs, [int64]$AfterMs)
    return ($RemoteMs - [int64][Math]::Floor(($BeforeMs + $AfterMs) / 2))
}

# The files to copy: tracked and untracked, not ignored, that exist. Names stay plain ASCII on
# purpose (tar.exe and the build machine then agree on them).
function Get-BuildSyncFiles {
    param([string]$Root)
    $tmp = [IO.Path]::GetTempFileName()
    try {
        $code = Invoke-BuildNative -File 'git' -Arguments @('-C', $Root, 'ls-files', '-co', '--exclude-standard', '-z') -StdoutFile $tmp
        if ($code -ne 0) { throw "git ls-files failed (exit code $code)." }
        $bytes = [IO.File]::ReadAllBytes($tmp)
    }
    finally { Remove-Item -LiteralPath $tmp -Force -ErrorAction SilentlyContinue }
    foreach ($b in $bytes) {
        if ($b -gt 126 -or ($b -lt 32 -and $b -ne 0)) { throw 'Remote build copies only files with plain ASCII names. Rename the one with other characters in its name.' }
    }
    $names = [Text.Encoding]::ASCII.GetString($bytes).Split([char]0) | Where-Object { $_ -ne '' } | Sort-Object -Unique -CaseSensitive
    $files = New-Object System.Collections.Generic.List[string]
    foreach ($n in $names) {
        # Never the target folder, even a file somebody force-added to git.
        if ($n -eq 'target' -or $n.StartsWith('target/')) { continue }
        if (Test-Path -LiteralPath (Join-Path $Root $n.Replace('/', '\')) -PathType Leaf) { $files.Add($n) }
    }
    return $files.ToArray()
}

# -- running programs -----------------------------------------------------------------------

# Runs a program to the end with the arguments quoted properly; its input and output may be files
# (binary safe; the program must skip the first line of its input, see below). Its error output
# goes to this window. Returns the exit code.
function Invoke-BuildNative {
    param([string]$File, [string[]]$Arguments, [string]$StdinFile, [string]$StdoutFile)
    # System.Diagnostics.Process directly: Start-Process -Wait costs a second a call.
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $found = Get-Command $File -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    $psi.FileName = if ($found) { $found.Source } else { $File }
    $psi.Arguments = (@($Arguments | ForEach-Object { ConvertTo-WinArg $_ })) -join ' '
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = [bool]$StdinFile
    $psi.RedirectStandardOutput = [bool]$StdoutFile
    $p = [System.Diagnostics.Process]::Start($psi)
    $outStream = $null
    $copy = $null
    try {
        if ($StdoutFile) {
            $outStream = [System.IO.File]::Create($StdoutFile)
            $copy = $p.StandardOutput.BaseStream.CopyToAsync($outStream)
        }
        if ($StdinFile) {
            # The StreamWriter around the pipe may have written a byte order mark when it was made
            # (it depends on the console's code page). So the input starts with a line the program
            # skips: the mark, if there is one, and a newline. The file follows byte for byte.
            $in = [System.IO.File]::OpenRead($StdinFile)
            try {
                $stream = $p.StandardInput.BaseStream
                $stream.WriteByte(10)
                $in.CopyTo($stream)
                $stream.Close()
            }
            catch [System.IO.IOException] { }
            finally { $in.Dispose() }
        }
        if ($copy) { $copy.Wait() }
        $p.WaitForExit()
        return $p.ExitCode
    }
    finally {
        if ($outStream) { $outStream.Dispose() }
        $p.Dispose()
    }
}

function Invoke-BuildSsh {
    param([string]$HostName, [string]$RemoteCommand, [string]$StdinFile, [string]$StdoutFile)
    $opts = @('-o', 'BatchMode=yes', '-o', 'ConnectTimeout=15', '-o', 'ServerAliveInterval=30')
    if (-not $StdinFile) { $opts += '-n' }
    return (Invoke-BuildNative -File 'ssh.exe' -Arguments ($opts + @($HostName, $RemoteCommand)) -StdinFile $StdinFile -StdoutFile $StdoutFile)
}

# -- the scripts that run on the build machine ------------------------------------------------

# First step of a copy. Stdin: a small archive with the new list of what is sent
# (.prestissimo-sync-list.new) and the paths about to be unpacked (.prestissimo-sync-touch).
# Arguments: mirror path, free GB needed. Files this tool sent before and that are gone from the
# new list are deleted first (only those, one by one: nothing else in the folder, and never the
# target folder), so a path that changes between a file and a folder unpacks cleanly after.
# With nothing to unpack the new list is kept at once.
$script:BuildPrepareScript = @'
set -eu
IFS= read -r _ || true
m=$1
need=$2
case $m in /*) ;; *) echo "mirror path is not absolute: $m" >&2; exit 2;; esac
case $m in *..*) echo "mirror path has a '..': $m" >&2; exit 2;; esac
n=$(printf '%s' "$m" | awk -F/ '{c=0; for (i = 1; i <= NF; i++) if ($i != "") c++; print c}')
if [ "$n" -lt 3 ]; then echo "refusing a mirror path with fewer than 3 components: $m" >&2; exit 2; fi
mkdir -p -- "$m"
cd -- "$m"
if [ "$(pwd -P)" != "$m" ]; then
  echo "The mirror $m is really $(pwd -P) (a symbolic link is in the way). Cargo and the test programs would see another path, so nothing is built. Make $m a real folder there." >&2
  exit 2
fi
avail=$(df -Pk . | awk 'NR==2 {print $4}')
if [ "$avail" -lt $((need * 1048576)) ]; then
  echo "The build machine has only $((avail / 1048576)) GB free; a build needs at least $need GB. Free some space there, then run again." >&2
  exit 90
fi
old=$(mktemp)
new=$(mktemp)
trap 'rm -f "$old" "$new"' EXIT
tar -xzif - --no-same-owner
if [ -f .prestissimo-sync-list ]; then
  sed 's/^[0-9]* [0-9]* //' .prestissimo-sync-list | LC_ALL=C sort > "$old"
  sed 's/^[0-9]* [0-9]* //' .prestissimo-sync-list.new | LC_ALL=C sort > "$new"
  LC_ALL=C comm -23 "$old" "$new" | while IFS= read -r f; do
    case $f in ''|/*|*..*|target|target/*|.prestissimo-sync-*) continue;; esac
    rm -f -- "$f"
    rmdir -p --ignore-fail-on-non-empty -- "$(dirname -- "$f")" 2>/dev/null || true
  done
fi
if [ ! -s .prestissimo-sync-touch ]; then
  mv -f .prestissimo-sync-list.new .prestissimo-sync-list
  rm -f .prestissimo-sync-touch
fi
'@

# Second step. Stdin: the changed files. Arguments: mirror path. Unpacks them, then sets every
# one to the build machine's own current time: cargo calls a source file fresh when it is not
# newer than the unit's last compile, and this PC's clock and the time of the edit say nothing
# about that. Unchanged files keep their times, so nothing else rebuilds. Last, the new list
# replaces the old one.
$script:BuildUnpackScript = @'
set -eu
IFS= read -r _ || true
cd -- "$1"
tar -xzif - --no-same-owner
xargs -d '\n' touch -- < .prestissimo-sync-touch
mv -f .prestissimo-sync-list.new .prestissimo-sync-list
rm -f .prestissimo-sync-touch
'@

# What the build machine was sent before: this PC's `size mtime path` lines for the files that
# are still there, after a first line `PRS-NOW <ms>` with its clock. A mirror that is not there
# yet lists nothing but the clock.
$script:BuildPrevScript = @'
set -eu
printf 'PRS-NOW %s\n' "$(( $(date +%s%N) / 1000000 ))"
[ -d "$1" ] || exit 0
cd -- "$1"
[ -f .prestissimo-sync-list ] || exit 0
while IFS= read -r line; do
  rest=${line#* }
  path=${rest#* }
  if [ -f "$path" ]; then printf '%s\n' "$line"; fi
done < .prestissimo-sync-list
'@

# Builds in place. Arguments: mirror path, toolchain, 1 to also print `cargo metadata`, the
# SHA-256 of this PC's Cargo.lock (or -), the number of cargo arguments of the build pass (0: no
# build pass), the number of the doc test pass (0: none), 1 when a package with no library may
# be skipped by the doc test pass, then those cargo arguments, the build pass's first. Prints
# PRS-LOCK-CHANGED when the build left another Cargo.lock than the one it was sent, then the
# artifact lines and the doc test lines (the rest of cargo's output goes to stderr).
# The doc test pass compiles every doc test (rustdoc cross-compiles them) and hands each runnable
# one to a runner that keeps its program in target/prestissimo-doctests, so it can run on the PC.
$script:BuildRunScript = @'
set -u
export PATH="$HOME/.cargo/bin:$PATH"
export RUSTUP_TOOLCHAIN=$2
export XWIN_ACCEPT_LICENSE=1
m=$1
meta=$3
lock=$4
n=$5
k=$6
soft=$7
shift 7
build=("${@:1:$n}")
doc=("${@:$((n + 1)):$k}")
cd -- "$m" || exit 2
if [ "$(pwd -P)" != "$m" ]; then echo "The mirror $m is really $(pwd -P): a symbolic link is in the way." >&2; exit 2; fi
# Always the mirror's own target folder, whatever the build machine's cargo settings say.
export CARGO_TARGET_DIR="$m/target"
unset CARGO_BUILD_TARGET_DIR
export CARGO_BUILD_BUILD_DIR="$m/target"
t=x86_64-pc-windows-msvc
if ! rustup target list --toolchain "$RUSTUP_TOOLCHAIN" --installed 2>/dev/null | grep -qx "$t"; then
  rustup target add --toolchain "$RUSTUP_TOOLCHAIN" "$t" >&2 || exit 3
fi
mkdir -p target
: > target/prestissimo-build.json
if [ "$n" -gt 0 ]; then
  cargo xwin "${build[@]}" --target "$t" --message-format json-render-diagnostics > target/prestissimo-build.json
  rc=$?
  if [ "$rc" -ne 0 ]; then exit "$rc"; fi
fi
d="$m/target/prestissimo-doctests"
if [ "$k" -gt 0 ]; then
  mkdir -p -- "$d"
  find "$d" -maxdepth 1 -type f -delete
  # Cargo splits a runner on spaces, so the runner lives in a path with none. It runs through
  # /bin/sh, so a temp folder mounted noexec does not matter.
  r=$(mktemp -t prs-doc-runner.XXXXXX) || exit 1
  case "$r" in *[[:space:]]*) echo "error: the build machine's temp folder has a space in its path" >&2; rm -f -- "$r"; exit 1;; esac
  cat > "$r" <<'RUNNER'
#!/bin/sh
f=$(mktemp "$PRS_DOC_DIR/XXXXXXXX") || exit 1
cp -- "$1" "$f.exe" || exit 1
rm -f -- "$f"
printf 'PRS-DOC\t%s\t%s\t%s\n' "${f##*/}.exe" "$CARGO_PKG_NAME" "$CARGO_MANIFEST_DIR" >> "$PRS_DOC_DIR/list.txt"
exit 0
RUNNER
  chmod +x "$r"
  doc_out=$(mktemp)
  doc_err=$(mktemp)
  CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUNNER="/bin/sh $r" PRS_DOC_DIR="$d" cargo xwin "${doc[@]}" --target "$t" > "$doc_out" 2> "$doc_err"
  rc=$?
  if [ "$rc" -ne 0 ] && [ "$soft" = 1 ] && grep -q 'no library targets found' "$doc_err"; then
    rc=0
    grep -v 'no library targets found' "$doc_err" >&2
  else
    cat "$doc_err" >&2
  fi
  if [ "$rc" -ne 0 ]; then cat "$doc_out" >&2; fi
  rm -f "$doc_out" "$doc_err" "$r"
  if [ "$rc" -ne 0 ]; then exit "$rc"; fi
fi
if [ -f Cargo.lock ]; then now=$(sha256sum Cargo.lock | cut -d' ' -f1); else now=-; fi
if [ "$now" != "$lock" ]; then echo PRS-LOCK-CHANGED; fi
grep -E '"executable":"|\.dll"|"reason":"build-script-executed"' target/prestissimo-build.json || true
if [ "$k" -gt 0 ] && [ -f "$d/list.txt" ]; then cat "$d/list.txt"; fi
if [ "$meta" = 1 ]; then
  echo PRS-METADATA
  cargo metadata --format-version 1 --no-deps --offline
fi
'@

# Lists the files (stdin, one path a line, relative to the mirror; a folder means every file in
# it) as `size mtime path`. A mirror that is not there yet lists nothing.
$script:BuildStatScript = @'
set -eu
IFS= read -r _ || true
[ -d "$1" ] || exit 0
cd -- "$1"
xargs -d '\n' sh -c 'find "$@" -type f -exec stat -c "%s %Y %n" {} + || true' prs
'@

# Packs the files (stdin, one path a line) to stdout.
$script:BuildPackScript = @'
set -eu
IFS= read -r _ || true
cd -- "$1"
tar --hard-dereference -cf - -T -
'@

# -- the remote build ---------------------------------------------------------------------------

function Get-BuildToolchain {
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustc = Join-Path $cargoHome 'bin\rustc.exe'
    if (-not (Test-Path -LiteralPath $rustc)) {
        $found = Get-Command rustc -ErrorAction SilentlyContinue
        if (-not $found) { throw 'Rust is not installed here: get it from https://rustup.rs (the MSVC toolchain). The build machine builds with the same version.' }
        $rustc = $found.Source
    }
    $text = (& $rustc --version) -join ' '
    if ($text -notmatch '^rustc (\d+\.\d+\.\d+) ') { throw "Remote build needs a released Rust version here, not '$text'." }
    return $Matches[1]
}

function Write-BuildStep {
    param([string]$Text)
    Write-Host "[remote] $Text"
}

# Copies what changed in the tree to the build machine, in two steps (see the scripts above), and
# returns the paths that were sent. Run is a script block that runs one of those scripts there:
# (the script's text, its arguments, a stdin file or $null, a stdout file or $null) and gives its exit code. The tests run the
# scripts in a local bash instead of over ssh.
function Sync-BuildTree {
    param([string]$Root, [string[]]$Files, [string]$Mirror, [string]$Tar, [string]$Work, [scriptblock]$Run)
    $utf8 = New-Object Text.UTF8Encoding($false)
    # What the build machine was sent before is its list, not its own file times (those are
    # set as files arrive). It also tells the time there.
    $haveFile = Join-Path $Work 'have.txt'
    $beforeMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    $code = & $Run $script:BuildPrevScript @($Mirror) $null $haveFile
    $afterMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    if ($code -ne 0) { throw "Listing the build machine's copy failed (exit code $code)." }
    $haveLines = @([IO.File]::ReadAllLines($haveFile) | Where-Object { $_ -notmatch '^PRS-NOW ' })
    foreach ($l in [IO.File]::ReadAllLines($haveFile)) {
        if ($l -match '^PRS-NOW (\d+)$') {
            $offset = Get-BuildClockOffsetMs -RemoteMs ([int64]$Matches[1]) -BeforeMs $beforeMs -AfterMs $afterMs
            if ([Math]::Abs($offset) -gt 1000) {
                Write-Host ("warning: the build machine's clock is {0:N1} s {1} this PC's. Changed files get the build machine's time, so builds are right, but fix the clocks." -f ([Math]::Abs($offset) / 1000), $(if ($offset -gt 0) { 'ahead of' } else { 'behind' }))
            }
        }
    }
    $changed = @(Get-BuildChangedFiles -Files $Files -RemoteStatLines $haveLines -Root $Root)
    $changedFile = Join-Path $Work 'changed.txt'
    [IO.File]::WriteAllText($changedFile, (($changed -join "`n") + $(if ($changed.Count) { "`n" } else { '' })), $utf8)
    $markerDir = Join-Path $Work 'marker'
    New-Item -ItemType Directory -Path $markerDir | Out-Null
    [IO.File]::WriteAllText((Join-Path $markerDir ($script:BuildSyncList + '.new')), (((Get-BuildListLines -Files $Files -Root $Root) -join "`n") + "`n"), $utf8)
    Copy-Item -LiteralPath $changedFile -Destination (Join-Path $markerDir '.prestissimo-sync-touch')
    $markerArchive = Join-Path $Work 'marker.tar.gz'
    $code = Invoke-BuildNative -File $Tar -Arguments @('-czf', $markerArchive, '-C', $markerDir, ($script:BuildSyncList + '.new'), '.prestissimo-sync-touch')
    if ($code -ne 0) { throw "tar.exe could not pack the tree (exit code $code)." }
    # Step one removes what is gone (before anything unpacks over it) and checks the space.
    $code = & $Run $script:BuildPrepareScript @($Mirror, [string]$script:BuildMinFreeGB) $markerArchive $null
    if ($code -ne 0) { throw "Copying the tree to the build machine failed (exit code $code)." }
    # Step two unpacks what changed and gives it the build machine's time.
    if ($changed.Count -gt 0) {
        $archive = Join-Path $Work 'changed.tar.gz'
        $code = Invoke-BuildNative -File $Tar -Arguments @('-czf', $archive, '-C', $Root, '-T', $changedFile)
        if ($code -ne 0) { throw "tar.exe could not pack the tree (exit code $code)." }
        $code = & $Run $script:BuildUnpackScript @($Mirror) $archive $null
        if ($code -ne 0) { throw "Copying the tree to the build machine failed (exit code $code)." }
    }
    return $changed
}

function Invoke-BuildRemote {
    param([string]$HostName, [string[]]$CargoArgs)
    $root = Resolve-BuildDiskCase $PSScriptRoot
    if (-not (Test-BuildHostName $HostName)) { throw 'PRESTISSIMO_BUILD_HOST must be an ssh host name or user@host.' }
    $parsed = Split-BuildArguments $CargoArgs
    if ($parsed.Subcommand -ne 'build' -and $parsed.Subcommand -ne 'test') {
        throw "Remote build runs 'build' and 'test' only (got '$($parsed.Subcommand)'). Unset PRESTISSIMO_BUILD_HOST to run it here."
    }
    $refused = Get-BuildRefusedFlag $parsed.BuildArgs
    if ($refused) {
        throw "Remote build does not take $refused (it names a place on this PC, or changes where the build goes). Unset PRESTISSIMO_BUILD_HOST to run it here."
    }
    $null = Get-BuildPasses $parsed
    $mirror = ConvertTo-BuildMirrorPath $root
    $toolchain = Get-BuildToolchain
    $tar = Join-Path $env:SystemRoot 'System32\tar.exe'
    if (-not (Test-Path -LiteralPath $tar)) { throw 'Windows tar.exe was not found (Windows 10 1803 or later has it).' }
    if (-not (Get-Command ssh.exe -ErrorAction SilentlyContinue)) { throw 'ssh.exe was not found: add the Windows OpenSSH client (Settings, Optional features).' }
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) { throw 'git was not found on PATH.' }
    $work = Join-Path ([IO.Path]::GetTempPath()) ('prestissimo-remote-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $work | Out-Null
    $times = [ordered]@{}
    try {
        # 1. Copy the tree.
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $files = Get-BuildSyncFiles $root
        $changed = @(Sync-BuildTree -Root $root -Files $files -Mirror $mirror -Tar $tar -Work $work -Run {
                param($Text, $Arguments, $StdinFile, $StdoutFile)
                Invoke-BuildSsh -HostName $HostName -RemoteCommand (Get-BuildRemoteCommand $Text $Arguments) -StdinFile $StdinFile -StdoutFile $StdoutFile
            })
        $times['sync'] = $watch.Elapsed.TotalSeconds
        Write-BuildStep ("copied $($changed.Count) of $($files.Count) files ({0:N1} s)" -f $times['sync'])

        # 2. Build there.
        $watch = [Diagnostics.Stopwatch]::StartNew()
        # `test` builds the programs with --no-run and runs them here, and the doc tests in a pass of
        # their own (see Get-BuildPasses).
        $isTest = ($parsed.Subcommand -eq 'test')
        $passes = Get-BuildPasses $parsed
        $docOnly = $passes.DocOnly
        $docPass = $passes.DocPass
        $plainArgs = $passes.PlainArgs
        $buildCargo = @()
        if (-not $docOnly) {
            $buildCargo = @($parsed.Subcommand)
            if ($isTest) { $buildCargo += '--no-run' }
            $buildCargo += $plainArgs
        }
        $docCargo = @()
        if ($docPass) { $docCargo = @('test', '--doc') + $plainArgs + @($parsed.Filters) }
        $soft = '0'
        if (-not $docOnly) { $soft = '1' }
        $cargo = $buildCargo + $docCargo
        $wantMeta = '0'
        if ($parsed.Subcommand -eq 'test' -and -not $parsed.NoRun) { $wantMeta = '1' }
        $lockFile = Join-Path $root 'Cargo.lock'
        $lockSha = '-'
        if (Test-Path -LiteralPath $lockFile -PathType Leaf) { $lockSha = (Get-FileHash -LiteralPath $lockFile -Algorithm SHA256).Hash.ToLowerInvariant() }
        $remote = Get-BuildRemoteCommand $script:BuildRunScript (@($mirror, $toolchain, $wantMeta, $lockSha, [string]$buildCargo.Count, [string]$docCargo.Count, $soft) + $cargo)
        $out = Join-Path $work 'build.out'
        $code = Invoke-BuildSsh -HostName $HostName -RemoteCommand $remote -StdoutFile $out
        if ($code -ne 0) { Write-Host "The build failed (exit code $code)."; return $code }
        $times['build'] = $watch.Elapsed.TotalSeconds
        Write-BuildStep ("built ({0:N1} s)" -f $times['build'])
        $lines = [IO.File]::ReadAllLines($out, [Text.Encoding]::UTF8)
        if ($lines -contains 'PRS-LOCK-CHANGED') {
            Write-Host 'error: the build machine had to change Cargo.lock (a Cargo.toml has a dependency the lock does not match). A local build would have updated it here. Run `cargo update -w` here, commit the new Cargo.lock, then run again.'
            return 1
        }
        $metaAt = [Array]::IndexOf($lines, 'PRS-METADATA')
        $artifactLines = $lines
        $metadata = $null
        if ($metaAt -ge 0) {
            $artifactLines = $lines[0..($metaAt - 1)]
            $metadata = $lines[$metaAt + 1] | ConvertFrom-Json
        }
        $found = Read-BuildArtifacts -Lines $artifactLines -Mirror $mirror

        # 3. Bring the programs, the DLLs and the build scripts' out folders back.
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $copied = 0
        if ($found.Bring.Count -gt 0) {
            $wantFile = Join-Path $work 'want.txt'
            [IO.File]::WriteAllText($wantFile, (($found.Bring -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
            $statFile = Join-Path $work 'stat.txt'
            $code = Invoke-BuildSsh -HostName $HostName -RemoteCommand (Get-BuildRemoteCommand $script:BuildStatScript @($mirror)) -StdinFile $wantFile -StdoutFile $statFile
            if ($code -ne 0) { throw "Listing the build's files failed (exit code $code)." }
            $stale = @(Get-BuildStaleFiles -StatLines ([IO.File]::ReadAllLines($statFile)) -Root $root)
            if ($stale.Count -gt 0) {
                $staleFile = Join-Path $work 'stale.txt'
                [IO.File]::WriteAllText($staleFile, (($stale -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
                $back = Join-Path $work 'back.tar'
                $code = Invoke-BuildSsh -HostName $HostName -RemoteCommand (Get-BuildRemoteCommand $script:BuildPackScript @($mirror)) -StdinFile $staleFile -StdoutFile $back
                if ($code -ne 0) { throw "Copying the build back failed (exit code $code)." }
                # The doc test programs have new names every run: drop the last run's (this folder's own
                # files only, never a tree) before the new ones arrive.
                $docDir = Join-Path $root 'target\prestissimo-doctests'
                if ($found.Bring | Where-Object { $_.StartsWith('target/prestissimo-doctests/') }) {
                    if (Test-Path -LiteralPath $docDir -PathType Container) {
                        Get-ChildItem -LiteralPath $docDir -Filter '*.exe' -File | Remove-Item -Force -ErrorAction SilentlyContinue
                    }
                }
                $code = Invoke-BuildNative -File $tar -Arguments @('-xf', $back, '-C', $root)
                if ($code -ne 0) { throw "tar.exe could not unpack the build (exit code $code)." }
                $copied = $stale.Count
            }
            foreach ($rel in $found.Bring) {
                if ($rel -match '(?i)\.(exe|dll)$' -and -not (Test-Path -LiteralPath (Join-Path $root $rel.Replace('/', '\')) -PathType Leaf)) {
                    throw "$rel did not come back from the build machine."
                }
            }
        }
        $times['back'] = $watch.Elapsed.TotalSeconds
        Write-BuildStep ("copied back $copied files ({0:N1} s)" -f $times['back'])
        New-Item -ItemType Directory -Force -Path (Join-Path $root 'target\tmp') | Out-Null
        if ($parsed.Subcommand -eq 'build' -or $parsed.NoRun) {
            Write-BuildStep ("done: programs are in target\$($script:BuildTriple)\ (sync {0:N1} s, build {1:N1} s, copy back {2:N1} s)" -f $times['sync'], $times['build'], $times['back'])
            return 0
        }

        # 4. Run the test programs here.
        $watch = [Diagnostics.Stopwatch]::StartNew()
        $result = Invoke-BuildPrograms -Found $found -Metadata $metadata -Mirror $mirror -Root $root -Filters $parsed.Filters -ProgramArgs $parsed.ProgramArgs -NoFailFast $parsed.NoFailFast
        $times['run'] = $watch.Elapsed.TotalSeconds
        Write-BuildStep ("times: sync {0:N1} s, build {1:N1} s, copy back {2:N1} s, run {3:N1} s" -f $times['sync'], $times['build'], $times['back'], $times['run'])
        return $result
    }
    finally { Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue }
}

# Runs each test program this build made, as cargo would: in its package's folder, with the
# package's CARGO_* variables, at below-normal priority, with the filter and the arguments after
# '--'. Gives every program's result line at the end. Returns 0 only when every program passed.
function Invoke-BuildPrograms {
    param($Found, $Metadata, [string]$Mirror, [string]$Root, [string[]]$Filters, [string[]]$ProgramArgs, [bool]$NoFailFast)
    $byManifest = @{}
    if ($Metadata) { foreach ($p in $Metadata.packages) { $byManifest[[string]$p.manifest_path] = $p } }
    $argText = (@($Filters) + @($ProgramArgs) | ForEach-Object { ConvertTo-WinArg $_ }) -join ' '
    $docs = 0
    $summary = New-Object System.Collections.Generic.List[string]
    $passed = 0; $failed = 0; $ignored = 0
    $allOk = $true
    foreach ($prog in $Found.Programs) {
        $exe = ConvertFrom-BuildMirrorPath -Remote $prog.Executable -Mirror $Mirror -Root $Root
        $manifestDir = ConvertFrom-BuildMirrorPath -Remote ($prog.ManifestPath.Substring(0, $prog.ManifestPath.LastIndexOf('/'))) -Mirror $Mirror -Root $Root
        $isDoc = ($prog.Kinds -contains 'doctest')
        if ($isDoc) { $what = "doc test $($prog.TargetName)"; $docs++ }
        elseif ($prog.Kinds -contains 'test') { $what = "tests\$($prog.TargetName)" }
        else { $what = "unittests $($prog.TargetName)" }
        $label = "$($prog.Package) $what"
        Write-Host ''
        Write-Host "     Running $what ($($prog.Package))"
        $psi = New-Object System.Diagnostics.ProcessStartInfo
        $psi.FileName = $exe
        $psi.Arguments = if ($isDoc) { '' } else { $argText }
        $psi.WorkingDirectory = $manifestDir
        $psi.UseShellExecute = $false
        $psi.RedirectStandardOutput = $true
        $psi.StandardOutputEncoding = [Text.Encoding]::UTF8
        $pkg = $byManifest[$prog.ManifestPath]
        if ($pkg) {
            $vars = Get-BuildPackageEnvironment -Package $pkg -ManifestDir $manifestDir
        }
        else {
            $vars = [ordered]@{ CARGO_MANIFEST_DIR = $manifestDir; CARGO_PKG_NAME = $prog.Package }
        }
        $vars['CARGO_CRATE_NAME'] = $prog.TargetName.Replace('-', '_')
        $vars['CARGO_TARGET_TMPDIR'] = (Join-Path $Root 'target\tmp')
        foreach ($k in $Found.Bins.Keys) {
            if ($k.StartsWith($prog.ManifestPath + '|')) {
                $binName = $k.Substring($prog.ManifestPath.Length + 1)
                $vars["CARGO_BIN_EXE_$binName"] = ConvertFrom-BuildMirrorPath -Remote $Found.Bins[$k] -Mirror $Mirror -Root $Root
            }
        }
        foreach ($k in $vars.Keys) { $psi.EnvironmentVariables[$k] = [string]$vars[$k] }
        $resultLine = ''
        $proc = [System.Diagnostics.Process]::Start($psi)
        try { $proc.PriorityClass = 'BelowNormal' } catch {}
        while ($null -ne ($line = $proc.StandardOutput.ReadLine())) {
            Write-Host $line
            if ($line -match '^test result: ') { $resultLine = $line }
        }
        $proc.WaitForExit()
        $exit = $proc.ExitCode
        if ($isDoc) {
            # A doc test is a program that passes by exiting 0.
            if ($exit -eq 0) { $resultLine = 'test result: ok. 1 passed; 0 failed; 0 ignored'; } else { $resultLine = 'test result: FAILED. 0 passed; 1 failed; 0 ignored' }
        }
        if ($resultLine -match '(\d+) passed; (\d+) failed; (\d+) ignored') {
            $passed += [int]$Matches[1]; $failed += [int]$Matches[2]; $ignored += [int]$Matches[3]
        }
        if ($resultLine -eq '') { $resultLine = "no result line (exit code $exit)" }
        if ($exit -ne 0) { $resultLine = "FAILED, exit code ${exit}: $resultLine" }
        $summary.Add("$label : $resultLine")
        if ($exit -ne 0) {
            $allOk = $false
            if (-not $NoFailFast) { Write-Host "error: test failed, to continue after a failure pass --no-fail-fast"; break }
        }
    }
    Write-Host ''
    Write-Host 'Results by program:'
    foreach ($s in $summary) { Write-Host "  $s" }
    Write-Host ("Totals: {0} passed; {1} failed; {2} ignored; {3} programs ({4} of them doc tests)" -f $passed, $failed, $ignored, $summary.Count, $docs)
    if ($allOk) { return 0 }
    return 1
}

# -- the way it has always been: cargo on this PC ----------------------------------------------

function Invoke-BuildLocal {
    param([string[]]$CargoArgs)
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $bin = Join-Path $cargoHome 'bin'
    if (Test-Path -LiteralPath (Join-Path $bin 'cargo.exe')) {
        # rustup's toolchain first: another rustc earlier on PATH (a GNU toolchain from a package
        # manager, say) cannot build this.
        $env:RUSTC = Join-Path $bin 'rustc.exe'
        $env:PATH = "$bin;$env:PATH"
        $cargo = Join-Path $bin 'cargo.exe'
    } else {
        $cargo = (Get-Command cargo -ErrorAction SilentlyContinue).Source
        if (-not $cargo) { Write-Error 'Rust is not installed: get it from https://rustup.rs (the MSVC toolchain).'; return 1 }
    }
    if (-not $env:CARGO_BUILD_JOBS) { $env:CARGO_BUILD_JOBS = [string][Math]::Max(1, [Math]::Floor([Environment]::ProcessorCount / 2)) }
    $p = Start-Process -FilePath $cargo -ArgumentList $CargoArgs -NoNewWindow -PassThru -WorkingDirectory $PSScriptRoot
    $null = $p.Handle   # keeps ExitCode readable after exit
    try { $p.PriorityClass = 'BelowNormal' } catch {}
    $p.WaitForExit()
    return $p.ExitCode
}

# Main part: skipped when the tests dot-source this file.
if ($MyInvocation.InvocationName -ne '.') {
    $cargoArgs = if ($args.Count) { [string[]]$args } else { @('build', '--release') }
    if ($env:PRESTISSIMO_BUILD_HOST) {
        try { $exitCode = Invoke-BuildRemote -HostName $env:PRESTISSIMO_BUILD_HOST -CargoArgs $cargoArgs }
        catch { Write-Host "error: $($_.Exception.Message)"; $exitCode = 1 }
    }
    else {
        $exitCode = Invoke-BuildLocal -CargoArgs $cargoArgs
    }
    exit ([int]($exitCode | Select-Object -Last 1))
}
