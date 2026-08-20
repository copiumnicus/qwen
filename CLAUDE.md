# Brief for an agent picking this up

Read this before touching anything. It is the whole context; the user should
not have to re-explain the project.

## What this is

Nanocodex (gakonst's Rust coding-agent SDK) only talks to OpenAI's
`gpt-5.6-sol` family over the Responses API. This repo makes it drive a local
**Qwen3.8-27B abliterated** on a single RTX 5090 instead. Three pieces:

1. **A patch to nanocodex** (`patches/0001-local-model-support.patch`, 100
   lines) that unblocks the on-wire model identifier.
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

On the GPU box you only need the backend, and the nanocodex build is the slow
half of bootstrap (heavy dependency tree, several minutes):

    SKIP_NANOCODEX_BUILD=1 ./bin/bootstrap.sh

`bin/selftest.sh` needs both binaries, so it only runs where nanocodex was
built — which is the machine the agent actually runs on.

`nanocodex/` is deliberately **not** committed — it is a 75MB third-party tree.
Bootstrap reconstructs it from the pin
(`c6b1e2f39493c316aa15e972dcbdb9da32d57c6b`, nanocodex 0.5.0, 2026-08-20). If
the patch stops applying, upstream moved; rebase it by hand rather than
widening the pin.

## Status

Verified on a laptop against a stub backend:

- the patch compiles (`cargo check` on all three touched crates)
- the shim passes 3 round-trip tests, `cargo clippy -D warnings` is clean
- the real patched binary completes a turn: `assistant.message` with the
  backend's reply, `run.completed`, exit 0, over `responses_https_sse`
- the shim's Docker image builds (156MB) and serves a turn from the container

**Never run against a real 5090.** Everything about GPU throughput, VRAM fit,
and the llama.cpp container is from documentation and community benchmarks, not
measurement on this hardware. Treat the numbers in `RESEARCH.md` as expectations
to confirm, not facts.

Also unverified: whether `ghcr.io/ggml-org/llama.cpp:server-cuda` ships `curl`
for the compose healthcheck (fallback is documented in `deploy/README.md`), and
the model download, which needs the user's Hugging Face login.

## Layout

    bin/bootstrap.sh          reconstruct the tree on a fresh checkout
    bin/selftest.sh           end-to-end proof with a fake backend
    bin/stub-backend.py       the fake backend the selftest drives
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
- **`--spec-type draft-mtp` is the whole performance story** (77 → 155 tok/s on
  a 5090). `--parallel 1` is required; the win is gone by `--parallel 4`.
- **`reasoning_effort` defaults to `xhigh`** and incinerates tokens in an agent
  loop. The shim folds nanocodex's `high` down to `medium` deliberately.
- **`CTX_SIZE` and `NANOCODEX_CONTEXT_WINDOW_TOKENS` must agree**, or the agent
  stalls mid-task when the server rejects an oversized request.
- **Abliterated builds of this model are mostly broken.** Qwen3.8-27B is hybrid
  (48 Gated DeltaNet + 16 full-attention layers). Tools that only edit
  `o_proj`/`down_proj` miss `linear_attn.out_proj`, the dominant token path;
  those builds still refuse ~97/100 prompts. Use
  `orcarouter/Qwen3.8-27B-Uncensored-GGUF`, file `...-Q5_K_M.gguf`.

## Conventions here

Rust: no `unwrap`/`expect` outside tests, `thiserror` enums with `#[from]`
rather than stringified errors, `tracing` not `println!`, `for` loops over
iterator chains unless the chain genuinely reads better. Tests assert emergent
behaviour, not that primitives work — see `qwen-responses-shim/tests/`.

Before claiming anything works, run `./bin/selftest.sh`. It is fast and it
exercises the real binaries.

## Open work

- Run it on the actual 5090 and record real numbers; nothing here is measured.
- Sweep `--spec-draft-n-max` (2 is the documented sweet spot for 32GB, 3–4 may
  win on Blackwell) and `--cache-type-k/v` (`q4_0` vs `q8_0`).
- Decide whether the vision tower is worth mounting; `--mmproj` is wired up in
  `bin/serve-llamacpp.sh` but unused by the agent loop.
- The shim drops `reasoning` items rather than replaying them. Fine while
  history is full-replay and `store: false`; revisit if that changes.
