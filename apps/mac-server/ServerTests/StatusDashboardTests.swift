import ServerStatus
import SwiftUI
import XCTest

final class StatusDashboardTests: XCTestCase {
    @MainActor
    func testCompactDashboardFitsCameraCountAndDiskUsageOnOneLine() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "fixture-status", withExtension: "json"))
        var payload = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        var status = try XCTUnwrap(payload["status"] as? [String: Any])
        status["cameras"] = (Array(repeating: "live", count: 9) + Array(repeating: "disabled", count: 2)).map {
            ["value": ["streams": ["main": ["state": $0]]]]
        }
        status["storage"] = [[
            "id": "test", "mounted": true, "used_bytes": 1_350_000_000_000,
            "free_bytes": 650_000_000_000, "footage_bytes": 100,
        ]]
        payload["status"] = status
        let reading = try ServerReading.decode(JSONSerialization.data(withJSONObject: payload))
        XCTAssertEqual(reading.status.cameraCounts.summary, "9 live · 2 off")
        XCTAssertEqual(reading.status.footage.first?.usage, "1.35 TB of 2 TB")
        let populated = NSHostingView(rootView: StatusDashboard(reading: reading, history: ProcessHistory(), state: .running))
        let empty = NSHostingView(rootView: StatusDashboard(reading: nil, history: ProcessHistory(), state: .notAnswering))
        XCTAssertEqual(populated.fittingSize.width, 232)
        XCTAssertEqual(populated.fittingSize.height, empty.fittingSize.height, accuracy: 1)
    }

    func testCPUShareUsesAllCores() {
        XCTAssertEqual(StatusDashboard.cpuShare(100, cores: 10), 10)
        XCTAssertEqual(StatusDashboard.cpuShare(250, cores: 10), 25)
    }

    func testResourceBarsShowTinyUsageWithoutOverfilling() {
        XCTAssertEqual(StatusDashboard.fillWidth(0, width: 100), 0)
        XCTAssertEqual(StatusDashboard.fillWidth(0.0001, width: 100), 3)
        XCTAssertEqual(StatusDashboard.fillWidth(0.5, width: 100), 50)
        XCTAssertEqual(StatusDashboard.fillWidth(1.5, width: 100), 100)
    }
}
