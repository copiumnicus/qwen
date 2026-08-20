//! Error type shared by the request and streaming paths.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;

/// Any failure the shim can report to a Responses client.
#[derive(Debug, thiserror::Error)]
pub enum ShimError {
    /// The chat-completions backend could not be reached.
    #[error("chat-completions backend unreachable: {0}")]
    Transport(#[from] reqwest::Error),
    /// The backend answered with a non-success status.
    #[error("chat-completions backend returned {status}: {body}")]
    Backend {
        /// Status line reported by the backend.
        status: StatusCode,
        /// Body text, truncated by the caller.
        body: String,
    },
    /// A request or backend payload did not match the expected shape.
    #[error("malformed payload: {0}")]
    Payload(#[from] serde_json::Error),
    /// The Responses request contained nothing the model could act on.
    #[error("the request carried no usable input items")]
    EmptyInput,
}

impl IntoResponse for ShimError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Backend { status, .. } => *status,
            Self::EmptyInput | Self::Payload(_) => StatusCode::BAD_REQUEST,
            Self::Transport(_) => StatusCode::BAD_GATEWAY,
        };
        tracing::warn!(error = %self, %status, "responding with an error");
        let body = json!({
            "error": {
                "message": self.to_string(),
                "type": "shim_error",
                "code": status.as_u16(),
            }
        });
        (status, Json(body)).into_response()
    }
}
