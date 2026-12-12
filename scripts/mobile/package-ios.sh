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
    python3 scripts/mobile/check-exports.py "$headers/TheMatrixEngineFFI.h" "$root/target/mobile/$target-symbols.txt"
done
xcodebuild -create-xcframework \
    -library "$root/target/aarch64-apple-ios/release/libthematrix_ffi.a" -headers "$headers" \
    -library "$root/target/aarch64-apple-ios-sim/release/libthematrix_ffi.a" -headers "$headers" \
    -output "$package/TheMatrixEngineFFI.xcframework"

# arm64 alone cannot distinguish a device archive from an arm64 simulator build.
python3 - "$package/TheMatrixEngineFFI.xcframework" <<'PYTHON'
import pathlib
import plistlib
import sys

root = pathlib.Path(sys.argv[1])
libraries = plistlib.loads((root / "Info.plist").read_bytes())["AvailableLibraries"]
variants = set()
for item in libraries:
    folder = root / item["LibraryIdentifier"]
    if item["SupportedPlatform"] != "ios" or item["SupportedArchitectures"] != ["arm64"]:
        sys.exit("Unexpected XCFramework target")
    variants.add(item.get("SupportedPlatformVariant", "device"))
    headers = folder / item["HeadersPath"]
    for path in (folder / item["LibraryPath"], headers / "module.modulemap",
                 headers / "TheMatrixEngineFFI.h"):
        if not path.is_file() or not path.stat().st_size:
            sys.exit(f"Missing XCFramework component: {path.name}")
if len(libraries) != 2 or variants != {"device", "simulator"}:
    sys.exit("Expected separate iOS device and simulator libraries")
PYTHON
