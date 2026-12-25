//! HTTP Sender Pool.
//! HTTP/1 と HTTP/2 の Sender を統一的に管理できるプール。

use http_body_util::Full;
use hyper::{
    body::Bytes,
    client::conn::{http1, http2},
};
use std::collections::HashMap;

#[derive(Hash, Eq, PartialEq, Clone, Debug)]
pub struct HostKey {
    pub scheme: hyper::http::uri::Scheme,
    pub host: String,
    pub port: u16,
}

/// HTTP/1 と HTTP/2 の Sender を統一的に扱う型
pub enum HttpSender {
    Http1(http1::SendRequest<Full<Bytes>>),
    Http2(http2::SendRequest<Full<Bytes>>),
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

pub struct SenderPool {
    pool: HashMap<HostKey, Vec<HttpSender>>,
    max_connections_per_host: usize,
}

impl Default for SenderPool {
    fn default() -> Self {
        Self::new()
    }
}

impl SenderPool {
    pub fn new() -> Self {
        Self {
            pool: HashMap::new(),
            max_connections_per_host: 6,
        }
    }

    pub fn get_connection(&mut self, key: &HostKey) -> Option<HttpSender> {
        self.prune_closed(key);
        self.pool.get_mut(key)?.pop()
    }

    /// Returns whether no connections are currently pooled.
    pub fn is_empty(&self) -> bool {
        self.pool.values().all(Vec::is_empty)
    }

    pub fn add_connection(&mut self, key: HostKey, conn: HttpSender) {
        // A short response can finish after its connection driver has exited.
        if conn.is_closed() {
            return;
        }
        let entry = self.pool.entry(key).or_default();
        if entry.len() < self.max_connections_per_host {
            entry.push(conn);
        }
    }

    pub(super) fn prune_closed(&mut self, key: &HostKey) {
        if let Some(conns) = self.pool.get_mut(key) {
            conns.retain(|conn| !conn.is_closed());
            if conns.is_empty() {
                self.pool.remove(key);
            }
        }
    }

    pub fn remove_connection(&mut self, key: &HostKey) {
        if let Some(conns) = self.pool.get_mut(key) {
            conns.pop();
            if conns.is_empty() {
                self.pool.remove(key);
            }
        }
    }

    pub fn clear(&mut self) {
        self.pool.clear();
    }
}
