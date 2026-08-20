# Deploying the Qwen backend on the 5090 box

Two containers: `llama` serves Qwen3.8-27B abliterated over chat completions,
`shim` puts a Responses API in front of it because that is the only dialect
Nanocodex speaks. Both bind to loopback; Tailscale carries them off the box.

## 1. Stage the model (on the GPU box)

`orcarouter/Qwen3.8-27B-Uncensored-GGUF` is gated and needs a logged-in HF
token. The ungated mirror below carries the same OrcaRouter weights pinned to
source revision `21411e35`, so it needs no account at all — and it is the one
this repo has actually been run against. Plain `curl`, no `hf` CLI:

    MODEL_DIR=/srv/models/qwen3.8-27b-uncensored
    mkdir -p "$MODEL_DIR"
    BASE=https://huggingface.co/chimingw/Qwen3.8-27B-Uncensored-OrcaRouter-GGUF/resolve/main

    curl -L -C - --retry 5 -o "$MODEL_DIR/Qwen3.8-27B-Uncensored-OrcaRouter-Q5_K_M.gguf" \
      "$BASE/Qwen3.8-27B-Uncensored-OrcaRouter-Q5_K_M.gguf"       # 18.2GiB

    # Verify it. The repo publishes SHA256SUMS.txt; this is the Q5_K_M line.
    cd "$MODEL_DIR" && echo "0e42ef33bcf9974730119fa59ff6b065fdd52080a664728afa0902cb358a301b  Qwen3.8-27B-Uncensored-OrcaRouter-Q5_K_M.gguf" | sha256sum -c -

    # The official Qwen template breaks tool calling in llama.cpp's C++ Jinja.
    curl -L -o "$MODEL_DIR/qwen3.8-fixed.jinja" \
      https://huggingface.co/froggeric/Qwen-Fixed-Chat-Templates/resolve/main/chat_template.jinja

The MTP speculative head is embedded in that GGUF (`blk.64.nextn.*`), so there
is no separate draft model to fetch. The vision projector is a separate
`AUX/mmproj-...-F16.gguf` in the same repo; it is not downloaded here and the
agent loop does not use it.

## 2. Bring the stack up

    cp .env.example .env        # point MODEL_DIR at the directory above
    docker compose up -d --build
    curl -s localhost:8787/health

The `llama` healthcheck allows three minutes for the first load; `shim` waits
for it, so `docker compose up` returning means the model is resident.

## 3. Publish it on the tailnet

`tailscale serve` terminates TLS with a real MagicDNS certificate, so nothing
listens on a public interface and Nanocodex talks HTTPS:

    tailscale serve --bg --https=443 http://127.0.0.1:8787

Check the hostname it printed, then from any other tailnet machine:

    curl https://<host>.<tailnet>.ts.net/health

To take it down again: `tailscale serve --https=443 off`.

## 4. Point Nanocodex at it (on your laptop)

Build the fork once:

    cd ../nanocodex && cargo build --release -p nanocodex-bin --bin nanocodex

Then run it against the tailnet endpoint:

    export NANOCODEX_API_KEY=local-anything       # the shim ignores the value
    export OPENAI_API_BASE_URL=https://<host>.<tailnet>.ts.net/v1
    export NANOCODEX_RESPONSES_TRANSPORT=https
    export NANOCODEX_MODEL_ID=qwen3.8-27b
    export NANOCODEX_CONTEXT_WINDOW_TOKENS=131072
    export NANOCODEX_WEB_SEARCH=false

    ./nanocodex/target/release/nanocodex

All four of the first variables are load-bearing:

- `NANOCODEX_RESPONSES_TRANSPORT=https` skips the Responses WebSocket, which
  neither llama.cpp nor the shim implements.
- `NANOCODEX_MODEL_ID` is the fork's addition. Without it Nanocodex sends
  `gpt-5.6-sol` and llama.cpp rejects the model name.
- `NANOCODEX_CONTEXT_WINDOW_TOKENS` must match `CTX_SIZE`. Stock Nanocodex
  compacts at 90% of 272k, which is well past what the server will accept.
- `NANOCODEX_API_KEY` must be set to something, and it must be this variable
  rather than `OPENAI_API_KEY`: a discovered `~/.codex/auth.json` outranks
  `OPENAI_API_KEY`, and the model-ID override is only permitted under API-key
  auth. The fork binds this variable to the explicit `--api-key` flag, which
  beats the credential file.

## Which knobs to turn when it is slow

| Symptom | Change |
|---|---|
| Under ~60 tok/s | Confirm `--spec-type draft-mtp` took effect; check nothing spilled to host RAM |
| Prompt processing drags | Raise `-ub`/`-b`; keep `--parallel 1` |
| OOM at load | Drop `CTX_SIZE` to 65536, or `MODEL_FILE` to `Q4_K_M` |
| Tool calls never fire | The chat template is wrong — confirm `qwen3.8-fixed.jinja` is mounted |
| Agent stalls mid-task | Context ran out: `CTX_SIZE` and `NANOCODEX_CONTEXT_WINDOW_TOKENS` disagree |
| `llama` never turns healthy but answers curl from the host | The image has no `curl`; change `shim`'s `depends_on` to `condition: service_started` |
