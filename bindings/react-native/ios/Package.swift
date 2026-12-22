// swift-tools-version:5.9
//
// CI/test harness ONLY — this package is NOT how the SDK ships. The pod
// (../MeshSdk.podspec, at the package root so React Native autolinking can
// find it) owns distribution and lists its sources explicitly, so it never
// picks this manifest up. The package exists so `swift test` can
// run the standalone policy-class suites (the "mirrors android/, keep in
// sync" contract) without an Xcode project: the library target compiles
// exactly the Foundation-only helpers those suites cover — nothing that
// imports React, CoreBluetooth, or the Generated UniFFI module.
//
// The storage providers are included for compile coverage: under
// OFFLINE_PROTOCOL_HARNESS_SHIMS, which the library target below defines, they
// bind to the local protocol shims in ProtocolStateStorage.swift instead of
// the Generated ones. Only the file-backed state store is exercised at
// runtime — the Keychain-backed one would touch the developer's login keychain,
// so its policy lives in LegacyStoreAdoption, which is tested directly.
//
// The library target is named OfflineProtocol so the suites' existing
// `@testable import OfflineProtocol` keeps matching the pod module name.
//
// Run locally:  swift test --package-path bindings/react-native/ios
//

import PackageDescription

let package = Package(
    name: "OfflineProtocol",
    platforms: [
        .macOS(.v10_15),
        .iOS(.v13)
    ],
    products: [
        .library(name: "OfflineProtocol", targets: ["OfflineProtocol"])
    ],
    targets: [
        .target(
            name: "OfflineProtocol",
            path: ".",
            // Everything the pod compiles but this harness must not (React /
            // CoreBluetooth / Generated-UniFFI dependents), excluded so
            // SwiftPM doesn't warn about unhandled files.
            exclude: [
                "BRIDGE_MAINTENANCE.md",
                "BleManager.swift",
                "Generated",
                "InternetManager.swift",
                "NostrManager.swift",
                "OfflineProtocolModule.m",
                "OfflineProtocolModule.swift",
                "ProtocolBackgroundProcessor.swift",
                "ProtocolEngineHost.swift",
                "ProtocolErrorBridge.swift",
                "ReferenceStorage.swift",
                "DevelopmentCleartextConfig.swift",
                "AppLabelAliases.swift",
                "ReticulumManager.swift",
                "StorageConformance.swift",
                "TransportBridge.swift",
                "TransportManager.swift",
                "WifiDirectManager.swift",
                "ble",
                "libs",
                "mesh",
                "tests"
            ],
            sources: [
                "AddressDeclarationPolicy.swift",
                "AppLabelReader.swift",
                "BleAppTag.swift",
                "BleDensityPolicy.swift",
                "PeerRssiFeedPolicy.swift",
                "BleHelloPolicy.swift",
                "BleScanPolicy.swift",
                "BleWriteStallPolicy.swift",
                "BleMessageNotificationPolicy.swift",
                "BleServiceInstanceSelection.swift",
                "EncryptionConfigReader.swift",
                "ForcedPresenceCheckQueue.swift",
                "ForegroundReconnectPolicy.swift",
                "InboundFragmentBuffer.swift",
                "LegacyRelayMessage.swift",
                "LegacyStoreAdoption.swift",
                "CustodyConfigReader.swift",
                "MeshRelayConfigReader.swift",
                "MlsSecureStorage.swift",
                "MonotonicClock.swift",
                "NostrQueryTracker.swift",
                "OutboundFragmentQueue.swift",
                "PeerIdentityBinding.swift",
                "PeerLinkResolution.swift",
                "PeerStreamFraming.swift",
                "PeerStreamSession.swift",
                "WebrtcDirectListener.swift",
                "GatewayAttachPolicy.swift",
                "GatewayVerdictTracker.swift",
                "EventReplayRing.swift",
                "InboundEventBuffer.swift",
                "IntegratorEncryptionRemedy.swift",
                "IntegratorLifecycleHints.swift",
                "PeripheralRestorationAgeOutPolicy.swift",
                "PresenceWatchPolicy.swift",
                "ProtocolStateStorage.swift",
                "RecipientInFlightTracker.swift",
                "RelayAnswerPrefixes.swift",
                "RelayControlOpTranslator.swift",
                "RelayGroupSnapshotBridge.swift",
                "RelayRateLimiter.swift",
                "RelayTimestamps.swift",
                "SocketGenerationTracker.swift",
                "StorageNamespace.swift",
                "SupersededLatchPolicy.swift",
                "WriteStallWatchdog.swift"
            ],
            // Not SWIFT_PACKAGE, which SwiftPM defines by itself for every
            // package: see the shims in ProtocolStateStorage.swift.
            swiftSettings: [
                .define("OFFLINE_PROTOCOL_HARNESS_SHIMS")
            ]
        ),
        .testTarget(
            name: "OfflineProtocolTests",
            dependencies: ["OfflineProtocol"],
            path: "tests",
            // The remaining suites cover classes that drag in the Generated
            // UniFFI module or platform frameworks, which this harness cannot
            // compile. They run in the Swift package's CI job, which builds
            // them against the real module (bindings/swift/README.md).
            exclude: [
                "AdapterArgumentReadTests.swift",
                "BleDiscoveryBootstrapPolicyTests.swift",
                "BleVisibilityTests.swift",
                "ConnectionRequestKeyPackageTests.swift",
                "DeviceLinkTtlTests.swift",
                "DeviceNameArgumentTests.swift",
                "MeshControllerTests.swift",
                "ProtocolErrorBridgeTests.swift"
            ],
            sources: [
                "AddressDeclarationPolicyTests.swift",
                "AppLabelReaderTests.swift",
                "BleAppTagTests.swift",
                "BleDensityPolicyTests.swift",
                "PeerRssiFeedPolicyTests.swift",
                "BleHelloPolicyTests.swift",
                "BleScanPolicyTests.swift",
                "BleWriteStallPolicyTests.swift",
                "BleMessageNotificationPolicyTests.swift",
                "BleServiceInstanceSelectionTests.swift",
                "EncryptionConfigReaderTests.swift",
                "ForcedPresenceCheckQueueTests.swift",
                "GatewayAttachPolicyTests.swift",
                "GatewayVerdictTrackerTests.swift",
                "EventReplayRingTests.swift",
                "InboundEventBufferTests.swift",
                "IntegratorLifecycleHintsTests.swift",
                "ForegroundReconnectPolicyTests.swift",
                "InboundFragmentBufferTests.swift",
                "LegacyRelayMessageTests.swift",
                "LegacyStoreAdoptionTests.swift",
                "CustodyConfigReaderTests.swift",
                "MeshRelayConfigReaderTests.swift",
                "NostrQueryTrackerTests.swift",
                "OutboundFragmentQueueTests.swift",
                "PeerIdentityBindingTests.swift",
                "PeerLinkResolutionTests.swift",
                "PeerStreamDialPolicyTests.swift",
                "PeerStreamFramingTests.swift",
                "PeerStreamReaderTests.swift",
                "PeerStreamSessionTests.swift",
                "WebrtcDirectDialledStreamsTests.swift",
                "WebrtcDirectListenerTests.swift",
                "PeripheralRestorationAgeOutPolicyTests.swift",
                "PresenceWatchPolicyTests.swift",
                "ProtocolStateStorageTests.swift",
                "RecipientInFlightTrackerTests.swift",
                "RelayAnswerPrefixesTests.swift",
                "RelayControlOpTranslatorTests.swift",
                "RelayGroupSnapshotBridgeTests.swift",
                "RelayRateLimiterTests.swift",
                "RelayTimestampsTests.swift",
                "SocketGenerationTrackerTests.swift",
                "StorageNamespaceTests.swift",
                "SupersededLatchPolicyTests.swift",
                "WriteStallWatchdogTests.swift"
            ]
        )
    ]
)
