#include "thematrix.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void expect(tm_result r, int code, const char *fragment, const char *label) {
    int ok = r.code == code && (code == TM_OK ? r.json != NULL : r.json == NULL);
    if (fragment) ok = ok && r.json && strstr(r.json, fragment);
    if (!ok) {
        fprintf(stderr, "FAILED %s: expected %d, got %d\n", label, code, r.code);
        tm_result_free(r);
        exit(1);
    }
    tm_result_free(r);
    printf("PASS %s\n", label);
}
#define CHECK(call, code, fragment) expect((call), (code), (fragment), #call)

int main(int argc, char **argv) {
    if (argc != 4 || tm_c_sdk_version() != 1 ||
        tm_engine_api_version() != 2 || tm_network_api_version() != 1) return 1;
    uint16_t port = (uint16_t)strtoul(argv[3], NULL, 10);
    tm_engine *e = NULL;
    tm_network *n = NULL;
    CHECK(tm_engine_new(argv[1], argv[2], 0, &e), TM_ENGINE_INVALID_OPTIONS, NULL);
    CHECK(tm_engine_status(NULL), TM_INVALID_ARGUMENT, NULL);
    CHECK(tm_engine_new(argv[1], argv[2], port, &e), TM_OK, "null");
    CHECK(tm_engine_status(e), TM_OK, "Suspended");
    CHECK(tm_engine_network(e, &n), TM_ENGINE_NOT_RUNNING, NULL);
    uint8_t key[32] = {0}; /* disposable smoke profile only */
    CHECK(tm_engine_unlock_identity(e, key, 31), TM_INVALID_ARGUMENT, NULL);
    CHECK(tm_engine_unlock_identity(e, key, sizeof key), TM_OK, "null");
    CHECK(tm_engine_configure_relay_only(e, 1), TM_OK, "null");
    tm_matrix_action a = {0};
    a.kind = TM_MATRIX_SNAPSHOT;
    CHECK(tm_engine_matrix_command(e, &a), TM_ENGINE_MATRIX_REJECTED, NULL);
    a.kind = 999;
    CHECK(tm_engine_matrix_command(e, &a), TM_INVALID_ARGUMENT, NULL);
    CHECK(tm_engine_resume(e), TM_OK, "peer_id");
    CHECK(tm_engine_wait_for_change(e, 0), TM_OK, "Running");
    CHECK(tm_engine_network(e, &n), TM_OK, "null");
    tm_result s = tm_network_snapshot(n);
    if (s.code || !s.json) return 1;
    /* Peer IDs contain only base58 characters; isolate this one scalar. */
    const char *start = strstr(s.json, "\"peer_id\":\"");
    if (!start) return 1;
    start += strlen("\"peer_id\":\"");
    const char *end = strchr(start, '"');
    char peer[256];
    if (!end || end == start || (size_t)(end-start) >= sizeof peer) return 1;
    memcpy(peer, start, (size_t)(end-start));
    peer[end-start] = '\0';
    tm_result_free(s);
    CHECK(tm_network_peer_state(n, peer), TM_OK, "\"blocked\":false");
    CHECK(tm_network_connected_peers(n, 0), TM_OK, "[]");
    CHECK(tm_network_remote_recipients(n, 0), TM_OK, "[]");
    CHECK(tm_network_blocked_peers(n, 0), TM_OK, "[]");
    CHECK(tm_network_set_blocked(n, peer, 1), TM_NETWORK_REJECTED, NULL);
    CHECK(tm_network_last_discovery_route_count(n), TM_OK, "null");
    CHECK(tm_network_refresh(n), TM_OK, "null");
    CHECK(tm_network_catalogue(n, 0), TM_OK, "[]");
    CHECK(tm_network_transfer_ids(n, 0), TM_OK, "[]");
    CHECK(tm_network_seed(n, "absent"), TM_NETWORK_UNKNOWN_SEED, NULL);
    CHECK(tm_network_discover(n, "absent", "invalid"), TM_NETWORK_UNKNOWN_SEED, NULL);
    CHECK(tm_network_download(n, "absent", "invalid", "invalid"), TM_NETWORK_UNKNOWN_SEED, NULL);
    CHECK(tm_network_providers(n, "absent"), TM_OK, "[]");
    CHECK(tm_network_progress(n, "absent"), TM_OK, "null");
    CHECK(tm_network_local_transfers(n, ""), TM_OK, "[]");
    CHECK(tm_network_local_transfer(n, "absent"), TM_OK, "null");
    CHECK(tm_network_seeding(n, "absent"), TM_OK, "false");
    CHECK(tm_network_cancel(n, "absent"), TM_OK, "false");
    CHECK(tm_network_stop_seeding(n, "absent"), TM_OK, "false");
    CHECK(tm_engine_verified_download(e, "absent"), TM_OK, "null");
    a.kind = TM_MATRIX_RELAY_ONLY; a.flag = 0;
    CHECK(tm_engine_matrix_command(e, &a), TM_OK, "\"room_id\":null");
    a.kind = TM_MATRIX_RELAY_SERVER; a.flag = 1;
    CHECK(tm_engine_matrix_command(e, &a), TM_OK, "notice");
    CHECK(tm_network_snapshot(n), TM_OK, "\"relay_server\":true");
    a.flag = 0;
    CHECK(tm_engine_matrix_command(e, &a), TM_OK, "notice");
    CHECK(tm_engine_suspend(e), TM_OK, "null");
    CHECK(tm_network_snapshot(n), TM_NETWORK_STOPPED, NULL);
    CHECK(tm_network_connected_peers(n, 0), TM_NETWORK_STOPPED, NULL);
    CHECK(tm_network_remote_recipients(n, 0), TM_NETWORK_STOPPED, NULL);
    tm_network_free(n); n = NULL;
    CHECK(tm_engine_resume(e), TM_OK, peer);
    CHECK(tm_engine_network(e, &n), TM_OK, "null");
    tm_network_free(n);
    CHECK(tm_engine_shutdown(e), TM_OK, "null");
    CHECK(tm_engine_status(e), TM_OK, "Closed");
    CHECK(tm_engine_resume(e), TM_ENGINE_CLOSED, NULL);
    CHECK(tm_engine_shutdown(e), TM_OK, "null");
    tm_engine_free(e); e = NULL;
    CHECK(tm_engine_new(argv[1], argv[2], port, &e), TM_OK, "null");
    CHECK(tm_engine_unlock_identity(e, key, sizeof key), TM_OK, "null");
    CHECK(tm_engine_resume(e), TM_OK, peer);
    CHECK(tm_engine_shutdown(e), TM_OK, "null");
    tm_engine_free(e);
    puts("PASS all 31 production call entry points (C)");
    return 0;
}
