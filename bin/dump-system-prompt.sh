#!/usr/bin/env bash
# Captures the exact system prompt the agent sends, straight off the wire.
#
# Not reconstructed from source: this runs a real turn against a recording
# backend and prints what the model actually received.
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
STUB_PID=""; SHIM_PID=""
cleanup() {
  [ -n "$STUB_PID" ] && kill "$STUB_PID" 2>/dev/null || true
  [ -n "$SHIM_PID" ] && kill "$SHIM_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap cleanup EXIT
free_port() { python3 -c 'import socket
s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()'; }
STUB_PORT="$(free_port)"; SHIM_PORT="$(free_port)"

python3 "$REPO_ROOT/bin/stub-backend.py" "$WORK/seen.json" "$STUB_PORT" >/dev/null 2>&1 &
STUB_PID=$!
SHIM_LISTEN="127.0.0.1:$SHIM_PORT" SHIM_BACKEND_URL="http://127.0.0.1:$STUB_PORT/v1" \
SHIM_MODEL=qwen3.8-27b "$REPO_ROOT/qwen-responses-shim/target/release/qwen-responses-shim" >/dev/null 2>&1 &
SHIM_PID=$!
for _ in $(seq 1 40); do
  curl -sf --max-time 2 "http://127.0.0.1:$SHIM_PORT/health" >/dev/null 2>&1 && break; sleep 0.5
done

mkdir -p "$WORK/ws"
( cd "$WORK/ws"
  NANOCODEX_API_KEY=local-anything \
  OPENAI_API_BASE_URL="http://127.0.0.1:$SHIM_PORT/v1" \
  NANOCODEX_RESPONSES_TRANSPORT=https NANOCODEX_WEBSOCKET_WARMUP=false \
  NANOCODEX_MODEL_ID=qwen3.8-27b NANOCODEX_ROLLOUTS=false \
    "$REPO_ROOT/nanocodex/target/release/nanocodex" run "hello" >/dev/null 2>&1
) || true

python3 - "$WORK/seen.json" "${1:-}" <<'PY'
import json, sys
requests = json.load(open(sys.argv[1]))
if not requests:
    raise SystemExit("no request captured")
request = requests[0]
system = "\n\n----- next system message -----\n\n".join(
    message.get("content") or ""
    for message in request["messages"] if message["role"] == "system"
)
target = sys.argv[2] if len(sys.argv) > 2 and sys.argv[2] else ""
if target:
    with open(target, "w") as handle:
        handle.write(system)
    print(f"wrote {len(system)} chars to {target}")
else:
    print(system)
print(f"\n----- tool definitions the model also sees -----", file=sys.stderr)
for tool in request.get("tools", []):
    function = tool["function"]
    print(f"\n### {function['name']}\n{function.get('description','')}", file=sys.stderr)
    print(f"\nparameters: {json.dumps(function.get('parameters'), indent=2)}", file=sys.stderr)
PY
