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

for tool in xcodebuild xcodegen codesign zip; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "Error: $tool not found. Install Xcode / XcodeGen (brew install xcodegen)." >&2
        exit 1
    fi
done

CARGO_TOML="$REPO_ROOT/Cargo.toml"
VERSION="$(sed -n '/^\[workspace\.package\]/,/^\[/{ s/^version = "\([0-9][^"]*\)".*/\1/p; }' "$CARGO_TOML" | head -n 1)"
if ! [[ "$VERSION" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
    echo "Error: failed to extract valid X.Y.Z workspace version from $CARGO_TOML (got: '$VERSION')" >&2
    exit 1
fi
IFS=. read -r V_MAJOR V_MINOR V_PATCH <<< "$VERSION"
if (( 10#$V_MAJOR > 2100 || 10#$V_MINOR >= 1000 || 10#$V_PATCH >= 1000 )); then
    echo "Error: workspace version $VERSION exceeds version_code bounds" >&2
    exit 1
fi
VERSION_CODE=$((10#$V_MAJOR * 1000000 + 10#$V_MINOR * 1000 + 10#$V_PATCH))
if (( VERSION_CODE <= 0 || VERSION_CODE > 2100000000 )); then
    echo "Error: invalid computed version code $VERSION_CODE from $VERSION" >&2
    exit 1
fi

APP_GROUP_ID="${TETHERLY_APP_GROUP_ID:-group.app.tetherly.shared}"
if ! [[ "$APP_GROUP_ID" =~ ^[A-Za-z0-9._-]+$ ]]; then
    echo "Error: invalid TETHERLY_APP_GROUP_ID: $APP_GROUP_ID" >&2
    exit 1
fi

TMP_ENT_DIR=""
cleanup() {
    if [[ -n "${TMP_ENT_DIR:-}" ]]; then
        rm -rf "$TMP_ENT_DIR"
    fi
    rm -rf "$PAYLOAD_STAGE"
}
trap cleanup EXIT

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
    "MARKETING_VERSION=$VERSION"
    "CURRENT_PROJECT_VERSION=$VERSION_CODE"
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

echo "==> Building unsigned TetherlyApp.app (v$VERSION / build $VERSION_CODE)..."
rm -rf "$DERIVED_DATA"
xcodebuild "${XCODE_ARGS[@]}" build

APP_BUNDLE="$DERIVED_DATA/Build/Products/Release-iphoneos/TetherlyApp.app"
if [[ ! -d "$APP_BUNDLE" ]]; then
    echo "Error: expected built app bundle at $APP_BUNDLE" >&2
    exit 1
fi

EXT_ENT_SRC="$APP_DIR/BroadcastUpload/BroadcastUpload.entitlements"
APP_ENT_SRC="$APP_DIR/TetherlyApp/TetherlyApp.entitlements"
for ent_src in "$EXT_ENT_SRC" "$APP_ENT_SRC"; do
    if [[ ! -f "$ent_src" ]]; then
        echo "Error: missing entitlements template at $ent_src" >&2
        exit 1
    fi
done

echo "==> Packaging $IPA_OUT..."
rm -rf "$PAYLOAD_STAGE" "$IPA_OUT"
mkdir -p "$PAYLOAD_STAGE/Payload"
cp -R "$APP_BUNDLE" "$PAYLOAD_STAGE/Payload/TetherlyApp.app"

TMP_ENT_DIR="$(mktemp -d)"
EXT_ENT="$TMP_ENT_DIR/BroadcastUpload.entitlements"
APP_ENT="$TMP_ENT_DIR/TetherlyApp.entitlements"
sed 's|[$](TETHERLY_APP_GROUP_ID)|'"$APP_GROUP_ID"'|g' "$EXT_ENT_SRC" > "$EXT_ENT"
sed 's|[$](TETHERLY_APP_GROUP_ID)|'"$APP_GROUP_ID"'|g' "$APP_ENT_SRC" > "$APP_ENT"

EXT_STAGE="$PAYLOAD_STAGE/Payload/TetherlyApp.app/PlugIns/BroadcastUpload.appex"
APP_STAGE="$PAYLOAD_STAGE/Payload/TetherlyApp.app"
if [[ ! -d "$EXT_STAGE" ]]; then
    echo "Error: expected BroadcastUpload.appex at $EXT_STAGE" >&2
    exit 1
fi

echo "==> Embedding App Group entitlements ($APP_GROUP_ID) via ad-hoc codesign..."
codesign --force --sign - --entitlements "$EXT_ENT" --timestamp=none "$EXT_STAGE"
codesign --force --sign - --entitlements "$APP_ENT" --timestamp=none "$APP_STAGE"

echo "==> Verifying embedded App Group entitlements..."
for target in "$EXT_STAGE" "$APP_STAGE"; do
    ENT_DUMP="$(codesign -d --entitlements - "$target" 2>&1)"
    if ! printf '%s\n' "$ENT_DUMP" | LC_ALL=C grep -aFq "com.apple.security.application-groups" \
        || ! printf '%s\n' "$ENT_DUMP" | LC_ALL=C grep -aFq "$APP_GROUP_ID"; then
        echo "Error: embedded App Group entitlement ($APP_GROUP_ID) missing from $target" >&2
        printf '%s\n' "$ENT_DUMP" >&2
        exit 1
    fi
done

(
    cd "$PAYLOAD_STAGE"
    zip -qry "$IPA_OUT" Payload
)

echo "Done! Built unsigned IPA:"
echo "  - $IPA_OUT (v$VERSION / build $VERSION_CODE, App Group: $APP_GROUP_ID)"
