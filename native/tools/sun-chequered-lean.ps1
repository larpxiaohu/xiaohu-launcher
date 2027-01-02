# Compiles the bit-exact lean forms of the sun's checkerboard shadow programs (`sun_chequered.hlsli`, `SUN_LEAN 1`) into
# native/crates/xiaohu-native-pc/shaders/programs.
#
#   pwsh -NoProfile -File native/tools/sun-chequered-lean.ps1            makes them
#   pwsh -NoProfile -File native/tools/sun-chequered-lean.ps1 -Check     says which of them are not what the source makes (exit code 1)
#   ... -Out <folder>                                                    puts them there, and touches nothing of the repository
#
# -Dxc names another compiler (else the newest in the Windows kits).
param([switch]$Check, [string]$Dxc = '', [string]$Out = '')
$ErrorActionPreference = 'Stop'
$programs = Join-Path $PSScriptRoot '../crates/xiaohu-native-pc/shaders/programs' | Resolve-Path | Select-Object -ExpandProperty Path
$replace = Join-Path $PSScriptRoot '../shaders/replace' | Resolve-Path | Select-Object -ExpandProperty Path
if (-not $Dxc) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin/*/x64/dxc.exe'
    $Dxc = Get-ChildItem $kits | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
}
if (-not $Dxc) { Write-Output 'no dxc.exe in the Windows kits; name one with -Dxc'; exit 3 }
$to = if ($Out) { New-Item -ItemType Directory -Force -Path $Out | Select-Object -ExpandProperty FullName } elseif ($Check) { [IO.Path]::GetTempPath() } else { $programs }
$bad = 0
Push-Location $programs
try {
    foreach ($name in 'be6ce5d849d51127.lean', '922e1d0ee1e19a85.lean') {
        $made = Join-Path $to $(if ($Check) { "$name-$PID.dxil" } else { "$name.dxil" })
        & $Dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug '-DXIAOHU_NATIVE_VIEW_HEAP_SIZE=1000000u' -I $replace -Fo $made "$name.compute.hlsl"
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
