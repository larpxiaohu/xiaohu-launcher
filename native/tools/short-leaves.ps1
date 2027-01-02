# Compiles the two 32-thread short-chain builds of skinned foliage mesh shader 89a622617919c92a
# (`shaders/nvidia/foliage_mesh_short.hlsli`, `XIAOHU_SHORT_CHAIN` and `XIAOHU_SHORT_PAIR`) into
# native/crates/xiaohu-native-pc/shaders/programs, with the flags `crates/xiaohu-native-pack/build_nvidia.rs`
# uses for `89a622617919c92a.mesh.hlsl` (including `-Gis`).
#
#   pwsh -NoProfile -File native/tools/short-leaves.ps1            makes them
#   pwsh -NoProfile -File native/tools/short-leaves.ps1 -Check     says which of them are not what the source makes (exit code 1)
#   ... -Out <folder>                                              puts them there, and touches nothing of the repository
#
# -Dxc names another compiler (else the newest in the Windows kits).
param([switch]$Check, [string]$Dxc = '', [string]$Out = '')
$ErrorActionPreference = 'Stop'
$programs = Join-Path $PSScriptRoot '../crates/xiaohu-native-pc/shaders/programs' | Resolve-Path | Select-Object -ExpandProperty Path
$nvidia = Join-Path $PSScriptRoot '../shaders/nvidia' | Resolve-Path | Select-Object -ExpandProperty Path
if (-not $Dxc) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin/*/x64/dxc.exe'
    $Dxc = Get-ChildItem $kits | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
}
if (-not $Dxc) { Write-Output 'no dxc.exe in the Windows kits; name one with -Dxc'; exit 3 }
$to = if ($Out) { New-Item -ItemType Directory -Force -Path $Out | Select-Object -ExpandProperty FullName } elseif ($Check) { [IO.Path]::GetTempPath() } else { $programs }
$bad = 0
Push-Location $programs
try {
    foreach ($name in '89a622617919c92a.short', '89a622617919c92a.short_pair') {
        $made = Join-Path $to $(if ($Check) { "$name-$PID.dxil" } else { "$name.dxil" })
        # (The source is named without a folder, so no folder of this PC is in what comes of it.)
        & $Dxc -nologo -T ms_6_6 -E main -HV 2021 -O3 -Gis -Qstrip_reflect -Qstrip_debug '-DXIAOHU_VIEW_HEAP_SIZE=1000000u' -I $nvidia -Fo $made "$name.mesh.hlsl"
        if ($LASTEXITCODE) { Write-Output "$name does not compile"; $bad++; continue }
        Write-Output ("{0}: {1} bytes" -f $name, (Get-Item $made).Length)
        if ($Check) {
            $kept = Join-Path $programs "$name.dxil"
            $same = (Test-Path $kept) -and (Get-FileHash $kept).Hash -eq (Get-FileHash $made).Hash
            if (-not $same) { Write-Output "$name.dxil is not what its source makes with this compiler"; $bad++ }
            Remove-Item -LiteralPath $made
        }
    }
} finally { Pop-Location }
exit ([int]($bad -gt 0))
