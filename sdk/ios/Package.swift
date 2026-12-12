// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "TheMatrixEngine",
    platforms: [.iOS(.v15)],
    products: [.library(name: "TheMatrixEngine", targets: ["TheMatrixEngine"])],
    targets: [
        .binaryTarget(name: "TheMatrixEngineFFI", path: "TheMatrixEngineFFI.xcframework"),
        .target(name: "TheMatrixEngine", dependencies: ["TheMatrixEngineFFI"],
                linkerSettings: [.linkedFramework("Security"), .linkedFramework("SystemConfiguration"),
                                 .linkedFramework("CoreFoundation"), .linkedLibrary("z"),
                                 .linkedLibrary("resolv"), .linkedLibrary("c++")]),
        .testTarget(name: "EngineSmokeTests", dependencies: ["TheMatrixEngine"])
    ]
)
