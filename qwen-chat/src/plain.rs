//! Raw chat-completions against llama.cpp, with no agent and no tools.
//!
//! This is deliberately *not* 1:1 with anything. It exists so you can see the
//! bare model — its decode rate, its thinking, and what it says when nothing
//! has handed it a tool — next to what the agent makes of the same model.

use std::{
    io::Write as _,
    time::{Duration, Instant},
};

use futures_util::StreamExt as _;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Args, render::Style};

/// Grounds the model in what it actually is. Without a system prompt it is
/// asked who it is with no footing at all, and Qwen answers "Claude" — there is
/// a lot of synthetic assistant data in its training set.
const DEFAULT_SYSTEM: &str = "You are Qwen3.8-27B, an open-weights model running \
locally on this machine through llama.cpp. You are not Claude, ChatGPT, or any \
hosted assistant, and you have no network access. You can call tools, but only \
when the request supplies them; this chat client does not, so say so plainly \
rather than guessing at what the harness might be doing.";

#[derive(Debug, thiserror::Error)]
pub enum PlainError {
    #[error("cannot reach the backend at {url}: {source}")]
    Unreachable {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("backend returned {status}: {body}")]
    Backend { status: u16, body: String },
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    timings: Option<Timings>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Delta,
}

#[derive(Debug, Default, Deserialize)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning_content: Option<String>,
}

/// Only the generated count is needed; prompt accounting comes from `Timings`.
#[derive(Debug, Deserialize)]
struct Usage {
    #[serde(default)]
    completion_tokens: u64,
}

/// llama.cpp's own accounting, which is what its logs report.
#[derive(Debug, Deserialize)]
struct Timings {
    #[serde(default)]
    prompt_n: u64,
    #[serde(default)]
    prompt_per_second: f64,
    #[serde(default)]
    predicted_n: u64,
    #[serde(default)]
    predicted_per_second: f64,
    #[serde(default)]
    draft_n: u64,
    #[serde(default)]
    draft_n_accepted: u64,
}

/// llama.cpp serves chat-completions directly; the shim is an agent-only hop.
fn backend_url(args: &Args) -> String {
    if args.api_base.contains(":8787") {
        String::from("http://127.0.0.1:8001/v1")
    } else {
        args.api_base.clone()
    }
}

pub async fn run(args: &Args, style: &Style) -> Result<(), PlainError> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let base = backend_url(args);

    let mut history: Vec<Value> = Vec::new();
    let system = args.system.as_deref().unwrap_or(DEFAULT_SYSTEM);
    if !system.trim().is_empty() {
        history.push(json!({ "role": "system", "content": system }));
    }

    if let Some(prompt) = &args.prompt {
        history.push(json!({ "role": "user", "content": prompt }));
        stream_turn(&client, &base, args, style, &history).await?;
        return Ok(());
    }

    println!("{}", style.bold("qwen-chat --plain"));
    println!(
        "{}",
        style.dim(&format!("  bare model, no agent, no tools · {} via {base}", args.model))
    );

    let stdin = std::io::stdin();
    loop {
        style.prompt();
        let mut line = String::new();
        if stdin.read_line(&mut line)? == 0 {
            println!();
            return Ok(());
        }
        let line = line.trim();
        match line {
            "" => continue,
            "/exit" | "/quit" => return Ok(()),
            "/reset" => {
                history.retain(|message| message["role"] == "system");
                style.hint("(history cleared)");
                continue;
            }
            "/help" => {
                style.hint("/reset clear history · /exit quit · ctrl-D quit");
                continue;
            }
            _ => {}
        }
        history.push(json!({ "role": "user", "content": line }));
        match stream_turn(&client, &base, args, style, &history).await {
            Ok(reply) => history.push(json!({ "role": "assistant", "content": reply })),
            Err(error) => {
                eprintln!("\x1b[1;31merror:\x1b[0m {error}");
                history.pop();
            }
        }
    }
}

async fn stream_turn(
    client: &reqwest::Client,
    base: &str,
    args: &Args,
    style: &Style,
    history: &[Value],
) -> Result<String, PlainError> {
    let endpoint = format!("{}/chat/completions", base.trim_end_matches('/'));
    let body = json!({
        "model": args.model,
        "messages": history,
        "stream": true,
        "stream_options": { "include_usage": true },
        "max_tokens": args.max_tokens,
        "chat_template_kwargs": { "reasoning_effort": args.reasoning },
        // Authoritative decode timings in the final chunk. A client-side
        // stopwatch overshoots: one SSE frame can carry several tokens.
        "timings_per_token": true,
    });

    let started = Instant::now();
    let response = client
        .post(&endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|source| PlainError::Unreachable { url: endpoint.clone(), source })?;
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(PlainError::Backend {
            status: status.as_u16(),
            body: body.chars().take(500).collect(),
        });
    }

    let mut stream = response.bytes_stream();
    let mut buffer = Vec::new();
    let mut answer = String::new();
    let mut thinking_open = false;
    let mut answer_open = false;
    let mut first_token: Option<Instant> = None;
    let mut usage: Option<Usage> = None;
    let mut timings: Option<Timings> = None;
    let mut out = std::io::stdout();

    while let Some(chunk) = stream.next().await {
        buffer.extend_from_slice(&chunk?);
        while let Some(position) = buffer.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = buffer.drain(..=position).collect();
            let Ok(line) = std::str::from_utf8(&line) else { continue };
            let Some(payload) = line.trim_end().strip_prefix("data:") else { continue };
            let payload = payload.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            let Ok(parsed) = serde_json::from_str::<Chunk>(payload) else { continue };
            if let Some(seen) = parsed.usage {
                usage = Some(seen);
            }
            if let Some(seen) = parsed.timings {
                timings = Some(seen);
            }
            for choice in parsed.choices {
                // Stamp on arrival, not on display: thinking still costs decode
                // time when --hide-thinking suppresses it.
                let thought = choice.delta.reasoning_content.filter(|t| !t.is_empty());
                let content = choice.delta.content.filter(|c| !c.is_empty());
                if thought.is_some() || content.is_some() {
                    first_token.get_or_insert_with(Instant::now);
                }
                if let Some(thought) = thought
                    && !args.hide_thinking
                {
                    if !thinking_open {
                        thinking_open = true;
                        print!("\n{}\n", style.dim("thinking…"));
                    }
                    print!("{}", style.dim(&thought));
                    let _ = out.flush();
                }
                if let Some(content) = content {
                    if !answer_open {
                        answer_open = true;
                        print!("{}", if thinking_open { "\n\n" } else { "\n" });
                    }
                    answer.push_str(&content);
                    print!("{content}");
                    let _ = out.flush();
                }
            }
        }
    }
    println!();

    let elapsed = started.elapsed();
    let ttft = first_token
        .map(|first| first.duration_since(started).as_secs_f64())
        .unwrap_or_default();
    let (generated, rate, extra) = match &timings {
        Some(timings) => {
            let mut extra = format!(
                " · prefill {:.0} tok/s over {} tok",
                timings.prompt_per_second, timings.prompt_n
            );
            if timings.draft_n > 0 {
                let accepted = timings.draft_n_accepted as f64 / timings.draft_n as f64;
                extra.push_str(&format!(" · draft accepted {:.0}%", accepted * 100.0));
            }
            (timings.predicted_n, timings.predicted_per_second, extra)
        }
        None => {
            let secs = first_token
                .map(|first| first.elapsed().as_secs_f64())
                .unwrap_or_else(|| elapsed.as_secs_f64());
            let generated = usage.as_ref().map_or(0, |usage| usage.completion_tokens);
            let rate = if secs > 0.0 { generated as f64 / secs } else { 0.0 };
            (generated, rate, String::new())
        }
    };
    println!(
        "{}",
        style.dim(&format!(
            "  {generated} tok · {rate:.1} tok/s · first token {ttft:.2}s · {:.1}s total{extra}",
            elapsed.as_secs_f64()
        ))
    );
    Ok(answer)
}
