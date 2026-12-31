import AppKit
import XCTest

/// Updates of Spywake Server, and its About window.
final class UpdateTests: XCTestCase {
    @MainActor
    private final class Found: ServerUpdates {
        var available: String?
        var canCheck = true
        var automatic = true
        var onChange: () -> Void = {}
        var checks = 0
        func check() { checks += 1 }
    }

    @MainActor
    func testTheMenuOffersTheNewVersionByName() throws {
        let delegate = ServerAppDelegate()
        let updates = Found()
        delegate.updates = updates
        let menu = delegate.sharedDashboardMenu()
        let item = try XCTUnwrap(menu.item(withTitle: "Check for Updates…"))
        XCTAssertTrue(delegate.validateMenuItem(item))
        updates.available = "0.9.1"
        updates.canCheck = false
        menu.delegate?.menuWillOpen?(menu)
        menu.delegate?.menuDidClose?(menu)
        XCTAssertEqual(item.title, "Update to 0.9.1…")
        XCTAssertFalse(delegate.validateMenuItem(item))
    }

    func testTheServerIsRestartedOnlyWhenTheAppWasReplaced() {
        XCTAssertFalse(ServerAppDelegate.serverIsOlder(lastBuild: nil, build: "2"))
        XCTAssertFalse(ServerAppDelegate.serverIsOlder(lastBuild: "2", build: "2"))
        XCTAssertTrue(ServerAppDelegate.serverIsOlder(lastBuild: "2", build: "3"))
    }

    func testItAsksToBeMovedOutOfTheDiskImage() {
        XCTAssertTrue(ServerAppDelegate.runsFromDownload("/Volumes/Spywake Server/Spywake Server.app"))
        XCTAssertTrue(ServerAppDelegate.runsFromDownload("/private/var/folders/x/T/AppTranslocation/1/d/Spywake Server.app"))
        XCTAssertFalse(ServerAppDelegate.runsFromDownload("/Applications/Spywake Server.app"))
        XCTAssertFalse(ServerAppDelegate.runsFromDownload("/Volumes/Work/Applications/Spywake Server.app"))
    }

    @MainActor
    func testAboutLeadsToTheSourceAndTheNotices() {
        func links(_ text: NSAttributedString) -> [String: URL] {
            var found: [String: URL] = [:]
            text.enumerateAttribute(.link, in: NSRange(location: 0, length: text.length)) { value, range, _ in
                if let url = value as? URL { found[(text.string as NSString).substring(with: range)] = url }
            }
            return found
        }
        let notices = URL(filePath: "/tmp/THIRD-PARTY-NOTICES.txt")
        XCTAssertEqual(links(ServerAppDelegate.credits(notices: notices)),
                       ["Source code and licence": URL(string: "https://github.com/skulkworks/spywake-nvr")!, "Software by others in Spywake": notices])
        XCTAssertEqual(links(ServerAppDelegate.credits(notices: nil)).count, 1)
    }
}
