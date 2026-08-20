# State of the art, 2026-08-20 — Qwen3.8-27B abliterated on one RTX 5090

## The model

Qwen3.8-27B shipped 2026-08-14, Apache 2.0. 27.78B *dense* params, but the
architecture is hybrid: 64 layers = 48 Gated DeltaNet linear-attention +
16 full-attention (24 Q heads / 4 KV heads / head dim 256). Hidden 5120,
FFN 17408, vocab 248,320. Native 262,144 ctx (1M via YaRN). Text + image +
video in. Ships a trained MTP (multi-token-prediction) head and a 27-layer
vision tower.

Two consequences that matter for a 32GB card:

1. Only 16 layers keep a real KV cache -> ~65,536 bytes/token, about a
   quarter of a conventional 27B. 2GB @ 32K, 4GB @ 64K, 8GB @ 128K,
   16GiB @ 262K at f16; halve for q8_0 KV, quarter for q4_0.
2. The MTP head is inside the shipped weights and survives GGUF conversion
   (`blk.*.nextn.*`). Turning it on is the single biggest speed lever there is.

Claimed scores: Terminal-Bench 2.1 73.0, SWE-bench Pro 61.7,
OSWorld-Verified 84.3, DeepSWE 1.1 42.2. (Qwen's own harness; treat as
upper bound.)

## Abliteration: most builds are silently broken

Generic abliteration tools were written for pure full-attention transformers
and only orthogonalize `self_attn.o_proj` + `mlp.down_proj`. On Qwen3.8 that
misses `linear_attn.out_proj` across the 48 Gated DeltaNet layers, which is
the dominant token path, and misses `embed_tokens`, which leaks the refusal
component back into every layer. A reported heretic-llm run on Qwen3.8-27B
still refused 97/100 prompts.

A correct pass touches 131 tensors: down_proj x64, linear_attn.out_proj x48,
o_proj x16, mtp.layers.0.{o_proj,down_proj}, embed_tokens.

| Build | Refusal after | Capability delta | Formats |
|---|---|---|---|
| orcarouter/Qwen3.8-27B-Uncensored | 0-6% (from 64-99%); benign over-refusal 5.6% -> 0.4% | within +/-1.3 pts | BF16, FP8, NVFP4, GGUF, MLX |
| hotdogs/Qwen3.8-27B-abliterated | 30% (20-prompt) / 39% (heretic harness) | KL 1e-4, MMLU -0.5%, GSM8K -2% | BF16 |
| huihui-ai/Huihui-Qwen3.8-27B-abliterated | unpublished | unpublished | BF16, GGUF |
| any heretic-llm build | ~97% still refuses | - | avoid |

hotdogs is the best-documented (lambda=1.2, deliberately conservative; they
show capability collapse to MMLU 22% at lambda>=2.0). orcarouter is the one
that actually stops refusing *and* is the only family with a vLLM-ready
NVFP4/FP8 build. Both leave the vision tower byte-identical.

## Engine: llama.cpp is the right default on a 5090

Measured on RTX 5090 32GB, single stream, `--spec-type draft-mtp`:

| Config | baseline | with MTP | n-max | gain |
|---|---|---|---|---|
| llama.cpp, RTX 5090 | 76.9 t/s | 155.5 t/s | 2 | +102% |
| llama.cpp, RTX 5090 | 61.4 t/s | 135.0 t/s | 4 | +120% |
| llama.cpp, RTX 4090 | 47.7 t/s | 76.3 t/s | 2 | +60% |
| llama.cpp, RTX 3090 | 31.0 t/s | 41.3 t/s | 2 | +33% |
| vLLM NVFP4 + MTP-3 | - | ~160 t/s | 3 | - |
| vLLM NVFP4 + DSpark drafter | 88.5 t/s | 180.3 t/s | dynamic | +104% |

Draft acceptance 0.50-0.95. `--parallel 1` is required — the speculative win
is gone by `--parallel 4`. MTP costs ~1-3GB VRAM.

The table above is community-reported. **The numbers below are measured on this
box** (2026-08-20), and they do not agree with it: llama.cpp build 10540
(`07822bddf`, CUDA sm_120), `Qwen3.8-27B-Uncensored-OrcaRouter-Q5_K_M`,
131072 ctx, q8_0 KV, `--parallel 1`. Greedy decode, fixed seeds, five samples
per config, 300 tokens each; the spread within a config was under 1%.

| `--spec-draft-n-max` | decode | vs no speculation | draft acceptance | mean accepted len |
|---|---|---|---|---|
| off | 68.7 t/s | - | - | - |
| 2 | 98.9 t/s | 1.44x | 0.76 | 2.51 |
| 3 | 109.9 t/s | 1.60x | 0.70 | 3.08 |
| 4 | 93.3 t/s | 1.36x | 0.58 | 3.32 |
| **6** | **145.7 t/s** | **2.12x** | 0.53 | 4.14 |
| 8 | 127.1 t/s | 1.85x | 0.37 | 3.94 |

So n-max=6 wins on this card, not the widely repeated 2 — which lands only
1.44x. The curve is **not monotonic**: the dip at 4 reproduced across all five
samples and is not thermal (the faster 6 and 8 ran after it). Acceptance rate
falls as the draft deepens while throughput still climbs, so acceptance alone
does not pick the setting — tokens per target forward pass does. Tune this by
measuring; it is a kernel-shape effect and it will move with the llama.cpp
build and the quant.

Prefill and cache behaviour, same box: cold prefill of a ~9k-token agent
prompt runs at ~2950 t/s (3.0s). Inside a nanocodex session the prefix cache
then absorbs almost all of it — subsequent turns re-evaluate only 22-484
tokens, so after the first call an agent turn is decode-bound, not
prefill-bound. VRAM with everything resident: 24.6GiB of 31.8GiB.

### The ceiling, from first principles

Decode is memory-bandwidth bound: every token streams the weights once. So the
ceiling is bandwidth divided by bytes-read-per-pass, and both terms are
measurable rather than guessable.

**Bandwidth.** The 5090 is 512-bit GDDR7 at 14001 MHz = 28 Gbps/pin =
**1792 GB/s** on paper. A pure-read CUDA kernel over a 4GiB buffer on this card
sustains **1677 GB/s**, or 93.6% of that. 1677 is the honest numerator.

**Bytes per pass.** Taken from the GGUF's own tensor offsets, Q5_K_M:

| category | size | read when |
|---|---|---|
| trunk (`blk.0-63`) | 17.303 GB | every target pass |
| `output` / lm_head | 1.043 GB | every target pass *and* every draft token |
| `token_embd` | 0.874 GB | one row per token, negligible |
| MTP head (`blk.64.nextn`) | 0.305 GB | every draft token |

So a target forward pass reads **18.346 GB** and an MTP draft token reads
**1.348 GB**.

**The ceilings that follow:**

    non-speculative:  1677 / 18.346                  =  91.4 tok/s
    speculative:      L x 1677 / (n x 1.348 + 18.346)

where `L` is tokens produced per target pass (llama.cpp's `mean len`). With
measured `L`, that predicts n=6 as the optimum — which is what the sweep found
independently:

| n | predicted ceiling | measured | fraction |
|---|---|---|---|
| 2 | 200.0 t/s | 98.9 | 49% |
| 3 | 230.7 t/s | 109.9 | 48% |
| 4 | 234.5 t/s | 93.3 | 40% |
| **6** | **273.4 t/s** | **145.7** | 53% |
| 8 | 226.8 t/s | 127.1 | 56% |

Non-speculative hits 68.7 of a 91.4 ceiling — **75% of roofline**, which is
about what a well-tuned llama.cpp achieves. Compute is nowhere near binding:
~54 GFLOP/token against ~150 TFLOPS effective is ~2800 tok/s, some 30x past
where bandwidth stops us.

**Where the missing half goes.** Model the cycle with a big target pass near
peak bandwidth (75%) and small draft passes far from it (~40%, they are
latency-bound, not bandwidth-bound):

    target verify pass  14.59 ms   55% of the cycle
    6 draft passes      12.06 ms   45% of the cycle
    -> 162 tok/s predicted, 147.6 measured

That is the real structural finding: **the draft chain burns 45% of every cycle
re-reading the 1.043 GB lm_head six times.** Deeper drafting is not free, which
is exactly why the n curve turns over.

### Things that did not work

Measured, and kept here so nobody re-runs them hopefully:

- **Q4_K_M is not faster.** Bandwidth says it should be 16% quicker
  (15.821 vs 18.346 GB/pass). It delivered +7% unspeculated (73.6 vs 68.7) and
  was *slower* with MTP (145.3 vs 147.6), because its kernels reach a lower
  fraction of roofline (69% vs 75%) and draft acceptance falls (0.51 vs 0.56).
  Pay the quality cost for nothing. Stay on Q5_K_M.
- **Confidence gating (`--spec-draft-p-min`) is already optimal at its 0.0
  default.** Community data across 53 GPUs finds gating helps bandwidth-starved
  cards and hurts fast ones; our own sweep agrees from the other direction, in
  that the *lowest*-acceptance config (n=6, 0.53) is the *fastest*. Acceptance
  rate is a vanity metric here; tokens per target pass is the thing.
- **DFlash2 is the right idea on the wrong branch.** A block-diffusion drafter
  that proposes a whole block in one pass is precisely what the cycle breakdown
  above asks for. It needs unmerged PR #27342, and on that branch it does beat
  MTP by 12.7% (92.5 vs 82.1 t/s). But the branch's decode path is itself far
  slower than master -- 11.9-12.6 ms/token versus master's 6.0-7.8, with
  *identical* prefill (~3100 t/s), so it is a decode regression and not a build
  or clock artifact. Net effect of switching today is about -37%. Revisit when
  #27342 lands on master.

### One stream or many: throughput scales, latency does not

Whether two agents can each have the full single-stream rate. They cannot, but
the aggregate does grow, because a batch of P sequences reads the weights
*once* per step and amortizes the cost that dominates decode.

Short prompts, `ignore_eos`, 400 tokens per stream, so every stream is resident
for the whole window:

| streams | MTP on: per-stream / aggregate | MTP off: per-stream / aggregate |
|---|---|---|
| 1 | 107.1 / 100.8 t/s | 68.3 / 65.9 t/s |
| 2 | 91.9 / 167.6 (1.66x) | 55.1 / 106.3 (1.61x) |
| 4 | 65.2 / 230.1 (2.28x) | 39.1 / 150.6 (2.29x) |
| 8 | 47.3 / 300.9 (2.99x) | 40.5 / 304.4 (4.62x) |

Two agents keep about 86% of solo speed each and 1.66x the total. Note the
crossover: speculation is worth 1.53x at one stream and worth **nothing by
eight** (300.9 vs 304.4) -- batching already amortizes the weight read that
speculation was buying, so the two techniques compete for the same win. Serve
one agent fast with MTP on; serve a fleet with MTP off and `--parallel` high.

(The P=1 baseline here is below the tuned 147 t/s because these are ~10-token
prompts with forced 400-token continuations; short context and runaway text
both lower acceptance. The scaling ratios are the point, not the absolutes.)

### Speed vs context depth

Peak throughput is not what an agent gets: the loop lives at 9k+ tokens and
grows from there. Same box, n-max=6, greedy, 200 tokens out, unique prefix per
row so the prefix cache does not serve the prefill:

| context | decode | prefill | draft acceptance |
|---|---|---|---|
| 82 | 130.5 t/s | 531 t/s | 0.45 (len 3.67) |
| 2,310 | 138.7 t/s | 2827 t/s | 0.49 (len 3.90) |
| 9,174 | 147.4 t/s | 3163 t/s | 0.55 (len 4.30) |
| 18,312 | 129.1 t/s | 3135 t/s | 0.47 (len 3.83) |
| 36,600 | 126.8 t/s | 2904 t/s | 0.53 (len 4.12) |
| 73,176 | 101.8 t/s | 2253 t/s | 0.48 (len 3.83) |
| 102,888 | 85.3 t/s | 1871 t/s | 0.43 (len 3.55) |

Decode *peaks* around 9k rather than at minimum context — a near-empty context
drafts worse (acceptance 0.45 vs 0.55) and fixed per-pass overhead dominates.
From there it decays smoothly to ~58% of peak at 100k. Losing roughly half your
speed by the time the window is full is the cost of a long agent session.

The table above is greedy. Under the sampling the agent actually runs
(`--temp 1.0 --top-p 0.95 --top-k 20`), acceptance falls and so does speed —
at 9k context, 152.7/153.2 t/s greedy versus 131.5/134.1 t/s sampled, about a
13% penalty. **~130 t/s is the honest number for a working agent turn**, not
the 145.7 headline.

Quant fit on 32GB (weights only): Q4_K_M 16.8-17.1GB, Q5_K_M ~19.8GB,
Q6_K 21.3-22.9GB, Q8_0 27-29GB, BF16 ~52GiB. Q5_K_M or Q6_K + q8_0 KV at
128K ctx lands around 25-27GB — comfortable, no CPU offload. Heavy CPU
offload is what actually kills agent loops; keep everything resident.

vLLM alternative: orcarouter NVFP4 is ~23GB on disk and mixed-precision
(168 NVFP4 / 233 FP8 / 206 BF16 linears), so it needs roughly the whole
32GB for weights + a small KV. Needs vLLM >= 0.27 and `--enforce-eager` on
a single 5090 (CUDA-graph capture OOMs). Worth it only if you need
`/v1/responses` or concurrent agents. Note SM120 (consumer Blackwell) uses
SM80-era `mma.sync`, not SM100's `tcgen05.mma`, so NVFP4 kernel paths have
been patchy upstream — MiaAI-Lab/Qwen3.8-27B-NVFP4-RTX-5090 pins
vLLM 0.27.1 + flashinfer>=0.6.13 + a backported PR (#40914) for
MTP+TurboQuant garbling, and lna-lab/blackwell-geforce-nvfp4-gemm carries
12 cumulative SM120 patches for vLLM/FlashInfer/CUTLASS.

## The chat template will break tool calling if you don't replace it

Qwen's official Jinja template iterates tool-call arguments with the `|items`
filter, which the C++ Jinja runtimes (llama.cpp, LM Studio, MLX) do not
implement. Symptoms: template render errors, agentic stalls, dropped payloads,
blank `<think></think>` blocks, and an AST parsing bottleneck that has cost
~80% of throughput. Use froggeric/Qwen-Fixed-Chat-Templates (v22, 2026-08-13
added Qwen 3.8 support) — one drop-in template covers 3.5/3.6/3.8.

Also: the model defaults to `reasoning_effort: xhigh`, which burns enormous
token budgets in agent loops. Set `medium` (or `none`) and cap with
`--reasoning-budget`.

## nanocodex: locked to OpenAI out of the box, unlocked in 100 lines

From the repo: "Nanocodex currently supports the OpenAI `gpt-5.6-sol` family
(`sol` is the default, with `terra` and `luna` selections)" and "it is not a
provider abstraction" / "not a provider portability layer" / "intentionally
narrow: one supported OpenAI coding-model family and the Responses WebSocket
API". `NANOCODEX_MODEL_ID_PREFIX` exists for API-key gateways but "does not
create an alternate-provider or arbitrary-model API".

That reads like a wall. Reading the source, it is not:

- `--api-base-url` / `OPENAI_API_BASE_URL` already exists and already reaches
  the HTTPS Responses path, which builds its endpoint as
  `format!("{}/responses", api_base_url)` with no scheme check.
- `--responses-transport https` already exists and skips the WebSocket
  entirely, so the one genuinely OpenAI-specific transport is opt-out.
- `apply_mode_defaults` overwrites both URLs, but it runs inside `builder()`,
  so setters applied afterwards win.

The only hard block is `Model`, a closed three-variant enum whose `as_str` is
`const fn -> &'static str`. Widening it ripples everywhere, so the patch adds a
`model_id_override` alongside the existing `model_id_prefix` instead: the typed
`Model` still drives prompts, pricing, and compaction, while `wire_model_id()`
substitutes the caller's identifier. Same validation as the prefix already had.

Two smaller things the patch also fixes:

- `CONTEXT_WINDOW_TOKENS` is a hardcoded 272,000 and compaction fires at 90% of
  it. Pointed at a 131k server that never fires in time. Now overridable with
  `NANOCODEX_CONTEXT_WINDOW_TOKENS`.
- `--api-key` had no env binding, and `select_shared_auth` prefers a discovered
  `~/.codex/auth.json` over `OPENAI_API_KEY`. Anyone with Codex CLI installed
  silently lands in ChatGPT auth mode, where the override is rejected. Now bound
  to `NANOCODEX_API_KEY`.

Total: 100 insertions across 7 files. See `patches/0001-local-model-support.patch`.

### The missing half: nobody serves `/v1/responses` locally

llama.cpp has never implemented it (ggml-org/llama.cpp#19138, opened
2026-01-27, still open; PRs #21174 and #19720 open). vLLM does, but a dense 27B
at NVFP4 needs nearly the whole 32GB, and its Responses implementation is
unlikely to match the dialect nanocodex actually sends:

    {model, previous_response_id?, input, tool_choice, parallel_tool_calls,
     reasoning:{mode,effort,summary,context:"all_turns"}, store, stream,
     include:["reasoning.encrypted_content"], prompt_cache_key,
     text:{verbosity}, service_tier?, generate?, client_metadata:{...}}

Note what is *not* there: no top-level `tools` and no `instructions`. Tool
declarations arrive inside `input` as `additional_tools` items, and Code Mode
tools are `custom` type with free-form string input.

The inbound side is far friendlier than it looks. `ServerEvent` has 14 variants
and an `#[serde(other)]` catch-all, and `response.output_item.done` carries the
complete item, so a bridge does not need to stream argument fragments at all —
deltas are pure UX. `qwen-responses-shim/` is the result: ~950 lines of Rust,
three round-trip tests, verified against the real patched binary.

### Verified end to end

    assistant.message {"model_call_index": 1, "text": "Hello from the local Qwen backend."}
    run.completed   exit=0

with `transport: responses_https_sse` in the trace, `tools: ['exec', 'wait']`
reaching the backend, and `model: qwen3.8-27b` on the wire.

### If you would rather not fork

| Harness | Lang | Wire API | Notes |
|---|---|---|---|
| OpenCode | TS | chat completions | Best-documented path with llama.cpp + Qwen3.8. Needs >=16k ctx for its tool loop. |
| Codex CLI | Rust | responses only | Pairs natively with vLLM; needs a LiteLLM bridge for llama.cpp. |
| Forge | Rust | model-agnostic | three-agent split (implement/research/plan), BYOK |
| Goose | Rust | 15+ providers | donated to the Linux Foundation Agentic AI Foundation, Apr 2026 |
| Pi / pi_agent_rust | TS / Rust | 15+ providers | sub-1000-token system prompt — good fit for a local 27B |
| Qwen Code | TS | OpenAI-compatible | Qwen's own fork; native tool-call parsing |
| Aider | Py | many | git-native, tree-sitter repomap |

## Sharp edges

- Build llama.cpp from a full clone. `--depth 1` hides that you are hundreds
  of commits behind; a stale build produces *garbage output*, not an error
  (commit 221f0f6 had a broken CUDA DeltaNet path; ~ece963f fixed it).
- Rebuild weekly. The hybrid attention kernels are new; a current build has
  been worth +10-15% baseline.
- Build static (`-DBUILD_SHARED_LIBS=OFF`) or you will replace `llama-server`
  and keep loading the old `libggml-cuda.so` from `LD_LIBRARY_PATH`. `ldd` it.
- Requirements: `qwen35` hybrid-GDN arch + `nextn` tensors merged 2026-05;
  `--spec-type draft-mtp` merged in PR #22673, July 2026.
- If output is garbage with MTP on, test with MTP off before blaming
  speculative decoding.
- Sampling: thinking mode temp 1.0 / top_p 0.95 / top_k 20 / min_p 0 /
  presence 0. Non-thinking: temp 0.7 / top_p 0.80 / top_k 20 / presence 1.5.
- Give agents >=64K context; 128K is comfortable with this KV cache.
- Multi-GPU later: `--split-mode tensor`, not the default `layer` (+68%).

## Sources

Model / specs
- https://kingy.ai/blog/qwen3-8-27b-specs-benchmarks-local-hardware/
- https://recipes.vllm.ai/Qwen/Qwen3.8-27B
- https://unsloth.ai/docs/models/qwen3.8
- https://www.latent.space/p/ainews-qwen-38-max24t-and-27b-new

Abliterated builds
- https://huggingface.co/hotdogs/Qwen3.8-27B-abliterated
- https://huggingface.co/orcarouter/Qwen3.8-27B-Uncensored-NVFP4
- https://www.orcarouter.ai/blog/qwen-3-8-27b-uncensored-gguf
- https://huggingface.co/huihui-ai/Huihui-Qwen3.8-27B-abliterated

Serving / speed
- https://github.com/sudoingX/qwen38-mtp
- https://github.com/ggml-org/llama.cpp/discussions/27164
- https://www.orcarouter.ai/blog/qwen-3-8-27b-gguf
- https://github.com/MiaAI-Lab/Qwen3.8-27B-NVFP4-RTX-5090
- https://github.com/lna-lab/blackwell-geforce-nvfp4-gemm

Templates / harnesses
- https://huggingface.co/froggeric/Qwen-Fixed-Chat-Templates
- https://github.com/gakonst/nanocodex
- https://gist.github.com/komikndr/b17955e1a80ce6ede9a3115f16216bc5
- https://unsloth.ai/docs/basics/codex
- https://github.com/ggml-org/llama.cpp/issues/19138
- https://github.com/BerriAI/litellm/issues/23716
