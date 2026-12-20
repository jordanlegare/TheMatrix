"""Exercise the interactive connector offline with a mock AI-CORE binary."""
import os
from pathlib import Path
import pty
import subprocess
import tempfile
import unittest


SCRIPT = Path(__file__).resolve().with_name("ai-core-connector.sh")
SERVER = "https://example.org"


class ConnectorTest(unittest.TestCase):
    def run_csv(self, count, answer="", extra=""):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cargo = root / "cargo"
            cargo.write_text("#!/bin/sh\nexit 0\n")
            cargo.chmod(0o700)
            binary = root / "release/AI-CORE"
            binary.parent.mkdir()
            binary.write_text('#!/bin/sh\nprintf "%s\\0" "$@"\ncat\n')
            binary.chmod(0o700)
            rows = [f'peer{i+1:03},@peer{i+1:03}:example.org,"test,{i}"' for i in range(count)]
            (root / "test users.csv").write_bytes(
                ("\r\n".join(rows) + "\r\n" + extra).encode("utf-8-sig"))
            env = dict(os.environ, HOME=tmp, PATH=tmp + ":" + os.environ["PATH"],
                       CARGO_TARGET_DIR=tmp)
            master, slave = pty.openpty()
            try:
                os.write(master, (answer + "\n").encode())
                result = subprocess.run(
                    ["bash", str(SCRIPT), "supervise", "lab", SERVER,
                     "--csv", "test users.csv"], cwd=root, env=env, stdin=slave,
                    capture_output=True, timeout=10)
            finally:
                os.close(master)
                os.close(slave)
            self.assertNotIn(b"test,", result.stderr)
            fields = result.stdout.decode().split("\0")
            self.assertEqual(fields[:3], ["connector", "supervise-csv", "lab"])
            if result.returncode:
                self.assertEqual(fields[3:], [""])
                return None
            self.assertIn(b"How many peers", result.stderr)
            self.assertEqual(fields[3], SERVER)
            total = int(fields[4])
            self.assertEqual(fields[5:-1], [
                value for i in range(total)
                for value in (f"@peer{i+1:03}:example.org", f"test,{i}")])
            return total

    def test_default_and_limit(self):
        self.assertEqual(self.run_csv(12), 8)
        self.assertEqual(self.run_csv(4), 4)
        self.assertEqual(self.run_csv(260, "254"), 256)

    def test_custom_count(self):
        self.assertEqual(self.run_csv(8, "1"), 3)

    def test_invalid_input_sends_no_credentials(self):
        for answer in ("0", "3", "-1", "abc"):
            self.assertIsNone(self.run_csv(4, answer))
        self.assertIsNone(self.run_csv(2))
        for extra in ("peer001,@peer001:example.org,x", "bad", "wrong,@p4:example.org,x",
                      "p4,@p4:example.org,", "p4,@p4:example.org,x\0y"):
            self.assertIsNone(self.run_csv(4, extra=extra))


if __name__ == "__main__":
    unittest.main()
