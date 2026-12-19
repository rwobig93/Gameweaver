//! Windows socket tables for readiness port checks: listening TCP ports and bound UDP ports,
//! IPv4 and IPv6.
//!
//! This is an FFI module. Each `unsafe` block makes one IP Helper call into a buffer this
//! module owns, or reads rows from that buffer within the length the call reported.
#![allow(unsafe_code)]

use std::io;
use std::mem::size_of;

use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    GetExtendedTcpTable, GetExtendedUdpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID, MIB_UDPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER, UDP_TABLE_OWNER_PID,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

/// Largest table buffer accepted, so a hostile or huge table cannot exhaust memory.
const MAX_TABLE_BYTES: u32 = 16 * 1024 * 1024;

/// Local ports with a listening TCP socket.
pub fn tcp_listening_ports() -> io::Result<Vec<u16>> {
    let mut ports = rows::<MIB_TCPROW_OWNER_PID>(Table::Tcp, AF_INET)?
        .iter()
        .map(|row| port(row.dwLocalPort))
        .collect::<Vec<_>>();
    ports.extend(
        rows::<MIB_TCP6ROW_OWNER_PID>(Table::Tcp, AF_INET6)?
            .iter()
            .map(|row| port(row.dwLocalPort)),
    );
    Ok(ports)
}

/// Local ports with a bound UDP socket.
pub fn udp_bound_ports() -> io::Result<Vec<u16>> {
    let mut ports = rows::<MIB_UDPROW_OWNER_PID>(Table::Udp, AF_INET)?
        .iter()
        .map(|row| port(row.dwLocalPort))
        .collect::<Vec<_>>();
    ports.extend(
        rows::<MIB_UDP6ROW_OWNER_PID>(Table::Udp, AF_INET6)?
            .iter()
            .map(|row| port(row.dwLocalPort)),
    );
    Ok(ports)
}

/// The port in the low 16 bits, network byte order.
const fn port(raw: u32) -> u16 {
    let raw = raw.to_le_bytes();
    u16::from_be_bytes([raw[0], raw[1]])
}

#[derive(Clone, Copy)]
enum Table {
    Tcp,
    Udp,
}

/// Reads a whole `MIB_*TABLE_OWNER_PID` table: a `u32` row count followed by rows of `R`.
fn rows<R: Copy>(table: Table, family: u16) -> io::Result<Vec<R>> {
    let mut size = 0_u32;
    for _ in 0..4 {
        // u64 words keep the buffer aligned for every row type.
        let words = (size as usize).div_ceil(size_of::<u64>()).max(1);
        let mut buffer = vec![0_u64; words];
        let mut len = u32::try_from(words * size_of::<u64>()).map_err(io::Error::other)?;
        let code = call(table, family, buffer.as_mut_ptr().cast(), &raw mut len);
        if code == ERROR_INSUFFICIENT_BUFFER {
            if len > MAX_TABLE_BYTES {
                return Err(io::Error::other("socket table too large"));
            }
            size = len;
            continue;
        }
        if code != NO_ERROR {
            return Err(io::Error::from_raw_os_error(code.cast_signed()));
        }
        let bytes = words * size_of::<u64>();
        // SAFETY: the call filled the buffer with a table starting with a u32 row count.
        let count = unsafe { buffer.as_ptr().cast::<u32>().read() } as usize;
        // Rows start after the count, at the row type's alignment.
        let offset = size_of::<u32>().next_multiple_of(align_of::<R>());
        if offset + count.saturating_mul(size_of::<R>()) > bytes {
            return Err(io::Error::other("socket table shorter than its row count"));
        }
        let first = buffer
            .as_ptr()
            .cast::<u8>()
            .wrapping_add(offset)
            .cast::<R>();
        // SAFETY: `count` rows of `R` fit in the buffer after `offset` (checked above), the
        // buffer is aligned for `R` and lives until the copy ends.
        let rows = unsafe { std::slice::from_raw_parts(first, count) };
        return Ok(rows.to_vec());
    }
    Err(io::Error::other("socket table kept growing"))
}

fn call(table: Table, family: u16, buffer: *mut core::ffi::c_void, len: *mut u32) -> u32 {
    match table {
        // SAFETY: `buffer` is writable for `*len` bytes and `len` is a live out-parameter;
        // the call writes at most `*len` bytes and reports the size it needs otherwise.
        Table::Tcp => unsafe {
            GetExtendedTcpTable(
                buffer,
                len,
                0,
                u32::from(family),
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        },
        // SAFETY: as above.
        Table::Udp => unsafe {
            GetExtendedUdpTable(buffer, len, 0, u32::from(family), UDP_TABLE_OWNER_PID, 0)
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_bound_socket_shows_in_the_tables() {
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tcp_port = tcp.local_addr().unwrap().port();
        assert!(tcp_listening_ports().unwrap().contains(&tcp_port));
        let udp = std::net::UdpSocket::bind("[::1]:0").unwrap();
        let udp_port = udp.local_addr().unwrap().port();
        assert!(udp_bound_ports().unwrap().contains(&udp_port));
        assert_eq!(port(0x0000_901F), 8080);
    }
}
