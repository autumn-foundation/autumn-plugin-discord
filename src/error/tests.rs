//! Error kind mapping tests.

// Tests use `.expect()` for concise setup failures; the
// no-expect rule applies to production code only.
#![allow(clippy::expect_used)]

use super::*;

#[test]
fn kind_round_trips() {
    assert_eq!(Error::Config("x".into()).kind(), ErrorKind::Config);
    assert_eq!(Error::Signature("x".into()).kind(), ErrorKind::Signature);
    assert_eq!(
        Error::DiscordApi {
            status: 404,
            code: Some(10003),
            message: Some("Unknown Channel".into()),
        }
        .kind(),
        ErrorKind::DiscordApi
    );
    assert_eq!(
        Error::RateLimited {
            retry_after: None,
            global: false
        }
        .kind(),
        ErrorKind::RateLimited
    );
    assert_eq!(
        Error::OutcomeUnknown { operation: "x" }.kind(),
        ErrorKind::OutcomeUnknown
    );
    assert_eq!(Error::Gateway("x".into()).kind(), ErrorKind::Gateway);
    assert_eq!(
        Error::UnknownCommand("nope".into()).kind(),
        ErrorKind::UnknownCommand
    );
    assert_eq!(Error::MissingRuntime.kind(), ErrorKind::MissingRuntime);
}

#[test]
fn status_codes_match_documented_mapping() {
    assert_eq!(Error::Signature("bad".into()).status_code(), 401);
    assert_eq!(Error::UnknownCommand("x".into()).status_code(), 400);
    assert_eq!(Error::MissingRuntime.status_code(), 503);
    assert_eq!(Error::Config("x".into()).status_code(), 500);
    assert_eq!(Error::Gateway("x".into()).status_code(), 500);
    assert_eq!(Error::OutcomeUnknown { operation: "x" }.status_code(), 500);
    let limited = Error::RateLimited {
        retry_after: Some(std::time::Duration::from_secs(1)),
        global: true,
    };
    assert_eq!(limited.status_code(), 503);
    let debug = format!("{:?}", limited.to_autumn_error());
    assert!(debug.contains("rate limited"), "unexpected: {debug}");
}

#[test]
fn api_error_display_has_no_message() {
    let err = Error::DiscordApi {
        status: 400,
        code: None,
        message: Some("echoed <input>".into()),
    };
    let text = err.to_string();
    assert_eq!(text, "discord api error: status 400, code none");
}

#[test]
fn to_autumn_error_converts() {
    // Conversion must not panic and must keep the message.
    let autumn = Error::Signature("bad signature".into()).to_autumn_error();
    let debug = format!("{autumn:?}");
    assert!(debug.contains("bad signature"), "unexpected: {debug}");
}

#[test]
fn error_is_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Error>();
}
