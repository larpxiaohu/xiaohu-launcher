# Xiaohu: fetches Microsoft's Direct3D 12 Agility SDK runtime (D3D12Core.dll and d3d12SDKLayers.dll from
# Microsoft's NuGet package Microsoft.Direct3D.D3D12, about 25 MB) into a D3D12 folder beside the built engine
# (by default target\release\D3D12). Xiaohu exports D3D12SDKVersion = 620 (package 1.620.2) and
# D3D12SDKPath = .\D3D12\ because Windows 10 and Windows 11 24H2 do not ship ID3D12Device15 in system D3D12.
# It is Microsoft's, under Microsoft's licence (saved beside it: read it); this repository does not carry it.
# D3D12Core.dll is always verified against Microsoft's Authenticode signature and requested version. ASCII only.
param(
    [string]$Version = '1.620.2',
    [string]$To = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$repo = Split-Path $PSScriptRoot -Parent
$beside = if (-not (Test-Path -LiteralPath (Join-Path $repo 'target\release\victory.exe')) -and (Test-Path -LiteralPath (Join-Path $repo 'bin\victory.exe'))) { 'bin' } else { 'target\release' }
$dir = if ($To) { $To } else { Join-Path $repo "$beside\D3D12" }
# Pinned SHA-256 table for legacy 1.614.1 (all versions also enforce Microsoft Authenticode signature + version check).
$pinned = @{
    '1.614.1' = @{
        Core    = '8A23D826B25B4329522FF451CB52B7F2B34D7F2913CFEB878371CE8BD765FE2D'
        Package = '9880AA91602DD51DD6CF7911A2BCA7A2323513B15338573CDE014B3356EEAFF2'
    }
}
$url = "https://api.nuget.org/v3-flatcontainer/microsoft.direct3d.d3d12/$Version/microsoft.direct3d.d3d12.$Version.nupkg"

function Test-D3D12CoreReady([string]$DllPath, [string]$WantVersion) {
    if (-not (Test-Path -LiteralPath $DllPath -PathType Leaf)) { return $false }
    if ($pinned.ContainsKey($WantVersion)) {
        return ((Get-FileHash -LiteralPath $DllPath -Algorithm SHA256).Hash -eq $pinned[$WantVersion].Core)
    }
    try {
        $sig = Get-AuthenticodeSignature -LiteralPath $DllPath
        if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike 'CN=Microsoft Corporation,*') { return $false }
        $fv = [Diagnostics.FileVersionInfo]::GetVersionInfo($DllPath)
        $verText = "$($fv.ProductVersion) $($fv.FileVersion)"
        $majorMinor = ($WantVersion -split '\.')[0..1] -join '.'
        return ($verText -like "*$WantVersion*" -or $verText -like "*$majorMinor*")
    } catch { return $false }
}

$target = Join-Path $dir 'D3D12Core.dll'
if (Test-D3D12CoreReady $target $Version) {
    Write-Host "Microsoft's Direct3D 12 Agility SDK $Version is already in $dir"
    exit 0
}
Write-Host "Microsoft's Direct3D 12 runtime $Version (the Agility SDK), from nuget.org (about 25 MB):"
# Unpacked into a folder like Program Files: said in plain words before anything is fetched.
$refused = try { & { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); Get-FolderRefusedText $args[0] } $dir } catch { '' }
if ($refused) {
    # A start script that called this one says it in its own words and goes on.
    if ($MyInvocation.ScriptName) { throw $refused }
    Write-Host $refused
    exit 1
}
New-Item -ItemType Directory -Force $dir | Out-Null
$part = Join-Path $dir "microsoft.direct3d.d3d12.$Version.nupkg.part"
try {
    # curl does not know the proxy set in Windows, and some networks stop it: Windows' own way is tried after it.
    $got = $false
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $url
        $got = $LASTEXITCODE -eq 0
    }
    if (-not $got) {
        try {
            $web = New-Object Net.WebClient
            $web.Headers['User-Agent'] = 'Xiaohu-Launcher'
            if ($web.Proxy) { $web.Proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials }
            $web.DownloadFile($url, $part)
        }
        catch { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue; throw "could not get $url ($($_.Exception.Message))" }
    }
    if ($pinned.ContainsKey($Version)) {
        $hash = (Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash
        if ($hash -ne $pinned[$Version].Package) { throw "the package is not the one this build was tested with (SHA-256 $hash); not kept" }
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($part)
    $layersPart = $null
    try {
        $entry = $zip.Entries | Where-Object FullName -eq 'build/native/bin/x64/D3D12Core.dll'
        if (-not $entry) { throw 'the package has no build/native/bin/x64/D3D12Core.dll' }
        $dll = "$target.part"
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dll, $true)
        $layersEntry = $zip.Entries | Where-Object FullName -eq 'build/native/bin/x64/d3d12SDKLayers.dll'
        if ($layersEntry) {
            $layersPart = Join-Path $dir 'd3d12SDKLayers.dll.part'
            [IO.Compression.ZipFileExtensions]::ExtractToFile($layersEntry, $layersPart, $true)
        }
        $lic = $zip.Entries | Where-Object FullName -eq 'LICENSE.txt'
        if ($lic) { [IO.Compression.ZipFileExtensions]::ExtractToFile($lic, (Join-Path $dir 'microsoft-d3d12-license.txt'), $true) }
    } finally { $zip.Dispose() }
    if ($pinned.ContainsKey($Version)) {
        $hash = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash
        if ($hash -ne $pinned[$Version].Core) { Remove-Item -LiteralPath $dll -Force; throw "D3D12Core.dll is not the file this build was tested with (SHA-256 $hash); not kept" }
    }
    $sig = Get-AuthenticodeSignature -LiteralPath $dll
    if ($sig.Status -ne 'Valid' -or $sig.SignerCertificate.Subject -notlike 'CN=Microsoft Corporation,*') {
        Remove-Item -LiteralPath $dll -Force
        if ($layersPart) { Remove-Item -LiteralPath $layersPart -Force -ErrorAction SilentlyContinue }
        throw "D3D12Core.dll is not validly signed by Microsoft ($($sig.Status)); not kept"
    }
    Move-Item -LiteralPath $dll -Destination $target -Force
    if ($layersPart -and (Test-Path -LiteralPath $layersPart -PathType Leaf)) {
        $lsig = Get-AuthenticodeSignature -LiteralPath $layersPart
        if ($lsig.Status -eq 'Valid' -and $lsig.SignerCertificate.Subject -like 'CN=Microsoft Corporation,*') {
            Move-Item -LiteralPath $layersPart -Destination (Join-Path $dir 'd3d12SDKLayers.dll') -Force
        } else {
            Remove-Item -LiteralPath $layersPart -Force -ErrorAction SilentlyContinue
        }
    }
} finally {
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
}
Write-Host ('  D3D12Core.dll  {0:N1} MB, signed by Microsoft' -f ((Get-Item -LiteralPath $target).Length / 1MB))
Write-Host "  in $dir (licence: microsoft-d3d12-license.txt beside it)"
