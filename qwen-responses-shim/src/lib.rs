//! A Responses-API front end for an OpenAI-compatible chat-completions server.
//!
//! Nanocodex speaks only the OpenAI Responses dialect. llama.cpp serves only
//! chat completions. This process sits between them: it accepts the Responses
//! request Nanocodex sends, replays it as a chat-completions call, and streams
//! the reply back as the Responses events Nanocodex parses.

pub mod error;
pub mod search;
pub mod stream;
pub mod translate;
pub mod wire;

use std::time::Duration;

use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt as _;
use serde_json::{Value, json};

use crate::{
    error::ShimError,
    stream::{Accumulator, ChatChunk},
    translate::translate,
    wire::ResponsesRequest,
};

/// Shared handler state.
#[derive(Clone)]
pub struct AppState {
    /// HTTP client used for every backend call.
    pub client: reqwest::Client,
    /// Chat-completions base URL without a trailing slash.
    pub backend_url: String,
    /// Bearer token forwarded to the backend.
    pub backend_api_key: Option<String>,
    /// Replaces the model identifier from the request.
    pub model: Option<String>,
    /// Search provider endpoint backing `/v1/alpha/search`.
    pub search_url: String,
    /// Result references so `open` can resolve an id from an earlier search.
    pub refs: crate::search::RefStore,
}


impl AppState {
    /// Builds handler state around a client with the given connect timeout.
    ///
    /// # Errors
    ///
    /// Returns an error when the HTTP client cannot be constructed.
    pub fn new(
        backend_url: &str,
        backend_api_key: Option<String>,
        model: Option<String>,
        connect_timeout: Duration,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder()
                .connect_timeout(connect_timeout)
                .build()?,
            backend_url: backend_url.trim_end_matches('/').to_owned(),
            backend_api_key,
            model,
            search_url: std::env::var("SHIM_SEARCH_URL")
                .unwrap_or_else(|_| String::from("https://lite.duckduckgo.com/lite/")),
            refs: crate::search::RefStore::default(),
        })
    }
}

/// Builds the router serving the Responses dialect.
pub fn app(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(models))
        .route("/v1/responses", post(responses))
        // Nanocodex's web_search tool posts here. Unimplemented, it 404s on
        // every call and the model wastes turns finding that out.
        .route("/v1/alpha/search", post(crate::search::search))
        .with_state(state)
}
pub async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

pub async fn models(State(state): State<AppState>) -> Response {
    let endpoint = format!("{}/models", state.backend_url);
    let mut request = state.client.get(&endpoint);
    if let Some(key) = &state.backend_api_key {
        request = request.bearer_auth(key);
    }
    match request.send().await {
        Ok(response) => match response.json::<Value>().await {
            Ok(body) => Json(body).into_response(),
            Err(error) => ShimError::Transport(error).into_response(),
        },
        Err(error) => ShimError::Transport(error).into_response(),
    }
}

pub async fn responses(
    State(state): State<AppState>,
    Json(request): Json<ResponsesRequest>,
) -> Result<Response, ShimError> {
    let response_id = response_id();

    // A warmup probe asks the provider to prime a connection without
    // generating. There is nothing to prime here, so answer it directly.
    if request.generate == Some(false) {
        tracing::debug!(%response_id, "answering a warmup probe");
        return Ok(sse_response(Body::from(warmup_body(&response_id))));
    }

    let model = state
        .model
        .clone()
        .unwrap_or_else(|| request.model.clone());
    let translated = translate(request, &model)?;
    let registry = translated.registry;

    tracing::debug!(
        %response_id,
        %model,
        messages = translated.request.messages.len(),
        tools = translated.request.tools.len(),
        "forwarding a turn to the backend"
    );

    let endpoint = format!("{}/chat/completions", state.backend_url);
    let mut outbound = state.client.post(&endpoint).json(&translated.request);
    if let Some(key) = &state.backend_api_key {
        outbound = outbound.bearer_auth(key);
    }

    let upstream = outbound.send().await?;
    let status = upstream.status();
    if !status.is_success() {
        let body = upstream.text().await.unwrap_or_default();
        let mut body: String = body.chars().take(2000).collect();
        if body.is_empty() {
            body.push_str("<empty body>");
        }
        return Err(ShimError::Backend {
            status: StatusCode::from_u16(status.as_u16())
                .unwrap_or(StatusCode::BAD_GATEWAY),
            body,
        });
    }

    let mut accumulator = Accumulator::new(response_id, registry);
    let body = Body::from_stream(async_stream::stream! {
        yield encode(&accumulator.created_event());

        let mut chunks = upstream.bytes_stream();
        let mut buffer = Vec::new();
        let mut finished = false;

        while !finished {
            let Some(chunk) = chunks.next().await else {
                break;
            };
            let chunk = match chunk {
                Ok(chunk) => chunk,
                Err(error) => {
                    tracing::warn!(%error, "the backend stream ended early");
                    break;
                }
            };
            buffer.extend_from_slice(&chunk);

            while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
                let line = buffer.drain(..=position).collect::<Vec<u8>>();
                let Ok(line) = std::str::from_utf8(&line) else {
                    tracing::warn!("skipping a line that was not valid UTF-8");
                    continue;
                };
                let Some(payload) = line.trim_end().strip_prefix("data:") else {
                    continue;
                };
                let payload = payload.trim();
                if payload.is_empty() {
                    continue;
                }
                if payload == "[DONE]" {
                    finished = true;
                    break;
                }
                match serde_json::from_str::<ChatChunk>(payload) {
                    Ok(parsed) => {
                        for event in accumulator.push(parsed) {
                            yield encode(&event);
                        }
                    }
                    Err(error) => {
                        tracing::warn!(%error, payload, "skipping an unparseable chunk");
                    }
                }
            }
        }

        for event in accumulator.finish() {
            yield encode(&event);
        }
        yield Ok::<Bytes, std::convert::Infallible>(Bytes::from_static(b"data: [DONE]\n\n"));
    });

    Ok(sse_response(body))
}

fn sse_response(body: Body) -> Response {
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

fn warmup_body(response_id: &str) -> String {
    let created = json!({
        "type": "response.created",
        "response": { "id": response_id, "status": "in_progress" },
    });
    let completed = json!({
        "type": "response.completed",
        "response": {
            "id": response_id,
            "status": "completed",
            "end_turn": true,
            "output": [],
            "usage": { "input_tokens": 0, "output_tokens": 0, "total_tokens": 0 },
        },
    });
    format!("data: {created}\n\ndata: {completed}\n\ndata: [DONE]\n\n")
}

fn encode(event: &Value) -> Result<Bytes, std::convert::Infallible> {
    Ok(Bytes::from(format!("data: {event}\n\n")))
}

/// Builds an identifier unique within this process.
fn response_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    format!("resp_{millis:x}{sequence:04x}")
}
