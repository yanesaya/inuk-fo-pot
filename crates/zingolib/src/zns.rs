#![forbid(unsafe_code)]

//! Private Zcash Name Service (ZNS) resolution and Zcash.me recipient verification.
//!
//! Every network call flows through [`PrivateHttp`], backed in production by
//! [`zl_netutils::NetworkAccess`] over the in-process Nym mixnet. When the
//! mixnet is off, requests are refused with `HttpRequestError::SenderExposed`
//! rather than silently falling back to direct HTTP.

pub mod resolver;
pub mod transport;
pub mod types;
pub mod zcashme;

use std::collections::{HashMap, HashSet};

pub use resolver::{ZnsError, ZnsResolver};
pub use transport::{PrivateHttp, RoutingMode, TransportResponse};
pub use types::{
    Action, NameRecord, Page, ZnsNetwork, ZnsNetworkConfig, ZnsStatus, is_valid_name,
    normalize_name,
};
pub use zcashme::{ZCASHME_BASE_URL, ZcashMeClient, ZcashMeError, ZcashMeLink, ZcashMeProfile};

/// Outcome of the secondary Zcash.me profile lookup during pre-send verification.
///
/// Failures here never silently fabricate a profile; they are surfaced verbatim
/// alongside the resolved ZNS record so the sender can make an informed decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileLookupStatus {
    /// A public Zcash.me profile was found.
    Found(ZcashMeProfile),
    /// No public Zcash.me profile exists for this username (404).
    NotFound,
    /// Lookup failed (e.g. timeout, 503, invalid JSON); carries the error detail.
    Unavailable(String),
}

/// Complete pre-send verification card shown to the user before transaction confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecipientPreview {
    /// Canonical ZNS name that was resolved.
    pub name: String,
    /// Active ZNS binding (authoritative payment target address).
    pub zns_record: NameRecord,
    /// Target ZNS network (`Testnet` or `Mainnet`).
    pub network: ZnsNetwork,
    /// Routing posture used for the ZNS POST lookup.
    pub zns_routing: RoutingMode,
    /// Routing posture used for the Zcash.me GET lookup.
    pub profile_routing: RoutingMode,
    /// Zcash.me profile verification state.
    pub profile: ProfileLookupStatus,
    /// Explicit warning when the Zcash.me profile address belongs to a different
    /// Zcash network than the resolved ZNS address (e.g. mainnet `u1...` profile
    /// vs testnet `utest1...` ZNS target).
    pub network_warning: Option<String>,
}

/// Session-scoped cache mapping Zcash unified addresses to their resolved ZNS names.
///
/// Caching avoids issuing redundant mixnet reverse-lookup queries across repeated
/// history views or duplicate counterparties.
#[derive(Clone, Debug, Default)]
pub struct ReverseLookupCache {
    entries: HashMap<String, (std::time::Instant, Vec<NameRecord>)>,
}

impl ReverseLookupCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn get(&self, address: &str) -> Option<&[NameRecord]> {
        self.entries
            .get(address)
            .filter(|(t, _)| t.elapsed().as_secs() < 300)
            .map(|(_, v)| v.as_slice())
    }

    pub fn insert(&mut self, address: String, records: Vec<NameRecord>) {
        self.entries.retain(|_, (t, _)| t.elapsed().as_secs() < 300);
        self.entries
            .insert(address, (std::time::Instant::now(), records));
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .values()
            .filter(|(t, _)| t.elapsed().as_secs() < 300)
            .count()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Normalizes a user-typed ZNS handle (accepting optional leading `@` or `/`).
///
/// Returns `None` if the result does not satisfy canonical ZNS name grammar.
#[must_use]
pub fn parse_recipient_handle(raw: &str) -> Option<String> {
    let stripped = raw.trim().trim_start_matches(['@', '/']);
    let normalized = normalize_name(stripped);
    is_valid_name(&normalized).then_some(normalized)
}

/// Returns `true` if `address` is a Zcash unified address eligible for ZNS reverse lookup.
///
/// Transparent and legacy Sapling addresses are never registered in ZNS; skipping
/// them avoids unnecessary network queries and metadata exposure.
#[must_use]
pub fn is_zns_lookup_address(address: &str) -> bool {
    valid_address(address, ZnsNetwork::Testnet) || valid_address(address, ZnsNetwork::Mainnet)
}

fn valid_address(address: &str, network: ZnsNetwork) -> bool {
    use crate::config::ChainType;
    use zcash_keys::address::UnifiedAddress;
    let chain = match network {
        ZnsNetwork::Testnet => ChainType::Testnet,
        ZnsNetwork::Mainnet => ChainType::Mainnet,
    };
    UnifiedAddress::decode(&chain, address).is_ok()
}

/// Resolves a ZNS name via Nym POST and enriches it with a Zcash.me profile via Nym GET.
///
/// Never substitutes a Zcash.me mainnet address for a ZNS testnet address; emits an
/// explicit `network_warning` when the profile belongs to a different network.
pub async fn resolve_recipient_preview<T: PrivateHttp>(
    resolver: &ZnsResolver<T>,
    zcashme: &ZcashMeClient<T>,
    raw_name: &str,
) -> Result<RecipientPreview, ZnsError> {
    let canonical = parse_recipient_handle(raw_name).ok_or(ZnsError::InvalidInput(
        "invalid ZNS name (expected 1-63 ASCII letters or digits)",
    ))?;
    let Some(zns_record) = resolver.resolve_name(&canonical).await? else {
        return Err(ZnsError::NameNotFound(canonical));
    };

    if zns_record.name != canonical || !valid_address(&zns_record.address, resolver.network()) {
        return Err(ZnsError::InvalidInput("ZNS name or network mismatch"));
    }
    let profile = match zcashme.lookup(&zns_record.name).await {
        Ok(Some(profile))
            if profile
                .username
                .trim_start_matches('@')
                .eq_ignore_ascii_case(&canonical) =>
        {
            ProfileLookupStatus::Found(profile)
        }
        Ok(Some(_)) => {
            ProfileLookupStatus::Unavailable("Directory name differs from ZNS".to_string())
        }
        Ok(None) => ProfileLookupStatus::NotFound,
        Err(error) => ProfileLookupStatus::Unavailable(error.to_string()),
    };

    let network_warning = match (&profile, resolver.network()) {
        (ProfileLookupStatus::Found(p), ZnsNetwork::Testnet) if p.is_mainnet_address() => {
            Some(
                "Zcash.me directory profile carries a mainnet address (informational identity only); payment strictly uses the resolved ZNS testnet address."
                    .to_owned(),
            )
        }
        (ProfileLookupStatus::Found(p), ZnsNetwork::Mainnet) if p.is_testnet_address() => {
            Some(
                "Zcash.me directory profile carries a testnet address while resolving on mainnet; verify the target address carefully."
                    .to_owned(),
            )
        }
        (ProfileLookupStatus::Found(p), ZnsNetwork::Mainnet) if p.address != zns_record.address => {
            Some(
                "Zcash.me profile address differs from the on-chain ZNS binding; verify the recipient before confirming."
                    .to_owned(),
            )
        }
        _ => None,
    };

    Ok(RecipientPreview {
        name: zns_record.name.clone(),
        zns_record,
        network: resolver.network(),
        zns_routing: resolver.routing_mode(),
        profile_routing: zcashme.routing_mode(),
        profile,
        network_warning,
    })
}

/// Enriches a batch of counterparty addresses via ZNS reverse lookup over Nym.
///
/// Deduplicates addresses, skips non-unified addresses, and consults/updates `cache`
/// so each unique counterparty is queried at most once per session.
pub async fn enrich_addresses_reverse<T: PrivateHttp>(
    resolver: &ZnsResolver<T>,
    addresses: impl IntoIterator<Item = String>,
    cache: &mut ReverseLookupCache,
) -> HashMap<String, Result<Vec<NameRecord>, String>> {
    let unique: HashSet<String> = addresses
        .into_iter()
        .filter(|addr| valid_address(addr, resolver.network()))
        .collect();

    let mut results = HashMap::with_capacity(unique.len());
    for address in unique {
        if let Some(cached) = cache.get(&address) {
            results.insert(address, Ok(cached.to_vec()));
            continue;
        }
        match resolver.resolve_address(&address).await {
            Ok(records) => {
                cache.insert(address.clone(), records.clone());
                results.insert(address, Ok(records));
            }
            Err(error) => {
                results.insert(address, Err(error.to_string()));
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http::StatusCode;
    use zl_netutils::uplink::HttpRequestError;

    use super::transport::mock::MockHttp;
    use super::*;

    const TEST_ADDR: &str = "utest1ht8rwfa5jrac5j3yth40n64wlfhm45xnyxhnfgtxv2a6cz2yd3k0cpsupj83qael3zhm7avqtjcrrxkcm378p6xfd5jqav2hzs9d67sc";

    #[tokio::test]
    async fn reject_wrong_name_bad_address_and_bad_envelope() {
        let response = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"name":"other","address":"{TEST_ADDR}","txid":"tx","height":42,"last_action":"claim","expires_at":"none"}}}}"#
        );
        let mock = MockHttp::new([
            MockHttp::ok_json(&response),
            MockHttp::ok_json(r#"{"jsonrpc":"1.0","id":2,"result":null}"#),
        ]);
        let r = ZnsResolver::testnet(mock.clone());
        assert!(r.resolve_address("utest1invalid").await.is_err());
        assert!(mock.recorded().is_empty());
        assert!(matches!(
            resolve_recipient_preview(&r, &ZcashMeClient::new(mock.clone()), "alice").await,
            Err(ZnsError::InvalidInput(_))
        ));
        assert_eq!(mock.recorded().len(), 1);
        assert!(matches!(
            r.resolve_name("alice").await,
            Err(ZnsError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn resolve_name_happy_path_and_invalid_name_skips_network() {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"name":"almatymeetup","address":"{TEST_ADDR}","txid":"97de0167b6a57471a73c8d2330143183e62cd6133d0a29d0d985ebcbb391042a","height":4756701,"last_action":"claim","expires_at":"1829098142"}}}}"#
        );
        let mock = MockHttp::new([MockHttp::ok_json(&body)]);
        let resolver = ZnsResolver::testnet(mock.clone());

        // Invalid name must return Ok(None) without touching the transport.
        assert_eq!(resolver.resolve_name("bad name!").await.unwrap(), None);
        assert!(mock.recorded().is_empty());

        let record = resolver
            .resolve_name("  AlmatyMeetup ")
            .await
            .unwrap()
            .expect("record");
        assert_eq!(record.name, "almatymeetup");
        assert_eq!(record.address, TEST_ADDR);
        assert_eq!(record.last_action, Action::Claim);

        let recorded = mock.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].method, "POST");
        assert_eq!(recorded[0].url, "https://light.zcash.me/zns-testnet");
    }

    #[tokio::test]
    async fn resolve_name_null_and_error_cases() {
        let mock = MockHttp::new([
            MockHttp::ok_json(r#"{"jsonrpc":"2.0","id":1,"result":null}"#),
            MockHttp::ok_json(
                r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32602,"message":"bad params"}}"#,
            ),
            MockHttp::ok_json(r#"{"jsonrpc":"2.0","id":999,"result":null}"#),
            MockHttp::ok_json("not json"),
            Err(HttpRequestError::Deadline(Duration::from_secs(10))),
            Err(HttpRequestError::SenderExposed),
        ]);
        let resolver = ZnsResolver::testnet(mock);

        assert_eq!(resolver.resolve_name("ghost").await.unwrap(), None);
        assert!(matches!(
            resolver.resolve_name("ghost").await,
            Err(ZnsError::Rpc { code: -32602, .. })
        ));
        assert!(matches!(
            resolver.resolve_name("ghost").await,
            Err(ZnsError::ResponseIdMismatch {
                expected: 3,
                actual: Some(999)
            })
        ));
        assert!(matches!(
            resolver.resolve_name("ghost").await,
            Err(ZnsError::Json(_))
        ));
        assert!(matches!(
            resolver.resolve_name("ghost").await,
            Err(ZnsError::Transport(HttpRequestError::Deadline(_)))
        ));
        assert!(matches!(
            resolver.resolve_name("ghost").await,
            Err(ZnsError::Transport(HttpRequestError::SenderExposed))
        ));
    }

    #[tokio::test]
    async fn verify_checks_builtin_testnet_viewing_key() {
        let good = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"synced_height":4761647,"synced":true,"viewing_key":"{}","treasury_address":"utest1..."}}}}"#,
            ZnsNetwork::Testnet.config().viewing_key
        );
        let bad = r#"{"jsonrpc":"2.0","id":2,"result":{"synced_height":1,"synced":true,"viewing_key":"uviewtest1wrong"}}"#;
        let mock = MockHttp::new([MockHttp::ok_json(&good), MockHttp::ok_json(bad)]);
        let resolver = ZnsResolver::testnet(mock);

        let status = resolver.verify().await.expect("valid viewing key");
        assert_eq!(status.synced_height, 4_761_647);

        let mismatch = resolver.verify().await;
        assert!(matches!(
            mismatch,
            Err(ZnsError::ViewingKeyMismatch {
                network: ZnsNetwork::Testnet
            })
        ));
    }

    #[tokio::test]
    async fn reverse_lookup_handles_multiple_names_and_cache_deduplication() {
        let body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"items":[
                {{"name":"almatymeetup","address":"{TEST_ADDR}","txid":"tx1","height":4756701,"last_action":"claim","expires_at":"1829098142"}},
                {{"name":"almatyvoter","address":"{TEST_ADDR}","txid":"tx2","height":4756391,"last_action":"claim","expires_at":"1829090634"}}
            ],"total":2,"limit":50,"offset":0}}}}"#
        );
        let mock = MockHttp::new([MockHttp::ok_json(&body)]);
        let resolver = ZnsResolver::testnet(mock.clone());
        let mut cache = ReverseLookupCache::new();

        // Duplicate unified addresses + a transparent address (must be skipped).
        let enriched = enrich_addresses_reverse(
            &resolver,
            vec![
                TEST_ADDR.to_owned(),
                TEST_ADDR.to_owned(),
                "tmBsTi2xWTjUdEXnuTceL7fecEQKeWaPDJd".to_owned(),
            ],
            &mut cache,
        )
        .await;

        assert_eq!(mock.recorded().len(), 1, "only one reverse lookup sent");
        assert_eq!(enriched.len(), 1);
        let names: Vec<&str> = enriched[TEST_ADDR]
            .as_ref()
            .unwrap()
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, vec!["almatymeetup", "almatyvoter"]);

        // Second call uses cache with zero extra network requests.
        let again =
            enrich_addresses_reverse(&resolver, vec![TEST_ADDR.to_owned()], &mut cache).await;
        assert_eq!(mock.recorded().len(), 1);
        assert_eq!(again[TEST_ADDR].as_ref().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn zcashme_lookup_parses_profile_and_handles_404_and_503() {
        let profile_json = r#"{
            "username": "yoshi",
            "display_name": "Yoshi",
            "address": "u1skw4xkth5hmf3rjackv2gw50",
            "address_verified": true,
            "zns_active": false,
            "last_verified_at": "2025-10-23T10:58:54.721199+00:00",
            "bio": "Zcash builder",
            "location": "Almaty",
            "profile_image_url": null,
            "links": [{"platform": "X", "label": "yoshi_v1", "url": "https://x.com/yoshi_v1"}]
        }"#;
        let mock = MockHttp::new([
            MockHttp::ok_json(profile_json),
            MockHttp::status_json(StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#),
            MockHttp::status_json(
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"error":"zns_unavailable"}"#,
            ),
        ]);
        let client = ZcashMeClient::new(mock.clone());

        let profile = client.lookup("yoshi").await.unwrap().expect("profile");
        assert_eq!(profile.username, "yoshi");
        assert!(profile.address_verified);
        assert!(profile.is_mainnet_address());
        assert_eq!(profile.links.len(), 1);
        assert_eq!(profile.links[0].url, "https://x.com/yoshi_v1");

        assert_eq!(client.lookup("missing").await.unwrap(), None);
        assert!(matches!(
            client.lookup("down").await,
            Err(ZcashMeError::ServiceUnavailable(code)) if code == "zns_unavailable"
        ));
        assert!(matches!(
            client.lookup("../escape").await,
            Err(ZcashMeError::InvalidUsername(_))
        ));
    }

    #[tokio::test]
    async fn recipient_preview_warns_on_mainnet_profile_for_testnet_zns() {
        let zns_body = format!(
            r#"{{"jsonrpc":"2.0","id":1,"result":{{"name":"yoshi","address":"{TEST_ADDR}","txid":"tx1","height":4756701,"last_action":"claim","expires_at":"none"}}}}"#
        );
        let profile_json = r#"{
            "username": "yoshi",
            "display_name": "Yoshi",
            "address": "u1mainnetaddress0000",
            "address_verified": true,
            "zns_active": true,
            "links": [{"platform": "X", "label": "yoshi_v1", "url": "https://x.com/yoshi_v1"}]
        }"#;
        let mock = MockHttp::new([
            MockHttp::ok_json(&zns_body),
            MockHttp::ok_json(profile_json),
        ]);
        let resolver = ZnsResolver::testnet(mock.clone());
        let zcashme = ZcashMeClient::new(mock);

        let preview = resolve_recipient_preview(&resolver, &zcashme, "@Yoshi")
            .await
            .expect("preview");
        assert_eq!(preview.zns_record.address, TEST_ADDR);
        assert!(matches!(preview.profile, ProfileLookupStatus::Found(_)));
        assert!(
            preview
                .network_warning
                .as_deref()
                .is_some_and(|w| w.contains("mainnet address"))
        );
    }

    /// Live E2E: exercises real Nym mixnet POST (ZNS Testnet verify, forward resolve,
    /// reverse lookup) and real Nym mixnet GET (Zcash.me public profile lookup).
    #[ignore = "live Nym mixnet + ZNS testnet + Zcash.me"]
    #[tokio::test(flavor = "multi_thread")]
    async fn live_nym_zns_and_zcashme_end_to_end() {
        use zl_netutils::NetworkAccess;
        use zl_netutils::uplink::{NymConfig, NymStatus};

        let access = NetworkAccess::start(Some(NymConfig::default()));
        let mut net_status = access.status();
        tokio::time::timeout(
            Duration::from_secs(90),
            net_status.wait_for(|s| matches!(s.nym, Some(NymStatus::Ready))),
        )
        .await
        .expect("Nym client ready within 90s")
        .expect("access alive");

        let resolver = ZnsResolver::testnet(&access);
        let zcashme = ZcashMeClient::new(&access);

        let status = resolver
            .verify()
            .await
            .expect("ZNS testnet viewing key verified over Nym POST");
        assert!(status.synced_height > 0);

        let preview = resolve_recipient_preview(&resolver, &zcashme, "craftsoldier")
            .await
            .expect("combined ZNS testnet POST + Zcash.me GET preview over Nym");
        assert!(preview.zns_record.address.starts_with("utest1"));
        assert!(matches!(
            preview.profile,
            ProfileLookupStatus::Found(ref p) if p.address_verified && !p.links.is_empty()
        ));
        assert!(preview.network_warning.is_some());

        let reverse = resolver
            .resolve_address(&preview.zns_record.address)
            .await
            .expect("ZNS reverse_lookup over Nym POST");
        assert!(
            reverse.iter().any(|r| r.name == "craftsoldier"),
            "reverse lookup must include craftsoldier: {reverse:?}"
        );

        access.shutdown().await;
    }
}
