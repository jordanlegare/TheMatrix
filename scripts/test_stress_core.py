import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

from stress_core import verify_build, verify_samples


class CoreEvidenceTests(unittest.TestCase):
    def test_development_and_tagged_builds(self):
        build = SimpleNamespace(version="1.2.3", revision="abc")
        verify_build(build, 2, "1.2.3", "abc", [], None)
        verify_build(build, 2, "1.2.3", "abc", ["v1.2.3"], "v1.2.3")

    def test_wrong_api_version_revision_or_tag(self):
        build = SimpleNamespace(version="1.2.3", revision="abc")
        for args in [
            (1, "1.2.3", "abc", [], None),
            (2, "0.1.0", "abc", [], None),
            (2, "1.2.3", "def", [], None),
            (2, "1.2.3", "abc", ["v1.2.2"], None),
            (2, "1.2.3", "abc", [], "v1.2.3"),
        ]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                verify_build(build, *args)
        build.revision = "abc-dirty"
        with self.assertRaises(ValueError):
            verify_build(build, 2, "1.2.3", "abc-dirty", ["v1.2.3"], None)

    def test_missing_swapped_and_changed_workers(self):
        with tempfile.TemporaryDirectory() as root:
            report = Path(root) / "workers.csv"
            header = "node_index,peer_id\n"
            good = "0,A\n1,B\n"
            report.write_text(header + good * 2)
            verify_samples(report, ["A", "B"])
            for rows in ["", "0,A\n", "1,A\n0,B\n", good + "1,C\n", "-1,B\n"]:
                report.write_text(header + rows)
                with self.subTest(rows=rows), self.assertRaises(ValueError):
                    verify_samples(report, ["A", "B"])


if __name__ == "__main__":
    unittest.main()
