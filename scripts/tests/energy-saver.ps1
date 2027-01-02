# The warning that Windows' energy saver holds the processor back (launch-checks.ps1).
#   pwsh -NoProfile -File scripts\tests\energy-saver.ps1 [-All]      (powershell 5.1 too)
# Nothing is started and nothing of Windows is changed. 1. Which mode is warned of. 2. The line, and only where it belongs.
# 3. The words, in every language. 4. Windows itself is asked once.
param([switch]$All)
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
$tree = Split-Path $scripts -Parent
. (Join-Path $scripts 'launch-checks.ps1')
$script:fails = 0; $script:count = 0
function Test-That($Ok, [string]$What) {
    $script:count++
    if (-not $Ok) { $script:fails++ }
    if ($All -or -not $Ok) { Write-Host "$(if ($Ok) { 'ok  ' } else { 'FAIL' }) $What" }
}

foreach ($c in @(@(-1, $false), @(0, $true), @(1, $true), @(2, $false), @(3, $false), @(4, $false), @(5, $false))) {
    Test-That ((Test-EnergySaverHolds $c[0] $false $false) -eq $c[1]) "mode $($c[0]), plugged in: $(if ($c[1]) { 'warned of' } else { 'nothing' })"
}
Test-That (-not (Test-EnergySaverHolds 0 $true $false)) 'on battery: the line about the battery is enough'
Test-That (-not (Test-EnergySaverHolds 1 $false $true)) 'a power mode the player picked: the line about it is enough'

$well = @{ RamMB = 32768; CommitMB = 65536; TotalCommitMB = 65536; PageDrives = @(); DataDrive = ''; GameDrive = ''; FreeMB = @{}; Hags = 'on'; OnBattery = $false; PowerSaver = $false; Cold = $false }
Test-That (@(Format-LaunchChecks $well $false 16384 $false '').Count -eq 0) 'readings without the word say nothing'
$held = $well.Clone(); $held.EnergySaver = $true
$lines = @(Format-LaunchChecks $held $false 16384 $false '')
Test-That ($lines.Count -eq 1 -and $lines[0]) 'one line where it is on'

$files = @(Get-ChildItem -LiteralPath (Join-Path $tree 'locales') -Filter '*.json')
$seen = @{}
foreach ($f in $files) {
    $text = [string]([IO.File]::ReadAllText($f.FullName, [Text.Encoding]::UTF8) | ConvertFrom-Json).messages.'launcher.power.energy_saver'
    Test-That ($text -and -not $seen.ContainsKey($text) -and $text -match 'Windows') "$($f.BaseName): has its own words"
    $seen[$text] = $true
    Test-That ((Get-LauncherText 'launcher.power.energy_saver' $EnergySaverEnglish @() $f.BaseName) -ceq $text) "$($f.BaseName): the launcher takes them"
    if ($f.BaseName -eq 'en') { Test-That ($text -ceq $EnergySaverEnglish) 'the English of the script is the one of the file' }
}
Test-That ($files.Count -eq 12) '12 languages'

$clock = [Diagnostics.Stopwatch]::StartNew(); $mode = Get-EffectivePowerMode; $first = $clock.ElapsedMilliseconds
$clock.Restart(); $again = Get-EffectivePowerMode; $second = $clock.ElapsedMilliseconds
Test-That ($mode -ge -1 -and $mode -le 9 -and $again -eq $mode) "Windows' mode now: $mode ($first ms the first time, $second ms the second)"
Write-Host "Windows' power mode: $mode, asked in $first ms and $second ms"
Write-Host "$($script:count - $script:fails) of $($script:count) as they should be"
exit ([int]($script:fails -gt 0))
