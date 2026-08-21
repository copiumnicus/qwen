# Brief for an agent picking this up

Read this before touching anything. It is the whole context; the user should
not have to re-explain the project.

## What this is

Nanocodex (gakonst's Rust coding-agent SDK) only talks to OpenAI's
`gpt-5.6-sol` family over the Responses API. This repo makes it drive a local
**Qwen3.8-27B abliterated** on a single RTX 5090 instead. Three pieces:

1. **A vendored fork of nanocodex** in `nanocodex/`, committed in this repo.
   It began as a 100-line patch; it is now a fork you edit directly. See
   `nanocodex/FORK.md` for the fork point and every change, and
   `AGENT-LOOP.md` for how the agent loop works and where to hook into it.
2. **`qwen-responses-shim/`** — a Rust service that serves the Responses
   dialect nanocodex speaks and translates it to chat completions, because
   llama.cpp does not implement `/v1/responses`.
3. **`deploy/`** — a Docker Compose stack for the GPU box, published to the
   tailnet with `tailscale serve`.

Target hardware: RTX 5090 32GB, 16 cores, 64GB RAM. The agent runs on a laptop
and reaches the GPU box over Tailscale.

## Do this first

    ./bin/bootstrap.sh    # clones nanocodex at the pinned commit, applies the
                          # patch, builds both binaries
    ./bin/selftest.sh     # proves the whole chain with a fake backend, no GPU

Needs **rustc 1.97+** (the shim's `rust-version`). Bootstrap checks this first,
because the failure it prevents is confusing: a Homebrew or distro `rustc`
earlier on `PATH` than rustup's shims fails with a bare "requires rustc 1.97"
that reads like a repo bug. If you hit it:
`export PATH="$HOME/.cargo/bin:$PATH" && rustup update stable`.

On the GPU box itself, one command brings up backend, shim, and agent together
on loopback — no Tailscale, no compose:

    ./bin/run-local.sh                     # interactive TUI
    ./bin/run-local.sh run "fix the bug"   # one headless turn
    ./bin/run-local.sh --chat              # plain chat REPL, no agent harness
    ./bin/run-local.sh --chat -p "hello"   # one-shot chat
    ./bin/run-local.sh --stop              # stop the background services

`--chat` is a REPL over the **real agent**, not a lookalike: `qwen-chat` links
the vendored `nanocodex` crate and drives an actual `Nanocodex`, so the tools,
instructions, and Code Mode are the same ones `nanocodex run` uses. It renders
tool calls and results as they happen, which is the point — it is how you see
what the model can actually do when called from code.

`./bin/prove-parity.sh` is the guard on that claim. It points both binaries at
a recording backend, sends the same prompt, and diffs the chat-completions
request each produces: tool names, tool schemas, instructions, wire model. It
currently reports byte-identical instructions and an identical `exec`/`wait`
surface. Run it after touching either side.

`--chat --plain` is the opposite mode: raw chat-completions to llama.cpp with
no agent and no tools, for looking at the bare model and its decode rate.

It leaves llama.cpp and the shim running between invocations on purpose:
loading 18GB of weights costs far more than the prompt you are about to type.

On the GPU box you only need the backend, and the nanocodex build is the slow
half of bootstrap (heavy dependency tree, several minutes):

    SKIP_NANOCODEX_BUILD=1 ./bin/bootstrap.sh

`bin/selftest.sh` needs both binaries, so it only runs where nanocodex was
built — which is the machine the agent actually runs on.

`nanocodex/` **is** committed — 19MB of dual MIT/Apache-2.0 source, forked at
`c6b1e2f39493c316aa15e972dcbdb9da32d57c6b` (nanocodex 0.5.0, 2026-08-20).
Nothing clones or patches it any more: change agent behaviour by editing those
files like any others. `patches/0001-local-model-support.patch` survives only as
the historical record of the original delta and is applied by nothing.
Rebasing onto a newer upstream is a normal merge — `nanocodex/FORK.md` has the
recipe.

## Status

**This now runs on a real RTX 5090, end to end, against the real model.**
Verified 2026-08-20 on the GPU box (32GB 5090, 32 cores, 61GB RAM):

- the whole chain serves real turns: `./bin/selftest.sh` passes, and so does
  the live stack — llama.cpp -> shim -> patched nanocodex
- the agent loop does real work, not just echoes: a "write fizzbuzz.py, run it,
  verify the output" task completed in 12.3s over 6 model calls and 10 tool
  calls, including recovering from its own bad Code Mode call
- the interactive TUI completes a turn against the local model, not just the
  headless `run` subcommand
- decode 145.7 tok/s, cold prefill ~2950 tok/s, 24.6GiB of 31.8GiB VRAM
  resident. Real measurements are in `RESEARCH.md`; the ones inherited from
  community benchmarks are now marked as such and **disagree with this box**
- tool calling works through the fixed chat template, `finish_reason:
  tool_calls` and all

Still not verified: the Docker path. This box has no `nvidia-container-toolkit`
(`/etc/docker/daemon.json` names an `nvidia-container-runtime` binary that is
not installed) and no passwordless sudo, so `deploy/` was never exercised —
including whether `ghcr.io/ggml-org/llama.cpp:server-cuda` ships `curl` for the
healthcheck. The bare-metal path in `bin/serve-llamacpp.sh` is what actually
ran, and on a single box it is the better path anyway: `bin/run-local.sh`
brings up all three pieces on loopback.

Also unverified: the vision tower. No `mmproj` is downloaded and the agent
loop does not use it.

## Layout

    bin/bootstrap.sh          reconstruct the tree on a fresh checkout
    bin/selftest.sh           end-to-end proof with a fake backend
    bin/stub-backend.py       the fake backend the selftest drives
    AGENT-LOOP.md             how the agent loop works, and where to hook
    CONFIG.md                 every knob, and the four that fail silently
    nanocodex/                vendored fork — see nanocodex/FORK.md
    bin/install.sh            install qwen-chat + nanocodex to ~/.cargo/bin
    bin/run-local.sh          backend + shim + agent on one box
    bin/prove-parity.sh       asserts qwen-chat == nanocodex on the wire
    bin/verify-prompt-source.sh  proves prompts/system.md is the live prompt
    qwen-chat/                REPL over the real agent (links the fork)
    qwen-responses-shim/      the Responses bridge, one binary, container-sized
    bin/serve-llamacpp.sh     bare-metal llama.cpp, 5090-tuned
    bin/serve-vllm.sh         bare-metal vLLM/NVFP4 alternative
    patches/                  the nanocodex fork
    qwen-responses-shim/      Responses <-> chat-completions bridge
    deploy/                   compose stack + Tailscale runbook
    config/nanocodex.env      the load-bearing environment variables
    config/opencode.json      OpenCode pointed at llama.cpp, if nanocodex is
    config/codex-config.toml  not wanted; Codex CLI pointed at vLLM
    RESEARCH.md               state of the art as of 2026-08-20, with sources

## The two things worth understanding

### Why the patch is only 100 lines

Nanocodex already exposes `--api-base-url`, `--responses-transport https`, and
`--websocket-url`; the HTTPS path builds its endpoint with a plain
`format!("{}/responses", api_base_url)` and never checks the scheme. The single
hard block was `Model`, a closed three-variant enum whose `as_str` is
`const fn -> &'static str` — widening it ripples everywhere. So the patch adds
`model_id_override` beside the existing `model_id_prefix`: the typed `Model`
still drives prompts, pricing, and compaction, and only `wire_model_id()`
changes. Plus two supporting fixes:

- `NANOCODEX_CONTEXT_WINDOW_TOKENS` — stock nanocodex compacts at 90% of a
  hardcoded 272,000. Against a 131k server that never fires in time.
- `NANOCODEX_API_KEY` — `--api-key` had no env binding, and `select_shared_auth`
  prefers a discovered `~/.codex/auth.json` over `OPENAI_API_KEY`. Anyone with
  Codex CLI installed silently lands in ChatGPT auth mode, where the model-ID
  override is rejected. **This is the first thing that breaks. Use
  `NANOCODEX_API_KEY`, never `OPENAI_API_KEY`.**

### What the shim actually papers over

Nanocodex's Responses dialect has no top-level `tools` and no `instructions`.
Tool declarations arrive inside `input` as `additional_tools` items, and Code
Mode tools are `custom` type taking one free-form string. The shim therefore:

- walks `input`, flattening namespaces to `namespace__tool` for chat tools and
  unflattening on the way back through a per-request registry (not by splitting
  on `__`, which would corrupt names like `mcp__server__tool`)
- declares free-form tools as a one-string function and strips the
  `{"input": ...}` envelope off the reply
- maps `reasoning_content` to `response.reasoning_text.delta`
- derives `end_turn` from `finish_reason`, which is what keeps the agent loop
  running rather than stopping after the first tool call

Inbound is easier than it looks: `ServerEvent` has an `#[serde(other)]`
catch-all and `response.output_item.done` carries the complete item, so
argument deltas are cosmetic. Do not add streaming argument events unless
something demonstrably needs them.

## Things that will bite you

- **The chat template.** Qwen's official Jinja iterates tool-call arguments
  with `|items`, which llama.cpp's C++ Jinja does not implement. Tool calling
  silently stalls. Use `froggeric/Qwen-Fixed-Chat-Templates` (v22+ covers 3.8).
- **Stale llama.cpp produces garbage output, not an error.** Build from a full
  clone (`--depth 1` hides how far behind you are), build static, and rebuild
  often — the hybrid-attention kernels are weeks old.
- **Decode is bandwidth-bound, and the ceiling is computable.** 1677 GB/s
  measured achievable, 18.346 GB read per target pass => 91.4 tok/s without
  speculation (we hit 68.7, i.e. 75% of roofline). Speculation beats that
  ceiling only by amortizing one weight read across several accepted tokens.
  Before trying to make this faster, read the roofline section of
  `RESEARCH.md` — it also lists what has already been measured and rejected
  (Q4_K_M, p-min gating, DFlash2), so you do not repeat it.
- **`--spec-type draft-mtp` is the whole performance story** — measured here,
  68.7 → 145.7 tok/s. `--parallel 1` is required; the win is gone by
  `--parallel 4`. The MTP head is *embedded in the main GGUF*
  (`blk.64.nextn.*`), so no sidecar draft model is needed: `--spec-type
  draft-mtp` makes llama.cpp load the target model's own MTP layers.
  **`--spec-draft-n-max 6`, not the widely repeated 2** — 2 gets only 98.9
  tok/s here. The curve is not monotonic (4 is *slower* than 3), so change it
  by measuring, not by reasoning about acceptance rates. See `RESEARCH.md`.
- **Upstream nanocodex dials out by default.** `--mcp-defaults` ships `true`
  and registers five third-party HTTP MCP servers (`developers.openai.com`,
  `mcp.tempo.xyz`, `docs.mcp.cloudflare.com`, `viem.sh`, `vocs.dev`), which then
  see your tool traffic on every run. **This fork defaults it to `false`.**
  There is no analytics SDK anywhere in the tree — no PostHog, Segment,
  Mixpanel, Sentry — and OTLP export is inert unless you point it somewhere
  yourself. The MCP defaults were the only background egress.
- **The stock system prompt had a dead 29% in it.** Upstream's `# Using skills`
  section told the model to consult an "Available skills" list that is never
  populated here. Removed from `nanocodex/crates/nanocodex-oai-api/prompts/system.md`;
  the wire prompt went 18,806 -> 14,046 chars. What remains is still ~38% tone.
- **`--reasoning-format deepseek` is not optional.** It routes `<think>` into
  `reasoning_content`, which is the field the shim maps to
  `response.reasoning_text.delta`. On the default `auto`, thinking can land in
  `content` instead, where it leaks into the transcript and stalls tool calls
  mid-stream.
- **`reasoning_effort` defaults to `xhigh`** and incinerates tokens in an agent
  loop. The shim folds nanocodex's `high` down to `medium` deliberately.
- **`CTX_SIZE` and `NANOCODEX_CONTEXT_WINDOW_TOKENS` must agree**, or the agent
  stalls mid-task when the server rejects an oversized request.
- **Abliterated builds of this model are mostly broken.** Qwen3.8-27B is hybrid
  (48 Gated DeltaNet + 16 full-attention layers). Tools that only edit
  `o_proj`/`down_proj` miss `linear_attn.out_proj`, the dominant token path;
  those builds still refuse ~97/100 prompts. Use the OrcaRouter build.
  `orcarouter/Qwen3.8-27B-Uncensored-GGUF` is **gated** (`gated: auto` — a
  click-through, but it needs a logged-in HF token). The ungated mirror
  `chimingw/Qwen3.8-27B-Uncensored-OrcaRouter-GGUF` is what is installed here:
  same OrcaRouter weights, pinned to source revision `21411e35`, re-quantized
  from OrcaRouter's own F16 GGUF, published with `SHA256SUMS.txt` and a
  manifest. The installed `...-OrcaRouter-Q5_K_M.gguf` matches its published
  sha256 (`0e42ef33…`) and shows no refusal behaviour on prompts a stock Qwen
  declines, so the abliteration is intact — not one of the broken builds.

## Conventions here

Rust: no `unwrap`/`expect` outside tests, `thiserror` enums with `#[from]`
rather than stringified errors, `tracing` not `println!`, `for` loops over
iterator chains unless the chain genuinely reads better. Tests assert emergent
behaviour, not that primitives work — see `qwen-responses-shim/tests/`.

`qwen-chat` links the agent, so it shares nanocodex's dependency tree and its
build time. The shim deliberately does **not**: it ships in a container and must
stay small, which is why these are two crates rather than two binaries in one.

Before claiming anything works, run `./bin/selftest.sh`. It is fast and it
exercises the real binaries.

## Open work

- `--cache-type-k/v` is still unswept (`q4_0` vs `q8_0`). q8_0 fits with 7GB to
  spare, so this buys context headroom, not speed.
- The Docker path in `deploy/` has never run: this box lacks
  `nvidia-container-toolkit` and passwordless sudo. Either install the toolkit
  and test it, or say plainly that bare metal is the supported path.
- Decide whether the vision tower is worth mounting. `--mmproj` is wired up in
  `bin/serve-llamacpp.sh` and now degrades to `--no-mmproj` when the projector
  file is absent, which is the current state — no projector is downloaded.
- Re-measure `--spec-draft-n-max` after any llama.cpp bump. The optimum is a
  kernel-shape artifact, not a property of the model.
- Watch PR #27342 (DFlash2 block drafter). It is the one idea that attacks the
  real bottleneck — the draft chain costs 45% of every cycle — and it already
  beats MTP by 12.7% on its own branch. It is unusable only because that branch
  carries a large decode regression. Retest when it merges to master.
- Nothing here is tuned for *serving several agents at once*. Single-stream and
  fleet throughput want opposite settings: MTP on and `--parallel 1` for one
  agent, MTP off and `--parallel` high for many (it buys nothing by 8 streams).
  See the concurrency table in `RESEARCH.md`.
- The shim drops `reasoning` items rather than replaying them. Fine while
  history is full-replay and `store: false`; revisit if that changes.
