import AppKit
import ServerStatus
import SwiftUI

struct ProcessHistory {
    var cpu = Sparkline()
    var memory = Sparkline()

    mutating func append(_ report: ServerReading.Report) {
        let time = ProcessInfo.processInfo.systemUptime
        cpu.append(report.cpuPercent, at: time)
        memory.append(Double(report.memoryBytes), at: time)
    }
}

struct StatusDashboard: View {
    let reading: ServerReading?
    let history: ProcessHistory
    let state: ServerState
    private static let unknown = "—"
    private static let coreCount = ProcessInfo.processInfo.processorCount

    private var report: ServerReading.Report? { reading?.status }

    private static func lights(_ reading: ServerReading?, state: ServerState) -> [ComponentLight] {
        reading?.lights ?? Array(repeating: (state == .starting || state == .stopping) ? .degraded : .stopped, count: 5)
    }

    private static func details(_ report: ServerReading.Report?) -> [(String, String)] {
        let drive = report?.footage.first(where: \.mounted)
        let days = drive?.estimatedDays.map { $0.formatted(.number.precision(.fractionLength(0...1))) + " days" }
        return [
            ("Cameras", report?.cameraCounts.summary ?? unknown),
            ("Last Incident", report.map { ServerFormat.incident($0.lastIncidentUs, at: $0.atUs) } ?? unknown),
            ("Uptime", report.map { ServerFormat.uptime($0.uptimeUs) } ?? unknown),
            ("Footage Drive", drive?.usage ?? unknown),
            ("Retention", days ?? unknown)
        ]
    }

    private static func cpu(_ report: ServerReading.Report?) -> String {
        guard let report else { return unknown }
        let share = cpuShare(report.cpuPercent, cores: coreCount)
        if share > 0 && share < 0.01 { return "<0.01%" }
        return share.formatted(.number.precision(.fractionLength(0...2))) + "%"
    }

    static func cpuShare(_ percent: Double, cores: Int) -> Double {
        percent / Double(max(1, cores))
    }

    static func fillWidth(_ fraction: Double, width: CGFloat) -> CGFloat {
        fraction > 0 ? min(width, max(3, width * fraction)) : 0
    }

    private static func memory(_ report: ServerReading.Report?) -> String {
        report.map { ServerFormat.bytes($0.memoryBytes) } ?? unknown
    }

    var body: some View {
        let lights = Self.lights(reading, state: state)
        let time = ProcessInfo.processInfo.systemUptime
        let cpu = Self.cpuShare(report?.cpuPercent ?? 0, cores: Self.coreCount)
        let memory = Double(report?.memoryBytes ?? 0)
        let physical = Double(ProcessInfo.processInfo.physicalMemory)
        let cpuPoints = history.cpu.points(at: time)
        let memoryPoints = history.memory.points(at: time)
        VStack(spacing: 9) {
            HStack(spacing: 0) {
                ForEach(ServerReading.componentNames.indices, id: \.self) { index in
                    let light = lights[index]
                    let label = ServerReading.componentNames[index]
                    VStack(spacing: 4) {
                        Circle().fill(Color(nsColor: light.systemColor)).frame(width: 8, height: 8)
                        Text(label).font(.caption2).fixedSize().foregroundStyle(.secondary)
                    }
                    .frame(maxWidth: .infinity)
                    .accessibilityLabel("\(label): \(light.rawValue)")
                }
            }
            Divider()
            VStack(spacing: 6) {
                metric("CPU", Self.cpu(report), fraction: cpu / 100, points: cpuPoints, minimumScale: 1)
                metric("Memory", Self.memory(report), fraction: memory / max(1, physical),
                       points: memoryPoints, minimumScale: 1_000_000)
            }
            Divider()
            let details = Self.details(report)
            VStack(spacing: 5) {
                ForEach(details.indices, id: \.self) { index in
                    if index == 2 { Divider().padding(.vertical, 3) }
                    HStack(spacing: 6) {
                        Text(details[index].0).fixedSize().foregroundStyle(.secondary)
                        Spacer(minLength: 0)
                        Text(details[index].1).monospacedDigit()
                            .multilineTextAlignment(.trailing).fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
        }
        .font(.callout)
        .padding(.horizontal, 10)
        .padding(.vertical, 10)
        .frame(width: 232)
    }

    private func metric(_ label: String, _ value: String, fraction: Double,
                        points: [(x: Double, value: Double)], minimumScale: Double) -> some View {
        HStack(spacing: 6) {
            Text(label).foregroundStyle(.secondary).fixedSize().frame(minWidth: 50, alignment: .leading)
            GeometryReader { geometry in
                Capsule().fill(.secondary.opacity(0.18))
                Capsule().fill(Color.accentColor)
                    .frame(width: Self.fillWidth(fraction, width: geometry.size.width))
            }.frame(height: 4)
            Text(value).monospacedDigit().fixedSize().frame(minWidth: 54, alignment: .trailing)
            Canvas { context, size in
                guard let first = points.first, let last = points.last else { return }
                let span = last.x - first.x
                let inset: CGFloat = 2
                if span <= 0 {
                    context.fill(Path(ellipseIn: CGRect(x: size.width - 4, y: size.height / 2 - 2,
                                                       width: 4, height: 4)), with: .color(.accentColor))
                    return
                }
                let lowest = points.map(\.value).min() ?? 0
                let highest = points.map(\.value).max() ?? 0
                let midpoint = (lowest + highest) / 2
                let range = max(highest - lowest, minimumScale)
                let path = Path { path in
                    for (index, sample) in points.enumerated() {
                        let x = inset + (sample.x - first.x) / span * (size.width - 2 * inset)
                        let y = size.height / 2 - (sample.value - midpoint) / range * (size.height - 2 * inset)
                        let point = CGPoint(x: x, y: y)
                        if index == 0 { path.move(to: point) } else { path.addLine(to: point) }
                    }
                }
                context.stroke(path, with: .color(.accentColor),
                               style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
            }
            .frame(width: 62, height: 22)
            .accessibilityHidden(true)
        }.accessibilityElement(children: .combine)
    }
}
