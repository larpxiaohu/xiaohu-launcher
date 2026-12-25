# Test of saves, homes and backups under paths of more than 260 characters (scripts\launch-checks.ps1 and
# scripts\play-gta6-framegen.ps1).
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\long-paths.ps1 [-Work <folder on an NTFS drive>]
# It tells something only in Windows PowerShell on a PC where long paths are not switched on in Windows (the default;
# LongPathsEnabled is 0 or not there): with them on, plain paths work too, and the first line says so.
# Makes all folders under -Work (default: E:\vt\tmp if present, else $env:TEMP), never touches real saves, and cleans up.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'

$scripts = Split-Path -Parent $PSScriptRoot
. (Join-Path $scripts 'launch-checks.ps1')
. (Join-Path $scripts 'play-gta6-framegen.ps1')

if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { $env:TEMP } }
$root = Join-Path $Work "long-paths-test-$PID"
$fails = 0
function Check([bool]$ok, [string]$what) {
    if ($ok) { Write-Host "ok   $what" } else { Write-Host "FAIL $what"; $script:fails++ }
}
function Put([string]$Path, [string]$Text) {
    $null = [IO.Directory]::CreateDirectory("\\?\$($Path.Substring(0, $Path.LastIndexOf('\')))")
    [IO.File]::WriteAllText("\\?\$Path", $Text)
}
function Grow([string]$Path, [int]$To) {
    while ($Path.Length + 2 -le $To) { $Path += '\' + ('d' * [Math]::Min(30, $To - $Path.Length - 1)) }
    return $Path
}

$names = 'XIAOHU_HOME', 'VICTORY_HOME', 'XIAOHU_DATA_DIR', 'VICTORY_DATA_DIR', 'XIAOHU_CACHE_DIR', 'LOCALAPPDATA'
$before = @{}
foreach ($n in $names) { $before[$n] = [Environment]::GetEnvironmentVariable($n) }
try {
    $far = Grow "$root\far" 300
    Put "$far\there" 'x'
    Write-Host "plain long paths $(if ([IO.File]::Exists("$far\there")) { 'WORK here: this run proves little' } else { 'do not work here' }) (PowerShell $($PSVersionTable.PSVersion))"

    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $null) }
    $env:LOCALAPPDATA = "$root\local"
    $slot = '7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~f3ad35e1a05a7da0\v12\manifest'
    foreach ($length in 105, 125, 200, 246, 255, 300) {
        $data = Grow "$root\d$length" $length
        Put "$data\$slot" 'mine'
        Put "$data\00000000\saves\1\slot.bin" 'zero'
        Put "$data\7952987A\save-backups\saves-backup-20261220-101010.zip" 'zip'
        $to = Grow "$root\t$length" $length
        $null = [IO.Directory]::CreateDirectory("\\?\$to")
        $got = New-StartBackup -DataDir $data -Root $to
        $copy = "\\?\$($got.Folder)\$($slot.Substring(9))"
        Check ($data.Length -eq $length -and -not $got.Skipped -and $got.Files -eq 2 -and $got.Bad -eq 0 -and $got.Other -eq 0 -and $got.Kept -eq 1 -and [IO.File]::Exists($copy) -and [IO.File]::Exists("\\?\$to\7952987A-imports\saves-backup-20261220-101010.zip")) "saves in a folder of $length characters are backed up into one as long ($($got.Skipped))"
        $low = New-StartBackup -DataDir $data -Root $to -FreeBytes 1000
        Check ([bool]$low.Skipped -and (Get-FolderFreeBytes $to) -gt 0) "the room is asked for there too ($length)"
        $null = [IO.Directory]::CreateDirectory("\\?\$data\7952987A\saves\1\v2.new")
        Check (Test-SaveCommitInFlight -SavesDir "$data\7952987A\saves") "a save being written is seen there ($length)"
    }
    # The old folder has saves; the long one was played from, so it is the one.
    Put "$root\local\victory\data\7952987A\saves\slot.bin" 'old'
    foreach ($length in 200, 255, 300) {
        $appHome = Grow "$root\h$length" $length
        $env:XIAOHU_HOME = $appHome
        Put "$appHome\data\7952987A\saves\slot.bin" 'imported'
        Check ((Get-GameDataDir $null $root) -eq "$root\local\victory\data") "nobody played from the folder of $length characters yet"
        Put "$appHome\data\.game-7952987A-in-use" '1'
        Check ((Get-GameDataDir $null $root) -eq "$appHome\data") "a folder of $length characters that was played from is not passed over"
        $env:XIAOHU_HOME = $null
        # And as the old one: its saves are not out of sight.
        $env:VICTORY_HOME = $appHome
        $env:XIAOHU_HOME = "$root\new"
        Check ((Get-GameDataDir $null $root) -eq "$appHome\data" -and (Resolve-AppHome $null $root).Note) "saves in the old folder of $length characters are seen"
        $env:VICTORY_HOME = $null; $env:XIAOHU_HOME = $null
    }
    # A path pasted with a backslash at its end, or two in it: the same folder (it gave an empty backup, said to be good).
    foreach ($length in 60, 105, 200, 300) {
        $data = Grow "$root\e$length" $length
        Put "$data\$slot" 'mine'
        Put "$data\00000000\saves\1\slot.bin" 'zero'
        $to = Grow "$root\u$length" $length
        $null = [IO.Directory]::CreateDirectory("\\?\$to")
        foreach ($as in "$data\", "$data\\", "\\?\$data\", $data.Insert($data.LastIndexOf('\'), '\')) {
            $size = Get-SaveBackupBytes $as
            $got = Backup-GameSaves -DataDir $as -Destination "$to\of-$([array]::IndexOf(@("$data\", "$data\\", "\\?\$data\"), $as))\" -KeptRoot "$to\"
            Check ($size -eq 8 -and (Test-ZeroIdSaves $as) -and $got.Files -eq 2 -and $got.Bad -eq 0) "saves of $length characters are backed up from $($as.Substring(0, 8))...$($as.Substring($as.Length - 4)) ($($got.Files) files, $size bytes)"
        }
        $got = New-StartBackup -DataDir "$data\" -Root "$to\"
        Check (-not $got.Skipped -and $got.Files -eq 2 -and [IO.File]::Exists("\\?\$($got.Folder)\$($slot.Substring(9))")) "and before a start ($length; $($got.Skipped))"
        $env:XIAOHU_DATA_DIR = "`"$data\`""
        Check ((Get-GameDataDir $null $root) -ceq $data) "the data folder is named without the backslash ($length)"
        $env:XIAOHU_DATA_DIR = $null
    }
    # A folder with brackets in its name is a folder like another.
    $data = "$root\data [v3]"; $to = "$root\backups [v3] a[b"
    Put "$data\$slot" 'mine'
    Put "$data\7952987A\save-backups\saves-backup-20261220-101010.zip" 'zip'
    $got = New-StartBackup -DataDir $data -Root (Find-BackupRoot @($to) @())
    Check (-not $got.Skipped -and $got.Files -eq 1 -and $got.Bad -eq 0 -and $got.Kept -eq 1 -and $got.Folder.StartsWith("$to\") -and [IO.File]::Exists("\\?\$($got.Folder)\$($slot.Substring(9))") -and [IO.File]::Exists("$to\7952987A-imports\saves-backup-20261220-101010.zip")) "saves are backed up between folders with brackets in their names ($($got.Skipped))"

    # Nothing copied is no backup, and leaves no folder that looks like one.
    $data = "$root\none"; $to = "$root\none-out"
    Put "$data\7952987A\temp\crash.dmp" 'dump'
    Put "$to\there" 'x'
    $got = New-StartBackup -DataDir $data -Root $to
    Check ([bool]$got.Skipped -and -not $got.Folder -and @([IO.Directory]::GetDirectories($to)).Count -eq 0) "a backup without a file in it is not called one ($($got.Skipped))"
    $got = New-StartBackup -DataDir $data -Root $to -Copy { param($From, $Dst) [IO.File]::WriteAllText("$Dst\half.log", 'x'); @{ Files = 0; Bad = 0; Other = 1; Kept = 0 } }
    Check ([bool]$got.Skipped -and @([IO.Directory]::GetDirectories($to, '*-incomplete')).Count -eq 1) 'nor one with nothing of the saves in it'

    # The backup folder in quotes, as cmd keeps them, relative, as a drive alone, and with slashes.
    $file = "$root\a-file"; Put $file 'x'
    $said = @(Find-BackupRoot @("`"$file`"", '') @("$root\second") 6>&1 | ForEach-Object { "$_" })
    Check ($said.Count -eq 2 -and $said[0].Contains("$file (") -and $said[1] -eq "$root\second") "one in quotes that cannot be used is said ($($said -join '; '))"
    $said = @(Find-BackupRoot @() @($file, "$root\second") 6>&1 | ForEach-Object { "$_" })
    Check (($said -join '|') -eq "$root\second") 'one the player did not name is passed over in silence'
    $was = [Environment]::CurrentDirectory
    try {
        [Environment]::CurrentDirectory = $root
        $got = Find-BackupRoot @('my-backups') @()
        Check ($got -eq "$root\my-backups" -and (Get-FolderFreeBytes $got) -gt 0) "a relative one is told as a whole path, and its drive is asked for room ($got)"
        Check ((Find-BackupRoot @("$($root.Replace('\', '/'))/slashes/") @()) -eq "$root\slashes") 'one with slashes too'
    } finally { [Environment]::CurrentDirectory = $was }

    $named = Grow "$root\b" 255
    $said = @(Find-BackupRoot @($named) @("$root\second") 6>&1 | ForEach-Object { "$_" })
    Check (($said -join '|') -eq $named) "a backup folder of 255 characters is taken ($($said.Count) lines)"
} finally {
    foreach ($n in $names) { [Environment]::SetEnvironmentVariable($n, $before[$n]) }
    if ([IO.Directory]::Exists($root)) { [IO.Directory]::Delete("\\?\$root", $true) }
}
if ($fails) { Write-Host "$fails check(s) FAILED"; exit 1 }
Write-Host 'all checks passed'
