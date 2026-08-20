//! End-to-end checks that a Responses turn survives the trip through a
//! chat-completions backend and comes back as the items Nanocodex expects.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{Router, body::Body, extract::State, response::Response, routing::post};
use qwen_responses_shim::{AppState, app};
use serde_json::{Value, json};
use tokio::net::TcpListener;

/// Body the stub backend replies with, plus the request it last received.
#[derive(Clone)]
struct Stub {
    reply: Arc<String>,
    seen: Arc<Mutex<Option<Value>>>,
}

async fn chat_completions(
    State(stub): State<Stub>,
    axum::Json(body): axum::Json<Value>,
) -> Response {
    if let Ok(mut seen) = stub.seen.lock() {
        *seen = Some(body);
    }
    Response::builder()
        .header("content-type", "text/event-stream")
        .body(Body::from(stub.reply.to_string()))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn serve(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("the test port should bind");
    let address = listener.local_addr().expect("the port should be readable");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    address
}

/// Boots a stub backend and a shim in front of it, then runs one turn.
async fn run_turn(backend_reply: &str, request: Value) -> (Value, Vec<Value>) {
    let stub = Stub {
        reply: Arc::new(backend_reply.to_owned()),
        seen: Arc::new(Mutex::new(None)),
    };
    let backend = serve(
        Router::new()
            .route("/v1/chat/completions", post(chat_completions))
            .with_state(stub.clone()),
    )
    .await;

    let state = AppState::new(
        &format!("http://{backend}/v1"),
        None,
        None,
        Duration::from_secs(5),
    )
    .expect("the client should build");
    let shim = serve(app(state)).await;

    let body = reqwest::Client::new()
        .post(format!("http://{shim}/v1/responses"))
        .json(&request)
        .send()
        .await
        .expect("the shim should answer")
        .text()
        .await
        .expect("the body should read");

    let mut events = Vec::new();
    for line in body.lines() {
        let Some(payload) = line.strip_prefix("data: ") else {
            continue;
        };
        if payload == "[DONE]" {
            continue;
        }
        events.push(serde_json::from_str::<Value>(payload).expect("each event should be JSON"));
    }

    let seen = stub
        .seen
        .lock()
        .ok()
        .and_then(|seen| seen.clone())
        .expect("the backend should have been called");
    (seen, events)
}

fn event_of<'a>(events: &'a [Value], kind: &str) -> Option<&'a Value> {
    events.iter().find(|event| event["type"] == kind)
}

fn done_items(events: &[Value]) -> Vec<&Value> {
    let mut items = Vec::new();
    for event in events {
        if event["type"] == "response.output_item.done" {
            items.push(&event["item"]);
        }
    }
    items
}

#[tokio::test]
async fn a_namespaced_tool_call_survives_the_round_trip() {
    let backend_reply = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_7\",",
        "\"function\":{\"name\":\"fs__read_file\",\"arguments\":\"{\\\"path\\\"\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
        "\"function\":{\"arguments\":\":\\\"src/main.rs\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],",
        "\"usage\":{\"prompt_tokens\":120,\"completion_tokens\":18,\"total_tokens\":138}}\n\n",
        "data: [DONE]\n\n",
    );

    let request = json!({
        "model": "qwen3.8-27b",
        "stream": true,
        "reasoning": { "effort": "high" },
        "input": [
            {
                "type": "additional_tools",
                "role": "developer",
                "tools": [{
                    "type": "namespace",
                    "name": "fs",
                    "description": "Filesystem access.",
                    "tools": [{
                        "type": "function",
                        "name": "read_file",
                        "description": "Read one file.",
                        "strict": true,
                        "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}
                    }]
                }]
            },
            {"type": "message", "role": "developer",
             "content": [{"type": "input_text", "text": "You are a coding agent."}]},
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "Show me main.rs"}]}
        ]
    });

    let (sent, events) = run_turn(backend_reply, request).await;

    // The namespace is flattened for the backend and the guidance is preserved.
    let tool = &sent["tools"][0]["function"];
    assert_eq!(tool["name"], "fs__read_file");
    assert!(
        tool["description"]
            .as_str()
            .is_some_and(|text| text.contains("Filesystem access.") && text.contains("Read one file.")),
        "namespace guidance should reach the model: {tool:?}"
    );
    // A developer message becomes a chat system message.
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][1]["role"], "user");
    // Nanocodex's `high` has no Qwen equivalent and folds down, not up.
    assert_eq!(sent["chat_template_kwargs"]["reasoning_effort"], "medium");

    // The split argument fragments are rejoined and the namespace restored.
    let items = done_items(&events);
    assert_eq!(items.len(), 1, "expected exactly one tool call: {items:?}");
    let call = items[0];
    assert_eq!(call["type"], "function_call");
    assert_eq!(call["name"], "read_file");
    assert_eq!(call["namespace"], "fs");
    assert_eq!(call["call_id"], "call_7");
    assert_eq!(call["arguments"], "{\"path\":\"src/main.rs\"}");

    // A pending tool call must not end the agent's turn.
    let completed = event_of(&events, "response.completed").expect("a completion event");
    assert_eq!(completed["response"]["end_turn"], false);
    assert_eq!(completed["response"]["usage"]["input_tokens"], 120);
    assert_eq!(completed["response"]["usage"]["output_tokens"], 18);
}

#[tokio::test]
async fn tool_results_replay_as_chat_tool_messages_and_text_ends_the_turn() {
    let backend_reply = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"checking\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"It prints \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hello.\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );

    let request = json!({
        "model": "qwen3.8-27b",
        "input": [
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "What does main.rs do?"}]},
            {"type": "function_call", "name": "read_file", "namespace": "fs",
             "arguments": "{\"path\":\"src/main.rs\"}", "call_id": "call_7"},
            {"type": "function_call_output", "call_id": "call_7",
             "output": [{"type": "input_text", "text": "fn main() { println!(\"hello\"); }"}]}
        ]
    });

    let (sent, events) = run_turn(backend_reply, request).await;

    // The prior call replays as an assistant tool call plus a tool result.
    let messages = sent["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["role"], "assistant");
    assert_eq!(messages[1]["tool_calls"][0]["id"], "call_7");
    assert_eq!(messages[1]["tool_calls"][0]["function"]["name"], "fs__read_file");
    assert_eq!(messages[2]["role"], "tool");
    assert_eq!(messages[2]["tool_call_id"], "call_7");
    assert_eq!(messages[2]["content"], "fn main() { println!(\"hello\"); }");
    // No tools were declared this turn, so none are advertised.
    assert!(sent.get("tools").is_none());

    // Thinking text and answer text stream on separate channels.
    assert_eq!(
        event_of(&events, "response.reasoning_text.delta")
            .map(|event| event["delta"].clone()),
        Some(json!("checking"))
    );
    let mut streamed = String::new();
    for event in &events {
        if event["type"] == "response.output_text.delta"
            && let Some(delta) = event["delta"].as_str()
        {
            streamed.push_str(delta);
        }
    }
    assert_eq!(streamed, "It prints hello.");

    let items = done_items(&events);
    assert_eq!(items[0]["type"], "message");
    assert_eq!(items[0]["content"][0]["text"], "It prints hello.");
    let completed = event_of(&events, "response.completed").expect("a completion event");
    assert_eq!(completed["response"]["end_turn"], true);
}

#[tokio::test]
async fn a_free_form_tool_keeps_its_raw_input() {
    let backend_reply = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",",
        "\"function\":{\"name\":\"run_js\",\"arguments\":",
        "\"{\\\"input\\\":\\\"await fs.read('a.txt')\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );

    let request = json!({
        "model": "qwen3.8-27b",
        "input": [
            {"type": "additional_tools", "role": "developer", "tools": [
                {"type": "custom", "name": "run_js", "description": "Run JavaScript.",
                 "format": {"type": "text"}}
            ]},
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "read a.txt"}]}
        ]
    });

    let (sent, events) = run_turn(backend_reply, request).await;

    // A free-form tool is declared to the model as a one-string function.
    assert_eq!(sent["tools"][0]["function"]["name"], "run_js");
    assert_eq!(
        sent["tools"][0]["function"]["parameters"]["required"][0],
        "input"
    );

    // ...and the envelope is stripped back off on the way home.
    let items = done_items(&events);
    assert_eq!(items[0]["type"], "custom_tool_call");
    assert_eq!(items[0]["name"], "run_js");
    assert_eq!(items[0]["input"], "await fs.read('a.txt')");
}
