#include "thematrix.hpp"
#include <cstdlib>
#include <iostream>

int main(int argc, char **argv) {
    if (argc != 4) return 1;
    try {
        thematrix::Engine e(argv[1], argv[2], static_cast<uint16_t>(std::strtoul(argv[3], nullptr, 10)));
        auto initial = e.status();
        if (initial.find("Suspended") == std::string::npos) return 1;
        try { (void)e.network(); return 1; }
        catch (const thematrix::Error &err) { if (err.code != TM_ENGINE_NOT_RUNNING) return 1; }
        e.resume();
        auto n = e.network();
        auto moved = std::move(n);
        if (moved.snapshot().find("peer_id") == std::string::npos) return 1;
        if (moved.catalogue(0) != "[]" || moved.progress("absent") != "null") return 1;
        e.suspend();
        try { (void)moved.snapshot(); return 1; }
        catch (const thematrix::Error &err) { if (err.code != TM_NETWORK_STOPPED) return 1; }
        e.resume();
        if (e.network().snapshot().find("peer_id") == std::string::npos) return 1;
        e.shutdown();
        if (e.status().find("Closed") == std::string::npos) return 1;
        std::cout << "PASS C++ RAII, move, lifecycle and typed errors\n";
        return 0;
    } catch (const thematrix::Error &err) {
        std::cerr << "FAILED C++: " << err.what() << '\n';
        return 1;
    }
}
