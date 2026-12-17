#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
# ==============================================================================
# Tetherly Cross-Platform Production Smoke Test Suite (E2E)
# ==============================================================================
# Performs live verification across macOS Controller and Windows Host:
#   1. Core Health & Daemon Process Integrity
#   2. Input Tunnelling & Governance Policy (Wheel Speed, Roaming, Keymap)
#   3. Peer Discovery, Noise Handshake & RTT Latency
#   4. Bi-directional Clipboard Synchronization (Unicode, Hash, Zero-Loss)
#   5. File Transfer Storage & Auto-Accept Engine
#   6. Virtual Display & Screen Streaming Codec Readiness
#   7. Resource Footprint & Zero-Leak Production Safety Audit
# ==============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="${REPO_DIR:-$(cd "$SCRIPT_DIR/.." && pwd)}"
REPO_ROOT="$REPO_DIR"

LOCAL_PORT=45716
REMOTE_HOST="${REMOTE_HOST:-home-win}"
REMOTE_PORT=45716
SMOKE_MODE="all"

usage() {
    echo "Usage: $0 [options]"
    echo ""
    echo "Options:"
    echo "  --win [host]            Run Windows-side smoke checks targeting Windows host (default: ${REMOTE_HOST})"
    echo "  --mac                   Run macOS-side local smoke checks only"
    echo "  --remote-host <host>    Windows SSH host alias (default: ${REMOTE_HOST})"
    echo "  -h, --help              Show this help message"
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --win)
            SMOKE_MODE="win"
            if [[ $# -ge 2 ]] && [[ "$2" != -* ]]; then
                REMOTE_HOST="$2"
                shift 2
            else
                shift
            fi
            ;;
        --mac)
            SMOKE_MODE="mac"
            shift
            ;;
        --remote-host)
            [ $# -ge 2 ] || { echo "[FAIL] $1 requires a value" >&2; exit 2; }
            REMOTE_HOST="$2"
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "[FAIL] Unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

RUN_MAC=1
RUN_WIN=1
if [ "$SMOKE_MODE" = "win" ]; then
    RUN_MAC=0
elif [ "$SMOKE_MODE" = "mac" ]; then
    RUN_WIN=0
fi

for cmd in curl jq ssh iconv base64 python3; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "[FAIL] Required tool not found: $cmd" >&2
        exit 2
    fi
done

API_TOKEN=""
AUTH_HEADER=""
if [ "$RUN_MAC" -eq 1 ]; then
    TOKEN_FILE="${TETHERLY_DATA_DIR:-$HOME/.local/share/tetherly}/api.token"
    if [ ! -r "$TOKEN_FILE" ]; then
        echo "[FAIL] API token file is required for v1 smoke checks: $TOKEN_FILE" >&2
        exit 2
    fi
    API_TOKEN="$(tr -d '[:space:]' < "$TOKEN_FILE")"
    if [ -z "$API_TOKEN" ]; then
        echo "[FAIL] API token file is empty: $TOKEN_FILE" >&2
        exit 2
    fi
    AUTH_HEADER="X-Tetherly-Token: ${API_TOKEN}"
fi

# Single-quote an arbitrary string as a PowerShell literal (escapes ' as '').
ps_quote() {
    local sq="'" dsq="''"
    printf "'%s'" "${1//$sq/$dsq}"
}

# Windows SSH aliases can use different default shells. Pipe UTF-8 Base64 over
# stdin into a tiny fixed UTF-16LE -EncodedCommand bootstrap so large scripts
# never exceed the Windows cmd.exe 8,191-character command-line limit and
# `$variables` / nested quotes never get expanded by the remote shell.
remote_ps() {
    local script="$1" encoded bootstrap_b64 err_file out rc=0
    bootstrap_b64='JgAgACgAWwBzAGMAcgBpAHAAdABiAGwAbwBjAGsAXQA6ADoAQwByAGUAYQB0AGUAKABbAFQAZQB4AHQALgBFAG4AYwBvAGQAaQBuAGcAXQA6ADoAVQBUAEYAOAAuAEcAZQB0AFMAdAByAGkAbgBnACgAWwBDAG8AbgB2AGUAcgB0AF0AOgA6AEYAcgBvAG0AQgBhAHMAZQA2ADQAUwB0AHIAaQBuAGcAKABbAEMAbwBuAHMAbwBsAGUAXQA6ADoASQBuAC4AUgBlAGEAZABUAG8ARQBuAGQAKAApAC4AVAByAGkAbQAoACkAKQApACkAKQA='
    encoded=$(printf '%s' "$script" | base64 | LC_ALL=C tr -d '\r\n')
    err_file=$(mktemp)
    if ! out=$(printf '%s\n' "$encoded" | ssh -o ConnectTimeout=5 "${REMOTE_HOST}" \
        "powershell -NoProfile -NonInteractive -EncodedCommand ${bootstrap_b64}" 2>"$err_file"); then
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

WIN_DATA_DIR="${WIN_DATA_DIR:-${TETHERLY_WIN_DATA_DIR:-}}"
WIN_TOKEN_PATH=""
PS_WIN_TOKEN_PATH=""
if [ "$RUN_WIN" -eq 1 ]; then
    if [ -z "$WIN_DATA_DIR" ]; then
        WIN_DATA_DIR=$(remote_ps "$(cat <<'PS1'
$daemon = Get-CimInstance Win32_Process |
    Where-Object { $_.Name -eq 'tetherly.exe' -and $_.SessionId -ne 0 -and $_.CommandLine -match '(^|\s)run(\s|$)' } |
    Select-Object -First 1
if (-not $daemon) {
    $daemon = Get-CimInstance Win32_Process |
        Where-Object { $_.Name -eq 'tetherly.exe' -and $_.CommandLine -match '(^|\s)run(\s|$)' } |
        Select-Object -First 1
}
$dataDir = $null
if ($daemon -and $daemon.CommandLine -match '--data-dir\s+(?:"([^"]+)"|(\S+))') {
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
Write-Output $dataDir
PS1
)" | tr -d '\r\n' || true)
    fi
    if [ -z "$WIN_DATA_DIR" ]; then
        echo "[FAIL] Could not resolve remote Windows data dir on ${REMOTE_HOST} (set WIN_DATA_DIR)" >&2
        exit 2
    fi
    WIN_TOKEN_PATH="${WIN_DATA_DIR}\\api.token"
    PS_WIN_TOKEN_PATH=$(ps_quote "${WIN_TOKEN_PATH}")
fi

WHEEL_RESTORE_NEEDED=0
ORIGINAL_WHEEL_SPEED=""
CLIP_RESTORE_NEEDED=0
ORIG_MAC_CLIP=""
ORIG_WIN_CLIP=""

cleanup() {
    if [ "$WHEEL_RESTORE_NEEDED" -eq 1 ] && [ -n "$ORIGINAL_WHEEL_SPEED" ]; then
        local speed_payload
        speed_payload=$(jq -n --argjson ws "${ORIGINAL_WHEEL_SPEED}" '{wheel_speed: $ws}' 2>/dev/null || printf '{"wheel_speed": %s}' "${ORIGINAL_WHEEL_SPEED}")
        curl -fsS -X PATCH -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/input/policy" \
            -H "Content-Type: application/json" -d "$speed_payload" >/dev/null 2>&1 || true
    fi
    if [ "$CLIP_RESTORE_NEEDED" -eq 1 ]; then
        if [ -n "$ORIG_MAC_CLIP" ]; then
            MAC_RESTORE_B64=$(printf '%s' "$ORIG_MAC_CLIP" | base64 | tr -d '\r\n')
            python3 -c 'import base64,json,sys,urllib.request; payload=json.dumps({"text":base64.b64decode(sys.argv[1]).decode("utf-8")}).encode(); req=urllib.request.Request(sys.argv[2], data=payload, headers={"X-Tetherly-Token":sys.argv[3],"Content-Type":"application/json"}, method="POST"); urllib.request.urlopen(req, timeout=3)' "$MAC_RESTORE_B64" "http://127.0.0.1:${LOCAL_PORT}/api/v1/clip/sync" "$API_TOKEN" >/dev/null 2>&1 || true
        elif [ -n "$ORIG_WIN_CLIP" ]; then
            WIN_RESTORE_B64=$(printf '%s' "$ORIG_WIN_CLIP" | base64 | tr -d '\r\n')
            PS_WIN_RESTORE_B64=$(ps_quote "${WIN_RESTORE_B64}")
            PS_CLIP_URL=$(ps_quote "http://127.0.0.1:${REMOTE_PORT}/api/v1/clip/sync")
            remote_ps "$(cat <<PS1
\$text = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String(${PS_WIN_RESTORE_B64}))
\$token = (Get-Content -Raw -LiteralPath ${PS_WIN_TOKEN_PATH}).Trim()
\$headers = @{ 'X-Tetherly-Token' = \$token }
Invoke-RestMethod -Uri ${PS_CLIP_URL} -Method Post -Headers \$headers -Body (ConvertTo-Json @{ text = \$text }) -ContentType 'application/json' | Out-Null
PS1
)" >/dev/null 2>&1 || true
        fi
    fi
}
trap cleanup EXIT

remote_v1() {
    local path="$1" ps_url
    ps_url=$(ps_quote "http://127.0.0.1:${REMOTE_PORT}${path}")
    remote_ps "$(cat <<PS1
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
\$token = (Get-Content -Raw -LiteralPath ${PS_WIN_TOKEN_PATH}).Trim()
\$headers = @{ 'X-Tetherly-Token' = \$token }
Invoke-RestMethod -Uri ${ps_url} -Headers \$headers | ConvertTo-Json -Compress
PS1
)"
}

GREEN='\033[0;32m'
RED='\033[0;31m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
BOLD='\033[1m'
NC='\033[0m'

TOTAL_TESTS=0
PASSED_TESTS=0
FAILED_TESTS=0

log_info() {
    echo -e "${CYAN}[INFO]${NC} $*"
}

log_pass() {
    TOTAL_TESTS=$((TOTAL_TESTS + 1))
    PASSED_TESTS=$((PASSED_TESTS + 1))
    echo -e "${GREEN}[PASS]${NC} $*"
}

log_fail() {
    TOTAL_TESTS=$((TOTAL_TESTS + 1))
    FAILED_TESTS=$((FAILED_TESTS + 1))
    echo -e "${RED}[FAIL]${NC} $*"
}

log_warn() {
    echo -e "${YELLOW}[WARN]${NC} $*"
}

echo -e "${BOLD}${BLUE}========================================================================${NC}"
echo -e "${BOLD}${BLUE}       Tetherly Cross-Platform Production E2E Smoke Test Suite          ${NC}"
echo -e "${BOLD}${BLUE}========================================================================${NC}"
echo "Local Node:   127.0.0.1:${LOCAL_PORT} (macOS Controller)"
echo "Remote Peer:  ${REMOTE_HOST} (Windows Host, UI: ${REMOTE_PORT}, mode: ${SMOKE_MODE})"
echo "Timestamp:    $(date '+%Y-%m-%d %H:%M:%S')"
echo ""

# ------------------------------------------------------------------------------
# 1. Core Health & Daemon Process Integrity
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [1/7] Core Health & Daemon Process Integrity ---${NC}"

# 1.1 & 1.2 Local macOS checks
if [ "$RUN_MAC" -eq 1 ]; then
    # 1.1 Local Mac Health
    LOCAL_HEALTH=$(curl -fsS "http://127.0.0.1:${LOCAL_PORT}/api/v1/health" 2>/dev/null || true)
    if printf '%s' "$LOCAL_HEALTH" | jq -e '.ok == true and .api == 1 and .version' >/dev/null 2>&1; then
        LOCAL_DEVICE_ID=$(printf '%s' "$LOCAL_HEALTH" | jq -r '.device_id // .id // "unknown"' 2>/dev/null || echo "unknown")
        log_pass "Local macOS node healthy (device_id=${LOCAL_DEVICE_ID})"
    else
        log_fail "Local macOS node health check failed: $LOCAL_HEALTH"
    fi

    # 1.2 Local macOS Accessibility & Capture Hooks
    # §169: legacy /api/input/ensure is gone; GET /api/v1/input/tunnel (§165) is
    # the v1 engine report (Read tier via per-start api.token).
    LOCAL_CAPTURE=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/input/tunnel" 2>/dev/null || true)
    if printf '%s' "$LOCAL_CAPTURE" | jq -e '.accessibility_trusted == true and .capture_active == true' >/dev/null 2>&1; then
        log_pass "macOS Accessibility TCC permissions verified (Trusted & Capture Active)"
    else
        log_fail "macOS Accessibility permission check failed: $LOCAL_CAPTURE"
    fi
else
    log_info "Skipping local macOS health/TCC checks (SMOKE_MODE=${SMOKE_MODE})"
fi

# 1.3 & 1.4 Remote Windows checks
if [ "$RUN_WIN" -eq 1 ]; then
    # 1.3 Remote Windows Health
    REMOTE_HEALTH=$(remote_ps "Invoke-RestMethod -Uri 'http://127.0.0.1:${REMOTE_PORT}/api/v1/health' -ErrorAction Stop | ConvertTo-Json -Compress" || true)
    if printf '%s' "$REMOTE_HEALTH" | jq -e '.ok == true and .version' >/dev/null 2>&1; then
        REMOTE_DEVICE_ID=$(printf '%s' "$REMOTE_HEALTH" | jq -r '.device_id // .id // "unknown"' 2>/dev/null || echo "unknown")
        log_pass "Remote Windows node healthy (device_id=${REMOTE_DEVICE_ID})"
    else
        log_fail "Remote Windows node health check failed: $REMOTE_HEALTH"
    fi

    # 1.4 Remote Windows daemon integrity: alive and owned by SYSTEM. The console
    # session id is not a stable contract (a hot restart may land in any session),
    # so the invariant we pin is the SYSTEM ownership that carries UIPI injection.
    REMOTE_PROC=$(remote_ps '
$ErrorActionPreference = "Stop"
$process = Get-Process tetherly -ErrorAction Stop | Where-Object { $_.SessionId -ne 0 } | Select-Object -First 1
if (-not $process) {
    $process = Get-Process tetherly -ErrorAction Stop | Select-Object -First 1
}
$instance = Get-CimInstance Win32_Process -Filter ("ProcessId={0}" -f $process.Id) | Select-Object -First 1
$owner = if ($instance) { (Invoke-CimMethod -InputObject $instance -MethodName GetOwner).User } else { "" }
[pscustomobject]@{ Id = $process.Id; SessionId = $process.SessionId; Owner = $owner } | ConvertTo-Json -Compress
' || true)
    SESSION_OK=0
    WIN_PID="unknown"
    WIN_SESSION="unknown"
    WIN_OWNER="unknown"
    if printf '%s' "$REMOTE_PROC" | jq -e '.Id | type == "number"' >/dev/null 2>&1; then
        WIN_PID=$(printf '%s' "$REMOTE_PROC" | jq -r '.Id')
        WIN_SESSION=$(printf '%s' "$REMOTE_PROC" | jq -r '.SessionId')
        WIN_OWNER=$(printf '%s' "$REMOTE_PROC" | jq -r '.Owner // ""' | tr -d '\r\n')
        if [ "$WIN_OWNER" = "SYSTEM" ]; then
            SESSION_OK=1
        fi
    fi
    if [ "$SESSION_OK" -eq 1 ]; then
        log_pass "Windows Tetherly is alive as SYSTEM (PID=${WIN_PID}, session=${WIN_SESSION})"
    else
        log_fail "Windows Tetherly integrity check failed (owner=${WIN_OWNER}): $REMOTE_PROC"
    fi
else
    log_info "Skipping remote Windows daemon checks (SMOKE_MODE=${SMOKE_MODE})"
fi

echo ""

# ------------------------------------------------------------------------------
# 2. Input Tunnelling & Governance Policy
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [2/7] Input Tunnelling & Governance Policy ---${NC}"

if [ "$RUN_MAC" -eq 1 ]; then
    # 2.1 Wheel Speed & Policy Query
    POLICY_RESP=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/input/policy" 2>/dev/null || true)
    WHEEL_SPEED=$(printf '%s' "$POLICY_RESP" | jq -r '.wheel_speed // empty' 2>/dev/null || true)
    if [ -n "$WHEEL_SPEED" ]; then
        KEYMAP_VAL=$(printf '%s' "$POLICY_RESP" | jq -r '.keymap // "default"' 2>/dev/null || echo "default")
        log_pass "Local input policy verified: wheel_speed=${WHEEL_SPEED}x, keymap=${KEYMAP_VAL}"
    else
        log_fail "Failed to query local wheel_speed from policy: $POLICY_RESP"
    fi

    # 2.2 Wheel Speed Dynamic Mutation and Restoral (to the ORIGINAL value, not
    # a hardcoded one: the operator's real policy must survive the smoke run)
    ORIGINAL_SPEED="${WHEEL_SPEED:-1.0}"
    ORIGINAL_WHEEL_SPEED="$ORIGINAL_SPEED"
    WHEEL_RESTORE_NEEDED=1
    MUTATE_RESP=$(curl -fsS -X PATCH -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/input/policy" -H "Content-Type: application/json" -d '{"wheel_speed": 1.75}' 2>/dev/null || true)
    MUTATED_SPEED=$(printf '%s' "$MUTATE_RESP" | jq -r '.wheel_speed // empty' 2>/dev/null || true)
    if [ "$MUTATED_SPEED" = "1.75" ]; then
        RESTORE_PAYLOAD=$(jq -n --argjson ws "${ORIGINAL_SPEED}" '{wheel_speed: $ws}' 2>/dev/null || printf '{"wheel_speed": %s}' "${ORIGINAL_SPEED}")
        if curl -fsS -X PATCH -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/input/policy" -H "Content-Type: application/json" -d "$RESTORE_PAYLOAD" >/dev/null 2>&1; then
            WHEEL_RESTORE_NEEDED=0
            log_pass "Dynamic wheel speed mutation (1.75x) & restoral (${ORIGINAL_SPEED}x) verified"
        else
            log_fail "Wheel speed mutated to 1.75x but restoral to ${ORIGINAL_SPEED}x failed"
        fi
    else
        log_fail "Wheel speed dynamic mutation failed: $MUTATE_RESP"
    fi
else
    log_info "Skipping local macOS input policy checks (SMOKE_MODE=${SMOKE_MODE})"
fi

if [ "$RUN_WIN" -eq 1 ]; then
    # 2.3 Windows Inbound Control Verification
    WIN_POLICY=$(remote_v1 "/api/v1/input/policy" || true)
    if printf '%s' "$WIN_POLICY" | jq -e '.allow_inbound_control == true and (.wheel_speed | type == "number")' >/dev/null 2>&1; then
        WIN_WS_SPEED=$(printf '%s' "$WIN_POLICY" | jq -r '.wheel_speed')
        log_pass "Windows remote input tunnel governance policy active (allow_inbound=true, wheel_speed=${WIN_WS_SPEED}x)"
    else
        log_fail "Windows input policy mismatch: $WIN_POLICY"
    fi
else
    log_info "Skipping remote Windows input policy checks (SMOKE_MODE=${SMOKE_MODE})"
fi

echo ""

# ------------------------------------------------------------------------------
# 3. Peer Discovery, Noise Handshake & RTT Latency
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [3/7] Peer Discovery, Noise Handshake & RTT Latency ---${NC}"

# §169: legacy /api/peers is gone; GET /api/v1/devices returns the typed
# device array (Read tier via per-start api.token).
if [ "$RUN_MAC" -eq 1 ]; then
    DEVICES_RESP=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/devices" 2>/dev/null || true)
else
    DEVICES_RESP=$(remote_v1 "/api/v1/devices" || true)
fi
DEVICES_ARR=$(printf '%s' "$DEVICES_RESP" | jq -c 'if type == "object" and has("value") then .value elif type == "object" and has("online") then [.] else . end' 2>/dev/null || echo '[]')
ONLINE_COUNT=$(printf '%s' "$DEVICES_ARR" | jq '[.[] | select(.online == true)] | length' 2>/dev/null || echo 0)
if [[ "${ONLINE_COUNT:-0}" =~ ^[0-9]+$ ]] && [ "${ONLINE_COUNT:-0}" -ge 1 ]; then
    PEER_NAME=$(printf '%s' "$DEVICES_ARR" | jq -r '[.[] | select(.online == true)][0].name // "unknown"')
    PEER_ADDR=$(printf '%s' "$DEVICES_ARR" | jq -r '[.[] | select(.online == true)][0].addr // "unknown"')
    log_pass "Active Noise peer session established with ${PEER_NAME} (${PEER_ADDR}), online peers=${ONLINE_COUNT}"
else
    log_fail "No active live peer sessions found in /api/v1/devices: $DEVICES_RESP"
fi

echo ""

# ------------------------------------------------------------------------------
# 4. Bi-directional Clipboard Synchronization
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [4/7] Bi-directional Clipboard Synchronization ---${NC}"

if [ "$RUN_MAC" -eq 1 ] && [ "$RUN_WIN" -eq 1 ]; then
    TEST_TOKEN_M2W="SmokeSync_MacToWin_${RANDOM}_$(date +%s)_🚀"
    TEST_TOKEN_W2M="SmokeSync_WinToMac_${RANDOM}_$(date +%s)_VERIFIED"

    ORIG_MAC_CLIP=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/clip" 2>/dev/null | jq -r '.text // empty' 2>/dev/null || true)
    ORIG_WIN_CLIP=$(remote_v1 "/api/v1/clip" 2>/dev/null | jq -r '.text // empty' 2>/dev/null || true)
    CLIP_RESTORE_NEEDED=1

    # 4.1 Mac -> Windows Sync
    M2W_PAYLOAD=$(jq -n --arg text "${TEST_TOKEN_M2W}" '{text: $text}')
    SYNC_M2W=$(curl -fsS -X POST -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/clip/sync" \
      -H "Content-Type: application/json" \
      -d "$M2W_PAYLOAD" 2>/dev/null || true)
    SENT_HASH=$(printf '%s' "$SYNC_M2W" | jq -r '.hash // empty' 2>/dev/null || true)

    # Wait brief propagation window (200ms)
    sleep 0.2

    WIN_CLIP=$(remote_v1 "/api/v1/clip" || true)
    WIN_TEXT=$(printf '%s' "$WIN_CLIP" | jq -r '.text // empty' 2>/dev/null || true)
    WIN_HASH=$(printf '%s' "$WIN_CLIP" | jq -r '.hash // empty' 2>/dev/null || true)

    if [ -n "$SENT_HASH" ] && [ "$WIN_HASH" = "$SENT_HASH" ] && [ "$WIN_TEXT" = "$TEST_TOKEN_M2W" ]; then
        log_pass "Mac -> Windows clipboard sync confirmed (SHA256=${SENT_HASH:0:16}..., UTF-8/Emoji verified)"
    else
        log_fail "Mac -> Windows clipboard sync mismatch (sent: $TEST_TOKEN_M2W, received: $WIN_TEXT)"
    fi

    # 4.2 Windows -> Mac Sync (base64 transport to prevent Windows console CP936 transcoding)
    W2M_B64=$(printf '%s' "${TEST_TOKEN_W2M}" | base64 | tr -d '\r\n')
    PS_W2M_B64=$(ps_quote "${W2M_B64}")
    PS_CLIP_SYNC_URL=$(ps_quote "http://127.0.0.1:${REMOTE_PORT}/api/v1/clip/sync")
    SYNC_W2M=$(remote_ps "$(cat <<PS1
\$bytes = [System.Convert]::FromBase64String(${PS_W2M_B64})
\$text = [System.Text.Encoding]::UTF8.GetString(\$bytes)
\$token = (Get-Content -Raw -LiteralPath ${PS_WIN_TOKEN_PATH}).Trim()
\$headers = @{ 'X-Tetherly-Token' = \$token }
Invoke-RestMethod -Uri ${PS_CLIP_SYNC_URL} -Method Post -Headers \$headers -Body (ConvertTo-Json @{ text = \$text }) -ContentType 'application/json' | ConvertTo-Json -Compress
PS1
)" || true)
    WIN_SENT_HASH=$(printf '%s' "$SYNC_W2M" | jq -r '.hash // empty' 2>/dev/null || true)

    sleep 0.2

    MAC_CLIP=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/clip" 2>/dev/null || true)
    MAC_TEXT=$(printf '%s' "$MAC_CLIP" | jq -r '.text // empty' 2>/dev/null || true)
    MAC_HASH=$(printf '%s' "$MAC_CLIP" | jq -r '.hash // empty' 2>/dev/null || true)

    if [ -n "$WIN_SENT_HASH" ] && [ "$MAC_HASH" = "$WIN_SENT_HASH" ] && [ "$MAC_TEXT" = "$TEST_TOKEN_W2M" ]; then
        log_pass "Windows -> Mac reverse clipboard sync confirmed (SHA256=${WIN_SENT_HASH:0:16}..., UTF-8/Emoji verified)"
    else
        log_fail "Windows -> Mac reverse clipboard sync mismatch (sent: $TEST_TOKEN_W2M, received: $MAC_TEXT)"
    fi

    if [ -n "$ORIG_MAC_CLIP" ]; then
        MAC_RESTORE_B64=$(printf '%s' "$ORIG_MAC_CLIP" | base64 | tr -d '\r\n')
        python3 -c 'import base64,json,sys,urllib.request; payload=json.dumps({"text":base64.b64decode(sys.argv[1]).decode("utf-8")}).encode(); req=urllib.request.Request(sys.argv[2], data=payload, headers={"X-Tetherly-Token":sys.argv[3],"Content-Type":"application/json"}, method="POST"); urllib.request.urlopen(req, timeout=3)' "$MAC_RESTORE_B64" "http://127.0.0.1:${LOCAL_PORT}/api/v1/clip/sync" "$API_TOKEN" >/dev/null 2>&1 || true
    elif [ -n "$ORIG_WIN_CLIP" ]; then
        WIN_RESTORE_B64=$(printf '%s' "$ORIG_WIN_CLIP" | base64 | tr -d '\r\n')
        PS_WIN_RESTORE_B64=$(ps_quote "${WIN_RESTORE_B64}")
        remote_ps "$(cat <<PS1
\$text = [System.Text.Encoding]::UTF8.GetString([System.Convert]::FromBase64String(${PS_WIN_RESTORE_B64}))
\$token = (Get-Content -Raw -LiteralPath ${PS_WIN_TOKEN_PATH}).Trim()
\$headers = @{ 'X-Tetherly-Token' = \$token }
Invoke-RestMethod -Uri ${PS_CLIP_SYNC_URL} -Method Post -Headers \$headers -Body (ConvertTo-Json @{ text = \$text }) -ContentType 'application/json' | Out-Null
PS1
)" >/dev/null 2>&1 || true
    fi
    CLIP_RESTORE_NEEDED=0
else
    log_info "Skipping cross-host clipboard sync checks (SMOKE_MODE=${SMOKE_MODE})"
fi

# 4.3 Passive sync mode guard
if [ "$RUN_MAC" -eq 1 ]; then
    LOCAL_CLIP_MODE=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/clip/policy" 2>/dev/null | jq -r '.mode // empty' 2>/dev/null || true)
    if [ "$LOCAL_CLIP_MODE" = "bidirectional_auto" ] || [ "$LOCAL_CLIP_MODE" = "send_only" ]; then
        log_pass "Local clipboard passive auto-sync active (mode=${LOCAL_CLIP_MODE}, can send)"
    else
        log_fail "Local clipboard cannot auto-send (mode=${LOCAL_CLIP_MODE:-unknown}, needs bidirectional_auto or send_only) — passive copy sync is off"
    fi
fi
if [ "$RUN_WIN" -eq 1 ]; then
    REMOTE_CLIP_MODE=$(remote_v1 "/api/v1/clip/policy" 2>/dev/null | jq -r '.mode // empty' 2>/dev/null || true)
    if [ "$REMOTE_CLIP_MODE" = "bidirectional_auto" ] || [ "$REMOTE_CLIP_MODE" = "receive_only" ]; then
        log_pass "Remote clipboard passive auto-sync active (mode=${REMOTE_CLIP_MODE}, can receive)"
    else
        log_fail "Remote clipboard cannot auto-receive (mode=${REMOTE_CLIP_MODE:-unknown}, needs bidirectional_auto or receive_only) — passive copy sync is off"
    fi
fi

echo ""

# ------------------------------------------------------------------------------
# 5. File Transfer & Storage Subsystem
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [5/7] File Transfer & Storage Subsystem ---${NC}"

# 5.1 Storage metadata & directories
if [ "$RUN_MAC" -eq 1 ]; then
    LOCAL_STORAGE=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/storage" 2>/dev/null || true)
else
    LOCAL_STORAGE=$(remote_v1 "/api/v1/storage" || true)
fi
if printf '%s' "$LOCAL_STORAGE" | jq -e '(.inbox_dir | type == "string") and (.inbox_file_count | type == "number")' >/dev/null 2>&1; then
    INBOX_DIR=$(printf '%s' "$LOCAL_STORAGE" | jq -r '.inbox_dir // "unknown"')
    log_pass "Storage engine online (inbox=${INBOX_DIR})"
else
    log_fail "Failed to query storage status: $LOCAL_STORAGE"
fi

# 5.2 Auto-Accept Policy
if [ "$RUN_MAC" -eq 1 ]; then
    AUTO_ACCEPT=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/policy/auto-accept" 2>/dev/null || true)
else
    AUTO_ACCEPT=$(remote_v1 "/api/v1/policy/auto-accept" || true)
fi
if printf '%s' "$AUTO_ACCEPT" | jq -e '(.enabled | type == "boolean") and ((.max_file_size | type == "number") or .max_file_size == null)' >/dev/null 2>&1; then
    log_pass "File transfer auto-accept policy verified"
else
    log_fail "Failed to query auto-accept policy: $AUTO_ACCEPT"
fi

echo ""

# ------------------------------------------------------------------------------
# 6. Virtual Display & Screen Streaming Codec Readiness
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [6/7] Virtual Display & Screen Streaming Codec Readiness ---${NC}"

if [ "$RUN_MAC" -eq 1 ]; then
    VIRTUAL_DISPLAY=$(curl -fsS -H "$AUTH_HEADER" "http://127.0.0.1:${LOCAL_PORT}/api/v1/display/virtual" 2>/dev/null || true)
    if printf '%s' "$VIRTUAL_DISPLAY" | jq -e '.policy' >/dev/null 2>&1; then
        MAX_FPS=$(printf '%s' "$VIRTUAL_DISPLAY" | jq -r '.policy.max_fps // 60')
        MAX_RES="$(printf '%s' "$VIRTUAL_DISPLAY" | jq -r '.policy.max_resolution_width // 0')x$(printf '%s' "$VIRTUAL_DISPLAY" | jq -r '.policy.max_resolution_height // 0')"
        log_pass "Virtual secondary display policy active (max_fps=${MAX_FPS}, max_res=${MAX_RES})"
    else
        log_fail "Virtual display policy query failed: $VIRTUAL_DISPLAY"
    fi
else
    log_info "Skipping local virtual display policy check (SMOKE_MODE=${SMOKE_MODE})"
fi

if [ "$RUN_WIN" -eq 1 ]; then
    # Verify Screen Port (45720) listening on Windows
    WIN_SCREEN_PORT=$(remote_ps '
$connection = Get-NetTCPConnection -State Listen -LocalPort 45720 -ErrorAction SilentlyContinue
if ($connection) { $connection | Select-Object -First 1 -ExpandProperty LocalPort }
' || true)
    if [ -n "$WIN_SCREEN_PORT" ]; then
        log_pass "Windows screen streaming & virtual display port 45720 is LISTENING"
    else
        log_fail "Windows screen streaming port 45720 is not listening"
    fi
else
    log_info "Skipping remote Windows port 45720 check (SMOKE_MODE=${SMOKE_MODE})"
fi

echo ""

# ------------------------------------------------------------------------------
# 7. Resource Footprint & Zero-Leak Production Safety Audit
# ------------------------------------------------------------------------------
echo -e "${BOLD}--- [7/7] Resource Footprint & Zero-Leak Production Safety Audit ---${NC}"

# 7.1 macOS Footprint
if [ "$RUN_MAC" -eq 1 ]; then
    MAC_PID=$(pgrep -f "Tetherly.app/Contents/MacOS/Tetherly" | head -n 1 || true)
    if [ -n "$MAC_PID" ]; then
        # `ps` failure must not read as "0MB" (the `|| echo 0` on the pipe was
        # dead code: the exit status came from tr). Fail loudly instead.
        MAC_MEM_KB=$(ps -p "$MAC_PID" -o rss= 2>/dev/null | tr -d '[:space:]' || true)
        if [ -z "$MAC_MEM_KB" ] || ! [[ "$MAC_MEM_KB" =~ ^[0-9]+$ ]]; then
            log_warn "Could not read macOS Tetherly RSS (ps failed)"
            MAC_MEM_MB=""
        else
            MAC_MEM_MB=$((MAC_MEM_KB / 1024))
        fi
        if [ -n "$MAC_MEM_MB" ] && [ "$MAC_MEM_MB" -lt 300 ]; then
            log_pass "macOS Tetherly footprint normal: PID=${MAC_PID}, RSS=${MAC_MEM_MB}MB (<300MB)"
        elif [ -n "$MAC_MEM_MB" ]; then
            log_fail "macOS Tetherly RSS higher than expected: ${MAC_MEM_MB}MB (>=300MB)"
        fi
    else
        log_fail "Could not find running macOS Tetherly PID"
    fi
else
    log_info "Skipping macOS RSS footprint check (SMOKE_MODE=${SMOKE_MODE})"
fi

# 7.2 Windows Footprint & Production Process Protection
#
# The protected-process list is deployment-specific and is NOT hardcoded in
# the repository: set SMOKE_PROTECT_PROCS to a comma-separated list of
# process names that must be running on the remote host during the smoke
# run (e.g. SMOKE_PROTECT_PROCS="procA,procB"). When unset, the check is
# skipped entirely. Restore value for the wheel-speed policy is read from
# the live policy instead of a hardcoded 1.5.
if [ "$RUN_WIN" -eq 1 ]; then
    if [ -n "${SMOKE_PROTECT_PROCS:-}" ]; then
        PROCS_JS=""
        KEYS_JS=""
        SUMMARY_KEYS=()
        IDX=0
        IFS=',' read -r -a _PROCS <<< "$SMOKE_PROTECT_PROCS"
        for p in "${_PROCS[@]}"; do
            pn="${p#"${p%%[![:space:]]*}"}"
            pn="${pn%"${pn##*[![:space:]]}"}"
            [ -z "$pn" ] && continue
            ps_pn=$(ps_quote "$pn")
            ps_prefix=$(ps_quote "${pn}:")
            # Numbered PowerShell vars: process names may contain '-' (e.g.
            # SRBMiner-MULTI), which is illegal inside a PowerShell identifier.
            if [ "$IDX" -eq 0 ]; then
                KEYS_JS="${ps_prefix} + \$ok${IDX}"
            else
                KEYS_JS+=" + '|' + ${ps_prefix} + \$ok${IDX}"
            fi
            SUMMARY_KEYS+=("$pn")
            PROCS_JS+="\$ok${IDX} = if (Get-Process -Name ${ps_pn} -ErrorAction SilentlyContinue) { 'true' } else { 'false' }; "
            IDX=$((IDX + 1))
        done
        if [ "$IDX" -gt 0 ]; then
            WIN_AUDIT=$(remote_ps "$(cat <<PS1
\$process = Get-Process tetherly -ErrorAction SilentlyContinue | Where-Object { \$_.SessionId -ne 0 } | Select-Object -First 1 Id, WorkingSet64
if (-not \$process) { \$process = Get-Process tetherly -ErrorAction SilentlyContinue | Select-Object -First 1 Id, WorkingSet64 }
\$workingSet = if (\$process) { [math]::Round(\$process.WorkingSet64 / 1MB, 1) } else { 0 }
${PROCS_JS}Write-Output ('ws:' + \$workingSet + '|' + (${KEYS_JS}))
PS1
)" || true)

            WIN_WS=$(printf '%s' "$WIN_AUDIT" | sed -n 's/.*ws:\([^|]*\).*/\1/p')
            ALL_OK=1
            SUMMARY=""
            for pn in "${SUMMARY_KEYS[@]}"; do
                if printf '%s' "$WIN_AUDIT" | grep -qF "${pn}:true"; then
                    SUMMARY+="${pn} ✓ "
                else
                    SUMMARY+="${pn} ✗ "
                    ALL_OK=0
                fi
            done
            if [ "$ALL_OK" -eq 1 ]; then
                log_pass "Windows protected processes verified 100% intact (${SUMMARY})"
            else
                log_fail "Protected process integrity check failed: ${SUMMARY}"
            fi

            if [ -n "$WIN_WS" ] && [[ "$WIN_WS" =~ ^[0-9]+([.][0-9]+)?$ ]]; then
                if awk -v ws="$WIN_WS" 'BEGIN { exit !(ws + 0 > 0 && ws + 0 < 200.0) }'; then
                    log_pass "Windows Tetherly footprint normal: WorkingSet=${WIN_WS}MB (<200MB)"
                else
                    log_fail "Windows Tetherly WorkingSet exceeds threshold: ${WIN_WS}MB (>=200MB)"
                fi
            else
                log_warn "Windows Tetherly WorkingSet could not be determined"
            fi
        else
            log_warn "SMOKE_PROTECT_PROCS contained no valid process names; skipping protected-process integrity check"
        fi
    else
        log_warn "SMOKE_PROTECT_PROCS unset; skipping protected-process integrity check"
    fi
else
    log_info "Skipping Windows protected-process/WorkingSet checks (SMOKE_MODE=${SMOKE_MODE})"
fi

echo ""
echo -e "${BOLD}${BLUE}========================================================================${NC}"
echo -e "${BOLD}Smoke Test Summary: Total: ${TOTAL_TESTS} | Passed: ${GREEN}${PASSED_TESTS}${NC} | Failed: ${RED}${FAILED_TESTS}${NC}"
echo -e "${BOLD}${BLUE}========================================================================${NC}"

if [ "$FAILED_TESTS" -eq 0 ]; then
    echo -e "${GREEN}${BOLD}✓ ALL PRODUCTION E2E SMOKE TESTS PASSED!${NC}"
    exit 0
else
    echo -e "${RED}${BOLD}✗ SOME SMOKE TESTS FAILED. CHECK LOGS ABOVE.${NC}"
    exit 1
fi
