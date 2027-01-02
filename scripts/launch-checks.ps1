# Xiaohu pre-flight checks for play-foxhound.ps1, launcher-gui.ps1, and PLAY_FRAMEGEN.cmd check (dot-sourced):
# one line for each thing that is wrong, nothing when all is well; they never stop the start. The readings are quick
# (the registry and .NET, no WMI query; the card's memory below asks WMI once for the cards present) and never
# throw: a reading that fails is 0 or empty, and its check is left out. ASCII only.

# Reads the repository root VERSION file (single source of truth, e.g. '3.1.1').
# Returns '' when VERSION is missing or empty.
function Get-XiaohuVersion([string]$Repo) {
    if (-not $Repo) { return '' }
    $vf = Join-Path $Repo 'VERSION'
    if (-not (Test-Path -LiteralPath $vf -PathType Leaf)) { return '' }
    try {
        foreach ($line in [IO.File]::ReadAllLines($vf)) {
            $t = "$line".Trim()
            if ($t) { return $t }
        }
    } catch { }
    return ''
}

# Returns 'Xiaohu v<VERSION>' when VERSION is present, else 'Xiaohu'.
function Get-XiaohuBrand([string]$Repo) {
    $v = Get-XiaohuVersion $Repo
    if ($v) { return "Xiaohu v$v" }
    return 'Xiaohu'
}

# Formats the launcher's top-bar version badge:
# - Inside a git checkout (.git present): "<brand> (<git describe>)" (or "<brand>" if describe equals v<ver>).
# - In a release folder (no .git, RELEASE\MANIFEST.txt present): "<brand> (<release date from manifest line 1>)".
# - Otherwise: "<brand>".
function Get-XiaohuBadgeText([string]$Repo, [string]$GitDescribeOverride = '') {
    $ver = Get-XiaohuVersion $Repo
    $brand = if ($ver) { "Xiaohu v$ver" } else { 'Xiaohu' }
    $hasGit = $Repo -and (Test-Path -LiteralPath (Join-Path $Repo '.git'))
    if ($hasGit -or $GitDescribeOverride) {
        $gitDesc = $GitDescribeOverride.Trim()
        if (-not $gitDesc -and $hasGit) {
            try {
                if (Get-Command git -ErrorAction SilentlyContinue) {
                    $v = & git -C $Repo describe --tags --always 2>$null
                    if ($LASTEXITCODE -eq 0 -and "$v".Trim()) { $gitDesc = "$v".Trim() }
                }
            } catch { }
        }
        if ($gitDesc) {
            if ($ver -and ($gitDesc -ieq "v$ver" -or $gitDesc -ieq $ver)) { return $brand }
            return "$brand ($gitDesc)"
        }
        return $brand
    }
    if ($Repo) {
        $manifest = Join-Path $Repo 'RELEASE\MANIFEST.txt'
        if (Test-Path -LiteralPath $manifest -PathType Leaf) {
            try {
                $first = [string](Get-Content -LiteralPath $manifest -TotalCount 1 -Encoding UTF8)
                if ($first -match '\(([^()]+)\)') {
                    $date = $Matches[1].Trim()
                    if ($date) { return "$brand ($date)" }
                }
            } catch { }
        }
    }
    return $brand
}

# Scans scripts\*.ps1 and root *.cmd for hard-coded v3.<digit> version strings in non-comment lines.
# Returns an array of "relative/path:line: text" hits (empty = clean).
# Allowed exceptions (listed explicitly by name):
#   - scripts\report.ps1 (inside Invoke-SelfTest): historical v3.0 log & manifest parser test fixtures.
function Find-HardcodedScriptVersions([string]$Repo) {
    $hits = New-Object System.Collections.Generic.List[string]
    if (-not $Repo -or -not (Test-Path -LiteralPath $Repo -PathType Container)) { return @() }
    $re = [regex]'(?i)\bv3\.\d'
    $files = New-Object System.Collections.Generic.List[IO.FileInfo]
    foreach ($f in @(Get-ChildItem -LiteralPath $Repo -Filter '*.cmd' -File -ErrorAction SilentlyContinue)) { $files.Add($f) }
    $scriptsDir = Join-Path $Repo 'scripts'
    if (Test-Path -LiteralPath $scriptsDir -PathType Container) {
        foreach ($f in @(Get-ChildItem -LiteralPath $scriptsDir -Filter '*.ps1' -File -ErrorAction SilentlyContinue)) { $files.Add($f) }
    }
    foreach ($f in ($files | Sort-Object FullName)) {
        $rel = $f.FullName.Substring($Repo.Length).TrimStart('\', '/')
        $isCmd = $f.Extension -ieq '.cmd'
        $isReportPs1 = $rel -ieq 'scripts\report.ps1'
        $inReportSelfTest = $false
        $lines = [IO.File]::ReadAllLines($f.FullName)
        for ($i = 0; $i -lt $lines.Count; $i++) {
            $line = $lines[$i]
            $trimmed = $line.Trim()
            if ($isReportPs1 -and $trimmed -match '^function\s+Invoke-SelfTest\b') { $inReportSelfTest = $true }
            if ($isCmd) {
                if ($trimmed -match '(?i)^(rem\b|::)') { continue }
            } else {
                if ($trimmed.StartsWith('#')) { continue }
                if ($isReportPs1 -and $inReportSelfTest) { continue }
            }
            if ($re.IsMatch($line)) {
                $hits.Add(("{0}:{1}: {2}" -f $rel, ($i + 1), $trimmed))
            }
        }
    }
    return @($hits)
}

# Locates the built Xiaohu engine binary, preferring victory.exe and falling back to xiaohu.exe.
function Resolve-XiaohuExe([string]$Repo, [string]$Build = 'release') {
    if (-not $Repo) { return '' }
    $candidates = @(
        (Join-Path $Repo "target\$Build\victory.exe"),
        (Join-Path $Repo "target\$Build\xiaohu.exe")
    )
    if ($Build -eq 'release') {
        $candidates += @(
            (Join-Path $Repo 'bin\victory.exe'),
            (Join-Path $Repo 'bin\xiaohu.exe')
        )
    }
    foreach ($p in $candidates) {
        if (Test-Path -LiteralPath $p -PathType Leaf) { return $p }
    }
    return ''
}

# ---- What a start that fails says -------------------------------------------------------------------------------

# launcher.start.* of locales\en.json, for a folder where no language file can be read.
$StartEnglish = @{
    build_all = 'Build every shader (not needed for playing)'
    build_all_about = 'About 84,600 shaders, around {0} min on this PC, often longer. The processor works at full load the whole time.'
    build_common = 'Build the common ones (enough for playing)'
    build_common_about = 'About 6,500 shaders, around {0} min. The rest is made while you play, when it is first seen.'
    build_gently = 'Your PC went down during the last shader build, so this one goes gently: it takes longer.'
    build_none = 'Play now'
    build_none_about = 'No waiting; some things appear late the first time.'
    card_refused = 'The graphics card or its driver could not be used. Install the newest graphics driver, restart the PC and try again. On a laptop, choose the strong graphics card for this program (Windows Settings, System, Display, Graphics).'
    d3d12_missing = 'The file D3D12Core.dll beside the game program is missing or cannot be used. Open This PC in the launcher and click Get D3D12 (about 25 MB, once), or start Get-D3D12.cmd in this folder. Then try again.'
    exe_missing = 'The game program (victory.exe) is missing. Most often a virus scanner has put it away: look in its list of quarantined files (Windows Security, Protection history), restore the file and allow this folder. Or the zip was not unpacked whole: unpack it again (Extract All).'
    exe_missing_short = 'Game program missing'
    folder_readonly = 'Xiaohu may not write into this folder: {0}. Close it, move the whole Xiaohu folder to a place of your own, for example C:\Games\Xiaohu (not Program Files), and start it there.'
    game_cloud = '{0} is a cloud file (OneDrive or similar) and is not wholly on this PC. If the start stops here, right-click the game folder and choose Always keep on this device, or copy the folder to a place outside the cloud storage.'
    game_short = '{0} is only {1} in size (about 115 MB is right): the copy was cut off. Copy the game folder again, wait until the copy has finished, then start again.'
    launcher_hung = 'Another launcher window for this folder did not respond, so this one opened instead. Close the frozen window before changing settings so the two do not overwrite each other.'
    no_avx2 = 'This version needs a processor with AVX2 (Intel Core from 2013 on, or AMD Ryzen). The processor of this PC cannot run it.'
    old_runtime = 'Microsoft''s Visual C++ files on this PC are old ({0} is missing). The game can start, but DLSS and frame generation may be missing. Install the new files from {1}.'
    prepare_stopped = 'The shaders were not prepared: {0}'
    runtime_broken = 'Windows could not load a file the game program needs (code {0}). Install Microsoft''s Visual C++ files from {1}, then start again. If that does not help, unpack the whole zip again.'
}
$script:StartTexts = @{}

# One of these texts in the player's language (XIAOHU_LANGUAGE in victory-settings.txt or the environment, else the one of
# Windows), {0} and {1} filled from $With. Never throws. $Language: tests only.
function Get-StartText([string]$Key, [object[]]$With = @(), [string]$Language = '') { return (Get-LauncherText "launcher.start.$Key" ([string]$StartEnglish[$Key]) $With $Language) }
function Get-LauncherText([string]$Name, [string]$English, [object[]]$With = @(), [string]$Language = '') {
    $text = ''
    try {
        $root = Split-Path $PSScriptRoot -Parent
        if (-not $Language) { $Language = Get-NamedLine 'LANGUAGE' (Read-VictorySettingsMap (Join-Path $root 'victory-settings.txt')) }
        $tag = "$Language".Trim() -replace '_', '-'
        if ($tag -in '', 'auto', 'system', 'default') { $tag = [Globalization.CultureInfo]::CurrentUICulture.Name }
        $tags = if ($tag -match '^zh-(tw|hk|mo|hant)') { 'zh-TW' } elseif ($tag -match '^zh') { 'zh-CN' } elseif ($tag -match '^pt') { 'pt-BR' } else { $tag, ($tag -split '-')[0] }
        foreach ($t in $tags) {
            if ($t -notmatch '^[A-Za-z-]+$') { continue }
            if (-not $script:StartTexts.ContainsKey($t)) {
                $file = Join-Path $root "locales\$t.json"
                $script:StartTexts[$t] = if ([IO.File]::Exists($file)) { ([IO.File]::ReadAllText($file, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages } else { $null }
            }
            if ($script:StartTexts[$t]) { $text = [string]$script:StartTexts[$t].$Name; break }
        }
    } catch { }
    if (-not $text) { $text = $English }
    for ($i = 0; $i -lt $With.Count; $i++) { $text = $text.Replace("{$i}", "$($With[$i])") }
    return $text
}

# The same from a table in a script (language -> key -> text, ASCII with \uXXXX): for words that are in no file of locales\, as victory.exe is built
# from those. $Language as above; '' is the one of Windows.
function Get-TableText([hashtable]$Table, [string]$Key, [object[]]$With = @(), [string]$Language = '') {
    $tag = "$Language".Trim() -replace '_', '-'
    if ($tag -in '', 'auto', 'system', 'default') { $tag = [Globalization.CultureInfo]::CurrentUICulture.Name }
    $tag = if ($tag -match '^zh-(tw|hk|mo|hant)') { 'zh-TW' } elseif ($tag -match '^zh') { 'zh-CN' } elseif ($tag -match '^pt') { 'pt-BR' } else { ($tag -split '-')[0] }
    $words = if ($Table.ContainsKey($tag)) { $Table[$tag] } else { $Table['en'] }
    $text = [regex]::Unescape([string]$words[$Key])
    for ($i = 0; $i -lt $With.Count; $i++) { $text = $text.Replace("{$i}", "$($With[$i])") }
    return $text
}

# Whether this folder is an unpacked release (its victory.exe came along) and no source tree that builds one.
function Test-ReleaseFolder([string]$Repo) {
    return [bool]($Repo -and (Test-Path -LiteralPath (Join-Path $Repo 'RELEASE\MANIFEST.txt') -PathType Leaf))
}

$VcRedistUrl = 'https://aka.ms/vs/17/release/vc_redist.x64.exe'

# Those of $Names that Windows would not find for a program in $ExeDir. $System32: tests only.
function Get-MissingDllNames([string[]]$Names, [string]$ExeDir, [string]$System32 = '') {
    if (-not $System32 -and -not [Environment]::Is64BitProcess) { return @() }
    $dirs = @($ExeDir)
    if ($System32) { $dirs += $System32 } else { $dirs += @([Environment]::SystemDirectory) + @("$env:PATH" -split ';') }
    return @(foreach ($n in $Names) {
            $hit = $false
            foreach ($d in $dirs) { if ("$d".Trim()) { try { if ([IO.File]::Exists([IO.Path]::Combine("$d".Trim().Trim('"'), $n))) { $hit = $true; break } } catch { } } }
            if (-not $hit) { $n }
        })
}

# Microsoft's Visual C++ runtime files victory.exe needs and does not find ('' when all are there). Without them Windows
# ends it at once with code -1073741515 and no word about why in this window. $System32: tests only.
function Get-MissingRuntimeLine([string]$ExeDir, [string]$System32 = '') {
    try {
        $missing = @(Get-MissingDllNames @('VCRUNTIME140.dll', 'MSVCP140.dll') $ExeDir $System32)
        if ($missing.Count) { return "Microsoft's Visual C++ files are missing on this PC ($($missing -join ', ')): the game cannot start without them. Install them from $VcRedistUrl, then start again." }
    } catch { }
    return ''
}

# The Visual C++ files of 2015-2017 are there, without VCRUNTIME140_1.dll. victory.exe does not ask for that one and starts;
# NVIDIA's Streamline files (sl.*.dll) do, and are left out without a word. A line to show, never a reason to stop.
function Get-OldRuntimeLine([string]$ExeDir, [string]$System32 = '') {
    try {
        if (@(Get-MissingDllNames @('VCRUNTIME140.dll', 'MSVCP140.dll') $ExeDir $System32).Count) { return '' }
        $old = @(Get-MissingDllNames @('VCRUNTIME140_1.dll') $ExeDir $System32)
        if ($old.Count) { return (Get-StartText 'old_runtime' @($old[0], $VcRedistUrl)) }
    } catch { }
    return ''
}

# Whether Windows lets nobody but an administrator write in $Dir (or, before it is made, in the folder it will lie in). Only
# a refusal counts: a drive that is full or gone is another matter.
function Test-FolderRefused([string]$Dir) {
    try {
        $d = $Dir
        while ($d -and -not [IO.Directory]::Exists($d)) { $d = [IO.Path]::GetDirectoryName($d) }
        if (-not $d) { return $false }
        $probe = [IO.Path]::Combine($d, "xiaohu-write-$PID-$([guid]::NewGuid().ToString('N').Substring(0, 8)).tmp")
        (New-Object IO.FileStream($probe, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None, 16, [IO.FileOptions]::DeleteOnClose)).Dispose()
    } catch {
        # -2147024877: the drive is write-protected.
        for ($e = $_.Exception; $e; $e = $e.InnerException) { if ($e -is [UnauthorizedAccessException] -or $e.HResult -eq -2147024877) { return $true } }
    }
    return $false
}

# What to say where files for this copy of Xiaohu cannot be put into $Dir: its folder has to go elsewhere. '' where they
# can, and for a folder outside of it, which moving would not help.
function Get-FolderRefusedText([string]$Dir, [string]$Repo = (Split-Path $PSScriptRoot -Parent)) {
    $top = $Repo.TrimEnd('\')
    $link = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory-run\' } else { '' }
    if ($link -and $Dir.StartsWith($link, [StringComparison]::OrdinalIgnoreCase)) { $Dir = Join-Path $top $Dir.Substring($link.Length) }
    if (-not "$($Dir.TrimEnd('\'))\".StartsWith("$top\", [StringComparison]::OrdinalIgnoreCase)) { return '' }
    if (Test-FolderRefused $Dir) { return (Get-StartText 'folder_readonly' @($top)) }
    return ''
}

# What is wrong with the game's program in $Dir, by its size and its marks alone: @{ Stop; Text }, Text '' for nothing. A
# file in cloud storage is only named: Windows fetches it when it is read, and that start may go on as it did.
function Get-GameFileNote([string]$Dir) {
    $h = Get-GameExeHealth $Dir
    switch ($h.State) {
        'incomplete' { return @{ Stop = $true; Text = (Get-StartText 'game_short' @($h.Path, (Format-ShortBytes $h.Bytes))) } }
        'cloud' { return @{ Stop = $false; Text = (Get-StartText 'game_cloud' @($h.Path)) } }
    }
    return @{ Stop = $false; Text = '' }
}

# The error a run of victory.exe ended with and its causes, from the lines it wrote; else its refusal of the card, which
# stands in the log as an ERROR or bare. The many "host device:" lines of a card that works are INFO and WARN. '' when it
# said neither.
function Get-LastErrorText([string[]]$Lines) {
    $why = ''; $card = ''; $open = $false
    foreach ($raw in @($Lines)) {
        $l = "$raw" -replace '\x1b\[[0-9;]*m', ''
        if ($l -match '^Error:\s*(.+?)\s*$') { $why = $Matches[1]; $open = $true; continue }
        if ($open) {
            if (-not $l.Trim() -or $l -match '^\s*Caused by:') { continue }
            if ($l -match '^\s+(?:\d+:\s+)?(\S.*?)\s*$') { $why += ": $($Matches[1])"; continue }
            $open = $false
        }
        if ($l -match '^\S+\s+ERROR\s.*?(?<!Xiaohu )\bhost device: (.+?)\s*$' -or $l -match '^host device: ((?:no usable |the D3D12 device was made, but |unsupported GPU).+?)\s*$') { $card = $Matches[1] }
    }
    $said = if ($why) { $why } else { $card }
    if ($said.Length -gt 600) { $said = $said.Substring(0, 600) + '...' }
    return $said
}

# Whether this PC's processor is known to have AVX2, asked as scripts\cpu-check.ps1 asks. $false: it has none, or nobody
# can tell.
function Test-Avx2Known {
    try {
        $type = [Type]::GetType('System.Runtime.Intrinsics.X86.Avx2')
        if ($type -and $type.GetProperty('IsSupported').GetValue($null)) { return $true }
        if ($env:PROCESSOR_ARCHITECTURE -ne 'AMD64') { return $false }
        if (-not ('VictoryCpu.Features' -as [type])) {
            Add-Type -Namespace VictoryCpu -Name Features -MemberDefinition '[DllImport("kernel32.dll")] public static extern bool IsProcessorFeaturePresent(uint feature);'
        }
        return [VictoryCpu.Features]::IsProcessorFeaturePresent(40)
    } catch { return $false }
}

# What to do after victory.exe ended with $Code, '' for a code that says nothing by itself. $Lines: what it wrote.
function Get-ExitCodeAdvice([int]$Code, [string]$ExeDir = '', [string[]]$Lines = @()) {
    $spoke = @($Lines | Where-Object { "$_".Trim() }).Count -gt 0
    switch ($Code) {
        # A DLL is not there; a DLL is there but too old for what is asked of it.
        { $_ -in -1073741515, -1073741511 } {
            $named = Get-MissingRuntimeLine $ExeDir
            if ($named) { return $named }
            return (Get-StartText 'runtime_broken' @(('0x{0:X8}' -f $Code), $VcRedistUrl))
        }
        # An unknown instruction. Without AVX2 the program ends before its first word; anything later is a crash like others.
        -1073741795 { if (-not $spoke -and -not (Test-Avx2Known)) { return (Get-StartText 'no_avx2') } }
        # EXIT_UNSUPPORTED_GPU. The program says itself when it runs on a Direct3D 12 of Windows that is too old, for want
        # of its own D3D12Core.dll; only where its words are not at hand does the file's absence count.
        78 {
            $old = if ($spoke) { @($Lines | Where-Object { $_ -match 'D3D12 runtime: the Direct3D 12 of this Windows is too old' }).Count -gt 0 }
                else { $ExeDir -and -not (Test-Path -LiteralPath (Join-Path $ExeDir 'D3D12\D3D12Core.dll') -PathType Leaf) }
            return (Get-StartText $(if ($old) { 'd3d12_missing' } else { 'card_refused' }))
        }
    }
    return ''
}

# The whole text for a shader preparation that ended with $Code: what to do, and what the program said. $LastError: its
# own "[preload] ERROR:" line, which says both.
function Get-PrepareFailureText([int]$Code, [string[]]$Lines = @(), [string]$LastError = '', [string]$ExeDir = '') {
    $said = if ($LastError) { $LastError } else { Get-LastErrorText $Lines }
    $advice = Get-ExitCodeAdvice $Code $ExeDir (@($Lines) + $LastError)
    if ($advice -and $said) { return "$advice`r`n`r`n$said" }
    if ($advice) { return $advice }
    if ($said) { return (Get-StartText 'prepare_stopped' @($said)) }
    return "Shader build stopped with exit code $Code."
}

# What these two switches are where nobody set them: '0', or '1' for the fast click and 'auto' for the fixed launch path.
$script:LaunchFastDefault = '0'
$script:StablePathDefault = '0'

# True when XIAOHU_STABLE_PATH (or VICTORY_STABLE_PATH when XIAOHU_STABLE_PATH is unset/blank) asks for the fixed launch path.
# `auto` decides per folder (Test-StablePathAuto) and needs -Repo; without -Repo it is off. Unset: $StablePathDefault.
function Test-StablePathEnabled([string]$Primary = $env:XIAOHU_STABLE_PATH, [string]$Alias = $env:VICTORY_STABLE_PATH, [string]$Repo = '') {
    $raw = if ("$Primary".Trim().Length -gt 0) { "$Primary".Trim() } else { "$Alias".Trim() }
    if (-not $raw) { $raw = "$script:StablePathDefault" }
    if ($raw -ieq 'auto') { return [bool]($Repo -and (Test-StablePathAuto $Repo)) }
    return [bool]($raw -match '^(?i)(1|on|true|yes)$')
}

# XIAOHU_STABLE_PATH=auto: use the fixed launch path unless this folder already has a warmed-up driver shader cache of
# its own, so that nobody loses a warm cache by the change of path:
#   the link is there already     -> yes (its cache is the shared one)
#   something else at that path   -> no
#   Windows holds a filled cache for a program in this folder -> no, keep the folder's own path
#   otherwise (a newly unpacked release: its first start is cold on either path) -> yes, and the next release is warm
# A wrong answer costs one cold start and nothing else.
function Test-StablePathAuto([string]$Repo, [string]$Link = '', [string]$CacheRoot = '') {
    try {
        if (-not $Link) {
            if (-not $env:LOCALAPPDATA) { return $false }
            $Link = Join-Path $env:LOCALAPPDATA 'victory-run'
        }
        $item = Get-Item -LiteralPath $Link.TrimEnd('\') -Force -ErrorAction SilentlyContinue
        if ($item) { return [bool]($item.Attributes -band [IO.FileAttributes]::ReparsePoint) }
        return -not (Test-DriverCacheFilled $Repo $CacheRoot)
    } catch { return $false }
}

# Whether Windows' Direct3D shader cache (%LOCALAPPDATA%\D3DSCache\<one folder per program path>) holds a filled cache
# for a program inside $Repo. Each cache file names its program's full path in its first pages. Read only, shared with
# whatever has the file open, the first 64 KB of files over $MinBytes (a start fills 600 MB or more; helper runs leave
# well under 5 MB). A layout this does not know reads as "none".
function Test-DriverCacheFilled([string]$Repo, [string]$CacheRoot = '', [long]$MinBytes = 100MB) {
    try {
        if (-not $CacheRoot) {
            if (-not $env:LOCALAPPDATA) { return $false }
            $CacheRoot = Join-Path $env:LOCALAPPDATA 'D3DSCache'
        }
        $prefix = (Resolve-Path -LiteralPath $Repo -ErrorAction Stop).ProviderPath.TrimEnd('\') + '\'
        if (-not (Test-Path -LiteralPath $CacheRoot -PathType Container)) { return $false }
        foreach ($dir in [IO.Directory]::GetDirectories($CacheRoot)) {
            foreach ($file in [IO.Directory]::GetFiles($dir, '*.dxcache')) {
                try {
                    if ([IO.FileInfo]::new($file).Length -lt $MinBytes) { continue }
                    $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
                    $stream = [IO.File]::Open($file, [IO.FileMode]::Open, [IO.FileAccess]::Read, $share)
                    try {
                        $bytes = New-Object byte[] 65536
                        $n = $stream.Read($bytes, 0, $bytes.Length)
                    } finally { $stream.Dispose() }
                    if ([Text.Encoding]::UTF8.GetString($bytes, 0, $n).IndexOf($prefix, [StringComparison]::OrdinalIgnoreCase) -ge 0) { return $true }
                } catch { }
            }
        }
    } catch { }
    return $false
}

# One fixed launch path for the game (opt-in: XIAOHU_STABLE_PATH=1 or auto). Windows keeps the GPU driver's shader cache per
# program PATH (%LOCALAPPDATA%\D3DSCache\<one folder per exe path>). A release unpacked to a new folder therefore starts
# that cache empty: the driver recompiles the game's shaders in the background for about a quarter of an hour of play
# (lower frame rate, more processor use), and the old folder's cache (0.7-1 GB) stays behind on the system drive.
# With the switch on, `<LOCALAPPDATA>\victory-run` is a junction to the folder being played and the game is started
# through it, so every release shares one cache. Returns the junction's path, or $Repo unchanged when the link cannot
# be used: no LOCALAPPDATA, something that is not a link already at that path, a game still running through the link
# to another folder, or a file system without junctions. Never deletes anything but the link itself.
# -Hold: for the start of the game itself. Until this PowerShell ends no other start turns the link: between this and the
# game's own process lie seconds in which nothing else shows that the link is taken, and a second folder started then
# made the first start run the second folder's program.
function Get-StableRepo([string]$Repo, [string]$Link = '', [switch]$Hold) {
    $mutex = $null
    $owns = $false
    if ($Hold) { Clear-StableHold }
    try {
        if (-not $Repo) { return $Repo }
        if (-not $Link) {
            if (-not $env:LOCALAPPDATA) { return $Repo }
            $Link = Join-Path $env:LOCALAPPDATA 'victory-run'
        }
        $Link = $Link.TrimEnd('\')
        $real = (Resolve-Path -LiteralPath $Repo -ErrorAction Stop).ProviderPath.TrimEnd('\')
        if ($real -ieq $Link) { return $Link }   # already started through the link
        $mutex = New-Object Threading.Mutex($false, ('Local\XiaohuStablePath-' + (Get-TextSha256 $Link.ToLowerInvariant()).Substring(0, 16)))
        try { $owns = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $owns = $true }
        $item = Get-Item -LiteralPath $Link -Force -ErrorAction SilentlyContinue
        if ($item) {
            # A real folder or file at that path is somebody's data: leave it, start from the folder itself.
            if (-not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return $Repo }
            $target = "$(@($item.Target)[0])" -replace '^\\\?\?\\', ''
            if ($target -and ($target.TrimEnd('\') -ieq $real)) {
                if ($Hold -and $owns) { $global:XiaohuStableHold = $mutex }
                return $Link
            }
            if (-not $owns) { return $Repo }
            # Re-pointing the link under a running game would hand that game another release's files. One whose path this
            # window may not read (started as administrator) may be running through it.
            $busy = @(Get-Process -Name victory -ErrorAction SilentlyContinue | Where-Object {
                    if ($_.Path) { $_.Path.StartsWith($Link + '\', [StringComparison]::OrdinalIgnoreCase) }
                    else { [bool](Get-Process -Id $_.Id -ErrorAction SilentlyContinue) }
                })
            if ($busy.Count) { return $Repo }
            [IO.Directory]::Delete($Link, $false)   # the link only: never recursive
        }
        elseif (-not $owns) { return $Repo }
        $null = New-Item -ItemType Junction -Path $Link -Target $real -ErrorAction Stop
        if (Test-Path -LiteralPath (Join-Path $Link 'scripts') -PathType Container) {
            if ($Hold) { $global:XiaohuStableHold = $mutex }
            return $Link
        }
        # The link does not show a release folder (no scripts\ through it): take it away again.
        try { [IO.Directory]::Delete($Link, $false) } catch { }
    } catch { }
    finally {
        if ($mutex -and -not ($Hold -and [object]::ReferenceEquals($global:XiaohuStableHold, $mutex))) {
            if ($owns) { try { $mutex.ReleaseMutex() } catch { } }
            $mutex.Dispose()
        }
    }
    return $Repo
}

# Lets the link go again (Get-StableRepo -Hold), once the game has ended.
function Clear-StableHold {
    if (-not $global:XiaohuStableHold) { return }
    try { $global:XiaohuStableHold.ReleaseMutex() } catch { }
    $global:XiaohuStableHold.Dispose()
    $global:XiaohuStableHold = $null
}

# Where the fixed launch path leads now, without a backslash at the end; '' where it is no link.
function Get-StableTarget([string]$Link = '') {
    try {
        if (-not $Link) { if (-not $env:LOCALAPPDATA) { return '' }; $Link = Join-Path $env:LOCALAPPDATA 'victory-run' }
        $item = Get-Item -LiteralPath $Link.TrimEnd('\') -Force -ErrorAction SilentlyContinue
        if (-not $item -or -not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return '' }
        return ("$(@($item.Target)[0])" -replace '^\\\?\?\\', '').TrimEnd('\')
    } catch { return '' }
}

# $Path with the fixed launch path replaced by the folder it leads to; any other path as it is. Windows names a program
# started through the link by the link.
function ConvertFrom-StablePath([string]$Path, [string]$Link = '') {
    # (Not Join-Path: it stops on a drive that is not there, and every player's start comes by here.)
    if (-not $Link) { if (-not $env:LOCALAPPDATA) { return $Path }; $Link = $env:LOCALAPPDATA.TrimEnd('\') + '\victory-run' }
    $Link = $Link.TrimEnd('\')
    if (-not "$Path\".StartsWith("$Link\", [StringComparison]::OrdinalIgnoreCase)) { return $Path }
    $target = Get-StableTarget $Link
    if (-not $target) { return $Path }
    return $target + $Path.Substring($Link.Length)
}

# ---- The fast click (XIAOHU_LAUNCH_FAST) ------------------------------------------------------------------------
# A start asks again for nothing that is proven ready. A proof is a stamp over everything the answer depends on: the
# version, the folder, the program file, the driver, the settings. A stamp that is missing, damaged or different, or one
# of whose parts cannot be read, proves nothing: that start asks as before. The backup of the saves has no part in it.

# True when XIAOHU_LAUNCH_FAST (or VICTORY_LAUNCH_FAST), from victory-settings.txt ($Menu) or this window, asks for it.
function Test-LaunchFast($Menu = $null) {
    $raw = Get-NamedLine 'LAUNCH_FAST' $Menu
    if (-not $raw) { $raw = "$script:LaunchFastDefault" }
    return [bool]($raw -match '^(?i)(1|on|true|yes)$')
}

function Get-TextSha256([string]$Text) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($Text))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

# A file by its whole path, size and time of change; '-' where there is none.
function Get-FileId([string]$Path) {
    if (-not $Path) { return '-' }
    $i = New-Object IO.FileInfo($Path)
    if (-not $i.Exists) { return '-' }
    return "$($i.FullName.ToLowerInvariant())|$($i.Length)|$($i.LastWriteTimeUtc.Ticks)"
}

# Every display driver Windows has written down, with version and date: another card, or another driver, changes it. ''
# where the registry cannot be read. (No WMI: a few ms.)
function Get-DisplayDriverId {
    try {
        $class = [Microsoft.Win32.Registry]::LocalMachine.OpenSubKey('SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}')
        if (-not $class) { return '' }
        try {
            $all = foreach ($n in ($class.GetSubKeyNames() | Sort-Object)) {
                if ($n -notmatch '^\d{4}$') { continue }
                $k = $class.OpenSubKey($n)
                if ($k) { try { "$n|$($k.GetValue('DriverDesc'))|$($k.GetValue('DriverVersion'))|$($k.GetValue('DriverDate'))" } finally { $k.Dispose() } }
            }
            return (@($all) -join "`n")
        } finally { $class.Dispose() }
    } catch { return '' }
}

# The files NVIDIA's driver keeps its profiles in, the shader heap's size among them: every change of a profile, and a
# driver put in again under the same version, writes them. '' where they are not there.
function Get-NvidiaProfileId([string]$Dir = '') {
    if (-not $Dir) { $Dir = Join-Path "$env:ProgramData" 'NVIDIA Corporation\Drs' }
    $ids = @(foreach ($n in 'nvdrsdb0.bin', 'nvdrsdb1.bin', 'nvdrssel.bin') { Get-FileId (Join-Path $Dir $n) })
    if ($ids[0] -eq '-' -and $ids[1] -eq '-') { return '' }
    return ($ids -join "`n")
}

# The folders of compiled pipelines in $Pipes, by name: blobs-windows-v1-<card>-<driver>-..., one for each card and driver
# (crates\xiaohu-gpu\src\pipeline\blobs.rs), and `blobs` of versions before 7 Dec 2026. '' where there is none.
function Get-PipelineStoreNames([string]$Pipes) {
    if (-not [IO.Directory]::Exists($Pipes)) { return '' }
    $names = @([IO.Directory]::GetDirectories($Pipes, 'blobs*') | ForEach-Object { [IO.Path]::GetFileName($_).ToLowerInvariant() } | Where-Object { $_ -eq 'blobs' -or $_ -like 'blobs-windows-v1-*' } | Sort-Object)
    return ($names -join '|')
}

# What a shader status ($St, of Get-ShaderCacheStatus) was true for. '': cannot be told. That is so too where victory.exe
# counted no compiled pipelines, or could not open the card: it then names no driver, and says that none has changed.
function Get-ShaderStatusStamp([string]$Repo, [string]$SettingsFile, [string]$VictoryExe, [bool]$Ram16, $St) {
    try {
        $driver = Get-DisplayDriverId
        $exe = Get-FileId $VictoryExe
        $pipes = "$($St.PipelinesDir)"
        if (-not $driver -or $exe -eq '-' -or -not $pipes -or [int]$St.V3Blobs -le 0 -or "$($St.DriverStamp)" -notmatch '^[0-9a-fA-F]{64}$') { return '' }
        $built = Get-FileId (Join-Path $pipes 'prebuild-state.txt')
        $stores = Get-PipelineStoreNames $pipes
        if ($built -eq '-' -or -not $stores) { return '' }
        $menu = if ($SettingsFile) { Read-VictorySettingsMap $SettingsFile } else { $null }
        $data = Get-GameDataDir $menu $Repo
        $ini = if ($data) { Get-FileId (Join-Path $data '7952987A\settings.ini') } else { '-' }
        return (Get-TextSha256 (@('shaders 1', (Get-XiaohuVersion $Repo), $Repo.TrimEnd('\').ToLowerInvariant(), $exe, $driver, "$($St.DriverStamp)", $built, $stores, (Get-FileId $SettingsFile), $ini, "ram16=$Ram16") + @(Get-RadeonFastEnded $menu $Repo | Where-Object { $_ }) -join "`n"))
    } catch { return '' }
}

# Whether that status still holds: nothing it was read from has changed since.
function Test-ShaderStatusFresh($St, [string]$Repo, [string]$SettingsFile, [string]$VictoryExe = '') {
    if (-not $St -or -not "$($St.Stamp)") { return $false }
    if (-not $VictoryExe) { $VictoryExe = Resolve-XiaohuExe $Repo 'release' }
    return (Get-ShaderStatusStamp $Repo $SettingsFile $VictoryExe ([bool]$St.Ram16) $St) -ceq "$($St.Stamp)"
}

# What the answer of `victory.exe nv-profile` depends on. '': cannot be told (no NVIDIA driver's files, no program).
function Get-NvidiaHeapStamp([string]$VictoryExe, [string]$Repo, [int64]$CardMB = 0, [string]$ProfileDir = '') {
    try {
        $driver = Get-DisplayDriverId
        $profiles = Get-NvidiaProfileId $ProfileDir
        $exe = Get-FileId $VictoryExe
        if (-not $driver -or -not $profiles -or $exe -eq '-') { return '' }
        return (Get-TextSha256 (@('nv-heap 1', (Get-XiaohuVersion $Repo), $exe, $driver, $profiles, "mb=$(Get-RecommendedNvidiaShaderHeapMB $CardMB)") -join "`n"))
    } catch { return '' }
}

# launch-ready.txt in this user's folder of the program: a line NAME=<stamp> for each proof, the newest last.
function Get-LaunchReadyFile { if ($env:LOCALAPPDATA) { return (Join-Path $env:LOCALAPPDATA 'victory\launch-ready.txt') }; return '' }
function Read-LaunchReady([string]$File) {
    try {
        $i = New-Object IO.FileInfo($File)
        if (-not $i.Exists -or $i.Length -gt 64KB) { return @() }
        return @([IO.File]::ReadAllLines($File) | Where-Object { $_ -cmatch '^[a-z-]+=[0-9a-f]{64}$' })
    } catch { return @() }
}
function Test-LaunchReady([string]$Name, [string]$Stamp, [string]$File = (Get-LaunchReadyFile)) {
    if ($Stamp -cnotmatch '^[0-9a-f]{64}$' -or -not $File) { return $false }
    return @(Read-LaunchReady $File) -ccontains "$Name=$Stamp"
}
function Save-LaunchReady([string]$Name, [string]$Stamp, [string]$File = (Get-LaunchReadyFile)) {
    if ($Stamp -cnotmatch '^[0-9a-f]{64}$' -or -not $File) { return }
    $tmp = "$File.$PID.tmp"
    try {
        $line = "$Name=$Stamp"
        # A few, for a player who goes back and forth between two folders.
        $lines = @(@(Read-LaunchReady $File | Where-Object { $_ -cne $line } | Select-Object -Last 7) + $line)
        $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($File))
        [IO.File]::WriteAllText($tmp, (($lines -join "`r`n") + "`r`n"), (New-Object Text.UTF8Encoding($false)))
        if ([IO.File]::Exists($File)) { [IO.File]::Replace($tmp, $File, [NullString]::Value) } else { [IO.File]::Move($tmp, $File) }
    } catch { try { [IO.File]::Delete($tmp) } catch { } }
}

# Get-LaunchReadings in a second runspace, while the caller makes the backup of the saves. Receive- returns its answer for
# the same two folders, or $null: the caller then reads them itself.
function Start-ReadingsAhead([string]$GameDir, [string]$CacheDir) {
    try {
        $ps = [PowerShell]::Create()
        $null = $ps.AddScript('param($File, $Game, $Cache) . $File; Get-LaunchReadings $Game $Cache').AddArgument((Join-Path $PSScriptRoot 'launch-checks.ps1')).AddArgument($GameDir).AddArgument($CacheDir)
        return @{ Ps = $ps; Wait = $ps.BeginInvoke(); GameDir = $GameDir; CacheDir = $CacheDir }
    } catch { return $null }
}
function Receive-ReadingsAhead($Ahead, [string]$GameDir, [string]$CacheDir) {
    if (-not $Ahead -or -not $Ahead.Ps) { return $null }
    try {
        # (One that hangs is left to itself: to end it could take as long again.)
        if (-not $Ahead.Wait.AsyncWaitHandle.WaitOne(3000)) { return $null }
        $got = @($Ahead.Ps.EndInvoke($Ahead.Wait))
        $Ahead.Ps.Dispose()
        if ($Ahead.GameDir -cne $GameDir -or $Ahead.CacheDir -cne $CacheDir) { return $null }
        if ($got.Count -eq 1 -and $got[0] -is [hashtable] -and $got[0].RamMB -gt 0) { return $got[0] }
    } catch { }
    return $null
}

# The same program file, named through the fixed launch path (Get-StableRepo): for anything that starts victory.exe
# before the game itself (the launcher window's shader prebuild), so that it and the game use one program path and
# with it one GPU driver shader cache. Returns $Exe unchanged when it does not lie in $Repo or the link cannot be used.
function Get-StableExe([string]$Exe, [string]$Repo, [string]$Link = '') {
    try {
        if (-not $Exe -or -not $Repo) { return $Exe }
        $real = (Resolve-Path -LiteralPath $Repo -ErrorAction Stop).ProviderPath.TrimEnd('\')
        $full = (Resolve-Path -LiteralPath $Exe -ErrorAction Stop).ProviderPath
        if (-not $full.StartsWith($real + '\', [StringComparison]::OrdinalIgnoreCase)) { return $Exe }
        $stable = "$(Get-StableRepo $real $Link)".TrimEnd('\')
        if (-not $stable -or ($stable -ieq $real)) { return $Exe }
        $via = Join-Path $stable $full.Substring($real.Length + 1)
        if (Test-Path -LiteralPath $via -PathType Leaf) { return $via }
    } catch { }
    return $Exe
}

# A folder's path in the form Windows takes at any length. A plain one ends at 260 characters where long paths are not
# switched on in Windows (they are not by default), and is then "not there" for Windows PowerShell. $Below: how long what
# lies below the folder can be; a save's file has up to 140 characters. Shorter paths stay as they are. (In
# launch-checks.ps1 and play-gta6-framegen.ps1, the same.) Join-Path of Windows PowerShell cannot take this form.
function ConvertTo-LongPath([string]$Path, [int]$Below = 160) {
    if ($Path.Length + $Below -lt 260 -or $Path -match '^\\\\[?.]\\') { return $Path }
    # (In that form Windows takes a path as it is written: one backslash between two names, none at the end but a drive's own.)
    $plain = $Path.Replace('/', '\').TrimEnd('\')
    if ($Path -match '^[A-Za-z]:[\\/]') { return "\\?\$($plain -replace '\\{2,}', '\')$(if ($plain.Length -eq 2) { '\' })" }
    if ($Path -match '^\\\\[^\\]') { return "\\?\UNC\$($plain.Substring(2) -replace '\\{2,}', '\')" }
    return $Path
}
# A folder the player named, as a whole path; a relative one is taken from $Repo. Why: what is wrong with it, for the
# player; empty for one that can be used, also when it is not there yet. Path is empty for one that is no path at all.
function Resolve-NamedFolder([string]$Named, [string]$Repo) {
    $p = "$Named".Trim().Trim('"').Trim()
    if (-not $p) { return @{ Path = ''; Why = '' } }
    try {
        if (-not [IO.Path]::IsPathRooted($p) -and $Repo) { $p = [IO.Path]::Combine($Repo, $p) }
        $full = [IO.Path]::GetFullPath($p)
        $root = [IO.Path]::GetPathRoot($full)
    } catch { return @{ Path = ''; Why = $_.Exception.GetBaseException().Message.Trim().TrimEnd('.') } }
    if ($full -ne $root) { $full = $full.TrimEnd('\') }
    if ($full.Substring($root.Length) -match '[<>:"|?*]') { return @{ Path = ''; Why = 'a folder cannot have such a name' } }
    $why = ''
    if ($root -match '^[A-Za-z]:\\$' -and -not [IO.Directory]::Exists($root)) { $why = "there is no drive $root" }
    elseif ([IO.File]::Exists((ConvertTo-LongPath $full))) { $why = 'it is a file' }
    return @{ Path = $full; Why = $why }
}

# Whether there is a file anywhere below $Dir. What cannot be read counts as one.
function Test-AnyFileBelow([string]$Dir) {
    $Dir = ConvertTo-LongPath $Dir
    try {
        if (-not $Dir -or -not [IO.Directory]::Exists($Dir)) { return $false }
        foreach ($f in [IO.Directory]::EnumerateFiles($Dir, '*', [IO.SearchOption]::AllDirectories)) { return $true }
        return $false
    } catch { return $true }
}

# Whether the game has been started on the data folder $DataDir: every start holds .game-<title>-in-use in it
# (crates\xiaohu-hle\src\one_game.rs) and copies the saves to save-backups\saves-<date>-<time>. Saves alone do not tell:
# an import can lie in a folder nobody has played from.
function Test-PlayedDataDir([string]$DataDir) {
    $DataDir = ConvertTo-LongPath $DataDir
    try {
        if (-not [IO.Directory]::Exists($DataDir)) { return $false }
        if ([IO.Directory]::GetFiles($DataDir, '.game-*-in-use').Count) { return $true }
        foreach ($id in '7952987A', '00000000') {
            $copies = "$DataDir\$id\save-backups"
            if (-not [IO.Directory]::Exists($copies)) { continue }
            foreach ($d in [IO.Directory]::GetDirectories($copies, 'saves-*')) { if ([IO.Path]::GetFileName($d) -match '^saves-\d{8}-\d{6}') { return $true } }
        }
    } catch { }
    return $false
}

# The folder with the game's data and caches in it: XIAOHU_HOME, else VICTORY_HOME, each from victory-settings.txt ($Menu)
# before this window, else %LOCALAPPDATA%\victory, as home_dir in crates\xiaohu-core\src\config.rs has it.
# With one exception, for the saves: until 3.5.3 a start took no notice of XIAOHU_HOME. Where the game was never started
# from the folder it names and the old one has saves (or prepared shaders), the old one goes on; Note says so, for the
# player. Otherwise the saves would be out of sight from one version to the next. A relative path is taken from $Repo.
# Why: the folder named cannot be used, and why. Nothing takes its place: a start must stop there (Get-FolderTrouble), or it
# would begin a new game in a folder nobody named.
function Resolve-AppHome($Menu, [string]$Repo) {
    $named = {
        param($key)
        foreach ($v in $(if ($Menu) { $Menu[$key] }), [Environment]::GetEnvironmentVariable($key)) {
            $v = "$v".Trim().Trim('"').Trim()
            if (-not $v) { continue }
            # The root of a drive keeps its backslash: "E:" is the folder Windows happens to be in on E:.
            if ($v -match '^[A-Za-z]:$') { $v += '\' }
            $r = Resolve-NamedFolder $v $Repo
            if ($r.Path -and $r.Path -ne [IO.Path]::GetPathRoot($r.Path)) { $r.Path = $r.Path.TrimEnd('\') }
            if ($r.Why) { $r.Why = "$key names $v, which cannot be used: $($r.Why)" }
            return $r
        }
        return @{ Path = ''; Why = '' }
    }
    $new = & $named 'XIAOHU_HOME'
    if ($new.Why) { return @{ Path = $new.Path; Note = ''; Why = $new.Why } }
    $old = & $named 'VICTORY_HOME'
    if (-not $old.Path -and -not $old.Why) {
        $local = if ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { [Environment]::GetFolderPath('LocalApplicationData') }
        if ($local) { $old.Path = Join-Path $local 'victory' }
    }
    if (-not $new.Path -or $new.Path -ieq $old.Path) { return @{ Path = $old.Path; Note = ''; Why = $old.Why } }
    $in = { param($appHome, $rel) [IO.Path]::Combine($appHome, $rel) }
    $oldInUse = $false
    foreach ($rel in 'data\7952987A\saves', 'data\00000000\saves', 'cache\pipelines') {
        if ($old.Path -and (Test-AnyFileBelow (& $in $old.Path $rel))) { $oldInUse = $true; break }
    }
    if ($oldInUse -and -not (Test-PlayedDataDir (& $in $new.Path 'data'))) {
        return @{ Path = $old.Path; Why = ''; Note = "XIAOHU_HOME names $($new.Path), but the game has kept its saves and shaders in $($old.Path) so far and goes on there. To move: close the game and copy the folders data and cache from there into $($new.Path)." }
    }
    return @{ Path = $new.Path; Note = ''; Why = '' }
}

# Why the game cannot be started with the folders the player named for its data; empty when it can. For every start, and
# before anything looks for saves.
function Get-FolderTrouble($Menu, [string]$Repo) {
    $why = ''
    foreach ($key in 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR') {
        $v = if ($Menu) { "$($Menu[$key])".Trim().Trim('"').Trim() } else { '' }
        if (-not $v) { $v = "$([Environment]::GetEnvironmentVariable($key))".Trim().Trim('"').Trim() }
        if (-not $v) { continue }
        $r = Resolve-NamedFolder $v $Repo
        if ($r.Why) { $why = "$key names $v, which cannot be used: $($r.Why)" }
        break
    }
    if (-not $why) { $why = (Resolve-AppHome $Menu $Repo).Why }
    if (-not $why) { return '' }
    return "$why. The game is not started, as it would save to another folder. Connect the drive, or change that line in victory-settings.txt (or the variable in Windows), then start again."
}

# Where NVIDIA's and AMD's files may lie besides the game's own folder: each place the program's folder can be.
function Get-SdkHomes {
    $seen = @()
    foreach ($d in $env:XIAOHU_HOME, $env:VICTORY_HOME, $(if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory' })) {
        $d = "$d".Trim().Trim('"').Trim()
        if ($d -and $seen -notcontains $d) { $seen += $d }
    }
    return $seen
}

function Test-DlssFiles([string]$Dir) {
    if (-not $Dir) { return $false }
    return (Test-Path -LiteralPath (Join-Path $Dir 'nvngx_dlss.dll') -PathType Leaf) -or
        (Test-Path -LiteralPath (Join-Path $Dir 'sl.interposer.dll') -PathType Leaf)
}

function Get-DlssDir([string]$Repo, [string]$Named = '') {
    if ($Named) { return $Named }
    if ($env:XIAOHU_DLSS_PATH) { return $env:XIAOHU_DLSS_PATH }
    if ($env:VICTORY_STREAMLINE_DIR) { return $env:VICTORY_STREAMLINE_DIR }
    $local = Join-Path $Repo 'nvidia-sdk\Streamline\bin\x64'
    if (Test-DlssFiles $local) { return $local }
    $binDlss = Join-Path $Repo 'bin\dlss'
    if (Test-DlssFiles $binDlss) { return $binDlss }
    foreach ($appHome in Get-SdkHomes) {
        $installed = Join-Path $appHome 'nvidia-sdk\Streamline\bin\x64'
        if (Test-DlssFiles $installed) { return $installed }
    }
    return $local
}

# launcher.dlss.* of locales\en.json, for a folder where no language file can be read.
$DlssEnglish = @{
    fsr_btn        = 'Get AMD FSR'
    fsr_failed     = 'AMD''s files for FSR could not be fetched. {0} Without them the picture is softer, and AMD''s frame generation does not run.'
    fsr_why_net    = 'AMD''s place on github.com could not be reached ({0}). Check the connection, a VPN or a firewall.'
    fsr_why_signed = 'A file was not the one this version was tried with and was not kept. Try again.'
    get_btn        = 'Get NVIDIA DLSS'
    get_tip        = 'Run Get-NVIDIA-DLSS.cmd to download NVIDIA Streamline and DLSS files (about 120 MB, once)'
    missing_failed = 'NVIDIA''s DLSS files could not be fetched. {0} Without them this card plays without DLSS and without its frame generation.'
    missing_named  = 'The folder named for NVIDIA''s DLSS files has none of them: {0}. So this card plays without DLSS and without its frame generation. Take {1} out of the settings, or put the files into that folder.'
    missing_play   = 'NVIDIA''s DLSS files are not here yet. PLAY gets them first (about 120 MB, once), or get them now. Without them this card plays without DLSS and without its frame generation.'
    why_access     = 'Windows did not let us write into the folder: a virus scanner, Controlled folder access or a protected folder can be the reason.'
    why_net        = 'NVIDIA''s place on github.com could not be reached ({0}). Check the connection, a VPN or a firewall.'
    why_other      = 'What went wrong: {0}.'
    why_room       = 'The drive is full.'
    why_signed     = 'A file came without NVIDIA''s valid signature and was removed. Try again.'
}
function Get-DlssText([string]$Key, [object[]]$With = @(), [string]$Language = '') { return (Get-LauncherText "launcher.dlss.$Key" ([string]$DlssEnglish[$Key]) $With $Language) }

# NVIDIA cards that use NVIDIA's DLSS files (GeForce RTX 20/30/40/50 and RTX/Ada/Blackwell/L40 workstation cards).
function Test-RtxCard([string]$Name) {
    return [bool]($Name -and (Test-NvidiaCard $Name) -and -not (Test-CardWithoutDlss $Name) -and ($Name -match '\bRTX\b|\bAda\b|\bBlackwell\b|\bL40'))
}

# Whether the player has chosen another way than DLSS by hand (off, FSR, XeSS), in the order a start reads it: victory-settings.txt and
# this window, then the game's settings.ini. Then nothing of NVIDIA's is missing.
function Test-DlssNotWanted($Menu, $IniRows = $null) {
    $read = { param([string]$Key) if ($Menu -and $Menu.Contains($Key)) { "$($Menu[$Key])".Trim().ToLowerInvariant() } else { '' } }
    foreach ($n in 'XIAOHU_UPSCALER', 'VICTORY_UPSCALER') {
        foreach ($v in (& $read $n), "$([Environment]::GetEnvironmentVariable($n))".Trim().ToLowerInvariant()) { if ($v -and $v -notin 'default', 'auto') { return $v -notin 'dlss', '1' } }
    }
    if ((& $read 'VICTORY_PC_FSR') -in '1', 'on', 'true', 'yes') { return $true }
    $mode = & $read 'VICTORY_MENU_DLSS'
    if ($mode) { return $mode -in 'off', '0' }
    # (A row of the file counts before settings.ini, an empty one too: "Default".)
    foreach ($n in 'XIAOHU_UPSCALER', 'VICTORY_UPSCALER', 'VICTORY_PC_FSR', 'VICTORY_DLSS') { if ($Menu -and $Menu.Contains($n)) { return $false } }
    $v = if ($IniRows -and $IniRows.Contains('upscaler')) { "$($IniRows['upscaler'])".Trim().ToLowerInvariant() } else { '' }
    return $v -in 'off', '0', 'fsr', '2', 'xess', '3'
}
# Whether NVIDIA's DLSS files are missing for this player: an RTX card, none there, and no other way chosen.
function Test-RtxDlssMissing([string]$GpuName, [bool]$HasDlss, $Menu = $null, $IniRows = $null) {
    return (Test-RtxCard $GpuName) -and (-not $HasDlss) -and (-not (Test-DlssNotWanted $Menu $IniRows))
}
# The folder the player has named for them, in the order a start reads it: Name (of the line) and Dir, both '' where none is named.
function Get-DlssNamed($Menu) {
    foreach ($n in 'VICTORY_STREAMLINE_DIR', 'XIAOHU_DLSS_PATH') { $v = if ($Menu) { "$($Menu[$n])".Trim() } else { '' }; if ($v) { return @{ Name = $n; Dir = $v } } }
    foreach ($n in 'XIAOHU_DLSS_PATH', 'VICTORY_STREAMLINE_DIR') { $v = "$([Environment]::GetEnvironmentVariable($n))".Trim(); if ($v) { return @{ Name = $n; Dir = $v } } }
    return @{ Name = ''; Dir = '' }
}

# Why the last fetch of them failed, kept until one succeeds: "<kind> <code>", without names or folders, for it goes into the log of
# the run and into the report. Beside the files; where that folder cannot be written, in Windows' folder for such things.
function Get-DlssFetchNotes([string]$Sdk) { return @((Join-Path $Sdk 'fetch-failed.txt'), (Join-Path ([IO.Path]::GetTempPath()) "xiaohu-$([IO.Path]::GetFileName($Sdk))-fetch-failed.txt")) }
function Get-FetchWhy($ErrorRecord) {
    $all = @(); for ($e = $ErrorRecord.Exception; $e -and $all.Count -lt 12; $e = $e.InnerException) { $all += $e }
    foreach ($e in $all) {
        $code = '{0:X8}' -f $e.HResult
        if ($code -in '80070070', '80070027') { return 'room' }
        if ($e -is [UnauthorizedAccessException] -or $e -is [Security.SecurityException] -or $code -in '80070005', '800700E1', '800704EC') { return 'access' }
    }
    if ("$($ErrorRecord.Exception.Message)" -match '^Not validly signed by NVIDIA|is not the file this build was tested with') { return 'signed' }
    foreach ($e in $all) {
        if ($e -is [Net.WebException]) { $n = 0; try { $n = [int]$e.Response.StatusCode } catch { }; return "net $(if ($n) { "HTTP $n" } else { $e.Status })" }
    }
    $last = $all | Select-Object -Last 1
    return "other $(if ($last) { "$($last.GetType().Name) $('{0:X8}' -f $last.HResult)" } else { 'unknown' })"
}
function Set-DlssFetchNote([string]$Sdk, [string]$Why) {
    foreach ($f in Get-DlssFetchNotes $Sdk) { try { if ([IO.File]::Exists($f)) { [IO.File]::Delete($f) } } catch { } }
    if (-not $Why) { return }
    foreach ($f in Get-DlssFetchNotes $Sdk) { try { [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($f)); [IO.File]::WriteAllText($f, $Why); return } catch { } }
}
# Kind and Code; Kind '' where no fetch has failed since the last good one.
function Get-DlssFetchNote([string]$Sdk) {
    foreach ($f in Get-DlssFetchNotes $Sdk) {
        try { if ([IO.File]::Exists($f) -and [IO.File]::ReadAllText($f) -match '^(net|room|access|signed|other)(?: ([\w ]{1,60}))?\s*$') { return @{ Kind = $Matches[1]; Code = "$($Matches[2])".Trim() } } } catch { }
    }
    return @{ Kind = ''; Code = '' }
}
function Get-DlssFetchWhyText($Note, [string]$Language = '', [switch]$Amd) { return $(if ($Note.Kind) { Get-DlssText "$(if ($Amd -and $Note.Kind -in 'net', 'signed') { 'fsr_' })why_$($Note.Kind)" @($(if ($Note.Code) { $Note.Code } else { '?' })) $Language } else { '' }) }

# What to say where they are missing: Text, and Get, whether fetching them would help. (A fetch goes into nvidia-sdk here: where another
# folder is named, a start does not look there.)
function Get-DlssNotice($Menu, [string]$Repo, [string]$Language = '') {
    $named = Get-DlssNamed $Menu
    if ($named.Name) { return @{ Get = $false; Text = (Get-DlssText 'missing_named' @($named.Dir, $named.Name) $Language) } }
    $note = Get-DlssFetchNote (Join-Path $Repo 'nvidia-sdk')
    if ($note.Kind) { return @{ Get = $true; Text = (Get-DlssText 'missing_failed' @((Get-DlssFetchWhyText $note $Language)) $Language) } }
    return @{ Get = $true; Text = (Get-DlssText 'missing_play' @() $Language) }
}

# ---- DLSS 5 with a file of the player's own (crates/xiaohu-gpu/src/dlss_nr.rs reads the same folder) ----
# We have no such file and name no place to get one. An update of the launcher leaves nvidia-sdk alone.
$dlss5File = 'nvngx_dlssnr.dll'
$dlss5Folder = 'nvidia-sdk\DLSS5'
# The first driver NVIDIA named for DLSS 5; NVIDIA's file can name a later one, which the game's log then says.
$dlss5Driver = '616.64'

# '' where Windows finds the file signed by NVIDIA and unchanged, else why not. (Read again by the game itself.)
function Get-NotNvidiaSignedText([string]$Path) {
    try {
        $sig = Get-AuthenticodeSignature -LiteralPath $Path -ErrorAction Stop
        $who = if ($sig.SignerCertificate) { $sig.SignerCertificate.GetNameInfo('SimpleName', $false) } else { '' }
        if ("$($sig.Status)" -eq 'Valid' -and $who -ceq 'NVIDIA Corporation') { return '' }
        if ("$($sig.Status)" -eq 'Valid') { return "signed by $who" }
        return "$($sig.Status)"
    } catch { return "$($_.Exception.Message)" }
}

# The lines of a log that speak of DLSS 5. The game may be writing it: Windows PowerShell's Select-String would then fail.
function Get-Dlss5LogLines([string]$Path, [string]$Mark = 'DLSS 5: ') {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return @() }
    $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
    $file = New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, $share)
    try {
        $reader = New-Object IO.StreamReader($file, [Text.Encoding]::UTF8)
        $found = @(while ($null -ne ($line = $reader.ReadLine())) { if ($line.Contains($Mark)) { $line } })
    } finally { $file.Dispose() }
    return $found
}

# What the last run's log says of DLSS 5: ready / driver (with Least) / card / running / stopped (with Why); '' nothing.
function Read-Dlss5Answer([string[]]$Lines) {
    $said = @{ State = ''; Least = ''; Why = '' }
    foreach ($l in $Lines) {
        if ($l -notmatch 'DLSS 5: (.+)$') { continue }
        $t = $Matches[1]
        if ($t -match "^NVIDIA's answer: it can run here") { $said = @{ State = 'ready'; Least = ''; Why = '' } }
        elseif ($t -match "^NVIDIA's answer: the driver is too old, (\d+\.\d+) or newer") { $said = @{ State = 'driver'; Least = $Matches[1]; Why = '' } }
        elseif ($t -match "^NVIDIA's answer: this card is not supported") { $said = @{ State = 'card'; Least = ''; Why = '' } }
        elseif ($t -match '^running, ') { $said = @{ State = 'running'; Least = ''; Why = '' } }
        elseif ($t -match "^turned itself off, the game's own picture is shown: (.+)$") { $said = @{ State = 'stopped'; Least = ''; Why = $Matches[1] } }
    }
    return $said
}

# The launcher's row: State, its dot, and two texts in plain words. $Said is Read-Dlss5Answer's.
function Get-Dlss5State([string]$Repo, [string]$DriverVersion = '', $Said = $null, [scriptblock]$NotSigned = { param($p) Get-NotNvidiaSignedText $p }) {
    $file = Join-Path (Join-Path $Repo $dlss5Folder) $dlss5File
    $on = 'Turn on "DLSS 5 (your own file)" in Settings, then start the game.'
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        return @{ State = 'none'; Dot = 'none'; Value = 'No file (optional)'; Sub = "Needs your own $dlss5File, which does not come with this program. Click Use your own file, or put it in $dlss5Folder in this folder. RTX 50 cards so far." }
    }
    $why = & $NotSigned $file
    if ($why) {
        return @{ State = 'unsigned'; Dot = 'warn'; Value = 'File not signed by NVIDIA'; Sub = "The $dlss5File in $dlss5Folder is not used: it is not signed by NVIDIA or was changed ($why). Sorry, only NVIDIA's unchanged file works here." }
    }
    $least = if ($Said -and $Said.Least) { [string]$Said.Least } else { $dlss5Driver }
    $have = ConvertTo-NvidiaDriverVersion $DriverVersion
    $want = ConvertTo-NvidiaDriverVersion $least
    if ($have -and $want -and $have.Value -lt $want.Value) {
        return @{ State = 'driver'; Dot = 'warn'; Value = 'NVIDIA driver too old'; Sub = "File found, signed by NVIDIA. DLSS 5 needs driver $least or newer; this PC has $($have.Text)." }
    }
    $last = if ($Said) { [string]$Said.State } else { '' }
    if ($last -eq 'card') {
        return @{ State = 'card'; Dot = 'none'; Value = 'Card not supported yet'; Sub = "File found, signed by NVIDIA. At the last start it said that it does not support this card yet." }
    }
    if ($last -eq 'running') { return @{ State = 'running'; Dot = 'ok'; Value = 'Ran at the last start'; Sub = 'File found, signed by NVIDIA.' } }
    if ($last -eq 'stopped') {
        return @{ State = 'stopped'; Dot = 'warn'; Value = 'Turned itself off'; Sub = "At the last start it stopped, and the game showed its own picture: $($Said.Why)" }
    }
    return @{ State = 'file'; Dot = 'ok'; Value = 'File ready'; Sub = "Signed by NVIDIA. $on NVIDIA's file then says whether it supports this card (RTX 50 so far)." }
}

# Copies the player's file into its folder once it is found good. @{ Ok; Text }: Text is what the player reads.
function Import-Dlss5File([string]$Source, [string]$Repo, [scriptblock]$NotSigned = { param($p) Get-NotNvidiaSignedText $p }) {
    if (-not $Source -or -not (Test-Path -LiteralPath $Source -PathType Leaf)) { return @{ Ok = $false; Text = "There is no file $Source." } }
    if ([IO.Path]::GetFileName($Source) -ine $dlss5File) {
        return @{ Ok = $false; Text = "DLSS 5 needs the file called $dlss5File; this one is called $([IO.Path]::GetFileName($Source))." }
    }
    $why = & $NotSigned $Source
    if ($why) { return @{ Ok = $false; Text = "This $dlss5File is not signed by NVIDIA or was changed ($why). Sorry, only NVIDIA's unchanged file works here. Nothing was copied." } }
    $folder = Join-Path $Repo $dlss5Folder
    $to = Join-Path $folder $dlss5File
    $good = "$dlss5File is in $dlss5Folder and signed by NVIDIA. Turn on `"DLSS 5 (your own file)`" in Settings, then start the game."
    $part = "$to.part"
    # A copy keeps the mark "read only" of its source, and could then neither be written over nor taken away.
    $free = { param($p) try { if ([IO.File]::Exists($p)) { [IO.File]::SetAttributes($p, [IO.FileAttributes]::Normal) } } catch { } }
    try {
        [void][IO.Directory]::CreateDirectory($folder)
        & $free $part
        if ([IO.Path]::GetFullPath($Source) -ine [IO.Path]::GetFullPath($to)) {
            [IO.File]::Copy($Source, $part, $true)
            & $free $part
            Move-Item -LiteralPath $part -Destination $to -Force -ErrorAction Stop
        }
    } catch {
        & $free $part
        try { [IO.File]::Delete($part) } catch { }
        return @{ Ok = $false; Text = "The file could not be copied into ${dlss5Folder}: $($_.Exception.Message) If the game is running, close it first." }
    }
    return @{ Ok = $true; Text = $good }
}

# ---- AMDNR with a copy of the player's own (apps/xiaohu/src/amdnr.rs reads the same folder) ----
# It is not ours: we have no copy, name no place to get one and fetch nothing. Its files are only read here (their
# version names) and copied. Every text comes as a key of locales\*.json (launcher.amdnr.*) and what goes in its places.
$amdnrFile = 'OptiScaler.dll'
$amdnrFolder = 'amd-sdk\AMDNR'
$amdnrIni = 'OptiScaler.ini'
$amdnrRuntimes = @('MochizukiNrRuntime.dll', 'LmxxfNrRuntime.dll')
# Under these names a copy beside victory.exe is loaded by Windows itself, whatever is switched here.
$amdnrProxies = @('dxgi.dll', 'winmm.dll', 'version.dll', 'd3d12.dll', 'dbghelp.dll', 'wininet.dll', 'winhttp.dll')
$amdnrMostFiles = 3000
$amdnrMostMB = 3000

# The English words, where no locales\*.json can be read: those of locales\en.json.
$amdnrEnglish = @{
    ask = 'Remove the copy in {0}? The settings made in its own menu (OptiScaler.ini) go with it. Files elsewhere stay.'
    beside = 'A tool of this kind also lies beside victory.exe ({0}). Windows loads that one at every start, whatever is chosen here: take it out of that folder.'
    card = 'Not for this card'
    card_sub = 'AMDNR is made for AMD Radeon RX 6000, RX 7000 and RX 9000 cards and for newer Radeon chips in handhelds and laptops. This PC has: {0}.'
    copied = 'Copied into {0}. It stays off until you tick the box.'
    err_copy = 'That did not work: {0} If the game is running, close it first.'
    err_folder = 'The folder of this file holds other things too, or too much ({0}). Unpack your copy into a folder of its own and choose the file there. Nothing was copied.'
    err_name = 'Choose the file called OptiScaler.dll. This one is called {0}.'
    err_unknown = 'This OptiScaler.dll does not name itself as OptiScaler or AMDNR. Nothing was copied.'
    found = 'Found: {0}.'
    label = 'AMDNR (your own copy)'
    no_runtime = 'The files for its neural picture are missing (MochizukiNrRuntime.dll or LmxxfNrRuntime.dll). Unpack the runtime zip into the same folder and choose the copy again.'
    none = 'No copy (optional)'
    none_sub = 'Unpack your own copy into a folder of its own, together with its runtime files. Then choose OptiScaler.dll there.'
    not_ours = 'Not ours: made by others, its source is not published, at your own risk. Single player only. This program does not bring or download it.'
    on = 'On from the next start'
    open = 'Open folder'
    out = 'Left out at the last start'
    out_sub = 'The game said: {0}'
    pick = 'Choose your own copy...'
    ran = 'Loaded at the last start'
    ready = 'Copy found, switched off'
    remove = 'Remove from the slot'
    removed = 'The slot is empty. Your own files elsewhere were not touched.'
    saved = 'Saved. It counts from the next start of the game.'
    unknown = 'Not recognised'
    unknown_sub = 'The OptiScaler.dll in {0} does not name itself as OptiScaler or AMDNR and is not used. Choose another copy or remove it.'
    unlocker = 'MFG Unlocker is switched on too. The two never run together: MFG Unlocker stays out while this is on.'
    use = 'Use it from the next start'
}

# yes / no / unknown: whether it is made for the card of this name. The game asks again by the card's own number.
function Test-AmdnrCard([string]$GpuName) {
    $n = "$GpuName" -replace '\((TM|R)\)', ''
    if (-not $n.Trim()) { return 'unknown' }
    if ($n -notmatch 'Radeon|\bAMD\b') { return 'no' }
    if ($n -match '\bRX\s*(6[3-9]\d\d|7[4-9]\d\d|90\d\d)(?!\d)' -or $n -match '\bW[67]\d{3}(?!\d)' -or $n -match '\b(7[4-8]0M|8[2-9]0M|80[4-6]0S)\b') { return 'yes' }
    if ($n -match '\bRadeon\s+Graphics\s*$') { return 'unknown' }
    return 'no'
}

# Whether the file names itself as OptiScaler or AMDNR in its version words. Nothing of it runs.
function Test-AmdnrNamed([string]$Path) {
    try { $v = [Diagnostics.FileVersionInfo]::GetVersionInfo($Path) } catch { return $false }
    foreach ($w in $v.ProductName, $v.OriginalFilename, $v.InternalName, $v.FileDescription) {
        if ("$w".Trim() -match '^OptiScaler(\.dll)?$|^OptiScaler v\d|\bAMDNR\b') { return $true }
    }
    return $false
}

# What the last run's log says of it: loaded / ran / out (with Why); '' nothing.
function Read-AmdnrAnswer([string[]]$Lines) {
    $said = @{ State = ''; Why = '' }
    foreach ($l in $Lines) {
        if ($l -cnotmatch 'AMDNR: (.+)$') { continue }
        $t = $Matches[1]
        if ($t -match '^loaded ') { $said = @{ State = 'loaded'; Why = '' } }
        elseif ($t -match '^the start came through') { $said = @{ State = 'ran'; Why = '' } }
        elseif ($t -match '^not loaded: (.+)$') { $said = @{ State = 'out'; Why = $Matches[1].Trim() } }
    }
    return $said
}

# The launcher's row. State; Dot; Value and Subs (each @{ Key; Args }); On: switched on; Usable: the buttons work.
function Get-AmdnrState([string]$Repo, [string]$GpuName = '', [hashtable]$Settings = @{}, $Said = $null, [scriptblock]$Named = { param($p) Test-AmdnrNamed $p }) {
    $say = { param([string]$Key, [object[]]$With = @()) @{ Key = $Key; Args = @($With) } }
    $yes = '1', 'on', 'true', 'yes'
    $set = { param([string]$Name) foreach ($k in "XIAOHU_$Name", "VICTORY_$Name") { $v = "$($Settings[$k])".Trim(); if ($v) { return ($v -in $yes) } }; return $false }
    $on = [bool](& $set 'AMDNR')
    $folder = Join-Path $Repo $amdnrFolder
    $file = Join-Path $folder $amdnrFile
    $there = Test-Path -LiteralPath $file -PathType Leaf
    $r = @{ State = ''; Dot = 'none'; Value = $null; Subs = @(); On = $on; Usable = $true; HasCopy = $there; CanSwitch = $false }
    if ((Test-AmdnrCard $GpuName) -eq 'no') {
        $r.State = 'card'; $r.Usable = $false; $r.Value = & $say 'card'; $r.Subs = @((& $say 'card_sub' @($GpuName)))
        return $r
    }
    if (-not $there) {
        $r.State = 'none'; $r.Value = & $say 'none'; $r.Subs = @((& $say 'none_sub'))
    } elseif (-not (& $Named $file)) {
        $r.State = 'unknown'; $r.Dot = 'warn'; $r.Value = & $say 'unknown'; $r.Subs = @((& $say 'unknown_sub' @($amdnrFolder)))
    } else {
        $r.CanSwitch = $true
        $runtimes = @($amdnrRuntimes | Where-Object { Test-Path -LiteralPath (Join-Path $folder $_) -PathType Leaf })
        $names = @($amdnrFile) + @($amdnrIni | Where-Object { Test-Path -LiteralPath (Join-Path $folder $_) -PathType Leaf }) + $runtimes
        $subs = @((& $say 'found' @($names -join ', ')))
        if (-not $runtimes.Count) { $subs += & $say 'no_runtime' }
        $last = if ($Said) { [string]$Said.State } else { '' }
        if (-not $on) { $r.State = 'ready'; $r.Value = & $say 'ready' }
        elseif ($last -eq 'out') { $r.State = 'out'; $r.Dot = 'warn'; $r.Value = & $say 'out'; $subs += & $say 'out_sub' @([string]$Said.Why) }
        elseif ($last) { $r.State = 'ran'; $r.Dot = 'ok'; $r.Value = & $say 'ran' }
        else { $r.State = 'on'; $r.Dot = 'ok'; $r.Value = & $say 'on' }
        if ($on -and (& $set 'MFG_UNLOCKER')) { $subs += & $say 'unlocker' }
        $r.Subs = $subs
    }
    $bin = Join-Path $Repo 'target\release'
    $stray = @($amdnrProxies | Where-Object { $p = Join-Path $bin $_; (Test-Path -LiteralPath $p -PathType Leaf) -and (& $Named $p) })
    if ($stray.Count) { $r.Dot = 'warn'; $r.Subs = @($r.Subs) + (& $say 'beside' @($stray -join ', ')) }
    return $r
}

# The slot's own folder, never another: a link in its place would lead a copy or a removal elsewhere.
function Get-AmdnrSlot([string]$Repo) {
    $folder = [IO.Path]::GetFullPath((Join-Path $Repo $amdnrFolder))
    $i = Get-Item -LiteralPath $folder -Force -ErrorAction SilentlyContinue
    if ($i -and ($i.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "$folder is a link to another folder." }
    return $folder
}

# Takes everything out of a folder of ours; the marks "read only" would keep files there.
function Clear-AmdnrFolder([string]$Folder) {
    if (-not (Test-Path -LiteralPath $Folder)) { return }
    foreach ($f in @(Get-ChildItem -LiteralPath $Folder -Recurse -Force -File -ErrorAction SilentlyContinue)) { try { $f.Attributes = 'Normal' } catch { } }
    Remove-Item -LiteralPath $Folder -Recurse -Force -ErrorAction Stop
}

# Copies the folder of the OptiScaler.dll the player picked into the slot, once it is found to be such a copy and
# nothing else. @{ Ok; Key; Args }. The settings the player made in its own menu (OptiScaler.ini) stay.
function Import-AmdnrCopy([string]$Source, [string]$Repo, [scriptblock]$Named = { param($p) Test-AmdnrNamed $p }) {
    $no = { param([string]$Key, [object[]]$With = @()) @{ Ok = $false; Key = $Key; Args = @($With) } }
    if (-not $Source -or -not (Test-Path -LiteralPath $Source -PathType Leaf) -or [IO.Path]::GetFileName($Source) -ine $amdnrFile) {
        return (& $no 'err_name' @([IO.Path]::GetFileName("$Source")))
    }
    if (-not (& $Named $Source)) { return (& $no 'err_unknown') }
    $part = ''; $old = ''
    try {
        $slot = Get-AmdnrSlot $Repo
        $from = [IO.Path]::GetFullPath((Split-Path $Source -Parent)).TrimEnd('\')
        if ($from -ieq $slot) { return @{ Ok = $true; Key = 'copied'; Args = @($amdnrFolder) } }
        if ("$slot\".StartsWith("$from\", [StringComparison]::OrdinalIgnoreCase)) { return (& $no 'err_folder' @([IO.Path]::GetFileName($from))) }
        # A folder with programs of its own is a game's or the downloads, not an unpacked copy.
        $other = @(Get-ChildItem -LiteralPath $from -Filter '*.exe' -File -Force | Where-Object { $_.Name -notmatch '^(AMDNR|NativeNr|OptiScaler)' } | Select-Object -First 1)
        if ($other.Count) { return (& $no 'err_folder' @($other[0].Name)) }
        # By hand, not by -Recurse: links are left out, and a large tree is given up early.
        $files = New-Object System.Collections.ArrayList; $bytes = [int64]0
        $todo = New-Object System.Collections.Queue; $todo.Enqueue($from)
        while ($todo.Count) {
            foreach ($i in @(Get-ChildItem -LiteralPath $todo.Dequeue() -Force)) {
                if ($i.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
                if ($i.PSIsContainer) { $todo.Enqueue($i.FullName); continue }
                # Programs and scripts are not needed beside a game and are not taken along.
                if ($i.Extension -in '.exe', '.cmd', '.bat', '.ps1', '.vbs', '.js', '.msi', '.reg', '.lnk', '.sh', '.zip', '.7z', '.rar') { continue }
                [void]$files.Add($i.FullName); $bytes += $i.Length
                if ($files.Count -gt $amdnrMostFiles -or $bytes -gt ([int64]$amdnrMostMB * 1MB)) { return (& $no 'err_folder' @([IO.Path]::GetFileName($from))) }
            }
        }
        $part = "$slot.part"; $old = "$slot.old"
        Clear-AmdnrFolder $part
        foreach ($f in $files) {
            $to = Join-Path $part $f.Substring($from.Length + 1)
            [void][IO.Directory]::CreateDirectory((Split-Path $to -Parent))
            [IO.File]::Copy($f, $to, $true)
            [IO.File]::SetAttributes($to, [IO.FileAttributes]::Normal)
        }
        $mine = Join-Path $slot $amdnrIni
        if (Test-Path -LiteralPath $mine -PathType Leaf) { [IO.File]::Copy($mine, (Join-Path $part $amdnrIni), $true) }
        # The old copy goes only once the new one is whole; in use, the move fails and it stays.
        Clear-AmdnrFolder $old
        if (Test-Path -LiteralPath $slot) { [IO.Directory]::Move($slot, $old) }
        try { [IO.Directory]::Move($part, $slot) }
        catch { if (Test-Path -LiteralPath $old) { [IO.Directory]::Move($old, $slot) }; throw }
        try { Clear-AmdnrFolder $old } catch { }
        return @{ Ok = $true; Key = 'copied'; Args = @($amdnrFolder) }
    } catch {
        if ($part) { try { Clear-AmdnrFolder $part } catch { } }
        return (& $no 'err_copy' @($_.Exception.Message))
    }
}

# Empties the slot, and nothing else.
function Remove-AmdnrCopy([string]$Repo) {
    try {
        $slot = Get-AmdnrSlot $Repo
        $old = "$slot.old"
        Clear-AmdnrFolder $old
        # Moved first: with the game running the move fails, and nothing is half gone.
        if (Test-Path -LiteralPath $slot) { [IO.Directory]::Move($slot, $old); Clear-AmdnrFolder $old }
        return @{ Ok = $true; Key = 'removed'; Args = @() }
    } catch { return @{ Ok = $false; Key = 'err_copy'; Args = @($_.Exception.Message) } }
}

# Resolves the "Let the game fill the screen (recommended)" choice (default: on/$true).
# Returns $false only for explicit off values ('0', 'off', 'false', 'no'); empty/unknown defaults to $true.
function Resolve-FlipCoverChoice([string]$Raw) {
    $t = "$Raw".Trim().ToLowerInvariant()
    if ($t -in @('0', 'off', 'false', 'no')) { return $false }
    return $true
}

# Human-readable status line for `play-gta6-framegen.ps1 -Check` describing the effective XIAOHU_FLIP_COVER choice.
function Format-FlipCoverStatus([string]$EnvVal) {
    $raw = "$EnvVal".Trim()
    if (-not $raw) {
        return 'auto (the game may fill the screen by itself; recommended)'
    }
    if (-not (Resolve-FlipCoverChoice $raw)) {
        return "off (XIAOHU_FLIP_COVER=$raw; regular window)"
    }
    return "on (XIAOHU_FLIP_COVER=$raw)"
}

# Below this much of the card's own memory (MB) the card is in the 6 GB tier (<= ~6.8 GiB, e.g. RTX 4050/3060/2060 6 GB, GTX 1660).
$card6BelowMB = 7000
# Below this much the card is in the 4 GB tier: under what the game needs with everything off.
$card4BelowMB = 5000
# Below this much it is a processor's graphics, which take the rest from the PC's memory (cards the game starts on begin at 4 GB).
$cardOwnBelowMB = 3000
# Below this much of the card's own memory (MB) the 8 GB profile is on (play-foxhound.ps1's $card8On). The same limit
# is CARD8_BELOW_MB in apps\victory\src\play.rs (a test there reads this file).
$card8BelowMB = 10000
# Below this much physical RAM (MB, 20 GiB) automatic 16 GB RAM savings turn on (play-foxhound.ps1's $ram16Auto).
# The same limit is RAM16_BELOW_MB in apps\victory\src\play.rs (a test there reads this file).
$ram16BelowMB = 20480
# Minimum recommended Windows total commit limit (GB) on 16 GB PCs (<= 20 GB RAM).
$checkRam16CommitGB = 36
# Windows sees a little less RAM than is installed (32 GB installed shows as 30-32 GB): under 30 GB seen is under 32
# GB installed.
$checkRamMB = 30720
# RAM and page file together (the commit limit), warned under this: measured on a 32 GB PC, the game alone commits
# about 27-28 GB at a load (30 at most) and the whole system 47.5 GB (median) to 54.2 GB.
$checkCommitGB = 60
$checkCommitMB = $checkCommitGB * 1024
# Free space wanted on the page file's drive (it may need to grow) and on %LOCALAPPDATA%'s drive (shader and
# pipeline caches, saves, logs).
$checkFreeMB = 10240
# Shown when this PC has no pipeline library yet (the first start, or the cache folder emptied); kept here only. The
# times are from the new-user runs on a 32 GB PC with an RTX 4070.
$coldStartLine = 'First start on this PC: the first load takes longer (here it took about 2 minutes to the world, with one pause of up to a minute while shaders and pipelines are made). Later starts are faster; brief pauses can still come the first time you see new places.'
# Minimum NVIDIA driver version (dotted NVIDIA numbering).
# 8 Dec 2026: flickering textures on Windows 10 with 610.88, cured by a driver update.
$nvidiaMinDriverVersion = '621.47'
# Official NVIDIA driver download page (opened only on click in the launcher; printed in the console path).
$nvidiaDriverDownloadUrl = 'https://www.nvidia.com/Download/index.aspx'

# Friendly commit-headroom advisory for 16 GB PCs (total physical RAM <= 20 GB) whose Windows total commit limit
# (RAM + page file, TotalVirtualMemorySize) is below 36 GB.
function Get-Ram16CommitAdvisory([double]$TotalRamGB, [double]$CommitLimitGB) {
    if ($TotalRamGB -le 0 -or $TotalRamGB -gt 20) { return '' }
    if ($CommitLimitGB -le 0 -or $CommitLimitGB -ge $checkRam16CommitGB) { return '' }
    $ramText = $TotalRamGB.ToString('0.#', [Globalization.CultureInfo]::InvariantCulture)
    $commitText = $CommitLimitGB.ToString('0.#', [Globalization.CultureInfo]::InvariantCulture)
    return "16 GB RAM commit headroom: Windows sees $ramText GB RAM with a $commitText GB total commit limit (under $checkRam16CommitGB GB). Set a 24-32 GB page file on an SSD and close browsers or background apps before starting to avoid out-of-memory crashes."
}

# The game's folder once a script has found it, for Get-GameVolumeCache: known in this whole process (the window reads the
# PC in runspaces of its own), and to no program started from it.
function Set-FoundGameDir([string]$Dir) { if ($Dir) { [AppDomain]::CurrentDomain.SetData('XiaohuGameDir', $Dir) } }

# XIAOHU_CACHE_ON_GAME_VOLUME=1 (off by default): the folder <game>.xiaohu-cache beside the game in place of $UserCache, as
# resolve_default_cache_dir in crates\xiaohu-core\src\config.rs has it. victory.exe cannot choose it by itself after a start
# from here: it is given its folder by name. A cache there already is never left behind, moved or deleted: with anything in
# $UserCache the game stays there. Also where the game's folder is not known, or nothing can be written beside it.
# Note: why it stays, for the player ('' with the switch off).
function Get-GameVolumeCache([string]$UserCache, [string]$Repo, $Menu = $null) {
    $stay = @{ Path = $UserCache; Note = '' }
    if (-not $UserCache -or (Get-NamedLine 'CACHE_ON_GAME_VOLUME' $Menu) -notin '1', 'on', 'true', 'yes') { return $stay }
    $say = "XIAOHU_CACHE_ON_GAME_VOLUME: the shader cache stays in $UserCache"
    try {
        $txt = if ($Repo) { Join-Path $Repo 'game_dir.txt' } else { '' }
        $first = if ($txt -and [IO.File]::Exists($txt)) { @([IO.File]::ReadAllLines($txt))[0] } else { '' }
        $game = ''
        foreach ($d in [string][AppDomain]::CurrentDomain.GetData('XiaohuGameDir'), (Get-NamedLine 'GAME_DIR' $Menu), $first) {
            $d = "$d".Trim().Trim('"').TrimEnd('\')
            if ($d -match '^([A-Za-z]:|\\)\\' -and [IO.File]::Exists("$d\game_scarlett_master.exe")) { $game = $d; break }
        }
        if (-not $game) { $stay.Note = "$say, as the game's folder is not known yet."; return $stay }
        # A link to the game's folder: beside the folder itself, on its drive.
        for ($i = 0; $i -lt 8 -and ([IO.File]::GetAttributes($game) -band [IO.FileAttributes]::ReparsePoint); $i++) {
            $to = "$(@((Get-Item -LiteralPath $game -Force -ErrorAction Stop).Target)[0])"
            if (-not $to) { break }
            if (-not [IO.Path]::IsPathRooted($to)) { $to = [IO.Path]::Combine([IO.Path]::GetDirectoryName($game), $to) }
            $to = [IO.Path]::GetFullPath($to).TrimEnd('\')
            if (-not [IO.Directory]::Exists($to)) { break }
            $game = $to
        }
        $cache = "$game.xiaohu-cache"
        # As holds_existing_cache: a file in it, or a folder in it that is not empty.
        $used = {
            param($dir)
            if (-not [IO.Directory]::Exists($dir)) { return $false }
            foreach ($f in [IO.Directory]::EnumerateFiles($dir)) { return $true }
            foreach ($d in [IO.Directory]::EnumerateDirectories($dir)) { foreach ($e in [IO.Directory]::EnumerateFileSystemEntries($d)) { return $true } }
            return $false
        }
        if (& $used (ConvertTo-LongPath $UserCache)) {
            $stay.Note = "$say, where there are shaders already."
            if (-not (& $used (ConvertTo-LongPath $cache))) { $stay.Note += " To move them, close the game and the launcher, then move that folder to $cache" }
            return $stay
        }
        if (-not [IO.Path]::GetDirectoryName($game)) { $stay.Note = "$say, as the game lies in the root of a drive."; return $stay }
        for ($up = $cache; $up; $up = [IO.Path]::GetDirectoryName($up)) {
            foreach ($m in '.xiaohu-root', '.victory-root') {
                if ([IO.File]::Exists([IO.Path]::Combine($up, $m))) { $stay.Note = "$say, as the game lies inside this program's folder."; return $stay }
            }
        }
        $at = ConvertTo-LongPath $cache
        $there = [IO.Directory]::Exists($at)
        try {
            [void][IO.Directory]::CreateDirectory($at)
            $probe = "$at\.write-test-$([guid]::NewGuid().ToString('N'))"
            [IO.File]::Open($probe, [IO.FileMode]::CreateNew).Dispose()
            [IO.File]::Delete($probe)
        } finally {
            # Only the empty folder just made: this Delete takes none with something in it.
            if (-not $there) { try { [IO.Directory]::Delete($at) } catch { } }
        }
        return @{ Path = $cache; Note = '' }
    } catch {
        $stay.Note = "$say, as it could not be put beside the game: $($_.Exception.GetBaseException().Message)"
        return $stay
    }
}

# The folder the game keeps its caches in, as crates\victory-core\src\config.rs finds it: $Named (VICTORY_CACHE_DIR as
# this start sets it), else cache_dir in the config file (VICTORY_CONFIG, else victory.toml in $Repo), else cache in the
# program's folder (Resolve-AppHome, with victory-settings.txt as $Menu) or beside the game (Get-GameVolumeCache). A
# relative path is taken from $Repo, the folder the game is started in. '' where none can be made out.
function Get-CacheDir([string]$Named, [string]$Repo, $Menu = $null) {
    $full = { param($p) if ([IO.Path]::IsPathRooted($p) -or -not $Repo) { $p } else { [IO.Path]::GetFullPath((Join-Path $Repo $p)) } }
    try {
        if ("$Named".Trim()) { return & $full "$Named".Trim() }
        if ($env:XIAOHU_CACHE_DIR -and "$($env:XIAOHU_CACHE_DIR)".Trim()) { return & $full "$($env:XIAOHU_CACHE_DIR)".Trim() }
        $toml = if ($env:VICTORY_CONFIG) { & $full $env:VICTORY_CONFIG } elseif ($Repo) { Join-Path $Repo 'victory.toml' } else { '' }
        if ($toml -and (Test-Path -LiteralPath $toml)) {
            foreach ($line in [IO.File]::ReadAllLines($toml)) {
                if ($line -match "^\s*cache_dir\s*=\s*['""]([^'""]+)['""]") { return & $full $Matches[1] }
            }
        }
        $appHome = (Resolve-AppHome $Menu $Repo).Path
        if ($appHome) { return (Get-GameVolumeCache (Join-Path $appHome 'cache') $Repo $Menu).Path }
    }
    catch { }
    return ''
}

# The folder the game keeps its saves in when the launcher starts it, as play-foxhound.ps1 hands it on: XIAOHU_DATA_DIR,
# then VICTORY_DATA_DIR, each from victory-settings.txt ($Menu) before this window; else data in the program's folder
# (Resolve-AppHome). A relative path is taken from $Repo, the folder the game is started in. '' where none can be made out.
function Get-GameDataDir($Menu, [string]$Repo) {
    $clean = { param($v) "$v".Trim().Trim('"').Trim() }
    $named = {
        param($key)
        $v = if ($Menu -and $Menu.Contains($key)) { & $clean $Menu[$key] } else { '' }
        if ($v) { $v } else { & $clean ([Environment]::GetEnvironmentVariable($key)) }
    }
    try {
        $dir = & $named 'XIAOHU_DATA_DIR'
        if (-not $dir) { $dir = & $named 'VICTORY_DATA_DIR' }
        if (-not $dir) {
            $appHome = (Resolve-AppHome $Menu $Repo).Path
            if (-not $appHome) { return '' }
            $dir = [IO.Path]::Combine($appHome, 'data')
        }
        return (Resolve-NamedFolder $dir $Repo).Path
    }
    catch { return '' }
}

# nvidia-smi's memory.total in MB, only where it answers with one card within 3 s (a stuck driver must not hold the
# start); else 0.
function Get-SmiMB {
    try {
        $smi = Get-Command nvidia-smi -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $smi) { return [int64]0 }
        $info = [Diagnostics.ProcessStartInfo]::new($smi.Source, '--query-gpu=memory.total --format=csv,noheader,nounits')
        $info.UseShellExecute = $false; $info.RedirectStandardOutput = $true; $info.RedirectStandardError = $true; $info.CreateNoWindow = $true
        $p = [Diagnostics.Process]::Start($info)
        $out = $p.StandardOutput.ReadToEndAsync()
        if (-not $p.WaitForExit(3000)) { try { $p.Kill() } catch { }; return [int64]0 }
        $lines = @($out.Result -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        if ($lines.Count -eq 1 -and $lines[0] -match '^\d+$') { return [int64]$lines[0] }
    }
    catch { }
    return [int64]0
}
# Virtual or software display adapters that must not beat a real graphics card unless explicitly named.
function Test-VirtualCard([string]$Name) {
    if (-not $Name) { return $false }
    return $Name -match 'Microsoft Basic (?:Display|Render)|Virtual Display|Parsec|Citrix|VMware|Remote Display|IddSample|RDPDD|(?:Meta|Oculus) Virtual'
}

# Integrated GPUs (AMD Ryzen iGPU, Intel UHD/Iris/Arc iGPU) that must yield to a discrete GPU on hybrid laptops
# and desktops unless VICTORY_ADAPTER explicitly selects them (or no discrete GPU is present).
function Test-IntegratedCard([string]$Name) {
    if (-not $Name) { return $false }
    if (Test-VirtualCard $Name) { return $true }
    if ($Name -match 'NVIDIA|GeForce|Quadro|TITAN|Tesla|Radeon(?:\(TM\))?\s+(?:RX|PRO|VII|R[579]\b|Instinct)|\bArc(?:\(TM\))?\s+(?:Pro\b|Mobile\b|[AB]\d{2,3}M?\b)') { return $false }
    return ($Name -match '^AMD\s+Radeon(?:\(TM\))?\s+Graphics\b') -or
        ($Name -match 'Radeon(?:\(TM\))?\s+(?:\d{3}M|80[56]0S|Vega\s*\d+\s*Graphics|R[234567]\s+Graphics)\b') -or
        ($Name -match 'Intel(?:\(R\))?\s+(?:(?:UHD|HD)\s+Graphics\b|Iris(?:\(R\))?(?:\s+(?:Plus|Pro|Xe))?\s+Graphics\b|Graphics\b)') -or
        ($Name -match 'Intel(?:\(R\))?\s+Arc(?:\(TM\))?\s+(?:Graphics\b|1[34]0[VT]\b)')
}

# Pure, atomic selection of one GPU record (Name, DedicatedMB, DriverVersion, HasMonitor, IsIntegrated) from a list
# of adapter candidates. Guarantees Name, VRAM, and DriverVersion always come from the SAME adapter:
# 1. VICTORY_ADAPTER ($Named) substring match wins across all adapters.
# 2. Discrete GPUs strictly beat integrated GPUs even when an iGPU has >=2 GB BIOS UMA and the laptop display on it.
# 3. Among multiple discrete GPUs, the first with >=2 GB (or capped -1) and a monitor attached wins (desktop dual-dGPU).
# 4. Otherwise the adapter with the most dedicated VRAM wins (capped 32-bit DWORD -1 ranks as >=4096 MB, never below an iGPU).
function Select-BestCard($Candidates, [string]$Named = '', [int64]$SmiMB = 0) {
    $norm = @()
    $idx = 0
    foreach ($c in @($Candidates)) {
        if ($null -eq $c) { continue }
        $n = "$($c.Name)".Trim()
        if (-not $n) { continue }
        $mb = if ($null -ne $c.DedicatedMB) { [int64]$c.DedicatedMB } else { [int64]0 }
        $drv = if ($null -ne $c.DriverVersion) { "$($c.DriverVersion)".Trim() } else { '' }
        $mon = [bool]$c.HasMonitor
        $norm += [pscustomobject]@{ Name = $n; DedicatedMB = $mb; DriverVersion = $drv; HasMonitor = $mon; Index = $idx }
        $idx++
    }
    if ($norm.Count -eq 0) { return $null }
    if ($SmiMB -gt 0) {
        $nv = @($norm | Where-Object { $_.Name -match 'NVIDIA|GeForce|Quadro|RTX|TITAN' })
        if ($nv.Count -eq 1 -and $nv[0].DedicatedMB -le 0) { $nv[0].DedicatedMB = $SmiMB }
    }
    $Named = "$Named".Trim()
    $win = $null
    if ($Named) {
        $win = $norm | Where-Object { $_.Name -like "*$Named*" } | Select-Object -First 1
    }
    if (-not $win) {
        $hw = @($norm | Where-Object { -not (Test-VirtualCard $_.Name) })
        if ($hw.Count -eq 0) { $hw = $norm }
        $discrete = @($hw | Where-Object {
            (-not (Test-IntegratedCard $_.Name)) -and
            ($_.DedicatedMB -ge 2048 -or $_.DedicatedMB -eq -1 -or $_.Name -match 'NVIDIA|GeForce|Quadro|TITAN|Radeon(?:\(TM\))?\s+(?:RX|PRO|VII)|\bArc(?:\(TM\))?\s+(?:Pro\b|Mobile\b|[AB]\d{2,3}M?\b)')
        })
        $pool = if ($discrete.Count -gt 0) { $discrete } else { $hw }
        if ($pool.Count -gt 1) {
            $win = $pool | Where-Object { ($_.DedicatedMB -ge 2048 -or $_.DedicatedMB -eq -1) -and $_.HasMonitor } | Select-Object -First 1
        }
        if (-not $win) {
            $win = $pool | Sort-Object `
                @{ Expression = { if ($_.DedicatedMB -gt 0) { $_.DedicatedMB } elseif ($_.DedicatedMB -eq -1) { [int64]4096 } else { [int64]0 } }; Descending = $true },
                @{ Expression = { if ($_.Name -match 'NVIDIA|GeForce|Quadro|RTX|TITAN') { 1 } else { 0 } }; Descending = $true },
                @{ Expression = { if ($_.HasMonitor) { 1 } else { 0 } }; Descending = $true },
                @{ Expression = { $_.Index }; Descending = $false } | Select-Object -First 1
        }
    }
    if (-not $win) { return $null }
    return [pscustomobject]@{
        Name = [string]$win.Name
        DedicatedMB = if ($win.DedicatedMB -gt 0) { [int64]$win.DedicatedMB } else { [int64]0 }
        DriverVersion = [string]$win.DriverVersion
        HasMonitor = [bool]$win.HasMonitor
        # Where the screen hangs when it does not hang on this card (a laptop's processor graphics): Windows then
        # copies every shown picture over the bus.
        ScreenOn = if ($win.HasMonitor) { '' } else {
            [string](@($norm | Where-Object { $_.HasMonitor -and $_.Index -ne $win.Index -and -not (Test-VirtualCard $_.Name) } | Select-Object -First 1).Name)
        }
        IsIntegrated = [bool](Test-IntegratedCard $win.Name)
    }
}

# Parses XIAOHU_SIMULATE_VRAM_MB / VICTORY_SIMULATE_VRAM_MB (1024..=1048576 MiB; 0/off/default -> 0).
function Get-SimulatedVramMB([string]$Raw = '') {
    $v = if ($Raw) { $Raw }
         elseif ($env:XIAOHU_SIMULATE_VRAM_MB) { $env:XIAOHU_SIMULATE_VRAM_MB }
         elseif ($env:VICTORY_SIMULATE_VRAM_MB) { $env:VICTORY_SIMULATE_VRAM_MB }
         else { '' }
    $v = "$v".Trim()
    if (-not $v -or $v -in '0', 'off', 'false', 'no', 'default') { return [int64]0 }
    $n = [int64]0
    if ([int64]::TryParse($v, [ref]$n) -and $n -ge 1024 -and $n -le 1048576) { return $n }
    return [int64]0
}

# Caps a real dedicated-VRAM MiB reading by a simulated card ceiling (only lowers positive values).
function Get-EffectiveCardMB([int64]$RealMB, [int64]$SimMB) {
    if ($SimMB -gt 0 -and $RealMB -gt 0 -and $SimMB -lt $RealMB) { return $SimMB }
    return $RealMB
}

# What This PC says where the screen hangs on other graphics than the card the game draws with ($ScreenOn, Get-SelectedCard's). Warn: it can be
# mended with the cable. A laptop is made so, and is only told. $null where there is nothing to say.
function Get-ScreenOnNote([string]$ScreenOn, [string]$Card, [string]$Language = '') {
    if (-not $ScreenOn -or -not $Card) { return $null }
    $text = (Get-LauncherText 'launcher.native.screen_other' 'Your screen is connected to {0}, but the game runs on {1}. Windows then copies every picture over, which can make the game less smooth. Best: plug the screen into the graphics card. On a laptop, look for a setting that switches the screen to the graphics card (MUX).' @($ScreenOn, $Card) $Language).TrimEnd('.')
    return @{ Warn = $Card -notmatch '\b(?:Laptop|Mobile|Max-Q)\b|\bRX\s*\d{4}(?:M|S)\b'; Text = $text }
}

# Atomically resolves (Name, DedicatedMB, DriverVersion, HasMonitor, IsIntegrated) for the single card the game
# will run on. Reads the display adapter registry keys and Win32_VideoController once so callers never mix one
# adapter's name/driver with another adapter's VRAM on hybrid iGPU + dGPU systems.
function Get-SelectedCard([string]$Named = '') {
    try {
        $own = @{}
        $regVer = @{}
        $class = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
        foreach ($key in Get-ChildItem $class -ErrorAction SilentlyContinue) {
            if ($key.PSChildName -notmatch '^\d{4}$') { continue }
            $p = Get-ItemProperty $key.PSPath -ErrorAction SilentlyContinue
            if (-not $p -or -not $p.DriverDesc) { continue }
            $desc = "$($p.DriverDesc)".Trim()
            if ($p.DriverVersion -and -not $regVer.ContainsKey($desc)) { $regVer[$desc] = "$($p.DriverVersion)".Trim() }
            $v = $p.'HardwareInformation.qwMemorySize'
            $capped = $null -eq $v
            if ($capped) { $v = $p.'HardwareInformation.MemorySize' }
            if ($null -eq $v) { continue }   # no memory written at all (a virtual display): not a card
            $bytes = [uint64]0
            if ($v -is [byte[]]) {
                if ($v.Length -ge 8) { $bytes = [BitConverter]::ToUInt64($v, 0) } elseif ($v.Length -ge 4) { $bytes = [BitConverter]::ToUInt32($v, 0) }
            }
            elseif ($v -is [int]) { $bytes = [BitConverter]::ToUInt32([BitConverter]::GetBytes($v), 0) }
            else { $bytes = [uint64]$v }
            $mb = [int64][math]::Floor($bytes / 1MB)
            if ($mb -le 0 -or ($capped -and $mb -ge 4095)) { $mb = [int64]-1 }
            # A name met twice (two of the same card, or an old key left behind): its larger memory.
            if (-not $own.ContainsKey($desc) -or $mb -gt $own[$desc]) { $own[$desc] = $mb }
        }
        # Only cards present now (old drivers' keys stay in the registry).
        $vc = @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 3 -ErrorAction SilentlyContinue)
        $candidates = @()
        foreach ($c in $vc) {
            $n = "$($c.Name)".Trim()
            if (-not $n) { continue }
            $mb = [int64]0
            if ($own.ContainsKey($n)) { $mb = $own[$n] }
            elseif ($c.AdapterRAM -and [uint64]$c.AdapterRAM -gt 0) {
                $rMb = [int64][math]::Floor([uint64]$c.AdapterRAM / 1MB)
                $mb = if ($rMb -ge 4095) { [int64]-1 } else { $rMb }
            }
            $drv = if ("$($c.DriverVersion)".Trim()) { "$($c.DriverVersion)".Trim() } elseif ($regVer.ContainsKey($n)) { $regVer[$n] } else { '' }
            $mon = [bool]($c.CurrentHorizontalResolution -and [int]$c.CurrentHorizontalResolution -gt 0)
            $candidates += [pscustomobject]@{ Name = $n; DedicatedMB = $mb; DriverVersion = $drv; HasMonitor = $mon }
        }
        $needSmi = ($candidates.Count -eq 0) -or (@($candidates | Where-Object { $_.Name -match 'NVIDIA|GeForce|Quadro|RTX|TITAN' -and $_.DedicatedMB -le 0 }).Count -gt 0)
        $smi = if ($needSmi) { Get-SmiMB } else { [int64]0 }
        $simMB = Get-SimulatedVramMB
        $selected = Select-BestCard $candidates $Named $smi
        if ($selected) {
            if ($simMB -gt 0 -and $selected.DedicatedMB -gt 0) {
                $selected.DedicatedMB = Get-EffectiveCardMB $selected.DedicatedMB $simMB
            }
            return $selected
        }
        if ($smi -gt 0) {
            return [pscustomobject]@{ Name = ''; DedicatedMB = (Get-EffectiveCardMB $smi $simMB); DriverVersion = ''; HasMonitor = $false; IsIntegrated = $false }
        }
    }
    catch { }
    return $null
}

# The card's PCI Express link as Windows tells it: lanes in use, lanes and speed (1 to 6, the PCIe generation) the card
# can do; 0 where not told. The speed in use is not read: an idle card lowers it.
function Get-CardLink([string]$Name) {
    $r = @{ Lanes = 0; MaxLanes = 0; MaxGen = 0 }
    try {
        if (-not $Name -or -not (Get-Command Get-PnpDeviceProperty -ErrorAction SilentlyContinue)) { return $r }
        $ids = @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 3 -ErrorAction SilentlyContinue |
            Where-Object { "$($_.Name)".Trim() -eq $Name -and "$($_.PNPDeviceID)" -like 'PCI\*' } | ForEach-Object { $_.PNPDeviceID })
        if ($ids.Count -ne 1) { return $r }
        $keys = 'DEVPKEY_PciDevice_CurrentLinkWidth', 'DEVPKEY_PciDevice_MaxLinkWidth', 'DEVPKEY_PciDevice_MaxLinkSpeed'
        foreach ($p in @(Get-PnpDeviceProperty -InstanceId $ids[0] -KeyName $keys -ErrorAction SilentlyContinue)) {
            if ("$($p.Data)" -notmatch '^\d{1,2}$') { continue }
            switch ("$($p.KeyName)") {
                'DEVPKEY_PciDevice_CurrentLinkWidth' { $r.Lanes = [int]$p.Data }
                'DEVPKEY_PciDevice_MaxLinkWidth' { $r.MaxLanes = [int]$p.Data }
                'DEVPKEY_PciDevice_MaxLinkSpeed' { $r.MaxGen = [int]$p.Data }
            }
        }
    }
    catch { }
    # An Arc card says one lane of the first generation of itself, whatever it has: its real link is that of the bridge
    # above it (Intel, article 000094587). So nothing is known here.
    if ($Name -match 'Intel' -and $r.MaxLanes -le 1 -and $r.MaxGen -le 1) { return @{ Lanes = 0; MaxLanes = 0; MaxGen = 0 } }
    return $r
}

# That link in words: Short for the card's line, Advice only where the game's traffic (5.4 GB a second into the card at
# 45 frames, measured on an RTX 4070) comes near what the lanes in use can carry at the card's best speed.
function Format-CardLink($Link) {
    $out = @{ Short = ''; Advice = '' }
    if (-not $Link -or [int]$Link.Lanes -le 0) { return $out }
    $lanes = [int]$Link.Lanes
    $out.Short = "PCIe x$lanes$(if ([int]$Link.MaxLanes -gt $lanes) { " (the card can x$([int]$Link.MaxLanes))" })"
    $perLane = @{ 1 = 0.25; 2 = 0.5; 3 = 0.985; 4 = 1.97; 5 = 3.94; 6 = 7.56 }[[int]$Link.MaxGen]
    if ($perLane -and ($lanes * $perLane) -lt 8.0) {
        $most = ($lanes * $perLane).ToString('0.#', [Globalization.CultureInfo]::InvariantCulture)
        $out.Advice = "the graphics card has $lanes lanes to the processor, $most GB a second at best; the game sends it about 5 GB a second, so this can cost frames. On a desktop PC use the slot nearest the processor and check that the card sits firmly; on a laptop or an external card nothing can be changed."
    }
    return $out
}

# The card's own memory in MB (or its name with -NameOnly), or 0 / '' where it cannot be read.
# Delegates to Get-SelectedCard so -NameOnly and VRAM always refer to the exact same adapter.
function Get-CardOwnMB([string]$Named, [switch]$NameOnly) {
    try {
        $card = Get-SelectedCard $Named
        if ($NameOnly) {
            if ($card -and $card.Name) { return [string]$card.Name }
            return ''
        }
        if ($card -and $card.DedicatedMB -gt 0) { return [int64]$card.DedicatedMB }
    }
    catch { }
    if ($NameOnly) { return '' }
    return [int64]0
}

# Cards whose Direct3D 12 driver has no mesh shaders, by known family names only (an unknown
# name gets no advice). Most of the title's world is drawn with mesh shaders, and the engine
# drops those draws there. GeForce GTX 16 and RTX, Radeon RX 6000 and Arc cards have them.
function Test-CardWithoutMeshShaders([string]$Name) {
    return [bool]($Name -match '\bGeForce\s+GTX\s*(?:10\d{2}|[4-9]\d{2})M?\b' -or
        $Name -match '\bGeForce\s+GT\s+\d' -or
        $Name -match '\bRadeon(?:\s*\(TM\))?\s+RX\s*(?:[45]\d{2}|5[3-7]\d{2}[MS]?|Vega)\b' -or
        $Name -match '\bIntel(?:\(R\))?\s+(?:UHD|HD)\s+Graphics\b')
}

function Get-NoMeshShaderAdvice([string]$Name) {
    if (-not (Test-CardWithoutMeshShaders $Name)) { return }
    return 'this card has no mesh shaders, which draw most of the world: buildings, ground and plants stay invisible. The game needs a GeForce GTX 16 or RTX, a Radeon RX 6000, an Intel Arc or a newer card'
}

# DLSS availability is independent of hardware RT. Match known model families only.
function Get-NoRtCardAdvice([string]$Name) {
    if ($env:XIAOHU_NO_RT_CARD_ADVICE -ne '1') { return }
    if ($Name -match '\bGeForce\s+GTX\s*\d' -or
        $Name -match '\bGeForce\s+GT\s+\d' -or
        $Name -match '\bRadeon(?:\s*\(TM\))?\s+RX\s*(?:[45]\d{2}|5\d{3}|Vega)\b' -or
        $Name -match '\bIntel(?:\(R\))?\s+(?:UHD|HD)\s+Graphics\b') {
        if (-not (Test-Path -LiteralPath (Join-Path $PSScriptRoot '..\Raise-GPU-Timeout.cmd') -PathType Leaf)) {
            return 'Hardware ray tracing defaults to Off on this card.'
        }
        return 'Hardware ray tracing defaults to Off on this card. If Windows reports device removed (0x887A0005), Raise-GPU-Timeout.cmd can show and optionally raise the GPU timeout (TdrDelay).'
    }
}

# Select only existing presets, based on dedicated VRAM and physical cores.
function Get-AutoProfileCores {
    try {
        $packages = Get-CimInstance Win32_Processor -Property NumberOfCores -OperationTimeoutSec 3 -ErrorAction Stop
        return [int](($packages | Measure-Object NumberOfCores -Sum).Sum)
    } catch { return 0 }
}

function Get-AutoProfileMode([int64]$RamMB, [string]$GpuName, [int64]$CardMB, [int]$PhysicalCores) {
    if ($RamMB -gt 0 -and $RamMB -lt $ram16BelowMB) { return '16' }
    if ($GpuName -match '\bGTX\s*16\d\d' -or ($CardMB -gt 0 -and $CardMB -lt $card8BelowMB)) { return '7' }
    if ($RamMB -ge $ram16BelowMB -and $PhysicalCores -gt 6 -and $CardMB -ge 15000 -and $GpuName -match '\bRTX\s*\d|\bRX\s*90[67]\d') { return '9' }
    return '3'
}

# ---- A weaker processor: who is offered the preset, what it sets, and what held a session back -------------------
# The numbers behind it (27 Dec 2026, 2,483 looks of five seconds in the logs of a player's PC with a Ryzen 5 5500 and an RTX
# 5060, compared where as much was drawn): every 1,000 things drawn cost that processor 3.2 ms a frame (a Ryzen 7 9800X3D 1.3);
# frame generation 2x cost it nothing (24 GB of RAM: -0.3 %; with 16 GB it ran for 48 minutes, there is nothing to compare it
# with); ray tracing off gained nothing (+3 % time); 24 GB of RAM in place of 16 took 17 % off a frame.

# This PC's processor as Windows names it: cores and threads (0 where not told), and the clock it is sold with. The clock is
# shown and not judged by: 2.5 GHz of a Core i5-12400 do more than 3.6 GHz of a Ryzen 5 3600.
function Get-ProcessorFacts {
    $r = @{ Name = ''; Cores = 0; Threads = 0; MHz = 0 }
    try {
        foreach ($p in @(Get-CimInstance Win32_Processor -Property Name, NumberOfCores, NumberOfLogicalProcessors, MaxClockSpeed -OperationTimeoutSec 3 -ErrorAction Stop)) {
            if (-not $p) { continue }
            if (-not $r.Name) { $r.Name = Format-ProcessorName "$($p.Name)" }
            $r.Cores += [int]$p.NumberOfCores; $r.Threads += [int]$p.NumberOfLogicalProcessors
            if ([int]$p.MaxClockSpeed -gt $r.MHz) { $r.MHz = [int]$p.MaxClockSpeed }
        }
    } catch { }
    if ($r.Threads -le 0) { $r.Threads = [Environment]::ProcessorCount }
    return $r
}

# "AMD Ryzen 5 5600X 6-Core Processor" -> "AMD Ryzen 5 5600X"; "Intel(R) Core(TM) i5-9400F CPU @ 2.90GHz" -> "Intel Core i5-9400F".
function Format-ProcessorName([string]$Raw) {
    return ($Raw -replace '\((?:R|TM|C)\)', ' ' -replace '\s+(?:CPU\b|\d+-Core\b|Processor\b|with Radeon\b|@).*$', '' -replace '\s+', ' ').Trim()
}

# Whether a processor is one the game can be held by: 12 threads or fewer (four and six cores, eight without a second thread
# each, laptops with four fast cores). Not the six cores of the Ryzen 5 7000 and 9000 desktop chips: on the one such PC whose
# log we have the graphics card was the limit. What the last session's log says (Get-PlayLimit) counts more than this.
function Test-WeakProcessor([string]$Name, [int]$Threads) {
    if ($Threads -le 0 -or $Threads -gt 12) { return $false }
    return $Name -notmatch '\bRyzen\s+5\s+(?:PRO\s+)?[79][56]00(?:X3D|X|F)?(?![\w-])'
}

# XIAOHU_WEAK_CPU (alias VICTORY_): the preset "Weaker processor". Off unless switched on.
function Test-WeakCpuSwitch($Menu, $More = $null) {
    return (Get-NamedLine 'WEAK_CPU' $Menu $More).Trim('"').Trim() -in '1', 'on', 'true', 'yes'
}

# The switches the preset puts at 1. Only what was measured to take work off the processor belongs here, one line each. Row: its
# key in the game's settings.ini ('' none); Say: what the console window says of it; Spoils: a choice of the player this switch
# would take back (its name without XIAOHU_, its key in settings.ini): where that is on, the switch is left out.
# - The F1 row "Performance preset": objects get simpler at three quarters of the distance (500 of 5,100 things a frame less to
#   draw, the longest frame 30 in place of 55 ms: Series X, RTX 4070, walking), simpler water ripples. With it the game does
#   not trace the rays of "Reflection rays: More".
$WeakCpuSwitches = @(
    @{ Name = 'XIAOHU_PERFORMANCE_PRESET'; Row = 'performance_preset'; Spoils = @('REFL_RAYS_HIGH', 'reflection_rays'); Say = 'objects simpler a little nearer, simpler water ripples' }
)

# What the preset sets in this start, each only where the player has chosen nothing about it. $Menu: victory-settings.txt;
# $Rows: the game's settings.ini; $ChosenRate: frame generation as chosen anywhere (0 off, $null nobody chose); $CardMB: the
# card's own memory; $Ram16: a start of the 16 GB RAM profile, the only one where the launcher itself leaves frame generation out.
# Set: those of $WeakCpuSwitches. FrameGen: 2x, on cards from 7,000 MB on. KeepWindows: the windows over the title's memory stay
# on a card above 10,500 MB, as in every other start with frame generation: they take up to 2 GB off the PC's memory.
function Get-WeakCpuPlan($Menu, $More, [hashtable]$Rows = @{}, $ChosenRate = $null, [int64]$CardMB = 0, [bool]$Ram16 = $false, [bool]$FrameGen = $false) {
    $plan = @{ Set = @(); FrameGen = $false; KeepWindows = $false }
    $plan.Set = @(foreach ($s in $WeakCpuSwitches) {
            $named = ($Menu -and $Menu.Contains($s.Name)) -or ($More -and $More.ContainsKey($s.Name)) -or "$([Environment]::GetEnvironmentVariable($s.Name))".Trim()
            if ($named -or ($s.Row -and "$($Rows[$s.Row])".Trim().ToLowerInvariant() -notin '', 'default')) { continue }
            if ($s.Spoils) {
                $theirs = (Get-NamedLine $s.Spoils[0] $Menu $More).Trim('"').Trim()
                if (-not $theirs) { $theirs = "$($Rows[$s.Spoils[1]])".Trim() }
                if ($theirs -in 'more', '1', 'on', 'true', 'yes') { continue }
            }
            $s
        })
    if ($Ram16 -and -not $FrameGen -and $CardMB -ge $card6BelowMB) {
        $fgRow = "$($Rows['frame_generation'])".Trim().ToLowerInvariant()
        $off = if ($null -ne $ChosenRate) { [int]$ChosenRate -lt 2 } else { $fgRow -in 'off', '0' }
        $plan.FrameGen = -not $off
        $plan.KeepWindows = $plan.FrameGen -and $CardMB -gt 10500
    }
    return $plan
}

# What held a session back, out of the lines of its log: every five seconds the game says how long a frame took, how much was
# drawn and how busy the card was, and with Reflex how long the driver let it wait for the card.
# Kind: 'cpu' the processor's side, 'card', 'cap' the frame-rate limit, 'both' neither clearly, '' too little to say (under a
# minute in the world). Tried on runs whose limit was known (8 and 12 threads, three cores, a card at its limit):
# - without frame generation the card is the limit where the game waits 5 ms and more for it, and the processor where it waits
#   under 1.5 ms and the card is under 95 % busy.
# - with frame generation, and on cards of AMD and Intel, there is no such wait to go by: 95 % and more is the card, under 90
#   the processor.
# - a rate that hardly moves while the card has room is held by something outside the game (the driver's limit, an overlay's),
#   which its log does not know: ''. Held by a limit, 57 to 97 % of the looks lay within 1 % of the middle one; in the sessions
#   of players without a limit 17 % at most (46 in one of a minute).
function Get-PlayLimit([string[]]$Lines) {
    $r = @{ Kind = ''; Fps = 0.0; Busy = 0; Looks = 0; Cap = 0.0 }
    $inv = [Globalization.CultureInfo]::InvariantCulture; $ord = [StringComparison]::Ordinal
    $ms = New-Object 'System.Collections.Generic.List[double]'
    $busy = New-Object 'System.Collections.Generic.List[double]'
    $sleeps = New-Object 'System.Collections.Generic.List[double]'
    $fg = $false; $cap = ''; $capOfTitle = ''; $inWorld = $false; $away = $false
    foreach ($l in $Lines) {
        if (-not $l) { continue }
        if ($l.IndexOf(' draws/frame', $ord) -ge 0) {
            $inWorld = -not $away -and $l -match '([\d.]+) ms/frame \(.*?(\d+) draws/frame.*?the card about (\d+)% busy' -and [int]$Matches[2] -ge 1000
            if ($inWorld) {
                $one = [double]::Parse($Matches[1], $inv)
                if ($one -gt 0 -and $one -lt 1000) { $ms.Add($one); $busy.Add([double]$Matches[3]) }
            }
        } elseif ($l.IndexOf(' sleeps before a game tick', $ord) -ge 0) {
            if ($inWorld -and $l -match 'since the last line, ([\d.]+) ms on average') { $sleeps.Add([double]::Parse($Matches[1], $inv)) }
        } elseif ($l.IndexOf('window: minimized, the game goes on slower', $ord) -ge 0) { $away = $true; $inWorld = $false }
        elseif ($l.IndexOf('window: the game goes on at full speed again', $ord) -ge 0) { $away = $false }
        elseif ($l.IndexOf('in effect: mode: ', $ord) -ge 0) {
            if ($l -match '\bfg=([^;(]+)') { $fg = $Matches[1].Trim() -ne 'off' }
            if ($l -match '\bfps_cap=([^;(]+)') { $cap = $Matches[1].Trim() }
        } elseif ($l.IndexOf('in effect: title_defaults: ', $ord) -ge 0 -and $l -match '\bfps_cap=([\d.]+)') { $capOfTitle = $Matches[1] }
    }
    $r.Looks = $ms.Count
    if ($ms.Count -lt 12) { return $r }
    $mid = { param($list) $a = @($list | Sort-Object); $n = $a.Count; if ($n % 2) { [double]$a[($n - 1) / 2] } else { ([double]$a[$n / 2 - 1] + [double]$a[$n / 2]) / 2.0 } }
    $middle = & $mid $ms
    $r.Fps = 1000.0 / $middle
    $r.Busy = [int][math]::Round((& $mid $busy))
    if ($cap -like 'title default*') { $cap = $capOfTitle }
    $asked = 0.0
    if ([double]::TryParse(($cap -replace '[^\d.].*$', ''), [Globalization.NumberStyles]::Float, $inv, [ref]$asked)) { $r.Cap = $asked }
    $waits = if ($fg -or $sleeps.Count * 2 -lt $ms.Count) { -1.0 } else { & $mid $sleeps }
    $r.Kind = if ($r.Cap -gt 0 -and $r.Fps -ge $r.Cap * 0.95) { 'cap' }
        elseif ($waits -ge 5.0) { 'card' }
        elseif ($waits -ge 0) { if ($r.Busy -lt 95 -and $waits -lt 1.5) { 'cpu' } elseif ($r.Busy -ge 95 -and $waits -ge 1.5) { 'card' } else { 'both' } }
        elseif ($r.Busy -ge 95) { 'card' }
        elseif ($r.Busy -lt 90) { 'cpu' }
        else { 'both' }
    if ($r.Kind -ne 'cap' -and $r.Busy -lt 95 -and @($ms | Where-Object { [math]::Abs($_ - $middle) -le $middle * 0.01 }).Count -ge $ms.Count * 0.55) { $r.Kind = '' }
    return $r
}

# The part of a log Get-PlayLimit needs: its beginning (what was in effect) and its end (the last minutes of play).
function Read-PlayLimitLines([string]$Path, [int]$Head = 262144, [int]$Tail = 524288) {
    if (-not $Path) { return @() }
    $fs = $null
    try {
        $fs = New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        $parts = New-Object System.Collections.ArrayList
        if ($fs.Length -le $Head + $Tail) { [void]$parts.Add(@([int64]0, [int64]$fs.Length)) }
        else { [void]$parts.Add(@([int64]0, [int64]$Head)); [void]$parts.Add(@([int64]($fs.Length - $Tail), [int64]$Tail)) }
        $texts = foreach ($part in $parts) {
            $buf = New-Object byte[] ([int]$part[1])
            [void]$fs.Seek($part[0], [IO.SeekOrigin]::Begin)
            $got = 0
            while ($got -lt $buf.Length) { $n = $fs.Read($buf, $got, $buf.Length - $got); if ($n -le 0) { break }; $got += $n }
            [Text.Encoding]::UTF8.GetString($buf, 0, $got)
        }
        $all = $texts -join "`n"
        # (The launcher's own log has a console's colours in it.)
        if ($all.IndexOf([char]27) -ge 0) { $all = $all -replace '\x1b\[[0-9;]*m', '' }
        return @($all -split "`r?`n")
    } catch { return @() } finally { if ($fs) { $fs.Dispose() } }
}

# The limit where nobody has chosen one, by the screen (victory.exe's rule, xiaohu_hle settings\by_screen.rs; the same rows
# in both tests): from 60 Hz on the screen's rate divided by $Times (pictures shown per frame), 30 to 60. $Rule is
# XIAOHU_FRAME_RATE_BY_SCREEN: old is the 4.1.0 rule (from 75 Hz on), 120 lets it go up to 120. 0: the game's own 30 (slower or unknown).
function Get-ScreenFrameRate([double]$Hz, [int]$Times = 1, [string]$Rule = '') {
    $n = [int][math]::Floor($Hz + 0.5)
    # (Windows cuts 59.94, 74.97, 119.88 and the like to whole Hz where it is asked the short way.)
    if ($Hz -in 59, 74, 99, 119, 143, 164, 239, 359) { $n++ }
    $least = if ($Rule -in 'old', 'legacy') { 75 } else { 60 }
    $most = if ($Rule -eq '120') { 120 } else { 60 }
    if ($n -lt $least) { return 0 }
    return [int][math]::Max(30, [math]::Min($most, [math]::Floor($n / [math]::Max(1, $Times))))
}

# What "default" of the frame-rate row comes to at the next start; 0 where that is not known here or the rule has no say: it is
# turned off (XIAOHU_FRAME_RATE_BY_SCREEN=0), or another line holds a rate. (An interval beside a saved rate is that rate's
# own, and goes with it.)
function Get-DefaultFrameRate($Menu, [double]$Hz, [int]$Times = 1) {
    $by = Get-NamedLine 'FRAME_RATE_BY_SCREEN' $Menu
    if ($Hz -le 1 -or $by -match '^"?(0|off|false|no)"?$') { return 0 }
    if ((Get-NamedLine 'FPS_CAP' $Menu) -notin '', '0', 'off' -or (Get-NamedLine 'FRAME_INTERVAL_US' $Menu) -or (Get-NamedLine 'REFLEX_FPS' $Menu)) { return 0 }
    if ((Get-NamedLine 'FRAME_INTERVAL_MS' $Menu) -and -not (Get-NamedLine 'MENU_FPS' $Menu)) { return 0 }
    $rate = Get-ScreenFrameRate $Hz $Times "$by".Trim('"')
    return $(if ($rate) { $rate } else { 30 })
}

# launcher.neural.* of locales\en.json, for a folder where no language file can be read.
$NeuralEnglish = @{
    limit = 'Neural network: on. It rests while the limit of {0} frames a second is reached.'
    no_fg = 'Neural network: resting. It works with frame generation, which is off in this start.'
    off = 'Neural network: off in your settings (Settings, Quicker controls and Neural forecast).'
    on = 'Neural network: on, for quicker controls with frame generation.'
}
function Get-NeuralText([string]$State, [string]$Language = '') {
    $key, $limit = $State -split ' '
    return (Get-LauncherText "launcher.neural.$key" ([string]$NeuralEnglish[$key]) @($limit) $Language)
}

# Whether the next start has the neural network, for the line beside PLAY: 'on', 'limit <n>' (on, but it rests while the frames
# keep to that limit; where nobody chose one it goes by the screen's rate, $ScreenHz, 0 for not known, and modes 5 and 6, $Free, have none), 'no_fg' (it has nothing to work with),
# 'off' (the player turned it, or Quicker controls, off), '' for nothing to say: no card read yet, or an Intel card, where both
# are off unless the player turned them on. $Menu: the lines of victory-settings.txt. $Rows: those of the game's settings.ini,
# which count where the file says nothing. $ModeFg: the mode has frame generation by itself; $Ram16: it is the 16 GB one, which
# leaves out the F1 row's choice unless XIAOHU_RAM16_FG brings it back.
function Get-NeuralState($Menu, [hashtable]$Rows, [string]$Card, [bool]$ModeFg, [bool]$Ram16 = $false, [bool]$Free = $false, [double]$ScreenHz = 0) {
    if (-not $Card) { return '' }
    $off = '^"?(0|off|false|no)"?$'
    $said = { param([string]$Name, [string]$Row)
        $v = Get-NamedLine $Name $Menu
        if ($v -or $Menu.Contains("XIAOHU_$Name") -or $Menu.Contains("VICTORY_$Name")) { return $v }
        return "$(if ($Rows) { $Rows[$Row] })".Trim()
    }
    $quick = & $said 'BRAIN' 'adaptive_frame'
    $net = & $said 'BRAIN_NEURAL' 'neural_forecast'
    if ((Test-IntelCard $Card) -and (-not $quick -or -not $net)) { return '' }
    if ($quick -match $off -or $net -match $off) { return 'off' }
    $fg = Get-NamedLine 'FRAME_GENERATION' $Menu
    if (-not $fg -and (-not $Ram16 -or (Get-Ram16FrameGen (Get-NamedLine 'RAM16_FG' $Menu)))) {
        $fg = if ($Menu.Contains('VICTORY_MENU_FRAMEGEN')) { $v = "$($Menu['VICTORY_MENU_FRAMEGEN'])".Trim(); if ($v) { $v } else { '0' } } elseif ($Rows) { "$($Rows['frame_generation'])".Trim() } else { '' }
    }
    $has = if (-not $fg -or $fg -match '^(auto|default)$') { $ModeFg } else { $fg -match '^[2-6]x?$|^(on|true|yes)$' }
    if (-not $has) { return 'no_fg' }
    $rate = "$($Menu['VICTORY_MENU_FPS'])".Trim()
    if (-not $rate) { $rate = Get-NamedLine 'FRAME_RATE' $Menu }
    if (-not $rate -and -not $Menu.Contains('VICTORY_MENU_FPS') -and $Rows) { $rate = "$($Rows['frame_rate'])".Trim() }
    if (-not $rate -or $rate -match '^(default|title)$') {
        $byScreen = Get-DefaultFrameRate $Menu $ScreenHz $(if ($fg -match '^([2-6])x?$') { [int]$Matches[1] } else { 2 })
        $rate = if ($Free) { '1000' } elseif ($byScreen) { [string]$byScreen } else { '30' }
    }
    $limit = 0.0
    if (-not [double]::TryParse($rate, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$limit)) { $limit = 0 }
    $cap = 0.0
    if ([double]::TryParse((Get-NamedLine 'FPS_CAP' $Menu), [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$cap) -and $cap -gt 0 -and $limit -gt 0 -and $limit -lt 1000) { $limit = [math]::Min($limit, $cap) }
    return $(if ($limit -gt 0 -and $limit -lt 1000) { "limit $($limit.ToString('0.##', [Globalization.CultureInfo]::InvariantCulture))" } else { 'on' })
}

# launcher.cpu.* of locales\en.json, for a folder where no language file can be read.
$CpuEnglish = @{
    held_both  = 'Processor and graphics card were about equally busy in the last session, at {0} drawn frames a second.'
    held_cap   = 'The frame-rate limit of {0} held the last session, not this PC. For more, choose another limit in the F1 menu.'
    held_card  = 'The graphics card held the last session back: {0} drawn frames a second, the card {1} % busy. What helps: a faster upscaler mode in the F1 menu, then ray tracing off.'
    held_cpu   = 'The processor held the last session back, not the graphics card: {0} drawn frames a second, the card only {1} % busy. What helps: close other programs, first the browser and anything that records.'
    held_ram   = 'More memory helps too: on a PC like this one a frame took a sixth less time with 24 GB of RAM than with 16 GB.'
    how        = 'The preset "Weaker processor" takes work off it: switch it on in the launcher (This PC), or write XIAOHU_WEAK_CPU=1 into victory-settings.txt.'
    later      = 'Not now'
    name       = 'Weaker processor'
    now_off    = 'The preset "Weaker processor" is off from the next start.'
    now_on     = 'The preset "Weaker processor" is on from the next start.'
    offer_few  = 'This PC has few processor cores for this game ({0} cores, {1} threads): it was made for seven of its own. This preset takes work off the processor.'
    offer_native = 'In the last session the processor held Classic back, not the graphics card. Native, the new engine, needs less of the processor, and the picture does not get simpler for it. Its first start prepares the shaders once, which can take many minutes. It plays a copy of your saves; what you play there does not come back to Classic.'
    offer_native_lost = 'The graphics card stopped in the last session of Classic. Native, the new engine, works in another way and may run where Classic stops; on a Radeon it is still a beta. Its first start prepares the shaders once, which can take many minutes. It plays a copy of your saves; what you play there does not come back to Classic.'
    offer_native_lost6 = 'The graphics card stopped in the last session of Classic. Native, the new engine, has run on a Radeon RX 6700 XT where Classic had stopped twice; on a Radeon it is still a beta. Its first start prepares the shaders once, which can take many minutes. It plays a copy of your saves; what you play there does not come back to Classic. If you stay with Classic, it uses more careful shaders from now on and prepares them all once more.'
    use_native = 'Switch to Native'
    offer_held = 'In the last session the processor held the game back, not the graphics card. This preset takes work off the processor.'
    series_x   = 'You play a Series X mode: there shadows lose some detail too. Mode 3 (Series S) draws less and spares a weaker processor the most.'
    sets       = 'Buildings and things get simpler a little nearer to you, and ripples on water are simpler.'
    sets_fg    = 'It also turns on frame generation 2x, which the 16 GB profile leaves off: about twice as many pictures on the screen, and the controls answer a little later.'
    stays      = 'What you have chosen yourself stays as it is.'
    use        = 'Use the preset'
    use_off    = 'Switch the preset off'
}
function Get-CpuText([string]$Key, [object[]]$With = @(), [string]$Language = '') { return (Get-LauncherText "launcher.cpu.$Key" ([string]$CpuEnglish[$Key]) $With $Language) }

# ---- Resizable BAR: how much of the card's memory the processor reaches at once. Only looked at -----------------------------------

# launcher.rebar.* of locales\en.json, for a folder where no language file can be read.
$RebarEnglish = @{
    boot_new    = 'We looked: this Windows starts with UEFI. That is right.'
    boot_old    = 'We looked: this Windows starts the old way (Legacy, a drive with MBR). Do NOT turn CSM off: Windows would not start any more. Stop here; Windows has to be moved to UEFI first, by somebody who knows how.'
    by_log      = 'So it was at the last start of the game.'
    gain        = 'Resizable BAR helps with loading and stutter in some games. We have not measured how much it brings here.'
    hide        = 'Hide the steps'
    how         = 'How to turn it on'
    link        = 'NVIDIA''s page about it'
    never_sub   = 'NVIDIA does not offer it for this card: there is nothing to turn on.'
    off         = 'Off'
    off_driver  = 'The PC offers it, but the graphics driver does not use it: the newest driver comes first.'
    off_sub     = 'The processor reaches the card''s memory only {0} MB at a time.'
    on          = 'On'
    on_sub      = 'The processor reaches {0} of the card''s {1} in one piece.'
    shared      = 'Not needed'
    shared_sub  = 'This graphics unit uses the PC''s own memory.'
    step_bios   = 'Restart, open the BIOS (mostly with Del or F2) and set: "Above 4G Decoding" on, "Resizable BAR" on (with AMD also called "Smart Access Memory"), CSM off. Write down what was there before.'
    step_card   = 'RTX 3060 Ti, 3070, 3080 and 3090 cards bought early may need an update from the card''s maker. Use only the maker''s own tool for exactly your card: a wrong one can ruin it.'
    step_driver = 'Install the newest graphics driver.'
    step_end    = 'Start Windows and press F5 here. Xiaohu changes none of this by itself.'
    step_key    = 'Is the drive encrypted (BitLocker, device encryption)? Have the recovery key at hand first: Windows can ask for it after a change in the BIOS.'
    step_look   = 'Look how Windows starts: press Windows+R, type msinfo32 and press Enter. Beside "BIOS Mode" it must say UEFI.'
    step_none   = 'Not there? Then the PC may be too old for it, or the mainboard needs a newer BIOS from its maker. On a laptop its maker decides, and often there is no such setting.'
    unknown     = 'Not known'
    unknown_sub = 'Neither the driver nor Windows told us. This never blocks a start.'
}
$RebarLinkUrl = 'https://www.nvidia.com/en-us/geforce/news/geforce-rtx-30-series-resizable-bar-support/'
$RebarSmallMB = 256   # the window every card has without it
function Get-RebarText([string]$Key, [object[]]$With = @(), [string]$Language = '') { return (Get-LauncherText "launcher.rebar.$Key" ([string]$RebarEnglish[$Key]) $With $Language) }

# The three places that are asked. (Functions of their own: the test has stand-ins for them.)
# What nvidia-smi says of the cards' memory; '' where there is none, or no answer within 3 s.
function Get-SmiMemoryText {
    try {
        $smi = Get-Command nvidia-smi -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        if (-not $smi) { return '' }
        $info = [Diagnostics.ProcessStartInfo]::new($smi.Source, '-q -d MEMORY')
        $info.UseShellExecute = $false; $info.RedirectStandardOutput = $true; $info.RedirectStandardError = $true; $info.CreateNoWindow = $true
        $p = [Diagnostics.Process]::Start($info)
        $out = $p.StandardOutput.ReadToEndAsync()
        if (-not $p.WaitForExit(3000)) { try { $p.Kill() } catch { }; return '' }
        return "$($out.Result)"
    } catch { return '' }
}
# The PCI devices of the graphics cards with this name.
function Get-CardDeviceIds([string]$Name) {
    try { return @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 3 -ErrorAction Stop | Where-Object { "$($_.Name)".Trim() -ieq $Name.Trim() -and "$($_.PNPDeviceID)" -like 'PCI\*' } | ForEach-Object { [string]$_.PNPDeviceID }) } catch { return @() }
}
# The ranges Windows has given a device, as reg.exe writes them, in hex. (.NET does not read a value of this kind; and the list of
# ranges Windows' own management has, Win32_DeviceMemoryAddress, leaves out all of 4 GB and more, so that every card with Resizable BAR
# would look as if it had none.)
function Get-DeviceRangeHex([string]$DeviceId) {
    try {
        $said = @(& "$env:SystemRoot\System32\reg.exe" query "HKLM\SYSTEM\CurrentControlSet\Enum\$DeviceId\Control" /v AllocConfig 2>$null | ForEach-Object { "$_" }) -join ' '
        return [regex]::Match($said, 'REG_RESOURCE_LIST\s+([0-9A-Fa-f]+)').Groups[1].Value
    } catch { return '' }
}

# BAR1 in MB; 0 where not exactly one card answers.
function ConvertFrom-SmiBar([string]$Text) {
    if ([regex]::Matches($Text, '(?m)^GPU [0-9A-Fa-f]+:').Count -ne 1) { return [int64]0 }
    $m = [regex]::Matches($Text, 'BAR1 Memory Usage\s+Total\s*:\s*(\d+)\s*MiB')
    return $(if ($m.Count -eq 1) { [int64]$m[0].Groups[1].Value } else { [int64]0 })
}
# The largest memory range in a CM_RESOURCE_LIST, in MB; 0 where it is none that we know.
function Get-LargestRangeMB([string]$Hex) {
    $most = [double]0
    try {
        if ($Hex.Length -lt 40 -or $Hex.Length % 2) { return [int64]0 }
        $b = New-Object byte[] ($Hex.Length / 2); for ($i = 0; $i -lt $b.Length; $i++) { $b[$i] = [Convert]::ToByte($Hex.Substring(2 * $i, 2), 16) }
        $at = 4
        for ($l = [BitConverter]::ToUInt32($b, 0); $l -gt 0 -and $at + 16 -le $b.Length; $l--) {
            $n = [BitConverter]::ToUInt32($b, $at + 12); $at += 16
            for (; $n -gt 0 -and $at + 20 -le $b.Length; $n--) {
                # Type 3: memory. 7: large memory, whose length counts in units its flags name. (5 has data of its own behind it: the end.)
                if ($b[$at] -eq 5) { return [int64][Math]::Floor($most / 1MB) }
                if ($b[$at] -in 3, 7) {
                    $size = [double][BitConverter]::ToUInt32($b, $at + 12); $flags = [BitConverter]::ToUInt16($b, $at + 2)
                    if ($b[$at] -eq 7) { $size *= $(if ($flags -band 0x200) { 256.0 } elseif ($flags -band 0x400) { 65536.0 } elseif ($flags -band 0x800) { 4294967296.0 } else { 1.0 }) }
                    if ($size -gt $most) { $most = $size }
                }
                $at += 20
            }
        }
    } catch { return [int64]0 }
    return [int64][Math]::Floor($most / 1MB)
}
# 'on' or 'off' where the log of the last run says it by itself, else ''. (That the card gave the game no such memory says nothing of the BIOS.)
function Get-RebarLogWord([string]$LogPath) {
    try {
        if (-not $LogPath -or -not [IO.File]::Exists($LogPath)) { return '' }
        $fs = New-Object IO.FileStream($LogPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        try { $b = New-Object byte[] ([Math]::Min(1MB, $fs.Length)); $n = $fs.Read($b, 0, $b.Length) } finally { $fs.Dispose() }
        $text = [Text.Encoding]::UTF8.GetString($b, 0, $n) -replace '\x1b\[[0-9;]*m', ''
    } catch { return '' }
    if ($text -match "card memory the CPU maps[^\r\n]*supported=true|nvapi_cvv: (?:not needed, Windows has memory of this card the processor writes in place|on: memory of the card the processor writes in place)|the processor writes the card's memory in place") { return 'on' }
    if ($text -match "NVAPI CVV is not larger than 256 MiB|Resizable BAR is off\)|the processor cannot write [^\r\n]+ memory in place \(is Resizable BAR on") { return 'off' }
    return ''
}
# NVIDIA gives it from the RTX 30 on. (By whole numbers, as never_has_resizable_bar in cards.rs: an RTX 2050 is one of the later kind.)
function Test-CardWithoutRebar([string]$Name) { return $Name -match 'NVIDIA|GeForce|Quadro|TITAN' -and $Name -match '\bGTX?\s*\d|\bMX\s*\d|RTX\s*20[678]0|\bTITAN\b|\bQuadro\b' }

# State: on, off, never (off, and not to be had for this card), shared (a graphics unit without memory of its own), unknown.
# The driver's word goes first: it is what the game gets.
function Get-RebarState([string]$Name, [int64]$SmiMB = 0, [int64]$RangeMB = 0, [string]$LogWord = '') {
    $o = @{ State = 'unknown'; WindowMB = [int64]0; ByLog = $false; Unused = $false }
    if (-not $Name) { return $o }
    if (Test-IntegratedCard $Name) { $o.State = $(if (Test-VirtualCard $Name) { 'unknown' } else { 'shared' }); return $o }
    # (Under 64 MB is no window into the memory, only the card's registers.)
    $o.WindowMB = [int64]$(if ($SmiMB -gt 0) { $SmiMB } elseif ($RangeMB -ge 64) { $RangeMB } else { 0 })
    if ($o.WindowMB) { $o.State = $(if ($o.WindowMB -gt $RebarSmallMB) { 'on' } else { 'off' }) }
    elseif ($LogWord) { $o.State = $LogWord; $o.ByLog = $true }
    if ($o.State -eq 'off') { if (Test-CardWithoutRebar $Name) { $o.State = 'never' } else { $o.Unused = $RangeMB -gt $RebarSmallMB } }
    return $o
}
function Read-Rebar([string]$Name, [string]$LogPath = '') {
    $smi = if ($Name -match 'NVIDIA|GeForce|Quadro|TITAN') { ConvertFrom-SmiBar (Get-SmiMemoryText) } else { [int64]0 }
    # (Two cards of one name: only where both say the same.)
    $ranges = @(if ($Name) { Get-CardDeviceIds $Name | ForEach-Object { Get-LargestRangeMB (Get-DeviceRangeHex $_) } | Select-Object -Unique })
    $o = Get-RebarState $Name $smi $(if ($ranges.Count -eq 1) { $ranges[0] } else { 0 }) (Get-RebarLogWord $LogPath)
    $o.Boot = if ($o.State -eq 'off') { Get-BootWay } else { '' }
    return $o
}
# How this Windows was started: 'new' (UEFI), 'old' (BIOS or CSM), '' where Windows does not say.
function Get-BootWay {
    try {
        if (-not ('XiaohuBoot.Native' -as [type])) { Add-Type -Namespace XiaohuBoot -Name Native -MemberDefinition '[DllImport("kernel32.dll")] public static extern bool GetFirmwareType(out uint type);' }
        $type = [uint32]0
        if ([XiaohuBoot.Native]::GetFirmwareType([ref]$type)) { switch ([int]$type) { 1 { return 'old' } 2 { return 'new' } } }
    } catch { }
    return ''
}

# The row on This PC: Dot, Value, Sub; Steps ('' where there is nothing to turn on) and Link, whether NVIDIA's page belongs to them.
function Get-RebarRow($Rebar, [string]$Name, [int64]$CardMB = 0, [string]$Language = '') {
    $t = { param([string]$Key, [object[]]$With = @()) Get-RebarText $Key $With $Language }
    $gb = { param([int64]$MB) ($MB / 1024.0).ToString('0.#', [Globalization.CultureInfo]::InvariantCulture) + ' GB' }
    $state = if ($Rebar) { "$($Rebar.State)" } else { 'unknown' }
    $o = @{ Dot = 'none'; Value = (& $t 'unknown'); Sub = (& $t 'unknown_sub'); Steps = ''; Link = $false }
    $log = @(if ($Rebar -and $Rebar.ByLog) { & $t 'by_log' })
    switch ($state) {
        'on' { $o.Dot = 'ok'; $o.Value = & $t 'on'; $o.Sub = (@($log) + @(if ($Rebar.WindowMB -and $CardMB) { & $t 'on_sub' @((& $gb ([Math]::Min($Rebar.WindowMB, $CardMB))), (& $gb $CardMB)) })) -join ' ' }
        'never' { $o.Dot = 'ok'; $o.Value = & $t 'off'; $o.Sub = & $t 'never_sub' }
        'shared' { $o.Dot = 'ok'; $o.Value = & $t 'shared'; $o.Sub = & $t 'shared_sub' }
        'off' {
            $o.Dot = 'warn'; $o.Value = & $t 'off'
            $o.Sub = (@($log) + @(if ($Rebar.WindowMB) { & $t 'off_sub' @($Rebar.WindowMB) }) + @(if ($Rebar.Unused) { & $t 'off_driver' }) + (& $t 'gain')) -join ' '
            $o.Link = $Name -match 'RTX\s*(?:3060\s*Ti|3070|3080|3090)\b' -and $Name -notmatch 'Laptop|Mobile|Max-Q' -and $Rebar.Boot -ne 'old'
            $steps = @((& $t 'step_driver'), (@((& $t 'step_look')) + @(if ($Rebar.Boot) { & $t "boot_$($Rebar.Boot)" }) -join ' '))
            # (With a Windows of the old way it ends there: what comes next would keep it from starting.)
            if ($Rebar.Boot -ne 'old') { $steps += (& $t 'step_key'), "$(& $t 'step_bios') $(& $t 'step_none')"; if ($o.Link) { $steps += & $t 'step_card' }; $steps += & $t 'step_end' }
            $o.Steps = @(for ($i = 0; $i -lt $steps.Count; $i++) { "$($i + 1). $($steps[$i])" }) -join "`n"
        }
    }
    return $o
}

# What held the last session back, in the player's language; '' where there is nothing to say. $RamMB: the PC's memory.
function Get-PlayLimitText($Limit, [int64]$RamMB = 0, [string]$Language = '') {
    if (-not $Limit -or -not $Limit.Kind) { return '' }
    $inv = [Globalization.CultureInfo]::InvariantCulture
    if ($Limit.Kind -eq 'cap') { return (Get-CpuText 'held_cap' @(([double]$Limit.Cap).ToString('0.##', $inv)) $Language) }
    $text = Get-CpuText "held_$($Limit.Kind)" @(([double]$Limit.Fps).ToString('0', $inv), $Limit.Busy) $Language
    # (Measured on one PC that its processor held back, with 16 GB and later with 24.)
    if ($Limit.Kind -eq 'cpu' -and $RamMB -gt 0 -and $RamMB -lt 17408) { $text += ' ' + (Get-CpuText 'held_ram' @() $Language) }
    return $text
}

# Whether Native is offered in Classic's place: the processor held the last session back, this PC can run Native ($Has: it is here, $Closed: why it
# is shut) on an RTX card, and the player has neither turned it down nor played it. And on a Radeon it is open for ($Radeon), where Classic
# has just lost the card ($Lost). Only ever offered. Returns the text's key, '' for no.
function Get-NativeAdvice([string]$Engine, [string]$Card, [bool]$Has, $Closed, $Limit, [bool]$TurnedDown, [bool]$Radeon = $false, [bool]$Lost = $false) {
    if ($Engine -eq 'native' -or -not $Has -or $Closed -or $TurnedDown) { return '' }
    # (An RX 6000 has more to be told: a player's report, and what Classic does behind such a loss from now on, apps\xiaohu amd_try.rs.)
    if ($Radeon -and $Lost) { return $(if ($Card -match '\b(?:RX\s*|Pro\s+W)6\d{3}(?!\d)') { 'offer_native_lost6' } else { 'offer_native_lost' }) }
    return $(if ($Limit -and "$($Limit.Kind)" -eq 'cpu' -and (Test-RtxCard $Card)) { 'offer_native' } else { '' })
}
# Whether Classic's last run lost the graphics card: it leaves a note then, and its next start takes it away (dred_after_hang.rs).
function Test-ClassicLostCard($Menu, [string]$Repo) {
    try { $data = Get-GameDataDir $Menu $Repo; return [bool]($data -and (Test-Path -LiteralPath (Join-Path $data 'device-removed.marker') -PathType Leaf)) } catch { return $false }
}

# Whether the preset is offered, and why: 'held' the last session's log says so, 'few' the processor has few threads; '' no.
# A log that names another limit takes back an offer that goes by the threads alone. Never where it is on or was turned down.
function Get-WeakCpuOffer([string]$CpuName, [int]$Threads, $Limit, [bool]$On, [bool]$TurnedDown) {
    if ($On -or $TurnedDown) { return '' }
    $kind = if ($Limit) { "$($Limit.Kind)" } else { '' }
    if ($kind -eq 'cpu') { return 'held' }
    if ($kind -in 'card', 'cap') { return '' }
    if (Test-WeakProcessor $CpuName $Threads) { return 'few' }
    return ''
}

# Whether shaders are to be prepared for the 16 GB RAM profile, where nobody named a mode: as the launcher window starts the
# game. The mode chosen there (launcher.ini) counts, else the memory of the PC. That profile leaves ray tracing off, also
# on RTX 50 cards, where it is on by itself otherwise: shaders of the other kind would all be built again at the start.
# Ram16; Why: what the player is told.
function Resolve-PrepareProfile([string]$Repo, [int64]$RamMB, [bool]$Ram16 = $false, [bool]$NoRam16 = $false) {
    if ($NoRam16) { return @{ Ram16 = $false; Why = 'a start without the 16 GB RAM profile (as asked)' } }
    if ($Ram16) { return @{ Ram16 = $true; Why = 'the 16 GB RAM profile (as asked)' } }
    $ini = @{}
    try {
        $p = if ($Repo) { Join-Path $Repo 'launcher.ini' } else { '' }
        if ($p -and (Test-Path -LiteralPath $p -PathType Leaf)) {
            foreach ($l in [IO.File]::ReadAllLines($p)) {
                if ($l -match '^\s*(mode|mode_chosen)\s*=(.*)$') { $ini[$Matches[1].ToLowerInvariant()] = $Matches[2].Trim() }
            }
        }
    } catch { }
    $mode = "$($ini['mode'])"
    if ($mode -eq '16') { return @{ Ram16 = $true; Why = 'the 16 GB RAM profile (chosen in the launcher)' } }
    # mode=3 alone came with some packages: nobody's choice.
    if ($mode -in '1', '2', '4', '5', '6', '7', '9' -or ($mode -eq '3' -and $ini['mode_chosen'] -eq '1')) {
        return @{ Ram16 = $false; Why = "mode $mode (chosen in the launcher)" }
    }
    if ($RamMB -gt 0 -and $RamMB -lt $ram16BelowMB) {
        return @{ Ram16 = $true; Why = 'the 16 GB RAM profile, as the launcher starts the game on this PC (for another mode: PLAY_FRAMEGEN.cmd prepare 3)' }
    }
    return @{ Ram16 = $false; Why = 'a start without the 16 GB RAM profile' }
}

# How many frames are shown for each one drawn at the start, of the $Times saved; whether the game's own MVFG makes them
# because the generator is on automatic (ByMvfg); and what held them lower (Why: memory, screen, fsr). The same rule as
# victory.exe's own for a start without the launcher (apps\xiaohu\src\saved_framegen.rs, which says why): change both, and
# the rows of both tests.
# $FsrPath: AMD, Intel and GTX 16 cards, where automatic is FSR at 2x and MVFG from 3x on. $CardMB: the card's own memory, 0
# where it is not known or does not count. $Hz: gives the screen's rate, asked only where it counts. $Keep: XIAOHU_FG_SAVED_X;
# off, which it is until it was seen in a run, is as in 3.6.
function Resolve-FrameGenTimes([int]$Times, [string]$FgType, [bool]$FsrPath, [int64]$CardMB, [bool]$NoCap, [scriptblock]$Hz, [bool]$Keep) {
    $said = @{ Times = $Times; ByMvfg = $false; Why = '' }
    if ($Times -le 2) { return $said }
    $under = { param([int64]$MB) $CardMB -gt 0 -and $CardMB -lt $MB -and -not $NoCap }
    $held = { param([string]$Why) $said.Times = 2; $said.Why = $Why; $said }
    $mvfg = $FgType -in 'mvfg', 'vfg'
    if (-not $Keep) {
        if ($FsrPath -and -not $mvfg) { return & $held 'fsr' }
        if (& $under 8704) { return & $held 'memory' }
        return $said
    }
    if ($FgType -in 'fsr', 'fsr4' -or ($FsrPath -and $FgType -eq 'dlss')) { return & $held 'fsr' }
    if (-not $FsrPath -and -not $mvfg) {
        if (& $under 8704) { return & $held 'memory' }
        return $said
    }
    if (& $under 5632) { return & $held 'memory' }
    if ($mvfg) { return $said }
    # (59.94 and 119.88 are read as 59 and 119.)
    $most = [math]::Max(2, [int][math]::Floor(([int](& $Hz) + 1) / 30))
    if ($Times -gt $most) { $said.Times = $most; $said.Why = 'screen' }
    $said.ByMvfg = $said.Times -gt 2
    return $said
}

# XIAOHU_FG_SAVED_X (alias VICTORY_), off unless switched on: from the settings, -More or this window, as victory.exe reads it.
function Test-FgSavedX($Menu, $More) {
    return (Get-NamedLine 'FG_SAVED_X' $Menu $More).Trim('"').Trim() -in '1', 'on', 'true', 'yes'
}

# Frame generation in the 16 GB RAM profile: XIAOHU_RAM16_FG (alias VICTORY_). Without it a fresh start with that profile
# turns frame generation off and drops the player's saved choice; F1, SAVE AND RESTART brings it back for one start.
# Counted: in pairs of runs on an RTX 4070 it took 64 to 171 MB more of the PC's memory and about 1.1 GB more of what
# Windows has promised; in 20 sessions of players with 16 GB there is no sign that long frames come with it. All three of
# them went over to another mode to have it.
# '': off, until it was seen in a run. saved: what the player chose counts. auto: that, and where nobody chose, 2x by
# itself on the cards of Test-Ram16FrameGenCard.
function Get-Ram16FrameGen([string]$Word) {
    $w = "$Word".Trim().Trim('"').Trim()
    if ($w -in '1', 'on', 'true', 'yes', 'auto') { return 'auto' }
    if ($w -in 'saved', 'keep') { return 'saved' }
    return ''
}

# Whether that profile may turn frame generation on by itself on this card: 8 GB of its own memory or more, a generator that
# the modes turn on by themselves (not a GTX 16, Test-Gtx16Fsr), and GPU scheduling on where that generator needs it.
function Test-Ram16FrameGenCard([string]$Name, [int64]$CardMB, [string]$FgType, [string]$Hags) {
    if (-not $Name -or $CardMB -lt 7000) { return $false }
    if ((Test-CardWithoutDlss $Name) -and -not (Test-AmdFsr4Card $Name) -and -not (Test-IntelCard $Name)) { return $false }
    return -not ($Hags -eq 'off' -and (Test-NeedsHags $Name $FgType))
}

# Primary display, like the tester and a direct start. Only read for a saved
# multiplier on automatic with FG_SAVED_X enabled.
function Get-ScreenHz {
    try {
        if (-not ('XiaohuDisplay.Native' -as [type])) {
            Add-Type -Namespace XiaohuDisplay -Name Native -MemberDefinition '
                [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr window);
                [DllImport("user32.dll")] public static extern int ReleaseDC(IntPtr window, IntPtr dc);
                [DllImport("gdi32.dll")] public static extern int GetDeviceCaps(IntPtr dc, int index);
            ' -ErrorAction Stop
        }
        $dc = [XiaohuDisplay.Native]::GetDC([IntPtr]::Zero)
        if ($dc -ne [IntPtr]::Zero) {
            # VREFRESH. (0 and 1 are "the screen's own": not known, as victory.exe reads it.)
            try { $hz = [XiaohuDisplay.Native]::GetDeviceCaps($dc, 116); return $(if ($hz -gt 1) { $hz } else { 0 }) }
            finally { [void][XiaohuDisplay.Native]::ReleaseDC([IntPtr]::Zero, $dc) }
        }
    } catch { }
    return 0
}

# Unknown adapters keep the existing launcher defaults.
function Test-CardWithoutDlss([string]$Name) {
    return $Name -match 'Radeon|\bAMD\b|Intel|GeForce GTX|GeForce GT\s'
}

# A GeForce GTX 16: it draws the whole world of the game, but has neither DLSS nor ray tracing.
function Test-Gtx16Card([string]$Name) {
    return [bool]($Name -match '\bGTX\s*16\d\d')
}

# Whether a GTX 16 is started as every other card that scales its picture with AMD's FSR: the render scale the player saved,
# XeSS and frame generation (FSR 3, 2x) count there. On unless XIAOHU_GTX16_FSR (alias VICTORY_) is 0: as until 3.5.2, where
# the saved scale became 0.5 and frame generation went off at every start. $Menu: the lines of victory-settings.txt.
function Test-Gtx16Fsr([string]$Name, $Menu, $More) {
    return (Test-Gtx16Card $Name) -and (Get-NamedLine 'GTX16_FSR' $Menu $More) -notin '0', 'off', 'false', 'no'
}

# Cards on which ray tracing is on where nobody chose (victory.exe's rule, hwrt_policy.rs): RTX 50 and Blackwell workstation cards.
function Test-RtOnByItself([string]$Name) {
    return [bool]($Name -match 'Blackwell' -or ($Name -match 'RTX 50' -and $Name -notmatch 'Quadro|RTX 5000|\bAda\b'))
}

# What ray tracing is where nobody chose, for the words beside "Default": 'on', 'off', or '' where the card (or for Native an RTX 50's
# memory) is not known. The engines' own rules: Classic's hwrt_policy.rs (an RTX 50 of any size) and Native's settings\classic.rs, `rays`
# (an RTX 50 of 11 GiB or more; $NewLook: the launcher starts a new player without them). In mode 16 both start without.
# $DefaultWord: what the player wrote as XIAOHU_HW_RT_DEFAULT, which Classic alone reads.
$NativeRaysLeastMB = 11264
function Get-RtDefault([string]$Engine, [string]$Name, [int64]$CardMB = 0, [string]$Mode = '', [bool]$NewLook = $false, [string]$DefaultWord = '') {
    if ($Name -notmatch 'NVIDIA|GeForce|Quadro|Radeon|\bAMD\b|\bIntel\b|\bArc\b') { return '' }
    if ($Mode -eq '16' -or -not (Test-RtOnByItself $Name)) { return 'off' }
    if ($Engine -ine 'native') { return $(if ($DefaultWord.Trim() -in '0', 'off', 'false', 'no') { 'off' } else { 'on' }) }
    if ($NewLook) { return 'off' }
    if ($CardMB -le 0) { return '' }
    return $(if ($CardMB -ge $NativeRaysLeastMB) { 'on' } else { 'off' })
}

# What a player with such a card is told at the start where its memory is tight: under 10 GB of its own, or the 12 GB profile
# ($Card12: Series X). '' for every other card, and where its memory is not known (0).
function Get-RtOnByItselfNote([string]$Name, [int64]$CardMB, [bool]$Card12) {
    if (-not (Test-RtOnByItself $Name) -or $CardMB -le 0) { return '' }
    if ($CardMB -lt $card8BelowMB) {
        return "Ray tracing is on by itself on RTX 50 cards and takes about 430 MB of this card's $CardMB MB. If textures stay soft or the game stutters, set Ray Tracing to Off in the F1 menu or the launcher."
    }
    if ($Card12) {
        return '12 GB profile note: ray tracing is on by itself on RTX 50 cards. With Series X it adds about 470 MB and may exceed a 10-10.8 GB Windows VRAM budget. If you see stutter or VRAM warnings, set Ray Tracing to Off or switch to Mode 3 (Series S).'
    }
    return ''
}

# An AMD Radeon card, by adapter name (Darner `8796899`, GPL-3.0-or-later).
function Test-AmdCard([string]$Name) {
    return [bool]($Name -and ($Name -match 'Radeon|^AMD\s|\bAMD\b'))
}

# "Faster on Radeon" is on where nobody chose (victory.exe: amdgen::faster_by_series, by the card's number): RX 6000, 7000, 9000
# and their relatives.
function Test-RadeonFastByItself([string]$Name) { return (Test-AmdFsr4Card $Name) }

# What ended an earlier run with "Faster on Radeon" on this PC, as victory.exe wrote it down (dred_after_hang.rs): 'card' (of
# whichever version, and of an RX 6000 without it too), 'start' (of this version), or '' for nothing. It is off by itself then.
function Get-RadeonFastEnded($Menu, [string]$Repo) {
    try {
        $data = Get-GameDataDir $Menu $Repo
        if (-not $data) { return '' }
        $file = Join-Path $data 'radeon-fast-off.marker'
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { return '' }
        $lines = @([IO.File]::ReadAllLines($file) | ForEach-Object { $_.Trim() })
        if ($lines -ccontains 'why=card') { return 'card' }
        return $(if ($lines -ccontains "version=$(Get-XiaohuVersion $Repo)") { 'start' } else { '' })
    } catch { return '' }
}
function Get-RadeonFastNote([string]$Ended) {
    if (-not $Ended) { return '' }
    $why = if ($Ended -eq 'card') { 'the graphics card stopped in an earlier run' } else { 'the last start with it ended before the game ran' }
    return "Faster on Radeon is off by itself: $why. Turn it on in the F1 menu or the launcher to try it again."
}

# An Intel GPU (Arc discrete/integrated, Iris, UHD), by adapter name.
function Test-IntelCard([string]$Name) {
    if (-not $Name) { return $false }
    if (Test-AmdCard $Name) { return $false }
    if ($Name -match 'NVIDIA|GeForce|Quadro|TITAN|Tesla') { return $false }
    return [bool]($Name -match '\bIntel\b|\bArc(?:\(TM\))?\s+(?:Pro\b|Mobile\b|Graphics\b|[AB]\d{2,3}M?\b|1[34]0[VT]\b)')
}

# An NVIDIA card, by adapter name or vendor string.
function Test-NvidiaCard([string]$Name) {
    if (-not $Name) { return $false }
    if (Test-AmdCard $Name) { return $false }
    if ($Name -match '\bIntel\b') { return $false }
    return [bool]($Name -match 'NVIDIA|GeForce|Quadro|RTX|GTX|TITAN|Tesla')
}

# Windows OS build number (e.g. 19045 on Windows 10, 22631 on Windows 11), or 0 when unreadable.
function Get-WindowsBuildNumber {
    try {
        $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
        if ($cv -and "$($cv.CurrentBuild)" -match '^\d+$') { return [int]$cv.CurrentBuild }
        if ($cv -and "$($cv.CurrentBuildNumber)" -match '^\d+$') { return [int]$cv.CurrentBuildNumber }
    }
    catch { }
    try {
        $b = [int][Environment]::OSVersion.Version.Build
        if ($b -gt 0) { return $b }
    }
    catch { }
    return 0
}

# Parses an NVIDIA driver version string in either Windows WDDM form (`32.0.16.2147` -> last 5 digits `621.47`)
# or NVIDIA dotted form (`621.47`). Returns @{ Value; Major; Minor; Text } or $null when unreadable.
function ConvertTo-NvidiaDriverVersion([string]$Raw) {
    $s = if ($null -ne $Raw) { "$Raw".Trim() } else { '' }
    if (-not $s) { return $null }
    if ($s -match '^\d+\.\d+\.(\d+)\.(\d+)$') {
        $c = [int]$Matches[1]
        $d = [int]$Matches[2]
        if ($c -lt 10 -or $c -gt 99 -or $d -lt 0 -or $d -ge 10000) { return $null }
        $val = ($c - 10) * 10000 + $d
        if ($val -lt 10000) { return $null }
        $major = [int][math]::Floor($val / 100)
        $minor = $val % 100
        return @{ Value = $val; Major = $major; Minor = $minor; Text = ('{0}.{1:D2}' -f $major, $minor) }
    }
    if ($s -match '^(\d{3,4})\.(\d{2})$') {
        $major = [int]$Matches[1]
        $minor = [int]$Matches[2]
        $val = $major * 100 + $minor
        return @{ Value = $val; Major = $major; Minor = $minor; Text = ('{0}.{1:D2}' -f $major, $minor) }
    }
    return $null
}

# Pure check for NVIDIA driver update advice as a function of (WindowsBuild, CardName, DriverVersion).
# Windows 10 (< 22000) + NVIDIA < $MinVersion -> Kind='ask' (launcher notice, console prompt, readiness line, report line).
# Windows 11 (>= 22000) + NVIDIA < $MinVersion -> Kind='soft' (readiness line only).
# AMD/Intel, up-to-date drivers, or unreadable build/version -> Kind='none'.
function Get-NvidiaDriverAdvice([int]$WindowsBuild, [string]$CardName, [string]$DriverVersion, [string]$MinVersion = '') {
    $minRaw = if ($MinVersion) { $MinVersion } else { $nvidiaMinDriverVersion }
    $minParsed = ConvertTo-NvidiaDriverVersion $minRaw
    $minText = if ($minParsed) { $minParsed.Text } else { $minRaw }
    $url = $nvidiaDriverDownloadUrl
    $out = @{
        Kind          = 'none'
        DriverVersion = ''
        MinVersion    = $minText
        WindowsBuild  = $WindowsBuild
        IsWindows10   = ($WindowsBuild -gt 0 -and $WindowsBuild -lt 22000)
        NoticeText    = ''
        ReadinessLine = ''
        ReportLine    = ''
        DownloadUrl   = $url
    }
    if ($WindowsBuild -le 0 -or -not $minParsed) { return $out }
    if (-not (Test-NvidiaCard $CardName)) { return $out }
    $parsed = ConvertTo-NvidiaDriverVersion $DriverVersion
    if (-not $parsed) { return $out }
    $out.DriverVersion = $parsed.Text
    if ($parsed.Value -ge $minParsed.Value) { return $out }
    if ($out.IsWindows10) {
        $msg = "Your NVIDIA driver is $($parsed.Text). On Windows 10 drivers older than $minText cause flickering textures in this game. Please update your driver."
        $out.Kind = 'ask'
        $out.NoticeText = $msg
        $out.ReadinessLine = $msg
        $out.ReportLine = "Advice: NVIDIA driver $($parsed.Text) on Windows 10 is older than ${minText}: update it (flickering textures)"
    } else {
        $out.Kind = 'soft'
        $out.ReadinessLine = "NVIDIA driver $($parsed.Text): a newer one ($minText or later) is recommended"
    }
    return $out
}

# Prints the Windows 10 NVIDIA driver notice once in the console path and waits for Enter when interactive.
function Show-ConsoleNvidiaDriverAdvice($Advice) {
    if (-not $Advice -or $Advice.Kind -ne 'ask') { return $false }
    Write-Host ''
    Write-Host $Advice.NoticeText -ForegroundColor Yellow
    Write-Host "Download: $($Advice.DownloadUrl)" -ForegroundColor Yellow
    Write-Host ''
    $interactive = $false
    try { $interactive = [Environment]::UserInteractive -and (-not [Console]::IsInputRedirected) } catch { }
    if ($interactive) {
        try { $null = Read-Host 'Press Enter to continue' } catch { }
    }
    return $true
}

# An AMD RDNA 2 / 3 / 3.5 / 4 card that can use AMD's PC FidelityFX FSR 4 / FSR 3.1 upscaler and FSR 4 / FSR 3
# frame generation (Darner PR #53 `5345be7`/`295621e`, GPL-3.0-or-later). By the name Windows gives it:
# RX 6000, 7000, 9000, also those of laptops (RX 6600M, 6700S, 7600M XT); Radeon PRO W6000 and W7000 and
# AI PRO R9000; the graphics of processors (660M to 890M, 8060S). Not RX 5000 and before, nor FirePro W7000,
# nor the plain "Radeon Graphics", which can be any of them.
function Test-AmdFsr4Card([string]$Name) {
    if (-not (Test-AmdCard $Name)) { return $false }
    $clean = ($Name.ToUpperInvariant() -replace '[^A-Z0-9]+', ' ').Trim()
    $words = @($clean -split '\s+')
    for ($i = 0; $i -lt ($words.Count - 1); $i++) {
        if ($words[$i] -eq 'RX' -and $words[$i + 1] -match '^[679]\d{3}[MS]?$') { return $true }
        if ($words[$i] -eq 'PRO' -and $words[$i + 1] -match '^(W[67]\d{3}[MX]?|R9\d{3}[A-Z]?)$') { return $true }
    }
    foreach ($w in $words) {
        if ($w -match '^80\d{2}S$' -or $w -match '^(6[68]|7[468])0M$' -or $w -match '^8\d{2}M$') { return $true }
    }
    return $false
}

# An AMD card on which AMD's library offers FSR 4 frame generation: RX 9000 and AI PRO R9000. Elsewhere it is FSR 3.
function Test-AmdRdna4Card([string]$Name) {
    return (Test-AmdFsr4Card $Name) -and $Name -match '\bRX\s*9\d{3}|\bR9\d{3}'
}

function Test-NeedsFsrFiles([string]$Name, [string]$FgType) {
    if ($FgType -in 'fsr', 'fsr4' -or (Test-CardWithoutDlss $Name)) { return $true }
    if ($FgType -eq 'dlss' -or $FgType -eq 'vfg' -or $Name -notmatch 'NVIDIA|GeForce|Quadro') { return $false }
    # Match streamline::dlss_framegen_card, including workstation cards.
    return $Name -match 'Quadro' -or $Name -notmatch ' Ada|Blackwell|RTX PRO|RTX\s*(40|50)\d\d(?!\d)'
}

# Whether frame generation of this kind needs Windows' hardware-accelerated GPU scheduling on this card: only NVIDIA's
# DLSS Frame Generation does. AMD's (every AMD and Intel card, RTX 20/30 with `auto`) and MVFG run without it.
function Test-NeedsHags([string]$Name, [string]$FgType = 'auto') {
    return ($FgType -notin 'mvfg', 'vfg') -and -not (Test-NeedsFsrFiles $Name $FgType)
}

# NVIDIA VFG (`nvidia-vfx` 0.2.0.0) only ships Ada/Blackwell models, so `auto` on RTX 20/30 must NOT
# hijack to VFG; it keeps the DLSS-G probe (for user-modified SDK DLLs / MFG Unlocker) + AMD FSR 3 fallback.
# Explicit `vfg` in F1 / `-FgType vfg` remains available.
function Test-VfgAutoCard([string]$Name) {
    $null = $Name
    return $false
}

function Test-VfgFiles([string]$Dir) {
    if (-not $Dir) { return $false }
    foreach ($file in 'cudart64_12.dll', 'NVCVImage.dll', 'nvngxruntime.dll', 'NVVideoEffects.dll', 'nvVFXVideoFrameGeneration.dll') {
        if (-not (Test-Path -LiteralPath (Join-Path $Dir $file) -PathType Leaf)) { return $false }
    }
    return $true
}

function Get-VfgDir([string]$Repo) {
    if ($env:VICTORY_VFG_RUNTIME) { return $env:VICTORY_VFG_RUNTIME }
    $local = Join-Path $Repo 'nvidia-sdk\vfg'
    if (Test-VfgFiles $local) { return $local }
    foreach ($appHome in Get-SdkHomes) {
        $installed = Join-Path $appHome 'nvidia-sdk\vfg'
        if (Test-VfgFiles $installed) { return $installed }
    }
    return $local
}

function Test-FsrFiles([string]$Dir) {
    foreach ($file in 'amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll') {
        if (-not (Test-Path -LiteralPath (Join-Path $Dir $file) -PathType Leaf)) { return $false }
    }
    return $true
}

function Test-PcFsrFiles([string]$Dir) {
    if (-not (Test-FsrFiles $Dir)) { return $false }
    return (Test-Path -LiteralPath (Join-Path $Dir 'amd_fidelityfx_upscaler_dx12.dll') -PathType Leaf)
}

function Get-FsrDir([string]$Repo, [switch]$IncludeUpscaler) {
    if ($env:VICTORY_FIDELITYFX_DIR) { return $env:VICTORY_FIDELITYFX_DIR }
    if ($env:XIAOHU_FSR_PATH) { return $env:XIAOHU_FSR_PATH }
    $check = if ($IncludeUpscaler) { { param($d) Test-PcFsrFiles $d } } else { { param($d) Test-FsrFiles $d } }
    $local = Join-Path $Repo 'amd-sdk\FidelityFX\bin'
    if (& $check $local) { return $local }
    $binFsr = Join-Path $Repo 'bin\fsr'
    if (& $check $binFsr) { return $binFsr }
    foreach ($appHome in Get-SdkHomes) {
        $installed = Join-Path $appHome 'amd-fidelityfx'
        if (& $check $installed) { return $installed }
    }
    return $local
}

function Initialize-FsrFiles([string]$Name, [string]$FgType, [string]$Dir) {
    try {
        if (-not (Test-NeedsFsrFiles $Name $FgType)) { return }
        $needUpscaler = ($FgType -eq 'fsr4') -or (Test-AmdFsr4Card $Name) -or (Test-CardWithoutDlss $Name)
        $have = if ($needUpscaler) { Test-PcFsrFiles $Dir } else { Test-FsrFiles $Dir }
        if ($have) { return }
        Write-Host "Getting AMD's FidelityFX FSR 3.1 / FSR 4 upscaler and frame generation files (about 85 MB, once) ..."
        & (Join-Path $PSScriptRoot 'get-amd-fsr.ps1') -To $Dir
        $ok = if ($needUpscaler) { Test-PcFsrFiles $Dir } else { Test-FsrFiles $Dir }
        if (-not $ok) { throw 'A FidelityFX DLL is missing.' }
    } catch { Write-Host "Continuing without the AMD FidelityFX files: $_" }
}

# Hardware-accelerated GPU scheduling: 'on', 'default' (not set; on in Windows 11), 'off', or '' (not read).
# Localized powercfg output always includes the scheme GUID.
function Get-PlayPowerPlan {
    try {
        $line = & "$env:SystemRoot\System32\powercfg.exe" /getactivescheme 2>$null
        if ($LASTEXITCODE -eq 0 -and "$line" -match '\b[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}\b') { return $Matches[0] }
    } catch { }
}

function Set-PlayPowerPlan([guid]$Plan) {
    try {
        & "$env:SystemRoot\System32\powercfg.exe" /setactive $Plan.ToString() 2>&1 | Out-Null
        return ($LASTEXITCODE -eq 0)
    } catch { return $false }
}

# The power mode Windows runs now, not the one picked in its settings: 0 energy saver, 1 best power efficiency, 2 balanced,
# 3 to 5 faster ones; -1 not told (before Windows 10 1809, or no answer in $WaitMs). Since Windows 11 24H2 the energy saver
# can be on while the PC is plugged in. It then holds the processor's clock down, and neither the power plan nor the power
# mode that Get-LaunchReadings reads says so. Windows answers through a call back on a thread of its own.
function Get-EffectivePowerMode([int]$WaitMs = 500) {
    try {
        if (-not ('XiaohuPowerMode' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Threading;
public static class XiaohuPowerMode {
    delegate void Told(int mode, IntPtr context);
    [DllImport("powrprof.dll")] static extern int PowerRegisterForEffectivePowerModeNotifications(uint version, Told told, IntPtr context, out IntPtr handle);
    [DllImport("powrprof.dll")] static extern int PowerUnregisterFromEffectivePowerModeNotifications(IntPtr handle);
    static volatile int mode = -1;
    static readonly ManualResetEvent answered = new ManualResetEvent(false);
    // Kept for as long as the program runs: Windows may still be in it.
    static readonly Told told = delegate(int m, IntPtr c) { mode = m; answered.Set(); };
    public static int Now(int waitMs) {
        IntPtr handle;
        if (PowerRegisterForEffectivePowerModeNotifications(2, told, IntPtr.Zero, out handle) < 0) return -1;
        answered.WaitOne(waitMs);
        PowerUnregisterFromEffectivePowerModeNotifications(handle);
        return mode;
    }
}
'@ -ErrorAction Stop
        }
        return [int][XiaohuPowerMode]::Now($WaitMs)
    } catch { return -1 }
}

# Whether that mode holds the processor back though nothing the player can see says so: plugged in, and no warning of
# another kind about it (battery, power plan, power mode).
function Test-EnergySaverHolds([int]$Mode, [bool]$OnBattery, [bool]$PowerSaver) { return ($Mode -in 0, 1 -and -not $OnBattery -and -not $PowerSaver) }

function Get-WindowsPerfAdvice($Readings) {
    $plan = switch ([string](Get-PlayPowerPlan)) {
        '381b4222-f694-41f0-9685-ff5bb260df2e' { 'Balanced (try High performance on AC)' }
        'a1841308-3541-4fab-bc81-f71556f20b4a' { 'Power saver (try High performance on AC)' }
        '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c' { 'High performance' }
        '' { 'unknown' }
        default { 'custom' }
    }
    $game = Get-ItemPropertyValue 'HKCU:\Software\Microsoft\GameBar' AutoGameModeEnabled -ErrorAction SilentlyContinue
    $capture = Get-ItemPropertyValue 'HKCU:\Software\Microsoft\Windows\CurrentVersion\GameDVR' HistoricalCaptureEnabled -ErrorAction SilentlyContinue
    $gameMode = switch ($game) { 0 { 'off (try on)' } 1 { 'on' } default { 'Windows default/unknown' } }
    $recording = switch ($capture) { 1 { 'enabled (disable if unused)' } 0 { 'disabled' } default { 'Windows default/unknown' } }
    $hags = if ($Readings.Hags) { $Readings.Hags } else { 'unknown' }
    return "Windows gaming settings: plan=$plan | Game Mode=$gameMode | HAGS=$hags | Game Bar background capture=$recording"
}

function Get-HagsState {
    try {
        $v = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers' -Name HwSchMode -ErrorAction SilentlyContinue).HwSchMode
        $win11 = [Environment]::OSVersion.Version.Build -ge 22000
        if ($v -eq 2) { return 'on' }
        if ($null -eq $v) { if ($win11) { return 'default' } else { return 'off' } }
        return 'off'
    }
    catch { return '' }
}

# The channel a memory stick sits on, as the mainboard names it ('0/A': controller and letter), or '' where the names
# do not say it clearly. $Module: BankLabel and DeviceLocator of Win32_PhysicalMemory.
function Get-MemoryChannelKey($Module) {
    $text = "$($Module.BankLabel) $($Module.DeviceLocator)"
    $letters = @([regex]::Matches($text, '(?i)CHANNEL[\s_-]*([A-P])(?![A-Z])') | ForEach-Object { $_.Groups[1].Value.ToUpperInvariant() })
    $letters += @([regex]::Matches("$($Module.DeviceLocator)", '(?i)DIMM[\s_-]*([A-P])[\s_-]*\d') | ForEach-Object { $_.Groups[1].Value.ToUpperInvariant() })
    $letters = @($letters | Select-Object -Unique)
    if ($letters.Count -ne 1) { return '' }
    $controller = if ($text -match '(?i)CONTROLLER[\s_-]*(\d)') { $Matches[1] } else { '' }
    return "$controller/$($letters[0])"
}

# Memory in single channel: one stick, or all of them on one channel. '' when it is not so, or cannot be told: a slot
# without a clear name, soldered memory (LPDDR, or anything that is no DIMM or SODIMM). $Modules: Win32_PhysicalMemory.
function Get-MemoryChannelAdvice($Modules) {
    $sticks = @($Modules | Where-Object { $_ -and $_.Capacity -gt 0 })
    if (-not $sticks.Count) { return '' }
    # 8: DIMM, 12: SODIMM. 27 to 30 and 35: LPDDR to LPDDR5.
    if (@($sticks | Where-Object { [int]$_.FormFactor -notin 8, 12 -or [int]$_.SMBIOSMemoryType -in 27, 28, 29, 30, 35 }).Count) { return '' }
    $slow = 'so the processor reads memory at about half the speed it could: a busy city can get slower and less even.'
    if ($sticks.Count -eq 1) {
        $gb = [int][math]::Round([double]$sticks[0].Capacity / 1GB)
        return "RAM in single channel: this PC has one memory stick ($gb GB), $slow A second stick of the same kind helps (the mainboard's manual names the two slots to use)."
    }
    $keys = @($sticks | ForEach-Object { Get-MemoryChannelKey $_ })
    if ($keys -contains '' -or @($keys | Select-Object -Unique).Count -ne 1) { return '' }
    return "RAM in single channel: all $($sticks.Count) memory sticks sit on the same channel, $slow Move one: the mainboard's manual names the slots for two sticks (often the second and the fourth from the processor)."
}

# The running microcode from the registry's bytes ('Update Revision'): 4 bytes, or 8 with the number in the last 4.
function ConvertFrom-MicrocodeBytes($Bytes) {
    $b = @($Bytes)
    if ($b.Count -ge 8) {
        $high = [BitConverter]::ToUInt32([byte[]]$b[4..7], 0)
        if ($high) { return [int64]$high }
    }
    if ($b.Count -ge 4) { return [int64][BitConverter]::ToUInt32([byte[]]$b[0..3], 0) }
    return [int64]0
}

# Intel's desktop processors of the 13th and 14th generation (Family 6 Model 183 Stepping 1; not those of laptops, HX)
# need microcode 0x12F or newer (Intel advisory 000102331) against crashes and wear from too high a voltage. '' when all is well or not known.
$intelMicrocodeMin = 0x12F
function Test-IntelWearingProcessor([string]$Name, [string]$Identifier) {
    return [bool]($Identifier -match 'Family 6 Model 183 Stepping 1\b' -and $Name -match '(?i)\bi[579]-1[34]\d{3}(KF|KS|K|F)?(?![A-Z0-9])')
}
function Get-IntelMicrocodeAdvice([string]$Name, [string]$Identifier, [int64]$Microcode) {
    if ($Microcode -le 0 -or $Microcode -ge $intelMicrocodeMin) { return '' }
    if (-not (Test-IntelWearingProcessor $Name $Identifier)) { return '' }
    return ("Processor: this Intel processor of the 13th or 14th generation runs old microcode (0x{0:X}). Without Intel's fix (0x{1:X} or newer) such processors can crash games, most of all while shaders are prepared, and can wear out. Install the newest BIOS from the maker of your mainboard or PC." -f $Microcode, $intelMicrocodeMin)
}

# This PC's processor as Windows has it: Name, Identifier, Microcode (0: not readable). Never throws.
function Read-ProcessorIdentity {
    $o = @{ Name = ''; Identifier = ''; Microcode = [int64]0 }
    try {
        $cpuKey = 'HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0'
        $ask = { param($n) [Microsoft.Win32.Registry]::GetValue($cpuKey, $n, $null) }
        $o.Name = "$(& $ask 'ProcessorNameString')".Trim()
        $o.Identifier = "$(& $ask 'Identifier')"
        $o.Microcode = ConvertFrom-MicrocodeBytes (& $ask 'Update Revision')
    } catch { }
    return $o
}

# Windows 11's Smart App Control: $true when it is on (it refuses programs without a signature Windows knows), $false when
# off or only watching, $null not read.
function Test-SmartAppControl {
    try {
        $v = [Microsoft.Win32.Registry]::GetValue('HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\CI\Policy', 'VerifiedAndReputablePolicyState', $null)
        if ($null -eq $v) { return $null }
        return [int]$v -eq 1
    }
    catch { return $null }
}

# What the checks read: RAM Windows sees (MB), the memory in all that RAM and the page files can reach (MB; 0 not
# read), the page files' drives, the drive of %LOCALAPPDATA%, the game's drive ($GameDir), free MB of each drive, and
# GPU scheduling. The page files from the registry (PagingFiles): a set size reaches its largest size; one Windows
# manages (no sizes, 0 0, or ?:\) reaches 3x RAM, an eighth of its drive, or what is free, the least of them; never
# less than its size now. (Whether the game's drive is a spinning disk is not asked: Windows answers that through
# its storage WMI classes, over a second a drive, or a compiled call, a third of a second and more.)
function Get-LaunchReadings([string]$GameDir, [string]$CacheDir) {
    $r = @{ RamMB = [int64]0; CommitMB = [int64]0; TotalCommitMB = [int64]0; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = ''
        WindowsBuild = (Get-WindowsBuildNumber); DriverAdvice = $null; Cold = $null; OnBattery = $false; PowerSaver = $false; EnergySaver = $false
        MemoryChannel = ''; Microcode = ''; SmartAppControl = $null }
    $free = {
        param($d)
        if (-not $r.FreeMB.ContainsKey($d)) {
            try { $i = [IO.DriveInfo]::new($d); $r.FreeMB[$d] = if ($i.IsReady) { [int64]($i.AvailableFreeSpace / 1MB) } else { [int64]-1 } }
            catch { $r.FreeMB[$d] = [int64]-1 }
        }
        $r.FreeMB[$d]
    }
    try {
        Add-Type -AssemblyName Microsoft.VisualBasic -ErrorAction Stop
        $r.RamMB = [int64]([Microsoft.VisualBasic.Devices.ComputerInfo]::new().TotalPhysicalMemory / 1MB)
    }
    catch { }
    try {
        $os = Get-CimInstance Win32_OperatingSystem -OperationTimeoutSec 3 -ErrorAction Stop
        if ($os -and $os.TotalVirtualMemorySize -gt 0) {
            $r.TotalCommitMB = [int64]([math]::Floor([double]$os.TotalVirtualMemorySize / 1024))
        }
        if (-not $r.RamMB -and $os -and $os.TotalVisibleMemorySize -gt 0) {
            $r.RamMB = [int64]([math]::Floor([double]$os.TotalVisibleMemorySize / 1024))
        }
    }
    catch { }
    try {
        $list = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management' -Name PagingFiles -ErrorAction Stop).PagingFiles
        $reach = [int64]0
        foreach ($entry in @($list)) {
            if ("$entry" -notmatch '^\s*(\S+?\.sys)\s*(\d+)?\s*(\d+)?') { continue }
            $path = $Matches[1]; $init = [int64]"0$($Matches[2])"; $max = [int64]"0$($Matches[3])"
            if ($path.StartsWith('?:')) { $path = $env:SystemDrive + $path.Substring(2) }
            $drive = ([IO.Path]::GetPathRoot($path)).ToUpper()
            if ($r.PageDrives -notcontains $drive) { $r.PageDrives += $drive }
            $now = [int64]0
            try { $now = [int64]([IO.FileInfo]::new($path).Length / 1MB) } catch { }
            $roomMB = [math]::Max([int64]0, [int64](& $free $drive))
            if ($max -gt 0) { $can = [math]::Min($max, $now + $roomMB) }
            else {
                $eighth = [int64]0
                try { $eighth = [int64]([IO.DriveInfo]::new($drive).TotalSize / 1MB / 8) } catch { }
                $can = [math]::Min([math]::Min(3 * $r.RamMB, $now + $roomMB), $(if ($eighth -gt 0) { $eighth } else { $now + $roomMB }))
            }
            $reach += [math]::Max($now, $can)
            $null = $init
        }
        if ($r.RamMB -gt 0) { $r.CommitMB = $r.RamMB + $reach }
    }
    catch { }
    try {
        $r.DataDrive = ([IO.Path]::GetPathRoot($env:LOCALAPPDATA)).ToUpper()
        $null = & $free $r.DataDrive
    }
    catch { }
    try {
        if ($GameDir) { $r.GameDrive = ([IO.Path]::GetPathRoot([IO.Path]::GetFullPath($GameDir))).ToUpper(); $null = & $free $r.GameDrive }
    }
    catch { }
    $r.Hags = Get-HagsState
    try { $r.MemoryChannel = Get-MemoryChannelAdvice @(Get-CimInstance Win32_PhysicalMemory -OperationTimeoutSec 3 -ErrorAction Stop) } catch { }
    try {
        $cpu = Read-ProcessorIdentity
        $r.Microcode = Get-IntelMicrocodeAdvice $cpu.Name $cpu.Identifier $cpu.Microcode
    }
    catch { }
    $r.SmartAppControl = Test-SmartAppControl
    # Cold start: no pipeline library of the driver's yet (pipelines\host-pipelines.bin beside the shader cache, 1 MB
    # or more once a run has made some). $true, $false, or $null (no cache folder known). A new driver or a translator
    # change also makes pipelines again; neither is seen here.
    try {
        if ($CacheDir) {
            $lib = Join-Path $CacheDir 'pipelines\host-pipelines.bin'
            $created = Join-Path $CacheDir 'pipelines\created-pipelines.bin'
            $blobsDir = Join-Path $CacheDir 'pipelines\blobs'
            $shDir = Join-Path $CacheDir 'shaders'
            $hasLib = (Test-Path -LiteralPath $lib) -and ([IO.FileInfo]::new($lib).Length -ge 1MB)
            $hasV3 = (Test-Path -LiteralPath $created -PathType Leaf) -and (Test-Path -LiteralPath $blobsDir -PathType Container) -and (@(Get-ChildItem -LiteralPath $blobsDir -Directory -ErrorAction SilentlyContinue | Select-Object -First 1).Count -gt 0)
            $hasSh = (Test-Path -LiteralPath $shDir -PathType Container) -and (@(Get-ChildItem -LiteralPath $shDir -ErrorAction SilentlyContinue | Select-Object -First 1).Count -gt 0)
            $r.Cold = -not ($hasLib -or $hasV3 -or $hasSh)
        }
    }
    catch { }
    # On battery, or a power plan that saves power: GetSystemPowerStatus (through Windows Forms) and the active scheme
    # and Windows 11's power mode overlay in the registry. Power saver: a1841308-...; best power efficiency: 961cc777-...
    try {
        Add-Type -AssemblyName System.Windows.Forms -ErrorAction Stop
        $p = [System.Windows.Forms.SystemInformation]::PowerStatus
        $r.OnBattery = $p.PowerLineStatus -eq 'Offline' -and $p.BatteryChargeStatus -notmatch 'NoSystemBattery|Unknown'
    }
    catch { }
    try {
        $k = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes' -ErrorAction Stop
        $overlay = if ($r.OnBattery) { $k.ActiveOverlayDcPowerScheme } else { $k.ActiveOverlayAcPowerScheme }
        $r.PowerSaver = "$($k.ActivePowerScheme)" -like 'a1841308-3541-4fab-bc81-f71556f20b4a' -or "$overlay" -like '961cc777-2547-4f9d-8174-7d86181b8a7a'
    }
    catch { }
    if (-not $r.OnBattery -and -not $r.PowerSaver) { $r.EnergySaver = Test-EnergySaverHolds (Get-EffectivePowerMode) $false $false }
    return $r
}

# Parses XIAOHU_CARD6_PROFILE / VICTORY_CARD6_PROFILE (opt-in 6 GB card profile; default OFF).
function Test-Card6ProfileSwitch([string]$Raw = '') {
    $v = if ($Raw) { $Raw }
         elseif ($env:XIAOHU_CARD6_PROFILE) { $env:XIAOHU_CARD6_PROFILE }
         elseif ($env:VICTORY_CARD6_PROFILE) { $env:VICTORY_CARD6_PROFILE }
         else { '' }
    $t = "$v".Trim().ToLowerInvariant()
    return ($t -in @('1', 'on', 'true', 'yes'))
}

# Recommended NVIDIA driver shader heap (0x001ABC0F) size in MiB:
# 1024 MiB on 6 GB cards (< 7000 MB dedicated VRAM) to avoid wasting 1 GiB of scarce VRAM/commit,
# 2048 MiB on 8 GB+ or unknown cards (exact existing default).
function Get-RecommendedNvidiaShaderHeapMB([int64]$CardMB = 0) {
    if ($CardMB -gt 0 -and $CardMB -lt $card6BelowMB) { return 1024 }
    return 2048
}

# The size Fix-NVIDIA-ShaderHeap.cmd sets: the one named, else the one recommended for the card the game runs on ($Card, from
# Get-SelectedCard). Started by hand it set 2048 on every card. Not by a card that is only played ($Simulated): it stays.
function Resolve-NvidiaShaderHeapMB([bool]$Named, [int]$MB, $Card, [bool]$Simulated) {
    if ($Named -or $Simulated -or -not $Card -or -not (Test-NvidiaCard "$($Card.Name)")) { return $MB }
    return [int](Get-RecommendedNvidiaShaderHeapMB ([int64]$Card.DedicatedMB))
}

# Canonical opt-in 6 GB VRAM profile settings bundle (applied ONLY when the player opts in via
# the launcher's 6 GB card profile button or XIAOHU_CARD6_PROFILE=1 / VICTORY_CARD6_PROFILE=1).
# Nothing changes for players who do not opt in.
function Get-Card6ProfileSettings {
    return [ordered]@{
        XIAOHU_CARD6_PROFILE  = '1'
        VICTORY_MENU_CONSOLE  = 'series-s'
        VICTORY_HW_RT         = '0'
        VICTORY_MENU_FRAMEGEN = '0'
        XIAOHU_TEXTURE_DETAIL = '1'
        XIAOHU_STREAM_BUDGET  = '2500'
        VICTORY_MENU_DLSS     = 'performance'
    }
}

# Dedicated VRAM advice for 6 GB (< 7000 MB) and 8 GB (7000..9999 MB) cards; returns '' for 10 GB+ or unknown.
function Get-VramCardAdvice([int64]$CardMB, [bool]$Card8On, [string]$Card8How, [bool]$Card6On = $false) {
    if ($CardMB -le 0 -or $CardMB -ge $card8BelowMB) { return '' }
    $budget = [int64][math]::Floor($CardMB * 7 / 8)
    $c8State = if ($Card8On) { 'on' } else { 'off' }
    if ($CardMB -lt $card6BelowMB) {
        $c6State = if ($Card6On) { 'on' } else { 'off (opt-in: 6 GB VRAM profile button in launcher, or XIAOHU_CARD6_PROFILE=1)' }
        # What Windows leaves a game (84 percent, as XIAOHU_SIMULATE_VRAM_MB takes it) and what this one needs as
        # a Series S at 1080p with DLSS at 0.5, ray tracing and frame generation off, standing in the city.
        $leaves = [int64][math]::Floor($CardMB * 84 / 100)
        $needs = 5400
        if ($CardMB -lt $cardOwnBelowMB) {
            return "The graphics have $CardMB MB of memory of their own: integrated graphics take the rest from the PC's memory. What helps most: 1280x720 output (XIAOHU_RESOLUTION=1280x720), Series S, ray tracing off, frame generation off. The 8 GB profile is $c8State $Card8How."
        }
        if ($CardMB -lt $card4BelowMB) {
            return "The card has $CardMB MB of its own memory (4 GB class): too little for this game. It needs about $needs MB at 1080p with everything off, and Windows leaves it about $leaves MB: expect low and uneven frame rates. What helps most: 1280x720 output (XIAOHU_RESOLUTION=1280x720), Series S, ray tracing off, frame generation off, no other program on the card; keep stream budget at 2500 MB (never below 2500) and NVIDIA shader heap at 1024 MiB. The 8 GB profile is $c8State $Card8How."
        }
        return "The card has $CardMB MB of its own memory (6 GB class). Windows leaves the game about $leaves MB of it, and at 1080p the game needs about $needs MB with ray tracing and frame generation off: a part of it then lies in the PC's memory, and busy streets can stutter more than on 8 GB. For 6 GB stability: turn ray tracing off first, turn frame generation off (DLSS frame generation takes about 500 MB), use Series S 1080p with Performance scale (0.5), never Series X, close browsers and other programs that use the card, keep stream budget at 2500 MB (XIAOHU_STREAM_BUDGET=2500; never below 2500), and set NVIDIA shader heap to 1024 MiB (not 2048 MiB). Texture Detail 1 level down (XIAOHU_TEXTURE_DETAIL=1) frees only about 40 MB: try it last. 6 GB card profile: $c6State. The 8 GB profile is $c8State $Card8How."
    }
    return "The card has $CardMB MB of its own memory (8 GB class, under 10 GB; game budget about $budget MB, less what other programs hold). Close other GPU apps, prefer Series S 1080p with Performance scale (0.5), turn ray tracing off first if VRAM fills or stutters, keep frame generation at 2x max (or off if VRAM stays tight), step Texture Detail down 1 level (F1 > Picture / XIAOHU_TEXTURE_DETAIL=1) if textures sharpen late, and keep stream budget at 2500 MB or default. The 8 GB profile is $c8State $Card8How."
}

# launcher.power.energy_saver of locales\en.json, for a folder where no language file can be read.
$EnergySaverEnglish = 'Windows'' energy saver is on: it holds the processor back even while the PC is plugged in, and the game runs slower. Switch it off for playing (Settings > System > Power > Energy saver).'

# The lines to show (none when all is well). $R: Get-LaunchReadings. $CardMB: the card's own memory (0 not read).
# $Card8On, $Card8How: whether the 8 GB profile is on and how to change that, e.g. '(-NoCard8GB turns it off)'.
# $NeedsHags: whether the frame generation of this start needs GPU scheduling (Test-NeedsHags).
function Format-LaunchChecks($R, [bool]$FrameGen, [int64]$CardMB, [bool]$Card8On, [string]$Card8How, [bool]$Card6ProfileOn = $false, [bool]$NeedsHags = $true) {
    $lines = @()
    try {
        $gb = { param($mb) ([double]$mb / 1024).ToString('0.#', [Globalization.CultureInfo]::InvariantCulture) }
        if ($R.RamMB -gt 0 -and $R.RamMB -lt $checkRamMB) {
            $lines += "Memory: Windows sees $(& $gb $R.RamMB) GB of RAM, under 32 GB: the page file has to make up the rest: let RAM and page file reach about $checkCommitGB GB together, and expect more stutter than with 32 GB."
            if ($R.RamMB -lt $ram16BelowMB) {
                $lines += '16 GB RAM profile: use PLAY_16GB.cmd (or add VICTORY_RAM16_PROFILE=1 in victory-settings.txt) for Series S, frame generation off and lower memory caps; keep a 40 GB page file on an SSD.'
            }
        }
        $commitLimitMB = if ($R.TotalCommitMB -gt 0 -and $R.CommitMB -gt 0) {
            [math]::Min([int64]$R.TotalCommitMB, [int64]$R.CommitMB)
        } elseif ($R.TotalCommitMB -gt 0) {
            [int64]$R.TotalCommitMB
        } else {
            [int64]$R.CommitMB
        }
        $ram16CommitLine = Get-Ram16CommitAdvisory ($R.RamMB / 1024) ($commitLimitMB / 1024)
        if ($ram16CommitLine) { $lines += $ram16CommitLine }
        if ($R.CommitMB -gt 0 -and $R.CommitMB -lt $checkCommitMB) {
            $lines += "RAM and page file together reach only about $(& $gb $R.CommitMB) GB. The game alone commits about 28 GB at a load; Windows and other programs come on top, so RAM and page file together should reach about $checkCommitGB GB: make the page file at least $checkCommitGB GB less the RAM (here: $([math]::Ceiling(($checkCommitMB - $R.RamMB) / 1024)) GB), or let Windows manage it on a drive with 40 GB free."
        }
        if ($R.SmartAppControl -eq $true) {
            $lines += "Smart App Control is on: Windows can refuse to start the game's program (victory.exe), which has no signature Windows knows. If the game does not start, look in Windows Security > App & browser control > Smart App Control settings."
        }
        if ($R.Microcode) { $lines += [string]$R.Microcode }
        if ($R.MemoryChannel) { $lines += [string]$R.MemoryChannel }
        foreach ($d in @(@($R.PageDrives) + @($R.DataDrive) + @($R.GameDrive) | Where-Object { $_ } | Select-Object -Unique)) {
            $mb = $R.FreeMB[$d]
            if ($null -eq $mb -or $mb -lt 0 -or $mb -ge $checkFreeMB) { continue }
            $what = @()
            if (@($R.PageDrives) -contains $d) { $what += 'the page file (it may need to grow)' }
            if ($R.DataDrive -eq $d) { $what += "the game's caches, saves and logs (%LOCALAPPDATA%)" }
            if ($R.GameDrive -eq $d) { $what += "the game's folder" }
            $lines += "Drive $($d.TrimEnd('\')) has only $(& $gb $mb) GB free, under 10 GB, and holds $($what -join ' and '): free at least 10 GB there."
        }
        if ($CardMB -gt 0 -and $CardMB -lt $card8BelowMB) {
            $vramAdvice = Get-VramCardAdvice $CardMB $Card8On $Card8How $Card6ProfileOn
            if ($vramAdvice) { $lines += $vramAdvice }
            if ($CardMB -lt $card6BelowMB -and $FrameGen -and -not $Card6ProfileOn) {
                $lines += '6 GB card + frame generation: turn ray tracing off first and turn frame generation off to avoid VRAM overflow stutter or crashes (use the opt-in 6 GB VRAM profile button in This PC / Settings, or set XIAOHU_CARD6_PROFILE=1).'
            }
        }
        if ($FrameGen -and $NeedsHags -and $R.Hags -eq 'off') {
            $lines += 'Hardware-accelerated GPU scheduling is off: frame generation will not work until it is on (Settings > System > Display > Graphics).'
        }
        if ($R.OnBattery) {
            $lines += 'This PC runs on battery: plug it in (on battery the card and processor are held back).'
        }
        if ($R.PowerSaver) {
            $lines += 'Windows saves power (power saver, or best power efficiency): choose Best performance (Settings > System > Power & battery).'
        }
        if ($R.EnergySaver) {
            $lines += Get-LauncherText 'launcher.power.energy_saver' $EnergySaverEnglish
        }
        if ($R.NvHeap -and $R.NvHeap.NeedsFix -and $R.NvHeap.Detail) {
            $lines += [string]$R.NvHeap.Detail
        }
        if ($R.DriverAdvice -and $R.DriverAdvice.ReadinessLine) {
            $lines += [string]$R.DriverAdvice.ReadinessLine
        }
        if ($R.Cold -eq $true) { $lines += $coldStartLine }
    }
    catch { }
    return $lines   # callers wrap it in @(): none, one or more lines
}

# Reads recorded 64-hex lowercase shader keys from <cache>\pipelines\preloaded-keys.txt (deduplicated).
function Read-PreloadedShaderKeys([string]$PreloadedFile) {
    $keys = New-Object System.Collections.Generic.List[string]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::Ordinal)
    try {
        if (-not $PreloadedFile -or -not (Test-Path -LiteralPath $PreloadedFile -PathType Leaf)) { return @() }
        $text = [IO.File]::ReadAllText($PreloadedFile, [Text.Encoding]::UTF8)
        if ($text.Length -gt 0 -and [int]$text[0] -eq 0xFEFF) { $text = $text.Substring(1) }
        foreach ($raw in ($text -split '\r?\n')) {
            $t = "$raw".Trim()
            if ($t -match '^[0-9a-fA-F]{64}$') {
                $low = $t.ToLowerInvariant()
                if ($seen.Add($low)) { $keys.Add($low) }
            }
        }
    }
    catch { }
    return @($keys)
}

# The bytes of a file that a virus scanner or a sync program may hold for a moment: asked again after short pauses, as
# victory.exe does (crates\xiaohu-core\src\host_files.rs). Any other error, and a file held for longer, throws as before.
function Read-HeldFile([string]$Path) {
    foreach ($ms in 2, 4, 8, 16, 32, 64, 128, 256) {
        try { return , [IO.File]::ReadAllBytes($Path) }
        catch {
            $code = $_.Exception.GetBaseException().HResult -band 0xFFFF
            if ($code -notin 5, 32, 33) { throw }
            Start-Sleep -Milliseconds $ms
        }
    }
    return , [IO.File]::ReadAllBytes($Path)
}

# Decodes victory-settings.txt bytes safely: UTF-16LE/BE by BOM, UTF-8 BOM stripped, else plain UTF-8.
# Avoids PowerShell 5.1 Get-Content dropping line 1 on UTF-8 BOM or mangling UTF-16 files.
function Read-VictorySettingsText([string]$Path, [hashtable]$Info = $null) {
    if ($null -ne $Info) { $Info.Bom = $false; $Info.Exists = $false; $Info.Encoding = 'utf8' }
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return '' }
    if ($null -ne $Info) { $Info.Exists = $true }
    $bytes = Read-HeldFile $Path
    if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFF -and $bytes[1] -eq 0xFE) {
        if ($null -ne $Info) { $Info.Bom = $true; $Info.Encoding = 'utf16le' }
        return [Text.Encoding]::Unicode.GetString($bytes, 2, $bytes.Length - 2)
    }
    if ($bytes.Length -ge 2 -and $bytes[0] -eq 0xFE -and $bytes[1] -eq 0xFF) {
        if ($null -ne $Info) { $Info.Bom = $true; $Info.Encoding = 'utf16be' }
        return [Text.Encoding]::BigEndianUnicode.GetString($bytes, 2, $bytes.Length - 2)
    }
    $start = 0
    if ($bytes.Length -ge 3 -and $bytes[0] -eq 0xEF -and $bytes[1] -eq 0xBB -and $bytes[2] -eq 0xBF) {
        $start = 3
        if ($null -ne $Info) { $Info.Bom = $true; $Info.Encoding = 'utf8-bom' }
    }
    return (New-Object Text.UTF8Encoding($false)).GetString($bytes, $start, $bytes.Length - $start)
}

function Read-VictorySettingsLines([string]$Path, [hashtable]$Info = $null) {
    $text = Read-VictorySettingsText $Path $Info
    if ($text.Length -eq 0) { return @() }
    $lines = @($text -split "`n")
    if ($lines.Count -and $lines[$lines.Count - 1] -eq '') {
        $lines = @($lines | Select-Object -First ($lines.Count - 1))
    }
    return @($lines | ForEach-Object { $_ -replace "`r", '' })
}

# Reads VICTORY_* and XIAOHU_* KEY=VALUE lines from victory-settings.txt into a case-insensitive
# OrderedDictionary (uppercase keys, trimmed and matching outer quotes stripped, last line wins,
# empty value kept as explicit unset).
function Read-VictorySettingsMap([string]$Path) {
    $map = New-Object 'System.Collections.Specialized.OrderedDictionary' ([StringComparer]::OrdinalIgnoreCase)
    foreach ($line in (Read-VictorySettingsLines $Path)) {
        if ($line -match '^\s*((?:VICTORY|XIAOHU)_[A-Z0-9_]+)\s*=(.*)$') {
            $k = $Matches[1].ToUpperInvariant()
            $v = $Matches[2].Trim()
            if ($v.Length -ge 2 -and (($v.StartsWith('"') -and $v.EndsWith('"')) -or ($v.StartsWith("'") -and $v.EndsWith("'")))) {
                $v = $v.Substring(1, $v.Length - 2)
            }
            $map[$k] = $v
        }
    }
    return $map
}

# Deterministic 64-hex shader key fallback for Xiaohu v3 binaries (victory.exe) when `shader-key`
# subcommand is not compiled in: hashes the engine binary identity and relevant victory-settings.txt lines.
function Get-FallbackShaderKey([string]$ExePath, [string]$SettingsFile) {
    $fi = Get-Item -LiteralPath $ExePath -ErrorAction Stop
    $parts = New-Object System.Collections.Generic.List[string]
    $parts.Add("xiaohu-v3-shader-key")
    $parts.Add("$($fi.Name.ToLowerInvariant())|$($fi.Length)|$([DateTimeOffset]$fi.LastWriteTimeUtc).ToUnixTimeSeconds()")
    if ($SettingsFile -and (Test-Path -LiteralPath $SettingsFile -PathType Leaf)) {
        $lines = @(Read-VictorySettingsLines $SettingsFile | Where-Object { $_ -match '^\s*(?:VICTORY|XIAOHU)_[A-Z0-9_]+\s*=' } | Sort-Object)
        foreach ($l in $lines) { $parts.Add($l.Trim()) }
    }
    $sha = [Security.Cryptography.SHA256]::Create()
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes(($parts -join "`n"))
        return (([BitConverter]::ToString($sha.ComputeHash($bytes))).Replace('-', '').ToLowerInvariant())
    } finally { $sha.Dispose() }
}

# Merges the AMD breakable-glass alpha prepass hash (cad3ecfdcdcf2a7d) into VICTORY_LEAVE_OUT and,
# when XIAOHU_LEAVE_OUT is already set in $Settings or the environment, into XIAOHU_LEAVE_OUT too so
# XIAOHU_-first lookup keeps both the player's hashes and the AMD workaround.
function Merge-AmdGlassLeaveOut([hashtable]$Settings, [bool]$AmdCard, [string]$EnvXiaohuLeaveOut = '', [string]$EnvXiaohuGlass = '', [string]$EnvVictoryGlass = '') {
    if (-not $AmdCard) { return }
    if ($EnvXiaohuGlass -eq '1' -or $Settings['XIAOHU_AMD_GLASS_PREPASS'] -eq '1' -or $EnvVictoryGlass -eq '1' -or $Settings['VICTORY_AMD_GLASS_PREPASS'] -eq '1') { return }
    $curLeave = "$($Settings['VICTORY_LEAVE_OUT'])".Trim()
    $parts = @($curLeave -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
    if (-not ($parts | Where-Object { $_.Equals('cad3ecfdcdcf2a7d', [StringComparison]::OrdinalIgnoreCase) })) {
        $Settings['VICTORY_LEAVE_OUT'] = if ($parts.Count) { ($parts + 'cad3ecfdcdcf2a7d') -join ',' } else { 'cad3ecfdcdcf2a7d' }
    }
    $curXiaohuLeave = if ($Settings.ContainsKey('XIAOHU_LEAVE_OUT')) { "$($Settings['XIAOHU_LEAVE_OUT'])".Trim() } else { "$EnvXiaohuLeaveOut".Trim() }
    if ($curXiaohuLeave) {
        $xParts = @($curXiaohuLeave -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        if (-not ($xParts | Where-Object { $_.Equals('cad3ecfdcdcf2a7d', [StringComparison]::OrdinalIgnoreCase) })) {
            $Settings['XIAOHU_LEAVE_OUT'] = ($xParts + 'cad3ecfdcdcf2a7d') -join ','
        }
    }
}
# The VICTORY_ names a start from play-foxhound.ps1 leaves in the environment; it clears every other ($paths there: the
# launcher's self test compares the two lists).
$VictoryNamesKept = 'VICTORY_REPORT_DETAILS', 'VICTORY_RAM16_PROFILE', 'VICTORY_WARM_GRAPHICS_CAP', 'VICTORY_CONFIG', 'VICTORY_HOME', 'VICTORY_LOG', 'VICTORY_ADAPTER', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_PIPELINE_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_STREAMLINE_DIR', 'VICTORY_FIDELITYFX_DIR', 'VICTORY_VFG_RUNTIME', 'VICTORY_FG_NO_8GB_CAP', 'VICTORY_HW_RT', 'VICTORY_HW_RT_DEFAULT', 'VICTORY_HW_RT_FORCE_RTX50', 'VICTORY_CARD_BUDGET', 'VICTORY_SIMULATE_VRAM_MB'

# Puts into $Psi, a start of victory.exe for `shader-key` or `preload`, what play-foxhound.ps1 hands to the game and what
# enters the names of the shaders. Without it the window prepared shaders under names the game never asked for: every one
# was translated a second time at the first start, and the window said "Shaders changed" again after each game.
# The same rules as there, not friendlier ones: switches left over in this window's environment under a VICTORY_ name do
# not count, VICTORY_NAN_SCRUB is 1, and a line in victory-settings.txt goes over both. Every line is handed on, not left
# to victory.exe: that drops a XIAOHU_ line where the environment has the switch under its VICTORY_ name, as
# VICTORY_NAN_SCRUB always is. The names themselves stay as they are, so what is on the disk stays good.
# -Ram16: for a start of the 16 GB profile. $GpuName: the card, where the caller knows it (else it is read here).
function Set-ShaderKeyEnv([Diagnostics.ProcessStartInfo]$Psi, [string]$SettingsFile = '', [string]$Repo = '', [switch]$Ram16, [string]$GpuName = '') {
    $ev = $Psi.EnvironmentVariables
    $map = Read-VictorySettingsMap $SettingsFile
    $saved = { param($k) if ($map.Contains($k)) { "$($map[$k])".Trim() } else { '' } }
    # Set by this launcher itself for the start in hand.
    $own = 'VICTORY_MENU_FILE', 'VICTORY_PRELOAD_USED'
    foreach ($k in @($ev.Keys)) {
        if ($k -like 'VICTORY_*' -and $VictoryNamesKept -notcontains $k -and $own -notcontains $k) { [void]$ev.Remove($k) }
    }
    if (-not $map.Contains('VICTORY_NAN_SCRUB')) { $ev['VICTORY_NAN_SCRUB'] = '1' }
    foreach ($k in $map.Keys) {
        # The menu's own and the test names never reach the game; the folders and the kind of build are this start's.
        if ($k -match '^(?:VICTORY|XIAOHU)_(?:MENU_|TEST_|(?:CACHE_DIR|GAME_DIR|DATA_DIR|ARCHIVE_PRECOMPILE|FIRST_USE_MANIFEST|PRELOAD_USED)$)') { continue }
        $v = & $saved $k
        if ($v) { $ev[$k] = $v }
    }
    if ($Ram16) {
        # Ray tracing stays off in the 16 GB profile unless the player chose it: PLAY_16GB.cmd's rule. A choice made in
        # the game's own settings.ini is read by victory.exe and wins over this.
        $rtNamed = @('XIAOHU_HW_RT', 'VICTORY_HW_RT', 'XIAOHU_HW_RT_DEFAULT', 'VICTORY_HW_RT_DEFAULT' |
            Where-Object { (& $saved $_) -or "$($ev[$_])".Trim() }).Count -gt 0
        if (-not $rtNamed) { $ev['XIAOHU_HW_RT_DEFAULT'] = '0' }
    }
    # Where the game's settings.ini lies: ray tracing chosen in the F1 menu may stand only there.
    $data = Get-GameDataDir $map $Repo
    if ($data) { $ev['XIAOHU_DATA_DIR'] = $data }
    $card = $GpuName
    if (-not $card) { $card = Get-CardOwnMB (Get-NamedLine 'ADAPTER' $map) -NameOnly }
    if (Test-AmdCard $card) {
        $s = @{}
        foreach ($k in 'VICTORY_LEAVE_OUT', 'XIAOHU_LEAVE_OUT', 'XIAOHU_AMD_GLASS_PREPASS', 'VICTORY_AMD_GLASS_PREPASS') {
            $v = & $saved $k
            if ($v) { $s[$k] = $v }
        }
        Merge-AmdGlassLeaveOut $s $true "$env:XIAOHU_LEAVE_OUT" "$env:XIAOHU_AMD_GLASS_PREPASS" "$env:VICTORY_AMD_GLASS_PREPASS"
        foreach ($k in 'VICTORY_LEAVE_OUT', 'XIAOHU_LEAVE_OUT') { if ($s.ContainsKey($k)) { $ev[$k] = $s[$k] } }
    }
}

# ---- What the player chose, against what a mode names ------------------------------------------------------------
# The F1 menu writes a choice into victory-settings.txt and into the game's settings.ini beside the saves. A new version's
# folder has no victory-settings.txt, and there the values every start names (a mode's, or the start script's own) went over
# the choice, as the game takes the environment before settings.ini. These are the rows a start names a value for; the others
# (sharpening, DLSS preset, ray tracing, V-Sync, ...) the game takes from settings.ini by itself. Names: under which
# victory-settings.txt, -More and the window know the row; Window: names of the window that a start would clear; Alias: a
# name the game asks for only after what a start sets, and the one it asks for first.
$ChoiceRows = @(
    @{ Key = 'upscaler'; What = 'upscaler'; Names = 'VICTORY_UPSCALER', 'XIAOHU_UPSCALER', 'VICTORY_PC_FSR', 'VICTORY_DLSS'; Window = @('VICTORY_UPSCALER'); Alias = @{} }
    @{ Key = 'upscaler_mode'; What = 'upscaler mode'; Names = 'VICTORY_MENU_DLSS', 'XIAOHU_UPSCALER_SCALE', 'VICTORY_UPSCALER_SCALE'; Window = @('VICTORY_UPSCALER_SCALE')
        Alias = @{ VICTORY_UPSCALER_SCALE = 'XIAOHU_UPSCALER_SCALE' } }
    @{ Key = 'frame_generation'; What = 'frame generation'; Window = @()
        Names = 'VICTORY_MENU_FRAMEGEN', 'XIAOHU_FRAME_GENERATION', 'VICTORY_FRAME_GENERATION', 'XIAOHU_FRAMEGEN', 'XIAOHU_FRAMEGEN_X', 'VICTORY_FRAMEGEN', 'VICTORY_FRAMEGEN_X', 'GTA6_FRAMEGEN_X'
        Alias = @{ VICTORY_FRAME_GENERATION = 'XIAOHU_FRAME_GENERATION' } }
    @{ Key = 'frame_generator'; What = 'frame generator'; Names = 'VICTORY_MENU_FG_TYPE', 'XIAOHU_FRAME_GENERATOR', 'VICTORY_FRAME_GENERATOR'; Window = @()
        Alias = @{ VICTORY_FRAME_GENERATOR = 'XIAOHU_FRAME_GENERATOR' } }
    @{ Key = 'frame_rate'; What = 'frame-rate cap'; Window = 'VICTORY_FRAME_RATE', 'VICTORY_FPS_CAP'
        Names = 'VICTORY_MENU_FPS', 'XIAOHU_FRAME_RATE', 'VICTORY_FRAME_RATE', 'VICTORY_FPS_CAP', 'XIAOHU_FRAME_INTERVAL_MS', 'VICTORY_FRAME_INTERVAL_MS', 'XIAOHU_FRAME_INTERVAL_US', 'VICTORY_FRAME_INTERVAL_US'
        Alias = @{ VICTORY_FRAME_RATE = 'XIAOHU_FRAME_RATE'; VICTORY_FPS_CAP = 'XIAOHU_FRAME_RATE' } }
    @{ Key = 'reflex'; What = 'Reflex'; Names = 'VICTORY_REFLEX', 'XIAOHU_REFLEX', 'VICTORY_REFLEX_BOOST', 'XIAOHU_REFLEX_BOOST'; Window = @('VICTORY_REFLEX') }
    @{ Key = 'mnk_mode'; What = 'mouse and keyboard'; Names = 'VICTORY_MNK', 'XIAOHU_CONTROLS', 'VICTORY_CONTROLS'; Window = @() }
    # Here for their names in the window alone.
    @{ Key = ''; What = 'sharpening'; Names = 'VICTORY_NIS_SHARPEN', 'XIAOHU_SHARPENING'; Window = @('VICTORY_NIS_SHARPEN') }
    @{ Key = ''; What = 'DLSS preset'; Names = 'VICTORY_DLSS_PRESET', 'XIAOHU_DLSS_PRESET'; Window = @('VICTORY_DLSS_PRESET') }
)

# The lines of victory-settings.txt the F1 menu writes for a choice of settings.ini, as victory_writes_for_opt has them
# (crates\xiaohu-hle\src\settings.rs); none for "default" and for what is no choice. A number there is the choice's own.
function Get-LinesOfIniChoice([string]$Key, [string]$Value) {
    $v = $Value.Trim().ToLowerInvariant()
    $number = 0.0
    $isNumber = [double]::TryParse($v, [Globalization.NumberStyles]::Float, [Globalization.CultureInfo]::InvariantCulture, [ref]$number)
    $words = @(switch ($Key) {
            'upscaler' { 'off', 'dlss', 'fsr', 'xess' }
            'frame_generation' { 'off', '2x', '3x', '4x', '5x', '6x' }
            'frame_generator' { '', 'dlss', 'fsr', 'mvfg' }
            'reflex' { 'off', 'on', 'boost' }
        })
    if ($isNumber -and $number -ge 0 -and $number -lt $words.Count -and $number -eq [math]::Floor($number)) { $v = $words[[int]$number] }
    $lines = [ordered]@{}
    switch ($Key) {
        'upscaler' {
            if ($v -eq 'off') { $lines['VICTORY_UPSCALER'] = ''; $lines['VICTORY_MENU_DLSS'] = 'off'; $lines['VICTORY_PC_FSR'] = '' }
            elseif ($v -in 'dlss', 'fsr', 'xess') { $lines['VICTORY_UPSCALER'] = $v; $lines['VICTORY_PC_FSR'] = $(if ($v -eq 'fsr') { '1' } else { '' }) }
        }
        'upscaler_mode' {
            # (By hand also "71%", as the menus show it.)
            if ($v -match '^(\d{2,3})\s*%$') { $number = [int]$Matches[1] / 100.0; $isNumber = $true }
            if ($isNumber) {
                foreach ($m in @(1.0, 'native'), @(0.77, 'ultra quality'), @((2.0 / 3), 'quality'), @(0.58, 'balanced'), @(0.5, 'performance'), @((1.0 / 3), 'ultra performance')) {
                    if ([math]::Abs($m[0] - $number) -lt 0.0001) { $v = $m[1] }
                }
            }
            $v = $v -replace '^ultra[_-]?(quality|performance)$', 'ultra $1'
            if ($v -in 'native', 'dlaa') { $lines['VICTORY_MENU_DLSS'] = 'dlaa' }
            elseif ($v -in 'ultra quality', 'quality', 'balanced', 'performance', 'ultra performance') { $lines['VICTORY_MENU_DLSS'] = $v.Replace(' ', '') }
            # (A percent of the slider between the modes.)
            elseif ($isNumber -and $number -ge 0.33 -and $number -lt 1) { $lines['VICTORY_MENU_DLSS'] = $number.ToString('0.####', [Globalization.CultureInfo]::InvariantCulture) }
        }
        'frame_generation' {
            if ($v -eq 'off') { $lines['VICTORY_MENU_FRAMEGEN'] = '0' }
            elseif ($v -match '^([2-6])x$') { $lines['VICTORY_MENU_FRAMEGEN'] = $Matches[1] }
        }
        'frame_generator' { if ($v -in 'dlss', 'fsr', 'mvfg') { $lines['VICTORY_MENU_FG_TYPE'] = $v } }
        'frame_rate' {
            if ($v -in 'uncapped', '1000') { $lines['VICTORY_MENU_FPS'] = '1000'; $lines['VICTORY_FRAME_INTERVAL_MS'] = '0' }
            elseif ($v -match '^[1-9]\d{1,2}$') { $lines['VICTORY_MENU_FPS'] = $v; $lines['VICTORY_FRAME_INTERVAL_MS'] = '' }
        }
        'reflex' { if ($v -in 'off', 'on', 'boost') { $lines['VICTORY_REFLEX'] = $v } }
        # (On is what every start has, and what the row says once it is put back.)
        'mnk_mode' { if ($v -in 'off', 'foxhound', 'mapper') { $lines['VICTORY_MNK'] = $(if ($v -eq 'off') { '0' } else { $v }) } }
    }
    return $lines
}

# The game's settings.ini as a start from here has it; '' where that cannot be made out.
function Get-TitleIniPath($Menu, [string]$Repo) {
    $path = "$env:XIAOHU_SETTINGS_INI".Trim().Trim('"')
    if ($path) { return $path }
    $data = Get-GameDataDir $Menu $Repo
    if ($data) { return (Join-Path $data '7952987A\settings.ini') }
    return ''
}

# The rows of the game's settings.ini, the last line of each; empty where there is no such file or it cannot be read.
function Read-GameIniRows($Menu, [string]$Repo) {
    $rows = @{}
    try {
        $path = Get-TitleIniPath $Menu $Repo
        if (-not $path) { return $rows }
        foreach ($l in ((Read-VictorySettingsText $path) -split "`n")) {
            if ($l -match '^\s*([a-z0-9_]+)\s*=([^;#]*)') { $rows[$Matches[1]] = $Matches[2].Trim().Trim('"').Trim() }
        }
    } catch { }
    # The Performance preset of older versions wrote an upscaler mode of its own there and kept the player's beside it. That
    # one is the player's, as long as the preset's still stands.
    if ($rows['performance_preset_backup'] -eq '1' -and $rows['upscaler_mode'] -eq 'ultra performance' -and $rows.ContainsKey('performance_preset_backup_upscaler_mode')) {
        $rows['upscaler_mode'] = $rows['performance_preset_backup_upscaler_mode']
    }
    return $rows
}

# Puts into $Menu (the lines of victory-settings.txt, as read) what the player chose elsewhere and a start would go over, so
# that everything after it takes the choice as one of that file. The file is not written. In this order, each only where the
# ones before say nothing of the row: the file (an empty line is "default", chosen last), -More, the window, settings.ini.
# $Skip: rows not to be taken from settings.ini. $Own: names an earlier start in this window set there itself, with their
# values: nobody's choice. $Window gets the names taken from the window. Returns what came from settings.ini, in words.
function Add-KeptChoices($Menu, $More, [hashtable]$Rows, [string[]]$Skip = @(), [hashtable]$Own = @{}, [hashtable]$Window = @{}) {
    $said = @()
    $byHand = { param($n) $v = "$([Environment]::GetEnvironmentVariable($n))".Trim(); if ($v -and "$($Own[$n])" -ne $v) { $v } }
    foreach ($row in $ChoiceRows) {
        $inFile = @($row.Names | Where-Object { $Menu.Contains($_) }).Count -gt 0
        $inMore = $More -and @($row.Names | Where-Object { "$($More[$_])".Trim() }).Count -gt 0
        # Of the VICTORY_ names of the window, which a start sets and clears, only those listed can be a choice.
        $inWindow = @($row.Names | Where-Object { $_ -notlike 'VICTORY_*' -and (& $byHand $_) }).Count -gt 0
        if (-not $inFile -and -not $inMore -and -not $inWindow) {
            $named = @($row.Window | Where-Object { & $byHand $_ })
            if ($named.Count) {
                $Window[$named[0]] = $true
                $Menu[$named[0]] = & $byHand $named[0]
                if ($row.Key -eq 'upscaler') { $lines = Get-LinesOfIniChoice 'upscaler' $Menu[$named[0]]; foreach ($k in $lines.Keys) { $Menu[$k] = $lines[$k] } }
            } elseif ($row.Key -and $Skip -notcontains $row.Key -and $Rows[$row.Key]) {
                $lines = Get-LinesOfIniChoice $row.Key $Rows[$row.Key]
                # The upscaler's "off" is said by the line of its mode: one the file has already was chosen later.
                if ($lines.Count -and -not @($lines.Keys | Where-Object { "$($Menu[$_])".Trim() }).Count) {
                    foreach ($k in $lines.Keys) { $Menu[$k] = $lines[$k] }
                    foreach ($n in $row.Names) { if ($Own[$n]) { Remove-Item "Env:$n" -ErrorAction SilentlyContinue } }
                    $said += "$($row.What) $($Rows[$row.Key])"
                }
            }
        }
        if ($null -ne $row.Alias -and -not $inWindow) {
            $on = @($row.Names | Where-Object { "$($Menu[$_])".Trim() })
            if ($on.Count -eq 1 -and $row.Alias[$on[0]]) { $Menu[$row.Alias[$on[0]]] = $Menu[$on[0]] }
            # FSR typed by hand without the line F1 writes beside it: the mode's DLSS went over it.
            if ($on.Count -eq 1 -and $on[0] -eq 'VICTORY_UPSCALER' -and $Menu['VICTORY_UPSCALER'] -in 'fsr', '2') { $Menu['VICTORY_PC_FSR'] = '1' }
        }
    }
    return $said
}

# What the player named under either name of a switch, in the order victory.exe takes it: XIAOHU_ before VICTORY_, each in
# victory-settings.txt ($Menu) and -More before this window's environment. '' for none.
function Get-NamedLine([string]$Name, $Menu, $More) {
    foreach ($n in "XIAOHU_$Name", "VICTORY_$Name") {
        foreach ($from in @($Menu, $More)) {
            if ($from) { $v = "$($from[$n])".Trim(); if ($v) { return $v } }
        }
        $v = "$([Environment]::GetEnvironmentVariable($n))".Trim()
        if ($v) { return $v }
    }
    return ''
}

# Queries `<engine> shader-key` (no game launch) if supported, else computes a deterministic Xiaohu v3 key.
# -EnvReady: asked by play-foxhound.ps1, whose environment is the game's already; everybody else gets Set-ShaderKeyEnv.
# Never throws; returns @{ Ok; Hash; Short; LegacyHits; V3Blobs; V3Listed; DriverStamp; DriverChanged; PrebuildScope; ListedTotal; WarmCount; CommonTarget; CacheFreeMB; DriverCacheFreeMB; Error }.
function Get-ShaderKey([string]$VictoryExe, [string]$SettingsFile, [string]$Repo = '', [string]$CacheDir = '', [switch]$ProbeCache, [switch]$Ram16, [string]$GpuName = '', [switch]$EnvReady) {
    $out = @{
        Ok = $false; Hash = ''; Short = ''; LegacyHits = 0; V3Blobs = 0; V3Listed = 0
        DriverStamp = ''; DriverChanged = $false; PrebuildScope = 'none'
        ListedTotal = 0; WarmCount = 0; CommonTarget = 0
        CacheFreeMB = [int64]0; DriverCacheFreeMB = [int64]0
        PipelinesDir = ''; Error = ''
    }
    try {
        if (-not $VictoryExe -or -not (Test-Path -LiteralPath $VictoryExe -PathType Leaf)) {
            $out.Error = if (Test-ReleaseFolder $Repo) { Get-StartText 'exe_missing' } else { 'Xiaohu engine (victory.exe) not built yet' }
            return $out
        }
        $argStr = 'shader-key'
        if ($SettingsFile) { $argStr += " --settings `"$SettingsFile`"" }
        if ($ProbeCache) { $argStr += ' --probe-cache' }
        $psi = [Diagnostics.ProcessStartInfo]::new($VictoryExe, $argStr)
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
        if ($Repo -and (Test-Path -LiteralPath $Repo -PathType Container)) { $psi.WorkingDirectory = $Repo }
        if ($CacheDir) {
            $psi.EnvironmentVariables['VICTORY_CACHE_DIR'] = $CacheDir
            $psi.EnvironmentVariables['XIAOHU_CACHE_DIR'] = $CacheDir
        }
        if (-not $EnvReady) { Set-ShaderKeyEnv $psi $SettingsFile $Repo -Ram16:$Ram16 -GpuName $GpuName }
        $p = [Diagnostics.Process]::Start($psi)
        $stdoutTask = $p.StandardOutput.ReadToEndAsync()
        $stderrTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(10000)) {
            try { $p.Kill() } catch { }
            $out.Error = 'shader-key check timed out'
            return $out
        }
        $stdout = $stdoutTask.Result
        $stderr = $stderrTask.Result
        foreach ($line in ("$stdout" -split '\r?\n')) {
            $t = "$line".Trim()
            if ($t -match '^[0-9a-fA-F]{64}$') {
                $out.Hash = $t.ToLowerInvariant()
                $out.Short = $out.Hash.Substring(0, 8)
            }
            elseif ($t -match '^pipelines_dir=(.+)$') {
                $out.PipelinesDir = $Matches[1]
            }
            elseif ($t -match '^legacy_hits=(\d+)$') {
                $out.LegacyHits = [int]$Matches[1]
            }
            elseif ($t -match '^v3_blobs=(\d+)$') {
                $out.V3Blobs = [int]$Matches[1]
            }
            elseif ($t -match '^v3_listed=(\d+)$') {
                $out.V3Listed = [int]$Matches[1]
            }
            elseif ($t -match '^driver_stamp=([0-9a-fA-F]{64})$') {
                $out.DriverStamp = $Matches[1].ToLowerInvariant()
            }
            elseif ($t -match '^driver_changed=(\d+)$') {
                $out.DriverChanged = ([int]$Matches[1] -ne 0)
            }
            elseif ($t -match '^prebuild_scope=(all|used|none)$') {
                $out.PrebuildScope = $Matches[1]
            }
            elseif ($t -match '^listed_total=(\d+)$') {
                $out.ListedTotal = [int]$Matches[1]
            }
            elseif ($t -match '^warm_count=(\d+)$') {
                $out.WarmCount = [int]$Matches[1]
            }
            elseif ($t -match '^common_target=(\d+)$') {
                $out.CommonTarget = [int]$Matches[1]
            }
            elseif ($t -match '^cache_free_mb=(\d+)$') {
                $out.CacheFreeMB = [int64]$Matches[1]
            }
            elseif ($t -match '^driver_cache_free_mb=(\d+)$') {
                $out.DriverCacheFreeMB = [int64]$Matches[1]
            }
        }
        if ($p.ExitCode -eq 0 -and $out.Hash) {
            $out.Ok = $true
        } else {
            $h = Get-FallbackShaderKey $VictoryExe $SettingsFile
            if ($h -match '^[0-9a-f]{64}$') {
                $out.Hash = $h
                $out.Short = $h.Substring(0, 8)
                $out.Ok = $true
                if ($CacheDir) {
                    $blobsDir = Join-Path $CacheDir 'pipelines\blobs'
                    $createdList = Join-Path $CacheDir 'pipelines\created-pipelines.bin'
                    if (Test-Path -LiteralPath $createdList -PathType Leaf) { $out.V3Listed = 1 }
                    if (Test-Path -LiteralPath $blobsDir -PathType Container) {
                        $firstShard = @(Get-ChildItem -LiteralPath $blobsDir -Directory -ErrorAction SilentlyContinue | Select-Object -First 1)
                        if ($firstShard.Count -gt 0) {
                            $hasBlob = @(Get-ChildItem -LiteralPath $firstShard[0].FullName -File -ErrorAction SilentlyContinue | Select-Object -First 1).Count
                            if ($hasBlob -gt 0) { $out.LegacyHits = 1; $out.V3Blobs = 1 }
                        }
                    }
                    if ($out.LegacyHits -eq 0) {
                        $shDir = Join-Path $CacheDir 'shaders'
                        if (Test-Path -LiteralPath $shDir -PathType Container) {
                            $out.LegacyHits = @(Get-ChildItem -LiteralPath $shDir -File -ErrorAction SilentlyContinue | Select-Object -First 1).Count
                        }
                    }
                }
            } else {
                $msg = "$stderr".Trim()
                $out.Error = if ($msg) { $msg } else { "shader-key exited with code $($p.ExitCode)" }
            }
        }
    }
    catch { $out.Error = $_.Exception.Message }
    return $out
}

# The folder of the compiled pipelines as far as the launcher can tell: XIAOHU_PIPELINE_CACHE_DIR (or VICTORY_) of the
# saved settings, of -More or of the environment, else <cache>\pipelines. pipeline_cache_dir in settings.ini only
# victory.exe reads: Get-PipelinesDirInUse asks it.
function Get-PipelinesDir([string]$CacheDir, $Menu, $More) {
    $names = 'XIAOHU_PIPELINE_CACHE_DIR', 'VICTORY_PIPELINE_CACHE_DIR'
    foreach ($from in @($Menu, $More)) {
        foreach ($n in $names) {
            if ($from) { $v = "$($from[$n])".Trim().Trim('"').Trim(); if ($v) { return $v } }
        }
    }
    foreach ($n in $names) {
        $v = "$([Environment]::GetEnvironmentVariable($n))".Trim().Trim('"').Trim()
        if ($v) { return $v }
    }
    if ($CacheDir) { Join-Path $CacheDir 'pipelines' } else { '' }
}

# The folder of the compiled pipelines the game itself will use, where it matters what lies in it. $Told: what the window
# found out before this start. Else victory.exe is asked (about a second), which also knows pipeline_cache_dir of
# settings.ini; $Guess, Get-PipelinesDir's, where it does not answer. For play-foxhound.ps1, whose environment is ready.
function Get-PipelinesDirInUse([string]$Guess, [string]$Told, [string]$VictoryExe, [string]$SettingsFile, [string]$Repo, [string]$CacheDir) {
    if ("$Told".Trim()) { return "$Told".Trim() }
    if (-not $CacheDir) { return $Guess }
    $k = Get-ShaderKey -VictoryExe $VictoryExe -SettingsFile $SettingsFile -Repo $Repo -CacheDir $CacheDir -ProbeCache -EnvReady
    if ($k.PipelinesDir) { return $k.PipelinesDir }
    return $Guess
}

# Compares a 64-hex shader key against preloaded-keys.txt in $PipelinesDir, else in <CacheDir>\pipelines.
# States: UpToDate | Changed | NotPreloaded | Unknown. Pure and self-testable.
function Get-ShaderPreloadStatus([string]$Hash, [string]$CacheDir, [int]$LegacyHits = 0, [string]$Reason = '', [int]$V3Blobs = 0, [string]$Brand = 'Xiaohu', [string]$PipelinesDir = '') {
    $preloadedFile = if ($PipelinesDir) { Join-Path $PipelinesDir 'preloaded-keys.txt' } elseif ($CacheDir) { Join-Path $CacheDir 'pipelines\preloaded-keys.txt' } else { '' }
    if (-not $Hash -or $Hash -notmatch '^[0-9a-fA-F]{64}$') {
        $label = if ($Brand) { $Brand } else { 'Xiaohu' }
        $detail = if ($Reason) { $Reason } else { "Build $label (victory.exe) first to check shader cache status." }
        return @{
            State = 'Unknown'; Hash = ''; Short = ''; PreloadedFile = $preloadedFile; PreloadedCount = 0
            LegacyWarm = $false; Summary = 'Shaders: status unavailable'; Detail = $detail; CheckLine = ''
        }
    }
    $hashLow = $Hash.ToLowerInvariant()
    $short = $hashLow.Substring(0, 8)
    $recorded = @(Read-PreloadedShaderKeys $preloadedFile)
    if ($recorded -contains $hashLow) {
        $suffix = if ($recorded.Count -eq 1) { '1 profile recorded' } else { "$($recorded.Count) profiles recorded" }
        $blobNote = if ($V3Blobs -gt 0) { "$V3Blobs cached pipelines, " } else { '' }
        return @{
            State = 'UpToDate'; Hash = $hashLow; Short = $short; PreloadedFile = $preloadedFile; PreloadedCount = $recorded.Count
            LegacyWarm = $false
            Summary = "Shaders: Preloaded & up to date (hash $short)"
            Detail = "Preloaded shader cache matches this build and current settings ($blobNote$suffix)."
            CheckLine = ''
        }
    }
    if ($recorded.Count -gt 0) {
        return @{
            State = 'Changed'; Hash = $hashLow; Short = $short; PreloadedFile = $preloadedFile; PreloadedCount = $recorded.Count
            LegacyWarm = $false
            Summary = "Shaders changed since last preload (hash $short)"
            Detail = 'Shaders changed since last preload - click Preload Shaders to avoid in-game stutters.'
            CheckLine = "Shaders changed since last preload (hash $short): click Preload Shaders (or run PLAY_FRAMEGEN.cmd preload) to avoid in-game stutters."
        }
    }
    $legacyWarm = ($LegacyHits -gt 0) -or ($V3Blobs -gt 0)
    if ($legacyWarm) {
        $warmDetail = if ($V3Blobs -gt 0) {
            "Found $V3Blobs cached v3 pipelines on disk. Click Preload Shaders once to verify & stamp, or Play."
        } else {
            'Existing shader cache entries match this build (from before preloaded-keys.txt). Click Preload Shaders once to record it, or Play.'
        }
        return @{
            State = 'NotPreloaded'; Hash = $hashLow; Short = $short; PreloadedFile = $preloadedFile; PreloadedCount = 0
            LegacyWarm = $true
            Summary = "Shaders: Warm cache found, not stamped yet (hash $short)"
            Detail = $warmDetail
            CheckLine = ''
        }
    }
    return @{
        State = 'NotPreloaded'; Hash = $hashLow; Short = $short; PreloadedFile = $preloadedFile; PreloadedCount = 0
        LegacyWarm = $false
        Summary = "Shaders not preloaded for this build (hash $short)"
        Detail = 'Shaders not preloaded for this build - click Preload Shaders (recommended once) or Play.'
        CheckLine = "Shaders not preloaded for this build (hash $short): click Preload Shaders (recommended once) or Play."
    }
}

# Resolves VICTORY_CACHE_DIR / XIAOHU_CACHE_DIR from victory-settings.txt / env, resolves shader key, and returns status.
function Get-ShaderCacheStatus([string]$Repo, [string]$SettingsFile = '', [string]$CacheNamed = '', [string]$VictoryExe = '', [switch]$Ram16, [string]$GpuName = '', [switch]$EnvReady) {
    $cacheEff = $CacheNamed
    $said = $null
    try {
        if ($SettingsFile) { $said = Read-VictorySettingsMap $SettingsFile }
        $cacheEff = Get-NamedLine 'CACHE_DIR' $said @{ XIAOHU_CACHE_DIR = $CacheNamed }
    } catch { }
    $cacheDir = Get-CacheDir $cacheEff $Repo $said
    $exePath = if ($VictoryExe) { $VictoryExe } elseif ($Repo) { Resolve-XiaohuExe $Repo 'release' } else { '' }
    $needProbe = [bool]$cacheDir
    # For Test-ShaderStatusFresh: a program or a setting that changes while victory.exe is asked leaves no stamp.
    $asked = if (Test-LaunchFast $said) { "$(Get-FileId $exePath)`n$(Get-FileId $SettingsFile)" } else { '' }
    $k = Get-ShaderKey -VictoryExe $exePath -SettingsFile $SettingsFile -Repo $Repo -CacheDir $cacheDir -ProbeCache:$needProbe -Ram16:$Ram16 -GpuName $GpuName -EnvReady:$EnvReady
    $st = Get-ShaderPreloadStatus -Hash $k.Hash -CacheDir $cacheDir -LegacyHits $k.LegacyHits -Reason $k.Error -V3Blobs $k.V3Blobs -Brand (Get-XiaohuBrand $Repo) -PipelinesDir $k.PipelinesDir
    $st.CacheDir = $cacheDir
    $st.PipelinesDir = if ($k.PipelinesDir) { $k.PipelinesDir } elseif ($cacheDir) { Join-Path $cacheDir 'pipelines' } else { '' }
    $st.Ram16 = [bool]$Ram16
    $st.Error = $k.Error
    $st.V3Listed = $k.V3Listed
    $st.V3Blobs = $k.V3Blobs
    $st.DriverStamp = $k.DriverStamp
    $st.DriverChanged = $k.DriverChanged
    $st.PrebuildScope = $k.PrebuildScope
    $st.ListedTotal = $k.ListedTotal
    $st.WarmCount = $k.WarmCount
    $st.CommonTarget = $k.CommonTarget
    $st.CacheFreeMB = $k.CacheFreeMB
    $st.DriverCacheFreeMB = $k.DriverCacheFreeMB
    $st.Stamp = if ($asked -and $k.Ok -and "$(Get-FileId $exePath)`n$(Get-FileId $SettingsFile)" -ceq $asked) { Get-ShaderStatusStamp $Repo $SettingsFile $exePath ([bool]$Ram16) $st } else { '' }
    if ($k.DriverChanged -and $st.State -eq 'UpToDate') {
        $st.State = 'Changed'
        $st.Summary = "GPU driver changed since last shader build (hash $($st.Short))"
        $st.Detail = 'Your GPU or graphics driver changed - rebuild shaders when you press Play to avoid stutters.'
    } elseif ($k.PrebuildScope -eq 'all' -and -not $k.DriverChanged -and $st.State -eq 'UpToDate') {
        $st.Detail = "All shaders built for this GPU, driver, and version ($($k.V3Blobs) cached pipelines)."
    }
    return $st
}

# The shader-heap part of one `victory.exe nv-profile` status line ("shader heap 2048 MiB (0x80000000)"
# up to the next comma), or the whole line when it has none. Pure.
function Get-NvidiaHeapPart([string]$Line) {
    if ("$Line" -match '(?i)shader heap\s+([^,]*)') { return $Matches[1] }
    return "$Line"
}

# victory-settings.txt keys for the NVIDIA driver's own shader cache (DXCache), applied by
# Fix-NVIDIA-ShaderHeap.cmd together with the shader heap (one Administrator prompt):
#   XIAOHU_NV_DXCACHE_DIR=auto        -> --isolate-dxcache (folder nv-dxcache in the Xiaohu cache folder)
#   XIAOHU_NV_DXCACHE_DIR=D:\NvCache  -> --dxcache-dir D:\NvCache (a local fixed drive; created if missing)
#   XIAOHU_NV_DXCACHE_MB=16384        -> --dxcache-mb 16384 (4096..1048576, or unlimited)
# VICTORY_* spellings are accepted too. Unset or empty adds nothing. Returns the extra nv-profile arguments. Pure.
function Get-NvDxcacheProfileArgs($Map) {
    $out = @()
    if ($null -eq $Map) { return $out }
    $pick = {
        param([string[]]$keys)
        foreach ($k in $keys) {
            if ($Map.Contains($k) -and "$($Map[$k])".Trim().Length -gt 0) { return "$($Map[$k])".Trim() }
        }
        return ''
    }
    $dir = & $pick @('XIAOHU_NV_DXCACHE_DIR', 'VICTORY_NV_DXCACHE_DIR')
    if ($dir -ieq 'auto') { $out += '--isolate-dxcache' }
    elseif ($dir) { $out += @('--dxcache-dir', $dir) }
    $mb = & $pick @('XIAOHU_NV_DXCACHE_MB', 'VICTORY_NV_DXCACHE_MB')
    if ($mb) { $out += @('--dxcache-mb', $mb) }
    return $out
}

# Formats `<exe> nv-profile --mb <MB> [--allow-existing-profile] [extra]` for an Administrator PowerShell.
# Uses the bare path when no quoting is needed; otherwise `& '<single-quoted>'` with single quotes doubled. Pure.
function Format-PowerShellNvHeapCommand([string]$Exe, [int]$MB = 2048, [switch]$AllowExistingProfile, [string[]]$ExtraArgs = @()) {
    $path = if ("$Exe".Trim()) { "$Exe".Trim() } else { 'victory.exe' }
    $inv = if ($path -match '^[A-Za-z0-9\\:._-]+$') {
        $path
    } else {
        "& '$($path.Replace("'", "''"))'"
    }
    $parts = @($inv, 'nv-profile', '--mb', "$MB")
    if ($AllowExistingProfile) { $parts += '--allow-existing-profile' }
    foreach ($a in @($ExtraArgs)) {
        $v = "$a".Trim()
        if ($v) {
            if ($v -match '^[A-Za-z0-9\\:._-]+$') { $parts += $v }
            else { $parts += "'$($v.Replace("'", "''"))'" }
        }
    }
    return ($parts -join ' ')
}

# True when an NVIDIA profile name is ours (current or legacy, removed by `nv-profile --remove`) or empty (no profile). Pure.
function Test-IsOwnNvidiaProfile([string]$ProfileName) {
    $n = "$ProfileName".Trim()
    if (-not $n) { return $true }
    return ($n -ieq 'Xiaohu (shader heap)' -or $n -ieq 'Victory (shader heap)')
}

# NVIDIA's driver itself keeps the name victory.exe under a game that is long gone, "The Culling": our program is in that entry on
# every PC where nobody has moved it. (Only by that very name: an entry that takes it in by a pattern is another matter.) Pure.
function Test-IsNvidiaNamesake([string]$ProfileName, [string]$Application) { return ("$ProfileName".Trim() -ieq 'The Culling' -and "$Application".Trim() -ieq 'victory.exe') }

# Pure parser for `victory.exe nv-profile` stdout/stderr. Never throws.
# Recognizes victory.exe, xiaohu.exe, renamed exes, and full launch paths (junctions / XIAOHU_STABLE_PATH).
function ConvertFrom-NvidiaShaderHeapOutput([string]$Text, [bool]$IsNvidiaHint = $true, [int64]$CardMB = 0, [string]$ExeName = '') {
    $targetMB = Get-RecommendedNvidiaShaderHeapMB $CardMB
    $targetLabel = if ($targetMB -eq 1024) { '1 GB' } else { '2 GB' }
    $notChecked = @{ Checked = $false; IsNvidia = $IsNvidiaHint; NeedsFix = $false; HeapMB = 0; TargetMB = $targetMB; HeapTarget = 'Ours'; ProfileName = ''; CanAutoFix = $false; Detail = '' }
    try {
        if (-not $Text) { return $notChecked }
        if ($Text -match '(?i)nvapi64\.dll is not on this PC|no NVIDIA driver|no NVIDIA card in use') {
            return @{ Checked = $false; IsNvidia = $false; NeedsFix = $false; HeapMB = 0; TargetMB = $targetMB; HeapTarget = 'Ours'; ProfileName = ''; CanAutoFix = $false; Detail = '' }
        }
        $byPathMismatch = [bool]($Text -match '(?i)the basename lookup did not identify the same profile')
        $wantBase = if ("$ExeName".Trim()) { [IO.Path]::GetFileName("$ExeName".Trim()) } else { '' }
        $ownRows = New-Object System.Collections.Generic.List[object]
        $victoryRows = New-Object System.Collections.Generic.List[object]
        $xiaohuRows = New-Object System.Collections.Generic.List[object]
        $otherRows = New-Object System.Collections.Generic.List[object]
        foreach ($raw in ($Text -split '\r?\n')) {
            $line = "$raw".Trim()
            if (-not $line) { continue }
            if ($line -match '(?i)^global NVIDIA shader disk cache:') { continue }
            if ($line -match '(?i)the basename lookup did not identify the same profile') { continue }
            $rowMatch = [regex]::Match($line, '(?i)^(.+?):\s*(?:profile\s+"([^"]*)"|in\s+no\s+profile\b)')
            if (-not $rowMatch.Success) { continue }
            $label = $rowMatch.Groups[1].Value.Trim()
            $profName = if ($rowMatch.Groups[2].Success) { $rowMatch.Groups[2].Value } else { '' }
            $base = ($label -split '[\\/]')[($label -split '[\\/]').Length - 1]
            if ($base -notmatch '(?i)\.exe$') { continue }
            $mb = $null
            $notSet = $false
            # Only the shader-heap part counts: the line may go on with the DXCache folder and cap
            # (", dxcache dir not set (driver default), dxcache cap 4096 MiB").
            $heapPart = Get-NvidiaHeapPart $line
            if ($heapPart -match '(?i)not\s+set') {
                $mb = 512
                $notSet = $true
            } elseif ($heapPart -match '(?i)(\d+(?:\.\d+)?)\s*MiB') {
                $mb = [int][Math]::Round([double]$Matches[1])
            }
            if ($null -eq $mb) { continue }
            $app = [regex]::Match($line, '(?i)matched application\s+"([^"]*)"').Groups[1].Value
            $row = @{ MB = $mb; NotSet = $notSet; ProfileName = $profName; Namesake = ($base -ieq 'victory.exe' -and (Test-IsNvidiaNamesake $profName $app)); Label = $label; Base = $base }
            if ($wantBase -and ($base -ieq $wantBase)) { $ownRows.Add($row) }
            if ($base -ieq 'victory.exe') { $victoryRows.Add($row) }
            elseif ($base -ieq 'xiaohu.exe') { $xiaohuRows.Add($row) }
            else { $otherRows.Add($row) }
        }
        $rows = @(if ($ownRows.Count -gt 0) { $ownRows }
            elseif ($victoryRows.Count -gt 0) { $victoryRows }
            elseif ($xiaohuRows.Count -gt 0) { $xiaohuRows }
            elseif ($otherRows.Count -gt 0) { $otherRows })
        if ($rows.Count -eq 0) { return $notChecked }
        $minRow = $rows[0]
        foreach ($r in $rows) {
            if ($r.MB -lt $minRow.MB) { $minRow = $r }
        }
        $minMB = [int]$minRow.MB
        $profileName = [string]$minRow.ProfileName
        # (Namesake: NVIDIA's own entry for the name victory.exe, which the tool may set once the player asks for it; never by itself at a start.)
        $heapTarget = if ($byPathMismatch) {
            'ByPath'
        } elseif ($minRow.Namesake) {
            'Namesake'
        } elseif ($profileName -and -not (Test-IsOwnNvidiaProfile $profileName)) {
            'Existing'
        } else {
            'Ours'
        }
        if ($minMB -ge 1024) {
            return @{
                Checked = $true
                IsNvidia = $true
                NeedsFix = $false
                HeapMB = $minMB
                TargetMB = $targetMB
                HeapTarget = $heapTarget
                ProfileName = $profileName
                CanAutoFix = $false
                Detail = "NVIDIA shader heap is set to $minMB MiB."
            }
        }
        $wasNotSet = [bool]$minRow.NotSet
        $reportedMB = if ($minMB -gt 0) { $minMB } else { 512 }
        $canAutoFix = ($heapTarget -eq 'Ours')
        $detail = if ($heapTarget -eq 'ByPath') {
            "NVIDIA shader heap is $reportedMB MiB in a full-path profile that nv-profile --mb does not write - set shader heap to $targetMB MiB for this executable path in NVIDIA Profile Inspector."
        } elseif ($heapTarget -eq 'Existing') {
            $optInCmd = if ($targetMB -eq 1024) { 'Fix-NVIDIA-ShaderHeap.cmd -MB 1024 -AllowExistingProfile' } else { 'Fix-NVIDIA-ShaderHeap.cmd -AllowExistingProfile' }
            "NVIDIA shader heap is $reportedMB MiB in another program's NVIDIA profile `"$profileName`" - remove this exe from `"$profileName`" in NVIDIA Profile Inspector then run Fix-NVIDIA-ShaderHeap.cmd, or opt in for every program in `"$profileName`" with: $optInCmd."
        } elseif ($heapTarget -eq 'Namesake') {
            "NVIDIA shader heap is $reportedMB MiB (can cause 0x887A0005 crashes): NVIDIA keeps the name victory.exe under an old game, `"$profileName`" - click Fix Shader Heap ($targetLabel) or double-click Fix-NVIDIA-ShaderHeap.cmd once."
        } elseif ($wasNotSet -or $reportedMB -eq 512) {
            "NVIDIA shader heap is at default 512 MiB (can cause 0x887A0005 crashes) - click Fix Shader Heap ($targetLabel) once."
        } else {
            "NVIDIA shader heap is set to $reportedMB MiB (under 1024 MiB; can cause 0x887A0005 crashes) - click Fix Shader Heap ($targetLabel) once."
        }
        return @{
            Checked = $true
            IsNvidia = $true
            NeedsFix = $true
            HeapMB = $reportedMB
            TargetMB = $targetMB
            HeapTarget = $heapTarget
            ProfileName = $profileName
            CanAutoFix = $canAutoFix
            Detail = $detail
        }
    }
    catch {
        return $notChecked
    }
}

# Checks the NVIDIA driver shader heap (0x001ABC0F) via `<victory.exe> nv-profile` (read-only, no admin).
# Never throws; immediately returns IsNvidia=$false on AMD/Intel GPUs without spawning a process.
function Get-NvidiaShaderHeapStatus([string]$VictoryExe, [string]$GpuName = '', [int64]$CardMB = 0) {
    $targetMB = Get-RecommendedNvidiaShaderHeapMB $CardMB
    $nvRegex = 'NVIDIA|GeForce|Quadro|RTX|GTX|TITAN'
    $isNv = if ($GpuName) { [bool]($GpuName -match $nvRegex) } else { $true }
    if ($GpuName -and -not $isNv) {
        return @{ Checked = $false; IsNvidia = $false; NeedsFix = $false; HeapMB = 0; TargetMB = $targetMB; HeapTarget = 'Ours'; ProfileName = ''; CanAutoFix = $false; Detail = '' }
    }
    $fallback = @{ Checked = $false; IsNvidia = $isNv; NeedsFix = $false; HeapMB = 0; TargetMB = $targetMB; HeapTarget = 'Ours'; ProfileName = ''; CanAutoFix = $false; Detail = '' }
    try {
        if (-not $VictoryExe -or -not (Test-Path -LiteralPath $VictoryExe -PathType Leaf)) {
            return $fallback
        }
        $psi = [Diagnostics.ProcessStartInfo]::new($VictoryExe, 'nv-profile')
        $psi.UseShellExecute = $false
        $psi.CreateNoWindow = $true
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
        $psi.StandardErrorEncoding = $psi.StandardOutputEncoding
        $p = [Diagnostics.Process]::Start($psi)
        $stdoutTask = $p.StandardOutput.ReadToEndAsync()
        $stderrTask = $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(4000)) {
            try { $p.Kill() } catch { }
            return $fallback
        }
        $combined = "$($stdoutTask.Result)`n$($stderrTask.Result)"
        return (ConvertFrom-NvidiaShaderHeapOutput -Text $combined -IsNvidiaHint:$isNv -CardMB $CardMB -ExeName ([IO.Path]::GetFileName($VictoryExe)))
    }
    catch {
        return $fallback
    }
}

# ---- Shader prebuild choice, time estimation, and progress parsing (shared by GUI and console) ------------------

# Mirrors Rust default_preload_workers(): leaves 2 logical threads free on >=8-thread CPUs (1 on 3-7).
function Get-PolitePreloadWorkers([int]$LogicalThreads) {
    if ($LogicalThreads -le 0) { $LogicalThreads = [Environment]::ProcessorCount }
    if ($LogicalThreads -ge 8) { return [Math]::Min(30, $LogicalThreads - 2) }
    if ($LogicalThreads -ge 3) { return ($LogicalThreads - 1) }
    return 1
}

function Format-ApproxDuration([double]$Seconds, [switch]$Left) {
    $suffix = if ($Left) { ' left' } else { '' }
    if ($Seconds -le 0) { return if ($Left) { 'almost done' } else { 'under 1 minute' } }
    if ($Seconds -lt 45) {
        if ($Left) {
            $s = [Math]::Max(5, [int]([Math]::Ceiling($Seconds / 5.0) * 5))
            return "about $s seconds$suffix"
        }
        return 'under 1 minute'
    }
    $mins = [Math]::Max(1, [int][Math]::Round($Seconds / 60.0))
    if ($mins -eq 1) { return "about 1 minute$suffix" }
    return "about $mins minutes$suffix"
}

# Calibration constants (measured on Ryzen 7 9800X3D 16T / 14 polite workers + RTX 4070,
# with a 1.15x realism margin so typical desktop CPUs are not under-promised):
# - preload --all: 83,604 pipelines in 332.3s build + 18.3s extra translate (251.6/s raw -> 205/s polite baseline)
# - preload --used (shipped common list): 6,545 pipelines in 55.1s build (118.8/s raw -> 85/s conservative cold-driver baseline)
# - Tier-1 unique shader translation: 138.3s (4,337 shaders) + 4.6s (1,839 extra common) + 18.3s (~12,944 extra all)
$script:PrebuildCalibWorkers = 14.0
$script:PrebuildCalibAllRate = 205.0
$script:PrebuildCalibCommonRate = 85.0
$script:PrebuildCalibAllTotal = 83604
$script:PrebuildCalibCommonTotal = 6545
$script:PrebuildCalibTranslateCommonSec = 145.0
$script:PrebuildCalibTranslateAllExtraSec = 20.0

# Honest duration estimate for prebuilding shaders on the player's PC.
# Scales sub-linearly with polite worker count (exponent 0.80) before live measurements arrive,
# then refines directly from the measured pipelines/sec once the build is running.
function Get-PrebuildTimeEstimate {
    param(
        [int]$LogicalThreads = 0,
        [int]$RemainingPipelines = 0,
        [bool]$UsedOnly = $false,
        [bool]$HasTranslatedShaders = $true,
        [double]$MeasuredRate = 0.0
    )
    if ($LogicalThreads -le 0) { $LogicalThreads = [Environment]::ProcessorCount }
    $workers = [double](Get-PolitePreloadWorkers $LogicalThreads)
    $scale = [Math]::Pow(($workers / $script:PrebuildCalibWorkers), 0.80)
    $scale = [Math]::Max(0.20, [Math]::Min(2.20, $scale))

    $rem = if ($RemainingPipelines -gt 0) {
        $RemainingPipelines
    } elseif ($UsedOnly) {
        $script:PrebuildCalibCommonTotal
    } else {
        $script:PrebuildCalibAllTotal
    }

    if ($MeasuredRate -gt 0.1) {
        $sec = $rem / $MeasuredRate
        return @{
            Seconds = [Math]::Round($sec, 1)
            Minutes = [Math]::Max(1, [int][Math]::Round($sec / 60.0))
            Rate    = $MeasuredRate
            Text    = (Format-ApproxDuration $sec -Left)
            Refined = $true
        }
    }

    $baseRate = if ($UsedOnly) { $script:PrebuildCalibCommonRate } else { $script:PrebuildCalibAllRate }
    $estRate = [Math]::Max(5.0, $baseRate * $scale)
    $buildSec = $rem / $estRate
    $xlateSec = 0.0
    if (-not $HasTranslatedShaders) {
        $xlateBase = if ($UsedOnly) { $script:PrebuildCalibTranslateCommonSec } else { $script:PrebuildCalibTranslateCommonSec + $script:PrebuildCalibTranslateAllExtraSec }
        $xlateSec = $xlateBase / $scale
    }
    $totalSec = $buildSec + $xlateSec
    return @{
        Seconds = [Math]::Round($totalSec, 1)
        Minutes = [Math]::Max(1, [int][Math]::Round($totalSec / 60.0))
        Rate    = [Math]::Round($estRate, 1)
        Text    = (Format-ApproxDuration $totalSec)
        Refined = $false
    }
}

# Plain-English disk space warning if cache drive or Windows/driver cache drive (C:) is short.
function Get-PrebuildDiskWarning([int64]$CacheFreeMB, [int64]$DriverFreeMB, [bool]$UsedOnly = $false) {
    $warnCache = if ($UsedOnly) { 1536 } else { 6144 }
    $warnDrv   = if ($UsedOnly) { 1536 } else { 4096 }
    $parts = New-Object System.Collections.Generic.List[string]
    if ($CacheFreeMB -gt 0 -and $CacheFreeMB -lt $warnCache) {
        $parts.Add(("shader cache drive has only {0:N1} GB free ({1:N1} GB recommended)" -f ($CacheFreeMB / 1024.0), ($warnCache / 1024.0)))
    }
    if ($DriverFreeMB -gt 0 -and $DriverFreeMB -lt $warnDrv) {
        $parts.Add(("Windows/driver drive has only {0:N1} GB free ({1:N1} GB recommended for the GPU driver cache)" -f ($DriverFreeMB / 1024.0), ($warnDrv / 1024.0)))
    }
    if ($parts.Count -eq 0) { return '' }
    return 'Low disk space: ' + ($parts -join '; ') + '.'
}

# Mirrors Rust archive_preload_worker_cap() + default_preload_workers() in pipeline/make.rs:
# caps offline archive shader preparation to stay under roughly half of physical RAM.
function Get-ArchivePrepareWorkers([int]$LogicalThreads = 0, [int64]$RamMB = 0) {
    if ($LogicalThreads -le 0) { $LogicalThreads = [Environment]::ProcessorCount }
    $baseCap = 8
    if ($RamMB -gt 0) {
        if ($RamMB -le 16896) { $baseCap = 4 }
        elseif ($RamMB -le 25088) { $baseCap = 6 }
        elseif ($RamMB -le 33280) { $baseCap = 12 }
        elseif ($RamMB -le 66048) { $baseCap = 16 }
        else { $baseCap = 24 }
        $halfMB = [int64][Math]::Floor($RamMB / 2.0)
        $perWorker = [int][Math]::Floor([Math]::Max(0, $halfMB - 1536) / 1024.0)
        $halfRamCap = [Math]::Max(1, $perWorker)
        $ramCap = [Math]::Min($baseCap, $halfRamCap)
        # From 12 GB on at least 8 (LOW_RAM_PRELOAD_WORKERS).
        if ($RamMB -ge 12288) { $ramCap = [Math]::Max(8, $ramCap) }
    } else {
        $ramCap = $baseCap
    }
    $raw = if ($RamMB -gt 0 -and $RamMB -lt 20480) {
        # low_ram_preload_workers()
        $before = [Math]::Max(1, [Math]::Min($baseCap, [int][Math]::Floor($LogicalThreads / 2.0)))
        if ($RamMB -lt 12288) { $before }
        else { [Math]::Max($before, [Math]::Min(8, [int][Math]::Floor($LogicalThreads * 2 / 3.0))) }
    } elseif ($RamMB -ge 24576) {
        [Math]::Max(1, [Math]::Min(32, $LogicalThreads))
    } else {
        [Math]::Max(1, [Math]::Min(24, [int][Math]::Floor($LogicalThreads * 3 / 4.0)))
    }
    return [Math]::Max(1, [Math]::Min($raw, $ramCap))
}

# Estimated time for optional archive-backed offline shader preparation (~8,600 common + first-use pipelines).
# Calibrated from measured cold builds (~8.5 min at 12 workers / 32 GB RAM) and scaled by RAM-capped workers.
function Get-ArchivePrepareEstimate {
    param(
        [int]$LogicalThreads = 0,
        [int64]$RamMB = 0,
        [int]$AlreadyCached = 0,
        [int]$TargetPipelines = 8600
    )
    if ($TargetPipelines -le 0) { $TargetPipelines = 8600 }
    $workers = Get-ArchivePrepareWorkers -LogicalThreads $LogicalThreads -RamMB $RamMB
    $cached = [Math]::Max(0, [Math]::Min($AlreadyCached, $TargetPipelines))
    $rem = [Math]::Max(0, $TargetPipelines - $cached)
    if ($rem -eq 0) {
        return @{
            Workers = $workers; Target = $TargetPipelines; Cached = $cached; Remaining = 0
            Seconds = 20.0; Minutes = 1; Text = 'under 1 minute (already cached)'
        }
    }
    $scale = [Math]::Pow(($workers / 12.0), 0.78)
    $scale = [Math]::Max(0.22, [Math]::Min(1.90, $scale))
    $frac = $rem / [double]$TargetPipelines
    # Cold baseline at 12 workers: ~170 s shader translate + ~340 s driver PSO compile = ~510 s (~8.5 min).
    $totalSec = (510.0 * $frac) / $scale
    return @{
        Workers   = $workers
        Target    = $TargetPipelines
        Cached    = $cached
        Remaining = $rem
        Seconds   = [Math]::Round($totalSec, 1)
        Minutes   = [Math]::Max(1, [int][Math]::Round($totalSec / 60.0))
        Text      = (Format-ApproxDuration $totalSec)
    }
}

function Get-DriveRootFromPath([string]$PathText) {
    if (-not $PathText) { return '' }
    $t = $PathText.Trim().Trim('"')
    if ($t -match '^\\\\\?\\([A-Za-z]):') { return ($Matches[1].ToUpperInvariant() + ':') }
    if ($t -match '^([A-Za-z]):') { return ($Matches[1].ToUpperInvariant() + ':') }
    return ''
}

function Get-FreeDriveMB([string]$DriveRoot) {
    if (-not $DriveRoot) { return [int64]-1 }
    try {
        $letter = $DriveRoot.TrimEnd('\').TrimEnd(':')
        $di = New-Object System.IO.DriveInfo($letter)
        if ($di -and $di.IsReady) { return [int64][Math]::Floor($di.AvailableFreeSpace / 1MB) }
    } catch { }
    return [int64]-1
}

# Resolves the drive holding the graphics driver shader cache (NVIDIA DXCache / AMD DxCache / D3DSCache)
# and the Xiaohu app cache drive, their free space, and the space needed for optional shader preparation.
function Get-DriverShaderCacheDriveInfo {
    param(
        [string]$CacheDir = '',
        [hashtable]$SettingsMap = $null,
        [string]$LocalAppData = '',
        [int64]$DriverFreeMBOverride = -2,
        [int64]$CacheFreeMBOverride = -2
    )
    $lad = if ($LocalAppData) { $LocalAppData } elseif ($env:LOCALAPPDATA) { [string]$env:LOCALAPPDATA } else { '' }
    $nvOverride = ''
    foreach ($k in @('XIAOHU_NV_DXCACHE_DIR', 'VICTORY_NV_DXCACHE_DIR')) {
        if ($SettingsMap -and $SettingsMap.ContainsKey($k) -and "$($SettingsMap[$k])".Trim()) {
            $nvOverride = "$($SettingsMap[$k])".Trim()
            break
        }
    }
    if (-not $nvOverride) {
        if ($env:XIAOHU_NV_DXCACHE_DIR -and "$($env:XIAOHU_NV_DXCACHE_DIR)".Trim()) { $nvOverride = "$($env:XIAOHU_NV_DXCACHE_DIR)".Trim() }
        elseif ($env:VICTORY_NV_DXCACHE_DIR -and "$($env:VICTORY_NV_DXCACHE_DIR)".Trim()) { $nvOverride = "$($env:VICTORY_NV_DXCACHE_DIR)".Trim() }
    }
    $drvPath = if ($nvOverride -ieq 'auto' -and $CacheDir) {
        Join-Path $CacheDir 'nv-dxcache'
    } elseif ($nvOverride -and $nvOverride -ine 'auto') {
        $nvOverride
    } else {
        $lad
    }
    $drvDrive = Get-DriveRootFromPath $drvPath
    if (-not $drvDrive) { $drvDrive = 'C:' }
    $cacheDrive = Get-DriveRootFromPath $CacheDir
    if (-not $cacheDrive) { $cacheDrive = $drvDrive }
    $sameDrive = ($drvDrive -ieq $cacheDrive)

    $drvFreeMB = if ($DriverFreeMBOverride -ge -1) { $DriverFreeMBOverride } else { Get-FreeDriveMB $drvDrive }
    $cacheFreeMB = if ($CacheFreeMBOverride -ge -1) {
        $CacheFreeMBOverride
    } elseif ($sameDrive) {
        $drvFreeMB
    } else {
        Get-FreeDriveMB $cacheDrive
    }

    # Measured cold archive prepare (~8,600 pipelines): ~1.5-2.5 GB in driver shader cache, ~1.0-1.5 GB in app cache.
    $minDrvMB = if ($sameDrive) { 2048 } else { 1536 }
    $recDrvMB = if ($sameDrive) { 5120 } else { 3072 }
    $minCacheMB = 1024
    $recCacheMB = 2048

    $tooLow = ''
    $warn = ''
    if ($sameDrive) {
        if ($drvFreeMB -ge 0 -and $drvFreeMB -lt $minDrvMB) {
            $tooLow = ("Not enough free disk space on {0} ({1:N1} GB free; need at least {2:N1} GB for driver + Xiaohu shader caches)." -f $drvDrive, ($drvFreeMB / 1024.0), ($minDrvMB / 1024.0))
        } elseif ($drvFreeMB -ge 0 -and $drvFreeMB -lt $recDrvMB) {
            $warn = ("Low disk space on {0}: {1:N1} GB free (about 2.5-4.0 GB needed, {2:N1} GB recommended for driver + Xiaohu shader caches)." -f $drvDrive, ($drvFreeMB / 1024.0), ($recDrvMB / 1024.0))
        }
    } else {
        if ($drvFreeMB -ge 0 -and $drvFreeMB -lt $minDrvMB) {
            $tooLow = ("Not enough free disk space on driver shader cache drive {0} ({1:N1} GB free; need at least {2:N1} GB)." -f $drvDrive, ($drvFreeMB / 1024.0), ($minDrvMB / 1024.0))
        } elseif ($cacheFreeMB -ge 0 -and $cacheFreeMB -lt $minCacheMB) {
            $tooLow = ("Not enough free disk space on Xiaohu shader cache drive {0} ({1:N1} GB free; need at least {2:N1} GB)." -f $cacheDrive, ($cacheFreeMB / 1024.0), ($minCacheMB / 1024.0))
        } else {
            $wParts = New-Object System.Collections.Generic.List[string]
            if ($drvFreeMB -ge 0 -and $drvFreeMB -lt $recDrvMB) {
                $wParts.Add(("driver cache drive {0} has {1:N1} GB free ({2:N1} GB recommended)" -f $drvDrive, ($drvFreeMB / 1024.0), ($recDrvMB / 1024.0)))
            }
            if ($cacheFreeMB -ge 0 -and $cacheFreeMB -lt $recCacheMB) {
                $wParts.Add(("Xiaohu cache drive {0} has {1:N1} GB free ({2:N1} GB recommended)" -f $cacheDrive, ($cacheFreeMB / 1024.0), ($recCacheMB / 1024.0)))
            }
            if ($wParts.Count -gt 0) { $warn = 'Low disk space: ' + ($wParts -join '; ') + '.' }
        }
    }

    $freeDrvTxt = if ($drvFreeMB -ge 0) { ('{0:N1} GB free' -f ($drvFreeMB / 1024.0)) } else { 'free space unknown' }
    $freeCacheTxt = if ($cacheFreeMB -ge 0) { ('{0:N1} GB free' -f ($cacheFreeMB / 1024.0)) } else { 'free space unknown' }
    $summary = if ($sameDrive) {
        "$drvDrive ($freeDrvTxt; needs about 2.5-4.0 GB for driver + Xiaohu shader caches)"
    } else {
        "Driver shader cache on $drvDrive ($freeDrvTxt; needs about 1.5-2.5 GB); Xiaohu cache on $cacheDrive ($freeCacheTxt; needs about 1.0-1.5 GB)"
    }

    return @{
        DriverDrive       = $drvDrive
        DriverPath        = $drvPath
        DriverFreeMB      = $drvFreeMB
        DriverNeededText  = if ($sameDrive) { 'about 2.5-4.0 GB (driver + app cache)' } else { 'about 1.5-2.5 GB' }
        CacheDrive        = $cacheDrive
        CacheFreeMB       = $cacheFreeMB
        CacheNeededText   = 'about 1.0-1.5 GB'
        SameDrive         = $sameDrive
        Summary           = $summary
        Warning           = $warn
        TooLow            = $tooLow
    }
}

# Pure decision engine for whether to show the shader prebuild choice after pressing Play.
# SavedChoice: ask | all | common | now. Fast (Test-LaunchFast, and a status that holds now): the common shaders, built for
# this version, card and driver, are neither asked for nor gone through a second time. All of them can still be built from
# the Settings page. Not where victory.exe could not read the card (no DriverStamp): nothing is proven there.
function Resolve-PrebuildDecision($Status, [string]$SavedChoice = 'ask', [bool]$Fast = $false) {
    $choice = "$SavedChoice".Trim().ToLowerInvariant()
    if ($choice -notin @('ask', 'all', 'common', 'now')) { $choice = 'ask' }

    $scope = if ($Status -and $Status.PrebuildScope) { [string]$Status.PrebuildScope } else { 'none' }
    $drvChanged = [bool]($Status -and $Status.DriverChanged)
    $warmCount = if ($Status -and $null -ne $Status.WarmCount) { [int]$Status.WarmCount } else { 0 }
    $listedTotal = if ($Status -and $null -ne $Status.ListedTotal) { [int]$Status.ListedTotal } else { 0 }
    $commonTarget = if ($Status -and $null -ne $Status.CommonTarget -and [int]$Status.CommonTarget -gt 0) { [int]$Status.CommonTarget } else { $script:PrebuildCalibCommonTotal }
    $v3Listed = if ($Status -and $null -ne $Status.V3Listed) { [int]$Status.V3Listed } else { 0 }

    if ($scope -eq 'all' -and -not $drvChanged) {
        return @{
            Action = 'launch'; ShowChoice = $false; Choice = 'all'; Resuming = $false
            RemainingAll = 0; RemainingCommon = 0
            Reason = 'All shaders are already built for this GPU, driver, and version.'
        }
    }

    $effWarm = if ($drvChanged) { 0 } else { $warmCount }
    $effAllTotal = if ($listedTotal -gt 0) { $listedTotal } else { $script:PrebuildCalibAllTotal }
    $remAll = [Math]::Max(0, $effAllTotal - $effWarm)
    if ($remAll -eq 0) { $remAll = $effAllTotal }
    $remCommon = if ($scope -eq 'used' -and -not $drvChanged) { 0 } else { [Math]::Max(0, $commonTarget - [Math]::Min($effWarm, $commonTarget)) }
    if ($remCommon -eq 0 -and ($scope -ne 'used' -or $drvChanged)) { $remCommon = $commonTarget }
    $resuming = ($effWarm -gt 0 -and $scope -eq 'none' -and -not $drvChanged)

    if ($choice -eq 'now') {
        return @{
            Action = 'launch_now'; ShowChoice = $false; Choice = 'now'; Resuming = $resuming
            RemainingAll = $remAll; RemainingCommon = $remCommon
            Reason = 'Remembered choice: Play now.'
        }
    }
    if (($choice -eq 'common' -or ($Fast -and $choice -eq 'ask' -and $v3Listed -ne 0 -and "$($Status.DriverStamp)")) -and $scope -eq 'used' -and -not $drvChanged) {
        return @{
            Action = 'launch'; ShowChoice = $false; Choice = 'common'; Resuming = $false
            RemainingAll = $remAll; RemainingCommon = 0
            Reason = 'Common shaders are already built for this GPU, driver, and version.'
        }
    }
    if ($choice -eq 'all') {
        return @{
            Action = 'build_all'; ShowChoice = $false; Choice = 'all'; Resuming = $resuming
            RemainingAll = $remAll; RemainingCommon = $remCommon
            Reason = if ($resuming) { "Resuming remembered choice: Build all shaders first ($effWarm already built)." } else { 'Remembered choice: Build all shaders first.' }
        }
    }
    if ($choice -eq 'common') {
        return @{
            Action = 'build_common'; ShowChoice = $false; Choice = 'common'; Resuming = $resuming
            RemainingAll = $remAll; RemainingCommon = $remCommon
            Reason = if ($resuming) { "Resuming remembered choice: Build the common ones ($effWarm already built)." } else { 'Remembered choice: Build the common ones.' }
        }
    }

    $why = if ($drvChanged) {
        'Your graphics card or driver changed since shaders were last built.'
    } elseif ($resuming) {
        "Previous build stopped with $effWarm of $effAllTotal shaders saved on disk (resumable)."
    } elseif ($scope -eq 'used') {
        'Common shaders are built, but the remaining shaders have not been prebuilt yet.'
    } elseif ($v3Listed -eq 0) {
        'First start on this install: choose how many shaders to build before playing.'
    } else {
        'Shaders are not fully built yet for this GPU, driver, and version.'
    }
    return @{
        Action = 'prompt'; ShowChoice = $true; Choice = 'common'; DefaultChoice = 'common'
        Resuming = $resuming; WarmCount = $effWarm; ListedTotal = $effAllTotal
        RemainingAll = $remAll; RemainingCommon = $remCommon; Reason = $why
    }
}

# Pure parser for stdout progress lines emitted by `victory.exe preload`.
# Whether a victory.exe / xiaohu.exe command line is the GAME, and not one of the program's short helper runs
# (shader key, settings list, ...) or a shader build. The launcher starts such helpers itself: counting them as
# "the game is already running" stopped the game from starting after a shader build (v3.1.0).
# A command line that cannot be read counts as the game.
function Test-GameCommandLine([string]$CommandLine, [switch]$IncludeBuilds) {
    if (-not $CommandLine -or -not $CommandLine.Trim()) { return $true }
    $rest = $CommandLine.Trim() -replace '^("[^"]*"|\S+)\s*', ''
    $verb = (($rest -split '\s+') | Where-Object { $_ } | Select-Object -First 1)
    if (-not $verb) { return $true }
    $helpers = @('shader-key', 'settings-schema', 'zip-logs', 'get-fsr', 'export-common', 'nv-profile', 'playthrough', 'config', 'help', '--help', '-h', '--version', '-V')
    if ($helpers -contains $verb.ToLowerInvariant()) { return $false }
    if ($verb -ieq 'preload') { return [bool]$IncludeBuilds }
    return $true
}

# Checks game_scarlett_master.exe in $Dir: distinguishes 'ok' from 'missing',
# 'cloud' (offline/recall placeholder not downloaded to this PC) and 'incomplete'
# (under 1 MB; the real executable is ~117 MB, while a cut-short copy leaves 0 bytes). A symbolic link has 0 bytes itself:
# the file is opened for its size then (its length alone, nothing is read). One that cannot be opened is no short copy.
function Get-GameExeHealth([string]$Dir) {
    try {
        if (-not $Dir) { return @{ State = 'missing'; Bytes = [int64]0; Path = '' } }
        $exe = Join-Path $Dir 'game_scarlett_master.exe'
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
            return @{ State = 'missing'; Bytes = [int64]0; Path = $exe }
        }
        $item = Get-Item -LiteralPath $exe -Force -ErrorAction Stop
        # FILE_ATTRIBUTE_OFFLINE (0x1000), RECALL_ON_OPEN (0x40000), RECALL_ON_DATA_ACCESS (0x400000).
        if (([int64]$item.Attributes -band (0x1000 -bor 0x40000 -bor 0x400000)) -ne 0) {
            return @{ State = 'cloud'; Bytes = [int64]$item.Length; Path = $exe }
        }
        $bytes = [int64]$item.Length
        if ($bytes -lt 1MB) {
            try {
                $file = New-Object IO.FileStream($exe, [IO.FileMode]::Open, [IO.FileAccess]::Read, ([IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete), 16)
                try { $bytes = [int64]$file.Length } finally { $file.Dispose() }
            } catch {
                $geErr = $_.Exception.GetBaseException()
                if ($geErr -is [IO.FileNotFoundException] -or $geErr -is [IO.DirectoryNotFoundException]) { return @{ State = 'missing'; Bytes = [int64]0; Path = $exe } }
                return @{ State = 'ok'; Bytes = $bytes; Path = $exe }
            }
        }
        if ($bytes -lt 1MB) {
            return @{ State = 'incomplete'; Bytes = $bytes; Path = $exe }
        }
        return @{ State = 'ok'; Bytes = $bytes; Path = $exe }
    } catch {
        return @{ State = 'missing'; Bytes = [int64]0; Path = '' }
    }
}

function Format-ShortBytes([int64]$Bytes) {
    if ($Bytes -lt 1KB) { return "$Bytes bytes" }
    return ('{0:N0} KB' -f ($Bytes / 1KB))
}

# The running game processes (see Test-GameCommandLine). -IncludeBuilds: shader builds count too.
function Get-GameProcesses([switch]$IncludeBuilds) {
    if (-not (Get-Process -Name victory, xiaohu -ErrorAction SilentlyContinue)) { return @() }
    try {
        $procs = @(Get-CimInstance Win32_Process -Filter "Name='victory.exe' OR Name='xiaohu.exe'" -OperationTimeoutSec 5 -ErrorAction Stop)
    } catch {
        # Fallback when CIM/WMI is unavailable: mark CommandLineUnknown so callers
        # fail safe (never classify an unfiltered process such as a shader build
        # as a killable windowless leftover).
        return @(Get-Process -Name victory, xiaohu -ErrorAction SilentlyContinue | ForEach-Object {
            $_ | Add-Member -NotePropertyName CommandLineUnknown -NotePropertyValue $true -Force -PassThru
        })
    }
    return @($procs | Where-Object { Test-GameCommandLine ([string]$_.CommandLine) -IncludeBuilds:$IncludeBuilds })
}

# Pure classifier for running game processes: separates active windowed sessions,
# starting-up local processes (< $StartupGraceSeconds old, unknown/negative age,
# or unknown command line/window state), windowless leftover processes belonging
# to this install folder, and other folders.
function Split-RunningGameProcesses {
    param(
        [object[]]$Processes = @(),
        [string]$RepoRoot = '',
        [double]$StartupGraceSeconds = 20.0
    )
    $normRepo = ''
    if ($RepoRoot) {
        $normRepo = $RepoRoot.Trim().Replace('/', '\').TrimEnd('\').ToLowerInvariant()
    }
    $windowed = New-Object 'System.Collections.Generic.List[object]'
    $startingUpLocal = New-Object 'System.Collections.Generic.List[object]'
    $windowlessLocal = New-Object 'System.Collections.Generic.List[object]'
    $windowlessOther = New-Object 'System.Collections.Generic.List[object]'
    foreach ($p in @($Processes)) {
        if ($null -eq $p) { continue }
        $hasWin = $false
        if ($p.PSObject.Properties['HasWindow']) {
            $hasWin = [bool]$p.HasWindow
        } elseif ($p.PSObject.Properties['MainWindowHandle']) {
            $mh = $p.MainWindowHandle
            if ($mh -is [IntPtr]) { $hasWin = ($mh -ne [IntPtr]::Zero) }
            else { $hasWin = ([int64]$mh -ne 0) }
        }
        if ($hasWin) {
            [void]$windowed.Add($p)
            continue
        }
        $exePath = ''
        if ($p.PSObject.Properties['ExecutablePath'] -and $p.ExecutablePath) {
            $exePath = [string]$p.ExecutablePath
        } elseif ($p.PSObject.Properties['Path'] -and $p.Path) {
            $exePath = [string]$p.Path
        }
        $normExe = $exePath.Trim().Replace('/', '\').ToLowerInvariant()
        $isLocal = $false
        if ($normRepo -and $normExe) {
            $isLocal = ($normExe -eq $normRepo) -or $normExe.StartsWith($normRepo + '\')
        }
        if ($isLocal) {
            $cmdUnknown = $false
            if ($p.PSObject.Properties['CommandLineUnknown'] -and $p.CommandLineUnknown) {
                $cmdUnknown = $true
            }
            $ageSec = -1.0
            if ($p.PSObject.Properties['AgeSeconds'] -and $null -ne $p.AgeSeconds) {
                try { $ageSec = [double]$p.AgeSeconds } catch { $ageSec = -1.0 }
            }
            # Fail safe: unknown/negative/NaN start time or unknown command line
            # is treated as starting up (never offered to kill).
            if ($cmdUnknown -or [double]::IsNaN($ageSec) -or $ageSec -lt $StartupGraceSeconds) {
                [void]$startingUpLocal.Add($p)
            } else {
                [void]$windowlessLocal.Add($p)
            }
        } else {
            [void]$windowlessOther.Add($p)
        }
    }
    return @{
        Windowed        = $windowed.ToArray()
        StartingUpLocal = $startingUpLocal.ToArray()
        WindowlessLocal = $windowlessLocal.ToArray()
        WindowlessOther = $windowlessOther.ToArray()
    }
}

# Enriches Get-GameProcesses output with live MainWindowHandle, ExecutablePath, and AgeSeconds,
# then classifies into Windowed / StartingUpLocal / WindowlessLocal / WindowlessOther.
function Resolve-RunningGameProcesses {
    param(
        [object[]]$Processes = @(),
        [string]$RepoRoot = '',
        [double]$StartupGraceSeconds = 20.0
    )
    $nowUtc = [datetime]::UtcNow
    $enriched = New-Object 'System.Collections.Generic.List[object]'
    foreach ($gp in @($Processes)) {
        if ($null -eq $gp) { continue }
        $procId = 0
        if ($gp.PSObject.Properties['ProcessId']) { $procId = [int]$gp.ProcessId }
        elseif ($gp.PSObject.Properties['Id']) { $procId = [int]$gp.Id }
        $exePath = ''
        if ($gp.PSObject.Properties['ExecutablePath'] -and $gp.ExecutablePath) {
            $exePath = [string]$gp.ExecutablePath
        }
        $cmdUnknown = -not $gp.PSObject.Properties['CommandLine'] -or [string]::IsNullOrWhiteSpace([string]$gp.CommandLine)
        if ($gp.PSObject.Properties['CommandLineUnknown'] -and $gp.CommandLineUnknown) {
            $cmdUnknown = $true
        }
        $hasWin = $false
        $winCheckFailed = $false
        $ageSec = -1.0
        if ($procId -gt 0) {
            $live = Get-Process -Id $procId -ErrorAction SilentlyContinue
            if (-not $live) { continue }
            try { $live.Refresh() } catch { }
            try { $hasWin = ($live.MainWindowHandle -ne [IntPtr]::Zero) } catch { $winCheckFailed = $true }
            if (-not $exePath) {
                try { $exePath = [string]$live.MainModule.FileName } catch { }
            }
            if (-not $winCheckFailed) {
                try { $ageSec = ($nowUtc - $live.StartTime.ToUniversalTime()).TotalSeconds } catch { $ageSec = -1.0 }
            }
        }
        [void]$enriched.Add([pscustomobject]@{
            ProcessId          = $procId
            ExecutablePath     = (ConvertFrom-StablePath $exePath)
            HasWindow          = $hasWin
            AgeSeconds         = $ageSec
            CommandLineUnknown = $cmdUnknown
        })
    }
    return (Split-RunningGameProcesses -Processes $enriched.ToArray() -RepoRoot (ConvertFrom-StablePath $RepoRoot) -StartupGraceSeconds $StartupGraceSeconds)
}

# Sleeps for $Milliseconds in short slices, invoking $Pump (WPF Dispatcher pump
# in the GUI) between slices so status text repaints and the window stays responsive.
function Wait-LeftoverPollSlice {
    param(
        [int]$Milliseconds = 250,
        [int]$SliceMs = 50,
        [scriptblock]$Pump = $null
    )
    if ($Pump) { & $Pump }
    $remaining = $Milliseconds
    while ($remaining -gt 0) {
        $step = [Math]::Min($SliceMs, $remaining)
        Start-Sleep -Milliseconds $step
        $remaining -= $step
        if ($Pump) { & $Pump }
    }
}

# Returns $true when an XGameSave commit appears to be actively writing in $SavesDir
# (a `v<N>.new` staging directory or file inside it modified within $FreshSeconds seconds).
function Test-SaveCommitInFlight {
    param(
        [string]$SavesDir = '',
        [int]$FreshSeconds = 30,
        [object]$NowUtc = $null
    )
    $SavesDir = ConvertTo-LongPath $SavesDir
    if (-not $SavesDir -or -not (Test-Path -LiteralPath $SavesDir -PathType Container)) { return $false }
    $now = if ($NowUtc -is [datetime]) { $NowUtc.ToUniversalTime() } else { [datetime]::UtcNow }
    try {
        $dirs = @(Get-ChildItem -LiteralPath $SavesDir -Directory -Recurse -Filter 'v*.new' -ErrorAction SilentlyContinue)
        foreach ($d in $dirs) {
            if ($d.Name -notmatch '^v\d+\.new$') { continue }
            if (($now - $d.LastWriteTimeUtc).TotalSeconds -le $FreshSeconds) { return $true }
            $files = @(Get-ChildItem -LiteralPath $d.FullName -File -ErrorAction SilentlyContinue)
            foreach ($f in $files) {
                if (($now - $f.LastWriteTimeUtc).TotalSeconds -le $FreshSeconds) { return $true }
            }
        }
    } catch { }
    return $false
}

# Pure decision helper for the leftover-process check before PLAY.
# Never returns 'prompt-leftover' if a game is windowed, still starting up, or
# has an XGameSave commit in flight.
function Get-LeftoverGameDecision {
    param(
        [hashtable]$Split,
        [bool]$SaveInFlight = $false
    )
    $win = @(if ($Split -and $Split.ContainsKey('Windowed')) { $Split.Windowed })
    $start = @(if ($Split -and $Split.ContainsKey('StartingUpLocal')) { $Split.StartingUpLocal })
    $local = @(if ($Split -and $Split.ContainsKey('WindowlessLocal')) { $Split.WindowlessLocal })
    $other = @(if ($Split -and $Split.ContainsKey('WindowlessOther')) { $Split.WindowlessOther })
    $localPids = @($local | ForEach-Object { [int]$_.ProcessId } | Where-Object { $_ -gt 0 })
    if ($win.Count -gt 0) {
        return @{ Action = 'block-windowed'; Reason = 'windowed game is already running'; LocalPids = $localPids }
    }
    if ($start.Count -gt 0) {
        return @{ Action = 'block-starting'; Reason = 'game process is still starting up (window not shown yet)'; LocalPids = $localPids }
    }
    if ($local.Count -gt 0 -and $SaveInFlight) {
        return @{ Action = 'wait-save'; Reason = 'XGameSave commit is in flight; waiting for save to finish before prompting'; LocalPids = $localPids }
    }
    if ($local.Count -gt 0) {
        return @{ Action = 'prompt-leftover'; Reason = 'windowless local victory.exe still running after grace wait with no save in flight'; LocalPids = $localPids }
    }
    if ($other.Count -gt 0) {
        return @{ Action = 'block-other'; Reason = 'background game process from another folder is running'; LocalPids = @() }
    }
    return @{ Action = 'allow'; Reason = 'no running game processes'; LocalPids = @() }
}

# Appends one timestamped UTC decision line to launcher-leftover.log and flushes immediately.
function Write-LeftoverDecisionLog {
    param(
        [string]$Decision,
        [string]$Detail = '',
        [int[]]$ProcessIds = @(),
        [bool]$SaveInFlight = $false,
        [string]$LogsDir = ''
    )
    try {
        $dir = if ($LogsDir) { $LogsDir } elseif (Get-Command Get-XiaohuLogsDir -ErrorAction SilentlyContinue) { Get-XiaohuLogsDir } else { '' }
        if (-not $dir) { return '' }
        if (-not (Test-Path -LiteralPath $dir -PathType Container)) {
            [void](New-Item -ItemType Directory -Force -Path $dir -ErrorAction SilentlyContinue)
        }
        $logPath = Join-Path $dir 'launcher-leftover.log'
        $stamp = [datetime]::UtcNow.ToString('yyyy-MM-ddTHH:mm:ss.fffZ', [Globalization.CultureInfo]::InvariantCulture)
        $pidList = if ($ProcessIds -and $ProcessIds.Count -gt 0) { ($ProcessIds -join ',') } else { 'none' }
        $line = "$stamp decision=$Decision pids=$pidList save_in_flight=$($SaveInFlight.ToString().ToLowerInvariant()) detail=$Detail" + [Environment]::NewLine
        $enc = New-Object System.Text.UTF8Encoding($false)
        [IO.File]::AppendAllText($logPath, $line, $enc)
        return $logPath
    } catch {
        return ''
    }
}

# Ends leftover background game processes and waits up to $TimeoutMs ms each.
# Returns the PIDs that could not be ended (empty array means all exited cleanly).
function Stop-LeftoverGameProcesses {
    param(
        [int[]]$ProcessIds = @(),
        [int]$TimeoutMs = 5000
    )
    $remaining = New-Object 'System.Collections.Generic.List[int]'
    foreach ($pidVal in @($ProcessIds)) {
        if ($pidVal -le 0) { continue }
        try {
            $proc = Get-Process -Id $pidVal -ErrorAction SilentlyContinue
            if (-not $proc) { continue }
            Stop-Process -Id $pidVal -Force -ErrorAction Stop
            $deadline = (Get-Date).AddMilliseconds($TimeoutMs)
            while ((Get-Date) -lt $deadline) {
                if (-not (Get-Process -Id $pidVal -ErrorAction SilentlyContinue)) { break }
                Start-Sleep -Milliseconds 100
            }
            if (Get-Process -Id $pidVal -ErrorAction SilentlyContinue) {
                [void]$remaining.Add($pidVal)
            }
        } catch {
            if (Get-Process -Id $pidVal -ErrorAction SilentlyContinue) {
                [void]$remaining.Add($pidVal)
            }
        }
    }
    return $remaining.ToArray()
}

# Reading a child process' output from a window's timer, without event handlers: a script block as an
# OutputDataReceived handler is called on a thread-pool thread, where PowerShell has no runspace, and that
# ends the whole program ("There is no Runspace available to run scripts in this thread"). Instead each
# stream has one pending ReadLineAsync task; Read-ProcessLines takes the finished ones and starts the next.
# Start-ProcessLineReads: call once after Process.Start() (output and error redirected); gives the table of
# pending reads that Read-ProcessLines keeps up to date.
function Start-ProcessLineReads($Process) {
    return @{ Out = $Process.StandardOutput.ReadLineAsync(); Err = $Process.StandardError.ReadLineAsync() }
}

# Puts every line written so far into $Queue (anything with Enqueue). -ToEnd: also waits shortly for the rest,
# for use once the process has ended. Returns the number of lines taken.
function Read-ProcessLines($Process, [hashtable]$Reads, $Queue, [switch]$ToEnd) {
    $taken = 0
    if (-not $Process -or -not $Reads) { return $taken }
    foreach ($name in 'Out', 'Err') {
        $task = $Reads[$name]
        $reader = $null
        try { $reader = if ($name -eq 'Out') { $Process.StandardOutput } else { $Process.StandardError } } catch { $reader = $null }
        $n = 0
        while ($task -and $reader -and $n -lt 2000) {
            if (-not $task.IsCompleted) {
                if (-not $ToEnd) { break }
                try { if (-not $task.Wait(1500)) { break } } catch { $task = $null; break }
            }
            $text = $null
            try { $text = $task.Result } catch { $task = $null; break }
            if ($null -eq $text) { $task = $null; break }
            $Queue.Enqueue([string]$text)
            $taken++
            try { $task = $reader.ReadLineAsync() } catch { $task = $null }
            $n++
        }
        $Reads[$name] = $task
    }
    return $taken
}

function ConvertFrom-PreloadProgressLine([string]$Line) {
    if (-not $Line) { return $null }
    $t = $Line.Trim()
    if ($t -match '^\[preload\]\s+phase=translate\s+(\d+)\s*/\s*(\d+)\s+\(([\d.]+)%\)\s+\|\s+([\d.]+)/s\s+\|\s+(\d+)s') {
        return @{
            Kind = 'translate'; Done = [int]$Matches[1]; Total = [int]$Matches[2]
            Percent = [double]$Matches[3]; Rate = [double]$Matches[4]; ElapsedSec = [int]$Matches[5]
            EtaSec = -1
        }
    }
    if ($t -match '^\[preload\]\s+(\d+)\s*/\s*(\d+)\s+\(([\d.]+)%\)\s+\|\s+cached:\s*(\d+)\s+\|\s+compiled:\s*(\d+)\s+\|\s+failed:\s*(\d+)\s+\|\s+([\d.]+)/s\s+\|\s+(\d+)s(?:\s+\|\s+eta:\s*(\d+)s)?') {
        return @{
            Kind = 'compile'; Done = [int]$Matches[1]; Total = [int]$Matches[2]
            Percent = [double]$Matches[3]; Cached = [int]$Matches[4]; Compiled = [int]$Matches[5]
            Failed = [int]$Matches[6]; Rate = [double]$Matches[7]; ElapsedSec = [int]$Matches[8]
            EtaSec = if ($Matches[9]) { [int]$Matches[9] } else { -1 }
        }
    }
    if ($t -match '^\[preload\]\s+milestone=([A-Za-z0-9_-]+)\s+done=(\d+)\s*/\s*(\d+)\s+\|\s+cached:\s*(\d+)\s+\|\s+compiled:\s*(\d+)\s+\|\s+failed:\s*(\d+)\s+\|\s+(\d+)s') {
        return @{
            Kind = 'milestone'; Name = $Matches[1]; Done = [int]$Matches[2]; Total = [int]$Matches[3]
            Cached = [int]$Matches[4]; Compiled = [int]$Matches[5]; Failed = [int]$Matches[6]
            ElapsedSec = [int]$Matches[7]
        }
    }
    if ($t -match '^\[preload\]\s+resuming:\s*(\d+)\s*/\s*(\d+)\s+already cached') {
        return @{ Kind = 'resuming'; Cached = [int]$Matches[1]; Total = [int]$Matches[2] }
    }
    if ($t -match '^\[preload\]\s+WARNING:\s*(.+)$') {
        return @{ Kind = 'warning'; Message = $Matches[1].Trim() }
    }
    if ($t -match '^\[preload\]\s+ERROR:\s*(.+)$') {
        return @{ Kind = 'error'; Message = $Matches[1].Trim() }
    }
    if ($t -match '^Preload complete in\s+([\d.]+)s:\s*(\d+)\s+total\s+\((\d+)\s+cached,\s*(\d+)\s+compiled,\s*(\d+)\s+failed\)') {
        return @{
            Kind = 'complete'; ElapsedSec = [double]$Matches[1]; Total = [int]$Matches[2]
            Cached = [int]$Matches[3]; Compiled = [int]$Matches[4]; Failed = [int]$Matches[5]
        }
    }
    if ($t -match '^\[preload\]\s+cancelled after\s+([\d.]+)s:\s+kept\s+(\d+)\s+cached\s+\+\s+(\d+)\s+newly compiled(?:\s+pipelines on disk\s+\(of\s+(\d+)\s+total)?') {
        return @{
            Kind = 'cancelled'; ElapsedSec = [double]$Matches[1]
            Cached = [int]$Matches[2]; Compiled = [int]$Matches[3]
            Total = if ($Matches[4]) { [int]$Matches[4] } else { 0 }
        }
    }
    return $null
}

# Opt-in switch (XIAOHU_LAUNCHER_EARLY_START / VICTORY_LAUNCHER_EARLY_START, default OFF):
# when enabled, once `preload --all` emits `milestone=tier1_ready` (menu + opening world + common
# shaders flushed on disk), the launcher automatically stops `preload` cleanly and starts the game
# immediately instead of waiting for the player to click "Play now (common ready)".
function Test-LauncherEarlyStart([string]$Raw = '') {
    $v = if ($Raw) { $Raw.Trim().ToLowerInvariant() } else { '' }
    return ($v -in @('1', 'true', 'on', 'yes'))
}

# One bar for the whole shader build. Step 1 (translating shaders) fills the first part, step 2 (building
# pipelines) the rest; with no step 1 (every shader already translated) step 2 has the whole bar. The percent
# in the text is the bar's own value, so the two always agree, and the bar never moves back.
#   $Parsed: a 'translate' or 'compile' line from ConvertFrom-PreloadProgressLine
#   $TranslateSeen: a 'translate' line came earlier in this build
#   $Shown: the bar's value now (0..100)
#   $Tier1Ready: true once `milestone=tier1_ready` has fired in a two-stage `--all` build
function Get-PrebuildBarState([hashtable]$Parsed, [bool]$TranslateSeen, [double]$Shown, [bool]$Tier1Ready = $false) {
    $share = 40.0   # step 1's part of the bar: a full rebuild here took 2.5 min translating and 3.5 min building
    $p = [Math]::Min(100.0, [Math]::Max(0.0, [double]$Parsed.Percent))
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $done = ([int]$Parsed.Done).ToString('N0', $inv); $total = ([int]$Parsed.Total).ToString('N0', $inv)
    if ($Parsed.Kind -eq 'translate') {
        if ($Tier1Ready) {
            $v = $Shown
            return @{
                Value = $v
                Count = ('{0}% (step 2 of 2)' -f $v.ToString('N1', $inv))
                Detail = "Menu and common shaders ready; translating remaining world shaders, $done / $total ($([int]$Parsed.ElapsedSec)s elapsed)."
            }
        }
        $v = [Math]::Max($Shown, $p * $share / 100.0)
        return @{
            Value = $v
            Count = ('{0}% (step 1 of 2)' -f $v.ToString('N1', $inv))
            Detail = "Step 1 of 2: translating shaders, $done / $total ($([int]$Parsed.ElapsedSec)s elapsed)."
        }
    }
    if ($Parsed.Kind -eq 'compile') {
        $v = if ($TranslateSeen) { $share + $p * (100.0 - $share) / 100.0 } else { $p }
        $v = [Math]::Max($Shown, $v)
        $step = if ($TranslateSeen) { ' (step 2 of 2)' } else { '' }
        $lead = if ($TranslateSeen) { 'Step 2 of 2: building pipelines' } else { 'Building pipelines' }
        return @{
            Value = $v
            Count = ('{0}%{1}' -f $v.ToString('N1', $inv), $step)
            Detail = ("{0}, {1} / {2} | already built: {3} | built now: {4} | {5}s elapsed" -f $lead, $done, $total,
                ([int]$Parsed.Cached).ToString('N0', $inv), ([int]$Parsed.Compiled).ToString('N0', $inv), [int]$Parsed.ElapsedSec)
        }
    }
    return $null
}

# Reads/writes prebuild_choice in launcher.ini (ask | all | common | now), keeping all other keys intact.
function Get-SavedPrebuildChoice([string]$RepoRoot) {
    try {
        $p = Join-Path $RepoRoot 'launcher.ini'
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            foreach ($l in [IO.File]::ReadAllLines($p)) {
                if ($l -match '^\s*prebuild_choice\s*=(.*)$') {
                    $v = $Matches[1].Trim().ToLowerInvariant()
                    if ($v -in @('ask', 'all', 'common', 'now')) { return $v }
                }
            }
        }
    } catch { }
    return 'ask'
}

function Save-PrebuildChoice([string]$RepoRoot, [string]$Choice) {
    $v = "$Choice".Trim().ToLowerInvariant()
    if ($v -notin @('ask', 'all', 'common', 'now')) { $v = 'ask' }
    $p = Join-Path $RepoRoot 'launcher.ini'
    $h = @{}
    if (Test-Path -LiteralPath $p -PathType Leaf) {
        foreach ($l in [IO.File]::ReadAllLines($p)) {
            if ($l -match '^\s*([A-Za-z0-9_]+)\s*=(.*)$') { $h[$Matches[1].ToLowerInvariant()] = $Matches[2].Trim() }
        }
    }
    $h['prebuild_choice'] = $v
    $lines = @("# Xiaohu-Launcher.cmd's own choices. The game does not read this file; victory-settings.txt is the game's.")
    foreach ($k in ($h.Keys | Sort-Object)) { $lines += "$k=$($h[$k])" }
    [IO.File]::WriteAllText($p, (($lines -join "`r`n") + "`r`n"), (New-Object Text.UTF8Encoding($false)))
}

# Exact shared option texts for both the WPF launcher dialog and the console prompt.
function Get-PrebuildOptionTexts($AllEst, $CommonEst) {
    # (The common ones are the choice for playing; all of them is long work at full load, and nobody has to do it.)
    return @{
        AllTitle    = Get-StartText 'build_all'
        AllDesc     = Get-StartText 'build_all_about' @($(if ($AllEst -and $AllEst.Minutes) { $AllEst.Minutes } else { 7 }))
        CommonTitle = Get-StartText 'build_common'
        CommonDesc  = Get-StartText 'build_common_about' @($(if ($CommonEst -and $CommonEst.Minutes) { $CommonEst.Minutes } else { 2 }))
        NowTitle    = Get-StartText 'build_none'
        NowDesc     = Get-StartText 'build_none_about'
    }
}

# ---- Logs folder and shader-build log writer (shared by launcher, console preload, and report) -----------------

# Primary folder for game and shader-build logs. Honors VICTORY_HOME / XIAOHU_HOME when set (e.g. tests or
# portable setups), otherwise %LOCALAPPDATA%\victory\logs, falling back to %TEMP%\victory-logs.
function Get-XiaohuLogsDir([string]$LocalAppData = '') {
    try {
        if ($env:VICTORY_HOME -and "$($env:VICTORY_HOME)".Trim()) {
            return (Join-Path "$($env:VICTORY_HOME)".Trim() 'logs')
        }
        if ($env:XIAOHU_HOME -and "$($env:XIAOHU_HOME)".Trim()) {
            return (Join-Path "$($env:XIAOHU_HOME)".Trim() 'logs')
        }
        $lad = if ("$LocalAppData".Trim()) { "$LocalAppData".Trim() }
            elseif ($env:LOCALAPPDATA -and "$($env:LOCALAPPDATA)".Trim()) { "$($env:LOCALAPPDATA)".Trim() }
            else { [Environment]::GetFolderPath('LocalApplicationData') }
        if ($lad) { return (Join-Path $lad 'victory\logs') }
        if ($env:TEMP -and "$($env:TEMP)".Trim()) { return (Join-Path "$($env:TEMP)".Trim() 'victory-logs') }
    } catch { }
    return ''
}

# Ordered list of log folders searched by report.ps1 and launcher-gui.ps1.
function Get-XiaohuLogSearchDirs([string]$LocalAppData = '', [bool]$IncludeHomeEnv = $true) {
    $dirs = New-Object System.Collections.Generic.List[string]
    $seen = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    $add = {
        param([string]$p)
        $t = "$p".Trim()
        if ($t -and $seen.Add($t)) { $dirs.Add($t) }
    }
    $lad = if ("$LocalAppData".Trim()) { "$LocalAppData".Trim() } else { '' }
    if ($lad) { & $add (Join-Path $lad 'victory\logs') }
    if ($IncludeHomeEnv -and $env:VICTORY_HOME -and "$($env:VICTORY_HOME)".Trim()) {
        & $add (Join-Path "$($env:VICTORY_HOME)".Trim() 'logs')
    }
    if ($lad) { & $add (Join-Path $lad 'xiaohu\logs') }
    if ($IncludeHomeEnv -and $env:XIAOHU_HOME -and "$($env:XIAOHU_HOME)".Trim()) {
        & $add (Join-Path "$($env:XIAOHU_HOME)".Trim() 'logs')
    }
    return @($dirs)
}

# Lightweight privacy scrubber for shader-build log lines: removes paths, user names, computer names, and
# e-mail addresses without WMI calls so it is safe to run on the UI dispatcher timer. Never throws.
function Format-SafeLogText([string]$Text, [string[]]$ExtraNames = @()) {
    try {
        if ($null -eq $Text) { return '' }
        $t = ("$Text" -replace '[\x00-\x1f\x7f-\x9f\u2028\u2029]+', ' ').Trim()
        if (-not $t) { return '' }

        $folders = New-Object System.Collections.Generic.List[object]
        $addDir = {
            param($p, $as)
            $s = "$p".Trim().Trim('"').TrimEnd('\')
            if ($s.Length -ge 3) { $folders.Add([pscustomobject]@{ Path = $s; As = $as }) }
        }
        & $addDir $env:LOCALAPPDATA '%LOCALAPPDATA%'
        & $addDir $env:APPDATA '%APPDATA%'
        & $addDir $env:TEMP '%TEMP%'
        & $addDir $env:USERPROFILE '%USERPROFILE%'
        foreach ($f in ($folders | Sort-Object { $_.Path.Length } -Descending)) {
            $pat = [regex]::Escape($f.Path) -replace '\\\\', '(?:\\{1,2}|/)'
            $t = [regex]::Replace($t, $pat + '(?=$|[\\/''"),;:\s])', $f.As.Replace('$', '$$'), 'IgnoreCase')
        }

        $t = [regex]::Replace($t, "(['""])((?:[A-Za-z]:|%[A-Za-z_]+%)[\\/]|\\\\|//)(?!<)[^'""]+\1(?![\w'""])", '$1$2<path>$1')
        $t = [regex]::Replace($t, "(?<![A-Za-z])([A-Za-z]:|%[A-Za-z_]+%)[\\/](?!<)(?:(?!: ).)*", '$1\<path>')
        $t = [regex]::Replace($t, "(?<![\w:\\/])(?:\\\\|//)(?!<)(?:(?!: ).)*", '\\<path>')
        $t = [regex]::Replace($t, "(?<![\w<>%:\\/.])(?:\.{1,2}\\|\\(?=[^\s\\'""<>|:]+\\))(?![<\\])(?:(?!: ).)*", '\<path>')
        $t = [regex]::Replace($t, '(?i)/(?:Users|home)/[^/\s]+', '/<user>')
        $t = [regex]::Replace($t, '[\w.+-]+@[\w-]+(?:\.[\w-]+)+', '<e-mail>')

        $names = New-Object System.Collections.Generic.List[string]
        $addName = {
            param($n)
            $s = "$n".Trim()
            if ($s.Length -ge 2 -and -not $names.Contains($s)) { $names.Add($s) }
        }
        foreach ($n in @($env:USERNAME, $env:COMPUTERNAME, $env:USERDOMAIN, ($env:LOGONSERVER -replace '^\\+', ''))) { & $addName $n }
        try { & $addName ([Environment]::UserName); & $addName ([Environment]::MachineName) } catch { }
        try { if ($env:USERPROFILE) { & $addName (Split-Path $env:USERPROFILE -Leaf) } } catch { }
        foreach ($n in @($ExtraNames)) { & $addName $n }
        foreach ($n in ($names | Sort-Object Length -Descending)) {
            $as = if ($n -eq $env:COMPUTERNAME -or $n -eq [Environment]::MachineName) { '<computer>' } else { '<user>' }
            $t = [regex]::Replace($t, '(?<![A-Za-z0-9])' + [regex]::Escape($n) + '(?![A-Za-z0-9])', $as, 'IgnoreCase')
        }
        return $t
    } catch {
        return ''
    }
}

function Format-ShaderBuildStartLine {
    param(
        [datetime]$At,
        [string]$Scope,
        [int]$Threads,
        [string]$Version = '',
        [bool]$Resumed = $false,
        [int]$ResumedFrom = 0,
        [int]$ResumedTotal = 0
    )
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $ts = $At.ToString('yyyy-MM-dd HH:mm:ss', $inv)
    $sc = if ("$Scope".Trim().ToLowerInvariant() -eq 'all') { 'all' } else { 'common' }
    $th = if ($Threads -gt 0) { $Threads } else { [Environment]::ProcessorCount }
    $verClean = Format-SafeLogText $Version
    if (-not $verClean) { $verClean = 'unknown' }
    $resStr = if ($Resumed -and $ResumedFrom -gt 0) {
        if ($ResumedTotal -gt 0) { "yes (from $ResumedFrom of $ResumedTotal)" } else { "yes (from $ResumedFrom)" }
    } elseif ($Resumed) {
        'yes'
    } else {
        'no'
    }
    return "$ts start: scope=$sc; threads=$th; resumed=$resStr; version=$verClean"
}

function Format-ShaderBuildProgressLine {
    param(
        [datetime]$At,
        [int]$Step,
        [int]$Done,
        [int]$Total,
        [double]$Rate,
        [int]$ElapsedSec,
        [int]$EtaSec = -1
    )
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $ts = $At.ToString('yyyy-MM-dd HH:mm:ss', $inv)
    $st = if ($Step -eq 1) { 1 } else { 2 }
    $rateTxt = ([Math]::Max(0.0, $Rate)).ToString('0.0', $inv)
    $el = [Math]::Max(0, $ElapsedSec)
    $etaPart = if ($EtaSec -ge 0) { "; eta=${EtaSec}s" } else { '' }
    return "$ts progress: step=$st; done=$Done/$Total; rate=$rateTxt/s; elapsed=${el}s$etaPart"
}

function Format-ShaderBuildAlertLine {
    param(
        [datetime]$At,
        [string]$Level,
        [string]$Message,
        [string[]]$ExtraNames = @()
    )
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $ts = $At.ToString('yyyy-MM-dd HH:mm:ss', $inv)
    $lvl = if ("$Level".Trim().ToUpperInvariant() -eq 'ERROR') { 'ERROR' } else { 'WARNING' }
    $msg = Format-SafeLogText $Message $ExtraNames
    if (-not $msg) { $msg = '(empty)' }
    return "$ts ${lvl}: $msg"
}

function Format-ShaderBuildEndLine {
    param(
        [datetime]$At,
        [string]$Outcome,
        [int]$ExitCode,
        [int]$Cached,
        [int]$Built,
        [int]$Failed,
        [int]$Total,
        [double]$ElapsedSec,
        [double]$AvgRate
    )
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $ts = $At.ToString('yyyy-MM-dd HH:mm:ss', $inv)
    $oc = "$Outcome".Trim().ToLowerInvariant()
    if ($oc -notin @('finished', 'cancelled', 'failed')) { $oc = 'failed' }
    $elTxt = ([Math]::Max(0.0, $ElapsedSec)).ToString('0.0', $inv)
    $rateTxt = ([Math]::Max(0.0, $AvgRate)).ToString('0.0', $inv)
    $totPart = if ($Total -gt 0) { "; total=$Total" } else { '' }
    return "$ts end: outcome=$oc; exit_code=$ExitCode; cached=$Cached; built=$Built; failed=$Failed$totPart; elapsed=${elTxt}s; avg_rate=$rateTxt/s"
}

# Returns $true when a progress line may be written: first line always, then at most once every $MinSeconds.
function Test-ShaderBuildProgressThrottle([object]$LastLoggedAt, [datetime]$Now, [double]$MinSeconds = 30.0) {
    if ($null -eq $LastLoggedAt) { return $true }
    try {
        $prev = [datetime]$LastLoggedAt
        return (($Now - $prev).TotalSeconds -ge $MinSeconds)
    } catch {
        return $true
    }
}

# Keeps at most the $Keep newest shader-build-*.log files in $LogsDir; swallows all I/O errors.
function Remove-OldShaderBuildLogs([string]$LogsDir, [int]$Keep = 10) {
    try {
        if (-not $LogsDir -or $Keep -lt 1 -or -not (Test-Path -LiteralPath $LogsDir -PathType Container)) { return 0 }
        $files = @(Get-ChildItem -LiteralPath $LogsDir -Filter 'shader-build-*.log' -File -ErrorAction SilentlyContinue |
            Sort-Object @{ Expression = { $_.LastWriteTimeUtc }; Descending = $true }, @{ Expression = { $_.Name }; Descending = $true })
        if ($files.Count -le $Keep) { return 0 }
        $removed = 0
        for ($i = $Keep; $i -lt $files.Count; $i++) {
            try {
                Remove-Item -LiteralPath $files[$i].FullName -Force -ErrorAction Stop
                $removed++
            } catch { }
        }
        return $removed
    } catch {
        return 0
    }
}

# Appends one line to a shader-build log file, swallowing every error so logging can never break the UI or build.
function Write-ShaderBuildLogRaw([hashtable]$Logger, [string]$Line) {
    if (-not $Logger -or -not $Logger.Path -or -not $Line) { return }
    try {
        [IO.File]::AppendAllText([string]$Logger.Path, "$Line`r`n", (New-Object Text.UTF8Encoding($false)))
    } catch { }
}

# Creates a shader-build logger state object and writes the start line. Safe to call on the UI thread; never throws.
function New-ShaderBuildLogger {
    param(
        [string]$LogsDir,
        [string]$Scope,
        [int]$Threads = 0,
        [string]$Version = '',
        [bool]$Resumed = $false,
        [int]$ResumedFrom = 0,
        [int]$ResumedTotal = 0,
        [int]$Keep = 10,
        [double]$ThrottleSec = 30.0,
        [object]$StartedAt = $null
    )
    $now = if ($null -ne $StartedAt) { [datetime]$StartedAt } else { Get-Date }
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $sc = if ("$Scope".Trim().ToLowerInvariant() -eq 'all') { 'all' } else { 'common' }
    $th = if ($Threads -gt 0) { $Threads } else { [Environment]::ProcessorCount }
    $logPath = ''
    try {
        if ($LogsDir) {
            if (-not (Test-Path -LiteralPath $LogsDir -PathType Container)) {
                New-Item -ItemType Directory -Force -Path $LogsDir -ErrorAction Stop | Out-Null
            }
            $logPath = Join-Path $LogsDir ("shader-build-{0}.log" -f $now.ToString('yyyyMMdd-HHmmss', $inv))
        }
    } catch { $logPath = '' }

    $logger = @{
        LogsDir            = $LogsDir
        Path               = $logPath
        Scope              = $sc
        Threads            = $th
        Version            = $Version
        Resumed            = $Resumed
        ResumedFrom        = $ResumedFrom
        ResumedTotal       = $ResumedTotal
        Keep               = $Keep
        ThrottleSec        = $ThrottleSec
        StartedAt          = $now
        LastProgressAt     = $null
        LastAlertSig       = ''
        Total              = $ResumedTotal
        Cached             = $ResumedFrom
        Compiled           = 0
        Failed             = 0
        LastStep           = 0
        LastDone           = 0
        LastRate           = 0.0
        LastEtaSec         = -1
        SeenComplete       = $false
        SeenCancelled      = $false
        CompleteElapsedSec = 0.0
        Closed             = $false
    }
    try {
        if ($logger.Path) {
            $startLine = Format-ShaderBuildStartLine -At $now -Scope $sc -Threads $th -Version $Version -Resumed $Resumed -ResumedFrom $ResumedFrom -ResumedTotal $ResumedTotal
            [IO.File]::WriteAllText($logger.Path, "$startLine`r`n", (New-Object Text.UTF8Encoding($false)))
            [void](Remove-OldShaderBuildLogs $LogsDir $Keep)
        }
    } catch { }
    return $logger
}

# A PC that went down in the middle of a shader build (all cores at full load for many minutes) gets the next one gently.
# Whether Windows wrote, within three days of $Since, that the PC had stopped without being shut down. False where it cannot be read.
function Test-PcWentDown([datetime]$Since) {
    try {
        $all = @(Get-WinEvent -FilterHashtable @{ LogName = 'System'; Id = 41, 6008; StartTime = $Since; EndTime = $Since.AddDays(3) } -MaxEvents 50 -ErrorAction Stop)
        return @($all | Where-Object { $_.ProviderName -in 'Microsoft-Windows-Kernel-Power', 'EventLog' }).Count -gt 0
    } catch { return $false }
}
# Whether a build stopped without any end in its log and the PC went down behind its start, with no finished one since. $Down: tests.
function Test-BuildTookPcDown([string]$LogsDir, [scriptblock]$Down = { param($t) Test-PcWentDown $t }) {
    try {
        if (-not $LogsDir -or -not [IO.Directory]::Exists($LogsDir)) { return $false }
        foreach ($f in @([IO.Directory]::GetFiles($LogsDir, 'shader-build-*.log') | Sort-Object -Descending)) {
            if ([IO.Path]::GetFileName($f) -notmatch '^shader-build-(\d{8}-\d{6})\.log$') { continue }
            $began = [datetime]::ParseExact($Matches[1], 'yyyyMMdd-HHmmss', [Globalization.CultureInfo]::InvariantCulture)
            $end = [regex]::Match([IO.File]::ReadAllText($f), '(?m)^\S+ \S+ end: outcome=(\w+)')
            if ($end.Groups[1].Value -eq 'finished') { return $false }
            if (-not $end.Success -and (& $Down $began)) { return $true }
        }
    } catch { }
    return $false
}
function Get-GentleThreads([int]$Logical = [Environment]::ProcessorCount) { return [int][Math]::Max(2, [Math]::Min(4, [Math]::Floor($Logical / 4))) }
# The threads of a gentle build, 0 for an ordinary one: also where the player has named a number (a line, the window, settings.ini).
# (XIAOHU_WORKERS_BY_LAUNCHER=1: what the environment says is the launcher's own.)
function Get-GentleBuild([string]$LogsDir, $Menu, [string]$Repo, [scriptblock]$Down = { param($t) Test-PcWentDown $t }) {
    try {
        foreach ($n in 'PIPELINE_WORKERS', 'PRELOAD_THREADS', 'PRELOAD_CPU') {
            foreach ($k in "XIAOHU_$n", "VICTORY_$n") {
                if ("$(if ($Menu) { $Menu[$k] })".Trim() -or ("$env:XIAOHU_WORKERS_BY_LAUNCHER" -ne '1' -and "$([Environment]::GetEnvironmentVariable($k))".Trim())) { return 0 }
            }
        }
        if (-not (Test-BuildTookPcDown $LogsDir $Down)) { return 0 }
        $ini = Get-TitleIniPath $Menu $Repo
        if ($ini -and [IO.File]::Exists($ini) -and [regex]::IsMatch([IO.File]::ReadAllText($ini), '(?im)^\s*preload_threads\s*=\s*(?!default\b)[a-z0-9]')) { return 0 }
        return (Get-GentleThreads)
    } catch { return 0 }
}
# What victory.exe is told for it, for the build alone. (The first name it looks at, and that the count is not one meant for playing.)
function Get-GentleEnv([int]$Threads) { return @{ XIAOHU_PIPELINE_WORKERS = "$Threads"; XIAOHU_WORKERS_BY_LAUNCHER = '0' } }
# Sets it in this process and gives back what was there; that goes back in when the build has ended, before the game starts.
function Enter-GentleBuild([int]$Threads) {
    $was = @{}
    if ($Threads) { $set = Get-GentleEnv $Threads; foreach ($k in $set.Keys) { $was[$k] = [Environment]::GetEnvironmentVariable($k); Set-Item "Env:$k" $set[$k] } }
    return $was
}
function Exit-GentleBuild($Was) { foreach ($k in $Was.Keys) { if ($null -eq $Was[$k]) { Remove-Item "Env:$k" -ErrorAction SilentlyContinue } else { Set-Item "Env:$k" $Was[$k] } } }

# Feeds one output line from `victory.exe preload` into the logger. Call only on the UI timer tick or main thread.
function Write-ShaderBuildLogLine {
    param(
        [hashtable]$Logger,
        [string]$RawLine,
        [hashtable]$Parsed = $null,
        [object]$Now = $null
    )
    if (-not $Logger -or $Logger.Closed) { return }
    try {
        $at = if ($null -ne $Now) { [datetime]$Now } else { Get-Date }
        $p = if ($null -ne $Parsed) { $Parsed } else { ConvertFrom-PreloadProgressLine $RawLine }
        if (-not $p) {
            $t = if ($null -ne $RawLine) { "$RawLine".Trim() } else { '' }
            if ($t -match '^Preloading\s+(\d+)\s+') {
                $Logger.Total = [int]$Matches[1]
            } elseif ($t -match '^(?:\S+Z\s+)?(WARNING|WARN|ERROR):\s*(.+)$') {
                $lvl = if ($Matches[1].ToUpperInvariant() -eq 'ERROR') { 'ERROR' } else { 'WARNING' }
                $msg = $Matches[2].Trim()
                $sig = "$lvl|$msg"
                if ($msg -and $sig -ne $Logger.LastAlertSig) {
                    $Logger.LastAlertSig = $sig
                    Write-ShaderBuildLogRaw $Logger (Format-ShaderBuildAlertLine -At $at -Level $lvl -Message $msg)
                }
            }
            return
        }
        switch ($p.Kind) {
            'resuming' {
                $Logger.Cached = [int]$p.Cached
                if ([int]$p.Total -gt 0) { $Logger.Total = [int]$p.Total }
                if (-not $Logger.Resumed -and [int]$p.Cached -gt 0) {
                    $Logger.Resumed = $true
                    $Logger.ResumedFrom = [int]$p.Cached
                    $inv = [Globalization.CultureInfo]::InvariantCulture
                    Write-ShaderBuildLogRaw $Logger ("{0} resumed: {1}/{2} already cached" -f $at.ToString('yyyy-MM-dd HH:mm:ss', $inv), [int]$p.Cached, [int]$p.Total)
                }
            }
            'translate' {
                $Logger.LastStep = 1
                $Logger.LastDone = [int]$p.Done
                $Logger.LastRate = [double]$p.Rate
                $Logger.LastEtaSec = -1
                if (Test-ShaderBuildProgressThrottle $Logger.LastProgressAt $at $Logger.ThrottleSec) {
                    $Logger.LastProgressAt = $at
                    Write-ShaderBuildLogRaw $Logger (Format-ShaderBuildProgressLine -At $at -Step 1 -Done ([int]$p.Done) -Total ([int]$p.Total) -Rate ([double]$p.Rate) -ElapsedSec ([int]$p.ElapsedSec) -EtaSec -1)
                }
            }
            'compile' {
                $Logger.LastStep = 2
                $Logger.LastDone = [int]$p.Done
                if ([int]$p.Total -gt 0) { $Logger.Total = [int]$p.Total }
                $Logger.Cached = [int]$p.Cached
                $Logger.Compiled = [int]$p.Compiled
                $Logger.Failed = [int]$p.Failed
                $Logger.LastRate = [double]$p.Rate
                $Logger.LastEtaSec = [int]$p.EtaSec
                if (Test-ShaderBuildProgressThrottle $Logger.LastProgressAt $at $Logger.ThrottleSec) {
                    $Logger.LastProgressAt = $at
                    Write-ShaderBuildLogRaw $Logger (Format-ShaderBuildProgressLine -At $at -Step 2 -Done ([int]$p.Done) -Total ([int]$p.Total) -Rate ([double]$p.Rate) -ElapsedSec ([int]$p.ElapsedSec) -EtaSec ([int]$p.EtaSec))
                }
            }
            'warning' {
                $msg = [string]$p.Message
                $sig = "WARNING|$msg"
                if ($msg -and $sig -ne $Logger.LastAlertSig) {
                    $Logger.LastAlertSig = $sig
                    Write-ShaderBuildLogRaw $Logger (Format-ShaderBuildAlertLine -At $at -Level 'WARNING' -Message $msg)
                }
            }
            'error' {
                $msg = [string]$p.Message
                $sig = "ERROR|$msg"
                if ($msg -and $sig -ne $Logger.LastAlertSig) {
                    $Logger.LastAlertSig = $sig
                    Write-ShaderBuildLogRaw $Logger (Format-ShaderBuildAlertLine -At $at -Level 'ERROR' -Message $msg)
                }
            }
            'complete' {
                $Logger.SeenComplete = $true
                $Logger.CompleteElapsedSec = [double]$p.ElapsedSec
                if ([int]$p.Total -gt 0) { $Logger.Total = [int]$p.Total }
                $Logger.Cached = [int]$p.Cached
                $Logger.Compiled = [int]$p.Compiled
                $Logger.Failed = [int]$p.Failed
            }
            'cancelled' {
                $Logger.SeenCancelled = $true
                $Logger.CompleteElapsedSec = [double]$p.ElapsedSec
                $Logger.Cached = [int]$p.Cached
                $Logger.Compiled = [int]$p.Compiled
                if ([int]$p.Total -gt 0) { $Logger.Total = [int]$p.Total }
            }
        }
    } catch { }
}

# Writes the final end line and enforces keep-N pruning. Idempotent and never throws.
function Complete-ShaderBuildLog {
    param(
        [hashtable]$Logger,
        [int]$ExitCode,
        [bool]$CancelRequested = $false,
        [object]$Now = $null
    )
    if (-not $Logger -or $Logger.Closed) { return }
    $Logger.Closed = $true
    try {
        $at = if ($null -ne $Now) { [datetime]$Now } else { Get-Date }
        $outcome = if ($CancelRequested -or $Logger.SeenCancelled -or $ExitCode -eq 130) {
            'cancelled'
        } elseif ($ExitCode -eq 0) {
            'finished'
        } else {
            'failed'
        }
        $elapsed = if ([double]$Logger.CompleteElapsedSec -gt 0.0) {
            [double]$Logger.CompleteElapsedSec
        } else {
            [Math]::Max(0.0, ($at - [datetime]$Logger.StartedAt).TotalSeconds)
        }
        $avgRate = if ([int]$Logger.Compiled -gt 0 -and $elapsed -gt 0.05) {
            [double]$Logger.Compiled / $elapsed
        } else {
            0.0
        }
        $endLine = Format-ShaderBuildEndLine -At $at -Outcome $outcome -ExitCode $ExitCode -Cached ([int]$Logger.Cached) -Built ([int]$Logger.Compiled) -Failed ([int]$Logger.Failed) -Total ([int]$Logger.Total) -ElapsedSec $elapsed -AvgRate $avgRate
        Write-ShaderBuildLogRaw $Logger $endLine
        [void](Remove-OldShaderBuildLogs ([string]$Logger.LogsDir) ([int]$Logger.Keep))
    } catch { }
}

# ---- SSD drive detection & pipeline LRU cap eligibility (NVIDIA + SSD gate) -------------------------------------

# Detects whether $Path (e.g. the pipeline cache folder) resides on a local fixed, non-USB, single-extent SSD
# without a seek penalty (IOCTL_STORAGE_QUERY_PROPERTY + StorageDeviceSeekPenaltyProperty). Treats unknown,
# network/UNC, removable/USB, and spanned/multi-disk volumes as not SSD. Never throws.
function Get-CacheDriveSsdStatus([string]$Path) {
    if (-not $Path -or -not "$Path".Trim()) {
        return @{ IsSsd = $false; Reason = 'unknown cache path' }
    }
    try {
        if (-not ('XiaohuDriveProbe' -as [type])) {
            Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class XiaohuDriveProbe {
    const uint FILE_SHARE_READ = 1, FILE_SHARE_WRITE = 2, FILE_SHARE_DELETE = 4;
    const uint OPEN_EXISTING = 3;
    const uint FILE_FLAG_BACKUP_SEMANTICS = 0x02000000;
    const uint VOLUME_NAME_GUID = 1;
    const uint DRIVE_REMOVABLE = 2, DRIVE_FIXED = 3, DRIVE_REMOTE = 4, DRIVE_CDROM = 5, DRIVE_RAMDISK = 6;
    const uint IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS = 0x00560000;
    const uint IOCTL_STORAGE_QUERY_PROPERTY = 0x002D1400;
    const uint ERROR_MORE_DATA = 234;
    const int BusTypeUsb = 7;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern SafeFileHandle CreateFileW(string lpFileName, uint dwDesiredAccess, uint dwShareMode,
        IntPtr lpSecurityAttributes, uint dwCreationDisposition, uint dwFlagsAndAttributes, IntPtr hTemplateFile);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern uint GetFinalPathNameByHandleW(SafeFileHandle hFile, StringBuilder lpszFilePath, uint cchFilePath, uint dwFlags);

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    static extern uint GetDriveTypeW(string lpRootPathName);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool DeviceIoControl(SafeFileHandle hDevice, uint dwIoControlCode,
        IntPtr lpInBuffer, uint nInBufferSize, IntPtr lpOutBuffer, uint nOutBufferSize,
        out uint lpBytesReturned, IntPtr lpOverlapped);

    [StructLayout(LayoutKind.Sequential)]
    struct STORAGE_PROPERTY_QUERY {
        public uint PropertyId;
        public uint QueryType;
        public byte AdditionalParameters;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct DEVICE_SEEK_PENALTY_DESCRIPTOR {
        public uint Version;
        public uint Size;
        [MarshalAs(UnmanagedType.U1)] public bool IncursSeekPenalty;
    }

    static bool? QuerySeekPenalty(SafeFileHandle h) {
        var q = new STORAGE_PROPERTY_QUERY { PropertyId = 7, QueryType = 0, AdditionalParameters = 0 }; // StorageDeviceSeekPenaltyProperty
        int qSize = Marshal.SizeOf(typeof(STORAGE_PROPERTY_QUERY));
        int dSize = Marshal.SizeOf(typeof(DEVICE_SEEK_PENALTY_DESCRIPTOR));
        IntPtr qPtr = Marshal.AllocHGlobal(qSize);
        IntPtr dPtr = Marshal.AllocHGlobal(dSize);
        try {
            Marshal.StructureToPtr(q, qPtr, false);
            uint ret;
            if (!DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, qPtr, (uint)qSize, dPtr, (uint)dSize, out ret, IntPtr.Zero))
                return null;
            if (ret < (uint)dSize) return null;
            var d = (DEVICE_SEEK_PENALTY_DESCRIPTOR)Marshal.PtrToStructure(dPtr, typeof(DEVICE_SEEK_PENALTY_DESCRIPTOR));
            return d.IncursSeekPenalty;
        } finally {
            Marshal.FreeHGlobal(qPtr);
            Marshal.FreeHGlobal(dPtr);
        }
    }

    static void QueryDeviceProps(SafeFileHandle h, out bool isUsb, out bool? removable) {
        isUsb = false;
        removable = null;
        var q = new STORAGE_PROPERTY_QUERY { PropertyId = 0, QueryType = 0, AdditionalParameters = 0 }; // StorageDeviceProperty
        int qSize = Marshal.SizeOf(typeof(STORAGE_PROPERTY_QUERY));
        int outSize = 512;
        IntPtr qPtr = Marshal.AllocHGlobal(qSize);
        IntPtr outPtr = Marshal.AllocHGlobal(outSize);
        try {
            Marshal.StructureToPtr(q, qPtr, false);
            uint ret;
            if (!DeviceIoControl(h, IOCTL_STORAGE_QUERY_PROPERTY, qPtr, (uint)qSize, outPtr, (uint)outSize, out ret, IntPtr.Zero))
                return;
            if (ret < 32) return;
            // STORAGE_DEVICE_DESCRIPTOR offsets: RemovableMedia at 10 (byte), BusType at 28 (int32).
            byte rem = Marshal.ReadByte(outPtr, 10);
            int bus = Marshal.ReadInt32(outPtr, 28);
            removable = (rem != 0);
            isUsb = (bus == BusTypeUsb);
        } finally {
            Marshal.FreeHGlobal(qPtr);
            Marshal.FreeHGlobal(outPtr);
        }
    }

    public static string Probe(string path) {
        if (string.IsNullOrWhiteSpace(path)) return "not_ssd:unknown cache path";
        string cur = path;
        while (!Directory.Exists(cur) && !File.Exists(cur)) {
            string parent = Path.GetDirectoryName(cur);
            if (string.IsNullOrEmpty(parent) || parent == cur) return "not_ssd:unknown drive";
            cur = parent;
        }
        string finalPath;
        using (var dh = CreateFileW(cur, 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, IntPtr.Zero, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, IntPtr.Zero)) {
            if (dh.IsInvalid) return "not_ssd:unknown drive";
            var sb = new StringBuilder(512);
            uint n = GetFinalPathNameByHandleW(dh, sb, (uint)sb.Capacity, VOLUME_NAME_GUID);
            if (n == 0) return "not_ssd:unknown drive";
            if (n >= sb.Capacity) {
                sb = new StringBuilder((int)n + 1);
                n = GetFinalPathNameByHandleW(dh, sb, (uint)sb.Capacity, VOLUME_NAME_GUID);
                if (n == 0) return "not_ssd:unknown drive";
            }
            finalPath = sb.ToString();
        }
        if (finalPath.StartsWith(@"\\?\UNC\", StringComparison.OrdinalIgnoreCase))
            return "not_ssd:network drive";
        int slashCount = 0, fourthSlash = -1;
        for (int i = 0; i < finalPath.Length; i++) {
            if (finalPath[i] == '\\') {
                slashCount++;
                if (slashCount == 4) { fourthSlash = i; break; }
            }
        }
        if (fourthSlash < 0) return "not_ssd:unknown drive";
        string volRoot = finalPath.Substring(0, fourthSlash + 1);
        uint dt = GetDriveTypeW(volRoot);
        if (dt == DRIVE_REMOTE) return "not_ssd:network drive";
        if (dt == DRIVE_REMOVABLE) return "not_ssd:removable drive";
        if (dt == DRIVE_CDROM) return "not_ssd:optical drive";
        if (dt == DRIVE_RAMDISK) return "not_ssd:ram disk";
        if (dt != DRIVE_FIXED) return "not_ssd:unknown drive type";

        string volDev = finalPath.Substring(0, fourthSlash);
        using (var vh = CreateFileW(volDev, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero)) {
            if (vh.IsInvalid) return "not_ssd:unknown volume";
            // VOLUME_DISK_EXTENTS: 4-byte NumberOfDiskExtents + 4-byte padding + N * 24-byte DISK_EXTENT (DiskNumber at offset 8).
            int extSize = 8 + 16 * 24;
            IntPtr extPtr = Marshal.AllocHGlobal(extSize);
            uint diskNum;
            try {
                uint ret;
                bool ok = DeviceIoControl(vh, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, IntPtr.Zero, 0, extPtr, (uint)extSize, out ret, IntPtr.Zero);
                if (!ok) {
                    int err = Marshal.GetLastWin32Error();
                    if (err == (int)ERROR_MORE_DATA) return "not_ssd:spanned volume";
                    return "not_ssd:unknown disk extents";
                }
                uint count = (uint)Marshal.ReadInt32(extPtr, 0);
                if (count == 0) return "not_ssd:no physical disk extents";
                // One that turns among them makes the whole volume turn (Windows does not say it of the volume itself).
                if (count > 1) {
                    for (int i = 0; i < count && i < 16; i++) {
                        using (var one = CreateFileW(@"\\.\PhysicalDrive" + (uint)Marshal.ReadInt32(extPtr, 8 + i * 24), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero)) {
                            if (!one.IsInvalid && QuerySeekPenalty(one) == true) return "not_ssd:hard disk (seek penalty)";
                        }
                    }
                    return "not_ssd:spanned volume";
                }
                diskNum = (uint)Marshal.ReadInt32(extPtr, 8);
            } finally {
                Marshal.FreeHGlobal(extPtr);
            }

            using (var ph = CreateFileW(@"\\.\PhysicalDrive" + diskNum, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero)) {
                SafeFileHandle qh = ph.IsInvalid ? vh : ph;
                bool? seekPenalty = QuerySeekPenalty(qh);
                if (!seekPenalty.HasValue && !ph.IsInvalid) seekPenalty = QuerySeekPenalty(vh);
                bool isUsb;
                bool? rem;
                QueryDeviceProps(qh, out isUsb, out rem);
                // (Before the question for USB: an outside hard disk is a hard disk first.)
                if (seekPenalty == true) return "not_ssd:hard disk (seek penalty)";
                if (isUsb) return "not_ssd:USB drive";
                if (rem == true) return "not_ssd:removable media";
                if (!seekPenalty.HasValue) return "not_ssd:unknown seek penalty";
                return "ssd:SSD";
            }
        }
    }
}
'@ -ErrorAction Stop
        }
        $raw = [XiaohuDriveProbe]::Probe($Path)
        if ($raw -like 'ssd:*') {
            return @{ IsSsd = $true; Reason = $raw.Substring(4) }
        }
        $why = if ($raw -like 'not_ssd:*') { $raw.Substring(8) } else { 'unknown drive' }
        return @{ IsSsd = $false; Reason = $why }
    } catch {
        return @{ IsSsd = $false; Reason = 'unknown drive' }
    }
}

# Pure eligibility decision for the launcher's "Use less RAM for shaders (beta)" checkbox.
# Enabled only on NVIDIA GPUs AND when the pipeline cache folder is on a confirmed SSD.
function Get-PipelineLruCapEligibility([string]$GpuName = '', $CacheSsd = $null) {
    $nvRegex = 'NVIDIA|GeForce|Quadro|RTX|GTX|TITAN'
    $isNvidia = [bool]($GpuName -and ($GpuName -match $nvRegex))
    $isSsd = [bool]($CacheSsd -and $CacheSsd.IsSsd)
    $ssdWhy = if ($CacheSsd -and $CacheSsd.Reason) { [string]$CacheSsd.Reason } else { 'unknown drive' }
    $reasons = New-Object System.Collections.Generic.List[string]
    if (-not $isNvidia) {
        if ($GpuName) {
            $reasons.Add('NVIDIA card required (AMD/Intel unmeasured)')
        } else {
            $reasons.Add('graphics card not detected as NVIDIA (AMD/Intel unmeasured)')
        }
    }
    if (-not $isSsd) {
        $reasons.Add("shader cache folder is not on an SSD ($ssdWhy)")
    }
    return @{
        Eligible = ($isNvidia -and $isSsd)
        IsNvidia = $isNvidia
        IsSsd    = $isSsd
        Reason   = ($reasons -join '; ')
    }
}

# ---- Single launcher window per folder --------------------------------------------------------------------------

# Fingerprint of inherited switch overrides (e.g. PLAY-FASTER.cmd setting XIAOHU_* in the process environment).
# Empty when none are set, so ordinary Xiaohu-Launcher.cmd starts share one slot per folder while PLAY-FASTER.cmd
# (or any custom-env start) keeps its own switches and is never swallowed by an already-open normal window.
function Get-LauncherSessionFingerprint([hashtable]$EnvOverride = $null) {
    $pairs = New-Object System.Collections.Generic.List[string]
    if ($null -ne $EnvOverride) {
        foreach ($k in $EnvOverride.Keys) {
            $name = "$k".Trim()
            if ($name -match '^(XIAOHU|VICTORY|GTA6)_' -and $name -ine 'XIAOHU_LAUNCHED_BY') {
                $val = "$($EnvOverride[$k])"
                if ($val -ne '') { $pairs.Add(("{0}={1}" -f $name.ToUpperInvariant(), $val)) }
            }
        }
    } else {
        $vars = [Environment]::GetEnvironmentVariables()
        foreach ($k in $vars.Keys) {
            $name = "$k".Trim()
            if ($name -match '^(XIAOHU|VICTORY|GTA6)_' -and $name -ine 'XIAOHU_LAUNCHED_BY') {
                $val = "$($vars[$k])"
                if ($val -ne '') { $pairs.Add(("{0}={1}" -f $name.ToUpperInvariant(), $val)) }
            }
        }
    }
    if ($pairs.Count -eq 0) { return '' }
    $sorted = @($pairs | Sort-Object) -join "`n"
    return (Get-TextSha256 $sorted).Substring(0, 8)
}

# Canonical per-folder (and per temporary-env session) mutex and marker names.
function Get-LauncherInstanceKey([string]$Repo, [hashtable]$EnvOverride = $null) {
    $canon = ''
    try {
        if ($Repo -and (Test-Path -LiteralPath $Repo)) {
            $canon = (Resolve-Path -LiteralPath $Repo -ErrorAction Stop).ProviderPath
        } else {
            $canon = [IO.Path]::GetFullPath($Repo)
        }
    } catch {
        $canon = "$Repo"
    }
    $norm = $canon.TrimEnd('\', '/').ToLowerInvariant()
    $folderHash = (Get-TextSha256 $norm).Substring(0, 16)
    $envFp = Get-LauncherSessionFingerprint $EnvOverride
    $key = if ($envFp) { "$folderHash-$envFp" } else { $folderHash }
    return @{
        Key        = $key
        FolderHash = $folderHash
        EnvHash    = $envFp
        MutexName  = "Local\XiaohuLauncher-$key"
        MarkerName = "launcher-hwnd-$key.txt"
    }
}

function Get-LauncherInstanceStateDir([string]$Override = '') {
    if ($Override) { return $Override }
    if ($env:LOCALAPPDATA) { return (Join-Path $env:LOCALAPPDATA 'victory') }
    return ([IO.Path]::GetTempPath())
}

function Read-LauncherWindowMarker([string]$Path) {
    try {
        if (-not $Path -or -not [IO.File]::Exists($Path)) { return $null }
        $raw = [IO.File]::ReadAllText($Path, [Text.Encoding]::ASCII).Trim()
        if ($raw -match '^(\d+)\s+(-?\d+)$') {
            return @{ Pid = [int]$Matches[1]; Hwnd = [int64]$Matches[2] }
        }
    } catch { }
    return $null
}

function Write-LauncherWindowMarker([string]$Path, [int]$OwnerPid, [int64]$Hwnd) {
    if (-not $Path) { return }
    try {
        $dir = [IO.Path]::GetDirectoryName($Path)
        if ($dir -and -not [IO.Directory]::Exists($dir)) {
            [void][IO.Directory]::CreateDirectory($dir)
        }
        $tmp = "$Path.$OwnerPid.$([Guid]::NewGuid().ToString('N').Substring(0, 8)).tmp"
        [IO.File]::WriteAllText($tmp, "$OwnerPid $Hwnd", [Text.Encoding]::ASCII)
        try {
            if ([IO.File]::Exists($Path)) {
                [IO.File]::Replace($tmp, $Path, [NullString]::Value)
            } else {
                [IO.File]::Move($tmp, $Path)
            }
        } finally {
            if ([IO.File]::Exists($tmp)) {
                try { [IO.File]::Delete($tmp) } catch { }
            }
        }
    } catch { }
}

function Remove-LauncherWindowMarker([string]$Path, [int]$OwnerPid) {
    try {
        if (-not $Path -or -not [IO.File]::Exists($Path)) { return }
        $cur = Read-LauncherWindowMarker $Path
        if ($null -eq $cur -or $cur.Pid -eq $OwnerPid) {
            [IO.File]::Delete($Path)
        }
    } catch { }
}

# Classic C# 5 P/Invoke helper (compatible with both Windows PowerShell 5.1 and PowerShell 7).
function Initialize-LauncherWindowApi {
    if ('XiaohuLauncherWin32' -as [type]) { return $true }
    try {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

public static class XiaohuLauncherWin32 {
    private const uint WM_NULL = 0x0000;
    private const uint SMTO_ABORTIFHUNG = 0x0002;
    private const int SW_SHOW = 5;
    private const int SW_RESTORE = 9;

    [DllImport("user32.dll")]
    private static extern bool IsWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool IsIconic(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool IsHungAppWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint processId);

    [DllImport("user32.dll")]
    private static extern bool ShowWindowAsync(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll")]
    private static extern bool AllowSetForegroundWindow(uint dwProcessId);

    [DllImport("user32.dll")]
    private static extern bool BringWindowToTop(IntPtr hWnd);

    [DllImport("user32.dll")]
    private static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr SendMessageTimeoutW(
        IntPtr hWnd, uint msg, UIntPtr wParam, IntPtr lParam,
        uint flags, uint timeoutMs, out UIntPtr result);

    public static string TestWindowState(IntPtr hWnd, uint expectedPid, uint timeoutMs) {
        if (hWnd == IntPtr.Zero || !IsWindow(hWnd)) return "missing";
        uint pid = 0;
        GetWindowThreadProcessId(hWnd, out pid);
        if (pid == 0 || pid != expectedPid) return "missing";
        if (IsHungAppWindow(hWnd)) return "hung";
        UIntPtr res = UIntPtr.Zero;
        IntPtr ok = SendMessageTimeoutW(hWnd, WM_NULL, UIntPtr.Zero, IntPtr.Zero, SMTO_ABORTIFHUNG, timeoutMs, out res);
        if (ok == IntPtr.Zero) return "hung";
        return "alive";
    }

    public static bool BringForward(IntPtr hWnd, uint expectedPid) {
        if (hWnd == IntPtr.Zero || !IsWindow(hWnd)) return false;
        uint pid = 0;
        GetWindowThreadProcessId(hWnd, out pid);
        if (pid == 0 || pid != expectedPid) return false;
        if (IsIconic(hWnd)) {
            ShowWindowAsync(hWnd, SW_RESTORE);
        } else if (!IsWindowVisible(hWnd)) {
            ShowWindowAsync(hWnd, SW_SHOW);
        }
        AllowSetForegroundWindow(expectedPid);
        BringWindowToTop(hWnd);
        SetForegroundWindow(hWnd);
        return true;
    }
}
'@ -ErrorAction Stop
        return $true
    } catch {
        return $false
    }
}

# Acquires the per-folder launcher mutex, or activates the responsive open window and returns Action='Activated'.
# Waits up to $WaitMs for an updater restart or slow first-start window creation. If the existing window does not
# respond (hung UI thread or stuck before showing its window), returns Action='OpenAfterHang' so the second start
# still opens with a clear notice.
function Enter-LauncherSingleInstance {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [string]$StateDir = '',
        [hashtable]$EnvOverride = $null,
        [int]$WaitMs = 4000,
        # So long for one that runs and has no window yet: a slow PC takes its time for the first.
        [int]$StartMs = 12000,
        [int]$PollMs = 100,
        [int]$ProbeTimeoutMs = 1500,
        [scriptblock]$ProbeWindow = $null,
        [scriptblock]$FocusWindow = $null,
        [scriptblock]$IsPidAlive = $null
    )
    $info = Get-LauncherInstanceKey $Repo $EnvOverride
    $dir = Get-LauncherInstanceStateDir $StateDir
    $marker = Join-Path $dir $info.MarkerName
    $mutex = $null
    try {
        $mutex = New-Object Threading.Mutex($false, $info.MutexName)
    } catch {
        return @{ Action = 'Open'; Owned = $false; Hung = $false; Mutex = $null; MarkerPath = $marker; Key = $info.Key; OwnerPid = $PID; Hwnd = [int64]0 }
    }

    $tryWait = {
        param([int]$Ms)
        try { return $mutex.WaitOne($Ms) }
        catch [Threading.AbandonedMutexException] { return $true }
    }

    if (& $tryWait 0) {
        Write-LauncherWindowMarker $marker $PID 0
        return @{ Action = 'Open'; Owned = $true; Hung = $false; Mutex = $mutex; MarkerPath = $marker; Key = $info.Key; OwnerPid = $PID; Hwnd = [int64]0 }
    }

    $hasApi = ($null -ne $ProbeWindow -and $null -ne $FocusWindow) -or (Initialize-LauncherWindowApi)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $lastOwnerPid = 0
    $lastHwnd = [int64]0

    while ($true) {
        $starting = $false
        $m = Read-LauncherWindowMarker $marker
        if ($null -ne $m -and $m.Pid -gt 0 -and $m.Pid -ne $PID) {
            $lastOwnerPid = $m.Pid
            $lastHwnd = $m.Hwnd
            $alive = if ($null -ne $IsPidAlive) {
                [bool](& $IsPidAlive $m.Pid)
            } else {
                [bool](Get-Process -Id $m.Pid -ErrorAction SilentlyContinue)
            }
            $starting = $alive -and $m.Hwnd -eq 0
            if ($alive -and $m.Hwnd -ne 0 -and $hasApi) {
                $state = if ($null -ne $ProbeWindow) {
                    [string](& $ProbeWindow $m.Hwnd $m.Pid $ProbeTimeoutMs)
                } else {
                    [XiaohuLauncherWin32]::TestWindowState([IntPtr]$m.Hwnd, [uint32]$m.Pid, [uint32]$ProbeTimeoutMs)
                }
                if ($state -eq 'alive') {
                    $focused = if ($null -ne $FocusWindow) {
                        [bool](& $FocusWindow $m.Hwnd $m.Pid)
                    } else {
                        [XiaohuLauncherWin32]::BringForward([IntPtr]$m.Hwnd, [uint32]$m.Pid)
                    }
                    if ($focused) {
                        try { $mutex.Dispose() } catch { }
                        return @{ Action = 'Activated'; Owned = $false; Hung = $false; Mutex = $null; MarkerPath = $marker; Key = $info.Key; OwnerPid = $m.Pid; Hwnd = $m.Hwnd }
                    }
                } elseif ($state -eq 'hung') {
                    try { $mutex.Dispose() } catch { }
                    return @{ Action = 'OpenAfterHang'; Owned = $false; Hung = $true; Mutex = $null; MarkerPath = $marker; Key = $info.Key; OwnerPid = $m.Pid; Hwnd = $m.Hwnd }
                }
            }
        }
        $remaining = $(if ($starting) { [Math]::Max($WaitMs, $StartMs) } else { $WaitMs }) - [int]$sw.ElapsedMilliseconds
        if ($remaining -le 0) { break }
        $step = [Math]::Min($PollMs, $remaining)
        if (& $tryWait $step) {
            Write-LauncherWindowMarker $marker $PID 0
            return @{ Action = 'Open'; Owned = $true; Hung = $false; Mutex = $mutex; MarkerPath = $marker; Key = $info.Key; OwnerPid = $PID; Hwnd = [int64]0 }
        }
    }

    try { $mutex.Dispose() } catch { }
    return @{ Action = 'OpenAfterHang'; Owned = $false; Hung = $true; Mutex = $null; MarkerPath = $marker; Key = $info.Key; OwnerPid = $lastOwnerPid; Hwnd = $lastHwnd }
}

function Exit-LauncherSingleInstance($Lease) {
    if ($null -eq $Lease) { return }
    if ($Lease.Owned) {
        $Lease.Owned = $false
        Remove-LauncherWindowMarker $Lease.MarkerPath $PID
        if ($null -ne $Lease.Mutex) {
            try { $Lease.Mutex.ReleaseMutex() } catch { }
        }
    }
    if ($null -ne $Lease.Mutex) {
        try { $Lease.Mutex.Dispose() } catch { }
        $Lease.Mutex = $null
    }
}
