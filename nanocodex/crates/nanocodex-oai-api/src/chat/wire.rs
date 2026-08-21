//! Wire types for both dialects: the Responses request Nanocodex sends, and
//! the chat-completions request the backend accepts.

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------- inbound --

/// One `POST /v1/responses` body.
///
/// Unknown fields are ignored on purpose: Nanocodex sends OpenAI-only controls
/// such as `prompt_cache_key`, `service_tier`, and `client_metadata` that a
/// local backend has no use for.
#[derive(Debug, Deserialize)]
pub(crate) struct ResponsesRequest {
    /// On-wire model identifier, forwarded to the backend unchanged.
    pub(crate) model: String,
    /// Ordered transcript, including tool declarations.
    #[serde(default)]
    pub(crate) input: Vec<InputItem>,
    /// Top-level tool declarations, when the client sends them here instead.
    #[serde(default)]
    pub(crate) tools: Vec<ToolDefinition>,
    /// Top-level system instructions, when the client sends them here.
    #[serde(default)]
    pub(crate) instructions: Option<String>,
    /// Reasoning controls; only `effort` is honoured.
    #[serde(default)]
    pub(crate) reasoning: Option<ReasoningControls>,
    /// `Some(false)` marks a non-generating warmup probe.
    #[serde(default)]
    pub(crate) generate: Option<bool>,
}

/// Reasoning controls carried by a Responses request.
#[derive(Debug, Deserialize)]
pub(crate) struct ReasoningControls {
    /// Requested reasoning effort, mapped onto Qwen's `reasoning_effort`.
    #[serde(default)]
    pub(crate) effort: Option<String>,
}

/// One item of the Responses transcript.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum InputItem {
    /// Tool declarations delivered inside the transcript prefix.
    AdditionalTools {
        /// Declared tools.
        #[serde(default)]
        tools: Vec<ToolDefinition>,
    },
    /// A developer, user, or assistant message.
    Message {
        /// Author of the message.
        role: Role,
        /// Ordered multimodal parts.
        #[serde(default)]
        content: Vec<ContentPart>,
    },
    /// A JSON-schema tool call the model previously emitted.
    FunctionCall {
        /// Model-visible tool name.
        name: String,
        /// Namespace the tool was declared under.
        #[serde(default)]
        namespace: Option<String>,
        /// JSON argument document.
        arguments: String,
        /// Call identity paired with the output item.
        call_id: String,
    },
    /// The result of a JSON-schema tool call.
    FunctionCallOutput {
        /// Call identity paired with the call item.
        call_id: String,
        /// Tool result.
        output: OutputBody,
    },
    /// A free-form tool call the model previously emitted.
    CustomToolCall {
        /// Call identity paired with the output item.
        call_id: String,
        /// Model-visible tool name.
        name: String,
        /// Namespace the tool was declared under.
        #[serde(default)]
        namespace: Option<String>,
        /// Raw tool input.
        input: String,
    },
    /// The result of a free-form tool call.
    CustomToolCallOutput {
        /// Call identity paired with the call item.
        call_id: String,
        /// Tool result.
        output: OutputBody,
    },
    /// Reasoning items and any future item type, both dropped.
    #[serde(other)]
    Unsupported,
}

/// Author of a Responses message.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Role {
    /// Harness instructions; becomes a chat `system` message.
    Developer,
    /// User input.
    User,
    /// Model output.
    Assistant,
}

impl Role {
    /// Returns the chat-completions role name.
    pub const fn as_chat_role(self) -> &'static str {
        match self {
            Self::Developer => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One part of a message body.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ContentPart {
    /// Model-visible input text.
    InputText {
        /// Text.
        text: String,
    },
    /// Assistant output text.
    OutputText {
        /// Text.
        text: String,
    },
    /// Image input, forwarded as an OpenAI image part.
    InputImage {
        /// Data URL or remote URL.
        image_url: String,
    },
    /// Audio and any future part type, both dropped.
    #[serde(other)]
    Unsupported,
}

/// A tool result, sent either as a bare string or as multimodal parts.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum OutputBody {
    /// Plain text result.
    Text(String),
    /// Ordered result parts.
    Parts(Vec<OutputPart>),
}

impl OutputBody {
    /// Flattens the result into the plain text a chat `tool` message carries.
    pub(crate) fn into_text(self) -> String {
        match self {
            Self::Text(text) => text,
            Self::Parts(parts) => {
                let mut flattened = String::new();
                for part in parts {
                    if let OutputPart::InputText { text } = part {
                        if !flattened.is_empty() {
                            flattened.push('\n');
                        }
                        flattened.push_str(&text);
                    }
                }
                flattened
            }
        }
    }
}

/// One part of a tool result.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum OutputPart {
    /// Text result.
    InputText {
        /// Text.
        text: String,
    },
    /// Image and any future part type, both dropped.
    #[serde(other)]
    Unsupported,
}

/// A tool the model may call.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum ToolDefinition {
    /// JSON-schema tool.
    Function {
        /// Model-visible name.
        name: String,
        /// Usage guidance.
        #[serde(default)]
        description: String,
        /// Argument schema.
        #[serde(default)]
        parameters: Option<Value>,
    },
    /// A group of related tools sharing one namespace.
    Namespace {
        /// Namespace name.
        name: String,
        /// Namespace guidance.
        #[serde(default)]
        description: String,
        /// Tools declared under the namespace.
        #[serde(default)]
        tools: Vec<ToolDefinition>,
    },
    /// Free-form tool taking one unstructured string.
    Custom {
        /// Model-visible name.
        name: String,
        /// Usage guidance.
        #[serde(default)]
        description: String,
    },
    /// Provider-native tool search and any future tool type, both dropped.
    #[serde(other)]
    Unsupported,
}

// --------------------------------------------------------------- outbound --

/// One `POST /v1/chat/completions` body.
#[derive(Debug, Serialize)]
pub(crate) struct ChatRequest {
    /// Backend model identifier.
    pub(crate) model: String,
    /// Ordered chat transcript.
    pub(crate) messages: Vec<ChatMessage>,
    /// Declared tools; omitted when empty so non-tool backends still answer.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tools: Vec<ChatTool>,
    /// Tool selection policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_choice: Option<&'static str>,
    /// Always true; the shim only speaks streaming.
    pub(crate) stream: bool,
    /// Asks llama.cpp to append a final usage-bearing chunk.
    pub(crate) stream_options: StreamOptions,
    /// Qwen chat-template controls such as `reasoning_effort`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) chat_template_kwargs: Option<Value>,
}

/// Streaming options accepted by llama.cpp and vLLM.
#[derive(Debug, Serialize)]
pub(crate) struct StreamOptions {
    /// Requests a trailing chunk carrying token accounting.
    pub(crate) include_usage: bool,
}

/// One chat-completions message.
#[derive(Debug, Serialize)]
pub(crate) struct ChatMessage {
    /// Message role.
    pub(crate) role: &'static str,
    /// Text or multimodal content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) content: Option<Value>,
    /// Tool calls attached to an assistant message.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) tool_calls: Vec<ChatToolCall>,
    /// Call identity carried by a `tool` message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tool_call_id: Option<String>,
}

/// One tool call on an assistant message.
#[derive(Debug, Serialize)]
pub(crate) struct ChatToolCall {
    /// Call identity.
    pub(crate) id: String,
    /// Always `function`.
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    /// Called function.
    pub(crate) function: ChatFunctionCall,
}

/// The function half of a tool call.
#[derive(Debug, Serialize)]
pub(crate) struct ChatFunctionCall {
    /// Flattened tool name.
    pub(crate) name: String,
    /// JSON argument document.
    pub(crate) arguments: String,
}

/// One declared chat-completions tool.
#[derive(Debug, Serialize)]
pub(crate) struct ChatTool {
    /// Always `function`.
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
    /// Function declaration.
    pub(crate) function: ChatToolFunction,
}

/// The declaration half of a chat-completions tool.
#[derive(Debug, Serialize)]
pub(crate) struct ChatToolFunction {
    /// Flattened tool name.
    pub(crate) name: String,
    /// Usage guidance.
    pub(crate) description: String,
    /// Argument schema.
    pub(crate) parameters: Value,
}
