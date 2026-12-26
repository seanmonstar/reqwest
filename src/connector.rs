//! Types for a [`ClientBuilder::connector_layer`](crate::ClientBuilder::connector_layer) that
//! establishes some connections itself.
//!
//! A connector layer's service receives an [`Unnameable`] and returns a [`Conn`]. It can read the
//! destination with [`Unnameable::uri`], then either pass the request on to the inner service,
//! which connects the usual way, or connect by its own means and return [`Conn::new`].
//!
//! A connection a layer makes itself skips everything reqwest's own connector does: TCP options,
//! proxies and TLS. For an `https` destination, the layer must do TLS itself.
//!
//! # Example
//!
//! A layer that connects to one host through its own transport, and lets reqwest connect to every
//! other host:
//!
//! ```
//! use std::{future::Future, pin::Pin, task::{Context, Poll}};
//!
//! use reqwest::connector::{Conn, Unnameable};
//! use tower::{BoxError, Layer, Service};
//!
//! #[derive(Clone)]
//! struct Tunnel;
//!
//! impl<S> Layer<S> for Tunnel {
//!     type Service = TunnelService<S>;
//!
//!     fn layer(&self, inner: S) -> Self::Service {
//!         TunnelService { inner }
//!     }
//! }
//!
//! #[derive(Clone)]
//! struct TunnelService<S> {
//!     inner: S,
//! }
//!
//! impl<S> Service<Unnameable> for TunnelService<S>
//! where
//!     S: Service<Unnameable, Response = Conn, Error = BoxError>,
//!     S::Future: Send + 'static,
//! {
//!     type Response = Conn;
//!     type Error = BoxError;
//!     type Future = Pin<Box<dyn Future<Output = Result<Conn, BoxError>> + Send>>;
//!
//!     fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
//!         self.inner.poll_ready(cx)
//!     }
//!
//!     fn call(&mut self, dst: Unnameable) -> Self::Future {
//!         if dst.uri().host() != Some("tunneled.example") {
//!             return Box::pin(self.inner.call(dst));
//!         }
//!
//!         Box::pin(async move {
//!             // Stands in for a stream from the layer's own transport.
//!             let stream = tokio::net::TcpStream::connect("192.0.2.1:80").await?;
//!             Ok(Conn::new(stream))
//!         })
//!     }
//! }
//!
//! # #[cfg(not(feature = "rustls-no-provider"))]
//! let client = reqwest::Client::builder().connector_layer(Tunnel).build().unwrap();
//! ```

pub use crate::connect::sealed::{Conn, Unnameable};
