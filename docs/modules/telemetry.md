# Telemetry

## Purpose

In-process counters and latency distributions, read by the panel's `/api/metrics` endpoint and the MCP tools.
There is no external metrics system.

## Files

| File | Content |
| --- | --- |
| `src/telemetry.rs` | `Metric` table, recording helpers, conversion traces, process summary. |
| `src/benchmarks.rs` | Offline card production baseline (`#[ignore]`). |

## How it works

- A single type, `Metric`: `Conversion(platform_key)`, `Phase(Phase)`, `Rest(RouteClass, Rest)`,
  `Http(HttpHost)`, `Cache(CacheKind, Cache)`, `Db(DbOp)`, `Gateway(GatewayEvent)`, all in one
  `Mutex<BTreeMap<Metric, Stat>>`.
- `Stat`: count, errors, bytes and a latency distribution of 12 buckets (avg/p50/p95/p99/max, approximated
  from the bucket's upper bound and limited by the largest observation).
- Names derive from the variants: `Cache(Webhook, NegativeHit)` → `cache.webhook.negative_hit`. The snapshot
  is grouped by the first part: `{"cache": {"webhook.negative_hit": {...}}}`.
- Recording: `count(metric)`, `observe(metric, elapsed, ok)` and the shortcuts `record`, `record_phase`,
  `cache`, `db_op`, `rest`, `rest_time`, `rest_attempt`, `gateway_event`. `PhaseTimer` records on drop.
  `InFlight` records an upstream request with its result; dropped without one (cancelled) it is not counted.
- Simple counters stay atomic: `DISCORD_READY`, `CACHE_HITS`, `OVERLOADS`, `COMMAND_PANICS`,
  `CONVERSION_QUEUE_*`.
- Counters reset on restart.

## Invariants

- Never use a user-supplied or unbounded value as a label: only enum variants (and the real HTTP status code
  in `Rest::Status`).
- A conversion trace (`trace`) is task-local: requests in a task started with `tokio::spawn` are not traced.

## When changing

New measurement: add a variant to the enum or a new family to `Metric`; name and snapshot follow
automatically. Wrap upstream requests in `track_http` or `InFlight`, or they are missing from host counters
and traces.

## Tests

```sh
cargo test --locked telemetry
cargo test --release --locked offline_card_baseline -- --ignored --nocapture
```
