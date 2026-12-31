import Foundation
import Observation
import ServerStatus

/// Whether the app was just installed: the server's folder isn't there yet, or is empty. Whether macOS has the server
/// registered says nothing, because that outlives deleting the app and its folder.
enum DataFolder {
    static func isNew(_ path: String, isMounted: (_ disk: String) -> Bool = isMounted) -> Bool {
        let parts = path.split(separator: "/")
        // The server's folder may be on a disk that isn't connected. macOS can leave an empty folder in its place.
        if parts.count > 1, parts[0] == "Volumes", !isMounted("/Volumes/\(parts[1])") { return false }
        let files = FileManager.default
        // The link itself, not what it leads to, which may be on such a disk too.
        guard (try? files.attributesOfItem(atPath: path)) != nil else { return true }
        return (try? files.contentsOfDirectory(atPath: path))?.isEmpty == true
    }

    static func isMounted(_ disk: String) -> Bool {
        let volume = try? URL(filePath: disk).resourceValues(forKeys: [.volumeURLKey]).volume
        return volume.map { $0.path != "/" } ?? false
    }
}

/// The addresses a new installation gets before its server starts for the first time, so that phones and other
/// computers at home can reach it.
enum FirstAddress {
    /// The first is Spywake's own. The others are for a Mac where another program has it.
    static let ports: ClosedRange<UInt16> = 8765...8774

    /// Nil when an address was already chosen, when this Mac has no name in its network, or when the server refuses it.
    /// Then nothing is set, and only this Mac can reach the server.
    static func choose(
        listen: String?, origin: String?, host: String?,
        isFree: (UInt16) -> Bool, isValid: @Sendable (_ listen: String, _ origin: String) async -> Bool
    ) async -> (listen: String, origin: String)? {
        guard listen == nil, origin == nil, let host, !host.isEmpty,
              let port = ports.first(where: isFree) else { return nil }
        // Browsers write names in lower case, and the server takes an address only as a browser writes it.
        let chosen = (listen: "0.0.0.0:\(port)", origin: "https://\(host.lowercased()).local:\(port)")
        return await isValid(chosen.listen, chosen.origin) ? chosen : nil
    }

    /// Whether no other program has the port, on any address of this Mac.
    static func isFree(_ port: UInt16) -> Bool {
        let descriptor = socket(AF_INET, SOCK_STREAM, 0)
        guard descriptor >= 0 else { return false }
        defer { close(descriptor) }
        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = port.bigEndian
        return withUnsafePointer(to: &address) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                bind(descriptor, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) == 0
            }
        }
    }
}

/// What `spywake invite` and `spywake setup` print. It signs a device in, so it is never logged or saved.
struct ServerInvitation: Equatable {
    let origin: String
    let fingerprint: String
    /// What the QR code holds: the same text as the web client's (`pairingText` in web/src/ui/settings/qr.ts).
    let text: String
    let expires: Date

    private struct Output: Decodable {
        struct Invitation: Decodable {
            let payload: Payload
            let expiresUs: Int64
        }
        struct Payload: Decodable {
            let origin, installationId, spkiSha256, code: String
        }
        let invitation: Invitation
        let certificateSha256: String
    }

    init?(_ output: Data) {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        guard let output = try? decoder.decode(Output.self, from: output) else { return nil }
        let payload = output.invitation.payload
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        // Written out by hand, because JSONEncoder doesn't keep an order.
        let fields = [("origin", payload.origin), ("installation_id", payload.installationId),
                      ("spki_sha256", payload.spkiSha256), ("code", payload.code)].compactMap { name, value in
            (try? encoder.encode(value)).map { "\"\(name)\":" + String(decoding: $0, as: UTF8.self) }
        }
        origin = payload.origin
        fingerprint = output.certificateSha256
        text = "{" + fields.joined(separator: ",") + "}"
        expires = Date(timeIntervalSince1970: Double(output.invitation.expiresUs) / 1_000_000)
    }

    /// The server listens for this Mac only, so the code is of no use on another device.
    var onlyThisMac: Bool {
        guard let host = URL(string: origin)?.host() else { return true }
        return host == "localhost" || host.hasPrefix("127.") || host == "::1"
    }
}

/// What a new installation still has to tell its server about the free address: to get one, or to give it up. Kept in
/// the app's settings until the server has done it. Servers from before this have no such setting.
enum AddressWish: String {
    static let key = "AutomaticAddress"
    case on, off, done

    /// Whether the server has to be told, now that it says how things are. Nil when there is nothing left to tell.
    func change(_ name: ServerReading.Name) -> Bool? {
        switch self {
        case .on where !name.enabled: true
        case .off where name.enabled: false
        default: nil
        }
    }

    /// It is done once, so a later change in Settings stays.
    func after(_ name: ServerReading.Name) -> AddressWish { change(name) == nil ? .done : self }
}

/// What the window for setting up and for adding a phone shows. The app tells it how the server is every two seconds
/// while the window is open, and it keeps a code that works.
@MainActor @Observable
final class SetupModel {
    enum Phase { case starting, needsApproval, stopped, notAnswering, running }

    /// The free address that browsers trust, from asking for it to opening it.
    enum Address: Equatable {
        /// The server has none and gets none.
        case none
        case registering, certificate, checking
        case ready(URL)
        /// It takes too long. The server goes on trying.
        case late
        /// The server has it, but this Mac can't open it.
        case blocked
        /// The person didn't want to wait.
        case skipped

        var waiting: Bool { [.registering, .certificate, .checking].contains(self) }
    }

    /// The window waits this long for the address before it offers the way without it.
    static let patience: TimeInterval = 240
    /// The last check goes on this long before the window says that this Mac can't open the address. Some routers never
    /// let it be looked up, and more waiting doesn't help there.
    static let checkPatience: TimeInterval = 30
    /// Between two tries to open the address from this Mac.
    static let checkEvery: TimeInterval = 5

    /// A new code is fetched this long before the old one runs out.
    static let renewal: TimeInterval = 60

    /// Nobody has signed in yet: the window welcomes them and offers to set up in the browser.
    let welcome: Bool
    private(set) var phase = Phase.starting
    private(set) var invitation: ServerInvitation?
    /// The server gave a code, so it has an account that the browser can be signed in to.
    private(set) var ready = false
    /// A code was used while the window was open.
    private(set) var added = false
    /// The server is running but gave no code when it was last asked.
    private(set) var failed = false

    private(set) var address = Address.none

    @ObservationIgnored private let opens: (URL) async -> Bool
    @ObservationIgnored private(set) var checking: Task<Void, Never>?
    @ObservationIgnored private var opened: URL?
    @ObservationIgnored private var checked: Date?
    @ObservationIgnored private var since: Date?
    @ObservationIgnored private var checkingSince: Date?
    @ObservationIgnored private var skipped = false
    @ObservationIgnored private var refused = false

    @ObservationIgnored private let fetch: () async -> ServerInvitation?
    @ObservationIgnored private(set) var fetching: Task<Void, Never>?
    @ObservationIgnored private var used: Int?

    init(welcome: Bool, opens: @escaping (URL) async -> Bool = ServerCommand.opens,
         fetch: @escaping () async -> ServerInvitation?) {
        self.welcome = welcome
        self.opens = opens
        self.fetch = fetch
    }

    /// The browser can be opened now, at the free address or without it.
    var canSetUp: Bool { ready && phase == .running && !address.waiting }

    /// Goes on without the address for now. The server still gets it.
    func skipAddress() {
        skipped = true
        address = .skipped
    }

    /// The person doesn't want one.
    func refuseAddress() {
        refused = true
        address = .none
    }

    /// `wanted`: the server is about to be told to get one.
    func update(_ name: ServerReading.Name?, wanted: Bool, now: Date = .now) {
        guard welcome, !refused, phase == .running, let name else { return }
        // One that listens for this Mac only can't have one.
        guard name.enabled || wanted && invitation?.onlyThisMac != true else {
            address = .none
            return
        }
        let start = since ?? now
        since = start
        // It is only looked up once the server says that it is there: a lookup before that would be remembered as "not
        // there" for minutes.
        guard let origin = name.webOrigin else {
            opened = nil
            checkingSince = nil
            address = skipped ? .skipped
                : now.timeIntervalSince(start) >= Self.patience ? .late : name.published ? .certificate : .registering
            return
        }
        if opened == origin {
            address = .ready(origin)
            return
        }
        let firstCheck = checkingSince ?? now
        checkingSince = firstCheck
        address = skipped ? .skipped : now.timeIntervalSince(firstCheck) >= Self.checkPatience ? .blocked : .checking
        guard checking == nil, checked.map({ now.timeIntervalSince($0) >= Self.checkEvery }) ?? true else { return }
        checked = now
        checking = Task {
            let opens = await opens(origin)
            checking = nil
            guard opens, !refused else { return }
            opened = origin
            address = .ready(origin)
        }
    }

    /// `used` counts the codes that were used on this server so far.
    func update(_ phase: Phase, used: Int?, now: Date = .now) {
        self.phase = phase
        guard phase == .running else {
            // It may come back with another address.
            invitation = nil
            return
        }
        if let used {
            if let before = self.used, used > before, invitation != nil {
                invitation = nil
                added = true
            }
            self.used = used
        }
        if let invitation, invitation.expires <= now { self.invitation = nil }
        guard fetching == nil, invitation.map({ $0.expires.timeIntervalSince(now) <= Self.renewal }) ?? true
        else { return }
        fetching = Task {
            let new = await fetch()
            fetching = nil
            failed = new == nil
            guard let new, self.phase == .running else { return }
            invitation = new
            ready = true
        }
    }
}
