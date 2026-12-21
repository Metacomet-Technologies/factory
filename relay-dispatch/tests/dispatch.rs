//! Real daemon process, HTTP over UDS, loopback webhooks and temp credentials.
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use factory_relay_dispatch::{BODY_LIMIT, now_ms};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, UnixListener},
    process::{Child, Command},
    task::JoinHandle,
};

#[derive(Default)]
struct Mock {
    pages: VecDeque<Vec<Value>>,
    calls: Vec<(String, Value, Instant)>,
    deliveries: Vec<(Value, HeaderMap)>,
}
type Shared = Arc<Mutex<Mock>>;

async fn queue(
    State(state): State<Shared>,
    Path(action): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut state = state.lock().unwrap();
    state
        .calls
        .push((action.clone(), body.clone(), Instant::now()));
    if action == "claim" {
        assert_eq!(body, json!({"limit":10, "lease_ms":120000}));
        let events = state.pages.pop_front().unwrap_or_default();
        return (
            StatusCode::OK,
            Json(
                json!({"token":"claim-token", "lease_expires_at_ms":now_ms()+120000,"events":events}),
            ),
        );
    }
    assert_eq!(body["token"], "claim-token");
    if body["ids"] == json!([409]) || body["id"] == 409 {
        return (
            StatusCode::CONFLICT,
            Json(json!({"ok":false,"acked":0,"stale":[409]})),
        );
    }
    (
        StatusCode::OK,
        Json(if action == "ack" {
            json!({"ok":true,"acked":1,"stale":[]})
        } else {
            json!({"ok":true,"state":"pending","next_attempt_at_ms":now_ms()+30000})
        }),
    )
}

async fn webhook(
    State(state): State<Shared>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, String) {
    state
        .lock()
        .unwrap()
        .deliveries
        .push((body.clone(), headers));
    if body["payload"]["delay"] == true {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
    let code = body["payload"]["status"].as_u64().unwrap_or(200) as u16;
    (
        StatusCode::from_u16(code).unwrap(),
        format!(
            "echo test-secret-chief and test-secret-inbox {}",
            "x".repeat(300)
        ),
    )
}

fn event(id: i64, source: &str, to: Value) -> Value {
    json!({"relay_id":id,"id":id,"attempt":1,"idempotency_key":format!("dedup-{id}"),"source":source,
        "event_type":if source == "resend" { "email.received" } else { "message" },
        "received_at_ms":12345,"payload":{"type":"email.received","data":{"to":to}},
        "r2_keys":["telegram/1/a.jpg"],"acked_at_ms":12346,"external_id":"external","dedup_key":format!("dedup-{id}"),"media_error":null})
}

struct Harness {
    temp: TempDir,
    state: Shared,
    child: Child,
    health: String,
    servers: Vec<JoinHandle<()>>,
}

impl Harness {
    async fn new(pages: Vec<Vec<Value>>, extra: &str, missing: bool, poll: u64) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let state = Arc::new(Mutex::new(Mock {
            pages: pages.into(),
            ..Mock::default()
        }));
        let socket = temp.path().join("dispatch.sock");
        let uds = UnixListener::bind(&socket).unwrap();
        let webhook_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let webhook_addr = webhook_listener.local_addr().unwrap();
        let health_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let health_addr = health_listener.local_addr().unwrap();
        drop(health_listener);
        let app = Router::new()
            .route("/dispatch/{action}", post(queue))
            .with_state(state.clone());
        let hook = Router::new()
            .route("/hook", post(webhook))
            .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT))
            .with_state(state.clone());
        let servers = vec![
            tokio::spawn(async move {
                axum::serve(uds, app).await.unwrap();
            }),
            tokio::spawn(async move {
                axum::serve(webhook_listener, hook).await.unwrap();
            }),
        ];
        std::fs::write(temp.path().join("chief"), "test-secret-chief\n").unwrap();
        if !missing {
            std::fs::write(temp.path().join("inbox"), "test-secret-inbox\r\n").unwrap();
        }
        let config = format!(
            r#"
[dispatch]
socket = "/ignored/cli-override.sock"
healthz_addr = "{health_addr}"
poll_interval_ms = {poll}
{extra}
[resend.recipients]
"bills@devongarbalosa.com" = "inbox_scout"
"home@devongarbalosa.com" = "chief_of_staff"
"finance@devongarbalosa.com" = "chief_of_staff"
[routes.chief_of_staff]
url = "http://{webhook_addr}/hook"
credential = "chief"
[routes.inbox_scout]
url = "http://{webhook_addr}/hook"
credential = "inbox"
"#
        );
        let path = temp.path().join("routes.toml");
        std::fs::write(&path, config).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_factory-relay-dispatch"))
            .args(["--socket", socket.to_str().unwrap()])
            .env("FACTORY_RELAY_DISPATCH_CONFIG", &path)
            .env("CREDENTIALS_DIRECTORY", temp.path())
            .env("RUST_LOG", "off")
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let h = Self {
            temp,
            state,
            child,
            health: format!("http://{health_addr}/healthz"),
            servers,
        };
        h.wait(|s| !s.calls.is_empty()).await;
        h
    }

    async fn wait(&self, condition: impl Fn(&Mock) -> bool) {
        tokio::time::timeout(Duration::from_secs(25), async {
            loop {
                if condition(&self.state.lock().unwrap()) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("daemon condition timed out");
    }

    async fn health(&self) -> Value {
        reqwest::get(&self.health)
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn settled(&self, total: u64) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let health = self.health().await;
                if health["acked_total"].as_u64().unwrap()
                    + health["nacked_total"].as_u64().unwrap()
                    == total
                {
                    return health;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("settlement counters timed out")
    }

    async fn stop(&mut self, signal: &str) {
        assert!(
            Command::new("kill")
                .args([signal, &self.child.id().unwrap().to_string()])
                .status()
                .await
                .unwrap()
                .success()
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(3), self.child.wait())
                .await
                .unwrap()
                .unwrap()
                .success()
        );
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}

#[tokio::test]
async fn routing_headers_body_health_and_polling() {
    let mut events = vec![event(1, "telegram", Value::Null)];
    for (id, to) in [
        (2, json!("bills@devongarbalosa.com")),
        (3, json!(["home@devongarbalosa.com"])),
        (4, json!("finance@devongarbalosa.com")),
        (5, json!("  Name <Bills@DevonGarbalosa.com>  ")),
        (
            6,
            json!([
                "unknown@example.invalid",
                "home@devongarbalosa.com",
                "bills@devongarbalosa.com"
            ]),
        ),
        (
            7,
            json!(["bills@devongarbalosa.com", "finance@devongarbalosa.com"]),
        ),
    ] {
        events.push(event(id, "resend", to));
    }
    events.extend([
        event(8, "resend", json!("unknown@example.invalid")),
        event(9, "unknown", Value::Null),
        event(10, "telegram", Value::Null),
    ]);
    events[9]["idempotency_key"] = Value::Null;
    let mut h = Harness::new(
        vec![events, vec![event(11, "telegram", Value::Null)]],
        "",
        false,
        1000,
    )
    .await;
    h.wait(|s| s.calls.iter().filter(|(a, _, _)| a == "ack").count() == 11)
        .await;
    let health = h.settled(11).await;
    assert_eq!(health["claimed_total"], 11);
    assert_eq!(health["acked_total"], 11);
    assert_eq!(health["nacked_total"], 0);
    assert_eq!(health["unmatched_total"], 2);
    assert_eq!(
        health["routes_configured"],
        json!({"chief_of_staff":true,"inbox_scout":true})
    );
    assert_eq!(health["status"], "ok");
    assert!(health["last_claim_at_ms"].as_i64().unwrap() > 0);
    assert_eq!(
        reqwest::Client::new()
            .post(&h.health)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    assert_eq!(
        reqwest::Client::new()
            .head(&h.health)
            .send()
            .await
            .unwrap()
            .status(),
        405
    );
    h.wait(|s| s.calls.iter().filter(|(a, _, _)| a == "claim").count() >= 3)
        .await;
    {
        let state = h.state.lock().unwrap();
        assert_eq!(state.deliveries.len(), 9);
        for (body, headers) in &state.deliveries {
            let id = body["relay_id"].as_i64().unwrap();
            let inbox = [2, 5, 7].contains(&id);
            assert_eq!(
                body["route"],
                if inbox {
                    "inbox_scout"
                } else {
                    "chief_of_staff"
                }
            );
            let key = if inbox {
                "test-secret-inbox"
            } else {
                "test-secret-chief"
            };
            assert_eq!(headers["authorization"], format!("Bearer {key}"));
            assert_eq!(headers["x-automation-key"], key);
            assert_eq!(headers["content-type"], "application/json");
            assert_eq!(
                body["idempotency_key"],
                if id == 10 {
                    "relay:10".into()
                } else {
                    format!("dedup-{id}")
                }
            );
            assert_eq!(body["received_at_ms"], 12345);
            assert_eq!(
                body["media"],
                json!([{"key":"telegram/1/a.jpg","path":"telegram/1/a.jpg"}])
            );
            assert_eq!(body.as_object().unwrap().len(), 7);
        }
        let claims: Vec<_> = state
            .calls
            .iter()
            .filter(|(a, _, _)| a == "claim")
            .collect();
        assert!(claims[1].2.duration_since(claims[0].2) < Duration::from_millis(900));
        assert!(claims[2].2.duration_since(claims[1].2) >= Duration::from_millis(1000));
    }
    h.stop("-INT").await;
}

#[tokio::test]
async fn status_classification_single_attempt_redaction_and_body_cap() {
    let codes = [
        200, 500, 429, 401, 403, 400, 413, 422, 404, 408, 409, 410, 302,
    ];
    let events: Vec<_> = codes
        .iter()
        .enumerate()
        .map(|(i, code)| {
            let mut e = event(i as i64 + 1, "telegram", Value::Null);
            e["payload"]["status"] = json!(code);
            e
        })
        .collect();
    let mut huge = event(99, "telegram", Value::Null);
    huge["payload"]["large"] = json!("a".repeat(BODY_LIMIT));
    let mut pages: Vec<_> = events.chunks(10).map(|chunk| chunk.to_vec()).collect();
    pages.last_mut().unwrap().push(huge);
    let mut h = Harness::new(pages, "", false, 100).await;
    h.wait(|s| s.calls.iter().filter(|(a, _, _)| a != "claim").count() == 14)
        .await;
    let health = h.settled(14).await;
    assert_eq!(health["acked_total"], 1);
    assert_eq!(health["nacked_total"], 13);
    assert_eq!(health["status"], "degraded");
    assert!(!health.to_string().contains("test-secret"));
    {
        let state = h.state.lock().unwrap();
        assert_eq!(
            state.deliveries.len(),
            13,
            "one request per event; oversized body never sent"
        );
        for (action, body, _) in &state.calls {
            if action != "nack" {
                continue;
            }
            let id = body["id"].as_i64().unwrap();
            let permanent = id == 99 || [400, 413, 422].contains(&codes[id as usize - 1]);
            assert_eq!(body.get("permanent"), permanent.then_some(&json!(true)));
            assert!(!body.to_string().contains("test-secret"));
            assert!(body["error"].as_str().unwrap().len() < 250);
            if id != 99 {
                assert!(
                    body["error"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("HTTP {}", codes[id as usize - 1]))
                );
            }
        }
    }
    h.stop("-TERM").await;
}

#[tokio::test]
async fn timeout_is_transient_and_sigterm_abandons_unsettled_leases() {
    let mut delayed = event(1, "telegram", Value::Null);
    delayed["payload"]["delay"] = json!(true);
    let mut h = Harness::new(vec![vec![delayed.clone()]], "", false, 1000).await;
    h.wait(|s| s.calls.iter().any(|(a, _, _)| a == "nack"))
        .await;
    {
        let state = h.state.lock().unwrap();
        let (_, body, _) = state.calls.iter().find(|(a, _, _)| a == "nack").unwrap();
        assert_eq!(body["error"], "webhook timeout");
        assert!(body.get("permanent").is_none());
        assert_eq!(state.deliveries.len(), 1);
    }
    h.stop("-TERM").await;
    let mut h = Harness::new(vec![vec![delayed]], "", false, 1000).await;
    h.wait(|s| s.deliveries.len() == 1).await;
    h.stop("-TERM").await;
    assert!(
        h.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|(a, _, _)| a == "claim")
    );
}

#[tokio::test]
async fn missing_credential_survives_and_stale_ack_is_not_retried() {
    let mut h = Harness::new(
        vec![vec![
            event(1, "resend", json!("bills@devongarbalosa.com")),
            event(409, "telegram", Value::Null),
        ]],
        "",
        true,
        100,
    )
    .await;
    h.wait(|s| s.calls.iter().filter(|(a, _, _)| a == "claim").count() >= 3)
        .await;
    let health = h.health().await;
    assert_eq!(health["routes_configured"]["inbox_scout"], false);
    assert_eq!(health["nacked_total"], 1);
    assert_eq!(health["acked_total"], 0);
    assert!(
        health["last_error"]
            .as_str()
            .unwrap()
            .contains("lease lost")
    );
    {
        let state = h.state.lock().unwrap();
        assert_eq!(state.deliveries.len(), 1);
        assert_eq!(state.calls.iter().filter(|(a, _, _)| a == "ack").count(), 1);
        let body = &state.calls.iter().find(|(a, _, _)| a == "nack").unwrap().1;
        assert_eq!(body["error"], "route inbox_scout unconfigured");
        assert!(body.get("permanent").is_none());
    }
    h.stop("-TERM").await;
}

#[tokio::test]
async fn alternate_unmatched_and_unconfigured_policies() {
    for (extra, missing, expected_acks, expected_nacks) in [
        ("unmatched = \"route:inbox_scout\"", false, 1, 0),
        ("unmatched = \"nack\"", false, 0, 1),
        (
            "unmatched = \"route:inbox_scout\"\nunconfigured_route = \"ack_and_log\"",
            true,
            1,
            0,
        ),
    ] {
        let mut h = Harness::new(
            vec![vec![event(1, "unknown", Value::Null)]],
            extra,
            missing,
            100,
        )
        .await;
        h.wait(|s| s.calls.iter().any(|(a, _, _)| a != "claim"))
            .await;
        let health = h.settled(expected_acks + expected_nacks).await;
        assert_eq!(health["acked_total"], expected_acks);
        assert_eq!(health["nacked_total"], expected_nacks);
        h.stop("-TERM").await;
    }
}

#[tokio::test]
async fn rejects_non_loopback_health_and_unsafe_config_without_echoing_it() {
    let h = Harness::new(vec![], "", false, 1000).await;
    let path = h.temp.path().join("bad.toml");
    for text in [
        "[dispatch]\nhealthz_addr = \"0.0.0.0:8092\"",
        "[routes.test]\ncredential = \"../secret\"",
        "unknown_secret = \"do-not-echo-this\"",
    ] {
        std::fs::write(&path, text).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_factory-relay-dispatch"))
            .arg("--config")
            .arg(&path)
            .output()
            .await
            .unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("do-not-echo-this"));
    }
}
