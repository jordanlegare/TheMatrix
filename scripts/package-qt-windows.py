#!/usr/bin/env python3
"""Stage Qt Quick Windows runtime and validate the PE dependency closure.

Run only on the cross-build host; do not execute Windows binaries on Linux.
Qt plugins and QML modules are kept in their standard relative directories.
"""
import argparse
from collections import deque
from pathlib import Path
import re
import shutil
import subprocess

# Windows 10/11 system imports are provided by the OS, not redistributed.
SYSTEM = set("""
advapi32 bcrypt bcryptprimitives cabinet cfgmgr32 clbcatq comctl32 comdlg32
crypt32 cryptbase cryptnet cryptsp cryptui d3d9 d3d11 d3d12 d3dcompiler_47
dcomp dhcpcsvc dhcpcsvc6 dnsapi dwrite dwmapi dxcore dxgi fwpuclnt gdi32
gdi32full hid imm32 iphlpapi kernel32 kernelbase mf mfplat mfreadwrite mfuuid
mpr msacm32 msvcrt msvcp_win mswsock ncrypt netapi32 normaliz ntdll ole32
oleaut32 opengl32 pdh powrprof propsys psapi rasapi32 rpcrt4 secur32 setupapi
shcore shell32 shlwapi sspicli ucrtbase user32 userenv usp10 uxtheme version
winhttp wininet winmm winspool wintrust wldap32 ws2_32 wtsapi32 dbghelp
imagehlp avrt dsound dinput8 windowscodecs wlanapi winusb win32u
msimg32 ntmarta urlmon shfolder oleacc activeds winsta winbio sxs msasn1
mscms credui msi msctf d2d1 netutils winrnr nsi cldapi
""".split())


def os_library(name):
    return name.removesuffix(".dll") in SYSTEM or name.startswith(("api-ms-win-", "ext-ms-win-"))


def verify_standalone(exe, objdump):
    if not exe.is_file():
        raise SystemExit(f"Missing executable: {exe}")
    header = subprocess.check_output([objdump, "-f", str(exe)], text=True)
    if "pei-x86-64" not in header:
        raise SystemExit(f"Not a Windows x86-64 PE image: {exe}")
    data = subprocess.check_output([objdump, "-p", str(exe)], text=True)
    imports = set(re.findall(r"DLL Name:\s*(\S+)", data, flags=re.I))
    if not imports:
        raise SystemExit("No PE import table found; cannot verify Windows runtime dependencies")
    extra = sorted(dll for dll in imports if not os_library(dll.lower()))
    if extra:
        raise SystemExit("Standalone executable imports non-system DLLs: " + ", ".join(extra))
    print("PASS Windows standalone PE imports only system DLLs: " + ", ".join(sorted(imports)))


def package(args):
    root, qt, sysroot = args.package, args.qt, args.sysroot
    exe = root / "TheMatrix-Qt.exe"
    engine = root / "thematrix_ffi.dll"
    assert exe.is_file() and engine.is_file(), "Missing application or Rust DLL"
    shutil.copytree(qt / "qml", root / "qml", ignore=shutil.ignore_patterns(
        "*.a", "*.lib", "*.pdb", "*.prl", "*.cmake", "*.debug", "*.exe", "*.so"
    ))
    for category in ("imageformats", "iconengines", "styles", "tls"):
        source = qt / "plugins" / category
        if source.is_dir():
            shutil.copytree(source, root / "plugins" / category,
                            ignore=shutil.ignore_patterns("*.a", "*.lib", "*.pdb", "*.prl"))
    platform = root / "plugins" / "platforms"
    platform.mkdir(parents=True)
    shutil.copy2(qt / "plugins" / "platforms" / "qwindows.dll", platform)
    (root / "qt.conf").write_text("[Paths]\nPrefix=.\nPlugins=plugins\nQmlImports=qml\n")
    candidates = {}
    for folder in (qt / "bin", sysroot / "bin", sysroot / "lib", qt / "lib"):
        if folder.is_dir():
            for dll in sorted(folder.glob("*.dll")):
                candidates.setdefault(dll.name.lower(), dll)
    # Runtime-loaded OpenGL/software renderer libraries do not necessarily
    # appear in the import table.
    for name in ("opengl32sw.dll", "libegl.dll", "libglesv2.dll"):
        if name in candidates:
            shutil.copy2(candidates[name], root / candidates[name].name)

    # All PE images, including loadable QML plugins, must be x86-64 and have
    # their non-system imports alongside the executable. Never silently skip
    # an unresolved library or copy a Linux binary into the package.
    pending = deque([exe, *root.rglob("*.dll")])
    visited = set()
    available = {p.name.lower() for p in root.glob("*.dll")}
    while pending:
        binary = pending.popleft()
        if binary in visited:
            continue
        visited.add(binary)
        header = subprocess.check_output([args.objdump, "-f", str(binary)], text=True)
        if "pei-x86-64" not in header:
            raise SystemExit(f"Not a Windows x86-64 PE image: {binary}")
        data = subprocess.check_output([args.objdump, "-p", str(binary)], text=True)
        for dependency in re.findall(r"DLL Name:\s*(\S+)", data, flags=re.I):
            name = dependency.lower()
            if name in available or os_library(name):
                continue
            source = candidates.get(name)
            if source is None:
                resolved = subprocess.check_output(
                    [args.compiler, f"-print-file-name={dependency}"], text=True).strip()
                path = Path(resolved)
                if path.is_absolute() and path.is_file():
                    source = path
            if source is None:
                raise SystemExit(f"Unresolved DLL {dependency} imported by {binary.relative_to(root)}")
            destination = root / source.name
            shutil.copy2(source, destination)
            available.add(name)
            pending.append(destination)
    print(f"PASS Windows PE architecture and transitive DLL closure: {len(visited)} images")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    for option in ("package", "qt", "sysroot", "standalone"):
        parser.add_argument(f"--{option}", type=Path)
    parser.add_argument("--objdump", required=True)
    parser.add_argument("--compiler")
    args = parser.parse_args()
    if args.standalone:
        if any((args.package, args.qt, args.sysroot, args.compiler)):
            parser.error("--standalone accepts only --objdump")
        verify_standalone(args.standalone, args.objdump)
    else:
        if not all((args.package, args.qt, args.sysroot, args.compiler)):
            parser.error("shared packaging requires --package, --qt, --sysroot and --compiler")
        package(args)
