import AppKit

@main
enum SpywakeServerApp {
    @MainActor
    static func main() {
        let app = NSApplication.shared
        let delegate = ServerAppDelegate()
        delegate.makeUpdates = { ServerUpdater() }
        app.delegate = delegate
        withExtendedLifetime(delegate) { app.run() }
    }
}
