#!/usr/bin/env bash
# Qwen3.8-27B-Uncensored-NVFP4 on a single RTX 5090 32GB via vLLM.
# Tighter on VRAM than llama.cpp (~23-25GB weights) but serves /v1/responses
# natively, which is what Codex-family CLIs require. ~160 tok/s with MTP-2.
set -euo pipefail

MODEL_DIR="${MODEL_DIR:-$HOME/models/Qwen3.8-27B-Uncensored-NVFP4}"
PORT="${PORT:-8000}"

exec docker run --rm -it --gpus all --ipc=host --shm-size=8g \
  -v "$MODEL_DIR":/model:ro \
  -p "$PORT":8000 \
  -e PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True \
  -e VLLM_USE_FLASHINFER_SAMPLER=0 \
  vllm/vllm-openai:v0.27.1 \
    --model /model \
    --served-model-name qwen3.8-27b \
    --trust-remote-code \
    --max-model-len 131072 \
    --max-num-seqs 1 \
    --gpu-memory-utilization 0.95 \
    --kv-cache-dtype fp8 \
    --enforce-eager \
    --speculative-config '{"method":"mtp","num_speculative_tokens":2}' \
    --reasoning-parser qwen3 \
    --enable-auto-tool-choice --tool-call-parser qwen3_coder

# --enforce-eager is the documented single-5090 workaround (CUDA-graph capture OOMs).
# Drop --max-model-len to 65536 if you want more KV headroom / batch room.
