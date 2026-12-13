# element-bot

Rust rewrite of `s3krit/society.py`, a Matrix/Element bot for Kusama Society status.

## Behavior

Commands use `!` by default; set `PREFIX` to change it.

| Purpose | Commands |
| --- | --- |
| Status | `!ping`, `!head`, `!countdown` |
| Society accounts | `!defender`, `!candidates`, `!info <address>` |
| Skeptics | `!skeptics`, `!skeptic` |
| Matrix address links | `!set_address <address>`, `!unset_address`, `!me` |
| Proof of ink (moderators) | ✅ reaction on a member's media; `!poi <address>` in reply to media |

The bot works only in the Society room (`MATRIX_ROOM`). It ignores direct messages and invites to other rooms.
Failed commands reply with a generic error; details go to the log.

### One thread per round

Each round (`RoundCount`, shown as **ROUND n**) gets one thread. Its root lists the candidates with their tallies,
the Head, the candidate skeptic, the defender with its tally, the defender skeptic, and the block where the round ends.
The bot edits the root in place whenever that content changes, so it always shows current tallies.
`ChallengeRoundCount` is only used to read defender votes; it never appears in messages.

The bot opens the next thread when `RoundCount` changes. In that block, the previous defender's challenge result
goes to the closing thread first; every later update goes to the new one.
Bids, vouches, withdrawals, automatic bid removals, candidate and defender votes (with the current tally),
challenge results, and candidacy endings appear as replies in the thread.
Voting never closes; once the round's claim lock lifts, one update lists every candidate who can claim and pings them.

Every 60 seconds, the bot compares candidate and member storage. When a candidacy ends, it reads the
Society calls in the blocks since the previous check (including calls inside proxies and batches) to label it:
claimed membership, membership bestowed by the Founder, resigned, kicked, or dropped after rejection.
The person is pinged. The first check sets a baseline without announcing history.

Matrix handles come from address links first, then Kusama People identities (`matrix`, falling back to `riot`;
sub-accounts use the parent identity). Accounts without a handle show a `!set_address` hint.

### Reminders

Reminders go to the round thread, ping the person, and are sent once, about 72 hours before the deadline:

- The defender, to post a photo or video of their proof of ink.
- The defender skeptic, if they haven't voted on the defender: not voting, or voting against the majority,
  earns a strike and makes them the next defender.
- A clearly rejected candidate, before anyone can `drop_candidate` it (`RoundCount > candidacy.round + 1`).

### Link your address

`!set_address <address>` links a Kusama address to your Matrix ID, replacing your previous link.
An address linked to someone else is refused (ping a moderator if that's a mix-up), and the Founder address is reserved.

### Record proof of ink

Members post photos or videos of their ink in the Society room. A moderator (power level 50 or more) approves one
by reacting ✅; the bot records it for the poster's linked address. For a poster without a link, a moderator replies
to the media with `!poi <address>`. The bot saves the media as `<address>.<ext>` in `POI_DIR` for the gallery.
Non-moderators' reactions and `!poi` commands are ignored.

### Rate limits

Commands in the Society room pass three token buckets: per room, per sender, and global.
All three must hold a token. Over-limit commands are dropped. Each sender gets at most one "slow down" reply per notice window.
Limiter state is in memory and resets on restart. Idle entries are pruned.

### Keep the database across restarts

`DB_PATH` stores address links, round thread roots and their last header, notification deduplication, and PoI records.
Keep this SQLite database across restarts to reuse roots and avoid repeating reminders.
Stable Matrix transaction IDs also prevent duplicate sends when a request is retried.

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
- `RPC_URL`: Society RPC, defaults to `wss://asset-hub-kusama-rpc.n.dwellir.com`.
- `PEOPLE_RPC_URL`: identity RPC, defaults to `wss://people-kusama-rpc.n.dwellir.com`. Independent of `--dev` and `--rpc-url`.
- `DB_PATH`: defaults to `./society_overrides.db`.
- `POI_DIR`: where approved proof-of-ink media is saved; defaults to `./poi`.
- `PREFIX`: defaults to `!`.
- `RUST_LOG`: tracing filter, for example `info` or `element_bot=debug`.
- `RATE_LIMIT_ROOM_BURST` / `RATE_LIMIT_ROOM_REFILL_SECS`: commands per room; defaults to 10, plus one every 3 seconds.
- `RATE_LIMIT_SENDER_BURST` / `RATE_LIMIT_SENDER_REFILL_SECS`: commands per Matrix user; defaults to 5, plus one every 6 seconds.
- `RATE_LIMIT_GLOBAL_BURST` / `RATE_LIMIT_GLOBAL_REFILL_SECS`: commands overall; defaults to 30, plus one per second.
- `RATE_LIMIT_NOTICE_WINDOW_SECS`: minimum gap between "slow down" replies to one sender; defaults to 60.
- `MAX_COMMAND_LEN`: longest command accepted, in bytes; defaults to 1000.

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

The Docker e2e harness starts Chopsticks, a mock Matrix homeserver, the bot, and an assertion runner. It exercises Matrix commands, live Kusama reads, address linking, and round threads:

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
