# Puts NVIDIA's Reflex 2 Frame Warp runtime (nvngx_latewarp.dll, version 310) where Xiaohu's opt-in Frame Warp
# looks for it (the DLSS folder the launcher uses, normally nvidia-sdk\Streamline\bin\x64 here).
# NVIDIA has not published this file for download yet: today the only official copy ships inside THE FINALS (free on
# Steam). This script takes it from YOUR OWN install of that game (or from a file you name with -From), checks that it is
# signed by NVIDIA and is version 310, and copies it. It never downloads anything, never changes the other game, and
# this repository does not contain the file. It is NVIDIA's file under NVIDIA's terms.
# `Get-NVIDIA-FrameWarp.cmd` in the repository folder runs this. Then turn it on: F1 menu > Picture > NVIDIA Frame Warp
# (or XIAOHU_FRAME_WARP=1).
param(
    # A nvngx_latewarp.dll file, or a folder to look in, instead of searching the Steam libraries.
    [string]$From = '',
    # Another destination folder than the launcher's DLSS folder.
    [string]$To = ''
)
$ErrorActionPreference = 'Stop'
$name = 'nvngx_latewarp.dll'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

function Find-InFolder([string]$Dir) {
    if (-not $Dir -or -not (Test-Path -LiteralPath $Dir)) { return @() }
    if ((Get-Item -LiteralPath $Dir).PSIsContainer) {
        return @(Get-ChildItem -LiteralPath $Dir -Recurse -File -Filter $name -ErrorAction SilentlyContinue | ForEach-Object FullName)
    }
    if ((Split-Path $Dir -Leaf) -ieq $name) { return @($Dir) }
    return @()
}

function Get-SteamLibraries {
    $roots = @()
    foreach ($key in 'HKCU:\Software\Valve\Steam', 'HKLM:\SOFTWARE\WOW6432Node\Valve\Steam', 'HKLM:\SOFTWARE\Valve\Steam') {
        try {
            $p = Get-ItemProperty -Path $key -ErrorAction Stop
            foreach ($v in $p.SteamPath, $p.InstallPath) { if ($v) { $roots += ($v -replace '/', '\') } }
        } catch { }
    }
    $libs = @()
    foreach ($r in ($roots | Select-Object -Unique)) {
        $libs += $r
        $vdf = Join-Path $r 'steamapps\libraryfolders.vdf'
        if (Test-Path -LiteralPath $vdf) {
            foreach ($m in [regex]::Matches((Get-Content -LiteralPath $vdf -Raw), '"path"\s+"([^"]+)"')) {
                $libs += ($m.Groups[1].Value -replace '\\\\', '\')
            }
        }
    }
    return @($libs | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -Unique)
}

function Test-Runtime([string]$File) {
    $sig = Get-AuthenticodeSignature -LiteralPath $File
    $signer = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '' }
    $ver = [Diagnostics.FileVersionInfo]::GetVersionInfo($File)
    [pscustomobject]@{
        File    = $File
        Signed  = ($sig.Status -eq 'Valid' -and $signer -match 'O="?NVIDIA Corporation')
        Signer  = $signer
        Major   = $ver.FileMajorPart
        Version = "$($ver.FileMajorPart).$($ver.FileMinorPart).$($ver.FileBuildPart).$($ver.FilePrivatePart)"
        # A renamed copy of another NVIDIA module (DLSS is version 310 too) names itself in its own metadata.
        Other   = ("$($ver.ProductName) $($ver.FileDescription) $($ver.InternalName)" -match 'DLSS|Super ?Sampling|Frame Generation|DLSSG|Ray Reconstruction|DLSSD')
        Named   = "$($ver.ProductName) / $($ver.InternalName)"
    }
}

# 1. Where the file comes from.
$found = @()
if ($From) {
    $found = Find-InFolder $From
    if (-not $found) { Write-Host "No $name at $From."; exit 1 }
} else {
    foreach ($lib in Get-SteamLibraries) {
        $found += Find-InFolder (Join-Path $lib 'steamapps\common\THE FINALS')
    }
}
if (-not $found) {
    Write-Host "No $name found."
    Write-Host "NVIDIA has not published it for download yet; the only official copy ships with THE FINALS (free on Steam)."
    Write-Host "Install THE FINALS in Steam (you do not need to play it), then run this again, or point this at a copy you have:"
    Write-Host "  Get-NVIDIA-FrameWarp.cmd -From <folder or file>"
    exit 1
}

# 2. Only an NVIDIA-signed version 310 file is used (the newest if several).
$checked = @($found | ForEach-Object { Test-Runtime $_ })
$good = @($checked | Where-Object { $_.Signed -and $_.Major -eq 310 -and -not $_.Other } | Sort-Object { [version]$_.Version } -Descending)
if (-not $good) {
    foreach ($c in $checked) { Write-Host "Not used: $($c.File) (version $($c.Version), signed by NVIDIA: $($c.Signed), its own name: $($c.Named))" }
    Write-Host "Frame Warp needs an NVIDIA-signed $name of version 310."
    exit 1
}
$src = $good[0]

# 3. Where it goes: the DLSS folder the launcher hands the game (XIAOHU_DLSS_PATH), as the launcher finds it.
$dest = $To
if (-not $dest) {
    try { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); if (Get-Command Get-DlssDir -ErrorAction SilentlyContinue) { $dest = Get-DlssDir $repo } } catch { }
}
if (-not $dest) { $dest = Join-Path $repo 'nvidia-sdk\Streamline\bin\x64' }
New-Item -ItemType Directory -Force -Path $dest | Out-Null
$out = Join-Path $dest $name
Copy-Item -LiteralPath $src.File -Destination $out -Force
$sha = (Get-FileHash -LiteralPath $out -Algorithm SHA256).Hash

Write-Host "NVIDIA Frame Warp runtime ready:"
Write-Host "  from    $($src.File)"
Write-Host "  to      $out"
Write-Host "  version $($src.Version), signed by NVIDIA, SHA-256 $sha"
Write-Host "Turn it on in the F1 menu: Picture > NVIDIA Frame Warp (or set XIAOHU_FRAME_WARP=1). It is experimental and off by default."
