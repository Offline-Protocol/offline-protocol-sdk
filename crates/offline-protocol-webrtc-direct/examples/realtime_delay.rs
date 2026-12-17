//! Measures the real-time link over real UDP sockets on one machine: 125
//! latest values and 10 reliable messages a second, for 20 seconds.
//!
//! `cargo run --release -p offline-protocol-webrtc-direct --example realtime_delay`
//!
//! Add `-- values` to send latest values alone. Nothing then answers the
//! sender but heartbeats, which is how a pointer uses the link.
//!
//! Both ends are on this machine's network address, so this measures the
//! link, its encryption and the sockets, and no radio.
#![allow(clippy::unwrap_used, clippy::print_stdout)]

use std::net::UdpSocket;
use std::sync::mpsc;
use std::thread;

use offline_protocol_core::time::{Duration, Instant};
use offline_protocol_webrtc_direct::realtime::{
    RealtimeDescription, RealtimeEvent, RealtimeLink, RealtimeRole,
};

fn bound() -> UdpSocket {
    // Connecting a UDP socket sends nothing; it only picks the address.
    let probe = UdpSocket::bind("0.0.0.0:0").unwrap();
    probe.connect("192.0.2.1:9").unwrap();
    UdpSocket::bind((probe.local_addr().unwrap().ip(), 0)).unwrap()
}

/// Waits for a datagram or the link's timer, at most `limit`.
fn turn(link: &mut RealtimeLink, socket: &UdpSocket, limit: Duration) {
    let flush = |link: &mut RealtimeLink| {
        while let Some(out) = link.poll_transmit() {
            let _ = socket.send_to(&out.bytes, out.destination);
        }
    };
    flush(link);
    let now = Instant::now();
    let wait = link
        .next_timeout()
        .map_or(limit, |at| at.saturating_duration_since(now).min(limit));
    socket
        .set_read_timeout(Some(wait.max(Duration::from_micros(200))))
        .unwrap();
    let mut buffer = [0u8; 2048];
    if let Ok((n, source)) = socket.recv_from(&mut buffer) {
        link.handle_datagram(Instant::now(), source, &buffer[..n]);
    }
    let now = Instant::now();
    if link.next_timeout().is_some_and(|at| at <= now) {
        link.handle_timeout(now);
    }
    flush(link);
}

fn report(name: &str, sent: usize, mut delays: Vec<u64>) {
    delays.sort_unstable();
    let at = |p: usize| delays[(delays.len() - 1) * p / 100] as f64 / 1000.0;
    println!(
        "{name}: {} of {sent}, median {:.2} ms, 95% {:.2} ms, 99% {:.2} ms, worst {:.2} ms",
        delays.len(),
        at(50),
        at(95),
        at(99),
        at(100)
    );
}

fn main() {
    let values_only = std::env::args().any(|arg| arg == "values");
    let start = Instant::now();
    let micros = move || Instant::now().duration_since(start).as_micros() as u64;
    let (here, there) = (bound(), bound());
    let now = Instant::now();
    let mut sender =
        RealtimeLink::new(here.local_addr().unwrap(), RealtimeRole::Offerer, now).unwrap();
    let mut receiver =
        RealtimeLink::new(there.local_addr().unwrap(), RealtimeRole::Answerer, now).unwrap();
    let described: [RealtimeDescription; 2] =
        [sender.description().clone(), receiver.description().clone()];
    sender.connect(&described[1], now).unwrap();
    receiver.connect(&described[0], now).unwrap();

    let (results, collected) = mpsc::channel();
    let receiving = thread::spawn(move || {
        let (mut latest, mut reliable) = (Vec::new(), Vec::new());
        loop {
            turn(&mut receiver, &there, Duration::from_millis(50));
            while let Some(event) = receiver.poll_event() {
                let delay =
                    |bytes: &[u8]| micros() - u64::from_be_bytes(bytes[..8].try_into().unwrap());
                match event {
                    RealtimeEvent::Latest { bytes, .. } => latest.push(delay(&bytes)),
                    RealtimeEvent::Reliable { bytes } => reliable.push(delay(&bytes)),
                    RealtimeEvent::Open => {}
                    RealtimeEvent::Ended(_) => {
                        results.send((latest, reliable)).unwrap();
                        return;
                    }
                }
            }
        }
    });

    while !sender.is_open() {
        turn(&mut sender, &here, Duration::from_millis(50));
    }
    println!("open after {:.0} ms", micros() as f64 / 1000.0);
    let (mut values, mut messages) = (0, 0);
    let mut next = Instant::now();
    let end = next + Duration::from_secs(20);
    while next < end {
        sender
            .send_latest(Instant::now(), 0, &micros().to_be_bytes())
            .unwrap();
        values += 1;
        if values % 12 == 0 && !values_only {
            sender
                .send_reliable(Instant::now(), &micros().to_be_bytes())
                .unwrap();
            messages += 1;
        }
        next += Duration::from_millis(8);
        while Instant::now() < next {
            let left = next.saturating_duration_since(Instant::now());
            turn(&mut sender, &here, left);
        }
    }
    sender.close();
    turn(&mut sender, &here, Duration::from_millis(50));
    receiving.join().unwrap();
    let (latest, reliable) = collected.recv().unwrap();
    report("latest", values, latest);
    if messages > 0 {
        report("reliable", messages, reliable);
    }
}
