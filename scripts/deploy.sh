#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
# ==============================================================================
# Tetherly CI-Driven Production Deployment Pipeline
# ==============================================================================
# Deploys official release binaries built by GitHub Actions CI to:
#   - macOS Controller (/Applications/Tetherly.app)
#   - Windows Host (home-win via NTFS in-use atomic hot-restart)
#
# INVARIANTS:
#   1. NEVER compiles locally — all binaries are fetched from GitHub CI.
#   2. Windows deployment STRICTLY protects every production process that is
#      already running, while requiring only the daemons common to all targets.
# ==============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

TARGET="all"
TAG=""
RUN_ID=""
REMOTE_HOST="${REMOTE_HOST:-home-win}"
REMOTE_PORT=45716
DATA_DIR="${TETHERLY_DATA_DIR:-$HOME/.local/share/tetherly}"
LOCAL_PORT=45716
RUN_SMOKE=false
STAGING_DIR=""
PROTECT_PROCS="easytier-core,komari-agent,sshd,verge-mihomo,SRBMiner-MULTI"
REQUIRED_PROCS="easytier-core,komari-agent"

usage() {
    echo "Usage: $0 [options]"
    echo ""
    echo "Options:"
    echo "  --target <mac|windows|all>   Target host to deploy (default: all)"
    echo "  --tag <vX.Y.Z>               GitHub Release tag to fetch from (default: latest release)"
    echo "  --run-id <ID>                GitHub Actions workflow run ID to fetch artifacts from"
    echo "  --remote-host <host>         Windows SSH host alias (default: home-win)"
    echo "  --staging-dir <dir>          Use pre-downloaded, verified release assets from this dir"
    echo "                               (useful when gh release download keeps hitting network EOF)"
    echo "  --smoke                      Run verify_cross_platform_smoke.sh after deploy"
    echo "  -h, --help                   Show this help message"
    exit 0
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --target)
            [ $# -ge 2 ] || { echo "Error: $1 requires a value" >&2; exit 1; }
            TARGET="$2"
            shift 2
            ;;
        --tag)
            [ $# -ge 2 ] || { echo "Error: $1 requires a value" >&2; exit 1; }
            TAG="$2"
            shift 2
            ;;
        --run-id)
            [ $# -ge 2 ] || { echo "Error: $1 requires a value" >&2; exit 1; }
            RUN_ID="$2"
            shift 2
            ;;
        --remote-host)
            [ $# -ge 2 ] || { echo "Error: $1 requires a value" >&2; exit 1; }
            REMOTE_HOST="$2"
            shift 2
            ;;
        --staging-dir)
            [ $# -ge 2 ] || { echo "Error: $1 requires a value" >&2; exit 1; }
            STAGING_DIR="$2"
            shift 2
            ;;
        --smoke)
            RUN_SMOKE=true
            shift
            ;;
        -h|--help)
            usage
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

# Resolve release tag if not provided
if [ -z "$TAG" ] && [ -z "$RUN_ID" ]; then
    echo "==> Resolving latest GitHub Release tag..."
    TAG=$(gh release view --json tagName -q .tagName 2>/dev/null || true)
    if [ -z "$TAG" ]; then
        echo "Error: could not determine latest release tag and no --run-id provided." >&2
        exit 1
    fi
    echo "==> Target release: ${TAG}"
fi

# TAG/RUN_ID are interpolated into remote PowerShell one-liners below —
# validate the shape before it ever reaches a shell (rejects quoting and
# metacharacter injection through operator-supplied values).
if [ -n "$TAG" ] && ! [[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "Error: --tag must match vX.Y.Z (got: ${TAG})." >&2
    exit 1
fi
if [ -n "$RUN_ID" ] && ! [[ "$RUN_ID" =~ ^[0-9]+$ ]]; then
    echo "Error: --run-id must be numeric (got: ${RUN_ID})." >&2
    exit 1
fi

TMP_DIR=$(mktemp -d /tmp/tetherly-deploy-XXXXXX)
cleanup() {
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

# ------------------------------------------------------------------------------
# 0. Desktop client (Tauri shell) install — §230
# ------------------------------------------------------------------------------
# The tray's "打开主窗口" launches the desktop client via `tetherly://open`
# and only falls back to the browser dashboard when the scheme is missing.
# Ship the client from the same release so both hosts open the client.
# Best-effort: a client install failure warns but never fails the daemon
# deploy (the daemon is the production-critical part). Release-tag only —
# run-id artifacts don't carry the bundles.
verify_release_digest() {
    local file="$1" expected actual
    expected=$(awk -v name="$(basename "$file")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_DIR/SHA256SUMS")
    actual=$(shasum -a 256 "$file" | awk '{print $1}')
    [ -n "$expected" ] && [ "$actual" = "$expected" ]
}

install_client_mac() {
    [ -n "$TAG" ] || { echo "==> Skipping desktop client install (no release tag)."; return 0; }
    local ver="${TAG#v}" dmg mnt app dest="/Applications/Tetherly Client.app" was_running=""
    dmg="$TMP_DIR/Tetherly_${ver}_aarch64.dmg"
    echo "==> Installing desktop client ${TAG} to ${dest}..."
    if [ -n "$STAGING_DIR" ] && [ -f "$STAGING_DIR/$(basename "$dmg")" ]; then
        cp "$STAGING_DIR/$(basename "$dmg")" "$dmg"
        [ -f "$STAGING_DIR/SHA256SUMS" ] && cp "$STAGING_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS"
    else
        gh release download "$TAG" -p "$(basename "$dmg")" -p "SHA256SUMS" -D "$TMP_DIR" --skip-existing || return 1
    fi
    verify_release_digest "$dmg" || { echo "digest mismatch for $(basename "$dmg")" >&2; return 1; }
    mnt=$(mktemp -d "$TMP_DIR/dmg-XXXXXX")
    hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg" >/dev/null || return 1
    app=$(find "$mnt" -maxdepth 1 -name '*.app' -print -quit)
    if [ -z "$app" ] || [ "$(defaults read "$app/Contents/Info" CFBundleIdentifier 2>/dev/null)" != "app.tetherly.shell" ]; then
        echo "DMG does not contain the app.tetherly.shell bundle" >&2
        hdiutil detach "$mnt" -quiet || true
        return 1
    fi
    if pgrep -x tetherly-shell >/dev/null; then
        was_running=1
        osascript -e 'tell application id "app.tetherly.shell" to quit' >/dev/null 2>&1 || true
        for _ in $(seq 1 20); do pgrep -x tetherly-shell >/dev/null || break; sleep 0.25; done
        pkill -x tetherly-shell 2>/dev/null || true
    fi
    # Never write over /Applications/Tetherly.app — that is the daemon bundle.
    local backup=""
    rm -rf "$dest.new" "$dest.old.$$"
    ditto "$app" "$dest.new" || { hdiutil detach "$mnt" -quiet || true; return 1; }
    hdiutil detach "$mnt" -quiet || true
    if [ -d "$dest" ]; then
        backup="$dest.old.$$"
        mv "$dest" "$backup" || { rm -rf "$dest.new"; return 1; }
    fi
    if ! mv "$dest.new" "$dest"; then
        rm -rf "$dest.new"
        [ -n "$backup" ] && [ -d "$backup" ] && mv "$backup" "$dest" || true
        return 1
    fi
    xattr -dr com.apple.quarantine "$dest" 2>/dev/null || true
    # Re-register so `tetherly://` resolves to the fresh bundle.
    /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest" >/dev/null 2>&1 || true
    if [ -n "$was_running" ]; then
        local launched=""
        if open "$dest"; then
            for _ in $(seq 1 20); do
                if pgrep -x tetherly-shell >/dev/null 2>&1; then
                    launched=1
                    break
                fi
                sleep 0.25
            done
        fi
        if [ -z "$launched" ]; then
            echo "WARN: updated desktop client failed to launch; rolling back ${dest}..." >&2
            if [ -n "$backup" ] && [ -d "$backup" ]; then
                rm -rf "$dest"
                mv "$backup" "$dest" || true
                /System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$dest" >/dev/null 2>&1 || true
                open "$dest" >/dev/null 2>&1 || true
            fi
            return 1
        fi
    fi
    [ -n "$backup" ] && [ -d "$backup" ] && rm -rf "$backup"
    echo "==> Desktop client installed: $(defaults read "$dest/Contents/Info" CFBundleShortVersionString)"
}

# Single-quote an arbitrary string as a PowerShell literal (escapes ' as '').
ps_quote() {
    local sq="'" dsq="''"
    printf "'%s'" "${1//$sq/$dsq}"
}

win_ps() {
    local ps="$1" b64 bootstrap_b64 err_file out rc=0
    bootstrap_b64='JgAgACgAWwBzAGMAcgBpAHAAdABiAGwAbwBjAGsAXQA6ADoAQwByAGUAYQB0AGUAKABbAFQAZQB4AHQALgBFAG4AYwBvAGQAaQBuAGcAXQA6ADoAVQBUAEYAOAAuAEcAZQB0AFMAdAByAGkAbgBnACgAWwBDAG8AbgB2AGUAcgB0AF0AOgA6AEYAcgBvAG0AQgBhAHMAZQA2ADQAUwB0AHIAaQBuAGcAKABbAEMAbwBuAHMAbwBsAGUAXQA6ADoASQBuAC4AUgBlAGEAZABUAG8ARQBuAGQAKAApAC4AVAByAGkAbQAoACkAKQApACkAKQA='
    b64=$(printf '%s' "$ps" | base64 | LC_ALL=C tr -d '\r\n')
    err_file=$(mktemp)
    if ! out=$(printf '%s\n' "$b64" | ssh "${REMOTE_HOST}" "powershell -NoProfile -NonInteractive -EncodedCommand ${bootstrap_b64}" 2>"$err_file"); then
        rc=$?
        [ -s "$err_file" ] && cat "$err_file" >&2
        rm -f "$err_file"
        return "$rc"
    fi
    rm -f "$err_file"
    if [ -n "$out" ]; then
        printf '%s\n' "$out" | LC_ALL=C tr -d '\r'
    fi
}

snapshot_protected_processes() {
    local ps
    ps=$(cat <<'PS1'
$ErrorActionPreference='Stop'
$protectedNames = @('easytier-core', 'komari-agent', 'verge-mihomo', 'SRBMiner-MULTI')
$rows = @(Get-CimInstance Win32_Process |
    Where-Object { $protectedNames -contains [IO.Path]::GetFileNameWithoutExtension($_.Name) } |
    ForEach-Object {
        [pscustomobject]@{
            process_name = [IO.Path]::GetFileNameWithoutExtension($_.Name)
            pid = [string]$_.ProcessId
            start_ticks = [string]$_.CreationDate.ToUniversalTime().Ticks
        }
    })
$sshdService = Get-CimInstance Win32_Service -Filter "Name='sshd'"
if ($sshdService -and $sshdService.State -eq 'Running' -and [int]$sshdService.ProcessId -gt 0) {
    $sshd = Get-CimInstance Win32_Process -Filter "ProcessId=$([int]$sshdService.ProcessId)"
    if ($sshd) {
        $rows += [pscustomobject]@{
            process_name = 'sshd'
            pid = [string]$sshd.ProcessId
            start_ticks = [string]$sshd.CreationDate.ToUniversalTime().Ticks
        }
    }
}
ConvertTo-Json -InputObject @($rows) -Compress
PS1
)
    win_ps "$ps"
}

verify_protected_processes() {
    local phase="$1" missing
    local after
    after=$(snapshot_protected_processes) || {
        echo "FATAL: failed to query protected processes ${phase}." >&2
        exit 2
    }
    if ! printf '%s' "$after" | jq -e 'type == "array"' >/dev/null; then
        echo "FATAL: invalid protected process snapshot ${phase}." >&2
        exit 2
    fi
    missing=$(jq -n -r \
        --argjson before "$WIN_AUDIT" \
        --argjson after "$after" \
        '[ $before[] as $b | select([ $after[] | select(.process_name == $b.process_name and .pid == $b.pid and .start_ticks == $b.start_ticks) ] | length == 0) | "\($b.process_name) PID \($b.pid)" ] | join(", ")')
    if [ -n "$missing" ]; then
        echo "FATAL: protected process instances changed ${phase}: ${missing}" >&2
        echo "Before: $WIN_AUDIT" >&2
        echo "After:  $after" >&2
        exit 2
    fi
    echo "Protected process instances intact ${phase} (PID + start time): $after"
}

resolve_windows_paths() {
    local ps_preamble="\$uiPort = ${REMOTE_PORT};"
    local ps_body
    ps_body=$(cat <<'PS1'
$ErrorActionPreference='Stop'
$dataDir = $null
$d = Get-CimInstance Win32_Process | Where-Object { $_.Name -eq 'tetherly.exe' -and $_.SessionId -ne 0 -and $_.CommandLine -match '(^|\s)run(\s|$)' } | Select-Object -First 1
if ($d -and $d.CommandLine -match '--data-dir\s+(?:"([^"]+)"|(\S+))') {
    $dataDir = if ($Matches[1]) { $Matches[1] } else { $Matches[2] }
}
if (-not $dataDir) {
    $u = (Get-CimInstance Win32_ComputerSystem).UserName
    if ($u) {
        try {
            $sid = ([System.Security.Principal.NTAccount]$u).Translate([System.Security.Principal.SecurityIdentifier]).Value
            $prof = (Get-ItemProperty -LiteralPath "Registry::HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$sid" -ErrorAction Stop).ProfileImagePath
            if ($prof) { $dataDir = Join-Path $prof 'AppData\Local\tetherly' }
        } catch {}
    }
}
if (-not $dataDir) { $dataDir = Join-Path $env:LOCALAPPDATA 'tetherly' }

$isSystem = $false
if ($d) {
    try {
        if ((Invoke-CimMethod -InputObject $d -MethodName GetOwnerSid -ErrorAction Stop).Sid -eq 'S-1-5-18') { $isSystem = $true }
    } catch {}
    if (-not $isSystem) {
        try {
            if ((Invoke-CimMethod -InputObject $d -MethodName GetOwner -ErrorAction Stop).User -eq 'SYSTEM') { $isSystem = $true }
        } catch {}
    }
} elseif (Get-ScheduledTask -TaskName 'TetherlySystemLauncher' -ErrorAction SilentlyContinue) {
    $isSystem = $true
}

function Test-NoReparseChain([string]$p) {
    $c = $p
    while (-not [string]::IsNullOrWhiteSpace($c)) {
        if (Test-Path -LiteralPath $c) {
            if ((Get-Item -LiteralPath $c -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing reparse point/junction at: $c"
            }
        }
        $par = Split-Path -Parent $c
        if ($par -eq $c) { break }
        $c = $par
    }
}

function New-SysAdminAcl($sysSid, $adminSid) {
    $newAcl = New-Object System.Security.AccessControl.DirectorySecurity
    $newAcl.SetAccessRuleProtection($true, $false)
    $inherit = [System.Security.AccessControl.InheritanceFlags]'ContainerInherit, ObjectInherit'
    $prop = [System.Security.AccessControl.PropagationFlags]::None
    $allow = [System.Security.AccessControl.AccessControlType]::Allow
    $newAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($sysSid, 'FullControl', $inherit, $prop, $allow)))
    $newAcl.AddAccessRule((New-Object System.Security.AccessControl.FileSystemAccessRule($adminSid, 'FullControl', $inherit, $prop, $allow)))
    return $newAcl
}

function Set-SysAdminDaclInPlace([string]$dirPath, $sysSid, $adminSid) {
    Test-NoReparseChain $dirPath
    $item = Get-Item -LiteralPath $dirPath -Force
    if (-not $item.PSIsContainer) {
        throw "Refusing non-directory at system path: $dirPath"
    }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at system directory: $dirPath"
    }
    $curAcl = Get-Acl -LiteralPath $dirPath
    $curOwner = $curAcl.GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($curOwner -ne $sysSid -and $curOwner -ne $adminSid) {
        throw "Refusing untrusted owner ($curOwner) at system directory: $dirPath"
    }
    [IO.Directory]::SetAccessControl($dirPath, (New-SysAdminAcl $sysSid $adminSid))
}

if ($isSystem) {
    $progData = if (-not [string]::IsNullOrWhiteSpace($env:ProgramData)) { $env:ProgramData } else { 'C:\ProgramData' }
    $updatesDir = Join-Path $progData 'Tetherly\updates'
    $parentDir = Split-Path -Parent $updatesDir
    $sysSid = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-18')
    $adminSid = New-Object System.Security.Principal.SecurityIdentifier('S-1-5-32-544')
    Test-NoReparseChain $parentDir
    if (-not (Test-Path -LiteralPath $parentDir)) {
        [IO.Directory]::CreateDirectory($parentDir, (New-SysAdminAcl $sysSid $adminSid)) | Out-Null
    }
    $parentItem = Get-Item -LiteralPath $parentDir -Force
    if (-not $parentItem.PSIsContainer) {
        throw "Refusing non-directory at system parent path: $parentDir"
    }
    if ($parentItem.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at system parent directory: $parentDir"
    }
    $pAcl = Get-Acl -LiteralPath $parentDir
    $pOwner = $pAcl.GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($pOwner -ne $sysSid -and $pOwner -ne $adminSid) {
        throw "Refusing untrusted owner ($pOwner) at system parent directory: $parentDir"
    }
    $writeOrGenericRights = ([int][System.Security.AccessControl.FileSystemRights]'Write,Delete,DeleteSubdirectoriesAndFiles,ChangePermissions,TakeOwnership') -bor 0x50000000
    $pDirty = $false
    foreach ($rule in $pAcl.GetAccessRules($true, $true, [System.Security.Principal.SecurityIdentifier])) {
        if ($rule.AccessControlType -eq [System.Security.AccessControl.AccessControlType]::Allow -and $rule.IdentityReference -ne $sysSid -and $rule.IdentityReference -ne $adminSid) {
            if ((([int]$rule.FileSystemRights -band $writeOrGenericRights) -ne 0) -or
                ($rule.InheritanceFlags -band [System.Security.AccessControl.InheritanceFlags]::ObjectInherit) -ne 0) {
                $pDirty = $true; break
            }
        }
    }
    if ($pDirty) { Set-SysAdminDaclInPlace $parentDir $sysSid $adminSid }

    Test-NoReparseChain $updatesDir
    if (-not (Test-Path -LiteralPath $updatesDir)) {
        [IO.Directory]::CreateDirectory($updatesDir, (New-SysAdminAcl $sysSid $adminSid)) | Out-Null
    }
    $item = Get-Item -LiteralPath $updatesDir -Force
    if (-not $item.PSIsContainer) {
        throw "Refusing non-directory at system updates path: $updatesDir"
    }
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        throw "Refusing reparse point at system updates directory: $updatesDir"
    }
    $acl = Get-Acl -LiteralPath $updatesDir
    $ownerSid = $acl.GetOwner([System.Security.Principal.SecurityIdentifier])
    if ($ownerSid -ne $sysSid -and $ownerSid -ne $adminSid) {
        throw "Refusing untrusted owner ($ownerSid) at system updates directory: $updatesDir"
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
    if ($needsHardening) { Set-SysAdminDaclInPlace $updatesDir $sysSid $adminSid }

    if ($d) {
        $liveVer = $null
        try {
            $hr = Invoke-RestMethod -Uri "http://127.0.0.1:$uiPort/api/v1/health" -TimeoutSec 3 -ErrorAction Stop
            if ($hr -and $hr.PSObject.Properties['version']) { $liveVer = [string]$hr.version }
        } catch {}
        if (-not $liveVer -and $d.ExecutablePath -and (Test-Path -LiteralPath $d.ExecutablePath)) {
            try { $liveVer = [string](Get-Item -LiteralPath $d.ExecutablePath).VersionInfo.ProductVersion } catch {}
        }
        $useLegacy = $false
        if (-not [string]::IsNullOrWhiteSpace($liveVer)) {
            $cleanVer = (($liveVer.Trim() -replace '^v', '') -split '[-+]', 2)[0]
            $vp = $cleanVer -split '\.'
            $maj = 0; $min = 0; $pat = 0
            if ($vp.Count -ge 3 -and [int]::TryParse($vp[0], [ref]$maj) -and [int]::TryParse($vp[1], [ref]$min) -and [int]::TryParse($vp[2], [ref]$pat)) {
                if ($maj -eq 0 -and ($min -lt 6 -or ($min -eq 6 -and $pat -lt 16))) { $useLegacy = $true }
            }
        }
        if ($useLegacy) {
            $legacyUpdates = Join-Path $dataDir 'updates'
            Test-NoReparseChain $legacyUpdates
            if (-not (Test-Path -LiteralPath $legacyUpdates)) { New-Item -ItemType Directory -Force -Path $legacyUpdates | Out-Null }
            if ((Get-Item -LiteralPath $legacyUpdates -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing reparse point at legacy updates directory: $legacyUpdates"
            }
            $updatesDir = $legacyUpdates
        }
    }
} else {
    $updatesDir = Join-Path $dataDir 'updates'
    New-Item -ItemType Directory -Force -Path $updatesDir | Out-Null
}

$exePath = if ($d) { (Get-Process -Id $d.ProcessId -ErrorAction SilentlyContinue).Path } else { $null }
if (-not $exePath) {
    $taskExe = (Get-ScheduledTask -TaskName TetherlySystemLauncher -ErrorAction SilentlyContinue).Actions | Select-Object -First 1 -ExpandProperty Execute
    if ($taskExe) { $exePath = $taskExe.Trim('"') }
}
if (-not $exePath) { $exePath = Join-Path $env:ProgramFiles 'Tetherly\tetherly.exe' }
[pscustomobject]@{
    data_dir = $dataDir
    updates_dir = $updatesDir
    scp_updates_dir = ($updatesDir -replace '\\', '/')
    daemon_exe = $exePath
    is_system = $isSystem
} | ConvertTo-Json -Compress
PS1
)
    ps="${ps_preamble}
${ps_body}"
    win_ps "$ps"
}

install_client_windows() {
    [ -n "$TAG" ] || { echo "==> Skipping desktop client install (no release tag)."; return 0; }
    local ver="${TAG#v}" msi msi_name ps out paths_json win_updates scp_updates win_daemon_exe
    local ps_src ps_daemon_exe
    msi_name="Tetherly_${ver}_x64_en-US.msi"
    msi="$TMP_DIR/$msi_name"
    echo "==> Installing desktop client ${TAG} on ${REMOTE_HOST}..."
    if [ -n "$STAGING_DIR" ] && [ -f "$STAGING_DIR/$msi_name" ]; then
        cp "$STAGING_DIR/$msi_name" "$msi"
        [ -f "$STAGING_DIR/SHA256SUMS" ] && cp "$STAGING_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS"
    else
        gh release download "$TAG" -p "$msi_name" -p "SHA256SUMS" -D "$TMP_DIR" --skip-existing || return 1
    fi
    verify_release_digest "$msi" || { echo "digest mismatch for $msi_name" >&2; return 1; }
    paths_json=$(resolve_windows_paths) || return 1
    win_updates=$(printf '%s' "$paths_json" | jq -r '.updates_dir')
    scp_updates=$(printf '%s' "$paths_json" | jq -r '.scp_updates_dir')
    win_daemon_exe=$(printf '%s' "$paths_json" | jq -r '.daemon_exe')
    [ -n "$win_updates" ] && [ -n "$scp_updates" ] || { echo "Error: failed to resolve Windows updates dir." >&2; return 1; }
    scp -q "$msi" "${REMOTE_HOST}:${scp_updates}/${msi_name}" || return 1
    # perMachine MSI: the elevated ssh session can install it silently.
    # Copy to a local Temp path before msiexec and clean up exact temp artifacts afterwards.
    ps_src=$(ps_quote "${win_updates}\\${msi_name}")
    ps="\$ErrorActionPreference='Stop'; \$ProgressPreference='SilentlyContinue'; function Resolve-ShellExe(\$cmdLine) { if ([string]::IsNullOrWhiteSpace(\$cmdLine)) { return \$null }; \$exe = if (\$cmdLine -match '^\s*\"([^\"]+)\"') { \$Matches[1] } else { (\$cmdLine.Trim() -split '\s+')[0] }; if (-not \$exe -or -not (Test-Path -LiteralPath \$exe -PathType Leaf)) { return \$null }; \$item = Get-Item -LiteralPath \$exe -ErrorAction SilentlyContinue; if (-not \$item) { return \$null }; \$lp = \$item.FullName; try { \$lp = (New-Object -ComObject Scripting.FileSystemObject).GetFile(\$item.FullName).Path } catch {}; \$leaf = [IO.Path]::GetFileName(\$lp); if (\$leaf -ieq 'tetherly-shell.exe') { return \$lp }; \$vi = \$item.VersionInfo; if (\$leaf -match '^TETHER~[0-9]+\.EXE$' -and ((\$vi.OriginalFilename -match 'tetherly-shell') -or (\$vi.ProductName -match 'Tetherly'))) { \$sib = Join-Path ([IO.Path]::GetDirectoryName(\$item.FullName)) 'tetherly-shell.exe'; if (Test-Path -LiteralPath \$sib -PathType Leaf) { return \$sib }; return \$lp }; return \$null }; Get-Process -Name tetherly-shell,TETHER~1 -ErrorAction SilentlyContinue | Where-Object { \$_.Path -and (Resolve-ShellExe ('\"' + \$_.Path + '\"')) } | Stop-Process -Force; \$src=${ps_src}; \$m=Join-Path \$env:TEMP 'tetherly-client-install.msi'; \$l=Join-Path \$env:TEMP 'tetherly-client-install.log'; Copy-Item -LiteralPath \$src -Destination \$m -Force; \$p=Start-Process msiexec.exe -ArgumentList @('/i',\$m,'/qn','/norestart','/l*v',\$l) -Wait -PassThru; Remove-Item -LiteralPath \$m,\$src -Force -ErrorAction SilentlyContinue; \$reg=Get-ItemProperty -LiteralPath 'Registry::HKEY_CLASSES_ROOT\\tetherly\\shell\\open\\command' -ErrorAction SilentlyContinue; \$cmd=if (\$reg -and \$reg.PSObject.Properties['(default)']) { \$reg.'(default)' } else { \$null }; \$resolved=Resolve-ShellExe \$cmd; \$name=if (\$resolved) { \$resolved } else { 'missing (' + \$cmd + ')' }; Write-Output ('msi_exit=' + \$p.ExitCode + ' scheme=' + \$name)"
    out=$(win_ps "$ps") || return 1
    echo "$out"
    case "$out" in
        *"msi_exit=0 "*|*"msi_exit=3010 "*) ;;
        *) echo "msiexec failed (see %TEMP%\\tetherly-client-install.log on ${REMOTE_HOST})" >&2; return 1 ;;
    esac
    case "$out" in
        *"scheme=missing"*|*"scheme=("*) echo "tetherly:// scheme is not registered to tetherly-shell.exe ($out)" >&2; return 1 ;;
        *tetherly-shell.exe*) ;;
        *) echo "tetherly:// scheme is not registered to tetherly-shell.exe ($out)" >&2; return 1 ;;
    esac
    echo "==> Desktop client installed on ${REMOTE_HOST}."
    ps=$(cat <<'PS1'
$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'
$reg = Get-ItemProperty -LiteralPath 'Registry::HKEY_CLASSES_ROOT\tetherly\shell\open\command' -ErrorAction SilentlyContinue
$cmd = if ($reg -and $reg.PSObject.Properties['(default)']) { [string]$reg.'(default)' } else { $null }
$exe = $null
if ($cmd -match '^"([^"]+)"' -and (Test-Path -LiteralPath $Matches[1] -PathType Leaf)) {
    $raw = $Matches[1]
    $dir = [IO.Path]::GetDirectoryName($raw)
    $sib = Join-Path $dir 'tetherly-shell.exe'
    $exe = if (Test-Path -LiteralPath $sib -PathType Leaf) { $sib } else { (Get-Item -LiteralPath $raw).FullName }
} else {
    $pfShell = Join-Path $env:ProgramFiles 'Tetherly\tetherly-shell.exe'
    if (Test-Path -LiteralPath $pfShell -PathType Leaf) { $exe = $pfShell }
}
if (-not $exe) { throw 'scheme missing' }
$u=(Get-CimInstance Win32_ComputerSystem).UserName
if (-not $u) { Write-Output 'relaunch=skipped(no console user)'; exit 0 }
if (Get-Process -Name tetherly-shell,TETHER~1 -ErrorAction SilentlyContinue) { Write-Output 'relaunch=already-running'; exit 0 }
$n='TetherlyClientRelaunch'
$a=New-ScheduledTaskAction -Execute $exe -Argument '--minimized'
$p=New-ScheduledTaskPrincipal -UserId $u -LogonType Interactive -RunLevel Limited
$s=New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName $n -Action $a -Principal $p -Settings $s -Force | Out-Null
Start-ScheduledTask -TaskName $n
$ok=$false; foreach ($i in 1..20) { Start-Sleep -Milliseconds 250; $proc=Get-Process -Name tetherly-shell,TETHER~1 -ErrorAction SilentlyContinue; if ($proc) { $ok=$true; break } }
Unregister-ScheduledTask -TaskName $n -Confirm:$false
if ($ok) { Write-Output ('relaunch=ok session=' + ($proc | Select-Object -First 1).SessionId) } else { Write-Output 'relaunch=failed' }
PS1
)
    out=$(win_ps "$ps") || out="relaunch=ssh-failed"
    echo "==> Client relaunch: $out"
    ps_daemon_exe=$(ps_quote "${win_daemon_exe}")
    ps="\$ProgressPreference='SilentlyContinue'; \$exe=${ps_daemon_exe}; \$o=Join-Path \$env:TEMP 'tetherly-svc.out'; \$e=Join-Path \$env:TEMP 'tetherly-svc.err'; \$p = Start-Process -FilePath \$exe -ArgumentList 'service','install','--json' -NoNewWindow -Wait -PassThru -RedirectStandardOutput \$o -RedirectStandardError \$e; \$r = ((Get-Content \$o,\$e -ErrorAction SilentlyContinue) -join ' ').Trim(); Remove-Item -LiteralPath \$o,\$e -Force -ErrorAction SilentlyContinue; Write-Output \"exit=\$(\$p.ExitCode) \$r\""
    out=$(win_ps "$ps") || out="(service install ssh failed — verify autostart manually)"
    echo "==> Daemon autostart: $out"
}

# ------------------------------------------------------------------------------
# 1. macOS Deployment
# ------------------------------------------------------------------------------
deploy_mac() {
    echo ""
    echo "========================================================================"
    echo " Deploying to macOS Controller (/Applications/Tetherly.app)"
    echo "========================================================================"

    MAC_BIN="$TMP_DIR/tetherly-macos-arm64"
    MAC_VIEWER="$TMP_DIR/tetherly-viewer-macos-arm64"
    if [ -n "$STAGING_DIR" ]; then
        echo "==> Using pre-staged macOS assets from ${STAGING_DIR}..."
        cp "$STAGING_DIR/tetherly-macos-arm64" "$MAC_BIN"
        [ -f "$STAGING_DIR/tetherly-viewer-macos-arm64" ] && \
            cp "$STAGING_DIR/tetherly-viewer-macos-arm64" "$MAC_VIEWER"
        cp "$STAGING_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS"
    elif [ -n "$RUN_ID" ]; then
        echo "==> Fetching macOS binary from GitHub Actions run ${RUN_ID}..."
        [ -f "$MAC_BIN" ] || gh run download "$RUN_ID" -n "tetherly-macos-arm64" -D "$TMP_DIR"
        [ -f "$MAC_VIEWER" ] || gh run download "$RUN_ID" -n "tetherly-macos-arm64" -D "$TMP_DIR" || true
        [ -s "$TMP_DIR/SHA256SUMS" ] || gh run download "$RUN_ID" -n "tetherly-release-digests" -D "$TMP_DIR"
    else
        echo "==> Fetching macOS binary from GitHub Release ${TAG}..."
        gh release download "$TAG" -p "tetherly-macos-arm64" -p "SHA256SUMS" -D "$TMP_DIR" --skip-existing
        gh release download "$TAG" -p "tetherly-viewer-macos-arm64" -D "$TMP_DIR" --skip-existing || true
    fi
    if [ ! -s "$TMP_DIR/SHA256SUMS" ]; then
        echo "Error: release digest manifest is missing; refusing deployment." >&2
        exit 1
    fi
    if [ ! -f "$MAC_BIN" ]; then
        echo "Error: expected binary not found at $MAC_BIN" >&2
        exit 1
    fi
    expected=$(awk -v name="$(basename "$MAC_BIN")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_DIR/SHA256SUMS")
    actual=$(shasum -a 256 "$MAC_BIN" | awk '{print $1}')
    if [ -z "$expected" ] || [ "$actual" != "$expected" ]; then
        echo "Error: digest mismatch for $(basename "$MAC_BIN"); refusing deployment." >&2
        exit 1
    fi
    viewer_manifest_digest=$(awk '$2 == "tetherly-viewer-macos-arm64" || $2 == "./tetherly-viewer-macos-arm64" || $2 == "*tetherly-viewer-macos-arm64" {print $1; exit}' "$TMP_DIR/SHA256SUMS")
    if [ -n "$viewer_manifest_digest" ] && [ ! -f "$MAC_VIEWER" ]; then
        echo "Error: SHA256SUMS requires tetherly-viewer-macos-arm64, but viewer binary is missing (download failed); refusing deployment." >&2
        exit 1
    fi
    VIEWER_ARGS=()
    if [ -f "$MAC_VIEWER" ]; then
        expected_v=$(awk -v name="$(basename "$MAC_VIEWER")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_DIR/SHA256SUMS")
        actual_v=$(shasum -a 256 "$MAC_VIEWER" | awk '{print $1}')
        if [ -z "$expected_v" ] || [ "$actual_v" != "$expected_v" ]; then
            echo "Error: digest mismatch for $(basename "$MAC_VIEWER"); refusing deployment." >&2
            exit 1
        fi
        chmod +x "$MAC_VIEWER"
        VIEWER_ARGS=(--viewer "$MAC_VIEWER")
    fi

    chmod +x "$MAC_BIN"

    local mac_app="/Applications/Tetherly.app"
    local mac_backup="$TMP_DIR/Tetherly.app.backup"
    if [ -d "$mac_app" ]; then
        echo "==> Backing up existing ${mac_app} before packaging..."
        rm -rf "$mac_backup"
        ditto "$mac_app" "$mac_backup"
    fi

    TAG_ARGS=()
    if [ -n "$TAG" ]; then
        TAG_ARGS=(--tag "$TAG")
    fi

    rollback_mac_app() {
        local reason="$1"
        echo "Error: ${reason}" >&2
        if [ -d "$mac_backup" ]; then
            echo "==> Rolling back ${mac_app} from backup..." >&2
            launchctl bootout "gui/$(id -u)/dev.tetherly.tetherly" >/dev/null 2>&1 || true
            pkill -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1 || true
            for _ in $(seq 1 20); do
                pgrep -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1 || break
                sleep 0.25
            done
            pkill -KILL -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1 || true
            local restore_stage="${mac_app}.restoring.$$" failed_stage="${mac_app}.failed.$$"
            rm -rf "$restore_stage" "$failed_stage"
            if ditto "$mac_backup" "$restore_stage"; then
                if [ -d "$mac_app" ]; then
                    mv "$mac_app" "$failed_stage" || true
                fi
                if mv "$restore_stage" "$mac_app"; then
                    rm -rf "$failed_stage"
                else
                    [ -d "$failed_stage" ] && [ ! -d "$mac_app" ] && mv "$failed_stage" "$mac_app" || true
                    rm -rf "$restore_stage"
                fi
            fi
            "$mac_app/Contents/MacOS/Tetherly" service install >/dev/null 2>&1 || true
            launchctl kickstart -k "gui/$(id -u)/dev.tetherly.tetherly" >/dev/null 2>&1 || open "$mac_app" || true
            for _ in $(seq 1 20); do
                if curl -fsS "http://127.0.0.1:${LOCAL_PORT}/api/v1/health" 2>/dev/null | grep -q '"ok"[[:space:]]*:[[:space:]]*true'; then
                    echo "==> macOS rollback verified: previous daemon recovered /api/v1/health." >&2
                    return 0
                fi
                sleep 0.5
            done
            echo "FATAL: macOS rollback restored ${mac_app}, but daemon health did not recover." >&2
        fi
    }

    echo "==> Packaging /Applications/Tetherly.app with stable Designated Requirement..."
    if ! "$SCRIPT_DIR/package-macos-app.sh" --binary "$MAC_BIN" ${VIEWER_ARGS[@]+"${VIEWER_ARGS[@]}"} ${TAG_ARGS[@]+"${TAG_ARGS[@]}"} --restart; then
        if ! curl -fsS "http://127.0.0.1:${LOCAL_PORT}/api/v1/health" 2>/dev/null | grep -q '"ok"[[:space:]]*:[[:space:]]*true'; then
            rollback_mac_app "package-macos-app.sh failed and local daemon is unhealthy."
        fi
        exit 1
    fi

    echo "==> Verifying local macOS health (this is a gate, not a print)..."
    # §169: the legacy `/api/*` surface is gone as of v0.2.64 — the open
    # `GET /api/v1/health` is the health gate (no token needed by design).
    health_ok=""
    expected_mac_ver="${TAG#v}"
    for _ in $(seq 1 20); do
        health_resp=$(curl -fsS "http://127.0.0.1:${LOCAL_PORT}/api/v1/health" 2>/dev/null || true)
        if printf '%s' "$health_resp" | jq -e --arg ver "$expected_mac_ver" '.ok == true and ($ver == "" or .version == $ver)' >/dev/null 2>&1; then
            health_ok=1
            break
        fi
        sleep 0.5
    done
    if [ -z "$health_ok" ]; then
        rollback_mac_app "macOS daemon did not pass health/version check after package+restart."
        echo "       The app bundle may have failed to launch (codesign/TCC). Aborting before Windows deploy." >&2
        exit 1
    fi
    curl -fsS "http://127.0.0.1:${LOCAL_PORT}/api/v1/health" | jq .
    install_client_mac || echo "WARN: desktop client install failed on macOS; daemon deploy is unaffected." >&2
    echo "==> macOS deployment complete."
}

# ------------------------------------------------------------------------------
# 2. Windows Deployment
# ------------------------------------------------------------------------------
deploy_windows() {
    echo ""
    echo "========================================================================"
    echo " Deploying to Windows Host (${REMOTE_HOST})"
    echo "========================================================================"

    # Require only the two production daemons present on every deployment
    # target. Other protected services are optional and, when present, must
    # remain the exact same process instance throughout this deployment.
    echo "==> Pre-checking protected production processes on ${REMOTE_HOST}..."
    WIN_AUDIT=$(snapshot_protected_processes) || {
        echo "Error: failed to query protected processes on ${REMOTE_HOST}." >&2
        exit 1
    }
    if ! printf '%s' "$WIN_AUDIT" | jq -e 'type == "array"' >/dev/null; then
        echo "Error: failed to capture protected process snapshot on ${REMOTE_HOST}." >&2
        exit 1
    fi
    echo "Protected process snapshot before deploy: $WIN_AUDIT"
    IFS=',' read -r -a REQUIRED_PROCESS_NAMES <<< "$REQUIRED_PROCS"
    for p in "${REQUIRED_PROCESS_NAMES[@]}"; do
        if ! printf '%s' "$WIN_AUDIT" | jq -e --arg name "$p" 'any(.[]; .process_name == $name)' >/dev/null; then
            echo "Error: required protected process ${p} is not running on ${REMOTE_HOST}; refusing deployment." >&2
            exit 1
        fi
    done
    ALIVE_BEFORE=$(printf '%s' "$WIN_AUDIT" | jq -r '[.[].process_name] | unique | join(",")')
    for p in $(echo "$PROTECT_PROCS" | tr ',' ' '); do
        if ! printf '%s' "$WIN_AUDIT" | jq -e --arg name "$p" 'any(.[]; .process_name == $name)' >/dev/null; then
            echo "INFO: optional protected process ${p} is not running; it will remain untouched." >&2
        fi
    done

    PATHS_JSON=$(resolve_windows_paths)
    WIN_DATA_DIR=$(printf '%s' "$PATHS_JSON" | jq -r '.data_dir')
    WIN_UPDATES_DIR=$(printf '%s' "$PATHS_JSON" | jq -r '.updates_dir')
    SCP_UPDATES_DIR=$(printf '%s' "$PATHS_JSON" | jq -r '.scp_updates_dir')
    WIN_DAEMON_EXE=$(printf '%s' "$PATHS_JSON" | jq -r '.daemon_exe')
    if [ -z "$WIN_DATA_DIR" ] || [ -z "$WIN_UPDATES_DIR" ] || [ -z "$SCP_UPDATES_DIR" ]; then
        echo "Error: failed to resolve remote Windows paths on ${REMOTE_HOST}." >&2
        exit 1
    fi
    echo "==> Resolved remote Windows data_dir: ${WIN_DATA_DIR}"
    echo "==> Resolved remote Windows updates_dir: ${WIN_UPDATES_DIR}"

    # Pre-deploy memory cleanup (v0.2.42): kills only hung sshd command sessions
    # and trims working sets; never touches protected processes and exits 2 if
    # any of them is gone. Staged into the dynamic updates dir (never assumes E:).
    echo "==> Cleaning Windows memory before deploy (stale ssh sessions + working-set trim)..."
    scp -q "$SCRIPT_DIR/win_memory_cleanup.ps1" "${REMOTE_HOST}:${SCP_UPDATES_DIR}/tetherly_win_memory_cleanup.ps1"
    PS_CLEANUP_PATH=$(ps_quote "${WIN_UPDATES_DIR}\\tetherly_win_memory_cleanup.ps1")
    PS_ALIVE_BEFORE=$(ps_quote "${ALIVE_BEFORE:-NONE}")
    set +e
    win_ps "& ${PS_CLEANUP_PATH} -Require ${PS_ALIVE_BEFORE}; \$rc=\$LASTEXITCODE; Remove-Item -LiteralPath ${PS_CLEANUP_PATH} -Force -ErrorAction SilentlyContinue; exit \$rc"
    CLEAN_RC=$?
    set -e
    if [ "$CLEAN_RC" -eq 2 ]; then
        echo "FATAL: protected process missing after memory cleanup; aborting." >&2
        exit 2
    elif [ "$CLEAN_RC" -ne 0 ]; then
        echo "WARN: memory cleanup exited ${CLEAN_RC}; continuing deploy." >&2
    fi

    WIN_BIN="$TMP_DIR/tetherly-windows-x86_64.exe"
    WIN_CLI="$TMP_DIR/tetherly-cli-windows-x86_64.exe"

    if [ -n "$STAGING_DIR" ]; then
        echo "==> Using pre-staged assets from ${STAGING_DIR}..."
        cp "$STAGING_DIR/tetherly-windows-x86_64.exe" "$WIN_BIN"
        [ -f "$STAGING_DIR/tetherly-cli-windows-x86_64.exe" ] && \
            cp "$STAGING_DIR/tetherly-cli-windows-x86_64.exe" "$WIN_CLI"
        cp "$STAGING_DIR/SHA256SUMS" "$TMP_DIR/SHA256SUMS"
    elif [ -n "$RUN_ID" ]; then
        echo "==> Fetching Windows binaries from GitHub Actions run ${RUN_ID}..."
        [ -f "$WIN_BIN" ] || gh run download "$RUN_ID" -n "tetherly-windows-x86_64" -D "$TMP_DIR"
        [ -s "$TMP_DIR/SHA256SUMS" ] || gh run download "$RUN_ID" -n "tetherly-release-digests" -D "$TMP_DIR"
    else
        echo "==> Fetching Windows binaries from GitHub Release ${TAG}..."
        gh release download "$TAG" -p "tetherly-windows-x86_64.exe" -p "tetherly-cli-windows-x86_64.exe" -p "SHA256SUMS" -D "$TMP_DIR" --skip-existing
    fi
    if [ ! -s "$TMP_DIR/SHA256SUMS" ]; then
        echo "Error: release digest manifest is missing; refusing deployment." >&2
        exit 1
    fi
    if [ ! -f "$WIN_BIN" ]; then
        echo "Error: expected binary not found at $WIN_BIN" >&2
        exit 1
    fi
    expected=$(awk -v name="$(basename "$WIN_BIN")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_DIR/SHA256SUMS")
    actual=$(shasum -a 256 "$WIN_BIN" | awk '{print $1}')
    if [ -z "$expected" ] || [ "$actual" != "$expected" ]; then
        echo "Error: digest mismatch for $(basename "$WIN_BIN"); refusing deployment." >&2
        exit 1
    fi
    if [ -f "$WIN_CLI" ]; then
        expected_cli=$(awk -v name="$(basename "$WIN_CLI")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_DIR/SHA256SUMS")
        actual_cli=$(shasum -a 256 "$WIN_CLI" | awk '{print $1}')
        if [ -z "$expected_cli" ] || [ "$actual_cli" != "$expected_cli" ]; then
            echo "Error: digest mismatch for $(basename "$WIN_CLI"); refusing deployment." >&2
            exit 1
        fi
    fi

    echo "==> Staging Windows binaries to ${REMOTE_HOST}:${SCP_UPDATES_DIR}/..."
    REMOTE_STAGING_NAME="tetherly-${TAG:-run_${RUN_ID}}.exe"
    scp "$WIN_BIN" "${REMOTE_HOST}:${SCP_UPDATES_DIR}/${REMOTE_STAGING_NAME}"
    if [ -f "$WIN_CLI" ]; then
        scp "$WIN_CLI" "${REMOTE_HOST}:${SCP_UPDATES_DIR}/tetherly-cli.exe"
    fi

    echo "==> Checking existing running daemon on ${REMOTE_HOST}..."
    OLD_PROCESS=$(win_ps "\$d=Get-CimInstance Win32_Process | Where-Object { \$_.Name -eq 'tetherly.exe' -and \$_.SessionId -ne 0 -and \$_.CommandLine -match '(^|\s)run(\s|\$)' } | Select-Object -First 1; if (\$d) { \$p=Get-Process -Id \$d.ProcessId -ErrorAction Stop; [pscustomobject]@{pid=\$p.Id; start_ticks=\$p.StartTime.ToUniversalTime().Ticks; path=\$p.Path} | ConvertTo-Json -Compress }" || true)
    OLD_PID=$(printf '%s' "$OLD_PROCESS" | jq -r '.pid // empty' 2>/dev/null || true)
    EXPECTED_VERSION="${TAG#v}"
    PS_TOKEN_FILE=$(ps_quote "${WIN_DATA_DIR}\\api.token")
    PS_STAGED_BIN=$(ps_quote "${WIN_UPDATES_DIR}\\${REMOTE_STAGING_NAME}")
    PS_STAGED_CLI=$(ps_quote "${WIN_UPDATES_DIR}\\tetherly-cli.exe")

    if [ -n "$OLD_PID" ]; then
        OLD_START_TICKS=$(printf '%s' "$OLD_PROCESS" | jq -r '.start_ticks // empty')
        OLD_EXE=$(printf '%s' "$OLD_PROCESS" | jq -r '.path // empty')
        PS_OLD_EXE=$(ps_quote "${OLD_EXE}")
        OLD_SHA256=$(win_ps "(Get-FileHash -Algorithm SHA256 -LiteralPath ${PS_OLD_EXE}).Hash.ToLowerInvariant()" | tr -d '\r\n')
        if [ -z "$OLD_START_TICKS" ] || [ -z "$OLD_EXE" ] || ! [[ "$OLD_SHA256" =~ ^[0-9a-f]{64}$ ]]; then
            echo "Error: failed to capture old daemon start_ticks/sha256; refusing restart." >&2
            exit 1
        fi
        PS_OLD_SHA256=$(ps_quote "${OLD_SHA256}")

        echo "==> Initiating NTFS in-use atomic hot-restart via /api/v1/system/restart..."
        RESTART_RESP=$(win_ps "\$h=@{}; \$tf=${PS_TOKEN_FILE}; if (Test-Path -LiteralPath \$tf) { \$h['X-Tetherly-Token']=(Get-Content -Raw -LiteralPath \$tf).Trim() }; Invoke-RestMethod -Uri http://127.0.0.1:${REMOTE_PORT}/api/v1/system/restart -Method Post -Headers \$h -Body (ConvertTo-Json @{replacement_path=${PS_STAGED_BIN}}) -ContentType 'application/json' | ConvertTo-Json -Compress")
        echo "Restart response: $RESTART_RESP"
        RESTART_OLD_PID=$(printf '%s' "$RESTART_RESP" | jq -r '.old_pid // empty')
        if [ "$RESTART_OLD_PID" != "$OLD_PID" ]; then
            echo "FATAL: restart response old_pid does not match captured process." >&2
            exit 3
        fi

        echo "==> Waiting for replacement readiness (new PID/version/start time)..."
        READY=false
        for _ in $(seq 1 30); do
            PROBE=$(win_ps "\$d=Get-CimInstance Win32_Process | Where-Object { \$_.Name -eq 'tetherly.exe' -and \$_.SessionId -ne 0 -and \$_.CommandLine -match '(^|\s)run(\s|\$)' } | Select-Object -First 1; \$p=if (\$d) { Get-Process -Id \$d.ProcessId -ErrorAction SilentlyContinue }; \$h=try { Invoke-RestMethod -Uri http://127.0.0.1:${REMOTE_PORT}/api/v1/health -ErrorAction Stop } catch { \$null }; \$s=try { Invoke-RestMethod -Uri http://127.0.0.1:${REMOTE_PORT}/api/v1/system -Headers @{'X-Tetherly-Token'=(Get-Content -Raw -LiteralPath ${PS_TOKEN_FILE}).Trim()} -ErrorAction Stop } catch { \$null }; if (\$p -and \$h -and \$s) { [pscustomobject]@{pid=\$p.Id; start_ticks=\$p.StartTime.ToUniversalTime().Ticks; health_pid=\$s.pid; version=\$h.version; ok=\$h.ok} | ConvertTo-Json -Compress }" || true)
            NEW_PID=$(printf '%s' "$PROBE" | jq -r '.pid // empty' 2>/dev/null || true)
            NEW_START_TICKS=$(printf '%s' "$PROBE" | jq -r '.start_ticks // empty' 2>/dev/null || true)
            HEALTH_PID=$(printf '%s' "$PROBE" | jq -r '.health_pid // empty' 2>/dev/null || true)
            HEALTH_VERSION=$(printf '%s' "$PROBE" | jq -r '.version // empty' 2>/dev/null || true)
            HEALTH_OK=$(printf '%s' "$PROBE" | jq -r '.ok // false' 2>/dev/null || true)
            if [ "$HEALTH_OK" = "true" ] && [ "$NEW_PID" = "$HEALTH_PID" ] && [ "$NEW_PID" != "$OLD_PID" ] && [ "$NEW_START_TICKS" != "$OLD_START_TICKS" ] && { [ -z "$TAG" ] || [ "$HEALTH_VERSION" = "$EXPECTED_VERSION" ]; }; then
                READY=true
                break
            fi
            sleep 0.5
        done
        if [ "$READY" != "true" ]; then
            echo "FATAL: replacement readiness failed; restoring old daemon binary." >&2
            ROLLBACK_PS="\$ErrorActionPreference='Stop'; \$exe=${PS_OLD_EXE}; \$wantSha=${PS_OLD_SHA256};"$'\n'$(cat <<'PS1'
$alreadyRestored = (Test-Path -LiteralPath $exe -PathType Leaf) -and ((Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash.ToLowerInvariant() -eq $wantSha)
$old = $null
if (-not $alreadyRestored) {
    $old = Get-ChildItem -LiteralPath (Split-Path -Parent $exe) -Filter 'tetherly.exe.old.*' -ErrorAction SilentlyContinue |
        Where-Object { (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLowerInvariant() -eq $wantSha } |
        Select-Object -First 1
    if (-not $old) { throw 'matching rollback binary backup not found' }
}
Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
for ($w = 0; $w -lt 25 -and @(Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue).Count -gt 0; $w++) {
    Start-Sleep -Milliseconds 200
}
if (@(Get-Process -Name 'tetherly' -ErrorAction SilentlyContinue).Count -gt 0) {
    throw 'tetherly process did not exit within 5s before rollback swap'
}
if (-not $alreadyRestored) {
    Move-Item -LiteralPath $old.FullName -Destination $exe -Force
}
$task = Get-ScheduledTask -TaskName 'TetherlySystemLauncher' -ErrorAction SilentlyContinue
if (-not $task) { $task = Get-ScheduledTask -TaskName 'TetherlyDaemon' -ErrorAction SilentlyContinue }
if ($task) {
    Start-ScheduledTask -TaskName $task.TaskName
} elseif (Get-Service -Name 'TetherlyDaemon' -ErrorAction SilentlyContinue) {
    Start-Service -Name 'TetherlyDaemon'
} else {
    throw 'neither TetherlySystemLauncher nor TetherlyDaemon found for rollback restart'
}
PS1
)
            win_ps "$ROLLBACK_PS" || {
                echo "FATAL: automatic rollback command failed; old binary backup may need operator restoration." >&2
                exit 4
            }
            ROLLBACK_OK=false
            for _ in $(seq 1 20); do
                if win_ps "try { \$h = Invoke-RestMethod -Uri http://127.0.0.1:${REMOTE_PORT}/api/v1/health -ErrorAction Stop; if (\$h.ok) { 'ok' } } catch {}" | grep -qx 'ok'; then
                    ROLLBACK_OK=true
                    break
                fi
                sleep 0.5
            done
            if [ "$ROLLBACK_OK" != "true" ]; then
                echo "FATAL: rollback binary restored and task started, but daemon health did not recover within 10s." >&2
                exit 4
            fi
            verify_protected_processes "after rollback"
            echo "Rollback verified: previous daemon binary restored and healthy." >&2
            exit 3
        fi
        if [ -f "$WIN_CLI" ]; then
            win_ps "\$dir = Split-Path -Parent ${PS_OLD_EXE}; Copy-Item -LiteralPath ${PS_STAGED_CLI} -Destination (Join-Path \$dir 'tetherly-cli.exe') -Force"
        fi
    else
        echo "==> No running daemon on ${REMOTE_HOST}; deploying into ${WIN_DAEMON_EXE}..."
        PS_DAEMON_EXE=$(ps_quote "${WIN_DAEMON_EXE}")
        win_ps "\$ErrorActionPreference='Stop'; \$targetExe=${PS_DAEMON_EXE}; if (-not \$targetExe) { \$taskExe=(Get-ScheduledTask -TaskName TetherlySystemLauncher -ErrorAction SilentlyContinue).Actions | Select-Object -First 1 -ExpandProperty Execute; if (\$taskExe) { \$targetExe=\$taskExe.Trim('\"') } else { \$targetExe=Join-Path \$env:ProgramFiles 'Tetherly\\tetherly.exe' } }; \$dir=Split-Path -Parent \$targetExe; New-Item -ItemType Directory -Force -Path \$dir | Out-Null; Copy-Item -LiteralPath ${PS_STAGED_BIN} -Destination \$targetExe -Force; if (Test-Path -LiteralPath ${PS_STAGED_CLI}) { Copy-Item -LiteralPath ${PS_STAGED_CLI} -Destination (Join-Path \$dir 'tetherly-cli.exe') -Force }; \$o=Join-Path \$env:TEMP 'tetherly-bootstrap-svc.out'; \$e=Join-Path \$env:TEMP 'tetherly-bootstrap-svc.err'; \$p=Start-Process -FilePath \$targetExe -ArgumentList 'service','install','--json' -NoNewWindow -Wait -PassThru -RedirectStandardOutput \$o -RedirectStandardError \$e; \$r=((Get-Content \$o,\$e -ErrorAction SilentlyContinue) -join ' ').Trim(); Remove-Item -LiteralPath \$o,\$e -Force -ErrorAction SilentlyContinue; if (\$p.ExitCode -ne 0) { throw ('service install failed: ' + \$r) }; \$actualExe=((Get-ScheduledTask -TaskName TetherlySystemLauncher -ErrorAction Stop).Actions | Select-Object -First 1 -ExpandProperty Execute).Trim('\"'); if (\$actualExe.ToLowerInvariant() -ne \$targetExe.ToLowerInvariant()) { throw (\"TetherlySystemLauncher Execute mismatch: expected \$targetExe, got \$actualExe\") }; Start-ScheduledTask -TaskName TetherlySystemLauncher; Write-Output ('bootstrap_svc=' + \$r)"
        READY=false
        for _ in $(seq 1 30); do
            PROBE=$(win_ps "\$d=Get-CimInstance Win32_Process | Where-Object { \$_.Name -eq 'tetherly.exe' -and \$_.SessionId -ne 0 -and \$_.CommandLine -match '(^|\s)run(\s|\$)' } | Select-Object -First 1; \$h=try { Invoke-RestMethod -Uri http://127.0.0.1:${REMOTE_PORT}/api/v1/health -ErrorAction Stop } catch { \$null }; if (\$d -and \$h) { [pscustomobject]@{pid=\$d.ProcessId; version=\$h.version; ok=\$h.ok} | ConvertTo-Json -Compress }" || true)
            HEALTH_VERSION=$(printf '%s' "$PROBE" | jq -r '.version // empty' 2>/dev/null || true)
            HEALTH_OK=$(printf '%s' "$PROBE" | jq -r '.ok // false' 2>/dev/null || true)
            if [ "$HEALTH_OK" = "true" ] && { [ -z "$TAG" ] || [ "$HEALTH_VERSION" = "$EXPECTED_VERSION" ]; }; then
                READY=true
                break
            fi
            sleep 0.5
        done
        if [ "$READY" != "true" ]; then
            echo "FATAL: fresh bootstrap daemon did not become healthy on ${REMOTE_HOST}." >&2
            exit 3
        fi
    fi
    HEALTH_JSON=$(win_ps "Invoke-RestMethod -Uri http://127.0.0.1:${REMOTE_PORT}/api/v1/health | ConvertTo-Json -Compress")
    echo "$HEALTH_JSON"

    echo "==> Post-checking protected production processes on ${REMOTE_HOST}..."
    verify_protected_processes "after deployment"
    WIN_OWNER=$(win_ps "\$p = Get-CimInstance Win32_Process -Filter \"Name='tetherly.exe'\" | Where-Object { \$_.SessionId -ne 0 } | Select-Object -First 1; if (\$p) { (Invoke-CimMethod -InputObject \$p -MethodName GetOwner).User }" || true)
    WIN_OWNER=$(printf '%s' "${WIN_OWNER}" | tr -d '\r\n')
    if [ "${WIN_OWNER}" = "SYSTEM" ]; then
        echo "Daemon privilege: SYSTEM (UAC/elevated-window injection OK)"
    elif [ -z "${WIN_OWNER}" ]; then
        echo "WARN: could not determine tetherly.exe owner on ${REMOTE_HOST} (empty WIN_OWNER) — verify SYSTEM privilege manually." >&2
    else
        echo "WARN: tetherly daemon runs as ${WIN_OWNER}, not SYSTEM — UAC/elevated-window clicks will be dropped by UIPI." >&2
        echo "WARN: restore with: ssh \"${REMOTE_HOST}\" \"powershell -NoProfile -Command 'Start-ScheduledTask -TaskName TetherlySystemLauncher'\"" >&2
    fi
    install_client_windows || echo "WARN: desktop client install failed on ${REMOTE_HOST}; daemon deploy is unaffected." >&2
    echo "==> Windows deployment complete."
}

case "$TARGET" in
    mac|macos)
        deploy_mac
        ;;
    win|windows)
        deploy_windows
        ;;
    all)
        deploy_mac
        deploy_windows
        ;;
    *)
        echo "Error: invalid target $TARGET (expected: mac, windows, all)" >&2
        exit 1
        ;;
esac

if [ "$RUN_SMOKE" = true ]; then
    echo ""
    echo "========================================================================"
    echo " Running Cross-Platform Smoke Tests..."
    echo "========================================================================"
    REMOTE_HOST="$REMOTE_HOST" \
        SMOKE_PROTECT_PROCS="$REQUIRED_PROCS" \
        "$SCRIPT_DIR/verify_cross_platform_smoke.sh"
fi
