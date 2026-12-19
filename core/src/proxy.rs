//! A proxy for the Telegram connection, kept in a local file next to the API
//! keys. Without one, Telegram cannot be reached in countries that block it —
//! and the API keys can only be checked by connecting, so the proxy screen
//! comes before the keys.
//!
//! SOCKS5 goes straight to grammers; HTTP CONNECT goes through a local
//! SOCKS5 bridge (see `proxy_http`); "websocket" needs no server of one's
//! own and goes through Telegram Web's WebSocket endpoints (see `proxy_ws`).
//! MTProxy uses a per-pool bridge (see `proxy_mt`).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::error::UiError;
use crate::vault::{self, Key};

const FILE_NAME: &str = "proxy.json";
/// A Telegram data centre (DC 2), to check that the proxy can reach Telegram.
const PROBE: (&str, u16) = ("149.154.167.51", 443);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyConfig {
    pub enabled: bool,
    /// "socks5", "http" (CONNECT), "websocket" (no host or port), or
    /// "mtproto" (classic or dd).
    pub kind: String,
    /// Server type to restore when leaving WebSocket mode.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub previous_kind: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub username: String,
    /// Never logged: `Debug` hides it.
    #[serde(default)]
    pub password: String,
    /// Kept separate so switching proxy types cannot send it as a password.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub secret: String,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("enabled", &self.enabled)
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &if self.password.is_empty() { "" } else { "***" })
            .finish()
    }
}

impl ProxyConfig {
    /// Checks the fields before anything is saved or tried.
    pub fn validate(&self) -> Result<(), UiError> {
        if !self.enabled || self.is_websocket() {
            return Ok(());
        }
        match self.kind.as_str() {
            "socks5" | "http" => (),
            "mtproto" => { crate::proxy_mt::Secret::parse(&self.secret)?; }
            _ => return Err(UiError::new("PROXY_UNSUPPORTED", "unsupported proxy type")),
        }
        let host = self.host.trim();
        let ipv6 = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
        if ipv6.parse::<std::net::Ipv6Addr>().is_err() && (host.len() > 253
            || host.strip_suffix('.').unwrap_or(host).split('.').any(|s| {
                s.is_empty() || s.len() > 63 || s.starts_with('-') || s.ends_with('-')
                    || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            })) {
            return Err(UiError::new("PROXY_HOST_INVALID", "the proxy address is not valid"));
        }
        if self.port == 0 {
            return Err(UiError::new("PROXY_PORT_INVALID", "the proxy port is not valid"));
        }
        Ok(())
    }

    pub(crate) fn blocked() -> Self {
        Self { enabled: true, ..Default::default() }
    }

    pub fn allows_calls(&self) -> bool {
        !self.enabled
    }

    /// Telegram Web's WebSocket endpoints instead of a proxy server.
    pub fn is_websocket(&self) -> bool {
        self.kind == "websocket"
    }

    /// Whether new connections go through this proxy.
    pub fn active(&self) -> bool {
        self.enabled && self.validate().is_ok()
    }

    /// Configure the URL and framing together; no enabled route may return a direct connection.
    pub(crate) fn configure(
        &self,
        params: &mut grammers_client::sender::ConnectionParams,
        session: std::sync::Arc<impl grammers_session::Session>,
    ) -> Result<(), UiError> {
        if !self.enabled { return Ok(()); }
        self.validate()?;
        let url = match self.kind.as_str() {
            "mtproto" => return crate::proxy_mt::configure(params, self, move |addr| {
                crate::proxy_mt::dc_for(session.as_ref(), addr)
            }),
            "http" => crate::proxy_http::local_url(self, params),
            "websocket" => {
                use grammers_mtproto::transport::{Intermediate, Obfuscated};
                params.transport = Box::new(|| Box::new(Obfuscated::new(Intermediate::new())));
                crate::proxy_ws::local_url()
            }
            _ => self.url(),
        };
        params.proxy_url = Some(url.ok_or_else(|| UiError::new("PROXY_FAILED", "proxy unavailable"))?);
        Ok(())
    }

    /// The SOCKS5 URL of the proxy itself (`None` for other kinds).
    pub fn url(&self) -> Option<String> {
        if !self.enabled || self.validate().is_err() || self.kind != "socks5" {
            return None;
        }
        let host = self.host.trim();
        // An IPv6 address needs brackets inside a URL.
        let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_owned() };
        let auth = if self.username.is_empty() {
            String::new()
        } else {
            format!("{}:{}@", encode(&self.username), encode(&self.password))
        };
        Some(format!("socks5://{auth}{host}:{}", self.port))
    }
}

/// Percent-encodes a URL user-info part.
fn encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn path(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

const CONTEXT: &[u8] = b"Pitergram/proxy/v1";
// A missing file or plain replacement after migration must not mean direct.
const PROTECTED: &str = "proxy.protected";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SealedProxy {
    wrapped: Vec<u8>,
    sealed: Vec<u8>,
}

pub(crate) fn present(dir: &Path) -> io::Result<bool> {
    Ok(path(dir).try_exists()? || dir.join(PROTECTED).try_exists()?)
}

fn protect(dir: &Path, key: &Key, raw: &[u8]) -> io::Result<()> {
    let route = Key::random();
    let envelope = SealedProxy { wrapped: key.wrap(&route, CONTEXT), sealed: vault::seal(&route, raw) };
    vault::write_atomic(&path(dir), &serde_json::to_vec(&envelope)?)?;
    if !dir.join(PROTECTED).try_exists()? {
        vault::write_atomic(&dir.join(PROTECTED), &[])?;
    }
    Ok(())
}

/// Migrate only on main unlock. Preserve even malformed legacy credentials under seal.
fn read(dir: &Path, key: Option<&Key>) -> io::Result<Option<ProxyConfig>> {
    let protected = dir.join(PROTECTED).try_exists()?;
    let raw = match fs::read(path(dir)) {
        Err(e) if !protected && e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let raw = if let Some(key) = key {
        if let Ok(envelope) = serde_json::from_slice::<SealedProxy>(&raw) {
            let route = key.unwrap_key(&envelope.wrapped, CONTEXT).ok_or(io::ErrorKind::InvalidData)?;
            let plain = vault::open(&route, &envelope.sealed).ok_or(io::ErrorKind::InvalidData)?;
            if !protected { vault::write_atomic(&dir.join(PROTECTED), &[])?; }
            plain
        } else if protected {
            return Err(io::ErrorKind::InvalidData.into());
        } else {
            protect(dir, key, &raw)?;
            raw
        }
    } else if protected {
        return Err(io::ErrorKind::PermissionDenied.into());
    } else {
        raw
    };
    Ok(Some(serde_json::from_slice(&raw)?))
}

pub(crate) fn load(dir: &Path, key: Option<&Key>) -> Option<ProxyConfig> {
    read(dir, key).unwrap_or_else(|_| Some(ProxyConfig::blocked()))
}

pub(crate) fn save(dir: &Path, config: &ProxyConfig, key: Option<&Key>) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let raw = serde_json::to_vec_pretty(config)?;
    if let Some(key) = key {
        return protect(dir, key, &raw);
    }
    let marker = dir.join(PROTECTED);
    if marker.try_exists()? { fs::remove_file(marker)?; }
    vault::write_atomic(&path(dir), &raw)
}

/// Connects to Telegram through the proxy and returns how long it took.
/// Needs no API keys: it only proves the route works.
pub async fn check(config: &ProxyConfig) -> Result<Duration, UiError> {
    let mut config = config.clone();
    config.enabled = true;
    config.validate()?;
    let started = Instant::now();
    if config.kind == "mtproto" {
        tokio::time::timeout(PROBE_TIMEOUT, crate::proxy_mt::probe(&config)).await
            .map_err(|_| UiError::new("PROXY_TIMEOUT", "MTProxy timeout"))??;
        return Ok(started.elapsed());
    }
    if config.is_websocket() {
        return match tokio::time::timeout(PROBE_TIMEOUT, crate::proxy_ws::probe()).await {
            Err(_) => Err(UiError::new("PROXY_TIMEOUT", "Telegram's WebSocket did not answer in time")),
            Ok(Err(err)) => Err(UiError::new("PROXY_FAILED", err.to_string())),
            Ok(Ok(())) => Ok(started.elapsed()),
        };
    }
    let host = config.host.trim();
    let proxy = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{}", config.port)
    } else {
        format!("{host}:{}", config.port)
    };
    let proxy = proxy.as_str();
    if config.kind == "http" {
        use crate::proxy_http::ConnectError;
        return match tokio::time::timeout(PROBE_TIMEOUT, crate::proxy_http::connect(&config, PROBE.0, PROBE.1)).await {
            Err(_) => Err(UiError::new("PROXY_TIMEOUT", "the proxy did not answer in time")),
            Ok(Err(ConnectError::Auth)) => {
                Err(UiError::new("PROXY_AUTH", "the proxy rejected the username or password"))
            }
            Ok(Err(ConnectError::Io(err))) if err.kind() == io::ErrorKind::ConnectionRefused => {
                Err(UiError::new("PROXY_UNREACHABLE", "the proxy server is unreachable"))
            }
            Ok(Err(ConnectError::Io(err))) => Err(UiError::new("PROXY_FAILED", err.to_string())),
            Ok(Err(ConnectError::Status(code))) => {
                Err(UiError::new("PROXY_FAILED", format!("the proxy answered HTTP {code}")))
            }
            Ok(Err(ConnectError::Garbled)) => {
                Err(UiError::new("PROXY_FAILED", "this is not an HTTP proxy"))
            }
            Ok(Ok(_)) => Ok(started.elapsed()),
        };
    }
    let attempt = async {
        if config.username.is_empty() {
            tokio_socks::tcp::Socks5Stream::connect(proxy, PROBE).await.map(drop)
        } else {
            tokio_socks::tcp::Socks5Stream::connect_with_password(
                proxy,
                PROBE,
                &config.username,
                &config.password,
            )
            .await
            .map(drop)
        }
    };
    match tokio::time::timeout(PROBE_TIMEOUT, attempt).await {
        Err(_) => Err(UiError::new("PROXY_TIMEOUT", "the proxy did not answer in time")),
        Ok(Err(tokio_socks::Error::PasswordAuthFailure(_)))
        | Ok(Err(tokio_socks::Error::AuthorizationRequired)) => {
            Err(UiError::new("PROXY_AUTH", "the proxy rejected the username or password"))
        }
        Ok(Err(tokio_socks::Error::ProxyServerUnreachable)) => {
            Err(UiError::new("PROXY_UNREACHABLE", "the proxy server is unreachable"))
        }
        Ok(Err(err)) => Err(UiError::new("PROXY_FAILED", err.to_string())),
        Ok(Ok(())) => Ok(started.elapsed()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socks(host: &str, port: u16) -> ProxyConfig {
        ProxyConfig { enabled: true, kind: "socks5".into(), host: host.into(), port, ..Default::default() }
    }

    #[test]
    fn builds_socks5_urls() {
        assert_eq!(socks("127.0.0.1", 1080).url().as_deref(), Some("socks5://127.0.0.1:1080"));
        let mut with_auth = socks("proxy.example", 443);
        with_auth.username = "me".into();
        with_auth.password = "p@ss:w/rd".into();
        assert_eq!(with_auth.url().as_deref(), Some("socks5://me:p%40ss%3Aw%2Frd@proxy.example:443"));
        assert_eq!(socks("::1", 9050).url().as_deref(), Some("socks5://[::1]:9050"));
    }

    #[test]
    fn off_or_invalid_means_no_proxy() {
        let mut off = socks("127.0.0.1", 1080);
        off.enabled = false;
        assert!(off.url().is_none());
        assert!(socks("", 1080).validate().is_err());
        assert!(socks("host", 0).validate().is_err());
        let mut mtproto = socks("host", 443);
        mtproto.kind = "mtproto".into();
        assert!(mtproto.validate().is_err());
        let mut http = socks("host", 8080);
        http.kind = "http".into();
        assert!(http.validate().is_ok());
        // Not a SOCKS5 URL: HTTP goes through the local bridge instead.
        assert!(http.url().is_none());
    }

    #[test]
    fn mtproxy_secrets() {
        let mut c = socks("127.0.0.1", 443);
        c.kind = "mtproto".into();
        for prefix in ["", "dd", "DD"] {
            c.secret = format!("{prefix}{}", "aF".repeat(16));
            assert!(c.validate().is_ok());
            assert!(c.url().is_none());
            assert!(!format!("{c:?}").contains(&c.secret));
        }
        for bad in ["00".repeat(15), "gg".repeat(16), "ee".repeat(17), "dd".repeat(18), "é".repeat(16)] {
            c.secret = bad;
            assert!(c.validate().is_err());
        }
    }

    #[test]
    fn proxy_migrates_once_and_fails_closed() {
        let dir = std::env::temp_dir().join(format!("oxi-migrate-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let key = Key::random();
        let mut config = socks("proxy.example", 1080);
        config.password = "legacy-password".into();
        save(&dir, &config, None).unwrap();
        let file = path(&dir);
        assert_eq!(load(&dir, Some(&key)), Some(config.clone()));
        let sealed = fs::read(&file).unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains("legacy-password"));
        assert_eq!(load(&dir, Some(&Key::random())), Some(ProxyConfig::blocked()));
        assert_eq!(load(&dir, None), Some(ProxyConfig::blocked()));
        assert_eq!(load(&dir, Some(&key)), Some(config));
        let mut envelope: SealedProxy = serde_json::from_slice(&sealed).unwrap();
        let route = key.unwrap_key(&envelope.wrapped, CONTEXT).unwrap();
        envelope.wrapped = key.wrap(&route, b"other");
        fs::write(&file, serde_json::to_vec(&envelope).unwrap()).unwrap();
        assert_eq!(load(&dir, Some(&key)), Some(ProxyConfig::blocked()));
        fs::write(&file, serde_json::to_vec(&ProxyConfig::default()).unwrap()).unwrap();
        assert_eq!(load(&dir, Some(&key)), Some(ProxyConfig::blocked()));
        fs::remove_file(file).unwrap();
        assert_eq!(load(&dir, Some(&key)), Some(ProxyConfig::blocked()));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn proxy_blocks_direct_voice_even_when_invalid() {
        for kind in ["http", "socks5", "websocket", "mtproto", ""] {
            let mut config = ProxyConfig { kind: kind.into(), ..Default::default() };
            assert!(config.allows_calls());
            config.enabled = true;
            assert!(!config.allows_calls());
        }
    }

    #[test]
    fn corrupt_proxy_is_not_a_direct_connection() {
        let dir = std::env::temp_dir().join(format!("oxi-proxy-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        assert!(load(&dir, None).is_none());
        fs::write(path(&dir), b"{").unwrap();
        let config = load(&dir, None).unwrap_or_default();
        fs::remove_dir_all(dir).unwrap();
        assert!(config.enabled && config.validate().is_err());
    }

    #[test]
    fn rejects_ambiguous_proxy_hosts() {
        for host in ["user@host", "host:443", "[localhost]", "a?b", "a#b", "host\0"] {
            assert!(socks(host, 443).validate().is_err());
        }
        assert!(socks("[::1]", 443).validate().is_ok());
    }

    #[test]
    fn debug_hides_the_password() {
        let mut config = socks("host", 1);
        config.password = "secret".into();
        assert!(!format!("{config:?}").contains("secret"));
    }
}
