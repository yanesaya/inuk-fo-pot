//! ZNS wire types, name validation, and built-in network identity constants.
//!
//! Adapted from `zcashme/zns-resolver` (`sdk/rust`), licensed under MIT OR Apache-2.0.
//! Reimplemented over `zl-netutils` Nym transport to avoid pulling `reqwest`/`ring`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// ZNS target network. Defaults to Testnet per hackathon safety rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ZnsNetwork {
    #[default]
    Testnet,
    Mainnet,
}

/// Built-in resolver endpoints, registry viewing key, and mint treasury address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZnsNetworkConfig {
    pub urls: &'static [&'static str],
    pub viewing_key: &'static str,
    pub treasury_address: &'static str,
}

/// Built-in testnet registry identity and endpoint (from `zns-resolver/sdk/rust/src/networks.rs`).
pub const TESTNET_CONFIG: ZnsNetworkConfig = ZnsNetworkConfig {
    urls: &["https://light.zcash.me/zns-testnet"],
    viewing_key: "uviewtest1gkq78nsemsvs4qekadrv6qlqdmvcv2cct8k3c8cwycedpk90p8rtkx24qe8q73gg2ark8crqmmaavrerf7cxu0sp50an54crmeaalfxl72aetxnr89ksad4lvxzmnkyejhhwn65euzamt9wsukgfemeayhcesreasarmq600lfeju3qenh05e5e5cz6nhhsw3cfdcd3d08d0nxswxmkkxl2fq0hzv6t5dm3ftnz4y76236a49v3us4uq2tlsewf86tjtfwm6kue348me04rm7dw6uawv8myw7t5tyx2t453clhjz5f55lvh7hnvr8g8zt8lf4sy5rzq23ntp7g5ly6kyz2nkwfek06llhjtuz2fft9rg6cuuwg4n7299vajnmq6swg3sf563r0jjzuwuvfpjhmfmydar9dcu3fkuawt6u8qu08vhg5mthrcggrjuhht6f0perh0tqmdfrtgzvhjymay7h9ymvfxgd4r56uz6zrsf5gnvw5jy",
    treasury_address: "utest1tquw9k9qlsphhf30tau2qh758vfvf7xkvjea3rlc5mj4cjscgzfzgjeafjnl7r8tvv0akq3v2ze5q0azf4lnd4vf7kusrfensdsrr7tsgruvuqk0dv0hepnrk0pzgz3fj0mxc0lr29yf65nkwvw74gzep4792rkqa769lxl0sua09s0r",
};

/// Built-in mainnet registry identity and endpoints (from `zns-resolver/sdk/rust/src/networks.rs`).
pub const MAINNET_CONFIG: ZnsNetworkConfig = ZnsNetworkConfig {
    urls: &[
        "https://main.zcashnames.com",
        "https://light.zcash.me/zns-mainnet",
    ],
    viewing_key: "uview1209ld9y4fr2sel9q87kfjg7xm2sy53e3qf7dvcw3w8jwhhjpldl8z0vk0a6hveg4jk7xcn0rc9mr8yg77djfpc0uxrm5pqzt8q7ul4w0nvs3x5q9vmk9nm2crywtqaealek4mp47ur7ywu7g4g4xcdlwv6gnqzvu5panv5je2ps6rxmx4856unlt5wde8fpz8uhrqchmwhn2j252h3cyx5phad877xezerm6ex8l5kcfjw02ll7m0nspfufamh3ae9ea48395elptspnv6vvc70j2gcjrdze9syt8kpr2kc67flvg8687thdkpha7lpt9r4p9wjty90q2v2yjanqsr2zrecrqs7lfx9cpkmshf7jyh2vvwfqnyzwtpuy7p72hm2mjhperdafvm9u5rwa6s6urcy0uw30f687e3jnmas45qfqtwyz39kf6kxklfrdn7t4hkz56jegmlr8s8hwmt9wa8vz8zlmm76lrmzyj82nzpeqfu572njq",
    treasury_address: "u1f68wxdxsrswjl04kcc397a9ljedg88rl8dgazrk8l9v8jx6t3gqsktvqyvmc3ypgf4pum03q4ftvy5s0fe803nrxm8kw6dgzlvnv83nv",
};

impl ZnsNetwork {
    #[must_use]
    pub const fn config(self) -> &'static ZnsNetworkConfig {
        match self {
            Self::Testnet => &TESTNET_CONFIG,
            Self::Mainnet => &MAINNET_CONFIG,
        }
    }
}

/// An active name binding returned by the ZNS resolver.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct NameRecord {
    pub name: String,
    pub address: String,
    pub txid: String,
    pub height: u64,
    pub last_action: Action,
    /// `"none"` for no expiry, or a decimal Unix timestamp.
    pub expires_at: String,
}

/// Lifecycle action recorded by the ZNS resolver.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Claim,
    Update,
    Release,
    Sale,
    List,
    Auction,
    Delist,
}

/// Paginated response envelope returned by `list_names` and `reverse_lookup`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: u64,
    pub limit: u64,
    pub offset: u64,
}

/// Current ZNS resolver sync status and registry identity.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct ZnsStatus {
    #[serde(default)]
    pub synced_height: u64,
    pub synced: Option<bool>,
    pub viewing_key: String,
    pub treasury_address: Option<String>,
}

/// Trims whitespace and lowercases ASCII letters.
#[must_use]
pub fn normalize_name(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

/// Checks canonical ZNS name grammar: 1–63 lowercase ASCII letters or digits.
#[must_use]
pub fn is_valid_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

#[derive(Serialize)]
pub(crate) struct RpcRequest<'a, P> {
    pub(crate) jsonrpc: &'static str,
    pub(crate) id: u64,
    pub(crate) method: &'a str,
    pub(crate) params: P,
}

#[derive(Deserialize)]
pub(crate) struct RpcResponse {
    pub(crate) jsonrpc: String,
    pub(crate) id: Option<u64>,
    #[serde(default)]
    pub(crate) result: Value,
    pub(crate) error: Option<RpcFault>,
}

#[derive(Deserialize)]
pub(crate) struct RpcFault {
    pub(crate) code: i64,
    pub(crate) message: String,
}

#[derive(Serialize)]
pub(crate) struct EmptyParams {}

#[derive(Serialize)]
pub(crate) struct ResolveParams {
    pub(crate) query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) offset: Option<u64>,
}

#[derive(Serialize)]
pub(crate) struct ReverseLookupParams<'a> {
    pub(crate) address: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) offset: Option<u64>,
}
