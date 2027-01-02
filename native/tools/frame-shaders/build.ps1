# Compiles the programs of our own frame generation and of the interface's icons, each from its source beside it, into
# native/crates/xiaohu-native-pc/shaders. The .dxil files in the repository are what this makes of the sources in it, with the
# compiler of the Windows kit named below; the engine takes them in as they are and compiles nothing itself.
#
#   pwsh -NoProfile -File native/tools/frame-shaders/build.ps1            makes them
#   pwsh -NoProfile -File native/tools/frame-shaders/build.ps1 -Check     says which of them are not what their source makes (exit code 1)
#   ... -Only earlier_depth_night,mvfg_depth                              those alone, with either
#
# -Dxc names another compiler (else the newest in the Windows kits; made with 1.8.2502.11).
param([switch]$Check, [string]$Dxc = '', [string]$Only = '')
$ErrorActionPreference = 'Stop'
$shaders = Join-Path $PSScriptRoot '../../crates/xiaohu-native-pc/shaders' | Resolve-Path | Select-Object -ExpandProperty Path
if (-not $Dxc) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin/*/x64/dxc.exe'
    $Dxc = Get-ChildItem $kits | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
}
if (-not $Dxc) { Write-Output 'no dxc.exe in the Windows kits; name one with -Dxc'; exit 3 }

# What is made, of what, for which stage, by which function, with which words defined, and in which year's language if not the compiler's own.
$all = @()
foreach ($pass in 0, 1, 2, 3, 4, 5, 6, 8, 9) { $all += , @("mvfg_$pass", 'mvfg.hlsl', 'cs_6_0', 'main', @("PASS=$pass")) }
foreach ($pass in 0, 2, 3, 6, 9) { $all += , @("mvfg_${pass}_fine", 'mvfg.hlsl', 'cs_6_0', 'main', @("PASS=$pass", 'MVFG_FINE=1')) }
foreach ($pass in 6, 9) { $all += , @("mvfg_${pass}_light", 'mvfg.hlsl', 'cs_6_0', 'main', @("PASS=$pass", 'MVFG_FINE=1', 'MVFG_LIGHT=1')) }
$all += , @('mvfg_depth', 'mvfg_depth.hlsl', 'cs_6_0', 'main', @())
foreach ($pass in 0, 1, 2) { $all += , @("world_icons_$pass", 'world_icons.hlsl', 'cs_6_0', 'main', @("PASS=$pass")) }
$all += , @('screen_texel', 'screen.hlsl', 'ps_6_6', 'texel', @())
$all += , @('screen_moved_texel', 'screen.hlsl', 'ps_6_6', 'texel', @('MOVED=1'))
$all += , @('screen_sharp_texel', 'screen.hlsl', 'ps_6_6', 'texel', @('SHARP=1'))
$all += , @('screen_piece_corner', 'screen.hlsl', 'vs_6_6', 'piece_corner', @('MOVED=1'))
$all += , @('screen_piece_texel', 'screen.hlsl', 'ps_6_6', 'piece_texel', @('MOVED=1'))
$all += , @('earlier_depth_night', 'earlier_depth.hlsl', 'cs_6_0', 'main', @('NIGHT=1'))
$all += , @('earlier_depth_wide', 'earlier_depth.hlsl', 'cs_6_0', 'main', @('WIDE=1'))
$all += , @('screen_texel_black', 'screen.hlsl', 'ps_6_6', 'texel', @('KEEPS_BLACK=1'))
$all += , @('screen_moved_texel_black', 'screen.hlsl', 'ps_6_6', 'texel', @('MOVED=1', 'KEEPS_BLACK=1'))
$all += , @('screen_sharp_texel_black', 'screen.hlsl', 'ps_6_6', 'texel', @('SHARP=1', 'KEEPS_BLACK=1'))
$all += , @('screen_texel_crisp', 'screen.hlsl', 'ps_6_6', 'texel', @('UI_CRISP=1'))
$all += , @('screen_moved_texel_crisp', 'screen.hlsl', 'ps_6_6', 'texel', @('MOVED=1', 'UI_CRISP=1'))
$all += , @('screen_sharp_texel_crisp', 'screen.hlsl', 'ps_6_6', 'texel', @('SHARP=1', 'UI_CRISP=1'))
$all += , @('screen_texel_grade', 'screen.hlsl', 'ps_6_6', 'texel', @('GRADE=1'))
$all += , @('screen_moved_texel_grade', 'screen.hlsl', 'ps_6_6', 'texel', @('MOVED=1', 'GRADE=1'))
$all += , @('screen_sharp_texel_grade', 'screen.hlsl', 'ps_6_6', 'texel', @('SHARP=1', 'GRADE=1'))
$all += , @('screen_texel_deband', 'screen.hlsl', 'ps_6_6', 'texel', @('DEBAND=1'))
$all += , @('screen_sharp_texel_deband', 'screen.hlsl', 'ps_6_6', 'texel', @('SHARP=1', 'DEBAND=1'))

$all += , @('mirrored_calm', 'mirrored_calm.hlsl', 'cs_6_0', 'main', @())
$all += , @('mirrored_calm_copy', 'mirrored_calm.hlsl', 'cs_6_0', 'main', @('COPY=1'))

$names = @($Only -split ',' | ForEach-Object Trim | Where-Object { $_ })
$known = foreach ($one in $all) { $one[0] }
foreach ($name in $names) { if ($name -notin $known) { Write-Output "$name is none of these"; exit 3 } }

$out = if ($Check) { Join-Path ([IO.Path]::GetTempPath()) "frame-shaders-$PID" } else { $shaders }
New-Item -ItemType Directory -Force -Path $out | Out-Null
$bad = 0
$count = 0
Push-Location $shaders
try {
    foreach ($one in $all) {
        $name, $source, $stage, $entry, $words, $year = $one
        if ($names -and $name -notin $names) { continue }
        $count++
        $made = Join-Path $out "$name.dxil"
        $with = @('-nologo', '-T', $stage, '-E', $entry)
        if ($year) { $with += '-HV', $year }
        foreach ($word in $words) { $with += '-D', $word }
        # (The source is named without a folder, so no folder of this PC is in what comes of it.)
        & $Dxc @with -Fo $made $source
        if ($LASTEXITCODE) { Write-Output "$name does not compile"; $bad++; continue }
        if ($Check) {
            $kept = Join-Path $shaders "$name.dxil"
            $same = (Test-Path $kept) -and (Get-FileHash $kept).Hash -eq (Get-FileHash $made).Hash
            if (-not $same) { Write-Output "$name.dxil is not what $source makes with this compiler"; $bad++ }
        }
    }
} finally {
    Pop-Location
    if ($Check) { Remove-Item -Recurse -Force -LiteralPath $out }
}
Write-Output ("{0} programs {1}, {2} wrong" -f $count, $(if ($Check) { 'looked at' } else { 'made' }), $bad)
exit ([int]($bad -gt 0))
