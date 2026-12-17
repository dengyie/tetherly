#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
# Package and sign Tetherly.app on macOS with stable Designated Requirement (DR).
# Ensures TCC Accessibility permissions are preserved across recompiles and updates.
#
# SECURITY TRADE-OFF (deliberate, read before distributing):
# The DR below anchors only on the bundle identifier. That is what makes TCC
# honor the Accessibility grant across recompiles, but it also means ANY
# locally-built binary claiming the same identifier and ad-hoc signature
# satisfies the same DR and inherits the granted Accessibility (global
# keyboard/mouse capture) permission. This bundle is ad-hoc signed without
# Hardened Runtime or notarization: it is intended for THIS machine only and
# must NOT be distributed. To distribute, switch to Developer ID signing:
#   -r="designated => anchor apple generic and identifier \"$BUNDLE_ID\" and certificate leaf[subject.OU] = \"<TEAMID>\""

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
APP_DIR="/Applications/Tetherly.app"
BUNDLE_ID="dev.tetherly.tetherly"
RESTART=false
BINARY_PATH=""
VIEWER_PATH=""
FROM_TAG=""
FROM_RUN=""
BUILD_LOCAL=false
ALLOW_UNSIGNED_DIGEST=false

while [[ $# -gt 0 ]]; do
    case "$1" in
        --restart)
            RESTART=true
            shift
            ;;
        --binary)
            BINARY_PATH="$2"
            shift 2
            ;;
        --viewer)
            VIEWER_PATH="$2"
            shift 2
            ;;
        --tag|--from-tag)
            FROM_TAG="$2"
            shift 2
            ;;
        --run-id|--from-run)
            FROM_RUN="$2"
            shift 2
            ;;
        --local)
            BUILD_LOCAL=true
            shift
            ;;
        --allow-unsigned-digest)
            ALLOW_UNSIGNED_DIGEST=true
            shift
            ;;
        -h|--help)
            echo "Usage: $0 [--restart] [--binary <path>] [--viewer <path>] [--tag <vX.Y.Z>] [--run-id <id>] [--local] [--allow-unsigned-digest]"
            echo ""
            echo "Options:"
            echo "  --restart                Gracefully stop running daemon and restart via LaunchServices after install"
            echo "  --binary <path>          Install specified pre-built binary (e.g. from GitHub CI)"
            echo "  --viewer <path>          Install specified pre-built tetherly-viewer binary inside Contents/MacOS/"
            echo "  --tag <vX.Y.Z>           Download and install binary from GitHub Release tag (default: latest)"
            echo "  --run-id <id>            Download and install artifact from GitHub Actions workflow run"
            echo "  --local                  Compile release binary locally via cargo (discouraged; CI is preferred)"
            echo "  --allow-unsigned-digest  Skip mandatory SHA256SUMS enforcement for CI downloads"
            exit 0
            ;;
        *)
            echo "Unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

TMP_CLEANUP=""
STAGE_DIR=""
cleanup() {
    if [ -n "$TMP_CLEANUP" ] && [ -d "$TMP_CLEANUP" ]; then
        rm -rf "$TMP_CLEANUP"
    fi
    if [ -n "$STAGE_DIR" ] && [ -d "$STAGE_DIR" ]; then
        rm -rf "$STAGE_DIR"
    fi
}
trap cleanup EXIT

echo "==> [1/4] Acquiring release binary..."
cd "$REPO_ROOT"

if [ -n "$VIEWER_PATH" ] && [ ! -f "$VIEWER_PATH" ]; then
    echo "Error: specified viewer binary not found at $VIEWER_PATH" >&2
    exit 1
fi

if [ -n "$BINARY_PATH" ]; then
    if [ ! -f "$BINARY_PATH" ]; then
        echo "Error: specified binary not found at $BINARY_PATH" >&2
        exit 1
    fi
    echo "==> Using provided binary: $BINARY_PATH"
    if [ -z "$VIEWER_PATH" ]; then
        SIBLING_VIEWER="$(dirname "$BINARY_PATH")/tetherly-viewer-macos-arm64"
        if [ -f "$SIBLING_VIEWER" ]; then
            VIEWER_PATH="$SIBLING_VIEWER"
        elif [ -f "$(dirname "$BINARY_PATH")/tetherly-viewer" ]; then
            VIEWER_PATH="$(dirname "$BINARY_PATH")/tetherly-viewer"
        fi
    fi
elif [ -n "$FROM_RUN" ]; then
    echo "==> Downloading artifact from GitHub Actions run $FROM_RUN..."
    TMP_CLEANUP=$(mktemp -d /tmp/tetherly-ci-XXXXXX)
    # §212: digest-check like deploy.sh does — an unverified binary must not
    # reach /Applications just because it came from a different door.
    gh run download "$FROM_RUN" -n "tetherly-macos-arm64" -D "$TMP_CLEANUP"
    gh run download "$FROM_RUN" -n "tetherly-release-digests" -D "$TMP_CLEANUP" || true
    BINARY_PATH="$TMP_CLEANUP/tetherly-macos-arm64"
    [ -f "$TMP_CLEANUP/tetherly-viewer-macos-arm64" ] && VIEWER_PATH="$TMP_CLEANUP/tetherly-viewer-macos-arm64"
elif [ -n "$FROM_TAG" ]; then
    echo "==> Downloading artifact from GitHub Release tag $FROM_TAG..."
    TMP_CLEANUP=$(mktemp -d /tmp/tetherly-ci-XXXXXX)
    gh release download "$FROM_TAG" -p "tetherly-macos-arm64" -p "SHA256SUMS" -D "$TMP_CLEANUP"
    gh release download "$FROM_TAG" -p "tetherly-viewer-macos-arm64" -D "$TMP_CLEANUP" || true
    BINARY_PATH="$TMP_CLEANUP/tetherly-macos-arm64"
    [ -f "$TMP_CLEANUP/tetherly-viewer-macos-arm64" ] && VIEWER_PATH="$TMP_CLEANUP/tetherly-viewer-macos-arm64"
elif [ "$BUILD_LOCAL" = true ]; then
    echo "==> Building release binary locally via cargo..."
    cargo build --release -p tetherly-node -p tetherly-cli
    cargo build --release -p tetherly-node --bin tetherly-viewer
    BINARY_PATH="$REPO_ROOT/target/release/tetherly"
    [ -f "$REPO_ROOT/target/release/tetherly-viewer" ] && VIEWER_PATH="$REPO_ROOT/target/release/tetherly-viewer"
else
    # Default: download the latest release artifact from GitHub CI. There is
    # deliberately NO local-build fallback (the repo is CI-only by design —
    # 6d28b9d): a silent local compile would ship an unreviewed binary.
    LATEST_TAG=$(gh release view --json tagName -q .tagName 2>/dev/null || true)
    if [ -z "$LATEST_TAG" ]; then
        echo "Error: no binary specified and no GitHub release found. Pass --binary <path> (or --tag/--run-id)." >&2
        exit 1
    fi
    echo "==> No binary specified, downloading latest CI release ($LATEST_TAG)..."
    TMP_CLEANUP=$(mktemp -d /tmp/tetherly-ci-XXXXXX)
    gh release download "$LATEST_TAG" -p "tetherly-macos-arm64" -p "SHA256SUMS" -D "$TMP_CLEANUP"
    gh release download "$LATEST_TAG" -p "tetherly-viewer-macos-arm64" -D "$TMP_CLEANUP" || true
    BINARY_PATH="$TMP_CLEANUP/tetherly-macos-arm64"
    [ -f "$TMP_CLEANUP/tetherly-viewer-macos-arm64" ] && VIEWER_PATH="$TMP_CLEANUP/tetherly-viewer-macos-arm64"
fi

# §212: verify the downloaded binary against SHA256SUMS (fail-closed unless
# --allow-unsigned-digest is explicitly passed; --binary from a local path is exempt).
if [ -n "$TMP_CLEANUP" ]; then
    if [ ! -s "$TMP_CLEANUP/SHA256SUMS" ]; then
        if [ "$ALLOW_UNSIGNED_DIGEST" = true ]; then
            echo "WARN: SHA256SUMS missing; continuing because --allow-unsigned-digest was passed." >&2
        else
            echo "Error: SHA256SUMS manifest is missing for CI download; refusing install (pass --allow-unsigned-digest to override)." >&2
            exit 1
        fi
    else
        expected=$(awk -v name="$(basename "$BINARY_PATH")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_CLEANUP/SHA256SUMS")
        if [ -z "$expected" ]; then
            echo "Error: missing SHA256SUMS digest for $(basename "$BINARY_PATH"); refusing install." >&2
            exit 1
        fi
        actual=$(shasum -a 256 "$BINARY_PATH" | awk '{print $1}')
        if [ "$actual" != "$expected" ]; then
            echo "Error: checksum mismatch for $(basename "$BINARY_PATH") (expected $expected, got $actual); refusing install." >&2
            exit 1
        fi
        viewer_manifest_digest=$(awk '$2 == "tetherly-viewer-macos-arm64" || $2 == "./tetherly-viewer-macos-arm64" || $2 == "*tetherly-viewer-macos-arm64" {print $1; exit}' "$TMP_CLEANUP/SHA256SUMS")
        if [ -n "$viewer_manifest_digest" ] && { [ -z "$VIEWER_PATH" ] || [ ! -f "$VIEWER_PATH" ]; }; then
            echo "Error: SHA256SUMS requires tetherly-viewer-macos-arm64, but the viewer binary is missing (download failed); refusing install." >&2
            exit 1
        fi
        if [ -n "$VIEWER_PATH" ]; then
            if [ ! -f "$VIEWER_PATH" ]; then
                echo "Error: viewer binary not found at $VIEWER_PATH; refusing install." >&2
                exit 1
            fi
            expected_v=$(awk -v name="$(basename "$VIEWER_PATH")" '$2 == name || $2 == "./" name || $2 == "*" name {print $1; exit}' "$TMP_CLEANUP/SHA256SUMS")
            if [ -z "$expected_v" ]; then
                echo "Error: missing SHA256SUMS digest for $(basename "$VIEWER_PATH"); refusing install." >&2
                exit 1
            fi
            actual_v=$(shasum -a 256 "$VIEWER_PATH" | awk '{print $1}')
            if [ "$actual_v" != "$expected_v" ]; then
                echo "Error: checksum mismatch for $(basename "$VIEWER_PATH") (expected $expected_v, got $actual_v); refusing install." >&2
                exit 1
            fi
        fi
    fi
fi

# Populate CFBundleShortVersionString from --tag (stripping leading 'v'),
# falling back cleanly to the workspace version in Cargo.toml.
BUNDLE_VERSION=""
VERSION_TAG="${FROM_TAG:-${LATEST_TAG:-}}"
if [ -n "$VERSION_TAG" ]; then
    BUNDLE_VERSION="${VERSION_TAG#v}"
fi
if [ -z "$BUNDLE_VERSION" ]; then
    BUNDLE_VERSION=$(sed -n '/^\[workspace.package\]/,/^\[/{ s/^version = "\([0-9][^"]*\)".*/\1/p; }' "$REPO_ROOT/Cargo.toml" | head -n 1 || true)
fi
if [ -z "$BUNDLE_VERSION" ]; then
    BUNDLE_VERSION=$(cargo metadata --no-deps --format-version 1 2>/dev/null \
        | python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])' \
        2>/dev/null || grep -m1 '^version' "$REPO_ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/' || true)
fi
if [ -z "$BUNDLE_VERSION" ]; then
    BUNDLE_VERSION="0.0.0"
fi
echo "==> Bundle version: ${BUNDLE_VERSION}"

# Assemble and sign a STAGED bundle first, then swap it in atomically: any
# failure before the swap leaves the previous (working) install untouched —
# the old in-place flow could destroy /Applications/Tetherly.app mid-way and
# leave neither a working old nor a usable new bundle.
STAGE_DIR=$(mktemp -d /tmp/tetherly-stage-XXXXXX)
STAGED_APP="$STAGE_DIR/Tetherly.app"

echo "==> [2/4] Assembling staged Tetherly.app bundle..."
mkdir -p "$STAGED_APP/Contents/MacOS"
mkdir -p "$STAGED_APP/Contents/Resources"

cp "$BINARY_PATH" "$STAGED_APP/Contents/MacOS/Tetherly"
chmod +x "$STAGED_APP/Contents/MacOS/Tetherly"

if [ -n "$VIEWER_PATH" ] && [ -f "$VIEWER_PATH" ]; then
    echo "==> Bundling tetherly-viewer into app bundle..."
    cp "$VIEWER_PATH" "$STAGED_APP/Contents/MacOS/tetherly-viewer"
    chmod +x "$STAGED_APP/Contents/MacOS/tetherly-viewer"
fi

# §219 brand: the mango mark (client/src-tauri/icons/icon.icns, generated
# from assets/brand/mac47054639-1024.png) becomes the bundle icon so Finder,
# Dock and the login-items list show it instead of the generic app glyph.
ICON_ICNS="$REPO_ROOT/client/src-tauri/icons/icon.icns"
if [[ -f "$ICON_ICNS" ]]; then
    cp "$ICON_ICNS" "$STAGED_APP/Contents/Resources/Tetherly.icns"
else
    echo "WARN: $ICON_ICNS missing; bundle ships without an icon" >&2
fi

cat << EOF > "$STAGED_APP/Contents/Info.plist"
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>Tetherly</string>
    <key>CFBundleIconFile</key>
    <string>Tetherly</string>
    <key>CFBundleIdentifier</key>
    <string>dev.tetherly.tetherly</string>
    <key>CFBundleName</key>
    <string>Tetherly</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${BUNDLE_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>1</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
</dict>
</plist>
EOF

echo "==> [3/4] Signing staged bundle with stable Designated Requirement..."
# Remove old ad-hoc signatures / test artifacts inside the staged bundle
find "$STAGED_APP" -name ".DS_Store" -delete 2>/dev/null || true

# Sign binary and bundle with explicit identifier and designated requirement
codesign -f -s - \
    --identifier "$BUNDLE_ID" \
    -r="designated => identifier \"$BUNDLE_ID\"" \
    "$STAGED_APP/Contents/MacOS/Tetherly"

if [ -x "$STAGED_APP/Contents/MacOS/tetherly-viewer" ]; then
    codesign -f -s - \
        --identifier "${BUNDLE_ID}.viewer" \
        "$STAGED_APP/Contents/MacOS/tetherly-viewer"
fi

codesign -f -s - \
    --identifier "$BUNDLE_ID" \
    -r="designated => identifier \"$BUNDLE_ID\"" \
    "$STAGED_APP"

echo "==> Verifying signature and DR of the staged bundle:"
codesign -d -r- "$STAGED_APP"

LAUNCHD_LABEL="dev.tetherly.tetherly"
restart_restored_app() {
    echo "==> Restarting restored $APP_DIR..." >&2
    "$APP_DIR/Contents/MacOS/Tetherly" service install >/dev/null 2>&1 || true
    launchctl kickstart -k "gui/$(id -u)/$LAUNCHD_LABEL" >/dev/null 2>&1 || open "$APP_DIR"
    local rollback_health=""
    for _ in $(seq 1 40); do
        if curl -fsS http://127.0.0.1:45716/api/v1/health 2>/dev/null | grep -q '"ok"[[:space:]]*:[[:space:]]*true'; then
            rollback_health=1
            break
        fi
        sleep 0.25
    done
    if [ -n "$rollback_health" ]; then
        echo "==> Rollback verified: previous daemon recovered /api/v1/health." >&2
        return 0
    fi
    echo "Error: rollback completed, but previous daemon did not pass /api/v1/health within 10s!" >&2
    return 1
}

if [ "$RESTART" = true ]; then
    # Shut the previous daemon down ONLY AFTER building, staging, and signing
    # succeed, and BEFORE replacing the live bundle: overwriting a running
    # signed image can get the live process SIGKILLed by code-signing validation.
    echo "==> Stopping previous daemon before swapping bundle..."
    launchctl bootout "gui/$(id -u)/$LAUNCHD_LABEL" >/dev/null 2>&1 || true
    API_TOKEN_FILE="${TETHERLY_DATA_DIR:-$HOME/.local/share/tetherly}/api.token"
    API_TOKEN=""
    [ -r "$API_TOKEN_FILE" ] && API_TOKEN=$(tr -d '[:space:]' < "$API_TOKEN_FILE")
    curl -s --config - >/dev/null 2>&1 <<CURLCFG || true
header = "X-Tetherly-Token: ${API_TOKEN}"
request = "POST"
url = "http://127.0.0.1:45716/api/v1/system/shutdown"
CURLCFG
    daemon_stopped=""
    for _ in $(seq 1 20); do
        if ! pgrep -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1; then
            daemon_stopped=1
            break
        fi
        sleep 0.25
    done
    if [ -z "$daemon_stopped" ]; then
        LAUNCHD_PLIST="$HOME/Library/LaunchAgents/$LAUNCHD_LABEL.plist"
        if [ -f "$LAUNCHD_PLIST" ]; then
            launchctl bootstrap "gui/$(id -u)" "$LAUNCHD_PLIST" >/dev/null 2>&1 || true
        elif [ -x "$APP_DIR/Contents/MacOS/Tetherly" ]; then
            "$APP_DIR/Contents/MacOS/Tetherly" service install >/dev/null 2>&1 || true
        fi
        echo "Error: previous daemon did not stop within 5s — aborting so the" >&2
        echo "       running binary is not truncated. Kill it manually and retry." >&2
        exit 1
    fi
fi

echo "==> Swapping staged bundle into $APP_DIR..."
OLD_APP=""
# Same-volume rename keeps this near-atomic; move the old bundle aside first
# (rename onto a non-empty directory fails). When --restart is used, keep $OLD_APP
# until /api/v1/health proves the new bundle came up cleanly, rolling back if not.
if [ -d "$APP_DIR" ]; then
    OLD_APP="$APP_DIR.old.$$"
    if ! mv "$APP_DIR" "$OLD_APP"; then
        echo "Error: failed to move previous bundle aside." >&2
        if [ "$RESTART" = true ]; then
            restart_restored_app || true
        fi
        exit 1
    fi
    if ! mv "$STAGED_APP" "$APP_DIR"; then
        mv "$OLD_APP" "$APP_DIR" || true
        echo "Error: failed to move staged bundle into place; previous install restored." >&2
        if [ "$RESTART" = true ]; then
            restart_restored_app || true
        fi
        exit 1
    fi
else
    mv "$STAGED_APP" "$APP_DIR"
fi

if [ "$RESTART" = true ]; then
    echo "==> [4/4] Restarting the daemon..."
    echo "==> Ensuring daemon autostart (tetherly service install)..."
    if "$APP_DIR/Contents/MacOS/Tetherly" service install; then
        launchctl kickstart "gui/$(id -u)/$LAUNCHD_LABEL" >/dev/null 2>&1 || open "$APP_DIR"
    else
        echo "WARN: service install failed — starting via LaunchServices" >&2
        open "$APP_DIR"
    fi
    health_ready=""
    for _ in $(seq 1 40); do
        if curl -fsS http://127.0.0.1:45716/api/v1/health 2>/dev/null | grep -q '"ok"[[:space:]]*:[[:space:]]*true'; then
            health_ready=1
            break
        fi
        sleep 0.25
    done
    if [ -z "$health_ready" ]; then
        echo "Error: new daemon did not pass /api/v1/health within 10s!" >&2
        if [ -n "$OLD_APP" ] && [ -d "$OLD_APP" ]; then
            echo "==> Rolling back to previous bundle $OLD_APP..." >&2
            launchctl bootout "gui/$(id -u)/$LAUNCHD_LABEL" >/dev/null 2>&1 || true
            pkill -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1 || true
            for _ in $(seq 1 20); do
                if ! pgrep -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1; then
                    break
                fi
                sleep 0.25
            done
            if pgrep -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1; then
                pkill -KILL -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1 || true
                for _ in $(seq 1 10); do
                    pgrep -f "Tetherly.app/Contents/MacOS/Tetherly" >/dev/null 2>&1 || break
                    sleep 0.2
                done
            fi
            rm -rf "$APP_DIR"
            mv "$OLD_APP" "$APP_DIR"
            restart_restored_app || true
        fi
        exit 1
    fi
    [ -n "$OLD_APP" ] && [ -d "$OLD_APP" ] && rm -rf "$OLD_APP"
    echo "==> Verifying accessibility status:"
    TOKEN_FILE="${TETHERLY_DATA_DIR:-$HOME/.local/share/tetherly}/api.token"
    if [ -r "$TOKEN_FILE" ]; then
        curl -s --config - <<CURLCFG | jq . || true
header = "X-Tetherly-Token: $(tr -d '[:space:]' < "$TOKEN_FILE")"
url = "http://127.0.0.1:45716/api/v1/input"
CURLCFG
    fi
else
    [ -n "$OLD_APP" ] && [ -d "$OLD_APP" ] && rm -rf "$OLD_APP"
    echo "==> [4/4] Package complete: $APP_DIR is ready."
fi
