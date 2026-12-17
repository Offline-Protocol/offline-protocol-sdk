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
//!   per key is queued. A slow network makes values fewer, never late.
//! - **A latest value never goes backwards.** Each carries a counter for its
//!   key, and one at or behind the newest delivered is dropped.
//! - **A lost reliable message is resent in about two round trips.** This
//!   module resends it, not WebRTC. WebRTC waits at least a second for a
//!   lost message with little traffic behind it, and str0m has no setting
//!   for that: one key press in a hundred lost made the worst key a second
//!   late. Moving reliable messages to a reliable WebRTC channel brings
//!   that second back.
//! - **Nothing here is stored.** What has not arrived when the link ends is
//!   gone. A message that must survive that is an ordinary message.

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

/// Writes wait while the channel holds this much. Latest values replace each
/// other meanwhile. Two full frames: enough that one is always on its way,
/// too little to build a delay.
const HIGH_WATER_BYTES: usize = 2 * (MAX_LATEST_BYTES + LATEST_HEADER_BYTES);

/// How many reliable messages may be unacknowledged on the network, and how
/// far past the next expected one a receiver holds. The acknowledgement's
/// bitmap has a bit for each but the first.
const WINDOW: u32 = 64;

/// The bounds on the wait before a resend, and the wait before the first
/// round trip is measured.
const RESEND_MIN: Duration = Duration::from_millis(20);
const RESEND_MAX: Duration = Duration::from_millis(500);
const RESEND_INITIAL: Duration = Duration::from_millis(100);

/// `FRAME_LATEST ‖ key(1) ‖ counter(4) ‖ value`. Integers are big endian.
const FRAME_LATEST: u8 = 0;
/// `FRAME_RELIABLE ‖ sequence(4) ‖ message`.
const FRAME_RELIABLE: u8 = 1;
/// `FRAME_ACK ‖ next expected sequence(4) ‖ bitmap(8)`. Bit `n` says the
/// message `n + 1` past the expected one has arrived.
const FRAME_ACK: u8 = 2;
const LATEST_HEADER_BYTES: usize = 6;

/// The negotiated channel every frame runs on, unordered and never resent by
/// WebRTC.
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
    /// The smoothed round trip, from messages sent once.
    round_trip: Option<Duration>,
    /// The next reliable message to deliver, and those that arrived ahead of
    /// it, by how far ahead.
    expected: u32,
    ahead: BTreeMap<u32, Vec<u8>>,
    acknowledge: bool,
    /// The channel refused the last write because it was full.
    full: bool,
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
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(provider))
            .set_dtls_cert(cert)
            .set_fingerprint_verification(true)
            .set_local_ice_credentials(IceCreds {
                ufrag: description.ufrag.clone(),
                pass: description.password.clone(),
            })
            .build(now);
        rtc.add_local_candidate(candidate)
            .ok_or(RealtimeError::Socket)?;
        Ok(Self {
            rtc,
            role,
            local: description,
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
            expected: 0,
            ahead: BTreeMap::new(),
            acknowledge: false,
            full: false,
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
        let remote = Candidate::host(SocketAddr::new(peer.host, peer.port), "udp")
            .map_err(|_| RealtimeError::Description)?;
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
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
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
    /// that belongs to another link is ignored.
    pub fn handle_datagram(&mut self, now: Instant, source: SocketAddr, bytes: &[u8]) {
        if self.ended || self.channel.is_none() {
            return;
        }
        let now = self.advance(now);
        let local = SocketAddr::new(self.local.host, self.local.port);
        let Ok(receive) = Receive::new(Protocol::Udp, source, local, bytes) else {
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
        let fed = self.rtc.handle_input(Input::Timeout(now)).is_ok();
        self.run(fed);
    }

    /// When to call [`handle_timeout`](Self::handle_timeout) next, or `None`
    /// while there is nothing to time.
    pub fn next_timeout(&self) -> Option<Instant> {
        if self.ended || self.channel.is_none() {
            return None;
        }
        // A resend that is due while the channel is full waits for room, which
        // WebRTC's own timers and datagrams bring. Its time is in the past,
        // so reporting it would make the host call back without pause.
        let own = if self.open {
            self.next_resend().filter(|_| !self.full)
        } else {
            self.deadline
        };
        Some(own.map_or(self.rtc_timeout, |at| at.min(self.rtc_timeout)))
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

    fn run(&mut self, fed: bool) {
        if self.ended || self.channel.is_none() {
            return;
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
                self.events.push_back(RealtimeEvent::Open);
            }
            Event::ChannelData(data) if Some(data.id) == self.channel => self.on_frame(&data.data),
            Event::ChannelClose(_)
            | Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                return Err(End);
            }
            _ => {}
        }
        Ok(())
    }

    /// A frame of a kind this version does not know is dropped.
    fn on_frame(&mut self, frame: &[u8]) {
        match frame {
            [FRAME_LATEST, key, a, b, c, d, value @ ..] => {
                self.on_latest(*key, u32::from_be_bytes([*a, *b, *c, *d]), value);
            }
            [FRAME_RELIABLE, a, b, c, d, message @ ..] => {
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
        let distance = sequence.wrapping_sub(self.expected);
        if distance >= WINDOW {
            return;
        }
        self.ahead
            .entry(distance)
            .or_insert_with(|| message.to_vec());
        while let Some(bytes) = self.ahead.remove(&0) {
            self.events.push_back(RealtimeEvent::Reliable { bytes });
            self.expected = self.expected.wrapping_add(1);
            self.ahead = core::mem::take(&mut self.ahead)
                .into_iter()
                .map(|(distance, bytes)| (distance - 1, bytes))
                .collect();
        }
    }

    fn on_ack(&mut self, expected: u32, bitmap: u64) {
        let arrived = expected.wrapping_sub(self.reliable_base);
        // Behind the base is an old acknowledgement; past what was sent is
        // not one of ours.
        if arrived > WINDOW || arrived as usize > self.reliable.len() {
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
        self.round_trip = Some(match self.round_trip {
            Some(smoothed) => (smoothed * 7 + sample) / 8,
            None => sample,
        });
    }

    /// How long an unacknowledged message waits before write `writes + 1`.
    fn resend_after(&self, writes: u32) -> Duration {
        let base = self
            .round_trip
            .map_or(RESEND_INITIAL, |smoothed| smoothed * 2)
            .clamp(RESEND_MIN, RESEND_MAX);
        (base * (1 << writes.saturating_sub(1).min(4))).min(RESEND_MAX)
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
    /// messages that are new or due again, then latest values. Returns
    /// whether anything was written.
    fn flush(&mut self) -> Result<bool, End> {
        let Some(id) = self.channel.filter(|_| self.open) else {
            return Ok(false);
        };
        let mut wrote = false;
        if self.acknowledge {
            let bitmap = self
                .ahead
                .keys()
                .fold(0u64, |bits, distance| bits | 1 << (distance - 1));
            let mut framed = vec![FRAME_ACK];
            framed.extend_from_slice(&self.expected.to_be_bytes());
            framed.extend_from_slice(&bitmap.to_be_bytes());
            if !self.write(id, &framed)? {
                return Ok(false);
            }
            self.acknowledge = false;
            wrote = true;
        }
        for index in 0..self.reliable.len().min(WINDOW as usize) {
            let message = &self.reliable[index];
            let due = message
                .sent
                .is_none_or(|sent| self.now >= sent + self.resend_after(message.writes));
            if message.held || !due {
                continue;
            }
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
            wrote = true;
        }
        loop {
            let next = self
                .latest
                .range(self.last_key.wrapping_add(1)..)
                .next()
                .or_else(|| self.latest.iter().next())
                .map(|(key, value)| (*key, value.clone()));
            let Some((key, value)) = next else {
                return Ok(wrote);
            };
            let counter = self.sent.get(&key).map_or(0, |last| last.wrapping_add(1));
            let mut framed = vec![FRAME_LATEST, key];
            framed.extend_from_slice(&counter.to_be_bytes());
            framed.extend_from_slice(&value);
            if !self.write(id, &framed)? {
                return Ok(wrote);
            }
            self.latest.remove(&key);
            self.sent.insert(key, counter);
            self.last_key = key;
            wrote = true;
        }
    }

    /// Writes one frame, or returns `false` when the channel is full.
    fn write(&mut self, id: ChannelId, framed: &[u8]) -> Result<bool, End> {
        let Some(mut channel) = self.rtc.channel(id) else {
            return Ok(false);
        };
        self.full = channel.buffered_amount() >= HIGH_WATER_BYTES
            || !channel.write(true, framed).map_err(|_| End)?;
        Ok(!self.full)
    }
}
