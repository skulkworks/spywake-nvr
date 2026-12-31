import Darwin
import Foundation
import ServerStatus
import XCTest

final class ServerIntegrationTests: XCTestCase {
    func testBundledServerStartsAnswersOnSocketAndStops() async throws {
        let bundle = Bundle(for: Self.self).bundleURL.deletingLastPathComponent()
            .appending(path: "Spywake Server.app/Contents")
        let plist = bundle.appending(path: "Library/LaunchAgents/com.spywake.server.plist")
        let properties = try XCTUnwrap(
            PropertyListSerialization.propertyList(from: Data(contentsOf: plist), format: nil) as? [String: Any]
        )
        XCTAssertEqual(properties["BundleProgram"] as? String, "Contents/MacOS/spywake")
        XCTAssertEqual(properties["ProgramArguments"] as? [String], ["spywake", "--mac-app-data-dir", "run"])
        let binary = bundle.appending(path: "MacOS/spywake")
        let directory = FileManager.default.temporaryDirectory.appending(path: "mac1-\(UUID())")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: directory) }
        let args = ["--data-dir", directory.path]
        let server = Process()
        server.executableURL = binary
        server.arguments = args + ["run", "--listen", "127.0.0.1:0"]
        server.standardOutput = FileHandle.nullDevice
        server.standardError = FileHandle.nullDevice
        try server.run()
        defer {
            if server.isRunning { server.terminate() }
            server.waitUntilExit()
        }
        let socket = directory.appending(path: "control.sock").path
        let stopAt = Date().addingTimeInterval(10)
        var status: ServerReading?
        while server.isRunning && Date() < stopAt {
            if FileManager.default.fileExists(atPath: socket),
               let response = try? await ServerCommand.run(binary, args + ["status", "--app"]),
               let reading = try? ServerReading.decode(response), reading.webOrigin != nil {
                status = reading
                break
            }
            try await Task.sleep(for: .milliseconds(100))
        }
        let reading = try XCTUnwrap(status)
        XCTAssertEqual(reading.webOrigin?.host, "127.0.0.1")
        XCTAssertGreaterThan(try XCTUnwrap(reading.webOrigin?.port), 0)
        XCTAssertNotEqual(reading.webOrigin?.port, 8765)
        XCTAssertEqual(reading.lights.first, .working)
        let setup = try await ServerCommand.run(binary, args + ["setup"])
        let invitation = try XCTUnwrap(JSONSerialization.jsonObject(with: setup) as? [String: Any])
        let invitationBody = try XCTUnwrap(invitation["invitation"] as? [String: Any])
        let payload = try XCTUnwrap(invitationBody["payload"] as? [String: Any])
        XCTAssertEqual(payload["origin"] as? String, reading.webOrigin?.absoluteString)
        XCTAssertNotNil(invitation["certificate_sha256"])

        server.terminate()
        server.waitUntilExit()
        XCTAssertEqual(server.terminationStatus, 0)
        do {
            _ = try await ServerCommand.run(binary, args + ["status", "--app"])
            XCTFail("A stopped server still answered on its control socket.")
        } catch is ServerCommand.Failure {}
    }

    func testCommandHasTwoSecondDeadline() async throws {
        let start = Date()
        do {
            _ = try await ServerCommand.run(URL(filePath: "/bin/sleep"), ["10"])
            XCTFail("The command exceeded its deadline.")
        } catch is ServerCommand.Failure {}
        XCTAssertLessThan(Date().timeIntervalSince(start), 2.75)
    }
}
