//! Send pipeline, outbox management, and delivery tracking.

use super::custody::CUSTODY_META_KEY;
use super::{
    base64_encode, internal_prefixes, lifetime_expired, lock_shared_state, CancelledMessage,
    CoalescedAcks, ConnectionAcceptedPayload, ConnectionRequestPayload, KeyPackagePayload,
    MediaSendOptions, MediaTransferDescriptor, OfflineProtocol, OutboundMediaTransfer,
    OutboundSendPreparation, OutboxEntry, OutboxReseal, PendingConnectionRequest, PendingMessage,
    PendingProvenance, PresencePayload, ProtocolState, ReadReceiptPayload, RichPayloadV1,
    RichSendExtras, SendMessageOptions, TypingIndicatorPayload, WelcomeDeliveryState,
    MAX_CONNECTION_REQUEST_METADATA_BYTES, MAX_INITIAL_MESSAGE_BYTES, MAX_KEY_PACKAGE_SENT_TO,
    MAX_MESSAGE_CONTENT_BYTES, MAX_PENDING_CONNECTION_REQUESTS, MAX_PENDING_EXPIRIES_PER_PASS,
    MAX_PENDING_MESSAGES_GLOBAL, MAX_PENDING_MESSAGES_PER_PEER, MAX_PENDING_MESSAGE_BYTES_GLOBAL,
    MAX_PENDING_MESSAGE_BYTES_PER_PEER, MAX_READ_RECEIPT_IDS, MAX_RICH_EXTRAS_BYTES,
    MLS_ENVELOPE_COMPACT_V1, PEER_SEND_WINDOW, PENDING_CONNECTION_REQUEST_TTL, RESEAL_GAP_BUDGET,
    RESEAL_HARD_LIMIT, RICH_PAYLOAD_V1, SEND_DEFER_REASON_ACK_CAPACITY,
    SEND_DEFER_REASON_PEER_WINDOW, SEND_FAIL_REASON_RECIPIENT_UNREACHABLE,
    SEND_FAIL_REASON_RELAY_PUSHED, SEND_FAIL_REASON_RELAY_PUSHED_STORED,
    SEND_FAIL_REASON_RELAY_STORED, SEND_FAIL_REASON_TRANSPORT, WELCOME_NO_CARRIER_RETRY_SECS,
    WELCOME_UNREACHABLE_RETRY_CAP_SECS,
};
use super::{classify_transport_send_error, send_failure_token};
use crate::constants::{
    ACK_COALESCE_MAX, ACK_COALESCE_WINDOW, ACK_FOR_KEY, ACK_HOP_COUNT_KEY, ACK_MORE_KEY,
    ACK_STATUS_KEY, ACK_STATUS_UNDECRYPTABLE, ACK_TRANSPORT_KEY, MAX_CANCELLED_MESSAGES,
    MAX_FORWARD_COUNT, MAX_OUTBOX_ENTRIES, MESH_COPY_ANSWER_WINDOW,
};
use crate::events::{DecryptionFailureCode, Event, PresenceStatus};
use crate::file_transfer::{FileChunk, OutboundTransferState};
use crate::media_envelope::{encode_media_envelope, MediaChunkPlaintext, MediaRichExtras};
use crate::mls_observability::{DecryptionFailureKind, MlsErrorCategory, MlsOperationContext};
use crate::protocol::reachability::{Claim, FactSource};
use crate::transport_manager::TransportManager;
use crate::{Error, Result};
use chrono::{DateTime, Utc};
use offline_protocol_core::time::{Duration as StdDuration, Instant};
use offline_protocol_core::{
    AppId, ContentType, ForwardInfo, MediaMetadata, Message, MessageId, MessagePriority, UserId,
    TTL,
};
use offline_protocol_mls::{EncryptedMessage, MlsManager};
use offline_protocol_sealed::EXPIRES_META_KEY;
use offline_protocol_transport::TransportType;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use tracing::{debug, error, info, warn};

/// Most delivery acknowledgements held for want of a route (see
/// `route_ack`). ~200 bytes each, so a ceiling of ~100 KB.
pub(crate) const MAX_UNROUTED_ACKS: usize = 500;

/// How long a held acknowledgement stays worth sending. Short on purpose:
/// it bridges a carrier coming up moments later, and a sender still waiting
/// past it re-sends, which the duplicate re-ACK path answers.
pub(crate) const UNROUTED_ACK_TTL: StdDuration = StdDuration::from_secs(600);

/// Which route took a delivery acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AckRoute {
    /// A mesh link: the recipient-side link it arrived on, or neighbors.
    Mesh,
    /// Another carrier, which says nothing about a sender only the mesh reaches.
    Elsewhere,
    /// Nothing took it.
    None,
}

impl OfflineProtocol {
    // ========================================================================
    // CORE SEND
    // ========================================================================

    /// Sends a message.
    ///
    /// # Arguments
    ///
    /// * `recipient` - Recipient's user ID
    /// * `content` - Message content
    /// * `priority` - Message priority (optional, defaults to Medium)
    /// * `reply_to_msg` - ID of the message this is replying to (optional)
    ///
    /// # Returns
    ///
    /// Returns the message ID if successful.
    ///
    /// # Auto-Encryption
    ///
    /// When encryption is enabled and MLS is initialized, messages are automatically
    /// encrypted before sending. If no session exists with the recipient but we have
    /// their key package, a session is created automatically. If no key package is
    /// available and `store_pending` is enabled, the message is queued until a key
    /// package is received; with Nostr cold contact on, the relays are asked for
    /// one the recipient published.
    pub fn send_message(
        &mut self,
        recipient: impl Into<String>,
        content: impl Into<String>,
        priority: Option<MessagePriority>,
        reply_to_msg: Option<impl Into<String>>,
    ) -> Result<MessageId> {
        self.send_message_with(
            recipient,
            content,
            SendMessageOptions {
                priority,
                reply_to_msg: reply_to_msg.map(Into::into),
                ..Default::default()
            },
        )
    }

    /// Sends a message with rich options: priority and reply threading (as
    /// on [`Self::send_message`]), plus quoted-reply context, rich media
    /// metadata, and forward attribution.
    ///
    /// The rich fields only ever travel inside the MLS-sealed `__RICH_V1__`
    /// body, and only toward recipients whose key package advertised
    /// `rich_versions` support (gated by
    /// `EncryptionConfig::rich_payload_enabled`). Toward anyone else they
    /// are silently dropped — never sent cleartext — so the message degrades
    /// to plain text with `reply_to_msg` threading intact.
    ///
    /// Returns `InvalidArgument` for `ContentType::FileChunk` (an internal
    /// transport content type — the receiver would swallow the message into
    /// its file-transfer manager) and for rich extras whose serialized size
    /// exceeds 32 KiB (oversized bodies inflate the MLS plaintext into heavy
    /// transport fragmentation).
    pub fn send_message_with(
        &mut self,
        recipient: impl Into<String>,
        content: impl Into<String>,
        options: SendMessageOptions,
    ) -> Result<MessageId> {
        // Check if protocol is running
        {
            let state = lock_shared_state(&self.shared_state)?;
            if state.state != ProtocolState::Running {
                return Err(Error::NotStarted);
            }
        }

        let recipient_str: String = recipient.into();
        let content_str: String = content.into();
        let priority = options.priority.unwrap_or(MessagePriority::Medium);
        Self::validate_outbound_recipient(&recipient_str)?;
        // Parsed first, before anything can queue the send or tick the
        // Lamport clock: a bad id must leave no durable trace.
        #[allow(deprecated)]
        let legacy_app_id = options.app_id.as_deref();
        let app_id = Self::parse_send_app_id(Self::send_app_label(
            options.app_label.as_deref(),
            legacy_app_id,
        )?)?;

        // Prevent sending messages to blocked users. Blocking is bidirectional:
        // we neither receive from nor send to a blocked peer.
        if self.is_user_blocked(&recipient_str) {
            return Err(Error::UserBlocked(recipient_str));
        }

        Self::check_content_size(&content_str)?;

        // Reject content that starts with an internal control prefix to prevent
        // injection of protocol-level messages through the public API.
        if Self::is_internal_prefix(&content_str) {
            return Err(Error::InvalidArgument(
                "Message content must not start with a reserved internal prefix".to_string(),
            ));
        }

        // FileChunk is an internal transport content type: the receiver
        // routes a message stamped with it into handle_incoming_file_chunk
        // (after ACKing delivery) where a non-chunk fails to parse and is
        // dropped without surfacing. Reject rather than silently lose it.
        if options.content_type == Some(ContentType::FileChunk) {
            return Err(Error::InvalidArgument(
                "FileChunk is an internal content type and cannot be sent directly".to_string(),
            ));
        }

        if options.ephemeral {
            Self::check_ephemeral_options(&options)?;
            return self.send_ephemeral_message(&recipient_str, &content_str, priority, app_id);
        }

        // Checked before anything is queued: a message already past its
        // expiry would be accepted, stored and then failed on the next tick.
        let expires_at_ms = options.expires_at_ms;
        if expires_at_ms.is_some_and(|at| at <= Utc::now().timestamp_millis()) {
            return Err(Error::InvalidArgument(
                "expires_at_ms must be in the future".to_string(),
            ));
        }

        // Parse reply_to_msg if provided
        let reply_to_msg_id = options
            .reply_to_msg
            .as_deref()
            .map(MessageId::from_str)
            .transpose()
            .map_err(|e| Error::InvalidArgument(format!("Invalid reply_to_msg: {}", e)))?;

        let rich = RichSendExtras {
            reply_context: options.reply_context,
            media_metadata: options.media_metadata,
            forward_info: options.forward_info,
        };

        // Bound the extras here at the boundary — not at seal time — so the
        // pending queue only ever holds extras that are known to seal: the
        // flush path re-seals against current capability, and a seal-time
        // failure there would re-queue the message forever. The cap keeps an
        // oversized quote or thumbnail from inflating the MLS plaintext into
        // heavy transport fragmentation.
        rich.check_size()?;

        let final_content = match self.prepare_outbound_content(
            &recipient_str,
            &content_str,
            priority,
            reply_to_msg_id.clone(),
            None,
            options.content_type.unwrap_or_default(),
            None,
            Some(&rich),
            app_id.as_ref(),
            expires_at_ms,
            None,
            "send_message_session_pending",
        )? {
            OutboundSendPreparation::Ready(content) => content,
            OutboundSendPreparation::Queued(message_id) => return Ok(message_id),
        };

        // Create message with potentially encrypted content. Rich extras are
        // deliberately NOT copied onto the outer message — they are either
        // inside the sealed body by now or dropped; only the coarse
        // content_type rendering hint rides outer.
        let reseal_reply_to = reply_to_msg_id.clone();
        let mut message = self.create_message_for_app(
            &recipient_str,
            final_content,
            Some(priority),
            reply_to_msg_id,
            app_id,
        )?;
        if let Some(content_type) = options.content_type {
            message.content_type = content_type;
        }
        if let Some(at) = expires_at_ms {
            self.stamp_expiry(&mut message, at);
        }

        // Tier 2: if the send was encrypted, keep the plaintext provenance so
        // each resend re-seals against the peer's current session instead of
        // replaying dead-epoch ciphertext (see `OutboxReseal`).
        if message.content.starts_with(internal_prefixes::ENCRYPTED) {
            self.stage_outbox_reseal(
                &message.id,
                &recipient_str,
                OutboxReseal {
                    content: content_str,
                    priority,
                    reply_to_msg: reseal_reply_to,
                    forwarded_from: None,
                    content_type: message.content_type,
                    media_metadata: None,
                    rich: Some(rich).filter(|r| r.is_any()),
                    seal_mark: None,
                },
            );
        }

        match options.via_transport {
            Some(transport) => self.dispatch_prepared_message_via(message, transport),
            None => self.dispatch_prepared_message(message),
        }
    }

    /// Forwards a message to a new recipient with attribution to the original sender.
    ///
    /// Creates a new message with the original content and attaches `ForwardInfo`
    /// tracking the original sender, message ID, timestamp, and forward count.
    /// If the message was already forwarded, the original attribution is preserved
    /// and `forward_count` is incremented.
    ///
    /// Toward a recipient that advertised the sealed rich payload, the
    /// attribution and the original `media_metadata` — including any
    /// cloud-media `encryption_key`/`iv` secrets — travel inside the MLS-sealed
    /// `__RICH_V1__` body, so forwarded cloud media stays openable. Toward
    /// anyone else they ride the legacy cleartext outer fields, from which
    /// the transport chokepoint strips the secrets — attribution and display
    /// hints survive, but the media key cannot be delivered.
    ///
    /// # Arguments
    ///
    /// * `original_message` - The message to forward
    /// * `new_recipient` - Recipient's user ID
    /// * `priority` - Message priority (optional, defaults to Medium)
    ///
    /// # Returns
    ///
    /// Returns the new message ID if successful.
    pub fn forward_message(
        &mut self,
        original_message: &Message,
        new_recipient: impl Into<String>,
        priority: Option<MessagePriority>,
    ) -> Result<MessageId> {
        {
            let state = lock_shared_state(&self.shared_state)?;
            if state.state != ProtocolState::Running {
                return Err(Error::NotStarted);
            }
        }

        let recipient_str: String = new_recipient.into();
        let priority = priority.unwrap_or(MessagePriority::Medium);
        Self::validate_outbound_recipient(&recipient_str)?;

        if self.is_user_blocked(&recipient_str) {
            return Err(Error::UserBlocked(recipient_str));
        }

        // Reject content that starts with an internal control prefix to prevent
        // injection of protocol-level messages through the forwarding API.
        if Self::is_internal_prefix(&original_message.content) {
            return Err(Error::InvalidArgument(
                "Cannot forward a message with reserved internal prefix content".to_string(),
            ));
        }

        // FileChunk is an internal transport content type (see
        // `send_message_with`): a forwarded message stamped with it would be
        // ACKed and then dropped by the receiver's file-transfer manager.
        if original_message.content_type == ContentType::FileChunk {
            return Err(Error::InvalidArgument(
                "FileChunk is an internal content type and cannot be forwarded".to_string(),
            ));
        }

        // Build ForwardInfo: preserve original attribution, increment count
        let forward_info = ForwardInfo::from_message(original_message);

        if forward_info.forward_count > MAX_FORWARD_COUNT {
            return Err(Error::InvalidArgument(format!(
                "Forward count {} exceeds maximum of {}",
                forward_info.forward_count, MAX_FORWARD_COUNT,
            )));
        }

        // Sealed-path extras: toward a rich-capable recipient the attribution
        // and the original media metadata (including cloud-media key/iv
        // secrets, which only the sealed body may carry — the wire chokepoint
        // strips them from the cleartext outer field) travel inside the
        // `__RICH_V1__` body. The outer copies set below remain the fallback
        // for non-capable recipients; the receiver's sealed-body restore is
        // authoritative and overwrites them when the seal happened.
        let rich = RichSendExtras {
            reply_context: None,
            media_metadata: original_message.media_metadata.clone(),
            forward_info: Some(forward_info.clone()),
        };
        // Same boundary caps as `send_message_with` — enforced here, not at
        // seal time, so a forward queued behind session establishment is
        // always known to seal at flush and always fits the queue's budget.
        Self::check_content_size(&original_message.content)?;
        rich.check_size()?;

        // Prepare content (may encrypt). ForwardInfo is threaded through so
        // it survives the pending-message queue if the session isn't ready.
        let final_content = match self.prepare_outbound_content(
            &recipient_str,
            &original_message.content,
            priority,
            None,
            Some(forward_info.clone()),
            original_message.content_type,
            original_message.media_metadata.clone(),
            Some(&rich),
            None,
            None,
            None,
            "forward_message_session_pending",
        )? {
            OutboundSendPreparation::Ready(content) => content,
            OutboundSendPreparation::Queued(message_id) => return Ok(message_id),
        };

        // Create and dispatch the forwarded message
        let mut message =
            self.create_message_for_app(&recipient_str, final_content, Some(priority), None, None)?;
        message.forwarded_from = Some(forward_info);
        message.content_type = original_message.content_type;
        message.media_metadata = original_message.media_metadata.clone();

        // Tier 2 provenance (see `send_message_with`): re-seal forwarded encrypted
        // DMs against the peer's current session on resend.
        if message.content.starts_with(internal_prefixes::ENCRYPTED) {
            self.stage_outbox_reseal(
                &message.id,
                &recipient_str,
                OutboxReseal {
                    content: original_message.content.clone(),
                    priority,
                    reply_to_msg: None,
                    forwarded_from: message.forwarded_from.clone(),
                    content_type: message.content_type,
                    media_metadata: message.media_metadata.clone(),
                    rich: Some(rich).filter(|r| r.is_any()),
                    seal_mark: None,
                },
            );
        }

        self.dispatch_prepared_message(message)
    }

    /// Shared send path: dedup, transport send, success/failure handling, event emission.
    ///
    /// Used by `forward_message`, `flush_pending_messages` (for forwarded messages),
    /// and any path that has a fully-constructed `Message` ready to send.
    fn dispatch_prepared_message(&mut self, message: Message) -> Result<MessageId> {
        // Restored, not cleared: a dispatch nested inside this one would
        // otherwise clear the outer message's staging on its way out, and the
        // outer entry would be created as not the app's.
        let outer = self.staged_app_send.replace(message.id.clone());
        let result = self.dispatch_prepared_message_inner(message);
        self.staged_app_send = outer;
        result
    }

    /// Whether an outbox entry being created for `message` belongs to the app
    /// send in progress; see `staged_app_send`. Every outcome of an app send
    /// that keeps the message (sent, deferred, held for a window, parked for
    /// capacity) creates its entry inside the dispatch, so the flag is on the
    /// entry before its first write to storage.
    fn is_staged_app_send(&self, message: &Message) -> bool {
        self.staged_app_send.as_ref() == Some(&message.id)
    }

    fn dispatch_prepared_message_inner(&mut self, message: Message) -> Result<MessageId> {
        let message_id = message.id.clone();

        if self.deduplicator.is_duplicate(&message_id) {
            return Err(crate::Error::Other("Duplicate message".to_string()));
        }

        self.deduplicator.mark_seen_local(message_id.clone());

        if self.refuse_app_message_at_capacity(&message)
            || self.defer_app_message_for_ack_capacity(&message)
            || self.defer_app_message_for_peer_window(&message)
        {
            return Ok(message_id);
        }

        let previous_transport = self.transport_manager.current_transport();

        // A recipient this device holds a live mesh link to is reached over
        // that link, even with infrastructure up. Without this the online
        // sender standing next to an offline recipient routes through the
        // relay, which answers `recipient_unreachable`, and delivery waits for
        // the park machinery to offer the frame to the very neighbour that was
        // addressable all along. DORS cannot make this call: it scores
        // carriers, and the fact that decides it is about the recipient.
        //
        // The link is ground truth, not a stored claim, so there is nothing to
        // go stale. A refusal here is not terminal: the frame falls through to
        // selection exactly as if this had never been tried, which keeps a
        // marginal radio link from stranding a message another carrier could
        // take.
        let direct_mesh = self
            .transport_manager
            .mesh_transport_for(message.recipient.as_str());
        let mut sent_via_mesh = None;
        if let Some(transport) = direct_mesh {
            match self
                .transport_manager
                .send_via_transport(&message, transport)
            {
                Ok(()) => sent_via_mesh = Some(transport),
                Err(err) => {
                    self.transport_manager.record_retry_failure(transport);
                    debug!(
                        message_id = %message.id,
                        transport = ?transport,
                        error = %err,
                        "Direct mesh link refused the frame; falling back to transport selection"
                    );
                }
            }
        }

        let (send_result, current_transport) = match sent_via_mesh {
            Some(transport) => (Ok(()), Some(transport)),
            None => {
                // The link was tried above (or there is none): selection only.
                let result = self.transport_manager.send_selected(&message);
                (result, self.transport_manager.current_transport())
            }
        };

        match send_result {
            Ok(()) => {
                self.handle_send_success(&message, current_transport)?;
                self.emit_transport_switch_event(previous_transport, current_transport)?;
                self.emit_message_sent_event(&message)?;
                Ok(message_id)
            }
            Err(err) => {
                let next_retry_at =
                    self.handle_send_failure(&message, current_transport.or(previous_transport))?;
                warn!(
                    message_id = %message.id,
                    error = %err,
                    "Send failed, message deferred"
                );
                self.emit_event(Event::message_deferred(
                    message.id.clone(),
                    message.recipient.as_str().to_string(),
                    send_failure_token(&err),
                    0,
                    next_retry_at.map(|at| at.timestamp_millis()),
                ));
                Ok(message_id)
            }
        }
    }

    /// [`Self::dispatch_prepared_message`] variant that sends via a specific
    /// transport (bypassing DORS) — the shared tail for
    /// `send_message_via_transport` and rich sends carrying `via_transport`.
    /// Unlike `TransportManager::send`, `send_via_transport` does not record
    /// retry failures internally, so the failure arm records one explicitly.
    fn dispatch_prepared_message_via(
        &mut self,
        message: Message,
        transport: TransportType,
    ) -> Result<MessageId> {
        // Restored, not cleared; see `dispatch_prepared_message`.
        let outer = self.staged_app_send.replace(message.id.clone());
        let result = self.dispatch_prepared_message_via_inner(message, transport);
        self.staged_app_send = outer;
        result
    }

    fn dispatch_prepared_message_via_inner(
        &mut self,
        message: Message,
        transport: TransportType,
    ) -> Result<MessageId> {
        let message_id = message.id.clone();

        if self.deduplicator.is_duplicate(&message_id) {
            return Err(crate::Error::Other("Duplicate message".to_string()));
        }

        self.deduplicator.mark_seen_local(message_id.clone());

        if self.refuse_app_message_at_capacity(&message)
            || self.defer_app_message_for_ack_capacity(&message)
            || self.defer_app_message_for_peer_window(&message)
        {
            return Ok(message_id);
        }

        let previous_transport = self.transport_manager.current_transport();
        let send_result = self
            .transport_manager
            .send_via_transport(&message, transport);
        let current_transport = Some(transport);

        match send_result {
            Ok(()) => {
                self.handle_send_success(&message, current_transport)?;
                self.emit_transport_switch_event(previous_transport, current_transport)?;
                self.emit_message_sent_event(&message)?;
                Ok(message_id)
            }
            Err(err) => {
                let next_retry_at =
                    self.handle_send_failure(&message, current_transport.or(previous_transport))?;
                // send_via_transport does not record retry failures internally
                // (unlike TransportManager::send), so record explicitly here.
                self.transport_manager.record_retry_failure(transport);
                warn!(
                    message_id = %message.id,
                    transport = ?transport,
                    error = %err,
                    "Send via forced transport failed, message deferred"
                );
                // The forced transport is in the `warn!` above, not on the
                // event: it is a routing detail, and the token names the
                // failure class either way.
                self.emit_event(Event::message_deferred(
                    message.id.clone(),
                    message.recipient.as_str().to_string(),
                    send_failure_token(&err),
                    0,
                    next_retry_at.map(|at| at.timestamp_millis()),
                ));
                Ok(message_id)
            }
        }
    }

    /// Sends an internal protocol message (connection requests, etc.) via DORS.
    ///
    /// Handles the full send orchestration: state check, deduplication, transport send,
    /// success/failure handling, and transport switch events. Does NOT emit a
    /// `MessageSent` event — internal messages are not user-visible content.
    pub(crate) fn send_internal_message(
        &mut self,
        recipient: &str,
        content: String,
        priority: MessagePriority,
    ) -> Result<MessageId> {
        self.send_internal_message_alerting(recipient, content, priority, false)
    }

    /// [`Self::send_internal_message`], with `alert` choosing whether the
    /// relay may push for the frame. `true` only for the control frames that
    /// carry something the user acts on or reads: a connection request or
    /// accept, and a group chat message. Everything else is
    /// [`crate::constants::NO_ALERT_KEY`]-marked.
    pub(crate) fn send_internal_message_alerting(
        &mut self,
        recipient: &str,
        content: String,
        priority: MessagePriority,
        alert: bool,
    ) -> Result<MessageId> {
        {
            let state = lock_shared_state(&self.shared_state)?;
            if state.state != ProtocolState::Running {
                return Err(Error::NotStarted);
            }
        }

        let mut message = if alert {
            self.create_message_for_app(recipient, content, Some(priority), None, None)?
        } else {
            self.create_message(recipient, content, Some(priority), None)?
        };
        self.sign_control_message(&mut message)?;
        self.dispatch_internal_message(message)
    }

    /// Sends an internal frame already sealed for `recipient` (an
    /// `__MLS_ENC__` body), unsigned.
    ///
    /// Not signed because the data plane is not: a 1:1 envelope is
    /// authenticated by MLS, and the security gate admits `__MLS_ENC__`
    /// without a signature for exactly that reason. `reseal` carries the
    /// plaintext so a resend after a desync re-key is sealed again against the
    /// new epoch rather than replaying ciphertext nobody can open any more.
    pub(super) fn send_sealed_internal_message(
        &mut self,
        recipient: &str,
        sealed: String,
        priority: MessagePriority,
        reseal: Option<OutboxReseal>,
    ) -> Result<MessageId> {
        {
            let state = lock_shared_state(&self.shared_state)?;
            if state.state != ProtocolState::Running {
                return Err(Error::NotStarted);
            }
        }

        let message = self.create_message(recipient, sealed, Some(priority), None)?;
        if let Some(reseal) = reseal {
            self.stage_outbox_reseal(&message.id, recipient, reseal);
        }
        self.dispatch_internal_message(message)
    }

    /// Transmits a built internal frame: dedup, send, the success or failure
    /// bookkeeping (outbox, ACK, retry) and the transport-switch event. Shared
    /// by the signed and the sealed internal senders so the two cannot drift.
    fn dispatch_internal_message(&mut self, message: Message) -> Result<MessageId> {
        let message_id = message.id.clone();

        if self.deduplicator.is_duplicate(&message_id) {
            // Staged re-seal provenance must never outlive its message.
            self.pending_reseal.remove(&message_id);
            return Err(crate::Error::Other("Duplicate message".to_string()));
        }

        self.deduplicator.mark_seen_local(message_id.clone());

        // Internal frames owe the app no event: the retry queue sends it.
        if self.defer_for_ack_capacity(&message).is_some() {
            return Ok(message_id);
        }

        let previous_transport = self.transport_manager.current_transport();
        let send_result = self.transport_manager.send(&message);
        let current_transport = self.transport_manager.current_transport();

        match send_result {
            Ok(()) => {
                self.handle_send_success(&message, current_transport)?;
            }
            Err(err) => {
                let _ =
                    self.handle_send_failure(&message, current_transport.or(previous_transport))?;
                warn!(
                    message_id = %message.id,
                    recipient = %message.recipient,
                    error = %err,
                    "Internal message send failed, message deferred"
                );
            }
        }

        self.emit_transport_switch_event(previous_transport, current_transport)?;
        Ok(message_id)
    }

    /// Sends a self-addressed relay *hint* frame — `__GRP_RELAY_REG__` or
    /// `__GRP_RELAY_BCAST__` — pinned to the Internet transport, without the
    /// ACK ladder.
    ///
    /// A hint frame is not traffic. The platform bridge recognizes it via
    /// [`Self::internet_control_op`] and **replaces** it with a relay-native
    /// frame (`CreateGroup` + member deltas, or `SendGroupMessage`), so the
    /// frame itself never reaches a peer and no delivery ACK can ever come
    /// back for it. Two properties follow, and both are load-bearing:
    ///
    /// 1. **`requires_ack = false`.** On the ordinary ladder an un-ACKable
    ///    frame is retransmitted `DEFAULT_MAX_RETRIES` times over ~800s, each
    ///    resend producing another full relay fan-out (under a fresh
    ///    relay-minted id, so receiver dedup misses it), and terminates in a
    ///    `MessageFailed` for an id the app was never told about plus a
    ///    `record_delivery_failure` that degrades DORS' score for the very
    ///    transport the frame requires. Opting out of the ladder is what makes
    ///    these frames honest one-shots; retry policy for them lives at the
    ///    application layer instead (`RelayRegisterPending` for registration,
    ///    the caller's per-member fallback for broadcast).
    /// 2. **Pinned to [`TransportType::Internet`].** These frames are
    ///    self-addressed, and DORS demotes Internet below every mesh transport
    ///    (`INTERNET_FALLBACK_DEMOTION`), so ordinary routing hands them to
    ///    the mesh carriers first. BLE and Wi-Fi Direct fail closed (self is
    ///    never a connected peer), but Reticulum enqueues unconditionally and
    ///    returns `Ok`, swallowing the frame while reporting success, which on
    ///    the broadcast path means the group message is delivered to nobody.
    ///
    /// Errors propagate to the caller rather than routing through
    /// [`Self::handle_send_failure`]: a hint frame has no outbox entry to
    /// defer into, and its callers already have a better recovery than a
    /// retry (fall back to per-member fan-out; leave the group unregistered
    /// for the next sync tick). The failure is also deliberately *not*
    /// recorded against Internet's DORS metrics — "the relay bridge isn't up"
    /// is not evidence about the transport's delivery quality.
    ///
    /// No `TransportChanged` event is emitted, matching
    /// [`Self::send_delivery_ack`] — the other fire-and-forget control frame
    /// sent over a forced transport. A hint frame is not user traffic, and
    /// announcing a switch for one would report a transport change the app's
    /// messages did not take.
    ///
    /// `alert` is false for a registration and true for a broadcast, which
    /// carries a group chat message (see [`Self::send_internal_message_alerting`]).
    pub(crate) fn send_relay_hint_message(
        &mut self,
        content: String,
        priority: MessagePriority,
        alert: bool,
    ) -> Result<MessageId> {
        {
            let state = lock_shared_state(&self.shared_state)?;
            if state.state != ProtocolState::Running {
                return Err(Error::NotStarted);
            }
        }

        let self_id = self.local_id.clone();
        let mut message = if alert {
            self.create_message_for_app(&self_id, content, Some(priority), None, None)?
        } else {
            self.create_message(&self_id, content, Some(priority), None)?
        };
        // Set before signing for clarity; the canonical payload covers only
        // sender/id/recipient/content, so ordering is not security-relevant.
        message.requires_ack = false;
        self.sign_control_message(&mut message)?;
        let message_id = message.id.clone();

        if self.deduplicator.is_duplicate(&message_id) {
            return Err(crate::Error::Other("Duplicate message".to_string()));
        }

        // Mark seen so a bridge that passes the frame through verbatim (an
        // adapter without a translator) cannot have the relay echo it back
        // into our own receive path.
        self.deduplicator.mark_seen_local(message_id.clone());

        self.transport_manager
            .send_via_transport(&message, TransportType::Internet)?;

        Ok(message_id)
    }

    /// Sends one MLS-encrypted session-confirm marker to `peer_id`.
    ///
    /// Used by the Welcome-adopt path: after we adopt the peer's `session:` group
    /// (and confirm our own side), the peer may be the both-create "owner" that
    /// kept its own group and confirms ONLY on a group-aware decrypt from us. A
    /// plaintext probe/ack does not count, and we may have no user traffic to
    /// send — so without this the owner stays Pending forever and the 1:1
    /// connection never completes. The marker is `SESSION_CONFIRM_ENCRYPTED`
    /// wrapped in the normal `ENCRYPTED` envelope; the peer consumes it on decrypt
    /// (never surfaced). Mirrors [`Self::send_internal_message`] but encrypts
    /// (data-plane, so NOT signed) and never propagates errors — it is re-sent on
    /// every received Welcome while still adopting, so a lost confirm is retried
    /// in lockstep with the owner's Welcome retransmission.
    pub(super) fn send_session_confirm_encrypted(&mut self, peer_id: &str) {
        let encrypted = match self.encrypt_content_for_recipient(
            peer_id,
            internal_prefixes::SESSION_CONFIRM_ENCRYPTED,
            MessagePriority::High,
        ) {
            Ok(content) => content,
            Err(err) => {
                debug!(
                    peer = %peer_id,
                    error = %err,
                    "Skipped proactive session-confirm (encryption not ready); welcome retry remains"
                );
                return;
            }
        };

        let message =
            match self.create_message(peer_id, encrypted, Some(MessagePriority::High), None) {
                Ok(message) => message,
                Err(err) => {
                    warn!(peer = %peer_id, error = %err, "Failed to build session-confirm message");
                    return;
                }
            };

        if self.deduplicator.is_duplicate(&message.id) {
            return;
        }
        self.deduplicator.mark_seen_local(message.id.clone());

        if self.defer_for_ack_capacity(&message).is_some() {
            return;
        }

        let previous_transport = self.transport_manager.current_transport();
        match self.transport_manager.send(&message) {
            Ok(()) => {
                let current_transport = self.transport_manager.current_transport();
                let _ = self.handle_send_success(&message, current_transport);
                info!(peer = %peer_id, "Sent proactive encrypted session-confirm to owner");
            }
            Err(err) => {
                let current_transport = self.transport_manager.current_transport();
                let _ =
                    self.handle_send_failure(&message, current_transport.or(previous_transport));
                debug!(
                    peer = %peer_id,
                    error = %err,
                    "Proactive session-confirm deferred (will retry with welcome)"
                );
            }
        }
    }

    /// Sends a message via a specific transport type (bypassing DORS).
    pub fn send_message_via_transport(
        &mut self,
        recipient: impl Into<String>,
        content: impl Into<String>,
        priority: Option<MessagePriority>,
        transport: TransportType,
        reply_to_msg: Option<impl Into<String>>,
    ) -> Result<MessageId> {
        self.send_message_with(
            recipient,
            content,
            SendMessageOptions {
                priority,
                reply_to_msg: reply_to_msg.map(Into::into),
                via_transport: Some(transport),
                ..Default::default()
            },
        )
    }

    /// Rejects a recipient token that is not a well-formed [`UserId`].
    ///
    /// Enforced at every outbound boundary so an app-owned placeholder (an
    /// `unresolved:token`, an empty string) cannot become durable protocol
    /// state — an outbox entry or pending-queue record that is retried, stored,
    /// and restored forever against an address no transport can ever resolve.
    pub(crate) fn validate_outbound_recipient(recipient: &str) -> Result<()> {
        UserId::new(recipient)
            .map(|_| ())
            .map_err(|error| Error::InvalidArgument(format!("Invalid recipient user ID: {error}")))
    }

    /// Creates a new message stamped with the configured app id.
    ///
    /// Every engine-originated frame goes through here: control traffic,
    /// key packages, Welcomes, data-sync frames and forwards. Those belong
    /// to the engine, not to an application, so they always carry
    /// [`crate::ProtocolConfig::app_id`]. Only an application's own send
    /// can name another id, through [`Self::create_message_for_app`].
    ///
    /// For the same reason every frame built here carries
    /// [`crate::constants::NO_ALERT_KEY`]: nothing the user wrote is in it,
    /// so the relay must not push "new message" for it. User content is
    /// built through [`Self::create_message_for_app`], which does not mark.
    pub(super) fn create_message(
        &mut self,
        recipient: impl Into<String>,
        content: impl Into<String>,
        priority: Option<MessagePriority>,
        reply_to_msg: Option<MessageId>,
    ) -> Result<Message> {
        let mut message =
            self.create_message_for_app(recipient, content, priority, reply_to_msg, None)?;
        message
            .metadata
            .insert(crate::constants::NO_ALERT_KEY.to_string(), "1".to_string());
        Ok(message)
    }

    /// Validates a per-send app id from the rich send surface.
    ///
    /// Same rules as the configured id and the wire decoder (`AppId::new`),
    /// reported as `InvalidArgument` because it is a call argument, not
    /// configuration.
    pub(super) fn parse_send_app_id(app_id: Option<&str>) -> Result<Option<AppId>> {
        app_id
            .map(AppId::new)
            .transpose()
            .map_err(|e| Error::InvalidArgument(format!("Invalid app_label: {e}")))
    }

    /// A send's label override, from `app_label` or its deprecated alias
    /// `app_id`. Both set to different values is refused rather than one
    /// silently winning, since either could be the one the caller meant.
    pub(super) fn send_app_label<'a>(
        app_label: Option<&'a str>,
        legacy_app_id: Option<&'a str>,
    ) -> Result<Option<&'a str>> {
        match (app_label, legacy_app_id) {
            (Some(label), Some(old)) if label != old => Err(Error::InvalidArgument(format!(
                "app_label {label:?} and app_id {old:?} disagree; app_id is the old name of app_label, set only app_label"
            ))),
            (Some(label), _) => Ok(Some(label)),
            (None, old) => Ok(old),
        }
    }

    /// Like [`Self::create_message`], stamping `app_id` when given and the
    /// configured id otherwise, and without the no-alert marker: this is the
    /// builder for user content, which the relay should push.
    pub(super) fn create_message_for_app(
        &mut self,
        recipient: impl Into<String>,
        content: impl Into<String>,
        priority: Option<MessagePriority>,
        reply_to_msg: Option<MessageId>,
        app_id: Option<AppId>,
    ) -> Result<Message> {
        let sender = UserId::new(&self.local_id)?;
        let recipient = UserId::new(recipient)?;
        let app_id = match app_id {
            Some(app_id) => app_id,
            None => AppId::new(&self.config.app_label)?,
        };

        let clock_value = self.lamport_clock.tick();
        self.persist_lamport_clock();

        let mut builder = Message::builder(sender, recipient, app_id)
            .content(content)
            .priority(priority.unwrap_or(MessagePriority::Medium))
            .ttl(TTL::new(self.config.initial_ttl)?)
            .lamport_clock(clock_value);

        if let Some(reply_to) = reply_to_msg {
            builder = builder.reply_to_msg(reply_to);
        }

        Ok(builder.build())
    }

    // ========================================================================
    // ENCRYPTION
    // ========================================================================

    pub(super) fn encrypt_content_for_recipient(
        &mut self,
        recipient: &str,
        content: &str,
        _priority: MessagePriority,
    ) -> Result<String> {
        let encrypted = self.encrypt_bytes_for_recipient(recipient, content.as_bytes())?;
        self.seal_encrypted_content(recipient, &encrypted)
    }

    /// Bytes-level core of [`Self::encrypt_content_for_recipient`]: initiates
    /// session establishment when a key package is available and encrypts once
    /// the session is confirmed. Text content and media chunk plaintexts share
    /// this path.
    pub(super) fn encrypt_bytes_for_recipient(
        &mut self,
        recipient: &str,
        plaintext: &[u8],
    ) -> Result<EncryptedMessage> {
        // Clone the Arc to avoid borrow issues
        let mls = self.mls_manager.clone().ok_or_else(|| {
            self.emit_mls_session_missing(
                Some(recipient),
                None,
                MlsOperationContext::SessionLookup,
                MlsErrorCategory::NotInitialized,
            );
            Error::MlsNotInitialized
        })?;

        // Fast path: if the session is already confirmed (in-memory cache hit),
        // skip the has_session() storage call — we know the session exists.
        if self.confirmed_sessions.contains(recipient) {
            return self.encrypt_bytes_confirmed_session(&mls, recipient, plaintext);
        }

        // Every caller is a text send, whose message queues behind the
        // Welcome; the session-confirm marker also lands here, but only
        // after adopting a session, so it never creates one.
        self.ensure_session_establishment(&mls, recipient, true)?;

        // Only encrypt if session is confirmed (Welcome processed or successful decrypt).
        // Confirmation truth comes from persisted session state.
        if !self.is_session_confirmed(recipient)? {
            debug!(recipient = %recipient, "Session exists but not confirmed, queuing message");
            return Err(Error::SessionNotReady(self.establishment_state(recipient)?));
        }

        // Encrypt the message
        let encrypted = {
            let manager = mls
                .read()
                .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
            manager
                .encrypt_for_user(recipient, plaintext)
                .map_err(|_| Error::EncryptFailed("encryption operation failed".to_string()))?
        };

        self.emit_mls_encryption_used(recipient);
        Ok(encrypted)
    }

    /// Ensures MLS session establishment with `recipient` has at least been
    /// initiated: when no session exists in storage, imports a stored/pending
    /// key package, creates the session, and sends the Welcome.
    ///
    /// Returns `Ok(())` when a session already exists (possibly unconfirmed —
    /// callers must still gate on `is_session_confirmed`) or when no usable
    /// key package remains (expired). Returns `Err(SessionNotReady)` when no
    /// key package is available, or right after creating a session with
    /// `store_pending` enabled (the session cannot be confirmed yet).
    ///
    /// `user_send` is whether something the user sent prompted this, and so
    /// whether a Welcome it sends may alert (see
    /// [`Self::send_welcome_message`]).
    pub(super) fn ensure_session_establishment(
        &mut self,
        mls: &Arc<RwLock<MlsManager>>,
        recipient: &str,
        user_send: bool,
    ) -> Result<()> {
        // Check for existing session (requires storage I/O via load_group)
        let has_session = {
            let manager = mls
                .read()
                .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
            manager.has_session(recipient)?
        };

        if !has_session {
            // Try loading key package from storage (e.g. after restart) then create session from memory
            self.try_load_key_package_from_storage_into_memory(recipient);
            // Try to create session from stored key package
            // Clone first, only remove after all operations succeed to avoid losing the key package on failure
            if let Some(received_pkg) = self.pending_key_packages.get(recipient).cloned() {
                // Check if key package has expired (using local clock)
                let now_ms = Utc::now().timestamp_millis() as u64;
                if now_ms >= received_pkg.local_expires_at_ms {
                    warn!(recipient = %recipient, "Received key package has expired, discarding");
                    self.pending_key_packages.remove(recipient);
                    self.delete_peer_key_package_from_storage(recipient);
                } else {
                    self.import_pending_key_package(
                        mls,
                        recipient,
                        &received_pkg.key_package_data,
                    )?;

                    // Create session and send welcome message
                    let welcome = {
                        let manager = mls
                            .read()
                            .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
                        manager.create_session(recipient)?
                    };
                    // The handshake starts here, and this is the branch it
                    // usually starts on: with `auto_key_exchange` the peer's
                    // key package has normally arrived already, so the `else`
                    // below never runs and no `session_missing` is raised.
                    // Without this emit the latency percentile would see only
                    // the handshakes that had to wait for a key package.
                    self.emit_mls_session_establishing(
                        recipient,
                        welcome.group_id.as_str(),
                        MlsOperationContext::Welcome,
                    );
                    self.mark_encryption_capable(recipient);

                    // All operations succeeded, now safe to remove the key package
                    self.pending_key_packages.remove(recipient);
                    self.delete_peer_key_package_from_storage(recipient);

                    let group_id = welcome.group_id.as_str().to_string();
                    let is_session = group_id.starts_with("session:");

                    if let Err(err) =
                        self.ensure_session_state_entry(recipient, "session_created_local")
                    {
                        warn!(
                            recipient = %recipient,
                            error = %err,
                            "Failed to persist pending session state"
                        );
                    }

                    let welcome_sent = self.send_welcome_message(recipient, &welcome, user_send)?;

                    debug!(
                        recipient = %recipient,
                        group_id = %group_id,
                        welcome_sent = welcome_sent,
                        "Created MLS session and scheduled welcome lifecycle"
                    );

                    if welcome_sent {
                        debug!(recipient = %recipient, group_id = %group_id, is_session, "Welcome synchronously sent");
                    }

                    // Don't encrypt immediately after creating session.
                    // Queue message until session is confirmed (peer processes our Welcome
                    // and we successfully decrypt their first message, or we receive their Welcome).
                    // This avoids race conditions where both peers create sessions.
                    if self.config.encryption.store_pending {
                        return Err(Error::SessionNotReady(self.establishment_state(recipient)?));
                    }
                }
            } else {
                // No key package available (memory nor storage). A peer
                // reachable only through a relay produces none unprompted, so
                // ask the relays for one it published.
                self.request_nostr_key_package_for(recipient);
                self.emit_mls_session_missing(
                    Some(recipient),
                    None,
                    MlsOperationContext::SessionLookup,
                    MlsErrorCategory::SessionStateMissing,
                );
                return Err(Error::SessionNotReady(self.establishment_state(recipient)?));
            }
        }

        Ok(())
    }

    /// Serializes an [`EncryptedMessage`] into the prefixed string form used
    /// by the text path.
    ///
    /// Recipients that advertised [`MLS_ENVELOPE_COMPACT_V1`] in their key
    /// package (with our own `compact_envelope_enabled` on) get the compact
    /// envelope — `__MLS_ENC__` + base64 of [`EncryptedMessage::to_bytes`] —
    /// roughly 2.7x smaller than the legacy JSON form, whose `ciphertext`
    /// field renders as an integer array. Everyone else gets `__MLS_ENC__` +
    /// JSON, the permanent floor. Receivers sniff the byte after the prefix
    /// (`{` = JSON), so no per-message signaling is needed, and the choice is
    /// per-recipient end-to-end state, valid however the message is later
    /// routed or retried.
    pub(super) fn seal_encrypted_content(
        &self,
        recipient: &str,
        encrypted: &EncryptedMessage,
    ) -> Result<String> {
        if self.config.encryption.compact_envelope_enabled
            && self.peer_compact_envelope.contains(recipient)
        {
            return Ok(format!(
                "{}{}",
                internal_prefixes::ENCRYPTED,
                base64_encode(&encrypted.to_bytes())
            ));
        }
        let serialized =
            serde_json::to_string(encrypted).map_err(|e| Error::Serialization(e.to_string()))?;
        Ok(format!("{}{}", internal_prefixes::ENCRYPTED, serialized))
    }

    /// The sync versions this device advertises.
    ///
    /// Empty unless the data layer is both compiled in and switched on. A
    /// capability advertised with nothing behind it is worse than silence:
    /// the peer starts sending frames and waiting for answers that never
    /// come, and nothing in that exchange looks like an error to either
    /// side.
    pub(crate) fn advertised_data_versions(&self) -> Vec<u8> {
        #[cfg(feature = "data")]
        {
            if self.config.data.enabled {
                return vec![
                    super::types::DATA_SYNC_V1,
                    super::types::DATA_GROUP_V1,
                    super::types::DATA_MEDIA_V1,
                    super::types::DATA_TOMBSTONE_V1,
                    super::types::DATA_INTEREST_V1,
                    super::types::DATA_GROUP_BLOB_V1,
                    super::types::DATA_CUSTODY_V1,
                ];
            }
        }
        Vec::new()
    }

    /// Whether document sync is live toward `recipient`: the layer is
    /// compiled in and enabled here, the peer is not blocked, and they
    /// advertised [`DATA_SYNC_V1`] in their key package.
    ///
    /// Consulted per send rather than cached at session establishment, like
    /// the two capability gates below it: a peer that downgrades stops
    /// receiving frames on their next key package, not at their next
    /// session.
    ///
    /// The block check is here rather than at the call sites because this is
    /// the only gate they share, and because replication is not reached
    /// through a send API: every public send surface checks blocking for
    /// itself, while these frames are triggered by a commit or a discovery.
    /// A blocked peer still holds a live session, so nothing further down
    /// would have refused the frame. Inbound needs no equivalent: the
    /// receive path drops a blocked sender before any dispatch.
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(super) fn data_sync_active(&self, recipient: &str) -> bool {
        #[cfg(feature = "data")]
        {
            self.config.data.enabled
                && self.peer_data_sync.contains(recipient)
                && !self.is_user_blocked(recipient)
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = recipient;
            false
        }
    }

    /// Whether blobs may travel to `recipient`: 1:1 replication is live with
    /// them and they advertised [`DATA_MEDIA_V1`], so they understand the
    /// fetch frames and route a data-purposed media transfer into the data
    /// layer rather than to their user.
    ///
    /// Strictly narrower than [`Self::data_sync_active`] and checked in
    /// addition to it, never instead: every blob exchange is part of a
    /// replication that the first gate already had to allow, and a peer who
    /// stops replicating stops receiving blobs at the same moment.
    ///
    /// [`DATA_MEDIA_V1`]: crate::protocol::types::DATA_MEDIA_V1
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(super) fn data_media_active(&self, recipient: &str) -> bool {
        #[cfg(feature = "data")]
        {
            self.data_sync_active(recipient) && self.peer_data_media.contains(recipient)
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = recipient;
            false
        }
    }

    /// Whether removals may be carried toward `recipient`: 1:1 replication
    /// is live with them and they advertised [`DATA_TOMBSTONE_V1`], so they
    /// read the `gone` field rather than ignoring it.
    ///
    /// Unlike the two gates above it, this one guards traffic rather than
    /// correctness. A peer without the entry ignores the field, keeps its
    /// copy and re-offers it; this device refuses the offer and any blob
    /// behind it against its own floor, so the removal holds here either
    /// way. Sending the field anyway would be harmless and useless, and
    /// leaving it out keeps that exchange as small as it can be.
    ///
    /// [`DATA_TOMBSTONE_V1`]: crate::protocol::types::DATA_TOMBSTONE_V1
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(super) fn data_tombstones_active(&self, recipient: &str) -> bool {
        #[cfg(feature = "data")]
        {
            self.data_sync_active(recipient) && self.peer_data_tombstones.contains(recipient)
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = recipient;
            false
        }
    }

    /// Whether a narrowed interest may be declared toward `recipient`: 1:1
    /// replication is live with them and they advertised
    /// [`DATA_INTEREST_V1`], so they answer inside it rather than ignoring
    /// it.
    ///
    /// A traffic gate, like the one above it. A peer without the entry sends
    /// everything it holds and this device refuses what it did not ask for,
    /// so a narrowed space is narrow either way; what the entry buys is the
    /// bytes never leaving the peer.
    ///
    /// [`DATA_INTEREST_V1`]: crate::protocol::types::DATA_INTEREST_V1
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(super) fn data_interest_active(&self, recipient: &str) -> bool {
        #[cfg(feature = "data")]
        {
            self.data_sync_active(recipient) && self.peer_data_interest.contains(recipient)
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = recipient;
            false
        }
    }

    /// Whether `peer` is known to intercept replication frames inside a
    /// group ([`DATA_GROUP_V1`]), either directly or by an inviter's
    /// attestation.
    ///
    /// Positive knowledge, and the opposite rule to its blob sibling below,
    /// because it answers a different question. This one decides whether a
    /// `__DATA_V1__` frame may be *put in front of* a member: one that does
    /// not intercept them renders the frame to its user as literal text, so
    /// an unknown member closes this and an application is told at the call.
    /// The blob sibling decides whether a member can usefully answer a
    /// question they will certainly receive, where the honest answer to "we
    /// have not heard" is to ask.
    ///
    /// The roster-wide gate is this predicate over every member, which is
    /// not a coincidence to be refactored apart: a directed frame can be
    /// promoted to a roster-wide delivery, so the two must agree about what
    /// a member has to be known to do before a frame reaches them.
    ///
    /// [`DATA_GROUP_V1`]: crate::protocol::types::DATA_GROUP_V1
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(super) fn data_group_frames_known_received(&self, peer: &str) -> bool {
        #[cfg(feature = "data")]
        {
            self.peer_data_group.contains(peer) || self.peer_data_group_attested.contains(peer)
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = peer;
            false
        }
    }

    /// Whether `peer` is *known* not to carry attachment bytes inside a
    /// group.
    ///
    /// Knowledge, never its absence. Members of a group do not exchange key
    /// packages with each other, so "we have not heard" is the ordinary case
    /// and must not read as "they cannot": that would refuse every fetch put
    /// to a member this device has never dealt with directly. An inviter's
    /// attestation fills the gap where there is one.
    ///
    /// [`DATA_GROUP_BLOB_V1`]: crate::protocol::types::DATA_GROUP_BLOB_V1
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(super) fn data_group_blob_known_absent(&self, peer: &str) -> bool {
        #[cfg(feature = "data")]
        {
            // Any direct knowledge of what this peer replicates, not just
            // the first entry. A key package carries the whole list at
            // once, so a peer in one of these sets is one whose
            // advertisement this device has actually read, and the blob
            // entry's absence from it is knowledge rather than silence.
            // Reading entry 1 alone would make a peer known only by a
            // later entry look like one never heard from, and the refusal
            // this predicate exists to make would never fire for them.
            let heard_directly =
                self.peer_data_sync.contains(peer) || self.peer_data_group.contains(peer);
            let attested = self.peer_data_group_blob_attested.contains(peer);
            let carries = self.peer_data_group_blob.contains(peer) || attested;
            (heard_directly || attested) && !carries
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = peer;
            false
        }
    }

    /// Whether rich extras seal for `recipient`: our own kill switch is on
    /// and the peer advertised [`RICH_PAYLOAD_V1`] in their key package.
    pub(super) fn rich_seal_active(&self, recipient: &str) -> bool {
        self.config.encryption.rich_payload_enabled && self.peer_rich_payload.contains(recipient)
    }

    /// Whether rich extras may seal into a group message: our own kill
    /// switch is on and every non-self member is known to parse
    /// [`RICH_PAYLOAD_V1`] — either self-advertised in a directly received
    /// key package (`peer_rich_payload`) or attested by a group inviter on
    /// the Add commit / Welcome (`peer_rich_attested`; members added by
    /// someone else never exchange key packages with us directly). Group
    /// MLS encryption produces a single ciphertext for all members, so one
    /// non-capable or capability-unknown member forces the extras to drop
    /// for the whole group. Conservative by design: an unknown member must
    /// never receive a sealed body their SDK would render as literal
    /// `__RICH_V1__` JSON.
    ///
    /// Attestation is third-party and may be stale or forged by a rogue
    /// admin; the worst case is exactly the degraded display below, never a
    /// leak, and direct contact evicts the attested entry. Best-effort
    /// beyond that: callers pass the `group_mesh.members` fan-out cache,
    /// which trails MLS membership until the add/remove notification
    /// lands. In that window a just-added non-capable member can receive
    /// one sealed body and render it as literal JSON — degraded display,
    /// not a leak (every group member is entitled to the sealed contents).
    pub(crate) fn group_rich_seal_active(&self, members: &[String]) -> bool {
        self.config.encryption.rich_payload_enabled
            && members
                .iter()
                .filter(|m| m.as_str() != self.local_id)
                .all(|m| {
                    self.peer_rich_payload.contains(m.as_str())
                        || self.peer_rich_attested.contains(m.as_str())
                })
    }

    /// Group members (non-self) not known to parse the sealed rich payload
    /// — neither directly advertised nor inviter-attested. These are the
    /// members that hold `group_rich_seal_active` closed; the set absence
    /// cannot distinguish "never heard from" from "known not capable".
    pub(crate) fn group_rich_unknown_members(&self, members: &[String]) -> Vec<String> {
        members
            .iter()
            .filter(|m| {
                m.as_str() != self.local_id
                    && !self.peer_rich_payload.contains(m.as_str())
                    && !self.peer_rich_attested.contains(m.as_str())
            })
            .cloned()
            .collect()
    }

    /// The rich-payload versions we can attest for a peer when inviting it
    /// into (or welcoming it to) a group: [`RICH_PAYLOAD_V1`] when the peer
    /// is known capable (directly or itself attested — attestation chains
    /// transitively, which is how knowledge reaches members several adds
    /// removed from any direct exchange), `None` when unknown. `None` is
    /// deliberately not a downgrade signal: absence of knowledge must never
    /// evict what another member learned first-hand.
    pub(crate) fn attestable_rich_versions(&self, peer_id: &str) -> Option<Vec<u8>> {
        (self.peer_rich_payload.contains(peer_id) || self.peer_rich_attested.contains(peer_id))
            .then(|| vec![RICH_PAYLOAD_V1])
    }

    /// Whether documents may replicate into a group: the layer is enabled
    /// here and every non-self member is known to intercept group sync
    /// frames — either self-advertised in a directly received key package
    /// (`peer_data_group`) or attested by a group inviter on the Add commit
    /// / Welcome (`peer_data_group_attested`).
    ///
    /// All-members rather than per-member, and that is not a convenience.
    /// Group MLS encryption produces one ciphertext for everyone, so a
    /// frame sent for the capable members is also delivered to the rest;
    /// one member that cannot intercept it renders it to its user as
    /// literal `__DATA_V1__` text. The gate is therefore closed by a single
    /// unknown member, which is the same conservatism
    /// [`Self::group_rich_seal_active`] applies to sealed rich bodies, for
    /// the same reason and with a worse symptom if skipped.
    ///
    /// Blocking is deliberately not consulted here. A blocked *peer* is a
    /// 1:1 relationship; a group send is one ciphertext to a roster, and
    /// dropping the whole group's replication because one member is blocked
    /// would be a surprising amount of collateral. The 1:1 gate keeps its
    /// block check because there the recipient and the relationship are the
    /// same thing.
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(crate) fn group_data_sync_active(&self, members: &[String]) -> bool {
        #[cfg(feature = "data")]
        {
            self.config.data.enabled
                && members
                    .iter()
                    .filter(|m| m.as_str() != self.local_id)
                    .all(|m| self.data_group_frames_known_received(m.as_str()))
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = members;
            false
        }
    }

    /// Group members (non-self) not known to intercept group sync frames.
    ///
    /// These are the members holding [`Self::group_data_sync_active`]
    /// closed. Handed to [`Self::backfill_group_rich_capabilities`], whose
    /// probe is capability-agnostic: it sends our key package so the peer's
    /// reply teaches us everything they advertise at once.
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(crate) fn group_data_unknown_members(&self, members: &[String]) -> Vec<String> {
        #[cfg(feature = "data")]
        {
            members
                .iter()
                .filter(|m| {
                    m.as_str() != self.local_id
                        && !self.peer_data_group.contains(m.as_str())
                        && !self.peer_data_group_attested.contains(m.as_str())
                })
                .cloned()
                .collect()
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = members;
            Vec::new()
        }
    }

    /// The group replication entries this device attests for itself: in a
    /// Welcome it sends as the inviter, and in a device link request
    /// (ADR 0042), where the issuer has not yet heard from it.
    ///
    /// Attests the entry itself, not merely that some data version is
    /// advertised. The two coincide today because one switch produces both,
    /// but claiming [`DATA_GROUP_V1`] for a build that does not intercept
    /// group frames is the single error that puts `__DATA_V1__` in front of
    /// a user as text, and a self-attestation is the one place the claim
    /// cannot be corrected by a direct exchange. Read off the same list
    /// every peer is told, so a self-attestation can never claim more than
    /// this device advertises. Entry 2 is what makes the attestation usable
    /// at all; the blob entry rides beside it and is read independently.
    ///
    /// [`DATA_GROUP_V1`]: crate::protocol::types::DATA_GROUP_V1
    pub(crate) fn self_attested_data_versions(&self) -> Option<Vec<u8>> {
        use super::types::{DATA_GROUP_BLOB_V1, DATA_GROUP_V1};
        let advertised = self.advertised_data_versions();
        advertised.contains(&DATA_GROUP_V1).then(|| {
            let mut versions = vec![DATA_GROUP_V1];
            if advertised.contains(&DATA_GROUP_BLOB_V1) {
                versions.push(DATA_GROUP_BLOB_V1);
            }
            versions
        })
    }

    /// The sync versions we can attest for a peer when inviting it into (or
    /// welcoming it to) a group.
    ///
    /// [`DATA_GROUP_V1`] when the peer is known group-capable, directly or
    /// itself attested — attestation chains transitively, which is how
    /// knowledge reaches members several adds removed from any direct
    /// exchange. `None` when unknown, and `None` is deliberately not a
    /// downgrade signal: absence of knowledge must never evict what another
    /// member learned first-hand.
    ///
    /// [`DATA_GROUP_V1`]: crate::protocol::types::DATA_GROUP_V1
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(crate) fn attestable_data_versions(&self, peer_id: &str) -> Option<Vec<u8>> {
        #[cfg(feature = "data")]
        {
            // Every group-relevant entry this device knows about the peer,
            // rather than the one it used to be. An inviter is the only
            // source a member has for another member, so anything it leaves
            // out is something nobody else can supply.
            let mut versions = Vec::new();
            if self.peer_data_group.contains(peer_id)
                || self.peer_data_group_attested.contains(peer_id)
            {
                versions.push(super::types::DATA_GROUP_V1);
            }
            if self.peer_data_group_blob.contains(peer_id)
                || self.peer_data_group_blob_attested.contains(peer_id)
            {
                versions.push(super::types::DATA_GROUP_BLOB_V1);
            }
            // Entry 2 is what makes a member reachable at all, so an
            // attestation without it says nothing usable and is not sent.
            versions
                .first()
                .is_some_and(|first| *first == super::types::DATA_GROUP_V1)
                .then_some(versions)
        }
        #[cfg(not(feature = "data"))]
        {
            let _ = peer_id;
            None
        }
    }

    /// Best-effort capability backfill for group members whose rich support
    /// is unknown (pre-attestation groups, or an attestation chain broken by
    /// an old-SDK inviter): send them our key package so their
    /// `auto_key_exchange` reply teaches us theirs. Guarded by
    /// `key_package_sent_to`, so repeated gate-failing group sends don't
    /// re-probe the same peer (the only repeat is
    /// `rearm_key_package_for_peer`, on its doubling backoff); a peer that
    /// never replies is either
    /// unreachable, old-SDK, or opted out — all of which correctly leave
    /// the gate closed.
    pub(crate) fn backfill_group_rich_capabilities(&mut self, unknown_members: &[String]) {
        for member in unknown_members {
            if self.key_package_sent_to.contains_key(member.as_str()) {
                continue;
            }
            if let Err(e) = self.send_key_package_to(member, false) {
                debug!(
                    member = %member,
                    error = %e,
                    "Rich-capability backfill key package deferred (peer unreachable)"
                );
            }
        }
    }

    /// Wraps plaintext content and rich extras into the sealed
    /// `__RICH_V1__`-prefixed JSON body ([`RichPayloadV1`]). Callers must
    /// only invoke this on a path that MLS-encrypts the result — the sealed
    /// body is the sole carrier for reply context and media secrets and must
    /// never leave as cleartext.
    ///
    /// The outer `content_type` hint is always copied into the body (not
    /// just when non-Text) so the receiver can treat the sealed copy as
    /// authoritative and a relay cannot rewrite the hint in either
    /// direction on a rich message.
    pub(crate) fn seal_rich_payload(
        content: &str,
        extras: &RichSendExtras,
        content_type: ContentType,
    ) -> Result<String> {
        let payload = RichPayloadV1 {
            text: content.to_string(),
            reply_context: extras.reply_context.clone(),
            media_metadata: extras.media_metadata.clone(),
            forward_info: extras.forward_info.clone(),
            content_type: Some(content_type),
        };
        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        Ok(format!("{}{}", internal_prefixes::RICH_V1, serialized))
    }

    /// Encrypts a plaintext for a recipient whose session is known to be
    /// confirmed (in-memory cache hit). Uses `encrypt_for_existing_session` to
    /// skip both the external `has_session()` and the internal one inside
    /// `encrypt_for_user`, reducing storage I/O from 2 round-trips to 1
    /// (`load_group` for encrypt).
    ///
    /// Only evicts the cache on `SessionNotFound` (session deleted externally).
    /// Transient errors (crypto, storage I/O) propagate without cache eviction
    /// so the fast path is preserved for the next attempt.
    pub(super) fn encrypt_bytes_confirmed_session(
        &mut self,
        mls: &Arc<RwLock<MlsManager>>,
        recipient: &str,
        plaintext: &[u8],
    ) -> Result<EncryptedMessage> {
        let encrypt_result = {
            let manager = mls
                .read()
                .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
            manager.encrypt_for_existing_session(recipient, plaintext)
        };

        let encrypted = match encrypt_result {
            Ok(enc) => enc,
            Err(offline_protocol_mls::MlsError::SessionNotFound(_)) => {
                // Session was deleted externally — evict stale cache entry and
                // return SessionNotReady so the send pipeline can queue the
                // message (when store_pending is enabled) rather than dropping it.
                warn!(
                    recipient = %recipient,
                    "Confirmed session missing from MLS storage, evicting cache"
                );
                self.confirmed_sessions.remove(recipient);
                let state = self
                    .establishment_state(recipient)
                    .unwrap_or(crate::EstablishmentState::NoKeyPackage);
                return Err(Error::SessionNotReady(state));
            }
            Err(e) => {
                // Transient error (crypto, storage I/O, etc.) — do NOT evict
                // cache, the session likely still exists.
                return Err(Error::EncryptFailed(format!(
                    "encryption operation failed: {}",
                    e
                )));
            }
        };

        self.emit_mls_encryption_used(recipient);
        Ok(encrypted)
    }

    pub(super) fn encrypt_content_for_recipient_strict(
        &mut self,
        recipient: &str,
        content: &str,
    ) -> Result<String> {
        let encrypted = self.encrypt_bytes_for_recipient_strict(recipient, content.as_bytes())?;
        self.seal_encrypted_content(recipient, &encrypted)
    }

    /// Bytes-level core of [`Self::encrypt_content_for_recipient_strict`]:
    /// requires an existing confirmed session and never initiates
    /// establishment.
    pub(super) fn encrypt_bytes_for_recipient_strict(
        &mut self,
        recipient: &str,
        plaintext: &[u8],
    ) -> Result<EncryptedMessage> {
        let mls = self.mls_manager.clone().ok_or_else(|| {
            self.emit_mls_session_missing(
                Some(recipient),
                None,
                MlsOperationContext::SessionLookup,
                MlsErrorCategory::NotInitialized,
            );
            Error::MlsNotInitialized
        })?;

        // Fast path: if session is confirmed (in-memory cache), skip has_session() I/O
        if self.confirmed_sessions.contains(recipient) {
            return self.encrypt_bytes_confirmed_session(&mls, recipient, plaintext);
        }

        let has_session = {
            let manager = mls
                .read()
                .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
            manager.has_session(recipient)?
        };

        if !has_session {
            self.try_load_key_package_from_storage_into_memory(recipient);
            let now_ms = Utc::now().timestamp_millis() as u64;
            let has_valid_key_package = match self.pending_key_packages.get(recipient) {
                Some(pkg) if now_ms < pkg.local_expires_at_ms => true,
                Some(_) => {
                    self.pending_key_packages.remove(recipient);
                    self.delete_peer_key_package_from_storage(recipient);
                    false
                }
                None => false,
            };

            if has_valid_key_package {
                return Err(Error::SessionNotReady(self.establishment_state(recipient)?));
            }

            self.emit_mls_session_missing(
                Some(recipient),
                None,
                MlsOperationContext::SessionLookup,
                MlsErrorCategory::SessionStateMissing,
            );
            return Err(Error::SessionNotReady(self.establishment_state(recipient)?));
        }

        if !self.is_session_confirmed(recipient)? {
            return Err(Error::SessionNotReady(self.establishment_state(recipient)?));
        }

        let encrypted = {
            let manager = mls
                .read()
                .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
            manager
                .encrypt_for_user(recipient, plaintext)
                .map_err(|_| Error::EncryptFailed("encryption operation failed".to_string()))?
        };

        self.emit_mls_encryption_used(recipient);
        Ok(encrypted)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_outbound_content(
        &mut self,
        recipient: &str,
        content: &str,
        priority: MessagePriority,
        reply_to_msg_id: Option<MessageId>,
        forwarded_from: Option<ForwardInfo>,
        content_type: ContentType,
        media_metadata: Option<MediaMetadata>,
        rich: Option<&RichSendExtras>,
        app_id: Option<&AppId>,
        expires_at_ms: Option<i64>,
        provenance: Option<PendingProvenance>,
        reconciliation_reason: &'static str,
    ) -> Result<OutboundSendPreparation> {
        if self.should_auto_encrypt() {
            // Rich extras travel only inside the sealed body: seal for a
            // capable recipient, drop for everyone else — never cleartext.
            // The decision is made here, at actual-send time; a message
            // queued behind session establishment stores the raw extras and
            // re-evaluates capability at flush (the key package that
            // confirms the session may be the one that advertised it).
            let rich_extras = rich.filter(|extras| extras.is_any());
            let sealed_body;
            let outbound: &str = match rich_extras {
                Some(extras) if self.rich_seal_active(recipient) => {
                    sealed_body = Self::seal_rich_payload(content, extras, content_type)?;
                    &sealed_body
                }
                Some(_) => {
                    debug!(
                        recipient = %recipient,
                        "Recipient lacks sealed rich payload capability, dropping rich extras"
                    );
                    content
                }
                // No rich extras, but a non-Text content_type toward a
                // capable recipient still seals a hint-only body: the outer
                // hint is relay-writable, and restamping it FileChunk gets
                // the decrypted message ACKed and then dropped by the
                // file-transfer manager — worse than a plain relay drop,
                // which at least fails the ACK and retries. Only when
                // nothing rides outer (`forwarded_from`/`media_metadata`
                // both absent): fresh forwards thread their attribution and
                // media metadata through `rich` above, so this outer-only
                // shape survives solely in messages queued by an older build
                // (persisted `PendingMessage`s with no `rich`), where the
                // receiver's wholesale sealed-body restore would wipe the
                // outer copies a hint-only seal can't replicate. Bare Text
                // seals nothing: no hint to protect, and the unsealed form
                // keeps the plaintext floor maximal.
                None if content_type != ContentType::Text
                    && forwarded_from.is_none()
                    && media_metadata.is_none()
                    && self.rich_seal_active(recipient) =>
                {
                    sealed_body =
                        Self::seal_rich_payload(content, &RichSendExtras::default(), content_type)?;
                    &sealed_body
                }
                None => content,
            };
            if self.config.encryption.require_encryption {
                match self.encrypt_content_for_recipient_strict(recipient, outbound) {
                    Ok(encrypted) => return Ok(OutboundSendPreparation::Ready(encrypted)),
                    Err(Error::SessionNotReady(_)) if self.config.encryption.store_pending => {
                        // Session not ready but store_pending is enabled — queue
                        // the message so it gets encrypted and sent once the
                        // session is confirmed, rather than dropping it.
                        //
                        // Kick establishment first (import a stored key package,
                        // create the session, send the Welcome), matching the
                        // non-strict and media paths: without this a peer whose
                        // key package arrived but whose arrival-time
                        // auto-establish failed would stall until the peer
                        // initiates. SessionNotReady from the kick is the
                        // expected "created, awaiting confirmation" outcome;
                        // the message queues regardless.
                        if let Some(mls) = self.mls_manager.clone() {
                            match self.ensure_session_establishment(&mls, recipient, true) {
                                Ok(()) | Err(Error::SessionNotReady(_)) => {}
                                Err(err) => {
                                    warn!(
                                        recipient = %recipient,
                                        error = %err,
                                        "Session establishment kick failed; message queued anyway"
                                    );
                                }
                            }
                        }
                        let queued_id = self.queue_message_for_session_establishment(
                            recipient,
                            content,
                            priority,
                            reply_to_msg_id,
                            forwarded_from,
                            content_type,
                            media_metadata,
                            rich_extras.cloned(),
                            app_id,
                            expires_at_ms,
                            provenance,
                            reconciliation_reason,
                        )?;
                        return Ok(OutboundSendPreparation::Queued(queued_id));
                    }
                    Err(e) => return Err(e),
                }
            }

            match self.encrypt_content_for_recipient(recipient, outbound, priority) {
                Ok(encrypted) => Ok(OutboundSendPreparation::Ready(encrypted)),
                Err(Error::SessionNotReady(state)) => {
                    if !self.config.encryption.store_pending {
                        return Err(Error::SessionNotReady(state));
                    }

                    let queued_id = self.queue_message_for_session_establishment(
                        recipient,
                        content,
                        priority,
                        reply_to_msg_id,
                        forwarded_from,
                        content_type,
                        media_metadata,
                        rich_extras.cloned(),
                        app_id,
                        expires_at_ms,
                        provenance,
                        reconciliation_reason,
                    )?;
                    Ok(OutboundSendPreparation::Queued(queued_id))
                }
                Err(e) => Err(e),
            }
        } else if self.config.encryption.require_encryption {
            Err(Error::EncryptFailed(
                "MLS encryption is required (the default) but MLS is not initialized — \
                 call initialize_mls() with secure and protocol-state storage, or explicitly opt out with \
                 require_encryption=false to send plaintext"
                    .to_string(),
            ))
        } else {
            // Explicit opt-out: require_encryption=false with encryption
            // disabled or MLS uninitialized. The message leaves as plaintext;
            // surface that loudly (once per peer) instead of a debug log.
            // Rich extras are dropped here unconditionally — they only ever
            // travel inside the sealed body, never as cleartext.
            if rich.is_some_and(|extras| extras.is_any()) {
                debug!(
                    recipient = %recipient,
                    "Plaintext send path, dropping rich extras (sealed-only)"
                );
            }
            self.warn_plaintext_send(recipient);
            Ok(OutboundSendPreparation::Ready(content.to_string()))
        }
    }

    // ========================================================================
    // PENDING / FLUSH
    // ========================================================================

    /// Enforces [`MAX_MESSAGE_CONTENT_BYTES`] on application-supplied content.
    ///
    /// Enforced at the public send boundary rather than at transmit time,
    /// because a message that has to wait for MLS session establishment is
    /// queued — in memory and on disk — long before it ever reaches the
    /// transport's own size check. Without this cap a handful of very large
    /// sends could exhaust mobile memory and protocol-state storage while
    /// still satisfying the pending queue's entry-count limits.
    ///
    /// Applies to the plaintext the app hands us. MLS ciphertext, base64, and
    /// the JSON wire envelope expand it further, which is why the cap sits
    /// well under the transport's 1 MiB ceiling: everything accepted here can
    /// actually be delivered.
    ///
    /// Deliberately *not* applied to the group surface: a group send has no
    /// durable pre-session queue behind it (there is no per-recipient MLS
    /// session to wait on), so it is bounded by the transport alone — the
    /// documented "no send-side limit" behavior that
    /// `test_group_mls_send_large_content_no_send_side_limit` pins.
    pub(crate) fn check_content_size(content: &str) -> Result<()> {
        if content.len() > MAX_MESSAGE_CONTENT_BYTES {
            return Err(Error::InvalidArgument(format!(
                "Message content too large: {} bytes (max {}); use send_media for large payloads",
                content.len(),
                MAX_MESSAGE_CONTENT_BYTES
            )));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_message_for_session_establishment(
        &mut self,
        recipient: &str,
        content: &str,
        priority: MessagePriority,
        reply_to_msg_id: Option<MessageId>,
        forwarded_from: Option<ForwardInfo>,
        content_type: ContentType,
        media_metadata: Option<MediaMetadata>,
        rich: Option<RichSendExtras>,
        app_id: Option<&AppId>,
        expires_at_ms: Option<i64>,
        provenance: Option<PendingProvenance>,
        reconciliation_reason: &'static str,
    ) -> Result<MessageId> {
        // Fresh sends mint an ID without ticking the Lamport clock — the
        // real tick happens when flush_pending_messages re-sends after the
        // session is established. A flush-time re-queue passes the id the
        // caller already holds so Deferred/Sent/Delivered stay correlatable,
        // and the timestamp it first entered the queue so the absolute
        // pending lifetime is not renewed by the round trip.
        let (message_id, first_queued_at) = match provenance {
            Some(provenance) => (provenance.message_id, provenance.first_queued_at),
            None => (MessageId::default(), None),
        };

        debug!(
            recipient = %recipient,
            message_id = %message_id,
            "Message queued pending session establishment"
        );
        self.queue_pending_message_at(
            recipient,
            content,
            priority,
            message_id.clone(),
            reply_to_msg_id,
            forwarded_from,
            content_type,
            media_metadata,
            rich,
            app_id.map(|id| id.as_str().to_string()),
            expires_at_ms,
            first_queued_at.unwrap_or_else(Utc::now),
        );
        self.kick_pending_session_reconciliation(reconciliation_reason);
        if self.has_terminal_welcome_failure(recipient) {
            self.abort_pending_session_for_peer(
                recipient,
                crate::events::WelcomeReasonCode::RetryExhausted,
            );
            return Err(Error::Other(format!(
                "Welcome delivery failed for {}",
                recipient
            )));
        }

        Ok(message_id)
    }

    /// Queues a message with a specific message ID for later sending when
    /// session is established, starting a fresh pending lifetime.
    ///
    /// A re-queue must go through [`Self::queue_pending_message_at`] with the
    /// entry's original timestamp instead — which is why production code always
    /// calls that one directly (through
    /// `queue_message_for_session_establishment`, where the distinction is
    /// made) and this convenience exists only for tests.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_pending_message(
        &mut self,
        recipient: &str,
        content: &str,
        priority: MessagePriority,
        message_id: MessageId,
        reply_to_msg: Option<MessageId>,
        forwarded_from: Option<ForwardInfo>,
        content_type: ContentType,
        media_metadata: Option<MediaMetadata>,
        rich: Option<RichSendExtras>,
    ) {
        self.queue_pending_message_at(
            recipient,
            content,
            priority,
            message_id,
            reply_to_msg,
            forwarded_from,
            content_type,
            media_metadata,
            rich,
            None,
            None,
            Utc::now(),
        );
    }

    /// Queues a message with an explicit first-queued timestamp.
    ///
    /// `queued_at` is the instant the message *first* entered the pending
    /// queue, which is what `pending_message_max_lifetime_ms` is measured from.
    /// Re-queueing an entry (a flush that found the session still unavailable)
    /// must pass the original value: stamping `now()` there would hand the
    /// message a fresh window on every failed reconciliation, so a message
    /// could outlive an "absolute" lifetime indefinitely.
    ///
    /// Admission is bounded on two axes — entry count and serialized bytes,
    /// per peer and globally — because message content is
    /// application-supplied and a count alone bounds neither memory nor
    /// durable storage. Both axes evict oldest-first and settle each evicted
    /// message as failed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn queue_pending_message_at(
        &mut self,
        recipient: &str,
        content: &str,
        priority: MessagePriority,
        message_id: MessageId,
        reply_to_msg: Option<MessageId>,
        forwarded_from: Option<ForwardInfo>,
        content_type: ContentType,
        media_metadata: Option<MediaMetadata>,
        rich: Option<RichSendExtras>,
        app_id: Option<String>,
        expires_at_ms: Option<i64>,
        queued_at: DateTime<Utc>,
    ) {
        let message_id_str = message_id.as_str().to_string();
        let mut pending = PendingMessage {
            content: content.to_string(),
            priority,
            message_id,
            reply_to_msg,
            forwarded_from,
            content_type,
            media_metadata,
            rich,
            app_id,
            expires_at_ms,
            queued_at,
            serialized_bytes: 0,
        };
        pending.measure();
        let incoming_bytes = pending.serialized_bytes;
        if let Some(at) = expires_at_ms {
            self.note_message_expiry(at);
        }

        let mut evicted = Vec::new();

        while self
            .pending_encrypted_messages
            .get(recipient)
            .is_some_and(|messages| messages.len() >= MAX_PENDING_MESSAGES_PER_PEER)
        {
            if let Some(message) = self.evict_pending_message_at(recipient, 0) {
                evicted.push(message);
            } else {
                break;
            }
        }

        // The running totals are decremented as entries are evicted rather
        // than recomputed each turn, so a queue at capacity does not make
        // admission quadratic.
        let mut peer_bytes = self.pending_message_bytes_for(recipient);
        while peer_bytes.saturating_add(incoming_bytes) > MAX_PENDING_MESSAGE_BYTES_PER_PEER {
            let Some(message) = self.evict_pending_message_at(recipient, 0) else {
                break;
            };
            peer_bytes = peer_bytes.saturating_sub(message.serialized_bytes);
            evicted.push(message);
        }

        while self.total_pending_message_count() >= MAX_PENDING_MESSAGES_GLOBAL {
            let Some((_, message)) = self.evict_oldest_pending_message() else {
                break;
            };
            evicted.push(message);
        }

        let mut global_bytes = self.total_pending_message_bytes();
        while global_bytes.saturating_add(incoming_bytes) > MAX_PENDING_MESSAGE_BYTES_GLOBAL {
            let Some((_, message)) = self.evict_oldest_pending_message() else {
                break;
            };
            global_bytes = global_bytes.saturating_sub(message.serialized_bytes);
            evicted.push(message);
        }

        // Push to in-memory queue first, then persist (the in-memory queue
        // is the source of truth; storage is a crash-recovery backup).
        //
        // One record per message, so this writes the incoming entry and nothing
        // else — the queue it joins is already on disk, entry by entry, and the
        // entries the caps just evicted are deleted by id rather than rewritten
        // around. Which recipients were touched no longer matters.
        self.pending_encrypted_messages
            .entry(recipient.to_string())
            .or_default()
            .push(pending);
        self.note_pending_message_expiry(queued_at);

        if let Some(queued) = self
            .pending_encrypted_messages
            .get(recipient)
            .and_then(|messages| messages.last())
        {
            self.persist_pending_message(recipient, queued);
        }

        for message in evicted {
            self.delete_pending_message_from_storage(&message.message_id);
            self.emit_event(Event::message_failed(
                message.message_id,
                "Pending session queue capacity exceeded",
                0,
            ));
        }

        debug!(recipient = %recipient, message_id = %message_id_str, "Queued message pending session establishment");
    }

    pub(super) fn total_pending_message_count(&self) -> usize {
        self.pending_encrypted_messages.values().map(Vec::len).sum()
    }

    /// Total serialized footprint of the pending-session queue across all
    /// peers. Summing precomputed per-entry sizes, so this stays a cheap
    /// integer walk rather than re-serializing the queue.
    pub(super) fn total_pending_message_bytes(&self) -> usize {
        self.pending_encrypted_messages
            .values()
            .flatten()
            .map(|message| message.serialized_bytes)
            .sum()
    }

    /// Serialized footprint of one peer's pending-session queue.
    pub(super) fn pending_message_bytes_for(&self, recipient: &str) -> usize {
        self.pending_encrypted_messages
            .get(recipient)
            .map(|messages| {
                messages
                    .iter()
                    .map(|message| message.serialized_bytes)
                    .sum()
            })
            .unwrap_or(0)
    }

    fn evict_pending_message_at(
        &mut self,
        recipient: &str,
        index: usize,
    ) -> Option<PendingMessage> {
        let (message, remove_recipient) = {
            let messages = self.pending_encrypted_messages.get_mut(recipient)?;
            if index >= messages.len() {
                return None;
            }
            let message = messages.remove(index);
            (message, messages.is_empty())
        };
        if remove_recipient {
            self.pending_encrypted_messages.remove(recipient);
        }
        Some(message)
    }

    pub(super) fn evict_oldest_pending_message(&mut self) -> Option<(String, PendingMessage)> {
        let (recipient, index) = self
            .pending_encrypted_messages
            .iter()
            .flat_map(|(recipient, messages)| {
                messages
                    .iter()
                    .enumerate()
                    .map(move |(index, message)| (recipient, index, message))
            })
            .min_by(|left, right| {
                left.2
                    .queued_at
                    .cmp(&right.2.queued_at)
                    .then_with(|| left.2.message_id.as_str().cmp(&right.2.message_id.as_str()))
            })
            .map(|(recipient, index, _)| (recipient.clone(), index))?;
        let message = self.evict_pending_message_at(&recipient, index)?;
        Some((recipient, message))
    }

    /// Drops a recipient's whole queue from memory *and* from storage, settling
    /// every dropped entry as `MessageFailed`.
    ///
    /// The storage half is a delete per entry rather than one whole-queue
    /// delete, which is the cost side of keying records by message id. Callers
    /// are the paths where every queued message for a peer becomes undeliverable
    /// at once — blocking, an aborted session.
    ///
    /// Settlement happens *here* rather than in the callers on purpose. The
    /// caller holds ids handed to the app by `send_message*` at queue time, so
    /// a silent drop leaves the app waiting forever on ids that will never
    /// resolve — the same contract the blocked-recipient branch of
    /// [`Self::flush_pending_messages`] and the pending-expiry pass already
    /// honour. Returning the messages for the caller to settle is what let all
    /// three call sites discard them instead, so there is nothing to discard
    /// any more.
    pub(super) fn drop_pending_queue_for_peer(
        &mut self,
        recipient: &str,
        reason: &'static str,
    ) -> usize {
        let messages = self
            .pending_encrypted_messages
            .remove(recipient)
            .unwrap_or_default();
        self.delete_pending_messages_from_storage(messages.iter().map(|m| &m.message_id));
        for message in &messages {
            self.emit_event(Event::message_failed(message.message_id.clone(), reason, 0));
        }
        self.recompute_next_pending_message_expiry();
        messages.len()
    }

    fn pending_message_expiry(queued_at: DateTime<Utc>, lifetime_ms: u64) -> Option<DateTime<Utc>> {
        let lifetime_ms = i64::try_from(lifetime_ms).ok()?;
        queued_at.checked_add_signed(chrono::Duration::milliseconds(lifetime_ms))
    }

    fn note_pending_message_expiry(&mut self, queued_at: DateTime<Utc>) {
        let Some(expiry) = Self::pending_message_expiry(
            queued_at,
            self.config
                .reliability
                .retry
                .pending_message_max_lifetime_ms,
        ) else {
            return;
        };
        self.next_pending_message_expiry = Some(
            self.next_pending_message_expiry
                .map_or(expiry, |current| current.min(expiry)),
        );
    }

    pub(super) fn recompute_next_pending_message_expiry(&mut self) {
        let lifetime_ms = self
            .config
            .reliability
            .retry
            .pending_message_max_lifetime_ms;
        self.next_pending_message_expiry = self
            .pending_encrypted_messages
            .values()
            .flat_map(|messages| messages.iter())
            .filter_map(|message| Self::pending_message_expiry(message.queued_at, lifetime_ms))
            .min();
    }

    /// Flushes pending messages for a recipient after session is established.
    ///
    /// Every message flushes through one unified path — prepare (re-making
    /// the seal-or-drop decision for rich extras against the recipient's
    /// *current* capability; the key package that confirmed this session may
    /// have advertised it), create, restore outer fields, then dispatch —
    /// and keeps the `message_id` the caller received from `send_message*`
    /// at queue time (no event fires on queueing — the returned id is the
    /// correlation anchor), so that id matches the eventual
    /// `MessageSent`/`MessageDelivered`/`MessageFailed`. A re-queue (session
    /// flapped back to not-ready) keeps the id too.
    pub(super) fn flush_pending_messages(&mut self, recipient: &str) -> Result<()> {
        self.expire_due_messages();
        if let Some(pending) = self.pending_encrypted_messages.remove(recipient) {
            // Blocking is bidirectional (we neither receive from nor send
            // to): a recipient blocked after messages were queued drops the
            // queue outright — retrying would fail with UserBlocked forever.
            if self.is_user_blocked(recipient) {
                info!(
                    recipient = %recipient,
                    count = pending.len(),
                    "Dropping pending messages for blocked recipient"
                );
                // The caller holds these ids (returned by `send_message*`
                // at queue time) — settle each one so the app isn't left
                // waiting on ids that will never resolve.
                for msg in &pending {
                    self.delete_pending_message_from_storage(&msg.message_id);
                    self.emit_event(Event::message_failed(
                        msg.message_id.clone(),
                        "Recipient blocked",
                        0,
                    ));
                }
                return Ok(());
            }

            info!(recipient = %recipient, count = pending.len(), "Flushing pending messages");
            let original_order: Vec<String> =
                pending.iter().map(|m| m.message_id.as_str()).collect();
            let mut remaining = Vec::new();
            let now = Utc::now();
            let lifetime_ms = self
                .config
                .reliability
                .retry
                .pending_message_max_lifetime_ms;

            for msg in pending {
                // The absolute pending lifetime is enforced here as well as in
                // the expiry pass, because that pass is bounded per tick
                // (`MAX_PENDING_EXPIRIES_PER_PASS`) — a restore can hand this
                // flush entries already past their deadline, and dispatching
                // one would settle it `MessageSent` after the lifetime promised
                // `message_failed`. Back into `remaining` instead: the entry
                // keeps its record, and the next expiry pass settles and
                // deletes it as a pair.
                if lifetime_expired(now, msg.queued_at, lifetime_ms) {
                    remaining.push(msg);
                    continue;
                }

                // With stable ids the deduplicator now guards against a
                // double flush (e.g. a stale storage snapshot restored after
                // the message already went out): a dedup hit means this id
                // was dispatched before — drop it, don't retry forever.
                if self.deduplicator.is_duplicate(&msg.message_id) {
                    if self.deduplicator.is_exact() {
                        // Exact mode: the hit is authoritative — this id was
                        // already dispatched and (barring an internal error
                        // after the transport accepted it) settled then via
                        // MessageSent or MessageDeferred; re-dispatching
                        // would duplicate on the wire.
                        debug!(
                            message_id = %msg.message_id,
                            "Pending message already dispatched (dedup hit), dropping"
                        );
                    } else {
                        // Bloom mode: the hit may be a false positive for a
                        // message that never went out, and dispatching anyway
                        // would error-loop on the same filter. Settle loudly
                        // so the app can resend under a fresh id instead of
                        // losing the message silently.
                        warn!(
                            message_id = %msg.message_id,
                            "Pending message dropped on probabilistic dedup hit"
                        );
                        self.emit_event(Event::message_failed(
                            msg.message_id.clone(),
                            "Duplicate suppressed at flush (probabilistic dedup; possible false positive)",
                            0,
                        ));
                    }
                    // Leaves the queue for good either way, so its record goes
                    // with it. Only the entries that end up back in `remaining`
                    // below keep theirs — those were never deleted, and their
                    // contents have not changed, so re-queuing them costs no
                    // write at all.
                    self.delete_pending_message_from_storage(&msg.message_id);
                    continue;
                }

                // Validated at admission and sealed at rest, so a failure
                // here means a corrupted record. Sending under the configured
                // id beats re-queueing an entry that can never flush.
                let flush_app_id = match Self::parse_send_app_id(msg.app_id.as_deref()) {
                    Ok(app_id) => app_id,
                    Err(e) => {
                        warn!(message_id = %msg.message_id, error = %e, "Pending message app id unreadable, using the configured id");
                        None
                    }
                };

                let final_content = match self.prepare_outbound_content(
                    recipient,
                    &msg.content,
                    msg.priority,
                    msg.reply_to_msg.clone(),
                    msg.forwarded_from.clone(),
                    msg.content_type,
                    msg.media_metadata.clone(),
                    msg.rich.as_ref(),
                    flush_app_id.as_ref(),
                    msg.expires_at_ms,
                    Some(PendingProvenance::requeued(&msg)),
                    "flush_pending",
                ) {
                    Ok(OutboundSendPreparation::Ready(c)) => c,
                    Ok(OutboundSendPreparation::Queued(message_id)) => {
                        // Re-queued for later (session still not ready),
                        // keeping the original id.
                        debug!(message_id = %message_id, "Pending message re-queued");
                        continue;
                    }
                    Err(e) => {
                        warn!(message_id = %msg.message_id, error = %e, "Failed to prepare pending message");
                        remaining.push(msg);
                        continue;
                    }
                };

                let message = match self.create_message_for_app(
                    recipient,
                    final_content,
                    Some(msg.priority),
                    msg.reply_to_msg.clone(),
                    flush_app_id,
                ) {
                    Ok(mut message) => {
                        // Restore outer fields: forward attribution and its
                        // media_metadata ride outer as the fallback for
                        // non-capable recipients (secrets stripped at the
                        // wire); when `msg.rich` sealed above, the receiver's
                        // sealed-body restore overwrites these wholesale.
                        // Plain sends store None for both — their rich
                        // copies are sealed or dropped by prepare above.
                        message.forwarded_from = msg.forwarded_from.clone();
                        message.content_type = msg.content_type;
                        message.media_metadata = msg.media_metadata.clone();
                        message.id = msg.message_id.clone();
                        if let Some(at) = msg.expires_at_ms {
                            self.stamp_expiry(&mut message, at);
                        }
                        message
                    }
                    Err(e) => {
                        warn!(message_id = %msg.message_id, error = %e, "Failed to create pending message");
                        remaining.push(msg);
                        continue;
                    }
                };

                // Tier 2 provenance: a flushed pending message that sealed
                // carries its plaintext forward so later resends re-seal against
                // the peer's current session (see `send_message_with`).
                if message.content.starts_with(internal_prefixes::ENCRYPTED) {
                    self.stage_outbox_reseal(
                        &message.id,
                        recipient,
                        OutboxReseal {
                            content: msg.content.clone(),
                            priority: msg.priority,
                            reply_to_msg: msg.reply_to_msg.clone(),
                            forwarded_from: msg.forwarded_from.clone(),
                            content_type: msg.content_type,
                            media_metadata: msg.media_metadata.clone(),
                            rich: msg.rich.clone(),
                            seal_mark: None,
                        },
                    );
                }

                match self.dispatch_prepared_message(message) {
                    Ok(id) => {
                        debug!(message_id = %id, "Sent pending message");
                        // Handed off to the outbox, which persists its own
                        // record under the same id — so the pending copy has to
                        // go, or a restart would restore and re-flush it.
                        self.delete_pending_message_from_storage(&id);
                    }
                    Err(e) => {
                        warn!(message_id = %msg.message_id, error = %e, "Failed to send pending message");
                        remaining.push(msg);
                    }
                }
            }

            // Messages that re-queued above re-inserted themselves into the
            // map (and rewrote their own record) — merge failures in without
            // clobbering the entry. Nothing to clear when neither survives: each
            // entry that left the queue already took its own record with it.
            if remaining.is_empty() {
                return Ok(());
            }
            if self.has_terminal_welcome_failure(recipient) {
                // A prepare failure above came from a terminal Welcome
                // failure: abort_pending_session_for_peer already cleared
                // the queue and its storage and settled the peer with
                // secure_session_failed — re-inserting `remaining` would
                // resurrect messages the abort just settled, on every
                // future flush, forever.
                //
                // The abort could only delete the records of entries still in
                // the map, and this flush took the queue out of it at the top,
                // so these records are still on disk and have to go here or the
                // next launch restores exactly what the abort settled.
                debug!(
                    recipient = %recipient,
                    count = remaining.len(),
                    "Dropping flush failures for aborted pending session"
                );
                for msg in &remaining {
                    self.delete_pending_message_from_storage(&msg.message_id);
                }
            } else {
                // Every other path into `pending_encrypted_messages` notes the
                // entry's deadline. This one is a *re*-insertion of entries the
                // queue already held, so today the cached minimum is still
                // correct without it — but only because nothing recomputes that
                // cache while a flush is in progress. Noting them keeps
                // "`next_pending_message_expiry` is never later than the true
                // minimum" an invariant of the code rather than of the call
                // graph: if it ever broke, these entries would stop being
                // scanned and would never expire, silently, on the one queue the
                // absolute pending lifetime exists to bound.
                let merged_deadlines: Vec<DateTime<Utc>> =
                    remaining.iter().map(|m| m.queued_at).collect();
                // The sender-chosen expiries have a cached minimum of their
                // own, with the same rule.
                let merged_expiries: Vec<i64> =
                    remaining.iter().filter_map(|m| m.expires_at_ms).collect();
                let queue = self
                    .pending_encrypted_messages
                    .entry(recipient.to_string())
                    .or_default();
                queue.extend(remaining);
                // A failure that preceded a mid-flush re-queue would land
                // behind it — restore the original queue order (stable
                // sort; every id here came from this flush's queue).
                queue.sort_by_key(|m| {
                    original_order
                        .iter()
                        .position(|id| *id == m.message_id.as_str())
                        .unwrap_or(usize::MAX)
                });
                for queued_at in merged_deadlines {
                    self.note_pending_message_expiry(queued_at);
                }
                for at in merged_expiries {
                    self.note_message_expiry(at);
                }
                // No write: these entries never left the queue durably. Their
                // records were written at enqueue, were not deleted above, and
                // their contents have not changed — only their position in the
                // in-memory queue, which the restore ordering rebuilds from
                // `queued_at` rather than from storage order.
            }
        }
        Ok(())
    }

    pub(super) fn flush_restored_confirmed_pending_messages(&mut self) {
        let recipients: Vec<String> = self.pending_encrypted_messages.keys().cloned().collect();

        for recipient in recipients {
            match self.is_session_confirmed(&recipient) {
                Ok(true) => {
                    if let Err(err) = self.flush_pending_messages(&recipient) {
                        warn!(
                            recipient = %recipient,
                            error = %err,
                            "Failed to flush restored pending messages for confirmed session"
                        );
                    }
                }
                Ok(false) => {}
                Err(err) => {
                    warn!(
                        recipient = %recipient,
                        error = %err,
                        "Failed to read session confirmation state while restoring pending messages"
                    );
                }
            }
        }
    }

    // ========================================================================
    // MEDIA
    // ========================================================================

    /// Sends a media attachment (image, video, audio, file, etc.) to a recipient.
    ///
    /// The file data is chunked and each chunk is sent as an individual message
    /// with `content_type: FileChunk`. The first chunk carries the full
    /// `MediaMetadata` so the receiver can display a preview before all chunks
    /// arrive. Individual chunk messages require ACKs and participate in retry
    /// logic so delivery is tracked and recoverable per chunk. `MediaSent` is
    /// emitted only after all chunks are ACKed.
    ///
    /// # Encryption
    ///
    /// With auto-encryption active (encryption enabled and MLS initialized),
    /// chunk bytes — and the chunk-0 media metadata and original content type —
    /// travel inside MLS ciphertext, using the same session the text path uses.
    /// The session must already be confirmed: media is never queued pending
    /// establishment and never falls back to plaintext. When the session is
    /// not ready this returns [`Error::SessionNotReady`] (after kicking
    /// establishment if a key package is available); retry after the
    /// `secure_session_established` event. When encryption is required but MLS
    /// is not initialized this returns [`Error::EncryptFailed`]. Plaintext
    /// chunks are sent only when auto-encryption is inactive AND
    /// `require_encryption` was explicitly set to `false` (it defaults to
    /// `true`): the explicit encryption opt-out, or encryption enabled but
    /// MLS never initialized (matching the text path). Every plaintext
    /// transfer emits a
    /// [`crate::events::SecurityWarningCode::PlaintextSend`] warning, once
    /// per peer.
    ///
    /// Returns a `file_id` that can be used to track progress or cancel.
    pub fn send_media(
        &mut self,
        recipient: impl Into<String>,
        file_data: Vec<u8>,
        file_name: impl Into<String>,
        content_type: ContentType,
        media_metadata: Option<MediaMetadata>,
    ) -> Result<String> {
        self.send_media_with(
            recipient,
            file_data,
            file_name,
            content_type,
            MediaSendOptions {
                media_metadata,
                ..Default::default()
            },
        )
    }

    /// Sends a media attachment with rich options: the chunk-0 media
    /// metadata (as on [`Self::send_media`]), plus caption, reply threading,
    /// quoted-reply context, forward attribution, and an optional
    /// caller-supplied `file_id`.
    ///
    /// The rich fields only ever travel inside the MLS-sealed chunk-0
    /// plaintext (under the v2 media envelope), and only toward recipients
    /// whose key package advertised `rich_versions` support (gated by
    /// `EncryptionConfig::rich_payload_enabled`). Toward anyone else —
    /// including every plaintext (encryption opt-out) transfer — they are
    /// silently dropped, never sent cleartext.
    ///
    /// Returns `InvalidArgument` for an unparsable `reply_to_msg`, rich
    /// extras whose serialized size exceeds 32 KiB, or a `file_id` that is
    /// empty, over the wire field bound, or already carried by an active
    /// outbound transfer. Encryption preconditions match
    /// [`Self::send_media`].
    pub fn send_media_with(
        &mut self,
        recipient: impl Into<String>,
        file_data: Vec<u8>,
        file_name: impl Into<String>,
        content_type: ContentType,
        options: MediaSendOptions,
    ) -> Result<String> {
        // The public surface never carries a data purpose. Every transfer
        // reachable from an application is a transfer for its user, and the
        // one argument that could change that is not in `MediaSendOptions`
        // and must never be added to it: a caller able to mark a send as
        // data-purposed could feed bytes of its choosing to a peer's
        // document engine while that peer's user saw nothing arrive.
        self.send_media_inner(recipient, file_data, file_name, content_type, options, None)
    }

    /// The body of [`Self::send_media_with`], plus the one argument the
    /// public surface may not supply.
    ///
    /// `data_purpose` marks a transfer as belonging to the replicated-
    /// document layer. It is `pub(crate)` and reached only from the data
    /// layer's own send seams.
    #[cfg_attr(not(feature = "data"), allow(dead_code))]
    pub(crate) fn send_media_inner(
        &mut self,
        recipient: impl Into<String>,
        file_data: Vec<u8>,
        file_name: impl Into<String>,
        content_type: ContentType,
        options: MediaSendOptions,
        data_purpose: Option<crate::media_envelope::DataPurpose>,
    ) -> Result<String> {
        {
            let state = lock_shared_state(&self.shared_state)?;
            if state.state != ProtocolState::Running {
                return Err(Error::NotStarted);
            }
        }

        let recipient_str: String = recipient.into();
        let file_name_str: String = file_name.into();
        let media_metadata = options.media_metadata;
        Self::validate_outbound_recipient(&recipient_str)?;
        // Before any transfer state exists, like the recipient check.
        #[allow(deprecated)]
        let legacy_app_id = options.app_id.as_deref();
        let app_id = Self::parse_send_app_id(Self::send_app_label(
            options.app_label.as_deref(),
            legacy_app_id,
        )?)?;

        // Validate the reply id like send_message_with does — a malformed id
        // fails the call instead of riding sealed to the receiver.
        if let Some(reply_to) = options.reply_to_msg.as_deref() {
            MessageId::from_str(reply_to)
                .map_err(|e| Error::InvalidArgument(format!("Invalid reply_to_msg: {}", e)))?;
        }

        let rich_extras = MediaRichExtras {
            caption: options.caption,
            reply_to_msg: options.reply_to_msg,
            reply_context: options.reply_context,
            forward_info: options.forward_info,
        };
        // Same boundary cap as send_message_with: an oversized quote or
        // caption would inflate the sealed chunk-0 plaintext into heavy
        // fragmentation. Enforced before the capability gate so the caller
        // hears about it even when the extras would be dropped.
        if rich_extras.is_any() {
            let extras_len = serde_json::to_vec(&rich_extras)
                .map_err(|e| Error::Serialization(e.to_string()))?
                .len();
            if extras_len > MAX_RICH_EXTRAS_BYTES {
                return Err(Error::InvalidArgument(format!(
                    "Rich extras too large: {} bytes serialized (max {})",
                    extras_len, MAX_RICH_EXTRAS_BYTES
                )));
            }
        }

        if let Some(file_id) = options.file_id.as_deref() {
            if file_id.is_empty() || file_id.len() > FileChunk::MAX_STRING_FIELD_LEN {
                return Err(Error::InvalidArgument(format!(
                    "file_id length must be 1..={} bytes",
                    FileChunk::MAX_STRING_FIELD_LEN
                )));
            }
            if self.outbound_media_transfers.contains_key(file_id) {
                return Err(Error::InvalidArgument(format!(
                    "file_id {} already has an active outbound transfer",
                    file_id
                )));
            }
            // A restored descriptor under this file_id means this send is
            // the app answering MediaResendRequired: it must target the
            // original recipient (a redirect would consume the descriptor
            // and orphan the interrupted transfer's resend forever) and
            // re-supply the original bytes — the receiver may already hold
            // chunks of the interrupted attempt, and a silent content swap
            // under the same id would fail its integrity check at best.
            if let Some(descriptor) = self.restored_media_descriptors.get(file_id) {
                if descriptor.recipient != recipient_str {
                    return Err(Error::InvalidArgument(format!(
                        "file_id {} belongs to an interrupted transfer to a different recipient",
                        file_id
                    )));
                }
                use sha2::{Digest, Sha256};
                let resupplied_checksum = format!("{:x}", Sha256::digest(&file_data));
                if resupplied_checksum != descriptor.file_checksum {
                    return Err(Error::InvalidArgument(format!(
                        "file_id {} resend bytes do not match the interrupted transfer's checksum",
                        file_id
                    )));
                }
            }
        }

        // Prevent sending media to blocked users. Blocking is bidirectional:
        // we neither receive from nor send to a blocked peer.
        if self.is_user_blocked(&recipient_str) {
            return Err(Error::UserBlocked(recipient_str));
        }

        // A data-purposed transfer goes only to a peer that said it routes
        // one into its document layer. Toward anybody else the bytes would
        // be handed to a person as a downloaded file, so this refuses rather
        // than degrading: there is no useful weaker form of this send.
        if data_purpose.is_some() && !self.data_media_active(&recipient_str) {
            return Err(Error::InvalidArgument(format!(
                "peer {recipient_str} did not advertise attachment carriage"
            )));
        }

        // And only where it can be sealed. The marking exists nowhere but
        // inside the encrypted chunk-0 plaintext, so a transfer leaving by
        // the plaintext opt-out path arrives stripped of it: the receiver
        // has no way to know what the bytes are and hands its user a
        // downloaded file named by a hash, which is the outcome the whole
        // marking exists to prevent. Refused rather than degraded, for the
        // same reason the capability gate above refuses.
        if data_purpose.is_some() && !self.should_auto_encrypt() {
            return Err(Error::EncryptFailed(
                "a document-layer transfer cannot be sent unsealed: its marking travels \
                 inside the encrypted chunk, and a receiver would surface the bytes to its \
                 user as an ordinary file"
                    .to_string(),
            ));
        }

        // SEC-H1: media rides the same MLS session machinery as text. With
        // auto-encryption active the session must already be confirmed —
        // files are too large for the pending-message queue, so media is
        // never queued pending establishment and never falls back to
        // plaintext. Callers should retry after `secure_session_established`.
        if self.should_auto_encrypt() {
            if !self.is_session_confirmed(&recipient_str)? {
                // Kick session establishment exactly like the text path
                // (import a stored key package, create the session, send the
                // Welcome), then report not-ready: the session cannot be
                // confirmed synchronously, so callers retry after
                // `secure_session_established`.
                if let Some(mls) = self.mls_manager.clone() {
                    // A document-layer transfer is the SDK's own: the
                    // Welcome it opens must not alert.
                    self.ensure_session_establishment(
                        &mls,
                        &recipient_str,
                        data_purpose.is_none(),
                    )?;
                }
                return Err(Error::SessionNotReady(
                    self.establishment_state(&recipient_str)?,
                ));
            }

            // Encrypted chunks share the recipient's session ratchet with
            // text, and the receiver keeps out-of-order message keys for a
            // bounded number of generations — cap concurrent transfers so
            // the combined in-flight windows cannot push a delayed chunk
            // beyond that tolerance and permanently stall it.
            use crate::constants::{
                MAX_CONCURRENT_INTERNAL_MEDIA_TRANSFERS_PER_PEER,
                MAX_CONCURRENT_MEDIA_TRANSFERS_PER_PEER,
            };
            let active_transfers = self
                .outbound_media_transfers
                .values()
                .filter(|transfer| transfer.recipient == recipient_str)
                .count();
            if active_transfers >= MAX_CONCURRENT_MEDIA_TRANSFERS_PER_PEER {
                return Err(Error::MediaTransferLimit(recipient_str));
            }

            // An SDK-internal transfer takes at most one of those slots.
            // The cap above bounds the ratchet gap and so cannot be raised
            // for our own traffic; what is left is to leave the application
            // a slot it can account for. The in-flight dedup stops a second
            // copy of one transfer, not two different ones, and two
            // different ones are ordinary here: a document snapshot and an
            // answered blob request are separate errands to the same peer.
            // Filling both slots with them fails the app's own send with a
            // limit whose cause it cannot see, because what holds the slots
            // is invisible to it by design.
            if data_purpose.is_some() {
                let internal_transfers = self
                    .outbound_media_transfers
                    .values()
                    .filter(|transfer| {
                        transfer.recipient == recipient_str && transfer.data_purpose.is_some()
                    })
                    .count();
                if internal_transfers >= MAX_CONCURRENT_INTERNAL_MEDIA_TRANSFERS_PER_PEER {
                    return Err(Error::MediaTransferLimit(recipient_str));
                }
            }
        } else if self.config.encryption.require_encryption {
            return Err(Error::EncryptFailed(
                "MLS encryption is required (the default) but MLS is not initialized — \
                 call initialize_mls() with secure and protocol-state storage, or explicitly opt out with \
                 require_encryption=false to send plaintext media"
                    .to_string(),
            ));
        } else {
            // Explicit opt-out: the whole transfer leaves as legacy plaintext
            // chunks. Warn once per peer, not per chunk.
            self.warn_plaintext_send(&recipient_str);
        }

        // Rich extras seal only toward recipients that advertised the rich
        // payload, and only on the encrypted path; everyone else — including
        // every plaintext (opt-out) transfer — gets the plain transfer.
        // Dropped here, never sent cleartext.
        let rich_extras = if !rich_extras.is_any() {
            None
        } else if self.should_auto_encrypt() && self.rich_seal_active(&recipient_str) {
            Some(rich_extras)
        } else {
            debug!(
                recipient = %recipient_str,
                "Dropping rich media extras: recipient did not advertise sealed rich payload support"
            );
            None
        };

        let file_id = options
            .file_id
            .unwrap_or_else(|| format!("file_{}", MessageId::new().as_str()));
        let pinned_transport = self.select_media_transport(&recipient_str)?;

        let (chunk_size, window_size) = match pinned_transport {
            TransportType::BLE => {
                use crate::constants::{CHUNK_SIZE_BLE, MEDIA_WINDOW_SIZE_BLE};
                (CHUNK_SIZE_BLE, MEDIA_WINDOW_SIZE_BLE)
            }
            TransportType::Internet => {
                use crate::constants::{CHUNK_SIZE_INTERNET, MEDIA_WINDOW_SIZE_INTERNET};
                (CHUNK_SIZE_INTERNET, MEDIA_WINDOW_SIZE_INTERNET)
            }
            TransportType::WiFiDirect => {
                use crate::constants::{CHUNK_SIZE_PEER_STREAM, MEDIA_WINDOW_SIZE_PEER_STREAM};
                (CHUNK_SIZE_PEER_STREAM, MEDIA_WINDOW_SIZE_PEER_STREAM)
            }
            TransportType::Reticulum => {
                // Reticulum is low-bandwidth (LoRa); use BLE-like chunk sizes.
                use crate::constants::{CHUNK_SIZE_BLE, MEDIA_WINDOW_SIZE_BLE};
                (CHUNK_SIZE_BLE, MEDIA_WINDOW_SIZE_BLE)
            }
            TransportType::Nostr => {
                // Nostr relays have decent bandwidth; use Internet-like chunk sizes.
                use crate::constants::{CHUNK_SIZE_INTERNET, MEDIA_WINDOW_SIZE_INTERNET};
                (CHUNK_SIZE_INTERNET, MEDIA_WINDOW_SIZE_INTERNET)
            }
        };
        let chunks = self.file_transfer_manager.chunk_file(
            file_id.clone(),
            file_name_str,
            file_data,
            Some(chunk_size),
        )?;

        let total_chunks = chunks.len() as u32;
        self.outbound_media_transfers.insert(
            file_id.clone(),
            OutboundMediaTransfer {
                content_type,
                recipient: recipient_str.clone(),
                pinned_transport,
                total_chunks,
                delivered_chunks: HashSet::new(),
                last_updated_at: Instant::now(),
                media_metadata: media_metadata.clone(),
                rich_extras: rich_extras.clone(),
                data_purpose: data_purpose.clone(),
                app_id: app_id.clone(),
            },
        );

        // Persist the crash-recovery descriptor (no chunk bytes) so a
        // restart mid-transfer can tell the app to re-initiate via
        // MediaResendRequired. A same-file_id resend consumes the restored
        // copy here — its checksum was validated at the boundary above.
        if let Some(first_chunk) = chunks.first() {
            let descriptor = MediaTransferDescriptor {
                file_id: file_id.clone(),
                recipient: recipient_str.clone(),
                file_name: first_chunk.file_name.clone(),
                file_size: first_chunk.file_size,
                file_checksum: first_chunk.file_checksum.clone(),
                content_type,
                queued_at: Utc::now(),
                data_purpose: data_purpose.clone(),
                app_id: app_id.as_ref().map(|id| id.as_str().to_string()),
            };
            self.restored_media_descriptors.remove(&file_id);
            self.persist_media_descriptor(&descriptor);
        }

        let mut window_state = OutboundTransferState::new(chunks, window_size);
        let initial_batch = window_state.next_chunks_to_send();
        self.outbound_media_windows
            .insert(file_id.clone(), window_state);

        // A data-purposed transfer is invisible to the application on this
        // side too. The receiver's user must not be shown a download they did
        // not start; the sender's must not be shown an upload they did not
        // make, and `MediaSent` for one would put a file in a conversation.
        if data_purpose.is_none() {
            let state = lock_shared_state(&self.shared_state)?;
            state.emit_event(Event::file_progress(file_id.clone(), 0, total_chunks));
            drop(state);
        }

        self.send_media_chunk_batch(
            &file_id,
            initial_batch,
            &recipient_str,
            pinned_transport,
            content_type,
            media_metadata.as_ref(),
            rich_extras.as_ref(),
            data_purpose.as_ref(),
            app_id.as_ref(),
        )?;

        Ok(file_id)
    }

    /// Sends a batch of file chunks, wiring each into the outbox and media tracking.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn send_media_chunk_batch(
        &mut self,
        file_id: &str,
        chunks: Vec<FileChunk>,
        recipient: &str,
        pinned_transport: TransportType,
        content_type: ContentType,
        media_metadata: Option<&MediaMetadata>,
        rich_extras: Option<&MediaRichExtras>,
        data_purpose: Option<&crate::media_envelope::DataPurpose>,
        app_id: Option<&AppId>,
    ) -> Result<()> {
        for chunk in chunks {
            let chunk_index = chunk.chunk_index;

            let meta_for_chunk = if chunk_index == 0 {
                media_metadata.cloned()
            } else {
                None
            };

            // SEC-H1: with auto-encryption active, chunk bytes AND the chunk-0
            // metadata (file name, preview thumbnail, original content type)
            // travel inside the MLS ciphertext — the wire Message carries none
            // of them. The plaintext fields are only populated when
            // auto-encryption is inactive. Rich extras (caption, reply,
            // forward) exist only on this sealed path, chunk 0 only; their
            // presence bumps the envelope to v2 so a pre-rich receiver
            // rejects cleanly instead of misparsing.
            let (binary_payload, wire_metadata, wire_original_ct) = if self.should_auto_encrypt() {
                let inner = MediaChunkPlaintext {
                    chunk_bytes: chunk.to_bytes(),
                    media_metadata: meta_for_chunk,
                    original_content_type: (chunk_index == 0).then_some(content_type),
                    rich_extras: if chunk_index == 0 {
                        rich_extras.cloned()
                    } else {
                        None
                    },
                    data_purpose: if chunk_index == 0 {
                        data_purpose.cloned()
                    } else {
                        None
                    },
                };
                let envelope_version = inner.envelope_version();
                let sealed = inner
                    .encode()
                    .map_err(Error::Serialization)
                    .and_then(|plaintext| {
                        self.encrypt_bytes_for_recipient_strict(recipient, &plaintext)
                    });
                let encrypted = match sealed {
                    Ok(encrypted) => encrypted,
                    Err(err) => {
                        // The chunks this batch popped from the window are
                        // marked in-flight with no outbox entry — nothing
                        // would ever ACK or retry them, so the transfer can
                        // only wedge while holding a per-peer transfer slot.
                        // Encryption failure is not per-chunk transient:
                        // abort the whole transfer loudly.
                        self.abort_outbound_media_transfer(file_id, "chunk encryption failed");
                        return Err(err);
                    }
                };
                (
                    encode_media_envelope(&encrypted, envelope_version),
                    None,
                    false,
                )
            } else {
                (chunk.to_bytes(), meta_for_chunk, chunk_index == 0)
            };

            let mut message = self.create_media_message(
                recipient,
                String::new(),
                ContentType::FileChunk,
                wire_metadata,
                app_id.cloned(),
            )?;
            message.binary_content = Some(binary_payload);

            if wire_original_ct {
                use crate::constants::ORIGINAL_CONTENT_TYPE_KEY;
                message.metadata.insert(
                    ORIGINAL_CONTENT_TYPE_KEY.to_string(),
                    content_type.to_string(),
                );
            }
            // A document-layer transfer is the SDK's own traffic, like the
            // `__DATA_V1__` frames beside it. The purpose rides sealed in
            // chunk 0 only, so every chunk is marked here, where it is known.
            if data_purpose.is_some() {
                message
                    .metadata
                    .insert(crate::constants::NO_ALERT_KEY.to_string(), "1".to_string());
            }
            self.outbound_media_chunks
                .insert(message.id.clone(), (file_id.to_string(), chunk_index));

            let previous_transport = self.transport_manager.current_transport();
            // A chunk held for a slot is sent by the retry queue, pinned to
            // the same carrier; the transfer's window counts it as in flight.
            let send_result = if self.defer_for_ack_capacity(&message).is_some() {
                None
            } else {
                Some(
                    self.transport_manager
                        .send_via_transport(&message, pinned_transport),
                )
            };
            let current_transport = Some(pinned_transport);

            match send_result {
                None => {}
                Some(Ok(())) => {
                    self.handle_send_success(&message, current_transport)?;
                    self.emit_transport_switch_event(previous_transport, current_transport)?;
                }
                Some(Err(err)) => {
                    let _ = self
                        .handle_send_failure(&message, current_transport.or(previous_transport))?;
                    // send_via_transport does not record retry failures internally.
                    self.transport_manager
                        .record_retry_failure(pinned_transport);
                    warn!(
                        file_id = %file_id,
                        chunk_index = chunk_index,
                        transport = ?pinned_transport,
                        error = %err,
                        "File chunk send failed, message deferred"
                    );
                }
            }
            if !self.outbound_media_transfers.contains_key(file_id) {
                return Err(Error::Other(format!(
                    "Media transfer {} could not be scheduled for reliable delivery",
                    file_id
                )));
            }
        }
        Ok(())
    }

    /// Pumps all active windowed media transfers, sending the next batch of
    /// chunks for any transfer whose window has capacity (previous chunks ACKed).
    /// Should be called from the periodic tick/poll loop.
    pub(super) fn pump_media_transfers(&mut self) {
        let file_ids: Vec<String> = self.outbound_media_windows.keys().cloned().collect();

        for file_id in file_ids {
            let transfer = match self.outbound_media_transfers.get(&file_id) {
                Some(t) => t.clone(),
                None => {
                    self.outbound_media_windows.remove(&file_id);
                    continue;
                }
            };

            let window = match self.outbound_media_windows.get_mut(&file_id) {
                Some(w) => w,
                None => continue,
            };

            if !window.has_capacity() {
                continue;
            }

            let batch = window.next_chunks_to_send();
            if batch.is_empty() {
                continue;
            }

            if let Err(err) = self.send_media_chunk_batch(
                &file_id,
                batch,
                &transfer.recipient,
                transfer.pinned_transport,
                transfer.content_type,
                transfer.media_metadata.as_ref(),
                transfer.rich_extras.as_ref(),
                transfer.data_purpose.as_ref(),
                transfer.app_id.as_ref(),
            ) {
                warn!(
                    file_id = %file_id,
                    error = %err,
                    "Failed to pump media transfer chunks"
                );
            }
        }
    }

    /// Creates a message carrying media content (file chunks, etc.).
    ///
    /// Like `create_message` but sets `content_type`, `media_metadata`, marks
    /// the message as internet-preferred via metadata, and requires per-chunk ACKs.
    pub(super) fn create_media_message(
        &mut self,
        recipient: &str,
        content: impl Into<String>,
        content_type: ContentType,
        media_metadata: Option<MediaMetadata>,
        app_id: Option<AppId>,
    ) -> Result<Message> {
        use crate::constants::{TRANSPORT_PREFERENCE_INTERNET, TRANSPORT_PREFERENCE_KEY};

        let sender = UserId::new(&self.local_id)?;
        let recipient = UserId::new(recipient)?;
        let app_id = match app_id {
            Some(app_id) => app_id,
            None => AppId::new(&self.config.app_label)?,
        };

        let clock_value = self.lamport_clock.tick();
        self.persist_lamport_clock();

        let mut builder = Message::builder(sender, recipient, app_id)
            .content(content)
            .content_type(content_type)
            .priority(MessagePriority::Medium)
            .ttl(TTL::new(self.config.initial_ttl)?)
            .lamport_clock(clock_value)
            .metadata(TRANSPORT_PREFERENCE_KEY, TRANSPORT_PREFERENCE_INTERNET)
            .requires_ack(true);

        if let Some(meta) = media_metadata {
            builder = builder.media_metadata(meta);
        }

        Ok(builder.build())
    }

    // ========================================================================
    // OUTBOX
    // ========================================================================

    /// Whether a full outbox may give up `entry` to make room.
    ///
    /// Never a message awaiting its acknowledgement: it is on the wire, and
    /// under load on a live link evicting it turned every new send into the
    /// failure of a frame already sent, whose acknowledgement then settled
    /// nothing.
    ///
    /// A message the per-peer window holds has not been sent, so it may go,
    /// but last in its recipient's line ([`Self::eviction_order_key`]). It was
    /// once never evictable on a live link, and then one slow peer whose held
    /// line filled the outbox made every send to every other recipient a
    /// refusal.
    fn outbox_entry_evictable(&self, id: &MessageId, entry: &OutboxEntry) -> bool {
        !(entry.message.requires_ack && self.ack_manager.is_waiting_for_ack(id))
    }

    /// Each message the per-peer window holds for a recipient this device
    /// has a live mesh link to, with its place in that recipient's line
    /// (0 is the front, the next to be sent).
    fn held_line_positions(&self) -> HashMap<MessageId, usize> {
        self.window_held
            .iter()
            .filter(|(recipient, _)| {
                self.transport_manager
                    .mesh_transport_for(recipient)
                    .is_some()
            })
            .flat_map(|(_, held)| held.iter().cloned().enumerate().map(|(at, id)| (id, at)))
            .collect()
    }

    /// Orders the evictable entries of one recipient: lower goes first.
    ///
    /// Held messages for a live peer go first, from the back of the line,
    /// so what survives is the front, the part about to be sent, and the
    /// conversation stays contiguous. Their place in the line decides, not a
    /// timestamp: a burst is held within one millisecond. Everything else
    /// goes oldest first: a message to an unreachable peer that has waited
    /// longest is the least likely to land.
    fn eviction_order_key(held: &HashMap<MessageId, usize>, entry: &OutboxEntry) -> (u8, i64) {
        match held.get(&entry.message.id) {
            Some(&at) => (0, -(at as i64)),
            None => (1, entry.first_sent_at.timestamp_millis()),
        }
    }

    /// Evicts one entry from a full outbox, choosing from the recipient with
    /// the largest backlog, oldest first, and only entries
    /// [`Self::outbox_entry_evictable`] allows. With `newcomer` set, an
    /// app send is asking: only a recipient with a strictly larger backlog
    /// than the newcomer's own may pay, so a message never displaces another
    /// to the same recipient and a tie refuses the newcomer. Returns whether
    /// an entry was evicted.
    ///
    /// The failure this replaces: the outbox evicted the least recently sent
    /// entry to admit any new one, whatever either was. In run 5 of the
    /// 2026-10-19 volume test a ten-minute outage failed about 2,500 queued
    /// messages per phone this way, each one so that a newer message to the
    /// same unreachable peer could take its slot.
    pub(super) fn make_outbox_room(&mut self, newcomer: Option<&Message>) -> bool {
        let mut backlog: HashMap<&str, usize> = HashMap::new();
        for entry in self.outbox.values() {
            *backlog.entry(entry.message.recipient.as_str()).or_default() += 1;
        }
        let floor = newcomer.map(|message| {
            (
                message.recipient.as_str(),
                backlog
                    .get(message.recipient.as_str())
                    .copied()
                    .unwrap_or(0),
            )
        });
        let held = self.held_line_positions();
        let victim = self
            .outbox
            .iter()
            .filter(|(id, entry)| {
                let recipient = entry.message.recipient.as_str();
                let heavier = match floor {
                    Some((own, own_count)) => {
                        recipient != own && backlog.get(recipient).copied().unwrap_or(0) > own_count
                    }
                    None => true,
                };
                heavier && self.outbox_entry_evictable(id, entry)
            })
            .min_by(|(_, left), (_, right)| {
                let left_backlog = backlog
                    .get(left.message.recipient.as_str())
                    .copied()
                    .unwrap_or(0);
                let right_backlog = backlog
                    .get(right.message.recipient.as_str())
                    .copied()
                    .unwrap_or(0);
                right_backlog
                    .cmp(&left_backlog)
                    .then_with(|| {
                        Self::eviction_order_key(&held, left)
                            .cmp(&Self::eviction_order_key(&held, right))
                    })
                    .then_with(|| left.message.id.as_str().cmp(&right.message.id.as_str()))
            })
            .map(|(id, _)| id.clone());
        let Some(victim) = victim else {
            if newcomer.is_none() {
                // Every entry is being delivered, so the outbox runs over
                // its cap by internal frames until acknowledgements free
                // room. Bounded by the pending-acknowledgement table.
                warn!(
                    entries = self.outbox.len(),
                    "Outbox full of messages in delivery; admitting an internal frame over the cap"
                );
            }
            return false;
        };
        // Retired, not just removed: the retry and flush paths re-create a
        // missing entry before resending, so a retry entry left behind would
        // bring the message back.
        let (attempt_count, app_send) = self
            .retire_undeliverable_message(&victim, "outbox eviction")
            .map_or((0, false), |entry| (entry.attempt_count, entry.app_send));
        self.emit_outbox_capacity_failure(&victim, attempt_count, app_send);
        true
    }

    /// The terminal events a message dropped for outbox capacity owes the
    /// app: `message_failed`, and for a connection request its typed
    /// undeliverable event. Shared by eviction and by a refused send.
    ///
    /// `app_send` decides whether the failure reaches telemetry; see
    /// [`Self::emit_settlement`].
    fn emit_outbox_capacity_failure(
        &mut self,
        message_id: &MessageId,
        attempt_count: u32,
        app_send: bool,
    ) {
        self.emit_settlement(
            Event::message_failed(
                message_id.clone(),
                "Outbox capacity exceeded",
                attempt_count,
            ),
            app_send,
        );
        if let Some(recipient) = self.take_undeliverable_connection_request(message_id) {
            warn!(
                recipient = %recipient,
                message_id = %message_id,
                "Connection request undeliverable: outbox capacity exceeded"
            );
            self.emit_event(Event::connection_request_undeliverable(
                recipient,
                message_id.as_str(),
                "outbox_capacity_exceeded",
            ));
        }
    }

    /// Admission for a message the app sent, before anything is sealed again,
    /// held or transmitted. Returns false when the outbox is full and the
    /// message is refused; the caller then owes the app the terminal event
    /// (`message_failed`, "Outbox capacity exceeded", no attempts).
    ///
    /// A full outbox refuses the newest message for the recipient with the
    /// largest backlog rather than failing an older one, so a queued
    /// conversation stays contiguous and the app hears at the moment of
    /// sending. A message to a recipient with a smaller backlog is admitted by
    /// evicting from the largest one, so a week of messages to one
    /// unreachable peer cannot block a message to a reachable one.
    pub(super) fn admit_app_message(&mut self, message: &Message) -> bool {
        if !message.requires_ack
            || Self::is_media_outbox_message(message)
            || self.outbox.contains_key(&message.id)
            || self.outbox.len() < MAX_OUTBOX_ENTRIES
        {
            return true;
        }
        self.make_outbox_room(Some(message))
    }

    /// [`Self::admit_app_message`] with the refusal settled: staged re-seal
    /// provenance dropped (it holds plaintext) and the terminal event emitted.
    /// Returns true when the caller should stop, having returned the id.
    fn refuse_app_message_at_capacity(&mut self, message: &Message) -> bool {
        if self.admit_app_message(message) {
            return false;
        }
        self.pending_reseal.remove(&message.id);
        warn!(
            message_id = %message.id,
            recipient = %message.recipient,
            "Outbox full and this recipient holds the largest backlog; send refused"
        );
        // Only the app send path refuses at capacity, so this is an app send.
        self.emit_outbox_capacity_failure(&message.id, 0, true);
        true
    }

    pub(super) fn ensure_outbox_entry(&mut self, message: &Message) {
        if !message.requires_ack {
            return;
        }

        let is_media = Self::is_media_outbox_message(message);
        let (outbox, capacity) = if is_media {
            use crate::constants::MAX_MEDIA_OUTBOX_ENTRIES;
            (&mut self.media_outbox, MAX_MEDIA_OUTBOX_ENTRIES)
        } else {
            (&mut self.outbox, MAX_OUTBOX_ENTRIES)
        };

        if !outbox.contains_key(&message.id) && outbox.len() >= capacity {
            if is_media {
                // Media keeps its own cap and its oldest-first eviction: a
                // transfer has its own window, and an evicted chunk surfaces
                // through the transfer abort rather than a message event.
                let oldest_id = outbox
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_sent_at)
                    .map(|(id, _)| id.clone());
                if let Some(oldest_id) = oldest_id {
                    // Retired, not just removed: this function is also how the
                    // retry and flush paths re-create an entry before resending,
                    // so a retry entry left behind here would bring the message
                    // back and evict another in its place.
                    self.retire_undeliverable_message(&oldest_id, "outbox eviction");
                }
            } else {
                // Reached only by frames that never passed app admission
                // (internal frames, and the defensive re-creation on the
                // resend paths): an app send made its room up front in
                // `admit_app_message`, or was refused there.
                self.make_outbox_room(None);
            }
        }

        // Consume staged re-seal provenance only when first creating a
        // (non-media) entry here (the failure/retry path); later calls find the
        // entry already present and leave its `reseal` intact.
        let staged_reseal = self.take_staged_reseal(message, is_media);
        let subscription_frame = Self::is_subscription_reseal(staged_reseal.as_ref());
        let app_send = !is_media && self.is_staged_app_send(message);
        let outbox = if is_media {
            &mut self.media_outbox
        } else {
            &mut self.outbox
        };
        let is_new = !outbox.contains_key(&message.id);
        outbox
            .entry(message.id.clone())
            .or_insert_with(|| OutboxEntry {
                message: message.clone(),
                attempt_count: 0,
                first_sent_at: Utc::now(),
                last_sent_at: Utc::now(),
                last_transport: None,
                reseal: staged_reseal,
                relay_pushed: false,
                app_send,
                subscription_frame,
            });
        // Persist newly-created main-outbox entries so they survive a restart.
        // media entries are intentionally not persisted.
        if is_new && !is_media {
            if let Some(entry) = self.outbox.get(&message.id) {
                self.persist_outbox_entry(entry);
            }
        }
    }

    pub(super) fn mark_message_sent(
        &mut self,
        message: &Message,
        transport: Option<TransportType>,
        attempt_hint: Option<u32>,
    ) {
        if !message.requires_ack {
            return;
        }

        let now = Utc::now();
        let is_media = Self::is_media_outbox_message(message);
        // The success path creates the entry here, not in
        // `ensure_outbox_entry`, so it honours the cap here too. An app send
        // already made its room in `admit_app_message`; this is for internal
        // frames, which are never refused.
        if !is_media
            && !self.outbox.contains_key(&message.id)
            && self.outbox.len() >= MAX_OUTBOX_ENTRIES
        {
            self.make_outbox_room(None);
        }
        // Consume the staged re-seal provenance only when first creating a
        // (non-media) outbox entry; on later attempts the entry already carries
        // it. Staging for media is never populated.
        let staged_reseal = self.take_staged_reseal(message, is_media);
        let subscription_frame = Self::is_subscription_reseal(staged_reseal.as_ref());
        let app_send = !is_media && self.is_staged_app_send(message);
        let outbox = if is_media {
            &mut self.media_outbox
        } else {
            &mut self.outbox
        };
        let is_new = !outbox.contains_key(&message.id);
        let entry = outbox
            .entry(message.id.clone())
            .or_insert_with(|| OutboxEntry {
                message: message.clone(),
                attempt_count: 0,
                first_sent_at: now,
                last_sent_at: now,
                last_transport: transport,
                reseal: staged_reseal,
                relay_pushed: false,
                app_send,
                subscription_frame,
            });

        entry.message = message.clone();
        if entry.attempt_count == 0 {
            entry.first_sent_at = now;
        }
        entry.attempt_count = attempt_hint.unwrap_or(entry.attempt_count.saturating_add(1));
        entry.last_sent_at = now;
        entry.last_transport = transport;

        // Persist only when the entry is newly created here. The success path
        // never calls ensure_outbox_entry, so this is the one point a
        // successfully-sent message first enters the durable outbox before its
        // ACK. Later attempts don't re-persist: the durable copy already exists
        // and attempt/timestamp churn isn't restore-critical (the TTL is
        // refreshed on restore anyway), which keeps secure-storage writes off
        // the retry hot path. Media entries are never persisted.
        if is_new && !is_media {
            if let Some(entry) = self.outbox.get(&message.id) {
                self.persist_outbox_entry(entry);
            }
        }
    }

    /// Stages re-seal provenance for a message about to be dispatched, so the
    /// outbox entry created during dispatch carries it. Callers gate on the
    /// content being a sealed encrypted DM (`__MLS_ENC__`); media and plaintext
    /// never stage and thus always replay verbatim.
    /// Stages `reseal` for message `id`, just sealed for `recipient`. Called
    /// straight after the seal, before anything else is sealed, so the
    /// session's latest seal is this message's.
    pub(super) fn stage_outbox_reseal(
        &mut self,
        id: &MessageId,
        recipient: &str,
        mut reseal: OutboxReseal,
    ) {
        reseal.seal_mark = self.last_seal_mark(recipient);
        self.pending_reseal.insert(id.clone(), reseal);
    }

    fn last_seal_mark(&self, recipient: &str) -> Option<offline_protocol_mls::SealMark> {
        self.mls_manager
            .as_ref()?
            .read()
            .ok()?
            .last_seal_mark(recipient)
    }

    /// Consumes any staged re-seal provenance for `message`, attaching it to a
    /// (non-media) main-outbox entry being created for the first time. On later
    /// attempts the entry already exists and carries its `reseal`, so this
    /// returns `None`. Media never stages.
    ///
    /// **Always removes the staged copy** (it does not leave it behind when it
    /// returns `None`): the staging map is strictly transient and must never
    /// outlive its message, or a message that stages but is then dropped before
    /// an outbox entry is created (e.g. `dispatch_prepared_message` early-returns
    /// on a duplicate id) would strand plaintext in `pending_reseal` for the
    /// process lifetime. Removing unconditionally here — plus the belt-and-braces
    /// clear in [`Self::remove_outbox_entry`] — bounds the map to genuinely
    /// in-flight sends. Kept as one helper so the two outbox-entry creation sites
    /// ([`Self::ensure_outbox_entry`] and [`Self::mark_message_sent`]) stay in
    /// lockstep on the consume condition.
    fn take_staged_reseal(&mut self, message: &Message, is_media: bool) -> Option<OutboxReseal> {
        let staged = self.pending_reseal.remove(&message.id);
        if is_media || self.outbox.contains_key(&message.id) {
            return None;
        }
        staged
    }

    /// Re-seals an outbound encrypted DM against the recipient's *current* MLS
    /// session for a resend, returning fresh sealed content, or `None` to replay
    /// verbatim. Returns `None` when it is not a re-sealable encrypted DM, when
    /// there is no stored provenance (plaintext, media, or a pre-upgrade
    /// persisted entry), when the session is not currently confirmed, or when
    /// the re-seal produced identical bytes.
    ///
    /// This is the Tier 2 core: after a desync + re-key the recipient's session
    /// is rebuilt at a new epoch, so replaying the ciphertext sealed at the old
    /// epoch is undecryptable forever. Re-sealing here rebuilds only the
    /// ciphertext `content`; the outer `Message.id` is preserved so the
    /// receiver's dedup and ACK correlation are unaffected. Gating on a
    /// confirmed session guarantees `prepare_outbound_content` takes the
    /// encrypt-now path and never the `store_pending` queueing path.
    fn reseal_resend_content(&mut self, message: &Message) -> Option<String> {
        if !message.content.starts_with(internal_prefixes::ENCRYPTED) {
            return None;
        }
        let recipient = message.recipient.as_str().to_string();
        if !self.confirmed_sessions.contains(&recipient) {
            return None;
        }
        let reseal = self.outbox.get(&message.id)?.reseal.as_ref()?.clone();
        // Every re-seal spends a ratchet generation the receiver has to
        // fast-forward over, and one it drops as a duplicate is never
        // decrypted at all. Past the budget, a resend goes out verbatim: it
        // costs nothing, and it still decrypts unless the receiver has since
        // moved more than the out-of-order tolerance past it. Without this, a
        // link that stops carrying acknowledgements turns the retry ladder
        // into a key-burner: in the 2026-10-19 rerun one phone re-sealed
        // 20,919 resends during a 17-minute stall and left its peer past even
        // the widened forward window.
        let unacknowledged = self
            .mls_manager
            .as_ref()
            .and_then(|mls| mls.read().ok())
            .map_or(0, |mls| mls.unacknowledged_seals(&recipient));
        // A verbatim copy this far behind cannot decrypt any more, so past
        // the budget it is still re-sealed, up to the hard limit (see
        // `RESEAL_HARD_LIMIT`).
        let verbatim_is_dead = match (reseal.seal_mark, self.last_seal_mark(&recipient)) {
            (Some(sealed_at), Some(newest)) => {
                sealed_at.incarnation == newest.incarnation
                    && newest.index.saturating_sub(sealed_at.index)
                        > u64::from(
                            offline_protocol_mls::group::SENDER_RATCHET_OUT_OF_ORDER_TOLERANCE,
                        )
            }
            _ => false,
        };
        let budget_spent = if verbatim_is_dead {
            unacknowledged >= RESEAL_HARD_LIMIT
        } else {
            unacknowledged >= RESEAL_GAP_BUDGET
        };
        if budget_spent {
            debug!(
                message_id = %message.id,
                recipient = %recipient,
                unacknowledged,
                "Re-seal budget spent; resending verbatim until the peer acknowledges"
            );
            return None;
        }
        match self.prepare_outbound_content(
            &recipient,
            &reseal.content,
            reseal.priority,
            reseal.reply_to_msg.clone(),
            reseal.forwarded_from.clone(),
            reseal.content_type,
            reseal.media_metadata.clone(),
            reseal.rich.as_ref(),
            Some(&message.app_id),
            Self::frame_expiry_ms(message),
            Some(PendingProvenance::for_id(message.id.clone())),
            "resend_reseal",
        ) {
            Ok(OutboundSendPreparation::Ready(sealed)) if sealed != message.content => {
                let mark = self.last_seal_mark(&recipient);
                if let Some(provenance) = self
                    .outbox
                    .get_mut(&message.id)
                    .and_then(|entry| entry.reseal.as_mut())
                {
                    provenance.seal_mark = mark;
                }
                Some(sealed)
            }
            // Identical bytes, or an error: replay verbatim this round. Tier 1
            // keeps the sender retrying until the session heals.
            //
            // The `Queued` arm is all but unreachable — the `confirmed_sessions`
            // gate above runs synchronously with no yield before the encrypt, so
            // the session cannot flip to not-ready in between. If it ever does
            // (e.g. `confirmed_sessions` outlived an externally-deleted MLS
            // session), `prepare_outbound_content` has enqueued a pending message
            // as a side effect, keyed by our SAME `existing_id`. That is benign:
            // this round still replays the verbatim outbox bytes, and when the
            // pending copy later flushes, the sender's own `dispatch_prepared_message`
            // dedup drops it as a duplicate id. So no double-delivery, just a
            // transient pending entry that self-clears on flush.
            _ => None,
        }
    }

    /// Re-seals `message` in place against the current session if it is a
    /// re-sealable encrypted DM (see [`Self::reseal_resend_content`]). Used at
    /// the resend transmit points so the bytes that go out — and the outbox copy
    /// `mark_message_sent` then stores — are freshly sealed.
    pub(super) fn reseal_for_resend_in_place(&mut self, message: &mut Message) {
        if let Some(fresh) = self.reseal_resend_content(message) {
            message.content = fresh;
        }
    }

    pub(super) fn remove_outbox_entry(&mut self, message_id: &MessageId) -> Option<OutboxEntry> {
        // Belt-and-braces: drop any still-staged re-seal provenance for this id
        // so it never outlives the message (see `take_staged_reseal`). Normally
        // staging is consumed at entry creation; this covers the id being torn
        // down before that ever happened.
        self.pending_reseal.remove(message_id);
        self.undecryptable_resent.remove(message_id);
        // A receipt names an outbox entry; with the entry gone it names
        // nothing, and keeping it would only grow the map.
        self.custody_receipts.remove(message_id);
        if let Some(entry) = self.outbox.remove(message_id) {
            if !Self::is_confirmation_probe(&entry.message)
                && !Self::is_discovery_frame(&entry.message)
            {
                self.clear_outbox_entry_from_storage(message_id);
            }
            return Some(entry);
        }
        self.media_outbox.remove(message_id)
    }

    /// Takes `message_id` out of the three places that can send it again:
    /// the retry queue, the pending-ACK tracker and the outbox. One without
    /// the others resurrects it (see [`Self::retire_undeliverable_message`]).
    /// No failure is recorded against the carrier: that is the give-up
    /// path's, and a message withdrawn for being superseded did not fail.
    pub(super) fn forget_outbound_message(
        &mut self,
        message_id: &MessageId,
    ) -> Option<OutboxEntry> {
        self.retry_queue.remove(&message_id.as_str());
        self.ack_manager.remove_ack(message_id);
        self.remove_outbox_entry(message_id)
    }

    /// The `MessageFailed` reason for a message dropped at its
    /// sender-chosen expiry.
    pub const MESSAGE_EXPIRED_REASON: &'static str = "Message expired";

    /// Writes the sender's expiry onto the outer frame, where the recipient
    /// and this device's own outbox read it, and has the sweep look for it.
    fn stamp_expiry(&mut self, message: &mut Message, expires_at_ms: i64) {
        message
            .metadata
            .insert(EXPIRES_META_KEY.to_string(), expires_at_ms.to_string());
        self.note_message_expiry(expires_at_ms);
    }

    /// The expiry a frame carries, if it carries a readable one. A value
    /// that is not a decimal `i64` is no expiry: the frame is treated as it
    /// would be on a build that does not know the key.
    pub(super) fn frame_expiry_ms(message: &Message) -> Option<i64> {
        message.metadata.get(EXPIRES_META_KEY)?.parse().ok()
    }

    /// Whether a frame's sender-chosen expiry has passed, by this device's
    /// clock.
    pub(super) fn frame_has_expired(message: &Message, now_ms: i64) -> bool {
        Self::frame_expiry_ms(message).is_some_and(|at| at <= now_ms)
    }

    /// Makes sure the sweep looks no later than `expires_at_ms`.
    fn note_message_expiry(&mut self, expires_at_ms: i64) {
        self.next_message_expiry_ms = Some(
            self.next_message_expiry_ms
                .map_or(expires_at_ms, |next| next.min(expires_at_ms)),
        );
    }

    /// Drops every message whose sender-chosen expiry has passed from
    /// everything that could send it again, and tells the application.
    ///
    /// Invariant: the engine never hands a carrier a message past its
    /// expiry. Every path that sends a message again starts from the outbox
    /// or the pending queue, so this runs first in the tick and first in
    /// every flush. A flush cannot rely on the tick, because `start()`
    /// flushes before the first one and a peer can appear after the
    /// application was suspended for hours. A resend that comes from neither
    /// (an `undecryptable` answer, read by receive polling) is stopped by
    /// the check in `try_flush_send_via`, and the next of these calls
    /// settles the message. The gate makes the call free when nothing is due.
    ///
    /// A frame a transport accepted in time can still wait in its queue, so
    /// it is withdrawn from there too, at the next of these calls.
    pub(super) fn expire_due_messages(&mut self) {
        self.expire_due_messages_at(Utc::now().timestamp_millis());
    }

    /// [`Self::expire_due_messages`] at a given time, so a test can stand
    /// after an expiry without waiting for it.
    pub(super) fn expire_due_messages_at(&mut self, now_ms: i64) {
        if self.next_message_expiry_ms.is_none_or(|next| next > now_ms) {
            return;
        }

        let mut next: Option<i64> = None;
        let mut keep = |at: i64| next = Some(next.map_or(at, |n: i64| n.min(at)));

        let mut expired_outbox = Vec::new();
        for (message_id, entry) in &self.outbox {
            match Self::frame_expiry_ms(&entry.message) {
                Some(at) if at <= now_ms => expired_outbox.push(message_id.clone()),
                Some(at) => keep(at),
                None => {}
            }
        }
        let mut expired_pending = Vec::new();
        for messages in self.pending_encrypted_messages.values() {
            for pending in messages {
                match pending.expires_at_ms {
                    Some(at) if at <= now_ms => expired_pending.push(pending.message_id.clone()),
                    Some(at) => keep(at),
                    None => {}
                }
            }
        }
        self.next_message_expiry_ms = next;

        for message_id in expired_outbox {
            let app_send = self.is_app_send(&message_id);
            let attempts = self
                .forget_outbound_message(&message_id)
                .map_or(0, |entry| entry.attempt_count);
            self.mesh_resend_generations.remove(&message_id);
            // A resend that found the session gone leaves a plaintext copy
            // here under the same id (see `reseal_resend_content`).
            self.cancel_pending_session_message(&message_id);
            self.transport_manager.withdraw(&message_id.as_str());
            info!(message_id = %message_id, "Message reached its expiry; dropping it");
            self.settle_restored_outbox_failures([(
                Event::message_failed(message_id, Self::MESSAGE_EXPIRED_REASON, attempts),
                app_send,
            )]);
        }
        for message_id in expired_pending {
            if self.cancel_pending_session_message(&message_id) {
                info!(message_id = %message_id, "Queued message reached its expiry; dropping it");
                self.settle_restored_message_failure(Event::message_failed(
                    message_id,
                    Self::MESSAGE_EXPIRED_REASON,
                    0,
                ));
            }
        }
    }

    /// Withdraws a message this device has not finished delivering, so that
    /// it is never sent, or never sent again. Returns whether this device
    /// was still holding it.
    ///
    /// Invariant: after `true`, no copy of the message remains on this
    /// device that the engine or a transport would send, in memory or in
    /// storage. It is taken out of the outbox, the retry queue and the
    /// pending-ACK tracker together (one without the others resurrects it),
    /// out of the queue of messages waiting for a session, which holds
    /// plaintext, and out of the queue of every transport, where an accepted
    /// frame can wait for minutes on a busy link.
    ///
    /// What it cannot do is recall a copy that has already left: one the
    /// platform has taken to write, one a relay holds in the recipient's
    /// mailbox, one another device is carrying across the mesh, or one the
    /// recipient has received and not yet acknowledged. Such a copy can still
    /// be delivered, and its acknowledgement still reports the delivery,
    /// because that is what happened. That holds for the most recent
    /// [`MAX_CANCELLED_MESSAGES`] cancels, and not across a restart. `false`
    /// means this device holds nothing for the id: it was delivered, it
    /// already expired, or it was never this device's.
    ///
    /// Refused for a connection request or answer and for a file chunk: each
    /// has state of its own that this would leave behind, and a call of its
    /// own that settles it.
    ///
    /// No event is emitted: the application asked, and has its answer. A
    /// group send that went to each member separately returned one id per
    /// member; cancel each. A group send carried as one relay broadcast is
    /// not withdrawn by this call.
    pub fn cancel_outgoing_message(&mut self, message_id: &str) -> Result<bool> {
        let id = MessageId::from_str(message_id)
            .map_err(|_| Error::InvalidArgument(format!("not a message id: {message_id}")))?;
        if self.media_outbox.contains_key(&id) {
            return Err(Error::InvalidArgument(
                "a file transfer is cancelled with cancel_file_transfer".to_string(),
            ));
        }
        if self
            .outbox
            .get(&id)
            .is_some_and(|entry| Self::is_connection_frame(&entry.message))
        {
            return Err(Error::InvalidArgument(
                "a connection request is withdrawn with cancel_connection_request".to_string(),
            ));
        }
        let mut held = false;
        if let Some(entry) = self.forget_outbound_message(&id) {
            self.mesh_resend_generations.remove(&id);
            self.remember_cancelled_message(entry);
            held = true;
        }
        if self.cancel_pending_session_message(&id) {
            held = true;
        }
        if held {
            self.transport_manager.withdraw(&id.as_str());
            info!(message_id = %id, "Outgoing message cancelled");
        }
        Ok(held)
    }

    /// A connection request, or an answer to or withdrawal of one.
    fn is_connection_frame(message: &Message) -> bool {
        [
            internal_prefixes::CONN_REQUEST,
            internal_prefixes::CONN_ACCEPT,
            internal_prefixes::CONN_REJECT,
            internal_prefixes::CONN_CANCEL,
        ]
        .iter()
        .any(|prefix| message.content.starts_with(prefix))
    }

    /// Keeps what a late acknowledgement needs to be reported.
    fn remember_cancelled_message(&mut self, entry: OutboxEntry) {
        if self.cancelled_messages.len() >= MAX_CANCELLED_MESSAGES {
            self.cancelled_messages.pop_front();
        }
        self.cancelled_messages.push_back(CancelledMessage {
            recipient: entry.message.recipient.as_str().to_string(),
            message_id: entry.message.id,
            first_sent_at: entry.first_sent_at,
            last_transport: entry.last_transport,
            app_send: entry.app_send,
        });
    }

    /// Takes `message_id` out of the queue of messages waiting for a
    /// session, and out of storage, where its plaintext sits.
    fn cancel_pending_session_message(&mut self, message_id: &MessageId) -> bool {
        let found = self
            .pending_encrypted_messages
            .iter()
            .find_map(|(recipient, messages)| {
                messages
                    .iter()
                    .position(|pending| &pending.message_id == message_id)
                    .map(|index| (recipient.clone(), index))
            });
        let Some((recipient, index)) = found else {
            return false;
        };
        if self.evict_pending_message_at(&recipient, index).is_none() {
            return false;
        }
        self.delete_pending_messages_from_storage(std::iter::once(message_id));
        self.recompute_next_pending_message_expiry();
        true
    }

    /// Takes a message this device has given up on out of everything that
    /// could send it again, returning its outbox entry if it still had one.
    ///
    /// A settlement is only terminal if nothing can bring the message back
    /// afterwards, and three things can: the retry queue, the pending-ACK
    /// tracker (whose timeout re-queues it), and the outbox. The retry and
    /// flush paths re-create a missing outbox entry before resending, with
    /// fresh clocks, so an id dropped from the outbox but left queued for
    /// retry is never expired by anything. At capacity each of those resends
    /// evicted a live message to make room, and that message's own retry entry
    /// did the same: a device holding more than a full outbox of undeliverable
    /// messages reported a "terminal" `message_failed` on every retry,
    /// indefinitely, for ids it had already settled. An id left in the ACK
    /// tracker is settled a second time when its timeout finds no entry.
    ///
    /// Every give-up path calls this, so the teardown is written once. It
    /// emits nothing: which event a drop owes the application differs by
    /// path, and stays with the caller. `media_reason` is what the aborted
    /// transfer reports when the id is a media chunk.
    pub(super) fn retire_undeliverable_message(
        &mut self,
        message_id: &MessageId,
        media_reason: &str,
    ) -> Option<OutboxEntry> {
        self.handle_outbound_media_chunk_failed(message_id, media_reason);
        let entry = self.forget_outbound_message(message_id);
        if let Some(transport) = entry.as_ref().and_then(|entry| entry.last_transport) {
            self.transport_manager.record_delivery_failure(transport);
        }
        entry
    }

    /// Retires every group message frame of `group_id` still queued for
    /// `member`, who has just left that group's roster, and reports each one
    /// with a terminal `message_failed` (reason `"Recipient removed from
    /// group"`). Returns how many it retired.
    ///
    /// Invariant: once a member is off a group's roster, this device holds no
    /// group message of that group addressed to them. Without this, a member
    /// removed while out of range kept every group message queued for them on
    /// the retry ladder until the outbox lifetime ended it (a week by default,
    /// which a restart can renew up to four weeks in total), each resend
    /// handed to the nearest neighbour through the same send queue as live
    /// traffic, and removal was the one action an application could take
    /// about an absent member that changed nothing. Dropping them is the
    /// chosen trade: a removed member who comes back misses the group messages
    /// that were still waiting for them, rather than receiving the group's
    /// traffic after they left it, and the application that holds each id is
    /// told it failed.
    ///
    /// Called wherever a removal reaches this device's roster: by the admin
    /// that removes (`remove_from_group`) and by every member that applies the
    /// commit. Only `__GRP_MLS_MSG__` frames are retired, which carry the
    /// application's group messages and the group's replication frames. The
    /// removal notice addressed to the member is a different frame and is
    /// queued after this runs, so it survives; so does anything else queued
    /// for them, including another group's frames and their direct messages.
    /// A frame queued for the member after a later re-add is untouched,
    /// because this runs once, at the removal.
    ///
    /// The teardown is [`Self::forget_outbound_message`], not
    /// [`Self::retire_undeliverable_message`]: nothing failed on the carrier,
    /// and recording a delivery failure against it would lower the score of
    /// the link the remaining members still use. A copy a carrier already holds
    /// in its own send queue is beyond reach and goes out once.
    pub(crate) fn retire_group_frames_for_removed_member(
        &mut self,
        group_id: &str,
        member: &str,
    ) -> usize {
        /// The one field this needs from a frame's payload, so the ciphertext
        /// is skipped rather than copied.
        #[derive(serde::Deserialize)]
        struct GroupScope {
            group_id: String,
        }

        if member == self.local_id {
            return 0;
        }
        let retired: Vec<(MessageId, u32, bool)> = self
            .outbox
            .values()
            .filter(|entry| entry.message.recipient.as_str() == member)
            .filter(|entry| {
                entry
                    .message
                    .content
                    .strip_prefix(internal_prefixes::GROUP_MLS_MSG)
                    .and_then(|body| serde_json::from_str::<GroupScope>(body).ok())
                    .is_some_and(|scope| scope.group_id == group_id)
            })
            .map(|entry| {
                (
                    entry.message.id.clone(),
                    entry.attempt_count,
                    entry.app_send,
                )
            })
            .collect();
        for (message_id, attempt_count, app_send) in &retired {
            self.forget_outbound_message(message_id);
            self.mesh_resend_generations.remove(message_id);
            self.emit_settlement(
                Event::message_failed(
                    message_id.clone(),
                    "Recipient removed from group",
                    *attempt_count,
                ),
                *app_send,
            );
        }
        if !retired.is_empty() {
            info!(
                group_id = %group_id,
                member = %member,
                retired = retired.len(),
                "Retired the group messages queued for a member removed from the group"
            );
        }
        retired.len()
    }

    /// Settles the pending connection-request entry for `message_id` when a
    /// terminal drop occurs (max retries, outbox expiry, capacity eviction),
    /// returning the recipient the caller should emit
    /// `connection_request_undeliverable` for. The TTL gates emission — a
    /// signal that stale belongs to a request the app has long stopped
    /// waiting on — but the entry is removed either way.
    pub(super) fn take_undeliverable_connection_request(
        &mut self,
        message_id: &MessageId,
    ) -> Option<String> {
        self.pending_connection_requests
            .remove(&message_id.as_str())
            .filter(|pending| pending.sent_at.elapsed() <= PENDING_CONNECTION_REQUEST_TTL)
            .map(|pending| pending.recipient)
    }

    /// Removes messages that have waited too long for MLS session
    /// establishment. This gives the pre-outbox queue the same bounded
    /// lifecycle guarantee as dispatched messages.
    pub(super) fn cleanup_expired_pending_messages(&mut self) {
        self.cleanup_expired_pending_messages_at(Utc::now());
    }

    /// Runs pending-message expiry only when the earliest queued deadline is
    /// due. Bindings call `process()` every 100 ms, so blindly scanning the
    /// entire queue there wastes CPU and battery for almost the whole default
    /// seven-day lifetime.
    pub(super) fn cleanup_expired_pending_messages_if_due(&mut self) {
        let now = Utc::now();
        if self
            .next_pending_message_expiry
            .is_some_and(|expiry| now >= expiry)
        {
            self.cleanup_expired_pending_messages_at(now);
        }
    }

    fn cleanup_expired_pending_messages_at(&mut self, now: DateTime<Utc>) {
        let lifetime_ms = self
            .config
            .reliability
            .retry
            .pending_message_max_lifetime_ms;
        let mut changed_recipients = Vec::new();
        let mut expired_ids = Vec::new();

        for (recipient, messages) in &mut self.pending_encrypted_messages {
            let previous_len = messages.len();
            messages.retain(|pending| {
                // Bounded per pass: each expiry costs a durable delete, and a
                // burst of entries queued together comes due together. The
                // remainder stays queued past its deadline and drains on the
                // next tick — see `MAX_PENDING_EXPIRIES_PER_PASS`.
                if expired_ids.len() < MAX_PENDING_EXPIRIES_PER_PASS
                    && lifetime_expired(now, pending.queued_at, lifetime_ms)
                {
                    expired_ids.push(pending.message_id.clone());
                    false
                } else {
                    true
                }
            });
            if messages.len() != previous_len {
                changed_recipients.push(recipient.clone());
            }
        }

        for recipient in changed_recipients {
            if self
                .pending_encrypted_messages
                .get(&recipient)
                .is_some_and(Vec::is_empty)
            {
                self.pending_encrypted_messages.remove(&recipient);
            }
        }
        // The survivors' records are untouched, so only the expired entries are
        // written to storage — one delete each, paired with the settlement
        // below.
        self.delete_pending_messages_from_storage(expired_ids.iter());
        self.recompute_next_pending_message_expiry();

        for message_id in expired_ids {
            // Reached both from `process()` (emits immediately) and from
            // restore, which runs before the event pipeline is live.
            self.settle_restored_message_failure(Event::message_failed(
                message_id,
                "Pending session lifetime exceeded",
                0,
            ));
        }
    }

    pub(super) fn cleanup_outbox(&mut self) {
        let now = Utc::now();
        let lifetime_ms = self.config.reliability.retry.outbox_max_lifetime_ms;
        // In-process twin of the restore path's absolute cap
        // (`restore_outbox`): the carrier-relative window slides on every
        // send, and an unreachable-parked DM's mesh reachability probe keeps
        // sending — without an absolute bound from `first_sent_at`, a
        // long-lived process would keep such an entry alive forever.
        let absolute_lifetime_ms =
            lifetime_ms.saturating_mul(crate::constants::OUTBOX_ABSOLUTE_LIFETIME_FACTOR as u64);

        let mut expired_from_outbox = Vec::new();
        for (message_id, entry) in &self.outbox {
            // A relay-pushed entry's fixed window is a hard stop: it does not
            // wait out an in-flight probe, whose re-sends are exactly what
            // the window exists to end.
            let push_window_closed = super::relay_push_window_closed(now, entry);
            if !push_window_closed
                && !lifetime_expired(now, entry.last_sent_at, lifetime_ms)
                && !lifetime_expired(now, entry.first_sent_at, absolute_lifetime_ms)
            {
                continue;
            }
            if !push_window_closed
                && entry.message.requires_ack
                && self.ack_manager.is_waiting_for_ack(&entry.message.id)
            {
                continue;
            }
            expired_from_outbox.push((
                message_id.clone(),
                entry.attempt_count,
                entry.relay_pushed,
                entry.app_send,
            ));
        }
        for (message_id, attempt_count, relay_pushed, app_send) in expired_from_outbox {
            self.retire_undeliverable_message(&message_id, "outbox lifetime exceeded");

            // Outcome unknown, so nothing app-facing: the push may already
            // have delivered it (the `park_relay_pushed_dm` contract), and
            // `MessageSent` already told the app it left. `message_failed`
            // would invite a manual resend under a fresh id that the
            // recipient's dedup cannot collapse. Only plain DMs are ever
            // flagged, so there is no connection request to settle either.
            if relay_pushed {
                debug!(
                    message_id = %message_id,
                    "Relay-pushed DM reached its redelivery window; dropping it silently"
                );
                continue;
            }

            // Expiry is terminal: without an event the app shows the message
            // as pending forever. Mirrors handle_max_retries_exceeded, which
            // settles the same way when the retry budget runs out.
            self.emit_settlement(
                Event::message_failed(
                    message_id.clone(),
                    "Outbox lifetime exceeded",
                    attempt_count,
                ),
                app_send,
            );
            if let Some(recipient) = self.take_undeliverable_connection_request(&message_id) {
                warn!(
                    recipient = %recipient,
                    message_id = %message_id,
                    "Connection request undeliverable: outbox lifetime exceeded"
                );
                self.emit_event(Event::connection_request_undeliverable(
                    recipient,
                    message_id.as_str(),
                    "outbox_lifetime_exceeded",
                ));
            }
        }

        // Only peers that still hold outbox entries can retain an
        // unreachable-park counter (bounds the map at the outbox cap).
        if !self.dm_unreachable_parks.is_empty() {
            let active: HashSet<&str> = self
                .outbox
                .values()
                .map(|entry| entry.message.recipient.as_str())
                .collect();
            self.dm_unreachable_parks
                .retain(|peer, _| active.contains(peer.as_str()));
        }

        let mut expired_from_media = Vec::new();
        for (message_id, entry) in &self.media_outbox {
            if !lifetime_expired(now, entry.last_sent_at, lifetime_ms) {
                continue;
            }
            if entry.message.requires_ack && self.ack_manager.is_waiting_for_ack(&entry.message.id)
            {
                continue;
            }
            expired_from_media.push(message_id.clone());
        }
        for message_id in expired_from_media {
            self.retire_undeliverable_message(&message_id, "outbox lifetime exceeded");
        }
    }

    pub(super) fn ensure_ack_registration(&mut self, message: &Message) -> Result<bool> {
        if !message.requires_ack {
            return Ok(false);
        }

        if self.ack_manager.is_waiting_for_ack(&message.id) {
            Ok(false)
        } else {
            if let Some(eviction) = self
                .ack_manager
                .register_pending_ack(message.id.clone(), None)?
            {
                self.emit_event(Event::ack_evicted(
                    eviction.message_id,
                    eviction.priority.as_str(),
                    "capacity".to_string(),
                ));
            }
            Ok(true)
        }
    }

    pub(super) fn is_media_outbox_message(message: &Message) -> bool {
        message.content_type == ContentType::FileChunk
    }

    /// A frame that sets up or confirms a 1:1 session: a key package, a
    /// Welcome, or a confirmation probe or its answer. Never windowed (see
    /// [`Self::peer_window_governs`]).
    pub(super) fn is_session_control_frame(message: &Message) -> bool {
        let content = message.content.as_str();
        [
            internal_prefixes::KEY_PACKAGE,
            internal_prefixes::WELCOME,
            internal_prefixes::SESSION_CONFIRM_PROBE,
            internal_prefixes::SESSION_CONFIRM_ACK,
        ]
        .iter()
        .any(|prefix| content.starts_with(prefix))
    }

    /// A session confirmation probe lives in memory only. It carries no user
    /// data, and a restarted process does not know which probe was the last,
    /// so a restored one could never be superseded; the next scan asks the
    /// same question. Persisting it cost a secure-storage write per probe and
    /// a delete per supersede, under the protocol lock.
    pub(super) fn is_confirmation_probe(message: &Message) -> bool {
        message
            .content
            .starts_with(internal_prefixes::SESSION_CONFIRM_PROBE)
    }

    /// A service subscription frame lives in memory only (ADR 0035,
    /// *Restart*). The outbox replays a restored entry verbatim, and after a
    /// restart the stream or `sub_id` the frame names no longer exists: a
    /// restored update or reply would reset the subscriber to a dead stream,
    /// and a restored renewal would name a subscription its sender no longer
    /// holds.
    ///
    /// Marked when the entry is created, from the re-seal provenance staged
    /// as the frame was queued (`send_subscription_reliable` stages it for
    /// every one), because that is the only place its plaintext is: the
    /// stored message is the `__MLS_ENC__` envelope, so a restored
    /// subscription frame cannot be told from a restored direct message, and
    /// a test at restore would find nothing.
    pub(super) fn is_subscription_outbox_entry(entry: &OutboxEntry) -> bool {
        entry.subscription_frame
    }

    /// Whether staged re-seal provenance is a subscription frame's.
    fn is_subscription_reseal(reseal: Option<&OutboxReseal>) -> bool {
        reseal
            .is_some_and(|reseal| offline_protocol_services::is_subscription_frame(&reseal.content))
    }

    // ========================================================================
    // DELIVERY TRACKING
    // ========================================================================

    /// Handles successful message send.
    /// Whether a frame for `peer_id` can arrive without a neighbour carrying
    /// it, given what this device knows about *this recipient*.
    ///
    /// [`TransportManager::can_reach_without_carrying`] answers the same
    /// question from carrier status alone, and so says yes for every recipient
    /// while any infrastructure carrier is up. This is that answer with the
    /// per-recipient facts applied: a carrier that has already told us it
    /// cannot reach this recipient stops counting as a way to reach them.
    ///
    /// Two properties hold by construction:
    ///
    /// - **A carrier holding no fact is unchanged.** Nostr cannot report
    ///   per-recipient delivery at all, so it never produces a fact and keeps
    ///   its blanket claim. That is deliberate: the mixed-neighbourhood
    ///   residual stays open for Nostr-only devices rather than closing by
    ///   accident under a design that never gave them a verdict to act on.
    /// - **A live mesh link always wins.** It is ground truth rather than a
    ///   claim, and it is checked whether or not any fact exists.
    pub(crate) fn can_reach_recipient(&self, peer_id: &str) -> bool {
        let now = Instant::now();
        let infrastructure_reaches_peer = self
            .transport_manager
            .available_infrastructure_carriers()
            .into_iter()
            .any(|carrier| {
                !matches!(
                    self.reachability.claim_for(peer_id, carrier, now),
                    Some(Claim::Unreachable)
                )
            });
        infrastructure_reaches_peer || self.transport_manager.mesh_can_address(peer_id)
    }

    /// Holds `message` back when the pending-ACK table has no slot for it,
    /// returning when the retry queue will try it again; `None` means it has a
    /// slot and the caller transmits as usual.
    ///
    /// The check runs **before** the transmit, because nothing honest is left
    /// to do after it. A frame sent without a slot is either untracked (its
    /// loss is never noticed) or reported to the app as a failed send while it
    /// is on the wire, which is what the 2026-10-19 volume test saw: the
    /// receiver got 4,626 messages from a sender whose API had accepted 2,748,
    /// and the retry path's copy of the same error aborted every later
    /// `process()` tick, so the step that frees slots never ran again.
    ///
    /// A held message goes to the outbox and the retry queue at its first
    /// attempt, so holding it spends nothing from its retry budget, and it is
    /// not offered to the mesh: it was not sent, so nothing failed.
    pub(super) fn defer_for_ack_capacity(&mut self, message: &Message) -> Option<DateTime<Utc>> {
        if !message.requires_ack || self.ack_manager.has_capacity_for(&message.id) {
            return None;
        }
        self.ensure_outbox_entry(message);
        let next_retry_at = self
            .retry_queue
            .enqueue(message.clone(), 0)
            .unwrap_or_else(Utc::now);
        debug!(
            message_id = %message.id,
            pending_acks = self.ack_manager.pending_count(),
            "Pending-ACK table full; message held for the retry queue"
        );
        Some(next_retry_at)
    }

    /// [`Self::defer_for_ack_capacity`] for a message the app sent, which is
    /// owed a `message_deferred` so it does not read as stuck.
    fn defer_app_message_for_ack_capacity(&mut self, message: &Message) -> bool {
        let Some(next_retry_at) = self.defer_for_ack_capacity(message) else {
            return false;
        };
        self.emit_event(Event::message_deferred(
            message.id.clone(),
            message.recipient.as_str().to_string(),
            SEND_DEFER_REASON_ACK_CAPACITY,
            0,
            Some(next_retry_at.timestamp_millis()),
        ));
        true
    }

    // ------------------------------------------------------------------------
    // Per-peer send window (see `PEER_SEND_WINDOW`)
    // ------------------------------------------------------------------------

    /// Frames to `recipient` that went out over a mesh carrier and still
    /// await its acknowledgement. Derived from the outbox rather than kept as
    /// a count, so no settle, expiry or eviction path can leak a slot.
    pub(super) fn mesh_frames_in_flight_to(&self, recipient: &str) -> usize {
        self.outbox
            .values()
            .filter(|entry| {
                entry.attempt_count > 0
                    && entry.message.recipient.as_str() == recipient
                    && matches!(
                        entry.last_transport,
                        Some(TransportType::BLE | TransportType::WiFiDirect)
                    )
            })
            .count()
    }

    /// Whether `message` is one the window governs: a frame that waits for an
    /// acknowledgement, is not a media chunk (transfers have their own
    /// window), is not session control, and goes to a peer this device holds
    /// a live mesh link to.
    ///
    /// Session control is exempt because it is what heals the session the
    /// window's frames are sealed under. A key package or Welcome held behind
    /// sixteen frames the peer cannot decrypt waits for acknowledgements that
    /// never come, and the window then stays full of frames that are only
    /// retried, never answered.
    fn peer_window_governs(&self, message: &Message) -> bool {
        message.requires_ack
            && !Self::is_media_outbox_message(message)
            && !Self::is_session_control_frame(message)
            && self
                .transport_manager
                .mesh_transport_for(message.recipient.as_str())
                .is_some()
    }

    /// Whether `message` may be transmitted now. A frame already in flight
    /// always may (its resend is not a new slot); a new one only while the
    /// peer has fewer than [`PEER_SEND_WINDOW`] frames in flight.
    pub(super) fn peer_window_admits(&self, message: &Message) -> bool {
        if !self.peer_window_governs(message) {
            return true;
        }
        if self
            .outbox
            .get(&message.id)
            .is_some_and(|entry| entry.attempt_count > 0)
        {
            return true;
        }
        self.mesh_frames_in_flight_to(message.recipient.as_str()) < PEER_SEND_WINDOW
    }

    /// Parks `message` in the outbox, out of the retry queue, at the back of
    /// its recipient's held line. No attempt is counted and nothing is
    /// sealed again: being held is not an attempt.
    pub(super) fn hold_for_peer_window(&mut self, message: &Message) {
        self.ensure_outbox_entry(message);
        self.retry_queue.remove(&message.id.as_str());
        let held = self
            .window_held
            .entry(message.recipient.as_str().to_string())
            .or_default();
        if !held.contains(&message.id) {
            held.push_back(message.id.clone());
        }
    }

    /// The window gate for a message the app just sent. Holds it when the
    /// peer's window is full, or when earlier messages to that peer are
    /// already held, so a new message never overtakes them. Emits
    /// `message_deferred` so the app can show it as queued.
    fn defer_app_message_for_peer_window(&mut self, message: &Message) -> bool {
        if !self.peer_window_governs(message) {
            return false;
        }
        let held_ahead = self
            .window_held
            .get(message.recipient.as_str())
            .is_some_and(|held| !held.is_empty());
        if !held_ahead && self.peer_window_admits(message) {
            return false;
        }
        self.hold_for_peer_window(message);
        debug!(
            message_id = %message.id,
            recipient = %message.recipient,
            "Peer send window full; message held until an acknowledgement frees it"
        );
        self.emit_event(Event::message_deferred(
            message.id.clone(),
            message.recipient.as_str().to_string(),
            SEND_DEFER_REASON_PEER_WINDOW,
            0,
            None,
        ));
        true
    }

    pub(super) fn handle_send_success(
        &mut self,
        message: &Message,
        transport: Option<TransportType>,
    ) -> Result<()> {
        self.mark_message_sent(message, transport, Some(1));
        // Traffic on the peer-stream slot keeps a fast link off its idle
        // limit (ADR 0038). Inbound traffic is noted where the platform hands
        // a body up.
        if transport == Some(TransportType::WiFiDirect) {
            let bytes = message.content.len()
                + message
                    .binary_content
                    .as_ref()
                    .map_or(0, |bytes| bytes.len());
            self.fast_link_activity(message.recipient.as_str(), bytes);
        }
        // Never `?`: the frame is already on the wire, so an error here would
        // report a transmitted message as failed. Every transmit path asks
        // `defer_for_ack_capacity` first, so this is only reachable through a
        // priority eviction race, and a warning is the honest outcome.
        if let Err(err) = self.ensure_ack_registration(message) {
            warn!(message_id = %message.id, error = %err, "ACK registration failed after transmit");
        }

        // A transport reporting success is not always evidence the frame can
        // arrive. The internet transport and Reticulum accept any recipient
        // and return `Ok`, so a send to someone neither can reach is reported
        // as sent and never arrives, and because the mesh hand-off used to hang
        // off the *failure* path, a device with either carrier up would swallow
        // the frame instead of asking its neighbors to carry it. That is precisely
        // the out-of-range case forwarding exists for, so the question is asked
        // directly rather than inferred from an error that never comes.
        //
        // Offering here is additive, never a replacement: the outbox entry and
        // the ACK registration above stand either way, and if the accepting
        // carrier did deliver after all, the recipient's deduplicator absorbs
        // the second copy.
        if !self.can_reach_recipient(message.recipient.as_str()) {
            let handed_to_mesh = self.offer_to_mesh(message);
            if handed_to_mesh > 0 {
                debug!(
                    message_id = %message.id,
                    recipient = %message.recipient,
                    handed_to_mesh,
                    "Transport accepted a recipient it cannot reach; also handed to neighbors"
                );
            }
        }
        Ok(())
    }

    /// Handles failed message send by persisting to outbox and scheduling retry.
    ///
    /// EDGE CASE HANDLING:
    /// - Ensures message is persisted to outbox for recovery
    /// - Schedules retry with exponential backoff
    /// - Handles case where all transports are unavailable
    ///
    /// NOTE: This does NOT call `record_retry_failure` — callers that need it
    /// (e.g. `send_via_forced_transport`) must record the failure themselves.
    /// `TransportManager::send()` already records failures internally, so
    /// calling it here would double-count.
    /// Returns the absolute time the retry was scheduled for (`None` when the
    /// message was already queued for retry), so callers can surface it in
    /// `MessageDeferred` instead of guessing.
    pub(super) fn handle_send_failure(
        &mut self,
        message: &Message,
        transport: Option<TransportType>,
    ) -> Result<Option<DateTime<Utc>>> {
        // Ensure message is persisted to outbox for recovery
        self.ensure_outbox_entry(message);

        // No transport could reach the recipient directly — but a neighbor
        // might be able to, or know someone who can. Offer the frame to the
        // mesh before settling for a retry: this is the case the whole
        // forwarding path exists for, someone out of our range but inside the
        // crowd's.
        //
        // The outbox entry and retry stay in place regardless. Handing a frame
        // to neighbors is not proof it arrived, and the acknowledgement coming
        // back is what settles it.
        let handed_to_mesh = self.offer_to_mesh(message);

        // Schedule retry (enqueue is infallible — no attempt limit)
        let next_retry_at = self.retry_queue.enqueue(message.clone(), 0);

        warn!(
            message_id = %message.id,
            transport = ?transport,
            handed_to_mesh,
            "Deferred message due to send error"
        );
        Ok(next_retry_at)
    }

    /// How long a resend that failed waits before the next attempt, for a
    /// message whose next retry count is `retry_count`.
    ///
    /// The invariant: **a message that no carrier reaches waits at least half
    /// the rung its recipient's silence implies**, so a restart costs it one
    /// attempt rather than a climb up the whole ladder. The silence is
    /// measured from the later of the message's first send and the
    /// recipient's last receipt (`last_receipt_from`). The retry count lives
    /// only in the retry queue, which a restart empties, and an outbox entry
    /// is persisted at creation with no count, so without this every launch
    /// replayed 1 s, 2 s, 4 s, ... for every message in the backlog at once.
    /// A festival app with one member away for two days logged 1,291 resends
    /// in the four minutes after a relaunch, about eight rungs for each of
    /// 170 messages, and each resend handed a copy to the one neighbour over
    /// Bluetooth, ahead of the chat between the two phones side by side.
    /// [`RetryConfig::rung_for_age`] turns the age, measured from
    /// `first_sent_at`, which survives a restart, back into a rung.
    ///
    /// The count itself is left alone: it still says how many attempts this
    /// process made, which is what `MessageRetrying` reports, and only the
    /// wait follows the silence.
    ///
    /// A recipient some carrier reaches keeps the plain ladder: it failed for
    /// a reason that is not its absence (a full queue, a refused write), and
    /// the next attempt should come soon. A recipient that answered recently
    /// keeps it too, through the receipt clock: that is what keeps the receipt
    /// rule in `schedule_waiting_after_receipt`, which starts a count over
    /// because the recipient just answered, for a recipient past a neighbour,
    /// whom no carrier of ours reaches and who would otherwise fall back to
    /// the cap after one attempt. A message in neither outbox has no age to
    /// read and keeps the ladder.
    ///
    /// Entries whose wait comes from the floor are spread across the upper
    /// half of it by their id (hence "half" above). A restart fails a whole
    /// backlog within a few seconds, and at the cap every one of them would
    /// otherwise be due at the same instant, then again together on every
    /// later round. The spread is fixed per message, so it does not drift
    /// back together.
    ///
    /// [`RetryConfig::rung_for_age`]: offline_protocol_reliability::RetryConfig::rung_for_age
    pub(super) fn resend_delay_after_failure(&self, message: &Message, retry_count: u32) -> u64 {
        let retry = &self.config.reliability.retry;
        let ladder = retry.delay_for_retry(retry_count);
        if self.can_reach_recipient(message.recipient.as_str()) {
            return ladder;
        }
        let Some(first_sent_at) = self
            .outbox
            .get(&message.id)
            .or_else(|| self.media_outbox.get(&message.id))
            .map(|entry| entry.first_sent_at)
        else {
            return ladder;
        };
        let age_ms = Utc::now()
            .signed_duration_since(first_sent_at)
            .num_milliseconds()
            .max(0) as u64;
        // Silent since the later of the first send and the last receipt.
        let silent_ms = self
            .last_receipt_from
            .get(message.recipient.as_str())
            .map_or(age_ms, |at| {
                age_ms.min(at.elapsed().as_millis().min(u64::MAX as u128) as u64)
            });
        let rung = retry.rung_for_age(silent_ms);
        if rung <= retry_count {
            return ladder;
        }
        let floor = retry.delay_for_retry(rung);
        let spread = floor / 2;
        let offset = if spread == 0 {
            0
        } else {
            super::mesh_relay::MeshRelayGovernor::hash_of(&[&message.id.as_str()])
                % spread.saturating_add(1)
        };
        floor.saturating_sub(offset).max(ladder)
    }

    /// Records that `recipient` just acknowledged one of our messages, which
    /// restarts the silence the age floor reads
    /// ([`Self::resend_delay_after_failure`]).
    ///
    /// Bounded by the outbox: past its size, entries for recipients with
    /// nothing waiting are dropped, since only a waiting message reads them.
    pub(super) fn note_receipt_from(&mut self, recipient: &str) {
        self.last_receipt_from
            .insert(recipient.to_string(), Instant::now());
        if self.last_receipt_from.len() > crate::constants::MAX_OUTBOX_ENTRIES {
            let waiting: HashSet<&str> = self
                .outbox
                .values()
                .chain(self.media_outbox.values())
                .map(|entry| entry.message.recipient.as_str())
                .collect();
            self.last_receipt_from
                .retain(|peer, _| waiting.contains(peer.as_str()));
        }
    }

    /// The mesh offer for a **resend**: the retry queue and both outbox
    /// flushes. A resend asks the same question a first send does, so it gets
    /// the same answer as [`Self::handle_send_success`] and
    /// [`Self::handle_send_failure`]: a send no carrier took is offered to the
    /// neighbors, and so is one a carrier took for a recipient it cannot
    /// reach.
    ///
    /// Without this a message whose first attempt a carrier accepted and lost
    /// (a stream that was already dead and had not noticed) never reached the
    /// mesh at all: by the time its acknowledgement timed out the direct link
    /// was gone, every resend was refused, and each refusal only went back on
    /// the retry queue while a neighbor that could reach the recipient sat
    /// unused for the life of the outbox entry.
    ///
    /// Re-offering on every resend is bounded for the reasons the park path
    /// gives: the retry backoff bounds how often we ask, each offer spends the
    /// own-send tokens any other frame of ours does, and a neighbor that took
    /// the frame carries our re-send again only within its per-neighbor
    /// allowance for us (it has to: the recipient re-acknowledges only a
    /// re-send that reaches it). Excluding neighbors we already handed it to
    /// would be wrong, because a neighbor records an id only when it *accepts*
    /// the frame, and one that refused it (rate limit, full queue) is exactly
    /// the one a later offer should reach.
    ///
    /// A resend that reaches a neighbor a full acknowledgement timeout or more
    /// after this message's current generation began moves it to the next
    /// generation ([`RESEND_META_KEY`](super::mesh_relay::RESEND_META_KEY)).
    /// That is what carries it past forwarders that suppress the earlier
    /// copies. To them it is a new flood, and its own copies are suppressed as
    /// usual.
    ///
    /// A resend inside the timeout is one more copy of the flood before it,
    /// suppressed past the device beside us. The retry ladder resends a frame
    /// handed to the mesh after one second, then two and four, and an answer
    /// across several hops of phones takes about three: stamping every resend
    /// re-flooded the mesh for most messages that were never lost.
    /// [`RESEND_MAX_GENERATION`](super::mesh_relay::RESEND_MAX_GENERATION) ends
    /// them. A message stays at the last generation for as long as it lives, so
    /// one for a recipient who is gone crosses the mesh at most once per
    /// suppression window from then on, when forwarders have forgotten it.
    ///
    /// A generation advances only on a resend that reached someone, and by one,
    /// rather than by the clock: time spent with nobody in range is not time the
    /// mesh failed to answer. Counted by the clock, a message that waited alone,
    /// before its first hand-off or between two of them, spent every generation
    /// on the next resend, and that one flood was all it had.
    pub(super) fn offer_resend_to_mesh(&mut self, message: &Message, accepted: bool) -> usize {
        if !self.needs_mesh_copy(message.recipient.as_str(), accepted) {
            return 0;
        }
        let last = self.mesh_resend_generations.get(&message.id).copied();
        let period =
            StdDuration::from_millis(self.config.reliability.ack.default_timeout_ms.max(1));
        let generation = match last {
            None => 0,
            Some(last) if last.since.elapsed() >= period => {
                (last.generation + 1).min(super::mesh_relay::RESEND_MAX_GENERATION)
            }
            Some(last) => last.generation,
        };
        let stamped;
        let message = if generation > 0 {
            let mut resend = message.clone();
            resend.metadata.insert(
                super::mesh_relay::RESEND_META_KEY.to_string(),
                generation.to_string(),
            );
            stamped = resend;
            &stamped
        } else {
            message
        };
        let handed_to_mesh = self.offer_to_mesh(message);
        if handed_to_mesh > 0 {
            if last.is_none() {
                let retention = self.mesh_relay.config().seen.retention;
                let (outbox, media_outbox) = (&self.outbox, &self.media_outbox);
                self.mesh_resend_generations.retain(|id, resend| {
                    outbox.contains_key(id)
                        || media_outbox.contains_key(id)
                        || resend.since.elapsed() < retention
                });
            }
            let now = Instant::now();
            let resend = self
                .mesh_resend_generations
                .entry(message.id.clone())
                .or_insert(super::MeshResend {
                    generation,
                    since: now,
                    handed_at: now,
                });
            if generation > resend.generation {
                resend.generation = generation;
                resend.since = now;
            }
            resend.handed_at = now;
        }
        if handed_to_mesh > 0 {
            debug!(
                message_id = %message.id,
                recipient = %message.recipient,
                accepted,
                handed_to_mesh,
                generation,
                "Resend could not reach the recipient directly; handed it to neighbors"
            );
        }
        handed_to_mesh
    }

    /// Whether a frame for `recipient` that a carrier did (`accepted`) or did
    /// not take must also be handed to the neighbours.
    ///
    /// The one rule for a resend and a handshake frame: yes when no carrier
    /// took it, and yes when one took it for a recipient that
    /// [`Self::can_reach_recipient`] says no carrier reaches, because a
    /// carrier's `Ok` is not delivery. Two copies of it drifting apart would
    /// leave one path swallowing frames the other carries.
    fn needs_mesh_copy(&self, recipient: &str, accepted: bool) -> bool {
        !accepted || !self.can_reach_recipient(recipient)
    }

    /// Hands a locally-originated frame to nearby devices so it can travel
    /// toward a recipient we cannot reach ourselves.
    ///
    /// Returns how many neighbors took a copy. Zero means we are alone, or
    /// every neighbor refused the link — in both cases the retry ladder and the
    /// outbox remain the recovery path, exactly as before.
    ///
    /// Unlike a forwarded frame, this one is not held back: the delay before
    /// forwarding exists so neighbors holding the *same* frame do not all
    /// transmit at once, and nobody else is holding this one yet.
    pub(super) fn offer_to_mesh(&mut self, message: &Message) -> usize {
        // Deliberately not gated on `allow_relay`. That setting is about what
        // this device does for *other people* — whether it spends its battery
        // carrying their traffic. This is the device's own message, and the
        // ones it must be able to send include the acknowledgement for a
        // message it just received. Gating it here would leave a
        // relay-declining device unable to answer anything that reached it
        // across the mesh, so its sender would retransmit to exhaustion and
        // report a failure for a message that was delivered and read.

        // Never hand a self-addressed frame to the mesh. Those are the relay
        // hint frames (`__GRP_RELAY_REG__`, `__GRP_RELAY_BCAST__`), which mean
        // something only to our own bridge: a neighbor receiving one would see
        // a frame addressed to somebody else and carry it further, spending
        // airtime to deliver a control op nobody can act on. They are pinned to
        // Internet for the same reason.
        if message.recipient.as_str() == self.local_id {
            return 0;
        }

        let neighbors = self.transport_manager.mesh_neighbors();
        if neighbors.is_empty() {
            return 0;
        }

        // Ours to originate: record it as handled so a copy coming back to us
        // through the mesh is recognized and not forwarded again.
        self.mesh_relay.mark_handled(&message.id.as_str());

        // If the recipient is standing right there, hand it to them. Reached
        // here it means the ordinary send could not use that link, but trying
        // it costs one call and beats routing around the destination.
        let recipient = message.recipient.as_str();
        let targets = if neighbors.iter().any(|n| n.peer_id == recipient) {
            vec![recipient.to_string()]
        } else {
            // Full width regardless of this device's battery. Capability bias
            // narrows the fan-out for *forwarded* frames, where neighbors hold
            // copies and the sender is still retrying so the cost is
            // redundancy. This frame is ours and nobody else is holding it, so
            // the fan-out is the delivery attempt itself — and since targets
            // are chosen stably per message id, a narrowed set would be the
            // same narrowed set on every retransmission.
            self.mesh_relay.select_origination_targets(
                neighbors
                    .iter()
                    .map(|n| (n.peer_id.as_str(), n.link_quality(), n.transport)),
                &[],
                &message.id.as_str(),
            )
        };

        // The deposit request (`docs/spec/custody.md`, "What the depositor
        // writes"): a class token on this device's own sealed replication
        // frame, judged from the plaintext retained for re-sealing, written
        // only here, where the frame is handed to proven mesh neighbours
        // because the recipient is out of reach. Never toward a custodian
        // whose receipt for this frame is still live.
        let custody_class = self.custody_class_for(message);

        let mut handed_to = 0usize;
        for target in targets {
            // Metered against the same ceiling as carrying other people's
            // traffic: it is the same radio. Without this a large transfer,
            // which offers every chunk separately, would put an unbounded burst
            // on the air in one call.
            //
            // Own traffic spends from the reserve that forwarding leaves alone,
            // so a device carrying the neighborhood at its ceiling can still
            // get its own frames out — an acknowledgement above all, whose
            // absence makes a delivered message look lost to its sender.
            if !self.mesh_relay.take_own_send_token() {
                debug!(
                    message_id = %message.id,
                    "At the forwarding limit; not handing this to further neighbors"
                );
                break;
            }

            let deposit;
            let frame: &Message = match custody_class {
                Some(class) if !self.custody_suppressed_toward(&message.id, &target) => {
                    let mut stamped = message.clone();
                    stamped
                        .metadata
                        .insert(CUSTODY_META_KEY.to_string(), class.to_string());
                    deposit = stamped;
                    &deposit
                }
                _ => message,
            };

            match self.transport_manager.send_to_neighbor(&target, frame) {
                Ok(transport) => {
                    handed_to += 1;
                    debug!(
                        message_id = %message.id,
                        recipient = %message.recipient,
                        next_hop = %target,
                        transport = ?transport,
                        deposit = frame.metadata.contains_key(CUSTODY_META_KEY),
                        "Handed message to a neighbor to carry"
                    );
                }
                Err(err) => {
                    debug!(
                        message_id = %message.id,
                        next_hop = %target,
                        error = %err,
                        "Neighbor could not take the message"
                    );
                }
            }
        }

        handed_to
    }

    /// Puts a session-handshake frame (a key package or a Welcome) on its
    /// way, returning how many neighbours took a copy.
    ///
    /// Invariant: a handshake frame for a peer that no carrier is known to
    /// reach is handed to the mesh, whatever the direct send returned. A
    /// carrier's `Ok` is not that knowledge. The internet transport enqueues
    /// for any recipient, the one the relay has already said it cannot reach
    /// included, and Reticulum accepts for routing. Offering only when the
    /// direct send failed left a device with either carrier up unable to start
    /// a session with a peer only the mesh reaches: the carrier took every key
    /// package and Welcome and delivered none, and the message waiting on the
    /// session never left. This is the question
    /// [`Self::handle_send_success`] asks of every ordinary message, asked of
    /// the two frames that do not go through it.
    ///
    /// Additive, as there: a copy that also arrives through the carrier is a
    /// duplicate the receiver already absorbs. `Err` only when no carrier
    /// accepted the frame and no neighbour took it.
    pub(super) fn send_or_carry_handshake(&mut self, message: &Message) -> Result<usize> {
        let direct = self.transport_manager.send(message);
        let handed_to_mesh = if self.needs_mesh_copy(message.recipient.as_str(), direct.is_ok()) {
            self.offer_to_mesh(message)
        } else {
            0
        };
        if handed_to_mesh > 0 {
            debug!(
                recipient = %message.recipient,
                message_id = %message.id,
                handed_to_mesh,
                carrier_accepted = direct.is_ok(),
                "Handshake frame handed to neighbours to carry"
            );
        }
        match direct {
            Ok(()) => Ok(handed_to_mesh),
            Err(_) if handed_to_mesh > 0 => Ok(handed_to_mesh),
            Err(err) => Err(err),
        }
    }

    /// Confirms that a message was successfully sent by the transport layer.
    pub fn on_transport_send_confirmed(&mut self, message_id: &str) -> Result<()> {
        let Some(peer_id) = self.find_welcome_peer_by_message_id(message_id) else {
            return Ok(());
        };

        let updated = self
            .welcome_lifecycles
            .get(&peer_id)
            .cloned()
            .ok_or_else(|| Error::Other(format!("Missing welcome lifecycle for {}", peer_id)))?;

        if matches!(
            updated.state,
            WelcomeDeliveryState::Sent | WelcomeDeliveryState::Expired
        ) {
            return Ok(());
        }

        // A relay DeliveryError verdict outranks a late wire confirm: the
        // socket write succeeded, but the relay saw the frame and dropped it
        // (recipient offline). When the verdict raced ahead of this confirm,
        // the record is already parked `Failed`/`PeerUnreachable`; letting
        // the confirm proceed would resurrect the false `Sent` the verdict
        // just corrected — and emit welcome_send_succeeded *after* the
        // corrective welcome_send_failed. Any legitimate new send attempt
        // moves the record to `SendAttempted` first, so `Failed` here means
        // this confirm belongs to the very send the relay already failed.
        if updated.state == WelcomeDeliveryState::Failed
            && updated.last_reason_code == Some(crate::events::WelcomeReasonCode::PeerUnreachable)
        {
            return Ok(());
        }

        // A wire confirm for a reachability probe must not upgrade the
        // record to `Sent`. With a live unreachable-park counter the send in
        // flight IS the escalating probe — every reachability edge clears the
        // counter before sending anything else — and the socket write
        // succeeding adds nothing the park didn't already know. Whenever the
        // relay's push fallback succeeds it returns no `DeliveryError` at
        // all, so a probe marked `Sent` here would go quiet forever:
        // `next_retry_at` cleared below, `Sent` outside every retry scan, and
        // `rearm_welcome_for_peer` a no-op on it — the exact edge-only dead
        // end the probe exists to close, reachable only through this bridge
        // confirm (mesh carriers never wire-confirm). Leaving the record
        // `SendAttempted` keeps the confirm deadline armed: a relay verdict
        // re-parks it, and an accepted-but-unanswered frame resolves at the
        // confirm timeout, which re-parks via
        // `welcome_probe_repark_permitted`. Genuine delivery still converges
        // regardless — the peer proving the session marks the welcome `Sent`
        // through `confirm_session_state`. This also withholds the
        // `welcome_send_succeeded` a probe's socket write would otherwise
        // emit, which the next verdict or timeout would only have to correct.
        if matches!(updated.state, WelcomeDeliveryState::SendAttempted)
            && updated.unreachable_parks > 0
        {
            return Ok(());
        }

        {
            let record = self.welcome_lifecycles.get_mut(&peer_id).ok_or_else(|| {
                Error::Other(format!("Missing welcome lifecycle for {}", peer_id))
            })?;
            record.next_retry_at = None;
            record.last_reason_code = None;
            record.last_transport_error = None;
        }
        self.transition_welcome_state(&peer_id, WelcomeDeliveryState::Sent, "transport_confirmed")?;

        let sent_snapshot = self
            .welcome_lifecycles
            .get(&peer_id)
            .cloned()
            .ok_or_else(|| Error::Other(format!("Missing welcome lifecycle for {}", peer_id)))?;
        if let Ok(state) = lock_shared_state(&self.shared_state) {
            state.emit_event(Event::welcome_send_succeeded(
                peer_id.clone(),
                sent_snapshot.welcome_message.id.as_str().to_string(),
                sent_snapshot.group_id,
                sent_snapshot.attempt,
            ));
        }

        // The welcome is now confirmed as sent. Send a confirmation probe
        // immediately so the session can be confirmed without waiting for the
        // next process() tick — an optimistic fast-path for the common case
        // where the transport confirms promptly.
        self.send_session_confirmation_probe(&peer_id, "transport_confirmed");

        Ok(())
    }

    /// Handles asynchronous transport send failures for pending welcome
    /// sends and outbound connection requests.
    pub fn on_transport_send_failed(
        &mut self,
        message_id: &str,
        transport_error: Option<String>,
    ) -> Result<()> {
        self.on_transport_send_failed_via(message_id, transport_error, None)
    }

    /// [`Self::on_transport_send_failed`] with the carrier that reported it.
    ///
    /// The carrier is what turns a failure into a *fact*: "the recipient is
    /// not reachable" is meaningless on its own, since a device may hold
    /// several carriers and only one of them is making the claim. Bridges that
    /// know which transport answered pass it; the plain form above keeps
    /// working for callers that do not, and records no fact rather than
    /// guessing one.
    pub fn on_transport_send_failed_via(
        &mut self,
        message_id: &str,
        transport_error: Option<String>,
        carrier: Option<TransportType>,
    ) -> Result<()> {
        // Classified at the boundary, once, and never carried past it.
        //
        // The platform bridges build this string from the relay's own
        // `DeliveryError.reason` (`recipient_unreachable: <relay text>`), and
        // the Nostr bridge from a relay's `OK` rejection text — remote-chosen,
        // unbounded, and downstream of here it reaches three event fields the
        // telemetry scrubber ships verbatim, each beside a recipient it
        // hashes. Even the honest relay renders the peer into its wording.
        //
        // The token itself is load-bearing and survives: the two prefix tests
        // below and the DM park key on `recipient_unreachable`, so classifying
        // to the bare token keeps every protocol decision intact and drops
        // only the prose. The raw string stays in this one device log.
        if let Some(raw) = transport_error.as_deref() {
            debug!(
                message_id = %message_id,
                transport_error = %raw.chars().take(256).collect::<String>(),
                "Platform reported a send failure"
            );
        }
        let transport_error = transport_error
            .as_deref()
            .map(classify_transport_send_error);
        // Whether the relay's mailbox holds this frame is orthogonal to why
        // the socket write missed, and it changes exactly one thing: a parked
        // plain DM needs no reachability probe, because the relay re-sends the
        // held copy on the recipient's next connection. So it is lifted out
        // here and the token normalized onto the vocabulary the rest of this
        // function already speaks — which is what leaves connection requests
        // and Welcomes on the paths they are on today.
        let stored = matches!(
            transport_error,
            Some(SEND_FAIL_REASON_RELAY_STORED | SEND_FAIL_REASON_RELAY_PUSHED_STORED)
        );
        let transport_error = match transport_error {
            Some(SEND_FAIL_REASON_RELAY_STORED) => Some(SEND_FAIL_REASON_RECIPIENT_UNREACHABLE),
            Some(SEND_FAIL_REASON_RELAY_PUSHED_STORED) => Some(SEND_FAIL_REASON_RELAY_PUSHED),
            other => other,
        };
        // A relay push is not a failure, so it is handled before either typed
        // branch below can read it as one: a connection request would be
        // fast-failed as undeliverable and a Welcome moved to `Failed`, both
        // for a frame the push may have delivered.
        if transport_error == Some(SEND_FAIL_REASON_RELAY_PUSHED) {
            self.park_relay_pushed_dm(message_id, carrier, stored);
            return Ok(());
        }
        // Connection requests first: the relay's "recipient offline"
        // DeliveryError is the only fast, authoritative failure signal a
        // request gets (there is no ACK from an offline peer — the app
        // would otherwise wait out the full retry budget for a generic
        // message_failed). Non-unreachable errors stay with the generic
        // retry machinery: the request is queued/retried and may still
        // deliver.
        if let Some(pending) = self.pending_connection_requests.get(message_id) {
            // The TTL must hold at read time too: the insert-path prune only
            // runs on the next `send_connection_request`, so an idle map can
            // hold an entry far past the correlation window — a failure
            // signal that stale belongs to a request the app has long
            // stopped waiting on and must not fire the event.
            if pending.sent_at.elapsed() > PENDING_CONNECTION_REQUEST_TTL {
                self.pending_connection_requests.remove(message_id);
            } else {
                let unreachable = transport_error == Some(SEND_FAIL_REASON_RECIPIENT_UNREACHABLE);
                if unreachable {
                    let recipient = pending.recipient.clone();
                    self.pending_connection_requests.remove(message_id);
                    warn!(
                        recipient = %recipient,
                        message_id = %message_id,
                        "Connection request undeliverable: recipient unreachable"
                    );
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        state.emit_event(Event::connection_request_undeliverable(
                            recipient,
                            message_id.to_string(),
                            transport_error.unwrap_or(SEND_FAIL_REASON_TRANSPORT),
                        ));
                    }
                    return Ok(());
                }
            }
        }

        let Some(peer_id) = self.find_welcome_peer_by_message_id(message_id) else {
            // Not a connection request, not a welcome: a plain DM or media
            // chunk. Surface the relay's verdict and park plain DMs so the
            // ACK retry budget stops burning against an offline peer.
            self.handle_recipient_unreachable_for_message(
                message_id,
                transport_error,
                carrier,
                stored,
            );
            return Ok(());
        };
        // A reason tagged "recipient_unreachable" (the internet bridge's
        // translation of the relay's DeliveryError) is authoritative proof
        // the frame was dropped: the carrier is up but *this peer* is not on
        // it. It must be handled even for records already wire-confirmed
        // (`Sent`) — the bridge confirms on socket-write success, before the
        // relay can answer, so the DeliveryError normally arrives when the
        // record is already Sent and the plain failure path below would
        // no-op on it, stranding a false `Sent`.
        let peer_unreachable = transport_error == Some(SEND_FAIL_REASON_RECIPIENT_UNREACHABLE);
        if peer_unreachable {
            if let Some(carrier) = carrier {
                self.reachability.record(
                    &peer_id,
                    carrier,
                    Claim::Unreachable,
                    FactSource::GatewayVerdict,
                    Instant::now(),
                );
            }
            // A held verdict that finds its Welcome already `Failed` is the
            // second report of one send, not a second failure. The bridges
            // report the id a `stored` verdict names even after that
            // recipient's in-flight set was drained, because for a plain DM
            // the second report is what retires the probe the first one
            // scheduled. So a Welcome anywhere but first in a burst is failed
            // by the drain as `recipient_unreachable`, then reported again as
            // `relay_stored` by its own verdict. Applied twice, the failure
            // climbs two rungs of the Welcome ladder for one send and tells
            // the app `welcome_send_failed` twice.
            //
            // `Failed` is what identifies the repeat: a resend moves the record
            // to `SendAttempted` before it writes, so the verdict for a fresh
            // send never finds it there. Holding the frame changes nothing for
            // a Welcome, which keeps its own ladder either way, so skipping the
            // repeat loses nothing. The fact above is still recorded, because
            // the relay did say it again.
            if stored
                && self
                    .welcome_lifecycles
                    .get(&peer_id)
                    .is_some_and(|record| record.state == WelcomeDeliveryState::Failed)
            {
                debug!(
                    peer_id = %peer_id,
                    message_id = %message_id,
                    "Held verdict for a Welcome this send already failed; not failing it twice"
                );
                return Ok(());
            }
            return self.apply_recipient_unreachable_failure(&peer_id, transport_error);
        }
        let reason = crate::events::WelcomeReasonCode::TransportUnavailable;
        // No raw error is available on this async path, so infer no-carrier
        // from live connectivity: with no transport currently available the
        // peer is simply unreachable and the Welcome must be kept alive, not
        // aged.
        let no_carrier = self.transport_manager.get_available_transports().is_empty();
        let _ = self.apply_welcome_send_failure(
            &peer_id,
            reason,
            transport_error,
            no_carrier,
            "transport_failed",
        )?;
        Ok(())
    }

    /// Handles a relay `recipient_unreachable` verdict for a plain DM or
    /// media chunk: emits the non-terminal [`Event::MessageUndeliverable`],
    /// then *parks* plain DMs.
    ///
    /// Parking drops the pending ACK and the retry-queue entry while the
    /// outbox entry stays put — exactly the "stranded" state every re-drive
    /// edge already flushes (`flush_outbox_all` on reconnect/start,
    /// `flush_outbox_for_peer_via` on discovery and presence-online, the latter
    /// fed by [`Self::presence_watch_peers`]). Without the park, the offline
    /// peer's missing ACK burns the full `max_retries` budget in minutes
    /// (`process_timed_out_acks`) and settles a 7-day outbox message
    /// terminally; a re-driven send re-registers a fresh ACK, so the budget
    /// normally burns only against a peer believed reachable. The exception
    /// is the reachability probe below: its send re-enters the ACK machinery
    /// but may never earn a relay verdict (a mesh carrier cannot produce one
    /// at all), so exhaustion with a live park counter *re-parks* instead of
    /// settling ([`Self::try_repark_exhausted_dm`]). Settlement is reserved
    /// for delivery or outbox-lifetime expiry.
    ///
    /// The park always keeps a timed reachability probe whose interval
    /// escalates per consecutive park (15s → 600s cap, per-peer counter reset
    /// on any reachability edge). It is deliberately carrier-agnostic: with a
    /// local mesh carrier the peer may be a room away — possibly already a
    /// discovered neighbor, so no future edge would fire for it — and on an
    /// internet-only device the external edges (presence rotation, reconnect)
    /// are the *only* other recovery, which leaves delivery hostage to a
    /// bridge's polling cadence. See [`Self::park_unreachable_dm`] for why
    /// probing over the relay is self-limiting.
    ///
    /// Media chunks are never parked: their offline story is retry
    /// exhaustion → transfer abort → persisted descriptor →
    /// `MediaResendRequired` with app-resupplied bytes. Messages without an
    /// outbox entry (nothing to attribute a recipient from) are skipped.
    fn handle_recipient_unreachable_for_message(
        &mut self,
        message_id: &str,
        transport_error: Option<&'static str>,
        carrier: Option<TransportType>,
        stored: bool,
    ) {
        let Some(reason) = transport_error.filter(|r| *r == SEND_FAIL_REASON_RECIPIENT_UNREACHABLE)
        else {
            return;
        };
        let Ok(parsed_id) = MessageId::from_str(message_id) else {
            return;
        };
        let (entry, is_media) = match self.outbox.get(&parsed_id) {
            Some(entry) => (entry, false),
            None => match self.media_outbox.get(&parsed_id) {
                Some(entry) => (entry, true),
                None => {
                    if !self.note_superseded_probe_verdict(&parsed_id, carrier)
                        && !self.note_discovery_query_verdict(&parsed_id, carrier)
                    {
                        debug!(
                            message_id = %message_id,
                            "Unreachable verdict for message without outbox entry, dropping"
                        );
                    }
                    return;
                }
            },
        };
        let recipient = entry.message.recipient.as_str().to_string();
        let attempt_count = entry.attempt_count;
        // A verdict for a frame the relay has already pushed is the answer to
        // our own probe (`OutboxEntry::relay_pushed`): the relay refuses to
        // notify twice, so it says `DeliveryError` for a message that may be
        // sitting delivered on the recipient's device. Everything below still
        // applies (the recipient is not on the relay, so record it, back the
        // probe off, and re-park), except the app-facing event: telling the
        // app the message is undeliverable would be exactly the claim
        // `park_relay_pushed_dm` exists not to make. Media is never pushed
        // and never parked, so the flag is only ever read off the main outbox.
        let relay_pushed = !is_media && entry.relay_pushed;
        // The verdict, recorded as a fact before anything acts on it. Parking
        // below reacts to *this* message; the fact is what lets the next send
        // to the same recipient skip a carrier that has already said no.
        if let Some(carrier) = carrier {
            self.reachability.record(
                &recipient,
                carrier,
                Claim::Unreachable,
                FactSource::GatewayVerdict,
                Instant::now(),
            );
        }
        // Media never parks, so the mesh offer the park performs for a DM has
        // to happen here instead. Cloned while the entry is still borrowed;
        // only on a verdict, so not a per-chunk cost.
        let media_frame = is_media.then(|| entry.message.clone());
        // A request asked for its session as it left, but while the relay was
        // thought to reach the peer nothing was pushed over the mesh. This is
        // the first moment it is known that the mesh is the only way.
        let request = entry
            .message
            .content
            .starts_with(offline_protocol_services::SVC_REQUEST)
            .then(|| entry.message.content.clone());
        let file_id = self
            .outbound_media_chunks
            .get(&parsed_id)
            .map(|(file_id, _)| file_id.clone());
        // If this peer is also an unconfirmed-session probe target, fold the
        // verdict into the probe schedule so it backs off (15s -> 600s) instead
        // of re-probing every 5s forever. No-op for peers that are not probe
        // targets (e.g. an ordinary DM to a confirmed peer). Done here, after
        // the `entry` borrow of `self.outbox` has ended.
        self.note_confirmation_probe_unreachable(&recipient);
        if let Some(content) = request {
            self.start_session_for_request(&recipient, &content);
        }
        if relay_pushed {
            debug!(
                message_id = %message_id,
                "Recipient unreachable for a relay-pushed DM: re-parking without notifying the app"
            );
        } else {
            warn!(
                message_id = %message_id,
                file_id = ?file_id,
                parked = !is_media,
                "Recipient unreachable for in-flight message (non-terminal)"
            );
            self.emit_event(Event::message_undeliverable(
                parsed_id.clone(),
                recipient.clone(),
                reason,
                file_id,
            ));
        }
        if let Some(frame) = media_frame {
            // The recipient is not on the relay, but they may be a few devices
            // away. A chunk keeps its pending ACK (media is never parked), so
            // an answer coming back over the mesh settles it through the
            // ordinary path — nothing else is needed here.
            let handed_to_mesh = self.offer_to_mesh(&frame);
            if handed_to_mesh > 0 {
                debug!(
                    message_id = %message_id,
                    recipient = %recipient,
                    handed_to_mesh,
                    "Relay cannot reach this chunk's recipient; handed it to neighbors"
                );
            }
            return;
        }

        self.park_unreachable_dm(&parsed_id, &recipient, attempt_count, stored);
    }

    /// Whether a platform send report also belongs in the carrier's delivery
    /// metrics (`Transport::report_send_failure`).
    ///
    /// Every report does except the two push tokens. The bridges hand the
    /// relay's `MessageSent { pushed: true }` to
    /// [`Self::on_transport_send_failed_via`] because that is their one call
    /// for "the relay answered about this id", but the relay took the frame
    /// into a device push, which is not a failed send. A wrapper that scores
    /// the report without asking here records a failure whenever the relay's
    /// answer beats the bridge's own write confirmation, against the carrier
    /// the router ranks by that ratio.
    ///
    /// `relay_stored` is not in that company: it answers a `DeliveryError`,
    /// where the write really did miss. That the mailbox kept a copy says
    /// nothing about the carrier.
    pub fn send_report_is_carrier_failure(reason: Option<&str>) -> bool {
        !matches!(
            reason.map(classify_transport_send_error),
            Some(SEND_FAIL_REASON_RELAY_PUSHED | SEND_FAIL_REASON_RELAY_PUSHED_STORED)
        )
    }

    /// Handles the relay's `MessageSent { pushed: true }` answer: the recipient
    /// has no live socket, and the frame went out in a push notification.
    ///
    /// A plain DM is parked exactly as for a `DeliveryError`: without the park
    /// the missing ACK burns the retry budget to a terminal `message_failed`.
    /// If the push did deliver, the recipient's acknowledgement settles the
    /// parked entry (`settle_dm_without_pending_ack`).
    ///
    /// `stored` is the relay saying its mailbox also holds the frame
    /// (`MessageSent { pushed: true, stored: true }`, reported as
    /// [`SEND_FAIL_REASON_RELAY_PUSHED_STORED`]). It reaches
    /// [`Self::park_unreachable_dm`] and nothing else: the park is identical
    /// but for its recovery, which becomes the relay's own redelivery instead
    /// of a timed probe. Without it — an older relay, a mailbox turned off, a
    /// store that failed — the probe stands, because then a lost push really
    /// does mean nothing re-delivers the frame when the recipient reconnects.
    ///
    /// Two differences from the `DeliveryError` path, both because the push
    /// may have delivered the frame:
    ///
    /// - **Plain DMs only.** A connection request keeps its typed tracking and
    ///   a Welcome its lifecycle, both awaiting the acknowledgement or session
    ///   confirmation a delivered push produces. `is_parkable_plain_dm`
    ///   excludes both, and media chunks are never in `outbox`.
    /// - **No `MessageUndeliverable`, now or on any later probe.** The app
    ///   would be told a message is undeliverable when it may already have
    ///   arrived. The park's timed probe resends the same id, and the relay
    ///   answers a retry of a pushed message with `DeliveryError` rather than
    ///   a second notification, which the bridges can only report as
    ///   `recipient_unreachable`. So the entry is flagged
    ///   (`OutboxEntry::relay_pushed`, persisted) and
    ///   [`Self::handle_recipient_unreachable_for_message`] re-parks a flagged
    ///   entry silently. Without the flag the guarantee would last exactly
    ///   one probe interval.
    ///
    /// The flag also bounds the entry: it is dropped, silently and for the
    /// same reason, once [`offline_protocol_reliability::constants::REDELIVERY_WINDOW_MS`]
    /// has passed since `first_sent_at`, in process (`cleanup_outbox`) and at
    /// restore alike. Neither the sliding lifetime nor the restore refresh
    /// extends it — a re-send past the relay's push-claim TTL is a second
    /// visible notification, and past the recipient's dedup window it is a
    /// replay that fails to decrypt and is never acknowledged.
    fn park_relay_pushed_dm(
        &mut self,
        message_id: &str,
        carrier: Option<TransportType>,
        stored: bool,
    ) {
        let Ok(parsed_id) = MessageId::from_str(message_id) else {
            return;
        };
        if !self.is_parkable_plain_dm(&parsed_id) {
            if !self.note_superseded_probe_verdict(&parsed_id, carrier) {
                self.note_discovery_query_verdict(&parsed_id, carrier);
            }
            return;
        }
        let Some(entry) = self.outbox.get_mut(&parsed_id) else {
            return;
        };
        let recipient = entry.message.recipient.as_str().to_string();
        let attempt_count = entry.attempt_count;
        // As in `handle_recipient_unreachable_for_message`.
        let request = entry
            .message
            .content
            .starts_with(offline_protocol_services::SVC_REQUEST)
            .then(|| entry.message.content.clone());
        let newly_pushed = !entry.relay_pushed;
        entry.relay_pushed = true;
        if newly_pushed {
            // Re-persisted on the flip only: the entry was written when it
            // was created, and the flag has to survive a restart for the
            // silent re-park to hold on the first probe after one.
            if let Some(entry) = self.outbox.get(&parsed_id) {
                self.persist_outbox_entry(entry);
            }
        }
        // The relay has said this recipient is not on it, which is the same
        // fact a `DeliveryError` records, and the same thing the probe backoff
        // keys on.
        if let Some(carrier) = carrier {
            self.reachability.record(
                &recipient,
                carrier,
                Claim::Unreachable,
                FactSource::GatewayVerdict,
                Instant::now(),
            );
        }
        self.note_confirmation_probe_unreachable(&recipient);
        if let Some(content) = request {
            self.start_session_for_request(&recipient, &content);
        }
        debug!(
            message_id = %message_id,
            stored = stored,
            "Relay pushed a DM to an offline recipient; parking it"
        );
        self.park_unreachable_dm(&parsed_id, &recipient, attempt_count, stored);
    }

    /// The park action shared by the relay-verdict path
    /// ([`Self::handle_recipient_unreachable_for_message`]) and the
    /// exhausted-probe path ([`Self::try_repark_exhausted_dm`]): drops the
    /// pending ACK and any scheduled retry so nothing burns budget against
    /// the offline peer, offers the frame to the mesh, then schedules the
    /// escalating reachability probe.
    ///
    /// `stored` drops that last step. The relay's mailbox is holding the
    /// frame and will deliver it on the recipient's next connection, so the
    /// park keeps everything that stops budget burning and adds no traffic of
    /// its own; recovery is the relay's drain, with the reachability edge
    /// behind it as for every parked frame. Everything the probe rationale
    /// below argues for still holds for an unheld frame.
    ///
    /// Two things that rationale does *not* cover, both deliberate:
    ///
    /// - **What is actually saved is the rungs, not the re-drive.** The edge
    ///   fires on any reconnect, not only on an eviction, and
    ///   [`Self::flush_outbox_for_peer_via`] selects on "in the outbox, not
    ///   awaiting an ACK" — so a returning peer re-drives a held frame
    ///   alongside the relay's own drain, exactly as it would an unheld one.
    ///   Dedup collapses the pair. What the flag removes is the 15s→600s
    ///   ladder *while the peer is away*, which is the traffic the relay asks
    ///   senders not to generate. It follows that past the mailbox's own
    ///   retention the delivery guarantee is that edge and the outbox
    ///   lifetime — the same trade `edge_driven_unreachable_dm` opts into for
    ///   every parked frame, taken unconditionally here because the mailbox is
    ///   already committed to the redelivery.
    /// - **`stored` is not persisted on the entry, unlike
    ///   `OutboxEntry::relay_pushed`.** Nothing needs it to be: a restart
    ///   re-drives the outbox, the relay answers `stored` again for a frame it
    ///   still holds, and the park is re-derived from that answer — whereas
    ///   `relay_pushed` has to survive, because it suppresses an app-facing
    ///   event no later answer would restate. Persisting this one would also
    ///   be wrong on its own terms: it records what the relay's mailbox held
    ///   at park time, and the mailbox can evict between then and the next
    ///   launch, so a restored flag would suppress the probe on the strength
    ///   of a copy that may be gone.
    ///
    /// The mesh offer is here rather than at either caller so both parks make
    /// it, and because this is where the frame is already at hand. Its rationale
    /// is inline below; the short version is that a relay verdict is the only
    /// per-peer reachability fact this device ever receives, and it says the
    /// recipient is somewhere the relay cannot go.
    ///
    /// The probe is carrier-agnostic — DORS picks its transport like any
    /// other send — because an internet-only device is the common
    /// configuration, not an exotic one, and parking it edge-only leaves the
    /// message with *no* self-recovery at all: no pending ACK to time out, no
    /// retry entry, nothing on a timer. Recovery then depends entirely on an
    /// external reachability edge (`flush_outbox_all` on reconnect/start, or
    /// a presence-online answer), i.e. on a bridge's presence-polling cadence
    /// — tens of seconds to minutes, and nothing at all for a headless
    /// consumer that never polls presence.
    ///
    /// Probing over the relay is self-limiting in every outcome, which is why
    /// no carrier guard is needed:
    /// - the peer is still offline and the relay's push fallback fails → a
    ///   fresh `DeliveryError` re-enters this park, escalating the interval
    ///   (15s → 600s cap) and re-emitting the non-terminal
    ///   [`Event::MessageUndeliverable`];
    /// - the relay's push fallback succeeds → the relay answers
    ///   `MessageSent { pushed: true }`, which parks the message again
    ///   ([`Self::park_relay_pushed_dm`]) and escalates the interval. That
    ///   happens once per push: the relay remembers which
    ///   `(sender, recipient, message_id)` triples it has pushed, for 7 days
    ///   (one day on older relays), and answers a repeat inside that window
    ///   with `DeliveryError`
    ///   (`already_pushed`) instead of a second notification. The outbox id
    ///   is stable across every probe, so each later rung earns that
    ///   `DeliveryError`, which re-parks the entry silently
    ///   (`OutboxEntry::relay_pushed`) rather than re-emitting
    ///   [`Event::MessageUndeliverable`] for a frame the push may have
    ///   delivered;
    /// - the peer is back → the probe *is* the delivery, which beats waiting
    ///   for any presence edge.
    ///
    /// The counter is per-*peer* while the probes are per-*message*: a burst
    /// of N DMs to one offline peer escalates the shared ladder once per
    /// park, so no individual message climbs 15s → 600s — the Nth already
    /// starts high on it. The compensating edge is delivery: an ACK for any
    /// one of the peer's DMs re-drives the rest immediately
    /// ([`Self::handle_ack_message`]) instead of leaving them on their
    /// escalated timers.
    ///
    /// Relay traffic is bounded differently in each of those branches, and
    /// the difference matters for capacity planning now that the whole
    /// internet-only fleet is on this path:
    /// - verdict branch: the escalation is the bound — one frame per interval
    ///   per parked *message*, settling at one per 600s;
    /// - accepted branch: the probe registers a fresh ACK, and
    ///   [`crate::protocol::OfflineProtocol::process_retry_queue`] seeds that
    ///   ACK with the retry-queue entry's carried count (`retry_count + 1`)
    ///   rather than letting it restart at 0. A probe whose entry is fresh (a
    ///   reachability edge re-drove it with a new budget) still walks the full
    ///   ladder — up to `max_retries` sends, 1s → 300s backoff, ~800s
    ///   cumulative on the defaults — but a probe whose entry already carries
    ///   backoff resumes near its current position and re-parks after roughly
    ///   one more timeout instead of replaying the 1s floor. Plan relay
    ///   capacity against the fresh-entry number; the carried case only sends
    ///   less. Either way `try_repark_exhausted_dm` re-parks it at the
    ///   escalated interval. The carry-forward is load-bearing: without it a
    ///   never-ACKing (offline) recipient's probe pins `delay_for_retry` at
    ///   its 1s floor and floods the relay ~once per second.
    ///
    /// The outbox lifetime bounds the entry itself — and note the probe
    /// refreshes `last_sent_at` on every send, so the sliding 7-day window
    /// stops binding and settlement moves out to the absolute cap
    /// ([`crate::constants::OUTBOX_ABSOLUTE_LIFETIME_FACTOR`] × the lifetime),
    /// or, for a relay-pushed entry, to its fixed redelivery window (see
    /// [`Self::park_relay_pushed_dm`]).
    /// Note also that a probe can be routed onto the relay when a mesh
    /// carrier is up — DORS has always been free to choose it — so this path
    /// is not new behavior for the relay, only newly reachable on
    /// internet-only devices.
    ///
    /// The counter increment is unconditional for the same reason: it is what
    /// arms [`Self::try_repark_exhausted_dm`], so a probe that exhausts its
    /// ACK budget re-parks instead of settling terminally.
    fn park_unreachable_dm(
        &mut self,
        message_id: &MessageId,
        recipient: &str,
        attempt_count: u32,
        stored: bool,
    ) {
        // Park: no pending ACK to time out, no backoff-scheduled resend.
        self.ack_manager.remove_ack(message_id);
        self.retry_queue.remove(&message_id.as_str());

        let parks = {
            let count = self
                .dm_unreachable_parks
                .entry(recipient.to_string())
                .or_insert(0);
            *count = count.saturating_add(1);
            *count
        };
        // parks >= 1 here; shift clamped so 15 << 6 = 960 is the largest
        // pre-cap value — no overflow risk.
        let retry_in_secs = (WELCOME_NO_CARRIER_RETRY_SECS << (parks - 1).min(6))
            .min(WELCOME_UNREACHABLE_RETRY_CAP_SECS);
        let mut handed_to_mesh = 0usize;
        if let Some(entry) = self.outbox.get(message_id) {
            let message = entry.message.clone();
            // Ask the neighbors. The relay has just told us something no local
            // transport status can: that *this peer* is not on it. That is the
            // peer-specific fact `can_reach_without_carrying` cannot supply —
            // it answers yes for every recipient while an infrastructure
            // carrier is up, which is why the send-time offer never fires on an
            // online device and why the whole mixed-neighborhood case (an
            // online sender, a recipient reachable only across the mesh) used
            // to wait here for a peer that was never going to come online.
            //
            // Additive, exactly like the send-time offer: the outbox entry and
            // the probe below stand either way, since a neighbor taking a copy
            // is not proof of arrival. What settles it is the acknowledgement
            // coming back — over the mesh, for a message the relay could not
            // deliver, which is why parked DMs must be settleable without a
            // pending ACK (`settle_dm_without_pending_ack`). Without that arm this
            // offer would deliver messages the sender never learns about.
            //
            // Re-offering on every park is bounded by construction: the
            // escalation (15s → 600s) bounds how often we ask, each offer
            // spends the same own-send tokens as any other frame of ours, a
            // neighbor that already carried the id takes our re-send again
            // only within its per-neighbor allowance for us, and every device
            // further on suppresses the id for the whole `RelaySeenCache`
            // retention window.
            handed_to_mesh = self.offer_to_mesh(&message);
            // Default: keep the documented perpetual timed probe (15s->600s cap
            // on every carrier). Opt-in (`edge_driven_unreachable_dm`): after a
            // bounded number of probes, stop the timer and leave the message in
            // the outbox edge-driven — re-driven only when the peer next proves
            // reachable (inbound frame / presence-online -> on_neighbor_discovered
            // -> flush_outbox_for_peer_via). This zeroes steady-state relay
            // traffic to a durably-gone peer, at the cost of the timed-probe
            // self-recovery guarantee for a silent returning peer.
            // `stored`: the relay's mailbox holds this frame and re-sends it
            // on the recipient's next connection, so the probe has nothing
            // left to achieve — it would re-store the same row, once per rung,
            // for as long as the peer stays away. Edge-driven unconditionally
            // here, not behind `edge_driven_unreachable_dm`: that opt-in
            // trades away a delivery guarantee, while this is the one case
            // where something else already carries it.
            let edge_driven = stored
                || (self.config.reliability.retry.edge_driven_unreachable_dm
                    && parks > crate::protocol::types::DM_UNREACHABLE_PROBE_LIMIT);
            if !edge_driven {
                let _ = self.retry_queue.enqueue_with_delay(
                    message,
                    attempt_count,
                    (retry_in_secs * 1000) as u64,
                );
            }
        }
        debug!(
            message_id = %message_id,
            recipient = %recipient,
            retry_in_secs = retry_in_secs,
            parks = parks,
            handed_to_mesh,
            stored = stored,
            "Parked unreachable DM"
        );
    }

    /// Re-parks a plain DM whose ACK retry budget just exhausted while its
    /// recipient still holds a live unreachable-park counter, returning
    /// `true` when the caller (`handle_max_retries_exceeded`) must skip
    /// terminal settlement.
    ///
    /// A live counter means the relay declared the peer offline and no
    /// reachability edge has fired since (every edge clears it), so the
    /// exhausted budget was burnt by reachability probes — sends that succeed
    /// locally without proving the peer is back — not by a peer believed
    /// reachable. Over a mesh carrier such a probe can never earn a relay
    /// verdict at all; over the relay a verdict normally re-parks the message
    /// (resetting its ACK budget) well before exhaustion, so reaching here on
    /// an internet-only device means the probes were accepted for delivery
    /// but never answered. Settling terminally here would
    /// reintroduce the ~15-minute `message_failed` the park exists to
    /// prevent; re-parking keeps settlement reserved for delivery or
    /// outbox-lifetime expiry (the escalation cap bounds probe traffic, the
    /// outbox lifetime + absolute cap bound the entry itself).
    ///
    /// Deliberately narrow: pending connection requests keep their typed
    /// terminal path, welcomes keep their own lifecycle, and media chunks
    /// (never in `outbox`, and never counted) keep retry exhaustion →
    /// transfer abort → `MediaResendRequired`.
    pub(super) fn try_repark_exhausted_dm(&mut self, message_id: &MessageId) -> bool {
        if !self.is_parkable_plain_dm(message_id) {
            return false;
        }
        let Some(entry) = self.outbox.get(message_id) else {
            return false;
        };
        let recipient = entry.message.recipient.as_str();
        if !self.dm_unreachable_parks.contains_key(recipient) {
            return false;
        }
        let recipient = recipient.to_string();
        let attempt_count = entry.attempt_count;
        debug!(
            message_id = %message_id,
            recipient = %recipient,
            "ACK budget exhausted by reachability probes; re-parking instead of settling"
        );
        // Not `stored`: a held DM is never probed, so it does not burn an ACK
        // budget and does not arrive here. Anything that does got here by
        // probing, and keeps the probe it was re-parked from.
        self.park_unreachable_dm(message_id, &recipient, attempt_count, false);
        true
    }

    /// True when `message_id` is a plain DM eligible for the
    /// unreachable-park machinery: not a pending connection request (typed
    /// terminal path), not an MLS welcome (own lifecycle), and still present
    /// in the outbox. Media chunks live in `media_outbox`, so they never
    /// pass the outbox check.
    pub(super) fn is_parkable_plain_dm(&self, message_id: &MessageId) -> bool {
        if self
            .pending_connection_requests
            .contains_key(&message_id.as_str())
        {
            return false;
        }
        if self
            .find_welcome_peer_by_message_id(&message_id.as_str())
            .is_some()
        {
            return false;
        }
        self.outbox.contains_key(message_id)
    }

    /// Cancels the in-flight probe state (pending ACK + scheduled retry) of
    /// every parkable plain DM addressed to `peer_id`, so a
    /// reachability-edge flush can re-drive them.
    ///
    /// Only acts when the peer holds a live unreachable-park counter: a
    /// live counter means the relay declared the peer offline and no edge
    /// has fired since, so a pending ACK on the peer's DMs belongs to a
    /// reachability probe — a send that locally succeeded but has not been
    /// answered — not to a delivery in good standing.
    /// Without this cancel, the flush edges' awaiting-ACK filters skip
    /// exactly the probing messages while still clearing the counter,
    /// stranding them on minutes-scale ACK backoff after the relay already
    /// reported the peer online — and, with the counter gone, exposing them
    /// to terminal settlement on exhaustion (`try_repark_exhausted_dm`
    /// finds nothing). Canceling an ACK that was genuinely about to arrive
    /// is safe: receivers dedupe and re-ACK duplicates.
    ///
    /// Does NOT clear the counter itself — the flush edge owns that reset,
    /// after this runs.
    pub(super) fn cancel_probe_state_for_parked_peer(&mut self, peer_id: &str) {
        if !self.dm_unreachable_parks.contains_key(peer_id) {
            return;
        }
        let probing: Vec<MessageId> = self
            .outbox
            .values()
            .filter(|entry| entry.message.recipient.as_str() == peer_id)
            .map(|entry| entry.message.id.clone())
            .collect();
        for message_id in probing {
            if !self.is_parkable_plain_dm(&message_id) {
                continue;
            }
            self.ack_manager.remove_ack(&message_id);
            self.retry_queue.remove(&message_id.as_str());
        }
    }

    /// Classifies an outbound internet frame as a server-plane control op the
    /// platform bridge should translate to (or mirror as) a relay-native
    /// message instead of an opaque `SendMessage`.
    ///
    /// Returns `(op, payload)` where `payload` is the JSON after the prefix
    /// (empty string for payload-less ops). `None` means normal traffic —
    /// send verbatim.
    ///
    /// Ops and their bridge semantics:
    /// - `group_relay_register` / `group_relay_broadcast` — self-addressed
    ///   relay hints (`send_group_message` optimization); REPLACE with
    ///   relay-native `CreateGroup`+member deltas / `SendGroupMessage`. The
    ///   relay does not intercept content prefixes, so untranslated frames
    ///   would be echoed back uselessly.
    /// - `group_mls_leave` — TAP, don't replace: the per-member leave
    ///   notification must still be delivered verbatim, but the bridge also
    ///   sends one relay-native `LeaveGroup` so the relay's group registry
    ///   (which feeds invite links and broadcast fan-out) doesn't go stale.
    ///
    /// Connection ops (`__CONN_REQ__`/`__CONN_ACC__`/`__CONN_REJ__`/
    /// `__CONN_CAN__`) deliberately do NOT classify: they ship verbatim as
    /// opaque `SendMessage` frames so the Ed25519 control signature in the
    /// message metadata survives to the receiver's security gate. The former
    /// relay-native translation (`SendConnectionRequest` & co.) rebuilt them
    /// unsigned on the receiving bridge, which the gate now rejects
    /// unconditionally — control traffic must be signed. Verbatim
    /// also gains the relay's push-notification fallback for offline
    /// recipients, which the relay-native connection frames never had. The
    /// cost is that pre-SDK relay clients (which only speak the relay-native
    /// frames) no longer interoperate with connection ops — an accepted
    /// trade: the SDK's internet transport is the only supported relay
    /// client.
    ///
    /// Only frames *originated by this device* classify. The mesh relays
    /// third-party messages verbatim (`try_relay_message`). The relay-hint
    /// ops additionally require the self-addressed recipient (that is how
    /// the core marks them as hints rather than traffic), so they classify
    /// only when sender AND recipient are both this device.
    ///
    /// Self-origination is proven by `hop_count == 0`, not by the `sender`
    /// field: `sender` is an unauthenticated wire field, so a mesh peer
    /// could forge `sender == self` on a frame we then relay — but
    /// `try_relay_message` increments the hop before re-sending, while every
    /// locally-originated frame leaves `send_internal_message` at hop 0.
    /// (Defense in depth: the receive loop also drops inbound frames
    /// claiming our own origin before they can reach the relay path.)
    pub fn internet_control_op(&self, message: &Message) -> Option<(&'static str, String)> {
        if message.hop_count.value() != 0 {
            return None;
        }
        let content = message.content.as_str();
        if message.sender.as_str() == self.local_id {
            if let Some(payload) = content.strip_prefix(internal_prefixes::GROUP_MLS_LEAVE) {
                return Some(("group_mls_leave", payload.to_string()));
            }
        }
        if message.sender.as_str() == self.local_id && message.recipient.as_str() == self.local_id {
            if let Some(payload) = content.strip_prefix(internal_prefixes::GROUP_RELAY_REGISTER) {
                return Some(("group_relay_register", payload.to_string()));
            }
            if let Some(payload) = content.strip_prefix(internal_prefixes::GROUP_RELAY_BROADCAST) {
                return Some(("group_relay_broadcast", payload.to_string()));
            }
        }
        None
    }

    pub(super) fn handle_outbound_media_chunk_delivered(&mut self, message_id: &MessageId) {
        let Some((file_id, chunk_index)) = self.outbound_media_chunks.remove(message_id) else {
            return;
        };

        if let Some(window) = self.outbound_media_windows.get_mut(&file_id) {
            window.on_chunk_ack(chunk_index);
        }

        let Some(transfer) = self.outbound_media_transfers.get_mut(&file_id) else {
            return;
        };

        transfer.delivered_chunks.insert(chunk_index);
        transfer.last_updated_at = Instant::now();

        let delivered_chunks = transfer.delivered_chunks.len() as u32;
        let total_chunks = transfer.total_chunks;
        let content_type = transfer.content_type;
        let recipient = transfer.recipient.clone();
        let completed = delivered_chunks == total_chunks;
        let carries_data = transfer.data_purpose.is_some();

        if !carries_data {
            if let Ok(state) = lock_shared_state(&self.shared_state) {
                state.emit_event(Event::file_progress(
                    file_id.clone(),
                    delivered_chunks,
                    total_chunks,
                ));
                if completed {
                    state.emit_event(Event::media_sent(file_id.clone(), content_type, recipient));
                }
            }
        }

        if completed {
            self.outbound_media_transfers.remove(&file_id);
            self.outbound_media_windows.remove(&file_id);
            self.remove_media_descriptor(&file_id);
        }
    }

    pub(super) fn handle_outbound_media_chunk_failed(
        &mut self,
        message_id: &MessageId,
        reason: &str,
    ) {
        let Some((file_id, _chunk_index)) = self.outbound_media_chunks.remove(message_id) else {
            return;
        };
        self.abort_outbound_media_transfer(&file_id, reason);
    }

    /// Aborts an active outbound media transfer: removes all transfer
    /// tracking (freeing its per-peer transfer slot) and emits
    /// [`Event::MediaSendFailed`] so the app learns the transfer will never
    /// complete. Idempotent — a second call for the same `file_id` is a no-op.
    ///
    /// A data-purposed transfer is the one exception to the event: it has no
    /// application-facing identity, so the report is withheld rather than
    /// naming a `file_id` the app never saw.
    pub(super) fn abort_outbound_media_transfer(&mut self, file_id: &str, reason: &str) {
        let Some(transfer) = self.outbound_media_transfers.remove(file_id) else {
            return;
        };
        self.outbound_media_chunks
            .retain(|_, (candidate_file_id, _)| candidate_file_id.as_str() != file_id);
        self.outbound_media_windows.remove(file_id);
        // A terminal abort is settled state — the app hears MediaSendFailed
        // now, so a MediaResendRequired for it after a restart would be
        // stale noise.
        self.remove_media_descriptor(file_id);
        warn!(
            file_id = %file_id,
            reason = %reason,
            "Aborting outbound media transfer"
        );
        // A data-purposed transfer has no application-facing identity to
        // fail, so reporting one would name a file_id the app has never
        // seen. The requester's own fetch expires and can be asked again,
        // and a snapshot is re-offered by the next anti-entropy exchange, so
        // nothing is stranded by staying quiet here.
        if transfer.data_purpose.is_some() {
            debug!(
                file_id = %file_id,
                reason = %reason,
                "A data-layer transfer was aborted; the asking side will retry"
            );
            return;
        }
        if let Ok(state) = lock_shared_state(&self.shared_state) {
            state.emit_event(Event::media_send_failed(
                file_id.to_string(),
                transfer.recipient,
                reason.to_string(),
            ));
        }
    }

    pub(super) fn cleanup_stale_media_state(&mut self, max_age: StdDuration) {
        let now = Instant::now();

        self.pending_media_metadata
            .retain(|_, metadata| now.duration_since(metadata.last_updated_at) <= max_age);

        let stale_outbound_file_ids: HashSet<String> = self
            .outbound_media_transfers
            .iter()
            .filter_map(|(file_id, transfer)| {
                if now.duration_since(transfer.last_updated_at) > max_age {
                    return Some(file_id.clone());
                }
                None
            })
            .collect();

        if stale_outbound_file_ids.is_empty() {
            return;
        }

        self.outbound_media_transfers
            .retain(|file_id, _| !stale_outbound_file_ids.contains(file_id));
        self.outbound_media_chunks
            .retain(|_, (file_id, _)| !stale_outbound_file_ids.contains(file_id));
        self.outbound_media_windows
            .retain(|file_id, _| !stale_outbound_file_ids.contains(file_id));
        for file_id in &stale_outbound_file_ids {
            self.remove_media_descriptor(file_id);
        }
    }

    // ========================================================================
    // ACK
    // ========================================================================

    pub(super) fn send_delivery_ack(
        &mut self,
        message: &Message,
        inbound_transport: TransportType,
    ) -> Result<()> {
        self.send_ack_with_status(message, inbound_transport, None)
    }

    /// Answers a frame that can never decrypt: a delivery ACK in shape (so a
    /// relay holding the frame drops it) carrying
    /// `ack_status = "undecryptable"`, which the sender settles without
    /// `message_delivered` (see [`Self::handle_undecryptable_ack`]). Only for
    /// a frame that asked for an answer; the plain ACK's rules otherwise apply.
    ///
    /// The one gate for every path that gives up on a frame (receive loop,
    /// queue drain, queue eviction): only a sender that advertised
    /// [`ACK_UNDECRYPTABLE_V1`](offline_protocol_sealed::ACK_UNDECRYPTABLE_V1)
    /// is answered. An older SDK reads any ACK as a delivery, so it gets what
    /// it always got (nothing) and keeps its retries.
    ///
    /// And only a frame that arrived over the internet relay. Every frame this
    /// answers failed before anything authenticated it: garbage ciphertext in
    /// a derivable session slot, or a parked frame whose sender is only a
    /// claim. Answering on a mesh or peer-stream link would tell an injector
    /// in radio range that the target is live and processing, which the
    /// threat model's acknowledgement rule withholds. The relay already knows
    /// the device is connected, and its mailbox is the one thing that
    /// redelivers a dead frame forever, so it is the one carrier answered.
    pub(super) fn send_undecryptable_ack(
        &mut self,
        message: &Message,
        inbound_transport: TransportType,
    ) {
        if inbound_transport != TransportType::Internet
            || !message.requires_ack
            || !self
                .peer_undecryptable_ack
                .contains(message.sender.as_str())
        {
            return;
        }
        let ack = match self.build_ack(message, inbound_transport, Some(ACK_STATUS_UNDECRYPTABLE)) {
            Ok(ack) => ack,
            Err(err) => {
                error!(
                    message_id = %message.id,
                    error = %err,
                    "Failed to build undecryptable ACK"
                );
                return;
            }
        };
        // Pinned to the relay, never the ACK ladder: `route_ack` falls back to
        // the mesh and to whatever DORS picks when the relay is down, and a
        // held ACK re-runs that same ladder later. Either would put this
        // answer on a radio link, where R25 says it never goes. Dropped
        // instead: the relay mailbox redelivers the frame on the next
        // connect, and the live path answers it then.
        let sent = self
            .transport_manager
            .can_address_via(TransportType::Internet, message.sender.as_str())
            && self
                .transport_manager
                .send_via_transport(&ack, TransportType::Internet)
                .is_ok();
        if !sent {
            debug!(
                message_id = %message.id,
                "Relay unavailable; undecryptable ACK dropped until the frame is redelivered"
            );
        }
    }

    fn send_ack_with_status(
        &mut self,
        message: &Message,
        inbound_transport: TransportType,
        status: Option<&str>,
    ) -> Result<()> {
        if status.is_none() && self.try_coalesce_ack(message, inbound_transport) {
            return Ok(());
        }
        let ack = self.build_ack(message, inbound_transport, status)?;
        // Only an answer the mesh took has answered a flood. One held for the
        // next carrier edge has answered nothing, and one only the relay took
        // says nothing about a sender only the mesh can reach: the copies still
        // arriving are what can get an answer to them.
        if self.route_ack(&ack, inbound_transport) == AckRoute::Mesh && status.is_none() {
            self.record_answered(Self::answered_key(message));
        }
        Ok(())
    }

    /// Whether `message` is one more relayed copy of a mesh flood this device
    /// answered moments ago ([`MESH_COPY_ANSWER_WINDOW`]).
    ///
    /// Only a copy a relay carried (hop spent, over a mesh carrier) and under
    /// a generation already answered. A copy straight from its sender, one
    /// over any other carrier, and a resend under a new generation are always
    /// answered: each may be the sender retrying because the answer was lost,
    /// and staying quiet for it turns a delivered message into a failed one.
    pub(super) fn is_answered_flood_copy(
        &self,
        message: &Message,
        inbound_transport: TransportType,
    ) -> bool {
        TransportManager::is_mesh_transport(inbound_transport)
            && message.hop_count.value() > 0
            && self
                .answered_deliveries
                .get(&Self::answered_key(message))
                .is_some_and(|at| at.elapsed() < MESH_COPY_ANSWER_WINDOW)
    }

    fn record_answered(&mut self, key: String) {
        let now = Instant::now();
        self.answered_deliveries
            .retain(|_, at| now.saturating_duration_since(*at) < MESH_COPY_ANSWER_WINDOW);
        self.answered_deliveries.insert(key, now);
    }

    /// The sender is part of it because a duplicate is answered before anything
    /// is authenticated: without it, a forged copy naming someone else as its
    /// sender would use up the answer the real sender is owed.
    fn answered_key(message: &Message) -> String {
        format!(
            "{}|{}",
            message.sender.as_str(),
            super::mesh_relay::relay_key(message)
        )
    }

    /// Holds the delivery ACK for `message` to go out with others to the same
    /// peer, when that peer reads coalesced ACKs and the frame came over a
    /// mesh link. Returns `false` when the ACK must go on its own.
    ///
    /// Only the mesh carriers: they are where a phone's ACKs were a third of
    /// the frames it sent, on a link carrying less than it was offered (the
    /// 2026-10-19 volume test). A relay frame costs a round trip to a server,
    /// not a share of a radio link. An `undecryptable` answer is never held:
    /// it is not a delivery, and only a delivery may share a frame.
    fn try_coalesce_ack(&mut self, message: &Message, inbound_transport: TransportType) -> bool {
        if !matches!(
            inbound_transport,
            TransportType::BLE | TransportType::WiFiDirect
        ) || !self.peer_coalesced_ack.contains(message.sender.as_str())
        {
            return false;
        }
        let peer = message.sender.as_str().to_string();
        if self
            .coalesced_acks_out
            .get(&peer)
            .is_some_and(|batch| batch.transport != inbound_transport)
        {
            self.flush_coalesced_acks_for(&peer);
        }
        let batch = self
            .coalesced_acks_out
            .entry(peer.clone())
            .or_insert_with(|| CoalescedAcks {
                transport: inbound_transport,
                since: Instant::now(),
                hop_count: message.hop_count.value().to_string(),
                ids: Vec::new(),
                answered_keys: Vec::new(),
            });
        let id = message.id.as_str();
        if !batch.ids.contains(&id) {
            batch.ids.push(id);
        }
        let answered_key = Self::answered_key(message);
        if !batch.answered_keys.contains(&answered_key) {
            batch.answered_keys.push(answered_key);
        }
        if batch.ids.len() >= ACK_COALESCE_MAX {
            self.flush_coalesced_acks_for(&peer);
        }
        true
    }

    /// Sends every held ACK batch older than [`ACK_COALESCE_WINDOW`].
    /// Called each tick.
    pub(super) fn flush_due_coalesced_acks(&mut self) {
        if self.coalesced_acks_out.is_empty() {
            return;
        }
        let due: Vec<String> = self
            .coalesced_acks_out
            .iter()
            .filter(|(_, batch)| batch.since.elapsed() >= ACK_COALESCE_WINDOW)
            .map(|(peer, _)| peer.clone())
            .collect();
        for peer in due {
            self.flush_coalesced_acks_for(&peer);
        }
    }

    /// Sends the ACK batch held for `peer` as one frame: the first id in
    /// [`ACK_FOR_KEY`], so even a peer that ignores [`ACK_MORE_KEY`] settles
    /// one, and the rest in [`ACK_MORE_KEY`].
    fn flush_coalesced_acks_for(&mut self, peer: &str) {
        let Some(batch) = self.coalesced_acks_out.remove(peer) else {
            return;
        };
        let Some((first, more)) = batch.ids.split_first() else {
            return;
        };
        let built = (|| -> Result<Message> {
            let ttl = TTL::new(self.config.initial_ttl).unwrap_or_else(|_| TTL::default());
            let mut builder = Message::builder(
                UserId::new(&self.local_id)?,
                UserId::new(peer)?,
                AppId::new(&self.config.app_label)?,
            )
            .content(String::new())
            .priority(MessagePriority::Low)
            .ttl(ttl)
            .requires_ack(false)
            .metadata(ACK_FOR_KEY, first.as_str())
            .metadata(ACK_HOP_COUNT_KEY, batch.hop_count.as_str())
            .metadata(ACK_TRANSPORT_KEY, Self::transport_label(batch.transport));
            if !more.is_empty() {
                builder = builder.metadata(ACK_MORE_KEY, more.join(","));
            }
            Ok(builder.build())
        })();
        let ack = match built {
            Ok(ack) => ack,
            Err(err) => {
                warn!(peer = %peer, error = %err, "Failed to build a coalesced delivery ACK");
                return;
            }
        };
        if self.route_ack(&ack, batch.transport) == AckRoute::Mesh {
            for key in batch.answered_keys {
                self.record_answered(key);
            }
        }
    }

    /// Builds the acknowledgement for `message`, optionally carrying
    /// [`ACK_STATUS_KEY`]. Routing is the caller's.
    fn build_ack(
        &self,
        message: &Message,
        inbound_transport: TransportType,
        status: Option<&str>,
    ) -> Result<Message> {
        let sender = UserId::new(&self.local_id)?;
        let recipient = message.sender.clone();
        let app_id = AppId::new(&self.config.app_label)?;
        let ttl = TTL::new(self.config.initial_ttl).unwrap_or_else(|_| TTL::default());

        let mut builder = Message::builder(sender, recipient, app_id)
            .content(String::new())
            .priority(MessagePriority::Low)
            .ttl(ttl)
            .requires_ack(false)
            .metadata(ACK_FOR_KEY, message.id.as_str())
            .metadata(ACK_HOP_COUNT_KEY, message.hop_count.value().to_string())
            .metadata(ACK_TRANSPORT_KEY, Self::transport_label(inbound_transport));
        if let Some(status) = status {
            builder = builder.metadata(ACK_STATUS_KEY, status);
        }

        Ok(builder.build())
    }

    /// Gets an acknowledgement back to whoever sent us the message it answers.
    ///
    /// The single route-selection point for every delivery ACK, direct or
    /// group. Keeping one ladder is deliberate: it has four callers across two
    /// builders, and the failure this ordering exists to prevent is silent —
    /// a copy of the ladder that drifted would look fine and lose answers.
    ///
    /// Three routes, in order:
    ///
    /// 1. **The link it arrived on**, when that carrier can actually address
    ///    the sender. Preferred because it is known to work for this peer.
    /// 2. **The mesh**, when the sender is not a direct mesh neighbor and
    ///    either nothing we hold reaches them directly *or* the message itself
    ///    arrived over a mesh carrier: the answer travels back the way the
    ///    message came, carried by the devices in between. Without this,
    ///    multi-hop delivery looks like failure to a sender who retransmits a
    ///    message we already have and read.
    /// 3. **DORS**, which picks among whatever else is available.
    ///
    /// The arrival-over-mesh half of step 2 is what makes this work in a mixed
    /// neighborhood. A frame that reached us across the mesh came from someone
    /// the mesh can reach and — having failed step 1 — someone we cannot hand it
    /// straight back to, which says nothing about whether *our* internet is up.
    /// Deciding from local carrier status alone, an online recipient answers a
    /// mesh-delivered message over the relay, where an offline sender cannot see
    /// it: delivered and read, reported failed. In that case the answer goes to
    /// the mesh **and** on to step 3, since an online sender is equally
    /// plausible and a duplicate acknowledgement costs one frame the sender's
    /// ack handling already absorbs. When nothing reaches the sender directly
    /// the mesh remains the whole answer and step 3 is skipped, as before.
    ///
    /// Step 1 is *gated on addressability* as well as on the send result. A
    /// transport returning `Ok` is not evidence the frame can arrive: a mesh
    /// carrier that enqueued for any recipient (Wi-Fi Direct did, before it
    /// refused a recipient no stream had proved) would, on the last hop of a
    /// forwarded frame, report the answer as sent toward a sender it holds no
    /// link to, and step 2 would never run. The sender's retransmissions would
    /// take the same path every time, ending in a failure report for a
    /// delivered message.
    ///
    /// An acknowledgement no route takes is held, not dropped
    /// ([`Self::hold_unrouted_ack`]): it was owed the moment the message was
    /// accepted, and the common miss is a carrier that is merely not up yet —
    /// a push-injected frame acknowledged before the relay socket has
    /// authenticated. Returns which route took it; [`AckRoute::None`] means it
    /// is held.
    fn route_ack(&mut self, ack_message: &Message, inbound_transport: TransportType) -> AckRoute {
        let route = self.try_route_ack(ack_message, inbound_transport);
        if route != AckRoute::None {
            return route;
        }
        debug!(
            ack_to = %ack_message.recipient,
            "No route back for a delivery acknowledgement; holding it for the next carrier edge"
        );
        self.hold_unrouted_ack(ack_message.clone(), inbound_transport, Instant::now());
        AckRoute::None
    }

    /// Holds an acknowledgement until [`Self::flush_unrouted_acks`]. Bounded
    /// both ways: [`MAX_UNROUTED_ACKS`] (oldest dropped first) and
    /// [`UNROUTED_ACK_TTL`]. Nothing past either is lost for good — a sender
    /// that never hears back re-sends, and the duplicate is re-ACKed.
    fn hold_unrouted_ack(&mut self, ack: Message, inbound: TransportType, held_at: Instant) {
        // One ACK answers every copy of a message, and a peer replaying it
        // while no carrier is up would otherwise spend a slot per copy.
        let acked = ack.metadata.get(ACK_FOR_KEY).cloned();
        self.unrouted_acks.retain(|(held, _, _)| {
            held.recipient != ack.recipient || held.metadata.get(ACK_FOR_KEY).cloned() != acked
        });
        if self.unrouted_acks.len() >= MAX_UNROUTED_ACKS {
            self.unrouted_acks.pop_front();
            warn!("Unrouted acknowledgement queue full; dropped the oldest");
        }
        self.unrouted_acks.push_back((ack, inbound, held_at));
    }

    /// Re-routes every held acknowledgement through the same ladder. Run on
    /// the carrier-level edge (`flush_outbox_all`: start, and every carrier's
    /// false→true), ahead of the outbox, because an ACK is what lets the
    /// peer's outbox stop re-sending to us. Still unroutable stays held, on
    /// its original clock.
    ///
    /// A peer blocked since its ACK was held gets nothing: the receive path
    /// never answers a blocked sender, so its presence is not leaked, and a
    /// held ACK must not reverse that decision late.
    pub(super) fn flush_unrouted_acks(&mut self) {
        for (ack, inbound, held_at) in std::mem::take(&mut self.unrouted_acks) {
            if held_at.elapsed() > UNROUTED_ACK_TTL
                || self.is_user_blocked(ack.recipient.as_str())
                || self.try_route_ack(&ack, inbound) != AckRoute::None
            {
                continue;
            }
            self.hold_unrouted_ack(ack, inbound, held_at);
        }
    }

    /// The ladder itself; which route took the acknowledgement.
    fn try_route_ack(
        &mut self,
        ack_message: &Message,
        inbound_transport: TransportType,
    ) -> AckRoute {
        let ack_to = ack_message.recipient.as_str().to_string();

        if self
            .transport_manager
            .can_address_via(inbound_transport, &ack_to)
            && self
                .transport_manager
                .send_via_transport(ack_message, inbound_transport)
                .is_ok()
        {
            return if TransportManager::is_mesh_transport(inbound_transport) {
                AckRoute::Mesh
            } else {
                AckRoute::Elsewhere
            };
        }

        debug!(
            ack_to = %ack_to,
            inbound_transport = ?inbound_transport,
            "Inbound transport cannot answer this sender; looking for another route"
        );

        // No route at all without help: the mesh is the entire answer.
        let no_direct_route = !self.can_reach_recipient(&ack_to);
        // Reached us through other devices, and we cannot hand it straight
        // back: the way it came is a route we know exists, whatever our own
        // carriers claim.
        let carried_to_us = TransportManager::is_mesh_transport(inbound_transport)
            && !self.transport_manager.mesh_can_address(&ack_to);

        let mut handed_to_mesh = 0usize;
        if no_direct_route || carried_to_us {
            handed_to_mesh = self.offer_to_mesh(ack_message);
            if handed_to_mesh > 0 {
                debug!(
                    ack_to = %ack_to,
                    handed_to_mesh,
                    "Handed the acknowledgement to the mesh"
                );
                if no_direct_route {
                    return AckRoute::Mesh;
                }
            }
        }

        // Neighbors took it, so the answer is on its way even though nothing
        // else could carry it.
        let sent = self.transport_manager.send(ack_message).is_ok();
        if handed_to_mesh > 0 {
            AckRoute::Mesh
        } else if sent {
            AckRoute::Elsewhere
        } else {
            AckRoute::None
        }
    }

    /// Builds and sends a delivery ACK from the group-message drain, which
    /// holds only the acked id and the original wire sender (not the full
    /// inbound [`Message`]). Mirrors [`Self::send_delivery_ack`]; the hop count
    /// is unknown at drain time and reported as 0 (sender-side metrics only).
    pub(crate) fn send_group_delivery_ack(
        &mut self,
        ack_to: &str,
        acked_message_id: &str,
        inbound_transport: TransportType,
    ) -> Result<()> {
        let sender = UserId::new(&self.local_id)?;
        let recipient = UserId::new(ack_to)?;
        let app_id = AppId::new(&self.config.app_label)?;
        let ttl = TTL::new(self.config.initial_ttl).unwrap_or_else(|_| TTL::default());

        let ack_message = Message::builder(sender, recipient, app_id)
            .content(String::new())
            .priority(MessagePriority::Low)
            .ttl(ttl)
            .requires_ack(false)
            .metadata(ACK_FOR_KEY, acked_message_id)
            .metadata(ACK_HOP_COUNT_KEY, "0")
            .metadata(ACK_TRANSPORT_KEY, Self::transport_label(inbound_transport))
            .build();

        // Same ladder as a direct-message ACK, mesh fallback included: a group
        // frame reaches its members over the same hops a DM does.
        self.route_ack(&ack_message, inbound_transport);
        Ok(())
    }

    pub(super) fn handle_ack_message(&mut self, message: &Message) {
        // A coalesced ACK is settled as the single ACKs it stands for, so
        // each id passes every check below on its own, the sender-equality
        // check first. Never on an `undecryptable` answer, which is not a
        // delivery and is never coalesced; and no more ids than a sender
        // coalesces, so a forged one reaches no further than five frames
        // could.
        if message.metadata.contains_key(ACK_MORE_KEY) {
            let mut single = message.clone();
            let more = single.metadata.remove(ACK_MORE_KEY).unwrap_or_default();
            self.handle_ack_message(&single);
            if !single.metadata.contains_key(ACK_STATUS_KEY) {
                for id in more
                    .split(',')
                    .filter(|id| !id.is_empty())
                    .take(ACK_COALESCE_MAX - 1)
                {
                    single
                        .metadata
                        .insert(ACK_FOR_KEY.to_string(), id.to_string());
                    self.handle_ack_message(&single);
                }
            }
            return;
        }
        if let Some(ack_for) = message.metadata.get(ACK_FOR_KEY) {
            if let Ok(message_id) = MessageId::from_str(ack_for) {
                // Whoever answers has to be whoever we sent it to. An
                // acknowledgement names a message id and nothing else ties it
                // to a delivery, so without this any third party that merely
                // saw the frame — a mesh carrier that took a copy, the relay —
                // settles it: the outbox entry is dropped, the retries stop and
                // the app is told `message_delivered` for a message that
                // arrived nowhere. Refusing delivery is something those parties
                // could always do; a false confirmation is the strictly worse
                // one, because it is the version the sender never finds out
                // about.
                //
                // Checked before anything is removed. The settle work below
                // starts by taking the pending ACK, and a frame rejected after
                // that point would have already cost the message its retry
                // record — turning a refused acknowledgement into the silent
                // loss this exists to prevent.
                //
                // Safe on this path — which every delivery passes through —
                // because delivery already implies the equality: a device
                // processes a frame only when its own `local_id` equals the
                // frame's recipient (`receive_message` forwards anything else),
                // and the acknowledgement it builds carries that same
                // `local_id` as its sender. A genuine confirmation therefore
                // matches whatever identifier namespace the app addresses peers
                // in — the profile before MLS initialization, the `off1…`
                // address after it.
                //
                // It is **not** authentication and must not be read as one: an
                // acknowledgement carries no signature (empty content is not a
                // security-gated prefix, and the receive loop handles it before
                // the gate would run anyway), so a forger who saw the frame saw
                // its recipient too and can simply write that name. What this
                // removes is the unattributed forgery, and the divergence
                // between the two settle paths below. Binding an
                // acknowledgement to its sender for real needs signed acks.
                if !self.ack_is_from_the_message_recipient(&message_id, message) {
                    debug!(
                        message_id = %message_id,
                        claimed_sender = %message.sender,
                        "Ignoring an acknowledgement from someone this message was not sent to"
                    );
                    return;
                }

                // Answered, not delivered: never `message_delivered`.
                if message.metadata.get(ACK_STATUS_KEY).map(String::as_str)
                    == Some(ACK_STATUS_UNDECRYPTABLE)
                {
                    self.handle_undecryptable_ack(&message_id);
                    return;
                }

                // The peer decrypted this frame, so it has reached at least
                // its place in the session, which re-opens the re-seal budget
                // up to there. Unauthenticated like the rest of this path: a
                // forged acknowledgement can only give back re-seals, which is
                // where every sender was before the budget existed.
                if let Some(mark) = self
                    .outbox
                    .get(&message_id)
                    .and_then(|entry| entry.reseal.as_ref())
                    .and_then(|provenance| provenance.seal_mark)
                {
                    if let Some(mls) = self.mls_manager.as_ref().and_then(|m| m.read().ok()) {
                        mls.note_acknowledged_seal(message.sender.as_str(), mark);
                    }
                }

                // A delivery ack settles an outbound connection request:
                // the recipient provably received it, so a later stale
                // recipient_unreachable signal must not fire a false
                // ConnectionRequestUndeliverable. Outside the ack_manager
                // branch — a duplicate ack (second transport) or one
                // arriving after retry exhaustion is still proof.
                self.pending_connection_requests
                    .remove(&message_id.as_str());
                if let Some(pending) = self.ack_manager.remove_ack(&message_id) {
                    let latency = Utc::now()
                        .signed_duration_since(pending.sent_at)
                        .num_milliseconds()
                        .max(0) as u64;

                    let hop_count = message
                        .metadata
                        .get(ACK_HOP_COUNT_KEY)
                        .and_then(|v| v.parse::<u8>().ok())
                        .unwrap_or(0);

                    let transport = message
                        .metadata
                        .get(ACK_TRANSPORT_KEY)
                        .map(|label| Self::transport_from_label(label))
                        .unwrap_or(TransportType::BLE);

                    // `latency` above is this attempt's round trip, which is
                    // what DORS scores a carrier on. The event reports how long
                    // delivery took, from the first send, as the settle path
                    // without a pending ACK already does: a message that was
                    // deferred, or re-sent after its ACK timed out, otherwise
                    // reported only its last attempt, and the two paths gave
                    // the same delivery two different latencies.
                    let outbox_entry = self.outbox.get(&message_id);
                    let delivery_latency = outbox_entry.map_or(latency, |entry| {
                        Utc::now()
                            .signed_duration_since(entry.first_sent_at)
                            .num_milliseconds()
                            .max(0) as u64
                    });
                    let app_send = outbox_entry.is_some_and(|entry| entry.app_send);

                    // Emit event if we can lock the state, but don't fail if we can't
                    if let Ok(state) = lock_shared_state(&self.shared_state) {
                        let event = Event::message_delivered(
                            message_id.clone(),
                            delivery_latency,
                            hop_count,
                            transport,
                        );
                        state.emit_settlement(event, app_send);
                        drop(state);
                    } else {
                        error!(
                            "Failed to lock shared state for ACK event, skipping event emission"
                        );
                    }

                    self.transport_manager.reset_retry_count(transport);
                    self.transport_manager.record_delivery_success(
                        transport,
                        latency.min(u32::MAX as u64) as u32,
                        hop_count,
                    );
                    self.handle_outbound_media_chunk_delivered(&message_id);
                    self.retry_queue.remove(&message_id.as_str());
                    if let Some(entry) = self.remove_outbox_entry(&message_id) {
                        // Delivery proves reachability, so the escalating
                        // unreachable-probe interval starts over. Clearing the
                        // counter is not enough on its own: it is per-peer
                        // while the probes are per-message, so a burst of DMs
                        // to an offline peer escalates the shared ladder once
                        // per park and leaves the later ones scheduled minutes
                        // out (at the 600s cap after seven). Delivery of any
                        // one of them proves the rest can go now, and on a
                        // consumer that never polls presence this ACK is the
                        // only edge that will say so. Flushing owns the
                        // counter reset — including restoring it when every
                        // re-drive fails — so this must not pre-clear it.
                        //
                        // The override is our own record of the transport the
                        // delivered send went out on (`last_transport`), which
                        // this ACK just proved reaches the peer — genuine
                        // per-transport reachability, pinning the re-drive the
                        // way presence-online pins Internet. Deliberately NOT
                        // the ACK's `transport` above: ACK_TRANSPORT_KEY is
                        // peer-supplied, and `from_label` maps any absent,
                        // stale, or hostile label to BLE — pinning a burst of
                        // sibling sends to a carrier chosen by the peer.
                        // Filtered on local availability (the transport may
                        // have dropped since the send); `None` falls back to
                        // DORS, so a missing carrier costs routing freedom,
                        // never the re-drive itself.
                        let recipient = entry.message.recipient.as_str().to_string();
                        self.note_receipt_from(&recipient);
                        if self.dm_unreachable_parks.contains_key(&recipient) {
                            let redrive_via = entry.last_transport.filter(|t| {
                                self.transport_manager
                                    .get_available_transports()
                                    .contains_key(t)
                            });
                            self.flush_outbox_for_peer_via(&recipient, redrive_via);
                        }
                    }
                } else if !self.settle_cancelled_message(&message_id, message) {
                    // No pending ACK. Ordinarily that means a duplicate answer
                    // or one arriving after the message already settled, but a
                    // parked DM has none either, nor does one the mesh carried
                    // after no carrier took it directly, and their delivery is
                    // the one this device has no other way to learn about.
                    self.settle_dm_without_pending_ack(&message_id, message);
                }
            }
        }
    }

    /// Settles an `undecryptable` answer: the recipient cannot decrypt the
    /// copy it holds. An encrypted DM is resent once, same id: re-sealed under
    /// the current session when its plaintext is still in memory (the flush
    /// path re-seals), verbatim when it is not (an entry restored after a
    /// restart). Verbatim is not futile: a frame the recipient's
    /// pending-decryption queue gave up on (TTL or overflow) was never
    /// attempted, so the same ciphertext decrypts once the session is up.
    /// Failing it here instead would turn a recoverable drop into a terminal
    /// one, and since a parked frame's sender is unauthenticated, anyone
    /// able to fill the queue could trigger that. A second answer for an id
    /// already resent leaves the entry to its retry ladder, which re-seals on
    /// every attempt it can and ends in `message_failed` at max retries: that
    /// bounds two devices trading answers and resends at network speed, and
    /// keeps a split-brain pair's message deliverable once the session is
    /// rebuilt. Anything else (no entry left, plaintext, media) is ignored,
    /// which is exactly what the frame's failure used to cost it.
    fn handle_undecryptable_ack(&mut self, message_id: &MessageId) {
        let Some(entry) = self.outbox.get(message_id) else {
            return;
        };
        if !entry
            .message
            .content
            .starts_with(internal_prefixes::ENCRYPTED)
        {
            return;
        }
        if !self.undecryptable_resent.insert(message_id.clone()) {
            return;
        }
        let (message, attempt_count) = (entry.message.clone(), entry.attempt_count);
        debug!(
            message_id = %message_id,
            "Recipient cannot decrypt this copy; resending once"
        );
        self.retry_queue.remove(&message_id.as_str());
        self.ack_manager.remove_ack(message_id);
        self.try_flush_send(message, attempt_count);
    }

    /// Whether `ack` comes from the peer the message it answers was addressed
    /// to — the one thing about an acknowledgement that is not simply asserted
    /// by whoever sent it. See [`Self::handle_ack_message`] for what that does
    /// and does not buy.
    ///
    /// Both outboxes are consulted because both hold ack-bearing sends: plain
    /// DMs and control frames in `outbox`, media chunks in `media_outbox`. A
    /// cancelled message is in neither and still reports a late delivery, so
    /// its record is judged by the same rule.
    ///
    /// Answers `true` when none of them holds the id, which is the ordinary shape of
    /// a duplicate answer arriving after the message already settled — there is
    /// no record left to judge against, and inventing a verdict would start
    /// dropping the answers this device has always accepted. The fail-open is
    /// not reachable by an attacker: it needs our own outbox entry to be gone,
    /// which nothing a peer sends can arrange.
    fn ack_is_from_the_message_recipient(&self, message_id: &MessageId, ack: &Message) -> bool {
        let recipient = self
            .outbox
            .get(message_id)
            .or_else(|| self.media_outbox.get(message_id))
            .map(|entry| entry.message.recipient.as_str())
            .or_else(|| {
                self.cancelled_messages
                    .iter()
                    .find(|cancelled| cancelled.message_id == *message_id)
                    .map(|cancelled| cancelled.recipient.as_str())
            });
        recipient.is_none_or(|recipient| ack.sender.as_str() == recipient)
    }

    /// Settles a DM whose acknowledgement arrived with no pending ACK to match
    /// it: the delivery the sender can otherwise never learn about.
    ///
    /// Invariant: a plain DM still in the outbox is settled by its recipient's
    /// acknowledgement, whichever copy of it arrived. A pending ACK exists only
    /// for a send some carrier accepted, and two paths hand a DM to the mesh
    /// without one: a park, which removes it so the retry budget stops burning
    /// against a peer the relay says is offline, and a direct send that no
    /// carrier took, which never registered one. On both, a neighbour can
    /// carry the frame to the recipient and the answer lands here. Before this
    /// arm took the second path, a message to a peer two hops away was
    /// delivered and read, and its sender kept it in the outbox, retrying,
    /// until the outbox lifetime failed it seven days later.
    ///
    /// The offer and this arm are one change; neither is correct alone.
    ///
    /// Gated twice, because an acknowledgement is unauthenticated (it carries
    /// no internal prefix, so it never reaches the control gate, and it is
    /// handled before the security gate runs on the receive path):
    ///
    /// 1. the id is a plain DM ([`Self::is_parkable_plain_dm`]): welcomes keep
    ///    their own lifecycle, and media chunks keep their pending ACK and
    ///    settle on the branch above. This gate does **not** exclude connection
    ///    requests: the caller retires their typed tracking a few lines earlier
    ///    and unconditionally, so by the time it runs the map no longer holds
    ///    the id. A request carried to its recipient and answered was
    ///    delivered, and settling it is the same proof the pending-ACK branch
    ///    acts on;
    /// 2. it is still in the outbox, so a late or duplicate answer to a
    ///    message that already settled finds nothing to act on.
    ///
    /// Attribution, that the answer comes from the recipient rather than from
    /// any party that handled the frame, is applied by
    /// [`Self::handle_ack_message`] to every acknowledgement it accepts, so
    /// both settle paths judge by one rule against one record.
    ///
    /// What remains is a forgery by someone who saw the frame: a carrier or the
    /// relay, parties who can already deny delivery outright and who can forge
    /// an acknowledgement for an in-flight message on the branch above. An
    /// earlier third gate, a live park counter, narrowed that to parties who
    /// also knew the relay refused the frame; it is gone because it is what
    /// dropped every answer to a message the mesh carried without a park.
    ///
    /// Reports latency end to end (from the first send) rather than per attempt:
    /// there is no pending record to measure the last attempt against, and for a
    /// message that waited the honest number is how long delivery actually
    /// took. For the same reason no transport metric is recorded: the carrier
    /// label is peer-supplied and there is no attempt to attribute it to.
    fn settle_dm_without_pending_ack(&mut self, message_id: &MessageId, ack: &Message) {
        if !self.is_parkable_plain_dm(message_id) {
            return;
        }
        let Some(entry) = self.outbox.get(message_id) else {
            return;
        };
        let recipient = entry.message.recipient.as_str().to_string();
        let (app_send, first_sent_at) = (entry.app_send, entry.first_sent_at);

        debug!(
            message_id = %message_id,
            recipient = %recipient,
            "DM with no pending acknowledgement was delivered; settling from its acknowledgement"
        );

        self.retry_queue.remove(&message_id.as_str());
        let last_transport = self
            .remove_outbox_entry(message_id)
            .and_then(|entry| entry.last_transport);
        self.report_late_delivery(
            message_id,
            ack,
            &recipient,
            first_sent_at,
            last_transport,
            app_send,
        );
    }

    /// Reports the delivery of a message the application cancelled, when a
    /// copy had already left and its recipient acknowledges it. Returns
    /// whether `message_id` was one.
    ///
    /// Invariant: an application told its message was cancelled is told if the
    /// recipient got it anyway. Without this the acknowledgement found neither
    /// a pending ACK nor an outbox entry and was dropped, so the sender showed
    /// a message as taken back that the recipient had read.
    ///
    /// Reported once: the record goes with the report. Two limits, both in
    /// memory: the last [`MAX_CANCELLED_MESSAGES`] cancels are remembered, and
    /// none across a restart.
    fn settle_cancelled_message(&mut self, message_id: &MessageId, ack: &Message) -> bool {
        let Some(index) = self
            .cancelled_messages
            .iter()
            .position(|cancelled| cancelled.message_id == *message_id)
        else {
            return false;
        };
        let Some(cancelled) = self.cancelled_messages.remove(index) else {
            return false;
        };
        debug!(
            message_id = %message_id,
            "A copy that left before the cancel was delivered; reporting it"
        );
        self.report_late_delivery(
            message_id,
            ack,
            &cancelled.recipient,
            cancelled.first_sent_at,
            cancelled.last_transport,
            cancelled.app_send,
        );
        true
    }

    /// Emits `message_delivered` for a message with no pending ACK, then lets
    /// the recipient's other waiting messages go. The caller has already taken
    /// the message out of wherever it was held.
    fn report_late_delivery(
        &mut self,
        message_id: &MessageId,
        ack: &Message,
        recipient: &str,
        first_sent_at: DateTime<Utc>,
        last_transport: Option<TransportType>,
        app_send: bool,
    ) {
        let latency = Utc::now()
            .signed_duration_since(first_sent_at)
            .num_milliseconds()
            .max(0) as u64;
        let hop_count = ack
            .metadata
            .get(ACK_HOP_COUNT_KEY)
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0);
        let transport = ack
            .metadata
            .get(ACK_TRANSPORT_KEY)
            .map(|label| Self::transport_from_label(label))
            .unwrap_or(TransportType::BLE);
        // Same reasoning as the pending-ACK path: our own record of where the
        // delivered send went, never the peer-supplied label, and only while
        // that carrier is still up. The park counter stays for the flush to
        // reset, so a re-drive that fails everywhere restores it.
        let redrive_via = last_transport.filter(|t| {
            self.transport_manager
                .get_available_transports()
                .contains_key(t)
        });
        if let Ok(state) = lock_shared_state(&self.shared_state) {
            // Reported to telemetry only for the app's own messages, as on
            // the pending-ACK path; see [`OutboxEntry::app_send`].
            let event = Event::message_delivered(message_id.clone(), latency, hop_count, transport);
            state.emit_settlement(event, app_send);
            drop(state);
        } else {
            error!("Failed to lock shared state for an ACK event, skipping event emission");
        }
        // The peer answered, so traffic parked on its escalated probe timers can
        // go now, the same rule as the pending-ACK path.
        //
        // Anything else waiting is not re-sent here. On the mesh every message of
        // a burst is waiting for its own receipt, so re-sending on each receipt
        // cost ten messages about forty-five more frames on a neighbor that
        // accepts fifteen at once. Its refusals lost receipts, which are never
        // resent, and delayed messages, and each late receipt started another
        // wave. But a message that backed off while the route was gone, or rests
        // edge-driven with no retry entry at all, has no other news of it when
        // the recipient is past a neighbor: no neighbor edge fires for them.
        //
        // Noted before scheduling: the siblings it brings forward must not fall back
        // to the age floor on their first failed attempt.
        self.note_receipt_from(recipient);
        if self.dm_unreachable_parks.contains_key(recipient) {
            self.flush_outbox_for_peer_via(recipient, redrive_via);
        } else {
            self.schedule_waiting_after_receipt(recipient);
        }
    }

    /// Schedules `recipient`'s other waiting messages to go within one
    /// acknowledgement timeout, one at a time, and sends nothing itself.
    ///
    /// Each one this moves starts its retry budget over, as the flush that used
    /// to send them did: the receipt proves the peer answers. Carried over, a
    /// message that backed off past `max_retries` while alone failed for good
    /// after one ack timeout, delivered or not, and a two-hop receipt can take
    /// longer. One already due sooner keeps its count. The reset does not know
    /// whether a message failed before or after the route came back, so while
    /// other receipts keep arriving, a sibling that keeps failing cycles through
    /// the rungs below about one ack timeout and only its outbox lifetime ends
    /// it, as on the flush, which sent it on every receipt.
    ///
    /// Spaced per recipient at half the rate a neighbor accepts from us (our
    /// own `peer_rate_per_sec`, so it assumes neighbors share the setting), in
    /// the order they were first sent. Backlogs for several recipients behind
    /// one neighbor still add up there; past two the spacing leaves no margin.
    /// One instant for all was the failure: forty messages were thirty frames
    /// in a twentieth of a second on a neighbor that accepts fifteen at once,
    /// and its refusals spend the allowance our own receipts need. Each
    /// message's slot only ever moves earlier, and a later receipt computes the
    /// same slots from a later now, so however many receipts arrive, none
    /// makes a message go sooner than one timeout after it.
    fn schedule_waiting_after_receipt(&mut self, recipient: &str) {
        let timeout_ms = self.config.reliability.ack.default_timeout_ms;
        let spacing_ms = (2_000.0 / self.mesh_relay.config().peer_rate_per_sec.max(0.1)) as u64;
        let held = self.window_held.get(recipient);
        let mut waiting: Vec<&OutboxEntry> = self
            .outbox
            .values()
            .chain(self.media_outbox.values())
            .filter(|entry| {
                entry.message.recipient.as_str() == recipient
                    && !self.ack_manager.is_waiting_for_ack(&entry.message.id)
                    && !held.is_some_and(|held| held.contains(&entry.message.id))
            })
            .collect();
        waiting.sort_by_key(|entry| (entry.first_sent_at, entry.message.id.as_str()));
        let mut slots = HashMap::with_capacity(waiting.len());
        for (rank, entry) in waiting.into_iter().enumerate() {
            let slot = timeout_ms.saturating_add(spacing_ms.saturating_mul(rank as u64));
            // A message resting with no retry entry gets one; enqueue keeps an
            // existing entry, which `bring_forward` caps instead.
            self.retry_queue
                .enqueue_with_delay(entry.message.clone(), 0, slot);
            slots.insert(entry.message.id.as_str(), slot);
        }
        if slots.is_empty() {
            return;
        }
        debug!(
            recipient = %recipient,
            scheduled = slots.len(),
            "A receipt scheduled the recipient's other waiting messages"
        );
        self.retry_queue
            .bring_forward(|message| slots.get(&message.id.as_str()).copied());
    }

    pub(super) fn handle_missing_outbox_entry(
        &mut self,
        message_id: &MessageId,
        retry_count: u32,
    ) -> Result<()> {
        let state = lock_shared_state(&self.shared_state).map_err(|e| {
            error!(
                "Failed to lock shared state for missing outbox entry event: {}",
                e
            );
            e
        })?;
        // No entry, so no record of whether the app sent it: the app hears
        // about it and telemetry does not, the rule for a delivery whose
        // origin is unknown too.
        state.emit_event_to_app(Event::message_failed(
            message_id.clone(),
            "Message missing from outbox (cannot retry)",
            retry_count,
        ));
        drop(state);

        self.retire_undeliverable_message(message_id, "missing outbox entry");
        Ok(())
    }

    // ========================================================================
    // EVENTS
    // ========================================================================

    /// Emits a message sent event.
    pub(super) fn emit_message_sent_event(&self, message: &Message) -> Result<()> {
        let state = lock_shared_state(&self.shared_state).map_err(|e| {
            error!("Failed to lock shared state for message sent event: {}", e);
            e
        })?;
        state.emit_event(Event::message_sent(message));
        drop(state);
        Ok(())
    }

    /// Emits a transport switched event if the transport changed.
    pub(super) fn emit_transport_switch_event(
        &self,
        previous_transport: Option<TransportType>,
        current_transport: Option<TransportType>,
    ) -> Result<()> {
        if current_transport != previous_transport {
            if let Some(new_transport) = current_transport {
                let state = lock_shared_state(&self.shared_state).map_err(|e| {
                    error!(
                        "Failed to lock shared state for transport switch event: {}",
                        e
                    );
                    e
                })?;
                state.emit_event(Event::transport_switched(
                    previous_transport,
                    new_transport,
                    "DORS selected better transport".to_string(),
                ));
                drop(state);
            }
        }
        Ok(())
    }

    // ========================================================================
    // SOCIAL
    // ========================================================================

    /// Sends a connection request to another user via any available transport.
    ///
    /// The request is routed through DORS, so it works over Internet, BLE, or WiFi Direct.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the recipient
    /// * `sender_name` - Display name of the sender
    /// * `key_package` - Optional MLS key package for encrypted session setup
    /// * `initial_message` - Optional first message shown with the request
    ///   (surfaced verbatim in the recipient's `ConnectionRequestReceived`
    ///   event; apps typically seed the conversation with it on accept).
    ///   At most 4096 UTF-8 bytes (`MAX_INITIAL_MESSAGE_BYTES`, crate-private)
    ///   — longer input is rejected with `Error::InvalidArgument`.
    ///
    /// # Encryption
    ///
    /// Connection requests are internal control messages sent in plaintext,
    /// exempt from `require_encryption` (same as key packages and welcome
    /// messages) — an `initial_message` is therefore NOT end-to-end
    /// encrypted and should be treated like the sender display name.
    pub fn send_connection_request(
        &mut self,
        recipient: &str,
        sender_name: &str,
        key_package: Option<Vec<u8>>,
        initial_message: Option<String>,
    ) -> Result<MessageId> {
        self.send_connection_request_with_metadata(
            recipient,
            sender_name,
            key_package,
            initial_message,
            None,
        )
    }

    /// [`Self::send_connection_request`] with application-defined hints.
    ///
    /// `metadata` is handed to the recipient's application untouched in its
    /// `ConnectionRequestReceived` event; the engine never reads it. At most
    /// 1024 UTF-8 bytes, or the call fails with `Error::InvalidArgument`.
    ///
    /// It travels in the same plaintext control frame as `initial_message`:
    /// every relay and forwarder that carries the request can read it. Do
    /// not put in it anything the two users would not show a stranger, such
    /// as a link between this identity and another one. A recipient on a
    /// build that predates the field receives the request without it.
    pub fn send_connection_request_with_metadata(
        &mut self,
        recipient: &str,
        sender_name: &str,
        key_package: Option<Vec<u8>>,
        initial_message: Option<String>,
        metadata: Option<String>,
    ) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        if let Some(metadata) = metadata.as_deref() {
            if metadata.len() > MAX_CONNECTION_REQUEST_METADATA_BYTES {
                return Err(Error::InvalidArgument(format!(
                    "metadata exceeds {} bytes (got {})",
                    MAX_CONNECTION_REQUEST_METADATA_BYTES,
                    metadata.len()
                )));
            }
        }
        if let Some(msg) = initial_message.as_deref() {
            if msg.len() > MAX_INITIAL_MESSAGE_BYTES {
                return Err(Error::InvalidArgument(format!(
                    "initial_message exceeds {} bytes (got {})",
                    MAX_INITIAL_MESSAGE_BYTES,
                    msg.len()
                )));
            }
        }

        // Connection requests are internal control messages (not user content),
        // so they are exempt from require_encryption — same as key packages.
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }

        let payload = ConnectionRequestPayload {
            sender_name: sender_name.to_string(),
            timestamp_ms: Utc::now().timestamp_millis(),
            key_package,
            initial_message,
            device_link: None,
            metadata,
        };

        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        let content = format!("{}{}", internal_prefixes::CONN_REQUEST, serialized);

        let message_id =
            self.send_internal_message_alerting(recipient, content, MessagePriority::High, true)?;
        self.track_pending_connection_request(&message_id, recipient);
        info!(recipient = %recipient, "Sent connection request");
        Ok(message_id)
    }

    /// Records an outbound connection request so a later transport-level
    /// "recipient offline" verdict can be surfaced as a typed event
    /// (see `on_transport_send_failed`). TTL-prunes and caps the map here,
    /// on the write path, so it needs no periodic sweep.
    fn track_pending_connection_request(&mut self, message_id: &MessageId, recipient: &str) {
        let now = offline_protocol_core::time::Instant::now();
        self.pending_connection_requests
            .retain(|_, p| now.duration_since(p.sent_at) <= PENDING_CONNECTION_REQUEST_TTL);
        if self.pending_connection_requests.len() >= MAX_PENDING_CONNECTION_REQUESTS {
            if let Some(oldest) = self
                .pending_connection_requests
                .iter()
                .min_by_key(|(_, p)| p.sent_at)
                .map(|(id, _)| id.clone())
            {
                self.pending_connection_requests.remove(&oldest);
            }
        }
        self.pending_connection_requests.insert(
            message_id.as_str(),
            PendingConnectionRequest {
                recipient: recipient.to_string(),
                sent_at: now,
            },
        );
    }

    /// Accepts a connection request from another user via any available transport.
    ///
    /// The response is routed through DORS, so it works over Internet, BLE, or WiFi Direct.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the original requester
    /// * `accepter_name` - Display name of the accepting party
    /// * `key_package` - Optional MLS key package for encrypted session setup
    ///
    /// # Encryption
    ///
    /// Connection accepts are internal control messages sent in plaintext,
    /// exempt from `require_encryption` (same as key packages and welcome messages).
    pub fn accept_connection_request(
        &mut self,
        recipient: &str,
        accepter_name: &str,
        key_package: Option<Vec<u8>>,
    ) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        // Accept messages are internal control messages (not user content),
        // so they are exempt from require_encryption — same as key packages.
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }

        let payload = ConnectionAcceptedPayload {
            accepted_by_name: accepter_name.to_string(),
            timestamp_ms: Utc::now().timestamp_millis(),
            key_package,
        };

        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        let content = format!("{}{}", internal_prefixes::CONN_ACCEPT, serialized);

        let message_id =
            self.send_internal_message_alerting(recipient, content, MessagePriority::High, true)?;
        info!(recipient = %recipient, "Accepted connection request");
        Ok(message_id)
    }

    /// Rejects a connection request from another user via any available transport.
    ///
    /// The response is routed through DORS, so it works over Internet, BLE, or WiFi Direct.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the original requester
    ///
    /// # Encryption
    ///
    /// Connection rejects are internal control messages sent in plaintext,
    /// exempt from `require_encryption` (same as key packages and welcome messages).
    pub fn reject_connection_request(&mut self, recipient: &str) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        // Reject messages are internal control messages (not user content),
        // so they are exempt from require_encryption — same as key packages.
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }

        let content = internal_prefixes::CONN_REJECT.to_string();

        let message_id = self.send_internal_message(recipient, content, MessagePriority::High)?;
        info!(recipient = %recipient, "Rejected connection request");
        Ok(message_id)
    }

    /// Cancels a previously sent connection request via any available transport.
    ///
    /// The cancellation is routed through DORS, so it works over Internet, BLE, or WiFi Direct.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the original request recipient
    ///
    /// # Encryption
    ///
    /// Connection cancellations are internal control messages sent in plaintext,
    /// exempt from `require_encryption` (same as key packages and welcome messages).
    pub fn cancel_connection_request(&mut self, recipient: &str) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }

        let content = internal_prefixes::CONN_CANCEL.to_string();

        let message_id = self.send_internal_message(recipient, content, MessagePriority::High)?;
        info!(recipient = %recipient, "Cancelled connection request");
        Ok(message_id)
    }

    /// Sends a presence update to a single peer (unicast).
    ///
    /// This sends to one recipient at a time. To broadcast presence to multiple
    /// peers, the caller must invoke this method once per peer.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the peer to notify
    /// * `status` - Presence status
    pub fn send_presence_update(
        &mut self,
        recipient: &str,
        status: PresenceStatus,
    ) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }

        let payload = PresencePayload {
            status,
            timestamp_ms: Utc::now().timestamp_millis(),
        };

        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        let content = format!("{}{}", internal_prefixes::PRESENCE, serialized);

        let message_id = self.send_internal_message(recipient, content, MessagePriority::Low)?;
        debug!(recipient = %recipient, status = ?status, "Sent presence update");
        Ok(message_id)
    }

    /// Sends a typing indicator to a peer.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the peer to notify
    /// * `conversation_id` - Opaque conversation key, carried to the peer and
    ///   echoed back on its event. Never parsed or routed on. Conventionally
    ///   the peer's address for a DM and the group id for a group; any stable
    ///   string works, but a display name does not (those change).
    /// * `is_typing` - Whether the user started or stopped typing
    pub fn send_typing_indicator(
        &mut self,
        recipient: &str,
        conversation_id: &str,
        is_typing: bool,
    ) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }
        if conversation_id.is_empty() {
            return Err(Error::InvalidArgument(
                "conversation_id must not be empty".to_string(),
            ));
        }

        let payload = TypingIndicatorPayload {
            conversation_id: conversation_id.to_string(),
            is_typing,
            timestamp_ms: Utc::now().timestamp_millis(),
        };

        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        let content = format!("{}{}", internal_prefixes::TYPING_INDICATOR, serialized);

        let message_id = self.send_internal_message(recipient, content, MessagePriority::Low)?;
        debug!(recipient = %recipient, is_typing = %is_typing, "Sent typing indicator");
        Ok(message_id)
    }

    /// Sends a read receipt to a peer, indicating that the given messages have been read.
    ///
    /// # Arguments
    ///
    /// * `recipient` - The user ID of the peer who sent the messages
    /// * `message_ids` - IDs of the messages that were read (max 256)
    pub fn send_read_receipt(
        &mut self,
        recipient: &str,
        message_ids: Vec<String>,
    ) -> Result<MessageId> {
        Self::validate_outbound_recipient(recipient)?;
        if self.is_user_blocked(recipient) {
            return Err(Error::UserBlocked(recipient.to_string()));
        }
        if message_ids.is_empty() {
            return Err(Error::InvalidArgument(
                "message_ids must not be empty".to_string(),
            ));
        }
        if message_ids.len() > MAX_READ_RECEIPT_IDS {
            return Err(Error::InvalidArgument(format!(
                "message_ids exceeds maximum of {MAX_READ_RECEIPT_IDS}"
            )));
        }

        let payload = ReadReceiptPayload {
            message_ids,
            timestamp_ms: Utc::now().timestamp_millis(),
        };

        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        let content = format!("{}{}", internal_prefixes::READ_RECEIPT, serialized);

        let message_id = self.send_internal_message(recipient, content, MessagePriority::Low)?;
        debug!(recipient = %recipient, "Sent read receipt");
        Ok(message_id)
    }

    /// Builds the advertisement body carried by a key package, whether it is
    /// pushed to a peer or published for a stranger to fetch.
    ///
    /// Shared so the two paths cannot drift: a published record that advertised
    /// a different capability set from a pushed one would make a peer's
    /// behaviour depend on which way they first met us.
    pub(crate) fn build_key_package_payload(
        &self,
        key_pkg: &offline_protocol_mls::KeyPackageBundle,
        session_reset: bool,
    ) -> KeyPackagePayload {
        KeyPackagePayload {
            user_id: self.local_id.clone(),
            key_package_data: key_pkg.key_package_data.clone(),
            remaining_lifetime_ms: key_pkg.remaining_lifetime_ms(),
            timestamp_ms: Utc::now().timestamp_millis() as u64,
            session_reset,
            no_session: false,
            wire_versions: if self.config.transport.binary_wire_enabled {
                vec![offline_protocol_core::WIRE_VERSION_V1]
            } else {
                Vec::new()
            },
            env_versions: if self.config.encryption.compact_envelope_enabled {
                vec![MLS_ENVELOPE_COMPACT_V1]
            } else {
                Vec::new()
            },
            rich_versions: if self.config.encryption.rich_payload_enabled {
                vec![RICH_PAYLOAD_V1]
            } else {
                Vec::new()
            },
            data_versions: self.advertised_data_versions(),
            // Advertised unconditionally, including with freshness
            // enforcement switched off. The two are different questions: this
            // field says which signatures we can *read*, which is always both
            // of them, while the kill switch decides whether a readable
            // signature is also refused for being stale. Withholding it under
            // the switch would make peers sign the older payload at us, and
            // the peer-capability record that closes the downgrade could then
            // never be written.
            ctrl_versions: vec![offline_protocol_sealed::CTRL_SIGN_V2],
            // Advertised under the switch only: a peer told we route the
            // sealed form seals toward us, and with the switch off we still
            // route it (parsing is unconditional), so this gates only whether
            // peers are invited to.
            // Entry 2 under the subscription switch: subscription frames are
            // always sealed, so they do not depend on the service-sealing one.
            svc_versions: {
                let mut versions = Vec::new();
                if self.config.encryption.encrypt_service_messages {
                    versions.push(offline_protocol_sealed::SVC_SEALED_V1);
                }
                if self.config.service_subscriptions.enabled {
                    versions.push(offline_protocol_sealed::SVC_SUB_V1);
                }
                versions
            },
            // Present only when the Nostr transport is installed. Advertised
            // regardless of the sealing kill switch, which gates what *we*
            // publish, not what a peer may seal to us: withholding it would
            // downgrade the peer's traffic to the bootstrap key as a side
            // effect of a local setting.
            // Read unconditionally: an `undecryptable` ACK is settled as "not
            // delivered" whatever our config, so a peer may always send us one,
            // and a coalesced one settles every id it names.
            ack_versions: vec![
                offline_protocol_sealed::ACK_UNDECRYPTABLE_V1,
                offline_protocol_sealed::ACK_COALESCED_V1,
            ],
            nostr_pubkey: self.transport_manager.nostr_public_key(),
            // Read unconditionally (rule 1 of capability negotiation): whether
            // this device can host or join a network is its platform's to
            // say, at runtime, and the frames answer that (ADR 0038). A
            // real-time link needs WebRTC in the library, which not every
            // build has (ADR 0040).
            link_versions: if self.realtime_enabled {
                vec![
                    offline_protocol_sealed::FAST_LINK_V1,
                    offline_protocol_sealed::REALTIME_V1,
                ]
            } else {
                vec![offline_protocol_sealed::FAST_LINK_V1]
            },
        }
    }

    /// Advertises this device's key package to `peer_id`.
    ///
    /// The package comes from the peer-keyed pool
    /// ([`MlsManager::take_push_key_package`]): `peer_id` gets its own init key,
    /// re-handed on every push until a Welcome consumes it. Before that, this
    /// path handed the *same* package to every peer until somebody used it,
    /// which both weakened forward secrecy at session establishment (one
    /// compromised init key opens every Welcome built against it) and made the
    /// second peer's Welcome permanently unprocessable.
    ///
    /// A peer no carrier is known to reach is reached through the mesh: the
    /// package is handed to neighbours to carry, as an ordinary message is
    /// (see [`Self::send_or_carry_handshake`]). Without that a pair whose only path
    /// runs through a third device could never start a session, because the
    /// package and the Welcome were the two frames that never left the
    /// device by any other route, and every frame after them is sealed.
    pub(crate) fn send_key_package_to(&mut self, peer_id: &str, session_reset: bool) -> Result<()> {
        // Only a definite "no": a failed lookup must not make the peer drop a
        // session we may well hold.
        let no_session = matches!(self.has_mls_session(peer_id), Ok(false));
        self.push_key_package(peer_id, session_reset, no_session)
    }

    /// [`Self::send_key_package_to`] with the `no_session` flag stated rather
    /// than read from the session store: a side about to give up its session
    /// says so before it does.
    pub(crate) fn push_key_package(
        &mut self,
        peer_id: &str,
        session_reset: bool,
        no_session: bool,
    ) -> Result<()> {
        let mls = self.mls_manager.as_ref().ok_or(Error::MlsNotInitialized)?;

        let push = {
            let manager = mls
                .read()
                .map_err(|_| Error::Other("MLS lock poisoned".to_string()))?;
            manager.take_push_key_package(peer_id)?
        };

        if push.pool_exhausted {
            self.warn_push_key_package_pool_exhausted(peer_id);
        }

        let key_pkg = push.bundle;
        let mut payload = self.build_key_package_payload(&key_pkg, session_reset);
        payload.no_session = no_session;

        let serialized =
            serde_json::to_string(&payload).map_err(|e| Error::Serialization(e.to_string()))?;
        let content = format!("{}{}", internal_prefixes::KEY_PACKAGE, serialized);

        let mut message =
            self.create_message(peer_id, content, Some(MessagePriority::Low), None)?;
        self.sign_control_message(&mut message)?;

        // A package no carrier is known to reach the peer with may still
        // reach it through a neighbour. Handing it over counts as sending it:
        // the stamp below is what starts the re-push ladder, which is the only
        // repeat a package carried this way gets, since a peer we never hear
        // directly produces no discovery to push again on.
        match self.send_or_carry_handshake(&message) {
            Ok(_) => {
                // SECURITY (resource exhaustion): `key_package_sent_to` is keyed
                // by the wire-claimed peer id, so a forged-sender key-package
                // flood (each reply routes through here) would grow it without
                // bound. Reset at capacity like `plaintext_receive_warned` — the
                // only cost of forgetting a peer is one idempotent re-send.
                if !self.key_package_sent_to.contains_key(peer_id)
                    && self.key_package_sent_to.len() >= MAX_KEY_PACKAGE_SENT_TO
                {
                    self.key_package_sent_to.clear();
                }
                // Re-stamped, and the repeat count (the re-arm's backoff) is
                // kept: only a reset push, which opens a new exchange, or a
                // removal (session reset, neighbour lost) starts it over.
                let now = Instant::now();
                let entry = self
                    .key_package_sent_to
                    .entry(peer_id.to_string())
                    .or_insert((now, 0));
                entry.0 = now;
                if session_reset {
                    entry.1 = 0;
                }
                debug!(peer_id = %peer_id, message_id = %message.id, "Sent key package");
                Ok(())
            }
            Err(err) => {
                // Don't mark as sent and don't enqueue for retry -- if the peer is
                // unreachable now, on_neighbor_discovered will fire again when they
                // reconnect, generating a fresh exchange, and a peer only the mesh
                // reaches is pushed to from the reconciliation tick while a
                // message waits for it.
                debug!(peer_id = %peer_id, error = %err, "Key package send deferred");
                Err(err)
            }
        }
    }

    // ========================================================================
    // TRANSPORT HELPERS
    // ========================================================================

    pub(super) fn transport_from_label(label: &str) -> TransportType {
        TransportType::from_label(label)
    }

    pub(super) fn transport_label(transport: TransportType) -> &'static str {
        transport.label()
    }

    /// The carrier a media transfer to `recipient` is pinned to, for every
    /// chunk and every retry.
    ///
    /// The peer stream is eligible only while a stream has proved `recipient`
    /// itself. The stream carries one peer, so pinned toward anyone else it
    /// refuses every chunk; the refused chunks, sized and windowed for a
    /// stream, are then offered to the mesh and reach a Bluetooth LE
    /// neighbour with no window at all, and the ones past the own-send budget
    /// retry against the pin until the transfer fails.
    pub(super) fn select_media_transport(&self, recipient: &str) -> Result<TransportType> {
        let available = self.transport_manager.get_available_transports();
        let eligible = |transport: TransportType| {
            available.contains_key(&transport)
                && (transport != TransportType::WiFiDirect
                    || self
                        .transport_manager
                        .holds_mesh_link(TransportType::WiFiDirect, recipient))
        };

        if let Some(current) = self.transport_manager.current_transport() {
            if eligible(current) {
                return Ok(current);
            }
        }

        // The daemon carrier is left out of the fallback order: its reference
        // backbone is scarce-class (gateway-contract.md, rate class).
        for preferred in [
            TransportType::Internet,
            TransportType::WiFiDirect,
            TransportType::BLE,
        ] {
            if eligible(preferred) {
                return Ok(preferred);
            }
        }

        Err(Error::Other(
            "No available transport for media transfer".to_string(),
        ))
    }

    pub(super) fn pinned_media_transport_for_message(
        &self,
        message_id: &MessageId,
    ) -> Option<TransportType> {
        let (file_id, _) = self.outbound_media_chunks.get(message_id)?;
        self.outbound_media_transfers
            .get(file_id)
            .map(|transfer| transfer.pinned_transport)
    }

    pub(super) fn decryption_failure_code_from_kind(
        kind: DecryptionFailureKind,
    ) -> DecryptionFailureCode {
        match kind {
            DecryptionFailureKind::NotInitialized => DecryptionFailureCode::NotInitialized,
            DecryptionFailureKind::InvalidCiphertext => DecryptionFailureCode::InvalidCiphertext,
            DecryptionFailureKind::IdentityMismatch => DecryptionFailureCode::IdentityMismatch,
            DecryptionFailureKind::CryptoFailure => DecryptionFailureCode::CryptoFailure,
            DecryptionFailureKind::SessionNotFound | DecryptionFailureKind::Unknown => {
                DecryptionFailureCode::Unknown
            }
        }
    }
}
