//
// ReferenceStorage.swift
// OfflineProtocol
//
// The built-in MLS and protocol-state stores, opened for one account.
//

import Foundation

/// Opens, and erases, the SDK's built-in storage for one `(appId, profile)`
/// account: the Keychain-backed MLS store and the app-container protocol-state
/// store.
///
/// This is the one place those two stores are wired together. The React Native
/// module and the engine host both call it, so a native application that calls
/// it gets the same stores, the same account namespace and the same legacy
/// adoption a React Native application gets. A second copy of the wiring is how
/// the two drift: a host that derived the namespace differently would open an
/// empty store and start a fresh identity with no error.
public enum OfflineProtocolReferenceStorage {

    /// What happened to the store written before storage was split per
    /// account, the first time this account's secure store was opened.
    ///
    /// `.conflict` and `.claimUnverified` mean this account starts from a
    /// fresh MLS identity. They must reach someone: `warning` is the text the
    /// React Native module reports for them.
    public enum LegacyAdoption: Equatable {
        /// There was no earlier store to inherit.
        case none
        /// This account inherited the earlier store on this launch.
        case adopted
        /// This account inherited the earlier store on a previous launch.
        case resumed
        /// The earlier store belongs to another account. This account starts
        /// from a fresh identity, an empty outbox and an empty block list.
        case conflict
        /// This account's claim on the earlier store could not be recorded, so
        /// it was not inherited. This account starts from a fresh identity, an
        /// empty outbox and an empty block list.
        case claimUnverified

        /// Whether this account starts from a fresh MLS identity although an
        /// earlier one exists on the device.
        public var startsFreshIdentity: Bool {
            self == .conflict || self == .claimUnverified
        }

        /// The error to report when `startsFreshIdentity`, otherwise nil.
        public var warning: String? {
            switch self {
            case .conflict:
                return "Legacy secure store belongs to another account; this account starts from a fresh MLS "
                    + "identity and cannot decrypt its previous sessions. Its pre-split delivery state is "
                    + "unreachable too, so it also comes up with an empty outbox and an empty block list: "
                    + "every previously blocked peer is unblocked"
            case .claimUnverified:
                return "Could not record this account's claim on the legacy secure store, so it was not adopted: "
                    + "another account could otherwise inherit the same MLS identity. This account starts "
                    + "from a fresh identity and comes up with an empty outbox and an empty block list: "
                    + "every previously blocked peer is unblocked. The credential store is failing writes; "
                    + "retrying on a healthy store adopts normally"
            case .none, .adopted, .resumed:
                return nil
            }
        }

        init(_ decision: LegacyStoreAdoption.Decision?) {
            switch decision {
            case .adopt?: self = .adopted
            case .resume?: self = .resumed
            case .conflict?: self = .conflict
            case .claimUnverified?: self = .claimUnverified
            case nil: self = .none
            }
        }
    }

    /// The Keychain-backed MLS store for one account.
    ///
    /// This does not report what happened to an earlier store on the device,
    /// so a lost identity passes silently. Use `initializeMls(on:appLabel:profile:)`
    /// unless you need the store on its own.
    public static func makeSecureStorage(appLabel: String, profile: String) throws -> MlsStorageProvider {
        try MlsSecureStorage(accountNamespace: StorageNamespace.account(appId: appLabel, profile: profile))
    }

    /// The app-container protocol-state store for one account.
    public static func makeProtocolStateStorage(
        appLabel: String,
        profile: String
    ) throws -> ProtocolStateStorageProvider {
        try AppContainerProtocolStateStorage(
            accountNamespace: StorageNamespace.account(appId: appLabel, profile: profile)
        )
    }

    /// Opens both stores for one account and hands them to `initializeMls`.
    ///
    /// Call it after `setEventCallback` and before `start()`, with the
    /// `appLabel` and `profile` the engine was configured with. Report the
    /// result's `warning` when it has one: it is the only signal that this
    /// account lost its earlier identity.
    ///
    /// Pass `adoptLegacyStore: false` to leave the pre-namespace store alone:
    /// this account then starts from its own store only, and never claims the
    /// identity an earlier release left behind. For an application that
    /// starts a second profile on an upgraded install and wants the old
    /// identity to stay with the first.
    public static func initializeMls(
        on mesh: OfflineProtocol,
        appLabel: String,
        profile: String,
        adoptLegacyStore: Bool = true
    ) throws -> LegacyAdoption {
        let namespace = StorageNamespace.account(appId: appLabel, profile: profile)
        let secure = try MlsSecureStorage(
            accountNamespace: namespace,
            adoptLegacyStore: adoptLegacyStore
        )
        let state = try AppContainerProtocolStateStorage(accountNamespace: namespace)
        try mesh.initializeMls(secureStorage: secure, protocolStateStorage: state)
        return LegacyAdoption(secure.legacyAdoption)
    }

    /// Erases everything the built-in stores hold for one account: its MLS
    /// identity, sessions and pins, its outbox and its protocol state.
    ///
    /// Stop the engine for this account and release it first. A running engine
    /// keeps writing, and releasing an engine flushes its state, so an engine
    /// released after this call writes into the stores it just emptied.
    ///
    /// The secure store goes first: it holds the key every sealed
    /// protocol-state record is written under, so an interrupted wipe leaves
    /// the rest as ciphertext nobody can open rather than readable state. Both
    /// are attempted even if the first fails, and the first error is rethrown.
    /// Idempotent: call again after an error.
    public static func wipe(appLabel: String, profile: String) throws {
        let namespace = StorageNamespace.account(appId: appLabel, profile: profile)
        var firstError: Error?
        do {
            try MlsSecureStorage.wipeAccount(accountNamespace: namespace)
        } catch {
            firstError = error
        }
        do {
            try AppContainerProtocolStateStorage.wipeAccount(accountNamespace: namespace)
        } catch {
            firstError = firstError ?? error
        }
        if let firstError { throw firstError }
    }

    /// Erases everything this SDK has persisted in this application, for
    /// every account: every MLS identity, session and pin in the keychain,
    /// all protocol state, and the Bluetooth manager's records in
    /// `UserDefaults`.
    ///
    /// For an application that must leave nothing behind and cannot name
    /// every profile it ever ran. `wipe` erases one account it is told about.
    ///
    /// What this cannot reach is CoreBluetooth's own state restoration data,
    /// which the system keeps and discards by its own rules; stopping the
    /// engine ends the sessions it would restore.
    ///
    /// Release every engine first, as for `wipe`. The secure stores go first
    /// for the same reason. Every step is attempted, and the first error is
    /// rethrown. Idempotent: call again after an error.
    public static func wipeAll() throws {
        var firstError: Error?
        do {
            try MlsSecureStorage.wipeAll()
        } catch {
            firstError = error
        }
        do {
            try AppContainerProtocolStateStorage.wipeAll()
        } catch {
            firstError = firstError ?? error
        }
        UserDefaultsPeripheralRestorationStore.clear()
        if let firstError { throw firstError }
    }

    // The names these took before 0.35, when the app label was called appId.

    @available(*, deprecated, message: "appId on the mesh is now appLabel. Your App ID (app_…) from the dashboard is what turns on telemetry")
    public static func makeSecureStorage(appId: String, profile: String) throws -> MlsStorageProvider {
        try makeSecureStorage(appLabel: appId, profile: profile)
    }

    @available(*, deprecated, message: "appId on the mesh is now appLabel. Your App ID (app_…) from the dashboard is what turns on telemetry")
    public static func makeProtocolStateStorage(appId: String, profile: String) throws -> ProtocolStateStorageProvider {
        try makeProtocolStateStorage(appLabel: appId, profile: profile)
    }

    @available(*, deprecated, message: "appId on the mesh is now appLabel. Your App ID (app_…) from the dashboard is what turns on telemetry")
    public static func initializeMls(on mesh: OfflineProtocol, appId: String, profile: String) throws -> LegacyAdoption {
        try initializeMls(on: mesh, appLabel: appId, profile: profile)
    }

    @available(*, deprecated, message: "appId on the mesh is now appLabel. Your App ID (app_…) from the dashboard is what turns on telemetry")
    public static func wipe(appId: String, profile: String) throws {
        try wipe(appLabel: appId, profile: profile)
    }
}
