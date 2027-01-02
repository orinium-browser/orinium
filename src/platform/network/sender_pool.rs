//! HTTP Sender Pool.
//! HTTP/1 と HTTP/2 の Sender を統一的に管理できるプール。

use super::NetworkError;
use http_body_util::Full;
use hyper::{
    body::Bytes,
    client::conn::{http1, http2},
};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::RwLock,
};
use tokio::sync::oneshot;

#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub struct HostKey {
    pub scheme: hyper::http::uri::Scheme,
    pub host: String,
    pub port: u16,
}

/// HTTP/1 と HTTP/2 の Sender を統一的に扱う型
pub enum HttpSender {
    Http1(Http1Sender),
    Http2(Http2Sender),
}

impl HttpSender {
    fn is_closed(&self) -> bool {
        match self {
            Self::Http1(sender) => sender.is_closed(),
            Self::Http2(sender) => sender.is_closed(),
        }
    }

    pub(super) async fn ready(&mut self) -> hyper::Result<()> {
        match self {
            Self::Http1(sender) => sender.ready().await,
            Self::Http2(sender) => sender.ready().await,
        }
    }
}

type Http1Sender = http1::SendRequest<Full<Bytes>>;
type Http2Sender = http2::SendRequest<Full<Bytes>>;

// Only the negotiated protocol can be shared for HTTP/1.1. In that case
// each waiter must establish a separate connection.
type Negotiated = Result<Option<Http2Sender>, NetworkError>;

pub(super) enum Checkout<'a> {
    Reuse(HttpSender),
    Connect,
    Negotiate(Negotiation<'a>),
    Wait(oneshot::Receiver<Negotiated>),
}

/// Registers one in-progress TLS handshake. Cancellation (including timeout)
/// drops every waiter sender so another request can take over.
pub(super) struct Negotiation<'a> {
    pool: &'a RwLock<SenderPool>,
    key: &'a HostKey,
}

impl Negotiation<'_> {
    pub(super) fn finish(self, result: &Result<HttpSender, NetworkError>) {
        let outcome = match result {
            Ok(HttpSender::Http1(_)) => Ok(None),
            Ok(HttpSender::Http2(sender)) => Ok(Some(sender.clone())),
            Err(error) => Err(error.clone()),
        };
        let mut pool = self.pool.write().unwrap();
        if let Some(waiters) = pool.negotiating.get_mut(self.key) {
            for waiter in waiters.drain(..) {
                let _ = waiter.send(outcome.clone());
            }
        }
    }
}

impl Drop for Negotiation<'_> {
    fn drop(&mut self) {
        self.pool.write().unwrap().negotiating.remove(self.key);
    }
}

#[derive(Default)]
pub struct SenderPool {
    // HTTP/1.1 senders are exclusively checked out until the body is read.
    idle_http1: HashMap<HostKey, Vec<Http1Sender>>,
    // Each clone opens a stream on the same HTTP/2 connection.
    shared_http2: HashMap<HostKey, Http2Sender>,
    negotiating: HashMap<HostKey, Vec<oneshot::Sender<Negotiated>>>,
}

impl SenderPool {
    const MAX_IDLE_HTTP1_PER_HOST: usize = 6;

    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn checkout<'a>(pool: &'a RwLock<Self>, key: &'a HostKey) -> Checkout<'a> {
        let mut state = pool.write().unwrap();
        if let Some(sender) = state.get_connection(key) {
            return Checkout::Reuse(sender);
        }
        if key.scheme != hyper::http::uri::Scheme::HTTPS {
            return Checkout::Connect;
        }
        match state.negotiating.entry(key.clone()) {
            Entry::Vacant(entry) => {
                entry.insert(Vec::new());
                Checkout::Negotiate(Negotiation { pool, key })
            }
            Entry::Occupied(mut entry) => {
                let (tx, rx) = oneshot::channel();
                entry.get_mut().push(tx);
                Checkout::Wait(rx)
            }
        }
    }

    pub fn get_connection(&mut self, key: &HostKey) -> Option<HttpSender> {
        self.prune_closed(key);
        if let Some(sender) = self.shared_http2.get(key) {
            return Some(HttpSender::Http2(sender.clone()));
        }
        self.take_idle_http1(key).map(HttpSender::Http1)
    }

    fn take_idle_http1(&mut self, key: &HostKey) -> Option<Http1Sender> {
        let idle = self.idle_http1.get_mut(key)?;
        let sender = idle.pop()?;
        if idle.is_empty() {
            self.idle_http1.remove(key);
        }
        Some(sender)
    }

    pub fn is_empty(&self) -> bool {
        self.idle_http1.is_empty() && self.shared_http2.is_empty()
    }

    pub fn add_connection(&mut self, key: HostKey, conn: HttpSender) {
        if conn.is_closed() {
            return;
        }
        match conn {
            HttpSender::Http1(sender) => {
                let idle = self.idle_http1.entry(key).or_default();
                if idle.len() < Self::MAX_IDLE_HTTP1_PER_HOST {
                    idle.push(sender);
                }
            }
            HttpSender::Http2(sender) => {
                self.shared_http2.insert(key, sender);
            }
        }
    }

    pub(super) fn prune_closed(&mut self, key: &HostKey) {
        if self
            .shared_http2
            .get(key)
            .is_some_and(Http2Sender::is_closed)
        {
            self.shared_http2.remove(key);
        }
        if let Some(idle) = self.idle_http1.get_mut(key) {
            idle.retain(|sender| !sender.is_closed());
            if idle.is_empty() {
                self.idle_http1.remove(key);
            }
        }
    }

    pub fn remove_connection(&mut self, key: &HostKey) {
        if self.shared_http2.remove(key).is_none() {
            self.take_idle_http1(key);
        }
    }

    pub fn clear(&mut self) {
        self.idle_http1.clear();
        self.shared_http2.clear();
    }
}
