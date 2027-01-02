# Compiles the two tiny helper shaders that bracket `CS_Grass_BatchCull` (`shaders/grass_depth.hlsl`, `render/grass_depth.rs`) into
# native/crates/xiaohu-native-pc/shaders.
#
#   pwsh -NoProfile -File native/tools/grass-depth.ps1            makes them
#   pwsh -NoProfile -File native/tools/grass-depth.ps1 -Check     says which of them are not what the source makes (exit code 1)
#   ... -Out <folder>                                             puts them there, and touches nothing of the repository
#
# -Dxc names another compiler (else the newest in the Windows kits).
param([switch]$Check, [string]$Dxc = '', [string]$Out = '')
$ErrorActionPreference = 'Stop'
$shaders = Join-Path $PSScriptRoot '../crates/xiaohu-native-pc/shaders' | Resolve-Path | Select-Object -ExpandProperty Path
if (-not $Dxc) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin/*/x64/dxc.exe'
    $Dxc = Get-ChildItem $kits | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
}
if (-not $Dxc) { Write-Output 'no dxc.exe in the Windows kits; name one with -Dxc'; exit 3 }
$to = if ($Out) { New-Item -ItemType Directory -Force -Path $Out | Select-Object -ExpandProperty FullName } elseif ($Check) { [IO.Path]::GetTempPath() } else { $shaders }
$bad = 0
Push-Location $shaders
try {
    foreach ($entry in 'set', 'restore') {
        $name = "grass_depth_$entry"
        $made = Join-Path $to $(if ($Check) { "$name-$PID.dxil" } else { "$name.dxil" })
        & $Dxc -nologo -T cs_6_6 -E $entry -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo $made 'grass_depth.hlsl'
        if ($LASTEXITCODE) { Write-Output "$name does not compile"; $bad++; continue }
        Write-Output ("{0}: {1} bytes" -f $name, (Get-Item $made).Length)
        if ($Check) {
            $kept = Join-Path $shaders "$name.dxil"
            $same = (Test-Path $kept) -and (Get-FileHash $kept).Hash -eq (Get-FileHash $made).Hash
            if (-not $same) { Write-Output "$name.dxil is not what its source makes with this compiler"; $bad++ }
            Remove-Item -LiteralPath $made
        }
    }
} finally { Pop-Location }
exit ([int]($bad -gt 0))
