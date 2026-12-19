#![cfg(feature = "http3")]

pub(crate) mod connect;
pub(crate) mod dns;
mod pool;

use crate::async_impl::body::ResponseBody;
use crate::async_impl::h3_client::pool::{Key, Pool, PoolClient};
use crate::error::{BoxError, Error, Kind};
use crate::{error, Body};
use connect::H3Connector;
use http::{Request, Response};
use log::trace;
use std::future::{self, Future};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use sync_wrapper::SyncWrapper;
use tower::Service;

#[derive(Clone)]
pub(crate) struct H3Client {
    pool: Pool,
    connector: H3Connector,
}

impl H3Client {
    pub fn new(connector: H3Connector, pool_timeout: Option<Duration>) -> Self {
        H3Client {
            pool: Pool::new(pool_timeout),
            connector,
        }
    }

    async fn get_pooled_client(
        &mut self,
        key: Key,
        allow_0rtt: bool,
    ) -> Result<PoolClient, BoxError> {
        if let Some(client) = self.pool.try_pool(&key) {
            trace!("getting client from pool with key {key:?}");
            return Ok(client);
        }

        trace!("did not find connection {key:?} in pool so connecting...");

        let dest = pool::domain_as_uri(key.clone());

        let lock = match self.pool.connecting(&key) {
            pool::Connecting::InProgress(waiter) => {
                trace!("connecting to {key:?} is already in progress, subscribing...");

                match waiter.receive().await {
                    Some(client) => return Ok(client),
                    None => return Err("failed to establish connection for HTTP/3 request".into()),
                }
            }
            pool::Connecting::Acquired(lock) => lock,
        };
        trace!("connecting to {key:?}...");
        let (driver, tx, zero_rtt_accepted) = self.connector.connect(dest, allow_0rtt).await?;
        trace!("saving new pooled connection to {key:?}");
        Ok(self
            .pool
            .new_connection(lock, driver, tx, zero_rtt_accepted))
    }

    async fn send_request(
        mut self,
        key: Key,
        req: Request<Body>,
    ) -> Result<Response<ResponseBody>, Error> {
        // RFC 8470: only send safe methods as replayable 0-RTT early data, and only when the
        // body can be cloned in case the server rejects early data and we retry over 1-RTT.
        let retry_req = if req.method().is_safe() {
            req.body().try_clone().map(|body| {
                let mut cloned = Request::new(body);
                *cloned.method_mut() = req.method().clone();
                *cloned.uri_mut() = req.uri().clone();
                *cloned.version_mut() = req.version();
                *cloned.headers_mut() = req.headers().clone();
                cloned
            })
        } else {
            None
        };
        let allow_0rtt = retry_req.is_some();

        let mut pooled = match self.get_pooled_client(key.clone(), allow_0rtt).await {
            Ok(client) => client,
            Err(e) => return Err(error::request(e)),
        };

        // Ensure unsafe or non-replayable requests never ride on an unconfirmed 0-RTT connection.
        if !allow_0rtt {
            if let Some(false) = pooled.zero_rtt_accepted().await {
                self.pool.remove_if_id(&key, pooled.id());
                pooled = match self.get_pooled_client(key.clone(), false).await {
                    Ok(client) => client,
                    Err(e) => return Err(error::request(e)),
                };
                let _ = pooled.zero_rtt_accepted().await;
            }
        }

        match pooled.send_request(req).await {
            Ok(resp) => Ok(resp),
            Err(err) => {
                if let Some(retry) = retry_req {
                    if is_zero_rtt_rejection(&err)
                        && pooled.zero_rtt_accepted().await == Some(false)
                    {
                        trace!("HTTP/3 0-RTT rejected for {key:?}; retrying over 1-RTT");
                        self.pool.remove_if_id(&key, pooled.id());
                        let mut pooled = match self.get_pooled_client(key, false).await {
                            Ok(client) => client,
                            Err(e) => return Err(error::request(e)),
                        };
                        let _ = pooled.zero_rtt_accepted().await;
                        return pooled
                            .send_request(retry)
                            .await
                            .map_err(|e| Error::new(Kind::Request, Some(e)));
                    }
                }
                Err(Error::new(Kind::Request, Some(err)))
            }
        }
    }

    pub fn request(&self, mut req: Request<Body>) -> H3ResponseFuture {
        let pool_key = match pool::extract_domain(req.uri_mut()) {
            Ok(s) => s,
            Err(e) => {
                return H3ResponseFuture {
                    inner: SyncWrapper::new(Box::pin(future::ready(Err(e)))),
                }
            }
        };
        H3ResponseFuture {
            inner: SyncWrapper::new(Box::pin(self.clone().send_request(pool_key, req))),
        }
    }
}

impl Service<Request<Body>> for H3Client {
    type Response = Response<ResponseBody>;
    type Error = Error;
    type Future = H3ResponseFuture;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        self.request(req)
    }
}

fn is_zero_rtt_rejection(err: &BoxError) -> bool {
    // h3 0.0.8 marks StreamError::{Undefined, ConnectionError} as non_exhaustive tuple variants,
    // which prevents downstream crates from matching them directly.
    let msg = err.to_string();
    msg.contains("0-RTT rejected")
        || (msg.contains("Local error:") && msg.contains("H3_CLOSED_CRITICAL_STREAM"))
}

pub(crate) struct H3ResponseFuture {
    inner: SyncWrapper<Pin<Box<dyn Future<Output = Result<Response<ResponseBody>, Error>> + Send>>>,
}

impl Future for H3ResponseFuture {
    type Output = Result<Response<ResponseBody>, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.inner.get_mut().as_mut().poll(cx)
    }
}
