import AppKit
import Security
import ServerStatus
import Vision
import XCTest

final class SetupTests: XCTestCase {
    private var binary: URL {
        Bundle(for: Self.self).bundleURL.deletingLastPathComponent()
            .appending(path: "Spywake Server.app/Contents/MacOS/spywake")
    }

    // MARK: A new installation

    func testOnlyAMissingOrEmptyFolderOnAConnectedDiskIsNew() throws {
        let files = FileManager.default
        let folder = files.temporaryDirectory.appending(path: "folder-\(UUID())")
        defer { try? files.removeItem(at: folder) }
        XCTAssertTrue(DataFolder.isNew(folder.path))
        try files.createDirectory(at: folder, withIntermediateDirectories: false)
        XCTAssertTrue(DataFolder.isNew(folder.path))
        // It leads to a disk that isn't there.
        let link = folder.appending(path: "link").path
        try files.createSymbolicLink(atPath: link, withDestinationPath: "/Volumes/fixture-\(UUID())/data")
        XCTAssertFalse(DataFolder.isNew(link))
        // Something is in it now.
        XCTAssertFalse(DataFolder.isNew(folder.path))

        let there = "/Volumes/fixture-\(UUID())"
        for path in [there, there + "/data"] {
            XCTAssertFalse(DataFolder.isNew(path))
            XCTAssertTrue(DataFolder.isNew(path) { disk in disk == there })
        }
        XCTAssertFalse(DataFolder.isMounted("/"))
    }

    // MARK: The address of a new installation

    private func address(
        listen: String? = nil, origin: String? = nil, host: String? = "Fixture-Mac", taken: Set<UInt16> = [],
        valid: Bool = true
    ) async -> [String]? {
        await FirstAddress.choose(listen: listen, origin: origin, host: host, isFree: { !taken.contains($0) },
                                  isValid: { _, _ in valid }).map { [$0.listen, $0.origin] }
    }

    func testANewInstallationCanBeReachedByItsName() async throws {
        let chosen = await address()
        XCTAssertEqual(chosen, ["0.0.0.0:8765", "https://fixture-mac.local:8765"])
        let next = await address(taken: [8765, 8766])
        XCTAssertEqual(next, ["0.0.0.0:8767", "https://fixture-mac.local:8767"])
        // The server has the last word, and it takes a name only in lower case.
        let message = try await NetworkSettings.validationMessage(
            binary: binary, listen: "0.0.0.0:8765", origin: "https://fixture-mac.local:8765")
        XCTAssertNil(message)
    }

    func testAnAddressThatWasChosenIsLeftAlone() async {
        for (listen, origin) in [("0.0.0.0:8765", nil), (nil, "https://fixture.test"), ("127.0.0.1:1", "")] {
            let chosen = await address(listen: listen, origin: origin)
            XCTAssertNil(chosen, "\(listen ?? "-") \(origin ?? "-")")
        }
    }

    func testWithoutANameAPortOrTheServersYesNothingIsSet() async {
        for chosen in [await address(host: nil), await address(host: ""),
                       await address(taken: Set(FirstAddress.ports)), await address(valid: false)] {
            XCTAssertNil(chosen)
        }
    }

    func testAPortOfAnotherProgramIsNotFree() throws {
        let (descriptor, port) = try Self.listen()
        XCTAssertFalse(FirstAddress.isFree(port))
        close(descriptor)
        XCTAssertTrue(FirstAddress.isFree(port))
    }

    /// A port that this test holds until it closes the descriptor.
    private static func listen() throws -> (Int32, UInt16) {
        let descriptor = socket(AF_INET, SOCK_STREAM, 0)
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_addr.s_addr = inet_addr("127.0.0.1")
        var size = socklen_t(MemoryLayout<sockaddr_in>.size)
        let done = withUnsafeMutablePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.bind(descriptor, $0, size) == 0 && Darwin.listen(descriptor, 1) == 0
                    && getsockname(descriptor, $0, &size) == 0
            }
        }
        XCTAssertTrue(done)
        return (descriptor, UInt16(bigEndian: address.sin_port))
    }

    // MARK: The code

    private func output(code: String = "fixture-invitation", origin: String? = nil, expires: Date? = nil) throws -> Data {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "invitation", withExtension: "json"))
        var invitation = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        var payload = try XCTUnwrap(invitation["payload"] as? [String: Any])
        payload["code"] = code
        if let origin { payload["origin"] = origin }
        invitation["payload"] = payload
        if let expires { invitation["expires_us"] = Int64(expires.timeIntervalSince1970 * 1_000_000) }
        return try JSONSerialization.data(withJSONObject: ["invitation": invitation, "certificate_sha256": "AA:BB"])
    }

    /// web/tests/qr.test.ts expects the same text from the same invitation.
    func testTheCodeHoldsWhatTheWebClientsHolds() throws {
        let invitation = try XCTUnwrap(ServerInvitation(output()))
        XCTAssertEqual(invitation.text, """
            {"origin":"https://recorder.example:8443","installation_id":"00000000-0000-4000-8000-000000000001",\
            "spki_sha256":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=","code":"fixture-invitation"}
            """)
        XCTAssertEqual(invitation.fingerprint, "AA:BB")
        XCTAssertEqual(invitation.expires, Date(timeIntervalSince1970: 1_800_000_300))
        XCTAssertFalse(invitation.onlyThisMac)
        for origin in ["https://127.0.0.1:49160", "https://localhost:1", "https://[::1]:1"] {
            XCTAssertEqual(try ServerInvitation(output(origin: origin))?.onlyThisMac, true, origin)
        }

        let code = try XCTUnwrap(QRCode(invitation.text))
        let scan = VNDetectBarcodesRequest()
        scan.symbologies = [.qr]
        try VNImageRequestHandler(cgImage: code.image).perform([scan])
        XCTAssertEqual(scan.results?.map(\.payloadStringValue), [invitation.text])
        let pixels = try XCTUnwrap(code.image.dataProvider?.data as Data?)
        XCTAssertEqual(Set(pixels.prefix(code.image.bytesPerRow * QRCode.quiet * QRCode.scale)
            .enumerated().filter { $0.offset % code.image.bytesPerRow < code.image.width }.map(\.element)), [255])
        XCTAssertTrue(pixels.allSatisfy { $0 == 0 || $0 == 255 })
    }

    @MainActor
    func testACodeIsRenewedBeforeItRunsOutAndAfterItWasUsed() async throws {
        let start = Date(timeIntervalSince1970: 1_800_000_000)
        var codes = 0
        var answers = true
        let model = SetupModel(welcome: true) {
            guard answers else { return nil }
            codes += 1
            return try? ServerInvitation(self.output(code: "code-\(codes)", expires: start + 300 * Double(codes)))
        }
        func update(_ phase: SetupModel.Phase = .running, used: Int? = 0, after seconds: TimeInterval) async {
            model.update(phase, used: used, now: start + seconds)
            await model.fetching?.value
        }
        func shown() -> String? { model.invitation.map { String($0.text.suffix(8).prefix(6)) } }

        await update(.starting, used: nil, after: 0)
        XCTAssertEqual(codes, 0)
        XCTAssertFalse(model.ready)
        await update(after: 0)
        XCTAssertEqual(shown(), "code-1")
        XCTAssertTrue(model.ready)
        await update(after: 239)
        XCTAssertEqual(shown(), "code-1")
        await update(after: 240)
        XCTAssertEqual(shown(), "code-2")
        XCTAssertFalse(model.added)

        // Somebody used it.
        await update(used: 1, after: 250)
        XCTAssertEqual(shown(), "code-3")
        XCTAssertTrue(model.added)
        await update(used: 1, after: 252)
        XCTAssertEqual(codes, 3)

        // The server gives no new one: the old one stays until it runs out, and not longer.
        answers = false
        await update(used: 1, after: 899)
        XCTAssertEqual(shown(), "code-3")
        XCTAssertTrue(model.failed)
        await update(used: 1, after: 900)
        XCTAssertNil(shown())
        answers = true
        await update(used: 1, after: 902)
        XCTAssertEqual(shown(), "code-4")
        XCTAssertFalse(model.failed)

        // It may come back with another address.
        await update(.notAnswering, used: nil, after: 904)
        XCTAssertNil(shown())
        await update(used: 1, after: 906)
        XCTAssertEqual(shown(), "code-5")
    }

    // MARK: The free address

    @MainActor
    func testTheFreeAddressIsOpenedOnlyOnceTheServerHasItAndItWorksHere() async throws {
        let start = Date(timeIntervalSince1970: 1_800_000_000)
        let origin = "https://abcdefgh23.spywake.me:8765"
        let url = try XCTUnwrap(URL(string: origin))
        var works = false
        var asked = 0
        func model() async throws -> SetupModel {
            let invitation = try ServerInvitation(output(expires: start + 86_400))
            let model = SetupModel(welcome: true, opens: { asked += 1; XCTAssertEqual($0, url); return works }) { invitation }
            model.update(.running, used: 0, now: start)
            await model.fetching?.value
            return model
        }
        func update(_ model: SetupModel, _ name: ServerReading.Name, wanted: Bool = false, after seconds: TimeInterval) async {
            model.update(name, wanted: wanted, now: start + seconds)
            await model.checking?.value
        }
        let off = ServerReading.Name(enabled: false)
        let new = ServerReading.Name(enabled: true)
        let published = ServerReading.Name(enabled: true, published: true)
        let done = ServerReading.Name(enabled: true, published: true, origin: origin)

        // Without one, as an existing server: nothing to wait for.
        let plain = try await model()
        await update(plain, off, after: 0)
        XCTAssertEqual(plain.address, .none)
        XCTAssertTrue(plain.canSetUp)

        let waiting = try await model()
        await update(waiting, off, wanted: true, after: 0)
        XCTAssertEqual(waiting.address, .registering)
        XCTAssertFalse(waiting.canSetUp)
        await update(waiting, new, after: 2)
        XCTAssertEqual(waiting.address, .registering)
        await update(waiting, published, after: 10)
        XCTAssertEqual(waiting.address, .certificate)
        XCTAssertEqual(asked, 0)
        await update(waiting, done, after: 40)
        XCTAssertEqual(waiting.address, .checking)
        await update(waiting, done, after: 42)
        XCTAssertEqual(asked, 1)
        // The router doesn't allow it, so the way without it is offered after half a minute. It may still work later.
        await update(waiting, done, after: 70)
        XCTAssertEqual(waiting.address, .blocked)
        XCTAssertTrue(waiting.canSetUp)
        works = true
        await update(waiting, done, after: 80)
        XCTAssertEqual(waiting.address, .ready(url))
        await update(waiting, done, after: 90)
        XCTAssertEqual(asked, 3)

        let late = try await model()
        await update(late, new, after: 0)
        await update(late, new, after: 240)
        XCTAssertEqual(late.address, .late)
        XCTAssertTrue(late.canSetUp)

        let skipping = try await model()
        await update(skipping, new, after: 0)
        skipping.skipAddress()
        XCTAssertTrue(skipping.canSetUp)
        await update(skipping, published, after: 10)
        XCTAssertEqual(skipping.address, .skipped)
        await update(skipping, done, after: 20)
        XCTAssertEqual(skipping.address, .ready(url))

        let refusing = try await model()
        await update(refusing, new, after: 0)
        refusing.refuseAddress()
        await update(refusing, done, after: 10)
        XCTAssertEqual(refusing.address, .none)
        XCTAssertTrue(refusing.canSetUp)
    }

    func testTheServerIsToldOnceAndALaterChangeInSettingsStays() {
        let on = ServerReading.Name(enabled: true)
        let off = ServerReading.Name(enabled: false)
        XCTAssertEqual(AddressWish.on.change(off), true)
        XCTAssertEqual(AddressWish.on.after(off), .on)
        XCTAssertEqual(AddressWish.on.after(on), .done)
        XCTAssertEqual(AddressWish.off.change(on), false)
        XCTAssertEqual(AddressWish.off.after(off), .done)
        XCTAssertNil(AddressWish.done.change(off))
        XCTAssertNil(AddressWish.done.change(on))
    }

    func testTheNameInTheServersStatus() throws {
        let url = try XCTUnwrap(Bundle(for: Self.self).url(forResource: "fixture-status", withExtension: "json"))
        var status = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        // A server from before this says nothing about it.
        XCTAssertNil(try ServerReading.decode(JSONSerialization.data(withJSONObject: status)).name)
        status["name"] = ["enabled": true, "unavailable": false, "published": true, "origin": "https://abcdefgh23.spywake.me:8765"]
        let name = try XCTUnwrap(ServerReading.decode(JSONSerialization.data(withJSONObject: status)).name)
        XCTAssertTrue(name.enabled && name.published && !name.unavailable)
        XCTAssertEqual(name.webOrigin?.host(), "abcdefgh23.spywake.me")
    }

    // MARK: The menu

    @MainActor
    func testSettingsHaveAWayToAddAPhone() throws {
        let delegate = ServerAppDelegate()
        let settings = try XCTUnwrap(delegate.sharedDashboardMenu().item(withTitle: "Settings")?.submenu)
        let item = try XCTUnwrap(settings.item(withTitle: "Add an iPhone or iPad…"))
        XCTAssertTrue(item.isEnabled)
        XCTAssertTrue(item.target === delegate)
        XCTAssertEqual(item.action, NSSelectorFromString("addDevice"))
    }

    // MARK: The server

    /// The certificate covers the name that the first start chooses, and the server says when a code was used.
    func testTheServersCertificateHasItsNameAndItCountsUsedCodes() async throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: "setup-\(UUID())")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(at: directory) }
        let (descriptor, port) = try Self.listen()
        close(descriptor)
        let arguments = ["--data-dir", directory.path]
        let server = Process()
        server.executableURL = binary
        server.arguments = arguments + ["run", "--listen", "127.0.0.1:\(port)", "--origin", "https://fixture-mac.local:\(port)"]
        server.standardOutput = FileHandle.nullDevice
        server.standardError = FileHandle.nullDevice
        try server.run()
        defer {
            if server.isRunning { server.terminate() }
            server.waitUntilExit()
        }
        func invitations() async throws -> ServerReading.Invitations {
            let stopAt = Date().addingTimeInterval(10)
            while true {
                if let output = try? await ServerCommand.run(binary, arguments + ["status", "--app"]),
                   let found = try? ServerReading.decode(output).invitations { return found }
                guard Date() < stopAt else { throw ServerCommand.Failure(message: "no status") }
                try await Task.sleep(for: .milliseconds(100))
            }
        }
        var count = try await invitations()
        // No name unless it is asked for. This server listens for this Mac only, so it can't have one.
        let status = try ServerReading.decode(await ServerCommand.run(binary, arguments + ["status", "--app"]))
        XCTAssertEqual(status.name?.enabled, false)
        XCTAssertEqual(status.name?.unavailable, true)
        XCTAssertNil(status.name?.webOrigin)
        XCTAssertEqual(count.used, 0)
        XCTAssertFalse(count.signedIn)

        let identity = try JSONSerialization.jsonObject(
            with: Data(contentsOf: directory.appending(path: "tls-identity.json"))) as? [String: Any]
        let pem = try XCTUnwrap(identity?["pem"] as? String)
        let body = pem.split(separator: "\n").filter { !$0.hasPrefix("-----") }.joined()
        let der = try XCTUnwrap(Data(base64Encoded: body.filter { !$0.isWhitespace }))
        let certificate = try XCTUnwrap(SecCertificateCreateWithData(nil, der as CFData))
        for (name, covered) in [("fixture-mac.local", true), ("other-mac.local", false)] {
            var trust: SecTrust?
            SecTrustCreateWithCertificates(certificate, SecPolicyCreateSSL(true, name as CFString), &trust)
            let made = try XCTUnwrap(trust)
            SecTrustSetAnchorCertificates(made, [certificate] as CFArray)
            XCTAssertEqual(SecTrustEvaluateWithError(made, nil), covered, name)
        }

        // A new server has no account yet, so the first code comes from `setup`, and the later ones from `invite`.
        do {
            _ = try await ServerCommand.run(binary, arguments + ["invite"])
            XCTFail("A server without an account gave a code.")
        } catch is ServerCommand.Failure {}
        let first = try await ServerCommand.run(binary, arguments + ["setup"])
        XCTAssertNotNil(ServerInvitation(first))
        let second = try await ServerCommand.run(binary, arguments + ["invite"])
        let invitation = try XCTUnwrap(ServerInvitation(second))
        XCTAssertEqual(invitation.origin, "https://fixture-mac.local:\(port)")
        // Without a name the link is the configured address's.
        let link = try await ServerCommand.run(binary, arguments + ["sign-in-link", "--name"])
        XCTAssertTrue(String(decoding: link, as: UTF8.self).hasPrefix("https://fixture-mac.local:\(port)/sign-in#ticket="))

        let payload = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(invitation.text.utf8)) as? [String: Any])
        let redeem = try JSONSerialization.data(withJSONObject: [
            "code": payload["code"], "name": "Fixture phone", "delivery": "bearer",
        ])
        let curl = Process()
        let input = Pipe()
        curl.executableURL = URL(filePath: "/usr/bin/curl")
        curl.arguments = ["-sk", "--fail", "--resolve", "fixture-mac.local:\(port):127.0.0.1", "--data-binary", "@-",
                          "-H", "Content-Type: application/json", "-H", "Idempotency-Key: \(UUID().uuidString.lowercased())",
                          "\(invitation.origin)/v0/pairings/redeem"]
        curl.standardInput = input
        curl.standardOutput = FileHandle.nullDevice
        try curl.run()
        try input.fileHandleForWriting.write(contentsOf: redeem)
        try input.fileHandleForWriting.close()
        curl.waitUntilExit()
        XCTAssertEqual(curl.terminationStatus, 0)
        count = try await invitations()
        XCTAssertEqual(count.used, 1)
        XCTAssertTrue(count.signedIn)
    }
}
