//! A REPL over the real Nanocodex agent, pointed at the local Qwen backend.
//!
//! The point of this binary is fidelity. It does not reimplement the agent, or
//! approximate its tool surface: it builds an actual `Nanocodex` from the
//! vendored fork and drives it. Whatever the model can do when called from
//! code, it does here, because this *is* calling it from code.
//!
//! `--plain` drops to raw chat-completions against llama.cpp with no agent at
//! all. That mode is not 1:1 with anything and is not meant to be — it is there
//! so you can see the difference between the bare model and the harnessed one.

mod plain;
mod render;

use std::path::PathBuf;

use clap::Parser;
use nanocodex::{
    Nanocodex, OpenAi, Thinking, Tools,
    oai::transport::ResponsesTransport,
};

use crate::render::Style;

#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("could not build the agent: {0}")]
    Agent(#[from] nanocodex::NanocodexError),
    #[error("could not configure the provider: {0}")]
    Provider(#[from] nanocodex::oai::OpenAiError),
    #[error(transparent)]
    Plain(#[from] plain::PlainError),
    #[error("could not configure the browser: {0}")]
    Browser(#[from] nanocodex_browser::BrowserBuildError),
    #[error("could not configure tools: {0}")]
    Tools(#[from] nanocodex::tools::ToolsBuildError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Chat with the local Qwen backend through the real agent.
#[derive(Debug, Parser)]
#[command(name = "qwen-chat", version, about = "A REPL over the real Nanocodex agent")]
pub struct Args {
    /// Backend base URL, including the `/v1` suffix.
    ///
    /// Points straight at llama.cpp: the chat-completions translation happens
    /// inside nanocodex's transport, so there is no bridging service to aim at.
    /// Set QWEN_CHAT_API_BASE to reach a backend on another machine.
    #[arg(long, env = "QWEN_CHAT_API_BASE", default_value = "http://127.0.0.1:8001/v1")]
    api_base: String,

    /// On-wire model identifier; must match llama.cpp's --alias.
    #[arg(long, env = "QWEN_CHAT_MODEL", default_value = "qwen3.8-27b")]
    model: String,

    /// Ignored by a local backend, but API-key mode is required for --model-id.
    #[arg(long, env = "QWEN_CHAT_API_KEY", default_value = "local-anything")]
    api_key: String,

    /// Reasoning effort: none, low, medium, high, or xhigh.
    ///
    /// `high` is a downgrade, not an upgrade: the shim folds it to `medium`.
    #[arg(long, env = "OPENAI_REASONING_EFFORT", default_value = "xhigh")]
    reasoning: String,

    /// Workspace the coding tools are allowed to touch.
    #[arg(long)]
    cwd: Option<PathBuf>,

    /// Replace the agent's standard instructions.
    #[arg(long)]
    instructions: Option<String>,

    /// Answer one prompt and exit instead of opening a REPL.
    #[arg(short, long)]
    prompt: Option<String>,

    /// Hide the thinking stream. It still costs decode time either way.
    #[arg(long)]
    hide_thinking: bool,

    /// Do not show tool calls and results as they happen.
    #[arg(long)]
    hide_tools: bool,

    /// Speak chat completions to the backend instead of the Responses API.
    ///
    /// On by default: this stack points at llama.cpp, which has no
    /// `/responses`. The translation happens inside nanocodex's transport.
    #[arg(long, env = "NANOCODEX_CHAT_COMPLETIONS", default_value_t = true, action = clap::ArgAction::Set)]
    chat_completions: bool,

    /// Expose the hosted web-search tool.
    ///
    /// Same default as nanocodex, and the same env var, so `config/nanocodex.env`
    /// governs both. Note it posts to `{api_base}/alpha/search`, which the shim
    /// does not implement — against this stack it 404s, and the model wastes
    /// calls discovering that.
    #[arg(long, env = "NANOCODEX_WEB_SEARCH", default_value_t = true, action = clap::ArgAction::Set)]
    web_search: bool,

    /// Expose the hosted image-generation tool. Also OpenAI-only.
    #[arg(long, env = "NANOCODEX_IMAGE_GENERATION", default_value_t = true, action = clap::ArgAction::Set)]
    image_generation: bool,

    /// Chromium-family browser exposed to Code Mode as `tools.browser`.
    ///
    /// `none` disables it. Any other value is treated as a path to the
    /// executable, matching NANOCODEX_BROWSER_EXECUTABLE.
    #[arg(long, env = "NANOCODEX_BROWSER_EXECUTABLE")]
    browser_executable: Option<String>,

    /// Bypass the agent entirely: raw chat-completions, no tools.
    ///
    /// Talks straight to llama.cpp on :8001 rather than the shim on :8787.
    #[arg(long)]
    plain: bool,

    /// Cap on generated tokens per reply. Plain mode only.
    #[arg(long, default_value_t = 2048)]
    max_tokens: u32,

    /// System prompt. Plain mode only; agent mode uses --instructions.
    #[arg(long)]
    system: Option<String>,
}

fn thinking_from(name: &str) -> Thinking {
    match name.to_ascii_lowercase().as_str() {
        "none" => Thinking::None,
        "low" => Thinking::Low,
        "high" => Thinking::High,
        "xhigh" | "max" => Thinking::Xhigh,
        _ => Thinking::Medium,
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // Same first move as bin/nanocodex/src/main.rs: the workspace pins
    // reqwest to rustls-no-provider, so the binary must install one.
    nanocodex::oai::transport::install_default_rustls_crypto_provider();

    let args = Args::parse();
    let style = Style::new();
    let result = if args.plain {
        plain::run(&args, &style).await.map_err(ChatError::from)
    } else {
        run_agent(&args, &style).await
    };
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("\x1b[1;31merror:\x1b[0m {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run_agent(args: &Args, style: &Style) -> Result<(), ChatError> {
    // The same provider construction bin/nanocodex/src/config.rs performs:
    // API-key auth (a discovered ChatGPT credential would reject the model-ID
    // override), HTTPS Responses, and no WebSocket probe.
    let openai = OpenAi::builder(args.api_key.clone())
        .transport(ResponsesTransport::Https)
        .websocket_warmup(false)
        .thinking(thinking_from(&args.reasoning))
        .model_id_override(args.model.as_str())
        .chat_completions(args.chat_completions)
        .api_base_url(args.api_base.as_str())
        .build()?;

    let workspace = match &args.cwd {
        Some(path) => path.clone(),
        None => std::env::current_dir()?,
    };
    // The CLI composes tools this way in bin/nanocodex/src/config.rs. Without
    // it qwen-chat took the builder default, which leaves web search on.
    let mut tools = Tools::builder()
        .web_search(args.web_search)
        .image_generation(args.image_generation);
    // bin/nanocodex attaches the browser provider separately from the facade.
    // Without this the exec description still advertises `tools.browser` and
    // the call fails with "unsupported nested tool call: browser".
    if let Some(executable) = args.browser_executable.as_deref()
        && executable != "none"
    {
        let browser = nanocodex_browser::Browser::builder()
            .file_root(&workspace)
            .executable(executable)
            .build()?;
        tools = tools.provider(nanocodex_browser::BrowserTool::from_browser(browser));
    }
    let tools = tools.build()?;
    let mut builder = Nanocodex::builder(openai)
        .workspace(workspace.clone())
        .tools(tools);
    if let Some(instructions) = &args.instructions {
        builder = builder.instructions(instructions.as_str());
    }
    let (agent, mut events) = builder.build()?;

    if let Some(prompt) = &args.prompt {
        render::turn(&agent, &mut events, prompt, args, style).await?;
        return Ok(());
    }

    render::banner(args, &workspace, style);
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
            "/help" => {
                style.hint("/exit quit · ctrl-D quit · anything else goes to the agent");
                style.hint("the agent can read and write files and run commands in the workspace");
                continue;
            }
            _ => {}
        }
        if let Err(error) = render::turn(&agent, &mut events, line, args, style).await {
            eprintln!("\x1b[1;31merror:\x1b[0m {error}");
        }
    }
}
