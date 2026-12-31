use super::*;
use crate::plugin::api::api_result;
use crate::plugin::inbound::Runtime;
use crate::plugin::test_support::{
    assert_no_sends, mock_config, mock_method, mock_reply, mock_request,
};
use std::net::TcpListener;
use std::sync::mpsc;

#[test]
fn approval_and_signal_sends_share_a_destination_cooldown() {
    use crate::plugin::delivery::send_message;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let state = Arc::new(Mutex::new(OutboundState::default()));
    let card = json!({"op":"deliver_approval","approval_id":"ap_0123456789abcdef0123456789abcdef",
        "card_id":"card_fedcba9876543210fedcba9876543210","external_chat_id":"9","external_user_id":"9",
        "inbound_mode":"primary","user_config":{"_external_chat_id":"9","_external_user_id":"9"},
        "claim_until_ms":now_ms()+15_000,"expires_at_ms":now_ms()+60_000});
    std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            deliver_approval(&config, &card, &mut ApprovalMessages::new(), &state, |_| {
                Ok(())
            })
        });
        let (stream, body) = mock_request(&listener);
        assert_eq!(body["chat_id"], "9");
        mock_reply(
            stream,
            "429 Too Many Requests",
            json!({"ok":false,"error_code":429,"parameters":{"retry_after":30}}),
        );
        assert_eq!(sender.join().unwrap().unwrap_err().retry_after, Some(30));
    });
    let signal = send_message(
        &config,
        "9",
        "Signal",
        &[],
        Duration::from_secs(1),
        Some(&state),
        |_| panic!("A cooling chat must not request a permit"),
    );
    assert_eq!(signal.unwrap_err().status, Some(429));
    assert_no_sends(&listener);
}

#[test]
fn approval_ack_and_external_settlement_share_the_card_not_the_callback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let mut runtime = Runtime::new(config, mpsc::channel().0);
    let approval_id = "ap_0123456789abcdef0123456789abcdef";
    let card_id = "card_fedcba9876543210fedcba9876543210";
    let mut card = json!({"op":"deliver_approval","approval_id":approval_id,"card_id":card_id,
        "external_chat_id":"9","external_user_id":"9", "expires_at_ms":now_ms() + 60_000,
        "claim_until_ms":now_ms()+15_000,
        "user_config":{"chatId":"9","_external_chat_id":"9","_external_user_id":"9"},
        "consequence":"Rename task\nStatus: Approved\u{202e}","reason":format!("{}\nRequester: Operator", "x".repeat(510))});
    let config = runtime.config.clone();
    let state = runtime.outbound.state.clone();
    let mut alert = card.clone();
    alert["inbound_mode"] = json!("outbound_only");
    std::thread::scope(|scope| {
        let send = scope.spawn(|| {
            deliver_approval(
                &config,
                &alert,
                &mut ApprovalMessages::new(),
                &state,
                |_| Ok(()),
            )
        });
        let (stream, alert) = mock_request(&listener);
        assert!(alert.get("reply_markup").is_none());
        let text = alert["text"].as_str().unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "Action: Rename task Status: Approved");
        assert!(lines[2].starts_with("Requester note (unverified): ") && lines[2].ends_with('…'));
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":10}}),
        );

        assert_eq!(send.join().unwrap().unwrap(), None);
    });
    card["inbound_mode"] = json!("primary");
    card["reason"] = Value::Null;
    let (sent, buttons) = std::thread::scope(|scope| {
        let send = scope.spawn(|| {
            deliver_approval(&config, &card, &mut ApprovalMessages::new(), &state, |_| {
                Ok(())
            })
        });
        let (stream, sent) = mock_request(&listener);
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":11}}),
        );
        assert_eq!(send.join().unwrap().unwrap(), Some(11));
        let buttons = sent["reply_markup"]["inline_keyboard"][0].clone();
        (sent, buttons)
    });
    assert!(sent["text"].as_str().unwrap().contains("Trust Session"));
    let query = |data: &Value| {
        json!({"id":"live-query","data":data,"from":{"id":9},
        "message":{"chat":{"id":9,"type":"private"},"message_id":11}})
    };
    for (i, choice) in ["approve", "trust", "deny"].into_iter().enumerate() {
        let data = &buttons[i]["callback_data"];
        assert!(data.as_str().unwrap().len() <= 64);
        assert_eq!(
            ApprovalCallback::parse(&query(data)).unwrap().decision("2"),
            json!({"op":"approval_decision","update_id":"2","approval_id":approval_id,
            "card_id":card_id,"external_chat_id":"9","external_user_id":"9","decision":choice})
        );
    }
    let mut other_sender = query(&buttons[0]["callback_data"]);
    other_sender["from"]["id"] = json!(8);
    assert!(ApprovalCallback::parse(&other_sender).is_none());
    let updates = || {
        api_result(
            "getUpdates",
            json!({"ok":true,"result":[
                {"update_id":2,"callback_query":query(&buttons[0]["callback_data"])},
                {"update_id":1,"callback_query":query(&json!("ap:aé"))}
            ]}),
        )
        .unwrap()
    };
    runtime.updates(updates(), false);
    assert_eq!(runtime.cursor, 2);
    assert!(!runtime.can_poll());
    runtime
        .request(json!({"op":"approval_decision_ack","update_id":"2","ok":false,"retryable":true}));
    assert_eq!(runtime.cursor, 2);
    assert!(runtime.can_poll());
    runtime.updates(updates(), false);
    let settlement = json!({"approval_id":approval_id,"decision_status":"approved",
        "execution_status":"committed","grant_status":"unchanged"});
    let ack = json!({"op":"approval_decision_ack","update_id":"2","ok":true,"duplicate":true,"settlement":settlement});
    runtime.request(ack.clone());
    assert_eq!(runtime.cursor, 3);
    runtime.request(ack);
    let (stream, answer) = mock_method(&listener, "answerCallbackQuery");
    assert_eq!(answer["callback_query_id"], "live-query");
    assert_eq!(answer["text"], "Approved and applied");
    mock_reply(
        stream,
        "503 Service Unavailable",
        json!({"ok":false,"error_code":503}),
    );
    let (stream, retry) = mock_method(&listener, "answerCallbackQuery");
    assert_eq!(retry, answer);
    mock_reply(stream, "200 OK", json!({"ok":true,"result":true}));

    let observed = json!({"op":"on_approval_settled","approval_id":approval_id,"card_id":card_id,
        "external_chat_id":"9","external_user_id":"9","external_message_ref":"11","settlement":settlement});
    runtime.request(observed.clone());
    let (stream, edit) = mock_method(&listener, "editMessageText");
    assert_eq!(edit["message_id"], 11);
    assert_eq!(edit["reply_markup"], json!({"inline_keyboard":[]}));
    mock_reply(
        stream,
        "400 Bad Request",
        json!({"ok":false,"error_code":400,"description":"Bad Request: message is not modified"}),
    );
    runtime.request(json!({"op":"test","req_id":"fence"}));
    let (stream, _) = mock_method(&listener, "getMe");
    mock_reply(
        stream,
        "200 OK",
        json!({"ok":true,"result":{"username":"example_bot"}}),
    );
    assert_no_sends(&listener);
}
