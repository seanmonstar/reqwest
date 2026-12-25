#![cfg(feature = "http3")]
#![cfg(not(target_arch = "wasm32"))]

mod support;

use http::header::CONTENT_LENGTH;
use std::error::Error;
use support::server;

fn assert_send_sync<T: Send + Sync>(_: &T) {}

#[tokio::test]
async fn http3_request_full() {
    use http_body_util::BodyExt;

    let server = server::Http3::new().build(move |req| async move {
        assert_eq!(req.headers()[CONTENT_LENGTH], "5");
        let reqb = req.collect().await.unwrap().to_bytes();
        assert_eq!(reqb, "hello");
        http::Response::default()
    });

    let url = format!("https://{}/content-length", server.addr());
    let res_fut = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("client builder")
        .post(url)
        .version(http::Version::HTTP_3)
        .body("hello")
        .send();

    assert_send_sync(&res_fut);
    let res = res_fut.await.expect("request");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);
}

async fn find_free_tcp_addr() -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
    listener.local_addr().unwrap()
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_test_failed_connection() {
    let addr = find_free_tcp_addr().await;
    let port = addr.port();

    let url = format!("https://[::1]:{port}/");
    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .http3_max_idle_timeout(std::time::Duration::from_millis(20))
        .build()
        .expect("client builder");

    let err = client
        .get(&url)
        .version(http::Version::HTTP_3)
        .send()
        .await
        .unwrap_err();

    let err = err
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<quinn::ConnectionError>()
        .unwrap();
    assert_eq!(*err, quinn::ConnectionError::TimedOut);

    let err = client
        .get(&url)
        .version(http::Version::HTTP_3)
        .send()
        .await
        .unwrap_err();

    let err = err
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<quinn::ConnectionError>()
        .unwrap();
    assert_eq!(*err, quinn::ConnectionError::TimedOut);

    let server = server::Http3::new()
        .with_addr(addr)
        .build(|_| async { http::Response::default() });

    let res = client
        .post(&url)
        .version(http::Version::HTTP_3)
        .body("hello")
        .send()
        .await
        .expect("request");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    drop(server);
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_test_concurrent_request() {
    let server = server::Http3::new().build(|req| async move {
        let mut res = http::Response::default();
        *res.body_mut() = reqwest::Body::from(format!("hello {}", req.uri().path()));
        res
    });
    let addr = server.addr();

    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .http3_max_idle_timeout(std::time::Duration::from_millis(20))
        .build()
        .expect("client builder");

    let mut tasks = vec![];
    for i in 0..10 {
        let client = client.clone();
        tasks.push(async move {
            let url = format!("https://{}/{}", addr, i);

            client
                .post(&url)
                .version(http::Version::HTTP_3)
                .send()
                .await
                .expect("request")
        });
    }

    let handlers = tasks.into_iter().map(tokio::spawn).collect::<Vec<_>>();

    for (i, handler) in handlers.into_iter().enumerate() {
        let result = handler.await.unwrap();

        assert_eq!(result.version(), http::Version::HTTP_3);
        assert_eq!(result.status(), reqwest::StatusCode::OK);

        let body = result.text().await.unwrap();
        assert_eq!(body, format!("hello /{}", i));
    }

    drop(server);
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_test_h3_stop_sending_before_response_no_error() {
    // Order of payloads:
    // 1. Server: Response headers
    // 2. Server: STOP_SENDING
    // 3. Server: Response body chunk, ensures following happens after STOP_SENDING
    // 4. Client: Request close
    // 5. Server: Response body chunk and close

    let (response_tx, response_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let response_rx = std::sync::Arc::new(std::sync::Mutex::new(Some(response_rx)));
    let server_response_rx = response_rx.clone();

    let server = server::Http3::new().build_with_stop_sending_before_response(
        move |_| {
            let server_response_rx = server_response_rx.clone();
            async move {
                let response_rx = server_response_rx.lock().unwrap().take().unwrap();
                let response_stream =
                    futures_util::stream::unfold(response_rx, |mut rx| async move {
                        rx.recv().await.map(|chunk| {
                            (
                                Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(chunk)),
                                rx,
                            )
                        })
                    });
                let response_body =
                    reqwest::Body::wrap(http_body_util::StreamBody::new(response_stream));
                http::Response::new(response_body)
            }
        },
        h3::error::Code::H3_NO_ERROR,
    );

    let (request_tx, request_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let request_stream = futures_util::stream::unfold(request_rx, |mut rx| async move {
        rx.recv().await.map(|chunk| {
            (
                Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(chunk)),
                rx,
            )
        })
    });
    let request_body = reqwest::Body::wrap(http_body_util::StreamBody::new(request_stream));

    let url = format!("https://{}/", server.addr());
    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("client builder");

    let mut res = client
        .post(&url)
        .version(http::Version::HTTP_3)
        .body(request_body)
        .send()
        .await
        .expect("response");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    response_tx
        .send(bytes::Bytes::from_static(b"first"))
        .unwrap();
    let first = res
        .chunk()
        .await
        .ok()
        .flatten()
        .expect("missing first response chunk");
    assert_eq!(first, bytes::Bytes::from_static(b"first"));

    drop(request_tx);

    response_tx
        .send(bytes::Bytes::from_static(b"second"))
        .unwrap();
    drop(response_tx);

    let second = res
        .chunk()
        .await
        .ok()
        .flatten()
        .expect("missing second response chunk");
    assert_eq!(second, bytes::Bytes::from_static(b"second"));
    assert!(res.chunk().await.expect("read response eof").is_none());
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_test_h3_stop_sending_before_response_no_error_request_body() {
    // Order of payloads:
    // 1. Server: Response headers
    // 2. Server: STOP_SENDING
    // 3. Server: Response body chunk, ensures following happens after STOP_SENDING
    // 4. Client: Request body chunk and close
    // 5. Server: Response body chunk and close

    let (response_tx, response_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let response_rx = std::sync::Arc::new(std::sync::Mutex::new(Some(response_rx)));
    let server_response_rx = response_rx.clone();

    let server = server::Http3::new().build_with_stop_sending_before_response(
        move |_| {
            let server_response_rx = server_response_rx.clone();
            async move {
                let response_rx = server_response_rx.lock().unwrap().take().unwrap();
                let response_stream =
                    futures_util::stream::unfold(response_rx, |mut rx| async move {
                        rx.recv().await.map(|chunk| {
                            (
                                Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(chunk)),
                                rx,
                            )
                        })
                    });
                let response_body =
                    reqwest::Body::wrap(http_body_util::StreamBody::new(response_stream));
                http::Response::new(response_body)
            }
        },
        h3::error::Code::H3_NO_ERROR,
    );

    let (request_tx, request_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let request_stream = futures_util::stream::unfold(request_rx, |mut rx| async move {
        rx.recv().await.map(|chunk| {
            (
                Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(chunk)),
                rx,
            )
        })
    });
    let request_body = reqwest::Body::wrap(http_body_util::StreamBody::new(request_stream));

    let url = format!("https://{}/", server.addr());
    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("client builder");

    let mut res = client
        .post(&url)
        .version(http::Version::HTTP_3)
        .body(request_body)
        .send()
        .await
        .expect("response");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    response_tx
        .send(bytes::Bytes::from_static(b"first"))
        .unwrap();
    let first = res
        .chunk()
        .await
        .ok()
        .flatten()
        .expect("missing first response chunk");
    assert_eq!(first, bytes::Bytes::from_static(b"first"));

    request_tx
        .send(bytes::Bytes::from_static(b"late request chunk"))
        .unwrap();
    drop(request_tx);

    response_tx
        .send(bytes::Bytes::from_static(b"second"))
        .unwrap();
    drop(response_tx);

    let second = res
        .chunk()
        .await
        .ok()
        .flatten()
        .expect("missing second response chunk");
    assert_eq!(second, bytes::Bytes::from_static(b"second"));
    assert!(res.chunk().await.expect("read response eof").is_none());
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_test_h3_stop_sending_before_response_internal_error() {
    // Order of payloads:
    // 1. Server: Response headers
    // 2. Server: STOP_SENDING with error
    // 3. Server: Response body chunk, ensures following happens after STOP_SENDING
    // 4. Client: Request close - returns error

    let (response_tx, response_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let response_rx = std::sync::Arc::new(std::sync::Mutex::new(Some(response_rx)));
    let server_response_rx = response_rx.clone();

    let server = server::Http3::new().build_with_stop_sending_before_response(
        move |_| {
            let server_response_rx = server_response_rx.clone();
            async move {
                let response_rx = server_response_rx.lock().unwrap().take().unwrap();
                let response_stream =
                    futures_util::stream::unfold(response_rx, |mut rx| async move {
                        rx.recv().await.map(|chunk| {
                            (
                                Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(chunk)),
                                rx,
                            )
                        })
                    });
                let response_body =
                    reqwest::Body::wrap(http_body_util::StreamBody::new(response_stream));
                http::Response::new(response_body)
            }
        },
        h3::error::Code::H3_INTERNAL_ERROR,
    );

    let (request_tx, request_rx) = tokio::sync::mpsc::unbounded_channel::<bytes::Bytes>();
    let request_stream = futures_util::stream::unfold(request_rx, |mut rx| async move {
        rx.recv().await.map(|chunk| {
            (
                Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(chunk)),
                rx,
            )
        })
    });
    let request_body = reqwest::Body::wrap(http_body_util::StreamBody::new(request_stream));

    let url = format!("https://{}/", server.addr());
    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("client builder");

    let mut res = client
        .post(&url)
        .version(http::Version::HTTP_3)
        .body(request_body)
        .send()
        .await
        .expect("response");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);

    response_tx
        .send(bytes::Bytes::from_static(b"first"))
        .expect("send first response chunk");
    let first = res
        .chunk()
        .await
        .ok()
        .flatten()
        .expect("missing first response chunk");
    assert_eq!(first, bytes::Bytes::from_static(b"first"));

    drop(request_tx);

    response_tx
        .send(bytes::Bytes::from_static(b"second"))
        .unwrap();
    drop(response_tx);

    let err = res.chunk().await.unwrap_err();
    assert!(err.is_decode());
    let err = err
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<h3::error::StreamError>()
        .expect("h3 stream error");
    assert!(matches!(
        err,
        h3::error::StreamError::RemoteTerminate {
            code: h3::error::Code::H3_INTERNAL_ERROR,
            ..
        }
    ));
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_test_reconnection() {
    use std::error::Error;

    use h3::error::{ConnectionError, StreamError};

    let server = server::Http3::new().build(|_| async { http::Response::default() });
    let addr = server.addr();

    let url = format!("https://{}/", addr);
    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .http3_max_idle_timeout(std::time::Duration::from_millis(20))
        .build()
        .expect("client builder");

    let res = client
        .post(&url)
        .version(http::Version::HTTP_3)
        .send()
        .await
        .expect("request");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    drop(server);

    let err = client
        .get(&url)
        .version(http::Version::HTTP_3)
        .send()
        .await
        .unwrap_err();

    let err = err
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<StreamError>()
        .unwrap();

    assert!(matches!(
        err,
        StreamError::ConnectionError {
            0: ConnectionError::Timeout { .. },
            ..
        }
    ));

    let server = server::Http3::new()
        .with_addr(addr)
        .build(|_| async { http::Response::default() });

    let res = client
        .post(&url)
        .version(http::Version::HTTP_3)
        .body("hello")
        .send()
        .await
        .expect("request");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    drop(server);
}

#[cfg(all(feature = "http3", feature = "stream"))]
#[tokio::test]
async fn http3_request_stream() {
    use http_body_util::BodyExt;

    let server = server::Http3::new().build(move |req| async move {
        let reqb = req.collect().await.unwrap().to_bytes();
        assert_eq!(reqb, "hello world");
        http::Response::default()
    });

    let url = format!("https://{}", server.addr());
    let body = reqwest::Body::wrap_stream(futures_util::stream::iter(vec![
        Ok::<_, std::convert::Infallible>("hello"),
        Ok::<_, std::convert::Infallible>(" "),
        Ok::<_, std::convert::Infallible>("world"),
    ]));

    let res = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("client builder")
        .post(url)
        .version(http::Version::HTTP_3)
        .body(body)
        .send()
        .await
        .expect("request");

    assert_eq!(res.version(), http::Version::HTTP_3);
    assert_eq!(res.status(), reqwest::StatusCode::OK);
}

#[cfg(all(feature = "http3", feature = "stream"))]
#[tokio::test]
async fn http3_request_stream_error() {
    use http_body_util::BodyExt;

    let server = server::Http3::new().build(move |req| async move {
        // HTTP/3 response can start and finish before the entire request body has been received.
        // To avoid prematurely terminating the session, collect full request body before responding.
        let _ = req.collect().await;

        http::Response::default()
    });

    let url = format!("https://{}", server.addr());
    let body = reqwest::Body::wrap_stream(futures_util::stream::iter(vec![
        Ok::<_, std::io::Error>("first chunk"),
        Err::<_, std::io::Error>(std::io::Error::other("oh no!")),
    ]));

    let res = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .build()
        .expect("client builder")
        .post(url)
        .version(http::Version::HTTP_3)
        .body(body)
        .send()
        .await;

    let err = res.unwrap_err();
    assert!(err.is_request());
    let err = err
        .source()
        .unwrap()
        .source()
        .unwrap()
        .downcast_ref::<reqwest::Error>()
        .unwrap();
    assert!(err.is_body());
}

#[cfg(feature = "http3")]
fn make_h3_server_config(max_early_data_size: u32) -> quinn::ServerConfig {
    use quinn::crypto::rustls::QuicServerConfig;
    use std::sync::Arc;

    let cert = std::fs::read("tests/support/server.cert").unwrap().into();
    let key = std::fs::read("tests/support/server.key")
        .unwrap()
        .try_into()
        .unwrap();
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    let mut tls_config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    tls_config.max_early_data_size = max_early_data_size;
    tls_config.alpn_protocols = vec![b"h3".into()];

    quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls_config).unwrap()))
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_tls_early_data_0rtt_accepted_end_to_end() {
    let server = server::Http3::new().build(|req| async move {
        let mut res = http::Response::default();
        *res.body_mut() = reqwest::Body::from(req.uri().path().to_string());
        res
    });
    let url_1 = format!("https://{}/first", server.addr());
    let url_2 = format!("https://{}/second", server.addr());
    let url_post = format!("https://{}/post", server.addr());

    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .tls_early_data(true)
        .pool_idle_timeout(std::time::Duration::from_millis(50))
        .build()
        .expect("client builder");

    let r1 = client
        .get(&url_1)
        .version(http::Version::HTTP_3)
        .send()
        .await
        .expect("warmup GET");
    assert_eq!(r1.status(), reqwest::StatusCode::OK);
    assert_eq!(r1.text().await.unwrap(), "/first");

    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    let r2 = client
        .get(&url_2)
        .version(http::Version::HTTP_3)
        .send()
        .await
        .expect("resumed 0-RTT GET");
    assert_eq!(r2.status(), reqwest::StatusCode::OK);
    assert_eq!(r2.text().await.unwrap(), "/second");

    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    let r_post = client
        .post(&url_post)
        .version(http::Version::HTTP_3)
        .body("payload")
        .send()
        .await
        .expect("resumed POST (1-RTT)");
    assert_eq!(r_post.status(), reqwest::StatusCode::OK);
    assert_eq!(r_post.text().await.unwrap(), "/post");
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_tls_early_data_sends_0rtt_only_for_safe_methods() {
    let endpoint =
        quinn::Endpoint::server(make_h3_server_config(u32::MAX), "[::1]:0".parse().unwrap())
            .unwrap();
    let addr = endpoint.local_addr().unwrap();

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let srv = tokio::spawn(async move {
        // Conn 0: full 1-RTT warmup via h3 so client gets a TLS NewSessionTicket.
        let accepted = endpoint.accept().await.unwrap();
        let conn = accepted.await.unwrap();
        let warmup_task = tokio::spawn(async move {
            let mut h3_conn: h3::server::Connection<_, bytes::Bytes> =
                h3::server::Connection::new(h3_quinn::Connection::new(conn))
                    .await
                    .unwrap();
            while let Ok(Some(resolver)) = h3_conn.accept().await {
                let (_req, stream) = resolver.resolve_request().await.unwrap();
                let (mut send, _recv) = stream.split();
                send.send_response(http::Response::default()).await.unwrap();
                send.finish().await.unwrap();
            }
        });

        // Conns 1 & 2: inspect raw quinn RecvStream::is_0rtt() on the first incoming bidi stream.
        // Wait for the handshake to complete before closing so 0-RTT is not spuriously rejected.
        for _ in 0..2 {
            let accepted = endpoint.accept().await.unwrap();
            let (conn, established) = accepted.accept().unwrap().into_0rtt().unwrap();
            let (_send, recv) = conn.accept_bi().await.unwrap();
            let is_0rtt = recv.is_0rtt();
            let _ = established.await;
            tx.send(is_0rtt).unwrap();
            conn.close(0u32.into(), b"done");
        }
        warmup_task.abort();
    });

    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .tls_early_data(true)
        .http3_max_idle_timeout(std::time::Duration::from_secs(2))
        .pool_idle_timeout(std::time::Duration::from_millis(50))
        .build()
        .expect("client builder");

    // 1. Warmup GET establishes session ticket.
    let warmup = client
        .get(format!("https://{addr}/warmup"))
        .version(http::Version::HTTP_3)
        .send()
        .await
        .expect("warmup");
    assert_eq!(warmup.status(), reqwest::StatusCode::OK);

    // 2. Idle expire, then GET must arrive as 0-RTT early data.
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let _ = client
        .get(format!("https://{addr}/early-get"))
        .version(http::Version::HTTP_3)
        .send()
        .await;
    let get_is_0rtt = rx.recv().await.expect("GET is_0rtt result");
    assert!(get_is_0rtt, "expected resumed GET to use 0-RTT early data");

    // 3. Idle expire, then POST must NOT arrive as 0-RTT early data.
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    let _ = client
        .post(format!("https://{addr}/post"))
        .version(http::Version::HTTP_3)
        .body("data")
        .send()
        .await;
    let post_is_0rtt = rx.recv().await.expect("POST is_0rtt result");
    assert!(
        !post_is_0rtt,
        "expected resumed POST not to use 0-RTT early data"
    );
    assert!(
        rx.try_recv().is_err(),
        "expected no unexpected retry connections"
    );

    srv.await.unwrap();
}

#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_tls_early_data_rejected_retries_over_1rtt() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let endpoint =
        quinn::Endpoint::server(make_h3_server_config(u32::MAX), "[::1]:0".parse().unwrap())
            .unwrap();
    let addr = endpoint.local_addr().unwrap();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let srv_endpoint = endpoint.clone();
    let srv_count = Arc::clone(&conn_count);
    let srv = tokio::spawn(async move {
        let mut tasks = Vec::new();
        loop {
            let incoming = tokio::select! {
                _ = &mut shutdown_rx => break,
                incoming = srv_endpoint.accept() => match incoming {
                    Some(inc) => inc,
                    None => break,
                },
            };
            srv_count.fetch_add(1, Ordering::SeqCst);
            tasks.push(tokio::spawn(async move {
                let Ok(conn) = incoming.await else {
                    return;
                };
                let Ok(mut h3_conn) =
                    h3::server::Connection::<_, bytes::Bytes>::new(h3_quinn::Connection::new(conn))
                        .await
                else {
                    return;
                };
                while let Ok(Some(resolver)) = h3_conn.accept().await {
                    let Ok((req, stream)) = resolver.resolve_request().await else {
                        break;
                    };
                    let (mut send, _recv) = stream.split();
                    let _ = send.send_response(http::Response::default()).await;
                    let _ = send
                        .send_data(bytes::Bytes::from(req.uri().path().to_string()))
                        .await;
                    let _ = send.finish().await;
                }
            }));
        }
        for task in tasks {
            task.abort();
        }
    });

    let client = reqwest::Client::builder()
        .http3_prior_knowledge()
        .danger_accept_invalid_certs(true)
        .tls_early_data(true)
        .http3_max_idle_timeout(std::time::Duration::from_secs(2))
        .pool_idle_timeout(std::time::Duration::from_millis(50))
        .build()
        .expect("client builder");

    // 1. Warmup GET receives a TLS session ticket while early data is allowed.
    let warmup = client
        .get(format!("https://{addr}/warmup"))
        .version(http::Version::HTTP_3)
        .send()
        .await
        .expect("warmup GET");
    assert_eq!(warmup.status(), reqwest::StatusCode::OK);
    assert_eq!(warmup.text().await.unwrap(), "/warmup");

    // 2. Disable early data on the server so the resumed 0-RTT attempt is rejected.
    endpoint.set_server_config(Some(make_h3_server_config(0)));
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;

    let res = client
        .get(format!("https://{addr}/after-reject"))
        .version(http::Version::HTTP_3)
        .send()
        .await
        .expect("resumed GET after 0-RTT rejection fallback");
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    assert_eq!(res.text().await.unwrap(), "/after-reject");

    let _ = shutdown_tx.send(());
    srv.await.unwrap();
    assert_eq!(
        conn_count.load(Ordering::SeqCst),
        3,
        "expected warmup + rejected 0-RTT + 1-RTT retry connections"
    );
}
