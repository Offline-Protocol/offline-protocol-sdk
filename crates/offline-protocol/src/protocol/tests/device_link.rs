//! Device linking (ADR 0042), end to end over the real paths.
//!
//! Every frame here is produced by the engine, carried by a transport and
//! dispatched by the engine: the link request through the signature gate
//! and the connection request handler, the admission through the invite
//! path, the Welcome and commits through the group handlers, and documents
//! through group replication. What is pinned is the ceremony's promise: a
//! device holding a live code ends up in the personal space and sees its
//! documents, and no other request admits anyone.

use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use offline_protocol_core::Message;
use offline_protocol_data::DataValue;
use offline_protocol_transport::{MockTransport, Transport, TransportType};

use crate::mls::InMemoryStorage;
use crate::protocol::personal_space::BLOCKS_DOC;
use crate::protocol::storage_keys;
use crate::protocol::tests::create_test_config_for_user;
use crate::protocol::{OfflineProtocol, TestProtocolStateStorage};
use crate::test_identity::id;
use crate::{Error, Event, ProtocolConfig};

const WRAPPING_KEY: [u8; 32] = [9; 32];

struct Device {
    label: String,
    protocol: OfflineProtocol,
    transport: MockTransport,
    address: String,
    events: Arc<Mutex<Vec<Event>>>,
    secure: Arc<InMemoryStorage>,
    state: Arc<InMemoryStorage>,
    /// A data store of its own, apart from the protocol state, once
    /// `restart_with_a_fresh_data_store` has given it one.
    data: Option<Arc<InMemoryStorage>>,
}

fn config(label: &str) -> ProtocolConfig {
    let mut config = create_test_config_for_user(label);
    config.encryption.enabled = true;
    config.encryption.auto_key_exchange = true;
    config.data.enabled = true;
    config
}

impl Device {
    fn new(label: &str) -> Self {
        let secure = crate::test_identity::seeded_storage(label);
        let state = Arc::new(InMemoryStorage::new());
        let (protocol, transport, events) = Self::boot(label, &secure, &state, None, None);
        Self {
            label: label.to_string(),
            protocol,
            transport,
            address: id(label),
            events,
            secure,
            state,
            data: None,
        }
    }

    fn boot(
        label: &str,
        secure: &Arc<InMemoryStorage>,
        state: &Arc<InMemoryStorage>,
        data: Option<&Arc<InMemoryStorage>>,
        import: Option<&[u8]>,
    ) -> (OfflineProtocol, MockTransport, Arc<Mutex<Vec<Event>>>) {
        let mut config = config(label);
        if let Some(data) = data {
            config.data.storage = Some(Arc::new(TestProtocolStateStorage {
                storage: data.clone(),
            }));
        }
        let mut protocol = OfflineProtocol::new(config).expect("protocol");
        if let Some(blob) = import {
            protocol
                .import_identity(blob, &WRAPPING_KEY)
                .expect("import");
        }
        protocol
            .initialize_mls(
                secure.clone(),
                Arc::new(TestProtocolStateStorage {
                    storage: state.clone(),
                }),
            )
            .expect("initialize_mls");
        let mock = MockTransport::new(TransportType::BLE);
        mock.start().expect("transport start");
        let transport = mock.clone();
        protocol
            .transport_manager_mut()
            .add_transport(TransportType::BLE, Box::new(mock));
        let events: Arc<Mutex<Vec<Event>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        protocol.on_event(move |event| sink.lock().unwrap().push(event));
        protocol.start().expect("start");
        (protocol, transport, events)
    }

    /// The same install relaunched: same identity, same MLS and protocol
    /// state, fresh process.
    fn restart(&mut self) {
        self.boot_again(None);
    }

    fn boot_again(&mut self, import: Option<&[u8]>) {
        let (protocol, transport, events) = Self::boot(
            &self.label,
            &self.secure,
            &self.state,
            self.data.as_ref(),
            import,
        );
        self.protocol = protocol;
        self.transport = transport;
        self.events = events;
    }

    /// The identity moved to a new phone (ADR 0044): both stores start
    /// empty, and the export is all that comes across.
    fn move_to_a_new_phone(&mut self) {
        let blob = self
            .protocol
            .export_identity(&WRAPPING_KEY)
            .expect("export");
        self.secure = Arc::new(InMemoryStorage::new());
        self.state = Arc::new(InMemoryStorage::new());
        self.boot_again(Some(&blob));
        assert_eq!(self.protocol.local_address(), Some(self.address.as_str()));
    }

    fn received(&self) -> Vec<String> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                Event::MessageReceived { content, .. } => Some(content),
                _ => None,
            })
            .collect()
    }

    fn send(&mut self, to: &str, content: &str) {
        self.protocol
            .send_message(to, content, None, None::<String>)
            .expect("send");
    }

    /// Relaunched with the protocol state kept and every document gone, as
    /// when an application moves its documents to a new store.
    fn restart_with_a_fresh_data_store(&mut self) {
        self.data = Some(Arc::new(InMemoryStorage::new()));
        self.restart();
    }

    /// A reinstall that keeps the MLS store, as the iOS Keychain does, and
    /// loses the protocol state in the app's container.
    fn reinstall(&mut self) {
        self.state = Arc::new(InMemoryStorage::new());
        self.restart();
    }

    fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    fn linked(&self) -> Vec<(String, String, String)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                Event::DeviceLinked {
                    space_id,
                    device_address,
                    linked_by,
                } => Some((space_id, device_address, linked_by)),
                _ => None,
            })
            .collect()
    }

    fn unlinked(&self) -> Vec<(String, String, String)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                Event::DeviceUnlinked {
                    space_id,
                    device_address,
                    unlinked_by,
                } => Some((space_id, device_address, unlinked_by)),
                _ => None,
            })
            .collect()
    }

    fn refusals(&self) -> Vec<(String, String)> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                Event::DeviceLinkRefused { peer_id, reason } => Some((peer_id, reason)),
                _ => None,
            })
            .collect()
    }

    fn saw_connection_request(&self) -> bool {
        self.events()
            .iter()
            .any(|event| matches!(event, Event::ConnectionRequestReceived { .. }))
    }

    fn stored_record(&self) -> bool {
        use crate::ProtocolStateStorage as _;
        TestProtocolStateStorage {
            storage: self.state.clone(),
        }
        .load(
            storage_keys::PERSONAL_SPACE,
            storage_keys::PERSONAL_SPACE_ID,
        )
        .expect("load")
        .is_some()
    }

    fn write(&mut self, space: &str, key: &str, value: &str) {
        self.protocol
            .data_map_set(space, "notes", "m", key, DataValue::text(value))
            .expect("set");
        self.protocol.data_flush(space, "notes").expect("flush");
    }

    fn read(&mut self, space: &str, key: &str) -> Option<DataValue> {
        self.protocol
            .data_map_get(space, "notes", "m", key)
            .expect("get")
    }
}

/// Devices in range of each other, all of them.
struct Room {
    devices: Vec<Device>,
    /// Devices whose radio is off: what they send is lost, and nothing
    /// reaches them.
    offline: Vec<usize>,
}

const PHONE: usize = 0;
const LAPTOP: usize = 1;
const STRANGER: usize = 2;

impl Room {
    fn new(labels: &[&str]) -> Self {
        let mut room = Self::strangers(labels);
        for a in 0..room.devices.len() {
            for b in (a + 1)..room.devices.len() {
                room.meet(a, b);
            }
        }
        room
    }

    /// Devices that have never discovered one another. Frames still reach
    /// their recipient, as a mesh or a relay would carry them, but no pair
    /// has exchanged anything until a test says so.
    fn strangers(labels: &[&str]) -> Self {
        Self {
            devices: labels.iter().map(|label| Device::new(label)).collect(),
            offline: Vec::new(),
        }
    }

    fn meet(&mut self, a: usize, b: usize) {
        let (address_a, address_b) = (
            self.devices[a].address.clone(),
            self.devices[b].address.clone(),
        );
        self.devices[a]
            .transport
            .add_connected_peer(address_b.clone(), -55);
        self.devices[b]
            .transport
            .add_connected_peer(address_a.clone(), -55);
        self.devices[a].protocol.on_neighbor_discovered(&address_b);
        self.devices[b].protocol.on_neighbor_discovered(&address_a);
    }

    fn index_of(&self, address: &str) -> Option<usize> {
        self.devices
            .iter()
            .position(|device| device.address == address)
    }

    /// `a` and `b` come back into range of each other after longer apart than
    /// the offer window, so rediscovery has each offer its versions again.
    fn reunite(&mut self, a: usize, b: usize) {
        for index in [a, b] {
            self.devices[index].protocol.last_data_sync_offer.clear();
        }
        self.meet(a, b);
    }

    fn step(&mut self) -> usize {
        self.step_watching(usize::MAX, &mut |_| {})
    }

    /// [`Self::step`], handing frames over one at a time and calling
    /// `between` on `watched` once each frame addressed to it has been
    /// received, so a test can act in the moment between two frames.
    fn step_watching(&mut self, watched: usize, between: &mut dyn FnMut(&mut Device)) -> usize {
        for device in &mut self.devices {
            while device.protocol.receive_message().is_some() {}
            device.protocol.last_reconciliation_at = None;
            device.protocol.process().expect("process");
        }
        let mut moved = 0;
        for from in 0..self.devices.len() {
            let mut handed: Vec<(String, Message)> = self.devices[from]
                .transport
                .sent_messages()
                .into_iter()
                .map(|m| (m.recipient.as_str().to_string(), m))
                .collect();
            handed.extend(self.devices[from].transport.peer_sends());
            self.devices[from].transport.clear_sent_messages();
            self.devices[from].transport.clear_peer_sends();
            if self.offline.contains(&from) {
                continue;
            }
            let sender = self.devices[from].address.clone();
            for (to, frame) in handed {
                let Some(to) = self.index_of(&to) else {
                    continue;
                };
                if self.offline.contains(&to) {
                    continue;
                }
                self.devices[to]
                    .transport
                    .queue_message_from(frame, sender.clone());
                moved += 1;
                if to == watched {
                    let device = &mut self.devices[to];
                    while device.protocol.receive_message().is_some() {}
                    between(device);
                }
            }
        }
        moved
    }

    fn run(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.step();
        }
    }

    /// `joiner` consumes a fresh code from `issuer`, and the room settles.
    fn link(&mut self, issuer: usize, joiner: usize) -> String {
        let code = self.devices[issuer]
            .protocol
            .create_device_link_code(None)
            .expect("issue a code");
        let named = self.devices[joiner]
            .protocol
            .link_device_with_code(&code)
            .expect("consume the code");
        assert_eq!(named, self.devices[issuer].address);
        self.run(30);
        code
    }
}

fn space_of(device: &Device) -> String {
    device
        .protocol
        .personal_space_id()
        .expect("a personal space")
}

fn roster(device: &mut Device) -> Vec<String> {
    device.protocol.list_linked_devices().expect("list")
}

fn sorted(mut addresses: Vec<String>) -> Vec<String> {
    addresses.sort();
    addresses
}

#[test]
fn a_linked_device_joins_the_personal_space_and_receives_its_documents() {
    let mut room = Room::new(&["phone", "laptop"]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);

    room.link(PHONE, LAPTOP);

    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "the laptop recognises the phone's space as its own"
    );
    let both = sorted(vec![phone.clone(), laptop.clone()]);
    assert_eq!(roster(&mut room.devices[PHONE]), both);
    assert_eq!(roster(&mut room.devices[LAPTOP]), both);

    assert_eq!(
        room.devices[PHONE].linked(),
        vec![(space.clone(), laptop.clone(), phone.clone())],
        "the issuer reports the device it admitted, once"
    );
    assert_eq!(
        room.devices[LAPTOP].linked(),
        vec![(space.clone(), laptop.clone(), phone.clone())],
        "the joiner reports itself linked by the issuer, once"
    );
    assert!(
        !room.devices[PHONE].saw_connection_request(),
        "a link request is not a contact request"
    );
    assert!(room.devices[PHONE].refusals().is_empty());

    // The point of the space: a document written on one device is on the
    // other.
    room.devices[PHONE].write(&space, "title", "from the phone");
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].read(&space, "title"),
        Some(DataValue::text("from the phone"))
    );
    room.devices[LAPTOP].write(&space, "body", "from the laptop");
    room.run(30);
    assert_eq!(
        room.devices[PHONE].read(&space, "body"),
        Some(DataValue::text("from the laptop"))
    );
}

#[test]
fn a_linked_device_can_link_another() {
    // Every device in the space is an admin of it, so the second device can
    // issue a code and the third joins through it.
    let mut room = Room::new(&["phone", "laptop", "tablet"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.link(LAPTOP, 2);

    let space = space_of(&room.devices[PHONE]);
    let all = sorted(
        room.devices
            .iter()
            .map(|device| device.address.clone())
            .collect(),
    );
    for index in 0..3 {
        assert_eq!(
            room.devices[index].protocol.personal_space_id().as_deref(),
            Some(space.as_str())
        );
        assert_eq!(roster(&mut room.devices[index]), all);
    }
    let tablet = room.devices[2].address.clone();
    assert!(
        room.devices[PHONE]
            .linked()
            .iter()
            .any(|(_, device, _)| *device == tablet),
        "a device that did not issue the code still hears of the new one"
    );
}

#[test]
fn an_expired_code_is_refused_by_the_issuer_and_admits_nobody() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let space = space_of(&room.devices[PHONE]);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("live by the laptop's clock");
    // The code runs out while the request is in flight.
    room.devices[PHONE]
        .protocol
        .expire_device_link_codes_for_testing();
    room.run(30);

    let laptop = room.devices[LAPTOP].address.clone();
    let phone = room.devices[PHONE].address.clone();
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "expired".to_string())]
    );
    assert_eq!(
        room.devices[LAPTOP].refusals(),
        vec![(phone, "refused_by_device".to_string())]
    );
    assert_eq!(
        roster(&mut room.devices[PHONE]),
        vec![room.devices[PHONE].address.clone()]
    );
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(room.devices[LAPTOP].linked().is_empty());
    assert!(!room.devices[LAPTOP]
        .protocol
        .list_groups()
        .expect("groups")
        .iter()
        .any(|group| *group == space));
}

#[test]
fn a_device_waiting_on_an_issuer_that_never_answers_can_take_a_space_of_its_own() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");

    // The request is handed to the issuer, which has not answered yet: for
    // all the laptop can tell, it never will.
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume the code");
    room.step();
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);

    // Asking for a code is refused while the attempt is pending: that would
    // abandon it as a side effect.
    let refused = room.devices[LAPTOP].protocol.create_device_link_code(None);
    assert!(
        matches!(refused, Err(Error::InvalidState(_))),
        "{refused:?}"
    );

    // Creating a space is the deliberate way out, and it abandons the attempt.
    let own = room.devices[LAPTOP]
        .protocol
        .create_personal_space()
        .expect("a space of its own");
    assert!(room.devices[LAPTOP]
        .protocol
        .create_device_link_code(None)
        .is_ok());

    // The issuer answers the abandoned attempt now: the laptop declines the
    // Welcome and keeps its own space.
    room.run(30);
    assert!(
        roster(&mut room.devices[PHONE]).contains(&laptop),
        "the issuer admitted the request before the laptop gave up on it"
    );
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(own.as_str())
    );
    assert_eq!(roster(&mut room.devices[LAPTOP]), vec![laptop.clone()]);
    assert!(!room.devices[LAPTOP]
        .linked()
        .iter()
        .any(|(_, _, by)| *by == phone));
}

#[test]
fn a_code_past_its_expiry_is_refused_before_anything_is_sent() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    parts[2] = "1000".to_string();
    let stale = parts.join(".");
    room.devices[LAPTOP].transport.clear_sent_messages();

    let refused = room.devices[LAPTOP].protocol.link_device_with_code(&stale);
    assert!(
        matches!(refused, Err(Error::InvalidState(_))),
        "{refused:?}"
    );
    assert!(
        room.devices[LAPTOP].transport.sent_messages().is_empty(),
        "a code the joiner can see is dead costs no frame"
    );
    assert!(!room.devices[LAPTOP].stored_record());
}

#[test]
fn a_replayed_code_admits_nobody_else() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    room.run(10);
    let code = room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let before = roster(&mut room.devices[PHONE]);
    assert_eq!(before.len(), 2);

    // Someone who photographed the code tries it after it was spent.
    room.devices[STRANGER]
        .protocol
        .link_device_with_code(&code)
        .expect("the stranger cannot know it was spent");
    room.run(30);

    let stranger = room.devices[STRANGER].address.clone();
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(stranger, "already_used".to_string())]
    );
    assert_eq!(roster(&mut room.devices[PHONE]), before);
    assert_eq!(roster(&mut room.devices[LAPTOP]), before);
    assert_eq!(room.devices[STRANGER].protocol.personal_space_id(), None);
    assert_eq!(
        room.devices[STRANGER].refusals(),
        vec![(
            room.devices[PHONE].address.clone(),
            "refused_by_device".to_string()
        )]
    );
    assert!(!room.devices[STRANGER]
        .protocol
        .list_groups()
        .expect("groups")
        .iter()
        .any(|group| *group == space));

    // The device that spent it cannot spend it again either.
    let again = room.devices[LAPTOP].protocol.link_device_with_code(&code);
    assert!(matches!(again, Err(Error::InvalidState(_))), "{again:?}");
}

#[test]
fn a_wrong_secret_is_refused_and_admits_nobody() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let space = space_of(&room.devices[PHONE]);

    // The issuer's address and expiry are visible to anyone who sees the
    // code. Only the secret is guessed.
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    parts[3] = URL_SAFE_NO_PAD.encode([0x5au8; 16]);
    let guessed = parts.join(".");
    room.devices[STRANGER]
        .protocol
        .link_device_with_code(&guessed)
        .expect("well formed");
    room.run(30);

    let stranger = room.devices[STRANGER].address.clone();
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(stranger, "wrong_secret".to_string())]
    );
    assert_eq!(
        roster(&mut room.devices[PHONE]),
        vec![room.devices[PHONE].address.clone()]
    );
    assert_eq!(room.devices[STRANGER].protocol.personal_space_id(), None);
    assert!(!room.devices[STRANGER]
        .protocol
        .list_groups()
        .expect("groups")
        .iter()
        .any(|group| *group == space));

    // A wrong guess does not spend the real code: its holder still links.
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("the real code");
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
}

#[test]
fn an_unlinked_device_is_told_and_forgets_the_space() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[PHONE].write(&space, "title", "before");
    room.run(30);
    assert!(room.devices[LAPTOP].stored_record());

    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);

    assert_eq!(
        room.devices[PHONE].unlinked(),
        vec![(space.clone(), laptop.clone(), phone.clone())]
    );
    assert_eq!(
        room.devices[LAPTOP].unlinked(),
        vec![(space.clone(), laptop.clone(), phone.clone())],
        "the removed device hears that it was removed, once"
    );
    assert_eq!(roster(&mut room.devices[PHONE]), vec![phone.clone()]);
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(roster(&mut room.devices[LAPTOP]).is_empty());
    assert!(
        !room.devices[LAPTOP].stored_record(),
        "the removed device's record does not linger"
    );

    // Edits after the removal stay with the devices still linked.
    room.devices[PHONE].write(&space, "title", "after");
    room.run(30);
    assert_ne!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );

    // And the removed device can be linked again with a fresh code.
    room.link(PHONE, LAPTOP);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    assert_eq!(
        roster(&mut room.devices[LAPTOP]),
        sorted(vec![phone, laptop])
    );
}

#[test]
fn an_unlinked_device_that_missed_the_notice_is_told_when_seen_again() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let laptop = room.devices[LAPTOP].address.clone();

    // The laptop is away when it is removed, and every frame about it is
    // lost.
    room.offline.push(LAPTOP);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(10);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "the laptop has not heard yet"
    );

    // It comes back into range.
    room.offline.clear();
    room.meet(PHONE, LAPTOP);
    room.run(30);
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(!room.devices[LAPTOP].stored_record());
    assert_eq!(room.devices[LAPTOP].unlinked().len(), 1);
}

#[test]
fn a_device_linked_again_ignores_a_stale_notice_of_its_old_removal() {
    // The laptop applies the tablet's removal, then misses its re-link. When
    // it next sees the tablet it tells it again that it was removed; the
    // tablet, back in the space at a later epoch, must not believe it.
    let mut room = Room::new(&["phone", "laptop", "tablet"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.link(PHONE, 2);
    let space = space_of(&room.devices[PHONE]);
    let tablet = room.devices[2].address.clone();

    room.devices[PHONE]
        .protocol
        .unlink_device(&tablet)
        .expect("unlink");
    room.run(30);
    assert_eq!(room.devices[2].protocol.personal_space_id(), None);

    room.offline.push(LAPTOP);
    room.link(PHONE, 2);
    assert_eq!(
        room.devices[2].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );

    room.offline.clear();
    room.meet(LAPTOP, 2);
    room.run(30);
    assert_eq!(
        room.devices[2].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "a stale removal notice evicted a device linked again since"
    );
    assert!(
        roster(&mut room.devices[2]).contains(&tablet),
        "the tablet still holds the space's group"
    );
    assert_eq!(
        room.devices[2].unlinked().len(),
        1,
        "the tablet heard of its one real removal only"
    );
}

#[test]
fn a_removed_device_that_kept_committing_still_hears_its_removal() {
    // The laptop is away when it is removed and keeps working on its stale
    // view of the space: two commits of its own take its epoch past the
    // removal's. That is not a re-link, and the notice must still land.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let laptop = room.devices[LAPTOP].address.clone();

    room.offline.push(LAPTOP);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(10);
    {
        let gid = offline_protocol_mls::GroupId::new(&space).unwrap();
        let mls = room.devices[LAPTOP]
            .protocol
            .mls_manager_for_testing()
            .read()
            .unwrap();
        mls.update_keys(&gid).expect("first stale commit");
        mls.update_keys(&gid).expect("second stale commit");
    }
    room.run(10);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "the laptop has not heard yet"
    );

    room.offline.clear();
    room.meet(PHONE, LAPTOP);
    room.run(30);
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(!room.devices[LAPTOP].stored_record());
}

#[test]
fn a_device_linked_again_ignores_a_stale_remove_commit_naming_it() {
    // The remove commit of an earlier membership reaching a device linked
    // again since, as a relay fanning out to an old roster could deliver it.
    // It can never apply, and must not tear the new membership down.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let laptop = room.devices[LAPTOP].address.clone();
    let phone = room.devices[PHONE].address.clone();
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);
    let removed_at = room.devices[PHONE]
        .protocol
        .group_epoch(&space)
        .expect("epoch");
    room.link(PHONE, LAPTOP);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );

    let stale = crate::group_mesh::GroupMlsCommitPayload {
        group_id: space.clone(),
        commit_type: crate::group_mesh::GroupCommitType::Remove,
        ciphertext: crate::protocol::base64_encode(b"not a commit for this epoch"),
        epoch: removed_at,
        affected_member: Some(laptop.clone()),
        role: None,
        affected_member_rich: None,
        affected_member_data: None,
    };
    let data = serde_json::to_string(&stale).unwrap();
    room.devices[LAPTOP]
        .protocol
        .handle_group_mls_commit("stale-remove", &phone, &data);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "a stale remove commit evicted a device linked again since"
    );
}

#[test]
fn a_device_can_unlink_itself() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();

    room.devices[LAPTOP]
        .protocol
        .unlink_device(&laptop)
        .expect("leave");
    room.run(30);

    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(!room.devices[LAPTOP].stored_record());
    assert_eq!(
        room.devices[LAPTOP].unlinked(),
        vec![(space.clone(), laptop.clone(), laptop.clone())]
    );
    assert_eq!(roster(&mut room.devices[PHONE]), vec![phone]);
}

#[test]
fn the_personal_space_survives_a_restart() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let both = roster(&mut room.devices[PHONE]);

    room.devices[PHONE].restart();
    room.devices[LAPTOP].restart();
    room.meet(PHONE, LAPTOP);

    for index in [PHONE, LAPTOP] {
        assert_eq!(
            room.devices[index].protocol.personal_space_id().as_deref(),
            Some(space.as_str()),
            "{} lost its personal space across a restart",
            room.devices[index].label
        );
        assert_eq!(roster(&mut room.devices[index]), both);
    }
    // Still a working space after the relaunch.
    room.run(10);
    room.devices[LAPTOP].write(&space, "after", "restart");
    room.run(30);
    assert_eq!(
        room.devices[PHONE].read(&space, "after"),
        Some(DataValue::text("restart"))
    );
    // And a device that has one cannot take a code for another.
    let mut other = Device::new("other");
    let code = other.protocol.create_device_link_code(None).expect("code");
    let refused = room.devices[LAPTOP].protocol.link_device_with_code(&code);
    assert!(
        matches!(refused, Err(Error::InvalidState(_))),
        "{refused:?}"
    );
}

#[test]
fn a_reinstall_that_keeps_the_mls_store_keeps_the_personal_space() {
    // The record lives in the protocol state, which the reinstall lost; the
    // membership lives in MLS, which it kept. Without the group's marker
    // the device would be a working member of a space it no longer calls
    // its own, and a code from another device would be refused.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let both = roster(&mut room.devices[PHONE]);

    room.devices[LAPTOP].reinstall();
    room.meet(PHONE, LAPTOP);

    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    assert!(room.devices[LAPTOP].stored_record());
    assert_eq!(roster(&mut room.devices[LAPTOP]), both);
    room.run(10);
    room.devices[PHONE].write(&space, "after", "reinstall");
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].read(&space, "after"),
        Some(DataValue::text("reinstall"))
    );
}

#[test]
fn a_space_that_ended_is_not_recovered_after_a_reinstall() {
    // Leaving deletes the record, so the next start finds none. The group
    // is gone too, and nothing marked is left to recover.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[LAPTOP]
        .protocol
        .unlink_device(&laptop)
        .expect("leave");
    room.run(30);

    room.devices[LAPTOP].reinstall();
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(!room.devices[LAPTOP].stored_record());
    // So it may take a space of its own, and is not held to the old one.
    let own = room.devices[LAPTOP]
        .protocol
        .create_personal_space()
        .expect("create");
    assert_ne!(Some(own), room.devices[PHONE].protocol.personal_space_id());
}

/// Whether `device`'s own MLS metadata for `group` marks it as its
/// personal space.
fn marked(device: &Device, group: &str) -> bool {
    let gid = offline_protocol_mls::GroupId::new(group).expect("gid");
    device
        .protocol
        .mls_manager_for_testing()
        .read()
        .unwrap()
        .get_group_metadata(&gid)
        .expect("metadata")
        .is_some_and(|metadata| {
            metadata
                .custom
                .contains_key("offline-protocol.personal-space")
        })
}

#[test]
fn the_mark_on_a_space_goes_when_the_device_leaves_or_is_removed() {
    // Leaving deletes the MLS group, not its metadata, so the mark has to
    // go on its own; otherwise it outlives the membership it describes.
    let mut room = Room::new(&["phone", "laptop", "tablet"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.link(PHONE, 2);
    let space = space_of(&room.devices[PHONE]);
    for index in [PHONE, LAPTOP, 2] {
        assert!(marked(&room.devices[index], &space), "{index}");
    }

    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[LAPTOP]
        .protocol
        .unlink_device(&laptop)
        .expect("leave");
    let tablet = room.devices[2].address.clone();
    room.devices[PHONE]
        .protocol
        .unlink_device(&tablet)
        .expect("remove");
    room.run(30);

    assert_eq!(room.devices[2].protocol.personal_space_id(), None);
    assert!(!marked(&room.devices[LAPTOP], &space));
    assert!(!marked(&room.devices[2], &space));
    assert!(marked(&room.devices[PHONE], &space));
}

#[test]
fn an_ordinary_invite_into_a_marked_group_id_arrives_unmarked() {
    // Metadata left marked under a group id, by an earlier membership, must
    // not make an ordinary invite under that id the personal space at a
    // later recovery.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let group = room.devices[PHONE]
        .protocol
        .create_group("ordinary")
        .expect("group")
        .group_id
        .as_str()
        .to_string();
    {
        let gid = offline_protocol_mls::GroupId::new(&group).expect("gid");
        room.devices[LAPTOP]
            .protocol
            .mls_manager_for_testing()
            .read()
            .unwrap()
            .set_group_custom_metadata(&gid, "offline-protocol.personal-space", "1")
            .expect("plant");
    }
    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[PHONE]
        .protocol
        .invite_to_group(&group, &laptop)
        .expect("invite");
    room.run(30);
    assert!(room.devices[LAPTOP]
        .protocol
        .list_groups()
        .expect("groups")
        .contains(&group));
    assert!(!marked(&room.devices[LAPTOP], &group));

    room.devices[LAPTOP].reinstall();
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
}

#[test]
fn a_record_naming_a_group_mls_no_longer_holds_is_dropped_at_start() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[LAPTOP]);
    {
        let gid = offline_protocol_mls::GroupId::new(&space).unwrap();
        let mls = room.devices[LAPTOP]
            .protocol
            .mls_manager_for_testing()
            .read()
            .unwrap();
        mls.leave_group(&gid)
            .expect("drop the group under the record");
    }
    room.devices[LAPTOP].restart();
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
    assert!(!room.devices[LAPTOP].stored_record());
}

#[test]
fn the_personal_space_takes_no_ordinary_invite() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let space = room.devices[PHONE]
        .protocol
        .create_personal_space()
        .expect("create");
    assert_eq!(
        room.devices[PHONE]
            .protocol
            .create_personal_space()
            .unwrap(),
        space,
        "creating it again returns the one there is"
    );
    let laptop = room.devices[LAPTOP].address.clone();
    let refused = room.devices[PHONE]
        .protocol
        .invite_to_group(&space, &laptop);
    assert!(
        matches!(refused, Err(Error::PermissionDenied(_))),
        "{refused:?}"
    );
}

#[test]
fn no_device_in_the_personal_space_can_be_demoted() {
    // Every device is an admin. A demotion would let one device (a stolen
    // one) leave itself the only admin, so that the user's other devices
    // could no longer unlink it.
    use crate::group_mesh::GroupRoleChangePayload;
    use offline_protocol_mls::GroupRole;

    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();

    let refused = room.devices[LAPTOP]
        .protocol
        .set_member_role(&space, &phone, GroupRole::Member);
    assert!(
        matches!(refused, Err(Error::PermissionDenied(_))),
        "{refused:?}"
    );

    // A build that sends the change anyway is not honoured.
    let payload = GroupRoleChangePayload {
        group_id: space.clone(),
        target_user_id: phone.clone(),
        new_role: GroupRole::Member,
        changed_by: laptop.clone(),
    };
    room.devices[PHONE].protocol.handle_group_role_change(
        "forged-demotion",
        &laptop,
        &serde_json::to_string(&payload).expect("encode"),
    );
    assert!(room.devices[PHONE]
        .protocol
        .check_is_admin(&space, &phone)
        .expect("role"));

    // Still able to unlink the other device.
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);
    assert_eq!(roster(&mut room.devices[PHONE]), vec![phone]);
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);
}

#[test]
fn a_device_that_is_not_an_admin_issues_no_code() {
    use offline_protocol_mls::GroupRole;

    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[LAPTOP]);
    let laptop = room.devices[LAPTOP].address.clone();
    // No path demotes a device in the space any more, so only a write to
    // its storage can; the check stays as the backstop for that.
    {
        let guard = room.devices[LAPTOP].protocol.read_mls_guard().expect("mls");
        let gid = offline_protocol_mls::GroupId::new(&space).expect("gid");
        guard
            .set_member_role(&gid, &laptop, GroupRole::Member)
            .expect("demote in storage");
    }

    let refused = room.devices[LAPTOP].protocol.create_device_link_code(None);
    assert!(
        matches!(refused, Err(Error::PermissionDenied(_))),
        "{refused:?}"
    );
}

#[test]
fn a_device_cannot_consume_its_own_code() {
    let mut phone = Device::new("phone");
    let code = phone.protocol.create_device_link_code(None).expect("code");
    let refused = phone.protocol.link_device_with_code(&code);
    assert!(
        matches!(refused, Err(Error::InvalidArgument(_))),
        "{refused:?}"
    );
}

#[test]
fn a_code_lifetime_outside_the_bounds_is_refused() {
    let mut phone = Device::new("phone");
    for ttl in [0, 29, 3_601] {
        let refused = phone.protocol.create_device_link_code(Some(ttl));
        assert!(matches!(refused, Err(Error::InvalidArgument(_))), "{ttl}");
    }
    assert!(phone.protocol.create_device_link_code(Some(30)).is_ok());
    assert!(phone.protocol.create_device_link_code(Some(3_600)).is_ok());
}

#[test]
fn a_device_that_comes_back_asks_its_other_devices_at_start() {
    // The start-up sweep: a relaunched device offers the personal space's
    // documents to the others without waiting for anyone to edit or for a
    // rediscovery, and the answer brings back what it missed.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);

    // The phone writes while the laptop is away.
    room.offline.push(LAPTOP);
    room.devices[PHONE].write(&space, "title", "while you were away");
    room.run(10);
    room.offline.clear();
    assert_eq!(room.devices[LAPTOP].read(&space, "title"), None);

    room.devices[LAPTOP].restart();
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].read(&space, "title"),
        Some(DataValue::text("while you were away"))
    );
}

#[test]
fn a_device_links_at_first_contact_and_receives_the_documents() {
    // The usual real case: the issuer has never heard from the joiner when
    // the request arrives, so there is no 1:1 session and no exchanged key
    // package between them.
    let mut room = Room::strangers(&["phone", "laptop"]);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    room.devices[PHONE].write(&space, "title", "first contact");
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].read(&space, "title"),
        Some(DataValue::text("first contact"))
    );
    room.devices[LAPTOP].write(&space, "body", "back");
    room.run(30);
    assert_eq!(
        room.devices[PHONE].read(&space, "body"),
        Some(DataValue::text("back"))
    );
}

#[test]
fn a_third_device_that_never_met_the_first_receives_its_documents() {
    // The tablet is linked by the laptop and has never exchanged anything
    // with the phone, which hears of it only through the add commit.
    let mut room = Room::strangers(&["phone", "laptop", "tablet"]);
    room.link(PHONE, LAPTOP);
    room.link(LAPTOP, 2);
    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[2].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    room.devices[PHONE].write(&space, "title", "from the phone");
    room.run(30);
    assert_eq!(
        room.devices[2].read(&space, "title"),
        Some(DataValue::text("from the phone"))
    );
    room.devices[2].write(&space, "body", "from the tablet");
    room.run(30);
    assert_eq!(
        room.devices[PHONE].read(&space, "body"),
        Some(DataValue::text("from the tablet"))
    );
}

#[test]
fn a_late_refusal_of_one_attempt_leaves_a_newer_one_waiting() {
    // The user scans a wrong code and then the right one from the same
    // device before the first is answered. The refusal of the first names
    // that request, so it does not clear the second, which then links.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    parts[3] = URL_SAFE_NO_PAD.encode([0x5au8; 16]);
    let wrong = parts.join(".");

    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&wrong)
        .expect("well formed");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("the right code");
    room.run(30);

    let laptop = room.devices[LAPTOP].address.clone();
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "wrong_secret".to_string())]
    );
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str()),
        "the refusal of the wrong code cleared the right one"
    );
    assert!(room.devices[LAPTOP].refusals().is_empty());
    assert!(
        !room.devices[LAPTOP]
            .events()
            .iter()
            .any(|event| matches!(event, Event::ConnectionRejected { .. })),
        "a link refusal is not a contact rejection"
    );
}

/// What a joining device is waiting on, as its record holds it.
fn pending_attempt(device: &Device) -> crate::protocol::device_link::PendingLinkAttempt {
    device
        .protocol
        .device_link
        .record
        .pending_links
        .first()
        .cloned()
        .expect("a pending attempt")
}

/// `inviter` adds `invitee` to `space` with a Welcome naming `link_id`, as
/// the issuer's admission does, with a key package minted for the purpose.
fn welcome_naming(room: &mut Room, inviter: usize, invitee: usize, space: &str, link_id: &str) {
    let key_package = room.devices[invitee]
        .protocol
        .mls_manager_for_testing()
        .read()
        .unwrap()
        .generate_publication_key_package()
        .expect("key package")
        .key_package_data;
    let address = room.devices[invitee].address.clone();
    room.devices[inviter]
        .protocol
        .invite_to_group_with(
            space,
            &address,
            crate::group_mesh::GroupInvite {
                key_package: Some(key_package),
                role: offline_protocol_mls::GroupRole::Admin,
                device_link: Some(link_id.to_string()),
            },
        )
        .expect("invite");
    room.run(30);
}

/// `device` joined nothing and calls nothing its personal space.
fn assert_declined(device: &mut Device, space: &str) {
    assert_eq!(device.protocol.personal_space_id(), None);
    assert!(device.linked().is_empty());
    assert!(!device
        .protocol
        .list_groups()
        .expect("groups")
        .iter()
        .any(|group| group == space));
}

#[test]
fn a_link_welcome_that_fails_to_join_leaves_the_attempt_waiting() {
    // The join is noted before it is made. When it then fails, the note
    // must go, or the attempt claims a join that never happened: scanning
    // the code again would send nothing, and the next start would find no
    // group to finish it with.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let phone = room.devices[PHONE].address.clone();
    room.offline.push(PHONE);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    room.run(5);
    room.offline.clear();
    let attempt = pending_attempt(&room.devices[LAPTOP]);

    let broken = serde_json::json!({
        "group_id": "group:00000000-0000-4000-8000-000000000000",
        "group_name": null,
        "welcome_data": "not base64 at all!",
        "member_list": [],
        "device_link": attempt.link_id,
    });
    room.devices[LAPTOP].protocol.handle_group_mls_welcome(
        "broken-link-welcome",
        &phone,
        &broken.to_string(),
    );
    assert_eq!(pending_attempt(&room.devices[LAPTOP]).joining, None);

    // So the code scanned again asks again, and links.
    room.devices[LAPTOP]
        .protocol
        .end_device_link_windows_for_testing();
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume again");
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id(),
        room.devices[PHONE].protocol.personal_space_id()
    );
}

#[test]
fn a_welcome_naming_the_attempt_from_another_device_is_declined() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    // The issuer never hears the request.
    room.offline.push(PHONE);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    room.run(10);
    room.offline.clear();
    let attempt = pending_attempt(&room.devices[LAPTOP]);

    // Somebody else's space, the right link id.
    let theirs = room.devices[STRANGER]
        .protocol
        .create_personal_space()
        .expect("space");
    welcome_naming(&mut room, STRANGER, LAPTOP, &theirs, &attempt.link_id);
    assert_declined(&mut room.devices[LAPTOP], &theirs);
}

#[test]
fn a_welcome_naming_another_attempt_is_declined() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let space = space_of(&room.devices[PHONE]);
    room.offline.push(PHONE);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    room.run(10);
    room.offline.clear();

    // The issuer, the wrong link id.
    welcome_naming(&mut room, PHONE, LAPTOP, &space, &"0".repeat(32));
    assert_declined(&mut room.devices[LAPTOP], &space);
}

#[test]
fn a_welcome_past_the_attempt_deadline_is_declined() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let space = space_of(&room.devices[PHONE]);
    room.offline.push(PHONE);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    room.run(10);
    room.offline.clear();
    let attempt = pending_attempt(&room.devices[LAPTOP]);
    for attempt in &mut room.devices[LAPTOP]
        .protocol
        .device_link
        .record
        .pending_links
    {
        attempt.until_ms = 1;
    }

    // The issuer, the right link id, too late.
    welcome_naming(&mut room, PHONE, LAPTOP, &space, &attempt.link_id);
    assert_declined(&mut room.devices[LAPTOP], &space);
}

#[test]
fn a_joiner_that_restarts_before_its_welcome_still_joins() {
    // The attempt is recorded before the request leaves, so a joiner that
    // relaunches while the Welcome is on its way still recognises it.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    // The request is handed to the issuer, which has not answered yet.
    room.step();

    room.devices[LAPTOP].restart();
    room.meet(PHONE, LAPTOP);
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
}

/// Whether `device` still holds the key package `package_id` names.
fn holds_key_package(device: &Device, package_id: &str) -> bool {
    device
        .protocol
        .mls_manager_for_testing()
        .read()
        .unwrap()
        .key_package_by_id(package_id)
        .expect("read")
        .is_some()
}

#[test]
fn a_link_attempt_that_ends_without_a_join_leaves_no_key_package() {
    // The package minted for an attempt is reserved, so nothing else would
    // ever delete it: a refused, replaced or abandoned attempt must.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    parts[3] = URL_SAFE_NO_PAD.encode([0x5au8; 16]);
    let wrong = parts.join(".");

    // Refused.
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&wrong)
        .expect("well formed");
    let refused = pending_attempt(&room.devices[LAPTOP]).package_id;
    assert!(holds_key_package(&room.devices[LAPTOP], &refused));
    room.run(30);
    assert_eq!(room.devices[LAPTOP].refusals().len(), 1);
    assert!(!holds_key_package(&room.devices[LAPTOP], &refused));

    // Replaced by a newer code from the same device, and that one abandoned.
    room.offline.push(PHONE);
    parts[3] = URL_SAFE_NO_PAD.encode([0x6bu8; 16]);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&parts.join("."))
        .expect("well formed");
    let replaced = pending_attempt(&room.devices[LAPTOP]).package_id;
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("the right code");
    let abandoned = pending_attempt(&room.devices[LAPTOP]).package_id;
    assert!(!holds_key_package(&room.devices[LAPTOP], &replaced));
    assert!(holds_key_package(&room.devices[LAPTOP], &abandoned));
    room.devices[LAPTOP]
        .protocol
        .create_personal_space()
        .expect("a space of its own");
    assert!(!holds_key_package(&room.devices[LAPTOP], &abandoned));
}

#[test]
fn a_code_consumed_twice_links_once_and_refuses_nothing() {
    // A QR scanner that fires twice hands the same code over twice.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    for _ in 0..2 {
        room.devices[LAPTOP]
            .protocol
            .link_device_with_code(&code)
            .expect("consume");
    }
    room.run(30);
    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    assert_eq!(room.devices[PHONE].linked().len(), 1);
    assert_eq!(room.devices[LAPTOP].linked().len(), 1);
    assert!(room.devices[PHONE].refusals().is_empty());
    assert!(room.devices[LAPTOP].refusals().is_empty());
}

#[test]
fn a_code_consumed_again_after_its_request_was_lost_sends_it_again() {
    // The first request never reaches the issuer. The user, seeing nothing
    // happen, scans the same code again, and that must ask again rather
    // than wait on a request nobody holds.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    room.offline.push(LAPTOP);
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    room.run(5);
    room.offline.clear();
    assert!(room.devices[PHONE].linked().is_empty());
    assert_eq!(room.devices[LAPTOP].protocol.personal_space_id(), None);

    room.devices[LAPTOP]
        .protocol
        .end_device_link_windows_for_testing();
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume again");
    room.run(30);

    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    assert_eq!(room.devices[LAPTOP].linked().len(), 1);
    assert!(room.devices[PHONE].refusals().is_empty());
    assert!(room.devices[LAPTOP].refusals().is_empty());
}

#[test]
fn the_issuer_does_not_refuse_the_device_it_admitted_asking_again() {
    // A second request with the same proof reaches the issuer after the
    // first admitted the device, as one from a joiner that lost track of
    // its first would. The code is spent by that same device, so it is not
    // a replay: the issuer stays quiet and the Welcome still lands.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    // Forget the attempt without reclaiming its package, so the second call
    // sends a second request rather than recognising the first.
    room.devices[LAPTOP]
        .protocol
        .device_link
        .record
        .pending_links
        .clear();
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume again");
    room.run(30);
    assert!(room.devices[PHONE].refusals().is_empty());
    assert!(room.devices[LAPTOP].refusals().is_empty());
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
}

#[test]
fn a_second_code_refused_within_the_window_is_still_answered() {
    // Two wrong codes from the same device within five seconds. The event is
    // reported once, but each request is answered, or the second attempt
    // would wait on nothing until its deadline.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    for byte in [0x5au8, 0x6bu8] {
        parts[3] = URL_SAFE_NO_PAD.encode([byte; 16]);
        room.devices[LAPTOP]
            .protocol
            .link_device_with_code(&parts.join("."))
            .expect("well formed");
        room.run(10);
    }
    room.run(20);

    assert_eq!(room.devices[PHONE].refusals().len(), 1);
    assert_eq!(room.devices[LAPTOP].refusals().len(), 2);
    assert!(
        room.devices[LAPTOP]
            .protocol
            .device_link
            .record
            .pending_links
            .is_empty(),
        "the second attempt was left waiting"
    );
}

#[test]
fn a_device_refused_after_spending_a_code_is_refused_again() {
    // The code is spent by the laptop's first request, which is then refused
    // (here for carrying no key package). The laptop asking again with the
    // same code is answered, not left waiting: nothing was admitted, so no
    // Welcome is on its way for an answer to contradict.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let laptop = room.devices[LAPTOP].address.clone();
    let request = crate::protocol::device_link::DeviceLinkRequest {
        proof: OfflineProtocol::device_link_proof_for_testing(&code, &laptop),
        data_versions: Vec::new(),
    };
    room.devices[PHONE]
        .protocol
        .handle_device_link_request(&laptop, &request, None, 0, true);
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "invalid_request".to_string())]
    );
    room.devices[PHONE]
        .protocol
        .end_device_link_windows_for_testing();

    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&code)
        .expect("consume");
    room.run(30);
    assert_eq!(
        room.devices[PHONE].refusals().last(),
        Some(&(laptop, "already_used".to_string()))
    );
    assert_eq!(room.devices[LAPTOP].refusals().len(), 1);
    assert!(room.devices[LAPTOP]
        .protocol
        .device_link
        .record
        .pending_links
        .is_empty());
}

#[test]
fn a_refused_code_is_not_sent_again() {
    // Every refusal is final for its code, so asking again would only draw
    // the same answer, or none if the issuer answered it moments ago.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    parts[3] = URL_SAFE_NO_PAD.encode([0x5au8; 16]);
    let wrong = parts.join(".");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&wrong)
        .expect("well formed");
    room.run(30);
    assert_eq!(room.devices[LAPTOP].refusals().len(), 1);

    room.devices[LAPTOP].transport.clear_sent_messages();
    let again = room.devices[LAPTOP].protocol.link_device_with_code(&wrong);
    assert!(matches!(again, Err(Error::InvalidState(_))), "{again:?}");
    assert!(room.devices[LAPTOP].transport.sent_messages().is_empty());
    assert!(room.devices[LAPTOP]
        .protocol
        .device_link
        .record
        .pending_links
        .is_empty());
}

#[test]
fn an_unlinked_device_is_told_again_a_bounded_number_of_times() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let laptop = room.devices[LAPTOP].address.clone();
    room.offline.push(LAPTOP);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(10);

    let renotices = |device: &Device| {
        device
            .protocol
            .device_link
            .record
            .unlinked
            .iter()
            .find(|entry| entry.address == laptop)
            .map(|entry| entry.renotices)
    };
    assert_eq!(renotices(&room.devices[PHONE]), Some(0));
    // Seen again, over and over, with every window run out in between.
    for told in 1..=3 {
        room.devices[PHONE]
            .protocol
            .end_device_link_windows_for_testing();
        room.devices[PHONE]
            .protocol
            .renotify_unlinked_device(&laptop);
        assert_eq!(renotices(&room.devices[PHONE]), Some(told));
    }
    room.devices[PHONE]
        .protocol
        .end_device_link_windows_for_testing();
    room.devices[PHONE]
        .protocol
        .renotify_unlinked_device(&laptop);
    assert_eq!(
        renotices(&room.devices[PHONE]),
        None,
        "told three times, the entry retires"
    );
}

#[test]
fn an_unlinked_device_is_not_told_again_past_the_horizon() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let laptop = room.devices[LAPTOP].address.clone();
    room.offline.push(LAPTOP);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(10);
    for entry in &mut room.devices[PHONE].protocol.device_link.record.unlinked {
        entry.removed_at_ms = 1;
    }
    room.devices[PHONE]
        .protocol
        .renotify_unlinked_device(&laptop);
    assert!(room.devices[PHONE]
        .protocol
        .device_link
        .record
        .unlinked
        .is_empty());
}

/// The phone and the laptop share the space's documents both ways, so the
/// laptop holds a working member and not one that can decrypt nothing.
fn assert_documents_flow(room: &mut Room, key: &str) {
    let space = space_of(&room.devices[PHONE]);
    room.devices[PHONE].write(&space, key, "from the phone");
    room.run(30);
    assert_eq!(
        room.devices[LAPTOP].read(&space, key),
        Some(DataValue::text("from the phone"))
    );
}

#[test]
fn a_second_code_scanned_before_the_first_is_answered_links_without_a_dead_member() {
    // Both requests go out before either is answered, as when the first was
    // queued while the devices were apart. The first is admitted with a key
    // package the laptop deleted when the second replaced it, so it leaves a
    // member nobody can use; the second, a newer code, replaces that member.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let first = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("first code");
    let second = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("second code");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&first)
        .expect("first");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&second)
        .expect("second");
    room.run(40);

    let laptop = room.devices[LAPTOP].address.clone();
    let both = sorted(vec![room.devices[PHONE].address.clone(), laptop]);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
    assert_eq!(roster(&mut room.devices[PHONE]), both);
    assert!(room.devices[PHONE].refusals().is_empty());
    assert!(room.devices[LAPTOP].refusals().is_empty());
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_device_whose_welcome_was_lost_links_again_with_a_new_code() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let first = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("first code");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&first)
        .expect("first");
    // The request reaches the phone; the Welcome it answers with is lost.
    room.step();
    room.offline.push(PHONE);
    room.step();
    room.offline.clear();
    let laptop = room.devices[LAPTOP].address.clone();
    assert!(roster(&mut room.devices[PHONE]).contains(&laptop));
    assert!(room.devices[LAPTOP].protocol.personal_space_id().is_none());

    // Scanning the same code again is a no-op while the attempt is open,
    // so the user issues another.
    room.link(PHONE, LAPTOP);

    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 2);
    assert!(room.devices[LAPTOP].refusals().is_empty());
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_device_whose_admission_failed_after_the_add_links_again_with_a_new_code() {
    // The phone adds the laptop in MLS, then fails to send the Welcome, and
    // refuses the request as `invite_failed`. The laptop is on the phone's
    // roster as a member nobody can use, and the laptop deleted the key
    // package it was built on when it heard the refusal. A newer code must
    // replace that member, after a restart of the phone as well: the
    // admission was recorded before the invite, and durably.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[PHONE]
        .protocol
        .group_mesh
        .fail_next_welcome_for_testing = true;
    room.link(PHONE, LAPTOP);
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "invite_failed".to_string())]
    );
    assert_eq!(
        room.devices[LAPTOP].refusals(),
        vec![(phone, "refused_by_device".to_string())]
    );
    assert!(roster(&mut room.devices[PHONE]).contains(&laptop));
    assert!(room.devices[LAPTOP].protocol.personal_space_id().is_none());

    room.devices[PHONE].restart();
    room.meet(PHONE, LAPTOP);
    room.run(10);
    room.link(PHONE, LAPTOP);

    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 2);
    assert!(room.devices[PHONE].refusals().is_empty());
    assert_documents_flow(&mut room, "after");
}

#[test]
fn an_admission_this_device_never_made_cannot_replace_a_member_another_device_admitted() {
    // The phone recorded the tablet as admitted and never added it, as a
    // crash between the record and the add leaves it. The laptop then links
    // the tablet. A request from the tablet to the phone, queued before that
    // and on a code still live, arrives afterwards and is later than the
    // phone's entry. The phone did not admit the member it would replace,
    // so it refuses rather than evicting a device that works.
    const TABLET: usize = 2;
    let mut room = Room::new(&["phone", "laptop", "tablet"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let phone = room.devices[PHONE].address.clone();
    let tablet = room.devices[TABLET].address.clone();
    room.devices[PHONE]
        .protocol
        .device_link
        .record
        .admitted
        .push(crate::protocol::device_link::AdmittedDevice {
            address: tablet.clone(),
            requested_at_ms: 0,
        });
    room.devices[PHONE]
        .protocol
        .persist_personal_space_for_testing();

    let from_phone = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("phone code");
    room.devices[TABLET]
        .protocol
        .link_device_with_code(&from_phone)
        .expect("phone code");
    let held: Vec<Message> = room.devices[TABLET]
        .transport
        .sent_messages()
        .into_iter()
        .filter(|frame| frame.recipient.as_str() == phone)
        .collect();
    room.devices[TABLET].transport.clear_sent_messages();
    assert_eq!(held.len(), 1, "one link request to the phone");

    room.link(LAPTOP, TABLET);
    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[TABLET].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    assert!(!room.devices[PHONE]
        .protocol
        .device_link
        .record
        .admitted
        .iter()
        .any(|device| device.address == tablet));

    for frame in held {
        room.devices[PHONE]
            .transport
            .queue_message_from(frame, tablet.clone());
    }
    room.run(30);

    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(tablet, "already_linked".to_string())]
    );
    assert!(room.devices[PHONE].unlinked().is_empty());
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 3);
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_late_request_with_an_older_code_does_not_displace_the_linked_device() {
    // The second request arrives first and links; the first, carrying an
    // older code, arrives afterwards. It is refused as already linked, and
    // the working member stays.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let first = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("first code");
    let second = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("second code");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&first)
        .expect("first");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&second)
        .expect("second");
    let laptop = room.devices[LAPTOP].address.clone();
    let phone = room.devices[PHONE].address.clone();
    let mut frames: Vec<Message> = room.devices[LAPTOP]
        .transport
        .sent_messages()
        .into_iter()
        .filter(|frame| frame.recipient.as_str() == phone)
        .collect();
    room.devices[LAPTOP].transport.clear_sent_messages();
    assert_eq!(frames.len(), 2, "two link requests");
    frames.reverse();
    let (late, early) = (frames.pop().expect("late"), frames.pop().expect("early"));
    room.devices[PHONE]
        .transport
        .queue_message_from(early, laptop.clone());
    room.run(30);
    assert!(room.devices[LAPTOP].protocol.personal_space_id().is_some());
    room.devices[PHONE]
        .transport
        .queue_message_from(late, laptop.clone());
    room.run(30);

    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "already_linked".to_string())]
    );
    assert_eq!(
        room.devices[PHONE].unlinked(),
        Vec::new(),
        "the working member was not replaced"
    );
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 2);
    assert!(room.devices[LAPTOP].refusals().is_empty());
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_code_claiming_to_outlive_any_code_is_refused_without_sending() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let code = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("code");
    let mut parts: Vec<String> = code.split('.').map(str::to_string).collect();
    let expiry: u64 = parts[2].parse().expect("expiry");
    parts[2] = (expiry + 10 * 24 * 60 * 60).to_string();
    room.devices[LAPTOP].transport.clear_sent_messages();

    let consumed = room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&parts.join("."));
    assert!(
        matches!(consumed, Err(Error::InvalidArgument(_))),
        "{consumed:?}"
    );
    assert!(room.devices[LAPTOP].transport.sent_messages().is_empty());
    assert!(room.devices[LAPTOP]
        .protocol
        .device_link
        .record
        .pending_links
        .is_empty());
}

#[test]
fn a_late_request_to_another_device_in_the_space_does_not_displace_the_linked_device() {
    // The laptop scans the phone's code while the phone is out of reach,
    // then the tablet's, and the tablet admits it. The request to the phone
    // arrives afterwards, on a code still live. The phone did not admit the
    // laptop, so it cannot know the laptop's member is dead, and it is not:
    // it refuses rather than replacing it.
    const TABLET: usize = 2;
    let mut room = Room::new(&["phone", "laptop", "tablet"]);
    room.run(10);
    room.link(PHONE, TABLET);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();

    let from_phone = room.devices[PHONE]
        .protocol
        .create_device_link_code(None)
        .expect("phone code");
    room.devices[LAPTOP]
        .protocol
        .link_device_with_code(&from_phone)
        .expect("phone code");
    let held: Vec<Message> = room.devices[LAPTOP]
        .transport
        .sent_messages()
        .into_iter()
        .filter(|frame| frame.recipient.as_str() == phone)
        .collect();
    room.devices[LAPTOP].transport.clear_sent_messages();
    assert_eq!(held.len(), 1, "one link request to the phone");

    room.link(TABLET, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );

    for frame in held {
        room.devices[PHONE]
            .transport
            .queue_message_from(frame, laptop.clone());
    }
    room.run(30);

    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "already_linked".to_string())]
    );
    assert!(room.devices[PHONE].unlinked().is_empty());
    assert!(room.devices[LAPTOP].unlinked().is_empty());
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 3);
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_dead_member_is_replaced_after_the_issuer_restarts() {
    // The laptop scans two codes; only the first request arrives, and is
    // admitted on a key package the laptop already deleted. The phone then
    // restarts, forgetting every code. The laptop's next request, on a new
    // code, still replaces the dead member: who the phone admitted, and on
    // which request, is persisted.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    for _ in 0..2 {
        let code = room.devices[PHONE]
            .protocol
            .create_device_link_code(None)
            .expect("code");
        room.devices[LAPTOP]
            .protocol
            .link_device_with_code(&code)
            .expect("consume");
    }
    let first = room.devices[LAPTOP]
        .transport
        .sent_messages()
        .into_iter()
        .find(|frame| frame.recipient.as_str() == phone)
        .expect("the first request");
    room.devices[LAPTOP].transport.clear_sent_messages();
    room.devices[PHONE]
        .transport
        .queue_message_from(first, laptop.clone());
    room.run(30);
    assert!(roster(&mut room.devices[PHONE]).contains(&laptop));
    assert!(room.devices[LAPTOP].protocol.personal_space_id().is_none());

    room.devices[PHONE].restart();
    room.meet(PHONE, LAPTOP);
    room.run(10);
    room.link(PHONE, LAPTOP);

    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 2);
    assert_documents_flow(&mut room, "after");
}

/// Storage whose loads (or, with `stores`, whose writes) of one key type
/// fail while `failing` is set, as a locked keystore, a full disk or a
/// transient I/O error would.
struct LoadsFail {
    inner: Arc<InMemoryStorage>,
    key_type: &'static str,
    failing: Arc<std::sync::atomic::AtomicBool>,
    stores: bool,
}

impl LoadsFail {
    fn fails(&self, key_type: &str, store: bool) -> bool {
        key_type == self.key_type
            && store == self.stores
            && self.failing.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl crate::mls::MlsStorage for LoadsFail {
    fn store(
        &self,
        key_type: &str,
        key_id: &str,
        data: &[u8],
    ) -> offline_protocol_mls::storage::StorageResult<()> {
        if self.fails(key_type, true) {
            return Err(offline_protocol_mls::StorageError::StoreFailed(
                "disk full".to_string(),
            ));
        }
        self.inner.store(key_type, key_id, data)
    }

    fn load(
        &self,
        key_type: &str,
        key_id: &str,
    ) -> offline_protocol_mls::storage::StorageResult<Option<Vec<u8>>> {
        if self.fails(key_type, false) {
            return Err(offline_protocol_mls::StorageError::LoadFailed(
                "store locked".to_string(),
            ));
        }
        self.inner.load(key_type, key_id)
    }

    fn delete(
        &self,
        key_type: &str,
        key_id: &str,
    ) -> offline_protocol_mls::storage::StorageResult<()> {
        self.inner.delete(key_type, key_id)
    }

    fn list_keys(
        &self,
        key_type: &str,
    ) -> offline_protocol_mls::storage::StorageResult<Vec<String>> {
        self.inner.list_keys(key_type)
    }
}

/// `device`'s install started once over storage whose loads of `key_type`
/// fail, then shut down.
fn start_once_with_failing_loads(device: &Device, key_type: &'static str, secure_side: bool) {
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let wrap = |inner: &Arc<InMemoryStorage>, fails: bool| -> Arc<dyn crate::mls::MlsStorage> {
        if fails {
            Arc::new(LoadsFail {
                inner: inner.clone(),
                key_type,
                failing: failing.clone(),
                stores: false,
            })
        } else {
            inner.clone()
        }
    };
    let mut protocol = OfflineProtocol::new(config(&device.label)).expect("protocol");
    // A failed load at initialization is acceptable here; what matters is
    // what this start leaves in storage.
    let _ = protocol.initialize_mls(
        wrap(&device.secure, secure_side),
        Arc::new(TestProtocolStateStorage {
            storage: wrap(&device.state, !secure_side),
        }),
    );
    let mock = MockTransport::new(TransportType::BLE);
    mock.start().expect("transport start");
    protocol
        .transport_manager_mut()
        .add_transport(TransportType::BLE, Box::new(mock));
    let _ = protocol.start();
    // Whatever this start would do with no space of its own.
    let _ = protocol.create_personal_space();
    let _ = protocol.create_device_link_code(None);
}

#[test]
fn a_start_that_cannot_read_the_group_keeps_the_personal_space() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);

    // MLS group state stored under this key type.
    start_once_with_failing_loads(&room.devices[PHONE], "group_state", true);

    room.devices[PHONE].restart();
    assert_eq!(
        room.devices[PHONE].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "a read error is not proof the group is gone"
    );
}

#[test]
fn a_start_that_cannot_read_the_record_does_not_replace_it() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);

    start_once_with_failing_loads(&room.devices[PHONE], storage_keys::PERSONAL_SPACE, false);

    room.devices[PHONE].restart();
    assert_eq!(
        room.devices[PHONE].protocol.personal_space_id().as_deref(),
        Some(space.as_str()),
        "a start that could not read the record created another space over it"
    );
}

#[test]
fn a_join_the_record_did_not_catch_up_with_is_finished_at_start() {
    // The process died between MLS persisting the join and the record
    // saying the group is the personal space. The attempt noted the group
    // before the join, so the next start adopts it.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    {
        let record = &mut room.devices[LAPTOP].protocol.device_link.record;
        record.space_id = None;
        record
            .pending_links
            .push(crate::protocol::device_link::PendingLinkAttempt {
                issuer: phone.clone(),
                link_id: "00".repeat(16),
                refusal_tag: "00".repeat(16),
                until_ms: chrono::Utc::now().timestamp_millis() as u64 + 3_600_000,
                package_id: "gone".to_string(),
                joining: Some(space.clone()),
            });
    }
    room.devices[LAPTOP]
        .protocol
        .persist_personal_space_for_testing();

    room.devices[LAPTOP].restart();
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
    assert!(room.devices[LAPTOP]
        .protocol
        .device_link
        .record
        .pending_links
        .is_empty());
    assert_eq!(room.devices[LAPTOP].linked(), vec![(space, laptop, phone)]);
}

#[test]
fn a_personal_space_whose_record_cannot_be_written_is_not_created() {
    let mut device = Device::new("phone");
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut protocol = OfflineProtocol::new(config("phone")).expect("protocol");
    protocol
        .initialize_mls(
            device.secure.clone(),
            Arc::new(TestProtocolStateStorage {
                storage: Arc::new(LoadsFail {
                    inner: device.state.clone(),
                    key_type: storage_keys::PERSONAL_SPACE,
                    failing: failing.clone(),
                    stores: true,
                }),
            }),
        )
        .expect("initialize_mls");
    protocol.start().expect("start");

    let created = protocol.create_personal_space();
    assert!(created.is_err(), "{created:?}");
    assert!(protocol.create_device_link_code(None).is_err());
    assert!(protocol.personal_space_id().is_none());
    assert!(
        protocol.list_groups().expect("groups").is_empty(),
        "the group made for the space was left behind"
    );

    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    let space = protocol.create_personal_space().expect("space");
    drop(protocol);
    device.restart();
    assert_eq!(device.protocol.personal_space_id(), Some(space));
}

/// Makes every write of `device`'s personal space record fail while the
/// returned flag is set, as a full disk would.
fn fail_record_writes(device: &mut Device) -> Arc<std::sync::atomic::AtomicBool> {
    let failing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    device.protocol.protocol_state_storage = Some(Arc::new(TestProtocolStateStorage {
        storage: Arc::new(LoadsFail {
            inner: device.state.clone(),
            key_type: storage_keys::PERSONAL_SPACE,
            failing: failing.clone(),
            stores: true,
        }),
    }));
    failing
}

#[test]
fn a_device_whose_admission_cannot_be_recorded_is_not_admitted() {
    // The phone cannot write that it admits the laptop. Added anyway, the
    // laptop would be a member with no record of who admitted it, and after
    // a restart of the phone every later code from it would be refused as
    // `already_linked`.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[PHONE]
        .protocol
        .create_personal_space()
        .expect("space");
    let failing = fail_record_writes(&mut room.devices[PHONE]);

    room.link(PHONE, LAPTOP);
    assert_eq!(
        room.devices[PHONE].refusals(),
        vec![(laptop.clone(), "unavailable".to_string())]
    );
    assert_eq!(
        room.devices[LAPTOP].refusals(),
        vec![(phone, "refused_by_device".to_string())]
    );
    assert!(!roster(&mut room.devices[PHONE]).contains(&laptop));
    assert!(room.devices[PHONE]
        .protocol
        .device_link
        .record
        .admitted
        .is_empty());
    assert!(room.devices[LAPTOP].protocol.personal_space_id().is_none());

    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    room.devices[PHONE].restart();
    room.meet(PHONE, LAPTOP);
    room.run(10);
    room.link(PHONE, LAPTOP);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_dead_member_whose_replacement_cannot_be_recorded_links_with_the_next_code() {
    // The laptop is a dead member, and the phone cannot record admitting it
    // again. The dead member is gone by then, so the next code admits the
    // laptop as a new device, after a restart as well.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let laptop = room.devices[LAPTOP].address.clone();
    room.devices[PHONE]
        .protocol
        .group_mesh
        .fail_next_welcome_for_testing = true;
    room.link(PHONE, LAPTOP);
    assert!(roster(&mut room.devices[PHONE]).contains(&laptop));

    let failing = fail_record_writes(&mut room.devices[PHONE]);
    room.link(PHONE, LAPTOP);
    assert!(!roster(&mut room.devices[PHONE]).contains(&laptop));
    assert!(room.devices[LAPTOP].protocol.personal_space_id().is_none());

    failing.store(false, std::sync::atomic::Ordering::SeqCst);
    room.devices[PHONE].restart();
    room.meet(PHONE, LAPTOP);
    room.run(10);
    room.link(PHONE, LAPTOP);
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space_of(&room.devices[PHONE]).as_str())
    );
    assert_eq!(roster(&mut room.devices[PHONE]).len(), 2);
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_join_the_record_did_not_catch_up_with_is_finished_after_its_deadline() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    let phone = room.devices[PHONE].address.clone();
    {
        let record = &mut room.devices[LAPTOP].protocol.device_link.record;
        record.space_id = None;
        record
            .pending_links
            .push(crate::protocol::device_link::PendingLinkAttempt {
                issuer: phone,
                link_id: "00".repeat(16),
                refusal_tag: "00".repeat(16),
                until_ms: 1,
                package_id: "gone".to_string(),
                joining: Some(space.clone()),
            });
    }
    room.devices[LAPTOP]
        .protocol
        .persist_personal_space_for_testing();

    room.devices[LAPTOP].restart();
    assert_eq!(
        room.devices[LAPTOP].protocol.personal_space_id().as_deref(),
        Some(space.as_str())
    );
}

// ============================================================================
// What the personal space does beyond documents (ADR 0043)
// ============================================================================

fn named(device: &mut Device) -> Vec<(String, Option<String>, bool)> {
    device
        .protocol
        .linked_devices()
        .expect("linked devices")
        .into_iter()
        .map(|entry| (entry.address, entry.name, entry.this_device))
        .collect()
}

#[test]
fn every_linked_device_sees_what_the_others_call_themselves() {
    let mut room = Room::new(&["phone", "laptop"]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);
    // Named before it is linked, and before it has a space at all.
    room.devices[PHONE]
        .protocol
        .set_device_name(Some("  Phone  ".to_string()))
        .expect("name the phone");

    room.link(PHONE, LAPTOP);
    room.devices[LAPTOP]
        .protocol
        .set_device_name(Some("Laptop".to_string()))
        .expect("name the laptop");
    room.run(30);

    let expected = sorted(vec![phone.clone(), laptop.clone()])
        .into_iter()
        .map(|address| {
            let name = if address == phone { "Phone" } else { "Laptop" };
            (address, Some(name.to_string()))
        })
        .collect::<Vec<_>>();
    for (index, local) in [(PHONE, &phone), (LAPTOP, &laptop)] {
        let seen = named(&mut room.devices[index]);
        assert_eq!(
            seen.iter()
                .map(|(address, name, _)| (address.clone(), name.clone()))
                .collect::<Vec<_>>(),
            expected,
            "every device lists both names, trimmed"
        );
        assert_eq!(
            seen.iter()
                .filter(|(_, _, this)| *this)
                .map(|(address, _, _)| address)
                .collect::<Vec<_>>(),
            vec![local],
            "exactly one entry is this device"
        );
        assert!(
            room.devices[index]
                .protocol
                .linked_devices()
                .expect("linked devices")
                .iter()
                .all(|entry| entry.last_active_ms.is_some()),
            "both devices have said when they were last active"
        );
    }
    assert!(
        room.devices[PHONE]
            .events()
            .iter()
            .any(|event| matches!(event, Event::LinkedDevicesChanged { .. })),
        "the phone hears that the laptop's entry changed"
    );

    // A cleared name is cleared everywhere.
    room.devices[LAPTOP]
        .protocol
        .set_device_name(None)
        .expect("clear the name");
    room.run(30);
    assert!(named(&mut room.devices[PHONE])
        .iter()
        .any(|(address, name, _)| *address == laptop && name.is_none()));
}

#[test]
fn a_device_name_is_bounded_and_survives_a_restart() {
    let mut room = Room::new(&["phone"]);
    let device = &mut room.devices[PHONE];
    assert!(matches!(
        device.protocol.set_device_name(Some("x".repeat(65))),
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        device
            .protocol
            .set_device_name(Some("tab\there".to_string())),
        Err(Error::InvalidArgument(_))
    ));
    device
        .protocol
        .set_device_name(Some("Phone".to_string()))
        .expect("name");
    device.protocol.create_personal_space().expect("space");
    device.restart();
    assert_eq!(
        named(device),
        vec![(device.address.clone(), Some("Phone".to_string()), true)]
    );
}

#[test]
fn an_unlinked_device_leaves_the_device_list() {
    let mut room = Room::new(&["phone", "laptop"]);
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[LAPTOP]
        .protocol
        .set_device_name(Some("Laptop".to_string()))
        .expect("name");
    room.run(30);
    let space = space_of(&room.devices[PHONE]);

    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);

    let listed = room.devices[PHONE]
        .protocol
        .data_map_get(&space, "_op.devices", "names", &laptop)
        .expect("read the device list");
    assert_eq!(listed, None, "the remover drops the entry");
}

#[test]
fn a_block_on_one_device_reaches_the_others_and_so_does_the_unblock() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let stranger = room.devices[STRANGER].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);

    room.devices[PHONE]
        .protocol
        .block_user(&stranger)
        .expect("block");
    room.run(30);
    assert!(
        room.devices[LAPTOP].protocol.is_user_blocked(&stranger),
        "the block reached the laptop"
    );
    assert!(room.devices[LAPTOP]
        .events()
        .iter()
        .any(|event| matches!(event, Event::UserBlocked { .. })));

    room.devices[LAPTOP]
        .protocol
        .unblock_user(&stranger)
        .expect("unblock");
    room.run(30);
    assert!(
        !room.devices[PHONE].protocol.is_user_blocked(&stranger),
        "the unblock reached the phone"
    );
}

#[test]
fn blocks_made_before_linking_are_shared_both_ways_and_survive_a_restart() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let laptop_block = room.devices[STRANGER].address.clone();
    let phone_block = id("someone-else");
    room.run(10);
    room.devices[PHONE]
        .protocol
        .block_user(&phone_block)
        .expect("block on the phone");
    room.devices[LAPTOP]
        .protocol
        .block_user(&laptop_block)
        .expect("block on the laptop");

    room.link(PHONE, LAPTOP);
    room.run(30);

    for index in [PHONE, LAPTOP] {
        let blocked = sorted(room.devices[index].protocol.get_blocked_users());
        assert_eq!(
            blocked,
            sorted(vec![phone_block.clone(), laptop_block.clone()]),
            "the two lists merged, neither undone"
        );
    }

    // A restart reads its blocks from its own store, and the merge base
    // from its record, so it neither re-shares nor undoes anything.
    room.devices[LAPTOP].restart();
    room.run(30);
    assert_eq!(
        sorted(room.devices[LAPTOP].protocol.get_blocked_users()),
        sorted(vec![phone_block, laptop_block])
    );
}

#[test]
fn an_unblock_made_while_apart_reaches_a_device_that_kept_the_block() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let stranger = room.devices[STRANGER].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[PHONE]
        .protocol
        .block_user(&stranger)
        .expect("block");
    room.run(30);
    assert!(room.devices[LAPTOP].protocol.is_user_blocked(&stranger));

    // The laptop is away while the phone unblocks.
    room.offline.push(LAPTOP);
    room.devices[PHONE]
        .protocol
        .unblock_user(&stranger)
        .expect("unblock");
    room.run(10);
    room.offline.clear();
    room.devices[LAPTOP].restart();
    room.run(40);

    assert!(
        !room.devices[LAPTOP].protocol.is_user_blocked(&stranger),
        "a block the list held before and lacks now was undone elsewhere"
    );
}

#[test]
fn a_block_on_a_linked_device_stays_on_the_device_that_made_it() {
    let mut room = Room::new(&["phone", "laptop"]);
    let phone = room.devices[PHONE].address.clone();
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);

    room.devices[PHONE]
        .protocol
        .block_user(&laptop)
        .expect("block the laptop on the phone");
    room.run(30);

    let space = space_of(&room.devices[LAPTOP]);
    assert!(
        room.devices[LAPTOP]
            .protocol
            .data_map_get(&space, "_op.blocks", "blocked", &laptop)
            .expect("read the block list")
            .is_none(),
        "the list never names a linked device"
    );
    assert!(!room.devices[LAPTOP].protocol.is_user_blocked(&phone));
}

#[test]
fn the_engine_documents_are_read_only_to_the_application() {
    let mut room = Room::new(&["phone"]);
    let device = &mut room.devices[PHONE];
    let space = device.protocol.create_personal_space().expect("space");
    let someone = id("someone");

    for doc in ["_op.blocks", "_op.devices", "_op.anything"] {
        assert!(
            matches!(
                device.protocol.data_map_set(
                    &space,
                    doc,
                    "blocked",
                    &someone,
                    DataValue::text("x")
                ),
                Err(Error::InvalidArgument(_))
            ),
            "{doc} refuses a write"
        );
        assert!(matches!(
            device.protocol.data_remove_doc(&space, doc),
            Err(Error::InvalidArgument(_))
        ));
        assert!(matches!(
            device.protocol.data_delete_doc(&space, doc),
            Err(Error::InvalidArgument(_))
        ));
    }
    assert!(
        !device.protocol.is_user_blocked(&someone),
        "nothing reached the block list"
    );

    // An application interest that names only its own documents still
    // leaves the engine's wanted.
    device
        .protocol
        .data_set_interest(&space, vec!["notes".to_string()])
        .expect("interest");
    assert!(device.protocol.data_wants(&space, "_op.blocks"));
    assert!(!device.protocol.data_wants(&space, "other"));

    // Removing the whole space keeps them.
    device.protocol.block_user(&someone).expect("block");
    device.protocol.data_remove_space(&space).expect("remove");
    assert!(device
        .protocol
        .data_list_docs(&space)
        .expect("list")
        .contains(&"_op.blocks".to_string()));

    // Outside the personal space the name is the application's.
    device
        .protocol
        .data_map_set("elsewhere", "_op.blocks", "m", "k", DataValue::text("x"))
        .expect("an ordinary space takes any valid name");
}

#[test]
fn own_devices_open_a_session_with_automatic_key_exchange_off() {
    // The tablet is linked by the laptop, so it and the phone never meet in
    // an invite, which exchanges key packages between inviter and invitee
    // on its own. Only being each other's linked device opens their session.
    let mut room = Room::strangers(&["phone", "laptop", "stranger", "tablet"]);
    const TABLET: usize = 3;
    for device in &mut room.devices {
        device.protocol.config.encryption.auto_key_exchange = false;
    }
    let phone = room.devices[PHONE].address.clone();
    let tablet = room.devices[TABLET].address.clone();
    let stranger = room.devices[STRANGER].address.clone();
    room.link(PHONE, LAPTOP);
    room.link(LAPTOP, TABLET);
    room.run(20);
    assert!(
        !room.devices[PHONE]
            .protocol
            .confirmed_sessions
            .contains(&tablet),
        "no session before they meet"
    );

    room.meet(PHONE, TABLET);
    room.meet(PHONE, STRANGER);
    room.run(40);

    assert!(
        room.devices[PHONE]
            .protocol
            .confirmed_sessions
            .contains(&tablet)
            && room.devices[TABLET]
                .protocol
                .confirmed_sessions
                .contains(&phone),
        "the user's own devices exchanged keys and confirmed a session"
    );
    assert!(
        !room.devices[PHONE]
            .protocol
            .confirmed_sessions
            .contains(&stranger),
        "anyone else still waits for the application"
    );
}

/// Writes `key` in one of the engine's documents as a hostile linked device
/// could: straight to the document, past every rule the engine's own calls
/// apply.
fn write_as_a_linked_device(
    device: &mut Device,
    doc: &str,
    collection: &str,
    key: &str,
    value: DataValue,
) {
    let space = space_of(device);
    device
        .protocol
        .with_engine_doc(&space, doc, true, |document| {
            document.map_set(collection, key, value)
        })
        .expect("write the engine document");
    device.protocol.data_flush(&space, doc).expect("flush");
}

#[test]
fn a_block_made_before_linking_outlives_an_older_unblock_in_the_space() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let stranger = room.devices[STRANGER].address.clone();
    room.run(10);
    room.devices[PHONE]
        .protocol
        .create_personal_space()
        .expect("space");
    // Long ago the phone blocked and unblocked the stranger, so the space's
    // list holds a removal of that address.
    room.devices[PHONE]
        .protocol
        .block_user(&stranger)
        .expect("block");
    room.devices[PHONE]
        .protocol
        .unblock_user(&stranger)
        .expect("unblock");
    // The laptop, not linked yet, blocks the stranger now.
    room.devices[LAPTOP]
        .protocol
        .block_user(&stranger)
        .expect("block on the laptop");

    room.link(PHONE, LAPTOP);
    room.run(40);

    for index in [PHONE, LAPTOP] {
        assert!(
            room.devices[index].protocol.is_user_blocked(&stranger),
            "the newer block holds on both devices; shared before the laptop caught up, \
             it was ordered before the old unblock and lost to it"
        );
    }
}

#[test]
fn a_device_linked_again_shows_its_name_on_the_others() {
    let mut room = Room::new(&["phone", "laptop"]);
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[LAPTOP]
        .protocol
        .set_device_name(Some("Laptop".to_string()))
        .expect("name");
    room.run(30);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);

    // Linked again with the same name. Its copy still holds that name, so
    // writing it again adds nothing, and the phone's removal of the entry
    // is newer than the write it holds.
    room.link(PHONE, LAPTOP);
    room.run(40);

    let seen = named(&mut room.devices[PHONE]);
    assert!(
        seen.iter()
            .any(|(address, name, _)| *address == laptop && name.as_deref() == Some("Laptop")),
        "the relinked laptop puts its entry back: {seen:?}"
    );
}

#[test]
fn a_lost_copy_of_the_block_list_unblocks_nothing() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let stranger = room.devices[STRANGER].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[PHONE]
        .protocol
        .block_user(&stranger)
        .expect("block");
    room.run(30);
    assert!(room.devices[LAPTOP].protocol.is_user_blocked(&stranger));

    // The laptop loses every document while away from the phone. Its
    // record still says the list held the stranger.
    room.offline.push(LAPTOP);
    room.devices[LAPTOP].restart_with_a_fresh_data_store();
    room.run(10);
    assert!(
        room.devices[LAPTOP].protocol.is_user_blocked(&stranger),
        "a list this device does not hold says nothing; read as empty it is an unblock"
    );

    room.offline.clear();
    room.reunite(PHONE, LAPTOP);
    room.run(40);
    let space = space_of(&room.devices[LAPTOP]);
    assert!(
        room.devices[LAPTOP].protocol.holds_block_list(&space),
        "the list came back to the laptop"
    );
    for index in [PHONE, LAPTOP] {
        assert!(
            room.devices[index].protocol.is_user_blocked(&stranger),
            "still blocked once the list is back"
        );
    }
}

#[test]
fn a_block_list_an_offer_created_but_did_not_fill_unblocks_nothing() {
    let mut room = Room::new(&["phone", "laptop", "stranger", "other"]);
    let stranger = room.devices[STRANGER].address.clone();
    let other = room.devices[3].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[PHONE]
        .protocol
        .block_user(&stranger)
        .expect("block");
    room.run(30);
    assert!(room.devices[LAPTOP].protocol.is_user_blocked(&stranger));

    // The laptop loses every document while away, and comes back.
    room.offline.push(LAPTOP);
    room.devices[LAPTOP].restart_with_a_fresh_data_store();
    room.run(10);
    room.offline.clear();
    room.reunite(PHONE, LAPTOP);

    // The phone's offer names the list, so the laptop creates it empty and
    // asks for its contents. In that moment the user blocks someone else
    // on the laptop, which merges.
    let space = space_of(&room.devices[LAPTOP]);
    let mut acted = false;
    let mut stranger_held = true;
    for _ in 0..40 {
        room.step_watching(LAPTOP, &mut |laptop| {
            if acted || !laptop.protocol.data_holds_doc(&space, BLOCKS_DOC) {
                return;
            }
            let empty = laptop
                .protocol
                .read_doc(&space, BLOCKS_DOC, |doc| doc.map_keys("blocked"))
                .expect("read the list")
                .is_empty();
            if !empty {
                return;
            }
            laptop.protocol.block_user(&other).expect("block another");
            stranger_held = laptop.protocol.is_user_blocked(&stranger);
            acted = true;
        });
    }
    assert!(
        acted,
        "the laptop held an empty copy of the list before its contents arrived"
    );
    assert!(
        stranger_held,
        "an empty copy an offer created is not the list; read as one it unblocks \
         everyone the laptop last saw blocked"
    );

    room.run(40);
    for index in [PHONE, LAPTOP] {
        for address in [&stranger, &other] {
            assert!(
                room.devices[index].protocol.is_user_blocked(address),
                "both blocks hold on both devices once the list is back"
            );
        }
    }
}

#[test]
fn an_empty_copy_of_the_block_list_is_not_the_spaces_history() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[LAPTOP]);

    // The laptop as a joiner that holds only the placeholder an offer
    // created: not caught up, and no list in its copy.
    room.offline.push(LAPTOP);
    room.devices[LAPTOP].restart_with_a_fresh_data_store();
    let laptop = &mut room.devices[LAPTOP].protocol;
    laptop.device_link.record.blocks_merged = false;
    laptop
        .data_create_doc(&space, BLOCKS_DOC)
        .expect("the placeholder");
    assert!(laptop.data_holds_doc(&space, BLOCKS_DOC));
    assert!(!laptop.holds_block_list(&space));

    // What a member's offer naming another empty copy says: this copy
    // covers that one. Empty covers empty, so it says nothing.
    laptop.block_list_caught_up(false);
    assert!(
        !laptop.device_link.record.blocks_merged,
        "an empty copy covering another is not caught up with the space"
    );
}

#[test]
fn an_unblock_this_device_could_not_share_is_shared_by_the_next_merge() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let stranger = room.devices[STRANGER].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[PHONE]
        .protocol
        .block_user(&stranger)
        .expect("block");
    room.run(30);
    assert!(room.devices[LAPTOP].protocol.is_user_blocked(&stranger));

    // Unblocked on the laptop while the list could not be written: the
    // list still holds the stranger, and so does what both last agreed.
    room.devices[LAPTOP]
        .protocol
        .unblock_user_here(&stranger)
        .expect("unblock locally");
    room.devices[LAPTOP].protocol.reconcile_synced_blocks();
    room.run(30);

    for index in [PHONE, LAPTOP] {
        assert!(
            !room.devices[index].protocol.is_user_blocked(&stranger),
            "the unblock is shared, not undone by the list it never reached"
        );
    }
}

#[test]
fn a_long_block_list_made_before_linking_reaches_the_other_device() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    let blocked: Vec<String> = (0..200).map(|n| id(&format!("blocked-{n}"))).collect();
    for address in &blocked {
        room.devices[LAPTOP]
            .protocol
            .block_user(address)
            .expect("block on the laptop");
    }

    room.link(PHONE, LAPTOP);
    room.run(40);

    assert_eq!(
        sorted(room.devices[PHONE].protocol.get_blocked_users()),
        sorted(blocked.clone())
    );
    let mut synced = room.devices[PHONE]
        .protocol
        .device_link
        .record
        .synced_blocks
        .clone();
    synced.sort();
    assert_eq!(synced, sorted(blocked), "the phone agrees with the list");
}

#[test]
fn names_another_device_wrote_are_judged_like_this_devices_own() {
    let mut room = Room::new(&["phone", "laptop"]);
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    assert!(matches!(
        room.devices[PHONE]
            .protocol
            .set_device_name(Some("Sam\u{202E}enohp".to_string())),
        Err(Error::InvalidArgument(_))
    ));

    for hostile in [
        "x".repeat(MAX_NAME_BYTES_PLUS_ONE),
        "Lap\u{202E}pot".to_string(),
    ] {
        write_as_a_linked_device(
            &mut room.devices[LAPTOP],
            "_op.devices",
            "names",
            &laptop,
            DataValue::text(&hostile),
        );
        room.run(20);
        let seen = named(&mut room.devices[PHONE]);
        assert!(
            seen.iter()
                .any(|(address, name, _)| *address == laptop && name.is_none()),
            "a name this device could not set is not shown: {seen:?}"
        );
    }
}

const MAX_NAME_BYTES_PLUS_ONE: usize = crate::MAX_DEVICE_NAME_BYTES + 1;

#[test]
fn a_device_puts_its_name_back_when_another_device_renames_it() {
    let mut room = Room::new(&["phone", "laptop"]);
    let phone = room.devices[PHONE].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[PHONE]
        .protocol
        .set_device_name(Some("Phone".to_string()))
        .expect("name");
    room.run(30);

    write_as_a_linked_device(
        &mut room.devices[LAPTOP],
        "_op.devices",
        "names",
        &phone,
        DataValue::text("Impostor"),
    );
    room.run(40);

    let seen = named(&mut room.devices[LAPTOP]);
    assert!(
        seen.iter()
            .any(|(address, name, _)| *address == phone && name.as_deref() == Some("Phone")),
        "the phone heard the rename and wrote its own name again: {seen:?}"
    );
}

#[test]
fn a_block_list_entry_that_is_not_an_address_is_ignored() {
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    write_as_a_linked_device(
        &mut room.devices[LAPTOP],
        "_op.blocks",
        "blocked",
        "not/an/address",
        DataValue::Bool { value: true },
    );
    room.run(30);
    assert!(room.devices[PHONE].protocol.get_blocked_users().is_empty());
    assert!(
        room.devices[PHONE]
            .protocol
            .device_link
            .record
            .synced_blocks
            .is_empty(),
        "nothing to agree on"
    );
}

#[test]
fn a_device_linked_again_shares_a_block_made_while_it_was_out() {
    let mut room = Room::new(&["phone", "laptop", "stranger"]);
    let laptop = room.devices[LAPTOP].address.clone();
    let stranger = room.devices[STRANGER].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);
    // Out of the space, so the block stays on the laptop for now.
    room.devices[LAPTOP]
        .protocol
        .block_user(&stranger)
        .expect("block while unlinked");

    // Linked again. Nobody touched the block list meanwhile, so the
    // laptop's copy already holds everything the phone's does: no change
    // arrives to apply, and only the phone's version offer says the laptop
    // has caught up.
    room.link(PHONE, LAPTOP);
    room.run(40);

    assert!(
        room.devices[PHONE].protocol.is_user_blocked(&stranger),
        "the block made while apart reached the phone"
    );
}

#[test]
fn a_device_linked_again_at_once_catches_up_with_what_changed_while_it_was_out() {
    let mut room = Room::new(&["phone", "laptop"]);
    let laptop = room.devices[LAPTOP].address.clone();
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[PHONE]);
    room.devices[PHONE].write(&space, "before", "1");
    room.run(30);
    room.devices[PHONE]
        .protocol
        .unlink_device(&laptop)
        .expect("unlink");
    room.run(30);
    room.devices[PHONE].write(&space, "while-out", "2");

    // Inside the offer window of the first link: the offers on joining and
    // on admitting are owed all the same.
    room.link(PHONE, LAPTOP);
    room.run(40);

    assert_eq!(
        room.devices[LAPTOP].read(&space, "while-out"),
        Some(DataValue::text("2")),
        "the relinked laptop caught up with the edit made while it was out"
    );
}

#[test]
fn a_creator_that_moved_is_linked_again_after_being_unlinked() {
    // The phone created the space, so nobody admitted it, and the laptop
    // cannot tell the member it left behind from one that works: a code
    // alone is refused. Removing that member first is the documented way
    // back in.
    let mut room = Room::new(&["phone", "laptop"]);
    room.run(10);
    room.link(PHONE, LAPTOP);
    let space = space_of(&room.devices[LAPTOP]);
    let phone = room.devices[PHONE].address.clone();
    room.devices[LAPTOP].write(&space, "kept", "1");
    room.run(30);

    room.devices[PHONE].move_to_a_new_phone();
    room.reunite(PHONE, LAPTOP);
    room.run(30);
    assert_eq!(room.devices[PHONE].protocol.personal_space_id(), None);

    room.link(LAPTOP, PHONE);
    assert_eq!(
        room.devices[LAPTOP].refusals(),
        vec![(phone.clone(), "already_linked".to_string())]
    );
    assert_eq!(room.devices[PHONE].protocol.personal_space_id(), None);

    room.devices[LAPTOP]
        .protocol
        .unlink_device(&phone)
        .expect("unlink the member the old phone left");
    room.run(30);
    room.link(LAPTOP, PHONE);
    room.run(40);

    assert_eq!(
        room.devices[PHONE].protocol.personal_space_id(),
        Some(space.clone())
    );
    assert_eq!(roster(&mut room.devices[LAPTOP]).len(), 2);
    assert_eq!(
        room.devices[PHONE].read(&space, "kept"),
        Some(DataValue::text("1"))
    );
    assert_documents_flow(&mut room, "after");
}

#[test]
fn a_contact_reaches_a_moved_identity_without_connecting_again() {
    // The contact still holds the session it had with the old phone and
    // whatever it cached about it. Nobody reconnects: the contact writes,
    // the new phone answers, and both are read.
    let mut room = Room::new(&["phone", "laptop"]);
    let phone = room.devices[PHONE].address.clone();
    let contact = room.devices[LAPTOP].address.clone();
    room.run(10);
    room.devices[PHONE].send(&contact, "from the old phone");
    room.devices[LAPTOP].send(&phone, "to the old phone");
    room.run(20);
    assert_eq!(room.devices[LAPTOP].received(), ["from the old phone"]);
    assert_eq!(room.devices[PHONE].received(), ["to the old phone"]);

    room.devices[PHONE].move_to_a_new_phone();
    room.reunite(PHONE, LAPTOP);
    room.devices[LAPTOP].send(&phone, "first after the move");
    room.run(40);
    room.devices[LAPTOP].send(&phone, "second after the move");
    room.devices[PHONE].send(&contact, "from the new phone");
    room.run(40);

    assert!(
        room.devices[PHONE]
            .received()
            .contains(&"second after the move".to_string()),
        "{:?}",
        room.devices[PHONE].received()
    );
    assert!(
        room.devices[LAPTOP]
            .received()
            .contains(&"from the new phone".to_string()),
        "{:?}",
        room.devices[LAPTOP].received()
    );
}
