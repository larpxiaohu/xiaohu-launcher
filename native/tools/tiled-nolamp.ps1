# Compiles the bit-exact 0-lamp stand-in for PS_PBR_MATERIAL_STANDARD (`1cd9bc634417a981.nolamp.pixel.hlsl`)
# and its GPU lamp-cluster gate (`tiled_nolamp_gate.hlsl`) for `render/tiled_nolamp.rs` (`XIAOHU_NATIVE_PC_TILED_NOLAMP=1`).
#
#   pwsh -NoProfile -File native/tools/tiled-nolamp.ps1            makes both
#   pwsh -NoProfile -File native/tools/tiled-nolamp.ps1 -Check     says whether either differs from its source (exit code 1)
#   ... -Out <folder>                                              puts them there, and touches nothing of the repository
#
# -Dxc names another compiler (else the newest in the Windows kits).
param([switch]$Check, [string]$Dxc = '', [string]$Out = '')
$ErrorActionPreference = 'Stop'
$shaders = Join-Path $PSScriptRoot '../crates/xiaohu-native-pc/shaders' | Resolve-Path | Select-Object -ExpandProperty Path
$programs = Join-Path $shaders 'programs'
$replace = Join-Path $PSScriptRoot '../shaders/replace' | Resolve-Path | Select-Object -ExpandProperty Path
if (-not $Dxc) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin/*/x64/dxc.exe'
    $Dxc = Get-ChildItem $kits | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
}
if (-not $Dxc) { Write-Output 'no dxc.exe in the Windows kits; name one with -Dxc'; exit 3 }
$bad = 0

function Build-One([string]$Dir, [string]$Source, [string]$Target, [string]$Profile, [string[]]$Extra) {
    $to = if ($Out) { New-Item -ItemType Directory -Force -Path $Out | Select-Object -ExpandProperty FullName } elseif ($Check) { [IO.Path]::GetTempPath() } else { $Dir }
    $made = Join-Path $to $(if ($Check) { "$Target-$PID.dxil" } else { $Target })
    Push-Location $Dir
    try {
        & $Dxc -nologo -T $Profile -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug @Extra -Fo $made $Source
        if ($LASTEXITCODE) { Write-Output "$Source does not compile"; $script:bad++; return }
        Write-Output ("{0}: {1} bytes" -f $Target, (Get-Item $made).Length)
        if ($Check) {
            $kept = Join-Path $Dir $Target
            $same = (Test-Path $kept) -and (Get-FileHash $kept).Hash -eq (Get-FileHash $made).Hash
            if (-not $same) { Write-Output "$Target is not what its source makes with this compiler"; $script:bad++ }
            Remove-Item -LiteralPath $made
        }
    } finally { Pop-Location }
}

Build-One $programs '1cd9bc634417a981.nolamp.pixel.hlsl' '1cd9bc634417a981.nolamp.dxil' 'ps_6_6' @('-DXIAOHU_NATIVE_VIEW_HEAP_SIZE=1000000u', '-I', $replace)
Build-One $shaders  'tiled_nolamp_gate.hlsl'             'tiled_nolamp_gate.dxil'       'cs_6_6' @()
exit ([int]($bad -gt 0))
