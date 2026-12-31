//
// PeerLinkResolutionTests.swift
// OfflineProtocol
//

import XCTest
@testable import OfflineProtocol

final class PeerLinkResolutionTests: XCTestCase {
    private let peer = "off1peer"
    // Ordered so the stale identifier sorts first: a lookup that took the
    // first match it met, as the registry's dictionary walk could, picks it.
    private let stale = UUID(uuidString: "00000000-0000-0000-0000-000000000001")!
    private let fresh = UUID(uuidString: "00000000-0000-0000-0000-000000000002")!
    private let other = UUID(uuidString: "00000000-0000-0000-0000-000000000003")!

    /// The third volume run: the peer rotated its address, was verified on
    /// the new identifier, and the old one still mapped to it. Sending on the
    /// old one found no connection for 25 minutes.
    func testASendGoesToTheConnectedLinkWhenAStaleIdentifierAlsoMapsToThePeer() {
        let chosen = PeerLinkResolution.preferredIdentifier(
            for: peer,
            peripheralDeviceIds: [stale: peer, fresh: peer, other: "off1other"],
            centralDeviceIds: [:],
            isConnected: { $0 == self.fresh }
        )
        XCTAssertEqual(chosen, fresh)
    }

    func testWithNoConnectedLinkTheChoiceIsStableAndPrefersThePeripheralRole() {
        let chosen = PeerLinkResolution.preferredIdentifier(
            for: peer,
            peripheralDeviceIds: [fresh: peer, stale: peer],
            centralDeviceIds: [other: peer],
            isConnected: { _ in false }
        )
        XCTAssertEqual(chosen, stale)
        XCTAssertEqual(
            PeerLinkResolution.preferredIdentifier(
                for: peer,
                peripheralDeviceIds: [:],
                centralDeviceIds: [other: peer],
                isConnected: { _ in false }
            ),
            other
        )
        XCTAssertNil(
            PeerLinkResolution.preferredIdentifier(
                for: peer,
                peripheralDeviceIds: [other: "off1other"],
                centralDeviceIds: [:],
                isConnected: { _ in true }
            )
        )
    }

    /// A peer that started over with a new identity comes back under the
    /// identifier its old address was kept for. The kept mapping is from a
    /// link that has ended, so the proof wins and the old peer is let go.
    func testAHelloReplacesAMappingLeftFromAnEndedLink() {
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: "off1new", mapped: "off1old", provedOnThisLink: false),
            .bind(displacing: "off1old")
        )
    }

    /// Two SDK apps on one phone share its link, and each writes a hello. The
    /// link carries one peer, so the second never takes it from the first.
    func testAHelloNeverRebindsALinkThatProvedItsPeer() {
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: "off1second", mapped: "off1first", provedOnThisLink: true),
            .refuse(bound: "off1first")
        )
    }

    /// A peer whose app was killed is reported lost while its mapping stays.
    /// Its hello has to announce it again, or it stays lost while its messages
    /// arrive: restart 10 of the 2026-12-28 device run.
    func testAReturningPeerIsAnnouncedAgain() {
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: peer, mapped: peer, provedOnThisLink: false),
            .bind(displacing: nil)
        )
    }

    /// The link was dropped to ask after its peer. Its proof went with it, and
    /// another app on that phone says hello before the redial.
    func testAnIdentifierIsHeldForThePeerARedialAsksAfter() {
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(
                peerId: "off1other", mapped: peer, provedOnThisLink: false, waitedFor: peer
            ),
            .refuse(bound: peer)
        )
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: peer, mapped: peer, provedOnThisLink: false, waitedFor: peer),
            .bind(displacing: nil),
            "the peer itself is back"
        )
        let now = Date()
        let known = PeerLinkResolution.KnownPeer(peerId: peer, dialFrom: now, waitUntil: now)
        XCTAssertTrue(known.isDialHeld(at: now.addingTimeInterval(-1)), "its app is given time to come back")
        XCTAssertFalse(known.isDialHeld(at: now))
        XCTAssertTrue(known.isWaitedFor(at: now.addingTimeInterval(-1)))
        XCTAssertFalse(known.isWaitedFor(at: now), "not for good")
    }

    /// Our own link is up and its handshake still running. It reads who is
    /// there, so another app's hello waits. The mapped peer's own hello does
    /// not: it may have been reported lost, and that handshake can fail.
    func testAHelloDuringOurOwnHandshakeIsRefusedOnlyForAnotherPeer() {
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(
                peerId: "off1other", mapped: peer, provedOnThisLink: false, ownLinkUp: true
            ),
            .refuse(bound: peer)
        )
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: peer, mapped: peer, provedOnThisLink: false, ownLinkUp: true),
            .bind(displacing: nil)
        )
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: peer, mapped: nil, provedOnThisLink: false, ownLinkUp: true),
            .bind(displacing: nil)
        )
    }

    func testAHelloBindsAnUnmappedLinkAndLeavesItsOwnAlone() {
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: peer, mapped: nil, provedOnThisLink: false),
            .bind(displacing: nil)
        )
        XCTAssertEqual(
            PeerLinkResolution.resolveHello(peerId: peer, mapped: peer, provedOnThisLink: true),
            .known
        )
    }

    func testVerifyingOnANewIdentifierRetiresTheDisconnectedOnesOnly() {
        let third = UUID()
        let retired = PeerLinkResolution.superseded(
            by: fresh,
            deviceId: peer,
            peripheralDeviceIds: [stale: peer, fresh: peer, third: peer, other: "off1other"],
            isConnected: { $0 == third }
        )
        XCTAssertEqual(retired, [stale], "a connected second link stays; another peer's never goes")
    }

    func testTheMonitorDialsAnUnidentifiedPeripheralOnlyWhileItAdvertises() {
        let now = Date()
        XCTAssertTrue(PeerLinkResolution.monitorShouldRedial(identified: false, lastAdvertisedAt: now.addingTimeInterval(-5), now: now))
        XCTAssertFalse(PeerLinkResolution.monitorShouldRedial(identified: false, lastAdvertisedAt: now.addingTimeInterval(-61), now: now))
        XCTAssertFalse(PeerLinkResolution.monitorShouldRedial(identified: false, lastAdvertisedAt: nil, now: now))
        // A known peer that went quiet is still reconnected: rotation is
        // handled by retiring the identifier, not by the monitor giving up.
        XCTAssertTrue(PeerLinkResolution.monitorShouldRedial(identified: true, lastAdvertisedAt: nil, now: now))
    }

    /// Run 5: Android advertised on `stale` (the link the stall teardown
    /// cancelled) and was also connected and verified on `fresh`. The timed-out
    /// redial of `stale` must not lose the peer, and `stale` must not be
    /// dialled while `fresh` is up.
    func testAPeerConnectedOnAnotherIdentifierHasALiveLink() {
        let links = PeerLinkResolution.otherLiveLinks(
            of: peer,
            excluding: stale,
            peripheralDeviceIds: [stale: peer, fresh: peer, other: "off1other"],
            centralDeviceIds: [stale: peer, fresh: peer],
            isConnected: { $0 == self.fresh },
            isSubscribed: { $0 == self.fresh }
        )
        XCTAssertEqual(links, [fresh], "one link, counted once though it is in both roles")
    }

    func testWithNoOtherLinkThePeerIsLost() {
        XCTAssertEqual(
            PeerLinkResolution.otherLiveLinks(
                of: peer,
                excluding: stale,
                peripheralDeviceIds: [stale: peer, fresh: peer],
                centralDeviceIds: [:],
                isConnected: { _ in false },
                isSubscribed: { _ in false }
            ),
            [],
            "a mapped identifier that is not connected is not a link"
        )
        XCTAssertEqual(
            PeerLinkResolution.otherLiveLinks(
                of: peer,
                excluding: stale,
                peripheralDeviceIds: [stale: peer],
                centralDeviceIds: [stale: peer],
                isConnected: { $0 == self.stale },
                isSubscribed: { $0 == self.stale }
            ),
            [],
            "the identifier that dropped never counts for itself"
        )
    }

    func testAVerifiedSubscribedCentralIsALink() {
        XCTAssertEqual(
            PeerLinkResolution.otherLiveLinks(
                of: peer,
                excluding: stale,
                peripheralDeviceIds: [stale: peer],
                centralDeviceIds: [other: peer],
                isConnected: { _ in false },
                isSubscribed: { $0 == self.other }
            ),
            [other]
        )
        XCTAssertEqual(
            PeerLinkResolution.otherLiveLinks(
                of: peer,
                excluding: stale,
                peripheralDeviceIds: [stale: peer],
                centralDeviceIds: [other: peer],
                isConnected: { _ in false },
                isSubscribed: { _ in false }
            ),
            [],
            "a central that unsubscribed carries nothing"
        )
    }

    /// A subscribed central counts only while it is heard from. One whose
    /// `didUnsubscribeFrom` never arrived would otherwise hold a departed
    /// peer as a neighbour for good.
    func testASubscriptionCountsOnlyWhileItsCentralIsHeardFrom() {
        let now = Date(timeIntervalSince1970: 10_000)
        XCTAssertTrue(PeerLinkResolution.subscriptionIsLive(lastHeardAt: now.addingTimeInterval(-59), now: now))
        XCTAssertFalse(PeerLinkResolution.subscriptionIsLive(lastHeardAt: now.addingTimeInterval(-60), now: now))
        XCTAssertFalse(PeerLinkResolution.subscriptionIsLive(lastHeardAt: nil, now: now))
    }

    /// The monitor's window is exclusive at its edge, like the liveness one.
    func testTheMonitorStopsDiallingAnUnidentifiedPeripheralExactlyAtTheWindow() {
        let now = Date(timeIntervalSince1970: 10_000)
        let window = PeerLinkResolution.unidentifiedRedialWindow
        XCTAssertTrue(PeerLinkResolution.monitorShouldRedial(
            identified: false, lastAdvertisedAt: now.addingTimeInterval(-window + 1), now: now))
        XCTAssertFalse(PeerLinkResolution.monitorShouldRedial(
            identified: false, lastAdvertisedAt: now.addingTimeInterval(-window), now: now))
    }

    /// The disconnect path retires on the kept link even when that link is a
    /// subscribed central with no peripheral-role mapping of its own.
    func testRetiringOnACentralOnlyLinkRetiresEveryDisconnectedPeripheral() {
        let retired = PeerLinkResolution.superseded(
            by: other,
            deviceId: peer,
            peripheralDeviceIds: [stale: peer, fresh: peer],
            isConnected: { _ in false }
        )
        XCTAssertEqual(retired, [stale, fresh])
    }
}

