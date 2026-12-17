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

function Get-RegisteredTetherlyCommand {
    $item = Get-ItemProperty -LiteralPath 'Registry::HKEY_CLASSES_ROOT\tetherly\shell\open\command' -ErrorAction SilentlyContinue
    if ($null -ne $item -and $item.PSObject.Properties['(default)']) {
        return [string]$item.'(default)'
    }
    return $null
}

function Get-LiveDaemonVersion {
    param([int]$Port)
    try {
        $h = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/api/v1/health" -TimeoutSec 3 -ErrorAction Stop
        if ($h -and $h.PSObject.Properties['version'] -and -not [string]::IsNullOrWhiteSpace([string]$h.version)) {
            return ([string]$h.version).Trim()
        }
    } catch {
        # Fallback below
    }
    return $null
}

function Test-SupportsProgramDataUpdates {
    param([string]$Version)
    if ([string]::IsNullOrWhiteSpace($Version)) {
        return $true
    }
    $clean = (($Version.Trim() -replace '^v', '') -split '[-+]', 2)[0]
    $parts = $clean -split '\.'
    if ($parts.Count -lt 3) {
        return $true
    }
    $maj = 0; $min = 0; $pat = 0
    if (-not ([int]::TryParse($parts[0], [ref]$maj) -and [int]::TryParse($parts[1], [ref]$min) -and [int]::TryParse($parts[2], [ref]$pat))) {
        return $true
    }
    if ($maj -ne 0) { return ($maj -gt 0) }
    if ($min -ne 6) { return ($min -gt 6) }
    return ($pat -ge 16)
}

function New-ProtectedSystemAdminAcl {
    param(
        [System.Security.Principal.SecurityIdentifier]$SysSid,
        [System.Security.Principal.SecurityIdentifier]$AdminSid
    )
    $newAcl = New-Object System.Security.AccessControl.DirectorySecurity
    $newAcl.SetAccessRuleProtection($true, $false)
    $inherit = [System.Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    $prop = [System.Security.AccessControl.PropagationFlags]::None
    $allow = [System.Security.AccessControl.AccessControlType]::Allow
    $newAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($SysSid, 'FullControl', $inherit, $prop, $allow)))
    $newAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($AdminSid, 'FullControl', $inherit, $prop, $allow)))
    return $newAcl
}

function Set-ProtectedSystemAdminAcl {
    param(
        [string]$DirPath,
        [System.Security.Principal.SecurityIdentifier]$SysSid,
        [System.Security.Principal.SecurityIdentifier]$AdminSid
    )
    Assert-NoReparseChain -Path $DirPath
    $item = Get-Item -LiteralPath $DirPath -Force
    if (-not $item.PSIsContainer) {
        throw "Refusing non-directory at system path: $DirPath"
    }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at system directory: $DirPath"
    }
    $curAcl = Get-Acl -LiteralPath $DirPath
    $curOwner = $curAcl.GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($curOwner -ne $SysSid -and $curOwner -ne $AdminSid) {
        throw "Refusing untrusted owner ($curOwner) at system directory: $DirPath"
    }
    [IO.Directory]::SetAccessControl($DirPath, (New-ProtectedSystemAdminAcl -SysSid $SysSid -AdminSid $AdminSid))
}

function Assert-NoReparseChain {
    param([string]$Path)
    $cur = $Path
    while (-not [string]::IsNullOrWhiteSpace($cur)) {
        if (Test-Path -LiteralPath $cur) {
            $item = Get-Item -LiteralPath $cur -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing reparse point/junction at: $cur"
            }
        }
        $parent = Split-Path -Parent $cur
        if ($parent -eq $cur) { break }
        $cur = $parent
    }
}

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

function Test-IsLocalSystemProcess {
    param([object]$ProcCim)
    if (-not $ProcCim) {
        return $false
    }
    try {
        $sidRes = Invoke-CimMethod -InputObject $ProcCim -MethodName GetOwnerSid -ErrorAction Stop
        if ($sidRes -and $sidRes.Sid -eq 'S-1-5-18') {
            return $true
        }
    } catch {
        # Fall back to owner name
    }
    try {
        $ownerRes = Invoke-CimMethod -InputObject $ProcCim -MethodName GetOwner -ErrorAction Stop
        if ($ownerRes -and $ownerRes.User -eq 'SYSTEM') {
            return $true
        }
    } catch {
        # Ignore
    }
    return $false
}

function Resolve-SystemUpdatesDir {
    param(
        [string]$DataDir,
        [bool]$IsLocalSystem
    )
    if ($IsLocalSystem) {
        $programData = if (-not [string]::IsNullOrWhiteSpace($env:ProgramData)) {
            $env:ProgramData
        } else {
            'C:\ProgramData'
        }
        return (Join-Path $programData 'Tetherly\updates')
    }
    return (Join-Path $DataDir 'updates')
}

function Ensure-SystemOwnedUpdatesDir {
    param([string]$UpdatesDir)
    $parentDir = Split-Path -Parent $UpdatesDir
    $sysSid = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-18')
    $adminSid = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544')
    Assert-NoReparseChain -Path $parentDir
    if (-not (Test-Path -LiteralPath $parentDir)) {
        [IO.Directory]::CreateDirectory($parentDir, (New-ProtectedSystemAdminAcl -SysSid $sysSid -AdminSid $adminSid)) | Out-Null
    }
    $parentItem = Get-Item -LiteralPath $parentDir -Force
    if (-not $parentItem.PSIsContainer) {
        throw "Refusing non-directory at system parent path: $parentDir"
    }
    if ($parentItem.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at system parent directory: $parentDir"
    }
    $parentAcl = Get-Acl -LiteralPath $parentDir
    $parentOwner = $parentAcl.GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($parentOwner -ne $sysSid -and $parentOwner -ne $adminSid) {
        throw "Refusing untrusted owner ($parentOwner) at system parent directory: $parentDir"
    }
    $writeOrGenericRights = ([int][System.Security.AccessControl.FileSystemRights]'Write,Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership') -bor 0x50000000
    $parentNeedsHardening = $false
    foreach ($rule in $parentAcl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and
            $rule.IdentityReference -ne $sysSid -and
            $rule.IdentityReference -ne $adminSid) {
            if ((([int]$rule.FileSystemRights -band $writeOrGenericRights) -ne 0) -or
                ($rule.InheritanceFlags -band [System.Security.AccessControl.InheritanceFlags]::ObjectInherit) -ne 0) {
                $parentNeedsHardening = $true
                break
            }
        }
    }
    if ($parentNeedsHardening) {
        Set-ProtectedSystemAdminAcl -DirPath $parentDir -SysSid $sysSid -AdminSid $adminSid
    }
    Assert-NoReparseChain -Path $UpdatesDir
    if (-not (Test-Path -LiteralPath $UpdatesDir)) {
        [IO.Directory]::CreateDirectory($UpdatesDir, (New-ProtectedSystemAdminAcl -SysSid $sysSid -AdminSid $adminSid)) | Out-Null
    }
    $item = Get-Item -LiteralPath $UpdatesDir -Force
    if (-not $item.PSIsContainer) {
        throw "Refusing non-directory at system updates path: $UpdatesDir"
    }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at system updates directory: $UpdatesDir"
    }
    $acl = Get-Acl -LiteralPath $UpdatesDir
    $ownerSid = $acl.GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($ownerSid -ne $sysSid -and $ownerSid -ne $adminSid) {
        throw "Refusing untrusted owner ($ownerSid) at system updates directory: $UpdatesDir"
    }
    $needsHardening = (-not $acl.AreAccessRulesProtected)
    if (-not $needsHardening) {
        foreach ($rule in $acl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
            if ($rule.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and
                $rule.IdentityReference -ne $sysSid -and
                $rule.IdentityReference -ne $adminSid) {
                $needsHardening = $true
                break
            }
        }
    }
    if ($needsHardening) {
        Set-ProtectedSystemAdminAcl -DirPath $UpdatesDir -SysSid $sysSid -AdminSid $adminSid
    }
}

function Get-ProtectedProcessSnapshot {
    $rows = @()
    $procNames = @('easytier-core', 'komari-agent', 'verge-mihomo', 'SRBMiner-MULTI')
    $live = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object { $procNames -contains [IO.Path]::GetFileNameWithoutExtension($_.Name) })
    foreach ($p in $live) {
        $rows += [pscustomobject]@{
            process_name = [IO.Path]::GetFileNameWithoutExtension($p.Name)
            pid          = [int]$p.ProcessId
            start_ticks  = [long]$p.CreationDate.ToUniversalTime().Ticks
        }
    }
    $sshdService = Get-CimInstance Win32_Service -Filter "Name='sshd'" -ErrorAction SilentlyContinue
    if ($sshdService -and $sshdService.State -eq 'Running' -and [int]$sshdService.ProcessId -gt 0) {
        $sshdProc = Get-CimInstance Win32_Process -Filter ("ProcessId={0}" -f [int]$sshdService.ProcessId) -ErrorAction SilentlyContinue
        if ($sshdProc) {
            $rows += [pscustomobject]@{
                process_name = 'sshd'
                pid          = [int]$sshdProc.ProcessId
                start_ticks  = [long]$sshdProc.CreationDate.ToUniversalTime().Ticks
            }
        }
    }
    return @($rows)
}

function Assert-ProtectedProcessesIntact {
    param([object[]]$Before)
    if (-not $Before -or $Before.Count -eq 0) {
        return
    }
    $after = Get-ProtectedProcessSnapshot
    $missing = @()
    foreach ($b in $Before) {
        $match = $after | Where-Object {
            $_.process_name -eq $b.process_name -and $_.pid -eq $b.pid -and $_.start_ticks -eq $b.start_ticks
        } | Select-Object -First 1
        if (-not $match) {
            $missing += ("{0} PID={1} start_ticks={2}" -f $b.process_name, $b.pid, $b.start_ticks)
        }
    }
    if ($missing.Count -gt 0) {
        throw ("Protected process instances stopped or changed (PID reuse/restart): " + ($missing -join ', '))
    }
    foreach ($name in ($Before | Select-Object -ExpandProperty process_name -Unique)) {
        $pids = @($Before | Where-Object { $_.process_name -eq $name } | ForEach-Object { $_.pid } | Sort-Object)
        Write-Host ("    {0} intact: [{1}]" -f $name, ($pids -join ', '))
    }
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
$isLocalSystem = if ($oldProcCim) {
    Test-IsLocalSystemProcess -ProcCim $oldProcCim
} else {
    # Script #Requires -RunAsAdministrator: fresh bootstrap registers TetherlySystemLauncher as LocalSystem.
    $true
}
$UpdatesDir = Resolve-SystemUpdatesDir -DataDir $DataDir -IsLocalSystem $isLocalSystem
$ReleaseDir = Join-Path $UpdatesDir "release-$Tag"
if ($isLocalSystem) {
    Ensure-SystemOwnedUpdatesDir -UpdatesDir $UpdatesDir
} else {
    New-Item -ItemType Directory -Force -Path $UpdatesDir | Out-Null
}
New-Item -ItemType Directory -Force -Path $ReleaseDir | Out-Null

Write-Host "==> DataDir: $DataDir"
Write-Host "==> UpdatesDir: $UpdatesDir (LocalSystem=$isLocalSystem)"
Write-Host "==> Release Cache: $ReleaseDir"

Write-Host '==> Recording live protected processes (PID + CreationDate.Ticks)...'
$protectedBefore = Get-ProtectedProcessSnapshot
foreach ($procEntry in $protectedBefore) {
    Write-Host ("    {0}: PID={1} start_ticks={2}" -f $procEntry.process_name, $procEntry.pid, $procEntry.start_ticks)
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
    $oldPid = [int]$oldProcCim.ProcessId
    $oldStartTicks = [long]$oldProcCim.CreationDate.ToUniversalTime().Ticks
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

$liveBeforeVersion = if ($oldProcCim) { Get-LiveDaemonVersion -Port $UiPort } else { $null }
if (-not $liveBeforeVersion -and $oldProcCim -and $oldProcCim.ExecutablePath -and (Test-Path -LiteralPath $oldProcCim.ExecutablePath)) {
    try {
        $pv = (Get-Item -LiteralPath $oldProcCim.ExecutablePath).VersionInfo.ProductVersion
        if (-not [string]::IsNullOrWhiteSpace($pv)) { $liveBeforeVersion = $pv.Trim() }
    } catch { }
}
$useLegacyRestartStaging = ($null -ne $oldProcCim) -and $isLocalSystem -and (-not (Test-SupportsProgramDataUpdates -Version $liveBeforeVersion))
$StagingUpdatesDir = if ($useLegacyRestartStaging) {
    $legacyDir = Join-Path $DataDir 'updates'
    Assert-NoReparseChain -Path $legacyDir
    if (-not (Test-Path -LiteralPath $legacyDir)) { New-Item -ItemType Directory -Force -Path $legacyDir | Out-Null }
    $legacyItem = Get-Item -LiteralPath $legacyDir -Force
    if ($legacyItem.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at legacy updates directory: $legacyDir"
    }
    Write-Host "==> Live daemon is v$liveBeforeVersion (< 0.6.16): staging one-hop replacement under $legacyDir"
    $legacyDir
} else {
    $UpdatesDir
}

$stagedExe = Join-Path $StagingUpdatesDir "tetherly-$Tag.exe"
Copy-Item -LiteralPath $daemonDownload -Destination $stagedExe -Force

$headers = $null
$upgradeStartedUtc = [DateTime]::UtcNow

if ($oldPid) {
    $headers = Get-DaemonAuthHeaders -DataDir $DataDir
    Write-Host '==> Triggering atomic NTFS hot-swap via POST /api/v1/system/restart...'
    $restartBody = @{ replacement_path = $stagedExe } | ConvertTo-Json -Compress
    $restartResp = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/system/restart" -Method Post -Headers $headers -Body $restartBody -ContentType 'application/json' -TimeoutSec 5
    Write-Host ('    Restart response: ' + ($restartResp | ConvertTo-Json -Compress))
    if ([int]$restartResp.old_pid -ne $oldPid) {
        throw "Unexpected old_pid in restart response: expected $oldPid, got $($restartResp.old_pid)"
    }

    for ($w = 0; $w -lt 20; $w++) {
        $stillOld = Get-CimInstance Win32_Process -Filter ("ProcessId={0}" -f $oldPid) -ErrorAction SilentlyContinue
        if (-not $stillOld -or ([long]$stillOld.CreationDate.ToUniversalTime().Ticks -ne $oldStartTicks)) {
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
            $ticksNow = [long]$d.CreationDate.ToUniversalTime().Ticks
            if ((-not $oldPid) -or (([int]$s.pid -ne $oldPid) -and ($ticksNow -ne $oldStartTicks))) {
                $newPid = [int]$s.pid
                $liveVersion = [string]$h.version
                $headers = $freshHeaders
                $ready = $true
                break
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
    $rollbackNote = 'no previous binary to roll back'
    if ($oldExe -and $oldSha256) {
        $alreadyRestored = (Test-Path -LiteralPath $oldExe -PathType Leaf) -and
            ((Get-FileHash -Algorithm SHA256 -LiteralPath $oldExe).Hash.ToLowerInvariant() -eq $oldSha256)
        $backup = $null
        if (-not $alreadyRestored) {
            $backup = Get-ChildItem -LiteralPath (Split-Path -Parent $oldExe) -Filter 'tetherly.exe.old.*' -ErrorAction SilentlyContinue |
                Where-Object { (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant() -eq $oldSha256 } |
                Select-Object -First 1
        }
        if ($alreadyRestored -or $backup) {
            Write-Warning 'New daemon did not pass health gate within timeout; rolling back to previous binary...'
            Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
            for ($w = 0; $w -lt 25 -and @(Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue).Count -gt 0; $w++) {
                Start-Sleep -Milliseconds 200
            }
            if (@(Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue).Count -gt 0) {
                $rollbackNote = 'tetherly process did not exit before rollback swap'
                Write-Warning "Rollback failed: $rollbackNote"
            } else {
                if (-not $alreadyRestored) {
                    Move-Item -LiteralPath $backup.FullName -Destination $oldExe -Force
                }
                $launcherTask = Get-ScheduledTask -TaskName 'TetherlySystemLauncher' -ErrorAction SilentlyContinue
                if (-not $launcherTask) {
                    $launcherTask = Get-ScheduledTask -TaskName 'TetherlyDaemon' -ErrorAction SilentlyContinue
                }
                if ($launcherTask) {
                    Start-ScheduledTask -TaskName $launcherTask.TaskName -ErrorAction SilentlyContinue
                } elseif (Get-Service -Name 'TetherlyDaemon' -ErrorAction SilentlyContinue) {
                    Start-Service -Name 'TetherlyDaemon' -ErrorAction SilentlyContinue
                } else {
                    Write-Warning 'Rollback warning: neither TetherlySystemLauncher nor TetherlyDaemon found'
                }
                $rollbackHealthy = $false
                for ($r = 0; $r -lt 20; $r++) {
                    Start-Sleep -Milliseconds 500
                    try {
                        $rh = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/health" -TimeoutSec 2 -ErrorAction Stop
                        if ($rh.ok) {
                            $rollbackHealthy = $true
                            break
                        }
                    } catch {
                        # Retry while rolled-back daemon boots
                    }
                }
                if ($rollbackHealthy) {
                    $rollbackNote = 'previous daemon restored and passed /api/v1/health'
                    Write-Warning "Rollback verified: $rollbackNote"
                } else {
                    $rollbackNote = 'previous daemon restored, but /api/v1/health did not recover within 10s'
                    Write-Warning "Rollback warning: $rollbackNote"
                }
            }
        } else {
            $rollbackNote = 'matching tetherly.exe.old.* backup not found'
            Write-Warning "Rollback failed: $rollbackNote"
        }
    }
    Assert-ProtectedProcessesIntact -Before $protectedBefore
    throw "Upgrade to $Tag failed health gate ($rollbackNote; CLI and MSI unchanged)."
}

Write-Host "==> Upgraded daemon ready: PID=$newPid, version=$liveVersion"

Write-Host '==> Deploying tetherly-cli.exe...'
foreach ($dir in $targetDirs) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Copy-Item -LiteralPath $cliDownload -Destination (Join-Path $dir 'tetherly-cli.exe') -Force
}

if (-not $SkipShellMsi -and $msiDownload) {
    Write-Host "==> Installing Tauri desktop shell via $msiAsset..."
    Get-Process -Name 'tetherly-shell', 'TETHER~1' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and (Resolve-RegisteredShellPath -CommandLine ('"' + $_.Path + '"')) } |
        Stop-Process -Force -ErrorAction SilentlyContinue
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
    $schemeCmd = Get-RegisteredTetherlyCommand
    $resolvedShell = Resolve-RegisteredShellPath -CommandLine $schemeCmd
    if (-not $resolvedShell) {
        throw "Unexpected tetherly:// URL handler after MSI install: '$schemeCmd'"
    }
    Write-Host "    MSI exit=$($msiProc.ExitCode), tetherly:// -> $schemeCmd (resolved: $resolvedShell)"
}

$runningTetherlyShell = @(Get-Process -Name 'tetherly-shell', 'TETHER~1' -ErrorAction SilentlyContinue |
    Where-Object { $_.Path -and (Resolve-RegisteredShellPath -CommandLine ('"' + $_.Path + '"')) })
if ($runningTetherlyShell.Count -eq 0) {
    Write-Host '==> Relaunching desktop tray shell as interactive user...'
    try {
        $schemeCmd = Get-RegisteredTetherlyCommand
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
Assert-ProtectedProcessesIntact -Before $protectedBefore

$devicesResp = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/devices" -Headers $headers -TimeoutSec 5
$devicesList = @(if ($null -ne $devicesResp -and $devicesResp.PSObject.Properties['devices']) { $devicesResp.devices } elseif ($null -ne $devicesResp) { $devicesResp })
$audioStatus = Invoke-RestMethod -Uri "http://127.0.0.1:$UiPort/api/v1/remote/session/audio" -Headers $headers -TimeoutSec 5

Write-Host ''
Write-Host "SUCCESS: Windows Tetherly updated to $Tag (PID=$newPid, version=$liveVersion)." -ForegroundColor Green
Write-Host ('    Audio: ' + ($audioStatus | ConvertTo-Json -Compress))
Write-Host ("    Devices: $($devicesList.Count)")
Write-Host "    Dashboard: http://127.0.0.1:$UiPort/"
