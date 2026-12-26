# Fetches the NVIDIA files DLSS, Ray Reconstruction and DLSS frame generation need (about 120 MB) from NVIDIA's own GitHub into
# nvidia-sdk\Streamline\bin\x64 here (git-ignored), where scripts\play-foxhound.ps1 looks for them. They are
# NVIDIA's, under NVIDIA's licences (saved beside them: read them); this repository does not and may not carry
# them, so each person gets them from NVIDIA directly. Get-NVIDIA-DLSS.cmd in the repository's folder runs this.
# Nothing of NVIDIA's is needed to build the layer: the files are loaded when the game runs.
param(
    [string]$StreamlineTag = 'v2.14.16',
    # Another folder for them than nvidia-sdk here (`victory get-dlss` names one under %LOCALAPPDATA%\victory).
    [string]$To = '',
    # DLSS 5: your own nvngx_dlssnr.dll, checked for NVIDIA's signature and copied into nvidia-sdk\DLSS5 here. Nothing
    # is downloaded; the file does not come with this program.
    [string]$ImportDlssNr = '',
    # Skip the Authenticode signature check below (only if NVIDIA's files fail it for a reason you have verified).
    [switch]$SkipSignatureCheck
)
if ($ImportDlssNr) {
    $done = & { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); Import-Dlss5File $args[0] (Split-Path $PSScriptRoot -Parent) } $ImportDlssNr
    Write-Host $done.Text
    exit $(if ($done.Ok) { 0 } else { 1 })
}
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest's progress bar makes it many times slower
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$sdk = if ($To) { $To } else { Join-Path (Split-Path $PSScriptRoot -Parent) 'nvidia-sdk' }
$sl = Join-Path $sdk 'Streamline'
$bin = Join-Path $sl 'bin\x64'
# What is loaded when the game runs: Streamline's interposer and plugins, DLSS, Ray Reconstruction and the frame generation model.
$dlls = 'sl.interposer.dll', 'sl.common.dll', 'sl.dlss.dll', 'sl.dlss_g.dll', 'sl.reflex.dll', 'sl.pcl.dll', 'nvngx_dlss.dll', 'nvngx_dlssg.dll', 'nvngx_dlssd.dll'

# One file from a URL, with curl's progress line where Windows has curl (it has since Windows 10 1803).
function Get-File([string]$Url, [string]$To) {
    New-Item -ItemType Directory -Force (Split-Path $To) | Out-Null
    $part = "$To.part"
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
    Move-Item -LiteralPath $part -Destination $To -Force
}

# Bytes first..last of a URL.
function Get-Range([string]$Url, [long]$First, [long]$Last) {
    $q = [Net.HttpWebRequest]::Create($Url)
    $q.UserAgent = 'get-nvidia-sdks'
    if ($q.Proxy) { $q.Proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials }
    $q.AddRange($First, $Last)
    $r = $q.GetResponse()
    try {
        if ([int]$r.StatusCode -ne 206) { throw 'the server does not give parts of the file' }
        $m = New-Object IO.MemoryStream
        $r.GetResponseStream().CopyTo($m)
        , $m.ToArray()
    } finally { $r.Close() }
}

# Takes the named files out of a zip on a server without downloading the whole zip: its directory is at
# its end, and each file in it can be asked for by its place. $Want: a regex on the paths in the zip.
# Each goes into $Into under the part of its path after the SDK's top folder.
function Get-FromZip([string]$Url, [string]$Want, [string]$Into) {
    # Where the file really is (the download address redirects), and how long it is.
    $h = [Net.HttpWebRequest]::Create($Url); $h.Method = 'HEAD'; $h.UserAgent = 'get-nvidia-sdks'
    if ($h.Proxy) { $h.Proxy.Credentials = [Net.CredentialCache]::DefaultNetworkCredentials }
    $r = $h.GetResponse(); $real = $r.ResponseUri.AbsoluteUri; $length = $r.ContentLength; $r.Close()
    $tailLen = [Math]::Min($length, 2MB)
    $tail = Get-Range $real ($length - $tailLen) ($length - 1)
    $end = -1
    for ($i = $tail.Length - 22; $i -ge 0; $i--) {
        if ($tail[$i] -eq 0x50 -and $tail[$i + 1] -eq 0x4b -and $tail[$i + 2] -eq 5 -and $tail[$i + 3] -eq 6) { $end = $i; break }
    }
    if ($end -lt 0) { throw 'no zip directory found' }
    $dirSize = [BitConverter]::ToUInt32($tail, $end + 12)
    $dirAt = [BitConverter]::ToUInt32($tail, $end + 16)
    if ($dirAt -eq [uint32]::MaxValue) { throw 'a zip64 archive' }
    $dir = if ($dirAt -ge $length - $tailLen) {
        $from = [int]($dirAt - ($length - $tailLen)); , $tail[$from..($from + $dirSize - 1)]
    } else { Get-Range $real $dirAt ($dirAt + $dirSize - 1) }
    $got = 0
    $at = 0
    while ($at + 46 -le $dir.Length -and [BitConverter]::ToUInt32($dir, $at) -eq 0x02014b50) {
        $method = [BitConverter]::ToUInt16($dir, $at + 10)
        $packed = [BitConverter]::ToUInt32($dir, $at + 20)
        $size = [BitConverter]::ToUInt32($dir, $at + 24)
        $nameLen = [BitConverter]::ToUInt16($dir, $at + 28)
        $extraLen = [BitConverter]::ToUInt16($dir, $at + 30)
        $noteLen = [BitConverter]::ToUInt16($dir, $at + 32)
        $headerAt = [BitConverter]::ToUInt32($dir, $at + 42)
        $name = [Text.Encoding]::UTF8.GetString($dir, $at + 46, $nameLen)
        $at += 46 + $nameLen + $extraLen + $noteLen
        if ($name -notmatch $Want) { continue }
        # The file's own header (its extra field may be longer than the directory's), then its bytes.
        $piece = Get-Range $real $headerAt ($headerAt + 30 + $nameLen + 2048 + $packed - 1)
        if ([BitConverter]::ToUInt32($piece, 0) -ne 0x04034b50) { throw "no file header for $name" }
        $dataAt = 30 + [BitConverter]::ToUInt16($piece, 26) + [BitConverter]::ToUInt16($piece, 28)
        if ($dataAt + $packed -gt $piece.Length) { throw "the header of $name is longer than expected" }
        $out = [IO.MemoryStream]::new()
        if ($method -eq 0) { $out.Write($piece, $dataAt, [int]$packed) }
        elseif ($method -eq 8) {
            $in = [IO.MemoryStream]::new($piece, $dataAt, [int]$packed)
            $z = [IO.Compression.DeflateStream]::new($in, [IO.Compression.CompressionMode]::Decompress)
            $z.CopyTo($out); $z.Close()
        } else { throw "$name is packed in a way this script does not know ($method)" }
        if ($out.Length -ne $size) { throw "$name came out $($out.Length) bytes long, not $size" }
        $rel = ($name -replace '^.*?(?=(bin/x64/|license\.txt$))', '') -replace '/', '\'
        $to = Join-Path $Into $rel
        New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
        # Under its own name only when whole: a file cut short (closed window, full drive) would count as there.
        [IO.File]::WriteAllBytes("$to.part", $out.ToArray())
        Move-Item -LiteralPath "$to.part" -Destination $to -Force
        Write-Host ("  {0}  {1:N1} MB" -f $rel, ($size / 1MB))
        $got++
    }
    $got
}

# Every DLL loaded into the game process must carry a valid Authenticode signature from NVIDIA before it is kept.
# Any file that fails verification is deleted immediately so a tampered or corrupt download is never used.
function Assert-NvidiaSigned([string[]]$Names) {
    if ($SkipSignatureCheck) { Write-Host '  signature check skipped (-SkipSignatureCheck)'; return }
    $bad = @()
    foreach ($n in $Names) {
        $f = Join-Path $bin $n
        if (-not (Test-Path -LiteralPath $f -PathType Leaf)) { continue }
        $sig = Get-AuthenticodeSignature -LiteralPath $f
        $who = if ($sig.SignerCertificate) { $sig.SignerCertificate.Subject } else { '' }
        if ($sig.Status -ne 'Valid' -or $who -notmatch 'NVIDIA') {
            $bad += "$n ($($sig.Status)$(if ($who) { ', ' + $who }))"
            Remove-Item -LiteralPath $f -Force -ErrorAction SilentlyContinue
        }
    }
    if ($bad) { throw "Not validly signed by NVIDIA, removed: $($bad -join '; '). Run again, or see -SkipSignatureCheck." }
    Write-Host '  signatures: all valid, signed by NVIDIA'
}

Write-Host "NVIDIA Streamline $StreamlineTag with DLSS, Ray Reconstruction and frame generation, from github.com/NVIDIA-RTX/Streamline (about 120 MB):"
$missing = @($dlls | Where-Object { -not (Test-Path -LiteralPath (Join-Path $bin $_)) })
if (-not $missing) {
    Write-Host "  all there already: $bin"
} else {
    # Unpacked into a folder like Program Files: said in plain words before anything is fetched.
    $refused = try { & { . (Join-Path $PSScriptRoot 'launch-checks.ps1'); Get-FolderRefusedText $args[0] } $bin } catch { '' }
    if ($refused) {
        # A start script that called this one says it in its own words and goes on.
        if ($MyInvocation.ScriptName) { throw $refused }
        Write-Host $refused
        exit 1
    }
    $url = "https://github.com/NVIDIA-RTX/Streamline/releases/download/$StreamlineTag/streamline-sdk-$StreamlineTag.zip"
    $names = ($dlls | ForEach-Object { [regex]::Escape($_) }) -join '|'
    $want = "(^|/)bin/x64/($names|[^/]*license[^/]*\.txt)$|^([^/]+/)?license\.txt$"
    try { [void](Get-FromZip $url $want $sl) }
    catch { Write-Host "  Taking the files out of the archive in place did not work ($($_.Exception.Message))." }
    if (@($dlls | Where-Object { -not (Test-Path -LiteralPath (Join-Path $bin $_)) })) {
        # The whole archive then (263 MB).
        Write-Host '  Getting the whole archive instead (263 MB) ...'
        $zip = Join-Path $sdk "streamline-sdk-$StreamlineTag.zip"
        Get-File $url $zip
        $into = Join-Path $sdk 'streamline-unpacked'
        # Not Expand-Archive: in a folder with [ ] in its name it fails on what a broken-off run left there.
        if (Test-Path -LiteralPath $into) { Remove-Item -LiteralPath $into -Recurse -Force -ErrorAction Stop }
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        [IO.Compression.ZipFile]::ExtractToDirectory((Resolve-Path -LiteralPath $zip).ProviderPath, (Join-Path (Resolve-Path -LiteralPath $sdk).ProviderPath 'streamline-unpacked'))
        $found = Get-ChildItem -LiteralPath $into -Recurse -Filter 'sl.interposer.dll' |
            Where-Object { $_.FullName -match '\\bin\\x64\\sl\.interposer\.dll$' -and $_.FullName -notmatch '\\development\\' } |
            Select-Object -First 1
        if (-not $found) { throw 'The Streamline archive has no bin\x64\sl.interposer.dll.' }
        $top = Split-Path (Split-Path (Split-Path $found.FullName))
        New-Item -ItemType Directory -Force $bin | Out-Null
        Get-ChildItem -LiteralPath (Join-Path $top 'bin\x64') -File |
            Where-Object { $dlls -contains $_.Name -or $_.Name -match 'license.*\.txt$' } |
            Copy-Item -Destination $bin -Force
        Copy-Item -LiteralPath (Join-Path $top 'license.txt') -Destination $sl -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $into -Recurse -Force -ErrorAction SilentlyContinue
        Remove-Item -LiteralPath $zip -Force
    }
}
Assert-NvidiaSigned $dlls
$still = @($dlls | Where-Object { -not (Test-Path -LiteralPath (Join-Path $bin $_)) })
if ($still) { throw "Not there after all: $($still -join ', ')" }
Write-Host "  licences: $(Join-Path $sl 'license.txt') (Streamline) and the *.license.txt files in $bin (DLSS, Reflex)"
Write-Host ''
Write-Host 'Done. They are used from the next start.'