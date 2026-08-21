//! Speaking chat completions to a backend that does not implement Responses.
//!
//! This used to be a separate HTTP service sitting between the agent and
//! llama.cpp, translating one dialect into the other over an extra hop. Since
//! the fork owns this crate, the translation belongs here instead: one process,
//! one binding, and no second wire format to keep in sync.
//!
//! The transport hands us the already-encoded Responses request and expects
//! Responses events back as SSE data payloads, so this module does exactly two
//! things: reshape the outgoing request into a chat-completions body, and fold
//! the streamed chat chunks back into the Responses events the parser wants.

pub(crate) mod stream;
pub(crate) mod translate;
pub(crate) mod wire;

/// A request that could not be reshaped for a chat-completions backend.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ChatTranslateError {
    /// The transcript held nothing the backend could act on.
    #[error("the request carried no usable input items")]
    EmptyInput,
    /// The encoded request did not match the shape this module expects.
    #[error("malformed request payload: {0}")]
    Payload(#[from] serde_json::Error),
}
