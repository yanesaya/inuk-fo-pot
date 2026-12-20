#![forbid(unsafe_code)]

//! Standalone local GUI launcher for Zingo × Zcash Name Service (ZNS).
//!
//! Binds strictly to `127.0.0.1:<port>` and drives a real `zingolib::LightClient`
//! with in-process Nym mixnet routing for ZNS POST and Zcash.me GET lookups.

use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use zingolib::config::{ChainType, ClientConfig, WalletConfig};
use zingolib::lightclient::{DEFAULT_REQUEST_TIMEOUT, LightClient};
use zingolib::netutils::Indexer as _;
use zingolib::wallet::WalletSettings;
use zingolib::{PerformanceLevel, SyncConfig, TransparentAddressDiscovery};

#[derive(Parser, Debug)]
#[command(
    name = "zingo-gui",
    about = "Local privacy-preserving Web GUI for ZingoLib × ZNS over Nym (Testnet TAZ)"
)]
struct Args {
    /// Target Zcash chain (`testnet` recommended; `mainnet` or `regtest`).
    #[arg(short, long, default_value = "testnet")]
    chain: String,
    /// Lightwalletd / zingod indexer URI.
    #[arg(long, default_value = "https://testnet.zec.rocks:443")]
    server: String,
    /// Wallet & Nym cache directory.
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Local loopback HTTP port (`127.0.0.1:<port>`).
    #[arg(short, long, default_value_t = 8787)]
    port: u16,
    /// Start in offline mode (no indexer or Nym connection).
    #[arg(long, default_value_t = false)]
    offline: bool,
    /// Skip automatic wallet sync at startup.
    #[arg(long, default_value_t = true)]
    nosync: bool,
}

fn parse_chain(raw: &str) -> Result<ChainType, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "testnet" => Ok(ChainType::Testnet),
        other => Err(format!("unsupported chain `{other}` (Testnet only)")),
    }
}

// Seam justification (ADR 0030): `zingo-gui` is the standalone binary entry point
// that hosts the local loopback HTTP GUI server and owns the single tokio runtime.
#[allow(clippy::disallowed_methods)]
#[tokio::main]
async fn main() -> ExitCode {
    zingolib::netutils::ensure_default_crypto_provider();
    let args = Args::parse();

    let chain_type = match parse_chain(&args.chain) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let data_dir = args.data_dir.unwrap_or_else(|| {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("zingo-zns-gui")
            .join(&args.chain)
    });
    if let Err(e) = std::fs::create_dir_all(&data_dir) {
        eprintln!("Error creating data directory {}: {e}", data_dir.display());
        return ExitCode::FAILURE;
    }

    let server_uri: Option<http::Uri> = if args.offline {
        None
    } else {
        match args.server.parse() {
            Ok(uri) => Some(uri),
            Err(e) => {
                eprintln!("Error parsing --server `{}`: {e}", args.server);
                return ExitCode::FAILURE;
            }
        }
    };

    let wallet_settings = WalletSettings {
        sync_config: SyncConfig {
            transparent_address_discovery: TransparentAddressDiscovery::minimal(),
            performance_level: PerformanceLevel::High,
            shutdown_on_completion: false,
        },
        min_confirmations: NonZeroU32::try_from(1).expect("non-zero"),
    };

    let wallet_path = data_dir.join(zingolib::config::DEFAULT_WALLET_NAME);
    let wallet_config = if wallet_path.exists() {
        println!("Loading Testnet wallet");
        WalletConfig::Read
    } else {
        println!(
            "Creating new {chain_type:?} wallet in {}",
            data_dir.display()
        );
        let chain_height = match server_uri.clone() {
            Some(uri) => match zingolib::netutils::indexer_channel(uri).await {
                Ok(channel) => zingolib::netutils::GrpcIndexer::over_channel(channel)
                    .get_latest_block(DEFAULT_REQUEST_TIMEOUT)
                    .await
                    .map(|b| b.height as u32)
                    .unwrap_or_else(|_| zingolib::config::lib_birthday(chain_type)),
                Err(_) => zingolib::config::lib_birthday(chain_type),
            },
            None => zingolib::config::lib_birthday(chain_type),
        };
        WalletConfig::NewSeed {
            no_of_accounts: NonZeroU32::try_from(1).expect("non-zero"),
            chain_height,
            wallet_settings,
        }
    };

    let nym_cache_dir = data_dir.join("nym");
    #[cfg(feature = "nym")]
    let nym_config = Some(zingolib::netutils::NymConfig {
        cache: Some(nym_cache_dir.clone()),
    });
    #[cfg(not(feature = "nym"))]
    let nym_config = None;

    let mut builder = ClientConfig::builder()
        .set_chain_type(chain_type)
        .set_nym(nym_config)
        .set_wallet_dir(data_dir.clone())
        .set_wallet_config(wallet_config);
    if let Some(uri) = server_uri {
        builder = builder.set_indexer_uri(uri);
    }

    let config = match builder.build() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error building client config: {e}");
            return ExitCode::FAILURE;
        }
    };

    let mut client = match LightClient::new(config, false).await {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Error starting LightClient: {e}");
            return ExitCode::FAILURE;
        }
    };
    client.save_task().await;
    if !args.nosync && !args.offline {
        let _ = client.sync().await;
    }

    let state = zingolib_cli::gui::GuiState::new(client, nym_cache_dir);
    if let Err(e) = zingolib_cli::gui::serve(state, args.port).await {
        eprintln!("GUI server error: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
