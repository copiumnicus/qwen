#!/usr/bin/env bash
# Proves that prompts/system.md is the prompt both agents actually send.
#
# Static reading is not proof: a stale binary, an overriding --instructions, or
# a prompt assembled somewhere else would all look identical in the source. This
# stamps a canary into the file, rebuilds, captures a real request from the
# nanocodex CLI and from qwen-chat, checks the canary arrived, and reverts.
#
# Run it before trusting an edit to the system prompt.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROMPT="$REPO_ROOT/nanocodex/crates/nanocodex-oai-api/prompts/system.md"
CANARY="CANARY-$$-PROMPT-PROVENANCE"
WORK="$(mktemp -d)"
BACKUP="$WORK/system.md.pristine"
STUB_PID=""; SHIM_PID=""

log()  { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
pass() { printf '\033[1;32mok\033[0m   %s\n' "$*"; }
die()  { printf '\033[1;31mfail\033[0m %s\n' "$*" >&2; exit 1; }

restore() {
  [ -f "$BACKUP" ] && cp "$BACKUP" "$PROMPT"
  [ -n "$STUB_PID" ] && kill "$STUB_PID" 2>/dev/null || true
  [ -n "$SHIM_PID" ] && kill "$SHIM_PID" 2>/dev/null || true
  rm -rf "$WORK"
}
trap restore EXIT

# Same trap bin/bootstrap.sh guards: a Homebrew or distro rustc ahead of
# rustup's shims fails the rebuild halfway through, after the canary is already
# written. The trap restores the file, but fail early instead.
have="$(rustc --version 2>/dev/null | awk '{print $2}')" || true
case "$have" in
  1.9[7-9]*|1.[0-9][0-9][0-9]*|2.*) ;;
  *) die "rustc $have is too old (need 1.97+): $(command -v rustc)
     export PATH=\"\$HOME/.cargo/bin:\$PATH\" && rustup update stable" ;;
esac

free_port() { python3 -c 'import socket
s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1]); s.close()'; }

cp "$PROMPT" "$BACKUP"
printf '\n%s\n' "$CANARY" >> "$PROMPT"
log "stamped a canary into $(basename "$PROMPT"); rebuilding both binaries"
cargo build --release --quiet --manifest-path "$REPO_ROOT/nanocodex/Cargo.toml" \
  -p nanocodex-bin --bin nanocodex
cargo build --release --quiet --manifest-path "$REPO_ROOT/qwen-chat/Cargo.toml"

STUB_PORT="$(free_port)"; SHIM_PORT="$(free_port)"
python3 "$REPO_ROOT/bin/stub-backend.py" "$WORK/seen.json" "$STUB_PORT" >/dev/null 2>&1 &
STUB_PID=$!
SHIM_LISTEN="127.0.0.1:$SHIM_PORT" SHIM_BACKEND_URL="http://127.0.0.1:$STUB_PORT/v1" \
SHIM_MODEL=qwen3.8-27b "$REPO_ROOT/qwen-responses-shim/target/release/qwen-responses-shim" \
  >/dev/null 2>&1 &
SHIM_PID=$!
for _ in $(seq 1 40); do
  curl -sf --max-time 2 "http://127.0.0.1:$SHIM_PORT/health" >/dev/null 2>&1 && break; sleep 0.5
done

set -a
# shellcheck disable=SC1091
. "$REPO_ROOT/config/nanocodex.env"
set +a
mkdir -p "$WORK/agent" "$WORK/chat"

check() {
  python3 - "$WORK/seen.json" "$CANARY" "$1" <<'PY'
import json, sys
requests = json.load(open(sys.argv[1]))
if not requests:
    raise SystemExit(f"fail no request captured from {sys.argv[3]}")
system = "\n".join(
    message.get("content") or ""
    for message in requests[0]["messages"] if message["role"] == "system"
)
if sys.argv[2] not in system:
    raise SystemExit(
        f"fail {sys.argv[3]} did NOT send the canary — prompts/system.md is not "
        f"its prompt source ({len(system)} chars of instructions)"
    )
print(f"ok   {sys.argv[3]} sent the canary ({len(system)} chars of instructions)")
PY
}

( cd "$WORK/agent"
  OPENAI_API_BASE_URL="http://127.0.0.1:$SHIM_PORT/v1" NANOCODEX_ROLLOUTS=false \
    "$REPO_ROOT/nanocodex/target/release/nanocodex" run hi >/dev/null 2>&1 ) || true
check "nanocodex CLI (run, and the TUI shares AgentArgs::configure)"

: > "$WORK/seen.json"
( cd "$WORK/chat"
  "$REPO_ROOT/qwen-chat/target/release/qwen-chat" --api-base "http://127.0.0.1:$SHIM_PORT/v1" \
    --cwd "$WORK/chat" -p hi >/dev/null 2>&1 ) || true
check "qwen-chat (library path)"

log "reverting the canary and rebuilding"
cp "$BACKUP" "$PROMPT"
cargo build --release --quiet --manifest-path "$REPO_ROOT/nanocodex/Cargo.toml" \
  -p nanocodex-bin --bin nanocodex
cargo build --release --quiet --manifest-path "$REPO_ROOT/qwen-chat/Cargo.toml"

printf '\n\033[1;32mprompt source confirmed\033[0m — editing prompts/system.md changes what both agents send.\n'
