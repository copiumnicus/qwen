#!/usr/bin/env bash
# Everything on one box: backend, shim, agent.
#
# The layout in deploy/ assumes the agent is on a laptop and the GPU is
# elsewhere. On the 5090 itself that indirection is just in the way, so this
# brings the whole stack up on loopback and hands you the agent.
#
#   ./bin/run-local.sh                     interactive TUI
#   ./bin/run-local.sh run "fix the bug"   one headless turn
#   ./bin/run-local.sh --chat              plain chat with the model, no agent
#   ./bin/run-local.sh --chat -p "hi"      one-shot chat
#   ./bin/run-local.sh --serve             host backend + shim for other machines
#   ./bin/run-local.sh --stop              stop the background services
#
# Both services are left running between invocations on purpose: loading 18GB
# of weights takes far longer than the prompt you are about to type.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RUN_DIR="${XDG_RUNTIME_DIR:-/tmp}/qwen-nanocodex"
BACKEND_PORT=8001
SHIM_PORT=8787

# llama-server binds one address. When SERVE_HOST moves it off loopback, the
# shim has to follow or it keeps dialling 127.0.0.1 and finds nothing.
BACKEND_HOST="${SERVE_HOST:-127.0.0.1}"
if [ "$BACKEND_HOST" = "tailscale" ]; then
  BACKEND_HOST="$(tailscale ip -4 2>/dev/null | head -1)" || true
fi
[ -n "$BACKEND_HOST" ] || BACKEND_HOST=127.0.0.1
SHIM_HOST="$BACKEND_HOST"

log()  { printf '\033[1;34m==>\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

mkdir -p "$RUN_DIR"

# Both services follow SERVE_HOST, so probe each on the address it bound to.
healthy() {
  local host="$BACKEND_HOST"
  [ "$1" = "$SHIM_PORT" ] && host="$SHIM_HOST"
  curl -sf --max-time 2 "http://$host:$1/health" >/dev/null 2>&1
}

# Kill by resolved executable, read out of /proc.
#
# The two obvious approaches are both wrong here. `pkill -x qwen-responses-shim`
# never matches: Linux truncates the comm field to 15 characters and that name
# is 20, so it silently kills nothing. `pkill -f <path>` matches too much — any
# shell whose command line merely mentions the path, including this script and
# whatever invoked it. Comparing /proc/<pid>/exe is exact either way, and it
# also catches services someone started by hand outside this script.
kill_by_exe() {
  local target="$1" found=0 pid exe
  for entry in /proc/[0-9]*; do
    pid="${entry#/proc/}"
    exe="$(readlink "$entry/exe" 2>/dev/null)" || continue
    # A rebuilt binary leaves the old process pointing at a deleted inode, and
    # the kernel appends " (deleted)" to the link. Without this, --stop silently
    # fails to stop anything you rebuilt since starting it.
    exe="${exe% (deleted)}"
    [ "$exe" = "$target" ] || continue
    kill "$pid" 2>/dev/null || continue
    found=1
    for _ in $(seq 1 40); do kill -0 "$pid" 2>/dev/null || break; sleep 0.25; done
    kill -0 "$pid" 2>/dev/null && kill -9 "$pid" 2>/dev/null || true
  done
  return $(( 1 - found ))
}

stop_all() {
  log "stopping the shim and the backend"
  kill_by_exe "$SHIM_BIN"   && log "shim stopped"    || log "no shim was running"
  kill_by_exe "$LLAMA_BIN"  && log "backend stopped" || log "no backend was running"
  exit 0
}

SHIM_BIN="$REPO_ROOT/qwen-responses-shim/target/release/qwen-responses-shim"
CHAT_BIN="$REPO_ROOT/qwen-chat/target/release/qwen-chat"
AGENT_BIN="$REPO_ROOT/nanocodex/target/release/nanocodex"
# Same default as bin/serve-llamacpp.sh, and honours the same override.
LLAMA_BIN="${LLAMA_SERVER:-$HOME/src/llama.cpp/build/bin/llama-server}"

[ "${1:-}" = "--stop" ] && stop_all

# Serve mode: bring up the backend and the shim, then get out of the way. No
# agent runs here; other machines point their nanocodex or qwen-chat at us.
SERVE_ONLY=0
[ "${1:-}" = "--serve" ] && { SERVE_ONLY=1; shift; }

# Chat mode drives the real agent, so it needs the shim exactly like the TUI
# does. `--chat --plain` is the exception: that one bypasses the agent and talks
# to llama.cpp directly, so the shim would be a pointless hop.
CHAT_MODE=0
CHAT_PLAIN=0
if [ "${1:-}" = "--chat" ]; then
  CHAT_MODE=1
  shift
  [ -x "$CHAT_BIN" ] || die "qwen-chat not built. Run ./bin/bootstrap.sh"
  for argument in "$@"; do
    [ "$argument" = "--plain" ] && CHAT_PLAIN=1
  done
fi

[ -x "$SHIM_BIN" ]  || die "shim not built. Run ./bin/bootstrap.sh"
[ -x "$AGENT_BIN" ] || die "nanocodex not built. Run ./bin/bootstrap.sh"

# Watches the pid we actually launched, so a crash is reported as a crash
# instead of running out the clock.
wait_healthy() {
  local port="$1" what="$2" logfile="$3" pid="$4" tries="$5"
  for _ in $(seq 1 "$tries"); do
    healthy "$port" && return 0
    kill -0 "$pid" 2>/dev/null || { tail -20 "$logfile" >&2; die "$what died on startup; full log at $logfile"; }
    sleep 1
  done
  tail -20 "$logfile" >&2
  die "$what never became healthy; full log at $logfile"
}

if healthy "$BACKEND_PORT"; then
  log "backend already up on :$BACKEND_PORT"
else
  log "starting llama.cpp on $BACKEND_HOST:$BACKEND_PORT (loading weights takes a moment)"
  nohup "$REPO_ROOT/bin/serve-llamacpp.sh" >"$RUN_DIR/llama-server.log" 2>&1 &
  # serve-llamacpp.sh execs llama-server, so this pid is the server itself.
  wait_healthy "$BACKEND_PORT" "the backend" "$RUN_DIR/llama-server.log" "$!" 600
  log "backend ready"
fi

if [ "$CHAT_MODE" = 1 ] && [ "$CHAT_PLAIN" = 1 ]; then
  log "plain chat: bare model on :$BACKEND_PORT, no agent"
  exec "$CHAT_BIN" --api-base "http://$BACKEND_HOST:$BACKEND_PORT/v1" \
       --model "${MODEL_ALIAS:-qwen3.8-27b}" "$@"
fi

if healthy "$SHIM_PORT"; then
  log "shim already up on :$SHIM_PORT"
else
  log "starting the shim on $SHIM_HOST:$SHIM_PORT"
  SHIM_LISTEN="$SHIM_HOST:$SHIM_PORT" \
  SHIM_BACKEND_URL="http://$BACKEND_HOST:$BACKEND_PORT/v1" \
  SHIM_MODEL="${MODEL_ALIAS:-qwen3.8-27b}" \
  RUST_LOG="${RUST_LOG:-qwen_responses_shim=info}" \
    nohup "$SHIM_BIN" >"$RUN_DIR/shim.log" 2>&1 &
  wait_healthy "$SHIM_PORT" "the shim" "$RUN_DIR/shim.log" "$!" 30
  log "shim ready"
fi

# NANOCODEX_API_KEY, not OPENAI_API_KEY: a discovered ~/.codex/auth.json
# outranks the latter and silently lands you in ChatGPT auth, where the
# model-ID override is rejected. See CLAUDE.md.
# Source the policy BEFORE any exec. qwen-chat honours the same NANOCODEX_*
# variables as the CLI, and launching it first meant it silently missed them.
set -a
# shellcheck disable=SC1091
. "$REPO_ROOT/config/nanocodex.env"
set +a

if [ "$SERVE_ONLY" = 1 ]; then
  printf '\n\033[1;32mserving\033[0m — point other machines at this box:\n\n'
  name="$(tailscale status --json 2>/dev/null \
          | python3 -c 'import json,sys; print(json.load(sys.stdin)["Self"]["DNSName"].rstrip("."))' \
          2>/dev/null)" || true
  [ -n "${name:-}" ] || name="$SHIM_HOST"
  printf '  nanocodex / TUI:  export OPENAI_API_BASE_URL=http://%s:%s/v1\n' "$name" "$SHIM_PORT"
  printf '  qwen-chat:        export QWEN_CHAT_API_BASE=http://%s:%s/v1\n' "$name" "$SHIM_PORT"
  printf '  raw chat API:     http://%s:%s/v1\n\n' "$name" "$BACKEND_PORT"
  printf '  logs: %s   stop: ./bin/run-local.sh --stop\n\n' "$RUN_DIR"
  exit 0
fi

if [ "$CHAT_MODE" = 1 ]; then
  log "agent chat: the real nanocodex loop, via the shim on :$SHIM_PORT"
  exec "$CHAT_BIN" --api-base "http://$SHIM_HOST:$SHIM_PORT/v1" \
       --model "${MODEL_ALIAS:-qwen3.8-27b}" "$@"
fi

log "logs: $RUN_DIR/{llama-server,shim}.log   stop: ./bin/run-local.sh --stop"
exec "$AGENT_BIN" "$@"
