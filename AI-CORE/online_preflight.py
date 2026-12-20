"""Credential-free transport checks before an operator starts a live session."""

import argparse
import asyncio
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

FRAME_LIMIT = 1024 * 1024
MATRIX_URL = "https://citizenz.ca/_matrix/client/versions"


async def codex_stdio(executable):
    # Never load the operator's Codex home, repository configuration or secrets.
    with tempfile.TemporaryDirectory(prefix="ai-core-codex-preflight-") as private:
        home = Path(private) / "codex"
        home.mkdir(mode=0o700)
        child = await asyncio.create_subprocess_exec(
            str(executable), "app-server", "--listen", "stdio://",
            cwd=private,
            env={"HOME": private, "CODEX_HOME": str(home), "PATH": os.defpath},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            limit=FRAME_LIMIT,
        )
        try:
            async with asyncio.timeout(8):
                request = {
                    "id": 1,
                    "method": "initialize",
                    "params": {"clientInfo": {"name": "ai_core_preflight", "version": "1"}},
                }
                child.stdin.write(json.dumps(request).encode() + b"\n")
                await child.stdin.drain()
                response = json.loads(await child.stdout.readline())
                if (not isinstance(response, dict)
                        or type(response.get("id")) is not int
                        or response["id"] != 1
                        or not isinstance(response.get("result"), dict)
                        or "error" in response or "method" in response):
                    raise ValueError("invalid Codex initialize response")
                child.stdin.write(b'{"method":"initialized"}\n')
                await child.stdin.drain()
                child.stdin.close()
                if await child.wait() != 0:
                    raise ValueError("Codex exited unsuccessfully after initialize")
        finally:
            if child.returncode is None:
                try:
                    child.kill()
                except ProcessLookupError:
                    pass
                await child.wait()


def matrix_versions():
    # No redirects, curlrc, credentials or room access. The only request is a
    # bounded HTTPS GET to the public versions endpoint.
    output = subprocess.run(
        ["curl", "-q", "--proto", "=https", "--max-time", "10",
         "--max-filesize", "65536", "--fail", "--silent",
         "--header", "Accept: application/json", MATRIX_URL],
        check=True, capture_output=True, timeout=12,
    ).stdout
    versions = json.loads(output).get("versions")
    if (not isinstance(versions, list) or not versions
            or not all(isinstance(version, str) and version for version in versions)):
        raise ValueError("invalid Matrix versions response")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--codex", type=Path, required=True, help="absolute trusted Codex executable")
    cli.add_argument("--matrix-public", action="store_true", help="also check citizenz.ca")
    args = cli.parse_args()
    if not args.codex.is_absolute() or not args.codex.is_file():
        cli.error("--codex needs an absolute path to an installed executable")
    try:
        asyncio.run(codex_stdio(args.codex.resolve(strict=True)))
    except (OSError, ValueError, TimeoutError, AttributeError) as error:
        detail = str(error) if str(error).startswith(("invalid Codex", "Codex exited")) else type(error).__name__
        cli.exit(1, f"Codex stdio preflight failed: {detail}\n")
    report = {"codex_stdio": "ok", "turns_started": 0}
    if args.matrix_public:
        try:
            matrix_versions()
        except (OSError, ValueError, AttributeError, subprocess.SubprocessError):
            cli.exit(1, "Matrix public HTTPS versions check failed\n")
        report.update(matrix_public_https="ok", matrix_accounts_used=0)
    print(json.dumps(report))


if __name__ == "__main__":
    main()
