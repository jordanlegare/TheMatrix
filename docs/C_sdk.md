# TheMatrix native C / C++ SDK

Use TheMatrix's production Rust engine directly in a C11 or C++17 application. No Python interpreter, separate daemon, GUI, or generated UniFFI buffer manipulation is required. The [C ABI](../sdk/c/include/thematrix.h) and [C++ RAII header](../sdk/c/include/thematrix.hpp) are checked in. The shared library exports the native adapter and the existing UniFFI ABI side by side.

The adapter calls the exact Rust methods annotated for UniFFI export in [Engine](../crates/thematrix-ffi/src/lib.rs) and [Network](../crates/thematrix-ffi/src/network.rs), rather than calling the generated, serialized UniFFI C ABI. All authorization, Matrix, P2P, cryptographic, transfer and storage behavior remains in Rust. This is not a new network implementation. The [UniFFI contract](uniffi.md) is authoritative for argument limits, preconditions, records and error semantics. Developer-only stress hooks are intentionally excluded.

## Build and link (Linux)

Install the repository's Rust toolchain and native build prerequisites, plus a C11/C++17 compiler. From the root:

```bash
cargo build --locked -p thematrix-ffi --lib
# C
cc -std=c11 -Isdk/c/include example.c -Ltarget/debug -lthematrix_ffi -o example
# C++
c++ -std=c++17 -Isdk/c/include example.cpp -Ltarget/debug -lthematrix_ffi -o example-cpp
LD_LIBRARY_PATH="$PWD/target/debug" ./example /absolute/private/state /absolute/private/downloads
```

Distribute the matching header(s) and shared library from the same build. Use cargo build --release for optimized builds and change the link and runtime library directories to target/release. Linux is the host test target. Windows and macOS native packaging/linking have not been validated; do not assume a static library or import library is packaged for your platform.

Check tm_c_sdk_version() == 1, tm_engine_api_version() == 2 and tm_network_api_version() == 1. The C ABI version is independent of the underlying Engine/Network versions and application release. Rebuild together after upgrading.

## C quick start

Save as example.c. Supply separate private absolute paths and choose a free nonzero TCP/UDP port. This is an offline test profile, not Matrix sign-in.

```c
#include "thematrix.h"
#include <stdio.h>

static int check(tm_result r) {
    int code = r.code;
    if (code) fprintf(stderr, "TheMatrix error %d\n", code);
    else if (r.json) puts(r.json);
    tm_result_free(r);
    return code;
}
int main(int argc, char **argv) {
    if (argc != 3 || tm_c_sdk_version() != 1 ||
        tm_engine_api_version() != 2 || tm_network_api_version() != 1)
        return 1;
    tm_engine *engine = NULL;
    tm_network *network = NULL;
    int failed = check(tm_engine_new(argv[1], argv[2], 4001, &engine));
    if (!failed) failed = check(tm_engine_resume(engine));
    if (!failed) failed = check(tm_engine_network(engine, &network));
    if (!failed) failed = check(tm_network_snapshot(network));
    tm_network_free(network);
    if (engine) {
        int stopped = check(tm_engine_shutdown(engine));
        if (stopped) failed = stopped;
    }
    tm_engine_free(engine);
    return failed != 0;
}
```

## C++ quick start

Save as example.cpp. The header provides move-only Engine and Network classes, RAII ownership and Error::code. Explicitly call shutdown to observe errors; the Engine destructor also attempts shutdown and discards its result. Destruction and move assignment can block.

```cpp
#include "thematrix.hpp"
#include <iostream>

int main(int argc, char **argv) {
    if (argc != 3 || tm_c_sdk_version() != 1 ||
        tm_engine_api_version() != 2 || tm_network_api_version() != 1)
        return 1;
    try {
        thematrix::Engine engine(argv[1], argv[2], 4001);
        engine.resume();
        auto network = engine.network();
        std::cout << network.snapshot() << '\n';
        engine.shutdown();
        return 0;
    } catch (const thematrix::Error &e) {
        std::cerr << e.what() << '\n';
        return 1;
    }
}
```

## Ownership, types and threading

- All C calls except version queries and the free functions return tm_result. Check code first. TM_OK is zero. On success json points to owned NUL-terminated UTF-8 JSON, including the literal null for void or absent optional values. On failure json is NULL. Release every result exactly once with tm_result_free, even on error. Do not use free(), modify the string, or use it after freeing. Copy data you need to retain.
- Initialize handle outputs to NULL before calling constructors or engine_network. Free the handle once with its matching function. Explicitly shut down the Engine before freeing it. Network handles belong to one worker generation; free and reacquire after suspension. Null handle frees are safe.
- Text inputs are valid NUL-terminated UTF-8, no embedded NUL, at most 256 KiB, and subject to tighter core limits. Only required action fields are read. Boolean inputs are uint8_t 0 or 1. The key input must point to exactly 32 bytes. The caller owns input memory; the adapter copies it before submitting work. Do not log credentials, keys or returned private room metadata.
- A valid handle may be used from multiple host threads, subject to core command/observer limits. Do not free it while any call is active. Calls are synchronous at this ABI: run potentially blocking operations away from the UI thread, especially Matrix commands and wait_for_change. The adapter drives futures on a temporary current-thread executor while the engine retains its existing dedicated runtime. No native cancellation token is provided; use a separate host thread to observe shutdown or issue explicit transfer cancellation. Never kill a thread executing Rust.
- Results use the exact snake_case record fields in the [UniFFI records reference](uniffi.md#records). Optional values are JSON null; enum values are strings such as "Running" and "Complete". Lists are JSON arrays; integers are JSON numbers. Use a parser that preserves uint64_t precision for byte counts and revisions. Do not parse arbitrary remote JSON with string searching. Filenames and chat text are untrusted. C++ methods return std::string containing the same JSON, or throw Error with the numeric code.

## Production API

All C calls below have the tm_ prefix. The C++ Engine and Network expose matching method names without the engine_/network_ prefixes. The C++ constructors and network() return owned objects rather than output pointers.

| C entry point | Parameters after handle | JSON result |
| --- | --- | --- |
| engine_api_version / network_api_version | none (no handle) | Direct uint32_t, not JSON |
| engine_new | data_dir, downloads_dir, port, &engine (no handle) | null |
| engine_unlock_identity | key, length | null |
| engine_configure_relay_only | enabled | null |
| engine_matrix_command | pointer to tm_matrix_action | MatrixView |
| engine_verified_download | transfer_id | string or null |
| engine_network | &network | null |
| engine_resume | none | EngineSnapshot |
| engine_suspend / engine_shutdown | none | null |
| engine_status | none | EngineStatus |
| engine_wait_for_change | revision | EngineStatus |
| network_snapshot | none | NetworkSnapshot |
| network_last_discovery_route_count | none | number or null |
| network_refresh | none | null |
| network_catalogue | offset | CatalogueEntry array |
| network_transfer_ids | offset | string array |
| network_seed | transfer_id | Seed |
| network_discover | transfer_id, digest | null |
| network_providers | transfer_id | string array |
| network_download | transfer_id, digest, provider | null |
| network_progress | transfer_id | Progress or null |
| network_cancel | transfer_id | boolean |
| network_seeding | transfer_id | boolean |
| network_stop_seeding | transfer_id | boolean |
| network_local_transfers | after | LocalTransfer array |
| network_local_transfer | transfer_id | LocalTransfer or null |
| network_peer_state | peer_id | PeerState |
| network_blocked_peers | offset | string array |
| network_set_blocked | peer_id, blocked | null |

Both native local transfer calls include a display-only `filename` string in each LocalTransfer JSON object. It can be empty. Use `transfer_id` for commands and verified_download for export. The mobile UniFFI record is unchanged.

See [Engine](uniffi.md#engine) and [Network](uniffi.md#network) for detailed preconditions and recovery. Offsets are uint32_t; start at zero and advance by returned count (64 maximum per page). For local transfers use the last ID as exclusive cursor. Download requires an authorized current seed, its exact digest and a valid provider; only verified completion and verified_download establish a usable installed file.

## Matrix actions

Zero-initialize tm_matrix_action and set kind plus the required fields. Call engine_matrix_command. In C++ pass its address to engine.matrix_command. All action results use MatrixView. Follow the [full Matrix action contract](uniffi.md#matrix-actions), including room selection and protected profile requirements.

| kind (TM_MATRIX_ prefix) | Required fields |
| --- | --- |
| CONNECT | homeserver, username, password, flag (restore) |
| CREATE_ROOM | none |
| JOIN_ROOM | room_id |
| SNAPSHOT | none |
| SEND | body |
| AUTHORIZE | user_id |
| INVITE | user_id |
| AUTO_DOWNLOAD | flag |
| SHARE | room_id, filename, size |
| EXPORT_ROSTER | none |
| INVITE_ROSTER | contents |
| BOOTSTRAP | address |
| RELAY_ONLY | flag |
| GO_OFFLINE | none |
| REFRESH_TIMELINE | none |
| RELAY_SERVER | flag |
| QUIT_ROOM | room_id |
| RESTORE_ROOM | hint |

For production sign-in, call unlock_identity with a dedicated persistent random key from OS-protected storage while suspended. Use CONNECT with an HTTPS homeserver and existing account; restore uses the same server, empty strings for username/password and flag=1. Select an encrypted room before resume. For example, after successful login, to explicitly join:

```c
tm_matrix_action join = {0};
join.kind = TM_MATRIX_JOIN_ROOM;
join.room_id = "!selected:example.org";
tm_result result = tm_engine_matrix_command(engine, &join);
/* Check result.code, parse the MatrixView on success, then release. */
tm_result_free(result);
```

For sharing, stage the file inside the private outgoing directory as specified in the UniFFI guide. Pass a leaf name, exact byte count and selected room. Do not bypass the existing authorization checks.

## Error handling

The stable numeric constants are in the C header. TM_INVALID_ARGUMENT (1) denotes an adapter-level invalid input (null required pointer, invalid UTF-8, invalid flag or key length); TM_PANIC (2) catches Rust unwinding panics at the adapter boundary, and TM_INTERNAL (3) indicates an adapter runtime or serialization error. Abort-on-panic builds, invalid foreign pointers and allocation failure are not recoverable by this contract. Engine errors occupy 100–115, Network errors 200–203; each maps to the corresponding [typed UniFFI variant](uniffi.md#errors). Compare constants, not error text. A panic or internal failure is a reason to stop and inspect state, not blindly replay a side-effecting command.

## Tests

```bash
bash scripts/test-c-sdk.sh
```

The Linux script builds the production shared library, compiles and links independent C11 and C++17 programs with strict warnings, verifies exported symbols, and runs the programs with disposable profiles and TCP/UDP ports under deadlines. It checks all 33 production entry points in C (including expected typed rejections), protected identity restoration, stale worker handles, relay mode, relay admission, shutdown and C++ ownership. Python 3 is only a test-tool dependency (symbol and port checks), not an SDK runtime requirement. Existing host UniFFI and stress-core tests remain unchanged.

This is host smoke coverage, not proof of all successful Matrix actions, a real multi-peer encrypted transfer from C/C++, every error outcome, Windows/macOS packaging or long-duration soak. The existing UniFFI and production-path stress suites cover additional outcomes. Native C/C++ live online interoperability and non-Linux host validation remain open.

## Native desktop extensions

The Qt frontend uses two additive native ABI calls that now also have typed UniFFI equivalents. Android and Swift use regenerated bindings for the same Rust methods:

| Call | Parameters after Network | Result |
| --- | --- | --- |
| `tm_network_connected_peers` / C++ `connected_peers` | `offset: uint32_t` | Up to 64 connected libp2p peer IDs, sorted. |
| `tm_network_remote_recipients` / C++ `remote_recipients` | `offset: uint32_t` | Up to 64 retained recipient progress records, newest first, from the existing 200-record cache. |

Recipient records contain `transfer_id`, `filename`, `recipient_peer_id`, `completed_bytes`, `total_bytes`, and `complete`. They represent recipient-reported progress, not a local verification receipt. Both reads require a running worker, and live pages can change between requests. Regenerate/rebuild the native library and headers together. See [Qt Desktop](desktop-qt.md).

### Explicit protected desktop constructor

`tm_engine_new_desktop(data_dir, downloads_dir, port, out)` selects the protected desktop NAT/discovery lifecycle; unlock the identity before resume. C++ callers select `Engine::Profile::Desktop` as the optional fourth constructor argument. The existing `tm_engine_new` and generated UniFFI constructor retain their existing mobile behavior. The additive ABI symbol does not change the wire protocol or existing call signatures. Shutdown retains Matrix membership and the protected profile, while QuitRoom explicitly leaves. See [Qt desktop troubleshooting](desktop-qt.md#disconnect-and-direct-network-troubleshooting).
