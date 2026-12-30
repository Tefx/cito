use super::*;
use crate::plugin::inbound::Runtime;
use crate::plugin::test_support;
use std::io;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn rpc_shares_one_deadline_and_skips_expired_queue_work() {
    use std::io::Write;
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = test_support::mock_config(&listener);
    let reply = std::thread::scope(|threads| {
        let client = threads.spawn(|| {
            let req = json!({"op":"test","req_id":"bounded","user_config":{"chatId":"123"},"control_deadline_ms":now_ms()+3000});
            rpc(&config, &req, None)
        });
        let (get_me, _) = test_support::mock_method(&listener, "getMe");
        std::thread::sleep(Duration::from_millis(1500));
        test_support::mock_reply(
            get_me,
            "200 OK",
            json!({"ok":true,"result":{"username":"sample_bot"}}),
        );
        let (mut send_message, _) = test_support::mock_method(&listener, "sendMessage");
        // The reply misses the shared deadline but would fit a fresh 3 s budget.
        std::thread::sleep(Duration::from_millis(2000));
        let body = json!({"ok":true,"result":{"message_id":42}}).to_string();
        if let Err(error) = write!(
            send_message,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ) {
            assert!(
                matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                ),
                "{error}"
            );
        }
        client.join().unwrap()
    });
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["req_id"], "bounded");
    assert_eq!(reply["error"], "Control request deadline exceeded");
    assert_eq!(reply["effect_unknown"], true);
    let expired = rpc(
        &config,
        &json!({"op":"test","user_config":{"chatId":"123"},"control_deadline_ms":now_ms()-1}),
        None,
    );
    assert_eq!(expired["ok"], false);
    assert_eq!(expired["error"], "Control request deadline exceeded");
    test_support::assert_no_sends(&listener);
}

#[test]
fn test_pair_and_reply_notices_share_the_utf16_limit() {
    use test_support::{assert_no_sends, mock_config, mock_method, mock_reply};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let value = "😀".repeat(2050);
    std::thread::scope(|threads| {
        let worker = threads.spawn(|| {
            let (stream, _) = mock_method(&listener, "getMe");
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"username":"sample_bot"}}),
            );
            for prefix in [
                "Cito test message for @",
                "Paired with Cito as @",
                "I couldn’t send that reply.\n",
            ] {
                let mut text = String::new();
                for _ in 0..2 {
                    let (stream, body) = mock_method(&listener, "sendMessage");
                    let chunk = body["text"].as_str().unwrap();
                    assert!(chunk.encode_utf16().count() <= 4096);
                    text.push_str(chunk);
                    mock_reply(
                        stream,
                        "200 OK",
                        json!({"ok":true,"result":{"message_id":42}}),
                    );
                }
                assert_eq!(text, format!("{prefix}{value}"));
            }
        });
        let reply = rpc(
            &config,
            &json!({"op":"test","user":value,"user_config":{"chatId":"123"}}),
            None,
        );
        assert_eq!(reply["ok"], true, "{reply}");

        let mut runtime = Runtime::new(config.clone(), mpsc::channel().0);
        let update = |text| json!({"message":{"chat":{"type":"private","id":123},"from":{"id":123},"text":text}});
        runtime.update(&update("/start cito-code"), 1).unwrap();
        runtime.request(json!({"op":"pair_ack","code":"cito-code","ok":true,"owner_user":value}));
        runtime.update(&update("Reply"), 2).unwrap();
        runtime.request(json!({"op":"reply_ack","update_id":"2","ok":false,"error":value}));
        worker.join().unwrap();
    });
    assert_no_sends(&listener);
}
