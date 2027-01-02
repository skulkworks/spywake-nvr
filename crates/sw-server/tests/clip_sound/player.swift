// Plays files with sound in macOS's own player, which QuickTime Player and iOS use too, and pages in Safari's engine.
//   player system FILE...        how many milliseconds after its white picture each tone is heard, on the film's own clock
//   player web URL SECONDS FILE|TYPE...   the same in play.html; TYPE is empty for a plain file
// Nothing is heard: the tap hands on silence, and so does the page.
import AppKit
import AVFoundation
import WebKit

final class Ear: @unchecked Sendable { var tones: [Double] = []; var quiet = 1e9; var rate = 48_000.0 }

/// A player goes on with its tap for a moment after it was let go.
@MainActor var ears: [Ear] = []

@MainActor func system(_ url: URL) async -> [String: Any] {
    let asset = AVURLAsset(url: url)
    guard let sound = try? await asset.loadTracks(withMediaType: .audio).first else { return ["error": "no sound"] }
    let ear = Ear(), item = AVPlayerItem(asset: asset)
    ears.append(ear)
    var calls = MTAudioProcessingTapCallbacks(version: kMTAudioProcessingTapCallbacksVersion_0, clientInfo: Unmanaged.passUnretained(ear).toOpaque(),
        init: { _, info, out in out.pointee = info }, finalize: nil,
        prepare: { tap, _, format in Unmanaged<Ear>.fromOpaque(MTAudioProcessingTapGetStorage(tap)).takeUnretainedValue().rate = format.pointee.mSampleRate }, unprepare: nil,
        process: { tap, count, _, list, got, flags in
            var range = CMTimeRange()
            guard MTAudioProcessingTapGetSourceAudio(tap, count, list, flags, &range, got) == noErr else { return }
            let ear = Unmanaged<Ear>.fromOpaque(MTAudioProcessingTapGetStorage(tap)).takeUnretainedValue()
            for (n, buffer) in UnsafeMutableAudioBufferListPointer(list).enumerated() {
                guard let data = buffer.mData else { continue }
                if n == 0 {
                    let values = data.assumingMemoryBound(to: Float.self)
                    for i in 0..<got.pointee {
                        if abs(values[i]) > 0.1 {
                            if ear.quiet > ear.rate * 0.3 { ear.tones.append(range.start.seconds + Double(i) / ear.rate) }
                            ear.quiet = 0
                        } else { ear.quiet += 1 }
                    }
                }
                memset(data, 0, Int(buffer.mDataByteSize))
            }
        })
    var tap: MTAudioProcessingTap?
    MTAudioProcessingTapCreate(kCFAllocatorDefault, &calls, kMTAudioProcessingTapCreationFlag_PreEffects, &tap)
    let input = AVMutableAudioMixInputParameters(track: sound)
    input.audioTapProcessor = tap
    let mix = AVMutableAudioMix()
    mix.inputParameters = [input]
    item.audioMix = mix
    let player = AVPlayer(playerItem: item)
    var out: [String: Any] = [:]
    for (name, from, long) in [("play", 0.0, 8.0), ("seek", 1.2, 2.0)] {
        if from > 0 { await player.seek(to: CMTime(seconds: from, preferredTimescale: 600), toleranceBefore: .zero, toleranceAfter: .zero) }
        ear.tones = []
        ear.quiet = 1e9
        player.play()
        try? await Task.sleep(for: .seconds(long))
        player.pause()
        // What was heard before the place it was to start at is what the decoder needs to begin.
        let tones = ear.tones.filter { $0 > from }
        out[name] = ["reached": (player.currentTime().seconds * 10).rounded() / 10, "at": tones.map { Int($0) }, "late": tones.map { Int((($0 - $0.rounded(.down) - 0.5) * 1000).rounded()) }] as [String: Any]
    }
    if let error = item.error { out["error"] = error.localizedDescription }
    return out
}

@MainActor func page(_ url: URL, _ file: String, _ type: String, _ seconds: Double) async -> [String: Any] {
    let config = WKWebViewConfiguration()
    config.mediaTypesRequiringUserActionForPlayback = []
    let web = WKWebView(frame: .init(x: 0, y: 0, width: 640, height: 360), configuration: config)
    let window = NSWindow(contentRect: .init(x: -3000, y: 0, width: 640, height: 360), styleMask: .borderless, backing: .buffered, defer: false)
    window.contentView = web
    window.orderBack(nil)
    web.load(URLRequest(url: url))
    try? await Task.sleep(for: .seconds(1))
    let source = "return JSON.stringify(await check(file, type, seconds))"
    do {
        let text = try await web.callAsyncJavaScript(source, arguments: ["file": file, "type": type, "seconds": seconds], contentWorld: .page) as? String ?? ""
        return (try JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any]) ?? ["error": text]
    } catch { return ["error": error.localizedDescription] }
}

NSApplication.shared.setActivationPolicy(.prohibited)
Task { @MainActor in
    let args = CommandLine.arguments
    var out: [String: Any] = [:]
    let all = args[1] == "system" ? Array(args[2...]) : Array(args[4...])
    for some in stride(from: 0, to: all.count, by: 10).map({ all[$0..<min($0 + 10, all.count)] }) {
        await withTaskGroup(of: (String, Data).self) { group in
            for each in some {
                group.addTask { @MainActor in
                    let parts = each.split(separator: "|", omittingEmptySubsequences: false).map(String.init)
                    let heard = args[1] == "system" ? await system(URL(fileURLWithPath: each))
                        : await page(URL(string: args[2])!, parts[0], parts[1], Double(args[3])!)
                    return (each, try! JSONSerialization.data(withJSONObject: heard))
                }
            }
            for await (name, data) in group { out[name] = try! JSONSerialization.jsonObject(with: data) }
        }
    }
    print(String(data: try! JSONSerialization.data(withJSONObject: out, options: [.sortedKeys, .withoutEscapingSlashes]), encoding: .utf8)!)
    exit(0)
}
NSApplication.shared.run()
