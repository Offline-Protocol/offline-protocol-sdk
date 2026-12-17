//! The real-time link over a simulated network: virtual time, fixed delay,
//! and loss by a fixed pattern, so every run is the same.
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::net::SocketAddr;

use offline_protocol_core::time::{Duration, Instant};
use offline_protocol_webrtc_direct::realtime::{
    RealtimeEnd, RealtimeError, RealtimeEvent, RealtimeLink, RealtimeRole, MAX_LATEST_BYTES,
    MAX_RELIABLE_BYTES, MAX_RELIABLE_QUEUED, OPEN_DEADLINE,
};

struct Packet {
    at: Instant,
    from: usize,
    bytes: Vec<u8>,
}

struct Net {
    ends: [RealtimeLink; 2],
    addresses: [SocketAddr; 2],
    /// How long after a timer is due its host wakes. No real host is on time.
    late: Duration,
    now: Instant,
    air: VecDeque<Packet>,
    events: [Vec<(Instant, RealtimeEvent)>; 2],
    delay: Duration,
    /// Loses a packet when the generator says so, out of 100.
    loss: u32,
    seed: u32,
    /// Loses this many of the next packets from the first side.
    drop_next: u32,
    /// Packets the first side has sent.
    sent: u32,
    /// The size of each of them.
    sizes: Vec<usize>,
    /// Up to this much more delay per packet, which reorders them.
    jitter: Duration,
    /// Bytes a second each way; `None` is unlimited.
    rate: Option<u64>,
    free_at: [Instant; 2],
}

impl Net {
    fn new() -> Self {
        Self::at([
            "192.168.1.10:40000".parse().unwrap(),
            "192.168.1.11:41000".parse().unwrap(),
        ])
    }

    fn at(addresses: [SocketAddr; 2]) -> Self {
        let now = Instant::now();
        let ends = [
            RealtimeLink::new(addresses[0], RealtimeRole::Offerer, now).unwrap(),
            RealtimeLink::new(addresses[1], RealtimeRole::Answerer, now).unwrap(),
        ];
        Self {
            ends,
            addresses,
            late: Duration::ZERO,
            now,
            air: VecDeque::new(),
            events: [Vec::new(), Vec::new()],
            delay: Duration::from_millis(2),
            loss: 0,
            drop_next: 0,
            sent: 0,
            sizes: Vec::new(),
            jitter: Duration::ZERO,
            seed: 7,
            rate: None,
            free_at: [now, now],
        }
    }

    fn connect(&mut self) {
        let described = [
            self.ends[0].description().clone(),
            self.ends[1].description().clone(),
        ];
        self.ends[0].connect(&described[1], self.now).unwrap();
        self.ends[1].connect(&described[0], self.now).unwrap();
    }

    fn opened() -> Self {
        let mut net = Self::new();
        net.connect();
        net.run(Duration::from_secs(3));
        assert!(net.ends.iter().all(RealtimeLink::is_open));
        net
    }

    fn random(&mut self, below: u32) -> u32 {
        self.seed = self.seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (self.seed >> 16) % below
    }

    fn collect(&mut self) {
        for side in 0..2 {
            while let Some(out) = self.ends[side].poll_transmit() {
                if side == 0 {
                    self.sent += 1;
                    self.sizes.push(out.bytes.len());
                    if self.drop_next > 0 {
                        self.drop_next -= 1;
                        continue;
                    }
                }
                let mut at = self.now;
                if let Some(rate) = self.rate {
                    let start = self.free_at[side].max(self.now);
                    at = start + Duration::from_micros(out.bytes.len() as u64 * 1_000_000 / rate);
                    self.free_at[side] = at;
                }
                if out.destination == self.addresses[1 - side] && self.random(100) >= self.loss {
                    at += self.jitter * self.random(100) / 100;
                    self.air.push_back(Packet {
                        at: at + self.delay,
                        from: side,
                        bytes: out.bytes,
                    });
                }
            }
            while let Some(event) = self.ends[side].poll_event() {
                self.events[side].push((self.now, event));
            }
        }
    }

    fn run(&mut self, span: Duration) {
        let until = self.now + span;
        let mut turns = 0;
        loop {
            self.collect();
            let timers = self.ends.iter().filter_map(RealtimeLink::next_timeout);
            let timers = timers.map(|at| at + self.late);
            let next = self.air.iter().map(|p| p.at).chain(timers).min();
            let Some(next) = next.filter(|at| *at < until) else {
                self.now = until;
                return;
            };
            // A link that keeps asking to be called now would spin its host.
            turns = if next > self.now { 0 } else { turns + 1 };
            assert!(turns < 10_000, "the link never lets time pass");
            self.now = self.now.max(next);
            let now = self.now;
            let (due, later): (VecDeque<Packet>, VecDeque<Packet>) =
                self.air.drain(..).partition(|p| p.at <= now);
            self.air = later;
            for packet in due {
                let source = self.addresses[packet.from];
                self.ends[1 - packet.from].handle_datagram(self.now, source, &packet.bytes);
            }
            for end in &mut self.ends {
                if end.next_timeout().is_some_and(|at| at <= self.now) {
                    end.handle_timeout(self.now);
                }
            }
        }
    }

    fn ended(&self, side: usize) -> Vec<RealtimeEnd> {
        let ends = self.events[side]
            .iter()
            .filter_map(|(_, event)| match event {
                RealtimeEvent::Ended(end) => Some(*end),
                _ => None,
            });
        ends.collect()
    }

    fn latest(&self, side: usize, wanted: u8) -> Vec<(Instant, u32)> {
        let values = self.events[side]
            .iter()
            .filter_map(|(at, event)| match event {
                RealtimeEvent::Latest { key, bytes } if *key == wanted => {
                    Some((*at, u32::from_be_bytes(bytes[..4].try_into().unwrap())))
                }
                _ => None,
            });
        values.collect()
    }

    fn reliable_count(&self, side: usize) -> usize {
        let events = self.events[side].iter();
        events
            .filter(|(_, event)| matches!(event, RealtimeEvent::Reliable { .. }))
            .count()
    }

    /// Packets the first side sent that were larger than `bytes`. Checks,
    /// acknowledgements and SCTP's own chunks are all far smaller than the
    /// payloads the tests count this way.
    fn sent_larger_than(&self, bytes: usize) -> usize {
        self.sizes.iter().filter(|size| **size > bytes).count()
    }

    fn reliable(&self, side: usize) -> Vec<u32> {
        let messages = self.events[side]
            .iter()
            .filter_map(|(_, event)| match event {
                RealtimeEvent::Reliable { bytes } => {
                    Some(u32::from_be_bytes(bytes[..4].try_into().unwrap()))
                }
                _ => None,
            });
        messages.collect()
    }
}

#[test]
fn two_described_devices_open_a_link_and_both_channels_carry() {
    let mut net = Net::opened();
    for side in 0..2 {
        let now = net.now;
        net.ends[side]
            .send_latest(now, 3, &5u32.to_be_bytes())
            .unwrap();
        let now = net.now;
        net.ends[side]
            .send_reliable(now, &9u32.to_be_bytes())
            .unwrap();
    }
    net.run(Duration::from_millis(50));
    for side in 0..2 {
        assert_eq!(net.latest(side, 3).len(), 1);
        assert_eq!(net.reliable(side), vec![9]);
        assert!(net.ended(side).is_empty());
    }
}

/// The whole of the link's authentication. A device that has everything but
/// the right certificate gets no channel.
#[test]
fn a_certificate_that_was_not_described_opens_nothing() {
    for wrong in 0..2 {
        let mut net = Net::new();
        let mut described = [
            net.ends[0].description().clone(),
            net.ends[1].description().clone(),
        ];
        described[wrong].certhash[0] ^= 1;
        net.ends[0].connect(&described[1], net.now).unwrap();
        net.ends[1].connect(&described[0], net.now).unwrap();
        net.run(OPEN_DEADLINE + Duration::from_secs(1));
        let checker = 1 - wrong;
        assert!(!net.ends[checker].is_open());
        assert_eq!(net.ended(checker), vec![RealtimeEnd::Failed]);
        assert!(!net.events[checker]
            .iter()
            .any(|(_, event)| *event == RealtimeEvent::Open));
    }
}

#[test]
fn a_wrong_password_opens_nothing() {
    let mut net = Net::new();
    let mut described = net.ends[1].description().clone();
    described.password = "A".repeat(32);
    let offerer = net.ends[0].description().clone();
    net.ends[0].connect(&described, net.now).unwrap();
    net.ends[1].connect(&offerer, net.now).unwrap();
    net.run(OPEN_DEADLINE + Duration::from_secs(1));
    assert_eq!(net.ended(0), vec![RealtimeEnd::Failed]);
}

/// A description is dialled, so a peer must not be able to point this
/// device at a public address.
#[test]
fn a_public_or_malformed_description_is_refused() {
    let mut net = Net::new();
    let good = net.ends[1].description().clone();
    let mut public = good.clone();
    public.host = "8.8.8.8".parse().unwrap();
    let mut portless = good.clone();
    portless.port = 0;
    let mut odd = good.clone();
    odd.ufrag = "has space 123456".to_string();
    let now = net.now;
    assert!(matches!(
        net.ends[0].connect(&public, now),
        Err(RealtimeError::Address(_))
    ));
    for bad in [portless, odd] {
        assert_eq!(
            net.ends[0].connect(&bad, now),
            Err(RealtimeError::Description)
        );
    }
    assert_eq!(net.ends[0].connect(&good, now), Ok(()));
    assert_eq!(
        net.ends[0].connect(&good, now),
        Err(RealtimeError::AlreadyConnecting)
    );
}

/// Pointer traffic at 125 a second with one packet in ten lost. Values only
/// move forward, the last one gets through once the sender repeats it, and
/// keys never wait on lost pointer packets to keep their order.
#[test]
fn loss_drops_latest_values_and_never_reliable_ones() {
    let mut net = Net::opened();
    net.loss = 10;
    for n in 0..1000u32 {
        let now = net.now;
        net.ends[0].send_latest(now, 0, &n.to_be_bytes()).unwrap();
        if n % 10 == 0 {
            let now = net.now;
            net.ends[0]
                .send_reliable(now, &(n / 10).to_be_bytes())
                .unwrap();
        }
        net.run(Duration::from_millis(8));
    }
    net.run(Duration::from_secs(5));
    let values: Vec<u32> = net.latest(1, 0).into_iter().map(|(_, n)| n).collect();
    assert!(values.windows(2).all(|w| w[0] < w[1]), "a value went back");
    assert!(values.len() > 800, "only {} of 1000 arrived", values.len());
    assert!(values.len() < 1000, "the simulated loss lost nothing");
    assert_eq!(net.reliable(1), (0..100).collect::<Vec<_>>());
}

/// A network far slower than the sender makes values fewer, not late. A
/// queue would put the last of these seconds behind.
///
/// Small values are the hard case. The channel counts only a frame's own
/// bytes, and a few hundred frames of 8 bytes once fitted the budget, took
/// longer than their lifetime to cross, and had the delay grow without end:
/// 9 seconds after half a minute. The network here queues without limit, as
/// the worst router would, so a delay that grows is not hidden by loss.
#[test]
fn a_slow_network_makes_latest_values_fewer_and_never_late() {
    // (value bytes, time between values, network bytes a second)
    let cases = [
        (400, 4u32, 20_000),
        (8, 1, 20_000),
        (64, 1, 20_000),
        (8, 1, 60_000),
        (1024, 8, 20_000),
    ];
    for (size, every, rate) in cases {
        let mut net = Net::opened();
        net.rate = Some(rate);
        let mut sent = Vec::new();
        let mut value = vec![0u8; size.max(4)];
        let count = 5000 / every;
        for n in 0..count {
            value[..4].copy_from_slice(&n.to_be_bytes());
            sent.push(net.now);
            let now = net.now;
            net.ends[0].send_latest(now, 0, &value).unwrap();
            net.run(Duration::from_millis(u64::from(every)));
        }
        net.run(Duration::from_secs(2));
        let arrived = net.latest(1, 0);
        let worst = arrived
            .iter()
            .map(|(at, n)| at.duration_since(sent[*n as usize]))
            .max()
            .unwrap();
        let case = format!("{size} bytes every {every} ms on {rate} B/s");
        assert!(
            arrived.len() < count as usize * 9 / 10,
            "{case}: {} of {count} arrived, so the network was not slow",
            arrived.len()
        );
        assert!(
            worst < Duration::from_millis(400),
            "{case}: worst delay {worst:?}"
        );
        assert_eq!(
            arrived.last().unwrap().1,
            count - 1,
            "{case}: the final value is missing"
        );
    }
}

/// Packets that overtake each other arrive in the wrong order, and an older
/// value must not replace a newer one.
#[test]
fn reordered_values_never_go_backwards() {
    let mut net = Net::opened();
    net.jitter = Duration::from_millis(30);
    for n in 0..500u32 {
        let now = net.now;
        net.ends[0].send_latest(now, 0, &n.to_be_bytes()).unwrap();
        net.run(Duration::from_millis(8));
    }
    net.run(Duration::from_secs(1));
    let values: Vec<u32> = net.latest(1, 0).into_iter().map(|(_, n)| n).collect();
    assert!(values.windows(2).all(|w| w[0] < w[1]), "a value went back");
    assert!(values.len() < 500, "the simulated jitter reordered nothing");
    assert!(values.len() > 100, "only {} arrived", values.len());
}

/// A lost key press is resent in about two round trips. WebRTC's own resend
/// took a second.
#[test]
fn a_lost_reliable_message_is_late_by_milliseconds() {
    let mut net = Net::opened();
    net.loss = 5;
    let mut sent = Vec::new();
    for n in 0..2000u32 {
        sent.push(net.now);
        let now = net.now;
        net.ends[0].send_reliable(now, &n.to_be_bytes()).unwrap();
        net.run(Duration::from_millis(50));
    }
    net.run(Duration::from_secs(2));
    assert_eq!(net.reliable(1), (0..2000).collect::<Vec<_>>());
    let arrivals = net.events[1]
        .iter()
        .filter_map(|(at, event)| matches!(event, RealtimeEvent::Reliable { .. }).then_some(*at));
    let mut delays: Vec<Duration> = arrivals
        .zip(&sent)
        .map(|(at, sent)| at.duration_since(*sent))
        .collect();
    delays.sort();
    let late = delays[delays.len() * 99 / 100];
    assert!(
        late < Duration::from_millis(100),
        "99th percentile {late:?}"
    );
    assert!(
        delays[1999] < Duration::from_millis(500),
        "{:?}",
        delays[1999]
    );
}

/// One key press, lost, with nothing sent after it to show the gap. Only the
/// link's own timer can bring it back.
#[test]
fn a_lone_lost_message_comes_back_without_other_traffic() {
    let mut net = Net::opened();
    for n in 0..10u32 {
        let now = net.now;
        net.ends[0].send_reliable(now, &n.to_be_bytes()).unwrap();
        net.run(Duration::from_millis(100));
    }
    net.drop_next = 1;
    let sent = net.now;
    net.ends[0]
        .send_reliable(sent, &10u32.to_be_bytes())
        .unwrap();
    net.run(Duration::from_millis(60));
    assert_eq!(net.reliable(1).last(), Some(&10));
}

/// When the first of a burst is lost, the acknowledgement names the rest, so
/// only the first is sent again.
#[test]
fn only_the_missing_message_of_a_burst_is_sent_again() {
    let mut net = Net::opened();
    let payload = [7u8; MAX_RELIABLE_BYTES];
    net.run(Duration::from_secs(1));
    net.drop_next = 1;
    let before = net.sent_larger_than(MAX_RELIABLE_BYTES);
    let now = net.now;
    for _ in 0..20 {
        net.ends[0].send_reliable(now, &payload).unwrap();
    }
    net.run(Duration::from_millis(400));
    assert_eq!(net.reliable(1).len(), 20);
    // The one resend, and SCTP's own copy of the lost frame if later
    // traffic showed it the gap before the frame's lifetime ran out.
    let sent = net.sent_larger_than(MAX_RELIABLE_BYTES) - before;
    assert!(
        sent <= 22,
        "{sent} full packets for 20 messages and one loss"
    );
}

/// Resends come due while a slow network keeps the channel full. The link
/// must wait for room rather than ask to be called again at once.
#[test]
fn a_full_channel_never_spins_its_host() {
    let mut net = Net::opened();
    net.rate = Some(10_000);
    net.loss = 5;
    let now = net.now;
    for _ in 0..60 {
        net.ends[0]
            .send_reliable(now, &[1; MAX_RELIABLE_BYTES])
            .unwrap();
    }
    net.run(Duration::from_secs(120));
    assert_eq!(net.reliable(1).len(), 60);
}

/// A burst far past the window, with loss and reordering both ways.
#[test]
fn a_reliable_burst_arrives_once_and_in_order_through_loss_and_reordering() {
    let mut net = Net::opened();
    net.loss = 20;
    net.jitter = Duration::from_millis(20);
    for n in 0..500u32 {
        for side in 0..2 {
            let now = net.now;
            net.ends[side].send_reliable(now, &n.to_be_bytes()).unwrap();
        }
    }
    net.run(Duration::from_secs(60));
    for side in 0..2 {
        assert_eq!(net.reliable(side), (0..500).collect::<Vec<_>>());
    }
}

/// How late a key press can be when the network loses packets, with the
/// pointer moving and with it still.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_reliable_delay_under_loss() {
    for loss in [0, 1, 5] {
        for moving in [true, false] {
            let mut net = Net::opened();
            net.loss = loss;
            let mut sent = Vec::new();
            for n in 0..20_000u32 {
                if moving {
                    let now = net.now;
                    net.ends[0].send_latest(now, 0, &n.to_be_bytes()).unwrap();
                }
                if n % 12 == 0 {
                    sent.push(net.now);
                    let key = (sent.len() - 1) as u32;
                    let now = net.now;
                    net.ends[0].send_reliable(now, &key.to_be_bytes()).unwrap();
                }
                net.run(Duration::from_millis(8));
            }
            net.run(Duration::from_secs(5));
            let values = net.latest(1, 0);
            let gap = values.windows(2).map(|w| w[1].0 - w[0].0).max();
            println!("  latest: {} arrived, longest gap {gap:?}", values.len());
            let mut delays: Vec<Duration> = net.events[1]
                .iter()
                .filter_map(|(at, event)| match event {
                    RealtimeEvent::Reliable { bytes } => {
                        let n = u32::from_be_bytes(bytes[..4].try_into().unwrap());
                        Some(at.duration_since(sent[n as usize]))
                    }
                    _ => None,
                })
                .collect();
            delays.sort();
            let at = |p: usize| delays[(delays.len() - 1) * p / 1000];
            println!(
                "loss {loss}% moving {moving}: {} of {} p50 {:?} p95 {:?} p99 {:?} max {:?}",
                delays.len(),
                sent.len(),
                at(500),
                at(950),
                at(990),
                at(1000)
            );
        }
    }
}

#[test]
fn a_busy_key_does_not_starve_another() {
    let mut net = Net::opened();
    net.rate = Some(20_000);
    let mut value = vec![0u8; MAX_LATEST_BYTES];
    for n in 0..400u32 {
        value[..4].copy_from_slice(&n.to_be_bytes());
        for key in [0, 1, 255] {
            let now = net.now;
            net.ends[0].send_latest(now, key, &value).unwrap();
        }
        net.run(Duration::from_millis(4));
    }
    let counts = [0, 1, 255].map(|key| net.latest(1, key).len());
    let (least, most) = (counts.iter().min().unwrap(), counts.iter().max().unwrap());
    assert!(
        *least > 5 && most - least <= 2,
        "not shared evenly: {counts:?}"
    );
}

#[test]
fn values_sent_before_the_link_opens_wait_and_replace_each_other() {
    let mut net = Net::new();
    for n in 0..5u32 {
        let now = net.now;
        net.ends[0].send_latest(now, 0, &n.to_be_bytes()).unwrap();
        let now = net.now;
        net.ends[0].send_reliable(now, &n.to_be_bytes()).unwrap();
    }
    net.connect();
    net.run(Duration::from_secs(3));
    let values: Vec<u32> = net.latest(1, 0).into_iter().map(|(_, n)| n).collect();
    assert_eq!(values, vec![4]);
    assert_eq!(net.reliable(1), vec![0, 1, 2, 3, 4]);
}

#[test]
fn a_close_reaches_the_peer_at_once_and_ends_each_side_once() {
    let mut net = Net::opened();
    net.ends[0].close();
    net.ends[0].close();
    net.run(Duration::from_millis(500));
    let now = net.now;
    assert_eq!(net.ended(0), vec![RealtimeEnd::Closed]);
    assert_eq!(net.ended(1), vec![RealtimeEnd::Lost]);
    assert_eq!(
        net.ends[0].send_latest(now, 0, b"x"),
        Err(RealtimeError::Ended)
    );
    assert_eq!(
        net.ends[1].send_reliable(now, b"x"),
        Err(RealtimeError::Ended)
    );
}

/// An application that forwards keys holds them down until the link ends,
/// so a peer that has gone must end it within seconds. ICE alone took 22.
#[test]
fn a_peer_that_vanishes_ends_the_link_within_seconds() {
    let mut net = Net::opened();
    let gone = net.now;
    net.loss = 100;
    net.run(Duration::from_secs(60));
    for side in 0..2 {
        assert_eq!(net.ended(side), vec![RealtimeEnd::Lost]);
        let (at, _) = net.events[side].last().unwrap();
        let after = at.duration_since(gone);
        assert!(after <= Duration::from_secs(3), "ended {after:?} later");
    }
}

/// Only the peer itself keeps a link up. Its address is no proof of it, and
/// neither is a packet it did send, recorded and sent again: a replayed
/// connection check kept a dead link open without end.
#[test]
fn forged_and_replayed_packets_do_not_keep_a_dead_link_open() {
    let mut net = Net::opened();
    // Everything the peer sends in a second, idle and not: connection checks,
    // their answers, and encrypted frames.
    let mut replayed = vec![vec![23, 254, 253, 0, 1, 0, 0, 0, 0, 0, 9, 0, 1, 0]];
    for n in 0..1000u32 {
        if n == 500 {
            let now = net.now;
            net.ends[0].send_reliable(now, b"key").unwrap();
        }
        // Half the delay, so no packet crosses unseen between two looks.
        net.run(net.delay / 2);
        for packet in net.air.iter().filter(|p| p.from == 0) {
            if !replayed.contains(&packet.bytes) {
                replayed.push(packet.bytes.clone());
            }
        }
    }
    let checks = replayed.iter().filter(|p| p[..2] == [0, 1]).count();
    let records = replayed.iter().filter(|p| p[0] >= 20).count();
    assert!(
        checks > 0 && records > 2,
        "{checks} checks, {records} records"
    );
    let gone = net.now;
    net.loss = 100;
    for _ in 0..100 {
        for packet in &replayed {
            let (now, source) = (net.now, net.addresses[0]);
            net.ends[1].handle_datagram(now, source, packet);
        }
        net.run(Duration::from_millis(100));
    }
    assert_eq!(net.ended(1), vec![RealtimeEnd::Lost]);
    let after = net.events[1].last().unwrap().0.duration_since(gone);
    assert!(after <= Duration::from_secs(3), "ended {after:?} later");
}

/// A peer that restarts and links again from the same port. Its new link's
/// packets come from the old one's address, and the old link, which nothing
/// answers any more, must not take them for its own.
#[test]
fn a_new_link_from_the_same_port_does_not_keep_the_old_one_open() {
    let mut old = Net::opened();
    let mut new = Net::new();
    let gone = old.now;
    new.now = gone;
    // The old link's other end is gone, and every packet that reaches this
    // device's port reaches both links on it.
    new.connect();
    while new.now < gone + Duration::from_secs(10) {
        // Half the delay, so no packet crosses unseen between two looks.
        new.run(new.delay / 2);
        for packet in new.air.iter().filter(|p| p.from == 1) {
            old.ends[0].handle_datagram(new.now, old.addresses[1], &packet.bytes);
        }
        if old.ends[0].next_timeout().is_some_and(|at| at <= new.now) {
            old.ends[0].handle_timeout(new.now);
        }
        old.now = new.now;
        while old.ends[0].poll_transmit().is_some() {}
        while let Some(event) = old.ends[0].poll_event() {
            old.events[0].push((old.now, event));
        }
    }
    assert!(new.ends.iter().all(RealtimeLink::is_open));
    assert_eq!(old.ended(0), vec![RealtimeEnd::Lost]);
    let after = old.events[0].last().unwrap().0.duration_since(gone);
    assert!(after <= Duration::from_secs(3), "ended {after:?} later");
}

/// Values flow one way and nothing else does, as a pointer's do, on hosts
/// that wake a little late. The side that only receives must still be heard:
/// a value that arrived between a heartbeat's time and the timer hid the
/// heartbeat, and the sender ended a link that had lost nothing.
#[test]
fn values_flowing_one_way_never_end_the_link() {
    for late in [0, 100, 300, 1000, 5000, 16_000] {
        for sender in 0..2 {
            let mut net = Net::opened();
            net.late = Duration::from_micros(late);
            for n in 0..125 * 120u32 {
                let now = net.now;
                let sent = net.ends[sender].send_latest(now, 0, &n.to_be_bytes());
                assert!(sent.is_ok(), "{late} us late: ended at value {n}");
                net.run(Duration::from_millis(8));
            }
            assert!(net.ends.iter().all(RealtimeLink::is_open), "{late} us");
        }
    }
}

/// The other side of the same rule: a gap in the network shorter than the
/// silence it allows ends nothing.
#[test]
fn a_short_outage_does_not_end_the_link() {
    let mut net = Net::opened();
    net.loss = 100;
    net.run(Duration::from_secs(2));
    net.loss = 0;
    net.run(Duration::from_secs(10));
    for side in 0..2 {
        assert!(net.ends[side].is_open());
        assert!(net.ended(side).is_empty());
    }
}

/// With nothing to send, heartbeats are all that shows a peer is there.
#[test]
fn an_idle_link_survives_a_network_that_loses_a_fifth_of_everything() {
    for seed in 0..10 {
        let mut net = Net::opened();
        net.seed = seed * 104_729 + 3;
        net.loss = 20;
        net.run(Duration::from_secs(600));
        assert!(net.ends.iter().all(RealtimeLink::is_open), "seed {seed}");
    }
}

#[test]
fn payloads_are_bounded_and_a_full_queue_refuses() {
    let mut net = Net::opened();
    let now = net.now;
    let end = &mut net.ends[0];
    assert_eq!(end.send_latest(now, 0, &[]), Err(RealtimeError::Size));
    assert_eq!(
        end.send_latest(now, 0, &[0; MAX_LATEST_BYTES + 1]),
        Err(RealtimeError::Size)
    );
    assert_eq!(
        end.send_reliable(now, &[0; MAX_RELIABLE_BYTES + 1]),
        Err(RealtimeError::Size)
    );
    let refused = (0..1100).find_map(|_| end.send_reliable(now, &[0; MAX_RELIABLE_BYTES]).err());
    assert_eq!(refused, Some(RealtimeError::Overflow));
    assert!(end.is_open());
    // One-byte messages fit the bytes a million times over, and each costs
    // this device far more than its byte.
    let end = &mut net.ends[1];
    let accepted = (0..100_000)
        .take_while(|_| end.send_reliable(now, &[1]).is_ok())
        .count();
    assert_eq!(accepted, MAX_RELIABLE_QUEUED);
}

#[test]
fn a_peer_sending_from_a_public_address_gets_nothing_sent_there() {
    let mut net = Net::new();
    net.connect();
    let public: SocketAddr = "8.8.8.8:9".parse().unwrap();
    let mut sent_there = 0;
    for _ in 0..400 {
        net.now += Duration::from_millis(50);
        let now = net.now;
        for end in &mut net.ends {
            end.handle_timeout(now);
        }
        while let Some(out) = net.ends[1].poll_transmit() {
            net.ends[0].handle_datagram(now, public, &out.bytes);
        }
        while let Some(out) = net.ends[0].poll_transmit() {
            sent_there += usize::from(out.destination == public);
            let source = net.addresses[0];
            net.ends[1].handle_datagram(now, source, &out.bytes);
        }
    }
    assert_eq!(sent_there, 0);
    assert!(!net.ends[0].is_open());
}

#[test]
fn a_description_never_prints_its_password() {
    let net = Net::new();
    let described = net.ends[0].description();
    let printed = format!("{described:?} {:?}", net.ends[0]);
    assert!(!printed.contains(&described.password));
    assert!(!printed.contains(&described.ufrag));
}

const DEVICES: usize = 3;

/// Three devices, each with one socket and a link to each of the others on
/// it. A device gives every datagram to both its links, as a host that shares
/// a socket does, and only the links can tell whose it is.
struct Room {
    /// `links[a][b]` is the link device `a` holds to device `b`.
    links: Vec<Vec<Option<RealtimeLink>>>,
    addresses: Vec<SocketAddr>,
    now: Instant,
    air: Vec<(Instant, usize, usize, Vec<u8>)>,
    /// `events[a][b]` is what `links[a][b]` told device `a`.
    events: Vec<Vec<Vec<(Instant, RealtimeEvent)>>>,
    /// A device whose packets, both ways, are all lost.
    gone: Option<usize>,
}

impl Room {
    fn opened() -> Self {
        let now = Instant::now();
        let addresses: Vec<SocketAddr> = (0..DEVICES)
            .map(|n| format!("192.168.1.{}:40000", 10 + n).parse().unwrap())
            .collect();
        let link = |a: usize, b: usize| {
            let role = if a < b {
                RealtimeRole::Offerer
            } else {
                RealtimeRole::Answerer
            };
            (a != b).then(|| RealtimeLink::new(addresses[a], role, now).unwrap())
        };
        let mut links: Vec<Vec<_>> = (0..DEVICES)
            .map(|a| (0..DEVICES).map(|b| link(a, b)).collect())
            .collect();
        for (a, b) in pairs() {
            let described = links[b][a].as_ref().unwrap().description().clone();
            let link = links[a][b].as_mut().unwrap();
            link.connect(&described, now).unwrap();
        }
        let mut room = Self {
            links,
            addresses,
            now,
            air: Vec::new(),
            events: vec![vec![Vec::new(); DEVICES]; DEVICES],
            gone: None,
        };
        room.run(Duration::from_secs(3));
        for (a, b) in pairs() {
            assert!(room.link(a, b).is_open(), "{a} to {b} did not open");
        }
        room
    }

    fn link(&mut self, from: usize, to: usize) -> &mut RealtimeLink {
        self.links[from][to].as_mut().unwrap()
    }

    fn collect(&mut self) {
        for (a, b) in pairs() {
            let link = self.links[a][b].as_mut().unwrap();
            while let Some(out) = link.poll_transmit() {
                let to = self.addresses.iter().position(|at| *at == out.destination);
                let to = to.expect("a packet left for nobody in the room");
                if self.gone != Some(a) && self.gone != Some(to) {
                    let at = self.now + Duration::from_millis(2);
                    self.air.push((at, a, to, out.bytes));
                }
            }
            while let Some(event) = link.poll_event() {
                self.events[a][b].push((self.now, event));
            }
        }
    }

    fn run(&mut self, span: Duration) {
        let until = self.now + span;
        loop {
            self.collect();
            let links = self.links.iter().flatten().flatten();
            let timers = links.filter_map(RealtimeLink::next_timeout);
            let next = self.air.iter().map(|(at, ..)| *at).chain(timers).min();
            let Some(next) = next.filter(|at| *at < until) else {
                self.now = until;
                return;
            };
            self.now = self.now.max(next);
            let now = self.now;
            let (due, later) = self.air.drain(..).partition(|(at, ..)| *at <= now);
            self.air = later;
            let due: Vec<_> = due;
            for (_, from, to, bytes) in due {
                for link in self.links[to].iter_mut().flatten() {
                    link.handle_datagram(now, self.addresses[from], &bytes);
                }
            }
            for link in self.links.iter_mut().flatten().flatten() {
                if link.next_timeout().is_some_and(|at| at <= now) {
                    link.handle_timeout(now);
                }
            }
        }
    }

    /// What arrived at `at` on its link to `from`, since the link opened.
    fn arrived(&self, at: usize, from: usize) -> Vec<RealtimeEvent> {
        let events = self.events[at][from].iter().map(|(_, event)| event);
        events
            .filter(|event| **event != RealtimeEvent::Open)
            .cloned()
            .collect()
    }
}

/// Every ordered pair of different devices.
fn pairs() -> impl Iterator<Item = (usize, usize)> {
    (0..DEVICES).flat_map(|a| (0..DEVICES).filter_map(move |b| (a != b).then_some((a, b))))
}

/// A group is a set of links (ADR 0040). Everything arrives on the link it
/// was sent on and on no other, though each device has one socket.
#[test]
fn three_devices_hold_a_link_to_each_other_on_one_socket_each() {
    let mut room = Room::opened();
    for (a, b) in pairs() {
        let now = room.now;
        let name = [a as u8, b as u8];
        room.link(a, b).send_latest(now, 0, &name).unwrap();
        room.link(a, b).send_reliable(now, &name).unwrap();
    }
    room.run(Duration::from_millis(50));
    for (a, b) in pairs() {
        let bytes = vec![b as u8, a as u8];
        let arrived = room.arrived(a, b);
        assert_eq!(arrived.len(), 2, "{b} to {a}: {arrived:?}");
        assert!(arrived.contains(&RealtimeEvent::Reliable {
            bytes: bytes.clone()
        }));
        assert!(arrived.contains(&RealtimeEvent::Latest { key: 0, bytes }));
    }
}

/// One member that vanishes ends its own links. The other two carry on, and
/// nothing between them is late while its messages go unanswered.
#[test]
fn a_member_that_vanishes_never_delays_or_ends_the_others() {
    let mut room = Room::opened();
    room.gone = Some(2);
    let mut sent = Vec::new();
    for n in 0..600u32 {
        let now = room.now;
        sent.push(now);
        for to in [1, 2] {
            // The link to the one that left ends on the way.
            let sending = room.link(0, to).send_reliable(now, &n.to_be_bytes());
            assert!(to == 2 || sending.is_ok());
        }
        room.run(Duration::from_millis(100));
    }
    for (a, b) in [(0, 2), (1, 2)] {
        let ended = RealtimeEvent::Ended(RealtimeEnd::Lost);
        assert_eq!(room.arrived(a, b).last(), Some(&ended));
    }
    assert!(room.link(0, 1).is_open() && room.link(1, 0).is_open());
    let expected: Vec<_> = (0..600u32)
        .map(|n| RealtimeEvent::Reliable {
            bytes: n.to_be_bytes().to_vec(),
        })
        .collect();
    assert_eq!(room.arrived(1, 0), expected);
    let arrivals = room.events[1][0].iter().skip(1).map(|(at, _)| *at);
    let worst = arrivals.zip(&sent).map(|(at, sent)| at - *sent).max();
    assert_eq!(worst, Some(Duration::from_millis(2)));
}

/// Values of the largest size, with packets lost. SCTP counts a lost frame as
/// held until it drops it, and writes wait on that count: before a lifetime
/// dropped them, two lost frames stopped the link for SCTP's one-second timer,
/// and the reliable messages with it.
#[test]
fn a_lost_full_size_value_holds_the_link_for_at_most_its_lifetime() {
    for (loss, late) in [(1, 0), (5, 0), (1, 1), (1, 5), (1, 16)] {
        let mut net = Net::opened();
        net.loss = loss;
        net.late = Duration::from_millis(late);
        let mut sent = Vec::new();
        let mut value = vec![0u8; MAX_LATEST_BYTES];
        for n in 0..3000u32 {
            value[..4].copy_from_slice(&n.to_be_bytes());
            let now = net.now;
            net.ends[0].send_latest(now, 0, &value).unwrap();
            if n % 12 == 0 {
                sent.push(now);
                let count = (sent.len() - 1) as u32;
                net.ends[0]
                    .send_reliable(now, &count.to_be_bytes())
                    .unwrap();
            }
            net.run(Duration::from_millis(8));
        }
        net.run(Duration::from_secs(2));
        let values = net.latest(1, 0);
        let gap = values.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap();
        assert!(
            gap < Duration::from_millis(250),
            "{loss}%: values stopped for {gap:?}"
        );
        let arrivals = net.events[1].iter().filter_map(|(at, event)| match event {
            RealtimeEvent::Reliable { bytes } => {
                let n = u32::from_be_bytes(bytes[..4].try_into().unwrap());
                Some(at.duration_since(sent[n as usize]))
            }
            _ => None,
        });
        let worst = arrivals.max().unwrap();
        assert_eq!(net.reliable(1).len(), sent.len());
        assert!(
            worst < Duration::from_millis(400),
            "{loss}%: a message took {worst:?}"
        );
    }
}

/// The same on hosts whose timers are 50 ms late. A datagram that arrives
/// first moves the clock past a lost frame's lifetime, and the frame must be
/// dropped then, not at the next timer.
#[test]
fn a_late_host_still_drops_a_lost_value_on_time() {
    for seed in 0..10 {
        let mut net = Net::opened();
        net.seed = seed * 7919 + 1;
        net.loss = 2;
        net.late = Duration::from_millis(50);
        for n in 0..3000u32 {
            let mut value = vec![0u8; MAX_LATEST_BYTES];
            value[..4].copy_from_slice(&n.to_be_bytes());
            let now = net.now;
            net.ends[0].send_latest(now, 0, &value).unwrap();
            net.run(Duration::from_millis(8));
        }
        let values = net.latest(1, 0);
        let gap = values.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap();
        assert!(gap < Duration::from_millis(250), "seed {seed}: {gap:?}");
    }
}

/// The round trip grows from 4 to 90 ms after the link has measured it.
/// Without a resend wait that stays doubled until a message sent once is
/// acknowledged, every message went twice or three times, and none could
/// measure the new round trip.
#[test]
fn a_round_trip_that_grows_is_learned_and_messages_go_once() {
    let mut net = Net::opened();
    let message = [5u8; 400];
    for _ in 0..50 {
        let now = net.now;
        net.ends[0].send_reliable(now, &message).unwrap();
        net.run(Duration::from_millis(50));
    }
    net.delay = Duration::from_millis(45);
    let before = net.sent_larger_than(message.len());
    for _ in 0..400 {
        let now = net.now;
        net.ends[0].send_reliable(now, &message).unwrap();
        net.run(Duration::from_millis(50));
    }
    net.run(Duration::from_secs(2));
    assert_eq!(net.reliable_count(1), 450);
    let writes = net.sent_larger_than(message.len()) - before;
    assert!(writes <= 420, "{writes} writes for 400 messages");
}

/// A backlog of reliable messages on a slow network. Latest values take turns
/// with them, where before they waited until the backlog had drained.
#[test]
fn a_reliable_backlog_never_stops_latest_values() {
    let mut net = Net::opened();
    net.rate = Some(100_000);
    let now = net.now;
    for _ in 0..1000 {
        net.ends[0]
            .send_reliable(now, &[1; MAX_RELIABLE_BYTES])
            .unwrap();
    }
    let start = net.now;
    for n in 0..500u32 {
        let now = net.now;
        net.ends[0].send_latest(now, 0, &n.to_be_bytes()).unwrap();
        net.run(Duration::from_millis(8));
    }
    let values = net.latest(1, 0);
    let first = values[0].0.duration_since(start);
    let gap = values.windows(2).map(|w| w[1].0 - w[0].0).max().unwrap();
    assert!(
        first < Duration::from_millis(100),
        "the first value took {first:?}"
    );
    assert!(
        gap < Duration::from_millis(100),
        "values stopped for {gap:?}"
    );
    assert!(net.reliable_count(1) > 0, "the backlog did not move");
}

/// Packets a second the first side sends over the last 5 of 20 seconds, with
/// 8-byte values both ways, this much delay each way, and this loss.
fn packets_a_second_at(delay: Duration, hz: u32, loss: u32, seed: u32) -> usize {
    let mut net = Net::opened();
    net.delay = delay;
    net.loss = loss;
    net.seed = seed;
    let mut counted = 0;
    for n in 0..hz * 20 {
        if n == hz * 15 {
            counted = net.sent;
        }
        for side in 0..2 {
            let now = net.now;
            net.ends[side]
                .send_latest(now, 0, &n.to_be_bytes())
                .unwrap();
        }
        net.run(Duration::from_secs(1) / hz);
    }
    assert!(net.ends.iter().all(RealtimeLink::is_open));
    (net.sent - counted) as usize / 5
}

/// A frame that expires before its acknowledgement returns makes sctp-proto
/// answer every later acknowledgement with a FORWARD TSN, and its peer answer
/// each of those at once. With one lifetime of 150 ms, 100 ms each way made
/// 10,000 packets a second at 60 values and 21,000 at 125.
#[test]
fn a_long_round_trip_does_not_flood_the_network() {
    for hz in [60, 125] {
        for each_way in [2, 60, 84, 100, 200, 300] {
            let rate = packets_a_second_at(Duration::from_millis(each_way), hz, 0, 7);
            assert!(
                rate < hz as usize * 2 + 30,
                "{hz} values, {each_way} ms each way: {rate} packets a second"
            );
        }
    }
}

/// Loss brings the flood on sooner: a lost acknowledgement leaves a frame to
/// expire though it arrived. At the limits ADR 0040 gives, a network that
/// loses packets costs a few times the packets of one that does not: over 20
/// loss patterns, at most 3.5 times. Past them the cost grows fast, and does
/// not grow evenly with the delay: at 5% loss, 75 ms each way made up to 2,273
/// packets a second and 125 ms up to 3,456. So the cells are the limits
/// themselves, over several patterns.
#[test]
fn a_lossy_network_within_its_limits_does_not_flood() {
    for (each_way, loss) in [(150, 1), (50, 5)] {
        for hz in [125, 250] {
            for seed in 0..5 {
                let delay = Duration::from_millis(each_way);
                let rate = packets_a_second_at(delay, hz, loss, seed * 7919 + 1);
                assert!(
                    rate < hz as usize * 6 + 30,
                    "{hz} values, {each_way} ms each way, {loss}%, seed {seed}: \
                     {rate} packets a second"
                );
            }
        }
    }
}

/// On a slow network that loses packets the link's own queue lengthens the
/// round trip, which set off the same flood with no long delay at all and
/// left values over 3 seconds late.
#[test]
fn a_slow_network_that_loses_packets_stays_on_time_both_ways() {
    for (rate, loss) in [(45_000, 5), (30_000, 1), (20_000, 1)] {
        let cell = Cell {
            size: 8,
            hz: 250,
            both: true,
            delay: 10,
            rate: Some(rate),
            loss,
        };
        let measured = cell.measure();
        assert!(
            measured.worst < Duration::from_millis(300) && measured.packets < 600,
            "{rate} B/s, {loss}% loss: worst {:?}, {} packets a second",
            measured.worst,
            measured.packets
        );
    }
}

/// The delay of a working network jumps for three seconds and falls back, as
/// a phone's radio does. Frames on the way when it jumps expire early, and
/// what that starts must die out rather than feed itself.
#[test]
fn a_spike_in_delay_leaves_nothing_behind() {
    for rate in [None, Some(60_000)] {
        for spike in [100, 200, 300] {
            let mut net = Net::opened();
            net.rate = rate;
            let mut sent = Vec::new();
            let mut busiest = 0;
            let mut last = 0;
            for second in 0..12u64 {
                let spiked = (3..6).contains(&second);
                net.delay = Duration::from_millis(if spiked { spike } else { 3 });
                let before = net.sent;
                for _ in 0..125 {
                    let n = sent.len() as u32;
                    sent.push(net.now);
                    for side in 0..2 {
                        let now = net.now;
                        net.ends[side]
                            .send_latest(now, 0, &n.to_be_bytes())
                            .unwrap();
                    }
                    net.run(Duration::from_millis(8));
                }
                last = net.sent - before;
                busiest = busiest.max(last);
            }
            let late = net
                .latest(1, 0)
                .iter()
                .filter(|(_, n)| *n >= 125 * 8)
                .map(|(at, n)| at.duration_since(sent[*n as usize]))
                .max()
                .unwrap();
            let case = format!("{rate:?} B/s, {spike} ms");
            assert!(busiest < 1500, "{case}: {busiest} packets in a second");
            assert!(
                last < 260,
                "{case}: still {last} packets in the last second"
            );
            assert!(
                late < Duration::from_millis(50),
                "{case}: still {late:?} late"
            );
        }
    }
}

/// The budget follows the network. Two full frames a round trip let a third
/// of these through at 20 ms each way with nothing lost, and 2 lost frames
/// stopped the rest until they expired.
///
/// Over several loss patterns, because where the losses fall decides the
/// worst value, and one pattern alone passed or failed by luck.
#[test]
fn large_values_use_a_network_that_has_room() {
    for (delay, loss, least) in [(20, 0, 60), (2, 5, 85), (5, 1, 95)] {
        let cell = Cell {
            size: MAX_LATEST_BYTES,
            hz: 125,
            both: false,
            delay,
            rate: None,
            loss,
        };
        for seed in 0..5 {
            let measured = cell.measure_with_seed(seed * 7919 + 1);
            let case = format!("{delay} ms, {loss}%, seed {seed}");
            assert!(
                measured.share >= least && measured.median == Duration::from_millis(delay),
                "{case}: {}% arrived, median {:?}",
                measured.share,
                measured.median
            );
            // What waits inside SCTP cannot be replaced, and comes late.
            assert!(
                measured.worst < Duration::from_millis(delay + 40),
                "{case}: worst {:?}",
                measured.worst
            );
        }
    }
}

/// Large values on networks that lose a tenth and a fifth of everything. A
/// lifetime past SCTP's one-second timer let it shrink its window to one
/// packet, heartbeats waited behind what it held, and a quarter of these
/// links ended though both ends were there.
#[test]
fn heavy_loss_never_ends_a_busy_link() {
    for (delay, rate, loss, jitter) in [(40, Some(45_000), 10, 0), (2, None, 20, 10)] {
        for seed in 0..20 {
            let mut net = Net::opened();
            net.seed = seed * 7919 + 1;
            net.delay = Duration::from_millis(delay);
            net.rate = rate;
            net.loss = loss;
            net.jitter = Duration::from_millis(jitter);
            for n in 0..125 * 30u32 {
                for side in 0..2 {
                    let now = net.now;
                    let sent = net.ends[side].send_latest(now, 0, &[1; MAX_LATEST_BYTES]);
                    assert!(sent.is_ok(), "{loss}%, seed {seed}: ended at value {n}");
                }
                net.run(Duration::from_millis(8));
            }
        }
    }
}

/// Twenty keys that change together, 60 times a second. Values that wait
/// share a frame: with one frame each, the overhead charged for every frame
/// spent the budget and 60% arrived.
#[test]
fn values_under_many_keys_share_frames() {
    let mut net = Net::opened();
    net.delay = Duration::from_millis(20);
    net.loss = 1;
    for n in 0..60 * 20u32 {
        for side in 0..2 {
            for key in 0..20 {
                let now = net.now;
                net.ends[side]
                    .send_latest(now, key, &[n; 3].map(u32::to_be_bytes).concat())
                    .unwrap();
            }
        }
        net.run(Duration::from_secs(1) / 60);
    }
    let arrived: usize = (0..20).map(|key| net.latest(1, key).len()).sum();
    let share = arrived * 100 / (60 * 20 * 20);
    assert!(share > 80, "{share}% arrived");
}

/// The largest frame there is must fit one datagram on any network.
#[test]
fn no_packet_is_larger_than_the_smallest_ipv6_network_carries() {
    let mut net = Net::opened();
    net.loss = 10;
    for n in 0..200u32 {
        for side in 0..2 {
            let now = net.now;
            for key in 0..3 {
                let _ = net.ends[side].send_latest(now, key, &[n as u8; MAX_LATEST_BYTES]);
            }
            net.ends[side]
                .send_reliable(now, &[n as u8; MAX_RELIABLE_BYTES])
                .unwrap();
        }
        net.run(Duration::from_millis(20));
    }
    let largest = net.sizes.iter().max().unwrap();
    // 1,280 less the IPv6 and UDP headers.
    assert!(*largest > MAX_LATEST_BYTES && *largest <= 1232, "{largest}");
}

/// Link-local IPv6, as the platform reports it: with the interface's scope on
/// the bound address and on every source. A description has no scope, so the
/// link takes the peer's from its own socket.
#[test]
fn a_scoped_link_local_link_opens() {
    let mut net = Net::at([
        "[fe80::1%5]:40000".parse().unwrap(),
        "[fe80::2%5]:41000".parse().unwrap(),
    ]);
    net.connect();
    net.run(Duration::from_secs(3));
    assert!(net.ends.iter().all(RealtimeLink::is_open));
    let now = net.now;
    net.ends[0].send_reliable(now, &7u32.to_be_bytes()).unwrap();
    net.run(Duration::from_millis(50));
    assert_eq!(net.reliable(1), vec![7]);
}

/// What one network does to latest values.
struct Cell {
    size: usize,
    hz: u32,
    both: bool,
    delay: u64,
    rate: Option<u64>,
    loss: u32,
}

struct Measured {
    /// Values that arrived, out of 100 sent.
    share: usize,
    median: Duration,
    late: Duration,
    worst: Duration,
    /// Packets and bytes a second from the first side.
    packets: usize,
    bytes: usize,
}

impl Cell {
    /// Sends for 30 seconds and looks at the values of the last 10, by when
    /// a delay that grows has grown.
    fn measure(&self) -> Measured {
        self.measure_with_seed(7)
    }

    /// The same, with the loss pattern `seed` gives.
    fn measure_with_seed(&self, seed: u32) -> Measured {
        let mut net = Net::opened();
        net.seed = seed;
        net.delay = Duration::from_millis(self.delay);
        net.rate = self.rate;
        net.loss = self.loss;
        let mut value = vec![0u8; self.size];
        let mut sent = Vec::new();
        let from = self.hz * 20;
        let mut before = 0;
        for n in 0..self.hz * 30 {
            if n == from {
                before = net.sizes.len();
            }
            value[..4].copy_from_slice(&n.to_be_bytes());
            sent.push(net.now);
            for side in 0..=usize::from(self.both) {
                let now = net.now;
                net.ends[side].send_latest(now, 0, &value).unwrap();
            }
            net.run(Duration::from_secs(1) / self.hz);
        }
        let sizes = net.sizes[before..].to_vec();
        net.run(Duration::from_secs(2));
        let mut late: Vec<Duration> = net
            .latest(1, 0)
            .iter()
            .filter(|(_, n)| *n >= from)
            .map(|(at, n)| at.duration_since(sent[*n as usize]))
            .collect();
        late.sort();
        Measured {
            share: late.len() * 100 / (self.hz as usize * 10),
            median: late.get(late.len() / 2).copied().unwrap_or(Duration::MAX),
            late: late
                .get(late.len() * 99 / 100)
                .copied()
                .unwrap_or(Duration::MAX),
            worst: late.last().copied().unwrap_or(Duration::MAX),
            packets: sizes.len() / 10,
            bytes: sizes.iter().sum::<usize>() / 10,
        }
    }
}

/// The tables of ADR 0040 for latest values.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_latest_values_across_networks() {
    println!("size   hz both delay   rate loss | share median    99%  worst  pkt/s  kB/s");
    for (size, hz) in [(8, 60), (8, 250), (400, 125), (1024, 125)] {
        for both in [false, true] {
            for delay in [2, 20, 40, 100, 200] {
                for rate in [None, Some(150_000), Some(45_000), Some(20_000)] {
                    for loss in [0, 1, 5] {
                        let cell = Cell {
                            size,
                            hz,
                            both,
                            delay,
                            rate,
                            loss,
                        };
                        let m = cell.measure();
                        println!(
                            "{size:4} {hz:4} {both:5} {delay:4} {:6} {loss:3} | {:4}% {:6} {:6} {:6} {:6} {:5}",
                            rate.map_or("-".into(), |r| (r / 1000).to_string()),
                            m.share, m.median.as_millis(), m.late.as_millis(), m.worst.as_millis(),
                            m.packets, m.bytes / 1000
                        );
                    }
                }
            }
        }
    }
}
