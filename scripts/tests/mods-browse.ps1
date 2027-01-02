# Tests for Browse mods, catalogue validation/refresh, verified GitHub and forge (Forgejo/Gitea) downloads via local HTTP server,
# safe zip extraction, VISE bundle & switch offers, INI edits with backup, save backup before first install,
# update/remove/"changed by you", wrong-place mods migration, built-in replay-editor, 500-entry UI speed,
# and all 11 locales.
#   pwsh -NoProfile -File scripts\tests\mods-browse.ps1 [-Work <folder>] [-All]   (powershell 5.1 too)
# Never starts the game and never touches real user folders (uses fake LOCALAPPDATA and temp folders).
param([string]$Work = '', [switch]$All)
$ErrorActionPreference = 'Stop'

# Guard: no external program or browser may ever be started by tests.
$script:started = @()
function Start-Process { param([string]$FilePath, $ArgumentList) $script:started += $FilePath }
if ((Get-Command Start-Process).CommandType -ne 'Function') { Write-Host 'FAIL Start-Process guard missing'; exit 1 }

$scripts = Split-Path $PSScriptRoot -Parent
$tree = Split-Path $scripts -Parent
if (-not $Work) { $Work = [IO.Path]::GetTempPath() }
$root = Join-Path $Work ("mods-browse-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 6)))
$script:fails = 0; $script:count = 0
function Test-That($Ok, [string]$What) {
    $script:count++
    if (-not $Ok) { $script:fails++ }
    if ($All -or -not $Ok) { Write-Host "$(if ($Ok) { 'ok  ' } else { 'FAIL' }) $What" }
}
$utf8 = New-Object Text.UTF8Encoding($false)
function Put([string]$Path, $What = 'x') {
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path))
    if ($What -is [byte[]]) { [IO.File]::WriteAllBytes($Path, $What) } else { [IO.File]::WriteAllText($Path, [string]$What, $utf8) }
}
function New-TestLibrary([string[]]$Names = @(), [string]$Words = '') {
    $b = New-Object byte[] 4096
    $put = { param([int]$At, [byte[]]$What) [Array]::Copy($What, 0, $b, $At, $What.Length) }
    $w16 = { param([int]$At, [int]$V) & $put $At ([BitConverter]::GetBytes([uint16]$V)) }
    $w32 = { param([int]$At, [int]$V) & $put $At ([BitConverter]::GetBytes([uint32]$V)) }
    & $w16 0 0x5A4D; & $w32 0x3C 0x40; & $w32 0x40 0x4550; & $w16 0x44 0x8664; & $w16 0x46 1; & $w16 0x54 240; & $w16 0x56 0x2022; & $w16 0x58 0x20B
    $s = 0x58 + 240; & $w32 ($s + 8) 0xE00; & $w32 ($s + 12) 0x1000; & $w32 ($s + 16) 0xE00; & $w32 ($s + 20) 0x200
    if ($Names.Count) {
        & $w32 (0x58 + 112) 0x1000; & $w32 (0x200 + 24) $Names.Count; & $w32 (0x200 + 32) 0x1040
        $at = 0x300
        for ($i = 0; $i -lt $Names.Count; $i++) { & $w32 (0x240 + 4 * $i) (0x1000 + $at - 0x200); $n = [Text.Encoding]::ASCII.GetBytes($Names[$i]); & $put $at $n; $at += $n.Length + 1 }
    }
    if ($Words) { & $put 0x800 ([Text.Encoding]::ASCII.GetBytes($Words)) }
    return , $b
}
function New-TestZip([string]$ZipPath, [hashtable]$Entries, [switch]$Symlink) {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($ZipPath))
    if ([IO.File]::Exists($ZipPath)) { [IO.File]::Delete($ZipPath) }
    $fs = [IO.File]::Create($ZipPath)
    try {
        $za = New-Object IO.Compression.ZipArchive($fs, [IO.Compression.ZipArchiveMode]::Create, $false)
        try {
            foreach ($k in $Entries.Keys) {
                $e = $za.CreateEntry($k)
                if ($Symlink) { $e.ExternalAttributes = -1577123840 }
                $es = $e.Open()
                try {
                    $v = $Entries[$k]
                    $bytes = if ($v -is [byte[]]) { $v } else { $utf8.GetBytes([string]$v) }
                    $es.Write($bytes, 0, $bytes.Length)
                } finally { $es.Dispose() }
            }
        } finally { $za.Dispose() }
    } finally { $fs.Dispose() }
}
function Click($Button, $Checked = $null) {
    if ($null -ne $Checked) { $Button.IsChecked = [bool]$Checked }
    $Button.RaiseEvent((New-Object Windows.RoutedEventArgs ([Windows.Controls.Primitives.ButtonBase]::ClickEvent)))
}

$keptEnv = @{}
Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { $keptEnv[$_.Name] = $_.Value; Remove-Item "Env:$($_.Name)" }
$keptLocal = $env:LOCALAPPDATA
$listener = $null
$srvPs = $null
$srvRs = $null
$heldLock = $null

try {
    Add-Type -AssemblyName PresentationFramework, WindowsBase, PresentationCore
    $env:LOCALAPPDATA = Join-Path $root 'local'
    $app = Join-Path $root 'app'
    [void][IO.Directory]::CreateDirectory((Join-Path $env:LOCALAPPDATA 'victory'))
    [void][IO.Directory]::CreateDirectory($app)

    # ---- 1. Parse and ASCII checks ----
    $trees = [ordered]@{}
    foreach ($f in 'launch-checks.ps1', 'camera-suite.ps1', 'launcher-wish.ps1', 'graphics-memory.ps1', 'launcher-trophies.ps1', 'launcher-language.ps1', 'launcher-native.ps1', 'launcher-mods.ps1', 'textures-ahead.ps1', 'launcher-gui.ps1') {
        $errors = $null
        $trees[$f] = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts $f), [ref]$null, [ref]$errors)
        Test-That (-not $errors.Count) "$f parses cleanly"
    }
    foreach ($f in 'launcher-mods.ps1', 'launcher-native.ps1', 'launcher-gui.ps1', 'tests\mods-browse.ps1') {
        Test-That ([IO.File]::ReadAllText((Join-Path $scripts $f)) -notmatch '[^\x00-\x7F]') "$f is ASCII only"
    }

    foreach ($f in @($trees.Keys | Where-Object { $_ -ne 'launcher-gui.ps1' })) { . (Join-Path $scripts $f) }
    $gui = $trees['launcher-gui.ps1'].EndBlock.Statements
    foreach ($s in $gui) { if ($s -is [Management.Automation.Language.FunctionDefinitionAst]) { . ([scriptblock]::Create($s.Extent.Text)) } }

    $Snapshot = ''; $SnapshotModsRoot = ''; $SnapshotLog = ''; $SnapshotLang = ''; $SnapshotCatalog = ''; $SnapshotNative = $false
    $SelfTest = $true; $window = $null
    $script:ReadOnlyMode = $false; $script:SettingsFileOverride = ''; $script:NativeScriptReady = $true; $script:EngineBusy = $false
    $script:XiaohuVersion = '9.8.7'; $script:XiaohuBrand = 'Xiaohu v9.8.7'; $script:LauncherTitle = 'Xiaohu v9.8.7 Launcher'
    $values = '$SettingsName', '$ModeIds', '$IniName', '$BrushConv', '$Brush', '$script:ModsSyncing', '$script:SuiteNews', '$script:SuiteAsked', '$script:SuiteCheckBusy', '$script:ModsPageOfNative', '$script:ModsLook', '$script:NativeModsSeen', '$script:NativeModsOffer', '$script:NativeModsAnswered', '$script:NativeModsAsked', '$NativeModsOfferKey', '$script:WebAddressesNoted', '$ChoiceRows', '$script:ModsNatSubTab', '$script:BrowseCatalog', '$script:BrowseCatalogSource', '$script:BrowseCatalogLoaded', '$script:BrowseCatalogRefreshing', '$script:BrowseCatalogRefreshedOnce', '$script:BrowseCategory', '$script:BrowseSortMode', '$script:BrowseFiltered', '$script:BrowseShownCount', '$script:BrowseDetailMod', '$script:BrowseBusy', '$script:BrowseAccepted', '$script:BrowseSyncing', '$script:BrowseWrongDismissed', '$script:BrowseWrongFound', '$script:BrowseImageQueue', '$script:BrowseImageActive', '$script:BrowseImagePending', '$script:BrowseOpenAt', '$script:BrowseSyncProgress', '$script:BrowseProgressTimer', '$script:BrowseSearchTimer', '$script:BrowseTestOverrides', '$script:BrowseReplayFfmpegTried'
    $parts = '$Modes', '$SysRows', '$Presets', '$presetXaml', '$ResetEnglish', '$Xaml'
    foreach ($s in $gui) { if ($s -is [Management.Automation.Language.AssignmentStatementAst] -and $s.Left.Extent.Text -in ($values + $parts)) { . ([scriptblock]::Create($s.Extent.Text)) } }
    $repo = $app; $script:repo = $app; $script:SettingsDir = $app
    $script:EngineAsked = ''; $script:EngineAnswer = $true; $script:ShowClassic = $false

    $styles = [regex]::Match($Xaml, '(?s)<Border\.Resources>(.*?)</Border\.Resources>').Groups[1].Value
    $page = [regex]::Match($Xaml, '(?s)<ScrollViewer x:Name="PageMods".*?</ScrollViewer>').Value
    $piece = [Windows.Markup.XamlReader]::Parse("<Border xmlns='http://schemas.microsoft.com/winfx/2006/xaml/presentation' xmlns:x='http://schemas.microsoft.com/winfx/2006/xaml' x:Name='RootBorder'><Border.Resources>$styles</Border.Resources>$page</Border>")
    $ui = @{ RootBorder = $piece; StatusText = (New-Object Windows.Controls.TextBlock); AmdnrModsOn = (New-Object Windows.Controls.Button) }
    foreach ($m in [regex]::Matches($page, 'x:Name="([A-Za-z0-9_]+)"')) { $ui[$m.Groups[1].Value] = $piece.FindName($m.Groups[1].Value) }
    $wired = @($gui | Where-Object { $_.Extent.Text -match '^(?:\$ui\.(?:Mods\w+|PageMods|CameraSuiteToggle|AmdnrModsOn)\.Add_|foreach \(\$b in ''ModsShowNative'')' })
    foreach ($s in $wired) { . ([scriptblock]::Create($s.Extent.Text)) }

    # Process mocks (no real game ever started)
    $script:runs = @()
    function Get-Process { param([string[]]$Name, [int]$Id, $ErrorAction) return @($script:runs | Where-Object { $p = $_; @($Name | Where-Object { $p.Name -like $_ }).Count }) }
    function Get-CimInstance { param($ClassName, $Filter, $OperationTimeoutSec, $ErrorAction) return @($script:runs | Where-Object { $_.Name -in 'victory', 'xiaohu' }) }
    function New-Running([string]$Name, [string]$Path, [string]$Line) { return [pscustomobject]@{ Name = $Name; Id = 4242; ProcessId = 4242; Path = $Path; ExecutablePath = $Path; CommandLine = $Line; MainWindowHandle = [IntPtr]77; TotalProcessorTime = [timespan]::FromSeconds(9); StartTime = (Get-Date).AddMinutes(-5) } }

    $set = Join-Path $app 'victory-settings.txt'
    $native = Join-Path $app 'target\native\native'
    $nMods = "$native\mods"; $nVise = "$native\VISE"
    Put "$app\target\native\xiaohu-native.exe"; Put "$native\nxiaohu.exe"; Put "$app\target\release\victory.exe"
    Put $set "XIAOHU_ENGINE=native`r`nXIAOHU_LANGUAGE=en`r`n"
    $script:Engine = 'native'; $script:ModsLook = 'native'
    $place = Get-NativePlace @{} $app
    Test-That (-not $place.Trouble -and $place.Title.StartsWith($root, [StringComparison]::OrdinalIgnoreCase)) "all folders stay inside temp root ($($place.Title))"

    # ---- 2. Schema validation & description/summary rules ----
    $goodJson = @{
        version = 1; updated = '2026-12-31'
        mods = @(
            @{ id = 'custom-radio'; name = 'Custom Radio'; author = 'kunaiss'; summary = 'Adds your own radio station.'; description = 'Play custom music files in vehicles. Supports folders and playlists.'; category = 'audio'; homepage = 'https://github.com/kunaiss/radio'; licence = 'GPL-3.0'; source = @{ type = 'github'; repo = 'kunaiss/radio'; asset = 'radio.*\.zip'; tag = 'v2.1.0'; sha256 = ('a' * 64); size = 1024 }; needs = @('vise'); install = @(@{ from = 'scripts/*.luau'; to = 'vise/scripts' }); ini = @(@{ file = 'VISE/vise.ini'; section = 'vise'; key = 'max_source_bytes'; value = '1048576'; atLeast = $true }); works = 'tested'; why = 'Verified in story mode'; popularity = 900; pinned = $true; notes = 'Put mp3 files in radio folder.'; date = '2026-12-20' },
            @{ id = 'summary-only'; name = 'Summary Only Mod'; author = 'alex'; summary = 'Only a short summary here.'; category = 'gameplay'; source = @{ type = 'link'; url = 'https://github.com/alex/mod' }; native = 'reported'; popularity = 100 },
            @{ id = 'no-text-mod'; name = 'No Text Mod'; author = 'ghost'; category = 'fixes'; source = @{ type = 'link'; url = 'https://github.com/ghost/mod' }; works = 'unsure' },
            @{ id = 'replay-editor'; name = 'Replay Editor'; author = 'Xiaohu'; summary = 'Record and direct scenes.'; category = 'tools'; source = @{ type = 'builtin'; key = 'replay-editor' }; works = 'tested'; popularity = 500 }
        )
    } | ConvertTo-Json -Depth 8
    $parsed = ConvertFrom-ModsCatalog $goodJson
    Test-That ($parsed.Ok -and $parsed.Catalog.Mods.Count -eq 3 -and $parsed.SkippedNoText -eq 1) "valid catalogue parses; entry without summary or description is skipped ($($parsed.Catalog.Mods.Count) shown, $($parsed.SkippedNoText) skipped)"
    $sumOnly = @($parsed.Catalog.Mods | Where-Object { $_.Id -eq 'summary-only' })[0]
    Test-That ($sumOnly.Description -ceq 'Only a short summary here.' -and $sumOnly.Works -ceq 'should work') "entry without description falls back to summary, and native=reported maps to 'should work'"

    $badCases = [ordered]@{
        'wrong version'   = '{"version":2,"updated":"2026-12-31","mods":[]}'
        'bad category'    = '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"cheats","source":{"type":"link","url":"https://github.com/a/b"}}]}'
        'http link'       = '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"tools","source":{"type":"link","url":"http://github.com/a/b"}}]}'
        'bad install.to'  = '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"tools","source":{"type":"github","repo":"a/b","asset":"a.zip","tag":"v1","sha256":"' + ('a' * 64) + '","size":10},"install":[{"from":"a.dll","to":"../windows"}]}]}'
        'bad install.from'= '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"tools","source":{"type":"github","repo":"a/b","asset":"a.zip","tag":"v1","sha256":"' + ('a' * 64) + '","size":10},"install":[{"from":"../a.dll","to":"mods"}]}]}'
        'bad sha256'      = '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"tools","source":{"type":"github","repo":"a/b","asset":"a.zip","tag":"v1","sha256":"nothex","size":10},"install":[{"from":"a.dll","to":"mods"}]}]}'
        'bad ini escape'  = '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"tools","source":{"type":"link","url":"https://github.com/a/b"},"ini":[{"file":"../victory-settings.txt","section":"x","key":"k","value":"1"}]}]}'
        'duplicate id'    = '{"version":1,"updated":"2026-12-31","mods":[{"id":"a","name":"A","author":"B","summary":"S","category":"tools","source":{"type":"link","url":"https://github.com/a/b"}},{"id":"a","name":"A2","author":"B","summary":"S2","category":"tools","source":{"type":"link","url":"https://github.com/a/b"}}]}'
    }
    foreach ($bk in $badCases.Keys) {
        $br = ConvertFrom-ModsCatalog $badCases[$bk]
        Test-That (-not $br.Ok) "schema rejects $bk ($($br.Error))"
    }
    Test-That (-not (Test-SafeHttpsUrl 'https://evil.example.org/mod.zip' $BrowseModsGithubHosts) -and -not (Test-SafeHttpsUrl 'http://github.com/a/b' $BrowseModsGithubHosts) -and -not (Test-SafeHttpsUrl 'https://github.com:8443/a/b' $BrowseModsGithubHosts) -and (Test-SafeHttpsUrl 'https://objects.githubusercontent.com/file.zip' $BrowseModsGithubHosts)) 'strict GitHub host & HTTPS enforcement'

    # ---- 2b. Source "forge" (Forgejo/Gitea), and the link that carries a one-click release for newer launchers ----
    $fgRel = { param([string]$Type, [string]$Site, [hashtable]$More = @{}) $h = @{ type = $Type; repo = 'WorldSmith/WorldSmithTrainerVI'; tag = 'v2026.12.30'; asset = '^worldsmith\.dll$'; sha256 = ('7f' * 32); size = 13093376 }; if ($Site) { $h.host = $Site }; foreach ($k in $More.Keys) { $h[$k] = $More[$k] }; $h }
    $fgEntry = { param([string]$Id, $Source, [bool]$Rules = $true) $e = @{ id = $Id; name = "Mod $Id"; author = 'tester'; summary = "$Id does it."; category = 'tools'; source = $Source; works = 'unsure' }; if ($Rules) { $e.install = @(@{ from = 'worldsmith.dll'; to = 'mods' }) }; $e }
    $fgPage = 'https://git.gtahub.st/WorldSmith/WorldSmithTrainerVI/releases/tag/v2026.12.30'
    $fgLink = { param($One) @{ type = 'link'; url = $fgPage; oneclick = $One } }
    $fgList = { param([object[]]$Entries) @{ version = 1; updated = '2026-12-31'; mods = @($Entries) } | ConvertTo-Json -Depth 8 }
    $fgOld = { param([string]$Json) . (Join-Path $scripts 'tests\mods-catalog-reader-424.ps1'); ConvertFrom-ModsCatalog $Json }
    $fgCompat = @(
        (& $fgEntry 'fg-link' (& $fgLink (& $fgRel 'forge' 'GIT.GTAHUB.ST'))),
        (& $fgEntry 'fg-link-elsewhere' (& $fgLink (& $fgRel 'forge' 'codeberg.org'))),
        (& $fgEntry 'fg-link-later-kind' (& $fgLink @{ type = 'torrent'; magnet = 'x' })),
        (& $fgEntry 'fg-link-github' (& $fgLink (& $fgRel 'github' ''))),
        (& $fgEntry 'fg-link-large' (& $fgLink (& $fgRel 'github' '' @{ size = 600MB }))),
        (& $fgEntry 'fg-plain-link' @{ type = 'link'; url = 'https://example.org/page' } $false)
    )
    $fgBare = @(
        (& $fgEntry 'fg-bare' (& $fgRel 'forge' 'git.gtahub.st')),
        (& $fgEntry 'fg-bare-elsewhere' (& $fgRel 'forge' 'codeberg.org')),
        (& $fgEntry 'fg-later-kind' @{ type = 'torrent'; magnet = 'x' })
    )
    $fg = ConvertFrom-ModsCatalog (& $fgList ($fgBare + $fgCompat))
    $fgBy = @{}; foreach ($m in @($fg.Catalog.Mods)) { $fgBy[$m.Id] = $m }
    Test-That ($fg.Ok -and $fg.SkippedUnknown -eq 2 -and $fg.Catalog.Mods.Count -eq 7 -and -not $fgBy['fg-bare-elsewhere'] -and -not $fgBy['fg-later-kind']) "a list with a forge site or a kind of source this launcher does not know is kept, and those entries are left out ($($fg.Error); $($fg.SkippedUnknown) left out)"
    Test-That ($fgBy['fg-bare'].OneClick -and $fgBy['fg-bare'].Source.Type -ceq 'forge' -and $fgBy['fg-bare'].Source.Host -ceq 'git.gtahub.st' -and $fgBy['fg-bare'].Tag -ceq 'v2026.12.30' -and $fgBy['fg-bare'].Size -eq 13093376) 'source "forge" with a host of our list is a one-click mod with tag and size'
    Test-That ($fgBy['fg-link'].OneClick -and $fgBy['fg-link'].Source.Type -ceq 'forge' -and $fgBy['fg-link'].Source.Host -ceq 'git.gtahub.st' -and $fgBy['fg-link'].Source.Url -ceq $fgPage -and $fgBy['fg-link-github'].OneClick -and $fgBy['fg-link-github'].Source.Type -ceq 'github') 'a link that carries a one-click release is fetched from there (forge and GitHub), and keeps its page'
    $fgStay = @('fg-link-elsewhere', 'fg-link-later-kind', 'fg-link-large', 'fg-plain-link' | Where-Object { $fgBy[$_].Source.Type -cne 'link' -or $fgBy[$_].OneClick -or -not $fgBy[$_].Source.Url })
    Test-That (-not $fgStay.Count) "a link whose release this launcher cannot fetch (another site, a later kind, above 512 MB) stays a link ($($fgStay -join ', '))"
    Test-That (($BrowseModsForgeHosts -join ',') -ceq 'git.gtahub.st' -and (@($BrowseModsForgeFileHosts.Keys) -join ',') -ceq 'git.gtahub.st' -and (@($BrowseModsForgeFileHosts['git.gtahub.st']) -join ',') -ceq 'lucia.st') "the forge sites are the launcher's own short list, and so is where one of them keeps its files ($($BrowseModsForgeHosts -join ','); $(@($BrowseModsForgeFileHosts.Values | ForEach-Object { $_ }) -join ','))"
    $fgFileHost = ConvertFrom-ModsCatalog (& $fgList @((& $fgEntry 'fg-file-host' (& $fgLink (& $fgRel 'forge' 'lucia.st')))))
    Test-That ($fgFileHost.Ok -and $fgFileHost.Catalog.Mods[0].Source.Type -ceq 'link' -and -not $fgFileHost.Catalog.Mods[0].OneClick) 'a host that only keeps files is no site a list can name'
    $fgWrong = [ordered]@{
        'a path in the host'       = (& $fgEntry 'x' (& $fgLink (& $fgRel 'forge' 'git.gtahub.st/evil')))
        'a sign-in in the host'    = (& $fgEntry 'x' (& $fgLink (& $fgRel 'forge' 'git.gtahub.st@evil.example.org')))
        'a port in the host'       = (& $fgEntry 'x' (& $fgRel 'forge' 'git.gtahub.st:8443'))
        'no host'                  = (& $fgEntry 'x' (& $fgRel 'forge' ''))
        'a wrong SHA-256'          = (& $fgEntry 'x' (& $fgLink (& $fgRel 'forge' 'git.gtahub.st' @{ sha256 = 'nothex' })))
        'a project with a path'    = (& $fgEntry 'x' (& $fgLink (& $fgRel 'forge' 'git.gtahub.st' @{ repo = 'a/b/c' })))
        'a tag that climbs'        = (& $fgEntry 'x' (& $fgRel 'forge' 'git.gtahub.st' @{ tag = '../v1' }))
        'no size'                  = (& $fgEntry 'x' (& $fgLink (& $fgRel 'forge' 'git.gtahub.st' @{ size = 0 })))
        'no install rules'         = (& $fgEntry 'x' (& $fgLink (& $fgRel 'forge' 'git.gtahub.st')) $false)
        'a source without a type'  = (& $fgEntry 'x' @{ url = 'https://example.org/page' } $false)
    }
    foreach ($fk in $fgWrong.Keys) {
        $fr = ConvertFrom-ModsCatalog (& $fgList @($fgWrong[$fk]))
        Test-That (-not $fr.Ok) "schema rejects a forge release with $fk ($($fr.Error))"
    }
    Test-That ((Test-SafeHttpsUrl 'https://git.gtahub.st/a/b' $BrowseModsForgeHosts) -and -not (Test-SafeHttpsUrl 'http://git.gtahub.st/a/b' $BrowseModsForgeHosts) -and -not (Test-SafeHttpsUrl 'https://git.gtahub.st:8443/a/b' $BrowseModsForgeHosts) -and -not (Test-SafeHttpsUrl 'https://git.gtahub.st.evil.example.org/a/b' $BrowseModsForgeHosts) -and -not (Test-SafeHttpsUrl 'https://user@git.gtahub.st/a/b' $BrowseModsForgeHosts) -and -not (Test-SafeHttpsUrl 'https://github.com/a/b' $BrowseModsForgeHosts)) 'a forge address is https, on the site itself, with no port and no sign-in'
    # Launcher 4.2.4, word for word: the links it reads as links, and why a bare "forge" may not stand in a list it still reads.
    $fgOldCompat = & $fgOld (& $fgList $fgCompat)
    $fgOldNot = @($fgOldCompat.Catalog.Mods | Where-Object { $_.Source.Type -cne 'link' -or $_.OneClick })
    Test-That ($fgOldCompat.Ok -and $fgOldCompat.Catalog.Mods.Count -eq 6 -and -not $fgOldNot.Count) "launcher 4.2.4 reads the same list whole, every such entry as a link ($($fgOldCompat.Error); $($fgOldCompat.Catalog.Mods.Count) of 6)"
    $fgOldBare = & $fgOld (& $fgList @($fgBare[0], $fgCompat[5]))
    Test-That (-not $fgOldBare.Ok -and $fgOldBare.Error -like '*Unsupported source type*') "launcher 4.2.4 gives up a whole list for a bare source forge, which is why the shipped list never says it that way ($($fgOldBare.Error))"

    # ---- 3. Local HTTP test server for downloads, redirects, refresh, wrong hash, images ----
    $srvDir = Join-Path $root 'server'
    [void][IO.Directory]::CreateDirectory($srvDir)
    $plainDll = New-TestLibrary @('Init')

    # Build real zip files for server:
    # (a) VISE official bundle (with xinput1_4.dll and vise-mnk.asi to test exclusions/disabling)
    $viseZip = Join-Path $srvDir 'VISE-Runner-Bundle-1.2.2-windows-x64.zip'
    New-TestZip $viseZip @{
        'VISE/vise_core.dll'        = $plainDll
        'VISE/vise.ini'             = "[vise]`r`nmax_source_bytes = 262144`r`n"
        'VISE/xinput1_4.dll'        = $plainDll
        'VISE/plugins/vise-luau.asi'= $plainDll
        'VISE/plugins/vise-mnk.asi' = $plainDll
    }
    $viseSha = Get-FileSha256Hex $viseZip; $viseSize = (New-Object IO.FileInfo($viseZip)).Length

    # (b) Mod v1 (with an extra .bat installer that MUST NOT be installed/run)
    $modV1Zip = Join-Path $srvDir 'custom-radio-v1.zip'
    New-TestZip $modV1Zip @{
        'scripts/CustomRadio.luau' = '-- radio v1'
        'scripts/helper.bat'       = '@echo should never copy'
        'README.txt'               = 'unlisted readme'
    }
    $modV1Sha = Get-FileSha256Hex $modV1Zip; $modV1Size = (New-Object IO.FileInfo($modV1Zip)).Length

    # (c) Mod v2 (for update test)
    $modV2Zip = Join-Path $srvDir 'custom-radio-v2.zip'
    New-TestZip $modV2Zip @{
        'scripts/CustomRadio.luau' = '-- radio v2 updated'
        'scripts/RadioExtra.luau'  = '-- extra v2'
    }
    $modV2Sha = Get-FileSha256Hex $modV2Zip; $modV2Size = (New-Object IO.FileInfo($modV2Zip)).Length

    # (d) Zip with path traversal ..\
    $evilZip = Join-Path $srvDir 'evil-traversal.zip'
    New-TestZip $evilZip @{ '..\escaped.dll' = $plainDll; 'scripts/ok.luau' = '-- ok' }
    $evilSha = Get-FileSha256Hex $evilZip; $evilSize = (New-Object IO.FileInfo($evilZip)).Length

    # (e) Zip with symlink entry
    $symZip = Join-Path $srvDir 'evil-symlink.zip'
    New-TestZip $symZip @{ 'scripts/link.luau' = '/etc/passwd' } -Symlink
    $symSha = Get-FileSha256Hex $symZip; $symSize = (New-Object IO.FileInfo($symZip)).Length

    # (f) Valid small PNG and invalid text disguised as image
    $pngBytes = [byte[]](0x89,0x50,0x4E,0x47,0x0D,0x0A,0x1A,0x0A,0x00,0x00,0x00,0x0D,0x49,0x48,0x44,0x52,0x00,0x00,0x00,0x01,0x00,0x00,0x00,0x01,0x08,0x02,0x00,0x00,0x00,0x90,0x77,0x53,0xDE,0x00,0x00,0x00,0x0C,0x49,0x44,0x41,0x54,0x08,0xD7,0x63,0xF8,0xCF,0xC0,0x00,0x00,0x03,0x01,0x01,0x00,0x18,0xDD,0x8D,0xB0,0x00,0x00,0x00,0x00,0x49,0x45,0x4E,0x44,0xAE,0x42,0x60,0x82)
    Put "$srvDir\thumb.png" $pngBytes
    Put "$srvDir\not-image.png" '<html>not a png</html>'
    Put "$srvDir\big-image.png" ($pngBytes + (New-Object byte[] (600KB)))

    # Pick a free TCP port on 127.0.0.1
    $tcp = New-Object Net.Sockets.TcpListener([Net.IPAddress]::Loopback, 0)
    $tcp.Start(); $port = $tcp.LocalEndpoint.Port; $tcp.Stop()
    $baseUrl = "http://127.0.0.1:$port"

    # Build server route map
    $routes = [hashtable]::Synchronized(@{})
    $routes['/repos/letilav0/VISE/releases/tags/v1.2.2'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'VISE-Runner-Bundle-1.2.2-windows-x64.zip'; browser_download_url = "$baseUrl/dl/vise.zip" }) } | ConvertTo-Json -Depth 4)) }
    $routes['/dl/vise.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($viseZip) }
    $routes['/repos/kunaiss/radio/releases/tags/v1.0.0'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'custom-radio-v1.zip'; browser_download_url = "$baseUrl/dl/radio-v1.zip" }) } | ConvertTo-Json -Depth 4)) }
    $routes['/dl/radio-v1.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($modV1Zip) }
    $routes['/repos/kunaiss/radio/releases/tags/v2.0.0'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'custom-radio-v2.zip'; browser_download_url = "$baseUrl/dl/radio-v2.zip" }) } | ConvertTo-Json -Depth 4)) }
    $routes['/dl/radio-v2.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($modV2Zip) }
    $routes['/repos/evil/trav/releases/tags/v1.0.0'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'evil-traversal.zip'; browser_download_url = "$baseUrl/dl/evil.zip" }) } | ConvertTo-Json -Depth 4)) }
    $routes['/dl/evil.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($evilZip) }
    $routes['/repos/evil/sym/releases/tags/v1.0.0'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'evil-symlink.zip'; browser_download_url = "$baseUrl/dl/sym.zip" }) } | ConvertTo-Json -Depth 4)) }
    $routes['/dl/sym.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($symZip) }
    $routes['/thumb.png'] = @{ Type = 'image/png'; Bytes = $pngBytes }
    $routes['/not-image.png'] = @{ Type = 'text/html'; Bytes = [IO.File]::ReadAllBytes("$srvDir\not-image.png") }
    $routes['/big-image.png'] = @{ Type = 'image/png'; Bytes = [IO.File]::ReadAllBytes("$srvDir\big-image.png") }
    $routes['/catalog-good.json'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes($goodJson) }
    $routes['/catalog-bad.json'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes('{"version":99,"mods":[]}') }

    $listener = New-Object Net.HttpListener
    $listener.Prefixes.Add("$baseUrl/")
    $listener.Start()
    $srvRs = [Management.Automation.Runspaces.RunspaceFactory]::CreateRunspace()
    $srvRs.Open()
    $srvPs = [PowerShell]::Create()
    $srvPs.Runspace = $srvRs
    [void]$srvPs.AddScript({
        param($lis, $map)
        while ($lis.IsListening) {
            try { $ctx = $lis.GetContext() } catch { break }
            try {
                $p = $ctx.Request.Url.AbsolutePath
                $r = $ctx.Response
                if ($map.ContainsKey('#log')) { [void]$map['#log'].Add($p) }
                if ($map.ContainsKey($p) -and $map[$p].Redirect) {
                    $r.StatusCode = 302
                    $r.RedirectLocation = [string]$map[$p].Redirect
                } elseif ($map.ContainsKey($p)) {
                    $it = $map[$p]
                    $r.StatusCode = 200
                    $r.ContentType = $it.Type
                    $r.ContentLength64 = $it.Bytes.Length
                    if ($it.SlowMs) {
                        for ($o = 0; $o -lt $it.Bytes.Length; $o += 16384) { $r.OutputStream.Write($it.Bytes, $o, [Math]::Min(16384, $it.Bytes.Length - $o)); $r.OutputStream.Flush(); Start-Sleep -Milliseconds $it.SlowMs }
                    } else { $r.OutputStream.Write($it.Bytes, 0, $it.Bytes.Length) }
                } else {
                    $r.StatusCode = 404
                }
                $r.OutputStream.Close()
            } catch { }
        }
    }).AddArgument($listener).AddArgument($routes)
    $null = $srvPs.BeginInvoke()

    # ---- 4. Remote catalog refresh & offline fallback ----
    $shippedPath = Join-Path $app 'scripts\mods-catalog.json'
    $cachePath = Join-Path $place.Data 'mods-catalog-cache.json'
    $shippedV0 = @{ version = 1; updated = '2026-12-01'; mods = @(@{ id = 'shipped-one'; name = 'Shipped One'; author = 'dev'; summary = 'Shipped summary.'; category = 'fixes'; source = @{ type = 'link'; url = 'https://github.com/a/b' }; works = 'tested' }) } | ConvertTo-Json -Depth 6
    Put $shippedPath $shippedV0

    $refBad = Invoke-RefreshModsCatalog -Url "$baseUrl/catalog-bad.json" -CachePath $cachePath -ShippedUpdated '2026-12-01' -TestHosts @('127.0.0.1')
    Test-That (-not $refBad.Ok -and -not [IO.File]::Exists($cachePath)) 'invalid remote catalogue is rejected and shipped stays'

    $refOff = Invoke-RefreshModsCatalog -Url 'http://127.0.0.1:1/catalog.json' -CachePath $cachePath -ShippedUpdated '2026-12-01' -TestHosts @('127.0.0.1') -TimeoutMs 1500
    Test-That (-not $refOff.Ok -and $refOff.Offline) 'offline refresh fails gracefully with Offline=true'
    $effOff = Get-EffectiveModsCatalog $app $cachePath
    Test-That ($effOff.Ok -and $effOff.Source -eq 'shipped' -and $effOff.Catalog.Mods[0].Id -eq 'shipped-one') 'offline falls back cleanly to shipped catalogue'

    $refOk = Invoke-RefreshModsCatalog -Url "$baseUrl/catalog-good.json" -CachePath $cachePath -ShippedUpdated '2026-12-01' -TestHosts @('127.0.0.1')
    Test-That ($refOk.Ok -and [IO.File]::Exists($cachePath) -and $refOk.Catalog.Mods.Count -eq 3) 'valid remote catalogue updates cache'
    $effCached = Get-EffectiveModsCatalog $app $cachePath
    Test-That ($effCached.Ok -and $effCached.Source -eq 'cached' -and $effCached.Catalog.Mods.Count -eq 3) 'effective catalogue uses newer valid cached copy'

    # ---- 5. Image cache (valid PNG, reject HTML, reject > 512 KB) ----
    $imgCache = Join-Path $place.Data 'mods-image-cache'
    $im1 = Invoke-FetchModImage -Url "$baseUrl/thumb.png" -CacheDir $imgCache -TestHosts @('127.0.0.1')
    $im2 = Invoke-FetchModImage -Url "$baseUrl/not-image.png" -CacheDir $imgCache -TestHosts @('127.0.0.1')
    $im3 = Invoke-FetchModImage -Url "$baseUrl/big-image.png" -CacheDir $imgCache -TestHosts @('127.0.0.1')
    Test-That ($im1.Ok -and [IO.File]::Exists($im1.Path) -and -not $im2.Ok -and -not $im3.Ok) 'image cache saves valid PNG, rejects non-image and oversized (>512 KB) files'

    # ---- 6. Wrong hash, wrong size, traversal zip, symlink zip ----
    $st0 = (Get-NativeModsNow).State
    $stageBase = Join-Path $place.Data 'mods-staging'
    $mkMod = {
        param($id, $repoSlug, $asset, $tag, $sha, $sz, $install, $needs = @(), $ini = @())
        return [pscustomobject]@{
            Id = $id; Name = $id; Author = 'tester'; Summary = 'Test mod.'; Description = 'Test mod description.'
            Category = 'gameplay'; Homepage = ''; Licence = 'MIT'
            Source = @{ Type = 'github'; Repo = $repoSlug; Asset = $asset; Tag = $tag; Sha256 = $sha; Size = [int64]$sz }
            Tag = $tag; Size = [int64]$sz; Needs = $needs; Install = $install; Ini = $ini; Works = 'tested'; Why = ''; Notes = ''; Popularity = 1; Pinned = $false; Image = ''; Date = '2026-12-31'; OneClick = $true
        }
    }
    $badHashMod = & $mkMod 'bad-hash' 'kunaiss/radio' 'custom-radio-v1\.zip' 'v1.0.0' ('f' * 64) $modV1Size @(@{ From = 'scripts/*'; To = 'vise/scripts' })
    $rBadHash = Install-BrowseMod -Mod $badHashMod -State $st0 -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    Test-That (-not $rBadHash.Ok -and $rBadHash.HashMismatch -and -not [IO.File]::Exists("$nVise\scripts\CustomRadio.luau")) 'wrong SHA-256 refuses install and leaves nothing on disk'

    $badSizeMod = & $mkMod 'bad-size' 'kunaiss/radio' 'custom-radio-v1\.zip' 'v1.0.0' $modV1Sha ($modV1Size + 5) @(@{ From = 'scripts/*'; To = 'vise/scripts' })
    $rBadSize = Install-BrowseMod -Mod $badSizeMod -State $st0 -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    Test-That (-not $rBadSize.Ok -and $rBadSize.HashMismatch -and -not [IO.File]::Exists("$nVise\scripts\CustomRadio.luau")) 'wrong file size refuses install and leaves nothing on disk'

    $travMod = & $mkMod 'evil-trav' 'evil/trav' 'evil-traversal\.zip' 'v1.0.0' $evilSha $evilSize @(@{ From = '**'; To = 'vise/scripts' })
    $rTrav = Install-BrowseMod -Mod $travMod -State $st0 -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    Test-That (-not $rTrav.Ok -and $rTrav.Error -like '*unsafe entry path*' -and -not [IO.File]::Exists("$nVise\escaped.dll")) 'zip with ..\ traversal is refused before extraction'

    $symMod = & $mkMod 'evil-sym' 'evil/sym' 'evil-symlink\.zip' 'v1.0.0' $symSha $symSize @(@{ From = '**'; To = 'vise/scripts' })
    $rSym = Install-BrowseMod -Mod $symMod -State $st0 -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    Test-That (-not $rSym.Ok -and $rSym.Error -like '*symbolic link*') 'zip with symlink entry is refused'

    # ---- 6b. A forge site: the address is made from our own list, redirects stay on the site, the same checks before anything is copied ----
    $fgLib = New-TestLibrary @('Init') 'worldsmith stand-in'
    $fgAt = Join-Path $srvDir 'worldsmith.dll'; Put $fgAt $fgLib
    $fgSha = Get-FileSha256Hex $fgAt; $fgSize = [int64]$fgLib.Length
    $fgProject = 'WorldSmith/WorldSmithTrainerVI'; $fgTag = 'v2026.12.30'
    $fgApi = "/api/v1/repos/$fgProject/releases/tags/$fgTag"
    $fgFile = "/$fgProject/releases/download/$fgTag/worldsmith.dll"
    # (Each file's own address in the site's answer points somewhere else: it is never used.)
    $fgAnswer = { param([string[]]$Names) @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ tag_name = $fgTag; assets = @($Names | ForEach-Object { @{ name = $_; size = $fgSize; browser_download_url = "https://evil.example.org/$_" } }) } | ConvertTo-Json -Depth 4)) } }
    $fgServe = { $routes[$fgApi] = & $fgAnswer @('readme.txt', 'worldsmith.dll'); $routes[$fgFile] = @{ Type = 'application/octet-stream'; Bytes = $fgLib } }
    $fgLog = [Collections.ArrayList]::Synchronized((New-Object Collections.ArrayList)); $routes['#log'] = $fgLog
    $mkForge = {
        param([string]$Id, [string]$Site, [string]$Asset, [string]$Sha, [int64]$Sz, [string]$Project = $fgProject, [string]$Tag = $fgTag, $Install = @(@{ From = 'worldsmith.dll'; To = 'mods' }))
        return [pscustomobject]@{
            Id = $Id; Name = $Id; Author = 'tester'; Summary = 'Test mod.'; Description = 'Test mod description.'; Category = 'tools'; Homepage = ''; Licence = 'MIT'
            Source = @{ Type = 'forge'; Host = $Site; Repo = $Project; Asset = $Asset; Tag = $Tag; Sha256 = $Sha; Size = $Sz; Url = "https://$Site/$Project" }
            Tag = $Tag; Size = $Sz; Needs = @(); Install = $Install; Ini = @(); Works = 'unsure'; Why = ''; Notes = ''; Popularity = 1; Pinned = $false; Approved = $false; Image = ''; Date = '2026-12-31'; OneClick = $true
        }
    }
    $fgInstall = { param($Mod) Install-BrowseMod -Mod $Mod -State $st0 -StagingBaseDir $stageBase -TestHosts @('127.0.0.1') -ForgeBaseUrl $baseUrl }
    $fgGone = { param([string]$Id) if ((Read-InstalledBrowseMods $st0).Installed.ContainsKey($Id)) { $null = Remove-BrowseMod -ModId $Id -State $st0 }; -not [IO.File]::Exists("$nMods\worldsmith.dll") }
    $fgExact = '^worldsmith\.dll$'

    & $fgServe; $fgLog.Clear()
    $rFg = & $fgInstall (& $mkForge 'fg-ok' 'git.gtahub.st' $fgExact $fgSha $fgSize)
    Test-That ($rFg.Ok -and [IO.File]::Exists("$nMods\worldsmith.dll") -and (Get-FileSha256Hex "$nMods\worldsmith.dll") -ceq $fgSha -and ($fgLog -join ' ') -ceq "$fgApi $fgFile") "a release of a forge site is installed from the address made here, not from the one in the site's answer ($($rFg.Error); asked: $($fgLog -join ' '))"
    Test-That (& $fgGone 'fg-ok') 'and removed again'

    $rFgHash = & $fgInstall (& $mkForge 'fg-hash' 'git.gtahub.st' $fgExact ('f' * 64) $fgSize)
    $rFgSize = & $fgInstall (& $mkForge 'fg-size' 'git.gtahub.st' $fgExact $fgSha ($fgSize + 1))
    $rFgShort = & $fgInstall (& $mkForge 'fg-short' 'git.gtahub.st' $fgExact $fgSha ($fgSize - 1))
    Test-That (-not $rFgHash.Ok -and $rFgHash.HashMismatch -and -not $rFgSize.Ok -and $rFgSize.HashMismatch -and -not $rFgShort.Ok -and $rFgShort.HashMismatch -and -not [IO.File]::Exists("$nMods\worldsmith.dll")) 'forge: a wrong SHA-256 or a size that is one byte off installs nothing'

    $fgLog.Clear()
    $rFgElse = & $fgInstall (& $mkForge 'fg-else' 'codeberg.org' $fgExact $fgSha $fgSize)
    $rFgNone = & $fgInstall (& $mkForge 'fg-none' '' $fgExact $fgSha $fgSize)
    Test-That (-not $rFgElse.Ok -and -not $rFgNone.Ok -and $rFgElse.Error -like '*not in the launcher*' -and $fgLog.Count -eq 0 -and -not [IO.File]::Exists("$nMods\worldsmith.dll")) "forge: a site that is not in the launcher's list is not even asked ($($rFgElse.Error))"

    $routes[$fgFile] = @{ Redirect = "$baseUrl/attachments/7f0f7605" }; $routes['/attachments/7f0f7605'] = @{ Type = 'application/octet-stream'; Bytes = $fgLib }
    $rFgIn = & $fgInstall (& $mkForge 'fg-in' 'git.gtahub.st' $fgExact $fgSha $fgSize)
    Test-That ($rFgIn.Ok -and (Get-FileSha256Hex "$nMods\worldsmith.dll") -ceq $fgSha -and (& $fgGone 'fg-in')) "forge: a download the site sends on to another of its own addresses is followed ($($rFgIn.Error))"
    $fgOut = @('https://evil.example.org/worldsmith.dll', 'http://git.gtahub.st/worldsmith.dll', 'https://git.gtahub.st:8443/worldsmith.dll', 'https://github.com/a/b/releases/download/v1/worldsmith.dll', 'https://objects.githubusercontent.com/worldsmith.dll', 'file:///C:/Windows/System32/version.dll' | Where-Object {
            $routes[$fgFile] = @{ Redirect = $_ }
            $r = & $fgInstall (& $mkForge 'fg-out' 'git.gtahub.st' $fgExact $fgSha $fgSize)
            $r.Ok -or $r.Error -notlike '*Blocked URL*' -or [IO.File]::Exists("$nMods\worldsmith.dll")
        })
    Test-That (-not $fgOut.Count) "forge: a download sent on to another host, to http, to a port or to GitHub's hosts is refused ($($fgOut -join ', '))"

    & $fgServe; $routes.Remove($fgApi); $fgLog.Clear()
    $rFgClosed = & $fgInstall (& $mkForge 'fg-closed' 'git.gtahub.st' $fgExact $fgSha $fgSize)
    $fgAsked = $fgLog -join ' '
    $rFgGuess = & $fgInstall (& $mkForge 'fg-guess' 'git.gtahub.st' 'worldsmith.*\.dll' $fgSha $fgSize)
    Test-That ($rFgClosed.Ok -and $fgAsked -ceq "$fgApi $fgFile" -and (& $fgGone 'fg-closed') -and -not $rFgGuess.Ok -and -not [IO.File]::Exists("$nMods\worldsmith.dll")) "forge: a site that does not answer the question still gives a file with a plain name, and none whose name would have to be guessed ($($rFgClosed.Error))"

    $routes[$fgApi] = & $fgAnswer @('..\worldsmith.dll', 'sub/worldsmith.dll', '../worldsmith.dll', 'worldsmith.dll.', 'C:worldsmith.dll')
    $rFgNames = & $fgInstall (& $mkForge 'fg-names' 'git.gtahub.st' 'worldsmith' $fgSha $fgSize)
    Test-That (-not $rFgNames.Ok -and $rFgNames.Error -like '*no file matching*' -and -not [IO.File]::Exists("$nMods\worldsmith.dll") -and -not [IO.File]::Exists("$native\worldsmith.dll")) "forge: a file name in the site's answer that is a path is not a file of the release ($($rFgNames.Error))"

    $routes['/api/v1/repos/evil/trav/releases/tags/v1.0.0'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'evil-traversal.zip' }) } | ConvertTo-Json -Depth 4)) }
    $routes['/evil/trav/releases/download/v1.0.0/evil-traversal.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($evilZip) }
    $rFgTrav = & $fgInstall (& $mkForge 'fg-trav' 'git.gtahub.st' 'evil-traversal\.zip' $evilSha $evilSize 'evil/trav' 'v1.0.0' @(@{ From = '**'; To = 'vise/scripts' }))
    Test-That (-not $rFgTrav.Ok -and $rFgTrav.Error -like '*unsafe entry path*' -and -not [IO.File]::Exists("$nVise\escaped.dll")) 'forge: a zip is unpacked under the same checks (..\ refused)'
    & $fgServe

    # ---- 7. End-to-end UI flow: first risk notice + save backup + VISE missing -> VISE install + mod install + INI + switch on ----
    # Create fake Native save so real Backup-GameSaves backs it up!
    Put "$($place.Title)\saves\1\slot.bin" 'my-precious-save'
    # Create another mod's file that must NEVER be touched by Remove!
    Put "$nVise\scripts\OtherPlayerMod.luau" '-- keep me'
    Put "$nVise\scripts\.data\CustomRadio.json" '{"vol":80}'

    $viseMod = & $mkMod 'vise' 'letilav0/VISE' 'VISE-Runner-Bundle-.*\.zip' 'v1.2.2' $viseSha $viseSize @(@{ From = 'VISE/**'; To = 'vise' })
    $radioV1 = & $mkMod 'custom-radio' 'kunaiss/radio' 'custom-radio-v1\.zip' 'v1.0.0' $modV1Sha $modV1Size @(@{ From = 'scripts/*'; To = 'vise/scripts' }) @('vise') @(@{ File = 'VISE/vise.ini'; Section = 'vise'; Key = 'max_source_bytes'; Value = '1048576'; AtLeast = $true })
    $radioV2 = & $mkMod 'custom-radio' 'kunaiss/radio' 'custom-radio-v2\.zip' 'v2.0.0' $modV2Sha $modV2Size @(@{ From = 'scripts/*'; To = 'vise/scripts' }) @('vise') @(@{ File = 'VISE/vise.ini'; Section = 'vise'; Key = 'max_source_bytes'; Value = '524288'; AtLeast = $true })
    $script:BrowseCatalog = @{ Version = 1; Updated = '2026-12-31'; Mods = @($viseMod, $radioV1) }
    $script:BrowseCatalogLoaded = $true
    $script:BrowseTestOverrides = @{ ApiBaseUrl = $baseUrl; WebBaseUrl = $baseUrl; TestHosts = @('127.0.0.1') }

    # Decline first risk notice -> nothing installed, no backup run
    $script:BrowseAccepted = $false; $script:EngineAsked = ''; $script:EngineAnswer = $false
    Start-BrowseModInstall $radioV1
    Test-That ($script:EngineAsked -like '*Install at your own risk. Not affiliated with Xiaohu.*' -and $script:EngineAsked -like '*have not tested most*' -and $script:EngineAsked -like '*offline story mode*' -and $script:EngineAsked -like '*saves will be backed up*' -and -not [IO.File]::Exists("$nVise\vise_core.dll")) 'first-install notice includes exact disclaimer, untested warning, offline story mode, save backup; No installs nothing'

    # Accept risk notice, VISE bundle install, and Load VISE switch
    $asks = New-Object System.Collections.Generic.List[string]
    $origConfirm = ${function:Confirm-NativeMods}
    function Confirm-NativeMods([string]$Text) { $asks.Add($Text); return $true }
    Start-BrowseModInstall $radioV1
    ${function:Confirm-NativeMods} = $origConfirm

    $bkDirs = @(Get-ChildItem -LiteralPath (Join-Path $place.Home 'save-backups-native') -Directory -ErrorAction SilentlyContinue)
    $viseIniNow = [IO.File]::ReadAllText("$nVise\vise.ini")
    $viseIniBaks = @(Get-ChildItem -LiteralPath $nVise -Filter 'vise.ini.backup-*' -File -ErrorAction SilentlyContinue)
    $menuNow = [IO.File]::ReadAllText((Join-Path $place.Title 'menu_style.ini'))
    Test-That ($bkDirs.Count -eq 1 -and [IO.File]::Exists("$($bkDirs[0].FullName)\saves\1\slot.bin")) "first install backs up Native saves using existing backup ($($bkDirs.Count) backup)"
    Test-That ([IO.File]::Exists("$nVise\vise_core.dll") -and -not [IO.File]::Exists("$nVise\xinput1_4.dll") -and [IO.File]::Exists("$nVise\plugins\vise-mnk.asi.off") -and -not [IO.File]::Exists("$nVise\plugins\vise-mnk.asi")) 'VISE installed automatically without xinput1_4.dll and with vise-mnk.asi switched off'
    Test-That ([IO.File]::Exists("$nVise\scripts\CustomRadio.luau") -and -not [IO.File]::Exists("$nVise\scripts\helper.bat") -and -not [IO.File]::Exists("$nVise\scripts\README.txt")) 'only allowed install files copied; .bat script and unlisted files skipped'
    Test-That ($viseIniNow -match 'max_source_bytes\s*=\s*1048576' -and $viseIniBaks.Count -eq 1) 'INI setting raised with backup created first'
    Test-That ($menuNow -match 'vise\s*=\s*1' -and "$((Read-LauncherIni $app)[$BrowseModsAcceptKey])" -eq '1') 'Load VISE switched on after player said yes and acceptance persisted'

    # ---- 8. "Changed by you", Update (preserves edit in replaced-<date>, INI atLeast keeps higher value), Remove ----
    Put "$nVise\scripts\CustomRadio.luau" '-- edited by player'
    $man1 = Read-InstalledBrowseMods (Get-NativeModsNow).State
    $stMod1 = Get-BrowseModInstallStatus 'custom-radio' 'v2.0.0' $man1 (Get-NativeModsNow).State
    Test-That ($stMod1.Installed -and $stMod1.HasUpdate -and $stMod1.ChangedByYou -and $stMod1.ChangedFiles -contains 'scripts\CustomRadio.luau') 'detects update available and Changed by you hash mismatch'

    # Update to v2.0.0 (atLeast=524288 must keep existing 1048576!)
    $script:BrowseCatalog.Mods = @($viseMod, $radioV2)
    Start-BrowseModInstall $radioV2 -IsUpdate
    $repFiles = @(Get-ChildItem -LiteralPath $nVise -Recurse -Filter 'CustomRadio.luau' -File | Where-Object { $_.FullName -like '*replaced-*' })
    $man2 = Read-InstalledBrowseMods (Get-NativeModsNow).State
    Test-That (([IO.File]::ReadAllText("$nVise\scripts\CustomRadio.luau") -eq '-- radio v2 updated') -and [IO.File]::Exists("$nVise\scripts\RadioExtra.luau") -and $repFiles.Count -eq 1 -and ([IO.File]::ReadAllText($repFiles[0].FullName) -eq '-- edited by player')) 'update installs v2 files and keeps previous player-edited file in replaced-<date>'
    Test-That (([IO.File]::ReadAllText("$nVise\vise.ini") -match 'max_source_bytes\s*=\s*1048576') -and $man2.Installed['custom-radio'].tag -eq 'v2.0.0') 'INI atLeast leaves higher value untouched and manifest updated to v2.0.0'

    # ---- 9. Game running blocks Install and Remove ----
    $script:runs = @(New-Running 'nxiaohu' "$native\nxiaohu.exe" 'nxiaohu.exe run')
    Invoke-BrowseModRemove $radioV2
    Test-That ([IO.File]::Exists("$nVise\scripts\CustomRadio.luau") -and $ui.ModsNatSaid.Text -like '*running*') 'Remove does nothing while game is running and says so'
    $script:runs = @()
    $heldLock = New-Object IO.FileStream((Join-Path $place.Title 'playing'), [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::None)
    Start-BrowseModInstall $radioV1
    Test-That ($ui.ModsBrowseStatusText.Text -like '*Close the game*') 'Install blocked while Native playing lock is held'
    $heldLock.Dispose(); $heldLock = $null

    # ---- 10. Remove takes ONLY the mod's own files away ----
    Invoke-BrowseModRemove $radioV2
    $man3 = Read-InstalledBrowseMods (Get-NativeModsNow).State
    Test-That (-not [IO.File]::Exists("$nVise\scripts\CustomRadio.luau") -and -not [IO.File]::Exists("$nVise\scripts\RadioExtra.luau") -and [IO.File]::Exists("$nVise\scripts\OtherPlayerMod.luau") -and [IO.File]::Exists("$nVise\scripts\.data\CustomRadio.json") -and -not $man3.Installed.ContainsKey('custom-radio')) 'Remove takes only that mod''s files away and keeps other mods and .data intact'

    # ---- 11. Wrong-place mods detection & copy (beside target\release\victory.exe) ----
    Put "$app\target\release\mods\goodmod.dll" $plainDll
    Put "$app\target\release\mods\goodmod.ini" 'k=1'
    Put "$app\target\release\mods\classic-only.asi" (New-TestLibrary @() 'xiaohu_get_mod_api')
    Put "$app\target\release\mods\textures\road.dgtex" 'tex'
    Put "$app\target\release\VISE\scripts\oldscript.luau" '-- old'
    Put "$app\target\release\VISE\xinput1_4.dll" $plainDll
    $script:BrowseWrongDismissed = $false
    Update-NativeModsUi
    Test-That ($ui.ModsWrongPlaceCard.Visibility -eq 'Visible' -and $ui.ModsWrongPlaceText.Text -like '*goodmod.dll*' -and $ui.ModsWrongPlaceText.Text -like '*classic-only.asi*') 'wrong-place card appears at top and names valid files and skipped Classic mod'
    Click $ui.ModsWrongPlaceYes
    Test-That ([IO.File]::Exists("$nMods\goodmod.dll") -and [IO.File]::Exists("$nMods\goodmod.ini") -and [IO.File]::Exists("$nMods\textures\road.dgtex") -and [IO.File]::Exists("$nVise\scripts\oldscript.luau") -and -not [IO.File]::Exists("$nMods\classic-only.asi") -and -not [IO.File]::Exists("$nVise\xinput1_4.dll") -and [IO.File]::Exists("$app\target\release\mods\goodmod.dll")) 'wrong-place copy moves valid files to Native, skips Classic-only and xinput1_4.dll, leaves target\release untouched'
    Test-That ($ui.ModsWrongPlaceCard.Visibility -eq 'Collapsed') 'wrong-place card hides once copied'

    # ---- 12. 500-entry catalogue performance, sort, search, filters, portions, details, disclaimer, builtin ----
    $cats = @('gameplay', 'graphics', 'menus', 'audio', 'tools', 'fixes')
    $worksList = @('tested', 'should work', 'unsure')
    $bigMods = New-Object System.Collections.Generic.List[hashtable]
    $bigMods.Add(@{
        id = 'replay-editor'; name = 'Replay Editor'; author = 'Xiaohu'; summary = 'Record and direct scenes.'
        description = 'Built-in replay and camera suite for story mode. Direct scenes and export video.'; category = 'tools'
        source = @{ type = 'builtin'; key = 'replay-editor' }; works = 'tested'; why = 'Built into Xiaohu'
        popularity = 5000; pinned = $true; date = '2026-12-30'
    })
    for ($i = 1; $i -le 499; $i++) {
        $isPin = ($i -le 2)
        $src = if (($i % 3) -eq 0) {
            @{ type = 'link'; url = "https://github.com/modder$i/mod$i" }
        } else {
            @{ type = 'github'; repo = "modder$i/mod$i"; asset = "mod$i\.zip"; tag = "v1.$i.0"; sha256 = ('b' * 64); size = (10240 + $i) }
        }
        $entry = @{
            id = "mod-$i"; name = "Mod Number $($i.ToString('D3'))"; author = "Author$($i % 25)"
            summary = "Short summary for mod $i in category $($cats[$i % 6])."
            description = "Detailed description for mod $i. Works in offline story mode. Includes configuration options."
            category = $cats[$i % 6]; homepage = "https://github.com/modder$i/mod$i"; licence = 'MIT'
            source = $src; needs = @('vise'); works = $worksList[$i % 3]
            why = "Reason note $i"; popularity = (1000 - $i); pinned = $isPin
            date = ('2026-{0:D2}-{1:D2}' -f (1 + ($i % 12)), (1 + ($i % 28)))
        }
        if ($src.type -eq 'github') { $entry.install = @(@{ from = '*.luau'; to = 'vise/scripts' }) }
        $bigMods.Add($entry)
    }
    $bigJson = @{ version = 1; updated = '2026-12-31'; mods = $bigMods.ToArray() } | ConvertTo-Json -Depth 7 -Compress
    $bigPath = Join-Path $root 'catalog-500.json'
    Put $bigPath $bigJson

    $sw = [Diagnostics.Stopwatch]::StartNew()
    $eff500 = Read-ModsCatalogFile $bigPath
    $script:BrowseCatalog = $eff500.Catalog
    $script:BrowseCatalogLoaded = $true
    $script:ModsNatSubTab = 'browse'
    $script:BrowseCategory = 'all'
    $script:BrowseSortMode = 'popular'
    Update-ModsNatSubTabs
    Update-BrowseModsUi -SyncLoad
    $sw.Stop()
    $ms500 = $sw.ElapsedMilliseconds
    Write-Host ("perf 500-entry catalogue -> usable Browse UI: {0} ms (PS {1})" -f $ms500, $PSVersionTable.PSVersion)

    Test-That ($eff500.Ok -and $eff500.Catalog.Mods.Count -eq 500) '500-entry catalogue parsed cleanly'
    Test-That ($ui.ModsBrowseCardsHost.Children.Count -eq 24 -and $ui.ModsBrowseMoreBtn.Visibility -eq 'Visible' -and $ui.ModsBrowseDisclaimerText.Text -ceq 'Install at your own risk. Not affiliated with Xiaohu.') "portioned load renders 24 of 500 cards with Show more button and always-visible exact disclaimer ($($ui.ModsBrowseCardsHost.Children.Count) cards, ${ms500} ms)"
    Test-That ($script:BrowseFiltered[0].Pinned -and $script:BrowseFiltered[1].Pinned -and $script:BrowseFiltered[2].Pinned -and -not $script:BrowseFiltered[3].Pinned -and $script:BrowseFiltered[3].Popularity -ge $script:BrowseFiltered[4].Popularity) 'default Popular sort puts pinned first, then popularity descending'

    Click $ui.ModsBrowseMoreBtn
    Test-That ($ui.ModsBrowseCardsHost.Children.Count -eq 48) 'Show more appends next batch (48 cards shown)'

    # Name sort & Newest sort
    $script:BrowseSortMode = 'name'; Update-BrowseCardsList
    Test-That ($script:BrowseFiltered[0].Name -ceq 'Mod Number 001' -and $script:BrowseFiltered[-1].Name -ceq 'Replay Editor') 'Name sort orders alphabetically'
    $script:BrowseSortMode = 'newest'; Update-BrowseCardsList
    Test-That ($script:BrowseFiltered[0].Date -ceq '2026-12-30') 'Newest sort puts newest date first'

    # Search, Category, One-click, Hide unsure
    $script:BrowseSortMode = 'popular'
    $ui.ModsBrowseSearch.Text = 'Author7'
    Test-That ($script:BrowseFiltered.Count -gt 0 -and @($script:BrowseFiltered | Where-Object { $_.Author -cne 'Author7' }).Count -eq 0) "search by author filters accurately ($($script:BrowseFiltered.Count) hits)"
    $ui.ModsBrowseSearch.Text = 'direct scenes'
    Test-That ($script:BrowseFiltered.Count -eq 1 -and $script:BrowseFiltered[0].Id -eq 'replay-editor') 'search by description words finds Replay Editor'
    $ui.ModsBrowseSearch.Text = ''
    $script:BrowseCategory = 'graphics'; Update-BrowseCardsList
    Test-That ($script:BrowseFiltered.Count -gt 0 -and @($script:BrowseFiltered | Where-Object { $_.Category -cne 'graphics' }).Count -eq 0) 'category filter shows only selected category'
    $script:BrowseCategory = 'all'
    Click $ui.ModsBrowseOneClickChk $true
    Test-That (@($script:BrowseFiltered | Where-Object { -not $_.OneClick }).Count -eq 0) 'One-click install filter shows only one-click mods'
    Click $ui.ModsBrowseHideUnsureChk $true
    Test-That (@($script:BrowseFiltered | Where-Object { $_.Works -eq 'unsure' }).Count -eq 0) 'Hide unsure filter hides unsure mods'
    Click $ui.ModsBrowseOneClickChk $false; Click $ui.ModsBrowseHideUnsureChk $false

    # Card marks and Details view + non-contradictory disclaimers + approved badge & order
    $thirdMod = @($eff500.Catalog.Mods | Where-Object { $_.Id -eq 'mod-1' })[0]
    Show-BrowseModDetail $thirdMod
    Test-That ($ui.ModsBrowseDetailView.Visibility -eq 'Visible' -and $ui.ModsBrowseDetailDesc.Text -like '*Detailed description for mod 1*' -and $ui.ModsBrowseDetailRisk.Visibility -eq 'Visible' -and $ui.ModsBrowseDetailRisk.Text -ceq 'Install at your own risk. Not affiliated with Xiaohu.') 'Details view shows full description and exact disclaimer for regular mod'

    $replayMod = @($eff500.Catalog.Mods | Where-Object { $_.Id -eq 'replay-editor' })[0]
    Show-BrowseModDetail $replayMod
    Test-That ($ui.ModsBrowseDetailRisk.Visibility -eq 'Collapsed' -and $ui.ModsBrowseDetailNotes.Text -ceq 'Coming soon') 'Replay Editor omits not-affiliated line and says Coming soon, no broken-package warning, in a release without its folder'
    Click $ui.ModsBrowseDetailBack
    Test-That ($ui.ModsBrowseDetailView.Visibility -eq 'Collapsed' -and $ui.ModsBrowseListView.Visibility -eq 'Visible') 'Back button returns to browse list'

    # ---- 12b. Approved badge, sort order above everything, trust boundary, third-party approved risk line ----
    $appJson = @{
        version = 1; updated = '2026-12-31'
        mods = @(
            @{ id = 'pinned-huge'; name = 'Pinned Huge'; author = 'pinner'; summary = 'Pinned but not approved.'; category = 'gameplay'; source = @{ type = 'link'; url = 'https://github.com/a/p' }; works = 'tested'; popularity = 99999; pinned = $true },
            @{ id = 'kziox-real'; name = 'KZIOX REAL'; author = 'Kziox'; summary = 'Reworked lighting.'; description = 'Full-day lighting overhaul.'; category = 'graphics'; source = @{ type = 'link'; url = 'https://libertycity.net/files/gta-6/252065-kziox-real-3-0.html' }; works = 'tested'; popularity = 500; approved = $true },
            @{ id = 'replay-editor'; name = 'Replay Editor'; author = 'Xiaohu'; summary = 'Record scenes.'; description = 'Built-in replay editor.'; category = 'tools'; source = @{ type = 'builtin'; key = 'replay-editor' }; works = 'tested'; popularity = 600; approved = $true }
        )
    } | ConvertTo-Json -Depth 6
    $trustedApp = ConvertFrom-ModsCatalog $appJson $true
    $untrustedApp = ConvertFrom-ModsCatalog $appJson $false
    $sortedApp = @(Select-BrowseMods -Mods $trustedApp.Catalog.Mods -Sort 'popular')
    Test-That ($sortedApp[0].Id -eq 'replay-editor' -and $sortedApp[1].Id -eq 'kziox-real' -and $sortedApp[2].Id -eq 'pinned-huge') 'approved mods sort above pinned and high-popularity mods in Popular sort'
    Test-That (@($untrustedApp.Catalog.Mods | Where-Object { $_.Approved }).Count -eq 0) 'untrusted catalogue cannot set approved=true'
    $kzMod = @($trustedApp.Catalog.Mods | Where-Object { $_.Id -eq 'kziox-real' })[0]
    Show-BrowseModDetail $kzMod
    $detBadgeTexts = @($ui.ModsBrowseDetailBadges.Children | ForEach-Object { $_.Child.Text })
    Test-That (($detBadgeTexts -contains 'Recommended - approved by Xiaohu') -and $ui.ModsBrowseDetailAuthor.Text -like '*Kziox*' -and $ui.ModsBrowseDetailRisk.Visibility -eq 'Visible' -and $ui.ModsBrowseDetailRisk.Text -ceq 'Made by Kziox, not by Xiaohu. Install at your own risk.') 'approved third-party mod shows Xiaohu badge, keeps author, and uses non-contradictory third-party risk line'
    Click $ui.ModsBrowseDetailBack

    # ---- 12c. Built-in Native Replay Editor: missing, damaged DLL, install, FFmpeg fail/retry, update, remove (clips stay) ----
    $reDir = Join-Path $app 'replay-editor'
    $reMiss = Install-BuiltinReplayEditor -Repo $app -State (Get-NativeModsNow).State
    Test-That (-not $reMiss.Ok -and $reMiss.State -eq 'soon') 'builtin Replay Editor install refuses cleanly when replay-editor folder is missing'

    $reDllV1 = New-TestLibrary @('Init') 'replay-v1'
    Put "$reDir\ReplayEditor.dll" $reDllV1
    Put "$reDir\ReplayEditor\lang\en.lang" 'en=v1'
    Put "$reDir\ReplayEditor\lang\de.lang" 'de=v1'
    Put "$reDir\editor.txt" "version=1.0.0`r`ndll_bytes=$($reDllV1.Length)`r`ndll_sha256=$('0' * 64)`r`n"
    $reDmg = Install-BuiltinReplayEditor -Repo $app -State (Get-NativeModsNow).State
    Test-That (-not $reDmg.Ok -and $reDmg.State -eq 'damaged' -and -not [IO.File]::Exists("$nMods\ReplayEditor.dll")) 'builtin Replay Editor refuses damaged DLL (wrong SHA-256 vs editor.txt)'

    $reV1Sha = Get-FileSha256Hex "$reDir\ReplayEditor.dll"
    Put "$reDir\editor.txt" "version=1.0.0`r`ndll_bytes=$($reDllV1.Length)`r`ndll_sha256=$reV1Sha`r`n"
    # Fake recordings & projects in %LOCALAPPDATA%\ReplayEditor that MUST survive Remove!
    $clipsDir = Join-Path $env:LOCALAPPDATA 'ReplayEditor'
    Put "$clipsDir\clips\clip1.rec" 'my-clip-data'
    Put "$clipsDir\projects\movie1.proj" 'my-project'

    # Install via UI flow with FFmpeg failing first -> Replay Editor stays installed and says saving videos needs FFmpeg
    $origConfirm2 = ${function:Confirm-NativeMods}
    function Confirm-NativeMods([string]$Text) { return $true }
    $script:BrowseTestOverrides = @{ ApiBaseUrl = $baseUrl; WebBaseUrl = $baseUrl; TestHosts = @('127.0.0.1'); FfmpegRunner = { param($dest) return @{ Ok = $false; Dest = $dest; Error = 'network offline' } } }
    Start-BuiltinReplayEditorInstall $replayMod
    $reSt1 = Get-BuiltinReplayEditorStatus $app (Get-NativeModsNow).State (Read-InstalledBrowseMods (Get-NativeModsNow).State)
    Test-That ($reSt1.Installed -and $reSt1.Enabled -and -not $reSt1.HasFfmpeg -and [IO.File]::Exists("$nMods\ReplayEditor.dll") -and [IO.File]::Exists("$nMods\ReplayEditor\lang\en.lang") -and $ui.ModsBrowseStatusText.Text -like '*saving videos needs FFmpeg*' -and -not [IO.File]::Exists("$app\camera-suite\ReplayEditor.dll") -and (Read-VictorySettingsMap $set)['XIAOHU_CAMERA_SUITE'] -ne '1') 'builtin Replay Editor installs into Native mods\ without touching Classic camera-suite; failed FFmpeg keeps it installed and warns'

    # Retry FFmpeg succeeds
    $script:BrowseTestOverrides.FfmpegRunner = {
        param($dest)
        [void][IO.Directory]::CreateDirectory($dest)
        foreach ($ff in $BrowseModsReplayFfmpegFiles) { [IO.File]::WriteAllText((Join-Path $dest $ff), 'ff') }
        return @{ Ok = $true; Dest = $dest; Error = '' }
    }
    Start-BuiltinReplayEditorFfmpeg
    $reSt2 = Get-BuiltinReplayEditorStatus $app (Get-NativeModsNow).State (Read-InstalledBrowseMods (Get-NativeModsNow).State)
    Test-That ($reSt2.HasFfmpeg -and [IO.File]::Exists("$nMods\ReplayEditor\ffmpeg\ffmpeg.exe")) 'FFmpeg retry installs into mods\ReplayEditor\ffmpeg'

    # Update builtin Replay Editor while switched OFF -> stays OFF with v1.1.0 and keeps FFmpeg!
    $reOff = Set-BrowseModEnabled 'replay-editor' $false (Get-NativeModsNow).State
    Test-That ($reOff.Ok -and [IO.File]::Exists("$nMods\ReplayEditor.dll.off") -and -not [IO.File]::Exists("$nMods\ReplayEditor.dll")) 'switching Replay Editor off renames ReplayEditor.dll to .off'
    $reDllV2 = New-TestLibrary @('Init') 'replay-v2-updated'
    Put "$reDir\ReplayEditor.dll" $reDllV2
    Put "$reDir\ReplayEditor\lang\en.lang" 'en=v2'
    $reV2Sha = Get-FileSha256Hex "$reDir\ReplayEditor.dll"
    Put "$reDir\editor.txt" "version=1.1.0`r`ndll_bytes=$($reDllV2.Length)`r`ndll_sha256=$reV2Sha`r`n"
    $reUpd = Install-BuiltinReplayEditor -Repo $app -State (Get-NativeModsNow).State
    $reSt3 = Get-BuiltinReplayEditorStatus $app (Get-NativeModsNow).State (Read-InstalledBrowseMods (Get-NativeModsNow).State)
    Test-That ($reUpd.Ok -and $reSt3.InstalledVersion -eq '1.1.0' -and -not $reSt3.Enabled -and [IO.File]::Exists("$nMods\ReplayEditor.dll.off") -and (Get-FileSha256Hex "$nMods\ReplayEditor.dll.off") -ceq $reV2Sha -and $reSt3.HasFfmpeg) 'updating Replay Editor while off updates to 1.1.0, keeps it off, and preserves FFmpeg'

    # Switch back ON -> identical DLL bytes
    $reOn = Set-BrowseModEnabled 'replay-editor' $true (Get-NativeModsNow).State
    Test-That ($reOn.Ok -and [IO.File]::Exists("$nMods\ReplayEditor.dll") -and (Get-FileSha256Hex "$nMods\ReplayEditor.dll") -ceq $reV2Sha) 'switching Replay Editor back on restores identical DLL'

    # Remove Replay Editor -> removes DLL, lang, ffmpeg, NEVER touches %LOCALAPPDATA%\ReplayEditor
    Invoke-BuiltinReplayEditorRemove $replayMod
    ${function:Confirm-NativeMods} = $origConfirm2
    Test-That (-not [IO.File]::Exists("$nMods\ReplayEditor.dll") -and -not [IO.Directory]::Exists("$nMods\ReplayEditor\ffmpeg") -and -not [IO.Directory]::Exists("$nMods\ReplayEditor\lang") -and [IO.File]::Exists("$clipsDir\clips\clip1.rec") -and [IO.File]::Exists("$clipsDir\projects\movie1.proj")) 'removing Replay Editor removes DLL, lang, ffmpeg and keeps clips/projects untouched'

    # ---- 12d. Favourites (Browse & Installed, hand-placed mods, survives restart/refresh/update/remove) ----
    Put "$nMods\handplaced.dll" $plainDll
    Put "$nMods\aaa-first.dll" $plainDll
    $beforeTree = Get-FileSha256Hex "$nMods\handplaced.dll"
    Invoke-ToggleModFavourite 'handplaced.dll'
    Invoke-ToggleModFavourite 'custom-radio'
    $favsReload = Read-ModFavourites $place
    Test-That ($favsReload.ContainsKey('handplaced.dll') -and $favsReload.ContainsKey('custom-radio') -and (Get-FileSha256Hex "$nMods\handplaced.dll") -ceq $beforeTree) 'favourites persist across reload and never modify mod files'
    # Installed tab orders favourites first (handplaced.dll before aaa-first.dll)
    Update-NativeModsUi
    $instOrder = @($ui.ModsNatList.Children | ForEach-Object { $_.Children[0].Children[0].Text })
    Test-That ($instOrder[0] -ceq 'handplaced.dll') "Installed tab places favourite hand-placed mod first ($($instOrder -join ', '))"
    # Favourites filter in Browse
    $script:BrowseCatalog = @{ Version = 1; Updated = '2026-12-31'; Mods = @($viseMod, $radioV1, $replayMod) }
    Click $ui.ModsBrowseFavsChk $true
    Test-That ($script:BrowseFiltered.Count -eq 1 -and $script:BrowseFiltered[0].Id -eq 'custom-radio') 'Browse Favourites filter shows only starred mods'
    Click $ui.ModsBrowseFavsChk $false

    # ---- 12e. Enable/Disable across all kinds (script, plugin, VISE package), F1 sync, update-while-off, clash, game running, VISE off ----
    # Install radioV1 (script) and a package+plugin mod
    $pkgZip = Join-Path $srvDir 'pkg-mod-v1.zip'
    New-TestZip $pkgZip @{
        'plugins/testplug.asi'        = $plainDll
        'packages/mypkg/vise.mod.json'= '{"id":"mypkg"}'
        'packages/mypkg/tex.dgtex'    = 'dgtex-data'
    }
    $pkgSha = Get-FileSha256Hex $pkgZip; $pkgSize = (New-Object IO.FileInfo($pkgZip)).Length
    $routes['/repos/u/pkgmod/releases/tags/v1.0.0'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = 'pkg-mod-v1.zip'; browser_download_url = "$baseUrl/dl/pkg-v1.zip" }) } | ConvertTo-Json -Depth 4)) }
    $routes['/dl/pkg-v1.zip'] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($pkgZip) }
    $pkgMod = & $mkMod 'pkg-mod' 'u/pkgmod' 'pkg-mod-v1\.zip' 'v1.0.0' $pkgSha $pkgSize @(@{ From = 'plugins/*.asi'; To = 'vise/plugins' }, @{ From = 'packages/**'; To = 'vise/packages' }) @('vise')

    $rInstRadio = Install-BrowseMod -Mod $radioV1 -State (Get-NativeModsNow).State -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    $rInstPkg = Install-BrowseMod -Mod $pkgMod -State (Get-NativeModsNow).State -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    $origScriptSha = Get-FileSha256Hex "$nVise\scripts\CustomRadio.luau"
    $origPlugSha = Get-FileSha256Hex "$nVise\plugins\testplug.asi"
    $origPkgSha = Get-FileSha256Hex "$nVise\packages\mypkg\vise.mod.json"

    # Toggle OFF then ON -> identical files (script via .off, plugin via .off, package via .packs\<id>.off stash)
    $tOff1 = Set-BrowseModEnabled 'custom-radio' $false (Get-NativeModsNow).State
    $tOff2 = Set-BrowseModEnabled 'pkg-mod' $false (Get-NativeModsNow).State
    $f1SeesOff = @((Get-NativeMods (Get-NativeModsNow).State) | Where-Object { $_.Id -eq 'CustomRadio.luau' })[0]
    Test-That ($tOff1.Ok -and $tOff2.Ok -and [IO.File]::Exists("$nVise\scripts\CustomRadio.luau.off") -and [IO.File]::Exists("$nVise\plugins\testplug.asi.off") -and -not [IO.File]::Exists("$nVise\packages\mypkg\vise.mod.json") -and [IO.File]::Exists("$nVise\.packs\pkg-mod.off\packages\mypkg\vise.mod.json") -and -not $f1SeesOff.On) 'off disables script (.off), plugin (.off), and VISE package (.packs stash), and F1/Native list sees it off'

    # Update while switched OFF keeps mod OFF with new v2 files!
    $rUpdOff = Install-BrowseMod -Mod $radioV2 -State (Get-NativeModsNow).State -StagingBaseDir $stageBase -ApiBaseUrl $baseUrl -WebBaseUrl $baseUrl -TestHosts @('127.0.0.1')
    $stAfterUpdOff = Get-BrowseModInstallStatus 'custom-radio' 'v2.0.0' (Read-InstalledBrowseMods (Get-NativeModsNow).State) (Get-NativeModsNow).State
    Test-That ($rUpdOff.Ok -and -not $stAfterUpdOff.Enabled -and $stAfterUpdOff.Tag -eq 'v2.0.0' -and [IO.File]::Exists("$nVise\scripts\CustomRadio.luau.off") -and ([IO.File]::ReadAllText("$nVise\scripts\CustomRadio.luau.off") -eq '-- radio v2 updated')) 'updating a switched-off mod updates files and keeps it off'

    # Switch pkg-mod back ON -> identical bytes
    $tOn2 = Set-BrowseModEnabled 'pkg-mod' $true (Get-NativeModsNow).State
    Test-That ($tOn2.Ok -and (Get-FileSha256Hex "$nVise\plugins\testplug.asi") -ceq $origPlugSha -and (Get-FileSha256Hex "$nVise\packages\mypkg\vise.mod.json") -ceq $origPkgSha) 'switching plugin and VISE package back on restores byte-identical files'

    # F1 toggles CustomRadio.luau back ON (direct rename on disk) -> launcher immediately sees Enabled=$true
    [IO.File]::Move("$nVise\scripts\CustomRadio.luau.off", "$nVise\scripts\CustomRadio.luau")
    [IO.File]::Move("$nVise\scripts\RadioExtra.luau.off", "$nVise\scripts\RadioExtra.luau")
    $stF1On = Get-BrowseModInstallStatus 'custom-radio' 'v2.0.0' (Read-InstalledBrowseMods (Get-NativeModsNow).State) (Get-NativeModsNow).State
    Test-That ($stF1On.Enabled) 'state changed by F1 on disk (.off removed) is immediately shown as On in launcher'

    # Name clash between on and off copy never overwrites player's file
    Put "$nVise\scripts\CustomRadio.luau.off" '-- player separate backup'
    $clashRes = Set-BrowseModEnabled 'custom-radio' $false (Get-NativeModsNow).State
    Test-That (-not $clashRes.Ok -and $clashRes.Clash -and ([IO.File]::ReadAllText("$nVise\scripts\CustomRadio.luau.off") -ceq '-- player separate backup') -and ([IO.File]::ReadAllText("$nVise\scripts\CustomRadio.luau") -ceq '-- radio v2 updated')) 'name clash between on and off copy refuses switch and overwrites neither file'
    [IO.File]::Delete("$nVise\scripts\CustomRadio.luau.off")

    # Toggling while game is running says it counts from the next start
    $script:runs = @(New-Running 'nxiaohu' "$native\nxiaohu.exe" 'nxiaohu.exe run')
    Invoke-BrowseModToggle $radioV2 $false
    Test-That ($ui.ModsBrowseStatusText.Text -like '*next start*' -and [IO.File]::Exists("$nVise\scripts\CustomRadio.luau.off")) 'toggling while game runs says change counts from the next start'
    $script:runs = @()

    # When VISE is switched off, mods that need VISE say "Not loaded: VISE is off" instead of looking active
    Put (Join-Path $place.Title 'menu_style.ini') "mods = 1`nvise = 0`n"
    $waitKey = Get-BrowseModWaitKey $pkgMod (Get-NativeModsNow).State
    Test-That ($waitKey -ceq 'waits_vise') 'when VISE is off, installed mod needing VISE reports waits_vise instead of active'

    # Favourite survives catalog refresh, update, AND removing the mod!
    Invoke-BrowseModRemove $radioV2
    $favsAfterRemove = Read-ModFavourites $place
    Test-That ($favsAfterRemove.ContainsKey('custom-radio')) 'favourite survives update and removing the mod'

    # Creator link opens safely via Open-WebAddress (no Start-Process!)
    $script:WebAddressesNoted = @(); $script:BrowseOpenAt = $null
    Open-BrowseSafeUrl 'https://github.com/modder1/mod1'
    Open-BrowseSafeUrl 'http://evil.invalid/x'
    Open-BrowseSafeUrl 'file:///C:/Windows/notepad.exe'
    Test-That (($script:WebAddressesNoted -join '|') -ceq 'https://github.com/modder1/mod1' -and -not $script:started.Count) 'only safe https URLs open via Open-WebAddress and Start-Process is never called'

    # ---- 12f. The way the real window goes: every download in the background, its end on the window's thread (Start-Background, Invoke-JobPump) ----
    # (With $SelfTest or without a window the same functions go another way, in one piece. Only here are the blocks run that follow a background job.)
    $asWas = $SelfTest, $window, $script:BrowseTestOverrides, $script:BrowseCatalog
    $SelfTest = $false; $window = [pscustomobject]@{ IsVisible = $true }
    $script:Jobs = New-Object System.Collections.ArrayList; $script:JobTimer = $null
    $script:BrowseBusy = $false; $script:BrowseAccepted = $true; $script:BrowseDetailMod = $null; $script:runs = @()
    $script:BrowseCatalogRefreshing = $false; $script:BrowseImageActive = 0; $script:BrowseImagePending = @{}; $script:BrowseImageQueue.Clear()
    $asWait = { $until = (Get-Date).AddSeconds(40); while ($script:Jobs.Count -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 30; Invoke-JobPump }; $script:Jobs.Count -eq 0 }
    $asAsks = New-Object System.Collections.Generic.List[string]
    $asConfirm = ${function:Confirm-NativeMods}
    function Confirm-NativeMods([string]$Text) { $asAsks.Add($Text); return $true }
    $asZip = {
        param([string]$Repo, [string]$Tag, [string]$File, [hashtable]$What)
        $at = Join-Path $srvDir "as-$Tag-$File"
        if ($What.Count -eq 1 -and $What.ContainsKey($File)) { Put $at $What[$File] } else { New-TestZip $at $What }
        $routes["/repos/$Repo/releases/tags/$Tag"] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ assets = @(@{ name = $File; browser_download_url = "$baseUrl/dl/$Repo/$Tag/$File" }) } | ConvertTo-Json -Depth 4)) }
        $routes["/dl/$Repo/$Tag/$File"] = @{ Type = 'application/octet-stream'; Bytes = [IO.File]::ReadAllBytes($at) }
        return @{ type = 'github'; repo = $Repo; asset = "^$([regex]::Escape($File))`$"; tag = $Tag; sha256 = (Get-FileSha256Hex $at); size = (New-Object IO.FileInfo($at)).Length }
    }
    $asEntry = { param([string]$Id, [string]$Name, $Source, $Install) @{ id = $Id; name = $Name; author = 'tester'; summary = "$Name does it."; category = 'gameplay'; source = $Source; needs = @(); install = @($Install); works = 'tested' } }
    $asLib = { param([string]$Words) New-TestLibrary @('KERNEL32.dll') $Words }
    $asLib1 = & $asLib 'shared library, first'; $asLib2 = & $asLib 'shared library, second'
    $asOne1 = & $asZip 'as/one' 'v1' 'one.zip' @{ 'AsOne.dll' = (& $asLib 'one, first'); 'AsShared.dll' = $asLib1; 'AsOld.dll' = (& $asLib 'gone later') }
    $asOne2 = & $asZip 'as/one' 'v2' 'one.zip' @{ 'AsOne.dll' = (& $asLib 'one, second'); 'AsShared.dll' = $asLib1 }
    $asTwo1 = & $asZip 'as/two' 'v1' 'two.zip' @{ 'AsTwo.dll' = (& $asLib 'two'); 'AsShared.dll' = $asLib2 }
    $asBare = & $asZip 'as/bare' 'v1' 'AsBare.dll' @{ 'AsBare.dll' = (& $asLib 'one file, no zip') }
    $asList = {
        param([string]$Day, $One)
        $routes['/catalog-async.json'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ version = 1; updated = $Day; mods = @(
                        (& $asEntry 'as-one' 'As One' $One @{ from = '*.dll'; to = 'mods' }), (& $asEntry 'as-two' 'As Two' $asTwo1 @{ from = '*.dll'; to = 'mods' }), (& $asEntry 'as-bare' 'As Bare' $asBare @{ from = 'AsBare.dll'; to = 'mods' })
                    ) } | ConvertTo-Json -Depth 8)) }
    }
    $asMod = { param([string]$Id) @($script:BrowseCatalog.Mods | Where-Object { $_.Id -ceq $Id })[0] }
    $asSays = { param([string]$Key, [object[]]$With) $ui.ModsBrowseStatusText.Text -ceq (Get-BrowseModsText $Key $With 'en') }
    $script:BrowseTestOverrides = @{ ApiBaseUrl = $baseUrl; WebBaseUrl = $baseUrl; TestHosts = @('127.0.0.1'); CatalogUrl = "$baseUrl/catalog-async.json" }

    # Refresh list: the new list is shown at once, and the button works again after it.
    & $asList '2099-01-01' $asOne1
    $script:BrowseCategory = 'all'; $ui.ModsBrowseSearch.Text = ''; foreach ($c in 'ModsBrowseOneClickChk', 'ModsBrowseHideUnsureChk', 'ModsBrowseFavsChk') { $ui[$c].IsChecked = $false }
    Start-BrowseCatalogRefresh -Manual
    $asRan = $script:Jobs.Count; $asOk = & $asWait
    Test-That ($asRan -eq 1 -and $asOk -and $script:BrowseCatalog.Updated -ceq '2099-01-01' -and $ui.ModsBrowseCardsHost.Children.Count -eq 3 -and (& $asSays 'refresh_ok' @(3))) "in the background: a refreshed list is the one that is shown ($($script:BrowseCatalog.Updated), $($ui.ModsBrowseCardsHost.Children.Count) cards)"
    Test-That (-not $script:BrowseCatalogRefreshing -and $ui.ModsBrowseRefreshBtn.IsEnabled) 'in the background: the list can be refreshed again'

    # Pictures: more than are fetched at once, two that wait for the same one, and one that comes too late for its page.
    $asPics = @(1..5 | ForEach-Object { $routes["/as$_.png"] = $routes['/thumb.png']; @{ Url = "$baseUrl/as$_.png"; Img = (New-Object Windows.Controls.Image); Box = (New-Object Windows.Controls.Border) } })
    $asPics += @{ Url = "$baseUrl/as1.png"; Img = (New-Object Windows.Controls.Image); Box = (New-Object Windows.Controls.Border) }
    foreach ($p in $asPics) { Request-BrowseCardImage $p.Url $p.Img $p.Box }
    $routes['/as9.png'] = $routes['/thumb.png']; $asLate = New-Object Windows.Controls.Image
    Request-BrowseCardImage "$baseUrl/as9.png" $asLate $null; Request-BrowseCardImage "$baseUrl/none.png" (New-Object Windows.Controls.Image) $null
    $asLate.Tag = 'the next page'
    $asOk = & $asWait
    $asSeen = @($asPics | Where-Object { $_.Img.Source }).Count
    Test-That ($asOk -and $asSeen -eq 6 -and -not $asLate.Source -and $script:BrowseImageActive -eq 0 -and $script:BrowseImagePending.Count -eq 0 -and $script:BrowseImageQueue.Count -eq 0) "in the background: every picture is shown, and none on a page that shows another mod by now ($asSeen of 6, $($script:BrowseImageActive) under way)"

    # Install: said with its name, and the switch it needs is offered.
    $asMenu = Join-Path $place.Title 'menu_style.ini'; if ([IO.File]::Exists($asMenu)) { [IO.File]::Delete($asMenu) }
    $asAsks.Clear(); Start-BrowseModInstall (& $asMod 'as-one'); $asBusy = $script:BrowseBusy
    $asOk = & $asWait
    Test-That ($asBusy -and $asOk -and -not $script:BrowseBusy -and [IO.File]::Exists("$nMods\AsOne.dll") -and (& $asSays 'installed_ok' @('As One', 'v1'))) "in the background: an install says what it installed ($($ui.ModsBrowseStatusText.Text))"
    Test-That ($asAsks.Count -eq 1 -and $asAsks[0] -ceq (Get-BrowseModsText 'ask_enable_mods' @() 'en') -and (Get-NativeModsNow).State.Plain) "in the background: Load mods is offered after it and switched on ($($asAsks -join ' | '))"
    $asTexts = @($ui.ModsBrowseCardsHost.Children | ForEach-Object { $_.Child.Children } | ForEach-Object { if ($_ -is [Windows.Controls.StackPanel]) { $_.Children } } | ForEach-Object { if ($_ -is [Windows.Controls.WrapPanel]) { $_.Children } } | Where-Object { $_ -is [Windows.Controls.Button] } | ForEach-Object { [string]$_.Content })
    Test-That ($asTexts -contains 'Remove' -and @($asTexts | Where-Object { $_ -eq 'Install' }).Count -eq 2) "in the background: its card has Remove in place of Install ($($asTexts -join ', '))"

    # Update to a newer tag, from a list that came in the meantime.
    & $asList '2099-01-02' $asOne2
    Start-BrowseCatalogRefresh -Manual; $null = & $asWait
    $asSt = Get-BrowseModInstallStatus 'as-one' (& $asMod 'as-one').Tag (Read-InstalledBrowseMods (Get-NativeModsNow).State) (Get-NativeModsNow).State
    Start-BrowseModInstall (& $asMod 'as-one') -IsUpdate; $asOk = & $asWait
    $asNow = Read-InstalledBrowseMods (Get-NativeModsNow).State
    Test-That ($asSt.HasUpdate -and $asOk -and $asNow.Installed['as-one'].tag -ceq 'v2' -and (Get-FileSha256Hex "$nMods\AsOne.dll") -ceq (@($asNow.Installed['as-one'].files | Where-Object { $_.rel -eq 'AsOne.dll' })[0].sha256) -and -not [IO.File]::Exists("$nMods\AsOld.dll") -and (& $asSays 'updated_ok' @('As One', 'v2'))) "in the background: an update to a newer version ($($ui.ModsBrowseStatusText.Text))"

    # One that fails says why, and leaves the page usable.
    $asKept = $routes['/dl/as/two/v1/two.zip']; $routes['/dl/as/two/v1/two.zip'] = @{ Type = 'application/octet-stream'; Bytes = [byte[]](1, 2, 3) }
    Start-BrowseModInstall (& $asMod 'as-two'); $asOk = & $asWait; $routes['/dl/as/two/v1/two.zip'] = $asKept
    Test-That ($asOk -and -not $script:BrowseBusy -and -not [IO.File]::Exists("$nMods\AsTwo.dll") -and (& $asSays 'install_failed' @((Get-BrowseModsText 'hash_mismatch' @() 'en')))) "in the background: a wrong download is refused in words ($($ui.ModsBrowseStatusText.Text))"

    # What runs in the background has a runspace of its own: each function and each $BrowseMods... value that is used there has to be handed over.
    $asFns = @{}
    foreach ($f in 'launcher-mods.ps1', 'launcher-native.ps1', 'launch-checks.ps1') { foreach ($d in $trees[$f].FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] }, $true)) { if (-not $asFns[$d.Name]) { $asFns[$d.Name] = $d } } }
    $asShort = @(); $asLists = 0
    foreach ($gf in $trees['launcher-gui.ps1'].FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -match 'Browse|Builtin' }, $true)) {
        foreach ($a in $gf.FindAll({ param($n) $n -is [Management.Automation.Language.AssignmentStatementAst] -and $n.Left.Extent.Text -eq '$fnList' }, $true)) {
            $asLists++
            $have = @($a.Right.FindAll({ param($n) $n -is [Management.Automation.Language.StringConstantExpressionAst] }, $true) | ForEach-Object { $_.Value })
            $vals = @($gf.FindAll({ param($n) $n -is [Management.Automation.Language.HashtableAst] }, $true) | ForEach-Object { $_.KeyValuePairs } | ForEach-Object { $_.Item1.Extent.Text } | Where-Object { $_ -like 'BrowseMods*' })
            foreach ($h in $have) {
                if (-not $asFns[$h]) { $asShort += "$h is no function"; continue }
                foreach ($c in $asFns[$h].FindAll({ param($n) $n -is [Management.Automation.Language.CommandAst] }, $true)) { $n = $c.GetCommandName(); if ($n -and $asFns[$n] -and $n -notin $have -and $n -notin 'Get-LauncherText') { $asShort += "$($gf.Name): $h calls $n" } }
                foreach ($v in $asFns[$h].FindAll({ param($n) $n -is [Management.Automation.Language.VariableExpressionAst] -and $n.VariablePath.UserPath -like 'BrowseMods*' }, $true)) { if ($v.VariablePath.UserPath -notin $vals) { $asShort += "$($gf.Name): $h reads `$$($v.VariablePath.UserPath)" } }
            }
        }
    }
    $asClosures = @([regex]::Matches((($gui | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] -and $_.Name -match 'Browse|Builtin' } | ForEach-Object { $_.Extent.Text }) -join "`n"), '\}\.GetNewClosure\(\)')).Count
    Test-That ($asLists -ge 5 -and -not $asShort.Count) "in the background: all that is used there is handed over ($asLists lists; $(@($asShort | Select-Object -Unique | Select-Object -First 6) -join '; '))"
    Test-That ($asClosures -eq 0) 'no end of a background job is a closure: its $script: would be its own'

    # ---- 12g. A mod that is one file, and two mods that bring the same library ----
    Start-BrowseModInstall (& $asMod 'as-bare'); $asOk = & $asWait
    Test-That ($asOk -and [IO.File]::Exists("$nMods\AsBare.dll") -and (& $asSays 'installed_ok' @('As Bare', 'v1'))) "a release that is one .dll and no zip is installed ($($ui.ModsBrowseStatusText.Text))"

    Start-BrowseModInstall (& $asMod 'as-two'); $asOk = & $asWait
    $asHash = { param([string]$Path) if ([IO.File]::Exists($Path)) { Get-FileSha256Hex $Path } else { '' } }
    $asOf = { param([string]$Id, [string]$Rel) @((Read-InstalledBrowseMods (Get-NativeModsNow).State).Installed[$Id].files | Where-Object { $_.rel -eq $Rel })[0].sha256 }
    $asStat = { param([string]$Id) $n = Get-NativeModsNow; Get-BrowseModInstallStatus $Id '' (Read-InstalledBrowseMods $n.State) $n.State }
    Test-That ($asOk -and (& $asHash "$nMods\AsShared.dll") -ceq (& $asOf 'as-two' 'AsShared.dll') -and (& $asHash "$nMods\AsShared.dll") -cne (& $asOf 'as-one' 'AsShared.dll') -and -not (& $asStat 'as-one').ChangedByYou) 'of two that bring one library the later one is there, and that is no change of the player''s'

    Invoke-BrowseModToggle (& $asMod 'as-two') $false
    Test-That ([IO.File]::Exists("$nMods\AsTwo.dll.off") -and [IO.File]::Exists("$nMods\AsShared.dll") -and -not (& $asStat 'as-two').Enabled -and (& $asStat 'as-one').Enabled) 'switching one of them off leaves the library to the other'
    Invoke-BrowseModToggle (& $asMod 'as-one') $false
    Test-That ([IO.File]::Exists("$nMods\AsShared.dll.off") -and -not [IO.File]::Exists("$nMods\AsShared.dll") -and -not (& $asStat 'as-one').Enabled) 'with both off the library is off, too'
    Invoke-BrowseModToggle (& $asMod 'as-two') $true; Invoke-BrowseModToggle (& $asMod 'as-one') $true
    Test-That ([IO.File]::Exists("$nMods\AsShared.dll") -and (& $asStat 'as-one').Enabled -and (& $asStat 'as-two').Enabled) 'and both come back with it'

    Invoke-BrowseModRemove (& $asMod 'as-two')
    Test-That (-not [IO.File]::Exists("$nMods\AsTwo.dll") -and (& $asHash "$nMods\AsShared.dll") -ceq (& $asOf 'as-one' 'AsShared.dll') -and (& $asStat 'as-one').Enabled -and -not (& $asStat 'as-one').MissingFiles.Count) 'removing one of them gives the other its own library back'
    Start-BrowseModInstall (& $asMod 'as-two'); $null = & $asWait
    Invoke-BrowseModRemove (& $asMod 'as-one')
    Test-That (-not [IO.File]::Exists("$nMods\AsOne.dll") -and (& $asHash "$nMods\AsShared.dll") -ceq (& $asOf 'as-two' 'AsShared.dll')) 'and the other way round it stays as it is'
    Invoke-BrowseModRemove (& $asMod 'as-two')
    Test-That (-not [IO.File]::Exists("$nMods\AsShared.dll") -and -not [IO.File]::Exists("$nMods\AsTwo.dll")) 'with the last one the library goes, too'

    # ---- 12h. Folders of a mod's own: a package, a script's lib folder, VISE's profiles ----
    $asFiles = 'P-1.0/packages/super/vise.mod.json', 'P-1.0/packages/super/scripts/lib/a.luau', 'P-1.0/scripts/main.luau', 'P-1.0/scripts/lib/part.luau', 'P-1.0/profiles/1.0.2.1.json', 'P-1.0/Data Set/x.txt'
    $asRules = @(@{ From = 'P-1.0/packages/super/**'; To = 'vise/packages/super' }, @{ From = 'P-1.0/scripts/**'; To = 'vise/scripts' }, @{ From = 'P-1.0/profiles/*'; To = 'vise/profiles' }, @{ From = 'P-1.0/Data Set/**'; To = 'mods/Data Set' })
    $asPlan = Get-BrowseInstallPlan "$root\u" $asFiles $asRules (Get-NativeModsNow).State $false
    $asWent = @($asPlan.Items | ForEach-Object { "$($_.RootKind):$($_.RelPath)" }) -join '|'
    Test-That ($asPlan.Ok -and $asWent -ceq 'vise:packages\super\vise.mod.json|vise:packages\super\scripts\lib\a.luau|vise:scripts\main.luau|vise:scripts\lib\part.luau|vise:profiles\1.0.2.1.json|mods:Data Set\x.txt') "folders of a mod's own keep their names ($asWent)"
    $asNot = @('mods/..', 'mods/../x', 'vise/packages/', 'vise//x', 'data', 'mods/a/b/c/d/e', 'mods/.packs', 'vise/a:b', 'vise/a\b', 'mods/x.', 'mods/removed-1', "mods/a`nb" | Where-Object { Test-BrowseInstallTo $_ })
    Test-That (-not $asNot.Count -and (Test-BrowseInstallTo 'vise/packages/super') -and (Test-BrowseInstallTo 'mods')) "a rule cannot name a place outside of them ($($asNot -join ', '))"

    # ---- 12i. A mod of a forge site in the background: the list says it as a link that carries the release ----
    & $fgServe
    $asForgeOne = { param([string]$Site) @{ type = 'link'; url = "https://$Site/$fgProject"; oneclick = @{ type = 'forge'; host = $Site; repo = $fgProject; tag = $fgTag; asset = $fgExact; sha256 = $fgSha; size = $fgSize } } }
    $asForgeJson = @{ version = 1; updated = '2099-01-03'; mods = @(
            (& $asEntry 'as-forge' 'As Forge' (& $asForgeOne 'git.gtahub.st') @{ from = 'worldsmith.dll'; to = 'mods' }), (& $asEntry 'as-elsewhere' 'As Elsewhere' (& $asForgeOne 'codeberg.org') @{ from = 'worldsmith.dll'; to = 'mods' })
        ) } | ConvertTo-Json -Depth 8
    $routes['/catalog-async.json'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes($asForgeJson) }
    $script:BrowseTestOverrides.ForgeBaseUrl = $baseUrl
    Start-BrowseCatalogRefresh -Manual; $asOk = & $asWait
    $asForge = & $asMod 'as-forge'; $asElse = & $asMod 'as-elsewhere'
    $asTexts = @($ui.ModsBrowseCardsHost.Children | ForEach-Object { $_.Child.Children } | ForEach-Object { if ($_ -is [Windows.Controls.StackPanel]) { $_.Children } } | ForEach-Object { if ($_ -is [Windows.Controls.WrapPanel]) { $_.Children } } | Where-Object { $_ -is [Windows.Controls.Button] } | ForEach-Object { [string]$_.Content })
    Test-That ($asOk -and $asForge.OneClick -and $asForge.Source.Type -ceq 'forge' -and -not $asElse.OneClick -and $asElse.Source.Type -ceq 'link' -and (($asTexts | Sort-Object) -join ',') -ceq 'Install,Open page') "in the background: a forge mod of our list has Install, one of another site has Open page ($($asTexts -join ','))"
    Start-BrowseModInstall $asForge; $asOk = & $asWait
    Test-That ($asOk -and -not $script:BrowseBusy -and [IO.File]::Exists("$nMods\worldsmith.dll") -and (Get-FileSha256Hex "$nMods\worldsmith.dll") -ceq $fgSha -and (& $asSays 'installed_ok' @('As Forge', $fgTag))) "in the background: a forge mod is installed with one click ($($ui.ModsBrowseStatusText.Text))"
    Show-BrowseModDetail $asForge
    $asPage = @($ui.ModsBrowseDetailActions.Children | Where-Object { $_ -is [Windows.Controls.Button] -and [string]$_.Tag -ceq "https://git.gtahub.st/$fgProject" })
    Test-That ($asPage.Count -eq 1 -and [string]$asPage[0].Content -ceq (Get-BrowseModsText 'btn_creator_page' @() 'en')) 'the page of a forge mod still opens the page its link names'
    Click $ui.ModsBrowseDetailBack
    Invoke-BrowseModRemove $asForge
    $asOldSays = & $fgOld $asForgeJson
    Test-That (-not [IO.File]::Exists("$nMods\worldsmith.dll") -and $asOldSays.Ok -and $asOldSays.Catalog.Mods.Count -eq 2 -and -not @($asOldSays.Catalog.Mods | Where-Object { $_.Source.Type -cne 'link' -or $_.OneClick }).Count) "launcher 4.2.4 shows both entries of that list as links ($($asOldSays.Error))"

    # ---- 12j. Megabytes on the page while a file comes, and Cancel (the button under the bar) ----
    $asBig = New-Object byte[] 700KB; (New-Object Random 7).NextBytes($asBig)
    $asSlow = & $asZip 'as/slow' 'v1' 'AsSlow.dgtex' @{ 'AsSlow.dgtex' = $asBig }
    $routes['/catalog-async.json'] = @{ Type = 'application/json'; Bytes = $utf8.GetBytes((@{ version = 1; updated = '2099-01-04'; mods = @((& $asEntry 'as-slow' 'As Slow' $asSlow @{ from = 'AsSlow.dgtex'; to = 'mods/textures' })) } | ConvertTo-Json -Depth 8)) }
    Start-BrowseCatalogRefresh -Manual; $null = & $asWait
    $asSlowMod = & $asMod 'as-slow'
    $asHidden = $ui.ModsBrowseCancelBtn.Visibility -eq 'Collapsed'
    $routes['/dl/as/slow/v1/AsSlow.dgtex'].SlowMs = 40
    Start-BrowseModInstall $asSlowMod
    $asShown = $ui.ModsBrowseCancelBtn.Visibility -eq 'Visible' -and $ui.ModsBrowseCancelBtn.IsEnabled -and [string]$ui.ModsBrowseCancelBtn.Content -ceq 'Cancel'
    # (No pump here: the job goes on in its own runspace, and says on the shared table how far it is.)
    $asUntil = (Get-Date).AddSeconds(30); $asMb = ''
    while ((Get-Date) -lt $asUntil -and $asMb -notmatch ' of \d+ MB$') { Start-Sleep -Milliseconds 20; $asMb = [string]$script:BrowseSyncProgress['Text'] }
    $asStage = [string]$script:BrowseSyncProgress['Stage']
    $asNum = $script:BrowseSyncProgress['Num']
    $asLine = Get-BrowseProgressText @{ Stage = 'download'; Text = 'English words of the job'; Num = @{ Name = 'KZIOX Real'; GotMb = 5; OfMb = 862 } } 'en'
    $asLines = @('resolve', 'verify', 'unpack', 'place', 'done' | ForEach-Object { Get-BrowseProgressText @{ Stage = $_; Text = 'as the job said it'; Num = @{ Name = 'KZIOX Real'; GotMb = 5; OfMb = 862 } } 'en' }) -join ' | '
    Click $ui.ModsBrowseCancelBtn
    $asOk = & $asWait
    $asParts = @(Get-ChildItem -LiteralPath (Join-Path $place.Data 'mods-staging') -Force -ErrorAction SilentlyContinue)
    Test-That ($asHidden -and $asShown -and $asStage -ceq 'download' -and $asMb -ceq (Get-BrowseModsText 'downloading_mb' @('As Slow', 0, 1) 'en') -and $asNum.Name -ceq 'As Slow' -and $asNum.OfMb -eq 1) "in the background: Cancel stands under the bar while a mod is installed, and the page says megabytes while the file comes ($asMb; $asStage)"
    Test-That ($asOk -and -not $script:BrowseBusy -and (& $asSays 'cancelled' @()) -and $ui.ModsBrowseCancelBtn.Visibility -eq 'Collapsed' -and -not [IO.File]::Exists("$nMods\textures\AsSlow.dgtex") -and -not $asParts.Count) "in the background: a click on Cancel ends the install, nothing is installed or kept ($($ui.ModsBrowseStatusText.Text); left: $($asParts.Count))"
    Test-That ($asLine -ceq 'Downloading KZIOX Real: 5 of 862 MB' -and $asLines -ceq 'Downloading KZIOX Real... | Checking file size and SHA-256... | Installing KZIOX Real... | Installing KZIOX Real... | as the job said it') "the line under the bar is made on the page, from the numbers the job hands over ($asLine | $asLines)"
    $routes['/dl/as/slow/v1/AsSlow.dgtex'].SlowMs = 0
    Start-BrowseModInstall $asSlowMod; $asOk = & $asWait
    Test-That ($asOk -and [IO.File]::Exists("$nMods\textures\AsSlow.dgtex") -and (& $asSays 'installed_ok' @('As Slow', 'v1')) -and $ui.ModsBrowseCancelBtn.Visibility -eq 'Collapsed') "in the background: after a cancelled try the same mod is installed by the next click ($($ui.ModsBrowseStatusText.Text))"
    Invoke-BrowseModRemove $asSlowMod

    ${function:Confirm-NativeMods} = $asConfirm
    $SelfTest, $window, $script:BrowseTestOverrides, $script:BrowseCatalog = $asWas

    # ---- 13. All 11 locales check ----
    $marks = { param([string]$Text) @([regex]::Matches($Text, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join '' }
    $locFiles = @([IO.Directory]::GetFiles("$tree\locales", '*.json'))
    Test-That ($locFiles.Count -eq 12) 'all 12 locale files present'
    foreach ($lf in $locFiles) {
        $tag = [IO.Path]::GetFileNameWithoutExtension($lf)
        $m = ([IO.File]::ReadAllText($lf, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
        $bad = @($BrowseModsEnglish.Keys | Where-Object {
                $val = [string]$m."launcher.mods.browse_$_"
                -not $val -or (& $marks $val) -cne (& $marks $BrowseModsEnglish[$_])
            })
        $exactEn = if ($tag -eq 'en') { ([string]$m.'launcher.mods.browse_disclaimer') -ceq 'Install at your own risk. Not affiliated with Xiaohu.' } else { ([string]$m.'launcher.mods.browse_disclaimer') -cne 'Install at your own risk. Not affiliated with Xiaohu.' }
        Test-That (-not $bad.Count -and $exactEn) "$tag has all $($BrowseModsEnglish.Count) browse keys with matching marks and localized disclaimer ($($bad -join ', '))"
    }
    Test-That (-not $script:started.Count) "no external process ever started ($($script:started -join ','))"
} catch {
    Test-That $false "unhandled error: $($_.Exception.Message) at line $($_.InvocationInfo.ScriptLineNumber): $($_.InvocationInfo.Line)"
} finally {
    if ($heldLock) { try { $heldLock.Dispose() } catch { } }
    if ($listener) { try { $listener.Stop(); $listener.Close() } catch { } }
    if ($srvPs) { try { $srvPs.Stop(); $srvPs.Dispose() } catch { } }
    if ($srvRs) { try { $srvRs.Dispose() } catch { } }
    Get-ChildItem Env:XIAOHU_*, Env:VICTORY_*, Env:GTA6_* -ErrorAction SilentlyContinue | ForEach-Object { Remove-Item "Env:$($_.Name)" }
    foreach ($k in $keptEnv.Keys) { Set-Item "Env:$k" $keptEnv[$k] }
    $env:LOCALAPPDATA = $keptLocal
    if ([IO.Directory]::Exists($root)) { try { [IO.Directory]::Delete($root, $true) } catch { } }
}

if ($script:fails) { Write-Host "$($script:fails) of $($script:count) failed"; exit 1 }
Write-Host "mods-browse: ok ($($script:count))"
exit 0
