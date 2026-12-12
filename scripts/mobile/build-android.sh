#!/usr/bin/env bash
set -euo pipefail
target=${1:?Rust Android target required}
case "$target" in
    aarch64-linux-android) abi=arm64-v8a; machine=AArch64 ;;
    x86_64-linux-android) abi=x86_64; machine=X86-64 ;;
    *) echo "Unsupported Android target: $target" >&2; exit 2 ;;
esac
export ANDROID_NDK_ROOT="${ANDROID_HOME:?}/ndk/28.2.13676358"
toolchain="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64"
export PATH="$toolchain/bin:$PATH"
key=${target//-/_}
export "CC_$key=$toolchain/bin/${target}26-clang"
export "CXX_$key=$toolchain/bin/${target}26-clang++"
export "AR_$key=$toolchain/bin/llvm-ar"
export "RANLIB_$key=$toolchain/bin/llvm-ranlib"
export "CARGO_TARGET_${key^^}_LINKER=$toolchain/bin/${target}26-clang"
python3 scripts/check-engine-dependencies.py --sdk-target "$target"
cargo build --release --locked -p thematrix-ffi --lib --target "$target"
lib="target/$target/release/libthematrix_ffi.so"
out="target/mobile/jniLibs/$abi"
mkdir -p "$out"
llvm-readelf --file-header "$lib" > "$out/../$abi-header.txt"
grep -i "$machine" "$out/../$abi-header.txt"
llvm-nm -D --defined-only --extern-only "$lib" > "$out/../$abi-symbols.txt"
python3 scripts/mobile/check-exports.py target/mobile/bindings/swift/TheMatrixEngineFFI.h "$out/../$abi-symbols.txt"
install -m 0644 "$lib" "$out/"
llvm-readelf -d "$lib" > "$out/../$abi-needed.txt"
if grep -q 'libc++_shared.so' "$out/../$abi-needed.txt"; then
    install -m 0644 "$toolchain/sysroot/usr/lib/$target/libc++_shared.so" "$out/"
fi
