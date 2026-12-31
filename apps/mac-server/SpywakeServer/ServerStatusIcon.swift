import AppKit
import ServerStatus

extension ComponentLight {
    var systemColor: NSColor {
        switch self {
        case .working: .systemGreen
        case .failed: .systemRed
        case .degraded: .systemOrange
        case .stopped: .tertiaryLabelColor
        }
    }
}

final class ServerStatusIcon: NSView {
    private static let side: CGFloat = 18
    private let ship = NSImage(size: NSSize(width: side, height: side))

    var light = ComponentLight.failed {
        didSet { if oldValue != light { needsDisplay = true } }
    }

    var menuOpen = false {
        didSet { needsDisplay = true }
    }

    init(button: NSStatusBarButton) {
        super.init(frame: .zero)
        for scale in 1...2 {
            guard let url = Bundle.main.url(forResource: "SpywakeServerShip@\(scale)x", withExtension: "png"),
                  let data = try? Data(contentsOf: url),
                  let representation = NSBitmapImageRep(data: data) else { continue }
            representation.size = ship.size
            ship.addRepresentation(representation)
        }
        translatesAutoresizingMaskIntoConstraints = false
        button.addSubview(self)
        NSLayoutConstraint.activate([
            centerXAnchor.constraint(equalTo: button.centerXAnchor),
            centerYAnchor.constraint(equalTo: button.centerYAnchor),
            widthAnchor.constraint(equalToConstant: Self.side),
            heightAnchor.constraint(equalToConstant: Self.side)
        ])
    }

    required init?(coder: NSCoder) { nil }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        needsDisplay = true
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let context = NSGraphicsContext.current?.cgContext else { return }
        let highlighted = menuOpen || (superview as? NSStatusBarButton)?.isHighlighted == true
        effectiveAppearance.performAsCurrentDrawingAppearance {
            context.saveGState()
            context.beginTransparencyLayer(auxiliaryInfo: nil)
            ship.draw(in: bounds)
            context.setBlendMode(.sourceIn)
            let label = highlighted ? NSColor.selectedMenuItemTextColor : NSColor.labelColor
            context.setFillColor(label.cgColor)
            context.fill(bounds)
            context.endTransparencyLayer()
            context.restoreGState()

            // The SVG uses a top-down 100-unit grid. AppKit's origin is at the lower left.
            let center = NSPoint(x: bounds.width * 0.8, y: bounds.height * 0.2)
            let radius = bounds.width * 0.14
            context.setFillColor(light.systemColor.cgColor)
            context.fillEllipse(in: NSRect(x: center.x - radius, y: center.y - radius,
                                          width: 2 * radius, height: 2 * radius))
        }
    }
}
