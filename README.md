# Private ZNS & Recipient Verification in ZingoLib

**inuk-fo-pot** · Zcash Build Weekend · Zcash Testnet (TAZ)

- **Demo** · [Watch the Testnet walkthrough on Telegram (2:57)](https://t.me/zcashkz/595/1574)
- **Repository** · [yanesaya/inuk-fo-pot](https://github.com/yanesaya/inuk-fo-pot)
- **Challenge** · [Integrating Zcash Names into Zingo](https://buildz.cash/challenge/zingo)
- **Category** · Developer Tools & Infrastructure
- **License** · [MIT](LICENSE)

## 1. Team

| Team member | Role | Responsibilities |
|---|---|---|
| Samidulla Ashim | Rust & Network Engineering | Nym Mixnet transport, HTTPS POST support and network privacy tests |
| Sayat Nurzhan | Product Design & Frontend Engineering | Local wallet GUI, recipient review flow, Privacy Inspector and demo production |
| Azat Rakhimov | Wallet Integration & QA | ZNS and Zcash.me integration, CLI commands, reverse lookups and end-to-end testing |

## 2. Project Description

### What problem does this solve?
Shielded Zcash hides transaction values, memos, and addresses on-chain, **but** human-readable naming introduces a network-layer metadata leak:
- Resolving a recipient's Zcash Name Service (ZNS) handle or reverse-looking up counterparties in payment history over direct HTTPS reveals the user's IP address, timing, and social graph directly to the ZNS indexer and directory operators.
- Before this project, `zingolib`'s in-process Nym client (`zl-netutils`) only supported HTTP `GET` (for ZEC price fetches) and gRPC — not HTTP `POST`, which ZNS JSON-RPC 2.0 requires.
- Sending to a short handle without pre-send profile verification increases the risk of paying the wrong address or falling for handle confusion.

### Who is it for?
Zcash wallet users and developers building on `zingolib` / `zingolib-cli` who want human-readable names and pre-send identity verification **without** sending their own IP directly to naming services. The services can still correlate queries.

### How it works (what is implemented and working today)
1. **Nym HTTP `POST` Support in `zl-netutils` ([crates/netutils/src/uplink/access.rs](crates/netutils/src/uplink/access.rs)):**
   - Generalized `fetch()` to support arbitrary `http::Request<Full<Bytes>>` over `hyper` + `rustls` (with TLS session resumption disabled) on top of `NymClient::open_exit` (a new exit connection per call, with possible node reuse).
   - Added `NetworkAccess::post(url, content_type, body)` with strict `https`-only enforcement, 64 KiB request body limit, 1 MiB response body limit, minimal headers (`Content-Type`, `Accept: application/json`), and **strict mixnet-only enforcement** (`HttpRequestError::SenderExposed` when mixnet is off — never silently falls back to direct HTTP).
2. **Private ZNS & Zcash.me Client in `zingolib` ([crates/zingolib/src/zns.rs](crates/zingolib/src/zns.rs)):**
   - Abstract `PrivateHttp` trait implemented by `zl_netutils::NetworkAccess` in production (`RoutingMode::NymMixnet`) and `MockHttp` in deterministic unit tests.
   - `ZnsResolver<T>`: JSON-RPC 2.0 `status`, `verify` (pins the built-in ZNS Testnet registry viewing key), `resolve_name` (invalid names rejected locally with zero network traffic), and `reverse_lookup` / `resolve_address`.
   - `ZcashMeClient<T>`: public unauthenticated `GET https://zcash.me/api/lookup/{username}` over Nym returning display name, `address_verified`, directory-reported social links, bio, and location.
   - `resolve_recipient_preview`: combines ZNS resolution (Nym `POST`) + Zcash.me profile verification (Nym `GET`), explicitly surfaces routing mode, and emits an explicit network warning when a mainnet Zcash.me profile is paired with a testnet ZNS address (never substitutes the mainnet address for payment).
   - `enrich_addresses_reverse` + `ReverseLookupCache`: deduplicates counterparty addresses, skips non-unified addresses, and caches successful results for five minutes in memory to minimize mixnet queries and metadata exposure.
3. **CLI & Local Privacy Web GUI (`zingolib-cli` & `zingo-gui`):**
   - **CLI ([bin/cli/src/commands/zns.rs](bin/cli/src/commands/zns.rs)):** `zns verify`, `zns resolve <name>`, `zns reverse <address>`, `zns send <name> <amount> [memo]` (followed by `confirm` or `decline`), and `zns history`.
   - **Local Web GUI ([bin/cli/src/gui.rs](bin/cli/src/gui.rs), [bin/cli/src/bin/zingo-gui.rs](bin/cli/src/bin/zingo-gui.rs), [bin/cli/src/gui/index.html](bin/cli/src/gui/index.html)):** standalone Rust binary binding strictly to `127.0.0.1:<port>` with zero external CDN/font/script requests (local script policy, inline CSS permitted). Provides live Nym status & mixnet toggle, balance & receive address with faucet links, pre-send ZNS + Zcash.me verification card with two-phase **Confirm / Decline**, Nym reverse-lookup history & direct reverse lookup, and live ZNS viewing-key verification.

---

## 3. Zcash Integration & Privacy / Threat Model

### Zcash tools, libraries, and protocols used
- **`zingolib` / `zl-netutils` / `zingolib-cli`** (Rust light-wallet engine and CLI, workspace Rust 1.99.0).
- **In-process Nym Mixnet SDK (`nym-sdk =4.0.0`)** via `zl_netutils::nym::NymClient`, using `aws-lc-rs` for TLS (strictly respecting `zingolib`'s `deny.toml` policy — we did **not** add `zcashname-sdk` as a Cargo dependency because its `reqwest`/`rustls-tls` pulls `ring` and cannot route over Nym).
- **Zcash Name Service (ZNS) Testnet JSON-RPC 2.0:** `https://light.zcash.me/zns-testnet`.
- **Zcash.me Public Directory API:** `https://zcash.me/api/lookup/{username}`.
- **Network:** Zcash **Testnet (TAZ)** only.

### Honest four-layer privacy & security boundary
| Layer | What it guarantees | What it does **not** guarantee |
|---|---|---|
| **Zcash (Shielded Protocol)** | Hides transaction amounts, memos, and shielded sender/recipient addresses on-chain. | Does not hide network-layer IP metadata or off-chain naming queries. |
| **Nym Mixnet** | Routes ZNS and directory requests through a public exit connection (with TLS session resumption disabled). | Does not hide the *contents* of a query from the destination HTTPS server (ZNS resolver / Zcash.me) and adds mixnet latency. |
| **Application** | ZNS and profile lookups refuse direct HTTP. Payment preparation verifies the registry key and sync status, checks the indexer network and uses the resolved Testnet address. GUI consent expires in five minutes. Confirmation requires an active mixnet session. | Indexer connections, height, fee, chain checks and block sync use direct gRPC. A matching public key in status does not authenticate individual bindings. External links open outside Nym. |
| **Third Parties (ZNS Resolver & Zcash.me)** | Provide name-to-address bindings and public profile/social link attestations. | Must be trusted for directory accuracy and availability. Owning a ZNS name or Zcash.me profile does **not** prove unique real-world personhood. |

---

## 4. Installation

### Prerequisites
- **Rust toolchain:** `1.99.0` (pinned in [rust-toolchain.toml](rust-toolchain.toml) with `clippy` and `rustfmt`).
- **Build tools (for `aws-lc-sys` / `zstd-sys`):**
  - **Linux / WSL2 Ubuntu:** `sudo apt install -y build-essential cmake clang pkg-config git`
  - **Windows (native GNU, verified):** `rustup` (`x86_64-pc-windows-gnu`) + WinLibs MinGW-w64 (includes `gcc`, `g++`, `cmake`, `nasm`, `ninja`).
- **Zcash Testnet (TAZ) faucet** (for live wallet sends): `https://fauzec.com/` or `https://faucet.testnet.valargroup.dev`.

### Build steps
```bash
git clone https://github.com/yanesaya/inuk-fo-pot.git
cd inuk-fo-pot
cargo fetch --locked

# Build both CLI and Local Web GUI with default Nym mixnet capability
# (Add `--features zingolib/runtime-sapling-params` if you prefer not to embed Sapling params at compile time)
cargo build --locked -p zingolib-cli --bins
```

---

## 5. Running the Project

### Option A — Local Privacy Web GUI (Recommended for Demo)
```bash
cargo run --locked -p zingolib-cli --bin zingo-gui -- --chain testnet --server https://testnet.zec.rocks:443 --port 8787
```
Then open **http://127.0.0.1:8787** in your browser:
1. Wait for the top pill to turn green (**`Nym: ready`**).
2. Copy the Unified Testnet Receive Address (`utest1…`) and fund it with free TAZ from `https://fauzec.com/` or `https://faucet.testnet.valargroup.dev`, then click **Sync**.
3. On **Send & Verify**, enter `craftsoldier` and click **Verify via Nym** to inspect the resolved ZNS Testnet address, Zcash.me `[VERIFIED]` profile, verified social links, and mainnet-vs-testnet notice.
4. Click **Propose Send**, review the address, amount, memo and fee, then click **Decline & Cancel**. Confirmation broadcasts a real Testnet transaction. Do not confirm as part of a read-only test.
5. Switch to **History & Reverse**, then click **Refresh via Nym** to view payment history enriched with Nym reverse lookups or reverse-lookup any `utest1…` address directly.
6. Switch to **Privacy Inspector** to verify the ZNS viewing key or toggle Mixnet OFF in the header to demonstrate live `403 SenderExposed` refusal.

### Option B — Interactive CLI (`zingolib-cli`)
Start `zingolib-cli` on **Zcash Testnet** with a testnet indexer and enable the Nym mixnet:

```bash
cargo run --locked -p zingolib-cli --bin zingolib-cli -- --chain testnet --nosync --online --server https://testnet.zec.rocks:443
```

Inside the interactive REPL:

```text
# 1. Verify network posture (wait until `Nym: ready`)
network

# 2. Verify ZNS Testnet resolver viewing key via Nym POST
zns verify

# 3. Resolve a ZNS Testnet name via Nym POST + Zcash.me verified profile via Nym GET
zns resolve craftsoldier

# 4. Propose a shielded testnet send with pre-send recipient verification card
zns send craftsoldier 10000 "private zns test"
# -> Inspect ZNS address, Zcash.me verification status, links, routing mode, and fee
# -> Run `confirm` to broadcast over Nym or `decline` to cancel
decline

# 5. View payment history enriched with Nym-routed ZNS reverse lookups
zns history

# 6. Direct reverse lookup of any testnet unified address via Nym POST
zns reverse utest1ht8rwfa5jrac5j3yth40n64wlfhm45xnyxhnfgtxv2a6cz2yd3k0cpsupj83qael3zhm7avqtjcrrxkcm378p6xfd5jqav2hzs9d67sc
```

---

## 6. Testing

Run the checks below from the repository root (with `--features zingolib/runtime-sapling-params` where noted to skip embedding Sapling parameters in unit tests):

### Automated Unit & Contract Tests (Offline)
```bash
# 1. Module A: Nym POST transport unit tests (local TLS server, method/headers/body, deadline, body cap, mixnet-off refusal)
cargo test -p zl-netutils --features nym --lib uplink::access::tests -- --nocapture

# 2. Module B: ZNS resolver, Zcash.me client, recipient preview warnings, reverse-lookup deduplication & cache
cargo test -p zingolib --features nym,runtime-sapling-params --lib zns::tests -- --nocapture

# 3. Module C: CLI ZNS preview rendering, subcommand parsing, and all 108 upstream CLI invariants
cargo test -p zingolib-cli --features zingolib/runtime-sapling-params --lib commands::zns::tests -- --nocapture
cargo test -p zingolib-cli --features zingolib/runtime-sapling-params --lib commands::tests -- --nocapture

cargo test --locked -p zingolib-cli --features zingolib/runtime-sapling-params --lib gui::tests

# 4. Feature-matrix & FFI compilation checks (no-default-features + uniffi FFI crate)
cargo check -p zl-netutils --no-default-features
cargo check -p zingolib-cli --no-default-features --features zingolib/runtime-sapling-params
cargo check -p zingolib-ffi --features zingolib/runtime-sapling-params
```

### Live Nym Mixnet Integration Tests (Network Required)
```bash
# 5. Live Nym POST to ZNS Testnet `status` endpoint (verifies testnet viewing key over real mixnet)
cargo test -p zl-netutils --features nym --lib live_nym_post_reaches_zns_testnet_status -- --ignored --nocapture

# 6. Live Nym E2E: ZNS Testnet verify + resolve_name + reverse_lookup (POST) + Zcash.me lookup (GET)
cargo test -p zingolib --features nym,runtime-sapling-params --lib live_nym_zns_and_zcashme_end_to_end -- --ignored --nocapture
```

### Expected results

Offline suites should pass. Live tests marked ignored are invoked separately with the commands above. They need a working Internet connection, Nym, public ZNS Testnet and Zcash.me. They only query public data. The profile and name bindings can change. No test here proves absence of all network metadata or verifies a payment broadcast.

The GUI uses a per-launch token, local host checks, same-origin JSON commands and per-proposal consent. Keep the wallet directory private. Local processes and browser extensions with access to the page or the machine remain trusted. The browser can read balances, history and decrypted memos. The status response excludes pending payment details. A second tab can replace a proposal, invalidating the earlier confirmation. Check history before retrying an uncertain transmission.

## 7. Project Limitations

- **Zcash.me Mainnet vs. ZNS Testnet mismatch:** `https://zcash.me/api/lookup/{username}` indexes mainnet profiles (`u1…`), whereas ZNS Testnet (`https://light.zcash.me/zns-testnet`) resolves testnet unified addresses (`utest1…`). On Testnet, Zcash.me profiles are displayed strictly as informational identity context with an explicit warning, and payments always target the ZNS Testnet address.
- **Nym cold-start latency:** On a cold start without a warm topology cache (the nym subdirectory in the selected data directory), initializing the Nym client and completing its first self-ping can exceed 60 seconds on congested connections (causing the first request to time out with `Deadline(60s)` until `NymStatus::Ready`). Passing a cache directory or waiting for `Nym: ready` in `network` avoids cold-start timeouts.
- **UI scope:** Implemented in `zingolib`, `zl-netutils`, `zingolib-cli`, and the embedded local Rust web GUI (`zingo-gui`, loopback `127.0.0.1` only); Electron integration in `zingo-pc` and ZNS name minting (`zns-mint`) are out of scope for this MVP.
- **Reverse lookup scope:** Only unified addresses (`utest1…` / `u1…`) are queried against ZNS; transparent and legacy Sapling addresses are skipped intentionally.

---

## 8. Existing Work and AI Assistance

Our team began work on this integration during Zcash Build Weekend. We had no project-specific implementation before the event. We built on the existing open-source projects listed below.

### Reused / upstream code and licenses
- **Upstream `zingolib` (`zl-netutils`, `zingolib`, `zingolib-cli`, `zingolib-ffi`):** [github.com/zingolabs/zingolib](https://github.com/zingolabs/zingolib), licensed under the **MIT License** (original README preserved in [UPSTREAM_README.md](UPSTREAM_README.md)).
- **ZNS wire types, validation grammar, and testnet/mainnet registry constants:** Adapted from [github.com/zcashme/zns-resolver](https://github.com/zcashme/zns-resolver) (`sdk/rust`), dual-licensed under **MIT OR Apache-2.0** (reimplemented in [crates/zingolib/src/zns/types.rs](crates/zingolib/src/zns/types.rs) over `zl-netutils` Nym transport without `reqwest`/`ring`).
- **Zcash.me API schema reference:** Verified against [github.com/zcashme/directory](https://github.com/zcashme/directory), licensed under the **MIT License**.

### Team contributions
- Added HTTPS `POST` support, body/header hardening, and unit/live tests to `zl-netutils::uplink::NetworkAccess`.
- Designed and implemented the `zingolib::zns` privacy client (`PrivateHttp` abstraction, `ZnsResolver`, `ZcashMeClient`, `RecipientPreview`, `ReverseLookupCache`, `LightClient` methods, and unit + live Nym tests).
- Built the `zingolib-cli` `zns` command family (`verify`, `resolve`, `reverse`, `send`, `history`) and updated `zingolib-ffi` error mapping.
- Wrote architecture contracts, threat model documentation, and demo/test verification docs.

### AI assistance disclosure
AI coding assistants helped with implementation, refactoring, tests and documentation. Codex also assisted with defensive changes and demo production, including animation, editing and synthetic English narration.
