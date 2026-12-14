// C++17 move-only RAII interface. Results are UTF-8 JSON strings.
#ifndef THEMATRIX_SDK_HPP
#define THEMATRIX_SDK_HPP
#include "thematrix.h"
#include <memory>
#include <stdexcept>
#include <string>
#include <utility>

namespace thematrix {
class Error : public std::runtime_error {
public:
    const int32_t code;
    explicit Error(int32_t c) : std::runtime_error("TheMatrix error " + std::to_string(c)), code(c) {}
};
namespace detail {
    struct Result {
        tm_result raw;
        explicit Result(tm_result r) : raw(r) {}
        Result(const Result&) = delete;
        Result& operator=(const Result&) = delete;
        ~Result() { tm_result_free(raw); }
    };
    inline std::string check(tm_result raw) {
        Result r(raw);
        if (r.raw.code != TM_OK) throw Error(r.raw.code);
        if (!r.raw.json) throw Error(TM_INTERNAL);
        return std::string(r.raw.json);
    }
    struct EngineFree {
        void operator()(tm_engine *p) const noexcept {
            if (p) { tm_result_free(tm_engine_shutdown(p)); tm_engine_free(p); }
        }
    };
}
class Engine;
class Network {
    friend class Engine;
    std::unique_ptr<tm_network, decltype(&tm_network_free)> handle_{nullptr, tm_network_free};
    explicit Network(tm_network *p) : handle_(p, tm_network_free) {}
public:
    Network(Network&&) noexcept = default;
    Network& operator=(Network&&) noexcept = default;
    std::string last_discovery_route_count() const { return detail::check(tm_network_last_discovery_route_count(handle_.get())); }
    std::string snapshot() const { return detail::check(tm_network_snapshot(handle_.get())); }
    std::string refresh() const { return detail::check(tm_network_refresh(handle_.get())); }
    std::string catalogue(uint32_t offset) const { return detail::check(tm_network_catalogue(handle_.get(), offset)); }
    std::string transfer_ids(uint32_t offset) const { return detail::check(tm_network_transfer_ids(handle_.get(), offset)); }
    std::string seed(const char *transfer_id) const { return detail::check(tm_network_seed(handle_.get(), transfer_id)); }
    std::string download(const char *transfer_id, const char *digest, const char *provider) const { return detail::check(tm_network_download(handle_.get(), transfer_id, digest, provider)); }
    std::string discover(const char *transfer_id, const char *digest) const { return detail::check(tm_network_discover(handle_.get(), transfer_id, digest)); }
    std::string providers(const char *transfer_id) const { return detail::check(tm_network_providers(handle_.get(), transfer_id)); }
    std::string seeding(const char *transfer_id) const { return detail::check(tm_network_seeding(handle_.get(), transfer_id)); }
    std::string cancel(const char *transfer_id) const { return detail::check(tm_network_cancel(handle_.get(), transfer_id)); }
    std::string stop_seeding(const char *transfer_id) const { return detail::check(tm_network_stop_seeding(handle_.get(), transfer_id)); }
    std::string local_transfers(const char *after) const { return detail::check(tm_network_local_transfers(handle_.get(), after)); }
    std::string local_transfer(const char *transfer_id) const { return detail::check(tm_network_local_transfer(handle_.get(), transfer_id)); }
    std::string progress(const char *transfer_id) const { return detail::check(tm_network_progress(handle_.get(), transfer_id)); }
    std::string peer_state(const char *peer_id) const { return detail::check(tm_network_peer_state(handle_.get(), peer_id)); }
    std::string remote_recipients(uint32_t offset) const { return detail::check(tm_network_remote_recipients(handle_.get(), offset)); }
    std::string connected_peers(uint32_t offset) const { return detail::check(tm_network_connected_peers(handle_.get(), offset)); }
    std::string blocked_peers(uint32_t offset) const { return detail::check(tm_network_blocked_peers(handle_.get(), offset)); }
    std::string set_blocked(const char *peer_id, uint8_t blocked) const { return detail::check(tm_network_set_blocked(handle_.get(), peer_id, blocked)); }
};
class Engine {
    std::unique_ptr<tm_engine, detail::EngineFree> handle_;
public:
    enum class Profile { Mobile, Desktop };
    Engine(const char *data, const char *downloads, uint16_t port, Profile profile = Profile::Mobile) {
        tm_engine *p = nullptr;
        auto raw = profile == Profile::Desktop ? tm_engine_new_desktop(data, downloads, port, &p) : tm_engine_new(data, downloads, port, &p);
        handle_.reset(p);
        detail::check(raw);
    }
    Engine(Engine&&) noexcept = default;
    Engine& operator=(Engine&&) noexcept = default;
    Network network() const {
        tm_network *p = nullptr;
        auto raw = tm_engine_network(handle_.get(), &p);
        Network n(p);
        detail::check(raw);
        return n;
    }
    std::string unlock_identity(const uint8_t *key, size_t length) const { return detail::check(tm_engine_unlock_identity(handle_.get(), key, length)); }
    std::string configure_relay_only(uint8_t enabled) const { return detail::check(tm_engine_configure_relay_only(handle_.get(), enabled)); }
    std::string matrix_command(const tm_matrix_action *action) const { return detail::check(tm_engine_matrix_command(handle_.get(), action)); }
    std::string verified_download(const char *transfer_id) const { return detail::check(tm_engine_verified_download(handle_.get(), transfer_id)); }
    std::string resume() const { return detail::check(tm_engine_resume(handle_.get())); }
    std::string suspend() const { return detail::check(tm_engine_suspend(handle_.get())); }
    std::string shutdown() const { return detail::check(tm_engine_shutdown(handle_.get())); }
    std::string status() const { return detail::check(tm_engine_status(handle_.get())); }
    std::string wait_for_change(uint64_t revision) const { return detail::check(tm_engine_wait_for_change(handle_.get(), revision)); }
};
}
#endif
