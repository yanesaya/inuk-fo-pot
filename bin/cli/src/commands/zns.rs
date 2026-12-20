//! CLI commands for private Zcash Name Service (ZNS) resolution, pre-send
//! Zcash.me recipient verification, and Nym-routed reverse lookup in history.

use super::CommandError;
use zingolib::lightclient::LightClient;

/// Subcommands of `zns`.
#[derive(clap::Subcommand, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ZnsSubCommand {
    /// Verify the ZNS resolver's built-in registry viewing key over Nym.
    Verify,
    /// Resolve a ZNS name (Nym POST) and fetch its Zcash.me profile (Nym GET).
    Resolve {
        /// ZNS name (optional leading `@` or `/`).
        name: String,
    },
    /// Reverse-lookup a Zcash unified address via ZNS over Nym.
    Reverse {
        /// Zcash unified address (`utest1...` or `u1...`).
        address: String,
    },
    /// Resolve a ZNS name, show its Zcash.me verification preview, and propose a send
    /// (follow with `confirm` to broadcast or `decline` to cancel).
    Send {
        /// Recipient ZNS name (optional leading `@` or `/`).
        name: String,
        /// Amount in zatoshis.
        amount: u64,
        /// Optional shielded memo.
        memo: Option<String>,
    },
    /// Show payment history enriched with ZNS names via Nym reverse lookup.
    History,
}

#[cfg(not(feature = "nym"))]
pub(crate) async fn run(
    _sub: ZnsSubCommand,
    _lightclient: &mut LightClient,
) -> Result<String, CommandError> {
    Err(CommandError::NotYetTyped(
        "This build has no ZNS support: ZNS and Zcash.me lookups travel only over the Nym \
         mixnet, and this build switched off the default `nym` feature. Rebuild with default \
         features (or `--features nym`)."
            .into(),
    ))
}

#[cfg(feature = "nym")]
fn map_zns_client_error(error: zingolib::lightclient::error::LightClientError) -> CommandError {
    use zingolib::lightclient::error::LightClientError;
    use zingolib::netutils::HttpRequestError;
    use zingolib::zns::{ZcashMeError, ZnsError};

    match &error {
        LightClientError::Offline => CommandError::NotYetTyped(
            "Offline: ZNS lookups require an online session with Nym mixnet enabled. Run `network on` first."
                .into(),
        ),
        LightClientError::ZnsError(ZnsError::Transport(HttpRequestError::SenderExposed))
        | LightClientError::ZcashMeError(ZcashMeError::Transport(
            HttpRequestError::SenderExposed,
        )) => CommandError::NotYetTyped(
            "Mixnet is off: ZNS and Zcash.me requests are refused to avoid exposing your IP (no direct HTTP fallback). Run `network on` first."
                .into(),
        ),
        _ => super::not_yet_typed(error),
    }
}

#[cfg(feature = "nym")]
pub(crate) async fn run(
    sub: ZnsSubCommand,
    lightclient: &mut LightClient,
) -> Result<String, CommandError> {
    match sub {
        ZnsSubCommand::Verify => {
            let status = lightclient
                .zns_verify_resolver()
                .await
                .map_err(map_zns_client_error)?;
            Ok(format!(
                "ZNS resolver verified (routing: nym-mixnet)\n  synced: {:?}\n  synced_height: {}\n  viewing_key: {}",
                status.synced, status.synced_height, status.viewing_key
            ))
        }
        ZnsSubCommand::Resolve { name } => {
            let preview = lightclient
                .zns_recipient_preview(&name)
                .await
                .map_err(map_zns_client_error)?;
            Ok(render_recipient_preview(&preview))
        }
        ZnsSubCommand::Reverse { address } => {
            let records = lightclient
                .zns_reverse_lookup(&address)
                .await
                .map_err(map_zns_client_error)?;
            if records.is_empty() {
                Ok(format!(
                    "No active ZNS names bound to {address} (routing: nym-mixnet)"
                ))
            } else {
                let names: Vec<String> = records
                    .iter()
                    .map(|r| {
                        format!(
                            "{} (height {}, expires_at: {})",
                            r.name, r.height, r.expires_at
                        )
                    })
                    .collect();
                Ok(format!(
                    "ZNS reverse lookup (routing: nym-mixnet)\n  address: {address}\n  names:\n    - {}",
                    names.join("\n    - ")
                ))
            }
        }
        ZnsSubCommand::Send { name, amount, memo } => {
            if !lightclient.is_online() {
                return Err(map_zns_client_error(
                    zingolib::lightclient::error::LightClientError::Offline,
                ));
            }
            let preview = lightclient
                .checked_payment_preview(&name)
                .await
                .map_err(map_zns_client_error)?;
            propose_for_preview(lightclient, &preview, amount, memo).await
        }
        ZnsSubCommand::History => {
            let transfers = lightclient
                .value_transfers(false)
                .await
                .map_err(super::not_yet_typed)?;
            if transfers.is_empty() {
                return Ok("No value transfers recorded in this wallet.".to_owned());
            }

            let addresses: Vec<String> = transfers
                .iter()
                .filter_map(|vt| vt.recipient_address.clone())
                .collect();

            let enriched = lightclient
                .zns_history_names(addresses)
                .await
                .map_err(map_zns_client_error)?;
            Ok(format_history_lines(&transfers, &enriched))
        }
    }
}

#[cfg(feature = "nym")]
async fn propose_for_preview(
    lightclient: &mut LightClient,
    preview: &zingolib::zns::RecipientPreview,
    amount: u64,
    memo: Option<String>,
) -> Result<String, CommandError> {
    use zcash_address::ZcashAddress;
    use zingolib::data::receivers::{Receiver, transaction_request_from_receivers};
    use zingolib::utils::conversion::zatoshis_from_u64;
    use zingolib::wallet::utils::memo_bytes_from_string;

    let recipient_address = ZcashAddress::try_from_encoded(&preview.zns_record.address)
        .map_err(|e| super::usage("zns", e))?;
    let value = zatoshis_from_u64(amount).map_err(|e| super::usage("zns", e))?;
    let memo_bytes = match memo {
        Some(text) => Some(memo_bytes_from_string(text).map_err(|e| super::usage("zns", e))?),
        None => None,
    };
    if !recipient_address.can_receive_memo() && memo_bytes.is_some() {
        return Err(super::usage(
            "zns",
            "cannot attach a memo to a transparent address",
        ));
    }

    let request = transaction_request_from_receivers(vec![Receiver {
        recipient_address,
        amount: value,
        memo: memo_bytes,
    }])
    .map_err(|e| super::usage("zns", e))?;

    let proposal = lightclient
        .propose_send(request, zip32::AccountId::ZERO)
        .await
        .map_err(super::not_yet_typed)?;
    let fee = zingolib::data::proposal::total_fee(&proposal).map_err(super::not_yet_typed)?;

    Ok(format!(
        "{}\n\nProposed transaction:\n  amount: {} zatoshis\n  fee: {} zatoshis\n\nReview recipient verification above. Run `confirm` to broadcast or `decline` to cancel.",
        render_recipient_preview(preview),
        amount,
        fee.into_u64()
    ))
}

#[cfg(feature = "nym")]
fn format_history_lines(
    transfers: &[zingolib::perspective::value_transfer::ValueTransfer],
    enriched: &std::collections::HashMap<String, Result<Vec<zingolib::zns::NameRecord>, String>>,
) -> String {
    let mut lines = Vec::with_capacity(transfers.len() + 1);
    lines.push("Payment history with private ZNS reverse lookup (routing: nym-mixnet):".to_owned());
    for vt in transfers {
        let zns_label = match vt.recipient_address.as_deref() {
            Some(addr) => match enriched.get(addr) {
                Some(Ok(records)) if !records.is_empty() => {
                    let names: Vec<&str> = records.iter().map(|r| r.name.as_str()).collect();
                    format!("zns_names: [{}]", names.join(", "))
                }
                Some(Ok(_)) => "zns_names: (none registered)".to_owned(),
                Some(Err(err)) => format!("zns_lookup_error: {err}"),
                None => "zns_names: (not a unified address)".to_owned(),
            },
            None => "zns_names: (no external recipient)".to_owned(),
        };
        lines.push(format!("{vt}\n  {zns_label}"));
    }
    lines.join("\n")
}

#[cfg(feature = "nym")]
pub(crate) fn render_recipient_preview(preview: &zingolib::zns::RecipientPreview) -> String {
    use zingolib::zns::ProfileLookupStatus;

    let mut out = String::new();
    out.push_str("=== Recipient Verification Preview ===\n");
    out.push_str(&format!("ZNS name:      {}\n", preview.name));
    out.push_str(&format!("ZNS network:   {:?}\n", preview.network));
    out.push_str(&format!("ZNS address:   {}\n", preview.zns_record.address));
    out.push_str(&format!(
        "ZNS binding:   txid={} (height {}, expires_at={})\n",
        preview.zns_record.txid, preview.zns_record.height, preview.zns_record.expires_at
    ));
    out.push_str(&format!(
        "Routing:       ZNS POST via {}, Zcash.me GET via {}\n",
        preview.zns_routing, preview.profile_routing
    ));

    match &preview.profile {
        ProfileLookupStatus::Found(profile) => {
            let badge = if profile.address_verified {
                "VERIFIED"
            } else {
                "UNVERIFIED"
            };
            let display = profile.display_name.as_deref().unwrap_or(&profile.username);
            out.push_str(&format!(
                "Zcash.me:      {} (@{}) [{}]\n",
                display, profile.username, badge
            ));
            if let Some(bio) = &profile.bio {
                out.push_str(&format!("  bio:         {bio}\n"));
            }
            if let Some(loc) = &profile.location {
                out.push_str(&format!("  location:    {loc}\n"));
            }
            if let Some(at) = &profile.last_verified_at {
                out.push_str(&format!("  verified_at: {at}\n"));
            }
            out.push_str(&format!("  dir_address: {}\n", profile.address));
            if profile.links.is_empty() {
                out.push_str("  links:       (no verified social links)\n");
            } else {
                out.push_str("  verified links:\n");
                for link in &profile.links {
                    let platform = link.platform.as_deref().unwrap_or("link");
                    match link
                        .label
                        .as_deref()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                    {
                        Some(label) => {
                            out.push_str(&format!("    - [{platform}] {label}: {}\n", link.url))
                        }
                        None => out.push_str(&format!("    - [{platform}] {}\n", link.url)),
                    }
                }
            }
        }
        ProfileLookupStatus::NotFound => {
            out.push_str("Zcash.me:      no public profile found (404)\n");
        }
        ProfileLookupStatus::Unavailable(reason) => {
            out.push_str(&format!(
                "Zcash.me:      profile lookup unavailable ({reason})\n"
            ));
        }
    }

    if let Some(warning) = &preview.network_warning {
        out.push_str(&format!("WARNING:       {warning}\n"));
    }

    out.trim_end().to_owned()
}

#[cfg(all(test, feature = "nym"))]
mod tests {
    use std::collections::HashMap;

    use zcash_protocol::{PoolType, TxId, consensus::BlockHeight};
    use zingolib::lightclient::LightClient;
    use zingolib::perspective::value_transfer::{
        SelfSendValueTransfer, SentValueTransfer, ValueTransfer, ValueTransferKind,
    };
    use zingolib::testutils::synthetic_wallet::SyntheticWalletBuilder;
    use zingolib::wallet::keys::unified::ReceiverSelection;
    use zingolib::zns::{
        Action, NameRecord, ProfileLookupStatus, RecipientPreview, RoutingMode, ZcashMeLink,
        ZcashMeProfile, ZnsNetwork,
    };

    use super::super::{CliCommand, RT, dispatch_parsed, parse_command_tokens};
    use super::{
        ZnsSubCommand, format_history_lines, propose_for_preview, render_recipient_preview,
    };

    #[test]
    fn preview_renders_verified_profile_and_network_warning() {
        let preview = RecipientPreview {
            name: "craftsoldier".to_owned(),
            zns_record: NameRecord {
                name: "craftsoldier".to_owned(),
                address: "utest1example".to_owned(),
                txid: "abc123".to_owned(),
                height: 4_756_701,
                last_action: Action::Claim,
                expires_at: "none".to_owned(),
            },
            network: ZnsNetwork::Testnet,
            zns_routing: RoutingMode::NymMixnet,
            profile_routing: RoutingMode::NymMixnet,
            profile: ProfileLookupStatus::Found(ZcashMeProfile {
                username: "craftsoldier".to_owned(),
                display_name: Some("CraftSoldier".to_owned()),
                address: "u1mainnet".to_owned(),
                address_verified: true,
                zns_active: true,
                last_verified_at: Some("2025-10-23T10:58:54+00:00".to_owned()),
                bio: Some("Builder".to_owned()),
                location: None,
                profile_image_url: None,
                links: vec![ZcashMeLink {
                    platform: Some("X".to_owned()),
                    label: Some("craftsoldier".to_owned()),
                    url: "https://x.com/craftsoldier".to_owned(),
                }],
            }),
            network_warning: Some("mainnet address warning".to_owned()),
        };

        let rendered = render_recipient_preview(&preview);
        assert!(rendered.contains("ZNS name:      craftsoldier"));
        assert!(rendered.contains("ZNS address:   utest1example"));
        assert!(rendered.contains("ZNS POST via nym-mixnet, Zcash.me GET via nym-mixnet"));
        assert!(rendered.contains("CraftSoldier (@craftsoldier) [VERIFIED]"));
        assert!(rendered.contains("https://x.com/craftsoldier"));
        assert!(rendered.contains("WARNING:       mainnet address warning"));
    }

    #[test]
    fn preview_renders_not_found_and_unavailable_honestly() {
        let base = RecipientPreview {
            name: "almatymeetup".to_owned(),
            zns_record: NameRecord {
                name: "almatymeetup".to_owned(),
                address: "utest1example".to_owned(),
                txid: "abc123".to_owned(),
                height: 4_756_701,
                last_action: Action::Claim,
                expires_at: "1829098142".to_owned(),
            },
            network: ZnsNetwork::Testnet,
            zns_routing: RoutingMode::NymMixnet,
            profile_routing: RoutingMode::NymMixnet,
            profile: ProfileLookupStatus::NotFound,
            network_warning: None,
        };
        assert!(render_recipient_preview(&base).contains("no public profile found (404)"));

        let unavailable = RecipientPreview {
            profile: ProfileLookupStatus::Unavailable("deadline exceeded".to_owned()),
            ..base
        };
        assert!(
            render_recipient_preview(&unavailable)
                .contains("profile lookup unavailable (deadline exceeded)")
        );
    }

    #[test]
    fn zns_subcommands_parse_cleanly() {
        let to_vec = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

        assert_eq!(
            parse_command_tokens(&to_vec(&["zns", "verify"])).unwrap(),
            CliCommand::Zns {
                sub: ZnsSubCommand::Verify
            }
        );
        assert_eq!(
            parse_command_tokens(&to_vec(&["zns", "resolve", "almatymeetup"])).unwrap(),
            CliCommand::Zns {
                sub: ZnsSubCommand::Resolve {
                    name: "almatymeetup".to_owned()
                }
            }
        );
        assert_eq!(
            parse_command_tokens(&to_vec(&["zns", "reverse", "utest1example"])).unwrap(),
            CliCommand::Zns {
                sub: ZnsSubCommand::Reverse {
                    address: "utest1example".to_owned()
                }
            }
        );
        assert_eq!(
            parse_command_tokens(&to_vec(&["zns", "send", "almatymeetup", "100000", "hi"]))
                .unwrap(),
            CliCommand::Zns {
                sub: ZnsSubCommand::Send {
                    name: "almatymeetup".to_owned(),
                    amount: 100_000,
                    memo: Some("hi".to_owned()),
                }
            }
        );
        assert_eq!(
            parse_command_tokens(&to_vec(&["zns", "history"])).unwrap(),
            CliCommand::Zns {
                sub: ZnsSubCommand::History
            }
        );
    }

    #[test]
    fn zns_commands_refuse_offline_without_network_fallback() {
        let mut client = RT.block_on(LightClient::new_for_test(
            SyntheticWalletBuilder::new(
                zingolib::testutils::test_vectors::seeds::HOSPITAL_MUSEUM_SEED,
            )
            .build(),
        ));

        for sub in [
            ZnsSubCommand::Verify,
            ZnsSubCommand::Resolve {
                name: "craftsoldier".to_owned(),
            },
            ZnsSubCommand::Reverse {
                address: "utest1example".to_owned(),
            },
            ZnsSubCommand::Send {
                name: "craftsoldier".to_owned(),
                amount: 10_000,
                memo: None,
            },
        ] {
            let err = RT
                .block_on(dispatch_parsed(CliCommand::Zns { sub }, &mut client))
                .expect_err("offline session must refuse ZNS lookup");
            assert!(
                err.to_string().contains("Offline"),
                "expected Offline refusal, got: {err}"
            );
        }

        // Empty wallet history returns cleanly without making network calls.
        let history = RT
            .block_on(dispatch_parsed(
                CliCommand::Zns {
                    sub: ZnsSubCommand::History,
                },
                &mut client,
            ))
            .expect("empty history should succeed without error");
        assert!(history.contains("No value transfers recorded"));
    }

    #[test]
    fn decline_after_preview_clears_stored_proposal_without_broadcasting() {
        let mut client = RT.block_on(LightClient::new_for_test(
            SyntheticWalletBuilder::new(
                zingolib::testutils::test_vectors::seeds::HOSPITAL_MUSEUM_SEED,
            )
            .orchard_note(100_000_000)
            .build(),
        ));
        let (_, ua) = RT
            .block_on(client.generate_unified_address(
                ReceiverSelection {
                    orchard: true,
                    sapling: false,
                },
                zip32::AccountId::ZERO,
            ))
            .expect("generate UA");
        let encoded_addr = ua.encode(&client.chain_type());

        let preview = RecipientPreview {
            name: "craftsoldier".to_owned(),
            zns_record: NameRecord {
                name: "craftsoldier".to_owned(),
                address: encoded_addr,
                txid: "tx1".to_owned(),
                height: 4_756_701,
                last_action: Action::Claim,
                expires_at: "none".to_owned(),
            },
            network: ZnsNetwork::Testnet,
            zns_routing: RoutingMode::NymMixnet,
            profile_routing: RoutingMode::NymMixnet,
            profile: ProfileLookupStatus::Found(ZcashMeProfile {
                username: "craftsoldier".to_owned(),
                display_name: Some("CraftSoldier".to_owned()),
                address: "u1mainnet".to_owned(),
                address_verified: true,
                zns_active: true,
                last_verified_at: None,
                bio: None,
                location: None,
                profile_image_url: None,
                links: vec![],
            }),
            network_warning: Some("mainnet profile warning".to_owned()),
        };

        let output = RT
            .block_on(propose_for_preview(
                &mut client,
                &preview,
                100_000,
                Some("preview test".to_owned()),
            ))
            .expect("proposal created");
        assert!(output.contains("CraftSoldier (@craftsoldier) [VERIFIED]"));
        assert!(output.contains("Proposed transaction:"));
        assert!(output.contains("Run `confirm` to broadcast or `decline` to cancel."));

        // User declines after inspecting the profile -> stored proposal is cleared.
        let declined = RT
            .block_on(dispatch_parsed(CliCommand::Decline, &mut client))
            .expect("decline succeeds");
        assert!(declined.contains("success"));

        // Calculating afterwards must fail with NoStoredProposal (stored proposal cleared).
        let calculate_after_decline = RT
            .block_on(dispatch_parsed(CliCommand::Calculate, &mut client))
            .expect_err("calculate after decline must fail");
        let rendered_err = super::super::render_error_chain(&calculate_after_decline);
        assert!(
            rendered_err.contains("No proposal found"),
            "unexpected error after decline: {rendered_err}"
        );
    }

    #[test]
    fn history_formatter_covers_multi_name_missing_error_and_non_unified() {
        let make_vt = |kind, recipient: Option<&str>| ValueTransfer {
            txid: TxId::from_bytes([1; 32]),
            datetime: 1_700_000_000,
            status: zingolib::sync::ConfirmationStatus::Confirmed(BlockHeight::from_u32(100)),
            blockheight: BlockHeight::from_u32(100),
            transaction_fee: Some(10_000),
            zec_price: None,
            kind,
            value: 50_000,
            recipient_address: recipient.map(str::to_owned),
            pools_sent_from: vec![PoolType::ORCHARD],
            pools_received: vec![PoolType::ORCHARD],
            memos: vec![],
            op_return_data: vec![],
        };

        let transfers = vec![
            make_vt(
                ValueTransferKind::Sent(SentValueTransfer::Send),
                Some("utest1multi"),
            ),
            make_vt(
                ValueTransferKind::Sent(SentValueTransfer::Send),
                Some("utest1unregistered"),
            ),
            make_vt(
                ValueTransferKind::Sent(SentValueTransfer::Send),
                Some("utest1failed"),
            ),
            make_vt(
                ValueTransferKind::Sent(SentValueTransfer::Send),
                Some("tmTransparentAddr"),
            ),
            make_vt(
                ValueTransferKind::Sent(SentValueTransfer::SendToSelf(
                    SelfSendValueTransfer::Basic,
                )),
                None,
            ),
        ];

        let mut enriched = HashMap::new();
        enriched.insert(
            "utest1multi".to_owned(),
            Ok(vec![
                NameRecord {
                    name: "almatymeetup".to_owned(),
                    address: "utest1multi".to_owned(),
                    txid: "t1".to_owned(),
                    height: 1,
                    last_action: Action::Claim,
                    expires_at: "none".to_owned(),
                },
                NameRecord {
                    name: "almatyvoter".to_owned(),
                    address: "utest1multi".to_owned(),
                    txid: "t2".to_owned(),
                    height: 2,
                    last_action: Action::Claim,
                    expires_at: "none".to_owned(),
                },
            ]),
        );
        enriched.insert("utest1unregistered".to_owned(), Ok(vec![]));
        enriched.insert(
            "utest1failed".to_owned(),
            Err("no answer within 60s".to_owned()),
        );

        let rendered = format_history_lines(&transfers, &enriched);
        assert!(rendered.contains("routing: nym-mixnet"));
        assert!(rendered.contains("zns_names: [almatymeetup, almatyvoter]"));
        assert!(rendered.contains("zns_names: (none registered)"));
        assert!(rendered.contains("zns_lookup_error: no answer within 60s"));
        assert!(rendered.contains("zns_names: (not a unified address)"));
        assert!(rendered.contains("zns_names: (no external recipient)"));
    }
}
