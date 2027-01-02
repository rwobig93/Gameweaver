//! Port checks on this host: the pre-start conflict check and the status report of the ports a
//! server would use.
//!
//! Both read the host socket tables through [`PortProbe`]. The pre-start check also tries to
//! bind each port on the wildcard addresses, which catches what the tables do not show (a
//! socket bound but not listening, ports a platform reserves).

use std::fmt;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket};

use gw_gamedef::{Definition, PortProtocol, PortRole};
use gw_protocol::launch::{PortState, PortTransport};

use super::launch::LaunchValues;
use super::readiness::PortProbe;

/// A port a server needs, with the transports the definition declares for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortNeed {
    /// Role of the port.
    pub role: PortRole,
    /// Port number.
    pub port: u16,
    /// Declared transport; `Both` means TCP and UDP on the number.
    pub protocol: PortProtocol,
}

impl PortNeed {
    /// The single transports the need covers.
    pub fn transports(self) -> &'static [PortTransport] {
        match self.protocol {
            PortProtocol::Tcp => &[PortTransport::Tcp],
            PortProtocol::Udp => &[PortTransport::Udp],
            PortProtocol::Both => &[PortTransport::Tcp, PortTransport::Udp],
        }
    }
}

/// The ports `definition` declares that `values` holds a number for. Roles the definition does
/// not declare are not checked: the game never binds them.
pub fn needs(definition: &Definition, values: &LaunchValues) -> Vec<PortNeed> {
    definition
        .ports
        .ports
        .iter()
        .filter_map(|requirement| {
            values.ports.get(&requirement.role).map(|port| PortNeed {
                role: requirement.role,
                port: *port,
                protocol: requirement.protocol,
            })
        })
        .collect()
}

/// The wire name of a role.
pub const fn role_name(role: PortRole) -> &'static str {
    match role {
        PortRole::Game => "game",
        PortRole::Peer => "peer",
        PortRole::Query => "query",
        PortRole::Rcon => "rcon",
    }
}

const fn transport_name(transport: PortTransport) -> &'static str {
    match transport {
        PortTransport::Tcp => "tcp",
        PortTransport::Udp => "udp",
    }
}

const fn protocol_of(transport: PortTransport) -> PortProtocol {
    match transport {
        PortTransport::Tcp => PortProtocol::Tcp,
        PortTransport::Udp => PortProtocol::Udp,
    }
}

/// A needed port that something else holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortInUse {
    /// Role of the port.
    pub role: PortRole,
    /// Port number.
    pub port: u16,
    /// Transport that is taken.
    pub transport: PortTransport,
}

impl fmt::Display for PortInUse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "port_in_use: the {} port {}/{} is in use on this host or cannot be bound",
            role_name(self.role),
            self.port,
            transport_name(self.transport)
        )
    }
}

impl std::error::Error for PortInUse {}

/// Fails with the first needed port that is in use. `bind` also tries to bind it.
pub fn check(probe: &dyn PortProbe, needs: &[PortNeed], bind: bool) -> Result<(), PortInUse> {
    for need in needs {
        for transport in need.transports() {
            let taken = probe.listening(need.port, protocol_of(*transport))
                || (bind && !can_bind(need.port, *transport));
            if taken {
                return Err(PortInUse {
                    role: need.role,
                    port: need.port,
                    transport: *transport,
                });
            }
        }
    }
    Ok(())
}

/// Whether each needed port is in use, one entry per role and transport.
pub fn status(probe: &dyn PortProbe, needs: &[PortNeed]) -> Vec<PortState> {
    needs
        .iter()
        .flat_map(|need| {
            need.transports().iter().map(|transport| PortState {
                role: role_name(need.role).to_owned(),
                port: need.port,
                transport: *transport,
                listening: probe.listening(need.port, protocol_of(*transport)),
            })
        })
        .collect()
}

/// Whether `port` can be bound on the IPv4 and IPv6 wildcard addresses. Only "address in use"
/// and "permission denied" count as a conflict; a host without IPv6 does not.
fn can_bind(port: u16, transport: PortTransport) -> bool {
    let addresses = [
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)),
        SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)),
    ];
    addresses.into_iter().all(|address| {
        let bound = match transport {
            PortTransport::Tcp => TcpListener::bind(address).map(drop),
            PortTransport::Udp => UdpSocket::bind(address).map(drop),
        };
        match bound {
            Ok(()) => true,
            Err(error) => !matches!(
                error.kind(),
                ErrorKind::AddrInUse | ErrorKind::PermissionDenied
            ),
        }
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::runtime::readiness::SocketTable;

    fn need(port: u16, protocol: PortProtocol) -> PortNeed {
        PortNeed {
            role: PortRole::Game,
            port,
            protocol,
        }
    }

    #[test]
    fn a_tcp_listener_is_found_by_the_table_and_by_binding() {
        let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let needs = [need(port, PortProtocol::Tcp)];
        let found = check(&SocketTable, &needs, false).unwrap_err();
        assert_eq!(found.port, port);
        assert_eq!(found.transport, PortTransport::Tcp);
        assert!(found.to_string().starts_with("port_in_use"));
        assert!(check(&SocketTable, &needs, true).is_err());
        drop(listener);
        assert!(check(&SocketTable, &needs, true).is_ok());
    }

    /// A UDP socket whose number is free for TCP. The system picks UDP numbers without looking at
    /// TCP, where connections that other programs closed a moment ago still hold many of them.
    fn udp_socket_with_free_tcp() -> (UdpSocket, u16) {
        (0..200)
            .find_map(|_| {
                let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
                let port = socket.local_addr().unwrap().port();
                can_bind(port, PortTransport::Tcp).then_some((socket, port))
            })
            .expect("a number that is free for TCP")
    }

    #[test]
    fn a_udp_socket_is_found_for_a_spec_with_both_transports() {
        let (_socket, port) = udp_socket_with_free_tcp();
        let needs = [need(port, PortProtocol::Both)];
        let found = check(&SocketTable, &needs, true).unwrap_err();
        assert_eq!(found.transport, PortTransport::Udp);
        let report = status(&SocketTable, &needs);
        assert_eq!(report.len(), 2);
        assert!(!report[0].listening, "tcp is free");
        assert!(report[1].listening, "udp is bound");
        assert_eq!(report[1].role, "game");
    }

    #[test]
    fn a_free_port_passes() {
        let (socket, free) = udp_socket_with_free_tcp();
        drop(socket);
        assert!(check(&SocketTable, &[need(free, PortProtocol::Both)], true).is_ok());
    }
}
