use crate::chain::{ChainData, Society, SubxtKusama};
use crate::matrix::MatrixClient;
use crate::messages::{self, RoundHeader};
use crate::models::{Bid, Candidate, Defender, RoundSnapshot, SocietyEvent, SocietyEventKind};
use crate::reminders::{ReminderKind, claimable, due_reminders};
use crate::store::OverrideStore;
use anyhow::{Result, anyhow};
use blake2::{Blake2b512, Digest};
use futures::future::try_join_all;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::sleep;
use tracing::error;

async fn display_optional<C: ChainData>(society: &Society<C>, address: Option<&str>) -> Result<Option<String>> {
    match address {
        Some(address) => society.format_account_display(address).await.map(Some),
        None => Ok(None),
    }
}

pub struct Notifications {
    matrix: MatrixClient,
    room_id: String,
    store: Arc<Mutex<OverrideStore>>,
    sending: AsyncMutex<()>,
}

fn transaction_id(room: &str, key: &str) -> String {
    let mut hash = Blake2b512::new();
    hash.update((room.len() as u64).to_be_bytes());
    hash.update(room.as_bytes());
    hash.update(key.as_bytes());
    format!("society-{}", hex::encode(hash.finalize()))
}

fn event_key(event: &SocietyEvent) -> String {
    let id = event.id();
    let kind = match id.kind {
        SocietyEventKind::Bid => "bid",
        SocietyEventKind::Unbid => "unbid",
        SocietyEventKind::Vouch => "vouch",
        SocietyEventKind::Unvouch => "unvouch",
        SocietyEventKind::AutoUnbid => "auto-unbid",
        SocietyEventKind::ChallengeResult => "challenge-result",
        SocietyEventKind::CandidateVote => "candidate-vote",
        SocietyEventKind::DefenderVote => "defender-vote",
        SocietyEventKind::CandidacyEnded => "candidacy-ended",
        SocietyEventKind::RoundStarted => "round-started",
    };
    format!("event:{}:{}:{kind}", hex::encode(id.block_hash), id.event_index)
}

impl Notifications {
    pub fn new(matrix: MatrixClient, room_id: String, store: Arc<Mutex<OverrideStore>>) -> Self {
        Self { matrix, room_id, store, sending: AsyncMutex::new(()) }
    }

    fn store(&self) -> Result<MutexGuard<'_, OverrideStore>> {
        self.store.lock().map_err(|_| anyhow!("notification store lock poisoned"))
    }

    /// `address (@handle)`, or the address with a linking hint. Adds the handle to `mentions`.
    async fn account<C: ChainData>(
        society: &Society<C>,
        prefix: &str,
        address: &str,
        mentions: &mut Vec<String>,
    ) -> Result<String> {
        Ok(match society.get_matrix_handle(address).await? {
            Some(handle) => {
                let display = messages::format_address_with_handle(address, Some(&handle));
                if !mentions.contains(&handle) {
                    mentions.push(handle);
                }
                display
            }
            None => format!("{address} (link your Matrix handle with {prefix}set_address)"),
        })
    }

    async fn render_header<C: ChainData>(society: &Society<C>, snapshot: &RoundSnapshot) -> Result<String> {
        // Each handle lookup is a few RPC round trips; resolve them together.
        let (candidate_displays, head, candidate_skeptic, defender_display, defender_skeptic) = tokio::try_join!(
            try_join_all(
                snapshot
                    .candidates
                    .iter()
                    .map(|candidate| society.format_account_display(&candidate.address)),
            ),
            display_optional(society, snapshot.head.as_deref()),
            display_optional(society, snapshot.candidate_skeptic.as_deref()),
            display_optional(society, snapshot.defender.as_ref().map(|defender| defender.address.as_str())),
            display_optional(society, snapshot.defender.as_ref().map(|defender| defender.skeptic.as_str())),
        )?;
        let candidates: Vec<Candidate> = snapshot
            .candidates
            .iter()
            .zip(candidate_displays)
            .map(|(candidate, address_or_handle)| Candidate {
                address_or_handle,
                bid_plancks: candidate.bid_plancks,
                tally: candidate.tally.clone(),
            })
            .collect();
        let defender = match &snapshot.defender {
            Some(defender) => Defender {
                address_or_handle: defender_display,
                skeptic: defender_skeptic,
                tally: defender.tally.clone(),
            },
            None => Defender {
                address_or_handle: None,
                skeptic: None,
                tally: crate::models::Tally { approvals: 0, rejections: 0 },
            },
        };
        Ok(messages::round_header_message(&RoundHeader {
            round: snapshot.round,
            candidates: &candidates,
            head: head.as_deref(),
            candidate_skeptic: candidate_skeptic.as_deref(),
            defender: &defender,
            round_end: snapshot.next_intake,
            blocks_left: snapshot.next_intake.saturating_sub(snapshot.block_number),
        }))
    }

    /// Returns the thread root for the snapshot's round, posting it first if needed.
    /// Caller holds `sending` through the HTTP request and durable acknowledgement.
    async fn ensure_root_locked<C: ChainData>(
        &self,
        society: &Society<C>,
        snapshot: &RoundSnapshot,
    ) -> Result<String> {
        if let Some(thread) = self.store()?.round_thread(&self.room_id, snapshot.round)? {
            return Ok(thread.event_id);
        }
        let header = Self::render_header(society, snapshot).await?;
        let body = format!("{header}{}", messages::round_header_footer(snapshot.block_number));
        let root = self
            .matrix
            .send_root_message(
                &self.room_id,
                &body,
                &transaction_id(&self.room_id, &format!("round:{}", snapshot.round)),
            )
            .await?;
        self.store()?.set_round_thread(&self.room_id, snapshot.round, &root, &header)?;
        Ok(root)
    }

    /// Edits the round's root when its content changed since the last post or edit.
    async fn refresh_header<C: ChainData>(&self, society: &Society<C>, snapshot: &RoundSnapshot) -> Result<()> {
        let header = Self::render_header(society, snapshot).await?;
        let _guard = self.sending.lock().await;
        let Some(thread) = self.store()?.round_thread(&self.room_id, snapshot.round)? else {
            return Ok(());
        };
        if thread.header == header {
            return Ok(());
        }
        let body = format!("{header}{}", messages::round_header_footer(snapshot.block_number));
        let key = format!("round-header:{}:{}", snapshot.round, snapshot.block_number);
        self.matrix
            .edit_message(&self.room_id, &thread.event_id, &body, &transaction_id(&self.room_id, &key))
            .await?;
        self.store()?.set_round_header(&self.room_id, snapshot.round, &header)
    }

    async fn send_locked(&self, root: &str, key: &str, body: &str, mentions: &[String]) -> Result<()> {
        if self.store()?.notification_sent(&self.room_id, key)? {
            return Ok(());
        }
        self.matrix
            .send_thread_message(&self.room_id, body, root, None, mentions, &transaction_id(&self.room_id, key))
            .await?;
        self.store()?.mark_notification_sent(&self.room_id, key)
    }

    pub async fn announce_event<C: ChainData>(
        &self,
        society: &Society<C>,
        prefix: &str,
        event: &SocietyEvent,
    ) -> Result<()> {
        let key = event_key(event);
        if self.store()?.notification_sent(&self.room_id, &key)? {
            return Ok(());
        }
        let mut mentions = Vec::new();
        let mut account = async |address: &str| Self::account(society, prefix, address, &mut mentions).await;
        let body = match event {
            SocietyEvent::RoundStarted { .. } => {
                let snapshot = society.round_snapshot().await?;
                let _guard = self.sending.lock().await;
                self.ensure_root_locked(society, &snapshot).await?;
                return self.store()?.mark_notification_sent(&self.room_id, &key);
            }
            SocietyEvent::Bid { block_number, address, bid_plancks, .. } => messages::new_bid_message(
                *block_number,
                &Bid { address_or_handle: account(address).await?, bid_plancks: *bid_plancks },
            ),
            SocietyEvent::Unbid { block_number, address, .. } => {
                messages::unbid_message(*block_number, &account(address).await?)
            }
            SocietyEvent::Vouch { block_number, address, voucher, bid_plancks, .. } => {
                let candidate = account(address).await?;
                messages::vouch_message(*block_number, &candidate, &account(voucher).await?, *bid_plancks)
            }
            SocietyEvent::Unvouch { block_number, address, .. } => {
                messages::unvouch_message(*block_number, &account(address).await?)
            }
            SocietyEvent::AutoUnbid { block_number, address, .. } => {
                messages::auto_unbid_message(*block_number, &account(address).await?)
            }
            SocietyEvent::ChallengeResult { block_number, defender, tally, .. } => {
                messages::challenge_result_message(*block_number, &account(defender).await?, tally)
            }
            SocietyEvent::CandidateVote { block_number, voter, candidate, approve, .. } => {
                let voter = account(voter).await?;
                let candidate = account(candidate).await?;
                let tally = society.vote_tally(event).await?;
                messages::candidate_vote_message(*block_number, &voter, &candidate, *approve, &tally)
            }
            SocietyEvent::DefenderVote { block_number, voter, defender, approve, .. } => {
                let voter = account(voter).await?;
                let defender = match defender {
                    Some(defender) => Some(account(defender).await?),
                    None => None,
                };
                let tally = society.vote_tally(event).await?;
                messages::defender_vote_message(*block_number, &voter, defender.as_deref(), *approve, &tally)
            }
            SocietyEvent::CandidacyEnded { block_number, address, outcome, .. } => {
                messages::candidacy_ended_message(*block_number, &account(address).await?, *outcome)
            }
        };
        // Only the person whose candidacy ended is pinged.
        if !matches!(event, SocietyEvent::CandidacyEnded { .. }) {
            mentions.clear();
        }
        let _guard = self.sending.lock().await;
        let Some(root) = self.store()?.latest_round_thread(&self.room_id)? else {
            return Err(anyhow!("round thread is not initialized"));
        };
        self.send_locked(&root, &key, &body, &mentions).await
    }

    pub async fn run_periodic<C: ChainData>(&self, society: Arc<Society<C>>, rpc_chain: SubxtKusama, prefix: String) {
        loop {
            if let Err(err) = self.poll(society.as_ref(), &prefix).await {
                error!(?err, "failed to poll notifications; reconnecting RPC");
                rpc_chain.reconnect().await;
            }
            sleep(Duration::from_secs(60)).await;
        }
    }

    async fn poll<C: ChainData>(&self, society: &Society<C>, prefix: &str) -> Result<()> {
        let snapshot = society.round_snapshot().await?;
        let root = {
            let _guard = self.sending.lock().await;
            self.ensure_root_locked(society, &snapshot).await?
        };
        self.refresh_header(society, &snapshot).await?;
        if !snapshot.claims_locked {
            self.announce_claims(society, prefix, &snapshot, &root).await?;
        }
        for reminder in due_reminders(&snapshot) {
            if self.store()?.notification_sent(&self.room_id, &reminder.key)? {
                continue;
            }
            let mut mentions = Vec::new();
            let account = Self::account(society, prefix, &reminder.address, &mut mentions).await?;
            let body = match reminder.kind {
                ReminderKind::Defender => messages::defender_reminder_message(&account),
                ReminderKind::DefenderSkeptic => messages::defender_skeptic_reminder_message(&account),
                ReminderKind::CandidateRemoval => messages::candidate_removal_reminder_message(&account),
            };
            let _guard = self.sending.lock().await;
            self.send_locked(&root, &reminder.key, &body, &mentions).await?;
        }
        Ok(())
    }

    /// Once per round, after claims unlock: who can claim right now.
    async fn announce_claims<C: ChainData>(
        &self,
        society: &Society<C>,
        prefix: &str,
        snapshot: &RoundSnapshot,
        root: &str,
    ) -> Result<()> {
        let key = format!("claim-open:{}", snapshot.round);
        let candidates = claimable(snapshot);
        if candidates.is_empty() || self.store()?.notification_sent(&self.room_id, &key)? {
            return Ok(());
        }
        let mut mentions = Vec::new();
        let mut accounts = Vec::with_capacity(candidates.len());
        for address in candidates {
            accounts.push(Self::account(society, prefix, address, &mut mentions).await?);
        }
        let body = messages::claim_open_message(snapshot.round, &accounts);
        let _guard = self.sending.lock().await;
        self.send_locked(root, &key, &body, &mentions).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chain::tests::FakeChain;
    use crate::models::{CandidacyOutcome, SocietyEventId, Tally};
    use crate::reminders::tests::snapshot;

    pub(crate) fn mock_matrix(
        responses: Vec<(u16, &'static str)>,
    ) -> (MatrixClient, std::sync::mpsc::Receiver<(String, serde_json::Value)>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut bytes = Vec::new();
                let header_end = loop {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    bytes.push(byte[0]);
                    if bytes.ends_with(b"\r\n\r\n") {
                        break bytes.len();
                    }
                };
                let headers = String::from_utf8(bytes.clone()).unwrap();
                let length: usize = headers
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                bytes.resize(header_end + length, 0);
                stream.read_exact(&mut bytes[header_end..]).unwrap();
                let body_json = serde_json::from_slice(&bytes[header_end..]).unwrap_or(serde_json::Value::Null);
                tx.send((headers.lines().next().unwrap().to_owned(), body_json)).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        (MatrixClient::new(&url, "token".into(), "@bot:test".into()).unwrap(), rx)
    }

    fn society(chain: FakeChain) -> Society<FakeChain> {
        Society::new(chain, OverrideStore::open(":memory:").unwrap())
    }

    fn chain_at(block: u64) -> FakeChain {
        FakeChain { round_snapshot: Some(snapshot(block)), ..FakeChain::default() }
    }

    fn recv(requests: &std::sync::mpsc::Receiver<(String, serde_json::Value)>) -> (String, serde_json::Value) {
        requests.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    #[test]
    fn transaction_ids_are_stable_scoped_and_safe() {
        let id = transaction_id("!room:example.org", "round:123");
        assert_eq!(id, transaction_id("!room:example.org", "round:123"));
        assert_ne!(id, transaction_id("!other:example.org", "round:123"));
        assert_ne!(id, transaction_id("!room:example.org", "round:124"));
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[tokio::test]
    async fn root_is_posted_once_per_round_and_survives_failed_sends() {
        let (matrix, requests) = mock_matrix(vec![
            (500, "{}"),
            (200, r#"{"event_id":"$round"}"#),
        ]);
        let society = society(chain_at(1));
        let notifications = Notifications::new(matrix, "!room:test".into(), society.notification_store());
        let snapshot = snapshot(1);
        let _guard = notifications.sending.lock().await;
        assert!(notifications.ensure_root_locked(&society, &snapshot).await.is_err());
        assert_eq!(notifications.ensure_root_locked(&society, &snapshot).await.unwrap(), "$round");
        assert_eq!(notifications.ensure_root_locked(&society, &snapshot).await.unwrap(), "$round");
        let (first, second) = (recv(&requests), recv(&requests));
        assert_eq!(first, second, "a retry reuses the transaction");
        let body = second.1["body"].as_str().unwrap();
        assert!(body.starts_with("ROUND 159\n"), "{body}");
        assert!(body.ends_with("(Last updated at block 1)."), "{body}");
        assert_eq!(second.1["m.mentions"]["user_ids"], serde_json::json!([]));
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn header_is_edited_only_when_its_content_changes() {
        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$round"}"#),
            (200, r#"{"event_id":"$edit"}"#),
        ]);
        let society = society(chain_at(1));
        let notifications = Notifications::new(matrix, "!room:test".into(), society.notification_store());
        let mut snapshot = snapshot(1);
        {
            let _guard = notifications.sending.lock().await;
            notifications.ensure_root_locked(&society, &snapshot).await.unwrap();
        }
        recv(&requests);
        // Same content one block later: the footer alone does not trigger an edit.
        snapshot.block_number = 2;
        notifications.refresh_header(&society, &snapshot).await.unwrap();
        snapshot.candidates[0].tally.approvals = 9;
        notifications.refresh_header(&society, &snapshot).await.unwrap();
        notifications.refresh_header(&society, &snapshot).await.unwrap();
        let (line, edit) = recv(&requests);
        assert!(line.starts_with("PUT /_matrix/client/v3/rooms/%21room%3Atest/send/m.room.message/"));
        assert_eq!(edit["m.relates_to"], serde_json::json!({"rel_type": "m.replace", "event_id": "$round"}));
        assert!(edit["m.new_content"]["body"].as_str().unwrap().contains("9 approvals"));
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn events_go_to_the_latest_round_and_only_endings_ping() {
        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$vote"}"#),
            (200, r#"{"event_id":"$ended"}"#),
        ]);
        let chain = FakeChain {
            vote_tally: Some(Tally { approvals: 1, rejections: 0 }),
            ..FakeChain::default()
        };
        let society = society(chain);
        let store = society.notification_store();
        store.lock().unwrap().set_round_thread("!room:test", 158, "$old", "h").unwrap();
        store.lock().unwrap().set_round_thread("!room:test", 159, "$new", "h").unwrap();
        store.lock().unwrap().link_address(crate::chain::tests::CANDIDATE, "@cand:test").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store);
        let id = |kind| SocietyEventId { block_hash: [1; 32], event_index: 0, kind };
        let vote = SocietyEvent::CandidateVote {
            id: id(SocietyEventKind::CandidateVote),
            block_number: 5,
            voter: crate::chain::tests::MEMBER.into(),
            candidate: crate::chain::tests::CANDIDATE.into(),
            approve: true,
        };
        let ended = SocietyEvent::CandidacyEnded {
            id: id(SocietyEventKind::CandidacyEnded),
            block_number: 6,
            address: crate::chain::tests::CANDIDATE.into(),
            outcome: CandidacyOutcome::Claimed,
        };
        notifications.announce_event(&society, "!", &vote).await.unwrap();
        notifications.announce_event(&society, "!", &vote).await.unwrap();
        notifications.announce_event(&society, "!", &ended).await.unwrap();
        let (_, vote) = recv(&requests);
        assert_eq!(vote["m.relates_to"]["event_id"], "$new");
        assert_eq!(vote["m.mentions"]["user_ids"], serde_json::json!([]));
        assert!(vote["body"].as_str().unwrap().ends_with("Current tally: 1 approval / 0 rejections"));
        assert!(vote["body"].as_str().unwrap().contains("(link your Matrix handle with !set_address)"));
        let (_, ended) = recv(&requests);
        assert_eq!(ended["m.mentions"]["user_ids"], serde_json::json!(["@cand:test"]));
        assert!(ended["body"].as_str().unwrap().starts_with("Claimed membership (block 6)"));
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn poll_sends_claim_update_and_reminders_once() {
        // 3 days before the rotation, claims unlocked, a defender whose skeptic has not voted.
        let block = 100_800 - 40_000;
        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$round"}"#),
            (200, r#"{"event_id":"$claims"}"#),
            (200, r#"{"event_id":"$defender"}"#),
            (200, r#"{"event_id":"$skeptic"}"#),
        ]);
        let society = society(chain_at(block));
        let notifications = Notifications::new(matrix, "!room:test".into(), society.notification_store());
        notifications.poll(&society, "!").await.unwrap();
        notifications.poll(&society, "!").await.unwrap();
        let bodies: Vec<String> = (0..4)
            .map(|_| recv(&requests).1["body"].as_str().unwrap().to_owned())
            .collect();
        assert!(bodies[1].starts_with("ROUND 159 candidates can now claim membership"));
        assert!(bodies[1].contains("· approved"));
        assert!(!bodies[1].contains("rejected"));
        assert!(bodies[2].starts_with("Defender reminder"));
        assert!(bodies[3].starts_with("Defender skeptic reminder"));
        assert!(requests.try_recv().is_err(), "the second poll changes nothing");
    }

    #[tokio::test]
    async fn claim_update_waits_while_claims_are_locked() {
        let (matrix, requests) = mock_matrix(vec![(200, r#"{"event_id":"$round"}"#)]);
        let mut snapshot = snapshot(1);
        snapshot.claims_locked = true;
        snapshot.defender = None;
        let society = society(FakeChain { round_snapshot: Some(snapshot), ..FakeChain::default() });
        let notifications = Notifications::new(matrix, "!room:test".into(), society.notification_store());
        notifications.poll(&society, "!").await.unwrap();
        recv(&requests);
        assert!(requests.try_recv().is_err());
    }
}
