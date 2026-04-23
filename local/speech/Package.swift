// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "StackChanSpeech",
    platforms: [
        .macOS(.v14)
    ],
    products: [
        .executable(name: "StackChanSpeech", targets: ["StackChanSpeech"])
    ],
    targets: [
        .executableTarget(
            name: "StackChanSpeech",
            path: "Sources"
        )
    ]
)
