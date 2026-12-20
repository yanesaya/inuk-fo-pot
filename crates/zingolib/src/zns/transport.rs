//! Abstract privacy-preserving HTTP transport for ZNS and Zcash.me clients.
//!
//! Production callers pass [`zl_netutils::NetworkAccess`], which routes every
//! HTTPS GET/POST through a fresh Nym exit and refuses with
//! [`HttpRequestError::SenderExposed`] if the mixnet is off. Unit tests supply
//! [`mock::MockHttp`] to exercise protocol parsing and error handling offline.

use std::fmt;
use std::future::Future;

use http::{StatusCode, Uri};
use zl_netutils::NetworkAccess;
use zl_netutils::uplink::HttpRequestError;

/// Explicit routing posture surfaced to users alongside resolution results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutingMode {
    /// Every request traverses a fresh Nym mixnet exit (no direct IP exposure).
    NymMixnet,
    /// In-memory test double (unit tests only).
    #[cfg(test)]
    Mock,
}

impl fmt::Display for RoutingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NymMixnet => f.write_str("nym-mixnet"),
            #[cfg(test)]
            Self::Mock => f.write_str("mock"),
        }
    }
}

/// Owned HTTP response payload returned by [`PrivateHttp`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportResponse {
    pub status: StatusCode,
    pub body: Vec<u8>,
}

/// Minimal async HTTP transport interface for privacy-routed directory lookups.
pub trait PrivateHttp: Send + Sync {
    /// Reports how requests on this transport are routed.
    fn routing_mode(&self) -> RoutingMode;

    /// Performs an HTTPS GET request.
    fn get(
        &self,
        url: Uri,
    ) -> impl Future<Output = Result<TransportResponse, HttpRequestError>> + Send;

    /// Performs an HTTPS POST request with `Content-Type: application/json`.
    fn post_json(
        &self,
        url: Uri,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<TransportResponse, HttpRequestError>> + Send;
}

impl PrivateHttp for NetworkAccess {
    fn routing_mode(&self) -> RoutingMode {
        RoutingMode::NymMixnet
    }

    async fn get(&self, url: Uri) -> Result<TransportResponse, HttpRequestError> {
        let response = NetworkAccess::get(self, url).await?;
        Ok(TransportResponse {
            status: response.status,
            body: response.body.to_vec(),
        })
    }

    async fn post_json(
        &self,
        url: Uri,
        body: Vec<u8>,
    ) -> Result<TransportResponse, HttpRequestError> {
        let response = NetworkAccess::post(self, url, "application/json", body).await?;
        Ok(TransportResponse {
            status: response.status,
            body: response.body.to_vec(),
        })
    }
}

impl<T: PrivateHttp + ?Sized> PrivateHttp for &T {
    fn routing_mode(&self) -> RoutingMode {
        (*self).routing_mode()
    }

    fn get(
        &self,
        url: Uri,
    ) -> impl Future<Output = Result<TransportResponse, HttpRequestError>> + Send {
        (*self).get(url)
    }

    fn post_json(
        &self,
        url: Uri,
        body: Vec<u8>,
    ) -> impl Future<Output = Result<TransportResponse, HttpRequestError>> + Send {
        (*self).post_json(url, body)
    }
}

#[cfg(test)]
pub mod mock {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use http::{StatusCode, Uri};
    use zl_netutils::uplink::HttpRequestError;

    use super::{PrivateHttp, RoutingMode, TransportResponse};

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct RecordedRequest {
        pub method: &'static str,
        pub url: String,
        pub body: Vec<u8>,
    }

    /// Scripted in-memory [`PrivateHttp`] double for deterministic unit tests.
    #[derive(Clone, Default)]
    pub struct MockHttp {
        responses: Arc<Mutex<VecDeque<Result<TransportResponse, HttpRequestError>>>>,
        recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    }

    impl MockHttp {
        pub fn new(
            responses: impl IntoIterator<Item = Result<TransportResponse, HttpRequestError>>,
        ) -> Self {
            Self {
                responses: Arc::new(Mutex::new(responses.into_iter().collect())),
                recorded: Arc::new(Mutex::new(Vec::new())),
            }
        }

        pub fn ok_json(body: &str) -> Result<TransportResponse, HttpRequestError> {
            Ok(TransportResponse {
                status: StatusCode::OK,
                body: body.as_bytes().to_vec(),
            })
        }

        pub fn status_json(
            status: StatusCode,
            body: &str,
        ) -> Result<TransportResponse, HttpRequestError> {
            Ok(TransportResponse {
                status,
                body: body.as_bytes().to_vec(),
            })
        }

        pub fn recorded(&self) -> Vec<RecordedRequest> {
            self.recorded.lock().expect("mock lock").clone()
        }

        fn pop(&self) -> Result<TransportResponse, HttpRequestError> {
            self.responses
                .lock()
                .expect("mock lock")
                .pop_front()
                .expect("MockHttp ran out of scripted responses")
        }
    }

    impl PrivateHttp for MockHttp {
        fn routing_mode(&self) -> RoutingMode {
            RoutingMode::Mock
        }

        async fn get(&self, url: Uri) -> Result<TransportResponse, HttpRequestError> {
            self.recorded
                .lock()
                .expect("mock lock")
                .push(RecordedRequest {
                    method: "GET",
                    url: url.to_string(),
                    body: Vec::new(),
                });
            self.pop()
        }

        async fn post_json(
            &self,
            url: Uri,
            body: Vec<u8>,
        ) -> Result<TransportResponse, HttpRequestError> {
            self.recorded
                .lock()
                .expect("mock lock")
                .push(RecordedRequest {
                    method: "POST",
                    url: url.to_string(),
                    body,
                });
            self.pop()
        }
    }
}
