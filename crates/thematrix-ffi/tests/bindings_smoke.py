"""Exercise generated bindings against the real Rust worker on the build host."""

import asyncio
from contextlib import ExitStack
import re
from unittest.mock import patch
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import thematrix_ffi
import tempfile
from unittest import TestCase

from thematrix_ffi import Engine, EngineError, EnginePhase, engine_api_version


async def smoke(root):
    assert engine_api_version() == 2
    assert thematrix_ffi.network_api_version() == 1
    assert not hasattr(thematrix_ffi, "stress_open")
    assert not hasattr(thematrix_ffi, "stress_network")
    raises = TestCase().assertRaises
    data, downloads = root / "state", root / "downloads"
    for state, dest, port in [
        ("relative", downloads, 4001), (data, "relative", 4001),
        (data, downloads, 0), (data, data, 4001),
        (data, data / "child", 4001), (data, root / ".." / "escape", 4001),
    ]:
        with raises(EngineError.InvalidOptions):
            Engine(str(state), str(dest), port)
    assert not data.exists()
    invalid = root / "file"
    invalid.touch()
    with raises(EngineError.StorageUnavailable):
        Engine(str(invalid), str(downloads), 4001)

    alias = root / "alias"
    alias.symlink_to(root, target_is_directory=True)
    with raises(EngineError.InvalidOptions):
        Engine(str(alias), str(downloads), 4001)

    handles = [Engine(str(root / f"state-{i}"), str(root / f"files-{i}"), 4001)
               for i in range(4)]
    try:
        with raises(EngineError.Busy):
            Engine(str(data), str(downloads), 4001)
    finally:
        await asyncio.gather(*(handle.shutdown() for handle in handles))

    with socket.socket() as listener:
        listener.bind(("0.0.0.0", 0))
        listener.listen()
        port = listener.getsockname()[1]
        engine = Engine(str(data), str(downloads), port)
        initial = engine.status()
        assert initial.phase == EnginePhase.SUSPENDED
        with raises(EngineError.Busy):
            Engine(str(data), str(root / "other"), port)
        with raises(EngineError.Busy):
            Engine(str(root / "other"), str(downloads), port)
        with raises(EngineError.StartFailed):
            await engine.resume()
        assert engine.status().phase == EnginePhase.FAILED

    try:
        with raises(EngineError.NotRunning):
            await engine.network()
        with raises(EngineError.MatrixRejected):
            await engine.matrix_command(thematrix_ffi.MatrixAction.SNAPSHOT())
        with raises(EngineError.MatrixRejected):
            await engine.matrix_command(thematrix_ffi.MatrixAction.CREATE_ROOM())
        for action in (
            thematrix_ffi.MatrixAction.SHARE("!room:example.org", "../secret", 1),
            thematrix_ffi.MatrixAction.INVITE_ROSTER("@alice:example.org"),
            thematrix_ffi.MatrixAction.EXPORT_ROSTER(),
            thematrix_ffi.MatrixAction.BOOTSTRAP("invalid"),
            thematrix_ffi.MatrixAction.RELAY_ONLY(True),
            thematrix_ffi.MatrixAction.RELAY_SERVER(True),
            thematrix_ffi.MatrixAction.RESTORE_ROOM("a" * 64),
        ):
            with raises(EngineError.MatrixRejected):
                await engine.matrix_command(action)
        await engine.configure_relay_only(True)
        first = await engine.resume()
        with raises(EngineError.Busy):
            await engine.configure_relay_only(False)
        profile_key = secrets.token_bytes(32)
        with raises(EngineError.Busy):
            await engine.unlock_identity(profile_key)
        network = await engine.network()
        assert network.snapshot().peer_id == first.peer_id
        with raises(EngineError.MatrixRejected):
            await engine.matrix_command(thematrix_ffi.MatrixAction.QUIT_ROOM("!wrong:example.org"))
        assert engine.status().phase == EnginePhase.RUNNING
        assert network.blocked_peers(0) == []
        assert network.connected_peers(0) == []
        assert network.remote_recipients(0) == []
        assert network.connected_peers(2**32 - 1) == []
        assert network.remote_recipients(2**32 - 1) == []
        own = network.peer_state(first.peer_id)
        assert not own.blocked and not own.connected and not own.relayed
        assert network.local_transfers("") == []
        assert network.local_transfer("absent") is None
        with raises(thematrix_ffi.NetworkError.Rejected):
            network.local_transfers("x" * 513)
        assert network.progress("absent") is None
        await network.refresh()
        assert network.transfer_ids(0) == []
        assert network.providers("absent") == []
        with raises(EngineError.MatrixRejected):
            await engine.matrix_command(thematrix_ffi.MatrixAction.GO_OFFLINE())
        for enabled in (True, False):
            offline = await engine.matrix_command(thematrix_ffi.MatrixAction.RELAY_ONLY(enabled))
            assert offline.room_id is None and not offline.user_id
            assert network.snapshot().peer_id == first.peer_id
            assert not network.snapshot().relay_server
        for serving in (True, True, False):
            await engine.matrix_command(thematrix_ffi.MatrixAction.RELAY_SERVER(serving))
            state = network.snapshot()
            assert state.peer_id == first.peer_id and state.relay_server == serving
            assert network.last_discovery_route_count() is None
        assert not network.catalogue(0)
        assert await engine.verified_download("absent") is None
        assert not network.seeding("absent")
        assert not await network.cancel("absent")
        assert not await network.stop_seeding("absent")
        with raises(thematrix_ffi.NetworkError.UnknownSeed):
            await network.discover("absent", "invalid")
        with raises(thematrix_ffi.NetworkError.UnknownSeed):
            network.seed("absent")
        with raises(thematrix_ffi.NetworkError.UnknownSeed):
            await network.download("absent", "invalid", "invalid")
        with raises(thematrix_ffi.NetworkError.Rejected):
            await network.set_blocked(first.peer_id, True)
        assert first.peer_id and not first.relay_server_enabled
        running = await engine.wait_for_change(initial.revision)
        assert running.phase == EnginePhase.RUNNING
        assert (await engine.resume()).peer_id == first.peer_id
        assert engine.status().revision == running.revision
        # Saturate bounded observers. Cancellation must release the permits.
        waits = [asyncio.create_task(engine.wait_for_change(running.revision))
                 for _ in range(9)]
        done, pending = await asyncio.wait(waits, return_when=asyncio.FIRST_COMPLETED)
        assert len(done) == 1 and len(pending) == 8
        with raises(EngineError.Busy):
            await done.pop()
        for task in pending:
            task.cancel()
        await asyncio.gather(*pending, return_exceptions=True)
        await engine.matrix_command(thematrix_ffi.MatrixAction.RELAY_SERVER(True))
        assert (await engine.resume()).relay_server_enabled
        change = asyncio.create_task(engine.wait_for_change(running.revision))
        await engine.suspend()
        with raises(thematrix_ffi.NetworkError.Stopped):
            network.snapshot()
        with raises(thematrix_ffi.NetworkError.Stopped):
            network.last_discovery_route_count()
        with raises(thematrix_ffi.NetworkError.Stopped):
            network.connected_peers(0)
        with raises(thematrix_ffi.NetworkError.Stopped):
            network.remote_recipients(0)
        with raises(thematrix_ffi.NetworkError.Stopped):
            network.local_transfers("")
        with raises(thematrix_ffi.NetworkError.Stopped):
            network.local_transfer("absent")
        assert (await change).revision > running.revision
        await engine.suspend()
        assert engine.status().phase == EnginePhase.SUSPENDED
        with raises(EngineError.InvalidOptions):
            await engine.unlock_identity(b"")
        await engine.unlock_identity(profile_key)
        assert (data / "mobile-identity-v1.bin").is_file()
        await engine.configure_relay_only(False)
        resumed = await engine.resume()
        assert resumed.peer_id == first.peer_id and not resumed.relay_server_enabled
    finally:
        await asyncio.gather(engine.shutdown(), engine.shutdown())
    assert engine.status().phase == EnginePhase.CLOSED
    with raises(EngineError.Closed):
        await engine.resume()
    await engine.shutdown()
    replacement = Engine(str(data), str(downloads), port)
    try:
        with raises(EngineError.StartFailed):
            await replacement.resume()
        with raises(EngineError.StorageUnavailable):
            await replacement.unlock_identity(secrets.token_bytes(32))
        await replacement.unlock_identity(profile_key)
        assert (await replacement.resume()).peer_id == first.peer_id
    finally:
        await replacement.shutdown()

    rejected_data = root / "rejected-online"
    rejected = Engine(str(rejected_data), str(root / "rejected-downloads"), port)
    try:
        with raises(EngineError.MatrixRejected):
            await rejected.matrix_command(thematrix_ffi.MatrixAction.CONNECT(
                "https://matrix.example.invalid", "test", "not-a-real-password", False))
        await rejected.unlock_identity(profile_key)
        with raises(EngineError.MatrixRejected):
            await rejected.matrix_command(thematrix_ffi.MatrixAction.CONNECT(
                "http://matrix.example.invalid", "test", "not-a-real-password", False))
        with raises(EngineError.MatrixNoSession):
            await rejected.matrix_command(thematrix_ffi.MatrixAction.CONNECT(
                "https://matrix.example.invalid", "", "", True))
        session_path = rejected_data / "mobile-matrix-session-v1.bin"
        assert not session_path.exists()
        session_path.write_bytes(b"damaged protected session")
        with raises(EngineError.MatrixSessionUnavailable):
            await rejected.matrix_command(thematrix_ffi.MatrixAction.CONNECT(
                "https://matrix.example.invalid", "", "", True))
        assert session_path.read_bytes() == b"damaged protected session"
        with raises(EngineError.StartFailed):
            await rejected.resume()
        with raises(EngineError.NotRunning):
            await rejected.network()
    finally:
        await rejected.shutdown()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        if sys.platform.startswith("linux"):
            bindings = Path(thematrix_ffi.__file__).resolve().parent
            symbols = Path(root) / "exports.txt"
            with symbols.open("wb") as output:
                subprocess.run(["nm", "-D", "--defined-only", "--extern-only",
                                bindings / "libthematrix_ffi.so"], stdout=output, check=True)
            scripts = Path(__file__).resolve().parents[3] / "scripts" / "mobile"
            subprocess.run([sys.executable, scripts / "test_exports.py"], check=True)
            subprocess.run([sys.executable, scripts / "check-exports.py",
                            bindings / "TheMatrixEngineFFI.h", symbols], check=True)
        bindings = Path(thematrix_ffi.__file__).resolve().parent
        header = (bindings / "TheMatrixEngineFFI.h").read_text()
        expected = set(re.findall(
            r"\b(uniffi_thematrix_ffi_fn_(?:func|constructor|method)_\w+)\s*\(", header
        ))
        assert expected and not any("_func_stress_" in name for name in expected)
        runner = (Path(__file__).resolve().parents[1] / "src/stress_core.rs").read_text()
        missing = expected - set(re.findall(r"\buniffi_thematrix_ffi_fn_\w+", runner))
        assert not missing, f"stress-core missing SDK references: {sorted(missing)}"

        # Count only actual ABI invocations. Never retain arguments or results.
        called = set()

        def trace(name, target):
            def invoke(*args):
                called.add(name)
                return target(*args)
            return invoke

        with ExitStack() as stack:
            lib = thematrix_ffi._UniffiLib
            for name in expected:
                stack.enter_context(patch.object(lib, name, trace(name, getattr(lib, name))))
            asyncio.run(asyncio.wait_for(smoke(Path(root)), timeout=90))
        assert expected == called, f"untested SDK calls: {sorted(expected - called)}"
        print(f"Invoked all {len(called)} production UniFFI SDK calls")
