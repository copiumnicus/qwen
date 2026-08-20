//! Terminal rendering for one agent turn.
//!
//! Payloads are parsed as generic JSON rather than the typed event structs.
//! The typed structs live in `nanocodex-oai-api` and would couple this binary
//! to their exact shape across upstream rebases; the field names are the stable
//! part of the protocol, so read those and tolerate the rest.

use std::{
    io::{IsTerminal, Write},
    path::Path,
    time::{Duration, Instant},
};

use nanocodex::{
    Nanocodex,
    agent::{AgentEvents, events::AgentEventKind},
};
use serde_json::Value;

use crate::{Args, ChatError};

/// ANSI styling, suppressed when stdout is not a terminal.
pub struct Style {
    on: bool,
}

impl Style {
    pub fn new() -> Self {
        Self { on: std::io::stdout().is_terminal() }
    }
    fn paint(&self, code: &str, text: &str) -> String {
        if self.on { format!("\x1b[{code}m{text}\x1b[0m") } else { text.to_owned() }
    }
    pub fn dim(&self, text: &str) -> String { self.paint("2", text) }
    pub fn bold(&self, text: &str) -> String { self.paint("1", text) }
    pub fn cyan(&self, text: &str) -> String { self.paint("36", text) }
    pub fn amber(&self, text: &str) -> String { self.paint("33", text) }

    pub fn prompt(&self) {
        print!("\n{} ", self.bold(&self.cyan("you ›")));
        let _ = std::io::stdout().flush();
    }
    pub fn hint(&self, text: &str) {
        println!("{}", self.dim(&format!("  {text}")));
    }
}

pub fn banner(args: &Args, workspace: &Path, style: &Style) {
    println!("{}", style.bold("qwen-chat"));
    println!(
        "{}",
        style.dim(&format!(
            "  the real nanocodex agent · {} via {} · reasoning {}",
            args.model, args.api_base, args.reasoning
        ))
    );
    println!("{}", style.dim(&format!("  workspace {}", workspace.display())));
    println!(
        "{}",
        style.dim("  it can read and write files and run commands here · /help · /exit")
    );
}

/// Reads a string field out of a raw event payload.
fn field<'a>(payload: &'a Value, name: &str) -> Option<&'a str> {
    payload.get(name).and_then(Value::as_str)
}

/// One-line summary of a tool call's arguments, so the transcript stays legible
/// when the model passes a whole program to Code Mode.
fn summarize(arguments: &Value) -> String {
    let text = match arguments {
        Value::String(raw) => raw.clone(),
        other => other
            .get("input")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| other.to_string()),
    };
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > 88 {
        let head: String = flat.chars().take(88).collect();
        format!("{head}…")
    } else {
        flat
    }
}

/// Renders the accounting carried by `run.completed`.
fn summarize_run(payload: &Value) -> String {
    let number = |key: &str| payload.get(key).and_then(Value::as_u64).unwrap_or(0);
    let usage = |key: &str| {
        payload
            .get("usage")
            .and_then(|usage| usage.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    format!(
        "  {} model call(s) · {} tool call(s) · {} in / {} out",
        number("model_calls"),
        number("tool_calls"),
        usage("input_tokens"),
        usage("output_tokens"),
    )
}

/// Drives one turn to completion, rendering events as they arrive.
pub async fn turn(
    agent: &Nanocodex,
    events: &mut AgentEvents,
    prompt: &str,
    args: &Args,
    style: &Style,
) -> Result<(), ChatError> {
    let started = Instant::now();
    let handle = agent.prompt(prompt).await?;
    let mut result = Box::pin(handle.result());

    let mut thinking_open = false;
    let mut answer_open = false;
    let mut stats: Option<String> = None;
    let mut out = std::io::stdout();

    let outcome = loop {
        tokio::select! {
            biased;
            event = events.recv() => {
                let Some(event) = event else { continue };
                let payload: Value = serde_json::from_str(event.payload.get()).unwrap_or(Value::Null);
                match event.kind {
                    AgentEventKind::ReasoningSummaryDelta if !args.hide_thinking => {
                        if let Some(text) = field(&payload, "text") {
                            if !thinking_open {
                                thinking_open = true;
                                print!("\n{}\n", style.dim("thinking…"));
                            }
                            print!("{}", style.dim(text));
                            let _ = out.flush();
                        }
                    }
                    AgentEventKind::AssistantDelta => {
                        if let Some(text) = field(&payload, "text") {
                            if !answer_open {
                                answer_open = true;
                                print!("{}", if thinking_open { "\n\n" } else { "\n" });
                            }
                            print!("{text}");
                            let _ = out.flush();
                        }
                    }
                    AgentEventKind::ToolCall if !args.hide_tools => {
                        let tool = field(&payload, "tool").unwrap_or("tool");
                        let arguments = payload.get("arguments").cloned().unwrap_or(Value::Null);
                        if !answer_open && !thinking_open { println!(); }
                        println!(
                            "  {} {}",
                            style.amber(&format!("→ {tool}")),
                            style.dim(&summarize(&arguments))
                        );
                        answer_open = false;
                    }
                    AgentEventKind::ToolResult if !args.hide_tools => {
                        let status = field(&payload, "status").unwrap_or("done");
                        let nanos = payload.get("duration_ns").and_then(Value::as_u64).unwrap_or(0);
                        println!(
                            "  {}",
                            style.dim(&format!("← {status} in {:.2}s", nanos as f64 / 1e9))
                        );
                    }
                    AgentEventKind::RunCompleted => stats = Some(summarize_run(&payload)),
                    _ => {}
                }
            }
            finished = &mut result => break finished,
        }
    };

    let outcome = outcome?;
    let text = outcome.final_message();
    // The answer already streamed as deltas; only print it if it never did,
    // which happens when a turn ends without any assistant delta.
    if !answer_open && !text.trim().is_empty() {
        println!("\n{text}");
    }
    println!();

    // The event usually lands inside the loop above; if the turn future won the
    // race, give it a brief moment rather than reporting nothing.
    if stats.is_none() {
        for _ in 0..16 {
            match tokio::time::timeout(Duration::from_millis(60), events.recv()).await {
                Ok(Some(event)) if matches!(event.kind, AgentEventKind::RunCompleted) => {
                    let payload: Value =
                        serde_json::from_str(event.payload.get()).unwrap_or(Value::Null);
                    stats = Some(summarize_run(&payload));
                    break;
                }
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => break,
            }
        }
    }
    let stats = stats.unwrap_or_else(|| String::from("  turn complete"));
    println!("{}", style.dim(&format!("{stats} · {:.1}s", started.elapsed().as_secs_f64())));
    Ok(())
}
