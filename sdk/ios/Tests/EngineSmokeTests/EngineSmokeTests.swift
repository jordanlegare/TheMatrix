import Foundation
import XCTest
import Darwin
import TheMatrixEngine

final class EngineSmokeTests: XCTestCase {
    func testRestartPreservesIdentity() async throws {
        XCTAssertEqual(engineApiVersion(), 2)
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let engine = try Engine(dataDir: root.appendingPathComponent("data").path,
                                downloadsDir: root.appendingPathComponent("downloads").path,
                                port: try availablePort())
        do {
            let initial = engine.status()
            XCTAssertEqual(initial.phase, .suspended)
            let first = try await engine.resume()
            let running = try await engine.waitForChange(revision: initial.revision)
            XCTAssertEqual(running.phase, .running)
            XCTAssertFalse(first.peerId.isEmpty)
            XCTAssertFalse(first.relayServerEnabled)
            try await engine.suspend()
            XCTAssertEqual(engine.status().phase, .suspended)
            let second = try await engine.resume()
            XCTAssertEqual(first.peerId, second.peerId)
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
