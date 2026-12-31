use super::api::POLL_LIMIT;
use super::approvals::ApprovalCallback;
use super::formatting::clean_inline;
use super::outbound::{Outbound, OUTBOUND_QUEUE_CAPACITY};
use super::runtime::Event;
use super::{bot_identity, id};
use crate::support::{emit, now_ms, str_at, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Pending {
    cursor: u64,
    outcome: UpdateOutcome,
}
enum UpdateOutcome {
    Awaiting(String),
    Retry,
    Done,
}

struct Rollover {
    checkpoint: Value,
    updates: Vec<Value>,
    retry_at: Instant,
}

pub(super) struct Runtime {
    pub(super) outbound: Outbound,
    pub(super) config: Value,
    pub(super) inbound_mode: String,
    pub(super) cursor: u64,
    last_update_ms: u64,
    cutoff_ms: Option<u64>,
    legacy_cursor: Option<u64>,
    rollover: Option<Rollover>,
    pending: VecDeque<Pending>,
    reply_chats: HashMap<String, String>,
    pair_chats: HashMap<String, (String, String)>,
    approval_callbacks: HashMap<String, ApprovalCallback>,
}
impl Runtime {
    pub(super) fn new(config: Value, events: mpsc::Sender<Event>) -> Self {
        Self {
            outbound: Outbound::new(events),
            config,
            inbound_mode: "primary".into(),
            cursor: 0,
            last_update_ms: 0,
            cutoff_ms: None,
            legacy_cursor: None,
            rollover: None,
            pending: VecDeque::new(),
            reply_chats: HashMap::new(),
            pair_chats: HashMap::new(),
            approval_callbacks: HashMap::new(),
        }
    }
    pub(super) fn can_poll(&self) -> bool {
        self.inbound_mode != "outbound_only"
            && self.pending.is_empty()
            && self.rollover.is_none()
            // Each update can produce at most one confirmation. Reserve the full
            // next batch before polling, without blocking stdin on a full queue.
            && self.outbound.feedback_pending + POLL_LIMIT <= OUTBOUND_QUEUE_CAPACITY
            && str_at(&self.config, "botToken").is_some()
    }

    // Stop sending the old offset before a long poll can cross Telegram's
    // one-week boundary and silently acknowledge an unrelated new ID range.
    pub(super) fn rollover_probe(&self, now: u64) -> bool {
        self.cursor > 0
            && self.last_update_ms > 0
            && now.saturating_sub(self.last_update_ms) >= 604_800_000 - 35_000
    }
    pub(super) fn rollover_retry_at(&self) -> Option<Instant> {
        self.rollover.as_ref().map(|r| r.retry_at)
    }
    pub(super) fn retry_rollover(&mut self) {
        if let Some(rollover) = self
            .rollover
            .as_mut()
            .filter(|r| Instant::now() >= r.retry_at)
        {
            emit(&rollover.checkpoint);
            rollover.retry_at = Instant::now() + Duration::from_secs(1);
        }
    }
    fn save(&mut self) {
        let mut cursor = self.cursor;
        while self
            .pending
            .front()
            .is_some_and(|p| matches!(p.outcome, UpdateOutcome::Done))
        {
            if let Some(p) = self.pending.pop_front() {
                cursor = cursor.max(p.cursor);
            }
        }
        if cursor > self.cursor {
            self.cursor = cursor;
            // Only a dated new update can cross the old floor. Commit retirement
            // with its ACK, never with an earlier prefix before a retry gap.
            if self.legacy_cursor.is_some_and(|floor| cursor > floor) {
                self.cutoff_ms = None;
                self.legacy_cursor = None;
            }
            emit(&json!({
                "op":"cursor_save", "cursor":cursor.to_string(), "last_update_ms":self.last_update_ms,
                "cutoff_ms":self.cutoff_ms, "legacy_cursor":self.legacy_cursor
            }));
        }
    }
    fn settle(&mut self, key: &str, ack: &Value) -> bool {
        let retry = retryable_ack(ack);
        for p in &mut self.pending {
            if matches!(&p.outcome,UpdateOutcome::Awaiting(k) if k == key) {
                p.outcome = if retry {
                    UpdateOutcome::Retry
                } else {
                    UpdateOutcome::Done
                };
            }
        }
        self.save();
        // Drain later ACKs before re-polling from the first uncommitted update.
        // The Hub deduplicates any successful replies beyond that gap.
        if !self
            .pending
            .iter()
            .any(|p| matches!(p.outcome, UpdateOutcome::Awaiting(_)))
        {
            self.pending.clear();
        }
        !retry && ack["duplicate"] != true
    }
    pub(super) fn updates(&mut self, updates: Value, rollover_probe: bool) {
        let Value::Array(updates) = updates else {
            return;
        };
        let observed = now_ms();
        let generation_start = if rollover_probe && self.cursor > 0 && self.pending.is_empty() {
            updates
                .iter()
                .filter(|u| u["update_id"].as_u64().is_some_and(|n| n < self.cursor))
                .filter_map(|update| update_date(update, observed))
                .filter(|&date| date > self.last_update_ms)
                .min()
        } else {
            None
        };
        if let Some(start) = generation_start {
            // The old observation may predate unread high IDs. Persist the exclusive
            // boundary just before the first new second, including ties on replay.
            let legacy = self
                .legacy_cursor
                .map_or(self.cursor, |prev| prev.min(self.cursor));
            let checkpoint = json!({"op":"cursor_save","cursor":"0","rollover":true,
                "last_update_ms":start,"cutoff_ms":start-1,"legacy_cursor":legacy,
                "req_id":start});
            self.rollover = Some(Rollover {
                checkpoint,
                updates,
                retry_at: Instant::now(),
            });
            self.retry_rollover();
            return;
        }
        self.apply_updates(updates, observed);
    }
    fn apply_updates(&mut self, updates: Vec<Value>, observed: u64) {
        let mut legacy_cursor = self.legacy_cursor;
        for u in updates {
            // api_result validated, sorted and deduplicated the entire batch.
            let n = u["update_id"].as_u64().expect("validated update_id");
            if n < self.cursor {
                continue;
            }
            let date = update_date(&u, observed);
            if let Some(cutoff) = self.cutoff_ms {
                if date.is_some_and(|d| d <= cutoff) {
                    continue;
                }
                if legacy_cursor.is_some_and(|floor| n >= floor) {
                    // Even new undated callbacks at or above the old cursor are
                    // indistinguishable from stale ones until a dated update crosses it.
                    if date.is_none() {
                        continue;
                    }
                    legacy_cursor = None;
                }
            }
            let message = &u["message"];
            let needs_identity = private_sender(message).is_some()
                && str_at(message, "text")
                    .and_then(|text| text.split_whitespace().next())
                    .and_then(|command| command.strip_prefix("/start@"))
                    .is_some_and(valid_command_word)
                && !self.is_current_bot_name(None);
            if needs_identity {
                // Keep this update in Telegram until getMe can verify its target.
                break;
            }
            if let Some(date) = date {
                self.last_update_ms = self.last_update_ms.max(date);
            }
            let outcome = match self.update(&u, n) {
                Ok(Some(key)) => UpdateOutcome::Awaiting(key),
                Ok(None) => UpdateOutcome::Done,
                Err(e) => {
                    eprintln!("Telegram update {n}: {e}");
                    UpdateOutcome::Done
                }
            };
            self.pending.push_back(Pending {
                cursor: n + 1,
                outcome,
            });
        }
        self.save();
    }
    fn is_current_bot_name(&self, suffix: Option<&str>) -> bool {
        bot_identity(&self.config).is_some_and(|bot| {
            self.outbound.state.lock().is_ok_and(|state| {
                state
                    .bot_username(&bot)
                    .is_some_and(|name| suffix.is_none_or(|s| name.eq_ignore_ascii_case(s)))
            })
        })
    }
    pub(super) fn update(&mut self, u: &Value, n: u64) -> Result<Option<String>> {
        if let Some(query) = u.get("callback_query") {
            let Some(callback) =
                ApprovalCallback::parse(query).filter(|_| self.inbound_mode == "primary")
            else {
                return Ok(None);
            };
            let key = n.to_string();
            emit(&callback.decision(&key));
            self.approval_callbacks.insert(key.clone(), callback);
            return Ok(Some(key));
        }
        let m = &u["message"];
        let Some(chat) = private_sender(m).map(|n| n.to_string()) else {
            return Ok(None);
        };
        let user = &chat;
        let text_field = str_at(m, "text");
        let mut words = text_field.unwrap_or_default().split_whitespace();
        let first = words.next().unwrap_or_default();
        let (command, suffix) = first
            .split_once('@')
            .map_or((first, None), |(command, suffix)| (command, Some(suffix)));
        if command != "/start"
            && command.strip_prefix('/').is_some_and(valid_command_word)
            && suffix.is_none_or(valid_command_word)
        {
            self.outbound.confirm(
                &self.config,
                chat,
                "I don’t recognize that command. Use /start to get started, or reply to a Cito notification.".into(),
            );
            return Ok(None);
        }
        if m.get("external_reply").is_some() {
            self.outbound.confirm(
                &self.config,
                chat,
                "That message is from another chat. Reply to a Cito notification in this chat."
                    .into(),
            );
            return Ok(None);
        }
        let thread = m
            .get("reply_to_message")
            .map(|reply| {
                reply["message_id"]
                    .as_u64()
                    .filter(|id| *id > 0)
                    .map(|id| id.to_string())
                    .ok_or("Invalid reply_to_message.message_id")
            })
            .transpose()?;
        if command == "/start" {
            if suffix.is_some() && !self.is_current_bot_name(suffix) {
                return Ok(None);
            }
            let Some(code) = words.next() else {
                let key = n.to_string();
                self.reply_chats.insert(key.clone(), chat.clone());
                emit(
                    &json!({"op":"chat_started","update_id":key,"external_chat_id":chat,"external_user_id":user}),
                );
                return Ok(Some(key));
            };
            if !code.starts_with("cito-") || words.next().is_some() {
                return Ok(None);
            }
            if self.pair_chats.contains_key(code) {
                return Ok(None);
            }
            let key = format!("pair:{n}");
            self.pair_chats
                .insert(code.into(), (chat.clone(), key.clone()));
            let display_label = str_at(&m["from"], "username")
                .map(|s| format!("@{}", s.trim_start_matches('@')))
                .or_else(|| {
                    let first = str_at(&m["from"], "first_name")
                        .map(clean_inline)
                        .unwrap_or_default();
                    let last = str_at(&m["from"], "last_name")
                        .map(clean_inline)
                        .unwrap_or_default();
                    let full = format!("{first} {last}").trim().to_owned();
                    (!full.is_empty()).then_some(full)
                })
                .unwrap_or_else(|| format!("Chat {chat}"));
            emit(
                &json!({"op":"pair_redeem","code":code,"external_chat_id":chat,"external_user_id":user,"is_private_chat":true,"display_label":display_label,"user_config_patch":{"chatId":chat}}),
            );
            return Ok(Some(key));
        }
        if let Some(body) = text_field.or_else(|| str_at(m, "caption")) {
            let key = n.to_string();
            self.reply_chats.insert(key.clone(), chat.clone());
            emit(
                &json!({"op":"inbound_reply","update_id":key,"external_chat_id":chat,"external_user_id":user,"reply_to_external_msg_id":thread,"text":body}),
            );
            return Ok(Some(key));
        }
        if !m["contact"].is_null() || !m["location"].is_null() {
            self.outbound.confirm(
                &self.config,
                chat,
                "I can’t forward contacts or locations. Send a text reply instead.".into(),
            );
        } else if [
            "photo",
            "document",
            "voice",
            "audio",
            "video",
            "video_note",
            "sticker",
        ]
        .iter()
        .any(|key| !m[*key].is_null())
        {
            self.outbound.confirm(
                &self.config,
                chat,
                "Add a caption to your attachment or send a text reply.".into(),
            );
        }
        Ok(None)
    }
    pub(super) fn request(&mut self, mut r: Value) -> bool {
        match str_at(&r, "op").unwrap_or("") {
            "shutdown" => return false,
            "configure" => {
                let old_identity = bot_identity(&self.config);
                let token_changed =
                    old_identity.is_some() && old_identity != bot_identity(&r["hub_config"]);
                self.config = r["hub_config"].clone();
                let old_mode = std::mem::replace(
                    &mut self.inbound_mode,
                    r["inbound_mode"].as_str().unwrap_or("primary").into(),
                );
                if token_changed {
                    self.cursor = 0;
                    self.last_update_ms = 0;
                    self.cutoff_ms = None;
                    self.legacy_cursor = None;
                } else if let Some(cursor) = id(&r["cursor"])
                    .and_then(|s| s.parse().ok())
                    .filter(|_| self.rollover.is_none())
                {
                    let update_ms = r["cursor_last_update_ms"].as_u64();
                    if cursor >= self.cursor
                        && update_ms.is_none_or(|seen| seen >= self.last_update_ms)
                    {
                        self.cursor = cursor;
                        self.last_update_ms = update_ms.unwrap_or(self.last_update_ms);
                        self.cutoff_ms = r["cursor_cutoff_ms"].as_u64();
                        self.legacy_cursor = r["cursor_legacy_cursor"].as_u64();
                    }
                }
                if token_changed || old_mode != self.inbound_mode {
                    self.rollover = None;
                    self.pending.clear();
                    self.reply_chats.clear();
                    self.pair_chats.clear();
                    self.approval_callbacks.clear();
                }
            }
            "delivery_permit" => {
                if let Ok(mut state) = self.outbound.state.lock() {
                    if let Some((_, tx)) = state.permit.take_if(|(id, _)| r["delivery_id"] == *id) {
                        let _ = tx.send(r["allowed"] == true);
                    }
                }
            }
            "approval_permit" => {
                if let Ok(mut state) = self.outbound.state.lock() {
                    if let Some((_, tx)) =
                        state.approval_permit.take_if(|(id, _)| r["req_id"] == *id)
                    {
                        let _ = tx.send(r["allowed"] == true);
                    }
                }
            }
            "cursor_ack" => {
                if let Some(rollover) = self.rollover.take_if(|rollover| {
                    r["ok"] == true && r["req_id"] == rollover.checkpoint["req_id"]
                }) {
                    self.cursor = 0;
                    self.last_update_ms = rollover.checkpoint["last_update_ms"]
                        .as_u64()
                        .unwrap_or_default();
                    self.cutoff_ms = rollover.checkpoint["cutoff_ms"].as_u64();
                    self.legacy_cursor = rollover.checkpoint["legacy_cursor"].as_u64();
                    self.apply_updates(rollover.updates, now_ms());
                }
            }
            "format_pair" if self.inbound_mode == "outbound_only" => emit(&json!({
                "op":"rpc_result","req_id":r["req_id"],"ok":false,
                "error":"Pair on the Primary Hub, or link or enter a destination here."
            })),
            "deliver_approval" => {
                r["inbound_mode"] = json!(self.inbound_mode);
                self.outbound.submit(&self.config, r);
            }
            "format_pair"
            | "test"
            | "deliver"
            | "on_acked"
            | "delivery_settled"
            | "on_approval_settled" => self.outbound.submit(&self.config, r),
            "approval_decision_ack" => {
                if let Some(key) = id(&r["update_id"]) {
                    if let Some(callback) = self.approval_callbacks.remove(&key) {
                        if retryable_ack(&r)
                            || self
                                .outbound
                                .answer_callback(&self.config, callback.query_id, &r)
                        {
                            self.settle(&key, &r);
                        } else {
                            // Re-poll without acknowledging this update. The Hub returns a
                            // duplicate receipt if the decision was already committed.
                            self.settle(&key, &json!({"retryable":true}));
                        }
                    }
                }
            }
            "reply_ack" => {
                if let Some(key) = id(&r["update_id"]) {
                    if let Some(chat) = self.reply_chats.remove(&key) {
                        if self.settle(&key, &r) && r["ok"] != true {
                            let detail = str_at(&r, "error")
                                .map(cito_native::core::mcp_protocol::reply_ack_message);
                            let text = format!(
                                "I couldn’t send that reply.\n{}",
                                detail.unwrap_or("Try replying directly to a recent Cito notification in this chat.")
                            );
                            self.outbound.confirm(&self.config, chat, text);
                        }
                    }
                }
            }
            "pair_ack" => {
                if let Some(code) = str_at(&r, "code") {
                    if let Some((chat, key)) = self.pair_chats.remove(code) {
                        if self.settle(&key, &r) {
                            let text = if r["ok"] == true {
                                let owner = str_at(&r, "owner_user")
                                    .map(|u| u.trim_start_matches('@'))
                                    .filter(|u| !u.is_empty())
                                    .unwrap_or("user");
                                format!("Paired with Cito as @{owner}")
                            } else {
                                "Could not pair this account. Check the code or request a new one from the Primary Hub.".into()
                            };
                            self.outbound.confirm(&self.config, chat, text);
                        }
                    }
                }
            }
            _ => eprintln!("Unknown Telegram plugin operation"),
        };
        true
    }
}

fn retryable_ack(ack: &Value) -> bool {
    ack["ok"] != true && ack["duplicate"] != true && ack["retryable"] == true
}

fn valid_command_word(word: &str) -> bool {
    !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn private_sender(message: &Value) -> Option<i64> {
    let chat = message["chat"]["id"].as_i64()?;
    (chat > 0 && message["chat"]["type"] == "private" && message["from"]["id"] == chat)
        .then_some(chat)
}

fn update_date(update: &Value, observed: u64) -> Option<u64> {
    update["message"]["date"]
        .as_u64()
        // A card timestamp is only a lower bound. Local receipt time is not
        // evidence of when a delayed callback reached Telegram.
        .or_else(|| update["callback_query"]["message"]["date"].as_u64())
        .filter(|&seconds| seconds > 0)
        .map(|seconds| seconds.min(observed / 1000) * 1000)
}

#[cfg(test)]
#[path = "tests/inbound.rs"]
mod tests;
