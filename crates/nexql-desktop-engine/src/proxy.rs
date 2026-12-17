//! Reaching a server through a SOCKS5 or HTTP CONNECT proxy.
//!
//! Like an SSH tunnel, the proxy is hidden behind a loopback listener: the
//! session, `psql` and `pg_dump` dial the listener while the real host name
//! stays in the connection settings, so TLS still verifies the real server.
//! The proxy looks the host name up, never this machine.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use zeroize::Zeroizing;

use crate::error::EngineError;
use crate::ssh::TunnelHandle;

/// Covers reaching the proxy and the whole handshake with it.
const DIAL_TIMEOUT: Duration = Duration::from_secs(20);
/// A longer answer to CONNECT than this is not a proxy talking.
const MAX_HTTP_HEAD: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Socks5,
    /// `CONNECT` over plain HTTP.
    Http,
}

impl ProxyKind {
    /// Reads the `kind` of `[profiles.<name>.desktop.proxy]`.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "socks5" => Some(Self::Socks5),
            "http" => Some(Self::Http),
            _ => None,
        }
    }
}

/// Only held in memory: `Debug` prints a placeholder and the bytes are wiped
/// when the value is dropped.
#[derive(Clone)]
pub struct ProxyPassword(Zeroizing<String>);

impl ProxyPassword {
    pub fn new(password: String) -> Self {
        Self(Zeroizing::new(password))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ProxyPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ProxyPassword(<redacted>)")
    }
}

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub user: Option<String>,
    pub password: Option<ProxyPassword>,
}

fn fail(why: impl Into<String>) -> EngineError {
    EngineError::Proxy(why.into())
}

fn closed(e: std::io::Error) -> EngineError {
    fail(format!("the proxy closed the connection: {e}"))
}

/// Host names go into the proxy's request as they are, so nothing that could
/// end a line or a header may pass.
fn check_host(host: &str) -> Result<(), EngineError> {
    if host.starts_with('/') {
        return Err(fail("a proxy cannot reach a Unix socket"));
    }
    if host.is_empty() || host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(fail("the host name is empty or has spaces in it"));
    }
    Ok(())
}

impl ProxyConfig {
    /// A connection to `host:port`, made by the proxy.
    pub async fn dial(&self, host: &str, port: u16) -> Result<TcpStream, EngineError> {
        check_host(host)?;
        let at = format!("{}:{}", self.host, self.port);
        tokio::time::timeout(DIAL_TIMEOUT, async {
            let mut stream = TcpStream::connect((self.host.as_str(), self.port))
                .await
                .map_err(|e| fail(format!("cannot reach the proxy {at}: {e}")))?;
            let _ = stream.set_nodelay(true);
            match self.kind {
                ProxyKind::Socks5 => self.socks5(&mut stream, host, port).await?,
                ProxyKind::Http => self.http_connect(&mut stream, host, port).await?,
            }
            Ok::<_, EngineError>(stream)
        })
        .await
        .map_err(|_| fail(format!("the proxy {at} did not answer in time")))?
    }

    /// RFC 1928, with the user name and password login of RFC 1929.
    async fn socks5<S>(&self, stream: &mut S, host: &str, port: u16) -> Result<(), EngineError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let greeting: &[u8] = if self.user.is_some() {
            &[5, 2, 0, 2]
        } else {
            &[5, 1, 0]
        };
        stream.write_all(greeting).await.map_err(closed)?;
        let mut choice = [0u8; 2];
        stream.read_exact(&mut choice).await.map_err(closed)?;
        if choice[0] != 5 {
            return Err(fail("this is not a SOCKS5 proxy"));
        }
        match (choice[1], &self.user) {
            (0, _) => {}
            (2, Some(user)) => {
                let password = self.password.as_ref().map_or("", ProxyPassword::expose);
                let (Ok(user_len), Ok(password_len)) =
                    (u8::try_from(user.len()), u8::try_from(password.len()))
                else {
                    return Err(fail("the proxy user name or password is too long"));
                };
                let mut login = Zeroizing::new(Vec::with_capacity(3 + user.len() + password.len()));
                login.extend([1, user_len]);
                login.extend(user.as_bytes());
                login.push(password_len);
                login.extend(password.as_bytes());
                stream.write_all(&login).await.map_err(closed)?;
                let mut verdict = [0u8; 2];
                stream.read_exact(&mut verdict).await.map_err(closed)?;
                if verdict[1] != 0 {
                    return Err(fail("the proxy rejected the user name or password"));
                }
            }
            _ if self.user.is_none() => {
                return Err(fail("the proxy needs a user name and password"));
            }
            _ => return Err(fail("the proxy accepts no login this app supports")),
        }

        let mut request: Vec<u8> = vec![5, 1, 0];
        match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => {
                request.push(1);
                request.extend(ip.octets());
            }
            Ok(IpAddr::V6(ip)) => {
                request.push(4);
                request.extend(ip.octets());
            }
            Err(_) => {
                let len = u8::try_from(host.len())
                    .map_err(|_| fail("the host name is too long for a SOCKS5 proxy"))?;
                request.extend([3, len]);
                request.extend(host.as_bytes());
            }
        }
        request.extend(port.to_be_bytes());
        stream.write_all(&request).await.map_err(closed)?;

        let mut head = [0u8; 4];
        stream.read_exact(&mut head).await.map_err(closed)?;
        if head[0] != 5 {
            return Err(fail("this is not a SOCKS5 proxy"));
        }
        if head[1] != 0 {
            let why = match head[1] {
                2 => "its rules do not allow this connection",
                3 => "the network is unreachable",
                4 => "the host is unreachable, or its name is unknown there",
                5 => "the connection was refused",
                6 => "the connection timed out",
                7 | 8 => "it does not support this kind of connection",
                _ => "general failure",
            };
            return Err(fail(format!("the proxy cannot reach {host}:{port}: {why}")));
        }
        // The address the proxy connected from is of no use, but it has to be
        // taken off the stream.
        let address = match head[3] {
            1 => 4,
            4 => 16,
            3 => usize::from(stream.read_u8().await.map_err(closed)?),
            _ => return Err(fail("the proxy sent an answer that makes no sense")),
        };
        let mut bound = [0u8; 255 + 2];
        stream
            .read_exact(&mut bound[..address + 2])
            .await
            .map_err(closed)?;
        Ok(())
    }

    async fn http_connect<S>(
        &self,
        stream: &mut S,
        host: &str,
        port: u16,
    ) -> Result<(), EngineError>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let target = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        let mut request = Zeroizing::new(format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n"
        ));
        if let Some(user) = &self.user {
            if user.contains(':') {
                return Err(fail("an HTTP proxy user name cannot contain a colon"));
            }
            let password = self.password.as_ref().map_or("", ProxyPassword::expose);
            let login = Zeroizing::new(format!("{user}:{password}"));
            let encoded = Zeroizing::new(data_encoding::BASE64.encode(login.as_bytes()));
            request.push_str("Proxy-Authorization: Basic ");
            request.push_str(&encoded);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(closed)?;

        // Byte by byte: what follows the blank line already belongs to the
        // server behind the proxy.
        let mut head = Vec::with_capacity(256);
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= MAX_HTTP_HEAD {
                return Err(fail("the proxy sent an answer that is too long"));
            }
            head.push(stream.read_u8().await.map_err(closed)?);
        }
        let head = String::from_utf8_lossy(&head);
        let status = head.lines().next().unwrap_or_default();
        let mut parts = status.split_whitespace();
        let is_http = parts.next().is_some_and(|v| v.starts_with("HTTP/1."));
        let code = parts.next().and_then(|c| c.parse::<u16>().ok());
        match code {
            Some(200..=299) if is_http => Ok(()),
            Some(407) if is_http && self.user.is_some() => {
                Err(fail("the proxy rejected the user name or password"))
            }
            Some(407) if is_http => Err(fail("the proxy needs a user name and password")),
            Some(code) if is_http => Err(fail(format!(
                "the proxy refused to connect to {target} (HTTP {code})"
            ))),
            _ => Err(fail("this is not an HTTP proxy")),
        }
    }
}

/// Listens on an ephemeral loopback port whose connections go to
/// `host:port` through `proxy`.
///
/// The first connection is made before this returns, so a wrong proxy address,
/// login or target is reported as such and not as a lost database connection.
pub async fn open_proxy_forward(
    proxy: ProxyConfig,
    host: String,
    port: u16,
) -> Result<TunnelHandle, EngineError> {
    let mut ready = Some(proxy.dial(&host, port).await?);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let local_addr = listener.local_addr()?;
    let target = Arc::new((proxy, host));
    let forward_task = tokio::spawn(async move {
        while let Ok((mut local, _)) = listener.accept().await {
            let _ = local.set_nodelay(true);
            let first = ready.take();
            let target = Arc::clone(&target);
            tokio::spawn(async move {
                let (proxy, host) = &*target;
                let mut remote = match first {
                    Some(stream) => stream,
                    None => match proxy.dial(host, port).await {
                        Ok(stream) => stream,
                        Err(e) => {
                            tracing::warn!("{e}");
                            return;
                        }
                    },
                };
                let _ = copy_bidirectional(&mut local, &mut remote).await;
            });
        }
    });
    Ok(TunnelHandle::for_proxy(local_addr, forward_task))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(kind: ProxyKind, port: u16, login: Option<(&str, &str)>) -> ProxyConfig {
        ProxyConfig {
            kind,
            host: "127.0.0.1".into(),
            port,
            user: login.map(|(user, _)| user.to_string()),
            password: login.map(|(_, password)| ProxyPassword::new(password.to_string())),
        }
    }

    async fn read_http_head(stream: &mut TcpStream) -> String {
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        String::from_utf8(head).unwrap()
    }

    /// Answers one client with `reply` once it has sent its CONNECT.
    async fn http_proxy(reply: &'static [u8]) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let head = read_http_head(&mut stream).await;
            stream.write_all(reply).await.unwrap();
            head
        });
        (port, seen)
    }

    #[tokio::test]
    async fn socks5_logs_in_and_lets_the_proxy_resolve_the_name() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 4];
            s.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 2, 0, 2]);
            s.write_all(&[5, 2]).await.unwrap();
            let mut login = [0u8; 10];
            s.read_exact(&mut login).await.unwrap();
            assert_eq!(&login, b"\x01\x03bob\x04pa:s");
            s.write_all(&[1, 0]).await.unwrap();
            let mut request = [0u8; 18];
            s.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..5], &[5, 1, 0, 3, 11]);
            assert_eq!(&request[5..16], b"db.internal");
            assert_eq!(&request[16..], &5432u16.to_be_bytes());
            // A bound address given as a name, then the server's first bytes.
            s.write_all(b"\x05\x00\x00\x03\x02gw\x00\x01hello")
                .await
                .unwrap();
        });
        let proxy = config(ProxyKind::Socks5, port, Some(("bob", "pa:s")));
        let mut stream = proxy.dial("db.internal", 5432).await.unwrap();
        let mut hello = [0u8; 5];
        stream.read_exact(&mut hello).await.unwrap();
        assert_eq!(&hello, b"hello");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_refusals_are_explained() {
        for (reply, login, expected) in [
            (&b"\x05\xff"[..], None, "needs a user name"),
            (&b"HT"[..], None, "not a SOCKS5 proxy"),
            (&b"\x05\x00\x05\x05\x00\x01"[..], None, "refused"),
            (&b"\x05\x02\x01\x01"[..], Some(("bob", "x")), "rejected"),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (mut s, _) = listener.accept().await.unwrap();
                s.write_all(reply).await.unwrap();
                // Held open until the client gives up.
                let mut rest = Vec::new();
                let _ = s.read_to_end(&mut rest).await;
            });
            let err = config(ProxyKind::Socks5, port, login)
                .dial("10.0.0.7", 5432)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{err}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn http_connect_sends_the_login_and_keeps_the_servers_first_bytes() {
        let (port, seen) =
            http_proxy(b"HTTP/1.1 200 Connection established\r\nVia: x\r\n\r\nSSH-2.0").await;
        let proxy = config(ProxyKind::Http, port, Some(("bob", "secret")));
        let mut stream = proxy.dial("db.internal", 5432).await.unwrap();
        let mut banner = [0u8; 7];
        stream.read_exact(&mut banner).await.unwrap();
        assert_eq!(&banner, b"SSH-2.0");
        let head = seen.await.unwrap();
        assert!(head.starts_with("CONNECT db.internal:5432 HTTP/1.1\r\n"));
        assert!(head.contains("Proxy-Authorization: Basic Ym9iOnNlY3JldA==\r\n"));
    }

    #[tokio::test]
    async fn http_refusals_are_explained() {
        for (reply, expected) in [
            (
                &b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n"[..],
                "needs a user name",
            ),
            (&b"HTTP/1.1 403 Forbidden\r\n\r\n"[..], "HTTP 403"),
            (&b"220 mail ready\r\n\r\n"[..], "not an HTTP proxy"),
        ] {
            let (port, _seen) = http_proxy(reply).await;
            let err = config(ProxyKind::Http, port, None)
                .dial("db.internal", 5432)
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[tokio::test]
    async fn an_endless_http_answer_is_cut_off() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            while s.write_all(&[b'a'; 1024]).await.is_ok() {}
        });
        let err = config(ProxyKind::Http, port, None)
            .dial("db.internal", 5432)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("too long"), "{err}");
    }

    #[tokio::test]
    async fn the_forward_carries_every_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                tokio::spawn(async move {
                    read_http_head(&mut s).await;
                    s.write_all(b"HTTP/1.0 200 OK\r\n\r\n").await.unwrap();
                    // The "server": echoes one byte back.
                    let byte = s.read_u8().await.unwrap();
                    s.write_u8(byte).await.unwrap();
                });
            }
        });
        let forward = open_proxy_forward(
            config(ProxyKind::Http, port, None),
            "db.internal".into(),
            5432,
        )
        .await
        .unwrap();
        for byte in [7u8, 9] {
            let mut client = TcpStream::connect(forward.local_addr()).await.unwrap();
            client.write_u8(byte).await.unwrap();
            assert_eq!(client.read_u8().await.unwrap(), byte);
        }
    }

    #[tokio::test]
    async fn a_wrong_proxy_fails_before_the_session_starts() {
        // Bound and dropped: nothing listens there any more.
        let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let opened = open_proxy_forward(
            config(ProxyKind::Socks5, port, None),
            "db.internal".into(),
            5432,
        )
        .await;
        assert!(matches!(opened, Err(EngineError::Proxy(_))));
    }

    #[tokio::test]
    async fn host_names_cannot_add_headers_and_secrets_stay_out_of_debug() {
        let proxy = config(ProxyKind::Http, 1, Some(("bob", "hunter2")));
        for host in ["db\r\nX-Evil: 1", "", "/var/run/postgresql"] {
            assert!(proxy.dial(host, 5432).await.is_err());
        }
        assert!(!format!("{proxy:?}").contains("hunter2"));
    }
}
