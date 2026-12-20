//! Privacy-preserving ZNS JSON-RPC 2.0 client routed over [`PrivateHttp`].

use std::sync::atomic::{AtomicU64, Ordering};

use http::{StatusCode, Uri};
use serde::{Serialize, de::DeserializeOwned};
use zl_netutils::uplink::HttpRequestError;

use super::transport::{PrivateHttp, RoutingMode};
use super::types::{
    EmptyParams, NameRecord, Page, ResolveParams, ReverseLookupParams, RpcRequest, RpcResponse,
    ZnsNetwork, ZnsStatus, is_valid_name, normalize_name,
};

/// Errors produced while querying a ZNS resolver over Nym.
#[derive(Debug, thiserror::Error)]
pub enum ZnsError {
    #[error("invalid ZNS input: {0}")]
    InvalidInput(&'static str),
    #[error("ZNS name not found: {0}")]
    NameNotFound(String),
    #[error("ZNS private HTTP transport failed: {0}")]
    Transport(#[from] HttpRequestError),
    #[error("ZNS resolver returned HTTP {0}")]
    HttpStatus(StatusCode),
    #[error("ZNS resolver returned invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("ZNS resolver JSON-RPC error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("ZNS JSON-RPC response ID mismatch: expected {expected}, got {actual:?}")]
    ResponseIdMismatch { expected: u64, actual: Option<u64> },
    #[error(
        "ZNS resolver viewing key does not match built-in {network:?} registry identity; refusing untrusted response"
    )]
    ViewingKeyMismatch { network: ZnsNetwork },
}

/// Async read-only ZNS resolver client parameterized over [`PrivateHttp`].
pub struct ZnsResolver<T> {
    transport: T,
    network: ZnsNetwork,
    endpoints: Vec<Uri>,
    next_id: AtomicU64,
}

impl<T: PrivateHttp> ZnsResolver<T> {
    /// Builds a resolver targeting the built-in ZNS Testnet endpoint.
    pub fn testnet(transport: T) -> Self {
        Self::for_network(transport, ZnsNetwork::Testnet)
    }

    /// Builds a resolver using the built-in endpoints for `network`.
    pub fn for_network(transport: T, network: ZnsNetwork) -> Self {
        let endpoints = network
            .config()
            .urls
            .iter()
            .map(|url| {
                url.parse::<Uri>()
                    .expect("built-in ZNS endpoint URLs are valid URIs")
            })
            .collect();
        Self {
            transport,
            network,
            endpoints,
            next_id: AtomicU64::new(1),
        }
    }

    /// Builds a resolver with explicit HTTPS endpoint overrides.
    pub fn with_endpoints(
        transport: T,
        network: ZnsNetwork,
        endpoints: Vec<Uri>,
    ) -> Result<Self, ZnsError> {
        if endpoints.is_empty() {
            return Err(ZnsError::InvalidInput("at least one endpoint is required"));
        }
        if endpoints
            .iter()
            .any(|uri| uri.scheme_str() != Some("https") || uri.authority().is_none())
        {
            return Err(ZnsError::InvalidInput(
                "ZNS resolver endpoints must be valid https URIs",
            ));
        }
        Ok(Self {
            transport,
            network,
            endpoints,
            next_id: AtomicU64::new(1),
        })
    }

    #[must_use]
    pub fn network(&self) -> ZnsNetwork {
        self.network
    }

    #[must_use]
    pub fn routing_mode(&self) -> RoutingMode {
        self.transport.routing_mode()
    }

    /// Queries the resolver's sync status and registry viewing key.
    pub async fn status(&self) -> Result<ZnsStatus, ZnsError> {
        self.call("status", EmptyParams {}).await
    }

    /// Verifies that the endpoint serves the expected built-in registry viewing key.
    pub async fn verify(&self) -> Result<ZnsStatus, ZnsError> {
        let status = self.status().await?;
        if status.viewing_key != self.network.config().viewing_key {
            return Err(ZnsError::ViewingKeyMismatch {
                network: self.network,
            });
        }
        if status.synced != Some(true) || status.synced_height == 0 {
            return Err(ZnsError::InvalidInput("ZNS registry is not synced"));
        }
        Ok(status)
    }

    /// Resolves a canonical ZNS name to its active binding, or `Ok(None)` if not registered.
    ///
    /// Invalid names return `Ok(None)` locally without making any network request.
    pub async fn resolve_name(&self, name: &str) -> Result<Option<NameRecord>, ZnsError> {
        let normalized = normalize_name(name);
        if !is_valid_name(&normalized) {
            return Ok(None);
        }
        self.call(
            "resolve",
            ResolveParams {
                query: normalized,
                limit: None,
                offset: None,
            },
        )
        .await
    }

    /// Finds active ZNS names bound to a Zcash unified address.
    pub async fn reverse_lookup(
        &self,
        address: &str,
        limit: Option<u64>,
        offset: Option<u64>,
    ) -> Result<Page<NameRecord>, ZnsError> {
        let trimmed = address.trim();
        if !super::valid_address(trimmed, self.network) {
            return Err(ZnsError::InvalidInput(
                "expected a unified address on the selected network",
            ));
        }
        self.call(
            "reverse_lookup",
            ReverseLookupParams {
                address: trimmed,
                limit,
                offset,
            },
        )
        .await
    }

    /// Convenience wrapper returning the active names bound to `address`.
    pub async fn resolve_address(&self, address: &str) -> Result<Vec<NameRecord>, ZnsError> {
        let mut items = Vec::new();
        for _ in 0..20 {
            let offset = items.len() as u64;
            let page = self.reverse_lookup(address, None, Some(offset)).await?;
            if page.offset != offset
                || page
                    .items
                    .iter()
                    .any(|r| r.address != address.trim() || !is_valid_name(&r.name))
            {
                return Err(ZnsError::InvalidInput("inconsistent reverse result"));
            }
            let empty = page.items.is_empty();
            items.extend(page.items);
            if items.len() as u64 >= page.total {
                return Ok(items);
            }
            if empty {
                break;
            }
        }
        Err(ZnsError::InvalidInput("incomplete reverse result"))
    }

    async fn call<P, R>(&self, method: &str, params: P) -> Result<R, ZnsError>
    where
        P: Serialize,
        R: DeserializeOwned,
    {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = serde_json::to_vec(&RpcRequest {
            jsonrpc: "2.0",
            id,
            method,
            params,
        })?;

        let mut last_error = None;
        for endpoint in &self.endpoints {
            match self.post_once(endpoint.clone(), &payload, id).await {
                Ok(result) => return Ok(result),
                Err(error) => {
                    // Never retry mixnet-off refusals, client 4xx errors, or JSON-RPC faults.
                    let retryable = match &error {
                        ZnsError::Transport(HttpRequestError::SenderExposed)
                        | ZnsError::Transport(HttpRequestError::NotHttps)
                        | ZnsError::Transport(HttpRequestError::RequestBodyTooLarge { .. })
                        | ZnsError::Transport(HttpRequestError::Request(_))
                        | ZnsError::Rpc { .. }
                        | ZnsError::InvalidInput(_)
                        | ZnsError::NameNotFound(_)
                        | ZnsError::ViewingKeyMismatch { .. } => false,
                        ZnsError::HttpStatus(status) => status.is_server_error(),
                        ZnsError::Transport(_)
                        | ZnsError::Json(_)
                        | ZnsError::ResponseIdMismatch { .. } => true,
                    };
                    if !retryable {
                        return Err(error);
                    }
                    last_error = Some(error);
                }
            }
        }
        Err(last_error.unwrap_or(ZnsError::InvalidInput("no ZNS endpoints configured")))
    }

    async fn post_once<R: DeserializeOwned>(
        &self,
        endpoint: Uri,
        payload: &[u8],
        expected_id: u64,
    ) -> Result<R, ZnsError> {
        let response = self.transport.post_json(endpoint, payload.to_vec()).await?;
        if !response.status.is_success() {
            return Err(ZnsError::HttpStatus(response.status));
        }
        let envelope: RpcResponse = serde_json::from_slice(&response.body)?;
        if envelope.jsonrpc != "2.0" {
            return Err(ZnsError::InvalidInput("unexpected JSON-RPC version"));
        }
        if envelope.id != Some(expected_id) {
            return Err(ZnsError::ResponseIdMismatch {
                expected: expected_id,
                actual: envelope.id,
            });
        }
        if let Some(fault) = envelope.error {
            return Err(ZnsError::Rpc {
                code: fault.code,
                message: fault.message,
            });
        }
        Ok(serde_json::from_value(envelope.result)?)
    }
}
