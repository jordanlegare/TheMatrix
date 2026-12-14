"""Host-only contract checks. No mobile toolchain needed."""

from pathlib import Path
import re
import runpy
import unittest


verify = runpy.run_path(str(Path(__file__).with_name("check-exports.py")))["verify"]
NAMES = ["uniffi_thematrix_ffi_fn_" + suffix for suffix in (
    "func_engine_api_version", "constructor_engine_new", "free_engine",
    "method_engine_unlock_identity", "method_engine_configure_relay_only", "method_engine_resume", "method_engine_suspend", "method_engine_shutdown",
    "method_engine_status", "method_engine_wait_for_change", "method_engine_matrix_command",
    "func_network_api_version", "method_engine_network", "free_network",
    "method_network_catalogue", "method_engine_verified_download", "method_network_snapshot", "method_network_last_discovery_route_count", "method_network_refresh", "method_network_transfer_ids",
    "method_network_seed", "method_network_download", "method_network_progress",
    "method_network_connected_peers", "method_network_remote_recipients", "method_network_peer_state", "method_network_set_blocked", "method_network_blocked_peers",
    "method_network_discover", "method_network_providers", "method_network_seeding",
    "method_network_local_transfer", "method_network_local_transfers", "method_network_cancel", "method_network_stop_seeding",
)] + ["ffi_thematrix_ffi_rustbuffer_free", "uniffi_thematrix_ffi_checksum_method_engine_resume"]
HEADER = "\n".join(f"void {name}(void);" for name in NAMES)


class ExportsTest(unittest.TestCase):
    def test_native_smoke_call_sites(self):
        # Source guard only. The emulator/simulator runs remain local gates.
        sdk = Path(__file__).resolve().parents[2] / "sdk"
        for path in (sdk / "android/src/androidTest/java/org/thematrix/sdk/EngineSmokeTest.kt",
                     sdk / "ios/Tests/EngineSmokeTests/EngineSmokeTests.swift"):
            source = re.sub(r"//.*", "", path.read_text())
            for symbol in NAMES:
                match = re.fullmatch(
                    r"uniffi_thematrix_ffi_fn_(func|method_engine|method_network|constructor_engine)_(.+)",
                    symbol,
                )
                if not match:
                    continue
                kind, name = match.groups()
                words = name.split("_")
                call = words[0] + "".join(word.title() for word in words[1:])
                if kind == "constructor_engine":
                    self.assertEqual(name, "new")
                    call = "Engine"
                elif kind.startswith("method_"):
                    call = kind.removeprefix("method_") + "." + call
                with self.subTest(path=path.name, symbol=symbol):
                    self.assertRegex(source, r"\b" + re.escape(call) + r"\s*\(")

    def test_both_object_formats(self):
        for prefix in ("", "_"):
            symbols = "\n".join(f"00000 T {prefix}{name}" for name in NAMES)
            self.assertEqual(verify(HEADER, symbols), len(NAMES))

    def test_missing_checksum_or_undefined_import(self):
        symbols = "\n".join(f"00000 T {name}" for name in NAMES[:-1])
        with self.assertRaisesRegex(ValueError, "missing SDK exports"):
            verify(HEADER, symbols + f"\n     U {NAMES[-1]}")

    def test_unreviewed_call(self):
        with self.assertRaisesRegex(ValueError, "unreviewed SDK calls"):
            verify(HEADER + "\nvoid uniffi_thematrix_ffi_fn_method_network_new_action(void);", "")

    def test_stale_binding(self):
        with self.assertRaisesRegex(ValueError, "missing SDK declarations"):
            verify(HEADER.replace("wait_for_change", "obsolete"), "")


if __name__ == "__main__":
    unittest.main()
