#!/usr/bin/env bash
# Builds the two binaries this repo needs.
#
# nanocodex/ is a vendored fork, committed in this repo — nothing is cloned or
# patched any more. See nanocodex/FORK.md for the fork point and what changed.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="$REPO_ROOT/nanocodex"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

[ -f "$TARGET/Cargo.toml" ] || die "nanocodex/ is missing or empty.
     It is committed in this repo, so this means an incomplete checkout
     rather than a missing setup step."

# The shim declares rust-version 1.97. A distro or Homebrew rustc earlier on
# PATH than rustup's shims fails the build with a bare "requires rustc 1.97"
# that reads like a repo bug, so check it here instead.
need_major=1; need_minor=97
have="$(rustc --version 2>/dev/null | awk '{print $2}')" || true
[ -n "$have" ] || die "no rustc on PATH. Install Rust: https://rustup.rs"
have_major="${have%%.*}"; rest="${have#*.}"; have_minor="${rest%%.*}"
if [ "$have_major" -lt "$need_major" ] \
  || { [ "$have_major" -eq "$need_major" ] && [ "$have_minor" -lt "$need_minor" ]; }; then
  die "rustc $have is too old (need $need_major.$need_minor+): $(command -v rustc)
     If rustup is installed, put its shims first and update:
       export PATH=\"\$HOME/.cargo/bin:\$PATH\" && rustup update stable"
fi
log "rustc $have"

log "building the shim (fast)"
cargo build --release --manifest-path "$REPO_ROOT/qwen-responses-shim/Cargo.toml"

# qwen-chat links the agent itself, so it shares nanocodex's dependency tree
# and is skipped by the same switch.
if [ "${SKIP_NANOCODEX_BUILD:-0}" = "1" ]; then
  log "skipping the nanocodex build (SKIP_NANOCODEX_BUILD=1)"
else
  log "building nanocodex (slow: heavy dependency tree, expect several minutes)"
  cargo build --release --manifest-path "$TARGET/Cargo.toml" -p nanocodex-bin --bin nanocodex
  log "building qwen-chat (the agent REPL)"
  cargo build --release --manifest-path "$REPO_ROOT/qwen-chat/Cargo.toml"
fi

cat <<'DONE'

Ready. Next:

  On the GPU box itself — backend, shim, and agent on loopback:
      ./bin/run-local.sh                     interactive TUI
      ./bin/run-local.sh run "fix the bug"   one headless turn
      ./bin/run-local.sh --chat              plain chat REPL, to demo the model
      ./bin/run-local.sh --stop              stop the services

  Agent on a laptop, GPU elsewhere:
      1. Backend on the GPU box:  cd deploy && cp .env.example .env && docker compose up -d --build
      2. Publish it:              tailscale serve --bg --https=443 http://127.0.0.1:8787
      3. Agent here:              set -a; . config/nanocodex.env; set +a
                                  ./nanocodex/target/release/nanocodex

Prove the plumbing without a GPU:  ./bin/selftest.sh
DONE
