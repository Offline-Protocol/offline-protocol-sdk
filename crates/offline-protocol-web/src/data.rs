//! Replicated documents on a browser node: the engine's data layer, reached
//! from the page through the worker.
//!
//! # Invariants
//!
//! - **The engine owns the document.** Every call here is one call into the
//!   engine's data layer, the same one the native bindings' `DataStore`
//!   delegates to. Nothing in this module or in the JavaScript above it
//!   merges, encodes, names a space or reads a frame. A second copy of any of
//!   that would be a replica that converges by a rule the other replicas do
//!   not share.
//! - **A value crosses as the definition's JSON.** `{"kind":"text","value":
//!   "..."}`, kind one of null, bool, int, float, text and bytes (a JSON array
//!   of byte values), or `{"kind":"attachment","hash":"...","size":N}` with
//!   an optional name and mime. It is decoded and encoded by `DataValue`'s
//!   own serde, the codec every native binding uses, so a value a page writes
//!   reads back the same on a phone, and the other way round.
//! - **Documents are sealed at rest in the node's own store.** They go through
//!   the engine's sealing chokepoint into the protocol-state store the node
//!   was initialized with: on a durable node, the sealed OPFS log (W8). There
//!   is no second store, so there is no second key and no second lock.
//! - **Stopping flushes.** Edits wait in memory until a flush, and the worker
//!   closes the store right after the engine stops, so [`Node::stop`] flushes
//!   every open document first. Without it a page that edited and then
//!   stopped (a `pagehide`, a reload) would lose every edit since its last
//!   flush, with no error.

use offline_protocol::{DataValue, OfflineProtocol};

use crate::node::{Node, NodeError, NodeResult};

/// Decodes a value from the JSON the page sends.
///
/// The hint names every kind, because a page that sent a malformed value
/// learns from the error what a value may be.
pub(crate) fn value_from_json(value_json: &str) -> NodeResult<DataValue> {
    serde_json::from_str(value_json).map_err(|err| {
        NodeError(format!(
            "not a data value: {err}; expected {{\"kind\":\"text\",\"value\":\"...\"}} with \
             kind one of null, bool, int, float, text, bytes (a JSON array of byte values), or \
             {{\"kind\":\"attachment\",\"hash\":\"...\",\"size\":N}}"
        ))
    })
}

fn json_error(error: serde_json::Error) -> NodeError {
    NodeError(error.to_string())
}

/// The SHA-256 of `bytes`, in the spelling an attachment reference uses. A
/// hash function, with no node: computing it anywhere else risks a second
/// spelling of one address, and two spellings are two addresses.
pub fn attachment_hash(bytes: &[u8]) -> String {
    OfflineProtocol::data_attachment_hash(bytes)
}

impl Node {
    /// Creates a document, or does nothing if it already exists.
    pub fn data_create_doc(&mut self, space: &str, doc: &str) -> NodeResult<()> {
        Ok(self.protocol.data_create_doc(space, doc)?)
    }

    /// Drops this device's copy and leaves the peers' alone: the next version
    /// exchange with a replica that holds it refills it.
    pub fn data_delete_doc(&mut self, space: &str, doc: &str) -> NodeResult<()> {
        Ok(self.protocol.data_delete_doc(space, doc)?)
    }

    /// Removes a document from every replica of its space. A concurrent edit
    /// wins over the removal.
    pub fn data_remove_doc(&mut self, space: &str, doc: &str) -> NodeResult<()> {
        Ok(self.protocol.data_remove_doc(space, doc)?)
    }

    /// Removes every document a space holds, from every replica of it.
    pub fn data_remove_space(&mut self, space: &str) -> NodeResult<()> {
        Ok(self.protocol.data_remove_space(space)?)
    }

    /// The documents this device wants from its peers in one space: names,
    /// each optionally ending in `*`. Not persisted.
    pub fn data_set_interest(&mut self, space: &str, patterns: Vec<String>) -> NodeResult<()> {
        Ok(self.protocol.data_set_interest(space, patterns)?)
    }

    /// The documents in a space, as a JSON array.
    pub fn data_list_docs(&mut self, space: &str) -> NodeResult<String> {
        serde_json::to_string(&self.protocol.data_list_docs(space)?).map_err(json_error)
    }

    /// Every space the store knows of, as a JSON array.
    pub fn data_list_spaces(&mut self) -> NodeResult<String> {
        serde_json::to_string(&self.protocol.data_list_spaces()?).map_err(json_error)
    }

    /// Sets a key in a map collection to a value given as JSON.
    pub fn data_map_set(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        key: &str,
        value_json: &str,
    ) -> NodeResult<()> {
        let value = value_from_json(value_json)?;
        Ok(self
            .protocol
            .data_map_set(space, doc, collection, key, value)?)
    }

    /// Removes a key from a map collection.
    pub fn data_map_delete(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        key: &str,
    ) -> NodeResult<()> {
        Ok(self.protocol.data_map_delete(space, doc, collection, key)?)
    }

    /// A key's value as JSON, or `None` when the key is absent.
    pub fn data_map_get_json(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        key: &str,
    ) -> NodeResult<Option<String>> {
        match self.protocol.data_map_get(space, doc, collection, key)? {
            Some(value) => serde_json::to_string(&value).map(Some).map_err(json_error),
            None => Ok(None),
        }
    }

    /// Appends a value given as JSON to a list collection.
    pub fn data_list_push(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        value_json: &str,
    ) -> NodeResult<()> {
        let value = value_from_json(value_json)?;
        Ok(self
            .protocol
            .data_list_push(space, doc, collection, value)?)
    }

    /// Deletes `count` entries of a list collection from `index`.
    pub fn data_list_delete(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        index: u32,
        count: u32,
    ) -> NodeResult<()> {
        Ok(self
            .protocol
            .data_list_delete(space, doc, collection, index, count)?)
    }

    /// The number of entries in a list collection.
    pub fn data_list_len(&mut self, space: &str, doc: &str, collection: &str) -> NodeResult<u32> {
        Ok(self.protocol.data_list_len(space, doc, collection)?)
    }

    /// Inserts into a text collection at a character offset.
    pub fn data_text_insert(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        position: u32,
        text: &str,
    ) -> NodeResult<()> {
        Ok(self
            .protocol
            .data_text_insert(space, doc, collection, position, text)?)
    }

    /// Deletes `count` characters of a text collection from `position`.
    pub fn data_text_delete(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        position: u32,
        count: u32,
    ) -> NodeResult<()> {
        Ok(self
            .protocol
            .data_text_delete(space, doc, collection, position, count)?)
    }

    /// The contents of a text collection.
    pub fn data_text_value(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
    ) -> NodeResult<String> {
        Ok(self.protocol.data_text_value(space, doc, collection)?)
    }

    /// Adds to a counter collection; a negative amount subtracts.
    pub fn data_counter_increment(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
        amount: f64,
    ) -> NodeResult<()> {
        Ok(self
            .protocol
            .data_counter_increment(space, doc, collection, amount)?)
    }

    /// The value of a counter collection.
    pub fn data_counter_value(
        &mut self,
        space: &str,
        doc: &str,
        collection: &str,
    ) -> NodeResult<f64> {
        Ok(self.protocol.data_counter_value(space, doc, collection)?)
    }

    /// The document's current state as plain JSON.
    pub fn data_doc_json(&mut self, space: &str, doc: &str) -> NodeResult<String> {
        Ok(self.protocol.data_doc_json(space, doc)?)
    }

    /// The document's full history, engine-encoded.
    pub fn data_export_raw(&mut self, space: &str, doc: &str) -> NodeResult<Vec<u8>> {
        Ok(self.protocol.data_export_raw(space, doc)?)
    }

    /// Persists a document's pending edits and pushes them to its space.
    /// Edits are neither durable nor replicated before this.
    pub fn data_flush(&mut self, space: &str, doc: &str) -> NodeResult<()> {
        Ok(self.protocol.data_flush(space, doc)?)
    }

    /// [`Self::data_flush`] for every open document.
    pub fn data_flush_all(&mut self) -> NodeResult<()> {
        Ok(self.protocol.data_flush_all()?)
    }

    /// The compacted size of a document, in bytes.
    pub fn data_doc_size(&mut self, space: &str, doc: &str) -> NodeResult<u64> {
        Ok(self.protocol.data_doc_size(space, doc)?)
    }

    /// Deletes every record the data layer owns on this device. It records
    /// no removal, so a peer that still holds a document hands it back.
    pub fn data_wipe_all(&mut self) -> NodeResult<()> {
        Ok(self.protocol.data_wipe_all()?)
    }

    /// Asks the peer a 1:1 space is named after for the bytes behind a
    /// reference. The answer is a `data_attachment_received` or
    /// `data_attachment_unavailable` event.
    pub fn data_fetch_attachment(&mut self, space: &str, hash: &str) -> NodeResult<()> {
        Ok(self.protocol.data_fetch_attachment(space, hash)?)
    }

    /// Asks one member of a group space for the bytes behind a reference.
    pub fn data_fetch_attachment_from(
        &mut self,
        space: &str,
        peer: &str,
        hash: &str,
    ) -> NodeResult<()> {
        Ok(self
            .protocol
            .data_fetch_attachment_from(space, peer, hash)?)
    }

    /// Answers a peer's `data_attachment_requested` with the bytes. Refuses
    /// bytes that do not hash to `hash`.
    pub fn data_provide_attachment(
        &mut self,
        space: &str,
        peer: &str,
        hash: &str,
        bytes: Vec<u8>,
    ) -> NodeResult<()> {
        Ok(self
            .protocol
            .data_provide_attachment(space, peer, hash, bytes)?)
    }

    /// Tells a peer its request will not be answered.
    pub fn data_decline_attachment(
        &mut self,
        space: &str,
        peer: &str,
        hash: &str,
    ) -> NodeResult<()> {
        Ok(self.protocol.data_decline_attachment(space, peer, hash)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_that_is_not_one_is_refused_with_every_kind_named() {
        let error = value_from_json(r#"{"kind":"colour","value":"red"}"#).expect_err("no kind");
        for kind in [
            "null",
            "bool",
            "int",
            "float",
            "text",
            "bytes",
            "attachment",
        ] {
            assert!(error.0.contains(kind), "{kind} missing from {}", error.0);
        }
    }
}
