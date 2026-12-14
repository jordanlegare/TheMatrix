// End-to-end test of the actual protected desktop C ABI profile. No mocks,
// stress hooks, direct Rust calls, Matrix credentials or relay server.
#include "thematrix.hpp"
#include <array>
#include <chrono>
#include <cstdlib>
#include <iostream>
#include <stdexcept>
#include <string>
#include <thread>

using thematrix::Engine;
using thematrix::Network;
using thematrix::Error;
using namespace std::chrono_literals;
static void check(bool yes, const char *message) {
    if (!yes) throw std::runtime_error(message);
}
static std::string peerId(const std::string &json) {
    const std::string marker = "\"peer_id\":\"";
    auto start = json.find(marker);
    check(start != std::string::npos, "SDK omitted peer identity");
    start += marker.size();
    const auto end = json.find('"', start);
    check(end != std::string::npos && end > start, "Invalid peer identity");
    return json.substr(start, end-start);
}
static void bootstrap(Engine &engine, const std::string &peer, uint16_t port, const std::string &transport) {
    const auto address = "/ip4/127.0.0.1/" + (transport=="tcp" ?
        "tcp/"+std::to_string(port) : "udp/"+std::to_string(port)+"/quic-v1") + "/p2p/" + peer;
    tm_matrix_action action{};
    action.kind=TM_MATRIX_BOOTSTRAP; action.address=address.c_str();
    engine.matrix_command(&action);
}
static bool direct(Network &net, const std::string &peer) {
    auto state = net.peer_state(peer.c_str());
    return state.find("\"connected\":true")!=std::string::npos &&
           state.find("\"relayed\":false")!=std::string::npos &&
           state.find("\"blocked\":false")!=std::string::npos &&
           net.connected_peers(0).find(peer)!=std::string::npos;
}
template<class Predicate> static void waitFor(Predicate predicate, const char *message) {
    const auto end = std::chrono::steady_clock::now()+45s;
    while (std::chrono::steady_clock::now()<end) {
        if (predicate()) return;
        std::this_thread::sleep_for(150ms);
    }
    throw std::runtime_error(message);
}
int main(int argc, char **argv) {
    if (argc!=5) return 2;
    const std::string root=argv[1], transport=argv[4];
    if (transport!="tcp" && transport!="quic") return 2;
    const auto portA=static_cast<uint16_t>(std::strtoul(argv[2],nullptr,10));
    const auto portB=static_cast<uint16_t>(std::strtoul(argv[3],nullptr,10));
    try {
        const auto dataA=root+"/a/state", downloadsA=root+"/a/downloads";
        const auto dataB=root+"/b/state", downloadsB=root+"/b/downloads";
        Engine a(dataA.c_str(), downloadsA.c_str(), portA, Engine::Profile::Desktop);
        Engine b(dataB.c_str(), downloadsB.c_str(), portB, Engine::Profile::Desktop);
        try { a.resume(); throw std::runtime_error("Desktop accepted an unprotected identity"); }
        catch (const Error &err) { check(err.code==TM_ENGINE_START_FAILED,"Wrong missing-unlock error"); }
        // Disposable, distinct test-only keys. The GUI uses Secret Service.
        std::array<uint8_t,32> keyA{}, keyB{}; keyB[0]=1;
        a.unlock_identity(keyA.data(),keyA.size()); b.unlock_identity(keyB.data(),keyB.size());
        a.configure_relay_only(0); b.configure_relay_only(0);
        const auto peerA=peerId(a.resume()), peerB=peerId(b.resume());
        check(peerA!=peerB,"Independent profiles share identity");
        auto na=a.network(), nb=b.network();
        check(na.last_discovery_route_count()=="null","Offline profile published Matrix routes");
        check(nb.last_discovery_route_count()=="null","Offline profile published Matrix routes");
        bootstrap(a,peerB,portB,transport); bootstrap(b,peerA,portA,transport);
        waitFor([&]{return direct(na,peerB)&&direct(nb,peerA);},"Direct bootstrap never established both peer states");
        std::cout<<"PASS desktop "<<transport<<" bootstrap, actual connected peer IDs and direct route\n";
        a.shutdown(); check(a.status().find("Closed")!=std::string::npos,"Shutdown not confirmed");
        try { na.connected_peers(0); throw std::runtime_error("Stale network still readable"); }
        catch (const Error &err) { check(err.code==TM_NETWORK_STOPPED,"Wrong stale network error"); }
        waitFor([&]{return nb.peer_state(peerA.c_str()).find("\"connected\":false")!=std::string::npos;},
                "Remote peer did not observe disconnect");
        // Reuse the same profile, key and TCP/UDP port without deleting state.
        Engine restored(dataA.c_str(),downloadsA.c_str(),portA,Engine::Profile::Desktop);
        restored.unlock_identity(keyA.data(),keyA.size()); restored.configure_relay_only(0);
        check(peerId(restored.resume())==peerA,"Restored desktop changed protected identity");
        auto fresh=restored.network();
        bootstrap(restored,peerB,portB,transport); bootstrap(b,peerA,portA,transport);
        waitFor([&]{return direct(fresh,peerB)&&direct(nb,peerA);},"Direct reconnection failed");
        restored.shutdown(); b.shutdown();
        check(restored.status().find("Closed")!=std::string::npos &&
              b.status().find("Closed")!=std::string::npos,"Final shutdown failed");
        std::cout<<"PASS desktop disconnect, stale handles, profile lock/port reuse, identity and reconnect\n";
        return 0;
    } catch (const std::exception &error) {
        std::cerr<<"FAILED "<<transport<<" desktop networking: "<<error.what()<<'\n';
        return 1;
    }
}
