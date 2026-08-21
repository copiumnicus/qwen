//! Turns a Responses request into a chat-completions request, and remembers
//! enough about the declared tools to rebuild Responses items from the reply.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::{
    ChatTranslateError,
    wire::{
        ChatFunctionCall, ChatMessage, ChatRequest, ChatTool, ChatToolCall, ChatToolFunction,
        ContentPart, InputItem, ReasoningControls, ResponsesRequest, Role, StreamOptions,
        ToolDefinition,
    },
};

/// Separator used to flatten a namespaced tool into one chat tool name.
const NAMESPACE_SEPARATOR: &str = "__";

/// How a tool was declared, which decides the item type emitted for its call.
#[derive(Clone, Debug)]
pub(crate) struct DeclaredTool {
    /// Model-visible name without the namespace.
    pub(crate) name: String,
    /// Namespace the tool was declared under, when any.
    pub(crate) namespace: Option<String>,
    /// Whether the tool takes one free-form string instead of a JSON document.
    pub(crate) is_custom: bool,
}

/// Flattened-name lookup rebuilt for every request.
#[derive(Clone, Debug, Default)]
pub(crate) struct ToolRegistry {
    tools: HashMap<String, DeclaredTool>,
}

impl ToolRegistry {
    /// Resolves a flattened chat tool name back to its declaration.
    #[must_use]
    pub(crate) fn resolve(&self, flat_name: &str) -> Option<&DeclaredTool> {
        self.tools.get(flat_name)
    }

    fn insert(&mut self, flat_name: String, declared: DeclaredTool) {
        self.tools.insert(flat_name, declared);
    }
}

/// A translated request plus the tool lookup its reply needs.
pub(crate) struct Translated {
    /// Body to POST at the backend.
    pub(crate) request: ChatRequest,
    /// Tool declarations keyed by flattened name.
    pub(crate) registry: ToolRegistry,
}

/// Builds the chat-completions request for one Responses turn.
///
/// # Errors
///
/// Returns [`ChatTranslateError::EmptyInput`] when the transcript holds no message the
/// backend could act on.
pub(crate) fn translate(request: ResponsesRequest, model: &str) -> Result<Translated, ChatTranslateError> {
    let mut messages = Vec::new();
    let mut registry = ToolRegistry::default();
    let mut chat_tools = Vec::new();

    if let Some(instructions) = request.instructions
        && !instructions.trim().is_empty()
    {
        messages.push(ChatMessage {
            role: "system",
            content: Some(Value::String(instructions)),
            tool_calls: Vec::new(),
            tool_call_id: None,
        });
    }

    for tool in request.tools {
        declare_tool(tool, None, &mut chat_tools, &mut registry);
    }

    for item in request.input {
        match item {
            InputItem::AdditionalTools { tools } => {
                for tool in tools {
                    declare_tool(tool, None, &mut chat_tools, &mut registry);
                }
            }
            InputItem::Message { role, content } => {
                if let Some(message) = message_from_parts(role, content) {
                    messages.push(message);
                }
            }
            InputItem::FunctionCall {
                name,
                namespace,
                arguments,
                call_id,
            } => {
                messages.push(assistant_tool_call(
                    flatten_name(namespace.as_deref(), &name),
                    arguments,
                    call_id,
                ));
            }
            InputItem::CustomToolCall {
                call_id,
                name,
                namespace,
                input,
            } => {
                let arguments = json!({ "input": input }).to_string();
                messages.push(assistant_tool_call(
                    flatten_name(namespace.as_deref(), &name),
                    arguments,
                    call_id,
                ));
            }
            InputItem::FunctionCallOutput { call_id, output }
            | InputItem::CustomToolCallOutput { call_id, output } => {
                messages.push(ChatMessage {
                    role: "tool",
                    content: Some(Value::String(output.into_text())),
                    tool_calls: Vec::new(),
                    tool_call_id: Some(call_id),
                });
            }
            InputItem::Unsupported => {}
        }
    }

    if messages.iter().all(|message| message.role == "system") {
        return Err(ChatTranslateError::EmptyInput);
    }

    let tool_choice = (!chat_tools.is_empty()).then_some("auto");
    Ok(Translated {
        request: ChatRequest {
            model: model.to_owned(),
            messages,
            tools: chat_tools,
            tool_choice,
            stream: true,
            stream_options: StreamOptions {
                include_usage: true,
            },
            chat_template_kwargs: chat_template_kwargs(request.reasoning.as_ref()),
        },
        registry,
    })
}

/// Maps Responses reasoning effort onto the levels Qwen's template accepts.
///
/// Qwen3.8 understands `none`, `low`, `medium`, and `xhigh`. Nanocodex defaults
/// to `high`, which has no Qwen equivalent and is folded down to `medium`
/// rather than up, because `xhigh` burns very large reasoning budgets inside an
/// agent loop.
fn chat_template_kwargs(reasoning: Option<&ReasoningControls>) -> Option<Value> {
    let effort = reasoning?.effort.as_deref()?;
    let mapped = match effort {
        "none" => "none",
        "low" => "low",
        "medium" | "high" => "medium",
        "xhigh" | "max" => "xhigh",
        _ => return None,
    };
    Some(json!({ "reasoning_effort": mapped }))
}

fn assistant_tool_call(name: String, arguments: String, call_id: String) -> ChatMessage {
    ChatMessage {
        role: "assistant",
        content: None,
        tool_calls: vec![ChatToolCall {
            id: call_id,
            kind: "function",
            function: ChatFunctionCall { name, arguments },
        }],
        tool_call_id: None,
    }
}

fn message_from_parts(role: Role, parts: Vec<ContentPart>) -> Option<ChatMessage> {
    let mut text = String::new();
    let mut multimodal = Vec::new();
    for part in parts {
        match part {
            ContentPart::InputText { text: value } | ContentPart::OutputText { text: value } => {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&value);
            }
            ContentPart::InputImage { image_url } => {
                multimodal.push(json!({
                    "type": "image_url",
                    "image_url": { "url": image_url },
                }));
            }
            ContentPart::Unsupported => {}
        }
    }

    if text.is_empty() && multimodal.is_empty() {
        return None;
    }

    let content = if multimodal.is_empty() {
        Value::String(text)
    } else {
        if !text.is_empty() {
            multimodal.insert(0, json!({ "type": "text", "text": text }));
        }
        Value::Array(multimodal)
    };

    Some(ChatMessage {
        role: role.as_chat_role(),
        content: Some(content),
        tool_calls: Vec::new(),
        tool_call_id: None,
    })
}

fn declare_tool(
    tool: ToolDefinition,
    namespace: Option<&str>,
    chat_tools: &mut Vec<ChatTool>,
    registry: &mut ToolRegistry,
) {
    match tool {
        ToolDefinition::Function {
            name,
            description,
            parameters,
        } => {
            let flat_name = flatten_name(namespace, &name);
            registry.insert(
                flat_name.clone(),
                DeclaredTool {
                    name,
                    namespace: namespace.map(str::to_owned),
                    is_custom: false,
                },
            );
            chat_tools.push(ChatTool {
                kind: "function",
                function: ChatToolFunction {
                    name: flat_name,
                    description,
                    parameters: parameters.unwrap_or_else(empty_object_schema),
                },
            });
        }
        ToolDefinition::Custom { name, description } => {
            let flat_name = flatten_name(namespace, &name);
            registry.insert(
                flat_name.clone(),
                DeclaredTool {
                    name,
                    namespace: namespace.map(str::to_owned),
                    is_custom: true,
                },
            );
            chat_tools.push(ChatTool {
                kind: "function",
                function: ChatToolFunction {
                    name: flat_name,
                    description,
                    parameters: free_form_schema(),
                },
            });
        }
        ToolDefinition::Namespace {
            name,
            description,
            tools,
        } => {
            // Chat tools are flat, so the namespace guidance would otherwise be
            // lost. Prepend it to each member's own description.
            for nested in tools {
                declare_tool(
                    with_namespace_guidance(nested, &description),
                    Some(&name),
                    chat_tools,
                    registry,
                );
            }
        }
        ToolDefinition::Unsupported => {}
    }
}

/// Prefixes a namespaced tool's description with the namespace guidance.
fn with_namespace_guidance(tool: ToolDefinition, guidance: &str) -> ToolDefinition {
    if guidance.trim().is_empty() {
        return tool;
    }
    match tool {
        ToolDefinition::Function {
            name,
            description,
            parameters,
        } => ToolDefinition::Function {
            name,
            description: join_guidance(guidance, &description),
            parameters,
        },
        ToolDefinition::Custom { name, description } => ToolDefinition::Custom {
            name,
            description: join_guidance(guidance, &description),
        },
        other => other,
    }
}

fn join_guidance(guidance: &str, description: &str) -> String {
    if description.trim().is_empty() {
        return guidance.to_owned();
    }
    format!("{guidance}\n\n{description}")
}

/// Joins a namespace and tool name into the single name chat tools allow.
fn flatten_name(namespace: Option<&str>, name: &str) -> String {
    match namespace {
        Some(namespace) => format!("{namespace}{NAMESPACE_SEPARATOR}{name}"),
        None => name.to_owned(),
    }
}

fn empty_object_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

fn free_form_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "input": {
                "type": "string",
                "description": "Complete tool input, passed through verbatim.",
            }
        },
        "required": ["input"],
    })
}
