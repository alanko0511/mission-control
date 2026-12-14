//! `mission-control healthcheck`: the container health probe.
//!
//! A plain HTTP/1.1 `GET /healthz` over TCP, so the runtime image needs no
//! curl. Succeeds only on a `200` answer within the timeout.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use anyhow::{Context, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Where to probe a server bound to `bind`: an unspecified address
/// (`0.0.0.0`, `::`) is reached through loopback.
pub fn target(bind: SocketAddr) -> SocketAddr {
    let ip = match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    SocketAddr::new(ip, bind.port())
}

/// `GET /healthz` on `addr`; an error unless it answers `200` within `timeout`.
pub async fn probe(addr: SocketAddr, timeout: Duration) -> anyhow::Result<()> {
    tokio::time::timeout(timeout, get_healthz(addr))
        .await
        .with_context(|| format!("no answer from {addr} within {timeout:?}"))?
}

async fn get_healthz(addr: SocketAddr) -> anyhow::Result<()> {
    let mut stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("cannot connect to {addr}"))?;
    let request = format!("GET /healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut head = Vec::new();
    // The status line is all we need; it fits well within 64 bytes.
    stream.take(64).read_to_end(&mut head).await?;
    let head = String::from_utf8_lossy(&head);
    let status_line = head.lines().next().unwrap_or_default();
    match status_line.split_whitespace().nth(1) {
        Some("200") => Ok(()),
        _ => bail!("unhealthy: {status_line:?}"),
    }
}
