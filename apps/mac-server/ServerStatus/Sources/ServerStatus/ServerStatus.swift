import Foundation

public enum ServerState {
    case running, stopped, starting, stopping, notAnswering

    public var title: String {
        switch self {
        case .running: "Running"
        case .stopped: "Stopped"
        case .starting: "Starting…"
        case .stopping: "Stopping…"
        case .notAnswering: "Not answering"
        }
    }

    public var menuBarLight: ComponentLight {
        switch self {
        case .running: .working
        case .stopped, .notAnswering: .failed
        case .starting, .stopping: .degraded
        }
    }
}

public struct ServerActions: Equatable {
    public var start: Bool
    public var stop: Bool
    public var restart: Bool
    public var open: Bool

    public init(state: ServerState, managesAgent: Bool, hasOrigin: Bool, busy: Bool = false) {
        start = !busy && !managesAgent && state == .stopped
        stop = !busy && managesAgent
        restart = !busy && managesAgent && (state == .running || state == .notAnswering)
        open = state == .running && hasOrigin
    }
}

public enum ComponentLight: String {
    case working, degraded, failed, stopped

    public init(_ state: String?) {
        switch state {
        case "running", "ready": self = .working
        case "failed": self = .failed
        case "stopped", nil: self = .stopped
        default: self = .degraded
        }
    }
}

public struct ServerReading: Decodable {
    public struct Report: Decodable {
        struct Camera: Decodable {
            struct Stream: Decodable { let state: String }
            struct Health: Decodable { let streams: [String: Stream] }
            let value: Health
        }

        public struct Storage: Decodable {
            public let id: String
            public let mounted: Bool
            public let usedBytes: UInt64?
            public let freeBytes: UInt64?
            public let estimatedDays: Double?
            let footageBytes: UInt64?

            public var usage: String {
                guard mounted, let usedBytes, let freeBytes else { return "—" }
                return "\(ServerFormat.bytes(usedBytes)) of \(ServerFormat.bytes(usedBytes + freeBytes))"
            }
        }

        public let atUs: Int64
        public let uptimeUs: UInt64
        public let cpuPercent: Double
        public let memoryBytes: UInt64
        public let lastIncidentUs: Int64?
        let components: [String: String]
        let cameras: [Camera]
        let storage: [Storage]

        public var footage: [Storage] {
            storage.filter { $0.footageBytes != nil || $0.estimatedDays != nil }
        }

        public var cameraCounts: CameraCounts {
            var counts = CameraCounts()
            for camera in cameras {
                let states = camera.value.streams.values.map(\.state)
                if states.contains("live") { counts.live += 1 }
                else if states.allSatisfy({ $0 == "disabled" }) { counts.off += 1 }
                else { counts.notAnswering += 1 }
            }
            return counts
        }
    }

    struct Analysis: Decodable {
        let running: Bool
        let imageDirectory: ImageDirectory?
        struct ImageDirectory: Decodable { let state: String }
    }

    /// The codes that sign a new device in.
    public struct Invitations: Decodable {
        /// How many were used. It goes up when somebody uses one.
        public let used: Int
        /// Whether anybody has ever signed in to this server.
        public let signedIn: Bool
    }

    /// The server's free address under spywake.me, with a certificate that browsers trust.
    public struct Name: Decodable {
        public let enabled: Bool
        /// The server can't have one as things are, for example without a network.
        public let unavailable: Bool
        /// The address is registered and leads to this server's place in its network.
        public let published: Bool
        let origin: String?

        /// Set once the address and its certificate work together, as far as the server knows.
        public var webOrigin: URL? { ServerReading.webOrigin(origin) }

        public init(enabled: Bool, unavailable: Bool = false, published: Bool = false, origin: String? = nil) {
            self.enabled = enabled
            self.unavailable = unavailable
            self.published = published
            self.origin = origin
        }
    }

    public static let componentNames = ["Recording", "Ingest", "Storage", "Index", "Analysis"]
    public let status: Report
    let analysis: Analysis?
    let origin: String?
    public let invitations: Invitations?
    public let name: Name?

    public var webOrigin: URL? { Self.webOrigin(origin) }

    private static func webOrigin(_ origin: String?) -> URL? {
        guard let origin, let url = URL(string: origin), url.scheme == "https",
              url.host != nil, url.user == nil, url.password == nil else { return nil }
        return url
    }

    public var lights: [ComponentLight] {
        var lights = ["recorder", "ingest", "storage", "index"].map { ComponentLight(status.components[$0]) }
        if let analysis {
            let slowed = status.components["analysis"] == "degraded"
            lights.append(analysis.imageDirectory != nil || slowed ? .degraded : analysis.running ? .working : .stopped)
        } else {
            lights.append(ComponentLight(status.components["analysis"]))
        }
        return lights
    }

    public static func decode(_ data: Data) throws -> Self {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(Self.self, from: data)
    }
}

public struct CameraCounts: Equatable {
    public var live = 0
    public var off = 0
    public var notAnswering = 0

    public init(live: Int = 0, off: Int = 0, notAnswering: Int = 0) {
        self.live = live
        self.off = off
        self.notAnswering = notAnswering
    }

    public var summary: String {
        var values = ["\(live) live"]
        if off > 0 { values.append("\(off) off") }
        if notAnswering > 0 { values.append("\(notAnswering) not answering") }
        return values.joined(separator: " · ")
    }
}

public struct Sparkline {
    private var samples: [(time: TimeInterval, value: Double)?]
    private var next = 0
    private var count = 0
    private let window: TimeInterval

    public init(capacity: Int = 90, window: TimeInterval = 180) {
        samples = Array(repeating: nil, count: max(1, capacity))
        self.window = window
    }

    public mutating func append(_ value: Double, at time: TimeInterval) {
        samples[next] = (time, value)
        next = (next + 1) % samples.count
        count = min(count + 1, samples.count)
    }

    public func points(at time: TimeInterval) -> [(x: Double, value: Double)] {
        (0..<count).compactMap { offset in
            let index = (next - count + offset + samples.count) % samples.count
            guard let sample = samples[index], sample.time >= time - window, sample.time <= time else { return nil }
            return ((sample.time - time + window) / window, sample.value)
        }
    }
}

public enum ServerFormat {
    public static func bytes(_ bytes: UInt64) -> String {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .file
        return formatter.string(fromByteCount: Int64(clamping: bytes))
    }

    public static func uptime(_ microseconds: UInt64) -> String {
        let seconds = microseconds / 1_000_000
        let days = seconds / 86_400
        let hours = seconds / 3_600 % 24
        let minutes = seconds / 60 % 60
        if days > 0 { return "\(days)d \(hours)h" }
        if hours > 0 { return "\(hours)h \(minutes)m" }
        if minutes > 0 { return "\(minutes)m \(seconds % 60)s" }
        return "\(seconds)s"
    }

    public static func incident(_ timestamp: Int64?, at now: Int64) -> String {
        guard let timestamp else { return "—" }
        let elapsed = max(0, now - timestamp)
        return elapsed < 5_000_000 ? "Just now" : "\(uptime(UInt64(elapsed))) ago"
    }
}
