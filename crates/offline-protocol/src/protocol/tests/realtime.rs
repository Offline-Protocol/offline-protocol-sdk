//! The real-time link's setup frames through two real engines (ADR 0040):
//! what the engine adds is the gates, the sealing and the routing.

use offline_protocol_transport::TransportType;

use super::fast_link::{pair, Node};
use crate::protocol::prefixes::internal_prefixes;
use crate::realtime::{new_link_id, RealtimeBody, RealtimeDescription, RealtimeSignal};
use crate::{Error, Event};

fn description() -> RealtimeDescription {
    RealtimeDescription {
        host: "192.168.1.4".to_string(),
        port: 4000,
        certhash: "ab".repeat(32),
        ufrag: "u".repeat(16),
        password: "topsecretpassword".to_string(),
    }
}

fn enabled() -> (Node, Node) {
    let (mut alice, mut bob) = pair();
    for (node, peer) in [
        (&mut alice, bob.address.clone()),
        (&mut bob, crate::protocol::tests::id("alice")),
    ] {
        node.protocol.enable_realtime();
        node.protocol.peer_realtime.insert(peer);
    }
    (alice, bob)
}

fn offers(node: &Node) -> Vec<(String, String)> {
    let events = node.events.lock().unwrap();
    events
        .iter()
        .filter_map(|event| match event {
            Event::RealtimeLinkOffered {
                peer_id, link_id, ..
            } => Some((peer_id.clone(), link_id.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn an_offer_is_sealed_sent_once_and_reaches_the_inbox_and_the_application() {
    let (mut alice, mut bob) = enabled();
    let inbox = bob.protocol.enable_realtime();
    let link = new_link_id();
    let offer = RealtimeBody::Offer(description());
    alice
        .protocol
        .send_realtime_signal(&bob.address, &link, offer.clone())
        .unwrap();
    let sent = alice.take_sent();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].content.starts_with(internal_prefixes::ENCRYPTED));
    assert!(!sent[0].content.contains("topsecret"));
    assert!(!sent[0].requires_ack);

    bob.deliver(sent);
    assert_eq!(offers(&bob), [(alice.address.clone(), link.clone())]);
    assert_eq!(
        inbox.take(),
        Some(RealtimeSignal::Frame {
            peer: alice.address.clone(),
            link,
            body: offer,
        })
    );
    assert!(bob.take_sent().is_empty(), "an offer is not acknowledged");
    let events = format!("{:?}", bob.events.lock().unwrap());
    assert!(!events.contains("topsecret"));
    assert!(
        !bob.events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::MessageReceived { .. })),
        "a setup frame was shown as a message"
    );
}

#[test]
fn an_offer_says_whether_it_comes_from_one_of_the_users_own_devices() {
    let flags = |node: &Node| -> Vec<bool> {
        node.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                Event::RealtimeLinkOffered { linked_device, .. } => Some(*linked_device),
                _ => None,
            })
            .collect()
    };
    let (mut alice, mut bob) = enabled();
    bob.protocol.enable_realtime();
    let offer = || RealtimeBody::Offer(description());
    alice
        .protocol
        .send_realtime_signal(&bob.address, &new_link_id(), offer())
        .unwrap();
    bob.deliver(alice.take_sent());
    assert_eq!(flags(&bob), [false], "a stranger's offer is not flagged");

    // Alice joins Bob's personal space. The roster is what decides, as MLS
    // reports it; the cache stands in for the group here.
    let space = "personal-space".to_string();
    bob.protocol.device_link.record.space_id = Some(space.clone());
    bob.protocol
        .group_mesh
        .members
        .insert(space, vec![alice.address.clone(), bob.address.clone()]);
    alice
        .protocol
        .send_realtime_signal(&bob.address, &new_link_id(), offer())
        .unwrap();
    bob.deliver(alice.take_sent());
    assert_eq!(
        flags(&bob),
        [false, true],
        "an offer from a linked device is flagged"
    );
}

#[test]
fn only_an_offer_is_announced() {
    let (mut alice, mut bob) = enabled();
    let inbox = bob.protocol.enable_realtime();
    for body in [RealtimeBody::Answer(description()), RealtimeBody::Close] {
        alice
            .protocol
            .send_realtime_signal(&bob.address, &new_link_id(), body)
            .unwrap();
    }
    bob.deliver(alice.take_sent());
    assert!(offers(&bob).is_empty());
    assert!(inbox.take().is_some() && inbox.take().is_some());
}

#[test]
fn a_frame_is_refused_without_capability_session_or_link() {
    let (mut alice, bob) = enabled();
    let mut send = |alice: &mut Node| {
        alice
            .protocol
            .send_realtime_signal(&bob.address, &new_link_id(), RealtimeBody::Close)
    };
    alice.protocol.peer_realtime.clear();
    assert!(matches!(send(&mut alice), Err(Error::InvalidArgument(_))));
    alice.protocol.peer_realtime.insert(bob.address.clone());

    alice.protocol.confirmed_sessions.remove(&bob.address);
    assert!(matches!(send(&mut alice), Err(Error::InvalidState(_))));
    alice
        .protocol
        .confirmed_sessions
        .insert(bob.address.clone());

    alice.transport.remove_connected_peer(&bob.address);
    assert!(send(&mut alice).is_err());
    assert!(alice.take_sent().is_empty());
    assert!(alice
        .protocol
        .transport_manager
        .get_transport(TransportType::BLE)
        .is_some());
}

/// A library without WebRTC must not be offered what it cannot run.
#[test]
fn a_build_that_runs_no_links_advertises_none_and_drops_frames() {
    let (mut alice, mut bob) = pair();
    let advertised = |node: &Node| {
        let bundle = {
            let manager = node.protocol.mls_manager.as_ref().unwrap().read().unwrap();
            manager.get_or_create_key_package().unwrap()
        };
        node.protocol
            .build_key_package_payload(&bundle, false)
            .link_versions
    };
    assert_eq!(advertised(&bob), [offline_protocol_sealed::FAST_LINK_V1]);
    alice.protocol.enable_realtime();
    assert_eq!(
        advertised(&alice),
        [
            offline_protocol_sealed::FAST_LINK_V1,
            offline_protocol_sealed::REALTIME_V1
        ]
    );
    alice.protocol.peer_realtime.insert(bob.address.clone());
    alice
        .protocol
        .send_realtime_signal(
            &bob.address,
            &new_link_id(),
            RealtimeBody::Offer(description()),
        )
        .unwrap();
    bob.deliver(alice.take_sent());
    assert!(offers(&bob).is_empty());
    assert!(
        !bob.events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::MessageReceived { .. })),
        "a dropped setup frame was shown as a message"
    );
}

#[test]
fn blocking_a_peer_tells_the_links_and_drops_its_frames() {
    let (mut alice, mut bob) = enabled();
    let inbox = bob.protocol.enable_realtime();
    alice
        .protocol
        .send_realtime_signal(
            &bob.address,
            &new_link_id(),
            RealtimeBody::Offer(description()),
        )
        .unwrap();
    let late = alice.take_sent();
    bob.protocol.block_user(&alice.address).unwrap();
    assert_eq!(
        inbox.take(),
        Some(RealtimeSignal::Blocked {
            peer: alice.address.clone()
        })
    );
    bob.deliver(late);
    assert_eq!(inbox.take(), None);
    assert!(offers(&bob).is_empty());
}
