#Requires -RunAsAdministrator
<#
.SYNOPSIS
    Update Windows Tetherly daemon, CLI, and Tauri desktop shell directly from an official GitHub Release tag.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File "E:\code\tetherly-mobile\scripts\update-windows-release.ps1" -Tag v0.6.5
    powershell -ExecutionPolicy Bypass -File ".\scripts\update-windows-release.ps1"
#>
param(
    [string]$Tag = '',
    [string]$Repo = 'dengyie/tetherly',
    [int]$UiPort = 45716,
    [string]$StagingDir = '',
    [switch]$SkipShellMsi
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$ProtectedNames = @('easytier-core', 'komari-agent', 'sshd', 'verge-mihomo', 'SRBMiner-MULTI')

function Resolve-RegisteredShellPath {
    param([string]$CommandLine)
    if ([string]::IsNullOrWhiteSpace($CommandLine)) {
        return $null
    }
    $exePath = if ($CommandLine -match '^\s*"([^"]+)"') {
        $Matches[1]
    } else {
        ($CommandLine.Trim() -split '\s+')[0]
    }
    if ([string]::IsNullOrWhiteSpace($exePath) -or -not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
        return $null
    }
    $item = Get-Item -LiteralPath $exePath -ErrorAction SilentlyContinue
    if (-not $item) {
        return $null
    }
    $longPath = $item.FullName
    try {
        $fso = New-Object -ComObject Scripting.FileSystemObject
        $longPath = $fso.GetFile($item.FullName).Path
    } catch {
        # Keep FullName when Scripting.FileSystemObject is unavailable.
    }
    $leaf = [System.IO.Path]::GetFileName($longPath)
    if ($leaf -ieq 'tetherly-shell.exe') {
        return $longPath
    }
    $vi = $item.VersionInfo
    $origName = if ($vi -and $vi.OriginalFilename) { [string]$vi.OriginalFilename } else { '' }
    $prodName = if ($vi -and $vi.ProductName) { [string]$vi.ProductName } else { '' }
    if (($leaf -match '^TETHER~[0-9]+\.EXE$') -and (($origName -match 'tetherly-shell') -or ($prodName -match 'Tetherly'))) {
        $canonicalSibling = Join-Path ([System.IO.Path]::GetDirectoryName($item.FullName)) 'tetherly-shell.exe'
        if (Test-Path -LiteralPath $canonicalSibling -PathType Leaf) {
            return $canonicalSibling
        }
        return $longPath
    }
    return $null
}

function Resolve-ReleaseTag {
    param(
        [string]$RequestedTag,
        [string]$RepoSlug
    )
    if (-not [string]::IsNullOrWhiteSpace($RequestedTag)) {
        return $RequestedTag.Trim()
    }
    Write-Host "==> Resolving latest GitHub Release tag for $RepoSlug..."
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        $resolved = (& gh release view --repo $RepoSlug --json tagName -q .tagName 2>$null)
        if ($LASTEXITCODE -eq 0 -and -not [string]::IsNullOrWhiteSpace($resolved)) {
            return $resolved.Trim()
        }
    }
    $latest = Invoke-RestMethod -Uri "https://api.github.com/repos/$RepoSlug/releases/latest" -Headers @{
        'User-Agent' = 'Tetherly-Windows-Updater'
        'Accept'     = 'application/vnd.github+json'
    } -TimeoutSec 20
    if (-not $latest -or [string]::IsNullOrWhiteSpace([string]$latest.tag_name)) {
        throw "Could not resolve latest release tag for $RepoSlug."
    }
    return ([string]$latest.tag_name).Trim()
}

function Resolve-TetherlyDataDir {
    param([object]$LiveProcCim)
    if ($LiveProcCim -and $LiveProcCim.CommandLine -match '--data-dir\s+(?:"([^"]+)"|(\S+))') {
        $cmdDir = if ($Matches[1]) { $Matches[1] } else { $Matches[2] }
        if (-not [string]::IsNullOrWhiteSpace($cmdDir)) {
            return $cmdDir
        }
    }
    try {
        $userName = (Get-CimInstance Win32_ComputerSystem).UserName
        if ($userName) {
            $sid = ([System.Security.Principal.NTAccount]$userName).Translate([System.Security.Principal.SecurityIdentifier]).Value
            $prof = (Get-ItemProperty -LiteralPath "Registry::HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$sid" -ErrorAction Stop).ProfileImagePath
            if ($prof) {
                return (Join-Path $prof 'AppData\Local\tetherly')
            }
        }
    } catch {
        # Fallback below
    }
    if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        return (Join-Path $env:LOCALAPPDATA 'tetherly')
    }
    return 'C:\ProgramData\tetherly'
}

function Parse-Sha256Sums {
    param([string]$SumsPath)
    if (-not (Test-Path -LiteralPath $SumsPath)) {
        throw "Missing SHA256SUMS manifest at $SumsPath"
    }
    $map = @{}
    foreach ($line in (Get-Content -LiteralPath $SumsPath -ErrorAction Stop)) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?\.?/?(.+?)\s*$') {
            $map[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
        }
    }
    if ($map.Count -eq 0) {
        throw "No SHA-256 entries parsed from $SumsPath"
    }
    return $map
}

function Assert-AssetDigest {
    param(
        [string]$FilePath,
        [string]$AssetName,
        [hashtable]$DigestMap
    )
    if (-not (Test-Path -LiteralPath $FilePath)) {
        throw "Missing release asset: $FilePath"
    }
    if (-not $DigestMap.ContainsKey($AssetName)) {
        throw "SHA256SUMS does not contain an entry for $AssetName"
    }
    $expected = $DigestMap[$AssetName]
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $FilePath).Hash.ToLowerInvariant()
    if ($actual -ne $expected) {
        throw "SHA-256 mismatch for $AssetName (expected $expected, got $actual)"
    }
}

function Ensure-ReleaseAsset {
    param(
        [string]$AssetName,
        [string]$DestDir,
        [string]$ReleaseTag,
        [string]$RepoSlug,
        [string]$LocalStagingDir,
        [hashtable]$DigestMap
    )
    $dest = Join-Path $DestDir $AssetName
    if (-not [string]::IsNullOrWhiteSpace($LocalStagingDir)) {
        $src = Join-Path $LocalStagingDir $AssetName
        if (Test-Path -LiteralPath $src) {
            Copy-Item -LiteralPath $src -Destination $dest -Force
        }
    }
    if (Test-Path -LiteralPath $dest) {
        if ($null -eq $DigestMap) {
            return $dest
        }
        $expected = $DigestMap[$AssetName]
        if ($expected) {
            $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $dest).Hash.ToLowerInvariant()
            if ($actual -eq $expected) {
                return $dest
            }
        }
    }

    Write-Host "    Downloading $AssetName ($ReleaseTag)..."
    $downloaded = $false
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        & gh release download $ReleaseTag --repo $RepoSlug -p $AssetName -D $DestDir --clobber | Out-Null
        if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $dest)) {
            $downloaded = $true
        }
    }
    if (-not $downloaded) {
        $url = "https://github.com/$RepoSlug/releases/download/$ReleaseTag/$AssetName"
        Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $dest -TimeoutSec 120
    }
    return $dest
}

function Get-DaemonAuthHeaders {
    param([string]$DataDir)
    $apiTokenPath = Join-Path $DataDir 'api.token'
    if (Test-Path -LiteralPath $apiTokenPath) {
        $tok = (Get-Content -Raw -LiteralPath $apiTokenPath).Trim()
        if ($tok) {
            return @{ 'X-Tetherly-Token' = $tok }
        }
    }
    foreach ($candidate in @((Join-Path $DataDir 'client.token'), 'C:\ProgramData\tetherly\client.token')) {
        if (Test-Path -LiteralPath $candidate) {
            $tok = (Get-Content -Raw -LiteralPath $candidate).Trim()
            if ($tok) {
                return @{ 'Authorization' = "Bearer $tok" }
            }
        }
    }
    throw "Missing api.token / client.token under $DataDir"
}

$Tag = Resolve-ReleaseTag -RequestedTag $Tag -RepoSlug $Repo
if ($Tag -notmatch '^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$') {
    throw "Invalid release tag format '$Tag' (expected vX.Y.Z)."
}
$ExpectedVersion = $Tag.Substring(1)

Write-Host "==> Target Release: $Repo @ $Tag (version $ExpectedVersion)"

$oldProcCim = Get-CimInstance Win32_Process |
    Where-Object { $_.Name -eq 'tetherly.exe' -and $_.SessionId -ne 0 -and $_.CommandLine -match '(^|\s)run(\s|$)' } |
    Select-Object -First 1

$DataDir = Resolve-TetherlyDataDir -LiveProcCim $oldProcCim
$UpdatesDir = Join-Path $DataDir 'updates'
$ReleaseDir = Join-Path $UpdatesDir "release-$Tag"
New-Item -ItemType Directory -Force -Path $UpdatesDir | Out-Null
New-Item -ItemType Directory -Force -Path $ReleaseDir | Out-Null

Write-Host "==> DataDir: $DataDir"
Write-Host "==> Release Cache: $ReleaseDir"

Write-Host '==> Recording live protected processes...'
$protectedBefore = @{}
foreach ($name in $ProtectedNames) {
    $pids = @(Get-Process -Name $name -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id | Sort-Object)
    if ($pids.Count -gt 0) {
        $protectedBefore[$name] = $pids
        Write-Host ("    {0}: [{1}]" -f $name, ($pids -join ', '))
    }
}

$sumsPath = Ensure-ReleaseAsset -AssetName 'SHA256SUMS' -DestDir $ReleaseDir -ReleaseTag $Tag -RepoSlug $Repo -LocalStagingDir $StagingDir -DigestMap $null
$digestMap = Parse-Sha256Sums -SumsPath $sumsPath

$daemonAsset = 'tetherly-windows-x86_64.exe'
$cliAsset = 'tetherly-cli-windows-x86_64.exe'
$msiAsset = "Tetherly_${ExpectedVersion}_x64_en-US.msi"

$daemonDownload = Ensure-ReleaseAsset -AssetName $daemonAsset -DestDir $ReleaseDir -ReleaseTag $Tag -RepoSlug $Repo -LocalStagingDir $StagingDir -DigestMap $digestMap
$cliDownload = Ensure-ReleaseAsset -AssetName $cliAsset -DestDir $ReleaseDir -ReleaseTag $Tag -RepoSlug $Repo -LocalStagingDir $StagingDir -DigestMap $digestMap
Assert-AssetDigest -FilePath $daemonDownload -AssetName $daemonAsset -DigestMap $digestMap
Assert-AssetDigest -FilePath $cliDownload -AssetName $cliAsset -DigestMap $digestMap

$msiDownload = $null
if (-not $SkipShellMsi) {
    $msiDownload = Ensure-ReleaseAsset -AssetName $msiAsset -DestDir $ReleaseDir -ReleaseTag $Tag -RepoSlug $Repo -LocalStagingDir $StagingDir -DigestMap $digestMap
    Assert-AssetDigest -FilePath $msiDownload -AssetName $msiAsset -DigestMap $digestMap
}
Write-Host '==> All release asset SHA-256 digests verified cleanly.'

$pfDir = Join-Path $env:ProgramFiles 'Tetherly'
$targetDirs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
if (Test-Path -LiteralPath $pfDir) {
    [void]$targetDirs.Add($pfDir)
}

$oldPid = $null
$oldStartTicks = $null
$oldExe = $null
$oldSha256 = $null

if ($oldProcCim) {
    $procObj = Get-Process -Id $oldProcCim.ProcessId -ErrorAction Stop
    $oldPid = [int]$procObj.Id
    $oldStartTicks = $procObj.StartTime.ToUniversalTime().Ticks
    $oldExe = if ($procObj.Path) { $procObj.Path } else { $oldProcCim.ExecutablePath }
    if (-not $oldExe) {
        throw 'Could not resolve executable path of running tetherly.exe'
    }
    $oldSha256 = (Get-FileHash -Algorithm SHA256 -LiteralPath $oldExe).Hash.ToLowerInvariant()
    [void]$targetDirs.Add((Split-Path -Parent $oldExe))
    Write-Host "    Live Session-1 daemon: PID=$oldPid, Exe=$oldExe"
} else {
    [void]$targetDirs.Add($pfDir)
    Write-Host '    No live Session-1 tetherly.exe found; will bootstrap into Program Files.'
}

if (-not $SkipShellMsi -and $msiDownload) {
    Write-Host "==> Installing Tauri desktop shell via $msiAsset..."
    Get-Process -Name 'tetherly-shell', 'TETHER~1' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300
    $tempMsi = Join-Path $env:TEMP ("tetherly-shell-$Tag.msi")
    $msiLog = Join-Path $env:TEMP ("tetherly-shell-$Tag.msi.log")
    Copy-Item -LiteralPath $msiDownload -Destination $tempMsi -Force
    try {
        $msiProc = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/i', $tempMsi, '/qn', '/norestart', '/l*v', $msiLog) -Wait -PassThru
        if ($msiProc.ExitCode -ne 0 -and $msiProc.ExitCode -ne 3010) {
            throw "msiexec failed with exit code $($msiProc.ExitCode) (see $msiLog)"
        }
    } finally {
        Remove-Item -LiteralPath $tempMsi -Force -ErrorAction SilentlyContinue
    }
    $schemeCmd = (Get-ItemProperty -LiteralPath 'Registry::HKEY_CLASSES_ROOT\tetherly\shell\open\command' -ErrorAction SilentlyContinue).'(default)'
    $resolvedShell = Resolve-RegisteredShellPath -CommandLine $schemeCmd
    if (-not $resolvedShell) {
        throw "Unexpected tetherly:// URL handler after MSI install: '$schemeCmd'"
    }
    Write-Host "    MSI exit=$($msiProc.ExitCode), tetherly:// -> $schemeCmd (resolved: $resolvedShell)"
}

Write-Host '==> Deploying tetherly-cli.exe...'
foreach ($dir in $targetDirs) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Copy-Item -LiteralPath $cliDownload -Destination (Join-Path $dir 'tetherly-cli.exe') -Force
}

$stagedExe = Join-Path $UpdatesDir "tetherly-$Tag.exe"
Copy-Item -LiteralPath $daemonDownload -Destination $stagedExe -Force

$headers = Get-DaemonAuthHeaders -DataDir $DataDir
$upgradeStartedUtc = [DateTime]::UtcNow

if ($oldPid) {
    Write-Host '==> Triggering atomic NTFS hot-swap via POST /api/v1/system/restart...'
    $restartBody = @{ replacement_path = $stagedExe } | ConvertTo-Json -Compress
    $restartResp = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/system/restart" -Method Post -Headers $headers -Body $restartBody -ContentType 'application/json' -TimeoutSec 5
    Write-Host ('    Restart response: ' + ($restartResp | ConvertTo-Json -Compress))
    if ([int]$restartResp.old_pid -ne $oldPid) {
        throw "Unexpected old_pid in restart response: expected $oldPid, got $($restartResp.old_pid)"
    }

    for ($w = 0; $w -lt 20; $w++) {
        if (-not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Milliseconds 200
    }
    Start-Sleep -Milliseconds 600
    if (@(Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue).Count -eq 0) {
        Start-ScheduledTask -TaskName 'TetherlySystemLauncher' -ErrorAction SilentlyContinue
    }
} else {
    New-Item -ItemType Directory -Force -Path $pfDir | Out-Null
    $targetExe = Join-Path $pfDir 'tetherly.exe'
    Copy-Item -LiteralPath $stagedExe -Destination $targetExe -Force
    & $targetExe service install --json | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "tetherly.exe service install failed (exit $LASTEXITCODE)"
    }
    Start-ScheduledTask -TaskName 'TetherlySystemLauncher'
}

Write-Host "==> Waiting for upgraded daemon (expected version $ExpectedVersion)..."
$ready = $false
$newPid = $null
$liveVersion = $null
for ($i = 0; $i -lt 50; $i++) {
    Start-Sleep -Milliseconds 500
    try {
        $freshHeaders = Get-DaemonAuthHeaders -DataDir $DataDir
        $d = Get-CimInstance Win32_Process |
            Where-Object { $_.Name -eq 'tetherly.exe' -and $_.SessionId -ne 0 -and $_.CommandLine -match '(^|\s)run(\s|$)' } |
            Select-Object -First 1
        $h = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/health" -TimeoutSec 2 -ErrorAction Stop
        $s = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/system" -Headers $freshHeaders -TimeoutSec 2 -ErrorAction Stop
        if ($d -and $h.ok -and $s.pid -and ([string]$h.version -eq $ExpectedVersion)) {
            $pNow = Get-Process -Id $d.ProcessId -ErrorAction SilentlyContinue
            if ($pNow) {
                $ticksNow = $pNow.StartTime.ToUniversalTime().Ticks
                if ((-not $oldPid) -or (([int]$s.pid -ne $oldPid) -and ($ticksNow -ne $oldStartTicks))) {
                    $newPid = [int]$s.pid
                    $liveVersion = [string]$h.version
                    $headers = $freshHeaders
                    $ready = $true
                    break
                }
            }
        }
    } catch {
        # Retry while supervisor swaps
    }
}

if (-not $ready) {
    $diagProcs = @(Get-CimInstance Win32_Process -Filter "Name='tetherly.exe'" -ErrorAction SilentlyContinue | ForEach-Object { "PID=$($_.ProcessId)/Sess=$($_.SessionId)" })
    Write-Host ('    Diagnostics - tetherly.exe processes: [' + ($diagProcs -join ', ') + ']')
    $crashJsonPath = Join-Path $DataDir 'last_crash.json'
    if (Test-Path -LiteralPath $crashJsonPath) {
        $crashItem = Get-Item -LiteralPath $crashJsonPath -ErrorAction SilentlyContinue
        if ($crashItem -and $crashItem.LastWriteTimeUtc -ge $upgradeStartedUtc) {
            Write-Host ('    Diagnostics - last_crash.json: ' + (Get-Content -Raw -LiteralPath $crashJsonPath))
        }
    }
    if ($oldExe -and $oldSha256) {
        Write-Warning 'New daemon did not pass health gate within timeout; rolling back to previous binary...'
        Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
        $backup = Get-ChildItem -LiteralPath (Split-Path -Parent $oldExe) -Filter 'tetherly.exe.old.*' -ErrorAction SilentlyContinue |
            Where-Object { (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant() -eq $oldSha256 } |
            Select-Object -First 1
        if ($backup) {
            Move-Item -LiteralPath $backup.FullName -Destination $oldExe -Force
            Start-ScheduledTask -TaskName 'TetherlySystemLauncher' -ErrorAction SilentlyContinue
        }
    }
    throw "Upgrade to $Tag failed health gate."
}

Write-Host "==> Upgraded daemon ready: PID=$newPid, version=$liveVersion"

if (-not (Get-Process -Name 'tetherly-shell', 'TETHER~1' -ErrorAction SilentlyContinue)) {
    Write-Host '==> Relaunching desktop tray shell as interactive user...'
    try {
        $schemeCmd = (Get-ItemProperty -LiteralPath 'Registry::HKEY_CLASSES_ROOT\tetherly\shell\open\command' -ErrorAction SilentlyContinue).'(default)'
        $resolvedShell = Resolve-RegisteredShellPath -CommandLine $schemeCmd
        $pfShell = Join-Path $pfDir 'tetherly-shell.exe'
        $shellExe = if (Test-Path -LiteralPath $pfShell -PathType Leaf) {
            $pfShell
        } elseif ($resolvedShell) {
            $resolvedShell
        } else {
            $pfShell
        }
        $consoleUser = (Get-CimInstance Win32_ComputerSystem).UserName
        if ($consoleUser -and (Test-Path -LiteralPath $shellExe)) {
            $taskName = 'TetherlyClientRelaunch'
            $action = New-ScheduledTaskAction -Execute $shellExe -Argument '--minimized'
            $principal = New-ScheduledTaskPrincipal -UserId $consoleUser -LogonType Interactive -RunLevel Limited
            $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
            Register-ScheduledTask -TaskName $taskName -Action $action -Principal $principal -Settings $settings -Force | Out-Null
            Start-ScheduledTask -TaskName $taskName
            Start-Sleep -Seconds 2
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false -ErrorAction SilentlyContinue
        }
    } catch {
        Write-Warning "Tray shell relaunch warning: $_"
    }
}

Write-Host '==> Verifying protected processes intact...'
foreach ($name in $protectedBefore.Keys) {
    $pidsAfter = @(Get-Process -Name $name -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Id | Sort-Object)
    $beforeStr = ($protectedBefore[$name] -join ',')
    $afterStr = ($pidsAfter -join ',')
    if ($beforeStr -ne $afterStr) {
        throw "Protected process $name changed PIDs! Before=[$beforeStr] After=[$afterStr]"
    }
    Write-Host "    $name intact: [$afterStr]"
}

$devicesResp = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/devices" -Headers $headers -TimeoutSec 5
$devicesList = if ($devicesResp.PSObject.Properties['devices']) { @($devicesResp.devices) } else { @($devicesResp) }
$audioStatus = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/remote/session/audio" -Headers $headers -TimeoutSec 5

Write-Host ''
Write-Host "SUCCESS: Windows Tetherly updated to $Tag (PID=$newPid, version=$liveVersion)." -ForegroundColor Green
Write-Host ('    Audio: ' + ($audioStatus | ConvertTo-Json -Compress))
Write-Host ("    Devices: $($devicesList.Count)")
Write-Host "    Dashboard: http://127.0.0.1:$UiPort/"
