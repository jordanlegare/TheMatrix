"""Offline launcher checks. No SDK, Git checkout updates or real device access."""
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
        for script in ("build-android.sh", "validate-android-app.sh", "sign-android-release.sh"):
            shutil.copy(Path(__file__).with_name(script), self.mobile)
        (self.mobile.parent / "prerequisite-install.sh").write_text('[[ $1 == --check-build ]]\n')
        (self.mobile / "validate-local.sh").write_text(
            '[[ $1 == android && ( $# == 1 || $2 == --build-only ) ]] || exit 1\n'
            'if [[ $# == 2 ]]; then printf "%s" "${GRADLE_HOME:?}" > "$HOME/gradle-home"; fi\n')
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
            "gradle": r'''
if [[ $1 == --version ]]; then echo Gradle 8.10.2; exit 0; fi
echo "$PWD $*" >> "$HOME/log"
[[ $PWD == "$HOME/apps/android" && $MODE != failed ]] || exit 1
case "$*" in
    ":assembleRelease --stacktrace --console=plain")
        if [[ $MODE == release-failed ]]; then
            echo "e: file:///LaunchAccess.kt:61:9 Platform declaration clash: setRequired(Z)V" >&2
            echo "FAILURE: Build failed with an exception." >&2
            exit 1
        fi
        cp "$HOME/fixture.apk" "$RELEASE_APK" ;;
    ":assembleDebug --stacktrace --console=plain")
        if [[ $MODE == package-* ]]; then
            echo "> Task :packageDebug FAILED" >&2
            if [[ $MODE == package-heap ]]; then echo "Caused by: java.lang.OutOfMemoryError: Java heap space" >&2; fi
            if [[ $MODE == package-full ]]; then echo "Caused by: No space left on device" >&2; fi
            exit 1
        fi
        cp "$HOME/fixture.apk" "$APK" ;;
    ":assembleDebug --stacktrace --console=plain --rerun-tasks --no-build-cache")
        if [[ $MODE != package-recover ]]; then
            echo "Caused by: persistent packaging error" >&2
            exit 1
        fi
        cp "$HOME/fixture.apk" "$APK" ;;
    ":testDebugUnitTest :connectedDebugAndroidTest") exit 0 ;;
    *) exit 1 ;;
esac
''',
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
        self.gradle_home = self.root / "custom gradle"
        self.gradle_bin = self.gradle_home / "bin/gradle"
        self.gradle_bin.parent.mkdir(parents=True)
        (tools / "gradle").rename(self.gradle_bin)
        self.gradle_link = tools / "gradle"
        self.gradle_link.symlink_to(self.gradle_bin)
        signing = self.root / "sdk/build-tools/35.0.0"
        signing.mkdir(parents=True)
        for directory, name, script in (
            (tools, "keytool", r'''
echo keytool >> "$HOME/sign-log"
while (($#)); do
    if [[ $1 == -keystore ]]; then shift; printf key > "$1"; fi
    shift
done
'''),
            (signing, "zipalign", r'''
if [[ $1 == -c ]]; then exit 0; fi
cp "${@: -2:1}" "${@: -1}"
'''),
            (signing, "apksigner", r'''
case "$1" in
    sign)
        [[ $MODE != signing-failed ]] || exit 1
        shift
        # Model PasswordRetriever: a repeated file specification consumes
        # the next line rather than reopening the file.
        declare -A consumed=()
        store_password_seen=0
        while (($#)); do
            case "$1" in
                --ks-pass|--key-pass)
                    option=$1
                    shift
                    [[ $1 == file:* ]] || exit 91
                    path=${1#file:}
                    line=$(( ${consumed["$path"]:-0} + 1 ))
                    consumed["$path"]=$line
                    if [[ $(awk 'END { print NR }' "$path") -lt $line ]]; then
                        echo 'Failed to read Key "thematrix" password: end of file reached' >&2
                        exit 92
                    fi
                    if [[ $option == --ks-pass ]]; then store_password_seen=1; fi ;;
                --out) shift; output=$1 ;;
                *) if [[ $# == 1 ]]; then
                       [[ $store_password_seen == 1 && -n ${output:-} ]] || exit 93
                       cp "$1" "$output"
                   fi ;;
            esac
            shift
        done ;;
    verify) echo 'Signer #1 certificate SHA-256 digest: fixture' ;;
    *) exit 1 ;;
esac
'''),
        ):
            tool = directory / name
            tool.write_text("#!/bin/bash\n" + script + "\n")
            tool.chmod(0o755)
        self.release_apk = self.root / "apps/android/build/outputs/apk/release/test-unsigned.apk"
        self.release_apk.parent.mkdir(parents=True)
        self.release_output = self.root / "Downloads/TheMatrix/TheMatrix-release.apk"
        self.apk = self.root / "apps/android/build/outputs/apk/debug/test app.apk"
        self.apk.parent.mkdir(parents=True)
        self.fixture = self.root / "fixture.apk"
        with zipfile.ZipFile(self.fixture, "w") as apk:
            for abi in ("arm64-v8a", "x86_64"):
                staged = self.root / "target/mobile/jniLibs" / abi
                staged.mkdir(parents=True)
                (staged / "libthematrix_ffi.so").write_bytes(b"stub")
                for lib in ("libthematrix_ffi.so", "libjnidispatch.so"):
                    apk.writestr(f"lib/{abi}/{lib}", b"stub")
        self.output = self.root / "Downloads/TheMatrix/APK/TheMatrix-debug.apk"

    def launch(self, mode="", args=(), avd="thematrix-m3", success=True):
        result = subprocess.run(
            ["bash", str(self.mobile / "build-android.sh"), *args], cwd=self.root.parent,
            env=dict(HOME=str(self.root), PATH="/usr/bin:/bin", MODE=mode, APK=str(self.apk),
                     AVD=avd, TMPDIR=str(self.root), RELEASE_APK=str(self.release_apk)),
            capture_output=True, text=True, timeout=12)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)
        return result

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
        self.assertIn(f"{self.root}/apps/android :assembleDebug --stacktrace --console=plain", log)
        self.assertNotIn(":connectedDebugAndroidTest", log)
        self.assertLess(log.index(":assembleRelease"), log.index(":assembleDebug"))
        self.assertLess(log.index(":assembleDebug"), log.index("install -r"))
        self.assertEqual(self.fixture.read_bytes(), self.release_output.read_bytes())
        self.assertIn("install -r", log)
        self.assertIn("am start -W -n org.thematrix.app/.MainActivity", log)

    def test_start_named_avd(self):
        self.launch("start", ("--avd", "mytest"), "mytest")
        self.assertTrue((self.root / "started").exists())

    def test_refuse_phone_and_unexpected_emulator(self):
        self.launch("phone", success=False)
        self.launch(avd="personal", success=False)
        self.assertTrue(self.output.is_file())
        self.assertNotIn("install -r", (self.root / "log").read_text())

    def test_build_only_without_device_access(self):
        self.launch("phone", ("--build-only",))
        self.assertEqual(self.fixture.read_bytes(), self.output.read_bytes())
        self.assertEqual((self.root / "log").read_text().splitlines(),
                         [f"{self.root}/apps/android :assembleRelease --stacktrace --console=plain",
                          f"{self.root}/apps/android :assembleDebug --stacktrace --console=plain"])

    def test_gradle_home_resolves_path_symlink(self):
        self.launch(args=("--build-only",))
        self.assertEqual((self.root / "gradle-home").read_text(), str(self.gradle_home))

    def test_gradle_home_discovered_without_path(self):
        self.gradle_link.unlink()
        installed = self.root / ".local/opt/gradle-8.10.2"
        installed.parent.mkdir(parents=True)
        self.gradle_home.rename(installed)
        self.launch(args=("--build-only",))
        self.assertEqual((self.root / "gradle-home").read_text(), str(installed))

    def test_explicit_gradle_home(self):
        self.gradle_link.unlink()
        envfile = self.root / ".config/thematrix/android-env.sh"
        with envfile.open("a") as env:
            env.write('export GRADLE_HOME="$HOME/custom gradle"\n')
        self.launch(args=("--build-only",))
        self.assertEqual((self.root / "gradle-home").read_text(), str(self.gradle_home))

    def test_full_validator_still_runs_tests(self):
        result = subprocess.run(
            ["bash", str(self.mobile / "validate-android-app.sh"), "--export-apk"],
            cwd=self.root.parent,
            env=dict(HOME=str(self.root), PATH=f"{self.root}/sdk/platform-tools:/usr/bin:/bin",
                     MODE="", APK=str(self.apk)),
            capture_output=True, text=True, timeout=12)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.root / "log").read_text().splitlines(),
                         [f"{self.root}/apps/android :assembleDebug --stacktrace --console=plain",
                          f"{self.root}/apps/android :testDebugUnitTest :connectedDebugAndroidTest"])
        self.assertEqual(self.fixture.read_bytes(), self.output.read_bytes())

    def test_package_retry_retains_diagnostics_and_exports_verified_apk(self):
        self.launch("package-recover", ("--build-only",))
        self.assertEqual(self.output.read_bytes(), self.fixture.read_bytes())
        calls = (self.root / "log").read_text().splitlines()
        self.assertEqual(len(calls), 3)
        self.assertTrue(calls[2].endswith("--rerun-tasks --no-build-cache"))
        logs = list((self.root / "target/mobile").glob("assemble-debug.*.log"))
        self.assertEqual(len(logs), 1)
        self.assertIn(":packageDebug FAILED", logs[0].read_text())

    def test_stale_packaged_library_never_replaces_export(self):
        self.output.parent.mkdir(parents=True)
        self.output.write_bytes(b"previous")
        (self.root / "target/mobile/jniLibs/x86_64/libthematrix_ffi.so").write_bytes(b"new")
        self.launch(success=False)
        self.assertEqual(self.output.read_bytes(), b"previous")
        self.assertNotIn("install -r", (self.root / "log").read_text())

    def test_persistent_package_error_preserves_export_and_stops(self):
        self.output.parent.mkdir(parents=True)
        self.output.write_bytes(b"previous")
        self.launch("package-persistent", success=False)
        self.assertEqual(self.output.read_bytes(), b"previous")
        calls = (self.root / "log").read_text()
        self.assertEqual(calls.count(":assembleDebug"), 2)
        self.assertNotIn("install -r", calls)
        log = next((self.root / "target/mobile").glob("assemble-debug.*.log"))
        self.assertIn("Caused by: persistent packaging error", log.read_text())

    def test_heap_exhaustion_reports_override_without_rebuilding(self):
        properties = Path(__file__).resolve().parents[2] / "apps/android/gradle.properties"
        self.assertIn("org.gradle.jvmargs=-Xmx4g", properties.read_text())
        result = self.launch("package-heap", success=False)
        self.assertIn(str(self.root / ".gradle/gradle.properties"), result.stderr)
        self.assertIn("-Xmx4g", result.stderr)
        self.assertEqual((self.root / "log").read_text().count(":assembleDebug"), 1)
        self.assertFalse(self.output.exists())

    def test_no_retry_for_full_disk_or_unrelated_failure(self):
        for mode in ("package-full", "failed"):
            with self.subTest(mode=mode):
                self.launch(mode, success=False)
                log = self.root / "log"
                self.assertEqual(log.read_text().count(":assembleDebug"), 0 if mode == "failed" else 1)
                log.unlink()
                self.assertFalse(self.output.exists())

    def test_retry_after_signer_failure_reuses_single_line_credentials(self):
        self.launch("signing-failed", ("--build-only",), success=False)
        keydir = self.root / ".config/thematrix/android-release-signing"
        key = keydir / "release.p12"
        password = keydir / "password"
        before_key = key.read_bytes()
        before_password = password.read_bytes()
        self.assertEqual(len(before_password.splitlines()), 1)
        self.assertFalse(self.release_output.exists())
        result = self.launch(args=("--build-only",))
        self.assertEqual(before_key, key.read_bytes())
        self.assertEqual(before_password, password.read_bytes())
        self.assertEqual((self.root / "sign-log").read_text().splitlines(), ["keytool"])
        self.assertEqual(self.release_output.read_bytes(), self.fixture.read_bytes())
        self.assertNotIn(before_password.decode().strip(), result.stdout + result.stderr)

    def test_release_signing_key_reused(self):
        self.launch(args=("--build-only",))
        key = self.root / ".config/thematrix/android-release-signing/release.p12"
        before = key.read_bytes()
        self.launch(args=("--build-only",))
        self.assertEqual(key.read_bytes(), before)
        self.assertEqual((self.root / "sign-log").read_text().splitlines(), ["keytool"])

    def test_release_failure_never_starts_debug(self):
        result = self.launch("release-failed", ("--build-only",), success=False)
        log = next((self.root / "target/mobile").glob("assemble-release.*.log"))
        self.assertIn("LaunchAccess.kt:61:9 Platform declaration clash: setRequired(Z)V", result.stderr)
        self.assertIn(str(log), result.stderr)
        self.assertIn("FAILURE: Build failed", log.read_text())
        self.assertFalse((self.root / "sign-log").exists())
        self.assertNotIn(":assembleDebug", (self.root / "log").read_text())
        self.assertFalse(self.release_output.exists())

    def test_signing_failure_preserves_release_and_skips_debug(self):
        self.launch(args=("--build-only",))
        previous = self.release_output.read_bytes()
        (self.root / "log").unlink()
        self.launch("signing-failed", ("--build-only",), success=False)
        self.assertEqual(self.release_output.read_bytes(), previous)
        self.assertNotIn(":assembleDebug", (self.root / "log").read_text())

    def test_missing_key_does_not_replace_existing_release(self):
        self.launch(args=("--build-only",))
        shutil.rmtree(self.root / ".config/thematrix/android-release-signing")
        self.launch(args=("--build-only",), success=False)
        self.assertTrue(self.release_output.exists())
        self.assertEqual((self.root / "sign-log").read_text().splitlines(), ["keytool"])

    def test_preserve_previous_build_on_failure(self):
        self.output.parent.mkdir(parents=True)
        self.output.write_bytes(b"old")
        self.launch("failed", success=False)
        extra = self.apk.with_name("extra.apk")
        shutil.copy(self.fixture, extra)
        self.launch(success=False)
        extra.unlink()
        self.fixture.write_bytes(b"corrupt")
        self.launch(success=False)
        self.assertEqual(self.output.read_bytes(), b"old")
        self.assertNotIn("install -r", (self.root / "log").read_text())


if __name__ == "__main__":
    unittest.main()
