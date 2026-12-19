//! Game server query probe: adapts [`gw_query`] results to the readiness and health signals
//! and the player count reported in metrics.
//!
//! The probe only reads: it never changes server state. The definition's
//! [`QuerySpec`](gw_gamedef::QuerySpec) is the only description of the query; the supervisor
//! resolves its port role to a port, runs [`QueryProbe::run`] on its own cadence and maps the
//! [`ProbeOutcome`] to readiness and the unresponsive condition.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use gw_gamedef::{QueryProtocol, QuerySpec};
use gw_query::QueryError;
use gw_query::a2s::A2sClient;
use gw_query::minecraft::MinecraftClient;

/// What one probe run found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The definition has no query protocol; only process liveness is known.
    NotConfigured,
    /// The server answered the query.
    Responding {
        /// Players online.
        players: u32,
        /// Player slots.
        max_players: u32,
        /// Round trip of the query.
        latency: Duration,
    },
    /// The server did not answer usefully.
    Silent {
        /// Why, without server supplied text.
        reason: SilentReason,
    },
}

/// Why a probe got no usable answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilentReason {
    /// No response in time, or the connection was refused.
    Unreachable,
    /// A response arrived that could not be parsed or was too large.
    Malformed,
}

impl ProbeOutcome {
    /// Whether the server accepts queries, which marks it connectable.
    pub const fn is_ready(&self) -> bool {
        matches!(self, Self::Responding { .. })
    }

    /// Players online for the metrics, when known.
    pub const fn player_count(&self) -> Option<u32> {
        match self {
            Self::Responding { players, .. } => Some(*players),
            _ => None,
        }
    }

    /// Players online and player slots, when the server answered.
    pub const fn player_counts(&self) -> Option<(u32, u32)> {
        match self {
            Self::Responding {
                players,
                max_players,
                ..
            } => Some((*players, *max_players)),
            _ => None,
        }
    }

    /// Whether the probe positively failed to get an answer.
    pub const fn is_silent(&self) -> bool {
        matches!(self, Self::Silent { .. })
    }
}

/// A probe for one server, aimed at the loopback address.
#[derive(Debug, Clone)]
pub struct QueryProbe {
    protocol: QueryProtocol,
    addr: SocketAddr,
    timeout: Duration,
    retries: u32,
}

impl QueryProbe {
    /// A probe for `spec` on `port` (the port the definition's `port_role` resolves to).
    pub fn new(spec: &QuerySpec, port: u16) -> Self {
        Self {
            protocol: spec.protocol,
            addr: (Ipv4Addr::LOCALHOST, port).into(),
            timeout: gw_query::DEFAULT_TIMEOUT,
            retries: gw_query::DEFAULT_RETRIES,
        }
    }

    /// Overrides the per-attempt timeout and the retries (A2S only).
    #[must_use]
    pub const fn with_limits(mut self, timeout: Duration, retries: u32) -> Self {
        self.timeout = timeout;
        self.retries = retries;
        self
    }

    /// Runs the query once.
    pub async fn run(&self) -> ProbeOutcome {
        match self.query().await {
            Ok(outcome) => outcome,
            Err(QueryError::Timeout | QueryError::Io(_)) => ProbeOutcome::Silent {
                reason: SilentReason::Unreachable,
            },
            Err(_) => ProbeOutcome::Silent {
                reason: SilentReason::Malformed,
            },
        }
    }

    async fn query(&self) -> Result<ProbeOutcome, QueryError> {
        match self.protocol {
            QueryProtocol::None => Ok(ProbeOutcome::NotConfigured),
            QueryProtocol::A2s => {
                let client = A2sClient::new(self.addr)?
                    .with_timeout(self.timeout)
                    .with_retries(self.retries);
                let info = client.info().await?;
                Ok(ProbeOutcome::Responding {
                    players: u32::from(info.players),
                    max_players: u32::from(info.max_players),
                    latency: info.latency,
                })
            }
            QueryProtocol::Minecraft => {
                let status = MinecraftClient::new(self.addr)?
                    .with_timeout(self.timeout)
                    .status()
                    .await?;
                Ok(ProbeOutcome::Responding {
                    players: status.players_online,
                    max_players: status.players_max,
                    latency: status.latency,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UdpSocket};

    fn spec(protocol: QueryProtocol) -> QuerySpec {
        QuerySpec {
            protocol,
            port_role: gw_gamedef::PortRole::Query,
        }
    }

    #[tokio::test]
    async fn none_protocol_is_not_configured() {
        let outcome = QueryProbe::new(&spec(QueryProtocol::None), 1).run().await;
        assert_eq!(outcome, ProbeOutcome::NotConfigured);
        assert!(!outcome.is_ready() && !outcome.is_silent());
        assert_eq!(outcome.player_count(), None);
    }

    #[tokio::test]
    async fn a2s_responder_is_ready_with_players() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = socket.local_addr().unwrap().port();
        tokio::spawn(async move {
            let mut buf = [0u8; 128];
            let (_, peer) = socket.recv_from(&mut buf).await.unwrap();
            let mut v = vec![0xFF, 0xFF, 0xFF, 0xFF, 0x49, 17];
            for s in ["n", "m", "f", "g"] {
                v.extend_from_slice(s.as_bytes());
                v.push(0);
            }
            v.extend_from_slice(&[0, 0, 4, 10, 0, b'd', b'l', 0, 0, b'v', 0]);
            socket.send_to(&v, peer).await.unwrap();
        });
        let outcome = QueryProbe::new(&spec(QueryProtocol::A2s), port).run().await;
        assert!(outcome.is_ready());
        assert_eq!(outcome.player_count(), Some(4));
    }

    #[tokio::test]
    async fn minecraft_responder_is_ready() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf).await;
            let json = br#"{"version":{"name":"1","protocol":1},"players":{"max":8,"online":3}}"#;
            let mut body = vec![0, u8::try_from(json.len()).unwrap()];
            body.extend_from_slice(json);
            let mut out = vec![u8::try_from(body.len()).unwrap()];
            out.extend(body);
            stream.write_all(&out).await.unwrap();
        });
        let outcome = QueryProbe::new(&spec(QueryProtocol::Minecraft), port)
            .run()
            .await;
        assert_eq!(outcome.player_count(), Some(3));
    }

    #[tokio::test]
    async fn closed_port_and_garbage_are_silent() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let outcome = QueryProbe::new(&spec(QueryProtocol::Minecraft), port)
            .run()
            .await;
        assert_eq!(
            outcome,
            ProbeOutcome::Silent {
                reason: SilentReason::Unreachable
            }
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.write_all(&[0xFF; 8]).await;
        });
        let outcome = QueryProbe::new(&spec(QueryProtocol::Minecraft), port)
            .run()
            .await;
        assert!(outcome.is_silent());
        assert_eq!(outcome.player_count(), None);
    }

    #[test]
    fn parsers_survive_garbage() {
        let mut seed: u32 = 12345;
        for len in 0..200 {
            let data: Vec<u8> = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 24) as u8
                })
                .collect();
            gw_query::fuzz::a2s_parse(&data);
            gw_query::fuzz::slp_parse(&data);
        }
    }
}
