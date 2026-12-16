# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

## [Unreleased]

## [0.5.0] - 2026-12-16

### Changed

- **Breaking:** Support `autumn-web` 0.12. The plugin now needs `autumn-web`
  0.12. Apps on `autumn-web` 0.11 stay on 0.4.0.

### Added

- The REST client retries under a verified policy (`policy::decide`,
  proved in `verus/policy.rs`). A 429 retries after the `retry_after`
  wait. A connect error retries with backoff. A 5xx or a lost reply
  retries only for reads and idempotent writes.
- `DiscordClient::create_message` with an optional `Nonce`. With a nonce,
  the client sets `enforce_nonce` and can retry the create safely.
- `RetryPolicy`, `DiscordClient::with_retry` and the `[discord.retry]`
  config table.
- `Error::RateLimited` (holds the wait and the global flag) and
  `Error::OutcomeUnknown` (a create that Discord can have run).

### Changed

- **Breaking:** `Error::DiscordApi` holds `status`, `code` and `message`
  in place of the raw `body`. `Display` shows the status and the code
  only.
- The client sends the bot token as `Authorization: Bot <token>`. It sent
  `Bearer`, which Discord accepts only for OAuth tokens.
- The client follows no redirect, and the base URL must be `https`
  (plain `http` only for a loopback host).
- `Error::Http` holds no URL: a follow-up URL holds the interaction
  token.
- `create_followup` rejects an interaction token with chars that a URL
  path part cannot hold. Ids must be numeric snowflakes.

## [0.4.0] - 2026-11-20

### Changed

- **Breaking:** Support `autumn-web` 0.11. The plugin now needs `autumn-web`
  0.11. Apps on `autumn-web` 0.10 stay on 0.3.0.

## [0.3.0] - 2026-11-06

### Changed

- **Breaking:** Support `autumn-web` 0.10. The plugin now needs `autumn-web`
  0.10 and Rust 1.97. Apps on `autumn-web` 0.9 stay on 0.2.0.

## [0.2.0] - 2026-10-31

### Changed

- Support `autumn-web` 0.9. The plugin now needs `autumn-web` 0.9.

### Changed

- Upgrade to `autumn-web` 0.8 (was 0.7). Apps on `autumn-web` 0.7 must stay
  on 0.1.0 of this plugin.

### Added

- `DiscordPlugin` implements `Plugin::contract`: it declares support for
  `autumn-web` 0.8. A mismatched framework fails at registration with a
  diagnostic that names both versions.
- Tests run the `autumn_web::plugin_conformance` harness on the plugin's
  routes (`/discord` prefix, route attribution, contract).

## [0.1.0] - 2026-09-29

### Added

- `DiscordPlugin`: one-line install — declares the `[discord]` config
  section, mounts `POST /discord/interactions`, resolves config on startup,
  and registers a `"discord"` health indicator.
- Slash commands as data: `Command::new(name, description)` with options
  and async handlers (`CommandContext -> AutumnResult<InteractionResponse>`).
- `VerifiedInteraction` extractor: Ed25519 signature verification
  (`X-Signature-Ed25519` / `X-Signature-Timestamp`) that fails closed with
  401; usable on custom endpoints.
- Typed payloads: `Interaction`, `ApplicationCommandData`,
  `CommandOptionValue`, `CommandRegistration`, `InteractionResponse`,
  `MessagePayload` (including ephemeral messages).
- `DiscordClient` REST: `register_commands` (bulk overwrite),
  `create_followup` (deferred answers), `check_token`
  (`GET /applications/@me`).
- `GatewayClient`: a real minimal gateway client — connect, `Hello`,
  `Identify`, heartbeat on the negotiated interval, event dispatch to
  `EventHandler`. Reconnects with a fresh session on drops; no resume.
- `DiscordHealth`: Autumn `HealthIndicator` backed by the token check.
- Layered config: `autumn.toml` `[discord]` (`application_id`,
  `public_key`), `DISCORD_BOT_TOKEN` from the environment only, builder
  overrides via `.configure(|c| ...)`.
- Examples: `ping` (the `/ping` bot) and `register_commands`.
- Unit tests need no Discord credentials: RFC 8032 signature vectors,
  dispatch routing, payload parsing, a fake in-process gateway, and local
  TCP stubs for REST.

### Known gaps

- Gateway session resume is not implemented (fresh `Identify` on
  reconnect).
- No guild-scoped command registration helper yet.
