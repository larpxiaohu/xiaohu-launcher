# Test of the row "Resizable BAR" on This PC (launch-checks.ps1): how it stands, by stand-in answers, and what the player is told.
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\resizable-bar.ps1 [-ThisPc]      (pwsh too)
# Nothing is changed, and without -ThisPc nothing of this PC is read but how its Windows was started.
param([switch]$ThisPc)
$ErrorActionPreference = 'Stop'
$tree = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
. (Join-Path $tree 'scripts\launch-checks.ps1')
$fails = 0; $count = 0
function Check([bool]$ok, [string]$what) { $script:count++; if (-not $ok) { Write-Host "FAIL $what"; $script:fails++ } }
if ($ThisPc) {
    foreach ($n in @(Get-CimInstance Win32_VideoController | ForEach-Object { "$($_.Name)" })) { $r = Read-Rebar $n; Write-Host "$n | $($r.State) $($r.WindowMB) MB, starts: $(Get-BootWay), nvidia-smi $(ConvertFrom-SmiBar (Get-SmiMemoryText)) MB, Windows $(@(Get-CardDeviceIds $n | ForEach-Object { Get-LargestRangeMB (Get-DeviceRangeHex $_) }) -join ',') MB" }
    exit 0
}

# A CM_RESOURCE_LIST: (type, flags, start, length) each.
function New-Ranges($Parts) {
    $b = New-Object Collections.Generic.List[byte]
    $b.AddRange([BitConverter]::GetBytes([uint32]1)); $b.AddRange([byte[]](5, 0, 0, 0, 1, 0, 0, 0, 1, 0, 1, 0)); $b.AddRange([BitConverter]::GetBytes([uint32]@($Parts).Count))
    foreach ($p in $Parts) { $b.Add([byte]$p[0]); $b.Add(1); $b.AddRange([BitConverter]::GetBytes([uint16]$p[1])); $b.AddRange([BitConverter]::GetBytes([uint64]$p[2])); $b.AddRange([BitConverter]::GetBytes([uint32]$p[3])); $b.AddRange([byte[]](0, 0, 0, 0)) }
    return [BitConverter]::ToString($b.ToArray()) -replace '-', ''
}
function New-Smi([int[]]$Bars) {
    $o = "`r`n==============NVSMI LOG==============`r`n`r`nAttached GPUs                             : $($Bars.Count)`r`n"
    foreach ($m in $Bars) { $o += "GPU 00000000:01:00.0`r`n    FB Memory Usage`r`n        Total                             : 12282 MiB`r`n        Used                              : 900 MiB`r`n    BAR1 Memory Usage`r`n        Total                             : $m MiB`r`n        Used                              : 17 MiB`r`n    Conf Compute Protected Memory Usage`r`n        Total                             : N/A`r`n" }
    return $o
}
$regs = @(3, 0x80, 0xDD000000L, 0x1000000); $small = @(3, 0x84, 0xFC00000000, 0x10000000); $port = @(1, 0x131, 0xF000, 0x80)
$on16 = New-Ranges @($regs, @(7, 0x284, 0xF800000000, 0x4000000), $port)

# ---- What is read ----
Check ((Get-LargestRangeMB $on16) -eq 16384) "16 GB, in units of 256 bytes ($(Get-LargestRangeMB $on16))"
$got = "$(Get-LargestRangeMB (New-Ranges @($regs, $small, $port))) $(Get-LargestRangeMB (New-Ranges @(,@(7, 0x400, 0, 0x80000)))) $(Get-LargestRangeMB (New-Ranges @(,@(7, 0x800, 0, 8)))) $(Get-LargestRangeMB (New-Ranges @($small, @(5, 0, 0, 64), @(7, 0x200, 0, 0x4000000))))"
Check ($got -ceq '256 32768 32768 256') "the old window, the larger units, and an end where a part has data of its own ($got)"
$got = @('', '00', 'zz', '0100000005', ('F' * 80), $on16.Substring(0, 90) | ForEach-Object { try { Get-LargestRangeMB $_ } catch { 'throws' } }) -join ' '
Check ($got -ceq '0 0 0 0 0 16') "what is no such list, or half of one, is no window ($got)"
$got = "$(ConvertFrom-SmiBar (New-Smi 16384)) $(ConvertFrom-SmiBar (New-Smi 256)) $(ConvertFrom-SmiBar (New-Smi 256, 16384)) $(ConvertFrom-SmiBar '') $(ConvertFrom-SmiBar 'NVIDIA-SMI has failed because it could not communicate with the NVIDIA driver.')"
Check ($got -ceq '16384 256 0 0 0') "nvidia-smi's word, of one card only ($got)"
$dir = Join-Path ([IO.Path]::GetTempPath()) "rebar [test] $PID"; [void][IO.Directory]::CreateDirectory($dir)
try {
    $say = { param([string]$Text) $f = Join-Path $dir 'x.log'; [IO.File]::WriteAllText($f, "2026-12-29T01:00:00Z  INFO xiaohu: start`n$Text`n"); Get-RebarLogWord $f }
    $e = [char]27
    $got = @((& $say '  INFO xiaohu_gpu::host: card memory the CPU maps supported=true way="GPU_UPLOAD"'), (& $say "card memory the CPU maps $e[3msupported$e[0m$e[2m=$e[0mtrue"), (& $say '  INFO xiaohu_gpu::host: card memory the CPU maps supported=false'),
        (& $say 'card memory the CPU maps (NVAPI CVV is not larger than 256 MiB) supported=false cvv_mib=214'), (& $say "nvapi_cvv: of no use: the processor sees 214 MiB of the card's memory (Resizable BAR is off)"),
        (& $say "  INFO xiaohu_native_pc::render::cvv: nvapi_cvv: not needed, Windows has memory of this card the processor writes in place"),
        (& $say "  WARN xiaohu_native_pc::render::card: PC renderer: the processor cannot write NVIDIA GeForce RTX 5070's memory in place (is Resizable BAR on in the computer's firmware?): what it writes goes there by copies"),
        (Get-RebarLogWord (Join-Path $dir 'none.log')), (Get-RebarLogWord '')) -join ','
    Check ($got -ceq 'on,on,,off,off,on,off,,') "the log of the last run, and nothing where it leaves it open ($got)"
} finally { [IO.Directory]::Delete($dir, $true) }

# (Asked for real: every Windows we run on can say it, and a wrong question gives no answer at all.)
Check ((Get-BootWay) -in 'new', 'old') "how this Windows was started ($(Get-BootWay))"

# ---- How it stands: whole PCs, by stand-ins ----
$pc = @{}
function Get-SmiMemoryText { $pc.SmiAsked = $true; return "$($pc.Smi)" }
function Get-CardDeviceIds([string]$Name) { return @($pc.Cards.Keys | Where-Object { ($_ -split '\|')[0] -ceq $Name }) }
function Get-DeviceRangeHex([string]$DeviceId) { return [string]$pc.Cards[$DeviceId] }
function Get-RebarLogWord([string]$LogPath) { return "$($pc.Log)" }
function Get-BootWay { return 'new' }
$on = New-Ranges @($regs, @(7, 0x284, 0xF800000000, 0x4000000)); $off = New-Ranges @($regs, $small); $n40 = 'NVIDIA GeForce RTX 4070'; $rx = 'AMD Radeon RX 7800 XT'; $igpu = 'AMD Radeon(TM) Graphics'
foreach ($c in @(
        @('NVIDIA, on', $n40, (New-Smi 16384), @{ $n40 = $on }, '', 'on 16384'),
        @('NVIDIA, off', $n40, (New-Smi 256), @{ $n40 = $off }, '', 'off 256'),
        @('NVIDIA, no nvidia-smi, on', $n40, '', @{ $n40 = $on }, '', 'on 16384'),
        @('NVIDIA, no nvidia-smi, off', $n40, '', @{ $n40 = $off }, '', 'off 256'),
        @('Radeon, on', $rx, 'must not be asked', @{ $rx = $on }, '', 'on 16384'),
        @('Radeon, off', $rx, 'must not be asked', @{ $rx = $off }, '', 'off 256'),
        @('laptop with two cards, the NVIDIA one off', 'NVIDIA GeForce RTX 4060 Laptop GPU', (New-Smi 256), @{ $igpu = $on; 'NVIDIA GeForce RTX 4060 Laptop GPU' = $off }, '', 'off 256'),
        @('laptop with two cards, the NVIDIA one on, no nvidia-smi', 'NVIDIA GeForce RTX 4060 Laptop GPU', '', @{ $igpu = $off; 'NVIDIA GeForce RTX 4060 Laptop GPU' = $on }, '', 'on 16384'),
        @('laptop, played on the graphics unit in the processor', $igpu, '', @{ $igpu = $off }, '', 'shared 0'),
        @('two cards of one name that differ', $n40, (New-Smi 256, 16384), @{ "$n40|1" = $on; "$n40|2" = $off }, '', 'unknown 0'),
        @('two cards of one name, both on', $n40, (New-Smi 16384, 16384), @{ "$n40|1" = $on; "$n40|2" = $on }, '', 'on 16384'),
        @('the driver does not use what Windows gave', $n40, (New-Smi 256), @{ $n40 = $on }, '', 'off 256 unused'),
        @('RTX 20', 'NVIDIA GeForce RTX 2070 SUPER', (New-Smi 256), @{ 'NVIDIA GeForce RTX 2070 SUPER' = $off }, '', 'never 256'),
        @('nothing answers, the last run says on', $n40, '', @{}, 'on', 'on 0 log'),
        @('nothing answers, the last run says off', $n40, '', @{}, 'off', 'off 0 log'),
        @('nothing answers', $n40, '', @{}, '', 'unknown 0'),
        @('only the registers are seen', $rx, '', @{ $rx = (New-Ranges @(,$regs)) }, '', 'unknown 0'),
        @('no card known', '', '', @{}, '', 'unknown 0'))) {
    $pc = @{ Smi = $c[2]; Cards = $c[3]; Log = $c[4]; SmiAsked = $false }
    $r = Read-Rebar $c[1] 'x'; $is = "$($r.State) $($r.WindowMB)$(if ($r.Unused) { ' unused' })$(if ($r.ByLog) { ' log' })"
    Check ($is -ceq $c[5] -and ($c[1] -match 'NVIDIA') -eq $pc.SmiAsked -and $r.Boot -ceq $(if ($r.State -eq 'off') { 'new' } else { '' })) "$($c[0]): $is"
}
$got = @('NVIDIA GeForce RTX 2060', 'NVIDIA GeForce RTX 2080 Ti', 'NVIDIA GeForce GTX 1660 Ti', 'NVIDIA GeForce GTX 1080', 'NVIDIA TITAN RTX', 'NVIDIA GeForce RTX 2050', 'NVIDIA RTX 2000 Ada Generation', 'NVIDIA GeForce RTX 3060 Laptop GPU', $n40, $rx | ForEach-Object { [int](Test-CardWithoutRebar $_) }) -join ''
Check ($got -ceq '1111100000') "which NVIDIA cards never have it ($got)"

# ---- What is said ----
$offNow = @{ State = 'off'; WindowMB = 256; Unused = $false; ByLog = $false; Boot = 'new' }
$r = Get-RebarRow @{ State = 'on'; WindowMB = 16384; Boot = 'new' } $n40 12282 'en'; Check ($r.Dot -eq 'ok' -and $r.Value -ceq 'On' -and $r.Sub -match '12 GB of the card''s 12 GB' -and -not $r.Steps -and -not $r.Link) "on: $($r.Sub)"
$r = Get-RebarRow $offNow $n40 12282 'en'
Check ($r.Dot -eq 'warn' -and $r.Value -ceq 'Off' -and $r.Sub -match '256 MB at a time' -and $r.Sub -match 'Resizable BAR helps .* We have not measured' -and -not $r.Link) "off: $($r.Sub)"
Check ($r.Steps -match '^1\. .*driver' -and $r.Steps -match 'msinfo32' -and $r.Steps -match 'starts with UEFI' -and $r.Steps -match 'BitLocker' -and $r.Steps -match 'Above 4G Decoding.*Resizable BAR.*Smart Access Memory.*CSM off' -and $r.Steps -notmatch '3080') 'off: the steps, without the ones for early RTX 30 cards'
$got = @('NVIDIA GeForce RTX 3080', 'NVIDIA GeForce RTX 3060 Ti', 'NVIDIA GeForce RTX 3060', 'NVIDIA GeForce RTX 3070 Laptop GPU', 'NVIDIA GeForce RTX 3050', $rx | ForEach-Object { $x = Get-RebarRow $offNow $_ 8192 'en'; "$([int]$x.Link)$([int]($x.Steps -match 'own tool for exactly your card'))" }) -join ' '
Check ($got -ceq '11 11 00 00 00 00') "NVIDIA's page and the maker's update only for the cards it is about ($got)"
$r = Get-RebarRow @{ State = 'off'; WindowMB = 256; Boot = 'old' } 'NVIDIA GeForce RTX 3080' 10240 'en'
Check ($r.Steps -match 'Do NOT turn CSM off' -and $r.Steps -notmatch 'Above 4G|own tool' -and -not $r.Link -and @($r.Steps -split "`n").Count -eq 2) 'a Windows of the old way: the steps end with the warning'
$r = Get-RebarRow @{ State = 'off'; WindowMB = 256; Boot = '' } $n40 12282 'en'; Check ($r.Steps -match 'msinfo32' -and $r.Steps -notmatch 'We looked' -and $r.Steps -match 'Above 4G') 'not known how it starts: the player is told how to look'
$r = Get-RebarRow @{ State = 'off'; WindowMB = 256; Unused = $true; Boot = 'new' } $n40 12282 'en'; Check ($r.Sub -match 'the newest driver comes first') 'the driver does not use it: that is said'
$got = @(@{ State = 'never'; WindowMB = 256 }, @{ State = 'shared' }, @{ State = 'unknown' }, $null, @{ State = 'on'; ByLog = $true } | ForEach-Object { $x = Get-RebarRow $_ $n40 12282 'en'; "$($x.Dot):$($x.Value):$([int][bool]$x.Steps)" }) -join ' | '
Check ($got -ceq 'ok:Off:0 | ok:Not needed:0 | none:Not known:0 | none:Not known:0 | ok:On:0') "no steps where there is nothing to turn on ($got)"
Check ((Get-RebarRow @{ State = 'on'; ByLog = $true } $n40 12282 'en').Sub -ceq 'So it was at the last start of the game.') 'by the log: that is said'

# ---- The words ----
$holes = { param([string]$Text) (@([regex]::Matches($Text, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object) -join ' ') }
foreach ($tag in 'en', 'de', 'fr', 'pl', 'tr', 'zh-CN', 'zh-TW', 'es', 'pt-BR', 'ru', 'it', 'cs') {
    $words = ([IO.File]::ReadAllText((Join-Path $tree "locales\$tag.json"), [Text.Encoding]::UTF8) | ConvertFrom-Json).messages
    $bad = @(foreach ($k in $RebarEnglish.Keys) {
            $w = [string]$words."launcher.rebar.$k"
            if (-not $w -or (& $holes $w) -cne (& $holes $RebarEnglish[$k]) -or (Get-RebarText $k @() $tag) -cne $w -or ($tag -eq 'en') -ne ($w -ceq $RebarEnglish[$k])) { $k }
        })
    $x = Get-RebarRow @{ State = 'off'; WindowMB = 256; Boot = 'new' } 'NVIDIA GeForce RTX 3080' 10240 $tag
    Check ($bad.Count -eq 0 -and $x.Sub -match '256' -and $x.Steps -match 'msinfo32' -and $x.Steps -match 'Above 4G Decoding' -and $x.Steps -match 'CSM' -and $x.Steps -match 'BitLocker' -and "$($x.Sub)$($x.Steps)" -notmatch '\{\d\}' -and (Get-RebarText 'boot_old' @() $tag) -match 'CSM') "${tag}: every line there ($($bad -join ', '))"
}
if ($fails) { Write-Host "$fails of $count FAILED"; exit 1 }
Write-Host "resizable-bar: $count of $count ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
