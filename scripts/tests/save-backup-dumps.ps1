# Test of the crash-dump cleanup beside the save backups (scripts\play-gta6-framegen.ps1).
#   pwsh -NoProfile -File scripts\tests\save-backup-dumps.ps1 [-Work <folder on an NTFS drive>]
# Makes all folders under -Work (default: E:\vt\tmp if present, else $env:TEMP), never touches real saves, and cleans up.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot '..\play-gta6-framegen.ps1')

if (-not $Work) {
    $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { $env:TEMP }
}
$root = Join-Path $Work ("save-backup-dumps-test-{0}-{1}" -f $PID, ([guid]::NewGuid().ToString('N').Substring(0, 8)))
$fails = 0
$createdLinks = New-Object 'System.Collections.Generic.List[string]'

function Check([bool]$ok, [string]$what) {
    if ($ok) { Write-Host "ok   $what" }
    else { Write-Host "FAIL $what"; $script:fails++ }
}

function New-SizedFile([string]$Path, [int]$Bytes, [DateTime]$UtcTime = [DateTime]::UtcNow) {
    $dir = Split-Path -Parent $Path
    if (-not (Test-Path -LiteralPath $dir)) { $null = New-Item -ItemType Directory -Force -Path $dir }
    $buf = New-Object byte[] $Bytes
    [IO.File]::WriteAllBytes($Path, $buf)
    [IO.File]::SetLastWriteTimeUtc($Path, $UtcTime)
}

function New-FakeBackup([string]$BackupRoot, [string]$Name, [int]$SaveBytes = 4096) {
    $dir = Join-Path $BackupRoot $Name
    New-SizedFile (Join-Path $dir 'saves\slot1.bin') $SaveBytes
    return $dir
}

function New-Junction([string]$LinkPath, [string]$TargetPath) {
    $null = cmd /c mklink /J "`"$LinkPath`"" "`"$TargetPath`"" 2>&1
    if ($LASTEXITCODE -ne 0) { throw "mklink /J failed for $LinkPath -> $TargetPath" }
    $script:createdLinks.Add($LinkPath)
}

try {
    $null = New-Item -ItemType Directory -Force -Path $root

    $now = [DateTime]::new(2026, 12, 22, 18, 0, 0)
    $inv = [Globalization.CultureInfo]::InvariantCulture

    # 2. Old backups with temp\: remove ONLY *.dmp inside launcher backups' temp\, bounded per start.
    $oldRoot = Join-Path $root 'old-temp'
    $ob1 = New-FakeBackup $oldRoot '7952987A-20261220-100000-before-nvidia' 1024
    $ob2 = New-FakeBackup $oldRoot '7952987A-20261219-100000-before-nvidia' 1024
    $obRenamed = New-FakeBackup $oldRoot '7952987A-20261218-100000-before-nvidia-custom' 1024
    $obLinkedTemp = New-FakeBackup $oldRoot '7952987A-20261217-100000-before-nvidia' 1024
    $decoyTemp = Join-Path $root 'decoy-temp'
    New-SizedFile (Join-Path $decoyTemp 'keep-outside.dmp') 4096
    New-Junction (Join-Path $obLinkedTemp 'temp') $decoyTemp

    New-SizedFile (Join-Path $ob1 'temp\a.dmp') 5000
    New-SizedFile (Join-Path $ob1 'temp\b.DMP') 6000
    New-SizedFile (Join-Path $ob1 'temp\sub\c.dmp') 7000
    New-SizedFile (Join-Path $ob1 'temp\notes.txt') 123
    New-SizedFile (Join-Path $ob1 'temp\keep.dmp.bak') 456
    New-SizedFile (Join-Path $ob1 'saves\not-temp.dmp') 999
    New-SizedFile (Join-Path $ob2 'temp\d.dmp') 8000
    New-SizedFile (Join-Path $ob2 'temp\e.dmp') 9000
    New-SizedFile (Join-Path $obRenamed 'temp\player.dmp') 4000

    $pass1 = Clear-OldBackupTempDumps -BackupRoot $oldRoot -MaxFiles 3 -MaxBackupsScanned 10 -MaxMilliseconds 5000
    Check ($pass1.DeletedCount -eq 3 -and $pass1.HitLimit) ("bounded pass 1 deleted exactly 3 dumps (got $($pass1.DeletedCount))")
    $pass2 = Clear-OldBackupTempDumps -BackupRoot $oldRoot -MaxFiles 3 -MaxBackupsScanned 10 -MaxMilliseconds 5000
    Check ($pass2.DeletedCount -eq 2 -and -not $pass2.HitLimit) ("pass 2 finished remaining 2 dumps (got $($pass2.DeletedCount))")
    Check (($pass1.DeletedBytes + $pass2.DeletedBytes) -eq (5000 + 6000 + 7000 + 8000 + 9000)) 'exact dump bytes accounted'
    Check (Test-Path -LiteralPath (Join-Path $ob1 'temp')) 'temp directory itself kept'
    Check (Test-Path -LiteralPath (Join-Path $ob1 'temp\notes.txt')) 'non-dmp file in backup temp kept'
    Check (Test-Path -LiteralPath (Join-Path $ob1 'temp\keep.dmp.bak')) '.dmp.bak file in backup temp kept'
    Check (Test-Path -LiteralPath (Join-Path $ob1 'saves\not-temp.dmp')) 'dmp outside temp folder kept'
    Check (Test-Path -LiteralPath (Join-Path $obRenamed 'temp\player.dmp')) 'dmp in player-renamed backup kept'
    Check (Test-Path -LiteralPath (Join-Path $decoyTemp 'keep-outside.dmp')) 'temp junction target dmp untouched'

    # 3. Live temp folder: keep newest 5 *.dmp, never touch any other file.
    $liveData = Join-Path $root 'live-data'
    $liveTemp = Join-Path $liveData 'temp'
    $baseUtc = [DateTime]::new(2026, 12, 22, 12, 0, 0, [DateTimeKind]::Utc)
    for ($i = 1; $i -le 8; $i++) {
        New-SizedFile (Join-Path $liveTemp ("crash-{0:00}.dmp" -f $i)) (1000 * $i) ($baseUtc.AddMinutes($i))
    }
    New-SizedFile (Join-Path $liveTemp 'session.log') 777 ($baseUtc.AddDays(-30))
    New-SizedFile (Join-Path $liveTemp 'keep.dmp.bak') 888 ($baseUtc.AddDays(-30))
    New-SizedFile (Join-Path $liveTemp 'sub\info.txt') 999 ($baseUtc.AddDays(-30))

    $liveRes = Clear-LiveTempDumps -LiveDataDir $liveData -KeepNewest 5
    Check ($liveRes.DeletedCount -eq 3) ("live temp removed 3 oldest dumps (got $($liveRes.DeletedCount))")
    Check ($liveRes.DeletedBytes -eq (1000 + 2000 + 3000)) ("live temp bytes exact (got $($liveRes.DeletedBytes))")
    $oldestGone = (-not (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-01.dmp'))) -and
                  (-not (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-02.dmp'))) -and
                  (-not (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-03.dmp')))
    $newestKept = (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-04.dmp')) -and
                  (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-05.dmp')) -and
                  (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-06.dmp')) -and
                  (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-07.dmp')) -and
                  (Test-Path -LiteralPath (Join-Path $liveTemp 'crash-08.dmp'))
    Check ($oldestGone -and $newestKept) 'live temp kept newest 5 dumps and deleted oldest 3'
    Check ((Test-Path -LiteralPath (Join-Path $liveTemp 'session.log')) -and
           (Test-Path -LiteralPath (Join-Path $liveTemp 'keep.dmp.bak')) -and
           (Test-Path -LiteralPath (Join-Path $liveTemp 'sub\info.txt'))) 'live temp never touched non-dmp files'

    # Live temp as junction must never be traversed.
    $liveLinkData = Join-Path $root 'live-link-data'
    $null = New-Item -ItemType Directory -Force -Path $liveLinkData
    $decoyLive = Join-Path $root 'decoy-live'
    for ($i = 1; $i -le 7; $i++) { New-SizedFile (Join-Path $decoyLive ("d{0}.dmp" -f $i)) 1024 ($baseUtc.AddMinutes($i)) }
    New-Junction (Join-Path $liveLinkData 'temp') $decoyLive
    $linkLiveRes = Clear-LiveTempDumps -LiveDataDir $liveLinkData -KeepNewest 5
    Check ($linkLiveRes.DeletedCount -eq 0 -and (Get-ChildItem -LiteralPath $decoyLive -File).Count -eq 7) 'live temp junction untouched'

    # 4. Summary line: empty when nothing cleared, one plain line with count and freed space when cleared.
    Check ((Format-SaveCleanupSummary -OldTempDumps 0 -LiveTempDumps 0 -TotalBytes 0) -eq '') 'empty summary when nothing cleared'
    $s1 = Format-SaveCleanupSummary -OldTempDumps 1 -LiveTempDumps 0 -TotalBytes (2 * 1MB)
    Check ($s1 -eq 'Cleared 1 old crash dump (2.0 MB freed).') ("singular summary: $s1")
    $s2 = Format-SaveCleanupSummary -OldTempDumps 2 -LiveTempDumps 3 -TotalBytes ([int64](1.5 * 1GB))
    Check ($s2 -eq 'Cleared 5 old crash dumps (1.5 GB freed).') ("combined summary: $s2")

    # End-to-end Invoke-SaveBackupMaintenance produces one plain summary line and nothing on second clean run.
    $e2eRoot = Join-Path $root 'e2e-backups'
    $e2eLive = Join-Path $root 'e2e-live'
    $b1 = New-FakeBackup $e2eRoot '7952987A-20261222-170000-before-nvidia' 4096
    $b2 = New-FakeBackup $e2eRoot '7952987A-20261222-171000-before-nvidia' 4096
    $b3 = New-FakeBackup $e2eRoot '7952987A-20261222-172000-before-nvidia' 4096
    New-SizedFile (Join-Path $b2 'temp\old.dmp') 10240
    for ($i = 1; $i -le 6; $i++) { New-SizedFile (Join-Path $e2eLive ("temp\live-{0}.dmp" -f $i)) 2048 ($baseUtc.AddMinutes($i)) }

    $m1 = Invoke-SaveBackupMaintenance -BackupRoot $e2eRoot -LiveDataDir $e2eLive -KeepLiveDumps 5
    Check ($m1.OldTempDumps -eq 1 -and $m1.LiveTempDumps -eq 1) 'end to end: one old and one live dump cleared'
    Check ($m1.Summary -match '^Cleared 2 old crash dumps \(.+ freed\)\.$') ("end-to-end summary line: $($m1.Summary)")
    $m2 = Invoke-SaveBackupMaintenance -BackupRoot $e2eRoot -LiveDataDir $e2eLive -KeepLiveDumps 5
    Check ($m2.Summary -eq '') 'second clean run produces no summary line'

    # No number of starts removes a backup: 40 of one day, the first the only one with a save.
    $manyRoot = Join-Path $root 'many'
    for ($i = 0; $i -lt 40; $i++) { $null = New-FakeBackup $manyRoot ('7952987A-{0}-before-nvidia' -f $now.AddMinutes($i).ToString('yyyyMMdd-HHmmss', $inv)) $(if ($i) { 0 } else { 4096 }) }
    for ($i = 0; $i -lt 5; $i++) { $null = Invoke-SaveBackupMaintenance -BackupRoot $manyRoot -LiveDataDir $e2eLive }
    Check (@(Get-ChildItem -LiteralPath $manyRoot -Directory).Count -eq 40) 'no backup is ever deleted'

    # The oldest backup's dump is reached though 39 newer ones have an empty temp folder.
    foreach ($d in Get-ChildItem -LiteralPath $manyRoot -Directory) { $null = New-Item -ItemType Directory -Force -Path (Join-Path $d.FullName 'temp') }
    $oldest = (Get-ChildItem -LiteralPath $manyRoot -Directory | Sort-Object Name | Select-Object -First 1).FullName
    New-SizedFile (Join-Path $oldest 'temp\last.dmp') 1024
    $null = Clear-OldBackupTempDumps -BackupRoot $manyRoot -MaxMilliseconds 0
    Check (-not (Test-Path -LiteralPath (Join-Path $oldest 'temp\last.dmp'))) 'a dump behind many cleared backups is reached'

    # 5. The backup after play: off, its digest, and that it is whole or says that it is not.
    Check (-not (Test-AfterPlayBackupEnabled '' '')) 'the backup after play is off by default'
    Check ((Test-AfterPlayBackupEnabled '1' '') -and (Test-AfterPlayBackupEnabled '' 'on') -and -not (Test-AfterPlayBackupEnabled '0' '1')) 'either name turns it on, and the first one wins'

    $closeData = Join-Path $root 'close-data'
    $closeOut = Join-Path $root 'close-out'
    $null = New-Item -ItemType Directory -Force -Path $closeOut
    $names = { @(Get-ChildItem -LiteralPath $closeOut -Directory | ForEach-Object { $_.Name -replace '^7952987A-\d{8}-\d{6}-', '' } | Sort-Object) }
    $slot = Join-Path $closeData '7952987A\saves\1\slot.bin'
    Check ((Get-SaveTreeDigest -DataDir $closeData) -eq '') 'no saves have an empty digest'
    New-SizedFile $slot 128
    New-SizedFile (Join-Path $closeData '7952987A\storage\meta.bin') 64
    [IO.File]::WriteAllText($slot, 'save-v1')
    $d1 = Get-SaveTreeDigest -DataDir $closeData
    Check ($d1.Length -eq 64) 'the digest of saves is a SHA-256'

    $close = @{ DataDir = $closeData; Root = $closeOut; PreviousDigest = $d1; IsRunning = { $false } }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $still = New-CloseBackup -DataDir $closeData -Root $closeOut -Seconds 0.3 -IsRunning { $true }
    Check ($still.Skipped -like '*still running*' -and $clock.Elapsed.TotalSeconds -lt 2 -and -not (& $names)) 'none is made while a game runs, and nobody waits long for that'
    Check ((New-CloseBackup @close).Same -and -not (& $names)) 'saves that did not change are not copied twice'
    [IO.File]::WriteAllText($slot, 'save-v2')
    Check ((New-CloseBackup @close -MostBytes 10).Skipped -and (New-CloseBackup @close -FreeBytes 1MB).Skipped -and -not (& $names)) 'none is made of too much, or without room for it'

    $under = $null
    $first = New-CloseBackup @close -AfterCopy { param($try, $folder) $script:under = Split-Path -Leaf $folder }
    Check ($under -like '*-after-play-incomplete' -and $first.Folder -like '*-after-play' -and [IO.File]::ReadAllText((Join-Path $first.Folder 'saves\1\slot.bin')) -eq 'save-v2') 'changed saves are copied, and the copy has its name only once it is whole'

    # The saves change during the first try: that copy stays, as an unfinished one, and the second try is whole.
    $second = New-CloseBackup @close -Seconds 30 -AfterCopy { param($try, $folder) if ($try -eq 1) { [IO.File]::WriteAllText($slot, 'save-v3') } }
    Check ($second.Folder -and [IO.File]::ReadAllText((Join-Path $second.Folder 'saves\1\slot.bin')) -eq 'save-v3') 'saves that changed under the copy are copied again'
    # They change during every try: none passes for whole, and no more tries are made when the time is over.
    $never = New-CloseBackup @close -Seconds 0 -AfterCopy { param($try, $folder) [IO.File]::WriteAllText($slot, [guid]::NewGuid().ToString()) }
    $all = & $names
    Check ($never.Skipped -like '*changed*' -and @($all -notlike '*-incomplete*').Count -eq 2 -and @($all -like '*-incomplete*').Count -eq 2) "a copy that is not whole says so in its name ($($all -join ', '))"
    # One that stops in the middle (here at a save that cannot be read) keeps that name too.
    [IO.File]::WriteAllText($slot, 'save-v4')
    $held = [IO.File]::Open($slot, 'Open', 'ReadWrite', 'None')
    try { $stopped = New-CloseBackup @close } finally { $held.Dispose() }
    $all = & $names
    Check ($stopped.Skipped -and @($all -notlike '*-incomplete*').Count -eq 2) "a copy that is cut short never passes for a whole one ($($all -join ', '))"
    Check ([IO.File]::ReadAllText((Join-Path $first.Folder 'saves\1\slot.bin')) -eq 'save-v2' -and [IO.File]::ReadAllText($slot) -eq 'save-v4') 'the earlier copies and the saves are as they were'
} finally {
    # Remove junctions first without recursing into targets.
    for ($i = $createdLinks.Count - 1; $i -ge 0; $i--) {
        $lp = $createdLinks[$i]
        if (Test-Path -LiteralPath $lp) {
            try { [IO.Directory]::Delete($lp, $false) } catch { }
        }
    }
    if (Test-Path -LiteralPath $root) {
        Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
    }
}

if ($fails) {
    Write-Host "$fails check(s) failed"
    exit 1
}
Write-Host 'all checks passed'
exit 0
