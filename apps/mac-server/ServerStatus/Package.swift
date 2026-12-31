// swift-tools-version: 6.2
import PackageDescription

/// What the server says about itself, as the app reads it.
let package = Package(
    name: "ServerStatus",
    platforms: [.macOS(.v26)],
    products: [.library(name: "ServerStatus", targets: ["ServerStatus"])],
    targets: [.target(name: "ServerStatus", swiftSettings: [.unsafeFlags(["-Osize"], .when(configuration: .release))])]
)
