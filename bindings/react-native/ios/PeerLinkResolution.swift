//
// PeerLinkResolution.swift
// OfflineProtocol
//
// Which of a peer's peripheral identifiers the bridge sends on, retires and
// keeps dialling, once the peer has been seen under more than one.
//
// A peer that rotates its advertising address reappears to CoreBluetooth as a
// new CBPeripheral with a new identifier, and the bridge verifies it there
// while the identifier it held before still maps to the same device id. In
// the third 2026-10-19 volume run that left two identifiers mapped to the
// Android peer. The send path took whichever a dictionary walk met first,
// which was the stale one, so every fragment for the peer found "no connected
// peripheral" and re-dialled an address nobody advertised any more, for 25
// minutes, while the verified link to the same peer sat idle. The connection
// monitor meanwhile kept a dozen connects pending to identifiers that had
// stopped advertising, each cancelled and re-armed by the 10 s connect
// timeout.
//
// Five rules, each closing one of those or the failure named on
// `otherLiveLinks` or `resolveHello`:
// - Send on a connected link when the peer has one, whatever else maps to it.
// - Verifying the peer on one identifier retires every other identifier that
//   maps to it and is not connected: it is an address the peer has left.
// - The monitor re-dials a peripheral it never identified only while it is
//   still advertising. One that was identified is retired by the rule above
//   instead, so the monitor still reconnects a known peer that went quiet.
// - A peer with another live link is never reported lost when one of its
//   identifiers drops, and an identifier of such a peer is never dialled. A
//   subscribed central is a live link only while it is heard from.
// - An identifier maps to the peer last proved on it. A mapping kept from a
//   link that has ended is a hint for the redial, and gives way to a proof.
//
// Pure functions over snapshots, so the rules are testable without
// CoreBluetooth.
//

import Foundation

enum PeerLinkResolution {
    /// How long a never-identified peripheral stays worth dialling after its
    /// last advertisement. Above the 30 s an idle scan can go between
    /// sightings of a peer that is still there, and far below the hours a
    /// stale identifier otherwise lingers.
    static let unidentifiedRedialWindow: TimeInterval = 60

    /// The identifier to send `deviceId`'s fragments on: a connected one if
    /// the peer has one, else any peripheral-role identifier, else a
    /// central-role one. Ties break on the identifier's string so the answer
    /// does not depend on dictionary order.
    static func preferredIdentifier(
        for deviceId: String,
        peripheralDeviceIds: [UUID: String],
        centralDeviceIds: [UUID: String],
        isConnected: (UUID) -> Bool
    ) -> UUID? {
        let peripheralMatches = matches(deviceId, in: peripheralDeviceIds)
        if let connected = peripheralMatches.first(where: isConnected) {
            return connected
        }
        if let any = peripheralMatches.first {
            return any
        }
        return matches(deviceId, in: centralDeviceIds).first
    }

    /// The peripheral-role identifiers that verifying `deviceId` on
    /// `verified` retires: every other one mapped to the same device that is
    /// not connected. A connected one is a live second link and stays.
    static func superseded(
        by verified: UUID,
        deviceId: String,
        peripheralDeviceIds: [UUID: String],
        isConnected: (UUID) -> Bool
    ) -> [UUID] {
        matches(deviceId, in: peripheralDeviceIds).filter { $0 != verified && !isConnected($0) }
    }

    /// Whether the connection monitor should dial a peripheral it holds and
    /// is not connected to.
    static func monitorShouldRedial(
        identified: Bool,
        lastAdvertisedAt: Date?,
        now: Date,
        window: TimeInterval = PeerLinkResolution.unidentifiedRedialWindow
    ) -> Bool {
        if identified { return true }
        guard let seen = lastAdvertisedAt else { return false }
        return now.timeIntervalSince(seen) < window
    }

    /// How recently a subscribed central must have been heard from (its
    /// subscription, or a write to our server) to count as a live link in
    /// `otherLiveLinks`. A connected peripheral is known live from
    /// CoreBluetooth's own state; a subscription is not: it ends only when
    /// `didUnsubscribeFrom` arrives. One that never arrived would otherwise
    /// keep a departed peer a neighbour for good, since the gate then retires
    /// its real identifiers, refuses every dial and reports nothing lost. A
    /// quiet but live central that misses the window costs only the older
    /// behaviour: the peer is reported lost and re-announced on its next
    /// verified frame. Under load the peer's acknowledgements arrive several
    /// times a second, so a working link never misses it.
    static let subscribedCentralLivenessWindow: TimeInterval = 60

    /// Whether a subscribed central last heard from at `lastHeardAt` counts
    /// as a live link at `now`.
    static func subscriptionIsLive(
        lastHeardAt: Date?,
        now: Date,
        window: TimeInterval = PeerLinkResolution.subscribedCentralLivenessWindow
    ) -> Bool {
        guard let heard = lastHeardAt else { return false }
        return now.timeIntervalSince(heard) < window
    }

    /// The identifiers, other than `excluding`, on which `deviceId` holds a
    /// link the bridge can use right now: a connected peripheral it verified,
    /// or a verified central subscribed to our server (the notify path) and
    /// heard from recently (`subscriptionIsLive`).
    ///
    /// A non-empty answer means the peer is not lost when `excluding` goes,
    /// and that dialling `excluding` again cannot succeed: two devices hold
    /// one Link Layer connection between them (Core 5.4, Vol 6 Part B,
    /// 1.1.1), so a dial from an address the peer already has a link with is
    /// never completed. In run 5 of the 2026-10-19 volume test a redial of a
    /// dead identifier timed out, was reported as the peer lost while the
    /// iPhone held a second, working link to it, and the core refused every
    /// send for ten minutes.
    static func otherLiveLinks(
        of deviceId: String,
        excluding: UUID,
        peripheralDeviceIds: [UUID: String],
        centralDeviceIds: [UUID: String],
        isConnected: (UUID) -> Bool,
        isSubscribed: (UUID) -> Bool
    ) -> [UUID] {
        let peripherals = matches(deviceId, in: peripheralDeviceIds)
            .filter { $0 != excluding && isConnected($0) }
        let centrals = matches(deviceId, in: centralDeviceIds)
            .filter { $0 != excluding && isSubscribed($0) && !peripherals.contains($0) }
        return peripherals + centrals
    }

    /// What a verified hello does to the link it arrived on.
    enum HelloResolution: Equatable {
        /// The link takes the hello's peer. `displacing` is a peer the
        /// identifier still mapped to from a link that has ended.
        case bind(displacing: String?)
        /// The link proved this peer already, so the core has it.
        case known
        /// The link is live and belongs to another peer: a hello never
        /// rebinds one (`docs/spec/ble-framing.md`, "Hello").
        case refuse(bound: String)
    }

    /// The peer a redial asks after, and until when it is waited for.
    ///
    /// A link is dropped, or a peer dialled back, to find out whether it is
    /// still there. With several SDK apps on that phone the choice looks for
    /// this peer right after our own app, and until `waitUntil` nobody else's hello
    /// takes the identifier: the link's own proof ended with it, and another
    /// app's hello would otherwise settle the question before it is asked. Nor
    /// is it dialled before `dialFrom`, whoever asks: a scan result or a
    /// waiting fragment would reach a phone whose app is between two runs, and
    /// find only the other one.
    struct KnownPeer: Equatable {
        /// The first backoff and a slow handshake after it.
        static let wait: TimeInterval = 15

        let peerId: String
        let dialFrom: Date
        let waitUntil: Date

        func isDialHeld(at now: Date) -> Bool { now < dialFrom }

        func isWaitedFor(at now: Date) -> Bool { now < waitUntil }
    }

    /// Resolves a hello proving `peerId` on an identifier that maps to
    /// `mapped`. `provedOnThisLink` says whether that mapping was proved on a
    /// link that is still up. `ownLinkUp` says a link this device dialled is up,
    /// whose handshake reads the identity itself: another peer's hello waits for
    /// that, but it does not mean the core has the mapped one. `waitedFor` names the peer a pending redial
    /// is holding the identifier for.
    ///
    /// Without that question a mapping outlived its link and beat every later
    /// proof. A peer that started over with a new identity came back under
    /// the identifier its old address was kept for, its hello was refused as
    /// naming a different peer, and this device kept sending to an address
    /// that no longer existed.
    static func resolveHello(
        peerId: String,
        mapped: String?,
        provedOnThisLink: Bool,
        ownLinkUp: Bool = false,
        waitedFor: String? = nil
    ) -> HelloResolution {
        if let waitedFor = waitedFor, waitedFor != peerId { return .refuse(bound: waitedFor) }
        guard let mapped = mapped else { return .bind(displacing: nil) }
        if mapped == peerId {
            // A mapping kept from an ended link says who was here, not that the
            // core still has them: they may have been reported lost since.
            return provedOnThisLink ? .known : .bind(displacing: nil)
        }
        return provedOnThisLink || ownLinkUp ? .refuse(bound: mapped) : .bind(displacing: mapped)
    }

    private static func matches(_ deviceId: String, in map: [UUID: String]) -> [UUID] {
        map.compactMap { $0.value == deviceId ? $0.key : nil }
            .sorted { $0.uuidString < $1.uuidString }
    }
}
