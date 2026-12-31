import AppKit
import CoreImage.CIFilterBuiltins
import SwiftUI

/// The first window of a new installation, and later the window that adds a phone.
struct SetupView: View {
    /// What to click in the browser to go on after its warning.
    enum Browser {
        case safari, chrome, other

        init(_ identifier: String?) {
            switch identifier {
            case "com.apple.Safari": self = .safari
            case "com.google.Chrome": self = .chrome
            default: self = .other
            }
        }

        var hint: String {
            let why = "because the server made its own certificate."
            return switch self {
            case .safari: "Safari will warn you first, \(why) Click Show Details, then “visit this website”, then Visit Website."
            case .chrome: "Chrome will warn you first, \(why) Click Advanced, then the “Proceed to” link."
            case .other: "Your browser will warn you first, \(why) Open the details there and go on to the page."
            }
        }
    }

    static let title = "Welcome to Spywake"
    static let addTitle = "Add an iPhone or iPad"

    let model: SetupModel
    let icon: NSImage
    let browser: Browser
    let setUp: () -> Void
    let refuseAddress: () -> Void
    let start: () -> Void
    let allow: () -> Void
    let network: () -> Void
    @State var showsDetails = false

    // The accent and the ink on it, as in the apps (SpywakeTheme.swift).
    private static let accent = Color(.sRGB, red: 1, green: 0x74 / 255, blue: 0)
    private static let ink = Color(.sRGB, red: 0x10 / 255, green: 0x0F / 255, blue: 0x18 / 255)

    var body: some View {
        VStack(spacing: 18) {
            if model.welcome {
                welcome
                Divider()
            }
            addDevice
            if let invitation = model.invitation { details(invitation) }
        }
        .padding(.horizontal, 28)
        .padding(.top, model.welcome ? 0 : 8)
        .padding(.bottom, 22)
        .frame(width: 500)
        .fixedSize(horizontal: false, vertical: true)
    }

    private var welcome: some View {
        VStack(spacing: 12) {
            Image(nsImage: icon).resizable().frame(width: 64, height: 64).accessibilityHidden(true)
            Text(Self.title).font(.largeTitle.bold()).accessibilityAddTraits(.isHeader)
            status(running: "The server is running on this Mac.")
            Button(action: setUp) {
                Text("Set Up Spywake").font(.title3.weight(.semibold))
                    .foregroundStyle(model.canSetUp ? Self.ink : .secondary)
                    .padding(.horizontal, 28).padding(.vertical, 5)
            }
            .buttonStyle(.borderedProminent)
            .controlSize(.large)
            .tint(Self.accent)
            .keyboardShortcut(.defaultAction)
            .disabled(!model.canSetUp)
            .padding(.top, 4)
            address.font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
        }
    }

    /// How far the free address is, or what to expect from the browser without it.
    @ViewBuilder private var address: some View {
        switch model.address {
        case .registering, .certificate, .checking:
            Text("Getting a free address for your server, so your browser trusts it. This takes a minute or two.")
            HStack(spacing: 18) {
                step("Address", .registering)
                step("Certificate", .certificate)
                step("Last check", .checking)
            }
            HStack(spacing: 18) {
                Button("Go On Without It") { model.skipAddress() }
                Button("Don’t Use One", action: refuseAddress)
            }
            .buttonStyle(.link).foregroundStyle(Color(nsColor: .linkColor))
        case .ready:
            Text("Your server has a free address that your browser trusts.")
        case .late:
            Text("The free address isn’t ready yet. The server goes on trying, and Spywake uses it when it works.")
            Text(browser.hint)
        case .blocked:
            Text("This Mac can’t open the server’s free address. Some routers don’t allow such addresses.")
            Text(browser.hint)
        case .skipped, .none:
            Text(browser.hint)
        }
    }

    private func step(_ name: String, _ step: SetupModel.Address) -> some View {
        let order: [SetupModel.Address] = [.registering, .certificate, .checking]
        let left = (order.firstIndex(of: step) ?? 0) - (order.firstIndex(of: model.address) ?? 0)
        return HStack(spacing: 5) {
            Group {
                if left == 0 {
                    ProgressView().controlSize(.mini)
                } else {
                    Image(systemName: left < 0 ? "checkmark.circle.fill" : "circle")
                        .foregroundStyle(left < 0 ? AnyShapeStyle(.green) : AnyShapeStyle(.tertiary))
                }
            }
            .frame(width: 14, height: 14)
            Text(name).foregroundStyle(left > 0 ? .secondary : .primary)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(name)
        .accessibilityValue(left < 0 ? "Done" : left == 0 ? "In progress" : "Not started")
    }

    /// How the server is, with the one thing to do about it.
    @ViewBuilder private func status(running: String) -> some View {
        switch model.phase {
        case .running: Text(running)
        case .starting:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Starting the server…")
            }
        case .needsApproval:
            Text("macOS needs your permission to run the server. In System Settings, turn on Spywake Server under Login Items.")
                .multilineTextAlignment(model.welcome ? .center : .leading)
            Button("Open Login Items…", action: allow)
        case .stopped:
            Text("The server is stopped.")
            Button("Start Server", action: start)
        case .notAnswering:
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("The server isn’t answering. Trying again…")
            }
        }
    }

    private var addDevice: some View {
        HStack(alignment: .center, spacing: 22) {
            code
            VStack(alignment: .leading, spacing: 10) {
                Text(model.welcome ? "Add your iPhone or iPad" : Self.addTitle)
                    .font(.title2.bold()).accessibilityAddTraits(.isHeader)
                if model.phase != .running && !model.welcome {
                    status(running: "")
                } else if model.invitation?.onlyThisMac == true {
                    Text("Phones can’t reach this server yet, because it has no address in your network. Add one under Network, then restart the server.")
                    Button("Network…", action: network)
                } else {
                    Text("Open Spywake there and scan this code.")
                    Text("Tap “Use an invitation code”, then “Scan invitation”. Use the same network as this Mac.")
                        .font(.callout).foregroundStyle(.secondary)
                    if model.added {
                        Label {
                            Text("Added. This is a new code, for the next one.")
                        } icon: {
                            Image(systemName: "checkmark.circle.fill").foregroundStyle(.green)
                        }
                        .font(.callout)
                    } else {
                        Text("A code works once.").font(.callout).foregroundStyle(.secondary)
                    }
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    @ViewBuilder private var code: some View {
        if let invitation = model.invitation, !invitation.onlyThisMac, let code = QRCode(invitation.text) {
            Image(code.image, scale: 2, label: Text("Code for adding an iPhone or iPad"))
                .interpolation(.none)
                .clipShape(.rect(cornerRadius: 8))
                .overlay { RoundedRectangle(cornerRadius: 8).strokeBorder(.separator) }
                .accessibilityHint("Scan it with Spywake on the other device.")
        } else {
            RoundedRectangle(cornerRadius: 8).fill(.quaternary.opacity(0.5))
                .frame(width: 207, height: 207)
                .overlay {
                    if model.phase == .running && model.invitation == nil {
                        VStack(spacing: 10) {
                            ProgressView().controlSize(.small)
                            Text(model.failed ? "The server gave no code. Trying again…" : "Getting a code…")
                                .font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
                        }
                        .padding(16)
                    } else {
                        Image(systemName: "qrcode").font(.system(size: 56)).foregroundStyle(.tertiary)
                            .accessibilityHidden(true)
                    }
                }
        }
    }

    private func details(_ invitation: ServerInvitation) -> some View {
        DisclosureGroup("Details", isExpanded: $showsDetails) {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    if model.address != .none {
                        if case .ready(let origin) = model.address { detail("Free address", origin.absoluteString) }
                        Text("For the free address, our service gets a random name and this server’s address at home, such as 192.168.1.20. Anybody can look both up, and the name is in the public list of certificates. No pictures are sent, and not your name.")
                            .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    }
                    detail(model.address == .none ? "Address" : "Address at home", invitation.origin)
                    detail("Certificate fingerprint", invitation.fingerprint)
                    detail("Invitation", invitation.text)
                        .overlay(alignment: .topTrailing) {
                            Button("Copy Invitation") {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(invitation.text, forType: .string)
                            }
                            .controlSize(.small)
                        }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            // The whole window still fits on a small screen.
            .frame(maxHeight: 190).scrollBounceBehavior(.basedOnSize)
            .padding(.top, 8)
        }
        .font(.callout)
    }

    private func detail(_ name: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(name).foregroundStyle(.secondary)
            Text(value).font(.caption.monospaced()).textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A QR code with its light margin, dark on white.
struct QRCode {
    /// The margin that readers need, in modules.
    static let quiet = 4
    /// Pixels a module: three points on a Retina screen, and halved without a remainder on others.
    static let scale = 6
    let image: CGImage

    init?(_ text: String) {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        // As the web client's code.
        filter.correctionLevel = "M"
        guard let output = filter.outputImage,
              let code = CIContext().createCGImage(output, from: output.extent) else { return nil }
        let side = (code.width + 2 * Self.quiet) * Self.scale
        guard let context = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8, bytesPerRow: 0,
                                      space: CGColorSpaceCreateDeviceGray(), bitmapInfo: 0) else { return nil }
        context.setFillColor(gray: 1, alpha: 1)
        context.fill(CGRect(x: 0, y: 0, width: side, height: side))
        context.interpolationQuality = .none
        context.draw(code, in: CGRect(x: Self.quiet * Self.scale, y: Self.quiet * Self.scale,
                                      width: code.width * Self.scale, height: code.height * Self.scale))
        guard let image = context.makeImage() else { return nil }
        self.image = image
    }
}
