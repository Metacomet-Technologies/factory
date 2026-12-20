//! The daemon against a mock relay that enforces the real contract: one
//! EdDSA JWT per request, verified, never replayed; exact ack bodies.
use axum::{
    Json, Router,
    body::Body,
    extract::{Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use factory_db::Scope;
use factory_relay_pull::{
    Puller, Relay, Status, Timing, api,
    dispatch::{self, Policy},
    jwt::Signer,
    jwt::verify,
    now_ms, run,
    store::{MIGRATIONS, Outcome, Store},
};
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    jti: String,
    body: Option<Value>,
}

#[derive(Default)]
struct Mock {
    public_key: Vec<u8>,
    events: Vec<Value>,
    media: HashMap<String, (Vec<u8>, &'static str)>,
    truncate: HashSet<String>,
    /// Queued failure statuses per route: "events", "ack", "media".
    fail: HashMap<&'static str, VecDeque<u16>>,
    seen: Vec<Seen>,
    jtis: HashSet<String>,
    /// SQLite file to inspect when an ack arrives.
    db: Option<PathBuf>,
    /// For each ack: were all its ids committed locally, with the cursor past them?
    committed_at_ack: Vec<bool>,
    /// `lag_ms` reported by /api/relay/stats.
    lag_ms: Option<i64>,
}

type Shared = Arc<Mutex<Mock>>;

fn relay_error(status: u16, message: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        Json(json!({"ok": false, "error": message})),
    )
        .into_response()
}

/// The relay's auth: verify, reject replays, then record the request.
fn authorize(
    mock: &mut Mock,
    headers: &HeaderMap,
    method: &str,
    path: &str,
    query: &str,
    body: Option<Value>,
) -> Option<Response> {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    else {
        return Some(relay_error(401, "missing bearer token"));
    };
    assert_eq!(
        headers.get_all(header::AUTHORIZATION).iter().count(),
        1,
        "one Authorization header"
    );
    let claims = match verify(token, &mock.public_key, now_ms() / 1000) {
        Ok(claims) => claims,
        Err(e) => return Some(relay_error(401, &format!("invalid token: {e}"))),
    };
    let jti = claims["jti"].as_str().unwrap().to_owned();
    if !mock.jtis.insert(jti.clone()) {
        return Some(relay_error(401, "token replayed"));
    }
    mock.seen.push(Seen {
        method: method.into(),
        path: path.into(),
        query: query.into(),
        jti,
        body,
    });
    None
}

fn queued_failure(mock: &mut Mock, route: &'static str) -> Option<Response> {
    let status = mock.fail.get_mut(route)?.pop_front()?;
    Some(relay_error(status, &format!("injected {status}")))
}

async fn events(
    State(mock): State<Shared>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    request: Request,
) -> Response {
    let mut mock = mock.lock().unwrap();
    let raw = request.uri().query().unwrap_or("").to_owned();
    if let Some(response) = authorize(&mut mock, &headers, "GET", request.uri().path(), &raw, None)
    {
        return response;
    }
    if let Some(response) = queued_failure(&mut mock, "events") {
        return response;
    }
    let after: i64 = query["after_id"].parse().unwrap();
    let limit: usize = query["limit"].parse().unwrap();
    assert!((1..=100).contains(&limit));
    let page: Vec<Value> = mock
        .events
        .iter()
        .filter(|e| e["id"].as_i64().unwrap() > after)
        .take(limit)
        .cloned()
        .collect();
    let next = page.last().map_or(after, |e| e["id"].as_i64().unwrap());
    Json(json!({"events": page, "next_after_id": next, "has_more": page.len() == limit}))
        .into_response()
}

async fn ack(State(mock): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let mut mock = mock.lock().unwrap();
    let value: Value = serde_json::from_str(&body).unwrap();
    if let Some(response) = authorize(
        &mut mock,
        &headers,
        "POST",
        "/api/relay/events/ack",
        "",
        Some(value.clone()),
    ) {
        return response;
    }
    // Exactly {"ids":[positive ints]}, 1-1000 of them.
    let object = value.as_object().unwrap();
    assert_eq!(object.keys().collect::<Vec<_>>(), ["ids"], "{body}");
    let ids: Vec<i64> = object["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect();
    assert!(
        (1..=1000).contains(&ids.len()) && ids.iter().all(|id| *id > 0),
        "{body}"
    );
    if let Some(db) = mock.db.clone() {
        let db = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let ok = ids.iter().all(|id| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE relay_id=?1) AND (SELECT after_id FROM cursor) >= ?1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .unwrap()
        });
        mock.committed_at_ack.push(ok);
    }
    if let Some(response) = queued_failure(&mut mock, "ack") {
        return response;
    }
    let mut acked = 0;
    for event in mock.events.iter_mut() {
        if ids.contains(&event["id"].as_i64().unwrap()) && event["acked_at_ms"].is_null() {
            event["acked_at_ms"] = json!(now_ms());
            acked += 1;
        }
    }
    Json(json!({"ok": true, "acked": acked})).into_response()
}

async fn stats(State(mock): State<Shared>, headers: HeaderMap) -> Response {
    let mut mock = mock.lock().unwrap();
    if let Some(response) = authorize(&mut mock, &headers, "GET", "/api/relay/stats", "", None) {
        return response;
    }
    let unacked = mock
        .events
        .iter()
        .filter(|e| e["acked_at_ms"].is_null())
        .count();
    let max_id = mock.events.last().map_or(0, |e| e["id"].as_i64().unwrap());
    Json(json!({
        "now_ms": now_ms(), "max_id": max_id, "total": mock.events.len(), "unacked": unacked,
        "oldest_unacked_received_at_ms": null, "lag_ms": mock.lag_ms, "by_source": {},
    }))
    .into_response()
}

async fn media(State(mock): State<Shared>, headers: HeaderMap, request: Request) -> Response {
    let mut mock = mock.lock().unwrap();
    let path = request.uri().path().to_owned();
    if let Some(response) = authorize(&mut mock, &headers, "GET", &path, "", None) {
        return response;
    }
    if let Some(response) = queued_failure(&mut mock, "media") {
        return response;
    }
    let encoded = path.strip_prefix("/api/relay/media/").unwrap();
    let key = encoded
        .split('/')
        .map(percent_decode)
        .collect::<Vec<_>>()
        .join("/");
    let Some((bytes, content_type)) = mock.media.get(&key).cloned() else {
        return relay_error(404, "media not found");
    };
    let etag = format!("\"{}\"", &hex(&Sha256::digest(&bytes))[..16]);
    let length = bytes.len();
    let body = if mock.truncate.contains(&key) {
        // Declare the full length, then end the stream early.
        let half = bytes[..length / 2].to_vec();
        Body::from_stream(futures_util::stream::once(async move {
            Ok::<_, std::io::Error>(half)
        }))
    } else {
        Body::from(bytes)
    };
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, length)
        .header(header::ETAG, etag)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(body)
        .unwrap()
}

fn percent_decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(&segment[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Harness {
    dir: tempfile::TempDir,
    mock: Shared,
    url: String,
    key_file: PathBuf,
}

fn timing() -> Timing {
    Timing {
        interval: Duration::from_millis(20),
        backoff_min: Duration::from_millis(5),
        backoff_max: Duration::from_millis(40),
        request_timeout: Duration::from_secs(5),
        media_timeout: Duration::from_secs(5),
    }
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let pem = format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            STANDARD.encode(der.as_ref())
        );
        let key_file = dir.path().join("relay-pull-ed25519");
        std::fs::write(&key_file, &pem).unwrap();
        let signer = Signer::load(&key_file).unwrap();
        let mock = Arc::new(Mutex::new(Mock {
            public_key: signer.public_key().to_vec(),
            db: Some(dir.path().join("relay-pull.db")),
            ..Mock::default()
        }));
        let router = Router::new()
            .route("/api/relay/events", get(events))
            .route("/api/relay/events/ack", post(ack))
            .route("/api/relay/media/{*key}", get(media))
            .route("/api/relay/stats", get(stats))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            dir,
            mock,
            url,
            key_file,
        }
    }

    fn db_path(&self) -> PathBuf {
        self.dir.path().join("relay-pull.db")
    }

    fn media_root(&self) -> PathBuf {
        let root = self.dir.path().join("media");
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A fresh process: reopen the database and key, as after a restart.
    async fn puller(&self) -> Puller {
        let store = Store::open(self.db_path(), true).await.unwrap();
        Puller {
            relay: Arc::new(
                Relay::new(&self.url, Signer::load(&self.key_file).unwrap(), timing()).unwrap(),
            ),
            store: Arc::new(store),
            media_root: self.media_root(),
            status: Arc::new(Mutex::new(Status::default())),
        }
    }

    fn add_event(&self, id: i64, source: &str, keys: &[&str], acked: Option<i64>) {
        let mut mock = self.mock.lock().unwrap();
        for key in keys {
            mock.media.entry((*key).into()).or_insert_with(|| {
                (
                    format!("bytes of {key}").repeat(100).into_bytes(),
                    "image/jpeg",
                )
            });
        }
        let (event_type, payload) = if source == "resend" {
            (
                "email.received",
                json!({"type": "email.received", "data": {"to": ["home@devongarbalosa.com"], "attachments": [{"filename": "a.pdf", "content_type": "application/pdf"}]}}),
            )
        } else {
            (
                "message",
                json!({"message": {"from": {"username": "DGarbsHomeAgent"}, "text": format!("event {id}")}}),
            )
        };
        mock.events.push(json!({
            "id": id, "source": source, "event_type": event_type, "received_at_ms": 1_766_000_000_000i64 + id,
            "payload": payload, "r2_keys": keys, "acked_at_ms": acked,
            "external_id": format!("ext-{id}"), "dedup_key": format!("{source}:{id}"), "media_error": null,
        }));
    }

    fn seen(&self) -> Vec<Seen> {
        self.mock.lock().unwrap().seen.clone()
    }

    fn acks(&self) -> Vec<Vec<i64>> {
        self.seen()
            .iter()
            .filter(|s| s.method == "POST")
            .map(|s| serde_json::from_value(s.body.clone().unwrap()["ids"].clone()).unwrap())
            .collect()
    }

    fn db(&self) -> Connection {
        Connection::open_with_flags(self.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    fn count(&self, sql: &str) -> i64 {
        self.db().query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// The three real test events: two Telegram messages, one Resend email,
    /// the first already acked on the relay.
    fn real_events(&self) {
        self.add_event(
            1,
            "telegram",
            &["telegram/12345/AgADxyz.jpg"],
            Some(1_766_000_000_500),
        );
        self.add_event(2, "telegram", &["telegram/12345/a b#1.jpg"], None);
        self.add_event(3, "resend", &[], None);
    }
}

async fn close(puller: Puller) {
    let store = puller.store.clone();
    drop(puller);
    Arc::into_inner(store).unwrap().0.close().await.unwrap();
}

#[tokio::test]
async fn ingests_media_then_acks_only_committed_events() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    assert!(!puller.cycle().await.unwrap());

    let seen = h.seen();
    let routes: Vec<String> = seen
        .iter()
        .map(|s| format!("{} {}?{}", s.method, s.path, s.query))
        .collect();
    assert_eq!(
        routes,
        [
            "GET /api/relay/events?after_id=0&limit=100",
            "GET /api/relay/media/telegram/12345/AgADxyz.jpg?",
            "GET /api/relay/media/telegram/12345/a%20b%231.jpg?",
            "POST /api/relay/events/ack?",
        ]
    );
    // One verified token per request, every jti distinct.
    assert_eq!(
        seen.iter().map(|s| &s.jti).collect::<HashSet<_>>().len(),
        seen.len()
    );
    assert_eq!(
        seen[3].body,
        Some(json!({"ids": [2, 3]})),
        "event 1 was already acked"
    );
    assert_eq!(h.mock.lock().unwrap().committed_at_ack, [true]);

    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    assert_eq!(h.count("SELECT after_id FROM cursor"), 3);
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE relay_acked_at_ms IS NULL"),
        0
    );
    assert_eq!(
        h.count("SELECT relay_acked_at_ms FROM events WHERE relay_id=1"),
        1_766_000_000_500
    );
    let relay_payload = h.mock.lock().unwrap().events[2]["payload"].to_string();
    let stored: String = h
        .db()
        .query_row(
            "SELECT payload_json FROM events WHERE relay_id=3",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        stored, relay_payload,
        "Resend attachments metadata kept as-is"
    );
    let rows: Vec<(String, String, i64, String, String, Option<String>)> = h
        .db()
        .prepare("SELECT key,path,size,sha256,content_type,etag FROM media ORDER BY relay_event_id")
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    for (key, path, size, sha, content_type, etag) in rows {
        let bytes = h.mock.lock().unwrap().media[&key].0.clone();
        assert_eq!(path, key);
        assert_eq!(std::fs::read(h.media_root().join(&path)).unwrap(), bytes);
        assert_eq!(size as usize, bytes.len());
        assert_eq!(sha, hex(&Sha256::digest(&bytes)));
        assert_eq!(content_type, "image/jpeg");
        assert!(etag.unwrap().starts_with('"'));
    }
    assert_eq!(partials(&h.media_root()), 0);

    // Nothing new: one events request, no ack, no download.
    assert!(!puller.cycle().await.unwrap());
    let seen = h.seen();
    assert_eq!(seen.len(), 5);
    assert_eq!(seen[4].query, "after_id=3&limit=100");
    close(puller).await;
}

#[tokio::test]
async fn local_api_is_read_only_and_serves_only_recorded_media() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    puller.status.lock().unwrap().last_success_ms = Some(42);
    puller.cycle().await.unwrap();
    let router = api::router(Arc::new(api::Api {
        store: puller.store.clone(),
        status: puller.status.clone(),
        media_root: h.media_root(),
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    // A file in the media root that no event recorded.
    std::fs::write(h.media_root().join("stray.txt"), "not recorded").unwrap();
    let client = reqwest::Client::new();
    let get = |path: &str| client.get(format!("{base}{path}")).send();

    let health: Value = get("/healthz").await.unwrap().json().await.unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["cursor"], 3);
    assert_eq!(
        health["counts"],
        json!({"events": 3, "unacked": 0, "media": 2})
    );
    assert_eq!(health["last_success_ms"], 42);
    assert!(health["last_error"].is_null());
    assert!(health["git_sha"].is_string());

    let page: Value = get("/events?source=telegram&limit=1")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["events"][0]["id"], 1);
    assert_eq!(
        page["events"][0]["r2_keys"],
        json!(["telegram/12345/AgADxyz.jpg"])
    );
    assert_eq!(page["next_after_id"], 1);
    assert_eq!(page["has_more"], true);
    let page: Value = get("/events?after_id=1")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        page["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(
        page["events"][1]["payload"]["data"]["attachments"][0]["filename"],
        "a.pdf"
    );
    assert!(page["events"][1]["acked_at_ms"].is_i64());
    assert_eq!(page["has_more"], false);
    let empty: Value = get("/events?after_id=99")
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        empty,
        json!({"events": [], "next_after_id": 99, "has_more": false})
    );
    for bad in [
        "/events?limit=0",
        "/events?limit=101",
        "/events?after_id=-1",
        "/events?after_id=1.5",
        "/events?source=slack",
        "/events?after_id=9007199254740992",
    ] {
        let response = get(bad).await.unwrap();
        assert_eq!(response.status(), 400, "{bad}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["ok"], false);
    }

    let response = get("/media/telegram/12345/a%20b%231.jpg").await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "image/jpeg");
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert!(response.headers().contains_key("etag"));
    let expected = h.mock.lock().unwrap().media["telegram/12345/a b#1.jpg"]
        .0
        .clone();
    assert_eq!(response.bytes().await.unwrap(), expected);
    for missing in [
        "/media/stray.txt",
        "/media/..%2F..%2Fetc%2Fpasswd",
        "/media/telegram/12345",
        "/media/%2Fetc%2Fpasswd",
    ] {
        assert_eq!(get(missing).await.unwrap().status(), 404, "{missing}");
    }
    for path in ["/events", "/media/telegram/12345/AgADxyz.jpg", "/healthz"] {
        let response = client.post(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(response.status(), 405, "{path}");
    }
    assert_eq!(get("/api/relay/events").await.unwrap().status(), 404);
}

#[tokio::test]
async fn crash_during_media_download_commits_and_acks_nothing() {
    let h = Harness::new().await;
    h.real_events();
    h.mock
        .lock()
        .unwrap()
        .fail
        .insert("media", VecDeque::from([500]));
    let puller = h.puller().await;
    let failure = puller.cycle().await.unwrap_err();
    assert_eq!(failure.status, Some(500));
    assert_eq!(h.count("SELECT count(*) FROM events"), 0);
    assert_eq!(h.count("SELECT after_id FROM cursor"), 0);
    assert!(h.acks().is_empty());
    close(puller).await;

    // Restart: the same page again, everything ingested once.
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    assert_eq!(h.count("SELECT count(*) FROM media"), 2);
    assert_eq!(h.acks(), [vec![2, 3]]);
    close(puller).await;
}

#[tokio::test]
async fn truncated_media_leaves_no_file_and_no_rows() {
    let h = Harness::new().await;
    h.real_events();
    h.mock
        .lock()
        .unwrap()
        .truncate
        .insert("telegram/12345/AgADxyz.jpg".into());
    let puller = h.puller().await;
    puller.cycle().await.unwrap_err();
    assert_eq!(h.count("SELECT count(*) FROM events"), 0);
    assert!(!h.media_root().join("telegram/12345/AgADxyz.jpg").exists());
    assert_eq!(partials(&h.media_root()), 0);
    assert!(h.acks().is_empty());
    h.mock.lock().unwrap().truncate.clear();
    puller.cycle().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM media"), 2);
    close(puller).await;
}

#[tokio::test]
async fn crash_after_download_before_commit_refetches_the_page() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    let page = puller.relay.events(0).await.unwrap();
    let files = puller.download_media(&page).await.unwrap().files;
    assert_eq!(files.len(), 2);
    close(puller).await; // crash: files on disk, nothing committed

    assert_eq!(h.count("SELECT count(*) FROM events"), 0);
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    assert_eq!(h.count("SELECT count(*) FROM media"), 2);
    assert_eq!(h.acks(), [vec![2, 3]]);
    assert_eq!(h.mock.lock().unwrap().committed_at_ack, [true]);
    assert_eq!(
        h.seen()
            .iter()
            .filter(|s| s.query.starts_with("after_id=0"))
            .count(),
        2,
        "the uncommitted page was fetched again"
    );
    close(puller).await;
}

#[tokio::test]
async fn crash_after_commit_before_ack_resumes_from_cursor_and_acks() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    let page = puller.relay.events(0).await.unwrap();
    let files = puller.download_media(&page).await.unwrap().files;
    puller
        .store
        .commit(
            &Scope::default(),
            0,
            page.events,
            files,
            HashMap::new(),
            now_ms(),
        )
        .await
        .unwrap();
    close(puller).await; // crash before step 4

    assert!(h.acks().is_empty());
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE relay_acked_at_ms IS NULL"),
        2
    );
    h.add_event(4, "telegram", &[], None);
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let last_fetch = h.seen().into_iter().rfind(|s| s.method == "GET").unwrap();
    assert_eq!(last_fetch.query, "after_id=3&limit=100");
    assert_eq!(h.acks(), [vec![2, 3, 4]]);
    assert_eq!(h.count("SELECT count(*) FROM events"), 4);
    close(puller).await;
}

#[tokio::test]
async fn failed_ack_keeps_data_and_retries_next_cycle() {
    let h = Harness::new().await;
    h.real_events();
    h.mock
        .lock()
        .unwrap()
        .fail
        .insert("ack", VecDeque::from([500]));
    let puller = h.puller().await;
    assert_eq!(puller.cycle().await.unwrap_err().status, Some(500));
    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE relay_acked_at_ms IS NULL"),
        2
    );
    puller.cycle().await.unwrap();
    assert_eq!(h.acks(), [vec![2, 3], vec![2, 3]]);
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE relay_acked_at_ms IS NULL"),
        0
    );
    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    assert_eq!(h.mock.lock().unwrap().committed_at_ack, [true, true]);
    close(puller).await;
}

#[tokio::test]
async fn acks_are_chunked_at_1000() {
    let h = Harness::new().await;
    let puller = h.puller().await;
    for start in (0..1500).step_by(100) {
        let page: factory_relay_pull::store::Page = serde_json::from_value(json!({
            "events": (start + 1..=start + 100).map(|id| json!({
                "id": id, "source": "telegram", "event_type": "message", "received_at_ms": 1,
                "payload": {}, "r2_keys": [], "acked_at_ms": null})).collect::<Vec<_>>(),
            "next_after_id": start + 100, "has_more": true,
        }))
        .unwrap();
        puller
            .store
            .commit(
                &Scope::default(),
                start,
                page.events,
                Vec::new(),
                HashMap::new(),
                now_ms(),
            )
            .await
            .unwrap();
    }
    assert_eq!(puller.ack_pending(Vec::new()).await.unwrap(), 1500);
    let sizes: Vec<usize> = h.acks().iter().map(Vec::len).collect();
    assert_eq!(sizes, [1000, 500]);
    assert_eq!(h.acks()[1][0], 1001);
    close(puller).await;
}

#[tokio::test]
async fn run_pages_through_has_more_then_polls() {
    let h = Harness::new().await;
    for id in 1..=150 {
        h.add_event(id, "telegram", &[], None);
    }
    let puller = h.puller().await;
    let status = puller.status.clone();
    let store = puller.store.clone();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(run(puller, timing(), shutdown.clone()));
    wait_for(|| {
        h.seen()
            .iter()
            .filter(|s| s.query.starts_with("after_id=150"))
            .count()
            >= 2
    })
    .await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    let fetches: Vec<String> = h
        .seen()
        .iter()
        .filter(|s| s.path == "/api/relay/events")
        .map(|s| s.query.clone())
        .collect();
    assert_eq!(
        &fetches[..3],
        [
            "after_id=0&limit=100",
            "after_id=100&limit=100",
            "after_id=150&limit=100"
        ]
    );
    assert_eq!(h.acks().iter().map(Vec::len).collect::<Vec<_>>(), [100, 50]);
    assert!(status.lock().unwrap().last_success_ms.is_some());
    assert_eq!(h.count("SELECT count(*) FROM events"), 150);
    Arc::into_inner(store).unwrap().0.close().await.unwrap();
}

#[tokio::test]
async fn refused_and_unavailable_are_loud_back_off_and_recover() {
    let h = Harness::new().await;
    h.real_events();
    h.mock
        .lock()
        .unwrap()
        .fail
        .insert("events", VecDeque::from([401, 503, 429, 500]));
    let puller = h.puller().await;
    let failure = puller.cycle().await.unwrap_err();
    assert!(failure.loud());
    assert_eq!(failure.to_string(), "HTTP 401: injected 401");
    let status = puller.status.clone();
    let store = puller.store.clone();
    let shutdown = CancellationToken::new();
    let task = tokio::spawn(run(puller, timing(), shutdown.clone()));
    // The mock sees the ack before the cycle records its success; wait for the record.
    wait_for(|| !h.acks().is_empty() && status.lock().unwrap().last_success_ms.is_some()).await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap();
    let status = status.lock().unwrap().clone();
    assert_eq!(status.last_error.as_deref(), Some("HTTP 500: injected 500"));
    assert_eq!(status.consecutive_failures, 0);
    assert!(status.last_success_ms.unwrap() >= status.last_error_ms.unwrap());
    // Each retry minted a new token; the mock would have refused a replay.
    let seen = h.seen();
    assert_eq!(
        seen.iter().map(|s| &s.jti).collect::<HashSet<_>>().len(),
        seen.len()
    );
    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    Arc::into_inner(store).unwrap().0.close().await.unwrap();
}

#[tokio::test]
async fn traversal_key_is_refused_before_any_download() {
    let h = Harness::new().await;
    h.add_event(1, "telegram", &["../../escape.jpg"], None);
    let puller = h.puller().await;
    assert!(
        puller
            .cycle()
            .await
            .unwrap_err()
            .to_string()
            .contains("r2_keys")
    );
    assert!(!h.dir.path().join("escape.jpg").exists());
    assert_eq!(h.seen().len(), 1, "no media request");
    assert_eq!(h.count("SELECT count(*) FROM events"), 0);
    close(puller).await;
}

#[tokio::test]
async fn intact_media_is_skipped_and_corrupt_media_redownloaded() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let downloads = || {
        h.seen()
            .iter()
            .filter(|s| s.path.starts_with("/api/relay/media/"))
            .count()
    };
    assert_eq!(downloads(), 2);
    h.add_event(4, "telegram", &["telegram/12345/AgADxyz.jpg"], None);
    puller.cycle().await.unwrap();
    assert_eq!(downloads(), 2, "same key, intact file: no download");
    std::fs::write(h.media_root().join("telegram/12345/AgADxyz.jpg"), "corrupt").unwrap();
    h.add_event(5, "telegram", &["telegram/12345/AgADxyz.jpg"], None);
    puller.cycle().await.unwrap();
    assert_eq!(downloads(), 3);
    let bytes = h.mock.lock().unwrap().media["telegram/12345/AgADxyz.jpg"]
        .0
        .clone();
    assert_eq!(
        std::fs::read(h.media_root().join("telegram/12345/AgADxyz.jpg")).unwrap(),
        bytes
    );
    assert_eq!(h.count("SELECT count(*) FROM media"), 2);
    close(puller).await;
}

#[tokio::test]
async fn commit_query_budget_is_bounded_by_the_page() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    let page = puller.relay.events(0).await.unwrap();
    let files = puller.download_media(&page).await.unwrap().files;
    let scope = Scope::default();
    puller
        .store
        .commit(&scope, 0, page.events, files, HashMap::new(), now_ms())
        .await
        .unwrap();
    // Per event a lookup, an insert and a dispatch row; 2 media upserts,
    // 1 cursor update, 1 ingest_attempts cleanup.
    assert_eq!(scope.counts().data, 3 * 3 + 2 + 1 + 1);
    let scope = Scope::default();
    puller
        .store
        .mark_acked(&scope, vec![2, 3], now_ms())
        .await
        .unwrap();
    assert_eq!(scope.counts().data, 1);
    close(puller).await;
}

fn partials(root: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(".partial") {
                count += 1;
            }
        }
    }
    count
}

async fn wait_for(condition: impl Fn() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

/// The dispatch API on a Unix socket in the test directory.
fn serve_socket(h: &Harness, puller: &Puller, policy: Policy) -> PathBuf {
    let path = h.dir.path().join("dispatch.sock");
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    let router = api::dispatch_router(Arc::new(api::DispatchApi {
        store: puller.store.clone(),
        policy,
        relay: puller.relay.clone(),
        media_root: h.media_root(),
    }));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    path
}

fn dispatch_row(h: &Harness, id: i64) -> (String, i64, Option<String>, i64) {
    h.db()
        .query_row(
            "SELECT state,attempts,last_error,replayed_count FROM dispatch WHERE relay_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

#[tokio::test]
async fn new_events_are_pending_and_claims_carry_the_idempotency_key() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    assert_eq!(
        h.count("SELECT count(*) FROM dispatch WHERE state='pending'"),
        3
    );
    let socket = serve_socket(&h, &puller, Policy::default());
    let (status, claim) = api::unix_request(
        &socket,
        "POST",
        "/dispatch/claim",
        Some(&json!({"limit": 2, "lease_ms": 60_000})),
    )
    .await
    .unwrap();
    assert_eq!(status, 200, "{claim}");
    assert_eq!(claim["token"].as_str().unwrap().len(), 32);
    let events = claim["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["relay_id"], 1);
    assert_eq!(events[0]["id"], 1);
    assert_eq!(events[0]["idempotency_key"], "telegram:1");
    assert_eq!(events[0]["dedup_key"], "telegram:1");
    assert_eq!(events[0]["external_id"], "ext-1");
    assert_eq!(events[0]["attempt"], 1);
    assert_eq!(events[0]["r2_keys"], json!(["telegram/12345/AgADxyz.jpg"]));
    assert_eq!(
        events[1]["payload"]["message"]["text"], "event 2",
        "payload is the stored object"
    );
    let lease = claim["lease_expires_at_ms"].as_i64().unwrap();
    assert!((lease - now_ms() - 60_000).abs() < 5_000);
    // Bad requests are refused with the error shape.
    for bad in [
        json!({"limit": 0}),
        json!({"limit": 101}),
        json!({"lease_ms": 10}),
        json!({"limt": 1}),
    ] {
        let (status, body) = api::unix_request(&socket, "POST", "/dispatch/claim", Some(&bad))
            .await
            .unwrap();
        assert_eq!(status, 400, "{bad}");
        assert_eq!(body["ok"], false);
    }
}

#[tokio::test]
async fn crash_between_claim_and_ack_is_reclaimed_after_the_lease() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let (store, policy, t0) = (&puller.store, Policy::default(), now_ms());
    let first = dispatch::claim(store, &policy, 10, 1_000, t0)
        .await
        .unwrap();
    assert_eq!(
        first.events.iter().map(|e| e.attempt).collect::<Vec<_>>(),
        [1, 1, 1]
    );
    // The consumer crashes: no ack. Within the lease nothing is claimable.
    assert!(
        dispatch::claim(store, &policy, 10, 1_000, t0 + 999)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    let second = dispatch::claim(store, &policy, 10, 1_000, t0 + 1_000)
        .await
        .unwrap();
    assert_eq!(
        second
            .events
            .iter()
            .map(|e| (e.relay_id, e.attempt))
            .collect::<Vec<_>>(),
        [(1, 2), (2, 2), (3, 2)]
    );
    assert_ne!(first.token, second.token);
    // The crashed consumer's late ack is stale; the new holder's ack lands.
    let late = dispatch::ack(store, first.token, vec![1], t0 + 1_001)
        .await
        .unwrap();
    assert_eq!(late.stale, [1]);
    let ok = dispatch::ack(store, second.token.clone(), vec![1, 2, 3], t0 + 1_002)
        .await
        .unwrap();
    assert_eq!(
        ok,
        dispatch::Acked {
            acked: 3,
            stale: vec![]
        }
    );
    assert_eq!(dispatch_row(&h, 1).0, "done");
    // Acking again is safe.
    assert_eq!(
        dispatch::ack(store, second.token, vec![1], t0 + 1_003)
            .await
            .unwrap()
            .stale,
        Vec::<i64>::new()
    );
}

#[tokio::test]
async fn stale_token_gets_409_on_ack_nack_and_extend() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let socket = serve_socket(&h, &puller, Policy::default());
    let post = |path: &'static str, body: Value| {
        let socket = socket.clone();
        async move {
            api::unix_request(&socket, "POST", path, Some(&body))
                .await
                .unwrap()
        }
    };
    let (_, claim) = post("/dispatch/claim", json!({"limit": 1})).await;
    let token = claim["token"].as_str().unwrap().to_owned();
    let wrong = "0".repeat(32);
    let (status, body) = post("/dispatch/ack", json!({"token": wrong, "ids": [1]})).await;
    assert_eq!(
        (status, &body["stale"], &body["ok"]),
        (409, &json!([1]), &json!(false))
    );
    // An id never claimed is stale too, even with the right token.
    let (status, body) = post("/dispatch/ack", json!({"token": token, "ids": [1, 2]})).await;
    assert_eq!(
        (status, &body["acked"], &body["stale"]),
        (409, &json!(1), &json!([2]))
    );
    assert_eq!(dispatch_row(&h, 1).0, "done");
    let (status, body) = post("/dispatch/ack", json!({"token": token, "ids": [1]})).await;
    assert_eq!(
        (status, &body["ok"]),
        (200, &json!(true)),
        "already done is success"
    );

    let (_, claim) = post("/dispatch/claim", json!({"limit": 1})).await;
    let token = claim["token"].as_str().unwrap().to_owned();
    let (status, _) = post("/dispatch/extend", json!({"token": wrong, "ids": [2]})).await;
    assert_eq!(status, 409);
    let (status, body) = post(
        "/dispatch/extend",
        json!({"token": token, "ids": [2], "lease_ms": 600_000}),
    )
    .await;
    assert_eq!((status, body), (200, json!({"ok": true})));
    let lease: i64 = h.count("SELECT lease_expires_at_ms FROM dispatch WHERE relay_id=2");
    assert!((lease - now_ms() - 600_000).abs() < 5_000);
    let (status, body) = post(
        "/dispatch/nack",
        json!({"token": wrong, "id": 2, "error": "x"}),
    )
    .await;
    assert_eq!((status, &body["stale"]), (409, &json!([2])));
    let (status, body) = post(
        "/dispatch/nack",
        json!({"token": token, "id": 2, "error": "boom"}),
    )
    .await;
    assert_eq!((status, &body["state"]), (200, &json!("pending")));
    let next = body["next_attempt_at_ms"].as_i64().unwrap() - now_ms();
    assert!(
        (24_000 - 2_000..=36_000).contains(&next),
        "first retry ~30s: {next}"
    );
    assert_eq!(
        dispatch_row(&h, 2),
        ("pending".into(), 1, Some("boom".into()), 0)
    );
    let (status, body) = post(
        "/dispatch/nack",
        json!({"token": token, "id": 2, "error": "again"}),
    )
    .await;
    assert_eq!(
        (status, &body["stale"]),
        (409, &json!([2])),
        "a nacked claim is released"
    );
}

#[tokio::test]
async fn five_nacks_dead_letter_and_replay_makes_it_claimable() {
    let h = Harness::new().await;
    h.add_event(1, "telegram", &[], None);
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let (store, policy) = (&puller.store, Policy::default());
    let mut now = now_ms();
    for attempt in 1..=5 {
        let claim = dispatch::claim(store, &policy, 10, 60_000, now)
            .await
            .unwrap();
        assert_eq!(claim.events.len(), 1, "attempt {attempt}");
        assert_eq!(claim.events[0].attempt, attempt);
        let nacked = dispatch::nack(
            store,
            &policy,
            claim.token,
            1,
            format!("failure {attempt}"),
            false,
            now,
        )
        .await
        .unwrap()
        .unwrap();
        if attempt < 5 {
            assert_eq!(nacked.state, "pending");
            let delay = nacked.next_attempt_at_ms.unwrap() - now;
            let nominal = 30_000 << (attempt - 1);
            assert!(
                delay >= nominal * 8 / 10 && delay <= nominal * 12 / 10,
                "{attempt}: {delay}"
            );
            // Not claimable before the backoff ends.
            assert!(
                dispatch::claim(store, &policy, 10, 60_000, now + delay - 1)
                    .await
                    .unwrap()
                    .events
                    .is_empty()
            );
            now += delay;
        } else {
            assert_eq!(
                nacked,
                dispatch::Nacked {
                    state: "dead",
                    next_attempt_at_ms: None
                }
            );
        }
    }
    assert!(
        dispatch::claim(store, &policy, 10, 60_000, now + 86_400_000)
            .await
            .unwrap()
            .events
            .is_empty()
    );
    assert_eq!(
        dispatch_row(&h, 1),
        ("dead".into(), 5, Some("failure 5".into()), 0)
    );
    let dead = dispatch::dead_letters(store).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].last_error.as_deref(), Some("failure 5"));

    assert_eq!(
        dispatch::replay(store, vec![1, 99], now).await.unwrap(),
        [1]
    );
    assert_eq!(
        dispatch_row(&h, 1),
        ("pending".into(), 0, Some("failure 5".into()), 1)
    );
    assert_eq!(
        h.count("SELECT count(*) FROM dispatch WHERE failed_at_ms IS NOT NULL"),
        0
    );
    let claim = dispatch::claim(store, &policy, 10, 60_000, now)
        .await
        .unwrap();
    assert_eq!(claim.events[0].attempt, 1);
    // A permanent nack dead-letters at once.
    let nacked = dispatch::nack(
        store,
        &policy,
        claim.token,
        1,
        "bad input".into(),
        true,
        now,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(nacked.state, "dead");
    // Replayed once, so purge deletes it without --confirm.
    assert_eq!(
        dispatch::purge(store, now + 1, false).await.unwrap(),
        (1, 0)
    );
    assert_eq!(h.count("SELECT count(*) FROM dispatch"), 0);
    assert_eq!(h.count("SELECT count(*) FROM events"), 1, "the event stays");
}

#[tokio::test]
async fn lease_expiring_on_the_last_attempt_is_reaped_dead() {
    let h = Harness::new().await;
    h.add_event(1, "telegram", &[], None);
    h.add_event(2, "telegram", &[], None);
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let policy = Policy {
        max_attempts: 2,
        ..Policy::default()
    };
    let store = &puller.store;
    let t0 = now_ms();
    dispatch::claim(store, &policy, 1, 1_000, t0).await.unwrap();
    dispatch::claim(store, &policy, 1, 1_000, t0 + 1_000)
        .await
        .unwrap();
    // Event 1's second lease expires: reaped, and the claim moves on to event 2.
    let claim = dispatch::claim(store, &policy, 10, 1_000, t0 + 2_000)
        .await
        .unwrap();
    assert_eq!(
        claim.events.iter().map(|e| e.relay_id).collect::<Vec<_>>(),
        [2]
    );
    assert_eq!(
        dispatch_row(&h, 1),
        ("dead".into(), 2, Some("lease expired".into()), 0)
    );
    // Never replayed: purge keeps it unless confirmed.
    assert_eq!(
        dispatch::purge(store, t0 + 10_000, false).await.unwrap(),
        (0, 1)
    );
    assert_eq!(
        dispatch::purge(store, t0 + 10_000, true).await.unwrap(),
        (1, 0)
    );
    // requeue sends done events again only with force.
    dispatch::ack(store, claim.token, vec![2], t0 + 2_001)
        .await
        .unwrap();
    assert_eq!(dispatch::requeue(store, 2, false, t0).await.unwrap(), 1);
    assert_eq!(dispatch_row(&h, 2).0, "done");
    assert_eq!(dispatch::requeue(store, 2, true, t0).await.unwrap(), 1);
    assert_eq!(dispatch_row(&h, 2), ("pending".into(), 0, None, 1));
}

#[tokio::test]
async fn poison_media_does_not_block_later_events_and_replay_refetches_it() {
    let h = Harness::new().await;
    h.add_event(1, "telegram", &["telegram/1/ok.jpg"], None);
    h.add_event(2, "telegram", &["telegram/2/gone.jpg"], None);
    h.add_event(3, "resend", &[], None);
    let gone = h
        .mock
        .lock()
        .unwrap()
        .media
        .remove("telegram/2/gone.jpg")
        .unwrap();
    let puller = h.puller().await;
    for attempt in 1..=4 {
        let failure = puller.cycle().await.unwrap_err();
        assert_eq!(failure.status, Some(404), "attempt {attempt}");
        assert_eq!(
            h.count("SELECT attempts FROM ingest_attempts WHERE relay_id=2"),
            attempt
        );
    }
    // The events before the poison were stored and acked on the first try.
    assert_eq!(h.count("SELECT count(*) FROM events WHERE relay_id=1"), 1);
    assert_eq!(h.count("SELECT count(*) FROM events"), 1);
    assert_eq!(h.acks(), [vec![1]]);
    assert_eq!(h.count("SELECT after_id FROM cursor"), 1);

    // Fifth try: stored without the media, dead-lettered, page goes on.
    assert!(!puller.cycle().await.unwrap());
    assert_eq!(h.count("SELECT count(*) FROM events"), 3);
    assert_eq!(h.acks(), [vec![1], vec![2, 3]]);
    assert_eq!(h.count("SELECT after_id FROM cursor"), 3);
    assert_eq!(h.count("SELECT count(*) FROM ingest_attempts"), 0);
    let (state, attempts, error, _) = dispatch_row(&h, 2);
    assert_eq!((state.as_str(), attempts), ("dead", 0));
    assert!(
        error
            .unwrap()
            .starts_with("media: telegram/2/gone.jpg: HTTP 404")
    );
    let media_error: String = h
        .db()
        .query_row("SELECT media_error FROM events WHERE relay_id=2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(media_error.starts_with("media: "), "{media_error}");
    assert_eq!(dispatch_row(&h, 3).0, "pending");
    assert_eq!(h.count("SELECT count(*) FROM media"), 1);

    // Replay while the media is still gone: stays dead, error recorded.
    let socket = serve_socket(&h, &puller, Policy::default());
    let (status, body) = api::unix_request(&socket, "POST", "/dlq/2/replay", None)
        .await
        .unwrap();
    assert_eq!(status, 502, "{body}");
    assert_eq!(dispatch_row(&h, 2).0, "dead");
    // The media is back: replay fetches it, then the event is claimable.
    h.mock
        .lock()
        .unwrap()
        .media
        .insert("telegram/2/gone.jpg".into(), gone.clone());
    let (status, body) = api::unix_request(&socket, "GET", "/dlq", None)
        .await
        .unwrap();
    assert_eq!(
        (status, body["dead"][0]["relay_id"].as_i64()),
        (200, Some(2))
    );
    let (status, body) = api::unix_request(&socket, "POST", "/dlq/2/replay", None)
        .await
        .unwrap();
    assert_eq!((status, &body["media_fetched"]), (200, &json!(1)), "{body}");
    assert_eq!(dispatch_row(&h, 2).0, "pending");
    assert_eq!(
        std::fs::read(h.media_root().join("telegram/2/gone.jpg")).unwrap(),
        gone.0
    );
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE media_error IS NOT NULL"),
        0
    );
    let (status, _) = api::unix_request(&socket, "POST", "/dlq/2/replay", None)
        .await
        .unwrap();
    assert_eq!(status, 409, "no longer a dead letter");
}

#[tokio::test]
async fn duplicate_by_key_is_acked_but_not_stored_or_dispatched() {
    let h = Harness::new().await;
    h.add_event(1, "telegram", &[], None);
    h.add_event(2, "telegram", &["telegram/2/dup.jpg"], None);
    h.add_event(3, "telegram", &[], None);
    h.mock.lock().unwrap().events[1]["dedup_key"] = json!("telegram:1");
    let puller = h.puller().await;
    let page = puller.relay.events(0).await.unwrap();
    let media = puller.download_media(&page).await.unwrap();
    let outcomes = puller
        .store
        .commit(
            &Scope::default(),
            0,
            page.events,
            media.files,
            HashMap::new(),
            now_ms(),
        )
        .await
        .unwrap();
    assert_eq!(
        outcomes,
        [
            (1, Outcome::Inserted),
            (2, Outcome::DuplicateByKey),
            (3, Outcome::Inserted)
        ]
    );
    assert_eq!(puller.ack_pending(vec![1, 2, 3]).await.unwrap(), 3);
    assert_eq!(h.acks(), [vec![1, 2, 3]]);
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE relay_id IN (1,3)"),
        2
    );
    assert_eq!(h.count("SELECT count(*) FROM events"), 2);
    assert_eq!(h.count("SELECT count(*) FROM dispatch"), 2);
    assert_eq!(
        h.count("SELECT count(*) FROM media"),
        0,
        "no row to reference"
    );
    assert_eq!(h.count("SELECT after_id FROM cursor"), 3);
    // The full cycle acks it straight from the page too.
    h.add_event(4, "telegram", &[], None);
    h.mock.lock().unwrap().events[3]["dedup_key"] = json!("telegram:3");
    puller.cycle().await.unwrap();
    assert_eq!(h.acks().last().unwrap(), &vec![4]);
    assert!(
        h.mock
            .lock()
            .unwrap()
            .events
            .iter()
            .all(|e| !e["acked_at_ms"].is_null())
    );
}

#[tokio::test]
async fn relay_id_collision_fails_the_cycle_and_stores_nothing() {
    let h = Harness::new().await;
    h.add_event(1, "telegram", &[], None);
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    h.add_event(2, "telegram", &[], None);
    h.mock.lock().unwrap().events[0]["dedup_key"] = json!("telegram:other");
    dispatch::resync(&puller.store, 0, now_ms()).await.unwrap();
    let failure = puller.cycle().await.unwrap_err();
    assert!(
        failure.to_string().contains("relay id collision"),
        "{failure}"
    );
    assert_eq!(
        h.count("SELECT count(*) FROM events"),
        1,
        "event 2 not stored"
    );
    assert_eq!(h.count("SELECT after_id FROM cursor"), 0);
    assert_eq!(h.count("SELECT dedup_key='telegram:1' FROM events"), 1);
    assert_eq!(h.acks(), [vec![1]]);
}

#[tokio::test]
async fn resync_fills_keys_on_rows_from_before_002_without_redispatching() {
    let h = Harness::new().await;
    h.real_events();
    // A database the Step A daemon wrote: schema 1, every event ingested and acked.
    {
        let mut db = Connection::open(h.db_path()).unwrap();
        factory_db::migrations::run(
            &mut db,
            &MIGRATIONS[..1],
            None,
            |_, _| Ok(()),
            |_, _| Ok(()),
        )
        .unwrap();
        for id in 1..=3 {
            db.execute(
                "INSERT INTO events VALUES(?1,CASE ?1 WHEN 3 THEN 'resend' ELSE 'telegram' END,'message',1,'{}','[]',1000,2000)",
                [id],
            )
            .unwrap();
        }
        db.execute("UPDATE cursor SET after_id=3", []).unwrap();
    }
    for event in h.mock.lock().unwrap().events.iter_mut() {
        event["acked_at_ms"] = json!(2000);
    }
    let puller = h.puller().await;
    assert_eq!(
        h.count("SELECT count(*) FROM dispatch WHERE state='done'"),
        3
    );
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE dedup_key IS NULL"),
        3
    );
    assert_eq!(
        dispatch::resync(&puller.store, 0, now_ms()).await.unwrap(),
        3
    );
    assert!(
        dispatch::resync(&puller.store, 5, now_ms()).await.is_err(),
        "only rewinds"
    );
    puller.cycle().await.unwrap();
    assert_eq!(
        h.count("SELECT count(*) FROM events WHERE dedup_key=source||':'||relay_id AND external_id='ext-'||relay_id"),
        3
    );
    assert_eq!(
        h.count("SELECT count(*) FROM dispatch WHERE state='done'"),
        3
    );
    assert_eq!(
        h.count("SELECT count(*) FROM dispatch"),
        3,
        "nothing dispatched twice"
    );
    assert_eq!(h.count("SELECT after_id FROM cursor"), 3);
    assert!(h.acks().is_empty(), "the relay had them acked");
    let claim = dispatch::claim(&puller.store, &Policy::default(), 10, 60_000, now_ms())
        .await
        .unwrap();
    assert!(claim.events.is_empty());
}

#[tokio::test]
async fn healthz_reports_queue_relay_lag_and_alerts() {
    let h = Harness::new().await;
    h.real_events();
    let puller = h.puller().await;
    puller.cycle().await.unwrap();
    let router = api::router(Arc::new(api::Api {
        store: puller.store.clone(),
        status: puller.status.clone(),
        media_root: h.media_root(),
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/healthz", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let health = || async {
        reqwest::get(&base)
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };

    let body = health().await;
    assert_eq!(body["status"], "ok");
    assert_eq!(body["dispatch"]["pending"], 3);
    assert_eq!(body["dispatch"]["claimed"], 0);
    assert!(body["dispatch"]["oldest_pending_age_ms"].as_i64().unwrap() < 60_000);
    assert!(body["relay"].is_null());
    assert_eq!(body["alerts"], json!([]));

    h.mock.lock().unwrap().lag_ms = Some(11 * 60_000);
    puller.poll_stats().await;
    let (store, policy, now) = (&puller.store, Policy::default(), now_ms());
    let claim = dispatch::claim(store, &policy, 1, 60_000, now)
        .await
        .unwrap();
    dispatch::nack(store, &policy, claim.token, 1, "x".into(), true, now)
        .await
        .unwrap();
    let claim = dispatch::claim(store, &policy, 1, 60_000, now)
        .await
        .unwrap();
    dispatch::nack(store, &policy, claim.token, 2, "y".into(), false, now)
        .await
        .unwrap();
    puller.status.lock().unwrap().consecutive_failures = 5;
    // Event 3 has waited 11 minutes for a consumer.
    let conn = Connection::open(h.db_path()).unwrap();
    conn.execute(
        "UPDATE dispatch SET next_attempt_at_ms=?1 WHERE relay_id=3",
        [now - 11 * 60_000],
    )
    .unwrap();
    let body = health().await;
    assert_eq!(
        body["dispatch"],
        json!({"pending": 2, "claimed": 0, "retrying": 1, "dead": 1, "oldest_pending_age_ms": body["dispatch"]["oldest_pending_age_ms"]})
    );
    assert!(body["dispatch"]["oldest_pending_age_ms"].as_i64().unwrap() >= 11 * 60_000);
    assert_eq!(
        body["relay"],
        json!({"max_id": 3, "unacked": 0, "lag_ms": 660_000})
    );
    assert_eq!(
        body["alerts"],
        json!([
            "dead_letters",
            "oldest_pending",
            "relay_lag",
            "consecutive_failures"
        ])
    );
}
