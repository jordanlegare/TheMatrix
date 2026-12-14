# TheMatrix Qt Desktop

An additional native Linux and Windows x86-64 desktop frontend, written in C++20 and Qt 6 Quick/QML, using the production [C/C++ SDK](C_sdk.md). It does not replace Iced, Ratatui, Android, iOS or the relay binary. No independent networking or crypto is implemented in C++.

## Install on Debian 13 (trixie)

From a checked-out repository, as your normal desktop user:

```bash
bash script/compile_c_desktop.sh --check
bash script/compile_c_desktop.sh
```

The first command is a read-only prerequisite check and returns nonzero if anything is missing. The second asks before using sudo to install missing APT packages and before provisioning the repository's minimum Rust version via the official rustup installer if needed. Use --yes for explicit noninteractive consent, or --build-only to compile without installing the app. The canonical script is scripts/compile_c_desktop.sh; the singular script path is a forwarding launcher. By default the installer builds both platforms. On Linux it builds the locked Rust workspace FFI library, compiles C++20 with CMake/Ninja, runs an offscreen UI smoke check, and installs the executable and its matching shared library under ~/.local/opt/thematrix-qt. Windows compilation and packaging use an isolated cross-toolchain as described below. It creates a launcher in ~/.local/share/applications and a symlink in ~/.local/bin. It never runs Cargo or CMake as root and does not alter existing Iced profiles. Set THEMATRIX_BUILD_JOBS=4 if the machine has sufficient RAM; default 2 to limit peak compilation resources.

Launch from the desktop menu or run:

```bash
~/.local/bin/thematrix-qt
```

A graphical session and an available, unlocked Secret Service (such as GNOME Keyring or a compatible provider) are required for profile access. The installer installs the keyring packages but cannot unlock an end user's keyring. Do not delete the keyring entry, state directory or downloads when upgrading. Back up protected storage and the OS keyring through the OS-supported procedure. This is a separate profile, not an Iced identity migration. Passwords are not written to settings. Qt/SDK buffers may transiently contain credentials during sign-in; do not capture process dumps of authenticated sessions.

Manual Linux build on another supported distribution (Qt >= 6.4 and libsecret development/runtime dependencies installed):

```bash
cargo build --locked --release -p thematrix-ffi --lib
cmake -S apps/desktop-qt -B target/desktop-qt -G Ninja -DCMAKE_BUILD_TYPE=Release \
  -DTHEMATRIX_LIBRARY="$PWD/target/release/libthematrix_ffi.so"
cmake --build target/desktop-qt --parallel 2
./target/desktop-qt/thematrix-qt
```

The Qt modules include Quick, Controls, Layouts, Dialogs, Templates, Window and QML Workerscript/Models. Distribution and module licensing, including applicable Qt LGPL requirements, must be reviewed before shipping binary packages. Windows x86-64 is cross-compiled and packaged using the procedure below. macOS packaging is not implemented.

## Automatically cross-compile Windows x64 from Debian 13

The standard command builds **both** Linux and Windows. Windows defaults to a single statically linked EXE. It provisions the official Rust `x86_64-pc-windows-gnu` standard library and, after consent, builds the pinned MXE static MinGW-w64 Qt 6 SDK (Qt 6.12.1 at the pinned recipe revision) with matching native Qt host tools. No Windows VM is required for compilation. It never links Linux Qt libraries into the Windows executable.

```bash
bash script/compile_c_desktop.sh --yes
# Windows only (no Linux build or installation):
bash script/compile_c_desktop.sh --windows-only --yes
# Linux only:
bash script/compile_c_desktop.sh --linux-only
# Read-only Windows prerequisite check:
bash script/compile_c_desktop.sh --windows-only --check
# Optional dynamically linked portable ZIP instead of the standalone EXE:
bash script/compile_c_desktop.sh --windows-only --windows-shared --yes
```

The initial MXE build compiles the toolchain and Qt dependencies from source and requires substantial disk space and resources. Separate static/shared caches are retained below `${XDG_CACHE_HOME:-$HOME/.cache}/thematrix`; later executions reuse the selected cache. Set `THEMATRIX_MXE_ROOT` to an already provisioned matching MXE SDK (static for the default mode, shared for the optional ZIP). The path must contain no whitespace. The default host is Debian 13 x86-64. `THEMATRIX_BUILD_JOBS` controls build concurrency. `--build-only` still builds the selected targets but skips Linux installation.

Default output (relative to the repository; honor `CARGO_TARGET_DIR` if set):

```text
target/dist/TheMatrix-Qt-Windows-x86_64.exe
target/dist/TheMatrix-Qt-Windows-x86_64.exe.sha256
target/dist/TheMatrix-Qt-Windows-x86_64.exe.build-info.txt
```

The EXE embeds the production Rust static library, Qt libraries, Windows platform plugin, QML modules, Fusion style and MinGW runtime. The Rust compiler supplies the native static library link list; Qt's CMake module/import scanner registers required static plugins. The PE check rejects non-x86-64 files, missing import tables and any imported DLL outside the Windows system allowlist. Windows 10/11 x64 system libraries, OS services, drivers, and network access remain external. No separately installed Qt or Rust runtime is intended. The PE check is not a substitute for launching the application on clean Windows, because dynamically loaded components may not appear in the import table.

For the optional shared mode, extract `target/dist/TheMatrix-Qt-Windows-x86_64.zip` and run `TheMatrix-Qt.exe` with its bundled DLLs, plugins and QML directories intact. The shared-mode verifier recursively resolves imported DLLs including QML plugins.

The executable is unsigned (no Authenticode signing or installer). **Static redistribution has additional licensing obligations.** Qt's LGPLv3 requires the recipient to be able to relink against modified Qt, and requires applicable notices, license texts and corresponding source/materials; GPL or a commercial license may apply instead. The repository's application license does not waive the Qt/runtime licenses. Keep the exact source/toolchain/build provenance and supply the required relinking materials and licenses before redistribution; see [Qt open-source obligations](https://www.qt.io/development/open-source-lgpl-obligations). The checksum/build-info are not a complete redistribution compliance bundle.

On Windows, the identity key is generated using the operating system's BCrypt randomness and stored in the current user's Windows Credential Manager. The app uses the current user's LocalAppData, retains the same protected profile format, and refuses to create a new key when the existing identity's credential is missing. Linux Secret Service remains unchanged. Keep the Windows credential and profile together during backup/restore; copying a Linux profile does not migrate its credential. Default ACLs of the user's LocalAppData must be preserved.

The Linux GUI CI runs packaging regression fixtures (including rejection of external imports in standalone mode). The separate native Windows GNU/Qt workflow compiles and runs the shared GUI smoke test. Full static Debian MXE compilation, isolated Windows execution, credential restoration and online interoperability remain acceptance gates requiring observed successful execution.

## Workspace

The desktop uses a compact horizontal navigation bar, context-specific action areas, and a conversation-first layout with optional People panel. Ctrl+1 through Ctrl+4 switch workspaces; Ctrl+Enter sends the current message. If a draft changes during a pending send, it is preserved. Room creation/join/restore and participant invitation/authorization are in focused dialogs; leaving the room remains explicit. Full identifiers remain available in detail views or tooltips instead of forcing rows to overflow.

The Transfers workspace separates Available files, My transfers, and Recipients. Select a live offer before discovery/download; only a provider listed by the inspected offer is eligible for download. Select a local transfer to reveal state-appropriate Cancel, Stop seeding and Save verified copy actions. Remote progress is read-only. Known file names are shown from the current catalogue; otherwise a real transfer ID is displayed. No new provider, filename or transfer state is fabricated.

Settings groups Account & session, Startup & connectivity, Files & privacy, and Advanced network & lifecycle. The settings cards flow into one column below 1300 pixels and scroll vertically rather than forcing horizontal overflow. Startup settings are locked while a profile is open, live network policy remains separate, and trusted bootstrap addition is confirmed. The minimum logical window size is 960 × 660. Existing protected profile, SDK, authorization, routing and shutdown behavior are unchanged.


| Panel | Production behavior |
| --- | --- |
| Conversation | Protected Matrix login/restore, joined/invited room selector, explicit encrypted room creation/join/restore/leave, selectable plain-text messages, drafts cleared only on successful send, staged file sharing with room confirmation, members search, trust/invite and roster import/export. |
| Live swarm | Current connected peer count, inventory, relay admission, last confirmed discovery route count, direct/relayed local links, peer ID inspection and block/unblock, bounded connection history. No fabricated remote links or implied internet reachability. |
| Transfers | Searchable file catalogue, exact ID/digest/provider selection, discovery and retry, local progress, cancellation, stop seeding, verified export, recipient-reported progress distinct from local receipt verification. |
| Settings | Protected profile, port, explicit offline mode, direct-first/relay-only selection, relay admission, auto-download, bootstrap, detach Matrix, offline suspend/resume and redacted diagnostic export. |

The frontend references the 33 shared production calls and 18 Matrix action variants and selects the additive native `tm_engine_new_desktop` constructor. The connected-peer and recipient-progress operations are shared with the generated UniFFI interface. Android and TUI use the same production telemetry; no network wire change is needed. C++ RAII owns SDK handles; one worker thread serializes potentially blocking SDK commands. The main UI thread uses a stable property map and keyed list models, not wholesale replacement of QML models. Network totals are sampled every 2.5 seconds; detailed peer and transfer reads are scoped to their visible tabs, chat timeline reads are limited to eight seconds, and full room snapshots to thirty seconds. Background reads do not toggle command busy state; one foreground command can queue behind one outstanding poll. Polling skips file/confirmation dialogs. Provider choice is retained by peer ID, and scroll position and drafts are preserved on unrelated refreshes.

## Parity and limitations

Iced is retained. This is the first Qt frontend over the protected SDK lifecycle, not verified full desktop parity. Qt now selects an explicit protected desktop worker profile, using the same public-address discovery, UPnP, AutoNAT, direct-first routing, and Kademlia promotion mechanisms as Iced. Mobile defaults remain unchanged. Relay serving still requires explicit opt-in; public reachability depends on the router, firewall, NAT, and authorized peer routes. Torrent intake (requires a separately managed tracker session and authorized teardown), desktop account/device verification, complete relay directory/health diagnostics, native notification and tray integration, comprehensive timeline/media previews, and Iced profile migration are not implemented. No data is synthesized to conceal these gaps. File messages show an offer marker and use the transfer catalogue rather than displaying unverified content. The star diagram displays up to 32 real connected/inspected peers; the SDK page size is 64 and the UI reads up to 256 records per view. Pages are live snapshots, not atomic inventories. Recipient progress is the bounded existing cache and may be stale; the receiving side still performs actual verification. No global network graph is inferred.

## Verification

```bash
cargo build --locked -p thematrix-ffi --lib
bash scripts/test-c-sdk.sh --no-build
bash scripts/test-qt-desktop.sh
```

The native SDK test invokes production entry points on real disposable profiles, including the new paged reads and stale-handle rejection. The Qt test checks source-level coverage of the C++ methods and Matrix action variants, compiles against the same shared library, and visits all four pages and all three transfer contexts offscreen at 960×660, 1440×900 and 1920×1080, with representative populated fixtures and the optional People panel, checking named control bounds and failing on QML warnings. It also verifies persistent list rows, a draft and selected provider through telemetry changes. Fixture data never starts a real network session. Existing host binding/stress checks remain enabled. This does not replace real GUI interaction, online Matrix sign-in, file exchange across Iced and Qt, or hardware rendering tests. Those acceptance gates, Debian installer execution, visual inspection and resource benchmarks remain open until measured.

## Disconnect and direct-network troubleshooting

- **Disconnect** (including window close): stop the Rust swarm, attempt the signed P2P withdrawal, clear callbacks, pause Matrix sync/key workers and stores, and release the SDK profile lease. Keep room membership and the protected session for restore. This matches the Android protected-session lifecycle, not the legacy Iced/TUI exit behavior that explicitly leaves the Matrix room.
- **Quit room**: stop the worker and explicitly leave the selected Matrix room. Use this when membership withdrawal is intended.
- **Detach Matrix**: retain the authorized cached P2P overlay but stop Matrix sync; this is not a full network disconnect.
- A failed shutdown clears stale live rows and disables reconnection until process restart. The local shutdown acknowledgement does not prove that a remote homeserver received the signed withdrawal or that the router removed its mapping; both are best-effort in the existing shared production core. Owned finite mapping leases can expire even when removal fails.

A Running phase with zero connections and relayOnly=false means the worker started with a direct-first preference, not that a remote direct route exists. Verify the same encrypted room, signed/trusted peers, listen port, and TCP/UDP reachability. Offline mode requires cached authorized peers or manually trusted bootstrap multiaddresses. The redacted diagnostic JSON now includes the desktop profile, port, authentication/room state, last confirmed publication route count and bounded observed direct/relay counts. Null publication count means no confirmed Matrix send; zero indicates admission-only, not an advertised dial route.

Validate the real C++ desktop networking path locally or in CI:

```bash
bash scripts/test-qt-p2p.sh
bash scripts/test-qt-desktop.sh
```

The first uses disposable protected profiles and real workers, tests direct connectivity using TCP and QUIC loopback bootstrap addresses, stops and restarts a worker with its original key and port, checks stale handles and observes disconnect/reconnection at the remote peer. It exercises the desktop startup profile (including public-address lookup and best-effort temporary UPnP mappings), but does not certify Internet NAT traversal, actual online Matrix room interoperability, remote withdrawal delivery, or the precise underlying transport selected after peer identification. The GUI test also verifies keyed row identity and draft/provider preservation using offscreen fixtures. Build and live-router/device checks remain required.
