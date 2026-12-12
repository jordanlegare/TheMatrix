"""No Xcode, real installs, device changes or network connections required."""
import json
import os
from pathlib import Path
import pty
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "prerequisite-install-ios.sh"
RID = "com.apple.CoreSimulator.SimRuntime.iOS-18-5"
MODEL = "com.apple.CoreSimulator.SimDeviceType.iPhone-16"
PHONE = "AAAAAAAA-BBBB-CCCC-DDDD-123456789012"


class Installer(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name) / "test user"
        self.bin = self.home / ".cargo/bin"
        self.dev = self.home / "Applications/Xcode 16.4.app/Contents/Developer"
        self.bin.mkdir(parents=True)
        (self.dev / "usr/bin").mkdir(parents=True)
        self.env = dict(HOME=str(self.home), PATH="/usr/bin:/bin", SHELL="/bin/zsh",
                        DEVELOPER_DIR=str(self.dev), IOS_SIMULATOR_UDID=PHONE)
        self.script = self.home / "installer.sh"
        # Keep tool discovery inside this temporary profile on macOS too.
        self.script.write_text(SCRIPT.read_text().replace("/opt/homebrew/bin", str(self.bin))
                               .replace("/Applications/Xcode*.app ", "/missing/Xcode*.app "))
        self.tool("uname", 'case "$1" in -s) echo Darwin;; -m) echo arm64;; esac')
        self.env["PATH"] = f"{self.bin}:/usr/bin:/bin"
        self.tool("sw_vers", "echo 15.5")
        self.tool("xcode-select", 'echo "$DEVELOPER_DIR"')
        self.tool("xcodebuild", "echo Xcode 16.4")
        (self.dev / "usr/bin/xcodebuild").symlink_to(self.bin / "xcodebuild")
        self.tool("rustc", 'if [[ $1 == -vV ]]; then echo host: aarch64-apple-darwin; else echo rustc 1.96.0; fi')
        self.tool("rustup", 'echo aarch64-apple-ios; echo aarch64-apple-ios-sim')
        for name in ["cargo", "pkg-config", "cmake", "shasum", "perl", "tar"]:
            self.tool(name, "exit 0")
        for name in ["open", "curl", "brew", "sudo"]:
            self.tool(name, 'touch "$HOME/unexpected"; exit 1')
        self.tool("xcrun", '''case "$*" in
"simctl list -j") cat "$HOME/sim.json";;
"simctl create "*) cp "$HOME/created.json" "$HOME/sim.json"; echo "$TEST_PHONE";;
"--find "*|"--sdk "*) exit 0;;
*) touch "$HOME/unexpected"; exit 1;;
esac''')
        self.env["TEST_PHONE"] = PHONE
        self.sim = dict(runtimes=[dict(identifier=RID, version="18.5", isAvailable=True)],
                        devicetypes=[dict(identifier=MODEL)],
                        devices={RID: [dict(name="Test iPhone", udid=PHONE, isAvailable=True,
                                            deviceTypeIdentifier=MODEL, state="Shutdown")]})
        self.write_sim()

    def write_sim(self):
        (self.home / "sim.json").write_text(json.dumps(self.sim))

    def tool(self, name, body):
        path = self.bin / name
        path.write_text("#!/bin/bash\n" + body + "\n")
        path.chmod(0o755)

    def invoke(self, answers=None, code=0):
        master, slave = pty.openpty()
        try:
            args = ["bash", str(self.script)]
            if answers is None:
                args.append("--check")
            else:
                os.write(master, answers.encode())
            result = subprocess.run(args, env=self.env, cwd=self.home, stdin=slave,
                                    text=True, capture_output=True, timeout=10)
        finally:
            os.close(master)
            os.close(slave)
        self.assertEqual(result.returncode, code, result.stdout + result.stderr)
        self.assertFalse((self.home / "unexpected").exists())
        return result.stdout + result.stderr

    def test_read_only_audit(self):
        self.assertIn(PHONE, self.invoke())
        self.assertFalse((self.home / ".config").exists())

    def test_reject_rosetta_and_incompatible_os(self):
        self.tool("uname", 'if [[ $1 == -s ]]; then echo Darwin; else echo x86_64; fi')
        self.assertIn("Rosetta", self.invoke(code=2))
        self.tool("uname", 'if [[ $1 == -s ]]; then echo Darwin; else echo arm64; fi')
        self.tool("sw_vers", "echo 26.2")
        self.assertIn("requires macOS", self.invoke(code=2))

    def test_wrong_xcode(self):
        self.tool("xcodebuild", "echo Xcode 26.0")
        self.assertIn("Full Xcode 16.4", self.invoke(code=1))

    def test_wait_for_manual_install(self):
        self.tool("rustc", '''if [[ ! -f "$HOME/retry" ]]; then touch "$HOME/retry"; echo rustc 1.95.0
elif [[ $1 == -vV ]]; then echo host: aarch64-apple-darwin
else echo rustc 1.96.0; fi''')
        self.assertIn("rustc 1.96.0", self.invoke("m\n\nn\nn\nn\n"))

    def test_only_missing_target(self):
        self.tool("rustup", '''if [[ $2 == add ]]; then echo "$3" > "$HOME/installed"; exit; fi
echo aarch64-apple-ios
if [[ -f "$HOME/installed" ]]; then cat "$HOME/installed"; fi''')
        self.invoke("i\nn\nn\nn\n")
        self.assertEqual((self.home / "installed").read_text().strip(), "aarch64-apple-ios-sim")

    def test_create_phone_without_selecting_ipad(self):
        (self.home / "created.json").write_text(json.dumps(self.sim))
        self.sim["devices"][RID][0]["deviceTypeIdentifier"] = MODEL.replace("iPhone", "iPad")
        self.write_sim()
        self.env.pop("IOS_SIMULATOR_UDID")
        self.invoke(code=1)
        self.assertIn(PHONE, self.invoke("i\ny\nn\nn\nn\n"))

    def test_missing_runtime_or_unknown_device(self):
        self.env["IOS_SIMULATOR_UDID"] = "unknown"
        self.assertIn("No matching", self.invoke(code=1))
        self.sim["runtimes"][0]["isAvailable"] = False
        self.write_sim()
        self.assertIn("[MISSING] iOS 18", self.invoke(code=1))

    def test_repeat_shell_configuration(self):
        self.invoke("n\nn\ny\ny\n")
        self.invoke("n\nn\ny\n")
        rc = self.home / ".zshrc"
        self.assertEqual(rc.read_text().count("source "), 1)
        saved = subprocess.check_output(["bash", "-c", 'source "$HOME/.zshrc"; echo "$DEVELOPER_DIR:$IOS_SIMULATOR_UDID"'],
                                        env={"HOME": str(self.home)}, text=True)
        self.assertEqual(saved.strip(), f"{self.dev}:{PHONE}")


if __name__ == "__main__":
    unittest.main()
