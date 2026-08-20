# Every knob, and which ones bite

Written for the case this box is actually for: an agent doing case-by-case
analysis of MEV transactions — auditing, cross-checking, staying skeptical over
long sessions with large tool outputs. The traps are ordered by how quietly they
fail, not by how interesting they are.

Nothing here is set for you. This is the inventory.

## The four that fail silently

**1. `--reasoning-budget` outranks reasoning effort — and `-1` is a trap.**
At the old 4096, `medium` and `xhigh` both stopped at exactly **4095 thinking
tokens** on a hard puzzle: the effort knob did nothing above that line. But
unlimited is worse. Measured at `-1`: medium produced 20,094 reasoning tokens
and **no answer at all**; xhigh ran past 30,000 and **still never answered**.
This model does not close its own think block on hard problems — the budget is
what forces it to. Now set to **16384**, where xhigh fills the budget and then
emits an 8,615-token answer. Change it only with that same test in hand.

**2. The shim folds `high` down to `medium`, on purpose.**
`qwen-responses-shim/src/translate.rs`. Qwen3.8 understands
`none|low|medium|xhigh`; nanocodex's default is `high`, which has no Qwen
equivalent, so it maps down rather than up. **`--reasoning high` gives you
`medium`.** Only `xhigh` or `max` reaches Qwen's top level. Measured, greedy,
same prompt: none 0 thinking tokens · low 1645 · medium 1826 · xhigh 3246.

**3. Tool output truncation — raised to 32,000 tokens.**
`nanocodex-tools/src/shell/output.rs` and `code_mode/output.rs` shipped
`DEFAULT_MAX_OUTPUT_TOKENS = 10_000`, which silently dropped the tail of any
large trace or RPC dump. Now **32_000**, roughly a quarter of the window, so one
tool result can carry a real artifact without a single call filling the context.
`MAX_OUTPUT_BYTES = 1 MiB` is still the hard capture ceiling above it. The
tool's *own documentation* also claimed "Defaults to 10000 tokens" in three
places; those were updated too, or the model would have been told the wrong
budget for its own `max_output_tokens` argument.

**4. `CTX_SIZE` and `NANOCODEX_CONTEXT_WINDOW_TOKENS` must agree.**
Compaction fires at 90% of whatever nanocodex *believes* the window is
(`auto_compact_token_limit` = `context_window_tokens() * 9 / 10`). Set too high
and the server rejects an oversized request mid-task instead of compacting; too
low and you compact away context you still needed. Currently 131072 on both
sides, so compaction triggers at 117,964.

## Reasoning

| knob | where | default | notes |
|---|---|---|---|
| `--reasoning` | qwen-chat | **`xhigh`** | `none·low·medium·high·xhigh`; `high` folds to medium |
| `--thinking` / `OPENAI_REASONING_EFFORT` | nanocodex | **`xhigh`** | same fold applies |
| `--reasoning-budget` | llama-server | **`16384`** | forces the think block closed; `-1` means it never answers |
| `--reasoning-format` | llama-server | `deepseek` (ours) | routes `<think>` to `reasoning_content`; on `auto` it can leak into content and stall tool calls |
| `--reasoning-mode` / `OPENAI_REASONING_MODE` | nanocodex | `standard` | also accepts `pro` |
| `chat_template_kwargs.reasoning_effort` | per request | — | what the shim actually sends |

Reasoning off is not free: with `none` the model wrote a 3296-token answer and
took *longer* than `low`. It substitutes prose for thought.

## Context, compaction, memory

| knob | where | default | notes |
|---|---|---|---|
| `CTX_SIZE` → `--ctx-size` | serve-llamacpp.sh | `131072` | model trained to 262144; VRAM is the limit |
| `NANOCODEX_CONTEXT_WINDOW_TOKENS` | nanocodex (our fork) | `272000` upstream | must match `CTX_SIZE` |
| `--cache-type-k` / `-v` | llama-server | `q8_0` | `f16` costs ~2x KV; `q4_0` halves it |
| `--cache-ram` | llama-server | `16384` MiB | host-side cache for evicted blocks |
| `--no-context-shift` | llama-server | on | without it, old tokens silently slide out |
| `--kv-unified` | llama-server | on | single shared KV pool |
| `--store-responses` / `NANOCODEX_STORE_RESPONSES` | nanocodex | off | server-side checkpoints; meaningless locally |
| `--slot-save-path` | llama-server | unset | enables `POST /slots/{id}?action=save\|restore` — KV checkpoints to disk |

Decode slows as context grows: 147 tok/s at 9k, 102 at 73k, 85 at 103k. A long
audit session gets measurably slower, not just more expensive.

## Sampling — and a structural limit

**Sampling is fixed when the server starts. You cannot vary it per request
through the agent.** Nanocodex's Responses dialect carries no temperature, and
the shim does not synthesise one, so every agent turn uses the server's flags.
To change sampling you restart `llama-server`.

| knob | current | notes |
|---|---|---|
| `--temp` | `1.0` | Qwen's *thinking-mode* preset. High for audit work where you want the same answer twice |
| `--top-p` | `0.95` | |
| `--top-k` | `20` | |
| `--min-p` | `0.0` | |
| `--presence-penalty` | `0.0` | Qwen's instruct preset uses `1.5` with temp `0.7` |
| `--repeat-penalty` | `1.0` | |

For reproducible analysis the greedy corner is `--temp 0 --top-k 1`, plus a
fixed `--seed`. Every benchmark in `RESEARCH.md` was run that way precisely
because temp 1.0 made results unrepeatable. `--plain` mode in qwen-chat *can*
set these per request; the agent path cannot.

## Tools and execution

| knob | where | default | notes |
|---|---|---|---|
| `DEFAULT_MAX_OUTPUT_TOKENS` | shell + code_mode `output.rs` | `10_000` | constant; truncates tool output |
| `MAX_OUTPUT_BYTES` | `shell/output.rs` | `1 MiB` | hard capture ceiling |
| `MAX_LIVE_SESSIONS` | `shell/mod.rs` | `64` | concurrent shell sessions |
| `MAX_CONCURRENT_NESTED_CALLS` | `code_mode/mod.rs` | `128` | parallel `tools.*` calls inside one `exec` |
| `--cwd` | nanocodex / qwen-chat | current dir | the only directory the tools touch |
| `--mcp-tool-timeout` | nanocodex | `300`s | per MCP tool call |
| `--mcp-startup-timeout` | nanocodex | `30`s | per MCP server |
| `--instructions` | nanocodex / qwen-chat | standard prompt | **replaces** the system prompt wholesale |
| `--vm`, `--vm-cpus`, `--vm-memory-mib`, `--vm-no-network` | nanocodex | off | runs the agent's work in a VM instead of your shell |

`--vm-no-network` is worth knowing about for untrusted-input work: you are
feeding this agent adversarial on-chain data and letting it run code. Note also
that `--browser` is **not** off by default — see Network below.

## Agent behaviour

| knob | env | default | notes |
|---|---|---|---|
| `--subagents` | `NANOCODEX_SUBAGENTS` | `true` | each is another full loop and call budget |
| `--max-subagents` | `NANOCODEX_MAX_SUBAGENTS` | `32` | ceiling across one task tree |
| `--rollouts` | `NANOCODEX_ROLLOUTS` | `true` | resumable threads under `CODEX_HOME` — a free audit trail |
| `--model` | `OPENAI_MODEL` | `gpt-5.6-sol` | drives prompts/pricing/compaction, *not* the wire ID |
| `--model-id` | `NANOCODEX_MODEL_ID` | — | the actual wire ID (our fork's addition) |
| `--model-id-prefix` | `NANOCODEX_MODEL_ID_PREFIX` | — | for routing gateways |
| `--repeat` | — | `1` | resubmit the same prompt as follow-on turns |
| `--fast-mode` | `NANOCODEX_FAST_MODE` | `false` | priority processing; hosted-only |
| max attempts | library only | `5` | retry ladder per model call; no CLI flag |
| `CODEX_HOME` | env | `~/.codex` | where rollouts and credentials live |

## Three different things get called "web access"

Worth separating, because only one of them works here and it is not the one
named "web search".

**`--web-search` now works.** It posts to `{api_base}/alpha/search`
(`nanocodex-oai-api/src/openai/config.rs:88`), which used to 404 — worse than
disabled, since the model tried and burned calls finding out. The shim now
implements that endpoint (`qwen-responses-shim/src/search.rs`), backed by
DuckDuckGo lite with no API key. Override the provider with `SHIM_SEARCH_URL`.

Supported commands: `search_query` (returns ranked hits with `turn0search0`
style reference ids), `open` (fetch a ref or a URL as numbered plain text), and
`find` (grep inside a fetched page). Everything else in OpenAI's `web.run`
envelope — `finance`, `weather`, `sports`, `image_query`, `click` — answers
with a plain note saying it is unimplemented and to use the shell instead.

The tool reaches the model as `web__run`, not `web_search`: it is namespaced
`web.run` and the shim flattens namespaces. Call it as
`tools.web__run({"search_query":[{"q":"..."}]})`. The model will often reach for
`curl` through `exec_command` anyway, which also works.

**`--browser` is local and real**, a Brave/Chromium instance exposed to Code
Mode as `tools.browser`. It is *not* off by default — it auto-detects. No
Chromium-family browser is installed on this box, so it is inert today, and
`NANOCODEX_BROWSER=none` now pins that rather than leaving it to chance.

**The shell already has the network, and that is the one that works.** Nothing
sandboxes `exec_command`'s egress. Demonstrated: asked for a live URL, the agent
wrote `curl -s https://api.github.com/repos/ggml-org/llama.cpp` inside Code Mode
and reported the real `stargazers_count`. So a browser is **not** required for
web access, and neither is the hosted search tool.

If you want a first-class search tool rather than ad-hoc curl, the options are:
implement `/v1/alpha/search` in the shim against a real provider (Brave,
Tavily, SearXNG) and the existing `--web-search` tool lights up unchanged;
register a search MCP server; or add a tool to the vendored tree. The browser is
only worth it for JS-rendered pages or logged-in sessions.

## Network and privacy

| knob | env | default here | notes |
|---|---|---|---|
| `--mcp-defaults` | `NANOCODEX_MCP_DEFAULTS` | **`false`** (fork) | upstream `true` registers five third-party MCP servers |
| `--mcp-codex-config` | `NANOCODEX_MCP_CODEX_CONFIG` | `false` | loads Codex's MCP config |
| `--web-search` | `NANOCODEX_WEB_SEARCH` | **`true`** | served locally by the shim; see above |
| `--image-generation` | `NANOCODEX_IMAGE_GENERATION` | `false` in our env | OpenAI-hosted |
| `--browser` | `NANOCODEX_BROWSER` | **`chromium`** | *not* off by default: prefers Brave, falls back to any Chromium-family browser, disables only when none is installed. Where one exists, Code Mode gets `tools.browser` and the agent can reach the network. `=none` to disable |
| `--api-key` | `NANOCODEX_API_KEY` | — | **never `OPENAI_API_KEY`** — a discovered `~/.codex/auth.json` outranks it and rejects the model-ID override |
| `--otel-endpoint` | `OTEL_EXPORTER_OTLP_ENDPOINT` | unset | traces stay local unless you set this |

As of writing, no Chromium-family browser is installed on this box, so
`tools.browser` is inert. That is an accident of the machine, not a setting —
installing Brave or Chrome silently hands the agent a browser. Pin it with
`--browser=none` if you want that decided rather than discovered.

### Browser, as actually configured

`tools.browser` is live on both paths. Three things had to be true, and each
failed differently:

1. **No Chromium existed.** No system browser, no node/npx. A portable snapshot
   build now lives at `~/opt/chrome-linux` — no sudo needed.
2. **Cookie import aborted the whole run.** `--browser-cookies` defaults to
   `all`, which hard-errors with *"failed to locate an installed browser cookie
   profile"* when no desktop profile exists. That is not a degraded browser, it
   kills the agent before the first turn. `NANOCODEX_BROWSER_COOKIES=none`.
3. **Chromium would not launch.** Ubuntu 24.04 sets
   `kernel.apparmor_restrict_unprivileged_userns=1`, so the userns sandbox is
   blocked and the SUID sandbox needs a root-owned binary: *"No usable
   sandbox"*. `NANOCODEX_BROWSER_EXECUTABLE` points at `~/opt/chrome-nosandbox`,
   a wrapper adding `--no-sandbox`.

**The `--no-sandbox` tradeoff is real.** A renderer exploit from a hostile page
is no longer contained, and you intend to point this at adversarial on-chain
content. It is not a *new* class of risk here — the agent already has
unsandboxed shell — but it is a lower bar. To restore the sandbox:
`sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0`, then point
`NANOCODEX_BROWSER_EXECUTABLE` at `~/opt/chrome-linux/chrome` directly.

Note the browser lives in `nanocodex-browser`, an upstream *experimental* crate
(`publish = false`). qwen-chat pins `imago 0.2.3` to match the workspace: left
to itself it resolved `0.2.4` and libkrun failed to compile.

### What the parity check cannot see

`bin/prove-parity.sh` compares the chat-completions request — tool names,
schemas, descriptions, instructions, model. That caught nothing when the
browser was missing from qwen-chat, because **the `exec` description advertises
`tools.browser` statically whether or not the provider is registered**. The
model discovered the truth at call time: `unsupported nested tool call:
browser`. Nested provider registration is invisible on the wire; match it in
code and test it by calling the tool.

## Performance

Measured on this box; see `RESEARCH.md` for method.

| knob | current | notes |
|---|---|---|
| `--spec-draft-n-max` | `6` | 68.7 → 145.7 tok/s. Curve is not monotonic; 4 is slower than 3 |
| `--spec-type` | `draft-mtp` | MTP head is embedded in the GGUF |
| `--spec-draft-p-min` | `0.0` | confidence gate; helps slow cards, hurts this one |
| `--parallel` | `1` | speculation's win is gone by 8 streams |
| `--n-gpu-layers` | `99` | all resident, 24.6 GiB of 32 |
| `--flash-attn` | `on` | |

Single-agent and fleet want opposite settings: MTP on with `--parallel 1` for
one agent; MTP off with `--parallel` high for many.

## Plumbing

| knob | env | default |
|---|---|---|
| shim listen | `SHIM_LISTEN` | `0.0.0.0:8787` |
| shim backend | `SHIM_BACKEND_URL` | `http://127.0.0.1:8001/v1` |
| shim model override | `SHIM_MODEL` | — |
| shim connect timeout | `SHIM_CONNECT_TIMEOUT_SECS` | `30` |
| search provider | `SHIM_SEARCH_URL` | `https://lite.duckduckgo.com/lite/` |
| agent endpoint | `OPENAI_API_BASE_URL` / `QWEN_CHAT_API_BASE` | `…:8787/v1` |
| transport | `NANOCODEX_RESPONSES_TRANSPORT` | `https` — nothing local implements the WebSocket |
| websocket warmup | `NANOCODEX_WEBSOCKET_WARMUP` | `false` |
| log filter | `RUST_LOG` | `warn,nanocodex=info,…` |
| log format | `NANOCODEX_LOG_FORMAT` | `compact` (`pretty`, `json`) |
| log file | `NANOCODEX_LOG_FILE` | stderr |

There is no request timeout on the shim's HTTP client — only a connect timeout.
A long generation will not be cut off, and a wedged backend will not be noticed.
