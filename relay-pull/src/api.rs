//! Read-only local API on loopback: health, the ingested events in the
//! relay's page shape, and recorded media files. No write routes.
use crate::{Status, media, store::Page, store::Store};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use factory_db::Scope;
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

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
    let status = api.status.lock().unwrap().clone();
    let mut body = shared::build_info_json("");
    let fields = body.as_object_mut().expect("build info is an object");
    fields.insert("status".into(), json!("ok"));
    fields.insert("cursor".into(), json!(cursor));
    fields.insert("counts".into(), json!(counts));
    if let serde_json::Value::Object(loop_status) = json!(status) {
        fields.extend(loop_status);
    }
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
