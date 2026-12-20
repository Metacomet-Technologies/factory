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
    Puller, Relay, Status, Timing, api, jwt::Signer, jwt::verify, now_ms, run, store::Store,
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
            relay: Relay::new(&self.url, Signer::load(&self.key_file).unwrap(), timing()).unwrap(),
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
    let files = puller.download_media(&page).await.unwrap();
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
    let files = puller.download_media(&page).await.unwrap();
    puller
        .store
        .commit(&Scope::default(), page.events, files, now_ms())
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
            .commit(&Scope::default(), page.events, Vec::new(), now_ms())
            .await
            .unwrap();
    }
    assert_eq!(puller.ack_pending().await.unwrap(), 1500);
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
        .filter(|s| s.method == "GET")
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
    let files = puller.download_media(&page).await.unwrap();
    let scope = Scope::default();
    puller
        .store
        .commit(&scope, page.events, files, now_ms())
        .await
        .unwrap();
    // 3 event inserts, 2 media upserts, 1 cursor update.
    assert_eq!(scope.counts().data, 6);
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
