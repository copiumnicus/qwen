#!/usr/bin/env bash
# Qwen3.8-27B (abliterated) on a single RTX 5090 32GB via llama.cpp
# Expect ~130-155 tok/s decode with MTP on. Verified-community numbers, Aug 2026.
set -euo pipefail

LLAMA_SERVER="${LLAMA_SERVER:-$HOME/src/llama.cpp/build/bin/llama-server}"
MODEL_DIR="${MODEL_DIR:-$HOME/models/qwen3.8-27b-uncensored}"
MODEL="${MODEL:-$MODEL_DIR/Qwen3.8-27B-Uncensored-Q5_K_M.gguf}"
MMPROJ="${MMPROJ:-$MODEL_DIR/mmproj-Qwen3.8-27B-Uncensored-f16.gguf}"          # optional, vision
TEMPLATE="${TEMPLATE:-$MODEL_DIR/qwen3.8-fixed.jinja}"   # froggeric fixed template

exec "$LLAMA_SERVER" \
  --model "$MODEL" \
  --alias qwen3.8-27b \
  --host 127.0.0.1 --port 8001 \
  --n-gpu-layers 99 \
  --ctx-size 131072 \
  --flash-attn on \
  --kv-unified \
  --cache-type-k q8_0 --cache-type-v q8_0 \
  --no-context-shift \
  --cache-ram 16384 \
  --parallel 1 \
  --spec-type draft-mtp --spec-draft-n-max 2 \
  --jinja \
  --chat-template-file "$TEMPLATE" \
  --chat-template-kwargs '{"reasoning_effort":"medium"}' \
  --reasoning-budget 4096 \
  --temp 1.0 --top-p 0.95 --top-k 20 --min-p 0.0 \
  --presence-penalty 0.0 --repeat-penalty 1.0 \
  --mmproj "$MMPROJ" \
  --metrics

# Sampling above = Qwen "thinking mode" preset (reasoning is on).
# If you run with {"reasoning_effort":"none"}, switch to the instruct preset:
#   --temp 0.7 --top-p 0.80 --top-k 20 --min-p 0.0 --presence-penalty 1.5
