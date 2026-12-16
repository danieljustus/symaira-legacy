// swift-tools-version: 6.1
import PackageDescription

// Spike prototype for issue #1561: a small, offscreen WebKit host that a
// symbrowse daemon can own without touching Safari, safaridriver or the
// person's desktop. It is deliberately a standalone SwiftPM package so the
// Rust workspace stays free of Swift build coupling.
let package = Package(
    name: "symbrowse-webkit-helper",
    platforms: [.macOS(.v15)],
    products: [
        .executable(name: "symbrowse-webkit-helper", targets: ["SymbrowseWebKitHelper"]),
    ],
    targets: [
        .executableTarget(
            name: "SymbrowseWebKitHelper",
            path: "Sources/SymbrowseWebKitHelper",
            swiftSettings: [
                // The target compiles in the Swift 6 language mode (the
                // package's tools 6.1 default); #1582.
                .enableUpcomingFeature("ExistentialAny"),
            ]
        ),
    ]
)
