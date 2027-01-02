//! Network processing module, providing HTTP communication, cache, and cookie management.

pub mod cache;
pub mod config;
pub mod cookie_store;
mod core;
pub mod error;
pub mod sender_pool;

pub use cache::Cache;
pub use config::NetworkConfig;
pub use cookie_store::CookieStore;
pub use core::{AsyncNetworkCore, Response, SharedNetState, StatusCode};
pub use error::NetworkError;
pub use hyper::http::Request;
use ipc_channel::IpcError;
pub use sender_pool::HostKey;
pub use sender_pool::{HttpSender, SenderPool};

use serde::{Deserialize, Serialize};

use crate::ParentChannels;
use core::{NetworkClient, network_runtime};
use ipc_channel::ipc::{IpcOneShotServer, IpcReceiver, IpcSender};
use std::sync::Arc;
use std::{env, io, process};
use tokio::{sync::mpsc, task::JoinSet};

#[derive(Deserialize, Serialize)]
pub enum NetworkCommand {
    Fetch {
        request: NetworkRequest,
        msg_id: usize,
    },
    /// A blocking fetch from a worker thread; the reply goes to its own channel.
    FetchSync {
        request: NetworkRequest,
        reply: IpcSender<NetworkMessage>,
    },
    SetConfig(NetworkConfig),
    ClearCache,
}

/// Serializable HTTP request passed to the network process.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NetworkRequest {
    pub url: String,
    /// The browser has authorized session cookies for this origin. Never
    /// forward this permission to a different origin during a redirect.
    #[serde(default)]
    pub use_cookies: bool,
    pub method: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl NetworkRequest {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            use_cookies: false,
            method: "GET".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
pub struct NetworkMessage {
    pub msg_id: usize,
    pub response: Result<Response, NetworkError>,
}

pub struct NetworkCore {
    cmd_tx: Arc<IpcSender<NetworkCommand>>,
    msg_rx: IpcReceiver<NetworkMessage>, // UI スレッド用
}

/// A thread-safe handle for blocking fetches from worker threads.
///
/// Each call creates its own reply channel, so concurrent callers never
/// compete for the UI thread's response stream.
#[derive(Clone)]
pub struct NetworkFetcher {
    cmd_tx: Arc<IpcSender<NetworkCommand>>,
}

impl NetworkFetcher {
    pub fn fetch_blocking(&self, request: NetworkRequest) -> Result<Response, NetworkError> {
        let (reply, rx) = match ipc_channel::ipc::channel::<NetworkMessage>() {
            Ok(pair) => pair,
            Err(_) => return Err(NetworkError::Disconnected),
        };
        if self
            .cmd_tx
            .send(NetworkCommand::FetchSync { request, reply })
            .is_err()
        {
            return Err(NetworkError::Disconnected);
        }
        match rx.recv() {
            Ok(NetworkMessage { response, .. }) => response,
            Err(_) => Err(NetworkError::Disconnected),
        }
    }
}

impl Default for NetworkCore {
    fn default() -> Self {
        Self::new().unwrap()
    }
}

impl NetworkCore {
    /// Connect a headless test to the same IPC interface without spawning the
    /// Rust test executable as a browser subprocess.
    #[cfg(test)]
    pub(crate) fn test_channels() -> (Self, IpcReceiver<NetworkCommand>, IpcSender<NetworkMessage>)
    {
        let (cmd_tx, cmd_rx) = ipc_channel::ipc::channel().unwrap();
        let (msg_tx, msg_rx) = ipc_channel::ipc::channel().unwrap();
        (
            Self {
                cmd_tx: Arc::new(cmd_tx),
                msg_rx,
            },
            cmd_rx,
            msg_tx,
        )
    }

    pub fn new() -> Result<Self, io::Error> {
        let (server, server_name) =
            IpcOneShotServer::<ParentChannels<NetworkCommand, NetworkMessage>>::new()?;

        process::Command::new(env::current_exe()?)
            .arg("--child")
            .arg(&server_name)
            .arg("--type=network")
            .spawn()?;

        let (_, channels) = server.accept().unwrap();

        Ok(Self {
            cmd_tx: Arc::new(channels.cmd_tx),
            msg_rx: channels.msg_rx,
        })
    }

    /// Creates a thread-safe handle for one-shot blocking fetches.
    pub fn fetcher(&self) -> NetworkFetcher {
        NetworkFetcher {
            cmd_tx: Arc::clone(&self.cmd_tx),
        }
    }

    pub fn set_network_config(&self, cfg: NetworkConfig) {
        let _ = self.cmd_tx.send(NetworkCommand::SetConfig(cfg));
    }

    /// Clears all cached responses in the network process.
    pub fn clear_cache(&self) {
        let _ = self.cmd_tx.send(NetworkCommand::ClearCache);
    }

    /// 非同期送信のみ。結果は try_receive で取得
    pub fn fetch_async(&self, url: String, msg_id: usize) {
        self.fetch_request_async(NetworkRequest::get(url), msg_id);
    }

    pub fn fetch_request_async(&self, request: NetworkRequest, msg_id: usize) {
        let _ = self.cmd_tx.send(NetworkCommand::Fetch { request, msg_id });
    }

    /// UIスレッドから呼ぶ: 完了しているメッセージを取り込む
    pub fn try_receive(&self) -> Vec<NetworkMessage> {
        let mut msgs = Vec::new();
        while let Ok(msg) = self.msg_rx.try_recv() {
            log::info!(
                target: "network",
                "return message for msg_id={}",
                msg.msg_id
            );
            msgs.push(msg);
        }
        msgs
    }

    pub fn fetch_blocking(&self, url: &str) -> Result<Response, NetworkError> {
        self.fetch_async(url.to_string(), 0);
        loop {
            if let Some(v) = self.try_receive().into_iter().next() {
                return v.response;
            }
            std::thread::yield_now();
        }
    }
}

// Buffer a limited number of requests and complete response bodies even when
// the configured connection limit is high.
const MAX_QUEUED_FETCHES: usize = 64;
const MAX_ACTIVE_FETCHES: usize = 16;

/// Both UI and worker requests share a dispatcher and connection pool.
/// Workers receive the result on their own one-shot IPC channel.
enum FetchJob {
    Async {
        request: NetworkRequest,
        msg_id: usize,
    },
    Sync {
        request: NetworkRequest,
        reply: IpcSender<NetworkMessage>,
    },
}

async fn dispatch_fetches(
    shared: Arc<SharedNetState>,
    mut requests: mpsc::Receiver<FetchJob>,
    tx: IpcSender<NetworkMessage>,
) {
    let client = NetworkClient::new(Arc::clone(&shared));
    let mut active = JoinSet::new();
    while let Some(job) = requests.recv().await {
        while active.len() >= shared.max_connections().clamp(1, MAX_ACTIVE_FETCHES) {
            if let Some(Err(error)) = active.join_next().await {
                log::error!(target: "network", "fetch task failed: {error}");
            }
        }
        let client = client.clone();
        let (request, msg_id, reply) = match job {
            FetchJob::Async { request, msg_id } => (request, msg_id, tx.clone()),
            FetchJob::Sync { request, reply } => (request, 0, reply),
        };
        active.spawn(async move {
            let started = std::time::Instant::now();
            let response = client.fetch_request(&request).await;
            match &response {
                Ok(res) => log::info!(
                    target: "network",
                    "fetch completed: msg_id={msg_id} url={} status={} body={}B took={:?}",
                    res.url, res.status.as_u16(), res.body.len(), started.elapsed(),
                ),
                Err(err) => log::warn!(
                    target: "network",
                    "fetch failed: msg_id={msg_id} error={err} took={:?}", started.elapsed(),
                ),
            }
            // IPC can block. Keep the fetch slot until delivery finishes so
            // completed response bodies cannot pile up.
            let _ = tokio::task::spawn_blocking(move || {
                let _ = reply.send(NetworkMessage { msg_id, response });
            })
            .await;
        });
    }
    active.shutdown().await;
}

/// Keep synchronous IPC reads off the runtime that drives all connections.
pub fn network_main(rx: IpcReceiver<NetworkCommand>, tx: IpcSender<NetworkMessage>) -> ! {
    let shared = Arc::new(SharedNetState::new());
    let (requests, pending) = mpsc::channel(MAX_QUEUED_FETCHES);
    let state = Arc::clone(&shared);
    std::thread::spawn(move || {
        network_runtime().block_on(dispatch_fetches(state, pending, tx));
    });

    loop {
        match rx.recv() {
            Ok(NetworkCommand::SetConfig(cfg)) => shared.set_network_config(cfg),
            Ok(NetworkCommand::ClearCache) => shared.clear_cache(),
            Ok(NetworkCommand::Fetch { request, msg_id }) => {
                requests
                    .blocking_send(FetchJob::Async { request, msg_id })
                    .expect("network dispatcher stopped");
            }
            Ok(NetworkCommand::FetchSync { request, reply }) => {
                requests
                    .blocking_send(FetchJob::Sync { request, reply })
                    .expect("network dispatcher stopped");
            }
            Err(IpcError::Disconnected) => process::exit(0),
            Err(error) => panic!("IPC channel unexpectedly closed: {error}"),
        }
    }
}
