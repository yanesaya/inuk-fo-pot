# Module Contract (Zcash Build Weekend — Private ZNS in ZingoLib)

Frozen interface boundaries for parallel development across Dev 1–4.

## Module A — `nym_transport` (`crates/netutils/src/uplink/access.rs`)
- `HttpRequestError` (backwards-compatible alias `pub type HttpGetError = HttpRequestError`)
- `HttpResponse::from_vec(status: http::StatusCode, body: Vec<u8>) -> Self`
- `NetworkAccess::get(&self, url: Uri) -> Result<HttpResponse, HttpRequestError>`
- `NetworkAccess::post(&self, url: Uri, content_type: &'static str, body: impl Into<Bytes>) -> Result<HttpResponse, HttpRequestError>`
  - HTTPS only (`NotHttps`)
  - Request body cap: 64 KiB (`RequestBodyTooLarge`)
  - Response body cap: 1 MiB (`Body`)
  - Mixnet off -> `SenderExposed` (never falls back to direct HTTP)
  - Minimal headers: `Content-Type`, `Accept: application/json`

## Module B — `zns_privacy_client` (`crates/zingolib/src/zns/`)
- `PrivateHttp` trait (`routing_mode`, `get`, `post_json`) implemented by `zl_netutils::NetworkAccess` and `zns::transport::mock::MockHttp`
- `ZnsResolver<T: PrivateHttp>`: `testnet`, `for_network`, `with_endpoints`, `status`, `verify`, `resolve_name`, `reverse_lookup`, `resolve_address`
- `ZcashMeClient<T: PrivateHttp>`: `lookup(username)` over `GET https://zcash.me/api/lookup/{username}`
- High-level helpers:
  - `resolve_recipient_preview(&resolver, &zcashme, raw_name) -> Result<RecipientPreview, ZnsError>`
  - `enrich_addresses_reverse(&resolver, addresses, &mut cache) -> HashMap<String, Result<Vec<NameRecord>, String>>`
- `LightClient` methods (`#[cfg(feature = "nym")]`):
  - `zns_verify_resolver`
  - `zns_resolve_name`
  - `zns_reverse_lookup`
  - `zcashme_profile`
  - `zns_recipient_preview`
  - `zns_enrich_addresses`

## Module C — `cli_and_history` (`bin/cli/src/commands/zns.rs`)
- `zns verify`
- `zns resolve <name>`
- `zns reverse <address>`
- `zns send <name> <amount> [memo]` -> displays verification preview + creates proposal -> user runs `confirm` or `decline`
- `zns history` -> enriches `value_transfers` with deduplicated, session-cached reverse lookups via Nym

## Module D — `qa_docs_demo`
- Live Nym POST test: `cargo test -p zl-netutils --features nym live_nym_post_reaches_zns_testnet_status -- --ignored --nocapture`
- Unit tests:
  - `cargo test -p zl-netutils --features nym uplink::access::tests`
  - `cargo test -p zingolib --features nym zns::tests`
  - `cargo test -p zingolib-cli commands::zns::tests`
  - `cargo test -p zingolib-cli commands::tests`
