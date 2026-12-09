//! Replicated documents between two browser engines on one host, over the
//! links a page would carry (`crate::data`).
//!
//! A 1:1 space is named after the other replica's address, so the two sides
//! name one space differently: a document `a` writes in `b`'s address arrives
//! at `b` in `a`'s.

use base64::Engine as _;

use crate::tests::{peer, run_until, saw, Disk, Peer};

/// Two linked engines whose session has formed both ways.
fn linked(a: &str, b: &str) -> (Peer, Peer) {
    let (mut a, mut b) = (peer(a), peer(b));
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());
    assert!(run_until(&mut a, &mut b, |a, b| {
        saw(a, "secure_session_established", "peer_id", &b_addr)
            && saw(b, "secure_session_established", "peer_id", &a_addr)
    }));
    (a, b)
}

fn text(value: &str) -> String {
    serde_json::json!({ "kind": "text", "value": value }).to_string()
}

fn get(p: &mut Peer, space: &str, doc: &str, key: &str) -> Option<serde_json::Value> {
    p.node
        .data_map_get_json(space, doc, "fields", key)
        .ok()
        .flatten()
        .map(|json| serde_json::from_str(&json).expect("value json"))
}

fn docs(p: &mut Peer, space: &str) -> Vec<String> {
    serde_json::from_str(&p.node.data_list_docs(space).expect("list docs")).expect("json")
}

#[test]
fn a_document_edited_on_one_browser_replicates_to_the_other_and_back() {
    let (mut a, mut b) = linked("alice", "bob");
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());

    a.node.data_create_doc(&b_addr, "notes").expect("create");
    a.node
        .data_map_set(&b_addr, "notes", "fields", "title", &text("plan"))
        .expect("map set");
    a.node
        .data_text_insert(&b_addr, "notes", "body", 0, "hello")
        .expect("text insert");
    a.node
        .data_counter_increment(&b_addr, "notes", "votes", 2.0)
        .expect("counter");
    a.node
        .data_list_push(&b_addr, "notes", "items", &text("milk"))
        .expect("list push");
    a.node.data_flush(&b_addr, "notes").expect("flush");

    assert!(
        run_until(&mut a, &mut b, |_, b| b.events.iter().any(|e| {
            e["type"] == "data_changed" && e["space_id"] == a_addr && e["doc_id"] == "notes"
        })),
        "the edit never reached the other browser: {:?}",
        b.events
    );
    assert_eq!(docs(&mut b, &a_addr), ["notes"]);
    assert_eq!(
        get(&mut b, &a_addr, "notes", "title"),
        Some(serde_json::json!({ "kind": "text", "value": "plan" }))
    );
    assert_eq!(
        b.node
            .data_text_value(&a_addr, "notes", "body")
            .expect("text"),
        "hello"
    );
    assert_eq!(
        b.node
            .data_counter_value(&a_addr, "notes", "votes")
            .expect("counter"),
        2.0
    );
    assert_eq!(
        b.node
            .data_list_len(&a_addr, "notes", "items")
            .expect("list len"),
        1
    );
    let spaces: Vec<String> =
        serde_json::from_str(&b.node.data_list_spaces().expect("spaces")).expect("json");
    assert!(spaces.contains(&a_addr), "{spaces:?}");

    // And back: an edit on the receiving side reaches the writer.
    b.node
        .data_text_insert(&a_addr, "notes", "body", 5, " world")
        .expect("text insert");
    a.events.clear();
    b.node.data_flush(&a_addr, "notes").expect("flush");
    assert!(
        run_until(&mut a, &mut b, |a, _| a.events.iter().any(|e| {
            e["type"] == "data_changed" && e["space_id"] == b_addr && e["doc_id"] == "notes"
        })),
        "the reply edit never came back"
    );
    assert_eq!(
        a.node
            .data_text_value(&b_addr, "notes", "body")
            .expect("text"),
        "hello world"
    );
    let a_json: serde_json::Value =
        serde_json::from_str(&a.node.data_doc_json(&b_addr, "notes").expect("json")).expect("json");
    let b_json: serde_json::Value =
        serde_json::from_str(&b.node.data_doc_json(&a_addr, "notes").expect("json")).expect("json");
    assert_eq!(a_json, b_json, "the replicas did not converge");
    assert!(!a
        .node
        .data_export_raw(&b_addr, "notes")
        .expect("raw")
        .is_empty());
    assert!(a.node.data_doc_size(&b_addr, "notes").expect("size") > 0);
}

#[test]
fn a_removed_document_is_removed_from_the_other_replica() {
    let (mut a, mut b) = linked("alice", "bob");
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());

    a.node
        .data_map_set(&b_addr, "draft", "fields", "k", &text("v"))
        .expect("map set");
    a.node.data_flush(&b_addr, "draft").expect("flush");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "data_changed",
        "doc_id",
        "draft"
    )));

    a.node.data_remove_doc(&b_addr, "draft").expect("remove");
    assert!(
        run_until(&mut a, &mut b, |a, b| saw_removed(a, &b_addr, "local")
            && saw_removed(b, &a_addr, "peer")),
        "the removal never reached the other browser: {:?}",
        b.events
    );
    assert!(docs(&mut b, &a_addr).is_empty());
    assert!(docs(&mut a, &b_addr).is_empty());
}

fn saw_removed(p: &Peer, space: &str, by: &str) -> bool {
    p.events.iter().any(|e| {
        e["type"] == "data_doc_removed"
            && e["space_id"] == space
            && e["doc_id"] == "draft"
            && e["by"] == by
    })
}

/// Pumps one engine alone, so its events reach `p.events`.
fn drain(p: &mut Peer) {
    p.node.process().expect("process");
    while let Some(json) = p.node.poll_event() {
        p.events
            .push(serde_json::from_str(&json).expect("event json"));
    }
}

#[test]
fn documents_survive_a_restart_sealed_in_the_log() {
    let disk = Disk::new();
    let space = peer("someone").address;
    let marker = "plaintext-that-must-not-reach-the-disk";

    let mut node = disk.boot("writer");
    node.node
        .data_map_set(&space, "profile", "fields", "name", &text(marker))
        .expect("map set");
    node.node.data_flush(&space, "profile").expect("flush");
    drain(&mut node);
    assert!(saw(&node, "data_changed", "doc_id", "profile"));
    // A crash: dropped without stop. A flushed edit is durable.
    drop(node);

    let mut node = disk.boot("writer");
    assert_eq!(
        get(&mut node, &space, "profile", "name"),
        Some(serde_json::json!({ "kind": "text", "value": marker }))
    );

    // An edit never flushed by the page is flushed by stop, before the
    // worker closes the store.
    node.node
        .data_map_set(&space, "profile", "fields", "city", &text("Lisbon"))
        .expect("map set");
    node.node.stop().expect("stop");
    // Not dropped: the engine's own drop flushes too, but in the browser
    // the worker closes the store right after stop, before anything frees
    // the engine, so that later flush is refused.
    std::mem::forget(node);

    let mut node = disk.boot("writer");
    assert_eq!(
        get(&mut node, &space, "profile", "city"),
        Some(serde_json::json!({ "kind": "text", "value": "Lisbon" })),
        "stop did not flush the open document"
    );
    assert_eq!(docs(&mut node, &space), ["profile"]);

    // Sealed: neither log file holds the document's text.
    let state = disk.state.0 .0.lock().expect("file").clone();
    let spare = disk.state.1 .0.lock().expect("file").clone();
    assert!(!state.is_empty(), "the document went to no log");
    for bytes in [state, spare] {
        assert!(
            !bytes
                .windows(marker.len())
                .any(|window| window == marker.as_bytes()),
            "a document's text reached the log in the clear"
        );
    }
}

/// Every kind the definition names crosses as the same JSON a native
/// binding reads, written on one engine and read on the other.
#[test]
fn every_value_kind_round_trips_in_the_shared_json_shape() {
    let (mut a, mut b) = linked("alice", "bob");
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());
    let hash = crate::data::attachment_hash(b"a photo");
    let values = [
        ("null", serde_json::json!({ "kind": "null" })),
        ("bool", serde_json::json!({ "kind": "bool", "value": true })),
        ("int", serde_json::json!({ "kind": "int", "value": -42 })),
        (
            "float",
            serde_json::json!({ "kind": "float", "value": 1.5 }),
        ),
        (
            "text",
            serde_json::json!({ "kind": "text", "value": "héllo ✓" }),
        ),
        (
            "bytes",
            serde_json::json!({ "kind": "bytes", "value": [0, 1, 255] }),
        ),
        (
            "attachment",
            serde_json::json!({
                "kind": "attachment",
                "hash": hash,
                "size": 7,
                "name": "photo.jpg",
                "mime": "image/jpeg",
            }),
        ),
        (
            "bare_attachment",
            serde_json::json!({ "kind": "attachment", "hash": hash, "size": 7 }),
        ),
    ];
    for (key, value) in &values {
        a.node
            .data_map_set(&b_addr, "kinds", "fields", key, &value.to_string())
            .expect(key);
        assert_eq!(get(&mut a, &b_addr, "kinds", key).as_ref(), Some(value));
    }
    a.node.data_flush(&b_addr, "kinds").expect("flush");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "data_changed",
        "doc_id",
        "kinds"
    )));
    for (key, value) in &values {
        assert_eq!(
            get(&mut b, &a_addr, "kinds", key).as_ref(),
            Some(value),
            "{key}"
        );
    }
    assert_eq!(get(&mut b, &a_addr, "kinds", "absent"), None);

    let error = a
        .node
        .data_map_set(&b_addr, "kinds", "fields", "bad", r#"{"value":1}"#)
        .expect_err("no kind");
    assert!(error.0.contains("attachment"), "{}", error.0);
}

#[test]
fn an_attachment_is_fetched_from_the_browser_that_holds_it_or_declined() {
    let (mut a, mut b) = linked("alice", "bob");
    let (a_addr, b_addr) = (a.address.clone(), b.address.clone());
    let bytes = vec![7u8; 40_000];
    let hash = crate::data::attachment_hash(&bytes);
    let reference = serde_json::json!({ "kind": "attachment", "hash": hash, "size": bytes.len() });
    a.node
        .data_map_set(&b_addr, "album", "fields", "cover", &reference.to_string())
        .expect("reference");
    a.node.data_flush(&b_addr, "album").expect("flush");
    assert!(run_until(&mut a, &mut b, |_, b| saw(
        b,
        "data_changed",
        "doc_id",
        "album"
    )));

    // The fetch needs the peer's attachment capability, which arrives with
    // its post-session key package and may still be in flight.
    let mut asked = false;
    for _ in 0..40 {
        if b.node.data_fetch_attachment(&a_addr, &hash).is_ok() {
            asked = true;
            break;
        }
        run_until(&mut a, &mut b, |_, _| true);
    }
    assert!(asked, "the fetch never found the peer's capability");
    assert!(
        run_until(&mut a, &mut b, |a, _| a.events.iter().any(|e| {
            e["type"] == "data_attachment_requested"
                && e["space_id"] == b_addr
                && e["peer_id"] == b_addr
                && e["hash"] == hash
        })),
        "the holder was never asked: {:?}",
        a.events
    );
    assert!(a
        .node
        .data_provide_attachment(&b_addr, &b_addr, &hash, b"other bytes".to_vec())
        .is_err());
    a.node
        .data_provide_attachment(&b_addr, &b_addr, &hash, bytes.clone())
        .expect("provide");
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    assert!(
        run_until(&mut a, &mut b, |_, b| b.events.iter().any(|e| {
            e["type"] == "data_attachment_received"
                && e["space_id"] == a_addr
                && e["hash"] == hash
                && e["data"] == encoded.as_str()
        })),
        "the bytes never arrived: {:?}",
        b.events
            .iter()
            .map(|e| e["type"].clone())
            .collect::<Vec<_>>()
    );

    let missing = crate::data::attachment_hash(b"never kept");
    b.node
        .data_fetch_attachment(&a_addr, &missing)
        .expect("fetch");
    assert!(run_until(&mut a, &mut b, |a, _| saw(
        a,
        "data_attachment_requested",
        "hash",
        &missing
    )));
    a.node
        .data_decline_attachment(&b_addr, &b_addr, &missing)
        .expect("decline");
    assert!(run_until(&mut a, &mut b, |_, b| b.events.iter().any(|e| {
        e["type"] == "data_attachment_unavailable"
            && e["hash"] == missing
            && e["reason"] == "declined"
    })));
}

/// Every `DataValue` kind is in the page's declared union and in the hint a
/// malformed value gets.
///
/// Values cross as JSON, so no generator writes the page's type, and a
/// missing member of a union is legal TypeScript: the React Native union
/// once lacked `attachment` while every build stayed green, and an
/// application switching on `kind` could not handle a value its types said
/// could not exist. The kinds are read from the enum, so a new one is what
/// fails this.
#[test]
fn the_page_types_name_every_data_value_kind() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &str| {
        std::fs::read_to_string(root.join(path))
            .ok()
            .map(|text| text.replace("\r\n", "\n"))
    };
    let (Some(value_rs), Some(types)) = (
        read("crates/offline-protocol-data/src/value.rs"),
        read("bindings/web/src/index.d.ts"),
    ) else {
        // A published .crate archive has no workspace around it.
        return;
    };
    let body = value_rs
        .split_once("pub enum DataValue {")
        .and_then(|(_, rest)| rest.split_once("\n}\n"))
        .map(|(body, _)| body)
        .expect("offline-protocol-data declares pub enum DataValue");
    // A variant is `Name,` or `Name {` at one level of indent; the enum is
    // `rename_all = "snake_case"` and every name is one word.
    let kinds: Vec<String> = body
        .lines()
        .filter_map(|line| line.strip_prefix("    "))
        .filter(|line| line.starts_with(|c: char| c.is_ascii_uppercase()))
        .filter_map(|line| line.strip_suffix(" {").or_else(|| line.strip_suffix(',')))
        .filter(|name| name.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(str::to_lowercase)
        .collect();
    assert!(
        kinds.len() >= 7 && kinds.iter().any(|kind| kind == "attachment"),
        "the variant parser is broken: {kinds:?}"
    );
    let union = types
        .split_once("export type DataValue =")
        .and_then(|(_, rest)| rest.split_once(";\n\n"))
        .map(|(union, _)| union)
        .expect("index.d.ts declares the DataValue union");
    let hint = crate::data::value_from_json("{}")
        .expect_err("not a value")
        .0;
    for kind in &kinds {
        assert!(
            union.contains(&format!("kind: \"{kind}\"")),
            "DataValue::{kind} is missing from the DataValue union in bindings/web/src/index.d.ts"
        );
        assert!(
            hint.contains(kind.as_str()),
            "the value hint does not name {kind}"
        );
    }
}
