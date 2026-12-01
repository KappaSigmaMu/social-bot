//! Direct-message rooms: invite handling, DM commands, encrypted-room notices,
//! and rate-limit admission for every inbound surface (including the main room).

use super::{MatrixClient, RoomEvent, Rooms, url_escape};
use crate::chain::{ChainData, Society};
use crate::commands::handle_command;
use crate::ratelimit::{Clock, Limits, RateLimiter, Verdict};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tracing::{error, info, warn};

const SLOW_DOWN: &str = "You're sending commands too quickly, so I'm ignoring some of them. Please wait a minute and try again.";

#[derive(Debug, Default, Deserialize)]
pub(super) struct InvitedRoom {
    #[serde(default)]
    invite_state: StateEvents,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct StateEvents {
    #[serde(default)]
    events: Vec<StateEvent>,
}

#[derive(Debug, Deserialize)]
struct StateEvent {
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    state_key: String,
    #[serde(default)]
    sender: String,
    #[serde(default)]
    content: serde_json::Value,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct RoomSummary {
    #[serde(rename = "m.joined_member_count")]
    joined: Option<u64>,
    #[serde(rename = "m.invited_member_count")]
    invited: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    Join(String),
    Leave(String),
    Send { room_id: String, body: String, in_reply_to: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Admission {
    Process,
    Drop,
    Notice(&'static str),
}

#[derive(Debug, Default)]
struct DmRoom {
    encrypted: bool,
    noticed: bool,
    joined: Option<u64>,
    invited: Option<u64>,
}

pub struct Dm {
    limits: Limits,
    user_id: String,
    main_room: String,
    protected_rooms: HashSet<String>,
    direct_rooms: HashSet<String>,
    messages: RateLimiter,
    invites: RateLimiter,
    rooms: HashMap<String, DmRoom>,
    pending_joins: HashSet<String>,
    pending_direct: HashMap<String, String>,
}

impl Dm {
    pub fn new(limits: Limits, user_id: String, main_room: String, mut protected_rooms: HashSet<String>, clock: Arc<dyn Clock>) -> Self {
        let messages = RateLimiter::new(Some(limits.room), limits.sender, limits.global, limits.notice_window, clock.clone());
        let invites = RateLimiter::new(None, limits.invite_sender, limits.invite_global, limits.notice_window, clock);
        protected_rooms.insert(main_room.clone());
        Self { limits, user_id, main_room, protected_rooms, direct_rooms: HashSet::new(), messages, invites, rooms: HashMap::new(), pending_joins: HashSet::new(), pending_direct: HashMap::new() }
    }

    pub(super) fn update_direct_rooms(&mut self, account_data: &StateEvents) {
        for event in &account_data.events {
            if event.event_type == "m.direct" {
                self.direct_rooms = event.content.as_object().into_iter()
                    .flat_map(|users| users.values())
                    .filter_map(serde_json::Value::as_array)
                    .flatten()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect();
            }
        }
    }

    /// Gate for main-room events: only commands and PoI media spend tokens.
    pub(super) fn admit_main(&mut self, prefix: &str, event: &RoomEvent) -> Admission {
        let body = event.command_body();
        if event.poi_media().is_none() && !body.is_some_and(|body| body.starts_with(prefix)) {
            return Admission::Process;
        }
        if body.is_some_and(|body| body.len() > self.limits.max_message_len) {
            return Admission::Drop;
        }
        Self::admit(&mut self.messages, &self.main_room, &event.sender)
    }

    fn admit(messages: &mut RateLimiter, room_id: &str, sender: &str) -> Admission {
        match messages.check(Some(room_id), sender) {
            Verdict::Allowed => Admission::Process,
            Verdict::Limited { layer, notify } => {
                info!(room_id, sender, ?layer, "rate limited inbound message");
                if notify { Admission::Notice(SLOW_DOWN) } else { Admission::Drop }
            }
        }
    }

    pub(super) fn join_failed(&mut self, room_id: &str) {
        self.pending_joins.remove(room_id);
    }

    /// Decide what to do with the DM-related parts of one sync response.
    /// The initial sync only rebuilds room state; its timeline predates startup.
    pub(super) async fn plan<C: ChainData>(
        &mut self,
        rooms: &Rooms,
        initial: bool,
        prefix: &str,
        society: &Society<C>,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        for room_id in rooms.leave.keys() {
            self.rooms.remove(room_id);
            self.pending_joins.remove(room_id);
            self.pending_direct.remove(room_id);
        }
        for (room_id, invite) in &rooms.invite {
            if let Some(action) = self.plan_invite(room_id, invite) {
                actions.push(action);
            }
        }
        for (room_id, joined) in &rooms.join {
            if self.protected_rooms.contains(room_id) {
                continue;
            }
            let pending = self.pending_joins.remove(room_id);
            if !self.rooms.contains_key(room_id) {
                let direct_membership = joined.state.events.iter().any(|event| {
                    event.event_type == "m.room.member" && event.state_key == self.user_id
                        && event.content.get("is_direct").and_then(serde_json::Value::as_bool) == Some(true)
                }) || joined.timeline.events.iter().any(|event| {
                    event.event_type == "m.room.member" && event.state_key.as_deref() == Some(&self.user_id)
                        && event.content.is_direct == Some(true)
                });
                let small = joined.summary.joined.is_some_and(|members| members + joined.summary.invited.unwrap_or(0) <= 2);
                if !pending && !(small && (direct_membership || self.direct_rooms.contains(room_id))) {
                    continue;
                }
                self.rooms.insert(room_id.clone(), DmRoom::default());
            }
            if self.plan_room_state(room_id, joined, initial, prefix, &mut actions) || initial {
                continue;
            }
            for event in &joined.timeline.events {
                if event.sender == self.user_id {
                    continue;
                }
                if let Some(action) = self.plan_message(room_id, event, prefix, society).await {
                    actions.push(action);
                }
            }
        }
        actions
    }

    fn plan_invite(&mut self, room_id: &str, invite: &InvitedRoom) -> Option<Action> {
        if self.rooms.contains_key(room_id) || self.pending_joins.contains(room_id) {
            return None;
        }
        if room_id == self.main_room {
            return Some(Action::Join(room_id.to_owned()));
        }
        if self.protected_rooms.contains(room_id) {
            return None;
        }
        let events = &invite.invite_state.events;
        let membership = events
            .iter()
            .find(|event| event.event_type == "m.room.member" && event.state_key == self.user_id);
        let Some(membership) = membership else {
            return Some(Action::Leave(room_id.to_owned()));
        };
        let inviter = membership.sender.as_str();
        let is_direct = membership.content.get("is_direct").and_then(serde_json::Value::as_bool) == Some(true);
        let private = events.iter().any(|event| {
            event.event_type == "m.room.join_rules"
                && matches!(event.content.get("join_rule").and_then(serde_json::Value::as_str), Some("invite" | "knock" | "private"))
        });
        if !is_direct && !private {
            info!(room_id, inviter, "declining invite to a non-direct room");
            return Some(Action::Leave(room_id.to_owned()));
        }
        if self.rooms.len() + self.pending_joins.len() >= self.limits.max_dm_rooms {
            warn!(room_id, inviter, max = self.limits.max_dm_rooms, "declining invite: DM room cap reached");
            return Some(Action::Leave(room_id.to_owned()));
        }
        if let Verdict::Limited { layer, .. } = self.invites.check(None, inviter) {
            info!(room_id, inviter, ?layer, "declining rate-limited invite");
            return Some(Action::Leave(room_id.to_owned()));
        }
        info!(room_id, inviter, is_direct, "accepting DM invite");
        self.pending_joins.insert(room_id.to_owned());
        Some(Action::Join(room_id.to_owned()))
    }

    /// Apply state from a joined DM room. Returns true when the bot leaves it.
    fn plan_room_state(
        &mut self,
        room_id: &str,
        joined: &super::JoinedRoom,
        initial: bool,
        prefix: &str,
        actions: &mut Vec<Action>,
    ) -> bool {
        let room = self.rooms.get_mut(room_id).expect("room registered by caller");
        room.joined = joined.summary.joined.or(room.joined);
        room.invited = joined.summary.invited.or(room.invited);
        let mut encryption_sender = None;
        for event in &joined.state.events {
            if event.event_type == "m.room.encryption" {
                encryption_sender = Some(event.sender.as_str());
            }
        }
        let mut other_left = false;
        for event in &joined.timeline.events {
            match event.event_type.as_str() {
                "m.room.encryption" if event.state_key.is_some() => encryption_sender = Some(event.sender.as_str()),
                "m.room.member" => {
                    other_left |= event.state_key.as_deref().is_some_and(|key| key != self.user_id)
                        && matches!(event.content.membership.as_deref(), Some("leave" | "ban"));
                }
                _ => {}
            }
        }
        let members = room.joined.unwrap_or(0) + room.invited.unwrap_or(0);
        let reason = if other_left || (room.joined.is_some() && members <= 1) {
            Some("the other member left")
        } else if members > 2 {
            Some("it is a group room")
        } else {
            None
        };
        if let Some(reason) = reason {
            info!(room_id, reason, "leaving DM room");
            self.rooms.remove(room_id);
            actions.push(Action::Leave(room_id.to_owned()));
            return true;
        }
        if encryption_sender.is_some() {
            room.encrypted = true;
            room.noticed |= initial;
        }
        if room.joined.is_none() {
            return true;
        }
        if let Some(sender) = encryption_sender.filter(|_| !initial) {
            self.plan_encryption_notice(room_id, sender, prefix, actions);
        }
        false
    }

    fn plan_encryption_notice(&mut self, room_id: &str, sender: &str, prefix: &str, actions: &mut Vec<Action>) {
        if self.rooms.get(room_id).is_none_or(|room| room.noticed) {
            return;
        }
        if Self::admit(&mut self.messages, room_id, sender) != Admission::Process {
            return;
        }
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.noticed = true;
        }
        actions.push(Action::Send { room_id: room_id.to_owned(), body: encryption_notice(prefix), in_reply_to: None });
    }

    async fn plan_message<C: ChainData>(
        &mut self,
        room_id: &str,
        event: &RoomEvent,
        prefix: &str,
        society: &Society<C>,
    ) -> Option<Action> {
        if event.event_type == "m.room.encrypted" {
            if let Some(room) = self.rooms.get_mut(room_id) {
                room.encrypted = true;
            }
            let mut actions = Vec::new();
            self.plan_encryption_notice(room_id, &event.sender, prefix, &mut actions);
            return actions.pop();
        }
        let body = event.command_body()?;
        let media = matches!(event.content.msgtype.as_deref(), Some("m.image" | "m.video"));
        let command = event.content.msgtype.as_deref() == Some("m.text") && body.starts_with(prefix);
        if !(media || command) || body.len() > self.limits.max_message_len {
            return None;
        }
        let reply = |body: String| Action::Send {
            room_id: room_id.to_owned(),
            body,
            in_reply_to: event.event_id.clone(),
        };
        match Self::admit(&mut self.messages, room_id, &event.sender) {
            Admission::Process => {}
            Admission::Notice(notice) => return Some(reply(notice.to_owned())),
            Admission::Drop => return None,
        }
        info!(room_id, sender = %event.sender, message = body, "received DM");
        if media || body[prefix.len()..].split_whitespace().next() == Some("poi") {
            return Some(reply(poi_pointer(prefix)));
        }
        match handle_command(society, prefix, &event.sender, body, event.origin_server_ts).await {
            Ok(response) => response.map(reply),
            Err(err) => {
                error!(?err, "DM command failed");
                Some(reply(format!("Error: {err:#}")))
            }
        }
    }
}

fn poi_pointer(prefix: &str) -> String {
    format!("Proof of ink is only recorded in the Society room's current round thread: post your image or video there, or reply to it with `{prefix}poi <address>`.")
}

fn encryption_notice(prefix: &str) -> String {
    format!("This chat is end-to-end encrypted and I can't read encrypted messages yet, so I won't see your commands here. To talk to me privately, create a new room with encryption turned off (in Element: **+** → **New room**, switch off \"Enable end-to-end encryption\") and invite me, then send commands such as `{prefix}me` or `{prefix}set_address <address>`. You can also use my commands in the Society room.")
}

impl MatrixClient {
    pub(super) async fn process_dm_sync<C: ChainData>(
        &self,
        dm: &mut Dm,
        rooms: &Rooms,
        initial: bool,
        prefix: &str,
        society: &Society<C>,
    ) {
        for action in dm.plan(rooms, initial, prefix, society).await {
            if let Err(err) = self.execute(&action).await {
                error!(?err, ?action, "DM action failed");
                if let Action::Join(room_id) = &action {
                    dm.join_failed(room_id);
                }
            } else if let Action::Join(room_id) = &action {
                if !dm.protected_rooms.contains(room_id) {
                    let inviter = rooms.invite[room_id].invite_state.events.iter()
                        .find(|event| event.event_type == "m.room.member" && event.state_key == self.user_id)
                        .expect("accepted invitation has bot membership");
                    dm.pending_direct.insert(room_id.clone(), inviter.sender.clone());
                }
            } else if let Action::Leave(room_id) = &action {
                dm.pending_direct.remove(room_id);
            }
        }
        if !dm.pending_direct.is_empty() {
            match self.persist_direct_rooms(&dm.pending_direct).await {
                Ok(()) => {
                    dm.direct_rooms.extend(dm.pending_direct.keys().cloned());
                    dm.pending_direct.clear();
                }
                Err(error) => warn!(?error, "Could not persist accepted DMs; retrying on next sync"),
            }
        }
    }

    async fn persist_direct_rooms(&self, accepted: &HashMap<String, String>) -> Result<()> {
        let url = self.homeserver.join(&format!(
            "/_matrix/client/v3/user/{}/account_data/m.direct", url_escape(&self.user_id),
        ))?;
        let response = self.http.get(url.clone()).bearer_auth(&self.token).send().await?;
        let mut direct: HashMap<String, Vec<String>> = if response.status() == reqwest::StatusCode::NOT_FOUND {
            let error: serde_json::Value = response.json().await?;
            ensure!(error["errcode"] == "M_NOT_FOUND", "Unexpected m.direct lookup error: {error}");
            HashMap::new()
        } else {
            response.error_for_status()?.json().await?
        };
        for (room, user) in accepted {
            let rooms = direct.entry(user.clone()).or_default();
            if !rooms.contains(room) { rooms.push(room.clone()); }
        }
        self.http.put(url).bearer_auth(&self.token).json(&direct)
            .send().await?.error_for_status().context("persisting accepted DM rooms")?;
        Ok(())
    }

    async fn execute(&self, action: &Action) -> Result<()> {
        match action {
            Action::Join(room_id) => self.membership(room_id, "join").await,
            Action::Leave(room_id) => self.membership(room_id, "leave").await,
            Action::Send { room_id, body, in_reply_to } => self.send_message(room_id, body, in_reply_to.as_deref()).await,
        }
    }

    async fn membership(&self, room_id: &str, action: &str) -> Result<()> {
        let url = self
            .homeserver
            .join(&format!("/_matrix/client/v3/rooms/{}/{action}", url_escape(room_id)))?;
        self.http
            .post(url)
            .bearer_auth(&self.token)
            .json(&json!({}))
            .send()
            .await?
            .error_for_status()
            .with_context(|| format!("{action} Matrix room {room_id}"))?;
        Ok(())
    }

    /// Returns false when the main-room event must not be processed.
    pub(super) async fn admit_main_event(&self, dm: &mut Dm, room_id: &str, prefix: &str, event: &RoomEvent) -> bool {
        match dm.admit_main(prefix, event) {
            Admission::Process => true,
            Admission::Drop => false,
            Admission::Notice(notice) => {
                if let Err(err) = self.reply_to_event(room_id, notice, event).await {
                    error!(?err, "failed to send slow-down notice");
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chain::tests::FakeChain;
    use crate::ratelimit::BucketSpec;
    use crate::ratelimit::tests::ManualClock;
    use crate::store::OverrideStore;
    use serde_json::Value;
    use std::time::Duration;

    const BOT: &str = "@bot:test";
    const MAIN: &str = "!main:test";
    const ALICE: &str = "@alice:test";

    fn dm_with(limits: Limits) -> (Dm, Arc<ManualClock>) {
        let clock = ManualClock::new();
        (Dm::new(limits, BOT.into(), MAIN.into(), HashSet::new(), clock.clone()), clock)
    }

    fn dm() -> Dm {
        dm_with(Limits::default()).0
    }

    fn society() -> Society<FakeChain> {
        Society::new(FakeChain::default(), OverrideStore::open(":memory:").unwrap())
    }

    fn rooms(value: Value) -> Rooms {
        serde_json::from_value(value).unwrap()
    }

    fn invite(room: &str, inviter: &str, is_direct: bool, join_rule: &str) -> Value {
        json!({"invite": {room: {"invite_state": {"events": [
            {"type": "m.room.join_rules", "state_key": "", "sender": inviter, "content": {"join_rule": join_rule}},
            {"type": "m.room.member", "state_key": BOT, "sender": inviter, "content": {"membership": "invite", "is_direct": is_direct}},
        ]}}}})
    }

    fn joined(room: &str, mut state: Value, timeline: Value) -> Value {
        state.as_array_mut().unwrap().push(json!({
            "type": "m.room.member", "state_key": BOT, "sender": BOT,
            "content": {"membership": "join", "is_direct": true},
        }));
        json!({"join": {room: {
            "summary": {"m.joined_member_count": 2, "m.invited_member_count": 0},
            "state": {"events": state},
            "timeline": {"events": timeline},
        }}})
    }

    fn text(id: &str, sender: &str, body: &str) -> Value {
        json!({"type": "m.room.message", "event_id": id, "sender": sender, "content": {"msgtype": "m.text", "body": body}})
    }

    async fn messages(dm: &mut Dm, society: &Society<FakeChain>, room: &str, events: Value) -> Vec<Action> {
        dm.plan(&rooms(joined(room, json!([]), events)), false, "!", society).await
    }

    fn sent(actions: &[Action]) -> Vec<&str> {
        actions
            .iter()
            .map(|action| match action {
                Action::Send { body, .. } => body.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn accepts_direct_invites_and_declines_public_rooms() {
        let mut dm = dm();
        let society = society();
        let actions = dm.plan(&rooms(invite("!dm:test", ALICE, true, "invite")), false, "!", &society).await;
        assert_eq!(actions, [Action::Join("!dm:test".into())]);
        let again = dm.plan(&rooms(invite("!dm:test", ALICE, true, "invite")), false, "!", &society).await;
        assert!(again.is_empty(), "pending join is not repeated");
        let actions = dm.plan(&rooms(invite("!group:test", ALICE, false, "public")), false, "!", &society).await;
        assert_eq!(actions, [Action::Leave("!group:test".into())]);
        let actions = dm.plan(&rooms(invite(MAIN, ALICE, false, "public")), false, "!", &society).await;
        assert_eq!(actions, [Action::Join(MAIN.into())]);
    }

    #[tokio::test]
    async fn leaves_group_rooms_after_joining_and_rooms_the_user_left() {
        let mut dm = dm();
        let society = society();
        assert_eq!(dm.plan(&rooms(invite("!private:test", ALICE, true, "invite")), false, "!", &society).await,
            [Action::Join("!private:test".into())]);
        let mut group = joined("!private:test", json!([]), json!([]));
        group["join"]["!private:test"]["summary"]["m.joined_member_count"] = json!(3);
        assert_eq!(dm.plan(&rooms(group), false, "!", &society).await, [Action::Leave("!private:test".into())]);

        assert!(messages(&mut dm, &society, "!dm:test", json!([])).await.is_empty());
        let left = json!([{"type": "m.room.member", "state_key": ALICE, "sender": ALICE, "content": {"membership": "leave"}},
            text("$late", ALICE, "!ping")]);
        assert_eq!(messages(&mut dm, &society, "!dm:test", left).await, [Action::Leave("!dm:test".into())]);
    }

    #[tokio::test]
    async fn startup_preserves_groups_and_protected_rooms_but_leaves_stale_dms() {
        let mut dm = dm();
        let society = society();
        let lounge = "!BUmiAAnAYSRGarqwOt:matrix.parity.io";
        let protected = "!protected:test";
        dm.protected_rooms.insert(protected.into());
        let mut sync = joined(lounge, json!([]), json!([]));
        sync["join"][lounge]["state"]["events"] = json!([]);
        sync["join"][lounge]["summary"]["m.joined_member_count"] = json!(100);
        for room in [MAIN, protected, "!real-dm:test", "!stale-dm:test", "!unmarked:test"] {
            sync["join"][room] = joined(room, json!([]), json!([]))["join"][room].take();
        }
        for room in [MAIN, protected, "!stale-dm:test"] {
            sync["join"][room]["summary"]["m.joined_member_count"] = json!(1);
        }
        sync["join"]["!unmarked:test"]["state"]["events"] = json!([]);
        let actions = dm.plan(&rooms(sync), true, "!", &society).await;
        assert_eq!(actions, [Action::Leave("!stale-dm:test".into())]);
        let actions = messages(&mut dm, &society, "!real-dm:test", json!([text("$ping", ALICE, "!ping")])).await;
        assert!(sent(&actions)[0].starts_with("Pong"));
        let mut unmarked = joined("!unmarked:test", json!([]), json!([text("$ignored", ALICE, "!ping")]));
        unmarked["join"]["!unmarked:test"]["state"]["events"] = json!([]);
        assert!(dm.plan(&rooms(unmarked), false, "!", &society).await.is_empty());
        let left = json!([{"type": "m.room.member", "state_key": ALICE, "sender": ALICE, "content": {"membership": "leave"}}]);
        assert!(messages(&mut dm, &society, MAIN, left.clone()).await.is_empty());
        assert!(messages(&mut dm, &society, protected, left).await.is_empty());
        assert!(dm.plan(&rooms(invite(protected, ALICE, false, "public")), false, "!", &society).await.is_empty());
    }

    #[tokio::test]
    async fn account_data_marks_direct_rooms_without_adopting_other_rooms() {
        let mut dm = dm();
        let society = society();
        let sync: super::super::SyncResponse = serde_json::from_value(json!({
            "next_batch": "s1",
            "account_data": {"events": [{"type": "m.direct", "content": {ALICE: ["!direct:test"]}}]},
        })).unwrap();
        dm.update_direct_rooms(&sync.account_data);
        let mut direct = joined("!direct:test", json!([]), json!([]));
        direct["join"]["!direct:test"]["state"]["events"] = json!([]);
        assert!(dm.plan(&rooms(direct), true, "!", &society).await.is_empty());
        let mut command = joined("!direct:test", json!([]), json!([text("$ping", ALICE, "!ping")]));
        command["join"]["!direct:test"]["state"]["events"] = json!([]);
        let actions = dm.plan(&rooms(command), false, "!", &society).await;
        assert!(sent(&actions)[0].starts_with("Pong"));
    }

    #[tokio::test]
    async fn saving_accepted_dms_preserves_existing_conversations() {
        let (client, requests) = crate::notifications::tests::mock_matrix(vec![
            (200, r#"{"@alice:test":["!old:test","!dm:test"],"@bob:test":["!bob:test"]}"#),
            (200, "{}"),
        ]);
        client.persist_direct_rooms(&HashMap::from([
            ("!dm:test".to_owned(), ALICE.to_owned()),
            ("!new:test".to_owned(), ALICE.to_owned()),
        ])).await.unwrap();
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let (_, saved) = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(saved[ALICE], json!(["!old:test", "!dm:test", "!new:test"]));
        assert_eq!(saved["@bob:test"], json!(["!bob:test"]));
    }

    #[tokio::test]
    #[ignore = "requires throwaway Synapse at MATRIX_TEST_HOMESERVER"]
    async fn homeserver_plain_dm_round_trip() -> Result<()> {
        let hs = std::env::var("MATRIX_TEST_HOMESERVER")?;
        ensure!(reqwest::Url::parse(&hs)?.host_str() == Some("127.0.0.1"),
            "Only a loopback throwaway homeserver is allowed");
        let suffix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
        let http = reqwest::Client::new();
        let mut clients = Vec::new();
        for name in ["bot", "alice"] {
            let account: Value = http.post(format!("{hs}/_matrix/client/v3/register"))
                .json(&json!({"username":format!("plain{name}{suffix}"), "password":"local-test-password",
                    "device_id":name, "auth":{"type":"m.login.dummy"}}))
                .send().await?.error_for_status()?.json().await?;
            clients.push(MatrixClient::new(&hs, account["access_token"].as_str().unwrap().into(),
                account["user_id"].as_str().unwrap().into())?);
        }
        let bot = &clients[0];
        let alice = &clients[1];
        let created: Value = http.post(format!("{hs}/_matrix/client/v3/createRoom"))
            .bearer_auth(&alice.token)
            .json(&json!({"is_direct":true, "preset":"trusted_private_chat", "invite":[bot.user_id]}))
            .send().await?.error_for_status()?.json().await?;
        let room = created["room_id"].as_str().unwrap();
        let society = society();
        let mut alice_since = None;
        for run in 1..=2 {
            // Rebuild all DM state from the server, as a new bot process would.
            let mut dm = Dm::new(Limits::default(), bot.user_id.clone(), MAIN.into(),
                HashSet::new(), Arc::new(crate::ratelimit::SystemClock));
            // A distinct full-state request avoids Synapse's cached invitation-only
            // initial response when this simulated restart follows immediately.
            let mut url = bot.sync_url(None)?;
            url.query_pairs_mut().append_pair("full_state", if run == 2 { "true" } else { "false" });
            let initial: super::super::SyncResponse = http.get(url).bearer_auth(&bot.token)
                .send().await?.error_for_status()?.json().await?;
            dm.update_direct_rooms(&initial.account_data);
            if run == 2 { assert!(dm.direct_rooms.contains(room), "accepted DM must survive restart"); }
            bot.process_dm_sync(&mut dm, &initial.rooms, true, "!", &society).await;
            let command = alice.send_payload(room, &format!("plain-{run}"),
                &super::super::message_payload("!ping", None)).await?;
            let incoming = bot.sync(Some(&initial.next_batch)).await?;
            dm.update_direct_rooms(&incoming.account_data);
            bot.process_dm_sync(&mut dm, &incoming.rooms, false, "!", &society).await;
            let received = alice.sync(alice_since.as_deref()).await?;
            alice_since = Some(received.next_batch.clone());
            let reply = received.rooms.join.get(room).context("DM room missing from sync")?
                .timeline.events.iter().find(|event| event.reply_event_id() == Some(&command))
                .with_context(|| format!("No DM reply in round {run}; known DMs: {:?}", dm.direct_rooms))?;
            assert!(reply.content.body.as_deref().unwrap().starts_with("Pong"));
            println!("Plain DM round {run}: first command answered after rebuilding DM state");
        }
        Ok(())
    }

    #[tokio::test]
    async fn invite_cap_and_rate_limits_decline() {
        let (mut dm, clock) = dm_with(Limits {
            max_dm_rooms: 2,
            invite_sender: BucketSpec { burst: 1, refill: Duration::from_secs(600) },
            ..Limits::default()
        });
        let society = society();
        let accepted = dm.plan(&rooms(invite("!one:test", ALICE, true, "invite")), false, "!", &society).await;
        assert_eq!(accepted, [Action::Join("!one:test".into())]);
        let limited = dm.plan(&rooms(invite("!two:test", ALICE, true, "invite")), false, "!", &society).await;
        assert_eq!(limited, [Action::Leave("!two:test".into())], "per-inviter limit");
        let other = dm.plan(&rooms(invite("!three:test", "@bob:test", true, "invite")), false, "!", &society).await;
        assert_eq!(other, [Action::Join("!three:test".into())]);
        clock.advance(Duration::from_secs(3_600));
        let capped = dm.plan(&rooms(invite("!four:test", "@carol:test", true, "invite")), false, "!", &society).await;
        assert_eq!(capped, [Action::Leave("!four:test".into())], "two DM rooms pending already");
        dm.join_failed("!three:test");
        let freed = dm.plan(&rooms(invite("!four:test", "@carol:test", true, "invite")), false, "!", &society).await;
        assert_eq!(freed, [Action::Join("!four:test".into())]);
    }

    #[tokio::test]
    async fn routes_dm_commands_including_signed_set_address() {
        let key = schnorrkel::MiniSecretKey::from_bytes(&[7; 32]).unwrap()
            .expand_to_keypair(schnorrkel::ExpansionMode::Ed25519);
        let address = crate::ss58::encode_account_id(&key.public.to_bytes(), 2);
        let mut dm = dm();
        let society = society();
        let actions = messages(&mut dm, &society, "!dm:test", json!([text("$set", ALICE, &format!("!set_address {address}"))])).await;
        let Action::Send { room_id, body, in_reply_to } = &actions[0] else { panic!() };
        assert_eq!((room_id.as_str(), in_reply_to.as_deref()), ("!dm:test", Some("$set")));
        let data = body.split("data `0x").nth(1).unwrap().split('`').next().unwrap();
        let signature = key.sign_simple(b"substrate", &hex::decode(data).unwrap()).to_bytes();
        let signed = format!("!set_address {address} 0x{}", hex::encode(signature));
        let actions = messages(&mut dm, &society, "!dm:test", json!([text("$sig", ALICE, &signed)])).await;
        assert!(sent(&actions)[0].starts_with("Linked"));
        assert_eq!(society.get_address_for_matrix_handle(ALICE).unwrap().as_deref(), Some(address.as_str()));

        let actions = messages(&mut dm, &society, "!dm:test", json!([
            text("$ping", ALICE, "!ping"),
            text("$poi", ALICE, "!poi FUfBKr2pDxKrxmExGp4hjU6St4BDgffzKcyAqv6pruGnez1"),
            json!({"type": "m.room.message", "event_id": "$img", "sender": ALICE, "content": {"msgtype": "m.image", "body": "ink", "url": "mxc://test/a"}}),
        ])).await;
        let bodies = sent(&actions);
        assert!(bodies[0].starts_with("Pong"));
        assert!(bodies[1].contains("round thread") && bodies[2].contains("round thread"));
    }

    #[tokio::test]
    async fn ignores_own_non_text_oversized_and_plain_messages() {
        let mut dm = dm();
        let society = society();
        let ignored = json!([
            text("$own", BOT, "!ping"),
            text("$chat", ALICE, "hello"),
            text("$huge", ALICE, &format!("!info {}", "x".repeat(2_000))),
            json!({"type": "m.room.message", "event_id": "$notice", "sender": ALICE, "content": {"msgtype": "m.notice", "body": "!ping"}}),
            json!({"type": "m.reaction", "event_id": "$react", "sender": ALICE, "content": {}}),
            text("$unknown", ALICE, "!nope"),
        ]);
        assert!(messages(&mut dm, &society, "!dm:test", ignored).await.is_empty());
        let initial = dm.plan(&rooms(joined("!old:test", json!([]), json!([text("$old", ALICE, "!ping")]))), true, "!", &society).await;
        assert!(initial.is_empty(), "initial sync timeline predates startup");
    }

    #[tokio::test]
    async fn dm_flood_gets_one_slow_down_notice() {
        let (mut dm, clock) = dm_with(Limits { sender: BucketSpec { burst: 2, refill: Duration::from_secs(60) }, ..Limits::default() });
        let society = society();
        let flood: Vec<Value> = (0..6).map(|i| text(&format!("$p{i}"), ALICE, "!ping")).collect();
        let actions = messages(&mut dm, &society, "!dm:test", Value::Array(flood.clone())).await;
        let bodies = sent(&actions);
        assert_eq!(bodies.len(), 3);
        assert!(bodies[0].starts_with("Pong") && bodies[1].starts_with("Pong"));
        assert_eq!(bodies[2], SLOW_DOWN);
        clock.advance(Duration::from_secs(60));
        let actions = messages(&mut dm, &society, "!dm:test", Value::Array(flood)).await;
        let bodies = sent(&actions);
        assert_eq!(bodies.len(), 2, "one token refilled, notice window elapsed");
        assert!(bodies[0].starts_with("Pong") && bodies[1] == SLOW_DOWN);
    }

    #[tokio::test]
    async fn main_room_commands_share_sender_and_global_buckets() {
        let (mut dm, _) = dm_with(Limits { sender: BucketSpec { burst: 2, refill: Duration::from_secs(60) }, ..Limits::default() });
        let society = society();
        let event = |body: &str| serde_json::from_value::<RoomEvent>(text("$m", ALICE, body)).unwrap();
        assert_eq!(dm.admit_main("!", &event("just chatting")), Admission::Process);
        assert_eq!(dm.admit_main("!", &event("!ping")), Admission::Process);
        assert_eq!(sent(&messages(&mut dm, &society, "!dm:test", json!([text("$d", ALICE, "!ping")])).await).len(), 1);
        assert_eq!(dm.admit_main("!", &event("!ping")), Admission::Notice(SLOW_DOWN));
        assert_eq!(dm.admit_main("!", &event("!ping")), Admission::Drop);
        assert_eq!(dm.admit_main("!", &event("chatter is never limited")), Admission::Process);
        assert_eq!(dm.admit_main("!", &event(&format!("!info {}", "x".repeat(2_000)))), Admission::Drop);
    }

    #[tokio::test]
    async fn encrypted_dm_gets_one_rate_limited_notice() {
        let mut dm = dm();
        let society = society();
        let encryption = json!([{"type": "m.room.encryption", "state_key": "", "sender": ALICE, "content": {"algorithm": "m.megolm.v1.aes-sha2"}}]);
        let encrypted = json!({"type": "m.room.encrypted", "event_id": "$e", "sender": ALICE, "content": {"algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "…"}});
        let actions = dm.plan(&rooms(joined("!enc:test", encryption.clone(), json!([encrypted.clone()]))), false, "!", &society).await;
        let bodies = sent(&actions);
        assert_eq!(bodies.len(), 1);
        assert!(bodies[0].contains("end-to-end encrypted"));
        assert!(messages(&mut dm, &society, "!enc:test", json!([encrypted.clone(), encrypted.clone()])).await.is_empty());

        // Rooms already encrypted at startup were noticed in a previous run.
        dm.plan(&rooms(joined("!known:test", encryption, json!([]))), true, "!", &society).await;
        assert!(messages(&mut dm, &society, "!known:test", json!([encrypted.clone()])).await.is_empty());

        // The notice spends tokens like any reply and is skipped while limited.
        let (mut dm, clock) = dm_with(Limits { sender: BucketSpec { burst: 1, refill: Duration::from_secs(60) }, ..Limits::default() });
        assert_eq!(sent(&messages(&mut dm, &society, "!plain:test", json!([text("$p", ALICE, "!ping")])).await).len(), 1);
        assert!(messages(&mut dm, &society, "!enc2:test", json!([encrypted.clone()])).await.is_empty());
        clock.advance(Duration::from_secs(60));
        let actions = messages(&mut dm, &society, "!enc2:test", json!([encrypted])).await;
        assert!(sent(&actions)[0].contains("end-to-end encrypted"));
    }

    #[tokio::test]
    async fn executes_join_leave_and_reply_requests() {
        let (matrix, requests) = crate::notifications::tests::mock_matrix(vec![
            (200, r#"{"room_id":"!dm:test"}"#),
            (200, "{}"),
            (200, r#"{"event_id":"$r"}"#),
        ]);
        matrix.execute(&Action::Join("!dm:test".into())).await.unwrap();
        matrix.execute(&Action::Leave("!group:test".into())).await.unwrap();
        matrix
            .execute(&Action::Send { room_id: "!dm:test".into(), body: "hi".into(), in_reply_to: Some("$q".into()) })
            .await
            .unwrap();
        let next = || requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(next().0.starts_with("POST /_matrix/client/v3/rooms/%21dm%3Atest/join "));
        assert!(next().0.starts_with("POST /_matrix/client/v3/rooms/%21group%3Atest/leave "));
        let (line, payload) = next();
        assert!(line.starts_with("PUT /_matrix/client/v3/rooms/%21dm%3Atest/send/m.room.message/"));
        assert_eq!(payload["m.relates_to"]["m.in_reply_to"]["event_id"], "$q");
    }

    #[tokio::test]
    async fn invited_dm_requires_member_counts_before_answering() {
        let mut dm = dm();
        let society = society();
        assert_eq!(
            dm.plan(&rooms(invite("!first:test", ALICE, true, "invite")), false, "!", &society).await,
            [Action::Join("!first:test".into())],
        );
        let mut first = joined("!first:test", json!([]), json!([text("$first", ALICE, "!ping")]));
        first["join"]["!first:test"].as_object_mut().unwrap().remove("summary");
        assert!(dm.plan(&rooms(first), false, "!", &society).await.is_empty());
        let actions = messages(&mut dm, &society, "!first:test", json!([text("$with-counts", ALICE, "!ping")])).await;
        assert!(sent(&actions)[0].starts_with("Pong"));
    }
}
