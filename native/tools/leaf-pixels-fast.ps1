# Compiles the eight bit-exact foliage and trunk G-buffer pixel shaders (`LEAF_PIXELS_FAST` and `TRUNK_DRY_FAST`)
# into native/crates/xiaohu-native-pc/shaders/programs, with the exact flags `crates/xiaohu-native-pack/build_nvidia.rs`
# uses for foliage pixel shaders (including `-Gis`).
#
#   pwsh -NoProfile -File native/tools/leaf-pixels-fast.ps1            makes them
#   pwsh -NoProfile -File native/tools/leaf-pixels-fast.ps1 -Check     says which of them are not what the source makes (exit code 1)
#   ... -Out <folder>                                                  puts them there, and touches nothing of the repository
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
$targets = @(
    '64ea0f3428db6a24.early',
    '64ea0f3428db6a24.early_pair',
    '6539386abadf88c7.early',
    '6539386abadf88c7.early_pair',
    '47ec43235084505f.dry',
    '47ec43235084505f.dry_pair',
    'b0e293b1b8fa5a77.dry',
    'b0e293b1b8fa5a77.dry_pair'
)
Push-Location $programs
try {
    foreach ($name in $targets) {
        $made = Join-Path $to $(if ($Check) { "$name-$PID.dxil" } else { "$name.dxil" })
        # (The source is named without a folder, so no folder of this PC is in what comes of it.)
        & $Dxc -nologo -T ps_6_6 -E main -HV 2021 -O3 -Gis -Qstrip_reflect -Qstrip_debug '-DXIAOHU_VIEW_HEAP_SIZE=1000000u' -I $nvidia -Fo $made "$name.pixel.hlsl"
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
