use crate::chain::{ChainData, Society, SubxtKusama};
use crate::matrix::{MatrixClient, PoiMedia};
use crate::messages;
use crate::models::{Bid, CandidatePeriodKind, SocietyEvent, SocietyEventKind};
use crate::reminders::{ReminderKind, due_reminders};
use crate::store::OverrideStore;
use anyhow::{Result, anyhow};
use blake2::{Blake2b512, Digest};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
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
        SocietyEventKind::CandidateVote => "candidate-vote",
        SocietyEventKind::DefenderVote => "defender-vote",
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
        Ok(messages::format_address_with_handle(
            address,
            handle.as_deref(),
        ))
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
        let body = match event {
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
        };
        let body = mentions.with_verification_hint(body, prefix);
        self.send(prefix, &key, &body, &mentions.user_ids).await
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
        self.poll_poi(society, &snapshot, prefix, now()?).await?;
        let root = self.active_poi_root(now()?)?;
        let confirmed = match (snapshot.defender.as_deref(), root.as_deref()) {
            (Some(address), Some(root)) => self.store()?
                .media_poi_confirmed(&self.room_id, root, snapshot.cycle, address)?,
            _ => false,
        };
        for reminder in due_reminders(&snapshot, confirmed) {
            let mut mentions = AccountMentions::default();
            let account = Self::account(society, &reminder.address, &mut mentions).await?;
            let body = match reminder.kind {
                ReminderKind::DefenderPoi => messages::defender_poi_reminder_message(&account),
                ReminderKind::CandidateExpiry => {
                    messages::candidate_expiry_reminder_message(&account)
                }
            };
            let body = mentions.with_verification_hint(body, prefix);
            let _guard = self.sending.lock().await;
            // A confirmation can arrive while the account lookup is in flight.
            let root = self.ensure_root_locked(prefix, now()?).await?;
            if matches!(reminder.kind, ReminderKind::DefenderPoi)
                && self.store()?.media_poi_confirmed(&self.room_id, &root, snapshot.cycle, &reminder.address)?
            {
                continue;
            }
            self.send_locked(&root, &reminder.key, &body, &mentions.user_ids)
                .await?;
        }
        Ok(())
    }

    fn active_poi_root(&self, seconds: u64) -> Result<Option<String>> {
        self.store()?.weekly_thread(&self.room_id, monday_start(seconds))
    }

    async fn poi_accounts<C: ChainData>(society: &Society<C>, snapshot: &crate::models::ReminderSnapshot) -> Result<Vec<String>> {
        let mut addresses = society.get_candidate_addresses().await?;
        if let Some(defender) = &snapshot.defender
            && !addresses.contains(defender) {
            addresses.push(defender.clone());
        }
        Ok(addresses)
    }

    async fn poll_poi<C: ChainData>(&self, society: &Society<C>, snapshot: &crate::models::ReminderSnapshot, prefix: &str, seconds: u64) -> Result<()> {
        let Some(root) = self.active_poi_root(seconds)? else { return Ok(()); };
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
        self.record_media(society, media, None, now()?).await?;
        Ok(())
    }

    pub(crate) async fn handle_poi<C: ChainData>(&self, society: &Society<C>, address: &str, media: PoiMedia<'_>) -> Result<String> {
        let Some(account) = crate::ss58::decode_account_id(address) else {
            return Ok("Invalid SS58 address.".to_owned());
        };
        let address = crate::ss58::encode_account_id(&account, 2);
        if self.record_media(society, media, Some(&address), now()?).await? {
            Ok(format!("`{address}`: {POI_RECEIPT}"))
        } else {
            Ok("PoI not recorded: use media in the current round thread for a current defender or candidate. A known account's media must come from its linked Matrix ID.".to_owned())
        }
    }

    async fn record_media<C: ChainData>(&self, society: &Society<C>, media: PoiMedia<'_>, explicit_address: Option<&str>, seconds: u64) -> Result<bool> {
        let snapshot = society.reminder_snapshot().await?;
        let _guard = self.sending.lock().await;
        if self.active_poi_root(seconds)?.as_deref() != Some(media.root) {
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
        let monday = 1_795_996_800;
        store.lock().unwrap().set_weekly_thread("!room:test", monday, "$active").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        for (sender, root) in [("@someone:test", "$active"), ("@defender:test", "$old")] {
            assert!(!notifications.record_media(&society, PoiMedia { sender, root, event_id: "$media" }, None, monday).await.unwrap());
        }
        for (sender, address) in [("@defender:test", "defender"), ("@candidate:test", "candidate")] {
            assert!(notifications.record_media(&society, PoiMedia { sender, root: "$active", event_id: "$media" }, None, monday).await.unwrap());
            let store = store.lock().unwrap();
            assert!(store.media_poi_confirmed("!room:test", "$active", 7, address).unwrap());
            assert!(!store.media_poi_confirmed("!room:test", "$active", 8, address).unwrap());
            assert!(!store.media_poi_confirmed("!room:test", "$next", 7, address).unwrap());
        }
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn explicit_media_attribution_requires_eligible_account_and_matching_known_handle() {
        let (matrix, _) = mock_matrix(vec![]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        let monday = 1_795_996_800;
        store.lock().unwrap().set_weekly_thread("!room:test", monday, "$active").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        let media = PoiMedia { sender: "@uploader:test", root: "$active", event_id: "$media" };
        for address in ["candidate", "defender", "outsider"] {
            assert!(!notifications.record_media(&society, media, Some(address), monday).await.unwrap());
        }
        assert!(notifications.record_media(&society, media, Some(UNLINKED), monday).await.unwrap());
        assert!(store.lock().unwrap().media_poi_confirmed("!room:test", "$active", 7, UNLINKED).unwrap());
    }

    #[tokio::test]
    async fn approved_candidates_receive_poi_mentions_and_confirmations_stop_them() {
        let (matrix, requests) = mock_matrix(vec![(200, r#"{"event_id":"$reminder"}"#), (200, r#"{"event_id":"$unlinked"}"#), (200, r#"{"event_id":"$receipt"}"#)]);
        let society = Society::new(PoiChain, OverrideStore::open(":memory:").unwrap());
        let store = society.notification_store();
        let monday = 1_795_996_800;
        store.lock().unwrap().set_weekly_thread("!room:test", monday, "$active").unwrap();
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        let snapshot = society.reminder_snapshot().await.unwrap();
        notifications.poll_poi(&society, &snapshot, "!", monday).await.unwrap();
        let reminder = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reminder.1["m.mentions"]["user_ids"], serde_json::json!(["@candidate:test"]));
        assert!(reminder.1["body"].as_str().unwrap().contains("proof of ink"));
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(notifications.record_media(&society, PoiMedia { sender: "@candidate:test", root: "$active", event_id: "$photo" }, None, monday).await.unwrap());
        notifications.poll_poi(&society, &snapshot, "!", monday).await.unwrap();
        let receipt = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(receipt.1["body"].as_str().unwrap().contains("media recorded"));
        notifications.poll_poi(&society, &snapshot, "!", monday).await.unwrap();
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
        let monday = 1_795_996_800;
        {
            let store = store.lock().unwrap();
            store.set_weekly_thread("!room:test", monday, "$active").unwrap();
            store.set_imported_matrix_handle(UNLINKED, "@legacy:test").unwrap();
        }
        let notifications = Notifications::new(matrix, "!room:test".into(), store);
        let snapshot = society.reminder_snapshot().await.unwrap();
        notifications.poll_poi(&society, &snapshot, "/society ", monday).await.unwrap();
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
        let monday = 1_795_996_800;
        {
            let store = store.lock().unwrap();
            store.set_weekly_thread("!room:test", monday, "$active").unwrap();
            store.set_imported_matrix_handle(UNLINKED, "@legacy:test").unwrap();
        }
        let notifications = Notifications::new(matrix, "!room:test".into(), store.clone());
        let media = PoiMedia { sender: "@legacy:test", root: "$active", event_id: "$photo" };
        assert!(!notifications.record_media(&society, media, None, monday).await.unwrap());
        assert!(!store.lock().unwrap().media_poi_confirmed("!room:test", "$active", 7, UNLINKED).unwrap());
        store.lock().unwrap().set_matrix_handle(UNLINKED, "@verified:test").unwrap();
        assert!(!notifications.record_media(&society, media, None, monday).await.unwrap());
        let verified = PoiMedia { sender: "@verified:test", ..media };
        assert!(notifications.record_media(&society, verified, None, monday).await.unwrap());
        let mut mentions = AccountMentions::default();
        Notifications::account(&society, UNLINKED, &mut mentions).await.unwrap();
        assert_eq!(mentions.user_ids, ["@verified:test"]);
        assert!(mentions.unverified.is_empty());
    }
}
