use super::*;
use crate::plugin::runtime::permanent_poll_error;
use crate::plugin::test_support::{mock_config, mock_method, mock_reply};
use std::io::Write;
use std::net::TcpListener;
use std::time::Instant;

#[test]
fn transport_failures_distinguish_rejection_from_unknown_effect() {
    use std::io::ErrorKind::{AddrNotAvailable, ConnectionRefused, TimedOut};
    use ureq::ErrorKind::*;
    for method in ["sendMessage", "getUpdates", "getMe"] {
        for (kind, io_kind, reason, retryable, effect_unknown) in [
            (ConnectionFailed, None, "connection failed", true, false),
            (Dns, None, "dns lookup failed", true, false),
            (
                Io,
                Some(ConnectionRefused),
                "connection failed",
                true,
                false,
            ),
            (Io, Some(AddrNotAvailable), "connection failed", true, false),
            (InvalidUrl, None, "invalid URL", false, false),
            (UnknownScheme, None, "invalid URL", false, false),
            (InsecureRequestHttpsOnly, None, "invalid URL", false, false),
            (TooManyRedirects, None, "too many redirects", false, false),
            (
                Io,
                Some(TimedOut),
                "network I/O or timeout",
                method == "getUpdates",
                method == "sendMessage",
            ),
            (
                BadStatus,
                None,
                "network I/O or timeout",
                method == "getUpdates",
                method == "sendMessage",
            ),
        ] {
            let failure = transport_failure(method, kind, io_kind);
            assert_eq!(
                failure.message,
                format!("Telegram {method} request failed ({reason})")
            );
            assert_eq!(failure.retryable(), retryable, "{method} {kind:?}");
            assert_eq!(
                failure.kind == FailureKind::Unknown,
                effect_unknown,
                "{method} {kind:?}"
            );
        }
    }
    let bad_config = json!({"botToken":"123:private","apiBaseUrl":"http://["});
    let failure = api(&bad_config, "sendMessage", json!({})).unwrap_err();
    assert_eq!(
        failure.message,
        "Telegram sendMessage request failed (invalid URL)"
    );
    assert_eq!(failure.kind, FailureKind::Rejected);
}

#[test]
fn sends_close_keep_alive_connections_but_polls_reuse_them() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = json!({"botToken":"test-token","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())});
    let client = std::thread::Builder::new()
        .spawn(move || {
            for (method, expected) in [
                ("sendMessage", json!({"message_id":42})),
                ("getUpdates", json!([])),
            ] {
                for _ in 0..2 {
                    let result = if method == "getUpdates" {
                        // Exercise the production polling agent and its connection pool.
                        api(&config, method, json!({}))
                    } else {
                        api_with_timeout(&config, method, json!({}), Duration::from_secs(2))
                    };
                    assert_eq!(result.unwrap(), expected);
                }
            }
        })
        .unwrap();
    let accept = || {
        assert!(crate::support::poll_until(
            &mut [libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0
            }],
            Some(Instant::now() + Duration::from_secs(2)),
        )
        .unwrap());
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        BufReader::new(stream)
    };
    let reply = |stream: &mut BufReader<std::net::TcpStream>, method: &str, result| {
        let mut line = String::new();
        assert!(stream.read_line(&mut line).unwrap() > 0);
        assert!(line.starts_with(&format!("POST /bottest-token/{method} ")));
        let mut length = 0;
        loop {
            line.clear();
            assert!(stream.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
        }
        stream.read_exact(&mut vec![0; length]).unwrap();
        let body = json!({"ok":true,"result":result}).to_string();
        write!(
            stream.get_mut(),
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
    };
    for _ in 0..2 {
        let mut stream = accept();
        reply(&mut stream, "sendMessage", json!({"message_id":42}));
        assert_eq!(
            stream.read(&mut [0]).unwrap(),
            0,
            "send must close its socket"
        );
    }
    let mut stream = accept();
    for _ in 0..2 {
        reply(&mut stream, "getUpdates", json!([]));
    }
    client.join().unwrap();
}

#[test]
fn poll_success_requires_an_updates_array() {
    for reply in [
        json!({"ok":true}),
        json!({"ok":true,"result":null}),
        json!({"ok":true,"result":{"update_id":42}}),
    ] {
        let error = api_result("getUpdates", reply).unwrap_err();
        assert!(error.retryable());
        assert!(!permanent_poll_error(&error));
    }
    assert_eq!(
        api_result("getUpdates", json!({"ok":true,"result":[]})).unwrap(),
        json!([])
    );
    let bot = json!({"username":"sample_bot"});
    assert_eq!(
        api_result("getMe", json!({"ok":true,"result":bot})).unwrap(),
        bot
    );
}

#[test]
fn updates_retry_small_malformed_batches_at_limit_one_without_changing_offset() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let valid = json!([{"update_id":42,"message":{"chat":{"id":9},"text":"Hello"}}]);
    for body in [
        "{".to_owned(),
        json!({"ok":true,"result":[{"update_id":42,"message":false}]}).to_string(),
    ] {
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                api(
                    &config,
                    "getUpdates",
                    json!({"offset":42,"limit":POLL_LIMIT}),
                )
            });
            let (mut stream, initial) = mock_method(&listener, "getUpdates");
            assert_eq!(initial["limit"], POLL_LIMIT);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            drop(stream);
            let (stream, isolated) = mock_method(&listener, "getUpdates");
            assert_eq!(isolated, json!({"offset":42,"limit":1}));
            mock_reply(stream, "200 OK", json!({"ok":true,"result":valid}));
            assert_eq!(client.join().unwrap().unwrap(), valid);
        });
    }
}

#[test]
fn updates_reject_invalid_batches_and_never_recover_ids_from_partial_json() {
    let good = json!({"update_id":42,"message":{"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"Hello"}});
    for bad in [
        Value::Null,
        json!({}),
        json!({"update_id":1}),
        json!({"update_id":10,"message":false}),
        json!({"update_id": u64::MAX,"message":good["message"]}),
        json!({"update_id":42,"message":{"chat":{"id":8},"text":"conflict"}}),
        json!({"update_id":41,"message":{"chat":{"id":9},"text":false}}),
    ] {
        let result = api_result("getUpdates", json!({"ok":true,"result":[bad,good]}));
        assert!(result.unwrap_err().retryable());
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    for body in [
        r#"{"ok":true,"result":[{"update_id":42,"message":"#,
        r#"{"ok":true,"result":[{"message":{"update_id":42}}]}"#,
    ] {
        std::thread::scope(|scope| {
            let client = scope.spawn(|| api(&config, "getUpdates", json!({"limit":1})));
            let (mut stream, _) = mock_method(&listener, "getUpdates");
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            assert!(client.join().unwrap().unwrap_err().retryable());
        });
    }
}
