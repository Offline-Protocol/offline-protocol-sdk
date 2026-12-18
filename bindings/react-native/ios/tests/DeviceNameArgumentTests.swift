import XCTest
@testable import OfflineProtocol

/// `ProtocolEngineHostBridge.deviceNameArgument`, the iOS twin of Android's
/// `DeviceNameArgumentTest`. A name is a string; absent, `NSNull` and the nil
/// the React Native module boxes into its argument map all clear it. Anything
/// else is refused by name, never read as a clear, which would erase the name
/// the user gave (ADR 0043).
///
/// The bridge file needs the Generated module, so the SwiftPM harness leaves
/// this suite out and the Swift package job runs it.
final class DeviceNameArgumentTests: XCTestCase {

    private func name(_ m: [String: Any]) throws -> String? {
        try ProtocolEngineHostBridge.deviceNameArgument(m)
    }

    func testAStringIsTheName() throws {
        XCTAssertEqual(try name(["name": "Laptop"]), "Laptop")
    }

    func testEveryKindOfNilClearsIt() throws {
        XCTAssertNil(try name([:]))
        XCTAssertNil(try name(["name": NSNull()]))
        // What the React Native module passes for a JavaScript null.
        let boxed: String? = nil
        XCTAssertNil(try name(["name": boxed as Any]))
        let some: String? = "Phone"
        XCTAssertEqual(try name(["name": some as Any]), "Phone")
    }

    func testAnythingElseIsRefused() {
        XCTAssertThrowsError(try name(["name": NSNumber(value: 42)]))
        XCTAssertThrowsError(try name(["name": ["Laptop"]]))
    }
}
