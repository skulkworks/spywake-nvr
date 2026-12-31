import Foundation
import ServerStatus
import XCTest

final class ServerStatusTests: XCTestCase {
    private func fixture() throws -> Data {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "fixture-status", withExtension: "json"))
        return try Data(contentsOf: url)
    }

    func testParsesSocketReportFromFixtureServer() throws {
        let reading = try ServerReading.decode(fixture())
        XCTAssertEqual(reading.webOrigin?.absoluteString, "https://127.0.0.1:49160")
        XCTAssertEqual(reading.lights, [.working, .working, .degraded, .working, .stopped])
        XCTAssertEqual(reading.status.atUs, 1_797_776_000_000_000)
        XCTAssertGreaterThan(reading.status.memoryBytes, 0)
        XCTAssertNil(reading.status.lastIncidentUs)
        XCTAssertEqual(reading.status.cameraCounts, CameraCounts())
        XCTAssertEqual(reading.status.footage.count, 1)
        XCTAssertNil(reading.status.footage.first?.estimatedDays)
    }

    func testDetectionSlowedDownShowsOnTheAnalysisLight() throws {
        var payload = try XCTUnwrap(JSONSerialization.jsonObject(with: fixture()) as? [String: Any])
        payload["analysis"] = ["running": true]
        var report = try XCTUnwrap(payload["status"] as? [String: Any])
        var components = try XCTUnwrap(report["components"] as? [String: String])
        for (state, light) in [("ready", ComponentLight.working), ("degraded", .degraded)] {
            components["analysis"] = state
            report["components"] = components
            payload["status"] = report
            let reading = try ServerReading.decode(JSONSerialization.data(withJSONObject: payload))
            XCTAssertEqual(reading.lights.last, light)
        }
    }

    func testCameraCountUsesEitherLiveStreamAndDistinguishesDisabled() throws {
        var payload = try XCTUnwrap(JSONSerialization.jsonObject(with: fixture()) as? [String: Any])
        var report = try XCTUnwrap(payload["status"] as? [String: Any])
        report["cameras"] = [("offline", "live"), ("live", "disabled"), ("disabled", "disabled"),
                             ("refused", "disabled"), ("offline", "connecting")].map { main, sub in
            ["value": ["streams": ["main": ["state": main], "sub": ["state": sub]]]]
        }
        payload["status"] = report
        let counts = try ServerReading.decode(JSONSerialization.data(withJSONObject: payload)).status.cameraCounts
        XCTAssertEqual(counts, CameraCounts(live: 2, off: 1, notAnswering: 2))
        XCTAssertEqual(counts.summary, "2 live · 1 off · 2 not answering")
    }

    func testMenuBarStatusLight() {
        XCTAssertEqual(ServerState.running.menuBarLight, .working)
        XCTAssertEqual(ServerState.stopped.menuBarLight, .failed)
        XCTAssertEqual(ServerState.notAnswering.menuBarLight, .failed)
        XCTAssertEqual(ServerState.starting.menuBarLight, .degraded)
        XCTAssertEqual(ServerState.stopping.menuBarLight, .degraded)
    }

    func testComponentLights() {
        XCTAssertEqual(ComponentLight("running"), .working)
        XCTAssertEqual(ComponentLight("ready"), .working)
        XCTAssertEqual(ComponentLight("degraded"), .degraded)
        XCTAssertEqual(ComponentLight("starting"), .degraded)
        XCTAssertEqual(ComponentLight("stopping"), .degraded)
        XCTAssertEqual(ComponentLight("failed"), .failed)
        XCTAssertEqual(ComponentLight("stopped"), .stopped)
        XCTAssertEqual(ComponentLight(nil), .stopped)
    }

    func testSparklineKeepsNewestSamplesAndDropsExpiredSamples() {
        var history = Sparkline(capacity: 3, window: 10)
        for second in 0...4 { history.append(Double(second), at: Double(second)) }
        XCTAssertEqual(history.points(at: 4).map(\.value), [2, 3, 4])
        XCTAssertEqual(history.points(at: 13).map(\.value), [3, 4])
        XCTAssertEqual(history.points(at: 13).map(\.x), [0, 0.1])
        XCTAssertTrue(history.points(at: 15).isEmpty)
    }

    func testByteUptimeAndRelativeTimeFormatting() {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        XCTAssertEqual(ServerFormat.bytes(1_250_000), formatter.string(fromByteCount: 1_250_000))
        XCTAssertEqual(ServerFormat.uptime(94_000_000), "1m 34s")
        XCTAssertEqual(ServerFormat.uptime(176_400_000_000), "2d 1h")
        XCTAssertEqual(ServerFormat.incident(1_000_000, at: 62_000_000), "1m 1s ago")
        XCTAssertEqual(ServerFormat.incident(4_000_000, at: 2_000_000), "Just now")
        XCTAssertEqual(ServerFormat.incident(nil, at: 2_000_000), "—")
    }

    func testActionsForEachServerState() {
        let running = ServerActions(state: .running, managesAgent: true, hasOrigin: true)
        XCTAssertEqual([running.start, running.stop, running.restart, running.open], [false, true, true, true])
        let stopped = ServerActions(state: .stopped, managesAgent: false, hasOrigin: false)
        XCTAssertEqual([stopped.start, stopped.stop, stopped.restart, stopped.open], [true, false, false, false])
        let starting = ServerActions(state: .starting, managesAgent: true, hasOrigin: false)
        XCTAssertEqual([starting.start, starting.stop, starting.restart, starting.open], [false, true, false, false])
        let notAnswering = ServerActions(state: .notAnswering, managesAgent: true, hasOrigin: true)
        XCTAssertEqual([notAnswering.start, notAnswering.stop, notAnswering.restart, notAnswering.open], [false, true, true, false])
        let otherServer = ServerActions(state: .running, managesAgent: false, hasOrigin: true)
        XCTAssertEqual([otherServer.start, otherServer.stop, otherServer.restart, otherServer.open], [false, false, false, true])
    }
}
