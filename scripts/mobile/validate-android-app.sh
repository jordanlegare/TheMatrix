#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
bash scripts/mobile/validate-local.sh android
gradle -p apps/android :testDebugUnitTest :assembleDebug :connectedDebugAndroidTest
apks=(apps/android/build/outputs/apk/debug/*.apk)
[[ ${#apks[@]} == 1 && -s ${apks[0]} ]] || { echo "Expected exactly one debug APK." >&2; exit 1; }
apk=${apks[0]}
entries=$(unzip -Z1 "$apk")
for abi in arm64-v8a x86_64; do
    for lib in libthematrix_ffi.so libjnidispatch.so; do
        grep -Fx "lib/$abi/$lib" <<< "$entries"
    done
done
sha256sum "$apk"
if [[ ${1:-} == --export-apk ]]; then
    dest="$HOME/Downloads/TheMatrix/APK"
    mkdir -p "$dest"
    staged=$(mktemp "$dest/.TheMatrix-debug.XXXXXXXX")
    trap 'rm -f -- "$staged"' EXIT
    cp -- "$apk" "$staged"
    cmp -- "$apk" "$staged"
    mv -fT -- "$staged" "$dest/TheMatrix-debug.apk"
    echo "Verified APK: $dest/TheMatrix-debug.apk"
fi
