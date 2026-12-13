# Bot integration live test — 2026-12-01

**GO for plaintext deployment.** Available automated, live-chain, and test-room checks pass; all test bots are stopped.
The runs total 65 minutes, with one root across three starts and no duplicate notifications.
Human-wallet, human-account, and weekly-rotation checks remain below. E2EE is not part of this approval.

## The live run uses only Kappa Sigma Test

The source `.env` was copied without modification. Matrix confirmed these values before startup:

| Setting | Observed value |
| --- | --- |
| Room ID | `!efFPUNMztjnsSTvSLe:matrix.org` |
| Room name | `Kappa Sigma Test` |
| Canonical alias | None; homeserver returned 404 |
| Authenticated account | `@kappasigmabot:matrix.org` |
| Fresh SQLite database on jarbas | `/tmp/bot-live-test-x0yjd7_f/live.db` |
| Asset Hub RPC | `wss://asset-hub-kusama-rpc.n.dwellir.com` |
| People RPC | `wss://people-kusama-rpc.n.dwellir.com` |

The account also belongs to the Cyborg Lounge, `!BUmiAAnAYSRGarqwOt:matrix.parity.io`.
A loopback proxy restricted sync responses to the test room and allowed only test-room message sends.
Every other mutation was refused, including membership changes and account-data writes.
Before startup, `POST /rooms/!dummy:invalid/leave` returned HTTP 403 without reaching Matrix.
No production bot, droplet, chain transaction, push, or deployment was touched.

## Startup, chain reads, and restart persistence pass

| Exercise | Observation |
| --- | --- |
| Live startup | Asset Hub connection succeeded; Matrix sync continued. |
| Current challenge root | One root for challenge round 156. |
| Restart with the same database | Restarted at 22:25:26 UTC; no second root or repeated startup notifications. |
| Automatic messages | Voting/challenge summary and candidate PoI reminder both reference the root with `m.thread`. |
| Persistence | SQLite retained one `challenge_threads` row and both `sent_notifications` markers. |
| Bot-account command | A real `!ping` was sent; the bot ignored its own message as designed. |

Read-only finalized RPC snapshots at 22:23 UTC:

| Chain | Block | Finalized hash | Runtime spec version |
| --- | --- | --- | --- |
| Kusama Asset Hub | 24518082 | `0x5dea1cb8490a89129cdbb3938ae79cd537f37928d12aa84017647756e9a3dc58` | 2006000 |
| Kusama People | 11792919 | `0x59f9c55059ad1a6d68c5dcc57859685b7cd009982884a8bdabe2fc809d9377c6` | 2006000 |

## Command logic works against live chain data

Only the bot account's credentials were available. A temporary Rust probe called the unchanged command handler directly.
It used live RPCs and an in-memory database; it did not bypass Matrix self-message filtering or post fabricated responses.
These results do **not** establish end-to-end command handling from a human Matrix account.

| Commands | Observed result |
| --- | --- |
| `!ping`, `!head`, `!period`, `!countdown` | Pong; current head; voting/challenge summary; next intake at relay block 36388800. |
| `!defender`, `!skeptics`, `!candidates` | Defender with 5 approvals/0 rejections; both skeptics; one candidate bidding 296 KSM with 0 approvals/12 rejections. |
| `!info <current head>` | Member status and one strike. |
| `!set_address <current head>` | Ten-minute sr25519 challenge, bound to the bot's Matrix ID and address, with nonce and `signRaw` hex. |
| `!set_address <address> <64 zero bytes>` | Rejected as invalid, expired, or already used; no link created. |
| `!me` before and after rejection | No linked address. |

## Integration testing fixed room safety and DM startup

| Problem | Fix |
| --- | --- |
| Startup treated every non-configured joined room as a DM and could leave the Lounge. | Adopt only explicitly direct rooms with at most two members, or rooms accepted through the DM invite path. Always exclude the configured room and additional `PROTECTED_ROOMS`. |
| Docker E2E mistook an automatic voting digest for a `!skeptics` reply because their text overlapped. | Correlate command responses by `m.in_reply_to.event_id` before matching text. Keep the existing thread assertions. |
| A first DM could lack membership summaries and remain unanswered. | Request lazy-loaded membership summaries; keep the unknown-member safety guard. Imported the non-E2EE fix from `dm-e2ee`. |
| Accepted DMs without direct markers could disappear from routing after restart. | Save accepted rooms in `m.direct`, preserving existing mappings. Imported the non-E2EE fix from `dm-e2ee`. |

Regression tests cover an initial sync containing the Lounge, configured test room, protected room, real DM, and stale DM.
Only the stale DM is left. Unmarked rooms remain untouched; configured/protected rooms are never left.
A separate regression exercises `m.direct` account data without a direct-membership marker.
The E2E correlation check also verifies that automatic digests remain observable.
The missing-summary unit confirms commands wait for known member counts rather than guessing.
A real disposable Synapse test answers the first DM command, rebuilds state from `m.direct`, and answers another command.

## Human and time-dependent checks remain manual

- From a second account, send the information commands in the test room and current thread; check reply targets.
- Complete `!set_address` with your wallet, verify `!me`, restart, then unlink. Never send a seed or private key.
- Burst commands to confirm one slow-down notice, dropped excess commands, and recovery after refill.
- Invite the bot to an unencrypted DM; test commands, rate limits, group expansion, and the other member leaving.
- Observe a real weekly `Challenged` rotation, voting reminders, and an eligible user's PoI media confirmation.

No human credentials or eligible ink media were available. No live rotation or chain transaction was forced.
The separate `dm-e2ee` branch is outside this result; encrypted DM support is not certified here.
The safety proxy forbids account-data writes, so live `m.direct` persistence cannot be exercised with this account.

## Matrix message ledger

Timestamps below come from Matrix `origin_server_ts`, not the local request clock.
Full bodies, relations, transaction IDs, and event metadata are in [LIVE-TEST-events.jsonl](LIVE-TEST-events.jsonl).

| UTC timestamp | Event ID | Message |
| --- | --- | --- |
| 22:20:39.597 | `$kqENw0gaCYJvsTwhAsOgidvr-EQInczI-egu8o_neI0` | Challenge-round 156 root |
| 22:21:00.717 | `$OXKH7FKz3fbktiWb_hpIA-V8PL3ZP3qRtsVG4TEH7qg` | Voting/challenge summary, threaded |
| 22:21:05.102 | `$ykkPCIT5yBjpXQx6G0XXhbojxN7xOCe1uldrwcq10Zs` | Candidate PoI reminder, threaded |
| 22:22:27.013 | `$VoGgbTvDQuD_PB3YPIkY8bIedQdJo_WQcklUrNbBnUY` | Test operator's `!ping`, sent using the bot account |

## Automated checks pass on jarbas

| Check | Result |
| --- | --- |
| `jarbas-run cargo test` | 156 library tests and 5 binary tests passed after the imported DM fixes; one homeserver test was ignored and run separately. |
| `jarbas-run cargo check --all-targets` | Passed. |
| `jarbas-run cargo build --bin element-bot` | Passed; this binary performed the live run. |
| Focused `m.direct` regression | Passed after removing direct-membership markers from its command fixture. |
| Python response-correlation regression | Passed: overlapping automatic digest ignored for command matching; automatic digest still observable. |
| Disposable Synapse plaintext DM test | Passed: first command and another command after reconstructing state from server account data. |
| Docker E2E on final integration | `e2e passed`: two forced rotations, command replies, voting/claim digests, thread relations, and three persistence restarts. |

Docker used the isolated project `bot-live-test-e2e` with `tests/e2e/docker-compose.yml`.
The image was rebuilt after the Rust change; the final run used the corrected Python harness.
The earlier E2E failure was the overlapping-digest matching bug described above, not a bot command failure.
Rust reported an existing future-compatibility warning for `proc-macro-error2 v2.0.1`.

The plaintext DM test used the disposable Synapse on jarbas, not matrix.org:

```sh
jarbas-run env MATRIX_TEST_HOMESERVER=http://127.0.0.1:18088 \
  cargo test --lib matrix::dm::tests::homeserver_plain_dm_round_trip \
  -- --ignored --exact --nocapture
```

Observed output:

```text
Plain DM round 1: first command answered after rebuilding DM state
Plain DM round 2: first command answered after rebuilding DM state
test result: ok. 1 passed; 0 failed
```

## Transient Matrix timeouts recovered

Two proxy reads exceeded its 50-second timeout, at 22:28:50 and 22:31:45 UTC.
The bot retried sync; subsequent syncs continued without duplicate posts.
Restarting also cancelled one outstanding long poll, producing an expected proxy broken-pipe message.
These were transport observations, not command or chain-decoding failures.

## Both bounded runs ended with the bot stopped

| Run | UTC interval | Code | Result |
| --- | --- | --- | --- |
| Main soak, including one restart | 22:20:26–23:21:26 | `7e7d053` runtime changes | 3660.55 seconds; both processes stopped. |
| Final integration restart, same database | 23:23:44–23:27:44 | `0548139` | 240.65 seconds; no additional posts; clean shutdown. |

The outer SSH harness reached its 3600-second limit during the first run.
The remote runner still recorded its completed 61-minute run and terminated the bot.
An independent guard confirmed both PIDs were gone; no forced termination or SIGKILL was needed.
The final four-minute run exited successfully and recorded `live_pid_running: false`.

Final process check on jarbas:

```text
ps -p 3350918,3398214,3906215 -o pid,args
    PID COMMAND
exit=1
```

Final Docker check returned no containers:

```sh
docker --context jarbas ps \
  --filter label=com.docker.compose.project=bot-live-test-e2e \
  --format '{{.Names}} {{.Status}}'
```

The disposable E2E stack and its database volume were removed.
Matrix still listed all four original joined rooms, including the Lounge.
The final SQLite query retained exactly one challenge-156 root.
The ledger contains every live test post: three automatic messages and the operator's self-command.

Next: complete the human checklist in the test room before enabling this bot for community use.
