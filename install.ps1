<#
.SYNOPSIS
    Installs prestissimo for the current user (no admin rights needed).

.DESCRIPTION
    From a source checkout this builds prestissimo first (.\build.ps1 build --release; Rust must be
    installed). It then copies prestissimo.exe, prestissimo-engine.exe, prestissimo-mcp.exe and prestissimo-start.exe to
    %LOCALAPPDATA%\Programs\prestissimo, with the claude.ai relay Worker's source (relay, without its
    installed packages or any local secrets file) next to them, adds that folder to your user
    PATH (the machine PATH is never touched) and checks your Apple Music token with
    `prestissimo setup --check`. The claude.ai relay runs inside the player; a prestissimo-relay.exe
    an older release installed is stopped and removed, and its sign-in entry is replaced by the
    player's.

    -Uninstall removes the sign-in entry for claude.ai, the programs, the relay folder and the PATH
    entry. Your token, settings and library (%APPDATA%\prestissimo and %LOCALAPPDATA%\prestissimo) stay
    unless you add -RemoveData.

.PARAMETER Uninstall
    Remove prestissimo instead of installing it.

.PARAMETER RemoveData
    With -Uninstall: also delete your token, settings, library and logs.

.PARAMETER NoBuild
    Install what is already built in target\release instead of building first.

.PARAMETER InstallDir
    Where the programs go. Default: %LOCALAPPDATA%\Programs\prestissimo.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -Uninstall
#>
[CmdletBinding()]
param(
    [switch]$Uninstall,
    [switch]$RemoveData,
    [switch]$NoBuild,
    [string]$InstallDir = ''
)

# Works in Windows PowerShell 5.1 and PowerShell 7. The functions below are pure where they can
# be (tests/install.tests.ps1 dot-sources this file and runs them against temporary folders);
# only Invoke-PrestissimoInstall and Invoke-PrestissimoUninstall touch the real PATH and folders.

$script:PrestissimoRoot = $PSScriptRoot
# Where the one-line install (`irm .../install.ps1 | iex`) gets the programs: the latest release.
# PRESTISSIMO_RELEASE_BASE points it elsewhere (a test server, a fork).
$script:PrestissimoReleaseBase = if ($env:PRESTISSIMO_RELEASE_BASE) { $env:PRESTISSIMO_RELEASE_BASE } else { 'https://github.com/latticelabs-au/prestissimo/releases/latest/download' }
$script:PrestissimoPackage = 'prestissimo-windows-x64.zip'
# Set when run as `irm ... | iex`: the install then also serves the window it runs in.
$script:PrestissimoSameWindow = $false
$script:PrestissimoPrograms = @('prestissimo.exe', 'prestissimo-engine.exe', 'prestissimo-mcp.exe', 'prestissimo-start.exe')
# Programs an older release installed that this one no longer has: the claude.ai relay runs inside
# the player now. An install removes them from the install folder (stopped first), and so does an
# uninstall.
$script:PrestissimoRetiredPrograms = @('prestissimo-relay.exe')
# The claude.ai relay Worker's folder in the install folder (`prestissimo connect claude-web` deploys it).
$script:PrestissimoRelayFolder = 'relay'
# The HKCU Run value `prestissimo connect claude-web` adds so the player starts at sign-in (through
# prestissimo-start.exe, which has no window), and the one an older release added for
# prestissimo-relay.exe, which an install replaces with it.
$script:PrestissimoRunKey = 'Software\Microsoft\Windows\CurrentVersion\Run'
$script:PrestissimoRunValue = 'prestissimo'
$script:PrestissimoOldRunValue = 'prestissimo-relay'

function Get-PrestissimoDefaultInstallDir {
    return (Join-Path $env:LOCALAPPDATA 'Programs\prestissimo')
}

# One PATH entry in the form entries are compared in: no quotes or surrounding blanks, no
# trailing backslash, lower case (Windows paths ignore case).
function ConvertTo-PrestissimoPathKey {
    param([string]$Entry)
    if ($null -eq $Entry) { return '' }
    $e = $Entry.Trim().Trim('"').Trim()
    if ($e.Length -gt 3) { $e = $e.TrimEnd('\') }
    return $e.ToLowerInvariant()
}

# Whether a PATH value (entries separated by ;) holds the folder.
function Test-PrestissimoPathEntry {
    param([string]$PathValue, [string]$Entry)
    $key = ConvertTo-PrestissimoPathKey $Entry
    if ($key -eq '' -or [string]::IsNullOrEmpty($PathValue)) { return $false }
    foreach ($part in $PathValue.Split(';')) {
        if ((ConvertTo-PrestissimoPathKey $part) -eq $key) { return $true }
    }
    return $false
}

# The PATH value with the folder added at the end; unchanged when it is there already.
function Get-PrestissimoPathWithEntry {
    param([string]$PathValue, [string]$Entry)
    if (Test-PrestissimoPathEntry $PathValue $Entry) { return $PathValue }
    if ([string]::IsNullOrEmpty($PathValue)) { return $Entry }
    if ($PathValue.EndsWith(';')) { return $PathValue + $Entry }
    return $PathValue + ';' + $Entry
}

# The PATH value without the folder (every copy of it); everything else stays as it was.
function Get-PrestissimoPathWithoutEntry {
    param([string]$PathValue, [string]$Entry)
    if ([string]::IsNullOrEmpty($PathValue)) { return '' }
    $key = ConvertTo-PrestissimoPathKey $Entry
    $kept = New-Object System.Collections.Generic.List[string]
    foreach ($part in $PathValue.Split(';')) {
        if ($key -ne '' -and (ConvertTo-PrestissimoPathKey $part) -eq $key) { continue }
        $kept.Add($part)
    }
    return [string]::Join(';', $kept.ToArray())
}

# The user PATH exactly as stored, %VARIABLES% unexpanded, with its registry type.
function Get-PrestissimoUserPath {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $false)
    $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
    if ($null -eq $key) { return @{ Value = ''; Kind = $kind } }
    try {
        if ($key.GetValueNames() -notcontains 'Path') { return @{ Value = ''; Kind = $kind } }
        $value = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $stored = $key.GetValueKind('Path')
        if ($stored -eq [Microsoft.Win32.RegistryValueKind]::String) { $kind = $stored }
        return @{ Value = $value; Kind = $kind }
    }
    finally {
        $key.Close()
    }
}

# Writes the user PATH (same registry type as before) and tells Windows it changed, so new
# terminals see it. An empty value removes it.
function Set-PrestissimoUserPath {
    param([string]$Value, [Microsoft.Win32.RegistryValueKind]$Kind)
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
    try {
        if ([string]::IsNullOrEmpty($Value)) {
            if ($key.GetValueNames() -contains 'Path') { $key.DeleteValue('Path') }
        }
        else {
            $key.SetValue('Path', $Value, $Kind)
        }
    }
    finally {
        $key.Close()
    }
    Send-PrestissimoEnvironmentChange
}

# Broadcasts WM_SETTINGCHANGE "Environment" (what the System settings dialog does).
function Send-PrestissimoEnvironmentChange {
    try {
        if (-not ('PrestissimoInstall.Native' -as [type])) {
            Add-Type -Namespace PrestissimoInstall -Name Native -MemberDefinition @'
[DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
'@
        }
        $result = [UIntPtr]::Zero
        # HWND_BROADCAST, WM_SETTINGCHANGE, SMTO_ABORTIFHUNG, 5 s.
        [void][PrestissimoInstall.Native]::SendMessageTimeout([IntPtr]0xffff, 0x1A, [UIntPtr]::Zero, 'Environment', 2, 5000, [ref]$result)
    }
    catch {
        # Not fatal: terminals opened after the next sign-in see the new PATH anyway.
    }
}

# The folder holding the built programs: target\release in a source checkout, else the folder
# this script is in (a release download).
# How this install gets its programs: 'source' (a checkout: build them), 'folder' (they sit next to
# this script), or 'web' (run as `irm .../install.ps1 | iex`, or none here: download the release).
function Get-PrestissimoInstallMode {
    param([string]$Root)
    if ([string]::IsNullOrEmpty($Root)) { return 'web' }
    if (Test-PrestissimoSourceCheckout $Root) { return 'source' }
    $missing = @($script:PrestissimoPrograms | Where-Object { -not (Test-Path -LiteralPath (Join-Path $Root $_) -PathType Leaf) })
    if ($missing.Count -eq 0) { return 'folder' }
    return 'web'
}

# The SHA-256 in a .sha256 file (`<hash>  <name>`, or the hash alone), upper case; '' if none.
function Get-PrestissimoExpectedHash {
    param([string]$Text)
    if ([string]::IsNullOrWhiteSpace($Text)) { return '' }
    $first = ($Text.Trim().TrimStart([char]0xFEFF) -split '\s+')[0]
    if ($first -match '^[0-9a-fA-F]{64}$') { return $first.ToUpperInvariant() }
    return ''
}

# Downloads the release package and its checksum, checks it, unpacks it into a fresh temporary
# folder and returns that folder (the programs, the relay folder and the notices).
function Get-PrestissimoRelease {
    param([string]$Base = $script:PrestissimoReleaseBase)
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $dir = Join-Path ([IO.Path]::GetTempPath()) ('prestissimo-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $zip = Join-Path $dir $script:PrestissimoPackage
    $oldProgress = $ProgressPreference
    $ProgressPreference = 'SilentlyContinue'   # Windows PowerShell's progress bar makes downloads crawl
    try {
        Write-Host 'Downloading Prestissimo...'
        Invoke-WebRequest -UseBasicParsing -Uri "$Base/$($script:PrestissimoPackage)" -OutFile $zip
        $sum = Invoke-WebRequest -UseBasicParsing -Uri "$Base/$($script:PrestissimoPackage).sha256"
        $text = if ($sum.Content -is [byte[]]) { [Text.Encoding]::ASCII.GetString($sum.Content) } else { [string]$sum.Content }
    }
    finally { $ProgressPreference = $oldProgress }
    $expected = Get-PrestissimoExpectedHash $text
    $actual = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash
    if ($expected -eq '' -or $expected -ne $actual) {
        throw 'The download does not match its published checksum; nothing was installed. Try again in a minute.'
    }
    $out = Join-Path $dir 'files'
    Expand-Archive -LiteralPath $zip -DestinationPath $out -Force
    return $out
}

# In a checkout: target\release (a build on this PC) or target\x86_64-pc-windows-msvc\release (a
# remote build, see build.ps1), whichever holds all the programs and was built last: the one with
# the newest program of the four (cargo relinks only the programs a change reaches).
function Get-PrestissimoSourceDir {
    param([string]$Root)
    if (-not (Test-PrestissimoSourceCheckout $Root)) { return $Root }
    $best = Join-Path $Root 'target\release'
    $bestTime = [datetime]::MinValue
    foreach ($candidate in @((Join-Path $Root 'target\release'), (Join-Path $Root 'target\x86_64-pc-windows-msvc\release'))) {
        $files = @($script:PrestissimoPrograms | ForEach-Object { Join-Path $candidate $_ })
        if (@($files | Where-Object { -not (Test-Path -LiteralPath $_ -PathType Leaf) }).Count -gt 0) { continue }
        $time = [datetime]::MinValue
        foreach ($f in $files) {
            $t = (Get-Item -LiteralPath $f).LastWriteTimeUtc
            if ($t -gt $time) { $time = $t }
        }
        if ($time -gt $bestTime) { $best = $candidate; $bestTime = $time }
    }
    return $best
}

function Test-PrestissimoSourceCheckout {
    param([string]$Root)
    return ((Test-Path -LiteralPath (Join-Path $Root 'Cargo.toml') -PathType Leaf) -and
        (Test-Path -LiteralPath (Join-Path $Root 'build.ps1') -PathType Leaf))
}

# Throws unless all four programs (prestissimo, prestissimo-engine, prestissimo-mcp, prestissimo-start) are in the folder.
function Assert-PrestissimoProgramsPresent {
    param([string]$SourceDir)
    foreach ($name in $script:PrestissimoPrograms) {
        if (-not (Test-Path -LiteralPath (Join-Path $SourceDir $name) -PathType Leaf)) {
            throw "$name is missing in $SourceDir. Build prestissimo first: .\build.ps1 build --release"
        }
    }
}

# Copies the four programs (prestissimo, prestissimo-engine, prestissimo-mcp, prestissimo-start) into the install folder. A program
# that is running cannot be replaced, but it can be renamed out of the way; such leftovers
# (*.old-*) are deleted by the next install. A program an older release installed and this one
# does not have (prestissimo-relay.exe) is removed the same way.
function Install-PrestissimoFiles {
    param([string]$SourceDir, [string]$TargetDir)
    Assert-PrestissimoProgramsPresent -SourceDir $SourceDir
    New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
    foreach ($old in @(Get-ChildItem -LiteralPath $TargetDir -File -ErrorAction SilentlyContinue)) {
        if ($old.Name -like '*.old-*') { Remove-Item -LiteralPath $old.FullName -Force -ErrorAction SilentlyContinue }
    }
    foreach ($name in $script:PrestissimoPrograms) {
        $target = Join-Path $TargetDir $name
        if (Test-Path -LiteralPath $target) {
            try {
                Remove-Item -LiteralPath $target -Force -ErrorAction Stop
            }
            catch {
                $stamp = (Get-Date).ToString('yyyyMMddHHmmssfff')
                Move-Item -LiteralPath $target -Destination "$target.old-$stamp" -Force -ErrorAction Stop
            }
        }
        Copy-Item -LiteralPath (Join-Path $SourceDir $name) -Destination $target -Force -ErrorAction Stop
    }
    Remove-PrestissimoRetiredPrograms -TargetDir $TargetDir
    Install-PrestissimoShortName -TargetDir $TargetDir
}

# Removes from the install folder the programs an older release installed that this one no longer
# has, renaming one that still runs out of the way (the next install deletes it).
function Remove-PrestissimoRetiredPrograms {
    param([string]$TargetDir)
    foreach ($name in $script:PrestissimoRetiredPrograms) {
        $target = Join-Path $TargetDir $name
        if (-not (Test-Path -LiteralPath $target)) { continue }
        try {
            Remove-Item -LiteralPath $target -Force -ErrorAction Stop
        }
        catch {
            $stamp = (Get-Date).ToString('yyyyMMddHHmmssfff')
            Move-Item -LiteralPath $target -Destination "$target.old-$stamp" -Force -ErrorAction Stop
        }
    }
}

# `prs`, the short name: a hard link to prestissimo.exe (the same file under a second name, so it
# takes no space and is always the same version), or a copy where a hard link cannot be made.
# Not a .cmd wrapper: Ctrl+C in a full-screen app would then ask "Terminate batch job?".
function Install-PrestissimoShortName {
    param([string]$TargetDir)
    $full = Join-Path $TargetDir 'prestissimo.exe'
    $short = Join-Path $TargetDir 'prs.exe'
    if (Test-Path -LiteralPath $short) {
        try { Remove-Item -LiteralPath $short -Force -ErrorAction Stop }
        catch {
            $stamp = (Get-Date).ToString('yyyyMMddHHmmssfff')
            Move-Item -LiteralPath $short -Destination "$short.old-$stamp" -Force -ErrorAction Stop
        }
    }
    try { New-Item -ItemType HardLink -Path $short -Target $full -ErrorAction Stop | Out-Null }
    catch { Copy-Item -LiteralPath $full -Destination $short -Force -ErrorAction Stop }
}

# Whether a name in the relay source is never installed: its installed packages, Wrangler's local
# state, build output, and local secrets files (.dev.vars, .env and their variants; the
# .example templates hold no values and are kept). The same list as relay\.gitignore.
function Test-PrestissimoRelaySkipped {
    param([string]$Name)
    if (@('node_modules', '.wrangler', 'dist') -contains $Name) { return $true }
    if ($Name -like '*.example') { return $false }
    return (($Name -eq '.dev.vars') -or ($Name -like '.dev.vars.*') -or ($Name -eq '.env') -or ($Name -like '.env.*'))
}

# The relay Worker's source next to this script (a source checkout or a release download), or
# $null when there is none.
function Get-PrestissimoRelaySource {
    param([string]$Root)
    $dir = Join-Path $Root $script:PrestissimoRelayFolder
    if (Test-Path -LiteralPath (Join-Path $dir 'package.json') -PathType Leaf) { return $dir }
    return $null
}

# Copies a folder tree, leaving out what Test-PrestissimoRelaySkipped names (at any depth) and links
# (a junction could point anywhere). File times are kept, so `prestissimo connect claude-web` can tell
# whether the packages it installed are older than the lock file.
function Copy-PrestissimoRelayTree {
    param([string]$From, [string]$To)
    New-Item -ItemType Directory -Force -Path $To | Out-Null
    foreach ($item in @(Get-ChildItem -LiteralPath $From -Force)) {
        if (Test-PrestissimoRelaySkipped $item.Name) { continue }
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
        $dest = Join-Path $To $item.Name
        if ($item.PSIsContainer) { Copy-PrestissimoRelayTree -From $item.FullName -To $dest }
        else { Copy-Item -LiteralPath $item.FullName -Destination $dest -Force -ErrorAction Stop }
    }
}

# Installs the relay Worker's source as <install folder>\relay. What an earlier install put there
# is replaced, except the packages `prestissimo connect claude-web` installed (node_modules), which it
# reinstalls by itself when the lock file changed.
function Install-PrestissimoRelay {
    param([string]$SourceDir, [string]$TargetDir)
    $target = Join-Path $TargetDir $script:PrestissimoRelayFolder
    if (Test-Path -LiteralPath $target -PathType Container) {
        foreach ($old in @(Get-ChildItem -LiteralPath $target -Force)) {
            if ($old.Name -eq 'node_modules') { continue }
            Remove-Item -LiteralPath $old.FullName -Recurse -Force -ErrorAction Stop
        }
    }
    Copy-PrestissimoRelayTree -From $SourceDir -To $target
}

# Whether a Run value starts the program $FileName (prestissimo-start.exe, or an older release's
# prestissimo-relay.exe) from the install folder, so it is ours to replace or remove.
function Test-PrestissimoRunValueOurs {
    param([string]$Value, [string]$TargetDir, [string]$FileName = 'prestissimo-start.exe')
    if ([string]::IsNullOrEmpty($Value) -or [string]::IsNullOrEmpty($TargetDir)) { return $false }
    $v = $Value.Trim()
    if ($v.StartsWith('"')) {
        $end = $v.IndexOf('"', 1)
        if ($end -lt 0) { return $false }
        $program = $v.Substring(1, $end - 1)
    }
    else {
        $program = ($v -split '\s+')[0]
    }
    $expected = Join-Path $TargetDir $FileName
    return ((ConvertTo-PrestissimoPathKey $program) -eq (ConvertTo-PrestissimoPathKey $expected))
}

# The Run value $Name, or $null.
function Get-PrestissimoRunValue {
    param([string]$Name)
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($script:PrestissimoRunKey, $false)
    if ($null -eq $key) { return $null }
    try { return $key.GetValue($Name, $null) }
    finally { $key.Close() }
}

function Set-PrestissimoRunValue {
    param([string]$Name, [string]$Value)
    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($script:PrestissimoRunKey)
    try { $key.SetValue($Name, $Value, [Microsoft.Win32.RegistryValueKind]::String) }
    finally { $key.Close() }
}

function Remove-PrestissimoRunValue {
    param([string]$Name)
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($script:PrestissimoRunKey, $true)
    if ($null -eq $key) { return }
    try { $key.DeleteValue($Name, $false) }
    finally { $key.Close() }
}

# The Run value that starts the player at sign-in through this install's prestissimo-start.exe.
function Get-PrestissimoRunCommand {
    param([string]$TargetDir)
    return ('"' + (Join-Path $TargetDir 'prestissimo-start.exe') + '"')
}

# Replaces the Run value an older release of this install left for its prestissimo-relay.exe
# (claude.ai was connected) with the one that starts the player at sign-in, which runs the relay
# now. A value that starts another folder's program is left alone. Returns $true when it replaced one.
function Update-PrestissimoRunValue {
    param([string]$TargetDir)
    $old = Get-PrestissimoRunValue -Name $script:PrestissimoOldRunValue
    if (-not (Test-PrestissimoRunValueOurs $old $TargetDir 'prestissimo-relay.exe')) { return $false }
    Set-PrestissimoRunValue -Name $script:PrestissimoRunValue -Value (Get-PrestissimoRunCommand -TargetDir $TargetDir)
    Remove-PrestissimoRunValue -Name $script:PrestissimoOldRunValue
    return $true
}

# Stops the prestissimo-relay an older release runs from the install folder (the relay runs inside
# the player now, so an install removes it, as does an uninstall). Returns $true when one was running.
function Stop-PrestissimoRelay {
    param([string]$TargetDir)
    $expected = ConvertTo-PrestissimoPathKey (Join-Path $TargetDir 'prestissimo-relay.exe')
    $stopped = $false
    foreach ($p in @(Get-Process -Name 'prestissimo-relay' -ErrorAction SilentlyContinue)) {
        $path = $null
        try { $path = $p.Path } catch { }
        if ($path -and ((ConvertTo-PrestissimoPathKey $path) -eq $expected)) {
            Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
            $p.WaitForExit(5000) | Out-Null
            $stopped = $true
        }
    }
    return $stopped
}

# This process's environment as the NAME=value strings Win32_ProcessStartup takes, sorted by name
# (case does not matter) as Windows asks of an environment block.
function Get-PrestissimoEnvironmentBlock {
    $sorted = New-Object 'System.Collections.Generic.SortedDictionary[string,string]' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($item in @(Get-ChildItem -Path env:)) { $sorted[[string]$item.Name] = [string]$item.Value }
    $block = @()
    foreach ($name in $sorted.Keys) { $block += ($name + '=' + $sorted[$name]) }
    return $block
}

# Starts a program with no window, apart from this installer: it holds none of the installer's
# handles and is not in the installer's job. A program that kept the installer's output pipe would
# hide the installer's end from whoever reads that pipe for as long as it ran, and one in the
# installer's job would stop when a session that kills its job (ssh, some CI hosts) ends. The MCP
# server's spawn_detached avoids both with CreateProcess flags that Start-Process in 5.1 cannot set,
# so here WMI's Win32_Process Create method starts the program: WMI's provider host creates it, not
# this installer. Two things follow, and the call sets both as spawn_detached does:
# - A process made that way is held to the limits of the WMI provider host's job unless it asks to
#   break away from it (CREATE_BREAKAWAY_FROM_JOB, 16777216), and spawn_detached also starts a new
#   process group (512). A job that forbids breaking away refuses with access denied (code 2): the
#   program is started again without the flag then, as spawn_detached does.
# - A process made that way gets the provider host's environment unless the call carries one. The
#   program reads its pipe name from USERNAME and its token and data from APPDATA and LOCALAPPDATA,
#   so it gets this installer's own environment, as Unicode (1024), the way Start-Process and
#   spawn_detached pass it on.
function Start-PrestissimoDetached {
    param([string]$FilePath, [string]$Arguments, [string]$WorkingDirectory)
    $commandLine = '"' + $FilePath + '"'
    if (-not [string]::IsNullOrEmpty($Arguments)) { $commandLine += ' ' + $Arguments }
    $environment = @(Get-PrestissimoEnvironmentBlock)
    $newProcessGroup = 512
    $unicodeEnvironment = 1024
    $breakaway = 16777216
    $accessDenied = 2
    $result = $null
    foreach ($flags in @(($breakaway -bor $newProcessGroup -bor $unicodeEnvironment), ($newProcessGroup -bor $unicodeEnvironment))) {
        $startup = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly -Property @{
            ShowWindow = [uint16]0
            CreateFlags = [uint32]$flags
            EnvironmentVariables = [string[]]$environment
        }
        $result = Invoke-CimMethod -ClassName Win32_Process -MethodName Create -ErrorAction Stop -Arguments @{
            CommandLine = $commandLine
            CurrentDirectory = $WorkingDirectory
            ProcessStartupInformation = $startup
        }
        if ($result.ReturnValue -ne $accessDenied) { break }
    }
    if ($result.ReturnValue -ne 0) { throw "Windows did not start $FilePath (code $($result.ReturnValue))" }
}

# Starts an older release's prestissimo-relay again (it has no window) after an update that
# stopped it failed before the new programs were all in place: claude.ai stays linked until the
# install is run again.
function Start-PrestissimoRelay {
    param([string]$TargetDir)
    Start-PrestissimoDetached -FilePath (Join-Path $TargetDir 'prestissimo-relay.exe') -WorkingDirectory $TargetDir
}

# Starts the player for claude.ai as Windows does at sign-in: prestissimo-start.exe (it has no
# window) starts it quietly, and the player starts the relay. After an install that stopped an
# older release's prestissimo-relay with no player running, so claude.ai stays linked.
function Start-PrestissimoStarter {
    param([string]$TargetDir)
    Start-PrestissimoDetached -FilePath (Join-Path $TargetDir 'prestissimo-start.exe') -WorkingDirectory $TargetDir
}

# Which of these process records (Name, ExecutablePath, CommandLine) are players of this install: the
# program in the install folder, as prestissimo.exe or as prs.exe (the same file under a second name,
# and the one a window started with `prs` starts the player as), with --headless as a word of its
# command line. A window, or a player from another folder, is not one.
function Select-PrestissimoPlayerProcess {
    param([string]$TargetDir, [object[]]$Processes)
    $expected = @(
        (ConvertTo-PrestissimoPathKey (Join-Path $TargetDir 'prestissimo.exe')),
        (ConvertTo-PrestissimoPathKey (Join-Path $TargetDir 'prs.exe'))
    )
    $found = @()
    foreach ($p in $Processes) {
        if ($null -eq $p) { continue }
        if ($p.ExecutablePath -and $p.CommandLine -and
            ($expected -contains (ConvertTo-PrestissimoPathKey $p.ExecutablePath)) -and
            ($p.CommandLine -match '(^|\s)--headless(\s|$)')) {
            $found += $p
        }
    }
    return $found
}

# The prestissimo players that run from the install folder with no window (--headless). A reinstall
# replaces their program, so the new player is started after and takes over from them.
function Get-PrestissimoRunningPlayer {
    param([string]$TargetDir)
    try {
        $all = @(Get-CimInstance -ClassName Win32_Process -Filter "Name = 'prestissimo.exe' OR Name = 'prs.exe'" -ErrorAction Stop)
    }
    catch { return @() }
    return @(Select-PrestissimoPlayerProcess -TargetDir $TargetDir -Processes $all)
}

# Starts the new headless player, hidden and apart from this installer. It asks the running one to
# hand over, so playback goes on.
function Start-PrestissimoPlayer {
    param([string]$TargetDir)
    Start-PrestissimoDetached -FilePath (Join-Path $TargetDir 'prestissimo.exe') -Arguments '--headless' -WorkingDirectory $TargetDir
}

# Whether this PowerShell runs as an administrator. A program it started would run as one too.
function Test-PrestissimoElevated {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# Puts the programs and the relay Worker's source ($RelaySource, or none) in the install folder.
# The source is checked before anything is stopped. The prestissimo-relay an older release runs
# from the install folder is stopped and its program removed: the claude.ai relay runs inside the
# player now, and its sign-in entry is replaced by the player's. A running headless player is noted
# first, and the new one is started after the programs are replaced; it takes over from the old one
# and starts its relay. With no player running but an older prestissimo-relay that was, the new
# player is started quietly for claude.ai, as at sign-in, so claude.ai stays linked. A copy that
# failed before the programs were all in place starts the older prestissimo-relay again, as it
# was, and no player; an installer that runs as an administrator starts no player (it would run as
# one too).
function Update-PrestissimoInstallFolder {
    param([string]$SourceDir, [string]$TargetDir, [string]$RelaySource)
    Assert-PrestissimoProgramsPresent -SourceDir $SourceDir
    $relayWasRunning = Stop-PrestissimoRelay -TargetDir $TargetDir
    $playerWasRunning = @(Get-PrestissimoRunningPlayer -TargetDir $TargetDir).Count -gt 0
    $programsReplaced = $false
    try {
        Install-PrestissimoFiles -SourceDir $SourceDir -TargetDir $TargetDir
        $programsReplaced = $true
        Write-Host "Copied $($script:PrestissimoPrograms -join ', ') to $TargetDir"
        if ($relayWasRunning) {
            Write-Host 'Stopped prestissimo-relay from an older release: the claude.ai relay runs inside the player now.'
        }
        try {
            if (Update-PrestissimoRunValue -TargetDir $TargetDir) {
                Write-Host 'For claude.ai, Windows now starts the player when you sign in (it runs the relay), instead of prestissimo-relay.'
            }
        }
        catch { Write-Host ('The sign-in entry for claude.ai could not be updated (' + $_.Exception.Message + '); run `prestissimo connect claude-web` to set it.') }
        if (-not [string]::IsNullOrEmpty($RelaySource)) {
            Install-PrestissimoRelay -SourceDir $RelaySource -TargetDir $TargetDir
            Write-Host "Copied the claude.ai relay Worker to $(Join-Path $TargetDir $script:PrestissimoRelayFolder)"
        }
        else {
            Write-Host 'The claude.ai relay Worker (a relay folder) is not here, so `prestissimo connect claude-web` will not work.'
        }
    }
    finally {
        if ($relayWasRunning -and -not $programsReplaced -and (Test-Path -LiteralPath (Join-Path $TargetDir 'prestissimo-relay.exe') -PathType Leaf)) {
            try { Start-PrestissimoRelay -TargetDir $TargetDir }
            catch { Write-Host "prestissimo-relay could not be started again ($($_.Exception.Message)); it starts when you next sign in." }
        }
        if (($playerWasRunning -or $relayWasRunning) -and $programsReplaced) {
            if (Test-PrestissimoElevated) {
                Write-Host 'This window runs as an administrator, so it does not start the player (it would run as one too); open Prestissimo to start it.'
            }
            elseif ($playerWasRunning) {
                try { Start-PrestissimoPlayer -TargetDir $TargetDir }
                catch { Write-Host "The new player could not be started ($($_.Exception.Message)); open Prestissimo to start it." }
            }
            else {
                try { Start-PrestissimoStarter -TargetDir $TargetDir }
                catch { Write-Host "The player could not be started for claude.ai ($($_.Exception.Message)); it starts when you open Prestissimo or sign in." }
            }
        }
    }
}

# Removes the programs (and leftovers) and the relay folder from the install folder, then the
# folder if nothing else is in it. Files prestissimo did not put there are never deleted. Returns $true
# when the folder is gone.
function Uninstall-PrestissimoFiles {
    param([string]$TargetDir)
    if (-not (Test-Path -LiteralPath $TargetDir -PathType Container)) { return $true }
    foreach ($file in @(Get-ChildItem -LiteralPath $TargetDir -File -Force)) {
        $ours = ($script:PrestissimoPrograms -contains $file.Name) -or ($script:PrestissimoRetiredPrograms -contains $file.Name) -or ($file.Name -eq 'prs.exe') -or ($file.Name -like '*.old-*')
        if ($ours) { Remove-Item -LiteralPath $file.FullName -Force -ErrorAction Stop }
    }
    $relay = Join-Path $TargetDir $script:PrestissimoRelayFolder
    if (Test-Path -LiteralPath $relay -PathType Container) {
        Remove-Item -LiteralPath $relay -Recurse -Force -ErrorAction Stop
    }
    if (@(Get-ChildItem -LiteralPath $TargetDir -Force).Count -eq 0) {
        Remove-Item -LiteralPath $TargetDir -Force -ErrorAction Stop
        return $true
    }
    return $false
}

# Deletes prestissimo's data folders (token, settings, library, logs). Only folders named prestissimo.
function Remove-PrestissimoData {
    param([string[]]$Folders)
    foreach ($folder in $Folders) {
        if ([string]::IsNullOrEmpty($folder)) { continue }
        if ((Split-Path -Leaf $folder) -ne 'prestissimo') { throw "Refusing to delete $folder (not a prestissimo folder)." }
        if (Test-Path -LiteralPath $folder) {
            Remove-Item -LiteralPath $folder -Recurse -Force -ErrorAction Stop
            Write-Host "Deleted $folder"
        }
    }
}

# The lines printed at the end of an install. Only terminals opened from now on surely see the
# new PATH: the documented `powershell -File .\install.ps1` runs in a child process, so the
# window it was typed in keeps its old PATH. The steps therefore start in a new terminal, and the
# full path of prestissimo.exe is given for use right here.
function Get-PrestissimoNextSteps {
    param([bool]$TokenOk, [string]$TargetDir)
    $am = Join-Path $TargetDir 'prestissimo.exe'
    $lines = New-Object System.Collections.Generic.List[string]
    $lines.Add('')
    $lines.Add("prestissimo is installed in $TargetDir.")
    if ($script:PrestissimoSameWindow) {
        $lines.Add('`prs` works in this window now, and in every new one.')
    }
    else {
        $lines.Add('Open a new terminal window first: windows opened before the install, this one too, may not find `prestissimo` yet.')
    }
    $lines.Add('Then:')
    if (-not $TokenOk) {
        $lines.Add(('  {0,-35}{1}' -f 'prestissimo setup', 'sign in to Apple Music'))
    }
    $lines.Add(('  {0,-35}{1}' -f 'prestissimo  (or prs)', 'start the player (its first start syncs your library)'))
    $lines.Add(('  {0,-35}{1}' -f 'prestissimo connect claude-code', 'let Claude Code control it (also: codex, claude-desktop)'))
    $lines.Add(('  {0,-35}{1}' -f 'prestissimo connect claude-web', 'use it from claude.ai, web and mobile (experimental)'))
    $lines.Add(('  {0,-35}{1}' -f 'prestissimo connect --list', 'see which AI clients are connected'))
    if (-not $script:PrestissimoSameWindow) {
        $lines.Add('')
        $lines.Add('Or, in this window, use the full path:')
        if ($TokenOk) { $lines.Add("  & `"$am`"") }
        else { $lines.Add("  & `"$am`" setup") }
    }
    return $lines.ToArray()
}

function Write-PrestissimoNextSteps {
    param([bool]$TokenOk, [string]$TargetDir)
    foreach ($line in (Get-PrestissimoNextSteps -TokenOk $TokenOk -TargetDir $TargetDir)) { Write-Host $line }
}

# The words for a program that ended with an exit code, the same as crates/protocol/src/failure.rs
# (PowerShell cannot read that crate): a program that cannot load (a DLL it needs is missing, a
# file is damaged) fails before any of its own code runs, so what started it says why. The key is
# the code in hex, as Windows gives it. A test in that crate reads this file and
# tests/install.tests.ps1 reads that one, and each fails if a sentence or a code differs.
$script:PrestissimoCrashed = 'Prestissimo crashed. Open it again. If it keeps happening, report it at github.com/latticelabs-au/prestissimo/issues.'
$script:PrestissimoDamagedFile = 'A Prestissimo program file is damaged, or is for another kind of PC. Reinstall Prestissimo from the 64-bit Windows download.'
$script:PrestissimoAccessDenied = 'Windows did not let Prestissimo run. A security program likely blocked it. Allow Prestissimo in Windows Security (Protection history) or in your security program, reinstall it if it was removed, then open it again.'
$script:PrestissimoPolicyBlocked = 'Windows did not let Prestissimo run. Smart App Control or a policy on this PC blocks it. Smart App Control cannot allow one app: turn it off in Windows Security (App & browser control), or ask whoever manages this PC.'
$script:PrestissimoExitSentences = @{
    '0xC0000135' = 'A DLL that Prestissimo needs is missing. Reinstall Prestissimo. If it still will not start on a Windows N edition, install Microsoft''s Media Feature Pack.'
    '0xC0000139' = 'A DLL that Prestissimo needs is the wrong version. Reinstall Prestissimo. If it still will not start, update Windows.'
    '0xC000007B' = $script:PrestissimoDamagedFile
    '0xC0000005' = $script:PrestissimoCrashed
    '0xC00000FD' = $script:PrestissimoCrashed
    '0xC0000409' = $script:PrestissimoCrashed
    '0xC0000374' = $script:PrestissimoCrashed
    '0xC0000142' = 'Windows could not start Prestissimo. Restart your PC and try again. If it keeps happening, reinstall Prestissimo.'
    '0xC0000022' = $script:PrestissimoAccessDenied
}
$script:PrestissimoOtherExit = 'Prestissimo stopped with code {code}. Open it again. If it keeps happening, report it at github.com/latticelabs-au/prestissimo/issues.'

# The words for a program that Windows would not start at all: the call that starts it fails, so
# there is no exit code (a damaged file, a file for another kind of PC, a security program or a
# policy refusing it). 5, 225 and 226 are a security program, which Windows Security can allow;
# 577 (a signature or hash that does not check), 1260 (group policy or AppLocker) and 4551, 4556
# to 4559 and 4580 to 4582 (Smart App Control or App Control) are a policy, which it cannot: Smart
# App Control allows no one app, so the way round it is to turn it off, and a policy is its
# administrator's. The key is the error's number, as Windows gives it (the same list as
# NAMED_SPAWN_ERRORS in failure.rs, checked the same way).
$script:PrestissimoSpawnSentences = @{
    '193' = $script:PrestissimoDamagedFile
    '216' = $script:PrestissimoDamagedFile
    '5' = $script:PrestissimoAccessDenied
    '225' = $script:PrestissimoAccessDenied
    '226' = $script:PrestissimoAccessDenied
    '577' = $script:PrestissimoPolicyBlocked
    '1260' = $script:PrestissimoPolicyBlocked
    '4551' = $script:PrestissimoPolicyBlocked
    '4556' = $script:PrestissimoPolicyBlocked
    '4557' = $script:PrestissimoPolicyBlocked
    '4558' = $script:PrestissimoPolicyBlocked
    '4559' = $script:PrestissimoPolicyBlocked
    '4580' = $script:PrestissimoPolicyBlocked
    '4581' = $script:PrestissimoPolicyBlocked
    '4582' = $script:PrestissimoPolicyBlocked
}
$script:PrestissimoSpawnRefused = 'Windows would not start Prestissimo (error {code}). Reinstall Prestissimo. If it still will not start, check that a security program has not blocked it.'

# An exit code as Windows gives it, in hex, eight digits: 0xC0000135. PowerShell holds a program's
# exit code as a signed number, so a failure code such as 0xC0000135 is negative.
function ConvertTo-PrestissimoExitHex {
    param([long]$Code)
    if ($Code -lt 0) { $Code = $Code + 4294967296 }
    return ('0x{0:X8}' -f $Code)
}

# What to tell someone about a program that ended with this exit code: what went wrong and what to
# do. A code with no sentence of its own is given in hex.
function Get-PrestissimoExitSentence {
    param([long]$Code)
    $hex = ConvertTo-PrestissimoExitHex $Code
    if ($script:PrestissimoExitSentences.ContainsKey($hex)) { return $script:PrestissimoExitSentences[$hex] }
    return $script:PrestissimoOtherExit.Replace('{code}', $hex)
}

# The Win32 error number inside an exception (starting a program that Windows refuses throws a
# Win32Exception, perhaps inside another exception), or $null when there is none.
function Get-PrestissimoNativeError {
    param($Exception)
    for ($inner = $Exception; $null -ne $inner; $inner = $inner.InnerException) {
        if ($inner -is [System.ComponentModel.Win32Exception]) { return $inner.NativeErrorCode }
    }
    return $null
}

# What to tell someone about a program that Windows would not start at all, from the Win32 error
# number of the failed start ($null when there is none): what went wrong and what to do. An error
# with no sentence of its own is given by its number.
function Get-PrestissimoSpawnSentence {
    param($Number)
    if ($null -ne $Number -and $script:PrestissimoSpawnSentences.ContainsKey([string]$Number)) { return $script:PrestissimoSpawnSentences[[string]$Number] }
    $shown = 'unknown'
    if ($null -ne $Number) { $shown = [string]$Number }
    return $script:PrestissimoSpawnRefused.Replace('{code}', $shown)
}

# How long a quick command may run before it counts as started: a program that still runs has
# loaded, which is all the check below asks.
$script:PrestissimoQuickCommandWaitMs = 10000

# Runs a program with arguments (plain words) and gives its exit code. Its standard input is closed
# at once, so a program that reads it (prestissimo-mcp) ends, and its output is read and dropped:
# the check below only asks whether it starts. A program that Windows will not start throws.
function Invoke-PrestissimoQuickCommand {
    param([string]$Program, [string[]]$Arguments)
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $Program
    $info.Arguments = $Arguments -join ' '
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [System.Diagnostics.Process]::Start($info)
    try {
        $null = $process.StandardOutput.ReadToEndAsync()
        $null = $process.StandardError.ReadToEndAsync()
        try { $process.StandardInput.Close() } catch { $null = $_ }
        if (-not $process.WaitForExit($script:PrestissimoQuickCommandWaitMs)) {
            try { $process.Kill() } catch { $null = $_ }
            return 0
        }
        return $process.ExitCode
    }
    finally { $process.Dispose() }
}

# Starts one installed program with a quick command and says why it would not start: '' when it
# ran, else the sentence for the error or the exit code. A program that cannot load fails before
# any of its own code runs, so it cannot say why; this does. With AnyExit, any exit code but 0 is
# a failure (a command that ends with 0 when all is well); without it, only a code that has a
# sentence of its own is (a program whose ordinary end here is not 0, such as prestissimo-mcp,
# which finds no client on its input).
function Get-PrestissimoProgramProblem {
    param([string]$Program, [string[]]$Arguments, [bool]$AnyExit)
    try {
        $code = Invoke-PrestissimoQuickCommand -Program $Program -Arguments $Arguments
    }
    catch {
        return (Get-PrestissimoSpawnSentence (Get-PrestissimoNativeError $_.Exception))
    }
    if ($null -eq $code -or $code -eq 0) { return '' }
    if ($AnyExit -or $script:PrestissimoExitSentences.ContainsKey((ConvertTo-PrestissimoExitHex $code))) { return (Get-PrestissimoExitSentence $code) }
    return ''
}

# The installed programs, each started once with a command that runs no player and reaches no
# network: `prestissimo plugin list`, `prestissimo-engine` with no command (it says its usage), the
# MCP server with its input closed and `prestissimo-start --check` (it starts nothing and says 0).
# Every program loads its DLLs before it reads its command, so each of these tells whether the
# program can start.
$script:PrestissimoStartChecks = @(
    [pscustomobject]@{ Name = 'prestissimo.exe'; Arguments = @('plugin', 'list'); AnyExit = $true }
    [pscustomobject]@{ Name = 'prestissimo-engine.exe'; Arguments = @(); AnyExit = $false }
    [pscustomobject]@{ Name = 'prestissimo-mcp.exe'; Arguments = @(); AnyExit = $false }
    [pscustomobject]@{ Name = 'prestissimo-start.exe'; Arguments = @('--check'); AnyExit = $true }
)

# Starts the installed programs once each and says which would not start and why: '' when all ran,
# else the first one that did not, by name, with its sentence. This is before the install says it
# is installed.
function Get-PrestissimoStartProblem {
    param([string]$TargetDir)
    foreach ($check in $script:PrestissimoStartChecks) {
        $problem = Get-PrestissimoProgramProblem -Program (Join-Path $TargetDir $check.Name) -Arguments $check.Arguments -AnyExit $check.AnyExit
        if ($problem) { return "$($check.Name) would not start. $problem" }
    }
    return ''
}

function Invoke-PrestissimoInstall {
    param([string]$TargetDir, [switch]$SkipBuild)
    $ErrorActionPreference = 'Stop'
    $root = $script:PrestissimoRoot
    $mode = Get-PrestissimoInstallMode $root
    if ($mode -eq 'web') {
        $root = Get-PrestissimoRelease
    }
    if ($mode -eq 'source' -and -not $SkipBuild) {
        $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
        $cargo = Join-Path $cargoHome 'bin\cargo.exe'
        if (-not (Test-Path -LiteralPath $cargo) -and -not (Get-Command cargo -ErrorAction SilentlyContinue)) {
            throw 'Rust is not installed. Install it from https://rustup.rs (the default MSVC toolchain), then run this again.'
        }
        Write-Host 'Building prestissimo (release). The first build takes a few minutes...'
        & (Join-Path $root 'build.ps1') build --release
        if ($LASTEXITCODE -ne 0) { throw "The build failed (exit code $LASTEXITCODE)." }
    }
    $source = Get-PrestissimoSourceDir $root
    Update-PrestissimoInstallFolder -SourceDir $source -TargetDir $TargetDir -RelaySource (Get-PrestissimoRelaySource $root)
    $problem = Get-PrestissimoStartProblem -TargetDir $TargetDir
    if ($problem) {
        throw "The programs were copied to $TargetDir, but $problem"
    }
    try {
        Install-PrestissimoShortcut -TargetDir $TargetDir
        Write-Host 'Added Prestissimo to the Start menu.'
    }
    catch {
        Write-Host "Could not add a Start menu entry ($($_.Exception.Message)); prs and prestissimo still work."
    }

    $userPath = Get-PrestissimoUserPath
    $newPath = Get-PrestissimoPathWithEntry $userPath.Value $TargetDir
    if ($newPath -ne $userPath.Value) {
        Set-PrestissimoUserPath -Value $newPath -Kind $userPath.Kind
        Write-Host "Added $TargetDir to your user PATH."
    }
    # This process too. That reaches the user's window only when the script runs inside it
    # (`.\install.ps1` typed in PowerShell); `powershell -File .\install.ps1` runs a child
    # process whose PATH ends with it. Hence the next steps start with a new terminal.
    $env:Path = Get-PrestissimoPathWithEntry $env:Path $TargetDir

    Write-Host ''
    Write-Host 'Checking your Apple Music sign-in:'
    $tokenOk = $false
    try {
        & (Join-Path $TargetDir 'prestissimo.exe') setup --check
        $tokenOk = ($LASTEXITCODE -eq 0)
        if (-not $tokenOk) {
            # Not signed in yet (or Apple refused the saved sign-in): Apple's own sign-in window.
            & (Join-Path $TargetDir 'prestissimo.exe') setup
            $tokenOk = ($LASTEXITCODE -eq 0)
        }
    }
    catch {
        Write-Host $_.Exception.Message
    }
    Write-PrestissimoNextSteps -TokenOk $tokenOk -TargetDir $TargetDir
}

# The Start menu entry: Prestissimo in a new Windows Terminal window (no console window flashes
# first), or prestissimo.exe itself where Windows Terminal is not installed.
function Get-PrestissimoShortcutSpec {
    param([string]$TargetDir, [string]$WindowsTerminal)
    $exe = Join-Path $TargetDir 'prestissimo.exe'
    if ($WindowsTerminal) {
        return @{ Target = $WindowsTerminal; Arguments = "-w new --title Prestissimo `"$exe`""; Icon = $exe }
    }
    return @{ Target = $exe; Arguments = ''; Icon = $exe }
}

function Get-PrestissimoWindowsTerminal {
    $wt = Join-Path $env:LOCALAPPDATA 'Microsoft\WindowsApps\wt.exe'
    if (Test-Path -LiteralPath $wt) { return $wt }
    $cmd = Get-Command wt.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    return ''
}

function Get-PrestissimoShortcutPath {
    return (Join-Path ([Environment]::GetFolderPath('Programs')) 'Prestissimo.lnk')
}

function Install-PrestissimoShortcut {
    param([string]$TargetDir, [string]$ShortcutPath = (Get-PrestissimoShortcutPath), [string]$WindowsTerminal = (Get-PrestissimoWindowsTerminal))
    $spec = Get-PrestissimoShortcutSpec -TargetDir $TargetDir -WindowsTerminal $WindowsTerminal
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($ShortcutPath)
    $link.TargetPath = $spec.Target
    $link.Arguments = $spec.Arguments
    $link.WorkingDirectory = $env:USERPROFILE
    $link.IconLocation = "$($spec.Icon),0"
    $link.Description = 'Prestissimo: the fastest way to play Apple Music'
    $link.Save()
}

function Remove-PrestissimoShortcut {
    param([string]$ShortcutPath = (Get-PrestissimoShortcutPath))
    if (Test-Path -LiteralPath $ShortcutPath) { Remove-Item -LiteralPath $ShortcutPath -Force }
}

function Invoke-PrestissimoUninstall {
    param([string]$TargetDir, [switch]$WithData)
    $ErrorActionPreference = 'Stop'
    if (Stop-PrestissimoRelay -TargetDir $TargetDir) { Write-Host 'Stopped prestissimo-relay from an older release.' }
    if (Test-PrestissimoRunValueOurs (Get-PrestissimoRunValue -Name $script:PrestissimoRunValue) $TargetDir) {
        Remove-PrestissimoRunValue -Name $script:PrestissimoRunValue
        Write-Host 'Prestissimo no longer starts for claude.ai when you sign in.'
    }
    if (Test-PrestissimoRunValueOurs (Get-PrestissimoRunValue -Name $script:PrestissimoOldRunValue) $TargetDir 'prestissimo-relay.exe') {
        Remove-PrestissimoRunValue -Name $script:PrestissimoOldRunValue
        Write-Host 'prestissimo-relay no longer starts when you sign in.'
    }
    try {
        $gone = Uninstall-PrestissimoFiles -TargetDir $TargetDir
    }
    catch {
        throw "Could not remove prestissimo from $TargetDir ($($_.Exception.Message)). Quit prestissimo (q in its window, or Quit from its icon by the clock; closing the window leaves it running) and any AI client using it, then run this again."
    }
    Remove-PrestissimoShortcut
    if ($gone) { Write-Host "Removed $TargetDir" }
    else { Write-Host "Removed prestissimo's programs; $TargetDir holds other files, so it stays." }

    $userPath = Get-PrestissimoUserPath
    $newPath = Get-PrestissimoPathWithoutEntry $userPath.Value $TargetDir
    if ($newPath -ne $userPath.Value) {
        Set-PrestissimoUserPath -Value $newPath -Kind $userPath.Kind
        Write-Host "Removed $TargetDir from your user PATH."
    }
    $env:Path = Get-PrestissimoPathWithoutEntry $env:Path $TargetDir

    if ($WithData) {
        Remove-PrestissimoData -Folders @((Join-Path $env:APPDATA 'prestissimo'), (Join-Path $env:LOCALAPPDATA 'prestissimo'))
    }
    else {
        Write-Host "Your token, settings and library stay in $env:APPDATA\prestissimo and $env:LOCALAPPDATA\prestissimo (add -RemoveData to delete them)."
    }
    Write-Host 'If you connected AI clients, remove prestissimo there too: claude mcp remove prestissimo --scope user; the [mcp_servers.prestissimo] table in ~\.codex\config.toml; the "prestissimo" entry in Claude Desktop''s config.'
    Write-Host 'If you connected claude.ai: remove the prestissimo connector there. The relay Worker stays in your Cloudflare account until you delete it (Workers & Pages in the Cloudflare dashboard).'
}

# Run only when executed, not when dot-sourced (the tests dot-source this file).
if ($MyInvocation.InvocationName -ne '.') {
    $script:PrestissimoMainRan = $true
    # Run as `irm ... | iex` (no script file): this window's PATH is the user's own, so `prs`
    # works in it straight after the install.
    $script:PrestissimoSameWindow = -not $PSCommandPath
    if ([string]::IsNullOrEmpty($InstallDir)) { $InstallDir = Get-PrestissimoDefaultInstallDir }
    try {
        if ($Uninstall) { Invoke-PrestissimoUninstall -TargetDir $InstallDir -WithData:$RemoveData }
        else {
            if ($RemoveData) { throw '-RemoveData goes with -Uninstall.' }
            Invoke-PrestissimoInstall -TargetDir $InstallDir -SkipBuild:$NoBuild
        }
    }
    catch {
        Write-Host "prestissimo install: $($_.Exception.Message)" -ForegroundColor Red
        # Run as a file: a failing exit code. Run as `irm ... | iex`: exiting would close the
        # user's PowerShell window, so the error above is all.
        if ($PSCommandPath) { exit 1 }
    }
}
