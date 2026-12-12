#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
bash scripts/mobile/validate-local.sh android
gradle -p apps/android :testDebugUnitTest :assembleDebug :connectedDebugAndroidTest
apk=$(find apps/android/build/outputs/apk/debug -name '*.apk' -print -quit)
test -n "$apk"
entries=$(unzip -Z1 "$apk")
for abi in arm64-v8a x86_64; do
    for lib in libthematrix_ffi.so libjnidispatch.so; do
        grep -Fx "lib/$abi/$lib" <<< "$entries"
    done
done
sha256sum "$apk"
