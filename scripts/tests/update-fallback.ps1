# Test of post-4.2 update resilience (redirect fallback without API, second download try, honest AV removal message) and of
# the list of homes updates are asked for at (made-up answers of GitHub and Forgejo, slow and false hosts on this PC only).
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\tests\update-fallback.ps1 [-Work <folder>]
#   pwsh -NoProfile -File scripts\tests\update-fallback.ps1 [-Work <folder>]
param([string]$Work = '')
$ErrorActionPreference = 'Stop'
$repo = Split-Path (Split-Path $PSScriptRoot -Parent) -Parent
$guiPath = Join-Path $repo 'scripts\launcher-gui.ps1'
$bad = 0
function Say($Good, [string]$What) {
    if ($Good) { Write-Host "ok: $What" }
    else { Write-Host "FAIL: $What"; $script:bad++ }
}

$errs = $null
$ast = [Management.Automation.Language.Parser]::ParseFile($guiPath, [ref]$null, [ref]$errs)
Say (-not $errs.Count) 'scripts\launcher-gui.ps1 parses cleanly'
$asciiOk = ([IO.File]::ReadAllText($guiPath)) -notmatch '[^\x00-\x7F]'
Say $asciiOk 'scripts\launcher-gui.ps1 is ASCII only'

# Extract only the update functions from launcher-gui.ps1 (no WPF window opened).
$UpdateLatestApiUrl = 'https://api.github.com/repos/larpxiaohu/xiaohu-launcher/releases/latest'
$UpdateReleasesPageUrl = 'https://github.com/larpxiaohu/xiaohu-launcher/releases'
$UpdateLatestPageUrl = 'https://github.com/larpxiaohu/xiaohu-launcher/releases/latest'
$UpdateUserAgent = 'Xiaohu-Launcher'
$wantFns = @(
    'ConvertTo-UpdateSemVer', 'Compare-UpdateVersion', 'Select-ReleaseUpdateAssets',
    'Get-UpdateMsg', 'Invoke-UpdateHttpGetText', 'Resolve-LatestReleaseByRedirect',
    'Get-UpdateDiskErrorText', 'Invoke-UpdateFallbackDownload', 'Invoke-UpdateHttpDownloadFile',
    'Invoke-CheckReleaseUpdate', 'Get-SshKeygenPath', 'Test-Ed25519FileSignature',
    'Get-UpdateStagingDir', 'Open-UpdateLock', 'Test-UpdateUnfinished', 'Restore-UnfinishedUpdate',
    'Invoke-PrepareAndApplyUpdate',
    'Get-UpdateSourceList', 'Invoke-UpdateSourceRequest', 'Read-UpdateSource', 'New-UpdateSourceOffer', 'Get-UpdateSourceAnswer',
    'Get-UpdateSourceKept', 'Set-UpdateSourceKept', 'Invoke-CheckUpdateSources', 'Invoke-PrepareAndApplyUpdateOffers',
    'Test-ShouldAutoCheckUpdate', 'Set-LastUpdateCheckUtc', 'Get-UpdateCheckStamp', 'Get-UpdateOfferTitle', 'Test-UpdateOfferDismissed', 'Read-LauncherIni', 'Write-LauncherIni', 'Write-AtomicUtf8File',
    'Clear-UpdateUnfinished', 'Install-UpdateFiles', 'Get-DroppedShaderFiles', 'Get-StrayCameraSuiteSource', 'Read-ReleaseManifestEntries',
    'Test-ExtractedManifestHashes', 'Test-IsProtectedUserDataPath', 'Test-IsDeferredUpdatePath', 'Get-UpdateApplyPlan',
    'Expand-UpdateZipSafely', 'New-UpdateSwapHelperCmd'
)
foreach ($stmt in $ast.EndBlock.Statements) {
    if ($stmt -is [Management.Automation.Language.FunctionDefinitionAst] -and $stmt.Name -in $wantFns) {
        . ([scriptblock]::Create($stmt.Extent.Text))
    }
    # The list as it is shipped, and its time limit.
    if ($stmt -is [Management.Automation.Language.AssignmentStatementAst] -and $stmt.Left.Extent.Text -in '$UpdateSources', '$UpdateSourceTimeoutMs', '$UpdateCheckCooldownMinutes', '$UpdateCheckHourlyMinutes', '$UpdateAutoTimeoutMs') { . ([scriptblock]::Create($stmt.Extent.Text)) }
}
$UpdateCheckIniKey = 'update_last_check_utc'; $CameraSuiteCheckIniKey = 'camera_suite_last_check_utc'; $UpdateCheckIntervalHours = 24.0; $IniName = 'launcher.ini'; $CameraSuiteFolder = 'camera-suite'
$script:ReadOnlyMode = $false

# 1. GitHub API HTTP 403 rate limit -> automatic /releases/latest redirect fallback
$mockApi403 = { param($u, $h, $t) @{ Ok = $false; StatusCode = 403; Body = ''; Offline = $false; Error = 'GitHub rate limit reached.' } }
$mockRedirNew = { param($u, $ua, $t) 'https://github.com/larpxiaohu/xiaohu-launcher/releases/tag/v4.2.1' }
$chk1 = Invoke-CheckReleaseUpdate -LocalVersion '4.2.0' -HttpGet $mockApi403 -HttpRedirect $mockRedirNew
Say ($chk1.Ok -and $chk1.HasUpdate -and $chk1.ViaRedirect -and $chk1.RemoteVersion -eq '4.2.1' -and $chk1.HasAssets -and $chk1.ZipUrl -eq 'https://github.com/larpxiaohu/xiaohu-launcher/releases/download/v4.2.1/Xiaohu-Victory-Nvidia-v4.2.1.zip' -and $chk1.SigUrl -eq 'https://github.com/larpxiaohu/xiaohu-launcher/releases/download/v4.2.1/Xiaohu-Victory-Nvidia-v4.2.1.zip.sig') 'API 403 falls back to /releases/latest redirect and resolves zip + sig URLs'

$mockRedirSame = { param($u, $ua, $t) 'https://github.com/larpxiaohu/xiaohu-launcher/releases/tag/v4.2.0' }
$chk2 = Invoke-CheckReleaseUpdate -LocalVersion '4.2.0' -HttpGet $mockApi403 -HttpRedirect $mockRedirSame
Say ($chk2.Ok -and $chk2.UpToDate -and -not $chk2.HasUpdate -and $chk2.ViaRedirect) 'API 403 + same redirect tag reports up to date'

if (-not $Work) { $Work = [IO.Path]::GetTempPath() }
$root = Join-Path $Work ("upd-fb-test-" + $PID + "-" + [guid]::NewGuid().ToString('N').Substring(0, 6))
[void][IO.Directory]::CreateDirectory($root)
try {
    # 2. Primary download fails -> second try succeeds
    $outFile = Join-Path $root 'dl\pkg.zip'
    $failFirst = { param($u, $o, $h, $p) @{ Ok = $false; Bytes = 0; Offline = $true; Error = 'connection dropped' } }
    $okSecond = { param($u, $o, $h) [IO.File]::WriteAllText($o, 'SECOND_TRY_OK'); @{ Ok = $true; Bytes = 13; Error = '' } }
    $dl = Invoke-UpdateHttpDownloadFile -Url 'https://example.invalid/pkg.zip' -OutPath $outFile -HttpDownload $failFirst -FallbackDownload $okSecond
    Say ($dl.Ok -and $dl.UsedFallback -and [IO.File]::Exists($outFile) -and ([IO.File]::ReadAllText($outFile) -ceq 'SECOND_TRY_OK')) 'dropped primary download succeeds via second try'

    # 3. Disk-full error does NOT invoke fallback
    $fbCalled = $false
    $diskFull = { param($u, $o, $h, $p) throw (New-Object IO.IOException('disk full', ([int]0x80070070))) }
    $fbSpy = { param($u, $o, $h) $script:fbCalled = $true; @{ Ok = $true; Bytes = 1; Error = '' } }
    $dlDisk = Invoke-UpdateHttpDownloadFile -Url 'https://example.invalid/pkg.zip' -OutPath (Join-Path $root 'dl\full.zip') -HttpDownload $diskFull -FallbackDownload $fbSpy
    Say (-not $dlDisk.Ok -and -not $dlDisk.Offline -and -not $fbCalled -and $dlDisk.Error -match 'drive is full') 'disk-full error skips fallback and reports full drive'

    # 4. Virus scanner deletes downloaded zip right after download -> honest ScannerRemoved message, NOT Refused/tampered
    $instDir = Join-Path $root 'inst'
    [void][IO.Directory]::CreateDirectory((Join-Path $instDir 'RELEASE'))
    [IO.File]::WriteAllText((Join-Path $instDir 'RELEASE\release-key.pub'), "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKeyOnlyForUnitTest000000000000000000000 test`n", [Text.Encoding]::ASCII)
    $updInfo = @{
        HasAssets = $true
        ZipName   = 'Xiaohu-Victory-Nvidia-v4.2.1.zip'
        ZipUrl    = 'https://github.com/larpxiaohu/xiaohu-launcher/releases/download/v4.2.1/Xiaohu-Victory-Nvidia-v4.2.1.zip'
        ZipSize   = [int64]1024
        SigName   = 'Xiaohu-Victory-Nvidia-v4.2.1.zip.sig'
        SigUrl    = 'https://github.com/larpxiaohu/xiaohu-launcher/releases/download/v4.2.1/Xiaohu-Victory-Nvidia-v4.2.1.zip.sig'
    }
    $avDeletesZip = {
        param($u, $o, $h, $p)
        if ($u -like '*.sig') { [IO.File]::WriteAllText($o, 'sig'); return @{ Ok = $true; Bytes = 3; Offline = $false; Error = '' } }
        # Simulate AV quarantining the zip right after download completes: file is gone!
        return @{ Ok = $true; Bytes = 1024; Offline = $false; Error = '' }
    }
    $resAv = Invoke-PrepareAndApplyUpdate -InstallDir $instDir -UpdateInfo $updInfo -HttpDownload $avDeletesZip -NoRestart
    Say (-not $resAv.Ok -and $resAv.ScannerRemoved -and (-not $resAv.Refused) -and $resAv.Error -match 'virus scanner|Windows Security') 'AV-removed zip reports ScannerRemoved honestly instead of Refused/tampering'
} finally {
    if ([IO.Directory]::Exists($root)) { Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}

# 6. The list of homes
$shipped = @($UpdateSources)
Say ($shipped.Count -ge 1 -and @(Get-UpdateSourceList $shipped).Count -eq $shipped.Count -and $UpdateSourceTimeoutMs -le 8000) 'every line of the shipped list is a home that can be used'
$gh = @{ Kind = 'github'; Api = $UpdateLatestApiUrl; Page = $UpdateReleasesPageUrl }
$fj = @{ Kind = 'forgejo'; Api = 'https://git.example.invalid/api/v1/repos/o/r/releases/latest'; Page = 'https://git.example.invalid/o/r/releases' }
$wrongOnes = @(@{ Kind = 'forgejo'; Api = ($fj.Api -replace '^https', 'http'); Page = $fj.Page }, @{ Kind = 'forgejo'; Api = $fj.Api; Page = ($fj.Page -replace '^https', 'http') },
    @{ Kind = 'forgejo'; Api = $fj.Api; Page = 'https://other.example.invalid/o/r/releases' }, @{ Kind = 'forgejo'; Api = 'https://me:pw@git.example.invalid/x'; Page = $fj.Page },
    @{ Kind = 'ftp'; Api = $fj.Api; Page = $fj.Page }, @{ Kind = 'forgejo'; Api = ''; Page = '' }, 'https://git.example.invalid', $null)
Say (@(Get-UpdateSourceList $wrongOnes).Count -eq 0) 'no http, no sign-in, no unknown kind, no page on another host gets into the list'

# GitHub alone: the old check gets the old addresses and nothing else runs, before or behind it.
$realCheck = ${function:Invoke-CheckReleaseUpdate}
$script:oldAsked = @()
function Invoke-CheckReleaseUpdate { param($LocalVersion, $ApiUrl, $LatestPageUrl, $UserAgent, $HttpGet, $HttpRedirect) $script:oldAsked += "$LocalVersion|$ApiUrl|$LatestPageUrl|$UserAgent|$($null -eq $HttpGet)|$($null -eq $HttpRedirect)"; @{ Ok = $true; Mark = 'old' } }
$one = Invoke-CheckUpdateSources -LocalVersion '4.2.0' -Sources @($gh) -Manual $true -HttpAsk { throw 'nothing else may be asked' }
Say ($one.Mark -ceq 'old' -and $one.Count -eq 2 -and ($script:oldAsked -join ';') -ceq "4.2.0|$UpdateLatestApiUrl|$UpdateLatestPageUrl|Xiaohu-Launcher|True|True") 'with GitHub alone the check is the one it always was'
Set-Item function:Invoke-CheckReleaseUpdate $realCheck

# Made-up answers: $script:web holds one for each address, $script:log what was asked.
function New-Reply([int]$Code, [string]$Body = '', [string]$Location = '') { @{ Ok = ($Code -ge 200 -and $Code -lt 300); StatusCode = $Code; Body = $Body; Location = $Location; Offline = ($Code -eq 0); Error = "HTTP $Code" } }
function New-ForgejoBody([string]$Tag, $Draft = $false, $Pre = $false, [string[]]$Names = @("Xiaohu-Victory-Nvidia-$Tag.zip", "Xiaohu-Victory-Nvidia-$Tag.zip.sig")) {
    @{ id = 7; tag_name = $Tag; name = $Tag; draft = $Draft; prerelease = $Pre; html_url = "https://evil.example.invalid/$Tag"; assets = @(foreach ($n in $Names) { @{ id = 1; name = $n; size = 5000; download_count = 1; uuid = 'x'; browser_download_url = "http://localhost:3000/o/r/releases/download/$Tag/$n" } }) } | ConvertTo-Json -Depth 5
}
function New-GitHubBody([string]$Tag, $Pre = $false, [switch]$Bare) {
    $n = "Xiaohu-Victory-Nvidia-$Tag.zip"
    @{ tag_name = $Tag; draft = $false; prerelease = $Pre; html_url = "$UpdateReleasesPageUrl/tag/$Tag"; assets = @(if (-not $Bare) { foreach ($x in $n, "$n.sig") { @{ name = $x; size = 4000; digest = 'sha256:00'; browser_download_url = "$UpdateReleasesPageUrl/download/$Tag/$x" } } }) } | ConvertTo-Json -Depth 5
}
$ask = { param($Url, $Method, $Accept, $Agent, $Ms) $script:log += "$Method $Url"; $script:agents += $Agent; if ($Ms -gt $UpdateSourceTimeoutMs) { throw 'too patient' }; if ($script:web.ContainsKey($Url)) { $script:web[$Url] } else { New-Reply 0 } }
function Look([string]$Local, [hashtable]$Web, [object[]]$Sources = @($gh, $fj), [hashtable]$Kept = @{}, [bool]$Manual = $false) {
    $script:web = $Web; $script:log = @(); $script:agents = @()
    Invoke-CheckUpdateSources -LocalVersion $Local -Sources $Sources -Kept $Kept -Manual $Manual -HttpAsk $ask
}
$fjBase = "$($fj.Page)/download/v4.3.0/Xiaohu-Victory-Nvidia-v4.3.0.zip"

$u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.2.0'); $fj.Api = New-Reply 200 (New-ForgejoBody 'v4.3.0') }
Say ($u.Ok -and $u.HasUpdate -and $u.RemoteVersion -ceq '4.3.0' -and $u.HasAssets -and $u.ZipUrl -ceq $fjBase -and $u.SigUrl -ceq "$fjBase.sig" -and $u.ZipSize -eq 5000 -and $u.NotesUrl -ceq "$($fj.Page)/tag/v4.3.0" -and $u.PageIfFailed -ceq $gh.Page -and $u.SourceNotes[$fj.Api] -ceq 'v4.3.0') 'a frozen first home holds nobody back: the newer version of the second is taken, by addresses of our own list'
Say (($script:log -join ';') -ceq "GET $($gh.Api);GET $($fj.Api)" -and @($script:agents | Where-Object { $_ -cne 'Xiaohu-Launcher' }).Count -eq 0) 'one request to each, with the general name of the launcher'
$u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.3.0'); $fj.Api = New-Reply 200 (New-ForgejoBody 'v4.3.0') }
Say ($u.ZipUrl -like "$($gh.Page)/*" -and -not $u.PageIfFailed -and @($u.Others).Count -eq 1 -and $u.Others[0].ZipUrl -ceq $fjBase) 'the same version at both: the first line goes first, the second stands by'
$u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.4.0' -Bare); $fj.Api = New-Reply 200 (New-ForgejoBody 'v4.3.0') }
Say ($u.RemoteVersion -ceq '4.3.0' -and $u.HasAssets -and -not $u.Others) 'a release without its package does not go before one that can be installed'
$u = Look '4.4.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.2.0'); $fj.Api = New-Reply 200 (New-ForgejoBody 'v4.3.0') }
Say ($u.Ok -and $u.UpToDate -and -not $u.HasUpdate -and $u.SourceNotes[$fj.Api] -ceq '') 'no home lowers the version'
$got = @(foreach ($b in (New-ForgejoBody 'v4.3.0' $true), (New-ForgejoBody 'v4.3.0' $false $true), (New-ForgejoBody 'v4.3.0-rc1'), (New-ForgejoBody 'v4.3.0-amd1')) { $u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.2.0'); $fj.Api = New-Reply 200 $b }; [bool]$u.HasUpdate })
$u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.3.0-rc1'); $fj.Api = New-Reply 0 }; $got += [bool]$u.HasUpdate
$u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.3.0' $true); $fj.Api = New-Reply 0 }; $got += [bool]$u.HasUpdate
Say (-not ($got -contains $true)) "no home offers a draft or a try-out ($($got -join ' '))"

$good = New-Reply 200 (New-ForgejoBody 'v4.3.0')
$firsts = [ordered]@{
    'gone (404)' = New-Reply 404; 'no answer' = New-Reply 0; 'a web page' = New-Reply 200 '<html>Sign in to this network</html>'; 'nothing' = New-Reply 200 ''; 'null' = New-Reply 200 'null'
    'a list' = New-Reply 200 '[{"tag_name":"v9.9.9","draft":false,"prerelease":false}]'; 'a word for a version' = New-Reply 200 '{"tag_name":"latest","draft":false,"prerelease":false}'
    'a version too long' = New-Reply 200 '{"tag_name":"v99999999999.0.0","draft":false,"prerelease":false}'; 'another host' = New-Reply 302 '' 'https://evil.example.invalid/x'
    'http' = New-Reply 301 '' ($fj.Api -replace '^https', 'http'); 'a circle' = New-Reply 302 '' '/api/v1/repos/o/r/releases/latest'
}
# The window's own answer to an update that failed: the button leads to the first home, also when the package never came.
$start = @($ast.FindAll({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Start-UpdateInstall' }, $true))[0]
$line = @($start.FindAll({ param($n) $n -is [Management.Automation.Language.IfStatementAst] -and $n.Clauses[0].Item1.Extent.Text -like '*PageIfFailed*' }, $true))
$pages = @(foreach ($r in @{ Ok = $false; Refused = $true }, @{ Ok = $false; Offline = $true; Stage = 'download' }) { $res = $r; $script:UpdateState = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.2.0'); $fj.Api = $good }; if ($line.Count -eq 1) { . ([scriptblock]::Create($line[0].Extent.Text)) }; $script:UpdateState.NotesUrl })
Say (@($pages | Where-Object { $_ -cne $gh.Page }).Count -eq 0) 'after a failed update of a later home the button leads to the first one, refused or never sent'

$fj2 = @{ Kind = 'forgejo'; Api = 'https://two.example.invalid/api/v1/repos/o/r/releases/latest'; Page = 'https://two.example.invalid/o/r/releases' }
$miss = @(foreach ($w in $firsts.Keys) {
        $u = Look '4.2.0' @{ $gh.Api = $firsts[$w]; $fj.Api = $good }; if (-not $u.HasUpdate -or $u.ZipUrl -cne $fjBase) { "github: $w" }
        if ($script:log -match 'evil|GET http:') { "asked elsewhere: $w" }
        $u = Look '4.2.0' @{ $fj2.Api = $firsts[$w]; $fj.Api = $good } @($fj2, $fj); if (-not $u.HasUpdate -or $u.ZipUrl -cne $fjBase) { "forgejo: $w" }
        if ($script:log -match 'evil|GET http:' -or $script:log.Count -gt 6) { "asked elsewhere: $w" }
    })
Say (-not $miss.Count) "whatever is wrong with the first home, the next is asked$(if ($miss.Count) { ": $($miss -join ', ')" })"
$u = Look '4.2.0' @{ $gh.Api = New-Reply 301 '' 'https://api.github.com/repositories/1/releases/latest'; 'https://api.github.com/repositories/1/releases/latest' = New-Reply 200 (New-GitHubBody 'v4.3.0'); $fj.Api = New-Reply 0 }
Say ($u.HasUpdate -and $u.RemoteVersion -ceq '4.3.0') 'a project that was renamed at the same host is still found'
$u = Look '4.2.0' @{ $gh.Api = New-Reply 403; "$($gh.Page)/latest" = New-Reply 302 '' "$($gh.Page)/tag/v4.3.0"; $fj.Api = New-Reply 0 }
Say ($u.HasUpdate -and $u.ViaRedirect -and $u.ZipUrl -ceq "$($gh.Page)/download/v4.3.0/Xiaohu-Victory-Nvidia-v4.3.0.zip") "the way past GitHub's limit works in a list too"
$u = Look '4.2.0' @{}
Say (-not $u.Ok -and $u.Offline -and -not $u.HasUpdate -and -not $u.SourceNotes -and $null -eq (Get-UpdateCheckStamp $u)) 'no internet: said so, and the day does not count for any home'

# Once a day, and an update that waits is still offered in between.
$t0 = [DateTime]::SpecifyKind([DateTime]::new(2026, 12, 30, 12, 0, 0), [DateTimeKind]::Utc)
$iniDir = Join-Path $Work ('upd-src-' + [guid]::NewGuid().ToString('N').Substring(0, 6)); [void][IO.Directory]::CreateDirectory($iniDir)
try {
    Write-LauncherIni $iniDir @{ mode = '5' }
    $two = @($gh, $fj); $same = New-Reply 200 (New-GitHubBody 'v4.2.0')
    $k0 = Get-UpdateSourceKept (Read-LauncherIni $iniDir) $two $t0
    $u = Look '4.2.0' @{ $gh.Api = $same; $fj.Api = $good } $two $k0
    Set-UpdateSourceKept $iniDir $u.SourceNotes $two $t0
    $ini = Read-LauncherIni $iniDir
    $k1 = Get-UpdateSourceKept $ini $two $t0.AddHours(3); $k2 = Get-UpdateSourceKept $ini $two $t0.AddHours(24)
    $u = Look '4.2.0' @{ $gh.Api = $same; $fj.Api = $good } $two $k1; $n1 = @($script:log -match 'git\.example').Count
    Say ($k0[$fj.Api].Due -and -not $k1[$fj.Api].Due -and $k2[$fj.Api].Due -and $n1 -eq 0 -and $u.HasUpdate -and $u.ZipUrl -ceq $fjBase -and $ini['mode'] -ceq '5') 'the second home is asked once a day; in between the update it had is still offered, without a request to it'
    $u = Look '4.3.0' @{ $gh.Api = $same } $two $k1
    Say ($u.Ok -and -not $u.HasUpdate) 'an update that is in place is not offered again'
    $u = Look '4.2.0' @{ $gh.Api = $same; $fj.Api = $good } $two $k1 $true; $n2 = @($script:log -match 'git\.example').Count
    $u = Look '4.2.0' @{ $fj.Api = $good } $two $k1 $true; $n3 = @($script:log -match 'git\.example').Count
    $u = Look '4.2.0' @{ $fj.Api = $good } $two $k1 $false; $n4 = @($script:log -match 'git\.example').Count
    Say ($n2 -eq 0 -and $n3 -eq 1 -and $n4 -eq 0) 'a click asks the second sooner only when the first gives no answer'
    $k3 = Get-UpdateSourceKept $ini @($gh, $fj2) $t0.AddHours(3)
    $k4 = Get-UpdateSourceKept @{ update_source_2 = "2026-12-30T12:00:00Z ../../evil $($fj.Api)" } $two $t0.AddHours(3)
    Say ($k3[$fj2.Api].Due -and -not $k3[$fj2.Api].Tag -and $k4[$fj.Api].Tag -ceq '') 'another home in that line starts anew, and only a version is read back from launcher.ini'
} finally { Remove-Item -LiteralPath $iniDir -Recurse -Force -ErrorAction SilentlyContinue }

# Real requests, to this PC only: a host that says nothing, one that sends a letter now and then without end, one that sends without
# end, a redirect, and what a request tells about the player.
$listener = New-Object Net.Sockets.TcpListener([Net.IPAddress]::Loopback, 0); $listener.Start()
$port = $listener.LocalEndpoint.Port
$seen = [hashtable]::Synchronized(@{ Head = ''; Stop = $false })
$srv = [PowerShell]::Create()
[void]$srv.AddScript({
        param($Listener, $Seen)
        while (-not $Seen.Stop) {
            if (-not $Listener.Pending()) { Start-Sleep -Milliseconds 10; continue }
            $c = $Listener.AcceptTcpClient(); $s = $c.GetStream(); $b = New-Object byte[] 8192
            $head = [Text.Encoding]::ASCII.GetString($b, 0, $s.Read($b, 0, $b.Length))
            $send = { param($x) $y = [Text.Encoding]::ASCII.GetBytes($x); $s.Write($y, 0, $y.Length); $s.Flush() }
            $open = "HTTP/1.1 200 OK`r`nConnection: close`r`n`r`n"
            try {
                if ($head -match '^\w+ /good') { $Seen.Head = $head; & $send "HTTP/1.1 200 OK`r`nContent-Length: 2`r`nConnection: close`r`n`r`n{}" }
                elseif ($head -match '^\w+ /gone') { & $send "HTTP/1.1 404 Not Found`r`nContent-Length: 0`r`nConnection: close`r`n`r`n" }
                elseif ($head -match '^\w+ /limit') { & $send "HTTP/1.1 403 Forbidden`r`nContent-Length: 0`r`nConnection: close`r`n`r`n" }
                elseif ($head -match '^\w+ /away') { & $send "HTTP/1.1 302 Found`r`nLocation: https://evil.example.invalid/`r`nContent-Length: 0`r`nConnection: close`r`n`r`n" }
                elseif ($head -match '^\w+ /latest') { & $send "HTTP/1.1 302 Found`r`nLocation: https://github.com/larpxiaohu/xiaohu-launcher/releases/tag/v4.9.9`r`nContent-Length: 0`r`nConnection: close`r`n`r`n" }
                elseif ($head -match '^\w+ /drip') { & $send $open; for ($i = 0; $i -lt 100 -and -not $Seen.Stop; $i++) { & $send ' '; Start-Sleep -Milliseconds 100 } }
                elseif ($head -match '^\w+ /flood') { & $send $open; $x = 'x' * 60000; for ($i = 0; $i -lt 2000 -and -not $Seen.Stop; $i++) { & $send $x } }
                else { for ($i = 0; $i -lt 40 -and -not $Seen.Stop; $i++) { Start-Sleep -Milliseconds 100 } }
            } catch { } finally { $c.Close() }
        }
    }).AddArgument($listener).AddArgument($seen)
$run = $srv.BeginInvoke()
try {
    $took = @{}
    $req = { param($Path, $Ms) $c = [Diagnostics.Stopwatch]::StartNew(); $r = Invoke-UpdateSourceRequest -Url "http://127.0.0.1:$port/$Path" -TimeoutMs $Ms; $took[$Path] = $c.ElapsedMilliseconds; $r }
    $r = & $req 'good' 5000
    $names = @([regex]::Matches($seen.Head, '(?m)^([A-Za-z-]+):') | ForEach-Object { $_.Groups[1].Value } | Sort-Object)
    Say ($r.Ok -and $r.Body -ceq '{}' -and -not @($names | Where-Object { $_ -notin 'Accept', 'Connection', 'Host', 'User-Agent' }).Count -and $seen.Head -match 'User-Agent: Xiaohu-Launcher\r' -and $seen.Head -notmatch '(?i)cookie|authorization|referer') "a request tells nothing about the player ($($names -join ', '))"
    $r = & $req 'gone' 5000; Say (-not $r.Ok -and $r.StatusCode -eq 404 -and -not $r.Offline) '404 is an answer, not "offline"'
    $r = & $req 'away' 5000; Say (-not $r.Ok -and $r.StatusCode -eq 302 -and $r.Location -like 'https://evil*') 'a redirect is handed back, not followed'
    $r = & $req 'flood' 5000; Say (-not $r.Ok -and $r.Error -match 'too much') "an answer without end is cut off ($($took.flood) ms)"
    $r = & $req 'drip' 1000; Say (-not $r.Ok -and $took.drip -lt 3000) "a host that sends a letter now and then is left after the time limit of 1000 ms ($($took.drip) ms)"
    $r = & $req 'mute' 1000; Say (-not $r.Ok -and $took.mute -lt 3000) "a host that says nothing is left after the time limit of 1000 ms ($($took.mute) ms)"
    $r403 = Invoke-UpdateHttpGetText -Url "http://127.0.0.1:$port/limit" -TimeoutMs 5000
    Say (-not $r403.Ok -and $r403.StatusCode -eq 403 -and -not $r403.Offline) 'Invoke-UpdateHttpGetText unwraps HTTP 403 WebException instead of reporting offline'
    $rRed = Resolve-LatestReleaseByRedirect -LatestPageUrl "http://127.0.0.1:$port/latest" -TimeoutMs 5000
    Say ($rRed.Ok -and $rRed.Tag -ceq 'v4.9.9') 'Resolve-LatestReleaseByRedirect resolves HTTP 302 Location tag over real HTTP'
    $rFb = Invoke-CheckReleaseUpdate -LocalVersion '4.3.3' -ApiUrl "http://127.0.0.1:$port/limit" -LatestPageUrl "http://127.0.0.1:$port/latest"
    Say ($rFb.Ok -and $rFb.HasUpdate -and $rFb.ViaRedirect -and $rFb.RemoteVersion -ceq '4.9.9') 'Invoke-CheckReleaseUpdate falls back to /releases/latest on real HTTP 403'
    $cw = [Diagnostics.Stopwatch]::StartNew(); $rMute = Invoke-UpdateHttpGetText -Url "http://127.0.0.1:$port/mute" -TimeoutMs 400
    Say (-not $rMute.Ok -and $rMute.Offline -and $cw.ElapsedMilliseconds -lt 2500) "Invoke-UpdateHttpGetText aborts silent host after timeout ($($cw.ElapsedMilliseconds) ms)"
} finally { $seen.Stop = $true; [void]$run.AsyncWaitHandle.WaitOne(6000); $listener.Stop(); $srv.Dispose() }

# A home in false hands: it can shout a high number, but what it hands out is refused and the package of the other home goes in.
$kg = Get-SshKeygenPath
if ($kg) {
    $box = Join-Path $Work ('upd-two-' + [guid]::NewGuid().ToString('N').Substring(0, 6)); [void][IO.Directory]::CreateDirectory($box)
    try {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $sign = { param($a) $psi = New-Object Diagnostics.ProcessStartInfo($kg, $a); $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true; $psi.RedirectStandardError = $true; $psi.RedirectStandardOutput = $true; $p = [Diagnostics.Process]::Start($psi); [void]$p.StandardError.ReadToEnd(); $p.WaitForExit() }
        # (Keys made here and thrown away with the folder.)
        foreach ($k in 'ours', 'theirs') { & $sign "-q -t ed25519 -N `"`" -C test -f `"$box\$k`"" }
        $pack = {
            param([string]$Name, [string]$Version, [string]$Key)
            $d = "$box\src-$Name\X"; [void][IO.Directory]::CreateDirectory("$d\RELEASE")
            [IO.File]::WriteAllText("$d\VERSION", "$Version`n"); [IO.File]::WriteAllText("$d\what.txt", $Name)
            [IO.File]::WriteAllText("$d\RELEASE\MANIFEST.txt", "$((Get-FileHash -LiteralPath "$d\VERSION" -Algorithm SHA256).Hash)  VERSION`n$((Get-FileHash -LiteralPath "$d\what.txt" -Algorithm SHA256).Hash)  what.txt`n")
            & $sign "-Y sign -f `"$box\$Key`" -n file `"$d\RELEASE\MANIFEST.txt`""
            [IO.Compression.ZipFile]::CreateFromDirectory("$box\src-$Name", "$box\$Name.zip")
            & $sign "-Y sign -f `"$box\$Key`" -n file `"$box\$Name.zip`""
        }
        & $pack 'real' '4.3.0' 'ours'; & $pack 'fake' '99.0.0' 'theirs'; & $pack 'old' '4.0.0' 'ours'
        foreach ($case in @('fake', 'signed by another key', 'verify-zip'), @('old', 'an old release of ours under a new number', 'verify-version'), @('', 'a package that does not come', 'download')) {
            $inst = "$box\inst-$($case[2])"; [void][IO.Directory]::CreateDirectory("$inst\RELEASE")
            [IO.File]::Copy("$box\ours.pub", "$inst\RELEASE\release-key.pub"); [IO.File]::WriteAllText("$inst\VERSION", "4.2.0`n"); [IO.File]::WriteAllText("$inst\what.txt", 'before')
            $u = Look '4.2.0' @{ $gh.Api = New-Reply 200 (New-GitHubBody 'v4.3.0'); $fj.Api = New-Reply 200 (New-ForgejoBody 'v99.0.0') }
            $script:fetched = @()
            $give = {
                param($url, $out, $headers, $onProg)
                $script:fetched += $url
                $from = if ($url -like 'https://git.example.invalid/*') { $case[0] } else { 'real' }
                if (-not $from) { return @{ Ok = $false; Bytes = 0; Offline = $true; Error = 'gone' } }
                [IO.File]::Copy("$box\$from.zip$(if ($url -like '*.sig') { '.sig' })", $out, $true); @{ Ok = $true; Bytes = 1; Offline = $false; Error = '' }
            }
            $alone = Invoke-PrepareAndApplyUpdate -InstallDir $inst -UpdateInfo $u -KeygenPath $kg -HttpDownload $give -NoRestart
            $still = [IO.File]::ReadAllText("$inst\what.txt")
            $res = Invoke-PrepareAndApplyUpdateOffers -InstallDir $inst -UpdateInfo $u -With @{ KeygenPath = $kg; HttpDownload = $give; NoRestart = $true }
            try { $res.Lock.Dispose() } catch { }
            Say ($u.RemoteVersion -ceq '99.0.0' -and -not $alone.Ok -and $alone.Stage -ceq $case[2] -and $still -ceq 'before' -and $res.Ok -and $res.NewVersion -ceq '4.3.0' -and [IO.File]::ReadAllText("$inst\what.txt") -ceq 'real') "$($case[1]) at one home: not taken ($($alone.Stage)), and the update of the other home goes in"
        }
        $lone = Invoke-PrepareAndApplyUpdateOffers -InstallDir $inst -UpdateInfo @{ HasAssets = $false; MissingError = 'none' }
        Say (-not $lone.Ok -and $lone.Stage -ceq 'guard' -and $lone.Error -ceq 'none') 'one offer alone ends as it always did'
    } finally { Remove-Item -LiteralPath $box -Recurse -Force -ErrorAction SilentlyContinue }
} else { Write-Host 'skipped: this Windows has no ssh-keygen, so the packages of two homes were not tried' }

# 5. All 11 launcher locales carry every launcher.update.* key with matching placeholders
$locDir = Join-Path $repo 'locales'
if ([IO.Directory]::Exists($locDir)) {
    $wantKeys = @('launcher.update.open_page', 'launcher.update.title_scanner', 'launcher.update.scanner_took', 'launcher.update.fallback_fail', 'launcher.update.via_redirect', 'launcher.ui.update_prompt', 'launcher.new.frame.update.prompt', 'launcher.new.frame.update.now', 'launcher.new.frame.update.later')
    $marks = { param([string]$s) (@([regex]::Matches($s, '\{\d\}') | ForEach-Object { $_.Value } | Sort-Object -Unique)) -join '' }
    $enObj = ([IO.File]::ReadAllText((Join-Path $locDir 'en.json'), [Text.Encoding]::UTF8)) | ConvertFrom-Json
    $enMap = @{}
    foreach ($p in $enObj.messages.PSObject.Properties) { $enMap[$p.Name] = [string]$p.Value }
    $badLocs = @()
    foreach ($f in @(Get-ChildItem -LiteralPath $locDir -Filter '*.json' | Sort-Object Name)) {
        $obj = ([IO.File]::ReadAllText($f.FullName, [Text.Encoding]::UTF8)) | ConvertFrom-Json
        $mine = @{}
        foreach ($p in $obj.messages.PSObject.Properties) { $mine[$p.Name] = [string]$p.Value }
        foreach ($k in $wantKeys) {
            if (-not $mine.ContainsKey($k) -or -not $mine[$k]) { $badLocs += "$($f.Name):missing:$k" }
            elseif ((& $marks $mine[$k]) -cne (& $marks $enMap[$k])) { $badLocs += "$($f.Name):marks:$k" }
        }
    }
    Say ($badLocs.Count -eq 0) "all 11 locales carry all $($wantKeys.Count) launcher.update.* keys with matching placeholders$(if ($badLocs.Count) { ": $($badLocs -join ', ')" })"
}

# 7. Every-start 10-minute cooldown, hourly check, unwritable launcher.ini fallback, prompt title, per-session Later dismissal.
$tBase = [DateTime]::SpecifyKind([DateTime]::new(2027, 1, 2, 14, 0, 0), [DateTimeKind]::Utc)
$cdDir = Join-Path $Work ('upd-cd-' + [guid]::NewGuid().ToString('N').Substring(0, 6))
[void][IO.Directory]::CreateDirectory($cdDir)
try {
    Say ($UpdateCheckCooldownMinutes -eq 10.0 -and $UpdateCheckHourlyMinutes -eq 60.0 -and $UpdateAutoTimeoutMs -gt 0 -and $UpdateAutoTimeoutMs -le 8000) "shipped intervals and auto timeout are 10m / 60m / ${UpdateAutoTimeoutMs}ms"
    $null = Set-LastUpdateCheckUtc $cdDir $tBase
    $iniCd = Read-LauncherIni $cdDir
    $skip3m = -not (Test-ShouldAutoCheckUpdate $iniCd $tBase.AddMinutes(3))
    $run11m = Test-ShouldAutoCheckUpdate $iniCd $tBase.AddMinutes(11)
    $null = Set-LastUpdateCheckUtc $cdDir $tBase $CameraSuiteCheckIniKey
    $dailyStill = (-not (Test-ShouldAutoCheckUpdate (Read-LauncherIni $cdDir) $tBase.AddHours(3) $CameraSuiteCheckIniKey)) -and (Test-ShouldAutoCheckUpdate (Read-LauncherIni $cdDir) $tBase.AddHours(25) $CameraSuiteCheckIniKey)
    Say ($skip3m -and $run11m -and $dailyStill) 'startup check rests 10 min (not 24h) while daily camera-suite key stays 24h'

    # Hourly check + unwritable/read-only launcher.ini: in-memory timestamp still throttles hourly ticks and unread ini still checks on startup.
    $hrSkip = -not (Test-ShouldAutoCheckUpdate $iniCd $tBase.AddMinutes(30) $UpdateCheckIniKey $UpdateCheckHourlyMinutes $tBase)
    $hrDue = Test-ShouldAutoCheckUpdate $iniCd $tBase.AddMinutes(61) $UpdateCheckIniKey $UpdateCheckHourlyMinutes $tBase
    $iniRoPath = Join-Path $cdDir $IniName
    [IO.File]::SetAttributes($iniRoPath, [IO.FileAttributes]::ReadOnly)
    $roCaught = $false
    try { $null = Set-LastUpdateCheckUtc $cdDir $tBase.AddMinutes(15) } catch { $roCaught = $true }
    [IO.File]::SetAttributes($iniRoPath, [IO.FileAttributes]::Normal)
    $memGuardsRo = (-not (Test-ShouldAutoCheckUpdate $iniCd $tBase.AddMinutes(40) $UpdateCheckIniKey $UpdateCheckHourlyMinutes $tBase.AddMinutes(15))) -and (Test-ShouldAutoCheckUpdate @{ '?unread' = '1' } $tBase.AddMinutes(15))
    Say ($hrSkip -and $hrDue -and $roCaught -and $memGuardsRo) 'hourly interval respects 60 min and falls back to in-memory timestamp when launcher.ini is read-only'

    # Waiting update stamp + prompt text + per-session Later dismissal.
    $stSame = Get-UpdateCheckStamp @{ Ok = $true; HasUpdate = $false } $tBase
    $stNew = Get-UpdateCheckStamp @{ Ok = $true; HasUpdate = $true } $tBase
    $nextStartAfterLater = Test-ShouldAutoCheckUpdate @{ $UpdateCheckIniKey = $stNew.ToString('yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture) } $tBase.AddMinutes(2)
    $nextStartSame = Test-ShouldAutoCheckUpdate @{ $UpdateCheckIniKey = $stSame.ToString('yyyy-MM-ddTHH:mm:ssZ', [Globalization.CultureInfo]::InvariantCulture) } $tBase.AddMinutes(2)
    Say ($nextStartAfterLater -and (-not $nextStartSame) -and (Get-UpdateOfferTitle '4.3.4') -ceq 'Xiaohu 4.3.4 is out. Download now?' -and (Get-UpdateOfferTitle 'v4.3.4') -ceq 'Xiaohu 4.3.4 is out. Download now?' -and (Test-UpdateOfferDismissed '4.3.4' '4.3.4') -and (-not (Test-UpdateOfferDismissed '4.3.4' '4.3.5')) -and (-not (Test-UpdateOfferDismissed '' '4.3.4'))) 'prompt wording, Later dismissal for current session only, and next-start re-offer work'
} finally {
    if ([IO.Directory]::Exists($cdDir)) { Remove-Item -LiteralPath $cdDir -Recurse -Force -ErrorAction SilentlyContinue }
}

if ($bad -gt 0) { Write-Host "$bad FAILED"; exit 1 }
Write-Host "update-fallback: all ok (PowerShell $($PSVersionTable.PSVersion))"
exit 0
