//! A real-time link between two devices that already share a session: one
//! WebRTC connection that carries values where the newest wins and messages
//! that all arrive in order.
//!
//! Sans-I/O, like the [`Listener`](crate::Listener). The host owns the UDP
//! socket and the clock. It also carries each side's
//! [`RealtimeDescription`] to the other, and that is what the link's trust
//! rests on: the description names the certificate the other side will
//! accept, so it travels only sealed in the confirmed 1:1 session
//! (ADR 0040).
//!
//! A link has two ends. A device that talks to several peers holds one link
//! for each, and sending to all of them is the caller's loop.
//!
//! # Invariants
//!
//! - **The certificate is the identity.** Each side accepts exactly the
//!   certificate whose hash its peer sealed to it, so nothing opens the link
//!   but the two devices that exchanged descriptions. The dial code's
//!   listener cannot do this, because a page has nobody to vouch for it.
//! - **A latest value never waits behind an older one.** At most one value
//!   per key is queued. A slow network, or a long round trip, makes values
//!   fewer, never late, within the limits below.
//! - **A latest value never goes backwards.** Each carries a counter for its
//!   key, and one at or behind the newest delivered is dropped.
//! - **Neither kind waits behind the other.** When both wait they take
//!   turns, so a backlog of reliable messages slows latest values and never
//!   stops them.
//! - **A lost reliable message is resent after about a round trip.** This
//!   module resends it, not WebRTC. WebRTC waits at least a second for a
//!   lost message with little traffic behind it, and str0m has no setting
//!   for that: one key press in a hundred lost made the worst key a second
//!   late. Moving reliable messages to a reliable WebRTC channel brings
//!   that second back.
//! - **A frame outlives the round trip, and not by much.** Writes wait on
//!   what the channels hold, and that counts lost frames until SCTP drops
//!   them, so each is dropped after a lifetime. One that expires before its
//!   acknowledgement returns makes the SCTP crate flood the network, so the
//!   lifetime follows the round trip, from 150 to 650 ms.
//! - **Nothing waits inside SCTP.** A newer value cannot replace one that
//!   does. The link writes no more than the window SCTP always keeps.
//! - **A peer that goes silent ends the link within 3 seconds.** An
//!   application that forwards keys holds them down until the link ends.
//!   Only a frame on the encrypted channel shows the peer is there, so an
//!   idle side sends one every 250 ms. A packet's address shows nothing.
//! - **Nothing here is stored.** What has not arrived when the link ends is
//!   gone. A message that must survive that is an ordinary message.
//!
//! # Limits
//!
//! These are conditions on the network, not promises this module keeps.
//!
//! - **The round trip must stay under about 600 ms**, the longest lifetime,
//!   and less when packets are lost: about 300 ms at 1% loss and 100 ms at
//!   5%. Past it the SCTP crate floods the network (ADR 0040).
//! - **The network must be fast enough.** With both sides sending small values
//!   250 times a second, 45 kB/s each way keeps them within about 300 ms up to
//!   5% loss, and 20 kB/s up to 1%. Below that, values are later.
//! - **About four full frames cross per round trip**, however fast the
//!   network. More than that is replaced, not queued: keep values small.

mod pace;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use offline_protocol_core::time::{Duration, Instant};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::config::{CryptoProvider, Fingerprint};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, IceCreds, Input, Output, Rtc, RtcConfig};

use crate::dial_code::{check_host, DialCodeError};
use crate::listener::{random_alnum, ListenerError, Transmit};

use pace::Pace;

/// A link that has not opened this long after both descriptions were known
/// ends.
pub const OPEN_DEADLINE: Duration = Duration::from_secs(10);

/// The largest latest value. With its header and the layers below, it fits
/// one datagram on any network, so losing one packet loses one value.
pub const MAX_LATEST_BYTES: usize = 1024;

/// The largest reliable message, one datagram for the same reason. Anything
/// larger belongs in an ordinary message or a file.
pub const MAX_RELIABLE_BYTES: usize = 1024;

/// The most reliable bytes that may wait to be acknowledged. A message past
/// it is refused, and the link stays.
pub const MAX_RELIABLE_QUEUED_BYTES: usize = 1024 * 1024;

/// The most reliable messages that may wait, whatever their size. A key press
/// is one byte, and a million of them fitted the limit in bytes and held 65
/// MiB.
pub const MAX_RELIABLE_QUEUED: usize = 16 * 1024;

/// The largest frame: one part of the largest size behind a full header. It
/// fits one datagram below WebRTC's own limit, so nothing is split.
const MAX_FRAME_BYTES: usize = HEADER_MAX_BYTES + PART_HEADER_BYTES + 5 + MAX_LATEST_BYTES;

/// Writes wait while the frames the channels hold come to the budget,
/// counting [`FRAME_OVERHEAD_BYTES`] for each. Latest values replace each
/// other meanwhile.
///
/// The least is two full frames: enough that one is always on its way. It
/// grows from there by a full frame a round trip while writes wait and no
/// queue forms, and halves when one does ([`Pace`]). At the least alone,
/// about 2,300 bytes crossed per round trip however fast the network was, and
/// two lost frames stopped every write until they expired.
const BUDGET_MIN_BYTES: usize = 2 * MAX_FRAME_BYTES;
const BUDGET_MAX_BYTES: usize = 16 * 1024;

/// The frames' own bytes the channels may hold, whatever the budget. SCTP
/// keeps a window of at least four full packets after it repairs a loss, and
/// what is written past its window waits inside it, where a newer value
/// cannot replace it. With a budget alone, 5% loss and 2 ms each way, values
/// of 1,024 bytes came up to 112 ms late.
const WINDOW_BYTES: usize = 4 * MAX_FRAME_BYTES;

/// What a frame costs on the network beyond its own bytes: the DTLS record,
/// the SCTP packet and chunk headers, and UDP and IP. Rounded up.
///
/// The channel's count holds only the frames' own bytes. Counted alone, the
/// budget admitted about 150 frames of a few bytes, which took seconds to
/// cross a slow network.
const FRAME_OVERHEAD_BYTES: usize = 100;

/// How long a channel holds a frame before dropping it, in milliseconds, one
/// channel for each, because a channel's lifetime is fixed when it is made.
///
/// What a channel holds counts lost frames until it drops them, so a frame
/// should not live longer than it must. It must outlive the round trip: once
/// a frame expires before its acknowledgement returns, sctp-proto 0.10.8
/// sends a FORWARD TSN for every late acknowledgement, the peer answers each
/// at once, and the two feed each other. With 150 ms alone and 100 ms each
/// way, values of 8 bytes, 60 a second, made over 10,000 packets a second.
///
/// The longest stays well under a second. That is SCTP's own timer, and when
/// it fires it shrinks its window to one packet. Heartbeats then wait behind
/// what is held, and links ended as lost with both ends there.
const LIFETIMES_MS: [u16; 4] = [150, 250, 400, 650];

/// How many reliable messages may be unacknowledged on the network, and how
/// far past the next expected one a receiver holds. The acknowledgement's
/// bitmap has a bit for each but the first.
const WINDOW: u32 = 64;

/// How often ICE checks a working link. str0m's default is 3 seconds.
const CHECK_EVERY: Duration = Duration::from_millis(500);

/// A side that has written nothing for this long writes a frame with no
/// parts, so its peer hears from it.
const HEARTBEAT: Duration = Duration::from_millis(250);

/// An open link that receives no frame from its peer this long ends as lost:
/// a dozen heartbeats in a row. ICE alone took 22 seconds to notice a peer
/// that had gone, and an application that forwards keys holds them down until
/// then.
///
/// Only a frame counts, because only the peer can make one. Any packet from
/// the peer's address used to, and a peer that restarted and linked again
/// from the same port held its old link open for 15 seconds. A connection
/// check signed with the link's password is no better: one that is recorded
/// and replayed keeps a dead link open without end.
const PEER_SILENCE: Duration = Duration::from_secs(3);

// A frame is `flags(1) ‖ stamp(2)`, then what the flags name in this order,
// then parts to its end. Integers are big endian.

/// `echo(2)` follows: the last stamp received, plus the time held since.
const FLAG_ECHO: u8 = 1;
/// `expected(4) ‖ bitmap(8)` follows: the next reliable sequence expected,
/// and bit `n` says the message `n + 1` past it has arrived.
const FLAG_ACK: u8 = 2;
/// A header with every field: flags, stamp, echo and acknowledgement.
const HEADER_MAX_BYTES: usize = 17;

/// `type(1) ‖ length(2)`, before each part's body.
const PART_HEADER_BYTES: usize = 3;
/// `key(1) ‖ counter(4) ‖ value`.
const PART_LATEST: u8 = 0;
/// `sequence(4) ‖ message`.
const PART_RELIABLE: u8 = 1;

/// The unit of a stamp. It wraps after 6.5 seconds, and an open link hears
/// from its peer every 3.
const TICK: Duration = Duration::from_micros(100);

const UFRAG_CHARS: usize = 16;
const PASSWORD_CHARS: usize = 32;

/// Which side of the link this device is. The two must differ, and who
/// offered decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeRole {
    /// The device whose description was sent first.
    Offerer,
    /// The device that answered.
    Answerer,
}

/// What one side tells the other so the link can open. Carries an ICE
/// password, so it is sealed in transit and its `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct RealtimeDescription {
    /// The private or link-local address the side's socket is bound to.
    pub host: IpAddr,
    /// The socket's port.
    pub port: u16,
    /// The SHA-256 hash of the side's DTLS certificate.
    pub certhash: [u8; 32],
    /// The side's ICE username.
    pub ufrag: String,
    /// The side's ICE password.
    pub password: String,
}

impl core::fmt::Debug for RealtimeDescription {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RealtimeDescription")
            .field("host", &self.host)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl RealtimeDescription {
    /// Whether a description a peer sent can be dialled: a private address, a
    /// real port, and credentials of the shape this crate writes.
    fn check(&self) -> Result<(), RealtimeError> {
        check_host(self.host).map_err(RealtimeError::Address)?;
        let alnum = |text: &str, len: usize| {
            text.len() == len && text.bytes().all(|b| b.is_ascii_alphanumeric())
        };
        if self.port == 0
            || !alnum(&self.ufrag, UFRAG_CHARS)
            || !alnum(&self.password, PASSWORD_CHARS)
        {
            return Err(RealtimeError::Description);
        }
        Ok(())
    }
}

/// Why a link ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeEnd {
    /// This device closed it.
    Closed,
    /// The peer closed it, or stopped answering.
    Lost,
    /// It did not open in time, or the peer's certificate was not the one
    /// its description names.
    Failed,
}

/// What a link tells its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RealtimeEvent {
    /// The link is up. What was queued before this is on its way.
    Open,
    /// A value newer than any delivered for its key.
    Latest {
        /// The sender's key for the value.
        key: u8,
        /// The value.
        bytes: Vec<u8>,
    },
    /// The next reliable message.
    Reliable {
        /// The message.
        bytes: Vec<u8>,
    },
    /// The link is over. Emitted exactly once, and nothing follows it.
    Ended(RealtimeEnd),
}

/// Why a link refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RealtimeError {
    /// An address is not private or link-local.
    #[error("the address cannot be used for a real-time link: {0}")]
    Address(DialCodeError),
    /// The local socket address is not usable.
    #[error("the local socket address is not usable")]
    Socket,
    /// The peer's description is malformed.
    #[error("the peer's description is malformed")]
    Description,
    /// The peer's description was already given.
    #[error("the peer's description was already given")]
    AlreadyConnecting,
    /// No certificate or credentials could be made, or WebRTC refused its
    /// configuration.
    #[error("the link could not be set up")]
    Setup,
    /// The payload is empty or over its channel's limit.
    #[error("the payload is empty or too large")]
    Size,
    /// [`MAX_RELIABLE_QUEUED_BYTES`] or [`MAX_RELIABLE_QUEUED`] already wait.
    #[error("the reliable queue is full, and the message is refused")]
    Overflow,
    /// The link has ended.
    #[error("the link has ended")]
    Ended,
}

impl From<ListenerError> for RealtimeError {
    fn from(_: ListenerError) -> Self {
        Self::Setup
    }
}

/// One real-time link. See the module documentation.
pub struct RealtimeLink {
    rtc: Rtc,
    role: RealtimeRole,
    local: RealtimeDescription,
    /// The socket's address as bound, with the IPv6 scope the description
    /// cannot carry.
    socket: SocketAddr,
    /// One for each of [`LIFETIMES_MS`], made once the peer's description is
    /// known.
    channels: Vec<Channel>,
    deadline: Option<Instant>,
    rtc_timeout: Instant,
    open: bool,
    ended: bool,
    /// At most one value per key.
    latest: BTreeMap<u8, Vec<u8>>,
    /// The last key sent, so a busy key cannot starve the others.
    last_key: u8,
    sent: HashMap<u8, u32>,
    received: HashMap<u8, u32>,
    /// Reliable messages not yet acknowledged, in order. The first has the
    /// sequence number `reliable_base`.
    reliable: VecDeque<Unacknowledged>,
    reliable_base: u32,
    reliable_queued: usize,
    /// The next reliable message to deliver, and those that arrived ahead of
    /// it, by sequence.
    expected: u32,
    ahead: HashMap<u32, Vec<u8>>,
    /// A reliable message arrived since the last acknowledgement.
    acknowledge: bool,
    /// A frame is owed whether or not there is anything to say in it.
    heartbeat: bool,
    /// Whether a latest value goes next when both kinds wait, so that neither
    /// can hold the other back.
    latest_turn: bool,
    pace: Pace,
    /// Writes have waited for the budget since it last grew.
    limited: bool,
    /// When the stamps count from.
    epoch: Instant,
    /// The newest stamp the peer sent, and when it came.
    heard: Option<(u16, Instant)>,
    /// The last write found no room.
    full: bool,
    /// When a frame was last written.
    wrote_at: Instant,
    /// When the link ends unless a frame from the peer arrives first.
    silent_at: Instant,
    transmits: VecDeque<Transmit>,
    events: VecDeque<RealtimeEvent>,
    now: Instant,
}

/// A reliable message the peer has not acknowledged.
struct Unacknowledged {
    bytes: Vec<u8>,
    /// When it was last written, and how often.
    sent: Option<Instant>,
    writes: u32,
    /// The peer holds it, behind one that is missing.
    held: bool,
}

/// One channel, and the frames it may still hold, oldest first.
struct Channel {
    id: ChannelId,
    lifetime: Duration,
    open: bool,
    held: VecDeque<(usize, Instant)>,
    held_bytes: usize,
}

/// What a frame being written carries, to be marked as sent once it is.
enum Part {
    Reliable(usize),
    Latest(u8, u32),
}

/// The connection is over.
struct End;

impl core::fmt::Debug for RealtimeLink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RealtimeLink")
            .field("role", &self.role)
            .field("local", &self.local)
            .field("open", &self.open)
            .field("ended", &self.ended)
            .finish_non_exhaustive()
    }
}

impl RealtimeLink {
    /// A link on the socket bound to `local`, with a fresh certificate and
    /// fresh credentials. It does nothing until
    /// [`connect`](Self::connect).
    ///
    /// # Errors
    ///
    /// When `local` is not a private address with a real port, or the
    /// platform could not make a certificate or random credentials.
    pub fn new(local: SocketAddr, role: RealtimeRole, now: Instant) -> Result<Self, RealtimeError> {
        check_host(local.ip()).map_err(RealtimeError::Address)?;
        if local.port() == 0 {
            return Err(RealtimeError::Socket);
        }
        let candidate = Candidate::host(local, "udp").map_err(|_| RealtimeError::Socket)?;
        let provider: CryptoProvider = str0m::crypto::from_feature_flags();
        let cert = provider
            .dtls_provider
            .generate_certificate()
            .ok_or(RealtimeError::Setup)?;
        let description = RealtimeDescription {
            host: local.ip(),
            port: local.port(),
            certhash: provider.sha256_provider.sha256(&cert.certificate),
            ufrag: random_alnum(UFRAG_CHARS)?,
            password: random_alnum(PASSWORD_CHARS)?,
        };
        // Fingerprint verification stays on, which is str0m's default and
        // the whole of this link's authentication.
        let mut config = RtcConfig::new()
            .set_crypto_provider(Arc::new(provider))
            .set_dtls_cert(cert)
            .set_fingerprint_verification(true)
            .set_local_ice_credentials(IceCreds {
                ufrag: description.ufrag.clone(),
                pass: description.password.clone(),
            });
        config.set_max_stun_rto(CHECK_EVERY);
        let mut rtc = config.build(now);
        rtc.add_local_candidate(candidate)
            .ok_or(RealtimeError::Socket)?;
        Ok(Self {
            rtc,
            role,
            local: description,
            socket: local,
            channels: Vec::new(),
            deadline: None,
            rtc_timeout: now,
            open: false,
            ended: false,
            latest: BTreeMap::new(),
            last_key: u8::MAX,
            sent: HashMap::new(),
            received: HashMap::new(),
            reliable: VecDeque::new(),
            reliable_base: 0,
            reliable_queued: 0,
            expected: 0,
            ahead: HashMap::new(),
            acknowledge: false,
            latest_turn: false,
            heartbeat: false,
            pace: Pace::new(
                BUDGET_MIN_BYTES,
                BUDGET_MAX_BYTES,
                MAX_FRAME_BYTES + FRAME_OVERHEAD_BYTES,
                now,
            ),
            limited: false,
            epoch: now,
            heard: None,
            full: false,
            wrote_at: now,
            silent_at: now,
            transmits: VecDeque::new(),
            events: VecDeque::new(),
            now,
        })
    }

    /// What the peer needs. Seal it; it carries a password.
    pub fn description(&self) -> &RealtimeDescription {
        &self.local
    }

    /// Starts connecting to the side `peer` describes.
    ///
    /// # Errors
    ///
    /// When `peer` is malformed or not a private address, the link is
    /// already connecting, or it has ended.
    pub fn connect(
        &mut self,
        peer: &RealtimeDescription,
        now: Instant,
    ) -> Result<(), RealtimeError> {
        if self.ended {
            return Err(RealtimeError::Ended);
        }
        if !self.channels.is_empty() {
            return Err(RealtimeError::AlreadyConnecting);
        }
        peer.check()?;
        let address = on_interface(SocketAddr::new(peer.host, peer.port), self.socket);
        let remote = Candidate::host(address, "udp").map_err(|_| RealtimeError::Description)?;
        let now = self.advance(now);
        let offers = self.role == RealtimeRole::Offerer;
        self.rtc.add_remote_candidate(remote);
        let mut api = self.rtc.direct_api();
        api.set_remote_ice_credentials(IceCreds {
            ufrag: peer.ufrag.clone(),
            pass: peer.password.clone(),
        });
        api.set_ice_controlling(offers);
        api.set_remote_fingerprint(Fingerprint {
            hash_func: "sha-256".to_string(),
            bytes: peer.certhash.to_vec(),
        });
        api.start_dtls(offers).map_err(|_| RealtimeError::Setup)?;
        api.start_sctp(offers);
        for (id, lifetime) in (0..).zip(LIFETIMES_MS) {
            let id = api.create_data_channel(ChannelConfig {
                label: String::new(),
                ordered: false,
                reliability: Reliability::MaxPacketLifetime { lifetime },
                negotiated: Some(id),
                protocol: String::new(),
            });
            self.channels.push(Channel {
                id,
                lifetime: Duration::from_millis(lifetime.into()),
                open: false,
                held: VecDeque::new(),
                held_bytes: 0,
            });
        }
        self.deadline = Some(now + OPEN_DEADLINE);
        self.handle_timeout(now);
        Ok(())
    }

    /// One datagram the socket received from `source`. Ignored before
    /// [`connect`](Self::connect): nothing can authenticate it yet.
    ///
    /// Links may share a socket. Give each datagram to every link on it: one
    /// that belongs to another link is ignored. Give `source` as the socket
    /// reports it, with its IPv6 scope.
    pub fn handle_datagram(&mut self, now: Instant, source: SocketAddr, bytes: &[u8]) {
        if self.ended || self.channels.is_empty() {
            return;
        }
        // WebRTC answers a check from any address and adds it as a candidate,
        // so checking only the description let a peer that sent from a public
        // address have this device send there.
        if check_host(source.ip()).is_err() {
            return;
        }
        let now = self.advance(now);
        let Ok(receive) = Receive::new(Protocol::Udp, source, self.socket, bytes) else {
            return;
        };
        let input = Input::Receive(now, receive);
        if !self.rtc.accepts(&input) {
            return;
        }
        let fed = self.rtc.handle_input(input).is_ok();
        self.run(fed);
    }

    /// Runs the link's timers. Call it at [`next_timeout`](Self::next_timeout).
    pub fn handle_timeout(&mut self, now: Instant) {
        if self.ended || self.channels.is_empty() {
            return;
        }
        let now = self.advance(now);
        if !self.open && self.deadline.is_some_and(|at| now >= at) {
            self.end(RealtimeEnd::Failed);
            return;
        }
        if self.open && now >= self.silent_at {
            self.end(RealtimeEnd::Lost);
            return;
        }
        let fed = self.rtc.handle_input(Input::Timeout(now)).is_ok();
        self.run(fed);
    }

    /// When to call [`handle_timeout`](Self::handle_timeout) next, or `None`
    /// while there is nothing to time.
    pub fn next_timeout(&self) -> Option<Instant> {
        if self.ended || self.channels.is_empty() {
            return None;
        }
        // A resend that is due while the channel is full waits for room. Its
        // time is in the past, so reporting it would make the host call back
        // without pause. Room comes with an acknowledgement, which arrives as
        // a datagram, or when the lifetime drops what was lost, which only a
        // call to the link makes happen. Any call does: see `run`.
        let own = if !self.open {
            self.deadline
        } else if self.full {
            self.next_expiry()
        } else {
            self.next_resend()
        };
        // A heartbeat that is due and found the channel full waits for room
        // in the same way.
        let heartbeat = Some(self.wrote_at + HEARTBEAT).filter(|at| self.open && *at > self.now);
        let silent = self.open.then_some(self.silent_at);
        [own, heartbeat, silent]
            .into_iter()
            .flatten()
            .chain([self.rtc_timeout])
            .min()
    }

    /// The next datagram to send.
    pub fn poll_transmit(&mut self) -> Option<Transmit> {
        self.transmits.pop_front()
    }

    /// The next event.
    pub fn poll_event(&mut self) -> Option<RealtimeEvent> {
        self.events.pop_front()
    }

    /// Sends the current value for `key`, replacing one still waiting. It
    /// may be lost, and is never sent again: send whole state, such as a
    /// running total, not a step. Before the link opens, the newest value
    /// per key waits for it.
    ///
    /// # Errors
    ///
    /// When the value is empty or over [`MAX_LATEST_BYTES`], or the link has
    /// ended.
    pub fn send_latest(
        &mut self,
        now: Instant,
        key: u8,
        bytes: &[u8],
    ) -> Result<(), RealtimeError> {
        if self.ended {
            return Err(RealtimeError::Ended);
        }
        if bytes.is_empty() || bytes.len() > MAX_LATEST_BYTES {
            return Err(RealtimeError::Size);
        }
        self.advance(now);
        self.latest.insert(key, bytes.to_vec());
        self.run(true);
        Ok(())
    }

    /// Sends a message that arrives once and in order, for as long as the
    /// link lasts.
    ///
    /// # Errors
    ///
    /// When the message is empty or over [`MAX_RELIABLE_BYTES`], the queue is
    /// full, or the link has ended.
    pub fn send_reliable(&mut self, now: Instant, bytes: &[u8]) -> Result<(), RealtimeError> {
        if self.ended {
            return Err(RealtimeError::Ended);
        }
        if bytes.is_empty() || bytes.len() > MAX_RELIABLE_BYTES {
            return Err(RealtimeError::Size);
        }
        if self.reliable.len() >= MAX_RELIABLE_QUEUED
            || self.reliable_queued + bytes.len() > MAX_RELIABLE_QUEUED_BYTES
        {
            return Err(RealtimeError::Overflow);
        }
        // The resend timer starts here. Stamped with the last datagram's
        // time instead, every message after a quiet moment read as a slow
        // round trip, and its resend waited that much longer.
        self.advance(now);
        self.reliable_queued += bytes.len();
        self.reliable.push_back(Unacknowledged {
            bytes: bytes.to_vec(),
            sent: None,
            writes: 0,
            held: false,
        });
        self.run(true);
        Ok(())
    }

    /// Ends the link and queues what tells the peer. Send what
    /// [`poll_transmit`](Self::poll_transmit) still yields before closing the
    /// socket.
    pub fn close(&mut self) {
        self.end(RealtimeEnd::Closed);
    }

    /// Whether the link is up.
    pub fn is_open(&self) -> bool {
        self.open && !self.ended
    }

    fn advance(&mut self, now: Instant) -> Instant {
        if now > self.now {
            self.now = now;
        }
        self.now
    }

    /// Every call that moves the clock ends here, so this is where what fell
    /// due by now is done. A host's timer is always a little late, and a
    /// datagram or a send that comes first moves the clock past a deadline
    /// [`next_timeout`](Self::next_timeout) then no longer reports. With the
    /// heartbeat written only by the timer, values flowing one way kept their
    /// receiver from ever writing, and the sender ended a working link.
    fn run(&mut self, mut fed: bool) {
        if self.ended || self.channels.is_empty() {
            return;
        }
        if self.open && self.now >= self.wrote_at + HEARTBEAT {
            self.heartbeat = true;
        }
        // WebRTC drops what outlived its lifetime only when told the time.
        if fed && self.open && self.full && self.holds_expired() {
            fed = self.rtc.handle_input(Input::Timeout(self.now)).is_ok();
        }
        if !fed || self.pump().is_err() || !self.rtc.is_alive() {
            let end = if self.open {
                RealtimeEnd::Lost
            } else {
                RealtimeEnd::Failed
            };
            self.end(end);
        }
    }

    fn end(&mut self, end: RealtimeEnd) {
        if self.ended {
            return;
        }
        self.ended = true;
        self.latest.clear();
        self.reliable.clear();
        self.reliable_queued = 0;
        self.ahead.clear();
        // As in the listener: tell the peer now, or it learns only when its
        // own checks go unanswered.
        if self.open && self.rtc.is_alive() && self.rtc.close().is_ok() {
            while let Ok(output) = self.rtc.poll_output() {
                match output {
                    Output::Transmit(t) => self.transmits.push_back(Transmit {
                        destination: t.destination,
                        bytes: t.contents.to_vec(),
                    }),
                    Output::Event(_) => {}
                    Output::Timeout(_) => break,
                }
            }
        }
        self.events.push_back(RealtimeEvent::Ended(end));
    }

    /// Drains WebRTC, writes what there is room for, and drains again until
    /// a write adds nothing.
    fn pump(&mut self) -> Result<(), End> {
        loop {
            loop {
                match self.rtc.poll_output().map_err(|_| End)? {
                    Output::Timeout(at) => {
                        self.rtc_timeout = at;
                        break;
                    }
                    Output::Transmit(t) => self.transmits.push_back(Transmit {
                        destination: t.destination,
                        bytes: t.contents.to_vec(),
                    }),
                    Output::Event(event) => self.on_event(event)?,
                }
            }
            if !self.flush()? {
                return Ok(());
            }
        }
    }

    fn on_event(&mut self, event: Event) -> Result<(), End> {
        match event {
            Event::ChannelOpen(id, _) => {
                for channel in &mut self.channels {
                    channel.open |= channel.id == id;
                }
                if !self.open && self.channels.iter().all(|channel| channel.open) {
                    self.open = true;
                    // The peer opens a moment later, and by its own deadline
                    // when the handshake loses packets. It cannot write before.
                    self.silent_at = self.now + OPEN_DEADLINE;
                    self.wrote_at = self.now;
                    self.events.push_back(RealtimeEvent::Open);
                }
            }
            Event::ChannelData(data) => {
                self.silent_at = self.now + PEER_SILENCE;
                self.on_frame(&data.data);
            }
            Event::ChannelClose(_)
            | Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                return Err(End);
            }
            _ => {}
        }
        Ok(())
    }

    /// A frame with a flag this version does not know is dropped, because what
    /// follows the header cannot then be found.
    fn on_frame(&mut self, frame: &[u8]) {
        let Some((&[flags, a, b], mut rest)) = frame.split_first_chunk() else {
            return;
        };
        if flags & !(FLAG_ECHO | FLAG_ACK) != 0 {
            return;
        }
        let mut echo = None;
        if flags & FLAG_ECHO != 0 {
            let Some((bytes, after)) = rest.split_first_chunk() else {
                return;
            };
            echo = Some(u16::from_be_bytes(*bytes));
            rest = after;
        }
        let mut arrived = None;
        if flags & FLAG_ACK != 0 {
            let Some((expected, after)) = rest.split_first_chunk() else {
                return;
            };
            let Some((bitmap, after)) = after.split_first_chunk() else {
                return;
            };
            arrived = Some((u32::from_be_bytes(*expected), u64::from_be_bytes(*bitmap)));
            rest = after;
        }
        let stamp = u16::from_be_bytes([a, b]);
        // Only a stamp newer than any heard counts: as the time to echo back,
        // and as a round trip. An overtaken frame carries the echo it was
        // written with, so a frame SCTP sent again counts the time it took to
        // recover as well: at 60 ms each way and 5% loss, one sample in 25
        // read up to five times the round trip, and each looked like a queue
        // that halved the budget. Frames written together share a stamp, so
        // an equal one is no newer, and taking its arrival as the stamp's
        // would make this side's echoes too short.
        //
        // A resent frame that nothing newer overtook still measures. Sparse
        // traffic, such as reliable bursts with pauses between, can still
        // give a long sample now and then.
        let newest = self
            .heard
            .is_none_or(|(last, _)| (1..1 << 15).contains(&stamp.wrapping_sub(last)));
        if newest {
            self.heard = Some((stamp, self.now));
            if let Some(echo) = echo {
                self.on_echo(echo);
            }
        }
        if let Some((expected, bitmap)) = arrived {
            self.on_ack(expected, bitmap);
        }
        self.on_parts(rest);
    }

    /// Takes each part. One of a kind this version does not know is passed
    /// over, and so is one over its payload's limit: a peer could otherwise
    /// have this device hold a window of messages as large as SCTP will
    /// reassemble. One cut short ends the frame.
    fn on_parts(&mut self, mut rest: &[u8]) {
        while let Some((&[kind, a, b], after)) = rest.split_first_chunk() {
            let Some((body, after)) = after.split_at_checked(u16::from_be_bytes([a, b]).into())
            else {
                return;
            };
            rest = after;
            match (kind, body) {
                (PART_LATEST, [key, a, b, c, d, value @ ..]) if value.len() <= MAX_LATEST_BYTES => {
                    self.on_latest(*key, u32::from_be_bytes([*a, *b, *c, *d]), value);
                }
                (PART_RELIABLE, [a, b, c, d, message @ ..])
                    if message.len() <= MAX_RELIABLE_BYTES =>
                {
                    self.on_reliable(u32::from_be_bytes([*a, *b, *c, *d]), message);
                }
                _ => {}
            }
        }
    }

    /// Stamps count ticks and wrap.
    fn ticks(&self, at: Instant) -> u16 {
        (at.duration_since(self.epoch).as_micros() / TICK.as_micros()) as u16
    }

    /// The peer returned one of this side's stamps, moved on by how long it
    /// held it, so what is left is the time on the way.
    fn on_echo(&mut self, echo: u16) {
        let ticks = self.ticks(self.now).wrapping_sub(echo);
        // A peer's clock runs a tick ahead of ours now and then.
        let ticks = if ticks >= 1 << 15 { 0 } else { ticks };
        let round_trip = TICK * u32::from(ticks);
        if self.pace.sample(self.now, round_trip, self.limited) {
            self.limited = false;
        }
    }

    fn on_latest(&mut self, key: u8, counter: u32, value: &[u8]) {
        // Serial-number order, so a counter that wraps keeps moving forward.
        let newer = self.received.get(&key).is_none_or(|last| {
            let ahead = counter.wrapping_sub(*last);
            ahead != 0 && ahead < 1 << 31
        });
        if value.is_empty() || !newer {
            return;
        }
        self.received.insert(key, counter);
        self.events.push_back(RealtimeEvent::Latest {
            key,
            bytes: value.to_vec(),
        });
    }

    /// Delivers the next message and any that were waiting on it. One that
    /// was already delivered is acknowledged again, because its resend means
    /// the last acknowledgement was lost.
    fn on_reliable(&mut self, sequence: u32, message: &[u8]) {
        if message.is_empty() {
            return;
        }
        self.acknowledge = true;
        if sequence.wrapping_sub(self.expected) >= WINDOW {
            return;
        }
        self.ahead
            .entry(sequence)
            .or_insert_with(|| message.to_vec());
        while let Some(bytes) = self.ahead.remove(&self.expected) {
            self.events.push_back(RealtimeEvent::Reliable { bytes });
            self.expected = self.expected.wrapping_add(1);
        }
    }

    fn on_ack(&mut self, expected: u32, bitmap: u64) {
        let arrived = expected.wrapping_sub(self.reliable_base);
        // Behind the base is an old acknowledgement; past what was sent is
        // not one of ours. Messages are first written in order, so those
        // sent are the front of the queue.
        let sent = self
            .reliable
            .iter()
            .take_while(|message| message.sent.is_some())
            .count();
        if arrived > WINDOW || arrived as usize > sent {
            return;
        }
        for _ in 0..arrived {
            if let Some(message) = self.reliable.pop_front() {
                self.reliable_queued -= message.bytes.len();
            }
        }
        self.reliable_base = expected;
        for (bit, message) in self.reliable.iter_mut().skip(1).take(64).enumerate() {
            message.held |= message.sent.is_some() && bitmap >> bit & 1 == 1;
        }
    }

    fn next_resend(&self) -> Option<Instant> {
        self.reliable
            .iter()
            .take(WINDOW as usize)
            .filter(|message| !message.held)
            .filter_map(|message| Some(message.sent? + self.pace.resend_after(message.writes)))
            .min()
    }

    /// Writes frames while something waits and there is room. Returns whether
    /// anything was written.
    fn flush(&mut self) -> Result<bool, End> {
        if !self.open {
            return Ok(false);
        }
        let mut wrote = false;
        loop {
            let (body, parts, latest_turn) = self.compose();
            if parts.is_empty() && !self.acknowledge && !self.heartbeat {
                // Nothing waits, so nothing was refused: a full channel left
                // from earlier must not hide the next resend.
                self.full = false;
                return Ok(wrote);
            }
            let Some(channel) = self.room(HEADER_MAX_BYTES + body.len()) else {
                self.full = true;
                self.limited = true;
                return Ok(wrote);
            };
            self.full = false;
            self.write(channel, &body)?;
            self.latest_turn = latest_turn;
            for part in parts {
                match part {
                    Part::Reliable(index) => {
                        let message = &mut self.reliable[index];
                        message.sent = Some(self.now);
                        message.writes += 1;
                    }
                    Part::Latest(key, counter) => {
                        self.latest.remove(&key);
                        self.sent.insert(key, counter);
                        self.last_key = key;
                    }
                }
            }
            wrote = true;
        }
    }

    /// The parts of the next frame: reliable messages that are new or due
    /// again and latest values, in turn, for as long as they fit one frame.
    /// Nothing waits to be combined, so this delays nothing.
    ///
    /// The turns are the point. With every reliable message first, a backlog
    /// of them stopped latest values for as long as it took to drain, which
    /// was seconds on a slow network. Whose turn is next is returned rather
    /// than kept, because a frame that finds no room was nobody's turn.
    fn compose(&self) -> (Vec<u8>, Vec<Part>, bool) {
        let mut body = Vec::new();
        let mut parts = Vec::new();
        let mut due_from = 0;
        let mut last_key = self.last_key;
        let mut keys = 0;
        let mut latest_turn = self.latest_turn;
        loop {
            let reliable = self.due_reliable(due_from);
            let latest = (keys < self.latest.len())
                .then(|| self.latest_key_after(last_key))
                .flatten();
            let take_latest = match (reliable, latest) {
                (None, None) => break,
                (Some(_), Some(_)) => latest_turn,
                (None, Some(_)) => true,
                (Some(_), None) => false,
            };
            let mut part = Vec::new();
            let taken = if let (false, Some(index)) = (take_latest, reliable) {
                let sequence = self.reliable_base.wrapping_add(index as u32);
                part.extend_from_slice(&sequence.to_be_bytes());
                part.extend_from_slice(&self.reliable[index].bytes);
                Part::Reliable(index)
            } else if let Some(key) = latest {
                let counter = self.sent.get(&key).map_or(0, |last| last.wrapping_add(1));
                part.push(key);
                part.extend_from_slice(&counter.to_be_bytes());
                part.extend_from_slice(&self.latest[&key]);
                Part::Latest(key, counter)
            } else {
                break;
            };
            let room = MAX_FRAME_BYTES - HEADER_MAX_BYTES - body.len();
            if PART_HEADER_BYTES + part.len() > room {
                break;
            }
            let kind = match taken {
                Part::Reliable(index) => {
                    due_from = index + 1;
                    PART_RELIABLE
                }
                Part::Latest(key, _) => {
                    last_key = key;
                    keys += 1;
                    PART_LATEST
                }
            };
            body.push(kind);
            body.extend_from_slice(&(part.len() as u16).to_be_bytes());
            body.append(&mut part);
            parts.push(taken);
            latest_turn = !take_latest;
        }
        (body, parts, latest_turn)
    }

    /// The first reliable message in the window, from `from` on, that is new
    /// or due again.
    fn due_reliable(&self, from: usize) -> Option<usize> {
        let due = |message: &Unacknowledged| {
            !message.held
                && message
                    .sent
                    .is_none_or(|sent| self.now >= sent + self.pace.resend_after(message.writes))
        };
        let window = self.reliable.iter().take(WINDOW as usize);
        let mut due_at = window.enumerate().skip(from).filter(|(_, m)| due(m));
        due_at.next().map(|(index, _)| index)
    }

    /// The next key after `last` that has a value waiting, so a busy key
    /// cannot starve the others.
    fn latest_key_after(&self, last: u8) -> Option<u8> {
        self.latest
            .range(last.wrapping_add(1)..)
            .next()
            .or_else(|| self.latest.iter().next())
            .map(|(key, _)| *key)
    }

    /// The channel the next frame, of at most `size` bytes, goes on, or `None`
    /// while there is no room for it.
    ///
    /// Which frames a channel still holds is not reported, only their bytes,
    /// so the oldest written are taken to have left first. A lost frame that
    /// leaves after later ones is miscounted by its size until it expires.
    fn room(&mut self, size: usize) -> Option<usize> {
        let mut held = 0;
        let mut frames = 0;
        for channel in &mut self.channels {
            let buffered = match self.rtc.channel(channel.id) {
                Some(mut open) => open.buffered_amount(),
                None => 0,
            };
            while channel.held_bytes > buffered {
                match channel.held.pop_front() {
                    Some((size, _)) => channel.held_bytes -= size,
                    None => channel.held_bytes = 0,
                }
            }
            held += buffered;
            frames += channel.held.len();
        }
        let charged = held + frames * FRAME_OVERHEAD_BYTES;
        if charged >= self.pace.budget() || held + size > WINDOW_BYTES {
            return None;
        }
        // Before anything is measured the longest is the safe choice.
        let longest = self.channels.len() - 1;
        let needed = self.pace.lifetime().unwrap_or(Duration::MAX);
        let fits = self.channels.iter().position(|c| c.lifetime >= needed);
        Some(fits.unwrap_or(longest))
    }

    /// Writes one frame with `body` on the channel at `index`, and the
    /// acknowledgement if one is owed.
    fn write(&mut self, index: usize, body: &[u8]) -> Result<(), End> {
        let mut flags = 0;
        let mut frame = vec![0];
        frame.extend_from_slice(&self.ticks(self.now).to_be_bytes());
        if let Some((stamp, at)) = self.heard {
            flags |= FLAG_ECHO;
            let held = self.ticks(self.now).wrapping_sub(self.ticks(at));
            frame.extend_from_slice(&stamp.wrapping_add(held).to_be_bytes());
        }
        if self.acknowledge {
            flags |= FLAG_ACK;
            let expected = self.expected;
            let bitmap = self.ahead.keys().fold(0u64, |bits, sequence| {
                bits | 1 << (sequence.wrapping_sub(expected) - 1)
            });
            frame.extend_from_slice(&expected.to_be_bytes());
            frame.extend_from_slice(&bitmap.to_be_bytes());
        }
        frame[0] = flags;
        frame.extend_from_slice(body);
        let channel = &mut self.channels[index];
        let mut open = self.rtc.channel(channel.id).ok_or(End)?;
        // Refused only past str0m's limit of 128 KiB, eight times the most
        // the budget allows.
        if !open.write(true, &frame).map_err(|_| End)? {
            return Err(End);
        }
        channel.held.push_back((frame.len(), self.now));
        channel.held_bytes += frame.len();
        self.wrote_at = self.now;
        self.acknowledge = false;
        self.heartbeat = false;
        Ok(())
    }

    /// When each frame the channels may still hold expires.
    fn expiries(&self) -> impl Iterator<Item = Instant> + '_ {
        self.channels.iter().flat_map(|channel| {
            let expires = channel.lifetime + Duration::from_millis(1);
            channel.held.iter().map(move |(_, at)| *at + expires)
        })
    }

    fn holds_expired(&self) -> bool {
        self.expiries().any(|at| at <= self.now)
    }

    fn next_expiry(&self) -> Option<Instant> {
        self.expiries().filter(|at| *at > self.now).min()
    }
}

/// A link-local IPv6 peer is reached through this device's own interface,
/// which only the local socket's scope names. A description cannot carry a
/// scope, because the peer's interface numbers mean nothing here, and without
/// one the peer's datagrams never matched its candidate.
fn on_interface(peer: SocketAddr, socket: SocketAddr) -> SocketAddr {
    match (peer, socket) {
        (SocketAddr::V6(mut peer), SocketAddr::V6(socket))
            if peer.ip().segments()[0] & 0xffc0 == 0xfe80 =>
        {
            peer.set_scope_id(socket.scope_id());
            SocketAddr::V6(peer)
        }
        _ => peer,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn link() -> RealtimeLink {
        let local = "192.168.1.10:40000".parse().unwrap();
        RealtimeLink::new(local, RealtimeRole::Answerer, Instant::now()).unwrap()
    }

    fn framed(kind: u8, sequence: u32, payload: &[u8]) -> Vec<u8> {
        let mut body = if kind == PART_LATEST { vec![0] } else { vec![] };
        body.extend_from_slice(&sequence.to_be_bytes());
        body.extend_from_slice(payload);
        let mut frame = vec![0, 0, 0, kind];
        frame.extend_from_slice(&(body.len() as u16).to_be_bytes());
        frame.extend_from_slice(&body);
        frame
    }

    /// A frame is only ever this large from a peer that ignores the limits,
    /// and none can make this device hold more than they allow.
    #[test]
    fn a_frame_over_its_limit_is_dropped() {
        for (kind, limit) in [
            (PART_LATEST, MAX_LATEST_BYTES),
            (PART_RELIABLE, MAX_RELIABLE_BYTES),
        ] {
            let mut link = link();
            link.on_frame(&framed(kind, 0, &vec![1; limit + 1]));
            assert_eq!(link.poll_event(), None);
            assert!(link.ahead.is_empty() && !link.acknowledge);
            link.on_frame(&framed(kind, 0, &vec![1; limit]));
            assert!(link.poll_event().is_some());
        }
    }

    /// A message held ahead of a gap is keyed by its sequence, so delivery
    /// across the wrap of the counter keeps its order.
    #[test]
    fn reliable_messages_are_delivered_in_order_across_the_wrap() {
        let mut link = link();
        link.expected = u32::MAX - 1;
        for sequence in [u32::MAX, 0, u32::MAX - 1] {
            let low = sequence.to_be_bytes()[3];
            link.on_frame(&framed(PART_RELIABLE, sequence, &[low]));
        }
        let delivered: Vec<_> = core::iter::from_fn(|| link.poll_event()).collect();
        let expected: Vec<_> = [u32::MAX - 1, u32::MAX, 0]
            .map(|sequence| RealtimeEvent::Reliable {
                bytes: vec![sequence.to_be_bytes()[3]],
            })
            .to_vec();
        assert_eq!(delivered, expected);
        assert_eq!(link.expected, 1);
    }

    /// A frame SCTP sent again arrives after a newer one, or after one
    /// written with it, with an echo as old as the frame. It must not count
    /// as a round trip, nor move when this side heard the stamp.
    #[test]
    fn an_overtaken_frame_does_not_measure_the_round_trip() {
        let mut link = link();
        let echoed = |stamp: u16, echo: u16| {
            let mut frame = vec![FLAG_ECHO];
            frame.extend_from_slice(&stamp.to_be_bytes());
            frame.extend_from_slice(&echo.to_be_bytes());
            frame
        };
        let start = link.now;
        link.now = start + TICK * 100;
        link.on_frame(&echoed(10, 0));
        let measured = link.pace.resend_after(1);
        // The older frame, resent, arrives 500 ms later with its old echo.
        link.now = start + Duration::from_millis(510);
        link.on_frame(&echoed(9, 0));
        assert_eq!(link.pace.resend_after(1), measured);
        link.on_frame(&echoed(10, 0));
        assert_eq!(link.pace.resend_after(1), measured);
        assert_eq!(link.heard, Some((10, start + TICK * 100)));
        // A newer one still measures.
        link.on_frame(&echoed(11, link.ticks(link.now) - 100));
        assert_ne!(link.pace.resend_after(1), measured);
    }

    /// What a later version adds is passed over where it can be, and nothing
    /// a peer writes makes this device panic.
    #[test]
    fn unknown_and_broken_frames_are_passed_over() {
        let mut link = link();
        let known = framed(PART_RELIABLE, 0, b"a");
        let mut unknown_part = vec![0, 0, 0, 9, 0, 2, 7, 7];
        unknown_part.extend_from_slice(&known[3..]);
        link.on_frame(&unknown_part);
        assert!(link.poll_event().is_some());
        let mut unknown_flag = framed(PART_RELIABLE, 1, b"b");
        unknown_flag[0] = 0x80;
        link.on_frame(&unknown_flag);
        assert_eq!(link.poll_event(), None);

        let mut full = vec![FLAG_ECHO | FLAG_ACK];
        full.extend_from_slice(&[0; 16]);
        full.extend_from_slice(&framed(PART_RELIABLE, 1, b"b")[3..]);
        for cut in 0..full.len() {
            link.on_frame(&full[..cut]);
            assert_eq!(link.poll_event(), None, "cut at {cut}");
        }
        link.on_frame(&full);
        assert!(link.poll_event().is_some());
    }
}
