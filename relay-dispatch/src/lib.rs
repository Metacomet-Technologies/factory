//! One webhook attempt per dispatch lease. Relay-pull alone owns retries/DLQ.
use anyhow::{Context, Result, ensure};
use axum::{Json, Router, extract::State, routing::get};
use futures_util::future::join_all;
use reqwest::{Client, Url, header::HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio_util::sync::CancellationToken;

pub const BODY_LIMIT: usize = 256 * 1024;
const LEASE_MS: i64 = 120_000;
const LIMIT: usize = 10;

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub dispatch: DispatchConfig,
    telegram: Telegram,
    resend: Resend,
    routes: BTreeMap<String, RouteConfig>,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DispatchConfig {
    pub socket: PathBuf,
    pub poll_interval_ms: u64,
    pub healthz_addr: SocketAddr,
    unmatched: String,
    unconfigured_route: String,
}

impl Default for DispatchConfig {
    fn default() -> Self {
        Self {
            socket: "/run/factory-relay-pull/dispatch.sock".into(),
            poll_interval_ms: 1500,
            healthz_addr: "127.0.0.1:8092".parse().unwrap(),
            unmatched: "ack_and_log".into(),
            unconfigured_route: "nack".into(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Telegram {
    route: String,
}
impl Default for Telegram {
    fn default() -> Self {
        Self {
            route: "chief_of_staff".into(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Resend {
    recipients: BTreeMap<String, String>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct RouteConfig {
    url: Option<String>,
    credential: Option<String>,
}

fn name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).context("read routes config")?;
        // TOML diagnostics can contain the offending source line, including secrets.
        toml::from_str(&text).map_err(|_| anyhow::anyhow!("invalid routes config"))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.dispatch.healthz_addr.ip().is_loopback(),
            "healthz_addr must be loopback"
        );
        ensure!(
            self.dispatch.poll_interval_ms > 0,
            "poll_interval_ms must be positive"
        );
        ensure!(
            matches!(
                self.dispatch.unconfigured_route.as_str(),
                "nack" | "ack_and_log"
            ),
            "invalid unconfigured_route policy"
        );
        ensure!(
            matches!(self.dispatch.unmatched.as_str(), "nack" | "ack_and_log")
                || self
                    .dispatch
                    .unmatched
                    .strip_prefix("route:")
                    .is_some_and(name_ok),
            "invalid unmatched policy"
        );
        ensure!(
            name_ok(&self.telegram.route)
                && self.resend.recipients.values().all(|n| name_ok(n))
                && self.routes.keys().all(|n| name_ok(n)),
            "invalid route name"
        );
        for route in self.routes.values() {
            ensure!(
                route.credential.as_deref().is_none_or(name_ok),
                "invalid credential name"
            );
            if let Some(url) = route.url.as_deref().filter(|s| !s.is_empty()) {
                let url = Url::parse(url).map_err(|_| anyhow::anyhow!("invalid route URL"))?;
                ensure!(
                    url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none(),
                    "route URL must not contain credentials or fragment"
                );
                let local = url.host_str().is_some_and(|host| {
                    host.parse::<std::net::IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
                });
                ensure!(
                    url.scheme() == "https" || (url.scheme() == "http" && local),
                    "route URL requires HTTPS (HTTP only for loopback tests)"
                );
            }
        }
        let mut normalized = BTreeMap::new();
        for address in self.resend.recipients.keys() {
            ensure!(
                normalized.insert(recipient(address), ()).is_none(),
                "duplicate normalized recipient"
            );
        }
        Ok(())
    }

    fn route(&self, event: &Event) -> Option<String> {
        match event.source.as_str() {
            "telegram" => Some(self.telegram.route.clone()),
            "resend" => {
                let to = &event.payload["data"]["to"];
                let recipients: Vec<&str> = match to {
                    Value::String(s) => vec![s],
                    Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
                    _ => Vec::new(),
                };
                // Envelope order wins, independent of TOML/map iteration order.
                recipients.into_iter().find_map(|address| {
                    self.resend
                        .recipients
                        .iter()
                        .find(|(configured, _)| recipient(configured) == recipient(address))
                        .map(|(_, route)| route.clone())
                })
            }
            _ => None,
        }
    }
}

/// The relay's `data.to` mailbox, optionally in display-name angle brackets.
pub fn recipient(address: &str) -> String {
    let address = address.trim();
    let address = address
        .rsplit_once('<')
        .and_then(|(_, s)| s.strip_suffix('>'))
        .unwrap_or(address);
    address.trim().to_ascii_lowercase()
}

#[derive(Deserialize)]
pub struct Event {
    pub relay_id: i64,
    pub idempotency_key: Option<String>,
    pub source: String,
    pub received_at_ms: i64,
    pub payload: Value,
    pub r2_keys: Vec<String>,
}

#[derive(Deserialize)]
struct Claim {
    token: String,
    lease_expires_at_ms: i64,
    events: Vec<Event>,
}

struct Route {
    url: String,
    key: String,
    authorization: HeaderValue,
    automation: HeaderValue,
}

#[derive(Default, Clone, Serialize)]
pub struct Status {
    routes_configured: BTreeMap<String, bool>,
    claimed_total: u64,
    acked_total: u64,
    nacked_total: u64,
    unmatched_total: u64,
    last_claim_at_ms: Option<i64>,
    last_error: Option<String>,
}

pub struct Dispatcher {
    config: Config,
    routes: BTreeMap<String, Route>,
    webhook: Client,
    socket: Client,
    status: Arc<Mutex<Status>>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

impl Dispatcher {
    pub fn new(config: Config, credentials: &Path) -> Result<Self> {
        config.validate()?;
        let mut status = Status::default();
        let mut routes = BTreeMap::new();
        for (name, route) in &config.routes {
            let configured = (|| {
                let url = route.url.as_ref().filter(|s| !s.is_empty())?.clone();
                let key =
                    std::fs::read_to_string(credentials.join(route.credential.as_ref()?)).ok()?;
                let key = key.trim_end_matches(['\r', '\n']).to_string();
                if key.is_empty() {
                    return None;
                }
                let mut authorization = HeaderValue::from_str(&format!("Bearer {key}")).ok()?;
                let mut automation = HeaderValue::from_str(&key).ok()?;
                authorization.set_sensitive(true);
                automation.set_sensitive(true);
                Some(Route {
                    url,
                    key,
                    authorization,
                    automation,
                })
            })();
            status
                .routes_configured
                .insert(name.clone(), configured.is_some());
            if let Some(route) = configured {
                routes.insert(name.clone(), route);
            }
        }
        for name in std::iter::once(&config.telegram.route).chain(config.resend.recipients.values())
        {
            status
                .routes_configured
                .entry(name.clone())
                .or_insert(false);
        }
        if let Some(name) = config.dispatch.unmatched.strip_prefix("route:") {
            status.routes_configured.entry(name.into()).or_insert(false);
        }
        let webhook = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(15))
            .build()?;
        let socket = Client::builder()
            .no_proxy()
            .unix_socket(config.dispatch.socket.clone())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self {
            config,
            routes,
            webhook,
            socket,
            status: Arc::new(Mutex::new(status)),
        })
    }

    fn error(&self, message: String) {
        tracing::error!(error = message, "dispatch failure");
        self.status.lock().unwrap().last_error = Some(message);
    }

    pub fn health_router(&self) -> Router {
        Router::new()
            .route(
                "/healthz",
                get(healthz).head(|| async { axum::http::StatusCode::METHOD_NOT_ALLOWED }),
            )
            .with_state(self.status.clone())
    }

    async fn queue(&self, action: &str, body: &Value) -> Result<(u16, Value)> {
        let response = self
            .socket
            .post(format!("http://localhost/dispatch/{action}"))
            .json(body)
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("dispatch {action} unavailable"))?;
        let code = response.status().as_u16();
        let body = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("dispatch {action} invalid response"))?;
        Ok((code, body))
    }

    async fn settle(&self, token: &str, id: i64, failure: Option<(String, bool)>) {
        let (action, body) = match failure {
            None => ("ack", json!({"token": token, "ids": [id]})),
            Some((error, permanent)) => {
                self.error(error.clone());
                let mut body = json!({"token": token, "id": id, "error": error});
                if permanent {
                    body["permanent"] = json!(true);
                }
                ("nack", body)
            }
        };
        match self.queue(action, &body).await {
            Ok((409, _)) => self.error(format!("dispatch {action} lease lost for relay_id {id}")),
            Ok((200, body)) if body["ok"] == true => {
                let mut status = self.status.lock().unwrap();
                if action == "ack" {
                    status.acked_total += 1;
                } else {
                    status.nacked_total += 1;
                }
            }
            _ => self.error(format!(
                "dispatch {action} failed for relay_id {id}; lease left to expire"
            )),
        }
    }

    async fn deliver(&self, route: &str, event: &Event) -> Option<(String, bool)> {
        let Some(target) = self.routes.get(route) else {
            let error = format!("route {route} unconfigured");
            if self.config.dispatch.unconfigured_route == "ack_and_log" {
                self.error(error);
                return None;
            }
            return Some((error, false));
        };
        let media: Vec<_> = event
            .r2_keys
            .iter()
            .map(|key| json!({"key": key, "path": key}))
            .collect();
        let idempotency_key = event
            .idempotency_key
            .clone()
            .unwrap_or_else(|| format!("relay:{}", event.relay_id));
        let body = json!({"relay_id": event.relay_id, "idempotency_key": idempotency_key,
            "source": event.source, "received_at_ms": event.received_at_ms, "route": route,
            "payload": event.payload, "media": media});
        let body = serde_json::to_vec(&body).expect("JSON value serializes");
        if body.len() > BODY_LIMIT {
            return Some(("delivery body exceeds 262144 bytes".into(), true));
        }
        let result = self
            .webhook
            .post(&target.url)
            .header("Content-Type", "application/json")
            .header("Authorization", target.authorization.clone())
            .header("X-Automation-Key", target.automation.clone())
            .body(body)
            .send()
            .await;
        let mut response = match result {
            Ok(response) => response,
            Err(e) => {
                return Some((
                    if e.is_timeout() {
                        "webhook timeout"
                    } else {
                        "webhook network error"
                    }
                    .into(),
                    false,
                ));
            }
        };
        let code = response.status().as_u16();
        if response.status().is_success() {
            return None;
        }
        // Bound the response before decoding, redact before truncating (even an
        // echoed key crossing the 200-character boundary must never leak).
        let mut bytes = Vec::new();
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                // A partial response might end halfway through an echoed key.
                Err(_) => {
                    return Some((
                        format!("webhook HTTP {code} (response unreadable)"),
                        matches!(code, 400 | 413 | 422),
                    ));
                }
            };
            if bytes.len() + chunk.len() > 8192 {
                return Some((
                    format!("webhook HTTP {code} (response omitted)"),
                    matches!(code, 400 | 413 | 422),
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        for route in self.routes.values() {
            text = text.replace(&route.key, "[redacted]");
        }
        let text: String = text
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(200)
            .collect();
        Some((
            format!("webhook HTTP {code}: {text}"),
            matches!(code, 400 | 413 | 422),
        ))
    }

    async fn handle(&self, token: &str, expires: i64, event: Event) {
        // Do not start an attempt that could outlast the remaining lease.
        if now_ms() + 20_000 >= expires {
            self.error(format!(
                "claim lease too short for relay_id {}",
                event.relay_id
            ));
            return;
        }
        let route = self.config.route(&event);
        let route = if route.is_none() {
            self.status.lock().unwrap().unmatched_total += 1;
            tracing::error!(relay_id = event.relay_id, "unmatched event");
            match self.config.dispatch.unmatched.as_str() {
                "ack_and_log" => {
                    self.settle(token, event.relay_id, None).await;
                    return;
                }
                "nack" => {
                    self.settle(
                        token,
                        event.relay_id,
                        Some(("unmatched event".into(), false)),
                    )
                    .await;
                    return;
                }
                policy => policy.strip_prefix("route:").map(str::to_string),
            }
        } else {
            route
        };
        let result = self
            .deliver(route.as_deref().expect("validated route policy"), &event)
            .await;
        self.settle(token, event.relay_id, result).await;
    }

    /// Cancel drops outstanding requests and leaves their leases alone. A full
    /// claim runs at bounded concurrency 10, so 10 * 15s never exceeds a lease.
    pub async fn run(&self, shutdown: CancellationToken) {
        loop {
            let batch = async {
                let (code, body) = self
                    .queue("claim", &json!({"limit": LIMIT, "lease_ms": LEASE_MS}))
                    .await?;
                ensure!(code == 200, "dispatch claim HTTP {code}");
                let claim: Claim = serde_json::from_value(body)
                    .map_err(|_| anyhow::anyhow!("invalid dispatch claim"))?;
                ensure!(claim.events.len() <= LIMIT, "oversized dispatch claim");
                let count = claim.events.len();
                {
                    let mut status = self.status.lock().unwrap();
                    status.claimed_total += count as u64;
                    status.last_claim_at_ms = Some(now_ms());
                }
                join_all(
                    claim
                        .events
                        .into_iter()
                        .map(|event| self.handle(&claim.token, claim.lease_expires_at_ms, event)),
                )
                .await;
                Ok::<_, anyhow::Error>(count)
            };
            let result = tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                result = batch => result,
            };
            match result {
                Ok(LIMIT) => continue,
                Ok(_) => {}
                Err(e) => self.error(e.to_string()),
            }
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_millis(self.config.dispatch.poll_interval_ms)) => {},
            }
        }
    }
}

async fn healthz(State(status): State<Arc<Mutex<Status>>>) -> Json<Value> {
    let status = status.lock().unwrap().clone();
    let degraded = status
        .routes_configured
        .values()
        .any(|configured| !configured)
        || status.last_error.is_some();
    let mut body = serde_json::to_value(status).unwrap();
    body["status"] = json!(if degraded { "degraded" } else { "ok" });
    Json(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_recipients() {
        for address in [
            "bills@devongarbalosa.com",
            "  BILLS@DevonGarbalosa.com  ",
            "Name <Bills@DevonGarbalosa.com>",
            " Name < bills@devongarbalosa.com > ",
        ] {
            assert_eq!(recipient(address), "bills@devongarbalosa.com");
        }
    }
}
