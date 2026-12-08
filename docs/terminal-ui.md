# Terminal interface

TheMatrix can be launched with the existing desktop frontend or the optional Ratatui chat interface.

## Launch modes

- `thematrix` launches the Iced desktop application.
- `thematrix --tui` launches the Ratatui terminal interface.
- `thematrix --offline-service` starts the cached offline P2P worker without a UI, until `Ctrl+C`.
- `thematrix --help` prints command-line usage.

Desktop and TUI modes load the same executable-adjacent `config.toml`, use the same local Matrix SDK session and crypto store, and share the same Matrix and libp2p controllers, download state, provider inventory, peer identity, and encrypted provider snapshots. `--offline-service` uses the cached local application data without starting a Matrix session or UI; it restores the P2P worker and runs until `Ctrl+C`, but cannot publish Matrix announcements or perform Matrix fallback. Do not run it beside another TheMatrix process using the same data directory and listen port.

## Build

Build both frontends (the default):

```sh
cargo build --release
```

Build a terminal-only binary without compiling or linking Iced, its renderer, or the desktop file-dialog dependency:

```sh
cargo build --release --no-default-features --features tui
```

Run the terminal-only binary with:

```sh
./target/release/thematrix --tui
```

The normal default-feature build continues to launch Iced when no switch is supplied. `--tui` chooses Ratatui at process startup; it does not spawn a second process or use a reduced networking implementation.

## Navigation

The terminal interface is organized as a chat workspace with contextual action menus:

- `Tab` / `Shift+Tab` cycles Chat, Room, Transfers, Swarm, Network, Activity, and Settings.
- `Up` / `Down` moves through the current menu. The selected row remains visible as long menus scroll, including Swarm inventories with hundreds of files.
- `Page Up` / `Page Down` scrolls the current content pane; `Home` returns to the top.
- `Enter` activates the selected item. In the Swarm menu, move to a `Seed:` entry and press Enter to select it. The same live seed is also listed in the Transfers menu as `Live room seed:` when it has no matching Matrix room offer, so `Download selected offer via P2P` and `Retry selected P2P download` work from either tab.
- In file/path prompts, `Tab` completes matching paths, shows ambiguous matches, and cycles through them; `Shift+Tab` cycles backwards. Directory matches include a trailing `/`, so another `Tab` completes inside that directory. `~/`, relative paths, absolute paths, spaces, and hidden-file prefixes are supported.
- `Esc` cancels text entry or a confirmation; `y` confirms and `n` cancels.
- `Ctrl+C` requests a clean shutdown.

The Chat view contains the recent encrypted room timeline, message composer, and room-member list. Text-entry actions accept paths and Matrix IDs directly, replacing desktop file pickers in a console environment. Path fields have filesystem-aware Tab completion rather than relying on shell expansion.

## Available workflows

The action menus expose Matrix login/session restoration, private encrypted room creation and joining, encrypted chat, sender authorization and invitations, file sharing, auto-download preferences, room participant roster import/export, transfer progress and cancellation, failed-download retry, stopping a seed, live room-scoped swarm inventory and manual P2P downloads, peer health and block controls, bootstrap multiaddresses, relay-server selection, and diagnostics export.

Live swarm inventory is populated by authenticated libp2p seed-inventory requests to peers currently authorized in the selected Matrix room. A peer reports encrypted snapshots currently registered with its local file-serving worker. Kademlia provider publication is a supplementary wider-discovery path, not a prerequisite for direct room inventory. The inventory is scoped to the currently selected room by the peers advertising the seeds, not by the historical room recorded in a file offer: a participant can seed a file that was originally advertised in another room session, and any member of the current room can download that live seed even when no matching file offer exists in current Matrix chat history. Such entries appear in both the Swarm tab and the regular Transfers menu / Iced Downloads view. The download request is explicitly attached to the current room, and the worker rechecks the room ID, advertising peer membership, and block list before requesting chunks. A file disappears when its provider stops seeding or leaves the selected room. The visible list is reconciled immediately when room peer announcements or withdrawals arrive, and refreshed every 15 seconds while the Swarm tab is open. Each listed seed shows the corresponding room account and libp2p Peer ID.

The Transfers tab reports progress from both the Matrix packet receiver and the libp2p worker. The effective output directory is shown in the Transfers and Swarm tabs. Verified plaintext downloads are installed in the OS/XDG Downloads directory under `TheMatrix/`; if that directory is unavailable, the application falls back to `~/Downloads/TheMatrix/` and finally to its application-data directory. A locally reported downloaded seed now includes the exact plaintext path, or explicitly says when only an encrypted provider snapshot is available. The encrypted serving snapshot is stored separately under the application-data directory and is not the user-facing downloaded file.

Enabling automatic downloads replays the selected room's existing file offers so files shared before the setting was enabled are also queued; new offers continue to be queued as they arrive.

Relay mode is selected for the next P2P worker start. Other runtime configuration remains governed by `config.toml`.

## Terminal behavior

The TUI uses the alternate screen and raw keyboard input while running, and restores the caller's terminal on normal exit or an error. It does not require a graphical display server. A terminal must support the alternate screen and standard cursor/key events.
