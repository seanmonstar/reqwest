#![cfg(not(target_arch = "wasm32"))]
#![cfg(not(feature = "rustls-no-provider"))]
#![cfg(feature = "__tls")]

use std::error::Error;
use std::io;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

// TLS failures are also connect errors. Only tolerate known network failures.
fn network_failure(err: &(dyn Error + 'static)) -> bool {
    if let Some(io) = err.downcast_ref::<io::Error>() {
        if matches!(
            io.kind(),
            io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionRefused
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::TimedOut
        ) {
            return true;
        }
        // io::Error::source skips the wrapped error itself.
        return io.get_ref().is_some_and(|inner| network_failure(inner));
    }
    err.source().is_some_and(network_failure)
}

async fn assert_title(builder: reqwest::ClientBuilder, host: &str) {
    let client = builder.no_proxy().build().unwrap();
    let result = async {
        client
            .get(format!("https://{host}/"))
            .timeout(TIMEOUT)
            .send()
            .await?
            .text()
            .await
    }
    .await;

    match result {
        Ok(text) => assert!(text.contains(&format!("<title>{host}</title>"))),
        Err(err) if err.is_timeout() || err.is_dns() || network_failure(&err) => {}
        Err(err) => panic!("{err:?}"),
    }
}

#[test]
fn distinguishes_resets_from_tls_errors() {
    assert!(network_failure(&io::Error::other(io::Error::from(
        io::ErrorKind::ConnectionReset
    ))));
    assert!(!network_failure(&io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid certificate"
    )));
}

#[tokio::test]
async fn test_badssl_modern() {
    assert_title(reqwest::Client::builder(), "mozilla-modern.badssl.com").await;
}

#[tokio::test]
async fn test_badssl_self_signed() {
    assert_title(
        reqwest::Client::builder().tls_danger_accept_invalid_certs(true),
        "self-signed.badssl.com",
    )
    .await;
}

#[tokio::test]
async fn test_badssl_no_built_in_roots() {
    let result = reqwest::Client::builder()
        .tls_certs_only([])
        .no_proxy()
        .build()
        .unwrap()
        .get("https://mozilla-modern.badssl.com/")
        .timeout(TIMEOUT)
        .send()
        .await;

    assert!(result.is_err());
}

#[cfg(feature = "__native-tls")]
#[tokio::test]
async fn test_badssl_wrong_host() {
    assert_title(
        reqwest::Client::builder()
            .tls_backend_native()
            .tls_danger_accept_invalid_hostnames(true),
        "wrong.host.badssl.com",
    )
    .await;

    let result = reqwest::Client::builder()
        .tls_backend_native()
        .tls_danger_accept_invalid_hostnames(true)
        .build()
        .unwrap()
        .get("https://self-signed.badssl.com/")
        .timeout(TIMEOUT)
        .send()
        .await;

    assert!(result.is_err());
}
