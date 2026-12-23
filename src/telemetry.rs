//! Bounded in-process telemetry (for debugging).
//!
//! A single type ([`Metric`]) in a single table; the label set is limited by enums and Discord ids
//! are never labels. Names derive from the variants (`Cache(Webhook, Hit)` → `cache.webhook.hit`).
//! JSON is produced only when MCP asks; counters reset on restart.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const RELAXED: Ordering = Ordering::Relaxed;

pub static DISCORD_READY: AtomicBool = AtomicBool::new(false);
pub static CACHE_HITS: AtomicU64 = AtomicU64::new(0);
pub static OVERLOADS: AtomicU64 = AtomicU64::new(0);
/// Panics caught in command/component handlers (see `commands::hooks`).
pub static COMMAND_PANICS: AtomicU64 = AtomicU64::new(0);
pub static CONVERSION_QUEUE_ENQUEUED: AtomicU64 = AtomicU64::new(0);
pub static CONVERSION_QUEUE_COMPLETED: AtomicU64 = AtomicU64::new(0);
pub static CONVERSION_QUEUE_SATURATED: AtomicU64 = AtomicU64::new(0);
pub static CONVERSION_QUEUE_DEPTH: AtomicU64 = AtomicU64::new(0);
static LAST_GATEWAY_EVENT_MS: AtomicU64 = AtomicU64::new(0);
static STARTED: OnceLock<Instant> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Metric {
    /// Conversion of a platform, named with `builtin::platform_key`.
    Conversion(&'static str),
    Phase(Phase),
    Rest(RouteClass, Rest),
    Http(HttpHost),
    Cache(CacheKind, Cache),
    Db(DbOp),
    Gateway(GatewayEvent),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    QueueWait,
    Fetch,
    Media,
    Render,
    /// Time spent waiting for the avatar emoji on a first share.
    AvatarWait,
    WebhookWait,
    WebhookResolve,
    WebhookSend,
    Send,
    Delete,
    Total,
    Preview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RouteClass {
    ChannelMessage,
    WebhookExecute,
    WebhookList,
    WebhookCreate,
    InteractionEdit,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rest {
    Request,
    /// A single HTTP attempt; a network error counts as an error.
    Attempt,
    Status(u16),
    Retry,
    RateLimitWait,
    Total,
    Ambiguous,
    Timeout,
    Slow,
    Invalid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HttpHost {
    VxTwitter,
    FxTwitter,
    XApi,
    Discord,
    TwitterCdn,
    Instagram,
    Reddit,
    Spotify,
    Xbox,
    Letterboxd,
    TikTok,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CacheKind {
    Post,
    Webhook,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cache {
    Hit,
    Miss,
    Expired,
    Put,
    Evict,
    NegativeHit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DbOp {
    Remember,
    Forget,
    Author,
    Contains,
    Count,
    Prune,
    Query,
    Healthy,
    /// Letterboxd follow table.
    Follow,
    /// X avatar emoji share counter (accounts to keep permanently).
    Avatar,
    /// Server settings.
    Settings,
    /// Client language of users.
    Locale,
    /// Users who opted out.
    Ignored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum GatewayEvent {
    Ready,
    Message,
    Interaction,
    ShardStage,
    MessageUpdate,
    MessageDelete,
}

impl RouteClass {
    pub fn classify(route: &str) -> Self {
        let prefix = route.split(':').next().unwrap_or_default();
        match prefix {
            "channel" => Self::ChannelMessage,
            "hook_exec" | "hook" => Self::WebhookExecute,
            "hook_list" => Self::WebhookList,
            "hook_create" => Self::WebhookCreate,
            "interaction" => Self::InteractionEdit,
            _ => Self::Other,
        }
    }
}

impl HttpHost {
    pub fn classify(url: &str) -> Self {
        let host = url::Url::parse(url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
            .unwrap_or_default();
        let any = |needles: &[&str]| needles.iter().any(|needle| host.contains(needle));
        if any(&["vxtwitter"]) {
            Self::VxTwitter
        } else if any(&["fxtwitter"]) {
            Self::FxTwitter
        } else if host == "api.x.com" {
            Self::XApi
        } else if any(&["discord.com", "discordapp.com"]) {
            Self::Discord
        } else if any(&["twimg.com"]) {
            Self::TwitterCdn
        } else if any(&["instagram.com", "cdninstagram.com", "fbcdn.net"]) {
            Self::Instagram
        } else if any(&["reddit.com", "redd.it", "redditmedia.com"]) {
            Self::Reddit
        } else if any(&["spotify.com", "scdn.co"]) {
            Self::Spotify
        } else if any(&["xbox.com", "xboxlive.com"]) {
            Self::Xbox
        } else if any(&["letterboxd.com", "ltrbxd.com"]) {
            Self::Letterboxd
        } else if any(&["tiktok"]) {
            Self::TikTok
        } else {
            Self::Other
        }
    }
}

/// `Cache(Webhook, NegativeHit)` → `cache.webhook.negative_hit`.
fn snake(debug: &str) -> String {
    let mut out = String::with_capacity(debug.len() + 4);
    let mut prev_lower = false;
    for ch in debug.chars() {
        match ch {
            '(' | ',' => out.push('.'),
            ')' | ' ' | '"' => {}
            _ if ch.is_ascii_uppercase() => {
                if prev_lower {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
            }
            _ => out.push(ch),
        }
        prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
    }
    out
}

/// Upper bounds in microseconds; the last bucket is `+Inf`.
const BUCKETS_US: [u64; 12] = [
    1_000,
    2_500,
    5_000,
    10_000,
    25_000,
    50_000,
    100_000,
    250_000,
    500_000,
    1_000_000,
    2_500_000,
    u64::MAX,
];

#[derive(Default)]
struct Stat {
    count: u64,
    errors: u64,
    bytes: u64,
    timed: u64,
    sum_us: u64,
    max_us: u64,
    buckets: [u64; BUCKETS_US.len()],
}

impl Stat {
    fn time(&mut self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.timed += 1;
        self.sum_us = self.sum_us.saturating_add(micros);
        self.max_us = self.max_us.max(micros);
        let bucket = BUCKETS_US
            .iter()
            .position(|upper| micros <= *upper)
            .unwrap_or(0);
        self.buckets[bucket] += 1;
    }

    /// Approximate percentile (ms) from a bucket's upper bound; the largest observed value for the
    /// last bucket.
    fn percentile_ms(&self, fraction: f64) -> u64 {
        let target = ((self.timed as f64) * fraction).ceil().max(1.0) as u64;
        let mut cumulative = 0;
        let upper = BUCKETS_US
            .iter()
            .zip(self.buckets)
            .find(|(_, count)| {
                cumulative += count;
                cumulative >= target
            })
            .map_or(u64::MAX, |(upper, _)| *upper);
        upper.min(self.max_us).div_ceil(1_000)
    }

    fn json(&self) -> Value {
        let mut out = json!({ "count": self.count });
        if self.errors > 0 {
            out["errors"] = json!(self.errors);
        }
        if self.bytes > 0 {
            out["bytes"] = json!(self.bytes);
        }
        if let Some(avg_us) = self.sum_us.checked_div(self.timed) {
            out["latency_ms"] = json!({
                "avg": avg_us.div_ceil(1_000),
                "p50": self.percentile_ms(0.50),
                "p95": self.percentile_ms(0.95),
                "p99": self.percentile_ms(0.99),
                "max": self.max_us.div_ceil(1_000),
            });
        }
        out
    }
}

static STATS: LazyLock<Mutex<BTreeMap<Metric, Stat>>> = LazyLock::new(Mutex::default);

fn with(metric: Metric, update: impl FnOnce(&mut Stat)) {
    if let Ok(mut stats) = STATS.lock() {
        let stat = stats.entry(metric).or_default();
        stat.count += 1;
        update(stat);
    }
}

pub fn count(metric: Metric) {
    with(metric, |_| {});
}

pub fn observe(metric: Metric, elapsed: Duration, ok: bool) {
    with(metric, |stat| {
        stat.errors += u64::from(!ok);
        stat.time(elapsed);
    });
}

pub fn record(platform: &'static str, ok: bool, elapsed: Duration) {
    observe(Metric::Conversion(platform), elapsed, ok);
}

pub fn record_phase(phase: Phase, elapsed: Duration) {
    observe(Metric::Phase(phase), elapsed, true);
}

pub fn cache(kind: CacheKind, event: Cache) {
    count(Metric::Cache(kind, event));
}

pub fn db_op(op: DbOp, elapsed: Duration, ok: bool) {
    observe(Metric::Db(op), elapsed, ok);
}

pub fn rest(class: RouteClass, event: Rest) {
    count(Metric::Rest(class, event));
}

pub fn rest_time(class: RouteClass, event: Rest, elapsed: Duration) {
    observe(Metric::Rest(class, event), elapsed, true);
}

/// Result of a single HTTP attempt. `status` is `None` on a network error.
pub fn rest_attempt(class: RouteClass, elapsed: Duration, status: Option<u16>) {
    let ok = status.is_some_and(|status| (200..300).contains(&status));
    observe(Metric::Rest(class, Rest::Attempt), elapsed, ok);
    if let Some(status) = status {
        rest(class, Rest::Status(status));
    }
}

pub fn gateway_event(kind: GatewayEvent) {
    count(Metric::Gateway(kind));
    LAST_GATEWAY_EVENT_MS.store(crate::utils::unix_millis(), RELAXED);
}

/// Guard that records the duration when it goes out of scope (early `return`/`?`/panic).
pub struct PhaseTimer {
    phase: Phase,
    started: Instant,
}

impl PhaseTimer {
    pub fn new(phase: Phase) -> Self {
        Self {
            phase,
            started: Instant::now(),
        }
    }
}

impl Drop for PhaseTimer {
    fn drop(&mut self) {
        record_phase(self.phase, self.started.elapsed());
    }
}

/// An upstream request in progress. Dropped without a result (e.g. cancelled after losing a race)
/// it is not counted.
pub struct InFlight {
    host: HttpHost,
    started: Instant,
}

impl InFlight {
    pub fn start(host: HttpHost) -> Self {
        Self {
            host,
            started: Instant::now(),
        }
    }

    pub fn success(self, bytes: usize) {
        self.finish(true, bytes);
    }

    pub fn error(self) {
        self.finish(false, 0);
    }

    fn finish(self, ok: bool, bytes: usize) {
        let elapsed = self.started.elapsed();
        with(Metric::Http(self.host), |stat| {
            stat.errors += u64::from(!ok);
            stat.bytes += bytes as u64;
            stat.time(elapsed);
        });
        trace_span(self.host, elapsed, ok, bytes);
    }
}

/// Counts and times a request whose body is not counted separately (e.g. parsed straight into
/// JSON).
pub async fn track_http<T, E>(
    host: HttpHost,
    request: impl Future<Output = Result<T, E>>,
) -> Result<T, E> {
    let in_flight = InFlight::start(host);
    let result = request.await;
    match &result {
        Ok(_) => in_flight.success(0),
        Err(_) => in_flight.error(),
    }
    result
}

// Conversion traces (request timeline of the data phase)

const TRACE_CAPACITY: usize = 32;

struct TraceBuilder {
    started: Instant,
    spans: Vec<Value>,
}

tokio::task_local! {
    static TRACE: RefCell<TraceBuilder>;
}

static TRACES: LazyLock<Mutex<VecDeque<Value>>> = LazyLock::new(Mutex::default);

/// Inside a `trace` scope, adds the finished request to the trace; `tokio::spawn` subtasks are out
/// of scope.
fn trace_span(host: HttpHost, elapsed: Duration, ok: bool, bytes: usize) {
    let _ = TRACE.try_with(|trace| {
        let mut trace = trace.borrow_mut();
        let start = trace.started.elapsed().saturating_sub(elapsed);
        trace.spans.push(json!({
            "host": snake(&format!("{host:?}")),
            "start_ms": start.as_millis() as u64,
            "duration_ms": elapsed.as_millis() as u64,
            "ok": ok,
            "bytes": bytes,
        }));
    });
}

/// Records the HTTP requests in `work` by start time and stores the trace.
pub async fn trace<T, E>(label: &str, work: impl Future<Output = Result<T, E>>) -> Result<T, E> {
    let started = Instant::now();
    let builder = RefCell::new(TraceBuilder {
        started,
        spans: Vec::new(),
    });
    let (result, spans) = TRACE
        .scope(builder, async {
            let result = work.await;
            (
                result,
                TRACE.with(|trace| std::mem::take(&mut trace.borrow_mut().spans)),
            )
        })
        .await;
    if let Ok(mut traces) = TRACES.lock() {
        if traces.len() >= TRACE_CAPACITY {
            traces.pop_front();
        }
        traces.push_back(json!({
            "label": label,
            "at_ms": crate::utils::unix_millis(),
            "ok": result.is_ok(),
            "total_ms": started.elapsed().as_millis() as u64,
            "spans": spans,
        }));
    }
    result
}

// Snapshot

/// Marks the start of the process (for uptime). Repeated calls are harmless.
pub fn mark_started() {
    let _ = STARTED.set(Instant::now());
}

/// Metrics grouped by family: `{"cache": {"webhook.hit": {...}}, "rest": {...}}`.
fn metrics_by_family() -> serde_json::Map<String, Value> {
    let mut families = serde_json::Map::new();
    let Ok(stats) = STATS.lock() else {
        return families;
    };
    for (metric, stat) in stats.iter() {
        let name = snake(&format!("{metric:?}"));
        let (family, rest) = name.split_once('.').unwrap_or((name.as_str(), ""));
        let entry = families.entry(family).or_insert_with(|| json!({}));
        entry[rest] = stat.json();
    }
    families
}

pub fn gateway_snapshot() -> Value {
    let last = LAST_GATEWAY_EVENT_MS.load(RELAXED);
    let age = (last > 0).then(|| crate::utils::unix_millis().saturating_sub(last) / 1_000);
    json!({
        "events": metrics_by_family().remove("gateway").unwrap_or_else(|| json!({})),
        "last_event_ms": (last > 0).then_some(last),
        "last_event_age_seconds": age,
    })
}

pub fn snapshot() -> Value {
    let mut out = metrics_by_family();
    out.insert("cache_hits".into(), json!(CACHE_HITS.load(RELAXED)));
    out.insert("overloads".into(), json!(OVERLOADS.load(RELAXED)));
    out.insert("command_panics".into(), json!(COMMAND_PANICS.load(RELAXED)));
    out.insert(
        "conversion_queue".into(),
        json!({
            "capacity": crate::converters::CONVERSION_QUEUE_CAPACITY,
            "enqueued": CONVERSION_QUEUE_ENQUEUED.load(RELAXED),
            "completed": CONVERSION_QUEUE_COMPLETED.load(RELAXED),
            "saturated": CONVERSION_QUEUE_SATURATED.load(RELAXED),
            "depth": CONVERSION_QUEUE_DEPTH.load(RELAXED),
        }),
    );
    out.insert("process".into(), process_snapshot());
    let traces = TRACES
        .lock()
        .map(|traces| traces.iter().rev().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    out.insert("traces".into(), Value::Array(traces));
    Value::Object(out)
}

/// Process/resource summary from Linux `/proc` and cgroup v2. Other platforms have only the basic
/// fields.
pub fn process_snapshot() -> Value {
    linux_process(json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "pid": std::process::id(),
        "uptime_seconds": STARTED.get().map_or(0, |started| started.elapsed().as_secs()),
    }))
}

#[cfg(not(target_os = "linux"))]
fn linux_process(out: Value) -> Value {
    out
}

#[cfg(target_os = "linux")]
fn linux_process(mut out: Value) -> Value {
    // (file, line key, field): the value is the first number after the key.
    const FIELDS: [(&str, &str, &str); 9] = [
        ("/proc/self/status", "VmRSS:", "rss_kb"),
        ("/proc/self/status", "VmHWM:", "peak_rss_kb"),
        ("/proc/self/status", "VmSize:", "virtual_kb"),
        ("/proc/self/status", "Threads:", "threads"),
        ("/proc/self/io", "read_bytes:", "io_read_bytes"),
        ("/proc/self/io", "write_bytes:", "io_write_bytes"),
        (
            "/sys/fs/cgroup/cpu.stat",
            "usage_usec",
            "cgroup_cpu_usage_us",
        ),
        (
            "/sys/fs/cgroup/cpu.stat",
            "throttled_usec",
            "cgroup_cpu_throttled_us",
        ),
        (
            "/sys/fs/cgroup/cpu.stat",
            "nr_throttled",
            "cgroup_cpu_nr_throttled",
        ),
    ];
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    for (path, key, field) in FIELDS {
        if let Some(value) = read(path).lines().find_map(|line| {
            line.strip_prefix(key)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        }) {
            out[field] = json!(value);
        }
    }
    let number = |path: &str| read(path).trim().parse::<u64>().ok();
    out["cgroup_memory_current_bytes"] = json!(number("/sys/fs/cgroup/memory.current"));
    out["cgroup_memory_max_bytes"] = json!(number("/sys/fs/cgroup/memory.max"));
    out["cgroup_pids_current"] = json!(number("/sys/fs/cgroup/pids.current"));
    out["open_fds"] = json!(std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count));
    // Fields 14+15 of `/proc/self/stat` (utime+stime), assuming 100 clock ticks.
    let stat = read("/proc/self/stat");
    let ticks: u64 = stat.rsplit_once(')').map_or(0, |(_, rest)| {
        rest.split_whitespace()
            .skip(11)
            .take(2)
            .filter_map(|v| v.parse::<u64>().ok())
            .sum()
    });
    out["cpu_seconds"] = json!(ticks as f64 / 100.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_from_the_variants() {
        for (metric, name) in [
            (
                Metric::Cache(CacheKind::Webhook, Cache::NegativeHit),
                "cache.webhook.negative_hit",
            ),
            (
                Metric::Rest(RouteClass::ChannelMessage, Rest::Status(429)),
                "rest.channel_message.status.429",
            ),
            (Metric::Conversion("twitter"), "conversion.twitter"),
            (Metric::Phase(Phase::QueueWait), "phase.queue_wait"),
            (Metric::Http(HttpHost::TikTok), "http.tik_tok"),
        ] {
            assert_eq!(snake(&format!("{metric:?}")), name);
        }
    }

    #[test]
    fn latency_percentiles_are_bounded_and_monotonic() {
        let mut stat = Stat::default();
        for ms in [1, 2, 3, 10, 600] {
            stat.time(Duration::from_millis(ms));
        }
        let (p50, p95, p99) = (
            stat.percentile_ms(0.5),
            stat.percentile_ms(0.95),
            stat.percentile_ms(0.99),
        );
        assert!(p50 <= p95 && p95 <= p99 && p99 <= 600, "{p50} {p95} {p99}");
        assert_eq!(
            (p50, p99),
            (5, 600),
            "bucket upper bound, limited by the largest observation"
        );
        assert!(Stat::default().json().get("latency_ms").is_none());
    }

    #[test]
    fn route_and_host_classification_is_stable() {
        for (route, class) in [
            ("channel:1", RouteClass::ChannelMessage),
            ("hook:1", RouteClass::WebhookExecute),
            ("hook_exec:1", RouteClass::WebhookExecute),
            ("hook_list:1", RouteClass::WebhookList),
            ("hook_create:1", RouteClass::WebhookCreate),
            ("interaction:1", RouteClass::InteractionEdit),
            ("bilinmeyen", RouteClass::Other),
        ] {
            assert_eq!(RouteClass::classify(route), class);
        }
        for (url, host) in [
            ("https://api.vxtwitter.com/x", HttpHost::VxTwitter),
            ("https://api.x.com/graphql/x", HttpHost::XApi),
            ("https://user@PBS.TWIMG.com:443/a", HttpHost::TwitterCdn),
            ("https://v.redd.it/x", HttpHost::Reddit),
            ("broken", HttpHost::Other),
        ] {
            assert_eq!(HttpHost::classify(url), host);
        }
    }

    #[tokio::test]
    async fn traces_and_snapshot_group_by_family() {
        let result: Result<(), ()> = trace("xbox test", async {
            InFlight::start(HttpHost::Xbox).success(42);
            InFlight::start(HttpHost::Xbox).error();
            let _cancelled = InFlight::start(HttpHost::Xbox);
            Ok(())
        })
        .await;
        assert!(result.is_ok());
        {
            let _timer = PhaseTimer::new(Phase::Render);
        }
        rest_attempt(RouteClass::Other, Duration::from_millis(3), Some(500));
        let snapshot = snapshot();
        let trace = snapshot["traces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|trace| trace["label"] == "xbox test")
            .unwrap();
        assert_eq!(
            trace["spans"].as_array().unwrap().len(),
            2,
            "a cancelled request is not counted"
        );
        assert_eq!(trace["spans"][0]["bytes"], 42);
        assert!(snapshot["phase"]["render"]["count"].as_u64().unwrap() >= 1);
        assert!(
            snapshot["rest"]["other.attempt"]["errors"]
                .as_u64()
                .unwrap()
                >= 1
        );
        assert!(snapshot["rest"]["other.status.500"].is_object());
        for key in ["http", "process", "conversion_queue", "traces"] {
            assert!(snapshot.get(key).is_some(), "missing section: {key}");
        }
    }
}
