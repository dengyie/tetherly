#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
# Build TetherlyMobile.xcframework (aarch64-apple-ios + aarch64-apple-ios-sim)
# from crates/tetherly-android and package headers from crates/tetherly-android/include.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
INCLUDE_DIR="$REPO_ROOT/crates/tetherly-android/include"
OUT_ROOT="$REPO_ROOT/target/ios"
XCFRAMEWORK_OUT="$OUT_ROOT/TetherlyMobile.xcframework"
IOS_FRAMEWORKS_DIR="$REPO_ROOT/ios/TetherlyIOS/Frameworks"

TARGETS=(
    "aarch64-apple-ios"
    "aarch64-apple-ios-sim"
)

if [[ "$(uname -s)" != "Darwin" ]]; then
    echo "Error: build-ios-xcframework.sh must run on macOS (xcodebuild required)." >&2
    exit 1
fi

if ! command -v xcodebuild >/dev/null 2>&1; then
    echo "Error: xcodebuild not found. Install Xcode Command Line Tools / Xcode." >&2
    exit 1
fi

if [[ ! -f "$INCLUDE_DIR/tetherly_mobile.h" ]]; then
    echo "Error: missing C header at $INCLUDE_DIR/tetherly_mobile.h" >&2
    exit 1
fi

INSTALLED_TARGETS="$(rustup target list --installed)"
for target in "${TARGETS[@]}"; do
    if ! echo "$INSTALLED_TARGETS" | grep -qx "$target"; then
        echo "Installing missing Rust target: $target"
        rustup target add "$target"
    fi
done

build_staticlib() {
    local target="$1"
    local lib_path="$REPO_ROOT/target/$target/release/libtetherly_android.a"

    echo "==> Building tetherly-android staticlib for $target..."
    cargo build --manifest-path "$REPO_ROOT/Cargo.toml" \
        --release \
        --target "$target" \
        -p tetherly-android \
        --lib

    if [[ ! -f "$lib_path" ]]; then
        echo "Staticlib not emitted by cargo build; invoking cargo rustc --crate-type staticlib..."
        cargo rustc --manifest-path "$REPO_ROOT/Cargo.toml" \
            --release \
            --target "$target" \
            -p tetherly-android \
            --lib \
            -- --crate-type=staticlib
    fi

    if [[ ! -f "$lib_path" ]]; then
        echo "Error: expected staticlib at $lib_path" >&2
        exit 1
    fi
}

cd "$REPO_ROOT"
for target in "${TARGETS[@]}"; do
    build_staticlib "$target"
done

IOS_LIB="$REPO_ROOT/target/aarch64-apple-ios/release/libtetherly_android.a"
SIM_LIB="$REPO_ROOT/target/aarch64-apple-ios-sim/release/libtetherly_android.a"

mkdir -p "$OUT_ROOT" "$IOS_FRAMEWORKS_DIR"
rm -rf "$XCFRAMEWORK_OUT"

echo "==> Creating $XCFRAMEWORK_OUT..."
xcodebuild -create-xcframework \
    -library "$IOS_LIB" -headers "$INCLUDE_DIR" \
    -library "$SIM_LIB" -headers "$INCLUDE_DIR" \
    -output "$XCFRAMEWORK_OUT"

rm -rf "$IOS_FRAMEWORKS_DIR/TetherlyMobile.xcframework"
cp -R "$XCFRAMEWORK_OUT" "$IOS_FRAMEWORKS_DIR/TetherlyMobile.xcframework"

echo "Done! Built:"
echo "  - $XCFRAMEWORK_OUT"
echo "  - $IOS_FRAMEWORKS_DIR/TetherlyMobile.xcframework"
