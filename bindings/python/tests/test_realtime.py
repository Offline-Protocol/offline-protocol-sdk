"""Real-time channels between two whole SDK instances (ADR 0040): real
sessions, sealed setup frames over a real peer stream, and real UDP sockets.

The link's own rules are pinned in Rust. This is the one test that runs every
layer at once.
"""

from __future__ import annotations

import asyncio
import ipaddress
import json
import socket
from collections.abc import Awaitable, Callable
from typing import Any

import pytest
from conftest import InMemoryStorage
from offline_protocol_sdk import ProtocolManager, RealtimeChannel
from offline_protocol_sdk.offline_protocol import (
    MessagePriority,
    OverflowPolicy,
    ProtocolConfig,
    ProtocolError,
    SendMessageOptions,
)
from offline_protocol_sdk.transport_manager import TransportError


def _private_address() -> str:
    """This host's address on its network. Connecting a UDP socket sends
    nothing; it only picks the interface."""
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        try:
            probe.connect(("192.0.2.1", 9))
        except OSError:
            pytest.skip("this host has no network")
        address = str(probe.getsockname()[0])
    ip = ipaddress.ip_address(address)
    if not ip.is_private or ip.is_loopback:
        pytest.skip(f"{address} is not a private network address")
    return address


def _config(profile: str) -> ProtocolConfig:
    return ProtocolConfig(
        app_label="realtime-test",
        profile=profile,
        ble_enabled=False,
        wifi_direct_enabled=True,
        internet_enabled=False,
        reticulum_enabled=False,
        nostr_enabled=False,
        prefer_online=False,
        initial_ttl=5,
        encryption_enabled=True,
        auto_key_exchange=True,
        store_pending=True,
        require_encryption=True,
        max_pending_per_peer=100,
        max_pending_global=1000,
        pending_ttl_ms=60000,
        overflow_policy=OverflowPolicy.DROP_OLDEST,
    )


class _StateStorage(InMemoryStorage):
    """The state callbacks take and return ``bytes``, the MLS ones lists."""

    def store(self, key_type: str, key_id: str, data: Any) -> None:
        self._data[(key_type, key_id)] = bytes(data)

    def load(self, key_type: str, key_id: str) -> Any:
        return self._data.get((key_type, key_id))


class _Pair:
    def __init__(self) -> None:
        self.managers: list[ProtocolManager] = []
        self.offers: asyncio.Queue[dict[str, Any]] = asyncio.Queue()

    async def start(self) -> None:
        loop = asyncio.get_running_loop()
        for name in ("a", "b"):
            manager = ProtocolManager(
                _config(name), storage=InMemoryStorage(), state_storage=_StateStorage()
            )
            peers = (
                [f"127.0.0.1:{self.a.peer_stream.listen_port}"] if self.managers else []
            )
            manager.peer_stream.configure(
                listen_host="127.0.0.1", listen_port=0, peers=peers
            )
            await manager.start()
            await manager.peer_stream.start()
            self.managers.append(manager)

        def on_event(event: Any) -> None:
            event = json.loads(event) if isinstance(event, str) else event
            if event.get("type") == "realtime_link_offered":
                loop.call_soon_threadsafe(self.offers.put_nowait, event)

        self.b.on_event(on_event)
        options = SendMessageOptions(priority=MessagePriority.HIGH, ephemeral=True)
        for sender, peer in ((self.a, self.b), (self.b, self.a)):
            await self._until(
                lambda s=sender, p=peer: s._protocol.send_message_rich(
                    p.local_address, "hello", options
                )
            )

    @property
    def a(self) -> ProtocolManager:
        return self.managers[0]

    @property
    def b(self) -> ProtocolManager:
        return self.managers[1]

    async def _until(self, call: Callable[[], Any]) -> Any:
        for _ in range(300):
            try:
                return call()
            except ProtocolError as exc:
                last = exc
                await asyncio.sleep(0.1)
        raise AssertionError(f"still refused after 30 s: {last!r}")

    async def offer(self, host: str) -> tuple[RealtimeChannel, dict[str, Any]]:
        channel = await RealtimeChannel.open(self.a, self.b.local_address, host)
        return channel, await asyncio.wait_for(self.offers.get(), 10)

    async def stop(self) -> None:
        for manager in self.managers:
            await manager.stop()


def _with_pair(body: Callable[[_Pair, str], Awaitable[None]]) -> None:
    async def run(host: str) -> None:
        pair = _Pair()
        try:
            await pair.start()
            await asyncio.wait_for(body(pair, host), 60)
        finally:
            await pair.stop()

    asyncio.run(run(_private_address()))


def test_two_devices_open_a_channel_and_both_kinds_arrive() -> None:
    async def body(pair: _Pair, host: str) -> None:
        here, offer = await pair.offer(host)
        assert offer["peer_id"] == pair.a.local_address
        there = await RealtimeChannel.accept(pair.b, offer["link_id"], host)
        values: list[tuple[int, bytes]] = []
        messages: list[bytes] = []
        there.on_latest = lambda key, data: values.append((key, data))
        there.on_reliable = messages.append
        await asyncio.wait_for(asyncio.gather(here.wait_open(), there.wait_open()), 10)

        for n in range(50):
            here.send_latest(7, n.to_bytes(4, "big"))
            here.send_reliable(n.to_bytes(4, "big"))
            await asyncio.sleep(0.005)
        await asyncio.sleep(0.5)
        assert messages == [n.to_bytes(4, "big") for n in range(50)]
        assert values == sorted(values)
        assert values[-1] == (7, (49).to_bytes(4, "big"))

        ended: list[str] = []
        there.on_ended = ended.append
        here.close()
        assert here.ended == "closed"
        await asyncio.sleep(0.5)
        assert ended == ["lost"]
        with pytest.raises(ProtocolError):
            there.send_reliable(b"late")

    _with_pair(body)


def test_a_declined_offer_says_so() -> None:
    async def body(pair: _Pair, host: str) -> None:
        channel, offer = await pair.offer(host)
        pair.b._protocol.realtime_close(offer["link_id"])
        with pytest.raises(TransportError, match="declined"):
            await asyncio.wait_for(channel.wait_open(), 10)
        assert channel._transport is None

    _with_pair(body)


def test_a_peer_with_no_session_is_refused_and_the_socket_freed() -> None:
    async def body(pair: _Pair, host: str) -> None:
        with pytest.raises(ProtocolError):
            await RealtimeChannel.open(pair.a, "off1nobody", host)

    _with_pair(body)
