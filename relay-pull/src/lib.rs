//! Layer 1 relay pull daemon (docs/relay-pull.md): pull events from the relay,
//! download their media, store both locally, then ack them on the relay.
//!
//! Per page, in this order, so a crash at any point loses nothing:
//! 1. fetch the page after the persisted cursor;
//! 2. download every `r2_keys` file (temp file, fsync, rename);
//! 3. in one SQLite transaction, insert events, their dispatch rows and media,
//!    and advance the cursor;
//! 4. only then ack the page's events and every stored event not yet acked.
//!
//! A crash before 3 refetches the same page; a crash before 4 acks next cycle.
//! An event whose media keeps failing stops the page at that event until its
//! fifth try, then is stored without the media and dead-lettered.
pub mod api;
pub mod dispatch;
pub mod jwt;
pub mod media;
pub mod store;

use anyhow::{Context, Result, anyhow, ensure};
use factory_db::Scope;
use media::Downloaded;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fmt,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use store::{Page, Store};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

pub const AGENT: &str = concat!("factory-relay-pull/", env!("CARGO_PKG_VERSION"));
/// The relay's page maximum.
pub const PAGE_LIMIT: u32 = 100;
/// The relay's maximum ids per ack.
pub const ACK_CHUNK: i64 = 1000;
/// Failed media tries before an event is stored without that media.
pub const POISON_ATTEMPTS: i64 = 5;
/// The relay's payload limit plus slack for its JSON framing.
pub const MAX_PAYLOAD: usize = 1024 * 1024 + 4096;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Loop timings. Tests shorten them; production uses `Default`.
#[derive(Debug, Clone)]
pub struct Timing {
    pub interval: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub request_timeout: Duration,
    pub media_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(10),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(300),
            request_timeout: Duration::from_secs(30),
            media_timeout: Duration::from_secs(120),
        }
    }
}

/// One failed relay request or step. `status` is the HTTP status, if any.
#[derive(Debug)]
pub struct Failure {
    pub status: Option<u16>,
    pub message: String,
    pub retry_after: Option<Duration>,
}

impl Failure {
    fn local(error: anyhow::Error) -> Self {
        Self {
            status: None,
            message: format!("{error:#}"),
            retry_after: None,
        }
    }

    /// 401 (key or token refused) and 503 (relay not configured) need an operator.
    pub fn loud(&self) -> bool {
        matches!(self.status, Some(401 | 503))
    }

    /// Failures of the relay as a whole say nothing about one event's media.
    fn relay_wide(&self) -> bool {
        self.loud() || self.status == Some(429)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.status {
            Some(status) => write!(f, "HTTP {status}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::local(error)
    }
}

/// Full-jitter exponential backoff between `min` and a ceiling that doubles
/// per consecutive failure up to `max`. `Retry-After` is a floor, capped at `max`.
pub struct Backoff {
    failures: u32,
    state: u64,
}

impl Backoff {
    pub fn new(seed: u64) -> Self {
        Self {
            failures: 0,
            state: seed | 1,
        }
    }

    fn unit(&mut self) -> f64 {
        // xorshift64*: jitter only, not security.
        self.state ^= self.state >> 12;
        self.state ^= self.state << 25;
        self.state ^= self.state >> 27;
        (self.state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    pub fn next(&mut self, timing: &Timing, after: Option<Duration>) -> Duration {
        let ceiling = timing
            .backoff_min
            .saturating_mul(1u32 << self.failures.min(16))
            .min(timing.backoff_max);
        self.failures = self.failures.saturating_add(1);
        let span = ceiling.saturating_sub(timing.backoff_min);
        let delay = timing.backoff_min + span.mul_f64(self.unit());
        match after {
            Some(after) => delay.max(after.min(timing.backoff_max)),
            None => delay,
        }
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }
}

/// What `/healthz` reports about the pull loop.
#[derive(Debug, Default, Clone, serde::Serialize)]
pub struct Status {
    pub last_success_ms: Option<i64>,
    pub last_attempt_ms: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_ms: Option<i64>,
    pub consecutive_failures: u32,
    /// The relay's own queue, from `/api/relay/stats` each cycle (best effort).
    pub relay: Option<RelayStats>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct RelayStats {
    pub max_id: i64,
    pub unacked: i64,
    pub lag_ms: Option<i64>,
}

pub struct Relay {
    client: reqwest::Client,
    base: reqwest::Url,
    signer: jwt::Signer,
    timing: Timing,
}

impl Relay {
    /// Plain http only to loopback, so tokens never cross a network unencrypted.
    pub fn new(base: &str, signer: jwt::Signer, timing: Timing) -> Result<Self> {
        let base = reqwest::Url::parse(base)?;
        let loopback = matches!(base.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
        ensure!(
            base.scheme() == "https" || (base.scheme() == "http" && loopback),
            "relay URL must be https (http only for loopback)"
        );
        ensure!(
            base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "relay URL must not carry credentials, a query or a fragment"
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(AGENT)
            .build()?;
        Ok(Self {
            client,
            base,
            signer,
            timing,
        })
    }

    pub fn seed(&self) -> u64 {
        self.signer.seed()
    }

    fn endpoint(&self, path: &[&str]) -> Result<reqwest::Url> {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .ok()
            .context("relay URL cannot be a base")?
            .pop_if_empty()
            .extend(path);
        Ok(url)
    }

    /// Send with a freshly minted token; non-2xx becomes a `Failure` carrying
    /// the relay's `error` text. No URL, header or token reaches the message.
    async fn send(&self, request: reqwest::RequestBuilder) -> Result<reqwest::Response, Failure> {
        let token = self.signer.mint(now_ms() / 1000)?;
        let response = request
            .bearer_auth(token)
            .send()
            .await
            .map_err(|error| Failure::local(anyhow!(kind(&error))))?;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok())
            .map(Duration::from_secs);
        let body = read_limited(response, 65_536).await.unwrap_or_default();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let message: String = value["error"]
            .as_str()
            .unwrap_or("no error message")
            .chars()
            .take(200)
            .collect();
        Err(Failure {
            status: Some(status.as_u16()),
            message,
            retry_after,
        })
    }

    pub async fn events(&self, after_id: i64) -> Result<Page, Failure> {
        let mut url = self.endpoint(&["api", "relay", "events"])?;
        url.query_pairs_mut()
            .append_pair("after_id", &after_id.to_string())
            .append_pair("limit", &PAGE_LIMIT.to_string());
        let response = self
            .send(self.client.get(url).timeout(self.timing.request_timeout))
            .await?;
        let body = read_limited(response, 64 * 1024 * 1024)
            .await
            .map_err(Failure::local)?;
        let page: Page =
            serde_json::from_slice(&body).context("events response is not the relay page shape")?;
        check_page(&page, after_id)?;
        Ok(page)
    }

    pub async fn stats(&self) -> Result<RelayStats, Failure> {
        let response = self
            .send(
                self.client
                    .get(self.endpoint(&["api", "relay", "stats"])?)
                    .timeout(self.timing.request_timeout),
            )
            .await?;
        let body = read_limited(response, 65_536)
            .await
            .map_err(Failure::local)?;
        Ok(serde_json::from_slice(&body).context("stats response is not the relay shape")?)
    }

    pub async fn ack(&self, ids: &[i64]) -> Result<i64, Failure> {
        let response = self
            .send(
                self.client
                    .post(self.endpoint(&["api", "relay", "events", "ack"])?)
                    .json(&serde_json::json!({ "ids": ids }))
                    .timeout(self.timing.request_timeout),
            )
            .await?;
        let body = read_limited(response, 65_536)
            .await
            .map_err(Failure::local)?;
        let value: serde_json::Value =
            serde_json::from_slice(&body).context("ack response is not JSON")?;
        if value["ok"] != true {
            return Err(anyhow!("ack response is not ok").into());
        }
        Ok(value["acked"].as_i64().unwrap_or(0))
    }

    /// Stream one media file to `destination`: temp file, byte count and
    /// content-length check, fsync, atomic rename.
    pub async fn download(
        &self,
        key: &str,
        relay_event_id: i64,
        root: &std::path::Path,
    ) -> Result<Downloaded, Failure> {
        let relative = media::relative_path(key)?;
        let destination = media::prepare(root, &relative)?;
        let mut response = self
            .send(
                self.client
                    .get(media::url(&self.base, key)?)
                    .timeout(self.timing.media_timeout),
            )
            .await?;
        let declared = response.content_length();
        media::check_length(declared)?;
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                .map(|v| v.chars().take(256).collect::<String>())
        };
        let content_type = header(reqwest::header::CONTENT_TYPE)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "application/octet-stream".into());
        let etag = header(reqwest::header::ETAG);
        let (partial, mut file) = media::Partial::create(&destination, &self.signer.uuid_v4()?)?;
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| Failure::local(anyhow!(kind(&error))))?
        {
            size += chunk.len() as u64;
            if size > media::MAX_BYTES {
                return Err(anyhow!("media {key} exceeds {} bytes", media::MAX_BYTES).into());
            }
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(anyhow::Error::from)?;
        }
        if let Some(declared) = declared
            && size != declared
        {
            return Err(
                anyhow!("media {key} is {size} bytes, content-length said {declared}").into(),
            );
        }
        let destination_for_rename = destination.clone();
        tokio::task::spawn_blocking(move || partial.persist(file, &destination_for_rename))
            .await
            .map_err(anyhow::Error::from)??;
        Ok(Downloaded {
            key: key.into(),
            relay_event_id,
            path: relative.to_string_lossy().into_owned(),
            size: size as i64,
            sha256: media::hex(&hasher.finalize()),
            content_type,
            etag,
        })
    }
}

fn kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "relay request timed out"
    } else if error.is_connect() {
        "relay connect failed"
    } else if error.is_body() || error.is_decode() {
        "relay response body failed"
    } else {
        "relay request failed"
    }
}

async fn read_limited(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| anyhow!(kind(&e)))? {
        ensure!(
            body.len() + chunk.len() <= limit,
            "relay response over {limit} bytes"
        );
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The relay's contract: ascending ids after the cursor, `next_after_id` the
/// last id (or the cursor when empty), at most one page.
pub fn check_page(page: &Page, after_id: i64) -> Result<()> {
    ensure!(
        page.events.len() <= PAGE_LIMIT as usize,
        "page has more than {PAGE_LIMIT} events"
    );
    let mut previous = after_id;
    for event in &page.events {
        ensure!(
            event.id > previous,
            "event ids must ascend after the cursor ({} after {previous})",
            event.id
        );
        previous = event.id;
        ensure!(
            !event.source.is_empty() && event.source.len() <= 64,
            "event {} source",
            event.id
        );
        ensure!(
            !event.event_type.is_empty() && event.event_type.len() <= 256,
            "event {} event_type",
            event.id
        );
        ensure!(
            event.received_at_ms >= 0,
            "event {} received_at_ms",
            event.id
        );
        ensure!(
            event.payload.get().trim_start().starts_with('{'),
            "event {} payload is not an object",
            event.id
        );
        ensure!(
            event.payload.get().len() <= MAX_PAYLOAD,
            "event {} payload over {MAX_PAYLOAD} bytes",
            event.id
        );
        ensure!(
            event.external_id.as_ref().is_none_or(|v| v.len() <= 256),
            "event {} external_id over 256 bytes",
            event.id
        );
        ensure!(
            event.dedup_key.as_ref().is_none_or(|v| v.len() <= 300),
            "event {} dedup_key over 300 bytes",
            event.id
        );
        ensure!(
            event.acked_at_ms.is_none_or(|ms| ms >= 0),
            "event {} acked_at_ms",
            event.id
        );
        for key in &event.r2_keys {
            media::validate_key(key).with_context(|| format!("event {} r2_keys", event.id))?;
        }
    }
    ensure!(
        page.next_after_id == previous,
        "next_after_id {} does not match the page",
        page.next_after_id
    );
    Ok(())
}

pub struct Puller {
    pub relay: Arc<Relay>,
    pub store: Arc<Store>,
    pub media_root: PathBuf,
    pub status: Arc<Mutex<Status>>,
}

/// Step 2's result for one page.
#[derive(Debug, Default)]
pub struct PageMedia {
    pub files: Vec<Downloaded>,
    /// Events stored without some media after `POISON_ATTEMPTS` tries.
    pub poisoned: HashMap<i64, String>,
    /// The index of the first event whose media failed (and is not yet
    /// poisoned): only the events before it are committed this cycle.
    pub stop: Option<(usize, Failure)>,
}

impl Puller {
    /// A recorded file whose size and SHA-256 still match, or a fresh download.
    async fn fetch(
        &self,
        key: &str,
        relay_event_id: i64,
        known: &[Downloaded],
    ) -> Result<Downloaded, Failure> {
        if let Some(record) = known.iter().find(|k| k.key == key) {
            let path = self.media_root.join(&record.path);
            let intact = tokio::task::spawn_blocking(move || media::digest_file(&path))
                .await
                .map_err(anyhow::Error::from)?
                .is_ok_and(|(size, sha)| size as i64 == record.size && sha == record.sha256);
            if intact {
                debug!(key, "media already downloaded");
                return Ok(record.clone());
            }
        }
        let file = self
            .relay
            .download(key, relay_event_id, &self.media_root)
            .await?;
        debug!(key, size = file.size, "media downloaded");
        Ok(file)
    }

    /// Step 2: download every media key of the page, skipping files already
    /// recorded intact. A failed event counts one ingest attempt and stops the
    /// page there; on its `POISON_ATTEMPTS`th try it is poisoned instead and
    /// the page goes on without its failed media.
    pub async fn download_media(&self, page: &Page) -> Result<PageMedia, Failure> {
        let keys: Vec<String> = page
            .events
            .iter()
            .flat_map(|e| e.r2_keys.iter().cloned())
            .collect();
        let mut result = PageMedia::default();
        if keys.is_empty() {
            return Ok(result);
        }
        let known = self.store.known_media(&Scope::default(), keys).await?;
        for (index, event) in page.events.iter().enumerate() {
            let mut failed: Vec<(String, Failure)> = Vec::new();
            for key in &event.r2_keys {
                if result.files.iter().any(|f| &f.key == key) {
                    continue;
                }
                match self.fetch(key, event.id, &known).await {
                    Ok(file) => result.files.push(file),
                    Err(failure) if failure.relay_wide() => {
                        result.stop = Some((index, failure));
                        return Ok(result);
                    }
                    Err(failure) => failed.push((key.clone(), failure)),
                }
            }
            if failed.is_empty() {
                continue;
            }
            let error = format!(
                "media: {}",
                failed
                    .iter()
                    .map(|(key, failure)| format!("{key}: {failure}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
            let attempts = self
                .store
                .record_ingest_failure(&Scope::default(), event.id, error.clone(), now_ms())
                .await?;
            if attempts >= POISON_ATTEMPTS {
                error!(relay_id = event.id, attempts, %error, "media keeps failing; storing the event without it as a dead letter");
                result.poisoned.insert(event.id, error);
            } else {
                let (_, failure) = failed.swap_remove(0);
                result.stop = Some((index, failure));
                return Ok(result);
            }
        }
        Ok(result)
    }

    /// Step 4: ack `page` (ids from this page the relay has not acked,
    /// including duplicates by key that have no local row) together with
    /// every stored event not yet acked, in chunks.
    pub async fn ack_pending(&self, mut page: Vec<i64>) -> Result<usize, Failure> {
        let mut total = 0;
        loop {
            let mut ids = self
                .store
                .pending_acks(&Scope::default(), ACK_CHUNK)
                .await?;
            ids.append(&mut page);
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                return Ok(total);
            }
            for chunk in ids.chunks(ACK_CHUNK as usize) {
                let acked = self.relay.ack(chunk).await?;
                self.store
                    .mark_acked(&Scope::default(), chunk.to_vec(), now_ms())
                    .await?;
                debug!(count = chunk.len(), acked, "acked on relay");
                total += chunk.len();
            }
        }
    }

    /// One page through all four steps. Returns whether the relay has more.
    /// When an event's media fails, the events before it are still stored
    /// and acked, then the cycle reports the failure.
    pub async fn cycle(&self) -> Result<bool, Failure> {
        let cursor = self.store.cursor(&Scope::default()).await?;
        let mut page = self.relay.events(cursor).await?;
        let media = self.download_media(&page).await?;
        let has_more = page.has_more && !page.events.is_empty() && media.stop.is_none();
        if let Some((index, _)) = &media.stop {
            page.events.truncate(*index);
        }
        let ack: Vec<i64> = page
            .events
            .iter()
            .filter(|e| e.acked_at_ms.is_none())
            .map(|e| e.id)
            .collect();
        if !page.events.is_empty() {
            let poisoned = media.poisoned.len();
            let outcomes = self
                .store
                .commit(
                    &Scope::default(),
                    cursor,
                    page.events,
                    media.files,
                    media.poisoned,
                    now_ms(),
                )
                .await?;
            let count = |o| outcomes.iter().filter(|(_, x)| *x == o).count();
            info!(
                count = outcomes.len(),
                inserted = count(store::Outcome::Inserted),
                duplicate_id = count(store::Outcome::DuplicateById),
                duplicate_key = count(store::Outcome::DuplicateByKey),
                poisoned,
                "ingested relay events"
            );
        }
        let acked = self.ack_pending(ack).await?;
        if acked > 0 {
            info!(acked, "acked relay events");
        }
        match media.stop {
            Some((_, failure)) => Err(failure),
            None => Ok(has_more),
        }
    }

    /// Refresh `Status::relay`; the relay's stats are advisory.
    pub async fn poll_stats(&self) {
        match self.relay.stats().await {
            Ok(stats) => self.status.lock().unwrap().relay = Some(stats),
            Err(failure) => debug!(%failure, "relay stats unavailable"),
        }
    }
}

async fn pause(duration: Duration, shutdown: &CancellationToken) -> bool {
    tokio::select! {
        _ = shutdown.cancelled() => false,
        _ = tokio::time::sleep(duration) => true,
    }
}

/// Pull until `shutdown`: the next page at once while the relay has more,
/// otherwise after `timing.interval`; backoff after a failure.
pub async fn run(puller: Puller, timing: Timing, shutdown: CancellationToken) {
    let mut backoff = Backoff::new(puller.relay.seed());
    info!(version = AGENT, "relay pull started");
    loop {
        let started = now_ms();
        puller.status.lock().unwrap().last_attempt_ms = Some(started);
        let result = tokio::select! {
            _ = shutdown.cancelled() => break,
            result = async {
                let result = puller.cycle().await;
                puller.poll_stats().await;
                result
            } => result,
        };
        match result {
            Ok(has_more) => {
                if backoff.failures() > 0 {
                    info!("relay pull recovered");
                }
                backoff.reset();
                {
                    let mut status = puller.status.lock().unwrap();
                    status.last_success_ms = Some(now_ms());
                    status.consecutive_failures = 0;
                }
                if !has_more && !pause(timing.interval, &shutdown).await {
                    break;
                }
            }
            Err(failure) => {
                let delay = backoff.next(&timing, failure.retry_after);
                {
                    let mut status = puller.status.lock().unwrap();
                    status.last_error = Some(failure.to_string());
                    status.last_error_ms = Some(now_ms());
                    status.consecutive_failures = backoff.failures();
                }
                let retry_in_ms = delay.as_millis() as u64;
                if failure.loud() {
                    error!(%failure, retry_in_ms, "relay refused the pull; check the key and relay configuration");
                } else if backoff.failures() == 1 {
                    warn!(%failure, retry_in_ms, "relay pull failed; retrying");
                } else {
                    debug!(%failure, retry_in_ms, "relay pull failed; retrying");
                }
                if !pause(delay, &shutdown).await {
                    break;
                }
            }
        }
    }
    info!("relay pull stopped");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_with_jitter_caps_and_resets() {
        let timing = Timing {
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
            ..Timing::default()
        };
        let mut backoff = Backoff::new(42);
        let mut ceilings = Vec::new();
        for attempt in 0..12u32 {
            let delay = backoff.next(&timing, None);
            let ceiling = Duration::from_secs(1u64 << attempt.min(16)).min(timing.backoff_max);
            assert!(
                delay >= timing.backoff_min && delay <= ceiling,
                "{attempt}: {delay:?}"
            );
            ceilings.push(delay);
        }
        assert!(ceilings[11] <= Duration::from_secs(60));
        // Jitter: later delays are not all equal.
        assert!(ceilings[6..].windows(2).any(|w| w[0] != w[1]));
        assert_eq!(backoff.failures(), 12);
        backoff.reset();
        assert_eq!(backoff.next(&timing, None), Duration::from_secs(1));
        // Retry-After is a floor, capped at max.
        assert!(
            Backoff::new(7).next(&timing, Some(Duration::from_secs(30))) >= Duration::from_secs(30)
        );
        assert_eq!(
            Backoff::new(1).next(&timing, Some(Duration::from_secs(3600))),
            timing.backoff_max
        );
    }

    #[test]
    fn relay_url_rules() {
        let signer = || jwt::Signer::from_pem(&jwt::tests::ring_pem()).unwrap();
        for good in [
            "https://relay.devongarbalosa.com",
            "http://127.0.0.1:9",
            "https://r.example/prefix/",
        ] {
            Relay::new(good, signer(), Timing::default()).unwrap();
        }
        for bad in [
            "http://relay.devongarbalosa.com",
            "https://user:pw@relay.example",
            "https://relay.example/?x=1",
            "ftp://relay.example",
        ] {
            assert!(
                Relay::new(bad, signer(), Timing::default()).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn page_contract_checks() {
        let page = |json: &str| serde_json::from_str::<Page>(json).unwrap();
        let event = |id: i64, keys: &str| {
            format!(
                r#"{{"id":{id},"source":"telegram","event_type":"message","received_at_ms":1,"payload":{{"a":1}},"r2_keys":{keys},"acked_at_ms":null}}"#
            )
        };
        let ok = page(&format!(
            r#"{{"events":[{},{}],"next_after_id":3,"has_more":false}}"#,
            event(2, "[]"),
            event(3, r#"["telegram/1/a.jpg"]"#)
        ));
        check_page(&ok, 1).unwrap();
        check_page(
            &page(r#"{"events":[],"next_after_id":7,"has_more":false}"#),
            7,
        )
        .unwrap();
        for (json, after) in [
            (
                format!(
                    r#"{{"events":[{}],"next_after_id":2,"has_more":false}}"#,
                    event(2, "[]")
                ),
                2,
            ),
            (
                format!(
                    r#"{{"events":[{},{}],"next_after_id":3,"has_more":false}}"#,
                    event(3, "[]"),
                    event(2, "[]")
                ),
                0,
            ),
            (
                format!(
                    r#"{{"events":[{}],"next_after_id":9,"has_more":false}}"#,
                    event(2, "[]")
                ),
                0,
            ),
            (
                format!(
                    r#"{{"events":[{}],"next_after_id":2,"has_more":false}}"#,
                    event(2, r#"["../etc/passwd"]"#)
                ),
                0,
            ),
            (
                format!(
                    r#"{{"events":[{}],"next_after_id":2,"has_more":false}}"#,
                    event(2, r#"["/abs"]"#)
                ),
                0,
            ),
        ] {
            assert!(check_page(&page(&json), after).is_err(), "{json}");
        }
        // Size guards, each at and one past its limit.
        let sized = |payload: &str, external: usize, dedup: usize| {
            page(&format!(
                r#"{{"events":[{{"id":1,"source":"telegram","event_type":"m","received_at_ms":1,"payload":{payload},"r2_keys":[],"acked_at_ms":null,"external_id":"{}","dedup_key":"{}","media_error":null}}],"next_after_id":1,"has_more":false}}"#,
                "e".repeat(external),
                "d".repeat(dedup)
            ))
        };
        let payload = |len: usize| format!(r#"{{"a":"{}"}}"#, "x".repeat(len - 8));
        check_page(&sized(&payload(MAX_PAYLOAD), 256, 300), 0).unwrap();
        for bad in [
            sized(&payload(MAX_PAYLOAD + 1), 1, 1),
            sized("{}", 257, 1),
            sized("{}", 1, 301),
        ] {
            assert!(check_page(&bad, 0).is_err());
        }
        // Payload bytes are kept exactly.
        let raw = r#"{"events":[{"id":1,"source":"resend","event_type":"email.received","received_at_ms":5,"payload":{ "z": 1.50, "a": [ ] },"r2_keys":[],"acked_at_ms":9}],"next_after_id":1,"has_more":false}"#;
        assert_eq!(
            page(raw).events[0].payload.get(),
            r#"{ "z": 1.50, "a": [ ] }"#
        );
    }
}
