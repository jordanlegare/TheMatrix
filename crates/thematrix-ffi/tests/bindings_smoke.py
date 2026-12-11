"""Exercise the generated binding and the real Rust worker on the build host."""

import asyncio
from pathlib import Path
import socket
import tempfile

from thematrix_ffi import Engine, EngineError, engine_api_version


async def smoke(root):
    assert engine_api_version() == 1
    try:
        Engine("relative", str(root / "downloads"), 0)
    except EngineError.InvalidOptions:
        pass
    else:
        raise AssertionError("invalid native options were accepted")

    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    engine = Engine(str(root / "state"), str(root / "downloads"), port)
    try:
        first = await engine.resume()
        assert first.peer_id and not first.relay_server_enabled
        await engine.suspend()
        await engine.suspend()
        assert (await engine.resume()).peer_id == first.peer_id
    finally:
        await engine.shutdown()
    try:
        await engine.resume()
    except EngineError.Closed:
        pass
    else:
        raise AssertionError("closed native handle resumed a worker")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as root:
        asyncio.run(asyncio.wait_for(smoke(Path(root)), timeout=90))
