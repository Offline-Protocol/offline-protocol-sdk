//! Service discovery on the wire: what a query costs, how far it reaches,
//! the distance it reports, and the session a request across a relay starts.

use offline_protocol_core::time::Instant;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::Utc;
use offline_protocol_core::{Message, MessageId, ServiceDescriptor, ServiceId};
use offline_protocol_services::{SVC_DISCOVER_QUERY, SVC_DISCOVER_RESPONSE};
use offline_protocol_transport::{MockTransport, Transport, TransportType};

use super::mesh_session::{strict_config, Line, ALICE, BOB, CAROL};
use super::{create_test_config_for_user, signed_frame, store_outbox_entry};
use crate::mls::{InMemoryStorage, MlsStorage};
use crate::protocol::storage_keys;
use crate::protocol::types::OutboxEntry;
use crate::protocol::OfflineProtocol;
use crate::test_identity::id;
use crate::Event;

const SERVICE: &str = "forest";

fn descriptor(service: &str) -> ServiceDescriptor {
    ServiceDescriptor {
        service_id: ServiceId::new(service).unwrap(),
        version: "1".to_string(),
        capabilities: HashMap::new(),
    }
}

/// A started device with a Bluetooth carrier that, like the real one, refuses
/// a recipient it holds no link to.
fn device(label: &str) -> (OfflineProtocol, MockTransport, Arc<Mutex<Vec<Event>>>) {
    let mut protocol = OfflineProtocol::new(create_test_config_for_user(label)).unwrap();
    let ble = MockTransport::new(TransportType::BLE);
    ble.start().unwrap();
    ble.set_reject_unknown_recipients(true);
    protocol
        .transport_manager_mut()
        .add_transport(TransportType::BLE, Box::new(ble.clone()));
    let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    protocol.on_event(move |event| sink.lock().unwrap().push(event));
    protocol.start().unwrap();
    (protocol, ble, events)
}

/// Every frame handed to the carrier, straight or for a neighbour to carry.
fn on_the_air(ble: &MockTransport) -> Vec<Message> {
    ble.sent_messages()
        .into_iter()
        .chain(ble.peer_sends().into_iter().map(|(_, frame)| frame))
        .collect()
}

fn query_from(sender: &str) -> Message {
    signed_frame(
        &id(sender),
        &id("alice"),
        &format!(
            "{SVC_DISCOVER_QUERY}{}",
            serde_json::json!({
                "query_id": MessageId::new().as_str(),
                "originator": id(sender),
                "service_id": SERVICE,
                "remaining_hops": 10
            })
        ),
    )
}

/// The failure this came from: an app asked every 8 seconds while some of the peers
/// it had met were gone. Each query was stored, acknowledged and resent to
/// every one of them, and offered to the neighbour that was there on every
/// resend, so two phones filled the link between them with old questions.
#[test]
fn asking_again_and_again_leaves_nothing_queued_for_peers_who_left() {
    let (mut alice, ble, _events) = device("alice");
    let bob = id("bob");
    ble.add_connected_peer(bob.clone(), -55);
    alice.on_neighbor_discovered(&bob);
    for gone in ["carol", "dave", "erin"] {
        alice.on_neighbor_discovered(&id(gone));
    }
    ble.clear_sent_messages();
    ble.clear_peer_sends();

    for _ in 0..10 {
        alice.discover_services(Some(SERVICE)).unwrap();
    }

    assert_eq!(alice.retry_queue_size(), 0, "no query waits to be resent");
    assert_eq!(alice.pending_ack_count(), 0, "nor for an acknowledgement");
    assert!(
        alice
            .outbox_messages()
            .all(|frame| !frame.content.starts_with(SVC_DISCOVER_QUERY)),
        "nor in the outbox"
    );
    let asked = on_the_air(&ble);
    assert_eq!(
        asked.len(),
        10,
        "each round costs the link one frame, for the neighbour that is there"
    );
    assert!(asked
        .iter()
        .all(|frame| frame.recipient.as_str() == bob && !frame.requires_ack));
}

/// The same on the way through: a device passing a query on asks the
/// neighbours it has, once, and keeps nothing for the ones it has not.
#[test]
fn a_query_passed_on_goes_once_to_the_neighbours_that_are_there() {
    let (mut alice, ble, _events) = device("alice");
    let carol = id("carol");
    ble.add_connected_peer(id("bob"), -55);
    ble.add_connected_peer(carol.clone(), -55);
    for peer in ["bob", "carol", "dave", "erin"] {
        alice.on_neighbor_discovered(&id(peer));
    }
    ble.clear_sent_messages();
    ble.clear_peer_sends();

    alice.process_internal_message(&query_from("bob"));

    let passed_on = on_the_air(&ble);
    assert_eq!(passed_on.len(), 1);
    assert_eq!(passed_on[0].recipient.as_str(), carol);
    assert!(!passed_on[0].requires_ack);
    assert_eq!(alice.retry_queue_size(), 0);
    assert_eq!(alice.pending_ack_count(), 0);
}

/// An answer is worth resending only while somebody may still be waiting for
/// it. One kept for its asker to come back reached them days later, naming a
/// provider that might not be there, and held an outbox slot until then.
#[test]
fn an_answer_nobody_took_is_given_up_with_the_query_window() {
    let (mut alice, ble, events) = device("alice");
    alice.register_service(descriptor(SERVICE)).unwrap();
    ble.add_connected_peer(id("bob"), -55);

    // bob asks and walks off before the answer reaches him.
    alice.process_internal_message(&query_from("bob"));
    let answer = |alice: &OfflineProtocol| {
        alice
            .outbox_messages()
            .find(|frame| frame.content.starts_with(SVC_DISCOVER_RESPONSE))
            .map(|frame| frame.id.clone())
    };
    let kept = answer(&alice).expect("a lost answer is resent while it is fresh");
    assert!(alice.ack_manager.is_waiting_for_ack(&kept));

    alice.drop_stale_discovery_answers(Utc::now() + chrono::Duration::seconds(59));
    assert_eq!(answer(&alice), Some(kept.clone()));

    alice.drop_stale_discovery_answers(Utc::now() + chrono::Duration::seconds(61));
    assert_eq!(answer(&alice), None);
    assert!(!alice.ack_manager.is_waiting_for_ack(&kept));
    assert!(!alice.retry_queue.contains(&kept.as_str()));
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, Event::MessageFailed { .. })),
        "the application never saw this id, so it is told nothing about it"
    );
}

/// A device that upgrades with a backlog of queries does not send them again.
#[test]
fn a_persisted_discovery_frame_is_not_restored() {
    let storage = Arc::new(InMemoryStorage::new());
    let entry = |content: &str| OutboxEntry {
        message: signed_frame(&id("alice"), &id("bob"), content),
        attempt_count: 1,
        first_sent_at: Utc::now(),
        last_sent_at: Utc::now(),
        last_transport: None,
        reseal: None,
        relay_pushed: false,
        app_send: false,
        subscription_frame: false,
    };
    store_outbox_entry(&storage, &entry(&format!("{SVC_DISCOVER_QUERY}{{}}")));
    store_outbox_entry(&storage, &entry(&format!("{SVC_DISCOVER_RESPONSE}{{}}")));

    let mut alice = OfflineProtocol::new(create_test_config_for_user("alice")).unwrap();
    alice
        .enable_message_persistence_for_test(storage.clone())
        .unwrap();

    assert_eq!(alice.outbox_messages().count(), 0);
    assert!(storage.list_keys(storage_keys::OUTBOX).unwrap().is_empty());
    alice.persist_outbox_entry(&entry(&format!("{SVC_DISCOVER_RESPONSE}{{}}")));
    assert!(
        storage.list_keys(storage_keys::OUTBOX).unwrap().is_empty(),
        "nor is one written in the first place"
    );
}

/// Every `(provider, hop_count)` `node` was told of.
fn discovered(line: &Line, node: usize) -> Vec<(String, u8)> {
    line.nodes[node]
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::ServiceDiscovered {
                provider_peer_id,
                hop_count,
                ..
            } => Some((provider_peer_id.clone(), *hop_count)),
            _ => None,
        })
        .collect()
}

/// alice and carol share no link. The query still reaches carol, because bob
/// passes it on, and the distance says so: each device in between sends a
/// query on as a frame of its own, whose hop count starts again at zero, so
/// carol used to be reported as a direct neighbour.
#[test]
fn a_provider_past_a_relay_is_found_one_hop_away() {
    let mut line = Line::new(strict_config("bob"));
    for provider in [BOB, CAROL] {
        line.nodes[provider]
            .protocol
            .register_service(descriptor(SERVICE))
            .unwrap();
    }
    line.run(5);

    line.nodes[ALICE]
        .protocol
        .discover_services(Some(SERVICE))
        .unwrap();
    line.run(10);

    let mut found = discovered(&line, ALICE);
    found.sort_by_key(|(_, hops)| *hops);
    assert_eq!(
        found,
        vec![
            (line.nodes[BOB].address.clone(), 0),
            (line.nodes[CAROL].address.clone(), 1),
        ]
    );
}

/// `(body, encrypted)` of every request `node` was handed.
fn requests(line: &Line, node: usize) -> Vec<(String, bool)> {
    line.nodes[node]
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::ServiceRequestReceived {
                body, encrypted, ..
            } => Some((body.clone(), *encrypted)),
            _ => None,
        })
        .collect()
}

/// The first request to a provider only a relay reaches travels signed, as
/// the first to any provider does, and starts the session the next one is
/// sealed in. Nothing else would: no discovery ever names a peer two hops
/// away, so its key package was never asked for, and an application that only
/// sent requests stayed readable to the relay for good.
#[test]
fn a_request_across_a_relay_starts_the_session_the_next_one_is_sealed_in() {
    let mut line = Line::new(strict_config("bob"));
    let carol = line.nodes[CAROL].address.clone();
    line.nodes[CAROL]
        .protocol
        .register_service(descriptor(SERVICE))
        .unwrap();
    line.run(5);

    let ask = |line: &mut Line, body: &str| {
        line.nodes[ALICE]
            .protocol
            .send_service_request(&carol, SERVICE, "raid", body)
            .unwrap();
        line.run(40);
    };
    ask(&mut line, "first");
    assert!(
        line.nodes[ALICE]
            .protocol
            .confirmed_sessions
            .contains(&carol),
        "the request started a session with a device alice has never been next to"
    );
    ask(&mut line, "second");

    assert_eq!(
        requests(&line, CAROL),
        vec![("first".to_string(), false), ("second".to_string(), true)]
    );
}

/// The switch that keeps service bodies unsealed keeps this off too: there is
/// nothing to start a session for.
#[test]
fn a_request_with_sealing_switched_off_starts_no_session() {
    let mut line = Line::new(strict_config("bob"));
    let carol = line.nodes[CAROL].address.clone();
    line.nodes[ALICE]
        .protocol
        .config
        .encryption
        .encrypt_service_messages = false;
    line.run(5);

    line.nodes[ALICE]
        .protocol
        .send_service_request(&carol, SERVICE, "raid", "first")
        .unwrap();
    line.run(20);

    assert!(!line.nodes[ALICE]
        .protocol
        .key_package_sent_to
        .contains_key(&carol));
}

/// A peer this device cannot name yet gets one key package, not one per
/// request: the resend waits out the same ladder a waiting message does.
#[test]
fn asking_twice_pushes_one_key_package() {
    let (mut alice, ble, _events) = device("alice");
    alice
        .initialize_mls_for_test(Arc::new(InMemoryStorage::new()))
        .unwrap();
    ble.add_connected_peer(id("bob"), -55);
    let before = Instant::now();
    for body in ["first", "second"] {
        alice
            .send_service_request(&id("carol"), SERVICE, "raid", body)
            .unwrap();
    }
    let pushed = on_the_air(&ble)
        .iter()
        .filter(|frame| {
            frame.recipient.as_str() == id("carol")
                && frame
                    .content
                    .starts_with(crate::protocol::prefixes::internal_prefixes::KEY_PACKAGE)
        })
        .count();
    assert_eq!(pushed, 1);
    assert!(alice.key_package_sent_to[&id("carol")].0 >= before);
}

/// The same request with both ends online, from a device whose relay has not
/// said yet that the provider is not on it. A relay that is up counts as
/// reaching everybody until it says otherwise, and it says so only after the
/// request has left, so nothing pushed a key package and every request an
/// application spaced further apart than the verdict lasts stayed readable.
#[test]
fn a_request_a_relay_could_not_deliver_starts_the_session_too() {
    // The relay's two ways to say so: not reachable, and push-notified.
    for verdict in [REFUSED, "relay_pushed"] {
        a_request_answered_with(verdict);
    }
}

const REFUSED: &str = "recipient_unreachable: peer offline";

fn a_request_answered_with(verdict: &str) {
    let mut line = Line::with_relay_on_the_ends(strict_config("bob"), true);
    let carol = line.nodes[CAROL].address.clone();
    line.nodes[CAROL]
        .protocol
        .register_service(descriptor(SERVICE))
        .unwrap();
    line.run(5);

    for body in ["first", "second"] {
        line.verdicts_lapse(ALICE);
        line.nodes[ALICE]
            .protocol
            .send_service_request(&carol, SERVICE, "raid", body)
            .unwrap();
        for _ in 0..20 {
            line.run(1);
            line.relay_answers_everything(ALICE, verdict);
        }
    }

    let mut got = requests(&line, CAROL);
    got.dedup();
    assert_eq!(
        got,
        vec![("first".to_string(), false), ("second".to_string(), true)],
        "{verdict}"
    );
}

/// [`device`], online as well, with a link to bob and thirty peers met
/// earlier that only the relay could reach.
fn online_device() -> (OfflineProtocol, MockTransport, MockTransport) {
    let (mut alice, ble, _events) = device("alice");
    let relay = MockTransport::new(TransportType::Internet);
    relay.start().unwrap();
    alice
        .transport_manager_mut()
        .add_transport(TransportType::Internet, Box::new(relay.clone()));
    ble.add_connected_peer(id("bob"), -55);
    alice.on_neighbor_discovered(&id("bob"));
    for n in 0..30 {
        alice.on_neighbor_discovered(&id(&format!("met-{n}")));
    }
    ble.clear_sent_messages();
    relay.clear_sent_messages();
    (alice, ble, relay)
}

fn queries(carrier: &MockTransport) -> Vec<Message> {
    carrier
        .sent_messages()
        .into_iter()
        .filter(|frame| frame.content.starts_with(SVC_DISCOVER_QUERY))
        .collect()
}

/// With a relay up, everybody met in the last half hour counts as reachable,
/// and drawing from all of them alike missed the phone in the room.
#[test]
fn a_linked_neighbour_is_asked_whoever_else_the_relay_may_reach() {
    let (mut alice, ble, relay) = online_device();
    for _ in 0..10 {
        alice.discover_services(Some(SERVICE)).unwrap();
    }
    let everything: Vec<Message> = queries(&ble).into_iter().chain(queries(&relay)).collect();
    let to_bob = everything
        .iter()
        .filter(|frame| frame.recipient.as_str() == id("bob"))
        .count();
    assert_eq!(to_bob, 10, "once in every round");
    assert_eq!(everything.len(), 200, "the fan-out itself is unchanged");

    // And on the way through, where only five are asked.
    ble.clear_sent_messages();
    relay.clear_sent_messages();
    for _ in 0..10 {
        alice.process_internal_message(&query_from("carol"));
    }
    let to_bob = queries(&ble)
        .into_iter()
        .chain(queries(&relay))
        .filter(|frame| frame.recipient.as_str() == id("bob"))
        .count();
    assert_eq!(to_bob, 10);
}

/// The relay answers every query it was given with `verdict`. How many.
fn answer_queries(alice: &mut OfflineProtocol, relay: &MockTransport, verdict: &str) -> usize {
    let asked = queries(relay);
    relay.clear_sent_messages();
    for query in &asked {
        alice
            .on_transport_send_failed_via(
                &query.id.as_str(),
                Some(verdict.to_string()),
                Some(TransportType::Internet),
            )
            .unwrap();
    }
    asked.len()
}

/// A query has no outbox entry to find its recipient by, so the relay's
/// verdict on one was dropped and the next round asked the same peers again.
#[test]
fn a_peer_the_relay_refused_is_not_asked_through_it_again() {
    for verdict in [REFUSED, "relay_pushed"] {
        let (mut alice, _ble, relay) = online_device();
        let mut asked = 0;
        for _ in 0..4 {
            alice.discover_services(Some(SERVICE)).unwrap();
            asked += answer_queries(&mut alice, &relay, verdict);
        }
        assert_eq!(asked, 30, "{verdict}: each of the thirty, once");
        assert!(alice.awaited_query_verdicts.is_empty());
    }
}

/// A second carrier that never refuses anybody keeps every peer reachable, and
/// must not keep the relay being asked about the ones it refused.
#[test]
fn a_peer_the_relay_refused_is_asked_over_the_other_carrier() {
    for (other, prefer_online) in [
        (TransportType::Nostr, true),
        (TransportType::Reticulum, false),
    ] {
        let (mut alice, _ble, relay) = online_device();
        let mut dors = alice.dors_config();
        dors.prefer_online = prefer_online;
        alice.update_dors_config(dors);
        let second = MockTransport::new(other);
        second.start().unwrap();
        alice
            .transport_manager_mut()
            .add_transport(other, Box::new(second.clone()));
        let mut refused = 0;
        for _ in 0..10 {
            alice.discover_services(Some(SERVICE)).unwrap();
            refused += answer_queries(&mut alice, &relay, REFUSED);
        }
        assert_eq!(refused, 30, "{other:?}: each of the thirty, once");
        assert_eq!(queries(&second).len(), 190 - 30, "{other:?}: then there");
    }
}

/// The bridge watches the peers its gateway refused and reports what it hears.
/// "Offline" says nothing new, and "online" ends the refusal at once.
#[test]
fn a_refused_peer_reported_online_is_asked_again() {
    let (mut alice, _ble, relay) = online_device();
    for _ in 0..4 {
        alice.discover_services(Some(SERVICE)).unwrap();
        answer_queries(&mut alice, &relay, REFUSED);
    }
    assert!(
        alice.presence_watch_peers().is_empty(),
        "a query is nothing to wait for, and the watch is the bridge's"
    );
    for online in [false, true] {
        alice.on_peer_presence(&id("met-7"), online, None);
        relay.clear_sent_messages();
        alice.discover_services(Some(SERVICE)).unwrap();
        let asked: Vec<String> = queries(&relay)
            .iter()
            .map(|query| query.recipient.as_str().to_string())
            .collect();
        let expected: Vec<String> = online.then(|| id("met-7")).into_iter().collect();
        assert_eq!(asked, expected, "online: {online}");
    }
}

/// A carrier that never answers fills the record of queries awaiting a
/// verdict, and must not stop the next refusal from counting.
#[test]
fn a_silent_carrier_does_not_hide_a_later_refusal() {
    let (mut alice, _ble, relay) = online_device();
    for _ in 0..20 {
        alice.discover_services(Some(SERVICE)).unwrap();
    }
    relay.clear_sent_messages();
    for _ in 0..4 {
        alice.discover_services(Some(SERVICE)).unwrap();
        answer_queries(&mut alice, &relay, REFUSED);
    }
    alice.discover_services(Some(SERVICE)).unwrap();
    assert!(queries(&relay).is_empty(), "all thirty have been refused");
}

/// Five links, one of them the asker's: the fifth place is somebody else's.
#[test]
fn the_asker_takes_no_place_in_the_fan_out() {
    let (mut alice, ble, relay) = online_device();
    for peer in ["carol", "dave", "erin", "asker"] {
        ble.add_connected_peer(id(peer), -55);
    }
    let query = signed_frame(
        &id("bob"),
        &id("alice"),
        &format!(
            "{SVC_DISCOVER_QUERY}{}",
            serde_json::json!({
                "query_id": MessageId::new().as_str(),
                "originator": id("asker"),
                "service_id": SERVICE,
                "remaining_hops": 10
            })
        ),
    );
    alice.process_internal_message(&query);
    let over_links = queries(&ble).len();
    assert_eq!((over_links, over_links + queries(&relay).len()), (3, 5));
}

/// Nothing but the peer itself says it is back before the verdict lapses, ten
/// minutes on, and an application asks again exactly when it appears.
#[test]
fn a_refused_peer_is_asked_again_once_it_is_heard_from() {
    let (mut alice, _ble, relay) = online_device();
    for _ in 0..4 {
        alice.discover_services(Some(SERVICE)).unwrap();
        answer_queries(&mut alice, &relay, REFUSED);
    }
    alice.discover_services(Some(SERVICE)).unwrap();
    assert!(queries(&relay).is_empty(), "all thirty are away");

    alice.on_neighbor_discovered(&id("met-7"));
    relay.clear_sent_messages();
    alice.discover_services(Some(SERVICE)).unwrap();
    let asked = queries(&relay);
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].recipient.as_str(), id("met-7"));

    // Refused once more, it is left alone again.
    answer_queries(&mut alice, &relay, REFUSED);
    alice.discover_services(Some(SERVICE)).unwrap();
    assert!(queries(&relay).is_empty());
}

/// A relay keeps a frame it cannot deliver. A peer that came back would get
/// every question it had missed, answer each, and pass each on.
#[test]
fn a_query_left_with_a_relay_expires_with_its_window() {
    let (mut alice, ble, relay) = online_device();
    alice.discover_services(Some(SERVICE)).unwrap();
    let now = Utc::now().timestamp_millis();
    let through_relay = queries(&relay);
    assert!(!through_relay.is_empty());
    for query in through_relay {
        let expires = OfflineProtocol::frame_expiry_ms(&query).expect("an expiry");
        assert!((now + 110_000..=now + 121_000).contains(&expires));
    }
    // A link keeps nothing, and a phone long offline may have a clock an
    // expiry would not survive.
    let over_the_link = queries(&ble);
    assert_eq!(over_the_link.len(), 1);
    assert_eq!(OfflineProtocol::frame_expiry_ms(&over_the_link[0]), None);
}

/// A quiet neighbour ages out of the known peers while its link is up.
#[test]
fn a_linked_neighbour_not_seen_for_a_while_is_still_asked() {
    let (mut alice, ble, _events) = device("alice");
    ble.add_connected_peer(id("bob"), -55);
    alice.discover_services(Some(SERVICE)).unwrap();
    assert_eq!(queries(&ble).len(), 1);
    alice.block_user(&id("bob")).unwrap();
    ble.clear_sent_messages();
    alice.discover_services(Some(SERVICE)).unwrap();
    assert!(queries(&ble).is_empty(), "a blocked one is not");
}

/// A query says who is online and what they look for, so a blocked peer is
/// not asked over a relay either.
#[test]
fn a_blocked_peer_is_not_asked_through_a_relay() {
    let (mut alice, _ble, relay) = online_device();
    alice.block_user(&id("met-7")).unwrap();
    relay.clear_sent_messages();
    for _ in 0..10 {
        alice.discover_services(Some(SERVICE)).unwrap();
        alice.process_internal_message(&query_from("bob"));
    }
    let asked = queries(&relay);
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|q| q.recipient.as_str() != id("met-7")));
}

/// The key package goes with the request or not at all.
#[test]
fn a_request_refused_before_the_engine_runs_sends_nothing() {
    let (mut alice, ble, _events) = device("alice");
    alice
        .initialize_mls_for_test(Arc::new(InMemoryStorage::new()))
        .unwrap();
    ble.add_connected_peer(id("bob"), -55);
    alice.pause().unwrap();
    ble.clear_sent_messages();
    ble.clear_peer_sends();
    assert!(alice
        .send_service_request(&id("carol"), SERVICE, "raid", "first")
        .is_err());
    assert!(on_the_air(&ble).is_empty());
}

/// A suspended application wakes to an old answer, and whichever path that
/// resends comes first must drop it rather than send it.
#[test]
fn a_stale_answer_never_leaves_after_a_suspension() {
    type Wake = fn(&mut OfflineProtocol);
    let paths: [(&str, Wake); 3] = [
        ("the asker returns", |alice| {
            alice.on_neighbor_discovered(&id("bob"))
        }),
        ("a tick with the retry due", |alice| {
            alice.process().unwrap();
        }),
        ("a carrier comes back", |alice| alice.flush_outbox_all()),
    ];
    for (path, wake) in paths {
        let (mut alice, ble, _events) = device("alice");
        let bob = id("bob");
        let sent_at = Utc::now() - chrono::Duration::hours(3);
        let answer = OutboxEntry {
            message: signed_frame(&id("alice"), &bob, &format!("{SVC_DISCOVER_RESPONSE}{{}}")),
            attempt_count: 1,
            first_sent_at: sent_at,
            last_sent_at: sent_at,
            last_transport: None,
            reseal: None,
            relay_pushed: false,
            app_send: false,
            subscription_frame: false,
        };
        alice
            .retry_queue
            .enqueue_with_delay(answer.message.clone(), 1, 0);
        alice.outbox.insert(answer.message.id.clone(), answer);
        ble.add_connected_peer(bob, -55);
        wake(&mut alice);
        assert!(
            on_the_air(&ble)
                .iter()
                .all(|frame| !frame.content.starts_with(SVC_DISCOVER_RESPONSE)),
            "{path}"
        );
        assert_eq!(alice.outbox_messages().count(), 0, "{path}");
    }
}
