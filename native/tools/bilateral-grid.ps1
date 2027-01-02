# Compiles the local-exposure brightness grid stand-in (`fd46520032208bed.fast.compute.hlsl`) into
# native/crates/xiaohu-native-pc/shaders/programs/fd46520032208bed.fast.dxil.
#
#   pwsh -NoProfile -File native/tools/bilateral-grid.ps1            makes it
#   pwsh -NoProfile -File native/tools/bilateral-grid.ps1 -Check     says whether the file here is what the source makes (exit code 1)
#   ... -Out <folder>                                                 puts it there, and touches nothing of the repository
#
# -Dxc names another compiler (else the newest in the Windows kits).
param([switch]$Check, [string]$Dxc = '', [string]$Out = '')
$ErrorActionPreference = 'Stop'
$programs = Join-Path $PSScriptRoot '../crates/xiaohu-native-pc/shaders/programs' | Resolve-Path | Select-Object -ExpandProperty Path
if (-not $Dxc) {
    $kits = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin/*/x64/dxc.exe'
    $Dxc = Get-ChildItem $kits | Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1 -ExpandProperty FullName
}
if (-not $Dxc) { Write-Output 'no dxc.exe in the Windows kits; name one with -Dxc'; exit 3 }
$to = if ($Out) { New-Item -ItemType Directory -Force -Path $Out | Select-Object -ExpandProperty FullName } elseif ($Check) { [IO.Path]::GetTempPath() } else { $programs }
$bad = 0
Push-Location $programs
try {
    $name = 'fd46520032208bed.fast'
    $made = Join-Path $to $(if ($Check) { "$name-$PID.dxil" } else { "$name.dxil" })
    # (The source is named without a folder, so no folder of this PC is in what comes of it.)
    & $Dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_reflect -Qstrip_debug -Fo $made "$name.compute.hlsl"
    if ($LASTEXITCODE) { Write-Output "$name does not compile"; $bad++ }
    else {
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
