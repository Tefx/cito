use super::*;
use crate::plugin::api::api_result;
use crate::plugin::delivery::delivery;
use crate::plugin::test_support::{
    assert_no_sends, mock_config, mock_delivery, mock_reply, mock_request,
};
use std::net::TcpListener;
use std::time::Duration;

#[test]
fn mixed_rollover_orders_new_updates_and_retries_only_from_the_first_ack_gap() {
    let mut runtime = Runtime::new(json!({"botToken":"test"}), mpsc::channel().0);
    runtime.cursor = 500;
    runtime.last_update_ms = now_ms() - 604_800_000;
    let update = |n, date| json!({"update_id":n,"message":{"date":date,"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"Hello"}});
    let recent = now_ms() / 1000;
    let old = update(501, runtime.last_update_ms / 1000);
    let batch=api_result("getUpdates",json!({"ok":true,"result":[old,update(12,recent),update(10,recent),update(11,recent),update(10,recent)]})).unwrap();
    runtime.updates(batch, true);
    assert_eq!(runtime.cursor, 500);
    assert!(runtime.reply_chats.is_empty());
    assert!(!runtime.can_poll());
    let id = recent * 1000;
    runtime.request(json!({"op":"cursor_ack","req_id":id,"ok":false}));
    runtime.request(json!({"op":"cursor_ack","req_id":id-1,"ok":true}));
    assert_eq!(runtime.cursor, 500);
    runtime.request(json!({"op":"cursor_ack","req_id":id,"ok":true}));
    assert_eq!(runtime.reply_chats.len(), 3);
    assert_eq!(runtime.cursor, 0);
    runtime.request(json!({"op":"reply_ack","update_id":"12","ok":true}));
    assert_eq!(runtime.cursor, 0);
    runtime.request(json!({"op":"reply_ack","update_id":"11","ok":false,"retryable":true}));
    assert!(!runtime.can_poll());
    runtime.request(json!({"op":"reply_ack","update_id":"10","ok":true}));
    assert!(runtime.can_poll());
    assert_eq!(runtime.cursor, 11);
    assert_eq!(runtime.outbound.feedback_pending, 0);
    let retry = api_result(
        "getUpdates",
        json!({"ok":true,"result":[update(12,recent),update(11,recent),old]}),
    )
    .unwrap();
    runtime.updates(retry, false);
    assert!(!runtime.reply_chats.contains_key("501"));
    runtime.request(json!({"op":"reply_ack","update_id":"11","ok":true}));
    runtime.request(json!({"op":"reply_ack","update_id":"12","ok":true,"duplicate":true}));
    assert_eq!(runtime.cursor, 13);

    // A dated crossing unlocks later callbacks in the same page, but a
    // retry before that crossing must leave the replay checkpoint protected.
    let crossing =
        json!([update(499,recent), update(500,recent), {"update_id":501,"callback_query":{}}]);
    runtime.updates(crossing.clone(), false);
    runtime.request(json!({"op":"reply_ack","update_id":"500","ok":false,"retryable":true}));
    runtime.request(json!({"op":"reply_ack","update_id":"499","ok":true}));
    assert_eq!(runtime.cursor, 500);
    assert_eq!(runtime.legacy_cursor, Some(500));
    assert_eq!(runtime.cutoff_ms, Some(recent * 1000 - 1));
    runtime.updates(crossing, false);
    runtime.request(json!({"op":"reply_ack","update_id":"500","ok":true}));
    assert_eq!(runtime.cursor, 502);
    assert_eq!((runtime.cutoff_ms, runtime.legacy_cursor), (None, None));
}

#[test]
fn busy_destination_preserves_pair_reply_and_unsupported_message_feedback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(config.clone(), tx);
    let state = runtime.outbound.state.clone();
    std::thread::scope(|scope| {
        let delivery = scope.spawn(|| {
            delivery(
                &config,
                &mock_delivery("Hold the destination"),
                Some(&state),
            )
        });
        let (held, _) = mock_request(&listener);
        let mut updates = vec![];
        for (n, mut message) in [
            json!({"text":"/start cito-test"}),
            json!({"text":"Reply"}),
            json!({"external_reply":{"message_id":42},"text":"Other chat"}),
            json!({"contact":{}}),
            json!({"location":{}}),
        ]
        .into_iter()
        .enumerate()
        {
            message["chat"] = json!({"id":123,"type":"private"});
            message["from"] = json!({"id":123});
            updates.push(json!({"update_id":n+1,"message":message}));
        }
        runtime.updates(
            api_result("getUpdates", json!({"ok":true,"result":updates})).unwrap(),
            false,
        );
        assert_eq!(runtime.reply_chats.len(), 1);
        runtime.request(json!({"op":"pair_ack","code":"cito-test","ok":true,"owner_user":"alice"}));
        runtime.request(
            json!({"op":"reply_ack","update_id":"2","ok":false,"error":"Target unavailable"}),
        );
        assert_eq!(runtime.cursor, 6);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        mock_reply(held, "200 OK", json!({"ok":true,"result":{"message_id":1}}));
        assert_eq!(delivery.join().unwrap()["ok"], true);
        for text in [
            "another chat",
            "can’t forward contacts or locations",
            "can’t forward contacts or locations",
            "Paired with Cito as @alice",
            "I couldn’t send that reply.\nTarget unavailable",
        ] {
            let (stream, msg) = mock_request(&listener);
            assert_eq!(msg["chat_id"], "123");
            assert!(msg["text"].as_str().unwrap().contains(text));
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":2}}),
            );
            assert!(matches!(
                rx.recv_timeout(Duration::from_secs(1)),
                Ok(Event::FeedbackDone)
            ));
        }
    });
    assert_no_sends(&listener);
}

#[test]
fn feedback_cooldown_does_not_hold_the_next_chat() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(config.clone(), tx);
    runtime
        .outbound
        .confirm(&config, "123".into(), "First chat".into());
    let (stream, body) = mock_request(&listener);
    assert_eq!(body["chat_id"], "123");
    mock_reply(
        stream,
        "429 Too Many Requests",
        json!({"ok":false,"error_code":429,"parameters":{"retry_after":30}}),
    );
    runtime
        .outbound
        .confirm(&config, "222".into(), "Second chat".into());
    let (stream, body) = mock_request(&listener);
    assert_eq!(body["chat_id"], "222");
    mock_reply(
        stream,
        "200 OK",
        json!({"ok":true,"result":{"message_id":1}}),
    );
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(1)),
        Ok(Event::FeedbackDone)
    ));
    assert_no_sends(&listener);
}

#[test]
fn startup_identity_gap_does_not_consume_addressed_start_or_move_rollover_clock() {
    let mut runtime = Runtime::new(json!({"botToken":"111:first"}), mpsc::channel().0);
    let recent = now_ms() / 1000;
    let start = json!({"update_id":11,"message":{"chat":{"id":9,"type":"private"},"from":{"id":9},"text":"/start@ExampleBot","date":recent}});
    runtime.cursor = 10;
    runtime.last_update_ms = (recent - 604_800) * 1000;
    let delayed = json!({"update_id":10,"callback_query":{"message":{"date":recent - 604_800}}});
    runtime.updates(json!([delayed, start]), true);
    assert_eq!(runtime.cursor, 11);
    assert!(runtime.rollover_probe(now_ms()));
    assert!(runtime.reply_chats.is_empty());
    runtime
        .outbound
        .state
        .lock()
        .unwrap()
        .set_bot_username("111".into(), "ExampleBot".into());
    runtime.updates(json!([start]), false);
    assert!(runtime.reply_chats.contains_key("11"));
    runtime.request(json!({"op":"reply_ack","update_id":"11","ok":true}));
    assert_eq!(runtime.cursor, 12);
}

#[test]
fn addressed_start_requires_the_current_verified_bot() {
    let mut runtime = Runtime::new(json!({"botToken":"111:first"}), mpsc::channel().0);
    let message = |suffix: &str, code: &str| json!({"message":{"chat":{"id":9,"type":"private"},"from":{"id":9},"text":format!("/start@{suffix} {code}")}});
    for bot in [None, Some("222"), Some("111")] {
        if let Some(bot) = bot {
            runtime
                .outbound
                .state
                .lock()
                .unwrap()
                .set_bot_username(bot.into(), "ExampleBot".into());
        }
        for code in ["", "cito-pair"] {
            for suffix in ["", "other", "ExampleBot@other", "examplebot"] {
                let accepted = bot == Some("111") && suffix == "examplebot";
                assert_eq!(
                    runtime.update(&message(suffix, code), 1).unwrap().is_some(),
                    accepted
                );
            }
        }
    }
    assert_eq!(runtime.pair_chats.len(), 1);
    assert_eq!(runtime.reply_chats.len(), 1);
}
#[test]
fn idempotent_pairing_receipt_and_one_week_update_id_rollover() {
    let mut runtime = Runtime::new(json!({"botToken":"111:first"}), mpsc::channel().0);
    runtime.cursor = 500_000_000;
    runtime.last_update_ms = now_ms() - 604_800_000;
    // A low ID is ignored until polling without the old offset after inactivity.
    let recent = now_ms() / 1000;
    let batch = json!([
        {"update_id":100,"message":{"date":recent,"chat":{"id":9,"type":"private"},"from":{"id":9,"username":"alice"},"text":"/start cito-rollover"}}
    ]);
    assert!(!runtime.rollover_probe(runtime.last_update_ms + 60_000));
    runtime.updates(batch.clone(), false);
    assert_eq!(runtime.cursor, 500_000_000);
    assert!(runtime.rollover_probe(now_ms()));
    runtime.updates(batch, true);
    assert_eq!(runtime.cursor, 500_000_000);
    runtime.request(json!({"op":"cursor_ack","req_id":recent*1000,"ok":true}));
    assert_eq!(runtime.cursor, 0);
    assert!(runtime.pair_chats.contains_key("cito-rollover"));
    // Replay idempotent pairing receipt (duplicate: true) advances cursor without error.
    runtime.request(json!({"op":"pair_ack","code":"cito-rollover","ok":true,"duplicate":true,"owner_user":"alice"}));
    assert!(!runtime.pair_chats.contains_key("cito-rollover"));
    assert_eq!(runtime.cursor, 101);
}
#[test]
fn malformed_thread_does_not_emit_an_unthreaded_reply_or_hold_the_cursor() {
    let mut runtime = Runtime::new(json!({}), mpsc::channel().0);
    let mut message = json!({"chat":{"id":9,"type":"private"},"from":{"id":9},"caption":"Reply"});
    for (n, malformed) in [
        Value::Null,
        json!({}),
        json!({"message_id":" "}),
        json!({"message_id":0}),
        json!({"message_id":-1}),
    ]
    .into_iter()
    .enumerate()
    {
        message["reply_to_message"] = malformed;
        runtime.updates(json!([{"update_id":n,"message":message}]), false);
        assert_eq!(runtime.cursor, n as u64 + 1);
        assert!(runtime.reply_chats.is_empty());
    }
    message["text"] = json!("/start cito-test");
    assert!(runtime.update(&json!({"message":message}), 9).is_err());
    assert!(runtime.pair_chats.is_empty());
    message.as_object_mut().unwrap().remove("text");
    message["reply_to_message"] = json!({"message_id":12});
    assert_eq!(
        runtime
            .update(&json!({"message":message}), 10)
            .unwrap()
            .as_deref(),
        Some("10")
    );
    message.as_object_mut().unwrap().remove("reply_to_message");
    assert_eq!(
        runtime
            .update(&json!({"message":message}), 11)
            .unwrap()
            .as_deref(),
        Some("11")
    );
}

#[test]
fn configure_retains_monotonic_cursor_and_ack_without_keyboard_is_noop() {
    let mut runtime = Runtime::new(json!({"botToken":"first"}), mpsc::channel().0);
    runtime.cursor = 20;
    runtime.request(json!({"op":"configure","hub_config":{"botToken":"first"},"cursor":"10"}));
    assert_eq!(runtime.cursor, 20);
    runtime.pending.push_back(Pending {
        cursor: 21,
        outcome: UpdateOutcome::Awaiting("pending".into()),
    });
    runtime.request(json!({"op":"configure","hub_config":{"botToken":"first"},"cursor":"30","cursor_cutoff_ms":1000,"cursor_legacy_cursor":500}));
    assert_eq!(runtime.cursor, 30);
    assert_eq!(
        (runtime.cutoff_ms, runtime.legacy_cursor),
        (Some(1000), Some(500))
    );
    assert_eq!(runtime.pending.len(), 1);
    runtime.request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":"999"}));
    assert_eq!(runtime.cursor, 0);
    assert_eq!((runtime.cutoff_ms, runtime.legacy_cursor), (None, None));
    assert!(runtime.pending.is_empty());
    assert!(runtime
        .request(json!({"op":"on_acked","user_config":{"chatId":"1"},"external_msg_ids":["7"]})));
    assert_eq!(runtime.cursor, 0);
    assert!(runtime.can_poll());
    runtime.request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":30,"inbound_mode":"outbound_only"}));
    assert!(!runtime.can_poll());
    assert_eq!(runtime.cursor, 30);
    runtime.request(json!({"op":"configure","hub_config":{"botToken":"second"},"cursor":10}));
    assert!(runtime.can_poll());
    assert_eq!(runtime.cursor, 30);
}
