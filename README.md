# autumn-plugin-discord

A Discord bot framework for [Autumn](https://autumn-web.app) apps: declare
slash commands as data, mount the signed interactions webhook, and answer
with typed responses. No heavyweight bot framework — just
`ed25519-dalek` for signature verification and `reqwest` for REST.

## Quickstart

```toml
# Cargo.toml
[dependencies]
autumn-plugin-discord = { git = "https://github.com/madmax983/autumn-plugin-discord" }
```

```toml
# autumn.toml
[discord]
application_id = "123456789012345678"
public_key = "<64 hex chars from the developer portal>"
```

```sh
export DISCORD_BOT_TOKEN="<bot token from the developer portal>"
```

```rust,no_run
use autumn_plugin_discord::{
    Command, CommandContext, DiscordPlugin, InteractionResponse, MessagePayload,
};
use autumn_web::prelude::*;

async fn ping(_ctx: CommandContext) -> AutumnResult<InteractionResponse> {
    Ok(InteractionResponse::channel_message(
        MessagePayload::content("Pong!"),
    ))
}

#[autumn_web::main]
async fn main() {
    autumn_web::app()
        .plugin(
            DiscordPlugin::new()
                .command(Command::new("ping", "Replies with Pong!").handler(ping)),
        )
        .run()
        .await;
}
```

Then, in the [Discord developer portal](https://discord.com/developers/applications):

1. Set the **Interactions Endpoint URL** to `https://<your-host>/discord/interactions`.
2. Register the command once: `cargo run --example register_commands`.
3. Type `/ping` in a server with the bot.

## What the plugin installs

| Piece | Detail |
|---|---|
| Config section | `[discord]` — `application_id`, `public_key`, and the optional `[discord.retry]` table. The bot token comes only from `DISCORD_BOT_TOKEN`. |
| Route | `POST /discord/interactions` — verifies the Ed25519 signature, answers PINGs, dispatches slash commands. |
| Extractor | `VerifiedInteraction` — mount your own endpoint when `/discord/interactions` does not fit. |
| Health | A `"discord"` health indicator backed by `GET /applications/@me`. |
| REST client | `DiscordClient` — register commands, send follow-ups for deferred interactions, create channel messages. Retries are safe: see [Retries and creates](#retries-and-creates). |
| Gateway | `GatewayClient` — minimal websocket client: identify, heartbeat, event dispatch. Spawn it yourself; the plugin does not auto-connect. |

## Deferred responses

Answer within 3 seconds, or acknowledge and follow up later:

```rust
use autumn_plugin_discord::{CommandContext, InteractionResponse, MessagePayload};
use autumn_web::prelude::*;

async fn slow(ctx: CommandContext) -> AutumnResult<InteractionResponse> {
    let token = ctx.interaction.token.clone();
    let client = ctx.client.clone();
    tokio::spawn(async move {
        // ... long work ...
        let _ = client
            .create_followup(&token, &MessagePayload::content("Done!"))
            .await;
    });
    Ok(InteractionResponse::deferred())
}
```

## Retries and creates

The REST client retries a call only when a second send cannot make a
second message:

| Outcome | Read or idempotent write | Create without a nonce | Message with a nonce |
|---|---|---|---|
| 429 | Retry after `retry_after` | Retry after `retry_after` | Retry after `retry_after` |
| Connect error (nothing sent) | Retry with backoff | Retry with backoff | Retry with backoff |
| 5xx or lost reply | Retry with backoff | Stop: `Error::OutcomeUnknown` | Retry with backoff |
| Other 4xx | Stop: `Error::DiscordApi` | Stop: `Error::DiscordApi` | Stop: `Error::DiscordApi` |

Reads and idempotent writes are `check_token` and `register_commands`.
`create_followup` is a create without a nonce: Discord has no nonce for
follow-ups. `create_message` with a `Nonce` sets `enforce_nonce`, so
Discord makes at most one message for each nonce.

A 429 wait longer than `max_wait_ms` stops the call with
`Error::RateLimited`, which holds the wait. A job queue can then run the
work later. `Error::OutcomeUnknown` means that Discord can have made the
message. Do not send it again blindly.

```toml
[discord.retry]
max_attempts = 3          # 1 to 10, first try included
initial_backoff_ms = 500  # doubles for each retry
max_wait_ms = 30000       # longest wait before one retry
```

```rust,no_run
use autumn_plugin_discord::{DiscordClient, Error, MessagePayload, Nonce, API_BASE};

# async fn run(token: String) -> Result<(), Error> {
let client = DiscordClient::new(API_BASE, token)?;
// One work item, one nonce: a retry cannot post a second message.
let nonce = Nonce::new("alert-42")?;
let message = client
    .create_message("123456789012345678", &MessagePayload::content("Disk full"), Some(&nonce))
    .await?;
# let _ = message;
# Ok(())
# }
```

`verus/policy.rs` proves the retry rules. CI runs Verus.

## Crate layout

| Module | Purpose |
|---|---|
| `config` | Layered `[discord]` config: file, env, builder overrides |
| `commands` | Slash-command declarations (`Command`), the `CommandRegistry`, dispatch |
| `interactions` | The webhook route and the `VerifiedInteraction` extractor |
| `verify` | Ed25519 signature verification (`X-Signature-Ed25519` / `X-Signature-Timestamp`) |
| `client` | Discord REST client |
| `policy` | The retry decision. Pure; `verus/policy.rs` proves it |
| `gateway` | Minimal gateway client (feature `gateway`, on by default) |
| `health` | `GET /applications/@me` readiness check |
| `plugin` | `DiscordPlugin` (`::new()`, `.command()`, `.configure()`) and `DiscordRuntime` |
| `error` | `Error` + `ErrorKind` + mapping to HTTP status codes |

## Docs and comments

Written in ASD-STE100 style: short sentences, active voice, simple present
tense.

## Known issues

- The gateway client does not resume sessions. A dropped connection
  reconnects with a fresh `Identify`. Bots that need resume should extend
  `gateway.rs` or bring their own client.
- `register_commands` overwrites **global** commands. Global commands take up
  to an hour to propagate; guild-scoped registration is not wrapped yet.

## Build status

All three quality gates pass as of 2026-09-29:

```sh
cargo fmt --all -- --check        # clean
cargo clippy --locked --all-targets --all-features -- -D warnings  # clean
cargo test --locked --all-targets --all-features    # 50 passed, 0 failed
```

## License

Apache-2.0. See `LICENSE`.
