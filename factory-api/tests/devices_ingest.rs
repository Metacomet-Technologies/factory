//! Remote device ingest through the HTTP API (docs/devices-ingest.md). Tokens are synthetic.
use factory_api::{AppState, device_auth, devices_ingest, fleet, now_ms, router};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};

const COMPLETE: &str = include_str!("fixtures/devices-ingest/complete.json");
const UNSUPPORTED: &str = include_str!("fixtures/devices-ingest/unsupported.json");
const PLATFORM: &str = include_str!("fixtures/devices-ingest/platform.json");
const CONSOLE: &str = "fdv1_c0nsoleSyntheticToken0000000000000000000000";
const ROTATED: &str = "fdv1_r0tatedSyntheticToken0000000000000000000000";
const OTHER: &str = "fdv1_0therDeviceSyntheticToken000000000000000000";
const SESSION_A: &str = "6f1c2a9e-3b4d-4e8f-9a01-2c3d4e5f6a7b";
const SESSION_B: &str = "9a8b7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

fn hex(token: &str) -> String {
    device_auth::sha256(token)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn enroll(path: &Path, lines: &[(&str, &str)]) {
    let text: String = lines
        .iter()
        .map(|(device, token)| format!("{device} {} synthetic\n", hex(token)))
        .collect();
    let next = path.with_extension("new");
    std::fs::write(&next, text).unwrap();
    std::fs::rename(next, path).unwrap();
}

/// A fixture moved to `observed`: every `*_ms` timestamp shifts by the same amount.
fn sample(fixture: &str, session: &str, seq: i64, observed: i64) -> Value {
    fn shift(value: &mut Value, delta: i64) {
        match value {
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    if key.ends_with("_ms") && !key.ends_with("interval_ms") {
                        if let Some(at) = field.as_i64() {
                            *field = (at + delta).into();
                        }
                    } else {
                        shift(field, delta);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| shift(item, delta)),
            _ => {}
        }
    }
    let mut value: Value = serde_json::from_str(fixture).unwrap();
    let base = value["observed_at_ms"].as_i64().unwrap();
    shift(&mut value, observed - base);
    value["session_id"] = session.into();
    value["seq"] = seq.into();
    value
}

struct Api {
    url: String,
    client: Client,
    server: tokio::task::JoinHandle<()>,
}

async fn state(dir: &Path, tokens: &Path) -> AppState {
    let mut state = AppState::new(
        "http://127.0.0.1:1".into(),
        dir.join("requests.db"),
        dir.join("pricing.db"),
        fleet::Config { nodes: vec![] },
    )
    .await
    .unwrap();
    state.remote = Arc::new(devices_ingest::Registry::new(device_auth::Tokens::new(
        tokens,
    )));
    state.db.clock_synchronized.store(true, Ordering::Release);
    state.load_series().await;
    state
}

async fn serve(state: AppState) -> Api {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Api {
        url,
        client: Client::new(),
        server,
    }
}

impl Api {
    async fn post(&self, device: &str, token: Option<&str>, body: &Value) -> (StatusCode, Value) {
        let mut request = self
            .client
            .post(format!("{}/v1/devices/{device}/samples", self.url))
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body).unwrap());
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (StatusCode, Value) {
        let response = self
            .client
            .get(format!("{}{path}", self.url))
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap())
    }
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn setup() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    pricing::migrate(dir.path().join("pricing.db")).unwrap();
    let tokens = dir.path().join("device-tokens");
    (dir, tokens)
}

#[tokio::test]
async fn power_absent_is_accepted() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    let mut body = sample(COMPLETE, SESSION_A, 1, now_ms());
    body.as_object_mut().unwrap().remove("power");
    let (status, response) = api.post("factory-console", Some(CONSOLE), &body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(status, StatusCode::OK);
    assert!(view["device"]["power"].is_null());
    api.server.abort();
}

#[tokio::test]
async fn power_roundtrips_available_and_unsupported() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    for (index, fixture) in [COMPLETE, UNSUPPORTED].into_iter().enumerate() {
        let body = sample(fixture, SESSION_A, index as i64 + 1, now_ms());
        let (status, response) = api.post("factory-console", Some(CONSOLE), &body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let (status, view) = api.get("/v1/devices/factory-console").await;
        assert_eq!(status, StatusCode::OK);
        let mut expected = body["power"].clone();
        if fixture == COMPLETE {
            expected["battery_percent"] = json!(80.0);
        }
        assert_eq!(view["device"]["power"], expected);
    }
    api.server.abort();
}

#[tokio::test]
async fn power_rejects_invalid_values_with_field_paths() {
    for (key, value) in [
        ("battery_percent", json!(150)),
        ("battery_percent", json!(-1)),
        ("battery_power_w", json!(-0.1)),
        ("battery_power_w", json!(1000.1)),
        ("battery_power_w", json!("NaN")),
        ("battery_status", json!("é".repeat(33))),
        ("detail", json!("é".repeat(129))),
        ("detail", json!(false)),
    ] {
        let (dir, tokens) = setup();
        enroll(&tokens, &[("factory-console", CONSOLE)]);
        let api = serve(state(dir.path(), &tokens).await).await;
        let mut body = sample(COMPLETE, SESSION_A, 1, now_ms());
        body["power"][key] = value;
        let (status, response) = api.post("factory-console", Some(CONSOLE), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {response}");
        assert_eq!(response["error"]["code"], "invalid_field");
        assert_eq!(response["error"]["field"], format!("power.{key}"));
        api.server.abort();
    }
}

#[tokio::test]
async fn power_unsupported_rejects_nonnull_readings() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    for (key, value) in [
        ("adapter_online", json!(false)),
        ("battery_status", json!("Unknown")),
        ("battery_percent", json!(0)),
        ("battery_power_w", json!(0)),
    ] {
        let mut body = sample(UNSUPPORTED, SESSION_A, 1, now_ms());
        body["power"][key] = value;
        let (status, response) = api.post("factory-console", Some(CONSOLE), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {response}");
        assert_eq!(response["error"]["code"], "invalid_metric");
        assert_eq!(response["error"]["field"], format!("power.{key}"));
    }
    api.server.abort();
}

#[tokio::test]
async fn power_requires_all_fields_including_nullable_detail() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    for key in [
        "availability",
        "observed_at_ms",
        "adapter_online",
        "battery_status",
        "battery_percent",
        "battery_power_w",
        "detail",
    ] {
        let mut body = sample(COMPLETE, SESSION_A, 1, now_ms());
        body["power"].as_object_mut().unwrap().remove(key);
        let (status, response) = api.post("factory-console", Some(CONSOLE), &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}: {response}");
        assert_eq!(response["error"]["code"], "missing_field");
        assert_eq!(response["error"]["field"], format!("power.{key}"));
    }
    api.server.abort();
}

#[tokio::test]
async fn power_accepts_inclusive_limits_and_nullable_readings() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    for (index, (percent, watts)) in [
        (json!(0.0), json!(0.0)),
        (json!(100.0), json!(1000.0)),
        (Value::Null, Value::Null),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = sample(COMPLETE, SESSION_A, index as i64 + 1, now_ms());
        body["power"]["battery_percent"] = percent;
        body["power"]["battery_power_w"] = watts;
        body["power"]["battery_status"] = json!("é".repeat(32));
        body["power"]["detail"] = json!("é".repeat(128));
        let (status, response) = api.post("factory-console", Some(CONSOLE), &body).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let (_, view) = api.get("/v1/devices/factory-console").await;
        assert_eq!(view["device"]["power"], body["power"]);
    }
    api.server.abort();
}

#[tokio::test]
async fn power_device_id_is_refused_in_token_config() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("power", OTHER), ("factory-console", CONSOLE)]);
    let credentials = device_auth::Tokens::new(&tokens);
    assert_eq!(credentials.devices(), vec!["factory-console"]);
    let api = serve(state(dir.path(), &tokens).await).await;
    let mut body = sample(COMPLETE, SESSION_A, 1, now_ms());
    body["device_id"] = json!("power");
    let (status, response) = api.post("power", Some(OTHER), &body).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(response["error"]["code"], "unauthorized");
    api.server.abort();
}

#[tokio::test]
async fn credentials_and_check_order() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let (dir, tokens) = setup();
    let api = serve(state(dir.path(), &tokens).await).await;
    let now = now_ms();
    let body = sample(COMPLETE, SESSION_A, 1, now - 1_000);
    let mut bodies = Vec::new();

    // Missing file: every request is refused, with the Bearer challenge.
    let response = api
        .client
        .post(format!("{}/v1/devices/factory-console/samples", api.url))
        .bearer_auth(CONSOLE)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(response.headers()["www-authenticate"], "Bearer");
    let refused: Value = response.json().await.unwrap();
    assert_eq!(refused["error"]["code"], "unauthorized");
    bodies.push(refused);

    enroll(
        &tokens,
        &[("factory-console", CONSOLE), ("factory-other", OTHER)],
    );

    // Method first: 405 names POST even without a credential.
    for method in [
        reqwest::Method::GET,
        reqwest::Method::PUT,
        reqwest::Method::DELETE,
    ] {
        let response = api
            .client
            .request(
                method,
                format!("{}/v1/devices/factory-console/samples", api.url),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(response.headers()["allow"], "POST");
    }
    // The read endpoints stay GET-only.
    let response = api
        .client
        .post(format!("{}/v1/devices/factory-console", api.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["allow"], "GET");

    // Cross-site comes before the credential.
    let response = api
        .client
        .post(format!("{}/v1/devices/factory-console/samples", api.url))
        .header("sec-fetch-site", "cross-site")
        .bearer_auth(CONSOLE)
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let value: Value = response.json().await.unwrap();
    assert_eq!(value["error"]["code"], "cross_site");

    // Unknown, malformed, query-string and spoofed identities are all 401.
    for token in [Some(ROTATED), Some("fdv1_short"), Some(&CONSOLE[1..]), None] {
        let (status, value) = api.post("factory-console", token, &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
        bodies.push(value);
    }
    let response = api
        .client
        .post(format!(
            "{}/v1/devices/factory-console/samples?token={CONSOLE}",
            api.url
        ))
        .header("Tailscale-User-Login", "DGarbs51@github")
        .header("Tailscale-App-Capabilities", r#"{"factory/devices":[{}]}"#)
        .header("X-Forwarded-For", "100.64.0.9")
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // A valid credential for another device, and factory-gpu always, are 403.
    let (status, value) = api.post("factory-other", Some(CONSOLE), &body).await;
    assert_eq!(
        (status, value["error"]["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("forbidden_device"))
    );
    let mut gpu = body.clone();
    gpu["device_id"] = "factory-gpu".into();
    let (status, _) = api.post("factory-gpu", Some(CONSOLE), &gpu).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.post("factory-gpu", None, &gpu).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Content type before size and JSON.
    let response = api
        .client
        .post(format!("{}/v1/devices/factory-console/samples", api.url))
        .bearer_auth(CONSOLE)
        .header("content-type", "text/plain")
        .body("{")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 64 KiB exactly is accepted; one more byte is 413.
    let mut padded = serde_json::to_vec(&body).unwrap();
    padded.resize(devices_ingest::MAX_BODY, b' ');
    for (bytes, expected) in [
        (padded.clone(), StatusCode::OK),
        ([padded, vec![b' ']].concat(), StatusCode::PAYLOAD_TOO_LARGE),
    ] {
        let response = api
            .client
            .post(format!("{}/v1/devices/factory-console/samples", api.url))
            .bearer_auth(CONSOLE)
            .header("content-type", "application/json; charset=utf-8")
            .body(bytes)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
        bodies.push(response.json().await.unwrap());
    }

    // Exact error bodies.
    let mut version = body.clone();
    version["schema_version"] = 2.into();
    let (status, value) = api.post("factory-console", Some(CONSOLE), &version).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        value,
        json!({"error":{"code":"unsupported_schema_version","message":"schema_version 2 is not accepted","field":"schema_version"},"accepted_schema_versions":[1]})
    );
    let mut metric = sample(COMPLETE, SESSION_A, 2, now - 500);
    metric["cpu"]["utilization"]["value"] = 140.into();
    let (_, value) = api.post("factory-console", Some(CONSOLE), &metric).await;
    assert_eq!(
        value,
        json!({"error":{"code":"invalid_metric","message":"cpu.utilization: value 140 outside 0-100","field":"cpu.utilization"}})
    );
    let (status, value) = api.post("factory-other", Some(OTHER), &body).await;
    assert_eq!(
        (status, value["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("device_mismatch"))
    );

    // Rotation: two hashes for one device both work; revocation is immediate.
    enroll(
        &tokens,
        &[("factory-console", CONSOLE), ("factory-console", ROTATED)],
    );
    let (status, value) = api
        .post(
            "factory-console",
            Some(ROTATED),
            &sample(COMPLETE, SESSION_A, 2, now - 500),
        )
        .await;
    assert_eq!(
        (status, value["result"].as_str()),
        (StatusCode::OK, Some("stored"))
    );
    bodies.push(value);
    enroll(&tokens, &[("factory-console", ROTATED)]);
    let (status, _) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &sample(COMPLETE, SESSION_A, 3, now - 400),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Rate: 4/s with a burst of 8. Duplicates still count.
    let mut limited = None;
    for _ in 0..12 {
        let response = api
            .client
            .post(format!("{}/v1/devices/factory-console/samples", api.url))
            .bearer_auth(ROTATED)
            .json(&sample(COMPLETE, SESSION_A, 2, now - 500))
            .send()
            .await
            .unwrap();
        if response.status() == StatusCode::TOO_MANY_REQUESTS {
            limited = Some(response);
            break;
        }
    }
    let limited = limited.expect("burst over 8 is rate limited");
    assert!(
        limited.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
            >= 1
    );
    let value: Value = limited.json().await.unwrap();
    assert_eq!(value["error"]["code"], "rate_limited");

    api.server.abort();
    let logs = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("device ingest refused"));
    assert!(logs.contains("device=factory-console"));
    assert!(logs.contains("peer=127.0.0.1"));
    for secret in [CONSOLE, ROTATED, OTHER, &CONSOLE[5..], &hex(CONSOLE)] {
        assert!(!logs.contains(secret), "secret in logs");
        for body in &bodies {
            assert!(!body.to_string().contains(secret), "secret in a response");
        }
    }
}

#[tokio::test]
async fn ingest_semantics_history_and_restart() {
    let (dir, tokens) = setup();
    enroll(
        &tokens,
        &[("factory-console", CONSOLE), ("factory-other", OTHER)],
    );
    let first = state(dir.path(), &tokens).await;
    let api = serve(first.clone()).await;
    let now = now_ms();

    // Enrolled devices are listed beside factory-gpu and unknown until a fresh sample.
    let (_, list) = api.get("/v1/devices").await;
    let ids: Vec<&str> = list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["device_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["factory-gpu", "factory-console", "factory-other"]);
    assert_eq!(list["devices"][1]["health"], "unknown");
    assert_eq!(list["devices"][1]["href"], "/devices/factory-console");
    let (status, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["device"]["health"]["status"], "unknown");
    assert_eq!(view["warnings"], json!(["waiting for first sample"]));
    assert_eq!(view["ingest"]["last_received_at_ms"], Value::Null);
    let (_, gpu) = api.get("/v1/devices/factory-gpu").await;
    assert_eq!(gpu["ingest"], Value::Null);
    let (status, _) = api.get("/v1/devices/not-enrolled").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api.get("/v1/devices/not-enrolled/history").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let mut stream = api
        .client
        .get(format!("{}/v1/stream", api.url))
        .send()
        .await
        .unwrap();
    // Paced under the 4/s device rate so every request reaches the ordering rules.
    let post = |body: Value| {
        let api = &api;
        async move {
            tokio::time::sleep(Duration::from_millis(260)).await;
            api.post("factory-console", Some(CONSOLE), &body).await
        }
    };

    // Drained backlog older than 45 s: history only, current stays unknown.
    let (_, value) = post(sample(COMPLETE, SESSION_A, 1, now - 300_000)).await;
    assert_eq!(
        (
            value["result"].as_str(),
            value["current_updated"].as_bool(),
            value["history_written"].as_bool()
        ),
        (Some("stored"), Some(false), Some(true))
    );
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(view["device"]["health"]["status"], "unknown");

    let fresh = sample(COMPLETE, SESSION_A, 2, now - 2_000);
    let (status, value) = post(fresh.clone()).await;
    assert_eq!(status, StatusCode::OK);
    let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "current_updated",
            "device_id",
            "history_written",
            "observed_at_ms",
            "reason",
            "received_at_ms",
            "result",
            "seq",
            "session_id"
        ]
    );
    assert_eq!(value["reason"], Value::Null);
    assert_eq!(value["current_updated"], true);
    let received = value["received_at_ms"].as_i64().unwrap();
    assert!((now..=now_ms()).contains(&received));

    // The update reaches SSE as devices.sample for that device.
    let chunk = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let chunk = stream.chunk().await.unwrap().unwrap();
            let text = String::from_utf8(chunk.to_vec()).unwrap();
            if text.contains("event: devices.sample") {
                return text;
            }
        }
    })
    .await
    .unwrap();
    let event: Value = serde_json::from_str(
        chunk
            .lines()
            .find_map(|l| l.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(event["data"]["device"]["device_id"], "factory-console");
    assert_eq!(event["data"]["ingest"]["seq"], 2);

    // Retry: duplicate. Older in the same session: out_of_order. Expired.
    let (_, value) = post(fresh.clone()).await;
    assert_eq!(
        (value["result"].as_str(), value["reason"].as_str()),
        (Some("ignored"), Some("duplicate"))
    );
    let (_, value) = post(sample(COMPLETE, SESSION_A, 3, now - 2_500)).await;
    assert_eq!(value["reason"], "out_of_order");
    let (_, value) = post(sample(COMPLETE, SESSION_A, 9, now - 7_300_000)).await;
    assert_eq!(value["reason"], "expired");

    // A seq gap counts as dropped; an agent restart (seq 1, new session) is accepted.
    let (_, value) = post(sample(COMPLETE, SESSION_A, 4, now - 1_500)).await;
    assert_eq!(value["result"], "stored");
    let (_, value) = post(sample(UNSUPPORTED, SESSION_B, 1, now - 1_000)).await;
    assert_eq!(value["result"], "stored");
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(view["ingest"]["dropped_samples"], 1);
    assert_eq!(view["ingest"]["session_id"], SESSION_B);
    assert_eq!(view["ingest"]["seq"], 1);
    assert_eq!(view["ingest"]["agent_version"], "0.1.0");
    assert_eq!(view["ingest"]["identity_conflict"], false);
    assert!(view["ingest"]["clock_skew_ms"].as_i64().unwrap() <= 0);
    assert_eq!(view["device"]["health"]["status"], "healthy");
    assert_eq!(
        view["device"]["drives"][0]["smart"]["availability"],
        "unsupported"
    );
    assert_eq!(view["device"]["gpus"], json!([]));
    assert_eq!(
        view["device"]["maintenance"]["ups"]["availability"],
        "unsupported"
    );

    // Clock not synchronized on the device, then on the server: stored, no history.
    let mut unsynced = sample(COMPLETE, SESSION_B, 2, now - 800);
    unsynced["maintenance"]["clock"]["synchronized"] = false.into();
    let (_, value) = post(unsynced).await;
    assert_eq!(
        (value["history_written"].as_bool(), value["reason"].as_str()),
        (Some(false), Some("clock_unsynchronized"))
    );
    first.db.clock_synchronized.store(false, Ordering::Release);
    let (_, value) = post(sample(COMPLETE, SESSION_B, 3, now - 600)).await;
    assert_eq!(
        (
            value["current_updated"].as_bool(),
            value["history_written"].as_bool(),
            value["reason"].as_str()
        ),
        (Some(true), Some(false), Some("clock_unsynchronized"))
    );
    first.db.clock_synchronized.store(true, Ordering::Release);

    // Future skew beyond 60 s is rejected and changes nothing.
    let (status, value) = post(sample(COMPLETE, SESSION_B, 4, now_ms() + 61_000)).await;
    assert_eq!(
        (status, value["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("clock_skew"))
    );

    let last = sample(COMPLETE, SESSION_B, 4, now - 400);
    let (_, value) = post(last.clone()).await;
    assert_eq!(value["history_written"], true);

    // History: one row per stored, synchronized sample; no duplicates; no other device.
    let db = rusqlite::Connection::open(dir.path().join("requests.db")).unwrap();
    let rows: Vec<(String, i64)> = db
        .prepare("SELECT device_id, COUNT(*) FROM device_samples GROUP BY device_id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(rows, [("factory-console".to_string(), 5)]);
    let (_, history) = api
        .get("/v1/devices/factory-console/history?range=1h")
        .await;
    assert_eq!(history["device_id"], "factory-console");
    let counted: i64 = history["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["sample_count"].as_i64().unwrap())
        .sum();
    assert_eq!(counted, 5);
    let (_, other) = api.get("/v1/devices/factory-other/history?range=1h").await;
    assert_eq!(other["points"], json!([]));
    let (_, other) = api.get("/v1/devices/factory-other").await;
    assert_eq!(other["device"]["health"]["status"], "unknown");
    let (_, gpu) = api.get("/v1/devices/factory-gpu/history?range=1h").await;
    assert_eq!(gpu["points"], json!([]));
    let (status, _) = api
        .get("/v1/devices/factory-console/history?range=365d")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, month) = api
        .get("/v1/devices/factory-console/history?range=30d")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(month["hourly_since_ms"].as_i64().is_some());
    api.server.abort();
    first.db.close().await.unwrap();

    // Server restart: unknown until the next fresh sample; a retry stays out_of_order.
    let second = state(dir.path(), &tokens).await;
    let api = serve(second.clone()).await;
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(view["device"]["health"]["status"], "unknown");
    let (_, value) = api.post("factory-console", Some(CONSOLE), &last).await;
    assert_eq!(value["reason"], "out_of_order");
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &sample(COMPLETE, SESSION_B, 5, now_ms() - 100),
        )
        .await;
    assert_eq!(value["result"], "stored");
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(view["device"]["health"]["status"], "healthy");
    let count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM device_samples WHERE device_id='factory-console'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 6);
    api.server.abort();
}

#[tokio::test]
async fn remote_views_go_stale_and_reads_keep_their_budgets() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let state = state(dir.path(), &tokens).await;
    let now = now_ms();
    let body = serde_json::to_vec(&sample(COMPLETE, SESSION_A, 1, now - 1_000)).unwrap();
    let parsed = devices_ingest::parse(&body, "factory-console", now).unwrap();

    // First ingest after start reloads the last time once; later ones only write.
    // history.db adds two: the sample's filesystems and their hour's rollups.
    let scope = factory_db::Scope::default();
    let mut scoped = state.clone();
    scoped.query_scope = scope.clone();
    scoped.ingest_sample(parsed.clone(), now).await.unwrap();
    let first = scope.counts().data;
    assert!(first <= 6, "first ingest used {first} statements");
    let scope = factory_db::Scope::default();
    scoped.query_scope = scope.clone();
    let mut next = parsed.clone();
    next.seq = 2;
    next.observed_at_ms += 500;
    next.host.observed_at_ms += 500;
    scoped.ingest_sample(next, now).await.unwrap();
    assert!(
        scope.counts().data <= 5,
        "later ingest used {} statements",
        scope.counts().data
    );

    // Reads: list and current from memory; history, its oldest hour, how far back
    // the stored per-node series reach, filesystem use and its oldest hour in five
    // statements.
    for (path, budget) in [
        ("/v1/devices", 0),
        ("/v1/devices/factory-console", 0),
        ("/v1/devices/factory-console/history?range=24h", 5),
    ] {
        let scope = factory_db::Scope::default();
        let api = serve_scoped(state.clone(), scope.clone()).await;
        let (status, _) = api.get(path).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(scope.counts().data, budget, "{path}");
        api.server.abort();
    }

    // 45 s of silence makes the view stale; transport age is the reason.
    let view = state.remote.view("factory-console", now + 44_000).await;
    assert_eq!(
        view.device.health.status,
        factory_api::devices::HealthStatus::Healthy
    );
    let view = state.remote.view("factory-console", now + 46_000).await;
    assert_eq!(
        view.device.health.status,
        factory_api::devices::HealthStatus::Stale
    );
    assert!(
        view.device
            .health
            .reasons
            .iter()
            .any(|r| r.metric == "ingest.transport")
    );
    assert_eq!(view.device.cpu.utilization.value, None);
    assert_eq!(
        view.device.cpu.utilization.availability,
        factory_api::devices::Availability::Stale
    );
}

async fn serve_scoped(state: AppState, scope: factory_db::Scope) -> Api {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let app = router(state).layer(axum::Extension(scope));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Api {
        url,
        client: Client::new(),
        server,
    }
}

impl Api {
    async fn batch(&self, token: &str, samples: &[Value]) -> (StatusCode, Value) {
        let response = self
            .client
            .post(format!(
                "{}/v1/devices/factory-console/samples/batch",
                self.url
            ))
            .header("content-type", "application/json")
            .bearer_auth(token)
            .body(serde_json::to_vec(&json!({ "samples": samples })).unwrap())
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or(Value::Null))
    }
}

fn outcomes(value: &Value) -> Vec<(String, Option<String>)> {
    value["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let reason = r["reason"]
                .as_str()
                .or(r["error"]["code"].as_str())
                .map(str::to_owned);
            (r["result"].as_str().unwrap().to_owned(), reason)
        })
        .collect()
}

#[tokio::test]
async fn batch_backfill_fills_history_and_never_goes_live() {
    const HOUR: i64 = 3_600_000;
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let state = state(dir.path(), &tokens).await;
    let api = serve(state.clone()).await;
    let now = now_ms();
    let pace = || tokio::time::sleep(Duration::from_millis(260));

    // The live sample: current state, health and ingest identity come from it.
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &sample(COMPLETE, SESSION_B, 10, now - 2_000),
        )
        .await;
    assert_eq!(value["current_updated"], true);
    let (_, before) = api.get("/v1/devices/factory-console").await;

    // Backlog over two hours, oldest first, with every per-sample outcome.
    let h0 = (now - 3 * HOUR) / HOUR * HOUR + 600_000;
    let at = |seq: i64, observed: i64, cpu: f64| {
        let mut body = sample(COMPLETE, SESSION_A, seq, observed);
        body["cpu"]["utilization"]["value"] = cpu.into();
        body
    };
    let mut invalid = at(4, h0 + 45_000, 10.0);
    invalid["cpu"]["utilization"]["value"] = 140.into();
    let mut unsynced = at(6, h0 + HOUR + 30_000, 10.0);
    unsynced["maintenance"]["clock"]["synchronized"] = false.into();
    // Newer than the live sample and with a full disk: still history only.
    let mut full = at(7, now - 1_000, 90.0);
    full["filesystems"][0]["used_percent"]["value"] = 99.5.into();
    let backlog = vec![
        at(1, h0, 10.0),
        at(2, h0 + 15_000, 30.0),
        at(3, h0 + HOUR, 50.0),
        at(1, h0, 10.0),
        invalid,
        at(5, now - 7 * 24 * HOUR, 10.0),
        unsynced,
        full,
    ];
    let (status, value) = api.batch(CONSOLE, &backlog).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let stored = || ("stored".to_string(), None);
    let ignored = |reason: &str| ("ignored".to_string(), Some(reason.to_string()));
    assert_eq!(
        outcomes(&value),
        [
            stored(),
            stored(),
            stored(),
            ignored("duplicate"),
            ("rejected".into(), Some("invalid_metric".into())),
            ignored("expired"),
            ignored("clock_unsynchronized"),
            stored(),
        ]
    );
    assert_eq!(value["results"][4]["error"]["field"], "cpu.utilization");
    assert_eq!(value["results"][0]["seq"], 1);
    assert!(value["results"][0]["clock_skew_ms"].as_i64().unwrap() <= 0);

    // Current state, ingest identity and health are exactly the live sample's.
    let (_, after) = api.get("/v1/devices/factory-console").await;
    for path in [
        "/device/observed_at_ms",
        "/device/health",
        "/device/filesystems",
        "/ingest/seq",
        "/ingest/session_id",
        "/ingest/last_received_at_ms",
        "/warnings",
    ] {
        assert_eq!(after.pointer(path), before.pointer(path), "{path}");
    }
    assert_eq!(after["ingest"]["session_id"], SESSION_B);

    // A retried batch changes nothing; a late sample recomputes its hour's rollup.
    pace().await;
    let mut retry = backlog[..3].to_vec();
    retry.push(at(8, h0 + 30_000, 50.0));
    let (_, value) = api.batch(CONSOLE, &retry).await;
    assert_eq!(
        outcomes(&value),
        [
            ignored("duplicate"),
            ignored("duplicate"),
            ignored("duplicate"),
            stored()
        ]
    );
    let db = rusqlite::Connection::open(dir.path().join("requests.db")).unwrap();
    let rollup = |hour: i64| -> (i64, f64, f64) {
        db.query_row(
            "SELECT sample_count, cpu_avg, cpu_max FROM device_rollup_hourly WHERE device_id='factory-console' AND ts_ms=?1",
            [hour],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    let hour = h0 / HOUR * HOUR;
    assert_eq!(rollup(hour), (3, 30.0, 50.0));
    assert_eq!(rollup(hour + HOUR), (1, 50.0, 50.0));
    let rows: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM device_samples WHERE device_id='factory-console'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        rows, 6,
        "live sample, four backfilled in h0/h0+1, the full one"
    );
    let (_, history) = api
        .get("/v1/devices/factory-console/history?range=24h")
        .await;
    let counted: i64 = history["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["sample_count"].as_i64().unwrap())
        .sum();
    assert_eq!(counted, 6);

    // The next live sample is still accepted and becomes current.
    pace().await;
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &sample(COMPLETE, SESSION_B, 11, now_ms() - 100),
        )
        .await;
    assert_eq!(value["current_updated"], true);

    // Envelope faults reject the request; checks and method match /samples.
    pace().await;
    let (status, value) = api.batch(CONSOLE, &[]).await;
    assert_eq!(
        (status, value["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_field"))
    );
    pace().await;
    let many = vec![at(20, now - 10_000, 1.0); 101];
    let (status, value) = api.batch(CONSOLE, &many).await;
    assert_eq!(
        (status, value["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("too_many_items"))
    );
    let (status, _) = api.batch(OTHER, &backlog[..1]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let response = api
        .client
        .get(format!(
            "{}/v1/devices/factory-console/samples/batch",
            api.url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()["allow"], "POST");

    // Storage cost: one statement per sample plus one per touched hour, in requests.db
    // and again in history.db for filesystem use.
    let scope = factory_db::Scope::default();
    let mut scoped = state.clone();
    scoped.query_scope = scope.clone();
    let parsed: Vec<_> = (0..10)
        .map(|i| {
            let body = serde_json::to_vec(&at(100 + i, h0 + 2 * HOUR + i * 15_000, 5.0)).unwrap();
            devices_ingest::parse(&body, "factory-console", now)
        })
        .collect();
    let result = scoped
        .ingest_backfill("factory-console", parsed, now)
        .await
        .unwrap();
    assert!(result.results.iter().all(|r| r.result == "stored"));
    assert!(
        scope.counts().data <= 2 * (10 + 1),
        "backfill used {} statements",
        scope.counts().data
    );
    api.server.abort();
}

#[tokio::test]
async fn clock_skew_is_flagged_on_the_view_without_an_alert() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    let now = now_ms();
    let mut ahead = sample(COMPLETE, SESSION_A, 1, now - 1_000);
    ahead["sent_at_ms"] = (now + 30_000).into();
    let (_, value) = api.post("factory-console", Some(CONSOLE), &ahead).await;
    assert_eq!(value["result"], "stored");
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(view["ingest"]["clock_skew_flagged"], true);
    let warning = view["warnings"][0].as_str().unwrap();
    assert!(
        warning.starts_with("clock skew: device clock is ")
            && warning.ends_with(" s ahead of factory-api"),
        "{warning}"
    );
    assert_eq!(view["device"]["health"]["status"], "healthy");
    tokio::time::sleep(Duration::from_millis(260)).await;
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &sample(COMPLETE, SESSION_A, 2, now_ms() - 500),
        )
        .await;
    assert_eq!(value["result"], "stored");
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(view["ingest"]["clock_skew_flagged"], false);
    assert_eq!(view["warnings"], json!([]));
    api.server.abort();
}

/// A queue report measured at `at` with `backlog` unsent samples.
fn queue(at: i64, backlog: i64) -> Value {
    json!({
        "observed_at_ms": at,
        "backlog_samples": backlog,
        "oldest_backlog_age_ms": if backlog > 0 { json!(backlog * 15_000) } else { Value::Null },
        "stored_samples": 5_760 + backlog,
        "used_bytes": 41_943_040,
        "max_bytes": 402_653_184,
        "evicted_samples": 0,
        "expired_samples": 2,
        "discarded_samples": 1,
        "since_ms": at - 3_600_000,
    })
}

#[tokio::test]
async fn queue_report_comes_only_from_live_uploads_and_never_moves_back() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    let pace = || tokio::time::sleep(Duration::from_millis(260));
    let post = |seq: i64, report: Option<Value>| {
        let mut body = sample(COMPLETE, SESSION_A, seq, now_ms() - 500);
        if let Some(report) = report {
            body["queue"] = report;
        }
        body
    };
    let held =
        || async { api.get("/v1/devices/factory-console").await.1["ingest"]["queue"].clone() };

    // An agent that does not report its queue: null, never an empty queue.
    let (_, value) = api
        .post("factory-console", Some(CONSOLE), &post(1, None))
        .await;
    assert_eq!(value["result"], "stored");
    assert!(held().await.is_null());

    // Reconnect after an outage: 40 unsent samples behind this one.
    pace().await;
    let reported = now_ms() - 400;
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &post(2, Some(queue(reported, 40))),
        )
        .await;
    assert_eq!(value["result"], "stored", "{value}");
    let view = held().await;
    assert_eq!(view["backlog_samples"], 40);
    assert_eq!(view["oldest_backlog_age_ms"], 600_000);
    assert_eq!(view["stored_samples"], 5_800);
    assert_eq!(view["max_bytes"], 402_653_184);
    assert_eq!(view["expired_samples"], 2);
    assert_eq!(view["discarded_samples"], 1);
    assert_eq!(view["observed_at_ms"], reported);
    let received = view["received_at_ms"].as_i64().unwrap();
    assert!((reported - 1_000..=now_ms()).contains(&received), "{view}");

    // A backfilled sample's report, even a newer one, changes nothing.
    pace().await;
    let mut backfill = sample(COMPLETE, SESSION_A, 3, now_ms() - 300);
    backfill["queue"] = queue(now_ms(), 0);
    let (status, value) = api.batch(CONSOLE, &[backfill]).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["results"][0]["result"], "stored");
    assert_eq!(held().await, view);

    // The backlog drained: the next live upload says so.
    pace().await;
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &post(4, Some(queue(now_ms(), 0))),
        )
        .await;
    assert_eq!(value["result"], "stored", "{value}");
    let drained = held().await;
    assert_eq!(drained["backlog_samples"], 0);
    assert!(drained["oldest_backlog_age_ms"].is_null());

    // A report measured before the one held never replaces it.
    pace().await;
    let (_, value) = api
        .post(
            "factory-console",
            Some(CONSOLE),
            &post(5, Some(queue(reported, 40))),
        )
        .await;
    assert_eq!(value["result"], "stored", "{value}");
    assert_eq!(held().await, drained);

    // Malformed reports are refused with the contract's codes and field paths.
    let mut negative = queue(now_ms(), 0);
    negative["backlog_samples"] = (-1).into();
    let mut missing = queue(now_ms(), 0);
    missing.as_object_mut().unwrap().remove("max_bytes");
    for (report, code, field) in [
        (negative, "invalid_field", "queue.backlog_samples"),
        (missing, "missing_field", "queue.max_bytes"),
        (
            queue(now_ms() + 120_000, 0),
            "clock_skew",
            "queue.observed_at_ms",
        ),
        (json!(7), "invalid_field", "queue"),
    ] {
        pace().await;
        let (status, value) = api
            .post("factory-console", Some(CONSOLE), &post(6, Some(report)))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(value["error"]["code"], code, "{value}");
        assert_eq!(value["error"]["field"], field, "{value}");
    }

    // Downgraded to an agent without reports: the old numbers go.
    pace().await;
    let (_, value) = api
        .post("factory-console", Some(CONSOLE), &post(7, None))
        .await;
    assert_eq!(value["result"], "stored");
    assert!(held().await.is_null());
    api.server.abort();
}

/// The complete fixture with the console platform block, before `sample` shifts it.
fn with_platform() -> String {
    let mut value: Value = serde_json::from_str(COMPLETE).unwrap();
    value["platform"] = serde_json::from_str(PLATFORM).unwrap();
    value.to_string()
}

#[tokio::test]
async fn platform_charts_live_and_backfilled_samples_and_attributes_dashboard_fetches() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-console", CONSOLE)]);
    let state = state(dir.path(), &tokens).await;
    let api = serve(state.clone()).await;
    let fixture = with_platform();
    let now = now_ms();
    let fetch = |path: &str, from: &str| {
        api.client
            .get(format!("{}{path}", api.url))
            .header("x-forwarded-for", from)
            .send()
    };

    // A live sample through Tailscale Serve names the console's tailnet address.
    let response = api
        .client
        .post(format!("{}/v1/devices/factory-console/samples", api.url))
        .bearer_auth(CONSOLE)
        .header("content-type", "application/json")
        .header("x-forwarded-for", "100.64.0.7")
        .body(sample(&fixture, SESSION_B, 10, now - 2_000).to_string())
        .send()
        .await
        .unwrap();
    let value: Value = response.json().await.unwrap();
    assert_eq!(value["current_updated"], true, "{value}");
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert_eq!(
        view["device"]["platform"]["battery"]["health_percent"],
        86.5
    );
    assert_eq!(view["dashboard_refresh"]["availability"], "available");
    assert!(view["dashboard_refresh"]["last_refresh_ms"].is_null());

    // Another address, a failed fetch and a plain loopback call are not its dashboard.
    assert_eq!(
        fetch("/v1/health", "100.64.0.9").await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        fetch("/v1/nope", "100.64.0.7").await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert!(
        view["dashboard_refresh"]["last_refresh_ms"].is_null(),
        "{}",
        view["dashboard_refresh"]
    );
    let before_fetch = now_ms();
    assert_eq!(
        fetch("/v1/health", "100.64.0.7").await.unwrap().status(),
        StatusCode::OK
    );
    let (_, view) = api.get("/v1/devices/factory-console").await;
    assert!(
        view["dashboard_refresh"]["last_refresh_ms"]
            .as_i64()
            .unwrap()
            >= before_fetch
    );

    // Older backlog with new OOM kills and no browser charts but never goes live.
    let at = |seq: i64, observed: i64, kills: i64, browser: bool| {
        let mut body = sample(&fixture, SESSION_A, seq, observed);
        body["platform"]["oom_kills"]["count"] = kills.into();
        body["platform"]["kiosk"]["browser_running"] = browser.into();
        body
    };
    let (status, value) = api
        .batch(
            CONSOLE,
            &[at(1, now - 60_000, 0, true), at(2, now - 45_000, 3, false)],
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (_, after) = api.get("/v1/devices/factory-console").await;
    assert_eq!(after["device"]["platform"], view["device"]["platform"]);
    let (_, history) = api
        .get("/v1/devices/factory-console/history?range=1h")
        .await;
    let points = history["platform"].as_array().unwrap();
    let column = |key: &str| points.iter().map(|p| p[key].clone()).collect::<Vec<_>>();
    assert_eq!(
        column("browser_running"),
        [json!(true), json!(false), json!(true)]
    );
    // Kills are increases within one boot; the live sample's lower count is no increase.
    assert_eq!(column("oom_kills"), [Value::Null, json!(3), Value::Null]);
    assert_eq!(
        history["platform_since_ms"].as_i64(),
        points[0]["ts_ms"].as_i64()
    );
    api.server.abort();
    state.db.close().await.unwrap();

    // A restart reloads the same chart from history.db, increases included, and
    // 7d and 30d read its hourly rollups.
    let restarted = crate::state(dir.path(), &tokens).await;
    let api = serve(restarted).await;
    let (_, reloaded) = api
        .get("/v1/devices/factory-console/history?range=1h")
        .await;
    assert_eq!(reloaded["platform"], history["platform"]);
    assert_eq!(reloaded["platform_since_ms"], history["platform_since_ms"]);
    // Filesystem use is stored at most once a minute per device: the backlog 58 s and
    // 43 s before the live sample adds nothing.
    let used = &reloaded["filesystems"][0];
    assert_eq!(used["mountpoint"], "/");
    // How far back disk history reaches: the stored sample's hour, whatever the range.
    let first = used["points"][0]["ts_ms"].as_i64().unwrap();
    assert_eq!(
        reloaded["filesystems_since_ms"].as_i64(),
        Some(first / 3_600_000 * 3_600_000)
    );
    let used: Vec<_> = used["points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["used_percent"]["avg"].clone())
        .collect();
    assert_eq!(used, [json!(25.0)]);
    for range in ["7d", "30d"] {
        let (_, long) = api
            .get(&format!(
                "/v1/devices/factory-console/history?range={range}"
            ))
            .await;
        let hours = long["platform"].as_array().unwrap();
        assert!(!hours.is_empty() && hours.len() <= 2, "{range}: {long}");
        assert!(
            hours
                .iter()
                .all(|h| h["ts_ms"].as_i64().unwrap() % 3_600_000 == 0)
        );
        // Three kills in the window, whichever hour they fall in.
        let kills: i64 = hours.iter().filter_map(|h| h["oom_kills"].as_i64()).sum();
        assert_eq!(kills, 3, "{range}");
        assert!(
            long["platform_since_ms"].as_i64().unwrap() <= points[0]["ts_ms"].as_i64().unwrap()
        );
    }
    api.server.abort();
}

const MACOS: &str = include_str!("fixtures/devices-ingest/macos.json");
const MAC: &str = "fdv1_m4cMiniSyntheticToken0000000000000000000000";

/// factory-mac: the complete fixture as that device, with the macOS block.
fn mac_sample(session: &str, seq: i64, observed: i64, free_percent: f64) -> Value {
    let mut body = sample(COMPLETE, session, seq, observed);
    body["device_id"] = "factory-mac".into();
    let mut block = sample(MACOS, session, seq, observed);
    let fields = block.as_object_mut().unwrap();
    fields.remove("session_id");
    fields.remove("seq");
    block["data_volume"]["free_percent"] = free_percent.into();
    body["macos"] = block;
    body
}

#[tokio::test]
async fn macos_block_goes_live_and_backfill_only_reaches_the_charts() {
    let (dir, tokens) = setup();
    enroll(&tokens, &[("factory-mac", MAC)]);
    let api = serve(state(dir.path(), &tokens).await).await;
    let now = now_ms();

    let (status, value) = api
        .post(
            "factory-mac",
            Some(MAC),
            &mac_sample(SESSION_B, 10, now - 2_000, 41.2),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["current_updated"], true, "{value}");
    let (_, view) = api.get("/v1/devices/factory-mac").await;
    assert_eq!(view["device"]["macos"]["data_volume"]["free_percent"], 41.2);
    assert_eq!(
        view["device"]["macos"]["ssd"][0]["smart_status"],
        "Verified"
    );
    assert!(view["device"]["platform"].is_null());

    // Older, nearly full backlog charts but never reaches the view the alerts read.
    let response = api
        .client
        .post(format!("{}/v1/devices/factory-mac/samples/batch", api.url))
        .header("content-type", "application/json")
        .bearer_auth(MAC)
        .body(
            json!({ "samples": [
                mac_sample(SESSION_A, 1, now - 60_000, 3.0),
                mac_sample(SESSION_A, 2, now - 45_000, 4.0),
            ]})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (_, after) = api.get("/v1/devices/factory-mac").await;
    assert_eq!(after["device"]["macos"], view["device"]["macos"]);
    let (_, history) = api.get("/v1/devices/factory-mac/history?range=1h").await;
    let free: Vec<_> = history["macos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["data_free_percent"].clone())
        .collect();
    assert_eq!(free, [json!(3.0), json!(4.0), json!(41.2)]);
    assert_eq!(history["macos"][2]["thermal_level"], 0);
    assert_eq!(history["macos"][2]["runner_online"], true);
    assert!(history["platform"].as_array().unwrap().is_empty());

    // A block the agent would have changed is refused at the sub-block.
    let mut bad = mac_sample(SESSION_B, 11, now - 1_000, 41.2);
    bad["macos"]["ssd"][0]["smart_status"] = Value::Null;
    let (status, value) = api.post("factory-mac", Some(MAC), &bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(value["error"]["code"], "invalid_metric");
    assert_eq!(value["error"]["field"], "macos.ssd[0]");
    api.server.abort();
}
