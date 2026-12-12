"""Check host frontend graphs and the exact host or target SDK dependency graph."""

import argparse
import subprocess
import sys


def packages(features, target=None):
    command = [
        "cargo", "tree", "--locked", "--no-default-features",
        "-e", "normal,build", "--prefix", "none", "--format", "{p}",
    ]
    if features == "sdk":
        command.extend(["-p", "thematrix-ffi"])
        if target:
            command.extend(["--target", target])
    elif features:
        command.extend(["--features", features])
    tree = subprocess.check_output(command, text=True)
    return {line.split()[0] for line in tree.splitlines() if line.strip()}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--sdk-target", help="Check only the SDK graph for this Rust target")
    target = parser.parse_args().sdk_target
    core = {
        "libp2p-tcp", "libp2p-autonat", "matrix-sdk", "tokio", "openssl-src",
        "aes-gcm", "ml-kem", "x25519-dalek", "matrix-sdk-crypto",
        "libsqlite3-sys", "libp2p-kad", "libp2p-noise", "libp2p-quic",
        "libp2p-relay", "libp2p-request-response", "libp2p-yamux",
    }
    desktop = {"iced", "rfd"}
    terminal = {"ratatui", "crossterm"}
    intake = {"librqbit"}
    profiles = {
        "": (core, desktop | terminal | intake),
        "tui": (core | terminal | intake, desktop),
        "desktop": (core | desktop | intake, {"ratatui"}),
    }
    profiles["sdk"] = (core | {"thematrix", "uniffi"}, desktop | terminal | intake)
    if target:
        profiles = {"sdk": profiles["sdk"]}
    errors = []
    for features, (required, forbidden) in profiles.items():
        resolved = packages(features, target)
        missing = sorted(required - resolved)
        unexpected = sorted(forbidden & resolved)
        if missing or unexpected:
            errors.append(f"{features or 'headless'}: missing {missing}, unexpected {unexpected}")
    if errors:
        sys.exit("\n".join(errors))


if __name__ == "__main__":
    main()
