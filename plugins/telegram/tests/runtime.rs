use super::*;
use crate::plugin::api::FailureKind;

#[test]
fn polling_hysteresis_backoff_and_permanent_auth_errors() {
    let failure = |status: Option<u16>, message: &str| ApiFailure {
        message: message.into(),
        status,
        kind: FailureKind::Rejected,
        retry_after: None,
    };
    for (status, message) in [
        (None, "Telegram getUpdates request failed"),
        (Some(502), "Telegram getUpdates HTTP 502: Bad gateway"),
        (Some(409), "Telegram getUpdates HTTP 409: Conflict"),
        (Some(409), "Telegram getUpdates API 409: Conflict"),
    ] {
        let err = failure(status, message);
        assert!(!permanent_poll_error(&err));
        let mut backoff = PollBackoff::default();
        assert_eq!(backoff.failed(&err, 0), (false, Duration::from_millis(500)));
        assert_eq!(
            backoff.failed(&err, 100),
            (false, Duration::from_millis(1100))
        );
        assert_eq!(
            backoff.failed(&err, 200),
            (true, Duration::from_millis(2200))
        );
        for _ in 0..100 {
            assert!(backoff.failed(&err, 499).1 <= Duration::from_millis(32499));
        }
        backoff.succeeded();
        assert!(!backoff.failed(&err, 0).0);
    }
    for (status, message) in [
        (Some(401), "Telegram getUpdates HTTP 401: Unauthorized"),
        (Some(403), "Telegram getUpdates API 403: Forbidden"),
    ] {
        assert!(permanent_poll_error(&failure(status, message)));
    }
}
