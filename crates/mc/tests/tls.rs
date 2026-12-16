//! HTTPS: `mc` verifies the server's certificate against its bundled web
//! PKI roots and negotiates its TLS with rustls' default (aws-lc-rs)
//! provider. The server is a local one with a throwaway test CA.

use test_support::mc::Mc;
use test_support::tls::TlsServer;

const TOKEN: &str = "mc_example_token_for_the_tls_tests";
const WHOAMI: &str = r#"{"name": "example-bot", "scopes": ["read"]}"#;

#[tokio::test]
async fn a_certificate_from_an_unknown_ca_is_refused() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let server = TlsServer::start(WHOAMI)?;

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", &server.url)
        .env("MC_TOKEN", TOKEN)
        .run(["whoami"])
        .await?;

    out.assert_code(4).assert_hides(TOKEN);
    assert!(out.stdout.is_empty());
    assert!(
        out.stderr.contains("cannot reach the server") && out.stderr.contains("UnknownIssuer"),
        "{}",
        out.stderr
    );
    let seen = server.seen()?;
    assert!(seen.error.is_some(), "{seen:?}");
    Ok(())
}

#[tokio::test]
async fn the_key_exchange_is_post_quantum_hybrid() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let server = TlsServer::start(WHOAMI)?;

    let out = Mc::new(home.path())
        .env("MC_ENDPOINT", &server.url)
        .env("MC_TOKEN", TOKEN)
        .run(["whoami"])
        .await?;

    // mc got as far as the certificate (the key exchange comes before it),
    // so it did connect: a failure to connect shows here, not as a timeout.
    assert!(out.stderr.contains("UnknownIssuer"), "{}", out.stderr);
    out.assert_code(4);
    let seen = server.seen()?;
    assert_eq!(
        seen.key_exchange.as_deref(),
        Some("X25519MLKEM768"),
        "{seen:?}"
    );
    Ok(())
}
