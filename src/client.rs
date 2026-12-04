//! Discord REST client.
//!
//! [`DiscordClient`] talks to Discord's HTTP API: it registers slash commands,
//! sends follow-up messages for deferred interactions, creates channel
//! messages, and checks the bot token with `GET /applications/@me`.
//!
//! The client is cheap to clone and safe to share across handlers.
//!
//! # Retries
//!
//! [`crate::policy::decide`] picks the next step after each attempt:
//!
//! - A 429 retries after the `retry_after` wait. Discord did not run the
//!   request. A wait longer than [`RetryPolicy::max_wait`] stops the call
//!   with [`Error::RateLimited`], so a job queue can run it later.
//! - A connect error retries with backoff. No request left the client.
//! - A 5xx or a lost reply retries only for an idempotent call: a read, the
//!   bulk command overwrite, or a channel message with a nonce. A plain
//!   create never goes out two times. It stops with
//!   [`Error::OutcomeUnknown`].
//!
//! The client follows no redirect: a redirect could send the bot token to
//! another host.

use std::time::Duration;

use reqwest::header::HeaderMap;
use serde::Deserialize;

use crate::error::{Error, Result};
use crate::policy::{self, Outcome, RetryRule, Step};
use crate::types::{CommandRegistration, MessagePayload};

/// Discord API base URL.
pub const API_BASE: &str = "https://discord.com/api/v10";

/// Request timeout for REST calls.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// `User-Agent` for REST calls. It names the crate version from `Cargo.toml`.
const USER_AGENT: &str = concat!("autumn-plugin-discord/", env!("CARGO_PKG_VERSION"));

/// The longest error message the client keeps, in chars.
const MAX_ERROR_MESSAGE_CHARS: usize = 500;

/// The longest nonce that Discord accepts, in chars.
pub const MAX_NONCE_CHARS: usize = 25;

/// The bot's own application record, from `GET /applications/@me`.
#[derive(Debug, Clone, Deserialize)]
pub struct ApplicationInfo {
    /// The application id.
    pub id: String,
    /// The application name.
    pub name: String,
}

/// How the client retries failed calls.
///
/// The defaults: 3 attempts, 500 ms first backoff, 30 s largest wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RetryPolicy {
    /// Attempts in total, first try included. The client uses 1 to
    /// [`policy::MAX_ATTEMPTS`].
    pub max_attempts: u32,
    /// The first backoff after a connect error, a 5xx or a lost reply. It
    /// doubles for each retry.
    pub initial_backoff: Duration,
    /// The longest wait before one retry. A longer 429 wait stops the call.
    pub max_wait: Duration,
}

impl RetryPolicy {
    /// Make a policy.
    #[must_use]
    pub const fn new(max_attempts: u32, initial_backoff: Duration, max_wait: Duration) -> Self {
        Self {
            max_attempts,
            initial_backoff,
            max_wait,
        }
    }

    /// The policy with one attempt: no retries.
    #[must_use]
    pub const fn none() -> Self {
        Self::new(1, Duration::ZERO, Duration::ZERO)
    }

    /// The rule for [`policy::decide`]. It clamps the attempts to
    /// 1 to [`policy::MAX_ATTEMPTS`].
    fn rule(self) -> RetryRule {
        let max_attempts = if self.max_attempts == 0 {
            1
        } else if self.max_attempts > policy::MAX_ATTEMPTS {
            policy::MAX_ATTEMPTS
        } else {
            self.max_attempts
        };
        RetryRule {
            max_attempts,
            initial_backoff_ms: millis(self.initial_backoff),
            max_wait_ms: millis(self.max_wait),
        }
    }
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self::new(3, Duration::from_millis(500), Duration::from_secs(30))
    }
}

/// A message nonce.
///
/// With a nonce, Discord creates the message at most one time: it checks
/// the nonce for a few minutes (`enforce_nonce`), and gives back the first
/// message for a second send. So the client can retry a create with a
/// nonce after a 5xx or a lost reply.
///
/// Use a value that names the work, for example a job id. One work item
/// must always get the same nonce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nonce(String);

impl Nonce {
    /// Make a nonce. It has 1 to 25 chars: ASCII letters, digits, `-` and
    /// `_`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] for an empty or long value, or a value
    /// with other chars.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        let ok_chars = value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if value.is_empty() || value.len() > MAX_NONCE_CHARS || !ok_chars {
            return Err(Error::Config(format!(
                "a nonce has 1 to {MAX_NONCE_CHARS} chars: ASCII letters, digits, '-' and '_'"
            )));
        }
        Ok(Self(value))
    }

    /// The nonce text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A Discord REST client bound to one bot token.
///
/// Cheap to clone and safe to share across handlers. The `Debug` impl
/// redacts the token.
#[derive(Clone)]
pub struct DiscordClient {
    inner: reqwest::Client,
    base_url: String,
    application_id: String,
    token: String,
    retry: RetryPolicy,
}

impl std::fmt::Debug for DiscordClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiscordClient")
            .field("base_url", &self.base_url)
            .field("application_id", &self.application_id)
            .field("token", &"<redacted>")
            .field("retry", &self.retry)
            .finish_non_exhaustive()
    }
}

/// HTTP method of one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Method {
    Get,
    Put,
    Post,
}

/// One call: what to send and how the policy treats it.
struct Call<'a> {
    /// The operation name for errors and logs.
    operation: &'static str,
    method: Method,
    url: String,
    body: Option<&'a serde_json::Value>,
    /// `true` when a second run has no extra effect.
    idempotent: bool,
}

/// The result of one attempt.
enum Attempt {
    /// A full reply.
    Reply {
        status: u16,
        headers: HeaderMap,
        body: Vec<u8>,
    },
    /// No full reply.
    Failed(reqwest::Error),
}

/// The 429 body. See the Discord rate-limit docs.
#[derive(Deserialize)]
struct RateLimitBody {
    #[serde(default)]
    retry_after: Option<f64>,
    #[serde(default)]
    global: Option<bool>,
}

/// The JSON error body.
#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: Option<u64>,
    #[serde(default)]
    message: Option<String>,
}

impl DiscordClient {
    /// Build a client. The base URL defaults to [`API_BASE`]; pass a custom
    /// one in tests to point at a mock server.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the token is blank, or the base URL
    /// is not `https` (plain `http` only for a loopback host). Returns
    /// [`Error::Http`] when the HTTP client fails to build.
    pub fn new(base_url: impl Into<String>, token: impl Into<String>) -> Result<Self> {
        let token = token.into();
        if token.trim().is_empty() {
            return Err(Error::Config("bot token is empty".to_owned()));
        }
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        check_base_url(&base_url)?;
        let inner = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            // A redirect could send the bot token to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| Error::Http(err.without_url()))?;
        Ok(Self {
            inner,
            base_url,
            application_id: String::new(),
            token,
            retry: RetryPolicy::default(),
        })
    }

    /// Set the application id used for command registration.
    #[must_use]
    pub fn with_application_id(mut self, application_id: impl Into<String>) -> Self {
        self.application_id = application_id.into();
        self
    }

    /// Set the retry policy. See the [module docs](self).
    #[must_use]
    pub const fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// The retry policy.
    #[must_use]
    pub const fn retry(&self) -> RetryPolicy {
        self.retry
    }

    /// Check the bot token: `GET /applications/@me`.
    ///
    /// Returns the application record when the token is valid.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Http`] when the request fails, [`Error::Json`]
    /// when the body does not parse, [`Error::RateLimited`] after a 429,
    /// or [`Error::DiscordApi`] when Discord answers with another
    /// non-success status.
    pub async fn check_token(&self) -> Result<ApplicationInfo> {
        let body = self
            .send(&Call {
                operation: "check_token",
                method: Method::Get,
                url: format!("{}/applications/@me", self.base_url),
                body: None,
                idempotent: true,
            })
            .await?;
        decode(&body)
    }

    /// Bulk-overwrite the global slash commands:
    /// `PUT /applications/{application_id}/commands`.
    ///
    /// The overwrite is idempotent, so the client retries it after a 5xx.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the application id is missing or not
    /// a snowflake, or the errors of [`check_token`](Self::check_token).
    pub async fn register_commands(
        &self,
        commands: &[CommandRegistration],
    ) -> Result<Vec<serde_json::Value>> {
        let application_id = self.application_id("register commands")?;
        let body = serde_json::to_value(commands)?;
        let reply = self
            .send(&Call {
                operation: "register_commands",
                method: Method::Put,
                url: format!("{}/applications/{application_id}/commands", self.base_url),
                body: Some(&body),
                idempotent: true,
            })
            .await?;
        decode(&reply)
    }

    /// Send a follow-up message to a deferred interaction:
    /// `POST /webhooks/{application_id}/{interaction_token}`.
    ///
    /// Discord has no nonce for follow-ups. So the client sends it again
    /// only after a 429 or a connect error, never after a 5xx or a lost
    /// reply.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the application id is missing or the
    /// interaction token has chars that a URL path part cannot hold.
    /// Returns [`Error::OutcomeUnknown`] after a 5xx or a lost reply.
    /// Also the errors of [`check_token`](Self::check_token).
    pub async fn create_followup(
        &self,
        interaction_token: &str,
        message: &MessagePayload,
    ) -> Result<serde_json::Value> {
        let application_id = self.application_id("send follow-ups")?;
        check_token_segment(interaction_token)?;
        let body = serde_json::to_value(message)?;
        let reply = self
            .send(&Call {
                operation: "create_followup",
                method: Method::Post,
                url: format!(
                    "{}/webhooks/{application_id}/{interaction_token}",
                    self.base_url
                ),
                body: Some(&body),
                idempotent: false,
            })
            .await?;
        decode(&reply)
    }

    /// Create a message in a channel: `POST /channels/{channel_id}/messages`.
    ///
    /// With a [`Nonce`], the client sets `enforce_nonce`. Discord then
    /// creates the message at most one time, so the client retries it after
    /// a 5xx or a lost reply. Without a nonce, the call is a plain create:
    /// it stops with [`Error::OutcomeUnknown`] after a 5xx or a lost reply.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when the channel id is not a snowflake.
    /// Also the errors of [`create_followup`](Self::create_followup).
    pub async fn create_message(
        &self,
        channel_id: &str,
        message: &MessagePayload,
        nonce: Option<&Nonce>,
    ) -> Result<serde_json::Value> {
        if !is_snowflake(channel_id) {
            return Err(Error::Config(
                "channel_id must be a numeric snowflake".to_owned(),
            ));
        }
        let mut body = serde_json::to_value(message)?;
        if let (Some(nonce), Some(fields)) = (nonce, body.as_object_mut()) {
            fields.insert("nonce".to_owned(), nonce.as_str().into());
            fields.insert("enforce_nonce".to_owned(), true.into());
        }
        let reply = self
            .send(&Call {
                operation: "create_message",
                method: Method::Post,
                url: format!("{}/channels/{channel_id}/messages", self.base_url),
                body: Some(&body),
                idempotent: nonce.is_some(),
            })
            .await?;
        decode(&reply)
    }

    /// The application id, checked.
    fn application_id(&self, what: &str) -> Result<&str> {
        let id = self.application_id.trim();
        if id.is_empty() {
            return Err(Error::Config(format!(
                "application_id is missing; cannot {what}"
            )));
        }
        if !is_snowflake(id) {
            return Err(Error::Config(
                "application_id must be a numeric snowflake".to_owned(),
            ));
        }
        Ok(id)
    }

    /// Run one call under the retry policy. Returns the 2xx body.
    async fn send(&self, call: &Call<'_>) -> Result<Vec<u8>> {
        let rule = self.retry.rule();
        let mut attempt: u32 = 1;
        loop {
            let result = self.attempt(call).await;
            let (outcome, retry_after_ms) = classify(&result);
            match policy::decide(outcome, attempt, call.idempotent, retry_after_ms, &rule) {
                Step::Retry(wait_ms) => {
                    tracing::debug!(
                        operation = call.operation,
                        attempt,
                        wait_ms,
                        "discord call retry"
                    );
                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                }
                Step::Done | Step::GiveUp => {
                    return finish(call, outcome, result);
                }
            }
            attempt += 1;
        }
    }

    /// Send one attempt and read the whole reply.
    async fn attempt(&self, call: &Call<'_>) -> Attempt {
        let mut request = match call.method {
            Method::Get => self.inner.get(&call.url),
            Method::Put => self.inner.put(&call.url),
            Method::Post => self.inner.post(&call.url),
        }
        .header(
            reqwest::header::AUTHORIZATION,
            format!("Bot {}", self.token),
        );
        if let Some(body) = call.body {
            request = request.json(body);
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(err) => return Attempt::Failed(err),
        };
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        match response.bytes().await {
            Ok(body) => Attempt::Reply {
                status,
                headers,
                body: body.to_vec(),
            },
            Err(err) => Attempt::Failed(err),
        }
    }
}

/// Classify one attempt for the policy. Returns the outcome and the 429
/// wait in ms.
fn classify(result: &Attempt) -> (Outcome, Option<u64>) {
    match result {
        Attempt::Failed(err) if err.is_connect() => (Outcome::NotSent, None),
        Attempt::Failed(_) => (Outcome::MaybeSent, None),
        Attempt::Reply {
            status,
            headers,
            body,
        } => match status {
            200..=299 => (Outcome::Success, None),
            429 => (Outcome::RateLimited, rate_limit(headers, body).0),
            500..=599 => (Outcome::ServerError, None),
            _ => (Outcome::ClientError, None),
        },
    }
}

/// The 429 wait in ms and the global flag. The body value is in seconds
/// with a fraction. The `Retry-After` header is the fallback.
fn rate_limit(headers: &HeaderMap, body: &[u8]) -> (Option<u64>, bool) {
    let parsed = serde_json::from_slice::<RateLimitBody>(body).ok();
    let from_body = parsed
        .as_ref()
        .and_then(|b| b.retry_after)
        .and_then(policy::retry_after_ms_from_secs);
    let from_header = || {
        headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .and_then(policy::retry_after_ms_from_secs)
    };
    let global = parsed.and_then(|b| b.global).unwrap_or(false)
        || headers
            .get("x-ratelimit-global")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("true"));
    (from_body.or_else(from_header), global)
}

/// Make the result of the last attempt.
fn finish(call: &Call<'_>, outcome: Outcome, result: Attempt) -> Result<Vec<u8>> {
    if policy::outcome_unknown(outcome, call.idempotent) {
        tracing::warn!(
            operation = call.operation,
            "discord create has an unknown outcome; not sent again"
        );
        return Err(Error::OutcomeUnknown {
            operation: call.operation,
        });
    }
    match result {
        Attempt::Failed(err) => Err(Error::Http(err.without_url())),
        Attempt::Reply {
            status,
            headers,
            body,
        } => match status {
            200..=299 => Ok(body),
            429 => {
                let (wait_ms, global) = rate_limit(&headers, &body);
                Err(Error::RateLimited {
                    retry_after: wait_ms.map(Duration::from_millis),
                    global,
                })
            }
            _ => {
                let parsed = serde_json::from_slice::<ErrorBody>(&body).ok();
                let (code, message) = parsed.map_or((None, None), |b| (b.code, b.message));
                Err(Error::DiscordApi {
                    status,
                    code,
                    message: message.map(|m| m.chars().take(MAX_ERROR_MESSAGE_CHARS).collect()),
                })
            }
        },
    }
}

/// Decode a 2xx body.
fn decode<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice::<T>(body).map_err(Error::Json)
}

/// `true` for a Discord snowflake: 1 to 20 ASCII digits.
fn is_snowflake(value: &str) -> bool {
    !value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit())
}

/// Check an interaction token for use as one URL path part.
fn check_token_segment(token: &str) -> Result<()> {
    let ok = !token.is_empty()
        && token != "."
        && token != ".."
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if ok {
        Ok(())
    } else {
        Err(Error::Config(
            "interaction token has chars that a URL path part cannot hold".to_owned(),
        ))
    }
}

/// The base URL must be `https`, or `http` on a loopback host.
fn check_base_url(base_url: &str) -> Result<()> {
    let bad = || Error::Config("base URL must be https (http only for loopback)".to_owned());
    let url = reqwest::Url::parse(base_url).map_err(|_| bad())?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    match url.scheme() {
        "https" if !host.is_empty() => Ok(()),
        "http" if loopback => Ok(()),
        _ => Err(bad()),
    }
}

/// A duration in whole ms. It saturates.
fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
