//! Constants used throughout the offline-protocol crate.

/// Default time-to-live for messages.
pub const DEFAULT_INITIAL_TTL: u8 = 8;

/// Metadata key for ACK messages indicating which message ID the ACK is for.
///
/// Re-exported rather than declared, because a leaf node writes the same key on
/// the acknowledgements it owes and cannot reach this crate. The one home is
/// `offline-protocol-sealed`; a second spelling here would be a pair that stops
/// answering each other with nothing failing to build.
pub use offline_protocol_sealed::ACK_FOR_KEY;

/// Metadata key for ACK messages indicating the hop count.
pub const ACK_HOP_COUNT_KEY: &str = "ack_hop_count";

/// Metadata key for ACK messages indicating the transport used.
pub const ACK_TRANSPORT_KEY: &str = "ack_transport";

/// Metadata key on an ACK that answers a frame without delivering it. Absent
/// on an ordinary delivery ACK.
pub const ACK_STATUS_KEY: &str = "ack_status";

/// [`ACK_STATUS_KEY`] value: the recipient can never decrypt the frame it
/// names (a spent ratchet generation, a dead epoch, or the pending-decryption
/// queue gave up on it). The sender resends the message once; it is
/// never `message_delivered`. Still a delivery ACK in shape, so a relay holding
/// the frame drops it.
pub const ACK_STATUS_UNDECRYPTABLE: &str = "undecryptable";

/// Metadata key on a delivery ACK that answers more than one frame: the ids
/// after the one in [`ACK_FOR_KEY`], comma-separated. Sent only to a peer that
/// advertised [`ACK_COALESCED_V1`](offline_protocol_sealed::ACK_COALESCED_V1),
/// and never on an `undecryptable` answer. A peer that ignores it still
/// settles the first id, and the rest through their resends' duplicate
/// re-acknowledgement.
pub const ACK_MORE_KEY: &str = "ack_more";

/// How many frames one coalesced delivery ACK may answer. Five keeps a
/// coalesced ACK inside one fragment at the 185-byte floor's neighbour, the
/// 512-byte fragment both phones negotiate: 264 bytes plus four 37-byte ids.
pub const ACK_COALESCE_MAX: usize = 5;

/// The longest a delivery ACK waits to be coalesced with others to the same
/// peer. Short against the 10-second acknowledgement timeout; long enough
/// that at a few messages a second each ACK frame answers two or three.
pub const ACK_COALESCE_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

/// How long a delivery stays answered against further copies of the same mesh
/// flood: copies that relays carried, under the same resend generation.
///
/// Each answer is a flood of its own back across the mesh, and one delivery
/// arrives by as many paths as neighbors carried it, so answering every copy
/// sent up to four floods per message in a crowd of phones holding four links
/// each, which is what ran the send budgets dry and lost receipts. The copies
/// of one flood land within seconds of each other; a sender's resend a full
/// acknowledgement timeout (ten seconds) on carries a new generation, so it is
/// answered whatever the window. Earlier resends are copies of the first flood:
/// a recipient hears them only through devices that never took it or from the
/// one forwarder beside the sender, and inside the window they go unanswered
/// like any relayed copy. Long enough for a flood to finish arriving: a forward
/// is abandoned once five seconds overdue.
pub const MESH_COPY_ANSWER_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// Metadata key marking a frame the SDK sent on its own: control traffic,
/// key packages, data-sync frames, receipts, typing, presence, and a 1:1
/// Welcome no user message is waiting on.
///
/// Set to `"1"` in the cleartext envelope so the relay can tell these from
/// the user's own messages (both are opaque `__MLS_ENC__` ciphertext to it)
/// and skip the "new message" push for an offline recipient. Frames built
/// for the application's user-content sends never carry it. Unsigned like
/// all metadata; receivers ignore it.
pub const NO_ALERT_KEY: &str = "no_alert";

/// Maximum number of entries in the outbox before evicting oldest entries.
/// This prevents unbounded memory growth when messages cannot be delivered.
pub const MAX_OUTBOX_ENTRIES: usize = 500;

/// How many cancelled messages are remembered so that a late acknowledgement
/// still reports the delivery. Past it the oldest is forgotten, and a copy of
/// it that arrives is not reported.
pub const MAX_CANCELLED_MESSAGES: usize = 256;

/// Absolute cap on a restored outbox entry's total lifetime, as a multiple
/// of `outbox_max_lifetime_ms`, measured from `first_sent_at`.
///
/// The restore path refreshes the carrier-relative TTL of an entry that
/// lapsed while the process was down (restart ⇒ fresh delivery window).
/// Without an absolute bound, an app used briefly once past each lifetime
/// keeps re-granting the entry a fresh window forever, so "expiry is
/// terminal" would only hold in-process. Past this cap the entry is dropped
/// at restore with a terminal `message_failed` instead of refreshed
/// (4 × 7 days = 28 days at the default lifetime).
pub const OUTBOX_ABSOLUTE_LIFETIME_FACTOR: i32 = 4;

/// Maximum number of messages to keep in history for topology visualization.
/// This prevents unbounded memory growth while maintaining enough history
/// for accurate network statistics.
pub const MAX_MESSAGE_HISTORY: usize = 1000;

/// Number of messages to remove when history exceeds the maximum.
/// This provides a buffer to avoid frequent cleanup operations.
pub const HISTORY_CLEANUP_BATCH_SIZE: usize = 100;

/// Threshold for compacting observed stats to prevent unbounded growth.
pub const OBSERVED_STATS_COMPACT_THRESHOLD: u32 = 10_000;

/// EMA (Exponential Moving Average) alpha for latency tracking.
pub const LATENCY_EMA_ALPHA: f32 = 0.3;

/// EMA alpha for hop count tracking.
pub const HOP_COUNT_EMA_ALPHA: f32 = 0.2;

/// Default chunk size for file transfers (32 KB).
pub const DEFAULT_CHUNK_SIZE: usize = 32 * 1024;

/// Chunk size for BLE file transfers (4 KB).
/// Reduces BLE double-fragmentation: ~22 BLE fragments per chunk instead of ~240.
pub const CHUNK_SIZE_BLE: usize = 4 * 1024;

/// Chunk size for Internet file transfers (256 KB).
/// Fewer round-trips over WebSocket where bandwidth is plentiful.
pub const CHUNK_SIZE_INTERNET: usize = 256 * 1024;

/// Maximum chunks in flight for BLE media transfers.
/// BLE's low bandwidth means fewer concurrent chunks to avoid congestion.
pub const MEDIA_WINDOW_SIZE_BLE: usize = 2;

/// Maximum chunks in flight for Internet media transfers.
pub const MEDIA_WINDOW_SIZE_INTERNET: usize = 8;

/// Default maximum chunks in flight for media transfers.
pub const DEFAULT_MEDIA_WINDOW_SIZE: usize = 4;

/// Chunk size for media transfers on the peer-stream slot (a Wi-Fi Direct
/// group, a LAN, AWDL or a fast link): 64 KiB.
///
/// Larger than the default so that the bytes in flight grow without the
/// chunks in flight growing: each chunk is a generation of the 1:1 session
/// ratchet, and the receiver keeps only
/// `SENDER_RATCHET_OUT_OF_ORDER_TOLERANCE` (32) of them for late arrivals
/// (see [`MAX_CONCURRENT_MEDIA_TRANSFERS_PER_PEER`]).
pub const CHUNK_SIZE_PEER_STREAM: usize = 64 * 1024;

/// Maximum chunks in flight for media transfers on the peer-stream slot.
///
/// Eight 64 KiB chunks, 512 KiB in flight. At four 32 KiB chunks a 1 MiB file
/// over a fast link took 8.0 to 8.7 s on two phones (ADR 0038): about 128 KiB
/// per acknowledgement round, with receipts coalesced for up to 500 ms, so
/// the transfer waited on acknowledgements rather than on the link. The
/// window is eight and not more because it counts ratchet generations: two
/// transfers to one peer at eight leave half the receiver's out-of-order
/// tolerance for everything else on the session, which a window of sixteen
/// used up entirely. The platform managers queue up to 4 MiB per stream
/// before dropping, so 512 KiB stays well inside what a stream holds.
pub const MEDIA_WINDOW_SIZE_PEER_STREAM: usize = 8;

/// Maximum entries in the dedicated media outbox.
/// Smaller than the main outbox since the sliding window limits in-flight chunks.
pub const MAX_MEDIA_OUTBOX_ENTRIES: usize = 100;

/// Maximum persisted outbound media transfer descriptors restored after a
/// restart (newest-first). Small on purpose: each maps to a
/// `MediaResendRequired` the app is expected to act on, and concurrent
/// transfers are already capped per peer.
pub const MAX_MEDIA_DESCRIPTORS: usize = 16;

/// Maximum concurrent outbound media transfers per recipient when chunks are
/// MLS-encrypted.
///
/// Encrypted chunks share the recipient's 1:1 session ratchet with text, and
/// the receiver retains out-of-order message keys for only
/// `SENDER_RATCHET_OUT_OF_ORDER_TOLERANCE` (32) generations. Each transfer
/// keeps up to `MEDIA_WINDOW_SIZE_INTERNET` (8) chunks in flight, so two
/// concurrent transfers bound the media-side in-flight gap at 16
/// generations, leaving room for up to 16 further messages interleaved on
/// the same ratchet before a delayed chunk's key is deleted. That residual
/// is not a guarantee: text sends are unbounded, and a chunk delayed while
/// 32+ interleaved messages decrypt first is permanently undecryptable (the
/// receiver surfaces this as `MessageDecryptionFailed`). Without this cap,
/// concurrent transfers alone could push a delayed chunk beyond the
/// tolerance and permanently stall its transfer.
///
/// The bound holds for every carrier's window, and a compile-time check below
/// keeps it: a window raised past half the tolerance, divided across the
/// concurrent transfers, fails the build rather than a transfer.
pub const MAX_CONCURRENT_MEDIA_TRANSFERS_PER_PEER: usize = 2;

// Two concurrent transfers at the largest window must leave at least half the
// receiver's out-of-order tolerance free for interleaved messages.
const _: () = {
    let tolerance = offline_protocol_sealed::SENDER_RATCHET_OUT_OF_ORDER_TOLERANCE as usize;
    let windows = [
        MEDIA_WINDOW_SIZE_BLE,
        MEDIA_WINDOW_SIZE_INTERNET,
        DEFAULT_MEDIA_WINDOW_SIZE,
        MEDIA_WINDOW_SIZE_PEER_STREAM,
    ];
    let mut i = 0;
    while i < windows.len() {
        assert!(MAX_CONCURRENT_MEDIA_TRANSFERS_PER_PEER * windows[i] * 2 <= tolerance);
        i += 1;
    }
};

/// The receiver's forward window has to sit well above the number of
/// messages this engine keeps in flight to one peer.
///
/// Every resend is re-sealed under a fresh ratchet generation, and a receiver
/// that drops a resend as a duplicate of a message it already holds skips
/// that generation. A congested link can therefore open a gap of several
/// in-flight ceilings, and a receiver more than the window behind decrypts
/// nothing from that sender until the pair re-keys. The 2026-10-19 volume
/// test hit the old window of 1000 at exactly the in-flight ceiling of 1000.
/// Stated to the compiler so raising the ceiling past it fails the build.
const _: () = assert!(
    offline_protocol_mls::group::SENDER_RATCHET_MAXIMUM_FORWARD_DISTANCE as usize
        >= 4 * offline_protocol_reliability::constants::DEFAULT_MAX_PENDING_ACKS
);

/// How many of a peer's transfer slots the SDK's own document-layer traffic
/// may occupy at once.
///
/// Strictly below [`MAX_CONCURRENT_MEDIA_TRANSFERS_PER_PEER`], and that is
/// the whole point. A document-layer transfer is invisible to the
/// application on both sides, so an application whose own `send_media` fails
/// with [`crate::Error::MediaTransferLimit`] cannot see what is holding the
/// slots or wait for it to finish. Leaving one slot always reachable keeps
/// that error explainable by what the application itself is doing.
pub const MAX_CONCURRENT_INTERNAL_MEDIA_TRANSFERS_PER_PEER: usize = 1;

/// Metadata key indicating preferred transport for a message.
pub const TRANSPORT_PREFERENCE_KEY: &str = "transport_preference";

/// Transport preference value: prefer internet transport.
pub const TRANSPORT_PREFERENCE_INTERNET: &str = "internet";

/// Metadata key carrying the original content type on file-chunk messages.
pub const ORIGINAL_CONTENT_TYPE_KEY: &str = "original_content_type";

/// Maximum number of times a message may be forwarded. Prevents unbounded
/// forwarding chains from malicious or buggy clients.
pub const MAX_FORWARD_COUNT: u32 = 100;

/// Maximum messages to send in a single flush operation.
/// Prevents blocking the process loop when many messages are pending.
pub const FLUSH_BATCH_LIMIT: usize = 20;
