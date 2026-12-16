//! The one-shot TLS test server gives up when no client comes, so a test
//! whose client never connects fails instead of hanging.

use std::sync::mpsc;
use std::time::Duration;

use test_support::tls::TlsServer;

/// Well above the server's own accept deadline, well below a CI timeout.
const BOUND: Duration = Duration::from_secs(30);

#[test]
fn seen_reports_an_error_when_no_client_connects() {
    let server = TlsServer::start("{}").unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || tx.send(server.seen()));

    let seen = rx
        .recv_timeout(BOUND)
        .expect("seen() did not return: the server waits forever for a client")
        .unwrap();

    assert!(seen.key_exchange.is_none(), "{seen:?}");
    let error = seen.error.unwrap_or_default();
    assert!(error.contains("no client connected"), "{error}");
}
