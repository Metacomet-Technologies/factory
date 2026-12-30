# Network quality monitoring

The implemented design: probes and speed tests from factory-gpu, diagnosis,
alerts, and the kiosk Network card and `/network` page.

## Goal

Show how factory-gpu's internet connection behaves now and over time, and say
where a problem is when one happens. A glance at the kiosk answers "is the
network fine?" The `/network` page answers "what happened, when, and was it the
LAN, the ISP, or DNS?"

## Scope

In scope for v1:

- Continuous latency, jitter and packet loss probes from factory-gpu.
- Scheduled throughput tests (download, upload, latency under load).
- A diagnosis of the first failing layer, with outage events.
- A kiosk card, a `/network` drill-down page, and Slack alerts.

Out of scope for v1:

- Probes from factory-console (Wi-Fi). Every table keys rows by `device_id` so it can follow.
- A "run test now" button. The kiosk stays read-only.
- Per-process or per-flow traffic accounting. MET-195 already samples interface rx/tx.

## Domain model

Probes fall into two kinds with different cost, so they get different
schedulers and tables.

### Targets

A fixed registry, ordered by layer. The order drives diagnosis.

| Layer | Target | Probe |
| --- | --- | --- |
| `lan` | Default gateway (eero), discovered from the route table | ICMP |
| `wan` | Two anycast resolvers, e.g. 1.1.1.1 and 8.8.8.8 | ICMP |
| `dns` | Resolve a fixed name through the system resolver | getaddrinfo timing |
| `tailnet` | tailscaled itself at Quad100 `100.100.100.100:53` | TCP connect |

The tailnet probe never leaves factory-gpu: tailscaled's own netstack answers
TCP on Quad100 port 53 whenever it is running, so a failure means tailscaled or
`tailscale0` is down, not that a peer such as an off satellite is unreachable.
It does not use this node's own port 22, which Tailscale SSH does not answer.
Deploying a new target restarts factory-api, so an event that an earlier
peer-based probe left open closes as `restart` on the first tick.

Every 30 s, each target gets a burst of 10 probes, 200 ms apart, 1 s timeout.
One sample per target per tick records `sent`, `received`, and
`rtt_min/avg/max/mdev_us`. Jitter is `mdev`.

### Throughput tests

The test runs in-process against Cloudflare's public speed endpoints
(`GET https://speed.cloudflare.com/__down?bytes=N`, `POST .../__up`). That
means no third-party binary and no API key. The endpoint URLs are config,
because Cloudflare publishes no terms or rate limits for programmatic use.

The link is 1 Gb/s fiber, but factory-gpu's NIC is also 1 Gb/s, so the
ceiling we can observe is about 940 Mb/s.

**Download** borrows the method of Cloudflare's MIT-licensed
`@cloudflare/speedtest`: one request at a time through 10 MB x4, 25 MB x4 and
100 MB x3, about 440 MB. Small transfers finish while TCP is still ramping up,
so gigabit needs 100 MB requests. Each rate runs from response headers to the
last byte, so connection setup does not count, and bandwidth is the 90th
percentile of per-request rates. The sequence stops escalating once a step has
a request slower than 1 s, so a degraded link costs less.

**Upload** runs six parallel streams. One upload stream measured 107 to 733
Mb/s on the healthy link, a median of 436, while six streams reached 892 Mb/s,
so one stream measures the sender's TCP window more than the link.

- Each stream has its own HTTP/1.1 connection and keeps it for all its bodies.
  An empty `__down` opens every connection, with DNS, TCP and TLS, before
  sending starts.
- Bodies are slices of one shared 25 MB zero buffer. Each stream sizes its
  next body, from 0.25 MB to 25 MB, to take about 0.5 s at its last rate, and
  sends it as soon as the previous one is answered.
- The timed window opens 0.5 s after sending starts, which covers TCP
  ramp-up, or halfway through sending when a link faster than 4.8 Gb/s spends
  the budget sooner. It closes when the 300 MB budget is spent or 6 s after
  sending started, so a slow link spends about 6 s of its own rate and stops
  early.
- Only bodies the server answered count, so bytes still sitting in socket
  buffers never inflate the rate. A body that spans an edge of the window
  counts the share of its time inside it. The rate is those bytes over the
  window, summed across streams.
- Failed bodies return up to 100 MB to the budget for retries, so an upload
  never sends more than 400 MB.

A stream that stalls leaves its share of the link to the others. The upload
fails only when fewer than half the streams had an answered body inside the
window.

Every request has a stall timeout of 5 s: no download headers or body bytes, or
no upload answer, for that long. A request that stalls or fails for any reason
other than an HTTP 4xx retries on a fresh connection, up to 3 times per
direction. A full test normally moves about 0.74 GB in under 10 s of transfer.

The client lists IPv4 addresses first. hyper tries the first address's family
and starts the other 300 ms later, so a broken IPv6 route costs nothing while
an IPv6-only endpoint still works. Host networking is unchanged.

While each direction runs, latency to the `wan` target is measured too, which
records bufferbloat. A test outcome is one of `ok`, `failed` or `timeout`. A
hard cap of 60 s aborts a test that runs too long. Failed and timed-out tests
store a reason in `error` and have null rates. The reason names the phase
(`latency`, `download` or `upload`), the error type (such as `http 500`,
`stall`, `connect` or `timeout`), what failed, and the bytes, requests and
retries so far, for example `download: stall: 10000000 byte request: no
progress for 5s (download 0 bytes in 0 requests, 3 retries; upload 0 bytes in
0 requests, 0 retries)`. A timeout also names the last failed request.
factory-api logs every reason, and logs a test that finished after retries.

Cadence: every 3 hours (config, default `10800` s), plus one run 2 minutes after the service starts.

The test does not store the public IP. It stores the Cloudflare colo code only.

### Diagnosis

Each tick reduces the latest per-target samples to one link state. The first
layer, in registry order, that is down names the fault; with none down, the
first degraded layer does.

```
Healthy
Degraded { layer, reason: Loss | Latency | Jitter }
Down     { layer }            // 100% loss for >= 2 consecutive ticks
```

Examples. If the gateway is fine but both anycast targets are down, that is
`Down { wan }`, an ISP outage. If ICMP is fine but DNS fails, that is
`Down { dns }`. A state transition opens or closes a `network_events` row with
its start, end, layer and peak values. Thresholds live in config with defaults.

Each target's burst is classified on its own. Nothing received is `Lost`.
Otherwise the first limit reached, in the order loss, latency (average RTT),
jitter (mdev), names `Degraded`. Each limit trips at or above its value.

| Layer | Loss | RTT | Jitter |
| --- | --- | --- | --- |
| `lan` | 20 % | 20 ms | 10 ms |
| `wan` | 20 % | 100 ms | 30 ms |
| `dns` | 20 % | 250 ms | 100 ms |
| `tailnet` | 20 % | 150 ms | 50 ms |

`--network-thresholds` (`FACTORY_API_NETWORK_THRESHOLDS`) overrides layers
with comma-separated `layer:loss/rtt/jitter` entries in integer percent and
milliseconds, such as `wan:30/150/40`. Unlisted layers keep the defaults.
Loss must be 1 to 100, and RTT and jitter 1 to 1000 ms, because every attempt
times out after 1 s.

- A layer is as healthy as its healthiest target. One wan resolver dropping
  ICMP does not blame the ISP; both lost does.
- A layer with no sample this tick is unknown, for example when ping itself is
  broken. Unknown never names a fault, so a faulting layer that loses every
  sample ends its episode as `recovered`.
- A layer names a fault only after 2 consecutive faulty (degraded or `Lost`)
  ticks, so a one-tick blip opens no event. In production, 94 % of events
  were single 30 s ticks, mostly one slow uncached DNS lookup. The second
  tick's health picks the state, and the event starts at that tick, 30 s
  after the first faulty burst.
- A layer is down after 2 consecutive `Lost` ticks. A confirmed fault whose
  current tick is the first `Lost` one is `Degraded { loss }`. Any other
  tick, unknown included, resets both counts, so recovery takes one good tick.
- A down layer outranks every degraded one: the first down layer in registry
  order names the state, and only with no layer down does the first layer
  with a confirmed fault name it. So a down `lan` masks a down `wan`, but a
  slow `lan` does not hide a down `wan`, and a slow `dns` does not split a
  `tailnet` outage. Before this rule, one 13.4 h tailnet outage was stored as
  184 alternating down and dns-jitter events.
- The `net_events` row for a state stays open while the state holds and
  tracks the peak loss, average RTT and jitter of the faulting layer's chosen
  targets. Recovery closes it as `recovered`. A different state closes it as
  `changed` and opens the next one at the same tick.
- The counts restart with the process, so the first tick closes an event left
  open by the previous process as `restart`.
- `GET /v1/network` reports the stored open row's state, so it is `healthy`
  when none is open.

## Storage (factory-api, versioned migration)

Follows docs/agents/db.md. All tables are STRICT, with `*_ms` timestamps and
bounded retention after rollup. Modeled on `ups_schema.sql`.

| Table | Grain | Retention |
| --- | --- | --- |
| `net_probe_samples` | device, target, 30 s | 7 days |
| `net_probe_rollup_hourly` | device, target, hour; loss %, rtt min/avg/max, p95 mdev | indefinite |
| `net_speed_tests` | one row per test | 365 days |
| `net_events` | one row per state episode | indefinite |

Migration version: 3 if MET-195 (version 2) lands first. Coordinate before merging.

## API

A separate `/v1/network` namespace. Network health is a property of the path,
not of device hardware, so it does not go under `/v1/devices`.

- `GET /v1/network` returns current state, latest sample per target, latest speed test, open event and warnings.
- `GET /v1/network/history?range=1h|24h|7d|30d` returns per-target latency and loss series. Raw data for short ranges, hourly for long ones.
- `GET /v1/network/speed-tests?range=` returns test points for charts.
- `GET /v1/network/events?before=&limit=` returns paged outage and degradation episodes. `before` is an event id, such as the previous page's `next_before`, and the page holds the episodes after it, newest first by start time and then id.
- SSE emits `network.sample` and `network.speedtest`.

## Kiosk

- **Card on the dashboard.** It shows a state badge (Healthy, Degraded, Down with layer), the last download and upload rates, and 24 h sparklines for wan latency and loss. It links to `/network`. The 1728×1117 no-scroll layout is tight, so the card must fit the existing grid.
- **`/network` page.** It mirrors `/ups`.
  - Range buttons.
  - Latency and loss chart per layer, with event bands shaded.
  - Throughput chart with loaded-latency overlay.
  - Events table with layer, duration and peak loss.
  - Recent speed tests table.

## Alerts

These use the existing engine, Slack on open and threaded reply on recovery.

- `network:lan_down`, `network:wan_down`, `network:dns_down` fire when an event has stayed open for 2 min or more.
- `network:throughput_low` fires when 3 consecutive `ok` tests come in under 250 Mb/s in either direction. Download measures a steady ~920 Mb/s, but single-stream upload's daily median was 325 to 515 Mb/s, so a 500 Mb/s floor would have opened 36 times on a healthy link. The threshold is config.
- `network:speedtest_failing` fires when 3 consecutive tests fail. That separates a blocked or changed endpoint from a slow link.

## Verification

- The sandbox has no external network. Exact-command shims and fake HTTP speed endpoints serve fixtures: loss, an outage, a DNS failure, and a slow test.
- Diagnosis is a pure function. Table-driven tests cover each layer combination.
- DB tests are the db.md set: query budgets, EXPLAIN plans, retention boundaries and idempotence.
- Kiosk mock fixtures cover each state. Run `vp check`, `vp test --run` and `vp build`.

## Decisions

1. Probes run from factory-gpu only in v1. Rows carry `device_id`.
2. The provider is Cloudflare's speed endpoints, called in-process.
3. Speed tests run every 3 hours, about 5.9 GB/day. The latency probes catch outages, so speed tests only need to show the trend.
4. The plan is 1 Gb/s symmetric fiber, but single-stream upload measured about half of download, so upload now runs six parallel streams. `throughput_low` stays at 250 Mb/s so it flags a real drop.
