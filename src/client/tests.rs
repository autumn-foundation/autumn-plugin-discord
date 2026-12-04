//! REST client tests. No network: a local TCP stub stands in for Discord.

// Tests use `.expect()` for concise setup failures; the
// no-expect rule applies to production code only.
#![allow(clippy::expect_used, clippy::panic)]

use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// One stub reply.
#[derive(Clone)]
enum Reply {
    /// Send this status, extra header lines, and body.
    Http(u16, &'static str, &'static str),
    /// Read the request, then close the connection with no reply.
    Drop,
}

/// What the stub saw.
#[derive(Default)]
struct Seen {
    requests: AtomicUsize,
    last: Mutex<String>,
}

/// Serve `replies` in order, one connection each. The last reply repeats.
/// Returns the base URL and the record of the requests.
fn stub(replies: Vec<Reply>) -> (String, Arc<Seen>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("test listener binds");
    let addr = listener.local_addr().expect("listener has an addr");
    let seen = Arc::new(Seen::default());
    let record = Arc::clone(&seen);
    std::thread::spawn(move || {
        for (index, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { return };
            let request = read_request(&mut stream);
            record.requests.fetch_add(1, Ordering::SeqCst);
            *record.last.lock().expect("lock") = request;
            let reply = replies[index.min(replies.len() - 1)].clone();
            match reply {
                Reply::Drop => drop(stream),
                Reply::Http(status, headers, body) => {
                    let response = format!(
                        "HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            }
        }
    });
    (format!("http://{addr}"), seen)
}

/// Read one request: the head, then `Content-Length` body bytes.
fn read_request(stream: &mut std::net::TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&data).to_string();
        if let Some(end) = text.find("\r\n\r\n") {
            let length = text[..end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return text;
            }
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

/// One stub reply, served for all requests.
fn stub_server(status: u16, body: &'static str) -> String {
    stub(vec![Reply::Http(status, "", body)]).0
}

/// A client with fast retries.
fn client(base: &str) -> DiscordClient {
    DiscordClient::new(base, "tok")
        .expect("client builds")
        .with_application_id("456")
        .with_retry(RetryPolicy::new(
            3,
            Duration::from_millis(1),
            Duration::from_secs(1),
        ))
}

const MESSAGE_OK: &str = r#"{"id":"99","content":"hi"}"#;

#[tokio::test]
async fn check_token_parses_application_info() {
    let base = stub_server(200, r#"{"id":"456","name":"TestBot"}"#);
    let client = DiscordClient::new(base, "tok").expect("client builds");
    let info = client.check_token().await.expect("token check works");
    assert_eq!(info.id, "456");
    assert_eq!(info.name, "TestBot");
}

#[tokio::test]
async fn requests_use_the_bot_auth_scheme() {
    let (base, seen) = stub(vec![Reply::Http(200, "", r#"{"id":"1","name":"B"}"#)]);
    client(&base).check_token().await.expect("works");
    let request = seen.last.lock().expect("lock").to_ascii_lowercase();
    assert!(request.contains("authorization: bot tok"), "{request}");
}

#[tokio::test]
async fn api_error_has_status_and_code_but_no_body_in_display() {
    let base = stub_server(
        404,
        r#"{"message":"Unknown Channel <secret>","code":10003}"#,
    );
    let err = client(&base).check_token().await.expect_err("404 fails");
    assert_eq!(err.kind(), crate::error::ErrorKind::DiscordApi);
    let text = err.to_string();
    assert!(text.contains("404") && text.contains("10003"), "{text}");
    assert!(!text.contains("secret"), "display leaks the body: {text}");
    match err {
        Error::DiscordApi {
            status,
            code,
            message,
        } => {
            assert_eq!(status, 404);
            assert_eq!(code, Some(10003));
            assert!(message.expect("message").contains("Unknown Channel"));
        }
        other => panic!("expected DiscordApi, got: {other:?}"),
    }
}

#[tokio::test]
async fn api_error_message_is_capped() {
    let long: &'static str =
        Box::leak(format!(r#"{{"message":"{}","code":1}}"#, "x".repeat(2_000)).into_boxed_str());
    let base = stub_server(400, long);
    let err = client(&base).check_token().await.expect_err("400 fails");
    let Error::DiscordApi { message, .. } = err else {
        panic!("expected DiscordApi");
    };
    assert_eq!(message.expect("message").len(), MAX_ERROR_MESSAGE_CHARS);
}

#[tokio::test]
async fn register_commands_needs_application_id() {
    let client = DiscordClient::new("http://127.0.0.1:9", "tok").expect("client builds");
    let err = client
        .register_commands(&[])
        .await
        .expect_err("missing app id fails");
    assert_eq!(err.kind(), crate::error::ErrorKind::Config);
}

#[tokio::test]
async fn register_commands_rejects_a_bad_application_id() {
    let client = DiscordClient::new("http://127.0.0.1:9", "tok")
        .expect("client builds")
        .with_application_id("../x");
    let err = client.register_commands(&[]).await.expect_err("bad id");
    assert_eq!(err.kind(), crate::error::ErrorKind::Config);
}

#[tokio::test]
async fn register_commands_round_trips() {
    let base = stub_server(200, r#"[{"id":"1","name":"ping"}]"#);
    let commands = client(&base)
        .register_commands(&[CommandRegistration {
            name: "ping".into(),
            description: "Pong".into(),
            options: vec![],
        }])
        .await
        .expect("registration works");
    assert_eq!(commands.len(), 1);
}

#[tokio::test]
async fn idempotent_overwrite_retries_a_server_error() {
    let (base, seen) = stub(vec![Reply::Http(502, "", "{}"), Reply::Http(200, "", "[]")]);
    let commands = client(&base)
        .register_commands(&[])
        .await
        .expect("second attempt works");
    assert!(commands.is_empty());
    assert_eq!(seen.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn read_retries_a_lost_reply() {
    let (base, seen) = stub(vec![
        Reply::Drop,
        Reply::Http(200, "", r#"{"id":"1","name":"B"}"#),
    ]);
    client(&base)
        .check_token()
        .await
        .expect("second attempt works");
    assert_eq!(seen.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn followup_is_not_sent_again_after_a_server_error() {
    let (base, seen) = stub(vec![
        Reply::Http(500, "", "{}"),
        Reply::Http(200, "", MESSAGE_OK),
    ]);
    let err = client(&base)
        .create_followup("tok-en_1.x", &MessagePayload::content("hi"))
        .await
        .expect_err("5xx on a create stops");
    assert_eq!(err.kind(), crate::error::ErrorKind::OutcomeUnknown);
    assert!(matches!(
        err,
        Error::OutcomeUnknown {
            operation: "create_followup"
        }
    ));
    assert_eq!(seen.requests.load(Ordering::SeqCst), 1, "sent two times");
}

#[tokio::test]
async fn followup_is_not_sent_again_after_a_lost_reply() {
    let (base, seen) = stub(vec![Reply::Drop, Reply::Http(200, "", MESSAGE_OK)]);
    let err = client(&base)
        .create_followup("tok", &MessagePayload::content("hi"))
        .await
        .expect_err("a lost reply on a create stops");
    assert_eq!(err.kind(), crate::error::ErrorKind::OutcomeUnknown);
    assert_eq!(seen.requests.load(Ordering::SeqCst), 1, "sent two times");
}

#[tokio::test]
async fn followup_retries_a_rate_limit() {
    let (base, seen) = stub(vec![
        Reply::Http(
            429,
            "",
            r#"{"message":"slow","retry_after":0.002,"global":false}"#,
        ),
        Reply::Http(200, "", MESSAGE_OK),
    ]);
    let message = client(&base)
        .create_followup("tok", &MessagePayload::content("hi"))
        .await
        .expect("retry after the wait works");
    assert_eq!(message["id"], "99");
    assert_eq!(seen.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn rate_limit_uses_the_header_when_the_body_has_no_wait() {
    let (base, seen) = stub(vec![
        Reply::Http(429, "Retry-After: 0\r\n", "{}"),
        Reply::Http(200, "", MESSAGE_OK),
    ]);
    client(&base)
        .create_followup("tok", &MessagePayload::content("hi"))
        .await
        .expect("retry works");
    assert_eq!(seen.requests.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn long_rate_limit_stops_with_the_wait() {
    let (base, seen) = stub(vec![Reply::Http(
        429,
        "X-RateLimit-Global: true\r\n",
        r#"{"message":"slow","retry_after":64.57}"#,
    )]);
    let err = client(&base)
        .create_followup("tok", &MessagePayload::content("hi"))
        .await
        .expect_err("a long wait stops");
    match err {
        Error::RateLimited {
            retry_after,
            global,
        } => {
            assert_eq!(retry_after, Some(Duration::from_millis(64_570)));
            assert!(global);
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }
    assert_eq!(seen.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rate_limit_attempts_are_bounded() {
    let (base, seen) = stub(vec![Reply::Http(429, "", r#"{"retry_after":0.001}"#)]);
    let err = client(&base).check_token().await.expect_err("stops");
    assert_eq!(err.kind(), crate::error::ErrorKind::RateLimited);
    assert_eq!(seen.requests.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn connect_error_is_retried_and_reported() {
    // Bind and drop: the port refuses connections.
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("binds")
        .local_addr()
        .expect("addr")
        .port();
    let err = client(&format!("http://127.0.0.1:{port}"))
        .create_followup("tok", &MessagePayload::content("hi"))
        .await
        .expect_err("refused");
    // Nothing was sent, so the outcome is known.
    assert_eq!(err.kind(), crate::error::ErrorKind::Http);
    assert!(!err.to_string().contains("tok"), "{err}");
}

#[tokio::test]
async fn redirect_is_not_followed() {
    let (target, target_seen) = stub(vec![Reply::Http(200, "", "{}")]);
    let location: &'static str =
        Box::leak(format!("Location: {target}/applications/@me\r\n").into_boxed_str());
    let (base, _) = stub(vec![Reply::Http(302, location, "")]);
    let err = client(&base).check_token().await.expect_err("302 stops");
    assert!(matches!(err, Error::DiscordApi { status: 302, .. }));
    assert_eq!(target_seen.requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn message_with_a_nonce_retries_and_enforces_it() {
    let (base, seen) = stub(vec![Reply::Drop, Reply::Http(200, "", MESSAGE_OK)]);
    let nonce = Nonce::new("job-42").expect("valid nonce");
    let message = client(&base)
        .create_message("123", &MessagePayload::content("hi"), Some(&nonce))
        .await
        .expect("retry with the nonce works");
    assert_eq!(message["id"], "99");
    assert_eq!(seen.requests.load(Ordering::SeqCst), 2);
    let request = seen.last.lock().expect("lock").clone();
    assert!(request.contains("POST /channels/123/messages"), "{request}");
    assert!(request.contains(r#""nonce":"job-42""#), "{request}");
    assert!(request.contains(r#""enforce_nonce":true"#), "{request}");
}

#[tokio::test]
async fn message_without_a_nonce_is_a_plain_create() {
    let (base, seen) = stub(vec![
        Reply::Http(503, "", "{}"),
        Reply::Http(200, "", MESSAGE_OK),
    ]);
    let err = client(&base)
        .create_message("123", &MessagePayload::content("hi"), None)
        .await
        .expect_err("5xx stops a plain create");
    assert_eq!(err.kind(), crate::error::ErrorKind::OutcomeUnknown);
    assert_eq!(seen.requests.load(Ordering::SeqCst), 1);
    let request = seen.last.lock().expect("lock").clone();
    assert!(!request.contains("nonce"), "{request}");
}

#[tokio::test]
async fn message_needs_a_snowflake_channel() {
    let err = client("http://127.0.0.1:9")
        .create_message("../x", &MessagePayload::content("hi"), None)
        .await
        .expect_err("bad channel");
    assert_eq!(err.kind(), crate::error::ErrorKind::Config);
}

#[tokio::test]
async fn followup_rejects_a_token_that_changes_the_path() {
    for token in ["", ".", "..", "a/b", "a?b", "a b", "a%2Fb"] {
        let err = client("http://127.0.0.1:9")
            .create_followup(token, &MessagePayload::content("hi"))
            .await
            .expect_err("bad token");
        assert_eq!(err.kind(), crate::error::ErrorKind::Config, "{token:?}");
    }
}

#[test]
fn nonce_rules() {
    assert!(Nonce::new("a").is_ok());
    assert!(Nonce::new("x".repeat(MAX_NONCE_CHARS)).is_ok());
    assert!(Nonce::new("x".repeat(MAX_NONCE_CHARS + 1)).is_err());
    assert!(Nonce::new("").is_err());
    assert!(Nonce::new("a b").is_err());
    assert_eq!(Nonce::new("job_1-a").expect("valid").as_str(), "job_1-a");
}

#[test]
fn retry_policy_is_clamped() {
    let rule = RetryPolicy::new(0, Duration::ZERO, Duration::ZERO).rule();
    assert_eq!(rule.max_attempts, 1);
    let rule = RetryPolicy::new(99, Duration::MAX, Duration::MAX).rule();
    assert_eq!(rule.max_attempts, policy::MAX_ATTEMPTS);
    assert_eq!(rule.max_wait_ms, u64::MAX);
    assert_eq!(RetryPolicy::none().rule().max_attempts, 1);
    let client = client("http://127.0.0.1:9").with_retry(RetryPolicy::none());
    assert_eq!(client.retry(), RetryPolicy::none());
}

#[test]
fn base_url_must_be_https_or_loopback() {
    assert!(DiscordClient::new(API_BASE, "t").is_ok());
    assert!(DiscordClient::new("http://localhost:1", "t").is_ok());
    assert!(DiscordClient::new("http://[::1]:1", "t").is_ok());
    assert!(DiscordClient::new("http://discord.com/api", "t").is_err());
    assert!(DiscordClient::new("ftp://discord.com", "t").is_err());
    assert!(DiscordClient::new("not a url", "t").is_err());
}

#[test]
fn empty_token_rejects() {
    DiscordClient::new(API_BASE, "  ").expect_err("empty token rejects");
}

#[test]
fn debug_redacts_the_token() {
    let text = format!(
        "{:?}",
        DiscordClient::new(API_BASE, "secret-token").expect("builds")
    );
    assert!(!text.contains("secret-token"), "{text}");
}

#[test]
fn user_agent_names_the_crate_version() {
    assert_eq!(
        USER_AGENT,
        format!("autumn-plugin-discord/{}", env!("CARGO_PKG_VERSION"))
    );
}
