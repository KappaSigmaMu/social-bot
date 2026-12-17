# Docker E2E

This harness runs the bot against:

- a Chopsticks fork at `ws://chopsticks:8000`, using the copied Asset Hub config [tests/e2e/kusama.yml](tests/e2e/kusama.yml)
- a mock Matrix homeserver; no real Matrix credentials or live-room sends
- a Python runner covering commands, two round rotations, round threads, and restart persistence

Run it from the repository root:

```sh
docker compose -f tests/e2e/docker-compose.yml up --build -d bot
docker compose -f tests/e2e/docker-compose.yml run --rm e2e
```

To run only the seeded Chopsticks fork without the rest of the e2e stack:

```sh
make chopsticks
```

Clean up:

```sh
docker compose -f tests/e2e/docker-compose.yml down -v
```

The fork needs outbound network access to the Asset Hub endpoint in `kusama.yml`.
The runner mounts the Docker socket to restart only this Compose project's bot container.
Run it against disposable local containers, never production services.
On jarbas, prefix the commands with `jarbas-run` so bind mounts resolve inside the mirrored worktree.

The Rust `submit_bid` helper is not usable with this copied Asset Hub config; `society.bid` is filtered there and fails with `System::CallFiltered`.

## Thread and transaction assertions

The runner checks one startup root, then forces two rotations through the local fork.
Startup and each rotation create one top-level `ROUND n` message keyed by the finalized `RoundCount`.
All tested replies and automatic messages must reference the active root with `m.thread`.
Automatic replies also require a fallback reply to that root and `is_falling_back: true`.
Header edits must replace a round root (`m.replace`) without mentions.
The runner restarts the bot after startup and each rotation, retaining its database and checking for duplicate roots.
It also checks that `!ping` replies directly to its command event inside the thread,
that `!poi` from a non-moderator and the removed `!period` get no reply, and that `!set_address` links without a signature.

The mock returns unique event IDs and reuses them for repeated sends with the same transaction ID.
Transactions are scoped by authorization token and room. Retries retain the original content without adding another message.
`/_test/messages` exposes event IDs, transaction IDs, and the complete content, including relations, mentions, and formatted bodies.
`/_test/events` accepts complete `content`, `type`, and `unsigned` fields for incoming-event fixtures.

The fork cannot submit bids, so this runner does not force bid/unbid or vote announcements.
The mock homeserver has no room state, so moderator PoI recording is covered by Rust tests instead.
Focused Rust tests cover event replay, root creation, header edits, failed sends, reminders, and PoI recording.

## Expected notification behavior

A change in `RoundCount` opens the next thread, before other updates from the same block.
The closing challenge's result goes to the previous thread first.
Startup creates or reuses the current round's root; restarts never create a second root.
Bid, unbid, vote, challenge-result, and candidacy-ending updates belong in the round's thread.
Reminder checks run every 60 seconds and remind once, about 72 hours before the deadline.
`DB_PATH` retains roots, the last header, sent-notification records, address links, and PoI records across restarts.
Keep the database when testing persistence; `docker compose down -v` removes disposable test volumes.
