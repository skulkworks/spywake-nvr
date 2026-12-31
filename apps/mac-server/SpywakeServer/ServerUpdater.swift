import Foundation
import Sparkle

/// Finds and installs new versions of Spywake Server with Sparkle. The address of the list of versions and the key its
/// downloads are signed with are in Info.plist (project.yml).
@MainActor
final class ServerUpdater: NSObject, ServerUpdates, @preconcurrency SPUUpdaterDelegate {
    var onChange: () -> Void = {}
    private(set) var available: String?
    private var controller: SPUStandardUpdaterController!

    override init() {
        super.init()
        #if DEBUG
        let start = false
        #else
        let start = true
        #endif
        controller = SPUStandardUpdaterController(startingUpdater: start, updaterDelegate: self, userDriverDelegate: nil)
    }

    var canCheck: Bool { controller.updater.canCheckForUpdates }
    var automatic: Bool {
        get { controller.updater.automaticallyChecksForUpdates }
        set { controller.updater.automaticallyChecksForUpdates = newValue }
    }

    func check() { controller.updater.checkForUpdates() }

    func updater(_ updater: SPUUpdater, didFindValidUpdate item: SUAppcastItem) { found(item.displayVersionString) }
    func updaterDidNotFindUpdate(_ updater: SPUUpdater) { found(nil) }

    private func found(_ version: String?) {
        available = version
        onChange()
    }
}
