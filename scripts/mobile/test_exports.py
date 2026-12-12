"""Host-only contract checks. No mobile toolchain needed."""

from pathlib import Path
import runpy
import unittest


verify = runpy.run_path(str(Path(__file__).with_name("check-exports.py")))["verify"]
NAMES = ["uniffi_thematrix_ffi_fn_" + suffix for suffix in (
    "func_engine_api_version", "constructor_engine_new", "free_engine",
    "method_engine_resume", "method_engine_suspend", "method_engine_shutdown",
    "method_engine_status", "method_engine_wait_for_change",
    "func_network_api_version", "method_engine_network", "free_network",
    "method_network_snapshot", "method_network_refresh", "method_network_transfer_ids",
    "method_network_seed", "method_network_download", "method_network_progress",
    "method_network_peer_state", "method_network_set_blocked",
    "method_network_discover", "method_network_providers", "method_network_seeding",
    "method_network_cancel", "method_network_stop_seeding",
)] + ["ffi_thematrix_ffi_rustbuffer_free", "uniffi_thematrix_ffi_checksum_method_engine_resume"]
HEADER = "\n".join(f"void {name}(void);" for name in NAMES)


class ExportsTest(unittest.TestCase):
    def test_both_object_formats(self):
        for prefix in ("", "_"):
            symbols = "\n".join(f"00000 T {prefix}{name}" for name in NAMES)
            self.assertEqual(verify(HEADER, symbols), len(NAMES))

    def test_missing_checksum_or_undefined_import(self):
        symbols = "\n".join(f"00000 T {name}" for name in NAMES[:-1])
        with self.assertRaisesRegex(ValueError, "missing SDK exports"):
            verify(HEADER, symbols + f"\n     U {NAMES[-1]}")

    def test_stale_binding(self):
        with self.assertRaisesRegex(ValueError, "missing SDK declarations"):
            verify(HEADER.replace("wait_for_change", "obsolete"), "")


if __name__ == "__main__":
    unittest.main()
