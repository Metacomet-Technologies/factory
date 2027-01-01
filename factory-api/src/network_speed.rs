//! Throughput tests against Cloudflare-compatible speed endpoints:
//! `GET {base}/__down?bytes=N` and `POST {base}/__up`. Storage lives in network_history.
use crate::network::{self, Burst};
use anyhow::{Context, Result, ensure};
use axum::body::Bytes;
use futures_util::future::join_all;
use reqwest::header::{HeaderMap, REFERER};
use std::{
    collections::BTreeSet,
    error::Error as _,
    fmt,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub const DEFAULT_URL: &str = "https://speed.cloudflare.com";
pub const DEFAULT_INTERVAL_S: u64 = 10_800;
/// Twice the hard cap, so the link idles at least half the time even when every test times out.
pub const MIN_INTERVAL_S: u64 = 120;
pub const STARTUP_DELAY: Duration = Duration::from_secs(120);
/// Decimal megabytes, as in the spec's sequence table.
pub const MB: u64 = 1_000_000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A real burst takes about 1.8 s, so loaded bursts run back to back.
const LOADED_SPACING: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
}
impl Direction {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Download => "download",
            Self::Upload => "upload",
        }
    }
}

/// A download size and how many times to fetch it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub bytes: u64,
    pub count: u32,
}
const fn step(megabytes: u64, count: u32) -> Step {
    Step {
        bytes: megabytes * MB,
        count,
    }
}
/// Download sizes ascend.
pub const SEQUENCE: [Step; 3] = [step(10, 4), step(25, 4), step(100, 3)];

/// Parallel upload streams, each on its own persistent connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Upload {
    pub streams: u32,
    /// Each stream sizes its next body to take about `request_time` at its
    /// last rate, within these bounds.
    pub min_chunk: u64,
    pub max_chunk: u64,
    pub request_time: Duration,
    /// Sending after every stream connected and before the timed window opens.
    pub warmup: Duration,
    /// No body starts later than this after sending began, so a slow link ends early.
    pub duration: Duration,
    /// Body bytes started across all streams, warm-up included.
    pub budget: u64,
    /// Further bytes that may replace bodies lost to failed requests.
    pub retry_budget: u64,
}
/// One stream ran 107 to 733 Mb/s on a healthy 1 Gb/s link; six reach line rate.
pub const UPLOAD: Upload = Upload {
    streams: 6,
    min_chunk: MB / 4,
    max_chunk: 25 * MB,
    request_time: Duration::from_millis(500),
    warmup: Duration::from_millis(500),
    duration: Duration::from_secs(6),
    budget: 300 * MB,
    retry_budget: 100 * MB,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Download requests, one at a time.
    pub steps: &'static [Step],
    /// A finished download step with any request slower than this ends the download.
    pub slow_request: Duration,
    pub upload: Upload,
    /// A download that gets no headers or body bytes for this long, or an
    /// upload unanswered for this long, has stalled.
    pub stall: Duration,
    /// Retries per direction for requests that may succeed next time, each on
    /// a fresh connection.
    pub retries: u32,
    /// Hard cap over the whole test, latency bursts included.
    pub cap: Duration,
    /// Pings per idle or loaded latency burst.
    pub latency_probes: u32,
}
pub const PLAN: Plan = Plan {
    steps: &SEQUENCE,
    slow_request: Duration::from_secs(1),
    upload: UPLOAD,
    stall: Duration::from_secs(5),
    retries: 3,
    cap: Duration::from_secs(60),
    latency_probes: network::PROBES,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedConfig {
    /// From `base_url`: http(s), a host, and no credentials, query, fragment or trailing slash.
    pub base: String,
    /// The first wan target. Idle and loaded latency bursts go here.
    pub latency_target: IpAddr,
    pub interval: Duration,
    pub plan: Plan,
}
/// Validate `--network-speed-url` at parse time.
pub fn base_url(text: &str) -> Result<String> {
    let url = reqwest::Url::parse(text).context("speed URL must be an absolute http(s) URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|h| !h.is_empty()),
        "speed URL must be http(s) with a host"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "speed URL must not carry credentials, a query or a fragment"
    );
    Ok(url.as_str().trim_end_matches('/').into())
}

/// Failed and timed-out tests carry a reason: the phase, the error type, what
/// failed and the progress so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Ok { download_bps: i64, upload_bps: i64 },
    Failed(String),
    Timeout(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpeedTest {
    pub started_ms: i64,
    pub ended_ms: i64,
    pub verdict: Verdict,
    /// Received download bytes, and upload bodies the server answered, for every verdict.
    pub download_bytes: i64,
    pub upload_bytes: i64,
    pub idle_latency_us: Option<i64>,
    pub download_loaded_latency_us: Option<i64>,
    pub upload_loaded_latency_us: Option<i64>,
    /// `cf-meta-colo`. The public IP headers are never read.
    pub colo: Option<String>,
}

pub fn rate_bps(bytes: u64, elapsed: Duration) -> i64 {
    (u128::from(bytes) * 8 * 1_000_000 / elapsed.as_micros().max(1)) as i64
}
/// Nearest-rank 90th percentile.
pub fn p90(rates: &[i64]) -> Option<i64> {
    let mut sorted = rates.to_vec();
    sorted.sort_unstable();
    (!sorted.is_empty()).then(|| sorted[(sorted.len() * 9).div_ceil(10) - 1])
}
/// Received-weighted mean of the bursts' average RTT; None when nothing replied.
pub fn mean_rtt_us(bursts: &[Burst]) -> Option<i64> {
    let received: i64 = bursts.iter().map(|b| i64::from(b.received)).sum();
    let weighted: i64 = bursts
        .iter()
        .filter_map(|b| b.rtt.map(|rtt| i64::from(b.received) * rtt.avg_us))
        .sum();
    (received > 0).then(|| (weighted + received / 2) / received)
}
fn colo(headers: &HeaderMap) -> Option<String> {
    let value = headers.get("cf-meta-colo")?.to_str().ok()?;
    ((1..=8).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| value.into())
}

/// What a test has measured so far; it survives the cap cancelling the test.
#[derive(Default)]
struct Partial {
    /// None during the idle latency burst.
    phase: Option<Direction>,
    bytes: [u64; 2],
    requests: [u32; 2],
    retries: [u32; 2],
    /// The latest failed request, retried or not.
    last_fault: Option<String>,
    idle: Vec<Burst>,
    loaded: [Vec<Burst>; 2],
    colo: Option<String>,
}
impl Partial {
    fn phase(&self) -> &'static str {
        self.phase.map_or("latency", Direction::as_str)
    }
    fn progress(&self) -> String {
        let [download, upload] = [Direction::Download, Direction::Upload].map(|d| {
            let i = d as usize;
            format!(
                "{} {} bytes in {} requests, {} retries",
                d.as_str(),
                self.bytes[i],
                self.requests[i],
                self.retries[i]
            )
        });
        format!("{download}; {upload}")
    }
}
fn update<R>(partial: &Mutex<Partial>, change: impl FnOnce(&mut Partial) -> R) -> R {
    change(&mut partial.lock().expect("speed test progress lock"))
}

/// Why one request failed.
#[derive(Debug)]
enum Fault {
    Http(reqwest::Error),
    Stall(Duration),
    Short { received: u64, expected: u64 },
}
impl Fault {
    fn kind(&self) -> String {
        match self {
            Self::Http(error) => match error.status() {
                Some(status) => format!("http {}", status.as_u16()),
                None if error.is_connect() => "connect".into(),
                None if error.is_timeout() => "timeout".into(),
                None if error.is_body() || error.is_decode() => "body".into(),
                None => "transport".into(),
            },
            Self::Stall(_) => "stall".into(),
            Self::Short { .. } => "short body".into(),
        }
    }
    /// A 4xx answer would come back on a retry; anything else may not.
    fn transient(&self) -> bool {
        !matches!(self, Self::Http(e) if e.status().is_some_and(|s| s.is_client_error()))
    }
}
impl From<reqwest::Error> for Fault {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}
impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(error) => {
                write!(f, "{error}")?;
                let mut source = error.source();
                while let Some(cause) = source {
                    write!(f, ": {cause}")?;
                    source = cause.source();
                }
                Ok(())
            }
            Self::Stall(after) => write!(f, "no progress for {after:?}"),
            Self::Short { received, expected } => {
                write!(f, "received {received} of {expected} bytes")
            }
        }
    }
}
/// Why a direction failed: an error type and what happened.
struct Failure {
    kind: String,
    detail: String,
}
impl Failure {
    fn new(fault: &Fault, what: impl fmt::Display) -> Self {
        Self {
            kind: fault.kind(),
            detail: format!("{what}: {fault}"),
        }
    }
}

/// One test. Requests retry; the test does not. A failure becomes a failed
/// verdict and the cap a timeout, each with its reason.
pub async fn run(config: &SpeedConfig) -> SpeedTest {
    let started_ms = crate::now_ms();
    let started = Instant::now();
    let partial = Mutex::new(Partial::default());
    let verdict = match tokio::time::timeout(config.plan.cap, measure(config, &partial)).await {
        Ok(Ok([download_bps, upload_bps])) => Verdict::Ok {
            download_bps,
            upload_bps,
        },
        Ok(Err(reason)) => Verdict::Failed(reason),
        Err(_) => Verdict::Timeout(update(&partial, |p| {
            let last =
                (p.last_fault.as_ref()).map_or(String::new(), |f| format!("; last error: {f}"));
            format!(
                "{}: timeout: no result within {:?} ({}{last})",
                p.phase(),
                config.plan.cap,
                p.progress()
            )
        })),
    };
    let partial = partial.into_inner().expect("speed test progress lock");
    match &verdict {
        Verdict::Failed(reason) | Verdict::Timeout(reason) => {
            tracing::warn!(reason = %reason, "network speed test did not finish")
        }
        Verdict::Ok { .. } => {
            if let Some(error) = &partial.last_fault {
                tracing::info!(
                    download_retries = partial.retries[0],
                    upload_retries = partial.retries[1],
                    last_error = %error,
                    "network speed test finished after failed requests"
                )
            }
        }
    }
    let [download_loaded, upload_loaded] = &partial.loaded;
    SpeedTest {
        started_ms,
        ended_ms: started_ms + started.elapsed().as_millis() as i64,
        verdict,
        download_bytes: partial.bytes[0] as i64,
        upload_bytes: partial.bytes[1] as i64,
        idle_latency_us: mean_rtt_us(&partial.idle),
        download_loaded_latency_us: mean_rtt_us(download_loaded),
        upload_loaded_latency_us: mean_rtt_us(upload_loaded),
        colo: partial.colo,
    }
}
async fn measure(config: &SpeedConfig, partial: &Mutex<Partial>) -> Result<[i64; 2], String> {
    // A failed latency burst leaves its latency null; it never fails the throughput test.
    if let Ok(burst) = network::ping(config.latency_target, config.plan.latency_probes).await {
        update(partial, |p| p.idle.push(burst));
    }
    let mut rates = [0; 2];
    for direction in [Direction::Download, Direction::Upload] {
        update(partial, |p| p.phase = Some(direction));
        let done = CancellationToken::new();
        let transfer = async {
            let rate = match direction {
                Direction::Download => download(config, partial).await,
                Direction::Upload => upload(config, partial).await,
            };
            done.cancel();
            rate
        };
        let (rate, ()) = tokio::join!(
            transfer,
            loaded_latency(
                config.latency_target,
                config.plan.latency_probes,
                &done,
                direction,
                partial
            )
        );
        rates[direction as usize] = rate.map_err(|Failure { kind, detail }| {
            let progress = update(partial, |p| p.progress());
            format!("{}: {kind}: {detail} ({progress})", direction.as_str())
        })?;
    }
    Ok(rates)
}
/// Bursts run while the direction transfers. The first starts at once and the
/// one in flight when it ends is kept, so even a direction that fails at once
/// gets one loaded sample.
async fn loaded_latency(
    target: IpAddr,
    probes: u32,
    done: &CancellationToken,
    direction: Direction,
    partial: &Mutex<Partial>,
) {
    let mut timer =
        tokio::time::interval_at(tokio::time::Instant::now() + LOADED_SPACING, LOADED_SPACING);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if let Ok(burst) = network::ping(target, probes).await {
            update(partial, |p| p.loaded[direction as usize].push(burst));
        }
        tokio::select! { biased;
            _ = done.cancelled() => return,
            _ = timer.tick() => (),
        }
    }
}

/// hyper connects to the first address's family and starts the other family
/// 300 ms later. Listing IPv4 first skips a broken IPv6 route without that
/// delay and still reaches an IPv6-only endpoint.
struct Ipv4First;
impl reqwest::dns::Resolve for Ipv4First {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((name.as_str(), 0)).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(Box::new(
                ipv4_first(addrs).into_iter(),
            ) as reqwest::dns::Addrs)
        })
    }
}
fn ipv4_first(addrs: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut addrs: Vec<_> = addrs.into_iter().collect();
    addrs.sort_by_key(SocketAddr::is_ipv6);
    addrs
}
/// A client keeps its HTTP/1.1 connection alive between its requests, so a
/// new client means a new connection. hyper races each request's pool checkout
/// against a fresh connect; over a real link the returned connection wins
/// because a connect costs a round trip.
fn connection() -> Result<reqwest::Client, Fault> {
    let builder = reqwest::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("factory-speedtest/0.1")
        .http1_only()
        .pool_max_idle_per_host(1)
        .dns_resolver(Arc::new(Ipv4First));
    // Over loopback that race is a coin toss on a loaded machine.
    #[cfg(test)]
    let builder = builder.connector_layer(tests::OneConnection::default());
    Ok(builder.build()?)
}
async fn unstalled<T>(
    stall: Duration,
    request: impl Future<Output = reqwest::Result<T>>,
) -> Result<T, Fault> {
    match tokio::time::timeout(stall, request).await {
        Ok(result) => Ok(result?),
        Err(_) => Err(Fault::Stall(stall)),
    }
}
/// Count a failed request, and whether it may be retried.
fn retry(partial: &Mutex<Partial>, direction: Direction, fault: &Fault, retries: u32) -> bool {
    let retried = update(partial, |p| {
        p.last_fault = Some(format!("{}: {fault}", fault.kind()));
        let used = &mut p.retries[direction as usize];
        let retry = fault.transient() && *used < retries;
        *used += u32::from(retry);
        retry
    });
    if retried {
        tracing::info!(
            direction = direction.as_str(),
            error = %fault,
            "network speed test request failed; retrying on a fresh connection"
        );
    }
    retried
}

/// One request at a time through the plan's steps. Each rate runs from
/// response headers to the last body byte, so connection setup and server
/// think time do not count against the link.
async fn download(config: &SpeedConfig, partial: &Mutex<Partial>) -> Result<i64, Failure> {
    let plan = &config.plan;
    let mut client = connection().map_err(|f| Failure::new(&f, "client"))?;
    let mut rates = Vec::new();
    for step in plan.steps {
        let mut slowest = Duration::ZERO;
        for _ in 0..step.count {
            let elapsed = loop {
                let fault = match get(&client, &config.base, step.bytes, plan.stall, partial).await
                {
                    Ok(elapsed) => break elapsed,
                    Err(fault) => fault,
                };
                let what = format!("{} byte request", step.bytes);
                if !retry(partial, Direction::Download, &fault, plan.retries) {
                    return Err(Failure::new(&fault, what));
                }
                client = connection().map_err(|f| Failure::new(&f, what))?;
            };
            update(partial, |p| p.requests[0] += 1);
            rates.push(rate_bps(step.bytes, elapsed));
            slowest = slowest.max(elapsed);
        }
        if slowest > plan.slow_request {
            break;
        }
    }
    p90(&rates).ok_or_else(|| Failure {
        kind: "no data".into(),
        detail: "the plan has no download steps".into(),
    })
}
/// speed.cloudflare.com refuses `__down` of 100 MB or more without the Referer
/// its own browser test sends, so every request sends it.
async fn get(
    client: &reqwest::Client,
    base: &str,
    bytes: u64,
    stall: Duration,
    partial: &Mutex<Partial>,
) -> Result<Duration, Fault> {
    let mut response = unstalled(stall, async {
        client
            .get(format!("{base}/__down?bytes={bytes}"))
            .header(REFERER, format!("{base}/"))
            .send()
            .await?
            .error_for_status()
    })
    .await?;
    let headers_at = Instant::now();
    update(partial, |p| {
        p.colo = p.colo.take().or(colo(response.headers()))
    });
    let mut received = 0u64;
    while let Some(chunk) = unstalled(stall, response.chunk()).await? {
        received += chunk.len() as u64;
        update(partial, |p| p.bytes[0] += chunk.len() as u64);
    }
    if received != bytes {
        return Err(Fault::Short {
            received,
            expected: bytes,
        });
    }
    Ok(headers_at.elapsed())
}

/// A fresh connection, opened by an empty download so timed uploads skip DNS,
/// TCP and TLS setup. A failure retries on another fresh connection.
async fn connect(config: &SpeedConfig, partial: &Mutex<Partial>) -> Result<reqwest::Client, Fault> {
    loop {
        let opened = match connection() {
            Ok(client) => get(&client, &config.base, 0, config.plan.stall, partial)
                .await
                .map(|_| client),
            Err(fault) => Err(fault),
        };
        match opened {
            Ok(client) => return Ok(client),
            Err(fault) if !retry(partial, Direction::Upload, &fault, config.plan.retries) => {
                return Err(fault);
            }
            Err(_) => (),
        }
    }
}
/// Every stream connects, then all send successive bodies. The timed window
/// opens `warmup` after sending began and closes when a stream first finds
/// the budget spent or the time up. Its rate counts only bytes the server
/// answered for; see `window_bytes`.
async fn upload(config: &SpeedConfig, partial: &Mutex<Partial>) -> Result<i64, Failure> {
    let plan = &config.plan.upload;
    let connected = join_all((0..plan.streams).map(|_| connect(config, partial))).await;
    let uploading = Uploading {
        config,
        partial,
        body: Bytes::from(vec![0u8; plan.max_chunk as usize]),
        started: Instant::now(),
        state: Mutex::default(),
    };
    let faults = join_all((0..).zip(connected).map(|(i, c)| uploading.stream(i, c))).await;
    let state = uploading.state.into_inner().expect("upload state lock");
    let to = state.stopped.unwrap_or_else(Instant::now) - uploading.started;
    // A link that spends the budget within twice the warm-up warms up for half of it.
    let from = plan.warmup.min(to / 2);
    let (bytes, measured) = window_bytes(&state.answered, from, to);
    // A stream that stalled leaves its share of the link to the others.
    if bytes > 0 && measured * 2 >= plan.streams {
        return Ok(rate_bps(bytes, to - from));
    }
    let detail = format!("{measured} of {} streams measured", plan.streams);
    Err(match faults.iter().flatten().last() {
        Some(fault) => Failure::new(fault, detail),
        None => Failure {
            kind: "no data".into(),
            detail: format!("{detail}: nothing answered inside the window"),
        },
    })
}
/// An answered upload, timed from when sending began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Answered {
    stream: u32,
    start: Duration,
    end: Duration,
    bytes: u64,
}
/// Bytes inside the window, and how many streams carried them. A body counts
/// once the server answers for all of it, so data still in socket buffers
/// never does. A request that crosses an edge counts the share of its time
/// inside the window.
fn window_bytes(answered: &[Answered], from: Duration, to: Duration) -> (u64, u32) {
    let mut bytes = 0u128;
    let mut streams = BTreeSet::new();
    for request in answered {
        let inside = request.end.min(to).saturating_sub(request.start.max(from));
        if inside.is_zero() {
            continue;
        }
        bytes += u128::from(request.bytes) * inside.as_nanos()
            / (request.end - request.start).as_nanos();
        streams.insert(request.stream);
    }
    (bytes as u64, streams.len() as u32)
}
fn next_chunk(plan: &Upload, bytes: u64, took: Duration) -> u64 {
    let fit = u128::from(bytes) * plan.request_time.as_nanos() / took.as_nanos().max(1);
    fit.clamp(u128::from(plan.min_chunk), u128::from(plan.max_chunk)) as u64
}
struct Uploading<'a> {
    config: &'a SpeedConfig,
    partial: &'a Mutex<Partial>,
    /// Bodies are slices of one zeroed buffer.
    body: Bytes,
    started: Instant,
    state: Mutex<UploadState>,
}
#[derive(Default)]
struct UploadState {
    /// Body bytes started, and those lost to failed requests.
    claimed: u64,
    lost: u64,
    /// The window's end.
    stopped: Option<Instant>,
    answered: Vec<Answered>,
}
impl Uploading<'_> {
    fn state(&self) -> std::sync::MutexGuard<'_, UploadState> {
        self.state.lock().expect("upload state lock")
    }
    /// Up to `want` body bytes for the next request, or None once the upload is over.
    fn claim(&self, want: u64) -> Option<u64> {
        let plan = &self.config.plan.upload;
        let mut state = self.state();
        if state.stopped.is_some() {
            return None;
        }
        let limit = plan.budget + state.lost.min(plan.retry_budget);
        let bytes = want.min(limit - state.claimed);
        if bytes == 0 || self.started.elapsed() >= plan.duration {
            state.stopped = Some(Instant::now());
            return None;
        }
        state.claimed += bytes;
        Some(bytes)
    }
    /// Successive bodies on one connection. A failure moves the stream to a
    /// fresh connection while retries last. Returns the failure that ended it.
    async fn stream(&self, index: u32, connected: Result<reqwest::Client, Fault>) -> Option<Fault> {
        let config = self.config;
        let mut client = match connected {
            Ok(client) => client,
            Err(fault) => return Some(fault),
        };
        let mut chunk = config.plan.upload.min_chunk;
        while let Some(bytes) = self.claim(chunk) {
            let body = self.body.slice(..bytes as usize);
            let start = Instant::now();
            let answered = unstalled(config.plan.stall, async {
                let response = client
                    .post(format!("{}/__up", config.base))
                    .header(REFERER, format!("{}/", config.base))
                    .body(body)
                    .send()
                    .await?
                    .error_for_status()?;
                let colo = colo(response.headers());
                // Reading the answer to its end frees the connection for the next body.
                response.bytes().await?;
                Ok(colo)
            })
            .await;
            let end = Instant::now();
            match answered {
                Ok(colo) => {
                    self.state().answered.push(Answered {
                        stream: index,
                        start: start - self.started,
                        end: end - self.started,
                        bytes,
                    });
                    update(self.partial, |p| {
                        p.colo = p.colo.take().or(colo);
                        p.bytes[1] += bytes;
                        p.requests[1] += 1;
                    });
                    chunk = next_chunk(&config.plan.upload, bytes, end - start);
                }
                Err(fault) => {
                    let stopped = {
                        let mut state = self.state();
                        state.lost += bytes;
                        state.stopped.is_some()
                    };
                    if stopped
                        || !retry(self.partial, Direction::Upload, &fault, config.plan.retries)
                    {
                        return Some(fault);
                    }
                    client = match connect(config, self.partial).await {
                        Ok(client) => client,
                        Err(fault) => return Some(fault),
                    };
                    chunk = config.plan.upload.min_chunk;
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::Rtt;
    use axum::{
        Router,
        body::Body,
        extract::{ConnectInfo, Path, Query, State},
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use futures_util::StreamExt;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn sequence_and_upload_budget_match_the_spec() {
        let download: u64 = SEQUENCE.iter().map(|s| s.bytes * u64::from(s.count)).sum();
        assert_eq!(download, 440 * MB);
        assert!(
            SEQUENCE
                .windows(2)
                .all(|pair| pair[0].bytes < pair[1].bytes)
        );
        assert_eq!(MB, 1_000_000);
        // Near the old 290 MB upload sequence, and never past 400 MB with retries.
        assert_eq!(UPLOAD.budget, 300 * MB);
        assert_eq!(UPLOAD.budget + UPLOAD.retry_budget, 400 * MB);
    }

    #[test]
    fn rates_percentiles_and_latency_are_exact() {
        assert_eq!(rate_bps(125_000_000, Duration::from_secs(1)), 1_000_000_000);
        assert_eq!(rate_bps(10 * MB, Duration::from_millis(1600)), 50_000_000);
        assert_eq!(rate_bps(1, Duration::ZERO), 8_000_000);
        assert_eq!(p90(&[]), None);
        assert_eq!(p90(&[7]), Some(7));
        // ceil(0.9 * 11) = 10th of 11; ceil(0.9 * 10) = 9th of 10.
        let eleven: Vec<i64> = (1..=11).rev().collect();
        assert_eq!(p90(&eleven), Some(10));
        assert_eq!(p90(&(1..=10).collect::<Vec<_>>()), Some(9));
        let burst = |received, avg_us| Burst {
            sent: 10,
            received,
            rtt: (received > 0).then_some(Rtt {
                min_us: avg_us,
                avg_us,
                max_us: avg_us,
                mdev_us: 0,
            }),
        };
        assert_eq!(mean_rtt_us(&[]), None);
        assert_eq!(mean_rtt_us(&[burst(0, 0)]), None);
        // (10 x 1000 + 5 x 4000) / 15 = 2000.
        assert_eq!(
            mean_rtt_us(&[burst(10, 1000), burst(5, 4000), burst(0, 0)]),
            Some(2000)
        );
    }

    #[test]
    fn upload_window_counts_answered_bytes_by_their_time_inside() {
        let ms = Duration::from_millis;
        let answered = |stream, start, end, bytes| Answered {
            stream,
            start: ms(start),
            end: ms(end),
            bytes,
        };
        let requests = [
            // Half of this one's time falls after the window opens at 1 s.
            answered(0, 0, 2000, 1000),
            answered(0, 2000, 2500, 700),
            // A third of its time falls before the window closes at 3 s.
            answered(0, 2500, 4000, 600),
            // Warm-up, and a request that starts as the window closes.
            answered(1, 0, 900, 5000),
            answered(1, 3000, 3200, 5000),
            // 1 ms of 400 inside.
            answered(2, 2999, 3399, 4000),
        ];
        // 500 + 700 + 200 + 10, from streams 0 and 2.
        assert_eq!(window_bytes(&requests, ms(1000), ms(3000)), (1410, 2));
        assert_eq!(window_bytes(&requests, ms(1000), ms(1000)), (0, 0));
        assert_eq!(window_bytes(&[], ms(0), ms(3000)), (0, 0));

        let plan = Upload {
            min_chunk: 1000,
            max_chunk: 50_000,
            request_time: ms(500),
            ..UPLOAD
        };
        assert_eq!(next_chunk(&plan, 10_000, ms(1000)), 5000);
        assert_eq!(next_chunk(&plan, 10_000, ms(250)), 20_000);
        assert_eq!(next_chunk(&plan, 10_000, ms(50)), 50_000);
        assert_eq!(next_chunk(&plan, 1000, ms(5000)), 1000);
        assert_eq!(next_chunk(&plan, 1000, Duration::ZERO), 50_000);
    }

    #[test]
    fn ipv4_addresses_come_first_and_ipv6_only_hosts_keep_theirs() {
        let addr = |s: &str| s.parse::<SocketAddr>().unwrap();
        let (v6a, v6b) = (addr("[2606:4700::1]:0"), addr("[2606:4700::2]:0"));
        let (v4a, v4b) = (addr("104.16.0.1:0"), addr("104.16.0.2:0"));
        assert_eq!(ipv4_first([v6a, v4a, v6b, v4b]), [v4a, v4b, v6a, v6b]);
        assert_eq!(ipv4_first([v6b, v6a]), [v6b, v6a]);
    }

    #[test]
    fn speed_url_is_validated() {
        assert_eq!(base_url(DEFAULT_URL).unwrap(), DEFAULT_URL);
        assert_eq!(
            base_url("http://127.0.0.1:8099/").unwrap(),
            "http://127.0.0.1:8099"
        );
        assert_eq!(
            base_url("https://speed.example/prefix/").unwrap(),
            "https://speed.example/prefix"
        );
        for invalid in [
            "",
            "speed.cloudflare.com",
            "ftp://speed.cloudflare.com",
            "file:///tmp/x",
            "https://user:pass@speed.cloudflare.com",
            "https://speed.cloudflare.com/?bytes=1",
            "https://speed.cloudflare.com/#x",
        ] {
            assert!(base_url(invalid).is_err(), "{invalid}");
        }
    }

    /// Connects a client once. Over loopback hyper's fresh connect can beat a
    /// connection on its way back to the pool, so a client's later connects
    /// wait instead and the returned connection always wins, as over a real
    /// link. A fresh client connects at once, so retries still get fresh
    /// connections, and a connection that is not reused stalls its request.
    #[derive(Clone, Default)]
    pub(super) struct OneConnection(Arc<std::sync::atomic::AtomicBool>);
    impl<S> tower::Layer<S> for OneConnection {
        type Service = OneConnectionService<S>;
        fn layer(&self, inner: S) -> Self::Service {
            OneConnectionService {
                inner,
                connected: self.0.clone(),
            }
        }
    }
    #[derive(Clone)]
    pub(super) struct OneConnectionService<S> {
        inner: S,
        connected: Arc<std::sync::atomic::AtomicBool>,
    }
    impl<S, R> tower::Service<R> for OneConnectionService<S>
    where
        S: tower::Service<R>,
        S::Future: Send + 'static,
        S::Response: Send + 'static,
        S::Error: Send + 'static,
    {
        type Response = S::Response;
        type Error = S::Error;
        type Future =
            std::pin::Pin<Box<dyn Future<Output = Result<S::Response, S::Error>> + Send + 'static>>;
        fn poll_ready(
            &mut self,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), S::Error>> {
            self.inner.poll_ready(cx)
        }
        fn call(&mut self, request: R) -> Self::Future {
            if self.connected.swap(true, Ordering::SeqCst) {
                return Box::pin(std::future::pending());
            }
            Box::pin(self.inner.call(request))
        }
    }

    /// A request as the fixture saw it: direction, client port, body or
    /// requested bytes, and whether it was left unanswered.
    #[derive(Debug, Clone, Copy)]
    struct Seen {
        up: bool,
        port: u16,
        bytes: u64,
        hung: bool,
    }
    #[derive(Clone, Default)]
    struct Fixture {
        seen: Arc<Mutex<Vec<Seen>>>,
        downloads: Arc<AtomicU32>,
        uploads: Arc<AtomicU32>,
    }
    impl Fixture {
        fn saw(&self, seen: Seen) {
            self.seen.lock().unwrap().push(seen);
        }
    }
    /// Upload bodies in `paced` and `flaky` modes are read at this rate.
    const PACE: u64 = 2_000_000;
    #[derive(serde::Deserialize)]
    struct Down {
        bytes: usize,
    }
    /// Modes by path prefix. An empty download, which opens an upload
    /// connection, always answers. ok; slow (each download body and upload
    /// answer waits 600 ms); fail (downloads answer HTTP 500); short (truncated
    /// downloads); badcolo; hang (downloads never answer); paced (uploads read
    /// at `PACE`); flaky (paced, and the first download and second upload never
    /// answer); upstall (the second upload never answers); upfail (uploads
    /// answer HTTP 500).
    async fn server(fixture: Fixture) -> String {
        async fn down(
            State(fixture): State<Fixture>,
            ConnectInfo(peer): ConnectInfo<SocketAddr>,
            Path(mode): Path<String>,
            Query(q): Query<Down>,
            request: axum::http::HeaderMap,
        ) -> Response {
            let referer = request.get("referer").and_then(|v| v.to_str().ok());
            if !referer
                .is_some_and(|r| r.starts_with("http://") && r.ends_with(&format!("/{mode}/")))
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            let hung = q.bytes > 0
                && (mode == "hang"
                    || mode == "flaky" && fixture.downloads.fetch_add(1, Ordering::SeqCst) == 0);
            fixture.saw(Seen {
                up: false,
                port: peer.port(),
                bytes: q.bytes as u64,
                hung,
            });
            if hung {
                return std::future::pending().await;
            }
            let headers = [("cf-meta-colo", "SBX"), ("cf-meta-ip", "203.0.113.9")];
            match mode.as_str() {
                "badcolo" => ([("cf-meta-colo", "not a colo")], vec![0u8; q.bytes]).into_response(),
                _ if q.bytes == 0 => (headers, "").into_response(),
                "fail" => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                "short" => (headers, vec![0u8; q.bytes / 2]).into_response(),
                "slow" => {
                    let body = futures_util::stream::once(async move {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        Ok::<_, std::convert::Infallible>(Bytes::from(vec![0u8; q.bytes]))
                    });
                    (headers, Body::from_stream(body)).into_response()
                }
                _ => (headers, vec![0u8; q.bytes]).into_response(),
            }
        }
        async fn up(
            State(fixture): State<Fixture>,
            ConnectInfo(peer): ConnectInfo<SocketAddr>,
            Path(mode): Path<String>,
            body: Body,
        ) -> Response {
            let paced = matches!(mode.as_str(), "paced" | "flaky");
            let started = tokio::time::Instant::now();
            let mut stream = body.into_data_stream();
            let mut received = 0u64;
            while let Some(chunk) = stream.next().await {
                received += chunk.unwrap().len() as u64;
                if paced {
                    let due = Duration::from_nanos(received * 1_000_000_000 / PACE);
                    tokio::time::sleep_until(started + due).await;
                }
            }
            assert!(received > 0);
            let second = fixture.uploads.fetch_add(1, Ordering::SeqCst) == 1;
            let hung = second && matches!(mode.as_str(), "flaky" | "upstall");
            fixture.saw(Seen {
                up: true,
                port: peer.port(),
                bytes: received,
                hung,
            });
            match mode.as_str() {
                _ if hung => std::future::pending().await,
                "upfail" => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                "slow" => tokio::time::sleep(Duration::from_millis(600)).await,
                _ => (),
            }
            let colo = if mode == "badcolo" {
                "not a colo"
            } else {
                "SBX"
            };
            ([("cf-meta-colo", colo)], "ok").into_response()
        }
        let app = Router::new()
            .route("/{mode}/__down", get(down))
            .route("/{mode}/__up", post(up))
            .with_state(fixture)
            .layer(axum::extract::DefaultBodyLimit::disable());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap()
        });
        format!("http://{address}")
    }
    static STEPS: [Step; 3] = [
        Step {
            bytes: 1000,
            count: 2,
        },
        Step {
            bytes: 2000,
            count: 1,
        },
        Step {
            bytes: 4000,
            count: 1,
        },
    ];
    async fn test(mode: &str, tune: fn(&mut Plan)) -> (SpeedTest, Vec<Seen>) {
        let fixture = Fixture::default();
        let base = server(fixture.clone()).await;
        let mut plan = Plan {
            steps: &STEPS,
            slow_request: Duration::from_millis(500),
            upload: Upload {
                streams: 3,
                min_chunk: 1000,
                max_chunk: 5000,
                request_time: Duration::from_millis(50),
                warmup: Duration::ZERO,
                duration: Duration::from_secs(1),
                budget: 60_000,
                retry_budget: 20_000,
            },
            stall: Duration::from_secs(1),
            retries: 2,
            cap: Duration::from_secs(20),
            latency_probes: network::PROBES,
        };
        tune(&mut plan);
        let config = SpeedConfig {
            base: base_url(&format!("{base}/{mode}")).unwrap(),
            latency_target: "127.0.0.1".parse().unwrap(),
            interval: Duration::from_secs(MIN_INTERVAL_S),
            plan,
        };
        let test = run(&config).await;
        let seen = fixture.seen.lock().unwrap().clone();
        (test, seen)
    }
    /// Distinct client ports of the uploads, or of the non-empty downloads.
    fn connections(seen: &[Seen], up: bool) -> BTreeSet<u16> {
        seen.iter()
            .filter(|s| s.up == up && (up || s.bytes > 0))
            .map(|s| s.port)
            .collect()
    }
    /// Paced streams for 1.5 s with a budget they cannot reach.
    fn paced(plan: &mut Plan) {
        plan.stall = Duration::from_millis(400);
        plan.upload = Upload {
            min_chunk: 10_000,
            max_chunk: 200_000,
            request_time: Duration::from_millis(100),
            warmup: Duration::from_millis(200),
            duration: Duration::from_millis(1500),
            budget: 100 * MB,
            ..plan.upload
        };
    }

    #[tokio::test]
    async fn immediately_finished_direction_keeps_one_loaded_sample() {
        let done = CancellationToken::new();
        done.cancel();
        let partial = Mutex::new(Partial::default());
        loaded_latency(
            "127.0.0.1".parse().unwrap(),
            network::PROBES,
            &done,
            Direction::Download,
            &partial,
        )
        .await;
        let partial = partial.into_inner().unwrap();
        assert_eq!(partial.loaded[0].len(), 1);
        assert!(mean_rtt_us(&partial.loaded[0]).is_some());
        assert!(partial.loaded[1].is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn runner_measures_every_outcome_against_a_loopback_server() {
        let [ok, fast, slow, fail, short, badcolo] = futures_util::future::join_all([
            test("ok", |_| ()),
            test("ok", |plan| plan.upload.warmup = Duration::from_secs(10)),
            test("slow", |_| ()),
            test("fail", |_| ()),
            test("short", |_| ()),
            test("badcolo", |_| ()),
        ])
        .await
        .try_into()
        .unwrap();

        let (ok, seen) = ok;
        let Verdict::Ok {
            download_bps,
            upload_bps,
        } = ok.verdict
        else {
            panic!("{ok:?}")
        };
        assert!(download_bps > 0 && upload_bps > 0, "{ok:?}");
        // Uploads spend the whole budget, every body answered.
        assert_eq!((ok.download_bytes, ok.upload_bytes), (8000, 60_000));
        assert_eq!(ok.colo.as_deref(), Some("SBX"));
        // Real ping to loopback: one idle burst, and at least one burst per direction.
        for latency in [
            ok.idle_latency_us,
            ok.download_loaded_latency_us,
            ok.upload_loaded_latency_us,
        ] {
            assert!(latency.is_some_and(|us| us < 1_000_000), "{ok:?}");
        }
        assert!(ok.ended_ms >= ok.started_ms);
        // Three streams on three connections, each opened by an empty download
        // and kept for every body after it.
        let uploads = connections(&seen, true);
        assert_eq!(uploads.len(), 3, "{seen:?}");
        assert!(seen.iter().filter(|s| s.up).count() > 3, "{seen:?}");
        let opened: BTreeSet<_> = (seen.iter())
            .filter(|s| !s.up && s.bytes == 0)
            .map(|s| s.port)
            .collect();
        assert_eq!(opened, uploads);
        assert_eq!(connections(&seen, false).len(), 1, "{seen:?}");

        // A link that spends the budget before the warm-up ends still measures
        // the second half of its upload.
        let (fast, _) = fast;
        assert!(
            matches!(fast.verdict, Verdict::Ok { upload_bps, .. } if upload_bps > 0),
            "{fast:?}"
        );
        assert_eq!(fast.upload_bytes, 60_000);

        // Each slow first download step ends the download, and the 1 s upload
        // window fits two 600 ms requests per stream.
        let (slow, _) = slow;
        let Verdict::Ok {
            download_bps,
            upload_bps,
        } = slow.verdict
        else {
            panic!("{slow:?}")
        };
        assert_eq!((slow.download_bytes, slow.upload_bytes), (2000, 6000));
        // Download timing starts when the headers reach the runner, after the
        // fixture's sleep has begun. Only the 500 ms slow_request bound that
        // stopped the direction holds: under 16 kb/s.
        assert!(download_bps < 16_000, "{slow:?}");
        // Each answer comes at least 600 ms after its 1000 byte body started:
        // three streams can carry at most 40 kb/s.
        assert!(upload_bps > 0 && upload_bps <= 40_000, "{slow:?}");

        // Every attempt gets a fresh connection, and retries stop at the plan's two.
        let (fail, seen) = fail;
        assert_eq!(
            fail.verdict,
            Verdict::Failed(
                "download: http 500: 1000 byte request: HTTP status server error (500 Internal Server Error) (download 0 bytes in 0 requests, 2 retries; upload 0 bytes in 0 requests, 0 retries)".into()
            )
        );
        assert_eq!(seen.len(), 3, "{seen:?}");
        assert_eq!(connections(&seen, false).len(), 3, "{seen:?}");
        assert_eq!((fail.download_bytes, fail.upload_bytes), (0, 0));
        assert!(fail.download_loaded_latency_us.is_some(), "{fail:?}");
        assert_eq!(fail.upload_loaded_latency_us, None);

        let (short, _) = short;
        assert_eq!(
            short.verdict,
            Verdict::Failed(
                "download: short body: 1000 byte request: received 500 of 1000 bytes (download 1500 bytes in 0 requests, 2 retries; upload 0 bytes in 0 requests, 0 retries)".into()
            )
        );
        assert_eq!(short.download_bytes, 1500);

        let (badcolo, _) = badcolo;
        assert!(matches!(badcolo.verdict, Verdict::Ok { .. }), "{badcolo:?}");
        assert_eq!(badcolo.colo, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stalls_retry_on_fresh_connections_and_failures_keep_their_reason() {
        let [timeout, stalled, flaky, paced, upstall, upfail] = futures_util::future::join_all([
            test("hang", |plan| {
                plan.cap = Duration::from_secs(3);
                plan.stall = Duration::from_millis(500);
                plan.retries = 10;
            }),
            test("hang", |plan| plan.stall = Duration::from_millis(300)),
            test("flaky", paced),
            test("paced", paced),
            test("upstall", |plan| plan.retries = 0),
            test("upfail", |_| ()),
        ])
        .await
        .try_into()
        .unwrap();

        // The cap names the phase it stopped, the progress and the last error.
        let (timeout, _) = timeout;
        let Verdict::Timeout(reason) = &timeout.verdict else {
            panic!("{timeout:?}")
        };
        assert!(
            reason.starts_with(
                "download: timeout: no result within 3s (download 0 bytes in 0 requests, "
            ),
            "{reason}"
        );
        assert!(
            reason.ends_with("; upload 0 bytes in 0 requests, 0 retries; last error: stall: no progress for 500ms)"),
            "{reason}"
        );
        let elapsed = timeout.ended_ms - timeout.started_ms;
        assert!((3000..4500).contains(&elapsed), "{timeout:?}");
        assert_eq!((timeout.download_bytes, timeout.upload_bytes), (0, 0));
        assert!(timeout.idle_latency_us.is_some());

        let (stalled, seen) = stalled;
        assert_eq!(
            stalled.verdict,
            Verdict::Failed(
                "download: stall: 1000 byte request: no progress for 300ms (download 0 bytes in 0 requests, 2 retries; upload 0 bytes in 0 requests, 0 retries)".into()
            )
        );
        assert_eq!(connections(&seen, false).len(), 3, "{seen:?}");

        // One stalled download and one stalled upload each recover on a fresh
        // connection; the hung upload connection carried nothing else.
        let (flaky, seen) = flaky;
        let Verdict::Ok { upload_bps, .. } = flaky.verdict else {
            panic!("{flaky:?}")
        };
        assert_eq!(flaky.download_bytes, 8000);
        assert_eq!(connections(&seen, false).len(), 2, "{seen:?}");
        assert_eq!(connections(&seen, true).len(), 4, "{seen:?}");
        let hung = seen.iter().find(|s| s.up && s.hung).unwrap();
        assert_eq!(
            seen.iter().filter(|s| s.up && s.port == hung.port).count(),
            1
        );
        assert!(upload_bps <= 3 * PACE as i64 * 8, "{flaky:?}");

        // Three paced streams can carry at most 48 Mb/s, however much the
        // runner's socket buffers took, and the 1.5 s limit ends the upload
        // long before its 100 MB budget.
        let (paced, seen) = paced;
        let Verdict::Ok { upload_bps, .. } = paced.verdict else {
            panic!("{paced:?}")
        };
        let ceiling = 3 * PACE as i64 * 8;
        assert!(
            upload_bps <= ceiling && upload_bps >= ceiling * 7 / 10,
            "{paced:?}"
        );
        assert!(paced.upload_bytes < 10 * MB as i64, "{paced:?}");
        assert_eq!(connections(&seen, true).len(), 3, "{seen:?}");

        // Without retries a stalled stream ends, and the other two still measure.
        let (upstall, seen) = upstall;
        assert!(matches!(upstall.verdict, Verdict::Ok { .. }), "{upstall:?}");
        let hung = seen.iter().find(|s| s.up && s.hung).unwrap();
        assert_eq!(upstall.upload_bytes, 60_000 - hung.bytes as i64);
        assert_eq!(connections(&seen, true).len(), 3, "{seen:?}");

        // Too few streams measured fails the test after the shared retries.
        let (upfail, seen) = upfail;
        assert_eq!(
            upfail.verdict,
            Verdict::Failed(
                "upload: http 500: 0 of 3 streams measured: HTTP status server error (500 Internal Server Error) (download 8000 bytes in 4 requests, 0 retries; upload 0 bytes in 0 requests, 2 retries)".into()
            )
        );
        assert_eq!(connections(&seen, true).len(), 5, "{seen:?}");
        assert_eq!(seen.iter().filter(|s| s.up).count(), 5, "{seen:?}");
    }

    #[test]
    fn plan_and_headers_never_carry_addresses() {
        let mut headers = HeaderMap::new();
        headers.insert("cf-meta-ip", "203.0.113.9".parse().unwrap());
        assert_eq!(colo(&headers), None);
        headers.insert("cf-meta-colo", "EWR".parse().unwrap());
        assert_eq!(colo(&headers).as_deref(), Some("EWR"));
        headers.insert("cf-meta-colo", "".parse().unwrap());
        assert_eq!(colo(&headers), None);
    }
}
