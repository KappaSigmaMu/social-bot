use crate::chain::{ChainData, Society, SubxtKusama};
use crate::matrix::{MatrixClient, PoiMedia};
use crate::messages;
use crate::models::{Bid, SocietyEvent, SocietyEventKind};
use crate::reminders::{ReminderKind, due_reminders, due_weekly_reminders};
use crate::store::OverrideStore;
use anyhow::{Result, anyhow};
use blake2::{Blake2b512, Digest};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::sleep;
use tracing::error;

const POI_RECEIPT: &str = "Proof of ink media recorded for this round. This records the post, not a judgment of the ink.";

pub struct Notifications {
    matrix: MatrixClient,
    room_id: String,
    store: Arc<Mutex<OverrideStore>>,
    sending: AsyncMutex<()>,
}

#[derive(Default)]
struct AccountMentions {
    user_ids: Vec<String>,
    unverified: Vec<String>,
}

impl AccountMentions {
    fn with_verification_hint(&self, mut body: String, prefix: &str) -> String {
        for handle in &self.unverified {
            body.push_str(&format!("\n`{handle}`: this saved link is unverified; re-verify with signed `{prefix}set_address <address>`."));
        }
        body
    }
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
        SocietyEventKind::Inducted => "inducted",
        SocietyEventKind::CandidateRemoved => "candidate-removed",
        SocietyEventKind::Challenged => "challenged",
    };
    format!(
        "event:{}:{}:{kind}",
        hex::encode(id.block_hash),
        id.event_index
    )
}

fn poi_authorized(sender: &str, handle: Option<&str>) -> bool {
    handle == Some(sender)
}

impl Notifications {
    pub fn new(matrix: MatrixClient, room_id: String, store: Arc<Mutex<OverrideStore>>) -> Self {
        Self {
            matrix,
            room_id,
            store,
            sending: AsyncMutex::new(()),
        }
    }

    fn store(&self) -> Result<MutexGuard<'_, OverrideStore>> {
        self.store
            .lock()
            .map_err(|_| anyhow!("notification store lock poisoned"))
    }

    // Caller holds sending through the HTTP request and durable acknowledgement.
    async fn ensure_root_locked(&self, prefix: &str, cycle: u64) -> Result<String> {
        if let Some(root) = self.store()?.challenge_thread(&self.room_id, cycle)? {
            return Ok(root);
        }
        let root = self
            .matrix
            .send_root_message(
                &self.room_id,
                &messages::challenge_thread_message(cycle, prefix),
                &transaction_id(&self.room_id, &format!("challenge:{cycle}")),
            )
            .await?;
        self.store()?
            .set_challenge_thread(&self.room_id, cycle, &root)?;
        Ok(root)
    }

    async fn bootstrap<C: ChainData>(&self, society: &Society<C>, prefix: &str) -> Result<()> {
        let _guard = self.sending.lock().await;
        let cycle = society.challenge_round_count().await?;
        self.ensure_root_locked(prefix, cycle).await?;
        Ok(())
    }

    async fn send_locked(
        &self,
        root: &str,
        key: &str,
        body: &str,
        mentions: &[String],
    ) -> Result<()> {
        if self.store()?.notification_sent(&self.room_id, key)? {
            return Ok(());
        }
        self.matrix
            .send_thread_message(
                &self.room_id,
                body,
                root,
                None,
                mentions,
                &transaction_id(&self.room_id, key),
            )
            .await?;
        self.store()?.mark_notification_sent(&self.room_id, key)?;
        Ok(())
    }

    async fn send(&self, cycle: u64, key: &str, body: &str, mentions: &[String]) -> Result<()> {
        let _guard = self.sending.lock().await;
        let root = self.store()?.challenge_thread(&self.room_id, cycle)?
            .ok_or_else(|| anyhow!("challenge rotation {cycle} has not been announced"))?;
        self.send_locked(&root, key, body, mentions).await
    }

    async fn account<C: ChainData>(
        society: &Society<C>,
        address: &str,
        mentions: &mut AccountMentions,
    ) -> Result<String> {
        let handle = match society.get_matrix_handle(address).await? {
            Some(handle) => Some(handle),
            None => {
                let store = society.notification_store();
                let handle = store.lock().map_err(|_| anyhow!("override store lock poisoned"))?
                    .legacy_matrix_handle_for_address(address)?;
                if let Some(handle) = &handle
                    && !mentions.unverified.contains(handle) {
                    mentions.unverified.push(handle.clone());
                }
                handle
            }
        };
        if let Some(handle) = &handle
            && !mentions.user_ids.contains(handle) {
            mentions.user_ids.push(handle.clone());
        }
        Ok(match handle.as_deref() {
            Some(handle) => messages::format_address_with_handle(address, Some(handle)),
            None => format!("{address} (link your Matrix handle with !set_address)"),
        })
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
        let mut mentions = AccountMentions::default();
        let mut body = match event {
            SocietyEvent::Challenged { cycle, .. } => {
                let _guard = self.sending.lock().await;
                self.ensure_root_locked(prefix, *cycle).await?;
                self.store()?.mark_notification_sent(&self.room_id, &key)?;
                return Ok(());
            }
            SocietyEvent::Bid {
                block_number,
                address,
                bid_plancks,
                ..
            } => messages::new_bid_message(
                *block_number,
                &Bid {
                    address_or_handle: Self::account(society, address, &mut mentions).await?,
                    bid_plancks: *bid_plancks,
                },
            ),
            SocietyEvent::Unbid {
                block_number,
                address,
                ..
            } => messages::unbid_message(
                *block_number,
                &Self::account(society, address, &mut mentions).await?,
            ),
            SocietyEvent::Vouch { block_number, address, voucher, bid_plancks, .. } => {
                messages::vouch_message(
                    *block_number,
                    &Self::account(society, address, &mut mentions).await?,
                    &Self::account(society, voucher, &mut mentions).await?,
                    *bid_plancks,
                )
            }
            SocietyEvent::Unvouch { block_number, address, .. } => messages::unvouch_message(
                *block_number, &Self::account(society, address, &mut mentions).await?,
            ),
            SocietyEvent::AutoUnbid { block_number, address, .. } => messages::auto_unbid_message(
                *block_number, &Self::account(society, address, &mut mentions).await?,
            ),
            SocietyEvent::ChallengeResult { block_number, defender, summary, suspended, .. } => {
                messages::challenge_result_message(
                    *block_number,
                    &Self::account(society, defender, &mut mentions).await?,
                    summary,
                    *suspended,
                )
            }
            SocietyEvent::CandidateVote {
                block_number,
                voter,
                candidate,
                approve,
                ..
            } => {
                let voter = Self::account(society, voter, &mut mentions).await?;
                let candidate = Self::account(society, candidate, &mut mentions).await?;
                messages::candidate_vote_message(*block_number, &voter, &candidate, *approve)
            }
            SocietyEvent::DefenderVote {
                block_number,
                voter,
                defender,
                approve,
                ..
            } => {
                let voter = Self::account(society, voter, &mut mentions).await?;
                let defender = match defender {
                    Some(address) => Some(Self::account(society, address, &mut mentions).await?),
                    None => None,
                };
                messages::defender_vote_message(
                    *block_number,
                    &voter,
                    defender.as_deref(),
                    *approve,
                )
            }
            SocietyEvent::Inducted {
                block_number,
                address,
                ..
            } => messages::induction_message(
                *block_number,
                &Self::account(society, address, &mut mentions).await?,
            ),
            SocietyEvent::CandidateRemoved {
                block_number,
                address,
                ..
            } => messages::candidate_removed_message(
                *block_number,
                &Self::account(society, address, &mut mentions).await?,
            ),
        };
        if matches!(event, SocietyEvent::CandidateVote { .. } | SocietyEvent::DefenderVote { .. }) {
            let summary = society.vote_summary(event).await?;
            body.push_str(&messages::vote_summary_message(
                &summary, matches!(event, SocietyEvent::DefenderVote { .. }),
            ));
        }
        if !matches!(event, SocietyEvent::Inducted { .. } | SocietyEvent::CandidateRemoved { .. }) {
            mentions.user_ids.clear();
        }
        let body = mentions.with_verification_hint(body, prefix);
        let _guard = self.sending.lock().await;
        let Some(root) = self.store()?.latest_challenge_thread(&self.room_id)? else {
            return Err(anyhow!("startup challenge thread is not initialized"));
        };
        self.send_locked(&root, &key, &body, &mentions.user_ids).await
    }

    pub async fn run_periodic<C: ChainData>(
        &self,
        society: Arc<Society<C>>,
        rpc_chain: SubxtKusama,
        prefix: String,
    ) {
        loop {
            match self.bootstrap(society.as_ref(), &prefix).await {
                Ok(()) => break,
                Err(err) => {
                    error!(?err, "failed to initialize challenge thread; reconnecting RPC");
                    rpc_chain.reconnect().await;
                    sleep(Duration::from_secs(5)).await;
                }
            }
        }
        loop {
            if let Err(err) = self.poll(society.as_ref(), &prefix).await {
                error!(?err, "failed to poll notifications; reconnecting RPC");
                rpc_chain.reconnect().await;
            }
            sleep(Duration::from_secs(60)).await;
        }
    }

    async fn poll<C: ChainData>(&self, society: &Society<C>, prefix: &str) -> Result<()> {
        let snapshot = society.reminder_snapshot().await?;
        let Some(root) = self.store()?.challenge_thread(&self.room_id, snapshot.cycle)? else {
            return Ok(());
        };
        let period = society.get_candidate_period().await?;
        let key = format!("period:{}:{:?}", snapshot.period_cycle, period.kind);
        if !self.store()?.notification_sent(&self.room_id, &key)? {
            let defender = society.get_defending().await?;
            let candidates = society.get_candidates().await?;
            let head = society.get_head_display().await?;
            let skeptic = society.get_candidate_skeptic().await?;
            let body = messages::period_message(
                &period,
                &defender,
                &candidates,
                head.as_deref(),
                skeptic.as_deref(),
                true,
            );
            self.send(snapshot.cycle, &key, &body, &[]).await?;
        }
        self.poll_poi(society, &snapshot, prefix).await?;
        let confirmed = match snapshot.defender.as_deref() {
            Some(address) => self.store()?
                .media_poi_confirmed(&self.room_id, &root, snapshot.cycle, address)?,
            None => false,
        };
        for reminder in due_reminders(&snapshot, confirmed) {
            let mut mentions = AccountMentions::default();
            let account = Self::account(society, &reminder.address, &mut mentions).await?;
            let body = messages::weekly_reminder_message(&reminder.kind, &account);
            let body = mentions.with_verification_hint(body, prefix);
            let _guard = self.sending.lock().await;
            // A confirmation can arrive while the account lookup is in flight.
            if matches!(reminder.kind, ReminderKind::DefenderPoi)
                && self.store()?.media_poi_confirmed(&self.room_id, &root, snapshot.cycle, &reminder.address)?
            {
                continue;
            }
            self.send_locked(&root, &reminder.key, &body, &mentions.user_ids)
                .await?;
        }
        let weekly = society.weekly_snapshot().await?;
        self.send_weekly_reminders(society, prefix, &weekly).await?;
        Ok(())
    }

    async fn send_weekly_reminders<C: ChainData>(
        &self,
        society: &Society<C>,
        prefix: &str,
        snapshot: &crate::models::WeeklySnapshot,
    ) -> Result<()> {
        for reminder in due_weekly_reminders(snapshot) {
            if self.store()?.notification_sent(&self.room_id, &reminder.key)? {
                continue;
            }
            let mut mentions = AccountMentions::default();
            let account = Self::account(society, &reminder.address, &mut mentions).await?;
            let body = messages::weekly_reminder_message(&reminder.kind, &account);
            let body = mentions.with_verification_hint(body, prefix);
            self.send(snapshot.cycle, &reminder.key, &body, &mentions.user_ids).await?;
        }
        Ok(())
    }

    async fn poi_accounts<C: ChainData>(society: &Society<C>, snapshot: &crate::models::ReminderSnapshot) -> Result<Vec<String>> {
        let mut addresses = society.get_candidate_addresses().await?;
        if let Some(defender) = &snapshot.defender
            && !addresses.contains(defender) {
            addresses.push(defender.clone());
        }
        Ok(addresses)
    }

    async fn poll_poi<C: ChainData>(&self, society: &Society<C>, snapshot: &crate::models::ReminderSnapshot, prefix: &str) -> Result<()> {
        let Some(root) = self.store()?.challenge_thread(&self.room_id, snapshot.cycle)? else { return Ok(()); };
        for address in Self::poi_accounts(society, snapshot).await? {
            let mut mentions = AccountMentions::default();
            let account = Self::account(society, &address, &mut mentions).await?;
            let _guard = self.sending.lock().await;
            if self.store()?.media_poi_confirmed(&self.room_id, &root, snapshot.cycle, &address)? {
                let key = format!("poi-confirmed:{}:{root}:{address}", snapshot.cycle);
                self.send_locked(&root, &key, &format!("`{account}`: {POI_RECEIPT}"), &[]).await?;
            } else if snapshot.defender.as_deref() != Some(address.as_str()) {
                let key = format!("candidate-poi:{}:{root}:{address}", snapshot.cycle);
                let body = mentions.with_verification_hint(messages::candidate_poi_reminder_message(&account), prefix);
                self.send_locked(&root, &key, &body, &mentions.user_ids).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn handle_media<C: ChainData>(&self, society: &Society<C>, media: PoiMedia<'_>) -> Result<()> {
        self.record_media(society, media, None).await?;
        Ok(())
    }

    pub(crate) async fn handle_poi<C: ChainData>(&self, society: &Society<C>, address: &str, media: PoiMedia<'_>) -> Result<String> {
        let Some(account) = crate::ss58::decode_account_id(address) else {
            return Ok("Invalid SS58 address.".to_owned());
        };
        let address = crate::ss58::encode_account_id(&account, 2);
        if self.record_media(society, media, Some(&address)).await? {
            Ok(format!("`{address}`: {POI_RECEIPT}"))
        } else {
            Ok("PoI not recorded: use media in the current round thread for a current defender or candidate. A known account's media must come from its linked Matrix ID.".to_owned())
        }
    }

    async fn record_media<C: ChainData>(&self, society: &Society<C>, media: PoiMedia<'_>, explicit_address: Option<&str>) -> Result<bool> {
        let snapshot = society.reminder_snapshot().await?;
        let _guard = self.sending.lock().await;
        if self.store()?.challenge_thread(&self.room_id, snapshot.cycle)?.as_deref() != Some(media.root) {
            return Ok(false);
        }
        let mut recorded = false;
        for address in Self::poi_accounts(society, &snapshot).await? {
            if explicit_address.is_some_and(|requested| requested != address) {
                continue;
            }
            let handle = society.get_matrix_handle(&address).await?;
            if !poi_authorized(media.sender, handle.as_deref())
                && !(explicit_address.is_some() && handle.is_none()) {
                continue;
            }
            self.store()?.confirm_media_poi(&self.room_id, media.root, snapshot.cycle, &address, media.event_id)?;
            recorded = true;
        }
        Ok(recorded)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) const UNLINKED: &str = "FUfBKr2pDxKrxmExGp4hjU6St4BDgffzKcyAqv6pruGnez1";

    pub(crate) fn poi_test_society() -> Society<impl ChainData> {
        Society::new(PoiChain, OverrideStore::open(":memory:").unwrap())
    }


    #[test]
    fn transaction_ids_are_stable_scoped_and_safe() {
        let id = transaction_id("!room:example.org", "week:123");
        assert_eq!(id, transaction_id("!room:example.org", "week:123"));
        assert_ne!(id, transaction_id("!other:example.org", "week:123"));
        assert_ne!(id, transaction_id("!room:example.org", "week:124"));
        assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
    }

    #[test]
    fn poi_requires_exact_linked_defender_handle() {
        assert!(poi_authorized(
            "@alice:example.org",
            Some("@alice:example.org")
        ));
        assert!(!poi_authorized("@alice:example.org", None));
        assert!(!poi_authorized(
            "@mallory:example.org",
            Some("@alice:example.org")
        ));
        assert!(!poi_authorized(
            "@Alice:example.org",
            Some("@alice:example.org")
        ));
    }

    pub(crate) fn mock_matrix(
        responses: Vec<(u16, &'static str)>,
    ) -> (
        MatrixClient,
        std::sync::mpsc::Receiver<(String, serde_json::Value)>,
    ) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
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
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse().unwrap())
                    })
                    .unwrap_or(0);
                bytes.resize(header_end + length, 0);
                stream.read_exact(&mut bytes[header_end..]).unwrap();
                tx.send((
                    headers.lines().next().unwrap().to_owned(),
                    if length == 0 { serde_json::Value::Null } else { serde_json::from_slice(&bytes[header_end..]).unwrap() },
                ))
                .unwrap();
                write!(stream, "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (
            MatrixClient::new(&url, "token".into(), "@bot:test".into()).unwrap(),
            rx,
        )
    }

    #[tokio::test]
    async fn failed_sends_retry_same_transaction_and_restart_reuses_root() {
        let (matrix, requests) = mock_matrix(vec![
            (500, "{}"),
            (200, r#"{"event_id":"$week-one"}"#),
            (500, "{}"),
            (200, r#"{"event_id":"$notification"}"#),
            (200, r#"{"event_id":"$week-two"}"#),
        ]);
        let db = tempfile::NamedTempFile::new().unwrap();
        let store = Arc::new(Mutex::new(OverrideStore::open(db.path()).unwrap()));
        let notifications = Notifications::new(matrix.clone(), "!room:test".into(), store.clone());
        let cycle = 7;
        {
            let _guard = notifications.sending.lock().await;
            assert!(notifications.ensure_root_locked("!", cycle).await.is_err());
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .challenge_thread("!room:test", cycle)
                    .unwrap(),
                None
            );
            let root = notifications.ensure_root_locked("!", cycle).await.unwrap();
            assert_eq!(root, "$week-one");
            assert!(
                notifications
                    .send_locked(&root, "event:one", "event body", &[])
                    .await
                    .is_err()
            );
            assert!(
                !store
                    .lock()
                    .unwrap()
                    .notification_sent("!room:test", "event:one")
                    .unwrap()
            );
            notifications
                .send_locked(&root, "event:one", "event body", &[])
                .await
                .unwrap();
            assert!(
                store
                    .lock()
                    .unwrap()
                    .notification_sent("!room:test", "event:one")
                    .unwrap()
            );
        }
        drop(notifications);
        drop(store);
        let reopened = Notifications::new(
            matrix,
            "!room:test".into(),
            Arc::new(Mutex::new(OverrideStore::open(db.path()).unwrap())),
        );
        {
            let _guard = reopened.sending.lock().await;
            assert_eq!(
                reopened.ensure_root_locked("!", cycle).await.unwrap(),
                "$week-one"
            );
            reopened
                .send_locked("$week-one", "event:one", "event body", &[])
                .await
                .unwrap();
            assert_eq!(
                reopened
                    .ensure_root_locked("!", cycle + 1)
                    .await
                    .unwrap(),
                "$week-two"
            );
        }
        let sent: Vec<_> = (0..5)
            .map(|_| requests.recv_timeout(Duration::from_secs(5)).unwrap())
            .collect();
        assert_eq!(sent[0], sent[1]);
        assert_eq!(sent[2], sent[3]);
        assert_ne!(sent[1].0, sent[4].0);
        assert_eq!(sent[3].1["m.relates_to"]["event_id"], "$week-one");
        assert_eq!(sent[3].1["m.relates_to"]["rel_type"], "m.thread");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn simultaneous_senders_create_only_one_challenge_root() {
        let (matrix, requests) = mock_matrix(vec![(200, r#"{"event_id":"$root"}"#)]);
        let notifications = Notifications::new(
            matrix,
            "!room:test".into(),
            Arc::new(Mutex::new(OverrideStore::open(":memory:").unwrap())),
        );
        let ensure = || async {
            let _guard = notifications.sending.lock().await;
            notifications
                .ensure_root_locked("!", 7)
                .await
                .unwrap()
        };
        let (first, second) = tokio::join!(ensure(), ensure());
        assert_eq!(first, "$root");
        assert_eq!(second, first);
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn challenged_events_rotate_threads_and_replay_does_not_duplicate_roots() {
        use crate::models::{SocietyEventId, SocietyEventKind};

        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$round-seven"}"#),
            (200, r#"{"event_id":"$unbid-seven"}"#),
            (200, r#"{"event_id":"$round-eight"}"#),
            (200, r#"{"event_id":"$unbid-eight"}"#),
        ]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        let notifications = Notifications::new(matrix.clone(), "!room:test".into(), store.clone());
        let challenged = |cycle| SocietyEvent::Challenged {
            id: SocietyEventId {
                block_hash: [cycle as u8; 32],
                event_index: 1,
                kind: SocietyEventKind::Challenged,
            },
            cycle,
        };
        let unbid = |cycle| SocietyEvent::Unbid {
            id: SocietyEventId {
                block_hash: [cycle as u8; 32],
                event_index: 2,
                kind: SocietyEventKind::Unbid,
            },
            block_number: cycle,
            address: "defender".into(),
        };
        notifications.bootstrap(&society, "!").await.unwrap();
        let startup_restart = Notifications::new(matrix.clone(), "!room:test".into(), store.clone());
        startup_restart.bootstrap(&society, "!").await.unwrap();
        notifications.announce_event(&society, "!", &challenged(7)).await.unwrap();
        notifications.announce_event(&society, "!", &unbid(7)).await.unwrap();
        notifications.announce_event(&society, "!", &challenged(8)).await.unwrap();
        let restarted = Notifications::new(matrix, "!room:test".into(), store);
        restarted.announce_event(&society, "!", &challenged(8)).await.unwrap();
        restarted.announce_event(&society, "!", &challenged(7)).await.unwrap();
        restarted.announce_event(&society, "!", &unbid(8)).await.unwrap();

        let sent: Vec<_> = (0..4)
            .map(|_| requests.recv_timeout(Duration::from_secs(5)).unwrap().1)
            .collect();
        assert!(sent[0].get("m.relates_to").is_none());
        assert_eq!(sent[1]["m.relates_to"]["event_id"], "$round-seven");
        assert!(sent[2].get("m.relates_to").is_none());
        assert_eq!(sent[3]["m.relates_to"]["event_id"], "$round-eight");
        for reply in [&sent[1], &sent[3]] {
            assert_eq!(reply["m.relates_to"]["rel_type"], "m.thread");
        }
        assert!(requests.try_recv().is_err());
    }

    struct PoiChain;

    #[async_trait::async_trait]
    impl ChainData for PoiChain {
        async fn member_addresses(&self) -> Result<Vec<String>> {
            anyhow::bail!("unused")
        }
        async fn suspended_member_addresses(&self) -> Result<Vec<String>> {
            anyhow::bail!("unused")
        }
        async fn bids_raw(&self) -> Result<Vec<Bid>> {
            anyhow::bail!("unused")
        }
        async fn candidates_raw(&self) -> Result<Vec<crate::models::Candidate>> {
            Ok(vec![
                crate::models::Candidate { address_or_handle: "candidate".into(), bid_plancks: 0, tally: crate::models::Tally { approvals: 1, rejections: 0 } },
                crate::models::Candidate { address_or_handle: UNLINKED.into(), bid_plancks: 0, tally: crate::models::Tally { approvals: 1, rejections: 0 } },
            ])
        }
        async fn strikes(&self, _: &str) -> Result<u64> {
            anyhow::bail!("unused")
        }
        async fn defending_raw(&self) -> Result<crate::models::Defender> {
            anyhow::bail!("unused")
        }
        async fn head_address(&self) -> Result<Option<String>> {
            anyhow::bail!("unused")
        }
        async fn candidate_skeptic(&self) -> Result<Option<String>> {
            anyhow::bail!("unused")
        }
        async fn founder(&self) -> Result<Option<String>> {
            anyhow::bail!("unused")
        }
        async fn block_number(&self) -> Result<u64> {
            anyhow::bail!("unused")
        }
        async fn relay_block_number(&self) -> Result<u64> {
            anyhow::bail!("unused")
        }
        async fn next_intake_at(&self) -> Result<Option<u64>> {
            anyhow::bail!("unused")
        }
        async fn identity_matrix_handle(&self, address: &str) -> Result<Option<String>> {
            Ok(match address {
                "defender" => Some("@defender:test".into()),
                "candidate" => Some("@candidate:test".into()),
                _ => None,
            })
        }
        async fn reminder_snapshot(&self) -> Result<crate::models::ReminderSnapshot> {
            Ok(crate::models::ReminderSnapshot {
                block_number: 100,
                cycle: 7,
                period_cycle: 9,
                defender: Some("defender".into()),
                defender_deadline_block: 200,
                candidates: Vec::new(),
            })
        }
    }

    #[tokio::test]
    async fn media_counts_for_defender_and_approved_candidate_only_in_active_thread() {
        let (matrix, requests) = mock_matrix(vec![]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        store.lock().unwrap().set_challenge_thread("!room:test", 7, "$active").unwrap();
        store.lock().unwrap().set_challenge_thread("!room:test", 6, "$old").unwrap();
        store.lock().unwrap().set_challenge_thread("!room:test", 8, "$next").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        for (sender, root) in [("@someone:test", "$active"), ("@defender:test", "$old"), ("@defender:test", "$next")] {
            assert!(!notifications.record_media(&society, PoiMedia { sender, root, event_id: "$media" }, None).await.unwrap());
        }
        for (sender, address) in [("@defender:test", "defender"), ("@candidate:test", "candidate")] {
            assert!(notifications.record_media(&society, PoiMedia { sender, root: "$active", event_id: "$media" }, None).await.unwrap());
            let store = store.lock().unwrap();
            assert!(store.media_poi_confirmed("!room:test", "$active", 7, address).unwrap());
            assert!(!store.media_poi_confirmed("!room:test", "$active", 8, address).unwrap());
            assert!(!store.media_poi_confirmed("!room:test", "$next", 7, address).unwrap());
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn candidate_changes_reply_with_mentions_and_deduplicate() {
        use crate::chain::tests::FakeChain;
        use crate::models::SocietyEventId;

        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$root"}"#),
            (200, r#"{"event_id":"$induction"}"#),
            (200, r#"{"event_id":"$removal"}"#),
        ]);
        let mut chain = FakeChain::default();
        chain.identities.insert("candidate".into(), "@candidate:test".into());
        let society = Society::new(chain, OverrideStore::open(":memory:").unwrap());
        let notifications = Notifications::new(
            matrix,
            "!room:test".into(),
            society.notification_store(),
        );
        {
            let _guard = notifications.sending.lock().await;
            notifications.ensure_root_locked("!", 7).await.unwrap();
        }
        let induction = SocietyEvent::Inducted {
            id: SocietyEventId {
                block_hash: [1; 32],
                event_index: 0,
                kind: SocietyEventKind::Inducted,
            },
            block_number: 42,
            address: "candidate".into(),
        };
        let removal = SocietyEvent::CandidateRemoved {
            id: SocietyEventId {
                block_hash: [1; 32],
                event_index: 1,
                kind: SocietyEventKind::CandidateRemoved,
            },
            block_number: 42,
            address: "other".into(),
        };
        for event in [&induction, &removal, &induction, &removal] {
            notifications.announce_event(&society, "!", event).await.unwrap();
        }
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let inducted = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
        let removed = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
        assert!(inducted["body"].as_str().unwrap().contains("Inducted"));
        assert_eq!(inducted["m.mentions"]["user_ids"], serde_json::json!(["@candidate:test"]));
        assert_eq!(inducted["m.relates_to"]["event_id"], "$root");
        assert_eq!(inducted["m.relates_to"]["rel_type"], "m.thread");
        assert!(removed["body"].as_str().unwrap().contains("removed without membership"));
        assert_eq!(removed["m.relates_to"]["event_id"], "$root");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn weekly_reminders_tag_accounts_and_survive_restart() {
        use crate::chain::tests::FakeChain;
        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$root"}"#),
            (200, r#"{"event_id":"$claim"}"#),
            (200, r#"{"event_id":"$candidate-skeptic"}"#),
            (200, r#"{"event_id":"$self-vote"}"#),
            (200, r#"{"event_id":"$defender-skeptic"}"#),
            (200, r#"{"event_id":"$next-root"}"#),
            (200, r#"{"event_id":"$claim-next-round"}"#),
        ]);
        let mut chain = FakeChain::default();
        for address in ["candidate-skeptic", "defender", "defender-skeptic"] {
            chain.identities.insert(address.into(), format!("@{address}:test"));
        }
        let society = Society::new(chain, OverrideStore::open(":memory:").unwrap());
        let db = tempfile::NamedTempFile::new().unwrap();
        let notifications = Notifications::new(matrix.clone(), "!room:test".into(),
            Arc::new(Mutex::new(OverrideStore::open(db.path()).unwrap())));
        let mut snapshot = crate::reminders::tests::weekly_snapshot(1_600);
        {
            let _guard = notifications.sending.lock().await;
            notifications.ensure_root_locked("!", snapshot.cycle).await.unwrap();
        }
        let mut old = snapshot.candidates[0].clone();
        old.address = "unclaimed".into();
        old.round -= 1;
        snapshot.candidates.push(old);
        notifications.send_weekly_reminders(&society, "!", &snapshot).await.unwrap();
        drop(notifications);
        let restarted = Notifications::new(matrix, "!room:test".into(),
            Arc::new(Mutex::new(OverrideStore::open(db.path()).unwrap())));
        restarted.send_weekly_reminders(&society, "!", &snapshot).await.unwrap();
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let claim = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
        assert!(claim["body"].as_str().unwrap().contains("unclaimed"));
        assert!(claim["body"].as_str().unwrap().contains("!set_address"));
        assert_eq!(claim["m.mentions"]["user_ids"], serde_json::json!([]));
        for address in ["candidate-skeptic", "defender", "defender-skeptic"] {
            let message = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
            assert_eq!(message["m.mentions"]["user_ids"], serde_json::json!([format!("@{address}:test")]));
            assert!(message["formatted_body"].as_str().unwrap().contains("https://matrix.to/#/"));
            assert_eq!(message["m.relates_to"]["event_id"], "$root");
        }
        assert!(requests.try_recv().is_err());
        snapshot.cycle += 1;
        snapshot.round += 1;
        snapshot.block_number = 1_700;
        snapshot.candidates.remove(0);
        {
            let _guard = restarted.sending.lock().await;
            restarted.ensure_root_locked("!", snapshot.cycle).await.unwrap();
        }
        restarted.send_weekly_reminders(&society, "!", &snapshot).await.unwrap();
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let rollover = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
        assert!(rollover["body"].as_str().unwrap().contains("Claim open"));
        assert_eq!(rollover["m.relates_to"]["event_id"], "$next-root");
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn weekly_events_post_without_pings_and_votes_include_tallies() {
        use crate::chain::tests::FakeChain;
        use crate::models::{SocietyEventId, Tally, VoteSummary};
        let (matrix, requests) = mock_matrix(vec![(200, r#"{"event_id":"$event"}"#); 7]);
        let summary = VoteSummary { tally: Tally { approvals: 9, rejections: 4 }, voters: 2, active: true };
        let mut chain = FakeChain::default();
        chain.vote_summary = Some(summary.clone());
        chain.identities.insert("candidate".into(), "@candidate:test".into());
        let society = Society::new(chain, OverrideStore::open(":memory:").unwrap());
        let notifications = Notifications::new(matrix, "!room:test".into(), society.notification_store());
        {
            let _guard = notifications.sending.lock().await;
            notifications.ensure_root_locked("!", 7).await.unwrap();
        }
        let id = |kind| SocietyEventId { block_hash: [1; 32], event_index: 2, kind };
        let events = [
            SocietyEvent::Vouch { id: id(SocietyEventKind::Vouch), block_number: 42,
                address: "candidate".into(), voucher: "voucher".into(), bid_plancks: 1_500_000_000_000 },
            SocietyEvent::Unvouch { id: id(SocietyEventKind::Unvouch), block_number: 42, address: "candidate".into() },
            SocietyEvent::AutoUnbid { id: id(SocietyEventKind::AutoUnbid), block_number: 42, address: "candidate".into() },
            SocietyEvent::ChallengeResult { id: id(SocietyEventKind::ChallengeResult), block_number: 42,
                defender: "defender".into(), summary: summary.clone(), suspended: false },
            SocietyEvent::CandidateVote { id: id(SocietyEventKind::CandidateVote), block_number: 42,
                voter: "voter".into(), candidate: "candidate".into(), approve: true },
            SocietyEvent::DefenderVote { id: id(SocietyEventKind::DefenderVote), block_number: 42,
                voter: "voter".into(), defender: Some("defender".into()), approve: false },
        ];
        for event in &events {
            notifications.announce_event(&society, "!", event).await.unwrap();
            notifications.announce_event(&society, "!", event).await.unwrap();
        }
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        for title in ["Vouched bid", "Withdrawn vouch", "Automatically removed bid", "Challenge result", "Candidate vote", "Defender vote"] {
            let message = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
            let body = message["body"].as_str().unwrap();
            assert!(body.contains(title));
            assert_eq!(message["m.mentions"]["user_ids"], serde_json::json!([]));
            assert_eq!(message["m.relates_to"]["rel_type"], "m.thread");
            if title.ends_with("vote") {
                assert!(body.contains("9 approve / 4 reject weighted points; 2 distinct voters"));
                assert!(body.contains("Status:"));
            }
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn explicit_media_attribution_requires_eligible_account_and_matching_known_handle() {
        let (matrix, _) = mock_matrix(vec![]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        store.lock().unwrap().set_challenge_thread("!room:test", 7, "$active").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        let media = PoiMedia { sender: "@uploader:test", root: "$active", event_id: "$media" };
        for address in ["candidate", "defender", "outsider"] {
            assert!(!notifications.record_media(&society, media, Some(address)).await.unwrap());
        }
        assert!(notifications.record_media(&society, media, Some(UNLINKED)).await.unwrap());
        assert!(store.lock().unwrap().media_poi_confirmed("!room:test", "$active", 7, UNLINKED).unwrap());
    }

    #[tokio::test]
    async fn approved_candidates_receive_poi_mentions_and_confirmations_stop_them() {
        let (matrix, requests) = mock_matrix(vec![(200, r#"{"event_id":"$reminder"}"#), (200, r#"{"event_id":"$unlinked"}"#), (200, r#"{"event_id":"$receipt"}"#)]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        store.lock().unwrap().set_challenge_thread("!room:test", 7, "$active").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        let snapshot = society.reminder_snapshot().await.unwrap();
        notifications.poll_poi(&society, &snapshot, "!").await.unwrap();
        let reminder = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reminder.1["m.mentions"]["user_ids"], serde_json::json!(["@candidate:test"]));
        assert!(reminder.1["body"].as_str().unwrap().contains("proof of ink"));
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(notifications.record_media(&society, PoiMedia { sender: "@candidate:test", root: "$active", event_id: "$photo" }, None).await.unwrap());
        notifications.poll_poi(&society, &snapshot, "!").await.unwrap();
        let receipt = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(receipt.1["body"].as_str().unwrap().contains("media recorded"));
        notifications.poll_poi(&society, &snapshot, "!").await.unwrap();
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn legacy_mappings_still_receive_mentions_and_reverification_hint() {
        let (matrix, requests) = mock_matrix(vec![
            (200, r#"{"event_id":"$candidate"}"#),
            (200, r#"{"event_id":"$legacy"}"#),
        ]);
        let society = poi_test_society();
        let store = society.notification_store();
        {
            let store = store.lock().unwrap();
            store.set_challenge_thread("!room:test", 7, "$active").unwrap();
            store.set_imported_matrix_handle(UNLINKED, "@legacy:test").unwrap();
        }
        let notifications = Notifications::new(matrix, "!room:test".into(), store);
        let snapshot = society.reminder_snapshot().await.unwrap();
        notifications.poll_poi(&society, &snapshot, "/society ").await.unwrap();
        let verified = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!verified.1["body"].as_str().unwrap().contains("unverified"));
        let legacy = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(legacy.1["m.mentions"]["user_ids"], serde_json::json!(["@legacy:test"]));
        let body = legacy.1["body"].as_str().unwrap();
        assert!(body.lines().any(|line| line.contains("@legacy:test") && line.contains("unverified")
            && line.contains("/society set_address <address>")));
    }

    #[tokio::test]
    async fn legacy_mapping_cannot_authorize_poi_but_signed_mapping_can() {
        let (matrix, _) = mock_matrix(vec![]);
        let society = poi_test_society();
        let store = society.notification_store();
        {
            let store = store.lock().unwrap();
            store.set_challenge_thread("!room:test", 7, "$active").unwrap();
            store.set_imported_matrix_handle(UNLINKED, "@legacy:test").unwrap();
        }
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        let media = PoiMedia { sender: "@legacy:test", root: "$active", event_id: "$photo" };
        assert!(!notifications.record_media(&society, media, None).await.unwrap());
        assert!(!store.lock().unwrap().media_poi_confirmed("!room:test", "$active", 7, UNLINKED).unwrap());
        store.lock().unwrap().set_matrix_handle(UNLINKED, "@verified:test").unwrap();
        assert!(!notifications.record_media(&society, media, None).await.unwrap());
        let verified = PoiMedia { sender: "@verified:test", ..media };
        assert!(notifications.record_media(&society, verified, None).await.unwrap());
        let mut mentions = AccountMentions::default();
        Notifications::account(&society, UNLINKED, &mut mentions).await.unwrap();
        assert_eq!(mentions.user_ids, ["@verified:test"]);
        assert!(mentions.unverified.is_empty());
    }

    #[tokio::test]
    async fn poi_is_current_thread_defender_only_and_receipt_retries() {
        let (matrix, requests) = mock_matrix(vec![(500, "{}"), (200, r#"{"event_id":"$receipt"}"#)]);
        let society = poi_test_society();
        let store = society.notification_store();
        {
            let store = store.lock().unwrap();
            store.set_challenge_thread("!room:test", 7, "$active").unwrap();
            for address in ["candidate", UNLINKED] {
                store.mark_notification_sent("!room:test", &format!("candidate-poi:7:$active:{address}")).unwrap();
            }
        }
        let notifications = Notifications::new(matrix.clone(), "!room:test".into(), store.clone());
        for (sender, root) in [("@defender:test", "$old"), ("@someone:test", "$active")] {
            assert!(!notifications.record_media(&society, PoiMedia { sender, root, event_id: "$media" }, None).await.unwrap());
        }
        let media = PoiMedia { sender: "@defender:test", root: "$active", event_id: "$media" };
        assert!(notifications.record_media(&society, media, None).await.unwrap());
        let snapshot = society.reminder_snapshot().await.unwrap();
        assert!(notifications.poll_poi(&society, &snapshot, "!").await.is_err());
        assert!(store.lock().unwrap().media_poi_confirmed("!room:test", "$active", 7, "defender").unwrap());
        assert!(!store.lock().unwrap().notification_sent("!room:test", "poi-confirmed:7:$active:defender").unwrap());
        let restarted = Notifications::new(matrix, "!room:test".into(), store);
        restarted.poll_poi(&society, &snapshot, "!").await.unwrap();
        restarted.poll_poi(&society, &snapshot, "!").await.unwrap();
        let first = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let retry = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first, retry);
        assert_eq!(retry.1["m.relates_to"]["event_id"], "$active");
        assert!(requests.try_recv().is_err());
    }
}
