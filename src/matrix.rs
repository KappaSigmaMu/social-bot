use crate::chain::{ChainData, Society};
use crate::commands::handle_command;
use crate::messages::poi_recorded_message;
use crate::overrides_import::HistoryMessage;
use crate::store::OverrideStore;
use anyhow::{Context, Result, anyhow};
use reqwest::{Client, Url};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, sleep};
use tracing::{error, info};

mod gate;
pub use gate::CommandGate;
use gate::Admission;

/// Matrix power level of a room moderator.
const MODERATOR_POWER_LEVEL: i64 = 50;
const COMMAND_FAILED: &str = "Something went wrong. Please try again later.";

#[derive(Clone)]
pub struct MatrixClient {
    http: Client,
    homeserver: Url,
    token: String,
    user_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoomTarget {
    RoomId(String),
    RoomAlias(String),
}

impl MatrixClient {
    pub fn new(homeserver: &str, token: String, user_id: String) -> Result<Self> {
        Ok(Self {
            http: Client::new(),
            homeserver: Url::parse(homeserver).context("parsing Matrix homeserver URL")?,
            token,
            user_id,
        })
    }

    pub async fn send_message(
        &self,
        room_id: &str,
        body: &str,
        in_reply_to: Option<&str>,
    ) -> Result<()> {
        let txn_id = format!(
            "{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        );
        self.send_payload(room_id, &txn_id, &message_payload(body, in_reply_to))
            .await?;
        info!(
            room_id,
            message = strip_markdown(body),
            in_reply_to,
            "sent Matrix message"
        );
        Ok(())
    }

    pub async fn send_root_message(
        &self,
        room_id: &str,
        body: &str,
        txn_id: &str,
    ) -> Result<String> {
        let mut payload = message_payload(body, None);
        payload["m.mentions"] = json!({"user_ids": []});
        self.send_payload(room_id, txn_id, &payload).await
    }

    /// Replaces the content of `event_id` (an `m.replace` edit) without pinging anyone.
    pub async fn edit_message(
        &self,
        room_id: &str,
        event_id: &str,
        body: &str,
        txn_id: &str,
    ) -> Result<String> {
        self.send_payload(room_id, txn_id, &edit_payload(body, event_id)).await
    }

    pub async fn send_thread_message(
        &self,
        room_id: &str,
        body: &str,
        root_event_id: &str,
        in_reply_to: Option<&str>,
        mentions: &[String],
        txn_id: &str,
    ) -> Result<String> {
        self.send_payload(
            room_id,
            txn_id,
            &thread_message_payload(body, root_event_id, in_reply_to, mentions),
        )
        .await
    }

    async fn send_payload(
        &self,
        room_id: &str,
        txn_id: &str,
        payload: &serde_json::Value,
    ) -> Result<String> {
        let response: SendResponse = self
            .http
            .put(self.send_message_url(room_id, txn_id)?)
            .bearer_auth(&self.token)
            .json(payload)
            .send()
            .await?
            .error_for_status()
            .context("sending Matrix message")?
            .json()
            .await
            .context("decoding Matrix send response")?;
        Ok(response.event_id)
    }

    async fn reply_to_event(&self, room_id: &str, body: &str, event: &RoomEvent) -> Result<()> {
        if let Some(root) = event.thread_root() {
            let txn_id = match event.event_id.as_deref() {
                Some(id) => format!("command-{id}"),
                None => std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos()
                    .to_string(),
            };
            self.send_thread_message(room_id, body, root, event.event_id.as_deref(), &[], &txn_id)
                .await?;
            Ok(())
        } else {
            self.send_message(room_id, body, event.event_id.as_deref())
                .await
        }
    }

    async fn sync(&self, since: Option<&str>) -> Result<SyncResponse> {
        let url = self.sync_url(since)?;
        Ok(self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()
            .context("Matrix sync failed")?
            .json()
            .await?)
    }

    pub async fn resolve_room_id(&self, room: &str) -> Result<String> {
        match parse_room_target(room)? {
            RoomTarget::RoomId(room_id) => Ok(room_id),
            RoomTarget::RoomAlias(alias) => self.lookup_room_alias(&alias).await,
        }
    }

    fn send_message_url(&self, room_id: &str, txn_id: &str) -> Result<Url> {
        Ok(self.homeserver.join(&format!(
            "/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
            url_escape(room_id),
            url_escape(txn_id)
        ))?)
    }

    fn sync_url(&self, since: Option<&str>) -> Result<Url> {
        let mut url = self.homeserver.join("/_matrix/client/v3/sync")?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("timeout", "30000");
            query.append_pair("filter", r#"{"room":{"state":{"lazy_load_members":true}}}"#);
            if let Some(since) = since {
                query.append_pair("since", since);
            }
        }
        Ok(url)
    }

    fn room_alias_url(&self, alias: &str) -> Result<Url> {
        Ok(self.homeserver.join(&format!(
            "/_matrix/client/v3/directory/room/{}",
            url_escape(alias)
        ))?)
    }

    async fn lookup_room_alias(&self, alias: &str) -> Result<String> {
        let url = self.room_alias_url(alias)?;
        let response: RoomAliasResponse = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()
            .with_context(|| format!("resolving Matrix room alias {alias}"))?
            .json()
            .await
            .with_context(|| format!("decoding Matrix room alias response for {alias}"))?;
        Ok(response.room_id)
    }

    pub async fn fetch_all_room_events(
        &self,
        room_id: &str,
        event_types: Option<Vec<String>>,
    ) -> Result<Vec<RoomTimelineEvent>> {
        let mut events = Vec::new();
        let mut from: Option<String> = None;
        let mut pages = 0_u64;
        let filter = match event_types {
            Some(types) if !types.is_empty() => Some(serde_json::to_string(
                &serde_json::json!({ "types": types }),
            )?),
            _ => None,
        };

        loop {
            pages += 1;
            let page = self
                .fetch_room_messages(room_id, from.as_deref(), 250, "b", filter.as_deref())
                .await?;
            let page_events = page.chunk.len();
            events.extend(page.chunk.into_iter().map(RoomTimelineEvent::from));
            info!(
                pages,
                page_events,
                total_events = events.len(),
                "fetched Matrix history page"
            );

            let Some(next_from) = page.end else {
                break;
            };
            if from.as_deref() == Some(next_from.as_str()) {
                break;
            }
            from = Some(next_from);
        }

        events.sort_by_key(|event| event.origin_server_ts);
        Ok(events)
    }

    pub async fn fetch_all_room_messages(&self, room_id: &str) -> Result<Vec<HistoryMessage>> {
        Ok(self
            .fetch_all_room_events(room_id, Some(vec!["m.room.message".to_owned()]))
            .await?
            .into_iter()
            .filter_map(|event| {
                let body = event
                    .content
                    .get("body")
                    .and_then(serde_json::Value::as_str)?;
                Some(HistoryMessage {
                    sender: event.sender,
                    body: body.to_owned(),
                    origin_server_ts: event.origin_server_ts,
                })
            })
            .collect())
    }

    pub async fn download_mxc(&self, mxc_url: &str, destination: &Path) -> Result<()> {
        let url = authenticated_media_url(&self.homeserver, mxc_url)?;
        let response = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()
            .context("downloading Matrix media")?;
        let bytes = response.bytes().await.context("reading Matrix media")?;
        tokio::fs::write(destination, bytes)
            .await
            .with_context(|| format!("writing {}", destination.display()))?;
        Ok(())
    }

    pub fn homeserver(&self) -> &Url {
        &self.homeserver
    }

    async fn fetch_room_messages(
        &self,
        room_id: &str,
        from: Option<&str>,
        limit: u32,
        direction: &str,
        filter: Option<&str>,
    ) -> Result<MessagesResponse> {
        let url = self.messages_url(room_id, from, limit, direction, filter)?;
        Ok(self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()
            .with_context(|| format!("fetching Matrix history for room {room_id}"))?
            .json()
            .await?)
    }

    fn messages_url(
        &self,
        room_id: &str,
        from: Option<&str>,
        limit: u32,
        direction: &str,
        filter: Option<&str>,
    ) -> Result<Url> {
        let mut url = self.homeserver.join(&format!(
            "/_matrix/client/v3/rooms/{}/messages",
            url_escape(room_id)
        ))?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("dir", direction);
            query.append_pair("limit", &limit.to_string());
            if let Some(filter) = filter {
                query.append_pair("filter", filter);
            }
            if let Some(from) = from {
                query.append_pair("from", from);
            }
        }
        Ok(url)
    }
    async fn fetch_room_event(&self, room_id: &str, event_id: &str) -> Result<RoomEvent> {
        let url = self.homeserver.join(&format!(
            "/_matrix/client/v3/rooms/{}/event/{}", url_escape(room_id), url_escape(event_id),
        ))?;
        Ok(self.http.get(url).bearer_auth(&self.token).send().await?
            .error_for_status().context("fetching replied-to Matrix event")?.json().await?)
    }

    async fn is_moderator(&self, room_id: &str, user: &str) -> Result<bool> {
        let url = self.homeserver.join(&format!(
            "/_matrix/client/v3/rooms/{}/state/m.room.power_levels",
            url_escape(room_id),
        ))?;
        let levels: serde_json::Value = self.http.get(url).bearer_auth(&self.token).send().await?
            .error_for_status().context("fetching room power levels")?.json().await?;
        let level = levels["users"][user].as_i64()
            .or_else(|| levels["users_default"].as_i64())
            .unwrap_or(0);
        Ok(level >= MODERATOR_POWER_LEVEL)
    }

    /// Saves the media as `<address>.<ext>` in `poi_dir` and records who approved it.
    async fn record_poi(
        &self,
        store: &Mutex<OverrideStore>,
        poi_dir: &Path,
        room_id: &str,
        media: &PoiMedia<'_>,
        address: &str,
        moderator: &str,
    ) -> Result<()> {
        tokio::fs::create_dir_all(poi_dir).await
            .with_context(|| format!("creating {}", poi_dir.display()))?;
        let file = poi_dir.join(format!("{address}.{}", media.extension()));
        self.download_mxc(media.url, &file).await?;
        store.lock().map_err(|_| anyhow!("override store lock poisoned"))?
            .record_poi(room_id, media.event_id, address, moderator, &file.to_string_lossy())?;
        info!(address, moderator, event_id = media.event_id, file = %file.display(), "recorded proof of ink");
        Ok(())
    }

    /// Moderators record proof of ink: a ✅ reaction on a linked member's media, or
    /// `!poi <address>` in reply to any media. Returns true when the event was consumed.
    async fn process_poi(
        &self,
        room_id: &str,
        prefix: &str,
        store: &Mutex<OverrideStore>,
        poi_dir: &Path,
        event: &RoomEvent,
    ) -> Result<bool> {
        if let Some(target) = event.approval_target() {
            if !self.is_moderator(room_id, &event.sender).await? {
                return Ok(true);
            }
            let target = self.fetch_room_event(room_id, target).await?;
            let Some(media) = target.poi_media() else { return Ok(true) };
            let linked = store.lock().map_err(|_| anyhow!("override store lock poisoned"))?
                .address_for_matrix_handle(media.sender)?;
            match linked {
                Some(address) => self.record_poi(store, poi_dir, room_id, &media, &address, &event.sender).await?,
                None => info!(poster = media.sender, "approved media from an unlinked account; use !poi"),
            }
            return Ok(true);
        }
        let Some(command) = event.command_body().and_then(|body| body.strip_prefix(prefix)) else {
            return Ok(false);
        };
        let mut parts = command.split_whitespace();
        if parts.next() != Some("poi") {
            return Ok(false);
        }
        if !self.is_moderator(room_id, &event.sender).await? {
            return Ok(true);
        }
        let Some(account) = parts.next().and_then(crate::ss58::decode_account_id) else {
            return Ok(true);
        };
        let address = crate::ss58::encode_account_id(&account, 2);
        let replied = match event.reply_event_id() {
            Some(reply) => Some(self.fetch_room_event(room_id, reply).await?),
            None => None,
        };
        let Some(media) = replied.as_ref().and_then(RoomEvent::poi_media) else {
            self.reply_to_event(room_id, "Reply to an image or video.", event).await?;
            return Ok(true);
        };
        self.record_poi(store, poi_dir, room_id, &media, &address, &event.sender).await?;
        self.reply_to_event(room_id, &poi_recorded_message(&address), event).await?;
        Ok(true)
    }

    pub async fn run<C>(
        &self,
        room_id: &str,
        prefix: &str,
        society: Arc<Society<C>>,
        poi_dir: &Path,
        mut gate: CommandGate,
    ) -> Result<()>
    where
        C: ChainData + 'static,
    {
        let store = society.notification_store();
        let mut since = None;
        loop {
            match self.sync(since.as_deref()).await {
                Ok(sync) => {
                    let initial = since.is_none();
                    since = Some(sync.next_batch);
                    // Direct messages are ignored; only an invite to the Society room is accepted.
                    if sync.rooms.invite.contains_key(room_id)
                        && let Err(err) = self.join_room(room_id).await
                    {
                        error!(?err, "joining the Society room failed");
                    }
                    if initial {
                        continue;
                    }
                    if let Some(joined_room) = sync.rooms.join.get(room_id) {
                        for event in &joined_room.timeline.events {
                            if event.sender == self.user_id {
                                continue;
                            }
                            match gate.admit(prefix, event) {
                                Admission::Process => {}
                                Admission::Drop => continue,
                                Admission::Notice(notice) => {
                                    if let Err(err) = self.reply_to_event(room_id, notice, event).await {
                                        error!(?err, "failed to send slow-down notice");
                                    }
                                    continue;
                                }
                            }
                            match self.process_poi(room_id, prefix, &store, poi_dir, event).await {
                                Ok(true) => continue,
                                Ok(false) => {}
                                Err(err) => {
                                    error!(?err, "PoI processing failed");
                                    continue;
                                }
                            }
                            let Some(body) = event.command_body() else {
                                continue;
                            };
                            info!(
                                room_id,
                                sender = %event.sender,
                                message = body,
                                "received Matrix message"
                            );
                            match handle_command(
                                society.as_ref(),
                                prefix,
                                &event.sender,
                                body,
                                event.origin_server_ts,
                            )
                            .await
                            {
                                Ok(Some(response)) => {
                                    if let Err(err) =
                                        self.reply_to_event(room_id, &response, event).await
                                    {
                                        error!(?err, "failed to send Matrix response");
                                    }
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    error!(?err, "command failed");
                                    let _ = self.reply_to_event(room_id, COMMAND_FAILED, event).await;
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    error!(?err, "sync failed; retrying");
                    sleep(Duration::from_secs(5)).await;
                }
            }
            info!("Matrix sync cycle complete");
        }
    }
}

impl MatrixClient {
    async fn join_room(&self, room_id: &str) -> Result<()> {
        let url = self
            .homeserver
            .join(&format!("/_matrix/client/v3/rooms/{}/join", url_escape(room_id)))?;
        self.http.post(url).bearer_auth(&self.token).json(&json!({})).send().await?
            .error_for_status().with_context(|| format!("joining Matrix room {room_id}"))?;
        Ok(())
    }
}

fn url_escape(value: &str) -> String {
    value
        .bytes()
        .flat_map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                vec![byte as char]
            }
            _ => format!("%{byte:02X}").chars().collect(),
        })
        .collect()
}

fn parse_room_target(value: &str) -> Result<RoomTarget> {
    if value.starts_with('!') {
        return Ok(RoomTarget::RoomId(value.to_owned()));
    }
    if value.starts_with('#') {
        return Ok(RoomTarget::RoomAlias(value.to_owned()));
    }
    anyhow::bail!("MATRIX_ROOM must start with '!' for a room ID or '#' for a room alias");
}

fn message_payload(body: &str, in_reply_to: Option<&str>) -> serde_json::Value {
    let mut payload = json!({
        "msgtype": "m.text",
        "body": strip_markdown(body),
        "format": "org.matrix.custom.html",
        "formatted_body": markdown_to_html(body),
    });
    if let Some(event_id) = in_reply_to {
        payload["m.relates_to"] = json!({
            "m.in_reply_to": {
                "event_id": event_id,
            }
        });
    }
    payload
}

fn edit_payload(body: &str, event_id: &str) -> serde_json::Value {
    let content = json!({
        "msgtype": "m.text",
        "body": strip_markdown(body),
        "format": "org.matrix.custom.html",
        "formatted_body": markdown_to_html(body),
        "m.mentions": {},
    });
    let mut payload = content.clone();
    payload["body"] = json!(format!("* {}", content["body"].as_str().unwrap_or_default()));
    payload["formatted_body"] =
        json!(format!("* {}", content["formatted_body"].as_str().unwrap_or_default()));
    payload["m.new_content"] = content;
    payload["m.relates_to"] = json!({"rel_type": "m.replace", "event_id": event_id});
    payload
}

fn thread_message_payload(
    body: &str,
    root_event_id: &str,
    in_reply_to: Option<&str>,
    mentions: &[String],
) -> serde_json::Value {
    let mut payload = json!({
        "msgtype": "m.text",
        "body": strip_markdown(body),
        "format": "org.matrix.custom.html",
        "formatted_body": markdown_to_html_with_mentions(body, mentions),
        "m.mentions": {"user_ids": mentions},
    });
    payload["m.relates_to"] = json!({
        "rel_type": "m.thread",
        "event_id": root_event_id,
        "is_falling_back": in_reply_to.is_none(),
        "m.in_reply_to": {"event_id": in_reply_to.unwrap_or(root_event_id)},
    });
    payload
}

fn html_text_with_mentions(text: &str, mentions: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if let Some(user) = mentions
            .iter()
            .filter(|user| !user.is_empty() && text[index..].starts_with(user.as_str()))
            .max_by_key(|user| user.len())
        {
            out.push_str("<a href=\"https://matrix.to/#/");
            out.push_str(&url_escape(user));
            out.push_str("\">");
            out.push_str(&escape_html(user));
            out.push_str("</a>");
            index += user.len();
        } else {
            let ch = text[index..].chars().next().expect("valid utf-8");
            let mut bytes = [0; 4];
            out.push_str(&escape_html(ch.encode_utf8(&mut bytes)));
            index += ch.len_utf8();
        }
    }
    out
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            ch => out.push(ch),
        }
    }
    out
}

fn read_until_delimiter(input: &str, start: usize, delimiter: &str) -> Option<(String, usize)> {
    let end = input[start..].find(delimiter)? + start;
    Some((input[start..end].to_owned(), end + delimiter.len()))
}

fn markdown_to_html(input: &str) -> String {
    markdown_to_html_with_mentions(input, &[])
}

fn markdown_to_html_with_mentions(input: &str, mentions: &[String]) -> String {
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if let Some(user) = mentions
            .iter()
            .filter(|user| !user.is_empty() && input[index..].starts_with(user.as_str()))
            .max_by_key(|user| user.len())
        {
            out.push_str(&html_text_with_mentions(user, mentions));
            index += user.len();
            continue;
        }
        if input[index..].starts_with("**")
            && let Some((content, next)) = read_until_delimiter(input, index + 2, "**")
        {
            out.push_str("<strong>");
            out.push_str(&html_text_with_mentions(&content, mentions));
            out.push_str("</strong>");
            index = next;
            continue;
        }
        if input.as_bytes()[index] == b'`'
            && let Some((content, next)) = read_until_delimiter(input, index + 1, "`")
        {
            out.push_str("<code>");
            out.push_str(&html_text_with_mentions(&content, mentions));
            out.push_str("</code>");
            index = next;
            continue;
        }
        if input.as_bytes()[index] == b'\n' {
            out.push_str("<br/>");
            index += 1;
            continue;
        }
        let ch = input[index..].chars().next().expect("valid utf-8");
        out.push_str(&escape_html(ch.to_string().as_str()));
        index += ch.len_utf8();
    }
    out
}

fn strip_markdown(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index..].starts_with("**")
            && let Some((content, next)) = read_until_delimiter(input, index + 2, "**")
        {
            out.push_str(&content);
            index = next;
            continue;
        }
        if input.as_bytes()[index] == b'`'
            && let Some((content, next)) = read_until_delimiter(input, index + 1, "`")
        {
            out.push_str(&content);
            index = next;
            continue;
        }
        let ch = input[index..].chars().next().expect("valid utf-8");
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

#[derive(Debug, Clone)]
pub struct RoomTimelineEvent {
    pub event_id: String,
    pub sender: String,
    pub event_type: String,
    pub origin_server_ts: u64,
    pub content: serde_json::Value,
}

fn mxc_parts(mxc_url: &str) -> Result<(&str, &str)> {
    mxc_url
        .strip_prefix("mxc://")
        .and_then(|rest| rest.split_once('/'))
        .with_context(|| format!("invalid mxc url {mxc_url}"))
}

/// Public (unauthenticated) download link, kept for archive output.
pub fn mxc_http_url(homeserver: &Url, mxc_url: &str) -> Result<Url> {
    let (server, media_id) = mxc_parts(mxc_url)?;
    Ok(homeserver.join(&format!(
        "/_matrix/media/v3/download/{}/{}",
        url_escape(server),
        url_escape(media_id)
    ))?)
}

/// Authenticated download (Matrix 1.11), required for media uploaded since 2024 on matrix.org.
fn authenticated_media_url(homeserver: &Url, mxc_url: &str) -> Result<Url> {
    let (server, media_id) = mxc_parts(mxc_url)?;
    Ok(homeserver.join(&format!(
        "/_matrix/client/v1/media/download/{}/{}",
        url_escape(server),
        url_escape(media_id)
    ))?)
}

#[derive(Debug, Deserialize)]
struct MessagesResponse {
    chunk: Vec<RoomTimelineEventRaw>,
    #[serde(default, rename = "start")]
    _start: String,
    end: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RoomTimelineEventRaw {
    event_id: String,
    sender: String,
    #[serde(rename = "type")]
    event_type: String,
    #[serde(default)]
    origin_server_ts: u64,
    #[serde(default)]
    content: serde_json::Value,
}

impl From<RoomTimelineEventRaw> for RoomTimelineEvent {
    fn from(value: RoomTimelineEventRaw) -> Self {
        Self {
            event_id: value.event_id,
            sender: value.sender,
            event_type: value.event_type,
            origin_server_ts: value.origin_server_ts,
            content: value.content,
        }
    }
}

#[derive(Debug, Deserialize)]
struct SyncResponse {
    next_batch: String,
    #[serde(default)]
    rooms: Rooms,
}

#[derive(Debug, Deserialize)]
struct SendResponse {
    event_id: String,
}

#[derive(Debug, Deserialize)]
struct RoomAliasResponse {
    room_id: String,
}

#[derive(Debug, Default, Deserialize)]
struct Rooms {
    #[serde(default)]
    join: HashMap<String, JoinedRoom>,
    #[serde(default)]
    invite: HashMap<String, serde::de::IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct JoinedRoom {
    timeline: Timeline,
}

#[derive(Debug, Deserialize)]
struct Timeline {
    #[serde(default)]
    events: Vec<RoomEvent>,
}

#[derive(Debug, Deserialize)]
struct RoomEvent {
    #[serde(default, rename = "type")]
    event_type: String,
    #[serde(default)]
    unsigned: serde_json::Value,
    #[serde(default)]
    event_id: Option<String>,
    sender: String,
    #[serde(default)]
    origin_server_ts: Option<u64>,
    #[serde(default)]
    content: MessageContent,
}

#[derive(Debug, Default, Deserialize)]
struct MessageContent {
    msgtype: Option<String>,
    url: Option<String>,
    body: Option<String>,
    info: Option<MediaInfo>,
    #[serde(rename = "m.relates_to")]
    relates_to: Option<MessageRelation>,
    #[serde(rename = "m.new_content")]
    new_content: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
struct MediaInfo {
    mimetype: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessageRelation {
    rel_type: Option<String>,
    event_id: Option<String>,
    key: Option<String>,
    #[serde(rename = "m.in_reply_to")]
    in_reply_to: Option<ReplyRelation>,
}

#[derive(Debug, Deserialize)]
struct ReplyRelation {
    event_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PoiMedia<'a> {
    pub event_id: &'a str,
    pub sender: &'a str,
    pub url: &'a str,
    mimetype: Option<&'a str>,
    body: Option<&'a str>,
    video: bool,
}

impl PoiMedia<'_> {
    /// File extension from the MIME type, then the file name, then the media kind.
    fn extension(&self) -> &str {
        let from_mime = self.mimetype.and_then(|mime| match mime {
            "image/jpeg" => Some("jpg"),
            "image/png" => Some("png"),
            "image/gif" => Some("gif"),
            "image/webp" => Some("webp"),
            "image/heic" => Some("heic"),
            "video/mp4" => Some("mp4"),
            "video/quicktime" => Some("mov"),
            "video/webm" => Some("webm"),
            _ => None,
        });
        let from_name = || {
            let (_, extension) = self.body?.rsplit_once('.')?;
            (!extension.is_empty() && extension.len() <= 5 && extension.chars().all(|c| c.is_ascii_alphanumeric()))
                .then_some(extension)
        };
        from_mime
            .or_else(from_name)
            .unwrap_or(if self.video { "mp4" } else { "jpg" })
    }
}

impl RoomEvent {
    fn command_body(&self) -> Option<&str> {
        if self.event_type != "m.room.message"
            || self.unsigned.get("redacted_because").is_some()
            || self.content.new_content.is_some()
            || self
                .content
                .relates_to
                .as_ref()
                .is_some_and(|relation| relation.rel_type.as_deref() == Some("m.replace"))
        {
            return None;
        }
        let body = self.content.body.as_deref()?;
        if self.reply_event_id().is_some() && body.starts_with("> ") {
            body.split_once("\n\n").map(|(_, command)| command)
        } else {
            Some(body)
        }
    }

    fn thread_root(&self) -> Option<&str> {
        let relation = self.content.relates_to.as_ref()?;
        (relation.rel_type.as_deref() == Some("m.thread"))
            .then_some(relation.event_id.as_deref())
            .flatten()
    }

    fn reply_event_id(&self) -> Option<&str> {
        self.content.relates_to.as_ref()?.in_reply_to.as_ref().map(|reply| reply.event_id.as_str())
    }

    /// Original (unedited, unredacted) image or video with Matrix-hosted content.
    fn poi_media(&self) -> Option<PoiMedia<'_>> {
        self.command_body()?;
        let video = match self.content.msgtype.as_deref() {
            Some("m.image") => false,
            Some("m.video") => true,
            _ => return None,
        };
        let url = self.content.url.as_deref().filter(|url| url.starts_with("mxc://"))?;
        Some(PoiMedia {
            event_id: self.event_id.as_deref()?,
            sender: &self.sender,
            url,
            mimetype: self.content.info.as_ref().and_then(|info| info.mimetype.as_deref()),
            body: self.content.body.as_deref(),
            video,
        })
    }

    /// The event a ✅ reaction approves.
    fn approval_target(&self) -> Option<&str> {
        if self.event_type != "m.reaction" || self.unsigned.get("redacted_because").is_some() {
            return None;
        }
        let relation = self.content.relates_to.as_ref()?;
        (relation.rel_type.as_deref() == Some("m.annotation")
            && relation.key.as_deref().is_some_and(|key| key.trim_end_matches('\u{fe0f}') == "✅"))
            .then_some(relation.event_id.as_deref())
            .flatten()
    }
}

#[cfg(test)]
mod poi_tests {
    use super::*;
    use crate::notifications::tests::mock_matrix;

    const ADDRESS: &str = "FUfBKr2pDxKrxmExGp4hjU6St4BDgffzKcyAqv6pruGnez1";
    const POWER: &str = r#"{"users":{"@mod:test":50,"@admin:test":100},"users_default":0}"#;
    const MEDIA: &str = r#"{"type":"m.room.message","event_id":"$media","sender":"@member:test","content":{"body":"ink.png","msgtype":"m.image","url":"mxc://test/photo","info":{"mimetype":"image/png"}}}"#;

    fn event(value: serde_json::Value) -> RoomEvent {
        serde_json::from_value(value).unwrap()
    }

    fn reaction(sender: &str, key: &str) -> RoomEvent {
        event(json!({"type": "m.reaction", "event_id": "$r", "sender": sender,
            "content": {"m.relates_to": {"rel_type": "m.annotation", "event_id": "$media", "key": key}}}))
    }

    fn command(sender: &str, body: &str, reply: Option<&str>) -> RoomEvent {
        let mut content = json!({"msgtype": "m.text", "body": body});
        if let Some(reply) = reply {
            content["m.relates_to"] = json!({"m.in_reply_to": {"event_id": reply}});
        }
        event(json!({"type": "m.room.message", "event_id": "$cmd", "sender": sender, "content": content}))
    }

    fn store() -> Mutex<OverrideStore> {
        Mutex::new(OverrideStore::open(":memory:").unwrap())
    }

    #[test]
    fn only_original_images_and_videos_are_media() {
        let media = |msgtype: &str| {
            event(json!({"type": "m.room.message", "event_id": "$media", "sender": "@m:test",
                "content": {"msgtype": msgtype, "body": "ink", "url": "mxc://test/photo"}}))
        };
        assert_eq!(media("m.image").poi_media().unwrap().extension(), "jpg");
        assert_eq!(media("m.video").poi_media().unwrap().extension(), "mp4");
        for msgtype in ["m.file", "m.audio", "m.text"] {
            assert!(media(msgtype).poi_media().is_none());
        }
        let parsed: RoomEvent = serde_json::from_str(MEDIA).unwrap();
        assert_eq!(parsed.poi_media().unwrap().extension(), "png");
        let mut edited: serde_json::Value = serde_json::from_str(MEDIA).unwrap();
        edited["content"]["m.new_content"] = json!({});
        assert!(event(edited).poi_media().is_none());
        let mut external: serde_json::Value = serde_json::from_str(MEDIA).unwrap();
        external["content"]["url"] = json!("https://example.org/ink.png");
        assert!(event(external).poi_media().is_none());
    }

    #[test]
    fn only_check_mark_annotations_approve() {
        assert_eq!(reaction("@mod:test", "✅").approval_target(), Some("$media"));
        assert_eq!(reaction("@mod:test", "✅\u{fe0f}").approval_target(), Some("$media"));
        assert_eq!(reaction("@mod:test", "👍").approval_target(), None);
        assert_eq!(command("@mod:test", "✅", None).approval_target(), None);
    }

    #[tokio::test]
    async fn moderator_reaction_records_the_posters_linked_address() {
        let (matrix, requests) = mock_matrix(vec![(200, POWER), (200, MEDIA), (200, "png-bytes")]);
        let store = store();
        store.lock().unwrap().link_address(ADDRESS, "@member:test").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let consumed = matrix
            .process_poi("!room:test", "!", &store, dir.path(), &reaction("@mod:test", "✅"))
            .await
            .unwrap();
        assert!(consumed);
        let file = dir.path().join(format!("{ADDRESS}.png"));
        assert_eq!(std::fs::read(&file).unwrap(), b"png-bytes");
        assert_eq!(
            store.lock().unwrap().poi_records(ADDRESS).unwrap(),
            vec![("$media".to_owned(), file.to_string_lossy().into_owned())]
        );
        let lines: Vec<String> = (0..3).map(|_| requests.recv_timeout(Duration::from_secs(5)).unwrap().0).collect();
        assert!(lines[0].starts_with("GET /_matrix/client/v3/rooms/%21room%3Atest/state/m.room.power_levels "));
        assert!(lines[1].starts_with("GET /_matrix/client/v3/rooms/%21room%3Atest/event/%24media "));
        assert!(lines[2].starts_with("GET /_matrix/client/v1/media/download/test/photo "));
        assert!(requests.try_recv().is_err(), "a reaction gets no reply");
    }

    #[tokio::test]
    async fn non_moderators_are_ignored_silently() {
        let (matrix, requests) = mock_matrix(vec![(200, POWER), (200, POWER)]);
        let store = store();
        let dir = tempfile::tempdir().unwrap();
        for event in [reaction("@member:test", "✅"), command("@member:test", &format!("!poi {ADDRESS}"), Some("$media"))] {
            assert!(matrix.process_poi("!room:test", "!", &store, dir.path(), &event).await.unwrap());
            requests.recv_timeout(Duration::from_secs(5)).unwrap();
        }
        assert!(requests.try_recv().is_err());
        assert!(store.lock().unwrap().poi_records(ADDRESS).unwrap().is_empty());
    }

    #[tokio::test]
    async fn moderator_command_records_media_for_any_address() {
        let (matrix, requests) = mock_matrix(vec![
            (200, POWER),
            (200, MEDIA),
            (200, "bytes"),
            (200, r#"{"event_id":"$reply"}"#),
        ]);
        let store = store();
        let dir = tempfile::tempdir().unwrap();
        let event = command("@admin:test", &format!("> <@member:test> ink\n\n!poi {ADDRESS}"), Some("$media"));
        assert!(matrix.process_poi("!room:test", "!", &store, dir.path(), &event).await.unwrap());
        let mut sent: Vec<_> = (0..4).map(|_| requests.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
        let reply = sent.pop().unwrap();
        assert_eq!(reply.1["body"], format!("{ADDRESS}: Proof of ink media recorded for this address"));
        assert_eq!(store.lock().unwrap().poi_records(ADDRESS).unwrap().len(), 1);
    }

    #[tokio::test]
    async fn moderator_command_without_media_asks_for_a_reply() {
        let (matrix, requests) = mock_matrix(vec![(200, POWER), (200, r#"{"event_id":"$reply"}"#)]);
        let store = store();
        let dir = tempfile::tempdir().unwrap();
        let event = command("@mod:test", &format!("!poi {ADDRESS}"), None);
        assert!(matrix.process_poi("!room:test", "!", &store, dir.path(), &event).await.unwrap());
        requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let reply = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(reply.1["body"], "Reply to an image or video.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sends_root_and_thread_with_server_event_ids() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for event_id in ["$server-root", "$server-thread"] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                let mut length = None;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        length = Some(value.trim().parse::<usize>().unwrap());
                    }
                }
                let mut bytes = vec![0; length.unwrap()];
                reader.read_exact(&mut bytes).unwrap();
                let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                requests.push((request_line, payload));
                drop(reader);
                let body = json!({"event_id": event_id}).to_string();
                write!(stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(), body,
                ).unwrap();
            }
            requests
        });
        let client = MatrixClient::new(
            &format!("http://{address}"),
            "test-token".into(),
            "@bot:test".into(),
        )
        .unwrap();
        let root = client
            .send_root_message("!room:test", "Weekly", "week/1?#")
            .await
            .unwrap();
        assert_eq!(root, "$server-root");
        let sent = client
            .send_thread_message(
                "!room:test",
                "Hello `@alice:test`",
                &root,
                None,
                &["@alice:test".into()],
                "event/2?#",
            )
            .await
            .unwrap();
        assert_eq!(sent, "$server-thread");
        let requests = server.join().unwrap();
        assert_eq!(
            requests[0].0,
            "PUT /_matrix/client/v3/rooms/%21room%3Atest/send/m.room.message/week%2F1%3F%23 HTTP/1.1\r\n"
        );
        assert_eq!(
            requests[1].0,
            "PUT /_matrix/client/v3/rooms/%21room%3Atest/send/m.room.message/event%2F2%3F%23 HTTP/1.1\r\n"
        );
        assert!(requests[0].1.get("m.relates_to").is_none());
        assert_eq!(requests[0].1["m.mentions"]["user_ids"], json!([]));
        assert_eq!(
            requests[1].1["m.relates_to"],
            json!({
                "rel_type": "m.thread",
                "event_id": "$server-root",
                "is_falling_back": true,
                "m.in_reply_to": {"event_id": "$server-root"},
            })
        );
        assert_eq!(
            requests[1].1["m.mentions"]["user_ids"],
            json!(["@alice:test"])
        );
        assert_eq!(
            requests[1].1["formatted_body"],
            "Hello <code><a href=\"https://matrix.to/#/%40alice%3Atest\">@alice:test</a></code>"
        );
    }

    #[test]
    fn thread_replies_preserve_root_without_fallback_flag() {
        let payload = thread_message_payload("Pong!", "$root", Some("$command"), &[]);
        assert_eq!(
            payload["m.relates_to"],
            json!({
                "rel_type": "m.thread",
                "event_id": "$root",
                "is_falling_back": false,
                "m.in_reply_to": {"event_id": "$command"},
            })
        );
        assert_eq!(payload["m.mentions"]["user_ids"], json!([]));
    }

    #[test]
    fn mentions_are_explicit_and_html_safe() {
        let user = "@alice:<>&\"/test".to_owned();
        let body = format!("**Alert** `{user}` <script> @other:test");
        let payload = thread_message_payload(&body, "$root", None, std::slice::from_ref(&user));
        assert_eq!(payload["m.mentions"]["user_ids"], json!([user]));
        assert_eq!(
            payload["formatted_body"],
            "<strong>Alert</strong> <code><a href=\"https://matrix.to/#/%40alice%3A%3C%3E%26%22%2Ftest\">@alice:&lt;&gt;&amp;&quot;/test</a></code> &lt;script&gt; @other:test"
        );
        assert_eq!(
            thread_message_payload("@other:test", "$root", None, &[])["formatted_body"],
            "@other:test"
        );
    }

    #[test]
    fn ignores_non_messages_edits_and_redactions() {
        let original = json!({
            "type": "m.room.message",
            "sender": "@alice:test",
            "content": {
                "body": "!poi",
                "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"},
            },
        });
        let event: RoomEvent = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(event.command_body(), Some("!poi"));
        assert_eq!(event.thread_root(), Some("$root"));
        for event_type in ["m.room.redaction", "m.reaction", "m.room.member", ""] {
            let mut value = original.clone();
            value["type"] = json!(event_type);
            let event: RoomEvent = serde_json::from_value(value).unwrap();
            assert_eq!(event.command_body(), None);
        }
        let mut edit = original.clone();
        edit["content"]["m.relates_to"]["rel_type"] = json!("m.replace");
        let event: RoomEvent = serde_json::from_value(edit).unwrap();
        assert_eq!(event.command_body(), None);
        let mut replacement = original.clone();
        replacement["content"]["m.new_content"] = json!({"body": "!poi"});
        let event: RoomEvent = serde_json::from_value(replacement).unwrap();
        assert_eq!(event.command_body(), None);
        let mut redacted = original;
        redacted["unsigned"] = json!({"redacted_because": {}});
        let event: RoomEvent = serde_json::from_value(redacted).unwrap();
        assert_eq!(event.command_body(), None);
    }

    #[test]
    fn escapes_matrix_path_segments() {
        assert_eq!(url_escape("abcXYZ-_.~"), "abcXYZ-_.~");
        assert_eq!(url_escape("!room:e2e.local"), "%21room%3Ae2e.local");
        assert_eq!(url_escape("space here"), "space%20here");
    }

    #[test]
    fn parses_room_ids_and_aliases() {
        assert_eq!(
            parse_room_target("!room:e2e.local").unwrap(),
            RoomTarget::RoomId("!room:e2e.local".to_owned())
        );
        assert_eq!(
            parse_room_target("#room:e2e.local").unwrap(),
            RoomTarget::RoomAlias("#room:e2e.local".to_owned())
        );
    }

    #[test]
    fn rejects_invalid_room_target() {
        assert!(
            parse_room_target("room:e2e.local")
                .unwrap_err()
                .to_string()
                .contains("MATRIX_ROOM")
        );
    }

    #[tokio::test]
    async fn returns_room_id_targets_without_lookup() {
        let client = MatrixClient::new(
            "https://matrix.example.org",
            "token".to_owned(),
            "@bot:e2e.local".to_owned(),
        )
        .unwrap();
        let room_id = client.resolve_room_id("!room:e2e.local").await.unwrap();
        assert_eq!(room_id, "!room:e2e.local");
    }

    #[test]
    fn builds_room_alias_lookup_url() {
        let client = MatrixClient::new(
            "https://matrix.example.org",
            "token".to_owned(),
            "@bot:e2e.local".to_owned(),
        )
        .unwrap();
        let url = client.room_alias_url("#society:e2e.local").unwrap();
        assert_eq!(
            url.as_str(),
            "https://matrix.example.org/_matrix/client/v3/directory/room/%23society%3Ae2e.local"
        );
    }

    #[test]
    fn deserializes_sync_response_with_defaults() {
        let response: SyncResponse = serde_json::from_value(serde_json::json!({
            "next_batch": "s1",
            "rooms": {
                "join": {
                    "!room:e2e.local": {
                        "timeline": {
                            "events": [
                                {
                                    "sender": "@user:e2e.local",
                                    "origin_server_ts": 123,
                                    "content": {"body": "!ping"}
                                },
                                {
                                    "sender": "@empty:e2e.local",
                                    "content": {}
                                }
                            ]
                        }
                    }
                }
            }
        }))
        .unwrap();

        let room = response.rooms.join.get("!room:e2e.local").unwrap();
        assert_eq!(response.next_batch, "s1");
        assert_eq!(room.timeline.events.len(), 2);
        assert_eq!(
            room.timeline.events[0].content.body.as_deref(),
            Some("!ping")
        );
        assert_eq!(room.timeline.events[1].origin_server_ts, None);
    }

    #[test]
    fn builds_matrix_urls_and_payloads() {
        let client = MatrixClient::new(
            "https://matrix.example",
            "token".to_owned(),
            "@bot:e2e.local".to_owned(),
        )
        .unwrap();

        assert_eq!(
            client
                .send_message_url("!room:e2e.local", "txn-1")
                .unwrap()
                .as_str(),
            "https://matrix.example/_matrix/client/v3/rooms/%21room%3Ae2e.local/send/m.room.message/txn-1"
        );
        assert_eq!(
            message_payload("hello", None),
            serde_json::json!({
                "msgtype": "m.text",
                "body": "hello",
                "format": "org.matrix.custom.html",
                "formatted_body": "hello",
            })
        );
        let payload = message_payload("**Head:** `alice`\n· item", None);
        assert_eq!(payload["body"], "Head: alice\n· item");
        assert_eq!(
            payload["formatted_body"],
            "<strong>Head:</strong> <code>alice</code><br/>· item"
        );
        assert_eq!(
            message_payload("Pong!", Some("$event123")),
            serde_json::json!({
                "msgtype": "m.text",
                "body": "Pong!",
                "format": "org.matrix.custom.html",
                "formatted_body": "Pong!",
                "m.relates_to": {
                    "m.in_reply_to": {
                        "event_id": "$event123",
                    }
                },
            })
        );
    }

    #[test]
    fn builds_mxc_download_urls() {
        let homeserver = Url::parse("https://matrix.example.org").unwrap();
        let url = mxc_http_url(&homeserver, "mxc://parity.io/abc123").unwrap();
        assert_eq!(
            url.as_str(),
            "https://matrix.example.org/_matrix/media/v3/download/parity.io/abc123"
        );
    }

    #[test]
    fn escapes_html_in_matrix_messages() {
        let payload = message_payload("**Alert** `<script>`", None);
        assert_eq!(
            payload["formatted_body"],
            "<strong>Alert</strong> <code>&lt;script&gt;</code>"
        );
    }
}
