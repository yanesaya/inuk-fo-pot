# 3-Minute Demo Script & Submission Checklist

## Recorded walkthrough · 2 minutes 57 seconds

The introduction and closing diagrams are animated. The middle section is an edited browser recording of the Testnet GUI. Waiting periods are shortened. The receive address, profile details and memo history are masked. Narration is synthetic.

| Video time | Action | Evidence and limits |
|---|---|---|
| 00:00–00:30 | Explain direct HTTPS and the ZingoLib HTTP POST extension | A lookup reveals interest in a name. It does not establish payment. |
| 00:30–00:42 | Open Send & Verify | Total includes transparent funds. Confirmed funds may not all be spendable. |
| 00:42–00:55 | Open Privacy Inspector and verify the resolver | Compare the registry status key to the built-in key and check sync. The resolver is still trusted. |
| 00:55–01:25 | Look up craftsoldier | JSON-RPC resolve goes through Nym first. The public Zcash.me profile follows. Only the Testnet binding supplies the destination. |
| 01:25–01:40 | Propose 100,000 zatoshis and choose Decline & Cancel | Review the actual address, memo and fee. No payment is broadcast in this walkthrough. |
| 01:40–02:01 | Refresh History & Reverse twice, then run Reverse Lookup | The payment is from an earlier session. Check the cache indicator and the two names returned by the separate lookup. |
| 02:01–02:15 | Disable the mixnet and repeat the name search | Expect HTTP 403 SenderExposed in an online session. An offline session returns 409. |
| 02:15–02:57 | Explain the privacy boundaries and show test results | The indexer still sees direct connections. External sites open outside Nym. Naming services see query contents and may correlate them. |

Run the tests in the [root README](../../README.md). For wallet demonstrations use a Testnet wallet with test funds. Never record recovery information or private logs. Keep the original wallet and recording workspace out of source control.

## Submission Checklist (Deadline: Sunday, 20 Dec 2026, 23:59 UTC+5)

- [x] All three members of inuk-fo-pot registered individually on Luma.
- [ ] Code pushed to public GitHub fork of `zingolib` with **zero secrets** (no mnemonics, private keys, API keys, personal emails, or phone numbers).
- [ ] Clean-clone reproduction verified strictly from `README.md` commands (`cargo build`, `cargo test`).
- [x] Root README includes team names, roles, repository link, category, upstream attribution and development timeline.
- [x] Link the [Telegram demo post](https://t.me/zcashkz/595/1574) in the root README.
- [x] Publish the 2:57 demo in the Zcash KZ Submission topic.
- [ ] Capture exact 40-character commit hash AFTER final push (never commit the hash inside that same commit):
  ```bash
  git rev-parse HEAD
  ```
- [ ] Submit form at `https://buildz.cash/submit` (Challenge: *«Zingo × Zcash Name Service Challenge»*, phone in `+7` format, full 40-char commit hash, repo URL, demo video link) before `2026-12-20T23:59:00+05:00`.
