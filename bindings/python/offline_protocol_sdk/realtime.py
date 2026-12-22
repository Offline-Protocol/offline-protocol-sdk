"""A real-time channel to a peer on the same network (ADR 0040).

For traffic that is worthless late: a pointer, game input, a live position.
Nothing sent on it is stored, and nothing on it waits for the message engine.

One side opens, the other hears a ``realtime_link_offered`` event and accepts::

    channel = await RealtimeChannel.open(manager, peer_id, host="192.168.1.10")
    await channel.wait_open()
    channel.send_latest(0, pointer_totals)   # may be dropped, newest wins
    channel.send_reliable(key_press)         # always arrives, in order

    channel = await RealtimeChannel.accept(manager, event["link_id"], host=...)

``host`` is this device's own address on the network the two share.

This module moves datagrams and fires timers. The link itself is the FFI's
``realtime_*``, whose contract in the UDL is what :meth:`_pump` holds: after
every call, every datagram it queued is sent and every event handled.
"""

from __future__ import annotations

import asyncio
import ipaddress
import logging
import socket
from collections.abc import Callable
from typing import Any

from .offline_protocol import RealtimeEventKind
from .transport_manager import TransportError, close_datagram_transport

logger = logging.getLogger(__name__)

#: Datagrams taken from the socket's buffer between two turns of the loop are
#: cheap to hold and costly to lose, so ask for more than the default.
_RECEIVE_BUFFER = 256 * 1024


class RealtimeChannel(asyncio.DatagramProtocol):
    """One link and the UDP socket it runs on. Use it from the event loop it
    was made on. Make one with :meth:`open` or :meth:`accept`."""

    def __init__(self, protocol: Any) -> None:
        self._protocol = protocol
        self._loop = asyncio.get_running_loop()
        self._transport: asyncio.DatagramTransport | None = None
        self._scope_id = 0
        self._timer: asyncio.TimerHandle | None = None
        self._pumping = False
        self._again = False
        self._opened: asyncio.Future[None] = self._loop.create_future()
        # Nobody has to wait for it, so an unread failure is not a warning.
        self._opened.add_done_callback(
            lambda done: done.cancelled() or done.exception()
        )
        #: The link's id, as the offer event carries it.
        self.link_id = ""
        #: Why the channel ended, or ``None`` while it has not.
        self.ended: str | None = None
        #: Called with ``(key, data)`` for each latest value.
        self.on_latest: Callable[[int, bytes], None] | None = None
        #: Called with ``data`` for each reliable message.
        self.on_reliable: Callable[[bytes], None] | None = None
        #: Called once with the reason. Release held keys here.
        self.on_ended: Callable[[str], None] | None = None

    @classmethod
    async def open(cls, manager: Any, peer_id: str, host: str) -> RealtimeChannel:
        """Offer a channel to ``peer_id``. It is not open yet: see
        :meth:`wait_open`. Raises what the core raises when the peer cannot
        be offered one."""
        channel = cls(_core(manager))
        ip, port = await channel._bind(host)
        return channel._begin(
            lambda: channel._protocol.realtime_open(
                peer_id=peer_id, local_ip=ip, local_port=port
            )
        )

    @classmethod
    async def accept(cls, manager: Any, link_id: str, host: str) -> RealtimeChannel:
        """Accept the offer a ``realtime_link_offered`` event named."""
        channel = cls(_core(manager))
        ip, port = await channel._bind(host)

        def accept() -> str:
            channel._protocol.realtime_accept(
                link_id=link_id, local_ip=ip, local_port=port
            )
            return link_id

        return channel._begin(accept)

    async def wait_open(self) -> None:
        """Return once the channel is up. Raises ``TransportError`` with the
        reason when it ends first."""
        await asyncio.shield(self._opened)

    def send_latest(self, key: int, data: bytes) -> None:
        """Send the current value for ``key`` (0 to 255), at most 1,024
        bytes. It may be lost, and a newer one replaces it while it waits, so
        send whole state, such as a running total, not a step."""
        self._protocol.realtime_send_latest(
            link_id=self.link_id, key=key, data=list(data)
        )
        self._pump()

    def send_reliable(self, data: bytes) -> None:
        """Send a message of at most 1,024 bytes that arrives once and in
        order while the channel lasts."""
        self._protocol.realtime_send_reliable(link_id=self.link_id, data=list(data))
        self._pump()

    def close(self) -> None:
        """End the channel and tell the peer. ``on_ended`` is called before
        this returns, unless the channel had already ended."""
        if self.ended is None and self.link_id:
            self._protocol.realtime_close(link_id=self.link_id)
            self._pump()

    # -- the socket -----------------------------------------------------------

    async def _bind(self, host: str) -> tuple[str, int]:
        text = host.partition("%")[0]
        try:
            version = ipaddress.ip_address(text).version
        except ValueError as exc:
            raise TransportError(
                f"a real-time channel binds an IP address literal, not {host!r}"
            ) from exc
        family = socket.AF_INET6 if version == 6 else socket.AF_INET
        try:
            transport, _ = await self._loop.create_datagram_endpoint(
                lambda: self, local_addr=(host, 0), family=family
            )
        except OSError as exc:
            raise TransportError(f"real-time bind on {host} failed: {exc}") from exc
        sock = transport.get_extra_info("socket")
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, _RECEIVE_BUFFER)
        except OSError:
            logger.debug("real-time socket kept its default receive buffer")
        name = transport.get_extra_info("sockname")
        if family == socket.AF_INET6 and len(name) >= 4:
            self._scope_id = int(name[3])
        return text, int(name[1])

    def _begin(self, start: Callable[[], str]) -> RealtimeChannel:
        try:
            self.link_id = start()
        except BaseException:
            self._release()
            raise
        self._pump()
        return self

    def _release(self) -> None:
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None
        transport, self._transport = self._transport, None
        if transport is not None:
            close_datagram_transport(transport)

    def connection_made(self, transport: asyncio.BaseTransport) -> None:
        self._transport = transport  # type: ignore[assignment]

    def datagram_received(self, data: bytes, addr: Any) -> None:
        if not self.link_id or self.ended is not None:
            return
        try:
            self._protocol.realtime_datagram_received(
                link_id=self.link_id,
                source_ip=str(addr[0]).partition("%")[0],
                source_port=int(addr[1]),
                data=list(data),
            )
        except Exception as exc:
            logger.debug("real-time datagram not taken: %s", exc)
        self._pump()

    def error_received(self, exc: Exception) -> None:
        # An earlier send was refused. The link notices a peer that is gone.
        logger.debug("real-time socket error: %s", exc)

    def connection_lost(self, exc: Exception | None) -> None:
        # The socket went without a close of ours, so nothing can arrive.
        self._transport = None
        if exc is not None:
            self.close()

    # -- the pump -------------------------------------------------------------

    def _pump(self) -> None:
        """Send and handle everything queued until nothing moves, then arm
        the timer. A handler that calls back in only asks for another round,
        so events are handled in order."""
        if self._pumping:
            self._again = True
            return
        self._pumping = True
        delay: int | None = None
        try:
            while True:
                self._again = False
                self._flush()
                delay = self._protocol.realtime_tick(link_id=self.link_id)
                if not self._flush() and not self._again:
                    break
        finally:
            self._pumping = False
        if self._timer is not None:
            self._timer.cancel()
            self._timer = None
        if delay is None or self.ended is not None:
            self._release()
        else:
            self._timer = self._loop.call_later(delay / 1000, self._pump)

    def _flush(self) -> bool:
        moved = False
        while True:
            while (
                out := self._protocol.realtime_next_datagram(link_id=self.link_id)
            ) is not None:
                moved = True
                self._send(out)
            event = self._protocol.realtime_next_event(link_id=self.link_id)
            if event is None:
                return moved
            moved = True
            try:
                self._handle(event)
            except Exception:
                logger.exception("a real-time channel handler failed")

    def _handle(self, event: Any) -> None:
        if event.kind == RealtimeEventKind.LATEST:
            if self.on_latest is not None:
                self.on_latest(event.key, bytes(event.data))
        elif event.kind == RealtimeEventKind.RELIABLE:
            if self.on_reliable is not None:
                self.on_reliable(bytes(event.data))
        elif event.kind == RealtimeEventKind.OPEN:
            if not self._opened.done():
                self._opened.set_result(None)
        else:
            self.ended = event.reason
            if not self._opened.done():
                self._opened.set_exception(
                    TransportError(
                        f"the real-time channel did not open: {event.reason}"
                    )
                )
            if self.on_ended is not None:
                self.on_ended(event.reason)

    def _send(self, out: Any) -> None:
        if self._transport is None:
            return
        address: tuple[Any, ...] = (out.destination_ip, int(out.destination_port))
        ip = ipaddress.ip_address(out.destination_ip)
        if ip.version == 6:
            address += (0, self._scope_id if ip.is_link_local else 0)
        try:
            self._transport.sendto(bytes(out.data), address)
        except Exception as exc:
            logger.debug("real-time send failed: %s", exc)


def _core(manager: Any) -> Any:
    """The core object of a ``ProtocolManager``, or the object itself."""
    return getattr(manager, "_protocol", manager)
