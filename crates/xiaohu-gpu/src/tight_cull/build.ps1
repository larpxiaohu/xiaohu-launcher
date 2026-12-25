# Makes the ten programs of ../tight_cull.hlsl and notes what they were made
# from; the test `the_programs_are_made_from_this_source` compares the note.
# dxc 1.8 of the Windows SDK (its dxil.dll beside it signs them).
param([string]$Dxc = 'C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxc.exe')
$ErrorActionPreference = 'Stop'
$source = Join-Path $PSScriptRoot '..\tight_cull.hlsl'
Remove-Item (Join-Path $PSScriptRoot '*.dxil')
$forms = 'real', 'check', 'trial', 'before', 'compare'
foreach ($batch in 0, 1) {
    foreach ($form in 0..4) {
        $name = "$(('objects', 'batches')[$batch])-$($forms[$form]).dxil"
        & $Dxc -nologo -T cs_6_6 -E main -HV 2021 -O3 -Qstrip_debug -Qstrip_reflect -D "BATCH=$batch" -D "FORM=$form" -Fo (Join-Path $PSScriptRoot $name) $source
        if ($LASTEXITCODE -ne 0) { throw "dxc: $name" }
    }
}
# FNV-1a, 64 bits, of the text without carriage returns.
$hash = [System.Numerics.BigInteger]::Parse('14695981039346656037')
$prime = [System.Numerics.BigInteger]1099511628211
$wrap = [System.Numerics.BigInteger]::Pow(2, 64)
foreach ($b in [System.IO.File]::ReadAllBytes($source)) {
    if ($b -ne 13) { $hash = (($hash -bxor $b) * $prime) % $wrap }
}
[System.IO.File]::WriteAllText((Join-Path $PSScriptRoot 'made-from.txt'), $hash.ToString('x').TrimStart('0').PadLeft(16, '0') + "`n")
