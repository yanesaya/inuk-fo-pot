//! [`NetworkAccess`]: the device's way out, shared by every channel opened through it

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use http::Uri;
use hyper::body::Bytes;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name;
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tower::{Service, ServiceExt};

use super::diagnostics::REFERENCES;
use super::watch::PathWatch;
use super::{Dial, IndexerChannel, Limits, PathRecorder, PathStatus, ServerRecorder};
use crate::GetClientError;
use crate::time::INDEXER_CONNECT_TIMEOUT;

const HTTP_RESPONSE_BODY_LIMIT: usize = 1 << 20;
const POST_BODY_LIMIT: usize = 64 * 1024;

#[cfg(feature = "nym")]
pub use crate::nym::{NymClient, NymConfig, NymStatus};

/// Uninhabited: a build without `nym` cannot ask for the mixnet
#[cfg(not(feature = "nym"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NymConfig {}

/// Uninhabited: a build without `nym` has no mixnet to report on
#[cfg(not(feature = "nym"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NymStatus {}

#[cfg(not(feature = "nym"))]
impl std::fmt::Display for NymStatus {
    fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match *self {}
    }
}

/// What every channel shares: the device's path and the Nym client (`None` = mixnet off).
/// A server's own status = its channel's ([`IndexerChannel::status`])
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkStatus {
    pub path: PathStatus,
    pub nym: Option<NymStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: http::StatusCode,
    pub body: Bytes,
}

impl HttpResponse {
    /// Builds a response from raw bytes without requiring callers to depend on `hyper`/`bytes`.
    pub fn from_vec(status: http::StatusCode, body: Vec<u8>) -> Self {
        Self {
            status,
            body: Bytes::from(body),
        }
    }
}

/// Errors returned by mixnet-routed HTTP requests ([`NetworkAccess::get`], [`NetworkAccess::post`]).
#[derive(Debug, thiserror::Error)]
pub enum HttpRequestError {
    #[error("only https URLs are fetched")]
    NotHttps,
    #[error("HTTP request refused: mixnet off, the host would see the wallet's IP")]
    SenderExposed,
    #[error("request body exceeds {limit} bytes ({actual} bytes provided)")]
    RequestBodyTooLarge { limit: usize, actual: usize },
    #[error("invalid request: {0}")]
    Request(#[from] http::Error),
    #[error("fetch: {0}")]
    Fetch(#[from] hyper_util::client::legacy::Error),
    #[error("response body unreadable or over {HTTP_RESPONSE_BODY_LIMIT} bytes")]
    Body,
    #[error("no answer within {0:?}")]
    Deadline(Duration),
}

/// Backwards-compatible alias for [`HttpRequestError`].
pub type HttpGetError = HttpRequestError;

struct Inner {
    #[cfg(feature = "nym")]
    nym: Option<NymClient>,
    path: PathRecorder,
    status: watch::Receiver<NetworkStatus>,
    os_changed: Arc<Notify>,
    tasks: Mutex<JoinSet<()>>,
}

/// One per online session: owns the path watch and the Nym client, opens channels to any server
/// (another server = another [`Self::grpc`], same Nym client)
#[derive(Clone)]
pub struct NetworkAccess(Arc<Inner>);

impl std::fmt::Debug for NetworkAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        super::fmt_with_status(f, "NetworkAccess", &self.0.status)
    }
}

impl NetworkAccess {
    /// Returns at once, dials nothing. `nym`: `Some` = mixnet on, its client started here.
    /// Needs a tokio runtime
    pub fn start(nym: Option<NymConfig>) -> Self {
        Self::start_referring_to(nym, REFERENCES.to_vec())
    }

    pub(super) fn start_referring_to(nym: Option<NymConfig>, references: Vec<SocketAddr>) -> Self {
        let path = PathRecorder::new(Limits::NAKEDNET, references);
        let os_changed = Arc::new(Notify::new());
        let mut tasks = JoinSet::new();
        #[cfg(feature = "nym")]
        let nym = nym.map(NymClient::start);
        #[cfg(feature = "nym")]
        let (nym_status, on_change) = {
            let changed = nym.clone();
            let on_change = move || changed.iter().for_each(NymClient::network_changed);
            (nym.as_ref().map(NymClient::status), on_change)
        };
        #[cfg(not(feature = "nym"))]
        let (nym_status, on_change) = match nym {
            Some(unconstructible) => match unconstructible {},
            None => (None::<watch::Receiver<NymStatus>>, || {}),
        };
        let first = NetworkStatus {
            path: *path.status().borrow(),
            nym: nym_status.as_ref().map(|nym| nym.borrow().clone()),
        };
        let (status_tx, status) = watch::channel(first);
        tasks.spawn(watch_path(path.clone(), os_changed.clone(), on_change));
        tasks.spawn(publish(path.status(), nym_status, status_tx));
        Self(Arc::new(Inner {
            #[cfg(feature = "nym")]
            nym,
            path,
            status,
            os_changed,
            tasks: Mutex::new(tasks),
        }))
    }

    pub fn status(&self) -> watch::Receiver<NetworkStatus> {
        self.0.status.clone()
    }

    /// Lazy hardened nakednet channel to `uri`, observed: its dials and calls → its own
    /// [`IndexerChannel::status`], its failures checked against the shared path
    pub fn grpc(&self, uri: Uri) -> Result<IndexerChannel, GetClientError> {
        let tcp = timed(self.0.path.clone(), tcp_timing_dns);
        let (endpoint, mut dial) = crate::indexer_endpoint_over(
            uri,
            crate::mozilla_roots(),
            tcp,
            INDEXER_CONNECT_TIMEOUT,
            INDEXER_CONNECT_TIMEOUT,
        )?;
        let server = ServerRecorder::new(self.0.path.clone(), Limits::NAKEDNET);
        let recorder = server.clone();
        let dial = tower::service_fn(move |uri: Uri| {
            let dialling = dial.call(uri);
            let recorder = recorder.clone();
            async move {
                let dialled = dialling.await;
                recorder.dialled(match dialled {
                    Ok(_) => Dial::Connected,
                    Err(_) => Dial::Failed,
                });
                dialled
            }
        });
        let channel = endpoint.connect_with_connector_lazy(dial);
        Ok(IndexerChannel::observed(channel, server))
    }

    /// Lazy channel to `uri` (`https` only) through the Nym client: one fresh exit per connection
    /// - unobserved (mixnet timings say nothing of the server); mixnet off = `MixnetOff`
    #[cfg_attr(not(feature = "nym"), expect(unused_variables))]
    pub fn nym_grpc(&self, uri: Uri) -> Result<IndexerChannel, GetClientError> {
        #[cfg(feature = "nym")]
        if let Some(nym) = &self.0.nym {
            let (endpoint, dial) = crate::indexer_endpoint_over(
                uri.clone(),
                crate::mozilla_roots(),
                crate::nym_indexer_transport(&uri, nym)?,
                crate::time::ROUTED_CONNECT_TIMEOUT,
                crate::time::ROUTED_DIAL_ATTEMPT,
            )?;
            let channel = endpoint.connect_with_connector_lazy(dial);
            return Ok(IndexerChannel::unobserved(channel));
        }
        Err(GetClientError::MixnetOff)
    }

    /// `GET url` through a fresh Nym exit per call (calls stay unlinkable)
    /// - mixnet off: refused (the host would see the wallet's IP)
    pub async fn get(&self, url: Uri) -> Result<HttpResponse, HttpRequestError> {
        if url.scheme_str() != Some("https") {
            return Err(HttpRequestError::NotHttps);
        }
        let request = http::Request::get(url).body(http_body_util::Full::new(Bytes::new()))?;
        #[cfg(feature = "nym")]
        if let Some(nym) = &self.0.nym {
            let deadline = crate::time::ROUTED_CONNECT_TIMEOUT;
            return fetch(crate::nym_transport(nym), request, deadline).await;
        }
        let _ = request;
        Err(HttpRequestError::SenderExposed)
    }

    /// `POST url` with `body` through a fresh Nym exit per call (calls stay unlinkable)
    /// - `https` only; request body bounded to [`POST_BODY_LIMIT`]
    /// - minimal headers (`Content-Type`, `Accept: application/json`) to avoid client fingerprinting
    /// - mixnet off: refused (the host would see the wallet's IP, never falls back to nakednet)
    pub async fn post(
        &self,
        url: Uri,
        content_type: &'static str,
        body: impl Into<Bytes>,
    ) -> Result<HttpResponse, HttpRequestError> {
        if url.scheme_str() != Some("https") {
            return Err(HttpRequestError::NotHttps);
        }
        let body = body.into();
        if body.len() > POST_BODY_LIMIT {
            return Err(HttpRequestError::RequestBodyTooLarge {
                limit: POST_BODY_LIMIT,
                actual: body.len(),
            });
        }
        let request = http::Request::builder()
            .method(http::Method::POST)
            .uri(url)
            .header(http::header::CONTENT_TYPE, content_type)
            .header(http::header::ACCEPT, "application/json")
            .body(http_body_util::Full::new(body))?;
        #[cfg(feature = "nym")]
        if let Some(nym) = &self.0.nym {
            let deadline = crate::time::ROUTED_CONNECT_TIMEOUT;
            return fetch(crate::nym_transport(nym), request, deadline).await;
        }
        let _ = request;
        Err(HttpRequestError::SenderExposed)
    }

    /// Host's report of a network change (Android `ConnectivityManager`: no route monitor there)
    pub fn os_reported_change(&self) {
        self.0.os_changed.notify_one();
    }

    /// Stops the path watch and the Nym client; open channels keep working, unobserved by the path
    pub async fn shutdown(&self) {
        let tasks = self.0.tasks.lock();
        let mut tasks =
            std::mem::take(&mut *tasks.unwrap_or_else(|poisoned| poisoned.into_inner()));
        tasks.shutdown().await;
        #[cfg(feature = "nym")]
        if let Some(nym) = &self.0.nym {
            nym.disconnect().await;
        }
    }
}

/// `path` + `nym` → `to`, republished whenever either changes
async fn publish(
    mut path: watch::Receiver<PathStatus>,
    mut nym: Option<watch::Receiver<NymStatus>>,
    to: watch::Sender<NetworkStatus>,
) {
    loop {
        to.send_replace(NetworkStatus {
            path: *path.borrow_and_update(),
            nym: nym.as_mut().map(|nym| nym.borrow_and_update().clone()),
        });
        let nym_changed = async {
            match nym.as_mut() {
                Some(nym) => nym.changed().await,
                None => std::future::pending().await,
            }
        };
        let changed = tokio::select! {
            changed = path.changed() => changed,
            changed = nym_changed => changed,
        };
        if changed.is_err() {
            return;
        }
    }
}

/// OS path events → `recorder` + `on_change` (monitor unavailable: status from traffic alone)
async fn watch_path(recorder: PathRecorder, os_changed: Arc<Notify>, on_change: impl Fn() + Send) {
    let Ok(mut watch) = PathWatch::start().await else {
        return;
    };
    recorder.path_changed(watch.current());
    loop {
        tokio::select! {
            change = watch.changed() => match change {
                Ok(change) => {
                    recorder.path_changed(change);
                    on_change();
                }
                Err(_) => return,
            },
            () = os_changed.notified() => if watch.os_reported_change().await.is_err() {
                return;
            },
        }
    }
}

/// `make(off_path)`'s transport, each dial's time → `recorder` as the path round trip, less
/// whatever the dial stored in `off_path` (name resolution)
fn timed<C, S>(
    recorder: PathRecorder,
    make: impl Fn(Arc<OnceLock<Duration>>) -> C + Clone + Send + 'static,
) -> impl Service<Uri, Response = S, Error = C::Error, Future: Send + 'static> + Clone + Send + 'static
where
    C: Service<Uri, Response = S> + Send + 'static,
    C::Future: Send,
{
    tower::service_fn(move |uri: Uri| {
        let off_path = Arc::new(OnceLock::new());
        let dialling = make(off_path.clone()).oneshot(uri);
        let recorder = recorder.clone();
        async move {
            let started = Instant::now();
            let stream = dialling.await?;
            let off_path = off_path.get().copied().unwrap_or_default();
            recorder.transport_dialled(started.elapsed().saturating_sub(off_path));
            Ok(stream)
        }
    })
}

/// [`crate::indexer_connector`] storing its name resolution's time in `dns`
fn tcp_timing_dns(
    dns: Arc<OnceLock<Duration>>,
) -> HttpConnector<
    impl Service<Name, Response = std::vec::IntoIter<SocketAddr>, Error = io::Error, Future: Send>
    + Clone
    + Send
    + Sync
    + 'static,
> {
    crate::indexer_connector(tower::service_fn(move |name: Name| {
        let resolving = crate::dns::hyper_resolver(crate::dns::Resolver::Encrypted).oneshot(name);
        let dns = dns.clone();
        async move {
            let started = Instant::now();
            let addresses = resolving.await;
            let _already_set = dns.set(started.elapsed());
            addresses
        }
    }))
}

#[cfg(feature = "nym")]
async fn fetch<C>(
    transport: C,
    request: http::Request<http_body_util::Full<Bytes>>,
    deadline: Duration,
) -> Result<HttpResponse, HttpRequestError>
where
    hyper_rustls::HttpsConnector<C>:
        hyper_util::client::legacy::connect::Connect + Clone + Send + Sync + 'static,
{
    fetch_with_roots(transport, crate::mozilla_roots(), request, deadline).await
}

#[cfg(any(feature = "nym", test))]
async fn fetch_with_roots<C>(
    transport: C,
    roots: rustls::RootCertStore,
    request: http::Request<http_body_util::Full<Bytes>>,
    deadline: Duration,
) -> Result<HttpResponse, HttpRequestError>
where
    hyper_rustls::HttpsConnector<C>:
        hyper_util::client::legacy::connect::Connect + Clone + Send + Sync + 'static,
{
    use http_body_util::{BodyExt, Limited};
    use hyper_rustls::HttpsConnectorBuilder;
    use hyper_util::client::legacy::Client;
    use hyper_util::rt::TokioExecutor;

    let https = HttpsConnectorBuilder::new()
        .with_tls_config(crate::client_tls_config(roots))
        .https_only()
        .enable_http1()
        .enable_http2()
        .wrap_connector(transport);
    let client = Client::builder(TokioExecutor::new()).build(https);
    let answer = async {
        let response = client.request(request).await?;
        let status = response.status();
        let body = Limited::new(response.into_body(), HTTP_RESPONSE_BODY_LIMIT).collect();
        let body = body.await.map_err(|_| HttpRequestError::Body)?.to_bytes();
        Ok(HttpResponse { status, body })
    };
    let answered = tokio::time::timeout(deadline, answer).await;
    answered.map_err(|_| HttpRequestError::Deadline(deadline))?
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http_body_util::{BodyExt, Full};
    use hyper::body::{Bytes, Incoming};
    use hyper::service::service_fn;
    use hyper_util::client::legacy::connect::HttpConnector;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::{
        HTTP_RESPONSE_BODY_LIMIT, HttpRequestError, NetworkAccess, POST_BODY_LIMIT,
        fetch_with_roots,
    };

    fn loopback_connector() -> HttpConnector {
        let mut connector = HttpConnector::new();
        connector.enforce_http(false);
        connector
    }

    #[tokio::test]
    async fn post_refuses_non_https_oversized_and_mixnet_off() {
        let access = NetworkAccess::start(None);

        let non_https = access
            .post(
                http::Uri::from_static("http://example.com/rpc"),
                "application/json",
                b"{}".as_slice(),
            )
            .await;
        assert!(matches!(non_https, Err(HttpRequestError::NotHttps)));

        let oversized = vec![b'a'; POST_BODY_LIMIT + 1];
        let too_large = access
            .post(
                http::Uri::from_static("https://example.com/rpc"),
                "application/json",
                oversized,
            )
            .await;
        assert!(matches!(
            too_large,
            Err(HttpRequestError::RequestBodyTooLarge {
                limit,
                actual
            }) if limit == POST_BODY_LIMIT && actual == POST_BODY_LIMIT + 1
        ));

        let exposed = access
            .post(
                http::Uri::from_static("https://example.com/rpc"),
                "application/json",
                b"{}".as_slice(),
            )
            .await;
        assert!(matches!(exposed, Err(HttpRequestError::SenderExposed)));

        access.shutdown().await;
    }

    #[tokio::test]
    async fn fetch_with_roots_sends_post_method_headers_and_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let acceptor = TlsAcceptor::from(crate::tests::load_test_server_config());

        let expected_req = br#"{"jsonrpc":"2.0","id":1,"method":"status","params":{}}"#;
        let expected_resp = br#"{"jsonrpc":"2.0","id":1,"result":{"synced":true}}"#;

        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            let tls = acceptor.accept(socket).await.expect("tls accept");
            let svc = service_fn(move |req: http::Request<Incoming>| async move {
                assert_eq!(req.method(), http::Method::POST);
                assert_eq!(
                    req.headers()
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok()),
                    Some("application/json")
                );
                assert_eq!(
                    req.headers()
                        .get(http::header::ACCEPT)
                        .and_then(|v| v.to_str().ok()),
                    Some("application/json")
                );
                let body = req.into_body().collect().await.expect("body").to_bytes();
                assert_eq!(body.as_ref(), expected_req);

                let mut resp = http::Response::new(Full::new(Bytes::from_static(expected_resp)));
                resp.headers_mut().insert(
                    http::header::CONNECTION,
                    http::HeaderValue::from_static("close"),
                );
                Ok::<_, hyper::Error>(resp)
            });
            hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(tls), svc)
                .await
                .expect("serve");
        });

        let uri: http::Uri = format!("https://127.0.0.1:{}/zns-testnet", addr.port())
            .parse()
            .expect("uri");
        let request = http::Request::builder()
            .method(http::Method::POST)
            .uri(uri)
            .header(http::header::CONTENT_TYPE, "application/json")
            .header(http::header::ACCEPT, "application/json")
            .body(Full::new(Bytes::from_static(expected_req)))
            .expect("request");
        let roots = crate::tests::with_localhost_cert(rustls::RootCertStore::empty());

        let response =
            fetch_with_roots(loopback_connector(), roots, request, Duration::from_secs(5))
                .await
                .expect("POST over local TLS");
        assert_eq!(response.status, http::StatusCode::OK);
        assert_eq!(response.body.as_ref(), expected_resp);

        server.await.expect("server task");
    }

    #[tokio::test]
    async fn fetch_with_roots_enforces_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let acceptor = TlsAcceptor::from(crate::tests::load_test_server_config());

        let _server = tokio::spawn(async move {
            if let Ok((socket, _)) = listener.accept().await
                && let Ok(_tls) = acceptor.accept(socket).await
            {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let uri: http::Uri = format!("https://127.0.0.1:{}/slow", addr.port())
            .parse()
            .expect("uri");
        let request = http::Request::builder()
            .method(http::Method::POST)
            .uri(uri)
            .body(Full::new(Bytes::from_static(b"{}")))
            .expect("request");
        let roots = crate::tests::with_localhost_cert(rustls::RootCertStore::empty());

        let deadline = Duration::from_millis(150);
        let result = fetch_with_roots(loopback_connector(), roots, request, deadline).await;
        assert!(matches!(result, Err(HttpRequestError::Deadline(d)) if d == deadline));
    }

    #[tokio::test]
    async fn fetch_with_roots_rejects_oversized_response_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let acceptor = TlsAcceptor::from(crate::tests::load_test_server_config());

        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept");
            let tls = acceptor.accept(socket).await.expect("tls accept");
            let svc = service_fn(move |_req: http::Request<Incoming>| async move {
                let oversized = vec![b'x'; HTTP_RESPONSE_BODY_LIMIT + 1];
                let mut resp = http::Response::new(Full::new(Bytes::from(oversized)));
                resp.headers_mut().insert(
                    http::header::CONNECTION,
                    http::HeaderValue::from_static("close"),
                );
                Ok::<_, hyper::Error>(resp)
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .keep_alive(false)
                .serve_connection(TokioIo::new(tls), svc)
                .await;
        });

        let uri: http::Uri = format!("https://127.0.0.1:{}/huge", addr.port())
            .parse()
            .expect("uri");
        let request = http::Request::builder()
            .method(http::Method::POST)
            .uri(uri)
            .body(Full::new(Bytes::from_static(b"{}")))
            .expect("request");
        let roots = crate::tests::with_localhost_cert(rustls::RootCertStore::empty());

        let result =
            fetch_with_roots(loopback_connector(), roots, request, Duration::from_secs(5)).await;
        assert!(matches!(result, Err(HttpRequestError::Body)));

        let _ = server.await;
    }
}
