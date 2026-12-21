"""Run the actual console with a private HOME, fake Codex and no Matrix calls."""
import json
import os
from pathlib import Path
import pty
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT/"scripts/ai-core"
THREAD = "00000000-0000-4000-8000-000000000001"


class Launch(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.bin = self.home/".local/bin"
        self.bin.mkdir(parents=True)
        self.env = dict(HOME=str(self.home), PATH=str(self.bin), AI_CORE_PASSWORD="redact",
                        AI_CORE_PAIR_CONFIG="private", LANG="C.UTF-8")
        (self.bin/"python3").symlink_to(sys.executable)
        (self.bin/"codex").write_text("""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
(Path.home()/"call").write_text(json.dumps([sys.argv[1:], os.getcwd(),
    [k for k in os.environ if k.startswith("AI_CORE_")]]))
sys.exit(int(os.environ.get("FAKE_EXIT","0")))
""")
        (self.bin/"codex").chmod(0o700)
        pair = self.home/".thematrix-ai-core/lab/pair.json"
        pair.parent.mkdir(parents=True)
        pair.write_text("not JSON, must never read")
        self.call = self.home/"call"

    def invoke(self, *args, code=0, terminal=None, cli=CLI):
        if terminal is None:
            io = dict(stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
        else:
            master, slave = pty.openpty()
            self.addCleanup(os.close, master)
            self.addCleanup(os.close, slave)
            os.write(master, terminal.encode())
            io = dict(stdin=slave, stdout=slave)
        result = subprocess.run([cli, *args], cwd=self.home, env=self.env, **io,
                                stderr=subprocess.PIPE, timeout=5, text=True)
        self.assertEqual(result.returncode, code, result.stderr)
        return result.stdout

    def test_preview(self):
        data = json.loads(self.invoke("start", "example", "--search", "steel", "--pipeline", "--dry-run"))
        task = json.loads(data["command"][-1].splitlines()[-1])
        self.assertEqual(task["argv"], ["scripts/ai-core","cooperate","--full","example",
                         "--topic=Find procurement opportunities for steel","--market","global",
                         "--search=steel","--pipeline"])
        self.assertFalse(self.call.exists())

    def test_install_and_wizard(self):
        self.invoke("install")
        self.invoke("install")
        self.invoke(cli="ai-core", terminal="1\n2\nTrade\ny\n")
        argv, cwd, secrets = json.loads(self.call.read_text())
        self.assertEqual(argv[:-1], ["--cd", str(ROOT), "--search"])
        self.assertEqual(cwd, str(ROOT))
        self.assertEqual(secrets, [])
        task = json.loads(argv[-1].splitlines()[-1])
        self.assertEqual(task["argv"], ["scripts/ai-core","cooperate","--full","lab","--topic=Trade"])

    def test_install_no_clobber(self):
        (self.bin/"ai-core").write_text("mine")
        self.invoke("install", code=1)
        self.assertEqual((self.bin/"ai-core").read_text(), "mine")

    def test_queue_and_literal_topic(self):
        topic = '$(touch INJECTED) "steel" & cuivre'
        self.env["FAKE_EXIT"] = "7"
        self.invoke("start", "lab", topic, "--thread", THREAD, code=7)
        argv, cwd, secrets = json.loads(self.call.read_text())
        self.assertEqual(argv[:-1], ["queue","--thread",THREAD,"--message"])
        self.assertEqual(json.loads(argv[-1].splitlines()[-1]), dict(topic=topic, argv=["scripts/ai-core","discuss","lab"]))
        self.assertEqual(secrets, [])
        self.assertFalse((self.home/"INJECTED").exists())

    def test_cancel_invalid_and_noninteractive(self):
        self.invoke("start", terminal="1\n1\nTopic\nn\n", code=1)
        for args in (["../x","T"], ["missing","T","--thread",THREAD], ["lab","T","--thread","last"],
                     ["lab","T"], ["lab","T","--pages","2"], ["lab",""]):
            self.invoke("start", *args, code=1)
        self.env["CODEX_THREAD_ID"] = THREAD
        self.invoke("start", "lab", "T", code=1, terminal="")
        self.assertFalse(self.call.exists())

    def test_missing_codex(self):
        (self.bin/"codex").unlink()
        self.invoke("start", "lab", "T", code=1, terminal="")


if __name__ == "__main__":
    unittest.main()
