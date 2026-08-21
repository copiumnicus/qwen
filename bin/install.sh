#!/usr/bin/env bash
# Installs `qwen-chat` and `nanocodex` into ~/.cargo/bin.
#
# Run this on whatever machine you want to drive the agent from. It does not
# need a GPU: the backend can live on another host, reached over the tailnet.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

[ -f "$REPO_ROOT/nanocodex/Cargo.toml" ] || die "nanocodex/ is missing; incomplete checkout"

have="$(rustc --version 2>/dev/null | awk '{print $2}')" || true
[ -n "$have" ] || die "no rustc on PATH. Install Rust: https://rustup.rs"
case "$have" in
  1.9[7-9]*|1.[0-9][0-9][0-9]*|2.*) ;;
  *) die "rustc $have is too old (need 1.97+): $(command -v rustc)
     export PATH=\"\$HOME/.cargo/bin:\$PATH\" && rustup update stable" ;;
esac
log "rustc $have"

# --locked is not optional. Without it cargo re-resolves and picks a newer
# `imago`, which fails to compile inside libkrun, pulled in by the browser
# crate. The committed lockfiles pin the version that builds.
log "installing qwen-chat (links the vendored agent; first build takes a few minutes)"
cargo install --locked --path "$REPO_ROOT/qwen-chat"

log "installing nanocodex"
cargo install --locked --path "$REPO_ROOT/nanocodex/bin/nanocodex"

BIN_DIR="${CARGO_INSTALL_ROOT:-$HOME/.cargo}/bin"
case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *) printf '\n\033[1;33mnote:\033[0m %s is not on your PATH. Add:\n      export PATH="%s:$PATH"\n' \
       "$BIN_DIR" "$BIN_DIR" ;;
esac

cat <<'DONE'

Installed: qwen-chat, nanocodex

Point them at a backend. Locally, that is llama.cpp on this box:

    qwen-chat

Against a backend on another machine, set the base URL once:

    export QWEN_CHAT_API_BASE=http://<host>:8001/v1
    qwen-chat

The agent CLI needs a little more, because its defaults target OpenAI:

    export NANOCODEX_API_KEY=local-anything
    export NANOCODEX_CHAT_COMPLETIONS=true
    export NANOCODEX_MODEL_ID=qwen3.8-27b
    export NANOCODEX_RESPONSES_TRANSPORT=https
    export OPENAI_API_BASE_URL=http://<host>:8001/v1
    nanocodex

config/nanocodex.env holds that set, plus the rest of the policy:

    set -a; . config/nanocodex.env; set +a
DONE
