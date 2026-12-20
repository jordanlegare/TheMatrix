import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("online_preflight.py")


@unittest.skipUnless(os.name == "posix", "fake executable requires Unix")
class OnlinePreflightTest(unittest.TestCase):
    def check(self, mode):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / "codex"
            app.write_text(
                "#!/usr/bin/env python3\n"
                "import json, os, pathlib, sys\n"
                "assert sys.argv[1:] == ['app-server', '--listen', 'stdio://']\n"
                "assert pathlib.Path.home() == pathlib.Path.cwd()\n"
                "assert pathlib.Path(os.environ['CODEX_HOME']).parent == pathlib.Path.cwd()\n"
                "assert not {'OPENAI_API_KEY', 'AI_CORE_TOKEN'} & os.environ.keys()\n"
                "request = json.loads(input())\n"
                "assert request['method'] == 'initialize'\n"
                f"mode = {mode!r}\n"
                "if mode == 'wrong-id': request['id'] += 1\n"
                "print(json.dumps({'id': request['id'], 'result': {}}), flush=True)\n"
                "if mode == 'ok':\n"
                "    assert json.loads(input()) == {'method': 'initialized'}\n"
                "    assert not sys.stdin.read()\n",
                encoding="utf-8",
            )
            app.chmod(0o700)
            return subprocess.run(
                [os.sys.executable, str(SCRIPT), "--codex", str(app)],
                capture_output=True,
                text=True,
                timeout=12,
                env=dict(os.environ, OPENAI_API_KEY="sentinel", AI_CORE_TOKEN="sentinel"),
            )

    def test_cold_handshake_does_not_send_a_turn_or_inherit_credentials(self):
        result = self.check("ok")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {"codex_stdio": "ok", "turns_started": 0})

    def test_wrong_response_cannot_pass_preflight(self):
        result = self.check("wrong-id")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("initialize response", result.stderr)


if __name__ == "__main__":
    unittest.main()
