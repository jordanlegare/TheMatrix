"""Check the resolved Linux dependency graph for each supported frontend choice."""

import subprocess
import sys


def packages(features):
    command = [
        "cargo", "tree", "--locked", "--no-default-features",
        "-e", "normal,build", "--prefix", "none", "--format", "{p}",
    ]
    if features:
        command.extend(["--features", features])
    tree = subprocess.check_output(command, text=True)
    return {line.split()[0] for line in tree.splitlines() if line.strip()}


def main():
    core = {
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
    errors = []
    for features, (required, forbidden) in profiles.items():
        resolved = packages(features)
        missing = sorted(required - resolved)
        unexpected = sorted(forbidden & resolved)
        if missing or unexpected:
            errors.append(f"{features or 'headless'}: missing {missing}, unexpected {unexpected}")
    if errors:
        sys.exit("\n".join(errors))


if __name__ == "__main__":
    main()
