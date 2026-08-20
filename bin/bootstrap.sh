#!/usr/bin/env bash
# Reconstructs the working tree on a fresh checkout.
#
# nanocodex/ is not vendored: it is someone else's 75MB repo. This clones it at
# the commit the patch was written against and applies the patch on top.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UPSTREAM="https://github.com/gakonst/nanocodex.git"
# nanocodex 0.5.0, master as of 2026-08-20.
PIN="c6b1e2f39493c316aa15e972dcbdb9da32d57c6b"
PATCH="$REPO_ROOT/patches/0001-local-model-support.patch"
TARGET="$REPO_ROOT/nanocodex"

log() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

[ -f "$PATCH" ] || die "missing $PATCH"

if [ -d "$TARGET/.git" ]; then
  log "nanocodex/ already present, leaving it alone"
else
  log "cloning nanocodex at $PIN"
  git init -q "$TARGET"
  git -C "$TARGET" remote add origin "$UPSTREAM"
  # GitHub serves reachable SHAs directly; fall back to a full fetch if the pin
  # has aged out of a shallow window.
  if ! git -C "$TARGET" fetch -q --depth 1 origin "$PIN" 2>/dev/null; then
    log "shallow fetch by SHA failed, fetching all refs instead"
    git -C "$TARGET" fetch -q origin
  fi
  git -C "$TARGET" checkout -q "$PIN"
  git -C "$TARGET" checkout -q -b local-model-support

  log "applying $(basename "$PATCH")"
  if ! git -C "$TARGET" apply --3way "$PATCH"; then
    die "patch did not apply. Upstream moved past $PIN; rebase the patch by hand."
  fi
fi

log "building the shim (fast)"
cargo build --release --manifest-path "$REPO_ROOT/qwen-responses-shim/Cargo.toml"

if [ "${SKIP_NANOCODEX_BUILD:-0}" = "1" ]; then
  log "skipping the nanocodex build (SKIP_NANOCODEX_BUILD=1)"
else
  log "building nanocodex (slow: heavy dependency tree, expect several minutes)"
  cargo build --release --manifest-path "$TARGET/Cargo.toml" -p nanocodex-bin --bin nanocodex
fi

cat <<'DONE'

Ready. Next:
  1. Backend on the GPU box:  cd deploy && cp .env.example .env && docker compose up -d --build
  2. Publish it:              tailscale serve --bg --https=443 http://127.0.0.1:8787
  3. Agent here:              set -a; . config/nanocodex.env; set +a
                              ./nanocodex/target/release/nanocodex

Prove the plumbing without a GPU:  ./bin/selftest.sh
DONE
