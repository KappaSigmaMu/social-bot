# Docker E2E

This harness runs the bot against:

- a Chopsticks fork at `ws://chopsticks:8000`, using the copied Asset Hub config [tests/e2e/kusama.yml](tests/e2e/kusama.yml)
- a mock Matrix homeserver; no real Matrix credentials or live-room sends
- a Python runner covering status commands, address overrides, the weekly root, and threaded command replies

Run it from the repository root:

```sh
docker compose -f tests/e2e/docker-compose.yml up --build --abort-on-container-exit --exit-code-from e2e
```

To run only the seeded Chopsticks fork without the rest of the e2e stack:

```sh
make chopsticks
```

Clean up:

```sh
docker compose -f tests/e2e/docker-compose.yml down -v
```

The test needs outbound network access because Chopsticks forks from `wss://kusama-rpc.polkadot.io/` and the first run pulls Docker/npm images.

The Rust `submit_bid` helper is not usable with this copied Asset Hub config; `society.bid` is filtered there and fails with `System::CallFiltered`.

## Thread and transaction assertions

The runner retains startup messages instead of resetting away the weekly root.
It requires one top-level root and checks that automatic messages reference its actual event ID.
Automatic replies must include `m.thread`, a fallback reply to the root, and `is_falling_back: true`.
It also checks that `!ping` inside the thread replies there, directly referencing the command event.
An out-of-thread `!poi` must not receive a command reply.

The mock returns unique event IDs and reuses them for repeated sends with the same transaction ID.
Transactions are scoped by authorization token and room. Retries retain the original content without adding another message.
`/_test/messages` exposes event IDs, transaction IDs, and the complete content, including relations, mentions, and formatted bodies.
`/_test/events` accepts complete `content`, `type`, and `unsigned` fields for incoming-event fixtures.

The default Asset Hub fork cannot submit bids, so this runner does not force bid/unbid or vote announcements.
It validates thread relations for any automatic announcements observed during the run.
It does not force deadline reminders, authorized PoI confirmation, restart persistence, or weekly rollover.
Use the focused Rust tests for deterministic coverage of those cases.

## Expected notification behavior

Weekly roots roll over Monday at 00:00 UTC; startup and 60-second polling ensure the current root exists.
Bid, unbid, candidate-vote, defender-vote, and period updates belong in that thread.
Deadline checks run every 60 seconds and remind at most once within approximately 24 hours before the deadline.
Candidate reminders require `rejections >= max(2 * approvals, 1)`.
They warn before `RoundCount > candidacy.round + 1` permits `drop_candidate`; removal is not automatic.
Already-droppable candidacies receive no reminder.
Approved candidacies do not expire and receive no expiry or claim-deadline reminders.

Only the current defender's linked Matrix account can self-report `!poi` in the active weekly thread.
This suppresses PoI reminders for that `ChallengeRoundCount`; it does not verify external PoI or wallet ownership.
Challenge rounds are independent of UTC calendar weeks.
`DB_PATH` retains roots, sent-notification records, and confirmations across restarts, alongside address overrides.
Keep the database when testing persistence; `docker compose down -v` removes disposable test volumes.
