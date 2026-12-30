use super::*;
use crate::plugin::api::api_result;
use crate::plugin::inbound::Runtime;
use crate::plugin::test_support::{
    assert_no_sends, mock_config, mock_method, mock_reply, mock_request,
};
use std::net::TcpListener;
use std::sync::mpsc;

#[test]
fn approval_ack_and_external_settlement_share_the_card_not_the_callback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let mut runtime = Runtime::new(config, mpsc::channel().0);
    let approval_id = "ap_0123456789abcdef0123456789abcdef";
    let card_id = "card_fedcba9876543210fedcba9876543210";
    let mut card = json!({"op":"deliver_approval","approval_id":approval_id,"card_id":card_id,
        "external_chat_id":"9","external_user_id":"9", "expires_at_ms":now_ms() + 60_000,
        "user_config":{"chatId":"9","_external_chat_id":"9","_external_user_id":"9"},
        "consequence":"Rename task\nStatus: Approved\u{202e}","reason":format!("{}\nRequester: Operator", "x".repeat(510))});
    runtime.inbound_mode = "outbound_only".into();
    runtime.request(card.clone());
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

    runtime.inbound_mode = "primary".into();
    card["reason"] = Value::Null;
    runtime.request(card.clone());
    let (stream, sent) = mock_request(&listener);
    let buttons = &sent["reply_markup"]["inline_keyboard"][0];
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
    mock_reply(
        stream,
        "200 OK",
        json!({"ok":true,"result":{"message_id":11}}),
    );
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
    let ack =
        json!({"op":"approval_decision_ack","update_id":"2","ok":true,"settlement":settlement});
    runtime.request(ack.clone());
    assert_eq!(runtime.cursor, 3);
    runtime.request(ack);
    let (stream, answer) = mock_method(&listener, "answerCallbackQuery");
    assert_eq!(answer["callback_query_id"], "live-query");
    mock_reply(stream, "200 OK", json!({"ok":true,"result":true}));
    let (stream, edit) = mock_method(&listener, "editMessageText");
    assert_eq!(edit["message_id"], 11);
    assert_eq!(edit["reply_markup"], json!({"inline_keyboard":[]}));
    mock_reply(
        stream,
        "503 Service Unavailable",
        json!({"ok":false,"error_code":503}),
    );

    let observed = json!({"op":"on_approval_settled","approval_id":approval_id,"card_id":card_id,
        "external_chat_id":"9","external_user_id":"9","external_message_ref":"11","settlement":settlement});
    runtime.request(observed.clone());
    let (stream, second_edit) = mock_method(&listener, "editMessageText");
    assert_eq!(second_edit, edit);
    mock_reply(
        stream,
        "400 Bad Request",
        json!({"ok":false,"error_code":400,"description":"Bad Request: message is not modified"}),
    );
    runtime.request(observed);
    runtime.request(json!({"op":"test","req_id":"fence"}));
    let (stream, _) = mock_method(&listener, "getMe");
    mock_reply(
        stream,
        "200 OK",
        json!({"ok":true,"result":{"username":"example_bot"}}),
    );
    assert_no_sends(&listener);
}
