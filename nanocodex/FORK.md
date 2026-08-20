# This is a vendored fork

Upstream is [gakonst/nanocodex](https://github.com/gakonst/nanocodex), dual
licensed MIT / Apache-2.0 (see `LICENSE-MIT`, `LICENSE-APACHE`). Those terms are
why this tree can live here; keep both files.

## Fork point

    upstream    https://github.com/gakonst/nanocodex.git
    commit      c6b1e2f39493c316aa15e972dcbdb9da32d57c6b
    date        2026-08-20
    version     nanocodex 0.5.0

This directory used to be reconstructed by `bin/bootstrap.sh`, which cloned
upstream at that commit and applied a 100-line patch. It is now committed
outright, because the point of the exercise changed: a patch is the right shape
for three small edits and the wrong shape for changing how the agent behaves.
Edit these files like any other code in the repo.

`patches/0001-local-model-support.patch` is kept as the historical record of the
original delta. It is no longer applied by anything.

## What this fork changes

1. **`model_id_override`** — lets the on-wire model identifier be something other
   than the three `gpt-5.6-*` names the closed `Model` enum allows, without
   widening that enum. `bin/nanocodex/src/config.rs`,
   `crates/nanocodex-oai-api/src/openai/{config,mod}.rs`.
2. **`NANOCODEX_CONTEXT_WINDOW_TOKENS`** — stock nanocodex compacts at 90% of a
   hardcoded 272,000, which never fires against a 131k server.
   `crates/nanocodex-oai-api/src/lib.rs`, `session/compaction.rs`,
   `crates/nanocodex-agent/src/model/run/{mod,turn}.rs`.
3. **`NANOCODEX_API_KEY`** — binds the existing `--api-key` flag to an
   environment variable, so a discovered `~/.codex/auth.json` cannot silently
   win and drop the session into ChatGPT auth. `bin/nanocodex/src/config.rs`.
4. **Third-party MCP servers are off by default** — see below.

## Rebasing onto a newer upstream

    git remote add upstream https://github.com/gakonst/nanocodex.git   # once
    git fetch upstream
    git diff <old-pin> upstream/master -- <paths you care about>

There is no submodule and no patch to re-apply: resolve conflicts as normal
edits and update the fork point above.

## Network egress, and what was turned off

There is no analytics SDK in this codebase — no PostHog, Segment, Mixpanel,
Amplitude, Sentry, or similar, in any crate. Traces are `tracing` spans that
stay on your machine; OTLP export exists but is inert unless you set
`OTEL_EXPORTER_OTLP_ENDPOINT` yourself, and then it goes to your collector.

What *did* dial out on every run was `--mcp-defaults`, which upstream ships
enabled. It registers five third-party HTTP MCP servers:

| server | endpoint |
|---|---|
| `openaiDeveloperDocs` | `https://developers.openai.com/mcp` |
| `tempo` | `https://mcp.tempo.xyz` |
| `cloudflare` | `https://docs.mcp.cloudflare.com/mcp` |
| `viem` | `https://viem.sh/api/mcp` |
| `vocs` | `https://vocs.dev/api/mcp` |

plus paid `mercator` (`https://mercator.tempoxyz.dev/mcp`) in Tempo provider
mode. Those services see your tool traffic, and none of them are any use to a
box running a local model offline. **This fork flips the default to `false`.**
Pass `--mcp-defaults true` if you ever want them back.

The remaining outbound paths are all explicit user actions, not background
chatter: `nanocodex update` queries the GitHub releases API, and `nanocodex
auth` talks to OpenAI. Neither runs on startup.

## Known upstream breakage at this pin

`cargo test -p nanocodex-bin --bin nanocodex` does not compile, and did not
before this fork touched anything. The `#[cfg(test)]` modules in
`bin/nanocodex/src/{mcp,browser,tui/mod}.rs` import `nanocodex_tools`,
`tokio_tungstenite`, and `nanocodex_observability` as bare crates, but the
package's only dev-dependency is `criterion`. Eleven unresolved-import and
missing-method errors follow.

Do not read that as a regression you caused. The library crates test fine; it
is only the binary's unit-test target. The gate that actually protects this
repo is `./bin/selftest.sh`, which drives the real binary end to end. If you
want those tests, add the missing dev-dependencies — that is now a normal edit
in this tree rather than a patch to rebase.

## Where the system prompt comes from

`crates/nanocodex-oai-api/prompts/system.md`, pulled in by
`openai/config.rs:5` as `include_str!` and installed by `ModelConfig::default()`
as `system_prompt`. Every path that builds an agent through `OpenAi::builder`
gets it: `nanocodex run`, the TUI (which hands the same `AgentArgs` to
`tui::run`), and `qwen-chat`, which builds a `Nanocodex` directly.

Do not take that on trust after editing it. `./bin/verify-prompt-source.sh`
stamps a canary into the file, rebuilds both binaries, captures a real request
from the CLI and from qwen-chat against a recording backend, asserts the canary
arrived on both, then reverts and rebuilds. It fails loudly if an edit to that
file is not reaching the wire — which is exactly the failure you cannot see by
reading source.

`--instructions` replaces this prompt wholesale, including the destructive-action
rules. Anything passed there carries its own guardrails or loses them.
