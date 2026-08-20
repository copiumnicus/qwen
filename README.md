# Qwen3.8-27B abliterated, driving nanocodex

Nanocodex speaks only OpenAI's Responses dialect against `gpt-5.6-sol`. This
repo makes it drive a local Qwen3.8-27B instead: a small fork that unblocks the
model identifier, a bridge that serves the Responses dialect on top of
llama.cpp, and a Docker stack for the 5090 box reachable over Tailscale.

    laptop                          5090 box (Tailscale)
    ┌──────────────────┐            ┌──────────────────────────────────┐
    │ nanocodex (fork) │──HTTPS────▶│ qwen-responses-shim :8787        │
    │  Responses/HTTPS │            │   Responses ⇄ chat completions   │
    └──────────────────┘            │              │                   │
                                    │              ▼                   │
                                    │ llama.cpp :8001  Qwen3.8-27B     │
                                    │   Q5_K_M + MTP speculative head  │
                                    └──────────────────────────────────┘

## Start here

    git clone <this repo> && cd qwen
    ./bin/bootstrap.sh     # clones nanocodex at its pinned commit, applies the
                           # patch, builds both binaries
    ./bin/selftest.sh      # proves the whole chain against a fake backend — no
                           # GPU, no model download, ~10 seconds

On the GPU box, where only the backend is needed, skip the slow half with
`SKIP_NANOCODEX_BUILD=1 ./bin/bootstrap.sh`.

`nanocodex/` is not committed; it is a 75MB third-party tree reconstructed from
`patches/` at a pinned commit. If you are an agent, read
[CLAUDE.md](CLAUDE.md) instead of this file — it carries the full context.

## Layout

    bin/bootstrap.sh                         reconstruct the tree
    bin/selftest.sh                          end-to-end proof, no GPU needed
    bin/serve-*.sh                           bare-metal llama.cpp / vLLM
    patches/0001-local-model-support.patch   the nanocodex fork, 100 lines
    qwen-responses-shim/                     Responses → chat-completions bridge
    deploy/                                  docker compose + Tailscale runbook
    config/                                  nanocodex env, OpenCode, Codex CLI
    CLAUDE.md                                brief for an agent picking this up
    RESEARCH.md                              state of the art, with sources

## Why a fork was needed, and why it is small

Nanocodex already exposes `--api-base-url`, `--responses-transport https`, and
`--websocket-url`. The only hard block was `Model`, a closed enum of three
OpenAI identifiers. The patch adds:

- `--model-id` / `NANOCODEX_MODEL_ID`: replaces the on-wire identifier while the
  typed `Model` still selects prompt, pricing, and compaction policy. Validated
  the same way `--model-id-prefix` already was — API-key auth, HTTPS transport.
- `NANOCODEX_CONTEXT_WINDOW_TOKENS`: stock nanocodex compacts at 90% of a
  hardcoded 272k window. Pointed at a 131k server that is far too late, and the
  backend rejects the request before compaction ever runs.

Nothing else changed. `cargo check` passes on all three touched crates.

## Why a bridge was needed

Codex-family clients dropped Chat Completions in Jan 2026 and llama.cpp has
never implemented `/v1/responses` (ggml-org/llama.cpp#19138, still open). The
bridge is ~950 lines of Rust and translates in both directions:

- tool declarations arrive inside the transcript as `additional_tools` items,
  and namespaces flatten to `namespace__tool` for chat tools, then unflatten
  on the way back
- free-form Code Mode tools are declared as a one-string function and their
  `{"input": …}` envelope is stripped off the reply
- `reasoning_content` becomes `response.reasoning_text.delta`
- `finish_reason` decides `end_turn`, which is what keeps the agent loop going

Three round-trip tests cover those paths (`cargo test` in
`qwen-responses-shim`), and `bin/selftest.sh` drives the real patched binary
through the real shim against a fake backend.

## Run it

Backend, on the 5090 box — see `deploy/README.md` for the model download and the
Tailscale step:

    cd deploy && cp .env.example .env && docker compose up -d --build
    tailscale serve --bg --https=443 http://127.0.0.1:8787

Agent, on your laptop, after editing `OPENAI_API_BASE_URL` to the MagicDNS name:

    set -a; . config/nanocodex.env; set +a
    ./nanocodex/target/release/nanocodex

Use `NANOCODEX_API_KEY`, not `OPENAI_API_KEY`: a discovered `~/.codex/auth.json`
outranks the latter, and the model-ID override is rejected under ChatGPT auth.

## Which model, exactly

The OrcaRouter abliteration of Qwen3.8-27B at Q5_K_M (18.2GiB, leaving room for
a 128k KV cache on 32GB). Refusal drops from 64–99% to 0–6% with capability
within ±1.3 points, and it is the only abliterated family that also ships
FP8/NVFP4 for vLLM.

`orcarouter/Qwen3.8-27B-Uncensored-GGUF` is gated on auto-approve, so it needs
`hf auth login` and a one-time accept. To skip the account entirely, use the
ungated mirror `chimingw/Qwen3.8-27B-Uncensored-OrcaRouter-GGUF` — same weights
pinned to source revision `21411e35`, re-quantized from OrcaRouter's own F16
GGUF and published with `SHA256SUMS.txt`. That mirror is what this repo has
been run against; `deploy/README.md` has the exact `curl` and the checksum.

Avoid any heretic-llm build of this model: that tool only edits `o_proj` and
`down_proj`, which misses `linear_attn.out_proj` across the 48 Gated DeltaNet
layers — the dominant token path — and such builds still refuse ~97/100 prompts.
`RESEARCH.md` has the full comparison and the benchmark numbers.

## Provenance

`patches/0001-local-model-support.patch` is a derivative of
[nanocodex](https://github.com/gakonst/nanocodex), which is MIT OR Apache-2.0.
`qwen-responses-shim/` is original work released under the same terms, declared
in its `Cargo.toml`. Nothing here redistributes model weights.
