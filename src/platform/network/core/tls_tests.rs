//! Exercise actual ALPN and wire protocols with a private loopback trust store.
use super::*;
use crate::platform::network::{FetchJob, NetworkMessage, dispatch_fetches};
use rustls::{
    ServerConfig,
    pki_types::{PrivateKeyDer, pem::PemObject},
};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::{TlsAcceptor, server::TlsStream};

const IDENTITY: &[u8] = include_bytes!("loopback-test.pem");

fn test_state() -> Arc<SharedNetState> {
    let mut roots = RootCertStore::empty();
    roots
        .add(CertificateDer::from_pem_slice(IDENTITY).unwrap())
        .unwrap();
    Arc::new(SharedNetState::with_roots(roots))
}

fn run(test: impl AsyncFnOnce(&AsyncNetworkCore)) {
    let core = AsyncNetworkCore::new(test_state());
    core.rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(5), test(&core))
            .await
            .unwrap();
    });
}

struct Dispatcher {
    requests: tokio::sync::mpsc::Sender<FetchJob>,
    messages: ipc_channel::ipc::IpcReceiver<NetworkMessage>,
}

impl Dispatcher {
    fn new(state: Arc<SharedNetState>) -> Self {
        let (requests, pending) = tokio::sync::mpsc::channel(8);
        let (tx, messages) = ipc_channel::ipc::channel().unwrap();
        tokio::spawn(dispatch_fetches(state, pending, tx));
        Self { requests, messages }
    }

    async fn get(&self, url: String, id: usize) {
        self.requests
            .send(FetchJob::Async {
                request: NetworkRequest::get(url),
                msg_id: id,
            })
            .await
            .unwrap();
    }

    async fn receive(&self) -> NetworkMessage {
        Self::receive_from(&self.messages).await
    }

    async fn receive_from(
        messages: &ipc_channel::ipc::IpcReceiver<NetworkMessage>,
    ) -> NetworkMessage {
        loop {
            if let Ok(message) = messages.try_recv() {
                return message;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
}

#[test]
fn dispatcher_delivers_fast_http1_response_while_first_request_is_pending() {
    run(async |_| {
        let dispatcher = Dispatcher::new(test_state());
        let server = Server::new(&[b"http/1.1"]).await;
        dispatcher.get(server.url("/slow"), 1).await;
        let mut slow = server.accept(Some(b"http/1.1")).await;
        slow.read_u8().await.unwrap();

        dispatcher.get(server.url("/fast"), 2).await;
        let mut fast = server.accept(Some(b"http/1.1")).await;
        fast.read_u8().await.unwrap();
        let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        fast.write_all(reply).await.unwrap();
        let first = dispatcher.receive().await;
        assert_eq!(first.msg_id, 2);
        assert_eq!(first.response.unwrap().body, b"ok");

        slow.write_all(reply).await.unwrap();
        let last = dispatcher.receive().await;
        assert_eq!(last.msg_id, 1);
        assert_eq!(last.response.unwrap().body, b"ok");
    });
}

#[test]
fn worker_shares_pending_ui_connection_and_receives_a_private_reply() {
    run(async |_| {
        let dispatcher = Dispatcher::new(test_state());
        let server = Server::new(&[b"h2"]).await;
        dispatcher.get(server.url("/slow"), 1).await;
        let socket = server.accept(Some(b"h2")).await;
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let (request, slow) = connection.accept().await.unwrap().unwrap();
        assert_eq!(request.uri().path(), "/slow");

        let (worker_reply, worker_messages) = ipc_channel::ipc::channel().unwrap();
        dispatcher
            .requests
            .send(FetchJob::Sync {
                request: NetworkRequest::get(server.url("/fast")),
                reply: worker_reply,
            })
            .await
            .unwrap();
        let (request, fast) = connection.accept().await.unwrap().unwrap();
        assert_eq!(request.uri().path(), "/fast");
        tokio::spawn(async move { while connection.accept().await.is_some() {} });
        reply(fast, b"fast");
        let first = Dispatcher::receive_from(&worker_messages).await;
        assert_eq!(first.msg_id, 0);
        assert_eq!(first.response.unwrap().body, b"fast");

        reply(slow, b"slow");
        let last = dispatcher.receive().await;
        assert_eq!(last.msg_id, 1);
        assert_eq!(last.response.unwrap().body, b"slow");
    });
}

#[test]
fn concurrent_cold_fetches_negotiate_once_and_share_the_same_socket() {
    run(async |_| {
        let dispatcher = Dispatcher::new(test_state());
        let server = Server::new(&[b"h2"]).await;
        for id in 1..=6 {
            dispatcher.get(server.url(&format!("/{id}")), id).await;
        }
        // Accept exactly one transport. A second handshake would stall here.
        let socket = server.accept(Some(b"h2")).await;
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let mut streams = Vec::new();
        for _ in 0..6 {
            let (_, respond) = connection.accept().await.unwrap().unwrap();
            streams.push(respond);
        }
        for stream in streams {
            reply(stream, b"ok");
        }
        tokio::spawn(async move { while connection.accept().await.is_some() {} });
        let mut ids = Vec::new();
        for _ in 0..6 {
            let message = dispatcher.receive().await;
            assert_eq!(message.response.unwrap().body, b"ok");
            ids.push(message.msg_id);
        }
        ids.sort_unstable();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6]);
    });
}

#[test]
fn cancelled_tls_handshake_allows_a_waiter_to_open_a_connection() {
    run(async |core| {
        let server = Server::new(&[b"h2"]).await;
        let fetch = |path| {
            let client = core.client.clone();
            let request = NetworkRequest::get(server.url(path));
            tokio::spawn(async move { client.fetch_request(&request).await })
        };
        let first = fetch("/cancel");
        let (_stalled, _) = server.listener.accept().await.unwrap();
        let second = fetch("/second");
        tokio::task::yield_now().await;
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());

        let socket = server.accept(Some(b"h2")).await;
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let (request, respond) = connection.accept().await.unwrap().unwrap();
        assert_eq!(request.uri().path(), "/second");
        reply(respond, b"second");
        tokio::spawn(async move { while connection.accept().await.is_some() {} });
        assert_eq!(second.await.unwrap().unwrap().body, b"second");
    });
}

#[test]
fn enabling_verification_uses_a_fresh_tls_connection_and_response() {
    run(async |core| {
        let server = Server::new(&[b"h2"]).await;
        let request = NetworkRequest::get(server.url("/same"));
        let task = tokio::spawn(async move {
            for body in [b"unverified".as_slice(), b"verified"] {
                let socket = server.accept(Some(b"h2")).await;
                let mut connection = h2::server::handshake(socket).await.unwrap();
                let (_, respond) = connection.accept().await.unwrap().unwrap();
                reply(respond, body);
                tokio::spawn(async move { while connection.accept().await.is_some() {} });
            }
        });
        let state = &core.client.inner;
        state.set_network_config(NetworkConfig {
            verify_tls: false,
            ..Default::default()
        });
        assert_eq!(
            core.fetch_request(&request).await.unwrap().body,
            b"unverified"
        );
        state.set_network_config(NetworkConfig::default());
        assert_eq!(
            core.fetch_request(&request).await.unwrap().body,
            b"verified"
        );
        task.await.unwrap();
    });
}

#[test]
fn goaway_moves_new_requests_to_a_fresh_socket_while_old_streams_finish() {
    run(async |_| {
        let dispatcher = Dispatcher::new(test_state());
        let server = Server::new(&[b"h2"]).await;
        dispatcher.get(server.url("/old"), 1).await;
        let socket = server.accept(Some(b"h2")).await;
        let mut old = h2::server::handshake(socket).await.unwrap();
        let (_, delayed) = old.accept().await.unwrap().unwrap();
        let mut ping = old.ping_pong().unwrap();
        old.graceful_shutdown();
        tokio::spawn(async move { while old.accept().await.is_some() {} });
        // A round trip ensures the client has processed the GOAWAY.
        tokio::time::timeout(Duration::from_secs(2), ping.ping(h2::Ping::opaque()))
            .await
            .expect("GOAWAY round trip")
            .unwrap();

        dispatcher.get(server.url("/new"), 2).await;
        let socket = tokio::time::timeout(Duration::from_secs(2), server.accept(Some(b"h2")))
            .await
            .expect("new connection after GOAWAY");
        let mut new = h2::server::handshake(socket).await.unwrap();
        let (request, respond) = new.accept().await.unwrap().unwrap();
        assert_eq!(request.uri().path(), "/new");
        reply(respond, b"new");
        tokio::spawn(async move { while new.accept().await.is_some() {} });
        let first = dispatcher.receive().await;
        assert_eq!(first.msg_id, 2);
        assert_eq!(first.response.unwrap().body, b"new");

        reply(delayed, b"old");
        let last = dispatcher.receive().await;
        assert_eq!(last.msg_id, 1);
        assert_eq!(last.response.unwrap().body, b"old");
    });
}

#[test]
fn reset_post_is_not_replayed_and_other_streams_still_work() {
    run(async |core| {
        let server = Server::new(&[b"h2"]).await;
        let url = server.url("/submit");
        let next = server.url("/next");
        let task = tokio::spawn(async move {
            let socket = server.accept(Some(b"h2")).await;
            let mut connection = h2::server::handshake(socket).await.unwrap();
            let (post, mut respond) = connection.accept().await.unwrap().unwrap();
            assert_eq!(post.method(), Method::POST);
            respond.send_reset(h2::Reason::CANCEL);
            let (get, respond) = connection.accept().await.unwrap().unwrap();
            assert_eq!(get.method(), Method::GET);
            assert_eq!(get.uri().path(), "/next");
            reply(respond, b"next");
            tokio::spawn(async move { while connection.accept().await.is_some() {} });
        });
        let post = NetworkRequest {
            method: "POST".into(),
            body: b"submit once".to_vec(),
            ..NetworkRequest::get(url)
        };
        assert!(matches!(
            core.fetch_request(&post).await,
            Err(NetworkError::HttpRequestFailed)
        ));
        let next = core.fetch_request(&NetworkRequest::get(next)).await;
        task.await.unwrap();
        assert_eq!(next.unwrap().body, b"next");
    });
}

#[test]
fn connection_timeout_includes_a_stalled_tls_handshake() {
    run(async |core| {
        let server = Server::new(&[b"h2"]).await;
        core.client.inner.set_network_config(NetworkConfig {
            connect_timeout: Duration::from_millis(200),
            ..Default::default()
        });
        // TCP succeeds, but the server never completes TLS.
        let result = core
            .fetch_request(&NetworkRequest::get(server.url("/")))
            .await;
        assert!(matches!(result, Err(NetworkError::Timeout)));
    });
}

#[test]
fn a_stream_timeout_does_not_cancel_another_request_on_the_socket() {
    run(async |_| {
        let state = test_state();
        let dispatcher = Dispatcher::new(Arc::clone(&state));
        let server = Server::new(&[b"h2"]).await;
        dispatcher.get(server.url("/long"), 1).await;
        let socket = server.accept(Some(b"h2")).await;
        let mut connection = h2::server::handshake(socket).await.unwrap();
        let (_, long) = connection.accept().await.unwrap().unwrap();

        state.set_network_config(NetworkConfig {
            read_timeout: Duration::from_millis(250),
            ..Default::default()
        });
        dispatcher.get(server.url("/short"), 2).await;
        let (_, _short) = connection.accept().await.unwrap().unwrap();
        tokio::spawn(async move { while connection.accept().await.is_some() {} });
        let timed_out = dispatcher.receive().await;
        assert_eq!(timed_out.msg_id, 2);
        assert!(matches!(timed_out.response, Err(NetworkError::Timeout)));

        reply(long, b"done");
        let completed = dispatcher.receive().await;
        assert_eq!(completed.msg_id, 1);
        assert_eq!(completed.response.unwrap().body, b"done");
    });
}

struct Server {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl Server {
    async fn new(protocols: &[&[u8]]) -> Self {
        let mut config = ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from_pem_slice(IDENTITY).unwrap()],
            PrivateKeyDer::from_pem_slice(IDENTITY).unwrap(),
        )
        .unwrap();
        config.alpn_protocols = protocols.iter().map(|p| p.to_vec()).collect();
        Self {
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            acceptor: TlsAcceptor::from(Arc::new(config)),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.listener.local_addr().unwrap())
    }

    async fn accept(&self, expected: Option<&[u8]>) -> TlsStream<TcpStream> {
        let (tcp, _) = self.listener.accept().await.unwrap();
        let stream = self.acceptor.accept(tcp).await.unwrap();
        assert_eq!(stream.get_ref().1.alpn_protocol(), expected);
        stream
    }
}

fn reply(mut stream: h2::server::SendResponse<Bytes>, body: &'static [u8]) {
    stream
        .send_response(hyper::Response::new(()), false)
        .unwrap()
        .send_data(Bytes::from_static(body), true)
        .unwrap();
}

#[test]
fn negotiates_h2_and_sends_only_valid_request_headers() {
    run(async |core| {
        let server = Server::new(&[b"h2"]).await;
        let url = server.url("/submit?value=1");
        let task = tokio::spawn(async move {
            let socket = server.accept(Some(b"h2")).await;
            let mut connection = h2::server::handshake(socket).await.unwrap();
            let (request, respond) = connection.accept().await.unwrap().unwrap();
            // Keep driving the connection while collecting DATA and flushing the reply.
            tokio::spawn(async move { while connection.accept().await.is_some() {} });
            assert_eq!(request.uri().to_string(), server.url("/submit?value=1"));
            assert_eq!(request.method(), Method::POST);
            for name in [
                "connection",
                "x-hop",
                "keep-alive",
                "proxy-connection",
                "transfer-encoding",
                "upgrade",
                "host",
            ] {
                assert!(!request.headers().contains_key(name), "{name}");
            }
            assert_eq!(request.headers().get_all("te").iter().count(), 1);
            assert_eq!(request.headers()["te"], "trailers");
            let mut body = request.into_body();
            assert_eq!(body.data().await.unwrap().unwrap(), "hello");
            reply(respond, b"ok");
        });
        let result = core
            .fetch_request(&NetworkRequest {
                method: "POST".into(),
                headers: [
                    ("Connection", "X-Hop"),
                    ("X-Hop", "omit"),
                    ("Keep-Alive", "timeout=5"),
                    ("Proxy-Connection", "keep-alive"),
                    ("Transfer-Encoding", "chunked"),
                    ("Upgrade", "h2c"),
                    ("Host", "ignored.test"),
                    ("TE", "Trailers"),
                    ("te", "gzip"),
                ]
                .map(|(k, v)| (k.into(), v.into()))
                .to_vec(),
                body: b"hello".to_vec(),
                ..NetworkRequest::get(url)
            })
            .await;
        task.await.unwrap();
        assert_eq!(result.unwrap().body, b"ok");
    });
}

#[test]
fn falls_back_to_http1_with_or_without_alpn() {
    run(async |core| {
        for protocol in [Some(b"http/1.1".as_slice()), None] {
            let server = Server::new(protocol.as_slice()).await;
            let url = server.url("/page");
            let task = tokio::spawn(async move {
                let mut socket = server.accept(protocol).await;
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                assert!(request.starts_with(b"GET /page HTTP/1.1\r\n"));
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await
                    .unwrap();
                socket.shutdown().await.unwrap();
            });
            let result = core.fetch_request(&NetworkRequest::get(url)).await;
            task.await.unwrap();
            assert_eq!(result.unwrap().body, b"ok");
        }
    });
}
