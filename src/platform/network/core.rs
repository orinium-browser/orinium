//! ネットワークコア
//! HTTP通信とレスポンス処理を担当する。

use super::sender_pool::Checkout;
use super::{HostKey, HttpSender, NetworkConfig, NetworkError, NetworkRequest, SenderPool};

use brotli_decompressor::Decompressor as BrotliDecompressor;
use flate2::read::{DeflateDecoder as RawDeflateDecoder, GzDecoder, ZlibDecoder};
use http_body_util::{BodyExt, Full};
use hyper::{
    Method, Request, Uri,
    body::{Bytes, Incoming},
    client::conn,
    http::uri::Scheme,
};
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::{
    ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::CryptoProvider,
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use rustls_native_certs::load_native_certs;
use serde::{Deserialize, Serialize};
use std::io::Read as _;
use std::sync::{Arc, RwLock};
use tokio::{net::TcpStream, runtime::Runtime};
use tokio_rustls::TlsConnector;

#[cfg(test)]
mod tls_tests;

/// Upper bound on a decoded response body (before or after decompression),
/// guarding against memory exhaustion from oversized or decompression-bomb
/// responses.
const MAX_RESPONSE_BODY_BYTES: usize = 64 * 1024 * 1024;

/// Owns a runtime for synchronous callers such as headless examples and tests.
pub struct AsyncNetworkCore {
    rt: Runtime,
    client: NetworkClient,
}

/// Clones share connections only within the runtime driving their IO.
#[derive(Clone)]
pub(super) struct NetworkClient {
    inner: Arc<SharedNetState>,
    sender_pool: Arc<RwLock<SenderPool>>,
    insecure_pool: Arc<RwLock<SenderPool>>,
}

/// A request uses one configuration snapshot, including during DNS and TLS.
/// Connections negotiated with verification disabled never enter the normal pool.
struct Transport<'a> {
    config: &'a NetworkConfig,
    tls_config: &'a Arc<ClientConfig>,
    sender_pool: &'a Arc<RwLock<SenderPool>>,
}

pub(super) fn network_runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build network runtime")
}

impl AsyncNetworkCore {
    pub fn new(inner: Arc<SharedNetState>) -> Self {
        Self {
            rt: network_runtime(),
            client: NetworkClient::new(inner),
        }
    }

    pub fn fetch_request_blocking(
        &self,
        request: &NetworkRequest,
    ) -> Result<Response, NetworkError> {
        self.rt.block_on(self.fetch_request(request))
    }

    pub async fn fetch_request(&self, request: &NetworkRequest) -> Result<Response, NetworkError> {
        self.client.fetch_request(request).await
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct StatusCode(pub u16);

impl From<hyper::StatusCode> for StatusCode {
    fn from(value: hyper::StatusCode) -> Self {
        Self(value.as_u16())
    }
}

impl StatusCode {
    pub fn as_u16(&self) -> u16 {
        self.0
    }

    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.0)
    }

    pub fn is_redirection(&self) -> bool {
        (300..400).contains(&self.0)
    }

    pub fn canonical_reason(&self) -> Option<&'static str> {
        let hyper_code: hyper::StatusCode = self.as_u16().try_into().ok()?;
        hyper_code.canonical_reason()
    }
}

/// HTTP response
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Response {
    pub url: String,
    pub status: StatusCode,
    pub reason_phrase: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// TLS, cookies, cache and config shared by the IPC loop and network tasks.
pub struct SharedNetState {
    tls_config: Arc<ClientConfig>,
    insecure_tls_config: Arc<ClientConfig>,
    network_config: RwLock<Arc<NetworkConfig>>,
    cache: super::Cache,
    cookies: super::CookieStore,
}

impl SharedNetState {
    pub fn new() -> Self {
        let mut roots = RootCertStore::empty();
        for cert in load_native_certs().certs {
            let _ = roots.add(cert);
        }
        Self::with_roots(roots)
    }

    fn with_roots(roots: RootCertStore) -> Self {
        Self {
            tls_config: Arc::new(Self::build_tls_config(Some(roots))),
            insecure_tls_config: Arc::new(Self::build_tls_config(None)),
            network_config: RwLock::new(Arc::new(NetworkConfig::default())),
            cache: super::Cache::new(),
            cookies: super::CookieStore::new(),
        }
    }

    pub fn set_network_config(&self, config: NetworkConfig) {
        let mut active = self.network_config.write().unwrap();
        self.cache.set_enabled(config.enable_cache);
        if !config.enable_cookies || !config.verify_tls {
            self.cookies.clear();
        }
        *active = Arc::new(config);
    }

    pub(super) fn max_connections(&self) -> usize {
        self.network_config.read().unwrap().max_connections
    }

    /// Removes all cached responses.
    pub fn clear_cache(&self) {
        self.cache.clear();
    }

    fn build_tls_config(roots: Option<RootCertStore>) -> ClientConfig {
        let provider = CryptoProvider::get_default()
            .map(Arc::clone)
            .unwrap_or_else(|| Arc::new(rustls::crypto::aws_lc_rs::default_provider()));
        let mut config = if let Some(roots) = roots {
            ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_safe_default_protocol_versions()
                .expect("rustls default protocol versions must be usable")
                .with_root_certificates(roots)
                .with_no_client_auth()
        } else {
            ClientConfig::builder_with_provider(Arc::clone(&provider))
                .with_safe_default_protocol_versions()
                .expect("rustls default protocol versions must be usable")
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(SkipServerVerification(Arc::clone(
                    &provider,
                ))))
                .with_no_client_auth()
        };

        config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        config
    }
}

impl Default for SharedNetState {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkClient {
    pub(super) fn new(inner: Arc<SharedNetState>) -> Self {
        Self {
            inner,
            sender_pool: Arc::new(RwLock::new(SenderPool::new())),
            insecure_pool: Arc::new(RwLock::new(SenderPool::new())),
        }
    }

    fn transport<'a>(&'a self, config: &'a NetworkConfig) -> Transport<'a> {
        let (tls_config, sender_pool) = if config.verify_tls {
            (&self.inner.tls_config, &self.sender_pool)
        } else {
            (&self.inner.insecure_tls_config, &self.insecure_pool)
        };
        Transport {
            config,
            tls_config,
            sender_pool,
        }
    }

    pub(super) async fn fetch_request(
        &self,
        request: &NetworkRequest,
    ) -> Result<Response, NetworkError> {
        let mut current: Uri = request.url.parse().map_err(|_| NetworkError::InvalidUri)?;
        let mut method = Method::from_bytes(request.method.as_bytes())
            .map_err(|_| NetworkError::HttpRequestFailed)?;
        let mut body = request.body.clone();
        let mut headers = request.headers.clone();
        let mut use_cookies = request.use_cookies;
        let mut redirects = 0usize;

        loop {
            let config = self.inner.network_config.read().unwrap().clone();
            let cookie_url = if use_cookies && config.enable_cookies && config.verify_tls {
                url::Url::parse(&current.to_string()).ok()
            } else {
                None
            };
            let mut outgoing = headers.clone();
            if let Some(url) = &cookie_url
                && let Some(value) = self.inner.cookies.get_cookie_header(url)
            {
                outgoing.push(("Cookie".into(), value));
            }
            // Keep session identifiers and personalized bodies out of the shared cache.
            let cacheable = method == Method::GET
                && (config.verify_tls || current.scheme() != Some(&Scheme::HTTPS))
                && !outgoing.iter().any(|(name, _)| {
                    name.eq_ignore_ascii_case("cookie")
                        || name.eq_ignore_ascii_case("authorization")
                });
            let cache_headers = effective_cache_headers(&outgoing, &config.user_agent);
            if cacheable
                && let Some(cached) = self
                    .inner
                    .cache
                    .get_for_request(&current.to_string(), &cache_headers)
            {
                log::info!("NetworkCache: hit for url={}", current);
                return Ok(cached);
            }

            let resp = tokio::time::timeout(
                config.read_timeout,
                self.transport(&config)
                    .send_request(&current, &method, &outgoing, &body),
            )
            .await
            .map_err(|_| NetworkError::Timeout)??;

            let cookies: Vec<_> = resp
                .headers
                .iter()
                .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
                .map(|(_, value)| value.clone())
                .collect();
            if !cookies.is_empty()
                && let Some(url) = &cookie_url
            {
                let active = self.inner.network_config.read().unwrap();
                if Arc::ptr_eq(&active, &config) {
                    self.inner.cookies.set_cookies(url, &cookies);
                }
            }
            let status = resp.status.as_u16();
            if config.follow_redirects && matches!(status, 301 | 302 | 303 | 307 | 308) {
                if redirects >= 10 {
                    return Err(NetworkError::TooManyRedirects);
                }

                if let Some(loc) = resp
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                    .map(|(_, v)| v)
                {
                    let next = resolve_redirect(&current, loc)?;
                    let same_origin = strip_origin_bound_headers_on_cross_origin_redirect(
                        &current,
                        &next,
                        &mut headers,
                    );
                    use_cookies &= same_origin;
                    current = next;
                    if (status == 303 && method != Method::GET && method != Method::HEAD)
                        || (matches!(status, 301 | 302) && method == Method::POST)
                    {
                        method = Method::GET;
                        body.clear();
                        headers.retain(|(name, _)| {
                            !matches!(
                                name.to_ascii_lowercase().as_str(),
                                "content-encoding"
                                    | "content-language"
                                    | "content-location"
                                    | "content-type"
                                    | "content-length"
                            )
                        });
                    } else if !same_origin && !body.is_empty() {
                        return Err(NetworkError::CrossOriginBodyRedirect);
                    }
                    redirects += 1;
                    continue;
                }
            }

            if cacheable && cookies.is_empty() && resp.status.is_success() {
                self.inner
                    .cache
                    .set_for_request(&current.to_string(), &resp, &cache_headers);
            }

            return Ok(resp);
        }
    }
}

impl Transport<'_> {
    async fn send_request(
        &self,
        uri: &Uri,
        method: &Method,
        headers: &[(String, String)],
        body: &[u8],
    ) -> Result<Response, NetworkError> {
        let host = uri.host().ok_or(NetworkError::MissingHost)?;
        let scheme = uri.scheme().unwrap_or(&Scheme::HTTP);
        let port = uri
            .port_u16()
            .unwrap_or(if scheme == &Scheme::HTTPS { 443 } else { 80 });

        let key = HostKey {
            scheme: scheme.clone(),
            host: host.to_string(),
            port,
        };

        let mut retried = false;
        loop {
            // Include TLS negotiation and the wait for a shared handshake in
            // each request's own connection budget.
            let mut sender =
                tokio::time::timeout(self.config.connect_timeout, self.get_or_create_sender(&key))
                    .await
                    .map_err(|_| NetworkError::Timeout)??;
            let is_h2 = matches!(sender, HttpSender::Http2(_));
            let req = self.build_request(uri, method, headers, body, is_h2)?;
            let result = match &mut sender {
                HttpSender::Http1(s) => s.try_send_request(req).await,
                HttpSender::Http2(s) => s.try_send_request(req).await,
            };
            let mut response = match result {
                Ok(response) => response,
                // GOAWAY can race with ready(). Only a returned request is
                // guaranteed by hyper to have never reached the wire.
                Err(error) if !retried && error.message().is_some() => {
                    retried = true;
                    continue;
                }
                Err(_) => return Err(NetworkError::HttpRequestFailed),
            };
            let response = Self::collect_response(uri.to_string(), &mut response).await?;
            if !is_h2 {
                self.sender_pool
                    .write()
                    .unwrap()
                    .add_connection(key, sender);
            }
            return Ok(response);
        }
    }

    fn build_request(
        &self,
        uri: &Uri,
        method: &Method,
        headers: &[(String, String)],
        body: &[u8],
        is_h2: bool,
    ) -> Result<Request<Full<Bytes>>, NetworkError> {
        // HTTP/2 derives `:authority` from the request URI (a relative URI is
        // rejected), while HTTP/1.1 wants an origin-form target plus a `Host`
        // header, which hyper refuses to add for us.
        let authority = uri.authority().ok_or(NetworkError::MissingHost)?.as_str();
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let request_uri = if is_h2 {
            format!(
                "{}://{}{}",
                uri.scheme().unwrap_or(&Scheme::HTTP),
                authority,
                uri.path_and_query().map_or("/", |p| p.as_str())
            )
        } else {
            uri.path_and_query().map_or("/", |p| p.as_str()).to_string()
        };
        let mut request = Request::builder()
            .method(method.clone())
            .uri(&request_uri)
            .header("User-Agent", self.config.user_agent.as_str());
        if !is_h2 {
            request = request.header("Host", authority);
        }
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("accept"))
        {
            request = request.header(
                "Accept",
                "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            );
        }
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("accept-language"))
        {
            request = request.header(
                "Accept-Language",
                crate::platform::locale::accept_language_header(),
            );
        }
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("accept-encoding"))
        {
            request = request.header("Accept-Encoding", "gzip, deflate, br");
        }
        for (name, value) in headers {
            // hyper strips connection-specific fields, including names listed in
            // Connection. Keep :authority authoritative and validate every TE
            // value, even when the caller supplied multiple fields.
            if is_h2 && name.eq_ignore_ascii_case("host") {
                continue;
            }
            if is_h2 && name.eq_ignore_ascii_case("te") {
                if value.trim().eq_ignore_ascii_case("trailers") {
                    request = request.header("te", "trailers");
                }
                continue;
            }
            request = request.header(name, value);
        }
        let req = request
            .body(Full::new(Bytes::copy_from_slice(body)))
            .map_err(|_| NetworkError::HttpRequestFailed)?;
        log::debug!(
            target: "network",
            "request {} {} via {} headers={:?}",
            method,
            request_uri,
            if is_h2 { "h2" } else { "http1" },
            req.headers().keys().collect::<Vec<_>>()
        );

        Ok(req)
    }

    async fn collect_response(
        url: String,
        res: &mut hyper::Response<Incoming>,
    ) -> Result<Response, NetworkError> {
        let status = res.status();
        let reason_phrase = status.canonical_reason().unwrap_or("").to_string();

        let headers = res
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
            .collect();

        let mut body = Vec::new();
        while let Some(frame) = res.frame().await {
            let frame = frame.map_err(|_| NetworkError::HttpResponseFailed)?;
            if let Some(chunk) = frame.data_ref() {
                if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BODY_BYTES {
                    return Err(NetworkError::ResponseTooLarge);
                }
                body.extend_from_slice(chunk);
            }
        }

        let content_encoding = res
            .headers()
            .get("content-encoding")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_string());
        let body = if let Some(encoding) = content_encoding {
            // Large compressed responses must not stop the shared IO loop.
            tokio::task::spawn_blocking(move || Self::decode_content(Some(&encoding), body))
                .await
                .map_err(|_| NetworkError::HttpResponseFailed)??
        } else {
            body
        };

        Ok(Response {
            url,
            status: status.into(),
            reason_phrase,
            headers,
            body,
        })
    }

    /// Decodes a response body according to the `Content-Encoding` header value
    /// (e.g. `gzip`, `deflate`, `br`). Unknown or undecodable encodings leave
    /// the body untouched; a decoded body larger than
    /// [`MAX_RESPONSE_BODY_BYTES`] is rejected.
    fn decode_content(encoding: Option<&str>, mut body: Vec<u8>) -> Result<Vec<u8>, NetworkError> {
        let Some(encoding) = encoding else {
            return Ok(body);
        };
        for part in encoding.split(',').map(|s| s.trim().to_ascii_lowercase()) {
            let decoded = match part.as_str() {
                "gzip" | "x-gzip" => Self::read_decompressed(GzDecoder::new(&body[..]))?,
                "deflate" => match Self::read_decompressed(ZlibDecoder::new(&body[..]))? {
                    Some(decoded) => Some(decoded),
                    None => Self::read_decompressed(RawDeflateDecoder::new(&body[..]))?,
                },
                "br" => Self::read_decompressed(BrotliDecompressor::new(&body[..], 1 << 16))?,
                _ => None,
            };
            if let Some(decoded) = decoded {
                body = decoded;
            }
        }
        Ok(body)
    }

    /// Reads a decompression stream to completion.
    ///
    /// Returns `Ok(None)` when the stream cannot be decoded (matching the
    /// previous lenient behavior of leaving the body untouched), and
    /// `Err(ResponseTooLarge)` when the decoded output would exceed
    /// [`MAX_RESPONSE_BODY_BYTES`].
    fn read_decompressed<R: std::io::Read>(reader: R) -> Result<Option<Vec<u8>>, NetworkError> {
        let mut output = Vec::new();
        let mut limited = reader.take(MAX_RESPONSE_BODY_BYTES as u64 + 1);
        match limited.read_to_end(&mut output) {
            Ok(_) if output.len() > MAX_RESPONSE_BODY_BYTES => Err(NetworkError::ResponseTooLarge),
            Ok(_) => Ok(Some(output)),
            Err(_) => Ok(None),
        }
    }

    async fn get_or_create_sender(&self, key: &HostKey) -> Result<HttpSender, NetworkError> {
        loop {
            let mut sender = match SenderPool::checkout(self.sender_pool, key) {
                Checkout::Reuse(sender) => sender,
                Checkout::Connect => return self.create_connection(key).await,
                Checkout::Negotiate(pending) => {
                    let result = self.create_connection(key).await;
                    pending.finish(&result);
                    return result;
                }
                Checkout::Wait(waiter) => match waiter.await {
                    Ok(Ok(Some(sender))) => HttpSender::Http2(sender),
                    Ok(Ok(None)) => return self.create_connection(key).await,
                    Ok(Err(error)) => return Err(error),
                    Err(_) => continue, // The initiating fetch was cancelled.
                },
            };
            // Skip stale pooled connections before constructing the request.
            if sender.ready().await.is_ok() {
                return Ok(sender);
            }
        }
    }

    async fn create_connection(&self, key: &HostKey) -> Result<HttpSender, NetworkError> {
        let addr = format!("{}:{}", key.host, key.port);
        let stream = TcpStream::connect(&addr)
            .await
            .map_err(|_| NetworkError::ConnectionFailed)?;

        if key.scheme == Scheme::HTTPS {
            let tls = TlsConnector::from(Arc::clone(self.tls_config));
            let key = key.clone();
            let domain =
                ServerName::try_from(key.host.clone()).map_err(|_| NetworkError::InvalidDnsName)?;

            let stream = tls
                .connect(domain, stream)
                .await
                .map_err(|_| NetworkError::TlsFailed)?;
            let negotiated_h2 = stream.get_ref().1.alpn_protocol() == Some(b"h2");

            let io = TokioIo::new(stream);
            if negotiated_h2 {
                let (sender, conn) = conn::http2::handshake(TokioExecutor::new(), io)
                    .await
                    .map_err(|_| NetworkError::HttpHandshakeFailed)?;
                // Publish before the first stream starts. A completed stream must
                // never put an old, draining connection back into the pool.
                self.sender_pool
                    .write()
                    .unwrap()
                    .add_connection(key.clone(), HttpSender::Http2(sender.clone()));
                self.spawn_connection_task(conn, key);
                Ok(HttpSender::Http2(sender))
            } else {
                let (sender, conn) = conn::http1::handshake(io)
                    .await
                    .map_err(|_| NetworkError::HttpHandshakeFailed)?;
                self.spawn_connection_task(conn, key);
                Ok(HttpSender::Http1(sender))
            }
        } else {
            let (sender, conn) = conn::http1::handshake(TokioIo::new(stream))
                .await
                .map_err(|_| NetworkError::HttpHandshakeFailed)?;

            self.spawn_connection_task(conn, key.clone());
            Ok(HttpSender::Http1(sender))
        }
    }

    fn spawn_connection_task<F>(&self, conn: F, key: HostKey)
    where
        F: std::future::Future<Output = Result<(), hyper::Error>> + Send + 'static,
    {
        let pool = Arc::clone(self.sender_pool);
        tokio::spawn(async move {
            let _ = conn.await;
            // Another connection to the same host may have completed first.
            pool.write().unwrap().prune_closed(&key);
        });
    }
}

/// A `ServerCertVerifier` that accepts any server certificate (dev/diagnostic
/// mode, used when `verify_tls` is disabled).
#[derive(Debug)]
struct SkipServerVerification(Arc<CryptoProvider>);

impl ServerCertVerifier for SkipServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn resolve_redirect(base: &Uri, location: &str) -> Result<Uri, NetworkError> {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.parse().map_err(|_| NetworkError::InvalidUri);
    }

    let scheme = base.scheme_str().unwrap_or("https");
    let authority = base.authority().ok_or(NetworkError::InvalidUri)?;

    let next = if location.starts_with("//") {
        format!("{scheme}:{location}")
    } else if location.starts_with('/') {
        format!("{scheme}://{}{location}", authority)
    } else {
        let base_path = base.path();
        let prefix = base_path.rsplit_once('/').map_or("", |x| x.0);
        format!("{scheme}://{}{prefix}/{location}", authority)
    };

    next.parse().map_err(|_| NetworkError::InvalidUri)
}

fn uri_origin(uri: &Uri) -> Option<String> {
    let url = url::Url::parse(&uri.to_string()).ok()?;
    Some(url.origin().ascii_serialization())
}

fn is_origin_bound_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "cookie2" | "host"
    )
}

fn strip_origin_bound_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| !is_origin_bound_header(name));
}

fn strip_origin_bound_headers_on_cross_origin_redirect(
    current: &Uri,
    next: &Uri,
    headers: &mut Vec<(String, String)>,
) -> bool {
    let origins_match = matches!(
        (uri_origin(current), uri_origin(next)),
        (Some(current), Some(next)) if current == next
    );
    if !origins_match {
        strip_origin_bound_headers(headers);
    }
    origins_match
}

fn effective_cache_headers(
    request_headers: &[(String, String)],
    user_agent: &str,
) -> Vec<(String, String)> {
    let mut headers = request_headers.to_vec();
    let defaults = [
        ("user-agent", user_agent.to_string()),
        (
            "accept-language",
            crate::platform::locale::accept_language_header(),
        ),
        ("accept-encoding", "gzip, deflate, br".to_string()),
    ];
    for (name, value) in defaults {
        if !headers
            .iter()
            .any(|(header, _)| header.eq_ignore_ascii_case(name))
        {
            headers.push((name.to_string(), value));
        }
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    /// Keep-alive HTTP/1.1 server answering every request with
    /// `ok:<request line>`, so pooled connections stay open across sequential
    /// fetches. Each connection is served until the peer hangs up. Returns
    /// the bound address.
    fn spawn_keep_alive_server(listener: TcpListener) -> String {
        let address = listener.local_addr().unwrap().to_string();
        thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                thread::spawn(move || serve_keep_alive_connection(stream));
            }
        });
        address
    }

    #[test]
    fn redirect_strips_credentials_only_when_origin_changes() {
        let current: Uri = "https://example.test/start".parse().unwrap();
        let same_origin: Uri = "https://example.test:443/next".parse().unwrap();
        let cross_origin: Uri = "https://other.test/next".parse().unwrap();
        let mut headers = vec![
            ("Authorization".to_string(), "Bearer secret".to_string()),
            ("Cookie".to_string(), "session=secret".to_string()),
            ("X-Request".to_string(), "keep".to_string()),
        ];

        strip_origin_bound_headers_on_cross_origin_redirect(&current, &same_origin, &mut headers);
        assert_eq!(headers.len(), 3);
        strip_origin_bound_headers_on_cross_origin_redirect(&current, &cross_origin, &mut headers);
        assert_eq!(headers, [("X-Request".to_string(), "keep".to_string())]);
    }

    #[test]
    fn redirect_never_escalates_scheme_to_file() {
        let base: Uri = "https://example.test/start".parse().unwrap();
        let next = resolve_redirect(&base, "file:///etc/passwd").unwrap();
        assert_eq!(next.scheme_str(), Some("https"));
        assert_eq!(next.authority().unwrap().as_str(), "example.test");
    }

    #[test]
    fn redirect_never_escalates_scheme_to_resource() {
        let base: Uri = "https://example.test/start".parse().unwrap();
        let next = resolve_redirect(&base, "resource:///devtools/index.html").unwrap();
        assert_eq!(next.scheme_str(), Some("https"));
        assert_eq!(next.authority().unwrap().as_str(), "example.test");
    }

    #[test]
    fn redirect_keeps_http_and_https_absolute_locations() {
        let base: Uri = "https://example.test/start".parse().unwrap();
        assert_eq!(
            resolve_redirect(&base, "http://other.test/x")
                .unwrap()
                .scheme_str(),
            Some("http")
        );
        assert_eq!(
            resolve_redirect(&base, "https://other.test/x")
                .unwrap()
                .scheme_str(),
            Some("https")
        );
    }

    fn serve_keep_alive_connection(mut stream: std::net::TcpStream) {
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut buffer = [0_u8; 4096];
        loop {
            let mut request = Vec::new();
            loop {
                let read = match stream.read(&mut buffer) {
                    Ok(0) | Err(_) => return,
                    Ok(read) => read,
                };
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                    break;
                }
            }
            let request_line = String::from_utf8_lossy(&request)
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let body = format!("ok:{request_line}");
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            if stream.write_all(response.as_bytes()).is_err() {
                return;
            }
        }
    }

    #[test]
    fn enable_cache_config_is_applied_to_cache() {
        let state = SharedNetState::new();
        assert!(state.cache.is_enabled());

        state.set_network_config(NetworkConfig {
            enable_cache: false,
            ..NetworkConfig::default()
        });
        assert!(!state.cache.is_enabled());
    }

    #[test]
    fn sends_request_method_headers_and_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            loop {
                let read = stream.read(&mut buffer).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                let Some(header_end) = request.windows(4).position(|bytes| bytes == b"\r\n\r\n")
                else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if request.len() >= header_end + 4 + content_length {
                    break;
                }
            }
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            request
        });

        let core = AsyncNetworkCore::new(Arc::new(SharedNetState::new()));
        let response = core
            .fetch_request_blocking(&NetworkRequest {
                url: format!("http://{address}/submit"),
                use_cookies: false,
                method: "POST".to_string(),
                headers: vec![("X-Orinium-Test".to_string(), "yes".to_string())],
                body: b"hello".to_vec(),
            })
            .unwrap();
        assert_eq!(response.body, b"ok");

        let request = String::from_utf8(server.join().unwrap()).unwrap();
        assert!(request.starts_with("POST /submit HTTP/1.1\r\n"));
        assert!(request.to_ascii_lowercase().contains("x-orinium-test: yes"));
        assert!(request.to_ascii_lowercase().contains("accept-language: "));
        assert!(request.ends_with("\r\n\r\nhello"));
    }

    #[test]
    fn session_requests_bypass_cache_and_disabling_cookies_clears_the_session() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = spawn_keep_alive_server(listener);
        let url = url::Url::parse(&format!("http://{address}/feed")).unwrap();
        let state = Arc::new(SharedNetState::new());
        let core = AsyncNetworkCore::new(Arc::clone(&state));
        state
            .cookies
            .set_cookies(&url, &["sid=fixture; HttpOnly".into()]);
        let mut request = NetworkRequest::get(url.as_str());
        request.use_cookies = true;
        core.fetch_request_blocking(&request).unwrap();
        assert!(state.cache.is_empty());
        state.set_network_config(NetworkConfig {
            enable_cookies: false,
            ..Default::default()
        });
        assert!(state.cookies.get_cookie_header(&url).is_none());
        core.fetch_request_blocking(&request).unwrap();
        assert_eq!(state.cache.len(), 1);
    }

    #[test]
    fn same_worker_fetches_again_after_connection_close() {
        use std::io::{BufRead, BufReader};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            for path in ["page", "script"] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut lines = BufReader::new(&stream).lines();
                assert_eq!(
                    lines.next().unwrap().unwrap(),
                    format!("GET /{path} HTTP/1.1")
                );
                while !lines.next().unwrap().unwrap().is_empty() {}
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{path}",
                    path.len()
                )
                .unwrap();
            }
        });

        let core = AsyncNetworkCore::new(Arc::new(SharedNetState::new()));
        for path in ["page", "script"] {
            let response = core
                .fetch_request_blocking(&NetworkRequest::get(format!("http://{address}/{path}")))
                .unwrap_or_else(|error| panic!("GET /{path} failed: {error:?}"));
            assert_eq!(response.body, path.as_bytes());
        }
        server.join().unwrap();
    }

    #[test]
    fn pooled_connections_are_not_shared_between_runtimes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = spawn_keep_alive_server(listener);

        let shared = Arc::new(SharedNetState::new());
        let core_a = AsyncNetworkCore::new(Arc::clone(&shared));
        let core_b = AsyncNetworkCore::new(shared);

        // Core A fetches and returns its keep-alive connection to its own
        // pool; the connection stays open on A's runtime.
        let first = core_a
            .fetch_request_blocking(&NetworkRequest::get(format!("http://{address}/first")))
            .unwrap();
        assert_eq!(first.body, b"ok:GET /first HTTP/1.1");
        assert!(!core_a.client.sender_pool.read().unwrap().is_empty());

        // Core B must open its own connection for the same host instead of
        // checking out the sender parked on A's idle runtime, where nobody
        // would ever poll it.
        assert!(
            core_b.client.sender_pool.read().unwrap().is_empty(),
            "A's pooled connection must not be visible to another runtime"
        );
        let second = core_b
            .fetch_request_blocking(&NetworkRequest::get(format!("http://{address}/second")))
            .unwrap();
        assert_eq!(second.body, b"ok:GET /second HTTP/1.1");

        // A still reuses its own pooled connection.
        let third = core_a
            .fetch_request_blocking(&NetworkRequest::get(format!("http://{address}/third")))
            .unwrap();
        assert_eq!(third.body, b"ok:GET /third HTTP/1.1");
    }

    #[test]
    fn decode_content_gzip_round_trips() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write as _;

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(b"hello world").unwrap();
        let compressed = encoder.finish().unwrap();

        let decoded = Transport::decode_content(Some("gzip"), compressed).expect("decodes gzip");
        assert_eq!(decoded, b"hello world");
    }

    #[test]
    fn decode_content_rejects_decompression_bomb() {
        use flate2::{Compression, write::GzEncoder};
        use std::io::Write as _;

        // Compresses to a few KiB but expands past the body limit.
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        encoder
            .write_all(&vec![0_u8; MAX_RESPONSE_BODY_BYTES + 1024])
            .unwrap();
        let compressed = encoder.finish().unwrap();
        assert!(
            compressed.len() < MAX_RESPONSE_BODY_BYTES,
            "payload must be a bomb (small on the wire)"
        );

        assert!(matches!(
            Transport::decode_content(Some("gzip"), compressed),
            Err(NetworkError::ResponseTooLarge)
        ));
    }
}
