#!/usr/bin/env bash
# Qwen3.8-27B (abliterated) on a single RTX 5090 32GB via llama.cpp
#
# Measured on this box (build 10540, commit 07822bddf): see RESEARCH.md.
set -euo pipefail

LLAMA_SERVER="${LLAMA_SERVER:-$HOME/src/llama.cpp/build/bin/llama-server}"
MODEL_DIR="${MODEL_DIR:-$HOME/models/qwen3.8-27b-uncensored}"
MODEL="${MODEL:-$MODEL_DIR/Qwen3.8-27B-Uncensored-OrcaRouter-Q5_K_M.gguf}"
MMPROJ="${MMPROJ:-$MODEL_DIR/mmproj-Qwen3.8-27B-Uncensored-OrcaRouter-F16.gguf}"  # optional, vision
TEMPLATE="${TEMPLATE:-$MODEL_DIR/qwen3.8-fixed.jinja}"   # froggeric fixed template
CTX_SIZE="${CTX_SIZE:-131072}"

# Loopback by default. To reach this backend from another machine, bind to the
# tailnet address rather than 0.0.0.0: llama-server has no authentication, so
# 0.0.0.0 hands anyone on the network an unauthenticated inference endpoint that
# can also drive a GPU to saturation.
#
#   SERVE_HOST=tailscale ./bin/serve-llamacpp.sh    bind the tailnet IP
#   SERVE_HOST=10.x.y.z  ./bin/serve-llamacpp.sh    bind an explicit address
SERVE_HOST="${SERVE_HOST:-127.0.0.1}"
if [ "$SERVE_HOST" = "tailscale" ]; then
  SERVE_HOST="$(tailscale ip -4 2>/dev/null | head -1)" || true
  [ -n "$SERVE_HOST" ] || {
    printf '\033[1;31merror:\033[0m no tailscale IPv4 address.\n' >&2
    printf '       Run `sudo tailscale up` first; the daemon is installed but logged out.\n' >&2
    exit 1
  }
fi

# The vision tower is optional and unused by the agent loop. Mounting a missing
# file aborts startup, so only pass --mmproj when the projector is really there.
vision=()
if [ -f "$MMPROJ" ]; then
  vision=(--mmproj "$MMPROJ")
else
  vision=(--no-mmproj)
fi

exec "$LLAMA_SERVER" \
  --model "$MODEL" \
  --alias qwen3.8-27b \
  --host "$SERVE_HOST" --port 8001 \
  --n-gpu-layers 99 \
  --ctx-size "$CTX_SIZE" \
  --flash-attn on \
  --kv-unified \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --no-context-shift \
  --cache-ram 16384 \
  --parallel 1 \
  --spec-type draft-mtp --spec-draft-n-max 6 \
  --jinja \
  --chat-template-file "$TEMPLATE" \
  --chat-template-kwargs '{"reasoning_effort":"xhigh"}' \
  --reasoning-format deepseek \
  --reasoning-budget 16384 \
  --temp 1.0 --top-p 0.95 --top-k 20 --min-p 0.0 \
  --presence-penalty 0.0 --repeat-penalty 1.0 \
  "${vision[@]}" \
  --metrics

# --spec-draft-n-max 6 was measured on this box, not guessed. Greedy decode,
# fixed seeds, 5 samples each (spread under 1%):
#   off 68.7 | n=2 98.9 | n=3 109.9 | n=4 93.3 | n=6 145.7 | n=8 127.1 tok/s
# The curve is not monotonic -- the n=4 dip reproduced across every sample --
# so tune by measuring, not by interpolating. Re-measure after a llama.cpp
# bump: this is a kernel-shape effect and it moves.
#
# --reasoning-budget 16384 is measured, not chosen for roundness. This model
# does not stop thinking on its own: with the budget at -1 it produced 20k
# (medium) and 30k+ (xhigh) reasoning tokens and *never emitted an answer*. The
# budget is what forces closure. At 4096 it truncated so early that xhigh and
# medium became indistinguishable on hard problems. At 16384, xhigh fills the
# budget and then answers. Raise it only with the same test in hand.
#
# --reasoning-format deepseek is load-bearing, not cosmetic: it routes <think>
# into `reasoning_content`, which is the field the shim maps to
# response.reasoning_text.delta. Left on `auto`, thinking can land in `content`
# instead, where it leaks into the transcript and stalls tool calls mid-stream.
#
# Sampling above = Qwen "thinking mode" preset (reasoning is on).
# If you run with {"reasoning_effort":"none"}, switch to the instruct preset:
#   --temp 0.7 --top-p 0.80 --top-k 20 --min-p 0.0 --presence-penalty 1.5
