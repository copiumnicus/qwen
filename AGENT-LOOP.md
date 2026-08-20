# How the nanocodex agent loop works

Read this before changing agent behaviour. Every path below is in
`nanocodex/`, which is a vendored fork you can edit directly — see
[nanocodex/FORK.md](nanocodex/FORK.md).

## The one idea that explains the rest: Code Mode

Most agents expose tools as individual function calls: the model asks for one
tool, the harness runs it, the result goes back, repeat. Nanocodex mostly does
not. It exposes a single tool called **`exec`**, and the model answers with
**JavaScript**.

That script runs in a fresh JS isolate with every other tool hanging off a
global `tools` object:

```js
const files = await tools.shell({ command: "ls -1 src" });
const [a, b] = await Promise.all([          // independent calls run concurrently
  tools.shell({ command: "wc -l src/a.rs" }),
  tools.shell({ command: "wc -l src/b.rs" }),
]);
```

So one model call can drive a whole branch of work — loops, conditionals,
parallel tool calls, intermediate variables — instead of one tool per round
trip. That is why a task like "write fizzbuzz, run it, verify it" costs 5–6
model calls rather than 15.

Two details worth knowing before you touch it:

- The runtime is **QuickJS**, via the `rquickjs` crate
  (`nanocodex-tools`'s `native` feature, on by default). Upstream's own tool
  description tells the model it is "a fresh V8 isolate". That string is wrong
  for this build; don't trust it when reasoning about available JS features.
- The JS surface the model gets is assembled in
  `nanocodex/crates/nanocodex-tools/src/code_mode/bootstrap.js`. That file is
  the contract.

## The loop

The engine is `drive_session` in
`nanocodex/crates/nanocodex-agent/src/model/run/turn.rs:622`.

```mermaid
flowchart TD
    START([nanocodex run / TUI]) --> SETUP["build session<br/><small>auth · model config · tools · workspace</small>"]
    SETUP --> WARM{"warmup?"}
    WARM -->|websocket| PRIME["prime connection"]
    WARM -->|https, our path| TOP
    PRIME --> TOP

    TOP["<b>loop top</b>"] --> DRAIN["drain_steers<br/><small>inject input typed while busy<br/>skipped on the first pass</small>"]
    DRAIN --> SNAP["publish_fork_snapshot<br/><small>checkpoint, enables side forks</small>"]
    SNAP --> CALL["perform_model_call<br/><small>attempt/retry · SSE stream</small>"]
    CALL --> RECORD["record usage + previous_response_id<br/>append output items"]
    RECORD --> BRANCH{"did the model<br/>call any tools?"}

    BRANCH -->|"no tool calls"| ENDT{"end_turn == false?"}
    ENDT -->|yes, model wants to continue| COMPACT1["maybe_compact"]
    COMPACT1 --> TOP
    ENDT -->|no| STEER{"user input<br/>queued?"}
    STEER -->|yes| COMPACT2["maybe_compact"]
    COMPACT2 --> TOP
    STEER -->|no| FINAL{"final message?"}
    FINAL -->|yes| DONE([return answer · turn complete])
    FINAL -->|no| ERR([MalformedResponse])

    BRANCH -->|"exec / wait calls"| EXEC["execute_model_tools"]
    EXEC --> JS["Code Mode: run the model's JavaScript<br/><small>QuickJS isolate · tools.* → host tools</small>"]
    JS --> SHELL["shell · apply_patch · view_image · plan<br/>MCP tools · subagents"]
    SHELL --> RESULTS["append tool results to conversation"]
    RESULTS --> COMPACT3["maybe_compact"]
    COMPACT3 --> TOP
```

### What each stage actually does

| stage | where | notes |
|---|---|---|
| `drain_steers` | `turn.rs:735` | Pulls queued user messages into the conversation. Deliberately skipped on the first pass so the opening prompt is always sampled once before newer input jumps in. |
| `publish_fork_snapshot` | `turn.rs:605` | Snapshots the conversation so a side fork (`/btw`) can branch without disturbing the main thread. |
| `perform_model_call` | `run/responses.rs` | Builds the request, runs the attempt/retry ladder, streams the response. Emits `model.attempt.*` events per try. |
| `maybe_compact` | `turn.rs:42`, `nanocodex-oai-api/src/session/compaction.rs:67` | Fires at 90% of the context window: `auto_compact_token_limit` returns `(context_window_tokens() * 9) / 10`. **This is the knob our fork made configurable** via `NANOCODEX_CONTEXT_WINDOW_TOKENS` — stock nanocodex resolves that to a hardcoded 272,000, i.e. compacts at 244,800, which never fires against a 131k server. Ours compacts at 117,964. |
| `execute_model_tools` | `run/tool_calls.rs:149` | Dispatches the model's calls. Note `turn.rs:706`: if any call is named `exec`, the **flattened conversation history** is handed to the script — Code Mode can see the transcript. |
| `execute_model_tool_call` | `run/tool_calls.rs:440` | The per-call path. `exec` and `wait` are the two builtins that bypass namespacing. |

### The three ways a turn ends

This is the part worth internalising, because it is where a local model most
often misbehaves:

1. **Tool calls present** → run them, loop. Always.
2. **No tool calls, `end_turn == false`** → the model is signalling "I am not
   done", so the loop goes around again *without* new user input.
3. **No tool calls, `end_turn` true/absent, final message present** → return.

`end_turn` is derived from the backend's `finish_reason`, which the shim
computes in `qwen-responses-shim/src/stream.rs`. Get that mapping wrong and the
agent either stops after its first tool call or spins forever — it is the single
most load-bearing translation in this repo.

## Seeing it happen

`./bin/run-local.sh --chat` is a REPL over this exact loop — `qwen-chat` builds a
real `Nanocodex` from the vendored fork rather than imitating one. It prints
each `tool.call` and `tool.result` as they arrive, so a turn reads like:

    → exec          const out = await tools.exec_command({ cmd: "printf 'WIRED' > runner.txt…
    → exec_command  {"cmd":"printf 'WIRED' > runner.txt && cat runner.txt"}
    ← completed in 0.01s

That is Code Mode in the open: one `exec` call carrying JavaScript, and the
nested host tools it drove. `./bin/prove-parity.sh` asserts that what this REPL
sends and what `nanocodex run` sends are the same request.

## Where to hook

Four natural seams, from least to most invasive.

**1. The event sink — observe without touching control flow.**
`AgentEventKind` (`nanocodex/crates/nanocodex-oai-api/src/events/stream.rs`)
already defines 26 events, emitted throughout the loop:

```
run.started · run.steered · run.completed · run.failed · run.error
model.call.started/completed/failed
model.attempt.started/failed/retrying
model.connection.started/completed/failed
model.compaction.started/completed/failed
model.warmup.started/completed/failed
assistant.delta · assistant.message · reasoning.summary.delta
tool.call · tool.result · api.event
```

If you want logging, metrics, approval prompts driven by a UI, or a transcript
sidecar, implement `EventSink` — no loop changes needed. This is the same
stream `nanocodex run` prints as JSONL.

**2. Tool dispatch — gate, rewrite, or deny individual calls.**
`run/tool_calls.rs:440` (`execute_model_tool_call`) sees every call with its
name, namespace, and arguments before anything runs. A pre-hook here gives you
allow/deny lists, argument rewriting, confirmation prompts, or per-tool rate
limits. A post-hook lets you redact or truncate results before they re-enter
the context.

**3. Command execution — the real choke point.**
`nanocodex/crates/nanocodex-tools/src/shell/process.rs:137` (`spawn`) is where
every shell command becomes a process, for both the pipe and PTY paths. If you
want sandboxing, an audit log of literally every command, a denylist, or
container/jail redirection, put it here — nothing reaches the OS without
passing through it.

**4. The JS surface — change what the model can express.**
`code_mode/bootstrap.js` plus `code_mode/description.rs` define the tools the
script sees and the instructions the model is given. Adding a helper here is
often cheaper than adding a Rust tool: the model already knows how to compose
JavaScript.

## Turning behaviour off

Flags worth knowing, all env-bindable:

| flag | env | default here |
|---|---|---|
| `--mcp-defaults` | `NANOCODEX_MCP_DEFAULTS` | **`false` in this fork** — upstream ships `true`, which registers five third-party HTTP MCP servers. See `nanocodex/FORK.md`. |
| `--subagents` | `NANOCODEX_SUBAGENTS` | `true` upstream. Each subagent is another loop and another model call budget; on a local model that multiplies quickly. |
| `--web-search` / `--image-generation` | `NANOCODEX_WEB_SEARCH`, `NANOCODEX_IMAGE_GENERATION` | Off in `config/nanocodex.env`; OpenAI-hosted, no local equivalent. |
| `--rollouts` | `NANOCODEX_ROLLOUTS` | Writes resumable threads under `CODEX_HOME`. Local files only. |
| `--thinking` | `OPENAI_REASONING_EFFORT` | `high`, which the shim folds to Qwen's `medium`. |
