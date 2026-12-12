#!/usr/bin/env bash
# Run from any directory with the required local platform SDK installed.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
root=$(pwd)
export CARGO_TARGET_DIR="$root/target"
platform=${1:-}
mode=${2:-}
case "$platform:$mode" in
    android:|android:--apk-only|android:--with-app|ios:) ;;
    *) echo "Usage: bash scripts/mobile/validate-local.sh android [--apk-only|--with-app] or ios" >&2; exit 2 ;;
esac
trap 'echo "Build failed at validate-local.sh line $LINENO: $BASH_COMMAND" >&2' ERR
case "$platform" in
    android)
        [[ "$(uname -s)" == Linux && "$(uname -m)" == x86_64 ]] || {
            echo "Android validation currently requires a Linux x86_64 developer host." >&2; exit 2;
        }
        : "${ANDROID_HOME:?Set ANDROID_HOME to the local Android SDK}"
        export PATH="$ANDROID_HOME/platform-tools:$PATH"
        command -v gradle >/dev/null || {
            echo "Gradle missing from build PATH. Load the saved android-env.sh or set GRADLE_HOME." >&2
            exit 1
        }
        gradle --version | grep -Fx 'Gradle 8.10.2'
        if [[ $mode != --apk-only ]]; then
            adb get-state | grep -Fx device
            [[ "$(adb shell getprop ro.kernel.qemu | tr -d '\r')" == 1 ]] || {
                echo "Start an Android emulator and select it with ANDROID_SERIAL if needed." >&2; exit 2;
            }
            [[ "$(adb shell getprop ro.product.cpu.abi | tr -d '\r')" == x86_64 ]] || {
                echo "Use an x86_64 Android emulator." >&2; exit 2;
            }
        fi
        host_lib=libthematrix_ffi.so
        ;;
    ios)
        [[ "$(uname -s)" == Darwin && "$(uname -m)" == arm64 ]] || {
            echo "iOS validation requires an Apple-silicon Mac with Xcode." >&2; exit 2;
        }
        : "${IOS_SIMULATOR_UDID:?Select a local iOS simulator with xcrun simctl list devices available}"
        xcodebuild -version | grep -Fx "Xcode 16.4"
        xcrun simctl list devices available | grep -F "$IOS_SIMULATOR_UDID"
        host_lib=libthematrix_ffi.dylib
        export IPHONEOS_DEPLOYMENT_TARGET=15.0
        ;;
    *)
        echo "Usage: bash scripts/mobile/validate-local.sh android|ios" >&2; exit 2 ;;
esac

git rev-parse HEAD
rustc --version
command -v python3 >/dev/null
cargo build --locked -p thematrix-ffi --lib
mkdir -p target/mobile
stage=$(mktemp -d "$root/target/mobile/bindings.XXXXXX")
trap 'rm -rf "$stage"' EXIT
for language in kotlin swift; do
    cargo run --locked -p thematrix-ffi --features bindgen --bin thematrix-bindgen -- \
        generate --no-format --language "$language" --out-dir "$stage/$language" "target/debug/$host_lib"
done
# UniFFI emits Kotlin sources inside the configured package hierarchy.
test -n "$(find "$stage/kotlin/org/thematrix/engine" -name '*.kt' -print -quit)"
test -n "$(find "$stage/swift" -name '*.swift' -print -quit)"
test -n "$(find "$stage/swift" -name '*.h' -print -quit)"
test -n "$(find "$stage/swift" -name '*.modulemap' -print -quit)"
# These are generated build outputs only; never touch engine data directories.
rm -rf "$root/target/mobile/bindings"
mkdir -p target/mobile/bindings
cp -R "$stage/kotlin" "$stage/swift" target/mobile/bindings/

# A fresh output directory is populated only after all checks pass.
if [[ $mode != --apk-only ]]; then
    dist=$(mktemp -d "$root/target/mobile/validated-$platform.XXXXXX")
fi
case "$platform" in
    android)
        rustup target add aarch64-linux-android x86_64-linux-android
        rm -rf "$root/target/mobile/jniLibs"
        bash scripts/mobile/build-android.sh aarch64-linux-android
        bash scripts/mobile/build-android.sh x86_64-linux-android
        if [[ -n $mode ]]; then
            (
                cd "$root/apps/android"
                printf 'Building Android app in %s\n+ gradle :assembleDebug --console=plain\n' "$PWD"
                gradle :assembleDebug --console=plain
            )
            apks=("$root"/apps/android/build/outputs/apk/debug/*.apk)
            [[ ${#apks[@]} == 1 && -s ${apks[0]} ]] || {
                echo "Gradle returned without one nonempty debug APK under apps/android/build/outputs/apk/debug/" >&2
                exit 1
            }
            echo "Assembled APK: ${apks[0]}"
            if [[ $mode == --apk-only ]]; then exit 0; fi
        fi
        echo "Packaging standalone SDK (:assembleRelease produces an AAR)"
        gradle -p sdk/android :assembleRelease
        set -- "$root"/sdk/android/build/outputs/aar/*-release.aar
        [[ $# -eq 1 && -s "$1" ]] || { echo "Expected one release AAR" >&2; exit 1; }
        archive=$1
        unzip -Z1 "$archive" > "$stage/aar-entries"
        grep -Fx 'jni/arm64-v8a/libthematrix_ffi.so' "$stage/aar-entries"
        grep -Fx 'jni/x86_64/libthematrix_ffi.so' "$stage/aar-entries"
        for abi in arm64-v8a x86_64; do
            unzip -p "$archive" "jni/$abi/libthematrix_ffi.so" > "$stage/$abi.so"
            nm="$ANDROID_HOME/ndk/28.2.13676358/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-nm"
            "$nm" -D --defined-only --extern-only "$stage/$abi.so" > "$stage/$abi.nm"
            python3 scripts/mobile/check-exports.py "$stage/swift/TheMatrixEngineFFI.h" "$stage/$abi.nm"
            if [[ -f "target/mobile/jniLibs/$abi/libc++_shared.so" ]]; then
                grep -Fx "jni/$abi/libc++_shared.so" "$stage/aar-entries"
            fi
        done
        unzip -p "$archive" classes.jar > "$stage/engine-classes.jar"
        jar tf "$stage/engine-classes.jar" > "$stage/engine-classes"
        grep -Fx 'org/thematrix/engine/Engine.class' "$stage/engine-classes"
        gradle -p sdk/android connectedDebugAndroidTest
        gradle -p sdk/android/consumer "-PengineAar=$archive" :connectedDebugAndroidTest
        cp "$archive" "$dist/"
        (cd "$dist" && sha256sum ./*.aar > SHA256SUMS)
        ;;
    ios)
        rustup target add aarch64-apple-ios aarch64-apple-ios-sim
        for target in aarch64-apple-ios aarch64-apple-ios-sim; do
            python3 scripts/check-engine-dependencies.py --sdk-target "$target"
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
        (cd "$dist" && shasum -a 256 TheMatrixEngine-iOS.tar.gz > SHA256SUMS)
        ;;
esac
printf 'Local %s SDK validation passed: %s\n' "$platform" "$dist"
