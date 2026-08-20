#!/usr/bin/env bash
# Drives the whole chain with a fake backend, so the plumbing can be verified
# on any machine. Proves: nanocodex speaks to the shim, the shim reshapes the
# request into chat completions, and the reply comes back as an agent message.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"

# Ask the OS for free ports rather than hardcoding them. The fixed 8787 used to
# collide with a live stack from bin/run-local.sh, and the failure was nasty:
# the health probe was answered by the *real* shim, so the selftest quietly ran
# against the GPU instead of the stub it is supposed to be proving.
free_port() {
  python3 -c 'import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()'
}
STUB_PORT="$(free_port)"
SHIM_PORT="$(free_port)"
CANARY="Hello from the local Qwen backend."
STUB_PID=""
SHIM_PID=""

log()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
pass() { printf '\033[1;32mok\033[0m   %s\n' "$*"; }
die()  { printf '\033[1;31mfail\033[0m %s\n' "$*" >&2; exit 1; }

cleanup() {
  [ -n "$STUB_PID" ] && kill "$STUB_PID" 2>/dev/null || true
  [ -n "$SHIM_PID" ] && kill "$SHIM_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT

SHIM_BIN="$REPO_ROOT/qwen-responses-shim/target/release/qwen-responses-shim"
AGENT_BIN="$REPO_ROOT/nanocodex/target/release/nanocodex"
[ -x "$SHIM_BIN" ]  || die "shim not built. Run ./bin/bootstrap.sh"
[ -x "$AGENT_BIN" ] || die "nanocodex not built. Run ./bin/bootstrap.sh"

log "starting the fake backend on :$STUB_PORT"
python3 "$REPO_ROOT/bin/stub-backend.py" "$WORK/seen.json" "$STUB_PORT" >"$WORK/stub.log" 2>&1 &
STUB_PID=$!

log "starting the shim on :$SHIM_PORT"
SHIM_LISTEN="127.0.0.1:$SHIM_PORT" \
SHIM_BACKEND_URL="http://127.0.0.1:$STUB_PORT/v1" \
SHIM_MODEL=qwen3.8-27b \
RUST_LOG=qwen_responses_shim=debug \
  "$SHIM_BIN" >"$WORK/shim.log" 2>&1 &
SHIM_PID=$!

for _ in $(seq 1 20); do
  sleep 0.5
  curl -sf --max-time 2 "http://127.0.0.1:$SHIM_PORT/health" >/dev/null 2>&1 && break
done
curl -sf --max-time 2 "http://127.0.0.1:$SHIM_PORT/health" >/dev/null \
  || die "shim never became healthy; see $WORK/shim.log"
pass "shim is healthy"

log "running one nanocodex turn through it"
mkdir -p "$WORK/agent"
(
  cd "$WORK/agent"
  NANOCODEX_API_KEY=local-anything \
  OPENAI_API_BASE_URL="http://127.0.0.1:$SHIM_PORT/v1" \
  NANOCODEX_RESPONSES_TRANSPORT=https \
  NANOCODEX_WEBSOCKET_WARMUP=false \
  NANOCODEX_MODEL_ID=qwen3.8-27b \
  NANOCODEX_CONTEXT_WINDOW_TOKENS=131072 \
  NANOCODEX_WEB_SEARCH=false \
  NANOCODEX_IMAGE_GENERATION=false \
  NANOCODEX_SUBAGENTS=false \
  NANOCODEX_ROLLOUTS=false \
    "$AGENT_BIN" run "say hello" >"$WORK/run.jsonl" 2>"$WORK/run.log"
) || die "nanocodex exited non-zero; see $WORK/run.log"

grep -q "$CANARY" "$WORK/run.jsonl" \
  || die "the agent never surfaced the backend's reply; see $WORK/run.jsonl"
pass "agent received: $CANARY"

grep -q '"transport":"responses_https_sse"' "$WORK/run.jsonl" \
  || die "the HTTPS Responses transport was not used"
pass "transport was responses_https_sse (no WebSocket probe)"

python3 - "$WORK/seen.json" <<'PY' || die "the backend did not receive a well-formed chat request"
import json, sys
requests = json.load(open(sys.argv[1]))
assert requests, "the backend was never called"
last = requests[-1]
assert last["model"] == "qwen3.8-27b", f"wrong model on the wire: {last['model']}"
roles = [message["role"] for message in last["messages"]]
assert "user" in roles, f"no user message reached the backend: {roles}"
names = [tool["function"]["name"] for tool in last.get("tools", [])]
assert "exec" in names, f"Code Mode tool was not translated: {names}"
print(f"ok   backend saw model={last['model']} roles={roles} tools={names}")
PY

printf '\n\033[1;32mselftest passed\033[0m — the fork, the shim, and the agent loop all work.\n'
