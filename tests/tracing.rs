#![cfg(not(target_arch = "wasm32"))]
#![cfg(not(feature = "rustls-no-provider"))]

mod support;

use std::sync::atomic::{AtomicBool, Ordering};

struct Capture {
    connect: AtomicBool,
    verbose: AtomicBool,
}

impl log::Log for Capture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.target().starts_with("reqwest::")
    }

    fn log(&self, record: &log::Record<'_>) {
        match (record.target(), record.level()) {
            ("reqwest::connect", log::Level::Debug) => self.connect.store(true, Ordering::Relaxed),
            ("reqwest::connect::verbose", log::Level::Trace) => {
                self.verbose.store(true, Ordering::Relaxed)
            }
            _ => {}
        }
    }

    fn flush(&self) {}
}

#[tokio::test]
async fn log_without_a_tracing_subscriber() {
    static LOGGER: Capture = Capture {
        connect: AtomicBool::new(false),
        verbose: AtomicBool::new(false),
    };
    log::set_logger(&LOGGER).unwrap();
    log::set_max_level(log::LevelFilter::Trace);

    let server = support::server::http(|_| async { http::Response::default() });
    reqwest::Client::builder()
        .no_proxy()
        .connection_verbose(true)
        .build()
        .unwrap()
        .get(format!("http://{}", server.addr()))
        .send()
        .await
        .unwrap();

    assert!(LOGGER.connect.load(Ordering::Relaxed));
    assert!(LOGGER.verbose.load(Ordering::Relaxed));
}
