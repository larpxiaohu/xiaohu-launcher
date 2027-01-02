# Xiaohu v3 run report: REPORT.cmd, Xiaohu-Launcher.cmd and PLAY_FRAMEGEN.cmd report show this report, save victory-report.txt and copy it to the clipboard.
# Both launchers enable VICTORY_REPORT_DETAILS=1 unless explicitly set. Up to about 30 extra lines for an unfinished
# start or a failed run: startup progress, current SDK files, Application crash records and the final log lines.
# They are never cut: where a report is too long, lines above them go (Limit-ReportLines).
#
# Set XIAOHU_REPORT_DIAGNOSTICS=1 before running this report to include switch overrides,
# startup topology (XIAOHU_DIAG_TOPOLOGY=1 during play) and hitch timing (XIAOHU_HITCH_EXPLAIN=1 during play).
# The second engine, "Native", has logs of its own (data-native\logs): where it is chosen or ran in the last 14 days, up
# to 45 lines of them stand in the report too, on top where it is the chosen engine, or without a choice where its run is the newest
# one (scripts\launcher-native.ps1, Get-ReportOrder).
# What it reads: the newest run log (VICTORY_LOG_FILE / XIAOHU_LOG_FILE, else the newest *.log in
# %LOCALAPPDATA%\victory\logs such as xiaohu-v3-*.log or victory-nvidia-*.log, VICTORY_HOME\logs, or
# %LOCALAPPDATA%\xiaohu\logs / XIAOHU_HOME\logs fallback), this PC's readings (scripts\launch-checks.ps1's or
# standalone CIM fallback), and Windows' System event log for graphics driver errors (nvlddmkm), a driver that
# stopped responding (Display 4101) and unclean restarts (Kernel-Power 41, EventLog 6008) from the run's start
# to 30 minutes after its end, or to the first line of the next run's log if that came sooner.
#
# Privacy: no user name, no computer name, no e-mail address, no serial number or network name, no name of a sound
# device or of the other programs that run (but known overlays), no full path (the profile folder shows as
# %USERPROFILE%, the game's folder as its drive and <game folder>, any other path as its drive and <path>), and
# nothing from the game's own files. Every line goes through Protect-Text last. -SelfTest checks that.
#
# It never stops anything: every reading is in try/catch, and a reading that fails leaves its line out.
#
#   scripts\report.ps1                   the newest run's log
#   scripts\report.ps1 -Log <file>       that log
#   scripts\report.ps1 -SelfTest         the privacy check (exit 0 when it holds)
#   scripts\report.ps1 -Facts -Log <f>   minutes played and the causes found, as name=value (nothing is written)
param(
    [string]$Log = '',
    [string]$GameDir = '',
    # Driver errors this many minutes after the log's last line still count (a stall ends the log before Windows
    # writes its error).
    [int]$AfterMinutes = 30,
    # Not written to victory-report.txt and not put on the clipboard (tests).
    [switch]$NoSave,
    [switch]$SelfTest,
    # Only what the log proves of the run, as name=value lines, for the launcher's question "How did it run?" (Write-RunFacts).
    [switch]$Facts,
    # With -SelfTest: optional injected temporary root for all self-test writes (defaults to [IO.Path]::GetTempPath()).
    [string]$SelfTestTempRoot = '',
    # The report in UTF-8, for a reader that reads it so (the launcher's window). Without it a pipe gets the console's
    # code page, as every program expects that does not ask.
    [switch]$Utf8
)
if ($Utf8) { try { [Console]::OutputEncoding = New-Object Text.UTF8Encoding($false) } catch { } }
$ErrorActionPreference = 'Continue'
$repo = Split-Path $PSScriptRoot -Parent
$inv = [Globalization.CultureInfo]::InvariantCulture
# More names to take out (the self-test's made-up owner).
$script:ExtraNames = @()
$script:ShaderBuildDirOverride = ''
$script:CommitStateOverride = $null
$script:CommitProcessesOverride = $null
$script:CommitEvent2004Override = $null
$untaggedImage = '^victory-image-[0-9a-f]{16}\.dll$'
# How the line of a host abort begins (host_abort_line in crates\xiaohu-hle\src\modules\kernel.rs; a test there reads
# this pattern): before 3.1.10 "exits with code 3", since then "ends with exit code 3, or 0xC0000409 if ...".
$hostAbort = 'host abort \(the process (?:exits with|ends with exit) code 3'
$layerHead = "^(?:(?:VIctory|xiaohu|Xiaohu): (?:unhandled exception|host GPU failure)|$hostAbort)"
$testerDiagnostics = "$env:XIAOHU_REPORT_DIAGNOSTICS".Trim() -in '1','true','yes','on'
$details = $env:VICTORY_REPORT_DETAILS -eq '1' -or $SelfTest
try {
    $lcTop = Join-Path $PSScriptRoot 'launch-checks.ps1'
    if (Test-Path -LiteralPath $lcTop -PathType Leaf) { . $lcTop }
    $natTop = Join-Path $PSScriptRoot 'launcher-native.ps1'
    if (Test-Path -LiteralPath $natTop -PathType Leaf) { . $natTop }
} catch { }

# ---- Privacy -------------------------------------------------------------------------------------------------

# What must not show, from this PC: the names (user, computer, domain, the owner Windows was registered to) and the
# folders (profile, the game's, the launcher's). $Extra: more names (tests).
function New-PrivacyContext([string[]]$GameDirs, [string[]]$Extra = @()) {
    $names = New-Object System.Collections.Generic.List[string]
    $add = { param($n) $n = "$n".Trim(); if ($n.Length -ge 2 -and -not $names.Contains($n)) { $names.Add($n) } }
    foreach ($n in @($env:USERNAME, $env:COMPUTERNAME, $env:USERDOMAIN, $env:LOGONSERVER -replace '^\\+', '')) { & $add $n }
    try { & $add ([Environment]::UserName); & $add ([Environment]::MachineName) } catch { }
    try {
        $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
        foreach ($n in @($cv.RegisteredOwner, $cv.RegisteredOrganization)) {
            if ("$n" -and "$n" -notmatch '^(user|owner|windows user|microsoft)$') { & $add $n }
        }
    }
    catch { }
    try { if ($env:USERPROFILE) { & $add (Split-Path $env:USERPROFILE -Leaf) } } catch { }
    # The account's full name (a real name), whole and each word of 3 letters or more.
    try {
        $u = "$env:USERNAME" -replace "'", "''"
        $acct = Get-CimInstance Win32_UserAccount -Filter "Name='$u' AND LocalAccount=True" -OperationTimeoutSec 3 -ErrorAction Stop | Select-Object -First 1
        if ($acct -and "$($acct.FullName)".Trim()) {
            & $add $acct.FullName
            foreach ($w in ("$($acct.FullName)" -split '\s+')) { if ($w.Length -ge 3) { & $add $w } }
        }
    }
    catch { }
    # The name the last sign-in was shown with, and an online account's part before the @.
    try {
        $lo = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Authentication\LogonUI' -ErrorAction Stop
        foreach ($n in @($lo.LastLoggedOnDisplayName, (("$($lo.LastLoggedOnUser)" -split '\\')[-1] -split '@')[0])) {
            & $add $n
            foreach ($w in ("$n" -split '\s+')) { if ($w.Length -ge 3) { & $add $w } }
        }
    } catch { }
    try { & $add ([Net.Dns]::GetHostName()) } catch { }
    foreach ($n in $Extra) { & $add $n }
    # As a name with a space, or a long one, can stand elsewhere: Jane%20Doe, JANEDO~1.
    foreach ($n in @($names)) {
        if ($n -match ' ') { & $add ($n -replace ' ', '%20') }
        $short = $n -replace '[^A-Za-z0-9]', ''
        if ($short.Length -ge 6 -and ($n.Length -gt 8 -or $n -match ' ')) { foreach ($i in 1..4) { & $add "$($short.Substring(0, 6))~$i" } }
    }
    # Words our own lines are full of, some of which are names too ("Max", "Mark"): taken out only as a name is
    # written, with a capital, for the report has to stay readable.
    $words = 'admin administrator all alt amd an and any app are as at auto base be bill bin bit box buffer build by cache call can card chance chase child cl cold compute copy cpu dan data date day debug default desktop dev device dir disk display do dx end err error fast file fps frame free from game gamer gb gen gpu grant guest guard hash heap home host id in info input intel is it kb key la lane laptop last lee light line list load local lock log long low main make mark mask max may mb me mean media memory menu min mode ms my name new no none not nvidia of off old on one or out own owner page pass pat path pc pipeline play player pool power present public queue radeon ram ray read ready render rest rich rob root run save scale set shader short size slow start steam step stream system table temp test texture the thread tick time title to total trace true uma unit up update upload use user users value version view wait warm warn wave wide will win window windows with work worker world write xbox xiaohu victory yes' -split ' '
    # People are called by some of them: with a capital these go also where Windows has the name without one.
    foreach ($n in @($names)) {
        if ($n -in 'bill', 'bin', 'chance', 'chase', 'dan', 'grant', 'lee', 'mark', 'max', 'may', 'pat', 'ram', 'ray', 'rich', 'rob', 'uma', 'will') {
            & $add ($n.Substring(0, 1).ToUpperInvariant() + $n.Substring(1).ToLowerInvariant())
        }
    }
    # Folders, the longest first (a folder inside another is replaced before it).
    $folders = New-Object System.Collections.Generic.List[object]
    $addDir = { param($p, $as) $p = "$p".Trim().Trim('"').TrimEnd('\'); if ($p.Length -ge 3) { $folders.Add([pscustomobject]@{ Path = $p; As = $as }) } }
    foreach ($g in $GameDirs) {
        try {
            if ("$g".Trim()) { $full = [IO.Path]::GetFullPath("$g".Trim().Trim('"')); & $addDir $full ("$([IO.Path]::GetPathRoot($full))".TrimEnd('\') + '\<game folder>') }
        }
        catch { }
    }
    & $addDir $repo '<launcher folder>'
    & $addDir $env:LOCALAPPDATA '%LOCALAPPDATA%'
    & $addDir $env:APPDATA '%APPDATA%'
    & $addDir $env:TEMP '%TEMP%'
    & $addDir $env:USERPROFILE '%USERPROFILE%'
    $sorted = @($folders | Sort-Object { $_.Path.Length } -Descending)
    $byLength = @($names | Sort-Object Length -Descending)
    # What the line of a log must hold for Protect-Text to change anything in it (scripts\tester.ps1).
    $look = '[\\/@\x1b]|in effect: |settings: |^Layer:|^Tail: |Error: preparing|endpoint|wasapi|audio: |pads: |sound: |haptics: |generic pad|playstation pad|flight stick|(?:name|pad)=|profile \d+ of |\{0\.0\.|dev_|pid[_&]|subsys_|largest now: |event 2004: |serial|ssid|gamertag|xuid|account|hostname|(?:user|computer|machine|network|host)[ _]?name|e-?mail|mac[ _]address|(?:[0-9a-f]{2}[:-]){5}|(?:desktop|laptop|win)-'
    foreach ($n in $byLength) { $look += '|' + ([regex]::Escape($n) -replace '[^\x00-\x7F]+', '[^\x00-\x7F?]+') }
    return @{ Names = $byLength; Folders = $sorted; Words = $words; Look = $look }
}

# One line with the private parts taken out (see the top). Never throws: a line it cannot clean is dropped.
# (scripts\tester.ps1 takes this function and New-PrivacyContext out of this file: they use nothing else of it.)
function Protect-Text([string]$Text, $Ctx) {
    try {
        $t = "$Text"
        if ($t -match 'in effect: (?:unknown_settings|switches|changed):|settings: .* line \d+: unknown key ') {
            return '<see settings summary>'
        }
        # (A colour code's last letter would stand before a name as if it were of the same word.)
        if ($t.IndexOf([char]27) -ge 0) { $t = $t -replace '\x1b\[[0-9;]*[^0-9;]?', '' }
        # What tells one device from another of its kind, the names of sound devices ("Sam's AirPods") and of the
        # programs that use the most memory (their sizes stay).
        $t = [regex]::Replace($t, '(?i)((?:pid[_&]|subsys_)[^\s\\/#"'',]*(?:[\\/]+|#))(?![<{])[^\s\\/#"'',]+', '$1<device>')
        $t = [regex]::Replace($t, '(?i)(dev_)[0-9a-f]{12}(?![0-9a-f])', '$1<device>')
        $t = [regex]::Replace($t, '\{0\.0\.[^{}]*\}\.\{[^{}]*\}', '<device>')
        # (The fields our sound code tells a device's name under, in quotes or not: wasapi.rs, spatial_fallback.rs.)
        if ($t -match '(?i)endpoint|wasapi|audio: ') {
            $t = [regex]::Replace($t, '(?i)(?<=\s(?:name|endpoint)=)(?=\S)(?!<|"<unknown>")(?:"(?:[^"\\]|\\.)*(?:"|$))?.*?(?=\s[A-Za-z_]\w{2,}=|$)', '<sound device>')
        }
        # The same names in Native's logs, where they stand in the middle of a sentence (native\crates\xiaohu-native-sound:
        # endpoint.rs, watched.rs). The kind of device stays: "<headphones>", "<speakers>", else "<sound device>".
        $kind = {
            param($name)
            if ($name -match '(?i)virtual|vb-audio|voicemeeter|steam streaming|sonar') { '<virtual sound device>' }
            elseif ($name -match '(?i)^\W*(speakers|headphones|headset)\b') { '<' + $Matches[1].ToLowerInvariant() + '>' }
            elseif ($name -match '(?i)nvidia high definition|amd high definition|hdmi|displayport') { '<sound of a screen>' }
            else { '<sound device>' }
        }
        if ($t -match '\bsound: (.+)$' -and $t -notmatch 'host sound: ') {
            $at = $t.Length - $Matches[1].Length
            $says = $Matches[1]
            # (As far as the last of these words: a name may have some of them in it.)
            $tail = '(?= \(form | in stereo\b| takes (?:no )?sound\b| has taken no sound\b| asks for sound and )'
            $new = [regex]::Replace($says, "^(no spatial sound on the output Windows names, |plays on (?!the output Windows names))?(?!<)(.+)$tail", { param($m)
                    $m.Groups[1].Value + (& $kind $m.Groups[2].Value) + $(if ($m.Groups[1].Value -match '^plays on ' -and $m.Groups[2].Value -match ' instead$') { ' instead' })
                })
            # A line of these two files that is none we know, and not one of their own sentences, may have a name in it as well.
            if ($new -ceq $says -and $t -match 'xiaohu_native_sound::(?:endpoint|watched)\b' -and $says -notmatch '^(?:<|plays on (?:the output Windows names|<)|no spatial sound on the output Windows names, <|the output Windows names |that is the controller''s own speaker|Windows does not tell |none of \d+ outputs |another output than |the game )') { $new = '<left out>' }
            $t = $t.Substring(0, $at) + $new
        }
        # A pad's name stays where it says no more than the kind of pad ("Sam's pad" does).
        $padName = { param($m)
            $own = @($m.Groups[2].Value -split '[^\p{L}\p{N}]+' | Where-Object { $_ -notmatch '^(?:[A-Za-z]?|\d+|8bitdo|adaptive|bluetooth|controller|deck|dualsense|dualshock|edge|elite|f[37]10|for|gamepad|hid|joystick|logitech|microsoft|nintendo|one|playstation|pro|ps[345]|series|sony|steam|switch|usb|virtual|windows|wireless|xbox|xinput)$' })
            if ($own.Count) { $m.Groups[1].Value + '<pad>' } else { $m.Value }
        }
        $t = [regex]::Replace($t, '(?i)(host pads: (?:dis)?connected: )(?=\S)(?!<)(.+?)(?=\s[A-Za-z_]\w{2,}=|$)', $padName)
        # ... in Native's logs (native\crates\xiaohu-native-input: sdl.rs, generic.rs, playstation.rs, haptics.rs), told in the line's
        # text, or as a field of it. An output of a pad's is a sound device.
        $t = [regex]::Replace($t, '(?i)(\bpads: (?:(?:dis)?connected: |let go \([^)]*\): |the first input of |[0-9a-f]{4}:[0-9a-f]{4} is there[^:]*: ))(?=\S)(?!<)(.+?)(?=\s(?:id|slot|nintendo)=|$)', $padName)
        if ($t -match '\bhaptics: ') {
            $t = [regex]::Replace($t, '(enhancements are on for ")(?!<)(.+)(?=" and may )', { param($m) $m.Groups[1].Value + (& $kind $m.Groups[2].Value) })
            $t = [regex]::Replace($t, '(?<=\sname=)(?=\S)(?!<)(?:"(?:[^"\\]|\\.)*(?:"|$))?.*?(?=\s[A-Za-z_]\w{2,}=|$)', { param($m) & $kind $m.Value.Trim('"') })
        }
        elseif ($t -match '(?i)xiaohu_native_input|generic pad|playstation pad|flight stick') {
            $t = [regex]::Replace($t, '(?i)(\s(?:name|pad)=)(?=\S)(?!<)((?:"(?:[^"\\]|\\.)*(?:"|$))?.*?)(?=\s[A-Za-z_]\w{1,}=|$)', $padName)
        }
        # What a player calls a profile of theirs (native\crates\xiaohu-native-pc\src\player).
        $t = [regex]::Replace($t, '(\bprofile \d+ of \d+ plays \()(?!<)(.*)(?=\), with its saves in )', '$1<name>')
        if ($t -match 'largest now: |event 2004: ') {
            $size = { param($p) if ($p -match '^(?:victory|xiaohu|xiaohu-native|nxiaohu) ') { $p } elseif ($p -match ' (\d[\d.,]* [KMGT]B(?: \(at [\d:]+\))?)$') { "another program $($Matches[1])" } else { 'another program' } }
            $t = [regex]::Replace($t, '(largest now: |event 2004: )([^;]*)', { param($m) $m.Groups[1].Value + (@($m.Groups[2].Value -split ', ' | ForEach-Object { & $size $_ }) -join ', ') })
        }
        # Fields about the player or one device of theirs. (A short number is a counter of ours.)
        $field = '(?i)(?<![\w-])((?:[a-z0-9-]*_)?(?:serial|serialnumber|serial_number|ssid|bssid|gamertag|xuid|username|user_name|account|account_name|accountname|hostname|computername|computer_name|machine_name|email|e-mail|mac_address)' +
            '|serial number|mac address|(?:user|account|computer|machine|network|host) name)(["'']*\s*[=:]\s*)(?:"([^"]*)"|''([^'']*)''|([^,;"]*?)(?=\s[A-Za-z_]\w{2,}=|[,;"]|$))'
        $t = [regex]::Replace($t, $field, { param($m)
                $v = ($m.Groups[3].Value + $m.Groups[4].Value + $m.Groups[5].Value).Trim()
                if ($v -match '^(?:\d{0,5}|true|false|none|yes|no|on|off|unknown|<.*)$') { return $m.Value }
                $m.Groups[1].Value + $m.Groups[2].Value + '<left out>'
            })
        # A slash that is left once the paths are out may be of a path that begins with any folder's name. What is not:
        # masked paths, " / " between two things, and numbers, units, switches and words of our own beside each other
        # (12/40, draws/frame, done/count, speakers/headphones). The lines of errors have to stay readable.
        $slashLeft = {
            param($s)
            $s = $s -replace '(?i)(?<![\w.)\]])[\\/]+(?:Users|home)[\\/]+<user>(?:[\\/]+<path>)?', '' -replace '[\\/]+<(?:path|game folder)>', '' -replace '(?<=^|\s)/(?=\s|$)', ''
            $w = '(?:0x[0-9a-f]+|[?\d][\d.,]*[a-z%]{0,3}|(?:xiaohu|victory)_\w+(?:=\w+)?|[kmgt]?i?b|a|alpha|and|all|arrays|auto|barrier|bytes|calls?|card|clamp|clear|commit|compute|copies|count|cpu|crash|d3d|default|defaults|depth|disable|disabled|dlaa|dlss|done|draws?|driver|ds4|dualsense|dxvk-nvapi|env|environment|errors|evict|f|failed|format|frames?|fsr|gpu|graphics|h|hang|headphones|heap|i|index|inf|init|inline|intrusive|km|lists?|longest|max|mean|median|memory|mesh|min|mode|ms|n|nan|native|none|ns|o|off|on|oom|opaque|or|paging|partial|passe?s?|peak|pipeline|plane|presents|probe|proton|read|refused|render|s|same|sample|scattering|second|sent|shader|skip|speakers|sum|table|total|trail|uav|unknown|unorm|upscaler?|urgent|us|volumes|warnings|watch|windows|wine|write|xess)'
            ($s -replace "(?i)(?<![\w\\/.-])$w(?:/$w)+(?![\w\\/-])", '') -match '[\\/]'
        }
        # Scrub exception detail separately so a path cannot consume its closing bracket.
        if ($t.StartsWith('Layer:') -and $t -match '^(Layer: +0x[\da-f]{8} at .+?) ([(\[])(.*)([)\]])$') {
            $prefix = $Matches[1]; $open = $Matches[2]; $inside = $Matches[3]; $close = $Matches[4]
            $inside = Protect-Text $inside $Ctx
            if (& $slashLeft $inside) { $inside = '<path in detail>' }
            $t = "$prefix $open$inside$close"
        }
        # Older loader errors printed the full path. Keep the DLL leaf through masking.
        $t = $t -replace '(?i)(\bError: preparing )[^"\r\n]*?[\\/]([^\\/:*?"<>|\r\n]+\.dll)(?=: |$)', '$1<path> $2'
        # Known folders, written with either slash (and Rust's doubled backslashes).
        foreach ($f in $Ctx.Folders) {
            $pat = [regex]::Escape($f.Path) -replace '\\\\', '(?:\\{1,2}|/)'
            # (Not before a space: "My Copy (v1) Backup" is another folder, taken out below as a path.)
            $t = [regex]::Replace($t, $pat + '(?=$|[\\/''"),;:])', $f.As.Replace('$', '$$'), 'IgnoreCase')
        }
        # Nothing of what is in the game's folder (its files' names), nor of any other path: quoted paths whole,
        # then an unquoted one from its start to the end of the line or to the first ": " (a colon cannot be in a
        # file name; folder names hold spaces). The drive or variable stays.
        # (A closing quote is one not followed by a letter or another quote, nor by more of the path and one more such
        # quote: "Sam's Saves" and "the Sams' Saves\x" stay inside.)
        $shut = '\1(?![\w\x27\x22])(?![^\x27\x22]*[\\/][^\x27\x22]*\1)'
        $t = [regex]::Replace($t, "(['""])([A-Za-z]:\\<game folder>)[\\/][^'""]*$shut", '$1$2\<path>$1')
        $t = [regex]::Replace($t, "(<game folder>)[\\/](?!<)(?:(?!: ).)*", '$1\<path>')
        $t = [regex]::Replace($t, "(['""])((?:[A-Za-z]:|%[A-Za-z_]+%)[\\/]|\\\\|//)(?!<)[^'""]+$shut", '$1$2<path>$1')
        $t = [regex]::Replace($t, "(?<![A-Za-z])([A-Za-z]:|%[A-Za-z_]+%)[\\/](?!<)(?:(?!: ).)*", '$1\<path>')
        $t = [regex]::Replace($t, "(?<![\w:\\/])(?:\\\\|//)(?!<)(?:(?!: ).)*", '\\<path>')
        $t = [regex]::Replace($t, '(?<=\b(?:file|smb):)//(?![</])(?:(?!: ).)*', '//<path>')
        # Paths without a drive: \Device\..., \Users\..., .\ and ..\ (two levels at least, so a lone \n stays).
        $t = [regex]::Replace($t, "(?<![\w<>%:\\/.])(?:\.{1,2}\\|\\(?=[^\s\\'""<>|:]+\\))(?![<\\])(?:(?!: ).)*", '\<path>')
        # A launcher-relative tail or a POSIX path must not expose its remaining folders.
        $t = [regex]::Replace($t, '(<launcher folder>)[\\/](?:(?!: ).)*', '$1\<path>')
        # Below a user's folder without a drive before it: /home/<name>/..., quoted or up to the end or a ": " with no
        # further folder behind it.
        $t = [regex]::Replace($t, '([\x22\x27\x60])([^\x22\x27\x60]*?[\\/]+(?:Users|home)[\\/]+)(?!<)[^\x22\x27\x60]*' + $shut, '$1$2<user>/<path>$1', 'IgnoreCase')
        $t = [regex]::Replace($t, '([\\/]+(?:Users|home)[\\/]+)(?!<)[^\\/]*?([\\/].*?)?(?=: (?!.*[\\/])|$)', { param($m) $m.Groups[1].Value + $(if ($m.Groups[2].Success) { '<user>/<path>' } else { '<user>' }) }, 'IgnoreCase')
        # An error's or a warning's own text with such a slash left in it is not told.
        if ($t -match '^( {11}(?:\d+x )?[\w:]+: |Pipeline (?:warning|detail): )(.+)$') {
            $lead = $Matches[1]
            if (& $slashLeft $Matches[2]) { $t = $lead + '<path in message>' }
        }
        # Lines of Native's logs and of its crashes.log ($Ctx.Native, set while they are read), and why it ended: what stands
        # before the text stays, and so do places in our own source files, for a crash is found by them.
        elseif ($Ctx.Native -and $t -match '^( {11}(?:(?:\d{4}-\d\d-\d\d \d\d:\d\d:\d\d|\S+Z?)\s+(?:TRACE|DEBUG|INFO|WARN|ERROR)\s+[\w:]+: |title said: )?|Native: +(?:ended|not started): )(.*)$') {
            $lead = $Matches[1]; $said = $Matches[2]
            $source = '(?<![\w\\/.-])(?:(?:xiaohu|cargo|rustup|crates|apps|native|truekeys)|[\\/]rustc)[\\/][\w\\/.@+-]*\.rs(?::\d+){0,2}(?![\w\\/])'
            if (& $slashLeft ($said -replace $source, '')) { $t = $lead + '<path in message>' }
        }
        if ($t.StartsWith('Layer:')) {
            $t = $t -replace '[\x00-\x1f\x7f-\x9f\u2028\u2029]', ' '
            if (& $slashLeft $t) {
                $t = $t -replace '((?:VIctory|xiaohu|Xiaohu): host GPU failure).*', '$1: <path in message>'
            }
            if ($t.Length -gt 300 -and $t -match '^Layer:.*(?:VIctory|xiaohu|Xiaohu): host GPU failure') { $t = $t.Substring(0,297) + '...' }
        }
        if ($t.StartsWith('Tail: ')) {
            $t = $t -replace '[\x00-\x1f\x7f-\x9f\u2028\u2029]', ' '
            # A relative path may start with a private folder containing spaces. Its beginning is ambiguous.
            # Keep the timestamp/target and redact the message if any path delimiters survived the known patterns.
            if (& $slashLeft $t) {
                $prefix = if ($t -match '^(Tail: \S+Z\s+(?:INFO|WARN|ERROR|DEBUG|TRACE)\s+[\w:]+: )') { $Matches[1] } else { 'Tail: ' }
                $t = $prefix + '<path in message>'
            }
        }
        $t = [regex]::Replace($t, '[\w.+%-]+@[\w-]+(?:\.[\w-]+)+', '<e-mail>')
        $t = [regex]::Replace($t, '(?<![\p{L}\p{N}])[0-9A-Fa-f]{2}([:-])(?:[0-9A-Fa-f]{2}\1){4}[0-9A-Fa-f]{2}(?![\p{L}\p{N}]|\1)', '<address>')
        # The names Windows makes up for a PC, this one or another.
        $t = [regex]::Replace($t, '(?<![\p{L}\p{N}])(?:DESKTOP|LAPTOP|WIN)-[A-Z0-9]{7,11}(?![A-Z0-9])', '<computer>', 'IgnoreCase')
        foreach ($n in $Ctx.Names) {
            $as = if ($n -eq $env:COMPUTERNAME -or $n -eq [Environment]::MachineName) { '<computer>' } else { '<user>' }
            # Whole words only; Chinese, Japanese and Korean are written without spaces around a name.
            $of = '[\p{L}\p{N}-[\u2E80-\uFFFF]]'
            $pat = [regex]::Escape($n)
            # Read with a wrong code page, letters beyond ASCII stand as others or as question marks.
            if ($n -match '[^\x00-\x7F]' -and ($n -replace '[^A-Za-z0-9]', '').Length -ge 3) { $pat = $pat -replace '[^\x00-\x7F]', '(?:[^\x00-\x7F]|\?){1,4}' }
            if ([int]$n[0] -lt 0x2E80) { $pat = "(?<!$of)$pat" }
            if ([int]$n[-1] -lt 0x2E80) { $pat += "(?!$of)" }
            if ($Ctx.Words -contains $n) {
                if ($n -cmatch '[A-Z]' -and $n -cmatch '[a-z]') { $t = [regex]::Replace($t, $pat, $as) }
            }
            else { $t = [regex]::Replace($t, $pat, $as, 'IgnoreCase') }
        }
        return $t
    }
    catch { return $null }
}

# ---- The run's log -------------------------------------------------------------------------------------------

# Whether a log file's name is one of our own Classic run logs (victory-*.log, xiaohu-*.log, play.log; excludes
# shader-build-*.log, launcher-*.log, *-native.log, and logs named after another project in the same folder).
function Test-OwnRunLogName([string]$Name) {
    if (-not $Name) { return $false }
    if ($Name -like 'shader-build-*.log' -or $Name -like 'launcher-*.log' -or $Name -like '*-native.log') { return $false }
    return [bool]($Name -match '^(?i)(?:(?:victory|xiaohu)(?:[-_.].*)?|play)\.log$')
}

# Whether a log file belongs to our own Classic program rather than another project in the same folder.
# Reads the head of the file with shared access: if stamped tracing lines are present, at least one must come from our
# own Classic crates (victory* / xiaohu*, excluding xiaohu_native*). Generic names (play.log) also need an own header or
# crate line when non-empty.
function Test-OwnRunLogFile([string]$Path, [bool]$RequireOwn = $false) {
    if (-not $Path) { return $false }
    $ownCrate = '^(?:victory|xiaohu)(?:_(?!native(?:_|::|$))[a-z0-9_]+)?(?:::|$)'
    $ownHeader = '^(?:#\s*(?:xiaohu|victory)=|(?:Xiaohu|VIctory)\b|xiaohu\s+(?:build|v\d))'
    $sawOwnCrate = $false; $sawOwnHeader = $false; $sawStamped = $false; $sawText = $false
    try {
        $fs = New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        try {
            $rd = New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)
            try {
                for ($n = 0; $n -lt 200 -and $null -ne ($raw = $rd.ReadLine()); $n++) {
                    $l = ($raw -replace '\x1b\[[0-9;]*[A-Za-z]', '').Trim()
                    if (-not $l) { continue }
                    $sawText = $true
                    if ($l -match $ownHeader) { $sawOwnHeader = $true; continue }
                    if ($l -match '^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?Z\s+(?:TRACE|DEBUG|INFO|WARN|ERROR)\s+([^\s:]+(?:::[^\s:]+)*):') {
                        $sawStamped = $true
                        if ($Matches[1] -match $ownCrate) { $sawOwnCrate = $true; break }
                    }
                    elseif ($l -match '^(?:TRACE|DEBUG|INFO|WARN|ERROR)\s+([a-z][a-z0-9_]*(?:::[a-z0-9_]+)+):') {
                        $sawStamped = $true
                        if ($Matches[1] -match $ownCrate) { $sawOwnCrate = $true; break }
                    }
                }
            } finally { $rd.Dispose() }
        } finally { $fs.Dispose() }
    } catch { return $false }
    if ($sawStamped) { return $sawOwnCrate }
    if ($RequireOwn) { return $sawOwnHeader }
    return $true
}

# The newest run log of our own Classic program, '' where none. Searches %LOCALAPPDATA%\victory\logs (xiaohu-v3-*.log,
# victory-nvidia-*.log, play.log), VICTORY_HOME\logs, and %LOCALAPPDATA%\xiaohu\logs / XIAOHU_HOME\logs fallback.
function Find-RunLog([string]$LocalAppData = $env:LOCALAPPDATA) {
    $c = @()
    foreach ($envLog in @($env:VICTORY_LOG_FILE, $env:XIAOHU_LOG_FILE)) {
        try { if ($envLog -and (Test-Path -LiteralPath $envLog -PathType Leaf)) { $fi = Get-Item -LiteralPath $envLog; if (Test-OwnRunLogFile $fi.FullName $false) { $c += $fi } } } catch { }
    }
    $dirs = if (Get-Command Get-XiaohuLogSearchDirs -ErrorAction SilentlyContinue) {
        @(Get-XiaohuLogSearchDirs $LocalAppData $true)
    } else {
        $d0 = @()
        if ($LocalAppData) { $d0 += (Join-Path $LocalAppData 'victory\logs') }
        if ($env:VICTORY_HOME) { $d0 += (Join-Path $env:VICTORY_HOME 'logs') }
        if ($LocalAppData) { $d0 += (Join-Path $LocalAppData 'xiaohu\logs') }
        if ($env:XIAOHU_HOME) { $d0 += (Join-Path $env:XIAOHU_HOME 'logs') }
        @($d0 | Select-Object -Unique)
    }
    foreach ($d in $dirs) {
        try {
            if ($d -and (Test-Path -LiteralPath $d)) {
                $c += @(Get-ChildItem -LiteralPath $d -Filter *.log -File -ErrorAction SilentlyContinue | Where-Object { Test-OwnRunLogName $_.Name })
            }
        } catch { }
    }
    foreach ($fi in @($c | Sort-Object LastWriteTime -Descending)) {
        $needOwn = ($fi.Name -ieq 'play.log')
        if (Test-OwnRunLogFile $fi.FullName $needOwn) { return $fi.FullName }
    }
    return ''
}

# When the run of a log began, in local time: its first stamped line, else the time in its name (the launcher names its
# logs in local time, the program in UTC). The file's creation time only where nothing else is there: a copied folder
# has new ones.
function Get-LogStart($File) {
    try {
        $rd = New-Object IO.StreamReader((New-Object IO.FileStream($File.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')), [Text.Encoding]::UTF8)
        try {
            for ($n = 0; $n -lt 400 -and $null -ne ($l = $rd.ReadLine()); $n++) {
                # (The launcher's log of a console holds colour codes, one before the time.)
                if ($l -match '^(?:\x1b\[[0-9;]*m)*(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d{1,7})?)Z') {
                    return [datetime]::Parse($Matches[1], $inv, [Globalization.DateTimeStyles]'AdjustToUniversal,AssumeUniversal').ToLocalTime()
                }
            }
        } finally { $rd.Dispose() }
    } catch { }
    try {
        if ($File.Name -match '-(\d{8}-\d{6})(?:-\d+)?\.log$') {
            $named = [datetime]::ParseExact($Matches[1], 'yyyyMMdd-HHmmss', $inv)
            if ($File.Name -like 'xiaohu-v3-*') { return [datetime]::SpecifyKind($named, 'Utc').ToLocalTime() }
            return [datetime]::SpecifyKind($named, 'Local')
        }
    } catch { }
    if ($File.CreationTime -le $File.LastWriteTime) { return $File.CreationTime }
    return $File.LastWriteTime
}

# When the next run after the one of $LogPath began, $null where none did. A run has two logs, the launcher's and the
# program's own, which begins a moment after the other: only a log that begins after $To, this run's last line, is
# another run's.
function Get-NextRunStart([string]$LogPath, [datetime]$To) {
    $me = Get-Item -LiteralPath $LogPath -ErrorAction Stop
    # (A log last written before this run's end began before it too: not opened.)
    $starts = @(Get-ChildItem -LiteralPath $me.DirectoryName -Filter *.log -File -ErrorAction Stop |
        Where-Object { (Test-OwnRunLogName $_.Name) -and $_.FullName -ne $me.FullName -and $_.LastWriteTime -ge $To.AddMinutes(-1) -and (Test-OwnRunLogFile $_.FullName ($_.Name -ieq 'play.log')) } |
        ForEach-Object { Get-LogStart $_ } | Where-Object { $_ -gt $To } | Sort-Object)
    if ($starts.Count) { return $starts[0] }
    return $null
}

# The newest shader-build-*.log within $MaxAgeHours (default 48 h), or '' when none exists.
function Find-ShaderBuildLog([string]$LocalAppData = $env:LOCALAPPDATA, [double]$MaxAgeHours = 48.0, [object]$Now = $null, [string[]]$SearchDirs = @()) {
    try {
        $refNow = if ($null -ne $Now) { [datetime]$Now } else { Get-Date }
        $dirs = if ($SearchDirs -and $SearchDirs.Count -gt 0) {
            @($SearchDirs | Where-Object { "$_".Trim() } | Select-Object -Unique)
        } elseif (Get-Command Get-XiaohuLogSearchDirs -ErrorAction SilentlyContinue) {
            @(Get-XiaohuLogSearchDirs $LocalAppData $true)
        } else {
            $d0 = @()
            if ($LocalAppData) { $d0 += (Join-Path $LocalAppData 'victory\logs') }
            if ($env:VICTORY_HOME) { $d0 += (Join-Path $env:VICTORY_HOME 'logs') }
            if ($LocalAppData) { $d0 += (Join-Path $LocalAppData 'xiaohu\logs') }
            if ($env:XIAOHU_HOME) { $d0 += (Join-Path $env:XIAOHU_HOME 'logs') }
            @($d0 | Select-Object -Unique)
        }
        $c = @()
        foreach ($d in $dirs) {
            try {
                if ($d -and (Test-Path -LiteralPath $d -PathType Container)) {
                    $c += @(Get-ChildItem -LiteralPath $d -Filter 'shader-build-*.log' -File -ErrorAction SilentlyContinue)
                }
            } catch { }
        }
        $fresh = @($c | Where-Object { ($refNow - $_.LastWriteTime).TotalHours -le $MaxAgeHours })
        $newest = $fresh | Sort-Object @{ Expression = { $_.LastWriteTimeUtc }; Descending = $true }, @{ Expression = { $_.Name }; Descending = $true } | Select-Object -First 1
        if ($newest) { return $newest.FullName }
    } catch { }
    return ''
}

# Parses a shader-build-YYYYMMDD-HHMMSS.log file written by launcher-gui.ps1 / play-foxhound.ps1.
function Read-ShaderBuildLog([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $null }
    try {
        $b = @{
            Path               = $Path
            FileName           = [IO.Path]::GetFileName($Path)
            Scope              = ''
            Threads            = 0
            Version            = ''
            Resumed            = $false
            ResumedFrom        = 0
            Step1LastDone      = 0
            Step1Total         = 0
            Step1LastRate      = 0.0
            Step1LastElapsed   = 0
            Step2LastDone      = 0
            Step2Total         = 0
            Step2LastRate      = 0.0
            Step2LastElapsed   = 0
            Step2LastEta       = -1
            Step2ProgressCount = 0
            HasStart           = $false
            HasEnd             = $false
            Outcome            = ''
            ExitCode           = $null
            Cached             = 0
            Built              = 0
            Failed             = 0
            Total              = 0
            ElapsedSec         = 0.0
            AvgRate            = 0.0
            Warnings           = (New-Object System.Collections.Generic.List[string])
            Errors             = (New-Object System.Collections.Generic.List[string])
        }
        $fs = New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')
        $rd = New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)
        try {
            while ($null -ne ($raw = $rd.ReadLine())) {
                $line = "$raw".Trim()
                if (-not $line) { continue }
                if ($line -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d start:\s*(.+)$') {
                    $b.HasStart = $true
                    $m = Parse-InEffectMap $Matches[1]
                    if ($m['scope']) { $b.Scope = $m['scope'].ToLowerInvariant() }
                    if ($m['threads'] -match '^\d+$') { $b.Threads = [int]$m['threads'] }
                    if ($m['version']) { $b.Version = $m['version'] }
                    if ($m['resumed']) {
                        $b.Resumed = $m['resumed'].StartsWith('yes', [StringComparison]::OrdinalIgnoreCase)
                        if ($m['resumed'] -match 'from\s+(\d+)(?:\s+of\s+(\d+))?') {
                            $b.ResumedFrom = [int]$Matches[1]
                            if ($Matches[2] -and $b.Total -eq 0) { $b.Total = [int]$Matches[2] }
                        }
                    }
                    continue
                }
                if ($line -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d resumed:\s*(\d+)/(\d+)') {
                    $b.Resumed = $true
                    $b.ResumedFrom = [int]$Matches[1]
                    if ([int]$Matches[2] -gt 0 -and $b.Total -eq 0) { $b.Total = [int]$Matches[2] }
                    continue
                }
                if ($line -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d progress:\s*(.+)$') {
                    $m = Parse-InEffectMap $Matches[1]
                    $step = if ($m['step'] -match '^\d+$') { [int]$m['step'] } else { 0 }
                    $done = 0; $tot = 0
                    if ($m['done'] -match '^(\d+)/(\d+)$') { $done = [int]$Matches[1]; $tot = [int]$Matches[2] }
                    $rate = if ($m['rate'] -match '^([\d.]+)/s$') { [double]::Parse($Matches[1], $inv) } else { 0.0 }
                    $el = if ($m['elapsed'] -match '^(\d+)s$') { [int]$Matches[1] } else { 0 }
                    $eta = if ($m['eta'] -match '^(\d+)s$') { [int]$Matches[1] } else { -1 }
                    if ($step -eq 1) {
                        $b.Step1LastDone = $done; $b.Step1Total = $tot; $b.Step1LastRate = $rate; $b.Step1LastElapsed = $el
                    } elseif ($step -eq 2) {
                        $b.Step2ProgressCount++
                        $b.Step2LastDone = $done; $b.Step2Total = $tot; $b.Step2LastRate = $rate; $b.Step2LastElapsed = $el; $b.Step2LastEta = $eta
                        if ($tot -gt 0) { $b.Total = $tot }
                    }
                    continue
                }
                if ($line -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d WARNING:\s*(.+)$') {
                    $b.Warnings.Add($Matches[1].Trim())
                    continue
                }
                if ($line -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d ERROR:\s*(.+)$') {
                    $b.Errors.Add($Matches[1].Trim())
                    continue
                }
                if ($line -match '^\d{4}-\d\d-\d\d \d\d:\d\d:\d\d end:\s*(.+)$') {
                    $b.HasEnd = $true
                    $m = Parse-InEffectMap $Matches[1]
                    if ($m['outcome']) { $b.Outcome = $m['outcome'].ToLowerInvariant() }
                    if ($m['exit_code'] -match '^-?\d+$') { $b.ExitCode = [int]$m['exit_code'] }
                    if ($m['cached'] -match '^\d+$') { $b.Cached = [int]$m['cached'] }
                    if ($m['built'] -match '^\d+$') { $b.Built = [int]$m['built'] }
                    if ($m['failed'] -match '^\d+$') { $b.Failed = [int]$m['failed'] }
                    if ($m['total'] -match '^\d+$' -and [int]$m['total'] -gt 0) { $b.Total = [int]$m['total'] }
                    if ($m['elapsed'] -match '^([\d.]+)s$') { $b.ElapsedSec = [double]::Parse($Matches[1], $inv) }
                    if ($m['avg_rate'] -match '^([\d.]+)/s$') { $b.AvgRate = [double]::Parse($Matches[1], $inv) }
                    continue
                }
            }
        } finally {
            $rd.Dispose()
        }
        if (-not $b.HasStart -and -not $b.HasEnd -and $b.Step2ProgressCount -eq 0 -and $b.Step1LastDone -eq 0) { return $null }
        return $b
    } catch { return $null }
}

function Format-BuildDurationShort([double]$Seconds) {
    if ($Seconds -le 0.0) { return '0 s' }
    if ($Seconds -lt 90.0) { return "$([math]::Max(1, [int][math]::Round($Seconds))) s" }
    if ($Seconds -lt 7200.0) { return "$([int][math]::Round($Seconds / 60.0)) min" }
    $hrs = $Seconds / 3600.0
    if ($hrs -ge 10.0) { return "$([int][math]::Round($hrs)) hours" }
    $h = [int][math]::Floor($hrs)
    $m = [int][math]::Round(($Seconds - $h * 3600.0) / 60.0)
    if ($m -ge 60) { $h++; $m = 0 }
    if ($m -gt 0) { return "$h h $m min" }
    return "$h h"
}

# Formats one or two `Shader build:` report lines from a parsed shader-build log.
# Second line appears when step-2 rate is < 5/s on an >= 8-thread PC or estimated total for common scope > 60 min.
function Format-ShaderBuildReportLines($Build, [string]$CardName = '', $Run = $null) {
    if (-not $Build) { return @() }
    $lines = New-Object System.Collections.Generic.List[string]
    $scope = if ($Build.Scope) { [string]$Build.Scope } else { 'common' }
    $threads = if ([int]$Build.Threads -gt 0) { [int]$Build.Threads } else { [Environment]::ProcessorCount }
    $total = if ([int]$Build.Total -gt 0) { [int]$Build.Total } elseif ([int]$Build.Step2Total -gt 0) { [int]$Build.Step2Total } else { 0 }

    $step2Rate = if ($Build.Step2ProgressCount -gt 0 -and [double]$Build.Step2LastRate -gt 0.0) {
        [double]$Build.Step2LastRate
    } elseif ($Build.HasEnd -and [int]$Build.Built -gt 0 -and [double]$Build.AvgRate -gt 0.0) {
        [double]$Build.AvgRate
    } else {
        0.0
    }

    $totPart = if ($total -gt 0) { " of $($total.ToString('N0', $inv))" } else { '' }
    $line1 = ''
    if ($Build.HasEnd) {
        $elText = Format-BuildDurationShort ([double]$Build.ElapsedSec)
        if ($Build.Outcome -eq 'finished') {
            if ([int]$Build.Built -eq 0 -and [int]$Build.Cached -gt 0) {
                $line1 = "Shader build: $scope, $($Build.Cached.ToString('N0', $inv))$totPart already cached in $elText, finished; $threads threads"
            } else {
                $dispRate = if ([double]$Build.AvgRate -gt 0.0) { [double]$Build.AvgRate } else { $step2Rate }
                $cachedNote = if ([int]$Build.Cached -gt 0) { " ($($Build.Cached.ToString('N0', $inv)) cached)" } else { '' }
                $failNote = if ([int]$Build.Failed -gt 0) { ", $($Build.Failed.ToString('N0', $inv)) failed" } else { '' }
                $rateNote = if ($dispRate -gt 0.0) { " ($($dispRate.ToString('0.0', $inv)) a second)" } else { '' }
                $line1 = "Shader build: $scope, $($Build.Built.ToString('N0', $inv))$totPart built$cachedNote in $elText, finished$failNote$rateNote; $threads threads"
            }
        } elseif ($Build.Outcome -eq 'cancelled') {
            if ([int]$Build.Built -eq 0 -and $Build.Step2ProgressCount -eq 0 -and [int]$Build.Step1LastDone -gt 0) {
                $r1 = if ([double]$Build.Step1LastRate -gt 0.0) { " ($($Build.Step1LastRate.ToString('0.0', $inv)) a second)" } else { '' }
                $line1 = "Shader build: $scope, step 1 (translating) $($Build.Step1LastDone.ToString('N0', $inv)) of $($Build.Step1Total.ToString('N0', $inv)) in $elText, then cancelled$r1; $threads threads"
            } else {
                $builtShown = if ([int]$Build.Built -gt 0) { [int]$Build.Built } else { [int]$Build.Step2LastDone }
                $dispRate = if ($step2Rate -gt 0.0) { $step2Rate } elseif ([double]$Build.AvgRate -gt 0.0) { [double]$Build.AvgRate } else { 0.0 }
                $rem = if ($total -gt 0) { [math]::Max(0, $total - ([int]$Build.Cached + $builtShown)) } else { 0 }
                $etaSec = if ([int]$Build.Step2LastEta -gt 0) { [double]$Build.Step2LastEta } elseif ($rem -gt 0 -and $dispRate -gt 0.0) { $rem / $dispRate } else { -1.0 }
                $paren = @()
                if ($dispRate -gt 0.0) { $paren += "$($dispRate.ToString('0.0', $inv)) a second" }
                if ($etaSec -gt 0.0) { $paren += "at this rate the rest takes about $(Format-BuildDurationShort $etaSec)" }
                $parenStr = if ($paren.Count -gt 0) { " ($($paren -join '; '))" } else { '' }
                $line1 = "Shader build: $scope, $($builtShown.ToString('N0', $inv))$totPart built in $elText, then cancelled$parenStr; $threads threads"
            }
        } else {
            $builtShown = if ([int]$Build.Built -gt 0) { [int]$Build.Built } else { [int]$Build.Step2LastDone }
            $codeTxt = if ($null -ne $Build.ExitCode) { "exit code $($Build.ExitCode)" } else { 'failed' }
            $errTail = if ($Build.Errors.Count -gt 0) { ": $($Build.Errors[0])" } else { '' }
            $line1 = "Shader build: $scope, $($builtShown.ToString('N0', $inv))$totPart built in $elText, then failed ($codeTxt$errTail); $threads threads"
        }
    } elseif ($Build.Step2ProgressCount -gt 0) {
        $elText = Format-BuildDurationShort ([double]$Build.Step2LastElapsed)
        $rem = if ($total -gt 0) { [math]::Max(0, $total - [int]$Build.Step2LastDone) } else { 0 }
        $etaSec = if ([int]$Build.Step2LastEta -gt 0) { [double]$Build.Step2LastEta } elseif ($rem -gt 0 -and $step2Rate -gt 0.0) { $rem / $step2Rate } else { -1.0 }
        $paren = @()
        if ($step2Rate -gt 0.0) { $paren += "$($step2Rate.ToString('0.0', $inv)) a second" }
        if ($etaSec -gt 0.0) { $paren += "at this rate the rest takes about $(Format-BuildDurationShort $etaSec)" }
        $parenStr = if ($paren.Count -gt 0) { " ($($paren -join '; '))" } else { '' }
        $line1 = "Shader build: $scope, $($Build.Step2LastDone.ToString('N0', $inv))$totPart built in $elText, unfinished$parenStr; $threads threads"
    } elseif ([int]$Build.Step1LastDone -gt 0) {
        $elText = Format-BuildDurationShort ([double]$Build.Step1LastElapsed)
        $r1 = if ([double]$Build.Step1LastRate -gt 0.0) { " ($($Build.Step1LastRate.ToString('0.0', $inv)) a second)" } else { '' }
        $line1 = "Shader build: $scope, step 1 (translating) $($Build.Step1LastDone.ToString('N0', $inv)) of $($Build.Step1Total.ToString('N0', $inv)) in $elText, unfinished$r1; $threads threads"
    } else {
        $line1 = "Shader build: $scope, started (no progress recorded); $threads threads"
    }
    $lines.Add($line1)

    $hasStep2Work = ($Build.Step2ProgressCount -gt 0 -and [double]$Build.Step2LastRate -gt 0.0) -or ($Build.HasEnd -and [int]$Build.Built -gt 0 -and [double]$Build.ElapsedSec -gt 0.0)
    $slowByThreads = $hasStep2Work -and ($threads -ge 8) -and ($step2Rate -gt 0.0) -and ($step2Rate -lt 5.0)
    $effCommonTotal = if ($total -gt 0) { $total } else { 6567 }
    $estCommonTotalSec = if ($step2Rate -gt 0.0) { $effCommonTotal / $step2Rate } else { 0.0 }
    $slowByCommonTime = $hasStep2Work -and ($scope -eq 'common') -and (($estCommonTotalSec -gt 3600.0) -or ($Build.HasEnd -and $Build.Outcome -eq 'finished' -and [double]$Build.ElapsedSec -gt 3600.0))

    if ($slowByThreads -or $slowByCommonTime) {
        $isIntelCard = [bool]($CardName -and ($CardName -match 'Intel|\bArc\b|Iris|UHD'))
        $runIntelLock = [bool]($Run -and (($Run.IntelSerialized -eq $true) -or ($Run.InEffectSwitches -match '\b(?:XIAOHU|VICTORY)_INTEL_IGC_LOCK=(?:1|on|true)\b') -or ($Run.Header -match '\b(?:XIAOHU|VICTORY)_INTEL_IGC_LOCK=(?:1|on|true)\b')))
        $runIntelOff = [bool]($Run -and (($Run.InEffectSwitches -match '\b(?:XIAOHU|VICTORY)_INTEL_IGC_LOCK=(?:0|off|false)\b') -or ($Run.Header -match '\b(?:XIAOHU|VICTORY)_INTEL_IGC_LOCK=(?:0|off|false)\b')))
        $why = if (($isIntelCard -and -not $runIntelOff) -or $runIntelLock) {
            'on Intel graphics cards the program compiles one pipeline at a time on purpose (XIAOHU_INTEL_IGC_LOCK / intel_serialized)'
        } else {
            'the graphics driver is compiling slowly: check the driver version and that nothing else is using the processor'
        }
        $lines.Add("Shader build: very slow for this PC ($($step2Rate.ToString('0.0', $inv)) a second on $threads threads): $why")
    }
    return @($lines)
}

function Get-Median([double[]]$v) {
    if ($null -eq $v -or $v.Count -eq 0) { return $null }
    $s = @($v | Sort-Object); $n = $s.Count
    if ($n % 2) { return $s[[int](($n - 1) / 2)] }
    return ($s[$n / 2 - 1] + $s[$n / 2]) / 2
}

function Read-LayerNote([string]$Line, $At) {
    $note = @{ At = $At; Frames = @(); Compiling = @(); Calling = @(); Code = ''; Module = ''; ForeignImage = $false; Summary = '' }
    if ($Line -match '^(?:VIctory|xiaohu|Xiaohu): host GPU failure') {
        $note.Summary = $Line
        $note.ForeignImage = $Line -match '(?<![\w.-])victory-image-[0-9a-f]{16}\.dll(?![\w.-])'
        return $note
    }
    if ($Line -match "^$hostAbort") {
        $note.Summary = 'host abort (exit code 3)'
        # The whole stack stands in the line, innermost first, after the thread: "... (name): a.dll+0x1 < b.dll+0x2".
        if ($Line -match '\) on thread \S+ \(.*?\): (.+)$') {
            $index = 0
            foreach ($frame in ($Matches[1] -split ' < ')) { Add-LayerFrameAt $note $index $frame; $index++ }
        }
        return $note
    }
    # locate() reports a bare address when Windows cannot resolve a module.
    if ($Line -match '^(?:VIctory|xiaohu|Xiaohu): unhandled exception (0x[\da-f]{8}) at (?:(.+?)\+(0x[\da-f]+)|(0x[\da-f]+))(?: (\(.*\)|\[.*\]))?$') {
        $note.Code = $Matches[1]; $detail = $Matches[5]
        $location = if ($Matches[2]) {
            $note.Module = ($Matches[2] -split '[\\/]')[-1]
            $note.Offset = $Matches[3]
            $note.Module + '+' + $note.Offset
        } else { $Matches[4] }
        $note.Summary = "$($note.Code) at $location"
        if ($detail) { $note.Summary += " $detail" }
    } else { $note.Summary = 'unhandled exception (location unavailable)' }
    return $note
}

function Add-LayerFrame($Note, [string]$Line) {
    if ($Note.Code -and $Line -match '^\s+#(\d+)\s+(.+)$') { Add-LayerFrameAt $Note ([int]$Matches[1]) $Matches[2] }
}

# One frame, "module+0x12" or "module+0x12 (fn 0x10+0x2)": the module's file name only, never its folder.
function Add-LayerFrameAt($Note, [int]$Index, [string]$Frame) {
    if ($Frame -match '^(.+?)\+(0x[\da-f]+)(?:\s+\((fn\s+0x[\da-f]+\+0x[\da-f]+)\))?\s*$') {
        $leaf = ($Matches[1] -split '[\\/]')[-1]; $offset = $Matches[2]; $fn = $Matches[3]
        if ($leaf -match $untaggedImage) { $Note.ForeignImage = $true }
        if ($Index -lt 40 -and $Note.Frames.Count -lt 40) {
            $text = $leaf + '+' + $offset
            if ($fn) { $text += " ($fn)" }
            $Note.Frames += $text
        }
    }
}

# Strictly allow-lists "<CallName>[ (faulting)]" from a crash record's `calling:` line.
function Add-LayerCalling($Note, [string]$Line) {
    if (-not $Note -or $Note.Calling.Count -ge 16) { return }
    if ($Line -match '^\s+calling:\s+thread\s+(\d+)\s+(CreatePipelineState|CreateRootSignature|CreateDescriptorHeap|CreateDescriptorView|CreateResource|CreateHeap|ExecuteCommandLists|Present|FirstFramePass)(\s+\(faulting\))?\s*$') {
        $entry = "thread $($Matches[1]) $($Matches[2])$($Matches[3])"
        if ($Note.Calling -notcontains $entry) { $Note.Calling += $entry }
    }
}

# Strictly allow-lists "<stage> <16-hex-hash> [(replacement|translated)]" from a crash or slow-compile line,
# so no paths or personal names can ever pass into the report's Compiling: line.
function Parse-CompilingShaders([string]$Line) {
    if ($Line -notmatch '\[([^\]]+)\]') { return '' }
    $items = @()
    foreach ($part in ($Matches[1] -split ',')) {
        $p = $part.Trim()
        if ($p -match '^(vertex|pixel|compute|mesh|geometry|hull|domain|amplification)\s+([0-9a-f]{16})(?:\s+\((replacement|translated)\))?$') {
            $origin = if ($Matches[3]) { $Matches[3] } else { 'translated' }
            $items += "$($Matches[1]) $($Matches[2]) ($origin)"
        }
    }
    if (-not $items.Count) { return '' }
    $text = $items -join ', '
    if ($Line -match '\(root signature\b') { $text = "root signature: $text" }
    return $text
}

# Strictly allow-lists a flushed `pipelines: trace: creating ...` line so no paths or personal names
# can ever pass into the report's `Last creation:` line.
function Parse-PipelineTrace([string]$Line) {
    if ($Line -notmatch '^pipelines: trace: creating (?:(compute|graphics|mesh) pipeline \((cached blob|no blob)\)|(root signature)): thread (\d+) \[([^\]]+)\]\s*$') {
        return ''
    }
    $kind = if ($Matches[1]) { "$($Matches[1]) pipeline ($($Matches[2]))" } else { $Matches[3] }
    $rawShaders = $Matches[5]
    $items = @()
    foreach ($part in ($rawShaders -split ',')) {
        $p = $part.Trim()
        if ($p -match '^(vertex|pixel|compute|mesh|geometry|hull|domain|amplification)\s+([0-9a-f]{16})\s+\((replacement|translated)\)$') {
            $items += "$($Matches[1]) $($Matches[2]) ($($Matches[3]))"
        }
    }
    if (-not $items.Count) { return '' }
    return "$kind`: $($items -join ', ')"
}

function Add-LayerCompiling($Note, [string]$Line) {
    if (-not $Note -or $Note.Compiling.Count -ge 4) { return }
    $parsed = Parse-CompilingShaders $Line
    if ($parsed -and $Note.Compiling -notcontains $parsed) { $Note.Compiling += $parsed }
}

# An error of our own program that stopped one of its threads (a Rust panic), from its line in crashes.log or in the
# run's log; nothing for any other line. Only the thread's name, the source file and the line are taken from it.
function Read-PanicNote([string]$Line, $At) {
    if ($Line -notmatch '^(?:(?:VIctory|xiaohu|Xiaohu): panic on thread "(?<thread>[^"]*)": |thread ''(?<thread>[^'']*)'' (?:\(\d+\) )?)panicked at (?<file>.+?):(?<line>\d+):\d+:?\s*$') { return }
    $thread = $Matches['thread']; $file = ($Matches['file'] -split '[\\/]')[-1]; $row = $Matches['line']
    if ($file -notmatch '^[\w.-]+\.rs$') { $file = 'unknown file' }
    if ($thread -notmatch '^[\w .#-]{1,40}$') { $thread = '?' }
    return @{ At = $At; Thread = $thread; Place = "${file}:$row"; Text = '' }
}

# What a panic said, the line under its first one. Quoted text can be a file's or a player's name, and a message with a
# path or an address in it is not told at all.
function Add-PanicText($Note, [string]$Line) {
    $text = ($Line -replace '[\x00-\x1f\x7f-\x9f\u2028\u2029]', ' ').Trim()
    if (-not $text -or $Line.StartsWith('  ')) { return }
    $text = $text -replace '(?<!\w)(["''`]).*?(?:\1(?!\w)|$)', '<text>'
    if ($text -match '[\\/@"]') { $text = '<message with a path or an address left out>' }
    # (Cut to length after Protect-Text, in Invoke-Report.)
    $Note.Text = $text
}

# The crash logs a run of the game can have written: the one of its title ID, of 00000000 (a game whose files name none)
# and of any other, in the data folder named in victory-settings.txt or this window, the usual ones, and the one beside
# the program.
function Get-CrashLogPaths {
    $dirs = @()
    try {
        if (Get-Command Get-GameDataDir -ErrorAction SilentlyContinue) {
            $menu = try { Read-VictorySettingsMap (Join-Path $repo 'victory-settings.txt') } catch { $null }
            $dirs += Get-GameDataDir $menu $repo
        }
    } catch { }
    foreach ($named in $env:XIAOHU_DATA_DIR, $env:VICTORY_DATA_DIR) { $dirs += "$named".Trim().Trim('"').Trim() }
    $vRoot = if ($env:VICTORY_HOME) { $env:VICTORY_HOME } elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory' } else { '' }
    $lRoot = if ($env:XIAOHU_HOME) { $env:XIAOHU_HOME } elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'xiaohu' } else { '' }
    foreach ($root in $vRoot, $lRoot, $repo) { if ($root) { $dirs += Join-Path $root 'data' } }
    $paths = foreach ($dir in ($dirs | Where-Object { $_ } | Select-Object -Unique)) {
        try {
            if (-not (Test-Path -LiteralPath $dir -PathType Container)) { continue }
            foreach ($title in (Get-ChildItem -LiteralPath $dir -Directory -ErrorAction Stop | Where-Object { $_.Name -match '^[0-9A-Fa-f]{8}$' })) {
                Join-Path $title.FullName 'crashes.log'
            }
        } catch { }
    }
    return @($paths | Select-Object -Unique)
}

function Find-LayerNote($From, $To, [string]$Path, $NextStart) { return (Read-CrashHistory $From $To $Path $NextStart).Layer }

# What crashes.log holds of the run from $From to $To: the last crash (Layer) and the panics, oldest first. Each
# timestamp introduces exactly one entry. Not what the next run wrote.
function Read-CrashHistory($From, $To, [string]$Path, $NextStart) {
    $found = @{ Layer = $null; Panics = @() }
    if (-not $From -or -not $To) { return $found }
    try {
        $paths = if ($Path) { @($Path) } else { @(Get-CrashLogPaths) }
        $start = $From.ToUniversalTime(); $end = $To.ToUniversalTime().AddMinutes(2)
        if ($NextStart -and $NextStart.ToUniversalTime() -le $end) { $end = $NextStart.ToUniversalTime().AddTicks(-1) }
        $last = $null
        foreach ($cand in $paths) {
            if (-not $cand -or -not (Test-Path -LiteralPath $cand -PathType Leaf -ErrorAction SilentlyContinue)) { continue }
            $at = $null; $entry = $null; $panic = $null
            foreach ($line in [IO.File]::ReadLines($cand)) {
                if ($panic) {
                    if (-not $line.StartsWith('unix time ')) { Add-PanicText $panic $line }
                    $panic = $null
                }
                if ($line.StartsWith('unix time ')) {
                    $entry = $null; $at = $null
                    if ($line -match '^unix time (\d{1,11}), process \d+$') {
                        $stamp = [DateTimeOffset]::FromUnixTimeSeconds([long]$Matches[1]).UtcDateTime
                        if ($stamp -ge $start -and $stamp -le $end) { $at = $stamp }
                    }
                } elseif ($at) {
                    if ($line -match $layerHead) {
                        $entry = Read-LayerNote $line $at
                        if (-not $last -or $entry.At -ge $last.At) { $last = $entry }
                    } else {
                        $panic = Read-PanicNote $line $at
                        if ($panic) { $found.Panics += $panic }
                    }
                    $at = $null
                } elseif ($entry -and $line.StartsWith('  #')) { Add-LayerFrame $entry $line }
                elseif ($entry -and $line.StartsWith('  being made: ')) { Add-LayerCompiling $entry $line }
                elseif ($entry -and $line.StartsWith('  calling: ')) { Add-LayerCalling $entry $line }
                # (Other lines of an entry, such as "  known cause: ", may stand before its frames: skipped, not its end.)
            }
        }
        $found.Layer = $last
        $found.Panics = @($found.Panics | Sort-Object { $_.At })
    } catch { }
    return $found
}

function Format-HitchCause([string]$Msg, [double]$WallMs) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $get = { param($pat) if ($Msg -match $pat) { [double]::Parse($Matches[1], $inv) } else { 0.0 } }
    $parts = New-Object System.Collections.Generic.List[object]
    $add = { param($v, $label) if ($v -ge 5.0) { $parts.Add([pscustomobject]@{ V = $v; Text = $label }) } }

    $titleWait = & $get '\btitle_wait ([\d.]+)'
    $waitLists = & $get '\bwaiting_for_lists ([\d.]+)'
    $queueWait = & $get '\bqueue_wait ([\d.]+)'
    $prep = & $get '\bpreparing ([\d.]+) ms'
    $copies = & $get '\bcopies ([\d.]+)'
    $textures = & $get '\btextures ([\d.]+)'
    $refresh = & $get '\brefresh ([\d.]+)'
    $listsSteps = & $get '\blists_steps ([\d.]+)'
    $remap = & $get '\bremap settles ([\d.]+)'
    $cardWait = & $get '\bcard waits ([\d.]+)'
    $landing = & $get '\brelay landing ([\d.]+)'
    $present = & $get '\bpresent ([\d.]+)'
    $dxgi = & $get '\bdxgi ([\d.]+)'
    $sl = & $get '\bstreamline ([\d.]+)'
    $pipeWait = & $get 'pipeline waits ([\d.]+) ms'
    $resident = & $get '\bMakeResident ([\d.]+) ms'

    & $add $titleWait "title_wait $([int][math]::Round($titleWait))"
    & $add $resident "MakeResident $([int][math]::Round($resident))"
    & $add $pipeWait "pipeline_wait $([int][math]::Round($pipeWait))"
    if ($prep -ge 5.0) {
        $sub = @()
        if ($listsSteps -ge 5.0) { $sub += "lists_steps $([int][math]::Round($listsSteps))" }
        if ($copies -ge 5.0) { $sub += "copies $([int][math]::Round($copies))" }
        if ($textures -ge 5.0) { $sub += "tex $([int][math]::Round($textures))" }
        if ($refresh -ge 5.0 -and $sub.Count -lt 2) { $sub += "refresh $([int][math]::Round($refresh))" }
        $s = "prep $([int][math]::Round($prep))" + $(if ($sub.Count) { "[$($sub -join ',')]" } else { '' })
        & $add $prep $s
    }
    & $add $waitLists "wait_lists $([int][math]::Round($waitLists))"
    & $add $queueWait "queue_wait $([int][math]::Round($queueWait))"
    & $add $cardWait "card_wait $([int][math]::Round($cardWait))"
    & $add $remap "remap $([int][math]::Round($remap))"
    & $add $landing "landing $([int][math]::Round($landing))"
    if ($present -ge 5.0) {
        $psub = @()
        if ($dxgi -ge 5.0) { $psub += "dxgi $([int][math]::Round($dxgi))" }
        if ($sl -ge 5.0) { $psub += "sl $([int][math]::Round($sl))" }
        & $add $present ("present $([int][math]::Round($present))" + $(if ($psub.Count) { "[$($psub -join ',')]" } else { '' }))
    }

    $top = @($parts | Sort-Object V -Descending | Select-Object -First 3 | ForEach-Object { $_.Text })
    $attributed = $titleWait + $prep + $waitLists + $queueWait + $cardWait + $remap + $landing + $present + $pipeWait + $resident
    if ($WallMs -gt 100.0 -and $attributed -lt ($WallMs * 0.5)) {
        $top += "unattributed ~$([int][math]::Round($WallMs - $attributed))"
    }
    if ($Msg -match '\bavail_ram (\d+) MB' -and [int]$Matches[1] -lt 1024) { $top += "avail_ram $($Matches[1])MB" }
    if ($Msg -match '\bpage_faults \+(\d+)' -and [int]$Matches[1] -ge 500) { $top += "pf+$($Matches[1])" }
    if ($Msg -match '\bbg_steal ([\d.]+)' -and [double]::Parse($Matches[1], $inv) -ge 2.0) { $top += "bg_steal $($Matches[1])c" }
    if ($Msg -match '\bforeground false\b') { $top += 'unfocused' }
    if (-not $top.Count) { return "$([int][math]::Round($WallMs)) ms" }
    return "$([int][math]::Round($WallMs)) ms ($($top -join ', '))"
}

# Top-level VICTORY_* / XIAOHU_* switches from a run log's header line, ignoring quoted --set/-More arguments inside
# VICTORY_MENU_ARGS=... so e.g. --set 'VICTORY_DLSS=1' never overwrites VICTORY_DLSS=1 with "1'".
function Get-HeaderSwitches([string]$Header, [switch]$MaskQuoted) {
    $sw = [ordered]@{}
    if (-not $Header) { return $sw }
    $body = if ($Header -match ' switches:\s*(.*)$') { $Matches[1] } else { $Header }
    $unquoted = [regex]::Replace($body, "'(?:[^']|'')*'|""(?:[^""\\]|\\.)*""", {
        param($m)
        if (-not $MaskQuoted -or $m.Length -eq 2) { return ' ' }
        $word = $m.Value.Substring(1, $m.Length - 2).Trim()
        if ($word -match $reportSafeSwitchValue) {
            return $word
        }
        '<set>'
    })
    foreach ($m in [regex]::Matches($unquoted, '(?:^|\s)((?:VICTORY|XIAOHU)_[A-Z0-9_]+)=(\S*)')) {
        $k = $m.Groups[1].Value
        if (-not $sw.Contains($k)) { $sw[$k] = $m.Groups[2].Value }
    }
    return $sw
}

# Unredacted value of a path switch in a run log's header (handles spaces in paths up to the next VICTORY_*/XIAOHU_*=).
# Used only internally to check file existence or build privacy contexts; never emitted directly.
function Get-HeaderPathValue([string]$Header, [string]$Key) {
    if (-not $Header -or -not $Key) { return '' }
    if ($Header -match (' switches:.*?(?:^|\s)' + [regex]::Escape($Key) + '=(.+?)(?=\s+(?:VICTORY|XIAOHU)_[A-Z0-9_]+=|$)')) {
        return $Matches[1].Trim()
    }
    return ''
}

# Extracts the title executable path from play-foxhound.ps1 (-Exe '...'), victory play (VICTORY_MENU_ARGS=play '...'),
# or xiaohu play (XIAOHU_MENU_ARGS=play '...').
function Get-HeaderExePath([string]$Header) {
    if (-not $Header) { return '' }
    if ($Header -match "-Exe '((?:[^']|'')+)'") { return ($Matches[1] -replace "''", "'") }
    if ($Header -match "(?:VICTORY|XIAOHU)_MENU_ARGS=play '((?:[^']|'')+)'") { return ($Matches[1] -replace "''", "'") }
    return ''
}

# Parses a `; `-separated `key=value` payload from an `in effect:` log line into an ordered map.
function Parse-InEffectMap([string]$Body) {
    $map = [ordered]@{}
    if (-not $Body) { return $map }
    foreach ($part in ($Body -split ';\s*')) {
        $p = $part.Trim()
        if (-not $p) { continue }
        $eq = $p.IndexOf('=')
        if ($eq -gt 0) {
            $k = $p.Substring(0, $eq).Trim()
            $v = $p.Substring($eq + 1).Trim()
            if ($k) { $map[$k] = $v }
        }
    }
    return $map
}

# Converts a Windows WDDM driver version into the vendor's own release numbering where derivable:
#   NVIDIA `32.0.16.2147` -> `621.47`
#   Intel  `32.0.101.6078` -> `101.6078`
#   AMD    uses registry RadeonSoftwareVersion (e.g. `Adrenalin 24.10.24`) if available.
function Format-VendorDriverVersion([string]$AdapterName, [string]$RawVersion, [string]$RadeonSoftwareVersion = '') {
    $rv = "$RawVersion".Trim()
    $an = "$AdapterName".Trim()
    if ($an -match 'NVIDIA|GeForce|Quadro|RTX|GTX|TITAN') {
        if ($rv -match '^\d+\.\d+\.(\d+)\.(\d{4})$') {
            $third = $Matches[1]
            $d = $third.Substring($third.Length - 1, 1) + $Matches[2]
            return ($d.Substring(0, 3) + '.' + $d.Substring(3, 2))
        }
    } elseif ($an -match 'AMD|Radeon') {
        $rad = "$RadeonSoftwareVersion".Trim()
        if ($rad -and $rad -match '^[0-9]+(?:\.[0-9]+){1,3}$') { return "Adrenalin $rad" }
    } elseif ($an -match 'Intel|Arc|Iris|UHD') {
        if ($rv -match '^\d+\.\d+\.(\d+\.\d+)$') { return $Matches[1] }
    }
    return ''
}

# Formats a registry or WMI driver date into ISO yyyy-MM-dd ('' if unparseable).
function Format-DriverDate($RawDate) {
    if ($null -eq $RawDate) { return '' }
    if ($RawDate -is [datetime]) { return $RawDate.ToString('yyyy-MM-dd', $inv) }
    $s = "$RawDate".Trim()
    if (-not $s) { return '' }
    if ($s -match '^(\d{1,2})-(\d{1,2})-(\d{4})$') {
        return ('{0:D4}-{1:D2}-{2:D2}' -f [int]$Matches[3], [int]$Matches[1], [int]$Matches[2])
    }
    if ($s -match '^(\d{4})-(\d{1,2})-(\d{1,2})') {
        return ('{0:D4}-{1:D2}-{2:D2}' -f [int]$Matches[1], [int]$Matches[2], [int]$Matches[3])
    }
    if ($s -match '^(\d{4})(\d{2})(\d{2})') {
        return "$($Matches[1])-$($Matches[2])-$($Matches[3])"
    }
    try {
        $dt = [datetime]::Parse($s, $inv)
        return $dt.ToString('yyyy-MM-dd', $inv)
    } catch { return '' }
}

# Reads non-elevated GPU driver date and AMD RadeonSoftwareVersion from the display class registry key.
function Get-CardRegistryInfo([string]$AdapterName) {
    $res = @{ DriverVersion = ''; DriverDate = ''; RadeonVersion = '' }
    if (-not $AdapterName) { return $res }
    try {
        $cls = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
        foreach ($key in (Get-ChildItem $cls -ErrorAction SilentlyContinue)) {
            if ($key.PSChildName -notmatch '^\d{4}$') { continue }
            $p = Get-ItemProperty $key.PSPath -ErrorAction SilentlyContinue
            if (-not $p -or -not $p.DriverDesc) { continue }
            $desc = "$($p.DriverDesc)".Trim()
            if ($desc -eq $AdapterName -or $desc -like "*$AdapterName*" -or $AdapterName -like "*$desc*") {
                if ($p.DriverVersion) { $res.DriverVersion = "$($p.DriverVersion)".Trim() }
                if ($p.DriverDate) { $res.DriverDate = Format-DriverDate $p.DriverDate }
                if ($p.RadeonSoftwareVersion) { $res.RadeonVersion = "$($p.RadeonSoftwareVersion)".Trim() }
                break
            }
        }
    } catch { }
    return $res
}

# Reads monitor resolution, refresh rate, display scaling, Windows VRR and HDR state without elevation.
function Get-DisplayInfo([string]$AdapterName) {
    $info = @{ Width = 0; Height = 0; RefreshHz = 0; ScalingPct = 0; Vrr = ''; Hdr = ''; DriverDate = ''; MatchedAdapter = $false }
    try {
        $vcs = @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 3 -ErrorAction SilentlyContinue)
        $pick = $null
        if ($AdapterName) {
            $pick = $vcs | Where-Object { $_.Name -eq $AdapterName -and $_.CurrentHorizontalResolution -gt 0 } | Select-Object -First 1
            if (-not $pick) {
                $pick = $vcs | Where-Object { $_.Name -like "*$AdapterName*" -and $_.CurrentHorizontalResolution -gt 0 } | Select-Object -First 1
            }
            if ($pick) {
                $info.MatchedAdapter = $true
            } else {
                $anyNamed = $vcs | Where-Object { $_.Name -eq $AdapterName } | Select-Object -First 1
                if ($anyNamed) {
                    $info.MatchedAdapter = $true
                    if ($anyNamed.DriverDate) { $info.DriverDate = Format-DriverDate $anyNamed.DriverDate }
                }
            }
        }
        if (-not $pick) {
            $pick = $vcs | Where-Object { $_.CurrentHorizontalResolution -gt 0 } | Select-Object -First 1
        }
        if ($pick) {
            $info.Width = [int]$pick.CurrentHorizontalResolution
            $info.Height = [int]$pick.CurrentVerticalResolution
            if ($pick.CurrentRefreshRate -and [int]$pick.CurrentRefreshRate -gt 0) { $info.RefreshHz = [int]$pick.CurrentRefreshRate }
            if ($info.MatchedAdapter -and -not $info.DriverDate -and $pick.DriverDate) { $info.DriverDate = Format-DriverDate $pick.DriverDate }
        }
    } catch { }
    try {
        $dpi = (Get-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics' -ErrorAction SilentlyContinue).AppliedDPI
        if (-not $dpi) { $dpi = (Get-ItemProperty 'HKCU:\Control Panel\Desktop' -ErrorAction SilentlyContinue).LogPixels }
        if ($dpi -and [int]$dpi -ge 72 -and [int]$dpi -le 480) {
            $info.ScalingPct = [int][math]::Round([double]$dpi * 100.0 / 96.0)
        }
    } catch { }
    try {
        $ugp = (Get-ItemProperty 'HKCU:\Software\Microsoft\DirectX\UserGpuPreferences' -ErrorAction SilentlyContinue).DirectXUserGlobalSettings
        if ("$ugp" -match 'VRROptimizeEnable=1') { $info.Vrr = 'on' }
        elseif ("$ugp" -match 'VRROptimizeEnable=0') { $info.Vrr = 'off' }
        else { $info.Vrr = 'default' }
    } catch { }
    try {
        $mds = @(Get-ChildItem 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers\MonitorDataStore' -ErrorAction SilentlyContinue)
        $sawOn = $false; $sawOff = $false
        foreach ($m in $mds) {
            $mp = Get-ItemProperty $m.PSPath -ErrorAction SilentlyContinue
            if ($null -eq $mp) { continue }
            if ($mp.HDREnabled -eq 1 -or $mp.AdvancedColorEnabled -eq 1) { $sawOn = $true }
            elseif ($mp.HDREnabled -eq 0 -or $mp.AdvancedColorEnabled -eq 0) { $sawOff = $true }
        }
        if ($sawOn) { $info.Hdr = 'on' } elseif ($sawOff) { $info.Hdr = 'off' }
    } catch { }
    return $info
}

# Pure check for whether a folder sits under a protected or synced place (yes/no flags only, no path output).
function Test-ProtectedOrSyncedFolder([string]$FolderPath, [string[]]$OneDriveRoots = @()) {
    $p = "$FolderPath".Trim()
    $pf = $false; $od = $false; $dt = $false; $net = $false
    if ($p) {
        if ($p -match '^[A-Za-z]:\\Program Files(?: \(x86\))?(?:\\|$)') { $pf = $true }
        if ($p -match '(?i)\\OneDrive(?:\s*-\s*[^\\]+)?(?:\\|$)') { $od = $true }
        foreach ($r in $OneDriveRoots) {
            $rt = "$r".Trim().TrimEnd('\')
            if ($rt.Length -ge 3 -and ($p.Equals($rt, [StringComparison]::OrdinalIgnoreCase) -or $p.StartsWith("$rt\", [StringComparison]::OrdinalIgnoreCase))) { $od = $true }
        }
        if ($p -match '(?i)\\Desktop(?:\\|$)') { $dt = $true }
        if ($p.StartsWith('\\') -or $p.StartsWith('//')) { $net = $true }
        elseif ($p -match '^([A-Za-z]:)') {
            try {
                $di = [IO.DriveInfo]::new($Matches[1])
                if ($di.DriveType -eq [IO.DriveType]::Network) { $net = $true }
            } catch { }
        }
    }
    return @{ ProgramFiles = $pf; OneDrive = $od; Desktop = $dt; Network = $net }
}

# Free disk space in GB for the drive holding $FolderPath (drive letter and number only, never a path).
function Get-DriveFreeGB([string]$FolderPath) {
    if (-not $FolderPath -or $FolderPath -notmatch '^([A-Za-z]:)') { return $null }
    $drv = $Matches[1].ToUpperInvariant()
    try {
        $di = [IO.DriveInfo]::new($drv)
        if ($di.IsReady) {
            return @{ Drive = $drv; FreeGB = [math]::Round(($di.AvailableFreeSpace / 1GB), 1) }
        }
    } catch { }
    return $null
}

# Fixed allow-list of overlay / capture process names known to hook Direct3D.
# Never emits any process name outside this fixed list.
function Get-MatchingOverlays([string[]]$ProcessNames) {
    $allow = [ordered]@{
        'rtss'                              = 'RTSS'
        'rtsshooksloader64'                 = 'RTSS'
        'msiafterburner'                    = 'MSI Afterburner'
        'obs64'                             = 'OBS'
        'obs32'                             = 'OBS'
        'streamlabs obs'                    = 'Streamlabs'
        'discord'                           = 'Discord'
        'discordptb'                        = 'Discord'
        'discordcanary'                     = 'Discord'
        'gameoverlayui'                     = 'Steam Overlay'
        'eosoverlayrenderer-win64-shipping' = 'Epic Overlay'
        'overwolf'                          = 'Overwolf'
        'overwolfbrowser'                   = 'Overwolf'
        'medal'                             = 'Medal'
        'medalencoder'                      = 'Medal'
        'specialk'                          = 'SpecialK'
        'specialk64'                        = 'SpecialK'
        'nvidia overlay'                    = 'NVIDIA Overlay'
        'nvidia share'                      = 'NVIDIA Overlay'
        'gamebar'                           = 'Xbox Game Bar'
        'capframex'                         = 'CapFrameX'
        'presentmon'                        = 'PresentMon'
        'losslessscaling'                   = 'Lossless Scaling'
        'fraps'                             = 'Fraps'
        'bdcam'                             = 'Bandicam'
        'bandicam'                          = 'Bandicam'
        'dxtory'                            = 'Dxtory'
        'razercortex'                       = 'Razer Cortex'
        'outplayed'                         = 'Outplayed'
        'reshade'                           = 'ReShade'
    }
    $hits = New-Object System.Collections.Generic.List[string]
    foreach ($pn in @($ProcessNames)) {
        $key = "$pn".Trim().ToLowerInvariant() -replace '\.exe$', ''
        if ($key -and $allow.Contains($key)) {
            $label = $allow[$key]
            if (-not $hits.Contains($label)) { $hits.Add($label) }
        }
    }
    return @($hits)
}

# The DLLs of other programs a run's log names inside the game's process, as crates\xiaohu-core\src\guests.rs writes them
# there. Only a name of this list comes out, never another word of the log.
$script:guestNames = @(
    'GameOverlayRenderer64.dll', 'DiscordHook64.dll', 'EOSOVH-Win64-Shipping.dll', 'igo64.dll', 'OWClient.dll', 'medal-hook64.dll',
    'graphics-hook64.dll', 'nvspcap64.dll', 'amdihk64.dll', 'fraps64.dll', 'bdcap64.dll', 'mumble_ol_x64.dll', 'RTSSHooks64.dll',
    'SpecialK64.dll', 'NvCamera64.dll', 'nvngx_truehdr.dll', 'ReShade64.dll', 'OptiScaler.dll', 'MochizukiNrRuntime.dll', 'LmxxfNrRuntime.dll', 'NahimicOSD.dll', 'Nahimic2OSD.dll',
    'SS2OSD.dll', "dxgi.dll (not Windows' own)", "d3d12.dll (not Windows' own)")
function Read-GuestNames([string]$Msg) {
    if ($Msg -notmatch "^other programs' modules in the game's process: ([^;]+);") { return }
    foreach ($name in ($Matches[1] -split ', ')) { if ($script:guestNames -ccontains $name) { $name } }
}

# Reads Windows Game Mode, active power plan name, and Defender Controlled Folder Access without elevation.
function Get-WindowsGameEnv {
    $res = @{ GameMode = ''; PowerPlan = ''; DefenderCfa = '' }
    try {
        $gm = (Get-ItemProperty 'HKCU:\Software\Microsoft\GameBar' -ErrorAction SilentlyContinue).AutoGameModeEnabled
        if ($null -eq $gm) { $res.GameMode = 'on (default)' }
        elseif ([int]$gm -eq 0) { $res.GameMode = 'off' }
        else { $res.GameMode = 'on' }
    } catch { }
    try {
        $guid = "$((Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes' -ErrorAction SilentlyContinue).ActivePowerScheme)".Trim().ToLowerInvariant()
        if ($guid) {
            $known = @{
                '381b4222-f694-41f0-9685-ff5bb260df2e' = 'Balanced'
                '8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c' = 'High performance'
                'a1841308-3541-4fab-bc81-f71556f20b4a' = 'Power saver'
                'e9a42b02-d5df-448d-aa00-03f14749eb61' = 'Ultimate Performance'
            }
            if ($known.ContainsKey($guid)) {
                $res.PowerPlan = $known[$guid]
            } else {
                $fn = "$((Get-ItemProperty "HKLM:\SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes\$guid" -ErrorAction SilentlyContinue).FriendlyName)".Trim()
                if ($fn -match '^@.*,\s*(.+)$') { $fn = $Matches[1].Trim() }
                # (A plan of the player's own has the name they gave it.)
                if ($fn) { $res.PowerPlan = if ($fn -match '^(?:AMD Ryzen\S* (?:Balanced|High Performance|Power Saver)|Bitsum Highest Performance)$') { $fn } else { 'of another name' } }
            }
        }
    } catch { }
    try {
        $cfa = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows Defender\Windows Defender Exploit Guard\Controlled Folder Access' -ErrorAction SilentlyContinue).EnableControlledFolderAccess
        if ($null -ne $cfa) {
            $ci = [int]$cfa
            $res.DefenderCfa = if ($ci -eq 0) { 'off' } elseif ($ci -eq 1) { 'on' } elseif ($ci -eq 2) { 'audit' } else { "state $ci" }
        }
    } catch { }
    return $res
}

function Test-ReportVramPoolsEnabled {
    $primary = $env:XIAOHU_REPORT_VRAM_POOLS
    $alias = $env:VICTORY_REPORT_VRAM_POOLS
    $raw = if ($null -ne $primary -and $primary.Trim() -ne '') {
        $primary
    } elseif ($null -ne $alias -and $alias.Trim() -ne '') {
        $alias
    } else {
        $null
    }
    if ($null -eq $raw) { return $true }
    $v = $raw.Trim().Trim('"').ToLowerInvariant()
    return -not ($v -in @('0', 'off', 'false', 'no'))
}

function Update-HostMemSnapshot($Run, [string]$Text, [regex]$HostMemRe) {
    $usedMB = 0; $budMB = 0
    $hm = $HostMemRe.Match($Text)
    if ($hm.Success) {
        $usedMB = [int]$hm.Groups[1].Value
        $budMB = [int]$hm.Groups[2].Value
        $Run.VramPeakMB = [math]::Max($Run.VramPeakMB, $usedMB)
        if ($budMB -gt 0) {
            $Run.VramBudgetMB = $budMB
            if ($budMB -lt $Run.VramBudgetMinMB) { $Run.VramBudgetMinMB = $budMB }
        }
    }
    if ($Text -match 'on the card (\d+):\s*([^;]+)') {
        $cardMB = [int]$Matches[1]
        $poolList = $Matches[2].Trim()
        $poolItems = @([regex]::Split($poolList, ',\s*(?![^()]*\))') | ForEach-Object { $_.Trim() } | Where-Object { $_ })
        $topPools = ($poolItems | Select-Object -First 4) -join ', '
        $freeMB = $null
        if ($Text -match "free in the layer's heaps there (\d+)") { $freeMB = [int]$Matches[1] }
        $unnamedMB = $null
        if ($Text -match 'on the card and in no pool [^:]*:\s*(-?\d+)') { $unnamedMB = [int]$Matches[1] }
        $rank = if ($usedMB -gt 0) { $usedMB } else { $cardMB }
        if ($topPools -and $rank -gt 0 -and $rank -ge $Run.VramPoolsPeakRank) {
            $Run.VramPoolsPeakRank = $rank
            $Run.VramPoolsCardMB = $cardMB
            $Run.VramPoolsTop = $topPools
            $Run.VramPoolsFreeMB = $freeMB
            $Run.VramPoolsUnnamedMB = $unnamedMB
            $Run.VramPoolsSysUsedMB = $usedMB
            $Run.VramPoolsSysBudgetMB = $budMB
        }
    }
}

# The numbers of one run log (supports both Xiaohu v2.3 victory_gpu and Xiaohu/Xiaohu v3 xiaohu_gpu lines).
# ---- What versions from 3.4.8 on say in the log ----------------------------------------------------------------
# Their lines name what a long frame waited for, how the picture gets to the screen, refused memory and more. It is
# gathered in $Run.News ($null: not one such line). Only numbers and fixed words are kept: no text of the log gets from
# here into the report.
$script:newsTargets = @{ 'victory_hle::modules::wasapi' = $true; 'victory_hle::modules::files' = $true; 'victory_hle::modules::apu' = $true }
foreach ($n in 'cardclock', 'reflex', 'long_frames', 'screenpath', 'picturewatch', 'upload_reserve', 'pager', 'loadwatch', 'device', 'host', 'draw', 'descriptor::host', 'descriptor::stage') {
    $script:newsTargets["victory_gpu::$n"] = $true
}
$script:newsTargets['victory_gpu::dlss_nr'] = $true
$script:newsTargets['victory::amdnr'] = $true

function Get-RunNews($Run) {
    if (-not $Run.News) {
        $Run.News = @{
            Long = $null; Longest = $null; HeapsMs = 0.0; PipesMs = 0.0; Held = $null; Landed = $null
            Hitches = 0; HitchMs = 0.0; FreeRamMB = -1
            ScreenAt = $null; ScreenNow = ''; ScreenSecs = @{}; ScreenSize = ''; Waited = 0; Presents = 0; OtherScreen = $false
            Refused = 0; Paid = 0; PaidMB = 0; PaidMs = 0.0; Without = 0; RefusedBeforeReset = $false
            RescueStops = 0; RescueWaits = 0; RescueMB = 0
            LightLines = 0; LightsLeast = -1; LightsMost = 0; Flashes = 0; FlashesInLine = 0; FlashWorst = ''
            WaitBodies = 0; WaitCulls = 0; LateBusyPct = 0
            ReadsRefused = 0; ReadError = 0
            MixLate = 0; MixLongest = -1; MixOurs = 0
        }
    }
    return $Run.News
}

# The time since the last `screen:` line belongs to what that line said.
function Add-ScreenTime($News, $Until) {
    if ($News.ScreenNow -and $News.ScreenAt -and $Until) {
        $News.ScreenSecs[$News.ScreenNow] = [double]$News.ScreenSecs[$News.ScreenNow] + [math]::Max(0.0, ($Until - $News.ScreenAt).TotalSeconds)
        $News.ScreenAt = $Until
    }
}

# Which reason a `screen:` line names first: that one counts.
function Get-ScreenReason([string]$Text) {
    if ($Text.StartsWith('it does not fill the screen')) { return 'window' }
    if ($Text.StartsWith('it is kept one pixel short')) { return 'larger' }
    if ($Text.StartsWith('the taskbar')) { return 'taskbar' }
    if ($Text -match '^\d+ other window') { return 'in front' }
    if ($Text.StartsWith('this screen hangs on another')) { return 'other card' }
    if ($Text.StartsWith('its presents wait')) { return 'waits' }
    return 'unknown'
}

# The five-second lines of the world side by side: how long a frame took, how much was drawn, and who was waited for.
function Read-SpeedLook($Run, [string]$Msg) {
    if ($Msg.IndexOf(' draws/frame') -ge 0) {
        if ($Msg -match '([\d.]+) ms/frame \(([\d.]+)(?: ms)? preparing.*?(\d+) draws/frame.*?the card about (\d+)% busy' -and [int]$Matches[3] -ge 1000) {
            $Run.SpeedLooks.Add(@{ Ms = [double]::Parse($Matches[1], $inv); Prep = [double]::Parse($Matches[2], $inv); Draws = [int]$Matches[3]; Busy = [int]$Matches[4]; Sleep = -1.0; Over = $null })
            $Run.SpeedLookOpen = $true
        } else { $Run.SpeedLookOpen = $false }
    } elseif ($Run.SpeedLookOpen -and $Msg -match "card memory, the system's count: the card's own in use (\d+) MB of a budget of (\d+) MB" -and [int]$Matches[2] -gt 0) {
        $Run.SpeedLooks[$Run.SpeedLooks.Count - 1].Over = [int]$Matches[1] -gt [int]$Matches[2]
    }
}

# Who limits the frame rate in this run, or $null with fewer than three looks. Cost: how many times longer a frame took
# while the card's memory was over its budget, against looks of the same run with about as much drawn (0: cannot be said).
function Get-SpeedFact($Run) {
    $looks = @($Run.SpeedLooks | Where-Object { $_.Ms -gt 0 -and $_.Ms -lt 1000 })
    if ($looks.Count -lt 3) { return $null }
    $ms = Get-Median ([double[]]@($looks | ForEach-Object { $_.Ms }))
    $sleeps = [double[]]@($looks | Where-Object { $_.Sleep -ge 0 } | ForEach-Object { $_.Sleep })
    $known = @($looks | Where-Object { $null -ne $_.Over })
    $over = @($known | Where-Object { $_.Over })
    $sum = 0.0; $n = 0
    foreach ($band in ($known | Group-Object { [int][math]::Floor($_.Draws / 1500.0) })) {
        $in = @($band.Group | Where-Object { $_.Over }); $out = @($band.Group | Where-Object { -not $_.Over })
        if ($in.Count -lt 3 -or $out.Count -lt 3) { continue }
        $sum += $in.Count * (Get-Median ([double[]]@($in | ForEach-Object { $_.Ms }))) / (Get-Median ([double[]]@($out | ForEach-Object { $_.Ms }))); $n += $in.Count
    }
    $free = @($looks | Where-Object { $_.Busy -lt 85 }).Count / [double]$looks.Count
    $cap = 0.0
    if ($Run.InEffectMode -and "$($Run.InEffectMode['fps_cap'])" -match '^(title default|[\d.]+)') {
        $cap = if ($Matches[1] -ne 'title default') { [double]::Parse($Matches[1], $inv) }
            elseif ($Run.InEffectTitleDefaults -and "$($Run.InEffectTitleDefaults['fps_cap'])" -match '^[\d.]+$') { [double]::Parse($Matches[0], $inv) } else { 0.0 }
    }
    $fps = 1000.0 / $ms
    $slept = if ($sleeps.Count) { Get-Median $sleeps } else { -1.0 }
    $atCap = $cap -gt 0 -and $fps -ge $cap * 0.95
    return @{
        Fps = $fps; Ms = $ms; Looks = $looks.Count; Cap = $cap; AtCap = [bool]$atCap
        Draws = [int](Get-Median ([double[]]@($looks | ForEach-Object { $_.Draws }))); Prep = Get-Median ([double[]]@($looks | ForEach-Object { $_.Prep }))
        Busy = [int](Get-Median ([double[]]@($looks | ForEach-Object { $_.Busy }))); Free = $free; Sleep = $slept
        OverShare = if ($known.Count) { $over.Count / [double]$known.Count } else { 0.0 }; Cost = if ($n -ge 5) { $sum / $n } else { 0.0 }
        # The driver lets the game sleep before a frame when the card is behind: no such sleep, and a card with time left.
        Processor = [bool](-not $atCap -and $fps -lt 40.0 -and $free -ge 0.5 -and $slept -lt 1.0)
    }
}

# One log line of a target in $newsTargets.
function Read-NewsLine($Run, [string]$Target, [string]$Msg, $At) {
    $num = { param($s) [double]::Parse($s, $inv) }
    switch ($Target) {
        'victory_gpu::long_frames' {
            if (-not $Msg.StartsWith('long frames: ')) { return }
            $w = Get-RunNews $Run
            if ($Msg -match '; since the start (\d+), (\d+) ms: memory or pipelines made on a frame thread (\d+) \((\d+) ms\), the card (\d+) \((\d+) ms\), the rest of the PC on the processors (\d+) \((\d+) ms\), unnamed (\d+) \((\d+) ms\)') {
                $w.Long = @{ N = [int]$Matches[1]; Ms = [int]$Matches[2]; Made = [int]$Matches[3]; MadeMs = [int]$Matches[4]; Card = [int]$Matches[5]; CardMs = [int]$Matches[6]
                    Others = [int]$Matches[7]; OthersMs = [int]$Matches[8]; Unnamed = [int]$Matches[9]; UnnamedMs = [int]$Matches[10]; More = '' }
                # Newer builds name three more: here they stay among the unnamed, and the numbers say how many they are.
                if ($Msg -match '; since the start .*?, our work on submissions (\d+) \((\d+) ms\), the present call (\d+) \((\d+) ms\), a PC as full as ever (\d+) \((\d+) ms\)') {
                    $w.Long.Unnamed += [int]$Matches[1] + [int]$Matches[3] + [int]$Matches[5]
                    $w.Long.UnnamedMs += [int]$Matches[2] + [int]$Matches[4] + [int]$Matches[6]
                    if ([int]$Matches[1] + [int]$Matches[3] + [int]$Matches[5]) {
                        $w.Long.More = ", of them our submissions $($Matches[1]) ($($Matches[2])), present $($Matches[3]) ($($Matches[4])), full PC $($Matches[5]) ($($Matches[6]))"
                    }
                }
            }
            if ($Msg -match '; of (\d+) processors the game held ([\d.]+) in them and the rest of the PC \([^)]*\) ([\d.]+), in all frames ([\d.]+) and ([\d.]+)') {
                $w.Held = @{ Of = [int]$Matches[1]; Game = & $num $Matches[2]; Rest = & $num $Matches[3]; GameAll = & $num $Matches[4]; RestAll = & $num $Matches[5] }
            }
            if ($Msg -match '; made in 10 ms ([\d.]+) in the long ones, ([\d.]+) in all') {
                $w.Landed = @{ Long = & $num $Matches[1]; All = & $num $Matches[2] }
            }
            if ($Msg -match '; the longest, frame \d+, took ([\d.]+) ms: ([\d.]+) ms heaps made, ([\d.]+) ms pipelines waited for, ([\d.]+) ms waiting for the card, ([\d.]+) ms work on submissions, (\d+) storage reads \(([\d.]+) ms\)') {
                $one = @{ Ms = & $num $Matches[1]; Heaps = & $num $Matches[2]; Pipes = & $num $Matches[3]; Card = & $num $Matches[4]; Subs = & $num $Matches[5]
                    Reads = [int]$Matches[6]; ReadMs = & $num $Matches[7]; Textures = -1; After = -1.0 }
                if ($Msg -match '; streamed textures in the longest: (\d+) made') { $one.Textures = [int]$Matches[1] }
                if ($Msg -match '; the longest came ([\d.]+) s after') { $one.After = & $num $Matches[1] }
                $w.HeapsMs += $one.Heaps; $w.PipesMs += $one.Pipes
                if (-not $w.Longest -or $one.Ms -gt $w.Longest.Ms) { $w.Longest = $one }
            }
        }
        'victory_gpu::screenpath' {
            $now = ''
            if ($Msg -match '^screen: your window (is|may be) drawn by Windows \(composed\): less smooth, because (.+?)\. What helps: ') {
                $now = "$(if ($Matches[1] -eq 'is') { 'composed' } else { 'maybe' }): $(Get-ScreenReason $Matches[2])"
            } elseif ($Msg.StartsWith('screen: the picture should go to the screen directly')) { $now = 'direct' }
            if (-not $now) { return }
            $w = Get-RunNews $Run
            Add-ScreenTime $w $At
            $w.ScreenNow = $now; $w.ScreenAt = $At
            if ($Msg -match '\((\d+x\d+ of \d+x\d+)\)') { $w.ScreenSize = $Matches[1] }
            if ($Msg.Contains('this screen hangs on another graphics chip')) { $w.OtherScreen = $true }
            if ($Msg -match '\bwaited=(\d+) presents=(\d+)') { $w.Waited += [int]$Matches[1]; $w.Presents += [int]$Matches[2] }
        }
        'victory_gpu::picturewatch' {
            foreach ($guest in @(Read-GuestNames $Msg)) { if ($Run.Guests -cnotcontains $guest) { $Run.Guests += $guest } }
            if ($Msg -notmatch "^the title's lights, as it draws them: (.+)$") { return }
            $w = Get-RunNews $Run
            $w.LightLines++
            foreach ($part in ($Matches[1] -split '; ')) {
                if ($part -match '^lights near the camera (\d+) to (\d+),') {
                    if ($w.LightsLeast -lt 0 -or [int]$Matches[1] -lt $w.LightsLeast) { $w.LightsLeast = [int]$Matches[1] }
                    $w.LightsMost = [math]::Max($w.LightsMost, [int]$Matches[2])
                }
                if ($part -match ', (\d+) times gone for one to \d+ frames and back \(the most from (\d+) to (\d+)\)') {
                    $w.Flashes += [int]$Matches[1]
                    if ([int]$Matches[1] -gt $w.FlashesInLine) { $w.FlashesInLine = [int]$Matches[1]; $w.FlashWorst = "$($Matches[2]) to $($Matches[3])" }
                }
            }
        }
        'victory_gpu::upload_reserve' {
            if (-not $Msg.StartsWith('upload memory ')) { return }
            $w = Get-RunNews $Run
            if ($Msg.StartsWith('upload memory was refused before the device removal')) {
                $w.RefusedBeforeReset = $true
                if ($Msg -match '\bwithout=(\d+)') { $w.Without = [math]::Max($w.Without, [int64]$Matches[1]) }
                if ($Msg -match '\bpaid=(\d+)') { $w.Paid = [math]::Max($w.Paid, [int64]$Matches[1]) }
            } elseif ($Msg.Contains('went up through the reserve')) {
                if ($Msg -match '\btimes=(\d+)') { $w.Paid = [math]::Max($w.Paid, [int64]$Matches[1]) }
                if ($Msg -match '\btotal_mb=(\d+)') { $w.PaidMB = [math]::Max($w.PaidMB, [int64]$Matches[1]) }
                if ($Msg -match '\blongest_us=(\d+)') { $w.PaidMs = [math]::Max($w.PaidMs, [double]$Matches[1] / 1000.0) }
            } elseif ($Msg.Contains('goes to the card without bytes') -and $Msg -match '\btimes=(\d+)') {
                $w.Without = [math]::Max($w.Without, [int64]$Matches[1])
            }
        }
        'victory_gpu::reflex' {
            if ($Run.SpeedLooks.Count -and $Msg -match 'Reflex: \d+ sleeps before a game tick since the last line, ([\d.]+) ms on average') {
                $Run.SpeedLooks[$Run.SpeedLooks.Count - 1].Sleep = & $num $Matches[1]
            }
        }
        'victory_gpu::dlss_nr' {
            # DLSS 5 with the player's own file: the last line of each kind (crates\xiaohu-gpu\src\dlss_nr.rs).
            if ($Msg -notmatch '^DLSS 5: (.+)$') { return }
            $t = $Matches[1]
            $kind = if ($t -match '^nvngx_dlssnr|^no nvngx_dlssnr') { 'file' } elseif ($t.StartsWith("NVIDIA's answer")) { 'answer' } elseif ($t.StartsWith('the feature was')) { 'made' }
                elseif ($t.StartsWith('running')) { 'first' } elseif ($t.StartsWith('the last minute')) { 'minute' } else { 'stopped' }
            $Run.Dlss5[$kind] = $t.Trim()
        }
        'victory::amdnr' {
            # The player's own AMDNR: the last line of each kind (apps\xiaohu\src\amdnr.rs).
            if ($Msg -notmatch '^AMDNR: (.+)$') { return }
            $t = $Matches[1]
            $kind = if ($t.StartsWith('found in')) { 'found' } elseif ($t -match '^(loaded|not loaded|switched off)') { 'loaded' } elseif ($t.StartsWith('the start came')) { 'through' } else { 'frames' }
            $Run.Amdnr[$kind] = $t.Trim()
        }
        'victory_gpu::cardclock' {
            if ($Msg -notmatch '^card clock: (\d+) looks: (\d+) of (\d+) MHz in the middle, lowest \d+; power (\d+|\?) of (\d+|\?) W allowed; (\d+|\?) C at most; state P(\d+|\?); held back by power (\d+), heat (\d+), the power supply (\d+), set clocks (\d+), nothing to do (\d+); link generation (\d+|\?) x(\d+|\?)$') { return }
            if (-not $Run.World) { return }
            if (-not $Run.CardClock) { $Run.CardClock = @{ Looks = 0; Mhz = (New-Object System.Collections.Generic.List[double]); Max = 0; Watts = '?'; Limit = '?'; Heat = -1; Power = 0; Hot = 0; Supply = 0; Set = 0; Idle = 0; Link = '' } }
            $c = $Run.CardClock
            $c.Looks += [int]$Matches[1]; $c.Mhz.Add([double]$Matches[2]); $c.Max = [math]::Max($c.Max, [int]$Matches[3])
            $c.Watts = $Matches[4]; $c.Limit = $Matches[5]; if ($Matches[6] -ne '?') { $c.Heat = [math]::Max($c.Heat, [int]$Matches[6]) }
            $c.Power += [int]$Matches[8]; $c.Hot += [int]$Matches[9]; $c.Supply += [int]$Matches[10]; $c.Set += [int]$Matches[11]; $c.Idle += [int]$Matches[12]
            $c.Link = "generation $($Matches[13]) x$($Matches[14])"
        }
        'victory_gpu::host' {
            Read-SpeedLook $Run $Msg
            # After a reset every request fails (0x887A....): that is no lack of memory.
            if ($Msg.StartsWith('host buffers: no upload buffer (') -and -not $Run.DeviceRemoved -and $Msg -notmatch '(?i)887A00' -and $Msg -match '\btimes=(\d+)') {
                $times = [int64]$Matches[1]
                $w = Get-RunNews $Run
                $w.Refused = [math]::Max($w.Refused, $times)
            }
        }
        'victory_gpu::pager' {
            if ($Msg.StartsWith('streamed memory: the title waited for streaming with its pool full') -and $Msg -match '\bat_its_stop=(\d+) in_a_wait=(\d+)') {
                $w = Get-RunNews $Run
                $w.RescueStops = [int]$Matches[1]; $w.RescueWaits = [int]$Matches[2]
                if ($Msg -match 'budget was raised to (\d+) MB') { $w.RescueMB = [math]::Max($w.RescueMB, [int]$Matches[1]) }
            }
        }
        'victory_gpu::loadwatch' {
            if ($Msg -match '^hitch: frame \d+ took ([\d.]+) ms') {
                $w = Get-RunNews $Run
                $w.Hitches++
                $w.HitchMs = [math]::Max($w.HitchMs, (& $num $Matches[1]))
                if ($Msg -match '; free RAM (\d+) MB' -and ($w.FreeRamMB -lt 0 -or [int]$Matches[1] -lt $w.FreeRamMB)) { $w.FreeRamMB = [int]$Matches[1] }
            } elseif ($Msg -match '^loading:.*? ([\d.]+) s \([\d.]+ s without a world.*?MB of the files \((hard disk|SSD|drive of unknown kind)\).*?\((\d+)% of that waiting for the drive\)') {
                # (Older versions write this one too. Over three minutes it is the first start, menus counted in.)
                $secs = & $num $Matches[1]
                if ($secs -gt $Run.LoadSecs -and $secs -le 180.0) { $Run.LoadSecs = $secs; $Run.LoadDrive = $Matches[2]; $Run.LoadDrivePct = [int]$Matches[3] }
            }
        }
        'victory_gpu::device' {
            if ($Msg.StartsWith('the screen does not hang on the card the game renders with')) { (Get-RunNews $Run).OtherScreen = $true }
        }
        'victory_gpu::draw' {
            if ($Msg.StartsWith('heap pass: submissions with a program that poses bodies') -and $Msg -match '\bbody=(\d+) cull=(\d+)') {
                $w = Get-RunNews $Run
                $w.WaitBodies = [math]::Max($w.WaitBodies, [int64]$Matches[1]); $w.WaitCulls = [math]::Max($w.WaitCulls, [int64]$Matches[2])
            }
        }
        # (The three below are in older logs too: no News for them.)
        'victory_gpu::descriptor::host' {
            if ($Msg.StartsWith('host view heap: title view writes in last minute') -and $Msg -match '\bpast_host_limit=(\d+)') {
                $Run.ViewsPast += [int64]$Matches[1]
                if ($Msg -match '\bhighest_ever=(\d+) host_title_limit=(\d+)') { $Run.ViewHighest = [int64]$Matches[1]; $Run.ViewLimit = [int64]$Matches[2] }
            } elseif ($Msg.StartsWith('dynamic descriptor slots: no free run') -and $Msg -match '\bfailures=(\d+)') {
                $Run.ViewsRefused = [math]::Max($Run.ViewsRefused, [int64]$Matches[1])
            }
        }
        'victory_gpu::descriptor::stage' {
            if ($Msg.StartsWith('staged views: the staged region is full')) { $Run.ViewsStagedFull = $true }
        }
        'victory_hle::modules::files' {
            if ($Msg.StartsWith('ReadFile: Windows refused a read of a file') -and $Msg -match '\btimes=(\d+) error=(\d+)') {
                $times = [int64]$Matches[1]; $err = [int]$Matches[2]
                # Some errors are the drive's own; others count only when they do not end.
                if ($times -ge 64 -or ($times -ge 2 -and $err -in 21, 23, 27, 55, 59, 64, 121, 225, 433, 483, 1117, 1167, 1392, 1450)) {
                    $w = Get-RunNews $Run
                    if ($times -gt $w.ReadsRefused) { $w.ReadsRefused = $times; $w.ReadError = $err }
                }
            }
        }
        'victory_hle::modules::apu' {
            if ($Msg.StartsWith('audio: the title''s mixer came round late') -and $Msg -match '\blate=(\d+) rounds=\d+ longest_ms=(\d+) our_decoding_ms=(\d+)') {
                $w = Get-RunNews $Run
                $w.MixLate += [int]$Matches[1]
                if ([int]$Matches[2] -gt $w.MixLongest) { $w.MixLongest = [int]$Matches[2]; $w.MixOurs = [int]$Matches[3] }
            }
        }
        'victory_hle::modules::wasapi' {
            if ($Msg.StartsWith('audio: the device ran dry')) { $null = Get-RunNews $Run }
            elseif ($Msg.StartsWith('audio: the XMA decoder came too late')) {
                $w = Get-RunNews $Run
                if ($Msg -match '\bpc_busy_percent=(\d+)') { $w.LateBusyPct = [math]::Max($w.LateBusyPct, [int]$Matches[1]) }
            }
        }
    }
}

function Read-RunLog([string]$Path) {
    $r = @{ Header = ''; First = $null; Last = $null; World = $null; Fps = (New-Object Collections.Generic.List[double]); HostFps = (New-Object Collections.Generic.List[double]); Shown = (New-Object Collections.Generic.List[double]); FgOn = $false; Over50 = 0; Over100 = 0; Over33 = 0; Micro33To50 = 0; HasHealth = $false; HasFrameTimeCounts = $false
        MedianMs = (New-Object Collections.Generic.List[double]); P95Ms = (New-Object Collections.Generic.List[double]); P99Ms = (New-Object Collections.Generic.List[double])
        StepMedianMs = (New-Object Collections.Generic.List[double]); StepP95Ms = (New-Object Collections.Generic.List[double]); StepMaxMs = 0.0
        Longest = 0.0; Budget = 0; Oom = 0; Dropped = (New-Object Collections.Generic.List[double]); RaylessOut = $false; DroppedIndirect = (New-Object Collections.Generic.List[double]); Errors = 0; FirstErrors = @(); Warnings = 0; UniqueWarnings = 0; LastWarnings = @(); Stall = 0; NoProgress = 0
        Adapter = ''; Driver = ''; ExeArg = ''; Lines = 0; InfoLines = 0; WarnLines = 0; LogLevelHint = ''; HeaderAdapter = ''; TextureNoRoom = 0
        Stage = 0; HostCard = ''; Model = ''; Rejected = $false; Closed = $false; Card12Profile = ''
        Making = (New-Object Collections.Generic.List[object]); PipelineDiag = @(); PipelineWarnings = [ordered]@{}; Library = ''
        Layer = $null; LastCompiling = ''; LastCreation = ''; Tail = (New-Object 'Collections.Generic.Queue[string]'); Reasons = @(); ExitCode = $null
        # Startup / config
        BuildRev = ''; BuildProfile = ''; StartupConsole = ''; StartupDlssMode = ''; StartupDlssAvail = $null; StartupFgSummary = ''
        StartupDriver = ''; StartupVramMB = 0; StartupDxgiBudgetMB = 0; StartupRamTotalMB = 0; StartupRamAvailMB = 0; StartupCommitMB = 0
        HitchSamples = 0; LongestHitchUs = 0; HitchFields = ''; TopologySummary = ''; Cores = $null
        ShaderKey = ''; EffectiveSwitches = ''; StreamBound = ''; HwRtSwitch = ''; RtSwitches = @(); VsyncState = ''
        # Hitches & CPU saturation
        WorldHitches = (New-Object Collections.Generic.List[object]); AllHitches = (New-Object Collections.Generic.List[object])
        MinIdleCores = $null; TotalCores = 0.0; MaxBgSteal = 0.0; LowIdleSecs = 0; CpuSecs = 0
        # Console-instruction emulation (xiaohu_loader::console_insn)
        CpuLacks = ''; CpuPatched = ''; InsnPeakRate = 0; InsnPeakLine = ''; InsnHighSecs = 0
        # FrameGen, Upscaler & Reflex
        UpscalerNote = ''; FgRequested = ''; FgChosen = ''; FgReason = ''; FgStatusLast = ''; FgFallback1x = (New-Object Collections.Generic.List[string])
        ReflexActive = $null; ReflexBoost = $false; PclActive = $null; ReflexCode = ''; AntiLag2Status = ''; FgDropsCount = 0; FgDropsTotal = 0; FgUntaggedTotal = 0
        # Frame-rate cap & pacing
        FpsCapEffective = ''; FpsCapSource = ''; TitleFrameRateCap = ''; FrameIntervalMs = $null; FrameIntervalTitleMs = $null; FrameIntervalOverridden = $false; LowFpsCapWarning = ''
        # Audio endpoint / WASAPI stall detection
        Playthrough = ''
        AudioEndpoint = ''; AudioStalled = $false; AudioFallback = $false; AudioCameBack = 0; AudioDry = 0; AudioDryMs = 0; AudioDryWhy = ''; AudioDryWorst = -1; AudioLateVoices = 0; AudioCutVoices = 0
        # Button icons: what the start picked and why the title may keep its Xbox icons
        Prompts = ''; PromptsWarn = ''
        FgSkippedGenTotal = 0; FgSilentDrops = 0; FgShortfallFrames = 0; FgPresentsOn = 0; FgFramesShown = 0
        FsrOn = 0; FsrOff = 0; FsrFailed = 0; FsrNote = ''; VfgNote = ''; VfgGenerated = $false
        XiaohuFgMode = ''; XiaohuFgGenRate = 0.0; XiaohuFgPresRate = 0.0; XiaohuFgTitleRate = 0.0; XiaohuFgFailRate = 0.0; XiaohuFgNoCamRate = 0.0; XiaohuFgNoInputsRate = 0.0; XiaohuFgVramGuardedRate = 0.0; FgVramGuardedWarnCount = 0
        MvfgContexts = 0; MvfgPasses = 0
        # Frame-wait & card-zone stats (XIAOHU_CARD_TIMES / framewaits.rs)
        CardGfxMs = (New-Object Collections.Generic.List[double]); CardCmpMs = (New-Object Collections.Generic.List[double])
        FwSleepMs = (New-Object Collections.Generic.List[double]); FwSleepPlaces = 0; FwSleepTop = ''
        FwExecMs = (New-Object Collections.Generic.List[double]); FwPresentMs = (New-Object Collections.Generic.List[double]); FwEventSleepMs = (New-Object Collections.Generic.List[double]); FwFenceMaxMs = 0.0
        # Memory / windows / MakeResident / caches
        RamWsPeak = 0; RamWsLast = 0; RamPrivLast = 0; AvailRamMin = [int64]::MaxValue; AvailRamLast = 0
        CommitLow = $false
        LogVersion = ''; LogRamMB = 0; LogCommitLimitMB = [int64]0; LogCardMB = 0; HostGpuFailure = $false
        OtherCommitPeakMB = [int64]0; OtherCommitPeakSysMB = [int64]0; OtherCommitPeakProcMB = [int64]0
        FgUploadStutterBlocks = 0; FgUploadStutterGrows = 0; FgUploadStutterMaxMs = 0.0
        LowRamMade = 0; LowRamMadeMs = 0.0; LowRamMadeBeside = 0.0; XessInstead = ''; NvidiaFilesMissing = $false; NvidiaFilesWhy = ''
        CardBusyWorldCount = 0; CardBusy100Count = 0
        WorldMakingMax = 0; WorldMakingBlocks = 0; LastMakingPending = 0; InPlayCompiledCount = 0; InPlayCompiledMs = 0.0
        PageFaultsTotal = [int64]0; PageFaultsPeakDelta = [int64]0
        VramPeakMB = 0; VramBudgetMB = 0; VramBudgetMinMB = [int]::MaxValue; VramOverBudgetBlocks = 0; Bar1Note = ''; Bar1CvvRefused = $false
        VramPoolsPeakRank = 0; VramPoolsCardMB = 0; VramPoolsTop = ''; VramPoolsFreeMB = $null; VramPoolsUnnamedMB = $null; VramPoolsSysUsedMB = 0; VramPoolsSysBudgetMB = 0
        UnsizedWinPeak = 0; UnsizedWinPeakMB = 0; UnsizedWinLast = 0; UnsizedWinLastMB = 0; HasUnsized = $false
        MakeResidentCount = 0; MakeResidentMs = 0.0; MakeResidentMaxMs = 0.0
        ShadersWarm = 0; ShadersCold = 0; HasShaderCounts = $false; ShaderCacheNote = ''
        PipesLib = 0; PipesMade = 0; PipeLibStatus = ''; HasPipeCounts = $false; PipeBlobFolder = ''; PipeQueuedTotal = 0; PipePreloadMs = 0
        # Ray tracing (DXR)
        RtSeen = $false; RtInit = ''; RtDefaultOn = $false; RtReason = ''; RtRefusedWarn = 0; RtBlasLive = 0; RtBlasMB = 0; RtBlasBudgetMB = 0; RtTlasLive = 0
        RtEvicted = 0; RtEvictedMB = 0; RtRefitDeferred = 0; RtBuildDeferred = 0; RtBacklogFrames = 0; RtWaitingNow = 0
        # Flicker trace (VICTORY_FLICKER_TRACE)
        FlickerSeen = $false; FlickerSummaryLast = ''; FlickerTop = @{}
        # Device removed / DRED
        DeviceRemoved = ''; DredState = ''; DredFault = ''; DredBreadcrumb = ''; LastSubmission = ''
        AmdSwitches = [ordered]@{}
        IntelSwitches = [ordered]@{}
        # Structured `in effect:` startup block, runtime updates, live changes, Anti-Lag 2, and legacy inference
        InEffectMode = $null; InEffectDisplay = $null; InEffectTitleDefaults = $null
        InEffectRt = $null; InEffectPictureSwitches = $null; InEffectMemory = $null; InEffectCardMapped = ''
        InEffectLatency = $null; AntiLag2 = ''
        InEffectInput = $null; InEffectShaders = $null; InEffectShadersReady = $null
        InEffectMods = $null; InEffectCpuFast = ''; InEffectWeather = ''; InEffectSwitches = ''; InEffectUnknownSettings = (New-Object System.Collections.Generic.List[string])
        InEffectTitle = $null; ChangedSettings = (New-Object System.Collections.Generic.List[object])
        # Legacy inference fields (for logs from older builds without `in effect:`)
        DoNotTranslateCount = 0; RtReplaceTotal = 0; RtReplaceHwRt = $null; BvhOffLine = $false
        PresentInvisible = 0; UnfocusedFrames = 0; HdrActiveLog = $null
        SwapChainWidth = 0; SwapChainHeight = 0; SwapChainTearing = $null
        DlssRenderSize = ''; DlssOutputSize = ''; VramTierLog = ''; PromptControls = ''
        LoadedModNames = (New-Object System.Collections.Generic.List[string])
        InferredUnknownSettings = (New-Object System.Collections.Generic.List[string])
        InferredTitleHash = ''
        # Native mods loader (apps\xiaohu\src\mods.rs)
        ModsOff = $false; ModsLoaded = (New-Object Collections.Generic.List[string]); ModsFailed = (New-Object Collections.Generic.List[object])
        IntelSerialized = $false
        # What versions from 3.4.8 on say (Read-NewsLine), and the lines of it that older ones write too
        News = $null; LoadSecs = 0.0; LoadDrive = ''; LoadDrivePct = 0; ViewHighest = [int64]0; ViewLimit = [int64]0; ViewsPast = [int64]0; ViewsRefused = [int64]0; ViewsStagedFull = $false
        # Every five-second look at the world (Read-SpeedLook), and what the driver says of the card's clock (cardclock.rs)
        SpeedLooks = (New-Object System.Collections.Generic.List[object]); SpeedLookOpen = $false; CardClock = $null; Dlss5 = @{}; Amdnr = @{}
        # Other programs' DLLs inside the game (Read-GuestNames)
        Guests = @() }
    $stampRe = [regex]'^(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?)Z\s+([A-Z]+)\s+(\S+?):\s(.*)$'
    $ansi = [regex]'\x1b\[[0-9;]*m'
    # v2.3 host.rs 5-second line: "<fps> fps, ..., <draws> draws/frame, dropped <n> without a host pipeline (<m> being made) and <k> indirect"
    $fpsRe = [regex]'([\d.]+) fps, .*?, (\d+) draws/frame, dropped ([\d.]+) without a host pipeline \((\d+) being made\) and ([\d.]+) indirect'
    # v3/Xiaohu host.rs 5-second line: "<fps> fps, ..., <draws> draws/frame; dropped per frame: <n> without a host pipeline (<m> being made), <k> indirect executions"
    $xiaohuFpsRe = [regex]'([\d.]+) fps, .*?, (\d+) draws/frame; dropped per frame: ([\d.]+) without a host pipeline \((\d+) being made\), ([\d.]+) indirect'
    # v3/Xiaohu host.rs intervals_line (every 5 seconds).
    $xiaohuIntervalsRe = [regex]'^times between presents over (\d+) frames: shortest [\d.]+ ms, median ([\d.]+), 95th percentile ([\d.]+), 99th ([\d.]+), longest ([\d.]+); change from one to the next: median ([\d.]+) ms, 95th percentile ([\d.]+), largest ([\d.]+)'
    # v2.3 frame_times.rs, every second.
    $ftRe = [regex]'frame times: (\d+) frames, median ([\d.]+) ms, p95 ([\d.]+), p99 ([\d.]+), longest ([\d.]+)(?:; (\d+) over 50 ms(?:, (\d+) over 100 ms)?)?'
    # streamline.rs: frames shown by frame generation (its own and the rendered ones it presents).
    $fgRe = [regex]'DLSS Frame Generation: (\d+) presents with it on, (\d+) off, (\d+) frames shown by it(?: \(status (0x[0-9a-fA-F]+)(?:, drops_total=(\d+), untagged=(\d+), reflex=(true|false), pcl=(true|false)(?:, skipped_gen=(\d+))?)?\))?'
    # v3/Xiaohu dlssfg.rs diagnostics report lines.
    $xiaohuFgStatsRe = [regex]'frame generation ([^:]+): per second ([\d.]+) frames generated by DLSS and ([\d.]+) by FSR, ([\d.]+) presented by it, ([\d.]+) of the title''s frames; per frame of the title [\d.]+ input copies, ([\d.]+) presented as they are for no submitted dispatch, ([\d.]+) for no camera, [\d.]+ read back at once, ([\d.]+) failed with DLSS and ([\d.]+) with FSR'
    $xiaohuMvfgStatsRe = [regex]'frame generation by MVFG: per second ([\d.]+) frames generated; per frame of the title ([\d.]+) failed; since the start (\d+) contexts made'
    # v3/Xiaohu framewaits.rs & cardzones.rs (XIAOHU_CARD_TIMES).
    $fwSleepRe = [regex]"the title's own Sleep calls \(XIAOHU_CARD_TIMES\), per frame over \d+ frames, .*?heaviest of (\d+) places, ([\d.]+) ms in all of them, threads added up\): ([^;]+)"
    $fwLayerRe = [regex]"the title's frame in the layer \(XIAOHU_CARD_TIMES\), per frame over \d+ frames: its calls as ms inside \(calls a frame, the longest in ms\): (.+?); of the waits for a frame event [\d.]+ a frame slept, ([\d.]+) ms; from the title's signal of a fence to the fence's value: (.+)$"
    $czTimeRe = [regex]"the card's time by what ran \(XIAOHU_CARD_TIMES\), per frame over \d+ frames: graphics queue ([\d.]+) ms in \d+ kinds, compute queue ([\d.]+) ms in \d+ kinds"
    # v3/Xiaohu VRAM / hostmem lines.
    $xiaohuVramRe = [regex]"video memory as the system counts it, .*?: the card's own: budget (\d+) MB, in use (\d+) MB"
    $xiaohuHostMemRe = [regex]"the card's own memory in use (\d+) of a budget of (\d+)"
    $cardMemCountRe = [regex]"card memory, the system's count: the card's own in use (\d+) MB of a budget of (\d+) MB"
    # Since 3.4.7, on every card, with the free memory of that moment. The line above it is not written below 10 GB of card
    # memory, and does not say whether the PC was short of memory or the world was just being built.
    $waitedUploadRe = [regex]'heaps made on a frame thread: .*?\bupload=(\d+)\b.*?; free memory (\d+) MB'
    $waitedMsRe = [regex]'heaps made on a frame thread: \+(\d+) \(\d+ MB\) in ([\d.]+) ms'
    $ramReserveMB = 4096  # what the game leaves free before it makes such blocks ahead
    $lastGrow = $null
    $allocBgUploadRe = [regex]'\+(\d+) fg grows\) since last line;.*?\blast=upload 131072 KiB\b'
    $commitMemRe = [regex]'process commit (\d+) MB; system commit (\d+) of (\d+) MB'
    $inPlayPipeRe = [regex]'pipelines since the last line: in play: \d+ from their blob \([\d.]+ ms\), (\d+) compiled \(([\d.]+) ms\)'
    $cardBusyRe = [regex]'the card about (\d+)% busy'
    $cpuRe = [regex]'^CPU over ([\d.]+) s wall: process ([\d.]+) CPU-s, system idle ([\d.]+)/([\d.]+) CPU-s'
    $lfRe = [regex]'^long frame ([\d.]+) ms:'
    $unsizedRe = [regex]'windows of title memory outside buffers: \d+ alive \d+ MB .*?of them (\d+) asked for without a length .*? (\d+) MB'
    $resRe = [regex]'^new memory waited for .*?since the start: (\d+) times, ([\d.]+) ms, the longest ([\d.]+) ms'
    $roomRe = [regex]'the texture queue''s room: (\d+) MB in use .*?budget of (\d+) MB'
    # The placement event also contains free-form fields. Copy only known fields and value grammars.
    $topologyFields = '(?:^|\s)(?:' + (@(
        'mode=(?:Fast|Hybrid|Title|Free)'
        '(?:inferred_multi_ccd|asymmetric_l3)=(?:true|false)'
        '(?:process_mask|smt_cores|title_and_frame_hard_mask|frame_and_recording_first_choice_mask)=(?:None|Some\([0-9]+\))'
        '(?:p_sets|e_sets|lpe_sets|group0_ccd_masks)=\[[0-9, ]*\]'
        'group0_l3_bytes_mask=\[(?:\([0-9]+, [0-9]+\)(?:, )?)*\]'
    ) -join '|') + ')(?=\s|$)'
    $inBlock = $false; $lastFt = $null; $lastFg = $null; $past = $false; $hostMemBuf = $null
    $last5sAt = $null; $last5sLong = 0.0; $last5sInWorld = $false
    $budgetSeconds = New-Object 'System.Collections.Generic.HashSet[string]'
    $keptSeconds = New-Object 'System.Collections.Generic.HashSet[string]'
    $errorKinds = [ordered]@{}
    $warnKinds = [ordered]@{}
    $warnSeq = 0
    $parse = { param($s) [datetime]::Parse($s, $inv, [Globalization.DateTimeStyles]'AdjustToUniversal,AssumeUniversal') }
    # (Shared for writing: the log of a run still going, or of a launcher window still open, can be read.)
    $reader = New-Object IO.StreamReader((New-Object IO.FileStream($Path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')), [Text.Encoding]::UTF8)
    try {
    while ($null -ne ($raw = $reader.ReadLine())) {
        $r.Lines++
        # Fast-skip ultra-high-volume per-frame profiler dumps (can be >60k lines / 70 MB in bench logs).
        if ($raw.IndexOf('victory_gpu::cpu_counts::wall:') -ge 0 -or $raw.IndexOf('victory_gpu::frame_trace:') -ge 0 -or $raw.IndexOf('TRACE xiaohu_gpu::frame:') -ge 0) { continue }
        $l = if ($raw.IndexOf([char]27) -ge 0) { $ansi.Replace($raw, '') } else { $raw }
        if ($null -ne $hostMemBuf) {
            if ($l.StartsWith('  ') -and -not $stampRe.IsMatch($l)) {
                $hostMemBuf += ' ' + $l.Trim()
                continue
            }
            Update-HostMemSnapshot $r $hostMemBuf $xiaohuHostMemRe
            $hostMemBuf = $null
        }
        if ($l -match '^(?:VIctory|xiaohu|Xiaohu): host GPU failure') { $r.HostGpuFailure = $true }
        if ($details) {
            if ($l -match '^# (?:victory|xiaohu|xiaohu) exit code: (-?\d+)$') { $r.ExitCode = $Matches[1]; continue }
            if ($l -match $layerHead) {
                $r.Layer = Read-LayerNote $l $r.Last
                $inBlock = $true
                continue
            }
            if ($inBlock) {
                if ($l.StartsWith('  #')) { Add-LayerFrame $r.Layer $l; continue }
                if ($l.StartsWith('  being made: ')) { Add-LayerCompiling $r.Layer $l; continue }
                if ($l.StartsWith('  calling: ')) { Add-LayerCalling $r.Layer $l; continue }
                # Title output can span lines. Resume only when the regular logger or launcher writes again.
                if (-not $stampRe.IsMatch($l) -and -not $l.StartsWith('# ')) { continue }
                $inBlock = $false
            }
            if ($r.Tail.Count -eq 12) { $null = $r.Tail.Dequeue() }
            $r.Tail.Enqueue($l)
            if ($l.StartsWith('#')) {
                $r.Stage = [math]::Max(1, $r.Stage)
                if ($l -match '^# (?:launcher: (.+)|check: (The card has .+))$' -and $r.Reasons.Count -lt 4) {
                    $r.Reasons += ($Matches[1] + $Matches[2])
                }
            }
            if ($r.Stage -lt 4 -and $l -match 'highest shader model here 0x([0-9])([0-9]); such a root signature was') {
                $r.Model = "$($Matches[1]).$($Matches[2])"; $r.Rejected = $true
                $r.Stage = [math]::Max(3, $r.Stage)
            }
        }
        if ($l -match '^# launcher:\s*Missing NVIDIA files\b') {
            $r.NvidiaFilesMissing = $true
            $r.NvidiaFilesWhy = if ($l -match 'The folder named for them has none') { 'named' } elseif ($l -match 'The last fetch failed: ([a-z]+)(?: ([\w ]{1,60}))?\s*$') { "$($Matches[1]) $($Matches[2])".Trim() } else { '' }
        }
        if ($r.Lines -le 3 -and ($l.StartsWith('# console=') -or ($l.StartsWith('# xiaohu=') -and $l -match '\bconsole='))) {
            $r.Header = $l
            if (-not $r.LogVersion -and $l -match '^# xiaohu=v?(\d+\.\d+(?:\.\d+)*)\b') { $r.LogVersion = $Matches[1] }
            if ($r.LogCardMB -eq 0 -and $l -match '\bcard_mb=(\d+)') { $r.LogCardMB = [int]$Matches[1] }
            if ($l -match '\bVICTORY_STREAM_BOUND=(\S+)') { $r.StreamBound = $Matches[1] }
            if ($l -match '\bVICTORY_HW_RT=(\S+)') { $r.HwRtSwitch = $Matches[1] }
            foreach ($rm in [regex]::Matches($l, '\b(VICTORY_HW_RT[A-Z0-9_]*)=([A-Za-z0-9_.,+-]+)')) {
                $pair = "$($rm.Groups[1].Value)=$($rm.Groups[2].Value)"
                if ($r.RtSwitches -notcontains $pair) { $r.RtSwitches += $pair }
            }
            continue
        }
        if ($r.Lines -le 5 -and $l.StartsWith('# check:')) {
            if ($r.LogRamMB -eq 0 -and $l -match '\bram_mb=(\d+)') { $r.LogRamMB = [int]$Matches[1] }
            if ($r.LogCommitLimitMB -eq 0 -and $l -match '\bcommit_mb=(\d+)') { $r.LogCommitLimitMB = [int64]$Matches[1] }
            if ($r.LogCardMB -eq 0 -and $l -match '\bcard_mb=(\d+)') { $r.LogCardMB = [int]$Matches[1] }
            continue
        }
        if (-not $r.LogVersion -and ($l -match '^xiaohu\s+build v?(\d+\.\d+(?:\.\d+)*)\b' -or $l -match '^Xiaohu v(\d+\.\d+(?:\.\d+)*)\b')) {
            $r.LogVersion = $Matches[1]
        }
        if ($l -match '^memory\s+(\d+) MB of RAM; commit limit (\d+) MB') {
            $r.LogRamMB = [int]$Matches[1]
            $r.LogCommitLimitMB = [int64]$Matches[2]
        }
        if ($l -match '^frame rate\s+the title''s settings held a cap of [\d.]+ frames a second: made ([\d.]+)') {
            $r.TitleFrameRateCap = $Matches[1]
        }
        # Past the budget: Streamline's own calls (with the one-time warning) and our once-a-second summary tell of the
        # same seconds, the summary about a second later; each kind's seconds are counted apart and the larger told
        # (their union would count the edges twice). Counted below, once the line's time is read.
        $past = 0
        if ($l.IndexOf('Exceeded VRAM budget') -ge 0 -or $l.IndexOf('past its budget') -ge 0) { $past = 1 }
        elseif ($l.IndexOf("past the card's memory budget") -ge 0 -or $l.IndexOf('passes its budget') -ge 0 -or $l.IndexOf('while the card is over its budget') -ge 0) { $past = 2 }
        if ($l -match '^ray tracing\s+(on|off)\s+\(([^)]+)\)') {
            $rtState = $Matches[1]; $rtWhy = $Matches[2].Trim()
            if ($rtState -eq 'on') { $r.RtSeen = $true }
            if (-not $r.RtReason) { $r.RtReason = "$rtState ($rtWhy)" }
            if ($rtState -eq 'on' -and $rtWhy -like '*on by default on this card*') { $r.RtDefaultOn = $true }
        }
        if ($l.IndexOf('8007000E', [StringComparison]::OrdinalIgnoreCase) -ge 0 -and $l.IndexOf('pipeline', [StringComparison]::OrdinalIgnoreCase) -ge 0) { $r.Oom++ }
        # Stall evidence (v2.3 host\stall.rs & v3/Xiaohu stall.rs) and fence/submission no-progress warnings.
        if ($l.IndexOf('card stall evidence:') -ge 0 -or ($l.IndexOf('stall: ') -ge 0 -and $l.IndexOf("every thread's stack follows") -ge 0)) { $r.Stall++ }
        elseif (($l.IndexOf('host fence') -ge 0 -and $l.IndexOf('no progress for ') -ge 0) -or $l.IndexOf('host submission: not finished after 5 s') -ge 0 -or $l.IndexOf('card wait: not ended after 10 s') -ge 0) { $r.NoProgress++ }
        if ($l.Length -lt 28 -or $l[4] -ne '-' -or $l[10] -ne 'T') { continue }
        $m = $stampRe.Match($l)
        if (-not $m.Success) { continue }
        $at = & $parse $m.Groups[1].Value
        if (-not $r.First) { $r.First = $at }
        $r.Last = $at
        if ($past -eq 1) { $null = $budgetSeconds.Add($m.Groups[1].Value.Substring(0, 19)) }
        elseif ($past -eq 2) { $null = $keptSeconds.Add($m.Groups[1].Value.Substring(0, 19)) }
        $level = $m.Groups[2].Value; $target = $m.Groups[3].Value; $msg = $m.Groups[4].Value
        $nt = $target -replace '^(?:xiaohu|xiaohu)(_gpu|_hle)?(?=$|::)', 'victory$1'
        if ($nt -eq 'victory_gpu::rayless_hits' -and $msg.Contains('neither made nor run')) { $r.RaylessOut = $true }
        if ($testerDiagnostics -and $nt -eq 'victory_gpu::hitch' -and $msg.Contains('hitch explainer:')) {
            $fields = [ordered]@{}
            foreach ($field in [regex]::Matches($msg, '(?:^|\s)(frame|frame_us|heap_pass_us|pipeline_us|allocation_us|paging_api_us|file_read_us|thin_settle_us|dxgi_present_us)=([0-9]{1,20})(?=\s|$)')) {
                $fields[$field.Groups[1].Value] = $field.Groups[2].Value
            }
            if ($fields.Contains('frame_us')) {
                $r.HitchSamples++
                $duration = [decimal]$fields.frame_us
                if ($duration -gt $r.LongestHitchUs) {
                    $r.LongestHitchUs = $duration
                    $r.HitchFields = ($fields.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' '
                }
            }
        }
        if (-not $r.Cores -and $nt -eq 'victory_hle::modules::placement' -and
            $msg -match '^Xiaohu thread placement initialized .*?\bmode=(Fast|Hybrid|Title|Free)\b.*?\bhybrid=true p_cores=(\d+) e_cores=(\d+) lpe_cores=(\d+)(?: fast_processors=(\d+))?') {
            $r.Cores = @{ Mode = $Matches[1]; Fast = [int]$Matches[2]; Slow = [int]$Matches[3]; LowPower = [int]$Matches[4]
                FastProcessors = if ($Matches[5]) { [int]$Matches[5] } else { 0 }; JobRoom = $false }
        }
        if ($r.Cores -and $nt -eq 'victory_hle::modules::placement' -and $msg.StartsWith('thread placement: few fast cores')) { $r.Cores.JobRoom = $true }
        if ($testerDiagnostics -and $nt -eq 'victory_hle::modules::placement' -and $msg.Contains('CPU topology and placement plan')) {
            $summary = foreach ($field in [regex]::Matches($msg, $topologyFields)) {
                $field.Value.Trim()
            }
            $r.TopologySummary = $summary -join ' '
        }
        if ($script:newsTargets.ContainsKey($nt)) { Read-NewsLine $r $nt $msg $at }
        if ($level -eq 'INFO') { $r.InfoLines++ } elseif ($level -eq 'WARN') { $r.WarnLines++ }
        if ($target -eq 'xiaohu_loader::console_insn' -or $target -eq 'victory_loader::console_insn') {
            if ($msg -match '^this processor lacks:\s*([a-z0-9, ]+?)(?:;\s*patched ahead of time:\s*([a-z0-9, ()]+?))?(?:\s+[a-z_]+=\S+)*\s*$') {
                $r.CpuLacks = $Matches[1].Trim()
                if ($Matches[2]) { $r.CpuPatched = $Matches[2].Trim() }
                continue
            }
            if ($msg -match '^emulated (?:by exception|instructions):\s*(\d+)\s+a second(?:\s*\(([a-z0-9, ]+)\))?(?:\s+[a-z_]+=\S+)*\s*$') {
                $rate = [int]$Matches[1]
                $r.InsnHighSecs++
                if ($rate -gt $r.InsnPeakRate) {
                    $r.InsnPeakRate = $rate
                    $r.InsnPeakLine = if ($Matches[2]) { "emulated by exception: $rate a second ($($Matches[2].Trim()))" } else { "emulated by exception: $rate a second" }
                }
                continue
            }
        }
        if ($msg -match '^V-Sync:\s*(on|off)\b') {
            $r.VsyncState = $Matches[1].ToLowerInvariant()
        } elseif (-not $r.VsyncState -and $nt -eq 'victory_gpu::host' -and $msg -match 'swap chain: presenting to a window' -and $msg -match '\btearing=(true|false)\b') {
            $r.VsyncState = if ($Matches[1] -eq 'true') { 'off' } else { 'on' }
        } elseif ($msg -match 'tearing Present refused; falling back to VSync') {
            $r.VsyncState = 'on (tearing refused)'
        }
        if ($msg.IndexOf('textures picked by index: the card has no room for more') -ge 0) { $r.TextureNoRoom++ }
        # Structured `in effect:` startup block, runtime updates, live changes, and Anti-Lag 2 hook.
        if ($msg.StartsWith('in effect: ')) {
            $body = $msg.Substring(11)
            if ($body -match '^mode:\s*(.+)$') { $r.InEffectMode = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^display:\s*(.+)$') { $r.InEffectDisplay = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^title_defaults:\s*(.+)$') { $r.InEffectTitleDefaults = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^ray_tracing:\s*(.+)$') { $r.InEffectRt = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^picture_switches:\s*(.+)$') { $r.InEffectPictureSwitches = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^memory:\s*(.+)$') { $r.InEffectMemory = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^card_mapped:\s*(.+)$') {
                $cm = Parse-InEffectMap $Matches[1]
                if ($cm.Contains('path')) { $r.InEffectCardMapped = $cm['path'] }
                continue
            }
            if ($body -match '^latency:\s*(.+)$') { $r.InEffectLatency = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^input:\s*(.+)$') { $r.InEffectInput = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^shaders:\s*(.+)$') { $r.InEffectShaders = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^shaders_ready:\s*(.+)$') { $r.InEffectShadersReady = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^mods:\s*(.+)$') { $r.InEffectMods = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^cpu[_ ]fast:\s*(.+)$') { $r.InEffectCpuFast = $Matches[1].Trim(); continue }
            if ($body -match '^weather:\s*(.+)$') { $r.InEffectWeather = $Matches[1].Trim(); continue }
            if ($body -match '^switches:\s*(.+)$') { $r.InEffectSwitches = $Matches[1].Trim(); continue }
            if ($body -match '^unknown_settings:\s*(.+)$') {
                foreach ($uk in ($Matches[1] -split ',\s*')) {
                    $u = $uk.Trim()
                    if ($u -and $u -match '^[A-Za-z0-9_.-]{1,64}$' -and -not $r.InEffectUnknownSettings.Contains($u)) {
                        $r.InEffectUnknownSettings.Add($u)
                    }
                }
                continue
            }
            if ($body -match '^title:\s*(.+)$') { $r.InEffectTitle = Parse-InEffectMap $Matches[1]; continue }
            if ($body -match '^changed:\s*(.+)$') {
                $ch = Parse-InEffectMap $Matches[1]
                $secs = if ($r.First) { [math]::Max(0, [int][math]::Floor(($at - $r.First).TotalSeconds)) } else { 0 }
                if ($ch.Contains('key') -and $ch.Contains('now')) {
                    $r.ChangedSettings.Add([pscustomobject]@{
                        Secs = $secs; Key = $ch['key']; Was = $ch['was']; Now = $ch['now']
                        Source = $ch['source']; When = $ch['when']
                    })
                }
                continue
            }
        }
        if ($nt -ne 'victory_gpu::antilag2' -and $msg -match '^Anti-Lag 2:\s*(on(?:\s*\([^)]*\))?|off(?:\s*\([^)]*\))?|not available(?:\s*\([^)]*\))?)$') {
            $r.AntiLag2 = $Matches[1].Trim()
            continue
        }
        # Legacy inference signals (for logs of older builds without `in effect:`).
        if ($msg -match 'shader: does not translate|shader does not translate') { $r.DoNotTranslateCount++ }
        if ($msg -match 'The Present operation was invisible to the user|0x087a0001|DXGI_STATUS_OCCLUDED') { $r.PresentInvisible++ }
        if ($msg -match '\bforeground false\b') { $r.UnfocusedFrames++ }
        if ($msg -match 'shader replacements: folder read.*\bwith_structure_views=(\d+).*\bhw_rt=(true|false)') {
            $r.RtReplaceTotal = [int]$Matches[1]
            $r.RtReplaceHwRt = ($Matches[2] -eq 'true')
        }
        if ($msg -match 'ray-tracing structure builder: hardware ray tracing is off') { $r.BvhOffLine = $true }
        if ($msg -match 'swap chain: HDR10 .* active') { $r.HdrActiveLog = $true }
        elseif ($msg -match 'HDR: Windows display is not in HDR mode') { $r.HdrActiveLog = $false }
        if ($msg -match 'swap chain: presenting to a window') {
            if ($msg -match '\bwidth=(\d+)\s+height=(\d+)') { $r.SwapChainWidth = [int]$Matches[1]; $r.SwapChainHeight = [int]$Matches[2] }
            if ($msg -match '\btearing=(true|false)') { $r.SwapChainTearing = ($Matches[1] -eq 'true') }
        }
        if ($msg -match 'Xiaohu host device:.*\bvram_tier="([^"]+)"') { $r.VramTierLog = $Matches[1] }
        elseif (-not $r.VramTierLog -and $msg -match 'host adapter VRAM tier detected.*\btier=([A-Za-z0-9+]+)') { $r.VramTierLog = $Matches[1] }
        if ($msg -match 'prompts: auto picked button style.*\bcontrols="([^"]+)"') { $r.PromptControls = $Matches[1] }
        if ($msg -match '^mod loaded\b.*\bmod_name=([A-Za-z0-9._-]+)' -or $msg -match '^mod_name=([A-Za-z0-9._-]+)\s.*mod loaded') {
            $mn = $Matches[1]
            if ($mn -and -not $r.LoadedModNames.Contains($mn)) { $r.LoadedModNames.Add($mn) }
        }
        if ($msg -match 'settings: .* line \d+: unknown key `([A-Za-z0-9_.-]{1,64})`, ignored') {
            $uk = $Matches[1]
            if (-not $r.InferredUnknownSettings.Contains($uk)) { $r.InferredUnknownSettings.Add($uk) }
        }
        if (-not $r.InferredTitleHash -and $msg -match 'image mapped\b.*(?:xiaohu|victory)-image-([0-9a-f]{16})(?:-p[0-9a-f]{8})?\.dll') {
            $r.InferredTitleHash = $Matches[1]
        }
        if (-not $r.CommitLow -and $msg -match 'Windows commit headroom (?:fell below|is low)|Low Windows commit headroom:') {
            $r.CommitLow = $true
        }
        if (-not $r.LogVersion -and $msg -match 'Xiaohu v(\d+\.\d+(?:\.\d+)*): loaded ') {
            $r.LogVersion = $Matches[1]
        }
        if ($nt -eq 'victory_gpu::host') {
            if ($msg -match '^host device on .* adapter=(.+) own_memory_mb=(\d+)') {
                $r.HostCard = $Matches[1].Trim()
                $r.LogCardMB = [int]$Matches[2]
                if ($r.StartupVramMB -eq 0) { $r.StartupVramMB = [int]$Matches[2] }
            } elseif ($msg -eq 'host device on the software adapter (WARP)') {
                $r.HostCard = 'WARP'
            }
        } elseif ($nt -eq 'victory_gpu::device') {
            if ($msg -match 'Xiaohu host device: created on .*?\badapter=(.+?)\s+vendor=0x') {
                if (-not $r.HostCard) { $r.HostCard = $Matches[1].Trim() }
                if ($msg -match '\bown_memory_mb=(\d+)') {
                    $r.LogCardMB = [int]$Matches[1]
                    if ($r.StartupVramMB -eq 0) { $r.StartupVramMB = [int]$Matches[1] }
                }
            }
        }
        if ($msg.IndexOf('process commit ') -ge 0 -and $msg.IndexOf('system commit ') -ge 0) {
            $cm2 = $commitMemRe.Match($msg)
            if ($cm2.Success) {
                $pCom = [int64]$cm2.Groups[1].Value
                $sCom = [int64]$cm2.Groups[2].Value
                $lCom = [int64]$cm2.Groups[3].Value
                $otherCom = [math]::Max([int64]0, $sCom - $pCom)
                if ($otherCom -gt $r.OtherCommitPeakMB) {
                    $r.OtherCommitPeakMB = $otherCom
                    $r.OtherCommitPeakSysMB = $sCom
                    $r.OtherCommitPeakProcMB = $pCom
                }
                if ($lCom -gt $r.LogCommitLimitMB) { $r.LogCommitLimitMB = $lCom }
            }
        }
        if ($details) {
            if ($nt -eq 'victory_gpu::host') {
                if ($msg -match '^host device on .* adapter=(.+) own_memory_mb=') {
                    $r.HostCard = $Matches[1]; $r.Stage = [math]::Max(2, $r.Stage)
                } elseif ($msg -eq 'host device on the software adapter (WARP)') {
                    $r.HostCard = 'WARP'; $r.Stage = [math]::Max(2, $r.Stage)
                } elseif ($msg -match '^host shader model model=(\d+\.\d+)') {
                    $r.Model = $Matches[1]; $r.Stage = [math]::Max(3, $r.Stage)
                } elseif ($msg -match '^host shader model below 6\.6:.*\bmodel=(unknown|\d+\.\d+)') {
                    $r.Model = $Matches[1]; $r.Rejected = $true; $r.Stage = [math]::Max(3, $r.Stage)
                } elseif ($msg -eq 'host D3D12 device ready' -or $msg -eq 'host device: D3D12 device made') {
                    $r.Stage = [math]::Max(2, $r.Stage)
                } elseif ($r.Stage -lt 3 -and ($msg -match 'host device: (?:mesh shaders|wave lanes)')) {
                    $r.Stage = 3
                } elseif ($r.Stage -lt 6 -and $msg -match 'swap chain: presenting to a window') {
                    $r.Stage = 6
                }
            } elseif ($nt -eq 'victory_gpu::device') {
                if (-not $r.HostCard -and $msg -match 'Xiaohu host device: created on .*?\badapter=(.+?)\s+vendor=0x') {
                    $r.HostCard = $Matches[1].Trim(); $r.Stage = [math]::Max(2, $r.Stage)
                } elseif ($r.Stage -lt 2 -and ($msg.StartsWith('D3D12.X device version=') -or $msg -match 'device: D3D12\.X device made')) {
                    $r.Stage = 2
                }
            }
            elseif ($r.Stage -lt 4 -and (($nt -eq 'victory_gpu::pipeline' -and $msg.StartsWith('shader translated ')) -or ($nt -eq 'victory_gpu::pipeline::make' -and $msg -match 'pipelines: those of the title''s creations'))) { $r.Stage = 4 }
            elseif ($r.Stage -lt 5 -and (($nt -eq 'victory_gpu::pipeline::host' -and ($msg.StartsWith('host pipeline shaders=') -or $msg -match '^(?:no host pipeline:|host (?:mesh )?pipeline:? (?:refused|none for this pipeline))')) -or ($nt -eq 'victory_gpu::pipeline::make' -and $msg -match 'pipelines: (?:every queued one is made|the title''s render phases are built)'))) { $r.Stage = 5 }
            elseif ($r.Stage -lt 6 -and $nt -eq 'victory_gpu::queue' -and $msg.StartsWith('frame presented ')) { $r.Stage = 6 }
            elseif ($r.Stage -lt 6 -and ($nt -in @('victory_gpu::draw','victory_gpu::texture','victory_gpu::streamline','victory_gpu::dlss','victory_gpu::dlssfg') -or ($target -eq 'streamline' -and $msg.IndexOf('slEvaluateFeature') -ge 0))) { $r.Stage = 6 }
            elseif ($nt -eq 'victory_hle::modules::lifecycle' -and ($msg.StartsWith('window closed: suspending the title') -or $msg -match 'title: (?:suspending|ending) \(window closed')) { $r.Closed = $true }
            elseif ($nt -eq 'victory_gpu::amdgen' -and $msg -match 'amd switches: effective settings') {
                foreach ($am in [regex]::Matches($msg, '\b(heap_index_split|heap_first_lane|no_live_quads|coherent_views|bvh_fences|wave32_fallback|wave32_lane_mask|loop_exit|join_edges|scalar_clamp|rq_lane_guard|worker_cap|compiler_guard|guard_waits|sampler_guard|compare_split|leave_out|glass_prepass)=([A-Za-z0-9_,]+)')) {
                    $r.AmdSwitches[$am.Groups[1].Value] = $am.Groups[2].Value
                }
            }
            elseif ($nt -eq 'victory_gpu::intelgen' -and $msg -match 'intel switches: effective settings') {
                foreach ($im in [regex]::Matches($msg, '\b(no_background_work|igc_lock|max_cs_dxil_kb|single_submit|copy_guard|cmd_sig_unlock|mesh_rest)=([A-Za-z0-9_,]+)')) {
                    $r.IntelSwitches[$im.Groups[1].Value] = $im.Groups[2].Value
                }
            }
        }
        if ($nt -eq 'victory_gpu::pipeline::make' -and $msg -match '\bintel_serialized=true\b') {
            $r.IntelSerialized = $true
        }
        if ($nt -eq 'victory_gpu::pipeline::library' -and $msg -match '^(?:no host pipeline library|host pipeline library (?:loaded|rejected))') {
            $r.Library = $msg
        }
        if ($nt -eq 'victory_gpu::cardmem' -and -not $r.Card12Profile -and $msg -match '^12 GB profile:\s*(.+)$') {
            $r.Card12Profile = $Matches[1].Trim()
        }
        if ($details) {
            if ($level -eq 'WARN' -and $nt -like 'victory_gpu::*' -and $msg -match '^(no host pipeline:|host (?:mesh )?pipeline:? (?:refused|none for this pipeline)|host root signature: refused|a pipeline creation method that is not implemented|shader does not translate)') {
                $r.PipelineWarnings[$Matches[1]] = $msg
            } elseif ($nt -eq 'victory_gpu::host' -and $msg -match '^dropped [\d.]+/frame without a host pipeline:') {
                $r.PipelineDiag = @(($r.PipelineDiag + $msg) | Select-Object -Last 3)
            }
        }
        # Device-removed / DRED capture (in any ERROR line).
        if ($level -eq 'ERROR') {
            if (-not $r.DeviceRemoved -and $msg -match 'device removed:\s*([^;]+)') { $r.DeviceRemoved = $Matches[1].Trim() }
            elseif (-not $r.DeviceRemoved -and $msg -match '^device removal:\s*(.+)$' -and $Matches[1] -notmatch '^(?:the process ends in|the line of flights)') { $r.DeviceRemoved = $Matches[1].Trim() }
            elseif (-not $r.DeviceRemoved -and $msg -match 'host GPU device removed ([^;]+)') { $r.DeviceRemoved = $Matches[1].Trim() }
            if (-not $r.DredState -and $msg -match 'DRED device state ([^;]+)') { $r.DredState = $Matches[1].Trim() }
            if (-not $r.DredFault -and $msg -match 'page fault at (0x[0-9a-fA-F]+[^;]*)') {
                $pf = $Matches[1].Trim()
                if ($msg -match '; (inside(?: freed)? \[[^\]]+\])') { $pf += " ($($Matches[1]))" }
                $r.DredFault = $pf
            }
            if (-not $r.DredBreadcrumb -and $msg -match 'a list stopped at command ([^;]+)') { $r.DredBreadcrumb = $Matches[1].Trim() }
            if (-not $r.LastSubmission -and $msg -match 'last submission: ([^;]+)') { $r.LastSubmission = $Matches[1].Trim() }
            # Distinct texts (numbers aside) with how often each came; cut to length only after Protect-Text.
            $r.Errors++
            $s = "$target`: $msg"
            $key = $s.Substring(0, [math]::Min(400, $s.Length)) -replace '\d+', '#'
            if ($errorKinds.Contains($key)) { $errorKinds[$key].N++ }
            elseif ($errorKinds.Count -lt 5) { $errorKinds[$key] = @{ Text = $s; N = 1 } }
        } elseif ($level -eq 'WARN') {
            $r.Warnings++
            $wMsg = ($msg -replace '^\[[0-9-]+\]\[streamline\]\[(?:warn|error|info)\]\[tid:\d+\]\[[^\]]+\]', '').Trim()
            $s = "$target`: $wMsg"
            $key = ($s.Substring(0, [math]::Min(400, $s.Length)) -replace '0x[0-9a-fA-F]+', '0x#') -replace '\d+', '#'
            $warnSeq++
            if ($warnKinds.Contains($key)) { $warnKinds[$key].N++; $warnKinds[$key].Seq = $warnSeq; $warnKinds[$key].Text = $s }
            else { $warnKinds[$key] = @{ Text = $s; N = 1; Seq = $warnSeq } }
        }

        # Startup build & hardware headers.
        if ($nt -eq 'victory::startup') {
            if ($msg -match 'git_rev=(\S+)') { $r.BuildRev = $Matches[1].Trim('"') }
            if ($msg -match 'profile=(\S+)') { $r.BuildProfile = $Matches[1].Trim('"') }
            if ($msg -match 'console=(\S+)') { $r.StartupConsole = $Matches[1].Trim('"') }
            if ($msg -match 'dlss_avail=(true|false)') { $r.StartupDlssAvail = ($Matches[1] -eq 'true') }
            if ($msg -match 'dlss_mode=(\S+)') { $r.StartupDlssMode = $Matches[1].Trim('"') }
            if ($msg -match 'fg_dlss=(true|false)\s+fg_fsr=(true|false)\s+fg_vfg=(true|false)') {
                $r.StartupFgSummary = if ($Matches[1] -eq 'true') { 'DLSS-G' } elseif ($Matches[3] -eq 'true') { 'VFG' } elseif ($Matches[2] -eq 'true') { 'FSR 3' } else { 'off' }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::startup') {
            if ($msg.StartsWith('startup hardware:')) {
                if (-not $r.Adapter -and $msg -match 'adapter="([^"]+)"') { $r.Adapter = $Matches[1] }
                if (-not $r.HostCard -and $msg -match 'adapter="([^"]+)"') { $r.HostCard = $Matches[1] }
                if ($msg -match 'driver=(\S+)' -and $Matches[1] -ne 'unknown') { $r.StartupDriver = $Matches[1] }
                if ($msg -match 'vram_mb=(\d+)') { $r.StartupVramMB = [int]$Matches[1]; if ($r.LogCardMB -eq 0) { $r.LogCardMB = [int]$Matches[1] } }
                if ($msg -match 'dxgi_budget_mb=(\d+)') { $r.StartupDxgiBudgetMB = [int]$Matches[1]; if ($r.VramBudgetMB -eq 0) { $r.VramBudgetMB = [int]$Matches[1] }; if ([int]$Matches[1] -gt 0 -and [int]$Matches[1] -lt $r.VramBudgetMinMB) { $r.VramBudgetMinMB = [int]$Matches[1] } }
                if ($msg -match 'ram_total_mb=(\d+)') { $r.StartupRamTotalMB = [int]$Matches[1]; if ($r.LogRamMB -eq 0) { $r.LogRamMB = [int]$Matches[1] } }
                if ($msg -match 'ram_avail_mb=(\d+)') { $r.StartupRamAvailMB = [int]$Matches[1] }
                if ($msg -match 'commit_limit_mb=(\d+)') { $r.StartupCommitMB = [int]$Matches[1]; if ($r.LogCommitLimitMB -eq 0) { $r.LogCommitLimitMB = [int64]$Matches[1] } }
                if ($msg -match 'shader_cache_key=([0-9a-f]{8,16})') { $r.ShaderKey = $Matches[1] }
                if ($msg -match 'pipeline_lib=([a-z_]+)') { $r.PipeLibStatus = $Matches[1] }
            } elseif ($msg.StartsWith('startup switches')) {
                if ($msg -match '\| effective:\s*(.+)$') { $r.EffectiveSwitches = $Matches[1].Trim() }
                if ($msg -match '\bVICTORY_STREAM_BOUND=(\S+)') { $r.StreamBound = $Matches[1] }
                if ($msg -match '\bVICTORY_HW_RT=(\S+)') { $r.HwRtSwitch = $Matches[1] }
                foreach ($rm in [regex]::Matches($msg, '\b(VICTORY_HW_RT[A-Z0-9_]*)=([A-Za-z0-9_.,+-]+)')) {
                    $pair = "$($rm.Groups[1].Value)=$($rm.Groups[2].Value)"
                    if ($r.RtSwitches -notcontains $pair) { $r.RtSwitches += $pair }
                }
            }
            continue
        }
        # Compact 10-second health summary.
        if ($nt -eq 'victory_gpu::health' -and $msg.StartsWith('health 10s:')) {
            $r.HasHealth = $true; $r.HasFrameTimeCounts = $true
            if ($r.World -and $msg -match '\(>33ms: (\d+) \[33-50ms: (\d+)\]') {
                $r.Over33 += [int]$Matches[1]
                $r.Micro33To50 += [int]$Matches[2]
            }
            if ($msg -match 'ram_ws=(\d+) MB \(peak (\d+)\) ram_priv=(\d+) MB avail_ram=(\d+) MB \(min (\d+)\)') {
                $r.RamWsLast = [int]$Matches[1]
                $r.RamWsPeak = [math]::Max($r.RamWsPeak, [int]$Matches[2])
                $r.RamPrivLast = [int]$Matches[3]
                $r.AvailRamLast = [int]$Matches[4]
                $r.AvailRamMin = [math]::Min($r.AvailRamMin, [int64]$Matches[5])
            }
            if ($msg -match 'page_faults=\+(\d+) \(total (\d+)\)') {
                $r.PageFaultsPeakDelta = [math]::Max($r.PageFaultsPeakDelta, [int64]$Matches[1])
                $r.PageFaultsTotal = [math]::Max($r.PageFaultsTotal, [int64]$Matches[2])
            }
            if ($msg -match 'vram=(\d+)/(\d+) MB') {
                $r.VramPeakMB = [math]::Max($r.VramPeakMB, [int]$Matches[1])
                if ([int]$Matches[2] -gt 0) {
                    $r.VramBudgetMB = [int]$Matches[2]
                    if ([int]$Matches[2] -lt $r.VramBudgetMinMB) { $r.VramBudgetMinMB = [int]$Matches[2] }
                }
            }
            if ($msg -match 'unsized_win=(\d+) \((\d+) MB\)') {
                $r.HasUnsized = $true
                $r.UnsizedWinLast = [int]$Matches[1]; $r.UnsizedWinLastMB = [int]$Matches[2]
                if ([int]$Matches[2] -gt $r.UnsizedWinPeakMB -or ([int]$Matches[2] -eq $r.UnsizedWinPeakMB -and [int]$Matches[1] -gt $r.UnsizedWinPeak)) {
                    $r.UnsizedWinPeak = [int]$Matches[1]; $r.UnsizedWinPeakMB = [int]$Matches[2]
                }
            }
            if ($msg -match 'MakeResident=(\d+) \(([\d.]+) ms, max ([\d.]+) ms\)') {
                $r.MakeResidentCount = [math]::Max($r.MakeResidentCount, [int]$Matches[1])
                $r.MakeResidentMs = [math]::Max($r.MakeResidentMs, [double]::Parse($Matches[2], $inv))
                $r.MakeResidentMaxMs = [math]::Max($r.MakeResidentMaxMs, [double]::Parse($Matches[3], $inv))
            }
            if ($msg -match 'shaders=(\d+) warm / (\d+) cold') {
                $r.HasShaderCounts = $true; $r.ShadersWarm = [int]$Matches[1]; $r.ShadersCold = [int]$Matches[2]
            }
            if ($msg -match 'pipelines=(\d+) lib / (\d+) made \(([a-z_]+)\)') {
                $r.HasPipeCounts = $true; $r.PipesLib = [int]$Matches[1]; $r.PipesMade = [int]$Matches[2]; $r.PipeLibStatus = $Matches[3]
            }
            if ($msg -match 'fg_drops=(\d+) \(untagged=(\d+)\)') {
                $r.FgDropsTotal = [math]::Max($r.FgDropsTotal, [int]$Matches[1])
                $r.FgUntaggedTotal = [math]::Max($r.FgUntaggedTotal, [int]$Matches[2])
            }
            if ($msg -match 'cpu_idle_min=([\d.]+)/([\d.]+) cores \(bg_steal_max=([\d.]+)\)') {
                $ic = [double]::Parse($Matches[1], $inv); $tc = [double]::Parse($Matches[2], $inv); $bs = [double]::Parse($Matches[3], $inv)
                if ($r.CpuSecs -eq 0) {
                    if ($null -eq $r.MinIdleCores -or $ic -lt $r.MinIdleCores) { $r.MinIdleCores = $ic }
                    if ($tc -gt $r.TotalCores) { $r.TotalCores = $tc }
                    if ($bs -gt $r.MaxBgSteal) { $r.MaxBgSteal = $bs }
                }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::frame_times') {
            $f = $ftRe.Match($msg)
            if ($f.Success) {
                $r.HasFrameTimeCounts = $true
                if ($details -and [int]$f.Groups[1].Value -gt 0) { $r.Stage = 6 }
                $dt = if ($lastFt) { ($at - $lastFt).TotalSeconds } else { 1.0 }
                $lastFt = $at
                if ($r.World) {
                    $r.Fps.Add([double]$f.Groups[1].Value / $(if ($dt -gt 0.5 -and $dt -lt 2) { $dt } else { 1.0 }))
                    $r.MedianMs.Add([double]::Parse($f.Groups[2].Value, $inv))
                    $r.P95Ms.Add([double]::Parse($f.Groups[3].Value, $inv))
                    $r.P99Ms.Add([double]::Parse($f.Groups[4].Value, $inv))
                    $r.Over50 += [int]("0" + $f.Groups[6].Value)
                    $r.Over100 += [int]("0" + $f.Groups[7].Value)
                    $r.Longest = [math]::Max($r.Longest, [double]::Parse($f.Groups[5].Value, $inv))
                }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::host::long_frames') {
            if ($msg.StartsWith('long frame ')) {
                $lm = $lfRe.Match($msg)
                if ($lm.Success) {
                    $msVal = [double]::Parse($lm.Groups[1].Value, $inv)
                    $entry = [pscustomobject]@{ Ms = $msVal; Msg = $msg }
                    $r.AllHitches.Add($entry)
                    if ($r.World) { $r.WorldHitches.Add($entry) }
                }
            } elseif ($msg.StartsWith('CPU over ')) {
                $cm = $cpuRe.Match($msg)
                if ($cm.Success) {
                    $wall = [double]::Parse($cm.Groups[1].Value, $inv)
                    if ($wall -ge 0.2) {
                        $proc = [double]::Parse($cm.Groups[2].Value, $inv)
                        $idle = [double]::Parse($cm.Groups[3].Value, $inv)
                        $sys = [double]::Parse($cm.Groups[4].Value, $inv)
                        $idleCores = $idle / $wall
                        $totCores = $sys / $wall
                        $bgSteal = [math]::Max(0.0, (($sys - $idle) - $proc) / $wall)
                        $r.CpuSecs++
                        if ($null -eq $r.MinIdleCores -or $idleCores -lt $r.MinIdleCores) { $r.MinIdleCores = $idleCores }
                        if ($totCores -gt $r.TotalCores) { $r.TotalCores = $totCores }
                        if ($bgSteal -gt $r.MaxBgSteal) { $r.MaxBgSteal = $bgSteal }
                        if ($idleCores -lt 1.0) { $r.LowIdleSecs++ }
                    }
                }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::host') {
            if ($msg.IndexOf(' draws/frame, dropped ') -ge 0) {
                $f = $fpsRe.Match($msg)
                if ($f.Success) {
                    $drw = [int]$f.Groups[2].Value
                    $pend = [int]$f.Groups[4].Value
                    $r.LastMakingPending = $pend
                    if ($details -and $drw -gt 0) { $r.Stage = 6 }
                    if (-not $r.World -and $drw -ge 1000) { $r.World = $at }
                    if ($r.World) {
                        $r.HostFps.Add([double]::Parse($f.Groups[1].Value, $inv))
                        $r.Dropped.Add([double]::Parse($f.Groups[3].Value, $inv))
                        if ($details) { $r.Making.Add(@{ At = $at; Pending = $pend }) }
                        $r.DroppedIndirect.Add([double]::Parse($f.Groups[5].Value, $inv))
                        if ($drw -ge 1000) {
                            if ($pend -gt $r.WorldMakingMax) { $r.WorldMakingMax = $pend }
                            if ($pend -ge 20) { $r.WorldMakingBlocks++ }
                        }
                    }
                }
                continue
            }
            if ($msg.IndexOf(' draws/frame; dropped per frame: ') -ge 0) {
                $f = $xiaohuFpsRe.Match($msg)
                if ($f.Success) {
                    $drw = [int]$f.Groups[2].Value
                    $pend = [int]$f.Groups[4].Value
                    $r.LastMakingPending = $pend
                    if ($details -and $drw -gt 0) { $r.Stage = 6 }
                    if (-not $r.World -and $drw -ge 1000) { $r.World = $at }
                    if ($null -ne $last5sAt -and [math]::Abs(($at - $last5sAt).TotalSeconds) -le 2.0 -and $r.World) {
                        $last5sInWorld = $true
                    }
                    if ($r.World) {
                        $r.HostFps.Add([double]::Parse($f.Groups[1].Value, $inv))
                        $r.Dropped.Add([double]::Parse($f.Groups[3].Value, $inv))
                        if ($details) { $r.Making.Add(@{ At = $at; Pending = $pend }) }
                        $r.DroppedIndirect.Add([double]::Parse($f.Groups[5].Value, $inv))
                        if ($drw -ge 1000) {
                            if ($pend -gt $r.WorldMakingMax) { $r.WorldMakingMax = $pend }
                            if ($pend -ge 20) { $r.WorldMakingBlocks++ }
                            $bm = $cardBusyRe.Match($msg)
                            if ($bm.Success) {
                                $r.CardBusyWorldCount++
                                if ([int]$bm.Groups[1].Value -ge 100) { $r.CardBusy100Count++ }
                            }
                        }
                    }
                }
                continue
            }
            if ($msg.StartsWith('times between presents over ')) {
                $iv = $xiaohuIntervalsRe.Match($msg)
                if ($iv.Success) {
                    $longMs = [double]::Parse($iv.Groups[5].Value, $inv)
                    $last5sAt = $at
                    $last5sLong = $longMs
                    $last5sInWorld = [bool]$r.World
                    if ($details -and [int]$iv.Groups[1].Value -gt 0) { $r.Stage = 6 }
                    if ($r.World) {
                        $r.MedianMs.Add([double]::Parse($iv.Groups[2].Value, $inv))
                        $r.P95Ms.Add([double]::Parse($iv.Groups[3].Value, $inv))
                        $r.P99Ms.Add([double]::Parse($iv.Groups[4].Value, $inv))
                        $r.Longest = [math]::Max($r.Longest, $longMs)
                        $r.StepMedianMs.Add([double]::Parse($iv.Groups[6].Value, $inv))
                        $r.StepP95Ms.Add([double]::Parse($iv.Groups[7].Value, $inv))
                        $r.StepMaxMs = [math]::Max($r.StepMaxMs, [double]::Parse($iv.Groups[8].Value, $inv))
                    }
                }
                continue
            }
            if ($msg.IndexOf("card memory, the system's count:") -ge 0) {
                $cm = $cardMemCountRe.Match($msg)
                if ($cm.Success) {
                    $used = [int]$cm.Groups[1].Value
                    $bud = [int]$cm.Groups[2].Value
                    $r.VramPeakMB = [math]::Max($r.VramPeakMB, $used)
                    if ($bud -gt 0) {
                        $r.VramBudgetMB = $bud
                        if ($r.StartupDxgiBudgetMB -eq 0) { $r.StartupDxgiBudgetMB = $bud }
                        if ($bud -lt $r.VramBudgetMinMB) { $r.VramBudgetMinMB = $bud }
                        if ($used -gt $bud) { $r.VramOverBudgetBlocks++ }
                    }
                }
                continue
            }
            if ($msg.IndexOf('pipelines since the last line: in play:') -ge 0) {
                $ip = $inPlayPipeRe.Match($msg)
                if ($ip.Success) {
                    $r.InPlayCompiledCount += [int]$ip.Groups[1].Value
                    $r.InPlayCompiledMs += [double]::Parse($ip.Groups[2].Value, $inv)
                }
                continue
            }
            if ($msg.IndexOf('video memory as the system counts it,') -ge 0) {
                $vm = $xiaohuVramRe.Match($msg)
                if ($vm.Success) {
                    $bud = [int]$vm.Groups[1].Value; $used = [int]$vm.Groups[2].Value
                    if ($bud -gt 0) {
                        $r.VramBudgetMB = $bud
                        if ($r.StartupDxgiBudgetMB -eq 0) { $r.StartupDxgiBudgetMB = $bud }
                        if ($bud -lt $r.VramBudgetMinMB) { $r.VramBudgetMinMB = $bud }
                    }
                    $r.VramPeakMB = [math]::Max($r.VramPeakMB, $used)
                }
                continue
            }
            if ($msg.IndexOf('NvAPI_D3D12_QueryCpuVisibleVidmem unavailable') -ge 0 -and $msg -match 'status=-104\b') {
                $r.Bar1CvvRefused = $true
                continue
            }
            if ($msg.IndexOf('NVAPI CPU-visible vidmem: this card and driver do not offer it') -ge 0) {
                $r.Bar1CvvRefused = $true
                continue
            }
            if ($msg.IndexOf('card memory the CPU maps') -ge 0) {
                if ($msg -match 'way="([^"]+)"') {
                    $way = $Matches[1]
                    $mib = if ($msg -match 'cvv_mib=(\d+)') { " ($($Matches[1]) MiB)" } else { '' }
                    $r.Bar1Note = "$way$mib"
                } elseif ($msg -match 'cvv="not_supported"' -or $msg.IndexOf('this card and driver do not offer') -ge 0) {
                    $r.Bar1Note = 'off'
                    $r.Bar1CvvRefused = $true
                } elseif ($msg -match 'supported=false') {
                    $r.Bar1Note = 'off'
                }
                continue
            }
            if ($msg.IndexOf('windows of title memory outside buffers:') -ge 0) {
                $um = $unsizedRe.Match($msg)
                if ($um.Success) {
                    $r.HasUnsized = $true
                    $uN = [int]$um.Groups[1].Value; $uMB = [int]$um.Groups[2].Value
                    $r.UnsizedWinLast = $uN; $r.UnsizedWinLastMB = $uMB
                    if ($uMB -gt $r.UnsizedWinPeakMB -or ($uMB -eq $r.UnsizedWinPeakMB -and $uN -gt $r.UnsizedWinPeak)) {
                        $r.UnsizedWinPeak = $uN; $r.UnsizedWinPeakMB = $uMB
                    }
                }
                continue
            }
            if ($msg.StartsWith('new memory waited for ')) {
                $rm = $resRe.Match($msg)
                if ($rm.Success) {
                    $r.MakeResidentCount = [math]::Max($r.MakeResidentCount, [int]$rm.Groups[1].Value)
                    $r.MakeResidentMs = [math]::Max($r.MakeResidentMs, [double]::Parse($rm.Groups[2].Value, $inv))
                    $r.MakeResidentMaxMs = [math]::Max($r.MakeResidentMaxMs, [double]::Parse($rm.Groups[3].Value, $inv))
                }
                continue
            }
            if ($msg.StartsWith("the texture queue's room:")) {
                $tm = $roomRe.Match($msg)
                if ($tm.Success) {
                    $r.VramPeakMB = [math]::Max($r.VramPeakMB, [int]$tm.Groups[1].Value)
                    $r.VramBudgetMB = [int]$tm.Groups[2].Value
                    if ([int]$tm.Groups[2].Value -gt 0 -and [int]$tm.Groups[2].Value -lt $r.VramBudgetMinMB) { $r.VramBudgetMinMB = [int]$tm.Groups[2].Value }
                }
                continue
            }
        }
        if ($nt -eq 'victory_gpu::alloc_bg') {
            $ab = $allocBgUploadRe.Match($msg)
            if ($ab.Success) {
                $grows = [int]$ab.Groups[1].Value
                if ($grows -gt 0 -and $null -ne $last5sAt -and $last5sInWorld -and $last5sLong -gt 150.0 -and [math]::Abs(($at - $last5sAt).TotalSeconds) -le 2.0) {
                    $lastGrow = @{ At = $last5sAt; Grows = $grows; MaxBefore = $r.FgUploadStutterMaxMs }
                    $r.FgUploadStutterBlocks++
                    $r.FgUploadStutterGrows += $grows
                    $r.FgUploadStutterMaxMs = [math]::Max($r.FgUploadStutterMaxMs, $last5sLong)
                }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::heaps' -and $msg.IndexOf('heaps made on a frame thread: ') -ge 0) {
            $wu = $waitedUploadRe.Match($msg)
            if ($wu.Success) {
                # This line knows more than alloc_bg's of the same 5 s: it replaces what that one counted.
                if ($null -ne $lastGrow -and $lastGrow.At -eq $last5sAt) {
                    $r.FgUploadStutterBlocks--
                    $r.FgUploadStutterGrows -= $lastGrow.Grows
                    $r.FgUploadStutterMaxMs = $lastGrow.MaxBefore
                }
                $lastGrow = $null
                $grows = [int]$wu.Groups[1].Value
                $beside = [int64]$wu.Groups[2].Value -lt $ramReserveMB -and $null -ne $last5sAt -and $last5sInWorld -and $last5sLong -gt 150.0 -and [math]::Abs(($at - $last5sAt).TotalSeconds) -le 2.0
                # The blocks made in the same 5 s explain a long picture only if making them took a good part of it: a picture
                # of 3 s beside two blocks of 5 ms had another cause.
                $wm = $waitedMsRe.Match($msg)
                $madeMs = if ($wm.Success) { [double]::Parse($wm.Groups[2].Value, $inv) } else { $last5sLong }
                if ($beside -and $wm.Success -and $last5sLong -gt $r.LowRamMadeBeside) {
                    $r.LowRamMade = [int]$wm.Groups[1].Value; $r.LowRamMadeMs = $madeMs; $r.LowRamMadeBeside = $last5sLong
                }
                if ($grows -gt 0 -and $beside -and $madeMs -ge $last5sLong / 4) {
                    $r.FgUploadStutterBlocks++
                    $r.FgUploadStutterGrows += $grows
                    $r.FgUploadStutterMaxMs = [math]::Max($r.FgUploadStutterMaxMs, $last5sLong)
                }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::hostmem') {
            if ($msg.StartsWith("the layer's memory on the host device, MB")) {
                $hostMemBuf = $msg
            } else {
                Update-HostMemSnapshot $r $msg $xiaohuHostMemRe
            }
            continue
        }
        if ($nt -eq 'victory_gpu::cardmem') {
            if ($msg -match 'card memory: budget (\d+) MB' -and $r.VramBudgetMB -eq 0) { $r.VramBudgetMB = [int]$Matches[1] }
            continue
        }
        if ($msg -match 'prompts: auto picked button style controls="?(\w+)"? style="?([^"]+?)"?\s*$') {
            $r.Prompts = "controls $($Matches[1]), icons $($Matches[2])"
        } elseif ($msg -match 'prompts: (unknown game build, no icon hook|icon hook refused)') {
            $r.PromptsWarn = $Matches[1]
        }
        # (Its id, never the name the player gave it.)
        if ($nt -eq 'victory::run' -and $msg.StartsWith('saves: ')) {
            if ($msg -match '^saves: a playthrough of its own is played\b.*\bplaythrough=(p[\d-]+)') { $r.Playthrough = "playthrough $($Matches[1]), with its own saves" }
            elseif ($msg.StartsWith('saves: the first playthrough is played instead')) { $r.Playthrough = 'the first playthrough, because the chosen one could not be used' }
        }
        if ($nt -eq 'victory_hle::modules::wasapi') {
            $audioName = ''
            if ($msg -match '\bname="([^"]+)"') { $audioName = $Matches[1].Trim() }
            elseif ($msg -match '\bname=(.+?)(?:\s+(?:flow|role|stalled_ms|sample_rate|buffer_frames|padding|frames_written|frames_consumed|updates|max_frames|max_dynamic|period_ms|has_event)=|$)') { $audioName = $Matches[1].Trim() }
            if ($msg -match 'audio: WASAPI (?:endpoint opened|client initialized|spatial stream activated)') {
                if ($audioName) { $r.AudioEndpoint = $audioName }
            } elseif ($msg -match 'audio: WASAPI endpoint stalled') {
                $r.AudioStalled = $true
                if (-not $r.AudioEndpoint -and $audioName) { $r.AudioEndpoint = $audioName }
            } elseif ($msg -match 'audio: switch(?:ed|ing) stalled WASAPI (?:endpoint|spatial stream) to clock-paced null (?:audio )?sink') {
                $r.AudioStalled = $true
                $r.AudioFallback = $true
                if (-not $r.AudioEndpoint -and $audioName) { $r.AudioEndpoint = $audioName }
            } elseif ($msg -match 'audio: the WASAPI endpoint plays again') {
                # Said only after a stall. A device that stops again is reported anew.
                $r.AudioStalled = $false
                $r.AudioFallback = $false
                $r.AudioCameBack++
            } elseif ($msg -match 'audio: the device ran dry') {
                if ($msg -match '\bholes=(\d+) lost_ms=(\d+) longest_ms=(\d+)') {
                    $r.AudioDry += [int]$Matches[1]
                    $r.AudioDryMs += [int]$Matches[2]
                    $dryWorst = [int]$Matches[3]
                    if ($dryWorst -gt $r.AudioDryWorst -and $msg -match '\bcause="([^"]+)"') {
                        $r.AudioDryWorst = $dryWorst
                        $r.AudioDryWhy = $Matches[1]
                    }
                }
            } elseif ($msg -match 'audio: the XMA decoder came late to emptied voices.*\blate=(\d+)') {
                # Up to 3.5.2: 20 ms without a new block, which the game mostly had sound of its own for. No proof of a cut.
                $r.AudioLateVoices += [int]$Matches[1]
            } elseif ($msg -match 'audio: single sounds began late.*\bbegan_late=(\d+)') {
                $r.AudioLateVoices += [int]$Matches[1]
            } elseif ($msg -match 'audio: the XMA decoder came too late.*\bcut=(\d+)') {
                $r.AudioCutVoices += [int]$Matches[1]
            }
            continue
        }
        if ($nt -eq 'victory_gpu::frame') {
            if ($msg -match '\binterval=([0-9.]+(?:ns|us|\u00B5s|ms|s))\b') {
                $ivMs = Convert-RustDurationMs $Matches[1]
                if ($null -ne $ivMs) { $r.FrameIntervalMs = $ivMs }
                if ($msg -match '\btitle=([0-9.]+(?:ns|us|\u00B5s|ms|s))\b') {
                    $tMs = Convert-RustDurationMs $Matches[1]
                    if ($null -ne $tMs) { $r.FrameIntervalTitleMs = $tMs }
                }
                if ($msg -match 'frame interval overridden') { $r.FrameIntervalOverridden = $true }
            }
            if ($msg -match 'FPS cap enabled.*\bfps=([\d.]+)') {
                $r.FpsCapEffective = $Matches[1]
                $r.FpsCapSource = 'FPS_CAP'
            }
            continue
        }
        if ($nt -eq 'victory_gpu::framewaits') {
            $fs = $fwSleepRe.Match($msg)
            if ($fs.Success) {
                $r.FwSleepPlaces = [math]::Max($r.FwSleepPlaces, [int]$fs.Groups[1].Value)
                $r.FwSleepMs.Add([double]::Parse($fs.Groups[2].Value, $inv))
                $topSleep = $fs.Groups[3].Value.Trim()
                if ($topSleep -match '^(\S+\s+Sleep\(\d+\))\s+[\d.]+\s+calls,\s+([\d.]+)\s+ms') {
                    $r.FwSleepTop = "$($Matches[1]) $($Matches[2]) ms"
                } elseif (-not $r.FwSleepTop) { $r.FwSleepTop = $topSleep }
                continue
            }
            $fl = $fwLayerRe.Match($msg)
            if ($fl.Success) {
                $callPart = $fl.Groups[1].Value
                if ($callPart -match 'ExecuteCommandLists ([\d.]+)') { $r.FwExecMs.Add([double]::Parse($Matches[1], $inv)) }
                if ($callPart -match 'the present ([\d.]+)') { $r.FwPresentMs.Add([double]::Parse($Matches[1], $inv)) }
                $r.FwEventSleepMs.Add([double]::Parse($fl.Groups[2].Value, $inv))
                foreach ($fm in [regex]::Matches($fl.Groups[3].Value, '([\d.]+) at most')) {
                    $r.FwFenceMaxMs = [math]::Max($r.FwFenceMaxMs, [double]::Parse($fm.Groups[1].Value, $inv))
                }
                continue
            }
            continue
        }
        if ($nt -eq 'victory_gpu::cardzones') {
            $cz = $czTimeRe.Match($msg)
            if ($cz.Success) {
                $r.CardGfxMs.Add([double]::Parse($cz.Groups[1].Value, $inv))
                $r.CardCmpMs.Add([double]::Parse($cz.Groups[2].Value, $inv))
            }
            continue
        }
        if ($nt -in @('victory_gpu::pipeline::host', 'victory_gpu::pipeline::make') -and
            $msg.StartsWith('pipelines: trace: creating ')) {
            $traced = Parse-PipelineTrace $msg
            if ($traced) { $r.LastCreation = $traced }
            continue
        }
        if ($nt -in @('victory_gpu::pipeline::host', 'victory_gpu::pipeline::make') -and
            ($msg.StartsWith('pipelines: being made:') -or $msg.StartsWith('pipelines: the first creation on this card:'))) {
            $parsed = Parse-CompilingShaders $msg
            if ($parsed) { $r.LastCompiling = $parsed }
            continue
        }
        if ($nt -eq 'victory_gpu::pipeline::make') {
            if ($msg -match 'made=(\d+)\s+loaded_with_blob=(\d+)\s+skipped_with_blob=(\d+)\s+created_without_blob=(\d+)') {
                $r.HasPipeCounts = $true
                $r.PipesLib = [int]$Matches[2]
                $r.PipesMade = [int]$Matches[4]
                $r.PipeLibStatus = "blobs ($($Matches[1]) queued)"
            } elseif ($msg -match 'listed=(\d+)\s+queued=(\d+).*?\bms=(\d+)') {
                $r.PipeQueuedTotal = [int]$Matches[2]
                $r.PipePreloadMs = [int]$Matches[3]
            }
            continue
        }
        if ($nt -eq 'victory_gpu::pipeline::blobs') {
            if ($msg -match 'folder=(blobs-[0-9a-f]+)') { $r.PipeBlobFolder = $Matches[1] }
            continue
        }
        if ($nt -eq 'victory_gpu::shader_cache') {
            if ($msg -match 'shader cache: cannot be opened') { $r.ShaderCacheNote = 'unopened (translating afresh)' }
            continue
        }
        if ($nt -eq 'victory_gpu::dlss') {
            if ($msg -match 'DLSS: feature made') {
                $pq = if ($msg -match 'perf_quality=(\S+)') { $Matches[1] } else { '' }
                $pr = if ($msg -match 'preset=(\S+)') { $Matches[1] } else { '' }
                $ren = if ($msg -match 'render=(\d+x\d+)') { $Matches[1] } else { '' }
                $outRes = if ($msg -match 'output=(\d+x\d+)') { $Matches[1] } else { '' }
                if ($ren) { $r.DlssRenderSize = $ren }
                if ($outRes) { $r.DlssOutputSize = $outRes }
                $uParts = @('DLSS')
                if ($pq) { $uParts += $pq }
                if ($pr) { $uParts += "preset $pr" }
                if ($ren -and $outRes) { $uParts += "$ren->$outRes" }
                $r.UpscalerNote = ($uParts -join ' ')
            } elseif ($msg -match 'XeSS was chosen but is not there \(.*\); in its place upscales: (.+)$') {
                $r.XessInstead = $Matches[1].Trim()
            }
            continue
        }
        if ($nt -eq 'victory_gpu::fsr') {
            if ($msg -match 'FSR: the title''s upscaler context made') {
                $runs = if ($msg -match 'runs=(\S+)') { $Matches[1].Trim('"') } else { 'FSR' }
                $r.UpscalerNote = "FSR ($runs)"
            } elseif ($msg -match 'FSR: the title''s upscaler context was not made:\s*([^;]+)') {
                if (-not $r.FsrNote) { $r.FsrNote = $Matches[1].Trim() }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::xess') {
            if ($msg -match 'XeSS: upscaler context initialized') {
                $ver = if ($msg -match 'sdk_version=(\S+)') { $Matches[1].Trim('"') } else { '' }
                $qual = if ($msg -match 'quality="([^"]+)"') { $Matches[1] } elseif ($msg -match 'quality=(\S+)') { $Matches[1].Trim('"') } else { '' }
                $ren = if ($msg -match 'render=(\d+x\d+)') { $Matches[1] } else { '' }
                $outRes = if ($msg -match 'output=(\d+x\d+)') { $Matches[1] } else { '' }
                $uParts = @('XeSS')
                if ($ver) { $uParts += $ver }
                if ($qual) { $uParts += $qual }
                if ($ren -and $outRes) { $uParts += "$ren->$outRes" }
                $r.UpscalerNote = ($uParts -join ' ')
            }
            continue
        }
        if ($nt -eq 'victory_gpu::mvfg') {
            if ($msg -match 'MVFG frame generation: (\d+) passes compiled') { $r.MvfgPasses = [int]$Matches[1] }
            continue
        }
        if ($nt -eq 'victory_gpu::reflex') {
            if ($msg -match 'Reflex: low latency mode on') {
                $r.ReflexActive = $true
                if ($msg -match 'boost=true') { $r.ReflexBoost = $true }
            } elseif ($msg -match 'Reflex: low latency mode off') {
                $r.ReflexActive = $false
            } elseif ($msg -match 'Reflex: not available:\s*(.+)$') {
                $r.ReflexActive = $false
                $r.ReflexCode = $Matches[1].Trim()
            } elseif ($msg -match 'Reflex: NvAPI_D3D_SetSleepMode refused') {
                $r.ReflexActive = $false
                if ($msg -match 'status=(-?\d+)') { $r.ReflexCode = "status $($Matches[1])" }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::antilag2') {
            if ($msg -match 'Anti-Lag 2:\s*on\b') {
                $r.AntiLag2Status = 'on'
            } elseif ($msg -match 'Anti-Lag 2:\s*off\b') {
                $r.AntiLag2Status = 'off'
            } elseif ($msg -match 'Anti-Lag 2:\s*not available\s*\((.+)\)\s*$') {
                $r.AntiLag2Status = "not available ($($Matches[1].Trim()))"
            } elseif ($msg -match 'Anti-Lag 2:\s*disabled for this run\s*\((.+)\)\s*$') {
                $r.AntiLag2Status = "off (disabled: $($Matches[1].Trim()))"
            }
            continue
        }
        if ($nt -eq 'victory_gpu::dlssfg') {
            if ($msg -match '(DLSS|FSR|MVFG) frame generation: on, (\d+) generated to each frame of the title \((\d+)x\)') {
                $r.FgOn = $true
                $r.FgChosen = "$($Matches[1]) $($Matches[3])x"
                if (-not $r.FgRequested) { $r.FgRequested = 'v3' }
                if (-not $r.FgReason) { $r.FgReason = 'active' }
                continue
            }
            if ($msg -match 'frame generation: off; the title''s frames are presented as they are') {
                if (-not $r.FgChosen) { $r.FgChosen = 'off' }
                continue
            }
            if ($msg -match '(DLSS|FSR|MVFG) frame generation: (?:feature|context) made') {
                $r.FgOn = $true
                if (-not $r.FgChosen) { $r.FgChosen = $Matches[1] }
                continue
            }
            if ($msg -match '(DLSS|FSR|MVFG) frame generation is off for the rest of the run:\s*([^;]+)') {
                $fb = "$($Matches[1]) off: $($Matches[2].Trim())"
                if ($r.FgFallback1x.Count -lt 2 -and -not $r.FgFallback1x.Contains($fb)) { $r.FgFallback1x.Add($fb) }
                continue
            }
            if ($msg -match '^frame generation VRAM headroom guard:') {
                if ($r.World) { $r.FgVramGuardedWarnCount++ }
                continue
            }
            $lfgs = $xiaohuFgStatsRe.Match($msg)
            if ($lfgs.Success) {
                $fgMode = $lfgs.Groups[1].Value.Trim()
                $dlssGen = [double]::Parse($lfgs.Groups[2].Value, $inv)
                $fsrGen = [double]::Parse($lfgs.Groups[3].Value, $inv)
                $presRate = [double]::Parse($lfgs.Groups[4].Value, $inv)
                $titleRate = [double]::Parse($lfgs.Groups[5].Value, $inv)
                $noInRate = [double]::Parse($lfgs.Groups[6].Value, $inv)
                $noCamRate = [double]::Parse($lfgs.Groups[7].Value, $inv)
                $failRate = [double]::Parse($lfgs.Groups[8].Value, $inv) + [double]::Parse($lfgs.Groups[9].Value, $inv)
                $r.XiaohuFgMode = $fgMode
                $r.XiaohuFgGenRate = [math]::Max($r.XiaohuFgGenRate, ($dlssGen + $fsrGen))
                $r.XiaohuFgPresRate = $presRate
                $r.XiaohuFgTitleRate = $titleRate
                $r.XiaohuFgFailRate = [math]::Max($r.XiaohuFgFailRate, $failRate)
                if ($msg -match '\bskipped_gen=(\d+)') {
                    $r.FgSkippedGenTotal = [math]::Max($r.FgSkippedGenTotal, [int]$Matches[1])
                }
                if ($r.World) {
                    $r.XiaohuFgNoInputsRate = [math]::Max($r.XiaohuFgNoInputsRate, $noInRate)
                    $r.XiaohuFgNoCamRate = [math]::Max($r.XiaohuFgNoCamRate, $noCamRate)
                    if ($msg -match '([\d.]+)\s+VRAM-headroom guarded') {
                        $vramGuardRate = [double]::Parse($Matches[1], $inv)
                        $r.XiaohuFgVramGuardedRate = [math]::Max($r.XiaohuFgVramGuardedRate, $vramGuardRate)
                    }
                }
                if ($fgMode -ne 'off') {
                    $r.FgOn = $true
                    if ($r.World) {
                        if ($presRate -gt 0) { $r.Shown.Add($presRate) }
                        if ($titleRate -gt 1.0 -and $presRate -le ($titleRate * 1.05)) {
                            $r.FgSilentDrops += [int][math]::Round($titleRate)
                        }
                    }
                }
                continue
            }
            $lmv = $xiaohuMvfgStatsRe.Match($msg)
            if ($lmv.Success) {
                $mvGen = [double]::Parse($lmv.Groups[1].Value, $inv)
                $mvFail = [double]::Parse($lmv.Groups[2].Value, $inv)
                $r.MvfgContexts = [math]::Max($r.MvfgContexts, [int]$lmv.Groups[3].Value)
                if ($mvGen -gt 0) { $r.XiaohuFgGenRate = [math]::Max($r.XiaohuFgGenRate, $mvGen) }
                if ($mvFail -gt 0) { $r.XiaohuFgFailRate = [math]::Max($r.XiaohuFgFailRate, $mvFail) }
                continue
            }
            continue
        }
        if ($nt -eq 'victory_gpu::copystat' -and $msg -match '^memory: (\d+) MB private \((\d+) MB of it in memory; the PC has (\d+) MB free') {
            $r.RamPrivLast = [int]$Matches[1]
            $ws = [int]$Matches[2]; $av = [int64]$Matches[3]
            $r.RamWsLast = $ws; $r.RamWsPeak = [math]::Max($r.RamWsPeak, $ws)
            $r.AvailRamLast = $av; $r.AvailRamMin = [math]::Min($r.AvailRamMin, $av)
            continue
        }
        if ($nt -eq 'victory_gpu::streamline' -or $nt -like 'victory_gpu::streamline::*') {
            if ($msg -match 'FG selection: requested=(\S+) chosen=(.+?) reason=(\S+)') {
                $r.FgRequested = $Matches[1]; $r.FgChosen = $Matches[2]; $r.FgReason = $Matches[3]
                continue
            }
            if ($msg -match 'Streamline FG/Reflex device state: dlss_g_ready=(true|false) reflex_active=(true|false) pcl_active=(true|false)') {
                $r.ReflexActive = ($Matches[2] -eq 'true')
                $r.PclActive = ($Matches[3] -eq 'true')
                if ($msg -match 'reflex_code=(-?\d+)') { $r.ReflexCode = $Matches[1] }
                continue
            }
            if ($msg -match 'Streamline: Reflex low latency on' -and $null -eq $r.ReflexActive) {
                if ($msg -match 'code=(\d+)') { $r.ReflexActive = ($Matches[1] -eq '0'); $r.ReflexCode = $Matches[1] }
                continue
            }
            if ($msg.IndexOf('FG fell back to 1X OUT') -ge 0) {
                $fb = if ($msg -match 'code=(-?\d+)\s+result=([^\s"]+)') { "code $($Matches[1]) ($($Matches[2]))" } elseif ($msg -match 'reason=(\S+)') { $Matches[1] } else { 'device/options failed' }
                if ($r.FgFallback1x.Count -lt 2 -and -not $r.FgFallback1x.Contains($fb)) { $r.FgFallback1x.Add($fb) }
                continue
            }
            if ($nt -eq 'victory_gpu::streamline::untagged') {
                if ($msg -match 'showed no generated frame') {
                    if ($msg -match '\btotal=(\d+)') { $r.FgDropsTotal = [math]::Max($r.FgDropsTotal, [int]$Matches[1]) }
                    if ($msg -match '\bcount=(\d+)') { $r.FgDropsCount += [int]$Matches[1] }
                } elseif ($msg -match 'showed fewer generated frames than requested') {
                    if ($msg -match '\bskipped_total=(\d+)') { $r.FgSkippedGenTotal = [math]::Max($r.FgSkippedGenTotal, [int]$Matches[1]) }
                } elseif ($msg -match 'without depth or motion vectors tagged') {
                    if ($msg -match '\btotal=(\d+)') { $r.FgUntaggedTotal = [math]::Max($r.FgUntaggedTotal, [int]$Matches[1]) }
                }
                continue
            }
            if ($nt -eq 'victory_gpu::streamline::fsr') {
                if ($msg -match 'is missing; it stays off') { $r.FsrNote = 'DLLs missing' }
                elseif ($msg -match 'stays off: it needs DLSS') { $r.FsrNote = 'needs DLSS' }
                elseif ($msg -match 'context was not made') { $r.FsrNote = 'context creation failed' }
                continue
            }
            if ($msg -match '^FSR 3 frame generation: (\d+) presents with it on .*?, (\d+) off, (\d+) prepare dispatches failed') {
                $r.FsrOn += [int]$Matches[1]; $r.FsrOff += [int]$Matches[2]; $r.FsrFailed += [int]$Matches[3]
                if ([int]$Matches[1] -gt 0) { $r.FgOn = $true }
                continue
            }
            $f = $fgRe.Match($msg)
            if ($f.Success) {
                $el = if ($lastFg) { ($at - $lastFg).TotalSeconds } else { 0 }
                $lastFg = $at
                $onCount = [int]$f.Groups[1].Value
                $shownCount = [int]$f.Groups[3].Value
                if ($onCount -gt 0) {
                    $r.FgOn = $true
                    $r.FgPresentsOn += $onCount
                    $r.FgFramesShown += $shownCount
                    # When VRAM is exhausted, Streamline can return success while silently producing
                    # zero generated frames (shown <= on) or fewer than 2x (< 2 * on). Count those
                    # lost generated frames after world entry even if drops_total logged 0.
                    if ($r.World) {
                        if ($shownCount -le $onCount) {
                            $r.FgSilentDrops += $onCount
                        } elseif ($shownCount -lt ($onCount * 2)) {
                            $r.FgSilentDrops += (($onCount * 2) - $shownCount)
                        }
                    }
                }
                if ($r.World -and $el -gt 0 -and $onCount -gt 0) { $r.Shown.Add([double]$shownCount / $el) }
                if ($f.Groups[4].Success) { $r.FgStatusLast = $f.Groups[4].Value }
                if ($f.Groups[5].Success) { $r.FgDropsTotal = [math]::Max($r.FgDropsTotal, [int]$f.Groups[5].Value) }
                if ($f.Groups[6].Success) { $r.FgUntaggedTotal = [math]::Max($r.FgUntaggedTotal, [int]$f.Groups[6].Value) }
                if ($f.Groups[7].Success) { $r.ReflexActive = ($f.Groups[7].Value -eq 'true') }
                if ($f.Groups[8].Success) { $r.PclActive = ($f.Groups[8].Value -eq 'true') }
                if ($f.Groups[9].Success) { $r.FgSkippedGenTotal = [math]::Max($r.FgSkippedGenTotal, [int]$f.Groups[9].Value) }
                continue
            }
            if (-not $r.Adapter -and $msg -match 'Streamline loaded .*adapter="([^"]+)"') { $r.Adapter = $Matches[1] }
            if (-not $r.Driver -and $msg -match 'driver (\d+\.\d+)') { $r.Driver = $Matches[1] }
            continue
        }
        if ($nt -eq 'victory_gpu::host::vfg') {
            if ($msg -match 'NVIDIA VFG generated frames presented') { $r.VfgGenerated = $true; $r.FgOn = $true }
            elseif ($msg -match 'Could not start NVIDIA VFG worker') { $r.VfgNote = 'start failed (1X fallback)' }
            elseif ($msg -match 'NVIDIA VFG stopped; presenting rendered frames') { $r.VfgNote = 'stopped (1X fallback)' }
            elseif ($msg -match 'NVIDIA VFG pair exceeded 500 ms') { if (-not $r.VfgNote) { $r.VfgNote = '500ms timeout (1X fallback)' } }
            continue
        }
        if ($msg -match 'ray tracing was on by default on this card and (\d+) pipelines were refused') {
            $r.RtSeen = $true
            $r.RtDefaultOn = $true
            $nRef = [int]$Matches[1]
            if ($nRef -gt $r.RtRefusedWarn) { $r.RtRefusedWarn = $nRef }
        }
        if ($nt -eq 'victory_gpu::hwrt_policy' -or $msg -match '^ray tracing: (on|off) \(') {
            if ($msg -match 'ray tracing: (on|off) \(([^;)]+)') {
                $rtState = $Matches[1]; $rtWhy = $Matches[2].Trim()
                if ($rtState -eq 'on') { $r.RtSeen = $true }
                $r.RtReason = "$rtState ($rtWhy)"
                if ($rtState -eq 'on' -and $rtWhy -like '*on by default on this card*') { $r.RtDefaultOn = $true }
            }
            continue
        }
        if ($nt -eq 'victory_gpu::hwrt' -or $msg.StartsWith('hardware RT') -or $msg.StartsWith('hardware DXR 1.1') -or $msg.StartsWith('VICTORY_HW_RT=')) {
            $r.RtSeen = $true
            if ($msg -match 'hardware DXR 1\.1 RT manager initialized') { $r.RtInit = 'DXR 1.1 active' }
            elseif ($msg -match 'lacks DXR 1\.1') { $r.RtInit = 'GPU lacks DXR 1.1' }
            elseif ($msg -match 'failed to initialize DXR 1\.1') { $r.RtInit = 'DXR 1.1 init failed' }
            elseif ($msg -match '^hardware RT BLAS memory: budget (\d+) MB, live (\d+) MB \((\d+) BLAS\).*?evicted (\d+) \((\d+) MB\)') {
                $r.RtBlasBudgetMB = [int]$Matches[1]; $r.RtBlasMB = [int]$Matches[2]; $r.RtBlasLive = [int]$Matches[3]
                $r.RtEvicted = [int]$Matches[4]; $r.RtEvictedMB = [int]$Matches[5]
            } elseif ($msg -match '^hardware RT: BLAS live (\d+).*?TLAS live (\d+).*?evicted (\d+).*?AS memory (\d+) MB') {
                $r.RtBlasLive = [int]$Matches[1]; $r.RtTlasLive = [int]$Matches[2]
                if ([int]$Matches[3] -gt $r.RtEvicted) { $r.RtEvicted = [int]$Matches[3] }
                if ($r.RtBlasMB -eq 0) { $r.RtBlasMB = [int]$Matches[4] }
            } elseif ($msg -match '^hardware RT budget .*?deferred builds (\d+), rehydrates (\d+), refits (\d+);.*?at most \d+ waiting, (\d+) now; frames with a backlog (\d+)') {
                $r.RtBuildDeferred = [int]$Matches[1] + [int]$Matches[2]
                $r.RtRefitDeferred = [int]$Matches[3]
                $r.RtWaitingNow = [int]$Matches[4]
                $r.RtBacklogFrames = [int]$Matches[5]
            }
            continue
        }
        if ($nt -eq 'victory_gpu::flicker_trace') {
            $r.FlickerSeen = $true
            if ($msg.StartsWith('flicker trace summary ')) {
                $r.FlickerSummaryLast = $msg
            } elseif ($msg -match '^flicker trace rank #\d+: (buf=0x[0-9a-fA-F]+\+\S+) .*?tw=\[clashes=(\d+) bytes=(\d+) .*?(?:cw_dirty=(\d+) )?.*?\] haz=\[tot=(\d+)[^\]]*\](?: stale=\[d=(\d+))?') {
                $bk = $Matches[1]
                $cw = if ($Matches[4]) { [int64]$Matches[4] } else { 0 }
                $st = if ($Matches[6]) { [int64]$Matches[6] } else { 0 }
                $score = [int64]$Matches[2] * 64 + $st * 96 + $cw * 32 + [int64]$Matches[5]
                $prev = $r.FlickerTop[$bk]
                if ($null -eq $prev -or $score -ge $prev.Score) {
                    $r.FlickerTop[$bk] = [pscustomobject]@{ Score = $score; Line = ($msg -replace '^flicker trace rank #\d+:\s*', '') }
                }
            }
            continue
        }
        if ($nt -eq 'victory::mods' -or $msg -match '(?:^|\s)mod (?:loaded|failed to load)(?:\s|$)') {
            if ($msg -match '(?:^|\s)mod loaded(?:\s|$)') {
                $mp = ''
                if ($msg -match '\bpath="([^"]+)"') { $mp = $Matches[1].Trim() }
                elseif ($msg -match '\bpath=(.+?)(?=\s+mod loaded\s*$|$)') { $mp = $Matches[1].Trim() }
                $mn = ''
                if ($msg -match '\bmod_name="([^"]+)"') { $mn = $Matches[1].Trim() }
                elseif ($msg -match '\bmod_name=(.+?)(?=\s+path=|\s+mod loaded\s*$|$)') { $mn = $Matches[1].Trim() }
                $leaf = if ($mp) { ($mp -split '[\\/]')[-1] } else { $mn }
                if ($leaf -and -not $r.ModsLoaded.Contains($leaf)) { $r.ModsLoaded.Add($leaf) }
                continue
            }
            if ($msg -match '(?:^|\s)mod failed to load(?:\s|$)') {
                $mc = 0
                if ($msg -match '\berror=(\d+)') { $mc = [int]$Matches[1] }
                $mp = ''
                if ($msg -match '\bpath="([^"]+)"') { $mp = $Matches[1].Trim() }
                elseif ($msg -match '\bpath=(.+?)(?=\s+error=\d+|\s+mod failed to load\s*$|$)') { $mp = $Matches[1].Trim() }
                $mn = ''
                if ($msg -match '\bmod_name="([^"]+)"') { $mn = $Matches[1].Trim() }
                elseif ($msg -match '\bmod_name=(.+?)(?=\s+path=|\s+error=\d+|\s+mod failed to load\s*$|$)') { $mn = $Matches[1].Trim() }
                $leaf = if ($mp) { ($mp -split '[\\/]')[-1] } else { $mn }
                if ($leaf) {
                    $dup = @($r.ModsFailed | Where-Object { $_.File -ieq $leaf -and $_.Code -eq $mc }).Count -gt 0
                    if (-not $dup) { $r.ModsFailed.Add([pscustomobject]@{ File = $leaf; Code = $mc }) }
                }
                continue
            }
        }
    }
    if ($null -ne $hostMemBuf) {
        Update-HostMemSnapshot $r $hostMemBuf $xiaohuHostMemRe
        $hostMemBuf = $null
    }
    }
    finally { $reader.Dispose() }
    if ($r.News) { Add-ScreenTime $r.News $r.Last }
    $r.Budget = [math]::Max($budgetSeconds.Count, $keptSeconds.Count)
    $r.FirstErrors = @($errorKinds.Values | ForEach-Object { if ($_.N -gt 1) { "$($_.N)x $($_.Text)" } else { $_.Text } })
    $r.UniqueWarnings = $warnKinds.Count
    $r.LastWarnings = @($warnKinds.Values | Sort-Object Seq | Select-Object -Last 5 | ForEach-Object { if ($_.N -gt 1) { "$($_.N)x $($_.Text)" } else { $_.Text } })
    if ($r.FgDropsTotal -eq 0 -and $r.FgDropsCount -gt 0) { $r.FgDropsTotal = $r.FgDropsCount }
    $r.ExeArg = Get-HeaderExePath $r.Header
    $hSw = Get-HeaderSwitches $r.Header
    if ($hSw.Contains('VICTORY_LOG')) { $r.LogLevelHint = $hSw['VICTORY_LOG'] }
    elseif ($hSw.Contains('XIAOHU_LOG')) { $r.LogLevelHint = $hSw['XIAOHU_LOG'] }
    if ($hSw.Contains('VICTORY_ADAPTER')) { $r.HeaderAdapter = Get-HeaderPathValue $r.Header 'VICTORY_ADAPTER' }
    elseif ($hSw.Contains('XIAOHU_ADAPTER')) { $r.HeaderAdapter = Get-HeaderPathValue $r.Header 'XIAOHU_ADAPTER' }
    if ($hSw.Contains('XIAOHU_NO_MODS') -and "$($hSw['XIAOHU_NO_MODS'])".Trim() -eq '1') { $r.ModsOff = $true }
    if (-not $r.VsyncState) {
        if ($hSw.Contains('XIAOHU_VSYNC') -and $hSw['XIAOHU_VSYNC'] -match '^(?i:1|on|true|yes)$') { $r.VsyncState = 'on' }
        elseif ($hSw.Contains('XIAOHU_VSYNC') -and $hSw['XIAOHU_VSYNC'] -match '^(?i:0|off|false|no)$') { $r.VsyncState = 'off' }
        elseif ($hSw.Contains('VICTORY_VSYNC') -and $hSw['VICTORY_VSYNC'] -match '^(?i:1|on|true|yes)$') { $r.VsyncState = 'on' }
        elseif ($hSw.Contains('VICTORY_VSYNC') -and $hSw['VICTORY_VSYNC'] -match '^(?i:0|off|false|no)$') { $r.VsyncState = 'off' }
        elseif ($hSw.Contains('XIAOHU_TEARING') -and $hSw['XIAOHU_TEARING'] -match '^(?i:0|off|false|no)$') { $r.VsyncState = 'on' }
        elseif ($hSw.Contains('VICTORY_TEARING') -and $hSw['VICTORY_TEARING'] -match '^(?i:0|off|false|no)$') { $r.VsyncState = 'on' }
    }
    return $r
}

function Convert-RustDurationMs([string]$Token) {
    if (-not $Token) { return $null }
    if ($Token -match '^([0-9]+(?:\.[0-9]+)?)(ns|us|\u00B5s|ms|s)$') {
        $v = [double]::Parse($Matches[1], $inv)
        $unit = $Matches[2]
        if ($unit -eq 'ns') { return $v / 1000000.0 }
        if ($unit -eq 'us' -or $unit -eq ([char]0x00B5 + 's')) { return $v / 1000.0 }
        if ($unit -eq 'ms') { return $v }
        if ($unit -eq 's')  { return $v * 1000.0 }
    }
    return $null
}

# Frame-rate cap, frame generation, upscaler and Reflex settings in force (always shown in every report).
function Get-SettingsSummary($Run) {
    $sw = Get-HeaderSwitches $Run.Header
    $lowWarn = ''

    # 1. Frame-rate cap in force.
    $capText = ''
    $capFpsNum = $null
    $fpsEnvVal = ''
    $fpsEnvKey = ''
    foreach ($k in 'VICTORY_FPS_CAP', 'XIAOHU_FPS_CAP', 'XIAOHU_FRAME_RATE', 'VICTORY_MENU_FPS', 'VICTORY_FRAME_RATE') {
        if ($sw.Contains($k) -and $sw[$k]) { $fpsEnvKey = $k; $fpsEnvVal = $sw[$k]; break }
    }
    $ivOverrideMs = $null
    if ($sw.Contains('VICTORY_FRAME_INTERVAL_MS') -and $sw['VICTORY_FRAME_INTERVAL_MS'] -match '^[0-9]+(?:\.[0-9]+)?$') {
        $ivOverrideMs = [double]::Parse($sw['VICTORY_FRAME_INTERVAL_MS'], $inv)
    } elseif ($sw.Contains('XIAOHU_FRAME_INTERVAL_MS') -and $sw['XIAOHU_FRAME_INTERVAL_MS'] -match '^[0-9]+(?:\.[0-9]+)?$') {
        $ivOverrideMs = [double]::Parse($sw['XIAOHU_FRAME_INTERVAL_MS'], $inv)
    } elseif ($sw.Contains('VICTORY_FRAME_INTERVAL_US') -and $sw['VICTORY_FRAME_INTERVAL_US'] -match '^\d+$') {
        $ivOverrideMs = [double]::Parse($sw['VICTORY_FRAME_INTERVAL_US'], $inv) / 1000.0
    } elseif ($sw.Contains('XIAOHU_FRAME_INTERVAL_US') -and $sw['XIAOHU_FRAME_INTERVAL_US'] -match '^\d+$') {
        $ivOverrideMs = [double]::Parse($sw['XIAOHU_FRAME_INTERVAL_US'], $inv) / 1000.0
    }

    if ($Run.FpsCapEffective) {
        $capFpsNum = [double]::Parse($Run.FpsCapEffective, $inv)
        $capText = "$($Run.FpsCapEffective) fps (FPS_CAP)"
    } elseif ($Run.TitleFrameRateCap) {
        $tf = [double]::Parse($Run.TitleFrameRateCap, $inv)
        if ($tf -ge 1000.0) { $capText = 'uncapped' }
        else { $capFpsNum = $tf; $capText = "$($Run.TitleFrameRateCap) fps" }
    } elseif ($Run.InEffectMode -and "$($Run.InEffectMode['fps_cap'])" -match '^([\d.]+) fps \(default for this screen\)') {
        # Nobody chose one (XIAOHU_FRAME_RATE_BY_SCREEN).
        $capFpsNum = [double]::Parse($Matches[1], $inv); $capText = "$($Matches[1]) fps (default for this screen)"
    } elseif ($fpsEnvVal) {
        $lcFps = $fpsEnvVal.ToLowerInvariant()
        if ($lcFps -in 'uncapped', 'off', '0', '1000') { $capText = "uncapped ($fpsEnvKey)" }
        elseif ($fpsEnvVal -match '^[0-9]+(?:\.[0-9]+)?$') {
            $capFpsNum = [double]::Parse($fpsEnvVal, $inv)
            $capText = "$fpsEnvVal fps ($fpsEnvKey)"
        } else { $capText = "$fpsEnvVal ($fpsEnvKey)" }
    } elseif ($null -ne $ivOverrideMs) {
        if ($ivOverrideMs -le 0.0) { $capText = 'uncapped (interval=0 ms)' }
        else {
            $capFpsNum = 1000.0 / $ivOverrideMs
            $capText = "$($capFpsNum.ToString('0.#', $inv)) fps (interval $($ivOverrideMs.ToString('0.#', $inv)) ms)"
        }
    } elseif ($null -ne $Run.FrameIntervalMs) {
        if ($Run.FrameIntervalMs -le 0.0) { $capText = 'uncapped (interval 0 ms)' }
        else {
            $capFpsNum = 1000.0 / $Run.FrameIntervalMs
            $src = if ($Run.FrameIntervalOverridden) { 'overridden interval' } else { 'title interval' }
            $capText = "$($capFpsNum.ToString('0.#', $inv)) fps ($src $($Run.FrameIntervalMs.ToString('0.#', $inv)) ms)"
        }
    } else {
        $capText = 'default (not logged)'
    }
    if ($null -ne $Run.FrameIntervalMs -and $Run.FrameIntervalMs -gt 100.0) {
        $ivFps = 1000.0 / $Run.FrameIntervalMs
        if ($null -eq $capFpsNum -or $ivFps -lt $capFpsNum) { $capFpsNum = $ivFps }
        if ($capText -notmatch 'interval') { $capText += " [interval $($Run.FrameIntervalMs.ToString('0.#', $inv)) ms]" }
    }
    if ($null -ne $capFpsNum -and $capFpsNum -gt 0.0 -and $capFpsNum -lt 10.0) {
        $lowWarn = "absurdly low FPS cap ($($capFpsNum.ToString('0.#', $inv)) fps < 10)"
        $Run.LowFpsCapWarning = $lowWarn
        $capText += " [WARNING: $lowWarn]"
    }

    # 2. Frame generation in force.
    $fgText = if ($Run.FgChosen) { $Run.FgChosen }
        elseif ($Run.FgOn) { 'on' }
        elseif ($sw.Contains('XIAOHU_FRAME_GENERATION') -and $sw['XIAOHU_FRAME_GENERATION']) {
            $v = $sw['XIAOHU_FRAME_GENERATION']
            if ($v -in '0', 'off', 'false') { 'off' } else { $v }
        } elseif ($sw.Contains('VICTORY_MENU_FRAMEGEN') -and $sw['VICTORY_MENU_FRAMEGEN']) {
            $v = $sw['VICTORY_MENU_FRAMEGEN']
            if ($v -in '0', 'off', 'false') { 'off' } elseif ($v -match '^[2-6]$') { "${v}x" } else { '2x' }
        } elseif ($sw.VICTORY_FRAMEGEN -eq '1') {
            "DLSS $(if ($sw.VICTORY_FRAMEGEN_X) { $sw.VICTORY_FRAMEGEN_X } else { '2' })x"
        } elseif ($sw.VICTORY_FSR_FRAMEGEN -in '1', '4' -and $sw.VICTORY_FRAMEGEN_X -ne '0') {
            "FSR $(if ($sw.VICTORY_FRAMEGEN_X) { $sw.VICTORY_FRAMEGEN_X } else { '2' })x"
        } elseif ($sw.VICTORY_VFG_X -match '^[2-6]$') {
            "VFG $($sw.VICTORY_VFG_X)x"
        } elseif ($Run.StartupFgSummary) { $Run.StartupFgSummary }
        elseif ($Run.Header) { 'off' }
        else { 'not logged' }

    # 3. Upscaler in force.
    $upText = if ($Run.UpscalerNote) { $Run.UpscalerNote }
        elseif ($sw.VICTORY_PC_FSR -eq '1') { "FSR$(if ($sw.VICTORY_DLSS_MODE) { " $($sw.VICTORY_DLSS_MODE)" })" }
        elseif ($sw.VICTORY_DLSS -eq '1') {
            $dm = if ($sw.VICTORY_DLSS_MODE) { $sw.VICTORY_DLSS_MODE } elseif ($sw.VICTORY_MENU_DLSS -and $sw.VICTORY_MENU_DLSS -ne 'off') { $sw.VICTORY_MENU_DLSS } else { 'on' }
            "DLSS $dm"
        } elseif ($sw.Contains('XIAOHU_UPSCALER') -and $sw['XIAOHU_UPSCALER']) {
            $sw['XIAOHU_UPSCALER']
        } elseif ($sw.Contains('VICTORY_UPSCALER') -and $sw['VICTORY_UPSCALER']) {
            $sw['VICTORY_UPSCALER']
        } elseif ($sw.VICTORY_MENU_DLSS -eq 'off') { 'off' }
        elseif ($Run.StartupDlssAvail -eq $true -and $Run.StartupDlssMode) { "DLSS $($Run.StartupDlssMode)" }
        elseif ($Run.Header) { 'off' }
        else { 'default (not logged)' }
    if ($sw.Contains('XIAOHU_UPSCALER') -and $sw['XIAOHU_UPSCALER'] -and $sw.Contains('VICTORY_UPSCALER') -and $sw['VICTORY_UPSCALER'] -and
        $sw['XIAOHU_UPSCALER'].ToLowerInvariant() -ne $sw['VICTORY_UPSCALER'].ToLowerInvariant()) {
        $upText += " (conflict: XIAOHU_UPSCALER=$($sw['XIAOHU_UPSCALER']) vs VICTORY_UPSCALER=$($sw['VICTORY_UPSCALER']))"
    }

    # 4. Reflex (if known).
    $reflexPart = ''
    if ($null -ne $Run.ReflexActive) {
        $reflexPart = if ($Run.ReflexActive) { if ($Run.ReflexBoost) { 'on+boost' } else { 'on' } } else { 'off' }
    } elseif ($sw.Contains('XIAOHU_REFLEX') -and $sw['XIAOHU_REFLEX']) {
        $reflexPart = $sw['XIAOHU_REFLEX']
    } elseif ($sw.Contains('VICTORY_REFLEX') -and $sw['VICTORY_REFLEX']) {
        $reflexPart = $sw['VICTORY_REFLEX']
    }

    $parts = @("FPS cap=$capText", "FG=$fgText", "upscaler=$upText")
    if ($reflexPart) { $parts += "Reflex=$reflexPart" }
    if ($Run.VsyncState) { $parts += "V-Sync=$($Run.VsyncState)" }
    return ($parts -join '; ')
}

# The settings the run had, from the launcher's first line ("# console=... switches: K=V ..." or "# xiaohu=...").
function Get-ModeText([string]$Header) {
    if (-not $Header) { return '' }
    $sw = Get-HeaderSwitches $Header
    $console = if ($Header -match 'console=(\S+)') { $Matches[1] } else { '' }
    $build = if ($Header -match 'build=(\S+)') { $Matches[1] } else { '' }
    $dlss = if ($sw.VICTORY_DLSS -eq '1') {
        $dm = if ($sw.VICTORY_DLSS_MODE) { $sw.VICTORY_DLSS_MODE } elseif ($sw.VICTORY_MENU_DLSS -and $sw.VICTORY_MENU_DLSS -ne 'off') { $sw.VICTORY_MENU_DLSS } else { 'on' }
        "DLSS $dm"
    } else { 'no DLSS' }
    $fg = if ($sw.VICTORY_FRAMEGEN -eq '1') {
        "frame generation $(if ($sw.VICTORY_FRAMEGEN_X) { $sw.VICTORY_FRAMEGEN_X } else { 2 })x"
    } elseif ($sw.VICTORY_FSR_FRAMEGEN -in '1', '4' -and $sw.VICTORY_FRAMEGEN_X -ne '0') {
        # 4: the newest AMD's library offers the card, which is FSR 3 before RX 9000.
        "FSR $(if ($sw.VICTORY_FSR_FRAMEGEN -eq '4') { '4 or 3' } else { '3' }) frame generation $(if ($sw.VICTORY_FRAMEGEN_X) { $sw.VICTORY_FRAMEGEN_X } else { 2 })x"
    } elseif ($sw.VICTORY_VFG_X -match '^[2-6]$') {
        "NVIDIA VFG $($sw.VICTORY_VFG_X)x"
    } else { 'no frame generation' }
    $fast = $sw.VICTORY_MENU_FPS -eq '1000'
    $parts = @($(if ($console -eq 'series-s') { 'Series S' } elseif ($console -eq 'series-x') { "Series X $($sw.VICTORY_MENU_RES)" } else { $console }), $dlss, $fg)
    if ($fast) { $parts += 'no frame cap' }
    if ($build -and $build -ne 'release') { $parts += "$build build" }
    # Modes share settings and F1 can override them. Only trust a named launch mode.
    $mode = if ($sw.VICTORY_LAUNCHER_MODE -match '^(?:[1-79]|16gb)$') { $sw.VICTORY_LAUNCHER_MODE } else { '' }
    return (($parts | Where-Object { $_ }) -join ', ') + $(if ($mode) { " (mode $mode)" } else { '' })
}

# This fork's version, '' where none is found (never throws): git describe where the folder is a clone; else, in a
# copy from a public zip, RELEASE\MANIFEST.txt's header ("# Xiaohu v3 (5 Dec 2026)" and optional "# source: ..."),
# HOW-TO-RUN.md's opening lines, FORK.md's heading, or the newest release named in docs\STABLE-V1.md.
function Get-ForkVersion([string]$Root = $repo) {
    try {
        if ((Test-Path -LiteralPath (Join-Path $Root '.git')) -and (Get-Command git -ErrorAction SilentlyContinue)) {
            $v = & git -C $Root describe --tags --always 2>$null
            if ($LASTEXITCODE -eq 0 -and "$v".Trim()) { return "$v".Trim() }
        }
    }
    catch { }
    try {
        $manifest = Join-Path $Root 'RELEASE\MANIFEST.txt'
        if (Test-Path -LiteralPath $manifest -PathType Leaf) {
            $hdr = @(Get-Content -LiteralPath $manifest -TotalCount 4 -Encoding UTF8)
            $title = ''
            $commit = ''
            foreach ($line in $hdr) {
                if (-not $title -and $line -match '^#\s+((?:Xiaohu|VIctory(?:-NVIDIA)?|Xiaohu)[A-Za-z0-9 ._(),+-]{1,70})$') {
                    $cand = $Matches[1].Trim()
                    if ($cand -notmatch '[\\/]|@') { $title = $cand }
                } elseif (-not $commit -and $line -match '^#\s+source:\s*(?:tag\s+([A-Za-z0-9._-]+),?\s*)?(?:commit\s+([0-9a-f]{7,40}))') {
                    $shortSha = $Matches[2].Substring(0, [math]::Min(7, $Matches[2].Length))
                    $commit = if ($Matches[1]) { "$($Matches[1]) ($shortSha)" } else { "commit $shortSha" }
                }
            }
            if ($title) {
                if ($commit -and $title -notmatch [regex]::Escape($commit)) { return "$title [$commit]" }
                return $title
            }
            if ($commit) { return $commit }
        }
    }
    catch { }
    $verRe = '(?i)stable[ -]v(\d+(?:\.\d+)*)'
    $xiaohuRe = '(?i)\b(Xiaohu\s+v\d+(?:\.\d+)*(?:-[A-Za-z0-9.]+)?)'
    $dateRe = '\b(\d{1,2} [A-Z][a-z]{2,8} \d{4})\b'
    try {
        $how = Join-Path $Root 'HOW-TO-RUN.md'
        if (Test-Path -LiteralPath $how) {
            $head = @(Get-Content -LiteralPath $how -TotalCount 5 -Encoding UTF8)
            foreach ($hl in $head) {
                if ($hl -match $verRe) {
                    $v = "stable v$($Matches[1])"
                    if ($hl -match $dateRe) { $v += " ($($Matches[1]))" }
                    return $v
                }
                if ($hl -match $xiaohuRe) {
                    $v = $Matches[1]
                    if ($hl -match $dateRe) { $v += " ($($Matches[1]))" }
                    return $v
                }
            }
        }
    }
    catch { }
    try {
        $fork = Join-Path $Root 'FORK.md'
        if (Test-Path -LiteralPath $fork) {
            foreach ($line in [IO.File]::ReadAllLines($fork)) {
                if ($line -match '^#+ What it changes' -and $line -match $verRe) {
                    $v = "stable v$($Matches[1])"
                    if ($line -match $dateRe) { $v += " ($($Matches[1]))" }
                    return $v
                }
            }
        }
    }
    catch { }
    try {
        $doc = Join-Path $Root 'docs\STABLE-V1.md'
        if (Test-Path -LiteralPath $doc) {
            $best = $null
            foreach ($m in [regex]::Matches([IO.File]::ReadAllText($doc), '(?m)^#+ (stable-v(\d+(?:\.\d+)*))')) {
                $ver = [version]($m.Groups[2].Value + $(if ($m.Groups[2].Value -notmatch '\.') { '.0' } else { '' }))
                if (-not $best -or $ver -gt $best.V) { $best = @{ V = $ver; Name = $m.Groups[1].Value } }
            }
            if ($best) { return $best.Name }
        }
    }
    catch { }
    return ''
}

# Use event data, whose field names and positions do not depend on the display language.
function Read-CrashRecord([string]$Provider, [xml]$Xml) {
    $data = @{}; $values = @()
    foreach ($field in $Xml.SelectNodes("/*[local-name()='Event']/*[local-name()='EventData']/*[local-name()='Data']")) {
        $values += $field.InnerText
        if ($field.GetAttribute('Name')) { $data[$field.GetAttribute('Name')] = $field.InnerText }
    }
    if ($Provider -eq 'Application Error') {
        if ($data.AppName) { $app = $data.AppName; $module = $data.ModuleName; $code = $data.ExceptionCode; $offset = $data.FaultingOffset }
        elseif ($values.Count -ge 8) { $app, $module, $code, $offset = $values[0,3,6,7] }
        else { return }
    } elseif ($Provider -eq 'Windows Error Reporting') {
        if ($data.EventName -notin @('APPCRASH','BEX','BEX64')) { return }
        $app = $data.P1; $module = $data.P4
        if ($data.EventName -eq 'APPCRASH') { $code = $data.P7; $offset = $data.P8 }
        else { $code = $data.P8; $offset = $data.P7 }
    } else { return }
    $appLeaf = [IO.Path]::GetFileName($app)
    if ($appLeaf -notin @('victory.exe','victory.exe','xiaohu.exe')) { return }
    $leaf = [IO.Path]::GetFileName($module)
    if ($leaf -notmatch '^[\w.-]+\.(dll|exe)$') { $leaf = 'unknown' }
    $hex = { param($v) if ($v -match '^(?:0x)?([0-9a-f]{1,16})$') { '0x' + $Matches[1].ToUpperInvariant() } else { 'unknown' } }
    return @{ App = $appLeaf; Module = $leaf; Code = (& $hex $code); Offset = (& $hex $offset); Provider = $Provider }
}

function Get-RunCrash($From, $To, $NextStart) {
    $result = @{ Records = @(); Status = '' }
    if (-not $From -or -not $To) { $result.Status = 'run time unavailable'; return $result }
    $start = $To.AddMinutes(-3); if ($start -lt $From) { $start = $From }
    $end = $To.AddMinutes(3)
    if ($NextStart -and $NextStart -le $end) { $end = $NextStart.AddTicks(-1) }
    if ($end -lt $start) { return $result }
    try {
        $filter = @{ LogName = 'Application'; Id = @(1000,1001); StartTime = $start; EndTime = $end }
        # Get-WinEvent is newest first. Match victory.exe before keeping one per provider.
        $seen = @{}
        foreach ($ev in (Get-WinEvent -FilterHashtable $filter -ErrorAction Stop)) {
            $provider = $ev.ProviderName
            if ($provider -notin @('Application Error','Windows Error Reporting') -or $seen[$provider]) { continue }
            $record = Read-CrashRecord $provider ($ev.ToXml())
            if ($record) { $record.At = $ev.TimeCreated; $result.Records += $record; $seen[$provider] = $true }
            if ($seen.Count -eq 2) { break }
        }
    } catch {
        if ($_.Exception -is [UnauthorizedAccessException] -or $_.CategoryInfo.Category -eq 'PermissionDenied') { $result.Status = 'access denied' }
        elseif ($_.FullyQualifiedErrorId -notlike 'NoMatchingEventsFound*') { $result.Status = 'could not be read' }
    }
    return $result
}

function Get-FailureLines($Run, $Crash, [string]$Build, [string]$Windows, $From, $To, $NextStart) {
    $tail = @($Run.Tail.ToArray())
    $terminal = ($tail -join [Environment]::NewLine)
    $errorEnd = $terminal -match '(?m)^(?:\S+Z\s+ERROR\s|Error:|thread .*panicked at|fatal error:)'
    if ($Run.World -and -not $Run.Layer -and -not $Run.DeviceRemoved -and -not $Crash.Records.Count -and
        ($Run.ExitCode -eq '0' -or (-not $Run.ExitCode -and (-not $errorEnd -or $Run.Closed)))) { return }

    $layer = $Run.Layer
    $history = Read-CrashHistory $From $To '' $NextStart
    if (-not $layer) { $layer = $history.Layer }
    # Errors of our own that stopped a thread: from crashes.log, else from the run's last lines.
    $panics = @($history.Panics)
    if (-not $panics.Count) {
        for ($n = 0; $n -lt $tail.Count; $n++) {
            $panic = Read-PanicNote $tail[$n] $null
            if (-not $panic) { continue }
            if ($n + 1 -lt $tail.Count) { Add-PanicText $panic $tail[$n + 1] }
            $panics += $panic
        }
    }
    # The one the run may have ended with: not one a thread got over long before.
    $lastPanic = if ($panics.Count) { $panics[-1] } else { $null }
    if ($lastPanic -and $lastPanic.At -and $lastPanic.At -lt $To.ToUniversalTime().AddMinutes(-1)) { $lastPanic = $null }
    $hdrSw = Get-HeaderSwitches $Run.Header
    $switches = [ordered]@{}
    $amdMap = [ordered]@{
        'XIAOHU_AMD_HEAP_INDEX_SPLIT' = 'heap_index_split'
        'XIAOHU_AMD_HEAP_FIRST_LANE'  = 'heap_first_lane'
        'XIAOHU_AMD_NO_LIVE_QUADS'    = 'no_live_quads'
        'XIAOHU_AMD_COHERENT_VIEWS'   = 'coherent_views'
        'XIAOHU_AMD_BVH_FENCES'       = 'bvh_fences'
        'XIAOHU_AMD_WAVE32_FALLBACK'  = 'wave32_fallback'
        'XIAOHU_AMD_WAVE32_LANE_MASK' = 'wave32_lane_mask'
        'XIAOHU_AMD_LOOP_EXIT'        = 'loop_exit'
        'XIAOHU_AMD_JOIN_EDGES'       = 'join_edges'
        'XIAOHU_AMD_SCALAR_CLAMP'     = 'scalar_clamp'
        'XIAOHU_AMD_RQ_LANE_GUARD'    = 'rq_lane_guard'
        'XIAOHU_AMD_WORKER_CAP'       = 'worker_cap'
        'XIAOHU_AMD_COMPILER_GUARD'   = 'compiler_guard'
        'XIAOHU_AMD_GUARD_WAITS'      = 'guard_waits'
        'XIAOHU_AMD_SAMPLER_GUARD'    = 'sampler_guard'
        'XIAOHU_AMD_COMPARE_SPLIT'    = 'compare_split'
        'XIAOHU_AMD_LEAVE_OUT'        = 'leave_out'
        'XIAOHU_AMD_GLASS_PREPASS'    = 'glass_prepass'
    }
    foreach ($entry in $amdMap.GetEnumerator()) {
        $key = $entry.Key; $field = $entry.Value
        $vKey = $key -replace '^XIAOHU_', 'VICTORY_'
        if ($Run.AmdSwitches -and $Run.AmdSwitches.Contains($field)) {
            $rawVal = $Run.AmdSwitches[$field]
            $switches[$key] = if ($rawVal -eq '1') { 'on' } elseif ($rawVal -eq '0') { 'off' } else { $rawVal }
        } elseif ($hdrSw.Contains($key)) {
            $switches[$key] = $hdrSw[$key]
        } elseif ($hdrSw.Contains($vKey)) {
            $switches[$key] = $hdrSw[$vKey]
        } else {
            $switches[$key] = 'unset'
        }
        if ($switches[$key] -match '[\\/]') { $switches[$key] = '<path>' }
    }
    $intelMap = [ordered]@{
        'XIAOHU_INTEL_NO_BACKGROUND_WORK' = 'no_background_work'
        'XIAOHU_INTEL_IGC_LOCK'           = 'igc_lock'
        'XIAOHU_INTEL_MAX_CS_DXIL_KB'     = 'max_cs_dxil_kb'
        'XIAOHU_INTEL_SINGLE_SUBMIT'      = 'single_submit'
        'XIAOHU_INTEL_COPY_GUARD'         = 'copy_guard'
        'XIAOHU_INTEL_CMD_SIG_UNLOCK'     = 'cmd_sig_unlock'
        'XIAOHU_INTEL_MESH_REST'          = 'mesh_rest'
    }
    $showIntelSwitches = ($Run.IntelSwitches -and $Run.IntelSwitches.Count -gt 0) -or
        ($Run.HostCard -and $Run.HostCard -match 'Intel|\bArc\b') -or
        ($hdrSw.Contains('XIAOHU_TEST_VENDOR') -or $hdrSw.Contains('VICTORY_TEST_VENDOR')) -or
        $hdrSw.Contains('VICTORY_MESH_REST')
    if (-not $showIntelSwitches) {
        foreach ($ik in $intelMap.Keys) {
            if ($hdrSw.Contains($ik) -or $hdrSw.Contains(($ik -replace '^XIAOHU_', 'VICTORY_'))) { $showIntelSwitches = $true; break }
        }
    }
    if ($showIntelSwitches) {
        foreach ($entry in $intelMap.GetEnumerator()) {
            $key = $entry.Key; $field = $entry.Value
            $vKey = $key -replace '^XIAOHU_', 'VICTORY_'
            if ($Run.IntelSwitches -and $Run.IntelSwitches.Contains($field)) {
                $rawVal = $Run.IntelSwitches[$field]
                if ($field -eq 'max_cs_dxil_kb') {
                    $switches[$key] = if ($rawVal -eq '0') { 'off' } else { $rawVal }
                } else {
                    $switches[$key] = if ($rawVal -eq '1') { 'on' } elseif ($rawVal -eq '0') { 'off' } else { $rawVal }
                }
            } elseif ($hdrSw.Contains($key)) {
                $switches[$key] = $hdrSw[$key]
            } elseif ($hdrSw.Contains($vKey)) {
                $switches[$key] = $hdrSw[$vKey]
            } elseif ($field -eq 'mesh_rest' -and $hdrSw.Contains('VICTORY_MESH_REST')) {
                $switches[$key] = $hdrSw['VICTORY_MESH_REST']
            } else {
                $switches[$key] = 'unset'
            }
            if ($switches[$key] -match '[\\/]') { $switches[$key] = '<path>' }
        }
    }
    foreach ($name in 'DLSS','FRAMEGEN') {
        $key = 'VICTORY_' + $name
        $switches[$key] = if ($hdrSw.Contains($key)) { $hdrSw[$key] } else { 'unset' }
        if ($switches[$key] -match '[\\/]') { $switches[$key] = '<path>' }
    }
    'Switches: ' + (($switches.GetEnumerator() | ForEach-Object { "$($_.Key)=$($_.Value)" }) -join ' ')
    if ($layer) {
        "Layer:     $($layer.Summary)"
        if ($layer.Frames.Count) { 'Frames:    ' + ($layer.Frames -join ' < ') }
        if ($layer.Compiling.Count) { 'Compiling: ' + ($layer.Compiling -join '; ') }
        elseif ($Run.LastCompiling) { "Compiling: $($Run.LastCompiling) (last logged)" }
        if ($layer.Calling.Count) { 'Calling:   ' + ($layer.Calling -join '; ') }
    } elseif ($Run.LastCompiling -and ($Crash.Records.Count -or $Run.ExitCode -in @('-1073740791', '3', '-1073741819'))) {
        "Compiling: $($Run.LastCompiling) (last logged)"
    }
    foreach ($panic in ($panics | Select-Object -Last 2)) {
        $when = if ($panic.At) { "$($panic.At.ToLocalTime().ToString('HH:mm:ss', $inv)) " } else { '' }
        "Panic:     ${when}thread $($panic.Thread) at $($panic.Place)$(if ($panic.Text) { ": $($panic.Text)" })"
    }
    $cleanExit = ($Run.ExitCode -eq '0') -or ($Run.Closed -and -not $Crash.Records.Count -and -not $layer -and -not $Run.DeviceRemoved)
    if ($Run.LastCreation -and -not $cleanExit) {
        "Last creation: $($Run.LastCreation)"
    }
    if ($Run.DeviceRemoved -or $Run.DredState -or $Run.DredFault -or $Run.DredBreadcrumb) {
        $gpuParts = @()
        if ($Run.DeviceRemoved) { $gpuParts += "reason: $($Run.DeviceRemoved)" }
        if ($Run.DredState) { $gpuParts += "DRED: $($Run.DredState)" }
        if ($Run.DredFault) { $gpuParts += "page fault: $($Run.DredFault)" }
        if ($Run.DredBreadcrumb) { $gpuParts += "stopped: $($Run.DredBreadcrumb)" }
        if ($Run.LastSubmission) { $gpuParts += $Run.LastSubmission }
        "GPU fault: $($gpuParts -join '; ')"
    }
    $infoSuppressed = ($Run.InfoLines -eq 0) -and (($Run.WarnLines -gt 0) -or ($Run.Errors -gt 0) -or ($Run.LogLevelHint -match '^(warn|error|off)$'))
    $stages = 'no startup step logged','launcher','device','shader model check','first shaders translated','first pipelines made','first frame'
    $stage = if ($Run.World) { 'world' }
        elseif ($infoSuppressed -and $Run.Stage -ge 6) { 'rendering (INFO lines suppressed; world telemetry unavailable)' }
        else { $stages[$Run.Stage] + ' (log ends before world)' }
    "Last step: $stage$(if ($null -ne $Run.ExitCode) { ", process exit $($Run.ExitCode)" })"
    $card = if ($Run.HostCard) { $Run.HostCard } elseif ($infoSuppressed) { 'not logged (INFO lines suppressed)' } else { 'not logged' }
    "Direct3D:  host card $card | highest shader model $(if ($Run.Model) { $Run.Model } else { 'not logged' })"
    $core = $null; $runtime = 'could not check'; $sdk = 'could not check'
    try {
        if ($Build -notin @('release','diag')) { $Build = 'release' }
        $bin = Join-Path $repo "target\$Build"
        $menuPlay = Get-HeaderPathValue $Run.Header 'VICTORY_MENU_PLAY'
        $playDir = if ($menuPlay -and $menuPlay -match '\.exe$') { try { Split-Path -Parent $menuPlay } catch { '' } } else { '' }
        $corePaths = @(Join-Path $bin 'D3D12\D3D12Core.dll')
        if ($playDir) { $corePaths += Join-Path $playDir 'D3D12\D3D12Core.dll' }
        $coreFile = $corePaths | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf -ErrorAction SilentlyContinue } | Select-Object -First 1
        $core = [bool]$coreFile
        if ($core) {
            $version = (Get-Item -LiteralPath $coreFile).VersionInfo
            $runtime = "present ($($version.FileMajorPart).$($version.FileMinorPart).$($version.FileBuildPart).$($version.FilePrivatePart))"
        } elseif ($Windows -match 'Windows 11') {
            $runtime = 'not needed (Windows 11)'
        } else { $runtime = 'missing' }
        $slFiles = 'sl.interposer.dll','sl.common.dll','sl.dlss.dll','sl.dlss_g.dll','sl.reflex.dll','sl.pcl.dll','nvngx_dlss.dll','nvngx_dlssg.dll'
        $headerSl = Get-HeaderPathValue $Run.Header 'VICTORY_STREAMLINE_DIR'
        $appHome = if ($env:VICTORY_HOME) { $env:VICTORY_HOME } elseif ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'victory' } else { '' }
        $slCands = @()
        foreach ($d in @(
            $env:VICTORY_STREAMLINE_DIR,
            $headerSl,
            (Join-Path $repo 'nvidia-sdk\Streamline\bin\x64'),
            $(if ($appHome) { Join-Path $appHome 'nvidia-sdk\Streamline\bin\x64' }),
            $playDir
        )) {
            if ($d -and $slCands -notcontains $d) { $slCands += $d }
        }
        $bestPresent = 0
        foreach ($d in $slCands) {
            if (-not (Test-Path -LiteralPath $d -PathType Container -ErrorAction SilentlyContinue)) { continue }
            $present = @($slFiles | Where-Object { Test-Path -LiteralPath (Join-Path $d $_) -PathType Leaf }).Count
            if ($present -gt $bestPresent) { $bestPresent = $present }
            if ($bestPresent -eq $slFiles.Count) { break }
        }
        $fsrPresent = if (Get-Command Test-FsrFiles -ErrorAction SilentlyContinue) {
            Test-FsrFiles (Get-FsrDir $repo)
        } else {
            Test-Path -LiteralPath (Join-Path $repo 'amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll') -PathType Leaf
        }
        $sdk = "NVIDIA $bestPresent/$($slFiles.Count) files | AMD FSR 3 $(if ($fsrPresent) { 'present' } else { 'missing or incomplete' })"
    } catch { }
    "Files now: D3D12Core.dll $runtime | $sdk"
    if ($Run.Header -match '\bcard8=(on|off)\b') { "Profile:   8 GB profile $($Matches[1])" }
    if ($Run.Header -match '\bcard12=(on|off)\b') { "Profile:   12 GB profile $($Matches[1])" }
    if (-not $Run.Reasons.Count -and $Run.Header -match '\bVICTORY_AMD_SIZE_HANDLE=1\b' -and
        $Run.Header -notmatch '\bVICTORY_DLSS=1\b' -and $Run.Header -match '\bconsole=series-s\b') {
        'Launcher:  AMD compatibility settings, Series S game upscaling'
    }
    if ($Run.Header -match '\bVICTORY_FSR_FRAMEGEN=([14])\b') {
        "Launcher:  FSR $(if ($Matches[1] -eq '4') { '4 or 3' } else { '3' }) frame generation requested$(if ($Run.Header -match '\bVICTORY_FRAMEGEN_X=0\b') { ', initially off' })"
    }
    $hasCard12Reason = $false
    foreach ($reason in $Run.Reasons) {
        if ($reason -match '12 GB profile') { $hasCard12Reason = $true }
        "Launcher:  $reason"
    }
    if (-not $hasCard12Reason -and $Run.Card12Profile) {
        "Launcher:  12 GB profile: $($Run.Card12Profile)"
    } elseif (-not $hasCard12Reason -and $Run.Header -match '\bcard12=on\b') {
        'Launcher:  12 GB profile: on'
    }
    foreach ($record in $Crash.Records) {
        "$($record.Provider): $($record.Module), exception $($record.Code), fault offset $($record.Offset)"
    }
    if ($Crash.Status) { "Application log: $($Crash.Status)" }
    elseif (-not $Crash.Records.Count) { 'Application log: no matching victory.exe/victory.exe crash' }
    $record = $Crash.Records | Where-Object { $_.Provider -eq 'Application Error' } | Select-Object -First 1
    if (-not $record) { $record = $Crash.Records | Select-Object -First 1 }
    $tagged = '^(?:victory|xiaohu|xiaohu)-image-[\da-f]{16}(?:-p[\da-f]{8})?\.dll$'
    $foreign = $layer.ForeignImage -or @(@($layer) + $Crash.Records | Where-Object { $_.Module -match $untaggedImage }).Count -gt 0
    $fault = if ($layer.Code) { $layer } else { $record }
    $early = $fault.At -and $Run.First -and $fault.At.ToUniversalTime() -ge $Run.First -and
        $fault.At.ToUniversalTime() -le $Run.First.AddSeconds(15)
    $gpuRemovedText = if ($Run.DeviceRemoved) { $Run.DeviceRemoved } elseif ($layer -and $layer.Summary -match 'host GPU failure') { $layer.Summary } else { '' }
    $appName = if ($record -and $record.App) { $record.App } else { 'victory.exe' }
    $verdict = if ($foreign) { "this crash record is from another build of the program, not from this folder's victory.exe" }
        elseif ($terminal -match '(?im)^Error: game file not readable: ([^\\/:*?"<>|\r\n]+\.dll), ([0-9]+ bytes)\.') {
            "game file not readable: $($Matches[1]), $($Matches[2])"
        }
        elseif ($terminal -match '(?im)^Error: preparing [^\r\n]*?[\\/]([^\\/:*?"<>|\r\n]+\.dll)(?:: |\s+Caused by:\s+)malformed image:') {
            "game file not readable: $($Matches[1]), size unknown"
        }
        elseif ($early -and $fault.Code -eq '0x80000003' -and $fault.Module -match $tagged) {
            if ($fault.Offset -match '^0x0*2219650$' -and $Run.Header -match '\bconsole=series-s\b' -and $Run.Stage -eq 6 -and -not $Run.World) {
                'Series S with DLAA (fixed in v1.9.17; on older versions put VICTORY_MENU_DLSS=quality in victory-settings.txt)'
            } elseif ($fault.Offset -notmatch '^0x0*22106e0$') { 'the game stopped at an early breakpoint (cause unknown)' }
            elseif ($hdrSw['VICTORY_READ_BOUNCE'] -eq '1') { 'the game stopped at its own start-up check within seconds although the read bounce was on' }
            else { 'the game stopped at its own start-up check within seconds (known on Windows 10: one large file read comes back wrong; from v1.9.14 the launcher sets VICTORY_READ_BOUNCE=1 on Windows 10 against it)' }
        }
        elseif ($fault -and $fault.Module -eq 'amdxc64.dll') { "the shader compiler of the card's driver crashed ($($fault.Module))" }
        elseif ($fault -and $fault.Module -eq 'nvwgf2umx.dll') { "the NVIDIA graphics driver crashed ($($fault.Module))" }
        elseif ($fault.Code -eq '0xc0000005' -and $fault.Module -and $fault.Module -notin @('victory.exe','xiaohu.exe','xiaohu-native.exe','nxiaohu.exe','unknown') -and $fault.Module -notmatch '^(?:victory|xiaohu|xiaohu)-image-') {
            "access violation in $($fault.Module) ($($fault.Code))"
        }
        elseif ($record -and $record.Code -eq '0x8007000E') { 'ran out of memory (0x8007000E)' }
        elseif ($layer.Code) { "$appName crashed ($($layer.Code))" }
        elseif ($lastPanic -and -not $gpuRemovedText -and $(if ($record) { $record.Code -eq '0xC0000409' } else { -not $Run.Closed })) {
            "an error of our own stopped the program ($($lastPanic.Place)): send this report"
        }
        elseif ($record) { "$appName crashed in $($record.Module) ($($record.Code))" }
        elseif ($gpuRemovedText -match '0x887A0006|DXGI_ERROR_DEVICE_HUNG') { 'GPU device hung / TDR (DXGI_ERROR_DEVICE_HUNG 0x887A0006)' }
        elseif ($gpuRemovedText -match '0x887A0005|DXGI_ERROR_DEVICE_REMOVED') { 'GPU device removed (DXGI_ERROR_DEVICE_REMOVED 0x887A0005)' }
        elseif ($gpuRemovedText -match '0x887A0007|DXGI_ERROR_DEVICE_RESET') { 'GPU device reset (DXGI_ERROR_DEVICE_RESET 0x887A0007)' }
        elseif ($gpuRemovedText -match '0x887A0020|DXGI_ERROR_DRIVER_INTERNAL_ERROR') { 'GPU driver internal error (DXGI_ERROR_DRIVER_INTERNAL_ERROR 0x887A0020)' }
        elseif ($gpuRemovedText) { "host GPU device removed ($gpuRemovedText)" }
        elseif ($Run.Rejected -and $Windows -match 'Windows 10' -and $core -eq $false) { "Windows 10 without Microsoft's newer Direct3D 12 runtime: double-click Get-D3D12.cmd" }
        elseif ($Run.Rejected) { 'Direct3D 12 rejected the required shader model or root signature' }
        elseif ($Run.Closed) { 'closed by the user' }
        elseif ($terminal -match '(?im)^(?:\S+Z\s+ERROR\s|Error:|fatal error:).*0x8007000E' -or $Run.ExitCode -eq '-2147024882') { 'ran out of memory (0x8007000E)' }
        elseif ($infoSuppressed -and $Run.Stage -ge 6 -and $Run.Oom -gt 0) { 'pipeline out of memory (0x8007000E) during run; INFO logging was suppressed (remove VICTORY_LOG=warn for full telemetry)' }
        elseif ($infoSuppressed -and $Run.Stage -ge 6) { 'rendering ran with INFO logging suppressed (remove VICTORY_LOG=warn for FPS, GPU and world telemetry)' }
        elseif ($Run.LowFpsCapWarning) { "absurdly low frame-rate cap in force ($($Run.LowFpsCapWarning); check Settings line and victory-settings.txt)" }
        elseif ($Run.AudioStalled -and -not $Run.AudioFallback) { "Windows default audio device stalled ($(Format-SoundDevice $Run.AudioEndpoint); pick active speakers/headphones in Windows Sound settings)" }
        else { 'not known: send this report' }
    "Verdict:   $verdict"
    foreach ($line in $tail) {
        # The command header contains arbitrary environment values, and title output can contain save/player names.
        $safe = if ($line.StartsWith('# console=') -or $line.StartsWith('# xiaohu=')) { '# launcher settings (see Mode)' }
            elseif ($testerDiagnostics -and ($line.Contains('in effect: switches:') -or $line.Contains('hitch explainer:') -or $line.Contains('CPU topology and placement plan'))) { '<see diagnostic summary>' }
            elseif ($line -match '^(.+?\s(?:INFO|WARN|ERROR|DEBUG|TRACE)\s+title:).*') { "$($Matches[1]) <title text omitted>" }
            else { $line }
        "Tail: $safe"
    }
}

# ---- Structured `in effect:` & fallback line formatters ------------------------------------------------------

function Format-ElapsedShort([int]$Secs) {
    if ($Secs -lt 0) { $Secs = 0 }
    if ($Secs -lt 60) { return "+${Secs}s" }
    $m = [int][math]::Floor($Secs / 60)
    $s = $Secs % 60
    return "+${m}m$($s.ToString('00', $inv))s"
}

function Format-RunModeLine($Run) {
    if ($Run.InEffectMode) {
        $m = $Run.InEffectMode
        $d = $Run.InEffectDisplay
        $parts = @()
        if ($m['console']) {
            $c = $m['console']
            if ($m['launcher_mode'] -and $m['launcher_mode'] -notmatch '^none\b') {
                $c += ", launcher mode $($m['launcher_mode'])"
            }
            $parts += $c
        }
        if ($m['fg']) { $parts += "FG $($m['fg'])" }
        $td = $Run.InEffectTitleDefaults
        $cap = $m['fps_cap']
        if ($cap -match '^title default\b' -and $td -and $td['fps_cap']) { $cap = "$($td['fps_cap']) fps (title default)" }
        if ($cap) { $parts += "cap $cap" }
        $sync = $m['sync_interval']
        if ($sync -match '^title default\b' -and $td -and $td['sync_interval']) { $sync = "$($td['sync_interval']) (title default)" }
        $tear = if ($d -and $d['tearing']) { $d['tearing'] } else { $m['tearing'] }
        if ($sync -or $tear) {
            $st = @()
            if ($sync) { $st += "sync $sync" }
            if ($tear) { $st += "tearing $tear" }
            $parts += ($st -join ', ')
        }
        $win = if ($d -and $d['window']) { $d['window'] } else { $m['window'] }
        $cov = if ($d -and $d['covers_monitor']) { $d['covers_monitor'] } else { '' }
        $cover = if ($d -and $d['cover']) { $d['cover'] } else { '' }
        if ($win) {
            if ($cov -and $cov -ne 'unknown') { $parts += "$win (covers monitor: $cov)" }
            else { $parts += $win }
        }
        if ($cover) { $parts += "cover $cover" }
        if ($parts.Count -gt 0) { return ($parts -join '; ') }
    }
    $mode = Get-ModeText $Run.Header
    if (-not $mode -and $Run.StartupConsole) {
        $con = if ($Run.StartupConsole -eq 'series-s') { 'Series S' } else { 'Series X' }
        $dlssTxt = if ($Run.StartupDlssAvail) { "DLSS $($Run.StartupDlssMode)" } else { 'no DLSS' }
        $fgTxt = if ($Run.StartupFgSummary -and $Run.StartupFgSummary -ne 'off') { "frame gen $($Run.StartupFgSummary)" } else { 'no frame gen' }
        $mode = "$con, $dlssTxt, $fgTxt"
    }
    return $mode
}

function Format-PictureLine($Run) {
    if ($Run.InEffectMode -or $Run.InEffectDisplay) {
        $m = $Run.InEffectMode
        $d = $Run.InEffectDisplay
        $parts = @()
        $outVal = if ($m -and $m['output']) { $m['output'] } else { '' }
        if ($d -and $d['output']) {
            if (-not $outVal) { $outVal = $d['output'] }
            elseif (-not $outVal.StartsWith($d['output'])) { $outVal = "$outVal, screen $($d['output'])" }
        }
        if ($outVal) { $parts += "output $outVal" }
        $renVal = if ($m -and $m['render']) { $m['render'] } else { '' }
        if ($Run.DlssRenderSize -and $renVal -match '^scale\b') { $renVal = "$($Run.DlssRenderSize) ($renVal)" }
        elseif (-not $renVal -and $Run.DlssRenderSize) { $renVal = $Run.DlssRenderSize }
        if ($renVal) { $parts += "render $renVal" }
        if ($m -and $m['upscaler']) { $parts += $m['upscaler'] }
        $hdr = if ($d -and $d['hdr']) { $d['hdr'] } elseif ($m -and $m['hdr']) { $m['hdr'] } else { '' }
        if ($hdr) { $parts += "HDR $hdr" }
        if ($parts.Count -gt 0) { return ($parts -join '; ') }
    }
    $inf = @()
    if ($Run.SwapChainWidth -gt 0 -and $Run.SwapChainHeight -gt 0) {
        $inf += "output $($Run.SwapChainWidth)x$($Run.SwapChainHeight)"
    } elseif ($Run.DlssOutputSize) {
        $inf += "output $($Run.DlssOutputSize)"
    }
    $cleanUp = if ($Run.UpscalerNote) { ($Run.UpscalerNote -replace 'preset "([^"]+)"', 'preset $1') } else { '' }
    if ($Run.DlssRenderSize -and $cleanUp.IndexOf('->') -lt 0) { $inf += "render $($Run.DlssRenderSize)" }
    if ($cleanUp) { $inf += $cleanUp }
    if ($null -ne $Run.HdrActiveLog) { $inf += "HDR $(if ($Run.HdrActiveLog) { 'on' } else { 'off' })" }
    if ($null -ne $Run.SwapChainTearing) { $inf += "tearing $(if ($Run.SwapChainTearing) { 'on' } else { 'off' })" }
    if ($inf.Count -gt 0) { return (($inf -join '; ') + ' (inferred)') }
    return ''
}

function Format-RayTracingLine($Run) {
    if ($Run.InEffectRt) {
        $rt = $Run.InEffectRt
        $parts = @()
        $asked = if ($rt['asked']) { $rt['asked'] } else { 'unknown' }
        $inEff = if ($rt['in_effect']) { $rt['in_effect'] } else { 'unknown' }
        $head = "asked $asked, in effect $inEff"
        if ($rt['why_not']) { $head += " ($($rt['why_not']))" }
        $parts += $head
        if ($rt['rt_shaders']) { $parts += "shaders $($rt['rt_shaders'])" }
        if ($inEff -ne 'yes' -and $Run.InEffectPictureSwitches -and $Run.InEffectPictureSwitches.Count -gt 0) {
            $swList = @()
            foreach ($e in $Run.InEffectPictureSwitches.GetEnumerator()) {
                $val = "$($e.Value)"
                if ($val -notmatch '\(default\)$') {
                    $swList += "$($e.Key)=$val"
                }
            }
            if ($swList.Count -gt 0) {
                $swText = ($swList -join ', ')
                if ($swText.Length -gt 75) {
                    $shortNames = @{
                        'ambient' = 'amb'; 'ambient_air' = 'air'; 'ambient_specular' = 'spec'
                        'ambient_guard' = 'guard'; 'ambient_air_room' = 'room'; 'raymiss_keep' = 'raymiss'
                        'bvh_miss' = 'bvh'; 'bvh_miss_shade' = 'bvh_shade'; 'nan_scrub' = 'nan'
                    }
                    $shortSw = @($Run.InEffectPictureSwitches.GetEnumerator() | Where-Object { "$($_.Value)" -notmatch '\(default\)$' } | ForEach-Object {
                        $v = "$($_.Value)" -replace '\s*\([^)]*\)$', ''
                        $k = if ($shortNames.ContainsKey($_.Key)) { $shortNames[$_.Key] } else { $_.Key }
                        "$k=$v"
                    })
                    $swText = ($shortSw -join ',')
                }
                $parts += "RT-off look: $swText"
            }
        }
        return ($parts -join '; ')
    }
    # Legacy / post/v304 fallback for logs without `in effect: ray_tracing:`
    if ($Run.RtInit -eq 'DXR 1.1 active' -or $Run.RtReplaceHwRt -eq $true) {
        $s = if ($Run.RtReason) { "in effect yes ($($Run.RtReason))" } else { 'in effect yes (DXR 1.1 active)' }
        if ($Run.RtReplaceTotal -gt 0) { $s += "; $($Run.RtReplaceTotal) RT replacement shaders" }
        return "$s (inferred)"
    }
    if ($Run.RtInit -match 'lacks DXR|init failed') {
        return "asked yes, in effect no ($($Run.RtInit)) (inferred)"
    }
    if ($Run.RtReason) {
        $s = $Run.RtReason
        if ($Run.RtReplaceTotal -gt 0) { $s += "; $($Run.RtReplaceTotal) RT shaders in folder" }
        return "$s (inferred)"
    }
    if ($Run.BvhOffLine -or $Run.RtReplaceHwRt -eq $false -or $Run.HwRtSwitch -eq '0') {
        $s = 'in effect no'
        if ($Run.RtReplaceTotal -gt 0) { $s += "; 0 active / $($Run.RtReplaceTotal) RT shaders in folder" }
        return "$s (inferred)"
    }
    if ($Run.DoNotTranslateCount -ge 3) {
        return "in effect no ($($Run.DoNotTranslateCount)x shader does not translate warnings) (inferred)"
    }
    if ($Run.HwRtSwitch -eq '1') {
        return 'asked yes (VICTORY_HW_RT=1), active state not logged (inferred)'
    }
    return ''
}

function Format-ProfileLine($Run) {
    if ($Run.InEffectMemory) {
        $m = $Run.InEffectMemory
        $parts = @()
        if ($Run.Card12Profile) {
            $parts += "12 GB profile: $($Run.Card12Profile)"
        } elseif ($m['card_profile']) {
            $parts += "card $($m['card_profile'])"
        }
        if ($m['ram_16gb']) { $parts += "16 GB RAM $($m['ram_16gb'])" }
        if ($m['card_budget'] -and (-not $Run.Card12Profile -or $Run.Card12Profile -notmatch '\bbudget\b')) {
            $parts += "budget $($m['card_budget'])"
        }
        if ($m['stream_budget']) { $parts += "stream $($m['stream_budget'])" }
        $cm = if ($Run.InEffectCardMapped) { $Run.InEffectCardMapped } elseif ($m['card_mapped']) { $m['card_mapped'] } else { $Run.Bar1Note }
        if ($cm) { $parts += "card-mapped $cm" }
        if ($m['pipeline_cap']) { $parts += "pipeline cap: $($m['pipeline_cap'])" }
        if ($parts.Count -gt 0) { return ($parts -join '; ') }
    }
    $inf = @()
    if ($Run.Card12Profile) { $inf += "12 GB profile: $($Run.Card12Profile)" }
    elseif ($Run.VramTierLog) { $inf += "card $($Run.VramTierLog)" }
    elseif ($Run.Header -match '\bcard12=(on|off)\b') { $inf += "12 GB profile $($Matches[1])" }
    elseif ($Run.Header -match '\bcard8=(on|off)\b') { $inf += "8 GB profile $($Matches[1])" }
    if ($Run.VramBudgetMB -gt 0) { $inf += "budget $($Run.VramBudgetMB) MB" }
    if ($Run.StreamBound) { $inf += "stream_bound=$($Run.StreamBound)" }
    if ($Run.Bar1Note) { $inf += "card-mapped $($Run.Bar1Note)" }
    if ($inf.Count -gt 0) { return (($inf -join '; ') + ' (inferred)') }
    return ''
}

function Format-LatencyLine($Run) {
    $parts = @()
    $inferred = $false
    if ($Run.InEffectLatency) {
        $l = $Run.InEffectLatency
        if ($l['reflex']) {
            $rf = "Reflex $($l['reflex'])"
            if ($l['reflex_fps_limit'] -and $l['reflex_fps_limit'] -ne 'off') { $rf += " (cap $($l['reflex_fps_limit']) fps)" }
            $parts += $rf
        }
    } elseif ($null -ne $Run.ReflexActive) {
        $inferred = $true
        $rStr = if ($Run.ReflexActive) { if ($Run.ReflexBoost) { 'on+boost' } else { 'on' } }
            else { "off$(if ($Run.ReflexCode) { " ($($Run.ReflexCode))" })" }
        $parts += "Reflex $rStr"
    }
    $al2 = if ($Run.AntiLag2Status) { $Run.AntiLag2Status } else { $Run.AntiLag2 }
    if ($al2) {
        $parts += "Anti-Lag 2: $al2"
    }
    if ($parts.Count -eq 0) { return '' }
    $txt = $parts -join '; '
    if ($inferred -and -not $al2) { return "$txt (inferred)" }
    if ($inferred) { return "$txt (Reflex inferred)" }
    return $txt
}

function Format-InputLine($Run) {
    if ($Run.InEffectInput) {
        $i = $Run.InEffectInput
        $parts = @()
        if ($i['pads']) { $parts += "pads $($i['pads'])" }
        if ($i['kbm']) { $parts += "KBM $($i['kbm'])" }
        if ($i['adaptive_triggers']) { $parts += "adaptive triggers $($i['adaptive_triggers'])" }
        if ($parts.Count -gt 0) { return ($parts -join '; ') }
    }
    if ($Run.PromptControls) { return "controls $($Run.PromptControls) (inferred)" }
    return ''
}

function Format-ShadersLine($Run) {
    if ($Run.InEffectShaders -or $Run.InEffectShadersReady) {
        $s = $Run.InEffectShaders
        $sr = $Run.InEffectShadersReady
        $coldRaw = if ($sr -and $sr['cold']) { $sr['cold'] } elseif ($s -and $s['cold']) { $s['cold'] } else { '' }
        $startTxt = if ($coldRaw -in @('yes', 'true')) { 'cold start' } elseif ($coldRaw -in @('no', 'false')) { 'warm start' } else { '' }
        $parts = @()
        if ($startTxt) { $parts += $startTxt }
        $key = if ($s -and $s['key']) { $s['key'] } else { $Run.ShaderKey }
        if ($key) { $parts += "key $key" }
        if ($sr -and ($sr.Contains('cached') -or $sr.Contains('made'))) {
            $c = if ($sr['cached']) { $sr['cached'] } else { '0' }
            $m = if ($sr['made']) { $sr['made'] } else { '0' }
            $sk = if ($sr['skipped'] -and $sr['skipped'] -ne '0') { ", $($sr['skipped']) skipped" } else { '' }
            $parts += "pipelines $c from cache, $m made$sk"
        } elseif ($Run.HasPipeCounts) {
            $parts += "pipelines $($Run.PipesLib) from cache, $($Run.PipesMade) made"
        } elseif ($s -and $s['blobs_at_start'] -and $s['blobs_at_start'] -ne 'unknown') {
            $parts += "$($s['blobs_at_start']) blobs at start"
        }
        if ($parts.Count -gt 0) { return ($parts -join '; ') }
    }
    $inf = @()
    if ($Run.HasPipeCounts) {
        if ($Run.PipesLib -eq 0 -and $Run.PipesMade -gt 0) { $inf += 'cold start' }
        elseif ($Run.PipesLib -gt 0) { $inf += 'warm start' }
    }
    if ($Run.ShaderKey) { $inf += "key $($Run.ShaderKey)" }
    if ($Run.HasPipeCounts) { $inf += "pipelines $($Run.PipesLib) from cache, $($Run.PipesMade) made" }
    elseif ($Run.HasShaderCounts) { $inf += "$($Run.ShadersWarm) warm / $($Run.ShadersCold) cold shaders" }
    if ($inf.Count -gt 0) { return (($inf -join '; ') + ' (inferred)') }
    return ''
}

function Format-ModsLine($Run) {
    if ($Run.InEffectMods) {
        $m = $Run.InEffectMods
        $parts = @()
        if ($m['no_mods']) { $parts += "XIAOHU_NO_MODS=$($m['no_mods'])" }
        if ($m['loaded']) { $parts += "loaded $($m['loaded'])" }
        if ($Run.ModsFailed -and $Run.ModsFailed.Count -gt 0) {
            $fItems = @($Run.ModsFailed | ForEach-Object { "$($_.File) error $($_.Code)" })
            $parts += "$($Run.ModsFailed.Count) failed ($($fItems -join ', '))"
        }
        if ($m['mfg_unlocker']) { $parts += "mfg=$($m['mfg_unlocker'])" }
        if ($m['winmm_proxy']) { $parts += "winmm=$($m['winmm_proxy'])" }
        if ($parts.Count -gt 0) { return ($parts -join '; ') }
    }
    if ($Run.ModsOff -or $Run.Header -match '\bXIAOHU_NO_MODS=1\b') {
        return 'off (XIAOHU_NO_MODS=1)'
    }
    if (($Run.ModsLoaded -and $Run.ModsLoaded.Count -gt 0) -or ($Run.ModsFailed -and $Run.ModsFailed.Count -gt 0)) {
        $mp = @()
        if ($Run.ModsLoaded.Count -gt 0) {
            $mp += "$($Run.ModsLoaded.Count) loaded ($($Run.ModsLoaded -join ', '))"
        } else {
            $mp += '0 loaded'
        }
        if ($Run.ModsFailed.Count -gt 0) {
            $fItems = @($Run.ModsFailed | ForEach-Object { "$($_.File) error $($_.Code)" })
            $mp += "$($Run.ModsFailed.Count) failed ($($fItems -join ', '))"
        }
        return ($mp -join '; ')
    }
    if ($Run.LoadedModNames.Count -gt 0) {
        return "loaded $($Run.LoadedModNames.Count) ($($Run.LoadedModNames -join ', ')) (inferred)"
    }
    return 'none'
}

function Format-CpuFastLine($Run) {
    if ($Run.InEffectCpuFast) { return $Run.InEffectCpuFast }
    return ''
}

function Format-WeatherLine($Run) {
    if ($Run.InEffectWeather -and $Run.InEffectWeather -ne 'game (default)') { return $Run.InEffectWeather }
    return ''
}

# Public report vocabulary. Copied logs can contain personal text even in key names.
$reportSafeSwitchValue = '^(?:0|off|false|no|none|1|true|yes|on|auto|2|rt|rays|card|new|wide|safe(?:,(?:here|\d{1,2}/\d{1,2}))*|fast|hybrid|title|free|legacy|pcore-first|soft|wide|halves|all|quality|balanced|performance|normal|pool|card|replaced|translated|old|new|shadows|main|objects|batches|0x7c3f7b63|(?:rest|hold|gear|detail|unseen|tight)(?:,(?:rest|hold|gear|detail|unseen|tight)){0,5})$'
# Of these a small number or a version is told too: how many, or which FSR.
$reportNumberSwitches = 'XIAOHU_RT_MAX_BATCH', 'XIAOHU_FSR_VERSION', 'XIAOHU_FSR_FG_VERSION'
$reportSwitchNames = 'VICTORY_ADAPTER VICTORY_DLSS VICTORY_DLSS_MODE VICTORY_FLICKER_TRACE VICTORY_FPS_CAP
VICTORY_FRAMEGEN VICTORY_FRAMEGEN_X VICTORY_FRAME_INTERVAL_MS VICTORY_FRAME_INTERVAL_US
VICTORY_FRAME_RATE VICTORY_FSR_FRAMEGEN VICTORY_GAME_DIR VICTORY_HOME VICTORY_HW_RT VICTORY_LOG
VICTORY_LOG_FILE VICTORY_MENU_ARGS VICTORY_MENU_DLSS VICTORY_MENU_FPS VICTORY_MENU_FRAMEGEN
VICTORY_MENU_PLAY VICTORY_MENU_RES VICTORY_MESH_REST VICTORY_PC_FSR VICTORY_READ_BOUNCE
VICTORY_REFLEX VICTORY_REPORT_DETAILS VICTORY_STREAMLINE_DIR VICTORY_TEARING VICTORY_TEST_VENDOR
VICTORY_UPSCALER VICTORY_VFG_X VICTORY_VSYNC XIAOHU_ADAPTER XIAOHU_AMDNR XIAOHU_AMD_BVH_FENCES
XIAOHU_AMD_COHERENT_VIEWS XIAOHU_AMD_COMPARE_SPLIT XIAOHU_AMD_COMPILER_GUARD XIAOHU_STREET_PEOPLE XIAOHU_STREET_TRAFFIC XIAOHU_STREETS_IN_MISSIONS XIAOHU_STREETS_SWAP XIAOHU_BODY_DETAIL
XIAOHU_ALIAS_HEAP_MAX_MB XIAOHU_AMD_WAVE32_BALLOTS XIAOHU_CONSTANTS_ANY_ROW XIAOHU_COUNT_DOUBLE_SUMS XIAOHU_DLSS_MIN_PHASES XIAOHU_INDIRECT_MISSING_GUARD XIAOHU_REPLACE_RIGID_PLANTS XIAOHU_REPLACE_GROUND_PLANTS XIAOHU_REPLACE_BONED_THINGS
XIAOHU_RESET_GUARD XIAOHU_RT_SMALL_HEAPS XIAOHU_SDL_TRIGGER_RUMBLE XIAOHU_TALL_FOV XIAOHU_EVEN_PACING XIAOHU_SL_UI
XIAOHU_SMALL_CARD_ROOM XIAOHU_CARD_ROOM XIAOHU_CARD_COUNT_ONCE XIAOHU_LAZY_DEPTH_TWINS XIAOHU_SMALL_COPY_PACK XIAOHU_NGX_PRIORITY XIAOHU_POOL_LET_GO XIAOHU_FG_COME_BACK
XIAOHU_STREAM_ELASTIC XIAOHU_RAM16_FG XIAOHU_UPLOAD_HEAP_HOLD XIAOHU_FG_EVEN_BACK_SOON XIAOHU_CPU_TIMES_LIGHT XIAOHU_LEAN_RECORDER XIAOHU_RECORDER_FAST
XIAOHU_DEDUP_READABLE XIAOHU_SKIP_TITLE_CLWB XIAOHU_FEED_LANE_NEAR XIAOHU_FEED_RECORD_AHEAD XIAOHU_KEYS_ON_INPUT XIAOHU_HEAP_ROOM_WAKES XIAOHU_GIVE_UP_LISTS XIAOHU_LEAN_POOL_VOLUMES
XIAOHU_COPY_READ_BARRIERS XIAOHU_OWN_THREADS XIAOHU_UNLOCK_LIST_WAIT XIAOHU_DSTORAGE_DIRECT XIAOHU_DROP_UNBUILT_RT XIAOHU_PSO_FIRST_BIND_LOCK XIAOHU_REPLACE_ROAD_GRAD
XIAOHU_AMD_GLASS_PREPASS XIAOHU_AMD_HEAP_FIRST_LANE XIAOHU_AMD_HEAP_INDEX_SPLIT
XIAOHU_AMD_JOIN_EDGES XIAOHU_AMD_LEAVE_OUT XIAOHU_AMD_LOOP_EXIT XIAOHU_AMD_NO_LIVE_QUADS
XIAOHU_AMD_SAMPLER_GUARD XIAOHU_AMD_TRY XIAOHU_AMD_WAVE32_FALLBACK XIAOHU_AMD_WAVE32_LANE_MASK
XIAOHU_REPLACE_LEAVE_LONGER XIAOHU_RADEON_FAST XIAOHU_AMD_FAST_FLOAT XIAOHU_AMD_PLACE_VALUES XIAOHU_MESH_OUTPUTS_ONCE XIAOHU_AMD_ALLOC_CAP XIAOHU_AMD_LANE_INDEX XIAOHU_AMD_TAILS XIAOHU_AMD_NEST_JOINS XIAOHU_AMD_4K_TWO_PLANE XIAOHU_RT_STAYS_MAPPED XIAOHU_AMD_WHOLE_WAVES XIAOHU_PIPELINE_CARD_CAP XIAOHU_RADEON_TEST XIAOHU_RADEON_TRIES XIAOHU_RT_TOP_UPDATE XIAOHU_RT_GATHER_BARRIER XIAOHU_RETIRE_HOLD XIAOHU_SHADER_FP_CLASS
XIAOHU_AMD_WORKER_CAP XIAOHU_CORES XIAOHU_HYBRID_POOLS XIAOHU_HYBRID_POOL_ROOM XIAOHU_HYBRID_ANY_PROCESSOR XIAOHU_ANY_PROCESSOR_WRAP XIAOHU_KEEP_LIGHT_PRIORITY XIAOHU_KEEP_ONE_SHOT_YIELD XIAOHU_MAP_LOCK_CEILING XIAOHU_FEW_CORES_COMPILERS XIAOHU_FEW_CORES_QUIET XIAOHU_FEW_CORES_RECORDERS XIAOHU_FEW_CORES_READERS XIAOHU_FEW_CORES_BURSTS XIAOHU_DSTORAGE_LOAD_PRIORITY XIAOHU_CONSOLE_QUICK_EDIT XIAOHU_HYBRID_PIN_ROOM XIAOHU_KEEP_PRIORITY_BOOST XIAOHU_ALIAS_SHARE XIAOHU_KEPT_TRIM_BOUND XIAOHU_PRESSURE_STEP_TIME XIAOHU_LOCK_CEILING
XIAOHU_AMD_SCALAR_CLAMP XIAOHU_AMD_RQ_LANE_GUARD XIAOHU_AMD_GUARD_WAITS XIAOHU_COMPILE_JOURNAL XIAOHU_AMD_WHOLE_TILES XIAOHU_REPLACE_LEAVE_SLOW XIAOHU_SKIP_ZEROS XIAOHU_PIECES_CHUNK_KB XIAOHU_AMD_CAP_LAUNCHER XIAOHU_RT_MAX_BATCH XIAOHU_HEAP_PASS_PRERESOLVE XIAOHU_TEX_OBJ_AHEAD XIAOHU_BARRIER_KEEP_INDIRECT_READS XIAOHU_INDIRECT_SEPARATE_COUNT XIAOHU_GEOMETRY_WHOLE XIAOHU_REPLACE_LOOP_BOUNDS XIAOHU_FOLIAGE_SHORT_WIND XIAOHU_PASSES_AHEAD XIAOHU_FIRST_START XIAOHU_FSR_FG_VERSION XIAOHU_FSR_VERSION XIAOHU_REPLACE_SHORT_CHAIN XIAOHU_GROUP_VOTE XIAOHU_REPLACE_PAIR_HALVES XIAOHU_PAIR_PACK XIAOHU_REPLACE_PAIR_FOLIAGE XIAOHU_COMPILE_ROOM XIAOHU_PIPELINE_WAIT_MOST_S XIAOHU_TROPHIES XIAOHU_TROPHY_NOTICE XIAOHU_TROPHY_PLACE XIAOHU_TROPHY_SAMPLE XIAOHU_TROPHY_SIZE XIAOHU_TROPHY_VOLUME XIAOHU_PIECES_LONGEST
XIAOHU_PHONE_PHOTOS XIAOHU_CAMERA_SUITE XIAOHU_UPLOAD_HEAP_AHEAD XIAOHU_REPLACE_AMD_SET XIAOHU_CACHE_DIR XIAOHU_CARD_TIMES XIAOHU_DIAG_DRAWPAIRS XIAOHU_DIAG_FENCE
XIAOHU_CLEAR_BARS_ONLY XIAOHU_SECOND_QUEUE XIAOHU_SECOND_QUEUE_SMALL XIAOHU_SECOND_QUEUE_BY_PROCESSOR XIAOHU_BARRIER_NO_ACCESS_FULL XIAOHU_LINEAR_SHADOW_ATLAS XIAOHU_BUILDS_BESIDE XIAOHU_FG_BESIDE XIAOHU_FG_EVEN_AHEAD XIAOHU_FG_HOLD XIAOHU_HOLD_RULE XIAOHU_LIMIT_AT_TICK XIAOHU_LET_GO_JOINED XIAOHU_LIST_WORDS XIAOHU_MESH_FLAT XIAOHU_USER_TABLE_HOT XIAOHU_SHIFT_WORDS XIAOHU_QUEUE_BESIDE XIAOHU_GI_FILL_FAST XIAOHU_GI_FILL_SKIP XIAOHU_TWIN_ONE_PLANE XIAOHU_DEPTH_UPSCALE_LAZY XIAOHU_DEPTH_COPY_LISTS XIAOHU_DEPTH_COPY_DIRECT XIAOHU_BRAIN XIAOHU_BRAIN_PARTS XIAOHU_BRAIN_NEURAL XIAOHU_TICK_TRACE XIAOHU_SKIP_HIDDEN XIAOHU_FRESH_AUTOSAVE XIAOHU_FRESH_AUTOSAVE_MINUTES XIAOHU_FRESH_AUTOSAVE_AT_START XIAOHU_UNSEEN_WHERE XIAOHU_UNSEEN_CHECK XIAOHU_TIGHT_WHERE XIAOHU_TIGHT_CHECK XIAOHU_CONSOLE_PACE XIAOHU_SAVED_PLACE XIAOHU_FAST_DETAIL XIAOHU_LOAD_GOVERNOR XIAOHU_PRESET_KEY XIAOHU_ROAD_AHEAD XIAOHU_FUSE_GROUPS XIAOHU_REPLACE_CANDIDATES XIAOHU_AMBIENT_ROOM_NEAR XIAOHU_FG_AUTO XIAOHU_FG_ROOM XIAOHU_FG_EVEN_ALL XIAOHU_FG_EVEN_KEEP XIAOHU_FG_EVEN_MVFG XIAOHU_FG_EVEN_MISSED XIAOHU_FG_EVEN_FOLLOW XIAOHU_FG_EVEN_SHOW XIAOHU_FG_EVEN_SHOW_MULTI XIAOHU_FG_EVEN_SHOW_QUICK XIAOHU_FG_EVEN_SHOW_VSYNC XIAOHU_GI_FRESH XIAOHU_GI_HOLD XIAOHU_COLOR_FILTER XIAOHU_HAIR_TABLE_SNAPSHOT XIAOHU_HAIR_TABLE_CHECK XIAOHU_REFL_RAYS_HIGH XIAOHU_BUS_BESIDE XIAOHU_EMPTY_INTERFACE XIAOHU_FILL_WAITS XIAOHU_LANES XIAOHU_LANE_GUARD XIAOHU_LONG_FIRST XIAOHU_SHADER_REPLACE_MATCH XIAOHU_TUNE
XIAOHU_DIAG_HLE_CALLS XIAOHU_DIAG_MAINWAKE XIAOHU_DIAG_P1_OPS XIAOHU_DIAG_PAGING
XIAOHU_VIS_AUDIT XIAOHU_DIAG_PSO_FIRST XIAOHU_DIAG_THINQUEUE XIAOHU_DIAG_TOPOLOGY XIAOHU_FPS_CAP
XIAOHU_FRAME_GENERATION XIAOHU_FRAME_INTERVAL_MS XIAOHU_FRAME_INTERVAL_US XIAOHU_FRAME_RATE
XIAOHU_FRAME_RATE_BY_SCREEN VICTORY_FRAME_RATE_BY_SCREEN
XIAOHU_FEW_CORES_FIRST XIAOHU_FEW_CORES_DRIVER XIAOHU_FEW_CORES_WAITS XIAOHU_FEW_CORES_LOCKS XIAOHU_FEW_CORES_THREADS XIAOHU_D3D_BG_WATCH
XIAOHU_HITCH_EXPLAIN XIAOHU_HOME XIAOHU_HW_RT XIAOHU_HYBRID_JOB_ROOM XIAOHU_INTEL_CMD_SIG_UNLOCK XIAOHU_INTEL_COPY_GUARD
XIAOHU_BACKGROUND_BUDGET XIAOHU_MOVED_OUT
XIAOHU_INTEL_IGC_LOCK XIAOHU_INTEL_MAX_CS_DXIL_KB XIAOHU_INTEL_MESH_REST
XIAOHU_FEW_CORES XIAOHU_TITLE_ENDS XIAOHU_TITLE_LOOKS XIAOHU_TEXTURES_FOR_SCREEN XIAOHU_SHARP_SHADOWS XIAOHU_REFLECTED XIAOHU_REFLEX_FEED XIAOHU_REFLEX_FEED_STAYS XIAOHU_WORLD_ON_TIME XIAOHU_RAY_SCENE_REST XIAOHU_QUEUE_TURN XIAOHU_AIM_RANGE XIAOHU_UPSCALE_SANITIZE XIAOHU_TEX_LEND XIAOHU_TEX_WORKER_ROOM XIAOHU_BORDERLESS_FOLLOW XIAOHU_BORDERLESS_FOLLOW_CORNER XIAOHU_RELAY_FETCH_TRIM XIAOHU_IDLE_RELEASE_APART XIAOHU_RELEASE_OVERFLOW_APART XIAOHU_PLACED_FREE_UNLOCKED XIAOHU_WC_HEAP_APART XIAOHU_PAGER_COMMIT_APART XIAOHU_CARD_CLOCK_LEAN XIAOHU_TEARING_REFUSALS XIAOHU_SESSION_END XIAOHU_MINIMISED_FPS XIAOHU_LOADING_FPS XIAOHU_FULL_POOL_GUARD XIAOHU_PHONE_LIGHT XIAOHU_HANDBRAKE_PROMPTS XIAOHU_COVER_FOLLOW XIAOHU_CLIP_REAL_PIXELS XIAOHU_SL_SAME_CARD XIAOHU_DLSS_NR XIAOHU_DLSS_NR_SCALE XIAOHU_POOL_GO_FIRST XIAOHU_NO_WORLD_FPS
XIAOHU_INTEL_NO_BACKGROUND_WORK XIAOHU_INTEL_SINGLE_SUBMIT XIAOHU_LOG XIAOHU_LOG_FILE
XIAOHU_MENU_ARGS XIAOHU_NO_MODS XIAOHU_PERFORMANCE_PRESET XIAOHU_REFLEX XIAOHU_REPORT_DIAGNOSTICS XIAOHU_TEARING XIAOHU_POOL_MAKE_APART XIAOHU_OWNED_UPLOAD_SLOTS
XIAOHU_TEST_VENDOR XIAOHU_UPSCALER XIAOHU_VIEW_MENU XIAOHU_VSYNC XIAOHU_WEAK_CPU' -split '\s+'
$reportSettingNames = 'aniso_16 display_mode dlss_nr dlss_rr_shadows draw_scale film_grain frame_warp lens_flares load_tip
even_frames steady_shadows indoor_light radeon_fast radeon_test color_filter reflection_rays room_light screen_textures sharp_shadows
graphics_preset fg_by_load fg_room adaptive_frame neural_forecast skip_hidden phone_photos camera_suite tune_pc steady_fps fast_detail road_ahead console_pace fresh_autosave saved_place
performance_preset reflection_calm screen_gradient shadow_sharpness skip_intro upscaler_stabilise view_menu vignette
alpha_transmission antilag2 async_compute_enabled bvh_quality damage_models_enabled decal_quality
decoration_texture_shift deepsurface_quality desired_fps directional_screen_space_shadow_quality
directional_shadow_quality dlss_preset ds5_icons ds5_triggers exposure first_person fps_pill
frame_generation frame_generator frame_rate fur_display_quality gamma global_illumination_quality
graphics_quality_preset grass_lod hair_gpu_memory_budget hair_simulation_quality hdr
hdr_paper_white hdr_peak imposter_quality language lens_flares_screen_res_div_exponent
lighting_quality local_shadow_quality map_msaa mfg_unlocker mirror_quality mnk_mode mnk_preset
motion_blur motion_blur_limit motion_blur_scale nvapi_cvv object_detail_distance particle_quality
people_props_texture_limit people_texture_limit perf_panel pom_quality ray_tracing
reflection_quality reflex resolution rt_directional_shadows rt_dynamic_shadows rt_local_shadows
rt_lod_light_shadows scaling_mode shadow_alpha_shadow_quality shadow_alpha_tinted_shadows
shadow_grass_shadows shadow_long_shadows shadow_particle_shadows shadow_soft_shadows
sharpen_intensity small_cull_threshold ssro_sample_count subsurface_scatter_quality sync_interval
taa tessellation texture_detail texture_distance_all texture_distance_buildings
texture_distance_distant texture_distance_far_1 texture_distance_far_2 texture_distance_far_3
texture_distance_far_4 texture_distance_hd_models texture_distance_high_mat
texture_distance_lone_hd texture_distance_low_mat texture_distance_medium_mat
texture_distance_objects texture_level_bias texture_quality texture_streaming_quality
texture_upgrades_a_frame timecycle_quality transfer_queues_enabled tree_quality
tree_tessellation_enabled upscaler upscaler_mode upscaler_sharpening vehicle_hd_count
vehicle_lod_bias vehicle_texture_limit volumetrics_lighting_quality volumetrics_quality
volumetrics_raymarch_resolution_unclamped vrs_enabled vsync water_lighting_quality water_quality
water_reflection_res_x water_reflection_res_y water_reflection_ssr water_simulation_quality
water_surface_wave_sim_quality water_tessellation_quality weapon_texture_limit weather
world_height_shadow_quality' -split '\s+'

function Format-RunSwitchesLine($Run) {
    $parts = @()
    $switches = Get-HeaderSwitches $Run.InEffectSwitches -MaskQuoted
    if ($testerDiagnostics) {
        $header = Get-HeaderSwitches $Run.Header -MaskQuoted
        foreach ($key in $header.Keys) {
            if (-not $switches.Contains($key)) { $switches[$key] = $header[$key] }
        }
    }
    $unknown = 0
    $enabled = foreach ($key in ($switches.Keys | Sort-Object)) {
        if ($key -cnotin $reportSwitchNames) { $unknown++; continue }
        $value = $switches[$key]
        if ($testerDiagnostics -and $value -in '0','off','false','no','none','') { continue }
        $isNumber = $key -cin $reportNumberSwitches -and $value -match '^[0-9]{1,2}(?:[.][0-9]{1,2}){0,2}$'
        if (-not $isNumber -and $value -notmatch $reportSafeSwitchValue) {
            $value = '<set>'
        }
        "$key=$value"
    }
    if ($enabled) { $parts += $enabled -join ' ' }
    if ($unknown) { $parts += "unlisted switches: $unknown" }
    if ($Run.InEffectUnknownSettings.Count) {
        $parts += "unknown settings.ini keys: $($Run.InEffectUnknownSettings.Count)"
    } elseif ($Run.InferredUnknownSettings.Count) {
        $parts += "unknown settings.ini keys: $($Run.InferredUnknownSettings.Count) (inferred)"
    }
    return $parts -join '; '
}

function Format-ChangedValue($Key, $Value) {
    if ($Key -cin 'ray_tracing','hdr','async_compute_enabled','transfer_queues_enabled' -and
        $Value -cin 'on','off','true','false','0','1') { return $Value }
    if ($Key -ceq 'sync_interval' -and $Value -cin '0','1','2','3','4') { return $Value }
    return '<redacted>'
}

function Format-ChangedLine($Run) {
    if (-not $Run.ChangedSettings -or $Run.ChangedSettings.Count -eq 0) { return '' }
    $items = @()
    $maxShow = 4
    $count = $Run.ChangedSettings.Count
    for ($idx = 0; $idx -lt [math]::Min($count, $maxShow); $idx++) {
        $c = $Run.ChangedSettings[$idx]
        if ($c.Key -cnotin $reportSettingNames) { $items += '<unlisted setting>'; continue }
        $tStr = Format-ElapsedShort ([int]$c.Secs)
        $chg = "$tStr $($c.Key) $(Format-ChangedValue $c.Key $c.Was)->$(Format-ChangedValue $c.Key $c.Now)"
        if ($c.When -eq 'next_restart') { $chg += ' (restart)' }
        elseif ($c.Source -cin 'F1 menu','Alt+Enter') { $chg += " ($($c.Source))" }
        elseif ($c.Source) { $chg += ' (<redacted>)' }
        $items += $chg
    }
    if ($count -gt $maxShow) { $items += "+$($count - $maxShow) more" }
    return ($items -join '; ')
}

function Format-TitleLine($Run) {
    if ($Run.InEffectTitle) {
        $t = $Run.InEffectTitle
        $parts = @()
        if ($t['build'] -and $t['build'] -ne 'unknown') { $parts += "build $($t['build'])" }
        if ($t['hash'] -and $t['hash'] -ne 'unknown') { $parts += "image $($t['hash'])" }
        if ($t['title_id'] -and $t['title_id'] -ne 'unknown') { $parts += "id $($t['title_id'])" }
        if ($parts.Count -gt 0) { return ($parts -join ', ') }
    }
    if ($Run.InferredTitleHash) { return "image $($Run.InferredTitleHash) (inferred)" }
    return ''
}

# A sound device by its kind: its name can be the player's ("Sam's AirPods").
function Format-SoundDevice([string]$Name) {
    if (-not $Name) { return 'unknown' }
    if ($Name -match '(?i)virtual|vb-audio|voicemeeter|steam streaming|sonar') { return 'a virtual sound device' }
    if ($Name -match '(?i)^(speakers|headphones|headset)\b') { return $Matches[1].ToLowerInvariant() }
    if ($Name -match '(?i)nvidia high definition|amd high definition|hdmi|displayport') { return 'the sound of a screen' }
    return 'a sound device'
}

# The part of a graphics driver's text we know: it can name a program or its window.
function Format-DriverText([string]$Text) {
    $known = @([regex]::Matches($Text, '(?:Reset|Resetting|Restarting) TDR occurred on GPUID:[0-9a-fA-F]{1,8}|Error occurred on GPUID: ?[0-9a-fA-F]{1,8}|Graphics (?:SM |FECS |GPC )?(?:Warp |Global )?Exception(?: on)?(?: \(GPC \d+, TPC \d+(?:, SM \d+)?\))?(?:: (?:ESR 0x[0-9a-fA-F]+=0x[0-9a-fA-F]+|[A-Z][A-Za-z]+(?: [A-Z][A-Za-z]+){0,4}))?|CMDre(?: [0-9a-fA-F]{8}){1,6}|^(?:nvlddmkm|amdwddmg|amdkmdag|igdkmd\w{0,12})$') | ForEach-Object { $_.Value })
    if ($known.Count) { return $known -join '; ' }
    return '<text of the driver left out>'
}

function Format-CommitSize([int64]$MB) {
    if ($MB -ge 1024) { return (([double]$MB / 1024.0).ToString('0.0', $inv) + ' GB') }
    return "$MB MB"
}

# Privacy: bare process name only (no paths, no drive letters, no .exe suffix, no control characters).
function Sanitize-CommitProcessName([string]$Raw) {
    $n = "$Raw".Trim()
    if (-not $n) { return '' }
    if ($n -match '[\\/]') { $n = ($n -split '[\\/]')[-1].Trim() }
    $n = $n -replace '(?i)\.exe$', ''
    $n = ($n -replace '[\x00-\x1f\x7f-\x9f\\/:*?"<>|]', '').Trim()
    if (-not $n -or $n -match '^[A-Za-z]:') { return '' }
    if ($n.Length -gt 48) { $n = $n.Substring(0, 48) }
    return $n
}

# Current Windows system-wide commit state in MB (never throws; returns $null on failure).
function Get-SystemCommitState {
    try {
        $os = Get-CimInstance Win32_OperatingSystem -OperationTimeoutSec 3 -ErrorAction Stop
        if ($os -and $os.TotalVirtualMemorySize -gt 0) {
            $ramMB = [int64]([math]::Floor([double]$os.TotalVisibleMemorySize / 1024.0))
            $totMB = [int64]([math]::Floor([double]$os.TotalVirtualMemorySize / 1024.0))
            $freeMB = [int64]([math]::Floor([double]$os.FreeVirtualMemory / 1024.0))
            $usedMB = [math]::Max([int64]0, $totMB - $freeMB)
            return @{ RamMB = $ramMB; TotalCommitMB = $totMB; FreeCommitMB = $freeMB; UsedCommitMB = $usedMB }
        }
    } catch { }
    return $null
}

# Groups live processes by sanitized process name and returns the top commit-memory consumers (process names only).
function Get-TopCommitProcesses([int]$Top = 5, [int64]$MinMB = 100, [object[]]$Source = $null) {
    $procs = if ($null -ne $Source) { $Source } else {
        try { @(Get-Process -ErrorAction SilentlyContinue) } catch { @() }
    }
    $byName = @{}
    foreach ($p in $procs) {
        if ($null -eq $p) { continue }
        $rawName = if ($p.PSObject.Properties['ProcessName']) { "$($p.ProcessName)" } elseif ($p.PSObject.Properties['Name']) { "$($p.Name)" } else { '' }
        $name = Sanitize-CommitProcessName $rawName
        if (-not $name) { continue }
        $bytes = [int64]0
        try {
            if ($p.PSObject.Properties['CommitBytes'] -and $null -ne $p.CommitBytes) { $bytes = [int64]$p.CommitBytes }
            elseif ($p.PSObject.Properties['PrivateMemorySize64'] -and [int64]$p.PrivateMemorySize64 -gt 0) { $bytes = [int64]$p.PrivateMemorySize64 }
            elseif ($p.PSObject.Properties['PagedMemorySize64'] -and [int64]$p.PagedMemorySize64 -gt 0) { $bytes = [int64]$p.PagedMemorySize64 }
        } catch { continue }
        if ($bytes -le 0) { continue }
        $key = $name.ToLowerInvariant()
        if ($byName.ContainsKey($key)) {
            $byName[$key].Bytes += $bytes
            $byName[$key].Count++
        } else {
            $byName[$key] = [pscustomobject]@{ Name = $name; Bytes = $bytes; Count = 1 }
        }
    }
    $ranked = @($byName.Values |
        ForEach-Object { [pscustomobject]@{ Name = $_.Name; CommitMB = [int64][math]::Round([double]$_.Bytes / 1MB); Count = $_.Count } } |
        Where-Object { $_.CommitMB -ge $MinMB } |
        Sort-Object @{ Expression = { $_.CommitMB }; Descending = $true }, @{ Expression = { $_.Name }; Ascending = $true } |
        Select-Object -First $Top)
    return $ranked
}

# Parses Windows System log Resource-Exhaustion-Detector Event 2004 XML into bare process names and commit sizes.
function Read-ResourceExhaustionEvent([xml]$Xml) {
    if ($null -eq $Xml) { return '' }
    try {
        $data = @{}
        foreach ($field in $Xml.SelectNodes("/*[local-name()='Event']//*[local-name()='Data']")) {
            $k = $field.GetAttribute('Name')
            if ($k) { $data[$k] = $field.InnerText }
        }
        $entries = @()
        for ($i = 1; $i -le 6; $i++) {
            $rawName = $data["Process_${i}_Name"]
            $rawBytes = $data["Process_${i}_CommitCharge"]
            if (-not $rawName -or $rawBytes -notmatch '^\d+$') { continue }
            $name = Sanitize-CommitProcessName $rawName
            $mb = [int64][math]::Round(([double]$rawBytes) / 1MB)
            if ($name -and $mb -ge 100) {
                $entries += [pscustomobject]@{ Name = $name; CommitMB = $mb }
            }
        }
        if ($entries.Count -eq 0) { return '' }
        $top = @($entries | Sort-Object CommitMB -Descending | Select-Object -First 3 | ForEach-Object { "$($_.Name) $(Format-CommitSize $_.CommitMB)" })
        return ($top -join ', ')
    } catch { return '' }
}

function Find-ResourceExhaustionSummary($From, $To) {
    if (-not $From -or -not $To) { return '' }
    try {
        $ev = @(Get-WinEvent -FilterHashtable @{
            LogName = 'System'
            ProviderName = 'Microsoft-Windows-Resource-Exhaustion-Detector'
            Id = 2004
            StartTime = $From
            EndTime = $To
        } -MaxEvents 5 -ErrorAction Stop)
        if ($ev.Count -eq 0) { return '' }
        $latest = $ev | Sort-Object TimeCreated -Descending | Select-Object -First 1
        $parsed = Read-ResourceExhaustionEvent ([xml]$latest.ToXml())
        if ($parsed) { return "$parsed (at $($latest.TimeCreated.ToString('HH:mm:ss', $inv)))" }
    } catch { }
    return ''
}

# True when Windows commit headroom is low right now, a <=20 GB RAM PC has a low commit limit (<36 GB),
# the run log reported low commit headroom / OOM, or Windows logged Resource-Exhaustion-Detector event 2004.
function Test-CommitPressure($CommitState, $Run, [string]$Event2004 = '') {
    if ($Event2004) { return $true }
    if ($Run -and ($Run.CommitLow -or $Run.Oom -gt 0)) { return $true }
    if ($CommitState -and [int64]$CommitState.TotalCommitMB -gt 0) {
        if ([int64]$CommitState.FreeCommitMB -lt 8192) { return $true }
        if ([int64]$CommitState.RamMB -gt 0 -and [int64]$CommitState.RamMB -le 20480 -and [int64]$CommitState.TotalCommitMB -lt 36864) { return $true }
    }
    return $false
}

function Format-CommitPressureLine($CommitState, $Run, [object[]]$TopProcs, [string]$Event2004 = '') {
    if (-not (Test-CommitPressure $CommitState $Run $Event2004)) { return '' }
    $parts = New-Object System.Collections.Generic.List[string]
    if ($Run -and $Run.CommitLow) { $parts.Add('low headroom during run') }
    if ($CommitState -and [int64]$CommitState.TotalCommitMB -gt 0) {
        $parts.Add("$(Format-CommitSize $CommitState.UsedCommitMB)/$(Format-CommitSize $CommitState.TotalCommitMB) used ($(Format-CommitSize $CommitState.FreeCommitMB) free)")
    }
    if ($TopProcs -and $TopProcs.Count -gt 0) {
        $names = @($TopProcs | ForEach-Object { "$($_.Name) $(Format-CommitSize $_.CommitMB)" })
        $parts.Add("largest now: $($names -join ', ')")
    }
    if ($Event2004) {
        $parts.Add("Windows event 2004: $Event2004")
    }
    if ($parts.Count -eq 0) { return '' }
    return ($parts -join '; ')
}

function Format-FolderLine($FolderFlags, $ProgFree, $CacheFree) {
    $parts = @()
    if ($FolderFlags) {
        $flagged = @()
        if ($FolderFlags.ProgramFiles) { $flagged += 'Program Files' }
        if ($FolderFlags.OneDrive) { $flagged += 'OneDrive' }
        if ($FolderFlags.Desktop) { $flagged += 'Desktop' }
        if ($FolderFlags.Network) { $flagged += 'network' }
        if ($flagged.Count -gt 0) { $parts += "protected/synced yes ($($flagged -join ', '))" }
        else { $parts += 'protected/synced no' }
    }
    if ($ProgFree -and $CacheFree) {
        if ($ProgFree.Drive -eq $CacheFree.Drive) {
            $parts += "free $($ProgFree.Drive) $($ProgFree.FreeGB.ToString('0.#', $inv)) GB (program & cache)"
        } else {
            $parts += "free $($ProgFree.Drive) $($ProgFree.FreeGB.ToString('0.#', $inv)) GB (program), $($CacheFree.Drive) $($CacheFree.FreeGB.ToString('0.#', $inv)) GB (cache)"
        }
    } elseif ($ProgFree) {
        $parts += "free $($ProgFree.Drive) $($ProgFree.FreeGB.ToString('0.#', $inv)) GB (program)"
    } elseif ($CacheFree) {
        $parts += "free $($CacheFree.Drive) $($CacheFree.FreeGB.ToString('0.#', $inv)) GB (cache)"
    }
    return ($parts -join '; ')
}

function Get-VerdictHints($Run, $FolderFlags, [string[]]$Overlays, $ProgFree, $CacheFree) {
    $hints = New-Object System.Collections.Generic.List[string]
    if ($Run) {
        $unk = if ($Run.InEffectUnknownSettings.Count -gt 0) { @($Run.InEffectUnknownSettings) } elseif ($Run.InferredUnknownSettings.Count -gt 0) { @($Run.InferredUnknownSettings) } else { @() }
        if ($unk.Count -gt 0) {
            $hints.Add("unknown settings.ini keys ignored: $($unk.Count)")
        }
        $rtAskedButOff = $false
        $rtOff = $false
        $rtWhy = ''
        if ($Run.InEffectRt) {
            $asked = "$($Run.InEffectRt['asked'])"
            $inEff = "$($Run.InEffectRt['in_effect'])"
            $rtWhy = "$($Run.InEffectRt['why_not'])"
            if ($asked -match '^yes\b' -and $inEff -eq 'no') { $rtAskedButOff = $true }
            elseif ($inEff -eq 'no') { $rtOff = $true }
        } else {
            if ($Run.RtInit -match 'lacks DXR|init failed') { $rtAskedButOff = $true; $rtWhy = $Run.RtInit }
            elseif ($Run.BvhOffLine -or $Run.RtReplaceHwRt -eq $false -or $Run.DoNotTranslateCount -ge 3) { $rtOff = $true }
        }
        if ($rtAskedButOff) {
            $whyTxt = if ($rtWhy) { " ($rtWhy)" } else { '' }
            $hints.Add("ray tracing was asked for but is not in effect$whyTxt")
        } elseif ($Run.RtDefaultOn -and ([math]::Max($Run.Oom, $Run.RtRefusedWarn) -gt 0)) {
            $hints.Add('ray tracing was on by default on this card and pipelines were refused: turn it off in the F1 menu')
        } elseif ($rtOff) {
            $hints.Add('ray tracing is off: white speckles and flat indoor light are expected')
        }
        if ($Run.PresentInvisible -gt 0 -or $Run.UnfocusedFrames -gt 0) {
            $hints.Add('the game window was not in front: generated frames stop')
        }
        $coldStart = ($Run.InEffectShadersReady -and $Run.InEffectShadersReady['cold'] -in @('yes', 'true')) -or
            ($Run.InEffectShaders -and $Run.InEffectShaders['cold'] -in @('yes', 'true')) -or
            ($Run.HasPipeCounts -and $Run.PipesLib -eq 0 -and $Run.PipesMade -gt 20)
        if ($coldStart) {
            $hints.Add('first start after an update: pipelines were still being made')
        }
        if ($Run.LowFpsCapWarning) {
            $hints.Add("very low frame-rate cap in force ($($Run.LowFpsCapWarning))")
        }
        if ($Run.PromptsWarn) {
            $hints.Add("keyboard / PlayStation button icons not shown ($($Run.PromptsWarn)): the game keeps its Xbox icons")
        }
        if ($Run.AudioStalled) {
            $hints.Add('Windows default audio device stalled: pick active speakers or headphones')
        }
        if ($Run.Budget -ge 5 -and ($Run.FgSilentDrops -gt 0 -or $Run.Oom -gt 0)) {
            $hints.Add("card memory passed its budget ($($Run.Budget) s): lower resolution or frame generation")
        }
    }
    if ($FolderFlags -and ($FolderFlags.ProgramFiles -or $FolderFlags.OneDrive -or $FolderFlags.Desktop -or $FolderFlags.Network)) {
        $fl = @()
        if ($FolderFlags.ProgramFiles) { $fl += 'Program Files' }
        if ($FolderFlags.OneDrive) { $fl += 'OneDrive' }
        if ($FolderFlags.Desktop) { $fl += 'Desktop' }
        if ($FolderFlags.Network) { $fl += 'network' }
        $hints.Add("program is in a protected or synced folder ($($fl -join ', ')): move it to a plain folder")
    }
    if ($CacheFree -and $CacheFree.FreeGB -lt 12.0) {
        $hints.Add("low free space on $($CacheFree.Drive) ($($CacheFree.FreeGB.ToString('0.#', $inv)) GB free): shader cache can fail")
    } elseif ($ProgFree -and $ProgFree.FreeGB -lt 12.0) {
        $hints.Add("low free space on $($ProgFree.Drive) ($($ProgFree.FreeGB.ToString('0.#', $inv)) GB free): saves or logs can fail")
    }
    if ($Overlays -and $Overlays.Count -gt 0) {
        $hints.Add("overlay or capture program running ($($Overlays -join ', ')): test with it closed if unstable")
    }
    if ($hints.Count -eq 0) { return '' }
    return (($hints | Select-Object -First 3) -join '; ')
}

function ConvertTo-ReportVersion([string]$Text) {
    if ($Text -and $Text -match '(\d+)\.(\d+)(?:\.(\d+))?') {
        $p = if ($Matches[3]) { $Matches[3] } else { '0' }
        try { return [version]"$($Matches[1]).$($Matches[2]).$p" } catch { return $null }
    }
    return $null
}

# Facts of a run that both wordings below stand on.
function Get-OtherCommitFact($Run) {
    $otherMB = [int64]$Run.OtherCommitPeakMB
    $ramMB = [int64]$Run.LogRamMB
    $limMB = [int64]$Run.LogCommitLimitMB
    $high = $otherMB -gt 0 -and (
        ($ramMB -gt 0 -and $otherMB -ge [math]::Max([int64]10240, [int64]([double]$ramMB * 0.75))) -or
        ($limMB -gt 0 -and $otherMB -ge 12288 -and $otherMB -ge [int64]([double]$limMB * 0.50)) -or
        ($ramMB -le 0 -and $otherMB -ge 24576)
    )
    return @{ High = [bool]$high; MB = $otherMB; RamMB = $ramMB; LimitMB = $limMB }
}

function Get-CardMemoryFact($Run, [int]$CardMB = 0) {
    $size = if ([int]$Run.LogCardMB -gt 0) { [int]$Run.LogCardMB } elseif ($CardMB -gt 0) { $CardMB } else { 0 }
    $min = if ([int]$Run.VramBudgetMinMB -lt [int]::MaxValue) { [int]$Run.VramBudgetMinMB } elseif ([int]$Run.VramBudgetMB -gt 0) { [int]$Run.VramBudgetMB } else { 0 }
    $over = ([int]$Run.Budget -ge 5) -or ([int]$Run.Oom -gt 0) -or ([int]$Run.VramOverBudgetBlocks -ge 2) -or
        ($min -gt 0 -and [int]$Run.VramPeakMB -gt $min -and [int]$Run.Budget -ge 1)
    $shrunk = ($size -gt 0) -and ($min -gt 0) -and ($min -lt ([double]$size * 0.80)) -and (($size - $min) -ge 1536)
    return @{ SizeMB = $size; MinBudgetMB = $min; Over = [bool]$over; Shrunk = [bool]$shrunk }
}

function Test-RunRayTracing($Run) {
    return [bool](($Run.InEffectRt -and "$($Run.InEffectRt['in_effect'])" -eq 'yes') -or
        ($Run.RtInit -eq 'DXR 1.1 active') -or ($Run.RtReplaceHwRt -eq $true) -or ($Run.RtReason -match '^on\b'))
}

function Get-ShaderBuildFact($Run, $ShaderBuild) {
    $made = 0
    if ($Run.InEffectShadersReady -and $Run.InEffectShadersReady['made'] -match '^\d+$') { $made = [int]$Run.InEffectShadersReady['made'] }
    elseif ($Run.HasPipeCounts) { $made = [int]$Run.PipesMade }
    return @{
        Cold = [bool](($Run.InEffectShadersReady -and $Run.InEffectShadersReady['cold'] -in @('yes', 'true')) -or
            ($Run.InEffectShaders -and $Run.InEffectShaders['cold'] -in @('yes', 'true')) -or
            ($Run.HasPipeCounts -and [int]$Run.PipesLib -eq 0 -and [int]$Run.PipesMade -gt 20) -or
            ([bool]$Run.ShaderCacheNote))
        Made = $made
        MakingInWorld = ([int]$Run.WorldMakingBlocks -ge 2) -or ([int]$Run.WorldMakingMax -ge 50)
        CompiledInPlay = ([int]$Run.InPlayCompiledCount -ge 5) -or ([double]$Run.InPlayCompiledMs -ge 250.0)
        EndedBuilding = (-not $Run.World) -and ([int]$Run.LastMakingPending -ge 50)
        Unfinished = ($null -ne $ShaderBuild) -and ((-not $ShaderBuild.HasEnd) -or ($ShaderBuild.Outcome -eq 'cancelled'))
    }
}

function Test-CardReset($Run, [bool]$SysCardReset = $false) {
    return [bool](([bool]$Run.DeviceRemoved) -or [bool]$Run.HostGpuFailure -or
        ($Run.Layer -and $Run.Layer.Summary -match 'host GPU failure') -or
        ([int]$Run.Stall -gt 0) -or $SysCardReset)
}

# ---- What we found, for the player (logs from 3.4.8 on) ----------------------------------------------------------

# Whether the log is of a version whose lines say what a long frame waited for: older ones are told as they always were.
function Test-NewsLog($Run) {
    if (-not $Run) { return $false }
    if ($Run.News) { return $true }
    $v = ConvertTo-ReportVersion "$($Run.LogVersion)"
    return [bool]($v -and $v -ge [version]'3.4.8')
}

# Minutes with the world on the screen (the whole log where it was not reached).
function Get-WorldMinutes($Run) {
    $from = if ($Run.World) { $Run.World } else { $Run.First }
    if (-not $from -or -not $Run.Last) { return 0.0 }
    return [math]::Max(0.0, ($Run.Last - $from).TotalMinutes)
}

# The one thing that makes the card's work ('speed') or its memory ('memory') lighter with these settings.
function Get-LighterStep($Run, [string]$Of) {
    if (Test-RunRayTracing $Run) { return @{ Key = 'rt off'; Do = 'Turn ray tracing off in the F1 menu and start the game again.' } }
    if ($Of -eq 'memory') {
        if ($Run.FgOn) { return @{ Key = 'fg off'; Do = 'Turn frame generation off in the F1 menu.' } }
        return @{ Key = 'smaller'; Do = 'Choose a smaller output size in the launcher.' }
    }
    if ($Run.NvidiaFilesMissing -and "$($Run.UpscalerNote)" -notlike 'DLSS*') {
        return @{ Key = 'nvidia files'; Do = (Get-NvidiaFilesDo $Run) }
    }
    return @{ Key = 'upscaler'; Do = 'Choose a faster upscaler setting in the F1 menu, Performance for instance.' }
}

$script:closePrograms = 'Close other programs before you play, first the browser and anything that records.'
$script:growPageFile = 'Let Windows manage the size of the page file, on a drive with 40 GB free.'
$script:sendReport = 'You need not change anything for this: send us this report.'
$script:getNvidiaDlss = 'Click Get NVIDIA DLSS on the Play page in Xiaohu-Launcher.cmd, or run Get-NVIDIA-DLSS.cmd in the Xiaohu folder once.'
# What was missing, with why the last fetch failed where the start knew it, and what to do about it.
function Get-NvidiaFilesWhat($Run) {
    $why = switch -Regex ("$($Run.NvidiaFilesWhy)") {
        '^named' { ' The folder named for them in the settings has none.' }
        '^net' { " NVIDIA's place on github.com could not be reached$(if ($Run.NvidiaFilesWhy -match '^net (.+)$') { " ($($Matches[1]))" }): the connection, a VPN or a firewall." }
        '^room' { ' The drive was full when they were fetched.' }
        '^access' { ' Windows did not let the launcher write into its folder: a virus scanner, Controlled folder access or a protected folder.' }
        '^signed' { " A file came without NVIDIA's valid signature and was removed." }
        '^other' { " The fetch failed ($($Run.NvidiaFilesWhy -replace '^other ?'))." }
    }
    return "NVIDIA's DLSS files were missing, so the game ran without DLSS$(if (-not $Run.FgOn) { ' and without frame generation' }).$why"
}
function Get-NvidiaFilesDo($Run) {
    if ("$($Run.NvidiaFilesWhy)" -eq 'named') { return 'Take the line VICTORY_STREAMLINE_DIR or XIAOHU_DLSS_PATH out of victory-settings.txt, or put the files into that folder.' }
    return $script:getNvidiaDlss
}

# What the log proves, as findings for the player: Rank (higher first), Key (one thing to do; findings that share it are
# told together), What, Do. A number or a line of the log stands behind each; what only may be is said so.
function Get-PlayerFindings($Run, [int]$CardMB = 0, $ShaderBuild = $null, [bool]$SysCardReset = $false, $Link = $null, [bool]$BarOff = $false) {
    $found = New-Object System.Collections.Generic.List[object]
    # Cause: one word for a program that asks (Write-RunFacts); findings told together keep them all.
    $add = { param([double]$Rank, [string]$Key, [string]$What, [string]$Do, [string]$Cause = '') $found.Add([pscustomobject]@{ Rank = $Rank; Key = $Key; What = $What; Do = $Do; Cause = $Cause }) }
    $times = { param($n) if ([int64]$n -eq 1) { 'once' } else { "$(([int64]$n).ToString('N0', $inv)) times" } }
    $w = if ($Run.News) { $Run.News } else { Get-RunNews @{ News = $null } }
    $minutes = Get-WorldMinutes $Run
    $other = Get-OtherCommitFact $Run
    $card = Get-CardMemoryFact $Run $CardMB
    $speed = Get-SpeedFact $Run

    # Missing NVIDIA DLSS / Streamline files on an RTX card: without them neither DLSS nor DLSS frame generation runs.
    $nvidiaMissing = [bool]$Run.NvidiaFilesMissing -and "$($Run.UpscalerNote)" -notlike 'DLSS*'
    if ($nvidiaMissing) {
        & $add 105 'nvidia files' (Get-NvidiaFilesWhat $Run) (Get-NvidiaFilesDo $Run)
    }

    # Memory of the PC. Refused memory is the worst: it can also draw wrong or hang the card.
    $refused = [math]::Max([int64]$w.Refused, [int64]$w.Paid + [int64]$w.Without)
    $memoryDo = if ($other.High) { @{ Key = 'close'; Do = $script:closePrograms } } else { @{ Key = 'page file'; Do = $script:growPageFile } }
    $reset = Test-CardReset $Run $SysCardReset
    if ($reset) {
        if ($w.RefusedBeforeReset) {
            & $add 100 $memoryDo.Key 'The graphics card stopped answering or was reset. Before that, Windows had refused the game memory.' $memoryDo.Do
        } else {
            # (Every cause of these found so far was ours, none a driver's: no advice that would only cost time.)
            & $add 100 'reset' 'The graphics card stopped answering or was reset. The log alone does not say why.' 'Send us this report, and say what you were doing.'
        }
    }
    # The game asks for a refused piece of a file for ever: it stands, or loads without end.
    if ($w.ReadsRefused -gt 0) {
        $say = "The drive refuses to serve a game file: Windows said no $(& $times $w.ReadsRefused) in a row to the same piece (error $($w.ReadError)). The game waits for it without end."
        if ($w.ReadError -eq 225) { & $add 98 'virus' $say 'Your virus scanner blocks the file: allow the folder of the game there.' }
        else { & $add 98 'drive' $say 'Check the drive the game lies on (its cable, and its Properties, Tools, Error checking), then copy the game to it anew or to another drive.' }
    }
    if ($refused -gt 0 -and -not ($reset -and $w.RefusedBeforeReset)) {
        & $add 95 $memoryDo.Key "Windows refused the game memory $(& $times $refused), as it does when RAM and page file together are full. That can make long freezes." $memoryDo.Do 'memory'
    } elseif ($Run.CommitLow) {
        & $add 90 $memoryDo.Key 'RAM and page file together were nearly full.' $memoryDo.Do 'memory'
    }
    if ([int]$Run.FgUploadStutterBlocks -gt 0) {
        & $add 82 'close' "The PC was short of free memory: $(& $times $Run.FgUploadStutterBlocks) in play a picture took over 150 ms (the longest $([int][math]::Round([double]$Run.FgUploadStutterMaxMs)) ms) while the game waited for new memory." $script:closePrograms 'memory'
    }
    # What other programs hold is told only beside a shortage: alone it harms nobody.
    if ($other.High -and ($refused -gt 0 -or $Run.CommitLow -or [int]$Run.FgUploadStutterBlocks -gt 0)) {
        & $add 81 'close' "Other programs held about $(Format-CommitSize $other.MB) of memory." $script:closePrograms
    }

    # Long frames, by what they waited for. A handful in an hour is no finding.
    $long = $w.Long
    $some = { param([int]$n) $n -ge 5 -and $n * 2 -ge $long.N -and $n -ge $minutes * 0.5 }
    $ofLong = { param([int]$n) "in $n of $($long.N) long frames (short freezes)" }
    $held = $w.Held
    $othersMean = $held -and ($held.Game + $held.Rest) -ge $held.Of * 0.85 -and $held.Rest -ge $held.Of * 0.5
    $named = $false
    if ($long) {
        if (& $some $long.Others) {
            & $add (60 + 20.0 * $long.Others / $long.N) 'close' "Your processor was full $(& $ofLong $long.Others), much of it with other programs or Windows itself." $script:closePrograms 'others'
            $named = $true
        } elseif ($othersMean -and (& $some ($long.Others + $long.Unnamed)) -and $long.N -ge 10) {
            # They hold it in every frame, so the log names no single frame after them.
            & $add 70 'close' "In the $($long.N) long frames (short freezes) your processor was as good as full, and on average $([int][math]::Round($held.Rest)) of its $($held.Of) threads worked for other programs or Windows, not for the game." $script:closePrograms 'others'
            $named = $true
        }
    }

    # The card's memory. (Less allowed than the card has is no harm while the game stays inside it.)
    if ([int]$w.RescueStops + [int]$w.RescueWaits -gt 0) {
        $step = Get-LighterStep $Run 'memory'
        & $add 85 $step.Key "The graphics card's memory was too small for what the game had to load: $(& $times ($w.RescueStops + $w.RescueWaits)) it had to be given more room to go on. Things can appear late." $step.Do 'card-memory'
    }
    if ($card.Over) {
        $much = "$(if ([int]$Run.VramPeakMB -gt 0 -and $card.MinBudgetMB -gt 0) { " (up to $(Format-CommitSize $Run.VramPeakMB) used, down to $(Format-CommitSize $card.MinBudgetMB) allowed by Windows)" })"
        $cost = if ($speed -and $speed.Cost -ge 1.08) { " A frame took $([int][math]::Round(100.0 * ($speed.Cost - 1.0)))% longer then than at other times of this run with as much to draw." } else { '' }
        $asked = if ($Run.InEffectMemory -and "$($Run.InEffectMemory['stream_budget'])" -match '^(\d+) MB \(environment') { [int]$Matches[1] } else { 0 }
        if ($card.Shrunk) {
            & $add 72 'close' "The graphics card's memory was full$much. The card has $(Format-CommitSize $card.SizeMB): Windows gives the game less when other programs use the card too.$cost" $script:closePrograms 'card-memory'
        } elseif ($asked -gt 2500 -and $card.SizeMB -gt 0 -and $card.SizeMB -lt 8704) {
            # (What the 8 GB profile sets by itself is 2,500 MB.)
            & $add 72 'stream budget' "The graphics card's memory was full$much.$cost Your settings give streamed textures $asked MB of it, more than this card has room for." 'Take the line XIAOHU_STREAM_BUDGET out of victory-settings.txt.' 'card-memory'
        } else {
            $step = Get-LighterStep $Run 'memory'
            & $add 72 $step.Key "The graphics card's memory was full$much.$cost" $step.Do 'card-memory'
        }
    }

    # A card that runs far below its own speed looks busy too.
    $clock = $Run.CardClock
    $back = $null
    if ($clock -and $clock.Max -gt 0 -and $clock.Looks -ge 6) {
        $mhz = Get-Median $clock.Mhz
        $why = @(@{ N = $clock.Hot; Say = "it was too hot (up to $($clock.Heat) C)"; Do = 'Clean its fans and give it air; on a laptop, choose the fastest fan mode of its maker.' },
            @{ N = $clock.Power; Say = "of its power limit ($($clock.Limit) W)"; Do = 'On a laptop, plug it in and choose the performance mode of its maker; take back any power limit set for the card.' },
            @{ N = $clock.Supply; Say = 'its power supply held it back'; Do = 'Check the power cables of the card, or the charger of the laptop.' }) | Sort-Object { $_.N } -Descending | Select-Object -First 1
        if ($mhz -le $clock.Max * 0.55 -and $why.N * 2 -ge $clock.Looks) { $back = $why }
        if ($back) { & $add 75 'card clock' "The graphics card ran at only $([int]$mhz) of its $($clock.Max) MHz, because $($back.Say)." $back.Do }
    }

    # The card's speed: a full card is good as long as the game runs well.
    $fps = Get-Median $(if ($Run.Fps -and $Run.Fps.Count -gt 0) { $Run.Fps } else { $Run.HostFps })
    $busyShare = if ([int]$Run.CardBusyWorldCount -ge 3) { [double]$Run.CardBusy100Count / [double]$Run.CardBusyWorldCount } else { 0.0 }
    $slowCard = $busyShare -ge 0.3 -and $null -ne $fps -and $fps -lt 40.0
    # Many a card reads 96 to 99% when it is the one waited for; the driver's sleep before a frame says the same.
    $cardSets = -not $slowCard -and $speed -and -not $speed.AtCap -and -not $speed.Processor -and $speed.Fps -lt 40.0 -and ($speed.Busy -ge 95 -or $speed.Sleep -ge 5.0)
    if ($back) { $slowCard = $false; $cardSets = $false }
    $cardLong = $long -and (& $some $long.Card)
    if ($slowCard -or $cardSets -or $cardLong) {
        $step = Get-LighterStep $Run 'speed'
        $say = @()
        if ($cardLong) { $say += "The game waited for the graphics card $(& $ofLong $long.Card)." }
        if ($slowCard) { $say += "The graphics card was fully busy in $([int][math]::Round(100.0 * $busyShare))% of the time, at $($fps.ToString('0', $inv)) rendered frames a second. It cannot do more with these settings." }
        elseif ($cardSets) { $say += "The graphics card sets the pace: the game waited for it at $($speed.Fps.ToString('0', $inv)) rendered frames a second." }
        & $add $(if ($cardLong) { 60 + 20.0 * $long.Card / $long.N } else { 60 }) $step.Key ($say -join ' ') $step.Do $(if ($cardLong) { 'card' })
        if ($cardLong) { $named = $true }
    }

    # The processor's side. (No word that a lighter setting cannot help: on the one such PC we have logs of, a faster
    # upscaler still made a frame 12% shorter; ray tracing off made none.)
    if ($speed -and $speed.Processor -and -not $slowCard -and -not $back) {
        $say = "Your processor and memory hold the game up more than the graphics card: the card had time left in $([int][math]::Round(100.0 * $speed.Free))% of the looks, at $($speed.Fps.ToString('0', $inv)) rendered frames a second."
        if ([int64]$Run.LogRamMB -gt 0 -and [int64]$Run.LogRamMB -lt 17408) { $say += ' This PC has 16 GB of RAM: on one like it, a frame took a sixth less time with 24 GB.' }
        $scale = if ($Run.InEffectMode -and "$($Run.InEffectMode['render'])" -match '\(scale (0\.\d+|1\.0+)\)') { [double]::Parse($Matches[1], $inv) } else { 0.0 }
        if ($Run.FgOn -and $scale -gt 0.55) { & $add 62 'upscaler' $say 'Choose a faster upscaler setting in the F1 menu, Performance for instance.' }
        elseif ($Run.FgOn) { & $add 62 'close' $say $script:closePrograms }
        elseif ($nvidiaMissing) { & $add 62 'nvidia files' $say (Get-NvidiaFilesDo $Run) }
        # (It needs memory of both kinds: our own settings leave it off with 16 GB of RAM and on a 6 GB card.)
        elseif (([int64]$Run.LogRamMB -gt 0 -and [int64]$Run.LogRamMB -lt 20480) -or ($card.SizeMB -gt 0 -and $card.SizeMB -lt 7000)) { & $add 62 'close' $say $script:closePrograms }
        else { & $add 62 'fg on' $say 'Turn frame generation (2x) on in the F1 menu: it shows more pictures without more work for the processor.' }
    }
    if ($speed -and $speed.AtCap -and $speed.Cap -le 30.5) {
        & $add 40 'cap' "The game kept to its frame-rate cap of $($speed.Cap.ToString('0', $inv)), its own standard." 'For more, choose another frame-rate cap in the F1 menu.'
    }
    # Very slow, and the log cannot tell a card with too much to do from one that is held back.
    if ($speed -and $speed.Fps -lt 20.0 -and -not $speed.Processor -and -not $clock -and "$($Run.HostCard)" -notmatch 'AMD|Radeon|Intel|Arc') {
        & $add 59 'clock' "At $($speed.Fps.ToString('0', $inv)) rendered frames a second one thing matters that this log does not say: how fast the graphics card really ran." 'Add the line XIAOHU_CARD_CLOCKS=1 to victory-settings.txt, play ten minutes and send us the new report.'
    }
    if ($BarOff -and $speed -and $speed.Fps -lt 40.0) {
        & $add 44 'bar' 'Resizable BAR is off. That cost 6% of the frame rate in our test, and more where much is drawn.' 'Open the launcher, page "This PC", row "Resizable BAR": it looks how your Windows starts and then shows the steps. Change nothing in the BIOS before that: on a PC whose Windows starts the old way (Legacy) it would not start any more.'
    }

    # Shaders, where they were built in play (behind a loading screen they disturb nobody).
    $sh = Get-ShaderBuildFact $Run $ShaderBuild
    $madeLong = $long -and (& $some $long.Made)
    $pipesLong = $madeLong -and $w.PipesMs -gt $w.HeapsMs
    if ($sh.MakingInWorld -or $sh.CompiledInPlay -or $sh.EndedBuilding -or $sh.Unfinished -or $pipesLong) {
        $say = if ($pipesLong) { "The game was still building shaders $(& $ofLong $long.Made)." }
            elseif ($sh.MakingInWorld -or $sh.CompiledInPlay) { 'The game was still building shaders while you played. That makes short freezes, and things appear late.' }
            elseif ($sh.EndedBuilding) { "The game ended while it was still building shaders ($($Run.LastMakingPending) to go)." }
            else { 'The launcher''s shader build was not finished.' }
        & $add $(if ($pipesLong) { 60 + 20.0 * $long.Made / $long.N } else { 64 }) 'shaders' $say 'Press Prepare shaders in the launcher and let it run to its end once.' 'shaders'
    }

    # How the picture gets to the screen.
    if ($w.OtherScreen) {
        & $add 58 'screen on card' 'Your screen is connected to other graphics than the card the game runs on, so Windows has to copy every picture over.' 'Plug the screen into the graphics card; on a laptop, switch the screen to that card (MUX).'
    }
    $all = 0.0; foreach ($s in $w.ScreenSecs.Values) { $all += $s }
    $top = $w.ScreenSecs.GetEnumerator() | Where-Object { $_.Key -ne 'direct' } | Sort-Object Value -Descending | Select-Object -First 1
    $waits = $w.Presents -ge 60 -and $w.Waited * 2 -gt $w.Presents
    if ($top -and $top.Value -ge 60.0 -and $top.Value * 2 -ge $all -and ($top.Key -like 'composed*' -or $waits)) {
        $sure = $top.Key -like 'composed*'
        $do = switch (($top.Key -split ': ')[1]) {
            'window' { @('full screen', 'the game window does not fill the screen', 'Press Alt+Enter in the game once (full screen).') }
            'larger' { @('smaller', 'the picture is larger than the screen', 'Choose an output size no larger than your screen.') }
            'taskbar' { @('click', 'the taskbar stands in front of it', 'Click into the game once after it has started.') }
            'in front' { @('overlay', 'an overlay or another window stands in front of it', 'Close overlays, and windows that lie over the game.') }
            'waits' { @('overlay', 'pictures waited for their turn, though nothing was seen in front of the game', 'Close overlays.') }
            default { $null }
        }
        if ($do) {
            $say = if ($sure) { "Windows draws your game window instead of the game sending its pictures straight to the screen, because $($do[1]). Motion is less smooth that way." }
                else { "Windows may be drawing your game window instead of the game sending its pictures straight to the screen: $($do[1]). Motion would be less smooth that way." }
            & $add $(if ($sure) { 48 } else { 42 }) $do[0] $say $do[2]
        }
    }

    # Sound. One gap or two come with a loading screen.
    $dry = [int]$Run.AudioDry; $cut = [int]$Run.AudioCutVoices
    if ($dry -ge 5 -or $cut -ge 5) {
        $say = @()
        if ($dry -ge 5) { $say += "The sound had $dry short gaps, heard as crackle." }
        if ($cut -ge 5) { $say += "Single sounds had $cut short holes." }
        $full = ($dry -ge 5 -and "$($Run.AudioDryWhy)" -eq 'all processors were taken') -or ($dry -lt 5 -and [int]$w.LateBusyPct -ge 90)
        if ($full) { & $add 56 'close' "$($say -join ' ') Your processor was full then." $script:closePrograms }
        elseif ($cut -ge 5) { & $add 55 'sound' ($say -join ' ') 'Add the line XIAOHU_XMA_PRIORITY=2 to victory-settings.txt and try again.' }
        else { & $add 55 'send' ($say -join ' ') $script:sendReport }
    }

    # The PC.
    if ($Run.LoadDrive -eq 'hard disk' -and [int]$Run.LoadDrivePct -ge 50) {
        & $add 50 'ssd' 'The game lies on a hard disk, and loading mostly waited for that drive.' 'Move the game to an SSD.'
    }
    if ($Link -and [int]$Link.Lanes -gt 0 -and (Get-Command Format-CardLink -ErrorAction SilentlyContinue) -and (Format-CardLink $Link).Advice) {
        & $add 45 'slot' "The graphics card has only $([int]$Link.Lanes) lanes to the processor. The game sends it a lot of data, so this can cost frames." 'On a desktop PC, put the card into the slot nearest the processor.'
    }

    # A chosen upscaler that was not there: said only where XeSS did not start after all.
    if ($Run.XessInstead -and "$($Run.UpscalerNote)" -notlike 'XeSS*') {
        & $add 54 'xess file' "XeSS was chosen, but its file was not there: $($Run.XessInstead) upscaled in its place." 'Run Get-Intel-XeSS.cmd in the folder of the game layer once, or choose FSR in the F1 menu.'
    }

    # Ours: nothing the player can do.
    if ($w.FlashesInLine -ge 100) {
        & $add 35 'send' "Lamps may have flickered: $(& $times $w.Flashes) some lights were missing for one to three frames." $script:sendReport
    }
    if ([int64]$Run.ViewsRefused -gt 0 -or [int64]$Run.ViewsPast -gt 0) {
        & $add 30 'send' 'Things may have been missing in the picture: the game asked for more views of its data than this version has room for.' $script:sendReport
    }
    $ownLong = if ($long) { $long.Unnamed + $(if ($madeLong -and -not $pipesLong -and [int]$Run.FgUploadStutterBlocks -eq 0) { $long.Made } else { 0 }) } else { 0 }
    if (-not $named -and $ownLong -ge 20 -and $ownLong * 2 -ge $long.N -and $ownLong -ge $minutes * 2.0) {
        $lands = if ($w.Landed -and $w.Landed.All -gt 0 -and $w.Landed.Long -ge 2.0 * $w.Landed.All) { ' Many textures were loaded during them.' } else { '' }
        & $add 20 'send' "The game had $($long.N) long frames (short freezes), and nothing on your PC explains most of them.$lands" $script:sendReport
    }

    # Findings with the same thing to do are told together, at the place of the most important one.
    $told = New-Object System.Collections.Generic.List[object]
    foreach ($f in ($found | Sort-Object Rank -Descending)) {
        $same = $told | Where-Object { $_.Key -eq $f.Key } | Select-Object -First 1
        if ($same) { $same.What += " $($f.What)"; $same.Cause = "$($same.Cause) $($f.Cause)".Trim() } else { $told.Add($f) }
    }
    return @($told | Select-Object -First 5)
}

# For the launcher's question after playing: how long the world was on the screen, and which of the causes it knows words for
# the log proves (memory, card-memory, others, shaders, card: long frames that waited for it), the most important first. Numbers and those words only.
function Write-RunFacts([string]$Path) {
    if (-not $Path -or -not (Test-Path -LiteralPath $Path -PathType Leaf)) { return }
    $run = Read-RunLog $Path
    $causes = @(@(Get-PlayerFindings $run) | ForEach-Object { "$($_.Cause)" -split ' ' } | Where-Object { $_ } | Select-Object -Unique)
    "minutes=$(([double]$(if ($run.World) { Get-WorldMinutes $run } else { 0.0 })).ToString('0.0', $inv))"
    "causes=$($causes -join ' ')"
}

function Format-PlayerFindings($Findings) {
    $list = @($Findings | Where-Object { $_ })
    if ($list.Count -eq 0) { return @('What we found: none of the causes we know in this run.') }
    $out = @('What we found (the most important first):')
    $n = 0
    foreach ($f in $list) { $n++; $out += "$n. $($f.What) $($f.Do)" }
    return $out
}

# The numbers behind it, for us: only what the log had.
function Format-NewsNumbers($Run, $Link = $null) {
    $w = if ($Run.News) { $Run.News } else { Get-RunNews @{ News = $null } }
    $f1 = { param($v) ([double]$v).ToString('0.0', $inv) }
    $out = New-Object System.Collections.Generic.List[string]
    $s = Get-SpeedFact $Run
    if ($s) {
        $who = if ($s.AtCap) { "at the cap of $(& $f1 $s.Cap)" } elseif ($s.Processor) { 'the processor side limits' } elseif ($s.Sleep -ge 1.0 -or $s.Busy -ge 95) { 'the card limits' } else { 'no clear limit' }
        $out.Add("  speed: $who; $(& $f1 $s.Ms) ms at $($s.Draws) draws ($($s.Looks) looks); preparing $(& $f1 $s.Prep) ms; card $($s.Busy)% busy, under 85% in $([int][math]::Round(100.0 * $s.Free))%$(if ($s.Sleep -ge 0) { "; Reflex slept $(& $f1 $s.Sleep) ms a frame" }); over the card's budget in $([int][math]::Round(100.0 * $s.OverShare))%$(if ($s.Cost -gt 0) { ", frames $($s.Cost.ToString('0.00', $inv))x as long then" })")
    }
    $c = $Run.CardClock
    if ($c) { $out.Add("  card clock: $([int](Get-Median $c.Mhz)) of $($c.Max) MHz; $($c.Watts) of $($c.Limit) W; $($c.Heat) C at most; of $($c.Looks) looks held by power $($c.Power), heat $($c.Hot), supply $($c.Supply), set clocks $($c.Set), idle $($c.Idle); link $($c.Link)") }
    if ($Run.Dlss5 -and $Run.Dlss5.Count) {
        $said5 = foreach ($kind in 'file', 'answer', 'made', 'first', 'minute', 'stopped') { if ($Run.Dlss5[$kind]) { $Run.Dlss5[$kind] } }
        $out.Add("  DLSS 5: $($said5 -join ' | ')")
    }
    if ($Run.Amdnr -and $Run.Amdnr.Count) {
        $saidA = foreach ($kind in 'found', 'loaded', 'frames', 'through') { if ($Run.Amdnr[$kind]) { $Run.Amdnr[$kind] } }
        $out.Add("  AMDNR: $($saidA -join ' | ')")
    }
    if ($w.Long) {
        $l = $w.Long
        $out.Add("  long frames: $($l.N) in $(& $f1 (Get-WorldMinutes $Run)) min, $($l.Ms) ms lost: others $($l.Others) ($($l.OthersMs)), card $($l.Card) ($($l.CardMs)), made $($l.Made) ($($l.MadeMs)), unnamed $($l.Unnamed) ($($l.UnnamedMs))$($l.More)")
        if ($w.Longest) {
            $o = $w.Longest
            $out.Add("  longest: $(& $f1 $o.Ms) ms: heaps $(& $f1 $o.Heaps), pipelines $(& $f1 $o.Pipes), card $(& $f1 $o.Card), submissions $(& $f1 $o.Subs), $($o.Reads) reads $(& $f1 $o.ReadMs)$(if ($o.Textures -ge 0) { ", $($o.Textures) textures" })$(if ($o.After -ge 0) { "; $(& $f1 $o.After) s after a load" })")
        }
    }
    $cpu = @()
    if ($w.Held) { $cpu += "of $($w.Held.Of) threads game / rest $(& $f1 $w.Held.Game) / $(& $f1 $w.Held.Rest) in long frames, $(& $f1 $w.Held.GameAll) / $(& $f1 $w.Held.RestAll) in all" }
    if ($Run.Cores) { $cpu += "cores $($Run.Cores.Fast) fast $($Run.Cores.Slow) slow $($Run.Cores.LowPower) low-power, mode $($Run.Cores.Mode), $($Run.Cores.FastProcessors) fast threads" }
    if ($cpu.Count) { $out.Add("  processor: $($cpu -join '; ')") }
    if ($w.Landed) { $out.Add("  textures landed in 10 ms: $(& $f1 $w.Landed.Long) in long frames, $(& $f1 $w.Landed.All) in all") }
    if ($w.Hitches) { $out.Add("  over 100 ms: $($w.Hitches) told, the longest $(& $f1 $w.HitchMs) ms$(if ($w.FreeRamMB -ge 0) { ", least free RAM then $($w.FreeRamMB) MB" })") }
    if ($Run.LowRamMade) { $out.Add("  short of memory: $($Run.LowRamMade) blocks made in $(& $f1 $Run.LowRamMadeMs) ms on frame threads beside a picture of $(& $f1 $Run.LowRamMadeBeside) ms") }
    if ($w.Refused -or $w.Paid -or $w.Without) { $out.Add("  upload memory: refused $($w.Refused)x; through the reserve $($w.Paid)x ($($w.PaidMB) MB, longest $(& $f1 $w.PaidMs) ms); sent without $($w.Without)x$(if ($w.RefusedBeforeReset) { '; before the reset' })") }
    if ($w.RescueStops -or $w.RescueWaits) { $out.Add("  streaming rescue: $($w.RescueStops) at its stop, $($w.RescueWaits) in a wait, budget up to $($w.RescueMB) MB") }
    $screen = @($w.ScreenSecs.GetEnumerator() | Sort-Object Value -Descending | ForEach-Object { "$($_.Key) $([int]$_.Value) s" })
    if ($screen.Count) { $out.Add("  screen: $($screen -join ', ')$(if ($w.ScreenSize) { "; $($w.ScreenSize)" }); presents waited $($w.Waited) of $($w.Presents)$(if ($w.OtherScreen) { '; on other graphics' })") }
    elseif ($w.OtherScreen) { $out.Add('  screen: on other graphics') }
    if ($Link -and [int]$Link.Lanes -gt 0) { $out.Add("  card link: x$([int]$Link.Lanes) of x$([int]$Link.MaxLanes), generation $([int]$Link.MaxGen) at best") }
    if ($Run.AudioDry -or $Run.AudioLateVoices -or $Run.AudioCutVoices) { $out.Add("  sound: dry $($Run.AudioDry)x $($Run.AudioDryMs) ms, longest $([math]::Max(0, [int]$Run.AudioDryWorst)); decoder late $($Run.AudioLateVoices)x, cut $($Run.AudioCutVoices)x, PC busy $($w.LateBusyPct)%") }
    if ($w.MixLate) { $out.Add("  sound mixer: round late $($w.MixLate)x, longest $($w.MixLongest) ms, $($w.MixOurs) ms of it our decoding") }
    if ($w.LightLines) { $out.Add("  lights: $([math]::Max(0, $w.LightsLeast)) to $($w.LightsMost); gone and back $($w.Flashes)x, most in a line $($w.FlashesInLine)$(if ($w.FlashWorst) { " (from $($w.FlashWorst))" })") }
    $views = @()
    if ($Run.ViewLimit) { $views += "highest slot $($Run.ViewHighest) of $($Run.ViewLimit), past the end $($Run.ViewsPast)" }
    if ($Run.ViewsRefused) { $views += "no free slot $($Run.ViewsRefused)x" }
    if ($Run.ViewsStagedFull) { $views += 'staged region full' }
    if ($w.WaitBodies -or $w.WaitCulls) { $views += "waiting at a submission: bodies $($w.WaitBodies), culls $($w.WaitCulls)" }
    if ($views.Count) { $out.Add("  views: $($views -join '; ')") }
    if ($w.ReadsRefused -gt 0) { $out.Add("  file reads: refused $($w.ReadsRefused)x in a row, error $($w.ReadError)") }
    if ($Run.LoadDrive) { $out.Add("  loading: up to $(& $f1 $Run.LoadSecs) s from $($Run.LoadDrive), $($Run.LoadDrivePct)% of the readers' time waiting for it") }
    if ($out.Count -eq 0) { return @() }
    return @('Numbers for us:') + @($out)
}

# The same for logs up to 3.4.7: known causes in plain words at the top of the report, so a player can help themselves.
# Uses only strictly validated numbers, resolutions, and version digits (never paths, names, or serials).
function Get-PlainCauses($Run, [int]$CardMB = 0, $ShaderBuild = $null, [bool]$SysCardReset = $false) {
    $items = New-Object System.Collections.Generic.List[string]
    $verRaw = if ($Run -and $Run.LogVersion -match '^(\d+\.\d+(?:\.\d+)*)$') { $Matches[1] } else { '' }
    $verParsed = ConvertTo-ReportVersion $verRaw

    if ($Run) {
        if ($Run.NvidiaFilesMissing -and "$($Run.UpscalerNote)" -notlike 'DLSS*') {
            $items.Add("- $(Get-NvidiaFilesWhat $Run) $(Get-NvidiaFilesDo $Run)")
        }

        # (1) Frame-thread 128 MB upload heap grows coinciding with >150 ms stutters = PC short of memory.
        if ([int]$Run.FgUploadStutterBlocks -gt 0) {
            $nBlk = [int]$Run.FgUploadStutterBlocks
            $nGrw = [int]$Run.FgUploadStutterGrows
            $maxMs = [int][math]::Round([double]$Run.FgUploadStutterMaxMs)
            $timesWord = if ($nBlk -eq 1) { '1 time' } else { "$nBlk times" }
            $growWord = if ($nGrw -eq 1) { '1 grow' } else { "$($nGrw.ToString('N0', $inv)) grows" }
            $fix1 = if ($null -eq $verParsed -or $verParsed -lt [version]'3.4.7') {
                'Close other programs before playing, keep free space on your page-file drive, and update to 3.4.7 or newer.'
            } else {
                'Close other programs before playing and keep free space on your page-file drive.'
            }
            $items.Add("- PC short of memory (stutters): $timesWord in play a frame over 150 ms (longest $maxMs ms) came with 128 MB memory blocks made on a frame thread ($growWord). $fix1")
        }

        # (2) Other programs holding much of the PC's committed memory (system commit minus process commit).
        $other = Get-OtherCommitFact $Run
        $otherMB = $other.MB; $ramMB = $other.RamMB; $limMB = $other.LimitMB
        if ($other.High) {
            $ctx2 = if ($ramMB -gt 0) { " (on $(Format-CommitSize $ramMB) RAM)" }
                elseif ($limMB -gt 0) { " (out of a $(Format-CommitSize $limMB) commit limit)" }
                else { '' }
            $items.Add("- Other programs hold much of the PC's memory: about $(Format-CommitSize $otherMB) of committed memory was held by other programs$ctx2. Close browsers, editors, and other memory-heavy programs before playing.")
        }

        # (3) Card memory past Windows' budget, and/or budget far under the card's size (= other programs use the card).
        $cardFact = Get-CardMemoryFact $Run $CardMB
        $cardSizeMB = $cardFact.SizeMB; $minBudMB = $cardFact.MinBudgetMB; $overBudget = $cardFact.Over; $budgetShrunk = $cardFact.Shrunk
        if ($overBudget -or $budgetShrunk) {
            $overBits = @()
            if ([int]$Run.VramPeakMB -gt 0) { $overBits += "peak $(Format-CommitSize $Run.VramPeakMB)" }
            if ([int]$Run.Budget -gt 0) { $overBits += "$($Run.Budget) s over budget" }
            if ([int]$Run.Oom -gt 0) {
                $oomWord = if ([int]$Run.Oom -eq 1) { '1 pipeline refused' } else { "$($Run.Oom) pipelines refused" }
                $overBits += "$oomWord for memory"
            }
            $overDesc = if ($overBits.Count -gt 0) { $overBits -join ', ' } else { 'usage passed the budget' }
            if ($overBudget -and $budgetShrunk) {
                $items.Add("- Card memory past budget and other programs use the card: card memory went past Windows' budget ($overDesc), and the budget fell to $(Format-CommitSize $minBudMB) on a $(Format-CommitSize $cardSizeMB) card because other programs are using it. Close browsers, video or recording apps, overlays, and other 3D programs before playing, or lower texture and output settings.")
            } elseif ($budgetShrunk) {
                $items.Add("- Other programs use the graphics card: Windows gave the game a budget of $(Format-CommitSize $minBudMB) on a $(Format-CommitSize $cardSizeMB) card, far under the card's size. Close browsers, video or recording apps, overlays, and other 3D programs before playing.")
            } else {
                $budPart = if ($minBudMB -gt 0) { " (budget $(Format-CommitSize $minBudMB))" } else { '' }
                $items.Add("- Card memory past budget: the game went past the budget Windows gives ($overDesc)$budPart. Lower the output size, texture quality, or frame generation, or turn off ray tracing.")
            }
        }

        # (4) Graphics card at 100% = settings too high (name ray tracing and output size).
        if ([int]$Run.CardBusyWorldCount -ge 3 -and [int]$Run.CardBusy100Count -ge 3 -and
            (([double]$Run.CardBusy100Count / [double]$Run.CardBusyWorldCount) -ge 0.30)) {
            $pct100 = [int][math]::Round(100.0 * [double]$Run.CardBusy100Count / [double]$Run.CardBusyWorldCount)
            $rtOn = Test-RunRayTracing $Run
            $rawOut = ''
            # The game's own size first: the display line holds the screen's, which can be larger.
            if ($Run.InEffectMode -and $Run.InEffectMode['output']) { $rawOut = "$($Run.InEffectMode['output'])" }
            elseif ($Run.InEffectDisplay -and $Run.InEffectDisplay['output']) { $rawOut = "$($Run.InEffectDisplay['output'])" }
            elseif ($Run.SwapChainWidth -gt 0 -and $Run.SwapChainHeight -gt 0) { $rawOut = "$($Run.SwapChainWidth)x$($Run.SwapChainHeight)" }
            elseif ($Run.DlssOutputSize) { $rawOut = "$($Run.DlssOutputSize)" }
            $outRes = if ($rawOut -match '\b(\d{3,5}x\d{3,5})\b') { $Matches[1] } else { '' }
            $setBits = @()
            if ($rtOn) { $setBits += 'ray tracing on' }
            if ($outRes) { $setBits += "output $outRes" }
            $setCtx = if ($setBits.Count -gt 0) { " ($($setBits -join ', '))" } else { '' }
            $fix4 = if ($rtOn) {
                'Turn off ray tracing or lower the output size (or upscaler quality) in the launcher or F1 menu.'
            } else {
                'Lower the output size (or upscaler quality) and keep ray tracing off in the launcher or F1 menu.'
            }
            $items.Add("- Graphics card at 100%: the card ran at 100% in $pct100% of gameplay$setCtx, so settings are too high for it. $fix4")
        }

        # (5) Shaders still being built.
        $shFact = Get-ShaderBuildFact $Run $ShaderBuild
        $isCold = $shFact.Cold; $madeCount = $shFact.Made; $madeMany = $madeCount -ge 50; $makingInWorld = $shFact.MakingInWorld
        $compiledInPlay = $shFact.CompiledInPlay; $endedBuilding = $shFact.EndedBuilding; $sbUnfinished = $shFact.Unfinished
        if ($isCold -or $madeMany -or $makingInWorld -or $compiledInPlay -or $endedBuilding -or $sbUnfinished) {
            $shBits = @()
            if ($madeMany) { $shBits += "$($madeCount.ToString('N0', $inv)) new pipelines built" }
            elseif ($isCold) { $shBits += 'cold shader cache' }
            if ($compiledInPlay) { $shBits += "$($Run.InPlayCompiledCount) compiled during play ($([int][math]::Round([double]$Run.InPlayCompiledMs)) ms)" }
            if ($makingInWorld) { $shBits += "up to $($Run.WorldMakingMax) still being made in play" }
            elseif ($endedBuilding) { $shBits += "log ended with $($Run.LastMakingPending) still being made" }
            if ($sbUnfinished) { $shBits += 'launcher shader pre-build unfinished' }
            $shDesc = if ($shBits.Count -gt 0) { " ($($shBits -join '; '))" } else { '' }
            $items.Add("- Shaders still being built: shaders and pipelines were still being compiled during this run$shDesc, which causes stutters and long waits. Let the launcher's shader build finish once, or keep playing a few minutes until the cache finishes saving.")
        }

        # (6) Graphics card was reset, with the version (fixed in 3.4.5 for one cause).
        if (Test-CardReset $Run $SysCardReset) {
            if ($verParsed -and $verParsed -lt [version]'3.4.5') {
                $verClause = "version $verRaw; one cause of card resets was fixed in 3.4.5"
                $fix6 = 'Update to the newest build and graphics driver, then test again.'
            } elseif ($verParsed) {
                $verClause = "version $verRaw; one cause was fixed in 3.4.5, so this is another cause"
                $fix6 = 'Update your graphics driver, remove any card overclock, and share this report (test with ray tracing off too).'
            } else {
                $verClause = 'version not logged; one cause of card resets was fixed in 3.4.5'
                $fix6 = 'Update to the newest build and graphics driver, and share this report if it happens again.'
            }
            $items.Add("- Graphics card was reset: the card stopped answering or was reset ($verClause). $fix6")
        }
    } elseif ($null -ne $ShaderBuild -and ((-not $ShaderBuild.HasEnd) -or ($ShaderBuild.Outcome -eq 'cancelled'))) {
        $items.Add("- Shaders still being built: the launcher's shader build did not finish, which causes stutters and long waits when you play. Let the launcher's shader build finish once before starting the game.")
    }

    if ($items.Count -eq 0) { return @() }
    $out = New-Object System.Collections.Generic.List[string]
    $out.Add('What we found (known causes, in plain words):')
    foreach ($it in $items) { $out.Add($it) }
    return @($out)
}

# ---- The report ----------------------------------------------------------------------------------------------

function Format-Bar1Tail([string]$Bar1Note, [bool]$CvvRefused, [string]$Windows) {
    if (-not $Bar1Note) { return '' }
    if ($Bar1Note -eq 'off') {
        if ($CvvRefused) { return '; BAR1=off (this card and driver do not offer it: nothing to turn on)' }
        if ($Windows -match 'Windows 10') { return '; BAR1=off (Windows 10: nothing to do)' }
        if ($Windows -match 'Windows 11') { return '; BAR1=off (Windows 11: turn on Resizable BAR in BIOS if available)' }
    }
    "; BAR1=$Bar1Note"
}

# Fast and slow cores and where the game's threads were put, from the run's start; '' on a processor with one kind.
function Format-CoresLine($Cores) {
    if (-not $Cores) { return '' }
    $kinds = "$($Cores.Fast) fast, $($Cores.Slow) slow$(if ($Cores.LowPower -gt 0) { ", $($Cores.LowPower) low-power" })"
    $where = switch ($Cores.Mode) {
        'Fast' { if ($Cores['JobRoom']) { 'the game''s job and background threads could use the slow ones too, its others were held to the fast ones'; break }
            'the game was held to the fast ones (idle slow cores in the CPU line are no spare room for it)' }
        'Hybrid' { 'the game used fast and slow ones' }
        'Title' { 'the game used the console''s own placement' }
        default { 'Windows placed the game''s threads' }
    }
    $tight = if ($Cores.Mode -eq 'Fast' -and -not $Cores['JobRoom'] -and $Cores.FastProcessors -gt 0 -and $Cores.FastProcessors -lt 10) {
        "; they offer $($Cores.FastProcessors) threads, the game can use about 10: XIAOHU_HYBRID_JOB_ROOM=1 in victory-settings.txt is an untested try"
    } else { '' }
    "$kinds; $where$tight"
}

function Get-ReportLines([string]$LogPath, [string]$Game, [int]$OverrideWinBuild = 0, [string]$OverrideCardName = '', [string]$OverrideDriver = '', [string]$OverrideShaderBuildDir = '') {
    $out = New-Object System.Collections.Generic.List[string]
    $script:ReportEndLines = 0
    $say = { param($s) if ($s) { $out.Add($s) } }
    $gb = { param($mb) ([double]$mb / 1024).ToString('0.#', $inv) }
    & $say "Xiaohu v3 run report, made $((Get-Date).ToString('yyyy-MM-dd HH:mm', $inv)) (no names or paths in it)"

    $run = $null
    if ($LogPath) { try { $run = Read-RunLog $LogPath } catch { $run = $null } }

    # This PC.
    $winDesc = ''
    $winBuild = 0
    try {
        $cv = Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion' -ErrorAction Stop
        if ("$($cv.CurrentBuild)" -match '^\d+$') { $winBuild = [int]$cv.CurrentBuild }
        $prod = "$($cv.ProductName)"; if ([int]$cv.CurrentBuild -ge 22000) { $prod = $prod -replace 'Windows 10', 'Windows 11' }
        $winDesc = "$prod $($cv.DisplayVersion), build $($cv.CurrentBuild).$($cv.UBR)"
        & $say "Windows:   $winDesc"
    }
    catch { }
    if ($OverrideWinBuild -gt 0) { $winBuild = $OverrideWinBuild }
    try {
        # (Get-ItemPropertyValue: Get-ItemProperty on this key throws under pwsh 7, a value there it cannot cast.)
        $cpu = "$(Get-ItemPropertyValue 'HKLM:\HARDWARE\DESCRIPTION\System\CentralProcessor\0' -Name ProcessorNameString -ErrorAction Stop)".Trim() -replace '\s+', ' '
        & $say "Processor: $cpu, $([Environment]::ProcessorCount) threads"
    }
    catch { }
    $checks = $false
    try { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); $checks = [bool](Get-Command Get-LaunchReadings -ErrorAction SilentlyContinue) } catch { }
    $winEnv = Get-WindowsGameEnv
    $powerEmitted = $false
    if ($checks) {
        try {
            $r = Get-LaunchReadings $Game ''
            if ($r.RamMB -gt 0) { & $say "Memory:    RAM $(& $gb $r.RamMB) GB; RAM and page files together (commit limit) about $(& $gb $r.CommitMB) GB" }
            $pages = @($r.PageDrives | ForEach-Object { "$($_.TrimEnd('\')) ($(& $gb $r.FreeMB[$_]) GB free)" })
            & $say "Page file: $(if ($pages.Count) { 'on ' + ($pages -join ', ') } else { 'none' })"
            $power = if ($r.OnBattery) { 'on battery' } else { 'plugged in' }
            if ($r.PowerSaver) { $power += ', power saver' }
            if ($r.EnergySaver) { $power += ', energy saver of Windows on (holds the processor back)' }
            if ($winEnv.PowerPlan) { $power += ", plan $($winEnv.PowerPlan)" }
            if ($winEnv.GameMode) { $power += "; Game Mode $($winEnv.GameMode)" }
            if ($winEnv.DefenderCfa) { $power += "; Controlled Folder Access $($winEnv.DefenderCfa)" }
            & $say "Power:     $power"
            $powerEmitted = $true
            if ($r.Microcode) { & $say "Check:     $($r.Microcode)" }
            elseif ((Get-Command Read-ProcessorIdentity -ErrorAction SilentlyContinue) -and (Get-Command Test-IntelWearingProcessor -ErrorAction SilentlyContinue)) {
                $cpuId = Read-ProcessorIdentity
                if (Test-IntelWearingProcessor $cpuId.Name $cpuId.Identifier) {
                    & $say "Microcode: $(if ([int64]$cpuId.Microcode -gt 0) { '0x{0:X}' -f [int64]$cpuId.Microcode } else { 'not readable' })"
                }
            }
            if ($r.MemoryChannel) { & $say "Check:     $($r.MemoryChannel)" }
            if ($r.SmartAppControl -eq $true) { & $say 'Check:     Smart App Control is on' }
            $h = Get-HagsState
            if ($h) { & $say "GPU scheduling (hardware-accelerated): $(@{ on = 'on'; default = 'default (on in Windows 11)'; off = 'off' }[$h])" }
        }
        catch { }
    } else {
        try {
            $os = Get-CimInstance Win32_OperatingSystem -OperationTimeoutSec 3 -ErrorAction Stop
            if ($os -and $os.TotalVisibleMemorySize -gt 0) {
                $ramMB = [int64]($os.TotalVisibleMemorySize / 1024)
                $comMB = [int64]($os.TotalVirtualMemorySize / 1024)
                & $say "Memory:    RAM $(& $gb $ramMB) GB; RAM and page files together (commit limit) about $(& $gb $comMB) GB"
            }
            $pf = @(Get-CimInstance Win32_PageFileUsage -OperationTimeoutSec 3 -ErrorAction SilentlyContinue)
            if ($pf.Count) {
                $pages = @($pf | ForEach-Object {
                    if ($_.Name -match '^([A-Za-z]:)') {
                        $drv = $Matches[1]
                        $freeStr = ''
                        try {
                            $di = [IO.DriveInfo]::new($drv)
                            if ($di.IsReady) { $freeStr = " ($(& $gb ($di.AvailableFreeSpace / 1MB)) GB free)" }
                        } catch { }
                        "$drv$freeStr"
                    }
                } | Where-Object { $_ } | Select-Object -Unique)
                if ($pages.Count) { & $say "Page file: on $($pages -join ', ')" }
            }
        }
        catch { }
    }
    try {
        $commitState = if ($null -ne $script:CommitStateOverride) { $script:CommitStateOverride } else { Get-SystemCommitState }
        $ev2004 = if ($null -ne $script:CommitEvent2004Override) {
            [string]$script:CommitEvent2004Override
        } elseif ($run -and $run.First -and $run.Last) {
            Find-ResourceExhaustionSummary $run.First.ToLocalTime() $run.Last.ToLocalTime().AddMinutes($AfterMinutes)
        } else { '' }
        if (Test-CommitPressure $commitState $run $ev2004) {
            $topCommitProcs = @(Get-TopCommitProcesses -Top 5 -MinMB 100 -Source $script:CommitProcessesOverride)
            $commitLine = Format-CommitPressureLine $commitState $run $topCommitProcs $ev2004
            if ($commitLine) { & $say "Commit:    $commitLine" }
        }
    } catch { }
    if (-not $powerEmitted) {
        $pParts = @()
        if ($winEnv.PowerPlan) { $pParts += "plan $($winEnv.PowerPlan)" }
        if ($winEnv.GameMode) { $pParts += "Game Mode $($winEnv.GameMode)" }
        if ($winEnv.DefenderCfa) { $pParts += "Controlled Folder Access $($winEnv.DefenderCfa)" }
        if ($pParts.Count -gt 0) { & $say "Power:     $($pParts -join '; ')" }
    }
    $cardName = ''
    $cardMemMB = 0
    $cardLink = $null
    try {
        # Resolve (Name, DedicatedMB, DriverVersion) atomically from the same adapter so hybrid AMD iGPU + NVIDIA
        # dGPU laptops never report the iGPU name/driver with the dGPU's VRAM.
        $loggedName = if ($run -and $run.Adapter) { $run.Adapter } elseif ($run -and $run.HostCard -and $run.HostCard -ne 'WARP') { $run.HostCard } else { '' }
        $adapterHint = if ($loggedName) { $loggedName } elseif ($run -and $run.HeaderAdapter) { $run.HeaderAdapter } elseif ($env:VICTORY_ADAPTER) { $env:VICTORY_ADAPTER } else { $env:XIAOHU_ADAPTER }
        $selected = if ($checks -and (Get-Command Get-SelectedCard -ErrorAction SilentlyContinue)) { Get-SelectedCard $adapterHint } else { $null }
        $name = ''; $mb = [int64]0; $cardDrv = ''
        if ($loggedName) {
            $name = $loggedName
            if ($selected -and $selected.Name -eq $loggedName) {
                $mb = [int64]$selected.DedicatedMB
                $cardDrv = [string]$selected.DriverVersion
            }
        } elseif ($selected -and $selected.Name) {
            $name = [string]$selected.Name
            $mb = [int64]$selected.DedicatedMB
            $cardDrv = [string]$selected.DriverVersion
        } else {
            $vc = @(Get-CimInstance Win32_VideoController -OperationTimeoutSec 3 -ErrorAction SilentlyContinue)
            $card = $vc | Where-Object { $_.Name -match 'NVIDIA|GeForce|Quadro|Radeon(?:\(TM\))?\s+(?:RX|PRO)|\bArc(?:\(TM\))?\s+(?:Pro\b|Mobile\b|[AB]\d{2,3}M?\b)' } | Select-Object -First 1
            if (-not $card) { $card = $vc | Where-Object { $_.Name -match 'NVIDIA|AMD|Radeon|Arc' } | Select-Object -First 1 }
            if ($card) { $name = $card.Name; $cardDrv = "$($card.DriverVersion)" }
        }
        $cardName = $name
        if ($mb -le 0 -and $run -and $run.LogCardMB -gt 0) { $mb = $run.LogCardMB }
        if ($mb -le 0 -and $run -and $run.StartupVramMB -gt 0) { $mb = $run.StartupVramMB }
        $cardMemMB = [int]$mb
        $regCard = Get-CardRegistryInfo $name
        $dispInfo = Get-DisplayInfo $name
        $wddmVer = if ($cardDrv) { $cardDrv } elseif ($run -and $run.StartupDriver) { $run.StartupDriver } elseif ($regCard.DriverVersion) { $regCard.DriverVersion } else { '' }
        $vendorVer = if ($wddmVer) { Format-VendorDriverVersion $name $wddmVer $regCard.RadeonVersion } else { '' }
        $drvDate = if ($regCard.DriverDate) { $regCard.DriverDate } elseif ($dispInfo.DriverDate) { $dispInfo.DriverDate } else { '' }
        $drvStr = ''
        if ($vendorVer -and $wddmVer -and $vendorVer -ne $wddmVer) {
            $drvStr = "driver $vendorVer ($wddmVer$(if ($drvDate) { ", $drvDate" }))"
        } elseif ($run -and $run.Driver) {
            $meta = @()
            if ($wddmVer) { $meta += $wddmVer }
            if ($drvDate) { $meta += $drvDate }
            $drvStr = "driver $($run.Driver)$(if ($meta.Count) { ' (' + ($meta -join ', ') + ')' })"
        } elseif ($wddmVer) {
            $drvStr = "driver $wddmVer$(if ($drvDate) { " ($drvDate)" })"
        } elseif ($drvDate) {
            $drvStr = "driver date $drvDate"
        }
        $link = if ($checks -and (Get-Command Get-CardLink -ErrorAction SilentlyContinue)) { $cardLink = Get-CardLink $name; Format-CardLink $cardLink } else { $null }
        if ($name) { & $say "Card:      $name$(if ($link -and $link.Short) { ", $($link.Short)" })$(if ($mb -gt 0) { ", $mb MB of its own memory" })$(if ($run -and $run.StartupDxgiBudgetMB -gt 0) { ", DXGI budget $($run.StartupDxgiBudgetMB) MB" })$(if ($drvStr) { ", $drvStr" })" }
        if ($link -and $link.Advice) { & $say "Card link: $($link.Advice)" }
        if ($selected -and $selected.ScreenOn -and $selected.Name -eq $name) {
            & $say "Screen:    it hangs on $($selected.ScreenOn), not on the graphics card: Windows copies every shown picture over, generated ones too. A laptop's setting for the graphics card alone (MUX, 'discrete only'), or a screen plugged into the card, saves that."
        }
        if ($checks -and (Get-Command Get-NvidiaDriverAdvice -ErrorAction SilentlyContinue)) {
            $advBuild = if ($winBuild -gt 0) { $winBuild } else { Get-WindowsBuildNumber }
            $advCard = if ($OverrideCardName) { $OverrideCardName } else { $name }
            $advDrv = ''
            if ($OverrideDriver) {
                $advDrv = $OverrideDriver
            } else {
                foreach ($cand in @(
                    $(if ($run -and $run.Driver) { [string]$run.Driver } else { '' }),
                    $(if ($run -and $run.StartupDriver) { [string]$run.StartupDriver } else { '' }),
                    [string]$cardDrv
                )) {
                    if ($cand -and (ConvertTo-NvidiaDriverVersion $cand)) { $advDrv = $cand; break }
                }
            }
            if ($advCard -and $advDrv) {
                $adv = Get-NvidiaDriverAdvice $advBuild $advCard $advDrv
                if ($adv -and $adv.ReportLine) { & $say $adv.ReportLine }
            }
        }
        $dParts = @()
        if ($dispInfo.Width -gt 0 -and $dispInfo.Height -gt 0) {
            $dParts += "$($dispInfo.Width)x$($dispInfo.Height)$(if ($dispInfo.RefreshHz -gt 0) { " @ $($dispInfo.RefreshHz) Hz" })"
        }
        if ($dispInfo.ScalingPct -gt 0) { $dParts += "scaling $($dispInfo.ScalingPct)%" }
        if ($dispInfo.Vrr) { $dParts += "VRR $($dispInfo.Vrr)" }
        if ($dispInfo.Hdr) { $dParts += "Windows HDR $($dispInfo.Hdr)" }
        if ($dParts.Count -gt 0) { & $say "Display:   $($dParts -join ', ')" }
    }
    catch { }
    $folderFlags = $null; $progFree = $null; $cacheFree = $null; $overlays = @()
    try {
        $oneDrives = @($env:OneDrive, $env:OneDriveConsumer, $env:OneDriveCommercial) | Where-Object { $_ }
        $folderFlags = Test-ProtectedOrSyncedFolder $repo $oneDrives
        $progFree = Get-DriveFreeGB $repo
        $cacheHint = if ($env:XIAOHU_CACHE_DIR) { $env:XIAOHU_CACHE_DIR } elseif ($env:VICTORY_HOME) { $env:VICTORY_HOME } elseif ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { '' }
        $cacheFree = Get-DriveFreeGB $cacheHint
        $folderLine = Format-FolderLine $folderFlags $progFree $cacheFree
        if ($folderLine) { & $say "Folder:    $folderLine" }
    } catch { }
    try {
        $overlays = @(Get-MatchingOverlays @(Get-Process -ErrorAction SilentlyContinue | ForEach-Object { $_.ProcessName }))
        if ($overlays.Count -gt 0) { & $say "Overlays:  $($overlays -join ', ')" }
        if ($run -and $run.Guests) { & $say "In game:   other programs' DLLs in the game's process: $($run.Guests -join ', ')" }
    } catch { }
    try {
        $ver = Get-ForkVersion
        $build = if ($run -and $run.Header -match 'build=(\S+)') { $Matches[1] } elseif ($run -and $run.BuildProfile) { $run.BuildProfile } else { 'release' }
        $exeCands = @(
            (Join-Path $repo "target\$build\victory.exe"),
            (Join-Path $repo "target\$build\victory.exe")
        )
        if ($build -ne 'release') {
            $exeCands += @(
                (Join-Path $repo 'target\release\victory.exe'),
                (Join-Path $repo 'target\release\victory.exe')
            )
        }
        $exeCands += @((Join-Path $repo 'victory.exe'), (Join-Path $repo 'victory.exe'))
        $exeFound = $exeCands | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf -ErrorAction SilentlyContinue } | Select-Object -First 1
        $exeName = if ($exeFound) { Split-Path -Leaf $exeFound } else { '' }
        $hash = if ($exeFound) { (Get-FileHash -LiteralPath $exeFound -Algorithm SHA256).Hash.Substring(0, 8) } else { '' }
        $logBuild = if ($run -and $run.BuildRev) { ", log build $($run.BuildRev)$(if ($run.BuildProfile) { " ($($run.BuildProfile))" })" } else { '' }
        if ($ver -or $hash -or $logBuild) { & $say "Fork:      $(if ($ver) { $ver } else { 'version not known' })$(if ($hash) { ", $exeName SHA-256 $hash" })$logBuild" }
    }
    catch { }
    $sbDataForCauses = $null
    try {
        $sbDir = if ($OverrideShaderBuildDir) { $OverrideShaderBuildDir } else { $script:ShaderBuildDirOverride }
        $sbLogPath = if ($sbDir) { Find-ShaderBuildLog -SearchDirs @($sbDir) } else { Find-ShaderBuildLog }
        if ($sbLogPath) {
            $sbData = Read-ShaderBuildLog $sbLogPath
            if ($sbData) {
                $effCard = if ($OverrideCardName) { $OverrideCardName } else { $cardName }
                foreach ($sbLine in @(Format-ShaderBuildReportLines $sbData $effCard $run)) {
                    & $say $sbLine
                }
                $sameFolder = $false
                if ($LogPath) {
                    try {
                        $sameFolder = ([IO.Path]::GetFullPath([IO.Path]::GetDirectoryName($sbLogPath))).Equals([IO.Path]::GetFullPath([IO.Path]::GetDirectoryName($LogPath)), [StringComparison]::OrdinalIgnoreCase)
                    } catch { }
                }
                if (-not $LogPath -or $sameFolder) { $sbDataForCauses = $sbData }
            }
        }
    }
    catch { }

    # The run.
    if (-not $LogPath) {
        & $say 'Run log:   none found (start the game once through Xiaohu-Launcher.cmd or PLAY_FRAMEGEN.cmd).'
        $pc0 = @(Get-PlainCauses $null $cardMemMB $sbDataForCauses $false)
        if ($pc0.Count -gt 0 -and $out.Count -ge 1) { $out.InsertRange(1, [string[]]$pc0) }
        return $out
    }
    if (-not $run) { & $say 'Run log:   could not be read.'; return $out }
    # Each line on its own: one that fails is left out, the others still come.
    $from = $null; $to = $null; $next = $null
    try {
        $item = Get-Item -LiteralPath $LogPath
        $from = if ($run.First) { $run.First.ToLocalTime() } else { Get-LogStart $item }
        $to = if ($run.Last) { $run.Last.ToLocalTime() } else { $item.LastWriteTime }
        & $say "Run:       $($from.ToString('yyyy-MM-dd HH:mm', $inv)) to $($to.ToString('HH:mm', $inv)) ($(($to - $from).TotalMinutes.ToString('0', $inv)) min), log $($item.Name)"
    }
    catch { }
    try {
        $mode = Format-RunModeLine $run
        if ($mode) { & $say "Mode:      $mode" }
        if ($run.Card12Profile) { & $say "Launcher:  12 GB profile: $($run.Card12Profile)" }
        elseif ($run.Header -match '\bcard12=on\b') { & $say 'Launcher:  12 GB profile: on' }
    } catch { }
    try {
        $pic = Format-PictureLine $run
        if ($pic) { & $say "Picture:   $pic" }
    } catch { }
    try {
        $rtLine = Format-RayTracingLine $run
        if ($rtLine) { & $say "Ray tracing: $rtLine" }
    } catch { }
    try {
        $profLine = Format-ProfileLine $run
        if ($profLine) { & $say "Profile:   $profLine" }
    } catch { }
    try {
        $latLine = Format-LatencyLine $run
        if ($latLine) { & $say "Latency:   $latLine" }
    } catch { }
    try {
        $inpLine = Format-InputLine $run
        if ($inpLine) { & $say "Input:     $inpLine" }
    } catch { }
    try {
        $shLine = Format-ShadersLine $run
        if ($shLine) { & $say "Shaders:   $shLine" }
    } catch { }
    try {
        $modLine = Format-ModsLine $run
        if ($modLine) { & $say "Mods:      $modLine" }
    } catch { }
    try {
        $cfLine = Format-CpuFastLine $run
        if ($cfLine) { & $say "CPU fast:  $cfLine" }
    } catch { }
    try {
        $wLine = Format-WeatherLine $run
        if ($wLine) { & $say "Weather:   $wLine" }
    } catch { }
    try {
        $coresLine = Format-CoresLine $run.Cores
        if ($coresLine) { & $say "Cores:     $coresLine" }
        if ($run.TopologySummary) { & $say "CPU placement at startup: $($run.TopologySummary)" }
        if ($run.HitchSamples) { & $say "Hitch explainer: $($run.HitchSamples) recorded; longest interval (subsystem thread times overlap): $($run.HitchFields)" }
        $swLine = Format-RunSwitchesLine $run
        if ($swLine) { & $say "Switches:  $swLine" }
    } catch { }
    try {
        $chgLine = Format-ChangedLine $run
        if ($chgLine) { & $say "Changed:   $chgLine" }
    } catch { }
    try {
        $titleLine = Format-TitleLine $run
        if ($titleLine) { & $say "Title:     $titleLine" }
    } catch { }
    try {
        $settingsLine = Get-SettingsSummary $run
        if ($settingsLine) { & $say "Settings:  $settingsLine" }
    } catch { }
    if ($run.Playthrough) { & $say "Playing:   $($run.Playthrough)" }
    try {
        if ($run.AudioEndpoint -or $run.AudioStalled) {
            $aName = Format-SoundDevice $run.AudioEndpoint
            $aState = if ($run.AudioFallback) { 'STALLED -> switched to null sink (select active speakers/headphones in Windows)' }
                elseif ($run.AudioStalled) { 'STALLED (0 frames consumed; select active speakers/headphones in Windows)' }
                elseif ($run.AudioCameBack -gt 0) { "ok; stood still $($run.AudioCameBack)x and came back" }
                else { 'ok' }
            if ($run.AudioDry -gt 0) { $aState += "; ran dry $($run.AudioDry)x, $($run.AudioDryMs) ms in all; the longest: $($run.AudioDryWhy)" }
            if ($run.AudioLateVoices -gt 0) { $aState += "; decoder late $($run.AudioLateVoices)x" }
            if ($run.AudioCutVoices -gt 0) { $aState += "; single sounds cut $($run.AudioCutVoices)x" }
            & $say "Audio:     $aName ($aState)"
        }
    } catch { }
    try {
        if ($run.EffectiveSwitches) { & $say "Config:    $($run.EffectiveSwitches)" }
    } catch { }
    if ($run.World) {
        $after = 0.0
        try {
            & $say "World:     shown $([int]($run.World - $run.First).TotalSeconds) s after the start"
            $after = ($run.Last - $run.World).TotalMinutes
        }
        catch { }
        try {
            $fpsSamples = if ($run.Fps.Count -gt 0) { $run.Fps } else { $run.HostFps }
            $fps = Get-Median $fpsSamples
            if ($null -ne $fps) {
                $shown = Get-Median $run.Shown
                $shownText = if ($null -ne $shown) { "$($shown.ToString('0.0', $inv)) shown (frame generation)" } elseif ($run.FgOn) { 'shown not measured' } else { 'the same shown (no frame generation)' }
                $medMs = Get-Median $run.MedianMs; $p95Ms = Get-Median $run.P95Ms; $p99Ms = Get-Median $run.P99Ms
                $msTail = if ($null -ne $medMs -and $null -ne $p99Ms) { " (median $($medMs.ToString('0.0', $inv)) ms, p95 $($p95Ms.ToString('0.0', $inv)), p99 $($p99Ms.ToString('0.0', $inv)))" } else { '' }
                & $say "Frames:    median $($fps.ToString('0.0', $inv)) rendered a second, $shownText$msTail, over $($after.ToString('0.0', $inv)) min in the world"
                if ($run.HasFrameTimeCounts) {
                    $per = if ($after -gt 0.1) { ($run.Over50 / $after).ToString('0.0', $inv) } else { "$($run.Over50)" }
                    $microPart = if ($run.HasHealth) { "33-50ms: $($run.Micro33To50) (>33ms: $($run.Over33)); " } else { '' }
                    $over100Part = if ($run.Over100 -gt 0 -or $run.HasHealth) { ", $($run.Over100) over 100 ms" } else { '' }
                    & $say "Slow:      $microPart$per frames over 50 ms a minute ($($run.Over50) in all$over100Part); the longest $($run.Longest.ToString('0', $inv)) ms"
                } elseif ($run.Longest -gt 0.0) {
                    $stepP95 = Get-Median $run.StepP95Ms
                    $stepTail = if ($null -ne $stepP95) { "; frame-to-frame step p95 $($stepP95.ToString('0.0', $inv)) ms, max $($run.StepMaxMs.ToString('0.0', $inv)) ms" } else { '' }
                    & $say "Slow:      longest $($run.Longest.ToString('0', $inv)) ms$stepTail"
                }
            }
        }
        catch { }
        try {
            $d = Get-Median $run.Dropped; $di = Get-Median $run.DroppedIndirect
            if ($null -ne $d) { & $say "Dropped:   draws a frame without a pipeline: median $($d.ToString('0.#', $inv)), the most $(([double]($run.Dropped | Measure-Object -Maximum).Maximum).ToString('0.#', $inv)); indirect: median $(([double]$di).ToString('0.#', $inv))$(if ($run.RaylessOut) { ' (nothing is missing: with ray tracing off this card leaves out the programs for what rays hit, and they are counted here)' })" }
        }
        catch { }
    }
    elseif ($run.InfoLines -eq 0 -and ($run.WarnLines -gt 0 -or $run.Errors -gt 0 -or $run.LogLevelHint -match '^(warn|error|off)$')) {
        & $say 'World:     not measurable (0 INFO lines in log; VICTORY_LOG=warn/error suppressed 5-second frame stats)'
    }
    else { & $say 'World:     not reached in this log (no 5-second line with 1000 draws or more)' }
    try {
        $fwParts = @()
        $gfxMed = Get-Median $run.CardGfxMs; $cmpMed = Get-Median $run.CardCmpMs
        if ($null -ne $gfxMed) { $fwParts += "card gfx $($gfxMed.ToString('0.0', $inv)) ms / cmp $(if ($null -ne $cmpMed) { $cmpMed.ToString('0.0', $inv) } else { '0.0' }) ms" }
        $slpMed = Get-Median $run.FwSleepMs
        if ($null -ne $slpMed) {
            $topNote = if ($run.FwSleepTop) { ", top $($run.FwSleepTop)" } else { '' }
            $fwParts += "title Sleep $($slpMed.ToString('0.00', $inv)) ms/frame ($($run.FwSleepPlaces) places$topNote)"
        }
        $execMed = Get-Median $run.FwExecMs; $presMed = Get-Median $run.FwPresentMs; $evMed = Get-Median $run.FwEventSleepMs
        if ($null -ne $execMed -or $null -ne $presMed -or $null -ne $evMed -or $run.FwFenceMaxMs -gt 0) {
            $ly = @()
            if ($null -ne $execMed) { $ly += "exec $($execMed.ToString('0.00', $inv)) ms" }
            if ($null -ne $presMed) { $ly += "present $($presMed.ToString('0.00', $inv)) ms" }
            if ($null -ne $evMed) { $ly += "event sleep $($evMed.ToString('0.00', $inv)) ms" }
            if ($run.FwFenceMaxMs -gt 0) { $ly += "fence max $($run.FwFenceMaxMs.ToString('0.0', $inv)) ms" }
            $fwParts += "layer: $($ly -join ', ')"
        }
        if ($fwParts.Count -gt 0) { & $say "FrameWait: $($fwParts -join '; ')" }
    } catch { }
    try {
        $hitchPool = @(if ($run.WorldHitches.Count -gt 0) { $run.WorldHitches } else { $run.AllHitches })
        if ($hitchPool.Count -gt 0) {
            $top3 = @($hitchPool | Sort-Object Ms -Descending | Select-Object -First 3 | ForEach-Object { Format-HitchCause $_.Msg $_.Ms })
            & $say "Hitches:   top $(if ($run.WorldHitches.Count -gt 0) { 'world' } else { 'run' }): $($top3 -join ' | ')"
        }
    } catch { }
    try {
        if ($run.CpuSecs -gt 0 -or $null -ne $run.MinIdleCores) {
            $cpuParts = @("min idle $($run.MinIdleCores.ToString('0.00', $inv))/$($run.TotalCores.ToString('0.#', $inv)) cores", "max bg steal $($run.MaxBgSteal.ToString('0.00', $inv)) cores")
            if ($run.CpuSecs -gt 0) { $cpuParts += "$($run.LowIdleSecs)/$($run.CpuSecs) s under 1 idle core" }
            & $say "CPU:       $($cpuParts -join '; ')"
        }
    } catch { }
    try {
        if ($run.CpuLacks -or $run.CpuPatched -or $run.InsnPeakRate -gt 0) {
            $emParts = @()
            if ($run.CpuLacks) { $emParts += "this processor lacks: $($run.CpuLacks)" }
            if ($run.CpuPatched) { $emParts += "patched ahead of time: $($run.CpuPatched)" }
            elseif ($run.CpuLacks) { $emParts += 'patched ahead of time: none' }
            if ($run.InsnPeakRate -gt 0) { $emParts += $run.InsnPeakLine }
            else { $emParts += 'emulated by exception: 0 a second' }
            & $say "Emulated:  $($emParts -join '; ')"
        }
    } catch { }
    try {
        $fgParts = @()
        if ($run.UpscalerNote) { $fgParts += "upscaler=$($run.UpscalerNote)" }
        if ($run.FgChosen) {
            if ($run.FgRequested -and $run.FgRequested -ne 'v3') { $fgParts += "$($run.FgChosen) (requested=$($run.FgRequested), reason=$($run.FgReason))" }
            else { $fgParts += "$($run.FgChosen)" }
        }
        elseif ($run.FgOn) { $fgParts += 'active' }
        elseif ($run.VfgNote) { $fgParts += "VFG ($($run.VfgNote))" }
        elseif ($run.FsrNote) { $fgParts += "FSR 3 ($($run.FsrNote))" }
        if ($null -ne $run.ReflexActive -or $null -ne $run.PclActive) {
            $rStr = if ($null -eq $run.ReflexActive) { '?' } elseif ($run.ReflexActive) { if ($run.ReflexBoost) { 'on+boost' } else { 'on' } } else { "off$(if ($run.ReflexCode) { " (code $($run.ReflexCode))" })" }
            if ($null -ne $run.PclActive) {
                $pStr = if ($run.PclActive) { 'on' } else { 'off' }
                $fgParts += "Reflex=$rStr PCL=$pStr"
            } else {
                $fgParts += "Reflex=$rStr"
            }
        }
        if ($run.AntiLag2Status) { $fgParts += "Anti-Lag 2=$($run.AntiLag2Status)" }
        if ($run.FgStatusLast -and $run.FgStatusLast -ne '0x0') { $fgParts += "status=$($run.FgStatusLast)" }
        if ($run.FgFallback1x.Count -gt 0) { $fgParts += "1X fallback: $($run.FgFallback1x -join '; ')" }
        if ($run.FsrOn -gt 0 -or $run.FsrFailed -gt 0) { $fgParts += "FSR presents=$($run.FsrOn) on/$($run.FsrOff) off ($($run.FsrFailed) failed)" }
        if ($run.VfgGenerated -or $run.VfgNote) { $fgParts += "VFG=$(if ($run.VfgNote) { $run.VfgNote } else { 'generated' })" }
        if ($run.MvfgPasses -gt 0 -or $run.MvfgContexts -gt 0) {
            $mvParts = @()
            if ($run.MvfgPasses -gt 0) { $mvParts += "$($run.MvfgPasses) passes" }
            if ($run.MvfgContexts -gt 0) { $mvParts += "$($run.MvfgContexts) ctx" }
            $fgParts += "MVFG ($($mvParts -join ', '))"
        }
        if ($run.XiaohuFgFailRate -gt 0 -or $run.XiaohuFgNoCamRate -gt 0 -or $run.XiaohuFgNoInputsRate -gt 0 -or $run.XiaohuFgVramGuardedRate -gt 0 -or $run.FgVramGuardedWarnCount -gt 0) {
            $diagParts = @()
            if ($run.XiaohuFgFailRate -gt 0) { $diagParts += "fail $($run.XiaohuFgFailRate.ToString('0.00', $inv))/f" }
            if ($run.XiaohuFgNoCamRate -gt 0) { $diagParts += "no-cam $($run.XiaohuFgNoCamRate.ToString('0.00', $inv))/f" }
            if ($run.XiaohuFgNoInputsRate -gt 0) { $diagParts += "no-in $($run.XiaohuFgNoInputsRate.ToString('0.00', $inv))/f" }
            if ($run.XiaohuFgVramGuardedRate -gt 0) { $diagParts += "vram-guard $($run.XiaohuFgVramGuardedRate.ToString('0.00', $inv))/f" }
            elseif ($run.FgVramGuardedWarnCount -gt 0) { $diagParts += "vram-guard $($run.FgVramGuardedWarnCount)x" }
            $fgParts += "diag: $($diagParts -join ', ')"
        }
        $effectiveFgDrops = [math]::Max($run.FgDropsTotal, $run.FgSilentDrops)
        $effectiveFgSkipped = [math]::Max($run.FgSkippedGenTotal, $effectiveFgDrops)
        if ($effectiveFgDrops -gt 0 -or $effectiveFgSkipped -gt 0 -or $run.FgUntaggedTotal -gt 0 -or $run.FgOn) {
            $dropDetail = "gen-frame drops=$effectiveFgDrops"
            if ($run.FgUntaggedTotal -gt 0) { $dropDetail += " (untagged=$($run.FgUntaggedTotal))" }
            if ($run.FgSilentDrops -gt $run.FgDropsTotal) { $dropDetail += " (silent/VRAM=$($run.FgSilentDrops))" }
            if ($effectiveFgSkipped -gt $effectiveFgDrops) { $dropDetail += " (skipped_gen=$effectiveFgSkipped)" }
            $fgParts += $dropDetail
        }
        if ($fgParts.Count -gt 0) { & $say "FrameGen:  $($fgParts -join '; ')" }
    } catch { }
    try {
        $cacheParts = @()
        if ($run.ShaderKey) { $cacheParts += "key=$($run.ShaderKey)" }
        if ($run.PipeBlobFolder) { $cacheParts += "blobs=$($run.PipeBlobFolder)" }
        if ($run.HasShaderCounts) { $cacheParts += "shaders=$($run.ShadersWarm) warm/$($run.ShadersCold) cold" }
        if ($run.ShaderCacheNote) { $cacheParts += "shader-cache=$($run.ShaderCacheNote)" }
        if ($run.HasPipeCounts) { $cacheParts += "pipelines=$($run.PipesLib) lib/$($run.PipesMade) made" }
        if ($run.PipeLibStatus) { $cacheParts += "host-pipelines.bin=$($run.PipeLibStatus)" }
        if ($run.PipeQueuedTotal -gt 0 -and $run.PipePreloadMs -gt 0) { $cacheParts += "preload=$($run.PipeQueuedTotal) in $($run.PipePreloadMs) ms" }
        if ($cacheParts.Count -gt 0) { & $say "Cache:     $($cacheParts -join '; ')" }
    } catch { }
    if ($details) {
        if ($run.Making.Count) {
            $first = $run.Making[0]; $last = $run.Making[-1]
            $half = ($last.At - $first.At).TotalSeconds / 2
            $mid = $run.Making | Sort-Object { [math]::Abs(($_.At - $first.At).TotalSeconds - $half) } | Select-Object -First 1
            & $say "Pipelines being made (world start / middle / end): $($first.Pending) / $($mid.Pending) / $($last.Pending)"
        }
        if ($run.Library) { & $say "Library:   $($run.Library)" }
        foreach ($msg in $run.PipelineWarnings.Values) { & $say "Pipeline warning: $msg" }
        foreach ($msg in $run.PipelineDiag) { & $say "Pipeline detail: $msg" }
    }
    try {
        $vramTail = if ($run.VramPeakMB -gt 0 -and $run.VramBudgetMB -gt 0) { "; peak VRAM $($run.VramPeakMB)/$($run.VramBudgetMB) MB" } else { '' }
        $barTail = Format-Bar1Tail $run.Bar1Note $run.Bar1CvvRefused $winDesc
        & $say "Memory:    the card's memory past its budget in $($run.Budget) s of the run; $($run.Oom) pipelines refused for want of memory (0x8007000E)$vramTail$barTail"
        if ((Test-ReportVramPoolsEnabled) -and $run.VramPoolsTop) {
            $vpParts = @("card $($run.VramPoolsCardMB) MB ($($run.VramPoolsTop))")
            if ($null -ne $run.VramPoolsFreeMB) { $vpParts += "free heaps $($run.VramPoolsFreeMB) MB" }
            if ($null -ne $run.VramPoolsUnnamedMB) { $vpParts += "unnamed/driver $($run.VramPoolsUnnamedMB) MB" }
            $vpAt = if ($run.VramPoolsSysUsedMB -gt 0 -and $run.VramPoolsSysBudgetMB -gt 0) { " (at $($run.VramPoolsSysUsedMB)/$($run.VramPoolsSysBudgetMB) MB)" } else { '' }
            & $say "VRAM pools: $($vpParts -join '; ')$vpAt"
        }
    } catch { }
    try {
        $rmParts = @()
        if ($run.RamWsPeak -gt 0) {
            $avMin = if ($run.AvailRamMin -lt [int64]::MaxValue) { ", min avail $($run.AvailRamMin) MB" } else { '' }
            $privStr = if ($run.RamPrivLast -gt 0) { ", priv $($run.RamPrivLast) MB" } else { '' }
            $rmParts += "RAM peak $($run.RamWsPeak) MB / settled $($run.RamWsLast) MB$privStr$avMin"
        }
        if ($run.PageFaultsTotal -gt 0) { $rmParts += "page faults $($run.PageFaultsTotal) (max +$($run.PageFaultsPeakDelta)/10s)" }
        if ($run.HasUnsized) {
            $sb = if ($run.StreamBound) { ", STREAM_BOUND=$($run.StreamBound)" } else { '' }
            $rmParts += "unsized windows peak $($run.UnsizedWinPeak) ($($run.UnsizedWinPeakMB) MB), settled $($run.UnsizedWinLast) ($($run.UnsizedWinLastMB) MB)$sb"
        }
        if ($run.MakeResidentCount -gt 0) {
            $rmParts += "MakeResident $($run.MakeResidentCount) ($($run.MakeResidentMs.ToString('0.0', $inv)) ms, max $($run.MakeResidentMaxMs.ToString('0.0', $inv)) ms)"
        }
        if ($rmParts.Count -gt 0) { & $say "RAM/Win:   $($rmParts -join '; ')" }
    } catch { }
    try {
        if ($run.RtSeen -or $run.HwRtSwitch -eq '1') {
            $rtParts = @()
            if ($run.RtInit) { $rtParts += $run.RtInit }
            elseif ($run.RtReason) { $rtParts += $run.RtReason }
            elseif ($run.HwRtSwitch -eq '1') { $rtParts += 'VICTORY_HW_RT=1' }
            if ($run.RtInit -and $run.RtReason) { $rtParts += $run.RtReason }
            if ($run.RtBlasLive -gt 0 -or $run.RtBlasMB -gt 0) {
                $bBud = if ($run.RtBlasBudgetMB -gt 0) { "/$($run.RtBlasBudgetMB) MB" } else { ' MB' }
                $rtParts += "BLAS live $($run.RtBlasLive) ($($run.RtBlasMB)$bBud)"
            }
            if ($run.RtEvicted -gt 0) { $rtParts += "evicted $($run.RtEvicted)$(if ($run.RtEvictedMB -gt 0) { " ($($run.RtEvictedMB) MB)" })" }
            if ($run.RtRefitDeferred -gt 0 -or $run.RtBacklogFrames -gt 0 -or $run.RtWaitingNow -gt 0) {
                $rtParts += "backlog: refits deferred $($run.RtRefitDeferred), builds deferred $($run.RtBuildDeferred), waiting $($run.RtWaitingNow) ($($run.RtBacklogFrames) frames)"
            }
            if ($run.RtSwitches.Count -gt 0) { $rtParts += "switches: $($run.RtSwitches -join ' ')" }
            & $say "RayTrace:  $($rtParts -join '; ')"
            $rtRefusedN = [math]::Max($run.Oom, $run.RtRefusedWarn)
            if ($run.RtDefaultOn -and $rtRefusedN -gt 0) {
                & $say "RayTrace:  ray tracing was on by default on this card and $rtRefusedN pipelines were refused: turn it off in the F1 menu"
            }
        }
    } catch { }
    try {
        if ($run.FlickerSeen) {
            if ($run.FlickerSummaryLast) { & $say "Flicker:   $($run.FlickerSummaryLast)" }
            else { & $say "Flicker:   VICTORY_FLICKER_TRACE enabled (no ranked hazards logged)" }
            $topFl = @($run.FlickerTop.Values | Sort-Object Score -Descending | Select-Object -First 5)
            $ri = 0
            foreach ($tf in $topFl) {
                $ri++
                & $say "           #$ri $($tf.Line)"
            }
        }
    } catch { }
    try {
        & $say "Errors:    $($run.Errors) ERROR lines$(if ($run.Errors) { '; distinct kinds:' })"
        foreach ($e in $run.FirstErrors) { & $say "           $e" }
    }
    catch { }
    try {
        & $say "Warnings:  $($run.Warnings) WARN lines ($($run.UniqueWarnings) unique$(if ($run.LastWarnings.Count) { '; last 5 unique:' }))"
        foreach ($w in $run.LastWarnings) { & $say "           $w" }
    }
    catch { }
    try {
        $why = @()
        if ($run.Stall) { $why += "card stall evidence written ($($run.Stall) lines)" }
        if ($run.NoProgress) { $why += "$($run.NoProgress) lines of a fence with no progress" }
        & $say "Stall:     $(if ($why) { ($why -join ', ') + ': the card stopped answering' } else { 'no card stall evidence' })"
    }
    catch { }
    $sysCardReset = $false
    try {
        if ($from -and $to) {
            # From the run's start to $AfterMinutes after its end (an unclean restart after a stall is logged at the
            # next start, minutes later), but not past the start of the next run's log.
            $until = $to.AddMinutes($AfterMinutes)
            $span = "from the start to $AfterMinutes min after the end"
            try {
                $next = Get-NextRunStart $LogPath $to
                if ($next -and $next -lt $until) { $until = $next; $span = "from the start to the next run ($([int]($until - $to).TotalMinutes) min after the end)" }
            }
            catch { }
            # Graphics driver errors, a driver that stopped responding and recovered, and unclean restarts.
            $asks = @(
                @{ LogName = 'System'; ProviderName = 'nvlddmkm'; Level = @(1, 2, 3) },
                @{ LogName = 'System'; ProviderName = 'Display'; Id = 4101 },
                @{ LogName = 'System'; ProviderName = 'Microsoft-Windows-Kernel-Power'; Id = 41 },
                @{ LogName = 'System'; ProviderName = 'EventLog'; Id = 6008 })
            $ev = @(); $full = $false
            foreach ($a in $asks) {
                try {
                    $a.StartTime = $from; $a.EndTime = $until
                    $got = @(Get-WinEvent -FilterHashtable $a -MaxEvents 200 -ErrorAction Stop)
                    if ($got.Count -ge 200) { $full = $true }
                    $ev += $got
                }
                catch { }
            }
            if ($ev.Count) {
                if (@($ev | Where-Object { $_.ProviderName -eq 'Display' -and $_.Id -eq 4101 }).Count -gt 0) { $sysCardReset = $true }
                $first = $ev | Sort-Object TimeCreated | Select-Object -First 1
                # The driver's own text (nvlddmkm, Display); the restarts are said in words.
                $text = @()
                if ($first.ProviderName -in @('nvlddmkm', 'Display')) {
                    $text = @($first.Properties | ForEach-Object { "$($_.Value)" } | Where-Object { $_ -and $_ -notmatch '^\\Device\\' -and $_ -notmatch '^(True|False)$' -and $_ -match '[A-Za-z]{3}' } | Select-Object -First 1)
                }
                elseif ($first.Id -eq 41) { $text = @('the PC restarted without shutting down cleanly') }
                elseif ($first.Id -eq 6008) { $text = @('the previous shutdown was unexpected') }
                $clean = if (-not $text) { '' } elseif ($first.ProviderName -in @('nvlddmkm', 'Display')) { Format-DriverText (($text[0] -replace '\s+', ' ').Trim()) } else { $text[0] }
                $short = @{ 'nvlddmkm' = 'nvlddmkm'; 'Display' = 'Display'; 'Microsoft-Windows-Kernel-Power' = 'Kernel-Power'; 'EventLog' = 'EventLog' }
                $ids = ($ev | Group-Object ProviderName, Id | ForEach-Object { "$($short[$_.Group[0].ProviderName]) $($_.Group[0].Id) x$($_.Count)" }) -join ', '
                & $say "Driver:    $(if ($full) { '200 or more' } else { $ev.Count }) graphics driver errors or unclean restarts (System log) $span`: $ids; the first at $($first.TimeCreated.ToString('HH:mm:ss', $inv))$(if ($clean) { ": $clean" })"
            }
            else { & $say "Driver:    no graphics driver errors or unclean restarts (System log) $span" }
        }
    }
    catch { }
    $endFrom = $out.Count
    if ($details) {
        $crash = Get-RunCrash $from $to $next
        foreach ($line in (Get-FailureLines $run $crash $build $prod $from $to $next)) { & $say $line }
    }
    try {
        $hintsLine = Get-VerdictHints $run $folderFlags $overlays $progFree $cacheFree
        if ($hintsLine) { & $say "Verdict hints: $hintsLine" }
    } catch { }
    $script:ReportEndLines = $out.Count - $endFrom
    try {
        $barOff = "$($run.HostCard)" -match 'RTX [345]0\d0' -and (Format-Bar1Tail $run.Bar1Note $run.Bar1CvvRefused $winDesc) -like '*turn on Resizable BAR*'
        $plainCauses = if (Test-NewsLog $run) {
            @(Format-PlayerFindings (Get-PlayerFindings $run $cardMemMB $sbDataForCauses $sysCardReset $cardLink $barOff)) + @(Format-NewsNumbers $run $cardLink)
        } else { @(Get-PlainCauses $run $cardMemMB $sbDataForCauses $sysCardReset) }
        if ($plainCauses.Count -gt 0 -and $out.Count -ge 1) {
            $out.InsertRange(1, [string[]]$plainCauses)
        }
    } catch { }
    return $out
}

# At most $Most lines and the $End last ones, which say how the run failed (its crash, the verdict, the log's own last
# lines): those are never cut, the lines before them are.
function Limit-ReportLines([string[]]$Lines, [int]$Most, [int]$End) {
    $body = $Lines.Count - $End
    if ($body -le $Most) { return $Lines }
    $Lines | Select-Object -First ($Most - 1)
    "           ($($body - $Most + 1) lines left out here)"
    $Lines | Select-Object -Last $End
}

# Which engine's run stands first in the report ('native' or 'classic'), whether Classic is what ran last, and the line that says so.
# $Noted: the player's choice, where that engine can start ('' for none). $NativeAt, $ClassicAt: when the newest log of each was last
# written ($null for none). The chosen engine's run comes first, also where the other one ran after it; without a choice the newest does.
function Get-ReportOrder([string]$Noted, $NativeAt, $ClassicAt) {
    $classicRan = $ClassicAt -and (-not $NativeAt -or $ClassicAt -ge $NativeAt)
    if (-not $NativeAt -or -not $ClassicAt) { return @{ First = $(if ($NativeAt) { 'native' } else { 'classic' }); ClassicRan = [bool]$classicRan; Says = '' } }
    $names = @{ native = 'Native'; classic = 'Classic' }
    $ran = if ($classicRan) { 'classic' } else { 'native' }
    $first = if ($Noted -in 'native', 'classic') { $Noted } else { $ran }
    $at = { param($t) ([datetime]$t).ToString('yyyy-MM-dd HH:mm', $inv) }
    $both = if ($classicRan) { "Classic, $(& $at $ClassicAt) (Native: $(& $at $NativeAt))" } else { "Native, $(& $at $NativeAt) (Classic: $(& $at $ClassicAt))" }
    $why = if ($Noted -eq $first) { 'the engine that is chosen' } else { 'what ran last' }
    return @{ First = $first; ClassicRan = [bool]$classicRan; Says = "Last run:  $both. First below: $($names[$first]), $why." }
}
$ClassicPreparesLine = 'Preparing: preparing textures or the world does not help Classic. Only Native reads them. (Prepare shaders is something else: Classic uses that.)'

function Invoke-Report {
    $games = @($GameDir, $env:VICTORY_GAME_DIR)
    try {
        $txt = Join-Path $repo 'game_dir.txt'
        if (Test-Path -LiteralPath $txt) { $games += "$(Get-Content -LiteralPath $txt -Encoding UTF8 -TotalCount 1)".Trim().Trim('"') }
    }
    catch { }
    $path = if ($Log) { $Log } else { Find-RunLog }
    # The game's folder the run had, from the log's first line (-Exe '...' or VICTORY_MENU_ARGS=play '...').
    try {
        if ($path) {
            $rd = New-Object IO.StreamReader((New-Object IO.FileStream($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]'ReadWrite, Delete')), [Text.Encoding]::UTF8)
            try { $l = $rd.ReadLine() } finally { $rd.Dispose() }
            $exeFromLog = Get-HeaderExePath $l
            if ($exeFromLog) { $games += [IO.Path]::GetDirectoryName($exeFromLog) }
        }
    }
    catch { }
    $games = @($games | Where-Object { "$_".Trim() } | Select-Object -Unique)
    $ctx = New-PrivacyContext $games $script:ExtraNames
    $game =$games | Where-Object { try { Test-Path -LiteralPath $_ } catch { $false } } | Select-Object -First 1
    # Cleaned first, then cut to length (a cut inside a path would hide it from the rules).
    $made = @(Get-ReportLines $path "$game")
    # (The findings and their numbers come on top of the lines a report always had.)
    $most = if ($made -contains 'Numbers for us:') { 90 } else { 70 }
    $lines = @(Limit-ReportLines $made $most $script:ReportEndLines | ForEach-Object {
            $p = Protect-Text $_ $ctx
            if ($p -match '^(Tail: |Panic: |Launcher: |Library: |Pipeline warning: |Pipeline detail: )' -and $p.Length -gt 160) { $p.Substring(0,157) + '...' }
            elseif ($p -match '^(GPU fault: |Config: |Commit: |Hitches: |FrameWait: |Compiling: |Calling: |Last creation: )' -and $p.Length -gt 240) { $p.Substring(0,237) + '...' }
            elseif ($p -and $p.StartsWith('           ') -and $p.Length -gt 120) { $p.Substring(0, 117) + '...' } else { $p }
        } | Where-Object { $null -ne $_ })
    # The second engine's part, cleaned by the same rules, and cut only after that. (Not where one log was asked for.)
    try {
        if (-not $Log -and (Get-Command Get-NativeReportLines -ErrorAction SilentlyContinue)) {
            $menu = Read-VictorySettingsMap (Join-Path $repo 'victory-settings.txt')
            $ctx.Native = $true
            $native = @(Get-NativeReportLines $menu $repo | ForEach-Object {
                    $p = Protect-Text $_ $ctx
                    if ($p -and $p.Length -gt 220) { $p.Substring(0, 217) + '...' } else { $p }
                } | Where-Object { $_ })
            $last = if ($native.Count) { @(Get-NativeLogs (Get-NativePlace $menu $repo))[0] } else { $null }
            # (Native chosen, but not there: Classic starts then, and only what ran counts.)
            $noted = Get-EngineNoted $menu
            if ($noted -eq 'native' -and -not (Get-NativeExe $repo)) { $noted = '' }
            $order = Get-ReportOrder $noted $(if ($last) { $last.LastWriteTime }) $(if ($path) { (Get-Item -LiteralPath $path -ErrorAction Stop).LastWriteTime })
            # (Behind the line that says what this is.)
            if ($order.ClassicRan) { $lines = @($lines | Select-Object -First 1) + $ClassicPreparesLine + @($lines | Select-Object -Skip 1) }
            if ($native.Count) {
                $lines = if ($order.First -eq 'native') { @($native) + '' + @('Classic, its last run:') + $lines } else { @($lines) + '' + $native }
            }
            if ($order.Says) { $lines = @($order.Says) + $lines }
        }
    } catch { }
    $lines | ForEach-Object { Write-Host $_ }
    # The names of the programs, for the player's eyes alone: in this window, not in the text that is sent.
    try {
        $most = "$(@($made -like 'Commit:*largest now: *')[0])" -replace '^.*largest now: ([^;]*).*$', '$1'
        if ($most -and -not $SelfTest -and -not [Console]::IsOutputRedirected) { Write-Host ''; Write-Host "(Only here, not in the report: the most memory now is used by $most)" }
    } catch { }
    if (-not $NoSave) {
        $text = ($lines -join "`r`n") + "`r`n"
        try {
            [IO.File]::WriteAllText((Join-Path $repo 'victory-report.txt'), $text, (New-Object Text.UTF8Encoding($false)))
            Write-Host ''
            Write-Host 'Written to victory-report.txt in this folder.'
        }
        catch { }
        try { Set-Clipboard -Value $text -ErrorAction Stop; Write-Host 'Also on the clipboard: paste it where you were asked for it.' } catch { }
        # The records of Native on a Radeon, whole.
        try {
            if (-not $Log -and (Get-Command Copy-NativeRecords -ErrorAction SilentlyContinue)) {
                $records = @(Copy-NativeRecords (Get-NativePlace (Read-VictorySettingsMap (Join-Path $repo 'victory-settings.txt')) $repo) $repo)
                if ($records.Count) {
                    Write-Host "Please send these files from this folder: victory-report.txt, $($records -join ', ')"
                }
            }
        } catch { }
    }
    return $lines
}

# ---- Self-test: names and paths come out --------------------------------------------------------------------

# Read-only last-write stamp snapshot of real settings/profile files (real USERPROFILE\AppData\Local\victory
# plus the repo's real settings/report paths). Never creates, opens, or modifies any file.
function Get-RealProfileWatchStamps([string]$RepoDir) {
    $stamps = [ordered]@{}
    $paths = New-Object System.Collections.Generic.List[string]
    foreach ($rf in @('victory-settings.txt', 'launcher.ini', 'victory-report.txt')) {
        if ($RepoDir) { $paths.Add((Join-Path $RepoDir $rf)) }
    }
    $realProfile = if ($env:USERPROFILE) { Join-Path $env:USERPROFILE 'AppData\Local\victory' } else { '' }
    if ($realProfile) {
        foreach ($pf in @('victory-settings.txt', 'bindings.ini', 'controls.txt', 'controls.custom.bak.ini', 'menu-restarted.txt')) {
            $paths.Add((Join-Path $realProfile $pf))
        }
        $dataDir = Join-Path $realProfile 'data'
        if (Test-Path -LiteralPath $dataDir -PathType Container) {
            foreach ($fi in @(Get-ChildItem -LiteralPath $dataDir -Recurse -Filter 'settings.ini' -File -ErrorAction SilentlyContinue)) {
                $paths.Add($fi.FullName)
            }
        }
    }
    foreach ($p in ($paths | Select-Object -Unique)) {
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            $fi = Get-Item -LiteralPath $p -ErrorAction SilentlyContinue
            $stamps[$p] = if ($fi) { "$($fi.LastWriteTimeUtc.Ticks)/$($fi.Length)" } else { 'missing' }
        } else {
            $stamps[$p] = 'missing'
        }
    }
    return $stamps
}

function Compare-RealProfileWatchStamps($Before, $After) {
    $diffs = New-Object System.Collections.Generic.List[string]
    $allKeys = @($Before.Keys) + @($After.Keys) | Select-Object -Unique
    foreach ($k in $allKeys) {
        $b = if ($Before.Contains($k)) { $Before[$k] } else { 'missing' }
        $a = if ($After.Contains($k)) { $After[$k] } else { 'missing' }
        if ($b -cne $a) {
            $diffs.Add("$k (before=$b, after=$a)")
        }
    }
    return , $diffs
}

# What Windows wrote about a run is in its report, whichever of its two logs is read, and what it wrote about the next
# run is not. Get-WinEvent is a made-up one here that keeps to the times it is asked for, as the real one does.
function Test-RunEventWindow([string]$Dir) {
    $start = [datetime]::SpecifyKind((Get-Date).Date.AddDays(-1).AddHours(12), 'Local')
    $end = $start.AddMinutes(10)
    $nextAt = $end.AddSeconds(30)
    $xml = '<Event><EventData><Data Name="AppName">victory.exe</Data><Data Name="ModuleName">{0}</Data><Data Name="ExceptionCode">c0000005</Data><Data Name="FaultingOffset">00000abc</Data></EventData></Event>'
    $newEvent = { param($at, $provider, $id, $module)
        $e = [pscustomobject]@{ TimeCreated = $at; ProviderName = $provider; Id = $id; Properties = @(); XmlText = ($xml -f $module) }
        $e | Add-Member ScriptMethod ToXml { $this.XmlText } -PassThru
    }
    # (Newest first, as Windows gives them.)
    $ofRun = @(
        (& $newEvent $end.AddSeconds(3) 'Application Error' 1000 'amdxc64.dll'),
        (& $newEvent $end.AddSeconds(-20) 'Display' 4101 ''),
        (& $newEvent $start.AddMinutes(-5) 'Display' 4101 ''))
    $ofNext = @(
        (& $newEvent $end.AddMinutes(12) 'EventLog' 6008 ''),
        (& $newEvent $end.AddMinutes(2) 'Application Error' 1000 'of-the-next-run.dll'))
    $restart = & $newEvent $end.AddMinutes(12) 'EventLog' 6008 ''
    $events = @()
    function Get-WinEvent($FilterHashtable) {
        $f = $FilterHashtable
        $found = @($events | Where-Object { $_.TimeCreated -ge $f.StartTime -and $_.TimeCreated -le $f.EndTime -and $_.Id -in @($f.Id) -and (-not $f.ProviderName -or $_.ProviderName -eq $f.ProviderName) })
        if (-not $found.Count) { throw 'No events were found that match the specified selection criteria.' }
        $found
    }
    # One log from its first line to its last ($null: no line of the program yet), its file made at $made.
    $write = { param($name, $from, $to, $made, [bool]$launcher, [bool]$colour)
        $path = Join-Path $Dir $name
        $esc = [string][char]27
        $rows = @()
        if ($launcher) { $rows += '# console=series-s build=release preload=False switches: VICTORY_DLSS=1' }
        foreach ($at in @($from, $to)) {
            if (-not $at) { continue }
            $stamp = $at.ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ss.ffffff', $inv) + 'Z'
            $rows += if ($colour) { "$esc[2m$stamp$esc[0m $esc[32m INFO$esc[0m $esc[2mxiaohu_gpu::dxgi$esc[0m$esc[2m:$esc[0m a line" } else { "$stamp  INFO xiaohu_gpu::dxgi: a line" }
        }
        if ($launcher -and $to) { $rows += '# xiaohu exit code: -1073741819' }
        [IO.File]::WriteAllLines($path, [string[]]$rows)
        [IO.File]::SetCreationTime($path, $made)
        [IO.File]::SetLastWriteTime($path, $(if ($to) { $to.AddSeconds(1) } else { $nextAt }))
        $path
    }
    $local = { param($at) $at.ToString('yyyyMMdd-HHmmss', $inv) }
    $utc = { param($at) $at.ToUniversalTime().ToString('yyyyMMdd-HHmmss', $inv) }
    foreach ($case in @(
            @{ Name = 'one run with two logs' },
            @{ Name = 'one run with two logs, the program''s own asked for'; Own = $true },
            @{ Name = 'one run with two logs in colour'; Colour = $true },
            @{ Name = 'the next run half a minute later'; Next = $true },
            @{ Name = 'the next run that has no line yet'; Next = $true; NoLine = $true },
            @{ Name = 'an older version with one log a run'; Next = $true; OneLog = $true },
            @{ Name = 'a copied folder'; Next = $true; Copied = $true },
            @{ Name = 'a copied folder with one run'; Copied = $true })) {
        if (Test-Path -LiteralPath $Dir) { Remove-Item -LiteralPath $Dir -Recurse -Force }
        New-Item -ItemType Directory -Force $Dir | Out-Null
        # (A copied folder: the files are made hours later, the next run's first and the run's before it last.)
        $made = { param($at, $nth) if ($case.Copied) { $end.AddHours(6).AddSeconds($nth) } else { $at } }
        $before = $start.AddMinutes(-20)
        $first = $start.AddSeconds(1)
        $null = & $write "victory-nvidia-$(& $local $before)-11.log" $before $start.AddMinutes(-1) (& $made $before 9) $true $false
        $log = & $write "victory-nvidia-$(& $local $start)-12.log" $first $end (& $made $start 5) $true ([bool]$case.Colour)
        if (-not $case.OneLog) {
            $ownLog = & $write "xiaohu-v3-$(& $utc $first)-13.log" $first $end (& $made $first 6) $false $false
            if ($case.Own) { $log = $ownLog }
        }
        if ($case.Next) {
            $line = if ($case.NoLine) { $null } else { $nextAt.AddSeconds(1) }
            $last = if ($case.NoLine) { $null } else { $end.AddMinutes(20) }
            $null = & $write "victory-nvidia-$(& $local $nextAt)-14.log" $line $last (& $made $nextAt 1) $true $false
            if (-not $case.OneLog -and -not $case.NoLine) { $null = & $write "xiaohu-v3-$(& $utc $line)-15.log" $line $last (& $made $line 2) $false $false }
            $events = @($ofNext + $ofRun)
        } else { $events = @(@($restart) + $ofRun) }
        $text = @(Get-ReportLines $log '') -join "`n"
        $want = @('Display 4101 x1', 'Application Error: amdxc64.dll, exception 0xC0000005', "the shader compiler of the card's driver crashed (amdxc64.dll)")
        $not = @('of-the-next-run.dll')
        if ($case.Next) { $want += 'from the start to the next run ('; $not += 'EventLog 6008' }
        else { $want += "from the start to $AfterMinutes min after the end", 'EventLog 6008 x1' }
        foreach ($w in $want) { if ($text.IndexOf($w) -lt 0) { throw "Windows' events, $($case.Name): '$w' is not in the report" } }
        foreach ($w in $not) { if ($text.IndexOf($w) -ge 0) { throw "Windows' events, $($case.Name): '$w' is in the report" } }
    }
    Write-Host 'ok: the report holds what Windows wrote about the run, and nothing of the next run'
}

# A report that is too long loses lines above how the run failed, never the verdict or the log's last lines.
function Test-ReportKeepsItsEnd([string]$Dir) {
    New-Item -ItemType Directory -Force $Dir | Out-Null
    $at = [datetime]::UtcNow.AddMinutes(-30)
    $st = { param($s) $at.AddSeconds($s).ToString('yyyy-MM-ddTHH:mm:ss.ffffff', $inv) + 'Z' }
    $rows = @('# console=series-s build=release preload=False switches: VICTORY_DLSS=1')
    foreach ($n in 1..60) { $rows += "$(& $st $n)  WARN xiaohu_gpu::pipeline::host: kind $n no host pipeline: made-up reason $n" }
    foreach ($n in 61..70) { $rows += "$(& $st $n) ERROR xiaohu_gpu::kind${n}: made-up error of kind $n" }
    $rows += "$(& $st 80) ERROR xiaohu_gpu::host: the very last line of the log"
    $rows += '# xiaohu exit code: -1073741819'
    $path = Join-Path $Dir 'victory-nvidia-20260101-120000-7.log'
    [IO.File]::WriteAllLines($path, [string[]]$rows)
    $saved = $script:Log, $script:GameDir, $script:NoSave
    try {
        $script:Log = $path; $script:GameDir = ''; $script:NoSave = $true
        $body = @(1..40 | ForEach-Object { "Pipeline warning: filler $_" })
        # Get-ReportLines is the shipped one, with more lines in front of the failure than a report has room for.
        $made = @(Get-ReportLines $path '')
        $end = $script:ReportEndLines
        if ($end -lt 15 -or $end -gt 35) { throw "a failed run's last part has $end lines" }
        $long = @($made[0]) + $body + $body + @($made | Select-Object -Skip 1)
        $kept = @(Limit-ReportLines $long 70 $end)
        if ($kept.Count -ne 70 + $end) { throw "a cut report has $($kept.Count) lines" }
        if ($kept[0] -ne $long[0] -or $kept[69] -notmatch '^ +\(\d+ lines left out here\)$') { throw 'a cut report does not say where it was cut' }
        if ($kept[-1] -ne $made[-1] -or -not ($kept -like 'Verdict:*') -or -not ($kept -like 'Tail:*the very last line of the log')) { throw 'a cut report lost its verdict or its last lines' }
        if ((@(Limit-ReportLines $made 500 $end) -join "`n") -cne ($made -join "`n")) { throw 'a short report was cut' }
        # The whole way through, with a cap this log goes over.
        function Get-ReportLines([string]$LogPath, [string]$Game) { $script:ReportEndLines = $end; $long }
        $told = @(Invoke-Report 6>$null)
        if (-not ($told -like 'Verdict:*') -or -not ($told -like 'Tail:*the very last line of the log')) { throw 'REPORT.cmd cut the verdict or the last lines off' }
    } finally { $script:Log, $script:GameDir, $script:NoSave = $saved }
    Write-Host 'ok: a long report keeps its verdict and the last lines of the log'
}

# An error of our own that stopped a thread is told, wherever the game keeps its data, without a name or a path.
function Test-PanicNotes([string]$Dir) {
    $saved = @{}
    foreach ($name in 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR', 'VICTORY_HOME', 'XIAOHU_HOME') { $saved[$name] = [Environment]::GetEnvironmentVariable($name) }
    try {
        foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $null) }
        $env:VICTORY_HOME = Join-Path $Dir 'home'
        $env:XIAOHU_HOME = Join-Path $Dir 'home2'
        $epoch = [DateTimeOffset]::FromUnixTimeSeconds(1800000000).UtcDateTime
        $ctx = New-PrivacyContext @() @('Jane Example')
        $none = @{ Records = @(); Status = '' }
        $fast = @{ Records = @(@{ App = 'victory.exe'; Module = 'victory.exe'; Code = '0xC0000409'; Offset = '0x1'; Provider = 'Application Error'; At = $epoch.AddSeconds(61) }); Status = '' }
        $emptyLog = Join-Path $Dir 'empty.log'
        New-Item -ItemType Directory -Force $Dir | Out-Null
        [IO.File]::WriteAllText($emptyLog, '')
        $panic = @('unix time 1800000060, process 2',
            'xiaohu: panic on thread "title-main": panicked at C:\Users\Jane Example\src\crates\xiaohu-gpu\src\watch.rs:1597:13:',
            'journal certificate disagrees with locked answer', '  being made: thread 3 [compute be6ce5d849d51127]')
        $tell = { param($crash, $run, $next) @(Get-FailureLines $run $crash 'release' '' $epoch $epoch.AddSeconds(60) $next | ForEach-Object { Protect-Text $_ $ctx }) }
        $write = { param($folder, $lines) New-Item -ItemType Directory -Force $folder | Out-Null; [IO.File]::WriteAllLines((Join-Path $folder 'crashes.log'), [string[]]$lines) }
        $line = '*thread title-main at watch.rs:1597: journal certificate disagrees with locked answer'
        $verdict = 'Verdict:   an error of our own stopped the program (watch.rs:1597): send this report'
        # The data folder: the usual one, one of its own by either name, and a game whose files name no title ID.
        foreach ($place in @(@('VICTORY_HOME', 'home\data\7952987A'), @('XIAOHU_DATA_DIR', 'own\00000000'), @('VICTORY_DATA_DIR', 'old name\00000000'), @('XIAOHU_HOME', 'home2\data\00000000'))) {
            foreach ($name in 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR') { [Environment]::SetEnvironmentVariable($name, $null) }
            $folder = Join-Path $Dir $place[1]
            if ($place[0] -like '*_DATA_DIR') { [Environment]::SetEnvironmentVariable($place[0], (Split-Path $folder)) }
            & $write $folder $panic
            $got = & $tell $fast (Read-RunLog $emptyLog)
            if (-not ($got -like "Panic:*$line") -or $got -notcontains $verdict) { throw "a panic is not told from the crash log of $($place[0]): $($got -join ' | ')" }
            if ($got -match 'Jane|Users|crates') { throw 'a panic told a path' }
            Remove-Item -LiteralPath (Join-Path $folder 'crashes.log')
        }
        $env:VICTORY_DATA_DIR = ''
        $folder = Join-Path $Dir 'home\data\7952987A'
        # The next run's is not this one's; a crash in the card's driver stays the verdict; one long before the end is told, not blamed.
        & $write $folder $panic
        if ((& $tell $none (Read-RunLog $emptyLog) $epoch.AddSeconds(30)) -like 'Panic:*') { throw "the next run's panic was told" }
        $driver = @{ Records = @(@{ App = 'victory.exe'; Module = 'amdxc64.dll'; Code = '0xC0000005'; Offset = '0x1'; Provider = 'Application Error'; At = $epoch }); Status = '' }
        if ((& $tell $driver (Read-RunLog $emptyLog)) -notcontains "Verdict:   the shader compiler of the card's driver crashed (amdxc64.dll)") { throw 'a panic hid a crash of the driver' }
        $long = @(Get-FailureLines (Read-RunLog $emptyLog) $none 'release' '' $epoch $epoch.AddMinutes(30))
        if (-not ($long -like "Panic:*$line") -or $long -contains $verdict) { throw 'a panic a thread got over long before was blamed' }
        # A crash beside it stays the Layer line.
        & $write $folder ($panic + @('unix time 1800000061, process 2', 'xiaohu: host GPU failure: the thread that sends submissions panicked'))
        $both = & $tell $none (Read-RunLog $emptyLog)
        if (-not ($both -like 'Layer:*host GPU failure*') -or -not ($both -like "Panic:*$line")) { throw 'a panic and the failure after it are not both told' }
        # What a message can hold.
        foreach ($case in @(
                @('could not open "Jane Example.sav"', 'could not open <text>'),
                @('no such file: D:\Saves\Jane Example', '<message with a path or an address left out>'),
                @('mail to jane.example@example.com', '<message with a path or an address left out>'),
                @('owner Jane Example is unknown', 'owner <user> is unknown'),
                @('  title said: a line of the game', ''), @('', ''))) {
            & $write $folder @($panic[0], $panic[1], $case[0])
            $got = @((& $tell $none (Read-RunLog $emptyLog)) -like 'Panic:*')
            $want = 'thread title-main at watch.rs:1597' + $(if ($case[1]) { ": $($case[1])" })
            if ($got.Count -ne 1 -or -not $got[0].EndsWith($want)) { throw "a panic's message came out as: $($got -join ' | ')" }
        }
        # Without a crash log: from the run's own log.
        Remove-Item -LiteralPath (Join-Path $folder 'crashes.log')
        [IO.File]::WriteAllLines($emptyLog, [string[]]@("thread 'xiaohu-stall' panicked at crates\xiaohu-gpu\src\stall.rs:12:5:", 'index out of bounds: the len is 3 but the index is 5'))
        $got = & $tell $none (Read-RunLog $emptyLog)
        if ($got -notcontains 'Panic:     thread xiaohu-stall at stall.rs:12: index out of bounds: the len is 3 but the index is 5' -or -not ($got -like 'Verdict:*(stall.rs:12)*')) { throw "a panic in the run's log is not told: $($got -join ' | ')" }
    } finally { foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) } }
    Write-Host 'ok: an error of our own that stopped a thread is told, from every place the crash log can be in'
}

# Lines made up to get past the mask: none of these words may come out of one. What a reader needs has to stay.
# (apps\xiaohu\src\privacy.rs has the same for the zip of the logs.)
function Test-PrivacyMask([string]$Dir) {
    $apos = "'"; $esc = [string][char]27
    $ctx = New-PrivacyContext @() @('Jane Doe', 'Jane', 'Rosebud', "M$([char]0xE1)ria", "$([char]0x738B)$([char]0x4F1F)", 'Max', 'user', 'al')
    $private = 'jane', 'doe', 'rosebud', 'secret', 'contoso', 'sam', 'placeholder', 'bob', 'airpods', '30242f7f', 'a1b2c3', 'home net', '4f2a', 'nas\', 'nas/', 'peripheral', 'diary'
    $lines = @(
        'dir=C:\Users\Bob\Desktop\secret plans\x.txt entries=42', 'open path="C:\Users\Bob\my secret\a b.txt" failed',
        "'C:\Users\Bob\Sam's secret\slot one.dat' refused", "'C:\Users\Bob\the Sams' secret\slot one.dat' refused",
        '\\?\C:\Users\Bob\secret.bin', 'path=\Device\HarddiskVolume3\Users\Bob\Documents\secret.dat',
        '\??\C:\Users\Bob\secret.bin and \\.\C:\Users\Bob\secret', 'C:\My Games\Users\Bob\secret',
        '{"path":"C:\\Users\\Bob\\secret\\file"}', '/home/bob/secret/a.txt: No such file', 'open /home/bob/12:30 notes/a: b/secret',
        '"/home/bob/secret/a b.txt" refused', 'Z:\home\bob\secret\a b c', 'file:///C:/Users/Sam Placeholder/secret/x',
        'c:/users/BOB\secret mix=C:/Users/Bob/secret', '%USERPROFILE%\secret and %LocalAppData%\secret',
        'C:\Documents and Settings\Bob\secret.txt', 'C:\Users\Sam Placeholder: access denied', '\\NAS\share\secret file', '//nas/share/secret',
        'open \\rosebud\C$\Users\Bob\x', 'device lost on Rosebud.', 'host rosebud.local:80', "account Jane Doe, JANE DOE; jane_save.dat (Jane)",
        'D:/JANEDO~1/x Jane%20Doe', "$esc[3mJane$esc[0m=$esc[2mROSEBUD$esc[0m", 'mail jane.doe+x@mail.example.org, or <sam@example.com>',
        'serial=30242f7f0a1b size=3', '{"Serial Number": "30242F7F", "ssid" : "Home Net 5G"}', 'pad_serial=30242f7f', 'SSID: Home Net',
        'adapter A1:B2:C3:D4:E5:F6 up, a1-b2-c3-d4-e5-f6 down', 'on USB\VID_054C&PID_0CE6\30242F7F', 'pad HID#VID_054C&PID_0CE6#30242F7F gone', 'card PCI#VEN_10DE&SUBSYS_40941458#30242F7F',
        'pad path=\\?\hid#vid_054c&pid_0ce6&mi_03#a&30242f7f&0&0000#{4d1e55b2-f16f-11cf-88cb-001111000030}', 'BTHENUM\Dev_A1B2C3D4E5F6\8&1',
        "audio: WASAPI endpoint opened name=Headphones (Sam's AirPods Pro) flow=0 role=0", 'audio: WASAPI endpoint stalled name="Sam''s AirPods"',
        'endpoint {0.0.0.00000000}.{4f2a0000-1111-2222-3333-444455556666} gone', 'on DESKTOP-A1B2C3D and laptop-a1b2c3d4',
        # The lines of spatial_fallback.rs and wasapi.rs, and of the pads.
        'audio: the default playback device is ready again; the title is asked to go back to it (XIAOHU_AUDIO_RETRY) endpoint="Headphones (Sam''s AirPods Pro)" after_s=2',
        'audio: spatial init failed on default endpoint endpoint="Sam''s \"best\" buds abc=1 (Bob)" endpoint_id="{0.0.0.00000000}.{4f2a0000-1111-2222-3333-444455556666}" form_factor=Some(3)',
        'audio: another program holds the default playback device for itself alone (exclusive mode) endpoint="Sam''s AirPods"',
        "audio: the device ran dry (heard as crackle or a dropout) name=Sam's AirPods holes=2",
        "host pads: connected: Sam's Xbox Controller slot=0", 'host pads: disconnected: Bob slot=1',
        # An apostrophe as the launcher writes it, twice, and the long forms of a path on the network.
        "VICTORY_MENU_ARGS=-Exe 'C:\Users\Sam''Bob\secret\game.exe' -Build release", "-Exe 'C:\Users\Bob\Sam''s secret\game.exe' VICTORY_DLSS=1",
        '\\?\UNC\NAS\share\secret\file', "copy '\\?\UNC\NAS\Sam''s secret\x' refused", '\\.\UNC\NAS\secret and \??\UNC\NAS\secret',
        '\Device\Mup\NAS\share\secret', 'no answer from \\NAS\secret', 'file://nas/share/secret',
        'Commit:    3.0 GB free; largest now: peripheral_hub 4.0 GB, my diary 3.0 GB; Windows event 2004: peripheral_hub 29.9 GB, victory 22.8 GB (at 12:00:00)',
        '           xiaohu_gpu::x: could not read Sam Placeholder/secret/x', '           3x xiaohu_gpu::x: /home/bob/secret: denied',
        'Pipeline warning: Sam Placeholder/secret refused', 'Tail: opening Sam Placeholder/secret/x',
        "for M$([char]0xC3)$([char]0xA1)ria jane", 'for M?ria jane')
    foreach ($line in $lines) {
        foreach ($form in $line, "Tail: $line", "           xiaohu_hle::x: $line") {
            $o = Protect-Text $form $ctx
            $through = @($private | Where-Object { "$o".IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
            if ($null -eq $o -or $through.Count -or $o -match '^for M(?!\w*<)' ) { throw "came past the mask ($($through -join ', ')): $form -> $o" }
            if (-not [regex]::IsMatch($form, $ctx.Look, 'IgnoreCase') -and $o -cne $form) { throw "the tester's look does not see: $form" }
        }
    }
    foreach ($same in @('60.0 fps, 16.6 ms/frame; 3500 draws/frame', 'max=43.1 the MAX of a user, USER objects 41', '           xiaohu_gpu::host: 3 draws/frame, 2/5 and/or 7',
            'driver=32.0.16.2147 hash=b99f876b74d4a77f fence_serial=12 user=Cull', 'janet, doeskin and rosebuds; total and usual', 'Memory:    8200/11242 MB; 0 pipelines refused')) {
        $o = Protect-Text $same $ctx
        if ($o -cne $same) { throw "the mask spoiled a line: $same -> $o" }
    }
    # The errors and warnings of our own that have slashes in them, as the report and the end of the log tell them.
    foreach ($said in @('device removed (0x887A0006); breadcrumbs (done/count, list) ["12/40 Some(3)", "0/7 None"]; DRED device state 3',
            'audio: WASAPI endpoint stalled (spatial stream: 0 frames consumed / EventHandle not signaled; likely an inactive virtual or disconnected audio device - pick active speakers/headphones in Windows Sound settings) name=<sound device> stalled_ms=3000',
            'VICTORY_VRAM_BUDGET_MB / XIAOHU_VRAM_BUDGET_MB is not a number', 'VICTORY_DLSS=1 / VICTORY_PC_FSR=1: neither runs here',
            'XIAOHU_DLSS_PRESET / VICTORY_DLSS_PRESET="Q" is not known (auto/default)', 'XIAOHU_STREAM_BUDGET_LOAN: 1/on, 0/off, 1/skip/uav',
            'the card/driver refused it: OOM/paging, 120.5/512M, 88/96%', 'at /home/<user>/<path>: denied', 'about ~1.5 ms')) {
        foreach ($lead in 'Tail: 2026-12-25T10:00:00.000000Z  WARN xiaohu_hle::x: ', '           xiaohu_hle::x: ', '           3x xiaohu_gpu::host: ', 'Pipeline warning: ') {
            $o = Protect-Text "$lead$said" $ctx
            if ($o -cne "$lead$said") { throw "an error's text was spoiled: $lead$said -> $o" }
        }
    }
    foreach ($said in 'done/count Sam Placeholder/secret', 'Sam Placeholder/home/bob/secret', '12/40 secret/12', 'auto/Sam and draws/frame', 'draws/frame/Sam', 'Sam/auto/default') {
        foreach ($lead in 'Tail: 2026-12-25T10:00:00.000000Z  WARN xiaohu_hle::x: ', '           xiaohu_hle::x: ', 'Pipeline detail: ') {
            $o = Protect-Text "$lead$said" $ctx
            if ($o -cne "$lead<path in message>") { throw "a path that begins with any folder came past the mask: $lead$said -> $o" }
        }
    }
    foreach ($same in 'host pads: connected: Xbox Series X Controller slot=0', 'host pads: disconnected: DualSense Wireless Controller slot=1', 'audio: spatial init failed on default endpoint endpoint="<unknown>" attempts_since_report=1') {
        $o = Protect-Text $same $ctx
        if ($o -cne $same) { throw "the mask spoiled a line: $same -> $o" }
    }
    # Native's logs and its crashes.log: names of sound devices, pads and profiles, and paths, in each kind of line there is.
    $ctxN = New-PrivacyContext @() @('Jane Doe', 'Jane', 'Rosebud'); $ctxN.Native = $true
    $snd = '           2026-12-28T17:36:00.123456Z  INFO xiaohu_native_sound::endpoint: sound: '
    $wat = '           2026-12-28T17:36:00.123456Z  WARN xiaohu_native_sound::watched: sound: '
    $inp = '           2026-12-28T17:36:00.123456Z  WARN xiaohu_native_input::sdl: '
    $pcl = '           2026-12-28T17:36:00.123456Z  INFO xiaohu_native_pc::x: '
    $made = @(
        @("${snd}Headphones (Sam's AirPods Pro) (form Headphones, 0 spatial formats): the game makes 8 channels", "${snd}<headphones> (form Headphones, 0 spatial formats): the game makes 8 channels"),
        @("${snd}Sam's takes sound again in stereo box (form Speakers, 4 spatial formats): 7.1.4", "${snd}<sound device> (form Speakers, 4 spatial formats): 7.1.4"),
        @("${snd}no spatial sound on the output Windows names, Sam's AirPods (form Headset) (refused)", "${snd}no spatial sound on the output Windows names, <sound device> (form Headset) (refused)"),
        @("${snd}plays on Speakers (Sam's Realtek) in stereo", "${snd}plays on <speakers> in stereo"),
        @("${snd}plays on CABLE Input (VB-Audio Bob) instead (form Speakers, worn on the head: false)", "${snd}plays on <virtual sound device> instead (form Speakers, worn on the head: false)"),
        @("${wat}Bob takes sound again", "${wat}<sound device> takes sound again"),
        @("${wat}LG TV Bob (NVIDIA High Definition Audio) takes no sound (asleep, switched off, or a program's?): another output can be chosen in Windows' sound settings", "${wat}<sound of a screen> takes no sound (asleep, switched off, or a program's?): another output can be chosen in Windows' sound settings"),
        @("${wat}Headset (Sam's Buds) has taken no sound for 3 s, so the game plays on in silence until it does, or until Windows names another output", "${wat}<headset> has taken no sound for 3 s, so the game plays on in silence until it does, or until Windows names another output"),
        @("${wat}Bob's asks for sound and the game's thread for it stands; the stream stays (said once)", "${wat}<sound device> asks for sound and the game's thread for it stands; the stream stays (said once)"),
        @("${wat}some new sentence about Sam's AirPods", "${wat}<left out>"),
        @("${inp}pads: 057E:2009 is there, but SDL does not know it as a pad, so it is not read: Sam's Switch id=3", "${inp}pads: 057E:2009 is there, but SDL does not know it as a pad, so it is not read: <pad> id=3"),
        @("${inp}pads: disconnected: Sam's Xbox Controller slot=0", "${inp}pads: disconnected: <pad> slot=0"),
        @("${inp}pads: connected: Bob slot=0 nintendo=false", "${inp}pads: connected: <pad> slot=0 nintendo=false"),
        @("${inp}pads: let go (another reads it): Bob slot=1", "${inp}pads: let go (another reads it): <pad> slot=1"),
        @("${inp}pads: the first input of Bob slot=1", "${inp}pads: the first input of <pad> slot=1"),
        @("${inp}generic pad gone name=Sam's Stick", "${inp}generic pad gone name=<pad>"),
        @("${inp}PlayStation pad connected path=\\?\hid#vid_054c&pid_0ce6&mi_03#8&30242f7f&0&0000#{4d1e55b2} pad=`"Sam's DualSense`" bluetooth=true", $null),
        @("${inp}haptics: Windows audio enhancements are on for `"Speakers (Sam's DualSense)`" and may reshape the haptics: turn them off (Sound settings)", "${inp}haptics: Windows audio enhancements are on for `"<speakers>`" and may reshape the haptics: turn them off (Sound settings)"),
        @("${inp}haptics: controller returned null mix format; retrying name=`"Headphones (Sam's DualSense)`"", "${inp}haptics: controller returned null mix format; retrying name=<headphones>"),
        @("${pcl}profile 2 of 3 plays (Sam's (own) saves), with its saves in D:\Sam\secret", "${pcl}profile 2 of 3 plays (<name>), with its saves in D:\<path>"),
        @("${pcl}files: Sam Placeholder/secret/x is opened anew", "${pcl}<path in message>"),
        @('           title said: could not open Sam Placeholder/secret/x', '           title said: <path in message>'),
        @('           Sam Placeholder\secret\x.dll+0x1234', '           <path in message>'),
        @("           sound: Sam's AirPods takes no sound (asleep)", '           sound: <sound device> takes no sound (asleep)'),
        @('Native:    ended: could not read Sam Placeholder/secret/x', 'Native:    ended: <path in message>'),
        @('Native:    ended: E:\Sam\secret\nxiaohu.exe: refused', 'Native:    ended: E:\<path>: refused'))
    foreach ($pair in $made) {
        $o = Protect-Text $pair[0] $ctxN
        $through = @(@($private -ne 'doe') + 'buds', 'realtek', 'own\)' | Where-Object { "$o".IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
        if ($null -eq $o -or $through.Count) { throw "of Native's came past the mask ($($through -join ', ')): $($pair[0]) -> $o" }
        if ($null -ne $pair[1] -and $o -cne $pair[1]) { throw "of Native's masked wrongly: $($pair[0]) -> $o" }
        if (-not [regex]::IsMatch($pair[0], $ctxN.Look, 'IgnoreCase')) { throw "the tester's look does not see: $($pair[0])" }
    }
    foreach ($same in @("${snd}plays on the output Windows names (worn on the head: false, another than before: false)", "${snd}the output Windows names is free again",
            "${snd}that is the controller's own speaker: for sound from the PC's, choose those in Windows' sound settings", "${snd}none of 3 outputs has spatial sound: the game is silent until one has",
            "${inp}pads: disconnected: Xbox Series X Controller slot=0", "${inp}pads: connected: DualSense Wireless Controller slot=0 nintendo=false", "${inp}generic pad gone name=Logitech F310",
            "${pcl}frames: 60.0 fps, 3500 draws/frame, 12/40", "           thread 'pc-panels' panicked at xiaohu\native\crates\xiaohu-native-pc\src\panels\mod.rs:12:5:", '           at /rustc/48a229c/library/std/src/io/stdio.rs:1166:9',
            '           nxiaohu.exe+0x4d2a1, xiaohu_native.dll+0x1f20', 'Native:    ended: the game closed itself (0xC0000005)')) {
        $o = Protect-Text $same $ctxN
        if ($o -cne $same) { throw "the mask spoiled a line of Native's: $same -> $o" }
    }
    $o = Protect-Text 'Commit:    3 GB free; largest now: nxiaohu 9.0 GB, xiaohu-native 0.1 GB, my diary 3.0 GB' $ctxN
    if ($o -cne 'Commit:    3 GB free; largest now: nxiaohu 9.0 GB, xiaohu-native 0.1 GB, another program 3.0 GB') { throw "Native's programs by name: $o" }
    # The account has the word without its capital; a name in other letters has no short form (~1).
    $o = Protect-Text 'for Max: max=43.1 MAX_FRAMES=2' (New-PrivacyContext @() @('max'))
    if ($o -cne 'for <user>: max=43.1 MAX_FRAMES=2') { throw "a name that is a word of ours too: $o" }
    $ivan = -join [char[]](0x418, 0x432, 0x430, 0x43D, 0x20, 0x41F, 0x435, 0x442, 0x440, 0x43E, 0x432)
    $o = Protect-Text 'about ~1.5 ms, ~2, ~3 and ~4' (New-PrivacyContext @() @($ivan))
    if ($o -cne 'about ~1.5 ms, ~2, ~3 and ~4') { throw "numbers taken for a short name: $o" }
    foreach ($pair in @(@("Max's PC", "<user>'s PC"), @('al: total', '<user>: total'), @("for M$([char]0xE1)RIA.", 'for <user>.'), @("$([char]0x7528)$([char]0x738B)$([char]0x4F1F)$([char]0x7684)", "$([char]0x7528)<user>$([char]0x7684)"),
            @('/home/bob: denied', '/home/<user>: denied'), @('serial=30242f7f0a1b size=3', 'serial=<left out> size=3'))) {
        $o = Protect-Text $pair[0] $ctx
        if ($o -cne $pair[1]) { throw "masked wrongly: $($pair[0]) -> $o" }
    }
    # A driver's own text, and sound devices, by what we know of them alone.
    foreach ($pair in @(@('Restarting TDR occurred on GPUID:100', 'Restarting TDR occurred on GPUID:100'), @("Graphics Exception: ESR 0x404600=0x80000002 in Sam's diary.exe", 'Graphics Exception: ESR 0x404600=0x80000002'),
            @('nvlddmkm', 'nvlddmkm'), @("Sam's diary - Notepad caused an error", '<text of the driver left out>'))) {
        if ((Format-DriverText $pair[0]) -cne $pair[1]) { throw "a driver's text: $($pair[0]) -> $(Format-DriverText $pair[0])" }
    }
    foreach ($pair in @(@("Headphones (Sam's AirPods)", 'headphones'), @("Sam's AirPods", 'a sound device'), @('CABLE Input (VB-Audio Virtual Cable)', 'a virtual sound device'), @('', 'unknown'))) {
        if ((Format-SoundDevice $pair[0]) -cne $pair[1]) { throw "a sound device: $($pair[0]) -> $(Format-SoundDevice $pair[0])" }
    }
    # Nothing is cut before it is masked: a name that the cut would have gone through, in every kind of line that is cut.
    New-Item -ItemType Directory -Force $Dir | Out-Null
    $path = Join-Path $Dir 'victory-nvidia-20260101-120000-7.log'
    $savedLog = $script:Log; $savedNames = $script:ExtraNames; $savedDir = $script:GameDir
    try {
        $script:Log = $path; $script:GameDir = ''; $script:ExtraNames = @('Rosebudgarden')
        foreach ($at in 70..170 + 330..420 | Where-Object { $_ % 5 -eq 0 }) {
            $text = ('x ' * 300).Substring(0, $at) + ' Rosebudgarden y'
            $rows = @('2026-01-01T12:00:00.000000Z  INFO xiaohu_gpu::dxgi: a line', "2026-01-01T12:00:01.000000Z ERROR xiaohu_gpu::a: $text", "2026-01-01T12:00:02.000000Z  WARN xiaohu_gpu::b: $text",
                "thread 'title-main' panicked at crates\xiaohu-gpu\src\watch.rs:1:2:", $text)
            [IO.File]::WriteAllLines($path, [string[]]$rows)
            $run = Read-RunLog $path
            $ctxCut = New-PrivacyContext @() $script:ExtraNames
            $all = @(@($run.FirstErrors) + @($run.LastWarnings) + @(Get-FailureLines $run @{ Records = @(); Status = '' } 'release' '') | ForEach-Object { Protect-Text "$_" $ctxCut }) -join "`n"
            if ($all -match 'Rose') { throw "a name was cut before it was masked (at $at)" }
        }
        # For a reader that reads UTF-8: a letter of another language comes out of the pipe as it is.
        $word = "$([char]0xD6)ffnen-$([char]0x738B)"
        [IO.File]::WriteAllLines($path, [string[]]@('2026-01-01T12:00:00.000000Z  INFO xiaohu_gpu::dxgi: a line', "2026-01-01T12:00:01.000000Z ERROR xiaohu_gpu::a: $word"))
        $psi = New-Object Diagnostics.ProcessStartInfo((Get-Process -Id $PID).Path, "-NoProfile -ExecutionPolicy Bypass -File `"$(Join-Path $repo 'scripts\report.ps1')`" -Log `"$path`" -NoSave -Utf8")
        $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardOutput = $true; $psi.StandardOutputEncoding = New-Object Text.UTF8Encoding($false)
        $p = [Diagnostics.Process]::Start($psi)
        $said = $p.StandardOutput.ReadToEnd(); $p.WaitForExit()
        if ($said.IndexOf($word, [StringComparison]::Ordinal) -lt 0) { throw 'the report in UTF-8 garbles a letter' }
    } finally { $script:Log = $savedLog; $script:ExtraNames = $savedNames; $script:GameDir = $savedDir }
    Write-Host "ok: $($made.Count) lines of Native's with a sound device's, a pad's or a profile's name, or a path, do not come past it either"
    Write-Host "ok: $($lines.Count) lines made up to get a name, a path or a serial number past the mask do not"
}

function Invoke-SelfTest {
    $bad = 0
    $script:NoSave = $true
    $realStampsBefore = Get-RealProfileWatchStamps $repo
    $tempRoot = if ($SelfTestTempRoot) { $SelfTestTempRoot } else { [IO.Path]::GetTempPath() }
    $user = if ($env:USERNAME) { $env:USERNAME } else { [Environment]::UserName }
    $pc = if ($env:COMPUTERNAME) { $env:COMPUTERNAME } else { [Environment]::MachineName }
    $fakeGame = 'E:\Some Games\My Copy (v1)'
    $ctx = New-PrivacyContext @($fakeGame) @('Jane Example')
    $cases = @(
        "C:\Users\$user\Desktop\Stuff\VIctory\target\release\victory.exe failed",
        "device lost on $pc at C:\Users\$($user.ToUpper())\AppData\Local\victory\cache",
        "loaded '$fakeGame\game_scarlett_master.exe' -Build release",
        "read $fakeGame\data\a b.rpf and '$fakeGame\data\a b.rpf'",
        "share \\$pc\d\folder\file.txt and $($pc.ToLower())",
        "owner Jane Example <jane.example@example.com> on \\?\C:\Users\$user\x.bin",
        "$env:USERPROFILE\victory-save-backups\7952987A and $env:LOCALAPPDATA\victory\logs\a.log",
        "unquoted C:\Program Files\Thing\Sub Dir\x.dll and D:\games\$user's\x",
        # (the review's cases: forward slashes, spaces in folder names, a surname after a space, UNC, doubled)
        'open D:/Games/My Copy/data/x64a.rpf failed',
        'open E:/Some Games/My Copy (v1)/update/update.rpf',
        'dir C:\Program Files (x86)\Steam\steamapps\common\Grand Theft\x.exe',
        "C:\Users\$user\OneDrive - Contoso Ltd\Desktop\VIctory\x.log",
        'could not open D:\Backups\Sam Placeholder',
        '\\NAS\share\Sam Stuff\file name.bin',
        'C:\x\a b c d.rpf',
        "C:\\Users\\$user\\x: not found",
        "$($env:USERPROFILE -replace '\\', '/')/Documents/Sam Placeholder/x.txt",
        'see https://example.org/page and file:///C:/Users/Sam Placeholder/x',
        # (the re-check's cases: an apostrophe inside a quoted path, paths without a drive, a folder named like a
        # known one with more after a space)
        "'D:\Games\Sam''s Saves\slot one.dat' refused",
        "'D:\Games\Sam's Saves\slot one.dat' refused",
        '"D:\Games\a "quoted" Saves\slot one.dat" refused',
        "\Device\HarddiskVolume3\Users\$user\Documents\Sam Stuff\x.dat",
        '\Users\Sam Stuff\x.dat and ..\Sam Stuff\x.dat',
        "$fakeGame Backup\other.rpf and $env:USERPROFILE Old\Sam Stuff\x.dat",
        'Tail: could not load "C:\Users\Sam Placeholder\Driver Cache\name.bin": driver refused',
        'Tail: cache file ..\Sam Placeholder\name.bin',
        "Tail: $repo\Sam Placeholder\name.bin",
        'Tail: /home/Sam Placeholder/Desktop/name.bin',
        'Tail: opening "Sam Placeholder/Driver Cache/name.bin"',
        'C:\x.txt: the message stays',
        # Xiaohu v3 / Xiaohu paths and crash lines
        "$env:LOCALAPPDATA\xiaohu\logs\xiaohu-v3-20261205.log and C:\Users\$user\Desktop\Stuff\target\release\victory.exe",
        "Layer:     xiaohu: host GPU failure: failed opening C:\Users\$user\Documents\Sam Stuff\x.dat on $pc"
    )
    # Each word that must not come out, looked for on its own.
    $secret = @($user, $pc, 'Jane', 'jane.example', 'Desktop', 'Some Games', 'My Copy', 'Users\', 'Users/', 'AppData\',
        'victory-save-backups', 'Program Files', 'Files (x86)', 'Thing', ' b.rpf', 'a b', 'game_scarlett', 'x64a', 'update.rpf',
        'Steam', 'Grand Theft', 'Contoso', 'OneDrive', 'Placeholder', 'Sam ', "Sam'", 'name.bin', 'NAS', 'c d.rpf', 'Documents',
        'Saves', 'slot one', 'HarddiskVolume', 'x.dat', 'Backup', 'other.rpf', ' Old')
    foreach ($c in $cases) {
        $o = Protect-Text $c $ctx
        $leaks = @($secret | Where-Object { $o -and $o.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
        if ($null -eq $o -or $leaks.Count) { $bad++; Write-Host "LEAK [$($leaks -join ', ')]: $o" } else { Write-Host "ok: $o" }
    }
    # The whole report on a made-up log whose lines hold the names and paths.
    $dir = Join-Path $tempRoot ("victory-report-test-" + [guid]::NewGuid().ToString('N'))
    $savedSbOverride = $script:ShaderBuildDirOverride
    $savedCommitState = $script:CommitStateOverride
    $savedCommitProcs = $script:CommitProcessesOverride
    $savedCommitEv = $script:CommitEvent2004Override
    try {
        New-Item -ItemType Directory -Force $dir | Out-Null
        $emptySbDir = Join-Path $dir 'empty-shader-builds'
        New-Item -ItemType Directory -Force $emptySbDir | Out-Null
        $script:ShaderBuildDirOverride = $emptySbDir
        $script:CommitStateOverride = @{ RamMB = [int64]16384; TotalCommitMB = [int64]28672; FreeCommitMB = [int64]3072; UsedCommitMB = [int64]25600 }
        $script:CommitProcessesOverride = @(
            [pscustomobject]@{ ProcessName = "C:\Users\$user\Apps\Jane Example.exe"; CommitBytes = [int64]3221225472 },
            [pscustomobject]@{ ProcessName = "$pc-helper"; CommitBytes = [int64]1073741824 },
            [pscustomobject]@{ ProcessName = 'browser'; CommitBytes = [int64]536870912 }
        )
        $script:CommitEvent2004Override = ''
        $logPath = Join-Path $dir 'victory-nvidia-test.log'
        $t = [datetime]::UtcNow.AddMinutes(-3)
        $st = { param($s) $t.AddSeconds($s).ToString('yyyy-MM-ddTHH:mm:ss.ffffff', $inv) + 'Z' }
        $rows = @("# console=series-s build=release preload=False switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality VICTORY_FRAMEGEN=1 VICTORY_MENU_ARGS=-Exe '$fakeGame\game_scarlett_master.exe' -Build release VICTORY_MENU_FILE=C:\Users\$user\Desktop\VIctory\victory-settings.txt")
        $rows += "$(& $st 1)  INFO victory_gpu::streamline: Streamline loaded (manual hooking, no downloads) library=C:\Users\$user\Desktop\VIctory\sl.interposer.dll adapter=`"Test Card`" dlss=true"
        # (A long line whose path crosses the cut at 120 characters.)
        $rows += "$(& $st 2) ERROR victory_gpu::device: the cache could not be opened after several tries, then gave up opening D:\Backups\Sam Placeholder\OneDrive - Contoso Ltd\file name.bin for $pc"
        $rows += "$(& $st 2) ERROR victory_gpu::device: could not open C:\Users\$user\AppData\Local\victory\cache\x.bin on $pc"
        $rows += "$(& $st 3) ERROR victory_hle::files: '$fakeGame\data\a b.rpf' refused for Jane Example"
        $rows += "$(& $st 10)  INFO victory_gpu::host: 60.0 fps, 16.6 ms/frame (1.0 preparing: copies 0.0 ms 0.0 MB, textures 0.0 ms 0.0 MB; 0.0 on the GPU; 0.0 copying back 0.0 MB), 3500 draws/frame, dropped 2 without a host pipeline (0 being made) and 0 indirect (0 of all these left out on purpose: x)"
        $sample = $rows[-1]
        $rows += $sample.Replace((& $st 10), (& $st 20)).Replace('0 being made', '7 being made').Replace('0 indirect', '9 indirect')
        $rows += $sample.Replace((& $st 10), (& $st 30)).Replace('0 being made', '3 being made').Replace('0 indirect', '9 indirect')
        $rows += "$(& $st 30)  INFO victory_gpu::host: dropped 8.1/frame without a host pipeline: test for Jane Example"
        $rows += "$(& $st 30)  INFO victory_gpu::pipeline::library: host pipeline library loaded bytes=123"
        $rows += "$(& $st 30)  WARN victory_gpu::pipeline::host: no host pipeline: test for Jane Example"
        for ($s = 11; $s -lt 40; $s++) { $rows += "$(& $st $s)  INFO victory_gpu::frame_times: frame times: 60 frames, median 16.6 ms, p95 17.0, p99 18.0, longest 55.0; 1 over 50 ms, 0 over 100 ms" }
        $rows += "$(& $st 41)  WARN victory_gpu::pipeline::host: host pipeline refused error=Not enough memory resources are available to complete this operation. (0x8007000E)"
        $rows += "$(& $st 42)  WARN victory_gpu::streamline: DLSS: slEvaluateFeature warns the card's memory is past its budget (39)"
        $rows += "$(& $st 43) ERROR victory_gpu::host::stall: card stall evidence: no present called yet"
        [IO.File]::WriteAllLines($logPath, $rows)
        $script:Log = $logPath; $script:GameDir = $fakeGame; $script:NoSave = $true; $script:ExtraNames = @('Jane Example')
        $savedName = $env:VICTORY_GAME_DIR; $env:VICTORY_GAME_DIR = ''
        $ctxNames = (New-PrivacyContext @() @()).Names
        $report = @(Invoke-Report)
        $env:VICTORY_GAME_DIR = $savedName
        $all = $report -join "`n"
        $need = @('Xiaohu v3 run report', '0 / 7 / 3', 'indirect: median 9', 'Library:   host pipeline library loaded', 'Pipeline warning: no host pipeline: test', 'Pipeline detail: dropped 8.1/frame', '4 ERROR lines', 'Stall:     card stall evidence', '1 pipelines refused', 'past its budget in 1 s', 'Frames:', 'E:\<game folder>', 'D:\<path>')
        foreach ($n in $need) { if ($all.IndexOf($n) -lt 0) { $bad++; Write-Host "MISSING in the report: $n" } }
        foreach ($n in @($ctxNames + $secret)) {
            if ($all.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $bad++; Write-Host "LEAK in the report: $n" }
        }
        $none = @{ Records = @(); Status = '' }
        $run = Read-RunLog $logPath
        $app = Read-CrashRecord 'Application Error' '<Event><EventData><Data Name="AppName">victory.exe</Data><Data Name="ModuleName">C:\Users\Sam Placeholder\Driver Cache\amdxc64.dll</Data><Data Name="ExceptionCode">c0000005</Data><Data Name="FaultingOffset">00000abc</Data></EventData></Event>'
        $werXml = '<Event><EventData><Data Name="EventName">APPCRASH</Data><Data Name="P1">victory.exe</Data><Data Name="P4">amdxc64.dll</Data><Data Name="P7">c0000005</Data><Data Name="P8">00000abc</Data></EventData></Event>'
        $wer = Read-CrashRecord 'Windows Error Reporting' $werXml
        foreach ($record in @($app,$wer)) {
            if ($record.Module -ne 'amdxc64.dll' -or $record.Code -ne '0xC0000005' -or $record.Offset -ne '0x00000ABC') { throw 'crash signature mismatch' }
        }
        if (Read-CrashRecord 'Windows Error Reporting' ($werXml.Replace('victory.exe','other.exe'))) { throw 'unrelated WER signature included' }
        $failed = @(Get-FailureLines $run @{Records=@($wer,$app)} 'release' '' )
        if ($failed -notcontains "Verdict:   the shader compiler of the card's driver crashed (amdxc64.dll)") { throw 'compiler verdict missing' }
        if ($failed.Count -gt 30 -or @($failed -like 'Tail:*').Count -ne 12) { throw 'failure section length' }
        $run.ExitCode = '0'
        if (@(Get-FailureLines $run $none 'release' '').Count) { throw 'successful world run expanded' }
        $run.ExitCode = $null; $run.World = $null; $run.Closed = $true
        if ((Get-FailureLines $run $none 'release' '') -notcontains 'Verdict:   closed by the user') { throw 'user close verdict missing' }
        $run.Closed = $false
        $run.Tail.Enqueue('Error: game file not readable: sample.dll, 0 bytes. This game file may be damaged or still encrypted.')
        if ((Get-FailureLines $run $none 'release' '') -notcontains 'Verdict:   game file not readable: sample.dll, 0 bytes') { throw 'unreadable DLL verdict missing' }
        $legacy = 'Error: preparing ' + (Join-Path $dir 'sample.dll') + ': malformed image: Could not read file magic'
        $run.Tail.Clear(); $run.Tail.Enqueue($legacy)
        if ((Protect-Text "Tail: $legacy" $null) -ne 'Tail: Error: preparing <path> sample.dll: malformed image: Could not read file magic') { throw 'legacy DLL leaf masking failed' }
        if ((Get-FailureLines $run $none 'release' '') -notcontains 'Verdict:   game file not readable: sample.dll, size unknown') { throw 'legacy DLL verdict missing' }
        $run.Tail.Clear()
        $run.Tail.Enqueue('Error: allocation failed (0x8007000E)')
        if ((Get-FailureLines $run $none 'release' '') -notcontains 'Verdict:   ran out of memory (0x8007000E)') { throw 'OOM verdict missing' }
        # Old logs have no footer. A world run with earlier errors and a normal ending stays short.
        $run.World = $t; $run.Tail.Clear(); $run.Tail.Enqueue('title suspended; ending the title')
        if (@(Get-FailureLines $run $none 'release' '').Count) { throw 'old healthy world run expanded' }
        $rows = @('# console=series-s build=release card8=off switches: VICTORY_AMD_SIZE_HANDLE=1')
        $milestones = @('victory_gpu::host: host device on test adapter=Demo Radeon own_memory_mb=8192',
            'victory_gpu::host: host shader model model=6.7 runtime=None',
            'victory_gpu::pipeline: shader translated stage="compute"', 'victory_gpu::pipeline::host: host pipeline shaders=[compute abc]',
            'victory_gpu::queue: frame presented (since the last line: draws and dispatches, and those run on the host) frame=1')
        for ($stage = 1; $stage -le 6; $stage++) {
            [IO.File]::WriteAllLines($logPath, $rows)
            $run = Read-RunLog $logPath
            if ($run.Stage -ne $stage) { throw "startup stage $stage missed" }
            if ($stage -lt 6) { $rows += "$(& $st $stage) INFO $($milestones[$stage - 1])" }
        }
        if ($run.HostCard -ne 'Demo Radeon' -or $run.Model -ne '6.7') { throw 'device facts missing' }
        # An empty test distribution with a logged feature rejection, independent of the host's Windows version.
        $failure = & {
            $repo = $dir; $run.Rejected = $true
            Get-FailureLines $run $none 'release' 'Windows 10 Pro'
        }
        if ($failure -notcontains "Verdict:   Windows 10 without Microsoft's newer Direct3D 12 runtime: double-click Get-D3D12.cmd") { throw 'runtime verdict missing' }
        $image = 'victory-image-b99f876b74d4a77f-p01234567.dll'
        $otherImage = $image.Replace('-p01234567','')
        $header = '# console=series-s switches: VICTORY_FRAMEGEN=0 VICTORY_DLSS=1'
        $opening = @($header, "$(& $st 0) INFO test: starting")
        $before = @(1..12 | ForEach-Object { "$(& $st 15) INFO test: before $_" })
        $head = "VIctory: unhandled exception 0x80000003 at C:\Synthetic Folder\$image+0x123"
        $block = @("$head [read C:\Users\Private Example\Foo Bar\hidden.bin]", '  rax 0x111', '  r8 0x222')
        $block += @(0..9 | ForEach-Object { "  #$_  D:\Test Modules\frame$_.dll+0xabc" })
        $block += '  title said: private title text', 'private continuation', '# victory exit code: 1'
        [IO.File]::WriteAllLines($logPath, ($opening + 'VIctory: host GPU failure: earlier' + $before + $block))
        $run = Read-RunLog $logPath
        $lines = @(Get-FailureLines $run $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
        $frames = (0..9 | ForEach-Object { "frame$_.dll+0xabc" }) -join ' < '
        if ($lines -notcontains "Frames:    $frames" -or $lines -notcontains "Layer:     0x80000003 at $image+0x123 [read C:\<path>]") { throw 'exception, frames or private detail' }
        if (($lines -join ' ') -match 'Private Example|hidden.bin|title text|continuation|rax|0x222|Synthetic Folder|earlier') { throw 'unexpected crash-block content' }
        if ((@($lines -like 'Tail:*') -join '|') -ne (($before | ForEach-Object { "Tail: $_" }) -join '|')) { throw 'tail before crash block' }
        $swLine = @($lines -like 'Switches: *') | Select-Object -First 1
        if (-not $swLine -or $swLine -notlike '*XIAOHU_AMD_HEAP_INDEX_SPLIT=unset*VICTORY_DLSS=1 VICTORY_FRAMEGEN=0*') { throw "run switches mismatch: $swLine" }
        $neutral = 'Verdict:   the game stopped at an early breakpoint (cause unknown)'
        if ($lines -notcontains $neutral) { throw 'unknown offset verdict' }
        $run.Layer = Read-LayerNote ($head.Replace('+0x123','+0x2219650')) $run.Layer.At
        if ((Get-FailureLines $run $none) -notcontains $neutral) { throw 'Series S verdict before first frame' }
        $run.Stage = 6
        if (-not ((Get-FailureLines $run $none) -like 'Verdict:*Series S with DLAA*VICTORY_MENU_DLSS=quality*')) { throw 'Series S first frame verdict' }
        $run.Header = $header.Replace('series-s','series-x')
        if ((Get-FailureLines $run $none) -notcontains $neutral) { throw 'Series X verdict' }
        $run.Layer = Read-LayerNote ($head.Replace('+0x123','+0x00022106e0')) $run.Layer.At
        if (-not ((Get-FailureLines $run $none) -like 'Verdict:*own start-up check*Windows 10*')) { throw 'large read verdict' }
        $run.Header += ' VICTORY_READ_BOUNCE=1'
        if (-not ((Get-FailureLines $run $none) -like 'Verdict:*although the read bounce was on')) { throw 'bounce verdict' }
        $run.Layer.At = $run.First.AddSeconds(16)
        if ((Get-FailureLines $run $none) -like 'Verdict:*own start-up check*') { throw 'late breakpoint called early' }
        $foreignVerdict = "Verdict:   this crash record is from another build of the program, not from this folder's victory.exe"
        $run.Layer.Module = $otherImage
        if ((Get-FailureLines $run $none) -notcontains $foreignVerdict) { throw 'foreign layer verdict' }
        $run.Layer.Module = 'example.dll'
        Add-LayerFrame $run.Layer "  #9  $otherImage+0x123"
        if ((Get-FailureLines $run $none) -notcontains $foreignVerdict) { throw 'foreign image in stack' }
        $run.Layer = $null
        $foreignEvent = Read-CrashRecord 'Windows Error Reporting' ($werXml.Replace('amdxc64.dll',$otherImage))
        if ((Get-FailureLines $run @{Records=@($app,$foreignEvent)}) -notcontains $foreignVerdict) { throw 'foreign WER verdict' }
        foreach ($module in 'nvwgf2umx.dll','amdxc64.dll','example.dll') {
            $run.Layer = Read-LayerNote "VIctory: unhandled exception 0xc0000005 at $module+0x123 (read 0x0: nothing mapped there)" $t
            $verdict = @((Get-FailureLines $run $none) -like 'Verdict:*')
            if ($verdict.Count -ne 1 -or $verdict[0] -notlike "*$module*" -or $verdict[0] -notmatch 'driver crashed|access violation') { throw "external module verdict: $module" }
        }
        # Exercise normal fallback selection through VICTORY_HOME without touching any installed log.
        $savedHome = $env:VICTORY_HOME
        try {
            $env:VICTORY_HOME = $dir
            $crashDir = New-Item -ItemType Directory -Path (Join-Path $dir 'data\7952987A') -Force
            $history = Join-Path $crashDir.FullName 'crashes.log'
            $epoch = [DateTimeOffset]::FromUnixTimeSeconds(1800000000).UtcDateTime
            $gpu = 'VIctory: host GPU failure: ' + ('x' * 400)
            $entries = @('unix time 1799999999, process 1', $head,
                'unix time 1800000000, process 2', $head,
                'unix time 1800000130, process 3', $gpu, '  #0  stale.dll+0xabc',
                'unix time 1800000131, process 4', $head)
            [IO.File]::WriteAllLines($history, $entries)
            $run.Layer = $null
            $lines = @(Get-FailureLines $run $none 'release' '' $epoch $epoch.AddSeconds(10) | ForEach-Object { Protect-Text $_ $ctx })
            $gpuLine = @($lines -like 'Layer:*host GPU failure*')
            if ($gpuLine.Count -ne 1 -or $gpuLine[0].Length -ne 300 -or $lines -like 'Frames:*') { throw 'GPU note at inclusive upper bound' }
            $run.Layer = Read-LayerNote $head $t
            if ((Get-FailureLines $run $none 'release' '' $epoch $epoch.AddSeconds(10)) -like 'Layer:*host GPU failure*') { throw 'history replaced play-log note' }
            [IO.File]::WriteAllLines($history, @($entries[0,1,7,8]))
            if (Find-LayerNote $epoch $epoch.AddSeconds(10)) { throw 'out-of-window history entry' }
            [IO.File]::WriteAllLines($history, @('unix time 1800000000, process 2') + $block)
            $note = Find-LayerNote $epoch $epoch
            if ($note.At -ne $epoch -or ($note.Frames -join ' < ') -ne $frames) { throw 'history frames or inclusive lower bound' }

            # A known cause and a commit note stand between the head and the registers: the frames are read all the same.
            [IO.File]::WriteAllLines($history, @('unix time 1800000000, process 2', $block[0], '  known cause: a made-up one', '  what helps: nothing (docs/x.md, +0x123)', '  Windows refused memory') + $block[1..($block.Count - 1)])
            if (((Find-LayerNote $epoch $epoch).Frames -join ' < ') -ne $frames) { throw 'frames below a known cause' }

            # A host abort names its whole stack in one line, in the words of today and in those before 3.1.10.
            $abortTail = ' on thread ThreadId(7) (victim (a) b): victory.exe+0x10 (fn 0x8+0x8) < C:\Users\Private Example\ucrtbase.dll+0x20 < 0x7ff812345678 < demo.dll+0x30'
            foreach ($abortWords in 'ends with exit code 3, or 0xC0000409 if the C runtime reports the fault', 'exits with code 3') {
                $abortHead = "host abort (the process $abortWords)$abortTail"
                [IO.File]::WriteAllLines($history, @('unix time 1800000000, process 2', $abortHead, '  title said: private title text'))
                [IO.File]::WriteAllLines($logPath, ($opening + $before + $abortHead + '# victory exit code: 3'))
                $abortRun = Read-RunLog $logPath
                foreach ($abortNote in $abortRun.Layer, (Find-LayerNote $epoch $epoch)) {
                    if (-not $abortNote -or $abortNote.Summary -ne 'host abort (exit code 3)' -or
                        ($abortNote.Frames -join ' < ') -ne 'victory.exe+0x10 (fn 0x8+0x8) < ucrtbase.dll+0x20 < demo.dll+0x30') { throw "host abort not read: $($abortNote.Summary) $($abortNote.Frames -join ' < ')" }
                }
                $abortLines = @(Get-FailureLines $abortRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
                if ($abortLines -notcontains 'Layer:     host abort (exit code 3)' -or ($abortLines -join ' ') -match 'Private Example|title text') { throw 'host abort lines' }
            }

            # Shader-in-flight crash record: Compiling: appears right after Frames:, from both run log and crashes.log,
            # and rejects any path/name injected into a being-made line.
            $amdHead = 'xiaohu: unhandled exception 0xc0000005 at amdxc64.dll+0x861b9f (read 0x8: nothing mapped there)'
            $amdBlock = @(
                $amdHead,
                '  rax 0x0',
                '  r8 0x0',
                '  #0  amdxc64.dll+0x861b9f',
                '  #1  amdxc64.dll+0x861c10',
                '  being made: thread 4216 [vertex 1a2b3c4d5e6f7081, pixel 9a8b7c6d5e4f3021 (replacement)] (faulting, pipelines created: 17)',
                '  being made: thread 4220 [compute 191ecaed66eea3b1 (replacement)] (pipelines created: 17)',
                '  being made: thread 9999 [C:\Users\Private Example\bad.dxil] (pipelines created: 17)',
                '  title said: private title text'
            )
            $wantCompiling = 'Compiling: vertex 1a2b3c4d5e6f7081 (translated), pixel 9a8b7c6d5e4f3021 (replacement); compute 191ecaed66eea3b1 (replacement)'
            [IO.File]::WriteAllLines($logPath, ($opening + $amdBlock))
            $amdRun = Read-RunLog $logPath
            $amdLines = @(Get-FailureLines $amdRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            $fi = [array]::IndexOf($amdLines, 'Frames:    amdxc64.dll+0x861b9f < amdxc64.dll+0x861c10')
            $ci = [array]::IndexOf($amdLines, $wantCompiling)
            if ($fi -lt 0 -or $ci -ne ($fi + 1)) { throw 'Compiling line missing or not immediately after Frames' }
            if (($amdLines -join ' ') -match 'Private Example|bad\.dxil') { throw 'private path leaked via Compiling line' }

            [IO.File]::WriteAllLines($history, @('unix time 1800000000, process 9') + $amdBlock)
            $histNote = Find-LayerNote $epoch $epoch
            if (-not $histNote -or ($histNote.Compiling -join '; ') -ne $wantCompiling.Substring(11)) { throw 'history Compiling line mismatch' }

            # Abort / fail-fast (0xC0000409) fallback: no Layer: block, shader captured from first-creation log line.
            $intelRows = @(
                $header,
                "$(& $st 1)  INFO xiaohu_gpu::pipeline::host: pipelines: the first creation on this card: thread 100 [compute 191ecaed66eea3b1 (replacement)]",
                '# victory exit code: -1073740791'
            )
            [IO.File]::WriteAllLines($logPath, $intelRows)
            $intelRun = Read-RunLog $logPath
            $intelApp = Read-CrashRecord 'Application Error' '<Event><EventData><Data Name="AppName">victory.exe</Data><Data Name="ModuleName">igc-default64.dll</Data><Data Name="ExceptionCode">c0000409</Data><Data Name="FaultingOffset">00001234</Data></EventData></Event>'
            $intelLines = @(Get-FailureLines $intelRun @{Records=@($intelApp)} 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            if ($intelLines -notcontains 'Compiling: compute 191ecaed66eea3b1 (replacement) (last logged)') { throw 'abort fallback Compiling line missing' }

            # Extended AMD diagnostics: Calling: line, >8 frames with victory.exe (fn ...) offset, and AMD Switches on/off.
            $extRows = @(
                $header,
                "$(& $st 1)  INFO xiaohu_gpu::amdgen: is_amd=true device_id=0x7590 amd_gen=`"RDNA4`" heap_index_split=1 heap_first_lane=1 no_live_quads=1 coherent_views=1 bvh_fences=1 wave32_fallback=1 wave32_lane_mask=1 loop_exit=1 join_edges=1 scalar_clamp=1 rq_lane_guard=1 worker_cap=1 compiler_guard=1 guard_waits=1 sampler_guard=1 compare_split=1 leave_out=1 glass_prepass=0 amd switches: effective settings",
                $amdHead,
                '  rax 0x0',
                '  r8 0x0'
            ) + (0..9 | ForEach-Object { "  #$_  amdxc64.dll+0x$(($_ + 1) * 100)" }) + @(
                '  #10 victory.exe+0x12345 (fn 0x12300+0x45)',
                '  being made: thread 4216 [compute 191ecaed66eea3b1 (translated)] (faulting, pipelines created: 5)',
                '  calling: thread 4216 CreatePipelineState (faulting)',
                '  calling: thread 4220 ExecuteCommandLists',
                '  calling: thread 9999 C:\Users\Private\bad'
            )
            [IO.File]::WriteAllLines($logPath, $extRows)
            $extRun = Read-RunLog $logPath
            $extLines = @(Get-FailureLines $extRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            $extFramesLine = $extLines | Where-Object { $_.StartsWith('Frames:    ') } | Select-Object -First 1
            if (-not $extFramesLine -or $extFramesLine -notlike '*victory.exe+0x12345 (fn 0x12300+0x45)*') { throw "Frames line truncated or missing fn offset: $extFramesLine" }
            if ($extLines -notcontains 'Calling:   thread 4216 CreatePipelineState (faulting); thread 4220 ExecuteCommandLists') { throw "Calling line mismatch: $($extLines -join ' | ')" }
            $extSwLine = $extLines | Where-Object { $_.StartsWith('Switches: ') } | Select-Object -First 1
            if ($extSwLine -notlike '*XIAOHU_AMD_HEAP_INDEX_SPLIT=on*XIAOHU_AMD_COMPILER_GUARD=on*XIAOHU_AMD_GLASS_PREPASS=off*') { throw "AMD Switches line mismatch: $extSwLine" }
            if (($extLines -join ' ') -match 'Private\\bad') { throw 'private path leaked via Calling line' }

            # Intel / XIAOHU_PIPELINE_TRACE flushed per-creation trace: prints Last creation: on non-clean exit,
            # rejects private paths, and stays silent on clean exit.
            $traceRows = @(
                $header,
                "$(& $st 1)  INFO xiaohu_gpu::pipeline::host: pipelines: trace: creating root signature: thread 100 [compute 191ecaed66eea3b1 (replacement)]",
                "$(& $st 2)  INFO xiaohu_gpu::pipeline::host: pipelines: trace: creating mesh pipeline (cached blob): thread 100 [mesh 1a2b3c4d5e6f7081 (translated), pixel 9a8b7c6d5e4f3021 (replacement)]",
                "$(& $st 3)  INFO xiaohu_gpu::pipeline::host: pipelines: trace: creating compute pipeline (no blob): thread 100 [C:\Users\Private Example\bad.dxil]",
                '# victory exit code: -1073740791'
            )
            [IO.File]::WriteAllLines($logPath, $traceRows)
            $traceRun = Read-RunLog $logPath
            $traceLines = @(Get-FailureLines $traceRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            $wantLast = 'Last creation: mesh pipeline (cached blob): mesh 1a2b3c4d5e6f7081 (translated), pixel 9a8b7c6d5e4f3021 (replacement)'
            if ($traceLines -notcontains $wantLast) { throw "Last creation line mismatch: $($traceLines -join ' | ')" }
            if (($traceLines -join ' ') -match 'Private Example|bad\.dxil') { throw 'private path leaked via Last creation line' }

            # Intel effective switches reported cleanly in Switches: line.
            $intelSwRows = @(
                $header,
                "$(& $st 1)  INFO xiaohu_gpu::device: Xiaohu host device: created on high-performance adapter (VICTORY_ADAPTER / XIAOHU_ADAPTER overrides) adapter=Intel(R) Arc(TM) B580 Graphics vendor=0x8086 device=0xe20b own_memory_mb=12288",
                "$(& $st 1)  INFO xiaohu_gpu::intelgen: is_intel=true real_intel=true test_vendor=false device_id=0xe20b intel_gen=`"Xe2`" no_background_work=1 igc_lock=1 max_cs_dxil_kb=1536 single_submit=auto copy_guard=1 cmd_sig_unlock=1 mesh_rest=bind intel switches: effective settings",
                '# victory exit code: -1073740791'
            )
            [IO.File]::WriteAllLines($logPath, $intelSwRows)
            $intelSwRun = Read-RunLog $logPath
            $intelSwLines = @(Get-FailureLines $intelSwRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            $intelSwLine = $intelSwLines | Where-Object { $_.StartsWith('Switches: ') } | Select-Object -First 1
            if ($intelSwLine -notlike '*XIAOHU_INTEL_NO_BACKGROUND_WORK=on*XIAOHU_INTEL_IGC_LOCK=on*XIAOHU_INTEL_MAX_CS_DXIL_KB=1536*XIAOHU_INTEL_SINGLE_SUBMIT=auto*XIAOHU_INTEL_COPY_GUARD=on*XIAOHU_INTEL_CMD_SIG_UNLOCK=on*XIAOHU_INTEL_MESH_REST=bind*') {
                throw "Intel Switches line mismatch: $intelSwLine"
            }

            # Root signature as last creation before abrupt termination (no exit code line).
            $traceRsRows = @(
                $header,
                "$(& $st 1)  INFO xiaohu_gpu::pipeline::host: pipelines: trace: creating root signature: thread 100 [compute 02384a60fda6f2d0 (translated)]"
            )
            [IO.File]::WriteAllLines($logPath, $traceRsRows)
            $traceRsRun = Read-RunLog $logPath
            $traceRsLines = @(Get-FailureLines $traceRsRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            if ($traceRsLines -notcontains 'Last creation: root signature: compute 02384a60fda6f2d0 (translated)') { throw "Root signature Last creation mismatch: $($traceRsLines -join ' | ')" }

            # Clean exit (exit code 0) suppresses Last creation:.
            $traceCleanRows = @(
                $header,
                "$(& $st 1)  INFO xiaohu_gpu::pipeline::host: pipelines: trace: creating compute pipeline (no blob): thread 100 [compute 02384a60fda6f2d0 (translated)]",
                '# victory exit code: 0'
            )
            [IO.File]::WriteAllLines($logPath, $traceCleanRows)
            $traceCleanRun = Read-RunLog $logPath
            $traceCleanLines = @(Get-FailureLines $traceCleanRun $none 'release' '' | ForEach-Object { Protect-Text $_ $ctx })
            if ($traceCleanLines -like 'Last creation:*') { throw "Last creation printed on clean exit: $($traceCleanLines -join ' | ')" }
        } finally { $env:VICTORY_HOME = $savedHome }
        $window = & {
            $runEnd = $t.AddMinutes(5); $followingRun = $runEnd.AddMinutes(1)
            function Get-WinEvent($FilterHashtable) {
                if ($FilterHashtable.StartTime -ne $runEnd.AddMinutes(-3) -or $FilterHashtable.EndTime -ne $followingRun.AddTicks(-1)) { throw 'wrong lookup window' }
                foreach ($xmlText in @($werXml.Replace('victory.exe','other.exe'),$werXml,$werXml.Replace('amdxc64.dll','older.dll'))) {
                    $event = [pscustomobject]@{ ProviderName = 'Windows Error Reporting'; XmlText = $xmlText }
                    $event | Add-Member ScriptMethod ToXml { $this.XmlText }
                    $event
                }
            }
            Get-RunCrash $t $runEnd $followingRun
        }
        if ($window.Records.Count -ne 1 -or $window.Records[0].Module -ne 'amdxc64.dll') { throw 'crash record correlation failed' }
        $denied = & {
            function Get-WinEvent { throw [UnauthorizedAccessException]::new('test') }
            Get-RunCrash $t $t $null
        }
        if ($denied.Status -ne 'access denied') { throw 'Application log denial not reported' }
        Test-RunEventWindow (Join-Path $dir 'event-window')
        Test-ReportKeepsItsEnd (Join-Path $dir 'long-report')
        Test-PanicNotes (Join-Path $dir 'panics')
        Test-PrivacyMask (Join-Path $dir 'mask')
        if ($report.Count -gt 70 -or @($report -like 'Tail:*' | Where-Object Length -gt 160).Count) { throw 'report length exceeded' }

        # Extended v2.3 diagnostics & privacy self-test: startup header, health 10s, long_frames attribution,
        # CPU background steal, FG selection/Reflex/1X fallback/drops, RT BLAS/evictions/backlog, deduplicated last 5 warnings, and DRED/TDR.
        $extRows = @(
            "$(& $st 0)  INFO victory::startup: version=0.1.0 git_rev=v2.3-test profile=release console=series-s dlss_asked=true dlss_avail=true dlss_mode=performance fg_dlss=true fg_fsr=false fg_vfg=false victory build and launch profile",
            "$(& $st 1)  INFO victory_gpu::startup: startup hardware: adapter=`"NVIDIA GeForce RTX 4070`" vendor=0x10de device=0x2786 driver=32.0.16.1088 vram_mb=12282 dxgi_budget_mb=11242 dxgi_used_mb=72 ram_total_mb=31850 ram_avail_mb=18000 commit_limit_mb=70000 threads=16 shader_cache_key=0123456789abcdef pipeline_lib=loaded (30 MB)",
            "$(& $st 1)  INFO victory_gpu::startup: startup switches (paths redacted): VICTORY_HW_RT=1 VICTORY_HW_RT_BLAS=1 VICTORY_STREAM_BOUND=1 VICTORY_HOME=<path> | effective: hw_rt=1 bvh_miss=1 thin=1 stream_bound=1 long_frame_lines=1 dred=light",
            "$(& $st 2)  INFO victory_gpu::streamline: FG selection: requested=auto chosen=DLSS-G reason=dlss_g_supported",
            "$(& $st 2)  INFO victory_gpu::streamline: Streamline FG/Reflex device state: dlss_g_ready=true reflex_active=true pcl_active=true reflex_code=0",
            "$(& $st 3)  WARN victory_gpu::streamline: DLSS Frame Generation: slDLSSGSetOptions failed; FG fell back to 1X OUT code=3 result=eErrorInvalidParameter",
            "$(& $st 4)  INFO victory_gpu::hwrt: hardware DXR 1.1 RT manager initialized (VICTORY_HW_RT=1)",
            "$(& $st 10)  INFO victory_gpu::host: 40.0 fps, 25.0 ms/frame (10.0 preparing: copies 4.0 ms 2.0 MB, textures 1.0 ms 1.0 MB; 2.0 on the GPU; 1.0 copying back 1.0 MB), 4500 draws/frame, dropped 1 without a host pipeline (0 being made) and 2 indirect (0 of all these left out on purpose: x)",
            "$(& $st 12)  INFO victory_gpu::frame_times: frame times: 40 frames, median 24.5 ms, p95 29.0, p99 42.0, longest 1860.1; 1 over 50 ms, 1 over 100 ms",
            "$(& $st 12)  INFO victory_gpu::host::long_frames: CPU over 1.002 s wall: process 5.453 CPU-s, system idle 0.078/16.250 CPU-s, 12 list workers 2.109 CPU-s; 0 long frames capped",
            "$(& $st 12)  INFO victory_gpu::host::long_frames: long frame 1860.1 ms: 4750 draws; preparing 22.0 ms (copies 6.6, textures 0.0, refresh 5.6, lists_steps 8.8, descriptor records/sweep 0.2, submit_lock 0.0); title_wait 1821.3, waiting_for_lists 10.2, queue_wait 0.0; remap settles 0.0, card waits 0.0, relay landing 4.4, estimated card queued 26.7, present 20.1 (dxgi 20.0, streamline 0.1); 0 pipeline waits 0.0 ms, MakeResident 30.7 ms, page_faults +1200, avail_ram 288 MB, proc_ram 8200 MB, sys_idle 0.1/16.0 cores (bg_steal 10.7), foreground true",
            "$(& $st 15)  INFO victory_gpu::health: health 10s: frames=400 median=24.5 ms p95=29.0 p99=42.0 max=1860.1 (>33ms: 15 [33-50ms: 14], >50ms: 1, >100ms: 1); ram_ws=7800 MB (peak 8400) ram_priv=9100 MB avail_ram=6000 MB (min 288) page_faults=+25000 (total 9000000); vram=8800/11242 MB; unsized_win=12 (48 MB); MakeResident=4500 (1820.5 ms, max 43.1 ms); shaders=1200 warm / 4 cold; pipelines=3100 lib / 12 made (loaded); fg_drops=7 (untagged=1); cpu_idle_min=0.1/16.2 cores (bg_steal_max=10.7)",
            "$(& $st 16)  INFO victory_gpu::hwrt: hardware RT BLAS memory: budget 1024 MB, live 612 MB (850 BLAS), pinned 12 MB; evicted 42 (96 MB), 0 evicted now",
            "$(& $st 16)  INFO victory_gpu::hwrt: hardware RT budget (per frame 32 builds+rehydrates / 32 MB inputs, 64 refits): deferred builds 10, rehydrates 5, refits 18; per frame at most 32 given, 8 deferred; at most 20 waiting, 3 now; frames with a backlog 14; chunks 0; past the budget (postbuild/copy) 0",
            "$(& $st 17)  WARN victory_gpu::streamline::fsr: FSR 3 frame generation: C:\Users\$user\Desktop\VIctory\amd-sdk\FidelityFX\bin\amd_fidelityfx_framegeneration_dx12.dll is missing; it stays off folder=C:\Users\$user\Desktop\VIctory\amd-sdk\FidelityFX\bin"
        )
        # 25 noisy repeated warnings + 4 distinct warnings (verify deduplication keeps last 5 unique and scrubs paths).
        for ($i = 1; $i -le 25; $i++) { $extRows += "$(& $st 18)  WARN victory_gpu::draw: noisy warning $i" }
        $wi = 0
        foreach ($w in 'alpha','beta','gamma','delta') { $wi++; $extRows += "$(& $st (19 + $wi))  WARN victory_gpu::test: unique $w warn for Jane Example at D:\Backups\Sam Placeholder\f$wi.bin" }
        $extRows += "$(& $st 25) ERROR victory_gpu::host: host GPU device removed after a submission of 4 lists; device removed: DXGI_ERROR_DEVICE_HUNG (0x887A0006): hung; DRED device state hung (1); page fault at 0xdeadbeef; a list stopped at command 12 of 40 (op 5) of `"list0`"; last submission: 4 lists (frame 99)"
        [IO.File]::WriteAllLines($logPath, $extRows)
        $script:Log = $logPath; $script:GameDir = $fakeGame; $script:NoSave = $true; $script:ExtraNames = @('Jane Example')
        $extReport = @(Invoke-Report)
        $extAll = $extReport -join "`n"
        $extNeed = @(
            'log build v2.3-test (release)',
            'DXGI budget 11242 MB',
            'Config:    hw_rt=1',
            '33-50ms: 14 (>33ms: 15)',
            'title_wait 1821',
            'avail_ram 288MB',
            'max bg steal 10.',
            'DLSS-G (requested=auto, reason=dlss_g_supported)',
            'Reflex=on PCL=on',
            '1X fallback: code 3 (eErrorInvalidParameter)',
            'gen-frame drops=7 (untagged=1)',
            'key=0123456789abcdef',
            'shaders=1200 warm/4 cold',
            'RAM peak 8400 MB / settled 7800 MB',
            'min avail 288 MB',
            'unsized windows peak 12 (48 MB)',
            'STREAM_BOUND=1',
            'MakeResident 4500 (1820.5 ms, max 43.1 ms)',
            'RayTrace:  DXR 1.1 active; BLAS live 850 (612/1024 MB); evicted 42 (96 MB); backlog: refits deferred 18',
            'Warnings:  31 WARN lines (7 unique; last 5 unique:)',
            '25x victory_gpu::draw: noisy warning',
            'GPU fault: reason: DXGI_ERROR_DEVICE_HUNG (0x887A0006)',
            'Verdict:   GPU device hung / TDR (DXGI_ERROR_DEVICE_HUNG 0x887A0006)'
        )
        foreach ($n in $extNeed) { if ($extAll.IndexOf($n) -lt 0) { $bad++; Write-Host "MISSING in extended report: $n" } }
        foreach ($n in @($ctxNames + $secret)) {
            if ($extAll.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $bad++; Write-Host "LEAK in extended report: $n" }
        }
        if ($extReport.Count -gt 70) { throw "extended report length exceeded ($($extReport.Count))" }

        # Silent VRAM FG drop test: Streamline returns status 0x0 and drops_total=0 while producing
        # 0 generated frames (shown <= presents_on) or reporting skipped_gen > drops_total.
        $silentRows = @(
            "# console=series-s build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality VICTORY_FRAMEGEN=1 VICTORY_FRAMEGEN_X=2",
            "$(& $st 2)  INFO victory_gpu::streamline: FG selection: requested=auto chosen=DLSS-G reason=dlss_g_supported",
            "$(& $st 10)  INFO victory_gpu::host: 25.0 fps, 40.0 ms/frame (10.0 preparing: copies 4.0 ms 2.0 MB, textures 1.0 ms 1.0 MB; 2.0 on the GPU; 1.0 copying back 1.0 MB), 3500 draws/frame, dropped 0 without a host pipeline (0 being made) and 0 indirect (0 of all these left out on purpose: x)",
            "$(& $st 12)  INFO victory_gpu::streamline: DLSS Frame Generation: 30 presents with it on, 0 off, 30 frames shown by it (status 0x0, drops_total=0, untagged=0, reflex=true, pcl=true)",
            "$(& $st 14)  INFO victory_gpu::streamline: DLSS Frame Generation: 20 presents with it on, 0 off, 0 frames shown by it (status 0x0, drops_total=0, untagged=0, reflex=true, pcl=true, skipped_gen=65)"
        )
        [IO.File]::WriteAllLines($logPath, $silentRows, [Text.UTF8Encoding]::new($false))
        $silentRep = (@(Invoke-Report)) -join "`n"
        if ($silentRep.IndexOf('gen-frame drops=50 (silent/VRAM=50) (skipped_gen=65)') -lt 0) {
            throw "silent VRAM FG drop reporting wrong: $silentRep"
        }

        # Pre-world FG drop gating + skipped_gen/VRAM-headroom parsing + word-boundary redaction test.
        $flexCtx = New-PrivacyContext @() @('flex')
        $flexLine = Protect-Text 'FrameGen:  DLSS 2x; Reflex=on+boost; owner flex' $flexCtx
        if ($flexLine -ne 'FrameGen:  DLSS 2x; Reflex=on+boost; owner <user>') {
            throw "word-boundary username redaction failed: $flexLine"
        }
        $preWorldRows = @(
            "# console=series-x build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality VICTORY_FRAMEGEN=1 VICTORY_FRAMEGEN_X=2",
            "$(& $st 5)  INFO xiaohu_gpu::dlssfg: frame generation DLSS 2x: per second 0.0 frames generated by DLSS and 0.0 by FSR, 30.0 presented by it, 30.0 of the title's frames; per frame of the title 0.00 input copies, 1.00 presented as they are for no submitted dispatch, 0.00 for no camera, 0.00 read back at once, 0.00 failed with DLSS and 0.00 with FSR; 0.00 VRAM-headroom guarded, 0.00 resets, 0.00 late, 0.00 dropped, skipped_gen=0",
            "$(& $st 10)  INFO xiaohu_gpu::host: 55.0 fps, 18.2 ms/frame (3.0 ms preparing: copies 1.0 ms 1.0 MB; 5.0 ms on the GPU; 0.2 ms copying back 0.1 MB), 3200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions",
            "$(& $st 15)  INFO xiaohu_gpu::dlssfg: frame generation DLSS 2x: per second 55.0 frames generated by DLSS and 0.0 by FSR, 110.0 presented by it, 55.0 of the title's frames; per frame of the title 1.00 input copies, 0.00 presented as they are for no submitted dispatch, 0.00 for no camera, 0.00 read back at once, 0.00 failed with DLSS and 0.00 with FSR; 0.15 VRAM-headroom guarded, 0.00 resets, 0.00 late, 0.00 dropped, skipped_gen=7"
        )
        [IO.File]::WriteAllLines($logPath, $preWorldRows, [Text.UTF8Encoding]::new($false))
        $preRun = Read-RunLog $logPath
        if ($preRun.FgSilentDrops -ne 0 -or $preRun.XiaohuFgNoInputsRate -ne 0.0 -or $preRun.FgSkippedGenTotal -ne 7 -or [math]::Abs($preRun.XiaohuFgVramGuardedRate - 0.15) -gt 0.001) {
            throw "pre-world FG gating or skipped_gen/vram-guard parse wrong: drops=$($preRun.FgSilentDrops) noIn=$($preRun.XiaohuFgNoInputsRate) skip=$($preRun.FgSkippedGenTotal) vguard=$($preRun.XiaohuFgVramGuardedRate)"
        }
        $preRep = (@(Invoke-Report)) -join "`n"
        if ($preRep.IndexOf('diag: vram-guard 0.15/f') -lt 0 -or $preRep.IndexOf('gen-frame drops=0 (skipped_gen=7)') -lt 0 -or $preRep.IndexOf('no-in') -ge 0) {
            throw "pre-world FG report formatting wrong: $preRep"
        }

        # Dual-GPU AMD iGPU + NVIDIA dGPU atomic selection test (Ryzen 9 9955HX3D + RTX 5090 Laptop 24 GB).
        $lcPath = Join-Path $PSScriptRoot 'launch-checks.ps1'
        if (Test-Path -LiteralPath $lcPath -PathType Leaf) {
            . $lcPath
            $dualLaptop = @(
                [pscustomobject]@{ Name = 'AMD Radeon(TM) 610M'; DedicatedMB = [int64]2048; DriverVersion = '32.0.21045.29003'; HasMonitor = $true },
                [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 5090 Laptop GPU'; DedicatedMB = [int64]24463; DriverVersion = '32.0.15.7283'; HasMonitor = $false }
            )
            $picked = Select-BestCard $dualLaptop '' 0
            if (-not $picked -or $picked.Name -ne 'NVIDIA GeForce RTX 5090 Laptop GPU' -or $picked.DedicatedMB -ne 24463 -or $picked.DriverVersion -ne '32.0.15.7283' -or $picked.IsIntegrated) {
                throw "dual-GPU laptop selected wrong card: $($picked | ConvertTo-Json -Compress)"
            }
            if (Test-CardWithoutDlss $picked.Name) { throw 'RTX 5090 Laptop mistakenly flagged as no-DLSS' }
            if ($picked.ScreenOn -ne 'AMD Radeon(TM) 610M') { throw "the screen on the processor's graphics was not seen: '$($picked.ScreenOn)'" }
            $ownScreen = Select-BestCard @([pscustomobject]@{ Name = 'NVIDIA GeForce RTX 4070'; DedicatedMB = [int64]12282; DriverVersion = '32.0.16.1088'; HasMonitor = $true }, $dualLaptop[0]) '' 0
            if ($ownScreen.ScreenOn) { throw "a card with its own screen was told to have none: '$($ownScreen.ScreenOn)'" }
            # PCI Express link words: full and x8 links say nothing more, x4 of generation 4 and x8 of 3 do.
            foreach ($case in @(@(16, 16, 4, 'PCIe x16', $false), @(8, 8, 4, 'PCIe x8', $false), @(8, 16, 5, 'PCIe x8 (the card can x16)', $false),
                    @(4, 16, 4, 'PCIe x4 (the card can x16)', $true), @(8, 16, 3, 'PCIe x8 (the card can x16)', $true), @(0, 0, 0, '', $false))) {
                $lw = Format-CardLink @{ Lanes = $case[0]; MaxLanes = $case[1]; MaxGen = $case[2] }
                if ($lw.Short -ne $case[3] -or [bool]$lw.Advice -ne $case[4]) { throw "card link words wrong for x$($case[0]) of x$($case[1]) gen $($case[2]): $($lw.Short) / $($lw.Advice)" }
            }
            # Fast and slow cores in plain words.
            $tightCores = Format-CoresLine @{ Mode = 'Fast'; Fast = 8; Slow = 16; LowPower = 0; FastProcessors = 8 }
            if ($tightCores -notlike '8 fast, 16 slow; the game was held to the fast ones*they offer 8 threads*') { throw "cores line wrong: $tightCores" }
            if ((Format-CoresLine @{ Mode = 'Fast'; Fast = 8; Slow = 16; LowPower = 0; FastProcessors = 12 }) -like '*they offer*') { throw 'cores line calls 12 fast processors few' }
            if ((Format-CoresLine @{ Mode = 'Hybrid'; Fast = 4; Slow = 8; LowPower = 2; FastProcessors = 8 }) -ne '4 fast, 8 slow, 2 low-power; the game used fast and slow ones') { throw 'hybrid cores line wrong' }
            if ((Format-CoresLine @{ Mode = 'Fast'; Fast = 4; Slow = 8; LowPower = 2; FastProcessors = 8; JobRoom = $true }) -ne '4 fast, 8 slow, 2 low-power; the game''s job and background threads could use the slow ones too, its others were held to the fast ones') { throw 'job room cores line wrong' }
            if (Format-CoresLine $null) { throw 'cores line without two kinds of core' }
            $pickedNamed = Select-BestCard $dualLaptop '610M' 0
            if (-not $pickedNamed -or $pickedNamed.Name -ne 'AMD Radeon(TM) 610M' -or $pickedNamed.DedicatedMB -ne 2048 -or $pickedNamed.DriverVersion -ne '32.0.21045.29003') {
                throw 'VICTORY_ADAPTER override mixed card fields'
            }
            # Capped 32-bit DWORD (-1) on NVIDIA dGPU with nvidia-smi fallback must beat 512 MB iGPU.
            $cappedLaptop = @(
                [pscustomobject]@{ Name = 'AMD Radeon(TM) 610M'; DedicatedMB = [int64]512; DriverVersion = '32.0.21045.29003'; HasMonitor = $true },
                [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 5090 Laptop GPU'; DedicatedMB = [int64]-1; DriverVersion = '32.0.15.7283'; HasMonitor = $false }
            )
            $pickedSmi = Select-BestCard $cappedLaptop '' 24463
            if (-not $pickedSmi -or $pickedSmi.Name -ne 'NVIDIA GeForce RTX 5090 Laptop GPU' -or $pickedSmi.DedicatedMB -ne 24463) {
                throw 'capped DWORD NVIDIA dGPU with nvidia-smi fallback failed'
            }
            # Desktop dual-dGPU preserves monitor preference (RTX 5070 with monitor beats RTX 5060 Ti without monitor).
            $desktopDual = @(
                [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 5070'; DedicatedMB = [int64]12288; DriverVersion = '32.0.15.7283'; HasMonitor = $true },
                [pscustomobject]@{ Name = 'NVIDIA GeForce RTX 5060 Ti'; DedicatedMB = [int64]16384; DriverVersion = '32.0.15.7283'; HasMonitor = $false }
            )
            if ((Select-BestCard $desktopDual '' 0).Name -ne 'NVIDIA GeForce RTX 5070') { throw 'desktop dual-dGPU monitor rule broke' }
            # APU-only handheld/laptop still resolves its Radeon 780M cleanly.
            $apuOnly = @([pscustomobject]@{ Name = 'AMD Radeon(TM) 780M'; DedicatedMB = [int64]4096; DriverVersion = '32.0.21045.29003'; HasMonitor = $true })
            if ((Select-BestCard $apuOnly '' 0).Name -ne 'AMD Radeon(TM) 780M') { throw 'APU-only selection broke' }
            # Intel Arc discrete (A-series/B-series/Mobile/Pro) vs integrated (Arc Graphics / Iris Xe / UHD).
            foreach ($arcDisc in @('Intel(R) Arc(TM) A770 Graphics', 'Intel(R) Arc(TM) A770M Graphics', 'Intel(R) Arc(TM) B580 Graphics', 'Intel(R) Arc(TM) Pro A60M Graphics', 'Intel(R) Arc(TM) Pro B60 Graphics', 'Intel(R) Arc(TM) Mobile Graphics')) {
                if (Test-IntegratedCard $arcDisc) { throw "discrete Intel Arc misclassified as integrated: $arcDisc" }
            }
            foreach ($arcInt in @('Intel(R) Arc(TM) Graphics', 'Intel(R) Arc(TM) 140V GPU', 'Intel(R) Iris(R) Xe Graphics', 'Intel(R) UHD Graphics 770')) {
                if (-not (Test-IntegratedCard $arcInt)) { throw "integrated Intel GPU misclassified as discrete: $arcInt" }
            }
            $arcLaptop = @(
                [pscustomobject]@{ Name = 'Intel(R) Iris(R) Xe Graphics'; DedicatedMB = [int64]2048; DriverVersion = '32.0.101.6078'; HasMonitor = $true },
                [pscustomobject]@{ Name = 'Intel(R) Arc(TM) Pro A60M Graphics'; DedicatedMB = [int64]8192; DriverVersion = '32.0.101.6078'; HasMonitor = $false }
            )
            if ((Select-BestCard $arcLaptop '' 0).Name -ne 'Intel(R) Arc(TM) Pro A60M Graphics') { throw 'Intel Arc Pro dGPU selection broke' }
        } else {
            Write-Host 'note: launch-checks.ps1 absent in this tree; skipped dual-GPU Select-BestCard unit tests'
        }

        # Synthetic 105-min dual-GPU victory-nvidia-play-*.log fixture (VICTORY_LOG=warn, Turkish 0x8007000E,
        # VICTORY_MENU_ARGS containing --set 'VICTORY_DLSS=1', and NVIDIA files stored in VICTORY_HOME).
        $playLog = Join-Path $dir 'victory-nvidia-play-20261205-013845-28292.log'
        $pStart = [datetime]::Parse('2026-12-05T01:38:45.000000Z', $inv, [Globalization.DateTimeStyles]'AdjustToUniversal,AssumeUniversal')
        $pst = { param($sec) $pStart.AddSeconds($sec).ToString('yyyy-MM-ddTHH:mm:ss.ffffff', $inv) + 'Z' }
        $trOom = "Bu i$([char]0x015F)lemi tamamlamak i$([char]0x00E7)in yeterli bellek kayna$([char]0x011F)$([char]0x0131) yok. (0x8007000E)"
        $savedHome2 = $env:VICTORY_HOME
        $savedSl2 = $env:VICTORY_STREAMLINE_DIR
        try {
            $env:VICTORY_HOME = $dir
            $env:VICTORY_STREAMLINE_DIR = ''
            $fakeSl = Join-Path $dir 'nvidia-sdk\Streamline\bin\x64'
            New-Item -ItemType Directory -Force $fakeSl | Out-Null
            foreach ($f in 'sl.interposer.dll','sl.common.dll','sl.dlss.dll','sl.dlss_g.dll','sl.reflex.dll','sl.pcl.dll','nvngx_dlss.dll','nvngx_dlssg.dll') {
                [IO.File]::WriteAllText((Join-Path $fakeSl $f), 'x')
            }
            $playRows = @(
                "# console=series-x build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality VICTORY_FRAMEGEN=0 VICTORY_LOG=warn VICTORY_MENU_ARGS=play '$fakeGame\game_scarlett_master.exe' --res '1440' --dlss 'quality' --fg-type 'auto' --fps 1000 --set 'VICTORY_DLSS=1' --set 'VICTORY_FRAMEGEN=0' VICTORY_MENU_CONSOLE=series-x VICTORY_MENU_DLSS=quality VICTORY_MENU_FPS=1000 VICTORY_MENU_FRAMEGEN=0 VICTORY_MENU_RES=1440 VICTORY_STREAMLINE_DIR=$fakeSl",
                "$(& $pst 43) ERROR streamline: [02-39-28][streamline][error][tid:36152][42s:681ms:197us]commonInterface.cpp:559[slEvaluateFeature] feature failed",
                "$(& $pst 3300)  WARN victory_gpu::pipeline::host: host pipeline refused error=$trOom shaders=[compute 7f61193d2c0e5f22]",
                "$(& $pst 6333)  WARN victory_gpu::draw: textures picked by index: the card has no room for more; they wait",
                "$(& $pst 6338)  WARN victory_gpu::draw: a texture picked by index changed after its upload with nothing to tell of it: uploaded again",
                "$(& $pst 6343)  WARN victory_gpu::texture: prelude upload left out: the host wrote the texture after the list that samples it was recorded"
            )
            [IO.File]::WriteAllLines($playLog, $playRows, (New-Object Text.UTF8Encoding($false)))
            $playRun = Read-RunLog $playLog
            if ($playRun.InfoLines -ne 0 -or $playRun.WarnLines -ne 4 -or $playRun.Errors -ne 1) { throw '105-min play log counts wrong' }
            if ($playRun.Oom -ne 1) { throw 'non-English Turkish 0x8007000E not counted' }
            if ($playRun.Stage -ne 6) { throw "105-min play log stage expected 6, got $($playRun.Stage)" }
            if ($playRun.ExeArg -ne "$fakeGame\game_scarlett_master.exe") { throw "victory play ExeArg missed: $($playRun.ExeArg)" }
            $playMode = Get-ModeText $playRun.Header
            if ($playMode -notlike '*Series X 1440, DLSS quality, no frame generation, no frame cap*') { throw "victory play Mode corrupted by VICTORY_MENU_ARGS: $playMode" }
            $playFail = @(Get-FailureLines $playRun $none 'release' 'Windows 11 Pro' $pStart ($pStart.AddSeconds(6343)))
            if (-not ($playFail -like 'Last step: rendering (INFO lines suppressed*')) { throw "105-min play log Last step wrong: $($playFail -join ' | ')" }
            if (-not ($playFail -like 'Files now: D3D12Core.dll not needed (Windows 11) | NVIDIA 8/8 files*')) { throw "victory play Files now missed VICTORY_HOME Streamline or Win11 D3D12: $($playFail -join ' | ')" }
            if (-not ($playFail -like 'Switches: *VICTORY_DLSS=1 VICTORY_FRAMEGEN=0*')) { throw 'victory play Switches wrong' }
            # Full Invoke-Report run with empty $GameDir to verify privacy extraction from VICTORY_MENU_ARGS=play '...'
            $script:Log = $playLog; $script:GameDir = ''; $script:NoSave = $true
            $playRep = @(Invoke-Report)
            $playAll = $playRep -join "`n"
            foreach ($needPlay in @('105 min', 'Series X 1440, DLSS quality, no frame generation, no frame cap', 'World:     not measurable (0 INFO lines in log', '1 pipelines refused for want of memory (0x8007000E)', 'NVIDIA 8/8 files')) {
                if ($playAll.IndexOf($needPlay) -lt 0) { throw "105-min play report missing: $needPlay" }
            }
            foreach ($n in @($ctxNames + ($secret | Where-Object { $_ -ne 'Thing' }))) {
                if ($playAll.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "LEAK in 105-min play report: $n" }
            }
        } finally {
            $env:VICTORY_HOME = $savedHome2
            $env:VICTORY_STREAMLINE_DIR = $savedSl2
        }

        # Xiaohu v3 / Xiaohu log fixture: xiaohu_gpu::host 5s + times between presents, framewaits + cardzones,
        # DLSS + MVFG 2x + Reflex boost + silent FG drop, pipeline::make/blobs, hostmem VRAM over-budget,
        # BAR1 GPU_UPLOAD, stall, DRED/TDR DXGI_ERROR_DEVICE_HUNG, victory.exe WER record, and Find-RunLog fallback.
        $v3Log = Join-Path $dir 'xiaohu-v3-20261205-200000.log'
        $v3Rows = @(
            "# console=series-x build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality XIAOHU_CARD_TIMES=1 VICTORY_MENU_ARGS=play '$fakeGame\game_scarlett_master.exe' --res '1440'",
            "$(& $st 1)  INFO xiaohu_gpu::host: host device: D3D12 device made",
            "$(& $st 1)  INFO xiaohu_loader::console_insn: this processor lacks: clwb, clzero, monitorx, mwaitx, rdpru, sse4a; patched ahead of time: clwb (8), clzero (10), monitorx (2), mwaitx (2), insertq (19) sites=41 pages=19 clwb=8 clzero=10 monitorx=2 mwaitx=2 insertq=19",
            "$(& $st 12)  INFO xiaohu_loader::console_insn: emulated by exception: 14200 a second (clwb 14000, clzero 200)",
            "$(& $st 1)  INFO xiaohu_gpu::host: supported=true way=`"GPU_UPLOAD`" card memory the CPU maps",
            "$(& $st 2)  INFO xiaohu_gpu::pipeline::blobs: folder=blobs-abcdef0123456789 build=1 interface_key=2 cache_uuid=3 pipeline blobs: this host's entries (vkd3d-proton's build, its shader interface key and the driver's cache UUID)",
            "$(& $st 2)  INFO xiaohu_gpu::pipeline::make: listed=1500 queued=1480 quad_mask_variants=12 without_a_stored_shader=0 ms=420 pipelines: those of the title's creations in earlier runs are queued",
            "$(& $st 3)  INFO xiaohu_gpu::pipeline::make: made=1480 loaded_with_blob=1450 skipped_with_blob=10 created_without_blob=20 pipelines: every queued one is made, the title gets its input",
            "$(& $st 4)  INFO xiaohu_gpu::dlss: render=1706x960 output=2560x1440 perf_quality=Quality preset=K flags=0x1 DLSS: feature made",
            "$(& $st 4)  INFO xiaohu_gpu::mvfg: ms=18 MVFG frame generation: 5 passes compiled",
            "$(& $st 4)  INFO xiaohu_gpu::dlssfg: generated_each=1 MVFG frame generation: on, 1 generated to each frame of the title (2x)",
            "$(& $st 4)  INFO xiaohu_gpu::reflex: boost=true Reflex: low latency mode on; the update thread sleeps before each game tick for as long as the driver says",
            "$(& $st 4)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: not available (not an AMD card)",
            "$(& $st 5)  INFO xiaohu_gpu::host: width=2560 height=1440 format=24 tearing=true swap chain: presenting to a window",
            "$(& $st 5)  INFO xiaohu_gpu::host: V-Sync: off (frames shown at once; tearing possible on a fixed-refresh screen)",
            "$(& $st 5) DEBUG xiaohu_gpu::host: video memory as the system counts it, right after the swap chain is made: the card's own: budget 11200 MB, in use 8200 MB, 0 MB could still be reserved, 0 MB reserved; the PC's shared with the card: budget 16000 MB, in use 500 MB, 0 MB could still be reserved, 0 MB reserved",
            "$(& $st 10)  INFO xiaohu_gpu::host: 58.5 fps, 17.1 ms/frame (3.2 ms preparing: copies 1.1 ms 2.0 MB; 5.0 ms on the GPU; 0.4 ms copying back 0.2 MB), 3200 draws/frame; dropped per frame: 1 without a host pipeline (0 being made), 2 indirect executions",
            "$(& $st 10)  INFO xiaohu_gpu::host: times between presents over 290 frames: shortest 14.0 ms, median 17.1, 95th percentile 19.5, 99th 22.8, longest 41.2; change from one to the next: median 0.5 ms, 95th percentile 2.1, largest 9.4",
            "$(& $st 10)  INFO xiaohu_gpu::cardzones: the card's time by what ran (XIAOHU_CARD_TIMES), per frame over 290 frames: graphics queue 8.40 ms in 12 kinds, compute queue 1.30 ms in 4 kinds, 0.0 marks not taken (list full)",
            "$(& $st 10)  INFO xiaohu_gpu::framewaits: the title's own Sleep calls (XIAOHU_CARD_TIMES), per frame over 290 frames, by the place in the title's image that called (the return address; the heaviest of 9 places, 4.25 ms in all of them, threads added up): +0x1234 Sleep(0) 10.0 calls, 2.500 ms asleep, 0.200 ms between the calls of a loop; +0x5678 Sleep(1) 1.0 calls, 1.500 ms asleep, 0.000 ms between the calls of a loop",
            "$(& $st 10)  INFO xiaohu_gpu::framewaits: the title's frame in the layer (XIAOHU_CARD_TIMES), per frame over 290 frames: its calls as ms inside (calls a frame, the longest in ms): ExecuteCommandLists 1.15 (10.0, 0.42); the present 0.85 (1.0, 2.10); of the waits for a frame event 0.9 a frame slept, 3.40 ms; from the title's signal of a fence to the fence's value: 0x1234 2.0 a frame, 3.10 ms on average, 7.60 at most",
            "$(& $st 15) DEBUG xiaohu_gpu::dlssfg:   frame generation by MVFG: per second 58.0 frames generated; per frame of the title 0.02 failed; since the start 1 contexts made",
            "$(& $st 15) DEBUG xiaohu_gpu::dlssfg:   frame generation MVFG 2x: per second 0.0 frames generated by DLSS and 0.0 by FSR, 58.5 presented by it, 58.5 of the title's frames; per frame of the title 1.00 input copies, 0.00 presented as they are for no submitted dispatch, 0.01 for no camera, 0.00 read back at once, 0.00 failed with DLSS and 0.00 with FSR",
            "$(& $st 20) DEBUG xiaohu_gpu::hostmem: the layer's memory on the host device, MB, as the card's use passes its budget: on the card 9000: a 9000; free in the layer's heaps there 100 (of it in the streamed textures' heaps 50); in the PC's memory 1000: b 1000; free in the layer's heaps there 50; the system's count: the card's own memory in use 11400 of a budget of 11200, the PC's shared with the card in use 600 of 16000",
            "$(& $st 25)  WARN xiaohu_gpu::stall: stall: no frame for 10 s; every thread's stack follows (said once)",
            "$(& $st 26) ERROR xiaohu_gpu::host: host GPU device removed after a submission of 3 lists; device removed: DXGI_ERROR_DEVICE_HUNG (0x887A0006); page fault at 0xcafebabe; inside [`"stream_tex`"]; a list stopped at command 5 of 20 (op 12)"
        )
        [IO.File]::WriteAllLines($v3Log, $v3Rows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $v3Log; $script:GameDir = ''; $script:NoSave = $true; $script:ExtraNames = @('Jane Example')
        $v3Rep = @(Invoke-Report)
        $v3All = $v3Rep -join "`n"
        $v3Need = @(
            'Xiaohu v3 run report',
            'V-Sync=off',
            'median 58.5 rendered a second',
            'median 17.1 ms, p95 19.5, p99 22.8',
            'Slow:      longest 41 ms; frame-to-frame step p95 2.1 ms, max 9.4 ms',
            'FrameWait: card gfx 8.4 ms / cmp 1.3 ms; title Sleep 4.25 ms/frame (9 places, top +0x1234 Sleep(0) 2.500 ms); layer: exec 1.15 ms, present 0.85 ms, event sleep 3.40 ms, fence max 7.6 ms',
            'Emulated:  this processor lacks: clwb, clzero, monitorx, mwaitx, rdpru, sse4a; patched ahead of time: clwb (8), clzero (10), monitorx (2), mwaitx (2), insertq (19); emulated by exception: 14200 a second (clwb 14000, clzero 200)',
            'upscaler=DLSS Quality preset K 1706x960->2560x1440',
            'MVFG 2x',
            'Reflex=on+boost',
            'Anti-Lag 2=not available (not an AMD card)',
            'MVFG (5 passes, 1 ctx)',
            'gen-frame drops=58 (silent/VRAM=58)',
            'blobs=blobs-abcdef0123456789',
            'pipelines=1450 lib/20 made',
            'preload=1480 in 420 ms',
            'past its budget in 1 s',
            'peak VRAM 11400/11200 MB; BAR1=GPU_UPLOAD',
            'VRAM pools: card 9000 MB (a 9000); free heaps 100 MB (at 11400/11200 MB)',
            'Stall:     card stall evidence written (1 lines)',
            'GPU fault: reason: DXGI_ERROR_DEVICE_HUNG (0x887A0006); page fault: 0xcafebabe (inside ["stream_tex"]); stopped: 5 of 20 (op 12)',
            'Verdict:   GPU device hung / TDR (DXGI_ERROR_DEVICE_HUNG 0x887A0006)'
        )
        foreach ($n in $v3Need) { if ($v3All.IndexOf($n) -lt 0) { $bad++; Write-Host "MISSING in v3 report: $n" } }
        # Multiline hostmem continuation parsing + XIAOHU_REPORT_VRAM_POOLS switch precedence.
        $hmLog = Join-Path $dir 'xiaohu-hostmem-multi.log'
        [IO.File]::WriteAllLines($hmLog, @(
            "# console=series-x build=release",
            "$(& $st 1)  INFO xiaohu_gpu::host: host device: D3D12 device made",
            "$(& $st 20)  INFO xiaohu_gpu::hostmem: the layer's memory on the host device, MB, while the card is over its budget: on the card 8820: streamed textures 4200 (kept mip textures 3100), alias pool 1800, render targets 1100, geometry 900, copies 400;",
            "  free in the layer's heaps there 140 (of it in the streamed textures' heaps 60);",
            "  in the PC's memory 900: upload 900;",
            "  the system's count: the card's own memory in use 11800 of a budget of 11200, the PC's shared with the card in use 700 of 16000;",
            "  on the card and in no pool (the runtime's and the driver's, DLSS's, the swap chain, pipelines, descriptor heaps): 2980"
        ), (New-Object Text.UTF8Encoding($false)))
        $savedVpPrimary = $env:XIAOHU_REPORT_VRAM_POOLS; $savedVpAlias = $env:VICTORY_REPORT_VRAM_POOLS
        try {
            Remove-Item Env:XIAOHU_REPORT_VRAM_POOLS -ErrorAction SilentlyContinue
            Remove-Item Env:VICTORY_REPORT_VRAM_POOLS -ErrorAction SilentlyContinue
            $script:Log = $hmLog
            $hmAll = (@(Invoke-Report)) -join "`n"
            foreach ($n in @(
                'past its budget in 1 s',
                'peak VRAM 11800/11200 MB',
                'VRAM pools: card 8820 MB (streamed textures 4200 (kept mip textures 3100), alias pool 1800, render targets 1100, geometry 900); free heaps 140 MB; unnamed/driver 2980 MB (at 11800/11200 MB)'
            )) {
                if ($hmAll.IndexOf($n) -lt 0) { $bad++; Write-Host "MISSING in multiline hostmem report: $n" }
            }
            $env:XIAOHU_REPORT_VRAM_POOLS = '0'
            $hmOff = (@(Invoke-Report)) -join "`n"
            if ($hmOff.IndexOf('VRAM pools:') -ge 0) { $bad++; Write-Host 'VRAM pools line still emitted when XIAOHU_REPORT_VRAM_POOLS=0' }
            $env:XIAOHU_REPORT_VRAM_POOLS = '1'; $env:VICTORY_REPORT_VRAM_POOLS = '0'
            $hmWin = (@(Invoke-Report)) -join "`n"
            if ($hmWin.IndexOf('VRAM pools:') -lt 0) { $bad++; Write-Host 'XIAOHU_REPORT_VRAM_POOLS=1 failed to beat VICTORY_REPORT_VRAM_POOLS=0' }
        } finally {
            if ($null -eq $savedVpPrimary) { Remove-Item Env:XIAOHU_REPORT_VRAM_POOLS -ErrorAction SilentlyContinue } else { $env:XIAOHU_REPORT_VRAM_POOLS = $savedVpPrimary }
            if ($null -eq $savedVpAlias) { Remove-Item Env:VICTORY_REPORT_VRAM_POOLS -ErrorAction SilentlyContinue } else { $env:VICTORY_REPORT_VRAM_POOLS = $savedVpAlias }
        }
        # Anti-Lag 2 start/runtime log variants: on (+ periodic stats line), off (not asked for), nested-paren not available, runtime disabled.
        $al2Cases = @(
            @{ Lines = @(
                    "$(& $st 1)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: on",
                    "$(& $st 6)  INFO xiaohu_gpu::antilag2:   Anti-Lag 2: 300 updates before a game tick since the last line, 1.2 ms in the driver on average, the longest 4.0 ms; limiter passed 0 (XIAOHU_ANTILAG2_LIMIT=0); marks: end of frame 0, real frame 0, generated frame 0 (XIAOHU_ANTILAG2_FG_MARKS=0)"
                ); Want = 'Anti-Lag 2=on' },
            @{ Lines = @("$(& $st 1)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: off (not asked for)"); Want = 'Anti-Lag 2=off' },
            @{ Lines = @("$(& $st 1)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: not available (AmdExtD3DCreateInterface failed (0x80004002))"); Want = 'Anti-Lag 2=not available (AmdExtD3DCreateInterface failed (0x80004002))' },
            @{ Lines = @("$(& $st 2)  WARN xiaohu_gpu::antilag2: hresult=0x80004005 Anti-Lag 2: disabled for this run (UpdateAntiLagState(sleep) returned 0x80004005)"); Want = 'Anti-Lag 2=off (disabled: UpdateAntiLagState(sleep) returned 0x80004005)' }
        )
        $al2Idx = 0
        foreach ($tc in $al2Cases) {
            $al2Idx++
            $al2Log = Join-Path $dir "al2-$al2Idx.log"
            [IO.File]::WriteAllLines($al2Log, (@("$(& $st 0)  INFO xiaohu_gpu::host: host device: D3D12 device made") + $tc.Lines), (New-Object Text.UTF8Encoding($false)))
            $script:Log = $al2Log; $script:GameDir = ''; $script:NoSave = $true
            $al2Out = (@(Invoke-Report) -join "`n")
            if ($al2Out.IndexOf($tc.Want) -lt 0) { $bad++; Write-Host "MISSING Anti-Lag 2 case $al2Idx ($($tc.Want))" }
        }
        foreach ($n in @($ctxNames + ($secret | Where-Object { $_ -ne 'Thing' }))) {
            if ($v3All.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $bad++; Write-Host "LEAK in v3 report: $n" }
        }
        if ($v3Rep.Count -gt 70) { throw "v3 report length exceeded ($($v3Rep.Count))" }
        # Xiaohu v3.0 '# xiaohu=v3.0 ...' header, xiaohu_gpu::device host card, Settings line (FPS cap, FG, upscaler,
        # upscaler conflict, low-FPS-cap warning), and Tail redaction of '# xiaohu=...'.
        $v3HdrLog = Join-Path $dir 'victory-nvidia-20261207-233934-4124.log'
        $v3HdrRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_MENU_DLSS=off VICTORY_MENU_FRAMEGEN=0 VICTORY_MENU_FPS=30 VICTORY_REFLEX=off VICTORY_UPSCALER=dlss XIAOHU_FRAME_RATE=30 XIAOHU_UPSCALER=fsr VICTORY_MENU_ARGS=-Exe '$fakeGame\game_scarlett_master.exe'",
            "$(& $st 1)  INFO xiaohu_gpu::device: Xiaohu host device: created on high-performance adapter (VICTORY_ADAPTER / XIAOHU_ADAPTER overrides) adapter=NVIDIA GeForce RTX 3080 vendor=0x10de device=0x2206 own_memory_mb=10240 vram_tier=`"10GB`" recommended_fg_cap=2 wave_lane_count_min=32 override_active=false",
            "$(& $st 2)  INFO xiaohu_gpu::frame: frame interval: asked by the title interval=33.333ms title=33.333ms period=3 flags=0",
            "$(& $st 8)  INFO xiaohu_gpu::host: 2.9 fps, 346.6 ms/frame (0.1 ms preparing: copies 0.0 ms 0.0 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 1 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions"
        )
        [IO.File]::WriteAllLines($v3HdrLog, $v3HdrRows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $v3HdrLog; $script:GameDir = ''; $script:NoSave = $true
        $v3HdrRep = (@(Invoke-Report)) -join "`n"
        foreach ($needHdr in @(
            'Mode:      Series S, no DLSS, no frame generation',
            'Settings:  FPS cap=30 fps (XIAOHU_FRAME_RATE); FG=off; upscaler=fsr (conflict: XIAOHU_UPSCALER=fsr vs VICTORY_UPSCALER=dlss); Reflex=off',
            'Direct3D:  host card NVIDIA GeForce RTX 3080',
            'Tail: # launcher settings (see Mode)'
        )) {
            if ($v3HdrRep.IndexOf($needHdr) -lt 0) { $bad++; Write-Host "MISSING in v3 header report: $needHdr" }
        }
        foreach ($n in @($ctxNames + ($secret | Where-Object { $_ -ne 'Thing' }))) {
            if ($v3HdrRep.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $bad++; Write-Host "LEAK in v3 header report: $n" }
        }
        $lowCapLog = Join-Path $dir 'victory-nvidia-lowcap.log'
        $lowCapRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: XIAOHU_FRAME_RATE=3 VICTORY_MENU_FRAMEGEN=0 VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality",
            "$(& $st 2)  INFO xiaohu_gpu::frame: frame interval: asked by the title interval=333.333ms title=333.333ms period=3 flags=0"
        )
        [IO.File]::WriteAllLines($lowCapLog, $lowCapRows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $lowCapLog; $script:GameDir = ''; $script:NoSave = $true
        $lowCapRep = (@(Invoke-Report)) -join "`n"
        foreach ($needLow in @(
            'Settings:  FPS cap=3 fps (XIAOHU_FRAME_RATE) [interval 333.3 ms] [WARNING: absurdly low FPS cap (3 fps < 10)]; FG=off; upscaler=DLSS quality',
            'Verdict:   absurdly low frame-rate cap in force (absurdly low FPS cap (3 fps < 10); check Settings line and victory-settings.txt)'
        )) {
            if ($lowCapRep.IndexOf($needLow) -lt 0) { $bad++; Write-Host "MISSING in low-cap report: $needLow`n$lowCapRep" }
        }
        # The limit where nobody chose one, by the screen's rate.
        $byScreenLog = Join-Path $dir 'victory-nvidia-byscreen.log'
        [IO.File]::WriteAllLines($byScreenLog, @(
                "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_MENU_FRAMEGEN=2 VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality",
                "$(& $st 1)  INFO xiaohu_hle::settings::by_screen: frame rate limit at the start: 60; screen=144 Hz; frame generation=2x; why: nobody chose one, and it goes by the screen (XIAOHU_FRAME_RATE_BY_SCREEN)",
                "$(& $st 1)  INFO victory::in_effect: in effect: mode: console=Series S (launcher); output=1920x1080 (default); upscaler=DLSS quality (default); fg=DLSS 2x (default); fps_cap=60 fps (default for this screen)",
                "$(& $st 2)  INFO xiaohu_gpu::frame: frame interval: asked by the title interval=16.666667ms title=16.667ms period=3 flags=0"
            ), (New-Object Text.UTF8Encoding($false)))
        $script:Log = $byScreenLog; $script:GameDir = ''; $script:NoSave = $true
        $byScreenRep = (@(Invoke-Report)) -join "`n"
        foreach ($needBy in 'FPS cap=60 fps (default for this screen);', 'cap 60 fps (default for this screen)') {
            if ($byScreenRep.IndexOf($needBy) -lt 0) { $bad++; Write-Host "MISSING in by-screen report: $needBy`n$byScreenRep" }
        }
        $audioStallLog = Join-Path $dir 'victory-nvidia-audiostall.log'
        $audioStallRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality",
            "$(& $st 1)  INFO xiaohu_hle::modules::wasapi: audio: WASAPI endpoint opened name=`"Oculus Virtual Audio Device`" flow=0 role=0",
            "$(& $st 4)  WARN xiaohu_hle::modules::wasapi: audio: WASAPI endpoint stalled (consumed 0 frames; likely an inactive virtual or disconnected audio device) name=`"Oculus Virtual Audio Device`" stalled_ms=1600"
        )
        [IO.File]::WriteAllLines($audioStallLog, $audioStallRows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $audioStallLog; $script:GameDir = ''; $script:NoSave = $true
        $audioStallRep = (@(Invoke-Report)) -join "`n"
        foreach ($needAudio in @(
            'Audio:     a virtual sound device (STALLED (0 frames consumed; select active speakers/headphones in Windows))',
            'Verdict:   Windows default audio device stalled (a virtual sound device; pick active speakers/headphones in Windows Sound settings)'
        )) {
            if ($audioStallRep.IndexOf($needAudio) -lt 0) { $bad++; Write-Host "MISSING in audio-stall report: $needAudio`n$audioStallRep" }
        }
        # The device stood still (sleep of the PC), the silent stand-in took over, the device came back: no fault to report.
        $audioBackLog = Join-Path $dir 'victory-nvidia-audioback.log'
        $audioBackRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality",
            "$(& $st 1)  INFO xiaohu_hle::modules::wasapi: audio: WASAPI spatial stream activated name=Speakers (USB DAC) sample_rate=48000 max_frames=480 max_dynamic=0 period_ms=10 has_event=true",
            "$(& $st 4)  WARN xiaohu_hle::modules::wasapi: audio: WASAPI endpoint stalled (spatial stream: 0 frames consumed / EventHandle not signaled) name=Speakers (USB DAC) stalled_ms=1503 updates=11651",
            "$(& $st 5)  WARN xiaohu_hle::modules::wasapi: audio: switching stalled WASAPI spatial stream to clock-paced null sink (silent fallback so the game does not stall) name=Speakers (USB DAC) stalled_ms=2506 updates=11651 host_passes=11651",
            "$(& $st 8)  INFO xiaohu_hle::modules::wasapi: audio: the WASAPI endpoint plays again; the title's sound goes to it name=Speakers (USB DAC)"
        )
        [IO.File]::WriteAllLines($audioBackLog, $audioBackRows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $audioBackLog; $script:GameDir = ''; $script:NoSave = $true
        $audioBackRep = (@(Invoke-Report)) -join "`n"
        if ($audioBackRep.IndexOf('Audio:     speakers (ok; stood still 1x and came back)') -lt 0 -or $audioBackRep.IndexOf('audio device stalled') -ge 0) {
            $bad++; Write-Host "a sound device that came back is reported as stalled:`n$audioBackRep"
        }
        # A device that ran dry: counts add up, the cause is that of the longest hole.
        $audioDryLog = Join-Path $dir 'victory-nvidia-audiodry.log'
        $audioDryRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality",
            "$(& $st 1)  INFO xiaohu_hle::modules::wasapi: audio: WASAPI spatial stream activated name=Speakers (USB DAC) sample_rate=48000 max_frames=480 max_dynamic=0 period_ms=10 has_event=true",
            "$(& $st 4)  INFO xiaohu_hle::modules::wasapi: audio: the device ran dry (heard as crackle or a dropout; the longest one is described) name=Speakers (USB DAC) holes=1 lost_ms=80 longest_ms=95 ran_ms=2 asked_again=true pc_busy_percent=99 cause=`"all processors were taken`"",
            "$(& $st 8)  INFO xiaohu_hle::modules::wasapi: audio: the device ran dry (heard as crackle or a dropout; the longest one is described) name=Speakers (USB DAC) holes=2 lost_ms=20 longest_ms=25 ran_ms=20 asked_again=true pc_busy_percent=50 cause=`"the title's sound thread worked that long`"",
            "$(& $st 9)  INFO xiaohu_hle::modules::wasapi: audio: the XMA decoder came late to emptied voices (single sounds may have been cut; XIAOHU_XMA_PRIORITY=2 puts it before other work) late=3 longest_ms=41 pc_busy_percent=99",
            "$(& $st 9)  INFO xiaohu_hle::modules::wasapi: audio: the XMA decoder came too late and single sounds had a hole (the longest is given; XIAOHU_XMA_PRIORITY=2 puts it before other work) cut=2 longest_ms=12 pc_busy_percent=99",
            "$(& $st 9)  INFO xiaohu_hle::modules::wasapi: audio: single sounds began late, as the XMA decoder had other work or no processor (nothing was cut, unless one goes on from another) began_late=4 longest_ms=25 pc_busy_percent=99"
        )
        [IO.File]::WriteAllLines($audioDryLog, $audioDryRows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $audioDryLog; $script:GameDir = ''; $script:NoSave = $true
        $audioDryRep = (@(Invoke-Report)) -join "`n"
        if ($audioDryRep.IndexOf('Audio:     speakers (ok; ran dry 3x, 100 ms in all; the longest: all processors were taken; decoder late 7x; single sounds cut 2x)') -lt 0) {
            $bad++; Write-Host "a sound device that ran dry is not reported:`n$audioDryRep"
        }
        $ptLog = Join-Path $dir 'victory-nvidia-playthrough.log'
        $ptHead = '# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_DLSS=1'
        foreach ($pt in @(@(' INFO xiaohu::run: saves: a playthrough of its own is played playthrough=p20261226-133712', 'Playing:   playthrough p20261226-133712, with its own saves'),
                @(' WARN xiaohu::run: saves: the first playthrough is played instead of the chosen one: its name is lost', 'Playing:   the first playthrough, because'))) {
            [IO.File]::WriteAllLines($ptLog, @($ptHead, "$(& $st 1) $($pt[0])"), (New-Object Text.UTF8Encoding($false)))
            $script:Log = $ptLog; $script:GameDir = ''; $script:NoSave = $true
            if (((@(Invoke-Report)) -join "`n").IndexOf($pt[1]) -lt 0) { $bad++; Write-Host "the playthrough is not in the report: $($pt[1])" }
        }
        # Unquoted tracing Display (%name) format emitted by wasapi.rs on real runs.
        $audioOkLog = Join-Path $dir 'victory-nvidia-audiook.log'
        $audioOkRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality",
            "$(& $st 1)  INFO xiaohu_hle::modules::wasapi: audio: WASAPI endpoint opened name=Speakers (USB DAC) flow=0 role=0"
        )
        [IO.File]::WriteAllLines($audioOkLog, $audioOkRows, (New-Object Text.UTF8Encoding($false)))
        $audioOkRun = Read-RunLog $audioOkLog
        if ($audioOkRun.AudioEndpoint -ne 'Speakers (USB DAC)') { $bad++; Write-Host "unquoted WASAPI endpoint name missed: '$($audioOkRun.AudioEndpoint)'" }
        # BAR1=off hints: Windows 10, Windows 11, and NVAPI -104 refusal.
        if ((Format-Bar1Tail 'off' $false 'Windows 10 Pro 22H2') -ne '; BAR1=off (Windows 10: nothing to do)') { throw 'BAR1 Win10 hint wrong' }
        if ((Format-Bar1Tail 'off' $false 'Windows 11 Home 26H2') -ne '; BAR1=off (Windows 11: turn on Resizable BAR in BIOS if available)') { throw 'BAR1 Win11 hint wrong' }
        if ((Format-Bar1Tail 'off' $true 'Windows 10 Pro 22H2') -ne '; BAR1=off (this card and driver do not offer it: nothing to turn on)') { throw 'BAR1 CVV refused hint wrong' }
        if ((Format-Bar1Tail 'GPU_UPLOAD' $false 'Windows 11 Pro 24H2') -ne '; BAR1=GPU_UPLOAD') { throw 'BAR1 GPU_UPLOAD tail wrong' }
        $cvvRefLog = Join-Path $dir 'xiaohu-v3-20261208-031900.log'
        [IO.File]::WriteAllLines($cvvRefLog, @(
            "$(& $st 1)  INFO xiaohu_gpu::nvapi: status=-104 NVAPI CPU-visible vidmem: this card and driver do not offer it (NVAPI_NOT_SUPPORTED): nothing to turn on",
            "$(& $st 1)  INFO xiaohu_gpu::host: supported=false cvv=`"not_supported`" card memory the CPU maps (this card and driver do not offer NVAPI CVV: nothing to turn on)"
        ), (New-Object Text.UTF8Encoding($false)))
        $cvvRefRun = Read-RunLog $cvvRefLog
        if ($cvvRefRun.Bar1Note -ne 'off' -or -not $cvvRefRun.Bar1CvvRefused) { throw "BAR1 CVV refused log parse wrong: note=$($cvvRefRun.Bar1Note) refused=$($cvvRefRun.Bar1CvvRefused)" }
        # V-Sync ON self-test case: Settings: line reports V-Sync=on from the start line.
        $vsyncOnLog = Join-Path $dir 'xiaohu-v3-vsync-on.log'
        [IO.File]::WriteAllLines($vsyncOnLog, @(
            '# console=series-s build=release switches: XIAOHU_VSYNC=1',
            "$(& $st 1)  INFO xiaohu_gpu::host: host device: D3D12 device made",
            "$(& $st 5)  INFO xiaohu_gpu::host: width=1920 height=1080 format=24 tearing=false swap chain: presenting to a window",
            "$(& $st 5)  INFO xiaohu_gpu::host: V-Sync: on (frames shown at the next refresh)"
        ), (New-Object Text.UTF8Encoding($false)))
        $script:Log = $vsyncOnLog; $script:GameDir = ''; $script:NoSave = $true
        $vsyncOnRep = (@(Invoke-Report)) -join "`n"
        if ($vsyncOnRep -notmatch '(?m)^Settings:.*V-Sync=on\b') { $bad++; Write-Host "MISSING in vsync-on report: Settings: ... V-Sync=on`n$vsyncOnRep" }
        # victory.exe WER record and untagged xiaohu-image-*.dll (standard in clean-Xiaohu) must not trigger foreign-build verdict.
        $xiaohuWer = Read-CrashRecord 'Windows Error Reporting' ($werXml.Replace('victory.exe','victory.exe'))
        if (-not $xiaohuWer -or $xiaohuWer.App -ne 'victory.exe' -or $xiaohuWer.Module -ne 'amdxc64.dll') { throw 'victory.exe WER record missed' }
        $v3Run = Read-RunLog $v3Log
        $v3Run.DeviceRemoved = ''
        $v3Run.Layer = Read-LayerNote 'xiaohu: unhandled exception 0xc0000005 at xiaohu-image-b99f876b74d4a77f.dll+0x123' $t
        $xiaohuFail = @(Get-FailureLines $v3Run $none 'release' '')
        if ($xiaohuFail -like '*another build of the program*') { throw 'xiaohu-image falsely flagged as foreign build' }
        if ($xiaohuFail -notcontains 'Verdict:   victory.exe crashed (0xc0000005)') { throw "unexpected xiaohu-image verdict: $($xiaohuFail -like 'Verdict:*')" }
        # Find-RunLog discovery: victory\logs (xiaohu-v3-*.log) and xiaohu\logs fallback.
        $fakeLocal = Join-Path $dir 'fake-local'
        $vLogDir = Join-Path $fakeLocal 'victory\logs'
        $lLogDir = Join-Path $fakeLocal 'xiaohu\logs'
        New-Item -ItemType Directory -Force $lLogDir | Out-Null
        $lLogFile = Join-Path $lLogDir 'xiaohu-fallback.log'
        [IO.File]::WriteAllText($lLogFile, 'fallback')
        $savedVLogFile = $env:VICTORY_LOG_FILE; $savedLLogFile = $env:XIAOHU_LOG_FILE; $savedVHome = $env:VICTORY_HOME; $savedLHome = $env:XIAOHU_HOME
        try {
            $env:VICTORY_LOG_FILE = ''; $env:XIAOHU_LOG_FILE = ''; $env:VICTORY_HOME = ''; $env:XIAOHU_HOME = ''
            if ((Find-RunLog $fakeLocal) -ne $lLogFile) { throw 'Find-RunLog xiaohu\logs fallback failed' }
            New-Item -ItemType Directory -Force $vLogDir | Out-Null
            $xLogFile = Join-Path $vLogDir 'xiaohu-v3-20261205-200500.log'
            [IO.File]::WriteAllText($xLogFile, 'v3')
            (Get-Item -LiteralPath $xLogFile).LastWriteTime = (Get-Date).AddMinutes(1)
            if ((Find-RunLog $fakeLocal) -ne $xLogFile) { throw 'Find-RunLog victory\logs xiaohu-v3 discovery failed' }
            # Another project's newer logs in the same folder (foreign filename or foreign crate targets) must be ignored.
            $otherName = Join-Path $vLogDir 'otherapp-20261205-201000.log'
            [IO.File]::WriteAllText($otherName, "2026-12-05T20:10:00.000000Z  INFO other_gpu::host: started`r`n")
            (Get-Item -LiteralPath $otherName).LastWriteTime = (Get-Date).AddMinutes(2)
            $otherCrates = Join-Path $vLogDir 'victory-20261205-201100.log'
            [IO.File]::WriteAllText($otherCrates, "# console=series-s`r`n2026-12-05T20:11:00.000000Z  INFO other_hle::main: started`r`n")
            (Get-Item -LiteralPath $otherCrates).LastWriteTime = (Get-Date).AddMinutes(3)
            if ((Find-RunLog $fakeLocal) -ne $xLogFile) { throw 'Find-RunLog picked another project''s log' }
            Write-Host 'ok: Find-RunLog ignores foreign filenames and foreign crate targets'
        } finally {
            $env:VICTORY_LOG_FILE = $savedVLogFile; $env:XIAOHU_LOG_FILE = $savedLLogFile; $env:VICTORY_HOME = $savedVHome; $env:XIAOHU_HOME = $savedLHome
        }
        # ---- Part 3 self-tests: structured `in effect:` lines, legacy `(inferred)` fallbacks, Anti-Lag 2,
        # post/v304 lines (12 GB profile, RTX 50 RT policy, mods, KBM preset), Windows helpers, and Verdict hints ----
        $stCounts = @{ Pass = 0; Fail = 0 }
        $assertEq = {
            param([string]$Label, [string]$Got, [string]$Want)
            if ($Got -ne $Want) { $stCounts.Fail++; Write-Host "FAIL [$Label]: got '$Got', want '$Want'" }
            else { $stCounts.Pass++; Write-Host "ok: $Label" }
        }
        $assertHas = {
            param([string]$Label, [string]$Haystack, [string]$Needle)
            if (-not $Haystack -or $Haystack.IndexOf($Needle, [StringComparison]::Ordinal) -lt 0) {
                $stCounts.Fail++; Write-Host "FAIL [$Label]: missing '$Needle' in '$Haystack'"
            } else { $stCounts.Pass++; Write-Host "ok: $Label" }
        }
        # 1. Full structured `in effect:` log covering every new line, RT asked-but-not-in-effect, live changes,
        # Anti-Lag 2 real log line, KBM suggested preset, unknown settings.ini keys, path masking, and zero privacy leaks.
        $ieLog = Join-Path $dir 'xiaohu-v3-in-effect.log'
        $ieRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: XIAOHU_HW_RT=1 VICTORY_LAUNCHER_MODE=2",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: mode: console=Series S (launcher / CLI); launcher_mode=2 (launcher); output=1920x1080 (environment / launcher); render=960x540 (scale 0.50); upscaler=DLSS performance preset M (environment / launcher); fg=DLSS 2x (environment / launcher); fps_cap=off (default); sync_interval=0 (default); tearing=on; window=windowed; hdr=off",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: ray_tracing: asked=yes (F1 menu / settings.ini); in_effect=no; why_not=GPU lacks DXR 1.1; rt_shaders=0 active / 243 in folder",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: picture_switches: ambient=0.8 (environment / launcher); ambient_air=1.5 (environment / launcher); ambient_specular=0 (default); bvh_miss=1 (environment / launcher); nan_scrub=1 (environment / launcher)",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: memory: card_profile=12 GB (this card's default); ram_16gb=off (default); card_budget=10240 MB (default); stream_budget=default (default); card_mapped=pending",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: latency: reflex=boost (environment / launcher); reflex_fps_limit=120",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: input: pads=DualSense x1, Xbox x1; kbm=on (FoxHound, preset suggested) (F1 menu / settings.ini); adaptive_triggers=on (default)",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: shaders: key=0123456789abcdef; blobs_at_start=0; cold=yes",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: mods: no_mods=off (default); loaded=2 (camera.dll, fov.asi); mfg_unlocker=mfg.dll",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: cpu fast: on (default)",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: weather: varied (environment / launcher); patched=yes",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: switches: XIAOHU_HW_RT=1 XIAOHU_CUSTOM_FILE=<path>",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: unknown_settings: ray_traceing, bad_opt",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: title: build=1.0.23.45; hash=b99f876b74d4a77f; title_id=7952987A",
            "$(& $st 1)  INFO xiaohu_gpu::host: in effect: card_mapped: path=GPU_UPLOAD",
            "$(& $st 2)  INFO xiaohu_gpu::host: in effect: display: output=1920x1080; tearing=on; window=borderless; covers_monitor=yes; hdr=off",
            "$(& $st 3)  INFO xiaohu_gpu::pipeline::make: in effect: shaders_ready: cached=0; made=42; skipped=3; cold=yes",
            "$(& $st 4)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: not available (NVIDIA adapter)",
            "$(& $st 10)  INFO xiaohu_gpu::host: 55.0 fps, 18.2 ms/frame (3.0 ms preparing: copies 1.0 ms 1.0 MB; 5.0 ms on the GPU; 0.2 ms copying back 0.1 MB), 3200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions",
            "$(& $st 12)  WARN xiaohu_gpu::host: The Present operation was invisible to the user (0x087a0001)",
            "$(& $st 42)  INFO xiaohu_hle::settings: in effect: changed: key=upscaler; was=FixtureOldValue; now=FixtureNewValue; source=FixtureSource; when=now",
            "$(& $st 75)  INFO xiaohu_hle::settings: in effect: changed: key=ray_tracing; was=off; now=on; source=F1 menu; when=next_restart",
            '# xiaohu exit code: 0'
        )
        [IO.File]::WriteAllLines($ieLog, $ieRows, (New-Object Text.UTF8Encoding($false)))
        $ieRun = Read-RunLog $ieLog
        & $assertEq 'in-effect Mode' (Format-RunModeLine $ieRun) 'Series S (launcher / CLI), launcher mode 2 (launcher); FG DLSS 2x (environment / launcher); cap off (default); sync 0 (default), tearing on; borderless (covers monitor: yes)'
        $ieRun.InEffectDisplay['cover'] = 'on (default: frame generation, window smaller than the monitor)'
        & $assertEq 'in-effect Mode (+cover)' (Format-RunModeLine $ieRun) 'Series S (launcher / CLI), launcher mode 2 (launcher); FG DLSS 2x (environment / launcher); cap off (default); sync 0 (default), tearing on; borderless (covers monitor: yes); cover on (default: frame generation, window smaller than the monitor)'
        $ieRun.InEffectDisplay.Remove('cover')
        & $assertEq 'in-effect Picture' (Format-PictureLine $ieRun) 'output 1920x1080 (environment / launcher); render 960x540 (scale 0.50); DLSS performance preset M (environment / launcher); HDR off'
        & $assertHas 'in-effect Ray tracing (asked-not-active)' (Format-RayTracingLine $ieRun) 'asked yes (F1 menu / settings.ini), in effect no (GPU lacks DXR 1.1); shaders 0 active / 243 in folder; RT-off look: '
        & $assertEq 'in-effect Profile' (Format-ProfileLine $ieRun) "card 12 GB (this card's default); 16 GB RAM off (default); budget 10240 MB (default); stream default (default); card-mapped GPU_UPLOAD"
        $ieRun.InEffectMemory['pipeline_cap'] = 'on (launcher, 2000, SSD)'
        & $assertEq 'in-effect Profile (+pipeline_cap SSD)' (Format-ProfileLine $ieRun) "card 12 GB (this card's default); 16 GB RAM off (default); budget 10240 MB (default); stream default (default); card-mapped GPU_UPLOAD; pipeline cap: on (launcher, 2000, SSD)"
        $ieRun.InEffectMemory['pipeline_cap'] = 'off (cache on seek penalty (hard disk), not SSD, requested 2000 from launcher)'
        & $assertHas 'in-effect Profile (+pipeline_cap HDD)' (Format-ProfileLine $ieRun) 'pipeline cap: off (cache on seek penalty (hard disk), not SSD, requested 2000 from launcher)'
        $ieRun.InEffectMemory['pipeline_cap'] = 'off'
        & $assertHas 'in-effect Profile (+pipeline_cap off)' (Format-ProfileLine $ieRun) 'pipeline cap: off'
        $ieRun.InEffectMemory.Remove('pipeline_cap')
        & $assertEq 'in-effect Latency (+Anti-Lag 2 not available)' (Format-LatencyLine $ieRun) 'Reflex boost (environment / launcher) (cap 120 fps); Anti-Lag 2: not available (NVIDIA adapter)'
        & $assertEq 'in-effect Input (+KBM preset)' (Format-InputLine $ieRun) 'pads DualSense x1, Xbox x1; KBM on (FoxHound, preset suggested) (F1 menu / settings.ini); adaptive triggers on (default)'
        & $assertEq 'in-effect Shaders (cold)' (Format-ShadersLine $ieRun) 'cold start; key 0123456789abcdef; pipelines 0 from cache, 42 made, 3 skipped'
        & $assertEq 'in-effect Mods' (Format-ModsLine $ieRun) 'XIAOHU_NO_MODS=off (default); loaded 2 (camera.dll, fov.asi); mfg=mfg.dll'
        & $assertEq 'in-effect CPU fast' (Format-CpuFastLine $ieRun) 'on (default)'
        & $assertEq 'in-effect Weather' (Format-WeatherLine $ieRun) 'varied (environment / launcher); patched=yes'
        & $assertEq 'in-effect Switches' (Format-RunSwitchesLine $ieRun) 'XIAOHU_HW_RT=1; unlisted switches: 1; unknown settings.ini keys: 2'
        & $assertEq 'a limit and a version of FSR are told, a path is not' (Format-RunSwitchesLine @{ InEffectSwitches = 'XIAOHU_FSR_FG_VERSION=3.1 XIAOHU_FSR_VERSION=D:/me/3.1 XIAOHU_RT_MAX_BATCH=8'; InEffectUnknownSettings = @(); InferredUnknownSettings = @() }) 'XIAOHU_FSR_FG_VERSION=3.1 XIAOHU_FSR_VERSION=<set> XIAOHU_RT_MAX_BATCH=8'
        & $assertEq 'the Radeon comparison names its step' (Format-RunSwitchesLine @{ InEffectSwitches = 'XIAOHU_AMD_TRY=rt XIAOHU_REPLACE_AMD_SET=safe,1/2'; InEffectUnknownSettings = @(); InferredUnknownSettings = @() }) 'XIAOHU_AMD_TRY=rt XIAOHU_REPLACE_AMD_SET=safe,1/2'
        & $assertEq 'in-effect Changed' (Format-ChangedLine $ieRun) '+42s upscaler <redacted>-><redacted> (<redacted>); +1m15s ray_tracing off->on (restart)'
        & {
            $testerDiagnostics = $true
            $fixture = @{
                Header = " switches: XIAOHU_PRIVATE_FIXTURE=1 XIAOHU_CACHE_DIR='synthetic account'"
                InEffectSwitches = 'XIAOHU_DIAG_FENCE=1'
                InEffectUnknownSettings = @('synthetic.private.key')
            }
            & $assertEq 'copied switch and INI names' (Format-RunSwitchesLine $fixture) 'XIAOHU_CACHE_DIR=<set> XIAOHU_DIAG_FENCE=1; unlisted switches: 1; unknown settings.ini keys: 1'
        }
        # XeSS upscaler reporting in Settings and Picture lines.
        $xessLog = Join-Path $dir 'xiaohu-v3-xess.log'
        $xessRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: XIAOHU_UPSCALER=xess",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: mode: console=Series S (launcher / CLI); output=1920x1080 (environment / launcher); render=960x544 (scale 0.50); upscaler=XeSS performance (environment / launcher); fg=off (default); fps_cap=uncapped (environment / launcher); sync_interval=0 (default); tearing=on; window=windowed; hdr=off",
            "$(& $st 1)  INFO xiaohu_gpu::xess: sdk_version=2.1.0 backend=`"Intel XeFX 2.1.0`" quality=`"performance`" render=960x544 output=1920x1080 XeSS: upscaler context initialized",
            '# xiaohu exit code: 0'
        )
        [IO.File]::WriteAllLines($xessLog, $xessRows, (New-Object Text.UTF8Encoding($false)))
        $xessRun = Read-RunLog $xessLog
        & $assertEq 'XeSS UpscalerNote' $xessRun.UpscalerNote 'XeSS 2.1.0 performance 960x544->1920x1080'
        & $assertEq 'XeSS in-effect Picture' (Format-PictureLine $xessRun) 'output 1920x1080 (environment / launcher); render 960x544 (scale 0.50); XeSS performance (environment / launcher); HDR off'
        & $assertEq 'in-effect Title' (Format-TitleLine $ieRun) 'build 1.0.23.45, image b99f876b74d4a77f, id 7952987A'
        $ieHints = Get-VerdictHints $ieRun @{ ProgramFiles = $false; OneDrive = $false; Desktop = $false; Network = $false } @('RTSS') @{ Drive = 'E:'; FreeGB = 200.0 } @{ Drive = 'C:'; FreeGB = 40.0 }
        & $assertEq 'Verdict hints (max 3 cap & priority)' $ieHints 'unknown settings.ini keys ignored: 2; ray tracing was asked for but is not in effect (GPU lacks DXR 1.1); the game window was not in front: generated frames stop'
        # Full Invoke-Report on the new `in effect:` log + privacy check.
        $script:Log = $ieLog; $script:GameDir = ''; $script:NoSave = $true
        $ieRep = @(Invoke-Report)
        $ieAll = $ieRep -join "`n"
        foreach ($ieNeed in @(
            'Mode:      Series S (launcher / CLI), launcher mode 2 (launcher)',
            'Picture:   output 1920x1080 (environment / launcher); render 960x540 (scale 0.50); DLSS performance preset M (environment / launcher); HDR off',
            'Ray tracing: asked yes (F1 menu / settings.ini), in effect no (GPU lacks DXR 1.1)',
            'Profile:   card 12 GB',
            'Latency:   Reflex boost (environment / launcher) (cap 120 fps); Anti-Lag 2: not available (NVIDIA adapter)',
            'Input:     pads DualSense x1, Xbox x1; KBM on (FoxHound, preset suggested)',
            'Shaders:   cold start; key 0123456789abcdef; pipelines 0 from cache, 42 made, 3 skipped',
            'Mods:      XIAOHU_NO_MODS=off (default); loaded 2 (camera.dll, fov.asi)',
            'CPU fast:  on (default)',
            'Switches:  XIAOHU_HW_RT=1; unlisted switches: 1; unknown settings.ini keys: 2',
            'Changed:   +42s upscaler <redacted>-><redacted> (<redacted>); +1m15s ray_tracing off->on (restart)',
            'Title:     build 1.0.23.45, image b99f876b74d4a77f, id 7952987A',
            'Verdict hints: unknown settings.ini keys ignored: 2'
        )) {
            & $assertHas "report contains '$($ieNeed.Substring(0, [math]::Min(32, $ieNeed.Length)))'" $ieAll $ieNeed
        }
        foreach ($n in @($ctxNames + ($secret | Where-Object { $_ -ne 'Thing' }))) {
            if ($ieAll.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { $bad++; Write-Host "LEAK in in-effect report: $n" }
        }
        if ($ieAll -match 'FixtureOldValue|FixtureNewValue|FixtureSource') { throw 'Copied changed-setting content survived into the final report.' }
        if ($ieAll -match 'XIAOHU_CUSTOM_FILE|ray_traceing|bad_opt') {
            throw 'An unlisted switch or INI key survived into the final report.'
        }
        if ($ieRep.Count -gt 70) { $stCounts.Fail++; Write-Host "in-effect report exceeded 70 lines ($($ieRep.Count))" } else { $stCounts.Pass++ }

        # 2. RT ON + warm start + Anti-Lag 2 ON and OFF variants (real xiaohu_gpu::antilag2 lines).
        $rtOnLog = Join-Path $dir 'xiaohu-v3-rt-on.log'
        $rtOnRows = @(
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: ray_tracing: asked=yes (this card's default (RTX 50)); in_effect=yes; rt_shaders=42 active / 243 in folder",
            "$(& $st 0)  INFO xiaohu::in_effect: in effect: shaders: key=abcdef0123456789; blobs_at_start=1500; cold=no",
            "$(& $st 1)  INFO xiaohu_gpu::pipeline::make: in effect: shaders_ready: cached=1480; made=12; skipped=0; cold=no",
            "$(& $st 1)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: on"
        )
        [IO.File]::WriteAllLines($rtOnLog, $rtOnRows, (New-Object Text.UTF8Encoding($false)))
        $rtOnRun = Read-RunLog $rtOnLog
        & $assertEq 'Ray tracing (RTX 50 default on)' (Format-RayTracingLine $rtOnRun) "asked yes (this card's default (RTX 50)), in effect yes; shaders 42 active / 243 in folder"
        & $assertEq 'Shaders (warm)' (Format-ShadersLine $rtOnRun) 'warm start; key abcdef0123456789; pipelines 1480 from cache, 12 made'
        & $assertEq 'Anti-Lag 2 (on)' (Format-LatencyLine $rtOnRun) 'Anti-Lag 2: on'

        $alOffLog = Join-Path $dir 'xiaohu-v3-al-off.log'
        [IO.File]::WriteAllLines($alOffLog, @("$(& $st 1)  INFO xiaohu_gpu::antilag2: Anti-Lag 2: disabled for this run (driver returned error)"), (New-Object Text.UTF8Encoding($false)))
        & $assertEq 'Anti-Lag 2 (disabled)' (Format-LatencyLine (Read-RunLog $alOffLog)) 'Anti-Lag 2: off (disabled: driver returned error)'

        # 3. Old-format / post/v304 log (no `in effect:` lines) -> `(inferred)` fallbacks including 3x `does not translate` RT-off!
        $oldLog = Join-Path $dir 'xiaohu-old-inferred.log'
        $oldRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: VICTORY_STREAM_BOUND=1",
            "$(& $st 1)  INFO xiaohu_gpu::device: Xiaohu host device: created on high-performance adapter adapter=NVIDIA GeForce RTX 4070 vendor=0x10de device=0x2786 own_memory_mb=12282 vram_tier=`"12GB`" recommended_fg_cap=2 wave_lane_count_min=32 override_active=false",
            "$(& $st 1)  INFO xiaohu_gpu::host: supported=true way=`"CVV`" cvv_mib=256 card memory the CPU maps",
            "$(& $st 1)  INFO xiaohu_gpu::host: width=2560 height=1440 format=24 tearing=true swap chain: presenting to a window",
            "$(& $st 1)  INFO xiaohu_gpu::host: HDR: Windows display is not in HDR mode; staying SDR",
            "$(& $st 2)  INFO xiaohu_gpu::dlss: render=1280x720 output=2560x1440 perf_quality=Performance preset=M flags=0x1 DLSS: feature made",
            "$(& $st 2)  INFO xiaohu_gpu::reflex: boost=true Reflex: low latency mode on",
            "$(& $st 2)  INFO xiaohu_hle::modules::gameinput: prompts: auto picked button style controls=`"xbox`"",
            "$(& $st 2)  INFO xiaohu_gpu::pipeline::make: made=25 loaded_with_blob=0 skipped_with_blob=0 created_without_blob=25 pipelines: every queued one is made",
            "$(& $st 2)  INFO xiaohu::mods: mod loaded mod_name=camera_fix.dll",
            "$(& $st 2)  WARN xiaohu_hle::settings: settings: settings.ini line 4: unknown key ``old_typo``, ignored",
            "$(& $st 2)  INFO xiaohu_loader::pe: image mapped path=C:\Users\Alice\xiaohu-image-1122334455667788.dll",
            "$(& $st 3)  WARN xiaohu_gpu::pipeline: shader: does not translate hash=0x1111",
            "$(& $st 4)  WARN xiaohu_gpu::pipeline: shader: does not translate hash=0x2222",
            "$(& $st 5)  WARN xiaohu_gpu::pipeline: shader: does not translate hash=0x3333"
        )
        [IO.File]::WriteAllLines($oldLog, $oldRows, (New-Object Text.UTF8Encoding($false)))
        $oldRun = Read-RunLog $oldLog
        & $assertEq 'legacy Picture (inferred)' (Format-PictureLine $oldRun) 'output 2560x1440; DLSS Performance preset M 1280x720->2560x1440; HDR off; tearing on (inferred)'
        & $assertEq 'legacy Ray tracing (3x does not translate)' (Format-RayTracingLine $oldRun) 'in effect no (3x shader does not translate warnings) (inferred)'
        & $assertEq 'legacy Profile (inferred)' (Format-ProfileLine $oldRun) 'card 12GB; stream_bound=1; card-mapped CVV (256 MiB) (inferred)'
        & $assertEq 'legacy Latency (inferred)' (Format-LatencyLine $oldRun) 'Reflex on+boost (inferred)'
        & $assertEq 'legacy Input (inferred)' (Format-InputLine $oldRun) 'controls xbox (inferred)'
        & $assertEq 'legacy Shaders (inferred cold)' (Format-ShadersLine $oldRun) 'cold start; pipelines 0 from cache, 25 made (inferred)'
        & $assertEq 'legacy Mods (v304 format)' (Format-ModsLine $oldRun) '1 loaded (camera_fix.dll)'
        & $assertEq 'legacy Switches (inferred unknown key)' (Format-RunSwitchesLine $oldRun) 'unknown settings.ini keys: 1 (inferred)'
        & $assertEq 'legacy Title (inferred hash)' (Format-TitleLine $oldRun) 'image 1122334455667788 (inferred)'
        $oldHints = Get-VerdictHints $oldRun $null @() $null $null
        & $assertEq 'legacy Verdict hints (RT off + cold + unknown)' $oldHints 'unknown settings.ini keys ignored: 1; ray tracing is off: white speckles and flat indoor light are expected; first start after an update: pipelines were still being made'

        # 4. Pure Windows helper tests (driver numbering, driver date, protected/synced folder, overlay allow-list, low-space hint).
        & $assertEq 'NVIDIA driver numbering 32.0.16.2147' (Format-VendorDriverVersion 'NVIDIA GeForce RTX 4070' '32.0.16.2147' '') '621.47'
        & $assertEq 'NVIDIA driver numbering 31.0.15.5123' (Format-VendorDriverVersion 'NVIDIA GeForce RTX 3080' '31.0.15.5123' '') '551.23'
        & $assertEq 'Intel driver numbering 32.0.101.6078' (Format-VendorDriverVersion 'Intel(R) Arc(TM) B580 Graphics' '32.0.101.6078' '') '101.6078'
        & $assertEq 'AMD driver numbering Adrenalin' (Format-VendorDriverVersion 'AMD Radeon RX 9070 XT' '32.0.21045.29003' '24.10.24') 'Adrenalin 24.10.24'
        & $assertEq 'DriverDate MM-dd-yyyy' (Format-DriverDate '11-28-2026') '2026-11-28'
        & $assertEq 'DriverDate WMI' (Format-DriverDate '20261128000000.000000-000') '2026-11-28'
        $fPlain = Test-ProtectedOrSyncedFolder 'E:\Games\Xiaohu' @()
        & $assertEq 'Folder plain + same drive' (Format-FolderLine $fPlain @{ Drive = 'E:'; FreeGB = 200.5 } @{ Drive = 'E:'; FreeGB = 200.5 }) 'protected/synced no; free E: 200.5 GB (program & cache)'
        $fProt = Test-ProtectedOrSyncedFolder 'C:\Program Files\Xiaohu' @()
        & $assertEq 'Folder Program Files' (Format-FolderLine $fProt @{ Drive = 'C:'; FreeGB = 8.4 } @{ Drive = 'E:'; FreeGB = 100.0 }) 'protected/synced yes (Program Files); free C: 8.4 GB (program), E: 100 GB (cache)'
        $fSync = Test-ProtectedOrSyncedFolder 'C:\Users\Alice\OneDrive - Contoso\Desktop\Xiaohu' @()
        & $assertEq 'Folder OneDrive + Desktop (no path leak)' (Format-FolderLine $fSync $null $null) 'protected/synced yes (OneDrive, Desktop)'
        $fNet = Test-ProtectedOrSyncedFolder '\\nas\share\Xiaohu' @()
        & $assertEq 'Folder network share' (Format-FolderLine $fNet $null $null) 'protected/synced yes (network)'
        $ovHit = (Get-MatchingOverlays @('explorer', 'my_private_app', 'RTSS', 'MSIAfterburner', 'Discord', 'NVIDIA Overlay', 'alice_tool')) -join ', '
        & $assertEq 'Overlays allow-list filters unknown names' $ovHit 'RTSS, MSI Afterburner, Discord, NVIDIA Overlay'
        $envHints = Get-VerdictHints $null $fProt @('RTSS') @{ Drive = 'C:'; FreeGB = 8.4 } @{ Drive = 'E:'; FreeGB = 100.0 }
        & $assertEq 'Verdict hints (folder + low space + overlay)' $envHints 'program is in a protected or synced folder (Program Files): move it to a plain folder; low free space on C: (8.4 GB free): saves or logs can fail; overlay or capture program running (RTSS): test with it closed if unstable'
        $bad += $stCounts.Fail
        $script:NewSelfTestPassed = $stCounts.Pass

        # 12 GB Series X profile reporting: both launcher header and direct victory.exe log surface Launcher: and Profile: lines.
        $c12Log = Join-Path $dir 'xiaohu-v3-card12.log'
        [IO.File]::WriteAllLines($c12Log, @(
            '# xiaohu=v3.0 exe=victory.exe console=series-x build=release preload=False card_mb=12010 card8=off card12=on switches: VICTORY_DLSS=1 VICTORY_FRAMEGEN=1',
            "$(& $st 0)  INFO xiaohu_gpu::cardmem: 12 GB profile: on (budget 10400 MB, Series X)",
            "$(& $st 5)  INFO xiaohu_gpu::host: 30.0 fps, 33.3 ms/frame (3.0 ms preparing: copies 0.1 ms 0.2 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 5500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 70% busy"
        ))
        $c12Lines = @(Get-ReportLines $c12Log '')
        if (-not ($c12Lines | Where-Object { $_ -eq 'Launcher:  12 GB profile: on (budget 10400 MB, Series X)' })) {
            throw ("12 GB profile Launcher: line missing from report: " + ($c12Lines -join ' | '))
        }
        if (-not ($c12Lines | Where-Object { $_ -like 'Profile:*12 GB profile: on (budget 10400 MB, Series X)*' })) {
            throw ("12 GB profile Profile: line missing from report: " + ($c12Lines -join ' | '))
        }
        Write-Host 'ok: Launcher:  12 GB profile: on (budget 10400 MB, Series X)'

        # Mods: line self-tests (loaded + failed with error codes & privacy, none, and off via XIAOHU_NO_MODS=1).
        $modsLog = Join-Path $dir 'mods-test.log'
        $modsRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release preload=False switches: VICTORY_DLSS=1 VICTORY_DLSS_MODE=quality VICTORY_FRAMEGEN=0",
            "$(& $st 1)  INFO xiaohu::mods: mod_name=alpha path=C:\Users\$user\Desktop\Mods Folder\alpha.asi mod loaded",
            "$(& $st 1)  INFO xiaohu::mods: mod loaded mod_name=beta path=C:\Users\$user\AppData\Local\victory\mods\beta.dll",
            "$(& $st 2)  WARN xiaohu::mods: mod_name=broken path=C:\Users\$user\Desktop\Mods Folder\broken.dll error=126 mod failed to load",
            "$(& $st 2)  WARN xiaohu::mods: mod failed to load mod_name=old32 path=C:\Users\$user\Desktop\Mods Folder\old32.asi error=193"
        )
        [IO.File]::WriteAllLines($modsLog, $modsRows, (New-Object Text.UTF8Encoding($false)))
        $script:Log = $modsLog; $script:GameDir = ''; $script:NoSave = $true
        $modsRep = @(Invoke-Report)
        $modsLine = @($modsRep -like 'Mods:*') | Select-Object -First 1
        if ($modsLine -ne 'Mods:      2 loaded (alpha.asi, beta.dll); 2 failed (broken.dll error 126, old32.asi error 193)') {
            throw "Mods loaded+failed line mismatch: $modsLine"
        }
        foreach ($n in @($ctxNames + 'Mods Folder' + 'Desktop')) {
            if ($modsLine.IndexOf($n, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw "LEAK in Mods line: $n" }
        }

        $modsNoneRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release preload=False switches: VICTORY_DLSS=1",
            "$(& $st 1)  INFO xiaohu::mods: looked_in=C:\Users\$user\Desktop\mods mods: none found"
        )
        [IO.File]::WriteAllLines($modsLog, $modsNoneRows, (New-Object Text.UTF8Encoding($false)))
        $modsNoneRep = @(Invoke-Report)
        $modsNoneLine = @($modsNoneRep -like 'Mods:*') | Select-Object -First 1
        if ($modsNoneLine -ne 'Mods:      none') { throw "Mods none line mismatch: $modsNoneLine" }

        $modsOffRows = @(
            "# xiaohu=v3.0 exe=victory.exe console=series-s build=release preload=False switches: VICTORY_DLSS=1 XIAOHU_NO_MODS=1",
            "$(& $st 1)  INFO xiaohu_gpu::host: host device: D3D12 device made"
        )
        [IO.File]::WriteAllLines($modsLog, $modsOffRows, (New-Object Text.UTF8Encoding($false)))
        $modsOffRep = @(Invoke-Report)
        $modsOffLine = @($modsOffRep -like 'Mods:*') | Select-Object -First 1
        if ($modsOffLine -ne 'Mods:      off (XIAOHU_NO_MODS=1)') { throw "Mods off line mismatch: $modsOffLine" }
    }
    catch { $bad++; Write-Host "self-test failed: $($_.Exception.Message)" }
    finally {
        $script:ShaderBuildDirOverride = $savedSbOverride
        $script:CommitStateOverride = $savedCommitState
        $script:CommitProcessesOverride = $savedCommitProcs
        $script:CommitEvent2004Override = $savedCommitEv
        try { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    }
    # The version in a copy from the zip (no clone, no docs folder): RELEASE\MANIFEST.txt, HOW-TO-RUN.md, FORK.md, plus victory.exe SHA-256 fallback.
    $zip = Join-Path $tempRoot ("victory-report-zip-" + [guid]::NewGuid().ToString('N'))
    try {
        foreach ($k in 'how', 'how3', 'fork', 'manifest', 'none') { New-Item -ItemType Directory -Force (Join-Path $zip $k) | Out-Null }
        [IO.File]::WriteAllLines((Join-Path $zip 'how\HOW-TO-RUN.md'), @('# How to run it', '', 'This folder is **Some Name, stable v1.7** (1 Dec 2026), for testing.'))
        [IO.File]::WriteAllLines((Join-Path $zip 'how3\HOW-TO-RUN.md'), @('# Xiaohu v3.0 (5 Dec 2026)', '', 'Extract the zip and run Xiaohu-Launcher.cmd.'))
        [IO.File]::WriteAllLines((Join-Path $zip 'fork\FORK.md'), @('# Some Name', '', '## What it changes (stable v1.7.1, 2 Dec 2026)', 'text'))
        New-Item -ItemType Directory -Force (Join-Path $zip 'manifest\RELEASE') | Out-Null
        [IO.File]::WriteAllLines((Join-Path $zip 'manifest\RELEASE\MANIFEST.txt'), @(
            '# Xiaohu v3.0 (5 Dec 2026)',
            '# source: tag v3.0, commit 1234567890abcdef',
            '# program: target\release\victory.exe SHA-256 00000000'
        ))
        $want = @{
            how = 'stable v1.7 (1 Dec 2026)'
            how3 = 'Xiaohu v3.0 (5 Dec 2026)'
            fork = 'stable v1.7.1 (2 Dec 2026)'
            manifest = 'Xiaohu v3.0 (5 Dec 2026) [v3.0 (1234567)]'
            none = ''
        }
        foreach ($k in $want.Keys) {
            $got = Get-ForkVersion (Join-Path $zip $k)
            if ($got -ne $want[$k]) { $bad++; Write-Host "version in a '$k' copy: '$got', wanted '$($want[$k])'" } else { Write-Host "ok: version in a '$k' copy: '$got'" }
        }
        # Verify victory.exe SHA-256 fallback in Fork: line when target\release\victory.exe is absent.
        $xiaohuBinDir = Join-Path $zip 'manifest\target\release'
        New-Item -ItemType Directory -Force $xiaohuBinDir | Out-Null
        [IO.File]::WriteAllText((Join-Path $xiaohuBinDir 'victory.exe'), 'fake-xiaohu-binary')
        $forkLines = & { $repo = Join-Path $zip 'manifest'; @(Get-ReportLines '' '') }
        $forkLine = @($forkLines -like 'Fork:*') | Select-Object -First 1
        if (-not $forkLine -or $forkLine -notlike '*Xiaohu v3.0 (5 Dec 2026)*victory.exe SHA-256*') {
            $bad++; Write-Host "Fork line victory.exe/MANIFEST test failed: $forkLine"
        } else { Write-Host "ok: $forkLine" }
        # Driver advice line in reports: emitted on Windows 10 + NVIDIA < 621.47, omitted otherwise.
        $wantAdvice = 'Advice: NVIDIA driver 610.88 on Windows 10 is older than 621.47: update it (flickering textures)'
        $repWin10Old = @(Get-ReportLines '' '' -OverrideWinBuild 19045 -OverrideCardName 'NVIDIA GeForce RTX 5080' -OverrideDriver '32.0.16.1088')
        $repWin10New = @(Get-ReportLines '' '' -OverrideWinBuild 19045 -OverrideCardName 'NVIDIA GeForce RTX 5080' -OverrideDriver '32.0.16.2147')
        $repWin11Old = @(Get-ReportLines '' '' -OverrideWinBuild 22631 -OverrideCardName 'NVIDIA GeForce RTX 5080' -OverrideDriver '610.88')
        $repWin10Amd = @(Get-ReportLines '' '' -OverrideWinBuild 19045 -OverrideCardName 'AMD Radeon RX 7900 XTX' -OverrideDriver '32.0.16.1088')
        if ($repWin10Old -notcontains $wantAdvice) { $bad++; Write-Host "missing driver advice line on Win10 610.88" }
        elseif ((Protect-Text $wantAdvice $ctx) -cne $wantAdvice) { $bad++; Write-Host "Protect-Text altered driver advice line: $(Protect-Text $wantAdvice $ctx)" }
        elseif (($repWin10New -like 'Advice:*').Count -gt 0 -or ($repWin11Old -like 'Advice:*').Count -gt 0 -or ($repWin10Amd -like 'Advice:*').Count -gt 0) { $bad++; Write-Host "unexpected driver advice line emitted for Win10 621.47 / Win11 / AMD" }
        else { Write-Host "ok: $wantAdvice" }
    }
    catch { $bad++; Write-Host "version test failed: $($_.Exception.Message)" }
    finally { try { Remove-Item -LiteralPath $zip -Recurse -Force -ErrorAction SilentlyContinue } catch { } }

    # RTX 50 default hardware ray tracing + refused pipelines report test & launcher Join-Settings check.
    $rtTmp = Join-Path $tempRoot ("victory-report-rt50-" + [guid]::NewGuid().ToString('N'))
    try {
        New-Item -ItemType Directory -Force $rtTmp | Out-Null
        $rtLog = Join-Path $rtTmp 'xiaohu-v3-rt50.log'
        $rtBase = (Get-Date).AddMinutes(-2)
        $rtSt = { param([int]$s) $rtBase.AddSeconds($s).ToString('yyyy-MM-ddTHH:mm:ss.000000Z', $inv) }
        [IO.File]::WriteAllLines($rtLog, @(
            "$(& $rtSt 0)  INFO xiaohu_gpu::hwrt_policy: enabled=true source=`"default_on_rtx50`" reason=`"on by default on this card`" ray tracing: on (on by default on this card; adapter=NVIDIA GeForce RTX 5080, vram_mb=16303)",
            "$(& $rtSt 10)  WARN xiaohu_gpu::pipeline::host: error=Not enough memory resources are available to complete this operation. (0x8007000E) shaders=[compute 7ec122fc9eedf367] host pipeline: refused",
            "$(& $rtSt 10)  WARN xiaohu_gpu::pipeline::host: refused=1 ray tracing was on by default on this card and 1 pipelines were refused: turn it off in the F1 menu",
            "$(& $rtSt 11)  WARN xiaohu_gpu::pipeline::host: error=Not enough memory resources are available to complete this operation. (0x8007000E) shaders=[compute ffd9788ba9fec033] host pipeline: refused",
            "$(& $rtSt 11)  WARN xiaohu_gpu::pipeline::host: refused=2 ray tracing was on by default on this card and 2 pipelines were refused: turn it off in the F1 menu"
        ))
        $rtRep = @(Get-ReportLines $rtLog '')
        $rtAll = $rtRep -join "`n"
        $wantRt = 'ray tracing was on by default on this card and 2 pipelines were refused: turn it off in the F1 menu'
        if ($rtAll -notlike "*$wantRt*") { $bad++; Write-Host "RT default refused-pipeline report line missing: $rtAll" }
        else { Write-Host "ok: RT default refused-pipeline report line present" }
        if ($rtAll -notlike '*2 pipelines refused for want of memory (0x8007000E)*') { $bad++; Write-Host "RT default OOM count double-counted or missing" }
        else { Write-Host "ok: RT default OOM count exact (2)" }

        # Launcher check: Join-Settings leaves VICTORY_HW_RT unset on empty value and preserves explicit 0 / 1.
        $pfPath = Join-Path $PSScriptRoot 'play-foxhound.ps1'
        if (Test-Path -LiteralPath $pfPath -PathType Leaf) {
            $pfText = [IO.File]::ReadAllText($pfPath)
            $endMarker = '# End of Format-RestartArgs.'
            $idxEnd = $pfText.IndexOf($endMarker)
            $idxFn = $pfText.IndexOf('function Join-Settings')
            if ($idxFn -ge 0 -and $idxEnd -gt $idxFn) {
                $helperBlock = $pfText.Substring($idxFn, $idxEnd - $idxFn)
                . ([scriptblock]::Create($helperBlock))
                $s1 = @{}; Join-Settings $s1 ([ordered]@{}) @{}; Set-HwRtDefaults $s1 ([ordered]@{}) @{}
                if ($s1.ContainsKey('VICTORY_HW_RT') -or $s1.ContainsKey('XIAOHU_HW_RT')) { $bad++; Write-Host 'launcher Join-Settings unexpectedly set HW_RT when unset' }
                $s2 = @{}; Join-Settings $s2 ([ordered]@{ VICTORY_HW_RT = '0' }) @{}; Set-HwRtDefaults $s2 ([ordered]@{ VICTORY_HW_RT = '0' }) @{}
                if ($s2['VICTORY_HW_RT'] -ne '0') { $bad++; Write-Host 'launcher Join-Settings did not preserve VICTORY_HW_RT=0' }
                $s3 = @{ VICTORY_HW_RT = '1' }; Join-Settings $s3 ([ordered]@{ VICTORY_HW_RT = '' }) @{}
                if ($s3.ContainsKey('VICTORY_HW_RT')) { $bad++; Write-Host 'launcher Join-Settings did not unset empty VICTORY_HW_RT=' }
                Write-Host 'ok: launcher Join-Settings / Set-HwRtDefaults RT cases passed'
            }
        }
    }
    catch { $bad++; Write-Host "RT default self-test failed: $($_.Exception.Message)" }
    finally { try { Remove-Item -LiteralPath $rtTmp -Recurse -Force -ErrorAction SilentlyContinue } catch { } }

    # Shader-build log report lines self-tests: fast build, slow cancelled build, Intel slow build (card + switch/log),
    # slow common build on <8 threads (>60 min), no log, log older than 48h, Find-RunLog exclusion, and privacy.
    $sbTmp = Join-Path $tempRoot ("victory-report-sb-" + [guid]::NewGuid().ToString('N'))
    try {
        New-Item -ItemType Directory -Force $sbTmp | Out-Null
        $sbNoneDir = Join-Path $sbTmp 'none'
        $sbOldDir = Join-Path $sbTmp 'old'
        $sbFastDir = Join-Path $sbTmp 'fast'
        $sbCancelDir = Join-Path $sbTmp 'cancel'
        $sbSlow4Dir = Join-Path $sbTmp 'slow4'
        $sbMixDir = Join-Path $sbTmp 'mix'
        foreach ($d in @($sbNoneDir, $sbOldDir, $sbFastDir, $sbCancelDir, $sbSlow4Dir, $sbMixDir)) {
            New-Item -ItemType Directory -Force $d | Out-Null
        }

        # 1. No shader-build log -> 0 Shader build: lines.
        $repNoSb = @(Get-ReportLines '' '' -OverrideShaderBuildDir $sbNoneDir)
        if (@($repNoSb -like 'Shader build:*').Count -ne 0) { $bad++; Write-Host 'unexpected Shader build line when no log exists' }
        else { Write-Host 'ok: Shader build: omitted when no shader-build log exists' }

        # 2. Log older than 48 hours -> 0 Shader build: lines.
        $oldSbPath = Join-Path $sbOldDir 'shader-build-20261205-100000.log'
        [IO.File]::WriteAllLines($oldSbPath, @(
            '2026-12-05 10:00:00 start: scope=common; threads=16; resumed=no; version=Xiaohu v3.1.1',
            '2026-12-05 10:00:55 end: outcome=finished; exit_code=0; cached=0; built=6567; failed=0; total=6567; elapsed=55.0s; avg_rate=119.4/s'
        ), (New-Object Text.UTF8Encoding($false)))
        (Get-Item -LiteralPath $oldSbPath).LastWriteTime = (Get-Date).AddHours(-49)
        $repOldSb = @(Get-ReportLines '' '' -OverrideShaderBuildDir $sbOldDir)
        if (@($repOldSb -like 'Shader build:*').Count -ne 0) { $bad++; Write-Host 'unexpected Shader build line for log older than 48 hours' }
        else { Write-Host 'ok: Shader build: omitted when shader-build log is older than 48 hours' }

        # 3. Fast build -> 1 Shader build: line, no slow warning.
        $fastSbPath = Join-Path $sbFastDir 'shader-build-20261208-150000.log'
        [IO.File]::WriteAllLines($fastSbPath, @(
            '2026-12-08 15:00:00 start: scope=common; threads=16; resumed=no; version=Xiaohu v3.1.1',
            '2026-12-08 15:00:30 progress: step=2; done=3600/6567; rate=120.0/s; elapsed=30s; eta=25s',
            '2026-12-08 15:00:55 end: outcome=finished; exit_code=0; cached=0; built=6567; failed=0; total=6567; elapsed=55.0s; avg_rate=119.4/s'
        ), (New-Object Text.UTF8Encoding($false)))
        $repFastSb = @(Get-ReportLines '' '' -OverrideCardName 'NVIDIA GeForce RTX 4070' -OverrideShaderBuildDir $sbFastDir)
        $fastSbLines = @($repFastSb -like 'Shader build:*')
        if ($fastSbLines.Count -ne 1 -or $fastSbLines[0] -ne 'Shader build: common, 6,567 of 6,567 built in 55 s, finished (119.4 a second); 16 threads') {
            $bad++; Write-Host ("fast Shader build lines mismatch: " + ($fastSbLines -join ' | '))
        } else { Write-Host "ok: $($fastSbLines[0])" }

        # 4. Slow cancelled build on NVIDIA (1.7/s on 16 threads) -> 2 lines, generic slow-driver reason.
        $cancelSbPath = Join-Path $sbCancelDir 'shader-build-20261208-151000.log'
        [IO.File]::WriteAllLines($cancelSbPath, @(
            '2026-12-08 15:10:00 start: scope=common; threads=16; resumed=no; version=Xiaohu v3.1.1',
            '2026-12-08 15:21:30 progress: step=2; done=1183/6567; rate=1.7/s; elapsed=690s; eta=3167s',
            '2026-12-08 15:22:00 progress: step=2; done=1234/6567; rate=1.7/s; elapsed=720s; eta=3137s',
            '2026-12-08 15:22:00 end: outcome=cancelled; exit_code=130; cached=0; built=1234; failed=0; total=6567; elapsed=720.0s; avg_rate=1.7/s'
        ), (New-Object Text.UTF8Encoding($false)))
        $repCancelNv = @(Get-ReportLines '' '' -OverrideCardName 'NVIDIA GeForce RTX 4070' -OverrideShaderBuildDir $sbCancelDir)
        $cancelNvLines = @($repCancelNv -like 'Shader build:*')
        $wantCancel1 = 'Shader build: common, 1,234 of 6,567 built in 12 min, then cancelled (1.7 a second; at this rate the rest takes about 52 min); 16 threads'
        $wantCancel2Nv = 'Shader build: very slow for this PC (1.7 a second on 16 threads): the graphics driver is compiling slowly: check the driver version and that nothing else is using the processor'
        if ($cancelNvLines.Count -ne 2 -or $cancelNvLines[0] -ne $wantCancel1 -or $cancelNvLines[1] -ne $wantCancel2Nv) {
            $bad++; Write-Host ("slow cancelled NVIDIA lines mismatch: " + ($cancelNvLines -join ' | '))
        } elseif ((Protect-Text $cancelNvLines[0] $ctx) -cne $cancelNvLines[0] -or (Protect-Text $cancelNvLines[1] $ctx) -cne $cancelNvLines[1]) {
            $bad++; Write-Host 'Protect-Text unexpectedly altered clean Shader build lines'
        } else { Write-Host "ok: $($cancelNvLines[0])"; Write-Host "ok: $($cancelNvLines[1])" }

        # 5. Slow build on Intel card -> names Intel one-at-a-time compilation.
        $repCancelIntel = @(Get-ReportLines '' '' -OverrideCardName 'Intel(R) Arc(TM) B580 Graphics' -OverrideShaderBuildDir $sbCancelDir)
        $cancelIntelLines = @($repCancelIntel -like 'Shader build:*')
        $wantCancel2Intel = 'Shader build: very slow for this PC (1.7 a second on 16 threads): on Intel graphics cards the program compiles one pipeline at a time on purpose (XIAOHU_INTEL_IGC_LOCK / intel_serialized)'
        if ($cancelIntelLines.Count -ne 2 -or $cancelIntelLines[1] -ne $wantCancel2Intel) {
            $bad++; Write-Host ("slow Intel card lines mismatch: " + ($cancelIntelLines -join ' | '))
        } else { Write-Host "ok: $($cancelIntelLines[1])" }

        # 6. Slow build where run log shows intel_serialized=true (even if card name is generic).
        $intelRunLog = Join-Path $sbTmp 'xiaohu-v3-intel-ser.log'
        [IO.File]::WriteAllLines($intelRunLog, @(
            '# xiaohu=v3.0 exe=victory.exe console=series-s build=release switches: XIAOHU_INTEL_IGC_LOCK=1',
            '2026-12-08T15:00:01.000000Z  INFO xiaohu_gpu::pipeline::make: bg_workers=1 while_held_bg=1 urgent_workers=1 intel_serialized=true host pipeline workers: pool ready'
        ), (New-Object Text.UTF8Encoding($false)))
        $repIntelRun = @(Get-ReportLines $intelRunLog '' -OverrideCardName 'Generic GPU' -OverrideShaderBuildDir $sbCancelDir)
        $intelRunSb = @($repIntelRun -like 'Shader build:*')
        if ($intelRunSb.Count -ne 2 -or $intelRunSb[1] -ne $wantCancel2Intel) {
            $bad++; Write-Host ("slow intel_serialized run log lines mismatch: " + ($intelRunSb -join ' | '))
        } else { Write-Host 'ok: intel_serialized / XIAOHU_INTEL_IGC_LOCK in run log triggers Intel explanation' }

        # 7. Slow common build on a 4-thread PC (> 60 min estimated total for common scope) -> still flags slow.
        $slow4Path = Join-Path $sbSlow4Dir 'shader-build-20261208-153000.log'
        [IO.File]::WriteAllLines($slow4Path, @(
            '2026-12-08 15:30:00 start: scope=common; threads=4; resumed=no; version=Xiaohu v3.1.1',
            '2026-12-08 15:40:00 progress: step=2; done=600/6567; rate=1.0/s; elapsed=600s; eta=5967s',
            '2026-12-08 15:40:00 end: outcome=cancelled; exit_code=130; cached=0; built=600; failed=0; total=6567; elapsed=600.0s; avg_rate=1.0/s'
        ), (New-Object Text.UTF8Encoding($false)))
        $repSlow4 = @(Get-ReportLines '' '' -OverrideCardName 'NVIDIA GeForce GTX 1660' -OverrideShaderBuildDir $sbSlow4Dir)
        $slow4Lines = @($repSlow4 -like 'Shader build:*')
        if ($slow4Lines.Count -ne 2 -or $slow4Lines[1] -notlike '*very slow for this PC (1.0 a second on 4 threads)*') {
            $bad++; Write-Host ("slow 4-thread common build lines mismatch: " + ($slow4Lines -join ' | '))
        } else { Write-Host "ok: $($slow4Lines[1])" }

        # 8. Find-RunLog excludes shader-build-*.log even when shader-build-*.log is newer.
        $mixVicLogs = Join-Path $sbMixDir 'victory\logs'
        New-Item -ItemType Directory -Force $mixVicLogs | Out-Null
        $mixGameLog = Join-Path $mixVicLogs 'victory-nvidia-20261208-140000-1.log'
        $mixSbLog = Join-Path $mixVicLogs 'shader-build-20261208-155000.log'
        [IO.File]::WriteAllText((Join-Path $mixVicLogs 'launcher-leftover.log'), '2026-12-08T15:50:00.000Z decision=none')
        [IO.File]::WriteAllText($mixGameLog, '# game log')
        [IO.File]::WriteAllText($mixSbLog, '2026-12-08 15:50:00 start: scope=common; threads=16; resumed=no; version=Xiaohu v3.1.1')
        (Get-Item -LiteralPath $mixGameLog).LastWriteTime = (Get-Date).AddMinutes(-10)
        (Get-Item -LiteralPath $mixSbLog).LastWriteTime = (Get-Date)
        $savedVLog2 = $env:VICTORY_LOG_FILE; $savedLLog2 = $env:XIAOHU_LOG_FILE; $savedVH2 = $env:VICTORY_HOME; $savedLH2 = $env:XIAOHU_HOME
        try {
            $env:VICTORY_LOG_FILE = ''; $env:XIAOHU_LOG_FILE = ''; $env:VICTORY_HOME = ''; $env:XIAOHU_HOME = ''
            $foundRun = Find-RunLog $sbMixDir
            $foundSb = Find-ShaderBuildLog $sbMixDir
            if ($foundRun -ne $mixGameLog -or $foundSb -ne $mixSbLog) {
                $bad++; Write-Host "Find-RunLog / Find-ShaderBuildLog separation failed: run=$foundRun sb=$foundSb"
            } else { Write-Host 'ok: Find-RunLog ignores shader-build-*.log and launcher-*.log while Find-ShaderBuildLog picks it' }
        } finally {
            $env:VICTORY_LOG_FILE = $savedVLog2; $env:XIAOHU_LOG_FILE = $savedLLog2; $env:VICTORY_HOME = $savedVH2; $env:XIAOHU_HOME = $savedLH2
        }
    }
    catch { $bad++; Write-Host "shader-build self-test failed: $($_.Exception.Message)" }
    finally { try { Remove-Item -LiteralPath $sbTmp -Recurse -Force -ErrorAction SilentlyContinue } catch { } }

    # Commit-pressure process reporting self-tests: healthy omitted, low live headroom, 16 GB low limit,
    # run-log headroom warning, Event 2004 XML parsing, privacy scrubbing, and live smoke test.
    $cpTmp = Join-Path $tempRoot ("victory-report-cp-" + [guid]::NewGuid().ToString('N'))
    $svCs = $script:CommitStateOverride; $svCp = $script:CommitProcessesOverride; $svCe = $script:CommitEvent2004Override
    try {
        New-Item -ItemType Directory -Force $cpTmp | Out-Null
        $fakeProcs = @(
            [pscustomobject]@{ ProcessName = 'chrome'; CommitBytes = [int64]2147483648 },
            [pscustomobject]@{ ProcessName = 'chrome'; CommitBytes = [int64]1073741824 },
            [pscustomobject]@{ ProcessName = 'peripheral_hub'; CommitBytes = [int64]4294967296 },
            [pscustomobject]@{ ProcessName = 'tinyapp'; CommitBytes = [int64]33554432 },
            [pscustomobject]@{ ProcessName = 'Discord'; CommitBytes = [int64]536870912 }
        )
        $script:CommitProcessesOverride = $fakeProcs
        $script:CommitEvent2004Override = ''

        # 1. Healthy 32 GB PC (40 GB free commit, no run warning) -> Commit: line omitted.
        $script:CommitStateOverride = @{ RamMB = [int64]32768; TotalCommitMB = [int64]65536; FreeCommitMB = [int64]40960; UsedCommitMB = [int64]24576 }
        $repHealthy = @(Get-ReportLines '' '')
        if (@($repHealthy -like 'Commit:*').Count -ne 0) { $bad++; Write-Host ("unexpected Commit line on healthy PC: " + (@($repHealthy -like 'Commit:*') -join ' | ')) }
        else { Write-Host 'ok: Commit: omitted when headroom is healthy' }

        # 2. Low live commit headroom (< 8 GB free) -> groups/sorts top processes descending and skips tiny ones.
        $script:CommitStateOverride = @{ RamMB = [int64]32768; TotalCommitMB = [int64]36864; FreeCommitMB = [int64]3072; UsedCommitMB = [int64]33792 }
        $repLowNow = @(Get-ReportLines '' '')
        $lowNowLine = @($repLowNow -like 'Commit:*') | Select-Object -First 1
        $wantLowNow = 'Commit:    33.0 GB/36.0 GB used (3.0 GB free); largest now: peripheral_hub 4.0 GB, chrome 3.0 GB, Discord 512 MB'
        if ($lowNowLine -ne $wantLowNow) { $bad++; Write-Host "low-commit line mismatch: '$lowNowLine' (wanted '$wantLowNow')" }
        else { Write-Host "ok: $lowNowLine" }

        # 3. 16 GB RAM PC with < 36 GB commit limit -> Commit: line emitted even if > 8 GB currently free.
        $script:CommitStateOverride = @{ RamMB = [int64]16384; TotalCommitMB = [int64]28672; FreeCommitMB = [int64]14336; UsedCommitMB = [int64]14336 }
        $repRam16 = @(Get-ReportLines '' '')
        $ram16Line = @($repRam16 -like 'Commit:*') | Select-Object -First 1
        if (-not $ram16Line -or $ram16Line -notlike '*largest now: peripheral_hub 4.0 GB, chrome 3.0 GB*') { $bad++; Write-Host "16 GB low-limit Commit line missing: $ram16Line" }
        else { Write-Host "ok: 16 GB low commit limit triggers Commit: line" }

        # 4. Run log with low commit headroom warning -> Commit: line emitted even on healthy live state.
        $cpLog = Join-Path $cpTmp 'xiaohu-v3-commit-low.log'
        $cpBase = (Get-Date).AddMinutes(-2)
        $cpSt = { param([int]$s) $cpBase.AddSeconds($s).ToString('yyyy-MM-ddTHH:mm:ss.000000Z', $inv) }
        [IO.File]::WriteAllLines($cpLog, @(
            "$(& $cpSt 5)  WARN xiaohu_gpu::pipeline::make: used_mib=30000 limit_mib=32768 headroom_mib=2768 pipelines: Windows commit headroom fell below 4 GiB; pausing drawn-pipeline and quad mask variant retention to avoid OOM"
        ), (New-Object Text.UTF8Encoding($false)))
        $script:CommitStateOverride = @{ RamMB = [int64]32768; TotalCommitMB = [int64]65536; FreeCommitMB = [int64]40960; UsedCommitMB = [int64]24576 }
        $repLogLow = @(Get-ReportLines $cpLog '')
        $logLowLine = @($repLogLow -like 'Commit:*') | Select-Object -First 1
        if (-not $logLowLine -or $logLowLine -notlike 'Commit:    low headroom during run;*largest now: peripheral_hub 4.0 GB*') { $bad++; Write-Host "run-log low-commit line mismatch: $logLowLine" }
        else { Write-Host "ok: $logLowLine" }

        # 5. Event 2004 XML parsing -> extracts bare process names + sizes only (no paths, no PIDs).
        $evXml = [xml]@'
<Event xmlns="http://schemas.microsoft.com/win/2004/08/events/event">
  <EventData>
    <Data Name="Process_1_Name">C:\Program Files\Vendor\lghub_agent.exe</Data>
    <Data Name="Process_1_ID">4120</Data>
    <Data Name="Process_1_CommitCharge">32104880537</Data>
    <Data Name="Process_2_Name">victory.exe</Data>
    <Data Name="Process_2_ID">9912</Data>
    <Data Name="Process_2_CommitCharge">24481313587</Data>
    <Data Name="Process_3_Name">small.exe</Data>
    <Data Name="Process_3_ID">1234</Data>
    <Data Name="Process_3_CommitCharge">10485760</Data>
  </EventData>
</Event>
'@
        $parsed2004 = Read-ResourceExhaustionEvent $evXml
        if ($parsed2004 -ne 'lghub_agent 29.9 GB, victory 22.8 GB') { $bad++; Write-Host "Event 2004 parse mismatch: '$parsed2004'" }
        else { Write-Host "ok: Event 2004 parsed cleanly: $parsed2004" }

        # 6. Privacy: process names with paths, user name, or computer name leak nothing after Protect-Text.
        $privProcs = @(
            [pscustomobject]@{ ProcessName = "C:\Users\$user\SecretTool\Jane Example.exe"; CommitBytes = [int64]2147483648 },
            [pscustomobject]@{ ProcessName = "$pc-agent"; CommitBytes = [int64]1073741824 }
        )
        $privTop = @(Get-TopCommitProcesses -Top 5 -MinMB 100 -Source $privProcs)
        $privRaw = 'Commit:    ' + (Format-CommitPressureLine @{ RamMB = [int64]16384; TotalCommitMB = [int64]24576; FreeCommitMB = [int64]2048; UsedCommitMB = [int64]22528 } $null $privTop '')
        $privClean = Protect-Text $privRaw $ctx
        $privLeaks = @(@($user, $pc, 'Jane', 'SecretTool', 'Users\', 'C:\') | Where-Object { $privClean.IndexOf($_, [StringComparison]::OrdinalIgnoreCase) -ge 0 })
        $privNoRatio = $privClean -replace '\b\d+(?:\.\d+)?\s*(?:MB|GB)/\d+(?:\.\d+)?\s*(?:MB|GB)\b', ''
        if ($privLeaks.Count -gt 0 -or $privNoRatio -match '[\\/]') { $bad++; Write-Host "Commit privacy leak [$($privLeaks -join ', ')]: $privClean" }
        else { Write-Host "ok: Commit privacy scrubbed cleanly: $privClean" }

        # 7. Live smoke test (no paths, no errors).
        $liveTop = @(Get-TopCommitProcesses -Top 5 -MinMB 1)
        $badLive = @($liveTop | Where-Object { $_.Name -match '[\\/]' -or -not $_.Name })
        if ($badLive.Count -gt 0) { $bad++; Write-Host 'live Get-TopCommitProcesses returned unsafe process name' }
        else { Write-Host "ok: live Get-TopCommitProcesses returned $($liveTop.Count) clean process names" }
    }
    catch { $bad++; Write-Host "commit-pressure self-test failed: $($_.Exception.Message)" }
    finally {
        $script:CommitStateOverride = $svCs
        $script:CommitProcessesOverride = $svCp
        $script:CommitEvent2004Override = $svCe
        try { Remove-Item -LiteralPath $cpTmp -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    }

    # Plain-words known causes at the top of the report (causes 1-6, negatives, placement, and privacy).
    $pcTmp = Join-Path $tempRoot ("victory-report-pc-" + [guid]::NewGuid().ToString('N'))
    $svPcLog = $script:Log; $svPcGame = $script:GameDir; $svPcSb = $script:ShaderBuildDirOverride
    try {
        New-Item -ItemType Directory -Force $pcTmp | Out-Null
        $pcEmptySb = Join-Path $pcTmp 'sb-empty'
        New-Item -ItemType Directory -Force $pcEmptySb | Out-Null
        $script:ShaderBuildDirOverride = $pcEmptySb
        $pcBase = (Get-Date).AddMinutes(-10)
        $pcSt = { param([int]$s) $pcBase.AddSeconds($s).ToString('yyyy-MM-ddTHH:mm:ss.000000Z', $inv) }

        # 1. Clean run + near-miss negative checks (<=150ms, different 5s block, non-upload grow, normal commit/budget/busy, warm cache).
        $cleanLog = Join-Path $pcTmp 'xiaohu-v3-clean.log'
        [IO.File]::WriteAllLines($cleanLog, @(
            '# xiaohu=v3.4.7 exe=victory.exe console=series-x build=release card_mb=12282 switches: XIAOHU_HW_RT=1',
            '# check: ram_mb=32768 commit_mb=65536 card_mb=12282',
            "$(& $pcSt 1)  INFO xiaohu_gpu::device: Xiaohu host device: created on high-performance adapter adapter=Test Card vendor=0x10de device=0x2786 own_memory_mb=12010",
            "$(& $pcSt 2)  INFO victory::in_effect: in effect: mode: console=Series X; output=2560x1440; upscaler=DLSS quality; fg=off; fps_cap=60 fps",
            "$(& $pcSt 2)  INFO xiaohu_gpu::host: in effect: display: output=2560x1440; tearing=on; window=borderless",
            "$(& $pcSt 2)  INFO victory::in_effect: in effect: ray_tracing: asked=yes; in_effect=yes",
            "$(& $pcSt 3)  INFO xiaohu_gpu::pipeline::make: in effect: shaders_ready: cached=6500; made=0; skipped=0; cold=no",
            # Under-150 ms frame with upload grow -> must NOT trigger cause (1).
            "$(& $pcSt 10)  INFO xiaohu_gpu::host: times between presents over 200 frames: shortest 12.0 ms, median 16.6, 95th percentile 20.0, 99th 25.0, longest 140.0; change from one to the next: median 0.3 ms, 95th percentile 2.0, largest 50.0",
            "$(& $pcSt 10)  INFO xiaohu_gpu::host: 60.0 fps, 16.6 ms/frame (3.0 ms preparing: copies 0.1 ms 0.1 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 85% busy",
            "$(& $pcSt 10)  INFO xiaohu_gpu::host:   card memory, the system's count: the card's own in use 7500 MB of a budget of 11242 MB, the PC's shared with the card in use 300 MB of 15000 MB",
            "$(& $pcSt 10)  INFO xiaohu_gpu::alloc_bg:   alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +0 bg refills (+0 spare hits, +8 fg grows) since last line; total 1 bg refills, 0 spare hits, 8 fg grows (last=upload 131072 KiB, max=131072 KiB; card=0 upload=8)",
            # >150 ms frame with non-upload grow -> must NOT trigger cause (1).
            "$(& $pcSt 15)  INFO xiaohu_gpu::host: times between presents over 200 frames: shortest 12.0 ms, median 16.6, 95th percentile 20.0, 99th 25.0, longest 220.0; change from one to the next: median 0.3 ms, 95th percentile 2.0, largest 50.0",
            "$(& $pcSt 15)  INFO xiaohu_gpu::host: 60.0 fps, 16.6 ms/frame (3.0 ms preparing: copies 0.1 ms 0.1 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 88% busy",
            "$(& $pcSt 15)  INFO xiaohu_gpu::alloc_bg:   alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +0 bg refills (+0 spare hits, +4 fg grows) since last line; total 1 bg refills, 0 spare hits, 12 fg grows (last=card 131072 KiB, max=131072 KiB; card=4 upload=8)",
            # Upload grow in a DIFFERENT 5 s block (>2 s after a >150 ms frame) -> must NOT trigger cause (1).
            "$(& $pcSt 20)  INFO xiaohu_gpu::host: times between presents over 200 frames: shortest 12.0 ms, median 16.6, 95th percentile 20.0, 99th 25.0, longest 260.0; change from one to the next: median 0.3 ms, 95th percentile 2.0, largest 50.0",
            "$(& $pcSt 20)  INFO xiaohu_gpu::host: 60.0 fps, 16.6 ms/frame (3.0 ms preparing: copies 0.1 ms 0.1 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 84% busy",
            "$(& $pcSt 26)  INFO xiaohu_gpu::alloc_bg:   alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +0 bg refills (+0 spare hits, +4 fg grows) since last line; total 1 bg refills, 0 spare hits, 16 fg grows (last=upload 131072 KiB, max=131072 KiB; card=4 upload=12)",
            "$(& $pcSt 30)  INFO xiaohu_gpu::shadow: memory: process 5000 MB private and resident; process commit 12000 MB; system commit 20000 of 65536 MB"
        ), (New-Object Text.UTF8Encoding($false)))
        $repClean = @(Get-ReportLines $cleanLog '')
        if (@($repClean -like 'What we found*').Count -ne 0) {
            $bad++; Write-Host ("clean run unexpectedly emitted plain causes: " + (@($repClean -like '- *') -join ' | '))
        } else { Write-Host 'ok: clean run and near-misses emit no plain-words causes' }

        # 1b. From 3.4.7 on the log says how much memory was free: a block made while the world is built on a PC with 7 GB
        # free is no lack of memory; one on a card under 10 GB, where alloc_bg writes nothing, is.
        foreach ($c in @(@{ Name = 'enough memory'; Free = 7256; AllocBg = $true; Want = 0 }, @{ Name = 'an 8 GB card, 900 MB free'; Free = 900; AllocBg = $false; Want = 1 })) {
            $waitLog = Join-Path $pcTmp "xiaohu-v3-waited-$($c.Free).log"
            $waitRows = @(
                '# xiaohu=v3.4.8 exe=victory.exe console=series-s build=release',
                "$(& $pcSt 10)  INFO xiaohu_gpu::host: times between presents over 75 frames: shortest 0.7 ms, median 45.4, 95th percentile 224.1, 99th 387.8, longest 568.3; change from one to the next: median 16.2 ms, 95th percentile 186.1, largest 553.2; total interval 5271545 us",
                "$(& $pcSt 10)  INFO xiaohu_gpu::host: 14.2 fps, 70.3 ms/frame (16.3 ms preparing: copies 0.1 ms 0.2 MB; 0.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 1662 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 38% busy"
            )
            if ($c.AllocBg) {
                $waitRows += "$(& $pcSt 10)  INFO xiaohu_gpu::alloc_bg:   alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +7 bg refills (+0 spare hits, +3 fg grows) since last line; total 25 bg refills, 11 spare hits, 9 fg grows (last=upload 131072 KiB, max=178304 KiB; card=2 upload=3)"
            }
            $waitRows += "$(& $pcSt 10)  INFO xiaohu_gpu::heaps:   heaps made on a frame thread: +3 (384 MB) in 349.3 ms, the longest 255.1 ms (card=1 upload=2 readback=0 shared=0 gpu_upload=0); free memory $($c.Free) MB; empty upload heaps kept 1 (128 MB), 0 released late so far"
            [IO.File]::WriteAllLines($waitLog, $waitRows, (New-Object Text.UTF8Encoding($false)))
            $waitRep = @(Get-ReportLines $waitLog '')
            $waitGot = @($waitRep -like '*. The PC was short of free memory:*').Count
            if ($waitGot -ne $c.Want) { $bad++; Write-Host "cause (1), $($c.Name): $waitGot line(s), not $($c.Want)" }
            else { Write-Host "ok: cause (1), $($c.Name)" }
        }

        # 2. Combined causes (1)-(4) at the top of the report + privacy check via full Invoke-Report.
        $amdLikeLog = Join-Path $pcTmp 'xiaohu-v3-amdlike.log'
        [IO.File]::WriteAllLines($amdLikeLog, @(
            "# xiaohu=v3.4.6 exe=victory.exe console=series-x build=release card_mb=16304 switches: XIAOHU_HW_RT=1 VICTORY_MENU_ARGS=-Exe 'E:\Some Games\My Copy (v1)\game_scarlett_master.exe'",
            '# check: ram_mb=31862 commit_mb=89206 card_mb=16304',
            "$(& $pcSt 1)  INFO xiaohu_gpu::device: Xiaohu host device: created on high-performance adapter adapter=AMD Radeon RX 9060 XT vendor=0x1002 device=0x7590 own_memory_mb=16191",
            "$(& $pcSt 2)  INFO victory::in_effect: in effect: mode: console=Series X; output=2560x1440; upscaler=FSR quality; fg=FSR 2x; fps_cap=60 fps",
            "$(& $pcSt 2)  INFO xiaohu_gpu::host: in effect: display: output=3840x2160; tearing=on; window=borderless",
            "$(& $pcSt 2)  INFO victory::in_effect: in effect: ray_tracing: asked=yes; in_effect=yes",
            "$(& $pcSt 3)  INFO xiaohu_gpu::pipeline::make: in effect: shaders_ready: cached=9194; made=0; skipped=0; cold=no",
            "$(& $pcSt 10)  INFO xiaohu_gpu::host: times between presents over 140 frames: shortest 25.0 ms, median 34.0, 95th percentile 55.0, 99th 210.0, longest 464.2; change from one to the next: median 0.5 ms, 95th percentile 8.0, largest 420.0",
            "$(& $pcSt 10)  INFO xiaohu_gpu::host: 28.0 fps, 35.7 ms/frame (6.0 ms preparing: copies 0.2 ms 0.2 MB; 12.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4200 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 100% busy",
            "$(& $pcSt 10)  INFO xiaohu_gpu::host:   card memory, the system's count: the card's own in use 12753 MB of a budget of 10005 MB, the PC's shared with the card in use 894 MB of 15163 MB",
            "$(& $pcSt 10)  INFO xiaohu_gpu::alloc_bg:   alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +0 bg refills (+0 spare hits, +12 fg grows) since last line; total 10 bg refills, 5 spare hits, 120 fg grows (last=upload 131072 KiB, max=178304 KiB; card=2 upload=118)",
            "$(& $pcSt 15)  INFO xiaohu_gpu::host: times between presents over 135 frames: shortest 25.0 ms, median 35.0, 95th percentile 50.0, 99th 180.0, longest 310.0; change from one to the next: median 0.5 ms, 95th percentile 8.0, largest 280.0",
            "$(& $pcSt 15)  INFO xiaohu_gpu::host: 27.0 fps, 37.0 ms/frame (6.0 ms preparing: copies 0.2 ms 0.2 MB; 12.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4300 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 100% busy",
            "$(& $pcSt 15)  INFO xiaohu_gpu::host:   card memory, the system's count: the card's own in use 11300 MB of a budget of 11100 MB, the PC's shared with the card in use 894 MB of 15163 MB",
            "$(& $pcSt 15)  INFO xiaohu_gpu::alloc_bg:   alloc_bg heaps (XIAOHU_ALLOC_OFF_FRAME): +0 bg refills (+0 spare hits, +14 fg grows) since last line; total 10 bg refills, 5 spare hits, 134 fg grows (last=upload 131072 KiB, max=178304 KiB; card=2 upload=132)",
            "$(& $pcSt 20)  INFO xiaohu_gpu::host: 26.5 fps, 37.7 ms/frame (6.0 ms preparing: copies 0.2 ms 0.2 MB; 12.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4400 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 100% busy",
            "$(& $pcSt 25)  INFO xiaohu_gpu::shadow: memory: process 5400 MB private and resident; process commit 11332 MB; system commit 67168 of 89206 MB"
        ), (New-Object Text.UTF8Encoding($false)))
        $script:Log = $amdLikeLog; $script:GameDir = ''
        $repAmd = @(Invoke-Report)
        $topOk = $repAmd.Count -ge 6 -and
            $repAmd[1] -eq 'What we found (known causes, in plain words):' -and
            $repAmd[2] -like '- PC short of memory (stutters):*2 times*464 ms*26 grows*3.4.7*' -and
            $repAmd[3] -like "- Other programs hold much of the PC's memory:*54.5 GB*31.1 GB RAM*" -and
            $repAmd[4] -like '- Card memory past budget and other programs use the card:*9.8 GB*15.8 GB card*' -and
            $repAmd[5] -like '- Graphics card at 100%:*100% of gameplay*ray tracing on*output 2560x1440*'
        if (-not $topOk) {
            $bad++; Write-Host ("combined causes (1)-(4) mismatch: " + (($repAmd | Select-Object -First 7) -join ' | '))
        } else { Write-Host 'ok: causes (1)-(4) appear in plain words at the top of the report' }
        $topSlash = @($repAmd[1..5] | Where-Object { $_ -match '[\\/]' })
        if ($topSlash.Count -gt 0) {
            $bad++; Write-Host ("unexpected slash in plain causes: " + ($topSlash -join ' | '))
        } else { Write-Host 'ok: plain-words causes contain no paths or slashes' }

        # 3. Cause (3) split: budget shrunk without over-budget vs over-budget with normal budget.
        $rShrunk = @{ LogVersion = '3.4.7'; LogCardMB = 16191; VramPeakMB = 8500; VramBudgetMB = 10000; VramBudgetMinMB = 10000; Budget = 0; Oom = 0; VramOverBudgetBlocks = 0 }
        $cShrunk = @(Get-PlainCauses $rShrunk 16191 $null $false)
        if ($cShrunk.Count -ne 2 -or $cShrunk[1] -notlike '- Other programs use the graphics card:*9.8 GB*15.8 GB card*') {
            $bad++; Write-Host ("shrunk-only cause (3) mismatch: " + ($cShrunk -join ' | '))
        } else { Write-Host 'ok: budget far under card size alone flags other programs using the card' }

        $rOverOnly = @{ LogVersion = '3.4.7'; LogCardMB = 12010; VramPeakMB = 11500; VramBudgetMB = 11242; VramBudgetMinMB = 11242; Budget = 25; Oom = 0; VramOverBudgetBlocks = 5 }
        $cOverOnly = @(Get-PlainCauses $rOverOnly 12010 $null $false)
        if ($cOverOnly.Count -ne 2 -or $cOverOnly[1] -notlike '- Card memory past budget:*25 s over budget*') {
            $bad++; Write-Host ("over-only cause (3) mismatch: " + ($cOverOnly -join ' | '))
        } else { Write-Host 'ok: over-budget with normal budget flags card memory past budget only' }

        # 4. Cause (5): shaders still being built (cold start + in-play compiles).
        $coldLog = Join-Path $pcTmp 'xiaohu-v3-cold.log'
        [IO.File]::WriteAllLines($coldLog, @(
            '# xiaohu=v3.4.6 exe=victory.exe console=series-s build=release',
            "$(& $pcSt 1)  INFO xiaohu_gpu::host:   pipelines since the last line: in play: 0 from their blob (0.0 ms), 2 compiled (310.0 ms)",
            "$(& $pcSt 5)  INFO xiaohu_gpu::pipeline::make: in effect: shaders_ready: cached=1106; made=7293; skipped=0; cold=yes"
        ), (New-Object Text.UTF8Encoding($false)))
        $repCold = @(Get-ReportLines $coldLog '')
        if ($repCold[1] -ne 'What we found (known causes, in plain words):' -or
            $repCold[2] -notlike '- Shaders still being built:*7,293 new pipelines built*2 compiled during play (310 ms)*') {
            $bad++; Write-Host ("cause (5) cold shaders mismatch: " + (($repCold | Select-Object -First 4) -join ' | '))
        } else { Write-Host 'ok: cause (5) flags shaders still being built at the top' }

        # 5. Cause (6): card reset on < 3.4.5, >= 3.4.5, and Display 4101 with version not logged.
        $rstOld = @{ LogVersion = '3.4.4'; DeviceRemoved = 'DXGI_ERROR_DEVICE_HUNG (0x887A0006)'; Stall = 0; HostGpuFailure = $false }
        $cRstOld = @(Get-PlainCauses $rstOld 0 $null $false)
        if ($cRstOld.Count -ne 2 -or $cRstOld[1] -notlike '- Graphics card was reset:*version 3.4.4; one cause of card resets was fixed in 3.4.5*Update to the newest build*') {
            $bad++; Write-Host ("cause (6) <3.4.5 mismatch: " + ($cRstOld -join ' | '))
        } else { Write-Host 'ok: cause (6) on <3.4.5 names version and 3.4.5 fix' }

        $rstNew = @{ LogVersion = '3.4.6'; DeviceRemoved = 'DXGI_ERROR_DEVICE_REMOVED (0x887A0005)'; Stall = 0; HostGpuFailure = $false }
        $cRstNew = @(Get-PlainCauses $rstNew 0 $null $false)
        if ($cRstNew.Count -ne 2 -or $cRstNew[1] -notlike '- Graphics card was reset:*version 3.4.6; one cause was fixed in 3.4.5, so this is another cause*') {
            $bad++; Write-Host ("cause (6) >=3.4.5 mismatch: " + ($cRstNew -join ' | '))
        } else { Write-Host 'ok: cause (6) on >=3.4.5 distinguishes newer build from 3.4.5 fix' }

        $rstSys = @{ LogVersion = ''; DeviceRemoved = ''; Stall = 0; HostGpuFailure = $false }
        $cRstSys = @(Get-PlainCauses $rstSys 0 $null $true)
        if ($cRstSys.Count -ne 2 -or $cRstSys[1] -notlike '- Graphics card was reset:*version not logged*3.4.5*') {
            $bad++; Write-Host ("cause (6) Display 4101 mismatch: " + ($cRstSys -join ' | '))
        } else { Write-Host 'ok: cause (6) detects Display 4101 card reset when version not logged' }
    }
    catch { $bad++; Write-Host "plain-causes self-test failed: $($_.Exception.Message)" }
    finally {
        $script:Log = $svPcLog; $script:GameDir = $svPcGame; $script:ShaderBuildDirOverride = $svPcSb
        try { Remove-Item -LiteralPath $pcTmp -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    }

    # What logs from 3.4.8 on prove, for the player: one made-up log for each cause, and a healthy one without advice.
    $nwTmp = Join-Path $tempRoot ("victory-report-nw-" + [guid]::NewGuid().ToString('N'))
    $svNwSb = $script:ShaderBuildDirOverride
    try {
        New-Item -ItemType Directory -Force (Join-Path $nwTmp 'sb-empty') | Out-Null
        $script:ShaderBuildDirOverride = Join-Path $nwTmp 'sb-empty'
        $nwBase = (Get-Date).AddMinutes(-15)
        $nwSt = { param([int]$s) $nwBase.AddSeconds($s).ToString('yyyy-MM-ddTHH:mm:ss.000000Z', $inv) }
        $nwRow = { param([int]$s, [string]$rest) "$(& $nwSt $s) $rest" }
        # A log of ten minutes in the world with $Rows added; $Fps, $Busy: of its five-second lines.
        $nwWrite = { param([string]$Name, [string[]]$Rows, [string]$Version = '3.4.8', [string]$Fps = '62.0', [int]$Busy = 100, [string]$Rt = 'no')
            $p = Join-Path $nwTmp "xiaohu-v3-$Name.log"
            $all = @("# xiaohu=v$Version exe=victory.exe console=series-s build=release card_mb=12282", '# check: ram_mb=32768 commit_mb=65536 card_mb=12282',
                (& $nwRow 1 "INFO xiaohu_gpu::device: Xiaohu host device: created on high-performance adapter adapter=Test Card vendor=0x10de device=0x2786 own_memory_mb=12010"),
                (& $nwRow 2 "INFO victory::in_effect: in effect: ray_tracing: asked=$Rt; in_effect=$Rt"))
            foreach ($s in 10, 200, 400, 610) {
                $all += (& $nwRow $s "INFO xiaohu_gpu::host: $Fps fps, $((1000.0 / [double]::Parse($Fps, $inv)).ToString('0.0', $inv)) ms/frame (3.0 ms preparing: copies 0.1 ms 0.1 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about $Busy% busy")
            }
            [IO.File]::WriteAllLines($p, @($all | Select-Object -First 7) + @($Rows) + @($all | Select-Object -Last 1), (New-Object Text.UTF8Encoding($false)))
            return $p
        }
        # The line of long_frames.rs: frames and ms by cause (made, card, others, unnamed), processors held, the longest's heaps and pipelines.
        $nwLong = { param([int[]]$n, [double[]]$held = @(8.0, 1.5, 8.7, 1.3), [string]$heaps = '0.0', [string]$pipes = '0.0', [string]$landed = '1.2')
            $t = "memory or pipelines made on a frame thread $($n[0]) ($($n[0] * 40) ms), the card $($n[1]) ($($n[1] * 40) ms), the rest of the PC on the processors $($n[2]) ($($n[2] * 40) ms), unnamed $($n[3]) ($($n[3] * 40) ms), our work on submissions 0 (0 ms), the present call 0 (0 ms), a PC as full as ever 0 (0 ms)"
            $sum = $n[0] + $n[1] + $n[2] + $n[3]
            $h = @($held | ForEach-Object { $_.ToString('0.0', $inv) })
            & $nwRow 500 ("INFO xiaohu_gpu::long_frames: long frames: $sum over 40 ms, $($sum * 40) ms lost over the usual 25.0; $t; the longest, frame 4200, took 105.0 ms: $heaps ms heaps made, $pipes ms pipelines waited for, 0.0 ms waiting for the card, 6.5 ms work on submissions, 3 storage reads (7.0 ms); since the start $sum, $($sum * 40) ms: $t; " +
                "of 16 processors the game held $($h[0]) in them and the rest of the PC (Windows, drivers, other programs) $($h[1]), in all frames $($h[2]) and $($h[3]); streamed textures in the longest: 12 made in 3.0 ms of the readers' time, 1.0 ms sending; made a frame 9.0 in the long ones, 3.0 in all; made in 10 ms $landed in the long ones, 1.1 in all; the longest came 88.2 s after the last loading or streaming pause")
        }
        $nwScreen = { param([int]$s, [string]$say, [int]$waited = 0) & $nwRow $s "INFO xiaohu_gpu::screenpath: screen: $say waited=$waited presents=400 see_through=1 dxgi=`"no word`"" }
        $nwDirect = 'the picture should go to the screen directly: the window fills it (3440x1440), nothing in its way'
        $nwLights = { param([string]$end) & $nwRow 300 "INFO xiaohu_gpu::picturewatch: the title's lights, as it draws them: lights near the camera 12 to 240, 130.2 in the mean, over 9000 frames, $end; glows 5 to 90, 40.0 in the mean, over 9000 frames, never gone for one to 3 frames and back" }
        $nwDry = { param([int]$holes, [string]$cause) & $nwRow 320 "INFO xiaohu_hle::modules::wasapi: audio: the device ran dry (heard as crackle or a dropout; the longest one is described) name=Jane Example Headset holes=$holes lost_ms=$($holes * 20) longest_ms=80 ran_ms=2 asked_again=true pc_busy_percent=97 cause=`"$cause`"" }
        $nwLoad = { param([string]$drive, [int]$pct) & $nwRow 12 "INFO xiaohu_gpu::loadwatch: loading: 33.5 s (33.5 s without a world on the screen, 0.5 s held by the title for its streaming; 10519 frames, the longest 913 ms); 80620 storage reads, 2164 MB of the files ($drive), 4732 MB unpacked; of 12 readers 2.5 busy on average ($pct% of that waiting for the drive), all of them for 6.3 s, 0 reads by spare ones" }
        $nwCommit = & $nwRow 100 'INFO xiaohu_gpu::shadow: memory: process 5000 MB private and resident; process commit 12000 MB; system commit 40000 of 65536 MB'
        $nwBudget = { param([int]$used, [int]$allowed) foreach ($s in 100, 105, 110) { & $nwRow $s "INFO xiaohu_gpu::host:   card memory, the system's count: the card's own in use $used MB of a budget of $allowed MB, the PC's shared with the card in use 300 MB of 15000 MB" } }
        # Reflex's line belongs to the look before it.
        $nwSleep = { param([double]$ms) foreach ($s in 401, 402, 403, 404) {
                & $nwRow $s "INFO xiaohu_gpu::host: 24.0 fps, 41.7 ms/frame (3.0 ms preparing: copies 0.1 ms 0.1 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 4500 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 60% busy"
                & $nwRow $s "INFO xiaohu_gpu::reflex:   Reflex: 111 sleeps before a game tick since the last line, $($ms.ToString('0.0', $inv)) ms on average, the longest 48.9 ms" } }
        # Twelve looks at the same place, every other one over the budget and a quarter slower.
        $nwSwing = { foreach ($i in 0..11) {
                $o = $i % 2
                & $nwRow (100 + 5 * $i) "INFO xiaohu_gpu::host: $(if ($o) { '40.0 fps, 25.0' } else { '50.0 fps, 20.0' }) ms/frame (3.0 ms preparing: copies 0.1 ms 0.1 MB; 5.0 ms on the GPU; 0.0 ms copying back 0.0 MB), 6100 draws/frame; dropped per frame: 0 without a host pipeline (0 being made), 0 indirect executions; the card about 100% busy"
                & $nwRow (100 + 5 * $i) "INFO xiaohu_gpu::host:   card memory, the system's count: the card's own in use $(if ($o) { 11400 } else { 11000 }) MB of a budget of 11242 MB, the PC's shared with the card in use 300 MB of 15000 MB" } }
        $nwLowRam = @((& $nwRow 100 'INFO xiaohu_gpu::host: times between presents over 75 frames: shortest 0.7 ms, median 45.4, 95th percentile 224.1, 99th 387.8, longest 568.3; change from one to the next: median 16.2 ms, 95th percentile 186.1, largest 553.2'),
            (& $nwRow 100 'INFO xiaohu_gpu::heaps:   heaps made on a frame thread: +3 (384 MB) in 349.3 ms, the longest 255.1 ms (card=1 upload=2 readback=0 shared=0 gpu_upload=0); free memory 900 MB; empty upload heaps kept 1 (128 MB), 0 released late so far'))
        $nwPaid = & $nwRow 150 'WARN xiaohu_gpu::upload_reserve: upload memory refused: a submission''s bytes went up through the reserve before its lists (XIAOHU_UPLOAD_RESERVE) times=64 bytes=81920 rounds=1 us=900 total_mb=120 longest_us=191000'
        $nwNoBuffer = { param([int]$s, [string]$err) & $nwRow $s "WARN xiaohu_gpu::host: host buffers: no upload buffer (the first 8 times, then at each doubling) error=$err size=65536 times=256" }
        $nwRemoved = & $nwRow 600 'ERROR xiaohu_gpu::host: device removed: DXGI_ERROR_DEVICE_HUNG (0x887A0006); the process ends'
        $nwRescue = & $nwRow 200 'INFO xiaohu_gpu::pager: streamed memory: the title waited for streaming with its pool full; the pool''s budget was raised to 2884 MB (in use 2499 MB) so that it can go on (XIAOHU_STREAM_RESCUE=0 turns this off) at_its_stop=2 in_a_wait=1'

        $nwCases = @(
            @{ Name = 'healthy'; Rows = @((& $nwLong @(0, 0, 1, 3)), (& $nwScreen 20 $nwDirect), (& $nwLights 'never gone for one to 3 frames and back'), (& $nwDry 1 'all processors were taken'), (& $nwLoad 'SSD' 66), $nwCommit
                    (& $nwBudget 7000 7500)
                    (& $nwRow 300 'INFO xiaohu_gpu::loadwatch: hitch: frame 14000 took 131.9 ms (1/200); frame heaps 0 (0.0 ms); pipelines waited 0 (0.0 ms blocked, 0 queued); tex landings 0 (max 0.0 ms); card waits 0 (0.0 ms); evictions 0; free RAM 6374 MB; card 7418/11242 MB; threads held 1 (CardWait=1)')
                    (& $nwRow 300 'INFO xiaohu_gpu::descriptor::host: host view heap: title view writes in last minute writes=1040384 past_host_limit=0 past_portable_limit=0 highest_slot=341782 highest_ever=341782 host_title_limit=606782 portable_title_limit=606782')
                    (& $nwRow 300 'INFO xiaohu_gpu::draw: heap pass: submissions with a program that poses bodies (body) or culls (cull) and picks views by index, with views waiting; not made here, they are null for it body=8192 cull=9523 made=false slots=0')); Want = @()
                Numbers = @('  long frames: 4 in 10.0 min, 160 ms lost: others 1 (40), card 0 (0), made 0 (0), unnamed 3 (120)', '  processor: of 16 threads game / rest 8.0 / 1.5 in long frames, 8.7 / 1.3 in all', '  textures landed in 10 ms: 1.2 in long frames, 1.1 in all',
                    '  over 100 ms: 1 told, the longest 131.9 ms, least free RAM then 6374 MB', '  screen: direct 590 s; presents waited 0 of 400', '  sound: dry 1x 20 ms, longest 80; decoder late 0x, cut 0x, PC busy 0%', '  lights: 12 to 240; gone and back 0x, most in a line 0',
                    '  views: highest slot 341782 of 606782, past the end 0; waiting at a submission: bodies 8192, culls 9523', "  loading: up to 33.5 s from SSD, 66% of the readers' time waiting for it") }
            @{ Name = 'other programs'; Rows = @(& $nwLong @(0, 0, 14, 1) @(4.0, 12.0, 8.7, 1.3)); Causes = @('others'); Want = @('1. Your processor was full in 14 of 15 long frames*Close other programs*') }
            @{ Name = 'other programs always'; Rows = @(& $nwLong @(0, 0, 0, 99) @(4.0, 12.0, 6.8, 8.8)); Want = @('1. In the 99 long frames*12 of its 16 threads worked for other programs or Windows*Close other programs*') }
            @{ Name = 'few long frames in a long time'; Rows = @(& $nwLong @(0, 0, 4, 0) @(4.0, 12.0, 8.7, 1.3)); Want = @() }
            @{ Name = 'shaders in long frames'; Rows = @(& $nwLong @(12, 0, 0, 3) @(8.0, 1.5, 8.7, 1.3) '2.0' '60.0'); Causes = @('shaders'); Want = @('1. The game was still building shaders in 12 of 15 long frames*Prepare shaders*') }
            @{ Name = 'shaders in play'; Rows = @(& $nwRow 100 'INFO xiaohu_gpu::host:   pipelines since the last line: in play: 0 from their blob (0.0 ms), 9 compiled (810.0 ms)'); Want = @('1. The game was still building shaders while you played.*Prepare shaders*') }
            @{ Name = 'the card in long frames'; Rows = @(& $nwLong @(0, 12, 0, 3)); Causes = @('card'); Want = @('1. The game waited for the graphics card in 12 of 15 long frames*upscaler setting*') }
            @{ Name = 'a slow card'; Rows = @(); Fps = '24.0'; Rt = 'yes'; Want = @('1. The graphics card was fully busy in 100% of the time, at 24 rendered frames a second.*Turn ray tracing off*') }
            @{ Name = 'a slow processor'; Rows = @(); Fps = '24.0'; Busy = 60; Want = @('1. Your processor and memory hold the game up more*in 100% of the looks, at 24 rendered*. Turn frame generation (2x) on*')
                Numbers = @("  speed: the processor side limits; 41.7 ms at 4500 draws (4 looks); preparing 3.0 ms; card 60% busy, under 85% in 100%; over the card's budget in 0%") }
            @{ Name = 'a slow processor, 16 GB of RAM'; Rows = @(); Fps = '24.0'; Busy = 60; RamMB = 16300; Want = @('1. Your processor and memory hold the game up more*24 GB. Close other programs*') }
            @{ Name = 'a slow processor, a 6 GB card'; Rows = @(); Fps = '24.0'; Busy = 60; CardMB = 6000; Want = @('1. Your processor and memory hold the game up more*rendered frames a second. Close other programs*') }
            @{ Name = 'a slow processor, an 8 GB card'; Rows = @(); Fps = '24.0'; Busy = 60; CardMB = 7899; RamMB = 24400; Want = @('1. Your processor and memory hold the game up more*Turn frame generation (2x) on*') }
            @{ Name = 'a card that is waited for'; Rows = @(& $nwSleep 12.5); Fps = '24.0'; Busy = 60; Want = @('1. The graphics card sets the pace*at 24 rendered*') }
            @{ Name = 'a cap of 30'; Rows = @((& $nwRow 3 'INFO victory::in_effect: in effect: mode: console=Series S (launcher); fps_cap=title default (default)'), (& $nwRow 3 'INFO xiaohu_hle::settings: in effect: title_defaults: fps_cap=30; sync_interval=2; output=1920x1080')); Fps = '30.0'; Busy = 60; Want = @('1. The game kept to its frame-rate cap of 30*another frame-rate cap*') }
            @{ Name = 'very slow, clock not known'; Rows = @(); Fps = '13.0'; Busy = 97; Want = @('1. The graphics card sets the pace*at 13 rendered*faster upscaler*', '2. At 13 rendered frames a second*XIAOHU_CARD_CLOCKS=1*') }
            @{ Name = 'a card held back'; Rows = @(& $nwRow 300 'INFO xiaohu_gpu::cardclock: card clock: 6 looks: 905 of 3105 MHz in the middle, lowest 870; power 59 of 60 W allowed; 75 C at most; state P0; held back by power 3, heat 1, the power supply 1, set clocks 0, nothing to do 1; link generation 4 x8'); Fps = '13.0'; Busy = 97
                Want = @('1. The graphics card ran at only 905 of its 3105 MHz, because of its power limit (60 W).*performance mode*'); Numbers = @('  card clock: 905 of 3105 MHz; 59 of 60 W; 75 C at most; of 6 looks held by power 3, heat 1, supply 1, set clocks 0, idle 1; link generation 4 x8') }
            @{ Name = 'a card at its power limit and fast'; Rows = @(& $nwRow 300 'INFO xiaohu_gpu::cardclock: card clock: 6 looks: 2610 of 3105 MHz in the middle, lowest 2550; power 199 of 200 W allowed; 64 C at most; state P2; held back by power 6, heat 0, the power supply 0, set clocks 0, nothing to do 0; link generation 4 x16'); Want = @() }
            @{ Name = 'DLSS 5 with a file of the player'; Rows = @((& $nwRow 300 'INFO xiaohu_gpu::dlss_nr: DLSS 5: nvngx_dlssnr.dll found, signed by NVIDIA version="310.9.16.0" ms=900')
                    (& $nwRow 301 "INFO xiaohu_gpu::dlss_nr: DLSS 5: NVIDIA's answer: it can run here available=Some(1) driver=`"621.47`"")
                    (& $nwRow 302 'INFO xiaohu_gpu::dlss_nr: DLSS 5: the last minute pictures=100 card_ms=9.00'); (& $nwRow 303 'INFO xiaohu_gpu::dlss_nr: DLSS 5: the last minute pictures=3000 card_ms=8.10')); Want = @()
                Numbers = @("  DLSS 5: nvngx_dlssnr.dll found, signed by NVIDIA version=`"310.9.16.0`" ms=900 | NVIDIA's answer: it can run here available=Some(1) driver=`"621.47`" | the last minute pictures=3000 card_ms=8.10") }
            @{ Name = 'AMDNR with a copy of the player'; Rows = @((& $nwRow 2 'INFO xiaohu::amdnr: AMDNR: found in the slot (a copy of the player''s, not part of xiaohu): OptiScaler.dll named=true')
                    (& $nwRow 2 'WARN xiaohu::amdnr: AMDNR: not loaded: the last 2 starts with it ended early')); Want = @()
                Numbers = @("  AMDNR: found in the slot (a copy of the player's, not part of xiaohu): OptiScaler.dll named=true | not loaded: the last 2 starts with it ended early") }
            @{ Name = 'no resizable bar'; Rows = @(); Fps = '30.0'; Busy = 97; Bar = $true; Want = @('1. The graphics card sets the pace*at 30 rendered*', '2. Resizable BAR is off.*BIOS*') }
            @{ Name = 'over the budget, slower then'; Rows = @(& $nwSwing); Causes = @('card-memory'); Want = @("1. The graphics card's memory was full*A frame took 25% longer then than at other times of this run*smaller output size*") }
            @{ Name = 'our own long frames'; Rows = @(& $nwLong @(0, 0, 2, 40) @(5.0, 1.5, 8.7, 1.3) '0.0' '0.0' '9.0'); Want = @('1. The game had 42 long frames*nothing on your PC explains most of them. Many textures were loaded during them. You need not change anything*') }
            @{ Name = 'refused memory'; Rows = @($nwPaid); Causes = @('memory'); Want = @('1. Windows refused the game memory 64 times*page file*'); Numbers = @('  upload memory: refused 0x; through the reserve 64x (120 MB, longest 191.0 ms); sent without 0x') }
            @{ Name = 'refused memory, others hold much'; Rows = @((& $nwNoBuffer 150 'Not enough memory resources are available to complete this operation. (0x8007000E)'), $nwCommit); Want = @('1. Windows refused the game memory 256 times*Other programs held about 27.3 GB of memory. Close other programs*') }
            @{ Name = 'refused after a reset only'; Rows = @($nwRemoved, (& $nwNoBuffer 601 'The GPU device instance has been suspended. (0x887A0005)')); Want = @('1. The graphics card stopped answering or was reset. The log alone does not say why. Send us this report*') }
            @{ Name = 'refused before a reset'; Rows = @((& $nwRow 599 'WARN xiaohu_gpu::upload_reserve: upload memory refused: a submission goes to the card without bytes its lists may read; it can draw wrong or hang the card times=512 number=21544'), $nwRemoved,
                    (& $nwRow 600 'ERROR xiaohu_gpu::upload_reserve: upload memory was refused before the device removal: submissions sent without bytes their lists may read (the last one''s number), and those whose bytes went through the reserve without=1310 last_without=22300 paid=0 bytes=0 longest_us=0')
                ); Want = @('1. The graphics card stopped answering or was reset. Before that, Windows had refused the game memory.*page file*') }
            @{ Name = 'short of memory'; Rows = $nwLowRam; Want = @('1. The PC was short of free memory: once in play a picture took over 150 ms (the longest 568 ms)*Close other programs*') }
            @{ Name = 'a long picture beside quick blocks'; Rows = @($nwLowRam | ForEach-Object { $_ -replace 'in 349\.3 ms, the longest 255\.1 ms', 'in 9.3 ms, the longest 5.1 ms' }); Want = @()
                Numbers = @('  short of memory: 3 blocks made in 9.3 ms on frame threads beside a picture of 568.3 ms') }
            @{ Name = 'XeSS without its file'; Rows = @(& $nwRow 3 'WARN xiaohu_gpu::dlss: XeSS was chosen but is not there (Intel XeSS runtime not found (no libxess.dll in xess\; run Get-Intel-XeSS.cmd)); in its place upscales: FSR'); Want = @('1. XeSS was chosen, but its file was not there: FSR upscaled in its place.*Get-Intel-XeSS.cmd*') }
            @{ Name = 'missing NVIDIA files, slow processor'; Rows = @('# launcher: Missing NVIDIA files: running without DLSS and frame generation.'); Fps = '24.0'; Busy = 60; Want = @("1. NVIDIA's DLSS files were missing*without DLSS and without frame generation.*Your processor and memory hold the game up more*at 24 rendered*Get NVIDIA DLSS*Get-NVIDIA-DLSS.cmd*") }
            @{ Name = 'missing NVIDIA files, and why'; Rows = @('# launcher: Missing NVIDIA files: running without DLSS and frame generation. The last fetch failed: net NameResolutionFailure'); Want = @("1. NVIDIA's DLSS files were missing*github.com could not be reached (NameResolutionFailure)*Get-NVIDIA-DLSS.cmd*") }
            @{ Name = 'an empty folder named for NVIDIA files'; Rows = @('# launcher: Missing NVIDIA files: running without DLSS and frame generation. The folder named for them has none.'); Want = @("1. NVIDIA's DLSS files were missing*folder named for them*Take the line VICTORY_STREAMLINE_DIR or XIAOHU_DLSS_PATH out*") }
            @{ Name = 'missing NVIDIA files, with card reset'; Rows = @('# launcher: Missing NVIDIA files: running without DLSS and frame generation.', $nwRemoved); Want = @("1. NVIDIA's DLSS files were missing*Get-NVIDIA-DLSS.cmd*", '2. The graphics card stopped answering or was reset.*') }
            @{ Name = 'missing NVIDIA files, DLSS ran anyway'; Rows = @('# launcher: Missing NVIDIA files: running without DLSS and frame generation.', (& $nwRow 3 'INFO xiaohu_gpu::dlss: render=1280x720 output=2560x1440 perf_quality=Performance preset=M flags=0x1 DLSS: feature made')); Want = @() }
            @{ Name = 'nearly full'; Rows = @(& $nwRow 100 'WARN xiaohu_gpu::shadow: Low Windows commit headroom: only 1.4 GiB left'); Want = @('1. RAM and page file together were nearly full.*page file*') }
            @{ Name = 'a small card'; Rows = @($nwRescue); Want = @("1. The graphics card's memory was too small*3 times*smaller output size*"); Numbers = @('  streaming rescue: 2 at its stop, 1 in a wait, budget up to 2884 MB') }
            @{ Name = 'a full card'; Rows = @(& $nwBudget 11800 11242); Want = @("1. The graphics card's memory was full (up to 11.5 GB used, down to 11.0 GB allowed by Windows).*smaller output size*") }
            @{ Name = 'a card others use'; Rows = @(& $nwBudget 8000 7500); Want = @("1. The graphics card's memory was full*when other programs use the card too. Close other programs*") }
            @{ Name = 'a framed window'; Rows = @(& $nwScreen 20 'your window is drawn by Windows (composed): less smooth, because it does not fill the screen (1904x1041 of 3440x1440). What helps: Alt+Enter, or Window mode = Full screen in the F1 menu' 390); Want = @('1. Windows draws your game window*does not fill the screen*Press Alt+Enter*')
                Numbers = @('  screen: composed: window 590 s; 1904x1041 of 3440x1440; presents waited 390 of 400') }
            @{ Name = 'a framed window for a moment'; Rows = @((& $nwScreen 20 'your window is drawn by Windows (composed): less smooth, because it does not fill the screen (1904x1041 of 3440x1440). What helps: Alt+Enter'), (& $nwScreen 60 $nwDirect)); Want = @() }
            @{ Name = 'a window in front'; Rows = @(& $nwScreen 20 'your window may be drawn by Windows (composed): less smooth, because 2 other window(s) stand in front of it, an overlay or another program. What helps: closing overlays or moving the other window away' 390); Want = @('1. Windows may be drawing your game window*Close overlays*') }
            @{ Name = 'a window in front that costs nothing'; Rows = @(& $nwScreen 20 'your window may be drawn by Windows (composed): less smooth, because 2 other window(s) stand in front of it, an overlay or another program. What helps: closing overlays'); Want = @() }
            @{ Name = 'a screen on other graphics'; Rows = @((& $nwRow 1 'INFO xiaohu_gpu::device: the screen does not hang on the card the game renders with: Windows copies every shown picture, generated ones too, to the other graphics screen_on="Jane Example Graphics"')
                    (& $nwScreen 20 'your window may be drawn by Windows (composed): less smooth, because this screen hangs on another graphics chip than the one the game runs on. What helps: a socket that belongs to the graphics card' 390)); Want = @('1. Your screen is connected to other graphics*Plug the screen into the graphics card*') }
            @{ Name = 'few lanes'; Rows = @(); Link = @{ Lanes = 4; MaxLanes = 16; MaxGen = 4 }; Want = @('1. The graphics card has only 4 lanes*slot nearest the processor*'); Numbers = @('  card link: x4 of x16, generation 4 at best') }
            @{ Name = 'enough lanes'; Rows = @(); Link = @{ Lanes = 8; MaxLanes = 16; MaxGen = 4 }; Want = @() }
            @{ Name = 'sound, a full processor'; Rows = @(& $nwDry 9 'all processors were taken'); Want = @('1. The sound had 9 short gaps*Your processor was full then. Close other programs*') }
            @{ Name = 'sound, unknown'; Rows = @(& $nwDry 9 'the device did not ask for sound, or the title''s sound thread waited'); Want = @('1. The sound had 9 short gaps*send us this report*') }
            @{ Name = 'sounds cut by a late decoder'; Rows = @(& $nwRow 330 'INFO xiaohu_hle::modules::wasapi: audio: the XMA decoder came too late and single sounds had a hole (the longest is given; XIAOHU_XMA_PRIORITY=2 puts it before other work) cut=12 longest_ms=45 pc_busy_percent=60'); Want = @('1. Single sounds had 12 short holes*XIAOHU_XMA_PRIORITY=2*')
                Numbers = @('  sound: dry 0x 0 ms, longest 0; decoder late 0x, cut 12x, PC busy 60%') }
            @{ Name = 'a mixer that comes round late'; Rows = @(& $nwRow 330 'INFO xiaohu_hle::modules::apu: audio: the title''s mixer came round late, over 16 ms after the round before (the longest round with our Opus decoding in it, and our share of all rounds) late=7 rounds=5600 longest_ms=24 our_decoding_ms=11 our_decoding_percent=31'); Want = @()
                Numbers = @('  sound mixer: round late 7x, longest 24 ms, 11 ms of it our decoding') }
            @{ Name = 'sounds that only began late'; Rows = @((& $nwRow 330 'INFO xiaohu_hle::modules::wasapi: audio: single sounds began late, as the XMA decoder had other work or no processor (nothing was cut, unless one goes on from another) began_late=12 longest_ms=45 pc_busy_percent=60')
                    (& $nwRow 331 'INFO xiaohu_hle::modules::wasapi: audio: the XMA decoder came late to emptied voices (single sounds may have been cut; XIAOHU_XMA_PRIORITY=2 puts it before other work) late=12 longest_ms=45 pc_busy_percent=60')); Want = @() }
            @{ Name = 'a drive that refuses a read'; Rows = @(& $nwRow 330 'WARN xiaohu_hle::modules::files: ReadFile: Windows refused a read of a file, and the game asks for the same piece again (times: in a row) times=16 error=23 len=65536 name="Jane Example.rpf"'); Want = @('1. The drive refuses to serve a game file*16 times in a row*error 23*Check the drive*')
                Numbers = @('  file reads: refused 16x in a row, error 23') }
            @{ Name = 'a file the virus scanner holds'; Rows = @(& $nwRow 330 'WARN xiaohu_hle::modules::files: ReadFile: Windows refused a read of a file, and the game asks for the same piece again (times: in a row) times=2 error=225 len=65536 name="Jane Example.rpf"'); Want = @('1. The drive refuses to serve a game file*error 225*virus scanner*') }
            @{ Name = 'a read refused once'; Rows = @(& $nwRow 330 'WARN xiaohu_hle::modules::files: ReadFile: Windows refused a read of a file, and the game asks for the same piece again (times: in a row) times=1 error=23 len=65536 name="Jane Example.rpf"'); Want = @() }
            @{ Name = 'a hard disk'; Rows = @(& $nwLoad 'hard disk' 85); Want = @('1. The game lies on a hard disk*Move the game to an SSD.') }
            @{ Name = 'lamps that flash'; Rows = @(& $nwLights '412 times gone for one to 3 frames and back (the most from 200 to 12)'); Want = @('1. Lamps may have flickered: 412 times*send us this report*'); Numbers = @('  lights: 12 to 240; gone and back 412x, most in a line 412 (from 200 to 12)') }
            @{ Name = 'lamps, three flashes'; Rows = @(& $nwLights '3 times gone for one to 3 frames and back (the most from 200 to 12)'); Want = @() }
            @{ Name = 'no room for views'; Rows = @(& $nwRow 300 'WARN xiaohu_gpu::descriptor::host: dynamic descriptor slots: no free run, what asked for it is not made n=8 failures=64'); Want = @('1. Things may have been missing in the picture*send us this report*'); Numbers = @('  views: no free slot 64x') }
            # Everything at once: five at most, the worst first, one line for all that closing programs cures.
            @{ Name = 'all together'; Rt = 'yes'; Fps = '24.0'; Link = @{ Lanes = 4; MaxLanes = 16; MaxGen = 4 }; Rows = @($nwRescue, $nwPaid, (& $nwLong @(0, 0, 14, 1) @(4.0, 12.0, 8.7, 1.3)), (& $nwDry 9 'all processors were taken'), (& $nwLoad 'hard disk' 85), (& $nwBudget 8000 7500)
                    (& $nwScreen 20 'your window is drawn by Windows (composed): less smooth, because it does not fill the screen (1904x1041 of 3440x1440). What helps: Alt+Enter')) + $nwLowRam
                Want = @('1. Windows refused the game memory*', "2. The graphics card's memory was too small*fully busy*Turn ray tracing off*", '3. The PC was short of free memory*Your processor was full in 14 of 15*memory was full*9 short gaps*Close other programs*', '4. The game lies on a hard disk*', '5. Windows draws your game window*') }
        )
        $nwBad = 0
        foreach ($c in $nwCases) {
            $rows = @($c.Rows | ForEach-Object { $_ })
            $fps = if ($c.Fps) { $c.Fps } else { '62.0' }; $busy = if ($c.Busy) { $c.Busy } else { 100 }; $rt = if ($c.Rt) { $c.Rt } else { 'no' }
            $run = Read-RunLog (& $nwWrite ($c.Name -replace '\W', '-') $rows '3.4.8' $fps $busy $rt)
            if ($c.RamMB) { $run.LogRamMB = $c.RamMB }
            if ($c.CardMB) { $run.LogCardMB = $c.CardMB }
            $got = @(Format-PlayerFindings (Get-PlayerFindings $run 0 $null $false $c.Link ([bool]$c.Bar)) | Select-Object -Skip 1)
            $right = $got.Count -eq @($c.Want).Count
            if ($c.Causes) { foreach ($cause in $c.Causes) { if (((@(Get-PlayerFindings $run 0 $null) | ForEach-Object { $_.Cause }) -join ' ') -notmatch "(^| )$cause( |$)") { $nwBad++; Write-Host "what the log proves, $($c.Name): the cause '$cause' is not named" } } }
            for ($i = 0; $right -and $i -lt $got.Count; $i++) { if ($got[$i] -notlike $c.Want[$i]) { $right = $false } }
            if (-not $right) { $nwBad++; Write-Host ("what the log proves, $($c.Name): " + $(if ($got.Count) { $got -join ' | ' } else { 'no finding' })) }
            $numbers = @(Format-NewsNumbers $run $c.Link)
            foreach ($n in @($c.Numbers | Where-Object { $_ })) { if ($numbers -notcontains $n) { $nwBad++; Write-Host ("numbers for us, $($c.Name): not found '$n' in " + ($numbers -join ' | ')) } }
            foreach ($line in ($got + $numbers)) {
                if ($line -match 'Jane|Example|[\\]|\w:/') { $nwBad++; Write-Host "what the log proves, $($c.Name): a name or a path came out: $line" }
            }
        }
        # In the report: right under its first line, the numbers below; a log of 3.4.7 reads as it always did.
        $nwRep = @(Get-ReportLines (& $nwWrite 'report-new' @(& $nwLong @(0, 0, 14, 1) @(4.0, 12.0, 8.7, 1.3))) '')
        if ($nwRep[1] -ne 'What we found (the most important first):' -or $nwRep[2] -notlike '1. *' -or $nwRep -notcontains 'Numbers for us:') { $nwBad++; Write-Host ('report of a new log: ' + (($nwRep | Select-Object -First 6) -join ' | ')) }
        $nwOld = @(Get-ReportLines (& $nwWrite 'report-old' @() '3.4.7' '24.0') '')
        if ($nwOld[1] -ne 'What we found (known causes, in plain words):' -or $nwOld[2] -notlike '- Graphics card at 100%:*' -or $nwOld -contains 'Numbers for us:') { $nwBad++; Write-Host ('report of an old log: ' + (($nwOld | Select-Object -First 6) -join ' | ')) }
        # What the launcher asks for: minutes with the world on the screen, and the causes as single words.
        $nwFacts = @(Write-RunFacts (& $nwWrite 'facts' @(& $nwLong @(0, 0, 14, 1) @(4.0, 12.0, 8.7, 1.3)))) -join ';'
        if ($nwFacts -notmatch '^minutes=\d+\.\d;causes=others$' -or @(Write-RunFacts '').Count) { $nwBad++; Write-Host "the facts for the launcher: $nwFacts" }
        # Other programs' DLLs in the game: those of the list, once each, and nothing else a line may hold.
        $nwHead = "INFO xiaohu_gpu::picturewatch: other programs' modules in the game's process:"
        $nwIn = @(Get-ReportLines (& $nwWrite 'report-guests' @(
                    (& $nwRow 5 "$nwHead RTSSHooks64.dll, dxgi.dll (not Windows' own); colours in bands can be theirs"),
                    (& $nwRow 70 "$nwHead DiscordHook64.dll, RTSSHooks64.dll, Jane Example.dll, C:\Jane\x.dll; loaded since the look before"))) '')
        $nwWant = "In game:   other programs' DLLs in the game's process: RTSSHooks64.dll, dxgi.dll (not Windows' own), DiscordHook64.dll"
        if ($nwIn -cnotcontains $nwWant -or ($nwIn -join ' ') -match 'Jane') { $nwBad++; Write-Host ('DLLs in the game: ' + (($nwIn | Where-Object { $_ -match 'In game|Jane' }) -join ' | ')) }
        $nwIn = @(Get-ReportLines (& $nwWrite 'report-no-guests' @(& $nwRow 5 "$nwHead none of the overlays and filters this program knows")) '')
        if ($nwIn -match '^In game:') { $nwBad++; Write-Host 'DLLs in the game: a line without any' }
        if ($nwBad) { $bad++; Write-Host "what the log proves: $nwBad wrong" } else { Write-Host "ok: what the log proves, for the player and for us ($($nwCases.Count) made-up logs; the healthy one brings no advice)" }
    }
    catch { $bad++; Write-Host "what-the-log-proves self-test failed: $($_.Exception.Message) at line $($_.InvocationInfo.ScriptLineNumber)" }
    finally {
        $script:ShaderBuildDirOverride = $svNwSb
        try { Remove-Item -LiteralPath $nwTmp -Recurse -Force -ErrorAction SilentlyContinue } catch { }
    }

    # Guard: no user-visible string in scripts\*.ps1 or root *.cmd may carry a hard-coded v3.<digit> version.
    try {
        $lcPath = Join-Path $PSScriptRoot 'launch-checks.ps1'
        if (Test-Path -LiteralPath $lcPath -PathType Leaf) {
            . $lcPath
            $verHits = @(Find-HardcodedScriptVersions $repo)
            if ($verHits.Count -gt 0) {
                $bad++
                Write-Host "hard-coded v3.<digit> version strings found in scripts ($($verHits.Count)):"
                foreach ($h in $verHits) { Write-Host "  $h" }
            } else {
                Write-Host 'ok: no hard-coded v3.<digit> strings in scripts or root .cmd files'
            }
        } else {
            Write-Host 'note: launch-checks.ps1 absent in this tree; skipped hard-coded version guard'
        }
    }
    catch { $bad++; Write-Host "hard-coded version guard failed: $($_.Exception.Message)" }

    $realStampsAfter = Get-RealProfileWatchStamps $repo
    $stampDiffs = Compare-RealProfileWatchStamps $realStampsBefore $realStampsAfter
    if ($stampDiffs.Count -gt 0) {
        $bad++
        Write-Host ("FAIL: real profile/settings files modified during self-test: " + ($stampDiffs -join '; '))
    } else {
        Write-Host 'ok: real profile and repo settings files untouched during self-test'
    }

    if ($bad) { Write-Host "self-test: $bad FAILED"; exit 1 }
    Write-Host "self-test: ok ($($cases.Count) privacy + $($script:NewSelfTestPassed) report-more + existing suite passed)"
    exit 0
}

if ($MyInvocation.InvocationName -eq '.') { return }
if ($SelfTest) { Invoke-SelfTest }
if ($Facts) { try { Write-RunFacts $Log } catch { }; exit 0 }
try { $null = Invoke-Report } catch { Write-Host 'The report could not be made.' }
exit 0
