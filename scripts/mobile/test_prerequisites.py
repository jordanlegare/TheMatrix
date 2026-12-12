"""Exercise the installer in a temporary home. Never install host packages."""
import os
from pathlib import Path
import pty
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().parents[1] / "prerequisite-install.sh"


class Setup(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name) / "test user"
        self.home.mkdir()
        self.sdk = self.home / "custom sdk"
        self.tools = self.home / "bin"
        self.env = dict(HOME=str(self.home), ANDROID_HOME=str(self.sdk),
                        JAVA_HOME=str(self.home / "jdk"), GRADLE_HOME=str(self.home / "gradle"),
                        PATH=f"{self.tools}:/usr/bin:/bin")
        self.script = self.home / "setup.sh"
        # Stand in for the hardware device without requesting any privileges.
        self.script.write_text(SCRIPT.read_text().replace("/dev/kvm", "/dev/null"))
        for name in "cmake clang gcc g++ make pkg-config perl zip unzip git".split():
            self.tool(self.tools / name)
        for name in ("sudo", "curl", "apt-get", "dnf"):
            self.tool(self.tools / name, 'touch "$HOME/unexpected"; exit 1')
        for cmd in ("java", "jar", "keytool", "javac"):
            self.tool(self.home / "jdk/bin" / cmd, "echo javac 17.0.1")
        self.tool(self.home / "gradle/bin/gradle", "echo Gradle 8.10.2")
        self.tool(self.tools / "rustc", "echo rustc 1.96.0")
        self.tool(self.tools / "cargo", "echo cargo 1.96.0")
        self.tool(self.tools / "rustup", "echo aarch64-linux-android; echo x86_64-linux-android")
        for name in ("cmdline-tools/latest/bin/sdkmanager", "cmdline-tools/latest/bin/avdmanager",
                     "build-tools/35.0.0/aapt2", "build-tools/35.0.0/apksigner",
                     "build-tools/35.0.0/zipalign", "platform-tools/adb",
                     "platforms/android-35/android.jar", "system-images/android-35/google_apis/x86_64/system.img"):
            self.tool(self.sdk / name)
        self.tool(self.sdk / "emulator/emulator", "echo thematrix-m3")
        llvm = self.sdk / "ndk/28.2.13676358/toolchains/llvm/prebuilt/linux-x86_64/bin"
        for tool in ("llvm-ar", "llvm-ranlib", "llvm-nm", "llvm-readelf",
                     "aarch64-linux-android26-clang", "x86_64-linux-android26-clang",
                     "aarch64-linux-android26-clang++", "x86_64-linux-android26-clang++"):
            self.tool(llvm / tool)

    def tool(self, path, body="exit 0"):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("#!/bin/bash\n" + body + "\n")
        path.chmod(0o755)

    def setup_run(self, answers=None, code=0):
        master, slave = pty.openpty()
        try:
            args = ["bash", str(self.script)]
            if answers is None:
                args.append("--check")
            else:
                os.write(master, answers.encode())
            result = subprocess.run(args, env=self.env, cwd=self.home, stdin=slave,
                                    capture_output=True, text=True, timeout=10)
        finally:
            os.close(master)
            os.close(slave)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertFalse((self.home / "unexpected").exists())
        return result.stdout

    def test_audit(self):
        self.setup_run()
        (self.sdk / "build-tools/35.0.0/apksigner").unlink()
        self.assertIn("build-tools;35.0.0", self.setup_run(code=1))
        self.assertFalse((self.home / ".config").exists())

    def test_apk_audit_requires_compiler_but_no_device(self):
        (self.sdk / "emulator/emulator").unlink()
        (self.sdk / "platform-tools/adb").unlink()
        (self.sdk / "system-images/android-35/google_apis/x86_64/system.img").unlink()
        args = ["bash", str(self.script), "--check-apk"]
        result = subprocess.run(args, env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        (self.sdk / "build-tools/35.0.0/aapt2").unlink()
        result = subprocess.run(args, env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("build-tools;35.0.0", result.stdout)

    def test_skip_and_quit(self):
        self.tool(self.tools / "rustc", "echo rustc 1.95.0")
        self.assertIn("Rust 1.96+", self.setup_run("\ns\n", 1))
        self.setup_run("\nq\n", 2)

    def test_environment_is_reusable(self):
        self.setup_run("\ny\ny\nn\n")
        self.setup_run("\ny\nn\n")
        rc = self.home / ".bashrc"
        self.assertEqual(rc.read_text().count("source "), 1)
        subprocess.run(["bash", "-c", 'source "$HOME/.bashrc"; test -x "$ANDROID_NDK_ROOT/../28.2.13676358/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-ar"'],
                       env=self.env, check=True)

    def test_manual_wait_and_recheck(self):
        self.tool(self.tools / "rustc",
                  'if [[ -e "$HOME/retry" ]]; then echo rustc 1.96.0; '
                  'else touch "$HOME/retry"; echo rustc 1.95.0; fi')
        self.setup_run("\nm\n\nn\nn\n")

    def test_corrupt_download_is_rejected(self):
        import shutil
        shutil.rmtree(self.sdk / "cmdline-tools/latest")
        self.tool(self.tools / "curl",
                  'while [[ $1 != --output ]]; do shift; done; echo invalid > "$2"')
        result = self.setup_run("\ni\ny\ns\n", 1)
        self.assertIn("Setup incomplete", result)
        self.assertFalse((self.sdk / "cmdline-tools/latest/bin/sdkmanager").exists())

    def test_install_only_missing_package(self):
        (self.sdk / "platform-tools/adb").unlink()
        self.tool(self.sdk / "cmdline-tools/latest/bin/sdkmanager",
                  'echo "$2" >> "$HOME/requests"\n'
                  'if [[ $2 == platform-tools ]]; then cp /bin/true "$ANDROID_HOME/platform-tools/adb"; fi')
        self.setup_run("\ni\nn\nn\n")
        self.assertEqual((self.home / "requests").read_text().splitlines(), ["--licenses", "platform-tools"])


if __name__ == "__main__":
    unittest.main()
