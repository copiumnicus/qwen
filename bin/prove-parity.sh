#!/usr/bin/env bash
# Proves qwen-chat and nanocodex present the model with the same capabilities.
#
# Both are pointed at a recording stub backend through the shim, given the same
# prompt, and the chat-completions request each produces is compared. If the
# tool surface or the instructions ever drift apart, this fails loudly.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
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

free_port() {
  python3 -c 'import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()'
}
STUB_PORT="$(free_port)"
SHIM_PORT="$(free_port)"

SHIM_BIN="$REPO_ROOT/qwen-responses-shim/target/release/qwen-responses-shim"
AGENT_BIN="$REPO_ROOT/nanocodex/target/release/nanocodex"
CHAT_BIN="$REPO_ROOT/qwen-chat/target/release/qwen-chat"
for binary in "$SHIM_BIN" "$AGENT_BIN" "$CHAT_BIN"; do
  [ -x "$binary" ] || die "$(basename "$binary") not built. Run ./bin/bootstrap.sh"
done

log "recording backend on :$STUB_PORT, shim on :$SHIM_PORT"
python3 "$REPO_ROOT/bin/stub-backend.py" "$WORK/seen.json" "$STUB_PORT" >"$WORK/stub.log" 2>&1 &
STUB_PID=$!
SHIM_LISTEN="127.0.0.1:$SHIM_PORT" \
SHIM_BACKEND_URL="http://127.0.0.1:$STUB_PORT/v1" \
SHIM_MODEL=qwen3.8-27b \
  "$SHIM_BIN" >"$WORK/shim.log" 2>&1 &
SHIM_PID=$!
for _ in $(seq 1 40); do
  curl -sf --max-time 2 "http://127.0.0.1:$SHIM_PORT/health" >/dev/null 2>&1 && break
  sleep 0.5
done
curl -sf --max-time 2 "http://127.0.0.1:$SHIM_PORT/health" >/dev/null || die "shim never came up"

# Test the policy you actually run with, not a synthetic subset. Without this
# the check silently compared two default configurations and missed, for
# example, the browser provider being wired into one side only.
set -a
# shellcheck disable=SC1091
. "$REPO_ROOT/config/nanocodex.env"
set +a

PROMPT="Say hello."
mkdir -p "$WORK/agent" "$WORK/chat"

log "capturing what nanocodex sends"
(
  cd "$WORK/agent"
  NANOCODEX_API_KEY=local-anything \
  OPENAI_API_BASE_URL="http://127.0.0.1:$SHIM_PORT/v1" \
  NANOCODEX_RESPONSES_TRANSPORT=https \
  NANOCODEX_WEBSOCKET_WARMUP=false \
  NANOCODEX_MODEL_ID=qwen3.8-27b \
  NANOCODEX_ROLLOUTS=false \
    "$AGENT_BIN" run "$PROMPT" >/dev/null 2>&1
) || true
cp "$WORK/seen.json" "$WORK/seen-agent.json"

: > "$WORK/seen.json"
log "capturing what qwen-chat sends"
(
  cd "$WORK/chat"
    "$CHAT_BIN" --api-base "http://127.0.0.1:$SHIM_PORT/v1" \
                --api-key local-anything --model qwen3.8-27b \
                --cwd "$WORK/chat" -p "$PROMPT" >/dev/null 2>&1
) || true
cp "$WORK/seen.json" "$WORK/seen-chat.json"

python3 - "$WORK/seen-agent.json" "$WORK/seen-chat.json" <<'PY'
import json, sys

def first(path):
    with open(path) as handle:
        requests = json.load(handle)
    if not requests:
        raise SystemExit(f"fail no request was recorded from {path}")
    return requests[0]

agent, chat = first(sys.argv[1]), first(sys.argv[2])

def tool_names(request):
    return sorted(tool["function"]["name"] for tool in request.get("tools", []))

def tool_shapes(request):
    return {
        tool["function"]["name"]: json.dumps(tool["function"].get("parameters"), sort_keys=True)
        for tool in request.get("tools", [])
    }

def system_text(request):
    return "\n".join(
        message.get("content") or ""
        for message in request["messages"]
        if message["role"] == "system"
    )

failures = []

a_names, c_names = tool_names(agent), tool_names(chat)
if a_names != c_names:
    failures.append(f"tool names differ:\n  nanocodex {a_names}\n  qwen-chat {c_names}")
else:
    print(f"ok   identical tool surface: {a_names}")

# The `exec` description enumerates the nested Code Mode tools, so comparing
# descriptions is what catches a browser/MCP/subagent surface difference. The
# parameter schemas alone would not.
def descriptions(request):
    return {
        tool["function"]["name"]: tool["function"].get("description", "")
        for tool in request.get("tools", [])
    }

a_desc, c_desc = descriptions(agent), descriptions(chat)
desc_drift = [name for name in a_desc if a_desc[name] != c_desc.get(name)]
if desc_drift:
    for name in desc_drift:
        a_text, c_text = a_desc[name], c_desc.get(name, "")
        at = min((i for i in range(min(len(a_text), len(c_text))) if a_text[i] != c_text[i]),
                 default=min(len(a_text), len(c_text)))
        failures.append(
            f"{name} description differs ({len(a_text)} vs {len(c_text)} chars) at offset {at}:\n"
            f"  nanocodex …{a_text[at:at+110]!r}\n"
            f"  qwen-chat …{c_text[at:at+110]!r}"
        )
else:
    print(f"ok   identical tool descriptions, incl. the nested Code Mode surface")

a_shapes, c_shapes = tool_shapes(agent), tool_shapes(chat)
drifted = [name for name in a_shapes if a_shapes[name] != c_shapes.get(name)]
if drifted:
    failures.append(f"tool schemas differ for: {drifted}")
else:
    print(f"ok   identical tool schemas ({len(a_shapes)} tool(s))")

a_system, c_system = system_text(agent), system_text(chat)
if a_system != c_system:
    a_len, c_len = len(a_system), len(c_system)
    marker = next(
        (i for i in range(min(a_len, c_len)) if a_system[i] != c_system[i]),
        min(a_len, c_len),
    )
    failures.append(
        f"instructions differ ({a_len} vs {c_len} chars), first at offset {marker}:\n"
        f"  nanocodex …{a_system[marker:marker+90]!r}\n"
        f"  qwen-chat …{c_system[marker:marker+90]!r}"
    )
else:
    print(f"ok   identical instructions ({len(a_system)} chars)")

if agent.get("model") != chat.get("model"):
    failures.append(f"model differs: {agent.get('model')} vs {chat.get('model')}")
else:
    print(f"ok   identical wire model: {agent.get('model')}")

if failures:
    print()
    for failure in failures:
        print("fail " + failure)
    raise SystemExit(1)
PY

printf '\n\033[1;32mparity holds\033[0m — qwen-chat presents the model exactly what nanocodex does.\n'
