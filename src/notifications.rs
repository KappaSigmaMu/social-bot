use crate::chain::{ChainData, Society, SubxtKusama};
use crate::matrix::MatrixClient;
use crate::messages;
use crate::models::{Bid, CandidatePeriodKind, SocietyEvent, SocietyEventKind};
use crate::reminders::{ReminderKind, due_reminders, due_weekly_reminders};
use crate::store::OverrideStore;
use anyhow::{Result, anyhow};
use blake2::{Blake2b512, Digest};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::sleep;
use tracing::error;

const POI_RECEIPT: &str = "PoI self-report recorded for the current defender and challenge cycle. This does not verify PoI or wallet ownership.";

pub struct Notifications {
    matrix: MatrixClient,
    room_id: String,
    store: Arc<Mutex<OverrideStore>>,
    sending: AsyncMutex<()>,
}

// Unix epoch was a Thursday; the first nonnegative Monday was January 5.
fn monday_start(seconds: u64) -> u64 {
    const MONDAY: u64 = 4 * 86_400;
    const WEEK: u64 = 7 * 86_400;
    seconds.saturating_sub(MONDAY) / WEEK * WEEK + MONDAY
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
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
    async fn ensure_root_locked(&self, prefix: &str, seconds: u64) -> Result<String> {
        let week = monday_start(seconds);
        if let Some(root) = self.store()?.weekly_thread(&self.room_id, week)? {
            return Ok(root);
        }
        let root = self
            .matrix
            .send_root_message(
                &self.room_id,
                &messages::weekly_thread_message(week, prefix),
                &transaction_id(&self.room_id, &format!("week:{week}")),
            )
            .await?;
        self.store()?
            .set_weekly_thread(&self.room_id, week, &root)?;
        Ok(root)
    }

    pub async fn ensure_week(&self, prefix: &str) -> Result<()> {
        let _guard = self.sending.lock().await;
        self.ensure_root_locked(prefix, now()?).await?;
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

    async fn send(&self, prefix: &str, key: &str, body: &str, mentions: &[String]) -> Result<()> {
        let _guard = self.sending.lock().await;
        let root = self.ensure_root_locked(prefix, now()?).await?;
        self.send_locked(&root, key, body, mentions).await
    }

    async fn account<C: ChainData>(
        society: &Society<C>,
        address: &str,
        mentions: &mut Vec<String>,
    ) -> Result<String> {
        let handle = society.get_matrix_handle(address).await?;
        if let Some(handle) = &handle
            && !mentions.contains(handle)
        {
            mentions.push(handle.clone());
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
        let mut mentions = Vec::new();
        let mut body = match event {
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
            mentions.clear();
        }
        self.send(prefix, &key, &body, &mentions).await
    }

    pub async fn run_periodic<C: ChainData>(
        &self,
        society: Arc<Society<C>>,
        rpc_chain: SubxtKusama,
        prefix: String,
    ) {
        let mut last_period = None;
        loop {
            if let Err(err) = self.ensure_week(&prefix).await {
                error!(?err, "failed to ensure weekly thread; retrying next poll");
            }
            if let Err(err) = self.poll(society.as_ref(), &prefix, &mut last_period).await {
                error!(?err, "failed to poll notifications; reconnecting RPC");
                rpc_chain.reconnect().await;
            }
            sleep(Duration::from_secs(60)).await;
        }
    }

    async fn poll<C: ChainData>(
        &self,
        society: &Society<C>,
        prefix: &str,
        last_period: &mut Option<CandidatePeriodKind>,
    ) -> Result<()> {
        let snapshot = society.reminder_snapshot().await?;
        let period = society.get_candidate_period().await?;
        if last_period.is_some_and(|previous| previous != period.kind) {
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
            let key = format!("period:{}:{:?}", snapshot.period_cycle, period.kind);
            self.send(prefix, &key, &body, &[]).await?;
        }
        *last_period = Some(period.kind);
        let confirmed = match snapshot.defender.as_deref() {
            Some(address) => self
                .store()?
                .poi_confirmed(&self.room_id, snapshot.cycle, address)?,
            None => false,
        };
        if confirmed && let Some(defender) = snapshot.defender.as_deref() {
            let key = format!("poi-confirmed:{}:{defender}", snapshot.cycle);
            self.send(prefix, &key, POI_RECEIPT, &[]).await?;
        }
        for reminder in due_reminders(&snapshot, confirmed) {
            let mut mentions = Vec::new();
            let account = Self::account(society, &reminder.address, &mut mentions).await?;
            let body = messages::weekly_reminder_message(&reminder.kind, &account);
            let _guard = self.sending.lock().await;
            // A confirmation can arrive while the account lookup is in flight.
            if matches!(reminder.kind, ReminderKind::DefenderPoi)
                && self
                    .store()?
                    .poi_confirmed(&self.room_id, snapshot.cycle, &reminder.address)?
            {
                continue;
            }
            let root = self.ensure_root_locked(prefix, now()?).await?;
            self.send_locked(&root, &reminder.key, &body, &mentions)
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
            let mut mentions = Vec::new();
            let account = Self::account(society, &reminder.address, &mut mentions).await?;
            let body = messages::weekly_reminder_message(&reminder.kind, &account);
            self.send(prefix, &reminder.key, &body, &mentions).await?;
        }
        Ok(())
    }

    pub async fn handle_poi<C: ChainData>(
        &self,
        society: &Society<C>,
        prefix: &str,
        sender: &str,
        body: &str,
        thread_root: Option<&str>,
    ) -> Result<bool> {
        self.handle_poi_at(society, prefix, sender, body, thread_root, now()?)
            .await
    }

    async fn handle_poi_at<C: ChainData>(
        &self,
        society: &Society<C>,
        prefix: &str,
        sender: &str,
        body: &str,
        thread_root: Option<&str>,
        seconds: u64,
    ) -> Result<bool> {
        if body.trim() != format!("{prefix}poi") {
            return Ok(false);
        }
        let Some(thread_root) = thread_root else {
            return Ok(true);
        };
        let _guard = self.sending.lock().await;
        let active = self
            .store()?
            .weekly_thread(&self.room_id, monday_start(seconds))?;
        if active.as_deref() != Some(thread_root) {
            return Ok(true);
        }
        let snapshot = society.reminder_snapshot().await?;
        let Some(defender) = snapshot.defender.as_deref() else {
            return Ok(true);
        };
        let handle = society.get_matrix_handle(defender).await?;
        if !poi_authorized(sender, handle.as_deref()) {
            return Ok(true);
        }
        self.store()?
            .confirm_poi(&self.room_id, snapshot.cycle, defender)?;
        let key = format!("poi-confirmed:{}:{defender}", snapshot.cycle);
        self.send_locked(thread_root, &key, POI_RECEIPT, &[])
            .await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn week_rolls_over_only_on_monday_utc() {
        let monday = 1_795_996_800; // 2026-11-30 00:00 UTC
        assert_eq!(monday_start(monday), monday);
        assert_eq!(monday_start(monday + 604_799), monday);
        assert_eq!(monday_start(monday + 604_800), monday + 604_800);
        assert_eq!(monday_start(monday - 1), monday - 604_800);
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

    fn mock_matrix(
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
                    .unwrap();
                bytes.resize(header_end + length, 0);
                stream.read_exact(&mut bytes[header_end..]).unwrap();
                tx.send((
                    headers.lines().next().unwrap().to_owned(),
                    serde_json::from_slice(&bytes[header_end..]).unwrap(),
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
        let monday = 1_795_996_800;
        {
            let _guard = notifications.sending.lock().await;
            assert!(notifications.ensure_root_locked("!", monday).await.is_err());
            assert_eq!(
                store
                    .lock()
                    .unwrap()
                    .weekly_thread("!room:test", monday)
                    .unwrap(),
                None
            );
            let root = notifications.ensure_root_locked("!", monday).await.unwrap();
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
                reopened.ensure_root_locked("!", monday + 10).await.unwrap(),
                "$week-one"
            );
            reopened
                .send_locked("$week-one", "event:one", "event body", &[])
                .await
                .unwrap();
            assert_eq!(
                reopened
                    .ensure_root_locked("!", monday + 604_800)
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
    async fn simultaneous_senders_create_only_one_weekly_root() {
        let (matrix, requests) = mock_matrix(vec![(200, r#"{"event_id":"$root"}"#)]);
        let notifications = Notifications::new(
            matrix,
            "!room:test".into(),
            Arc::new(Mutex::new(OverrideStore::open(":memory:").unwrap())),
        );
        let ensure = || async {
            let _guard = notifications.sending.lock().await;
            notifications
                .ensure_root_locked("!", 1_795_996_800)
                .await
                .unwrap()
        };
        let (first, second) = tokio::join!(ensure(), ensure());
        assert_eq!(first, "$root");
        assert_eq!(second, first);
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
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
            anyhow::bail!("unused")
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
            assert_eq!(address, "defender");
            Ok(Some("@defender:test".into()))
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
    async fn poi_is_current_thread_defender_only_and_receipt_retries() {
        let (matrix, requests) =
            mock_matrix(vec![(500, "{}"), (200, r#"{"event_id":"$receipt"}"#)]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        let monday = 1_795_996_800;
        store
            .lock()
            .unwrap()
            .set_weekly_thread("!room:test", monday, "$active")
            .unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        for (sender, root) in [
            ("@defender:test", None),
            ("@defender:test", Some("$old")),
            ("@someone:test", Some("$active")),
        ] {
            assert!(
                notifications
                    .handle_poi_at(&society, "!", sender, "!poi", root, monday)
                    .await
                    .unwrap()
            );
            assert!(
                !store
                    .lock()
                    .unwrap()
                    .poi_confirmed("!room:test", 7, "defender")
                    .unwrap()
            );
        }
        assert!(
            !notifications
                .handle_poi_at(
                    &society,
                    "!",
                    "@defender:test",
                    "!other",
                    Some("$active"),
                    monday
                )
                .await
                .unwrap()
        );
        assert!(
            notifications
                .handle_poi_at(
                    &society,
                    "!",
                    "@defender:test",
                    "!poi",
                    Some("$active"),
                    monday
                )
                .await
                .is_err()
        );
        assert!(
            store
                .lock()
                .unwrap()
                .poi_confirmed("!room:test", 7, "defender")
                .unwrap()
        );
        assert!(
            !store
                .lock()
                .unwrap()
                .notification_sent("!room:test", "poi-confirmed:7:defender")
                .unwrap()
        );
        assert!(
            notifications
                .handle_poi_at(
                    &society,
                    "!",
                    "@defender:test",
                    "!poi",
                    Some("$active"),
                    monday
                )
                .await
                .unwrap()
        );
        assert!(
            notifications
                .handle_poi_at(
                    &society,
                    "!",
                    "@defender:test",
                    "!poi",
                    Some("$active"),
                    monday
                )
                .await
                .unwrap()
        );
        let first = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let retry = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(first, retry);
        assert_eq!(retry.1["m.relates_to"]["event_id"], "$active");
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
        restarted.send_weekly_reminders(&society, "!", &snapshot).await.unwrap();
        let rollover = requests.recv_timeout(Duration::from_secs(5)).unwrap().1;
        assert!(rollover["body"].as_str().unwrap().contains("Claim open"));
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
}
