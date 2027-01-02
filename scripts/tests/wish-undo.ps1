# A click on one of the three looks that writes no line leaves the way back of the change before it alone (GitHub issue 40).
#   pwsh -NoProfile -File scripts/tests/wish-undo.ps1 [-Work <folder>]      (powershell 5.1 too)
# Only functions of the launcher, in a folder of its own: no window, and nothing of the player's is read.
param([string]$Tree = (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent), [string]$Work = '')
$ErrorActionPreference = 'Stop'
$SelfTest = $true; $Snapshot = $false; $ReadOnlyMode = $false; $SettingsName = 'victory-settings.txt'; $IniName = 'launcher.ini'
$t = $null; $e = $null
$ast = [Management.Automation.Language.Parser]::ParseFile("$Tree\scripts\launcher-gui.ps1", [ref]$t, [ref]$e)
if ($e.Count) { "launcher-gui.ps1 does not parse: $($e[0].Message)"; exit 1 }
$all = @{}; foreach ($f in $ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Parent.Parent.Parent -eq $null }, $true)) { $all[$f.Name] = $f }
$want = [Collections.Generic.Queue[string]]::new(); 'Read-SettingsFile', 'Write-SettingsFile', 'Set-SettingEntry', 'Remove-SettingEntry', 'Read-SettingsForChange', 'Read-LauncherIni', 'Write-LauncherIni', 'Test-SavedModeChoice' | % { $want.Enqueue($_) }
$has = @{}
while ($want.Count) {
    $n = $want.Dequeue(); if ($has[$n] -or -not $all[$n]) { continue }; $has[$n] = $true
    . ([scriptblock]::Create($all[$n].Extent.Text))
    foreach ($c in $all[$n].FindAll({ param($x) $x -is [Management.Automation.Language.CommandAst] }, $true)) { $m = $c.GetCommandName(); if ($m -and $all[$m]) { $want.Enqueue($m) } }
}
. "$Tree\scripts\launcher-wish.ps1"
if (-not $Work) { $Work = if (Test-Path -LiteralPath 'E:\vt\tmp' -PathType Container) { 'E:\vt\tmp' } else { [IO.Path]::GetTempPath() } }
$dir = Join-Path $Work ("undo-{0}" -f [guid]::NewGuid().ToString('N').Substring(0, 8)); [void][IO.Directory]::CreateDirectory($dir)
$bad = 0; function Check($ok, $what) { if (-not $ok) { $script:bad++ }; "$(if ($ok) { 'ok  ' } else { 'FAIL' }) $what" }
try {
    $p = Join-Path $dir 'victory-settings.txt'; [IO.File]::WriteAllText($p, "VICTORY_REFLEX=on`r`n")
    $was = [IO.File]::ReadAllText($p)
    Save-WishChanges $p $dir ([ordered]@{ VICTORY_MENU_FPS = '60' }) 'fps' 'wish'
    $one = Read-LauncherIni $dir
    Check ($one['undo'] -ceq 'VICTORY_MENU_FPS:60:-' -and $one['wish'] -ceq 'fps') "a change is written, with its way back ($($one['undo']))"
    Save-WishChanges $p $dir ([ordered]@{}) 'picture' 'wish'
    $two = Read-LauncherIni $dir
    Check ($two['undo'] -ceq $one['undo'] -and $two['undo_hash'] -ceq $one['undo_hash'] -and $two['undo_wish'] -ceq $one['undo_wish'] -and $two['wish'] -ceq 'picture') "a click that writes nothing leaves it ($($two['undo']), wish $($two['wish']))"
    $stay = @(Undo-WishChanges $p $dir); $three = Read-LauncherIni $dir
    Check (-not $stay.Count -and [IO.File]::ReadAllText($p) -ceq $was -and -not $three.ContainsKey('undo') -and -not "$($three['wish'])") "Undo then takes back the real change, byte for byte"
    Save-WishChanges $p $dir ([ordered]@{}) 'balanced' 'wish'
    $four = Read-LauncherIni $dir
    Check ($four.ContainsKey('undo') -and $four['undo'] -ceq '' -and $four['undo_about'] -ceq 'wish') 'with no earlier change it is as before'
    Save-WishChanges $p $dir ([ordered]@{ VICTORY_MENU_FPS = '90' }) '' 'how'
    Check ((Read-LauncherIni $dir)['undo'] -ceq 'VICTORY_MENU_FPS:90:-' -and (Read-LauncherIni $dir)['undo_about'] -ceq 'how') 'the next real change has its own way back'
} finally { [IO.Directory]::Delete($dir, $true) }
"$bad failed in PowerShell $($PSVersionTable.PSVersion)"; exit $bad
