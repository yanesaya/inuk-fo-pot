//! Local-only HTTP GUI server (`127.0.0.1`) exposing ZingoLib's Nym-routed ZNS
//! resolution, Zcash.me recipient verification, two-phase shielded send, and
//! reverse-lookup payment history through a self-contained web interface.
//!
//! Security properties:
//! - Binds strictly to `127.0.0.1` (loopback only); wallet keys never leave the local process.
//! - Zero external CDN/font/script dependencies (local scripts only).
//! - Every ZNS and Zcash.me lookup routes exclusively over the in-process Nym mixnet;
//!   when mixnet is off, requests fail explicitly with `SenderExposed` (never falls back).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use http::{Method, Request, Response, StatusCode, header};
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
#[cfg(feature = "nym")]
use zcash_address::ZcashAddress;
#[cfg(feature = "nym")]
use zingolib::data::receivers::{Receiver, transaction_request_from_receivers};
use zingolib::lightclient::LightClient;
#[cfg(feature = "nym")]
use zingolib::netutils::NymConfig;
#[cfg(feature = "nym")]
use zingolib::utils::conversion::zatoshis_from_u64;
#[cfg(feature = "nym")]
use zingolib::wallet::utils::memo_bytes_from_string;

#[cfg(feature = "nym")]
use zingolib::zns::{ProfileLookupStatus, RecipientPreview, ReverseLookupCache};

const INDEX_HTML: &str = include_str!("gui/index.html");
const MAX_API_BODY_BYTES: usize = 64 * 1024;

/// Shared GUI server state guarded by an async mutex around [`LightClient`].
pub struct GuiState {
    token: String,
    client: Mutex<LightClient>,
    #[cfg(feature = "nym")]
    nym_cache_dir: PathBuf,
    #[cfg(feature = "nym")]
    reverse_cache: Mutex<ReverseLookupCache>,
    pending_proposal: Mutex<Option<PendingProposalInfo>>,
}

#[derive(Clone, Debug, Serialize)]
struct PendingProposalInfo {
    id: String,
    #[serde(skip)]
    created: Instant,
    name: String,
    address: String,
    amount_zats: u64,
    fee_zats: u64,
    memo: Option<String>,
}

impl GuiState {
    pub fn new(client: LightClient, nym_cache_dir: PathBuf) -> Arc<Self> {
        #[cfg(not(feature = "nym"))]
        let _ = nym_cache_dir;
        Arc::new(Self {
            token: hex::encode(rand::random::<[u8; 32]>()),
            client: Mutex::new(client),
            #[cfg(feature = "nym")]
            nym_cache_dir,
            #[cfg(feature = "nym")]
            reverse_cache: Mutex::new(ReverseLookupCache::new()),
            pending_proposal: Mutex::new(None),
        })
    }
}

/// Starts the local loopback GUI server on `127.0.0.1:<port>` and serves until Ctrl-C.
pub async fn serve(state: Arc<GuiState>, port: u16) -> std::io::Result<()> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    println!("Zingo x ZNS Privacy Wallet GUI listening on http://{bound}");
    println!("Security: bound strictly to 127.0.0.1 (loopback only), zero external CDN assets.");
    println!("Press Ctrl+C to stop.");

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                println!("\nShutting down GUI server and saving wallet...");
                let mut client = state.client.lock().await;
                let _ = client.shutdown_save_task().await;
                client.go_offline().await;
                return Ok(());
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let service = service_fn(move |req| {
                        let state = Arc::clone(&state);
                        async move { Ok::<_, std::convert::Infallible>(handle_request(state, bound, req).await) }
                    });
                    if let Err(err) = hyper::server::conn::http1::Builder::new()
                        .keep_alive(true)
                        .serve_connection(io, service)
                        .await
                    {
                        log::debug!("GUI HTTP connection closed: {err}");
                    }
                });
            }
        }
    }
}

fn allowed<B>(req: &Request<B>, bound: SocketAddr, token: &str) -> bool {
    let headers = req.headers();
    let authority = bound.to_string();
    if headers.get(header::HOST).map(|v| v.as_bytes()) != Some(authority.as_bytes())
        || req.uri().authority().is_some()
    {
        return false;
    }
    let origin = format!("http://{authority}");
    if headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.as_bytes() != origin.as_bytes())
    {
        return false;
    }
    if req.method() == Method::GET && matches!(req.uri().path(), "/" | "/index.html" | "/app.js") {
        return true;
    }
    if headers.get("x-zingo-session").map(|v| v.as_bytes()) != Some(token.as_bytes()) {
        return false;
    }
    req.method() == Method::GET
        || (req.method() == Method::POST
            && headers.contains_key(header::ORIGIN)
            && headers
                .get(header::CONTENT_TYPE)
                .is_some_and(|v| v == "application/json"))
}

async fn handle_request(
    state: Arc<GuiState>,
    bound: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    if !allowed(&req, bound, &state.token) {
        return json_error(StatusCode::FORBIDDEN, "Invalid local session");
    }
    let method = req.method().clone();
    let path = req.uri().path().to_owned();

    if method == Method::GET && (path == "/" || path == "/index.html") {
        return html_response(&INDEX_HTML.replace("__SESSION__", &state.token));
    }
    if method == Method::GET && path == "/app.js" {
        return Response::builder()
            .header(header::CONTENT_TYPE, "text/javascript; charset=utf-8")
            .header(header::CACHE_CONTROL, "no-store")
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .body(Full::new(Bytes::from_static(include_bytes!("gui/app.js"))))
            .expect("script response");
    }

    let body_bytes = if method == Method::POST {
        match read_limited_body(req.into_body()).await {
            Ok(bytes) => bytes,
            Err(resp) => return *resp,
        }
    } else {
        Bytes::new()
    };

    route_api(state, method, &path, &body_bytes).await
}

async fn read_limited_body(body: Incoming) -> Result<Bytes, Box<Response<Full<Bytes>>>> {
    let limited = http_body_util::Limited::new(body, MAX_API_BODY_BYTES);
    limited
        .collect()
        .await
        .map(|collected| collected.to_bytes())
        .map_err(|_| {
            Box::new(json_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request body too large (max 64 KiB)",
            ))
        })
}

/// Pure request router testable directly without sockets.
pub(crate) async fn route_api(
    state: Arc<GuiState>,
    method: Method,
    path: &str,
    body: &[u8],
) -> Response<Full<Bytes>> {
    match (method, path) {
        (Method::GET, "/api/status") => api_status(state).await,
        (Method::POST, "/api/network/toggle") => api_toggle_nym(state, body).await,
        (Method::POST, "/api/sync") => api_sync(state).await,
        (Method::POST, "/api/zns/verify") => api_zns_verify(state).await,
        (Method::POST, "/api/zns/resolve") => api_zns_resolve(state, body).await,
        (Method::POST, "/api/zns/reverse") => api_zns_reverse(state, body).await,
        (Method::POST, "/api/zns/propose") => api_zns_propose(state, body).await,
        (Method::POST, "/api/zns/confirm") => api_zns_confirm(state, body).await,
        (Method::POST, "/api/zns/decline") => api_zns_decline(state, body).await,
        (Method::POST, "/api/zns/history") => api_zns_history(state).await,
        _ => json_error(StatusCode::NOT_FOUND, "unknown endpoint"),
    }
}

fn html_response(html: &str) -> Response<Full<Bytes>> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CACHE_CONTROL,"no-store").header(header::REFERRER_POLICY,"no-referrer")
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        )
        .body(Full::new(Bytes::from(html.to_owned())))
        .expect("valid HTML response")
}

fn json_ok<T: Serialize>(value: &T) -> Response<Full<Bytes>> {
    let payload = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Full::new(Bytes::from(payload)))
        .expect("valid JSON response")
}

fn json_error(status: StatusCode, message: impl Into<String>) -> Response<Full<Bytes>> {
    let payload = serde_json::to_vec(&serde_json::json!({
        "error": message.into()
    }))
    .unwrap_or_else(|_| b"{\"error\":\"internal error\"}".to_vec());
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Full::new(Bytes::from(payload)))
        .expect("valid JSON error response")
}

#[derive(Serialize)]
struct BalanceJson {
    available: bool,
    shielded_zats: u64,
    total_zats: u64,
    confirmed_zats: u64,
    ironwood_zats: u64,
    orchard_zats: u64,
    sapling_zats: u64,
    transparent_zats: u64,
}

#[derive(Serialize)]
struct StatusJson {
    chain: String,
    online: bool,
    indexer: String,
    nym_enabled: bool,
    nym_status: String,
    sync_mode: String,
    wallet_height: u32,
    receive_address: Option<String>,
    balance: BalanceJson,
    cache_entries: usize,
}

async fn api_status(state: Arc<GuiState>) -> Response<Full<Bytes>> {
    let client = state.client.lock().await;
    let chain = format!("{:?}", client.chain_type()).to_ascii_lowercase();
    let net_status = client.network_status().borrow().clone();
    let (online, indexer, nym_status) = match net_status {
        Some(status) => {
            let nym_str = status
                .nym
                .map_or_else(|| "off".to_owned(), |s| s.to_string());
            (true, status.indexer.to_string(), nym_str)
        }
        None => (false, "Offline".to_owned(), "off".to_owned()),
    };
    let nym_enabled = client.nym().is_some();
    let sync_mode = format!("{:?}", client.sync_mode());

    let (wallet_height, receive_address, balance) = {
        let wallet = client.wallet().read().await;
        let height = wallet
            .sync_state
            .last_known_chain_height()
            .map_or(0, u32::from);
        let addr = wallet
            .unified_addresses()
            .values()
            .next()
            .map(|ua| ua.encode(&client.chain_type()));
        let acct = wallet.account_balance(zip32::AccountId::ZERO).ok();
        let available = acct.is_some();
        let (ironwood, orchard, sapling, transparent, confirmed) = match acct {
            Some(bal) => {
                let i = bal.total_ironwood_balance.map_or(0, |z| z.into_u64());
                let o = bal.total_orchard_balance.map_or(0, |z| z.into_u64());
                let s = bal.total_sapling_balance.map_or(0, |z| z.into_u64());
                let t = bal.total_transparent_balance.map_or(0, |z| z.into_u64());
                let c = bal.confirmed_ironwood_balance.map_or(0, |z| z.into_u64())
                    + bal.confirmed_orchard_balance.map_or(0, |z| z.into_u64())
                    + bal.confirmed_sapling_balance.map_or(0, |z| z.into_u64())
                    + bal
                        .confirmed_transparent_balance
                        .map_or(0, |z| z.into_u64());
                (i, o, s, t, c)
            }
            None => (0, 0, 0, 0, 0),
        };
        (
            height,
            addr,
            BalanceJson {
                available,
                shielded_zats: ironwood + orchard + sapling,
                total_zats: ironwood + orchard + sapling + transparent,
                confirmed_zats: confirmed,
                ironwood_zats: ironwood,
                orchard_zats: orchard,
                sapling_zats: sapling,
                transparent_zats: transparent,
            },
        )
    };
    drop(client);

    #[cfg(feature = "nym")]
    let cache_entries = state.reverse_cache.lock().await.len();
    #[cfg(not(feature = "nym"))]
    let cache_entries = 0;

    json_ok(&StatusJson {
        chain,
        online,
        indexer,
        nym_enabled,
        nym_status,
        sync_mode,
        wallet_height,
        receive_address,
        balance,
        cache_entries,
    })
}

#[derive(Deserialize)]
struct ToggleNymRequest {
    enabled: bool,
}

async fn api_toggle_nym(state: Arc<GuiState>, body: &[u8]) -> Response<Full<Bytes>> {
    let req: ToggleNymRequest = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
    };
    #[cfg(not(feature = "nym"))]
    {
        let _ = (state, req.enabled);
        return json_error(
            StatusCode::BAD_REQUEST,
            "this build does not include the `nym` feature",
        );
    }
    #[cfg(feature = "nym")]
    {
        let mut client = state.client.lock().await;
        client.clear_proposal().await;
        state.pending_proposal.lock().await.take();
        *state.reverse_cache.lock().await = ReverseLookupCache::new();
        client.go_offline().await;
        if req.enabled {
            client.set_nym(Some(NymConfig {
                cache: Some(state.nym_cache_dir.clone()),
            }));
        } else {
            client.set_nym(None);
        }
        match client.go_online().await {
            Ok(uri) => json_ok(&serde_json::json!({
                "online": true,
                "indexer_uri": uri.to_string(),
                "nym_enabled": req.enabled
            })),
            Err(e) => json_error(
                StatusCode::BAD_GATEWAY,
                format!("failed to reconnect session: {e}"),
            ),
        }
    }
}

async fn api_sync(state: Arc<GuiState>) -> Response<Full<Bytes>> {
    let mut client = state.client.lock().await;
    match client.sync().await {
        Ok(()) => json_ok(&serde_json::json!({ "status": "sync_started" })),
        Err(zingolib::lightclient::error::LightClientError::SyncModeError(
            zingolib::SyncModeError::SyncAlreadyRunning,
        )) => json_ok(&serde_json::json!({ "status": "sync_already_running" })),
        Err(e) => json_error(
            StatusCode::BAD_REQUEST,
            crate::commands::render_error_chain(&e),
        ),
    }
}

#[cfg(not(feature = "nym"))]
async fn api_zns_verify(_state: Arc<GuiState>) -> Response<Full<Bytes>> {
    json_error(StatusCode::NOT_IMPLEMENTED, "nym feature disabled")
}

#[cfg(feature = "nym")]
async fn api_zns_verify(state: Arc<GuiState>) -> Response<Full<Bytes>> {
    let started = Instant::now();
    let client = state.client.lock().await;
    match client.zns_verify_resolver().await {
        Ok(status) => json_ok(&serde_json::json!({
            "verified": true,
            "synced": status.synced,
            "synced_height": status.synced_height,
            "viewing_key": status.viewing_key,
            "routing": "nym-mixnet",
            "elapsed_ms": started.elapsed().as_millis()
        })),
        Err(e) => map_zns_http_error(&e),
    }
}

#[cfg(feature = "nym")]
#[derive(Deserialize)]
struct ResolveRequest {
    name: String,
}

#[cfg(not(feature = "nym"))]
async fn api_zns_resolve(_state: Arc<GuiState>, _body: &[u8]) -> Response<Full<Bytes>> {
    json_error(StatusCode::NOT_IMPLEMENTED, "nym feature disabled")
}

#[cfg(feature = "nym")]
async fn api_zns_resolve(state: Arc<GuiState>, body: &[u8]) -> Response<Full<Bytes>> {
    let req: ResolveRequest = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
    };
    let started = Instant::now();
    let client = state.client.lock().await;
    match client.zns_recipient_preview(&req.name).await {
        Ok(preview) => json_ok(&preview_to_json(&preview, started.elapsed().as_millis())),
        Err(e) => map_zns_http_error(&e),
    }
}

#[cfg(feature = "nym")]
#[derive(Deserialize)]
struct ReverseRequest {
    address: String,
}

#[cfg(not(feature = "nym"))]
async fn api_zns_reverse(_state: Arc<GuiState>, _body: &[u8]) -> Response<Full<Bytes>> {
    json_error(StatusCode::NOT_IMPLEMENTED, "nym feature disabled")
}

#[cfg(feature = "nym")]
async fn api_zns_reverse(state: Arc<GuiState>, body: &[u8]) -> Response<Full<Bytes>> {
    let req: ReverseRequest = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
    };
    let started = Instant::now();
    let client = state.client.lock().await;
    if client.nym().is_some()
        && client.is_online()
        && let Some(records) = state.reverse_cache.lock().await.get(req.address.trim())
    {
        return json_ok(
            &serde_json::json!({"address":req.address.trim(),"names":records,"routing":"cache","elapsed_ms":started.elapsed().as_millis()}),
        );
    }
    match client.zns_reverse_lookup(&req.address).await {
        Ok(records) => {
            state
                .reverse_cache
                .lock()
                .await
                .insert(req.address.trim().to_owned(), records.clone());
            json_ok(&serde_json::json!({
                "address": req.address.trim(),
                "names": records,
                "routing": "nym-mixnet",
                "elapsed_ms": started.elapsed().as_millis()
            }))
        }
        Err(e) => map_zns_http_error(&e),
    }
}

#[cfg(feature = "nym")]
#[derive(Deserialize)]
struct ProposeRequest {
    name: String,
    amount_zats: u64,
    #[serde(default)]
    memo: Option<String>,
}

#[cfg(not(feature = "nym"))]
async fn api_zns_propose(_state: Arc<GuiState>, _body: &[u8]) -> Response<Full<Bytes>> {
    json_error(StatusCode::NOT_IMPLEMENTED, "nym feature disabled")
}

#[cfg(feature = "nym")]
async fn api_zns_propose(state: Arc<GuiState>, body: &[u8]) -> Response<Full<Bytes>> {
    let req: ProposeRequest = match serde_json::from_slice(body) {
        Ok(parsed) => parsed,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")),
    };
    if req.amount_zats == 0 {
        return json_error(
            StatusCode::BAD_REQUEST,
            "amount_zats must be greater than 0",
        );
    }

    let started = Instant::now();
    let mut client = state.client.lock().await;
    state.pending_proposal.lock().await.take();
    client.clear_proposal().await;
    let preview = match client.checked_payment_preview(&req.name).await {
        Ok(p) => p,
        Err(e) => return map_zns_http_error(&e),
    };

    let recipient_address = match ZcashAddress::try_from_encoded(&preview.zns_record.address) {
        Ok(addr) => addr,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid ZNS address: {e}")),
    };
    let amount = match zatoshis_from_u64(req.amount_zats) {
        Ok(z) => z,
        Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid amount: {e}")),
    };
    let clean_memo = req.memo.filter(|m| !m.is_empty());
    let memo_bytes = match clean_memo.clone() {
        Some(text) => match memo_bytes_from_string(text) {
            Ok(m) => Some(m),
            Err(e) => return json_error(StatusCode::BAD_REQUEST, format!("invalid memo: {e}")),
        },
        None => None,
    };
    if !recipient_address.can_receive_memo() && memo_bytes.is_some() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "cannot attach a memo to a transparent address",
        );
    }

    let tx_request = match transaction_request_from_receivers(vec![Receiver {
        recipient_address,
        amount,
        memo: memo_bytes,
    }]) {
        Ok(r) => r,
        Err(e) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("invalid transaction request: {e}"),
            );
        }
    };

    let proposal = match client
        .propose_send(tx_request, zip32::AccountId::ZERO)
        .await
    {
        Ok(p) => p,
        Err(e) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                crate::commands::render_error_chain(&e),
            );
        }
    };
    let fee_zats = match zingolib::data::proposal::total_fee(&proposal) {
        Ok(fee) => fee.into_u64(),
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    let pending = PendingProposalInfo {
        id: hex::encode(rand::random::<[u8; 32]>()),
        created: Instant::now(),
        name: preview.name.clone(),
        address: preview.zns_record.address.clone(),
        amount_zats: req.amount_zats,
        fee_zats,
        memo: clean_memo,
    };
    *state.pending_proposal.lock().await = Some(pending.clone());

    json_ok(&serde_json::json!({
        "preview": preview_to_json(&preview, started.elapsed().as_millis()),
        "proposal": pending,
        "total_zats": req.amount_zats.saturating_add(fee_zats)
    }))
}

#[derive(Deserialize)]
struct Decision {
    id: String,
}

fn matches_pending(pending: Option<&PendingProposalInfo>, body: &[u8], confirm: bool) -> bool {
    let Ok(decision) = serde_json::from_slice::<Decision>(body) else {
        return false;
    };
    pending
        .is_some_and(|p| p.id == decision.id && (!confirm || p.created.elapsed().as_secs() < 300))
}

#[cfg(not(feature = "nym"))]
async fn api_zns_confirm(_: Arc<GuiState>, _: &[u8]) -> Response<Full<Bytes>> {
    json_error(StatusCode::FORBIDDEN, "Nym required")
}

#[cfg(feature = "nym")]
async fn api_zns_confirm(state: Arc<GuiState>, body: &[u8]) -> Response<Full<Bytes>> {
    use zingolib::lightclient::send::TransmitRoute;
    let mut client = state.client.lock().await;
    let mut pending = state.pending_proposal.lock().await;
    if pending
        .as_ref()
        .is_some_and(|p| p.created.elapsed().as_secs() >= 300)
    {
        pending.take();
        client.clear_proposal().await;
    }
    if !matches_pending(pending.as_ref(), body, true) {
        return json_error(
            StatusCode::CONFLICT,
            "Proposal expired or replaced. Review again.",
        );
    }
    pending.take();
    if !matches!(client.chain_type(), zingolib::config::ChainType::Testnet) {
        client.clear_proposal().await;
        return json_error(StatusCode::FORBIDDEN, "Testnet only");
    }
    match client.send_private_proposal().await {
        Ok(reports) => {
            let via_nym = reports
                .iter()
                .all(|r| matches!(r.route, TransmitRoute::Mixnet { .. }));
            let txids: Vec<_> = reports.iter().map(|r| r.txid.to_string()).collect();
            json_ok(
                &serde_json::json!({"broadcast":true,"routing":if via_nym {"nym-mixnet"} else {"direct or mixed"},"txids":txids}),
            )
        }
        Err(_) => {
            client.clear_proposal().await;
            json_error(
                StatusCode::BAD_GATEWAY,
                "Could not confirm transmission. Check history before retrying.",
            )
        }
    }
}

async fn api_zns_decline(state: Arc<GuiState>, body: &[u8]) -> Response<Full<Bytes>> {
    let mut client = state.client.lock().await;
    let mut pending = state.pending_proposal.lock().await;
    if !matches_pending(pending.as_ref(), body, false) {
        return json_error(StatusCode::CONFLICT, "Proposal changed");
    }
    client.clear_proposal().await;
    pending.take();
    json_ok(&serde_json::json!({ "declined": true }))
}

#[cfg(not(feature = "nym"))]
async fn api_zns_history(_state: Arc<GuiState>) -> Response<Full<Bytes>> {
    json_error(StatusCode::NOT_IMPLEMENTED, "nym feature disabled")
}

#[cfg(feature = "nym")]
async fn api_zns_history(state: Arc<GuiState>) -> Response<Full<Bytes>> {
    let started = Instant::now();
    let client = state.client.lock().await;
    let transfers = match client.value_transfers(false).await {
        Ok(vt) => vt,
        Err(e) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };

    if transfers.is_empty() {
        return json_ok(&serde_json::json!({
            "routing": "local",
            "cache_entries": state.reverse_cache.lock().await.len(),
            "elapsed_ms": started.elapsed().as_millis(),
            "transfers": []
        }));
    }

    let addresses: Vec<String> = transfers
        .iter()
        .filter_map(|vt| vt.recipient_address.clone())
        .filter(|addr| zingolib::zns::is_zns_lookup_address(addr))
        .collect();
    let mut routing = "local";
    let enriched = if addresses.is_empty() {
        std::collections::HashMap::new()
    } else {
        let resolver = match client.history_resolver() {
            Ok(r) => r,
            Err(e) => return map_zns_http_error(&e),
        };
        let mut cache = state.reverse_cache.lock().await;
        drop(client);
        routing = if addresses.iter().all(|v| cache.get(v).is_some()) {
            "cache"
        } else {
            "nym-mixnet"
        };
        zingolib::zns::enrich_addresses_reverse(&resolver, addresses, &mut cache).await
    };

    let rows: Vec<serde_json::Value> = transfers
        .iter()
        .map(|vt| {
            let (zns_names, zns_note, zns_error) = match vt.recipient_address.as_deref() {
                Some(addr) => match enriched.get(addr) {
                    Some(Ok(records)) if !records.is_empty() => (
                        records.iter().map(|r| r.name.clone()).collect::<Vec<_>>(),
                        None,
                        None,
                    ),
                    Some(Ok(_)) => (Vec::new(), Some("none registered"), None),
                    Some(Err(err)) => (Vec::new(), None, Some(err.clone())),
                    None => (Vec::new(), Some("not a unified address"), None),
                },
                None => (Vec::new(), Some("no external recipient"), None),
            };
            serde_json::json!({
                "txid": vt.txid.to_string(),
                "datetime": vt.datetime,
                "status": vt.status.to_string(),
                "blockheight": u64::from(vt.blockheight),
                "kind": vt.kind.to_string(),
                "value_zats": vt.value,
                "fee_zats": vt.transaction_fee,
                "recipient_address": vt.recipient_address,
                "memos": vt.memos,
                "zns_names": zns_names,
                "zns_note": zns_note,
                "zns_error": zns_error
            })
        })
        .collect();

    json_ok(&serde_json::json!({
        "routing": routing,
        "cache_entries": state.reverse_cache.lock().await.len(),
        "elapsed_ms": started.elapsed().as_millis(),
        "transfers": rows
    }))
}

#[cfg(feature = "nym")]
fn preview_to_json(preview: &RecipientPreview, elapsed_ms: u128) -> serde_json::Value {
    let profile_json = match &preview.profile {
        ProfileLookupStatus::Found(p) => serde_json::json!({
            "state": "found",
            "username": p.username,
            "display_name": p.display_name,
            "address": p.address,
            "address_verified": p.address_verified,
            "zns_active": p.zns_active,
            "last_verified_at": p.last_verified_at,
            "bio": p.bio,
            "location": p.location,
            "links": p.links,
        }),
        ProfileLookupStatus::NotFound => serde_json::json!({ "state": "not_found" }),
        ProfileLookupStatus::Unavailable(reason) => serde_json::json!({
            "state": "unavailable",
            "reason": reason
        }),
    };

    serde_json::json!({
        "name": preview.name,
        "network": format!("{:?}", preview.network),
        "zns_record": preview.zns_record,
        "zns_routing": preview.zns_routing.to_string(),
        "profile_routing": preview.profile_routing.to_string(),
        "profile": profile_json,
        "network_warning": preview.network_warning,
        "elapsed_ms": elapsed_ms
    })
}

#[cfg(feature = "nym")]
fn map_zns_http_error(
    error: &zingolib::lightclient::error::LightClientError,
) -> Response<Full<Bytes>> {
    use zingolib::lightclient::error::LightClientError;
    use zingolib::netutils::HttpRequestError;
    use zingolib::zns::{ZcashMeError, ZnsError};

    match error {
        LightClientError::Offline => json_error(
            StatusCode::CONFLICT,
            "Offline: ZNS lookups require an online session with Nym mixnet enabled.",
        ),
        LightClientError::ZnsError(ZnsError::Transport(HttpRequestError::SenderExposed))
        | LightClientError::ZcashMeError(ZcashMeError::Transport(
            HttpRequestError::SenderExposed,
        )) => json_error(
            StatusCode::FORBIDDEN,
            "SenderExposed: Mixnet is OFF. Refusing direct HTTP request to protect your IP (enable Nym Mixnet first).",
        ),
        LightClientError::ZnsError(ZnsError::NameNotFound(name)) => json_error(
            StatusCode::NOT_FOUND,
            format!("ZNS name not found on this network: {name}"),
        ),
        LightClientError::ZnsError(ZnsError::InvalidInput(msg)) => {
            json_error(StatusCode::BAD_REQUEST, *msg)
        }
        other => json_error(
            StatusCode::BAD_GATEWAY,
            crate::commands::render_error_chain(other),
        ),
    }
}

#[cfg(all(test, feature = "nym"))]
mod tests {
    use http::{Method, StatusCode, header};
    use http_body_util::BodyExt;
    use zingolib::lightclient::LightClient;
    use zingolib::testutils::synthetic_wallet::SyntheticWalletBuilder;

    use super::{GuiState, html_response, route_api};

    fn test_state() -> std::sync::Arc<GuiState> {
        let client = crate::commands::RT.block_on(LightClient::new_for_test(
            SyntheticWalletBuilder::new(
                zingolib::testutils::test_vectors::seeds::HOSPITAL_MUSEUM_SEED,
            )
            .orchard_note(100_000_000)
            .ironwood_note(200_000)
            .sapling_note(300_000)
            .transparent_output(400_000)
            .build(),
        ));
        GuiState::new(client, std::env::temp_dir().join("zingo-gui-test-nym"))
    }

    #[test]
    fn session_and_consent_are_required() {
        let addr = "127.0.0.1:8787".parse().unwrap();
        let request = |host, origin, token| {
            http::Request::post("/api/zns/confirm")
                .header("host", host)
                .header("origin", origin)
                .header("content-type", "application/json")
                .header("x-zingo-session", token)
                .body(())
                .unwrap()
        };
        let host = "127.0.0.1:8787";
        let origin = "http://127.0.0.1:8787";
        assert!(super::allowed(&request(host, origin, "abc"), addr, "abc"));
        assert!(!super::allowed(
            &request(host, origin, "other"),
            addr,
            "abc"
        ));
        assert!(!super::allowed(&request(host, "null", "abc"), addr, "abc"));
        assert!(!super::allowed(
            &request("other", origin, "abc"),
            addr,
            "abc"
        ));
        let mut p = super::PendingProposalInfo {
            id: "current".into(),
            created: std::time::Instant::now(),
            name: "demo".into(),
            address: String::new(),
            amount_zats: 1,
            fee_zats: 1,
            memo: None,
        };
        let body = br#"{"id":"current"}"#;
        assert!(super::matches_pending(Some(&p), body, true));
        assert!(!super::matches_pending(None, body, true));
        assert!(!super::matches_pending(Some(&p), br#"{"id":"old"}"#, true));
        p.created -= std::time::Duration::from_secs(301);
        assert!(!super::matches_pending(Some(&p), body, true));
    }

    #[test]
    fn html_shell_sets_strict_csp_and_no_external_cdns() {
        let resp = html_response(super::INDEX_HTML);
        assert_eq!(resp.status(), StatusCode::OK);
        let csp = resp
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .expect("CSP header");
        assert!(csp.split(';').any(|s| s.trim() == "script-src 'self'"));
        assert!(!super::INDEX_HTML.contains("onclick="));
        assert!(!super::INDEX_HTML.contains("<script>"));
        assert!(!super::INDEX_HTML.contains("fonts.googleapis.com"));
        assert!(!super::INDEX_HTML.contains("cdn.jsdelivr.net"));
    }

    #[test]
    fn api_status_history_and_offline_refusal_work_cleanly() {
        let state = test_state();

        // GET /api/status
        let status_resp =
            crate::commands::RT.block_on(route_api(state.clone(), Method::GET, "/api/status", b""));
        assert_eq!(status_resp.status(), StatusCode::OK);
        let bytes = crate::commands::RT
            .block_on(status_resp.into_body().collect())
            .unwrap()
            .to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["balance"]["orchard_zats"], 100_000_000);
        assert_eq!(json["balance"]["shielded_zats"], 100_500_000);
        assert_eq!(json["balance"]["total_zats"], 100_900_000);
        assert_eq!(json["balance"]["transparent_zats"], 400_000);
        assert!(json.get("pending_proposal").is_none());
        assert!(json["balance"].get("spendable_zats").is_none());
        let mut guard = crate::commands::RT.block_on(state.client.lock());
        assert!(matches!(
            crate::commands::RT.block_on(guard.send_private_proposal()),
            Err(zingolib::lightclient::error::LightClientError::ZnsError(
                zingolib::zns::ZnsError::Transport(
                    zingolib::netutils::HttpRequestError::SenderExposed
                )
            ))
        ));
        drop(guard);
        assert!(json["receive_address"].as_str().is_some());

        // POST /api/zns/resolve must refuse offline (409 Conflict), never fall back.
        let resolve_resp = crate::commands::RT.block_on(route_api(
            state.clone(),
            Method::POST,
            "/api/zns/resolve",
            br#"{"name":"craftsoldier"}"#,
        ));
        assert_eq!(resolve_resp.status(), StatusCode::CONFLICT);

        // A passive GET must never start network enrichment.
        let passive = crate::commands::RT.block_on(route_api(
            state.clone(),
            Method::GET,
            "/api/zns/history",
            b"",
        ));
        assert_eq!(passive.status(), StatusCode::NOT_FOUND);
        let hist_resp = crate::commands::RT.block_on(route_api(
            state.clone(),
            Method::POST,
            "/api/zns/history",
            b"{}",
        ));
        assert_eq!(hist_resp.status(), StatusCode::OK);

        // No pending consent exists in this session.
        let dec_resp =
            crate::commands::RT.block_on(route_api(state, Method::POST, "/api/zns/decline", b""));
        assert_eq!(dec_resp.status(), StatusCode::CONFLICT);
    }
}
