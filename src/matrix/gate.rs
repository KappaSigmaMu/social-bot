//! Rate-limit admission for commands in the Society room.

use super::RoomEvent;
use crate::ratelimit::{Clock, Limits, RateLimiter, Verdict};
use std::sync::Arc;
use tracing::info;

pub(super) const SLOW_DOWN: &str = "You're sending commands too quickly, so I'm ignoring some of them. Please wait a minute and try again.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Admission {
    Process,
    Drop,
    Notice(&'static str),
}

pub struct CommandGate {
    limiter: RateLimiter,
    room_id: String,
    max_len: usize,
}

impl CommandGate {
    pub fn new(limits: Limits, room_id: String, clock: Arc<dyn Clock>) -> Self {
        Self {
            limiter: RateLimiter::new(Some(limits.room), limits.sender, limits.global, limits.notice_window, clock),
            room_id,
            max_len: limits.max_message_len,
        }
    }

    /// Only prefixed commands spend tokens; chatter, media and reactions pass.
    pub(super) fn admit(&mut self, prefix: &str, event: &RoomEvent) -> Admission {
        let Some(body) = event.command_body().filter(|body| body.starts_with(prefix)) else {
            return Admission::Process;
        };
        if body.len() > self.max_len {
            return Admission::Drop;
        }
        match self.limiter.check(Some(&self.room_id), &event.sender) {
            Verdict::Allowed => Admission::Process,
            Verdict::Limited { layer, notify } => {
                info!(room_id = %self.room_id, sender = %event.sender, ?layer, "rate limited command");
                if notify { Admission::Notice(SLOW_DOWN) } else { Admission::Drop }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ratelimit::BucketSpec;
    use crate::ratelimit::tests::ManualClock;
    use std::time::Duration;

    #[test]
    fn commands_are_limited_and_chatter_is_not() {
        let limits = Limits { sender: BucketSpec { burst: 2, refill: Duration::from_secs(60) }, ..Limits::default() };
        let mut gate = CommandGate::new(limits, "!main:test".into(), ManualClock::new());
        let event = |body: &str| {
            serde_json::from_value::<RoomEvent>(serde_json::json!({
                "type": "m.room.message", "event_id": "$m", "sender": "@alice:test",
                "content": {"msgtype": "m.text", "body": body}
            }))
            .unwrap()
        };
        assert_eq!(gate.admit("!", &event("just chatting")), Admission::Process);
        assert_eq!(gate.admit("!", &event("!ping")), Admission::Process);
        assert_eq!(gate.admit("!", &event("!ping")), Admission::Process);
        assert_eq!(gate.admit("!", &event("!ping")), Admission::Notice(SLOW_DOWN));
        assert_eq!(gate.admit("!", &event("!ping")), Admission::Drop);
        assert_eq!(gate.admit("!", &event("chatter is never limited")), Admission::Process);
        assert_eq!(gate.admit("!", &event(&format!("!info {}", "x".repeat(2_000)))), Admission::Drop);
    }
}
