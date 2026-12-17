//! On-demand socket metadata only. Never reads the proxy configuration or traffic.
use std::{io, net::SocketAddr};

#[cfg(any(windows, test))]
fn windows_peers(table: &[u32], ipv6: bool) -> io::Result<Vec<SocketAddr>> {
    // MIB_TCP{,6}TABLE_OWNER_PID: count followed by DWORD-aligned rows.
    let (&count, rows) = table.split_first().ok_or(io::ErrorKind::InvalidData)?;
    let width = if ipv6 { 14 } else { 6 };
    if count as usize > rows.len() / width {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut peers = Vec::new();
    for row in rows.chunks_exact(width).take(count as usize) {
        if row[width - 1] != std::process::id() || row[if ipv6 { 12 } else { 0 }] != 5 {
            continue; // MIB_TCP_STATE_ESTAB only
        }
        peers.push(if ipv6 {
            let mut ip = [0; 16];
            for (bytes, word) in ip.chunks_exact_mut(4).zip(&row[6..10]) {
                bytes.copy_from_slice(&word.to_ne_bytes());
            }
            let ip = std::net::Ipv6Addr::from(ip);
            // Loopback is not interface-scoped. Wine can supply a spurious zone here.
            std::net::SocketAddrV6::new(
                ip,
                u16::from_be(row[11] as u16),
                0,
                if ip.is_loopback() { 0 } else { u32::from_be(row[10]) },
            )
            .into()
        } else {
            SocketAddr::from((row[3].to_ne_bytes(), u16::from_be(row[4] as u16)))
        });
    }
    Ok(peers)
}

#[cfg(windows)]
fn collect() -> io::Result<Vec<SocketAddr>> {
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            table: *mut u32,
            bytes: *mut u32,
            sort: i32,
            family: u32,
            class: i32,
            reserved: u32,
        ) -> u32;
    }
    let mut peers = Vec::new();
    for family in [2, 23] {
        // AF_INET, AF_INET6
        let mut table = vec![0u32; 1024];
        loop {
            let mut bytes = (table.len() * 4) as u32;
            // SAFETY: buffer contains `bytes` writable bytes; TCP_TABLE_OWNER_PID_CONNECTIONS = 4.
            match unsafe { GetExtendedTcpTable(table.as_mut_ptr(), &mut bytes, 0, family, 4, 0) } {
                0 => {
                    peers.extend(windows_peers(&table, family == 23)?);
                    break;
                }
                122 if bytes as usize > table.len() * 4 => {
                    table.resize((bytes as usize).div_ceil(4), 0)
                }
                code => return Err(io::Error::from_raw_os_error(code as i32)),
            }
        }
    }
    Ok(peers)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn collect() -> io::Result<Vec<SocketAddr>> {
    // Never take ownership of a runtime socket. A peer can disappear during the scan.
    unsafe extern "C" {
        fn getsockopt(fd: i32, level: i32, opt: i32, value: *mut i32, size: *mut u32) -> i32;
        fn getpeername(fd: i32, addr: *mut u8, size: *mut u32) -> i32;
    }
    #[cfg(target_os = "macos")]
    let (level, so_type, inet6) = (0xffff, 0x1008, 30);
    #[cfg(target_os = "linux")]
    let (level, so_type, inet6) = (1, 3, 10);
    let mut peers = Vec::new();
    for entry in std::fs::read_dir("/dev/fd")? {
        let Ok(fd) = entry?.file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        let mut kind = 0;
        let mut len = 4;
        // SAFETY: SO_TYPE writes at most one int; only SOCK_STREAM has type 1.
        if unsafe { getsockopt(fd, level, so_type, &mut kind, &mut len) } != 0 || kind != 1 {
            continue;
        }
        let mut addr = [0u8; 128];
        len = addr.len() as u32;
        // SAFETY: getpeername receives the full writable sockaddr_storage size.
        if unsafe { getpeername(fd, addr.as_mut_ptr(), &mut len) } != 0 {
            continue;
        }
        #[cfg(target_os = "macos")]
        let family = addr[1] as u16; // Darwin prepends sa_len
        #[cfg(target_os = "linux")]
        let family = u16::from_ne_bytes([addr[0], addr[1]]);
        let port = u16::from_be_bytes([addr[2], addr[3]]);
        if family == 2 && len == 16 {
            peers.push(SocketAddr::from((
                [addr[4], addr[5], addr[6], addr[7]],
                port,
            )));
        } else if family == inet6 && len == 28 {
            let ip: [u8; 16] = addr[8..24].try_into().unwrap();
            let scope = u32::from_ne_bytes(addr[24..28].try_into().unwrap());
            peers.push(std::net::SocketAddrV6::new(ip.into(), port, 0, scope).into());
        }
    }
    Ok(peers)
}

pub fn snapshot() -> io::Result<Vec<SocketAddr>> {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    {
        let mut peers = collect()?;
        peers.sort_unstable();
        peers.dedup();
        Ok(peers)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn sees_live_streams_not_connected_datagrams_or_listeners() {
        use std::net::{TcpListener, TcpStream, UdpSocket};
        for host in ["127.0.0.1", "::1"] {
            let listener = TcpListener::bind((host, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let udp = UdpSocket::bind((host, 0)).unwrap();
            udp.connect(addr).unwrap();
            assert!(!snapshot().unwrap().contains(&addr));
            let _one = TcpStream::connect(addr).unwrap();
            let _two = TcpStream::connect(addr).unwrap();
            assert_eq!(
                snapshot().unwrap().iter().filter(|&&p| p == addr).count(),
                1
            );
        }
    }

    #[test]
    fn only_established_peers_of_this_process() {
        let pid = std::process::id();
        let mut rows = vec![
            3,
            5,
            0,
            0,
            0x010200c0,
            0xbb01,
            pid,
            5,
            0,
            0,
            1,
            0xbb01,
            pid + 1,
            2,
            0,
            0,
            0,
            0,
            pid,
        ];
        assert_eq!(
            windows_peers(&rows, false).unwrap(),
            ["192.0.2.1:443".parse().unwrap()]
        );
        rows.pop();
        assert!(windows_peers(&rows, false).is_err());
        let v6 = [
            1, 0, 0, 0, 0, 0, 0, 0xb80d0120, 0, 0, 0x01000000, 0, 0x5000, 5, pid,
        ];
        assert_eq!(
            windows_peers(&v6, true).unwrap(),
            ["[2001:db8::1]:80".parse().unwrap()]
        );
    }
}
