# CLAUDE.md — agent guidance for autumn-plugin-discord

## Commands

CI runs each gate through `cargo xtask <task>` (`xtask/src/repo.rs`). `cargo xtask list` shows the commands. `cargo xtask ci` runs all CI tasks in order. A new CI step is a task plus one `run: cargo xtask <task>` line. Do not put logic in the YAML.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_BUILD_JOBS=2
export CARGO_TARGET_DIR=~/workspace/autumn-arena/target   # shared with sibling arena builds; never cargo clean
export TMPDIR=~/workspace/.tmp-cargo                      # /tmp is a 512MB tmpfs

cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked --all-targets --all-features
```

Run the gates one at a time; the box is shared with other builds.

## Architecture

| Module | Owns | Depends on |
|---|---|---|
| `config` | `DiscordConfig`: `[discord]` TOML section + `DISCORD_BOT_TOKEN` env + builder overrides | `error`, `toml` |
| `error` | `Error` / `ErrorKind` / HTTP status mapping | `autumn_web::AutumnError`, `thiserror` |
| `types` | Discord payloads (interactions, registrations, responses) | `serde` |
| `verify` | Ed25519 verification of webhook signatures | `ed25519-dalek`, `hex`, `error` |
| `commands` | `Command` builder, `CommandRegistry`, dispatch to handlers | `types`, `client`, `error` |
| `policy` | Verified core: retry decision, backoff, unknown outcome. Pure. `verus/policy.rs` proves it. | none |
| `client` | `DiscordClient` REST (register, follow-ups, messages, token check), retry loop | `reqwest`, `types`, `error`, `policy` |
| `interactions` | `POST /discord/interactions` route + `VerifiedInteraction` extractor | `verify`, `commands`, `plugin::DiscordRuntime`, `autumn_web` |
| `gateway` | `GatewayClient`: identify, heartbeat, dispatch (feature `gateway`) | `tokio-tungstenite`, `futures-util`, `error` |
| `health` | `DiscordHealth`: `HealthIndicator` via `GET /applications/@me` | `client`, `autumn_web::actuator` |
| `plugin` | `DiscordPlugin` (`Plugin` impl), `DiscordRuntime`, startup assembly | everything above |

Data flow for one slash command: Discord `POST`s `/discord/interactions` →
`VerifiedInteraction` checks the Ed25519 signature (401 on failure) → the
route answers PINGs directly → `CommandRegistry::dispatch` runs the handler
→ the handler returns `InteractionResponse` as JSON.

## Rules

- README Rust snippets are doctests. Make them compile; use `no_run`, not `ignore`.
  `tests/doc_snippets.rs` checks the TOML snippets and the version pins in the docs.
- A change to `src/policy.rs` needs the same change in `verus/policy.rs`.
  The test `verus_bodies_match` compares the two. CI runs Verus.
- Never send a create again after a 5xx or a lost reply, unless it has a
  nonce. Return `Error::OutcomeUnknown`. A 429 and a connect error are
  safe to retry: Discord did nothing.
- The client follows no redirect. `Error::Http` holds no URL.
- Never put the bot token in `autumn.toml`, in code, or in logs. It travels
  only through `DISCORD_BOT_TOKEN`.
- `unsafe_code = "forbid"` crate-wide (also in tests — use fixed test
  vectors, never `std::env::set_var`).
- No `unwrap`/`expect`/`panic!`/`todo!`/`unimplemented!` in production code;
  tests may use `expect`.
- Docs and comments in ASD-STE100 style: short sentences, active voice,
  simple present tense.
- Unit tests live in `src/<module>/tests.rs`. Tests must not need Discord
  credentials: use the RFC 8032 vector in `verify/tests.rs`, the fake
  gateway in `gateway/tests.rs`, and local TCP stubs for REST.
- Autumn API questions: ground against the docs MCP
  (`~/workspace/skills/autumn-mcp/bin/mcp.py`) or the vendored
  `autumn-web-0.8.0` sources — never from memory.
- `DiscordPlugin::contract` declares the supported `autumn-web` range
  (`SUPPORTED_AUTUMN_WEB` in `src/plugin.rs`). Change it together with the
  `autumn-web` requirement in `Cargo.toml`.
- `Plugin::build` cannot do async work. It installs an `on_startup` hook;
  the hook builds the `DiscordRuntime` and puts it in `AppState` extensions
  via `extension_or_insert_with`. (`AppBuilder::with_extension` values are
  discarded at `run()` — do not use them for runtime state.)
- The gateway is never auto-started: users spawn `GatewayClient::run`
  themselves.
