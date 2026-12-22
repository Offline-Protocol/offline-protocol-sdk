import XCTest
@testable import OfflineProtocol

/// The visibility mode as the host holds it: which values it takes, where it
/// reads them, and how long they last. That nothing advertises while hidden
/// needs a radio; `react_native_a_hidden_device_still_publishes_its_identity`
/// in the FFI crate holds the shape of that gate.
///
/// Needs `ProtocolEngineHost`, so the SwiftPM harness leaves it out and the
/// Swift package job runs it.
final class BleVisibilityTests: XCTestCase {

    override func setUp() {
        super.setUp()
        ProtocolEngineHost.bleHidden = false
    }

    override func tearDown() {
        ProtocolEngineHost.bleHidden = false
        super.tearDown()
    }

    private func makeHost() -> ProtocolEngineHost {
        ProtocolEngineHost(onDiagnostic: { _, _, _ in })
    }

    private func config(_ visibility: Any) -> [String: Any] {
        ["transports": ["ble": ["visibility": visibility]]]
    }

    func testANewHostInTheSameProcessKeepsTheDeviceHidden() throws {
        // A React Native reload builds a new module, and with it a new host.
        try makeHost().setBleVisibility("hidden")
        let reloaded = makeHost()
        try reloaded.applyConfiguredBleVisibility(rawConfig: [:])
        XCTAssertTrue(ProtocolEngineHost.bleHidden)

        try reloaded.setBleVisibility("everyone")
        XCTAssertFalse(ProtocolEngineHost.bleHidden)
    }

    func testTheConfigurationSetsTheMode() throws {
        try makeHost().applyConfiguredBleVisibility(rawConfig: config("hidden"))
        XCTAssertTrue(ProtocolEngineHost.bleHidden)
        try makeHost().applyConfiguredBleVisibility(rawConfig: config("everyone"))
        XCTAssertFalse(ProtocolEngineHost.bleHidden)
    }

    func testARefusedValueLeavesAHiddenDeviceHidden() throws {
        let host = makeHost()
        try host.setBleVisibility("hidden")
        for bad in ["", "Everyone", "none", "contacts"] {
            XCTAssertThrowsError(try host.setBleVisibility(bad))
            XCTAssertThrowsError(try host.applyConfiguredBleVisibility(rawConfig: config(bad)))
        }
        XCTAssertThrowsError(try host.applyConfiguredBleVisibility(rawConfig: config(1)))
        XCTAssertTrue(ProtocolEngineHost.bleHidden)
    }
}
