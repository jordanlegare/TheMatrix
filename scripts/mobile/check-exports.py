"""Compare generated UniFFI C declarations to defined ELF or Mach-O exports."""

from pathlib import Path
import re
import sys


def verify(header, symbols):
    expected = set(re.findall(r"\b((?:uniffi|ffi)_thematrix_ffi_\w+)\s*\(", header))
    required = {"uniffi_thematrix_ffi_fn_" + name for name in (
        "func_engine_api_version", "constructor_engine_new", "free_engine",
        "method_engine_unlock_identity", "method_engine_configure_relay_only", "method_engine_resume", "method_engine_suspend", "method_engine_shutdown",
        "method_engine_status", "method_engine_wait_for_change", "method_engine_matrix_command",
        "func_network_api_version", "method_engine_network", "free_network",
        "method_network_catalogue", "method_engine_verified_download", "method_network_snapshot", "method_network_last_discovery_route_count", "method_network_refresh", "method_network_transfer_ids",
        "method_network_seed", "method_network_download", "method_network_progress",
        "method_network_connected_peers", "method_network_remote_recipients", "method_network_peer_state", "method_network_set_blocked", "method_network_blocked_peers",
        "method_network_discover", "method_network_providers", "method_network_seeding",
        "method_network_local_transfer", "method_network_local_transfers", "method_network_cancel", "method_network_stop_seeding",
    )}
    if required - expected:
        raise ValueError(f"missing SDK declarations: {sorted(required - expected)}")
    public_calls = {name for name in expected if re.match(
        r"uniffi_thematrix_ffi_fn_(func|constructor|method)_", name
    )}
    if public_calls - required:
        raise ValueError(f"unreviewed SDK calls: {sorted(public_calls - required)}")
    # llvm-nm -D --defined-only --extern-only or xcrun nm -gU.
    defined = {fields[-1].lstrip("_") for line in symbols.splitlines()
               if len(fields := line.split()) >= 3 and fields[-2] in {"T", "W"}}
    if expected - defined:
        raise ValueError(f"missing SDK exports: {sorted(expected - defined)}")
    return len(expected)


if __name__ == "__main__":
    header_path, symbol_path = map(Path, sys.argv[1:])
    try:
        count = verify(header_path.read_text(), symbol_path.read_text())
    except ValueError as error:
        sys.exit(str(error))
    print(f"Verified {count} generated declarations against {symbol_path.name}")
