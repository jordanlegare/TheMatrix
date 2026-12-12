#!/usr/bin/env bash
# Run from any directory with the required local platform SDK installed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
root=$(pwd)
export CARGO_TARGET_DIR="$root/target"
platform=${1:-}
case "$platform" in
    android)
        [[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || {
            echo "Android validation currently requires a Linux x86_64 developer host." >&2; exit 2;
        }
        : "${ANDROID_HOME:?Set ANDROID_HOME to the local Android SDK}"
        export PATH="$ANDROID_HOME/platform-tools:$PATH"
        command -v gradle >/dev/null
        gradle --version | grep -Fx 'Gradle 8.10.2'
        adb get-state | grep -Fx device
        [[ "$(adb shell getprop ro.kernel.qemu | tr -d '\r')" == 1 ]] || {
            echo "Start an Android emulator and select it with ANDROID_SERIAL if needed." >&2; exit 2;
        }
        [[ "$(adb shell getprop ro.product.cpu.abi | tr -d '\r')" == x86_64 ]] || {
            echo "Use an x86_64 Android emulator." >&2; exit 2;
        }
        host_lib=libthematrix_ffi.so
        ;;
    ios)
        [[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || {
            echo "iOS validation requires an Apple-silicon Mac with Xcode." >&2; exit 2;
        }
        : "${IOS_SIMULATOR_UDID:?Select a local iOS simulator with xcrun simctl list devices available}"
        xcodebuild -version
        xcrun simctl list devices available | grep -F "$IOS_SIMULATOR_UDID"
        host_lib=libthematrix_ffi.dylib
        export IPHONEOS_DEPLOYMENT_TARGET=15.0
        ;;
    *)
        echo "Usage: bash scripts/mobile/validate-local.sh android|ios" >&2; exit 2 ;;
esac

git rev-parse HEAD
rustc --version
cargo build --locked -p thematrix-ffi --lib
mkdir -p target/mobile
stage=$(mktemp -d "$root/target/mobile/bindings.XXXXXX")
trap 'rm -rf "$stage"' EXIT
cargo run --locked -p thematrix-ffi --features bindgen --bin thematrix-bindgen -- \
    generate --no-format --language swift --language kotlin --out-dir "$stage" "target/debug/$host_lib"
mkdir -p "$stage/kotlin" "$stage/swift"
find "$stage" -maxdepth 1 -name '*.kt' -exec cp {} "$stage/kotlin/" \;
find "$stage" -maxdepth 1 \( -name '*.swift' -o -name '*.h' -o -name '*.modulemap' \) -exec cp {} "$stage/swift/" \;
test -n "$(find "$stage/kotlin" -name '*.kt' -print -quit)"
test -n "$(find "$stage/swift" -name '*.swift' -print -quit)"
test -n "$(find "$stage/swift" -name '*.h' -print -quit)"
test -n "$(find "$stage/swift" -name '*.modulemap' -print -quit)"
# These are generated build outputs only; never touch engine data directories.
rm -rf "$root/target/mobile/bindings"
mkdir -p target/mobile/bindings
cp -R "$stage/kotlin" "$stage/swift" target/mobile/bindings/

# A fresh output directory is populated only after all checks pass.
dist=$(mktemp -d "$root/target/mobile/validated-$platform.XXXXXX")
case "$platform" in
    android)
        rustup target add aarch64-linux-android x86_64-linux-android
        rm -rf "$root/target/mobile/jniLibs"
        bash scripts/mobile/build-android.sh aarch64-linux-android
        bash scripts/mobile/build-android.sh x86_64-linux-android
        gradle -p sdk/android assembleRelease
        archive=$(find sdk/android/build/outputs/aar -name '*-release.aar' -print -quit)
        test -n "$archive"
        unzip -Z1 "$archive" > "$stage/aar-entries"
        grep -Fx 'jni/arm64-v8a/libthematrix_ffi.so' "$stage/aar-entries"
        grep -Fx 'jni/x86_64/libthematrix_ffi.so' "$stage/aar-entries"
        unzip -p "$archive" classes.jar > "$stage/engine-classes.jar"
        jar tf "$stage/engine-classes.jar" > "$stage/engine-classes"
        grep -Fx 'org/thematrix/engine/Engine.class' "$stage/engine-classes"
        gradle -p sdk/android connectedDebugAndroidTest
        cp "$archive" "$dist/"
        ;;
    ios)
        rustup target add aarch64-apple-ios aarch64-apple-ios-sim
        for target in aarch64-apple-ios aarch64-apple-ios-sim; do
            cargo build --locked --release -p thematrix-ffi --lib --target "$target"
        done
        rm -rf "$root/target/mobile/ios" "$root/target/mobile/headers"
        bash scripts/mobile/package-ios.sh
        (
            cd target/mobile/ios
            xcodebuild test -scheme TheMatrixEngine \
                -destination "platform=iOS Simulator,id=$IOS_SIMULATOR_UDID" \
                -parallel-testing-enabled NO
        )
        tar -czf "$dist/TheMatrixEngine-iOS.tar.gz" -C target/mobile/ios \
            Package.swift Sources Tests TheMatrixEngineFFI.xcframework
        ;;
esac
printf 'Local %s SDK validation passed: %s\n' "$platform" "$dist"
