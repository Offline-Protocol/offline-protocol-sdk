//! `realtime_*`: real-time links behind the FFI (ADR 0040). The link is
//! pinned in `offline-protocol-webrtc-direct` and the sealed frames in the
//! engine. These pin what is between them: offers, answers, ownership and
//! endings.

use super::*;

#[cfg(not(feature = "webrtc-direct"))]
#[test]
fn without_the_feature_every_method_refuses_or_has_nothing() {
    let device = OfflineProtocol::new(create_test_config()).unwrap();
    let link = || "0".repeat(32);
    let ip = || "192.168.1.10".to_string();
    let refusals = [
        device.realtime_open("peer".into(), ip(), 40000).err(),
        device.realtime_accept(link(), ip(), 40000).err(),
        device.realtime_send_latest(link(), 0, vec![1]).err(),
        device.realtime_send_reliable(link(), vec![1]).err(),
        device
            .realtime_datagram_received(link(), ip(), 1, vec![1])
            .err(),
    ];
    for refusal in refusals {
        let Some(ProtocolError::InvalidState(message)) = refusal else {
            panic!("not refused: {refusal:?}");
        };
        assert!(message.contains("webrtc-direct feature"), "{message}");
    }
    device.realtime_close(link());
    assert!(device.realtime_next_datagram(link()).is_none());
    assert!(device.realtime_next_event(link()).is_none());
    assert!(device.realtime_tick(link()).is_none());
}

#[cfg(feature = "webrtc-direct")]
mod with_the_feature {
    use super::*;
    use crate::realtime::Realtime;
    use offline_protocol::realtime::{RealtimeBody, RealtimeSignal};
    use std::cell::RefCell;

    struct Device {
        name: &'static str,
        ip: &'static str,
        links: Realtime,
    }

    impl Device {
        fn new(name: &'static str, ip: &'static str) -> Self {
            let config = offline_protocol::ProtocolConfig::new("app", name);
            let mut protocol = offline_protocol::OfflineProtocol::new(config).unwrap();
            let links = Realtime::new(&mut protocol);
            Self { name, ip, links }
        }

        /// What the engine does with a frame: hands it to `to` as this
        /// device's.
        fn to<'a>(
            &'a self,
            to: &'a Device,
        ) -> impl Fn(&str, &str, RealtimeBody) -> Result<(), ProtocolError> + 'a {
            move |peer, link, body| {
                assert_eq!(peer, to.name);
                to.links.inbox().push(RealtimeSignal::Frame {
                    peer: self.name.to_string(),
                    link: link.to_string(),
                    body,
                });
                Ok(())
            }
        }

        fn events(&self, link: &str) -> Vec<RealtimeEvent> {
            std::iter::from_fn(|| self.links.next_event(link)).collect()
        }
    }

    fn pair() -> (Device, Device) {
        (
            Device::new("alice", "192.168.1.10"),
            Device::new("bob", "192.168.1.11"),
        )
    }

    /// Moves datagrams between the two until each has reported `wanted`
    /// events, and returns them, `a`'s first. A busy machine takes as long as
    /// it takes; only a link that never gets there fails.
    fn pump(a: &Device, b: &Device, link: &str, wanted: [usize; 2]) -> [Vec<RealtimeEvent>; 2] {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let mut seen = [Vec::new(), Vec::new()];
        loop {
            for (from, to) in [(a, b), (b, a)] {
                from.links.tick(link);
                while let Some(out) = from.links.next_datagram(link) {
                    if out.destination_ip == to.ip {
                        let _ = to.links.datagram_received(link, from.ip, 4000, &out.data);
                    }
                }
            }
            for (device, seen) in [a, b].into_iter().zip(&mut seen) {
                while seen.len() < wanted[0].max(wanted[1]) {
                    let Some(event) = device.links.next_event(link) else {
                        break;
                    };
                    seen.push(event);
                }
            }
            if seen[0].len() >= wanted[0] && seen[1].len() >= wanted[1] {
                return seen;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "waited for {wanted:?} events, got {seen:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn assert_opens(a: &Device, b: &Device, link: &str) {
        for events in pump(a, b, link, [1, 1]) {
            let kinds: Vec<_> = events.into_iter().map(|e| e.kind).collect();
            assert_eq!(kinds, [RealtimeEventKind::Open]);
        }
    }

    fn opened() -> (Device, Device, String) {
        let (a, b) = pair();
        let link = a.links.open("bob", a.ip, 4000, a.to(&b)).unwrap();
        b.links.accept(&link, b.ip, 4000, b.to(&a)).unwrap();
        assert_opens(&a, &b, &link);
        (a, b, link)
    }

    fn reason(events: &[RealtimeEvent]) -> Option<&str> {
        match events {
            [RealtimeEvent {
                kind: RealtimeEventKind::Ended,
                reason,
                ..
            }] => reason.as_deref(),
            _ => None,
        }
    }

    #[test]
    fn an_accepted_link_carries_both_ways_and_a_close_frees_both_ends() {
        let (a, b, link) = opened();
        a.links.send_latest(&link, 3, b"here").unwrap();
        a.links.send_reliable(&link, b"key").unwrap();
        b.links.send_reliable(&link, b"back").unwrap();
        let [back, mut got] = pump(&a, &b, &link, [1, 2]);
        got.sort_by_key(|event| event.kind == RealtimeEventKind::Reliable);
        assert_eq!(got[0].kind, RealtimeEventKind::Latest);
        assert_eq!(
            (got[0].key, got[0].data.as_deref()),
            (Some(3), Some(&b"here"[..]))
        );
        assert_eq!(got[1].data.as_deref(), Some(&b"key"[..]));
        assert_eq!(back[0].data.as_deref(), Some(&b"back"[..]));

        a.links.close(&link, |_, _, _| {
            panic!("an open link tells the peer itself")
        });
        let [here, there] = pump(&a, &b, &link, [1, 1]);
        assert_eq!(reason(&here), Some("closed"));
        assert_eq!(reason(&there), Some("lost"));
        for device in [&a, &b] {
            assert_eq!(device.links.tick(&link), None);
            assert!(device.links.send_reliable(&link, b"x").is_err());
        }
    }

    #[test]
    fn a_declined_offer_ends_the_offerers_link() {
        let (a, b) = pair();
        let link = a.links.open("bob", a.ip, 4000, a.to(&b)).unwrap();
        b.links.close(&link, b.to(&a));
        assert!(b.links.accept(&link, b.ip, 4000, b.to(&a)).is_err());
        a.links.tick(&link);
        assert_eq!(reason(&a.events(&link)), Some("declined"));
    }

    #[test]
    fn a_withdrawn_offer_cannot_be_accepted() {
        let (a, b) = pair();
        let link = a.links.open("bob", a.ip, 4000, a.to(&b)).unwrap();
        a.links.close(&link, a.to(&b));
        assert!(b.links.accept(&link, b.ip, 4000, b.to(&a)).is_err());
    }

    /// Link ids are the peers' to choose, so a third device that learns one
    /// must not be able to answer, close or replace it.
    #[test]
    fn a_third_device_cannot_touch_a_link_by_its_id() {
        let (a, b) = pair();
        let eve = Device::new("eve", "192.168.1.12");
        let stolen = RefCell::new(None);
        let link = a.links.open("bob", a.ip, 4000, a.to(&b)).unwrap();
        eve.links
            .open("x", eve.ip, 4000, |_, _, body| {
                if let RealtimeBody::Offer(description) = body {
                    *stolen.borrow_mut() = Some(description);
                }
                Ok(())
            })
            .unwrap();
        let hers = stolen.into_inner().unwrap();
        for body in [
            RealtimeBody::Answer(hers.clone()),
            RealtimeBody::Offer(hers.clone()),
            RealtimeBody::Close,
        ] {
            for device in [&a, &b] {
                eve.to_anyone(device, &link, body.clone());
            }
        }
        b.links.accept(&link, b.ip, 4000, b.to(&a)).unwrap();
        assert_opens(&a, &b, &link);
    }

    impl Device {
        fn to_anyone(&self, to: &Device, link: &str, body: RealtimeBody) {
            to.links.inbox().push(RealtimeSignal::Frame {
                peer: self.name.to_string(),
                link: link.to_string(),
                body,
            });
        }
    }

    #[test]
    fn a_peer_that_keeps_offering_holds_one_offer() {
        let (a, b) = pair();
        let eve = Device::new("eve", "192.168.1.12");
        let link = a.links.open("bob", a.ip, 4000, a.to(&b)).unwrap();
        let hers: Vec<String> = (0..8)
            .map(|_| eve.links.open("bob", eve.ip, 4000, eve.to(&b)).unwrap())
            .collect();
        assert!(b.links.accept(&hers[0], b.ip, 4000, b.to(&eve)).is_err());
        b.links.accept(&link, b.ip, 4000, b.to(&a)).unwrap();
        b.links.accept(&hers[7], b.ip, 4001, b.to(&eve)).unwrap();
    }

    #[test]
    fn blocking_ends_an_open_link_and_a_waiting_offer() {
        let (a, b, link) = opened();
        let waiting = a.links.open("bob", a.ip, 4001, a.to(&b)).unwrap();
        b.links.inbox().push(RealtimeSignal::Blocked {
            peer: "alice".to_string(),
        });
        b.links.tick(&link);
        assert_eq!(reason(&b.events(&link)), Some("blocked"));
        assert!(b.links.accept(&waiting, b.ip, 4001, b.to(&a)).is_err());
    }

    #[test]
    fn an_offer_that_cannot_be_sent_holds_nothing() {
        let (a, _) = pair();
        let ids = RefCell::new(Vec::new());
        for _ in 0..20 {
            let refused = a.links.open("bob", a.ip, 4000, |_, link, _| {
                ids.borrow_mut().push(link.to_string());
                Err(ProtocolError::InvalidState("no link".into()))
            });
            assert!(matches!(refused, Err(ProtocolError::InvalidState(m)) if m == "no link"));
        }
        assert!(ids.borrow().iter().all(|id| a.links.tick(id).is_none()));
    }

    #[test]
    fn an_address_no_link_can_use_is_refused() {
        let (a, _) = pair();
        for ip in ["8.8.8.8", "0.0.0.0", "not an address"] {
            let refused = a
                .links
                .open("bob", ip, 4000, |_, _, _| panic!("offered {ip}"));
            assert!(matches!(refused, Err(ProtocolError::InvalidArgument(_))));
        }
    }
}
