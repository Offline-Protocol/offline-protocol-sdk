//! Admission control and pacing for mesh forwarding.
//!
//! Forwarding is what turns a set of nearby devices into a network: a frame
//! addressed to someone out of radio range is carried by the devices in
//! between. The hazard is that the same property which gives coverage —
//! every node repeating what it hears — also multiplies traffic, and in a
//! dense room the multiplication can outrun the radio. This module is the
//! governor on that: it decides whether a frame is forwarded at all, when,
//! and how fast frames may leave.
//!
//! Four mechanisms, each covering something the others cannot:
//!
//! 1. **Suppression** ([`RelaySeenCache`]) — an id is forwarded once per resend
//!    generation ([`RESEND_META_KEY`]). Without it, copies circulate until their
//!    hop limit runs out, and every node repeats every copy.
//! 2. **Jitter with narrowing** — a forward waits a short randomized delay
//!    before going out, and every copy that arrives while it waits takes the
//!    neighbor that sent it off the fan-out, because that neighbor holds the
//!    frame. A forward whose every neighbor has handed it a copy is dropped
//!    as covered. In a dense cluster the first neighbors to fire leave the
//!    rest less to do, and it adapts on its own as the room fills up, with no
//!    threshold to tune. A copy does *not* cancel the forward outright:
//!    carriers forward by unicast to a few chosen neighbors, so a copy proves
//!    only that its sender holds the frame, never that the region is covered.
//!    Cancelling on it once stood down the only device beside the way out of
//!    a dense cluster, and the frame died there (#510).
//! 3. **Hop limits** — an arriving frame's remaining hop budget is clamped
//!    before use, so a frame that claims an implausible budget (nothing
//!    authenticates it at this layer) cannot circulate longer than one our own
//!    policy would have issued.
//! 4. **Budgets** — a hard ceiling on frames per second, in total and per
//!    neighbor. The first three assume frames are what they appear to be;
//!    budgets hold even when they are not. Whatever arrives, and however it is
//!    shaped, a node cannot be made to transmit faster than its budget: that
//!    invariant is what bounds the worst case, so the failure mode under attack
//!    or overload is added delay rather than a radio that never goes quiet.
//!
//! Ordering matters. Suppression runs before anything expensive, admission
//! before queueing (so a flood cannot grow the queue), and pacing at the moment
//! of transmission (so a forward cancelled while waiting costs no budget).
//!
//! On top of those four sits **capability bias**: how willing this particular
//! device is, right now, to spend itself on other people's traffic. A charging
//! laptop and a phone at 20% are both allowed to forward, and the mechanisms
//! above treat them identically — so the phone pays the same share as the
//! laptop. Bias tilts three of the existing dials by battery and charging
//! state, continuously: a weaker device waits longer before transmitting (so a
//! stronger neighbor holding the same frame usually transmits first, and its
//! copy takes that neighbor off the weaker device's fan-out before anything is
//! spent), forwards to fewer neighbors, and refills its send budget more
//! slowly.
//!
//! This is deliberately a *bias* and not a role. A threshold that switches
//! forwarding on and off makes the network's shape depend on a state machine,
//! and the failure mode of getting that wrong is a partition — devices that
//! could carry a frame declining to. Scaling instead means every device
//! forwards, capable ones simply forward first and more, and the worst a
//! misjudged scale costs is some redundancy. The relay *role* reported to apps
//! is derived the other way round, from what this device has actually carried
//! ([`MeshRelayGovernor::observe_activity`]), so it describes behaviour rather
//! than predicting it.

use offline_protocol_core::time::{Duration, Instant};
use offline_protocol_core::{Message, MessagePriority};
use offline_protocol_reliability::{RelaySeenCache, RelaySeenConfig};
use offline_protocol_transport::TransportType;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use super::custody::CUSTODY_META_KEY;

/// Hop budget a forwarded frame is clamped to under normal density.
pub const DEFAULT_RELAY_MAX_TTL: u8 = 8;

/// Hop budget used once the local neighborhood is dense.
///
/// With many neighbors, coverage is reached in fewer hops — the same message
/// travels further per hop — so a lower ceiling reaches the same devices for
/// less traffic.
pub const DEFAULT_RELAY_DENSE_MAX_TTL: u8 = 5;

/// Neighbor count at or above which the dense hop budget applies.
pub const DEFAULT_RELAY_DENSE_DEGREE: usize = 6;

/// Absolute ceiling on how many times a frame may be forwarded, regardless of
/// the hop budget it carries. A backstop against a frame whose hop fields have
/// been shaped to evade the clamp.
pub const RELAY_MAX_HOP_COUNT: u8 = 16;

/// Neighbors a single frame is forwarded to.
pub const DEFAULT_RELAY_FANOUT: usize = 3;

/// Shortest delay before a queued forward is transmitted.
pub const DEFAULT_RELAY_JITTER_MIN_MS: u64 = 20;

/// Longest delay before a queued forward is transmitted, at low density.
pub const DEFAULT_RELAY_JITTER_MAX_MS: u64 = 200;

/// Sustained ceiling on forwarded frames leaving this node, per second.
pub const DEFAULT_RELAY_RATE_PER_SEC: f32 = 10.0;

/// Burst allowance on top of the sustained forwarding rate.
pub const DEFAULT_RELAY_BURST: f32 = 30.0;

/// Transmissions held back from carrying other people's traffic so this device
/// can always get its own frames out.
///
/// Own traffic and forwarded traffic share one budget, because they share one
/// radio. Without a reserve they also share one queue discipline, and a device
/// forwarding at its ceiling would starve its *own* sends behind strangers'
/// — including the delivery acknowledgement for a message it just received,
/// whose absence makes a delivered message look lost. Carving the reserve out
/// of the burst rather than adding a second bucket keeps the ceiling exactly
/// where it was: this changes who may spend the last few tokens, not how many
/// there are.
///
/// It costs forwarding no throughput at saturation. Tokens refill continuously,
/// so a forward simply waits for the level to climb back above the reserve —
/// which at the sustained rate is a fraction of a second.
pub const RELAY_OWN_TRAFFIC_RESERVE: f32 = 5.0;

/// Sustained ceiling on frames accepted for forwarding from any one neighbor.
///
/// Keeps a single noisy or hostile link from consuming the whole node's
/// forwarding budget: its frames are refused at the door, leaving the budget
/// for everyone else's traffic. A link's acknowledgements also have a
/// separate allowance of half this, which its messages cannot spend.
pub const DEFAULT_RELAY_PEER_RATE_PER_SEC: f32 = 5.0;

/// Burst allowance for a single neighbor.
pub const DEFAULT_RELAY_PEER_BURST: f32 = 15.0;

/// The share of a neighbor's allowance its acknowledgements get again, of
/// their own. The busiest second of the 2026-11-10 phone chain needed three
/// receipt frames from one neighbor, against 7.5 at the defaults.
const RECEIPT_ALLOWANCE_SHARE: f32 = 0.5;

/// Maximum forwards waiting for their delay to elapse.
pub const DEFAULT_RELAY_QUEUE_CAPACITY: usize = 256;

/// Maximum neighbors tracked for per-neighbor rate limiting.
pub const MAX_RELAY_RATE_PEERS: usize = 256;

/// How long a queued forward may sit past its due time before being abandoned.
///
/// If a node is so far over budget that a frame waits this long, the frame's
/// usefulness has passed — other paths have carried it or the sender has
/// retransmitted — and holding it only displaces newer traffic.
///
/// Public because it bounds what the delay tunables may be set to: a jitter
/// window plus a bias handicap that could exceed it would turn every biased
/// forward into an abandoned one, which `ProtocolConfig::validate` refuses.
pub const RELAY_QUEUE_MAX_OVERDUE: Duration = Duration::from_secs(5);

/// The metadata key a sender stamps on a resend it hands to the mesh: its
/// generation, from 1, which goes up by one when a resend reaches a neighbor at
/// least an acknowledgement timeout after the last generation did.
/// Engine-written and unsigned, like the hop fields.
///
/// Every device that carried the first copy suppresses its id for the
/// retention window, so a resend under the same id stopped at the first
/// forwarder: the one beside the sender carries a resend from the sender
/// itself ([`MeshRelayGovernor::admit`]), but the copy it hands on has a spent
/// hop, and to the next forwarder that is an echo. A frame lost past the first
/// forwarder could not be recovered by retrying for ten minutes, and nor could
/// a lost acknowledgement, since the recipient answers only a copy that
/// reaches it. Suppression is therefore per resend: an id under a generation
/// it has not handled is taken on afresh, through the full admission, and
/// copies of that generation are suppressed as before.
///
/// Nothing authenticates the stamp. On a frame of an attacker's own it buys what
/// a fresh id already buys: one more flood, from the same per-neighbor and
/// per-device budgets. On a captured real frame it buys more, since the frame
/// reaches a recipient that answers it, and that is bounded by
/// [`RESEND_MAX_GENERATION`] per id per retention window (threat model R33).
pub use offline_protocol_sealed::RESEND_META_KEY;

/// The highest resend generation. A sender counts no higher and a forwarder
/// reads anything higher as this, so within the retention window a message
/// floods the mesh at most this many times more than its first copy.
///
/// A recipient that is gone answers no flood, and each one crosses every
/// device in reach. Without a limit, each step of the retry ladder past the
/// first timeout was a full flood: in a simulated crowd of forty phones, 60
/// transmissions rather than 16, for a message nobody could receive. A resend
/// past the limit is a copy again, carried by the device beside the sender and
/// suppressed beyond it until forwarders forget the generation, so it floods at
/// most once per retention window, as an unstamped id would. On the default
/// ladder and timeout the generations are reached at 15, 31 and 63 seconds.
pub const RESEND_MAX_GENERATION: u64 = 3;

/// What suppression is keyed on: the id, and the resend generation when the
/// frame carries a well-formed one. A malformed stamp is ignored rather than
/// trusted, so it cannot grow the cache's keys, and a generation past
/// [`RESEND_MAX_GENERATION`] is that generation, so no stamp buys more floods
/// than a sender would make.
pub(crate) fn relay_key(message: &Message) -> String {
    let id = message.id.as_str();
    let generation = message
        .metadata
        .get(RESEND_META_KEY)
        .and_then(|generation| generation.parse::<u64>().ok())
        .unwrap_or(0)
        .min(RESEND_MAX_GENERATION);
    match generation {
        0 => id,
        generation => format!("{id}~{generation}"),
    }
}

/// Smallest share of the full forwarding effort a device is scaled down to by
/// capability bias.
///
/// A floor rather than zero, because bias must never become an off switch:
/// a device at 1% battery that is still allowed to forward at all (the
/// [`RelayConfig::min_battery_for_relay`] gate is what decides that, not this)
/// keeps a usable share, so a network of uniformly low devices still carries
/// traffic instead of quietly ceasing to be a network.
///
/// [`RelayConfig::min_battery_for_relay`]: offline_protocol_router::RelayConfig::min_battery_for_relay
pub const DEFAULT_RELAY_BIAS_MIN_SCALE: f32 = 0.25;

/// Longest extra delay capability bias adds before a weaker device transmits.
///
/// This is the whole mechanism by which a stronger neighbor gets to carry a
/// frame first: the weaker device's delay window opens later, so in the common
/// case it is still holding the frame when neighbors' copies arrive, each one
/// narrows its fan-out, and once every neighbor holds a copy it transmits
/// nothing at all.
///
/// A fixed ceiling rather than a multiple of the jitter span, and that matters:
/// the span already widens with density, and compounding the two would push a
/// weak device in a crowded room past [`RELAY_QUEUE_MAX_OVERDUE`], where its
/// forwards are abandoned rather than merely late. Bias must cost redundancy,
/// never delivery.
pub const DEFAULT_RELAY_BIAS_MAX_HANDICAP_MS: u64 = 400;

/// How long a stretch of forwarding activity is measured over.
pub const DEFAULT_RELAY_ACTIVITY_WINDOW_SECS: u64 = 60;

/// Frames carried for other people within one window at or above which this
/// device reads as an active relay.
pub const DEFAULT_RELAY_ACTIVITY_MIN_FORWARDS: u64 = 3;

/// Consecutive quiet windows before an active relay reads as inactive again.
///
/// Asymmetric with promotion on purpose: becoming a relay takes one busy
/// window, ceasing to be one takes several quiet ones. A relay in a mesh that
/// simply has nothing to say for a minute has not stopped being a relay, and
/// reporting that it has would produce churn no app can act on.
pub const DEFAULT_RELAY_ACTIVITY_IDLE_WINDOWS: u32 = 2;

/// Tunables for mesh forwarding.
#[derive(Debug, Clone)]
pub struct MeshRelayConfig {
    /// Hop budget a forwarded frame is clamped to.
    pub max_ttl: u8,
    /// Hop budget applied once the neighborhood is dense.
    pub dense_max_ttl: u8,
    /// Neighbor count at which the dense budget applies.
    pub dense_degree: usize,
    /// Neighbors a frame is forwarded to. A device's own frame goes to one more
    /// (`MeshRelayGovernor::select_origination_targets`).
    pub fanout: usize,
    /// Shortest pre-transmit delay.
    pub jitter_min: Duration,
    /// Longest pre-transmit delay at low density.
    pub jitter_max: Duration,
    /// Sustained forwarding rate, frames per second.
    pub rate_per_sec: f32,
    /// Burst allowance above the sustained rate.
    pub burst: f32,
    /// Sustained per-neighbor acceptance rate. A neighbor's delivery receipts
    /// also have a separate allowance of half this.
    pub peer_rate_per_sec: f32,
    /// Per-neighbor burst allowance. A neighbor's delivery receipts also have
    /// a separate allowance of half this.
    pub peer_burst: f32,
    /// Maximum forwards awaiting transmission.
    pub queue_capacity: usize,
    /// Suppression cache sizing.
    pub seen: RelaySeenConfig,
    /// Smallest share of the full forwarding effort capability bias scales a
    /// device down to. `1.0` disables bias: every device forwards as eagerly
    /// as every other, whatever its battery.
    pub bias_min_scale: f32,
    /// Longest extra pre-transmit delay bias adds to a weaker device.
    pub bias_max_handicap: Duration,
    /// How long a stretch of forwarding activity is measured over.
    pub activity_window: Duration,
    /// Frames carried within one window at or above which this device reads as
    /// an active relay.
    pub activity_min_forwards: u64,
    /// Consecutive quiet windows before an active relay reads as inactive.
    pub activity_idle_windows: u32,
}

impl Default for MeshRelayConfig {
    fn default() -> Self {
        Self {
            max_ttl: DEFAULT_RELAY_MAX_TTL,
            dense_max_ttl: DEFAULT_RELAY_DENSE_MAX_TTL,
            dense_degree: DEFAULT_RELAY_DENSE_DEGREE,
            fanout: DEFAULT_RELAY_FANOUT,
            jitter_min: Duration::from_millis(DEFAULT_RELAY_JITTER_MIN_MS),
            jitter_max: Duration::from_millis(DEFAULT_RELAY_JITTER_MAX_MS),
            rate_per_sec: DEFAULT_RELAY_RATE_PER_SEC,
            burst: DEFAULT_RELAY_BURST,
            peer_rate_per_sec: DEFAULT_RELAY_PEER_RATE_PER_SEC,
            peer_burst: DEFAULT_RELAY_PEER_BURST,
            queue_capacity: DEFAULT_RELAY_QUEUE_CAPACITY,
            seen: RelaySeenConfig::default(),
            bias_min_scale: DEFAULT_RELAY_BIAS_MIN_SCALE,
            bias_max_handicap: Duration::from_millis(DEFAULT_RELAY_BIAS_MAX_HANDICAP_MS),
            activity_window: Duration::from_secs(DEFAULT_RELAY_ACTIVITY_WINDOW_SECS),
            activity_min_forwards: DEFAULT_RELAY_ACTIVITY_MIN_FORWARDS,
            activity_idle_windows: DEFAULT_RELAY_ACTIVITY_IDLE_WINDOWS,
        }
    }
}

/// This device's own condition, as far as forwarding is concerned.
///
/// Pushed in from the engine each tick rather than read here, because the
/// battery reading belongs to the host and reaches the SDK through
/// `set_battery_state` — the governor holds no transports and asks nothing.
#[derive(Debug, Clone, Copy, Default)]
struct RelayConditions {
    /// Host-reported battery percentage, or `None` while nothing has reported
    /// one.
    battery: Option<u8>,
    /// Whether the device is plugged in.
    is_charging: bool,
    /// Whether the configuration asks this device to relay eagerly
    /// (`RelayPriority::Always`).
    eager: bool,
    /// The soft battery floor forwarding is gated on, which is also where the
    /// bias ramp starts.
    soft_floor: u8,
}

/// A change in whether this device is carrying traffic for other people.
///
/// Returned by [`MeshRelayGovernor::observe_activity`] only at the tick the
/// answer changes, so a caller can announce it exactly once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayActivity {
    /// This device started carrying third-party traffic.
    Began {
        /// Frames carried in the window that triggered this.
        forwarded: u64,
    },
    /// This device stopped carrying third-party traffic.
    Ceased,
}

/// Why a frame was not queued for forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayRejection {
    /// Already handled; this is another copy of a frame we have dealt with.
    AlreadySeen,
    /// Another copy arrived while this one was waiting. The pending forward
    /// stays, minus the neighbor that sent the copy, which now holds it.
    NarrowedByDuplicate,
    /// The frame has no hop budget left.
    HopLimitReached,
    /// The neighbor that sent it is over its acceptance rate.
    PeerRateLimited,
    /// No room in the pending queue.
    QueueFull,
}

/// The outcome of offering an inbound frame to the governor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayAdmission {
    /// Queued; it will be transmitted once its delay elapses.
    Queued,
    /// Not queued.
    Rejected(RelayRejection),
}

/// A forward waiting for its delay to elapse.
#[derive(Debug, Clone)]
pub struct PendingRelay {
    /// The frame to forward, with hop fields already adjusted.
    pub message: Message,
    /// The neighbor it arrived from, which must not receive it back.
    pub arrival_peer: Option<String>,
    /// Neighbors that handed us a further copy while this forward waited.
    /// Each holds the frame, so the flush leaves them out of the fan-out,
    /// and a forward with no neighbor left outside this set is dropped as
    /// covered. Kept apart from [`Self::arrival_peer`], which custody reads
    /// as the link the frame first came in on.
    pub heard_from: Vec<String>,
    /// The neighbors a fan-out cut short by the send budget still owes the
    /// frame. Empty until a fan-out has reached some of its neighbors and not
    /// the rest. The rest go out as the budget refills, to these neighbors
    /// alone rather than a fresh selection, so a cut-short fan-out is
    /// finished, never widened. Counting the frame forwarded at the cut left
    /// it with whichever neighbor came first, chosen by a hash rather than by
    /// where the recipient is, and its id suppressed for the whole retention
    /// window. In a crowd that is how a receipt went one way, the wrong one,
    /// and never arrived. Bounded like any queued forward: by the overdue
    /// cut-off, measured from the original due time.
    pub owed: Vec<String>,
    /// When it becomes eligible to transmit.
    pub due_at: Instant,
    /// The class token the frame carried as a deposit request on arrival
    /// (`docs/spec/custody.md`). Kept here because the forwarded copy has
    /// the key stripped, and the drop point needs it to judge the frame for
    /// custody. `None` on a frame that asked for nothing.
    pub custody_request: Option<String>,
    /// For a held frame being redelivered: the one neighbor it is
    /// transmitted to, never through target selection. `None` on an
    /// ordinary forward. A forward carrying this is a *marked* forward: the
    /// drop point returns it to the custody store instead of judging it, and
    /// neither the overdue cut-off nor a refused requeue touches the
    /// suppression cache for it, because the held intake never recorded its
    /// id there.
    pub custody_target: Option<String>,
}

impl PendingRelay {
    /// Whether this forward has already reached a neighbor and waits only to
    /// finish its fan-out. Every path that drops a queued forward has to ask:
    /// the rest assumes a queued frame has never transmitted.
    fn is_part_sent(&self) -> bool {
        !self.owed.is_empty()
    }
}

/// Running totals, for telemetry and for tests that assert a flood stayed
/// bounded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeshRelayCounters {
    /// Frames queued for forwarding.
    pub queued: u64,
    /// Times a frame was put on a link, counting each link separately.
    ///
    /// This is the airtime meter — what the send budget actually bounds — so it
    /// counts this device handing over its *own* messages too. For "how much
    /// have I carried for other people", see [`Self::forwarded`].
    pub transmissions: u64,
    /// Third-party frames that crossed at least one link on someone's behalf.
    ///
    /// Counted once per frame carried, not once per link, and never for this
    /// device's own traffic.
    pub forwarded: u64,
    /// Frames put back on the queue because they reached no neighbor at all —
    /// the budget ran out, the links chosen for them went away, or there was
    /// no usable link to choose. Also those whose fan-out the budget cut short,
    /// which still owe the rest of it.
    pub requeued: u64,
    /// Queued forwards displaced to make room for a higher-priority frame.
    pub queue_evicted: u64,
    /// Arrivals suppressed as already handled.
    pub duplicates_suppressed: u64,
    /// Pending forwards dropped because every neighbor they could go to had
    /// already handed this device a copy.
    pub cancelled_by_duplicate: u64,
    /// Frames refused because their sender was over its rate.
    pub peer_rate_limited: u64,
    /// Frames refused because the pending queue was full.
    pub queue_full: u64,
    /// Frames dropped for having no hop budget left.
    pub hop_limit_reached: u64,
    /// Transmissions deferred because the node was at its forwarding rate.
    pub rate_deferred: u64,
    /// Queued forwards abandoned after waiting too long past their due time.
    pub abandoned_overdue: u64,
    /// Hop budgets reduced because the frame claimed more than policy allows.
    pub ttl_clamped: u64,
}

/// What this device has carried for other people.
///
/// A snapshot, safe to poll. Every field is cumulative since start-up except
/// [`Self::awaiting_transmission`], which is a gauge: it is the queue depth
/// right now, and it goes down as well as up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeshRelayStats {
    /// Frames carried onward on someone else's behalf, counted once each.
    pub forwarded: u64,
    /// Times this device put a frame on a link, counting each link separately
    /// and including hand-offs of its own messages.
    ///
    /// This is what the per-second forwarding budget bounds, so it is the
    /// number to compare against that ceiling — [`Self::forwarded`] is the
    /// contribution figure to show a user.
    pub transmissions: u64,
    /// Frames accepted for forwarding.
    pub queued: u64,
    /// Frames waiting to go out right now.
    pub awaiting_transmission: usize,
    /// Arrivals ignored because the frame had already been handled.
    pub duplicates_suppressed: u64,
    /// Forwards dropped because every neighbor they could go to had already
    /// handed this device the same frame, the saving that keeps a crowded
    /// room from repeating itself.
    pub covered_by_a_neighbor: u64,
    /// Frames refused because the neighbor sending them was over its share.
    pub peer_rate_limited: u64,
    /// Frames refused admission, or refused room on their way back to the
    /// queue, because the pending queue was full.
    ///
    /// This is a real loss: the frame reached nobody, and only a copy behind
    /// it or the sender's own retransmission will carry it now. A rising value
    /// means forwards are arriving faster than this device can transmit them,
    /// so the queue is the thing to raise, or the rate ceiling that is filling
    /// it — see [`Self::rate_deferred`].
    pub refused_queue_full: u64,
    /// Transmissions held back because this device was at its forwarding rate.
    ///
    /// A frame counted here is delayed, not dropped: it goes back on the queue
    /// and is tried again on the next tick, until it is either sent or has
    /// waited so long past its turn that carrying it no longer helps.
    pub rate_deferred: u64,
    /// Queued forwards given up on after waiting too long past their due time.
    ///
    /// The other end of [`Self::rate_deferred`]: this is where a frame that
    /// kept being delayed finally stops being carried. Deferral is free to
    /// look healthy while this climbs, so it is the pair that says whether
    /// back-pressure is costing anything.
    pub abandoned_overdue: u64,
    /// Frames that had travelled as far as they were allowed to.
    pub hop_limit_reached: u64,
    /// Frames whose claimed reach was cut down to local policy.
    pub reach_clamped: u64,
    /// Ids forgotten for lack of room rather than age.
    ///
    /// Expected to stay at zero. A non-zero value means this device is seeing
    /// more traffic than it can remember having handled, and a frame it forgets
    /// can be forwarded a second time.
    pub dropped_for_capacity: u64,
}

/// What one neighbor may hand this device: its acknowledgements (frames
/// carrying `ack_for`) have an allowance its messages cannot spend, and spend
/// the messages' allowance once their own is gone, so an acknowledgement is
/// never refused where it would have been admitted with the two sharing one.
/// Sharing one, a sender's own messages and resends spent the link's share and
/// the next hop refused the receipt frame behind them; each receipt it carried
/// waited for the sender's retry (15 s on the 2026-11-10 phone chain).
///
/// The marker cannot be authenticated here, so a neighbor that marks frames
/// gains [`RECEIPT_ALLOWANCE_SHARE`] of an allowance more admissions, and the
/// share is kept below a whole one for that reason. That is all it gains: a
/// marked frame is consumed as an acknowledgement at its recipient, and the
/// device's forwarding budget still caps what goes on the air.
#[derive(Debug, Clone)]
struct PeerAllowance {
    frames: TokenBucket,
    receipts: TokenBucket,
}

/// A refilling allowance, in frames.
#[derive(Debug, Clone)]
struct TokenBucket {
    tokens: f32,
    capacity: f32,
    refill_per_sec: f32,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: f32, refill_per_sec: f32, now: Instant) -> Self {
        Self {
            tokens: capacity.max(0.0),
            capacity: capacity.max(0.0),
            refill_per_sec: refill_per_sec.max(0.0),
            last_refill: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f32();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = now;
        }
    }

    /// Re-sizes the allowance in place, keeping what has been spent spent.
    ///
    /// Refills against the *old* rate first, so the time already elapsed is
    /// credited at the terms that applied to it, then clamps the level to the
    /// new capacity. Clamping is what makes this safe to call every tick: a
    /// device whose bias improves gets a larger bucket to refill into, and one
    /// whose bias worsens gets a smaller one immediately, but neither is handed
    /// tokens it did not earn — otherwise a value oscillating around a
    /// threshold would mint a fresh burst on every crossing.
    fn resize(&mut self, capacity: f32, refill_per_sec: f32, now: Instant) {
        self.refill(now);
        self.capacity = capacity.max(0.0);
        self.refill_per_sec = refill_per_sec.max(0.0);
        self.tokens = self.tokens.min(self.capacity);
    }

    /// Spends a token, but only while more than `floor` would remain
    /// untouched. A `floor` of zero spends down to empty.
    fn try_take_above(&mut self, floor: f32, now: Instant) -> bool {
        self.refill(now);
        if self.tokens >= 1.0 + floor {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Whether a token could be spent right now leaving `floor` untouched,
    /// without spending it.
    ///
    /// For a caller that must satisfy two meters at once and may spend neither
    /// unless both allow it.
    fn has_above(&mut self, floor: f32, now: Instant) -> bool {
        self.refill(now);
        self.tokens >= 1.0 + floor
    }

    /// Spends a token already confirmed available by [`Self::has_above`].
    fn spend(&mut self) {
        self.tokens = (self.tokens - 1.0).max(0.0);
    }
}

/// Decides what gets forwarded, when, and how fast.
///
/// Holds no transports and sends nothing itself: it answers questions and hands
/// back due work, so its behavior is testable without a radio and its policy
/// stays in one place rather than spread through the receive path.
#[derive(Debug)]
pub struct MeshRelayGovernor {
    config: MeshRelayConfig,
    seen: RelaySeenCache,
    /// Forwards awaiting their delay, in the order they were queued.
    pending: Vec<PendingRelay>,
    /// This device's whole airtime ceiling — every frame it transmits, its own
    /// included. Never scaled by capability bias: it is what the device is
    /// allowed to say, and bias is about how much of that it spends on other
    /// people.
    send_budget: TokenBucket,
    /// The share of [`Self::send_budget`] capability bias leaves for forwarding.
    ///
    /// A second meter rather than a smaller shared bucket, and the distinction
    /// is the whole point: scaling the shared bucket would throttle this
    /// device's *own* messages and acknowledgements in step with its battery,
    /// which is delivery rather than redundancy. Forwarding must satisfy both
    /// meters; own traffic answers only to the shared one. At full capability
    /// this one matches the shared bucket and never binds first, so a capable
    /// device behaves exactly as it did before bias existed.
    forward_budget: TokenBucket,
    /// Tokens of [`Self::send_budget`] that only this device's own frames may
    /// spend. Clamped to half the burst so a small configured burst cannot
    /// reserve the whole bucket and stop forwarding outright.
    own_reserve: f32,
    peer_budgets: HashMap<String, PeerAllowance>,
    counters: MeshRelayCounters,
    /// Seeds the per-frame delay so two nodes holding the same frame pick
    /// different delays.
    local_id: String,
    /// This device's condition, as last reported by the host.
    conditions: RelayConditions,
    /// Whether this device currently reads as carrying traffic for others.
    active_relay: bool,
    /// Start of the activity window in progress.
    window_started_at: Instant,
    /// Frames carried for other people within the window in progress.
    window_forwards: u64,
    /// Consecutive completed windows in which nothing was carried.
    idle_windows: u32,
}

impl MeshRelayGovernor {
    /// Creates a governor with explicit tunables.
    pub fn with_config(local_id: impl Into<String>, config: MeshRelayConfig) -> Self {
        let now = Instant::now();
        let seen = RelaySeenCache::with_config(config.seen.clone());
        Self {
            send_budget: TokenBucket::new(config.burst, config.rate_per_sec, now),
            forward_budget: TokenBucket::new(config.burst, config.rate_per_sec, now),
            own_reserve: RELAY_OWN_TRAFFIC_RESERVE.min(config.burst.max(0.0) / 2.0),
            seen,
            pending: Vec::new(),
            peer_budgets: HashMap::new(),
            counters: MeshRelayCounters::default(),
            local_id: local_id.into(),
            conditions: RelayConditions::default(),
            active_relay: false,
            window_started_at: now,
            window_forwards: 0,
            idle_windows: 0,
            config,
        }
    }

    /// Re-points the governor at this device's real identity once it is known.
    ///
    /// The governor is built before `initialize_mls` derives the address, so it
    /// starts out seeded with the profile. Both uses are hashes — fan-out
    /// spread and send jitter — so the change is only a reseed: it shifts which
    /// frames this node prefers, never whether a frame is relayed.
    pub fn set_local_id(&mut self, local_id: impl Into<String>) {
        self.local_id = local_id.into();
    }

    /// The tunables actually in force.
    ///
    /// This is the governor's own snapshot, taken at construction, and it is
    /// what every forwarding decision reads. Reporting it rather than
    /// `ProtocolConfig::mesh_relay` keeps the answer honest: the two agree
    /// today only because nothing can update the section after construction,
    /// and a reader that trusted the config copy would start lying the moment
    /// that changed.
    pub fn config(&self) -> &MeshRelayConfig {
        &self.config
    }

    /// Reports this device's condition, which scales how eagerly it forwards.
    ///
    /// Called from the process tick with the host's battery feed. Everything it
    /// changes is continuous — delay, fan-out, refill rate — so there is no
    /// value of any argument that stops this device forwarding. Whether it may
    /// forward at all is the caller's gate (`RelayConfig::allow_relay` and the
    /// battery floor), deliberately kept out of here so the two decisions
    /// cannot half-apply.
    ///
    /// `battery` of `None` means the host has reported nothing, which is
    /// treated as fully capable for the same reason the forwarding gate treats
    /// it as willing: most platforms report a level, and penalising the ones
    /// that do not would quietly thin the network on those devices.
    ///
    /// Applied to the forwarding budget immediately rather than on next use, so
    /// a device that has just been unplugged stops refilling at the plugged-in
    /// rate this tick.
    ///
    /// Only the *forwarding* share is scaled. This device's own airtime ceiling
    /// is left alone, so its messages and acknowledgements go out at the same
    /// rate on a dying phone as on a charging laptop — bias decides how much of
    /// the room's traffic it carries, never how well it can speak for itself.
    pub fn set_conditions(
        &mut self,
        battery: Option<u8>,
        is_charging: bool,
        eager: bool,
        soft_floor: u8,
    ) {
        self.conditions = RelayConditions {
            battery,
            is_charging,
            eager,
            soft_floor,
        };
        let scale = self.bias_scale();
        self.forward_budget.resize(
            self.config.burst * scale,
            self.config.rate_per_sec * scale,
            Instant::now(),
        );
    }

    /// How much of the full forwarding effort this device is currently willing
    /// to spend, in `[bias_min_scale, 1.0]`.
    ///
    /// Fully capable when charging, when configured to relay eagerly, or when
    /// no battery reading exists. Otherwise it ramps linearly from the soft
    /// floor — the level at which forwarding would stop altogether — up to a
    /// full battery, so the scale is a measure of headroom above the floor
    /// rather than of the raw percentage.
    fn bias_scale(&self) -> f32 {
        let min_scale = self.config.bias_min_scale.clamp(0.0, 1.0);
        if self.conditions.is_charging || self.conditions.eager {
            return 1.0;
        }
        let Some(level) = self.conditions.battery else {
            return 1.0;
        };
        let floor = self.conditions.soft_floor.min(100);
        if level >= 100 {
            return 1.0;
        }
        if level <= floor {
            return min_scale;
        }
        let headroom = (level - floor) as f32 / (100 - floor).max(1) as f32;
        min_scale + headroom * (1.0 - min_scale)
    }

    /// Whether this device currently reads as carrying traffic for other
    /// people.
    ///
    /// Derived from what it has actually forwarded, not from what its battery
    /// and neighbor count suggest it could — see [`Self::observe_activity`].
    pub fn is_active_relay(&self) -> bool {
        self.active_relay
    }

    /// Rolls the activity window and reports a change in relay activity.
    ///
    /// Answers "is this device carrying other people's traffic" from the only
    /// evidence that cannot be wrong about it: whether it has. A device becomes
    /// a relay by having carried [`MeshRelayConfig::activity_min_forwards`]
    /// frames within one window, and stops being one after
    /// [`MeshRelayConfig::activity_idle_windows`] consecutive windows carrying
    /// none.
    ///
    /// Returns `Some` only at the tick the answer changes, so the caller emits
    /// one event per transition. Cheap enough for every tick: it does nothing
    /// at all until a window has elapsed.
    pub fn observe_activity(&mut self, now: Instant) -> Option<RelayActivity> {
        if now.saturating_duration_since(self.window_started_at) < self.config.activity_window {
            return None;
        }

        let forwarded = std::mem::take(&mut self.window_forwards);
        self.window_started_at = now;

        if forwarded >= self.config.activity_min_forwards.max(1) {
            self.idle_windows = 0;
            if !self.active_relay {
                self.active_relay = true;
                return Some(RelayActivity::Began { forwarded });
            }
            return None;
        }

        if !self.active_relay {
            return None;
        }

        self.idle_windows = self.idle_windows.saturating_add(1);
        if self.idle_windows >= self.config.activity_idle_windows.max(1) {
            self.active_relay = false;
            return Some(RelayActivity::Ceased);
        }
        None
    }

    /// Drops the relay standing immediately, reporting whether it was held.
    ///
    /// For the caller's own gates closing — relaying switched off in
    /// configuration, or the battery falling through the forwarding floor.
    /// Those stop forwarding outright, so waiting out the idle windows would
    /// leave this device reported as a relay for a minute after it had stopped
    /// being one; the activity window is a measure of quiet, not of refusal.
    pub fn force_inactive(&mut self) -> bool {
        self.window_forwards = 0;
        self.idle_windows = 0;
        std::mem::replace(&mut self.active_relay, false)
    }

    /// Running totals.
    pub fn counters(&self) -> &MeshRelayCounters {
        &self.counters
    }

    /// Forwards awaiting transmission.
    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    /// Ids dropped from the suppression cache for capacity rather than age.
    /// Expected to stay zero; see [`RelaySeenCache::capacity_evictions`].
    pub fn seen_capacity_evictions(&self) -> u64 {
        self.seen.capacity_evictions()
    }

    /// Offers an inbound third-party frame for forwarding.
    ///
    /// Runs the full admission sequence and, when the frame is accepted,
    /// queues an adjusted copy for later transmission. `degree` is the current
    /// neighbor count, which sets both the hop budget and the delay spread.
    pub fn admit(
        &mut self,
        message: &Message,
        arrival_peer: Option<&str>,
        degree: usize,
    ) -> RelayAdmission {
        let now = Instant::now();
        let message_id = message.id.as_str();
        let key = relay_key(message);

        // The origin re-sending its own frame is a sender that heard no
        // acknowledgement, not a copy echoing round the neighbourhood, and
        // suppressing it for the retention window is the black hole the
        // custody chapter forbids a custodian: the recipient never sees the
        // re-send, so never re-acknowledges the copy it already holds, and the
        // sender retries into this device until the window ends. It skips the
        // suppression check and takes the full admission below (the
        // neighbour's rate, the hop budget, the queue), so it is paced by the
        // origin's own retry ladder and by nothing it can raise.
        //
        // The cache entry is left alone until the re-send is accepted. Forgetting
        // it here, before those checks, meant a re-send refused for rate or
        // queue space left the id open, and the next forwarder's echo of it
        // (hop spent, never an origin re-send) was carried a second time.
        let suppressed = self.seen.contains(&key);
        let origin_resend = suppressed && self.is_origin_resend(message, arrival_peer);

        // Has this id been dealt with? Checked without recording, because a
        // frame that is about to be *refused* must not be remembered as
        // handled: another copy of it arriving over a healthy link a moment
        // later is the alternate path that should still carry it. Recording on
        // rejection would leave the id suppressed for the whole retention
        // window, so a single link running hot — or one frame with its hop
        // budget rewritten to nothing, which nothing here can authenticate —
        // would blank every path through this device.
        if suppressed && !origin_resend {
            self.counters.duplicates_suppressed =
                self.counters.duplicates_suppressed.saturating_add(1);

            // Our own copy is still waiting, so a neighbor has transmitted
            // this frame already. It tells us one thing for certain: the
            // neighbor that handed it to us holds it. So that neighbor comes
            // off our fan-out, and nothing else changes.
            //
            // It does not tell us that the region is covered. Every carrier
            // here forwards by unicast to a few chosen neighbors, not by
            // broadcast, so a neighbor's transmission reached only the links
            // it picked. Cancelling on a duplicate assumed otherwise, and in a
            // cluster where everyone hears everyone it could stand down the
            // one device adjacent to the only way out, after two copies
            // reached it from neighbors that never picked that way. The frame
            // then died inside the cluster with its id suppressed on every
            // member, so the sender's retries could not rescue it (#510). A
            // forward is dropped only once every neighbor is known to hold
            // the frame, which the flush decides against the live neighbor
            // set.
            if let Some(pending) = self
                .pending
                .iter_mut()
                .find(|p| p.message.id.as_str() == message_id && relay_key(&p.message) == key)
            {
                if let Some(peer) = arrival_peer {
                    if pending.arrival_peer.as_deref() != Some(peer)
                        && !pending.heard_from.iter().any(|p| p == peer)
                    {
                        pending.heard_from.push(peer.to_string());
                    }
                }
                return RelayAdmission::Rejected(RelayRejection::NarrowedByDuplicate);
            }

            return RelayAdmission::Rejected(RelayRejection::AlreadySeen);
        }

        // Per-neighbor admission, before the frame can occupy queue space.
        //
        // A frame whose arrival link the carrier did not identify skips this
        // step: there is no link to charge it to, and inventing a shared bucket
        // for "unknown" would let one such carrier throttle every other. Those
        // frames are still bounded by the queue capacity and the per-second
        // send budget below, which is what makes skipping it acceptable — the
        // per-neighbor limit shapes *fairness between links*, and a frame with
        // no known link has no share to exceed.
        if let Some(peer) = arrival_peer {
            if !self.take_peer_token(peer, message, now) {
                self.counters.peer_rate_limited = self.counters.peer_rate_limited.saturating_add(1);
                return RelayAdmission::Rejected(RelayRejection::PeerRateLimited);
            }
        }

        // The deposit request, read before the hop rewrite strips it from the
        // copy that travels on. Only the drop point acts on it.
        let custody_request = message.metadata.get(CUSTODY_META_KEY).cloned();

        // Hop accounting. The arriving budget is clamped to what our own policy
        // would have issued before it is spent, so an inflated claim buys at
        // most this one hop.
        let Some(forwarded) = self.prepare_hop(message, degree) else {
            self.counters.hop_limit_reached = self.counters.hop_limit_reached.saturating_add(1);
            return RelayAdmission::Rejected(RelayRejection::HopLimitReached);
        };

        if self.pending.len() >= self.config.queue_capacity && !self.evict_for(&forwarded, now) {
            self.counters.queue_full = self.counters.queue_full.saturating_add(1);
            return RelayAdmission::Rejected(RelayRejection::QueueFull);
        }

        // Accepted: now it is genuinely handled, and further copies can be
        // suppressed. Recording here rather than at the top also means the
        // cache fills at the rate frames are *taken on*, which the per-neighbor
        // and per-device limits bound — not at the rate they arrive, which
        // nothing bounds. An accepted origin re-send is recorded afresh, so the
        // window runs from the copy this device is about to transmit.
        if origin_resend {
            self.seen.forget(&key);
        }
        self.seen.observe(&key);

        let due_at = now + self.jitter_for(&message_id, degree);
        self.pending.push(PendingRelay {
            message: forwarded,
            arrival_peer: arrival_peer.map(str::to_string),
            heard_from: Vec::new(),
            owed: Vec::new(),
            due_at,
            custody_request,
            custody_target: None,
        });
        self.counters.queued = self.counters.queued.saturating_add(1);

        RelayAdmission::Queued
    }

    /// Queues a held frame for redelivery toward one neighbor: the dedicated
    /// intake custody uses instead of [`Self::admit`]
    /// (`docs/spec/custody.md`, "Redelivery").
    ///
    /// The ordinary intake would refuse or mangle a held frame in three
    /// ways, and this one skips exactly those: it does not consult the
    /// suppression cache, which would refuse a second re-origination toward
    /// another neighbor within the cache's window; it does not spend a hop,
    /// because the custodian is the same forwarder it was when the frame
    /// arrived and the frame goes out with the hop fields it was stored
    /// with; and it does not charge the arrival peer's rate hours after that
    /// peer sent anything. It still takes the queue capacity (evicting a
    /// lower-priority forward as `admit` would) and the per-neighbor rate
    /// toward the target, and the send budget is checked at release like
    /// every other forward. A held acknowledgement spends the target's
    /// receipts allowance first and then its ordinary one, as it would
    /// arriving from that neighbor.
    ///
    /// Nothing is recorded in the suppression cache, so a refusal here and
    /// an abandonment later both leave the cache exactly as they found it.
    /// Refusals are not counted: the frame is still held, and the caller
    /// tries again when the neighbor next appears.
    pub fn admit_held(
        &mut self,
        message: Message,
        target: &str,
        now: Instant,
    ) -> Result<(), RelayRejection> {
        if !self.take_peer_token(target, &message, now) {
            return Err(RelayRejection::PeerRateLimited);
        }
        if self.pending.len() >= self.config.queue_capacity && !self.evict_for(&message, now) {
            return Err(RelayRejection::QueueFull);
        }
        self.pending.push(PendingRelay {
            message,
            arrival_peer: None,
            heard_from: Vec::new(),
            owed: Vec::new(),
            due_at: now,
            custody_request: None,
            custody_target: Some(target.to_string()),
        });
        Ok(())
    }

    /// Returns the forwards whose delay has elapsed, removing them from the
    /// queue.
    ///
    /// Frames whose delay has not elapsed stay queued, as do frames the device
    /// has no budget left to transmit. A frame that has waited far past its
    /// turn is abandoned instead: by then other paths have carried it or the
    /// sender has retransmitted, and holding it only displaces newer traffic.
    ///
    /// Budget is *checked* here and *spent* in [`Self::take_send_token`], once
    /// per link a frame actually crosses. Spending it here instead would
    /// undercount by the fan-out — one release from this queue can put the
    /// frame on several links — and the whole point of the ceiling is that it
    /// bounds what reaches the radio.
    ///
    /// The check is therefore not a reservation, and cannot be: a released
    /// frame may still find the budget gone by the time it reaches the radio,
    /// because the frames released alongside it spend from the same bucket. A
    /// caller that gets nothing onto a link for that reason must hand the frame
    /// back with [`Self::requeue`] rather than drop it — the id is already
    /// recorded as handled here, so dropping it would lose this copy *and*
    /// refuse the copies and retransmissions that follow.
    #[cfg(test)]
    pub fn take_due(&mut self, now: Instant) -> Vec<PendingRelay> {
        self.release_due(now).0
    }

    /// [`Self::take_due`], also handing back the forwards it abandoned.
    ///
    /// The second list is the drop point (`docs/spec/custody.md`, "What a
    /// custodian does on arrival"). An ordinary forward in it waited past
    /// [`RELAY_QUEUE_MAX_OVERDUE`] without reaching a link, its id has
    /// already been released from the suppression cache here, and custody
    /// may take it on. A marked held forward (`custody_target` set) in it is
    /// returned to the custody store by the caller; this never touches the
    /// suppression cache for one, because the held intake never recorded its
    /// id there, and releasing it would at best be a no-op and at worst
    /// release an entry the depositor's own retransmission legitimately holds.
    pub fn release_due(&mut self, now: Instant) -> (Vec<PendingRelay>, Vec<PendingRelay>) {
        self.seen.expire(now);

        let mut due = Vec::new();
        let mut abandoned = Vec::new();
        let mut keep: Vec<PendingRelay> = Vec::with_capacity(self.pending.len());

        for relay in std::mem::take(&mut self.pending) {
            if relay.due_at > now {
                keep.push(relay);
                continue;
            }

            if now.saturating_duration_since(relay.due_at) > RELAY_QUEUE_MAX_OVERDUE {
                // Already on the air: the rest of its fan-out ends here. It is
                // not a frame this device could not carry, so it keeps its id
                // and never reaches the drop point (a frame that transmitted
                // is never held).
                if relay.is_part_sent() {
                    continue;
                }
                if relay.custody_target.is_none() {
                    // Never made it onto a link, so its id must not stay
                    // suppressed: the sender's retransmissions carry the same
                    // id, and refusing them would close this route for the
                    // whole retention window over a few seconds of
                    // congestion.
                    self.seen.forget(&relay_key(&relay.message));
                    self.counters.abandoned_overdue =
                        self.counters.abandoned_overdue.saturating_add(1);
                }
                abandoned.push(relay);
                continue;
            }

            if self.has_send_budget(now) {
                due.push(relay);
            } else {
                self.counters.rate_deferred = self.counters.rate_deferred.saturating_add(1);
                keep.push(relay);
            }
        }

        self.pending = keep;
        (due, abandoned)
    }

    /// Whether any budget remains to forward right now.
    ///
    /// Measured against both meters [`Self::take_send_token`] must satisfy, so
    /// `take_due` does not release a batch the flush is about to refuse.
    fn has_send_budget(&mut self, now: Instant) -> bool {
        self.send_budget.has_above(self.own_reserve, now) && self.forward_budget.has_above(0.0, now)
    }

    /// Claims budget for putting one **forwarded** frame on one link.
    ///
    /// Satisfies two meters. The shared ceiling, stopping short of the
    /// own-traffic reserve so this device can still send its own frames while
    /// forwarding at its limit (see [`RELAY_OWN_TRAFFIC_RESERVE`] and
    /// [`Self::take_own_send_token`]); and the capability-scaled forwarding
    /// share, which is how bias reduces what a weak device carries without
    /// touching what it can say for itself.
    ///
    /// Neither is spent unless both allow it, so a refusal by one cannot leak
    /// a token out of the other.
    pub fn take_send_token(&mut self) -> bool {
        let now = Instant::now();
        if !self.has_send_budget(now) {
            self.counters.rate_deferred = self.counters.rate_deferred.saturating_add(1);
            return false;
        }
        self.send_budget.spend();
        self.forward_budget.spend();
        self.counters.transmissions = self.counters.transmissions.saturating_add(1);
        true
    }

    /// Claims budget for putting one of **this device's own** frames on one
    /// link.
    ///
    /// Metered against the same ceiling — it is the same radio — but allowed
    /// into the reserve, so a device forwarding at its limit can still get its
    /// own messages and acknowledgements out.
    ///
    /// Untouched by capability bias, which lives on the forwarding meter alone:
    /// a device at 10% battery hands its own messages to the mesh exactly as
    /// fast as a charging one, and only its share of everyone else's traffic
    /// shrinks.
    pub fn take_own_send_token(&mut self) -> bool {
        self.claim_transmission(0.0)
    }

    fn claim_transmission(&mut self, floor: f32) -> bool {
        if self.send_budget.try_take_above(floor, Instant::now()) {
            self.counters.transmissions = self.counters.transmissions.saturating_add(1);
            true
        } else {
            self.counters.rate_deferred = self.counters.rate_deferred.saturating_add(1);
            false
        }
    }

    /// Records that a third-party frame was carried onward.
    ///
    /// Separate from [`Self::take_send_token`], which meters airtime for every
    /// frame this device transmits including its own. Counted once per frame
    /// carried rather than once per link, so it reads as "messages I moved for
    /// other people".
    pub fn record_forwarded(&mut self) {
        self.counters.forwarded = self.counters.forwarded.saturating_add(1);
        self.window_forwards = self.window_forwards.saturating_add(1);
    }

    /// Puts a released forward back on the queue, keeping its original due
    /// time.
    ///
    /// For the frame that reached no neighbor at all between [`Self::take_due`]
    /// releasing it and the radio being asked — because the budget ran out,
    /// because every link picked for it had gone away, or because there was no
    /// usable link to pick. Also for the rest of a fan-out the budget cut short
    /// ([`PendingRelay::owed`]). The first three end the same way: the frame has
    /// travelled
    /// nowhere, its id is already recorded as handled, and dropping it would
    /// refuse the copies and retransmissions behind it for the whole retention
    /// window.
    ///
    /// It keeps its due time deliberately: the overdue cut-off in `take_due` is
    /// measured from that, so a frame that stays stuck is eventually abandoned
    /// instead of being retried forever.
    ///
    /// Refused only if the queue has filled meanwhile, which is the same
    /// bound every other queued frame is subject to. A marked held forward
    /// refused room is handed back rather than dropped: the custody store
    /// still holds the frame, so nothing is lost, and its id was never
    /// recorded in the suppression cache, so nothing is released. The
    /// caller returns it to the store; `None` means the frame was requeued
    /// or, for an ordinary forward, dropped.
    pub fn requeue(&mut self, relay: PendingRelay) -> Option<PendingRelay> {
        if self.pending.len() >= self.config.queue_capacity {
            if relay.custody_target.is_some() {
                return Some(relay);
            }
            // A neighbor holds it, so the rest of its fan-out just ends.
            if relay.is_part_sent() {
                return None;
            }
            // Refused room on the way back, so this frame is being dropped
            // having reached nobody. Release its id for the same reason the
            // overdue cut-off does — a copy behind it, or the sender's own
            // retransmission, is now the only way it travels.
            self.seen.forget(&relay_key(&relay.message));
            self.counters.queue_full = self.counters.queue_full.saturating_add(1);
            return None;
        }
        self.counters.requeued = self.counters.requeued.saturating_add(1);
        self.pending.push(relay);
        None
    }

    /// Drops a released forward because every neighbor it could go to has
    /// already handed us a copy.
    ///
    /// The only way a duplicate ends a forward. Its id stays recorded as
    /// handled: the frame is not lost, every neighbor holds it, and the
    /// copies still arriving should keep being absorbed rather than taken on
    /// again.
    pub fn drop_covered(&mut self, relay: PendingRelay) {
        debug_assert!(relay.custody_target.is_none());
        self.counters.cancelled_by_duplicate =
            self.counters.cancelled_by_duplicate.saturating_add(1);
    }

    /// Drops every marked held forward from the queue, leaving the ordinary
    /// ones. For the custody erase: a frame queued for redelivery seconds
    /// before the erase must not go out after it.
    pub fn drop_held(&mut self) {
        self.pending.retain(|relay| relay.custody_target.is_none());
    }

    /// Whether `message_id` is recorded as handled in the suppression cache.
    ///
    /// For the tests that pin custody and the cache disjoint: a custodian
    /// that both held a frame and suppressed its own forwarding of the
    /// depositor's retransmissions would be a black hole on exactly the
    /// route now known to be slow.
    #[cfg(test)]
    pub fn is_suppressed(&self, message_id: &str) -> bool {
        self.seen.contains(message_id)
    }

    /// Records an id as handled without queueing a forward for it.
    ///
    /// Used for frames this device **originates** and hands to its neighbors:
    /// a copy circling back to us through the mesh is then recognized rather
    /// than carried onward as though it were someone else's.
    ///
    /// Deliberately not called for frames addressed to us. A later copy of one
    /// of those is still addressed to us, so it never reaches the forwarding
    /// path at all — recording it would only fill the cache at delivery rate,
    /// which the capacity is not sized for and which would make
    /// [`Self::seen_capacity_evictions`] climb for reasons unrelated to relay
    /// load.
    pub fn mark_handled(&mut self, message_id: &str) {
        self.seen.observe(message_id);
    }

    /// Whether `message` is its origin re-sending it: it arrived over the link
    /// that proved its sender, before any device spent a hop on it, and no
    /// copy of ours is still waiting to go out.
    ///
    /// A forwarder's copy always carries a spent hop, so an echo never
    /// qualifies however it is routed. A neighbour that only claims to be the
    /// origin gains one more forward of a frame it already holds, charged to
    /// its own rate like any other arrival.
    fn is_origin_resend(&self, message: &Message, arrival_peer: Option<&str>) -> bool {
        arrival_peer == Some(message.sender.as_str())
            && message.hop_count.value() == 0
            && !self.holds_pending_copy(&message.id.as_str(), &relay_key(message))
    }

    /// Whether a forward of this id under this key is still queued. Ids are
    /// compared first because this runs for most third-party arrivals in a
    /// dense neighborhood, and a key is built only for an id that matches.
    fn holds_pending_copy(&self, message_id: &str, key: &str) -> bool {
        self.pending
            .iter()
            .any(|p| p.message.id.as_str() == message_id && relay_key(&p.message) == key)
    }

    /// Absorbs an arrival that is a copy of a frame already dealt with and
    /// needs no further decision, reporting whether it did.
    ///
    /// This is [`Self::admit`]'s suppression check, split out so a caller can
    /// reach it without first assembling the arguments `admit` needs. In a
    /// dense neighborhood most third-party arrivals are copies, and the caller's
    /// `degree` costs a status snapshot across every transport, work the
    /// suppression check would only throw away.
    ///
    /// Deliberately answers `false` while we still hold a pending copy of the
    /// id, even though that is also a duplicate: the copy names a neighbor
    /// that now holds the frame, which narrows our pending forward, so it has
    /// to go through [`Self::admit`]. Those are rare, since the pending window
    /// is one jitter delay wide, or at most the overdue cut-off for a forward
    /// waiting for budget. Answers `false` for the origin re-sending its
    /// own frame too, which [`Self::admit`] takes as a fresh forward.
    pub fn absorb_settled_duplicate(
        &mut self,
        message: &Message,
        arrival_peer: Option<&str>,
    ) -> bool {
        let key = relay_key(message);
        if !self.seen.contains(&key) || self.is_origin_resend(message, arrival_peer) {
            return false;
        }
        if self.holds_pending_copy(&message.id.as_str(), &key) {
            return false;
        }
        self.counters.duplicates_suppressed = self.counters.duplicates_suppressed.saturating_add(1);
        true
    }

    /// Neighbors a **forwarded** frame should be carried to, given the current
    /// neighbor set and the peers it must not go back to.
    ///
    /// Excludes the neighbor it arrived from and the peer that wrote it —
    /// both already have it, and returning it is how a frame ends up bouncing
    /// between two nodes.
    ///
    /// Capability-biased: a weaker device spends fewer of its neighbors on
    /// other people's traffic. That is safe here precisely because the frame is
    /// someone else's — neighbors hold copies of it and its sender is still
    /// retrying, so a narrower fan-out costs redundancy. Frames this device
    /// originated have neither, and go through
    /// [`Self::select_origination_targets`] instead.
    pub fn select_targets<'a>(
        &self,
        neighbors: impl IntoIterator<Item = (&'a str, u8, TransportType)>,
        exclude: &[&str],
        message_id: &str,
    ) -> Vec<String> {
        self.select_within_fanout(neighbors, exclude, message_id, self.biased_fanout())
    }

    /// Neighbors one of **this device's own** frames should be handed to when
    /// no transport reaches the recipient directly.
    ///
    /// Deliberately *not* capability-biased, for the same reason the jitter
    /// handicap skips this path (see [`Self::jitter_for`]): nobody else is
    /// holding this frame. For a forward, a narrower fan-out drops paths that
    /// neighbors' copies duplicate; here the fan-out *is* the delivery attempt,
    /// so narrowing it would cost delivery rather than redundancy — and because
    /// target choice is stable per message id, every retransmission would funnel
    /// into the same reduced set rather than eventually trying another.
    ///
    /// Bias still reaches this device's own traffic through the send budget's
    /// forwarding share, which is the one dial that cannot mistake the two: see
    /// [`Self::take_own_send_token`].
    ///
    /// One wider than a forward's fan-out. A forwarder never hands a frame
    /// back to the neighbor it came from, so its fan-out covers that many of
    /// its *other* links; this device heard the frame from nobody. At the
    /// same width, a phone holding four Bluetooth LE links handed its own
    /// frame to three and left one out by a hash of the message id, and a
    /// message whose only way on was that link never left, nor did any resend
    /// of it, the choice being stable per id. It cost a delivery receipt the
    /// same way whenever the link left out was the one the message arrived on.
    pub fn select_origination_targets<'a>(
        &self,
        neighbors: impl IntoIterator<Item = (&'a str, u8, TransportType)>,
        exclude: &[&str],
        message_id: &str,
    ) -> Vec<String> {
        self.select_within_fanout(
            neighbors,
            exclude,
            message_id,
            self.config.fanout.max(1).saturating_add(1),
        )
    }

    /// The fan-out width for other people's traffic.
    ///
    /// Never fewer than one: a fan-out of zero is not a cheaper forward, it is
    /// a silent drop, and this device has already taken the frame on.
    fn biased_fanout(&self) -> usize {
        ((self.config.fanout as f32 * self.bias_scale()).round() as usize).max(1)
    }

    fn select_within_fanout<'a>(
        &self,
        neighbors: impl IntoIterator<Item = (&'a str, u8, TransportType)>,
        exclude: &[&str],
        message_id: &str,
        fanout: usize,
    ) -> Vec<String> {
        let mut candidates: Vec<(&str, u8, TransportType)> = neighbors
            .into_iter()
            .filter(|(peer, _, _)| !exclude.contains(peer))
            .collect();

        if candidates.len() <= fanout {
            return candidates
                .into_iter()
                .map(|(peer, _, _)| peer.to_string())
                .collect();
        }

        // Strongest links first: a fan-out slot spent on a barely-connected
        // neighbor is one the frame probably does not survive, and there are
        // only a few slots. On Bluetooth LE quality is the reading at
        // discovery, or, while the app takes live readings (`PeerRssi`), the
        // scan's readings smoothed by the transport, so that a reading's noise
        // does not reorder links and only a lasting change in signal does.
        //
        // Ties break on a hash of (id, peer, self), which does two things.
        // Within a group of equally good links it spreads different messages
        // across different neighbors rather than pinning every frame to the
        // same one. And it is stable per frame: while the links' qualities
        // hold, a second copy of the same message picks the same neighbors
        // instead of a fresh set, so a retransmission does not widen its own
        // footprint.
        candidates.sort_by(|(a_peer, a_quality, _), (b_peer, b_quality, _)| {
            b_quality.cmp(a_quality).then_with(|| {
                Self::hash_of(&[message_id, a_peer, &self.local_id]).cmp(&Self::hash_of(&[
                    message_id,
                    b_peer,
                    &self.local_id,
                ]))
            })
        });

        // Then the strongest link on each carrier takes a slot before any
        // carrier's second. Quality is a reading within one carrier: a
        // Bluetooth RSSI, or a mid-scale default for a carrier that measures
        // nothing (a peer stream), so ranking across carriers by it says
        // nothing about which one leads to the recipient. And a carrier is
        // usually a different neighborhood: the phones in radio range on one,
        // the machines on the LAN on the other. Ranked by quality alone, a
        // service with four Bluetooth links and one peer stream never handed a
        // frame to the stream, the only way to the engines behind it, and
        // because the choice is stable per id no retry tried it either.
        // Leaders go first so a send budget that runs out mid-fan-out still
        // spends its first tokens across carriers.
        let mut carriers: Vec<TransportType> = Vec::new();
        let (leaders, rest): (Vec<_>, Vec<_>) =
            candidates.into_iter().partition(|(_, _, carrier)| {
                let first = !carriers.contains(carrier);
                if first {
                    carriers.push(*carrier);
                }
                first
            });
        leaders
            .into_iter()
            .chain(rest)
            .take(fanout)
            .map(|(peer, _, _)| peer.to_string())
            .collect()
    }

    /// Drops per-neighbor rate state for a peer that has gone away.
    pub fn forget_peer(&mut self, peer_id: &str) {
        self.peer_budgets.remove(peer_id);
    }

    /// Releases expired suppression entries. Safe to call from a periodic tick.
    pub fn maintain(&mut self, now: Instant) {
        self.seen.expire(now);
    }

    /// Builds the copy to forward, or `None` when the frame has no hop budget
    /// left.
    fn prepare_hop(&mut self, message: &Message, degree: usize) -> Option<Message> {
        if message.hop_count.value() >= RELAY_MAX_HOP_COUNT {
            return None;
        }

        let ceiling = if degree >= self.config.dense_degree {
            self.config.dense_max_ttl
        } else {
            self.config.max_ttl
        };

        let claimed = message.ttl.value();
        let effective = claimed.min(ceiling);
        if effective < claimed {
            self.counters.ttl_clamped = self.counters.ttl_clamped.saturating_add(1);
        }

        // A budget of 1 or less is spent: this node is the last that may hold
        // the frame, matching `TTL::is_exhausted`.
        let remaining = offline_protocol_core::TTL::from_value(effective).decrement()?;

        let mut forwarded = message.clone();
        // Rewrite rather than decrement in place: the frame leaves with a
        // budget this node vouches for, so an inflated claim cannot survive
        // past this hop.
        forwarded.ttl = remaining;
        let _ = forwarded.increment_hop();
        // Every device that transmits a third-party frame strips the deposit
        // request from the copy it transmits, custody-enabled or not
        // (`docs/spec/custody.md`, "What a forwarder does"). The key is
        // unsigned metadata outside the sealed body, so nothing else stops
        // it travelling on; left in place, a two-hop network deposits a
        // frame at a custodian that never saw its sender, and a zone holds
        // every frame everywhere. Only the outer metadata is touched, never
        // `content`.
        forwarded.metadata.remove(CUSTODY_META_KEY);
        Some(forwarded)
    }

    /// Makes room for a higher-priority forward by displacing the
    /// lowest-priority one that is not yet due.
    ///
    /// Frames already past their due time are left alone: they are on their way
    /// to the radio this tick, so taking one costs a transmission that was
    /// about to happen while the frame replacing it still has to wait out its
    /// hold. Only when every lower-priority frame is already due does it
    /// displace one of those instead of refusing outright.
    fn evict_for(&mut self, candidate: &Message, now: Instant) -> bool {
        let candidate_rank = priority_rank(candidate.priority);
        let lower_priority = |p: &PendingRelay| priority_rank(p.message.priority) < candidate_rank;

        let victim = self
            .pending
            .iter()
            .enumerate()
            .filter(|(_, p)| lower_priority(p) && p.due_at > now)
            .min_by_key(|(_, p)| priority_rank(p.message.priority))
            .map(|(index, _)| index)
            .or_else(|| {
                self.pending
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| lower_priority(p))
                    .min_by_key(|(_, p)| priority_rank(p.message.priority))
                    .map(|(index, _)| index)
            });

        match victim {
            Some(index) => {
                let displaced = self.pending.remove(index);
                // Displaced before it ever reached a link. Its id goes back to
                // being unknown, so the copy behind it — or the sender's
                // retransmission — can still be carried by this device once
                // there is room again. Not one that has transmitted: a
                // neighbor holds that frame, and only the rest of its fan-out
                // is lost.
                if !displaced.is_part_sent() {
                    self.seen.forget(&relay_key(&displaced.message));
                }
                self.counters.queue_evicted = self.counters.queue_evicted.saturating_add(1);
                true
            }
            None => false,
        }
    }

    fn take_peer_token(&mut self, peer_id: &str, message: &Message, now: Instant) -> bool {
        if !self.peer_budgets.contains_key(peer_id) {
            // Bound the map: an attacker cannot grow it with invented peer ids
            // because entries are only created for peers we hold a link to,
            // but churn over a long session can still accumulate.
            if self.peer_budgets.len() >= MAX_RELAY_RATE_PEERS {
                // Make room by forgetting the link that is spending least,
                // rather than by clearing the table. A wholesale reset hands
                // every neighbor a fresh burst — including the noisy one the
                // per-link limit exists to hold back, which is the entry it can
                // least afford to lose. The bucket that has recovered the most
                // tokens is the one whose absence changes the least: at full
                // capacity it is indistinguishable from a link never tracked.
                //
                // Costs a scan of the table, but only once the ceiling is
                // reached and only when a genuinely new link appears.
                for allowance in self.peer_budgets.values_mut() {
                    allowance.frames.refill(now);
                    allowance.receipts.refill(now);
                }
                let recovered = |a: &PeerAllowance| a.frames.tokens + a.receipts.tokens;
                let most_recovered = self
                    .peer_budgets
                    .iter()
                    .max_by(|(_, a), (_, b)| recovered(a).total_cmp(&recovered(b)))
                    .map(|(peer, _)| peer.clone());
                if let Some(peer) = most_recovered {
                    self.peer_budgets.remove(&peer);
                }
            }
            let (burst, rate) = (self.config.peer_burst, self.config.peer_rate_per_sec);
            self.peer_budgets.insert(
                peer_id.to_string(),
                PeerAllowance {
                    frames: TokenBucket::new(burst, rate, now),
                    receipts: TokenBucket::new(
                        burst * RECEIPT_ALLOWANCE_SHARE,
                        rate * RECEIPT_ALLOWANCE_SHARE,
                        now,
                    ),
                },
            );
        }

        let receipt = message.metadata.contains_key(crate::constants::ACK_FOR_KEY);
        self.peer_budgets
            .get_mut(peer_id)
            .map(|allowance| {
                (receipt && allowance.receipts.try_take_above(0.0, now))
                    || allowance.frames.try_take_above(0.0, now)
            })
            .unwrap_or(true)
    }

    /// The delay before a queued forward is transmitted.
    ///
    /// Derived from the frame and this node's identity, so two nodes holding
    /// the same frame wait different amounts and the later one's fan-out is
    /// narrowed by the earlier one's copy.
    /// The spread widens with density, because that is where the contention is.
    ///
    /// Capability shifts the whole window later rather than widening it, so
    /// between two neighbors holding the same frame the capable one usually
    /// transmits first and the weaker one's fan-out loses it before anything is
    /// spent. That is the point: the saving is the link that is never crossed,
    /// not a cheaper crossing.
    ///
    /// How reliably it wins depends on density, and the handicap is a fixed
    /// constant precisely so it cannot chase it. Below [`dense_degree`] the
    /// span is narrower than the handicap, so the weak device's earliest delay
    /// is later than the capable one's latest and the ordering is absolute.
    /// Past that the span grows and the two windows overlap, leaving a
    /// probabilistic bias — the capable device still wins most frames, and the
    /// weak one's wait stays bounded by one handicap rather than growing with
    /// the room. Widening the handicap to restore the absolute ordering is
    /// exactly the shape that would push a weak device in a crowded room past
    /// [`RELAY_QUEUE_MAX_OVERDUE`], where forwards are abandoned rather than
    /// merely late.
    ///
    /// Frames this device originated are not delayed at all — see
    /// [`Self::select_origination_targets`] and the caller in `send.rs`.
    ///
    /// [`dense_degree`]: MeshRelayConfig::dense_degree
    fn jitter_for(&self, message_id: &str, degree: usize) -> Duration {
        let min_ms = self.config.jitter_min.as_millis() as u64;
        let max_ms = (self.config.jitter_max.as_millis() as u64).max(min_ms);

        // More neighbors means more nodes racing to forward the same frame, so
        // give them more room to separate.
        let density_scale = 1 + (degree / self.config.dense_degree.max(1)) as u64;
        let span = (max_ms - min_ms).saturating_mul(density_scale).max(1);

        // Bounded by a constant rather than by the span, which already grows
        // with density: compounding the two would push a weak device in a
        // crowded room past the overdue cut-off, turning late forwards into
        // abandoned ones.
        let handicap_ms = ((1.0 - self.bias_scale()).clamp(0.0, 1.0)
            * self.config.bias_max_handicap.as_millis() as f32) as u64;

        let hash = Self::hash_of(&[message_id, &self.local_id]);
        Duration::from_millis(min_ms + handicap_ms + (hash % span))
    }

    /// Stable hash used to spread delays and fan-out choices.
    ///
    /// `DefaultHasher` is unseeded, so this is predictable to anyone who knows
    /// the inputs — both of which (a message id and a user id) are visible on
    /// the wire. That is accepted: knowing it buys only the ability to guess
    /// which neighbor fires first or which three links a frame takes, and every
    /// path it could steer a frame down is already bounded by the fan-out cap
    /// and the send budget. It must stay *stable*, which a randomly-seeded
    /// hasher would not be — a second copy of a frame has to pick the same
    /// neighbors, or a retransmission widens its own footprint.
    pub(super) fn hash_of(parts: &[&str]) -> u64 {
        let mut hasher = DefaultHasher::new();
        for part in parts {
            part.hash(&mut hasher);
        }
        hasher.finish()
    }
}

fn priority_rank(priority: MessagePriority) -> u8 {
    match priority {
        MessagePriority::Low => 0,
        MessagePriority::Medium => 1,
        MessagePriority::High => 2,
        MessagePriority::Critical => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use offline_protocol_core::{AppId, UserId, TTL};

    const BLE: TransportType = TransportType::BLE;

    /// Zero jitter so `admit` queues a forward that is immediately due, which
    /// keeps the tests deterministic without a clock abstraction.
    fn immediate_config() -> MeshRelayConfig {
        MeshRelayConfig {
            jitter_min: Duration::from_millis(0),
            jitter_max: Duration::from_millis(0),
            ..Default::default()
        }
    }

    fn governor() -> MeshRelayGovernor {
        MeshRelayGovernor::with_config("relay-node", immediate_config())
    }

    fn frame_with(ttl: u8, priority: MessagePriority) -> Message {
        Message::builder(
            UserId::new("alice").unwrap(),
            UserId::new("bob").unwrap(),
            AppId::new("app").unwrap(),
        )
        .content("hello")
        .priority(priority)
        .ttl(TTL::new(ttl).unwrap())
        .build()
    }

    fn frame() -> Message {
        frame_with(8, MessagePriority::Medium)
    }

    #[test]
    fn a_frame_is_forwarded_once_however_many_copies_arrive() {
        let mut gov = governor();
        let msg = frame();

        assert_eq!(gov.admit(&msg, Some("b"), 3), RelayAdmission::Queued);

        // Copies arriving after ours has gone out are suppressed, not forwarded.
        let due = gov.take_due(Instant::now());
        assert_eq!(due.len(), 1);

        for _ in 0..5 {
            assert_eq!(
                gov.admit(&msg, Some("c"), 3),
                RelayAdmission::Rejected(RelayRejection::AlreadySeen)
            );
        }
        assert_eq!(gov.counters().queued, 1);
        assert_eq!(gov.counters().duplicates_suppressed, 5);
    }

    #[test]
    fn a_copy_arriving_while_we_wait_narrows_our_forward_rather_than_cancelling_it() {
        // A copy proves only that the neighbor who sent it holds the frame.
        // Carriers forward by unicast to a few chosen neighbors, so it says
        // nothing about the rest of ours: the forward stays, minus that
        // neighbor.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                jitter_min: Duration::from_millis(50),
                jitter_max: Duration::from_millis(200),
                ..Default::default()
            },
        );
        let msg = frame();

        assert_eq!(gov.admit(&msg, Some("b"), 6), RelayAdmission::Queued);
        assert_eq!(
            gov.admit(&msg, Some("c"), 6),
            RelayAdmission::Rejected(RelayRejection::NarrowedByDuplicate)
        );
        // A second copy from the same neighbor, and one from the neighbor it
        // first came from, teach nothing new.
        gov.admit(&msg, Some("c"), 6);
        gov.admit(&msg, Some("b"), 6);

        assert_eq!(gov.pending_len(), 1, "the forward must survive a copy");
        assert_eq!(gov.counters().cancelled_by_duplicate, 0);
        let due = gov.take_due(Instant::now() + Duration::from_secs(1));
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].arrival_peer.as_deref(), Some("b"));
        assert_eq!(due[0].heard_from, vec!["c".to_string()]);
    }

    #[test]
    fn a_forward_every_neighbor_already_holds_is_dropped_as_covered() {
        let mut gov = governor();
        let msg = frame();
        gov.admit(&msg, Some("b"), 3);
        gov.admit(&msg, Some("c"), 3);
        let relay = gov
            .take_due(Instant::now() + Duration::from_secs(1))
            .pop()
            .expect("due");

        gov.drop_covered(relay);

        assert_eq!(gov.counters().cancelled_by_duplicate, 1);
        assert!(
            gov.is_suppressed(&msg.id.as_str()),
            "a covered frame is held all around, so later copies stay absorbed"
        );
    }

    #[test]
    fn an_inflated_hop_budget_is_cut_to_local_policy() {
        // Nothing authenticates the hop budget at this layer, so a frame can
        // claim any value. It must not buy more than one hop past our own
        // ceiling.
        let mut gov = governor();
        let msg = frame_with(255, MessagePriority::Medium);

        assert_eq!(gov.admit(&msg, Some("b"), 2), RelayAdmission::Queued);
        let due = gov.take_due(Instant::now());

        assert_eq!(due.len(), 1);
        assert_eq!(due[0].message.ttl.value(), DEFAULT_RELAY_MAX_TTL - 1);
        assert_eq!(gov.counters().ttl_clamped, 1);
    }

    #[test]
    fn a_dense_neighborhood_uses_the_lower_hop_ceiling() {
        let mut gov = governor();
        let msg = frame_with(255, MessagePriority::Medium);

        assert_eq!(
            gov.admit(&msg, Some("b"), DEFAULT_RELAY_DENSE_DEGREE),
            RelayAdmission::Queued
        );
        let due = gov.take_due(Instant::now());
        assert_eq!(due[0].message.ttl.value(), DEFAULT_RELAY_DENSE_MAX_TTL - 1);
    }

    #[test]
    fn a_frame_out_of_hops_is_not_forwarded() {
        let mut gov = governor();
        // A budget of 1 is spent: this node is the last that may hold it.
        let msg = frame_with(1, MessagePriority::Medium);

        assert_eq!(
            gov.admit(&msg, Some("b"), 3),
            RelayAdmission::Rejected(RelayRejection::HopLimitReached)
        );
        assert_eq!(gov.counters().hop_limit_reached, 1);
    }

    #[test]
    fn the_last_hop_is_forwarded_and_the_one_after_it_is_not() {
        let mut gov = governor();

        // Two hops left: goes out with one, which the next node will refuse to
        // forward. Verifies the budget lands exactly on `TTL::is_exhausted`
        // rather than a hop early or late.
        assert_eq!(
            gov.admit(&frame_with(2, MessagePriority::Medium), Some("b"), 3),
            RelayAdmission::Queued
        );
        let due = gov.take_due(Instant::now());
        assert_eq!(due[0].message.ttl.value(), 1);
        assert!(due[0].message.is_ttl_exhausted());
    }

    #[test]
    fn the_hop_ceiling_stops_a_frame_that_evaded_the_budget() {
        let mut gov = governor();
        let mut msg = frame_with(255, MessagePriority::Medium);
        for _ in 0..RELAY_MAX_HOP_COUNT {
            let _ = msg.increment_hop();
        }

        assert_eq!(
            gov.admit(&msg, Some("b"), 3),
            RelayAdmission::Rejected(RelayRejection::HopLimitReached)
        );
    }

    fn receipt() -> Message {
        Message::builder(
            UserId::new("bob").unwrap(),
            UserId::new("alice").unwrap(),
            AppId::new("app").unwrap(),
        )
        .content("")
        .metadata(crate::constants::ACK_FOR_KEY, "a-message-id")
        .ttl(TTL::new(8).unwrap())
        .build()
    }

    /// A neighbor's receipts are admitted after its messages have spent their
    /// allowance, and are bounded by an allowance of their own. On the
    /// 2026-11-10 phone chain the next hop refused one coalesced receipt frame
    /// in three of ten rounds, after the sender's messages had spent the link's
    /// allowance, and each of the five receipts it carried waited 15 s for the
    /// sender's retry. Past both allowances, a receipt is refused.
    #[test]
    fn a_neighbors_receipts_have_an_allowance_its_messages_cannot_spend() {
        let mut gov = governor();
        while gov.admit(&frame(), Some("busy"), 3) == RelayAdmission::Queued {}

        assert_eq!(
            gov.admit(&receipt(), Some("busy"), 3),
            RelayAdmission::Queued,
            "the messages' spent allowance refused a receipt"
        );

        let mut receipts = 1;
        for _ in 0..200 {
            if gov.admit(&receipt(), Some("busy"), 3) == RelayAdmission::Queued {
                receipts += 1;
            }
        }
        assert!(
            receipts <= (DEFAULT_RELAY_PEER_BURST * RECEIPT_ALLOWANCE_SHARE) as usize + 2,
            "accepted {receipts} receipts from one neighbor"
        );
    }

    /// Receipts spend their own allowance first and then the messages', so a
    /// link carrying mostly receipts keeps all the capacity it had when the two
    /// shared one. Receipts confined to their own half-size allowance halved
    /// it for a return link or a relay downstream of a crowd, whose receipts
    /// answer every recipient behind it and outnumber its messages, and under
    /// a `peer_burst` below 2 that allowance never held a whole token and
    /// refused every receipt.
    #[test]
    fn receipts_fall_back_to_the_messages_allowance() {
        let mut gov = governor();
        let mut receipts = 0;
        for _ in 0..200 {
            if gov.admit(&receipt(), Some("return"), 3) == RelayAdmission::Queued {
                receipts += 1;
            }
        }
        assert!(
            receipts >= DEFAULT_RELAY_PEER_BURST as usize,
            "a link carrying only receipts was admitted {receipts}"
        );

        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                peer_burst: 1.0,
                peer_rate_per_sec: 0.5,
                ..immediate_config()
            },
        );
        assert_eq!(
            gov.admit(&receipt(), Some("narrow"), 3),
            RelayAdmission::Queued,
            "the narrowest accepted allowance refused a receipt"
        );
    }

    /// Marking frames as receipts buys a link at most the receipts' share of
    /// an allowance more admissions. The marker cannot be authenticated, so
    /// this is the whole of what lying about it gains at a relay.
    ///
    /// The bound is a whole second allowance, not the share plus one: the
    /// governor reads the wall clock, both buckets refill at 7.5 frames a
    /// second together, and a bound one frame above the 22 the share admits
    /// failed on a runner that stalled for 200 ms. Twice the burst still fails
    /// a receipts bucket the size of the messages' one, and allows a stall of
    /// about a second.
    #[test]
    fn marking_frames_as_receipts_buys_a_link_half_an_allowance() {
        let mut gov = governor();
        let mut admitted = 0;
        for n in 0..400 {
            let frame = if n % 2 == 0 { frame() } else { receipt() };
            if gov.admit(&frame, Some("marker"), 3) == RelayAdmission::Queued {
                admitted += 1;
            }
        }
        assert!(
            (admitted as f32) < 2.0 * DEFAULT_RELAY_PEER_BURST,
            "one link marking receipts was admitted {admitted} frames"
        );
    }

    #[test]
    fn one_noisy_neighbor_cannot_consume_the_whole_node() {
        let mut gov = governor();

        // Spend the noisy neighbor's allowance on unique frames — the shape
        // suppression cannot help with, since every id is new.
        let mut accepted_from_noisy = 0;
        for _ in 0..200 {
            if gov.admit(&frame(), Some("noisy"), 3) == RelayAdmission::Queued {
                accepted_from_noisy += 1;
            }
        }

        assert!(
            accepted_from_noisy <= DEFAULT_RELAY_PEER_BURST as usize + 2,
            "accepted {accepted_from_noisy} frames from one neighbor"
        );
        assert!(gov.counters().peer_rate_limited > 0);

        // A different neighbor still gets through: the limit is per link, so
        // one bad actor degrades only itself.
        assert_eq!(
            gov.admit(&frame(), Some("quiet"), 3),
            RelayAdmission::Queued
        );
    }

    #[test]
    fn transmission_never_exceeds_the_node_budget() {
        // The invariant the whole design rests on: whatever arrives, what the
        // radio is asked to send is capped. Asserted on transmissions rather
        // than on queue releases, because one release can put a frame on
        // several links and it is the links that cost airtime.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 512,
                // Admission is not what is under test here.
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..immediate_config()
            },
        );

        for _ in 0..200 {
            gov.admit(&frame(), Some("b"), 3);
        }
        let due = gov.take_due(Instant::now());
        assert!(!due.is_empty());

        // Ask for far more transmissions than the budget allows.
        let granted = (0..1000).filter(|_| gov.take_send_token()).count();

        assert!(
            granted <= DEFAULT_RELAY_BURST as usize + 1,
            "granted {granted} transmissions against a burst of {DEFAULT_RELAY_BURST}"
        );
        assert_eq!(gov.counters().transmissions as usize, granted);
        assert!(gov.counters().rate_deferred > 0);
    }

    #[test]
    fn a_frame_that_reached_no_neighbor_for_budget_goes_back_on_the_queue() {
        // `take_due` checks the budget without reserving it, so a batch of due
        // frames can be released against a single token: the first spends it
        // and the rest reach the radio with nothing left. Those frames have
        // been forwarded nowhere, and their ids are already recorded as
        // handled — dropping one would lose this copy and refuse both the
        // copies behind it and the sender's retransmissions for the whole
        // retention window. It has to go back on the queue.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..immediate_config()
            },
        );

        for _ in 0..40 {
            gov.admit(&frame(), Some("b"), 3);
        }
        let due = gov.take_due(Instant::now());
        assert!(
            due.len() > DEFAULT_RELAY_BURST as usize,
            "the batch must outrun the budget for this to be the case under test"
        );

        // Drain the budget the way a fan-out does, then hand back everything
        // that got nowhere.
        let mut requeued = 0;
        for relay in due {
            if gov.take_send_token() {
                continue;
            }
            gov.requeue(relay);
            requeued += 1;
        }

        assert!(requeued > 0, "the budget must have run out mid-batch");
        assert_eq!(gov.pending_len(), requeued, "every starved frame is kept");
        assert_eq!(gov.counters().requeued as usize, requeued);
    }

    #[test]
    fn a_requeued_frame_is_still_abandoned_once_it_is_far_past_its_turn() {
        // Re-queueing must not become an unbounded retry: a frame kept for
        // budget keeps its original due time, so the overdue cut-off still
        // reaches it.
        let mut gov = governor();
        gov.admit(&frame(), Some("b"), 3);
        let mut due = gov.take_due(Instant::now());
        assert_eq!(due.len(), 1);

        gov.requeue(due.remove(0));
        assert_eq!(gov.pending_len(), 1);

        let later = gov.take_due(Instant::now() + RELAY_QUEUE_MAX_OVERDUE + Duration::from_secs(1));
        assert!(later.is_empty());
        assert_eq!(gov.counters().abandoned_overdue, 1);
        assert_eq!(gov.pending_len(), 0);
    }

    #[test]
    fn a_frame_abandoned_for_waiting_too_long_releases_its_id() {
        // A frame dropped for waiting past its turn never reached a link, so
        // nothing is circulating that a second forward could duplicate. Its id
        // must go back to being unknown, or the sender's retransmissions —
        // which carry the same id — are refused for the whole retention window
        // because of a few seconds of congestion.
        let mut gov = governor();
        let msg = frame();
        gov.admit(&msg, Some("b"), 3);

        let due = gov.take_due(Instant::now() + RELAY_QUEUE_MAX_OVERDUE + Duration::from_secs(1));
        assert!(due.is_empty());
        assert_eq!(gov.counters().abandoned_overdue, 1);

        assert_eq!(
            gov.admit(&msg, Some("c"), 3),
            RelayAdmission::Queued,
            "the sender's retransmission must still be carried"
        );
    }

    #[test]
    fn a_frame_displaced_from_the_queue_releases_its_id() {
        // Same rule for a frame evicted to make room for an urgent one: it was
        // never transmitted, so the route through this device must stay open.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 1,
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..immediate_config()
            },
        );

        let routine = frame_with(8, MessagePriority::Low);
        gov.admit(&routine, Some("b"), 3);
        gov.admit(&frame_with(8, MessagePriority::Critical), Some("b"), 3);
        assert_eq!(gov.counters().queue_evicted, 1);

        // The urgent frame goes out, leaving room again. A later copy of the
        // displaced one — or the sender's retransmission — must be carryable.
        gov.take_due(Instant::now());
        assert_eq!(
            gov.admit(&routine, Some("c"), 3),
            RelayAdmission::Queued,
            "the displaced frame's id must not be blackholed"
        );
    }

    #[test]
    fn a_frame_refused_room_on_the_way_back_releases_its_id() {
        // The third drop that happens after the id was recorded: a frame that
        // reached no neighbor and finds the queue full when handed back.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 1,
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..immediate_config()
            },
        );

        let starved = frame();
        gov.admit(&starved, Some("b"), 3);
        let mut due = gov.take_due(Instant::now());
        assert_eq!(due.len(), 1);

        // The queue fills while the frame is out being transmitted, so there is
        // no room for it on the way back.
        gov.admit(&frame(), Some("b"), 3);
        gov.requeue(due.remove(0));
        assert_eq!(gov.counters().queue_full, 1);
        assert_eq!(gov.pending_len(), 1, "the dropped frame is not held");

        // Once the queue drains, the copy behind it must still be carryable.
        gov.take_due(Instant::now());
        assert_eq!(
            gov.admit(&starved, Some("c"), 3),
            RelayAdmission::Queued,
            "a frame that got nowhere and could not be kept must stay carryable"
        );
    }

    #[test]
    fn forwarding_leaves_room_for_this_devices_own_traffic() {
        // One radio, one budget — but a device saturated with other people's
        // traffic must still be able to send its own, above all the delivery
        // acknowledgement whose absence makes a delivered message look lost.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 512,
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..immediate_config()
            },
        );

        for _ in 0..200 {
            gov.admit(&frame(), Some("b"), 3);
        }
        gov.take_due(Instant::now());

        // Drain the budget the way a saturated forwarder does.
        let forwarded = (0..1000).filter(|_| gov.take_send_token()).count();
        assert!(forwarded > 0, "forwarding must get its share first");
        assert!(
            !gov.take_send_token(),
            "forwarding must stop at the reserve, not at empty"
        );

        // The reserve is still there for us.
        let own = (0..1000).filter(|_| gov.take_own_send_token()).count();
        assert!(
            own >= RELAY_OWN_TRAFFIC_RESERVE as usize,
            "own traffic got {own} transmissions against a reserve of {RELAY_OWN_TRAFFIC_RESERVE}"
        );

        // And the ceiling still holds across both: the reserve is carved out of
        // the burst, not added to it.
        assert!(
            (forwarded + own) <= DEFAULT_RELAY_BURST as usize + 1,
            "{forwarded} forwarded + {own} own exceeds the burst of {DEFAULT_RELAY_BURST}"
        );
    }

    #[test]
    fn a_small_configured_burst_still_forwards() {
        // The reserve is clamped to half the burst, so a device configured with
        // a burst smaller than the reserve does not silently stop forwarding
        // altogether.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                burst: 2.0,
                rate_per_sec: 1.0,
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..immediate_config()
            },
        );

        gov.admit(&frame(), Some("b"), 3);
        assert!(
            !gov.take_due(Instant::now()).is_empty(),
            "a small burst must still release forwards"
        );
        assert!(gov.take_send_token(), "and still allow transmitting them");
    }

    #[test]
    fn a_settled_duplicate_is_absorbed_without_the_full_admission_path() {
        let mut gov = governor();
        let msg = frame();

        assert!(
            !gov.absorb_settled_duplicate(&msg, Some("b")),
            "an id never seen is not a duplicate"
        );

        gov.admit(&msg, Some("b"), 3);
        // While our copy is still pending, a copy narrows our forward, so the
        // cheap path must decline it and leave it to `admit`.
        assert!(!gov.absorb_settled_duplicate(&msg, Some("b")));

        // Once it has gone out, further copies are settled duplicates.
        gov.take_due(Instant::now());
        assert!(gov.absorb_settled_duplicate(&msg, Some("b")));
        assert_eq!(gov.counters().duplicates_suppressed, 1);
    }

    /// The origin re-sending a frame this device already forwarded is a
    /// sender that heard no acknowledgement. Its recipient has to see the
    /// re-send to re-acknowledge the copy it holds, so neither intake may
    /// suppress it: suppressed, the sender retried into this device for the
    /// whole retention window (a Pi lab, 2026-10-13: the sender restarted
    /// after the recipient's acknowledgement went nowhere, and its one retry
    /// entry outlived the scenario by ten minutes). A copy from anyone else
    /// is still an echo.
    #[test]
    fn the_origin_re_sending_a_forwarded_frame_is_forwarded_again() {
        let mut gov = governor();
        let msg = frame();
        assert_eq!(gov.admit(&msg, Some("alice"), 3), RelayAdmission::Queued);
        assert_eq!(gov.take_due(Instant::now()).len(), 1);

        assert!(
            gov.absorb_settled_duplicate(&msg, Some("carol")),
            "an echo from another neighbour is absorbed"
        );
        assert!(
            !gov.absorb_settled_duplicate(&msg, Some("alice")),
            "the origin's re-send is not"
        );
        assert_eq!(gov.admit(&msg, Some("alice"), 3), RelayAdmission::Queued);
        assert_eq!(gov.take_due(Instant::now()).len(), 1, "and goes out again");

        // A forwarder's copy carries a spent hop, so it never qualifies, even
        // from a link that claims the sender's name.
        let mut echoed = msg.clone();
        echoed.hop_count = echoed.hop_count.increment().unwrap();
        assert!(gov.absorb_settled_duplicate(&echoed, Some("alice")));
    }

    /// A resend generation is a new flood to a forwarder that carried the
    /// first copy, however many hops from the sender it is, and its own echoes
    /// are suppressed as before. Without it a forwarder past the first
    /// suppressed every resend for the retention window, so a frame or an
    /// acknowledgement lost beyond it was never recovered by retrying.
    #[test]
    fn a_resend_generation_is_carried_past_a_forwarder_that_carried_the_first_copy() {
        let mut gov = governor();
        let mut first = frame();
        first.hop_count = first.hop_count.increment().unwrap();
        assert_eq!(gov.admit(&first, Some("bob"), 3), RelayAdmission::Queued);
        gov.take_due(Instant::now());

        let mut resend = first.clone();
        resend
            .metadata
            .insert(RESEND_META_KEY.to_string(), "1".to_string());
        assert!(!gov.absorb_settled_duplicate(&resend, Some("bob")));
        assert_eq!(gov.admit(&resend, Some("bob"), 3), RelayAdmission::Queued);
        gov.take_due(Instant::now());

        assert!(
            gov.absorb_settled_duplicate(&resend, Some("carol")),
            "an echo of the same generation is absorbed"
        );
        assert!(
            gov.absorb_settled_duplicate(&first, Some("carol")),
            "and the first copy is still suppressed"
        );

        // A stamp that is not a generation is ignored, not trusted: it is the
        // first copy again.
        let mut forged = first.clone();
        forged
            .metadata
            .insert(RESEND_META_KEY.to_string(), "x".repeat(4096));
        assert!(gov.absorb_settled_duplicate(&forged, Some("carol")));
    }

    /// A stamp cannot buy more floods than a sender would ever make: every
    /// generation past the limit is the limit's, and a generation of 0 is the
    /// first copy.
    #[test]
    fn a_resend_generation_past_the_limit_is_the_limit() {
        let mut gov = governor();
        let mut first = frame();
        first.hop_count = first.hop_count.increment().unwrap();
        let stamped = |generation: String| {
            let mut copy = first.clone();
            copy.metadata
                .insert(RESEND_META_KEY.to_string(), generation);
            copy
        };
        let at_limit = stamped(RESEND_MAX_GENERATION.to_string());
        assert_eq!(gov.admit(&at_limit, Some("bob"), 3), RelayAdmission::Queued);
        gov.take_due(Instant::now());
        assert!(gov.absorb_settled_duplicate(
            &stamped((RESEND_MAX_GENERATION + 1).to_string()),
            Some("carol")
        ));
        assert!(gov.absorb_settled_duplicate(&stamped(u64::MAX.to_string()), Some("carol")));

        let zero = stamped("0".to_string());
        assert_eq!(relay_key(&zero), zero.id.as_str());
    }

    /// Every path that drops a forward that never transmitted releases the
    /// generation it was taken on under, not the bare id. Releasing the bare id
    /// would leave the generation suppressed for the whole retention window.
    #[test]
    fn dropping_a_stamped_forward_releases_its_generation() {
        let stamped = |priority| {
            let mut frame = frame_with(8, priority);
            frame
                .metadata
                .insert(RESEND_META_KEY.to_string(), "2".to_string());
            frame
        };
        let small_queue = || {
            MeshRelayGovernor::with_config(
                "relay-node",
                MeshRelayConfig {
                    queue_capacity: 1,
                    ..immediate_config()
                },
            )
        };

        // Overdue.
        let mut gov = governor();
        let overdue = stamped(MessagePriority::Low);
        gov.admit(&overdue, Some("b"), 3);
        gov.release_due(Instant::now() + RELAY_QUEUE_MAX_OVERDUE + Duration::from_secs(1));
        assert!(!gov.seen.contains(&relay_key(&overdue)), "overdue");

        // Refused room on the way back.
        let mut gov = small_queue();
        let refused = stamped(MessagePriority::Low);
        gov.admit(&refused, Some("b"), 3);
        let released = gov.take_due(Instant::now()).remove(0);
        gov.admit(&frame_with(8, MessagePriority::Critical), Some("b"), 3);
        assert!(gov.requeue(released).is_none());
        assert!(!gov.seen.contains(&relay_key(&refused)), "refused room");

        // Displaced by something more urgent.
        let mut gov = small_queue();
        let displaced = stamped(MessagePriority::Low);
        gov.admit(&displaced, Some("b"), 3);
        gov.admit(&frame_with(8, MessagePriority::Critical), Some("b"), 3);
        assert!(!gov.seen.contains(&relay_key(&displaced)), "displaced");
    }

    /// A part-sent fan-out has transmitted, so neither a full queue nor a
    /// higher-priority frame releases its id: a neighbor holds the frame, and
    /// releasing it would take the next copy on as new.
    #[test]
    fn dropping_a_part_sent_forward_leaves_its_id_suppressed() {
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 1,
                ..immediate_config()
            },
        );
        let low = frame_with(8, MessagePriority::Low);
        assert_eq!(gov.admit(&low, Some("b"), 3), RelayAdmission::Queued);
        let mut part_sent = gov.take_due(Instant::now()).remove(0);
        part_sent.owed = vec!["c".to_string()];
        let urgent = frame_with(8, MessagePriority::Critical);
        assert_eq!(gov.admit(&urgent, Some("b"), 3), RelayAdmission::Queued);

        assert!(gov.requeue(part_sent.clone()).is_none());
        assert!(
            gov.is_suppressed(&low.id.as_str()),
            "refused room on requeue"
        );

        // Room again, and this time displaced by something more urgent.
        gov.take_due(Instant::now());
        assert!(gov.requeue(part_sent).is_none());
        let another = frame_with(8, MessagePriority::Critical);
        assert_eq!(gov.admit(&another, Some("b"), 3), RelayAdmission::Queued);
        assert!(
            gov.is_suppressed(&low.id.as_str()),
            "evicted from the queue"
        );
    }

    /// An origin re-send that admission refuses leaves the id suppressed. The
    /// release used to run before the rate, hop and queue checks, so a re-send
    /// refused for the neighbour's rate left the id forgotten, and the next
    /// forwarder's echo (hop spent, never an origin re-send) was carried a
    /// second time: the storm the suppression cache exists to prevent.
    #[test]
    fn a_refused_origin_re_send_leaves_the_id_suppressed() {
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                peer_burst: 1.0,
                peer_rate_per_sec: 0.0,
                ..immediate_config()
            },
        );
        let msg = frame();
        assert_eq!(gov.admit(&msg, Some("alice"), 3), RelayAdmission::Queued);
        assert_eq!(gov.take_due(Instant::now()).len(), 1);

        assert_eq!(
            gov.admit(&msg, Some("alice"), 3),
            RelayAdmission::Rejected(RelayRejection::PeerRateLimited)
        );
        assert!(
            gov.is_suppressed(&msg.id.as_str()),
            "a refused re-send releases nothing"
        );

        let mut echoed = msg.clone();
        echoed.hop_count = echoed.hop_count.increment().unwrap();
        assert!(gov.absorb_settled_duplicate(&echoed, Some("carol")));
        assert_eq!(
            gov.admit(&echoed, Some("carol"), 3),
            RelayAdmission::Rejected(RelayRejection::AlreadySeen)
        );
        assert!(
            gov.take_due(Instant::now()).is_empty(),
            "the echo stays put"
        );
    }

    #[test]
    fn eviction_prefers_a_frame_that_has_not_yet_gone_out() {
        // A due frame is on its way to the radio this tick; taking it costs a
        // transmission that was about to happen, while the frame replacing it
        // still has to wait out its hold.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 2,
                jitter_min: Duration::from_millis(0),
                jitter_max: Duration::from_millis(0),
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..Default::default()
            },
        );

        // One low-priority frame due immediately.
        let due_now = frame_with(8, MessagePriority::Low);
        gov.admit(&due_now, Some("b"), 3);

        // A second low-priority frame that is not due for a while.
        gov.config.jitter_min = Duration::from_millis(500);
        gov.config.jitter_max = Duration::from_millis(500);
        let waiting = frame_with(8, MessagePriority::Low);
        gov.admit(&waiting, Some("b"), 3);

        // An urgent frame needs the room.
        gov.admit(&frame_with(8, MessagePriority::Critical), Some("b"), 3);

        assert_eq!(gov.counters().queue_evicted, 1);
        assert_eq!(
            gov.counters().queue_full,
            0,
            "making room is not the same as refusing"
        );
        assert!(
            gov.pending
                .iter()
                .any(|p| p.message.id.as_str() == due_now.id.as_str()),
            "the frame already due must survive"
        );
        assert!(
            !gov.pending
                .iter()
                .any(|p| p.message.id.as_str() == waiting.id.as_str()),
            "the frame still waiting is the one displaced"
        );
    }

    #[test]
    fn a_full_peer_table_keeps_the_links_that_are_spending() {
        // Clearing the table wholesale hands every neighbor a fresh burst,
        // including the noisy one the per-link limit exists to hold back.
        let mut gov = MeshRelayGovernor::with_config("relay-node", immediate_config());

        // One neighbor spends most of its allowance.
        for _ in 0..(DEFAULT_RELAY_PEER_BURST as usize - 1) {
            gov.admit(&frame(), Some("noisy"), 3);
        }

        // Fill the table with links that arrive once and go quiet.
        for i in 0..MAX_RELAY_RATE_PEERS {
            gov.admit(&frame(), Some(&format!("idle-{i}")), 3);
        }

        assert!(gov.peer_budgets.len() <= MAX_RELAY_RATE_PEERS);
        // Still tracked at all: the entry the limit exists to hold back is the
        // one it can least afford to forget, and it never sends again here, so
        // an eviction would leave it absent rather than rebuilt.
        let noisy = gov
            .peer_budgets
            .get("noisy")
            .expect("a link mid-spend must not be forgotten to make room for idle ones");
        assert!(
            noisy.frames.tokens < noisy.frames.capacity,
            "the noisy link kept its spent allowance rather than being handed a fresh burst"
        );
    }

    #[test]
    fn a_refused_frame_leaves_the_way_open_for_another_copy() {
        // A frame turned away must not be remembered as handled: the copy
        // arriving over a healthy link a moment later is the alternate path,
        // and suppressing it would blank every route through this device for
        // the whole retention window.
        let mut gov = governor();

        // Refused for having no hops left — the cheapest thing an attacker can
        // forge, since nothing authenticates the claim.
        let msg = frame_with(1, MessagePriority::Medium);
        assert_eq!(
            gov.admit(&msg, Some("hostile"), 3),
            RelayAdmission::Rejected(RelayRejection::HopLimitReached)
        );

        // The same message, arriving intact by another route.
        let mut healthy = msg.clone();
        healthy.ttl = TTL::new(8).unwrap();
        assert_eq!(
            gov.admit(&healthy, Some("good"), 3),
            RelayAdmission::Queued,
            "a refused frame must not blackhole its id"
        );
    }

    #[test]
    fn a_rate_limited_neighbor_does_not_blackhole_the_ids_it_sent() {
        let mut gov = governor();

        // Exhaust one neighbor's allowance with distinct frames.
        let mut refused = Vec::new();
        for _ in 0..200 {
            let msg = frame();
            if gov.admit(&msg, Some("noisy"), 3)
                == RelayAdmission::Rejected(RelayRejection::PeerRateLimited)
            {
                refused.push(msg);
            }
        }
        assert!(!refused.is_empty());

        // Those same messages, reaching us through someone else, must still be
        // carried.
        let victim = &refused[0];
        assert_eq!(gov.admit(victim, Some("quiet"), 3), RelayAdmission::Queued);
    }

    #[test]
    fn the_last_hop_does_not_stand_down_for_a_neighbor() {
        // Our copy is going to the recipient over a link only we are known to
        // hold. A neighbor's copy must leave it queued.
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                jitter_min: Duration::from_millis(50),
                jitter_max: Duration::from_millis(200),
                ..Default::default()
            },
        );
        let msg = frame();

        assert_eq!(gov.admit(&msg, Some("b"), 3), RelayAdmission::Queued);
        assert_eq!(
            gov.admit(&msg, Some("c"), 3),
            RelayAdmission::Rejected(RelayRejection::NarrowedByDuplicate)
        );

        assert_eq!(gov.pending_len(), 1, "the delivering copy must survive");
        assert_eq!(gov.counters().cancelled_by_duplicate, 0);
    }

    #[test]
    fn a_forward_waiting_far_past_its_turn_is_abandoned() {
        let mut gov = governor();
        gov.admit(&frame(), Some("b"), 3);

        // Long enough that other paths have carried it or the sender has
        // retransmitted; holding it would only displace newer traffic.
        let due = gov.take_due(Instant::now() + RELAY_QUEUE_MAX_OVERDUE + Duration::from_secs(1));
        assert!(due.is_empty());
        assert_eq!(gov.counters().abandoned_overdue, 1);
        assert_eq!(gov.pending_len(), 0);
    }

    #[test]
    fn a_full_queue_refuses_rather_than_growing() {
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 4,
                jitter_min: Duration::from_millis(500),
                jitter_max: Duration::from_millis(500),
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..Default::default()
            },
        );

        for _ in 0..4 {
            assert_eq!(gov.admit(&frame(), Some("b"), 3), RelayAdmission::Queued);
        }
        assert_eq!(
            gov.admit(&frame(), Some("b"), 3),
            RelayAdmission::Rejected(RelayRejection::QueueFull)
        );
        assert_eq!(gov.pending_len(), 4);
    }

    #[test]
    fn a_full_queue_still_takes_an_urgent_frame_over_a_routine_one() {
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 2,
                jitter_min: Duration::from_millis(500),
                jitter_max: Duration::from_millis(500),
                peer_rate_per_sec: 10_000.0,
                peer_burst: 10_000.0,
                ..Default::default()
            },
        );

        gov.admit(&frame_with(8, MessagePriority::Low), Some("b"), 3);
        gov.admit(&frame_with(8, MessagePriority::Low), Some("b"), 3);

        assert_eq!(
            gov.admit(&frame_with(8, MessagePriority::Critical), Some("b"), 3,),
            RelayAdmission::Queued
        );
        assert_eq!(gov.pending_len(), 2);
        assert!(gov
            .take_due(Instant::now() + Duration::from_secs(1))
            .iter()
            .any(|r| r.message.priority == MessagePriority::Critical));
    }

    #[test]
    fn a_frame_is_never_sent_back_where_it_came_from() {
        let gov = governor();
        let targets = gov.select_targets(
            [
                ("alice", 80, BLE),
                ("b", 80, BLE),
                ("c", 80, BLE),
                ("d", 80, BLE),
            ],
            &["b", "alice"], // arrival neighbor and the peer that wrote it
            "msg-1",
        );

        assert!(!targets.contains(&"b".to_string()));
        assert!(!targets.contains(&"alice".to_string()));
        assert!(targets.contains(&"c".to_string()));
        assert!(targets.contains(&"d".to_string()));
    }

    #[test]
    fn fanout_is_capped_and_stable_for_a_given_frame() {
        let gov = governor();
        // All equally good, so the tie-break is what decides — which is the
        // property under test.
        let neighbors = [
            ("n0", 70, BLE),
            ("n1", 70, BLE),
            ("n2", 70, BLE),
            ("n3", 70, BLE),
            ("n4", 70, BLE),
            ("n5", 70, BLE),
            ("n6", 70, BLE),
            ("n7", 70, BLE),
        ];

        let first = gov.select_targets(neighbors, &[], "msg-1");
        let again = gov.select_targets(neighbors, &[], "msg-1");

        assert_eq!(first.len(), DEFAULT_RELAY_FANOUT);
        assert_eq!(first, again, "a second copy must pick the same neighbors");

        // Different frames spread across different neighbors rather than
        // hammering one set.
        let other = gov.select_targets(neighbors, &[], "msg-2");
        assert_eq!(other.len(), DEFAULT_RELAY_FANOUT);
    }

    #[test]
    fn every_carrier_gets_a_slot_before_any_carrier_gets_a_second() {
        let gov = governor();
        // Four strong Bluetooth links and one unmeasured peer stream. Ranked
        // by quality alone the stream never made the fan-out.
        let neighbors = [
            ("p1", 100, BLE),
            ("p2", 100, BLE),
            ("p3", 70, BLE),
            ("p4", 70, BLE),
            ("stream", 50, TransportType::WiFiDirect),
        ];

        for id in ["msg-1", "msg-2", "msg-3", "msg-4"] {
            let targets = gov.select_targets(neighbors, &[], id);
            assert_eq!(targets.len(), DEFAULT_RELAY_FANOUT);
            assert_eq!(
                targets[1], "stream",
                "each carrier's best goes first: {targets:?}"
            );
            assert!(targets[0] == "p1" || targets[0] == "p2");
            // The same choice in the same order, one wider: a forward's
            // fan-out leaves out the neighbor it came from, an own frame's
            // has nobody to leave out.
            let own = gov.select_origination_targets(neighbors, &[], id);
            assert_eq!(own.len(), DEFAULT_RELAY_FANOUT + 1);
            assert_eq!(
                own[..DEFAULT_RELAY_FANOUT],
                targets,
                "an origination must start with what a forward chooses",
            );
        }

        // The cap still holds: with one slot the strongest link takes it.
        let single = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                fanout: 1,
                ..immediate_config()
            },
        );
        let only = single.select_targets(neighbors, &[], "msg-1");
        assert_eq!(only.len(), 1);
        assert_ne!(only[0], "stream");
    }

    #[test]
    fn a_frame_we_originated_is_not_carried_back_for_someone_else() {
        // Our own message, handed to neighbors. When a neighbor's copy reaches
        // us again we must recognize it, not take it on as third-party traffic.
        let mut gov = governor();
        let msg = frame();

        gov.mark_handled(&msg.id.as_str());

        assert_eq!(
            gov.admit(&msg, Some("b"), 3),
            RelayAdmission::Rejected(RelayRejection::AlreadySeen)
        );
    }

    #[test]
    fn the_suppression_cache_holds_a_saturated_node_for_its_full_window() {
        // Capacity has to outlast in-flight copies at the maximum rate the node
        // will accept traffic. If it did not, an id could be forgotten while
        // copies were still circulating and be forwarded a second time — by
        // every node, which is how a flood becomes a storm.
        let gov = governor();
        // Two allowances per link: its frames, and a share again for receipts.
        let max_admissions_per_sec = (1.0 + RECEIPT_ALLOWANCE_SHARE)
            * DEFAULT_RELAY_PEER_RATE_PER_SEC
            * MAX_RELAY_RATE_PEERS as f32;
        let sustained_ceiling = DEFAULT_RELAY_RATE_PER_SEC.min(max_admissions_per_sec);
        let ids_in_window = sustained_ceiling * gov.config().seen.retention.as_secs_f32();

        assert!(
            (gov.config().seen.capacity as f32) >= ids_in_window,
            "cache holds {} ids but a saturated node sees {} within the retention window",
            gov.config().seen.capacity,
            ids_in_window
        );
    }

    // ====================================================================
    // Capability bias
    // ====================================================================

    /// A governor with a real jitter window, so bias has something to shift.
    fn biased_governor() -> MeshRelayGovernor {
        MeshRelayGovernor::with_config("relay-node", MeshRelayConfig::default())
    }

    #[test]
    fn a_weak_device_always_waits_longer_than_a_capable_one() {
        // The whole mechanism: the weak device's earliest delay must be later
        // than the capable device's latest, or the two windows overlap and the
        // weak one sometimes transmits first — spending the airtime the bias
        // exists to save.
        let msg = frame();

        let mut capable = biased_governor();
        capable.set_conditions(Some(100), false, false, 30);

        let mut weak = biased_governor();
        weak.set_conditions(Some(30), false, false, 30);

        let capable_delay = capable.jitter_for(&msg.id.as_str(), 3);
        let weak_delay = weak.jitter_for(&msg.id.as_str(), 3);
        assert!(
            weak_delay > capable_delay,
            "weak waited {weak_delay:?}, capable {capable_delay:?}"
        );

        // Independent of which frame it is: the handicap shifts the window, so
        // the worst case for the weak device beats the best case for the
        // capable one on every id.
        //
        // The bound that has to clear the span is the handicap a device can
        // actually pay, not the configured ceiling. A device at the floor
        // scales to `bias_min_scale`, never to zero, so the most it ever pays
        // is `(1 - bias_min_scale) * bias_max_handicap` — mirroring
        // `jitter_for`'s expression, truncation included. Asserting the raw
        // ceiling instead would stay green while a raised min scale silently
        // let the two windows overlap.
        let span = DEFAULT_RELAY_JITTER_MAX_MS - DEFAULT_RELAY_JITTER_MIN_MS;
        let reachable_handicap_ms = ((1.0 - DEFAULT_RELAY_BIAS_MIN_SCALE)
            * DEFAULT_RELAY_BIAS_MAX_HANDICAP_MS as f32) as u64;
        assert!(
            reachable_handicap_ms >= span,
            "the reachable handicap ({reachable_handicap_ms}ms: a \
             {DEFAULT_RELAY_BIAS_MAX_HANDICAP_MS}ms ceiling scaled by 1 - \
             {DEFAULT_RELAY_BIAS_MIN_SCALE}) must cover the jitter span ({span}ms) or the two \
             windows overlap"
        );
    }

    #[test]
    fn bias_adds_a_bounded_delay_rather_than_a_multiplied_one() {
        // Bias must cost redundancy, never delivery. The jitter span already
        // grows with density, so the one shape that must not exist is a
        // handicap that grows with it too: at every density the biased device
        // waits at most one fixed handicap longer than the capable one.
        let msg = frame();
        let cap = Duration::from_millis(DEFAULT_RELAY_BIAS_MAX_HANDICAP_MS);

        for degree in [0usize, 3, 6, 30, 100, MAX_RELAY_RATE_PEERS] {
            let mut capable = biased_governor();
            capable.set_conditions(Some(100), false, false, 30);
            let mut weak = biased_governor();
            weak.set_conditions(Some(0), false, false, 30);

            let capable_delay = capable.jitter_for(&msg.id.as_str(), degree);
            let weak_delay = weak.jitter_for(&msg.id.as_str(), degree);
            assert!(weak_delay >= capable_delay, "degree {degree}");
            assert!(
                weak_delay - capable_delay <= cap,
                "at degree {degree} bias added {:?}, past its {cap:?} ceiling",
                weak_delay - capable_delay
            );
        }
    }

    #[test]
    fn a_biased_forward_still_transmits_inside_the_overdue_cutoff() {
        // Asserted over *every* possible message id by computing the worst
        // case, not by sampling one: the delay is `min + handicap + hash %
        // span`, so a sampled id passes or fails on its hash and would make
        // this a coin toss rather than a guarantee.
        //
        // Bounded to the venue-sized neighborhood this design targets (~100
        // nodes). Past roughly 155 neighbors the delay does outrun the
        // cut-off — but the density scaling alone does that at ~167 with bias
        // switched off entirely, so it is a property of the pre-existing
        // density term rather than of bias, and out of scope here.
        let config = MeshRelayConfig::default();
        let min_ms = config.jitter_min.as_millis() as u64;
        let max_ms = config.jitter_max.as_millis() as u64;
        let degree = 100usize;

        let density_scale = 1 + (degree / config.dense_degree.max(1)) as u64;
        let span = (max_ms - min_ms).saturating_mul(density_scale).max(1);
        // The full handicap, which only a device biased to the floor pays.
        let worst = Duration::from_millis(
            min_ms + config.bias_max_handicap.as_millis() as u64 + (span - 1),
        );

        assert!(
            worst < RELAY_QUEUE_MAX_OVERDUE,
            "the worst biased wait at degree {degree} is {worst:?}, past the \
             {RELAY_QUEUE_MAX_OVERDUE:?} cut-off"
        );
    }

    #[test]
    fn charging_and_eager_devices_are_not_biased_down() {
        let msg = frame();
        let mut unfed = biased_governor();
        let baseline = unfed.jitter_for(&msg.id.as_str(), 3);

        // Charging at a level that would otherwise be heavily penalised.
        let mut charging = biased_governor();
        charging.set_conditions(Some(20), true, false, 30);
        assert_eq!(charging.jitter_for(&msg.id.as_str(), 3), baseline);

        // Configured to relay eagerly, on battery.
        let mut eager = biased_governor();
        eager.set_conditions(Some(20), false, true, 30);
        assert_eq!(eager.jitter_for(&msg.id.as_str(), 3), baseline);

        // And an unfed device is treated as fully capable, matching the
        // forwarding gate's "unknown means willing".
        unfed.set_conditions(None, false, false, 30);
        assert_eq!(unfed.jitter_for(&msg.id.as_str(), 3), baseline);
    }

    #[test]
    fn a_weak_device_forwards_to_fewer_neighbors_but_never_none() {
        let neighbors: Vec<(&str, u8, TransportType)> = vec![
            ("a", 90, BLE),
            ("b", 80, BLE),
            ("c", 70, BLE),
            ("d", 60, BLE),
        ];

        let mut capable = biased_governor();
        capable.set_conditions(Some(100), false, false, 30);
        let capable_targets = capable.select_targets(neighbors.clone(), &[], "msg-1");
        assert_eq!(capable_targets.len(), DEFAULT_RELAY_FANOUT);

        let mut weak = biased_governor();
        weak.set_conditions(Some(0), false, false, 30);
        let weak_targets = weak.select_targets(neighbors, &[], "msg-1");
        assert!(
            !weak_targets.is_empty(),
            "a fan-out of zero is a silent drop, not a cheaper forward"
        );
        assert!(
            weak_targets.len() < capable_targets.len(),
            "weak fanned out to {} neighbors, capable to {}",
            weak_targets.len(),
            capable_targets.len()
        );
    }

    #[test]
    fn a_weak_device_offers_its_own_frames_to_every_neighbor_it_would_have() {
        // Bias narrows the fan-out for other people's traffic, where neighbors
        // hold copies and the sender is still retrying, so the cost is
        // redundancy. A frame this device originated has neither: the fan-out
        // *is* the delivery attempt, and because targets are chosen stably per
        // message id, a narrowed set would be the same narrowed set on every
        // retransmission — one dead-end neighbor forever instead of three
        // chances.
        let neighbors: Vec<(&str, u8, TransportType)> = vec![
            ("a", 90, BLE),
            ("b", 80, BLE),
            ("c", 70, BLE),
            ("d", 60, BLE),
        ];

        let mut weak = biased_governor();
        weak.set_conditions(Some(0), false, false, 30);

        assert!(
            weak.select_targets(neighbors.clone(), &[], "msg-1").len() < DEFAULT_RELAY_FANOUT,
            "the forwarding path must still be biased",
        );
        assert_eq!(
            weak.select_origination_targets(neighbors.clone(), &[], "msg-1")
                .len(),
            DEFAULT_RELAY_FANOUT + 1,
            "this device's own frame must reach as many neighbors as a capable device's, \
             and one more than a forward, which leaves out the neighbor it came from",
        );

        // And identical to what a fully capable device would have picked, not
        // merely as many: same neighbors, same order.
        let mut capable = biased_governor();
        capable.set_conditions(Some(100), false, false, 30);
        assert_eq!(
            weak.select_origination_targets(neighbors.clone(), &[], "msg-1"),
            capable.select_origination_targets(neighbors, &[], "msg-1"),
        );
    }

    #[test]
    fn bias_does_not_throttle_this_devices_own_traffic() {
        // Bias scales the *forwarding* share of the airtime ceiling, not the
        // ceiling. Scaling the shared bucket would slow a low-battery device's
        // own messages and acknowledgements in step with its battery, which is
        // delivery rather than redundancy — and an absent acknowledgement is
        // what makes a delivered message look lost to its sender.
        let mut capable = MeshRelayGovernor::with_config("relay-node", immediate_config());
        capable.set_conditions(Some(100), false, false, 30);
        let capable_own = (0..1000).filter(|_| capable.take_own_send_token()).count();

        let mut weak = MeshRelayGovernor::with_config("relay-node", immediate_config());
        weak.set_conditions(Some(0), false, false, 30);
        let weak_own = (0..1000).filter(|_| weak.take_own_send_token()).count();

        assert_eq!(
            weak_own, capable_own,
            "a weak device got {weak_own} of its own transmissions against a capable \
             device's {capable_own}",
        );
        assert!(capable_own > 0, "the fixture must actually grant something");
    }

    #[test]
    fn a_weak_device_transmits_less_before_hitting_its_ceiling() {
        let mut capable = MeshRelayGovernor::with_config("relay-node", immediate_config());
        capable.set_conditions(Some(100), false, false, 30);
        let capable_grants = (0..1000).filter(|_| capable.take_send_token()).count();

        let mut weak = MeshRelayGovernor::with_config("relay-node", immediate_config());
        weak.set_conditions(Some(0), false, false, 30);
        let weak_grants = (0..1000).filter(|_| weak.take_send_token()).count();

        assert!(
            weak_grants < capable_grants,
            "weak got {weak_grants} transmissions, capable {capable_grants}"
        );
        assert!(
            weak_grants > 0,
            "bias scales the budget down, it does not switch forwarding off"
        );
    }

    #[test]
    fn a_worsening_battery_does_not_mint_a_fresh_burst() {
        // `set_conditions` runs every tick, so re-sizing the bucket must keep
        // what has been spent spent. If it refilled, a device whose battery
        // oscillates around any point in the ramp would transmit without limit.
        let mut gov = MeshRelayGovernor::with_config("relay-node", immediate_config());
        gov.set_conditions(Some(100), false, false, 30);

        let first = (0..1000).filter(|_| gov.take_send_token()).count();
        assert!(first > 0);
        assert!(!gov.take_send_token(), "the budget must be spent");

        for level in [90, 100, 90, 100] {
            gov.set_conditions(Some(level), false, false, 30);
            assert!(
                !gov.take_send_token(),
                "re-sizing the budget handed back tokens that were already spent"
            );
        }
    }

    // ====================================================================
    // Activity-derived relay standing
    // ====================================================================

    /// Short windows so activity transitions are reachable without waiting a
    /// real minute; `observe_activity` takes `now`, so the clock is explicit.
    fn activity_config() -> MeshRelayConfig {
        MeshRelayConfig {
            activity_window: Duration::from_secs(10),
            activity_min_forwards: 2,
            activity_idle_windows: 2,
            ..immediate_config()
        }
    }

    #[test]
    fn carrying_traffic_is_what_makes_a_device_a_relay() {
        let mut gov = MeshRelayGovernor::with_config("relay-node", activity_config());
        let start = Instant::now();
        assert!(!gov.is_active_relay());

        // A window that carried nothing changes nothing.
        assert_eq!(gov.observe_activity(start + Duration::from_secs(11)), None);
        assert!(!gov.is_active_relay());

        // Carrying enough in one window promotes, exactly once.
        gov.record_forwarded();
        gov.record_forwarded();
        assert_eq!(
            gov.observe_activity(start + Duration::from_secs(22)),
            Some(RelayActivity::Began { forwarded: 2 })
        );
        assert!(gov.is_active_relay());

        gov.record_forwarded();
        gov.record_forwarded();
        assert_eq!(
            gov.observe_activity(start + Duration::from_secs(33)),
            None,
            "a relay that keeps carrying traffic must not re-announce"
        );
        assert!(gov.is_active_relay());
    }

    #[test]
    fn a_relay_stops_being_one_only_after_sustained_quiet() {
        // Asymmetric on purpose: one busy window promotes, several quiet ones
        // demote. A mesh with nothing to say for a window has not stopped
        // having a relay in it.
        let mut gov = MeshRelayGovernor::with_config("relay-node", activity_config());
        let start = Instant::now();

        gov.record_forwarded();
        gov.record_forwarded();
        assert!(matches!(
            gov.observe_activity(start + Duration::from_secs(11)),
            Some(RelayActivity::Began { .. })
        ));

        // One quiet window is not enough.
        assert_eq!(gov.observe_activity(start + Duration::from_secs(22)), None);
        assert!(gov.is_active_relay());

        assert_eq!(
            gov.observe_activity(start + Duration::from_secs(33)),
            Some(RelayActivity::Ceased)
        );
        assert!(!gov.is_active_relay());

        // And it stays ceased rather than re-announcing every window.
        assert_eq!(gov.observe_activity(start + Duration::from_secs(44)), None);
    }

    #[test]
    fn traffic_within_a_window_resets_the_run_of_quiet_ones() {
        let mut gov = MeshRelayGovernor::with_config("relay-node", activity_config());
        let start = Instant::now();

        gov.record_forwarded();
        gov.record_forwarded();
        assert!(matches!(
            gov.observe_activity(start + Duration::from_secs(11)),
            Some(RelayActivity::Began { .. })
        ));

        // Quiet, then busy again, then quiet: the run restarts, so the second
        // quiet window must not be the one that demotes.
        assert_eq!(gov.observe_activity(start + Duration::from_secs(22)), None);
        gov.record_forwarded();
        gov.record_forwarded();
        assert_eq!(gov.observe_activity(start + Duration::from_secs(33)), None);
        assert_eq!(gov.observe_activity(start + Duration::from_secs(44)), None);
        assert!(gov.is_active_relay(), "the quiet run restarted");

        assert_eq!(
            gov.observe_activity(start + Duration::from_secs(55)),
            Some(RelayActivity::Ceased)
        );
    }

    #[test]
    fn observing_before_a_window_has_elapsed_does_nothing() {
        let mut gov = MeshRelayGovernor::with_config("relay-node", activity_config());
        let start = Instant::now();

        gov.record_forwarded();
        gov.record_forwarded();
        assert_eq!(gov.observe_activity(start + Duration::from_secs(5)), None);
        assert!(
            !gov.is_active_relay(),
            "the window must complete before it counts"
        );

        // And the frames carried are still counted toward it.
        assert!(matches!(
            gov.observe_activity(start + Duration::from_secs(11)),
            Some(RelayActivity::Began { forwarded: 2 })
        ));
    }

    #[test]
    fn a_closing_gate_drops_the_relay_standing_at_once() {
        // Configuration or battery closing the forwarding gate stops traffic
        // immediately, so waiting out the idle windows would report a relay
        // that had already stopped being one.
        let mut gov = MeshRelayGovernor::with_config("relay-node", activity_config());
        let start = Instant::now();

        gov.record_forwarded();
        gov.record_forwarded();
        assert!(matches!(
            gov.observe_activity(start + Duration::from_secs(11)),
            Some(RelayActivity::Began { .. })
        ));

        assert!(gov.force_inactive(), "reports that the standing was held");
        assert!(!gov.is_active_relay());
        assert!(
            !gov.force_inactive(),
            "a device that was not a relay must not report a demotion"
        );

        // The window's tally went with it, so re-opening the gate starts from
        // scratch rather than promoting on stale traffic.
        assert_eq!(gov.observe_activity(start + Duration::from_secs(22)), None);
        assert!(!gov.is_active_relay());
    }

    // ====================================================================
    // Custody: the held-frame intake and the drop point
    // ====================================================================

    /// A frame carrying a deposit request, as a depositor offers it.
    fn deposit_frame() -> Message {
        let mut msg = frame();
        msg.metadata
            .insert(CUSTODY_META_KEY.to_string(), "data".to_string());
        msg
    }

    #[test]
    fn a_forwarder_strips_the_deposit_request_and_the_drop_point_keeps_it() {
        // The key is unsigned metadata outside the sealed body, so nothing
        // but this strip keeps a deposit to one hop: left in place, a two-hop
        // network deposits a frame at a custodian that never saw its sender.
        let mut gov = governor();
        let msg = deposit_frame();
        assert_eq!(gov.admit(&msg, Some("alice"), 3), RelayAdmission::Queued);

        let (due, abandoned) = gov.release_due(Instant::now());
        assert!(abandoned.is_empty());
        let relay = &due[0];
        assert!(
            !relay.message.metadata.contains_key(CUSTODY_META_KEY),
            "the copy that travels on carries no request"
        );
        assert_eq!(
            relay.custody_request.as_deref(),
            Some("data"),
            "the request is kept beside the copy, for the drop point alone"
        );
        assert_eq!(
            relay.custody_target, None,
            "an ordinary forward is not marked"
        );
        assert_eq!(
            relay.message.content, msg.content,
            "only the outer metadata is touched"
        );
    }

    #[test]
    fn an_abandoned_forward_is_handed_to_the_drop_point_with_its_id_released() {
        let mut gov = governor();
        let msg = deposit_frame();
        gov.admit(&msg, Some("alice"), 3);
        let (due, _) = gov.release_due(Instant::now());
        gov.requeue(due.into_iter().next().unwrap());

        let later = Instant::now() + RELAY_QUEUE_MAX_OVERDUE + Duration::from_millis(1);
        let (due, abandoned) = gov.release_due(later);
        assert!(due.is_empty());
        assert_eq!(
            abandoned.len(),
            1,
            "the drop point sees the abandoned forward"
        );
        assert_eq!(abandoned[0].custody_request.as_deref(), Some("data"));
        assert!(
            !gov.is_suppressed(&msg.id.as_str()),
            "released before custody judges it, so a custodian never blanks its own route"
        );
        assert_eq!(gov.counters().abandoned_overdue, 1);
    }

    #[test]
    fn the_held_intake_skips_suppression_and_hop_accounting() {
        let mut gov = governor();
        let msg = frame_with(3, MessagePriority::Medium);

        // The ordinary path has handled this id: a copy would be refused (one
        // from a neighbour; the origin's own re-send is forwarded again).
        assert_eq!(gov.admit(&msg, Some("alice"), 3), RelayAdmission::Queued);
        let (due, _) = gov.release_due(Instant::now());
        assert_eq!(due.len(), 1);
        assert_eq!(
            gov.admit(&msg, Some("carol"), 3),
            RelayAdmission::Rejected(RelayRejection::AlreadySeen)
        );

        // The held intake queues it anyway, toward one neighbor, with the hop
        // fields exactly as handed in.
        let held = due.into_iter().next().unwrap().message;
        let hop_before = held.hop_count.value();
        let ttl_before = held.ttl.value();
        gov.admit_held(held, "dave", Instant::now())
            .expect("queued");
        let (due, _) = gov.release_due(Instant::now());
        assert_eq!(due.len(), 1);
        let relay = &due[0];
        assert_eq!(relay.custody_target.as_deref(), Some("dave"));
        assert_eq!(relay.arrival_peer, None);
        assert_eq!(relay.message.hop_count.value(), hop_before, "no hop spent");
        assert_eq!(relay.message.ttl.value(), ttl_before, "no budget spent");

        // And it recorded nothing: the cache is exactly as it was.
        let seen_before = gov.seen.len();
        gov.admit_held(relay.message.clone(), "erin", Instant::now())
            .expect("queued");
        assert_eq!(gov.seen.len(), seen_before);
    }

    #[test]
    fn a_marked_forward_never_touches_the_suppression_cache() {
        let mut gov = governor();
        let msg = frame();
        // The depositor's own retransmission is legitimately handled: taken
        // on, released to the radio, and its id recorded for the window.
        gov.admit(&msg, Some("alice"), 3);
        let (due, _) = gov.release_due(Instant::now());
        assert_eq!(due.len(), 1, "transmitted");
        assert!(gov.is_suppressed(&msg.id.as_str()));

        // A held copy of the same id, abandoned: the ordinary entry stays.
        gov.admit_held(msg.clone(), "dave", Instant::now())
            .expect("queued");
        let later = Instant::now() + RELAY_QUEUE_MAX_OVERDUE + Duration::from_millis(1);
        let (_, abandoned) = gov.release_due(later);
        let held: Vec<_> = abandoned
            .iter()
            .filter(|r| r.custody_target.is_some())
            .collect();
        assert_eq!(held.len(), 1);
        assert!(
            gov.is_suppressed(&msg.id.as_str()),
            "abandoning a marked forward releases nothing"
        );
        // Nor does refusing it room on the way back.
        let counters_before = gov.counters().clone();
        let mut full = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 1,
                ..immediate_config()
            },
        );
        full.admit(&frame(), Some("alice"), 3);
        let returned = full.requeue(PendingRelay {
            message: frame(),
            arrival_peer: None,
            heard_from: Vec::new(),
            owed: Vec::new(),
            due_at: Instant::now(),
            custody_request: None,
            custody_target: Some("dave".to_string()),
        });
        assert!(returned.is_some(), "handed back to the custody store");
        assert_eq!(full.counters().queue_full, 0, "not counted as a loss");
        assert_eq!(
            gov.counters().abandoned_overdue,
            counters_before.abandoned_overdue
        );
    }

    #[test]
    fn dropping_held_forwards_leaves_the_ordinary_ones_queued() {
        let mut gov = governor();
        gov.admit(&frame(), Some("alice"), 3);
        gov.admit_held(frame(), "dave", Instant::now())
            .expect("queued");
        gov.admit_held(frame(), "erin", Instant::now())
            .expect("queued");
        assert_eq!(gov.pending_len(), 3);

        gov.drop_held();

        assert_eq!(gov.pending_len(), 1);
        let (due, _) = gov.release_due(Instant::now());
        assert_eq!(due.len(), 1);
        assert!(due[0].custody_target.is_none());
    }

    #[test]
    fn the_held_intake_still_takes_the_queue_and_the_neighbor_rate() {
        let mut gov = MeshRelayGovernor::with_config(
            "relay-node",
            MeshRelayConfig {
                queue_capacity: 1,
                peer_burst: 1.0,
                peer_rate_per_sec: 0.0001,
                ..immediate_config()
            },
        );
        let now = Instant::now();
        gov.admit_held(frame(), "dave", now)
            .expect("first one queues");
        assert_eq!(
            gov.admit_held(frame(), "erin", now).err(),
            Some(RelayRejection::QueueFull),
            "a full queue is a full queue"
        );
        let (due, _) = gov.release_due(now);
        assert_eq!(due.len(), 1);
        assert_eq!(
            gov.admit_held(frame(), "dave", now).err(),
            Some(RelayRejection::PeerRateLimited),
            "one neighbor's share is spent"
        );
        // Erin's share went with the refusal above, as it does on the
        // ordinary path; a neighbor nobody has charged still admits one.
        assert!(gov.admit_held(frame(), "frank", now).is_ok());
    }

    fn frame_for_app(app_id: &str) -> Message {
        Message::builder(
            UserId::new("alice").unwrap(),
            UserId::new("bob").unwrap(),
            AppId::new(app_id).unwrap(),
        )
        .content("hello")
        .build()
    }

    #[test]
    fn rotating_the_app_id_buys_a_neighbor_no_more_than_its_link_allows() {
        // The application id is cleartext and unsigned (R17), so any sender
        // can write a fresh one on every frame. A share keyed on it would be
        // a share a flooder mints at will; the share is the arrival link's,
        // and a new id on each frame changes nothing about how much of it
        // one neighbor gets.
        let mut gov = governor();
        let accepted = (0..200)
            .filter(|i| {
                gov.admit(&frame_for_app(&format!("app-{i}")), Some("noisy"), 3)
                    == RelayAdmission::Queued
            })
            .count();
        assert!(
            accepted <= DEFAULT_RELAY_PEER_BURST as usize + 2,
            "accepted {accepted} frames from one neighbor across 200 app ids"
        );
        assert_eq!(
            gov.admit(&frame_for_app("app-0"), Some("quiet"), 3),
            RelayAdmission::Queued,
            "a different link still gets its own share"
        );
    }

    #[test]
    fn a_frame_for_an_application_this_device_does_not_run_is_carried_unchanged() {
        // Every SDK app carries every other's traffic: that is what makes the
        // network as dense as all the installs together rather than one app's.
        // The governor's own id belongs to no application, and the frame
        // leaves with the id it arrived with.
        let mut gov = governor();
        let msg = frame_for_app("some-other-app");
        assert_eq!(gov.admit(&msg, Some("b"), 3), RelayAdmission::Queued);
        let due = gov.take_due(Instant::now());
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].message.app_id.as_str(), "some-other-app");
    }

    /// The source of `name`, a method at four spaces of indentation, up to
    /// its closing brace.
    fn method_source<'a>(source: &'a str, name: &str) -> &'a str {
        let start = source
            .find(&format!("fn {name}("))
            .unwrap_or_else(|| panic!("{name} is not in the file"));
        let end = source[start..]
            .find("\n    }\n")
            .unwrap_or_else(|| panic!("{name} has no closing brace"));
        &source[start..start + end]
    }

    #[test]
    fn the_forwarding_path_never_reads_the_application_id() {
        // The forwarding half of the carriage rule (docs/spec/wire-format.md):
        // a device carries a frame whatever application it names. The id is
        // cleartext and rewritable, so any decision taken on it is one a
        // carrier can steer, and an "only my app's frames" filter would split
        // the network into one per application. Nothing on the path reads it,
        // which is what this holds.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/protocol");
        let read = |file: &str| std::fs::read_to_string(dir.join(file)).expect(file);

        let governor = read("mesh_relay.rs");
        let governor = governor
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("the governor has a body");
        let receive = read("receive.rs");
        let custodian = read("custodian.rs");
        let custodian = custodian
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("the custodian has a body");

        let path = [
            ("mesh_relay.rs", governor),
            ("custodian.rs", custodian),
            (
                "receive.rs try_relay_message",
                method_source(&receive, "try_relay_message"),
            ),
            (
                "receive.rs flush_mesh_relays_at",
                method_source(&receive, "flush_mesh_relays_at"),
            ),
        ];
        for (name, source) in path {
            // A slice that lost its body would pass vacuously.
            assert!(
                source.contains("mesh_relay") || source.contains("MeshRelay"),
                "{name}: the guard is not reading the forwarding path"
            );
            assert!(
                !source.contains("app_id"),
                "{name} reads the application id on the forwarding path"
            );
        }

        // Custody holds third-party frames, so it is on the path too. It
        // reads the id in one place: the held frame's size, charged against
        // the byte budget, which counts the id's bytes whatever it says. A
        // second read is a decision on it, such as a per-application quota,
        // which would key on a value the depositor chooses.
        let custody = read("custody.rs");
        let custody = custody
            .split("#[cfg(test)]\nmod tests")
            .next()
            .expect("custody has a body");
        let footprint_start = custody
            .find("fn frame_footprint(")
            .expect("custody charges a held frame's size in frame_footprint");
        let footprint_len = custody[footprint_start..]
            .find("\n}\n")
            .expect("frame_footprint has a closing brace");
        let footprint = &custody[footprint_start..footprint_start + footprint_len];
        assert_eq!(
            footprint.matches("app_id").count(),
            1,
            "frame_footprint counts the application id's bytes exactly once"
        );
        assert!(
            footprint.contains("message.app_id.as_str().len()"),
            "the one read in frame_footprint is the id's length, never its value"
        );
        let outside = custody.replacen(footprint, "", 1);
        assert!(
            !outside.contains("app_id"),
            "custody.rs reads the application id outside the size accounting"
        );
    }
}
