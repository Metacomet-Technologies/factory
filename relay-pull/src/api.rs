//! The local APIs. On loopback, read-only: health, the ingested events in the
//! relay's page shape, and recorded media files. On the Unix socket, the
//! dispatch queue (`dispatch_router`): claim, ack, nack, extend, dead letters.
use crate::{
    Relay, Status, dispatch, media, now_ms,
    store::{Page, Store},
};
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use factory_db::Scope;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// `/healthz` alert thresholds.
pub const ALERT_AGE_MS: i64 = 10 * 60_000;
pub const ALERT_FAILURES: u32 = 5;

const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

pub struct Api {
    pub store: Arc<Store>,
    pub status: Arc<Mutex<Status>>,
    pub media_root: PathBuf,
}

pub fn router(api: Arc<Api>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/events", get(events))
        .route("/media/{*key}", get(media_file))
        .with_state(api)
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "ok": false, "error": message }))).into_response()
}

fn internal(error_value: anyhow::Error) -> Response {
    tracing::warn!(error = format!("{error_value:#}"), "local API error");
    error(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
}

async fn healthz(State(api): State<Arc<Api>>) -> Response {
    let (cursor, counts) = match api.store.counts(&Scope::default()).await {
        Ok(values) => values,
        Err(e) => return internal(e),
    };
    let queue = match dispatch::counts(&api.store, now_ms()).await {
        Ok(queue) => queue,
        Err(e) => return internal(e),
    };
    let status = api.status.lock().unwrap().clone();
    let mut alerts = Vec::new();
    if queue.dead > 0 {
        alerts.push("dead_letters");
    }
    if queue.oldest_pending_age_ms.unwrap_or(0) > ALERT_AGE_MS {
        alerts.push("oldest_pending");
    }
    if status.relay.as_ref().and_then(|r| r.lag_ms).unwrap_or(0) > ALERT_AGE_MS {
        alerts.push("relay_lag");
    }
    if status.consecutive_failures >= ALERT_FAILURES {
        alerts.push("consecutive_failures");
    }
    let mut body = shared::build_info_json("");
    let fields = body.as_object_mut().expect("build info is an object");
    fields.insert("status".into(), json!("ok"));
    fields.insert("cursor".into(), json!(cursor));
    fields.insert("counts".into(), json!(counts));
    if let serde_json::Value::Object(loop_status) = json!(status) {
        fields.extend(loop_status);
    }
    fields.insert("dispatch".into(), json!(queue));
    fields.insert("alerts".into(), json!(alerts));
    Json(body).into_response()
}

fn safe_integer(value: Option<&String>, default: i64) -> Option<i64> {
    match value {
        None => Some(default),
        Some(text)
            if !text.is_empty() && text.len() <= 16 && text.bytes().all(|b| b.is_ascii_digit()) =>
        {
            text.parse().ok().filter(|v| *v <= MAX_SAFE_INTEGER)
        }
        Some(_) => None,
    }
}

async fn events(
    State(api): State<Arc<Api>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(after_id) = safe_integer(query.get("after_id"), 0) else {
        return error(
            StatusCode::BAD_REQUEST,
            "after_id must be a safe integer >= 0",
        );
    };
    let Some(limit) = safe_integer(query.get("limit"), 50).filter(|l| (1..=100).contains(l)) else {
        return error(
            StatusCode::BAD_REQUEST,
            "limit must be an integer from 1 to 100",
        );
    };
    let source = query.get("source").cloned();
    if source
        .as_deref()
        .is_some_and(|s| s != "resend" && s != "telegram")
    {
        return error(StatusCode::BAD_REQUEST, "source must be resend or telegram");
    }
    match api
        .store
        .events(&Scope::default(), after_id, source, limit)
        .await
    {
        Ok(events) => Json(Page {
            next_after_id: events.last().map_or(after_id, |e| e.id),
            has_more: events.len() as i64 == limit,
            events,
        })
        .into_response(),
        Err(e) => internal(e),
    }
}

/// Serve only files recorded in the media table, by key, never a raw path.
async fn media_file(State(api): State<Arc<Api>>, Path(key): Path<String>) -> Response {
    if media::validate_key(&key).is_err() {
        return error(StatusCode::NOT_FOUND, "media not found");
    }
    let record = match api.store.media(&Scope::default(), key).await {
        Ok(Some(record)) => record,
        Ok(None) => return error(StatusCode::NOT_FOUND, "media not found"),
        Err(e) => return internal(e),
    };
    let root = api.media_root.clone();
    let stored = record.path.clone();
    let bytes = match tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<u8>> {
        Ok(std::fs::read(media::resolve(&root, &stored)?)?)
    })
    .await
    {
        Ok(Ok(bytes)) if bytes.len() as i64 == record.size => bytes,
        Ok(Ok(_)) => return internal(anyhow::anyhow!("media {} size changed on disk", record.key)),
        Ok(Err(e)) => return internal(e.context(format!("media {}", record.key))),
        Err(e) => return internal(e.into()),
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, record.content_type),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
            (header::CACHE_CONTROL, "private, no-store".into()),
        ],
        bytes,
    )
        .into_response();
    if let Some(etag) = record.etag.and_then(|e| e.parse().ok()) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    response
}

/// The dispatch socket's state. `relay` fetches missing media on replay.
pub struct DispatchApi {
    pub store: Arc<Store>,
    pub policy: dispatch::Policy,
    pub relay: Arc<Relay>,
    pub media_root: PathBuf,
}

/// Served only on the Unix socket, never on TCP.
pub fn dispatch_router(api: Arc<DispatchApi>) -> Router {
    Router::new()
        .route("/dispatch/claim", post(claim))
        .route("/dispatch/ack", post(ack))
        .route("/dispatch/nack", post(nack))
        .route("/dispatch/extend", post(extend))
        .route("/dlq", get(dlq))
        .route("/dlq/{id}/replay", post(replay))
        .with_state(api)
}

const MAX_LEASE_MS: i64 = 3_600_000;

fn ids_ok(ids: &[i64]) -> bool {
    (1..=1000).contains(&ids.len()) && ids.iter().all(|id| *id > 0)
}

fn lease(requested: Option<i64>, policy: &dispatch::Policy) -> Option<i64> {
    let lease = requested.unwrap_or(policy.lease_ms);
    (1000..=MAX_LEASE_MS).contains(&lease).then_some(lease)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRequest {
    limit: Option<i64>,
    lease_ms: Option<i64>,
}

async fn claim(
    State(api): State<Arc<DispatchApi>>,
    input: Result<Json<ClaimRequest>, JsonRejection>,
) -> Response {
    let request = match input {
        Ok(Json(request)) => request,
        Err(rejection) => return error(StatusCode::BAD_REQUEST, &rejection.body_text()),
    };
    let Some(limit) = Some(request.limit.unwrap_or(10)).filter(|l| (1..=100).contains(l)) else {
        return error(StatusCode::BAD_REQUEST, "limit must be from 1 to 100");
    };
    let Some(lease_ms) = lease(request.lease_ms, &api.policy) else {
        return error(
            StatusCode::BAD_REQUEST,
            "lease_ms must be from 1000 to 3600000",
        );
    };
    match dispatch::claim(&api.store, &api.policy, limit, lease_ms, now_ms()).await {
        Ok(claim) => Json(claim).into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AckRequest {
    token: String,
    ids: Vec<i64>,
}

async fn ack(
    State(api): State<Arc<DispatchApi>>,
    input: Result<Json<AckRequest>, JsonRejection>,
) -> Response {
    let request = match input {
        Ok(Json(request)) => request,
        Err(rejection) => return error(StatusCode::BAD_REQUEST, &rejection.body_text()),
    };
    if !ids_ok(&request.ids) {
        return error(StatusCode::BAD_REQUEST, "ids must be 1-1000 positive ids");
    }
    match dispatch::ack(&api.store, request.token, request.ids, now_ms()).await {
        Ok(acked) => {
            let status = if acked.stale.is_empty() {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            let body =
                json!({"ok": acked.stale.is_empty(), "acked": acked.acked, "stale": acked.stale});
            (status, Json(body)).into_response()
        }
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NackRequest {
    token: String,
    id: i64,
    error: String,
    #[serde(default)]
    permanent: bool,
}

async fn nack(
    State(api): State<Arc<DispatchApi>>,
    input: Result<Json<NackRequest>, JsonRejection>,
) -> Response {
    let request = match input {
        Ok(Json(request)) => request,
        Err(rejection) => return error(StatusCode::BAD_REQUEST, &rejection.body_text()),
    };
    let id = request.id;
    match dispatch::nack(
        &api.store,
        &api.policy,
        request.token,
        id,
        request.error,
        request.permanent,
        now_ms(),
    )
    .await
    {
        Ok(Some(nacked)) => {
            let mut body = json!(nacked);
            body["ok"] = json!(true);
            Json(body).into_response()
        }
        Ok(None) => (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "error": "lease lost", "stale": [id]})),
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtendRequest {
    token: String,
    ids: Vec<i64>,
    lease_ms: Option<i64>,
}

async fn extend(
    State(api): State<Arc<DispatchApi>>,
    input: Result<Json<ExtendRequest>, JsonRejection>,
) -> Response {
    let request = match input {
        Ok(Json(request)) => request,
        Err(rejection) => return error(StatusCode::BAD_REQUEST, &rejection.body_text()),
    };
    if !ids_ok(&request.ids) {
        return error(StatusCode::BAD_REQUEST, "ids must be 1-1000 positive ids");
    }
    let Some(lease_ms) = lease(request.lease_ms, &api.policy) else {
        return error(
            StatusCode::BAD_REQUEST,
            "lease_ms must be from 1000 to 3600000",
        );
    };
    match dispatch::extend(&api.store, request.token, request.ids, lease_ms, now_ms()).await {
        Ok(stale) if stale.is_empty() => Json(json!({"ok": true})).into_response(),
        Ok(stale) => (
            StatusCode::CONFLICT,
            Json(json!({"ok": false, "error": "lease lost", "stale": stale})),
        )
            .into_response(),
        Err(e) => internal(e),
    }
}

async fn dlq(State(api): State<Arc<DispatchApi>>) -> Response {
    match dispatch::dead_letters(&api.store).await {
        Ok(rows) => Json(json!({"dead": rows})).into_response(),
        Err(e) => internal(e),
    }
}

/// Fetch the dead letter's missing media first, then make it pending.
async fn replay(State(api): State<Arc<DispatchApi>>, Path(id): Path<i64>) -> Response {
    let missing = match api.store.missing_media(&Scope::default(), id).await {
        Ok(missing) => missing,
        Err(e) => return internal(e),
    };
    let mut files = Vec::new();
    for key in &missing {
        match api.relay.download(key, id, &api.media_root).await {
            Ok(file) => files.push(file),
            Err(failure) => {
                let message = format!("media: {key}: {failure}");
                if let Err(e) =
                    dispatch::record_error(&api.store, id, message.clone(), now_ms()).await
                {
                    return internal(e);
                }
                return error(StatusCode::BAD_GATEWAY, &message);
            }
        }
    }
    if !missing.is_empty()
        && let Err(e) = api
            .store
            .repair_media(&Scope::default(), id, files, now_ms())
            .await
    {
        return internal(e);
    }
    match dispatch::replay(&api.store, vec![id], now_ms()).await {
        Ok(replayed) if replayed == [id] => Json(
            json!({"ok": true, "relay_id": id, "state": "pending", "media_fetched": missing.len()}),
        )
        .into_response(),
        Ok(_) => error(StatusCode::CONFLICT, "not a dead letter"),
        Err(e) => internal(e),
    }
}

/// One HTTP/1.1 request over a Unix socket, for the CLI and tests. Returns the
/// status and the JSON body.
pub async fn unix_request(
    socket: &std::path::Path,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> anyhow::Result<(u16, Value)> {
    let mut stream = tokio::net::UnixStream::connect(socket)
        .await
        .with_context(|| format!("connect {}", socket.display()))?;
    let body = body.map(Value::to_string).unwrap_or_default();
    stream
        .write_all(
            format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let text = String::from_utf8(response).context("response is not UTF-8")?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .context("response has no header end")?;
    ensure!(
        !head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked"),
        "chunked responses are not supported"
    );
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .context("response has no status")?;
    Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
}
