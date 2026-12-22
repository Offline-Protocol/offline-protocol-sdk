"""Closing a UDP transport sends what was queued on it first.

The Proactor loop (Windows) discards it on ``close()``, so these run CPython's
own Proactor transport on every platform, over a stand-in for the completion
port. With the platform's loop they would pass anywhere but Windows, and there
only fail when a heartbeat happened to share a turn with the close.
"""

from __future__ import annotations

import asyncio
import socket
from asyncio import proactor_events
from types import SimpleNamespace
from typing import Any

import pytest
from offline_protocol_sdk import RealtimeChannel
from offline_protocol_sdk.offline_protocol import RealtimeEventKind
from offline_protocol_sdk.peer_stream_manager import _WebrtcDirectListener
from offline_protocol_sdk.transport_manager import close_datagram_transport

QUEUED = [b"heartbeat", b"value", b"goodbye"]


class _CompletionPort:
    """Sends at once and reports it on the next turn, as Windows does."""

    def __init__(self, loop: asyncio.AbstractEventLoop) -> None:
        self._loop = loop
        self.stuck = False

    def sendto(
        self, sock: socket.socket, data: bytes, flags: int = 0, addr: Any = None
    ) -> asyncio.Future[int]:
        done = self._loop.create_future()
        if self.stuck:
            return done  # never reported as sent
        done.set_result(sock.sendto(data, addr))
        return done

    def recvfrom(
        self, sock: socket.socket, size: int, flags: int = 0
    ) -> asyncio.Future[Any]:
        return self._loop.create_future()  # nothing ever arrives


class _Proactor:
    """The attributes the Proactor transport reads from its loop."""

    def __init__(self) -> None:
        self._loop = asyncio.get_running_loop()
        self._proactor = _CompletionPort(self._loop)

    def __getattr__(self, name: str) -> Any:
        return getattr(self._loop, name)

    async def endpoint(
        self, protocol: asyncio.DatagramProtocol
    ) -> asyncio.DatagramTransport:
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setblocking(False)
        sock.bind(("127.0.0.1", 0))
        ready = self._loop.create_future()
        transport = proactor_events._ProactorDatagramTransport(
            self, sock, protocol, waiter=ready
        )
        await ready
        return transport


@pytest.fixture
def receiver():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 0))
        sock.setblocking(False)
        yield sock


async def _received(sock: socket.socket) -> list[bytes]:
    """What reached the socket, once the closing side has had its turns."""
    got: list[bytes] = []
    for _ in range(50):
        await asyncio.sleep(0.002)
        try:
            while True:
                got.append(sock.recv(2048))
        except BlockingIOError:
            if len(got) >= len(QUEUED):
                break
    return got


def _queue(receiver: socket.socket) -> list[SimpleNamespace]:
    ip, port = receiver.getsockname()
    return [
        SimpleNamespace(destination_ip=ip, destination_port=port, data=list(data))
        for data in QUEUED
    ]


async def test_what_was_queued_leaves_before_the_socket_closes(receiver) -> None:
    transport = await _Proactor().endpoint(asyncio.DatagramProtocol())
    for data in QUEUED:
        transport.sendto(data, receiver.getsockname())
    close_datagram_transport(transport)
    assert await _received(receiver) == QUEUED
    assert transport.is_closing()


async def test_a_buffer_nothing_empties_does_not_keep_the_socket(receiver) -> None:
    proactor = _Proactor()
    transport = await proactor.endpoint(asyncio.DatagramProtocol())
    transport.sendto(b"first", receiver.getsockname())
    # A send that never completes, not one that fails: from 3.13.18 a failed
    # send no longer strands what is queued behind it.
    proactor._proactor.stuck = True
    transport.sendto(b"second", receiver.getsockname())
    transport.sendto(b"third", receiver.getsockname())
    close_datagram_transport(transport, turns=20)
    for _ in range(25):
        await asyncio.sleep(0)
    assert transport.get_write_buffer_size() > 0
    assert transport.is_closing()


async def test_a_closed_channel_sends_its_goodbye(receiver) -> None:
    queued: list[SimpleNamespace] = []
    events: list[SimpleNamespace] = []

    def close(link_id: str) -> None:
        queued.extend(_queue(receiver))
        events.append(SimpleNamespace(kind=RealtimeEventKind.ENDED, reason="closed"))

    channel = RealtimeChannel(
        SimpleNamespace(
            realtime_close=close,
            realtime_tick=lambda link_id: None,
            realtime_next_datagram=lambda link_id: queued.pop(0) if queued else None,
            realtime_next_event=lambda link_id: events.pop(0) if events else None,
        )
    )
    await _Proactor().endpoint(channel)
    channel.link_id = "link"
    channel.close()
    assert channel.ended == "closed"
    assert await _received(receiver) == QUEUED


async def test_a_closed_listener_sends_its_goodbye(receiver) -> None:
    queued: list[SimpleNamespace] = []
    protocol = SimpleNamespace(
        webrtc_direct_close=lambda: queued.extend(_queue(receiver)),
        webrtc_direct_tick=lambda: None,
        webrtc_direct_next_datagram=lambda: queued.pop(0) if queued else None,
        webrtc_direct_next_event=lambda: None,
    )
    listener = _WebrtcDirectListener(SimpleNamespace(_protocol=protocol))
    await _Proactor().endpoint(listener)
    listener.code = SimpleNamespace()
    listener.close()
    assert await _received(receiver) == QUEUED
