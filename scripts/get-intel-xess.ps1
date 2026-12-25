# Fetches the Intel XeSS runtime libraries (libxess.dll for XeSS-SR upscaling and libxell.dll for
# Intel XeLL low latency) from Intel's official GitHub release (intel/xess) into xess\ in the
# program folder (git-ignored), alongside Intel's LICENSE.txt and third-party-programs.txt.
# They are Intel's files under the Intel Simplified Software License (saved beside them: read it);
# this repository does not carry them, so each person gets them directly from Intel. Both the
# release archive and each unpacked DLL are checked against the pinned SHA-256 of the tested SDK.
param(
    [string]$Version = '3.0.2',
    [string]$To = ''
)
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$dest = if ($To) { $To } else { Join-Path (Split-Path $PSScriptRoot -Parent) 'xess' }
$tag = if ($Version.StartsWith('v')) { $Version } else { "v$Version" }
$verNum = $Version.TrimStart('v')

# Pinned Intel XeSS SDK release archive and extracted file SHA-256 hashes (SDK 3.0.2).
$zipSha256 = '88B8A373F30E33F3558A77A93E634F11B8132FC3047EA1A8EDEEAD32B8471990'
$dlls = [ordered]@{
    'libxess.dll' = @{ Entry = 'bin/libxess.dll'; Sha256 = '251659DD84A3E84DE67C886A4186E01F3ECA49B00641906FE38BB6B807E5D5B7' }
    'libxell.dll' = @{ Entry = 'bin/libxell.dll'; Sha256 = 'D2030DCD694FDA8F2EC7E044B13E6DB8F0B56D4BA9113A5EFAD334E3F3DED8C7' }
}
$notices = [ordered]@{
    'LICENSE.txt'              = 'LICENSE.txt'
    'third-party-programs.txt' = 'third-party-programs.txt'
}

function Get-File([string]$Url, [string]$OutPath) {
    New-Item -ItemType Directory -Force (Split-Path $OutPath) | Out-Null
    $part = "$OutPath.part"
    # curl does not know the proxy set in Windows, and some networks stop it: Windows' own way is tried after it.
    $got = $false
    if (Get-Command curl.exe -ErrorAction SilentlyContinue) {
        & curl.exe --location --fail --silent --show-error --progress-bar --output $part $Url
        $got = $LASTEXITCODE -eq 0
    }
    if (-not $got) {
        try {
            $web = New-Object Net.WebClient
            $web.Headers['User-Agent'] = 'Xiaohu-Launcher'
            if ($web.Proxy) { $web.Proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials }
            $web.DownloadFile($Url, $part)
        }
        catch { Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue; throw "could not get $Url ($($_.Exception.Message))" }
    }
    $part
}

Write-Host "Intel XeSS runtime (XeSS SDK $verNum), from github.com/intel/xess:"
$allPresent = $true
foreach ($name in $dlls.Keys) {
    $target = Join-Path $dest $name
    if ((Test-Path -LiteralPath $target) -and (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -eq $dlls[$name].Sha256) {
        Write-Host "  $name already there"
    } else {
        $allPresent = $false
    }
}
foreach ($name in $notices.Keys) {
    if (-not (Test-Path -LiteralPath (Join-Path $dest $name))) {
        $allPresent = $false
    }
}

if ($allPresent) {
    Write-Host ''
    Write-Host 'Done. They are used from the next start.'
    exit 0
}

# Unpacked into a folder like Program Files: said in plain words before anything is fetched.
$refused = try { & { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); Get-FolderRefusedText $args[0] } $dest } catch { '' }
if ($refused) {
    # A start script that called this one says it in its own words and goes on.
    if ($MyInvocation.ScriptName) { throw $refused }
    Write-Host $refused
    exit 1
}
New-Item -ItemType Directory -Force $dest | Out-Null
$url = "https://github.com/intel/xess/releases/download/$tag/XeSS_SDK_$verNum.zip"
$zipTemp = Join-Path $dest "XeSS_SDK_$verNum.zip"
$part = Get-File $url $zipTemp
try {
    if ($verNum -eq '3.0.2') {
        $hash = (Get-FileHash -LiteralPath $part -Algorithm SHA256).Hash
        if ($hash -ne $zipSha256) {
            throw "XeSS_SDK_$verNum.zip is not the archive this build was tested with (SHA-256 $hash); not kept"
        }
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $arc = [System.IO.Compression.ZipFile]::OpenRead($part)
    try {
        foreach ($name in $dlls.Keys) {
            $spec = $dlls[$name]
            $entry = $arc.GetEntry($spec.Entry)
            if (-not $entry) { throw "archive is missing $($spec.Entry)" }
            $target = Join-Path $dest $name
            $tmpOut = "$target.part"
            [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $tmpOut, $true)
            if ($verNum -eq '3.0.2') {
                $h = (Get-FileHash -LiteralPath $tmpOut -Algorithm SHA256).Hash
                if ($h -ne $spec.Sha256) {
                    Remove-Item -LiteralPath $tmpOut -Force -ErrorAction SilentlyContinue
                    throw "$name is not the file this build was tested with (SHA-256 $h); not kept"
                }
            }
            Move-Item -LiteralPath $tmpOut -Destination $target -Force
            $len = (Get-Item -LiteralPath $target).Length
            Write-Host ("  {0}  {1}" -f $name, $(if ($len -ge 1MB) { '{0:N1} MB' -f ($len / 1MB) } else { '{0:N0} KB' -f ($len / 1KB) }))
        }
        foreach ($name in $notices.Keys) {
            $entry = $arc.GetEntry($notices[$name])
            if ($entry) {
                $target = Join-Path $dest $name
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $target, $true)
                Write-Host "  notice: $target"
            }
        }
    } finally {
        $arc.Dispose()
    }
} finally {
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host 'Done. They are used from the next start.'
