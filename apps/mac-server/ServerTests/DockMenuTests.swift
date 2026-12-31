import AppKit
import ServerStatus
import XCTest

final class DockMenuTests: XCTestCase {
    @MainActor
    func testRightClickMenuHasOnlyStatusAndControls() {
        let delegate = ServerAppDelegate()
        let menu = delegate.makeDockMenu(controls: ServerActions(state: .stopped, managesAgent: false, hasOrigin: false))
        XCTAssertEqual(menu.items.filter { !$0.isSeparatorItem }.map(\.title),
                       ["Server: Stopped", "Open Web UI", "Start", "Stop…", "Restart…"])
    }

    @MainActor
    func testLeftClickAndMenuBarShareTheLiveDashboardMenu() throws {
        let delegate = ServerAppDelegate()
        let menu = delegate.sharedDashboardMenu()
        XCTAssertTrue(menu === delegate.sharedDashboardMenu())
        XCTAssertNotNil(menu.item(withTitle: "Server statistics")?.view)
        let web = try XCTUnwrap(menu.item(withTitle: "Open Web UI"))
        XCTAssertEqual(web.keyEquivalent, "o")
        let status = try XCTUnwrap(menu.item(withTitle: "Server: Stopped"))
        status.title = "Server: Not answering"
        XCTAssertLessThan(menu.size.width, 255)
    }

    func testDockPopupAnchorsAndClampsOnAllDockEdges() {
        let screen = NSRect(x: -1200, y: 100, width: 1200, height: 900)
        let menu = NSSize(width: 232, height: 500)
        let bottom = NSRect(x: -1200, y: 175, width: 1200, height: 797)
        let hidden = NSRect(x: -1200, y: 103, width: 1200, height: 869)
        let left = NSRect(x: -1125, y: 100, width: 1125, height: 872)
        let right = NSRect(x: -1200, y: 100, width: 1125, height: 872)

        func origin(_ pointer: NSPoint, _ visible: NSRect, _ edge: String) -> NSPoint {
            ServerAppDelegate.dockPopupOrigin(
                pointer: pointer, screen: screen, visible: visible, menu: menu, edge: edge, tile: 64)
        }

        XCTAssertEqual(origin(NSPoint(x: -600, y: 130), bottom, "bottom"), NSPoint(x: -716, y: 683))
        XCTAssertEqual(origin(NSPoint(x: -50, y: 130), hidden, "bottom"), NSPoint(x: -232, y: 670))
        XCTAssertEqual(origin(NSPoint(x: -1170, y: 550), left, "left"), NSPoint(x: -1117, y: 800))
        XCTAssertEqual(origin(NSPoint(x: -30, y: 945), right, "right"), NSPoint(x: -315, y: 972))
        XCTAssertEqual(origin(NSPoint(x: -1170, y: 130), hidden, "left"), NSPoint(x: -1130, y: 603))
        XCTAssertEqual(origin(NSPoint(x: -30, y: 550), hidden, "right"), NSPoint(x: -302, y: 800))
    }

    @MainActor
    func testDockMenuKeepsExplicitEnablementWhenAppKitUpdatesIt() throws {
        let delegate = ServerAppDelegate()
        let cases: [(ServerState, Bool, [Bool])] = [
            (.running, true, [false, true, true]),
            (.stopped, false, [true, false, false]),
            (.running, false, [false, false, false]),
            (.starting, true, [false, true, false]),
            (.notAnswering, true, [false, true, true]),
        ]

        for (state, managed, expected) in cases {
            let controls = ServerActions(state: state, managesAgent: managed, hasOrigin: state == .running)
            let menu = delegate.makeDockMenu(controls: controls)
            menu.update()
            XCTAssertFalse(menu.autoenablesItems)
            let items = try ["Start", "Stop…", "Restart…"].map { try XCTUnwrap(menu.item(withTitle: $0)) }
            XCTAssertEqual(items.map(\.isEnabled), expected, state.title)
            XCTAssertEqual(items.map(\.action), [
                NSSelectorFromString("startServer"),
                NSSelectorFromString("stopServer"),
                NSSelectorFromString("restartServer"),
            ])
            XCTAssertTrue(items.allSatisfy { $0.target === delegate })
        }
    }
}
