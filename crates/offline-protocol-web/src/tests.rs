//! Two engines on one host, joined by the links a page would carry.

use std::sync::Arc;
use std::time::Duration;

use crate::log_store::{Category, LogStore, MemoryFile, STORE_KEY_BYTES};
use crate::node::{LinkId, Node, MAX_LINKS};

pub(crate) struct Peer {
    pub(crate) node: Node,
    pub(crate) link: LinkId,
    pub(crate) events: Vec<serde_json::Value>,
    pub(crate) address: String,
}

pub(crate) fn peer(profile: &str) -> Peer {
    let mut node = Node::new("web-test", profile).expect("node");
    let address = node.initialize().expect("initialize");
    node.start().expect("start");
    let link = node.open_link().expect("link");
    Peer {
        node,
        link,
        events: Vec::new(),
        address,
    }
}

/// Moves every queued frame across, ticks both engines, and collects events,
/// until `done` holds or the deadline passes. Real time passes between ticks
/// because the engine's acknowledgement and retry timers are wall-clock.
pub(crate) fn run_until(
    a: &mut Peer,
    b: &mut Peer,
    mut done: impl FnMut(&Peer, &Peer) -> bool,
) -> bool {
    for _ in 0..400 {
        while let Some((link, data)) = a.node.next_outbound() {
            assert_eq!(link, a.link);
            assert_eq!(b.node.link_received(b.link, &data), None);
        }
        while let Some((link, data)) = b.node.next_outbound() {
            assert_eq!(link, b.link);
            assert_eq!(a.node.link_received(a.link, &data), None);
        }
        a.node.process().expect("process");
        b.node.process().expect("process");
        for p in [&mut *a, &mut *b] {
            while let Some(json) = p.node.poll_event() {
                p.events
                    .push(serde_json::from_str(&json).expect("event json"));
            }
        }
        if done(a, b) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

pub(crate) fn saw(p: &Peer, kind: &str, field: &str, value: &str) -> bool {
    p.events
        .iter()
        .any(|e| e["type"] == kind && e[field] == value)
}

#[test]
fn two_engines_announce_each_other_by_their_proved_addresses() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());
    assert!(run_until(&mut a, &mut b, |a, b| {
        saw(a, "neighbor_discovered", "peer_id", &b_addr)
            && saw(b, "neighbor_discovered", "peer_id", &a_addr)
    }));
}

#[test]
fn a_direct_message_arrives_end_to_end_encrypted() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    a.node
        .send_message(&b_addr, "hello from a tab", false, None)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events.iter().any(|e| {
            e["type"] == "message_received"
                && e["content"] == "hello from a tab"
                && e["encrypted"] == true
        })
    }));
}

#[test]
fn a_group_message_reaches_an_invited_member() {
    let (mut a, mut b) = (peer("host"), peer("player"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    let info: serde_json::Value =
        serde_json::from_str(&a.node.create_group("lobby").expect("group")).expect("json");
    let group = info["group_id"].as_str().expect("group id").to_string();
    // The invite needs the key package each side sends after the session
    // forms, which may still be in flight.
    let mut invited = false;
    assert!(run_until(&mut a, &mut b, |_, _| true));
    for _ in 0..40 {
        if a.node.invite_to_group(&group, &b_addr).is_ok() {
            invited = true;
            break;
        }
        run_until(&mut a, &mut b, |_, _| true);
    }
    assert!(invited, "the invite never found the member's key package");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "group_member_added",
        "group_id",
        &group
    )));
    a.node
        .send_group_message(&group, "serve", false)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events
            .iter()
            .any(|e| e["type"] == "group_message_received" && e["content"] == "serve")
    }));
}

#[test]
fn a_removed_member_is_told_and_the_group_moves_to_a_new_epoch() {
    let (mut a, mut b) = (peer("owner"), peer("guest"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    let info: serde_json::Value =
        serde_json::from_str(&a.node.create_group("folder").expect("group")).expect("json");
    let group = info["group_id"].as_str().expect("group id").to_string();
    let mut invited = false;
    assert!(run_until(&mut a, &mut b, |_, _| true));
    for _ in 0..40 {
        if a.node.invite_to_group(&group, &b_addr).is_ok() {
            invited = true;
            break;
        }
        run_until(&mut a, &mut b, |_, _| true);
    }
    assert!(invited, "the invite never found the member's key package");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "group_member_added",
        "group_id",
        &group
    )));
    let before: serde_json::Value = serde_json::from_str(
        &a.node
            .group_info(&group)
            .expect("info")
            .expect("the owner holds the group"),
    )
    .expect("json");
    assert!(before["members"]
        .as_array()
        .expect("members")
        .iter()
        .any(|m| m == b_addr.as_str()));

    a.node.remove_from_group(&group, &b_addr).expect("remove");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events.iter().any(|e| {
            e["type"] == "group_member_removed" && e["group_id"] == group && e["user_id"] == b_addr
        })
    }));
    let after: serde_json::Value = serde_json::from_str(
        &a.node
            .group_info(&group)
            .expect("info")
            .expect("the owner still holds the group"),
    )
    .expect("json");
    assert!(after["epoch"].as_u64() > before["epoch"].as_u64());
    assert!(!after["members"]
        .as_array()
        .expect("members")
        .iter()
        .any(|m| m == b_addr.as_str()));
    // The removed member no longer holds the group's keys.
    assert_eq!(b.node.group_info(&group).expect("info"), None);
}

/// A subscription between two browser nodes (ADR 0035): opened before any
/// session, admitted by policy, then a `latest` value published on one
/// arrives on the other, and a resync hands it back.
#[test]
fn a_subscription_delivers_a_published_value_and_a_resync() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "neighbor_discovered", "peer_id", &b_addr)
    }));
    b.node
        .register_service("fleet.v1", "1.0", r#"{"kind":"tracker"}"#)
        .expect("register");
    b.node
        .set_service_subscription_policy("fleet.v1", r#"{"kind":"accept_all"}"#)
        .expect("policy");
    b.node
        .publish_service_update("fleet.v1", "battery", Some("pct".into()), "81")
        .expect("publish");
    let sub_id = a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "battery", "latest", "", &[])
        .expect("subscribe");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events.iter().any(|e| {
            e["type"] == "service_update_received" && e["sub_id"] == sub_id && e["body"] == "81"
        })
    }));
    let subs: serde_json::Value =
        serde_json::from_str(&a.node.service_subscriptions().expect("list")).expect("json");
    assert_eq!(subs[0]["state"], "active");
    let subscribers: serde_json::Value =
        serde_json::from_str(&b.node.service_subscribers(None).expect("list")).expect("json");
    assert_eq!(subscribers[0]["subId"], sub_id.as_str());

    a.events.clear();
    a.node.resync_service_subscription(&sub_id).expect("resync");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events
            .iter()
            .any(|e| e["type"] == "service_update_received" && e["snapshot"] == true)
    }));
    assert!(a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "x", "stream", "", &[])
        .is_err());

    // A pattern with a key filter: one subscription across topics, and only
    // the keys asked for.
    b.node
        .publish_service_update("fleet.v1", "cars/1", Some("pct".into()), "c1-pct")
        .expect("publish");
    b.node
        .publish_service_update("fleet.v1", "cars/1", Some("gps".into()), "c1-gps")
        .expect("publish");
    a.events.clear();
    let pattern = a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "cars/*", "latest", "", &["pct".into()])
        .expect("subscribe to a pattern");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events.iter().any(|e| {
            e["type"] == "service_update_received"
                && e["sub_id"] == pattern
                && e["topic"] == "cars/1"
                && e["body"] == "c1-pct"
        })
    }));
    assert!(!a
        .events
        .iter()
        .any(|e| e["type"] == "service_update_received" && e["body"] == "c1-gps"));
}

/// A list that is not all strings is refused rather than dropped: a `rules`
/// policy that lost its list would admit nobody by rule, silently.
#[test]
fn a_policy_with_a_malformed_list_is_refused() {
    let a = peer("alice");
    let mut node = a.node;
    for policy in [
        r#"{"kind":"rules","allowPeers":["a",1]}"#,
        r#"{"kind":"rules","allowPeers":"a"}"#,
        r#"{"kind":"rules","allowGroups":[null]}"#,
        r#"{"kind":"accept_all","allowPeers":[1]}"#,
        r#"{"kind":"rules","fallback":"maybe"}"#,
        r#"{"kind":"everyone"}"#,
        r#"["accept_all"]"#,
        "not json",
    ] {
        assert!(
            node.set_service_subscription_policy("fleet.v1", policy)
                .is_err(),
            "{policy} was accepted"
        );
    }
    for policy in [
        r#"{"kind":"rules","allowPeers":["a"],"allowGroups":null,"fallback":"reject"}"#,
        r#"{"kind":"restricted"}"#,
        "{}",
    ] {
        node.set_service_subscription_policy("fleet.v1", policy)
            .unwrap_or_else(|e| panic!("{policy} was refused: {e:?}"));
    }
}

/// `rules` through the JSON layer: a listed peer is admitted without asking,
/// and with `fallback: reject` an unlisted one is refused without asking.
#[test]
fn a_rules_policy_admits_the_listed_peer_and_refuses_the_rest() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "neighbor_discovered", "peer_id", &b_addr)
    }));
    b.node
        .register_service("fleet.v1", "1.0", "")
        .expect("register");
    b.node
        .set_service_subscription_policy(
            "fleet.v1",
            &serde_json::json!({
                "kind": "rules", "allowPeers": ["someone else"], "fallback": "reject",
            })
            .to_string(),
        )
        .expect("policy");
    let refused = a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "battery", "latest", "", &[])
        .expect("subscribe");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events.iter().any(|e| {
            e["type"] == "service_subscription_changed"
                && e["sub_id"] == refused
                && e["state"] == "ended"
        })
    }));
    assert!(!saw(&b, "service_subscribe_received", "sub_id", &refused));

    b.node
        .set_service_subscription_policy(
            "fleet.v1",
            &serde_json::json!({ "kind": "rules", "allowPeers": [a_addr] }).to_string(),
        )
        .expect("policy");
    let admitted = a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "battery", "latest", "", &[])
        .expect("subscribe");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events.iter().any(|e| {
            e["type"] == "service_subscription_changed"
                && e["sub_id"] == admitted
                && e["state"] == "active"
        })
    }));
    assert!(!saw(&b, "service_subscribe_received", "sub_id", &admitted));
}

/// `restricted` asks the application: an answer settles the subscription on
/// the other device, either way.
#[test]
fn a_restricted_service_asks_and_the_answer_reaches_the_subscriber() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "neighbor_discovered", "peer_id", &b_addr)
    }));
    b.node
        .register_service("fleet.v1", "1.0", "")
        .expect("register");

    let rejected = a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "battery", "latest", "", &[])
        .expect("subscribe");
    assert!(run_until(&mut a, &mut b, |_, b| {
        saw(b, "service_subscribe_received", "sub_id", &rejected)
    }));
    b.node
        .reject_service_subscription(&rejected, "not now")
        .expect("reject");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events.iter().any(|e| {
            e["type"] == "service_subscription_changed"
                && e["sub_id"] == rejected
                && e["state"] == "ended"
        })
    }));

    let accepted = a
        .node
        .subscribe_service(&b_addr, "fleet.v1", "battery", "latest", "", &[])
        .expect("subscribe");
    assert!(run_until(&mut a, &mut b, |_, b| {
        saw(b, "service_subscribe_received", "sub_id", &accepted)
    }));
    b.node
        .accept_service_subscription(&accepted)
        .expect("accept");
    assert!(run_until(&mut a, &mut b, |a, _| {
        a.events.iter().any(|e| {
            e["type"] == "service_subscription_changed"
                && e["sub_id"] == accepted
                && e["state"] == "active"
        })
    }));
}

#[test]
fn a_second_link_proving_an_announced_address_is_refused() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| saw(
        a,
        "neighbor_discovered",
        "peer_id",
        &b_addr
    )));
    // A second carrier from b toward a, carrying b's preamble again.
    let second_on_b = b.node.open_link().expect("link");
    let second_on_a = a.node.open_link().expect("link");
    let mut refusal = None;
    while let Some((link, data)) = b.node.next_outbound() {
        if link == second_on_b {
            refusal = a.node.link_received(second_on_a, &data);
        }
    }
    let refusal = refusal.expect("the duplicate link was accepted");
    assert!(refusal.contains("already announced"), "{refusal}");
    // The first link still carries traffic.
    a.node
        .send_message(&b_addr, "still here", false, None)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events
            .iter()
            .any(|e| e["type"] == "message_received" && e["content"] == "still here")
    }));
}

#[test]
fn a_link_whose_first_frame_is_not_a_preamble_closes_and_announces_nothing() {
    let mut a = peer("alice");
    let link = a.node.open_link().expect("link");
    let junk = offline_protocol_transport::frame(&[7u8; 120]).expect("frame");
    let reason = a.node.link_received(link, &junk).expect("not refused");
    assert!(reason.contains("identity assertion"), "{reason}");
    while let Some(json) = a.node.poll_event() {
        assert!(!json.contains("neighbor_discovered"), "{json}");
    }
    assert_eq!(
        a.node.link_received(link, &junk).as_deref(),
        Some("unknown link")
    );
}

/// A link opened toward a dial code's address (W16) announces that address
/// when its preamble proves it, and closes with nothing announced when the
/// preamble proves anyone else: a swapped code must not announce whoever
/// answered.
#[test]
fn a_link_opened_toward_an_address_announces_only_that_address() {
    let (mut a, mut b, c) = (peer("alice"), peer("bob"), peer("carol"));
    let b_preamble = std::iter::from_fn(|| b.node.next_outbound())
        .find(|(link, _)| *link == b.link)
        .map(|(_, data)| data)
        .expect("b's preamble");

    // Expecting carol, proved bob: closed, nothing announced.
    let wrong = a.node.open_link_expecting(Some(&c.address)).expect("link");
    let reason = a
        .node
        .link_received(wrong, &b_preamble)
        .expect("a preamble proving another address was accepted");
    assert!(reason.contains(&c.address), "{reason}");
    a.node.process().expect("process");
    while let Some(json) = a.node.poll_event() {
        assert!(!json.contains("neighbor_discovered"), "{json}");
    }
    assert_eq!(
        a.node.link_received(wrong, &b_preamble).as_deref(),
        Some("unknown link")
    );

    // Expecting bob, proved bob: announced.
    let right = a.node.open_link_expecting(Some(&b.address)).expect("link");
    assert_eq!(a.node.link_received(right, &b_preamble), None);
    let mut announced = false;
    while let Some(json) = a.node.poll_event() {
        announced |= json.contains("neighbor_discovered") && json.contains(&b.address);
    }
    assert!(announced, "the expected address was not announced");

    // A claim no preamble could prove is refused before a link exists.
    let upper = b.address.to_uppercase();
    assert!(a.node.open_link_expecting(Some(&upper)).is_err());
    assert!(a.node.open_link_expecting(Some("off1nope")).is_err());
}

#[test]
fn closing_an_announced_link_reports_the_peer_lost() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| saw(
        a,
        "neighbor_discovered",
        "peer_id",
        &b_addr
    )));
    a.node.close_link(a.link);
    let mut lost = false;
    while let Some(json) = a.node.poll_event() {
        lost |= json.contains("neighbor_lost") && json.contains(&b_addr);
    }
    assert!(lost);
}

#[test]
fn a_frame_for_a_link_that_closed_is_dropped_not_misdelivered() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| saw(
        a,
        "secure_session_established",
        "peer_id",
        &b_addr
    )));
    // Queued for b's link, which then closes before the page drains it.
    a.node
        .send_message(&b_addr, "too late", false, None)
        .expect("send");
    a.node.close_link(a.link);
    assert_eq!(a.node.next_outbound(), None);
}

#[test]
fn links_past_the_ceiling_are_refused() {
    let mut a = peer("alice");
    // `peer` already opened one.
    for _ in 1..MAX_LINKS {
        a.node.open_link().expect("under the ceiling");
    }
    assert!(
        a.node.open_link().is_err(),
        "a link past the ceiling opened"
    );
    a.node.close_link(a.link);
    a.node.open_link().expect("a closed link frees its place");
}

#[test]
fn a_link_that_never_proves_anyone_is_closed_and_reported() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| saw(
        a,
        "neighbor_discovered",
        "peer_id",
        &b_addr
    )));
    // A second carrier opens, takes our preamble, and never answers.
    a.node.set_preamble_deadline(Duration::from_millis(50));
    let silent = a.node.open_link().expect("link");
    let (link, _preamble) = a.node.next_outbound().expect("our preamble");
    assert_eq!(link, silent);
    std::thread::sleep(Duration::from_millis(60));
    a.node.process().expect("process");
    assert_eq!(a.node.next_closed(), Some(silent));
    assert_eq!(a.node.next_closed(), None, "the proved link was closed too");
    assert_eq!(
        a.node.link_received(silent, &[0, 0, 0, 1, 0]).as_deref(),
        Some("unknown link")
    );
    // The proved link is untouched.
    a.node
        .send_message(&b_addr, "still here", false, None)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events
            .iter()
            .any(|e| e["type"] == "message_received" && e["content"] == "still here")
    }));
}

/// Reads a repository file with its line endings normalised. A Windows
/// checkout writes CRLF into every file `.gitattributes` does not pin, which
/// includes `Cargo.lock` and the workflows, and a guard that matches `\n`
/// against those fails there for a reason unrelated to what it guards.
fn read_repo_file(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.replace("\r\n", "\n"))
}

/// The wasm-bindgen crate and its command-line tool share an unversioned
/// schema, so every place that names the version must name the same one: the
/// lockfile, this crate's `=` pin, the build script, and CI's install. A
/// mismatch fails only when the module is post-processed, which a host build
/// never does.
#[test]
fn the_wasm_bindgen_pins_agree() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Some(lock) = read_repo_file(&root.join("Cargo.lock")) else {
        // A published .crate archive has no workspace around it.
        return;
    };
    let locked = lock
        .split("\n[[package]]\n")
        .find(|entry| entry.starts_with("name = \"wasm-bindgen\"\n"))
        .and_then(|entry| entry.lines().nth(1))
        .and_then(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("wasm-bindgen in Cargo.lock");

    for (file, needle) in [
        (
            "crates/offline-protocol-web/Cargo.toml",
            format!("wasm-bindgen = \"={locked}\""),
        ),
        (
            "bindings/web/scripts/build.sh",
            format!("WASM_BINDGEN_VERSION=\"{locked}\""),
        ),
        (
            ".github/workflows/ci.yml",
            format!("cargo install wasm-bindgen-cli --version {locked} --locked"),
        ),
        // The release builds the package it publishes to npm.
        (
            ".github/workflows/release.yml",
            format!("cargo install wasm-bindgen-cli --version {locked} --locked"),
        ),
        // The starter tells people which CLI to install by hand.
        (
            "bindings/web/starter/README.md",
            format!("cargo install wasm-bindgen-cli --version {locked} --locked"),
        ),
    ] {
        let text = read_repo_file(&root.join(file)).expect(file);
        assert!(
            text.contains(&needle),
            "{file} must name wasm-bindgen {locked}, the Cargo.lock version: expected `{needle}`"
        );
    }
}

/// The browser job is what proves the module runs; a rename that dropped it
/// from the workflow would leave every other job green.
#[test]
fn the_browser_tests_run_in_ci() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Some(ci) = read_repo_file(&root.join(".github/workflows/ci.yml")) else {
        return;
    };
    for needle in [
        "  web-binding:\n",
        "targets: wasm32-unknown-unknown",
        "bash bindings/web/scripts/build.sh",
        // What `npm publish` would ship, checked by the package's prepack.
        "- name: Pack the npm package",
        "bash bindings/web/scripts/test-browser.sh",
        "npx playwright install --with-deps chromium firefox webkit",
        "bash bindings/web/scripts/test-conformance.sh",
        // A lobby-only change must run the job that reloads it offline (W15).
        "- 'examples/web-lobby/**'",
        // The browser job opens the coordination example in two frames.
        "- 'examples/web-coordination/**'",
    ] {
        assert!(
            ci.contains(needle),
            "ci.yml no longer has `{}`",
            needle.trim()
        );
    }
    // The only check of W15's behaviour runs after the page loop, where a
    // tidy-up that kept only the loop would drop it with every job green.
    let script = read_repo_file(&root.join("bindings/web/scripts/test-browser.sh"))
        .expect("bindings/web/scripts/test-browser.sh");
    assert!(
        script.contains("node test/offline.mjs"),
        "test-browser.sh no longer runs test/offline.mjs"
    );
    // direct.html dials the example listener the script builds; without the
    // build the page fails, and without the path filter a change to the
    // listener never runs the page that dials it (W16).
    assert!(
        script.contains("-p offline-protocol-webrtc-direct --example listener"),
        "test-browser.sh no longer builds the example WebRTC Direct listener"
    );
    assert!(
        ci.contains("- 'crates/offline-protocol-webrtc-direct/**'"),
        "ci.yml's web filter no longer names the WebRTC Direct crate"
    );
}

/// The release packs @offline-protocol/web before anything ships, and
/// publishes only that tarball. Each line below is one a tidy-up could drop
/// with every job green: `release` without `web-package` in its needs ships
/// the GitHub release, npm's other package and crates.io while a broken pack
/// fails off to the side; a publish job without the switch goes red on every
/// release until npm has a trusted publisher; and a version gate that skips
/// the package lets the checked-in version name an older release.
#[test]
fn the_release_packs_the_web_package_before_it_ships() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Some(release) = read_repo_file(&root.join(".github/workflows/release.yml")) else {
        return;
    };
    // A job is its `  name:` line and every line after it up to the next
    // line indented by exactly two spaces (the next job, or a comment
    // heading it).
    let job = |name: &str| -> String {
        let header = format!("  {name}:");
        let mut lines = release.lines().skip_while(|line| *line != header);
        let first = lines
            .next()
            .unwrap_or_else(|| panic!("release.yml has no `{name}` job"));
        let body = lines.take_while(|line| !(line.starts_with("  ") && !line.starts_with("   ")));
        std::iter::once(first)
            .chain(body)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let needs = |name: &str| -> Vec<String> {
        let job = job(name);
        let line = job
            .lines()
            .find_map(|line| line.trim().strip_prefix("needs: ["))
            .unwrap_or_else(|| panic!("release.yml `{name}` has no one-line needs list"))
            .to_owned();
        line.trim_end_matches(']')
            .split(',')
            .map(|need| need.trim().to_owned())
            .collect()
    };

    assert!(
        needs("release").iter().any(|need| need == "web-package"),
        "release.yml `release` must need web-package, so a broken pack stops the release"
    );
    let pack = job("web-package");
    for needle in [
        "bash bindings/web/scripts/build.sh",
        "npm pack ",
        "name: web-package",
    ] {
        assert!(
            pack.contains(needle),
            "release.yml `web-package` no longer has `{needle}`"
        );
    }

    let publish_needs = needs("publish-npm-web");
    for need in ["web-package", "release"] {
        assert!(
            publish_needs.iter().any(|have| have == need),
            "release.yml `publish-npm-web` must need {need}"
        );
    }
    let publish = job("publish-npm-web");
    assert!(
        publish.contains("vars.NPM_WEB_PUBLISH == 'true'"),
        "release.yml `publish-npm-web` must publish only with NPM_WEB_PUBLISH on"
    );
    assert!(
        !publish.contains("if: env.REAL_RELEASE == 'true'"),
        "a `publish-npm-web` step keyed on REAL_RELEASE alone ignores the switch"
    );
    // It publishes what `web-package` checked, and builds nothing itself:
    // this job holds the npm identity.
    for absent in ["cargo ", "build.sh", "npm install", "npm ci"] {
        assert!(
            !publish.contains(absent),
            "release.yml `publish-npm-web` must not run `{absent}`: it holds the npm identity"
        );
    }

    // The read and the comparison, not the path: the gate's error message
    // names the file too, and would outlive a removed check.
    let gate = job("version-gate");
    for needle in [
        r#"WEB_VERSION="$(jq -r '.version // ""' bindings/web/package.json"#,
        r#"if [ "$TAG_CORE" != "$WEB_VERSION" ]; then"#,
    ] {
        assert!(
            gate.contains(needle),
            "release.yml's version gate no longer checks bindings/web/package.json: expected `{needle}`"
        );
    }

    let package =
        read_repo_file(&root.join("bindings/web/package.json")).expect("bindings/web/package.json");
    assert!(
        package.contains("\"prepack\": \"bash scripts/check-package.sh\""),
        "bindings/web/package.json's prepack no longer runs check-package.sh"
    );
}

/// The lobby's service worker caches every file the page loads (W15): the
/// SDK's, and every file beside the page. A file left out still loads
/// online, where everyone works, and fails only offline. The build id covers
/// the whole directory, so a file beside the page is never left out of it.
#[test]
fn the_lobby_caches_every_sdk_file() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if read_repo_file(&root.join("Cargo.lock")).is_none() {
        // A published .crate archive has no workspace around it.
        return;
    }
    // Inside the workspace a missing file fails: a guard that skipped a
    // moved sw.js would pass while checking nothing.
    let lobby = root.join("examples/web-lobby");
    let sw = read_repo_file(&lobby.join("sw.js")).expect("examples/web-lobby/sw.js");
    let assets = sw
        .split_once("const ASSETS = [")
        .and_then(|(_, rest)| rest.split_once("];"))
        .map(|(list, _)| list)
        .expect("sw.js has an ASSETS list");
    let quoted: Vec<&str> = assets.split('"').skip(1).step_by(2).collect();

    let entries = std::fs::read_dir(root.join("bindings/web/src")).expect("bindings/web/src");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        // A dotfile (Finder's .DS_Store, an editor's swap file) is no one's
        // asset, and build.sh's globs skip it too.
        if name.starts_with('.') {
            continue;
        }
        let Some(stem) = name.strip_suffix(".js") else {
            continue;
        };
        assert!(
            quoted.contains(&stem),
            "examples/web-lobby/sw.js does not cache bindings/web/src/{name}"
        );
    }
    for needle in [
        "pkg/offline_protocol_web.js",
        "pkg/offline_protocol_web_bg.wasm",
    ] {
        assert!(
            assets.contains(needle),
            "examples/web-lobby/sw.js does not cache `{needle}`"
        );
    }
    assert!(
        sw.contains("pkg/build-id.js"),
        "examples/web-lobby/sw.js no longer imports the build id"
    );

    // The page itself is cached as `./`. The README is not loaded, and the
    // service worker is not one of its own assets.
    assert!(
        quoted.contains(&"./"),
        "examples/web-lobby/sw.js does not cache the page"
    );
    let entries = std::fs::read_dir(&lobby).expect("examples/web-lobby");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || ["index.html", "sw.js", "README.md"].contains(&name.as_str()) {
            continue;
        }
        assert!(
            quoted.contains(&format!("./{name}").as_str()),
            "examples/web-lobby/sw.js does not cache examples/web-lobby/{name}"
        );
    }
    // And the other way: an entry with no file fails the install whole, so
    // every device keeps the build it has and a first visit caches nothing.
    for asset in &quoted {
        match asset.strip_prefix("./") {
            Some("") => {}
            Some(file) => assert!(
                lobby.join(file).is_file(),
                "examples/web-lobby/sw.js caches ./{file}, which does not exist"
            ),
            None => assert!(
                root.join(format!("bindings/web/src/{asset}.js")).is_file(),
                "examples/web-lobby/sw.js caches bindings/web/src/{asset}.js, which does not exist"
            ),
        }
    }

    let id = read_repo_file(&root.join("bindings/web/scripts/build-id.sh")).expect("build-id.sh");
    for needle in ["pkg/build-id.js", "examples/web-lobby/*"] {
        assert!(
            id.contains(needle),
            "build-id.sh no longer has `{needle}`: the build id names the lobby's cache"
        );
    }
    let build = read_repo_file(&root.join("bindings/web/scripts/build.sh")).expect("build.sh");
    assert!(
        build.contains("bash bindings/web/scripts/build-id.sh"),
        "build.sh no longer writes the build id after the module"
    );
}

/// A file named as a test fixture: a `test` or `tests` word in its name
/// (`nostr_tests.rs`, `relay.test.ts`, `test-utils.js`) or a `Test`/`Tests`
/// suffix on its stem (`ConsumerCheckTest.java`). A word, not a substring: a
/// shipped `docs/latest-relays.md` or `contest.md` is still read.
fn is_test_file(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    name.split(['_', '-', '.'])
        .any(|word| word.eq_ignore_ascii_case("test") || word.eq_ignore_ascii_case("tests"))
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
}

#[test]
fn the_relay_guard_skips_test_files_by_word() {
    for fixture in [
        "nostr_tests.rs",
        "tests.rs",
        "relay.test.ts",
        "test-utils.js",
        "test_bridge.py",
        "ConsumerCheckTest.java",
        "BridgeTests.swift",
    ] {
        assert!(
            is_test_file(fixture),
            "not taken for a test file: {fixture}"
        );
    }
    for shipped in [
        "latest-relays.md",
        "contest.md",
        "attestation.rs",
        "nostr.md",
    ] {
        assert!(!is_test_file(shipped), "taken for a test file: {shipped}");
    }
}

/// The Bluetooth carrier names the GATT contract's UUIDs as the Rust
/// constants do, and its fallback payload is the transport's floor. A page
/// looks every characteristic up by UUID on a peer built on another
/// platform, so a drift here makes every device read as one without the
/// SDK's service. Identity has no Rust constant; the chapter's table is its
/// home.
#[test]
fn the_bluetooth_carrier_names_the_contracts_uuids() {
    use offline_protocol_transport::constants::{
        BLE_APP_TAG_CHAR_UUID, BLE_DEVICE_ID_CHAR_UUID, BLE_HELLO_CHAR_UUID, BLE_MAX_FRAGMENT_SIZE,
        BLE_MESSAGE_CHAR_UUID, BLE_SERVICE_UUID,
    };
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Some(carrier) = read_repo_file(&root.join("bindings/web/src/bluetooth.js")) else {
        // A published .crate archive has no workspace around it.
        return;
    };
    let spec = read_repo_file(&root.join("docs/spec/ble-framing.md")).expect("the BLE chapter");
    let identity = "6E400004-B5A3-F393-E0A9-E50E24DCCA9E";
    assert!(
        spec.contains(&format!("| Identity | `{identity}` |")),
        "the BLE chapter's table no longer names Identity as {identity}"
    );
    for (name, uuid) in [
        ("SERVICE", BLE_SERVICE_UUID),
        ("MESSAGE", BLE_MESSAGE_CHAR_UUID),
        ("DEVICE_ID", BLE_DEVICE_ID_CHAR_UUID),
        ("IDENTITY", identity),
        ("APP_TAG", BLE_APP_TAG_CHAR_UUID),
        ("HELLO", BLE_HELLO_CHAR_UUID),
    ] {
        let declared = format!("const {name} = \"{}\";", uuid.to_ascii_lowercase());
        assert!(
            carrier.contains(&declared),
            "bluetooth.js must declare {declared} (Web Bluetooth takes lowercase UUIDs)"
        );
    }
    assert!(
        carrier.contains(&format!("const FLOOR_PAYLOAD = {BLE_MAX_FRAGMENT_SIZE};")),
        "bluetooth.js must fall back to the transport's {BLE_MAX_FRAGMENT_SIZE}-byte floor"
    );
}

/// No shipped file names a relay. The relays a node uses are the
/// application's choice, through its configuration, and a URL in a doc, a
/// doc comment or an example is a default by another name: it becomes the
/// relay every application copies. Test fixtures may name hosts, and the
/// reserved names (`localhost`, loopback, `*.example`, `example.com` and its
/// siblings, `*.invalid`, `*.test`) are placeholders, not relays.
#[test]
fn no_shipped_file_names_a_relay() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if read_repo_file(&root.join("Cargo.lock")).is_none() {
        // A published .crate archive has no workspace around it.
        return;
    }
    const SKIPPED_DIRS: &[&str] = &[
        ".git",
        "target",
        "node_modules",
        "pkg",
        "build",
        "Pods",
        "DerivedData",
        ".gradle",
        "venv",
        ".venv",
        "dist",
        "test",
        "tests",
        "__tests__",
        "testdata",
        "changelog",
    ];
    const SCANNED: &[&str] = &[
        "md", "rs", "ts", "tsx", "js", "mjs", "swift", "kt", "py", "html", "toml", "yml", "yaml",
        "dart", "rb", "java", "c", "h",
    ];
    let reserved = |host: &str| {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        host == "localhost"
            || host.starts_with("127.")
            || ["example", "invalid", "test", "localhost"]
                .iter()
                .any(|tld| host.ends_with(&format!(".{tld}")))
            || ["example.com", "example.org", "example.net"]
                .iter()
                .any(|name| host == *name || host.ends_with(&format!(".{name}")))
    };
    let mut found = Vec::new();
    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if path.is_dir() {
                if !SKIPPED_DIRS.contains(&name.as_str()) {
                    stack.push(path);
                }
                continue;
            }
            let scanned = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| SCANNED.contains(&e));
            if !scanned || is_test_file(&name) || name == "CHANGELOG.md" {
                continue;
            }
            let Some(text) = read_repo_file(&path) else {
                continue;
            };
            for (number, line) in text.lines().enumerate() {
                for scheme in ["wss://", "ws://"] {
                    let mut rest = line;
                    while let Some(at) = rest.find(scheme) {
                        let after = &rest[at + scheme.len()..];
                        let host: String = after
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
                            .collect();
                        let last = host.rsplit('.').next().unwrap_or("");
                        let public = host.contains('.')
                            && last.len() >= 2
                            && last.chars().all(|c| c.is_ascii_alphabetic());
                        if public && !reserved(&host) {
                            let shown = path.strip_prefix(&root).unwrap_or(&path).display();
                            found.push(format!("{shown}:{}: {scheme}{host}", number + 1));
                        }
                        rest = after;
                    }
                }
            }
        }
    }
    assert!(
        found.is_empty(),
        "shipped files name relays; the application chooses its own, so show a \
         placeholder (wss://relay.example) instead:\n{}",
        found.join("\n")
    );
}

/// The page remembers a signalling session until the newest offer it has
/// seen for it stops being fresh, by the bound the worker reports, rather
/// than for a fixed time from first sight. A fixed hold forgets a session
/// whose republished offer, or whose joiner's fast clock, keeps it fresh
/// longer, and a relay's late repeat then opens a second connection (W11).
/// The bound itself is pinned by
/// `an_opened_signal_says_how_long_a_relay_can_repeat_it`.
#[test]
fn the_host_remembers_a_session_as_long_as_its_offer_is_fresh() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let Some(page) = read_repo_file(&root.join("bindings/web/src/nostr-signal.js")) else {
        return;
    };
    let host = page
        .split_once("async host(")
        .and_then(|(_, rest)| rest.split_once("async join("))
        .map(|(host, _)| host)
        .expect("nostr-signal.js defines host() before join()");
    for repeat_or_first in [
        "hold(signal.session, known, signal.freshUntilMs)",
        "hold(signal.session, entry, signal.freshUntilMs)",
    ] {
        assert!(
            host.contains(repeat_or_first),
            "host() does not hold a session by the offer's freshness: `{repeat_or_first}`"
        );
    }
    assert!(
        !page.contains("SESSION_HOLD_MS"),
        "nostr-signal.js holds a session for a fixed time again"
    );
}

/// The files of one node's two logs, kept across a restart.
pub(crate) struct Disk {
    pub(crate) mls: (MemoryFile, MemoryFile),
    pub(crate) state: (MemoryFile, MemoryFile),
}

impl Disk {
    pub(crate) fn new() -> Self {
        Self {
            mls: Default::default(),
            state: Default::default(),
        }
    }

    pub(crate) fn boot(&self, profile: &str) -> Peer {
        self.boot_measured(profile).0
    }

    /// [`Self::boot`], with the two logs for a test that reads their costs.
    fn boot_measured(&self, profile: &str) -> (Peer, [Arc<LogStore<MemoryFile>>; 2]) {
        let key = [42u8; STORE_KEY_BYTES];
        let mls = LogStore::open(&key, Category::Mls, self.mls.0.clone(), self.mls.1.clone())
            .expect("mls log");
        let state = LogStore::open(
            &key,
            Category::ProtocolState,
            self.state.0.clone(),
            self.state.1.clone(),
        )
        .expect("state log");
        let (mls, state) = (Arc::new(mls), Arc::new(state));
        let mut node = Node::new("web-test", profile).expect("node");
        let address = node
            .initialize_with(mls.clone(), state.clone())
            .expect("initialize");
        node.start().expect("start");
        let link = node.open_link().expect("link");
        let peer = Peer {
            node,
            link,
            events: Vec::new(),
            address,
        };
        (peer, [mls, state])
    }
}

#[test]
fn a_node_killed_and_restarted_over_its_logs_is_the_same_member() {
    let mut a = peer("host");
    let disk = Disk::new();
    let mut b = disk.boot("player");
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    let info: serde_json::Value =
        serde_json::from_str(&a.node.create_group("lobby").expect("group")).expect("json");
    let group = info["group_id"].as_str().expect("group id").to_string();
    let mut invited = false;
    for _ in 0..40 {
        if a.node.invite_to_group(&group, &b_addr).is_ok() {
            invited = true;
            break;
        }
        run_until(&mut a, &mut b, |_, _| true);
    }
    assert!(invited, "the invite never found the member's key package");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "group_member_added",
        "group_id",
        &group
    )));
    a.node
        .send_group_message(&group, "before", false)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events
            .iter()
            .any(|e| e["type"] == "group_message_received" && e["content"] == "before")
    }));

    // A crash: b is dropped without stop, and a's carrier to it closes.
    drop(b);
    a.node.close_link(a.link);
    a.link = a.node.open_link().expect("link");
    a.events.clear();

    let mut b = disk.boot("player");
    assert_eq!(
        b.address, b_addr,
        "a restart must load the identity, not mint one"
    );
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "neighbor_discovered", "peer_id", &b_addr)
    }));
    a.node
        .send_group_message(&group, "after", false)
        .expect("send");
    assert!(
        run_until(&mut a, &mut b, |_, b| {
            b.events
                .iter()
                .any(|e| e["type"] == "group_message_received" && e["content"] == "after")
        }),
        "the restarted member could not read the group: {:?}",
        b.events
    );
    assert!(
        !b.events
            .iter()
            .any(|e| e["type"] == "message_decryption_failed"),
        "{:?}",
        b.events
    );
}

/// Store flushes per message for one member at 10 Hz-style sends: what an
/// ephemeral send saves against the acknowledged ladder (W10).
#[test]
fn an_ephemeral_group_send_costs_fewer_flushes_than_a_reliable_one() {
    let disk = Disk::new();
    let (mut a, logs) = disk.boot_measured("host");
    let mut b = peer("player");
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    let info: serde_json::Value =
        serde_json::from_str(&a.node.create_group("pong").expect("group")).expect("json");
    let group = info["group_id"].as_str().expect("group id").to_string();
    let mut invited = false;
    for _ in 0..40 {
        if a.node.invite_to_group(&group, &b_addr).is_ok() {
            invited = true;
            break;
        }
        run_until(&mut a, &mut b, |_, _| true);
    }
    assert!(invited, "the invite never found the member's key package");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "group_member_added",
        "group_id",
        &group
    )));
    assert!(run_until(&mut a, &mut b, |_, _| true));

    let flushes = |_: &Peer| logs.iter().map(|log| log.stats().flushes).sum::<u64>();
    const SENDS: usize = 20;
    let measure = |a: &mut Peer, b: &mut Peer, ephemeral: bool, tag: &str| {
        let before = flushes(a);
        for n in 0..SENDS {
            a.node
                .send_group_message(&group, &format!("{tag} {n}"), ephemeral)
                .expect("send");
            let wanted = format!("{tag} {n}");
            assert!(run_until(a, b, |_, b| b.events.iter().any(|e| e["type"]
                == "group_message_received"
                && e["content"] == wanted.as_str())));
        }
        // Let acknowledgements land and the outbox settle.
        for _ in 0..8 {
            run_until(a, b, |_, _| true);
        }
        (flushes(a) - before) as f64 / SENDS as f64
    };
    let reliable = measure(&mut a, &mut b, false, "reliable");
    let ephemeral = measure(&mut a, &mut b, true, "ephemeral");
    eprintln!("flushes per group message: reliable {reliable:.2}, ephemeral {ephemeral:.2}");
    assert!(
        ephemeral < reliable,
        "reliable {reliable:.2} vs ephemeral {ephemeral:.2}"
    );
}

#[test]
fn an_ephemeral_direct_message_with_no_link_fails_at_once() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    a.node
        .send_message(&b_addr, "paddle 4", true, None)
        .expect("linked and confirmed");
    assert!(run_until(&mut a, &mut b, |_, b| b
        .events
        .iter()
        .any(
            |e| e["type"] == "message_received" && e["content"] == "paddle 4"
        )));
    a.node.close_link(a.link);
    let error = a
        .node
        .send_message(&b_addr, "paddle 5", true, None)
        .expect_err("no link");
    assert!(error.0.contains("live direct link"), "{}", error.0);
}

// ----------------------------------------------------------------------
// Expiry and cancel (W19)
// ----------------------------------------------------------------------

fn received(p: &Peer, content: &str) -> bool {
    saw(p, "message_received", "content", content)
}

fn in_ms(ms: i64) -> Option<i64> {
    use offline_protocol_core::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("after 1970");
    Some(now.as_millis() as i64 + ms)
}

#[test]
fn a_message_with_an_expiry_arrives_before_it() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    a.node
        .send_message(&b_addr, "still fresh", false, in_ms(60_000))
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| received(b, "still fresh")));
}

#[test]
fn a_message_that_expires_undelivered_is_reported_and_never_sent() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    // No frame has crossed, so the message waits for a session.
    let id = a
        .node
        .send_message(&b_addr, "too late", false, in_ms(50))
        .expect("queued");
    std::thread::sleep(Duration::from_millis(60));
    a.node.process().expect("process");
    // The session forms afterwards, and a later message crosses it.
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
            && saw(a, "message_failed", "message_id", &id)
    }));
    assert!(saw(&a, "message_failed", "reason", "Message expired"));
    a.node
        .send_message(&b_addr, "after it", false, None)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| received(b, "after it")));
    assert!(!received(&b, "too late"));
}

#[test]
fn an_expiry_in_the_past_or_on_an_ephemeral_send_is_refused() {
    let (mut a, b) = (peer("alice"), peer("bob"));
    a.node
        .send_message(&b.address, "late", false, in_ms(-1))
        .expect_err("already past");
    a.node
        .send_message(&b.address, "both", true, in_ms(60_000))
        .expect_err("ephemeral with an expiry");
}

/// The queued frame sits in the link's transport, below the engine's outbox,
/// until the page takes it, so a cancel that missed that queue would still
/// send.
#[test]
fn a_cancelled_message_is_not_handed_to_the_page() {
    let (mut a, mut b) = (peer("alice"), peer("bob"));
    let b_addr = b.address.clone();
    assert!(run_until(&mut a, &mut b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    let id = a
        .node
        .send_message(&b_addr, "taken back", false, None)
        .expect("send");
    assert!(a.node.cancel_outgoing_message(&id).expect("cancel"));
    assert!(!a.node.cancel_outgoing_message(&id).expect("again"));
    a.node
        .send_message(&b_addr, "after it", false, None)
        .expect("send");
    assert!(run_until(&mut a, &mut b, |_, b| received(b, "after it")));
    assert!(!received(&b, "taken back"));
    a.node
        .cancel_outgoing_message("not an id")
        .expect_err("not a message id");
}

// ----------------------------------------------------------------------
// Device linking (ADR 0042, W18)
// ----------------------------------------------------------------------

fn linked_devices(p: &mut Peer) -> Vec<String> {
    serde_json::from_str(&p.node.list_linked_devices().expect("devices")).expect("json")
}

/// `b` consumes a code `a` issued and joins `a`'s personal space.
fn link(a: &mut Peer, b: &mut Peer) -> String {
    let b_addr = b.address.clone();
    assert!(run_until(a, b, |a, _| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
    }));
    let code = a.node.create_device_link_code(Some(120)).expect("code");
    assert!(code.starts_with("oplink1."), "{code}");
    let space = a.node.personal_space_id().expect("a code makes the space");
    assert_eq!(
        b.node.link_device_with_code(&code).expect("link"),
        a.address,
        "linking names the issuer"
    );
    assert!(
        run_until(a, b, |a, b| {
            saw(b, "device_linked", "device_address", &b_addr)
                && saw(a, "device_linked", "device_address", &b_addr)
        }),
        "b was never linked: a {:?}, b {:?}",
        a.events,
        b.events
    );
    assert_eq!(b.node.personal_space_id().as_deref(), Some(space.as_str()));
    space
}

#[test]
fn a_device_links_with_a_code_and_the_space_carries_a_document() {
    let (disk_a, disk_b) = (Disk::new(), Disk::new());
    let (mut a, mut b) = (disk_a.boot("laptop"), disk_b.boot("phone"));
    assert_eq!(b.node.personal_space_id(), None);
    assert!(linked_devices(&mut b).is_empty());

    let space = link(&mut a, &mut b);
    let mut devices = vec![a.address.clone(), b.address.clone()];
    devices.sort();
    assert_eq!(linked_devices(&mut a), devices);
    assert_eq!(linked_devices(&mut b), devices);

    a.node
        .data_map_set(
            &space,
            "settings",
            "fields",
            "theme",
            r#"{"kind":"text","value":"dark"}"#,
        )
        .expect("set");
    a.node.data_flush(&space, "settings").expect("flush");
    assert!(run_until(&mut a, &mut b, |_, b| {
        b.events.iter().any(|e| {
            e["type"] == "data_changed" && e["space_id"] == space && e["doc_id"] == "settings"
        })
    }));
    assert_eq!(
        b.node
            .data_map_get_json(&space, "settings", "fields", "theme")
            .expect("get")
            .as_deref(),
        Some(r#"{"kind":"text","value":"dark"}"#)
    );
}

#[test]
fn a_linked_node_restarted_over_its_logs_is_still_in_the_space() {
    let (disk_a, disk_b) = (Disk::new(), Disk::new());
    let (mut a, mut b) = (disk_a.boot("laptop"), disk_b.boot("phone"));
    let space = link(&mut a, &mut b);
    let b_addr = b.address.clone();

    drop(b);
    a.node.close_link(a.link);
    a.link = a.node.open_link().expect("link");
    let b = disk_b.boot("phone");
    assert_eq!(b.address, b_addr, "a restart loads the identity");
    assert_eq!(
        b.node.personal_space_id().as_deref(),
        Some(space.as_str()),
        "the record that makes the group the personal space is in the sealed log"
    );
}

#[test]
fn an_unlinked_node_is_told_and_leaves_the_space() {
    let (disk_a, disk_b) = (Disk::new(), Disk::new());
    let (mut a, mut b) = (disk_a.boot("laptop"), disk_b.boot("phone"));
    link(&mut a, &mut b);
    let b_addr = b.address.clone();

    a.node.unlink_device(&b_addr).expect("unlink");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "device_unlinked",
        "device_address",
        &b_addr
    )));
    assert_eq!(b.node.personal_space_id(), None);
    assert_eq!(linked_devices(&mut a), vec![a.address.clone()]);
}

#[test]
fn a_code_from_a_worker_that_ended_is_refused() {
    // A code lives in the engine, and in a browser the engine lives in the
    // worker: a reload revokes it (W18).
    let disk_a = Disk::new();
    let mut a = disk_a.boot("laptop");
    let code = a.node.create_device_link_code(None).expect("code");
    drop(a);
    let mut a = disk_a.boot("laptop");
    let mut b = peer("phone");
    let a_addr = a.address.clone();
    b.node
        .link_device_with_code(&code)
        .expect("the request is sent");
    assert!(
        run_until(&mut a, &mut b, |a, b| {
            saw(a, "device_link_refused", "reason", "wrong_secret")
                && saw(b, "device_link_refused", "peer_id", &a_addr)
        }),
        "a {:?}, b {:?}",
        a.events,
        b.events
    );
    assert_eq!(b.node.personal_space_id(), None);
}

#[test]
fn linked_nodes_see_what_each_other_is_called() {
    let (disk_a, disk_b) = (Disk::new(), Disk::new());
    let (mut a, mut b) = (disk_a.boot("laptop"), disk_b.boot("phone"));
    a.node
        .set_device_name(Some("Laptop".to_string()))
        .expect("name before linking");
    link(&mut a, &mut b);
    b.node
        .set_device_name(Some("Phone".to_string()))
        .expect("name after linking");
    let b_addr = b.address.clone();
    assert!(
        run_until(&mut a, &mut b, |a, _| a
            .events
            .iter()
            .any(|e| e["type"] == "linked_devices_changed")),
        "the laptop never heard the phone's entry change"
    );

    let listed: Vec<serde_json::Value> =
        serde_json::from_str(&a.node.linked_devices().expect("devices")).expect("json");
    let phone = listed
        .iter()
        .find(|entry| entry["address"] == b_addr.as_str())
        .expect("the phone is listed");
    assert_eq!(phone["name"], "Phone");
    assert_eq!(phone["thisDevice"], false);
    assert!(phone["lastActiveMs"].is_i64());
    let laptop = listed
        .iter()
        .find(|entry| entry["thisDevice"] == true)
        .expect("this node is listed");
    assert_eq!(laptop["name"], "Laptop");

    a.node.set_device_name(None).expect("clear");
    let listed: Vec<serde_json::Value> =
        serde_json::from_str(&a.node.linked_devices().expect("devices")).expect("json");
    assert!(listed
        .iter()
        .any(|entry| entry["thisDevice"] == true && entry["name"].is_null()));
}
