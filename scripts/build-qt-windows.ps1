# Native Windows x64 build. Run in a Visual Studio x64 developer shell with
# precompiled Qt 6 MSVC, Rust MSVC, CMake/Ninja and Inno Setup 6 on PATH.
param([string]$QtRoot = $env:QT_ROOT_DIR)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
function Invoke-Checked {
    param([string]$Command, [string[]]$Arguments)
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Command failed ($LASTEXITCODE)" }
}
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
if (-not $QtRoot) { throw 'Set QT_ROOT_DIR to the precompiled Qt MSVC SDK' }
$qt = (Resolve-Path $QtRoot).Path
$deploy = Join-Path $qt 'bin/windeployqt.exe'
foreach ($tool in @('cargo','cmake','ninja','lib.exe','dumpbin.exe','perl')) {
    Get-Command $tool -ErrorAction Stop | Out-Null
}
if (-not (Test-Path $deploy)) { throw 'windeployqt.exe is missing' }
$version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "([^"]+)"').Groups[1].Value
if ($version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$') { throw 'Invalid package version' }
$env:CARGO_TARGET_DIR = Join-Path $root 'target'
$env:CARGO_BUILD_JOBS = '2'
$target = 'x86_64-pc-windows-msvc'
Invoke-Checked 'cargo' @('rustc','--locked','--profile','release-windows','-p','thematrix-ffi','--lib','--target',$target,'--crate-type','cdylib')
$engine = Join-Path $env:CARGO_TARGET_DIR "$target/release-windows/thematrix_ffi.dll"
if (-not (Test-Path $engine)) { throw "Missing Rust SDK DLL: $engine" }
$build = Join-Path $root 'target/desktop-qt-windows'
New-Item -ItemType Directory -Force $build | Out-Null
$symbols = [regex]::Matches((Get-Content sdk/c/include/thematrix.h -Raw), '\b(tm_\w+)\s*\(') |
    ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique
if (-not $symbols) { throw 'No C SDK exports' }
# Preserve the raw PE export table for CI diagnostics, but never infer the
# availability of an exported function from dumpbin's formatted text.
# MSVC may append aliases, forwarders or other annotations after a name.
$exports = (& dumpbin.exe /exports $engine | Out-String)
$dumpExit = $LASTEXITCODE
$exports | Set-Content -Encoding utf8 (Join-Path $build 'sdk-exports.log')
if ($dumpExit -ne 0) { throw "Cannot inspect Rust DLL exports ($dumpExit)" }
# Verify the exact DLL and every header declaration using the same Windows
# loader/export lookup that native consumers use. Also execute the three
# side-effect-free version functions before generating the import library.
if (-not ('TheMatrix.WindowsSdkProbe' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;

namespace TheMatrix {
    public static class WindowsSdkProbe {
        [UnmanagedFunctionPointer(CallingConvention.Cdecl)]
        private delegate uint VersionFn();

        public static void Verify(string path, string[] symbols) {
            IntPtr library = NativeLibrary.Load(path);
            try {
                foreach (string name in symbols) {
                    if (!NativeLibrary.TryGetExport(library, name, out IntPtr address)
                        || address == IntPtr.Zero) {
                        throw new EntryPointNotFoundException("Missing Rust C ABI export: " + name);
                    }
                }
                CheckVersion(library, "tm_c_sdk_version", 1);
                CheckVersion(library, "tm_engine_api_version", 2);
                CheckVersion(library, "tm_network_api_version", 1);
            } finally {
                NativeLibrary.Free(library);
            }
        }

        private static void CheckVersion(IntPtr library, string name, uint expected) {
            var function = Marshal.GetDelegateForFunctionPointer<VersionFn>(
                NativeLibrary.GetExport(library, name));
            uint actual = function();
            if (actual != expected)
                throw new InvalidOperationException(name + " returned " + actual
                    + "; expected " + expected);
        }
    }
}
'@
}
try {
    [TheMatrix.WindowsSdkProbe]::Verify($engine, [string[]]$symbols)
} catch {
    Write-Host $exports
    throw
}
Write-Host "PASS native Rust DLL: $(@($symbols).Count) exact C ABI exports and all three API versions"
$def = Join-Path $build 'thematrix_ffi.def'
$implib = Join-Path $build 'thematrix_ffi.lib'
@('LIBRARY thematrix_ffi.dll','EXPORTS') + @($symbols) | Set-Content -Encoding ascii $def
Invoke-Checked 'lib.exe' @("/DEF:$def",'/MACHINE:X64',"/OUT:$implib")
Invoke-Checked 'cmake' @('-S','apps/desktop-qt','-B',$build,'-G','Ninja','-DCMAKE_BUILD_TYPE=Release',
    "-DCMAKE_PREFIX_PATH=$qt","-DTHEMATRIX_LIBRARY=$engine","-DTHEMATRIX_IMPORT_LIBRARY=$implib")
Invoke-Checked 'cmake' @('--build',$build,'--parallel','2')
$stage = Join-Path $root 'target/qt-windows-deploy'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
Invoke-Checked 'cmake' @('--install',$build,'--prefix',$stage)
$exe = Join-Path $stage 'thematrix-qt.exe'
if (-not (Test-Path $exe)) { throw 'Missing desktop executable' }
# Deploy only modules discovered from the actual QML source and binary.
# Keep rendering fallbacks and compiler runtime for a clean Windows install.
Invoke-Checked $deploy @('--release','--qmldir',(Join-Path $root 'apps/desktop-qt'),'--no-translations','--compiler-runtime',$exe)
@('[Paths]','Prefix=.','Plugins=.','QmlImports=qml') | Set-Content -Encoding ascii (Join-Path $stage 'qt.conf')
$offscreen = Join-Path $qt 'plugins/platforms/qoffscreen.dll'
if (-not (Test-Path $offscreen)) { throw 'Missing Qt offscreen smoke plugin' }
Copy-Item $offscreen (Join-Path $stage 'platforms/qoffscreen.dll') -Force
# windeployqt may ship the redistributable installer rather than app-local
# CRT DLLs. Copy the matching licensed x64 release CRT from Visual Studio
# so a clean Windows account needs no administrative redistributable setup.
if (-not $env:VCToolsRedistDir) { throw 'Visual Studio x64 redistributable directory unavailable' }
$crt = Get-ChildItem (Join-Path $env:VCToolsRedistDir 'x64') -Directory -Filter 'Microsoft.VC*.CRT' | Select-Object -First 1
if (-not $crt) { throw 'MSVC x64 CRT files not found' }
Copy-Item (Join-Path $crt.FullName '*.dll') $stage -Force
foreach ($name in @('vc_redist.x64.exe','vcredist_x64.exe')) {
    $redist = Join-Path $stage $name
    if (Test-Path $redist) { Remove-Item $redist -Force }
}
foreach ($name in @('vcruntime140.dll','vcruntime140_1.dll','msvcp140.dll')) {
    if (-not (Test-Path (Join-Path $stage $name))) { throw "Missing app-local MSVC runtime: $name" }
}
foreach ($file in @('Qt6Core.dll','Qt6Qml.dll','Qt6Quick.dll','thematrix_ffi.dll','platforms/qwindows.dll')) {
    if (-not (Test-Path (Join-Path $stage $file))) { throw "Incomplete deployment: $file" }
}
# Both the staged and installed tests must use the same deterministic
# offscreen environment. Qt's Windows offscreen plugin uses FreeType, not
# the normal Windows font database, and Qt does not ship lib/fonts.
# Use Windows' existing system fonts without copying or redistributing them.
function Invoke-QtSmoke {
    param([string]$Directory, [string]$LogPrefix)
    $application = Join-Path $Directory 'thematrix-qt.exe'
    $fontDir = Join-Path $env:SystemRoot 'Fonts'
    if (-not (Test-Path $fontDir -PathType Container) -or
        -not (Get-ChildItem $fontDir -Filter '*.ttf' -File | Select-Object -First 1)) {
        throw "Windows offscreen test requires installed TrueType fonts: $fontDir"
    }
    # Qt 6.8's offscreen backend otherwise advertises an 800x800 display.
    # Leave the application's tested window sizes and assertions unchanged.
    # QPA splits platform options on ':', so an absolute Windows drive path
    # would corrupt configfile=. Resolve a unique relative filename from
    # the process working directory and delete it before packaging.
    $configName = ".thematrix-smoke-$([guid]::NewGuid()).json"
    $config = Join-Path $Directory $configName
    @{
        screens = @(@{
            name = 'TheMatrix smoke display'; x = 0; y = 0
            width = 2560; height = 1440; logicalDpi = 96; logicalBaseDpi = 96; dpr = 1.0
        })
    } | ConvertTo-Json -Depth 4 | Set-Content -Encoding utf8 $config
    $stdout = Join-Path $build "$LogPrefix.stdout.log"
    $stderr = Join-Path $build "$LogPrefix.stderr.log"
    $names = @('PATH','QT_QPA_PLATFORM','QT_QUICK_BACKEND','QT_QPA_FONTDIR',
        'QT_FORCE_STDERR_LOGGING','QT_PLUGIN_PATH','QT_QPA_PLATFORM_PLUGIN_PATH',
        'QML2_IMPORT_PATH','QML_IMPORT_PATH','QT_SCALE_FACTOR','QT_SCREEN_SCALE_FACTORS',
        'QT_FONT_DPI','QT_LOGGING_RULES')
    $saved = @{}
    foreach ($name in $names) {
        $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
    }
    try {
        # No SDK or build-tree plugin paths; this is an installed-image test.
        $env:PATH = "$Directory;$env:SystemRoot\System32;$env:SystemRoot"
        $env:QT_QPA_PLATFORM = "offscreen:configfile=$configName"
        $env:QT_QUICK_BACKEND = 'software'
        $env:QT_QPA_FONTDIR = $fontDir
        $env:QT_FORCE_STDERR_LOGGING = '1'
        foreach ($name in @('QT_PLUGIN_PATH','QT_QPA_PLATFORM_PLUGIN_PATH','QML2_IMPORT_PATH',
            'QML_IMPORT_PATH','QT_SCALE_FACTOR','QT_SCREEN_SCALE_FACTORS','QT_FONT_DPI','QT_LOGGING_RULES')) {
            Remove-Item "Env:$name" -ErrorAction SilentlyContinue
        }
        Write-Host "Running $LogPrefix GUI smoke with Windows system fonts: $fontDir"
        $process = Start-Process -FilePath $application -ArgumentList '--smoke-ui' -WorkingDirectory $Directory -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        $timedOut = -not $process.WaitForExit(60000)
        if ($timedOut) { $process.Kill() }
        $process.WaitForExit()
        # Always emit captured output, including after a timeout. Qt normally
        # sends GUI-subsystem diagnostics to OutputDebugString on Windows.
        foreach ($log in @($stdout,$stderr)) {
            Write-Host "--- $log ---"
            if (Test-Path $log) { Get-Content $log }
        }
        if ($timedOut) { throw "$LogPrefix Windows GUI smoke timed out" }
        if ($process.ExitCode -ne 0) { throw "$LogPrefix Windows GUI smoke failed ($($process.ExitCode))" }
        $diagnostics = (Get-Content $stdout,$stderr -Raw | Out-String)
        if ($diagnostics -notmatch 'PASS Windows executable and Qt panda icons' -or
            $diagnostics -notmatch 'PASS Qt desktop GUI smoke') {
            throw "$LogPrefix Windows smoke did not report its required completion markers"
        }
    } finally {
        foreach ($name in $names) {
            [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process')
        }
        Remove-Item -LiteralPath $config -Force -ErrorAction SilentlyContinue
    }
}
Invoke-QtSmoke -Directory $stage -LogPrefix 'smoke'
Copy-Item LICENSE (Join-Path $stage 'LICENSE-TheMatrix.txt')
Copy-Item docs/desktop-qt.md (Join-Path $stage 'README.md')
$notice = @"
TheMatrix uses dynamically linked Qt 6 (LGPLv3/GPL/commercial licensing).
Qt source: https://download.qt.io/archive/qt/6.8/6.8.3/submodules/
Qt license information: https://www.qt.io/licensing/
Qt LGPL obligations: https://www.qt.io/development/open-source-lgpl-obligations
You may replace the dynamically linked Qt libraries with compatible modified versions.
TheMatrix source: https://github.com/jordanlegare/TheMatrix
"@
$notice | Set-Content -Encoding utf8 (Join-Path $stage 'THIRD-PARTY.txt')
# Install the applicable notices shipped in the Qt SDK; fail if the core
# license texts are absent rather than silently distributing without them.
$licenseDir = Join-Path $stage 'licenses'
New-Item -ItemType Directory -Force $licenseDir | Out-Null
$qtLicenses = Join-Path $qt 'LICENSES'
if (Test-Path $qtLicenses) { Copy-Item "$qtLicenses/*" $licenseDir -Recurse -Force }
# SDK installers may omit source license texts. Use the official Qt source
# repository at the exact SDK tag, never a moving branch.
foreach ($license in @('LGPL-3.0-only.txt','GPL-3.0-only.txt')) {
    $dest = Join-Path $licenseDir $license
    if (-not (Test-Path $dest)) {
        Invoke-WebRequest "https://raw.githubusercontent.com/qt/qtbase/v6.8.3/LICENSES/$license" -OutFile $dest
    }
}
$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$iscc = Join-Path "${env:ProgramFiles(x86)}" 'Inno Setup 6/ISCC.exe'
if (-not (Test-Path $iscc)) { $iscc = (Get-Command ISCC.exe -ErrorAction Stop).Source }
Invoke-Checked $iscc @("/DAppVersion=$version","/DSourceDir=$stage","/O$dist",(Join-Path $root 'apps/desktop-qt/windows-installer.iss'))
$installer = Join-Path $dist "thematrix-qt-$version-windows-x86_64-setup.exe"
if (-not (Test-Path $installer)) { throw 'Missing Windows installer' }
$hash = (Get-FileHash -Algorithm SHA256 $installer).Hash.ToLowerInvariant()
"$hash  $([IO.Path]::GetFileName($installer))" | Set-Content -Encoding ascii "$installer.sha256"
# Test the installer as well as the staged app. Use a unique disposable
# destination; never remove the user's real profile or installation.
if ($env:GITHUB_ACTIONS -eq 'true') {
    $installed = Join-Path $env:RUNNER_TEMP "TheMatrix-Qt-install-$([guid]::NewGuid())"
    $p = Start-Process -FilePath $installer -ArgumentList @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART',"/DIR=`"$installed`"") -Wait -PassThru
    if ($p.ExitCode -ne 0 -or -not (Test-Path (Join-Path $installed 'thematrix-qt.exe'))) {
        throw "Windows installer smoke failed ($($p.ExitCode))"
    }
    Invoke-QtSmoke -Directory $installed -LogPrefix 'installed'
    $uninstaller = Get-ChildItem $installed -Filter 'unins*.exe' | Select-Object -First 1
    if (-not $uninstaller) { throw 'Uninstaller not found' }
    $p = Start-Process $uninstaller.FullName -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART' -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "Uninstaller failed ($($p.ExitCode))" }
}
Write-Host "GUI EXE: $((Get-Item $exe).Length) bytes"
Write-Host "Rust DLL: $((Get-Item $engine).Length) bytes"
Write-Host "Compressed installer: $((Get-Item $installer).Length) bytes"
