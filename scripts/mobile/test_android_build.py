"""Offline launcher checks. No SDK, Git checkout updates or real device access."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
import zipfile


class AndroidBuild(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="apk test ")
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.mobile = self.root / "scripts/mobile"
        self.mobile.mkdir(parents=True)
        for script in ("build-android.sh", "validate-android-app.sh"):
            shutil.copy(Path(__file__).with_name(script), self.mobile)
        (self.mobile.parent / "prerequisite-install.sh").write_text('[[ $1 == --check || $1 == --check-apk ]]\n')
        (self.mobile / "validate-local.sh").write_text(
            '[[ $1 == android && $2 == --with-app && $ANDROID_SERIAL == emulator-5554 ]]\n')
        envfile = self.root / ".config/thematrix/android-env.sh"
        envfile.parent.mkdir(parents=True)
        envfile.write_text('export ANDROID_HOME="$HOME/sdk"\n')
        tools = self.root / "sdk/platform-tools"
        tools.mkdir(parents=True)
        for name, script in {
            "adb": r'''
echo "$*" >> "$HOME/log"
case "$*" in
    devices)
        echo 'List of devices attached'
        if [[ $MODE != start || -e $HOME/started ]]; then echo 'emulator-5554 device'; fi
        if [[ $MODE == phone ]]; then echo 'physical device'; fi ;;
    *'emu avd name') echo "$AVD"; echo OK ;;
    *ro.product.cpu.abi) echo x86_64 ;;
    *getprop*) echo 1 ;;
    *install*) cmp "$5" "$APK" ;;
    *'am start'*) exit 0 ;;
    *) exit 99 ;;
esac''',
            "gradle": 'echo "$*" >> "$HOME/log"; [[ $MODE != failed ]]',
            "emulator": r'''
if [[ $1 == -list-avds ]]; then echo "$AVD"; exit; fi
[[ $1 == -avd && $2 == "$AVD" ]] || exit 1
touch "$HOME/started"
sleep 6
''',
        }.items():
            path = tools / name
            path.write_text("#!/bin/bash\n" + script + "\n")
            path.chmod(0o755)
        self.apk = self.root / "apps/android/build/outputs/apk/debug/test app.apk"
        self.apk.parent.mkdir(parents=True)
        with zipfile.ZipFile(self.apk, "w") as apk:
            for abi in ("arm64-v8a", "x86_64"):
                for lib in ("libthematrix_ffi.so", "libjnidispatch.so"):
                    apk.writestr(f"lib/{abi}/{lib}", b"stub")
        self.output = self.root / "Downloads/TheMatrix/APK/TheMatrix-debug.apk"

    def launch(self, mode="", args=(), avd="thematrix-m3", success=True):
        result = subprocess.run(
            ["bash", str(self.mobile / "build-android.sh"), *args], cwd=self.root.parent,
            env=dict(HOME=str(self.root), PATH="/usr/bin:/bin", MODE=mode, APK=str(self.apk),
                     AVD=avd, TMPDIR=str(self.root)),
            capture_output=True, text=True, timeout=12)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result.stdout + result.stderr

    def test_apk_only_requires_real_assembly_step_in_app_directory(self):
        # Keep the actual orchestration scripts. Simulate tools, never Gradle output
        # in the app directory until the precise assembly task is executed.
        shutil.copy(Path(__file__).with_name("validate-local.sh"), self.mobile)
        (self.mobile.parent / "check-engine-dependencies.py").touch()
        (self.mobile / "check-exports.py").touch()
        template = self.root / "template.zip"
        self.apk.rename(template)
        shutil.rmtree(self.root / "apps/android/build")
        tools = self.root / "sdk/platform-tools"
        for name, script in {
            "git": "echo head", "rustc": "echo rust", "rustup": "exit 0",
            "llvm-readelf": "echo AArch64 X86-64", "llvm-nm": "exit 0",
            "cargo": r'''
if [[ $1 == run ]]; then
    while [[ $1 != --out-dir ]]; do shift; done
    mkdir -p "$2/org/thematrix/engine"
    touch "$2/org/thematrix/engine/Engine.kt" "$2"/Engine.{swift,h,modulemap}
elif [[ $* == *--target* ]]; then
    dir="target/${!#}/release"
    mkdir -p "$dir"
    echo lib > "$dir/libthematrix_ffi.so"
fi''',
            "gradle": r'''
echo "$PWD $*" >> "$HOME/log"
if [[ $1 == --version ]]; then echo 'Gradle 8.10.2'; exit; fi
[[ $PWD == "$HOME/apps/android" && $1 == :assembleDebug ]] || exit 91
for abi in arm64-v8a x86_64; do
    test -s "$HOME/target/mobile/jniLibs/$abi/libthematrix_ffi.so" || exit 92
done
if [[ $MODE == no_output ]]; then exit 0; fi
mkdir -p "$(dirname "$APK")"
cp "$HOME/template.zip" "$APK"
''',
        }.items():
            path = tools / name
            path.write_text("#!/bin/bash\nset -eu\n" + script + "\n")
            path.chmod(0o755)
        args = ("--apk-only",)
        report = self.launch("no_output", args, success=False)
        self.assertIn("Gradle returned without", report)
        self.assertFalse(self.output.exists())
        report = self.launch(args=args)
        self.assertIn("Assembled APK:", report)
        self.assertEqual(self.output.read_bytes(), template.read_bytes())
        log = (self.root / "log").read_text()
        self.assertIn("apps/android :assembleDebug", log)
        self.assertNotIn("devices", log)
        self.assertNotIn("connectedDebugAndroidTest", log)

    def test_native_targets_bypass_app_launcher(self):
        probe = self.root / "scripts/check-engine-dependencies.py"
        probe.write_text("import sys, pathlib\npathlib.Path('args').write_text(' '.join(sys.argv[1:]))\nsys.exit(9)\n")
        for target in ("aarch64-linux-android", "x86_64-linux-android"):
            result = subprocess.run(["bash", str(self.mobile / "build-android.sh"), target],
                                    env=dict(ANDROID_HOME=str(self.root), PATH="/usr/bin:/bin"))
            self.assertEqual(result.returncode, 9)
            self.assertEqual((self.root / "args").read_text(), "--sdk-target " + target)

    def test_export_and_launch(self):
        self.launch()
        self.assertEqual(self.apk.read_bytes(), self.output.read_bytes())
        log = (self.root / "log").read_text()
        self.assertIn(":connectedDebugAndroidTest", log)
        self.assertIn("install -r", log)
        self.assertIn("am start -W -n org.thematrix.app/.MainActivity", log)

    def test_start_named_avd(self):
        self.launch("start", ("--avd", "mytest"), "mytest")
        self.assertTrue((self.root / "started").exists())

    def test_refuse_phone_and_unexpected_emulator(self):
        self.launch("phone", success=False)
        self.launch(avd="personal", success=False)
        self.assertNotIn(":assembleDebug", (self.root / "log").read_text())

    def test_preserve_previous_build_on_failure(self):
        self.output.parent.mkdir(parents=True)
        self.output.write_bytes(b"old")
        self.launch("failed", success=False)
        extra = self.apk.with_name("extra.apk")
        shutil.copy(self.apk, extra)
        self.launch(success=False)
        extra.unlink()
        self.apk.write_bytes(b"corrupt")
        self.launch(success=False)
        self.assertEqual(self.output.read_bytes(), b"old")
        self.assertNotIn("install -r", (self.root / "log").read_text())


if __name__ == "__main__":
    unittest.main()
