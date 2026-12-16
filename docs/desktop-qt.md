# TheMatrix Qt Desktop

An additional native Linux and Windows x64 desktop frontend, written in C++20 and Qt 6 Quick/QML, using the production [C/C++ SDK](C_sdk.md). It does not replace Iced, Ratatui, Android, iOS or the relay binary. No independent networking or crypto is implemented in C++.

## Install on Debian 13 (trixie)

From a checked-out repository, as your normal desktop user:

```bash
bash script/compile_c_desktop.sh --linux-only --check
bash script/compile_c_desktop.sh --linux-only
```

The first command is a read-only prerequisite check and returns nonzero if anything is missing. The second asks before using sudo to install missing APT packages and before provisioning the repository's minimum Rust version via the official rustup installer if needed. Use --yes for explicit noninteractive consent, or --build-only to compile without installing the app. The canonical script is scripts/compile_c_desktop.sh; the singular script path is a forwarding launcher. The installer builds the locked Rust workspace FFI library, compiles C++20 with CMake/Ninja, runs an offscreen UI smoke check, and installs the executable and its matching shared library under ~/.local/opt/thematrix-qt. It creates a launcher in ~/.local/share/applications and a symlink in ~/.local/bin. It never runs Cargo or CMake as root and does not alter existing Iced profiles. Set THEMATRIX_BUILD_JOBS=4 if the machine has sufficient RAM; default 2 to limit peak compilation resources.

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

The Qt modules include Quick, Controls, Layouts, Dialogs, Templates, Window and QML Workerscript/Models. Distribution and module licensing, including applicable Qt LGPL requirements, must be reviewed before shipping binary packages. Windows builds are produced natively on GitHub Actions as described below. macOS packaging is not implemented.

## Windows x64 release (native GitHub Actions)

Windows is built with the Visual Studio x64 MSVC compiler and the official precompiled shared Qt 6.8.3 MSVC 2022 SDK on a Windows runner. The production Rust `thematrix_ffi.dll` uses an isolated size-oriented `release-windows` Cargo profile; existing Linux release and stress configurations are unchanged. C++ links the Rust C ABI import library and shared Qt libraries. There is no MXE build, MinGW cross-toolchain, or static Qt compilation on Debian.

The workflow verifies the native C ABI export list, uses `windeployqt` to collect required QML imports/plugins and Qt DLLs, includes the app-local Microsoft runtime, and compresses the deployment with Inno Setup. The deployed executable and installed application run the full GUI smoke test with the Qt SDK removed from PATH; the installer is also uninstalled on the disposable CI runner. The installer log reports the actual GUI EXE, Rust DLL and compressed installer sizes. These tests do not prove full online interoperability or performance equivalence with Linux.

### Build from Debian

Authenticate GitHub CLI once (repository write/Actions dispatch permission required):

```bash
sudo apt-get install gh
gh auth login --hostname github.com
```

After the workflow is merged into the default branch, check out and push the exact source commit you want to build:

```bash
# Build Linux locally, then request and retrieve the native Windows installer.
bash script/compile_c_desktop.sh --yes
# Request only Windows; no Linux Qt/Rust build is required.
bash script/compile_c_desktop.sh --windows-only --yes
# Preserve the previous local-only Linux behavior.
bash script/compile_c_desktop.sh --linux-only
# Read-only check for the Windows dispatch prerequisites.
bash script/compile_c_desktop.sh --windows-only --check
```

The helper requires a named branch with clean tracked changes and an exact matching pushed commit in the original repository. It dispatches the workflow with a unique request identifier, matches both that identifier and the commit SHA, waits for success and downloads the named artifact. SHA-256 is checked before replacing any local installer. A failed or cancelled run does not produce a new installer. GitHub authentication is interactive on first use; `--yes` does not grant or bypass account permissions. GitHub Actions availability, runner quota and internet access are required.

Default output:

```text
target/dist/thematrix-qt-1.1.2-windows-x86_64-setup.exe
target/dist/thematrix-qt-1.1.2-windows-x86_64-setup.exe.sha256
```

The version comes from Cargo.toml. `CARGO_TARGET_DIR` changes the local artifact destination. `--build-only` skips Linux installation but still requests Windows if selected. If you prefer the GitHub UI, use Actions → Qt Windows desktop release → Run workflow, then download the `release-windows-qt-x86_64` artifact. GitHub's artifact transport may be a ZIP; its content is a single installer EXE and checksum, not a portable DLL ZIP. The existing tagged-release pipeline also publishes the installer alongside the existing Linux/Windows application packages.

### Install on Windows 10/11 x64

The Qt Windows edition uses the approved isometric panda eating bamboo artwork. The transparent 256px PNG and multi-resolution ICO (16, 20, 24, 32, 40, 48, 64, 96, 128 and 256px) are checked in under `apps/desktop-qt/assets/`. CMake embeds the native ICO as PE resource 101 and the Qt PNG in the application; the same artwork appears in Explorer, the window/taskbar, the Inno Setup executable, and installed shortcuts. No separate icon file or network retrieval is required at runtime. Windows smoke tests load the actual executable icon resource, and CI validates the ICO asset structure. Linux and other frontend branding are unchanged.

Run the compressed setup executable; the installer extracts the application and required DLLs into the current user's LocalAppData Programs directory and adds a Start Menu shortcut. No separate Qt SDK or Rust installation is required. The GUI EXE is dynamically linked and cannot be moved alone; the single setup EXE is the distribution unit. The installer is not Authenticode-signed. Windows may show a SmartScreen warning. No automatic elevation or release signing has been introduced.

The Windows profile uses the current user's LocalAppData and Windows Credential Manager, with OS-generated BCrypt key material. Existing protected identity data cannot silently regenerate a missing credential. Preserve the Windows credential and profile together; uninstalling does not erase the data directory. Linux continues to use Secret Service. Qt source/license notices are included in the installer; downstream distribution must satisfy the applicable Qt LGPL/GPL/commercial and third-party runtime requirements. The size-oriented Rust profile must be benchmarked before claiming equivalent stress/crypto throughput.

### Native developer build on Windows

With Visual Studio x64 developer environment, Qt 6.8.3 MSVC SDK, Rust MSVC target, CMake/Ninja, Perl and Inno Setup 6 installed:

```powershell
rustup target add x86_64-pc-windows-msvc
./scripts/build-qt-windows.ps1 -QtRoot C:/Qt/6.8.3/msvc2022_64
```

The CI workflow provisions these prerequisites on the native runner. It creates `dist/thematrix-qt-<version>-windows-x86_64-setup.exe`. The first successful CI build and clean Windows runtime/credential/online interoperability validation are required before marking this port verified.

## Workspace

Use Ctrl+1 through Ctrl+4 for Chat, Swarm, Files and Settings. In Chat, filter rooms by ID or press Ctrl+F to search the loaded messages by sender or text. Search runs locally and ignores case. Escape in the message search or Done restores the conversation. The composer grows as you type. Ctrl+Enter sends the current message. If a draft changes during a pending send, it is preserved. Room creation/join/restore and participant invitation/authorization are in focused dialogs; leaving the room remains explicit. Full identifiers remain available in detail views or tooltips instead of forcing rows to overflow.

The Files workspace separates Available files, My transfers and Recipients. Use Ctrl+F in Available files to search by filename or transfer ID. File badges describe filename extensions only. Check the authenticated digest in Download details. Room files in wide chat layouts and View file offers on file messages open the same catalogue. Select a live offer before discovery/download; only a provider listed by the inspected offer is eligible for download. Select a local transfer to reveal state-appropriate Cancel, Stop seeding and Save verified copy actions. Remote progress is read-only. Local downloads and seeds retain their display names even when absent from the room catalogue. “Filename unavailable” indicates missing metadata. Transfer IDs remain available in details.

Open **Swarm → Seeded files** to see names and sizes advertised by peers in the active room. Refresh requests updated inventory. Select a file to inspect providers and its authenticated digest in Files. The view shows up to 256 offers and indicates when more may exist. Use **Files → My transfers** to check what this device is seeding.

Settings groups Account & session, Startup & connectivity, Files & privacy, and Advanced network & lifecycle. The settings cards flow into one column below 1120 pixels and scroll vertically rather than forcing horizontal overflow. Startup settings are locked while a profile is open, live network policy remains separate, and trusted bootstrap addition is confirmed. The minimum logical window size is 960 × 660. Existing protected profile, SDK, authorization, routing and shutdown behavior are unchanged.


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
