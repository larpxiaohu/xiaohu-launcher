# Run the relevant functions alone with synthetic inputs. No game, UI, driver or real user files.
$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
function Read-ScriptAst([string]$Name) {
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile((Join-Path $scripts "$Name.ps1"), [ref]$null, [ref]$errors)
    if ($errors) { throw "$errors" }
    return $ast
}
function Get-TestFunctions([string]$Name, [string[]]$Functions) {
    $ast = Read-ScriptAst $Name
    foreach ($fn in $Functions) {
        $node = $ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] -and $_.Name -eq $fn }
        if (-not $node) { throw "Missing $fn" }
        $node.Extent.Text
    }
}
. ([scriptblock]::Create((Get-TestFunctions launch-checks @('Get-StableTarget','ConvertFrom-StablePath','Split-RunningGameProcesses','Resolve-RunningGameProcesses','Get-LeftoverGameDecision')) -join "`n"))
& {
    $repo = 'E:\fake'
    function Get-Process { [pscustomobject]@{ MainWindowHandle = [IntPtr]::Zero; StartTime = [datetime]::UtcNow.AddMinutes(-1) } }
    $old = [pscustomobject]@{ ProcessId = 101; CommandLine = ' '; ExecutablePath = "$repo\victory.exe" }
    if ((Resolve-RunningGameProcesses @($old) $repo).StartingUpLocal.Count -ne 1) { throw 'Blank command was trusted' }
}
. ([scriptblock]::Create((Get-TestFunctions launch-checks @('Get-NamedLine','Resolve-NvidiaShaderHeapMB','Get-RecommendedNvidiaShaderHeapMB','Test-NvidiaCard','Test-AmdCard')) -join "`n"))
& {
    $repo = 'E:\fake'
    $card6BelowMB = 7000
    function Read-VictorySettingsMap { @{ XIAOHU_ADAPTER = 'RTX 2060' } }
    function Get-SimulatedVramMB { 0 }
    function Get-SelectedCard([string]$Named) {
        if ($Named -eq 'RTX 2060') { return @{ Name = 'GeForce RTX 2060'; DedicatedMB = 6144 } }
        return @{ Name = 'GeForce RTX 4070'; DedicatedMB = 12288 }
    }
    $choice = (Read-ScriptAst fix-nvidia-shader-heap).EndBlock.Statements | Where-Object { $_.Extent.Text -like 'if (*Resolve-NvidiaShaderHeapMB*' }
    $choose = [scriptblock]::Create("param([int]`$MB = 2048)`n$($choice.Extent.Text)`n`$MB")
    if ((& $choose) -ne 1024 -or (& $choose -MB 2048) -ne 2048) { throw 'Wrong manual shader heap size' }
}
. ([scriptblock]::Create((Get-TestFunctions report @('Get-HeaderSwitches','Get-ModeText','Format-RunModeLine')) -join "`n"))
& {
    $header = '# console=series-x build=release switches: VICTORY_MENU_RES=1080 VICTORY_DLSS_MODE=quality VICTORY_FSR_FRAMEGEN=4 VICTORY_FRAMEGEN_X=2'
    $run = @{ Header = "$header VICTORY_LAUNCHER_MODE=9" }
    if ((Format-RunModeLine $run) -notlike 'Series X 1080*FSR*2x (mode 9)') { throw 'Lost mode 9' }
    $run.InEffectMode = @{ console = 'Series X'; launcher_mode = '9 (launcher)' }
    if ((Format-RunModeLine $run) -ne 'Series X, launcher mode 9 (launcher)') { throw 'Lost in-effect mode' }
    foreach ($suffix in '', ' VICTORY_LAUNCHER_MODE=90') {
        if ((Get-ModeText ($header + $suffix)) -like '*(mode *') { throw 'Guessed an ambiguous mode' }
    }
}
. ([scriptblock]::Create((Get-TestFunctions launch-checks 'Resolve-FrameGenTimes') -join "`n"))
. ([scriptblock]::Create((Get-TestFunctions launcher-gui 'Get-FgSmallCardHint') -join "`n"))
& {
    foreach ($hzPair in @(@(60,144), @(144,60), @(144,144))) {
        $expected = if ($hzPair[0] -eq 60) { 2 } else { 4 }
        if ((Resolve-FrameGenTimes 4 auto $true 8176 $false { $hzPair[0] } $true).Times -ne $expected) { throw 'Wrong multiplier' }
        if ((Resolve-FrameGenTimes 4 mvfg $true 8176 $false { throw 'Unexpected probe' } $true).Times -ne 4) { throw 'Explicit MVFG capped' }
    }
    if ((Get-FgSmallCardHint 4x 8176 -Keep $true) -like '*capped*') { throw 'Unconditional cap hint' }
}
. ([scriptblock]::Create((Get-TestFunctions launcher-gui 'Start-Report') -join "`n"))
& {
    $ui = @{ RepCopy = @{}; RepMake = @{}; RepStatus = @{}; RepText = @{} }
    function Get-ReportShell { 'mock' }
    function Start-Background { & $args[2] $result $null }
    foreach ($result in @(@{ Code = 1; Out = 'partial'; Err = 'private' }, @{ Code = 0; Out = ''; Err = 'private' })) {
        $ui.RepCopy.IsEnabled = $true
        $ui.RepText.Text = 'old'
        Start-Report
        if ($ui.RepCopy.IsEnabled -or $ui.RepText.Text -or $script:ReportDone) { throw 'Failed report can be copied' }
    }
    $result = @{ Code = 0; Out = 'filtered'; Err = 'private' }
    Start-Report
    if (-not $ui.RepCopy.IsEnabled -or $ui.RepText.Text -ne 'filtered') { throw 'Expected filtered report' }
}
. ([scriptblock]::Create((Get-TestFunctions tester 'Test-RunLogName') -join [char]10))
foreach ($n in 'playlist.txt','unrelated.log','xiaohu-v3-note.log','victory-nvidia-20261225-120000-1.log.bak','launcher-leftover.log') {
    if (Test-RunLogName $n) { throw "Included unrelated log $n" }
}
foreach ($n in 'xiaohu-v3-20261225-120000-7.log','victory-nvidia-20261225-120000-111.log') {
    if (-not (Test-RunLogName $n)) { throw "Missed run log $n" }
}
. ([scriptblock]::Create((Get-TestFunctions tester 'New-ResultZip') -join [char]10))
& {
    function Say { }
    function New-Cleaner { throw 'Filter reached' }
    function Invoke-WithRoom { throw 'Packing without privacy filter' }
    $script:privacyOk = $false
    if (New-ResultZip @{}) { throw 'Unfiltered archive' }
    $script:privacyOk = $true
    try { New-ResultZip @{}; throw 'Missing retry' } catch { if ($_.Exception.Message -ne 'Filter reached') { throw } }
}
. ([scriptblock]::Create((Get-TestFunctions tester @('Invoke-Test','Complete-Run')) -join [char]10))
& {
    function Say { }
    function Say-Title { }
    function Write-Host { }
    function Save-State { }
    function Get-RunningGame { }
    function Ask($text) { if ($text -like '*leave this test out*') { 's' } else { 'go' } }
    function Invoke-Start {
        if ($test.skipped) { throw 'Skipped test repeated' }
        return @{ outcome = 'did not start' }
    }
    $test = @{ starts = @(@{}, @{}) }
    if (-not (Invoke-Test @{} $test @{ Both = @{} } @()) -or -not $test.skipped) { throw 'Skip stopped all tests' }
}
foreach ($locale in Get-ChildItem -LiteralPath (Join-Path (Split-Path $scripts -Parent) 'locales') -Filter '*.json') {
    $msg = (ConvertFrom-Json ([IO.File]::ReadAllText($locale.FullName))).messages.'status.fg_waits_vram'
    $line = $msg -f 'DLSS',512,288
    if ($line -notlike '*DLSS*512*288*' -or $line -like '*512 of 288*') { throw "Wrong free or required memory in $locale" }
}
