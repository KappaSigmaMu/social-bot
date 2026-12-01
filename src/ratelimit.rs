//! In-memory token buckets guarding every inbound surface of the bot.
//!
//! A request passes only when its room bucket (if any), its sender bucket and
//! the global bucket all hold a token. Tokens are consumed only when every
//! layer agrees, so a request rejected by one layer does not drain the others.

use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Upper bound on tracked keys per layer (and on remembered notices).
const MAX_TRACKED_KEYS: usize = 10_000;
/// How often idle entries are swept, in clock time.
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);

pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// `burst` tokens at most, one token regained every `refill`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BucketSpec {
    pub burst: u32,
    pub refill: Duration,
}

impl BucketSpec {
    const fn new(burst: u32, refill_secs: u64) -> Self {
        Self { burst, refill: Duration::from_secs(refill_secs) }
    }

    fn time_to_full(&self) -> Duration {
        self.refill * self.burst
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub room: BucketSpec,
    pub sender: BucketSpec,
    pub global: BucketSpec,
    pub invite_sender: BucketSpec,
    pub invite_global: BucketSpec,
    pub notice_window: Duration,
    pub max_dm_rooms: usize,
    pub max_message_len: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            room: BucketSpec::new(10, 3),
            sender: BucketSpec::new(5, 6),
            global: BucketSpec::new(30, 1),
            invite_sender: BucketSpec::new(2, 1_200),
            invite_global: BucketSpec::new(10, 180),
            notice_window: Duration::from_secs(60),
            max_dm_rooms: 500,
            max_message_len: 1_000,
        }
    }
}

impl Limits {
    pub fn from_env() -> Result<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let number = |name: &str, default: u64| -> Result<u64> {
            let Some(value) = lookup(name) else { return Ok(default) };
            let parsed: u64 = value.trim().parse().with_context(|| format!("{name} must be a positive integer"))?;
            if parsed == 0 {
                bail!("{name} must be a positive integer");
            }
            Ok(parsed)
        };
        let bucket = |prefix: &str, default: BucketSpec| -> Result<BucketSpec> {
            let burst = number(&format!("{prefix}_BURST"), default.burst.into())?;
            Ok(BucketSpec {
                burst: u32::try_from(burst).with_context(|| format!("{prefix}_BURST is too large"))?,
                refill: Duration::from_secs(number(&format!("{prefix}_REFILL_SECS"), default.refill.as_secs())?),
            })
        };
        let default = Self::default();
        Ok(Self {
            room: bucket("RATE_LIMIT_ROOM", default.room)?,
            sender: bucket("RATE_LIMIT_SENDER", default.sender)?,
            global: bucket("RATE_LIMIT_GLOBAL", default.global)?,
            invite_sender: bucket("RATE_LIMIT_INVITE_SENDER", default.invite_sender)?,
            invite_global: bucket("RATE_LIMIT_INVITE_GLOBAL", default.invite_global)?,
            notice_window: Duration::from_secs(number("RATE_LIMIT_NOTICE_WINDOW_SECS", default.notice_window.as_secs())?),
            max_dm_rooms: number("DM_MAX_ROOMS", default.max_dm_rooms as u64)? as usize,
            max_message_len: number("DM_MAX_MESSAGE_LEN", default.max_message_len as u64)? as usize,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitLayer {
    Room,
    Sender,
    Global,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// `notify` is true at most once per sender per notice window.
    Limited { layer: LimitLayer, notify: bool },
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl Bucket {
    fn full(spec: BucketSpec, now: Instant) -> Self {
        Self { tokens: spec.burst.into(), updated: now }
    }

    fn refill(&mut self, spec: BucketSpec, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).as_secs_f64();
        self.tokens = (self.tokens + elapsed / spec.refill.as_secs_f64()).min(spec.burst.into());
        self.updated = now;
    }

    fn is_idle(&self, spec: BucketSpec, now: Instant) -> bool {
        now.saturating_duration_since(self.updated) >= spec.time_to_full()
    }
}

struct Layer {
    spec: BucketSpec,
    buckets: HashMap<String, Bucket>,
}

impl Layer {
    fn new(spec: BucketSpec) -> Self {
        Self { spec, buckets: HashMap::new() }
    }

    /// Whether `key` holds a token; unknown keys need a free slot to be admitted.
    fn has_token(&mut self, key: &str, now: Instant) -> bool {
        match self.buckets.get_mut(key) {
            Some(bucket) => {
                bucket.refill(self.spec, now);
                bucket.tokens >= 1.0
            }
            None => {
                if self.buckets.len() >= MAX_TRACKED_KEYS {
                    self.prune(now);
                }
                self.buckets.len() < MAX_TRACKED_KEYS
            }
        }
    }

    fn consume(&mut self, key: &str, now: Instant) {
        match self.buckets.get_mut(key) {
            Some(bucket) => bucket.tokens -= 1.0,
            None => {
                let mut bucket = Bucket::full(self.spec, now);
                bucket.tokens -= 1.0;
                self.buckets.insert(key.to_owned(), bucket);
            }
        }
    }

    /// Full buckets carry no information: dropping them is equivalent to keeping them.
    fn prune(&mut self, now: Instant) {
        let spec = self.spec;
        self.buckets.retain(|_, bucket| !bucket.is_idle(spec, now));
    }
}

pub struct RateLimiter {
    room: Option<Layer>,
    sender: Layer,
    global_spec: BucketSpec,
    global: Bucket,
    notices: HashMap<String, Instant>,
    notice_window: Duration,
    last_prune: Instant,
    clock: Arc<dyn Clock>,
}

impl RateLimiter {
    pub fn new(
        room: Option<BucketSpec>,
        sender: BucketSpec,
        global: BucketSpec,
        notice_window: Duration,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let now = clock.now();
        Self {
            room: room.map(Layer::new),
            sender: Layer::new(sender),
            global_spec: global,
            global: Bucket::full(global, now),
            notices: HashMap::new(),
            notice_window,
            last_prune: now,
            clock,
        }
    }

    pub fn check(&mut self, room: Option<&str>, sender: &str) -> Verdict {
        let now = self.clock.now();
        if now.saturating_duration_since(self.last_prune) >= PRUNE_INTERVAL {
            self.prune(now);
        }
        self.global.refill(self.global_spec, now);
        let mut room = room.zip(self.room.as_mut());
        let tripped = if room.as_mut().is_some_and(|(key, layer)| !layer.has_token(key, now)) {
            Some(LimitLayer::Room)
        } else if !self.sender.has_token(sender, now) {
            Some(LimitLayer::Sender)
        } else if self.global.tokens < 1.0 {
            Some(LimitLayer::Global)
        } else {
            None
        };
        if let Some(layer) = tripped {
            return Verdict::Limited { layer, notify: self.take_notice(sender, now) };
        }
        if let Some((key, layer)) = room {
            layer.consume(key, now);
        }
        self.sender.consume(sender, now);
        self.global.tokens -= 1.0;
        Verdict::Allowed
    }

    fn take_notice(&mut self, sender: &str, now: Instant) -> bool {
        if let Some(last) = self.notices.get_mut(sender) {
            if now.saturating_duration_since(*last) < self.notice_window {
                return false;
            }
            *last = now;
            return true;
        }
        if self.notices.len() >= MAX_TRACKED_KEYS {
            return false;
        }
        self.notices.insert(sender.to_owned(), now);
        true
    }

    fn prune(&mut self, now: Instant) {
        if let Some(layer) = &mut self.room {
            layer.prune(now);
        }
        self.sender.prune(now);
        let window = self.notice_window;
        self.notices.retain(|_, last| now.saturating_duration_since(*last) < window);
        self.last_prune = now;
    }

    #[cfg(test)]
    pub(crate) fn tracked(&self) -> (usize, usize, usize) {
        (self.room.as_ref().map_or(0, |layer| layer.buckets.len()), self.sender.buckets.len(), self.notices.len())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    pub(crate) struct ManualClock {
        start: Instant,
        offset: Mutex<Duration>,
    }

    impl ManualClock {
        pub(crate) fn new() -> Arc<Self> {
            Arc::new(Self { start: Instant::now(), offset: Mutex::new(Duration::ZERO) })
        }

        pub(crate) fn advance(&self, by: Duration) {
            *self.offset.lock().unwrap() += by;
        }
    }

    impl Clock for ManualClock {
        fn now(&self) -> Instant {
            self.start + *self.offset.lock().unwrap()
        }
    }

    fn limiter(clock: &Arc<ManualClock>, room: u32, sender: u32, global: u32) -> RateLimiter {
        RateLimiter::new(
            Some(BucketSpec::new(room, 10)),
            BucketSpec::new(sender, 10),
            BucketSpec::new(global, 10),
            Duration::from_secs(60),
            clock.clone(),
        )
    }

    fn limited(verdict: Verdict) -> Option<LimitLayer> {
        match verdict {
            Verdict::Allowed => None,
            Verdict::Limited { layer, .. } => Some(layer),
        }
    }

    #[test]
    fn sender_layer_trips_across_rooms() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 100, 3, 100);
        for room in ["!a:x", "!b:x", "!c:x"] {
            assert_eq!(limiter.check(Some(room), "@spam:x"), Verdict::Allowed);
        }
        assert_eq!(limited(limiter.check(Some("!d:x"), "@spam:x")), Some(LimitLayer::Sender));
        assert_eq!(limiter.check(Some("!d:x"), "@other:x"), Verdict::Allowed);
    }

    #[test]
    fn room_layer_trips_for_many_senders() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 3, 100, 100);
        for sender in ["@a:x", "@b:x", "@c:x"] {
            assert_eq!(limiter.check(Some("!room:x"), sender), Verdict::Allowed);
        }
        assert_eq!(limited(limiter.check(Some("!room:x"), "@d:x")), Some(LimitLayer::Room));
        assert_eq!(limiter.check(Some("!other:x"), "@d:x"), Verdict::Allowed);
    }

    #[test]
    fn global_layer_trips_on_distributed_flood() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 100, 100, 5);
        for i in 0..5 {
            assert_eq!(limiter.check(Some(&format!("!r{i}:x")), &format!("@u{i}:x")), Verdict::Allowed);
        }
        assert_eq!(limited(limiter.check(Some("!fresh:x"), "@fresh:x")), Some(LimitLayer::Global));
    }

    #[test]
    fn rejected_requests_do_not_drain_other_layers() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 1, 2, 100);
        assert_eq!(limiter.check(Some("!busy:x"), "@a:x"), Verdict::Allowed);
        for _ in 0..5 {
            assert_eq!(limited(limiter.check(Some("!busy:x"), "@a:x")), Some(LimitLayer::Room));
        }
        assert_eq!(limiter.check(Some("!quiet:x"), "@a:x"), Verdict::Allowed);
    }

    #[test]
    fn buckets_refill_over_injected_time() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 100, 2, 100);
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert!(limited(limiter.check(None, "@a:x")).is_some());
        clock.advance(Duration::from_secs(9));
        assert!(limited(limiter.check(None, "@a:x")).is_some());
        clock.advance(Duration::from_secs(1));
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert!(limited(limiter.check(None, "@a:x")).is_some());
        clock.advance(Duration::from_secs(3_600));
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert!(limited(limiter.check(None, "@a:x")).is_some(), "refill is capped at burst");
    }

    #[test]
    fn slow_down_notice_once_per_sender_per_window() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 100, 1, 100);
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Limited { layer: LimitLayer::Sender, notify: true });
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Limited { layer: LimitLayer::Sender, notify: false });
        clock.advance(Duration::from_secs(5));
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Limited { layer: LimitLayer::Sender, notify: false });
        assert_eq!(limiter.check(None, "@b:x"), Verdict::Allowed);
        assert_eq!(limiter.check(None, "@b:x"), Verdict::Limited { layer: LimitLayer::Sender, notify: true });
        clock.advance(Duration::from_secs(55));
        // Refilled a token by now; drain it and the notice is due again.
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Allowed);
        assert_eq!(limiter.check(None, "@a:x"), Verdict::Limited { layer: LimitLayer::Sender, notify: true });
    }

    #[test]
    fn idle_entries_are_pruned_and_tables_stay_bounded() {
        let clock = ManualClock::new();
        let mut limiter = limiter(&clock, 2, 1, u32::MAX);
        for i in 0..50 {
            limiter.check(Some(&format!("!r{i}:x")), &format!("@u{i}:x"));
            limiter.check(Some(&format!("!r{i}:x")), &format!("@u{i}:x"));
        }
        assert_eq!(limiter.tracked(), (50, 50, 50));
        clock.advance(PRUNE_INTERVAL);
        limiter.check(Some("!new:x"), "@new:x");
        assert_eq!(limiter.tracked(), (1, 1, 0));

        for i in 0..MAX_TRACKED_KEYS + 10 {
            limiter.check(None, &format!("@flood{i}:x"));
        }
        let (_, senders, _) = limiter.tracked();
        assert_eq!(senders, MAX_TRACKED_KEYS);
        assert!(matches!(limiter.check(None, "@late:x"), Verdict::Limited { layer: LimitLayer::Sender, .. }));
        clock.advance(Duration::from_secs(10));
        assert_eq!(limiter.check(None, "@late:x"), Verdict::Allowed, "idle buckets free their slots");
    }

    #[test]
    fn limits_parse_from_env_with_defaults() {
        let vars: HashMap<&str, &str> = [("RATE_LIMIT_SENDER_BURST", "9"), ("RATE_LIMIT_INVITE_GLOBAL_REFILL_SECS", "30"), ("DM_MAX_ROOMS", "7")].into();
        let limits = Limits::from_lookup(|name| vars.get(name).map(|value| value.to_string())).unwrap();
        assert_eq!(limits.sender, BucketSpec::new(9, 6));
        assert_eq!(limits.invite_global, BucketSpec::new(10, 30));
        assert_eq!(limits.max_dm_rooms, 7);
        assert_eq!(limits.room, Limits::default().room);
        assert!(Limits::from_lookup(|name| (name == "RATE_LIMIT_GLOBAL_BURST").then(|| "0".into())).is_err());
        assert!(Limits::from_lookup(|name| (name == "DM_MAX_MESSAGE_LEN").then(|| "lots".into())).is_err());
    }
}
