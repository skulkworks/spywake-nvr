import Foundation
import XCTest

final class ServerCommandLinkTests: XCTestCase {
    func testWebURLFallsBackWhenMintingFails() async throws {
        let origin = try XCTUnwrap(URL(string: "https://server.example.test:43210"))
        let fallback = await ServerCommand.webURL(URL(filePath: "/usr/bin/false"),
                                                  directory: FileManager.default.temporaryDirectory, origin: origin)
        XCTAssertEqual(fallback, origin)
    }

    func testWebURLUsesMintedLink() async throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: "mac3-\(UUID())")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: directory) }

        let origin = try XCTUnwrap(URL(string: "https://server.example.test:43210"))
        let binary = directory.appending(path: "fixture-spywake")
        let link = origin.absoluteString + "/sign-in#ticket=" + String(repeating: "A", count: 43)
        let script = """
        #!/bin/sh
        [ "$1" = '--data-dir' ] && [ -d "$2" ] && [ "$3" = 'sign-in-link' ] || exit 1
        printf '%s\\n' '\(link)'
        """
        try script.write(to: binary, atomically: false, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: binary.path)
        let minted = await ServerCommand.webURL(binary, directory: directory, origin: origin)
        XCTAssertEqual(minted.absoluteString, link)
    }
}
