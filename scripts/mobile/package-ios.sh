#!/usr/bin/env bash
set -euo pipefail
root=$(pwd)
bindings="$root/target/mobile/bindings/swift"
package="$root/target/mobile/ios"
headers="$root/target/mobile/headers"
mkdir -p "$package/Sources/TheMatrixEngine" "$headers"
cp sdk/ios/Package.swift "$package/"
cp -R sdk/ios/Tests "$package/"
cp "$bindings"/*.swift "$package/Sources/TheMatrixEngine/"
cp "$bindings"/*.h "$headers/"
cp "$bindings"/*.modulemap "$headers/module.modulemap"
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
    lib="$root/target/$target/release/libthematrix_ffi.a"
    # lipo consumes architecture arguments after -verify_arch; put the archive first.
    xcrun lipo "$lib" -verify_arch arm64
    xcrun nm -gU "$lib" > "$root/target/mobile/$target-symbols.txt"
    grep 'uniffi_thematrix_ffi_fn_func_engine_api_version' "$root/target/mobile/$target-symbols.txt"
done
xcodebuild -create-xcframework \
    -library "$root/target/aarch64-apple-ios/release/libthematrix_ffi.a" -headers "$headers" \
    -library "$root/target/aarch64-apple-ios-sim/release/libthematrix_ffi.a" -headers "$headers" \
    -output "$package/TheMatrixEngineFFI.xcframework"
