import AppKit
import ServerStatus
import ServiceManagement
import SwiftUI
import SystemConfiguration

/// Looks for new versions of this app. A protocol, so the tests run without the updater.
@MainActor
protocol ServerUpdates: AnyObject {
    /// The new version that was found, until it is installed.
    var available: String? { get }
    var canCheck: Bool { get }
    var automatic: Bool { get set }
    var onChange: () -> Void { get set }
    func check()
}

@MainActor
final class ServerAppDelegate: NSObject, NSApplicationDelegate, NSMenuDelegate, NSMenuItemValidation,
    NSWindowDelegate {
    private static let agentName = "com.spywake.server.plist"
    private let agent = SMAppService.agent(plistName: agentName)
    private let defaults = UserDefaults.standard
    private let binary = Bundle.main.bundleURL.appending(path: "Contents/MacOS/spywake")
    private var directory: URL!
    private var statusItem: NSStatusItem?
    private var statusIcon: ServerStatusIcon?
    private var dashboardMenu: NSMenu?
    private var dockPopupOpen = false
    private var dashboard: NSHostingView<StatusDashboard>?
    private var timer: Timer?
    private var state = ServerState.stopped { didSet { updateSetup() } }
    private var reading: ServerReading?
    private var history = ProcessHistory()
    private var polling = false
    private var operation = 0
    private var busy = false
    private var started: Date?
    private var awaitsApproval = false
    private var telling = false
    private var setup: SetupModel?
    private var setupWindow: NSWindow?
    private var networkWindow: NSWindow?
    var makeUpdates: (() -> any ServerUpdates)?
    var updates: (any ServerUpdates)?

    private var socketPresent: Bool {
        guard let directory else { return false }
        return FileManager.default.fileExists(atPath: directory.appending(path: "control.sock").path)
    }

    private var statusArguments: [String] { ["--data-dir", directory.path, "status", "--app"] }
    private var showDock: Bool { defaults.bool(forKey: "ShowInDock") }
    private var showBar: Bool { defaults.bool(forKey: "ShowInMenuBar") }
    private var managesAgent: Bool { agent.status == .enabled || agent.status == .requiresApproval }
    private var actions: ServerActions {
        ServerActions(state: state, managesAgent: managesAgent, hasOrigin: reading?.webOrigin != nil, busy: busy)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        defaults.register(defaults: ["ShowInDock": true, "ShowInMenuBar": true])
        if Self.runsFromDownload(Bundle.main.bundlePath) {
            showError("Drag Spywake Server to the Applications folder first, then open it there.")
            NSApp.terminate(nil)
            return
        }
        if !showDock && !showBar { defaults.set(true, forKey: "ShowInMenuBar") }
        let home = FileManager.default.homeDirectoryForCurrentUser
        let path = defaults.string(forKey: "DataDirectory").map { ($0 as NSString).expandingTildeInPath }
        if let path, !path.hasPrefix("/") {
            showError("DataDirectory must be an absolute path.")
            NSApp.terminate(nil)
            return
        }
        directory = path.map { URL(filePath: $0, directoryHint: .isDirectory) }
            ?? home.appending(path: "Library/Application Support/Spywake Server", directoryHint: .isDirectory)
        applyVisibility()
        updates = makeUpdates?()
        updates?.onChange = { [weak self] in self?.updateMenu() }
        installMainMenu()
        schedule(open: false)
        let build = Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String
        let updated = Self.serverIsOlder(lastBuild: defaults.string(forKey: "LastBuild"), build: build)
        defaults.set(build, forKey: "LastBuild")
        let new = DataFolder.isNew(directory.path)
        if new { defaults.set(directory.path, forKey: "PendingSetupDirectory") }
        // Opens again with the app until somebody has signed in.
        if setupPending { showSetup() }
        if updated && !new && agent.status == .enabled {
            restartUpdatedServer()
            return
        }
        if new { startNewInstallation() } else { poll() }
    }

    /// Gives the server an address that other devices can reach, then starts it for the first time.
    private func startNewInstallation() {
        busy = true
        state = .starting
        updateMenu()
        defaults.set(AddressWish.on.rawValue, forKey: AddressWish.key)
        Task {
            if managesAgent {
                // Left from an installation that was deleted. Its server may still run, without its folder, and it ends
                // before the new one looks for a port.
                try? await agent.unregister()
                for _ in 1...40 where !FirstAddress.isFree(FirstAddress.ports.lowerBound) {
                    try? await Task.sleep(for: .milliseconds(250))
                }
            }
            let address = await FirstAddress.choose(
                listen: defaults.string(forKey: "ListenAddress"), origin: defaults.string(forKey: "Origin"),
                host: SCDynamicStoreCopyLocalHostName(nil) as String?, isFree: FirstAddress.isFree
            ) { [binary] listen, origin in
                // macOS checks a new program before it runs for the first time, which can outlast a command's two seconds.
                for _ in 1...5 {
                    do {
                        return try await NetworkSettings.validationMessage(binary: binary, listen: listen, origin: origin) == nil
                    } catch {}
                }
                return false
            }
            if let address {
                defaults.set(address.listen, forKey: "ListenAddress")
                defaults.set(address.origin, forKey: "Origin")
                // The server reads them as it starts.
                defaults.synchronize()
            }
            changeServer(stop: false, start: true, new: true)
        }
    }

    /// Opened from the disk image, or from the hidden folder macOS runs a downloaded app in. The server would be set up
    /// at a place that goes away.
    nonisolated static func runsFromDownload(_ path: String) -> Bool {
        path.contains("/AppTranslocation/") || path.hasPrefix("/Volumes/") && !path.contains("/Applications/")
    }

    /// The server goes on running when this app is replaced, so it is still the old one when the app opens again.
    nonisolated static func serverIsOlder(lastBuild: String?, build: String?) -> Bool {
        lastBuild != nil && lastBuild != build
    }

    private func restartUpdatedServer() {
        busy = true
        operation += 1
        started = Date()
        state = .starting
        updateMenu()
        Task {
            // Asks launchd for the new program under the same job, so nothing has to be allowed again.
            let restarted = await Self.kickstart(["-k"])
            busy = false
            if restarted { poll() } else { changeServer(stop: true, start: true) }
        }
    }

    private static func kickstart(_ options: [String] = []) async -> Bool {
        let job = "gui/\(getuid())/com.spywake.server"
        return await ServerCommand.succeeds(URL(filePath: "/bin/launchctl"), ["kickstart"] + options + [job])
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        guard showDock, !dockPopupOpen, sender.modalWindow == nil else { return false }
        // Coming back from the browser.
        if setupWindow != nil {
            showSetup()
            return false
        }
        let pointer = NSEvent.mouseLocation
        dockPopupOpen = true
        DispatchQueue.main.async { [weak self] in self?.openDockDashboard(at: pointer) }
        return false
    }

    private func openDockDashboard(at pointer: NSPoint) {
        defer { dockPopupOpen = false }
        guard let screen = NSScreen.screens.first(where: { $0.frame.contains(pointer) }) ?? NSScreen.main else { return }
        let dock = UserDefaults(suiteName: "com.apple.dock")
        let sizeKey = dock?.bool(forKey: "magnification") == true ? "largesize" : "tilesize"
        let menu = sharedDashboardMenu()
        menu.update()
        let origin = Self.dockPopupOrigin(
            pointer: pointer, screen: screen.frame, visible: screen.visibleFrame, menu: menu.size,
            edge: dock?.string(forKey: "orientation") ?? "bottom",
            tile: dock?.object(forKey: sizeKey) as? CGFloat ?? 64
        )
        menu.popUp(positioning: nil, at: origin, in: nil)
    }

    nonisolated static func dockPopupOrigin(
        pointer: NSPoint, screen: NSRect, visible: NSRect, menu: NSSize, edge: String, tile: CGFloat
    ) -> NSPoint {
        // The visible frame leaves only a thin strip when the Dock auto-hides.
        let clearance = max(32, tile) / 2 + 8
        let x: CGFloat
        let y: CGFloat
        switch edge {
        case "left":
            x = max(visible.minX + 8, min(pointer.x, screen.minX + 2 * clearance) + clearance)
            y = pointer.y + menu.height / 2
        case "right":
            x = min(visible.maxX - 8, max(pointer.x, screen.maxX - 2 * clearance) - clearance) - menu.width
            y = pointer.y + menu.height / 2
        default:
            x = pointer.x - menu.width / 2
            y = max(visible.minY + 8, min(pointer.y, screen.minY + 2 * clearance) + clearance) + menu.height
        }
        return NSPoint(
            x: max(visible.minX, min(x, visible.maxX - menu.width)),
            y: min(visible.maxY, max(y, visible.minY + menu.height))
        )
    }

    func sharedDashboardMenu() -> NSMenu {
        if let dashboardMenu { return dashboardMenu }
        let menu = NSMenu()
        menu.delegate = self
        dashboardMenu = menu
        fill(menu, showsDashboard: true)
        return menu
    }

    func applicationDockMenu(_ sender: NSApplication) -> NSMenu? {
        // The Dock copies the menu, so it needs a fresh status result before this callback returns.
        if !busy {
            operation += 1
            let data = socketPresent ? try? ServerCommand.read(binary, statusArguments) : nil
            apply(data.flatMap { try? ServerReading.decode($0) }, socketPresent: socketPresent)
        }
        return makeDockMenu(controls: actions)
    }

    func makeDockMenu(controls: ServerActions) -> NSMenu {
        let menu = NSMenu()
        // Keep the snapshot's enablement when AppKit updates the menu for the Dock.
        menu.autoenablesItems = false
        fill(menu, showsDashboard: false, controls: controls)
        return menu
    }

    func menuWillOpen(_ menu: NSMenu) {
        guard menu === dashboardMenu else { return }
        statusIcon?.menuOpen = !dockPopupOpen
        schedule(open: true)
        poll()
    }

    func menuDidClose(_ menu: NSMenu) {
        guard menu === dashboardMenu else { return }
        statusIcon?.menuOpen = false
        schedule(open: false)
    }

    private func schedule(open: Bool) {
        timer?.invalidate()
        let timer = Timer(timeInterval: open || setup != nil ? 2 : 10, repeats: true) { [weak self] _ in
            MainActor.assumeIsolated { self?.poll() }
        }
        RunLoop.main.add(timer, forMode: .common)
        if open { RunLoop.main.add(timer, forMode: .eventTracking) }
        self.timer = timer
    }

    private func poll() {
        guard !polling, !busy else { return }
        guard socketPresent else {
            apply(nil, socketPresent: false)
            return
        }
        polling = true
        let operationAtStart = operation
        let executable = binary
        let arguments = statusArguments
        DispatchQueue.global(qos: .utility).async { [weak self] in
            let data = try? ServerCommand.read(executable, arguments)
            // NSMenu tracks in its own run-loop mode. Deliver the sample there as well as in the default mode.
            RunLoop.main.perform(inModes: [.default, .eventTracking]) { [weak self] in
                MainActor.assumeIsolated { self?.finishPoll(data, operationAtStart: operationAtStart) }
            }
        }
    }

    private func finishPoll(_ data: Data?, operationAtStart: Int) {
        polling = false
        guard !busy else { return }
        guard operationAtStart == operation else {
            poll()
            return
        }
        let stillPresent = socketPresent
        apply(stillPresent ? data.flatMap { try? ServerReading.decode($0) } : nil, socketPresent: stillPresent)
    }

    private func apply(_ value: ServerReading?, socketPresent: Bool) {
        let previous = state
        let oldUptime = reading?.status.uptimeUs
        reading = value
        let approval = agent.status
        // Allowed just now in System Settings, so it is only starting.
        if awaitsApproval && approval == .enabled { started = Date() }
        awaitsApproval = approval == .requiresApproval
        if let value {
            started = nil
            state = .running
            if let oldUptime, value.status.uptimeUs < oldUptime { history = ProcessHistory() }
            history.append(value.status)
            if setupPending && value.invitations?.signedIn == true {
                defaults.removeObject(forKey: "PendingSetupDirectory")
            }
            tellAddressWish(value.name)
        } else if !awaitsApproval, let started, Date().timeIntervalSince(started) < 12 {
            state = .starting
        } else {
            state = socketPresent || approval == .enabled ? .notAnswering : .stopped
        }
        if value == nil && previous == .running { history = ProcessHistory() }
        updateMenu()
    }

    private func applyVisibility() {
        NSApp.setActivationPolicy(showDock ? .regular : .accessory)
        if showBar && statusItem == nil {
            let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
            if let button = item.button {
                let icon = ServerStatusIcon(button: button)
                icon.light = state.menuBarLight
                statusIcon = icon
                button.setAccessibilityLabel("Spywake Server")
            }
            statusItem = item
            item.menu = sharedDashboardMenu()
        } else if !showBar, let item = statusItem {
            NSStatusBar.system.removeStatusItem(item)
            statusItem = nil
            statusIcon = nil
        }
    }

    private func installMainMenu() {
        let main = NSMenu()
        let app = main.addItem(withTitle: "Spywake Server", action: nil, keyEquivalent: "")
        let menu = NSMenu()
        menu.addItem(item("About Spywake Server…", #selector(showAbout)))
        menu.addItem(updateItem())
        menu.addItem(.separator())
        menu.addItem(item("Open Web UI", #selector(openWebUI), key: "o"))
        menu.addItem(item("Restart", #selector(restartServer), key: "r"))
        menu.addItem(.separator())
        menu.addItem(item("Quit Spywake Server", #selector(quit), key: "q"))
        app.submenu = menu
        NSApp.mainMenu = main
    }

    private func item(_ title: String, _ action: Selector? = nil, key: String = "") -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        if action != nil { item.target = self }
        return item
    }

    private func updateItem() -> NSMenuItem {
        let item = item(Self.updateTitle(nil), #selector(checkForUpdates))
        item.tag = 4
        return item
    }

    nonisolated static func updateTitle(_ version: String?) -> String {
        version.map { "Update to \($0)…" } ?? "Check for Updates…"
    }

    private func fill(_ menu: NSMenu, showsDashboard: Bool, controls: ServerActions? = nil) {
        if showsDashboard {
            let view = NSHostingView(rootView: StatusDashboard(reading: reading, history: history, state: state))
            view.frame.size = view.fittingSize
            let info = item("Server statistics")
            info.view = view
            menu.addItem(info)
            dashboard = view
        } else {
            menu.addItem(statusLine())
        }
        menu.addItem(.separator())
        menu.addItem(item("Open Web UI", #selector(openWebUI), key: "o"))
        menu.addItem(.separator())
        menu.addItem(item("Start", #selector(startServer)))
        menu.addItem(item("Stop…", #selector(stopServer)))
        menu.addItem(item("Restart…", #selector(restartServer), key: "r"))
        guard showsDashboard else {
            updateMenu(menu, controls: controls)
            return
        }
        menu.addItem(.separator())
        let settings = item("Settings")
        let submenu = NSMenu()
        submenu.autoenablesItems = menu.autoenablesItems
        submenu.addItem(item("Show in Menu Bar", #selector(toggleBar)))
        submenu.addItem(item("Show in Dock", #selector(toggleDock)))
        submenu.addItem(item("Open at Login", #selector(toggleLogin)))
        submenu.addItem(.separator())
        submenu.addItem(item("\(SetupView.addTitle)…", #selector(addDevice)))
        submenu.addItem(item("Network…", #selector(showNetworkSettings)))
        submenu.addItem(item("Check for Updates Automatically", #selector(toggleUpdates)))
        settings.submenu = submenu
        menu.addItem(settings)
        let approval = item("Allow server in Login Items…", #selector(openLoginSettings))
        approval.tag = 1
        menu.addItem(approval)
        menu.addItem(statusLine())
        let quitHint = item("Server stays on after Quit")
        quitHint.tag = 3
        menu.addItem(quitHint)
        menu.addItem(.separator())
        menu.addItem(updateItem())
        menu.addItem(item("About Spywake Server…", #selector(showAbout)))
        menu.addItem(item("Quit", #selector(quit), key: "q"))
        updateMenu(menu, controls: controls)
    }

    private func statusLine() -> NSMenuItem {
        let line = item("Server: \(state.title)")
        line.tag = 2
        return line
    }

    private func updateMenu(_ menu: NSMenu? = nil, controls: ServerActions? = nil) {
        guard let menu = menu ?? dashboardMenu else { return }
        if menu === dashboardMenu {
            if let dashboard {
                dashboard.rootView = StatusDashboard(reading: reading, history: history, state: state)
                let size = dashboard.fittingSize
                if size != dashboard.frame.size {
                    dashboard.frame.size = size
                    if let info = menu.items.first { menu.itemChanged(info) }
                }
                dashboard.layoutSubtreeIfNeeded()
                dashboard.displayIfNeeded()
            }
            statusIcon?.light = state.menuBarLight
            statusItem?.button?.setAccessibilityHelp("Server: \(state.title)")
        }
        menu.item(withTag: 1)?.isHidden = agent.status != .requiresApproval
        menu.item(withTag: 2)?.title = "Server: \(state.title)"
        menu.item(withTag: 3)?.isHidden = state != .running
        for menu in [menu, NSApp?.mainMenu?.items.first?.submenu] {
            menu?.item(withTag: 4)?.title = Self.updateTitle(updates?.available)
        }
        let controls = controls ?? actions
        for item in menu.items + menu.items.flatMap({ $0.submenu?.items ?? [] }) where !item.isSeparatorItem {
            item.isEnabled = item.submenu != nil || (item.action != nil && validateMenuItem(item, controls: controls))
        }
    }

    func validateMenuItem(_ item: NSMenuItem) -> Bool {
        validateMenuItem(item, controls: actions)
    }

    private func validateMenuItem(_ item: NSMenuItem, controls: ServerActions) -> Bool {
        switch item.action {
        case #selector(openWebUI): return controls.open
        case #selector(startServer): return controls.start
        case #selector(stopServer): return controls.stop
        case #selector(restartServer): return controls.restart
        case #selector(toggleBar):
            item.state = showBar ? .on : .off
            return showDock || !showBar
        case #selector(toggleDock):
            item.state = showDock ? .on : .off
            return showBar || !showDock
        case #selector(checkForUpdates): return updates?.canCheck == true
        case #selector(toggleUpdates):
            item.state = updates?.automatic == true ? .on : .off
            return updates != nil
        case #selector(toggleLogin):
            let status = SMAppService.mainApp.status
            item.state = (status == .enabled || status == .requiresApproval) ? .on : .off
            return true
        default: return true
        }
    }

    @objc private func openWebUI() {
        guard actions.open, let origin = reading?.webOrigin else { return }
        // Only for installations that began with a free address. The browsers of the others know the server, their session
        // and their settings by the address it always had.
        let named = addressWish == nil ? nil : reading?.name?.webOrigin
        Task {
            var opened = origin
            if let named, await ServerCommand.opens(named) { opened = named }
            let url = await ServerCommand.webURL(binary, directory: directory, origin: opened, name: opened == named)
            NSWorkspace.shared.open(url)
        }
    }

    private var addressWish: AddressWish? { defaults.string(forKey: AddressWish.key).flatMap(AddressWish.init) }

    /// Asked again with every reading until the server has done it: it may have no network yet, or be busy with the name.
    private func tellAddressWish(_ name: ServerReading.Name?) {
        guard let wish = addressWish, wish != .done, let name, !telling else { return }
        defaults.set(wish.after(name).rawValue, forKey: AddressWish.key)
        guard let on = wish.change(name), !on || !name.unavailable else { return }
        telling = true
        Task {
            _ = try? await ServerCommand.run(binary, ["--data-dir", directory.path, "name", on ? "on" : "off"])
            telling = false
        }
    }

    private func refuseAddress() {
        setup?.refuseAddress()
        defaults.set(AddressWish.off.rawValue, forKey: AddressWish.key)
        poll()
    }

    @objc private func showNetworkSettings() {
        if let networkWindow, networkWindow.isVisible {
            NSApp.activate()
            networkWindow.makeKeyAndOrderFront(nil)
            return
        }
        let window = NSWindow(contentViewController: NSViewController())
        let view = NSHostingView(rootView: NetworkSettings(
            binary: binary,
            listen: defaults.string(forKey: "ListenAddress") ?? "",
            origin: defaults.string(forKey: "Origin") ?? "",
            onSave: { [weak self, weak window] listen, origin in
                guard let self, let window, window.isVisible else { return }
                defaults.set(listen.isEmpty ? nil : listen, forKey: "ListenAddress")
                defaults.set(origin.isEmpty ? nil : origin, forKey: "Origin")
                window.close()
            },
            onCancel: { [weak window] in window?.close() }
        ))
        window.contentViewController?.view = view
        window.styleMask = [.titled, .closable]
        window.title = "Spywake Server Network"
        window.isReleasedWhenClosed = false
        window.setContentSize(view.fittingSize)
        window.center()
        networkWindow = window
        NSApp.activate()
        window.makeKeyAndOrderFront(nil)
    }

    @objc private func toggleBar() {
        guard showDock || !showBar else { return }
        defaults.set(!showBar, forKey: "ShowInMenuBar")
        applyVisibility()
        updateMenu()
    }

    @objc private func toggleDock() {
        guard showBar || !showDock else { return }
        defaults.set(!showDock, forKey: "ShowInDock")
        applyVisibility()
        updateMenu()
    }

    @objc private func toggleLogin() {
        let login = SMAppService.mainApp
        do {
            if login.status == .enabled || login.status == .requiresApproval { try login.unregister() }
            else { try login.register() }
        } catch {
            if login.status == .requiresApproval { openLoginSettings() }
            else { showError(error.localizedDescription) }
        }
        updateMenu()
    }

    @objc private func checkForUpdates() {
        NSApp.activate()
        updates?.check()
    }

    @objc private func toggleUpdates() {
        updates?.automatic.toggle()
        updateMenu()
    }

    @objc private func openLoginSettings() { SMAppService.openSystemSettingsLoginItems() }

    @objc private func startServer() {
        guard actions.start else { return }
        changeServer(stop: false, start: true)
    }

    @objc private func stopServer() {
        guard actions.stop, confirm("Stop") else { return }
        changeServer(stop: true, start: false)
    }

    @objc private func restartServer() {
        guard actions.restart, confirm("Restart") else { return }
        changeServer(stop: true, start: true)
    }

    private func changeServer(stop: Bool, start: Bool, new: Bool = false) {
        busy = true
        operation += 1
        started = nil
        reading = nil
        history = ProcessHistory()
        state = stop ? .stopping : .starting
        updateMenu()
        Task {
            do {
                if stop { try await agent.unregister() }
                if start {
                    started = Date()
                    state = .starting
                    updateMenu()
                    do { try agent.register() } catch where new && agent.status == .enabled {}
                    // Registered already, or left over from a deleted app: launchd may not have started it.
                    if new { _ = await Self.kickstart() }
                }
            } catch {
                // The setup window says it, with a button that opens them.
                if agent.status == .requiresApproval { if setup == nil { openLoginSettings() } }
                else { showError(error.localizedDescription) }
            }
            busy = false
            poll()
        }
    }

    private func confirm(_ operation: String) -> Bool {
        let alert = NSAlert()
        alert.messageText = "\(operation) the server?"
        alert.informativeText = "Recording \(operation == "Stop" ? "will stop." : "will pause while the server restarts.")"
        alert.addButton(withTitle: "Cancel")
        alert.addButton(withTitle: operation)
        NSApp.activate()
        return alert.runModal() == .alertSecondButtonReturn
    }

    private func showError(_ detail: String) {
        let alert = NSAlert()
        alert.messageText = "Spywake Server"
        alert.informativeText = detail
        NSApp.activate()
        alert.runModal()
    }

    @objc private func showAbout() {
        NSApp.activate()
        let notices = Bundle.main.url(forResource: "THIRD-PARTY-NOTICES", withExtension: "txt")
        NSApp.orderFrontStandardAboutPanel(options: [.credits: Self.credits(notices: notices)])
    }

    /// Where the server's source and licence are. The web client has the same address in web/src/ui/source.ts.
    static let source = URL(string: "https://github.com/skulkworks/spywake-nvr")!

    /// What the About window says under the version. A build that isn't handed out has no `notices`.
    static func credits(notices: URL?) -> NSAttributedString {
        let credits = NSMutableAttributedString(string: "Quitting this app leaves the server running.\n\nSpywake Server is free software.\n")
        credits.append(NSAttributedString(string: "Source code and licence", attributes: [.link: source]))
        if let notices {
            credits.append(NSAttributedString(string: "\n"))
            credits.append(NSAttributedString(string: "Software by others in Spywake", attributes: [.link: notices]))
        }
        return credits
    }

    @objc private func quit() { NSApp.terminate(nil) }

    private var setupPending: Bool { defaults.string(forKey: "PendingSetupDirectory") == directory.path }

    @objc private func addDevice() {
        showSetup()
        updateSetup()
        poll()
    }

    private func showSetup() {
        NSApp.activate()
        if let setupWindow {
            setupWindow.makeKeyAndOrderFront(nil)
            return
        }
        let model = SetupModel(welcome: setupPending) { [binary, directory] in
            guard let directory else { return nil }
            // Only `setup` makes the account of a new server. Once it has one, `invite` leaves earlier codes working.
            for command in ["invite", "setup"] {
                if let output = try? await ServerCommand.run(binary, ["--data-dir", directory.path, command]),
                   let invitation = ServerInvitation(output) { return invitation }
            }
            return nil
        }
        let browser = NSWorkspace.shared.urlForApplication(toOpen: URL(string: "https://localhost")!)
        let window = NSWindow(contentViewController: NSHostingController(rootView: SetupView(
            model: model, icon: NSApp.applicationIconImage,
            browser: .init(browser.flatMap { Bundle(url: $0)?.bundleIdentifier }),
            setUp: { [weak self] in self?.openWebUI() },
            refuseAddress: { [weak self] in self?.refuseAddress() },
            start: { [weak self] in self?.startServer() },
            allow: { [weak self] in self?.openLoginSettings() },
            network: { [weak self] in self?.showNetworkSettings() }
        )))
        window.styleMask = [.titled, .closable, .miniaturizable]
        window.title = model.welcome ? SetupView.title : SetupView.addTitle
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.isReleasedWhenClosed = false
        window.delegate = self
        // The view gives the window its size only after it is on the screen, too late for the middle.
        if let view = window.contentView { window.setContentSize(view.fittingSize) }
        window.center()
        setup = model
        setupWindow = window
        schedule(open: false)
        window.makeKeyAndOrderFront(nil)
    }

    private func updateSetup() {
        guard let setup else { return }
        let phase: SetupModel.Phase = switch state {
        case .running: .running
        case _ where agent.status == .requiresApproval: .needsApproval
        case .starting: .starting
        case .stopped, .stopping: .stopped
        case .notAnswering: .notAnswering
        }
        setup.update(phase, used: reading?.invitations?.used)
        setup.update(reading?.name, wanted: addressWish == .on)
    }

    func windowWillClose(_ notification: Notification) {
        guard notification.object as? NSWindow === setupWindow else { return }
        // The code goes with the window.
        setup = nil
        setupWindow = nil
        schedule(open: false)
    }
}
