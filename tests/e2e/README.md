# Docker E2E

This harness runs the bot against:

- a Chopsticks fork at `ws://chopsticks:8000`, using the copied Asset Hub config [tests/e2e/kusama.yml](tests/e2e/kusama.yml)
- a mock Matrix homeserver; no real Matrix credentials or live-room sends
- a Python runner covering commands, two challenge rotations, threaded digests, and restart persistence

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

The runner checks one startup root, then forces two `Challenged` rotations through the local fork.
Startup and each rotation create one top-level message keyed by the finalized `ChallengeRoundCount`.
All tested replies and automatic messages must reference the active root with `m.thread`.
Automatic replies also require a fallback reply to that root and `is_falling_back: true`.
The runner restarts the bot after startup and each rotation, retaining its database and checking for duplicate roots.
It also checks that `!ping` replies directly to its command event inside the thread.
Plain `!poi` explains the media requirement without recording proof of ink.

The mock returns unique event IDs and reuses them for repeated sends with the same transaction ID.
Transactions are scoped by authorization token and room. Retries retain the original content without adding another message.
`/_test/messages` exposes event IDs, transaction IDs, and the complete content, including relations, mentions, and formatted bodies.
`/_test/events` accepts complete `content`, `type`, and `unsigned` fields for incoming-event fixtures.

The fork cannot submit bids, so this runner does not force bid/unbid or vote announcements.
It requires voting digests for both rotations and a claim digest without a new root or voting-period announcement.
Focused Rust tests cover event replay, concurrent root creation, failed sends, and database migration.

## Expected notification behavior

`Society::Challenged` opens the thread using that block's `ChallengeRoundCount`, before other updates from the same block.
Startup creates or reuses the current finalized challenge round's root; restarts never create a second root.
Only `Challenged` creates later roots. Calendar polling does not create roots or replay missed rotations.
Bid, unbid, candidate-vote, defender-vote, and period updates belong in the rotation's thread.
Deadline checks run every 60 seconds and remind at most once within approximately 24 hours before the deadline.
Candidate reminders require `rejections >= max(2 * approvals, 1)`.
They warn before `RoundCount > candidacy.round + 1` permits `drop_candidate`; removal is not automatic.
Already-droppable candidacies receive no reminder.
Approved candidacies do not expire and receive no expiry or claim-deadline reminders.

Defenders and candidates post image/video evidence in the active challenge thread from their linked Matrix accounts.
Anyone can attribute media to an unlinked eligible account with `!poi <address>` as a reply.
Signed links and on-chain identities authorize media; legacy unsigned mappings only provide mentions and re-verification hints.
Records suppress PoI reminders for that room, root, challenge round, and account; they do not judge the ink.
`DB_PATH` retains roots, sent-notification records, and confirmations across restarts, alongside address overrides.
Migration preserves legacy `weekly_threads` rows without interpreting calendar timestamps as challenge rounds.
Keep the database when testing persistence; `docker compose down -v` removes disposable test volumes.
