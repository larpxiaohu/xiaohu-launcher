# Test of scripts\get-nvidia-sdks.ps1 where the whole archive has to be fetched, in a folder with [ ] in its name and with
# what a broken-off run left in streamline-unpacked:
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\get-nvidia-sdks-whole-zip.ps1 [-Work <folder>]
# (pwsh too). Fetches nothing: a copy of the script gets a small archive made here in place of NVIDIA's.
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
if (-not $Work) { $Work = $env:TEMP }
$root = Join-Path $Work ("sdk [zip] test {0}" -f $PID)
try {
    [void][IO.Directory]::CreateDirectory("$root\scripts")
    $t = [IO.File]::ReadAllText((Join-Path $PSScriptRoot '..\get-nvidia-sdks.ps1')).Replace("`r`n", "`n")
    $ranged = '[void](Get-FromZip $url $want $sl)'; $whole = 'Get-File $url $zip'
    foreach ($s in $ranged, $whole) { if (-not $t.Contains($s)) { Write-Host "FAIL get-nvidia-sdks.ps1 no longer has: $s"; exit 1 } }
    $t = $t.Replace($ranged, "throw 'no parts'").Replace($whole, '[void][IO.Directory]::CreateDirectory($sdk); [IO.File]::Copy($env:SDK_TEST_ZIP, $zip, $true)')
    [IO.File]::WriteAllText("$root\scripts\get-nvidia-sdks.ps1", $t)
    [IO.File]::Copy((Join-Path $PSScriptRoot '..\launch-checks.ps1'), "$root\scripts\launch-checks.ps1")
    $names = 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll', 'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'nvngx_dlssd.dll'
    $in = "$root\in\bin\x64"; [void][IO.Directory]::CreateDirectory($in)
    foreach ($n in $names) { [IO.File]::WriteAllText("$in\$n", "new $n") }
    [IO.File]::WriteAllText("$root\in\license.txt", 'licence')
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $env:SDK_TEST_ZIP = "$root\made.zip"
    [IO.Compression.ZipFile]::CreateFromDirectory("$root\in", $env:SDK_TEST_ZIP)
    foreach ($left in $false, $true) {
        $sdk = "$root\nvidia-sdk"
        if ([IO.Directory]::Exists($sdk)) { [IO.Directory]::Delete($sdk, $true) }
        if ($left) {
            [void][IO.Directory]::CreateDirectory("$sdk\streamline-unpacked\bin\x64")
            [IO.File]::WriteAllText("$sdk\streamline-unpacked\bin\x64\sl.interposer.dll", 'cut short')
            [IO.File]::WriteAllText("$sdk\streamline-unpacked\license.txt", 'cut short')
        }
        & "$root\scripts\get-nvidia-sdks.ps1" -SkipSignatureCheck 6> $null
        foreach ($n in $names) { if ([IO.File]::ReadAllText("$sdk\Streamline\bin\x64\$n") -cne "new $n") { throw "$n is not the one of the archive" } }
        if ([IO.Directory]::Exists("$sdk\streamline-unpacked") -or [IO.Directory]::GetFiles($sdk, '*.zip').Count) { throw 'something is left over' }
        Write-Host "ok   the whole archive$(if ($left) { ', after a broken-off run' })"
    }
    Write-Host "get-nvidia-sdks, whole archive: all ok (PowerShell $($PSVersionTable.PSVersion))"
    exit 0
}
catch { Write-Host "FAIL $($_.Exception.Message)"; exit 1 }
finally { $env:SDK_TEST_ZIP = $null; if ([IO.Directory]::Exists($root)) { [IO.Directory]::Delete($root, $true) } }
