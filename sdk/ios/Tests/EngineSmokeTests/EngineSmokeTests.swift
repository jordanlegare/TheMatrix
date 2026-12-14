import Foundation
import XCTest
import Darwin
import TheMatrixEngine

final class EngineSmokeTests: XCTestCase {
    func testRestartPreservesIdentity() async throws {
        XCTAssertEqual(engineApiVersion(), 2)
        XCTAssertEqual(networkApiVersion(), 1)
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let engine = try Engine(dataDir: root.appendingPathComponent("data").path,
                                downloadsDir: root.appendingPathComponent("downloads").path,
                                port: try availablePort())
        do {
            let initial = engine.status()
            XCTAssertEqual(initial.phase, .suspended)
            // Disposable simulator fixture only. Production iOS needs Keychain.
            let key = Data((0..<32).map { _ in UInt8.random(in: .min ... .max) })
            try await engine.unlockIdentity(profileKey: key)
            do {
                _ = try await engine.matrixCommand(action: .snapshot)
                XCTFail("Unauthenticated Matrix snapshot accepted")
            } catch EngineError.MatrixRejected {}
            try await engine.configureRelayOnly(enabled: true)
            let first = try await engine.resume()
            let running = try await engine.waitForChange(revision: initial.revision)
            XCTAssertEqual(running.phase, .running)
            XCTAssertFalse(first.peerId.isEmpty)
            XCTAssertFalse(first.relayServerEnabled)
            let network = try await engine.network()
            XCTAssertEqual(try network.snapshot().peerId, first.peerId)
            XCTAssertNil(try network.lastDiscoveryRouteCount())
            XCTAssertFalse(try network.peerState(peerId: first.peerId).blocked)
            XCTAssertTrue(try network.blockedPeers(offset: 0).isEmpty)
            XCTAssertTrue(try network.connectedPeers(offset: 0).isEmpty)
            XCTAssertTrue(try network.remoteRecipients(offset: 0).isEmpty)
            XCTAssertTrue(try network.connectedPeers(offset: UInt32.max).isEmpty)
            XCTAssertTrue(try network.remoteRecipients(offset: UInt32.max).isEmpty)
            try await network.refresh()
            XCTAssertTrue(try network.catalogue(offset: 0).isEmpty)
            let missingFile = try await engine.verifiedDownload(transferId: "absent")
            XCTAssertNil(missingFile)
            XCTAssertTrue(try network.transferIds(offset: 0).isEmpty)
            XCTAssertTrue(try network.providers(transferId: "absent").isEmpty)
            XCTAssertTrue(try network.localTransfers(after: "").isEmpty)
            XCTAssertNil(try network.localTransfer(transferId: "absent"))
            XCTAssertNil(try network.progress(transferId: "absent"))
            XCTAssertFalse(try network.seeding(transferId: "absent"))
            let cancelled = try await network.cancel(transferId: "absent")
            let removed = try await network.stopSeeding(transferId: "absent")
            XCTAssertFalse(cancelled)
            XCTAssertFalse(removed)
            do {
                _ = try network.seed(transferId: "absent")
                XCTFail("Accepted missing seed")
            } catch NetworkError.UnknownSeed {}
            do {
                try await network.discover(transferId: "absent", digest: "invalid")
                XCTFail("Accepted missing discovery target")
            } catch NetworkError.UnknownSeed {}
            do {
                try await network.download(transferId: "absent", digest: "invalid", provider: "invalid")
                XCTFail("Accepted missing download")
            } catch NetworkError.UnknownSeed {}
            do {
                try await network.setBlocked(peerId: first.peerId, blocked: true)
                XCTFail("Allowed self-block")
            } catch NetworkError.Rejected {}
            try await engine.suspend()
            do {
                _ = try network.snapshot()
                XCTFail("Accepted stale network")
            } catch NetworkError.Stopped {}
            do {
                _ = try network.lastDiscoveryRouteCount()
                XCTFail("Accepted stale discovery state")
            } catch NetworkError.Stopped {}
            XCTAssertEqual(engine.status().phase, .suspended)
            try await engine.configureRelayOnly(enabled: false)
            let second = try await engine.resume()
            XCTAssertEqual(first.peerId, second.peerId)
            let restored = try await engine.network()
            XCTAssertEqual(try restored.snapshot().peerId, first.peerId)
            XCTAssertNil(try restored.lastDiscoveryRouteCount())
        } catch {
            try await engine.shutdown()
            throw error
        }
        try await engine.shutdown()
        try await engine.shutdown()
        XCTAssertEqual(engine.status().phase, .closed)
    }

    private func availablePort() throws -> UInt16 {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.EIO) }
        defer { close(fd) }
        var address = sockaddr_in()
        var length = socklen_t(MemoryLayout<sockaddr_in>.size)
        address.sin_len = UInt8(length)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        return try withUnsafeMutablePointer(to: &address) { pointer in
            try pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { socketAddress in
                guard bind(fd, socketAddress, length) == 0,
                      getsockname(fd, socketAddress, &length) == 0 else { throw POSIXError(.EIO) }
                return UInt16(bigEndian: pointer.pointee.sin_port)
            }
        }
    }
}
