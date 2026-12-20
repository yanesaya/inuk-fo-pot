//! Zcash.me public profile lookup client routed over [`PrivateHttp`].
//!
//! Uses the public unauthenticated `GET https://zcash.me/api/lookup/{username}`
//! endpoint verified against `zcashme/directory` (`app/api/lookup/[username]/route.ts`).
//!
//! Security note: Zcash.me currently indexes mainnet profiles (`u1...` addresses).
//! When running on Zcash Testnet, callers MUST treat the returned profile as
//! informational identity context only and NEVER substitute its mainnet address
//! for a testnet payment target.

use http::{StatusCode, Uri};
use serde::{Deserialize, Serialize};
use zl_netutils::uplink::HttpRequestError;

use super::transport::{PrivateHttp, RoutingMode};

/// Production Zcash.me directory base URL.
pub const ZCASHME_BASE_URL: &str = "https://zcash.me";

/// A verified social/web link attached to a Zcash.me profile.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ZcashMeLink {
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    pub url: String,
}

/// Public profile returned by `GET /api/lookup/{username}`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ZcashMeProfile {
    pub username: String,
    #[serde(default)]
    pub display_name: Option<String>,
    pub address: String,
    #[serde(default)]
    pub address_verified: bool,
    #[serde(default)]
    pub zns_active: bool,
    #[serde(default)]
    pub last_verified_at: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub profile_image_url: Option<String>,
    #[serde(default)]
    pub links: Vec<ZcashMeLink>,
}

impl ZcashMeProfile {
    /// True if the directory address carries a Zcash mainnet prefix.
    #[must_use]
    pub fn is_mainnet_address(&self) -> bool {
        self.address.starts_with("u1")
            || self.address.starts_with("zs1")
            || self.address.starts_with("t1")
    }

    /// True if the directory address carries a Zcash testnet prefix.
    #[must_use]
    pub fn is_testnet_address(&self) -> bool {
        self.address.starts_with("utest1")
            || self.address.starts_with("ztestsapling1")
            || self.address.starts_with("tm")
    }
}

/// Errors produced while querying Zcash.me over [`PrivateHttp`].
#[derive(Debug, thiserror::Error)]
pub enum ZcashMeError {
    #[error("invalid Zcash.me username: {0}")]
    InvalidUsername(String),
    #[error("Zcash.me private HTTP transport failed: {0}")]
    Transport(#[from] HttpRequestError),
    #[error("Zcash.me directory temporarily unavailable: {0}")]
    ServiceUnavailable(String),
    #[error("Zcash.me directory returned HTTP {0}")]
    HttpStatus(StatusCode),
    #[error("Zcash.me directory returned invalid JSON: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Deserialize)]
struct ApiErrorBody {
    error: Option<String>,
}

/// Client for Zcash.me public profile lookups over [`PrivateHttp`].
pub struct ZcashMeClient<T> {
    transport: T,
    base_url: String,
}

impl<T: PrivateHttp> ZcashMeClient<T> {
    /// Builds a client pointing at `https://zcash.me`.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            base_url: ZCASHME_BASE_URL.to_owned(),
        }
    }

    /// Builds a client with a custom HTTPS base URL (trimmed of trailing `/`).
    pub fn with_base_url(transport: T, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        Self {
            transport,
            base_url,
        }
    }

    #[must_use]
    pub fn routing_mode(&self) -> RoutingMode {
        self.transport.routing_mode()
    }

    /// Looks up a public Zcash.me profile by username via `GET /api/lookup/{username}`.
    ///
    /// Returns `Ok(None)` when the directory reports `404` (`not_found` or `no_address`).
    pub async fn lookup(&self, username: &str) -> Result<Option<ZcashMeProfile>, ZcashMeError> {
        let clean = username.trim();
        if !is_safe_username_segment(clean) {
            return Err(ZcashMeError::InvalidUsername(username.to_owned()));
        }
        let url: Uri = format!("{}/api/lookup/{clean}", self.base_url)
            .parse()
            .map_err(|_| ZcashMeError::InvalidUsername(username.to_owned()))?;

        let response = self.transport.get(url).await?;
        match response.status {
            StatusCode::OK => {
                let profile: ZcashMeProfile = serde_json::from_slice(&response.body)?;
                Ok(Some(profile))
            }
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::SERVICE_UNAVAILABLE => {
                let code = serde_json::from_slice::<ApiErrorBody>(&response.body)
                    .ok()
                    .and_then(|body| body.error)
                    .unwrap_or_else(|| "service_unavailable".to_owned());
                Err(ZcashMeError::ServiceUnavailable(code))
            }
            status => Err(ZcashMeError::HttpStatus(status)),
        }
    }
}

/// Strictly validates a username URL path segment so callers cannot inject slashes or queries.
fn is_safe_username_segment(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}
