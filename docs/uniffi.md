# Embed TheMatrix in another program

For native C11 and C++17 integration without Python or manual UniFFI serialization, use the [high-level C/C++ SDK](C_sdk.md).

Start with [a disposable Python worker](#python), [C](#c) or [C++](#c-host). For Kotlin and Swift see the [mobile SDK](sdk.md). The same Rust library owns the runtime, profile locks, Matrix client and P2P worker.

| Task | Contract |
| --- | --- |
| Open a profile and observe lifecycle changes | [Engine](#engine) |
| Sign in, choose a room, share a file or change routing | [Matrix actions](#matrix-actions) |
| Find providers, transfer bytes and manage peers | [Network](#network) |
| Interpret return values and recover | [Records](#records) and [errors](#errors) |
| Exercise synthetic workloads in a dedicated build | [Stress hooks](#stress-hooks) |

## Build on Linux

From the repository root with the project's Rust toolchain, Cargo, native build prerequisites and Python 3, generate bindings from the exact library you will load. These commands follow [host CI](../.github/workflows/ffi.yml). Regenerate after changes even when the two API version numbers stay unchanged. Keep generated files and native binaries together in an application-controlled directory.

```bash
cargo build --locked -p thematrix-ffi --lib
cargo run --locked -p thematrix-ffi --features bindgen --bin thematrix-bindgen -- \
  generate --no-format --language python --language swift \
  --out-dir target/bindings target/debug/libthematrix_ffi.so
cp target/debug/libthematrix_ffi.so target/bindings/
export PYTHONPATH="$PWD/target/bindings"
python3 crates/thematrix-ffi/tests/bindings_smoke.py
```

## Python

Save as `target/bindings/matrix_demo.py` and run `python3 target/bindings/matrix_demo.py`. Choose a free listener port. This starts real networking without Matrix sign-in. A fresh profile can legitimately report zero connections. The temporary directory is deleted after shutdown. For a persistent identity, reuse private directories and protect the profile key.

```python
import asyncio
import tempfile
from pathlib import Path
import thematrix_ffi as sdk

async def probe(root, port):
    if (sdk.engine_api_version(), sdk.network_api_version()) != (2, 1):
        raise RuntimeError("Unsupported TheMatrix SDK")
    engine = sdk.Engine(str(root / "state"), str(root / "files"), port)
    try:
        initial = engine.status()
        await engine.resume()
        current = await engine.wait_for_change(initial.revision)
        if current.phase != sdk.EnginePhase.RUNNING:
            raise RuntimeError("Worker unavailable")
        network = await engine.network()
        return network.snapshot().connections
    finally:
        await engine.shutdown()

def count(port):
    with tempfile.TemporaryDirectory() as directory:
        return asyncio.run(probe(Path(directory).resolve(), port))

if __name__ == "__main__":
    print(count(4001))
```

In a host with a running asyncio loop, await `probe` directly. Keep the profile alive until shutdown. To use Matrix, insert this helper before `resume` on a persistent, suspended Engine. Supply the same key from protected storage on every launch. This example restores an existing session and explicitly joins a user-selected room. For first login use the Connect arguments below. For a reconnect without joining, use RestoreRoom.

```python
async def select_room(engine, key, server, room_id):
    await engine.unlock_identity(key)
    await engine.matrix_command(sdk.MatrixAction.CONNECT(server, "", "", True))
    return await engine.matrix_command(sdk.MatrixAction.JOIN_ROOM(room_id))
```

## C

The repository supplies generated Python bindings and a low-level UniFFI header. The following standalone C and C++ hosts embed CPython to call the Python example in process. Both require the module above, its generated binding, the exported PYTHONPATH and matching CPython 3.10+ development files. Run each on a thread allowed to block. These programs own interpreter startup and shutdown. In an existing Python host, follow its interpreter and GIL lifecycle instead.

Save as `probe.c`. Run `cc -std=c11 probe.c $(python3-config --embed --cflags --ldflags) -o probe-c && ./probe-c`.

```c
#include <Python.h>
#include <stdio.h>

int main(void) {
    Py_Initialize();
    PyObject *module = PyImport_ImportModule("matrix_demo");
    PyObject *value = module ? PyObject_CallMethod(module, "count", "i", 4001) : NULL;
    unsigned long long connections = value ? PyLong_AsUnsignedLongLong(value) : 0;
    int failed = PyErr_Occurred() != NULL;
    if (failed) PyErr_Print();
    else printf("%llu connections\n", connections);
    Py_XDECREF(value);
    Py_XDECREF(module);
    return Py_FinalizeEx() < 0 || failed;
}
```

## C++ host

Save as `probe.cpp`. Run `c++ -std=c++17 probe.cpp $(python3-config --embed --cflags --ldflags) -o probe-cpp && ./probe-cpp`. Scoped references release the result and module before the interpreter exits.

```cpp
#include <Python.h>
#include <iostream>
#include <memory>

static bool probe() {
    using Ref = std::unique_ptr<PyObject, decltype(&Py_DecRef)>;
    Ref module(PyImport_ImportModule("matrix_demo"), Py_DecRef);
    if (!module) return false;
    Ref value(PyObject_CallMethod(module.get(), "count", "i", 4001), Py_DecRef);
    if (!value) return false;
    auto connections = PyLong_AsUnsignedLongLong(value.get());
    if (PyErr_Occurred()) return false;
    std::cout << connections << " connections\n";
    return true;
}

int main() {
    Py_Initialize();
    bool ok = probe();
    if (!ok) PyErr_Print();
    return Py_FinalizeEx() < 0 || !ok;
}
```

### Native ABI without Python

For another language runtime, inspect the generated `TheMatrixEngineFFI.h` and [ABI caller](../crates/thematrix-ffi/src/stress_core.rs). The header describes a specific build. Match its contract version and checksums. Do not declare ordinary C strings or C structs in place of serialized UniFFI values. Use the generated binding as the encoding reference. Check RustCallStatus before lifting results, release owned Rust buffers with the matching library function, clone handles for consuming calls and free each owned reference once. Async calls return future handles. Register a wake callback, poll again when notified, complete once when ready and free the future even on cancellation. Keep callback state alive through the last notification. The [symbol check](../scripts/mobile/check-exports.py) distinguishes application calls from generated memory and future helpers.

For a small direct C or C++ link test, save this as `versions.c`. It uses only synchronous scalar calls. Run it as a short-lived process. On native failure it exits immediately, leaving process teardown to reclaim any error buffer. A long-lived client must lift and release errors as described above.

```c
#ifdef __cplusplus
extern "C" {
#endif
#include "TheMatrixEngineFFI.h"
#ifdef __cplusplus
}
#endif

int main(void) {
    RustCallStatus status = {0};
    uint32_t engine = uniffi_thematrix_ffi_fn_func_engine_api_version(&status);
    if (status.code != 0 || engine != 2) return 1;
    uint32_t network = uniffi_thematrix_ffi_fn_func_network_api_version(&status);
    return status.code != 0 || network != 1;
}
```

```bash
headers=$(dirname "$(find target/bindings -name TheMatrixEngineFFI.h -print -quit)")
cc -I"$headers" versions.c -Ltarget/debug -lthematrix_ffi -o versions-c
c++ -std=c++17 -I"$headers" -x c++ versions.c -Ltarget/debug -lthematrix_ffi -o versions-cpp
LD_LIBRARY_PATH="$PWD/target/debug" ./versions-c
LD_LIBRARY_PATH="$PWD/target/debug" ./versions-cpp
```

## Engine

Signatures use Python method names and positional order. `str` is UTF-8, limits count bytes, `uN` is unsigned from zero through 2^N − 1, `bool` is true or false, `T?` allows absence, `[T]` is a list and `void` means success without a payload. Await every entry marked async. All Engine operations except the version queries and status can raise [EngineError](#errors).

| Call | Result | Input and effect |
| --- | --- | --- |
| `engine_api_version()` | u32 | Expect 2 before constructing an Engine. |
| `network_api_version()` | u32 | Expect 1 before using Network. |
| `Engine(data_dir: str, downloads_dir: str, port: u16)` | Engine | Rust constructor `new`. Use separate absolute private writable directories, neither nested nor aliased, no symlinks or parent traversal. Port 1–65535. Acquires exclusive leases and starts suspended. |
| `unlock_identity(profile_key: bytes)` async | void | Suspended and disconnected. Use a dedicated persistent random 32-byte secret. Opens or migrates the identity. Back up securely before migration. Never log keys or credentials. |
| `configure_relay_only(enabled: bool)` async | void | Suspended. True selects relayed peer routes, allowing direct relay control. False restores direct-first routing. Survives suspension on this handle. |
| `matrix_command(action: MatrixAction)` async | MatrixView | Submit one typed [action](#matrix-actions) to the serialized controller. |
| `resume()` async | EngineSnapshot | Start offline or after online room selection. Startup alone gives no reachability guarantee. |
| `network()` async | Network | Requires running worker. Acquire again after every restart. |
| `verified_download(transfer_id: str)` async | str? | Running. Pass an incoming ID of 1–512 bytes. Rechecks receipt and file digest. Only use the returned leaf under downloads_dir. Absence means no verified copy. |
| `status()` | EngineStatus | Read latest lifecycle state without waiting. |
| `wait_for_change(revision: u64)` async | EngineStatus | Pass the last observed revision. Returns immediately if different or terminal. Feed the returned revision into the next wait. |
| `suspend()` async | void | Stop networking and sync, retaining leases and room membership. Restore session and reselect room for online restart. |
| `shutdown()` async | void | Terminal. Bypasses the queue. Repeated callers share the outcome. Await before reopening paths, then release handles. |

The lifecycle hook delivers the latest state. Intermediate revisions can coalesce or wrap. Stop waiting at Closed or ShutdownFailed. Cancel unused waits to release permits. There are four runtime slots per process, eight queued commands and eight observers per Engine. Poll Network snapshots separately at a bounded interval. Cancelling a foreign future can leave submitted work running. Reconcile state before replaying a send, invite or transfer.

## Matrix actions

Pass one variant to `matrix_command`. Names below follow [the Rust enum](../crates/thematrix-ffi/src/matrix.rs). Python uses upper snake case, including `sdk.MatrixAction.REFRESH_TIMELINE()`. Android must [initialize TLS](sdk.md#matrix-control-plane-additive-engine-v2) before Connect.

| Action | Preconditions and effect |
| --- | --- |
| `Connect(homeserver: str, username: str, password: str, restore: bool)` | Unlock first while suspended. HTTPS URL up to 2048 bytes, no embedded credentials, query or fragment. False uses an existing login (username up to 1024 bytes, password up to 16384). True uses the saved server and two empty strings. Returns room choices. After a failed attempt use a fresh Engine for intentional offline startup. |
| `CreateRoom()` | Connected, suspended, no room selected. Create and select an encrypted room. |
| `JoinRoom(room_id: str)` | Same state. Explicitly join by Matrix room ID or alias. Resume after successful selection. |
| `RestoreRoom(hint: str)` | Same state. Lowercase SHA-256 hex of UTF-8 account ID, one zero byte, then UTF-8 room ID. Checks joined membership and encryption without joining. |
| `Snapshot()` | Connected. Read account and rooms, plus available active room state. Check snapshot_available before interpreting missing members. |
| `RefreshTimeline()` | Running online. Merge only user ID, room ID, timeline and availability. Other fields are defaults. |
| `Send(body: str)` | Running online. Supply nonblank chat text up to 16384 bytes. Retain drafts until confirmed. |
| `Authorize(user_id: str)` | Running online. Save local sender trust for a full Matrix ID such as `@alice:example.org`. Membership still applies. |
| `Invite(user_id: str)` | Running online. Authorize and invite the Matrix account. Check notice. A pending invitation grants no P2P membership. |
| `AutoDownload(enabled: bool)` | Running online. Enable or disable automatic downloads. |
| `Share(room_id: str, filename: str, size: u64)` | Running online. Exact selected room and staged file byte count. Publishes an encrypted offer. Delivery requires a separate transfer. |
| `ExportRoster()` | Running online. Read private v1 participant text from roster in this response only. |
| `InviteRoster(contents: str)` | Running online. Review exported text first. Maximum 256 KiB and 1–64 distinct other accounts. Inspect notice for partial failures. |
| `Bootstrap(address: str)` | Running online or offline. Queue a valid libp2p multiaddress up to 2048 bytes. |
| `RelayOnly(enabled: bool)` | Running online or offline. Apply routing now and on future resumes of this Engine. |
| `RelayServer(enabled: bool)` | Running online or offline. Toggle relay admission until suspension. Existing circuits can drain. Check Network snapshot for local state. |
| `GoOffline()` | Running online. Detach Matrix while retaining P2P, cached authorization and seeds. Clear account UI. Reconnect with a fresh Engine. |
| `QuitRoom(room_id: str)` | Confirm exact running room with user. Stops worker and attempts withdrawal and leave. Inspect notice, close handle and recheck membership on failure. |

For Share, create a private `data_dir/outgoing` directory. Stage a regular file directly inside it, without symlinks or hard links. Pass a trimmed leaf of 1–240 bytes excluding dot, double dot, slashes, backslashes, colons and control characters. Keep it unchanged until Rust finishes, then clean up. See [room cleanup and routing details](sdk.md#room-documents-and-routing).

## Network

Use the handle from the current worker. Every method can raise NetworkError. At most eight async calls may be in flight per handle. IDs are opaque strings. Copy transfer IDs (1–512 bytes) from the catalogue or local rows, peer IDs from provider or block lists and digests from Seed. Never substitute Matrix account IDs for libp2p peer IDs.

For every offset page start at zero, advance by the number returned and stop below 64 rows. Deduplicate by ID across changing snapshots and restart after mutations. Local transfers use a different cursor.

| Call | Result | Input and effect |
| --- | --- | --- |
| `snapshot()` | RemoteRecipient | `transfer_id: str`, `filename: str`, `recipient_peer_id: str`, `completed_bytes: u64`, `total_bytes: u64`, `complete: bool` (recipient report, not a local receipt) |
| NetworkSnapshot | Current local identity, relay admission, connections and inventory size. |
| `last_discovery_route_count()` | u32? | Absent before a confirmed Matrix announcement, zero for admission only, otherwise the last published route count. Does not measure current reachability. |
| `refresh()` async | void | Request room inventory. Responses can arrive later. |
| `catalogue(offset: u32)` | [CatalogueEntry] | Page remote offers with untrusted display names. |
| `transfer_ids(offset: u32)` | [str] | Page inventory IDs alone. |
| `seed(transfer_id: str)` | Seed | Resolve one unambiguous current offer. |
| `discover(transfer_id: str, digest: str)` async | void | Queue Kademlia discovery for the exact offer and SHA-256. |
| `providers(transfer_id: str)` | [str] | Latest discovered peers. Empty while pending or unknown. |
| `download(transfer_id: str, digest: str, provider: str)` async | void | Queue download with exact Seed.sha256 and one Seed.providers peer. Requires matching active room and authorization. |
| `progress(transfer_id: str)` | Progress? | Read retained incoming state. Absence gives no proof of completion. |
| `cancel(transfer_id: str)` async | bool | True if cancellation took effect. Recheck progress if completion raced it. |
| `seeding(transfer_id: str)` | bool | Is this worker serving the file? |
| `stop_seeding(transfer_id: str)` async | bool | True if a local seed was removed. Leaves downloaded file on disk. |
| `local_transfers(after: str)` | [LocalTransfer] | Start with empty string. Pass last returned ID as exclusive cursor (up to 512 bytes). Sorted pages of up to 64, stop on short page. |
| `local_transfer(transfer_id: str)` | LocalTransfer? | Absent when neither progress nor a local seed exists. |
| `peer_state(peer_id: str)` | PeerState | Inspect connection, local block and relay path. |
| `blocked_peers(offset: u32)` | [str] | Page sorted locally blocked IDs including peers without offers. |
| `connected_peers(offset: u32)` | [str] | Up to 64 actual connected peer IDs, sorted, independent of room announcement metadata. |
| `remote_recipients(offset: u32)` | [RemoteRecipient] | Up to 64 recipient reports, newest first; existing bounded 200-record cache. |
| `set_blocked(peer_id: str, blocked: bool)` async | void | True blocks a remote peer. False removes the block. Self-block is rejected. Unblocking alone cannot establish trust. |

After the user selects an offer, queue it and check for a verified file separately. Use a host deadline for polling. If it expires, decide whether to cancel explicitly.

```python
async def queue_selected(network, transfer_id):
    offer = network.seed(transfer_id)
    if not offer.providers:
        await network.discover(transfer_id, offer.sha256)
        return False  # Refresh and reselect after discovery.
    await network.download(transfer_id, offer.sha256, offer.providers[0])
    return True

async def installed(engine, network, transfer_id):
    state = network.progress(transfer_id)
    if state and state.failed:
        raise RuntimeError("Download failed")
    if state and state.complete:
        return await engine.verified_download(transfer_id)
    return None
```

## Records

These are snapshots. Byte counts use u64. Treat remote text as untrusted and render it as plain text.

| Type | Fields |
| --- | --- |
| EngineStatus | `revision: u64`, `phase: EnginePhase` |
| EngineSnapshot | `peer_id: str`, `relay_server_enabled: bool` at startup |
| NetworkSnapshot | `peer_id: str`, `relay_server: bool`, `connections: u64`, `inventory_entries: u64` |
| CatalogueEntry | `transfer_id: str`, `filename: str`, `size: u64` |
| Seed | `sha256: str`, `size: u64`, `providers: [str]` |
| Progress | `completed: u64`, `total: u64`, `complete: bool`, `failed: bool` |
| LocalTransfer | `transfer_id: str`, `phase: LocalPhase?` (can be absent for seed alone), `completed: u64`, `total: u64`, `seeding: bool` |
| PeerState | `connected: bool`, `blocked: bool`, `relayed: bool` |
| MatrixView | `user_id: str`, `room_id: str?`, `rooms: [MatrixRoom]`, `rooms_total: u64`, `members: [MatrixMember]`, `members_total: u64`, `timeline: [MatrixMessage]`, `snapshot_available: bool`, `auto_download: bool`, `notice: str`, `roster: str?` |
| MatrixRoom | `room_id: str`, `invited: bool` |
| MatrixMember | `user_id: str`, `display_name: str`, `membership: str`, `trusted: bool`, `presence: str` |
| MatrixMessage | `event_id: str`, `sender: str`, `body: str`, `file: bool` |

Matrix lists contain up to 256 rooms and 256 members. Compare totals to list lengths. The timeline holds up to 50 recent messages. Notice is display text. Avoid branching on its wording.

- **EnginePhase** includes Suspended, Starting, Running, Suspending, Failed, Closing, Closed and ShutdownFailed.
- **LocalPhase** includes Preparing, Discovering, DiscoveryFailed, Transferring, Available, Unavailable, FallbackPending, Offered, Complete, Failed and Cancelled.

## Errors

Handle typed variants at the await or read site, for example `except sdk.NetworkError.UnknownSeed:` in Python. Avoid logging request payloads.

| Family | Variants | Recovery |
| --- | --- | --- |
| EngineError | InvalidOptions, StorageUnavailable | Check lengths, paths, key access and storage permissions. Preserve existing encrypted data. |
| EngineError | RuntimeUnavailable, StartFailed | Check resources, Android TLS setup and listener conflicts. Read status before retry. |
| EngineError | Busy, NotRunning | Release conflicting leases or reduce concurrency. Resume before requesting worker services. |
| EngineError | Closed, ShutdownFailed | Discard closed handles. Investigate failed cleanup before reusing paths. |
| EngineError | MatrixRestoreRequired, MatrixNoSession | Explicitly restore an existing session or request first login if none exists. |
| EngineError | MatrixSessionUnavailable, MatrixClientFailed | Check protected storage, profile key and encrypted client store. |
| EngineError | MatrixLoginRejected, MatrixTransportFailed, MatrixSyncFailed | Respectively check account credentials, HTTPS connectivity, or token validity and initial sync. |
| EngineError | MatrixRejected | Recheck action state, arguments, room encryption and membership. Details may be redacted. |
| NetworkError | Stopped, Busy | Reacquire after resume or wait for an async slot. |
| NetworkError | UnknownSeed, Rejected | Refresh missing, ambiguous or changed offers. Check room, trust, block policy and worker state before retrying. |

## Stress hooks

Only builds with `stress-core` expose these 22 calls. Use a dedicated test process and disposable profiles. Follow the [reference driver](../crates/thematrix-ffi/src/stress_core.rs) and [soak setup](large-swarm-stress.md#stress-core-through-uniffi). Calls are synchronous unless marked async. StressError.Busy indicates contention, Closed indicates a missing session or expired token and Failed indicates a scenario or configuration error. Abort on failure and always close an opened session. Failed steps cannot be replayed.

| Call in driver order | Result | Contract |
| --- | --- | --- |
| `stress_open(check: bool)` | str | Read environment settings, reserve the singleton session and return core version. True selects the reduced check. |
| `stress_directory()` | void | Full run only. Exercise directory scale before startup. |
| `stress_start()` | void | Start live workers. |
| `stress_signed_room()` | void | Establish signed room state. |
| `stress_reservations()` | void | Exercise relay reservations. |
| `stress_seed()` | void | Prepare the source offer. |
| `stress_workload()` | Workload | Read `peers: [str]`, `relays: [u32]` (indices), `consumers: u32`, `transfer_id: str`, `digest: str`, `bytes: u64`. |
| `stress_network(index: u32)` | Network | Zero-based live worker index in peers. Use ordinary Network reads and commands to prepare clients. |
| `stress_inventory()` | void | Validate inventory, then queue SDK downloads using the workload. |
| `stress_download()` | void | Run transfer checks, then verify consumer progress. |
| `stress_checkpoint()` | Checkpoint | Stop the chosen worker. Construct Engine once with returned `data: str`, `downloads: str`, `port: u16`. Compare resumed identity to `peer_id: str`, suspend and shut down. |
| `stress_restart()` | void | Rejoin checkpoint peer. Reacquire Network, check identity and exercise block/unblock. |
| `stress_membership()` | void | Full run only. Exercise membership churn. |
| `stress_circuit()` | void | Full run only. Exercise forced relay recovery. |
| `stress_soak()` | void | Drive the configured soak and service instructions concurrently. |
| `stress_finish()` | void | Complete final checks. |
| `stress_close()` | void | Release session and workers even after a failed stage. |

Run membership, circuit, soak and focused scenarios on a separate thread while a client services instructions. See [service and drive](../crates/thematrix-ffi/src/stress_core.rs) for the exact action dispatch and deadlines.

| Hook | Result | Contract |
| --- | --- | --- |
| `stress_next()` | Instruction? | Wait up to about 200 ms for a pending request. Absence means poll again while the scenario runs. Fields are `token: u64`, `index: u32`, `action: str`, `peer: str`, `transfer: str`, `digest: str`, `bytes: u64`. Interpret payload by action. |
| `stress_actor(token: u64)` | Network | Use the current instruction token after dequeue and before reply. |
| `stress_manual(network: Network, transfer: str, digest: str)` async | void | Pass actor and exact instruction offer ID and SHA-256 for manual download. Raises NetworkError. |
| `stress_reply(token: u64, response: bool?)` | void | Reply exactly once with the action result. Absence signals failure. Discard token. |
| `stress_focused(case: u8)` | void | Standalone regression selector. 0 bind conflict, 1 QUIC restart, 2 inventory recovery, 3 forced relay, 4 Kademlia lifecycle, 5 room edges, 6 partial progress, 7 consumer selection, 8 sparse inventory, 9 relay assignment, 10 mobile discovery. Other values fail. |

The live telemetry extension is additive to Network v1. It preserves the existing protocol IDs and v2/v3/v4 transfer formats. Regenerate Kotlin, Swift and Python bindings with the matching library. Connected peer and recipient report pages are live, not atomic across page boundaries; both reads reject stale worker handles. A reported completion is not authorization to export an unverified local file.
