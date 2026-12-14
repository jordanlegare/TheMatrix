/* Native C11 ABI v1. See docs/C_sdk.md for ownership and threading. */
#ifndef THEMATRIX_SDK_H
#define THEMATRIX_SDK_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif

typedef struct tm_engine tm_engine;
typedef struct tm_network tm_network;
typedef struct tm_result {
    int32_t code;
    char *json; /* owned UTF-8 JSON on success; NULL on failure */
} tm_result;

enum tm_error {
    TM_OK = 0, TM_INVALID_ARGUMENT = 1, TM_PANIC = 2, TM_INTERNAL = 3,
    TM_ENGINE_INVALID_OPTIONS = 100,
    TM_ENGINE_RUNTIME_UNAVAILABLE = 101,
    TM_ENGINE_BUSY = 102,
    TM_ENGINE_CLOSED = 103,
    TM_ENGINE_START_FAILED = 104,
    TM_ENGINE_SHUTDOWN_FAILED = 105,
    TM_ENGINE_STORAGE_UNAVAILABLE = 106,
    TM_ENGINE_NOT_RUNNING = 107,
    TM_ENGINE_MATRIX_REJECTED = 108,
    TM_ENGINE_MATRIX_SESSION_UNAVAILABLE = 109,
    TM_ENGINE_MATRIX_RESTORE_REQUIRED = 110,
    TM_ENGINE_MATRIX_NO_SESSION = 111,
    TM_ENGINE_MATRIX_CLIENT_FAILED = 112,
    TM_ENGINE_MATRIX_LOGIN_REJECTED = 113,
    TM_ENGINE_MATRIX_TRANSPORT_FAILED = 114,
    TM_ENGINE_MATRIX_SYNC_FAILED = 115,
    TM_NETWORK_STOPPED = 200,
    TM_NETWORK_UNKNOWN_SEED = 201,
    TM_NETWORK_REJECTED = 202,
    TM_NETWORK_BUSY = 203,
};
enum tm_matrix_kind {
    TM_MATRIX_CONNECT = 1,
    TM_MATRIX_CREATE_ROOM = 2,
    TM_MATRIX_JOIN_ROOM = 3,
    TM_MATRIX_SNAPSHOT = 4,
    TM_MATRIX_SEND = 5,
    TM_MATRIX_AUTHORIZE = 6,
    TM_MATRIX_INVITE = 7,
    TM_MATRIX_AUTO_DOWNLOAD = 8,
    TM_MATRIX_SHARE = 9,
    TM_MATRIX_EXPORT_ROSTER = 10,
    TM_MATRIX_INVITE_ROSTER = 11,
    TM_MATRIX_BOOTSTRAP = 12,
    TM_MATRIX_RELAY_ONLY = 13,
    TM_MATRIX_GO_OFFLINE = 14,
    TM_MATRIX_REFRESH_TIMELINE = 15,
    TM_MATRIX_RELAY_SERVER = 16,
    TM_MATRIX_QUIT_ROOM = 17,
    TM_MATRIX_RESTORE_ROOM = 18,
};
typedef struct tm_matrix_action {
    uint32_t kind;
    const char *homeserver;
    const char *username;
    const char *password;
    const char *room_id;
    const char *body;
    const char *user_id;
    const char *filename;
    const char *contents;
    const char *address;
    const char *hint;
    uint8_t flag; /* restore or enabled: 0/1 */
    uint64_t size;
} tm_matrix_action;

uint32_t tm_c_sdk_version(void);
uint32_t tm_engine_api_version(void);
uint32_t tm_network_api_version(void);
void tm_result_free(tm_result result);
void tm_engine_free(tm_engine *handle);
void tm_network_free(tm_network *handle);
/* Explicit desktop NAT discovery and protected profile. Unlock before resume. */
tm_result tm_engine_new_desktop(const char *data_dir, const char *downloads_dir, uint16_t port, tm_engine **out);
tm_result tm_engine_new(const char *data_dir, const char *downloads_dir, uint16_t port, tm_engine **out);
tm_result tm_engine_network(const tm_engine *handle, tm_network **out);
tm_result tm_engine_unlock_identity(const tm_engine *handle, const uint8_t *key, size_t length);
tm_result tm_engine_configure_relay_only(const tm_engine *handle, uint8_t enabled);
tm_result tm_engine_matrix_command(const tm_engine *handle, const tm_matrix_action *action);
tm_result tm_engine_verified_download(const tm_engine *handle, const char *transfer_id);
tm_result tm_engine_resume(const tm_engine *handle);
tm_result tm_engine_suspend(const tm_engine *handle);
tm_result tm_engine_shutdown(const tm_engine *handle);
tm_result tm_engine_status(const tm_engine *handle);
tm_result tm_engine_wait_for_change(const tm_engine *handle, uint64_t revision);
tm_result tm_network_last_discovery_route_count(const tm_network *handle);
tm_result tm_network_snapshot(const tm_network *handle);
tm_result tm_network_refresh(const tm_network *handle);
tm_result tm_network_catalogue(const tm_network *handle, uint32_t offset);
tm_result tm_network_transfer_ids(const tm_network *handle, uint32_t offset);
tm_result tm_network_seed(const tm_network *handle, const char *transfer_id);
tm_result tm_network_download(const tm_network *handle, const char *transfer_id, const char *digest, const char *provider);
tm_result tm_network_discover(const tm_network *handle, const char *transfer_id, const char *digest);
tm_result tm_network_providers(const tm_network *handle, const char *transfer_id);
tm_result tm_network_seeding(const tm_network *handle, const char *transfer_id);
tm_result tm_network_cancel(const tm_network *handle, const char *transfer_id);
tm_result tm_network_stop_seeding(const tm_network *handle, const char *transfer_id);
tm_result tm_network_local_transfers(const tm_network *handle, const char *after);
tm_result tm_network_local_transfer(const tm_network *handle, const char *transfer_id);
tm_result tm_network_progress(const tm_network *handle, const char *transfer_id);
tm_result tm_network_peer_state(const tm_network *handle, const char *peer_id);
tm_result tm_network_remote_recipients(const tm_network *handle, uint32_t offset);
tm_result tm_network_connected_peers(const tm_network *handle, uint32_t offset);
tm_result tm_network_blocked_peers(const tm_network *handle, uint32_t offset);
tm_result tm_network_set_blocked(const tm_network *handle, const char *peer_id, uint8_t blocked);
#ifdef __cplusplus
}
#endif
#endif
