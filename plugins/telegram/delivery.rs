use super::api::{api_with_timeout, ApiFailure, FailureKind};
use super::formatting::{
    message_chunks, plain_chunks, render_bounded, sender_line, shorten, MessageEntity,
};
use super::{bot_identity, control_budget, id};
use crate::support::{now_ms, str_at};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq)]
struct DeliveryKey {
    bot: String,
    chat: String,
    principal: String,
    signal: String,
    seq: Option<u64>,
}

struct DeliverySnapshot {
    delivery_id: String,
    pipe_reported: bool,
    delivery_key: DeliveryKey,
    sent_msg_ids: Vec<String>,
    outcome: std::result::Result<(), ApiFailure>,
}

#[derive(Default)]
pub(super) struct OutboundState {
    cooldowns: HashMap<(String, String), Instant>,
    in_flight: HashSet<(String, String)>,
    available: Arc<std::sync::Condvar>,
    // Each outbound lane is serial; stdin supplies answers to both lanes.
    pub(super) permit: Option<(String, mpsc::Sender<bool>)>,
    pub(super) approval_permit: Option<(u64, mpsc::Sender<bool>)>,
    next_approval_check: u64,
    active_bot: Option<(String, String)>,
    unsettled: Option<DeliverySnapshot>,
    // A zero-part refusal does not occupy the slot for a partial/unknown send.
    // Retain a bounded recent window across interleaved destinations.
    refusals: VecDeque<(Instant, DeliverySnapshot)>,
}
impl OutboundState {
    fn forget(&mut self, mut matches: impl FnMut(&DeliverySnapshot) -> bool) {
        self.unsettled.take_if(|snapshot| matches(snapshot));
        self.refusals.retain(|(_, snapshot)| !matches(snapshot));
    }
    pub(super) fn on_delivery_settled(&mut self, config: &Value, req: &Value) {
        self.forget(|snapshot| {
            let key = &snapshot.delivery_key;
            bot_identity(config).as_deref() == Some(&key.bot)
                && match req.get("delivery_id") {
                    Some(id) => id
                        .as_str()
                        .is_some_and(|id| !id.is_empty() && id == snapshot.delivery_id),
                    None => {
                        req["principal_id"] == key.principal
                            && req["signal_id"] == key.signal
                            && req["seq"].as_u64() == key.seq
                    }
                }
        });
    }

    pub(super) fn on_acked(&mut self, config: &Value, req: &Value) {
        let ids = |field: &str| req[field].as_array().into_iter().flatten().filter_map(id);
        self.forget(|snapshot| {
            let key = &snapshot.delivery_key;
            bot_identity(config).as_deref() == Some(&key.bot)
                && str_at(req, "principal_id").is_none_or(|principal| principal == key.principal)
                && str_at(&req["user_config"], "chatId").is_none_or(|chat| chat == key.chat)
                && match key.seq {
                    Some(seq) => req["seqs"]
                        .as_array()
                        .is_some_and(|seqs| seqs.contains(&json!(seq))),
                    None => {
                        ids("signal_ids").any(|signal| signal == key.signal)
                            || ids("external_msg_ids")
                                .any(|msg| snapshot.sent_msg_ids.contains(&msg))
                    }
                }
        });
    }

    fn remaining_cooldown(&mut self, bot_id: &str, chat_id: &str) -> Option<u64> {
        let now = Instant::now();
        self.cooldowns.retain(|_, until| *until > now);
        self.cooldowns
            .get(&(bot_id.to_owned(), chat_id.to_owned()))
            .and_then(|until| {
                until
                    .checked_duration_since(now)
                    .map(|d| (d.as_millis() as u64).div_ceil(1000).max(1))
            })
    }
    fn record_cooldown(&mut self, bot_id: &str, chat_id: &str, retry_after_secs: u64) {
        if retry_after_secs == 0 {
            return;
        }
        let now = Instant::now();
        self.cooldowns.retain(|_, until| *until > now);
        let until = now + Duration::from_secs(retry_after_secs.min(u64::from(u32::MAX)));
        let entry = self
            .cooldowns
            .entry((bot_id.to_owned(), chat_id.to_owned()))
            .or_insert(until);
        if until > *entry {
            *entry = until;
        }
    }
    pub(super) fn set_bot_username(&mut self, bot_id: String, username: String) -> bool {
        let switched = self
            .active_bot
            .as_ref()
            .is_some_and(|(_, previous)| !previous.eq_ignore_ascii_case(&username));
        self.active_bot = Some((bot_id, username));
        switched
    }
    pub(super) fn bot_username(&self, bot_id: &str) -> Option<&str> {
        self.active_bot
            .as_ref()
            .and_then(|(id, name)| (id == bot_id).then_some(name.as_str()))
    }
}

fn check_delivery(
    req: &Value,
    state: Option<&Arc<Mutex<OutboundState>>>,
    timeout: Duration,
    emit: &mut impl FnMut(&Value) -> io::Result<()>,
) -> std::result::Result<(), ApiFailure> {
    // Legacy Hubs do not issue generation-bound reservations.
    let Some(generation) = req.get("binding_generation") else {
        return Ok(());
    };
    let state = state.ok_or("Missing delivery state")?;
    let id = str_at(req, "delivery_id").ok_or("Missing delivery ID")?;
    let (tx, rx) = mpsc::channel();
    state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .permit = Some((id.into(), tx));
    let check = json!({"op":"delivery_check","delivery_id":id,"binding_generation":generation});
    let allowed =
        emit(&check).is_ok() && rx.recv_timeout(timeout.min(Duration::from_secs(2))) == Ok(true);
    state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .permit = None;
    if !allowed {
        return Err(ApiFailure::deferred(
            "Channel binding changed or could not be confirmed",
        ));
    }
    Ok(())
}
pub(super) fn check_approval(
    frame: &Value,
    state: &Mutex<OutboundState>,
    timeout: Duration,
) -> std::result::Result<(), ApiFailure> {
    let (tx, rx) = mpsc::channel();
    let request = {
        let mut guard = state.lock().map_err(|_| "Outbound state unavailable")?;
        guard.next_approval_check += 1;
        let id = guard.next_approval_check;
        guard.approval_permit = Some((id, tx));
        id
    };
    let check = json!({"op":"approval_check","req_id":request,
        "approval_id":frame["approval_id"],"card_id":frame["card_id"],
        "external_chat_id":frame["external_chat_id"],"external_user_id":frame["external_user_id"],
        "attempt":frame["attempt"],"claim_until_ms":frame["claim_until_ms"]});
    let allowed = crate::support::try_emit(&check).is_ok()
        && rx.recv_timeout(timeout.min(Duration::from_secs(2))) == Ok(true);
    state
        .lock()
        .map_err(|_| "Outbound state unavailable")?
        .approval_permit = None;
    if !allowed {
        return Err(ApiFailure::deferred(
            "Approval binding or attempt could not be confirmed",
        ));
    }
    Ok(())
}

pub(super) fn with_destination<T>(
    config: &Value,
    chat: &str,
    state: Option<&Arc<Mutex<OutboundState>>>,
    action: impl FnOnce() -> std::result::Result<T, ApiFailure>,
) -> std::result::Result<T, ApiFailure> {
    let destination = state.zip(bot_identity(config).map(|bot| (bot, chat.to_owned())));
    if let Some((state, key)) = &destination {
        let mut s = state.lock().map_err(|_| "Outbound state unavailable")?;
        let cooldown = s.remaining_cooldown(&key.0, chat);
        if cooldown.is_some() || !s.in_flight.insert(key.clone()) {
            return Err(ApiFailure {
                message: "Telegram sendMessage waiting for destination cooldown or active send"
                    .into(),
                status: cooldown.map(|_| 429),
                kind: FailureKind::Deferred,
                retry_after: Some(cooldown.unwrap_or(1)),
            });
        }
    }
    let result = action();
    if let Some((state, key)) = destination {
        if let Ok(mut s) = state.lock() {
            if let Some(error) = result.as_ref().err().filter(|e| e.status == Some(429)) {
                s.record_cooldown(&key.0, chat, error.retry_after.unwrap_or(1));
            }
            s.in_flight.remove(&key);
            s.available.notify_all();
        }
    }
    result
}

pub(super) fn send_message(
    config: &Value,
    chat: &str,
    text: &str,
    entities: &[MessageEntity],
    budget: Duration,
    state: Option<&Arc<Mutex<OutboundState>>>,
    mut authorize: impl FnMut(Duration) -> std::result::Result<(), ApiFailure>,
) -> std::result::Result<String, ApiFailure> {
    let started = Instant::now();
    let plain_body = || json!({"chat_id":chat,"text":text});
    let mut body = plain_body();
    if !entities.is_empty() {
        body["entities"] = Value::Array(entities.iter().map(MessageEntity::wire).collect());
    }
    let mut post = |body| {
        authorize(budget.saturating_sub(started.elapsed()))?;
        let remaining = budget.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(ApiFailure::deferred(
                "Telegram sendMessage deadline exceeded before send",
            ));
        }
        api_with_timeout(config, "sendMessage", body, remaining)
    };
    with_destination(config, chat, state, || {
        let result = post(body);
        if !entities.is_empty()
            && result.as_ref().is_err_and(|error| {
                error.status == Some(400) && error.kind == FailureKind::Rejected
            })
        {
            // Telegram rejected the request. Keep the same destination slot.
            post(plain_body())
        } else {
            result
        }
    })
    .map(|r| r["message_id"].to_string())
}
pub(super) fn send(
    config: &Value,
    chat: &str,
    text: &str,
    deadline: u64,
    state: Option<&Arc<Mutex<OutboundState>>>,
) -> std::result::Result<(), ApiFailure> {
    for text in plain_chunks(text) {
        loop {
            let result = send_message(
                config,
                chat,
                text,
                &[],
                control_budget(deadline)?,
                state,
                |_| Ok(()),
            );
            let Err(error) = result else {
                break;
            };
            let Some(state) = state.filter(|_| error.kind == FailureKind::Deferred) else {
                return Err(error);
            };
            let key = (bot_identity(config).unwrap_or_default(), chat.to_owned());
            let mut guard = state.lock().map_err(|_| "Outbound state unavailable")?;
            let available = guard.available.clone();
            while guard.in_flight.contains(&key) || guard.remaining_cooldown(&key.0, chat).is_some()
            {
                let mut wait = control_budget(deadline)?;
                if let Some(until) = guard.cooldowns.get(&key) {
                    wait = wait.min(until.saturating_duration_since(Instant::now()));
                }
                guard = available
                    .wait_timeout(guard, wait)
                    .map_err(|_| "Outbound state unavailable")?
                    .0;
            }
        }
    }
    Ok(())
}
#[cfg(test)]
pub(super) fn delivery(
    config: &Value,
    req: &Value,
    state: Option<&Arc<Mutex<OutboundState>>>,
) -> Value {
    delivery_with_emit(config, req, state, |_| Ok(()))
}

pub(super) fn delivery_with_emit(
    config: &Value,
    req: &Value,
    state: Option<&Arc<Mutex<OutboundState>>>,
    mut emit_frame: impl FnMut(&Value) -> io::Result<()>,
) -> Value {
    let mut ids: Vec<String> = req["already_sent_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(id)
        .collect();
    let hub_prefix_len = ids.len();
    let claim_until = req["claim_until_ms"].as_u64();
    let budget_ms = || {
        claim_until
            .unwrap_or_default()
            .saturating_sub(now_ms())
            .saturating_sub(500)
    };
    let signal = &req["signal"];
    let key = DeliveryKey {
        bot: bot_identity(config).unwrap_or_default(),
        chat: str_at(&req["config"], "chatId").unwrap_or_default().into(),
        principal: str_at(req, "principal_id").unwrap_or_default().into(),
        seq: req["seq"].as_u64(),
        signal: str_at(signal, "signal_id")
            .or_else(|| str_at(req, "delivery_id"))
            .unwrap_or_default()
            .into(),
    };
    let mut retain_snapshot = false;
    let unknown = |message: &str| ApiFailure {
        kind: FailureKind::Unknown,
        ..ApiFailure::from(message)
    };
    let known_refusal = |outcome: &std::result::Result<(), ApiFailure>| {
        outcome
            .as_ref()
            .is_err_and(|e| e.kind != FailureKind::Unknown)
    };
    let result = (|| -> std::result::Result<(), ApiFailure> {
        let outbound = state
            .map(|state| {
                state
                    .lock()
                    .map_err(|_| unknown("Outbound state unavailable"))
            })
            .transpose()?;
        let snapshot = outbound.as_ref().and_then(|state| state.unsettled.as_ref());
        let same_key = snapshot.filter(|snapshot| snapshot.delivery_key == key);
        if req["unsettled_retry"] == true {
            let refusal = outbound.as_ref().and_then(|state| {
                state.refusals.iter().rev().find_map(|(stored, snapshot)| {
                    (stored.elapsed() < Duration::from_secs(120) && snapshot.delivery_key == key)
                        .then_some(snapshot)
                })
            });
            if let Some(snapshot) = same_key.or(refusal).filter(|snapshot| {
                (snapshot.pipe_reported
                    || snapshot.sent_msg_ids.is_empty() && known_refusal(&snapshot.outcome))
                    && snapshot
                        .outcome
                        .as_ref()
                        .err()
                        .is_none_or(|error| error.kind != FailureKind::Unknown)
                    && snapshot.sent_msg_ids.starts_with(&ids)
            }) {
                ids.clone_from(&snapshot.sent_msg_ids);
                // Replay the outcome, not the send: even a known rejection may
                // have been reported before the Hub lost its terminal commit.
                retain_snapshot = true;
                return snapshot.outcome.clone();
            }
            return Err(unknown(
                "The previous Telegram send could not be reconciled",
            ));
        }
        if req["retry_safe"] != true && (!ids.is_empty() || req["attempt_spent"] == true) {
            return Err(unknown("The Hub has not confirmed a safe Telegram retry"));
        }
        if same_key.is_some_and(|snapshot| {
            !ids.starts_with(&snapshot.sent_msg_ids)
                || snapshot
                    .outcome
                    .as_ref()
                    .is_err_and(|error| error.kind == FailureKind::Unknown)
        }) {
            return Err(unknown(
                "The Hub has not confirmed the previous Telegram send",
            ));
        }
        if same_key.is_none() && snapshot.is_some_and(|snapshot| !snapshot.pipe_reported) {
            return Err(ApiFailure::deferred(
                "A Telegram delivery outcome is still unsettled",
            ));
        }
        retain_snapshot = same_key.is_some();
        drop(outbound);
        if key.chat.is_empty() {
            return Err("Chat ID is required".into());
        }
        if claim_until.is_none() {
            return Err("Delivery reservation deadline is required".into());
        }
        if budget_ms() == 0 {
            return Err(ApiFailure::deferred(
                "Delivery reservation expired before send",
            ));
        }
        let from = &signal["from"];
        let legacy_header = format!("Cito · {}", sender_line(from, None));
        let legacy_units = legacy_header.encode_utf16().count();
        let body = signal["message"].as_str().unwrap_or("");
        // The Hub stores only confirmed message IDs. Partition exactly once,
        // with the v0.32.0 header, before changing any visible sender context.
        let (text, entities) = render_bounded(&legacy_header, body).ok_or_else(|| {
            if ids.is_empty() {
                ApiFailure::from("Telegram message formatting exceeds budget")
            } else {
                unknown("Telegram message partition exceeds formatting budget")
            }
        })?;
        let mut chunks = message_chunks(&text, &entities).peekable();
        for _ in 0..hub_prefix_len {
            if chunks.next().is_none() {
                return Err(unknown(
                    "Telegram message ID prefix exceeds the compatible partition",
                ));
            }
        }
        // Reuse the compact label across arbitrarily many pure-header parts.
        let full_label = std::cell::LazyCell::new(|| sender_line(from, Some(4096)));
        while let Some((part, mut entities, start)) = chunks.next() {
            let projected;
            let text = if start < legacy_units {
                // The legacy sender is a single bold line. Keep the exact
                // separator and clipped body, even across a split newline.
                let rest = &part[part.find('\n').unwrap_or(part.len())..];
                let headroom = 4096 - rest.encode_utf16().count();
                let header = if start == 0 && rest.is_empty() {
                    full_label.clone()
                } else if start == 0 {
                    sender_line(from, Some(headroom))
                } else if rest.trim().is_empty() {
                    shorten(
                        &format!("{} (cont. {})", &*full_label, ids.len() + 1),
                        headroom,
                    )
                } else {
                    String::new()
                };
                let old = entities[0].length;
                let new = header.encode_utf16().count();
                for entity in &mut entities[1..] {
                    entity.offset = entity.offset - old + new;
                }
                if new == 0 {
                    entities.remove(0);
                    rest
                } else {
                    entities[0].length = new;
                    projected = format!("{header}{rest}");
                    &projected
                }
            } else {
                part
            };
            let budget = budget_ms();
            if budget == 0 {
                return Err(ApiFailure::deferred(
                    "Delivery reservation expired before send",
                ));
            }
            match send_message(
                config,
                &key.chat,
                text,
                &entities,
                Duration::from_millis(budget.min(25_000)),
                state,
                |remaining| check_delivery(req, state, remaining, &mut emit_frame),
            ) {
                Ok(id) => ids.push(id),
                Err(mut error) => {
                    retain_snapshot |= error.kind == FailureKind::Unknown;
                    if error.kind == FailureKind::ChatUnavailable {
                        let target = state
                            .and_then(|state| {
                                state
                                    .lock()
                                    .ok()?
                                    .bot_username(&key.bot)
                                    .map(|name| format!("@{name}"))
                            })
                            .unwrap_or_else(|| "the bot".into());
                        error.message.push_str(&format!(" Delivery unverified: send /start to {target} or click Send Test to verify delivery."));
                    }
                    return Err(error);
                }
            }
            if chunks.peek().is_some() {
                let progress = json!({"op":"delivered","delivery_id":req["delivery_id"],"progress":true,"external_msg_ids":ids});
                if emit_frame(&progress).is_err() {
                    return Err(ApiFailure::deferred(
                        "Could not report Telegram delivery progress",
                    ));
                }
            }
        }
        Ok(())
    })();
    let frame = delivery_frame(req, &ids, &result);
    // The delivery worker also handles acks, so neither can overtake settlement.
    let emitted = emit_frame(&frame).is_ok();
    if let Some(mut state) = state.and_then(|state| state.lock().ok()) {
        let known_zero = ids.is_empty() && known_refusal(&result);
        state.refusals.retain(|(stored, snapshot)| {
            stored.elapsed() < Duration::from_secs(120) && snapshot.delivery_key != key
        });
        if retain_snapshot || known_zero || ids.len() > hub_prefix_len {
            let snapshot = DeliverySnapshot {
                delivery_id: str_at(req, "delivery_id").unwrap_or_default().into(),
                pipe_reported: emitted,
                delivery_key: key,
                sent_msg_ids: ids,
                outcome: result,
            };
            if known_zero {
                if state
                    .unsettled
                    .as_ref()
                    .is_some_and(|old| old.delivery_key == snapshot.delivery_key)
                {
                    state.unsettled = None;
                }
                if state.refusals.len() >= 64 {
                    state.refusals.pop_front();
                }
                state.refusals.push_back((Instant::now(), snapshot));
            } else {
                state.unsettled = Some(snapshot);
            }
        }
    }
    frame
}

pub(super) fn delivery_frame(
    req: &Value,
    ids: &[String],
    outcome: &std::result::Result<(), ApiFailure>,
) -> Value {
    let error = outcome.as_ref().err();
    json!({"op":"delivered","delivery_id":req["delivery_id"],"acknowledge_settlement":true,
        "ok":outcome.is_ok(),"retryable":error.is_some_and(ApiFailure::retryable),
        "deferred":error.is_some_and(|e| e.kind == FailureKind::Deferred),
        "effect_unknown":error.is_some_and(|e| e.kind == FailureKind::Unknown),"external_msg_id":ids.last(),
        "external_msg_ids":ids,"error":error.map(|e| &e.message),"retry_after":error.and_then(|e| e.retry_after)})
}

#[cfg(test)]
#[path = "tests/delivery.rs"]
mod tests;
