"""Exercise the generated SDK and verify its identity handoff to the live swarm."""

import asyncio
import csv
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

SDK_API = 2


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def verify_build(build, api, version, revision, tags, expected_tag):
    if api != SDK_API or build.version != version or build.revision != revision:
        raise ValueError("linked core version, revision or SDK API mismatch")
    expected = "v" + version
    if tags and (set(tags) != {expected} or revision.endswith("-dirty")):
        raise ValueError(f"checkout does not match release tag {expected}")
    if expected_tag and (expected_tag != expected or expected_tag not in tags):
        raise ValueError(f"expected release tag {expected_tag} missing or mismatched")


def provenance(sdk):
    metadata = json.loads(output("cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "thematrix")
    revision = output("git", "rev-parse", "HEAD")
    if output("git", "diff", "--name-only", "HEAD", "--"):
        revision += "-dirty"
    tags = output("git", "tag", "--points-at", "HEAD", "--list", "v[0-9]*").splitlines()
    build, api = sdk.stress_core_build(), sdk.engine_api_version()
    verify_build(build, api, version, revision, tags, os.getenv("THEMATRIX_STRESS_CORE_TAG"))
    return dict(core_version=version, revision=revision, sdk_api=api, release_tags=tags)


def port():
    # Check both transports. The worker remains the authority on bind success.
    for _ in range(16):
        with socket.socket() as tcp, socket.socket(type=socket.SOCK_DGRAM) as udp:
            tcp.bind(("127.0.0.1", 0))
            number = tcp.getsockname()[1]
            try:
                udp.bind(("127.0.0.1", number))
            except OSError:
                continue
            return number
    raise RuntimeError("no free TCP/UDP port pair")


async def exercise(sdk, path):
    engine = sdk.Engine(str(path / "data"), str(path / "downloads"), port())
    phase = sdk.EnginePhase
    try:
        initial = engine.status()
        if initial.phase != phase.SUSPENDED:
            raise RuntimeError("unexpected initial SDK state")
        first = await engine.resume()
        running = await engine.wait_for_change(initial.revision)
        if running.phase != phase.RUNNING or not first.peer_id or first.relay_server_enabled:
            raise RuntimeError("invalid SDK startup or mobile role")
        await engine.suspend()
        if engine.status().phase != phase.SUSPENDED:
            raise RuntimeError("SDK suspension failed")
        restored = await engine.resume()
        if restored.peer_id != first.peer_id or restored.relay_server_enabled:
            raise RuntimeError("identity or mobile role changed on resume")
        return first.peer_id
    finally:
        await engine.shutdown()
        if engine.status().phase != phase.CLOSED:
            raise RuntimeError("SDK shutdown unconfirmed")


async def identities(sdk, root, count):
    ids = []
    # Respect the SDK's four-runtime ceiling even for a 256-worker run.
    for start in range(0, count, 4):
        batch = [exercise(sdk, root / f"live-peer-{i:04}") for i in range(start, min(start + 4, count))]
        results = await asyncio.wait_for(asyncio.gather(*batch, return_exceptions=True), 180)
        for result in results:
            if isinstance(result, BaseException):
                raise result
            ids.append(result)
    if len(set(ids)) != count:
        raise RuntimeError("duplicate SDK identities")
    return ids


def verify_samples(path, ids):
    seen = set()
    with path.open(newline="") as stream:
        for row in csv.DictReader(stream):
            index = int(row["node_index"])
            if not 0 <= index < len(ids) or row["peer_id"] != ids[index]:
                raise ValueError(f"identity mismatch in worker sample at index {index}")
            seen.add(index)
    if len(seen) != len(ids):
        raise ValueError("incomplete live worker evidence")


def main(sdk, mode):
    root = Path(os.environ["THEMATRIX_STRESS_DIR"])
    count = int(os.getenv("THEMATRIX_STRESS_LIVE_NODES", "10"))
    if not 2 <= count <= 256:
        raise ValueError("expected 2..256 live nodes")
    evidence = dict(mode=mode, transport=os.environ["THEMATRIX_STRESS_TRANSPORT"], live_nodes=count)
    started = time.monotonic()
    try:
        evidence["stage"] = "build"
        evidence.update(provenance(sdk))
        print(json.dumps(evidence))
        evidence["stage"] = "sdk-init"
        ids = asyncio.run(identities(sdk, root, count))
        evidence["stage"] = "core"
        sdk.stress_core(ids, mode == "check")
        if mode == "full":
            evidence["stage"] = "samples"
            verify_samples(root / "live-workers.csv", ids)
        evidence["stage"] = "sdk-restore"
        if asyncio.run(identities(sdk, root, count)) != ids:
            raise RuntimeError("SDK identities changed after core shutdown")
        evidence["stage"] = "passed"
    finally:
        evidence["seconds"] = round(time.monotonic() - started, 3)
        (root / "stress-core.json").write_text(json.dumps(evidence, indent=2) + "\n")


if __name__ == "__main__":
    sys.path.insert(0, sys.argv[1])
    import thematrix_ffi
    main(thematrix_ffi, sys.argv[2])
