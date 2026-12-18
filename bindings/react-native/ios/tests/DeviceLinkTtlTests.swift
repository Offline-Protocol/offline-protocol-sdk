import XCTest
@testable import OfflineProtocol

/// `ProtocolEngineHostBridge.deviceLinkTtl`, the iOS twin of Android's
/// `DeviceLinkTtlTest`. The link-code lifetime arrives beside the other
/// arguments from Flutter and nested in `options` from React Native. A value
/// that is not a whole 32-bit unsigned number is refused by name, never
/// narrowed into a lifetime the application did not ask for (ADR 0042).
/// Flutter has no JavaScript guard in front of this, so this parser is its
/// only check.
///
/// The bridge file needs the Generated module, so the SwiftPM harness leaves
/// this suite out and the Swift package job runs it.
final class DeviceLinkTtlTests: XCTestCase {

    private func ttl(_ m: [String: Any]) throws -> UInt32? {
        try ProtocolEngineHostBridge.deviceLinkTtl(m)
    }

    func testAbsentMeansTheCoresDefault() throws {
        XCTAssertNil(try ttl([:]))
        XCTAssertNil(try ttl(["options": [String: Any]()]))
        XCTAssertNil(try ttl(["ttlSecs": NSNull()]))
        XCTAssertNil(try ttl(["options": ["ttlSecs": NSNull()]]))
    }

    func testFlutterSendsItAtTheTopLevel() throws {
        XCTAssertEqual(try ttl(["ttlSecs": NSNumber(value: 120)]), 120)
    }

    func testReactNativeNestsItInOptionsAsADouble() throws {
        XCTAssertEqual(try ttl(["options": ["ttlSecs": NSNumber(value: 600.0)]]), 600)
    }

    func testTheRangeIsTheCoresToJudge() throws {
        XCTAssertEqual(try ttl(["ttlSecs": NSNumber(value: 5.0)]), 5)
    }

    func testAValueNoLifetimeCanBeIsRefused() {
        let bad: [Double] = [600.5, -1.0, .nan, .infinity, 4_294_967_296.0]
        for value in bad {
            XCTAssertThrowsError(try ttl(["ttlSecs": NSNumber(value: value)]), "\(value)")
            XCTAssertThrowsError(
                try ttl(["options": ["ttlSecs": NSNumber(value: value)]]), "\(value) in options"
            )
        }
        XCTAssertThrowsError(try ttl(["ttlSecs": "600"]))
    }

    func testABooleanIsRefusedAsAndroidRefusesIt() {
        XCTAssertThrowsError(try ttl(["ttlSecs": NSNumber(value: true)]))
        XCTAssertThrowsError(try ttl(["options": ["ttlSecs": NSNumber(value: false)]]))
    }
}
