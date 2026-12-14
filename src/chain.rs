use crate::messages::format_address_with_handle;
use crate::models::{
    Bid, CandidacyOutcome, Candidate, Defender, MemberInfo, MemberState, RoundCandidate,
    RoundDefender, RoundSnapshot, SocietyEvent, SocietyEventId, SocietyEventKind, Tally,
};
use crate::ss58::{decode_account_id, encode_account_id, is_valid_matrix_handle};
use crate::store::{LinkOutcome, OverrideStore};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use serde_json::Value as JsonValue;
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use subxt::backend::LegacyBackend;
use subxt::dynamic::{Value, storage};
use subxt::error::{Error as SubxtError, StorageError};
use subxt::{OnlineClient, PolkadotConfig};
use subxt_rpcs::RpcClient;
use tokio::sync::RwLock;
use tokio::time::sleep;
use tracing::{error, info, warn};

const KUSAMA_SS58_PREFIX: u16 = 2;
const RPC_RETRY_DELAY: Duration = Duration::from_secs(5);
const CANDIDATE_POLL_INTERVAL: Duration = Duration::from_secs(60);

#[async_trait]
pub trait ChainData: Send + Sync {
    async fn member_addresses(&self) -> Result<Vec<String>>;
    async fn suspended_member_addresses(&self) -> Result<Vec<String>>;
    async fn bids_raw(&self) -> Result<Vec<Bid>>;
    async fn candidates_raw(&self) -> Result<Vec<Candidate>>;
    async fn strikes(&self, address: &str) -> Result<u64>;
    async fn defending_raw(&self) -> Result<Defender>;
    async fn head_address(&self) -> Result<Option<String>>;
    async fn candidate_skeptic(&self) -> Result<Option<String>>;
    async fn founder(&self) -> Result<Option<String>>;
    async fn block_number(&self) -> Result<u64>;
    async fn relay_block_number(&self) -> Result<u64>;
    async fn next_intake_at(&self) -> Result<Option<u64>>;
    async fn identity_matrix_handle(&self, address: &str) -> Result<Option<String>>;
    async fn round_count(&self) -> Result<u64>;
    async fn round_snapshot(&self) -> Result<RoundSnapshot>;
    /// The tally right after a vote event, read at the event's block.
    async fn vote_tally(&self, event: &SocietyEvent) -> Result<Tally>;
}

pub struct Society<C> {
    chain: C,
    store: Arc<Mutex<OverrideStore>>,
}

impl<C> Society<C>
where
    C: ChainData,
{
    pub fn new(chain: C, store: OverrideStore) -> Self {
        Self {
            chain,
            store: Arc::new(Mutex::new(store)),
        }
    }
    pub fn notification_store(&self) -> Arc<Mutex<OverrideStore>> {
        Arc::clone(&self.store)
    }

    pub async fn round_snapshot(&self) -> Result<RoundSnapshot> {
        self.chain.round_snapshot().await
    }

    pub async fn round_count(&self) -> Result<u64> {
        self.chain.round_count().await
    }

    pub async fn vote_tally(&self, event: &SocietyEvent) -> Result<Tally> {
        self.chain.vote_tally(event).await
    }

    pub fn link_address(&self, address: &str, matrix_handle: &str) -> Result<LinkOutcome> {
        self.store
            .lock()
            .map_err(|_| anyhow!("override store lock poisoned"))?
            .link_address(address, matrix_handle)
    }

    pub fn unset_matrix_handle(&self, matrix_handle: &str) -> Result<bool> {
        self.store
            .lock()
            .map_err(|_| anyhow!("override store lock poisoned"))?
            .unset_by_matrix_handle(matrix_handle)
    }

    pub async fn get_matrix_handle(&self, address: &str) -> Result<Option<String>> {
        if let Some(handle) = self
            .store
            .lock()
            .map_err(|_| anyhow!("override store lock poisoned"))?
            .matrix_handle_for_address(address)?
        {
            return Ok(Some(handle));
        }
        self.chain.identity_matrix_handle(address).await
    }

    pub fn get_address_for_matrix_handle(&self, matrix_handle: &str) -> Result<Option<String>> {
        self.store
            .lock()
            .map_err(|_| anyhow!("override store lock poisoned"))?
            .address_for_matrix_handle(matrix_handle)
    }

    pub async fn format_account_display(&self, address: &str) -> Result<String> {
        Ok(format_address_with_handle(
            address,
            self.get_matrix_handle(address).await?.as_deref(),
        ))
    }

    pub async fn get_candidates(&self) -> Result<Vec<Candidate>> {
        let mut candidates = self.chain.candidates_raw().await?;
        for candidate in &mut candidates {
            candidate.address_or_handle = self
                .format_account_display(&candidate.address_or_handle)
                .await?;
        }
        Ok(candidates)
    }

    pub async fn get_candidate_addresses(&self) -> Result<Vec<String>> {
        Ok(self
            .chain
            .candidates_raw()
            .await?
            .into_iter()
            .map(|candidate| candidate.address_or_handle)
            .collect())
    }

    pub async fn get_bids(&self) -> Result<Vec<Bid>> {
        let mut bids = self.chain.bids_raw().await?;
        for bid in &mut bids {
            bid.address_or_handle = self.format_account_display(&bid.address_or_handle).await?;
        }
        Ok(bids)
    }

    pub async fn get_defending(&self) -> Result<Defender> {
        let mut defender = self.chain.defending_raw().await?;
        if let Some(address) = defender.address_or_handle.clone() {
            defender.address_or_handle = Some(self.format_account_display(&address).await?);
        }
        if let Some(address) = defender.skeptic.clone() {
            defender.skeptic = Some(self.format_account_display(&address).await?);
        }
        Ok(defender)
    }

    pub async fn get_candidate_skeptic(&self) -> Result<Option<String>> {
        let Some(skeptic) = self.chain.candidate_skeptic().await? else {
            return Ok(None);
        };
        Ok(Some(self.format_account_display(&skeptic).await?))
    }

    pub async fn get_member_state(&self, address: &str) -> Result<MemberState> {
        if self.is_member(address).await? {
            Ok(MemberState::Member)
        } else if self.is_suspended_member(address).await? {
            Ok(MemberState::SuspendedMember)
        } else if self.is_candidate(address).await? {
            Ok(MemberState::Candidate)
        } else {
            Ok(MemberState::NonMember)
        }
    }

    pub async fn get_member_info(&self, address: &str) -> Result<MemberInfo> {
        Ok(MemberInfo {
            address: address.to_owned(),
            state: self.get_member_state(address).await?,
            element_handle: self.get_matrix_handle(address).await?,
            strikes: self.chain.strikes(address).await?,
            is_founder: self.is_founder(address).await?,
            is_defender: self.is_defender(address).await?,
        })
    }

    pub async fn get_block_number(&self) -> Result<u64> {
        self.chain.block_number().await
    }

    pub async fn get_founder(&self) -> Result<Option<String>> {
        self.chain.founder().await
    }

    pub async fn get_intake_countdown(&self) -> Result<(u64, u64)> {
        let relay_block = self.chain.relay_block_number().await?;
        let next_intake_at = self
            .chain
            .next_intake_at()
            .await?
            .ok_or_else(|| anyhow!("NextIntakeAt is unavailable on chain"))?;
        Ok((relay_block, next_intake_at))
    }

    pub async fn get_head_address(&self) -> Result<Option<String>> {
        self.chain.head_address().await
    }

    pub async fn get_head_display(&self) -> Result<Option<String>> {
        match self.chain.head_address().await? {
            Some(address) => Ok(Some(self.format_account_display(&address).await?)),
            None => Ok(None),
        }
    }

    async fn is_member(&self, address: &str) -> Result<bool> {
        Ok(self
            .chain
            .member_addresses()
            .await?
            .iter()
            .any(|a| a == address))
    }

    async fn is_suspended_member(&self, address: &str) -> Result<bool> {
        Ok(self
            .chain
            .suspended_member_addresses()
            .await?
            .iter()
            .any(|a| a == address))
    }

    async fn is_candidate(&self, address: &str) -> Result<bool> {
        Ok(self
            .chain
            .candidates_raw()
            .await?
            .iter()
            .any(|c| c.address_or_handle == address))
    }

    async fn is_founder(&self, address: &str) -> Result<bool> {
        Ok(self.chain.founder().await?.as_deref() == Some(address))
    }

    async fn is_defender(&self, address: &str) -> Result<bool> {
        Ok(self
            .chain
            .defending_raw()
            .await?
            .address_or_handle
            .as_deref()
            == Some(address))
    }
}

#[derive(Clone)]
pub struct SubxtKusama {
    rpc_url: String,
    api: Arc<RwLock<OnlineClient<PolkadotConfig>>>,
    people_rpc_url: String,
    people_api: Arc<RwLock<Option<OnlineClient<PolkadotConfig>>>>,
}

impl SubxtKusama {
    pub fn rpc_url(&self) -> &str {
        &self.rpc_url
    }

    async fn connect_client(url: &str) -> Result<OnlineClient<PolkadotConfig>> {
        let rpc_client = if url.starts_with("ws://") || url.starts_with("http://") {
            RpcClient::from_insecure_url(url).await
        } else {
            RpcClient::from_url(url).await
        }
        .with_context(|| format!("connecting to Kusama RPC {url}"))?;

        let backend = LegacyBackend::<PolkadotConfig>::builder().build(rpc_client);
        let client = OnlineClient::<PolkadotConfig>::from_backend(Arc::new(backend))
            .await
            .with_context(|| format!("initializing legacy RPC client for {url}"))?;
        // Loads the runtime metadata once. Otherwise the first concurrent reads
        // each download it, which takes tens of seconds on a slow link.
        client
            .at_current_block()
            .await
            .with_context(|| format!("loading runtime metadata from {url}"))?;
        Ok(client)
    }

    pub async fn connect(url: &str, people_url: &str) -> Result<Self> {
        let (api, people) = tokio::join!(Self::connect_client(url), Self::connect_client(people_url));
        let people = people
            .inspect_err(|err| {
                warn!(?err, people_url, "People RPC connection failed; retrying on the next identity lookup")
            })
            .ok();
        Ok(Self {
            rpc_url: url.to_owned(),
            api: Arc::new(RwLock::new(api?)),
            people_rpc_url: people_url.to_owned(),
            people_api: Arc::new(RwLock::new(people)),
        })
    }

    /// A handle to the People client, connecting it first if needed.
    /// Lookups clone it rather than hold the lock, so they run concurrently.
    async fn people_client(&self) -> Result<OnlineClient<PolkadotConfig>> {
        if let Some(client) = self.people_api.read().await.as_ref() {
            return Ok(client.clone());
        }
        let mut slot = self.people_api.write().await;
        if let Some(client) = slot.as_ref() {
            return Ok(client.clone());
        }
        let client = Self::connect_client(&self.people_rpc_url).await?;
        *slot = Some(client.clone());
        Ok(client)
    }

    pub async fn connect_with_retry(url: &str, people_url: &str) -> Self {
        loop {
            match Self::connect(url, people_url).await {
                Ok(client) => {
                    info!(rpc_url = url, "connected to blockchain RPC");
                    return client;
                }
                Err(err) => {
                    error!(?err, rpc_url = url, "RPC connection failed; retrying");
                    sleep(RPC_RETRY_DELAY).await;
                }
            }
        }
    }

    pub async fn reconnect(&self) {
        loop {
            match Self::connect_client(&self.rpc_url).await {
                Ok(api) => {
                    *self.api.write().await = api;
                    info!(rpc_url = %self.rpc_url, "reconnected to blockchain RPC");
                    return;
                }
                Err(err) => {
                    error!(?err, rpc_url = %self.rpc_url, "RPC reconnection failed; retrying");
                    sleep(RPC_RETRY_DELAY).await;
                }
            }
        }
    }

    async fn client(&self) -> tokio::sync::RwLockReadGuard<'_, OnlineClient<PolkadotConfig>> {
        self.api.read().await
    }

    async fn fetch(&self, pallet: &str, entry: &str) -> Result<Option<Value>> {
        let address = storage::<Vec<Value>, Value>(pallet, entry);
        Ok(self
            .client()
            .await
            .at_current_block()
            .await?
            .storage()
            .try_fetch(address, Vec::<Value>::new())
            .await?
            .map(|value| value.decode())
            .transpose()?)
    }

    async fn fetch_keyed(&self, pallet: &str, entry: &str, address: &str) -> Result<Option<Value>> {
        let account = decode_account_id(address).ok_or_else(|| anyhow!("invalid SS58 address"))?;
        let storage_address = storage::<Vec<Value>, Value>(pallet, entry);
        Ok(self
            .client()
            .await
            .at_current_block()
            .await?
            .storage()
            .try_fetch(storage_address, vec![Value::from_bytes(account)])
            .await?
            .map(|value| value.decode())
            .transpose()?)
    }

    async fn map_addresses(&self, pallet: &str, entry: &str) -> Result<Vec<String>> {
        let address = storage::<Vec<Value>, Value>(pallet, entry);
        let at_block = self.client().await.at_current_block().await?;
        let storage = at_block.storage();
        let mut iter = storage.iter(address, Vec::<Value>::new()).await?;
        let mut addresses = Vec::new();
        while let Some(item) = iter.next().await {
            let pair = item?;
            if pair.key_bytes().len() >= 32 {
                let mut account = [0u8; 32];
                account.copy_from_slice(&pair.key_bytes()[pair.key_bytes().len() - 32..]);
                addresses.push(encode_account_id(&account, KUSAMA_SS58_PREFIX));
            }
        }
        Ok(addresses)
    }

    async fn candidate_snapshot(&self) -> Result<CandidateSnapshot> {
        // Both maps must describe the same finalized block.
        let at = self.client().await.at_current_block().await?;
        Ok(CandidateSnapshot {
            block_number: at.block_number(),
            block_hash: at.block_hash().0,
            candidates: account_keys_at(&at, "Candidates").await?,
            members: account_keys_at(&at, "Members").await?,
        })
    }

    pub async fn watch_candidate_changes<F, Fut>(&self, mut on_event: F) -> !
    where
        F: FnMut(SocietyEvent) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut previous = None;
        let mut interval = tokio::time::interval(CANDIDATE_POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let snapshot = match self.candidate_snapshot().await {
                Ok(snapshot) => snapshot,
                Err(err) => {
                    error!(?err, "candidate snapshot failed; retaining baseline and reconnecting");
                    self.reconnect().await;
                    continue;
                }
            };
            let ended = ended_candidacies(previous.as_ref(), &snapshot);
            let events = match previous.as_ref().filter(|_| !ended.is_empty()) {
                None => Vec::new(),
                Some(previous) => match self
                    .society_calls(previous.block_number + 1, snapshot.block_number)
                    .await
                {
                    Ok(calls) => label_candidacies(&ended, &calls, &snapshot),
                    Err(err) => {
                        error!(?err, "reading Society calls failed; retaining baseline and reconnecting");
                        self.reconnect().await;
                        continue;
                    }
                },
            };
            for event in events {
                loop {
                    match on_event(event.clone()).await {
                        Ok(()) => break,
                        Err(err) => {
                            error!(?err, "candidate notification failed; retrying retained change");
                            sleep(RPC_RETRY_DELAY).await;
                        }
                    }
                }
            }
            previous = Some(snapshot);
        }
    }

    /// Society calls in blocks `from..=to`, including calls wrapped in proxies or batches.
    async fn society_calls(&self, from: u64, to: u64) -> Result<Vec<SocietyCall>> {
        let mut calls = Vec::new();
        for block_number in from..=to {
            let at = self.client().await.at_block(block_number).await?;
            let extrinsics = at.extrinsics().fetch().await?;
            for extrinsic in extrinsics.iter() {
                let extrinsic = extrinsic?;
                let call = value_to_json(extrinsic.decode_call_data_as::<Value>()?)?;
                collect_society_calls(&call, block_number, &mut calls);
            }
        }
        Ok(calls)
    }

    pub async fn watch_society_events<F, Fut>(&self, mut on_event: F) -> !
    where
        F: FnMut(SocietyEvent) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        loop {
            match self.watch_society_events_once(&mut on_event).await {
                Ok(()) => warn!(
                    rpc_url = %self.rpc_url,
                    "RPC block stream ended; reconnecting"
                ),
                Err(err) => error!(
                    ?err,
                    rpc_url = %self.rpc_url,
                    "RPC block stream failed; reconnecting"
                ),
            }
            self.reconnect().await;
        }
    }

    async fn watch_society_events_once<F, Fut>(&self, on_event: &mut F) -> Result<()>
    where
        F: FnMut(SocietyEvent) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let mut blocks = self.client().await.stream_blocks().await?;
        let mut previous_counts = None;
        while let Some(block) = blocks.next().await {
            let block = block?;
            let block_number = block.number();
            let block_hash = block.hash().0;
            let at_block = block.at().await?;
            let counts = (
                storage_u64(&at_block, "RoundCount").await?,
                storage_u64(&at_block, "ChallengeRoundCount").await?,
            );
            let (prior_round, prior_challenge) = match previous_counts {
                Some(counts) => counts,
                None if block_number > 0 => {
                    let parent = self.client().await.at_block(block_number - 1).await?;
                    (
                        storage_u64(&parent, "RoundCount").await?,
                        storage_u64(&parent, "ChallengeRoundCount").await?,
                    )
                }
                None => counts,
            };
            // Intake and challenge rotate in the same block. The closed challenge's
            // result goes to the closing round's thread, then the new thread opens
            // before any of this block's other Society updates.
            let mut rotation = Vec::new();
            if counts.1 > prior_challenge {
                let parent = self.client().await.at_block(block_number - 1).await?;
                rotation.extend(challenge_result_at(&parent, &at_block).await?);
            }
            if counts.0 > prior_round {
                rotation.push(SocietyEvent::RoundStarted {
                    id: SocietyEventId {
                        block_hash,
                        event_index: u32::MAX,
                        kind: SocietyEventKind::RoundStarted,
                    },
                    round: counts.0,
                });
            }
            for event in rotation {
                loop {
                    match on_event(event.clone()).await {
                        Ok(()) => break,
                        Err(err) => {
                            error!(?err, "rotation notification failed; retrying retained event");
                            sleep(RPC_RETRY_DELAY).await;
                        }
                    }
                }
            }
            previous_counts = Some(counts);
            let events = at_block.events().fetch().await?;
            for event in events.iter() {
                let event = event?;
                if event.pallet_name() != "Society" {
                    continue;
                }
                let event_name = event.event_name();
                let event_index = event.index();
                let values = event.decode_fields_unchecked_as::<Value>()?;
                let json = value_to_json(values)?;
                let Some(mut society_event) =
                    parse_society_event(block_number, block_hash, event_index, event_name, &json)
                else {
                    if matches!(event_name, "Bid" | "Unbid" | "Vouch" | "Unvouch" | "AutoUnbid" | "Vote" | "DefenderVote") {
                        return Err(anyhow!(
                            "malformed Society::{event_name} at {block_number}/{event_index}"
                        ));
                    }
                    continue;
                };
                if let SocietyEvent::DefenderVote { defender, .. } = &mut society_event {
                    match fetch_at(&at_block, "Society", "Defending").await {
                        Ok(Some(value)) => match decode_defender(&value_to_json(value)?) {
                            Ok(address) => *defender = Some(address),
                            Err(err) => {
                                warn!(?err, block_number, "cannot decode event-block defender")
                            }
                        },
                        Ok(None) => {}
                        Err(err) => {
                            warn!(?err, block_number, "cannot resolve event-block defender")
                        }
                    }
                }
                info!(?society_event, "observed society event");
                loop {
                    match on_event(society_event.clone()).await {
                        Ok(()) => break,
                        Err(err) => {
                            error!(?err, "society notification failed; retrying retained event");
                            sleep(RPC_RETRY_DELAY).await;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl ChainData for SubxtKusama {
    async fn round_count(&self) -> Result<u64> {
        let at = self.client().await.at_current_block().await?;
        storage_u64(&at, "RoundCount").await
    }

    async fn round_snapshot(&self) -> Result<RoundSnapshot> {
        let at = self.client().await.at_current_block().await?;
        let account = |entry: &'static str| {
            let at = &at;
            async move {
                fetch_at(at, "Society", entry)
                    .await?
                    .map(value_to_json)
                    .transpose()?
                    .map(|value| {
                        decode_account(&value)
                            .map(|account| encode_account_id(&account, KUSAMA_SS58_PREFIX))
                            .ok_or_else(|| anyhow!("invalid Society::{entry}"))
                    })
                    .transpose()
            }
        };
        let candidate_entries = async {
            let storage_client = at.storage();
            let mut iter = storage_client
                .iter(storage::<Vec<Value>, Value>("Society", "Candidates"), Vec::<Value>::new())
                .await?;
            let mut entries = Vec::new();
            while let Some(item) = iter.next().await {
                let pair = item?;
                let account = account_from_key(pair.key_bytes())
                    .ok_or_else(|| anyhow!("malformed Society::Candidates account key"))?;
                entries.push((account, value_to_json(pair.value().decode()?)?));
            }
            Ok::<_, anyhow::Error>(entries)
        };
        let defender = async {
            // DefenderVotes is keyed by ChallengeRoundCount, not RoundCount.
            let (defending, challenge_round) = tokio::try_join!(
                fetch_at(&at, "Society", "Defending"),
                storage_u64(&at, "ChallengeRoundCount"),
            )?;
            let Some(value) = defending else {
                return Ok::<_, anyhow::Error>(None);
            };
            let json = value_to_json(value)?;
            let fields = defender_fields(&json)?;
            let account = decode_account(&fields[0]).ok_or_else(|| anyhow!("invalid defender"))?;
            let skeptic = decode_account(&fields[1]).ok_or_else(|| anyhow!("invalid defender skeptic"))?;
            Ok(Some(RoundDefender {
                address: encode_account_id(&account, KUSAMA_SS58_PREFIX),
                skeptic: encode_account_id(&skeptic, KUSAMA_SS58_PREFIX),
                skeptic_voted: fetch_keyed_at(
                    &at,
                    "DefenderVotes",
                    vec![Value::u128(challenge_round.into()), Value::from_bytes(skeptic)],
                )
                .await?
                .is_some(),
                tally: decode_tally(&fields[2])?,
            }))
        };
        // Each read is an RPC round trip on the same block; run them together.
        let (timing, round, head, candidate_skeptic, candidate_entries, defender) = tokio::try_join!(
            society_timing(&at),
            storage_u64(&at, "RoundCount"),
            account("Head"),
            account("Skeptic"),
            candidate_entries,
            defender,
        )?;
        let candidates = candidate_entries
            .into_iter()
            .map(|(account, json)| {
                Ok(RoundCandidate {
                    address: encode_account_id(&account, KUSAMA_SS58_PREFIX),
                    round: required_u64(&json, "round")?,
                    bid_plancks: find_u128_by_key(&json, "bid").unwrap_or_default(),
                    tally: decode_tally(
                        json.get("tally").ok_or_else(|| anyhow!("missing candidacy tally"))?,
                    )?,
                    drop_deadline: candidate_drop_deadline(&json, round, &timing)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(RoundSnapshot {
            block_number: timing.now,
            round,
            next_intake: timing.next_intake,
            next_challenge: timing.next_challenge,
            claims_locked: timing.claims_locked(),
            head,
            candidate_skeptic,
            candidates,
            defender,
        })
    }

    async fn vote_tally(&self, event: &SocietyEvent) -> Result<Tally> {
        let at = self.client().await.at_block(subxt::utils::H256(event.id().block_hash)).await?;
        match event {
            SocietyEvent::CandidateVote { candidate, .. } => {
                let account = decode_account_id(candidate).ok_or_else(|| anyhow!("invalid candidate"))?;
                match fetch_keyed_at(&at, "Candidates", vec![Value::from_bytes(account)]).await? {
                    Some(value) => {
                        let json = value_to_json(value)?;
                        decode_tally(json.get("tally").ok_or_else(|| anyhow!("missing candidacy tally"))?)
                    }
                    // The candidacy ended in the vote's block; its stored votes remain.
                    None => votes_at(&at, "Votes", Value::from_bytes(account)).await,
                }
            }
            SocietyEvent::DefenderVote { .. } => match fetch_at(&at, "Society", "Defending").await? {
                Some(value) => decode_tally(&defender_fields(&value_to_json(value)?)?[2]),
                None => {
                    let challenge_round = storage_u64(&at, "ChallengeRoundCount").await?;
                    votes_at(&at, "DefenderVotes", Value::u128(challenge_round.into())).await
                }
            },
            _ => Err(anyhow!("vote tally requested for a non-vote event")),
        }
    }

    async fn bids_raw(&self) -> Result<Vec<Bid>> {
        let Some(value) = self.fetch("Society", "Bids").await? else {
            return Ok(Vec::new());
        };
        let json = value_to_json(value)?;
        let Some(items) = json.as_array() else {
            return Ok(Vec::new());
        };
        let mut bids = Vec::new();
        for item in items {
            let Some(account) = find_account_ids(item).into_iter().next() else {
                continue;
            };
            bids.push(Bid {
                address_or_handle: encode_account_id(&account, KUSAMA_SS58_PREFIX),
                bid_plancks: find_u128_by_key(item, "value").unwrap_or_default(),
            });
        }
        Ok(bids)
    }

    async fn member_addresses(&self) -> Result<Vec<String>> {
        self.map_addresses("Society", "Members").await
    }

    async fn suspended_member_addresses(&self) -> Result<Vec<String>> {
        self.map_addresses("Society", "SuspendedMembers").await
    }

    async fn candidates_raw(&self) -> Result<Vec<Candidate>> {
        let address = storage::<Vec<Value>, Value>("Society", "Candidates");
        let at_block = self.client().await.at_current_block().await?;
        let storage = at_block.storage();
        let mut iter = storage.iter(address, Vec::<Value>::new()).await?;
        let mut candidates = Vec::new();
        while let Some(item) = iter.next().await {
            let pair = item?;
            let Some(account) = account_from_key(pair.key_bytes()) else {
                continue;
            };
            let json = value_to_json(pair.value().decode()?)?;
            candidates.push(Candidate {
                address_or_handle: encode_account_id(&account, KUSAMA_SS58_PREFIX),
                bid_plancks: find_u128_by_key(&json, "bid").unwrap_or_default(),
                tally: Tally {
                    approvals: find_u64_by_key(&json, "approvals").unwrap_or_default(),
                    rejections: find_u64_by_key(&json, "rejections").unwrap_or_default(),
                },
            });
        }
        Ok(candidates)
    }

    async fn strikes(&self, address: &str) -> Result<u64> {
        let Some(value) = self.fetch_keyed("Society", "Members", address).await? else {
            return Ok(0);
        };
        Ok(find_u64_by_key(&value_to_json(value)?, "strikes").unwrap_or_default())
    }

    async fn defending_raw(&self) -> Result<Defender> {
        let Some(value) = self.fetch("Society", "Defending").await? else {
            return Ok(Defender {
                address_or_handle: None,
                skeptic: None,
                tally: Tally {
                    approvals: 0,
                    rejections: 0,
                },
            });
        };
        let json = value_to_json(value)?;
        let accounts = find_account_ids(&json);
        Ok(Defender {
            address_or_handle: accounts
                .first()
                .map(|a| encode_account_id(a, KUSAMA_SS58_PREFIX)),
            skeptic: accounts
                .get(1)
                .map(|a| encode_account_id(a, KUSAMA_SS58_PREFIX)),
            tally: Tally {
                approvals: find_u64_by_key(&json, "approvals").unwrap_or_default(),
                rejections: find_u64_by_key(&json, "rejections").unwrap_or_default(),
            },
        })
    }

    async fn head_address(&self) -> Result<Option<String>> {
        Ok(self
            .fetch("Society", "Head")
            .await?
            .and_then(|value| value_to_json(value).ok())
            .and_then(|json| find_account_ids(&json).into_iter().next())
            .map(|account| encode_account_id(&account, KUSAMA_SS58_PREFIX)))
    }

    async fn candidate_skeptic(&self) -> Result<Option<String>> {
        Ok(self
            .fetch("Society", "Skeptic")
            .await?
            .and_then(|value| value_to_json(value).ok())
            .and_then(|json| find_account_ids(&json).into_iter().next())
            .map(|account| encode_account_id(&account, KUSAMA_SS58_PREFIX)))
    }

    async fn founder(&self) -> Result<Option<String>> {
        Ok(self
            .fetch("Society", "Founder")
            .await?
            .and_then(|value| value_to_json(value).ok())
            .and_then(|json| find_account_ids(&json).into_iter().next())
            .map(|account| encode_account_id(&account, KUSAMA_SS58_PREFIX)))
    }

    async fn block_number(&self) -> Result<u64> {
        Ok(self
            .fetch("System", "Number")
            .await?
            .and_then(|value| value.as_u128())
            .unwrap_or_default() as u64)
    }

    async fn relay_block_number(&self) -> Result<u64> {
        match self
            .fetch("ParachainSystem", "LastRelayChainBlockNumber")
            .await
        {
            Ok(Some(value)) => Ok(value.as_u128().unwrap_or_default() as u64),
            Ok(None) => self.block_number().await,
            Err(error)
                if is_missing_storage_metadata(
                    &error,
                    "ParachainSystem",
                    "LastRelayChainBlockNumber",
                ) =>
            {
                self.block_number().await
            }
            Err(error) => Err(error),
        }
    }

    async fn next_intake_at(&self) -> Result<Option<u64>> {
        Ok(self
            .fetch("Society", "NextIntakeAt")
            .await?
            .and_then(|value| value.as_u128())
            .and_then(|value| u64::try_from(value).ok()))
    }

    async fn identity_matrix_handle(&self, address: &str) -> Result<Option<String>> {
        let account = decode_account_id(address).ok_or_else(|| anyhow!("invalid SS58 address"))?;
        let client = self.people_client().await?;
        let result = async {
            let at = client.at_current_block().await?;
            let at = &at;
            resolve_identity(account, |entry, account| async move {
                at.storage()
                    .try_fetch(
                        storage::<Vec<Value>, Value>("Identity", entry),
                        vec![Value::from_bytes(account)],
                    )
                    .await?
                    .map(|value| value.decode())
                    .transpose()?
                    .map(value_to_json)
                    .transpose()
            })
            .await
        }
        .await;
        if result.is_err() {
            // A disconnected People client must not poison all subsequent lookups.
            *self.people_api.write().await = None;
        }
        result
    }
}

type ChainBlock = subxt::client::OnlineClientAtBlock<PolkadotConfig>;

struct CandidateSnapshot {
    block_number: u64,
    block_hash: [u8; 32],
    candidates: BTreeSet<[u8; 32]>,
    members: BTreeSet<[u8; 32]>,
}

async fn account_keys_at(at: &ChainBlock, entry: &str) -> Result<BTreeSet<[u8; 32]>> {
    let storage_client = at.storage();
    let mut iter = storage_client
        .iter(storage::<Vec<Value>, Value>("Society", entry), Vec::<Value>::new())
        .await?;
    let mut accounts = BTreeSet::new();
    while let Some(item) = iter.next().await {
        let pair = item?;
        accounts.insert(
            account_from_key(pair.key_bytes())
                .ok_or_else(|| anyhow!("malformed Society::{entry} account key"))?,
        );
    }
    Ok(accounts)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EndedCandidacy {
    account: [u8; 32],
    inducted: bool,
}

/// Candidacies present in `previous` but gone from `current`. Startup has no baseline.
fn ended_candidacies(
    previous: Option<&CandidateSnapshot>,
    current: &CandidateSnapshot,
) -> Vec<EndedCandidacy> {
    let Some(previous) = previous else {
        return Vec::new();
    };
    previous
        .candidates
        .difference(&current.candidates)
        .map(|account| EndedCandidacy {
            account: *account,
            inducted: current.members.contains(account),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SocietyCall {
    block_number: u64,
    name: String,
    accounts: Vec<[u8; 32]>,
}

/// Finds `Society` calls in a decoded runtime call, at any nesting depth.
/// A pallet variant decodes as `{"name": "Society", "values": [{"name": call, "values": fields}]}`.
fn collect_society_calls(call: &JsonValue, block_number: u64, out: &mut Vec<SocietyCall>) {
    match call {
        JsonValue::Object(map) => {
            if map.get("name").and_then(JsonValue::as_str) == Some("Society")
                && let Some(inner) = map.get("values").and_then(|values| values.get(0))
                && let Some(name) = inner.get("name").and_then(JsonValue::as_str)
            {
                out.push(SocietyCall {
                    block_number,
                    name: name.to_owned(),
                    accounts: inner.get("values").map(find_account_ids).unwrap_or_default(),
                });
                return;
            }
            map.values().for_each(|value| collect_society_calls(value, block_number, out));
        }
        JsonValue::Array(items) => items
            .iter()
            .for_each(|value| collect_society_calls(value, block_number, out)),
        _ => {}
    }
}

/// Names how each candidacy ended. Calls naming the candidate win; `claim_membership`
/// and `resign_candidacy` take no account argument, so any such call in range counts.
fn label_candidacies(
    ended: &[EndedCandidacy],
    calls: &[SocietyCall],
    current: &CandidateSnapshot,
) -> Vec<SocietyEvent> {
    let naming = |name: &str, account: &[u8; 32]| {
        calls
            .iter()
            .find(|call| call.name == name && call.accounts.contains(account))
    };
    let any = |name: &str| calls.iter().find(|call| call.name == name);
    ended
        .iter()
        .enumerate()
        .map(|(index, candidacy)| {
            let account = &candidacy.account;
            let (outcome, call) = if candidacy.inducted {
                match naming("bestow_membership", account) {
                    Some(call) => (CandidacyOutcome::Bestowed, Some(call)),
                    None => match any("claim_membership") {
                        Some(call) => (CandidacyOutcome::Claimed, Some(call)),
                        None => (CandidacyOutcome::Inducted, None),
                    },
                }
            } else if let Some(call) = naming("kick_candidate", account) {
                (CandidacyOutcome::Kicked, Some(call))
            } else if let Some(call) = naming("drop_candidate", account) {
                (CandidacyOutcome::Dropped, Some(call))
            } else if let Some(call) = any("resign_candidacy") {
                (CandidacyOutcome::Resigned, Some(call))
            } else {
                (CandidacyOutcome::Removed, None)
            };
            SocietyEvent::CandidacyEnded {
                id: SocietyEventId {
                    block_hash: current.block_hash,
                    event_index: index as u32,
                    kind: SocietyEventKind::CandidacyEnded,
                },
                block_number: call.map_or(current.block_number, |call| call.block_number),
                address: encode_account_id(account, KUSAMA_SS58_PREFIX),
                outcome,
            }
        })
        .collect()
}

async fn fetch_at(at: &ChainBlock, pallet: &str, entry: &str) -> Result<Option<Value>> {
    Ok(at
        .storage()
        .try_fetch(
            storage::<Vec<Value>, Value>(pallet, entry),
            Vec::<Value>::new(),
        )
        .await?
        .map(|value| value.decode())
        .transpose()?)
}

async fn fetch_keyed_at(at: &ChainBlock, entry: &str, keys: Vec<Value>) -> Result<Option<Value>> {
    Ok(at.storage()
        .try_fetch(storage::<Vec<Value>, Value>("Society", entry), keys).await?
        .map(|value| value.decode()).transpose()?)
}

fn decode_tally(json: &JsonValue) -> Result<Tally> {
    Ok(Tally {
        approvals: required_u64(json, "approvals")?,
        rejections: required_u64(json, "rejections")?,
    })
}

fn add_stored_vote(tally: &mut Tally, vote: &JsonValue) -> Result<()> {
    let approve = vote.get("approve").and_then(JsonValue::as_bool)
        .ok_or_else(|| anyhow!("invalid Society vote direction"))?;
    // Use the weight recorded when the vote was cast, not the member's current rank.
    let weight = required_u64(vote, "weight")?;
    if approve {
        tally.approvals += weight;
    } else {
        tally.rejections += weight;
    }
    Ok(())
}

async fn votes_at(at: &ChainBlock, entry: &str, first_key: Value) -> Result<Tally> {
    let storage_client = at.storage();
    let mut votes = storage_client.iter(
        storage::<Vec<Value>, Value>("Society", entry), vec![first_key],
    ).await?;
    let mut tally = Tally { approvals: 0, rejections: 0 };
    while let Some(vote) = votes.next().await {
        add_stored_vote(&mut tally, &value_to_json(vote?.value().decode()?)?)?;
    }
    Ok(tally)
}

/// The defender's final tally, read from the state before the rotation block.
async fn challenge_result_at(parent: &ChainBlock, at: &ChainBlock) -> Result<Option<SocietyEvent>> {
    let Some(value) = fetch_at(parent, "Society", "Defending").await? else {
        return Ok(None);
    };
    let json = value_to_json(value)?;
    let tally = decode_tally(&defender_fields(&json)?[2])?;
    Ok(Some(SocietyEvent::ChallengeResult {
        id: SocietyEventId {
            block_hash: at.block_hash().0,
            event_index: u32::MAX,
            kind: SocietyEventKind::ChallengeResult,
        },
        block_number: at.block_number(),
        defender: decode_defender(&json)?,
        tally,
    }))
}

fn value_u64(value: &Value, name: &str) -> Result<u64> {
    value
        .as_u128()
        .and_then(|number| u64::try_from(number).ok())
        .ok_or_else(|| anyhow!("invalid {name}: expected u64"))
}

async fn storage_u64(at: &ChainBlock, entry: &str) -> Result<u64> {
    // fetch (rather than try_fetch) preserves the runtime's ValueQuery default.
    let value = at
        .storage()
        .fetch(
            storage::<Vec<Value>, Value>("Society", entry),
            Vec::<Value>::new(),
        )
        .await?
        .decode()?;
    value_u64(&value, entry)
}

struct SocietyTiming {
    now: u64,
    claim: u64,
    rotation: u64,
    next_intake: u64,
    next_challenge: u64,
}

impl SocietyTiming {
    /// Claims unlock for the current round's candidates once only `ClaimPeriod`
    /// blocks remain before the next intake. Voting stays open throughout.
    fn claims_locked(&self) -> bool {
        self.next_intake - self.now > self.claim
    }
}

fn next_boundary(now: u64, period: u64) -> Result<u64> {
    if period == 0 {
        return Err(anyhow!("Society period must be nonzero"));
    }
    now.checked_add(period - now % period)
        .ok_or_else(|| anyhow!("Society deadline overflow"))
}

async fn scheduled_boundary(at: &ChainBlock, entry: &str, now: u64, period: u64) -> Result<u64> {
    match fetch_at(at, "Society", entry).await {
        Ok(Some(value)) => value_u64(&value, entry),
        Ok(None) => Err(anyhow!("Society::{entry} is uninitialized")),
        // pallet-society 23 uses System block modulo; newer pallets store the schedule.
        Err(err) if is_missing_storage_metadata(&err, "Society", entry) => {
            next_boundary(now, period)
        }
        Err(err) => Err(err),
    }
}

async fn society_timing(at: &ChainBlock) -> Result<SocietyTiming> {
    let constant = |name: &str| -> Result<u64> {
        let value = at
            .constants()
            .entry(subxt::dynamic::constant::<Value>("Society", name))?;
        let number = value_u64(&value, name)?;
        if number == 0 {
            return Err(anyhow!("Society::{name} must be nonzero"));
        }
        Ok(number)
    };
    let voting = constant("VotingPeriod")?;
    let claim = constant("ClaimPeriod")?;
    let challenge = constant("ChallengePeriod")?;
    let rotation = voting
        .checked_add(claim)
        .ok_or_else(|| anyhow!("Society period overflow"))?;
    // Kusama's migrated Society uses RelaychainDataProvider, not Asset Hub block heights.
    let now = match fetch_at(at, "ParachainSystem", "LastRelayChainBlockNumber").await {
        Ok(Some(value)) => value_u64(&value, "LastRelayChainBlockNumber")?,
        Ok(None) => return Err(anyhow!("relay block number is uninitialized")),
        Err(err)
            if is_missing_storage_metadata(
                &err,
                "ParachainSystem",
                "LastRelayChainBlockNumber",
            ) =>
        {
            at.block_number()
        }
        Err(err) => return Err(err),
    };
    let next_intake = scheduled_boundary(at, "NextIntakeAt", now, rotation).await?;
    let next_challenge = scheduled_boundary(at, "NextChallengeAt", now, challenge).await?;
    if next_intake <= now || next_challenge <= now {
        return Err(anyhow!(
            "Society rotation is overdue; cannot predict reminder deadlines"
        ));
    }
    Ok(SocietyTiming {
        now,
        claim,
        rotation,
        next_intake,
        next_challenge,
    })
}

fn required_u64(json: &JsonValue, field: &str) -> Result<u64> {
    json.get(field)
        .and_then(json_to_u128)
        .and_then(|number| u64::try_from(number).ok())
        .ok_or_else(|| anyhow!("missing or invalid Society candidacy {field}"))
}

fn candidate_drop_deadline(
    json: &JsonValue,
    round: u64,
    timing: &SocietyTiming,
) -> Result<Option<u64>> {
    let candidate_round = required_u64(json, "round")?;
    let tally = json
        .get("tally")
        .ok_or_else(|| anyhow!("missing Society candidacy tally"))?;
    let approvals = required_u64(tally, "approvals")?;
    let rejections = required_u64(tally, "rejections")?;
    if candidate_round > round {
        return Err(anyhow!("Society candidacy round exceeds RoundCount"));
    }
    // claim_membership has no expiry. drop_candidate requires clear_rejection
    // and RoundCount > candidacy.round + 1 (pallet-society 23 and current SDK).
    if u128::from(rejections) < (2 * u128::from(approvals)).max(1) {
        return Ok(None);
    }
    let last_protected_round = candidate_round
        .checked_add(1)
        .ok_or_else(|| anyhow!("Society candidate round overflow"))?;
    let Some(rounds_remaining) = last_protected_round.checked_sub(round) else {
        return Ok(None);
    };
    let deadline = rounds_remaining
        .checked_mul(timing.rotation)
        .and_then(|offset| timing.next_intake.checked_add(offset))
        .ok_or_else(|| anyhow!("Society candidacy deadline overflow"))?;
    Ok((deadline > timing.now).then_some(deadline))
}

fn decode_account(json: &JsonValue) -> Option<[u8; 32]> {
    let items = json.as_array()?;
    // AccountId32 is a SCALE newtype and may serialize as a one-field tuple.
    if items.len() == 1 {
        return decode_account(&items[0]);
    }
    let mut account = [0u8; 32];
    if items.len() != account.len() {
        return None;
    }
    for (byte, item) in account.iter_mut().zip(items) {
        *byte = u8::try_from(item.as_u64()?).ok()?;
    }
    Some(account)
}

fn account_field(json: &JsonValue, field: &str) -> Option<[u8; 32]> {
    decode_account(json.get(field)?)
}

fn defender_fields(json: &JsonValue) -> Result<&Vec<JsonValue>> {
    json.as_array()
        .filter(|fields| fields.len() == 3)
        .ok_or_else(|| anyhow!("invalid Society::Defending tuple"))
}

fn decode_defender(json: &JsonValue) -> Result<String> {
    let fields = defender_fields(json)?;
    let account =
        decode_account(&fields[0]).ok_or_else(|| anyhow!("invalid Society::Defending account"))?;
    Ok(encode_account_id(&account, KUSAMA_SS58_PREFIX))
}

fn parse_society_event(
    block_number: u64,
    block_hash: [u8; 32],
    event_index: u32,
    event_name: &str,
    json: &JsonValue,
) -> Option<SocietyEvent> {
    match event_name {
        "Bid" => {
            let account = account_field(json, "candidate_id")?;
            Some(SocietyEvent::Bid {
                id: SocietyEventId {
                    block_hash,
                    event_index,
                    kind: SocietyEventKind::Bid,
                },
                block_number,
                address: encode_account_id(&account, KUSAMA_SS58_PREFIX),
                bid_plancks: json.get("offer").and_then(json_to_u128)?,
            })
        }
        "Unbid" => {
            let account = account_field(json, "candidate")?;
            Some(SocietyEvent::Unbid {
                id: SocietyEventId {
                    block_hash,
                    event_index,
                    kind: SocietyEventKind::Unbid,
                },
                block_number,
                address: encode_account_id(&account, KUSAMA_SS58_PREFIX),
            })
        }
        "Vouch" => Some(SocietyEvent::Vouch {
            id: SocietyEventId { block_hash, event_index, kind: SocietyEventKind::Vouch },
            block_number,
            address: encode_account_id(&account_field(json, "candidate_id")?, KUSAMA_SS58_PREFIX),
            voucher: encode_account_id(&account_field(json, "vouching")?, KUSAMA_SS58_PREFIX),
            bid_plancks: json.get("offer").and_then(json_to_u128)?,
        }),
        "Unvouch" | "AutoUnbid" => {
            let address = encode_account_id(&account_field(json, "candidate")?, KUSAMA_SS58_PREFIX);
            let kind = if event_name == "Unvouch" { SocietyEventKind::Unvouch } else { SocietyEventKind::AutoUnbid };
            let id = SocietyEventId { block_hash, event_index, kind };
            Some(if event_name == "Unvouch" {
                SocietyEvent::Unvouch { id, block_number, address }
            } else {
                SocietyEvent::AutoUnbid { id, block_number, address }
            })
        }
        "Vote" => Some(SocietyEvent::CandidateVote {
            id: SocietyEventId {
                block_hash,
                event_index,
                kind: SocietyEventKind::CandidateVote,
            },
            block_number,
            voter: encode_account_id(&account_field(json, "voter")?, KUSAMA_SS58_PREFIX),
            candidate: encode_account_id(&account_field(json, "candidate")?, KUSAMA_SS58_PREFIX),
            approve: json.get("vote")?.as_bool()?,
        }),
        "DefenderVote" => Some(SocietyEvent::DefenderVote {
            id: SocietyEventId {
                block_hash,
                event_index,
                kind: SocietyEventKind::DefenderVote,
            },
            block_number,
            voter: encode_account_id(&account_field(json, "voter")?, KUSAMA_SS58_PREFIX),
            defender: None,
            approve: json.get("vote")?.as_bool()?,
        }),
        _ => None,
    }
}

fn is_missing_storage_metadata(error: &anyhow::Error, pallet: &str, entry: &str) -> bool {
    if let Some(error) = error.downcast_ref::<StorageError>() {
        return storage_error_is_missing_metadata(error, pallet, entry);
    }

    matches!(
        error.downcast_ref::<SubxtError>(),
        Some(SubxtError::StorageError(error))
            if storage_error_is_missing_metadata(error, pallet, entry)
    )
}

fn storage_error_is_missing_metadata(error: &StorageError, pallet: &str, entry: &str) -> bool {
    match error {
        StorageError::PalletNameNotFound(name) => name == pallet,
        StorageError::StorageEntryNotFound {
            pallet_name,
            entry_name,
        } => pallet_name == pallet && entry_name == entry,
        StorageError::StorageInfoError(error) => {
            let message = error.to_string();
            message == format!("Pallet not found: {pallet}")
                || message == format!("Storage item not found: {entry} in pallet {pallet}")
        }
        _ => false,
    }
}

fn value_to_json(value: Value) -> Result<JsonValue> {
    serde_json::to_value(value).context("serializing dynamic chain value")
}

fn account_from_key(key: &[u8]) -> Option<[u8; 32]> {
    if key.len() < 32 {
        return None;
    }
    let mut account = [0u8; 32];
    account.copy_from_slice(&key[key.len() - 32..]);
    Some(account)
}

fn find_u64_by_key(value: &JsonValue, key: &str) -> Option<u64> {
    find_u128_by_key(value, key).and_then(|v| u64::try_from(v).ok())
}

fn find_u128_by_key(value: &JsonValue, key: &str) -> Option<u128> {
    match value {
        JsonValue::Object(map) => {
            if let Some(found) = map.get(key).and_then(json_to_u128) {
                return Some(found);
            }
            map.values().find_map(|child| find_u128_by_key(child, key))
        }
        JsonValue::Array(items) => items.iter().find_map(|child| find_u128_by_key(child, key)),
        _ => None,
    }
}

fn json_to_u128(value: &JsonValue) -> Option<u128> {
    match value {
        JsonValue::Number(number) => number.as_u64().map(u128::from),
        JsonValue::String(text) => text.parse().ok(),
        _ => None,
    }
}

fn find_account_ids(value: &JsonValue) -> Vec<[u8; 32]> {
    let mut out = Vec::new();
    collect_account_ids(value, &mut out);
    out
}

fn collect_account_ids(value: &JsonValue, out: &mut Vec<[u8; 32]>) {
    match value {
        JsonValue::Array(items) if items.len() == 32 && items.iter().all(JsonValue::is_number) => {
            let mut account = [0u8; 32];
            for (idx, item) in items.iter().enumerate() {
                let Some(byte) = item.as_u64().and_then(|n| u8::try_from(n).ok()) else {
                    return;
                };
                account[idx] = byte;
            }
            out.push(account);
        }
        JsonValue::Array(items) => {
            for item in items {
                collect_account_ids(item, out);
            }
        }
        JsonValue::Object(map) => {
            for value in map.values() {
                collect_account_ids(value, out);
            }
        }
        _ => {}
    }
}

async fn resolve_identity<F, Fut>(account: [u8; 32], mut fetch: F) -> Result<Option<String>>
where
    F: FnMut(&'static str, [u8; 32]) -> Fut,
    Fut: Future<Output = Result<Option<JsonValue>>>,
{
    if let Some(identity) = fetch("IdentityOf", account).await? {
        return Ok(identity_matrix_handle(&identity));
    }
    let Some(super_of) = fetch("SuperOf", account).await? else {
        return Ok(None);
    };
    let parent = super_of
        .as_array()
        .and_then(|fields| fields.first())
        .and_then(decode_account)
        .ok_or_else(|| anyhow!("invalid Identity::SuperOf parent account"))?;
    Ok(fetch("IdentityOf", parent)
        .await?
        .as_ref()
        .and_then(identity_matrix_handle))
}

fn identity_matrix_handle(value: &JsonValue) -> Option<String> {
    fn field<'a>(value: &'a JsonValue, name: &str) -> Option<&'a JsonValue> {
        match value {
            JsonValue::Object(map) => map
                .get(name)
                .or_else(|| map.values().find_map(|value| field(value, name))),
            JsonValue::Array(items) => items.iter().find_map(|value| field(value, name)),
            _ => None,
        }
    }

    ["matrix", "riot"].into_iter().find_map(|name| {
        let handle = identity_raw_string(field(value, name)?)?;
        is_valid_matrix_handle(&handle).then_some(handle)
    })
}

fn identity_raw_string(value: &JsonValue) -> Option<String> {
    // scale-value serializes Data::RawN([u8; N]) as a named variant.
    let name = value.get("name")?.as_str()?;
    let length: usize = name.strip_prefix("Raw")?.parse().ok()?;
    let bytes = value.get("values")?.as_array()?.first()?.as_array()?;
    if length > 32 || bytes.len() != length {
        return None;
    }
    let bytes = bytes
        .iter()
        .map(|byte| u8::try_from(byte.as_u64()?).ok())
        .collect::<Option<Vec<_>>>()?;
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::models::SocietyEventKind;
    use std::collections::{HashMap, HashSet};

    #[derive(Default)]
    pub struct FakeChain {
        pub members: HashSet<String>,
        pub suspended: HashSet<String>,
        pub bids: Vec<Bid>,
        pub candidates: Vec<Candidate>,
        pub defender: Option<String>,
        pub defender_skeptic: Option<String>,
        pub strikes: HashMap<String, u64>,
        pub founder: Option<String>,
        pub head: Option<String>,
        pub candidate_skeptic: Option<String>,
        pub block_number: u64,
        pub relay_block_number: u64,
        pub next_intake_at: Option<u64>,
        pub identities: HashMap<String, String>,
        pub round_count: u64,
        pub round_snapshot: Option<RoundSnapshot>,
        pub vote_tally: Option<Tally>,
    }

    #[async_trait]
    impl ChainData for FakeChain {
        async fn member_addresses(&self) -> Result<Vec<String>> {
            Ok(self.members.iter().cloned().collect())
        }

        async fn suspended_member_addresses(&self) -> Result<Vec<String>> {
            Ok(self.suspended.iter().cloned().collect())
        }

        async fn bids_raw(&self) -> Result<Vec<Bid>> {
            Ok(self.bids.clone())
        }

        async fn candidates_raw(&self) -> Result<Vec<Candidate>> {
            Ok(self.candidates.clone())
        }

        async fn strikes(&self, address: &str) -> Result<u64> {
            Ok(*self.strikes.get(address).unwrap_or(&0))
        }

        async fn defending_raw(&self) -> Result<Defender> {
            Ok(Defender {
                address_or_handle: self.defender.clone(),
                skeptic: self.defender_skeptic.clone(),
                tally: Tally {
                    approvals: 1,
                    rejections: 2,
                },
            })
        }

        async fn head_address(&self) -> Result<Option<String>> {
            Ok(self.head.clone())
        }

        async fn candidate_skeptic(&self) -> Result<Option<String>> {
            Ok(self.candidate_skeptic.clone())
        }

        async fn founder(&self) -> Result<Option<String>> {
            Ok(self.founder.clone())
        }

        async fn block_number(&self) -> Result<u64> {
            Ok(self.block_number)
        }

        async fn relay_block_number(&self) -> Result<u64> {
            Ok(self.relay_block_number)
        }

        async fn next_intake_at(&self) -> Result<Option<u64>> {
            Ok(self.next_intake_at)
        }

        async fn round_count(&self) -> Result<u64> {
            Ok(self.round_count)
        }

        async fn round_snapshot(&self) -> Result<RoundSnapshot> {
            self.round_snapshot.clone().ok_or_else(|| anyhow!("no test round snapshot"))
        }

        async fn vote_tally(&self, _: &SocietyEvent) -> Result<Tally> {
            self.vote_tally.clone().ok_or_else(|| anyhow!("no test vote tally"))
        }

        async fn identity_matrix_handle(&self, address: &str) -> Result<Option<String>> {
            Ok(self.identities.get(address).cloned())
        }
    }

    pub const MEMBER: &str = "FUfBKr2pDxKrxmExGp4hjU6St4BDgffzKcyAqv6pruGnez1";
    pub const CANDIDATE: &str = "G75yJUM2TveDikvysHHW5XhkP35gXqDAsgRLYQTh3gVDir9";
    const SUSPENDED: &str = "J9c2fcmRhhNaJAxA8yLMkxap7PEWuYc1UaaTqxunfKscjG3";
    pub const DEFENDER: &str = "DGE8ATd2NaitqX4jdvZNXFNMmY9Qui6swnfoheCiz7efWGG";

    fn test_store() -> OverrideStore {
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.into_temp_path().keep().unwrap();
        OverrideStore::open(path).unwrap()
    }

    #[tokio::test]
    async fn society_resolves_member_states_and_info() {
        let mut chain = FakeChain::default();
        chain.members.insert(MEMBER.to_owned());
        chain.suspended.insert(SUSPENDED.to_owned());
        chain.candidates.push(Candidate {
            address_or_handle: CANDIDATE.to_owned(),
            bid_plancks: 1,
            tally: Tally {
                approvals: 1,
                rejections: 0,
            },
        });
        chain.founder = Some(MEMBER.to_owned());
        chain.defender = Some(DEFENDER.to_owned());
        chain.strikes.insert(MEMBER.to_owned(), 2);
        chain
            .identities
            .insert(MEMBER.to_owned(), "@member:matrix.org".to_owned());

        let society = Society::new(chain, test_store());

        assert_eq!(
            society.get_member_state(MEMBER).await.unwrap(),
            MemberState::Member
        );
        assert_eq!(
            society.get_member_state(SUSPENDED).await.unwrap(),
            MemberState::SuspendedMember
        );
        assert_eq!(
            society.get_member_state(CANDIDATE).await.unwrap(),
            MemberState::Candidate
        );
        assert_eq!(
            society.get_member_state("unknown").await.unwrap(),
            MemberState::NonMember
        );

        let info = society.get_member_info(MEMBER).await.unwrap();
        assert_eq!(info.element_handle.as_deref(), Some("@member:matrix.org"));
        assert_eq!(info.strikes, 2);
        assert!(info.is_founder);
        assert!(!info.is_defender);
    }

    #[tokio::test]
    async fn society_prefers_db_overrides_for_handles() {
        let mut chain = FakeChain::default();
        chain
            .identities
            .insert(MEMBER.to_owned(), "@onchain:matrix.org".to_owned());
        chain.bids.push(Bid {
            address_or_handle: MEMBER.to_owned(),
            bid_plancks: 123,
        });
        chain.candidate_skeptic = Some(MEMBER.to_owned());
        chain.defender = Some(MEMBER.to_owned());
        chain.defender_skeptic = Some(MEMBER.to_owned());
        let society = Society::new(chain, test_store());

        assert_eq!(
            society.link_address(MEMBER, "@override:matrix.org").unwrap(),
            LinkOutcome::Linked
        );

        assert_eq!(
            society.get_matrix_handle(MEMBER).await.unwrap().as_deref(),
            Some("@override:matrix.org")
        );
        let expected = format!("{MEMBER} (@override:matrix.org)");
        assert_eq!(
            society.get_bids().await.unwrap(),
            vec![Bid {
                address_or_handle: expected.clone(),
                bid_plancks: 123,
            }]
        );
        assert_eq!(
            society.get_candidate_skeptic().await.unwrap().as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            society
                .get_defending()
                .await
                .unwrap()
                .address_or_handle
                .as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            society.get_defending().await.unwrap().skeptic.as_deref(),
            Some(expected.as_str())
        );
    }

    #[test]
    fn json_helpers_find_nested_values() {
        let account = [7u8; 32];
        let json = serde_json::json!({
            "outer": [
                {"bid": "1234567890123"},
                {"tally": {"approvals": 4, "rejections": "2"}},
                {"who": account},
                {"identity": {"info": {"riot": raw_identity("@riot:matrix.org")}}}
            ]
        });

        assert_eq!(find_u128_by_key(&json, "bid"), Some(1_234_567_890_123));
        assert_eq!(find_u64_by_key(&json, "approvals"), Some(4));
        assert_eq!(find_u64_by_key(&json, "rejections"), Some(2));
        assert_eq!(find_account_ids(&json), vec![account]);
        assert_eq!(identity_matrix_handle(&json).as_deref(), Some("@riot:matrix.org"));
        assert_eq!(find_u128_by_key(&json, "missing"), None);
    }

    #[test]
    fn account_from_key_uses_last_32_bytes() {
        let mut key = vec![1, 2, 3];
        key.extend([9u8; 32]);
        assert_eq!(account_from_key(&key), Some([9u8; 32]));
        assert_eq!(account_from_key(&[1, 2, 3]), None);
    }

    #[test]
    fn parses_society_bid_and_unbid_events() {
        let account = [7u8; 32];
        let block_hash = [9u8; 32];
        let json = serde_json::json!({"candidate_id": account, "offer": "5000000000000"});

        let bid = parse_society_event(42, block_hash, 3, "Bid", &json).unwrap();
        assert!(matches!(
            bid,
            SocietyEvent::Bid {
                block_number: 42,
                bid_plancks: 5_000_000_000_000,
                ..
            }
        ));
        assert_eq!(bid.id().event_index, 3);
        assert_eq!(bid.id().kind, SocietyEventKind::Bid);

        let unbid = parse_society_event(
            42,
            block_hash,
            4,
            "Unbid",
            &serde_json::json!({"candidate": account}),
        )
        .unwrap();
        assert!(matches!(
            unbid,
            SocietyEvent::Unbid {
                block_number: 42,
                ..
            }
        ));
        assert_eq!(unbid.id().event_index, 4);
        assert_eq!(unbid.id().kind, SocietyEventKind::Unbid);
        assert!(parse_society_event(42, block_hash, 5, "Voted", &json).is_none());
    }

    #[test]
    fn classifies_missing_optional_storage_metadata() {
        assert!(storage_error_is_missing_metadata(
            &StorageError::PalletNameNotFound("Identity".to_owned()),
            "Identity",
            "IdentityOf"
        ));
        assert!(storage_error_is_missing_metadata(
            &StorageError::StorageEntryNotFound {
                pallet_name: "Identity".to_owned(),
                entry_name: "IdentityOf".to_owned(),
            },
            "Identity",
            "IdentityOf"
        ));
        assert!(!storage_error_is_missing_metadata(
            &StorageError::PalletNameNotFound("System".to_owned()),
            "Identity",
            "IdentityOf"
        ));
    }

    fn raw_identity(text: &str) -> JsonValue {
        value_to_json(Value::unnamed_variant(
            format!("Raw{}", text.len()),
            [Value::from_bytes(text.as_bytes())],
        ))
        .unwrap()
    }

    #[test]
    fn identity_prefers_matrix_and_falls_back_to_riot() {
        let mut info = serde_json::json!({
            "matrix": raw_identity("@matrix:example.org"),
            "riot": raw_identity("@riot:example.org"),
        });
        assert_eq!(identity_matrix_handle(&info).as_deref(), Some("@matrix:example.org"));
        for unavailable in [
            serde_json::json!({"name": "None", "values": []}),
            serde_json::json!({"name": "BlakeTwo256", "values": [vec![0; 32]]}),
            raw_identity(""),
            raw_identity("not a Matrix ID"),
            serde_json::json!({"name": "Raw1", "values": [[255]]}),
        ] {
            info["matrix"] = unavailable;
            assert_eq!(identity_matrix_handle(&info).as_deref(), Some("@riot:example.org"));
        }
        info.as_object_mut().unwrap().remove("matrix");
        assert_eq!(identity_matrix_handle(&info).as_deref(), Some("@riot:example.org"));
        info.as_object_mut().unwrap().remove("riot");
        assert_eq!(identity_matrix_handle(&info), None);
    }

    fn snapshot(candidates: &[u8], members: &[u8]) -> CandidateSnapshot {
        CandidateSnapshot {
            block_number: 42,
            block_hash: [9; 32],
            candidates: candidates.iter().map(|&id| [id; 32]).collect(),
            members: members.iter().map(|&id| [id; 32]).collect(),
        }
    }

    #[test]
    fn candidate_diff_separates_inductions_from_removals() {
        let previous = snapshot(&[1, 2, 3, 4], &[9]);
        let current = snapshot(&[3, 5], &[1, 4, 9]);
        let ended = |account: u8, inducted| EndedCandidacy { account: [account; 32], inducted };
        assert_eq!(
            ended_candidacies(Some(&previous), &current),
            [ended(1, true), ended(2, false), ended(4, true)]
        );
        assert!(ended_candidacies(None, &current).is_empty());
        assert!(ended_candidacies(Some(&current), &current).is_empty());
    }

    fn outcomes(ended: &[(u8, bool)], calls: &[(u64, &str, Option<u8>)]) -> Vec<(CandidacyOutcome, u64)> {
        let ended: Vec<_> = ended
            .iter()
            .map(|&(account, inducted)| EndedCandidacy { account: [account; 32], inducted })
            .collect();
        let calls: Vec<_> = calls
            .iter()
            .map(|&(block_number, name, account)| SocietyCall {
                block_number,
                name: name.to_owned(),
                accounts: account.map(|id| vec![[id; 32]]).unwrap_or_default(),
            })
            .collect();
        label_candidacies(&ended, &calls, &snapshot(&[], &[]))
            .into_iter()
            .map(|event| match event {
                SocietyEvent::CandidacyEnded { outcome, block_number, .. } => (outcome, block_number),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[test]
    fn candidacy_endings_are_named_by_the_calls_that_caused_them() {
        use CandidacyOutcome::*;
        assert_eq!(
            outcomes(
                &[(1, true), (2, true), (3, false), (4, false)],
                &[(40, "bestow_membership", Some(1)), (41, "kick_candidate", Some(3)), (42, "drop_candidate", Some(4))],
            ),
            [(Bestowed, 40), (Inducted, 42), (Kicked, 41), (Dropped, 42)]
        );
        assert_eq!(
            outcomes(&[(1, true), (2, false)], &[(39, "claim_membership", None), (40, "resign_candidacy", None)]),
            [(Claimed, 39), (Resigned, 40)]
        );
        // A call naming someone else never labels this candidacy.
        assert_eq!(
            outcomes(&[(2, false)], &[(39, "kick_candidate", Some(7)), (39, "vote", Some(2))]),
            [(Removed, 42)]
        );
    }

    #[test]
    fn society_calls_are_found_inside_wrappers() {
        use serde_json::json;
        let account = |id: u8| {
            let bytes = vec![id; 32];
            json!([bytes])
        };
        // Shape taken from a real Asset Hub decode of proxy(batch_all([...])).
        let call = json!({"name": "Proxy", "values": [{"name": "proxy", "values": {
            "real": {"name": "Id", "values": [account(9)]},
            "call": {"name": "Utility", "values": [{"name": "batch_all", "values": {"calls": [
                {"name": "Society", "values": [{"name": "kick_candidate", "values": {
                    "candidate": account(3)}}]},
                {"name": "Society", "values": [{"name": "claim_membership", "values": []}]},
                {"name": "System", "values": [{"name": "remark", "values": {"remark": [1, 2]}}]},
            ]}}]},
        }}]});
        let mut calls = Vec::new();
        collect_society_calls(&call, 7, &mut calls);
        assert_eq!(
            calls,
            [
                SocietyCall { block_number: 7, name: "kick_candidate".into(), accounts: vec![[3; 32]] },
                SocietyCall { block_number: 7, name: "claim_membership".into(), accounts: vec![] },
            ]
        );
    }

    #[tokio::test]
    async fn sub_account_resolves_parent_matrix_then_legacy_riot() {
        let child = [1; 32];
        let parent = [2; 32];
        for field in ["matrix", "riot"] {
            let parent_identity = serde_json::json!({
                "info": {field: raw_identity("@parent:example.org")}
            });
            let storage = HashMap::from([
                (("SuperOf", child), serde_json::json!([[parent], raw_identity("@decoy:example.org")])),
                (("IdentityOf", parent), parent_identity),
            ]);
            let handle = resolve_identity(child, |entry, account| {
                std::future::ready(Ok(storage.get(&(entry, account)).cloned()))
            })
            .await
            .unwrap();
            assert_eq!(handle.as_deref(), Some("@parent:example.org"));
        }
    }

    #[tokio::test]
    async fn direct_identity_takes_precedence_over_parent() {
        let child = [1; 32];
        let parent = [2; 32];
        let storage = HashMap::from([
            (("IdentityOf", child), serde_json::json!({"info": {"matrix": raw_identity("@child:example.org")}})),
            (("SuperOf", child), serde_json::json!([[parent], raw_identity("child")])),
            (("IdentityOf", parent), serde_json::json!({"info": {"matrix": raw_identity("@parent:example.org")}})),
        ]);
        let handle = resolve_identity(child, |entry, account| {
            std::future::ready(Ok(storage.get(&(entry, account)).cloned()))
        })
        .await
        .unwrap();
        assert_eq!(handle.as_deref(), Some("@child:example.org"));
    }

    #[tokio::test]
    async fn missing_identities_do_not_invent_a_handle() {
        assert_eq!(
            resolve_identity([1; 32], |_, _| std::future::ready(Ok(None)))
                .await
                .unwrap(),
            None
        );
        let parent_account = [2; 32];
        let parent = serde_json::json!([[parent_account], raw_identity("@not-a-handle:example.org")]);
        let handle = resolve_identity([1; 32], |entry, _| {
            std::future::ready(Ok((entry == "SuperOf").then(|| parent.clone())))
        })
        .await
        .unwrap();
        assert_eq!(handle, None);
    }
}

#[cfg(test)]
mod reminder_decoder_tests {
    use super::*;
    use serde_json::json;

    fn timing(now: u64) -> SocietyTiming {
        SocietyTiming {
            now,
            claim: 2,
            rotation: 7,
            next_intake: next_boundary(now, 7).unwrap(),
            next_challenge: next_boundary(now, 11).unwrap(),
        }
    }

    #[test]
    fn vote_decoders_preserve_both_directions_and_named_participants() {
        let voter = [9u8; 32];
        let candidate = [1u8; 32];
        for approve in [true, false] {
            let event = parse_society_event(
                42,
                [3; 32],
                7,
                "Vote",
                &json!({"candidate": candidate, "voter": voter, "vote": approve}),
            )
            .unwrap();
            assert_eq!(event.id().kind, SocietyEventKind::CandidateVote);
            assert!(matches!(
                event,
                SocietyEvent::CandidateVote { voter: v, candidate: c, approve: a, .. }
                    if v == encode_account_id(&voter, 2)
                    && c == encode_account_id(&candidate, 2) && a == approve
            ));
            let event = parse_society_event(
                42,
                [3; 32],
                8,
                "DefenderVote",
                &json!({"voter": voter, "vote": approve}),
            )
            .unwrap();
            assert_eq!(event.id().kind, SocietyEventKind::DefenderVote);
            assert!(
                matches!(event, SocietyEvent::DefenderVote { defender: None, approve: a, .. } if a == approve)
            );
        }
    }

    #[test]
    fn malformed_events_never_fabricate_accounts_amounts_or_votes() {
        let account = [1u8; 32];
        for payload in [
            json!({"voter": account, "candidate": account}),
            json!({"voter": account, "candidate": account, "vote": "false"}),
            json!({"voter": account, "unrelated": account, "vote": false}),
            json!({"voter": ([256; 32]), "candidate": account, "vote": false}),
        ] {
            assert!(parse_society_event(1, [0; 32], 0, "Vote", &payload).is_none());
        }
        assert!(
            parse_society_event(1, [0; 32], 0, "Bid", &json!({"candidate_id": account})).is_none()
        );
        assert!(
            parse_society_event(1, [0; 32], 0, "Unbid", &json!({"unrelated": account})).is_none()
        );
    }

    #[test]
    fn dynamic_scale_fields_decode_without_account_reordering() {
        let value = Value::named_composite([
            (
                "candidate",
                Value::unnamed_composite([Value::from_bytes([1u8; 32])]),
            ),
            (
                "voter",
                Value::unnamed_composite([Value::from_bytes([9u8; 32])]),
            ),
            ("vote", Value::bool(false)),
        ]);
        let event =
            parse_society_event(1, [0; 32], 0, "Vote", &value_to_json(value).unwrap()).unwrap();
        assert!(matches!(
            event,
            SocietyEvent::CandidateVote { approve: false, .. }
        ));
        let defender = json!([([7u8; 32]), ([8u8; 32]), {"approvals": 0, "rejections": 1}]);
        assert_eq!(
            decode_defender(&defender).unwrap(),
            encode_account_id(&[7; 32], 2)
        );
        assert!(decode_defender(&json!({"skeptic": ([8u8; 32])})).is_err());
    }

    #[test]
    fn candidate_deadline_is_end_of_subsequent_round_not_claim_end() {
        let rejected = json!({"round": 10, "tally": {"approvals": 1, "rejections": 2}});
        assert_eq!(
            candidate_drop_deadline(&rejected, 10, &timing(72)).unwrap(),
            Some(84)
        );
        assert_eq!(
            candidate_drop_deadline(&rejected, 11, &timing(83)).unwrap(),
            Some(84)
        );
        assert_eq!(
            candidate_drop_deadline(&rejected, 12, &timing(84)).unwrap(),
            None
        );
        let mut expired = timing(84);
        expired.next_intake = 84;
        assert_eq!(
            candidate_drop_deadline(&rejected, 11, &expired).unwrap(),
            None
        );
    }

    #[test]
    fn approved_tied_and_not_clearly_rejected_candidates_have_no_expiry() {
        for (approvals, rejections) in [(2, 1), (0, 0), (1, 1), (2, 3)] {
            let candidate =
                json!({"round": 10, "tally": {"approvals": approvals, "rejections": rejections}});
            assert_eq!(
                candidate_drop_deadline(&candidate, 10, &timing(72)).unwrap(),
                None
            );
        }
    }

    #[test]
    fn invalid_candidacy_is_an_error_not_an_empty_reminder_list() {
        for candidate in [
            json!({"round": 10}),
            json!({"tally": {"approvals": 1, "rejections": 2}}),
            json!({"round": 10, "tally": {"approvals": 1}}),
            json!({"round": 11, "tally": {"approvals": 1, "rejections": 2}}),
        ] {
            assert!(candidate_drop_deadline(&candidate, 10, &timing(72)).is_err());
        }
    }

    #[test]
    fn claims_unlock_for_the_last_claim_period_of_the_round() {
        assert!(timing(0).claims_locked());
        assert!(timing(4).claims_locked());
        assert!(!timing(5).claims_locked());
        assert!(!timing(6).claims_locked());
        assert!(timing(7).claims_locked());
        assert_eq!(next_boundary(11, 11).unwrap(), 22);
        assert!(next_boundary(1, 0).is_err());
        assert!(next_boundary(u64::MAX, 7).is_err());
    }
}

#[cfg(test)]
mod weekly_decoder_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn vouch_preserves_candidate_voucher_and_offer() {
        let event = parse_society_event(42, [3; 32], 5, "Vouch",
            &json!({"candidate_id": ([1; 32]), "vouching": ([2; 32]), "offer": 1_500_000_000_000u64})).unwrap();
        assert!(matches!(event, SocietyEvent::Vouch { address, voucher, bid_plancks, .. }
            if address == encode_account_id(&[1; 32], 2)
                && voucher == encode_account_id(&[2; 32], 2) && bid_plancks == 1_500_000_000_000));
        for json in [
            json!({"candidate_id": ([1; 32]), "offer": 1}),
            json!({"candidate_id": ([1; 32]), "vouching": ([2; 32])}),
        ] {
            assert!(parse_society_event(42, [3; 32], 5, "Vouch", &json).is_none());
        }
    }

    #[test]
    fn unvouch_and_auto_unbid_decode_distinct_reasons() {
        for (name, kind) in [("Unvouch", SocietyEventKind::Unvouch), ("AutoUnbid", SocietyEventKind::AutoUnbid)] {
            let event = parse_society_event(42, [3; 32], 5, name, &json!({"candidate": ([1; 32])})).unwrap();
            assert_eq!(event.id().kind, kind);
            let address = match event {
                SocietyEvent::Unvouch { address, .. } | SocietyEvent::AutoUnbid { address, .. } => address,
                _ => panic!("wrong withdrawal event"),
            };
            assert_eq!(address, encode_account_id(&[1; 32], 2));
            assert!(parse_society_event(42, [3; 32], 5, name, &json!({"candidate_id": ([1; 32])})).is_none());
        }
    }

    #[test]
    fn stored_votes_add_their_recorded_weights() {
        let mut tally = Tally { approvals: 0, rejections: 0 };
        for (approve, weight) in [(true, 1), (false, 4), (true, 9)] {
            add_stored_vote(&mut tally, &json!({"approve": approve, "weight": weight})).unwrap();
        }
        assert_eq!(tally, Tally { approvals: 10, rejections: 4 });
        assert!(add_stored_vote(&mut tally, &json!({"approve": true})).is_err());
    }
}
