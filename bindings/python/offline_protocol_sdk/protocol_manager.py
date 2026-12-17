"""High-level protocol manager for desktop platforms.

Mirrors ``OfflineProtocolModule.swift`` / ``OfflineProtocolModule.kt`` —
wraps the UniFFI ``OfflineProtocol`` instance with transport managers, a
100 ms processing loop, event dispatch, and lifecycle management.
"""

from __future__ import annotations

import asyncio
import base64
import binascii
import json
import logging
import os
import platform
import sys
import weakref
from pathlib import Path
from typing import Any, Callable

from .offline_protocol import (
    MlsStorageProvider,
    BleTransportCallback,
    EventCallback,
    MessagePriority,
    MlsVerbosity,
    NostrTransportCallback,
    OfflineProtocol,
    ProtocolConfig,
    ProtocolError,
    AppState,
    ReticulumTransportCallback,
    TelemetryConfig,
    TelemetryOs,
    TelemetryStats,
    WifiDirectTransportCallback,
)
from .ble_manager import BleManager
from .ble_peripheral import BlePeripheral
from .gateway_manager import GatewayManager
from .internet_manager import InternetManager
from .peer_stream_manager import PeerStreamManager
from .secure_storage import SecureStorage
from .state_storage import _STATE_ROOT_ENV, AppStateStorage
from .storage_namespace import account_storage_namespace

logger = logging.getLogger(__name__)

# Processing loop interval (matches iOS/Android: 100 ms)
_PROCESS_INTERVAL = 0.1
# Maximum messages to drain per process tick (matches iOS maxMessagesPerProcessTick)
_MAX_MESSAGES_PER_TICK = 100


class _EventCallbackImpl(EventCallback):
    """Routes protocol events to Python callbacks."""

    def __init__(self, handler: Callable[[dict[str, Any]], None] | None) -> None:
        self._handler = handler

    def on_event(self, event_json: str) -> None:
        if self._handler is None:
            return
        try:
            event = json.loads(event_json)
        except json.JSONDecodeError:
            event = {"raw": event_json}
        self._handler(event)


class _BleTransportCallbackImpl(BleTransportCallback):
    """Bridges Rust BLE fragment-ready notifications to BLE managers."""

    def __init__(
        self,
        ble_manager: BleManager | None,
        ble_peripheral: BlePeripheral | None,
    ) -> None:
        self._ble = ble_manager
        self._peripheral = ble_peripheral
        self._draining = False
        #: Fragments popped that neither role had a link for.
        self.fragments_dropped = 0

    def on_fragments_available(self) -> None:
        # The two roles share the core's one fragment queue, which can be
        # neither peeked nor refilled. Two drains popping it at once split a
        # message's fragments across two links and lose it, so with both
        # roles present one drain pops each fragment and gives it to the
        # role that can deliver it.
        if self._ble is not None and self._peripheral is not None:
            loop = self._running_loop()
            if loop is not None:
                loop.call_soon_threadsafe(asyncio.ensure_future, self._drain_shared())
            return
        if self._ble is not None:
            self._ble.on_fragments_available()
        if self._peripheral is not None:
            self._peripheral.on_fragments_available()

    def _running_loop(self) -> asyncio.AbstractEventLoop | None:
        for role in (self._ble, self._peripheral):
            loop = getattr(role, "_loop", None)
            if loop is not None and not loop.is_closed() and loop.is_running():
                return loop
        return None

    async def _drain_shared(self) -> None:
        if self._draining:
            return
        self._draining = True
        try:
            await self._drain_shared_inner()
        finally:
            self._draining = False

    async def _drain_shared_inner(self) -> None:
        ble, peripheral = self._ble, self._peripheral
        if ble is None or peripheral is None:
            return
        protocol = ble._protocol
        while True:
            try:
                frag = protocol.ble_get_next_fragment()
            except Exception as exc:
                logger.warning("Unexpected error getting next fragment: %s", exc)
                break
            if frag is None:
                break
            recipient = frag.recipient_id
            data = bytes(frag.data)
            # Our own client link first: it is the one keyed by the peer's
            # proved address. Then the peripheral, which notifies every
            # subscribed central. With neither the fragment has no link
            # here, and the core's retry of the message is what re-sends it.
            if await ble.write_fragment(recipient, data):
                pass
            elif peripheral.has_subscriber():
                await peripheral.notify_fragment(data, recipient)
            else:
                # Rare: the core queues a fragment only for a peer it holds.
                # A drop means the message waits for the core's retry, which
                # is what a board run wants to see.
                self.fragments_dropped += 1
                logger.info(
                    "no BLE link for a fragment to %s (%d dropped)",
                    recipient, self.fragments_dropped,
                )
            try:
                protocol.ble_return_fragment()
            except Exception:
                logger.debug("ble_return_fragment failed", exc_info=True)


def _weak_probe(method: Callable[[str], bool]) -> Callable[[str], bool]:
    """``method`` without the strong reference a bound method holds.

    The two BLE roles each ask the other whether a peer is still reached, so
    strong bound methods made them a cycle, and a dropped ProtocolManager
    kept the core, and the stores it holds open, alive until a garbage
    collection pass. A role that is gone reaches nothing.
    """
    ref = weakref.WeakMethod(method)

    def probe(peer_id: str) -> bool:
        target = ref()
        return bool(target(peer_id)) if target is not None else False

    return probe


class _WifiDirectTransportCallbackImpl(WifiDirectTransportCallback):
    """Forwards the peer-stream slot's wake to :class:`PeerStreamManager`.

    The core fires it only for a body queued toward an address a stream has
    proved, so nothing is scheduled for a manager that holds no stream.
    """

    def __init__(self, manager: PeerStreamManager | None) -> None:
        self._manager = manager

    def on_messages_available(self) -> None:
        if self._manager is not None:
            self._manager.on_messages_available()


class _NostrTransportCallbackImpl(NostrTransportCallback):
    """Stub — no desktop Nostr manager; apps driving Nostr manually must
    call ``protocol.set_nostr_transport_callback()`` with their own impl."""

    def on_messages_available(self) -> None:
        pass


class _ReticulumTransportCallbackImpl(ReticulumTransportCallback):
    """Forwards the ``reticulum`` slot's wake to :class:`GatewayManager`.

    The core fires it when a frame is queued for this carrier; the manager
    drains only once the gateway has bound the session, so a wake for an
    unattached manager is one drain that returns at once. An application
    that drives the slot itself replaces this through
    ``protocol.set_reticulum_transport_callback``.
    """

    def __init__(self, manager: GatewayManager | None) -> None:
        self._manager = manager

    def on_messages_available(self) -> None:
        if self._manager is not None:
            self._manager.on_messages_available()


#: Where :class:`ProtocolManager` finds the sealed MLS store's root when
#: ``mls_root`` is not given.
_MLS_ROOT_ENV = "OFFLINE_PROTOCOL_MLS_ROOT"
#: Length of a store key.
_STORE_KEY_BYTES = 32


def _decode_store_key_text(variable: str, text: str) -> bytes:
    """A store key from its text form: 64 hex digits, or standard base64.

    The same forms the Rust ``EnvStoreKey`` accepts, so one secret works
    whichever side reads it. Base64 must be canonical (it re-encodes to the
    same text), as the Rust decoder requires.
    """
    text = text.strip()
    if len(text) == 2 * _STORE_KEY_BYTES and all(c in "0123456789abcdefABCDEF" for c in text):
        return bytes.fromhex(text)
    unpadded = text.rstrip("=")
    try:
        raw = base64.b64decode(unpadded + "=" * (-len(unpadded) % 4), validate=True)
    except (binascii.Error, ValueError):
        raw = b""
    canonical = base64.b64encode(raw).decode("ascii")
    if len(raw) == _STORE_KEY_BYTES and text in (canonical, canonical.rstrip("=")):
        return raw
    raise ValueError(
        f"{variable} must hold a {_STORE_KEY_BYTES}-byte store key as 64 hex "
        "digits or as base64"
    )


def _run_here(call: Callable[[], Any]) -> asyncio.Future[Any]:
    """Runs ``call`` on this thread and returns a future that is already
    done, carrying its result or its error."""
    done: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
    try:
        done.set_result(call())
    except Exception as err:
        done.set_exception(err)
    return done


def _forget_frames(err: BaseException) -> None:
    """Drops the traceback of an exception a teardown caught and logged.

    The traceback holds the teardown's frames, and through them the
    manager. The executor future that carried the exception keeps it, in a
    reference cycle that Python 3.10 frees only when the collector runs, so
    a stopped or closed manager outlived ``del`` there (3.11 and later free
    it at once). Nothing reads the traceback once it is logged.
    """
    err.__traceback__ = None


def _hand_off(call: Callable[[], Any]) -> asyncio.Future[Any]:
    """Starts a blocking core call off the loop and returns its future.

    A teardown must be able to finish on any loop it is asked to finish on.
    A loop whose default executor has been shut down refuses the hand-off
    before anything is submitted, so the call runs here instead: blocking
    the loop for one teardown step is better than a manager that can never
    release what it holds.
    """
    try:
        return asyncio.get_running_loop().run_in_executor(None, call)
    except RuntimeError:
        return _run_here(call)


def _require_root(value: str | Path | None, variable: str, what: str) -> str:
    if value is not None and str(value).strip():
        return str(value)
    configured = os.environ.get(variable)
    if configured and configured.strip():
        # A service manager's environment file can carry stray whitespace;
        # the key text is trimmed for the same reason. An argument is taken
        # as given, since a path may legitimately end in a space.
        return configured.strip()
    raise ValueError(f"the file stores need {what}; pass it or set {variable}")


class _FileStores:
    """The built-in file stores: where they live and where the key comes from.

    The roots are resolved at construction so a missing one fails there.
    The key is read when :meth:`initialize` runs and handed to the core; a
    key passed as bytes is dropped once the core has taken it, and one read
    from the environment is never kept.
    """

    def __init__(
        self,
        *,
        mls_root: str | Path | None,
        state_root: str | Path | None,
        store_key: bytes | bytearray | None,
        store_key_env: str | None,
    ) -> None:
        if store_key is not None and store_key_env is not None:
            raise ValueError("pass store_key or store_key_env, not both")
        if store_key is not None:
            if not isinstance(store_key, (bytes, bytearray)):
                raise TypeError("store_key must be bytes")
            if len(store_key) != _STORE_KEY_BYTES:
                raise ValueError(
                    f"store_key must be {_STORE_KEY_BYTES} bytes, got {len(store_key)}"
                )
            if not any(store_key):
                raise ValueError(
                    "store_key is all zero: an unset buffer, not a key"
                )
        if store_key_env is not None and not store_key_env.strip():
            raise ValueError("store_key_env must name an environment variable")
        self._mls_root = _require_root(mls_root, _MLS_ROOT_ENV, "mls_root")
        self._state_root = _require_root(state_root, _STATE_ROOT_ENV, "state_root")
        # A snapshot, not the caller's buffer: a bytearray the caller reuses
        # before `start()` would otherwise create a new store sealed under
        # whatever the buffer holds by then, and the real key would be
        # refused on every later run.
        self._store_key: bytes | None = (
            bytes(store_key) if store_key is not None else None
        )
        self._store_key_env = store_key_env

    def _key(self) -> bytes:
        if self._store_key is not None:
            return self._store_key
        variable = self._store_key_env or ""
        text = os.environ.get(variable)
        if text is None:
            raise ValueError(f"the environment variable {variable} is not set")
        return _decode_store_key_text(variable, text)

    def forget_key(self) -> None:
        """Drops a key the core will never take: the manager was closed."""
        self._store_key = None

    def initialize(self, protocol: OfflineProtocol) -> None:
        # A restart of the same manager: the stores are already open, and
        # the key was dropped when the core took it.
        if protocol.is_mls_initialized():
            return
        protocol.initialize_mls_with_file_stores(
            self._mls_root, self._state_root, self._key()
        )
        # Kept until the core accepted it, so a refused start can be retried.
        self._store_key = None


class _KeyMaterial(MlsStorageProvider):
    """The application's key store, with ``load`` returning ``bytes``.

    ``MlsStorageProvider`` carried lists of integers up to 0.35.1. A store
    written for that still returns one, which the generated code passes to the
    library unchecked, and the engine is unusable from then on.
    """

    def __init__(self, inner: Any) -> None:
        self._inner = inner

    def store(self, key_type: str, key_id: str, data: bytes) -> None:
        self._inner.store(key_type, key_id, data)

    def load(self, key_type: str, key_id: str) -> bytes | None:
        data = self._inner.load(key_type, key_id)
        return data if data is None or isinstance(data, bytes) else bytes(data)

    def delete(self, key_type: str, key_id: str) -> None:
        self._inner.delete(key_type, key_id)

    def list_keys(self, key_type: str) -> list[str]:
        return self._inner.list_keys(key_type)


class ProtocolManager:
    """Manages the full protocol lifecycle for desktop platforms.

    Typical usage::

        async with ProtocolManager(config, state_root="/app/install/state") as pm:
            pm.on_event(lambda e: print(e))
            pm.internet.configure(server_url="ws://relay.example.com")
            await pm.internet.start()
            pm.send_message("peer-id", "hello")

    Or without ``async with``::

        pm = ProtocolManager(config, state_root="/app/install/state")
        await pm.start()
        ...
        await pm.stop()

    :meth:`stop` leaves the manager ready for another :meth:`start`.
    :meth:`close` is final: it stops, and with the file stores it releases
    their directories at once, so a new manager can open them while this one
    still exists. Leaving ``async with`` closes a manager that uses the file
    stores and stops any other.

    Parameters
    ----------
    config:
        ``ProtocolConfig`` dict/object (UniFFI-generated).
    event_handler:
        Optional callback invoked for every protocol event (parsed JSON dict).
    storage:
        Optional ``MlsStorageProvider`` for MLS key material.  Defaults to
        :class:`SecureStorage` backed by the platform keyring.
    state_storage:
        Optional ``ProtocolStateStorageProvider`` for restartable delivery
        state. When omitted, ``state_root`` or ``OFFLINE_PROTOCOL_STATE_ROOT``
        must select an application-owned directory that the installer removes
        with the application.
    state_root:
        Root directory for protocol state: the built-in
        :class:`AppStateStorage`, or the file stores' protocol-state half.
        Ignored when ``state_storage`` is supplied.
    store_key:
        Selects the SDK's built-in file stores instead of ``SecureStorage``
        and ``AppStateStorage``: 32 bytes that seal every MLS record (the
        identity, group state, and the key that seals protocol state). For a
        host with a filesystem and no platform keyring, such as a headless
        Linux service. Exclusive with ``store_key_env``, ``storage`` and
        ``state_storage``.
    store_key_env:
        Selects the file stores like ``store_key``, reading the key when
        :meth:`start` runs from this environment variable, as 64 hex digits
        or as base64 (conventionally ``OFFLINE_PROTOCOL_STORE_KEY``). This is
        how a service manager usually hands a process a secret; unset the
        variable after :meth:`start` if nothing else needs it.
    mls_root:
        Root directory of the sealed MLS store in file-store mode, or
        ``OFFLINE_PROTOCOL_MLS_ROOT``. It holds this device's identity, so it
        must survive an upgrade, and it should not be ``state_root``.

    With the file stores, :meth:`start` raises when MLS cannot be
    initialised (a wrong key, a directory another process holds) instead of
    starting without encryption: an operator who supplied a key asked for
    the sealed store, and a service that runs without it has lost its
    identity without saying so.
    """

    def __init__(
        self,
        config: ProtocolConfig,
        event_handler: Callable[[dict[str, Any]], None] | None = None,
        storage: Any | None = None,
        state_storage: Any | None = None,
        *,
        state_root: str | Path | None = None,
        store_key: bytes | bytearray | None = None,
        store_key_env: str | None = None,
        mls_root: str | Path | None = None,
    ) -> None:
        self._config = config
        self._event_handler = event_handler

        profile = config.profile  # type: ignore[union-attr]
        app_id = config.app_label  # type: ignore[union-attr]

        # The built-in file stores, when a store key was given. Opened by
        # the core in `start()`; nothing on this side holds them.
        self._file_stores: _FileStores | None = None
        if store_key is not None or store_key_env is not None:
            if storage is not None or state_storage is not None:
                raise ValueError(
                    "store_key/store_key_env select the built-in file stores; "
                    "they cannot be combined with storage= or state_storage="
                )
            self._file_stores = _FileStores(
                mls_root=mls_root,
                state_root=state_root,
                store_key=store_key,
                store_key_env=store_key_env,
            )
            self._storage: Any | None = None
            self._state_storage: Any | None = None
        else:
            storage_namespace = account_storage_namespace(app_id, profile)
            self._storage = (
                storage
                if storage is not None
                else SecureStorage(namespace=storage_namespace)
            )
            self._state_storage = (
                state_storage
                if state_storage is not None
                else AppStateStorage(root=state_root, namespace=storage_namespace)
            )

        # Create the core protocol instance
        self._protocol = OfflineProtocol(config)

        # Transport managers still carry the profile rather than this device's
        # address: the address is derived when `start()` initialises MLS, which
        # is after this point. Moving the transport surfaces onto the address
        # is done as one piece with the rest of the transport identity work.
        device_id = profile

        # Transport managers
        self.ble: BleManager | None = None
        if getattr(config, "ble_enabled", False):
            self.ble = BleManager(self._protocol, device_id)

        self.internet: InternetManager | None = None
        if getattr(config, "internet_enabled", False):
            self.internet = InternetManager(self._protocol, device_id, app_id=app_id)

        self.ble_peripheral: BlePeripheral | None = None
        if getattr(config, "ble_enabled", False):
            self.ble_peripheral = BlePeripheral(self._protocol, device_id)
            if self.ble is not None:
                # A hello from a peer our own central already proved does not
                # announce it twice, and the peer's central leaving does not
                # report lost a peer our client link still reaches.
                self.ble_peripheral.peer_linked_elsewhere = _weak_probe(self.ble.holds_peer)
                # And the other way: our client link going away does not
                # report lost a peer whose central is bound on our peripheral.
                self.ble.peer_linked_elsewhere = _weak_probe(self.ble_peripheral.holds_peer)

        # The peer-stream transport behind the `wifi_direct` slot: TCP
        # streams to configured or discovered hosts, each proved by the
        # preamble exchange. Started by the caller after `start()`, once
        # this device has an address to prove; stopped here.
        self.peer_stream: PeerStreamManager | None = None
        if getattr(config, "wifi_direct_enabled", False):
            self.peer_stream = PeerStreamManager(self._protocol)

        # The gateway-daemon client behind the `reticulum` slot: TCP to a
        # daemon built to the gateway contract, attached with a signed
        # address declaration, each send settled on the gateway's verdict.
        # Configured and started by the caller after `start()`, once this
        # device has an address to declare; stopped here.
        self.gateway: GatewayManager | None = None
        if getattr(config, "reticulum_enabled", False):
            self.gateway = GatewayManager(self._protocol, device_id)

        # Processing loop task
        self._process_task: asyncio.Task[None] | None = None
        self._running = False
        # Set while a teardown has begun and not run to its end: a `stop()`
        # cancelled part-way, or one whose engine stop raised. `_running` is
        # already False then, so without this a retry would return at once
        # and leave the callbacks, and with them the store locks, held.
        self._teardown_pending = False
        # One teardown at a time. A second stop() (a signal handler racing an
        # `async with` exit) would otherwise stop the engine and release the
        # callbacks while the first is still inside a transport, and two
        # transport stops would interleave over the same sockets.
        self._stop_lock = asyncio.Lock()
        # Set by `close()`. The core has given up its stores by then, so a
        # later `start()` would run an engine that cannot write.
        self._closed = False

        # Registry of objects whose pointers are held by the Rust/UniFFI side.
        # Prevents garbage collection while the protocol is alive.
        self._prevent_gc: list[Any] = []

    @property
    def protocol(self) -> OfflineProtocol:
        """Direct access to the underlying UniFFI ``OfflineProtocol``."""
        return self._protocol

    # -- lifecycle ------------------------------------------------------------

    @property
    def local_address(self) -> str | None:
        """This device's derived ``off1…`` address, or ``None`` before start.

        Derived from the identity key in this profile's storage rather than
        chosen by the caller, and stable across restarts of the same profile.
        """
        return self._protocol.local_address()

    async def start(self) -> None:
        """Wire callbacks, initialise MLS, and start the processing loop."""
        if self._closed:
            raise RuntimeError(
                "this ProtocolManager is closed: close() released its stores "
                "for good, create a new manager"
            )
        if self._running:
            return

        # Set event callback
        self._event_cb = _EventCallbackImpl(self._event_handler)
        self._protocol.set_event_callback(self._event_cb)

        # Set transport callbacks
        self._ble_cb = _BleTransportCallbackImpl(self.ble, self.ble_peripheral)
        self._protocol.set_ble_transport_callback(self._ble_cb)

        # Mirror the RN iOS/Android modules: only wire the peer-stream,
        # nostr and reticulum callbacks when the transport is enabled in
        # config. Installing a stub unconditionally would silently swallow
        # `on_messages_available` on desktop apps that enable the transport
        # but drive it themselves.
        self._wifi_cb: _WifiDirectTransportCallbackImpl | None = None
        if self.peer_stream is not None:
            self._wifi_cb = _WifiDirectTransportCallbackImpl(self.peer_stream)
            self._protocol.set_wifi_direct_transport_callback(self._wifi_cb)

        self._nostr_cb: _NostrTransportCallbackImpl | None = None
        if getattr(self._config, "nostr_enabled", False):
            self._nostr_cb = _NostrTransportCallbackImpl()
            self._protocol.set_nostr_transport_callback(self._nostr_cb)

        self._reticulum_cb: _ReticulumTransportCallbackImpl | None = None
        if getattr(self._config, "reticulum_enabled", False):
            self._reticulum_cb = _ReticulumTransportCallbackImpl(self.gateway)
            self._protocol.set_reticulum_transport_callback(self._reticulum_cb)

        # Keep strong references to all objects passed to the Rust/UniFFI
        # side so that Python's GC cannot collect them while Rust holds
        # raw callback pointers.
        self._prevent_gc = [self._event_cb, self._ble_cb]
        if self._storage is not None:
            self._prevent_gc.append(self._storage)
        if self._state_storage is not None:
            self._prevent_gc.append(self._state_storage)
        if self._wifi_cb is not None:
            self._prevent_gc.append(self._wifi_cb)
        if self._nostr_cb is not None:
            self._prevent_gc.append(self._nostr_cb)
        if self._reticulum_cb is not None:
            self._prevent_gc.append(self._reticulum_cb)

        # Initialise MLS encryption
        if self._file_stores is not None:
            # Fails closed: a refused key or a held directory raises here,
            # before the engine starts, rather than running without the
            # identity the operator's key protects. The callbacks above are
            # already registered and `stop()` does nothing for a manager
            # that never ran, so release them here or the core (and, through
            # a handler that reaches it, the manager) outlives every refusal.
            try:
                self._file_stores.initialize(self._protocol)
            except BaseException:
                self._release_callbacks()
                raise
        else:
            try:
                self._protocol.initialize_mls(
                    _KeyMaterial(self._storage), self._state_storage
                )
            except Exception as exc:
                logger.warning("MLS initialisation failed (non-fatal): %s", exc)

        # Start the protocol engine. A refusal here comes after the stores
        # opened, and `stop()` does nothing for a manager that never ran, so
        # release the callbacks now or the stores stay held for good.
        try:
            self._protocol.start()
        except BaseException:
            self._release_callbacks()
            raise
        self._running = True

        # Start the 100 ms processing loop
        self._process_task = asyncio.ensure_future(self._process_loop())

        logger.info("ProtocolManager started (address=%s)", self.local_address)

    async def stop(self) -> None:
        """Stop all transports and the processing loop.

        The manager can be started again. With the file stores, the
        directories stay open for that restart: use :meth:`close` to give
        them up.
        """
        async with self._stop_lock:
            await self._stop_locked()

    async def close(self) -> None:
        """Stop, and release what this manager holds, for good.

        With the file stores, both directories are released before this
        returns, whatever still refers to the manager or to ``protocol``: a
        name the application kept, an event handler, an exception. A new
        manager can open them at once. Without an explicit release the
        directories stay locked until the core object is freed, and when
        that happens is the interpreter's decision, not the caller's.

        The manager cannot be started again; create a new one. Safe to call
        twice, and on a manager that never started. Raises
        ``ProtocolError.InvalidState`` when the engine could not be stopped:
        nothing was released, the manager is not closed, and the call can be
        repeated. A call cancelled while the core is releasing the stores
        still releases them, and the manager is closed once it has.
        """
        await self.stop()
        if self._file_stores is None:
            # Nothing of this manager's outlives a stopped engine, and the
            # core has no stores to ask, so an engine that would not stop is
            # reported here.
            if self._teardown_pending:
                raise ProtocolError.InvalidState(
                    "close() could not stop the engine, so the manager is "
                    "not closed; call close() again"
                )
            self._closed = True
            return
        # Off the loop: when `stop()` could not disable telemetry, the core
        # does it here, and the uploader's final flush can block for up to
        # three seconds. Shielded, and marked from the hand-off itself: a
        # caller's cancel does not stop the core, so the manager has to end
        # up closed whether or not anyone is still waiting for it.
        release = _hand_off(self._protocol.close_file_stores)
        if release.done():
            # Already over (the call ran here, or its worker was quick). A
            # callback added now would run on a later loop turn, after this
            # method had returned a manager not yet marked closed.
            self._closed_by(release)
            release.result()
            return
        release.add_done_callback(self._closed_by)
        await asyncio.shield(release)

    def _closed_by(self, release: asyncio.Future[Any]) -> None:
        """Marks the manager closed once the core released the stores."""
        if release.cancelled() or release.exception() is not None:
            return
        self._closed = True
        if self._file_stores is not None:
            self._file_stores.forget_key()
        if self._teardown_pending:
            # `stop()` could not finish (telemetry would not disable, or the
            # engine lock was poisoned), and the core released the stores
            # anyway, which it does only for an engine that runs no more.
            # What `stop()` held back for a running engine can go.
            self._release_callbacks()
            self._prevent_gc.clear()
            self._teardown_pending = False

    async def _stop_locked(self) -> None:
        if not self._running and not self._teardown_pending:
            return

        self._running = False
        self._teardown_pending = True

        # Cancel processing loop
        if self._process_task is not None and not self._process_task.done():
            self._process_task.cancel()
            # Waited on, never awaited. A CancelledError raised here is then
            # always the caller's (a shutdown deadline), never the process
            # task's own: awaiting the task would raise for both, and a
            # handler that swallowed the task's would swallow the caller's
            # cancel with it and run the teardown to its end regardless.
            await asyncio.wait({self._process_task})
        self._process_task = None

        # One loop turn, always. A caller that retries after a cancelled
        # stop() is still inside the task step that threw the CancelledError,
        # and that step holds the exception (and through its traceback the
        # first stop()'s frames, so this manager) until the task next
        # suspends. Nothing below is certain to suspend: on Python 3.13+ an
        # executor hand-off whose worker already finished completes in
        # place. Without this turn the manager outlived `del` about one time
        # in fifty, and the next manager was refused its directories. Taken
        # here, after the process loop was cancelled, and not on entry: a
        # turn before the cancel lets that loop run one more tick, and
        # deliver one more message, after `stop()` was called.
        await asyncio.sleep(0)

        # Stop transports
        if self.ble is not None:
            await self.ble.stop()
        if self.ble_peripheral is not None:
            await self.ble_peripheral.stop()
        if self.internet is not None:
            await self.internet.stop()
        if self.peer_stream is not None:
            await self.peer_stream.stop()
        if self.gateway is not None:
            await self.gateway.stop()

        # Give the telemetry pipe its final flush while the process is still
        # ours to block: the pipe would also stop when the protocol is
        # dropped, but an explicit disable is what puts the last batch on the
        # wire rather than in the durable queue. Idempotent on the Rust side.
        teardown_clean = True
        try:
            # Off the loop: the final flush blocks for up to three seconds,
            # and every other awaitable in this teardown would wait behind it.
            await _hand_off(self.disable_telemetry)
        except Exception as err:
            teardown_clean = False
            logger.debug(
                "disable_telemetry raised during stop (non-fatal)",
                exc_info=True,
            )
            _forget_frames(err)

        # Stop protocol engine
        try:
            self._protocol.stop()
        except Exception as err:
            teardown_clean = False
            logger.debug("protocol.stop() raised (non-fatal)", exc_info=True)
            _forget_frames(err)

        if teardown_clean:
            self._release_callbacks()

        # Only release GC pins once Rust has confirmed it no longer holds
        # callback handles. If either teardown step raised, Rust may still
        # hold pointers to the pinned objects — dropping the last strong
        # reference here would create a use-after-free risk on any future
        # callback fire.
        if teardown_clean:
            self._prevent_gc.clear()
            self._teardown_pending = False
        elif self._prevent_gc:
            logger.warning(
                "ProtocolManager stop() encountered errors; retaining %d GC "
                "pins so Rust callbacks cannot dangle.",
                len(self._prevent_gc),
            )

        logger.info("ProtocolManager stopped")

    def _release_callbacks(self) -> None:
        """Replaces the callbacks that can reach this manager with inert ones.

        The core holds every registered callback. The BLE, peer-stream and
        gateway callbacks hold their managers, the event callback holds the
        application's handler (often a bound method of the object that owns
        this manager, or a closure over it), and an application that drives
        Nostr or the gateway slot itself registers its own callback, which
        needs the core to drain it. Each of those reaches
        the core again, and the cycle runs through Rust, so Python's
        collector cannot see it, let alone break it: without this a stopped
        manager is never freed. With the file stores that is not a leak but
        an outage, because the core holds each store's directory lock and
        every later manager over the same directories is refused.
        :meth:`start` registers the real callbacks again.
        """
        # Every slot, whether or not this manager registered it: the app
        # may have. Each in its own `try`, so one refusal cannot leave the
        # rest held. Every setter accepts a callback for a disabled transport.
        core = self._protocol
        for register, inert in (
            (core.set_event_callback, _EventCallbackImpl(None)),
            (core.set_ble_transport_callback, _BleTransportCallbackImpl(None, None)),
            (
                core.set_wifi_direct_transport_callback,
                _WifiDirectTransportCallbackImpl(None),
            ),
            (core.set_nostr_transport_callback, _NostrTransportCallbackImpl()),
            (core.set_reticulum_transport_callback, _ReticulumTransportCallbackImpl(None)),
        ):
            try:
                register(inert)
            except Exception:
                logger.debug("releasing a callback raised (non-fatal)", exc_info=True)

    def __del__(self) -> None:
        # A constructor that raised (a refused argument) leaves no `_running`.
        if getattr(self, "_running", False):
            logger.error(
                "ProtocolManager garbage-collected while still running! "
                "Call await stop() before discarding the manager to avoid "
                "dangling callback pointers on the Rust side."
            )

    async def __aenter__(self) -> ProtocolManager:
        try:
            await self.start()
        except BaseException:
            # `__aexit__` does not run for an entry that failed, and
            # `async with ProtocolManager(...)` leaves the caller no name to
            # close. A start that fails after the stores opened would hold
            # the directories for as long as the exception lives.
            if self._file_stores is not None:
                try:
                    await self.close()
                except Exception:
                    logger.debug(
                        "close() after a failed start raised (non-fatal)",
                        exc_info=True,
                    )
            raise
        return self

    async def __aexit__(self, *exc: Any) -> None:
        # The file stores hold their directories until they are closed, and
        # the name bound by `async with ... as pm` outlives the block, so a
        # stop alone would refuse the next block over the same directories.
        # Any other manager keeps the exit it always had, and can be entered
        # again.
        if self._file_stores is not None:
            await self.close()
        else:
            await self.stop()

    # -- event handling -------------------------------------------------------

    def on_event(self, handler: Callable[[dict[str, Any]], None]) -> None:
        """Register an event handler (replaces the current one)."""
        self._event_handler = handler
        # Update the live callback
        if hasattr(self, "_event_cb"):
            self._event_cb._handler = handler

    # -- convenience wrappers -------------------------------------------------

    def send_message(
        self,
        recipient: str,
        content: str,
        *,
        priority: MessagePriority = MessagePriority.MEDIUM,
        reply_to: str | None = None,
    ) -> str:
        """Send a text message and return its message ID.

        ``recipient == "*"`` is a **BLE-only convenience** in this
        wrapper: the message is fanned out one-per-peer to every known
        BLE peer (``get_known_ble_peers``). The Rust core's
        ``BleTransport::send()`` treats ``"*"`` as a literal peer-ID
        lookup which always fails, so the fan-out is required for BLE.

        This wrapper does **not** attempt cross-transport broadcast:
        other transports (Internet, Nostr, Reticulum, Wi-Fi Direct)
        accept ``"*"`` into their send queue but their broadcast
        semantics are platform-layer concerns and are not routed
        automatically by ``send_message``. If you need Nostr or
        Internet broadcast, drive those transports directly.

        Raises
        ------
        ValueError
            If ``recipient == "*"`` and no BLE peers are currently known.
            To tolerate an empty BLE peer set, query
            ``get_known_ble_peers`` first or catch this exception.
        """
        if recipient == "*":
            peers = self.get_known_ble_peers()
            if not peers:
                raise ValueError(
                    "ProtocolManager's '*' broadcast fans out over BLE "
                    "peers only; no BLE peers are currently known. "
                    "Use get_known_ble_peers() to check before sending, "
                    "or address a specific peer directly."
                )
            last_id = ""
            for peer_id in peers:
                last_id = self._protocol.send_message(
                    recipient=peer_id,
                    content=content,
                    priority=priority,
                    reply_to_msg=reply_to,
                )
            return last_id

        return self._protocol.send_message(
            recipient=recipient,
            content=content,
            priority=priority,
            reply_to_msg=reply_to,
        )

    def get_known_ble_peers(self) -> list[str]:
        """Return user_ids of all BLE-discovered peers (deduplicated).

        Public because ``send_message("*")`` documents it as the
        escape hatch for callers that want to check before a broadcast.
        Union of central-mode (``self.ble``) and peripheral-mode
        (``self.ble_peripheral``) peer maps.
        """
        peers: list[str] = []
        if self.ble is not None:
            try:
                with self.ble._lock:
                    peers.extend(self.ble._peer_device_ids.values())
            except Exception:
                logger.debug("ble peer lookup failed", exc_info=True)
        if self.ble_peripheral is not None:
            try:
                with self.ble_peripheral._lock:
                    peers.extend(self.ble_peripheral._central_to_user_id.values())
            except Exception:
                logger.debug("ble_peripheral peer lookup failed", exc_info=True)
        return list(set(peers))

    def get_state(self) -> Any:
        """Return the current protocol state."""
        return self._protocol.get_state()

    # -- telemetry ------------------------------------------------------------

    def enable_telemetry(
        self,
        api_key: str,
        app_id: str,
        app_version: str | None = None,
        *,
        debug: bool | None = None,
        flush_interval_ms: int | None = None,
        max_batch_bytes: int | None = None,
        max_buffered_records: int | None = None,
        include_device_id: bool | None = None,
        scrub_ids: bool | None = None,
        mls_verbosity: MlsVerbosity | None = None,
        metrics_cadence_ms: int | None = None,
        routing_diagnostic: bool | None = None,
        mls_sampling_bypass: bool | None = None,
        app_state: AppState = AppState.ACTIVE,
    ) -> None:
        """Enable telemetry: the SDK collects, batches and uploads accepted
        events to the Offline Protocol ingest itself, on a background thread
        inside the native library.

        ``api_key`` and ``app_id`` come from the developer portal. The host
        platform is filled in from :mod:`platform`, never by the caller.
        Every keyword argument left ``None`` keeps the Rust default. The
        batch queue is durable from the first batch, because
        :meth:`start` attaches the protocol-state store before anything is
        emitted.

        Raises ``ProtocolError.TelemetryConfigInvalid`` naming the refused
        field. Calling it again replaces the running pipe after its final
        flush. See ``docs/telemetry.md`` for what leaves the device.
        """
        os_kind, os_major = _host_platform()
        config = TelemetryConfig(
            api_key=api_key,
            app_id=app_id,
            os=os_kind,
            os_major=os_major,
            app_version=app_version,
            debug=debug,
            flush_interval_ms=flush_interval_ms,
            max_batch_bytes=max_batch_bytes,
            max_buffered_records=max_buffered_records,
            include_device_id=include_device_id,
            scrub_ids=scrub_ids,
            mls_verbosity=mls_verbosity,
            metrics_cadence_ms=metrics_cadence_ms,
            routing_diagnostic=routing_diagnostic,
            mls_sampling_bypass=mls_sampling_bypass,
        )
        self._protocol.enable_telemetry(config, app_state)

    def disable_telemetry(self) -> None:
        """Disable telemetry after one final flush of up to three seconds.
        Idempotent.

        **Blocks the calling thread** for the length of that flush. This
        manager is otherwise asyncio-based, so from a coroutine call it as
        ``await asyncio.to_thread(manager.disable_telemetry)`` rather than
        directly, the way :meth:`stop` already hands its blocking work off.
        """
        self._protocol.disable_telemetry()

    def flush_telemetry(self) -> None:
        """Ask the uploader to send what is queued now. Returns at once."""
        self._protocol.flush_telemetry()

    def telemetry_stats(self) -> TelemetryStats | None:
        """The pipe's counters, or ``None`` while telemetry is not enabled.

        ``accepted_events`` is what the ingest reported accepting, which is
        what an invoice is reconciled against; ``dropped`` counts events
        lost to the ring buffer, the queue caps, the six-day expiry, a
        permanent rejection, or everything queued or collected after the
        ingest reported the application's telemetry toggle off;
        ``last_error`` is the most recent send failure.
        """
        return self._protocol.telemetry_stats()

    def end_telemetry_session(self) -> None:
        """Close the current telemetry session: a summary, a flush of up to
        three seconds, then a fresh session id.

        **Blocks the calling thread** for the length of that flush; see
        :meth:`disable_telemetry`. :meth:`flush_telemetry` is the
        non-blocking call.
        """
        self._protocol.end_telemetry_session()

    def notify_app_state(self, state: AppState) -> None:
        """Report an application lifecycle transition. ``BACKGROUND`` closes
        the session and requests a flush; the first ``ACTIVE`` after it
        opens the next one. A desktop host that has no such lifecycle never
        needs to call this."""
        self._protocol.notify_app_state(state)

    def set_telemetry_enabled(self, enabled: bool) -> None:
        """Stop or resume collection without tearing the pipe down. Off,
        every emit costs one atomic load and nothing is buffered; what is
        already queued still drains."""
        self._protocol.set_telemetry_enabled(enabled)

    def telemetry_install_id(self) -> str | None:
        """Stable, opaque per-install telemetry identifier (32 hex chars),
        derived from the SDK-managed persistent scrub secret. The secret
        itself never crosses the FFI and cannot be recovered from the id.

        Returns ``None`` until the persistent secret is available, which is
        after :meth:`start` has wired secure storage. Stamped on telemetry
        batches only when ``include_device_id`` was set; that setting is a
        disclosure decision, see ``docs/privacy.md``.
        """
        return self._protocol.telemetry_install_id()

    # -- processing loop ------------------------------------------------------

    async def _process_loop(self) -> None:
        """Call ``protocol.process()`` every 100 ms (matches iOS/Android)."""
        try:
            while self._running:
                try:
                    self._protocol.process()
                    self._drain_incoming_messages()
                except Exception as exc:
                    logger.error("Process error: %s", exc)
                await asyncio.sleep(_PROCESS_INTERVAL)
        except asyncio.CancelledError:
            return

    def _drain_incoming_messages(self) -> None:
        """Drain up to 100 messages per tick and dispatch to the event handler.

        ``receive_message()`` returns JSON strings.  Each message is parsed
        and forwarded as a ``message_received`` event so that users only need
        to subscribe to the event handler (matching the iOS/Android pattern).

        Note: because the processing loop consumes this queue, calling
        ``protocol.receive_message()`` directly while ProtocolManager is
        running will always return ``None``.
        """
        handler = self._event_handler
        drained = 0
        while drained < _MAX_MESSAGES_PER_TICK:
            raw = self._protocol.receive_message()
            if raw is None:
                break
            drained += 1

            try:
                event = json.loads(raw)
                if isinstance(event, dict):
                    event.setdefault("type", "message_received")
                else:
                    event = {"type": "message_received", "raw": raw}
            except json.JSONDecodeError:
                event = {"type": "message_received", "raw": raw}

            # Resolve BLE peripheral peer identity from the sender field.
            # The BLE central path reads the DEVICE_ID characteristic to
            # learn the peer's user_id; the peripheral has no equivalent
            # mechanism, so we extract it from the first received message.
            if (
                self.ble_peripheral is not None
                and isinstance(event, dict)
                and event.get("type") == "message_received"
            ):
                sender = event.get("sender") or event.get("sender_id")
                if sender:
                    self.ble_peripheral.resolve_sender_identity(sender)

            if handler is not None:
                try:
                    handler(event)
                except Exception:
                    logger.debug("Event handler error for message", exc_info=True)
        if drained == _MAX_MESSAGES_PER_TICK:
            logger.warning(
                "Capped receiveMessage drain at %d for this tick",
                _MAX_MESSAGES_PER_TICK,
            )


def _host_platform() -> tuple[TelemetryOs, int]:
    """The host as the telemetry ingest names it, and its major version.

    Filled here rather than by the caller: the ingest keys its per-platform
    aggregates on these, and a value the application cannot set is a value
    it cannot set wrong.
    """
    system = platform.system()
    if system == "Darwin":
        release = platform.mac_ver()[0] or "0"
        return TelemetryOs.MACOS, _major(release)
    if system == "Linux":
        return TelemetryOs.LINUX, _major(platform.release())
    if system == "Windows":
        # `platform.release()` answers "10" on Windows 11, so on its own it
        # would fold two releases into one bucket for the whole life of the
        # aggregate. The build number is what separates them: 22000 is the
        # first Windows 11 build, and Microsoft never moved it.
        try:
            build = sys.getwindowsversion().build  # type: ignore[attr-defined]
        except (AttributeError, OSError):
            build = 0
        return TelemetryOs.WINDOWS, 11 if build >= 22000 else _major(platform.release())
    return TelemetryOs.OTHER, 0


def _major(version: str) -> int:
    head = version.split(".", 1)[0]
    digits = "".join(ch for ch in head if ch.isdigit())
    try:
        return max(0, min(int(digits), 65535)) if digits else 0
    except ValueError:
        return 0
