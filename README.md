# element-bot

Rust rewrite of `s3krit/society.py`, a Matrix/Element bot for Kusama Society status.

## Behavior

Commands use `!` by default; set `PREFIX` to change it.

| Purpose | Commands |
| --- | --- |
| Status | `!ping`, `!head`, `!period`, `!countdown` |
| Society accounts | `!defender`, `!candidates [address]`, `!info <address>` |
| Skeptics | `!skeptics`, `!skeptic` |
| Matrix address links | `!set_address <address> [signature]`, `!unset_address`, `!me` |
| Proof of ink | Image/video in the current thread; `!poi <address>` replies attribute unlinked accounts |

### Automatic updates stay in one challenge-round thread

At startup, the bot creates or reuses the current finalized `ChallengeRoundCount` root.
Each finalized `Society::Challenged` opens the next root before other same-block updates, including the previous challenge's result.
Calendar weeks never select threads. The root is the only top-level automatic post.
Bid, vouch, unbid, unvouch, automatic bid removal, votes, challenge results, and period changes appear as thread replies.
Bid and vote updates do not ping participants.
Vote posts include finalized end-of-block weighted totals, distinct voter counts, and approval status.
Each vote weighs `(rank + 1)²`; weighted totals are not a voter quorum.
Command replies also stay in their originating thread.

Only finalized blocks produce event announcements; unfinalized forks produce none.
Every 60 seconds, the bot compares candidate and member storage at one finalized block.
Disappearing candidates who become members produce induction replies; other disappearing candidates produce “removed without membership” replies.
Removal alone cannot distinguish resignation, kicking, or dropping a rejected candidacy.
The first poll establishes a baseline without announcing historical changes. Changes during downtime or entirely between polls can be missed.

Matrix handles come from Kusama People identities, preferring `matrix` and falling back to the legacy `riot` field.
Sub-accounts without their own identity use the parent's identity through `Identity.SuperOf`.
Local address overrides still take precedence.

Every 60 seconds, the bot checks chain-derived deadlines for defender PoI and rejected-candidate removal eligibility.
It sends at most one reminder when a deadline falls within approximately 24 hours, never after that deadline.
Candidate reminders require at least one rejection vote and at least twice as many rejections as approvals.
They warn before `RoundCount > candidacy.round + 1` permits `drop_candidate`; removal is not automatic.
Already-droppable candidacies receive no reminder.
Approved candidacies do not expire, but still receive PoI reminders until they post media.
Linked accounts receive Matrix mentions and `matrix.to` links; unlinked accounts see their address and a `!set_address` hint.
PoI records are scoped to the room, thread, challenge round, and account.

Approved candidates receive a claim-open reminder after voting ends.
There is no claim deadline; unclaimed approvals receive another reminder in the next challenge round.
On day 4, candidate skeptics receive reminders for missing votes or votes against a clear outcome.
On day 6, defenders without a self-vote and defender skeptics at risk of a strike receive reminders.
A day is `ChallengePeriod / 7` blocks after rotation, not elapsed wall-clock time.
Sent markers persist across restarts; vote reminders stop when voting closes or the challenge rotates.

### Link your address with a signature

Send `!set_address <address>` to request a one-use challenge bound to your Matrix ID and Kusama address.
Sign the exact message with your sr25519 account, then send `!set_address <address> <signature>`.
The challenge expires after 10 minutes. Requesting another challenge invalidates the previous one.
The response includes hex data for polkadot.js `signRaw` with type `bytes`; wallet `<Bytes>` wrapping is supported.
Never send a seed phrase or private key.

Unsigned historical overrides still receive mentions, with a reminder to re-verify using signed `!set_address`.
They cannot authorize PoI or `!me`. On-chain Matrix identities still work without a local override.

### Record proof of ink

Defenders and candidates post an image or video in the current challenge-round thread from their linked Matrix ID.
The bot records the media and stops PoI reminders for that account in that thread and challenge round.
Approved candidates also need media, even with a 1–0 tally.

For accounts without a known Matrix handle, anyone can reply to their media with `!poi <address>`.
For known accounts, the media sender must match the resolved Matrix ID.
Manual attribution does not verify wallet ownership. The bot records posts; it does not judge the ink.
Plain `!poi`, edits, redacted messages, files, and posts outside the current thread do not count.

### Talk to the bot in a direct message

Invite the bot to a direct chat; it joins and answers the status, account, skeptic, and address-link commands there.
DMs suit the `!set_address` signature flow. Proof of ink stays in the Society room thread; in a DM, `!poi` and media get a pointer there.
The bot declines invites to public rooms. It leaves tracked DMs when they grow beyond two members or the other person leaves.
Existing rooms are adopted only when marked direct by membership or `m.direct` account data, with at most two members.
The configured Society room and `PROTECTED_ROOMS` are never handled as DMs or automatically left.
Accepted DMs remain available after restarting the bot.
It ignores its own messages, non-text events, plain chat, and commands longer than `DM_MAX_MESSAGE_LEN`.

The bot has no end-to-end encryption, and Element encrypts new DMs by default.
In an encrypted room it posts one plaintext notice: it can't read the messages there.
To use DMs, create a room with encryption off (Element: **+** → **New room**, switch off encryption) and invite the bot.
Encryption cannot be turned off in an existing room.

### Rate limits

Commands and PoI media in the Society room and in DMs pass three token buckets: per room, per sender, and global.
All three must hold a token. Over-limit commands are dropped. Each sender gets at most one "slow down" reply per notice window.
Invites pass a per-inviter bucket and a global bucket. Invites over the limit, or beyond `DM_MAX_ROOMS` joined DM rooms, are declined.
Limiter state is in memory and resets on restart. Idle entries are pruned.

### Keep the database across restarts

`DB_PATH` stores signed links, pending challenges, historical overrides, thread roots, notification deduplication, and PoI media records.
Keep this SQLite database across restarts to reuse roots and retain reminder and confirmation state.
Stable Matrix transaction IDs also prevent duplicate sends when a request is retried.
Legacy `weekly_threads` rows remain readable but never select a posting destination.

## Configuration

Copy `.env.example` to `.env` and fill in the Matrix bot settings.

```sh
cargo run
```

To point the bot at local Chopsticks without editing `.env`, pass:

```sh
cargo dev
```

To send one sample Matrix message to the configured room and exit:

```sh
cargo run -- --sample
```

Required:

- `MATRIX_ROOM`: Matrix room ID (for example `!room:matrix.org`) or room alias (for example `#room:matrix.org`).
- `MATRIX_TOKEN`: access token for the bot account.

Optional:

- `MATRIX_HOMESERVER`: defaults to `https://matrix.org`.
- `MATRIX_USER_ID`: defaults to `@societybot:matrix.org`, but you should set this explicitly to the bot account that owns `MATRIX_TOKEN`.
- `PROTECTED_ROOMS`: comma-separated room IDs or aliases excluded from DM handling, in addition to `MATRIX_ROOM`. Set this to other community rooms joined by the bot, such as the Cyborg Lounge, when testing elsewhere.
- `RPC_URL`: Society RPC, defaults to `wss://asset-hub-kusama-rpc.n.dwellir.com`.
- `PEOPLE_RPC_URL`: identity RPC, defaults to `wss://people-kusama-rpc.n.dwellir.com`. Independent of `--dev` and `--rpc-url`.
- `DB_PATH`: defaults to `./society_overrides.db`.
- `PREFIX`: defaults to `!`.
- `RUST_LOG`: tracing filter, for example `info` or `element_bot=debug`.
- `RATE_LIMIT_ROOM_BURST` / `RATE_LIMIT_ROOM_REFILL_SECS`: commands per room; defaults to 10, plus one every 3 seconds.
- `RATE_LIMIT_SENDER_BURST` / `RATE_LIMIT_SENDER_REFILL_SECS`: commands per Matrix user across all rooms; defaults to 5, plus one every 6 seconds.
- `RATE_LIMIT_GLOBAL_BURST` / `RATE_LIMIT_GLOBAL_REFILL_SECS`: commands across everything; defaults to 30, plus one per second.
- `RATE_LIMIT_INVITE_SENDER_BURST` / `RATE_LIMIT_INVITE_SENDER_REFILL_SECS`: invites per inviter; defaults to 2, plus one every 20 minutes.
- `RATE_LIMIT_INVITE_GLOBAL_BURST` / `RATE_LIMIT_INVITE_GLOBAL_REFILL_SECS`: invites overall; defaults to 10, plus one every 3 minutes.
- `RATE_LIMIT_NOTICE_WINDOW_SECS`: minimum gap between "slow down" replies to one sender; defaults to 60.
- `DM_MAX_ROOMS`: maximum joined DM rooms; defaults to 500.
- `DM_MAX_MESSAGE_LEN`: longest command accepted, in bytes; defaults to 1000.

## Production deployment

The bot runs on a single DigitalOcean droplet via Docker Compose. Images are built in CI and pushed to GHCR on every merge to `main`.

See [deploy/README.md](deploy/README.md) for droplet bootstrap, firewall, updates, and backups.

After CI publishes a new image, run `cargo deploy` (requires `DEPLOY_HOST=root@your-droplet-ip` in `.env`).

## Manual Testing

Use this when you want to validate the bot against a real Matrix homeserver and live Kusama data instead of the Docker e2e harness.

Prerequisites:

- Rust installed locally.
- A Matrix bot account.
- An access token for that bot account.
- The bot account's Matrix user ID, such as `@societybot:matrix.org`.
- A dedicated Matrix test room.
- The bot account invited to that room and already joined.
- Outbound network access to the Matrix homeserver, `RPC_URL`, and `PEOPLE_RPC_URL`.
- A writable path for `DB_PATH`.

Setup:

1. Copy `.env.example` to `.env`.
2. Create a dedicated Matrix room for testing. A private room is safer because some commands write persistent address overrides.
3. Invite the bot account to the room and confirm it has joined.
4. Fill in at least these values in `.env`:
   - `MATRIX_ROOM` with the room ID or alias for the test room
   - `MATRIX_TOKEN` with the bot access token
   - `MATRIX_USER_ID` with the exact user ID for that token
   - `MATRIX_HOMESERVER` if you are not using `https://matrix.org`
5. Start the bot:

```sh
cargo run
```

6. Confirm startup succeeds and the bot begins syncing instead of failing with Matrix auth, room resolution, or RPC connection errors.

Suggested manual checks from another Matrix account in the test room:

- `!ping`
- `!head`
- `!period`
- `!defender`
- `!skeptics`
- `!candidates`
- `!info <known-kusama-address>`
- `!set_address <known-member-address>`
- `!me`
- `!unset_address`

Expected results:

- The bot replies in the configured room.
- Read-only commands return live Kusama-backed data.
- `!set_address` requests a challenge; only a valid signature stores the link used by `!me`.
- After restarting the bot, the override is still present if you kept the same `DB_PATH`.

Notes:

- `!info` and `!set_address` are easiest to verify with a known Kusama Society member address.
- Period transition announcements are only emitted when the live candidate period changes while the bot is running, so that behavior is not practical to fully verify on demand.
- Manual-test output changes over time because it depends on live chain state.

## Development

```sh
cargo fmt --check
cargo check
cargo test
```

## Coverage

Rust does not have a standard-library coverage reporter. Use `cargo-llvm-cov`, which wraps Rust/LLVM source-based coverage:

```sh
cargo install cargo-llvm-cov
./scripts/coverage.sh
```

Reports are written to:

- `target/coverage/html/index.html`
- `target/coverage/lcov.info`

## Docker E2E

The Docker e2e harness starts Chopsticks, a mock Matrix homeserver, the bot, and an assertion runner. It exercises Matrix commands, live Kusama reads, and unsigned address-link rejection:

```sh
docker compose -f tests/e2e/docker-compose.yml up --build -d bot
docker compose -f tests/e2e/docker-compose.yml run --rm e2e
```

The default checked-in Chopsticks config is [tests/e2e/kusama.yml](/Users/laurogripa/code/kusama/element-bot/tests/e2e/kusama.yml), copied from `../kappasigmamu.github.io/config/kusama.yml`. That file targets Asset Hub.

To run that copied config locally with a pinned fork block and instant block building:

```sh
cargo chopsticks
```

To use a different fork block:

```sh
KUSAMA_BLOCK_NUMBER=<block-number> cargo chopsticks --clean
```

Chopsticks writes fetched storage and produced blocks to `db.sqlite`. `cargo chopsticks` resumes from that DB by default because it is the fastest local restart path.

To force a fresh local state:

```sh
cargo chopsticks --clean
```

Use `--custom` with either command to enable the custom runtime WASM override.

Run the bot against local Chopsticks:

```sh
cargo dev
```

### Custom Society runtime

The repo includes [custom-kusama-runtime](https://github.com/KappaSigmaMu/custom-kusama-runtime) as a submodule on branch `customized-society-pallet`. It shortens Society rotation periods for local testing.

Initialize the submodule once:

```sh
git submodule update --init --recursive
```

Run Chopsticks with the custom runtime WASM override:

```sh
cargo chopsticks --custom
```

If `./custom-kusama-runtime.wasm` is missing, this builds `relay/kusama` inside the submodule and copies the WASM blob to the repo root (first build can take several minutes).

Or start Chopsticks and the bot together:

```sh
cargo dev --custom
```

This builds the WASM when needed, starts Chopsticks with `wasm-override: ./custom-kusama-runtime.wasm`, waits for `ws://127.0.0.1:8000`, then runs the bot in dev mode.

Submit a local bid or unbid:

```sh
cargo society:bid
cargo society:unbid
```

The bot sends each observed bid/unbid event into the challenge-round thread, keyed by block hash and event index.
Sent-event deduplication persists in `DB_PATH`; restarting with the same database does not reset it.

- `**New bid** (block X)` with the bidder and amount in KSM
- `**Withdrawn bid** (block X)` with the account

If Chopsticks logs `Method not found: transactionWatch_v1_submitAndWatch`, the caller is using an unsupported transaction-watch RPC. The local `submit_bid` and `unbid` helpers avoid that path and submit through the legacy-compatible extrinsic RPC.

## Export and seed

Export a room's full Matrix history, then seed `society_overrides.db` from that export.

**1. Export** — paginates room history and writes JSONL plus media:

```sh
cargo export --output ./exports/kappasigmamulounge
```

Defaults to `#kappasigmamulounge:parity.io` when `--room` is omitted. Override with `--room` or set `MATRIX_HOMESERVER` for non-matrix.org homeservers.

Output:

- `events.jsonl` — one JSON object per event (sender, timestamp, body, media URLs)
- `metadata.json` — export summary
- `media/` — downloaded attachments (images, files, video, audio)

Use `--links-only` to skip media downloads. Use `--all-events` to include membership/state events.

Retry only missing media from a previous export:

```sh
cargo export --retry-failed --output ./exports/kappasigmamulounge
```

**2. Seed** — replays `!set_address`, `!unset_address`, and bot `!me` responses from `events.jsonl` into the override database:

```sh
cargo seed --input ./exports/kappasigmamulounge --dry-run
cargo seed --input ./exports/kappasigmamulounge --db-path ./society_overrides.db
```

`cargo seed` reads the export on disk only; it does not call Matrix. It defaults to `@societybot:matrix.org` for matching bot messages in the export. `--input` defaults to `./room-export`.

Imported history remains available for mentions, but cannot authorize PoI or address links. Users must complete the signature challenge.

Requires a Matrix token and room access for `cargo export` only.
