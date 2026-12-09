#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
# Generate TetherlyIOSApp.xcodeproj via XcodeGen, build an unsigned Release .app,
# and package target/ios/TetherlyIOS-unsigned.ipa for AltStore/SideStore sideloading.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
APP_DIR="$REPO_ROOT/ios/App"
XCFRAMEWORK_PATH="$REPO_ROOT/ios/TetherlyIOS/Frameworks/TetherlyMobile.xcframework"
OUT_ROOT="$REPO_ROOT/target/ios"
DERIVED_DATA="$OUT_ROOT/DerivedData"
PAYLOAD_STAGE="$OUT_ROOT/ipa_stage"
IPA_OUT="$OUT_ROOT/TetherlyIOS-unsigned.ipa"

SKIP_RUST=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --skip-rust)
            SKIP_RUST=1
            shift
            ;;
        -h|--help)
            cat <<'EOF'
Usage: scripts/build-ios-ipa.sh [--skip-rust]

Options:
  --skip-rust   Skip running scripts/build-ios-xcframework.sh and reuse existing XCFramework.

Environment overrides:
  TETHERLY_APP_BUNDLE_ID   Custom main app bundle ID (default: app.tetherly.ios)
  TETHERLY_APP_GROUP_ID    Custom App Group ID (default: group.app.tetherly.shared)
EOF
            exit 0
            ;;
        *)
            echo "Error: unknown argument: $1" >&2
            exit 1
            ;;
    esac
done

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "Error: build-ios-ipa.sh must run on macOS (xcodebuild & xcodegen required)." >&2
    exit 1
fi

for tool in xcodebuild xcodegen zip; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "Error: $tool not found. Install Xcode / XcodeGen (`brew install xcodegen`)." >&2
        exit 1
    fi
done

if [[ "$SKIP_RUST" -eq 0 ]]; then
    "$SCRIPT_DIR/build-ios-xcframework.sh"
fi

if [[ ! -d "$XCFRAMEWORK_PATH" ]]; then
    echo "Error: missing XCFramework at $XCFRAMEWORK_PATH. Run scripts/build-ios-xcframework.sh first." >&2
    exit 1
fi

echo "==> Generating Xcode project via XcodeGen in $APP_DIR..."
(
    cd "$APP_DIR"
    xcodegen generate
)

XCODE_ARGS=(
    -project "$APP_DIR/TetherlyIOSApp.xcodeproj"
    -scheme TetherlyApp
    -configuration Release
    -sdk iphoneos
    -derivedDataPath "$DERIVED_DATA"
    CODE_SIGNING_ALLOWED=NO
    CODE_SIGNING_REQUIRED=NO
    CODE_SIGN_IDENTITY=""
)

if [[ -n "${TETHERLY_APP_BUNDLE_ID:-}" ]]; then
    XCODE_ARGS+=("TETHERLY_APP_BUNDLE_ID=$TETHERLY_APP_BUNDLE_ID")
fi
if [[ -n "${TETHERLY_APP_GROUP_ID:-}" ]]; then
    XCODE_ARGS+=("TETHERLY_APP_GROUP_ID=$TETHERLY_APP_GROUP_ID")
fi

echo "==> Building unsigned TetherlyApp.app..."
rm -rf "$DERIVED_DATA"
xcodebuild "${XCODE_ARGS[@]}" build

APP_BUNDLE="$DERIVED_DATA/Build/Products/Release-iphoneos/TetherlyApp.app"
if [[ ! -d "$APP_BUNDLE" ]]; then
    echo "Error: expected built app bundle at $APP_BUNDLE" >&2
    exit 1
fi

echo "==> Packaging $IPA_OUT..."
rm -rf "$PAYLOAD_STAGE" "$IPA_OUT"
mkdir -p "$PAYLOAD_STAGE/Payload"
cp -R "$APP_BUNDLE" "$PAYLOAD_STAGE/Payload/TetherlyApp.app"

(
    cd "$PAYLOAD_STAGE"
    zip -qry "$IPA_OUT" Payload
)
rm -rf "$PAYLOAD_STAGE"

echo "Done! Built unsigned IPA:"
echo "  - $IPA_OUT"
