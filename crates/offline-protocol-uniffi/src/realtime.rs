//! The real-time links behind the `realtime_*` methods (ADR 0040).
//!
//! # Invariants
//!
//! - **Traffic never takes the engine's lock.** The engine may be saving a
//!   message to the device. Only opening, accepting and closing reach it, and
//!   never with this side's lock held. The engine's signals arrive through an
//!   inbox that has its own lock.
//! - **A frame acts only on its own sender's links.** Link ids are chosen by
//!   peers, so every answer, close and offer is matched by peer as well.
//! - **Every method exists whichever way the library was built**, as for
//!   [`crate::webrtc_direct`] and for the same reason.

/// What a link reports. See the interface definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealtimeEventKind {
    Open,
    Latest,
    Reliable,
    Ended,
}

/// One link event. See the interface definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeEvent {
    pub kind: RealtimeEventKind,
    pub key: Option<u8>,
    pub data: Option<Vec<u8>>,
    pub reason: Option<String>,
}

/// Sends one signal to a peer: `(peer, link, body)`.
pub(crate) type SignalResult = Result<(), crate::ProtocolError>;

#[cfg(not(feature = "webrtc-direct"))]
mod imp {
    use offline_protocol::realtime::RealtimeBody;
    use offline_protocol::OfflineProtocol;

    use super::{RealtimeEvent, SignalResult};
    use crate::webrtc_direct::{WebrtcDirectDatagram, NOT_BUILT};
    use crate::ProtocolError;

    /// A library built without the feature runs no links and advertises none.
    pub(crate) struct Realtime;

    fn refused<T>() -> Result<T, ProtocolError> {
        Err(ProtocolError::InvalidState(NOT_BUILT.to_owned()))
    }

    impl Realtime {
        pub(crate) fn new(_protocol: &mut OfflineProtocol) -> Self {
            Self
        }

        pub(crate) fn open(
            &self,
            _peer: &str,
            _local_ip: &str,
            _local_port: u16,
            _signal: impl Fn(&str, &str, RealtimeBody) -> SignalResult,
        ) -> Result<String, ProtocolError> {
            refused()
        }

        pub(crate) fn accept(
            &self,
            _link: &str,
            _local_ip: &str,
            _local_port: u16,
            _signal: impl Fn(&str, &str, RealtimeBody) -> SignalResult,
        ) -> Result<(), ProtocolError> {
            refused()
        }

        pub(crate) fn close(
            &self,
            _link: &str,
            _signal: impl Fn(&str, &str, RealtimeBody) -> SignalResult,
        ) {
        }

        pub(crate) fn send_latest(&self, _link: &str, _key: u8, _data: &[u8]) -> SignalResult {
            refused()
        }

        pub(crate) fn send_reliable(&self, _link: &str, _data: &[u8]) -> SignalResult {
            refused()
        }

        pub(crate) fn datagram_received(
            &self,
            _link: &str,
            _source_ip: &str,
            _source_port: u16,
            _data: &[u8],
        ) -> SignalResult {
            refused()
        }

        pub(crate) fn next_datagram(&self, _link: &str) -> Option<WebrtcDirectDatagram> {
            None
        }

        pub(crate) fn next_event(&self, _link: &str) -> Option<RealtimeEvent> {
            None
        }

        pub(crate) fn tick(&self, _link: &str) -> Option<u32> {
            None
        }
    }
}

#[cfg(feature = "webrtc-direct")]
mod imp {
    use std::collections::HashMap;
    use std::net::{IpAddr, SocketAddr};
    use std::sync::{Mutex, MutexGuard};

    use offline_protocol::realtime::{
        new_link_id, RealtimeBody, RealtimeDescription as Described, RealtimeInbox, RealtimeSignal,
    };
    use offline_protocol::OfflineProtocol;
    use offline_protocol_core::time::{Duration, Instant};
    use offline_protocol_webrtc_direct::realtime::{
        RealtimeDescription, RealtimeEnd, RealtimeError, RealtimeEvent as LinkEvent, RealtimeLink,
        RealtimeRole,
    };

    use super::{RealtimeEvent, RealtimeEventKind, SignalResult};
    use crate::webrtc_direct::WebrtcDirectDatagram;
    use crate::{recover_mutex, ProtocolError};

    /// How long an offer may be accepted, and how long its sender waits.
    const OFFER_LIFETIME: Duration = Duration::from_secs(30);
    /// Links, and offers not yet answered, held at once.
    const MAX_LINKS: usize = 8;
    const MAX_OFFERS: usize = 8;
    /// The longest a tick asks for: how late an answer is noticed while
    /// waiting for one, and how late a block ends a link.
    const WAITING_TICK: Duration = Duration::from_millis(10);
    const OPEN_TICK: Duration = Duration::from_millis(100);

    pub(crate) struct Realtime {
        inbox: RealtimeInbox,
        state: Mutex<State>,
    }

    #[derive(Default)]
    struct State {
        links: HashMap<String, Link>,
        offers: HashMap<String, Offer>,
    }

    struct Offer {
        peer: String,
        description: Described,
        at: Instant,
    }

    struct Link {
        peer: String,
        link: RealtimeLink,
        /// Set while the peer has not answered this device's offer.
        offered_at: Option<Instant>,
        /// Why it ended, when this side knows better than the link does.
        reason: Option<&'static str>,
        /// Its `Ended` event was taken.
        done: bool,
    }

    impl Link {
        fn end(&mut self, reason: &'static str) {
            self.reason.get_or_insert(reason);
            self.link.close();
        }
    }

    impl State {
        /// Applies the engine's signals, then forgets what ran out of time.
        fn refresh(&mut self, inbox: &RealtimeInbox, now: Instant) {
            while let Some(signal) = inbox.take() {
                match signal {
                    RealtimeSignal::Frame { peer, link, body } => {
                        self.on_frame(peer, link, body, now);
                    }
                    RealtimeSignal::Blocked { peer } => {
                        self.offers.retain(|_, offer| offer.peer != peer);
                        for link in self.links.values_mut().filter(|link| link.peer == peer) {
                            link.end("blocked");
                        }
                    }
                }
            }
            self.offers
                .retain(|_, offer| now < offer.at + OFFER_LIFETIME);
            for link in self.links.values_mut() {
                if link.offered_at.is_some_and(|at| now >= at + OFFER_LIFETIME) {
                    link.offered_at = None;
                    link.end("no_answer");
                }
            }
        }

        fn on_frame(&mut self, peer: String, id: String, body: RealtimeBody, now: Instant) {
            match body {
                RealtimeBody::Offer(description) => {
                    if self.links.contains_key(&id) || self.offers.contains_key(&id) {
                        return;
                    }
                    // One waiting offer for each peer, so a peer that keeps
                    // offering replaces its own and nobody else's.
                    self.offers.retain(|_, offer| offer.peer != peer);
                    if self.offers.len() < MAX_OFFERS {
                        self.offers.insert(
                            id,
                            Offer {
                                peer,
                                description,
                                at: now,
                            },
                        );
                    }
                }
                RealtimeBody::Answer(description) => {
                    let Some(link) = self.links.get_mut(&id).filter(|link| link.peer == peer)
                    else {
                        return;
                    };
                    if link.offered_at.take().is_none() {
                        return;
                    }
                    let connected = read(&description)
                        .is_some_and(|description| link.link.connect(&description, now).is_ok());
                    if !connected {
                        link.end("failed");
                    }
                }
                RealtimeBody::Close => {
                    if self.offers.get(&id).is_some_and(|offer| offer.peer == peer) {
                        self.offers.remove(&id);
                    }
                    if let Some(link) = self.links.get_mut(&id).filter(|link| link.peer == peer) {
                        let reason = if link.offered_at.take().is_some() {
                            "declined"
                        } else {
                            "lost"
                        };
                        link.end(reason);
                    }
                }
            }
        }
    }

    impl Realtime {
        pub(crate) fn new(protocol: &mut OfflineProtocol) -> Self {
            Self {
                inbox: protocol.enable_realtime(),
                state: Mutex::default(),
            }
        }

        #[cfg(test)]
        pub(crate) fn inbox(&self) -> &RealtimeInbox {
            &self.inbox
        }

        /// The state with every signal applied.
        fn fresh(&self) -> MutexGuard<'_, State> {
            let mut state = recover_mutex(&self.state, "realtime");
            state.refresh(&self.inbox, Instant::now());
            state
        }

        fn insert(&self, id: &str, link: Link) -> SignalResult {
            let mut state = self.fresh();
            if state.links.len() >= MAX_LINKS {
                return Err(ProtocolError::InvalidState(format!(
                    "real-time: {MAX_LINKS} links are already held"
                )));
            }
            state.links.insert(id.to_owned(), link);
            Ok(())
        }

        fn forget(&self, id: &str) {
            recover_mutex(&self.state, "realtime").links.remove(id);
        }

        pub(crate) fn open(
            &self,
            peer: &str,
            local_ip: &str,
            local_port: u16,
            signal: impl Fn(&str, &str, RealtimeBody) -> SignalResult,
        ) -> Result<String, ProtocolError> {
            let now = Instant::now();
            let link = RealtimeLink::new(
                SocketAddr::new(parse_ip(local_ip)?, local_port),
                RealtimeRole::Offerer,
                now,
            )
            .map_err(refusal)?;
            let offer = RealtimeBody::Offer(write(link.description()));
            let id = new_link_id();
            // Held before the offer leaves, so an answer always finds it.
            self.insert(
                &id,
                Link {
                    peer: peer.to_owned(),
                    link,
                    offered_at: Some(now),
                    reason: None,
                    done: false,
                },
            )?;
            signal(peer, &id, offer).inspect_err(|_| self.forget(&id))?;
            Ok(id)
        }

        pub(crate) fn accept(
            &self,
            id: &str,
            local_ip: &str,
            local_port: u16,
            signal: impl Fn(&str, &str, RealtimeBody) -> SignalResult,
        ) -> Result<(), ProtocolError> {
            let now = Instant::now();
            let mut link = RealtimeLink::new(
                SocketAddr::new(parse_ip(local_ip)?, local_port),
                RealtimeRole::Answerer,
                now,
            )
            .map_err(refusal)?;
            let offer = self.fresh().offers.remove(id).ok_or_else(|| {
                ProtocolError::InvalidState(
                    "real-time: no offer with this id is waiting".to_owned(),
                )
            })?;
            let description =
                read(&offer.description).ok_or_else(|| refusal(RealtimeError::Description))?;
            link.connect(&description, now).map_err(refusal)?;
            let answer = RealtimeBody::Answer(write(link.description()));
            self.insert(
                id,
                Link {
                    peer: offer.peer.clone(),
                    link,
                    offered_at: None,
                    reason: None,
                    done: false,
                },
            )?;
            signal(&offer.peer, id, answer).inspect_err(|_| self.forget(id))
        }

        pub(crate) fn close(
            &self,
            id: &str,
            signal: impl Fn(&str, &str, RealtimeBody) -> SignalResult,
        ) {
            let tell = {
                let mut state = self.fresh();
                if let Some(offer) = state.offers.remove(id) {
                    Some(offer.peer)
                } else if let Some(link) = state.links.get_mut(id) {
                    let open = link.link.is_open();
                    let ended = link.reason.is_some();
                    link.offered_at = None;
                    link.end("closed");
                    // An open link tells the peer itself.
                    (!open && !ended).then(|| link.peer.clone())
                } else {
                    None
                }
            };
            if let Some(peer) = tell {
                // A peer it does not reach gives up by its own timer.
                let _ = signal(&peer, id, RealtimeBody::Close);
            }
        }

        fn with<T>(
            &self,
            id: &str,
            act: impl FnOnce(&mut RealtimeLink) -> Result<T, RealtimeError>,
        ) -> Result<T, ProtocolError> {
            let mut state = self.fresh();
            let link = state
                .links
                .get_mut(id)
                .ok_or_else(|| refusal(RealtimeError::Ended))?;
            act(&mut link.link).map_err(refusal)
        }

        pub(crate) fn send_latest(&self, id: &str, key: u8, data: &[u8]) -> SignalResult {
            self.with(id, |link| link.send_latest(Instant::now(), key, data))
        }

        pub(crate) fn send_reliable(&self, id: &str, data: &[u8]) -> SignalResult {
            self.with(id, |link| link.send_reliable(Instant::now(), data))
        }

        pub(crate) fn datagram_received(
            &self,
            id: &str,
            source_ip: &str,
            source_port: u16,
            data: &[u8],
        ) -> SignalResult {
            let source = SocketAddr::new(parse_ip(source_ip)?, source_port);
            self.with(id, |link| {
                link.handle_datagram(Instant::now(), source, data);
                Ok(())
            })
        }

        pub(crate) fn next_datagram(&self, id: &str) -> Option<WebrtcDirectDatagram> {
            let transmit = self.fresh().links.get_mut(id)?.link.poll_transmit()?;
            Some(WebrtcDirectDatagram {
                destination_ip: transmit.destination.ip().to_string(),
                destination_port: transmit.destination.port(),
                data: transmit.bytes,
            })
        }

        pub(crate) fn next_event(&self, id: &str) -> Option<RealtimeEvent> {
            let mut state = self.fresh();
            let link = state.links.get_mut(id)?;
            let event = link.link.poll_event()?;
            let plain = |kind| RealtimeEvent {
                kind,
                key: None,
                data: None,
                reason: None,
            };
            Some(match event {
                LinkEvent::Open => plain(RealtimeEventKind::Open),
                LinkEvent::Latest { key, bytes } => RealtimeEvent {
                    key: Some(key),
                    data: Some(bytes),
                    ..plain(RealtimeEventKind::Latest)
                },
                LinkEvent::Reliable { bytes } => RealtimeEvent {
                    data: Some(bytes),
                    ..plain(RealtimeEventKind::Reliable)
                },
                LinkEvent::Ended(end) => {
                    link.done = true;
                    let reason = link.reason.unwrap_or(match end {
                        RealtimeEnd::Closed => "closed",
                        RealtimeEnd::Lost => "lost",
                        RealtimeEnd::Failed => "failed",
                    });
                    RealtimeEvent {
                        reason: Some(reason.to_owned()),
                        ..plain(RealtimeEventKind::Ended)
                    }
                }
            })
        }

        pub(crate) fn tick(&self, id: &str) -> Option<u32> {
            let mut state = self.fresh();
            let link = state.links.get_mut(id)?;
            if link.done {
                state.links.remove(id);
                return None;
            }
            let now = Instant::now();
            link.link.handle_timeout(now);
            let longest = if link.offered_at.is_some() {
                WAITING_TICK
            } else {
                OPEN_TICK
            };
            let wait = link
                .link
                .next_timeout()
                .map_or(longest, |at| at.saturating_duration_since(now).min(longest));
            // Rounded up, so a platform that sleeps exactly this long finds
            // something due.
            u32::try_from(wait.as_micros().div_ceil(1000)).ok()
        }
    }

    fn write(description: &RealtimeDescription) -> Described {
        Described {
            host: description.host.to_string(),
            port: description.port,
            certhash: description
                .certhash
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            ufrag: description.ufrag.clone(),
            password: description.password.clone(),
        }
    }

    /// `None` unless the address and the hash parse. The link checks the rest.
    fn read(description: &Described) -> Option<RealtimeDescription> {
        let hex = description.certhash.as_bytes();
        if hex.len() != 64 || !hex.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        let mut certhash = [0u8; 32];
        for (byte, pair) in certhash.iter_mut().zip(hex.as_chunks::<2>().0) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(RealtimeDescription {
            host: description.host.parse().ok()?,
            port: description.port,
            certhash,
            ufrag: description.ufrag.clone(),
            password: description.password.clone(),
        })
    }

    fn parse_ip(text: &str) -> Result<IpAddr, ProtocolError> {
        text.parse().map_err(|_| {
            ProtocolError::InvalidArgument(format!(
                "real-time: not an IP address literal (no zone index): {text:?}"
            ))
        })
    }

    fn refusal(error: RealtimeError) -> ProtocolError {
        let message = format!("real-time: {error}");
        match error {
            RealtimeError::Address(_)
            | RealtimeError::Socket
            | RealtimeError::Description
            | RealtimeError::Size => ProtocolError::InvalidArgument(message),
            RealtimeError::Setup => ProtocolError::TransportError(message),
            RealtimeError::AlreadyConnecting | RealtimeError::Overflow | RealtimeError::Ended => {
                ProtocolError::InvalidState(message)
            }
        }
    }
}

pub(crate) use imp::Realtime;
