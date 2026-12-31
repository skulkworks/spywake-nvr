import Foundation
import XCTest

final class NetworkSettingsTests: XCTestCase {
    func testNetworkWindowValidationUsesServerRules() async throws {
        let binary = Bundle(for: Self.self).bundleURL.deletingLastPathComponent()
            .appending(path: "Spywake Server.app/Contents/MacOS/spywake")
        for (listen, origin) in [
            ("", ""),
            ("127.0.0.1:1", ""),
            ("0.0.0.0:65535", "https://fixture.test:65535"),
            ("[::]:23456", "https://[::1]:23456"),
            ("", "https://fixture.test"),
        ] {
            let message = try await NetworkSettings.validationMessage(binary: binary, listen: listen, origin: origin)
            XCTAssertNil(message, "\(listen) \(origin)")
        }
        for (listen, origin, field) in [
            ("localhost:23456", "", "ListenAddress"),
            ("127.0.0.1:0", "", "ListenAddress"),
            ("127.0.0.1:65536", "", "ListenAddress"),
            ("[::]:23456", "", "Origin"),
            ("127.0.0.1:23456", "http://fixture.test:23456", "Origin"),
            ("127.0.0.1:23456", "https://fixture.test:0", "Origin"),
            ("127.0.0.1:23456", "https://fixture.test:23456/", "Origin"),
            ("127.0.0.1:23456", "https://fixture.test:443", "Origin"),
        ] {
            let message = try await NetworkSettings.validationMessage(binary: binary, listen: listen, origin: origin)
            XCTAssertTrue(message?.contains(field) == true, "\(listen) \(origin)")
        }
    }
}
