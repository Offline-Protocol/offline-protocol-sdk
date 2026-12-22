//! Bluetooth Low Energy (BLE) transport queue engine.
//!
//! No BLE radio is touched here. Advertising, scanning, GATT operations,
//! and characteristic writes are all owned by the platform side
//! (CoreBluetooth on iOS, `android.bluetooth` on Android). The Rust side
//! handles:
//! - Send/receive queues, metrics, and the peer registry
//! - Message fragmentation for MTU-limited links, and reassembly of
//!   incoming fragments with capacity-based eviction
//! - Per-peer MTU accounting ([`BleTransport::set_peer_mtu`])
//!
//! The bridge contract: the platform reports adapter state via
//! [`BleTransport::on_status_changed`] and peers via
//! [`BleTransport::on_peer_discovered`] / [`BleTransport::on_peer_lost`],
//! drains outbound fragments with [`BleTransport::get_next_fragment`]
//! (woken by the [`BleTransport::set_on_fragments_available`] callback) and
//! writes them to GATT characteristics, and injects received bytes via
//! [`BleTransport::on_fragment_received`].
//!
//! Unlike the other transports, BLE's `start()` optimistically sets the
//! status to `Available`; the platform overrides it via
//! `on_status_changed()` if BLE is actually unavailable.

use crate::common::SendQueue;
use crate::constants::{
    BLE_FRAGMENT_TIMEOUT_SECS, BLE_MAX_FRAGMENT_ASSEMBLIES, BLE_MAX_FRAGMENT_COUNT,
    BLE_MAX_FRAGMENT_SIZE, DEFAULT_MAX_MESSAGE_SIZE, FRAGMENT_HEADER_FIXED, FRAGMENT_MAGIC,
    FRAGMENT_VERSION, MAX_REASONABLE_BLE_PAYLOAD,
};
use crate::{Result, SharedCallback, Transport, TransportMetrics, TransportStatus, TransportType};
use offline_protocol_core::time::{Duration as StdDuration, SystemTime};
use offline_protocol_core::{Message, MutexExt};
use offline_protocol_sealed::RESEND_META_KEY;
use std::collections::{HashMap, VecDeque};
use std::convert::TryInto;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Information about a fragment assembly that was evicted due to capacity pressure.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FragmentEvictionInfo {
    /// ID of the message whose fragment assembly was evicted.
    pub message_id: String,
    /// Completion percentage (0–100) at the time of eviction.
    pub completion_percent: u8,
}

/// Callback invoked when a fragment assembly is evicted from the reassembly cache.
pub type FragmentEvictionCallback = Arc<dyn Fn(FragmentEvictionInfo) + Send + Sync>;

/// Length of [`node_hash`].
pub const NODE_HASH_LEN: usize = 8;

/// The digest of an address that a device advertises over Bluetooth LE: the
/// first eight bytes of SHA-256 over the address string.
///
/// It exists so a scanner can name the advertiser of a reading. Without it
/// iOS rarely can: a link runs under one CoreBluetooth identifier, and an
/// Android peer re-advertises from a new address on every link change, so its
/// advertisements soon match no link the iPhone holds. It is matched only against
/// peers that already proved their address on a link, so it never names
/// anyone new.
pub fn node_hash(address: &str) -> [u8; NODE_HASH_LEN] {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(address.as_bytes());
    let mut out = [0u8; NODE_HASH_LEN];
    out.copy_from_slice(&digest[..NODE_HASH_LEN]);
    out
}

/// Peer device information
#[derive(Debug, Clone)]
pub struct PeerDevice {
    /// Device ID (user_id)
    pub device_id: String,
    /// BLE address (platform-specific)
    pub address: String,
    /// Signal strength in dBm
    pub rssi: i16,
    /// Last seen timestamp
    pub last_seen: offline_protocol_core::time::SystemTime,
    /// Connection status
    pub connected: bool,
}

#[derive(Debug, Clone)]
struct DecodedFragment {
    message_id: String,
    fragment_index: u16,
    total_fragments: u16,
    data: Vec<u8>,
}

/// Reassembly buffer for incoming fragments
#[derive(Debug)]
struct FragmentAssembly {
    /// Total expected fragments
    total_fragments: u16,
    /// Received fragments (index -> data)
    fragments: HashMap<u16, Vec<u8>>,
    /// First fragment received time. Anchors the assembly-latency metric and
    /// the eviction-priority age penalty — NOT the idle timeout.
    started_at: SystemTime,
    /// Time the most recent fragment was inserted. The idle timeout in
    /// [`Self::cleanup_fragment_buffers`] is measured from this, not
    /// [`started_at`], so a large/slow multi-fragment message that is still
    /// arriving is not evicted mid-flight just because its first fragment is
    /// old (e.g. a backgrounded receiver, a 100-200ms connection interval, or
    /// an iOS->Android sender with no per-write pacing).
    last_seen: SystemTime,
    /// Running sum of the payload lengths currently stored in `fragments`.
    /// Maintained incrementally so the [`DEFAULT_MAX_MESSAGE_SIZE`] bound can
    /// be enforced as fragments arrive, rather than only after the assembly
    /// completes — otherwise a peer could park unbounded memory in a partial
    /// assembly that never reaches its declared `total_fragments`.
    buffered_bytes: usize,
}

impl FragmentAssembly {
    /// Returns the completion ratio (0.0 to 1.0) of this assembly.
    fn completion_ratio(&self) -> f32 {
        if self.total_fragments == 0 {
            return 0.0;
        }
        self.fragments.len() as f32 / self.total_fragments as f32
    }

    /// Returns a priority score for eviction (lower = more likely to be evicted).
    /// Prioritizes keeping near-complete assemblies.
    fn eviction_priority(&self, now: SystemTime) -> f32 {
        let completion = self.completion_ratio();

        // Age factor: older assemblies are slightly less valuable
        let age_secs = now
            .duration_since(self.started_at)
            .unwrap_or(StdDuration::from_secs(0))
            .as_secs_f32();
        let age_penalty = (age_secs / 60.0).min(1.0) * 0.2; // Max 20% penalty for age

        // Priority = completion ratio (0-1) minus age penalty
        // Higher value = more valuable = less likely to evict
        completion - age_penalty
    }
}

/// BLE transport implementation.
///
/// This is a platform-agnostic abstraction. The actual BLE operations
/// are delegated to platform-specific implementations via callbacks.
pub struct BleTransport {
    /// Local device ID
    device_id: String,
    /// Transport status
    status: Arc<Mutex<TransportStatus>>,
    /// Discovered peers
    peers: Arc<Mutex<HashMap<String, PeerDevice>>>,
    /// Received message queue
    receive_queue: Arc<Mutex<VecDeque<Message>>>,
    /// Send queue
    send_queue: Arc<Mutex<SendQueue>>,
    /// Pending serialized fragments waiting to be delivered
    #[allow(clippy::type_complexity)]
    pending_fragments: Arc<Mutex<VecDeque<(String, Vec<u8>)>>>,
    /// Transport metrics.
    ///
    /// BLE never writes its own `success_count` / `failure_count`: it has no
    /// send confirmation loop, so the transport manager fills delivery
    /// evidence from the engine's acknowledgements instead. Counting a
    /// receive-side reassembly drop here, with no success ever recorded to
    /// balance it, reported a permanent 0% delivery ratio after one lost
    /// fragment and drove DORS into its emergency switch (#557).
    metrics: Arc<Mutex<TransportMetrics>>,
    /// Platform-specific handle (opaque pointer)
    platform_handle: Arc<Mutex<Option<usize>>>,
    /// Fragment reassembly buffers
    fragment_buffers: Arc<Mutex<HashMap<String, FragmentAssembly>>>,
    /// Per-peer maximum fragment payload in bytes, keyed by peer device id.
    ///
    /// Populated by the platform layer after BLE MTU negotiation completes
    /// for a given link. Stored values are already header-adjusted (i.e.
    /// "max usable payload", not the raw ATT MTU): iOS's
    /// `maximumWriteValueLength(for:)` returns this directly, and the Android
    /// facade subtracts the 3-byte ATT header before calling in. Peers with
    /// no entry fall back to [`BLE_MAX_FRAGMENT_SIZE`].
    ///
    /// **Keying contract:** entries MUST be keyed by the same string the
    /// platform layer passes to [`Self::on_peer_discovered`] as
    /// `PeerDevice::device_id`, which is also the string that lands in
    /// [`Message::recipient`] for outbound sends. Today the codebase treats
    /// the BLE device id and the peer's `UserId` as the same opaque string,
    /// so `fragment_message` can look up MTUs by `message.recipient`. If a
    /// future refactor ever introduces UserId ↔ device-id translation, this
    /// map MUST be rekeyed at the same time or `fragment_message` will
    /// silently fall back to [`BLE_MAX_FRAGMENT_SIZE`] for every peer with
    /// no compile-time warning.
    peer_mtus: Arc<Mutex<HashMap<String, usize>>>,
    /// Count of undersized MTU reports received from the platform layer.
    ///
    /// Incremented every time [`Self::set_peer_mtu`] takes the reject
    /// branch (payload < [`BLE_MAX_FRAGMENT_SIZE`]). A non-zero value in
    /// production is a signal that the "modern BLE controllers never
    /// negotiate below 185" assumption is being violated on some link —
    /// any such peer is silently falling back to the 185-byte floor,
    /// which is *higher* than the real usable payload, and every
    /// fragment written to it will be dropped by the controller. Expose
    /// via [`Self::undersized_mtu_reports`] so fleet telemetry can
    /// surface it.
    undersized_mtu_reports: Arc<AtomicU64>,
    /// Count of [`Self::fragment_message`] calls that fell back to the
    /// [`BLE_MAX_FRAGMENT_SIZE`] floor **and whose recipient is still a
    /// registered direct BLE peer** at the moment of fallback.
    ///
    /// In healthy operation this should remain **zero**. Both platforms
    /// push the MTU BEFORE announcing the peer to the protocol layer
    /// (iOS: `bleSetPeerMtu` precedes `blePeerDiscovered` in the
    /// DEVICE_ID read handler; Android: the facade flushes the staged
    /// MTU via `onDeviceIdResolved` before `blePeerDiscovered` fires),
    /// so by the time any fragmenting send can reach a peer the MTU
    /// entry is already on file. The `peers.contains_key` gate on the
    /// increment deliberately excludes the benign TOCTOU where
    /// `send()` enqueues while the peer is live and a concurrent
    /// `on_peer_lost` drops both maps before `get_next_fragment` pops
    /// the queued message — that race produces fragments to a dead
    /// link, not a broken invariant, and counting it would drown out
    /// the real signal every time a peer disconnects with in-flight
    /// sends.
    ///
    /// A non-zero value therefore means one of two things: the
    /// MTU-before-discover ordering invariant regressed on one of the
    /// platforms, or the `recipient → device_id` keying contract
    /// broke (e.g. a future multi-hop refactor where
    /// `message.recipient` is the final destination rather than the
    /// direct peer). Either way: every fragmenting send to live peers
    /// is silently regressing to 185 bytes with no compile-time
    /// error. Surface via [`Self::fragment_fallback_count`] so
    /// production alerts fire the first time the invariant breaks.
    fragment_fallback_count: Arc<AtomicU64>,
    /// Count of [`Transport::send`] calls that returned
    /// [`PeerNotReachable`](crate::Error::PeerNotReachable) for a recipient that
    /// was **not** among the connected BLE peers, *while other peers WERE
    /// connected* (the peers map was non-empty).
    ///
    /// "No BLE peers at all" is the ordinary offline case and is **not** counted —
    /// DORS escalating that send to Internet is exactly right. A non-empty map
    /// missing only this recipient is the suspicious case: the device is meshing
    /// with someone, just not the addressed id. The dominant cause is a
    /// `recipient` ↔ `ble_peer_discovered` device-id **keying mismatch** (e.g. an
    /// app addressing a message by a user id that differs from the advertised mesh
    /// id), which makes a physically-in-range peer look unreachable and silently
    /// routes the message to Internet. Surfacing it turns a silent misroute into
    /// an observable signal. Exposed via [`Self::recipient_not_among_peers_count`].
    recipient_not_among_peers_count: Arc<AtomicU64>,
    /// Platform callback invoked when new fragments are available to send.
    /// Called from `send()` after enqueueing — the platform layer should
    /// respond by calling `get_next_fragment()` and performing the BLE write.
    on_fragments_available: SharedCallback,
    /// Optional callback fired when a fragment assembly is evicted from the
    /// reassembly cache due to capacity pressure. Wired by the protocol layer
    /// to emit `Event::FragmentAssemblyEvicted`.
    eviction_callback: Arc<Mutex<Option<FragmentEvictionCallback>>>,
}

impl BleTransport {
    /// Creates a new BLE transport.
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
            status: Arc::new(Mutex::new(TransportStatus::Unavailable)),
            peers: Arc::new(Mutex::new(HashMap::new())),
            receive_queue: Arc::new(Mutex::new(VecDeque::new())),
            send_queue: Arc::new(Mutex::new(SendQueue::default())),
            pending_fragments: Arc::new(Mutex::new(VecDeque::new())),
            metrics: Arc::new(Mutex::new(TransportMetrics::default())),
            platform_handle: Arc::new(Mutex::new(None)),
            fragment_buffers: Arc::new(Mutex::new(HashMap::new())),
            peer_mtus: Arc::new(Mutex::new(HashMap::new())),
            undersized_mtu_reports: Arc::new(AtomicU64::new(0)),
            fragment_fallback_count: Arc::new(AtomicU64::new(0)),
            recipient_not_among_peers_count: Arc::new(AtomicU64::new(0)),
            on_fragments_available: Arc::new(Mutex::new(None)),
            eviction_callback: Arc::new(Mutex::new(None)),
        }
    }

    /// Registers a callback that fires when new outgoing fragments become available.
    ///
    /// The platform layer (Swift/Kotlin) implements this to wake up and call
    /// `get_next_fragment()` instead of polling on a timer.
    pub fn set_on_fragments_available(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        *self.on_fragments_available.lock_or_recover() = Some(callback);
    }

    /// Registers a callback that fires when a fragment assembly is evicted
    /// from the reassembly cache due to capacity pressure.
    pub fn set_fragment_eviction_callback(&self, callback: Option<FragmentEvictionCallback>) {
        *self.eviction_callback.lock_or_recover() = callback;
    }

    /// Notifies the platform that fragments are ready to send.
    fn notify_fragments_available(&self) {
        let callback = self.on_fragments_available.lock_or_recover().clone();
        if let Some(cb) = callback {
            cb();
        }
    }

    /// Returns the maximum fragment payload to use for a given peer, falling
    /// back to [`BLE_MAX_FRAGMENT_SIZE`] when no negotiated value is on file.
    pub fn peer_mtu(&self, peer_id: &str) -> usize {
        self.peer_mtus
            .lock_or_recover()
            .get(peer_id)
            .copied()
            .unwrap_or(BLE_MAX_FRAGMENT_SIZE)
    }

    /// Monotonic count of undersized MTU reports since transport creation.
    ///
    /// A non-zero value means at least one peer reported a max usable
    /// payload below [`BLE_MAX_FRAGMENT_SIZE`] and is now being served
    /// the fallback floor — which is *higher* than the real link
    /// capacity, so outbound writes to that peer are being dropped by
    /// the controller. Surface in dashboards to detect controllers that
    /// violate the target-platform assumption.
    pub fn undersized_mtu_reports(&self) -> u64 {
        self.undersized_mtu_reports.load(Ordering::Relaxed)
    }

    /// Monotonic count of [`Self::fragment_message`] calls that sized
    /// against [`BLE_MAX_FRAGMENT_SIZE`] because no per-peer MTU had
    /// been recorded for the recipient.
    ///
    /// A small steady-state value is normal (one-shot window between
    /// `blePeerDiscovered` and `bleSetPeerMtu` for each new peer). A
    /// sustained non-trivial rate indicates the keying contract
    /// between `message.recipient` and the per-peer MTU map has
    /// broken — at which point every fragmenting send is silently
    /// regressing to the 185-byte floor. Surface in dashboards.
    pub fn fragment_fallback_count(&self) -> u64 {
        self.fragment_fallback_count.load(Ordering::Relaxed)
    }

    /// Monotonic count of [`Transport::send`] calls whose recipient was not among
    /// the connected BLE peers **while other peers were connected**.
    ///
    /// Zero in healthy operation. A sustained non-zero value means messages to
    /// in-range peers are being silently routed off BLE — almost always a
    /// `recipient` ↔ `ble_peer_discovered` device-id keying mismatch in the host
    /// app. Surface in dashboards alongside [`Self::fragment_fallback_count`].
    pub fn recipient_not_among_peers_count(&self) -> u64 {
        self.recipient_not_among_peers_count.load(Ordering::Relaxed)
    }

    /// Sets the platform-specific handle.
    ///
    /// This is called by the platform implementation to store its context.
    pub fn set_platform_handle(&self, handle: usize) {
        crate::common::set_platform_handle(&self.platform_handle, handle);
    }

    /// Gets the platform-specific handle.
    pub fn platform_handle(&self) -> Option<usize> {
        crate::common::platform_handle(&self.platform_handle)
    }

    /// Gets the local device ID.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Called when a peer device is discovered.
    pub fn on_peer_discovered(&self, peer: PeerDevice) {
        let mut peers = self.peers.lock_or_recover();
        peers.insert(peer.device_id.clone(), peer);
    }

    /// Called when a peer device is lost.
    ///
    /// Also drops any stored per-peer MTU so a reconnect cannot observe a
    /// stale value from the previous link. Platforms may still call
    /// [`Self::clear_peer_mtu`] directly for mid-link renegotiation paths.
    pub fn on_peer_lost(&self, device_id: &str) {
        self.peers.lock_or_recover().remove(device_id);
        self.peer_mtus.lock_or_recover().remove(device_id);
    }

    /// Records a signal reading for a linked peer, and returns whether the
    /// peer is one (a reading for anyone else is dropped, so it never
    /// introduces a peer). Attribution, by link or by [`node_hash`], is the
    /// caller's: the FFI layer does it under its own lock, so a reading that
    /// names nobody never reaches the engine.
    ///
    /// The stored value is smoothed (`0.7 * stored + 0.3 * reading`), not
    /// replaced. It is what the mesh relay ranks fan-out targets by, and a raw
    /// reading swings about ±8 dB from one sample to the next, which would
    /// hand the retransmissions of one frame to different neighbours. Smoothed,
    /// that swing shrinks to under 2 dB and the ranking follows only a lasting
    /// change in signal. The caller reports the raw reading to the app.
    pub fn on_peer_rssi(&self, peer_id: &str, rssi: i16) -> bool {
        let mut peers = self.peers.lock_or_recover();
        let Some(peer) = peers.get_mut(peer_id) else {
            return false;
        };
        peer.rssi = ((7 * i32::from(peer.rssi) + 3 * i32::from(rssi)) as f32 / 10.0).round() as i16;
        peer.last_seen = SystemTime::now();
        true
    }

    /// Called when a message is received from a peer.
    pub fn on_message_received(&self, message: Message) {
        crate::common::on_message_received(&self.receive_queue, message);
    }

    /// Like [`on_message_received`](Self::on_message_received), but attaches a
    /// transport-verified `peer_id` to the message.
    ///
    /// # Parameters
    ///
    /// * `peer_id` — The **user-level identifier** (i.e., the remote peer's
    ///   `UserId` string) that the transport layer has authenticated for this
    ///   connection. This is **not** the raw transport address (MAC, BLE device
    ///   UUID, etc.). The protocol layer uses this value to verify that
    ///   `message.sender` matches the physical peer that delivered it.
    pub fn on_message_received_from(&self, message: Message, peer_id: String) {
        crate::common::on_message_received_from(&self.receive_queue, message, peer_id);
    }

    /// Gets all discovered peers.
    pub fn get_peers(&self) -> Vec<PeerDevice> {
        let peers = self.peers.lock_or_recover();
        peers.values().cloned().collect()
    }

    /// Gets a specific peer by device ID.
    pub fn get_peer(&self, device_id: &str) -> Option<PeerDevice> {
        let peers = self.peers.lock_or_recover();
        peers.get(device_id).cloned()
    }

    /// Updates transport metrics.
    pub fn update_metrics(&self, metrics: TransportMetrics) {
        *self.metrics.lock_or_recover() = metrics;
    }

    fn update_queue_metric(&self) {
        let send_len = self.send_queue.lock_or_recover().len();
        let fragment_len = self.pending_fragments.lock_or_recover().len();
        let mut metrics = self.metrics.lock_or_recover();
        metrics.queue_depth = send_len + fragment_len;
        let heuristic_capacity = 50_f32;
        metrics.congestion = ((metrics.queue_depth as f32) / heuristic_capacity).clamp(0.0, 1.0);
    }

    fn record_latency(&self, latency_ms: u128) {
        let value = latency_ms.min(u128::from(u32::MAX)) as u32;
        let mut metrics = self.metrics.lock_or_recover();
        metrics.latency_ms = Some(match metrics.latency_ms {
            Some(existing) => {
                let ema = (existing as f32 * 0.7) + (value as f32 * 0.3);
                ema as u32
            }
            None => value,
        });
    }

    fn cleanup_fragment_buffers(&self) {
        let mut buffers = self.fragment_buffers.lock_or_recover();
        let now = SystemTime::now();
        let mut expired = Vec::new();

        for (message_id, assembly) in buffers.iter() {
            // Idle timeout: evict only buffers with no fragment received within
            // the window (measured from last_seen, not started_at), so a slow
            // but still-arriving message is never torn mid-assembly.
            if now
                .duration_since(assembly.last_seen)
                .unwrap_or_else(|_| StdDuration::from_secs(0))
                > StdDuration::from_secs(BLE_FRAGMENT_TIMEOUT_SECS)
            {
                expired.push(message_id.clone());
            }
        }

        for message_id in expired {
            // Not a send outcome: see the `metrics` field (#557).
            buffers.remove(&message_id);
            tracing::debug!(
                message_id = %message_id,
                "Dropped expired BLE fragment assembly"
            );
        }
    }

    /// Gets current queue depth for metrics.
    pub fn get_queue_depth(&self) -> usize {
        let send_len = self.send_queue.lock_or_recover().len();
        let fragment_len = self.pending_fragments.lock_or_recover().len();
        send_len + fragment_len
    }

    /// Processes the send queue (to be called by platform implementation).
    pub fn dequeue_send(&self) -> Option<(String, Message)> {
        let result = {
            let mut queue = self.send_queue.lock_or_recover();
            queue.pop_front()
        };

        if result.is_some() {
            self.update_queue_metric();
        }

        result
    }

    /// Checks if there are messages to send.
    pub fn has_pending_sends(&self) -> bool {
        let queue = self.send_queue.lock_or_recover();
        !queue.is_empty()
    }

    /// Serializes a message to bytes (JSON).
    pub fn serialize_message(&self, message: &Message) -> Result<Vec<u8>> {
        crate::common::serialize_message_with(message)
    }

    /// Fragments a message into chunks suitable for BLE transmission.
    ///
    /// The fragment payload size is chosen from the recipient's negotiated
    /// MTU — derived from `message.recipient`, which matches the key the
    /// platform layer uses when reporting negotiated values via
    /// [`Self::set_peer_mtu`]. Falls back to [`BLE_MAX_FRAGMENT_SIZE`] when
    /// no MTU has been reported yet.
    ///
    /// **Race window with [`Self::set_peer_mtu`]:** the MTU is read once
    /// at the top of this function and the lock is released before the
    /// fragment loop runs. A concurrent `set_peer_mtu` landing between
    /// the read and the emit produces a single batch of fragments sized
    /// against the stale value. This is harmless on the common upward-
    /// renegotiation path (old MTU was ≤ new MTU, so the old-sized
    /// fragments still fit). The only hazard is a *downward* mid-link
    /// renegotiation that stays above the floor (e.g. 400 → 200), where
    /// the in-flight batch may exceed the new link capacity. We accept
    /// that window rather than widening the critical section because
    /// (a) BLE controllers almost never renegotiate down, (b) the
    /// undersized-reject branch already covers the common "drop to
    /// floor" case, and (c) the reliability layer retransmits any
    /// dropped fragments under the new MTU — so recovery is automatic.
    /// Verified: `RetryEntry` in
    /// `crates/offline-protocol-reliability/src/retry_queue.rs`
    /// stores the full `Message`, not a cached fragment vector, so
    /// retries re-enter `fragment_message` under the current
    /// `peer_mtus` value rather than replaying stale chunks.
    /// If production telemetry ever shows sustained fragment loss on
    /// downward renegotiations, snapshot-then-revalidate at the pre-
    /// send boundary; do not hold `peer_mtus` across the whole loop,
    /// which would serialise every fragmenting send on a single peer.
    pub fn fragment_message(&self, message: &Message) -> Result<Vec<Vec<u8>>> {
        self.fragment_message_for(message.recipient.as_str(), message)
    }

    /// [`Self::fragment_message`], but sized against an explicit **physical
    /// peer** rather than the message recipient.
    ///
    /// The two differ only for a forwarded frame, where the link this batch is
    /// about to cross belongs to `peer_id` and the recipient is some node
    /// further along. MTU is a property of that link, so it must be looked up
    /// by the peer actually being written to — sizing a forwarded frame
    /// against the final recipient's MTU would apply a stranger's link
    /// parameters (or, more often, silently fall back to the floor because the
    /// recipient has no entry at all).
    pub fn fragment_message_for(&self, peer_id: &str, message: &Message) -> Result<Vec<Vec<u8>>> {
        let message_bytes = self.serialize_message(message)?;

        let recipient = peer_id;
        // Look up the per-peer MTU. On a miss, the `peers` map tells
        // us whether this is a keying-contract break (recipient is
        // still a registered direct peer but has no MTU on file — the
        // platform ordering invariant must have regressed, or
        // `recipient` no longer matches the direct-peer device_id
        // used to key `peer_mtus`) or the benign send/on_peer_lost
        // race (recipient was live when `send()` validated and
        // enqueued, but `on_peer_lost` dropped both maps in lockstep
        // before `get_next_fragment` popped the queued message —
        // fragments in that race go to a dead link, not a broken
        // invariant). Only the first case increments
        // `fragment_fallback_count`; counting the second would drown
        // out the real signal on every disconnect with in-flight
        // sends.
        //
        // The peers-lock acquisition happens only on the miss branch,
        // so the healthy hot path (MTU on file) pays just the
        // peer_mtus lock. With the platform-side MTU-before-discover
        // ordering (see commit ac8cce8), the miss branch should
        // effectively never execute for a live peer.
        //
        // **Lock-ordering note:** the peer_mtus lookup is hoisted into
        // its own statement so the MutexGuard drops before the miss
        // branch reaches for `peers.lock()`. Under Rust 2021 temporary-
        // scope rules, embedding the lookup in the `match` scrutinee
        // would keep the peer_mtus guard alive across the arm bodies
        // and establish an implicit `peer_mtus -> peers` ordering held
        // by a single thread — safe today (no path holds `peers` while
        // taking `peer_mtus`) but one refactor away from an AB/BA
        // deadlock. Keep this as two statements.
        let cached_mtu = self.peer_mtus.lock_or_recover().get(recipient).copied();
        let mtu = match cached_mtu {
            Some(mtu) => mtu,
            None => {
                let is_direct_peer = self.peers.lock_or_recover().contains_key(recipient);
                if is_direct_peer {
                    self.fragment_fallback_count.fetch_add(1, Ordering::Relaxed);
                    // Debug-only: surface the contract break with a
                    // warn in development builds so a refactor that
                    // regresses the ordering trips immediately. Release
                    // builds rely on the counter + dashboard alert.
                    #[cfg(debug_assertions)]
                    tracing::warn!(
                        peer = %recipient,
                        "ble: fragment_message found no MTU for a registered direct peer — \
                         MTU-before-discover ordering invariant regressed, or the \
                         recipient -> device_id keying contract broke"
                    );
                } else {
                    // Benign teardown race: `send()` enqueued while
                    // the peer was live, `on_peer_lost` dropped both
                    // maps before `get_next_fragment` got here. The
                    // fragments will be produced under the floor and
                    // routed to a now-absent peer — the reliability
                    // layer will retry under whatever transport is
                    // available next. Not a contract break.
                    #[cfg(debug_assertions)]
                    tracing::debug!(
                        peer = %recipient,
                        "ble: fragment_message for recipient no longer in direct-peer map — \
                         benign send/on_peer_lost race, not counted"
                    );
                }
                BLE_MAX_FRAGMENT_SIZE
            }
        };
        tracing::trace!(
            peer = %recipient,
            mtu,
            "ble: selected fragment payload size"
        );
        let message_id = assembly_key(message);
        let message_id_bytes = message_id.as_bytes();
        if message_id_bytes.len() > u8::MAX as usize {
            return Err(crate::Error::Other("Message ID too long".to_string()));
        }

        // Ensure fragment payload fits within MTU once headers are applied
        let header_overhead = FRAGMENT_HEADER_FIXED + message_id_bytes.len();
        if header_overhead >= mtu {
            return Err(crate::Error::Other(
                "MTU too small for fragment header".to_string(),
            ));
        }

        let max_fragment_payload = mtu - header_overhead;
        let total_fragments = message_bytes.len().div_ceil(max_fragment_payload);
        if total_fragments == 0 {
            return Err(crate::Error::Other("Empty message".to_string()));
        }
        if total_fragments > BLE_MAX_FRAGMENT_COUNT {
            return Err(crate::Error::Other(
                "Message would require too many BLE fragments".to_string(),
            ));
        }

        if total_fragments > u16::MAX as usize {
            return Err(crate::Error::Other(
                "Message too large to fragment".to_string(),
            ));
        }

        let mut fragments = Vec::with_capacity(total_fragments);
        for (i, chunk) in message_bytes.chunks(max_fragment_payload).enumerate() {
            let encoded =
                encode_fragment(message_id_bytes, i as u16, total_fragments as u16, chunk)?;
            fragments.push(encoded);
        }

        Ok(fragments)
    }

    /// Processes an incoming fragment and reassembles if complete.
    ///
    /// Returns Ok(Some(Message)) if message is complete, Ok(None) if more fragments needed.
    pub fn process_fragment(&self, fragment_data: &[u8]) -> Result<Option<Message>> {
        self.cleanup_fragment_buffers();

        // Decode fragment from binary format
        let fragment = decode_fragment(fragment_data)?;

        // Receive-side parity with the send path (see `fragment_message`): a
        // peer must not be able to declare more fragments than we would ever
        // produce ourselves. Rejected before any buffer is allocated, so a
        // fabricated `total_fragments` (a u16, up to 65_535) costs nothing.
        if fragment.total_fragments as usize > BLE_MAX_FRAGMENT_COUNT {
            return Err(crate::Error::Other(
                "Fragment count exceeds maximum".to_string(),
            ));
        }

        // Every index must fall inside the declared range. The count cap above
        // bounds how many fragments a message may declare, but nothing stops a
        // peer from declaring a small `total_fragments` and then stuffing the
        // assembly map with up to 65_536 *distinct* out-of-range indices —
        // `buffered_bytes` only sees payload bytes, so tiny/empty fragments
        // bloat the HashMap with per-entry overhead the size bound never
        // catches. Rejecting `index >= total` closes that hole and, since no
        // `u16` index can be `< 0`, also rejects `total_fragments == 0` (an
        // assembly that could otherwise never complete and never free).
        if fragment.fragment_index >= fragment.total_fragments {
            return Err(crate::Error::Other(
                "Fragment index out of range".to_string(),
            ));
        }

        if fragment.total_fragments == 1 {
            if fragment.data.len() > DEFAULT_MAX_MESSAGE_SIZE {
                return Err(crate::Error::MessageTooLarge(
                    fragment.data.len(),
                    DEFAULT_MAX_MESSAGE_SIZE,
                ));
            }
            return Ok(Some(self.deserialize_message(&fragment.data)?));
        }

        let mut completed_payload: Option<Vec<u8>> = None;
        let mut assembly_started_at: Option<SystemTime> = None;
        // Collected outside the lock to avoid holding fragment_buffers while
        // invoking the callback (which may acquire shared_state).
        let mut eviction_info: Option<FragmentEvictionInfo> = None;

        {
            // Multi-fragment message - add to reassembly buffer
            let mut buffers = self.fragment_buffers.lock_or_recover();
            let now = SystemTime::now();

            if !buffers.contains_key(&fragment.message_id)
                && buffers.len() >= BLE_MAX_FRAGMENT_ASSEMBLIES
            {
                // Priority-based eviction: prefer evicting assemblies with less progress
                // rather than just the oldest. This preserves near-complete assemblies.
                if let Some((evict_id, completion_percent)) = buffers
                    .iter()
                    .min_by(|(_, a), (_, b)| {
                        let priority_a = a.eviction_priority(now);
                        let priority_b = b.eviction_priority(now);
                        priority_a
                            .partial_cmp(&priority_b)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .map(|(id, assembly)| {
                        let pct = (assembly.completion_ratio() * 100.0)
                            .round()
                            .clamp(0.0, 100.0) as u8;
                        (id.clone(), pct)
                    })
                {
                    tracing::debug!(
                        message_id = %evict_id,
                        completion_percent,
                        "Evicting fragment assembly to make room (priority-based)"
                    );

                    eviction_info = Some(FragmentEvictionInfo {
                        message_id: evict_id
                            .split_once(RESEND_KEY_SEPARATOR)
                            .map_or(evict_id.as_str(), |(id, _)| id)
                            .to_string(),
                        completion_percent,
                    });

                    buffers.remove(&evict_id);
                }
            }

            // Validate the fragment and compute the projected buffered size
            // with a short read-only borrow, so the overflow path below can
            // drop the whole assembly without a live &mut borrow fighting the
            // removal.
            let projected_bytes = {
                let existing = buffers.get(&fragment.message_id);

                // Every fragment of a message must agree on the total count.
                if let Some(a) = existing {
                    if a.total_fragments != fragment.total_fragments {
                        return Err(crate::Error::Other(format!(
                            "Fragment count mismatch: expected {}, got {}",
                            a.total_fragments, fragment.total_fragments
                        )));
                    }
                }

                // saturating_sub keeps a duplicate fragment index (a retransmit
                // overwriting an already-counted payload) from inflating the total.
                let prior_total = existing.map(|a| a.buffered_bytes).unwrap_or(0);
                let prior_len = existing
                    .and_then(|a| a.fragments.get(&fragment.fragment_index))
                    .map(Vec::len)
                    .unwrap_or(0);
                prior_total.saturating_sub(prior_len) + fragment.data.len()
            };

            // Enforce the reassembled-size bound incrementally, before the
            // assembly can complete. A message whose fragments would exceed the
            // limit is unrecoverable, so drop the whole assembly to free its
            // buffered bytes immediately rather than parking them until the
            // idle timeout.
            if projected_bytes > DEFAULT_MAX_MESSAGE_SIZE {
                buffers.remove(&fragment.message_id);
                return Err(crate::Error::MessageTooLarge(
                    projected_bytes,
                    DEFAULT_MAX_MESSAGE_SIZE,
                ));
            }

            // Get or create assembly buffer
            let assembly = buffers
                .entry(fragment.message_id.clone())
                .or_insert_with(|| FragmentAssembly {
                    total_fragments: fragment.total_fragments,
                    fragments: HashMap::new(),
                    started_at: now,
                    last_seen: now,
                    buffered_bytes: 0,
                });

            assembly.buffered_bytes = projected_bytes;
            assembly
                .fragments
                .insert(fragment.fragment_index, fragment.data);
            // Idle-timeout anchor: refresh on every fragment so an actively
            // arriving multi-fragment message keeps its buffer alive past the
            // BLE_FRAGMENT_TIMEOUT_SECS window measured from the first fragment.
            // Security note: a peer dribbling one fragment per sub-timeout interval
            // can therefore hold a partial assembly open indefinitely (vs. a hard
            // first-fragment deadline). The exposure is bounded by the
            // BLE_MAX_FRAGMENT_ASSEMBLIES cap + low-progress priority eviction, and
            // is the deliberate tradeoff for not tearing a slow-but-legitimate
            // multi-fragment message mid-flight.
            assembly.last_seen = now;

            // Check if complete
            if assembly.fragments.len() == assembly.total_fragments as usize {
                // Reassemble message
                let mut complete_data = Vec::new();
                for i in 0..assembly.total_fragments {
                    if let Some(data) = assembly.fragments.get(&i) {
                        complete_data.extend_from_slice(data);
                    } else {
                        return Err(crate::Error::Other(format!("Missing fragment {}", i)));
                    }
                }

                assembly_started_at = Some(assembly.started_at);
                buffers.remove(&fragment.message_id);
                completed_payload = Some(complete_data);
            }
        }

        // Fire eviction callback outside the fragment_buffers lock to avoid
        // lock ordering issues (callback may acquire shared_state). The
        // callback Arc is cloned out of its own mutex too, so a callback
        // that re-enters the transport (e.g. set_fragment_eviction_callback)
        // cannot self-deadlock.
        if let Some(info) = eviction_info {
            let cb = self.eviction_callback.lock_or_recover().clone();
            if let Some(cb) = cb {
                cb(info);
            }
        }

        if let Some(payload) = completed_payload {
            if payload.len() > DEFAULT_MAX_MESSAGE_SIZE {
                return Err(crate::Error::MessageTooLarge(
                    payload.len(),
                    DEFAULT_MAX_MESSAGE_SIZE,
                ));
            }

            let start = assembly_started_at.unwrap_or_else(SystemTime::now);
            let latency = SystemTime::now()
                .duration_since(start)
                .unwrap_or_else(|_| StdDuration::from_millis(0))
                .as_millis();
            self.record_latency(latency);

            // Deserialize complete message
            let message = self.deserialize_message(&payload)?;
            return Ok(Some(message));
        }

        // More fragments needed
        Ok(None)
    }

    /// Like [`Transport::on_fragment_received`], but attaches a
    /// transport-verified `peer_id` to the reassembled message.
    ///
    /// # Parameters
    ///
    /// * `peer_id` — The **user-level identifier** (i.e., the remote peer's
    ///   `UserId` string) that the transport layer has authenticated for this
    ///   connection. This is **not** the raw transport address (MAC, BLE device
    ///   UUID, etc.). The protocol layer uses this value to verify that
    ///   `message.sender` matches the physical peer that delivered it.
    pub fn on_fragment_received_from(&self, fragment_data: Vec<u8>, peer_id: String) -> Result<()> {
        match self.process_fragment(&fragment_data) {
            Ok(Some(mut message)) => {
                message.set_transport_peer_id(peer_id)?;
                let msg_id = message.id.clone();
                let mut queue = self.receive_queue.lock_or_recover();
                queue.push_back(message);
                tracing::debug!(
                    message_id = %msg_id,
                    "Complete message assembled from fragments (with peer identity)"
                );
                Ok(())
            }
            Ok(None) => {
                tracing::debug!("Fragment received, more needed for complete message");
                Ok(())
            }
            Err(e) => {
                tracing::warn!(error = %e, "Error processing fragment, dropping bad fragment");
                Ok(())
            }
        }
    }

    /// Re-queues a fragment at the front of the pending queue (used when platform send fails).
    pub fn requeue_fragment(&self, recipient: &str, fragment_data: Vec<u8>) {
        {
            let mut pending = self.pending_fragments.lock_or_recover();
            pending.push_front((recipient.to_string(), fragment_data));
        }

        self.update_queue_metric();
    }
}

/// Separates a message id from its resend generation in an assembly key. A
/// message id is a UUID, so it never appears in one.
const RESEND_KEY_SEPARATOR: char = '~';

/// What a frame's fragments are grouped under. A resend generation is different
/// bytes under the same message id, so it needs its own assembly: on the id alone,
/// its fragments finished a stale partial of the copy before it, decoding with the
/// old stamp or none, or were refused for a fragment count the stamp had changed.
/// A receiver treats this as an opaque key (`docs/spec/ble-framing.md`). A stamp
/// that is not a generation is ignored, as forwarders ignore it, so it cannot grow
/// the key.
fn assembly_key(message: &Message) -> String {
    let id = message.id.as_str();
    match message
        .metadata
        .get(RESEND_META_KEY)
        .and_then(|generation| generation.parse::<u64>().ok())
    {
        Some(generation) => format!("{id}{RESEND_KEY_SEPARATOR}{generation}"),
        None => id,
    }
}

fn encode_fragment(
    message_id: &[u8],
    fragment_index: u16,
    total_fragments: u16,
    data: &[u8],
) -> Result<Vec<u8>> {
    if data.len() > u16::MAX as usize {
        return Err(crate::Error::Other(
            "Fragment payload too large".to_string(),
        ));
    }

    let mut encoded = Vec::with_capacity(FRAGMENT_HEADER_FIXED + message_id.len() + data.len());
    encoded.extend_from_slice(&FRAGMENT_MAGIC);
    encoded.push(FRAGMENT_VERSION);
    encoded.push(message_id.len() as u8);
    encoded.extend_from_slice(message_id);
    encoded.extend_from_slice(&fragment_index.to_le_bytes());
    encoded.extend_from_slice(&total_fragments.to_le_bytes());
    encoded.extend_from_slice(&(data.len() as u16).to_le_bytes());
    encoded.extend_from_slice(data);
    Ok(encoded)
}

fn decode_fragment(fragment_data: &[u8]) -> Result<DecodedFragment> {
    if fragment_data.len() < FRAGMENT_HEADER_FIXED {
        return Err(crate::Error::Other("Fragment too short".to_string()));
    }

    if fragment_data[0..2] != FRAGMENT_MAGIC {
        return Err(crate::Error::Other("Invalid fragment magic".to_string()));
    }

    let version = fragment_data[2];
    if version != FRAGMENT_VERSION {
        return Err(crate::Error::Other(format!(
            "Unsupported fragment version {}",
            version
        )));
    }

    let id_len = fragment_data[3] as usize;
    let header_len = FRAGMENT_HEADER_FIXED + id_len;
    if fragment_data.len() < header_len {
        return Err(crate::Error::Other("Fragment truncated (id)".to_string()));
    }

    let mut offset = 4;
    let message_id_bytes = &fragment_data[offset..offset + id_len];
    offset += id_len;

    let message_id = String::from_utf8(message_id_bytes.to_vec())
        .map_err(|_| crate::Error::Other("Invalid UTF-8 in message ID".to_string()))?;

    if fragment_data.len() < offset + 6 {
        return Err(crate::Error::Other(
            "Fragment truncated (header)".to_string(),
        ));
    }

    let fragment_index = u16::from_le_bytes(
        fragment_data[offset..offset + 2]
            .try_into()
            .map_err(|_| crate::Error::Other("Fragment truncated (index)".to_string()))?,
    );
    offset += 2;
    let total_fragments = u16::from_le_bytes(
        fragment_data[offset..offset + 2]
            .try_into()
            .map_err(|_| crate::Error::Other("Fragment truncated (total)".to_string()))?,
    );
    offset += 2;
    let data_len = u16::from_le_bytes(
        fragment_data[offset..offset + 2]
            .try_into()
            .map_err(|_| crate::Error::Other("Fragment truncated (length)".to_string()))?,
    ) as usize;
    offset += 2;

    if fragment_data.len() < offset + data_len {
        return Err(crate::Error::Other("Fragment truncated (data)".to_string()));
    }

    let data = fragment_data[offset..offset + data_len].to_vec();

    Ok(DecodedFragment {
        message_id,
        fragment_index,
        total_fragments,
        data,
    })
}

impl Transport for BleTransport {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn transport_type(&self) -> TransportType {
        TransportType::BLE
    }

    fn status(&self) -> TransportStatus {
        *self.status.lock_or_recover()
    }

    fn metrics(&self) -> TransportMetrics {
        self.metrics.lock_or_recover().clone()
    }

    fn send(&self, message: &Message) -> Result<()> {
        let status = self.status();

        if status != TransportStatus::Available {
            return Err(crate::Error::TransportNotAvailable(format!(
                "BLE transport is not available (status: {:?})",
                status
            )));
        }

        let recipient = message.recipient.as_str().to_string();

        {
            let peers = self.peers.lock_or_recover();
            if !peers.contains_key(&recipient) {
                // Distinguish "no BLE peers at all" (ordinary offline; escalate to
                // the next transport) from "meshing with other peers but not this
                // recipient" — the latter is the keying-mismatch signal that
                // silently routes an in-range peer's message to Internet. Count and
                // warn only the latter so the metric isn't drowned out by the
                // benign no-peers case. See `recipient_not_among_peers_count`.
                if !peers.is_empty() {
                    self.recipient_not_among_peers_count
                        .fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(
                        recipient = %recipient,
                        connected_peers = peers.len(),
                        "ble: send recipient is not among the connected BLE peers while \
                         other peers are connected — likely a recipient↔device-id keying \
                         mismatch; this send will fall back off BLE"
                    );
                }
                return Err(crate::Error::PeerNotReachable(format!(
                    "BLE: no connected peer for recipient {}",
                    recipient
                )));
            }
        }

        self.send_queue
            .lock_or_recover()
            .push(recipient, message.clone());

        self.update_queue_metric();
        self.notify_fragments_available();

        Ok(())
    }

    /// A message leaves this list when the bridge pulls its first fragment:
    /// from then on it is being written, and a timeout means what it says.
    fn queued_message_ids(&self) -> Vec<String> {
        self.send_queue
            .lock_or_recover()
            .iter()
            .map(|(_, message)| message.id.as_str())
            .collect()
    }

    /// Fragments already cut from a frame are not dropped: the peer holds the
    /// start of it, and it finishes.
    fn withdraw(&self, message_id: &str) -> bool {
        let withdrawn = self.send_queue.lock_or_recover().withdraw(message_id);
        if withdrawn {
            self.update_queue_metric();
        }
        withdrawn
    }

    /// Queues `message` for a specific connected peer.
    ///
    /// Identical to [`Transport::send`] except that the queue key — which is
    /// both the write target for the platform bridge and the MTU key for
    /// fragmentation — is `peer_id` rather than `message.recipient`.
    fn send_to_peer(&self, peer_id: &str, message: &Message) -> Result<()> {
        let status = self.status();

        if status != TransportStatus::Available {
            return Err(crate::Error::TransportNotAvailable(format!(
                "BLE transport is not available (status: {:?})",
                status
            )));
        }

        {
            let peers = self.peers.lock_or_recover();
            if !peers.contains_key(peer_id) {
                return Err(crate::Error::PeerNotReachable(format!(
                    "BLE: {} is not a connected peer",
                    peer_id
                )));
            }
        }

        self.send_queue
            .lock_or_recover()
            .push(peer_id.to_string(), message.clone());

        self.update_queue_metric();
        self.notify_fragments_available();

        Ok(())
    }

    /// Lists every registered direct peer.
    ///
    /// Membership is deliberately the same test [`Transport::send`] and
    /// [`Transport::send_to_peer`] apply — presence in `peers` — rather than
    /// the `PeerDevice::connected` flag. The two must agree: a peer omitted
    /// here but accepted by the send path is a usable link a forwarding caller
    /// would never try, whereas the reverse costs only a synchronous error the
    /// caller already handles by moving to the next neighbor.
    fn connected_peers(&self) -> Vec<crate::PeerLink> {
        if self.status() != TransportStatus::Available {
            return Vec::new();
        }
        self.peers
            .lock_or_recover()
            .values()
            .map(|peer| crate::PeerLink::with_rssi(peer.device_id.clone(), peer.rssi))
            .collect()
    }

    fn receive(&self) -> Result<Option<Message>> {
        let mut queue = self.receive_queue.lock_or_recover();
        Ok(queue.pop_front())
    }

    fn start(&self) -> Result<()> {
        // Set status to Available when starting
        // Platform can still override this via on_status_changed() if BLE is not available
        *self.status.lock_or_recover() = TransportStatus::Available;
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        // **Caller contract:** the platform callback pump must already
        // be quiesced before `stop()` returns. Every `set_peer_mtu` /
        // `on_peer_discovered` / `on_fragment_received` entry takes
        // `&self`, so a late callback landing after the drains below
        // will re-seed state into what is supposed to be an at-rest
        // transport. Android/iOS bindings enforce this by draining
        // their own GATT state before calling into the Rust stop path.
        *self.status.lock_or_recover() = TransportStatus::Disconnected;
        // Drain every per-session cache on teardown so a subsequent
        // start() observes no state from the prior session. Every
        // reconnect re-runs peer discovery, fragment reassembly, and
        // MTU negotiation from scratch. Keep the drains in lockstep —
        // a one-sided drain (e.g. clearing `peer_mtus` but leaving
        // `peers` intact) would let `send()` pass its peer guard while
        // the fragmenter silently falls back to the 185-byte floor, or
        // would let stale reassembly state outlive the peer it came
        // from. The `undersized_mtu_reports` counter is a monotonic
        // lifetime metric and is intentionally *not* reset here.
        self.peers.lock_or_recover().clear();
        self.peer_mtus.lock_or_recover().clear();
        self.fragment_buffers.lock_or_recover().clear();
        self.send_queue.lock_or_recover().clear();
        self.pending_fragments.lock_or_recover().clear();
        self.receive_queue.lock_or_recover().clear();
        self.update_queue_metric();
        Ok(())
    }

    /// Called when connection status changes.
    ///
    /// When transitioning away from [`TransportStatus::Available`], all
    /// per-session state is drained so a subsequent reconnect starts clean.
    /// The drain mirrors [`Transport::stop`] and respects the same lockstep
    /// ordering (peers → peer_mtus → fragment_buffers → send_queue →
    /// pending_fragments → receive_queue). Monotonic lifetime counters
    /// (`undersized_mtu_reports`, `fragment_fallback_count`) are preserved.
    fn on_status_changed(&self, status: TransportStatus) {
        let previous = {
            let mut guard = self.status.lock_or_recover();
            let prev = *guard;
            *guard = status;
            prev
        };

        if previous == TransportStatus::Available && status != TransportStatus::Available {
            self.peers.lock_or_recover().clear();
            self.peer_mtus.lock_or_recover().clear();
            self.fragment_buffers.lock_or_recover().clear();
            self.send_queue.lock_or_recover().clear();
            self.pending_fragments.lock_or_recover().clear();
            self.receive_queue.lock_or_recover().clear();
            self.update_queue_metric();
        }
    }

    /// Called when raw fragment data is received from BLE (platform callback).
    ///
    /// This handles fragmentation reassembly and queues complete messages.
    fn on_fragment_received(&self, fragment_data: Vec<u8>) -> Result<()> {
        match self.process_fragment(&fragment_data) {
            Ok(Some(message)) => {
                // Message complete - queue it
                let mut queue = self.receive_queue.lock_or_recover();
                queue.push_back(message.clone());
                // Note: sender/recipient are intentionally not logged to protect user privacy
                tracing::debug!(
                    message_id = %message.id,
                    "Complete message assembled from fragments"
                );
                Ok(())
            }
            Ok(None) => {
                // More fragments needed
                tracing::debug!("Fragment received, more needed for complete message");
                Ok(())
            }
            Err(e) => {
                // Log error but don't fail - just drop bad fragment
                tracing::warn!(error = %e, "Error processing fragment, dropping bad fragment");
                Ok(())
            }
        }
    }

    /// Called when raw fragment data arrives from a known peer.
    ///
    /// Delegates to the inherent
    /// [`BleTransport::on_fragment_received_from`], which records the peer on
    /// the reassembled message. An empty `peer_id` is treated as "the platform
    /// did not identify this link" and falls back to the anonymous path rather
    /// than failing the frame.
    fn on_fragment_received_from(&self, fragment_data: Vec<u8>, peer_id: String) -> Result<()> {
        if peer_id.is_empty() {
            return self.on_fragment_received(fragment_data);
        }
        BleTransport::on_fragment_received_from(self, fragment_data, peer_id)
    }

    /// Gets the next fragment to send (for platform implementation).
    ///
    /// Returns (recipient, fragment_data) or None if no messages to send.
    fn get_next_fragment(&self) -> Result<Option<(String, Vec<u8>)>> {
        // Check for pending fragments first
        if let Some(fragment) = {
            let mut pending = self.pending_fragments.lock_or_recover();
            pending.pop_front()
        } {
            self.update_queue_metric();
            return Ok(Some(fragment));
        }

        // No serialized fragments waiting – pull a fresh message from the queue
        let maybe_message = {
            let mut queue = self.send_queue.lock_or_recover();
            queue.pop_front()
        };

        let Some((recipient, message)) = maybe_message else {
            self.update_queue_metric();
            return Ok(None);
        };

        // Size against the queue key, not `message.recipient`: the key is the
        // peer this batch is about to be written to, which for a forwarded
        // frame is the next hop rather than the final recipient.
        let fragments = self.fragment_message_for(&recipient, &message)?;

        if fragments.is_empty() {
            self.update_queue_metric();
            return Ok(None);
        }

        {
            let mut pending = self.pending_fragments.lock_or_recover();
            for fragment in fragments {
                pending.push_back((recipient.clone(), fragment));
            }
        }

        self.update_queue_metric();

        let result = {
            let mut pending = self.pending_fragments.lock_or_recover();
            pending.pop_front()
        };

        self.update_queue_metric();

        Ok(result)
    }

    /// Registers the callback that wakes the platform when outbound
    /// fragments become available. Same slot as
    /// [`BleTransport::set_on_fragments_available`] — BLE's "messages" are
    /// its fragments.
    fn set_on_messages_available(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        self.set_on_fragments_available(callback);
    }

    /// Records the maximum usable fragment payload for a peer after BLE MTU
    /// negotiation.
    ///
    /// The platform layer passes the already-header-adjusted value — iOS via
    /// `CBPeripheral.maximumWriteValueLength(for:)`, Android via
    /// `onMtuChanged` followed by `mtu - 3`. Accepted values are clamped to
    /// [`MAX_REASONABLE_BLE_PAYLOAD`] on the high end to protect the
    /// fragmenter from native layers reporting nonsensical sizes.
    ///
    /// **Undersized values are rejected, not clamped up.** A report below
    /// [`BLE_MAX_FRAGMENT_SIZE`] means the link's real usable payload is
    /// smaller than our fallback floor — storing a clamped-up 185 would
    /// cause the fragmenter to emit chunks the controller cannot transmit
    /// and every fragment to that peer would be silently dropped. We warn
    /// and drop any previously stored entry so [`Self::peer_mtu`] falls
    /// back to [`BLE_MAX_FRAGMENT_SIZE`]. Dropping (rather than leaving
    /// the prior entry in place) is load-bearing for mid-link
    /// renegotiation: if a peer had a stored 400 and the controller
    /// later renegotiates down to 20, silently keeping 400 would still
    /// produce writes the new link cannot honor. Self-consistent with
    /// the invariant that we do not operate below that floor on the
    /// platforms we target (both iOS and Android request the BLE-5
    /// maximum ATT MTU and every modern controller negotiates well
    /// above 188).
    fn set_peer_mtu(&self, peer_id: &str, max_payload: usize) {
        // Symmetric with the debug warn in `fragment_message`: neither
        // platform ever calls `set_peer_mtu` for a peer it has not
        // already announced via `blePeerDiscovered`, so a store with
        // no matching `peers` entry is either a buggy platform layer
        // or a broken keying contract. Debug-only to keep the hot
        // path free of an extra mutex acquisition in release builds.
        #[cfg(debug_assertions)]
        {
            if !self.peers.lock_or_recover().contains_key(peer_id) {
                tracing::warn!(
                    peer = %peer_id,
                    max_payload,
                    "ble: set_peer_mtu for unregistered peer — platform must call \
                     on_peer_discovered before reporting MTU, otherwise the stored \
                     entry will not be cleared on peer loss"
                );
            }
        }
        if max_payload < BLE_MAX_FRAGMENT_SIZE {
            self.undersized_mtu_reports.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(
                peer = %peer_id,
                max_payload,
                floor = BLE_MAX_FRAGMENT_SIZE,
                "ble: undersized MTU report; dropping stored entry and falling back"
            );
            self.peer_mtus.lock_or_recover().remove(peer_id);
            return;
        }
        let clamped = max_payload.min(MAX_REASONABLE_BLE_PAYLOAD);
        tracing::debug!(
            peer = %peer_id,
            raw = max_payload,
            clamped,
            "ble: stored per-peer MTU"
        );
        self.peer_mtus
            .lock_or_recover()
            .insert(peer_id.to_string(), clamped);
    }

    /// Removes any stored MTU for a peer (called on disconnect or before
    /// renegotiation).
    fn clear_peer_mtu(&self, peer_id: &str) {
        tracing::debug!(peer = %peer_id, "ble: cleared per-peer MTU");
        self.peer_mtus.lock_or_recover().remove(peer_id);
    }
}

/// BLE transport builder for configuration.
pub struct BleTransportBuilder {
    device_id: String,
}

impl BleTransportBuilder {
    /// Creates a new builder.
    pub fn new(device_id: impl Into<String>) -> Self {
        Self {
            device_id: device_id.into(),
        }
    }

    /// Builds the BLE transport.
    pub fn build(self) -> BleTransport {
        BleTransport::new(self.device_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use offline_protocol_core::{AppId, Message, MessagePriority, UserId, TTL};
    use offline_protocol_sealed::ACK_FOR_KEY;

    fn peer_device(id: &str) -> PeerDevice {
        PeerDevice {
            device_id: id.to_string(),
            address: "AA:BB:CC:DD:EE:FF".to_string(),
            rssi: -60,
            last_seen: offline_protocol_core::time::SystemTime::now(),
            connected: false,
        }
    }

    fn small_message() -> Message {
        Message::new(
            UserId::new("alice").unwrap(),
            UserId::new("bob").unwrap(),
            AppId::new("app").unwrap(),
            "hi",
        )
    }

    #[test]
    fn a_reading_moves_only_a_linked_peer_and_is_smoothed() {
        // SHA-256("abc") begins ba7816bf 8f01cfea: the digest is the standard
        // one, so any platform can compute it without this crate.
        assert_eq!(
            node_hash("abc"),
            [0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea]
        );

        let transport = BleTransport::new("me");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("carol"));

        assert!(transport.on_peer_rssi("carol", -41));
        assert_eq!(
            transport.get_peer("carol").unwrap().rssi,
            -54,
            "0.7 * -60 + 0.3 * -41, rounded"
        );
        assert_eq!(
            transport
                .connected_peers()
                .iter()
                .find(|l| l.peer_id == "carol")
                .unwrap()
                .rssi,
            Some(-54)
        );
        assert!(
            !transport.on_peer_rssi("eve", -30),
            "never introduces a peer"
        );
        assert!(transport.get_peer("eve").is_none());
    }

    /// Raw readings swing about ±8 dB between samples. Two links 10 dB apart
    /// must keep their order through that noise, or the mesh relay hands the
    /// retransmissions of one frame to different neighbours.
    #[test]
    fn reading_noise_does_not_reorder_links() {
        let transport = BleTransport::new("me");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("strong"));
        transport.on_peer_discovered(peer_device("weak"));
        let quality = |id: &str| {
            let link = transport
                .connected_peers()
                .into_iter()
                .find(|l| l.peer_id == id)
                .unwrap();
            link.link_quality().value()
        };
        for i in 0..60 {
            // Opposite phases, so the two readings cross every sample.
            let swing = if i % 2 == 0 { 8 } else { -8 };
            transport.on_peer_rssi("strong", -60 + swing);
            transport.on_peer_rssi("weak", -70 - swing);
            if i >= 10 {
                assert!(
                    quality("strong") > quality("weak"),
                    "reordered at sample {i}"
                );
            }
        }
        // A lasting change still moves the ranking.
        for _ in 0..30 {
            transport.on_peer_rssi("weak", -45);
        }
        assert!(quality("weak") > quality("strong"));
    }

    #[test]
    fn send_to_peer_targets_the_hop_and_sizes_by_its_mtu() {
        let transport = BleTransport::new("relay");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("carol"));
        // Carol's link negotiated a large MTU; bob (the recipient) is not a
        // peer here at all, so sizing by recipient would fall back to the floor.
        transport.set_peer_mtu("carol", 500);

        let message = small_message(); // addressed to bob
        transport.send_to_peer("carol", &message).unwrap();

        let (target, _) = transport
            .get_next_fragment()
            .unwrap()
            .expect("fragment queued for the hop");
        assert_eq!(target, "carol");
        // Sized against carol's 500-byte MTU, not the 185-byte floor: a small
        // message fits in exactly one fragment.
        assert!(transport.get_next_fragment().unwrap().is_none());
        assert_eq!(transport.fragment_fallback_count(), 0);
    }

    #[test]
    fn send_to_peer_refuses_an_unconnected_peer() {
        let transport = BleTransport::new("relay");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("carol"));

        let result = transport.send_to_peer("dave", &small_message());
        assert!(matches!(result, Err(crate::Error::PeerNotReachable(_))));
    }

    #[test]
    fn connected_peers_matches_what_the_send_path_accepts() {
        let transport = BleTransport::new("relay");
        transport.on_peer_discovered(peer_device("carol"));

        // Nothing is addressable while the transport is down.
        assert!(transport.connected_peers().is_empty());

        transport.start().unwrap();
        let links = transport.connected_peers();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].peer_id, "carol");
        assert_eq!(links[0].rssi, Some(-60));
        // Every listed link is one send_to_peer will accept.
        assert!(transport
            .send_to_peer(&links[0].peer_id, &small_message())
            .is_ok());

        transport.on_peer_lost("carol");
        assert!(transport.connected_peers().is_empty());
    }

    #[test]
    fn test_ble_transport_creation() {
        let transport = BleTransport::new("test-device");
        assert_eq!(transport.device_id(), "test-device");
        assert_eq!(transport.status(), TransportStatus::Unavailable);
    }

    #[test]
    fn test_ble_send_when_unavailable_fails() {
        let transport = BleTransport::new("test-device");
        let msg = small_message();
        let result = transport.send(&msg);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            crate::Error::TransportNotAvailable(_)
        ));
    }

    #[test]
    fn test_ble_start_stop() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        assert_eq!(transport.status(), TransportStatus::Available);
        transport.stop().unwrap();
        assert_eq!(transport.status(), TransportStatus::Disconnected);
    }

    #[test]
    fn test_ble_recipient_not_among_peers_count_signals_keying_mismatch() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();

        // No BLE peers at all: PeerNotReachable, but this is the ordinary offline
        // case (escalating to the next transport is correct) and must NOT be counted.
        assert!(matches!(
            transport.send(&small_message()).unwrap_err(),
            crate::Error::PeerNotReachable(_)
        ));
        assert_eq!(transport.recipient_not_among_peers_count(), 0);

        // Meshing with another peer ("alice") but not the addressed recipient
        // ("bob"): the keying-mismatch signal — a physically-present mesh whose
        // ids don't match the send target. This MUST be counted.
        transport.on_peer_discovered(peer_device("alice"));
        assert!(matches!(
            transport.send(&small_message()).unwrap_err(),
            crate::Error::PeerNotReachable(_)
        ));
        assert_eq!(transport.recipient_not_among_peers_count(), 1);

        // Recipient now connected: send succeeds and the counter does not move.
        transport.on_peer_discovered(peer_device("bob"));
        transport.send(&small_message()).unwrap();
        assert_eq!(transport.recipient_not_among_peers_count(), 1);
    }

    #[test]
    fn test_ble_on_status_changed() {
        let transport = BleTransport::new("test-device");
        transport.on_status_changed(TransportStatus::Available);
        assert_eq!(transport.status(), TransportStatus::Available);
        transport.on_status_changed(TransportStatus::Error);
        assert_eq!(transport.status(), TransportStatus::Error);
    }

    #[test]
    fn test_ble_on_status_changed_drains_session_state() {
        let transport = BleTransport::new("test-device");
        transport.on_status_changed(TransportStatus::Available);

        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 244);
        transport.send(&small_message()).unwrap();

        // Seed a fragment buffer via on_fragment_received with a partial fragment.
        // Simpler: insert directly.
        transport.fragment_buffers.lock().unwrap().insert(
            "msg-1".to_string(),
            FragmentAssembly {
                total_fragments: 2,
                fragments: HashMap::new(),
                started_at: SystemTime::now(),
                last_seen: SystemTime::now(),
                buffered_bytes: 0,
            },
        );

        // Bump a lifetime counter so we can verify it survives.
        transport
            .undersized_mtu_reports
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        // Transition away from Available.
        transport.on_status_changed(TransportStatus::Unavailable);

        assert!(transport.peers.lock().unwrap().is_empty());
        assert!(transport.peer_mtus.lock().unwrap().is_empty());
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());
        assert!(transport.send_queue.lock().unwrap().is_empty());
        assert!(transport.pending_fragments.lock().unwrap().is_empty());
        assert!(transport.receive_queue.lock().unwrap().is_empty());
        assert_eq!(transport.metrics.lock().unwrap().queue_depth, 0);

        // Lifetime counters must survive.
        assert_eq!(
            transport
                .undersized_mtu_reports
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
    }

    /// A message counts as queued until the bridge pulls its first fragment.
    /// The sender reads this to tell "not sent yet" from "unanswered" when an
    /// acknowledgement times out.
    #[test]
    fn queued_message_ids_lists_a_message_until_its_first_fragment_is_pulled() {
        let transport = BleTransport::new("test-device");
        transport.on_status_changed(TransportStatus::Available);
        transport.on_peer_discovered(peer_device("bob"));
        let message = small_message();
        transport.send(&message).unwrap();

        assert_eq!(transport.queued_message_ids(), vec![message.id.as_str()]);
        assert!(transport.get_next_fragment().unwrap().is_some());
        assert!(transport.queued_message_ids().is_empty());
    }

    #[test]
    fn test_ble_on_status_changed_available_to_available_preserves_state() {
        let transport = BleTransport::new("test-device");
        transport.on_status_changed(TransportStatus::Available);

        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 244);
        transport.send(&small_message()).unwrap();

        // Transition Available → Available must not clear anything.
        transport.on_status_changed(TransportStatus::Available);

        assert_eq!(transport.peers.lock().unwrap().len(), 1);
        assert_eq!(transport.peer_mtus.lock().unwrap().len(), 1);
        assert!(!transport.send_queue.lock().unwrap().is_empty());
    }

    #[test]
    fn test_ble_on_status_changed_non_available_to_non_available_no_drain() {
        let transport = BleTransport::new("test-device");

        // Start at Unavailable (default), add a peer manually.
        transport
            .peers
            .lock()
            .unwrap()
            .insert("alice".to_string(), peer_device("alice"));

        // Transition Unavailable → Error — should NOT drain because
        // previous was not Available.
        transport.on_status_changed(TransportStatus::Error);
        assert_eq!(transport.peers.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_ble_peer_mtu_defaults_to_fallback() {
        let transport = BleTransport::new("test-device");
        assert_eq!(transport.peer_mtu("unknown-peer"), BLE_MAX_FRAGMENT_SIZE);
    }

    #[test]
    fn test_ble_set_peer_mtu_records_and_clamps() {
        let transport = BleTransport::new("test-device");

        // Reasonable value stored verbatim.
        transport.set_peer_mtu("alice", 244);
        assert_eq!(transport.peer_mtu("alice"), 244);

        // Undersized value is rejected outright — no entry is stored, so
        // peer_mtu falls back to BLE_MAX_FRAGMENT_SIZE rather than
        // recording a clamped-up 185 that the controller cannot honor.
        transport.set_peer_mtu("bob", 20);
        assert_eq!(transport.peer_mtu("bob"), BLE_MAX_FRAGMENT_SIZE);
        assert!(
            !transport.peer_mtus.lock().unwrap().contains_key("bob"),
            "undersized MTU report must not be stored"
        );

        // Oversized value clamped down to MAX_REASONABLE_BLE_PAYLOAD.
        transport.set_peer_mtu("carol", 9999);
        assert_eq!(transport.peer_mtu("carol"), MAX_REASONABLE_BLE_PAYLOAD);

        // Exact floor is accepted and stored.
        transport.set_peer_mtu("dave", BLE_MAX_FRAGMENT_SIZE);
        assert_eq!(transport.peer_mtu("dave"), BLE_MAX_FRAGMENT_SIZE);
        assert!(transport.peer_mtus.lock().unwrap().contains_key("dave"));

        // Per-peer isolation.
        assert_eq!(transport.peer_mtu("alice"), 244);
    }

    #[test]
    fn test_ble_undersized_renegotiation_drops_stored_entry() {
        // Regression: the reject branch must remove any prior entry, not
        // just return early. Otherwise a stored-400 → renegotiate-to-20
        // transition keeps the stale 400 and the fragmenter writes chunks
        // the new link cannot honor.
        let transport = BleTransport::new("test-device");
        transport.set_peer_mtu("alice", 400);
        assert_eq!(transport.peer_mtu("alice"), 400);

        transport.set_peer_mtu("alice", 20);
        assert_eq!(transport.peer_mtu("alice"), BLE_MAX_FRAGMENT_SIZE);
        assert!(
            !transport.peer_mtus.lock().unwrap().contains_key("alice"),
            "undersized renegotiation must drop the stale entry"
        );
    }

    #[test]
    fn test_ble_stop_drains_peer_mtus() {
        // stop() must clear per-peer MTUs so a subsequent start() cannot
        // observe stale values from the prior session.
        let transport = BleTransport::new("test-device");
        transport.set_peer_mtu("alice", 400);
        transport.set_peer_mtu("bob", 300);
        assert_eq!(transport.peer_mtu("alice"), 400);
        assert_eq!(transport.peer_mtu("bob"), 300);

        transport.stop().unwrap();

        assert!(transport.peer_mtus.lock().unwrap().is_empty());
        assert_eq!(transport.peer_mtu("alice"), BLE_MAX_FRAGMENT_SIZE);
        assert_eq!(transport.peer_mtu("bob"), BLE_MAX_FRAGMENT_SIZE);
    }

    #[test]
    fn test_ble_stop_drains_all_per_session_state() {
        // stop() must drain every per-session cache in lockstep. A
        // one-sided drain would let `send()` pass its peer guard while
        // the fragmenter silently falls back to the 185-byte floor, or
        // would let stale reassembly state outlive the peer it came
        // from.
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 400);
        transport.send(&small_message()).unwrap();
        // Seed a partial reassembly buffer by feeding one of two
        // fragments from a larger message.
        let big = Message::builder(
            UserId::new("alice").unwrap(),
            UserId::new("bob").unwrap(),
            AppId::new("app").unwrap(),
        )
        .content("z".repeat(600))
        .build();
        let frags = transport.fragment_message(&big).unwrap();
        assert!(frags.len() > 1);
        transport.on_fragment_received(frags[0].clone()).unwrap();
        // Queue a received message so the receive_queue is non-empty.
        transport.on_message_received(small_message());

        assert!(!transport.peers.lock().unwrap().is_empty());
        assert!(!transport.peer_mtus.lock().unwrap().is_empty());
        assert!(!transport.fragment_buffers.lock().unwrap().is_empty());
        assert!(
            !transport.send_queue.lock().unwrap().is_empty()
                || !transport.pending_fragments.lock().unwrap().is_empty()
        );
        assert!(!transport.receive_queue.lock().unwrap().is_empty());

        transport.stop().unwrap();

        assert!(transport.peers.lock().unwrap().is_empty());
        assert!(transport.peer_mtus.lock().unwrap().is_empty());
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());
        assert!(transport.send_queue.lock().unwrap().is_empty());
        assert!(transport.pending_fragments.lock().unwrap().is_empty());
        assert!(transport.receive_queue.lock().unwrap().is_empty());
    }

    #[test]
    fn test_ble_on_peer_lost_clears_stored_mtu() {
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("alice"));
        transport.set_peer_mtu("alice", 400);
        assert_eq!(transport.peer_mtu("alice"), 400);

        transport.on_peer_lost("alice");
        // Peer map and MTU map must drop in lockstep so a reconnect cannot
        // observe a stale value from the previous link.
        assert!(transport.get_peer("alice").is_none());
        assert_eq!(transport.peer_mtu("alice"), BLE_MAX_FRAGMENT_SIZE);
    }

    #[test]
    fn test_ble_clear_peer_mtu_reverts_to_fallback() {
        let transport = BleTransport::new("test-device");
        transport.set_peer_mtu("alice", 400);
        assert_eq!(transport.peer_mtu("alice"), 400);
        transport.clear_peer_mtu("alice");
        assert_eq!(transport.peer_mtu("alice"), BLE_MAX_FRAGMENT_SIZE);
    }

    #[test]
    fn test_ble_fragment_size_differs_per_peer() {
        let transport = BleTransport::new("test-device");
        let sender = UserId::new("alice").unwrap();
        let app_id = AppId::new("app").unwrap();
        let content = "y".repeat(1024);

        // Two messages with identical content but different recipients so
        // the fragmenter keys into different per-peer MTU slots.
        let msg_small = Message::builder(
            sender.clone(),
            UserId::new("small-peer").unwrap(),
            app_id.clone(),
        )
        .content(content.clone())
        .build();
        let msg_big = Message::builder(sender, UserId::new("big-peer").unwrap(), app_id)
            .content(content)
            .build();

        // `fragment_message` warns if the recipient is not a registered
        // direct peer — reflect the real send() precondition in the test
        // setup so the warn path does not trigger spurious log noise.
        transport.on_peer_discovered(peer_device("small-peer"));
        transport.on_peer_discovered(peer_device("big-peer"));
        transport.set_peer_mtu("small-peer", BLE_MAX_FRAGMENT_SIZE);
        transport.set_peer_mtu("big-peer", 500);

        let small_frags = transport.fragment_message(&msg_small).unwrap();
        let big_frags = transport.fragment_message(&msg_big).unwrap();

        // Larger MTU ⇒ fewer fragments, each individual fragment larger.
        assert!(big_frags.len() < small_frags.len());
        let max_small = small_frags.iter().map(|f| f.len()).max().unwrap();
        let max_big = big_frags.iter().map(|f| f.len()).max().unwrap();
        assert!(max_big > max_small);
        assert!(max_small <= BLE_MAX_FRAGMENT_SIZE);
        assert!(max_big <= 500);
    }

    #[test]
    fn test_ble_fragment_unknown_peer_uses_fallback() {
        let transport = BleTransport::new("test-device");
        // "bob" is a registered direct peer, but no MTU has been reported
        // for it yet — the fragmenter must fall back to
        // BLE_MAX_FRAGMENT_SIZE.
        transport.on_peer_discovered(peer_device("bob"));
        let msg = small_message();
        let fragments = transport.fragment_message(&msg).unwrap();
        for fragment in &fragments {
            assert!(fragment.len() <= BLE_MAX_FRAGMENT_SIZE);
        }
    }

    #[test]
    fn test_ble_upward_renegotiation_overwrites_stored_mtu() {
        // Mid-link upward renegotiation: a peer starts at 400, the
        // controller later renegotiates up to 500. The stored entry must
        // track the latest value so subsequent fragments size against the
        // real capacity rather than remaining pinned at the first
        // negotiated value.
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("alice"));

        transport.set_peer_mtu("alice", 400);
        assert_eq!(transport.peer_mtu("alice"), 400);

        transport.set_peer_mtu("alice", 500);
        assert_eq!(transport.peer_mtu("alice"), 500);

        // And the fragmenter actually picks up the new size — emit the
        // same payload before and after and observe that the post-
        // renegotiation batch has larger individual fragments.
        let msg = Message::builder(
            UserId::new("sender").unwrap(),
            UserId::new("alice").unwrap(),
            AppId::new("app").unwrap(),
        )
        .content("x".repeat(1024))
        .build();

        transport.set_peer_mtu("alice", 300);
        let small_frags = transport.fragment_message(&msg).unwrap();
        transport.set_peer_mtu("alice", 500);
        let big_frags = transport.fragment_message(&msg).unwrap();

        let max_small = small_frags.iter().map(|f| f.len()).max().unwrap();
        let max_big = big_frags.iter().map(|f| f.len()).max().unwrap();
        assert!(
            max_big > max_small,
            "upward reneg must produce larger fragments: {} vs {}",
            max_big,
            max_small
        );
        assert!(big_frags.len() < small_frags.len());
    }

    #[test]
    fn test_ble_stop_start_round_trip_is_fresh() {
        // stop() must leave the transport in a state where a subsequent
        // start() observes no carry-over from the prior session: no
        // stored MTUs, no peers, no queued fragments. Round-trip through
        // a full start → seed → stop → start → verify cycle.
        // `small_message()` has recipient "bob", so the seeded peer must
        // also be "bob" for the send() precondition to pass. Keying the
        // test to match the real send-path invariant (recipient ==
        // device_id) catches any regression where stop/start leaks a
        // ghost peer under a different key.
        let transport = BleTransport::new("test-device");

        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 400);
        transport.send(&small_message()).unwrap();
        assert_eq!(transport.peer_mtu("bob"), 400);

        transport.stop().unwrap();
        transport.start().unwrap();

        // Peer map, MTU map, and send queue must all be empty — a fresh
        // start observes no residue from the prior session.
        assert!(transport.get_peer("bob").is_none());
        assert_eq!(transport.peer_mtu("bob"), BLE_MAX_FRAGMENT_SIZE);

        // After re-start, `send()` must fail because there are no peers
        // — which is exactly the "at-rest" precondition start() must
        // satisfy. If any per-session state had leaked, `send()` would
        // succeed against a ghost peer.
        let result = transport.send(&small_message());
        assert!(
            matches!(result, Err(crate::Error::PeerNotReachable(_))),
            "send after stop/start must report no reachable peer, got {:?}",
            result
        );

        // Re-seeding the same peer with a different MTU works as
        // expected — no stale entry shadowing the new value.
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 250);
        assert_eq!(transport.peer_mtu("bob"), 250);
    }

    #[test]
    fn test_ble_undersized_mtu_reports_counter() {
        // The counter must:
        //   - start at zero
        //   - increment exactly once per undersized report
        //   - NOT increment on accepted values (including exact floor)
        //   - NOT increment on clamped-down oversized values
        //   - survive the clear_peer_mtu path (monotonic lifetime counter,
        //     never reset)
        let transport = BleTransport::new("test-device");
        assert_eq!(transport.undersized_mtu_reports(), 0);

        transport.set_peer_mtu("alice", 20);
        assert_eq!(transport.undersized_mtu_reports(), 1);

        // Accepted value — no increment.
        transport.set_peer_mtu("bob", 400);
        assert_eq!(transport.undersized_mtu_reports(), 1);

        // Exact floor — accepted, no increment.
        transport.set_peer_mtu("carol", BLE_MAX_FRAGMENT_SIZE);
        assert_eq!(transport.undersized_mtu_reports(), 1);

        // Oversized — clamped down, no increment.
        transport.set_peer_mtu("dave", 9999);
        assert_eq!(transport.undersized_mtu_reports(), 1);

        // Another undersized report — increment to 2.
        transport.set_peer_mtu("eve", 10);
        assert_eq!(transport.undersized_mtu_reports(), 2);

        // Monotonic across clear_peer_mtu — this is a lifetime counter,
        // not a per-peer state.
        transport.clear_peer_mtu("bob");
        assert_eq!(transport.undersized_mtu_reports(), 2);

        // Undersized renegotiation of an existing peer still counts.
        transport.set_peer_mtu("alice", 15);
        assert_eq!(transport.undersized_mtu_reports(), 3);
    }

    #[test]
    fn test_ble_fragment_fallback_count_increments_on_registered_peer_without_mtu() {
        // The keying-contract telemetry counter must:
        //   - start at zero
        //   - increment exactly once per fragment_message call that
        //     falls back to BLE_MAX_FRAGMENT_SIZE because the recipient
        //     is a registered direct peer with no stored per-peer MTU
        //     (the contract-break case)
        //   - NOT increment once an MTU has been recorded for that peer
        //   - NOT increment when the recipient is not a registered
        //     direct peer (the benign send/on_peer_lost race — see
        //     `test_ble_fragment_fallback_count_ignores_teardown_race`)
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        assert_eq!(transport.fragment_fallback_count(), 0);

        // No MTU stored for "bob" but it IS a registered direct peer —
        // this is the contract-break shape and must increment.
        let msg = small_message();
        transport.fragment_message(&msg).unwrap();
        assert_eq!(transport.fragment_fallback_count(), 1);

        // Another send in the same pre-flush window — increment again.
        transport.fragment_message(&msg).unwrap();
        assert_eq!(transport.fragment_fallback_count(), 2);

        // Record an MTU; subsequent sends must NOT increment.
        transport.set_peer_mtu("bob", 400);
        transport.fragment_message(&msg).unwrap();
        transport.fragment_message(&msg).unwrap();
        assert_eq!(transport.fragment_fallback_count(), 2);

        // Clearing the MTU re-opens the fallback window for a still-
        // registered peer — increment again.
        transport.clear_peer_mtu("bob");
        transport.fragment_message(&msg).unwrap();
        assert_eq!(transport.fragment_fallback_count(), 3);
    }

    #[test]
    fn test_ble_fragment_fallback_count_ignores_teardown_race() {
        // Benign send/on_peer_lost race: `send()` validates and
        // enqueues while the peer is live, then `on_peer_lost` drops
        // both `peers` and `peer_mtus` in lockstep, then
        // `get_next_fragment` pops the queued message and calls
        // `fragment_message`. The miss branch must NOT increment
        // `fragment_fallback_count` in this shape, because the
        // invariant (MTU-before-discover) was not violated — the
        // peer simply evaporated mid-send. Counting this case would
        // drown the real signal out on every disconnect with
        // in-flight sends.
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 400);
        assert_eq!(transport.fragment_fallback_count(), 0);

        // Simulate the peer disappearing between `send()` enqueue and
        // `get_next_fragment` fragmentation. `fragment_message` is
        // called directly (mirroring the code path inside
        // `get_next_fragment`) for a recipient that is neither in
        // `peers` nor in `peer_mtus`.
        transport.on_peer_lost("bob");
        let msg = small_message();
        transport.fragment_message(&msg).unwrap();

        assert_eq!(
            transport.fragment_fallback_count(),
            0,
            "teardown race must not tick the contract-break counter"
        );
    }

    #[test]
    fn test_ble_golden_path_handshake_never_falls_back() {
        // Pins the MTU-before-discover ordering invariant from the
        // Rust side. Both platform layers MUST call
        // `set_peer_mtu` before `on_peer_discovered` so that by the
        // time any fragmenting send can reach a live peer the MTU
        // is already on file — see `BleManager.swift`
        // (`didUpdateValueFor` DEVICE_ID branch: `bleSetPeerMtu`
        // precedes `blePeerDiscovered`) and
        // `BleTransportFacade.kt` (`handleDeviceIdRead` flushes
        // staged MTU via `onDeviceIdResolved` before
        // `blePeerDiscovered`). A regression that swaps the order
        // on either platform would let the first send fall back,
        // and with `peers.contains_key` now gating the counter,
        // that exact shape (registered direct peer + no MTU on
        // file) is what this test pins.
        //
        // If this test starts failing, either a platform layer
        // reordered its handshake OR a refactor introduced a
        // recipient -> device_id translation that breaks the
        // keying contract. Do NOT "fix" by registering an MTU
        // inside this test — go find the regression.
        let transport = BleTransport::new("test-device");

        // Golden ordering: MTU first, then peer-discovered — same
        // as the platforms.
        transport.set_peer_mtu("bob", 400);
        transport.on_peer_discovered(peer_device("bob"));

        let msg = small_message();
        let fragments = transport.fragment_message(&msg).unwrap();
        assert!(!fragments.is_empty());

        assert_eq!(
            transport.fragment_fallback_count(),
            0,
            "golden-path handshake must not fall back — the \
             platform-side MTU-before-discover invariant regressed, \
             or the recipient -> device_id keying contract broke"
        );
    }

    #[test]
    fn test_ble_peripheral_role_disconnect_must_not_clear_central_mtu() {
        // Regression pin for the bug fixed in commit c0ff33e (see
        // BleTransportFacade.handleCentralDisconnectedOnMain).
        //
        // The Rust transport has no concept of central vs. peripheral
        // role — there is one peer, one MTU. The platform layers own
        // which role "populated" a given entry. Before the fix, the
        // Android facade's peripheral-role disconnect handler was
        // calling `bleClearPeerMtu` under the mistaken belief that the
        // peripheral-role disconnect owned MTU teardown. It did not:
        // `peer_mtus[deviceId]` is populated by the central-role link
        // via `CentralGattClient.onMtuChanged → flushPeerMtu`, and
        // clearing it on a peripheral-role disconnect demoted an alive
        // central-role link from its negotiated BLE 5 MTU back to the
        // 185-byte floor for the rest of the link's life.
        //
        // This test pins the Rust-side contract that the platform fix
        // depends on: the *only* valid signals that affect
        // `peer_mtus[X]` are `set_peer_mtu(X, ...)`,
        // `clear_peer_mtu(X)`, `on_peer_lost(X)`, and the full-state
        // drains on `stop()`. A peripheral-role disconnect that
        // (correctly) calls none of those must leave fragment sizing
        // untouched. If a future refactor causes `fragment_message`
        // to re-read state in a way that is not idempotent across
        // "no-op" calls, this test catches it.
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 400);

        let msg = Message::builder(
            UserId::new("alice").unwrap(),
            UserId::new("bob").unwrap(),
            AppId::new("app").unwrap(),
        )
        .content("x".repeat(1024))
        .build();

        let pre_frags = transport.fragment_message(&msg).unwrap();
        let pre_max = pre_frags.iter().map(|f| f.len()).max().unwrap();
        assert!(
            pre_max > BLE_MAX_FRAGMENT_SIZE,
            "pre-disconnect fragments must size against the negotiated 400-byte MTU"
        );

        // Simulated peripheral-role disconnect: the fix requires the
        // platform layer to call *none* of `on_peer_lost`,
        // `clear_peer_mtu`, `set_peer_mtu`. Anything else here would
        // either clobber the central-role MTU state or declare the
        // peer universally lost.

        let post_frags = transport.fragment_message(&msg).unwrap();
        let post_max = post_frags.iter().map(|f| f.len()).max().unwrap();
        assert_eq!(
            pre_max, post_max,
            "peripheral-role disconnect must not change fragment sizing for an alive central-role link"
        );
        assert_eq!(pre_frags.len(), post_frags.len());
        assert_eq!(
            transport.fragment_fallback_count(),
            0,
            "a no-op peripheral-role disconnect must not tick the keying-contract counter"
        );
        assert_eq!(
            transport.peer_mtu("bob"),
            400,
            "peer MTU must survive a peripheral-role disconnect at the Rust layer"
        );
    }

    #[test]
    fn test_ble_platform_handle() {
        let transport = BleTransport::new("test-device");
        assert_eq!(transport.platform_handle(), None);
        transport.set_platform_handle(42);
        assert_eq!(transport.platform_handle(), Some(42));
    }

    #[test]
    fn test_ble_update_metrics() {
        let transport = BleTransport::new("test-device");
        let mut m = TransportMetrics::default();
        m.rssi = Some(-70);
        transport.update_metrics(m);
        assert_eq!(transport.metrics().rssi, Some(-70));
    }

    #[test]
    fn test_ble_peer_discovery() {
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("peer-1"));
        let peers = transport.get_peers();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].device_id, "peer-1");
        assert!(transport.get_peer("peer-1").is_some());
        assert!(transport.get_peer("other").is_none());
    }

    #[test]
    fn test_ble_peer_lost() {
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("peer-1"));
        transport.on_peer_lost("peer-1");
        assert_eq!(transport.get_peers().len(), 0);
    }

    #[test]
    fn test_ble_has_pending_sends_dequeue_send_get_queue_depth() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("bob"));
        let msg = small_message();
        transport.send(&msg).unwrap();
        assert!(transport.has_pending_sends());
        assert_eq!(transport.get_queue_depth(), 1);
        let dequeued = transport.dequeue_send();
        assert!(dequeued.is_some());
        assert!(!transport.has_pending_sends());
        assert_eq!(transport.get_queue_depth(), 0);
        assert!(transport.dequeue_send().is_none());
    }

    #[test]
    fn test_ble_serialize_deserialize_message() {
        let transport = BleTransport::new("test-device");
        let msg = small_message();
        let data = transport.serialize_message(&msg).unwrap();
        let back = transport.deserialize_message(&data).unwrap();
        assert_eq!(back.id, msg.id);
        assert_eq!(back.content, msg.content);
    }

    #[test]
    fn test_ble_deserialize_invalid_json() {
        let transport = BleTransport::new("test-device");
        let result = transport.deserialize_message(b"not json");
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            crate::Error::SerializationError(_)
        ));
    }

    #[test]
    fn test_ble_single_fragment_roundtrip() {
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 512);
        let msg = small_message();
        let fragments = transport.fragment_message(&msg).unwrap();
        assert_eq!(
            fragments.len(),
            1,
            "small message with large MTU should fit in one fragment"
        );
        let reconstructed = transport.process_fragment(&fragments[0]).unwrap();
        assert!(reconstructed.is_some());
        assert_eq!(reconstructed.unwrap().content, msg.content);
    }

    #[test]
    fn test_ble_fragment_roundtrip() {
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        let sender = UserId::new("alice").unwrap();
        let recipient = UserId::new("bob").unwrap();
        let app_id = AppId::new("app").unwrap();
        let content = "x".repeat(512);

        let message = Message::builder(sender, recipient, app_id)
            .content(content.clone())
            .priority(MessagePriority::High)
            .ttl(TTL::new(8).unwrap())
            .build();

        let fragments = transport.fragment_message(&message).unwrap();
        assert!(fragments.len() > 1);
        for fragment in &fragments {
            assert!(fragment.len() <= BLE_MAX_FRAGMENT_SIZE);
        }

        let mut reconstructed = None;
        for fragment in fragments {
            if let Some(msg) = transport.process_fragment(&fragment).unwrap() {
                reconstructed = Some(msg);
            }
        }

        let reconstructed = reconstructed.expect("Expected complete message");
        assert_eq!(reconstructed.content, content);
    }

    #[test]
    fn test_ble_fragment_roundtrip_binary_wire() {
        // A binary-stamped message must survive fragmentation and reassembly:
        // the wire-v1 magic byte rides in the first fragment's payload and the
        // reassembly path auto-detects it, so the frame decodes back intact.
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        let sender = UserId::new("alice").unwrap();
        let recipient = UserId::new("bob").unwrap();
        let app_id = AppId::new("app").unwrap();
        let content = "x".repeat(512);

        let mut message = Message::builder(sender, recipient, app_id)
            .content(content.clone())
            .priority(MessagePriority::High)
            .ttl(TTL::new(8).unwrap())
            .build();
        // Stamp binary, exactly as the transport manager does for a peer that
        // advertised support; `fragment_message` serializes via
        // `serialize_message_with`, which honors the stamp.
        message.set_wire_codec(offline_protocol_core::WireCodec::BinaryV1);
        assert_eq!(
            transport.serialize_message(&message).unwrap().first(),
            Some(&offline_protocol_core::WIRE_V1_MAGIC),
            "a binary-stamped message serializes to a wire-v1 frame"
        );

        let fragments = transport.fragment_message(&message).unwrap();
        assert!(
            fragments.len() > 1,
            "512-byte content must span multiple BLE fragments"
        );

        let mut reconstructed = None;
        for fragment in fragments {
            if let Some(msg) = transport.process_fragment(&fragment).unwrap() {
                reconstructed = Some(msg);
            }
        }
        let reconstructed = reconstructed.expect("Expected complete message");
        assert_eq!(reconstructed.content, content);
        assert_eq!(reconstructed.id, message.id);
        // Reassembly decodes back to a plain message; the codec stamp is not
        // carried on the wire (it defaults to JSON), matching the JSON path.
        assert_eq!(
            reconstructed.wire_codec(),
            offline_protocol_core::WireCodec::Json
        );
    }

    #[test]
    fn test_ble_process_fragment_invalid_magic() {
        let transport = BleTransport::new("test-device");
        let mut bad = vec![0x00, 0x00, 1, 0, 0, 0, 0, 0, 0, 0]; // wrong magic
        bad.extend_from_slice(b"{}");
        let result = transport.process_fragment(&bad);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), crate::Error::Other(s) if s.contains("magic")));
    }

    #[test]
    fn test_ble_process_fragment_too_short() {
        let transport = BleTransport::new("test-device");
        let result = transport.process_fragment(&[0x4f, 0x50]); // "OP" only
        assert!(result.is_err());
        assert!(
            matches!(result.unwrap_err(), crate::Error::Other(s) if s.contains("short") || s.contains("truncat"))
        );
    }

    #[test]
    fn test_ble_process_fragment_wrong_version() {
        let transport = BleTransport::new("test-device");
        // Minimal header with wrong version: magic(2) + version(1)=99 + id_len(1)=0 + index(2) + total(2) + data_len(2)
        let bad = [b'O', b'P', 99u8, 0u8, 0u8, 0u8, 1u8, 0u8, 0u8, 0u8];
        let result = transport.process_fragment(&bad);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), crate::Error::Other(s) if s.contains("version")));
    }

    #[test]
    fn test_ble_on_fragment_received_complete_queues_message() {
        let transport = BleTransport::new("test-device");
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 512);
        let msg = small_message();
        let fragments = transport.fragment_message(&msg).unwrap();
        for fragment in &fragments {
            transport.on_fragment_received(fragment.clone()).unwrap();
        }
        let received = transport.receive().unwrap();
        assert!(received.is_some());
        assert_eq!(received.unwrap().content, msg.content);
    }

    #[test]
    fn test_ble_on_fragment_received_bad_data_drops_ok() {
        let transport = BleTransport::new("test-device");
        let result = transport.on_fragment_received(vec![0u8; 5]);
        assert!(result.is_ok()); // drops bad fragment, doesn't propagate error
    }

    #[test]
    fn test_ble_get_next_fragment_requeue() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("bob"));
        let msg = small_message();
        transport.send(&msg).unwrap();
        let first = transport.get_next_fragment().unwrap();
        assert!(first.is_some());
        let (recipient, data) = first.unwrap();
        transport.requeue_fragment(&recipient, data.clone());
        let again = transport.get_next_fragment().unwrap();
        assert!(again.is_some());
        assert_eq!(again.unwrap().1, data);
    }

    #[test]
    fn test_ble_get_next_fragment_none_when_empty() {
        let transport = BleTransport::new("test-device");
        assert!(transport.get_next_fragment().unwrap().is_none());
    }

    #[test]
    fn test_ble_on_message_received() {
        let transport = BleTransport::new("test-device");
        let msg = small_message();
        transport.on_message_received(msg.clone());
        let received = transport.receive().unwrap();
        assert!(received.is_some());
        assert_eq!(received.unwrap().id, msg.id);
    }

    #[test]
    fn test_ble_send_rejects_unknown_peer() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        let msg = small_message();
        let result = transport.send(&msg);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            crate::Error::PeerNotReachable(_)
        ));
    }

    #[test]
    fn test_ble_send_allows_known_peer() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("bob"));
        let msg = small_message();
        assert!(transport.send(&msg).is_ok());
    }

    #[test]
    fn test_ble_send_after_peer_lost() {
        let transport = BleTransport::new("test-device");
        transport.start().unwrap();
        transport.on_peer_discovered(peer_device("bob"));
        assert!(transport.send(&small_message()).is_ok());
        transport.on_peer_lost("bob");
        let result = transport.send(&small_message());
        assert!(matches!(
            result.unwrap_err(),
            crate::Error::PeerNotReachable(_)
        ));
    }

    #[test]
    fn test_ble_transport_builder() {
        let transport = BleTransportBuilder::new("my-device").build();
        assert_eq!(transport.device_id(), "my-device");
        assert_eq!(transport.transport_type(), TransportType::BLE);
    }

    #[test]
    fn test_ble_reassembled_payload_rejects_oversized() {
        let transport = BleTransport::new("test-device");
        // Split an oversized payload across many fragments so each individual
        // fragment's data_len fits in a u16 but the running total crosses
        // DEFAULT_MAX_MESSAGE_SIZE before the assembly completes. The bound is
        // enforced incrementally, so rejection fires on the first fragment that
        // pushes the buffered total over the limit — not only at completion.
        // chunk_size stays well under u16::MAX; `+ 2` guarantees the
        // reassembled total would exceed DEFAULT_MAX_MESSAGE_SIZE.
        let chunk_size: usize = 60_000;
        let num_fragments = (DEFAULT_MAX_MESSAGE_SIZE / chunk_size) + 2;
        // First fragment index whose cumulative bytes exceed the limit:
        // chunk_size * (i + 1) > DEFAULT_MAX_MESSAGE_SIZE  <=>  i >= floor(limit / chunk_size).
        let overflow_at = DEFAULT_MAX_MESSAGE_SIZE / chunk_size;

        for i in 0..num_fragments {
            let frag = encode_fragment(
                b"big",
                i as u16,
                num_fragments as u16,
                &vec![0xAA; chunk_size],
            )
            .unwrap();

            let result = transport.process_fragment(&frag);
            if i < overflow_at {
                // Under the limit so far — incomplete, buffered.
                assert!(result.unwrap().is_none());
            } else {
                // This fragment pushes the running total over the limit and
                // must be rejected before the assembly ever completes.
                assert!(matches!(
                    result.unwrap_err(),
                    crate::Error::MessageTooLarge(_, _)
                ));
                break;
            }
        }

        // The overflowing assembly must have been dropped, not left parked.
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());
    }

    #[test]
    fn test_ble_process_fragment_rejects_excessive_total() {
        let transport = BleTransport::new("test-device");

        // A fragment declaring more than BLE_MAX_FRAGMENT_COUNT fragments is
        // rejected up front, before any reassembly buffer is allocated.
        let over = encode_fragment(b"evil", 0, (BLE_MAX_FRAGMENT_COUNT + 1) as u16, b"x").unwrap();
        assert!(matches!(
            transport.process_fragment(&over).unwrap_err(),
            crate::Error::Other(s) if s.contains("Fragment count exceeds maximum")
        ));

        // The u16 ceiling is likewise rejected.
        let max = encode_fragment(b"evil", 0, u16::MAX, b"x").unwrap();
        assert!(transport.process_fragment(&max).is_err());

        // Neither rejected fragment left an assembly behind.
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());

        // The boundary value (exactly BLE_MAX_FRAGMENT_COUNT) is accepted and
        // buffered as an incomplete assembly.
        let ok = encode_fragment(b"good", 0, BLE_MAX_FRAGMENT_COUNT as u16, b"x").unwrap();
        assert!(transport.process_fragment(&ok).unwrap().is_none());
        assert_eq!(transport.fragment_buffers.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_ble_incremental_size_bound_rejects_before_completion() {
        let transport = BleTransport::new("test-device");

        // A small, valid fragment count (well under BLE_MAX_FRAGMENT_COUNT) but
        // large per-fragment payloads: the running total must trip the size
        // bound long before the final fragment could arrive.
        let total_fragments: u16 = 30;
        let chunk_size: usize = 60_000;
        let overflow_at = DEFAULT_MAX_MESSAGE_SIZE / chunk_size;

        let mut rejected_at = None;
        for i in 0..total_fragments as usize {
            let frag = encode_fragment(
                b"partial",
                i as u16,
                total_fragments,
                &vec![0x5A; chunk_size],
            )
            .unwrap();
            match transport.process_fragment(&frag) {
                Ok(opt) => assert!(opt.is_none(), "fragment {i} should not complete"),
                Err(crate::Error::MessageTooLarge(_, _)) => {
                    rejected_at = Some(i);
                    break;
                }
                Err(e) => panic!("unexpected error at fragment {i}: {e}"),
            }
        }

        let rejected_at = rejected_at.expect("size bound should have rejected before completion");
        assert_eq!(
            rejected_at, overflow_at,
            "rejection should fire on the first overflowing fragment"
        );
        assert!(
            rejected_at < total_fragments as usize - 1,
            "rejection must happen strictly before the assembly could complete"
        );
        // The overflowing assembly was dropped, not parked.
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());
    }

    #[test]
    fn test_ble_duplicate_fragment_index_does_not_inflate_size() {
        let transport = BleTransport::new("test-device");

        // Re-sending the same fragment index must overwrite, not accumulate:
        // 100 copies of a ~60 KiB fragment at index 0 stay well under the
        // 1 MiB bound because each replaces the last.
        let chunk_size: usize = 60_000;
        for _ in 0..100 {
            let frag = encode_fragment(b"dup", 0, 4, &vec![0xC3; chunk_size]).unwrap();
            assert!(
                transport.process_fragment(&frag).unwrap().is_none(),
                "duplicate index should never trip the size bound"
            );
        }

        // A normal small message still reassembles cleanly afterwards.
        transport.on_peer_discovered(peer_device("bob"));
        transport.set_peer_mtu("bob", 244);
        let msg = small_message();
        let fragments = transport.fragment_message(&msg).unwrap();
        let mut done = None;
        for f in fragments {
            if let Some(m) = transport.process_fragment(&f).unwrap() {
                done = Some(m);
            }
        }
        assert_eq!(
            done.expect("message should reassemble").content,
            msg.content
        );
    }

    #[test]
    fn test_ble_process_fragment_rejects_out_of_range_index() {
        let transport = BleTransport::new("test-device");

        // A fragment whose index falls at or beyond the declared count must be
        // rejected before it is buffered. Without this, a peer could declare a
        // small `total_fragments` (satisfying the count cap) yet address tens of
        // thousands of distinct out-of-range indices.
        let total: u16 = 4;
        for bad_index in [total, total + 1, 100, u16::MAX] {
            let frag = encode_fragment(b"oob", bad_index, total, b"x").unwrap();
            assert!(
                matches!(
                    transport.process_fragment(&frag).unwrap_err(),
                    crate::Error::Other(s) if s.contains("Fragment index out of range")
                ),
                "index {bad_index} (total {total}) should be rejected"
            );
        }

        // Nothing was buffered by the rejected fragments.
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());

        // The last valid index (total - 1) is still accepted and buffered.
        let ok = encode_fragment(b"oob", total - 1, total, b"x").unwrap();
        assert!(transport.process_fragment(&ok).unwrap().is_none());
        assert_eq!(transport.fragment_buffers.lock().unwrap().len(), 1);
    }

    #[test]
    fn test_ble_process_fragment_rejects_zero_total() {
        let transport = BleTransport::new("test-device");

        // `total_fragments == 0` describes an assembly that can never complete —
        // `fragments.len()` is at least 1 once any fragment lands, so it never
        // equals 0. The index-range guard rejects it for free: no u16 index is
        // less than 0, so every fragment claiming total 0 is out of range.
        for index in [0u16, 1, u16::MAX] {
            let frag = encode_fragment(b"zero", index, 0, b"x").unwrap();
            assert!(
                matches!(
                    transport.process_fragment(&frag).unwrap_err(),
                    crate::Error::Other(s) if s.contains("Fragment index out of range")
                ),
                "total_fragments == 0 (index {index}) should be rejected"
            );
        }
        assert!(transport.fragment_buffers.lock().unwrap().is_empty());
    }

    #[test]
    fn test_ble_distinct_out_of_range_indices_cannot_bloat_assembly_map() {
        let transport = BleTransport::new("test-device");

        // The byte-size bound only counts payload bytes, so empty/tiny fragments
        // never trip it, and the count cap bounds only how many fragments a
        // message may *declare* — not how many distinct indices actually land.
        // Without the index-range guard, a peer declaring `total_fragments = 2`
        // could park thousands of distinct out-of-range indices, each a HashMap
        // entry whose overhead the byte counter never sees. Every one must be
        // rejected, leaving no assembly behind.
        let total: u16 = 2;
        for index in 2u16..5_000 {
            let frag = encode_fragment(b"flood", index, total, b"").unwrap();
            assert!(
                transport.process_fragment(&frag).is_err(),
                "out-of-range index {index} must be rejected, not buffered"
            );
        }
        assert!(
            transport.fragment_buffers.lock().unwrap().is_empty(),
            "out-of-range indices must never create an assembly"
        );
    }

    #[test]
    fn test_fragment_eviction_fires_callback() {
        let transport = BleTransport::new("test-device");

        let evictions: Arc<Mutex<Vec<FragmentEvictionInfo>>> = Arc::new(Mutex::new(Vec::new()));
        let evictions_clone = evictions.clone();
        transport.set_fragment_eviction_callback(Some(Arc::new(move |info| {
            evictions_clone.lock().unwrap().push(info);
        })));

        // Fill the reassembly buffer to capacity with partial assemblies.
        // Each entry: message_id "msg-N", fragment 0 of 4 (so 25% complete),
        // grouped under a resend generation, which the event must not report.
        for i in 0..BLE_MAX_FRAGMENT_ASSEMBLIES {
            let msg_id = format!("msg-{i}~1");
            let frag = encode_fragment(msg_id.as_bytes(), 0, 4, b"payload-data").unwrap();
            let result = transport.process_fragment(&frag).unwrap();
            assert!(result.is_none(), "partial fragment should not complete");
        }

        // No evictions yet
        assert!(evictions.lock().unwrap().is_empty());

        // Add one more — must trigger eviction of the least-valuable entry.
        let trigger_frag = encode_fragment(b"new-msg", 0, 4, b"payload-data").unwrap();
        let result = transport.process_fragment(&trigger_frag).unwrap();
        assert!(result.is_none());

        let captured = evictions.lock().unwrap();
        assert_eq!(captured.len(), 1, "exactly one eviction should fire");
        assert_eq!(captured[0].completion_percent, 25);
        assert!(
            captured[0].message_id.starts_with("msg-"),
            "evicted entry should be one of the pre-filled assemblies"
        );
        assert!(
            !captured[0].message_id.contains('~'),
            "the event names the message, not its assembly"
        );
    }

    /// A resend generation is different bytes under the same message id: a
    /// stale partial of the copy before it must neither swallow it nor block it.
    /// On one id, the fragments of the stamped frame finished the old assembly
    /// and decoded with the old stamp or none, or were refused outright when the
    /// stamp pushed the frame over a fragment boundary, which is the case a
    /// resend exists to recover.
    #[test]
    fn a_stale_partial_does_not_touch_the_next_resend_generation() {
        let stamped = |message: &Message, generation: &str| {
            let mut copy = message.clone();
            copy.metadata
                .insert(RESEND_META_KEY.to_string(), generation.to_string());
            copy
        };
        let assemble = |transport: &BleTransport, fragments: Vec<Vec<u8>>| {
            fragments
                .into_iter()
                .filter_map(|fragment| transport.process_fragment(&fragment).unwrap())
                .collect::<Vec<_>>()
        };
        // Long enough to span fragments, whichever way the stamp falls.
        let mut message = small_message();
        message.content = "x".repeat(2_000);

        for (name, from, to) in [
            ("the first copy to generation 1", None, "1"),
            ("one generation to the next", Some("1"), "2"),
        ] {
            let transport = BleTransport::new("test-device");
            let earlier = from.map_or_else(|| message.clone(), |g| stamped(&message, g));
            let mut partial = transport.fragment_message(&earlier).unwrap();
            assert!(partial.len() > 2);
            partial.remove(1);
            assert!(assemble(&transport, partial).is_empty());

            let next = stamped(&message, to);
            let complete = assemble(&transport, transport.fragment_message(&next).unwrap());
            assert_eq!(complete.len(), 1, "{name}");
            assert_eq!(
                complete[0]
                    .metadata
                    .get(RESEND_META_KEY)
                    .map(String::as_str),
                Some(to),
                "{name}"
            );
            assert_eq!(complete[0].id, message.id, "{name}");
        }
    }

    /// The stamp can push a frame over a fragment boundary, which changes the
    /// fragment count. That must not be a count mismatch against a stale partial.
    #[test]
    fn a_stamp_that_adds_a_fragment_is_not_a_count_mismatch() {
        let transport = BleTransport::new("test-device");
        let mut message = small_message();
        let with_stamp = |message: &Message| {
            let mut copy = message.clone();
            copy.metadata
                .insert(RESEND_META_KEY.to_string(), "1".to_string());
            copy
        };
        // Grow the frame until the stamp alone adds a fragment.
        let mut base = 200;
        loop {
            message.content = "x".repeat(base);
            let plain = transport.fragment_message(&message).unwrap().len();
            let stamped = transport
                .fragment_message(&with_stamp(&message))
                .unwrap()
                .len();
            if plain > 2 && stamped > plain {
                break;
            }
            base += 1;
            assert!(base < 20_000, "no size puts the stamp over a boundary");
        }

        let mut partial = transport.fragment_message(&message).unwrap();
        partial.pop();
        for fragment in partial {
            assert!(transport.process_fragment(&fragment).unwrap().is_none());
        }
        let mut complete = None;
        for fragment in transport.fragment_message(&with_stamp(&message)).unwrap() {
            complete = complete.or(transport.process_fragment(&fragment).unwrap());
        }
        assert!(complete.is_some());
    }

    #[test]
    fn test_fragment_eviction_callback_can_reenter_transport() {
        let transport = Arc::new(BleTransport::new("test-device"));

        let fired = Arc::new(Mutex::new(false));
        let fired_clone = Arc::clone(&fired);
        let transport_clone = Arc::clone(&transport);
        transport.set_fragment_eviction_callback(Some(Arc::new(move |_info| {
            // Re-enters the transport from inside the callback. If the
            // eviction fired with the callback mutex held, re-locking it
            // here would self-deadlock. Clearing the callback while it is
            // executing is safe because the caller holds its own Arc clone.
            transport_clone.set_fragment_eviction_callback(None);
            *fired_clone.lock().unwrap() = true;
        })));

        // Fill the reassembly buffer to capacity, then push one more
        // assembly to trigger an eviction (same setup as
        // test_fragment_eviction_fires_callback).
        for i in 0..BLE_MAX_FRAGMENT_ASSEMBLIES {
            let msg_id = format!("msg-{i}");
            let frag = encode_fragment(msg_id.as_bytes(), 0, 4, b"payload-data").unwrap();
            assert!(transport.process_fragment(&frag).unwrap().is_none());
        }
        let trigger_frag = encode_fragment(b"new-msg", 0, 4, b"payload-data").unwrap();
        assert!(transport.process_fragment(&trigger_frag).unwrap().is_none());

        assert!(
            *fired.lock().unwrap(),
            "eviction callback should have fired"
        );
    }

    /// A capacity eviction drops an inbound partial message. That is not an
    /// outcome of any send of ours, so it must leave the delivery counters
    /// untouched; recording it as a send failure, with no success ever
    /// recorded, pinned BLE's delivery ratio at zero (#557).
    #[test]
    fn a_capacity_eviction_is_not_a_send_failure() {
        let transport = BleTransport::new("test-device");
        for i in 0..BLE_MAX_FRAGMENT_ASSEMBLIES {
            let msg_id = format!("msg-{i}");
            let frag = encode_fragment(msg_id.as_bytes(), 0, 4, b"payload-data").unwrap();
            assert!(transport.process_fragment(&frag).unwrap().is_none());
        }
        let trigger_frag = encode_fragment(b"new-msg", 0, 4, b"payload-data").unwrap();
        assert!(transport.process_fragment(&trigger_frag).unwrap().is_none());
        assert_eq!(
            transport.fragment_buffers.lock_or_recover().len(),
            BLE_MAX_FRAGMENT_ASSEMBLIES,
            "one assembly must have been evicted to admit the new one"
        );

        let metrics = transport.metrics();
        assert_eq!(metrics.sample_count(), 0);
        assert_eq!(metrics.delivery_ratio, None);
        assert_eq!(metrics.drop_rate, None);
    }

    /// The idle-timeout path drops an inbound partial message too, and is
    /// equally not a send outcome (#557).
    #[test]
    fn an_idle_expired_assembly_is_not_a_send_failure() {
        let transport = BleTransport::new("test-device");
        let stale = SystemTime::now() - StdDuration::from_secs(BLE_FRAGMENT_TIMEOUT_SECS + 1);
        transport.fragment_buffers.lock_or_recover().insert(
            "stale-msg".to_string(),
            FragmentAssembly {
                total_fragments: 4,
                fragments: HashMap::from([(0, b"payload-data".to_vec())]),
                started_at: stale,
                last_seen: stale,
                buffered_bytes: 12,
            },
        );

        // Any received fragment runs the idle cleanup first.
        let frag = encode_fragment(b"fresh-msg", 0, 4, b"payload-data").unwrap();
        assert!(transport.process_fragment(&frag).unwrap().is_none());

        let buffers = transport.fragment_buffers.lock_or_recover();
        assert!(!buffers.contains_key("stale-msg"), "stale assembly expired");
        assert!(buffers.contains_key("fresh-msg"));
        drop(buffers);

        let metrics = transport.metrics();
        assert_eq!(metrics.sample_count(), 0);
        assert_eq!(metrics.delivery_ratio, None);
        assert_eq!(metrics.drop_rate, None);
    }

    #[test]
    fn an_acknowledgement_is_queued_ahead_of_data_but_behind_earlier_acknowledgements() {
        let transport = BleTransport::new("test-device");
        transport.on_status_changed(TransportStatus::Available);
        transport.on_peer_discovered(peer_device("bob"));

        let data: Vec<Message> = (0..3).map(|_| small_message()).collect();
        let mut ack = small_message();
        ack.metadata
            .insert(ACK_FOR_KEY.to_string(), "first".to_string());
        let mut second_ack = small_message();
        second_ack
            .metadata
            .insert(ACK_FOR_KEY.to_string(), "second".to_string());

        transport.send(&data[0]).unwrap();
        transport.send(&data[1]).unwrap();
        transport.send(&ack).unwrap();
        transport.send(&data[2]).unwrap();
        transport.send(&second_ack).unwrap();

        let order: Vec<_> = transport
            .send_queue
            .lock()
            .unwrap()
            .iter()
            .map(|(_, message)| message.id.clone())
            .collect();
        assert_eq!(
            order,
            vec![
                ack.id.clone(),
                second_ack.id.clone(),
                data[0].id.clone(),
                data[1].id.clone(),
                data[2].id.clone()
            ],
            "acknowledgements stop retry timers; queued behind data they arrived too late"
        );
    }

    #[test]
    fn a_frame_for_the_neighbour_is_queued_ahead_of_frames_it_only_carries() {
        let transport = BleTransport::new("test-device");
        transport.on_status_changed(TransportStatus::Available);
        transport.on_peer_discovered(peer_device("bob"));

        let to_carol = |content: &str| {
            Message::new(
                UserId::new("alice").unwrap(),
                UserId::new("carol").unwrap(),
                AppId::new("app").unwrap(),
                content,
            )
        };
        let carried = [to_carol("one"), to_carol("two")];
        let direct = small_message();

        // Handed to bob for carol, who is out of range: the copies a resend
        // to an absent group member hands each neighbour.
        transport.send_to_peer("bob", &carried[0]).unwrap();
        transport.send_to_peer("bob", &carried[1]).unwrap();
        transport.send(&direct).unwrap();

        let order: Vec<_> = transport
            .send_queue
            .lock()
            .unwrap()
            .iter()
            .map(|(key, message)| (key.clone(), message.id.clone()))
            .collect();
        assert_eq!(
            order,
            vec![
                ("bob".to_string(), direct.id.clone()),
                ("bob".to_string(), carried[0].id.clone()),
                ("bob".to_string(), carried[1].id.clone()),
            ],
            "the neighbour's own frame must not wait behind a backlog for someone it cannot reach"
        );
    }
}
