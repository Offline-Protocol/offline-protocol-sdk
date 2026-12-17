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
//! - **A lost frame holds the link back for at most 150 ms**, the
//!   channel's frame lifetime. Writes wait on what the channel holds, and
//!   that counts lost frames until SCTP drops them. Without a lifetime it
//!   dropped them after its own one-second timer, and the whole link waited
//!   with them.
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
//! - **The round trip, with the link's own queue, must stay well under the
//!   frame lifetime of 150 ms.** Past it, the SCTP crate floods the network
//!   with thousands of small packets a second (ADR 0040). On a slow network
//!   that loses packets, the queue alone gets there.
//! - **The network must be fast enough for the delay.** Both sides sending,
//!   with loss, stay on time on about 90 kB/s each way up to 20 ms each way
//!   and 150 kB/s up to 40 ms. Values flowing one way with no loss need
//!   about 15 kB/s. Below that, values are late.
//! - **About 2,300 bytes cross per round trip**, however fast the network.
//!   More values than that are replaced, not queued.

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

/// Writes wait while the channel holds this much, counting
/// [`FRAME_OVERHEAD_BYTES`] for each frame. Latest values replace each other
/// meanwhile. Two full frames: enough that one is always on its way, too
/// little to build a delay.
const HIGH_WATER_BYTES: usize = 2 * (MAX_LATEST_BYTES + LATEST_HEADER_BYTES);

/// What a frame costs on the network beyond its own bytes: the DTLS record,
/// the SCTP packet and chunk headers, and UDP and IP. Rounded up.
///
/// The channel's count holds only the frames' own bytes. Counted alone, the
/// budget admitted about 150 frames of a few bytes, which take longer than
/// [`FRAME_LIFETIME`] to cross a slow network. The lifetime then dropped them
/// from the count while they were still queued on the way, the budget let
/// more in, and the queue grew: values of 8 bytes, 250 a second, on a
/// network of 20 kB/s arrived 9 seconds late after half a minute.
///
/// The budget must also cross the network within [`FRAME_LIFETIME`] for the
/// same reason. Two full frames with this overhead are about 2,300 bytes,
/// which sets the slowest network the link keeps on time at about 15 kB/s
/// for values flowing one way with no loss. With both sides sending and
/// loss, small frames build a queue that lengthens the round trip until the
/// lifetime runs out before acknowledgements return, and the floor rises
/// with the delay: about 90 kB/s up to 20 ms each way (ADR 0040). Below it,
/// values are as late as the network's own queue is deep.
const FRAME_OVERHEAD_BYTES: usize = 100;

/// How long the channel holds a frame before dropping it, in milliseconds.
///
/// What the channel holds counts lost frames until it drops them, and the
/// writes wait on that count. With a limit on resends instead of a lifetime,
/// SCTP dropped a lost frame only when later traffic showed the gap or its
/// own timer fired, after at least a second. Two lost frames of 1,024 bytes
/// then stopped every write, so nothing showed the gap and the whole link
/// waited the second. A lifetime drops them on time with no traffic at all.
///
/// It must exceed the round trip of any network the link is used on, not
/// only the one-way delay. A frame dropped too early is a latest value lost,
/// or a reliable message this module sends again. Worse, once a frame expires
/// before its acknowledgement can return, sctp-proto 0.10.8 sends a FORWARD
/// TSN for every late acknowledgement, and the peer answers each with an
/// immediate acknowledgement. The two feed each other: with 84 ms each way
/// and no loss, values of 8 bytes, 60 a second both ways, made about 6,800
/// packets a second per side, against 94 at 60 ms. The round trip that counts
/// includes the queue the link builds on a slow network. The
/// fix belongs in sctp-proto (repeat a FORWARD TSN for the same point only
/// after a pause), and nothing above str0m can see those packets.
const FRAME_LIFETIME_MS: u16 = 150;
const FRAME_LIFETIME: Duration = Duration::from_millis(FRAME_LIFETIME_MS as u64);

/// How many reliable messages may be unacknowledged on the network, and how
/// far past the next expected one a receiver holds. The acknowledgement's
/// bitmap has a bit for each but the first.
const WINDOW: u32 = 64;

/// The bounds on the wait before a resend, and the wait before the first
/// round trip is measured.
const RESEND_MIN: Duration = Duration::from_millis(20);
const RESEND_MAX: Duration = Duration::from_millis(500);
const RESEND_INITIAL: Duration = Duration::from_millis(100);

/// The most times the wait before a resend doubles: 20 ms becomes 640 ms,
/// past [`RESEND_MAX`].
const MAX_DOUBLINGS: u32 = 5;

/// How often ICE checks a working link. str0m's default is 3 seconds.
const CHECK_EVERY: Duration = Duration::from_millis(500);

/// A side that has written nothing for this long writes an acknowledgement,
/// so its peer hears from it.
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

/// `FRAME_LATEST ‖ key(1) ‖ counter(4) ‖ value`. Integers are big endian.
const FRAME_LATEST: u8 = 0;
/// `FRAME_RELIABLE ‖ sequence(4) ‖ message`.
const FRAME_RELIABLE: u8 = 1;
/// `FRAME_ACK ‖ next expected sequence(4) ‖ bitmap(8)`. Bit `n` says the
/// message `n + 1` past the expected one has arrived.
const FRAME_ACK: u8 = 2;
const LATEST_HEADER_BYTES: usize = 6;

/// The negotiated channel every frame runs on, unordered and dropped after
/// [`FRAME_LIFETIME_MS`].
const CHANNEL: u16 = 0;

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
    /// [`MAX_RELIABLE_QUEUED_BYTES`] already wait.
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
    /// Set once the peer's description is known.
    channel: Option<ChannelId>,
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
    /// The smoothed round trip and how much it varies, from messages sent
    /// once (RFC 6298).
    round_trip: Option<Duration>,
    variation: Duration,
    /// How many times the wait before a resend has doubled since the last
    /// round trip was measured. New messages wait that long too: without it,
    /// a round trip that grew past the wait had every message sent twice, and
    /// a message sent twice cannot measure the round trip that would end it.
    backoff: u32,
    /// The next reliable message to deliver, and those that arrived ahead of
    /// it, by sequence.
    expected: u32,
    ahead: HashMap<u32, Vec<u8>>,
    acknowledge: bool,
    /// Whether a latest value goes next when both kinds wait, so that neither
    /// can hold the other back.
    latest_turn: bool,
    /// The size of each frame the channel may still hold, oldest first, and
    /// their sum. See [`FRAME_OVERHEAD_BYTES`].
    held: VecDeque<usize>,
    held_bytes: usize,
    /// The channel refused the last write because it was full.
    full: bool,
    /// When a frame was last written. Every frame written by then is
    /// delivered or dropped [`FRAME_LIFETIME`] later.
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
            channel: None,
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
            round_trip: None,
            variation: Duration::ZERO,
            backoff: 0,
            expected: 0,
            ahead: HashMap::new(),
            acknowledge: false,
            latest_turn: false,
            held: VecDeque::new(),
            held_bytes: 0,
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
        if self.channel.is_some() {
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
        self.channel = Some(api.create_data_channel(ChannelConfig {
            label: String::new(),
            ordered: false,
            reliability: Reliability::MaxPacketLifetime {
                lifetime: FRAME_LIFETIME_MS,
            },
            negotiated: Some(CHANNEL),
            protocol: String::new(),
        }));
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
        if self.ended || self.channel.is_none() {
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
        if self.ended || self.channel.is_none() {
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
        if self.ended || self.channel.is_none() {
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
            let dropped = self.wrote_at + FRAME_LIFETIME + Duration::from_millis(1);
            Some(dropped).filter(|at| *at > self.now)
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
        if self.reliable_queued + bytes.len() > MAX_RELIABLE_QUEUED_BYTES {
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
        if self.ended || self.channel.is_none() {
            return;
        }
        if self.open && self.now >= self.wrote_at + HEARTBEAT {
            self.acknowledge = true;
        }
        // WebRTC drops what outlived its lifetime only when told the time.
        if fed && self.open && self.full && self.now > self.wrote_at + FRAME_LIFETIME {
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
            Event::ChannelOpen(id, _) if Some(id) == self.channel => {
                self.open = true;
                // The peer opens a moment later, and by its own deadline
                // when the handshake loses packets. It cannot write before.
                self.silent_at = self.now + OPEN_DEADLINE;
                self.wrote_at = self.now;
                self.events.push_back(RealtimeEvent::Open);
            }
            Event::ChannelData(data) if Some(data.id) == self.channel => {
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

    /// A frame of a kind this version does not know is dropped, and so is one
    /// over its payload's limit: a peer could otherwise have this device hold
    /// a window of messages as large as SCTP will reassemble.
    fn on_frame(&mut self, frame: &[u8]) {
        match frame {
            [FRAME_LATEST, key, a, b, c, d, value @ ..] if value.len() <= MAX_LATEST_BYTES => {
                self.on_latest(*key, u32::from_be_bytes([*a, *b, *c, *d]), value);
            }
            [FRAME_RELIABLE, a, b, c, d, message @ ..] if message.len() <= MAX_RELIABLE_BYTES => {
                self.on_reliable(u32::from_be_bytes([*a, *b, *c, *d]), message);
            }
            [FRAME_ACK, a, b, c, d, bitmap @ ..] => {
                if let Ok(bitmap) = bitmap.try_into() {
                    let expected = u32::from_be_bytes([*a, *b, *c, *d]);
                    self.on_ack(expected, u64::from_be_bytes(bitmap));
                }
            }
            _ => {}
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
                self.measure(&message);
            }
        }
        self.reliable_base = expected;
        for (bit, message) in self.reliable.iter_mut().skip(1).take(64).enumerate() {
            message.held |= message.sent.is_some() && bitmap >> bit & 1 == 1;
        }
    }

    /// Takes a round trip from a message written once. One written again
    /// cannot say which copy was acknowledged.
    fn measure(&mut self, message: &Unacknowledged) {
        let (Some(sent), 1, false) = (message.sent, message.writes, message.held) else {
            return;
        };
        let sample = self.now.duration_since(sent);
        match self.round_trip {
            Some(smoothed) => {
                let error = smoothed.abs_diff(sample);
                self.variation = (self.variation * 3 + error) / 4;
                self.round_trip = Some((smoothed * 7 + sample) / 8);
            }
            None => {
                self.variation = sample / 2;
                self.round_trip = Some(sample);
            }
        }
        self.backoff = 0;
    }

    /// How long an unacknowledged message waits before write `writes + 1`:
    /// the smoothed round trip and four times its variation, doubled for each
    /// earlier write of this message or for each resend since the round trip
    /// was last measured, whichever is more.
    fn resend_after(&self, writes: u32) -> Duration {
        let base = self
            .round_trip
            .map_or(RESEND_INITIAL, |smoothed| smoothed + self.variation * 4)
            .clamp(RESEND_MIN, RESEND_MAX);
        let doublings = writes
            .saturating_sub(1)
            .max(self.backoff)
            .min(MAX_DOUBLINGS);
        (base * (1 << doublings)).min(RESEND_MAX)
    }

    fn next_resend(&self) -> Option<Instant> {
        self.reliable
            .iter()
            .take(WINDOW as usize)
            .filter(|message| !message.held)
            .filter_map(|message| Some(message.sent? + self.resend_after(message.writes)))
            .min()
    }

    /// Writes what the channel takes: the acknowledgement, then reliable
    /// messages that are new or due again and latest values in turn. Returns
    /// whether anything was written.
    ///
    /// The turns are the point. With every reliable message first, a backlog
    /// of them stopped latest values for as long as it took to drain, which
    /// was seconds on a slow network.
    fn flush(&mut self) -> Result<bool, End> {
        let Some(id) = self.channel.filter(|_| self.open) else {
            return Ok(false);
        };
        let mut wrote = false;
        if self.acknowledge {
            let expected = self.expected;
            let bitmap = self.ahead.keys().fold(0u64, |bits, sequence| {
                bits | 1 << (sequence.wrapping_sub(expected) - 1)
            });
            let mut framed = vec![FRAME_ACK];
            framed.extend_from_slice(&expected.to_be_bytes());
            framed.extend_from_slice(&bitmap.to_be_bytes());
            if !self.write(id, &framed)? {
                return Ok(false);
            }
            self.acknowledge = false;
            wrote = true;
        }
        let mut resent = false;
        loop {
            let reliable = self.due_reliable();
            let latest = self.next_latest_key();
            let take_latest = match (reliable, latest) {
                (None, None) => {
                    // Nothing waits, so nothing was refused: a full channel
                    // left from earlier must not hide the next resend.
                    self.full = false;
                    return Ok(wrote);
                }
                (Some(_), Some(_)) => self.latest_turn,
                (None, Some(_)) => true,
                (Some(_), None) => false,
            };
            if let (false, Some(index)) = (take_latest, reliable) {
                let message = &self.reliable[index];
                let again = message.writes > 0;
                let sequence = self.reliable_base.wrapping_add(index as u32);
                let mut framed = vec![FRAME_RELIABLE];
                framed.extend_from_slice(&sequence.to_be_bytes());
                framed.extend_from_slice(&message.bytes);
                if !self.write(id, &framed)? {
                    return Ok(wrote);
                }
                let message = &mut self.reliable[index];
                message.sent = Some(self.now);
                message.writes += 1;
                // One doubling for each round of resends, not one per message
                // resent in it.
                if again && !resent {
                    resent = true;
                    self.backoff = (self.backoff + 1).min(MAX_DOUBLINGS);
                }
            } else if let Some(key) = latest {
                let counter = self.sent.get(&key).map_or(0, |last| last.wrapping_add(1));
                let mut framed = vec![FRAME_LATEST, key];
                framed.extend_from_slice(&counter.to_be_bytes());
                framed.extend_from_slice(&self.latest[&key]);
                if !self.write(id, &framed)? {
                    return Ok(wrote);
                }
                self.latest.remove(&key);
                self.sent.insert(key, counter);
                self.last_key = key;
            }
            self.latest_turn = !take_latest;
            wrote = true;
        }
    }

    /// The first reliable message in the window that is new or due again.
    fn due_reliable(&self) -> Option<usize> {
        self.reliable
            .iter()
            .take(WINDOW as usize)
            .position(|message| {
                !message.held
                    && message
                        .sent
                        .is_none_or(|sent| self.now >= sent + self.resend_after(message.writes))
            })
    }

    /// The key after the last one sent that has a value waiting, so a busy
    /// key cannot starve the others.
    fn next_latest_key(&self) -> Option<u8> {
        self.latest
            .range(self.last_key.wrapping_add(1)..)
            .next()
            .or_else(|| self.latest.iter().next())
            .map(|(key, _)| *key)
    }

    /// Writes one frame, or returns `false` when the channel is full.
    ///
    /// Which frames the channel still holds is not reported, only their
    /// bytes, so the oldest written are taken to have left first. A lost
    /// frame that leaves after later ones is miscounted by its size until it
    /// expires, which is at most [`FRAME_LIFETIME`].
    fn write(&mut self, id: ChannelId, framed: &[u8]) -> Result<bool, End> {
        let Some(mut channel) = self.rtc.channel(id) else {
            return Ok(false);
        };
        let buffered = channel.buffered_amount();
        while self.held_bytes > buffered {
            match self.held.pop_front() {
                Some(size) => self.held_bytes -= size,
                None => self.held_bytes = 0,
            }
        }
        let charged = buffered + self.held.len() * FRAME_OVERHEAD_BYTES;
        self.full = charged >= HIGH_WATER_BYTES || !channel.write(true, framed).map_err(|_| End)?;
        if !self.full {
            self.wrote_at = self.now;
            self.held.push_back(framed.len());
            self.held_bytes += framed.len();
        }
        Ok(!self.full)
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

    fn framed(kind: u8, len: usize) -> Vec<u8> {
        let mut frame = vec![kind, 0, 0, 0, 0, 0];
        frame.truncate(if kind == FRAME_LATEST { 6 } else { 5 });
        frame.resize(frame.len() + len, 1);
        frame
    }

    /// A frame is only ever this large from a peer that ignores the limits,
    /// and none can make this device hold more than they allow.
    #[test]
    fn a_frame_over_its_limit_is_dropped() {
        for (kind, limit) in [
            (FRAME_LATEST, MAX_LATEST_BYTES),
            (FRAME_RELIABLE, MAX_RELIABLE_BYTES),
        ] {
            let mut link = link();
            link.on_frame(&framed(kind, limit + 1));
            assert_eq!(link.poll_event(), None);
            assert!(link.ahead.is_empty() && !link.acknowledge);
            link.on_frame(&framed(kind, limit));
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
            let mut frame = vec![FRAME_RELIABLE];
            frame.extend_from_slice(&sequence.to_be_bytes());
            frame.push(sequence.to_be_bytes()[3]);
            link.on_frame(&frame);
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
}
