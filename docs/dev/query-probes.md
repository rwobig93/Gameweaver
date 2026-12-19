# Server query probes

Audience: developers and coding agents.

`gw-query` checks that a game server answers its game protocol. Woven uses it for readiness (connectable), health (unreachable) and the player count in metrics. Game definitions choose the protocol with the query spec.

## Query spec

```toml
[query]
protocol = "a2s"      # a2s | minecraft | none (default)
port_role = "query"   # the named port the query is sent to
```

`gw_gamedef::QuerySpec` (`protocol`, `port_role`) is the only description of a query; `gw-query` implements the clients only. `none` means only process liveness is known. Probes only connect to loopback (`127.0.0.1`); a client refuses any other address.

## Protocols

| Protocol | Transport | Support |
| --- | --- | --- |
| `a2s` | UDP | INFO, PLAYER and RULES; challenge (`0x41`) answered by resending; split responses (`0xFFFFFFFE`) reassembled in any order, at most 32 datagrams |
| `minecraft` | TCP | Server List Ping for 1.7 and newer: handshake, status request, JSON status. The legacy pre-1.7 ping is not supported |

Timeouts are 2 s per attempt with 2 retries for A2S, and 2 s for the whole Minecraft exchange.

Bzip2 compressed split packets (old Source engine) are not supported: the response returns `QueryError::Unsupported`. Any support added later is unverified against real servers.

## Safety

Everything received is untrusted. The reader returns errors on truncation, strings and counts are capped, a datagram that fills the 4 KiB receive buffer is rejected, the Minecraft packet is capped at 256 KiB and a VarInt longer than 5 bytes is rejected. Parsers never panic; `gw_query::fuzz::{a2s_parse, slp_parse}` are the entry points for fuzz targets.

## Using the probe

`gw-woven` `runtime/probe.rs` wraps the clients: `QueryProbe::new(&spec, port).run().await` returns a `ProbeOutcome` (`NotConfigured`, `Responding { players, max_players, latency }` or `Silent { reason }`). The native runtime resolves `port_role` to a port and uses `is_ready()` as a readiness check and, every 10 s while ready, as the health check (3 failures in a row report `unresponsive`); `player_count()` is for metrics.
