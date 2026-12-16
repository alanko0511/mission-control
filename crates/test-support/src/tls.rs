//! A one-shot HTTPS server for `mc`'s TLS tests: a certificate for
//! `localhost` issued by a throwaway test CA, which no trust store holds.
//!
//! The server side uses rustls' aws-lc-rs provider, which offers the
//! post-quantum hybrid key exchange (X25519MLKEM768) as well as the
//! classic groups, so a test can see which group the client picked.

use std::io::{Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};

/// How long the server waits for a client to connect, and then for each
/// read or write on the connection, before it gives up and reports the
/// timeout in [`Seen::error`], so a test whose client never comes fails
/// instead of hanging.
const TIMEOUT: Duration = Duration::from_secs(5);

/// What the server saw of the one connection it accepted.
#[derive(Debug)]
pub struct Seen {
    /// The negotiated key exchange group, e.g. `"X25519MLKEM768"`.
    pub key_exchange: Option<String>,
    /// The handshake or I/O failure, if the connection did not complete
    /// (a client refusing the certificate ends it with an alert).
    pub error: Option<String>,
}

pub struct TlsServer {
    /// `https://localhost:<port>`.
    pub url: String,
    /// The test CA's certificate, to trust it explicitly.
    pub ca: CertificateDer<'static>,
    handle: JoinHandle<Seen>,
}

impl TlsServer {
    /// Serves one connection: answers any request with `200 OK` and `body`
    /// (JSON), then closes.
    pub fn start(body: &'static str) -> anyhow::Result<Self> {
        let mut ca_params = CertificateParams::new(Vec::<String>::new())?;
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca_params, KeyPair::generate()?)?;
        let key = KeyPair::generate()?;
        let leaf = CertificateParams::new(vec!["localhost".to_owned()])?.signed_by(&key, &ca)?;

        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )?;

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let url = format!("https://localhost:{}", listener.local_addr()?.port());
        let handle = std::thread::spawn(move || serve(&listener, Arc::new(config), body));
        Ok(Self {
            url,
            ca: ca.der().clone(),
            handle,
        })
    }

    /// Waits for the connection to end (or for [`TIMEOUT`] without a
    /// client) and reports what the server saw.
    pub fn seen(self) -> anyhow::Result<Seen> {
        self.handle
            .join()
            .map_err(|_| anyhow::anyhow!("the TLS server thread panicked"))
    }
}

fn serve(listener: &TcpListener, config: Arc<ServerConfig>, body: &str) -> Seen {
    let mut seen = Seen {
        key_exchange: None,
        error: None,
    };
    let result = (|| -> anyhow::Result<()> {
        let socket = accept(listener)?;
        let conn = ServerConnection::new(config)?;
        let mut tls = StreamOwned::new(conn, socket);
        let handshake = tls.conn.complete_io(&mut tls.sock);
        seen.key_exchange = tls
            .conn
            .negotiated_key_exchange_group()
            .map(|g| format!("{:?}", g.name()));
        handshake.context("TLS handshake")?;
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = tls.read(&mut buf)?;
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
        }
        write!(
            tls,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )?;
        tls.conn.send_close_notify();
        tls.flush()?;
        Ok(())
    })();
    seen.error = result.err().map(|e| format!("{e:#}"));
    seen
}

/// Accepts one connection within [`TIMEOUT`]; the accepted socket times out
/// reads and writes after [`TIMEOUT`] too.
fn accept(listener: &TcpListener) -> anyhow::Result<TcpStream> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + TIMEOUT;
    let socket = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    anyhow::bail!("no client connected within {TIMEOUT:?}");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e).context("accept"),
        }
    };
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    Ok(socket)
}
