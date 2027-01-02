# Test of scripts\textures-ahead.ps1 against CONTRACT-X1.md using a made-up stub program.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\textures-ahead.ps1 [-Work <folder>]
#   pwsh -NoProfile -File scripts\tests\textures-ahead.ps1 [-Work <folder>]
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$scripts = Join-Path $repo 'scripts'
$txFile = Join-Path $scripts 'textures-ahead.ps1'
$bad = 0
function Say($Good, [string]$What) {
    if ($Good) { Write-Host "ok: $What" }
    else { Write-Host "FAIL: $What"; $script:bad++ }
}

# 1. Syntax + ASCII-only check
$errs = $null
[void][Management.Automation.Language.Parser]::ParseFile($txFile, [ref]$null, [ref]$errs)
Say (-not $errs.Count) 'scripts\textures-ahead.ps1 parses cleanly'
$nonAscii = [IO.File]::ReadAllBytes($txFile) | Where-Object { $_ -gt 127 } | Select-Object -First 1
Say ($null -eq $nonAscii) 'scripts\textures-ahead.ps1 is ASCII only'

. $txFile
# (What a release recommends and whom it asks is one line each there. The tests below say what they expect for "everything" and "all"; the other words are tried by name.)
Say ($script:TexturesAheadRecommend -in @('everything', '30', '20', '10', 'none') -and $script:TexturesAheadAskFor -in @('all', 'weak', 'none')) "the release's two lines hold words that are known ($script:TexturesAheadRecommend, $script:TexturesAheadAskFor)"
$script:TexturesAheadRecommend = 'everything'
$script:TexturesAheadAskFor = 'all'

# 2. CLI argument formatting (CONTRACT-X1.md)
$gExe = 'D:\My Games\Test "One"\game_scarlett_master.exe'
$aRec = Get-TexturesAheadArguments -GameExe $gExe -Action 'prepare' -Mode 'recommended' -SizeGB 30
Say ($aRec -ceq 'textures-ahead "D:\My Games\Test \"One\"\game_scarlett_master.exe" --gb 30') "recommended CLI args ($aRec)"
$aAll = Get-TexturesAheadArguments -GameExe $gExe -Action 'prepare' -Mode 'everything'
Say ($aAll -ceq 'textures-ahead "D:\My Games\Test \"One\"\game_scarlett_master.exe" --everything') "everything CLI args ($aAll)"
$aSt = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'state' -Mode 'everything' -WithChoice
Say ($aSt -ceq 'textures-ahead C:\g\game_scarlett_master.exe --state --everything') "state --everything CLI args ($aSt)"
$aDel = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'delete'
Say ($aDel -ceq 'textures-ahead C:\g\game_scarlett_master.exe --delete') "delete CLI args ($aDel)"
$aChk = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'check'
Say ($aChk -ceq 'textures-ahead C:\g\game_scarlett_master.exe --check') "check CLI args ($aChk)"

# 3. JSON line parsing (all CONTRACT-X1.md message kinds + non-JSON log lines + extra unknown fields)
Say ($null -eq (ConvertFrom-TexturesAheadLine '2026-12-30 INFO plain log line')) 'non-JSON log lines are ignored'
Say ($null -eq (ConvertFrom-TexturesAheadLine '   ')) 'blank lines are ignored'
$mState = ConvertFrom-TexturesAheadLine '{"ahead":"state","state":"part","bytes":8589934592,"pieces":56123,"planned":21474836480,"free":301234567890,"needs":12884901888,"fits":true,"drive":"ssd","folder":"C:\\cache\\textures-ahead","extra_future_field":42}'
Say ($mState.Ahead -eq 'state' -and $mState.State -eq 'part' -and $mState.Pieces -eq 56123 -and $mState.Fits -and $mState.Drive -eq 'ssd' -and $mState.Folder -eq 'C:\cache\textures-ahead') 'state line parsed with unknown field ignored'
# After an update of the game: state, changed, bytes, good, needs (GB) -> the line, or none
$updWrong = @(foreach ($uc in @(
            @('part', 'true', 30, 28, 2, 'After an update of the game 28.0 of 30.0 GB are still good. Renew makes only what is missing (2.0 GB)./93'),
            @('old', 'true', 30, 12, 30, 'After an update of the game only 12.0 of 30.0 GB are still good. That is too little to go on with, so Renew makes all of it anew./40'),
            @('ready', 'true', 30, 30, 0, ''),          # all that is wanted is there all the same
            @('part', 'false', 30, 0, 2, ''),           # no update: as ever
            @('none', 'true', 0, 0, 30, ''),
            @('part', '', 30, 0, 2, ''))) {             # a program that does not say it yet
        $extra = if ($uc[1]) { ",`"changed`":$($uc[1]),`"good`":$([int64]$uc[3] * 1GB)" } else { '' }
        $got = Get-TexturesAheadUpdate (ConvertFrom-TexturesAheadLine "{`"ahead`":`"state`",`"state`":`"$($uc[0])`",`"bytes`":$([int64]$uc[2] * 1GB),`"needs`":$([int64]$uc[4] * 1GB)$extra}") 'en'
        $say = if ($got) { "$($got.Text)/$($got.Percent)" } else { '' }
        if ($say -cne $uc[5]) { "$($uc[0..4] -join ',') gave $say" }
    })
Say (-not $updWrong.Count) "after an update of the game the card says how much is still good$(if ($updWrong.Count) { ": $($updWrong -join '; ')" })"
$mLook = ConvertFrom-TexturesAheadLine '{"ahead":"looking","done":23,"of":46}'
Say ($mLook.Ahead -eq 'looking' -and $mLook.Percent -eq 50) 'looking line parsed (50%)'
$mStep = ConvertFrom-TexturesAheadLine '{"ahead":"step","bytes":10737418240,"planned":21474836480,"pieces":70000,"pace":612000000,"seconds":22,"free":293111111111}'
Say ($mStep.Ahead -eq 'step' -and $mStep.Percent -eq 50 -and $mStep.Seconds -eq 22 -and $mStep.Pace -eq 612000000) 'step line parsed'
$mHelpGood = ConvertFrom-TexturesAheadLine '{"ahead":"helps","today_us":870,"prepared_us":240,"pieces":200}'
$mHelpBad = ConvertFrom-TexturesAheadLine '{"ahead":"helps","today_us":870,"prepared_us":750,"pieces":200}'
Say ($mHelpGood.HelpsClearly -and -not $mHelpBad.HelpsClearly) 'helps threshold (<80% helps, >=80% warns honestly)'
$mChecked = ConvertFrom-TexturesAheadLine '{"ahead":"checked","pieces":1380,"wrong":0}'
Say ($mChecked.Ahead -eq 'checked' -and $mChecked.Pieces -eq 1380 -and $mChecked.Wrong -eq 0) 'checked line parsed'
$mStop = ConvertFrom-TexturesAheadLine '{"ahead":"stopped","why":"room"}'
Say ($mStop.Ahead -eq 'stopped' -and $mStop.Why -eq 'room') 'stopped line parsed'
$mDone = ConvertFrom-TexturesAheadLine '{"ahead":"done","bytes":21474800000,"pieces":148211,"seconds":71}'
Say ($mDone.Ahead -eq 'done' -and $mDone.Pieces -eq 148211 -and $mDone.Seconds -eq 71) 'done line parsed'
$mFail = ConvertFrom-TexturesAheadLine '{"ahead":"failed","why":"disk error"}'
Say ($mFail.Ahead -eq 'failed' -and $mFail.Why -eq 'disk error') 'failed line parsed'
Say ((Format-TexturesAheadFailure 'another preparation is under way, or the game runs' 'en') -match 'already running|game is open') 'busy failure maps to plain localized text'
Say ((Format-TexturesAheadFailure 'this is a hard disk: too slow' 'en') -match 'hard disk') 'hard disk failure maps to plain localized text'
Say ((Format-TexturesAheadFailure 'Access is denied' 'en') -match 'permissions|antivirus') 'access denied failure maps to plain localized text'
Say ((Format-TexturesAheadFailure 'no packed texture can be read' 'en') -match 'texture files') 'missing pools failure maps to plain localized text'

# 4. Smart drive-based default choice, >100 GB confirm, HDD refusal, 20 GB headroom, game-running guard
$dBig = Resolve-TexturesAheadDefaultChoice -FreeBytes ([int64]170 * 1GB) -Drive 'ssd'
$dMid30 = Resolve-TexturesAheadDefaultChoice -FreeBytes ([int64]60 * 1GB) -Drive 'ssd'
$dMid20 = Resolve-TexturesAheadDefaultChoice -FreeBytes ([int64]45 * 1GB) -Drive 'ssd'
$dLow10 = Resolve-TexturesAheadDefaultChoice -FreeBytes ([int64]32 * 1GB) -Drive 'ssd'
$dHdd = Resolve-TexturesAheadDefaultChoice -FreeBytes ([int64]500 * 1GB) -Drive 'disk'
Say ($dBig.Offered -and $dBig.Mode -eq 'everything' -and $dBig.EverythingRecommended) 'SSD with >=170 GB free pre-selects Everything (recommended)'
Say ($dMid30.Mode -eq 'recommended' -and $dMid30.SizeGB -eq 30 -and $dMid20.SizeGB -eq 20 -and $dLow10.SizeGB -eq 10) 'SSD with <170 GB free pre-selects 30 / 20 / 10 GB by room left'
Say (-not $dHdd.Offered) 'HDD is never offered'
Say ((Test-TexturesAheadNeedsConfirm 'everything' ([int64]139 * 1GB)) -and -not (Test-TexturesAheadNeedsConfirm 'recommended' ([int64]30 * 1GB))) 'asks once more before taking more than 100 GB'
Say ((Get-TexturesAheadActionKind 'ready' ([int64]2 * 1GB)) -eq 'renew' -and (Get-TexturesAheadActionKind 'ready' 0) -eq 'done' -and (Get-TexturesAheadActionKind 'part' 100) -eq 'continue' -and (Get-TexturesAheadActionKind 'none' 0) -eq 'start') 'ready with needs>0 offers Renew, ready with needs=0 shows Done'

$hddLocal = @{ Folder = 'D:\cache\textures-ahead'; DriveRoot = 'D:\'; Bytes = [int64]0; Free = [int64]500 * 1GB; Drive = 'disk'; HasData = $false }
$gHddRec = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 10 -GameDir 'D:\game' -GameRunning $false -ExePath 'D:\bin\xiaohu-native.exe' -LocalInfo $hddLocal
$gHddAll = Test-TexturesAheadCanStart -Mode 'everything' -GameDir 'D:\game' -GameRunning $false -ExePath 'D:\bin\xiaohu-native.exe' -LocalInfo $hddLocal
Say (-not $gHddRec.Ok -and $gHddRec.Why -eq 'hdd' -and -not $gHddAll.Ok -and $gHddAll.Why -eq 'hdd') 'HDD refused for both Recommended and Everything'

$tightLocal = @{ Folder = 'D:\cache\textures-ahead'; DriveRoot = 'D:\'; Bytes = [int64]0; Free = [int64]39 * 1GB; Drive = 'ssd'; HasData = $false }
$gSpaceNo = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 20 -GameDir 'D:\game' -GameRunning $false -ExePath 'D:\bin\xiaohu-native.exe' -LocalInfo $tightLocal
$okLocal = @{ Folder = 'D:\cache\textures-ahead'; DriveRoot = 'D:\'; Bytes = [int64]0; Free = [int64]40 * 1GB; Drive = 'ssd'; HasData = $false }
$gSpaceOk = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 20 -GameDir 'D:\game' -GameRunning $false -ExePath 'D:\bin\xiaohu-native.exe' -LocalInfo $okLocal
Say (-not $gSpaceNo.Ok -and $gSpaceNo.Why -eq 'no_space' -and $gSpaceOk.Ok) '20 GB free headroom enforced (39 GB refused for 20 GB, 40 GB allowed)'

$gRun = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 20 -GameDir 'D:\game' -GameRunning $true -ExePath 'D:\bin\xiaohu-native.exe' -LocalInfo $okLocal
Say (-not $gRun.Ok -and $gRun.Why -eq 'game_running') 'refused while game is running'

# 4b. Master release switch ($script:TexturesAheadOffered: default $true, or $false to hide tile & leave env unset while keeping Delete reachable)
Say ([bool]$script:TexturesAheadOffered) 'release switch defaults to offered ($true)'
$vOnEmpty = Get-TexturesAheadTileVisibility -Offered $true -HasData $false -IsRunning $false
$vOffEmpty = Get-TexturesAheadTileVisibility -Offered $false -HasData $false -IsRunning $false
$vOffHasData = Get-TexturesAheadTileVisibility -Offered $false -HasData $true -IsRunning $false
Say ($vOnEmpty.ShowCard -and -not $vOnEmpty.DeleteOnly -and $vOnEmpty.ShowStart -and $vOnEmpty.ShowDelete) 'switch ON: full tile is shown'
Say (-not $vOffEmpty.ShowCard -and $vOffEmpty.DeleteOnly -and -not $vOffEmpty.ShowStart -and -not $vOffEmpty.ShowDelete) 'switch OFF without prepared data: tile is hidden'
Say ($vOffHasData.ShowCard -and $vOffHasData.DeleteOnly -and -not $vOffHasData.ShowStart -and $vOffHasData.ShowDelete) 'switch OFF with prepared data: Delete stays reachable while Start is hidden'
$savedOffered = $script:TexturesAheadOffered
try {
    $script:TexturesAheadOffered = $false
    $gOff = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 20 -GameDir 'D:\game' -GameRunning $false -ExePath 'D:\bin\xiaohu-native.exe' -LocalInfo $okLocal
    Say (-not $gOff.Ok -and $gOff.Why -eq 'disabled') 'switch OFF: Test-TexturesAheadCanStart refuses starting'
} finally {
    $script:TexturesAheadOffered = $savedOffered
}

# 5. Made-up stub program emitting CONTRACT-X1.md JSON lines (works on PS 5.1 and PS 7)
if (-not $Work) { $Work = [IO.Path]::GetTempPath() }
$root = Join-Path $Work ("tx-ahead-test-" + $PID + "-" + [guid]::NewGuid().ToString('N').Substring(0, 6))
[void][IO.Directory]::CreateDirectory($root)
try {
    $storeDir = Join-Path $root 'cache\textures-ahead'
    $gameDir = Join-Path $root 'game'
    $settingsDir = Join-Path $root 'settings'
    [void][IO.Directory]::CreateDirectory($storeDir)
    [void][IO.Directory]::CreateDirectory($gameDir)
    [void][IO.Directory]::CreateDirectory($settingsDir)
    $gameExe = Join-Path $gameDir 'game_scarlett_master.exe'
    [IO.File]::WriteAllText($gameExe, 'stub')
    $stubScript = Join-Path $root 'stub-textures-ahead.ps1'
    $stateMarker = Join-Path $storeDir 'stub.state'
    $callLog = Join-Path $root 'calls.log'

    $stubCode = @'
param()
$a = @($args)
$store = $env:TX_TEST_STORE
$marker = Join-Path $store 'stub.state'
$log = $env:TX_TEST_LOG
Add-Content -LiteralPath $log -Value ($a -join ' ')
$folderJson = $store.Replace('\', '\\')
$stWord = if ([IO.File]::Exists($marker)) { ([IO.File]::ReadAllText($marker)).Trim() } else { 'none' }
$bytes = switch ($stWord) { 'part' { 8589934592 } 'ready' { 21474836480 } 'old' { 5000000000 } default { 0 } }

if ($a -contains '--state') {
    $planned = if ($a -contains '--everything') { 149250113536 } else { 21474836480 }
    $needs = [Math]::Max([int64]0, $planned - $bytes)
    Write-Output "{`"ahead`":`"state`",`"state`":`"$stWord`",`"bytes`":$bytes,`"pieces`":1000,`"planned`":$planned,`"free`":300000000000,`"needs`":$needs,`"fits`":true,`"drive`":`"ssd`",`"folder`":`"$folderJson`"}"
    exit 0
}
if ($a -contains '--check') {
    Write-Output '{"ahead":"checked","pieces":1380,"wrong":0}'
    exit 0
}
if ($a -contains '--delete') {
    if ([IO.File]::Exists($marker)) { [IO.File]::Delete($marker) }
    Write-Output '{"ahead":"done","bytes":0,"pieces":0,"seconds":1}'
    exit 0
}

# Prepare run: emit plain log line, looking, step, then either wait for stop file (first run) or finish (resume / everything).
Write-Output 'INFO starting fake textures-ahead'
Write-Output "{`"ahead`":`"state`",`"state`":`"$stWord`",`"bytes`":$bytes,`"pieces`":0,`"planned`":21474836480,`"free`":300000000000,`"needs`":21474836480,`"fits`":true,`"drive`":`"ssd`",`"folder`":`"$folderJson`"}"
Write-Output '{"ahead":"looking","done":23,"of":46}'
if ($a -contains '--everything') {
    Write-Output '{"ahead":"step","bytes":149250113536,"planned":149250113536,"pieces":352461,"pace":500000000,"seconds":1,"free":150000000000}'
    Write-Output '{"ahead":"helps","today_us":600,"prepared_us":540,"pieces":200}'
    [IO.File]::WriteAllText($marker, 'ready')
    Write-Output '{"ahead":"done","bytes":149250113536,"pieces":352461,"seconds":12}'
    exit 0
}
if ($stWord -eq 'none') {
    Write-Output '{"ahead":"step","bytes":8589934592,"planned":21474836480,"pieces":56123,"pace":612000000,"seconds":22,"free":291000000000}'
    [IO.File]::WriteAllText($marker, 'part')
    $stopFile = Join-Path $store 'stop'
    for ($i = 0; $i -lt 120; $i++) {
        if ([IO.File]::Exists($stopFile)) {
            Write-Output '{"ahead":"stopped","why":"asked"}'
            exit 3
        }
        Start-Sleep -Milliseconds 50
    }
    Write-Output '{"ahead":"failed","why":"stop file never arrived"}'
    exit 1
} else {
    Write-Output '{"ahead":"step","bytes":21474836480,"planned":21474836480,"pieces":148211,"pace":620000000,"seconds":1,"free":279000000000}'
    Write-Output '{"ahead":"helps","today_us":870,"prepared_us":240,"pieces":200}'
    [IO.File]::WriteAllText($marker, 'ready')
    Write-Output '{"ahead":"done","bytes":21474836480,"pieces":148211,"seconds":35}'
    exit 0
}
'@
    [IO.File]::WriteAllText($stubScript, $stubCode, (New-Object Text.UTF8Encoding($false)))
    $shellExe = (Get-Process -Id $PID).Path
    $prefix = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $stubScript)
    $env:TX_TEST_STORE = $storeDir
    $env:TX_TEST_LOG = $callLog
    try {
        # State before anything is prepared
        $st0 = Invoke-TexturesAheadCommand -ExePath $shellExe -GameExe $gameExe -Action 'state' -Mode 'recommended' -SizeGB 20 -WithChoice -PrefixArgs $prefix
        Say ($st0.Ok -and $st0.Last.Ahead -eq 'state' -and $st0.Last.State -eq 'none' -and $st0.Last.Drive -eq 'ssd') 'stub --state reports none on ssd'

        # Start job, observe looking + step, then stop via empty stop file (exit 3)
        $job1 = Start-TexturesAheadJob -ExePath $shellExe -GameExe $gameExe -Mode 'recommended' -SizeGB 20 -Folder $storeDir -PrefixArgs $prefix
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        while (-not $job1.Exited -and $null -eq $job1.LastStep -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 50
            [void](Step-TexturesAheadJob $job1)
        }
        Say ($null -ne $job1.LastLooking -and $null -ne $job1.LastStep -and $job1.LastStep.Pieces -eq 56123) 'live streaming JSON lines read while running'
        [void](Request-TexturesAheadStop $job1)
        $deadline = [DateTime]::UtcNow.AddSeconds(10)
        while (-not $job1.Exited -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 50
            [void](Step-TexturesAheadJob $job1)
        }
        Say ($job1.Exited -and $job1.ExitCode -eq 3 -and $job1.LastStopped.Why -eq 'asked' -and -not [IO.File]::Exists((Join-Path $storeDir 'stop'))) 'stop file stops stub cleanly (exit 3, stop file cleaned)'

        # Resume job -> reaches done + helps (clearly helpful)
        $job2 = Start-TexturesAheadJob -ExePath $shellExe -GameExe $gameExe -Mode 'recommended' -SizeGB 20 -Folder $storeDir -PrefixArgs $prefix
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        while (-not $job2.Exited -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 50
            [void](Step-TexturesAheadJob $job2)
        }
        Say ($job2.Exited -and $job2.ExitCode -eq 0 -and $job2.LastDone.Pieces -eq 148211 -and $job2.LastHelps.HelpsClearly) 'resume finishes cleanly with exit 0 and helps measurement'

        # Everything mode -> passes --everything and detects unhelpful helps (>=80%)
        $job3 = Start-TexturesAheadJob -ExePath $shellExe -GameExe $gameExe -Mode 'everything' -Folder $storeDir -PrefixArgs $prefix
        $deadline = [DateTime]::UtcNow.AddSeconds(15)
        while (-not $job3.Exited -and [DateTime]::UtcNow -lt $deadline) {
            Start-Sleep -Milliseconds 50
            [void](Step-TexturesAheadJob $job3)
        }
        Say ($job3.Exited -and $job3.ExitCode -eq 0 -and $job3.LastDone.Pieces -eq 352461 -and (-not $job3.LastHelps.HelpsClearly)) 'everything mode finishes and flags unhelpful drive measurement'

        # --check verification
        $chk = Invoke-TexturesAheadCommand -ExePath $shellExe -GameExe $gameExe -Action 'check' -PrefixArgs $prefix
        Say ($chk.Ok -and $chk.Last.Ahead -eq 'checked' -and $chk.Last.Wrong -eq 0) '--check returns checked line'

        # Opt-in env gate: Read-LauncherIni stub for Test-TexturesAheadRunEnabled
        function Read-LauncherIni([string]$Dir) {
            $h = @{}
            $p = Join-Path $Dir 'launcher.ini'
            if ([IO.File]::Exists($p)) {
                foreach ($l in [IO.File]::ReadAllLines($p)) {
                    if ($l -match '^([^=]+)=(.*)$') { $h[$Matches[1].Trim()] = $Matches[2].Trim() }
                }
            }
            return $h
        }
        $callsBeforeOff = ([IO.File]::ReadAllLines($callLog)).Count
        $enOff = Test-TexturesAheadRunEnabled -SettingsDir $settingsDir -Exe $shellExe -GameDir $gameDir -PrefixArgs $prefix
        $callsAfterOff = ([IO.File]::ReadAllLines($callLog)).Count
        Say (-not $enOff -and $callsAfterOff -eq $callsBeforeOff) 'when switch is off, Test-TexturesAheadRunEnabled returns false without spawning helper'

        [IO.File]::WriteAllText((Join-Path $settingsDir 'launcher.ini'), "textures_ahead_on=1`n")
        $enOn = Test-TexturesAheadRunEnabled -SettingsDir $settingsDir -Exe $shellExe -GameDir $gameDir -PrefixArgs $prefix
        Say $enOn 'when switch is on and --state is ready, XIAOHU_NATIVE_TEXTURES_AHEAD=1 is enabled'

        # Release switch OFF: leaves XIAOHU_NATIVE_TEXTURES_AHEAD unset even when opted in & ready, without spawning helper
        $callsBeforeKill = ([IO.File]::ReadAllLines($callLog)).Count
        $savedOffered2 = $script:TexturesAheadOffered
        try {
            $script:TexturesAheadOffered = $false
            $enKilled = Test-TexturesAheadRunEnabled -SettingsDir $settingsDir -Exe $shellExe -GameDir $gameDir -PrefixArgs $prefix
        } finally {
            $script:TexturesAheadOffered = $savedOffered2
        }
        $callsAfterKill = ([IO.File]::ReadAllLines($callLog)).Count
        Say (-not $enKilled -and $callsAfterKill -eq $callsBeforeKill) 'when release switch is OFF, XIAOHU_NATIVE_TEXTURES_AHEAD stays unset without spawning helper'

        [IO.File]::WriteAllText($stateMarker, 'old')
        $enOld = Test-TexturesAheadRunEnabled -SettingsDir $settingsDir -Exe $shellExe -GameDir $gameDir -PrefixArgs $prefix
        Say (-not $enOld) 'when --state is old, XIAOHU_NATIVE_TEXTURES_AHEAD=1 is NOT enabled'

        # --delete still works even when the release switch is OFF
        $savedOffered3 = $script:TexturesAheadOffered
        try {
            $script:TexturesAheadOffered = $false
            $del = Invoke-TexturesAheadCommand -ExePath $shellExe -GameExe $gameExe -Action 'delete' -PrefixArgs $prefix
        } finally {
            $script:TexturesAheadOffered = $savedOffered3
        }
        Say ($del.Ok -and $del.Last.Ahead -eq 'done' -and -not [IO.File]::Exists($stateMarker)) '--delete clears prepared store cleanly even when release switch is OFF'
    } finally {
        Remove-Item Env:TX_TEST_STORE -ErrorAction SilentlyContinue
        Remove-Item Env:TX_TEST_LOG -ErrorAction SilentlyContinue
    }
} finally {
    if ([IO.Directory]::Exists($root)) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}

# 6. All 11 launcher locales carry every launcher.tx.* key with matching {0}/{1} placeholders
$locDir = Join-Path $repo 'locales'
if ([IO.Directory]::Exists($locDir)) {
    $enObj = ([IO.File]::ReadAllText((Join-Path $locDir 'en.json'), [Text.Encoding]::UTF8)) | ConvertFrom-Json
    $enTx = @{}
    foreach ($p in $enObj.messages.PSObject.Properties) {
        if ($p.Name -like 'launcher.tx.*') { $enTx[$p.Name] = [string]$p.Value }
    }
    $wantKeys = @($script:TexturesAheadEnglish.Keys | ForEach-Object { "launcher.tx.$_" } | Sort-Object)
    $missingEn = @($wantKeys | Where-Object { -not $enTx.ContainsKey($_) })
    Say ($missingEn.Count -eq 0) "locales\en.json has all $($wantKeys.Count) launcher.tx.* keys$(if ($missingEn.Count) { ": missing $($missingEn -join ', ')" })"

    $marks = { param([string]$Text) (@([regex]::Matches($Text, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object -Unique)) -join '' }
    $badLocs = @()
    foreach ($f in @(Get-ChildItem -LiteralPath $locDir -Filter '*.json' | Sort-Object Name)) {
        $obj = ([IO.File]::ReadAllText($f.FullName, [Text.Encoding]::UTF8)) | ConvertFrom-Json
        $mine = @{}
        foreach ($p in $obj.messages.PSObject.Properties) {
            if ($p.Name -like 'launcher.tx.*') { $mine[$p.Name] = [string]$p.Value }
        }
        foreach ($k in $wantKeys) {
            if (-not $mine.ContainsKey($k) -or -not $mine[$k]) { $badLocs += "$($f.Name):missing:$k" }
            elseif ((& $marks $mine[$k]) -cne (& $marks $enTx[$k])) { $badLocs += "$($f.Name):marks:$k" }
        }
    }
    Say ($badLocs.Count -eq 0) "all 11 locales match launcher.tx.* keys and placeholders$(if ($badLocs.Count) { ": $(@($badLocs | Select-Object -First 8) -join ', ')" })"
}

# 6b. Slider tests (TX\14): every stop 10..135 GB + Everything, recommendations for 9/35/55/100/169/170/500 GB free,
# old launcher.ini values, broken values fallback, 10 GB / odd size / last stop <170 GB up to CLI args, shrink guard.
$allStops = Get-TexturesAheadSliderStops
Say ($allStops.Count -eq 27 -and $allStops[0].SizeGB -eq 10 -and $allStops[25].SizeGB -eq 135 -and $allStops[26].IsEverything) "slider has 27 stops (10..135 GB in 5 GB steps + Everything)"
$stopArgsOk = $true
foreach ($stItem in $allStops) {
    $cmdLine = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode $stItem.Mode -SizeGB $stItem.SizeGB
    $expect = if ($stItem.IsEverything) { 'textures-ahead C:\g\game_scarlett_master.exe --everything' } else { "textures-ahead C:\g\game_scarlett_master.exe --gb $($stItem.SizeGB)" }
    if ($cmdLine -cne $expect) { $stopArgsOk = $false; break }
}
Say $stopArgsOk 'every slider stop (0..26) produces the exact CLI argument'

# Recommendations for 9, 35, 55, 100, 169, 170, and 500 GB free on SSD
$rec9   = Resolve-TexturesAheadDefaultChoice -FreeBytes (9L * 1GB)   -Drive 'ssd'
$rec35  = Resolve-TexturesAheadDefaultChoice -FreeBytes (35L * 1GB)  -Drive 'ssd'
$rec45  = Resolve-TexturesAheadDefaultChoice -FreeBytes (45L * 1GB)  -Drive 'ssd'
$rec55  = Resolve-TexturesAheadDefaultChoice -FreeBytes (55L * 1GB)  -Drive 'ssd'
$rec100 = Resolve-TexturesAheadDefaultChoice -FreeBytes (100L * 1GB) -Drive 'ssd'
$rec169 = Resolve-TexturesAheadDefaultChoice -FreeBytes (169L * 1GB) -Drive 'ssd'
$rec170 = Resolve-TexturesAheadDefaultChoice -FreeBytes (170L * 1GB) -Drive 'ssd'
$rec500 = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
Say (-not $rec9.FitsAny -and $rec9.SizeGB -eq 10) '9 GB free: FitsAny is false (cannot keep 20 GB free)'
Say ($rec35.FitsAny -and $rec35.Mode -eq 'recommended' -and $rec35.SizeGB -eq 10) '35 GB free recommends 10 GB'
Say ($rec45.FitsAny -and $rec45.Mode -eq 'recommended' -and $rec45.SizeGB -eq 20) '45 GB free recommends 20 GB'
Say ($rec55.FitsAny -and $rec55.Mode -eq 'recommended' -and $rec55.SizeGB -eq 30) '55 GB free recommends 30 GB'
Say ($rec100.FitsAny -and $rec100.Mode -eq 'recommended' -and $rec100.SizeGB -eq 30) '100 GB free recommends 30 GB'
Say ($rec169.FitsAny -and $rec169.Mode -eq 'recommended' -and $rec169.SizeGB -eq 30 -and -not $rec169.EverythingRecommended) '169 GB free recommends 30 GB'
Say ($rec170.FitsAny -and $rec170.Mode -eq 'everything' -and $rec170.EverythingRecommended) '170 GB free recommends Everything'
Say ($rec500.FitsAny -and $rec500.Mode -eq 'everything' -and $rec500.EverythingRecommended) '500 GB free recommends Everything'

# Old launcher.ini choices (10 / 20 / 30 / everything) are still understood; broken values fall back to recommendation
$old10  = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = '10' } (200L * 1GB) 'ssd'
$old20  = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = '20' } (200L * 1GB) 'ssd'
$old30  = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = '30' } (200L * 1GB) 'ssd'
$oldAll = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'everything'; textures_ahead_gb = '30' } (200L * 1GB) 'ssd'
Say ($old10.FromSaved -and $old10.Mode -eq 'recommended' -and $old10.SizeGB -eq 10) 'old launcher.ini choice 10 GB is understood'
Say ($old20.FromSaved -and $old20.Mode -eq 'recommended' -and $old20.SizeGB -eq 20) 'old launcher.ini choice 20 GB is understood'
Say ($old30.FromSaved -and $old30.Mode -eq 'recommended' -and $old30.SizeGB -eq 30) 'old launcher.ini choice 30 GB is understood'
Say ($oldAll.FromSaved -and $oldAll.Mode -eq 'everything') 'old launcher.ini choice everything is understood'

$bad1 = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = 'notanumber' } (55L * 1GB) 'ssd'
$bad2 = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = '0' } (170L * 1GB) 'ssd'
$bad3 = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = '-15' } (35L * 1GB) 'ssd'
$bad4 = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'recommended'; textures_ahead_gb = '9999' } (100L * 1GB) 'ssd'
$bad5 = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'bogus'; textures_ahead_gb = '20' } (170L * 1GB) 'ssd'
Say ($bad1.FallbackUsed -and $bad1.SizeGB -eq 30 -and $bad2.FallbackUsed -and $bad2.Mode -eq 'everything' -and $bad3.FallbackUsed -and $bad3.SizeGB -eq 10 -and $bad4.FallbackUsed -and $bad4.SizeGB -eq 30 -and $bad5.FallbackUsed -and $bad5.Mode -eq 'everything') 'broken launcher.ini values fall back cleanly to the recommendation'

# Exact CLI lines: 10 GB, an odd size (37 GB), and the last stop with less than 170 GB free (both 165 GB and 100 GB free)
$cli10 = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode 'recommended' -SizeGB 10
$cliOdd = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode 'recommended' -SizeGB 37
$b165 = Get-TexturesAheadSliderBounds -FreeBytes (165L * 1GB) -Drive 'ssd'
$last165 = $b165.Stops[$b165.MaxIndex]
$cliLast165 = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode $last165.Mode -SizeGB $last165.SizeGB
$b100 = Get-TexturesAheadSliderBounds -FreeBytes (100L * 1GB) -Drive 'ssd'
$last100 = $b100.Stops[$b100.MaxIndex]
$cliLast100 = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode $last100.Mode -SizeGB $last100.SizeGB
Say ($cli10 -ceq 'textures-ahead C:\g\game_scarlett_master.exe --gb 10') "10 GB stop produces exact CLI line ($cli10)"
Say ($cliOdd -ceq 'textures-ahead C:\g\game_scarlett_master.exe --gb 37') "odd size 37 GB produces exact CLI line ($cliOdd)"
Say (-not $b165.Recommended.EverythingRecommended -and $b165.MaxIndex -eq 26 -and $cliLast165 -ceq 'textures-ahead C:\g\game_scarlett_master.exe --everything') "165 GB free (<170 GB): recommends 30 GB, last stop reaches --everything ($cliLast165)"
Say ($b100.CappedBySpace -and $b100.MaxGB -eq 80 -and $cliLast100 -ceq 'textures-ahead C:\g\game_scarlett_master.exe --gb 80') "100 GB free (<170 GB): caps slider at 80 GB and produces --gb 80 ($cliLast100)"

# Over-100 GB confirmation and shrink confirmation (smaller than stored)
Say (-not (Test-TexturesAheadNeedsConfirm -Mode 'recommended' -SizeGB 100) -and (Test-TexturesAheadNeedsConfirm -Mode 'recommended' -SizeGB 105) -and (Test-TexturesAheadNeedsConfirm -Mode 'everything')) 'asks once more over 100 GB (100 no, 105 yes, everything yes)'
Say ((Get-TexturesAheadActionKind -StateWord 'ready' -NeedsBytes 0 -UsedBytes (50L * 1GB) -PlannedBytes (20L * 1GB)) -eq 'shrink') 'smaller size than stored switches button to shrink confirmation'
$shrinkAllowed = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 20 -GameDir 'C:\g' -ExePath 'C:\x.exe' -LocalInfo @{ Drive = 'ssd'; Free = (15L * 1GB); Bytes = (50L * 1GB) }
Say ($shrinkAllowed.Ok) 'shrinking from 50 GB to 20 GB is allowed even when drive has <20 GB free'

# One-line recommendation switch ($script:TexturesAheadRecommend): test every value ('everything', '30', '20', '10', 'none')
$savedRecSwitch = $script:TexturesAheadRecommend
try {
    $script:TexturesAheadRecommend = 'everything'
    $swAll500 = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
    $swAll169 = Resolve-TexturesAheadDefaultChoice -FreeBytes (169L * 1GB) -Drive 'ssd'
    Say ($swAll500.HasRecommendation -and $swAll500.Mode -eq 'everything' -and $swAll500.EverythingRecommended -and $swAll169.HasRecommendation -and $swAll169.Mode -eq 'recommended' -and $swAll169.SizeGB -eq 30) "TexturesAheadRecommend='everything': Everything at 500 GB free, 30 GB at 169 GB free"

    $script:TexturesAheadRecommend = '30'
    $sw30_500 = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
    $sw30_45  = Resolve-TexturesAheadDefaultChoice -FreeBytes (45L * 1GB)  -Drive 'ssd'
    $sw30_35  = Resolve-TexturesAheadDefaultChoice -FreeBytes (35L * 1GB)  -Drive 'ssd'
    $sw30_9   = Resolve-TexturesAheadDefaultChoice -FreeBytes (9L * 1GB)   -Drive 'ssd'
    Say ($sw30_500.HasRecommendation -and -not $sw30_500.EverythingRecommended -and $sw30_500.Mode -eq 'recommended' -and $sw30_500.SizeGB -eq 30 -and $sw30_45.SizeGB -eq 20 -and $sw30_35.SizeGB -eq 10 -and -not $sw30_9.FitsAny) "TexturesAheadRecommend='30': caps at 30 GB even at 500 GB free, steps down to 20/10"

    $script:TexturesAheadRecommend = '20'
    $sw20_500 = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
    $sw20_35  = Resolve-TexturesAheadDefaultChoice -FreeBytes (35L * 1GB)  -Drive 'ssd'
    Say ($sw20_500.HasRecommendation -and -not $sw20_500.EverythingRecommended -and $sw20_500.Mode -eq 'recommended' -and $sw20_500.SizeGB -eq 20 -and $sw20_35.SizeGB -eq 10) "TexturesAheadRecommend='20': caps at 20 GB even at 500 GB free, steps down to 10"

    $script:TexturesAheadRecommend = '10'
    $sw10_500 = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
    $sw10_35  = Resolve-TexturesAheadDefaultChoice -FreeBytes (35L * 1GB)  -Drive 'ssd'
    Say ($sw10_500.HasRecommendation -and -not $sw10_500.EverythingRecommended -and $sw10_500.Mode -eq 'recommended' -and $sw10_500.SizeGB -eq 10 -and $sw10_35.SizeGB -eq 10) "TexturesAheadRecommend='10': caps at 10 GB even at 500 GB free"

    $script:TexturesAheadRecommend = 'none'
    $swNone500 = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
    $swNoneSaved = Resolve-TexturesAheadSavedChoice @{ textures_ahead_mode = 'bad'; textures_ahead_gb = 'bad' } (500L * 1GB) 'ssd'
    Say (-not $swNone500.HasRecommendation -and -not $swNone500.EverythingRecommended -and $swNone500.Mode -eq 'recommended' -and $swNone500.SizeGB -eq 10 -and $swNone500.StopIndex -eq 0 -and $swNone500.RecommendMode -eq 'none' -and $swNoneSaved.SizeGB -eq 10 -and -not $swNoneSaved.Recommended.HasRecommendation) "TexturesAheadRecommend='none': no mark, slider begins at 10 GB"
} finally {
    $script:TexturesAheadRecommend = $savedRecSwitch
}

# Copy guard: no launcher.tx.* English string promises "faster", "best performance", or hardcodes 170 GB recommendation
$badCopy = @($script:TexturesAheadEnglish.GetEnumerator() | Where-Object { $_.Value -match '(?i)\bfaster\b|best performance|recommended on SSDs' } | ForEach-Object { $_.Key })
Say ($badCopy.Count -eq 0) "no launcher.tx.* English text promises 'faster', 'best performance', or hardcoded recommendation$(if ($badCopy.Count) { ": $($badCopy -join ', ')" })"

# Drive kind handling: 'ssd', 'disk', 'hdd', 'unknown' (B1 dynamic-volume HDD reports drive='unknown')
$dkSsd  = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'ssd'
$dkDisk = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'disk'
$dkHdd  = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'hdd'
$dkUnk  = Resolve-TexturesAheadDefaultChoice -FreeBytes (500L * 1GB) -Drive 'unknown'
$dkUnk9 = Resolve-TexturesAheadDefaultChoice -FreeBytes (9L * 1GB)   -Drive 'unknown'
Say ($dkSsd.Offered -and $dkSsd.Mode -eq 'everything' -and $dkSsd.EverythingRecommended -and $dkSsd.HasRecommendation -and -not $dkSsd.DriveUnknown) "drive='ssd' with 500 GB free recommends Everything"
Say (-not $dkDisk.Offered -and -not $dkDisk.FitsAny -and -not $dkDisk.HasRecommendation) "drive='disk' is not offered"
Say (-not $dkHdd.Offered -and -not $dkHdd.FitsAny -and -not $dkHdd.HasRecommendation) "drive='hdd' is not offered"
$bHdd = Get-TexturesAheadSliderBounds -FreeBytes (500L * 1GB) -Drive 'hdd'
$cHdd = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 10 -GameDir 'D:\g' -ExePath 'D:\x.exe' -LocalInfo @{ Drive = 'hdd'; Free = (500L * 1GB); Bytes = 0 }
Say (-not $bHdd.FitsAny -and -not $cHdd.Ok -and $cHdd.Why -eq 'hdd') "drive='hdd' is refused in slider bounds and CanStart"
Say ($dkUnk.Offered -and $dkUnk.FitsAny -and $dkUnk.Mode -eq 'recommended' -and $dkUnk.SizeGB -eq 10 -and $dkUnk.StopIndex -eq 0 -and -not $dkUnk.EverythingRecommended -and -not $dkUnk.HasRecommendation -and $dkUnk.DriveUnknown -and -not $dkUnk9.FitsAny) "drive='unknown' never recommends Everything, pre-selects 10 GB, and flags DriveUnknown"
$bUnk = Get-TexturesAheadSliderBounds -FreeBytes (500L * 1GB) -Drive 'unknown'
$cUnk = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 10 -GameDir 'D:\g' -ExePath 'D:\x.exe' -StateLine @{ Drive = 'unknown'; Free = (500L * 1GB); Bytes = 0; Planned = 0; Needs = 0; Fits = $true } -LocalInfo @{ Drive = 'ssd'; Free = (500L * 1GB); Bytes = 0 }
Say ($bUnk.FitsAny -and $bUnk.MaxIndex -eq 26 -and $cUnk.Ok -and $cUnk.Drive -eq 'unknown') "drive='unknown' still allows the player to go on and never lets another drive's ssd override --state unknown"
$locProbeDir = Join-Path ([IO.Path]::GetTempPath()) 'tx-local-drive-nonexistent'
$locFree = { param($d) [int64]200 * 1GB }
$locCases = @(
    @(@{ IsSsd = $true;  Reason = 'SSD' },                       'ssd'),
    @(@{ IsSsd = $false; Reason = 'hard disk (seek penalty)' },  'disk'),
    @(@{ IsSsd = $false; Reason = 'USB drive' },                 'unknown'),
    @(@{ IsSsd = $false; Reason = 'network drive' },             'disk'),
    @(@{ IsSsd = $false; Reason = 'spanned volume' },            'unknown'),
    @(@{ IsSsd = $false; Reason = 'no physical disk extents' },  'unknown'),
    @(@{ IsSsd = $false; Reason = 'removable drive' },           'unknown'),
    @(@{ IsSsd = $false; Reason = 'unknown seek penalty' },      'unknown')
)
$locWrong = @(foreach ($lc in $locCases) {
    $got = (Get-TexturesAheadLocalInfo -Folder $locProbeDir -DriveFreeBytes $locFree -CacheSsd $lc[0]).Drive
    if ($got -cne $lc[1]) { "$($lc[0].Reason)->$got" }
})
Say ($locWrong.Count -eq 0) "Get-TexturesAheadLocalInfo maps USB, dynamic/spanned, and Storage Spaces drives to unknown rather than HDD$(if ($locWrong.Count) { ": $($locWrong -join ', ')" })"
$cSpan = Test-TexturesAheadCanStart -Mode 'recommended' -SizeGB 10 -GameDir 'D:\g' -ExePath 'D:\x.exe' -StateLine @{ Drive = 'unknown'; Free = (500L * 1GB); Bytes = 0; Planned = 0; Needs = 0; Fits = $true } -LocalInfo @{ Drive = 'disk'; Free = (500L * 1GB); Bytes = 0 }
Say (-not $cSpan.Ok -and $cSpan.Why -eq 'hdd') 'a hard disk that only the launcher sees (several drives in one volume) stays refused when Native says unknown'
$probeText = [IO.File]::ReadAllText((Join-Path $scripts 'launch-checks.ps1'))
Say ($probeText.IndexOf('if (seekPenalty == true) return') -gt 0 -and $probeText.IndexOf('if (seekPenalty == true) return') -lt $probeText.IndexOf('if (isUsb) return')) 'an outside hard disk is asked whether it turns before it is called a USB drive'

# 7. Regression tests (TX\13b): Test-WindowStart stand-in for Stop-TexturesAheadForGame,
# and Start-NativeProgram isolates Test-TexturesAheadRunEnabled in its own try/catch so PLAY never fails over textures.
$guiPath = Join-Path $scripts 'launcher-gui.ps1'
if ([IO.File]::Exists($guiPath)) {
    $guiErrs = $null
    $guiAst = [Management.Automation.Language.Parser]::ParseFile($guiPath, [ref]$null, [ref]$guiErrs)
    Say (-not $guiErrs -or $guiErrs.Count -eq 0) 'launcher-gui.ps1 parses cleanly'
    $twsAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Test-WindowStart' }, $true)
    $snpAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Start-NativeProgram' }, $true)
    Say ($null -ne $twsAst -and $twsAst.Extent.Text -match 'function\s+Stop-TexturesAheadForGame\b') 'Test-WindowStart provides Stop-TexturesAheadForGame stand-in for Start-Game'
    Say ($null -ne $snpAst -and $snpAst.Extent.Text -match 'try\s*\{\s*if\s*\(Test-TexturesAheadRunEnabled[\s\S]*?catch\s*\{\s*\$n\.Play\.Remove\(''XIAOHU_NATIVE_TEXTURES_AHEAD''\)') 'Start-NativeProgram isolates Test-TexturesAheadRunEnabled in its own try/catch'
    # Start-TexturesAhead asks by the size at the slider, whatever the program said last (that may be of another size). Nothing is started here.
    $startTxAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Start-TexturesAhead' }, $true)
    $asked = @(& {
            . ([scriptblock]::Create($startTxAst.Extent.Text))
            function Get-AskLanguage { 'en' }
            function Get-TxNativeContext { @{ Menu = @{}; Place = $null; Folder = 'C:\no such folder\textures-ahead'; Exe = 'C:\x.exe'; GameDir = 'C:\g' } }
            function Test-TxGameRunning { $false }
            function Show-TexturesAhead { }
            function Set-Status([string]$Text) { }
            function Save-TxChoice([bool]$SetOn, [bool]$ClearOn) { }
            function Start-TexturesAheadJob { $script:tx14Started = $true; throw 'nothing is started in a test' }
            # The choice, what the program said last (planned, there), and what is asked.
            foreach ($c in @('recommended', 10, 45, 30, 'shrink'), @('recommended', 110, 15, 10, 'over100'), @('everything', 139, 139, 140, 'over100'), @('recommended', 30, 30, 10, 'starts')) {
                $script:TxJob = $null; $script:TxSliderDebounce = $null; $script:TxConfirmKind = ''; $script:tx14Started = $false
                $script:TxMode = $c[0]; $script:TxSizeGB = $c[1]
                $script:TxStateLine = @{ State = 'part'; Planned = [int64]$c[2] * 1GB; Bytes = [int64]$c[3] * 1GB; Needs = [int64]1GB; Free = [int64]300 * 1GB; Fits = $true; Drive = 'ssd' }
                Start-TexturesAhead
                $got = if ($script:tx14Started) { 'starts' } else { $script:TxConfirmKind }
                if ($got -cne $c[4]) { "$($c[0]) $($c[1]): $got" }
            }
        })
    Say ($asked.Count -eq 0) "nothing is deleted and nothing over 100 GB is begun without a question$(if ($asked.Count) { ": $($asked -join ', ')" })"
    $has139 = Get-TexturesAheadSliderBounds -FreeBytes (40L * 1GB) -UsedBytes (139L * 1GB) -Drive 'ssd'
    Say ($has139.Recommended.EverythingRecommended -and -not $has139.CappedBySpace) 'who has prepared Everything is not advised less afterwards'
}

# 8. Play-page button and first-PLAY question tests (TX\15b)
$askOk = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Offered $true -Recommend 'everything' -AskFor 'all' -Running $false -HasPreparedData $false -HasState $true -StateWord 'none' -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{} -Interactive $true -HasProgram $true -HasGameDir $true -AskedInSession $false
Say ($askOk.Ask -and $askOk.Why -eq '') 'first PLAY on Native SSD with background state and room asks once'
$askAgainIni = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Offered $true -Recommend 'everything' -HasState $true -StateWord 'none' -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{ textures_ahead_asked = '1' } -Interactive $true -HasProgram $true -HasGameDir $true
$askAgainMem = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Offered $true -Recommend 'everything' -HasState $true -StateWord 'none' -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{} -Interactive $true -HasProgram $true -HasGameDir $true -AskedInSession $true
Say (-not $askAgainIni.Ask -and $askAgainIni.Why -eq 'already_asked' -and -not $askAgainMem.Ask -and $askAgainMem.Why -eq 'already_asked') 'asked once and never again (ini and session)'

$noReasons = @(
    @('classic',    (Test-TexturesAheadShouldAskOnPlay -Engine 'classic' -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'not_native'),
    @('not_off',    (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Offered $false -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'not_offered'),
    @('rec_none',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Recommend 'none' -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'recommend_none'),
    @('ask_none',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -AskFor 'none' -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'ask_for_none'),
    @('fast_cpu',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -AskFor 'weak' -CpuCores 8 -CpuThreads 16 -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'not_weak_cpu'),
    @('no_state',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $false -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'no_state'),
    @('no_ui',      (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Interactive $false -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'not_interactive'),
    @('no_prog',    (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasProgram $false -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'no_program'),
    @('no_game',    (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasGameDir $false -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'no_game'),
    @('running',    (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -Running $true -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'running'),
    @('has_data',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasPreparedData $true -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'already_prepared'),
    @('st_ready',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -StateWord 'ready' -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'already_prepared'),
    @('st_part',    (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -StateWord 'part' -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'already_prepared'),
    @('ini_on',     (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{ textures_ahead_on = '1' }), 'already_prepared'),
    @('disk',       (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'disk' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'hdd'),
    @('hdd',        (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'hdd' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'hdd'),
    @('unknown',    (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'unknown' -FreeBytes (200L * 1GB) -LauncherIni @{}), 'unknown_drive'),
    @('tight',      (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'ssd' -FreeBytes (29L * 1GB) -LauncherIni @{}), 'no_space'),
    @('neg_free',   (Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'ssd' -FreeBytes -1 -LauncherIni @{}), 'no_space')
)
$badNo = @($noReasons | Where-Object { $_[1].Ask -or $_[1].Why -ne $_[2] } | ForEach-Object { "$($_[0]):$($_[1].Ask)/$($_[1].Why)" })
Say ($badNo.Count -eq 0) "every reason not to ask on PLAY is enforced (19 cases)$(if ($badNo.Count) { ": $($badNo -join ', ')" })"

# Audience switch ($script:TexturesAheadAskFor): 'all', 'weak' (<=8 threads or <=6 cores), 'none'
$savedAskFor = $script:TexturesAheadAskFor
try {
    $script:TexturesAheadAskFor = 'all'
    $afAll = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 12 -CpuThreads 24 -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $script:TexturesAheadAskFor = 'weak'
    $afW4c8t  = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 4 -CpuThreads 8  -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $afW6c12t = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 6 -CpuThreads 12 -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $afW8c8t  = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 8 -CpuThreads 8  -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $afW8c16t = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 8 -CpuThreads 16 -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $afW0c0t  = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 0 -CpuThreads 0  -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $script:TexturesAheadAskFor = 'none'
    $afNone   = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -CpuCores 4 -CpuThreads 8  -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    Say ($afAll.Ask -and $afW4c8t.Ask -and $afW6c12t.Ask -and $afW8c8t.Ask -and -not $afW8c16t.Ask -and -not $afW0c0t.Ask -and -not $afNone.Ask -and $afNone.Why -eq 'ask_for_none') "TexturesAheadAskFor='all'|'weak'|'none' filters by <=8 threads or <=6 cores"
} finally {
    $script:TexturesAheadAskFor = $savedAskFor
}

$savedRec15 = $script:TexturesAheadRecommend
try {
    $script:TexturesAheadRecommend = 'none'
    $noneAsk = Test-TexturesAheadShouldAskOnPlay -Engine 'native' -HasState $true -Drive 'ssd' -FreeBytes (200L * 1GB) -LauncherIni @{}
    $noneBtn = Get-TexturesAheadPlayButtonState -Engine 'native' -Drive 'ssd' -FreeBytes (200L * 1GB)
    Say (-not $noneAsk.Ask -and $noneAsk.Why -eq 'recommend_none' -and $noneBtn.Visible -and $noneBtn.Mode -eq 'offer' -and $noneBtn.UseNoneLine) "TexturesAheadRecommend='none' asks nothing at PLAY and shows optional Play-page line"
} finally {
    $script:TexturesAheadRecommend = $savedRec15
}

$rPlay = Resolve-TexturesAheadPlayAskResult 'play' $false
$rPlayTick = Resolve-TexturesAheadPlayAskResult 'play' $true
$rPrep = Resolve-TexturesAheadPlayAskResult 'prepare' $false
$rClose = Resolve-TexturesAheadPlayAskResult 'close' $false
Say ($rPlay.Action -eq 'play' -and $rPlay.MarkAsked -and $rPlayTick.Action -eq 'play' -and $rPlayTick.MarkAsked -and $rPlayTick.DontAskAgain -and $rPrep.Action -eq 'prepare' -and $rPrep.MarkAsked -and $rClose.Action -eq 'play' -and $rClose.MarkAsked) 'Play now, Prepare first, close, and the tick all resolve cleanly and mark asked'

$pbOffer139 = Get-TexturesAheadPlayButtonState -Engine 'native' -Drive 'ssd' -FreeBytes (200L * 1GB)
$pbOffer30  = Get-TexturesAheadPlayButtonState -Engine 'native' -Drive 'ssd' -FreeBytes (60L * 1GB)
$pbRun      = Get-TexturesAheadPlayButtonState -Engine 'native' -Drive 'ssd' -FreeBytes (200L * 1GB) -Running $true -Percent 42
$pbReady    = Get-TexturesAheadPlayButtonState -Engine 'native' -Drive 'ssd' -FreeBytes (200L * 1GB) -StateWord 'ready'
$pbClassic  = Get-TexturesAheadPlayButtonState -Engine 'classic' -Drive 'ssd' -FreeBytes (200L * 1GB)
$pbHdd      = Get-TexturesAheadPlayButtonState -Engine 'native' -Drive 'hdd' -FreeBytes (200L * 1GB)
Say ($pbOffer139.Visible -and $pbOffer139.Mode -eq 'offer' -and $pbOffer139.SizeGB -eq 139 -and -not $pbOffer139.UseNoneLine -and $pbOffer30.SizeGB -eq 30 -and $pbRun.Mode -eq 'running' -and $pbRun.Percent -eq 42 -and $pbReady.Mode -eq 'ready' -and -not $pbClassic.Visible -and -not $pbHdd.Visible) 'Play-page button states follow engine, drive, recommendation, progress, and ready'

if ([IO.File]::Exists($guiPath)) {
    Say ($null -ne $twsAst -and $twsAst.Extent.Text -match 'function\s+Invoke-TxPlayAskCheck\b') 'Test-WindowStart provides Invoke-TxPlayAskCheck stand-in for Start-Game'
    $showAskAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Show-TxPlayAsk' }, $true)
    $checkAskAst = $guiAst.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Invoke-TxPlayAskCheck' }, $true) | Select-Object -Last 1
    Say ($null -ne $showAskAst -and $showAskAst.Extent.Text -match 'Save-TxPlayAsked[\s\S]*PrebuildOverlay\.Visibility') 'Show-TxPlayAsk marks asked the moment the question is shown'
    Say ($null -ne $checkAskAst -and $checkAskAst.Extent.Text -notmatch 'Invoke-TexturesAheadCommand' -and $checkAskAst.Extent.Text -match 'PrebuildTxAskPanel\.Visibility\s*-eq\s*''Visible''') 'Invoke-TxPlayAskCheck never blocks PLAY on a subprocess and holds re-entry while standing'
    $guiRaw15 = [IO.File]::ReadAllText($guiPath, [Text.Encoding]::UTF8)
    Say ($guiRaw15 -match 'PrebuildTxAskPanel\.Visibility\s*-eq\s*''Visible''[\s\S]{0,300}ModifierKeys\]::Control[\s\S]{0,120}Complete-TxPlayAsk\s+''play''') 'Ctrl+Enter while the question stands plays immediately'
    $sgAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Start-Game' }, $true)
    $sgRes = & {
        . ([scriptblock]::Create($sgAst.Extent.Text))
        $script:PreloadCmd = $null; $script:PbProc = $null; $script:Readings = $null; $script:TxJob = $null
        $script:NativeScriptReady = $true; $script:EngineForced = ''; $script:Mode = '3'; $script:RenderScale = 'medium'; $script:FlipCover = 'on'
        $script:sgNative = 0; $script:sgClassic = 0; $script:sgAskCalls = 0
        function Test-PlaythroughReady { $true }
        function Get-PlayCommand { @{ Path = $guiPath; File = 'x' } }
        function Confirm-ClearLeftoverGameProcesses { $true }
        function Stop-TexturesAheadForGame { }
        function Skip-Wish { }
        function Get-EngineChoice { 'native' }
        function Read-VictorySettingsMap { @{} }
        function Get-SettingsPath { '' }
        function Get-NativeExe { 'C:\x.exe' }
        function Find-EngineOfPc { }
        function Hide-PrebuildOverlay { }
        function Save-Mode { }
        function Save-StartVisPlayed { }
        function Save-RenderScale { }
        function Save-FlipCover { }
        function Start-NativeGame { $script:sgNative++ }
        function Start-GameNow { $script:sgClassic++ }
        function Get-ChosenEngine { 'native' }
        function Invoke-TxPlayAskCheck { $script:sgAskCalls++; throw 'question failed' }
        Start-Game
        $r1 = ($script:sgNative -eq 1 -and $script:sgAskCalls -eq 1)
        function Invoke-TxPlayAskCheck { $script:sgAskCalls++; $true }
        Start-Game
        $r2 = ($script:sgNative -eq 1 -and $script:sgAskCalls -eq 2)
        function Get-ChosenEngine { 'classic' }
        function Resolve-PrebuildDecision { @{ Action = 'launch_now'; Choice = 'now' } }
        function Get-SavedPrebuildChoice { 'now' }
        $script:ShaderStatus = @{ PrebuildScope = 'all' }
        function Test-ShaderStatusFitsMode { $true }
        Start-Game
        $r3 = ($script:sgClassic -eq 1 -and $script:sgAskCalls -eq 2)
        return ($r1 -and $r2 -and $r3)
    }
    Say $sgRes 'Start-Game plays on question error, waits when question opens, and never asks for Classic'
    $openAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Open-TexturesAheadCard' }, $true)
    $opened = @(& {
            . ([scriptblock]::Create($openAst.Extent.Text))
            function Get-TxNativeContext { @{ Menu = @{}; Place = $null; Folder = 'C:\no such folder\textures-ahead'; Exe = 'C:\x.exe'; GameDir = 'C:\g' } }
            function Show-Page([string]$Name) { }
            function Show-TexturesAhead { }
            $ui = @{ NavSystem = @{ IsChecked = $false } }
            # (Chosen, prepared, and the size the card has then. 100 GB are free: 30 are recommended.)
            foreach ($c in @($true, 50, 50), @($true, 0, 50), @($false, 0, 30)) {
                $script:Readings = $null; $script:TxMode = 'recommended'; $script:TxSizeGB = 50; $script:TxUserPicked = $c[0]
                $script:TxStateLine = @{ State = 'none'; Bytes = [int64]$c[1] * 1GB; Free = [int64]100 * 1GB; Drive = 'ssd' }
                Open-TexturesAheadCard
                if ($script:TxSizeGB -ne $c[2]) { "$($c -join '/'): $($script:TxSizeGB)" }
            }
        })
    Say ($opened.Count -eq 0) "the button beside PLAY keeps the size a player has chosen or prepared$(if ($opened.Count) { ": $($opened -join ', ')" })"
}

# 9. Experimental world tick (--world 25/50 GB from asked-rpf, LJ TX\73b + K4 points 1-7 + A8 67f) (TX\16c)
Say ([bool]$script:TexturesAheadWorld -and ($script:TexturesAheadWorldChoices -join ',') -eq '25,50' -and [int]$script:TexturesAheadWorldDefaultGB -eq 25) 'TX\16c switch defaults ON with 25/50 GB stops and 25 GB default'
$swWorldOff = Resolve-TexturesAheadSavedWorld @{}
$swWorldOn = Resolve-TexturesAheadSavedWorld @{ textures_ahead_world = '1'; textures_ahead_world_gb = '50' }
$swWorldOdd = Resolve-TexturesAheadSavedWorld @{ textures_ahead_world = '1'; textures_ahead_world_gb = '100' }
Say (-not $swWorldOff.On -and $swWorldOff.SizeGB -eq 25 -and $swWorldOn.On -and $swWorldOn.SizeGB -eq 50 -and $swWorldOdd.On -and $swWorldOdd.SizeGB -eq 50) 'world tick defaults OFF at 25 GB and maps any saved non-25/50 size to 50 (K4 point e)'

# CLI args: without --world byte-for-byte as 4444ccbf1; with --world appends --world <GB>; --check/--delete never get --world
$wNoArg  = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode 'recommended' -SizeGB 20
$wYesArg = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode 'recommended' -SizeGB 20 -WorldOn -WorldGB 25
$wAllArg = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode 'everything' -WorldOn -WorldGB 50
$wStArg  = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'state' -Mode 'recommended' -SizeGB 20 -WithChoice -WorldOn -WorldGB 25
$wChkArg = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'check' -WorldOn -WorldGB 25
$wDelArg = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'delete' -WorldOn -WorldGB 25
Say ($wNoArg -ceq 'textures-ahead C:\g\game_scarlett_master.exe --gb 20' -and $wYesArg -ceq 'textures-ahead C:\g\game_scarlett_master.exe --gb 20 --world 25' -and $wAllArg -ceq 'textures-ahead C:\g\game_scarlett_master.exe --everything --world 50' -and $wStArg -ceq 'textures-ahead C:\g\game_scarlett_master.exe --state --gb 20 --world 25' -and $wChkArg -ceq 'textures-ahead C:\g\game_scarlett_master.exe --check' -and $wDelArg -ceq 'textures-ahead C:\g\game_scarlett_master.exe --delete') 'CLI arguments obey TX\73b (--world only when ticked, never on check/delete)'

# World bounds: 250 GiB store limit + 20 GB drive headroom
$wbOk    = Resolve-TexturesAheadWorldBounds -RequestedGB 25  -TexturesGB 30  -FreeBytes (150L * 1GB)
$wbCap   = Resolve-TexturesAheadWorldBounds -RequestedGB 50  -TexturesGB 30  -FreeBytes (90L * 1GB)
$wbStore = Resolve-TexturesAheadWorldBounds -RequestedGB 150 -TexturesGB 146 -FreeBytes (400L * 1GB)
$wbNone  = Resolve-TexturesAheadWorldBounds -RequestedGB 25  -TexturesGB 30  -FreeBytes (50L * 1GB)
Say ($wbOk.Fits -and $wbOk.EffectiveGB -eq 25 -and -not $wbOk.Capped -and $wbCap.Fits -and $wbCap.EffectiveGB -eq 40 -and $wbCap.Capped -and $wbStore.Fits -and $wbStore.EffectiveGB -eq 104 -and -not $wbNone.Fits) 'world size respects 250 GiB total store cap and 20 GB drive headroom'

# State and world JSON parsing
$mStW = ConvertFrom-TexturesAheadLine '{"ahead":"state","state":"ready","bytes":21474836480,"pieces":1000,"planned":75161927680,"free":200000000000,"needs":53687091200,"fits":true,"drive":"ssd","folder":"C:\\c","lists":0,"world":53687091200,"world_needs":53687091200}'
$mWld = ConvertFrom-TexturesAheadLine '{"ahead":"world","lists":12,"old":1,"pieces":42000,"bytes":53687091200}'
Say ($mStW.Lists -eq 0 -and $mStW.WorldBytes -eq 53687091200 -and $mStW.WorldNeeds -eq 53687091200 -and $mWld.Ahead -eq 'world' -and $mWld.Lists -eq 12 -and $mWld.Old -eq 1 -and $mWld.Pieces -eq 42000) 'state (lists/world/world_needs) and world JSON lines parse cleanly'

# Zero WHOLE, FILL, or ARCHIVES_LIST anywhere in command calls or play env
$psiPrep  = New-TexturesAheadStartInfo -ExePath 'C:\x.exe' -Arguments 'textures-ahead g --gb 20' -Action 'prepare'
$psiState = New-TexturesAheadStartInfo -ExePath 'C:\x.exe' -Arguments 'textures-ahead g --state' -Action 'state'
$psiCheck = New-TexturesAheadStartInfo -ExePath 'C:\x.exe' -Arguments 'textures-ahead g --check' -Action 'check'
Say (-not $psiPrep.EnvironmentVariables.ContainsKey('XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE') -and -not $psiState.EnvironmentVariables.ContainsKey('XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE') -and -not $psiCheck.EnvironmentVariables.ContainsKey('XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE')) 'command calls never set XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE'

$envTexOnly = Get-TexturesAheadRunEnv -LauncherIni @{ textures_ahead_gb = '30' } -StoreOn $true
$envWPre    = Get-TexturesAheadRunEnv -LauncherIni @{ textures_ahead_world = '1'; textures_ahead_world_gb = '25'; textures_ahead_gb = '30' } -StoreOn $false
$envWReady  = Get-TexturesAheadRunEnv -LauncherIni @{ textures_ahead_world = '1'; textures_ahead_world_gb = '25'; textures_ahead_gb = '30' } -StoreOn $true
Say ($envTexOnly.Count -eq 0) 'tick OFF: Get-TexturesAheadRunEnv returns nothing at all (byte-for-byte as 4444ccbf1)'
Say ($envWPre.Count -eq 1 -and $envWPre['XIAOHU_NATIVE_ARCHIVES_ASKED'] -eq '1') 'tick ON before store ready: sets ONLY XIAOHU_NATIVE_ARCHIVES_ASKED=1 (never ARCHIVES_LIST, FILL, or WHOLE)'
Say ($envWReady.Count -eq 2 -and $envWReady['XIAOHU_NATIVE_TEXTURES_AHEAD_RPF'] -eq '1' -and $envWReady['XIAOHU_NATIVE_ARCHIVES_ASKED'] -eq '1') 'tick ON with store on: sets ONLY RPF=1 and ARCHIVES_ASKED=1 (never ARCHIVES_LIST, FILL, or WHOLE)'

# Kill switch: TexturesAheadWorld=$false hides everything and leaves --world and world env vars unset
$savedW = $script:TexturesAheadWorld
try {
    $script:TexturesAheadWorld = $false
    $argKill = Get-TexturesAheadArguments -GameExe 'C:\g\game_scarlett_master.exe' -Action 'prepare' -Mode 'recommended' -SizeGB 20 -WorldOn -WorldGB 25
    $envKill = Get-TexturesAheadRunEnv -LauncherIni @{ textures_ahead_world = '1'; textures_ahead_world_gb = '25' } -StoreOn $true
    Say ($argKill -ceq 'textures-ahead C:\g\game_scarlett_master.exe --gb 20' -and $envKill.Count -eq 0) 'TexturesAheadWorld=$false strips --world and all world env vars cleanly'
} finally {
    $script:TexturesAheadWorld = $savedW
}

# K4 points 1, 2, 3, 4, 6, 7 and forbidden env var checks against scripts\textures-ahead.ps1 and scripts\launcher-gui.ps1
$txSrcRaw = [IO.File]::ReadAllText((Join-Path $scripts 'textures-ahead.ps1'), [Text.Encoding]::UTF8)
Say ($txSrcRaw -notmatch 'XIAOHU_NATIVE_ARCHIVES_LIST|XIAOHU_NATIVE_TEXTURES_AHEAD_FILL|XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE') 'textures-ahead.ps1 never mentions ARCHIVES_LIST, FILL, or WHOLE'
if ([IO.File]::Exists($guiPath)) {
    $guiSrcRaw = [IO.File]::ReadAllText($guiPath, [Text.Encoding]::UTF8)
    Say ($guiSrcRaw -notmatch 'XIAOHU_NATIVE_ARCHIVES_LIST|XIAOHU_NATIVE_TEXTURES_AHEAD_FILL|XIAOHU_NATIVE_TEXTURES_AHEAD_WHOLE') 'launcher-gui.ps1 never mentions ARCHIVES_LIST, FILL, or WHOLE'
    $showTxAst  = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Show-TexturesAhead' }, $true)
    $queryTxAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Start-TxStateQuery' }, $true)
    $saveTxAst  = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Save-TxChoice' }, $true)
    Say ($showTxAst.Extent.Text -match 'Planned\s*-\s*\[int64\]\$st\.WorldBytes' -and $showTxAst.Extent.Text -match 'WorldNeeds\s*-gt\s*0[\s\S]{0,80}256MB[\s\S]{0,120}Resolve-TexturesAheadPaused' -and (Resolve-TexturesAheadPaused 'part' '' 'continue' $true).ActionKind -eq 'start') 'Show-TexturesAhead subtracts WorldBytes from Everything planned (K4 #1) and flips post-play button to Prepare (K4 #7)'
    Say ($queryTxAst.Extent.Text -match 'if\s*\(\$WorldOn\)\s*\{\s*60000\s*\}\s*else\s*\{\s*10000\s*\}' -and $saveTxAst.Extent.Text -match 'Remove\(\$script:TexturesAheadWorldGbKey\)') 'state query uses 60 s with --world (K4 #3) and Save-TxChoice omits default world_gb without tick (K4 #4)'
    Say ($snpAst.Extent.Text -match 'TxStateLine\s*=\s*\$null;\s*\$script:TxStateMute\s*=\s*\$false' -and $showTxAst.Extent.Text -match 'worldActive\s*-and\s*\(Test-TxGameRunning\)') 'Start-NativeProgram clears cached state for world tick and card skips --world state query while playing (K4 #6)'
    # K4 points a, b, e: plan.txt world bytes drive Everything shrink, DarkCheckWrap is separate from DarkCheck, and PLAY kills $script:TxHold
    $stopForGameAst = $guiAst.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Stop-TexturesAheadForGame' }, $true) | Select-Object -Last 1
    Say ($guiSrcRaw -match 'x:Key="DarkCheck"[\s\S]{0,600}<StackPanel Orientation="Horizontal"' -and $guiSrcRaw -match 'x:Key="DarkCheckWrap"[\s\S]{0,600}<Grid VerticalAlignment="Center"' -and $guiSrcRaw -match 'x:Name="TxWorldChk"[^>]+DarkCheckWrap') 'DarkCheck stays untouched and TxWorldChk uses its own DarkCheckWrap style (K4 point b)'
    Say ($stopForGameAst.Extent.Text -match 'TxHold\[''Proc''\]\.Kill\(\)' -and $queryTxAst.Extent.Text -match '-Hold\s+\$Hold') 'PLAY kills any in-flight --state query via synchronized $Hold without waiting (K4 point e)'
    Say ($queryTxAst.Extent.Text -match '\$holdNow = if \(\$worldNow\) \{ \$script:TxHold \} else \{ \$null \}' -and $queryTxAst.Extent.Text -match '\$ctx\.Menu, \$holdNow\)' -and $queryTxAst.Extent.Text -match 'TxHold\[''Ended''\]\s*=\s*\$false;\s*return') 'PLAY ends only the question with the world, and the card asks again after the game (TX\16c2)'
    Say ($queryTxAst.Extent.Text -match 'TxHold\[''Ended''\]\) \{ \$script:TxStateMute = \$false;' -and $snpAst.Extent.Text -match '''run''\) \{\s+#[^\n]*\n\s+Stop-TexturesAheadForGame') 'a question PLAY ended is asked again later, and none runs beside the start of the game'
    $tmpPlanDir = Join-Path ([IO.Path]::GetTempPath()) ('tx16c1-plan-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    try {
        [void][IO.Directory]::CreateDirectory($tmpPlanDir)
        [IO.File]::WriteAllText((Join-Path $tmpPlanDir 'plan.txt'), "choice 149250113536`nworld 53687091200`n")
        Say ((Get-TexturesAheadPlannedWorld $tmpPlanDir) -eq 53687091200L) 'Get-TexturesAheadPlannedWorld reads world bytes from plan.txt (K4 point a)'
        # "Paused" and "Continue" only for who paused: the note, the state, what the button would say, only the world is missing -> paused, button
        $pauseCases = @(
            @("done 1", 'part', 'continue', $true, 'False/start'),     # finished textures, the world ticked since
            @("done 1", 'part', 'continue', $false, 'False/start'),    # finished, a larger size taken since
            @("done 1", 'ready', 'renew', $false, 'False/renew'),
            @("done 1", 'ready', 'renew', $true, 'False/renew'),      # all was there, and the game asked for more of the world since
            @("done 1", 'ready', 'done', $false, 'False/done'),
            @("done 1", 'part', 'shrink', $false, 'False/shrink'),
            @("done 0", 'part', 'continue', $true, 'True/continue'),   # stopped in the middle of the world
            @("done 0", 'part', 'continue', $false, 'True/continue'),
            @("", 'part', 'continue', $true, 'True/start'),            # no note: as before
            @("", 'part', 'continue', $false, 'True/continue'),
            @("", 'none', 'start', $false, 'False/start')
        )
        $pauseWrong = @(foreach ($pc in $pauseCases) {
                [IO.File]::WriteAllText((Join-Path $tmpPlanDir 'plan.txt'), "pools x`nchoice 1`n$($pc[0])`n")
                $pr = Resolve-TexturesAheadPaused $pc[1] (Get-TexturesAheadPlanWord $tmpPlanDir) $pc[2] $pc[3]
                if ("$($pr.Paused)/$($pr.ActionKind)" -cne $pc[4]) { "$($pc -join ',') gave $($pr.Paused)/$($pr.ActionKind)" }
            })
        Say ($pauseWrong.Count -eq 0 -and (Get-TexturesAheadPlanWord 'C:\no such folder') -ceq '') "only who paused reads Paused and Continue$(if ($pauseWrong.Count) { ": $($pauseWrong -join '; ')" })"
        # What goes though there is no less in all: had (textures+world), used, mode, textures, world -> GB that go (TX\16c2)
        $swapCases = @(
            @('60', 0, 60, 'recommended', 35, 25, 25),          # textures for the world
            @('20', 50, 70, 'recommended', 45, 25, 25),         # the world for textures
            @('20', 50, 70, 'everything', 0, 25, 25),           # the same with Everything
            @('20', 25, 45, 'recommended', 45, 0, 25),          # no tick any more, and textures in its place
            @('everything', 0, 139, 'recommended', 100, 50, 39),
            @('20', 25, 45, 'recommended', 20, 25, 0),          # the same choice again
            @('20', 25, 30, 'recommended', 20, 25, 0),          # the same, and the world is not all there yet
            @('20', 0, 20, 'recommended', 20, 25, 0),           # the first world beside the textures
            @('60', 0, 15, 'recommended', 30, 25, 0),           # only begun before
            @('everything', 0, 139, 'everything', 0, 25, 0),
            @('60', 0, 60, 'recommended', 10, 0, 0)             # no world, before or now: only the question there always was
        )
        $swapWrong = @(foreach ($sc in $swapCases) {
                $hadWord = if ($sc[0] -eq 'everything') { 'everything' } else { [string]([int64]$sc[0] * 1GB) }
                $hadWorld = if ($sc[1] -gt 0) { "world $([int64]$sc[1] * 1GB)`n" } else { '' }
                [IO.File]::WriteAllText((Join-Path $tmpPlanDir 'plan.txt'), "pools x`nchoice $hadWord`n${hadWorld}slower 1.5`nplanned 0`ndone 1`n")
                $goes = Get-TexturesAheadSwapped $tmpPlanDir $sc[3] ([int64]$sc[2] * 1GB) ([int64]$sc[4] * 1GB) ([int64]$sc[5] * 1GB)
                if ($goes -ne ([int64]$sc[6] * 1GB)) { "$($sc -join ',') gave $($goes / 1GB)" }
            })
        Say ($swapWrong.Count -eq 0 -and (Get-TexturesAheadSwapped 'C:\no such folder\textures-ahead' 'recommended' 1GB 1 1) -eq 0) "what goes for a choice that is no smaller in all is told$(if ($swapWrong.Count) { ": $($swapWrong -join '; ')" })"
        [IO.File]::WriteAllText((Join-Path $tmpPlanDir 'plan.txt'), "choice 149250113536`nworld 53687091200`n")
        $shrinkPlanRes = & {
            . ([scriptblock]::Create($startTxAst.Extent.Text))
            function Get-AskLanguage { 'en' }
            function Get-TxNativeContext { @{ Menu = @{}; Place = $null; Folder = $tmpPlanDir; Exe = 'C:\x.exe'; GameDir = 'C:\g' } }
            function Test-TxGameRunning { $false }
            function Show-TexturesAhead { }
            function Set-Status([string]$Text) { }
            function Save-TxChoice([bool]$SetOn, [bool]$ClearOn) { }
            function Start-TexturesAheadJob { $script:tx16Started = $true; throw 'nothing started' }
            # Case 1: Everything + world unticked (50 GB in plan.txt -> 0) asks shrink
            $script:TxJob = $null; $script:TxSliderDebounce = $null; $script:TxConfirmKind = ''; $script:tx16Started = $false
            $script:TxMode = 'everything'; $script:TxSizeGB = 139; $script:TxWorldOn = $false; $script:TxWorldReqGB = 25
            $script:TxStateLine = @{ State = 'ready'; Planned = [int64]139 * 1GB; Bytes = [int64]189 * 1GB; WorldBytes = [int64]0; Needs = [int64]0; Free = [int64]300 * 1GB; Fits = $true; Drive = 'ssd' }
            Start-TexturesAhead
            $rUntick = $script:TxConfirmKind
            # Case 2: Everything + world still ticked, lowered from 50 GB (plan.txt) to 25 GB asks shrink
            $script:TxConfirmKind = ''; $script:TxWorldOn = $true; $script:TxWorldReqGB = 25
            $script:TxStateLine = @{ State = 'ready'; Planned = [int64]164 * 1GB; Bytes = [int64]189 * 1GB; WorldBytes = [int64]25 * 1GB; Needs = [int64]0; Free = [int64]300 * 1GB; Fits = $true; Drive = 'ssd' }
            Start-TexturesAhead
            $rLower = $script:TxConfirmKind
            # Case 3: No world line in plan.txt -> 145 GB on disk vs 139 GB planned does NOT ask shrink (returns over100)
            [IO.File]::WriteAllText((Join-Path $tmpPlanDir 'plan.txt'), "choice 149250113536`n")
            $script:TxConfirmKind = ''; $script:TxWorldOn = $false; $script:TxWorldReqGB = 25
            $script:TxStateLine = @{ State = 'ready'; Planned = [int64]139 * 1GB; Bytes = [int64]145 * 1GB; WorldBytes = [int64]0; Needs = [int64]0; Free = [int64]300 * 1GB; Fits = $true; Drive = 'ssd' }
            Start-TexturesAhead
            $rNoWorld = $script:TxConfirmKind
            # Case 4: 60 GB of textures, now 35 and 25 of the world: as much in all, and 25 GB of textures would go
            [IO.File]::WriteAllText((Join-Path $tmpPlanDir 'plan.txt'), "choice 64424509440`n")
            $script:TxConfirmKind = ''; $script:TxMode = 'recommended'; $script:TxSizeGB = 35; $script:TxWorldOn = $true; $script:TxWorldReqGB = 25
            $script:TxStateLine = @{ State = 'part'; Planned = [int64]60 * 1GB; Bytes = [int64]60 * 1GB; WorldBytes = [int64]25 * 1GB; WorldNeeds = [int64]25 * 1GB; Needs = [int64]25 * 1GB; Free = [int64]300 * 1GB; Fits = $true; Drive = 'ssd' }
            Start-TexturesAhead
            return "$rUntick/$rLower/$rNoWorld/$($script:TxConfirmKind)"
        }
        Say ($shrinkPlanRes -eq 'shrink/shrink/over100/shrink') "plan.txt controls Everything shrink on untick (50->0), lower (50->25), and never falsely triggers without world; textures never go unasked for the world's room (got $shrinkPlanRes)"
    } finally {
        try { if ([IO.Directory]::Exists($tmpPlanDir)) { [IO.Directory]::Delete($tmpPlanDir, $true) } } catch { }
    }
}

# The list a new player begins with (scripts\world-starter.ps1): made-up archives and a made-up list; the shipped one is looked at once, if it is there.
$wsFile = Join-Path $scripts 'world-starter.ps1'
$errs = $null
[void][Management.Automation.Language.Parser]::ParseFile($wsFile, [ref]$null, [ref]$errs)
Say (-not $errs.Count -and -not ([IO.File]::ReadAllBytes($wsFile) | Where-Object { $_ -gt 127 -or $_ -eq 13 } | Select-Object -First 1)) 'scripts\world-starter.ps1 parses, is ASCII only and has LF line ends'
$wsDir = Join-Path ([IO.Path]::GetTempPath()) ('world-starter-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
try {
    $wsCache = Join-Path $wsDir 'cache'; $wsNotes = Join-Path $wsCache 'textures-ahead\archives\asked-rpf.bin'
    $wsGame = Join-Path $wsDir 'a game (other)'; $wsList = Join-Path $wsDir 'list.bin'
    [void][IO.Directory]::CreateDirectory((Join-Path $wsGame 'pack\one'))
    # Name, bytes, things: one thing is 12 number, 1 often, 4 unpacked, 8 place, 1 kind, 2 words, 8 a word.
    $wsArchives = @(@('levels.rpf', 5000, 3), @('pack\one\one.rpf', 7000, 2), @('packs.rpf', 9000, 1))
    $wsNumber = 0
    $wsBlocks = @(foreach ($a in $wsArchives) {
            $o = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter($o)
            $nameBytes = [Text.Encoding]::ASCII.GetBytes($a[0])
            $w.Write([uint16]$nameBytes.Length); $w.Write([byte[]]$nameBytes); $w.Write([uint64]$a[1]); $w.Write([uint64]0); $w.Write([uint32]$a[2])
            for ($i = 0; $i -lt $a[2]; $i++) { $wsNumber++; $w.Write([uint32]0); $w.Write([uint64]$wsNumber); $w.Write([byte]1); $w.Write([uint32]65536); $w.Write([uint64](1000 * $i)); $w.Write([byte]3); $w.Write([uint16]1); $w.Write([uint64](0x30000000FFFF0000L - 0x01000000L)) }
            $w.Flush(); , $o.ToArray()
        })
    function Write-WsList([string]$Path, [scriptblock]$Harm = $null) {
        $o = New-Object IO.MemoryStream; $w = New-Object IO.BinaryWriter($o)
        $w.Write([uint32]$wsBlocks.Count)
        for ($i = 0; $i -lt $wsBlocks.Count; $i++) { $w.Write([uint32]$wsBlocks[$i].Length); $w.Write([uint32]$wsArchives[$i][2]) }
        foreach ($b in $wsBlocks) { $w.Write([byte[]]$b) }
        $w.Flush(); $body = $o.ToArray()
        if ($Harm) { & $Harm $body }
        $p = New-Object IO.MemoryStream; $gz = New-Object IO.Compression.GZipStream($p, [IO.Compression.CompressionMode]::Compress, $true); $gz.Write($body, 0, $body.Length); $gz.Dispose()
        $all = [Text.Encoding]::ASCII.GetBytes('xiaohu starter') + [byte[]](1, 0) + [BitConverter]::GetBytes([uint32]$body.Length) + [BitConverter]::GetBytes([uint32](Get-WorldStarterSum $body 0 $body.Length)) + $p.ToArray()
        [IO.File]::WriteAllBytes($Path, [byte[]]$all)
    }
    function New-WsArchive([string]$Name, [int]$Bytes, [datetime]$Time) { $q = Join-Path $wsGame $Name; [IO.File]::WriteAllBytes($q, (New-Object byte[] $Bytes)); [IO.File]::SetLastWriteTimeUtc($q, $Time) }
    # What the program finds in the notes: name -> size/time/things; an error if a sum, a length or the end is not right.
    function Read-WsNotes([string]$Path) {
        $raw = [IO.File]::ReadAllBytes($Path); $found = @{}
        if ([Text.Encoding]::ASCII.GetString($raw, 0, 13) -cne 'xiaohu rpfask' -or $raw[13] -ne 2 -or $raw[14] -ne 0 -or $raw[15] -ne 0) { throw 'head' }
        if ([BitConverter]::ToUInt32($raw, 20) -ne (Get-WorldStarterSum $raw 24 ($raw.Length - 24))) { throw 'sum' }
        $at = 24; $numbers = @{}
        for ($i = [BitConverter]::ToUInt32($raw, 16); $i -gt 0; $i--) {
            $n = [BitConverter]::ToUInt16($raw, $at); $name = [Text.Encoding]::ASCII.GetString($raw, $at + 2, $n); $at += 2 + $n
            $size = [BitConverter]::ToUInt64($raw, $at); $time = [BitConverter]::ToUInt64($raw, $at + 8); $things = [BitConverter]::ToUInt32($raw, $at + 16); $at += 20
            for ($k = 0; $k -lt $things; $k++) { $numbers[[BitConverter]::ToString($raw, $at, 12)] = $true; $at += 28 + 8 * [BitConverter]::ToUInt16($raw, $at + 26) }
            $found[$name] = "$size/$time/$things"
        }
        if ($at -ne $raw.Length) { throw 'end' }
        $found['numbers'] = $numbers.Count
        return $found
    }
    function Clear-Ws { if ([IO.Directory]::Exists($wsCache)) { [IO.Directory]::Delete($wsCache, $true) } }

    # (The sum of "123456789" is the one every CRC-32 of this kind is known by.)
    Say ((Get-WorldStarterSum ([Text.Encoding]::ASCII.GetBytes('x123456789y')) 1 9) -eq 3421780262L) 'the check sum is the usual CRC-32'
    Write-WsList $wsList
    Say ($script:WorldStarterBeside -is [bool]) "the release's line for the list beside the notes is a yes or a no ($script:WorldStarterBeside)"
    $besideWas = $script:WorldStarterBeside
    try {
        # Legacy 4.2.1 path ($script:WorldStarterBeside = $false): writes into asked-rpf.bin when no notes exist yet.
        $script:WorldStarterBeside = $false
        # The same list on two PCs, with archives of two dates: each gets its own.
        foreach ($day in ([datetime]::new(2026, 11, 19, 1, 2, 3, [DateTimeKind]::Utc)), ([datetime]::new(2027, 6, 1, 22, 5, 6, [DateTimeKind]::Utc).AddTicks(1234567))) {
            Clear-Ws
            foreach ($a in $wsArchives) { New-WsArchive $a[0] $a[1] $day }
            $made = Add-WorldStarter -GameDir (Join-Path $wsGame 'game_scarlett_master.exe') -Folder (Join-Path $wsCache 'textures-ahead') -Starter $wsList
            $t = $day.ToFileTimeUtc(); $f = Read-WsNotes $wsNotes
            Say ($made.Written -and $made.Archives -eq 3 -and $made.Things -eq 6 -and $f['levels.rpf'] -eq "5000/$t/3" -and $f['pack\one\one.rpf'] -eq "7000/$t/2" -and $f['packs.rpf'] -eq "9000/$t/1" -and $f['numbers'] -eq 6 -and -not [IO.File]::Exists([IO.Path]::ChangeExtension($wsNotes, 'new'))) "all three archives are in the notes with the time of the player's own files ($($day.ToString('yyyy-MM-dd')))"
        }
        # Notes that are there stay as they are, to the byte.
        $before = [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsNotes)); New-WsArchive 'levels.rpf' 5000 ([datetime]::UtcNow)
        $made = Add-WorldStarter -GameDir $wsGame -Folder (Join-Path $wsCache 'textures-ahead') -Starter $wsList
        Say (-not $made.Written -and $made.Why -eq 'own' -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsNotes)) -ceq $before) 'whoever has notes keeps them'
        # Another size, and one that is not there: only the third is left.
        Clear-Ws; New-WsArchive 'levels.rpf' 5001 $day; [IO.File]::Delete((Join-Path $wsGame 'packs.rpf'))
        $made = Add-WorldStarter -GameDir $wsGame -Folder (Join-Path $wsCache 'textures-ahead') -Starter $wsList
        $f = Read-WsNotes $wsNotes
        Say ($made.Written -and $made.Archives -eq 1 -and $made.Things -eq 2 -and $f.Count -eq 2 -and $f['pack\one\one.rpf'] -and ($made.LeftOut -join ',') -eq 'levels.rpf,packs.rpf') 'an archive of another size and one that is not there are left out'
        $log = [IO.File]::ReadAllText((Join-Path $wsCache 'textures-ahead\archives\starter.log'))
        Say ($log -match 'levels\.rpf, packs\.rpf' -and -not $log.Contains($wsDir)) 'the log line names them and no folder of the player''s'
        Clear-Ws; [IO.File]::Delete((Join-Path $wsGame 'pack\one\one.rpf'))
        $made = Add-WorldStarter -GameDir $wsGame -Folder (Join-Path $wsCache 'textures-ahead') -Starter $wsList
        Say (-not $made.Written -and $made.Why -eq 'none_fits' -and -not [IO.Directory]::Exists($wsCache)) 'where nothing fits nothing is written'
        # A list that is not whole, or not there, and a game that runs.
        foreach ($a in $wsArchives) { New-WsArchive $a[0] $a[1] $day }
        $whole = [IO.File]::ReadAllBytes($wsList); $harmed = Join-Path $wsDir 'harmed.bin'
        $came = @(foreach ($kind in 'missing', 'empty', 'half', 'letters', 'sum', 'length', 'inside', 'name', 'head') {
                [IO.File]::Delete($harmed); $b = [byte[]]$whole.Clone()
                switch ($kind) {
                    'empty' { [IO.File]::WriteAllBytes($harmed, [byte[]]@()) }
                    'half' { [IO.File]::WriteAllBytes($harmed, [byte[]]($whole[0..([int]($whole.Length * 0.6))])) }
                    'letters' { $b[14] = 2; [IO.File]::WriteAllBytes($harmed, $b) }
                    'sum' { $b[20] = $b[20] -bxor 1; [IO.File]::WriteAllBytes($harmed, $b) }
                    'length' { $b[16] = $b[16] -bxor 1; [IO.File]::WriteAllBytes($harmed, $b) }
                    'inside' { $b[60] = $b[60] -bxor 0x55; [IO.File]::WriteAllBytes($harmed, $b) }
                    'name' { Write-WsList $harmed { param($x) $x[30] = 46; $x[31] = 46; $x[32] = 92 } }
                    'head' { Write-WsList $harmed { param($x) $x[8] = 9 } }
                }
                $made = Add-WorldStarter -GameDir $wsGame -Folder (Join-Path $wsCache 'textures-ahead') -Starter $harmed
                if ($made.Written -or -not $made.Why -or [IO.Directory]::Exists($wsCache)) { $kind }
            })
        Say ($came.Count -eq 0) "a list that is missing, cut off or damaged is as none$(if ($came.Count) { ": $($came -join ', ')" })"
        $made = Add-WorldStarter -GameDir $wsGame -Folder (Join-Path $wsCache 'textures-ahead') -Starter $wsList -GameRunning $true
        Say (-not $made.Written -and $made.Why -eq 'game' -and -not [IO.Directory]::Exists($wsCache)) 'nothing is written while the game runs'

        # The list beside the notes ($script:WorldStarterBeside): the player's own are never touched, a newer list takes the older one's place, and nothing is made twice.
        Clear-Ws; $wsGiven = Join-Path $wsCache 'textures-ahead\archives\given-rpf.bin'; $wsStore = Join-Path $wsCache 'textures-ahead'
        $script:WorldStarterBeside = $false
        [void](Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $wsList)
        $before = [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsNotes))
        $script:WorldStarterBeside = $true
        $one = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $wsList
        $f = Read-WsNotes $wsGiven
        Say ($one.Written -and $one.Things -eq 6 -and $f['numbers'] -eq 6 -and $f['levels.rpf'] -eq "5000/$($day.ToFileTimeUtc())/3" -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsNotes)) -ceq $before) 'who has notes gets the list beside them, and the notes stay to the byte'
        $two = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $wsList
        New-WsArchive 'packs.rpf' 9000 ($day.AddDays(1)); $three = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $wsList
        $f = Read-WsNotes $wsGiven
        Say (-not $two.Written -and $two.Why -eq 'same' -and $three.Written -and $f['packs.rpf'] -eq "9000/$($day.AddDays(1).ToFileTimeUtc())/1") 'it is made again only when an archive has changed'
        $wsBlocks = @($wsBlocks[0..1]); $wsArchives = @($wsArchives[0..1]); $newer = Join-Path $wsDir 'newer.bin'; Write-WsList $newer
        $four = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $newer; $five = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $newer
        $f = Read-WsNotes $wsGiven
        Say ($four.Written -and $four.Archives -eq 2 -and -not $f['packs.rpf'] -and $five.Why -eq 'same') 'a newer list takes the place of the older one'
        $made = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $harmed
        $kept = [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsGiven)); $run = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $wsList -GameRunning $true
        Say (-not $made.Written -and $run.Why -eq 'game' -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsGiven)) -ceq $kept) 'a damaged list and a running game leave the one that is there'
        $b = [IO.File]::ReadAllBytes($wsGiven); $b[40] = $b[40] -bxor 1; [IO.File]::WriteAllBytes($wsGiven, $b)
        $again = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $newer
        Say ($again.Written -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsGiven)) -ceq $kept) 'one that is damaged and as long as before is made again'
        $script:WorldStarterBeside = $false
        $off = Add-WorldStarter -GameDir $wsGame -Folder $wsStore -Starter $wsList
        Say ($off.Why -eq 'own' -and -not [IO.File]::Exists($wsGiven) -and -not [IO.File]::Exists([IO.Path]::ChangeExtension($wsGiven, 'txt')) -and [Convert]::ToBase64String([IO.File]::ReadAllBytes($wsNotes)) -ceq $before) 'switched off again, all is as in 4.2.1'
    } finally { $script:WorldStarterBeside = $besideWas }

    # Where the launcher asks: only with the tick, and only for the question with a choice.
    $asked = & {
        function Add-WorldStarter { param([string]$GameDir, [string]$Folder, [string]$Starter, [bool]$GameRunning) $script:wsAsked += "$GameDir|$Folder" }
        $script:wsAsked = @()
        $place = @{ Cache = $wsCache }; $none = Join-Path $wsDir 'no such program.exe'
        foreach ($c in @('state', $true, $false, 25), @('state', $true, $true, 0), @('state', $false, $true, 25), @('check', $true, $true, 25), @('delete', $true, $true, 25), @('state', $true, $true, 25)) {
            try { [void](Invoke-TexturesAheadCommand -ExePath $none -GameExe 'G:\x.exe' -Action $c[0] -WithChoice:$c[1] -WorldOn:$c[2] -WorldGB $c[3] -Place $place) } catch { }
            $script:wsAsked += '-'
        }
        try { [void](Start-TexturesAheadJob -ExePath $none -GameExe 'G:\x.exe' -Folder 'F:\store') } catch { }
        $script:wsAsked += '-'
        try { [void](Start-TexturesAheadJob -ExePath $none -GameExe 'G:\x.exe' -Folder 'F:\store' -WorldOn -WorldGB 25) } catch { }
        $script:wsAsked -join ' '
    }
    Say ($asked -ceq "- - - - - G:\x.exe|$wsCache\textures-ahead - - G:\x.exe|F:\store") "without the world's tick, at PLAY, at --check and --delete nobody asks for the list ($asked)"
    # PLAY is pressed while the list is made: that is made all the same, and Native's program is not asked any more. (The stand-in says it was asked by making a file.)
    $askedFile = Join-Path $wsDir 'asked.txt'
    $shell = (Get-Process -Id $PID).Path
    $prefix = @('-NoProfile', '-Command', "[IO.File]::WriteAllText('$askedFile', 'x')", '#')
    $came = & {
        function Add-WorldStarter { param([string]$GameDir, [string]$Folder, [string]$Starter, [bool]$GameRunning) if ($script:wsPlays) { $hold['Ended'] = $true } }
        foreach ($script:wsPlays in $true, $false) {
            [IO.File]::Delete($askedFile)
            $hold = [hashtable]::Synchronized(@{ Proc = $null; Ended = $false })
            $got = Invoke-TexturesAheadCommand -ExePath $shell -GameExe 'G:\x.exe' -Action 'state' -WithChoice -WorldOn -WorldGB 25 -PrefixArgs $prefix -Place @{ Cache = $wsCache } -TimeoutMs 30000 -Hold $hold
            "$([IO.File]::Exists($askedFile))/$($got.StdErr -eq 'the game starts')"
        }
    }
    Say (($came -join ' ') -ceq 'False/True True/False') "PLAY while the list is made: the long question does not begin after it (got $($came -join ' '))"
    if ($stopForGameAst) {
        $held = & {
            . ([scriptblock]::Create($stopForGameAst.Extent.Text))
            $script:TxJob = $null
            foreach ($asks in $true, $false) { $script:TxHold = @{ Proc = $null; Asks = $asks; Ended = $false }; Stop-TexturesAheadForGame; [string]$script:TxHold['Ended'] }
        }
        Say (($held -join ' ') -ceq 'True False') 'PLAY says so while the world is asked for, and only then'
    }
    $shipped = Join-Path $scripts 'world-starter.bin'
    if ([IO.File]::Exists($shipped)) {
        $why = ''; try { $n = [BitConverter]::ToUInt32((Read-WorldStarter $shipped), 0) } catch { $n = 0; $why = $_.Exception.Message }
        Say ($n -gt 0) "the shipped list is whole ($n archives$why)"
    } else { Write-Host 'note: scripts\world-starter.bin is not there; all goes on without it' }
} finally {
    try { if ([IO.Directory]::Exists($wsDir)) { [IO.Directory]::Delete($wsDir, $true) } } catch { }
}

# "Less room": the pieces lie packed on the drive
$pkAll = $script:TexturesAheadPackedAllGB
$pkDir = Join-Path ([IO.Path]::GetTempPath()) ('tx-packed-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$pkIni = @{ textures_ahead_packed = '1'; textures_ahead_on = '1' }
$pkName = 'XIAOHU_NATIVE_TEXTURES_AHEAD_PACKED'
try {
    $script:TexturesAheadPackedAllGB = 0
    [void][IO.Directory]::CreateDirectory((Join-Path $pkDir 'packed'))
    $pkOff = Get-TexturesAheadRunEnv -LauncherIni $pkIni -StoreOn $true -Folder $pkDir
    Say ($pkOff.Count -eq 0 -and -not (Resolve-TexturesAheadSavedPacked $pkIni) -and (Get-TexturesAheadAllGB $true) -eq 139) 'as long as nobody has measured it "Less room" is not there: no word of it to the game, whatever stands in launcher.ini'
    $pkPlain = New-TexturesAheadStartInfo -ExePath 'C:\x.exe' -Arguments 'textures-ahead g --gb 20' -Action 'prepare'
    $pkWith = New-TexturesAheadStartInfo -ExePath 'C:\x.exe' -Arguments 'textures-ahead g --gb 20' -Action 'prepare' -Packed
    Say (-not $pkPlain.EnvironmentVariables.ContainsKey($pkName) -and $pkWith.EnvironmentVariables[$pkName] -eq '1') 'the program hears of it only where it was chosen'

    $script:TexturesAheadPackedAllGB = 70
    Say ((Get-TexturesAheadAllGB $true) -eq 70 -and (Get-TexturesAheadAllGB) -eq 139 -and (Resolve-TexturesAheadSavedPacked $pkIni) -and -not (Resolve-TexturesAheadSavedPacked @{}) -and -not (Resolve-TexturesAheadSavedPacked $null)) 'measured, it is there, and off until the player chooses it'
    $pkChosen = Get-TexturesAheadRunEnv -LauncherIni $pkIni -StoreOn $true
    $pkLeft = Get-TexturesAheadRunEnv -LauncherIni @{} -StoreOn $true -Folder $pkDir
    $pkNone = Get-TexturesAheadRunEnv -LauncherIni @{} -StoreOn $true -Folder (Join-Path $pkDir 'none')
    $pkNoStore = Get-TexturesAheadRunEnv -LauncherIni $pkIni -StoreOn $false -Folder $pkDir
    Say ($pkChosen.Count -eq 1 -and $pkChosen[$pkName] -eq '1' -and $pkLeft[$pkName] -eq '1' -and $pkNone.Count -eq 0 -and $pkNoStore.Count -eq 0) 'the game looks for packed pieces where they were chosen or are there, and only with the store on'

    [IO.File]::WriteAllBytes((Join-Path $pkDir 'part-000.bin'), (New-Object byte[] 5000))
    [IO.File]::WriteAllBytes((Join-Path $pkDir 'packed\part-000.bin'), (New-Object byte[] 2000))
    [IO.File]::WriteAllText((Join-Path $pkDir 'packed\plan.txt'), "done 0`n")
    $pkQuick = Get-TexturesAheadLocalInfo -Folder $pkDir -DriveFreeBytes { 60GB }
    $pkRoom = Get-TexturesAheadLocalInfo -Folder $pkDir -DriveFreeBytes { 60GB } -Packed
    Say ($pkQuick.Bytes -eq 5000 -and $pkQuick.Beside -eq 2007 -and $pkRoom.Bytes -eq 2007 -and $pkRoom.Beside -eq 5000 -and $pkQuick.HasData -and $pkRoom.HasData) 'what lies there of each kind is counted by itself'
    Say ((Get-TexturesAheadPlanWord (Get-TexturesAheadKindFolder $pkDir $true)) -eq 'open' -and (Get-TexturesAheadPlanWord (Get-TexturesAheadKindFolder $pkDir)) -eq '') 'each kind has a plan.txt of its own'
    # 60 GB free: 70 GB do not fit, but what lies there the other way makes room.
    $pkAsk = @{ Mode = 'everything'; GameDir = 'G:\g'; ExePath = 'C:\x.exe'; Packed = $true }
    $pkNo = Test-TexturesAheadCanStart @pkAsk -LocalInfo @{ Bytes = 0L; Beside = 0L; Free = 60GB; Drive = 'ssd' }
    $pkYes = Test-TexturesAheadCanStart @pkAsk -LocalInfo @{ Bytes = 0L; Beside = 139GB; Free = 60GB; Drive = 'ssd' }
    Say (-not $pkNo.Ok -and $pkNo.Why -eq 'no_space' -and $pkYes.Ok -and $pkYes.PlannedBytes -eq 70GB) 'the room of what goes counts as room'
    $pkState = ConvertFrom-TexturesAheadLine '{"ahead":"state","state":"none","bytes":0,"pieces":0,"planned":1,"free":2,"needs":1,"fits":true,"drive":"ssd","folder":"C:\\c","beside":149250113536}'
    Say ($pkState.Beside -eq 149250113536 -and (ConvertFrom-TexturesAheadLine '{"ahead":"state","state":"none"}').Beside -eq 0) 'the state says what lies there the other way'
} finally {
    $script:TexturesAheadPackedAllGB = $pkAll
    try { if ([IO.Directory]::Exists($pkDir)) { [IO.Directory]::Delete($pkDir, $true) } } catch { }
}
if ([IO.File]::Exists($guiPath)) {
    $pkStart = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Start-TexturesAhead' }, $true)
    Say ($pkStart.Extent.Text -match 'if \(-not \$Confirmed\) \{[\s\S]{0,300}\$besideStart -ge 256MB[\s\S]{0,60}''kind''' -and $guiSrcRaw -match 'x:Name="TxKindBox"[^>]+Visibility="Collapsed"' -and $script:TexturesAheadPackedAllGB -ge 0) 'nothing is made anew in the other kind without a question, and the row is hidden by itself'
}

# True on-disk bytes for prepared textures (orphan part-*.bin, unsealed tails, world, packed; excludes stop, asked.bin, and archives notes kept by --delete)
$dkDir = Join-Path ([IO.Path]::GetTempPath()) ('tx-disk-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
try {
    foreach ($sub in '', 'packed', 'world', 'archives') {
        [void][IO.Directory]::CreateDirectory($(if ($sub) { Join-Path $dkDir $sub } else { $dkDir }))
    }
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'part-000.bin'), (New-Object byte[] 4096))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'part-001.bin'), (New-Object byte[] 3000))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'stop'), (New-Object byte[] 123))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'asked.bin'), (New-Object byte[] 256))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'packed\part-000.bin'), (New-Object byte[] 1000))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'world\part-000.bin'), (New-Object byte[] 2000))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'archives\asked-rpf.bin'), (New-Object byte[] 500))
    $dkLoc = Get-TexturesAheadLocalInfo -Folder $dkDir -DriveFreeBytes { 80GB }
    Say ($dkLoc.Bytes -eq 7096 -and $dkLoc.Beside -eq 1000 -and $dkLoc.DiskBytes -eq 10096 -and $dkLoc.HasData) 'Get-TexturesAheadLocalInfo counts orphan parts, packed and world in DiskBytes while excluding stop, asked.bin and archives'
    Say ((Get-TexturesAheadShownBytes -StateBytes 4096 -LocalInfo $dkLoc) -eq 10096 -and (Get-TexturesAheadShownBytes -StateBytes 0 -LocalInfo $dkLoc) -eq 10096 -and (Get-TexturesAheadShownBytes -StateBytes 20000 -LocalInfo $dkLoc) -eq 20000 -and (Get-TexturesAheadShownBytes -StateBytes 4096 -LocalInfo @{ Bytes = 2000; Beside = 3000 }) -eq 5000 -and (Get-TexturesAheadShownBytes -StateBytes 4096 -LocalInfo $null) -eq 4096) 'Get-TexturesAheadShownBytes never under-reports actual on-disk bytes behind sealed index totals'
    [IO.Directory]::Delete($dkDir, $true)
    [void][IO.Directory]::CreateDirectory((Join-Path $dkDir 'world'))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'world\part-000.bin'), (New-Object byte[] 2000))
    $dkWorldOnly = Get-TexturesAheadLocalInfo -Folder $dkDir -DriveFreeBytes { 80GB }
    Say ($dkWorldOnly.Bytes -eq 0 -and $dkWorldOnly.DiskBytes -eq 2000 -and $dkWorldOnly.HasData) 'Get-TexturesAheadLocalInfo sets HasData when only world subfolder files exist'
    [IO.Directory]::Delete($dkDir, $true)
    [void][IO.Directory]::CreateDirectory((Join-Path $dkDir 'archives'))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'asked.bin'), (New-Object byte[] 256))
    [IO.File]::WriteAllBytes((Join-Path $dkDir 'archives\asked-rpf.bin'), (New-Object byte[] 500))
    $dkNotesOnly = Get-TexturesAheadLocalInfo -Folder $dkDir -DriveFreeBytes { 80GB }
    Say ($dkNotesOnly.Bytes -eq 0 -and $dkNotesOnly.DiskBytes -eq 0 -and -not $dkNotesOnly.HasData) 'Get-TexturesAheadLocalInfo keeps HasData false when only notes preserved by --delete remain'
} finally {
    try { if ([IO.Directory]::Exists($dkDir)) { [IO.Directory]::Delete($dkDir, $true) } } catch { }
}
if ([IO.File]::Exists($guiPath)) {
    $showTxDiskAst = $guiAst.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Show-TexturesAhead' }, $true)
    Say ($showTxDiskAst.Extent.Text -match 'Get-TexturesAheadShownBytes' -and $showTxDiskAst.Extent.Text -match '\$local\.HasData') 'Show-TexturesAhead displays true on-disk size via Get-TexturesAheadShownBytes and keeps Delete enabled for orphan data'
}

if ($bad -gt 0) { Write-Host "$bad FAILED"; exit 1 }
Write-Host "textures-ahead: all ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
