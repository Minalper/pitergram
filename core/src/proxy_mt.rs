//! MTProxy: classic intermediate or dd padded intermediate.
use crate::error::UiError;

#[derive(Clone, Copy)]
pub(crate) struct Secret {
    key: [u8; 16],
    padded: bool,
}

impl Secret {
    pub(crate) fn parse(text: &str) -> Result<Self, UiError> {
        let invalid = || UiError::new("PROXY_SECRET_INVALID", "invalid MTProxy secret");
        if !text.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let hex = match text.len() {
            32 => text,
            34 if text[..2].eq_ignore_ascii_case("dd") => &text[2..],
            _ => return Err(invalid()),
        };
        let mut key = [0; 16];
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(|_| invalid())?;
        }
        Ok(Self {
            key,
            padded: text.len() == 34,
        })
    }
}

use crate::proxy::ProxyConfig;
use grammers_client::sender::{ConnectionParams, ServerAddr, connect};
use grammers_crypto::ObfuscatedCipher;
use grammers_mtproto::{
    DequeBuffer,
    transport::{Error, Transport, UnpackedOffset},
};
use ring::{
    digest::{Context, SHA256},
    rand::{SecureRandom, SystemRandom},
};
use std::{
    io,
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

// grammers' transport factory has no DC argument. Its SOCKS CONNECT does
// carry the exact session endpoint, so resolve that before sending the header.
pub(crate) fn configure(
    params: &mut ConnectionParams,
    config: &ProxyConfig,
    lookup: impl Fn(SocketAddrV4) -> Option<i16> + Send + Sync + 'static,
) -> Result<(), UiError> {
    config.validate()?;
    let secret = Secret::parse(&config.secret)?;
    let host = config
        .host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_owned();
    let port = config.port;
    // grammers resolves even numeric SOCKS IPv4 hosts via DNS and panics without DNS adapters.
    let socket = std::net::TcpListener::bind((std::net::Ipv6Addr::LOCALHOST, 0))?;
    socket.set_nonblocking(true)?;
    let listener = TcpListener::from_std(socket)?;
    let mut random = [0; 16];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| UiError::internal("randomness unavailable"))?;
    let token = format!("{:032x}", u128::from_le_bytes(random));
    params.proxy_url = Some(format!("socks5://mt:{token}@{}", listener.local_addr()?));
    params.use_ipv6 = false;
    let route = Arc::new((host, token, lookup));
    let mut bridge = JoinSet::new();
    bridge.spawn(async move {
        let mut clients = JoinSet::new();
        while let Ok((mut client, _)) = listener.accept().await {
            while clients.try_join_next().is_some() {}
            let route = route.clone();
            clients.spawn(async move {
                let (host, token, lookup) = route.as_ref();
                let setup = async {
                    let addr = socks(&mut client, token).await?;
                    let dc = lookup(addr)
                        .filter(|n| *n > 0)
                        .ok_or(io::ErrorKind::InvalidInput)?;
                    let mut remote = TcpStream::connect((host.as_str(), port)).await?;
                    let (header, tx, rx) = handshake(secret, dc)?;
                    remote.write_all(&header).await?;
                    client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
                    Ok::<_, io::Error>((remote, tx, rx))
                };
                let (mut remote, tx, rx) =
                    tokio::time::timeout(Duration::from_secs(10), setup).await??;
                let (cr, cw) = client.split();
                let (rr, rw) = remote.split();
                tokio::select! { result=pump(cr,rw,tx)=>result, result=pump(rr,cw,rx)=>result }
            });
        }
    });
    params.transport = Box::new(move || {
        // Dropping the pool drops the JoinSet, including the listener and relays.
        let _keep_alive = &bridge;
        Box::new(Intermediate(secret.padded))
    });
    Ok(())
}

async fn socks(client: &mut TcpStream, token: &str) -> io::Result<SocketAddrV4> {
    let mut hello = [0; 2];
    client.read_exact(&mut hello).await?;
    let mut methods = [0; 255];
    let methods = &mut methods[..hello[1] as usize];
    client.read_exact(methods).await?;
    if hello[0] != 5 || !methods.contains(&2) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    client.write_all(&[5, 2]).await?;
    let mut auth = [0; 37];
    client.read_exact(&mut auth).await?;
    if auth[..5] != [1, 2, b'm', b't', 32] || &auth[5..] != token.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    client.write_all(&[1, 0]).await?;
    let mut req = [0; 10];
    client.read_exact(&mut req).await?;
    if req[..4] != [5, 1, 0, 1] {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(SocketAddrV4::new(
        Ipv4Addr::new(req[4], req[5], req[6], req[7]),
        u16::from_be_bytes([req[8], req[9]]),
    ))
}

fn handshake(
    secret: Secret,
    dc: i16,
) -> io::Result<([u8; 64], ObfuscatedCipher, ObfuscatedCipher)> {
    let mut head = [0; 64];
    let forbidden = [
        *b"HEAD",
        *b"POST",
        *b"GET ",
        *b"OPTI",
        [0x16, 3, 1, 2],
        [0xdd; 4],
        [0xee; 4],
    ];
    while head[0] == 0xef || head[4..8] == [0; 4] || forbidden.iter().any(|x| head[..4] == *x) {
        SystemRandom::new()
            .fill(&mut head)
            .map_err(|_| io::Error::other("randomness unavailable"))?;
    }
    // Use each cipher's forward stream; the two independently hashed keys
    // cannot both fit in the overlapping ranges of a single grammers seed.
    let cipher = |mut seed: [u8; 64]| {
        let mut hash = Context::new(&SHA256);
        hash.update(&seed[8..40]);
        hash.update(&secret.key);
        seed[8..40].copy_from_slice(hash.finish().as_ref());
        ObfuscatedCipher::new(&seed)
    };
    let mut tx = cipher(head);
    let mut reversed = head;
    reversed.reverse();
    let rx = cipher(reversed);
    let mut encrypted = head;
    encrypted[56..60].fill(if secret.padded { 0xdd } else { 0xee });
    encrypted[60..62].copy_from_slice(&dc.to_le_bytes());
    tx.encrypt(&mut encrypted);
    head[56..].copy_from_slice(&encrypted[56..]);
    Ok((head, tx, rx))
}

async fn pump(
    mut reader: impl AsyncRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    mut cipher: ObfuscatedCipher,
) -> io::Result<()> {
    let mut buf = [0; 8192];
    loop {
        let n = reader.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        cipher.encrypt(&mut buf[..n]);
        writer.write_all(&buf[..n]).await?;
    }
}

// The bridge already sent the transport tag. Check the complete frame
// (including its length word) before handing even a partial read to grammers.
struct Intermediate(bool);
impl Transport for Intermediate {
    fn pack(&mut self, buf: &mut DequeBuffer<u8>) {
        if self.0 {
            let mut pad = [0; 16];
            SystemRandom::new()
                .fill(&mut pad)
                .expect("OS randomness unavailable");
            buf.extend_back(&pad[..(pad[15] & 15) as usize]);
        }
        buf.extend_front(&(buf.len() as u32).to_le_bytes());
    }
    fn unpack(&mut self, buf: &mut [u8]) -> Result<UnpackedOffset, Error> {
        if buf.len() < 4 {
            return Err(Error::MissingBytes);
        }
        let len = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        let bad = Error::BadLen { got: len as i32 };
        if !(4..=0x100000).contains(&len) {
            return Err(bad);
        }
        if buf.len() < 4 + len {
            return Err(Error::MissingBytes);
        }
        let payload = &buf[4..4 + len];
        if len == 4 || (self.0 && len < 20) {
            return Err(Error::BadStatus {
                status: i32::from_le_bytes(payload[..4].try_into().unwrap()).unsigned_abs(),
            });
        }
        if len < 20 {
            return Err(bad);
        }
        let body = if payload[..8] == [0; 8] {
            20usize
                .checked_add(u32::from_le_bytes(payload[16..20].try_into().unwrap()) as usize)
                .ok_or(bad.clone())?
        } else if len >= 24 {
            len - (len - 24) % 16
        } else {
            return Err(bad);
        };
        if body > len || len - body > if self.0 { 15 } else { 0 } {
            return Err(bad);
        }
        Ok(UnpackedOffset {
            data_range: 4..4 + body,
            next_offset: 4 + len,
        })
    }
}

pub(crate) async fn probe(config: &ProxyConfig) -> Result<(), UiError> {
    let mut params = ConnectionParams::default();
    let address: SocketAddrV4 = "149.154.167.51:443".parse().unwrap();
    configure(&mut params, config, move |target| {
        (target == address).then_some(2)
    })?;
    let addr = ServerAddr::Proxied {
        address: address.into(),
        proxy: params.proxy_url.take().unwrap(),
    };
    connect((params.transport)(), addr)
        .await
        .map(drop)
        .map_err(|_| UiError::new("PROXY_FAILED", "MTProxy handshake failed"))
}

// Production non-media DCs supported by SqliteSession. Never guess from a subnet.
pub(crate) fn dc_for(session: &impl grammers_session::Session, addr: SocketAddrV4) -> Option<i16> {
    let mut found = None;
    for id in 1..=5 {
        if session
            .dc_option(id)
            .ok()?
            .is_some_and(|dc| dc.ipv4 == addr)
        {
            if found.is_some() {
                return None;
            }
            found = Some(id as i16);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::{self, ProxyConfig};
    use tokio::{io::AsyncReadExt, net::TcpListener};

    #[tokio::test]
    async fn exact_current_dc_only() {
        use grammers_session::{Session, storages::MemorySession};
        let session = MemorySession::default();
        let mut fourth = session.dc_option(4).unwrap().unwrap();
        let old = fourth.ipv4;
        fourth.ipv4 = "192.0.2.1:8844".parse().unwrap();
        session.set_dc_option(&fourth).await.unwrap();
        assert_eq!(dc_for(&session, fourth.ipv4), Some(4));
        assert_eq!(dc_for(&session, old), None);
        fourth.id = 3;
        session.set_dc_option(&fourth).await.unwrap();
        assert_eq!(dc_for(&session, fourth.ipv4), None);
    }

    #[test]
    fn bounded_fragmented_padded_frames() {
        let mut frame = [0u8; 64];
        frame[..4].copy_from_slice(&55u32.to_le_bytes());
        frame[4] = 1;
        for n in 0..59 {
            assert_eq!(
                Intermediate(true).unpack(&mut frame[..n]),
                Err(Error::MissingBytes)
            );
        }
        let got = Intermediate(true).unpack(&mut frame).unwrap();
        assert_eq!(got.data_range, 4..44);
        assert_eq!(got.next_offset, 59);
        assert!(Intermediate(false).unpack(&mut frame).is_err());
        frame[4] = 0;
        frame[20..24].copy_from_slice(&20u32.to_le_bytes());
        assert_eq!(Intermediate(true).unpack(&mut frame).unwrap(), got);
        frame[20..24].copy_from_slice(&19u32.to_le_bytes());
        assert!(Intermediate(true).unpack(&mut frame).is_err());
        frame[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            Intermediate(true).unpack(&mut frame),
            Err(Error::BadLen { .. })
        ));
    }

    #[tokio::test]
    async fn check_sends_obfuscated_req_pq_and_rejects_eof() {
        for prefix in ["", "dd"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = ProxyConfig {
                enabled: true,
                kind: "mtproto".into(),
                host: "127.0.0.1".into(),
                port: listener.local_addr().unwrap().port(),
                secret: format!("{prefix}{}", "ab".repeat(16)),
                ..Default::default()
            };
            let server = async {
                let (mut peer, _) = listener.accept().await.unwrap();
                let mut wire = [0; 108];
                peer.read_exact(&mut wire).await.unwrap();
                let mut seed = [0; 64];
                let bytes = [&wire[8..40], &[0xab; 16]].concat();
                seed[8..40]
                    .copy_from_slice(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
                seed[40..56].copy_from_slice(&wire[40..56]);
                grammers_crypto::ObfuscatedCipher::new(&seed).encrypt(&mut wire);
                assert_eq!(
                    wire[56..60],
                    [if prefix.is_empty() { 0xee } else { 0xdd }; 4]
                );
                assert_eq!(wire[60..62], [2, 0]);
                assert!((40..=55).contains(&u32::from_le_bytes(wire[64..68].try_into().unwrap())));
                assert_eq!(wire[68..76], [0; 8]);
                assert_eq!(wire[88..92], 0xbe7e8ef1u32.to_le_bytes());
            };
            let (result, ()) = tokio::join!(proxy::check(&config), server);
            assert_eq!(result.unwrap_err().code, "PROXY_FAILED");
        }
    }
}
