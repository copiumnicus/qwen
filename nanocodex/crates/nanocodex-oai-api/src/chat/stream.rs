//! Accumulates chat-completions chunks and emits the Responses events
//! Nanocodex consumes.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use super::translate::ToolRegistry;

/// One streamed chat-completions chunk.
#[derive(Debug, Deserialize)]
pub(crate) struct ChatChunk {
    /// Zero or one choice; the shim never requests `n > 1`.
    #[serde(default)]
    pub(crate) choices: Vec<ChatChoice>,
    /// Trailing token accounting when `include_usage` was honoured.
    #[serde(default)]
    pub(crate) usage: Option<ChatUsage>,
}

/// One choice inside a chunk.
#[derive(Debug, Deserialize)]
pub(crate) struct ChatChoice {
    /// Incremental payload.
    #[serde(default)]
    pub(crate) delta: ChatDelta,
    /// Terminal reason, present on the last chunk of the choice.
    #[serde(default)]
    pub(crate) finish_reason: Option<String>,
}

/// The incremental payload of one choice.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct ChatDelta {
    /// Assistant text.
    #[serde(default)]
    pub(crate) content: Option<String>,
    /// Thinking text, emitted by llama.cpp and vLLM for reasoning models.
    #[serde(default)]
    pub(crate) reasoning_content: Option<String>,
    /// Partial tool calls, addressed by index.
    #[serde(default)]
    pub(crate) tool_calls: Vec<ChatToolCallDelta>,
}

/// A partial tool call.
#[derive(Debug, Deserialize)]
pub(crate) struct ChatToolCallDelta {
    /// Position of the call within the message.
    #[serde(default)]
    pub(crate) index: usize,
    /// Call identity, sent once.
    #[serde(default)]
    pub(crate) id: Option<String>,
    /// Partial function payload.
    #[serde(default)]
    pub(crate) function: Option<ChatFunctionDelta>,
}

/// The function half of a partial tool call.
#[derive(Debug, Deserialize)]
pub(crate) struct ChatFunctionDelta {
    /// Flattened tool name, sent once.
    #[serde(default)]
    pub(crate) name: Option<String>,
    /// Argument fragment.
    #[serde(default)]
    pub(crate) arguments: Option<String>,
}

/// Token accounting reported by the backend.
#[derive(Debug, Deserialize)]
pub(crate) struct ChatUsage {
    /// Prompt tokens.
    #[serde(default)]
    pub(crate) prompt_tokens: u64,
    /// Generated tokens.
    #[serde(default)]
    pub(crate) completion_tokens: u64,
    /// Prompt plus generated tokens.
    #[serde(default)]
    pub(crate) total_tokens: u64,
}

#[derive(Debug, Default)]
struct PartialCall {
    id: Option<String>,
    name: String,
    arguments: String,
}

/// Folds chunks into Responses items and events.
pub(crate) struct Accumulator {
    response_id: String,
    registry: ToolRegistry,
    text: String,
    reasoning: String,
    calls: BTreeMap<usize, PartialCall>,
    finish_reason: Option<String>,
    usage: Option<ChatUsage>,
    message_opened: bool,
}

impl Accumulator {
    /// Creates an accumulator for one response.
    #[must_use]
    pub(crate) fn new(response_id: String, registry: ToolRegistry) -> Self {
        Self {
            response_id,
            registry,
            text: String::new(),
            reasoning: String::new(),
            calls: BTreeMap::new(),
            finish_reason: None,
            usage: None,
            message_opened: false,
        }
    }

    /// Returns the `response.created` event opening the stream.
    #[must_use]
    pub(crate) fn created_event(&self) -> Value {
        json!({
            "type": "response.created",
            "response": { "id": self.response_id, "status": "in_progress" },
        })
    }

    /// Folds one chunk in and returns the events it produces.
    pub(crate) fn push(&mut self, chunk: ChatChunk) -> Vec<Value> {
        let mut events = Vec::new();
        if let Some(usage) = chunk.usage {
            self.usage = Some(usage);
        }

        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason {
                self.finish_reason = Some(reason);
            }
            if let Some(reasoning) = choice.delta.reasoning_content
                && !reasoning.is_empty()
            {
                self.reasoning.push_str(&reasoning);
                events.push(json!({
                    "type": "response.reasoning_text.delta",
                    "delta": reasoning,
                    "content_index": 0,
                }));
            }
            if let Some(content) = choice.delta.content
                && !content.is_empty()
            {
                if !self.message_opened {
                    self.message_opened = true;
                    events.push(json!({
                        "type": "response.output_item.added",
                        "output_index": 0,
                        "item": {
                            "type": "message",
                            "id": self.message_id(),
                            "role": "assistant",
                            "content": [],
                            "status": "in_progress",
                        },
                    }));
                }
                self.text.push_str(&content);
                events.push(json!({
                    "type": "response.output_text.delta",
                    "output_index": 0,
                    "delta": content,
                }));
            }
            for delta in choice.delta.tool_calls {
                let call = self.calls.entry(delta.index).or_default();
                if let Some(id) = delta.id {
                    call.id = Some(id);
                }
                if let Some(function) = delta.function {
                    if let Some(name) = function.name {
                        call.name.push_str(&name);
                    }
                    if let Some(arguments) = function.arguments {
                        call.arguments.push_str(&arguments);
                    }
                }
            }
        }
        events
    }

    /// Closes the response and returns its terminal events.
    #[must_use]
    pub(crate) fn finish(self) -> Vec<Value> {
        let mut events = Vec::new();
        let mut output = Vec::new();
        let mut output_index = 0_u32;

        if !self.text.is_empty() {
            let item = json!({
                "type": "message",
                "id": self.message_id(),
                "role": "assistant",
                "content": [{ "type": "output_text", "text": self.text }],
                "status": "completed",
            });
            events.push(json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item,
            }));
            output.push(item);
            output_index += 1;
        }

        let has_calls = !self.calls.is_empty();
        for (index, call) in self.calls {
            let call_id = call
                .id
                .unwrap_or_else(|| format!("{}-call{index}", self.response_id));
            let item = match self.registry.resolve(&call.name) {
                Some(declared) if declared.is_custom => json!({
                    "type": "custom_tool_call",
                    "id": format!("{}-fc{index}", self.response_id),
                    "call_id": call_id,
                    "name": declared.name,
                    "namespace": declared.namespace,
                    "input": free_form_input(&call.arguments),
                    "status": "completed",
                }),
                Some(declared) => json!({
                    "type": "function_call",
                    "id": format!("{}-fc{index}", self.response_id),
                    "call_id": call_id,
                    "name": declared.name,
                    "namespace": declared.namespace,
                    "arguments": normalized_arguments(&call.arguments),
                    "status": "completed",
                }),
                None => json!({
                    "type": "function_call",
                    "id": format!("{}-fc{index}", self.response_id),
                    "call_id": call_id,
                    "name": call.name,
                    "arguments": normalized_arguments(&call.arguments),
                    "status": "completed",
                }),
            };
            events.push(json!({
                "type": "response.output_item.done",
                "output_index": output_index,
                "item": item,
            }));
            output.push(item);
            output_index += 1;
        }

        let usage = self.usage.map_or_else(
            || json!({ "input_tokens": 0, "output_tokens": 0, "total_tokens": 0 }),
            |usage| {
                json!({
                    "input_tokens": usage.prompt_tokens,
                    "output_tokens": usage.completion_tokens,
                    "total_tokens": usage.total_tokens,
                })
            },
        );

        events.push(json!({
            "type": "response.completed",
            "response": {
                "id": self.response_id,
                "status": "completed",
                "end_turn": !has_calls,
                "output": output,
                "usage": usage,
            },
        }));
        events
    }

    fn message_id(&self) -> String {
        format!("{}-msg", self.response_id)
    }
}

/// Unwraps the `{"input": "..."}` envelope a free-form tool is declared with.
///
/// A model that ignores the envelope and answers with a bare string still works:
/// the raw arguments are passed through unchanged.
fn free_form_input(arguments: &str) -> String {
    let Ok(Value::Object(document)) = serde_json::from_str::<Value>(arguments) else {
        return arguments.to_owned();
    };
    match document.get("input") {
        Some(Value::String(input)) => input.clone(),
        Some(other) => other.to_string(),
        None => arguments.to_owned(),
    }
}

/// Guarantees the arguments field is a JSON document, as the Responses item
/// contract requires. Small models occasionally emit an empty fragment.
fn normalized_arguments(arguments: &str) -> String {
    let trimmed = arguments.trim();
    if trimmed.is_empty() {
        return "{}".to_owned();
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(_) => trimmed.to_owned(),
        Err(error) => {
            tracing::warn!(%error, arguments = trimmed, "tool arguments were not valid JSON");
            json!({ "input": trimmed }).to_string()
        }
    }
}
