use super::*;
use crate::plugin::formatting::render_message;
use crate::plugin::inbound::Runtime;
use crate::plugin::test_support::{
    assert_no_sends, mock_config, mock_delivery, mock_reply, mock_request,
};
use std::io::Write;
use std::net::TcpListener;

#[test]
fn chunk_zero_rejection_and_transport_drop_have_distinct_outcomes() {
    for (status, body, unknown, retry_after) in [
        (
            "429 Too Many Requests",
            Some(json!({"ok":false,"error_code":429,"parameters":{"retry_after":30}})),
            false,
            json!(30),
        ),
        (
            "503 Service Unavailable",
            Some(json!({"ok":false,"error_code":503})),
            false,
            Value::Null,
        ),
        (
            "502 Bad Gateway",
            Some(json!("gateway response")),
            true,
            Value::Null,
        ),
        (
            "400 Bad Request",
            Some(json!("proxy response")),
            true,
            Value::Null,
        ),
        (
            "400 Bad Request",
            Some(json!({"ok":false,"error_code":408})),
            true,
            Value::Null,
        ),
        (
            "408 Request Timeout",
            Some(json!({"ok":false})),
            true,
            Value::Null,
        ),
        ("408 Request Timeout", Some(Value::Null), true, Value::Null),
        ("200 OK", None, true, Value::Null),
        ("429 Too Many Requests", None, true, Value::Null),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let request = mock_delivery(&"😀".repeat(2100));
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (mut stream, sent) = mock_request(&listener);
            assert_eq!(sent["text"], format!("Sender\n\n{}", "😀".repeat(2040)));
            if let Some(body) = body {
                mock_reply(stream, status, body);
            } else {
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 500\r\nConnection: close\r\n\r\n{{\"ok\":").unwrap();
                drop(stream);
            }
            let terminal = client.join().unwrap();
            assert_eq!(terminal["ok"], false, "{terminal}");
            assert_eq!(terminal["effect_unknown"], unknown, "{terminal}");
            assert_eq!(terminal["retryable"], !unknown, "{terminal}");
            assert_eq!(terminal["retry_after"], retry_after);
            assert_eq!(terminal["external_msg_ids"], json!([]));
            if !unknown {
                // Another destination can report its own refusal while the
                // first terminal receipt is still awaiting a Hub commit.
                let mut other = mock_delivery("Other destination");
                other["config"]["chatId"] = json!("987");
                other["signal"]["signal_id"] = json!("other-signal");
                let (config, state) = (&config, &state);
                let other = scope.spawn(move || delivery(config, &other, Some(state)));
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent["chat_id"], "987");
                mock_reply(
                    stream,
                    "403 Forbidden",
                    json!({"ok":false,"error_code":403}),
                );
                assert_eq!(other.join().unwrap()["effect_unknown"], false);
            }
            let mut replay = request.clone();
            replay["delivery_id"] = json!("replacement-reservation");
            replay["unsettled_retry"] = json!(true);
            let repeated = delivery(&config, &replay, Some(&state));
            assert_eq!(repeated["effect_unknown"], unknown);
            if !unknown {
                assert_eq!(repeated["error"], terminal["error"]);
                assert_eq!(repeated["retry_after"], retry_after);
            }
        });
        assert_no_sends(&listener);
    }
}

#[test]
fn every_part_and_entity_fallback_requires_a_fresh_delivery_permit() {
    for fallback in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let mut runtime = Runtime::new(config.clone(), mpsc::channel().0);
        let state = runtime.outbound.state.clone();
        let mut request = mock_delivery(&"a".repeat(5000));
        request["binding_generation"] = json!(7);
        let mut checks = 0;
        std::thread::scope(|scope| {
            let server = scope.spawn(|| {
                let (stream, _) = mock_request(&listener);
                if fallback {
                    mock_reply(stream,"400 Bad Request",json!({"ok":false,"error_code":400,"description":"Bad Request: can't parse entities"}));
                } else {
                    mock_reply(stream,"200 OK",json!({"ok":true,"result":{"message_id":51}}));
                }
            });
            let terminal = delivery_with_emit(&config, &request, Some(&state), |frame| {
                if frame["op"] == "delivery_check" {
                    assert_eq!(frame["binding_generation"], 7);
                    checks += 1;
                    runtime.request(
                        json!({"op":"delivery_permit","delivery_id":"stale","allowed":true}),
                    );
                    runtime.request(json!({"op":"delivery_permit","delivery_id":frame["delivery_id"],"allowed":checks==1}));
                }
                Ok(())
            });
            server.join().unwrap();
            assert_eq!(checks, 2);
            assert_eq!(terminal["ok"], false);
            assert_eq!(terminal["deferred"], true);
            assert_eq!(
                terminal["external_msg_ids"],
                if fallback { json!([]) } else { json!(["51"]) }
            );
        });
        assert_no_sends(&listener);
    }
}

#[test]
fn hub_prefix_resumes_formatted_chunks_and_settles_the_snapshot() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let state = Arc::new(Mutex::new(OutboundState::default()));
    let mut request = mock_delivery(&format!("**{}**\n{}", "a".repeat(2999), "😀".repeat(1800)));
    let first = std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            delivery_with_emit(&config, &request, Some(&state), |frame| {
                if frame["progress"] == true {
                    Ok(())
                } else {
                    Err(io::ErrorKind::BrokenPipe.into())
                }
            })
        });
        let (stream, sent) = mock_request(&listener);
        assert!(sent["text"].as_str().unwrap().ends_with('\n'));
        assert!(sent["entities"].is_array());
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":71}}),
        );
        let (stream, sent) = mock_request(&listener);
        assert_eq!(sent, json!({"chat_id":"123","text":"😀".repeat(1800)}));
        mock_reply(
            stream,
            "408 Request Timeout",
            json!({"ok":false,"error_code":408}),
        );
        client.join().unwrap()
    });
    assert_eq!(first["retryable"], true);
    assert_eq!(first["external_msg_ids"], json!(["71"]));
    assert_eq!(
        state
            .lock()
            .unwrap()
            .unsettled
            .as_ref()
            .unwrap()
            .sent_msg_ids,
        ["71"]
    );

    request["delivery_id"] = json!("retry");
    request["claim_until_ms"] = json!(now_ms() + 5_000);
    let fenced = delivery_with_emit(&config, &request, Some(&state), |_| {
        Err(io::ErrorKind::BrokenPipe.into())
    });
    assert_eq!(fenced["effect_unknown"], true);
    assert_eq!(fenced["external_msg_ids"], json!([]));

    request["already_sent_ids"] = first["external_msg_ids"].clone();
    assert_eq!(
        delivery(&config, &request, Some(&state))["effect_unknown"],
        true
    );
    request["retry_safe"] = json!(true);
    std::thread::scope(|scope| {
        let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
        let (stream, sent) = mock_request(&listener);
        assert_eq!(sent, json!({"chat_id":"123","text":"😀".repeat(1800)}));
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":72}}),
        );
        let terminal = client.join().unwrap();
        assert_eq!(terminal["ok"], true);
        assert_eq!(terminal["external_msg_ids"], json!(["71", "72"]));
    });
    let mut state = state.lock().unwrap();
    assert!(state.unsettled.as_ref().unwrap().pipe_reported);
    state.on_delivery_settled(&config, &json!({"principal_id":"bob","signal_id":"signal"}));
    assert!(state.unsettled.is_some());
    state.on_delivery_settled(
        &config,
        &json!({"principal_id":"alice","signal_id":"signal"}),
    );
    assert!(state.unsettled.is_none());
    assert_no_sends(&listener);
}

#[test]
fn replay_reports_confirmed_chunks_missing_from_the_hub_prefix() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let state = Arc::new(Mutex::new(OutboundState::default()));
    let mut request = mock_delivery(&"a".repeat(5000));
    let progress = std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            let mut frames = Vec::new();
            delivery_with_emit(&config, &request, Some(&state), |frame| {
                frames.push(frame.clone());
                Ok(())
            });
            frames
        });
        for message_id in [1, 2] {
            let (stream, _) = mock_request(&listener);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":message_id}}),
            );
        }
        let frames = client.join().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0]["progress"], true);
        assert_eq!(frames[0]["external_msg_ids"], json!(["1"]));
        assert_eq!(frames[1]["ok"], true);
        assert_eq!(frames[1]["external_msg_ids"], json!(["1", "2"]));
        frames[0]["external_msg_ids"].clone()
    });
    request["delivery_id"] = json!("replay");
    request["unsettled_retry"] = json!(true);
    request["already_sent_ids"] = progress;
    let replay = delivery(&config, &request, Some(&state));
    assert_eq!(replay["ok"], true);
    assert_eq!(replay["external_msg_ids"], json!(["1", "2"]));
    let mut sibling = request.clone();
    sibling["signal"]["signal_id"] = json!("evicted-sibling");
    sibling["delivery_id"] = json!("sibling-replay");
    let lost = delivery(&config, &sibling, Some(&state));
    assert_eq!(lost["effect_unknown"], true);
    assert_eq!(lost["external_msg_ids"], sibling["already_sent_ids"]);
    let mut state = state.lock().unwrap();
    assert!(state.unsettled.as_ref().unwrap().pipe_reported);
    for stale_id in [json!("test"), json!(""), Value::Null] {
        state.on_delivery_settled(
            &config,
            &json!({"op":"delivery_settled","delivery_id":stale_id,"principal_id":"alice","signal_id":"signal"}),
        );
        assert_eq!(state.unsettled.as_ref().unwrap().delivery_id, "replay");
    }
    state.on_delivery_settled(
        &config,
        &json!({"op":"delivery_settled","delivery_id":replay["delivery_id"]}),
    );
    assert!(state.unsettled.is_none());
    assert_no_sends(&listener);
}

#[test]
fn only_matching_ack_clears_an_unreported_unknown_chunk() {
    for seq in [None, Some(2)] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let mut request = mock_delivery("first");
        if let Some(seq) = seq {
            request["seq"] = json!(seq);
        }
        std::thread::scope(|scope| {
            let client = scope.spawn(|| {
                delivery_with_emit(&config, &request, Some(&state), |_| {
                    Err(io::ErrorKind::BrokenPipe.into())
                })
            });
            drop(mock_request(&listener));
            assert_eq!(client.join().unwrap()["effect_unknown"], true);
        });
        let mut other = mock_delivery("second");
        other["signal"]["signal_id"] = json!("other");
        let blocked = delivery(&config, &other, Some(&state));
        assert_eq!(blocked["retryable"], true);
        assert_eq!(blocked["effect_unknown"], false);

        let mut ack = json!({"op":"on_acked","principal_id":"bob","user_config":{"chatId":"123"},"signal_ids":["signal"]});
        let mut state = state.lock().unwrap();
        state.on_acked(&config, &ack);
        let snapshot = state.unsettled.as_ref().unwrap();
        assert!(snapshot.sent_msg_ids.is_empty());
        assert_eq!(
            snapshot.outcome.as_ref().unwrap_err().kind,
            FailureKind::Unknown
        );
        ack["principal_id"] = json!("alice");
        if let Some(seq) = seq {
            ack["seqs"] = json!([seq - 1]);
            state.on_acked(&config, &ack);
            assert!(
                state.unsettled.is_some(),
                "an older signal with the same ID is unrelated"
            );
            ack["seqs"] = json!([seq]);
        }
        state.on_acked(&config, &ack);
        assert!(state.unsettled.is_none());
        assert_no_sends(&listener);
    }
}

#[test]
fn retries_rejected_entities_once_and_keeps_chat_reserved() {
    for (first, plain_reply, unverified) in [
        (
            "Bad Request: can't parse entities",
            Some(("200 OK", json!({"ok":true,"result":{"message_id":42}}))),
            false,
        ),
        (
            "Bad Request: can't parse entities",
            Some((
                "400 Bad Request",
                json!({"ok":false,"description":"Invalid request to /bottesting:secret/sendMessage after fallback"}),
            )),
            false,
        ),
        ("Bad Request: chat not found", None, true),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        std::thread::scope(|scope| {
            let client =
                scope.spawn(|| delivery(&config, &mock_delivery("**hello**"), Some(&state)));
            let (stream, formatted) = mock_request(&listener);
            assert_eq!(
                formatted,
                json!({"chat_id":"123","text":"Sender\n\nhello","entities":[
                    {"type":"bold","offset":0,"length":6},{"type":"bold","offset":8,"length":5}
                ]})
            );
            mock_reply(
                stream,
                "400 Bad Request",
                json!({"ok":false,"error_code":400,"description":first}),
            );
            let mut success = false;
            if let Some((status, response)) = plain_reply {
                let (stream, plain) = mock_request(&listener);
                assert_eq!(plain, json!({"chat_id":"123","text":formatted["text"]}));
                let sibling = send_message(
                    &config,
                    "123",
                    "sibling",
                    &[],
                    Duration::from_millis(500),
                    Some(&state),
                    |_| Ok(()),
                )
                .unwrap_err();
                assert!(sibling.retryable() && sibling.message.contains("active send"));
                success = status == "200 OK";
                mock_reply(stream, status, response);
            }
            let result = client.join().unwrap();
            assert_eq!(result["ok"], success);
            assert!(result.get("delivery_unverified").is_none());
            if success {
                assert_eq!(result["external_msg_ids"], json!(["42"]));
            } else if unverified {
                assert_eq!(
                    result["error"],
                    "Telegram sendMessage HTTP 400: Bad Request: chat not found Delivery unverified: send /start to the bot or click Send Test to verify delivery."
                );
            } else {
                assert_eq!(
                    result["error"],
                    "Telegram sendMessage HTTP 400: Telegram rejected the request"
                );
            }
            let mut settled = state.lock().unwrap();
            assert!(settled.in_flight.is_empty());
            assert_eq!(settled.remaining_cooldown("testing", "123"), None);
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        });
    }
}

#[test]
fn entity_fallback_does_not_reset_the_send_deadline() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let (text, entities) = render_message("sender", "hello");
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            tx.send(send_message(
                &config,
                "123",
                &text,
                &entities,
                Duration::from_millis(800),
                None,
                |_| Ok(()),
            ))
            .unwrap();
        });
        let (stream, _) = mock_request(&listener);
        std::thread::sleep(Duration::from_millis(400));
        mock_reply(
            stream,
            "400 Bad Request",
            json!({"ok":false,"error_code":400,"description":"Bad Request: can't parse entities"}),
        );
        let (stream, body) = mock_request(&listener);
        assert!(body.get("entities").is_none());
        // The plain attempt has at most 400ms left, not a fresh 800ms.
        let outcome = rx.recv_timeout(Duration::from_millis(600));
        drop(stream);
        assert_eq!(outcome.unwrap().unwrap_err().kind, FailureKind::Unknown);
    });
}

#[test]
fn legacy_emoji_prefix_resumes_at_the_same_body_and_entity_boundary() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let already_sent = format!("{}😀", "a".repeat(4072));
    let tail = format!("{} end", "🚀".repeat(30));
    let mut request = mock_delivery(&format!("**{already_sent}{tail}**"));
    request["signal"]["from"] = json!({"title":"Review","host_name":"desk.local"});
    // v0.32.0 emitted this body prefix after `Cito · Review · desk\n\n`
    // before the second POST was rejected. Only its ID survives on the Hub.
    request["retry_safe"] = json!(true);
    request["already_sent_ids"] = json!(["101"]);
    std::thread::scope(|scope| {
        let client = scope.spawn(|| delivery(&config, &request, None));
        let (stream, sent) = mock_request(&listener);
        assert_eq!(
            sent,
            json!({"chat_id":"123","text":tail,"entities":[
                {"type":"bold","offset":0,"length":64}
            ]})
        );
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":102}}),
        );
        let outcome = client.join().unwrap();
        assert_eq!(outcome["ok"], true);
        assert_eq!(outcome["external_msg_ids"], json!(["101", "102"]));
    });
    assert_no_sends(&listener);
}

#[test]
fn split_sender_prefix_resumes_with_a_safe_continuation_and_exact_body_entities() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let title = "x".repeat(8193 - 7);
    let body = format!("{}😀", "a".repeat(4091));
    let mut request = mock_delivery(&format!("**{body}**"));
    request["signal"]["from"] = json!({"title":title});
    let (text, entities) = render_message(
        &format!("Cito · {title}"),
        request["signal"]["message"].as_str().unwrap(),
    );
    let mut old = message_chunks(&text, &entities);
    let (prefix, styles, _) = old.next().unwrap();
    let mut ids = Vec::new();
    std::thread::scope(|scope| {
        let client = scope.spawn(|| {
            send_message(
                &config,
                "123",
                prefix,
                &styles,
                Duration::from_secs(5),
                None,
                |_| Ok(()),
            )
        });
        let (stream, sent) = mock_request(&listener);
        assert_eq!(sent["text"], format!("Cito · {}", "x".repeat(4089)));
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":101}}),
        );
        ids.push(client.join().unwrap().unwrap());
    });
    request["already_sent_ids"] = json!(ids);
    request["retry_safe"] = json!(true);
    std::thread::scope(|scope| {
        let client = scope.spawn(|| delivery(&config, &request, None));
        let (stream, sent) = mock_request(&listener);
        let continuation = format!("{}… (cont. 2)", "x".repeat(55));
        assert_eq!(sent["text"], continuation);
        assert_eq!(
            sent["entities"],
            json!([{"type":"bold","offset":0,"length":66}])
        );
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":102}}),
        );
        let (stream, sent) = mock_request(&listener);
        assert_eq!(sent["text"], format!("\n\n{body}"));
        assert_eq!(
            sent["entities"],
            json!([{"type":"bold","offset":2,"length":4093}])
        );
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":103}}),
        );
        let result = client.join().unwrap();
        assert_eq!(result["external_msg_ids"], json!(["101", "102", "103"]));
        assert_eq!(result["ok"], true);
    });
    assert_no_sends(&listener);
}

#[test]
fn oversized_header_still_rejects_an_unprovable_prefix_without_sending() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let mut request = mock_delivery(&"😀".repeat(2400));
    request["signal"]["from"] = json!({"title":"x".repeat(4096)});
    request["retry_safe"] = json!(true);
    request["already_sent_ids"] = json!(["101", "102", "103", "104"]);
    let result = delivery(&config, &request, None);
    assert_eq!(result["external_msg_ids"], request["already_sent_ids"]);
    assert_eq!(result["effect_unknown"], true);
    assert_eq!(result["retryable"], false);
    assert_no_sends(&listener);
}

#[test]
fn delivery_skips_blank_slices_and_resumes_at_the_next_nonblank_slice() {
    for (prefix, blank, tail, expected) in [
        (
            4081,
            " ".repeat(4096),
            "z\n```\n\n**ok**",
            Some((" z\n\nok", 3, 4)),
        ),
        (
            4080,
            format!("{}\n", " ".repeat(4095)),
            "z\n```\n\n**ok**",
            Some(("z\n\nok", 2, 3)),
        ),
        (4080, format!("{}\n", " ".repeat(4095)), "```", None),
    ] {
        let body = format!("```\n{}\n{blank}{tail}", "a".repeat(prefix));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let state = Arc::new(Mutex::new(OutboundState::default()));
        let mut request = mock_delivery(&body);
        let tail_wire = expected.map(|(text, pre_length, bold_offset)| {
            json!({
                "chat_id":"123","text":text,"entities":[
                    {"type":"pre","offset":0,"length":pre_length},
                    {"type":"bold","offset":bold_offset,"length":2}
                ]
            })
        });
        let first = std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
            let (stream, sent) = mock_request(&listener);
            let first_text = format!(
                "Sender\n\n{}{}",
                "a".repeat(prefix),
                if prefix == 4080 { "\n" } else { "" }
            );
            assert_eq!(
                sent,
                json!({"chat_id":"123","text":first_text,"entities":[
                    {"type":"bold","offset":0,"length":6}, {"type":"pre","offset":8,"length":4081}
                ]})
            );
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":101}}),
            );
            if let Some(expected) = &tail_wire {
                let (stream, sent) = mock_request(&listener);
                assert_eq!(&sent, expected);
                mock_reply(
                    stream,
                    "408 Request Timeout",
                    json!({"ok":false,"error_code":408}),
                );
            }
            client.join().unwrap()
        });
        assert_eq!(first["external_msg_ids"], json!(["101"]));
        assert_eq!(first["ok"], tail_wire.is_none());
        if let Some(expected) = tail_wire {
            assert_eq!(first["retryable"], true);
            request["already_sent_ids"] = first["external_msg_ids"].clone();
            request["retry_safe"] = json!(true);
            std::thread::scope(|scope| {
                let client = scope.spawn(|| delivery(&config, &request, Some(&state)));
                let (stream, sent) = mock_request(&listener);
                assert_eq!(sent, expected);
                mock_reply(
                    stream,
                    "200 OK",
                    json!({"ok":true,"result":{"message_id":102}}),
                );
                let result = client.join().unwrap();
                assert_eq!(result["ok"], true);
                assert_eq!(result["external_msg_ids"], json!(["101", "102"]));
            });
        }
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn delivery_parenthesizes_only_fractions_that_receive_an_outer_script() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let request = mock_delivery(concat!(
        r"$\frac{a}{b}^2$; $\tfrac{a}{b}_i$; ${\dfrac{a}{b}}^2$; $\frac{a}{b}^2_i$; ",
        r"$\frac{a}{b}_i^2$; $\frac{a}{b^2}$; $\frac{a}{b_i}$; $\frac{a}{b} + 1$; ",
        r"$\frac{a}{b} ^2$; ${\frac{a}{b}}_i$; ${\frac{a}{b}   }_i$; ${ \dfrac{a}{b}}^2$; ",
        r"${ \tfrac{ a }{ b } } ^ 2 _ i$; $\frac{a}{ b^2 }$; $\text{a }^2$; ",
        r"${\frac{ a }{b}} ^ { 2 } _ { i }$; ${\,a\quad b\ }$"
    ));
    std::thread::scope(|scope| {
        let client = scope.spawn(|| delivery(&config, &request, None));
        let (stream, sent) = mock_request(&listener);
        assert_eq!(
            sent,
            json!({
                "chat_id":"123",
                "text":concat!(
                    "Sender\n\n(a/b)²; (a/b)ᵢ; (a/b)²; (a/b)²ᵢ; (a/b)ᵢ²; a/(b²); a/(bᵢ); a/b + 1; ",
                    "(a/b)²; (a/b)ᵢ; (a/b)ᵢ; (a/b)²; (a/b)²ᵢ; a/(b²); a ²; (a/b)²ᵢ;  a  b "
                ),
                "entities":[{"type":"bold","offset":0,"length":6}]
            })
        );
        mock_reply(
            stream,
            "200 OK",
            json!({"ok":true,"result":{"message_id":101}}),
        );
        assert_eq!(client.join().unwrap()["ok"], true);
    });
}

#[test]
fn shared_429_cooldown_blocks_sibling_sends_and_survives_noop_configure() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = Arc::clone(&calls);
    let config = json!({"botToken":"111:test","apiBaseUrl":format!("http://{}",listener.local_addr().unwrap())});
    let worker = std::thread::Builder::new().spawn(move || {
        for i in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            calls_srv.fetch_add(1, Ordering::SeqCst);
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            let mut len = 0usize;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    if k.eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            reader.read_exact(&mut vec![0; len]).unwrap();
            if i == 0 {
                let body = json!({"ok":false,"error_code":429,"description":"Too Many Requests","parameters":{"retry_after":30}}).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            } else {
                let body = json!({"ok":true,"result":{"message_id":77}}).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        }
    }).unwrap();
    let state = Arc::new(Mutex::new(OutboundState::default()));
    let first = delivery(
        &config,
        &json!({"delivery_id":"d1","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatA"},"signal":{"message":"one"}}),
        Some(&state),
    );
    assert_eq!(first["ok"], false);
    assert_eq!(first["retryable"], true);
    assert_eq!(first["retry_after"], 30);
    assert_eq!(first["deferred"], false);
    // Sibling send to same bot+chat must not hit HTTP.
    let sibling = delivery(
        &config,
        &json!({"delivery_id":"d2","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatA"},"signal":{"message":"two"}}),
        Some(&state),
    );
    assert_eq!(sibling["ok"], false);
    assert_eq!(sibling["retryable"], true);
    assert_eq!(sibling["deferred"], true);
    assert!(sibling["retry_after"].as_u64().is_some_and(|s| s >= 29));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Different chat on same bot is not blocked.
    let other = delivery(
        &config,
        &json!({"delivery_id":"d3","claim_until_ms":now_ms()+10_000,"config":{"chatId":"chatB"},"signal":{"message":"three"}}),
        Some(&state),
    );
    assert_eq!(other["ok"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    worker.join().unwrap();
}

#[test]
fn sends_distinct_devices_at_the_first_part_capacity_without_splitting_scalars() {
    let host = "😀".repeat(64);
    let mut cases = vec![
        (json!({"host_name":host}), host.clone(), 3966),
        (
            json!({"host_name":host}),
            format!("{}…", "😀".repeat(6)),
            4081,
        ),
        (
            json!({"host_name":host,"listener_id":"private"}),
            host.clone(),
            10,
        ),
    ];
    for device in [
        format!("{}a", "x".repeat(61)),
        format!("{}b", "x".repeat(61)),
        format!("{}a{}", "x".repeat(31), "y".repeat(31)),
        format!("{}b{}", "x".repeat(31), "y".repeat(31)),
        host,
    ] {
        let label = format!("Review · {device}");
        let capacity = 4096 - format!("Cito · {label}\n\n").encode_utf16().count();
        cases.push((
            json!({"title":"Review","host_name":device}),
            label,
            capacity,
        ));
    }
    for (from, header, size) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let config = mock_config(&listener);
        let body = "a".repeat(size);
        let mut request = mock_delivery(&format!("**{body}**"));
        request["signal"]["from"] = from;
        std::thread::scope(|scope| {
            let client = scope.spawn(|| delivery(&config, &request, None));
            let (stream, sent) = mock_request(&listener);
            let units = header.encode_utf16().count();
            assert_eq!(sent["text"], format!("{header}\n\n{body}"));
            assert_eq!(
                sent["entities"],
                json!([
                    {"type":"bold","offset":0,"length":units},
                    {"type":"bold","offset":units+2,"length":size}
                ])
            );
            assert!(sent["text"].as_str().unwrap().encode_utf16().count() <= 4096);
            mock_reply(
                stream,
                "200 OK",
                json!({"ok":true,"result":{"message_id":101}}),
            );
            assert_eq!(client.join().unwrap()["ok"], true);
        });
        assert_no_sends(&listener);
    }
}

#[test]
fn delivery_error_names_the_bot_without_an_unverified_field() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let config = mock_config(&listener);
    let state = Arc::new(Mutex::new(OutboundState::default()));
    state
        .lock()
        .unwrap()
        .set_bot_username("testing".into(), "example_bot".into());
    std::thread::scope(|scope| {
        let client = scope.spawn(|| delivery(&config, &mock_delivery("hello"), Some(&state)));
        let (stream, _) = mock_request(&listener);
        mock_reply(
            stream,
            "403 Forbidden",
            json!({"ok":false,"description":"Forbidden: bot can't initiate conversation with a user"}),
        );
        let result = client.join().unwrap();
        assert_eq!(result["ok"], false);
        assert!(result.get("delivery_unverified").is_none());
        assert!(result["error"].as_str().unwrap().ends_with(
            "Delivery unverified: send /start to @example_bot or click Send Test to verify delivery."
        ));
    });
}
