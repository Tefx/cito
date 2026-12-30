use super::api::POLL_LIMIT;
use super::approvals::ApprovalCallback;
use super::formatting::clean_inline;
use super::outbound::{Outbound, OutboundRequest, OUTBOUND_QUEUE_CAPACITY};
use super::runtime::Event;
use super::{bot_identity, id};
use crate::support::{emit, now_ms, str_at, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc;

struct Pending {
    cursor: u64,
    outcome: UpdateOutcome,
}
enum UpdateOutcome {
    Awaiting(String),
    Retry,
    Done,
}

pub(super) struct Runtime {
    pub(super) outbound: Outbound,
    pub(super) config: Value,
    pub(super) inbound_mode: String,
    pub(super) cursor: u64,
    last_update_ms: u64,
    cutoff_ms: Option<u64>,
    legacy_cursor: Option<u64>,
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
            pending: VecDeque::new(),
            reply_chats: HashMap::new(),
            pair_chats: HashMap::new(),
            approval_callbacks: HashMap::new(),
        }
    }
    pub(super) fn can_poll(&self) -> bool {
        self.inbound_mode != "outbound_only"
            && self.pending.is_empty()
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
    fn save(&mut self) {
        self.save_with_rollover(false);
    }
    fn save_with_rollover(&mut self, rollover: bool) {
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
        if cursor > self.cursor || rollover {
            self.cursor = cursor;
            // Only a dated new update can cross the old floor. Commit retirement
            // with its ACK, never with an earlier prefix before a retry gap.
            if self.legacy_cursor.is_some_and(|floor| cursor > floor) {
                self.cutoff_ms = None;
                self.legacy_cursor = None;
            }
            let mut frame = json!({
                "op":"cursor_save", "cursor":cursor.to_string(), "last_update_ms":self.last_update_ms,
                "cutoff_ms":self.cutoff_ms, "legacy_cursor":self.legacy_cursor
            });
            if rollover {
                frame["rollover"] = json!(true);
            }
            emit(&frame);
        }
    }
    fn settle(&mut self, key: &str, ack: &Value) -> bool {
        let retry = ack["ok"] != true && ack["duplicate"] != true && ack["retryable"] == true;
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
        let date_ms = |u: &Value| {
            u["message"]["date"]
                .as_u64()
                // A card's timestamp is only a lower bound on the callback time.
                .or_else(|| {
                    u["callback_query"]["message"]["date"]
                        .as_u64()
                        .filter(|n| *n > 0)
                })
                .map(|seconds| seconds.min(observed / 1000) * 1000)
        };
        let generation_start = if rollover_probe && self.cursor > 0 && self.pending.is_empty() {
            updates
                .iter()
                .filter(|u| u["update_id"].as_u64().is_some_and(|n| n < self.cursor))
                .filter_map(date_ms)
                .filter(|&date| date > self.last_update_ms)
                .min()
        } else {
            None
        };
        if let Some(start) = generation_start {
            // The old observation may predate unread high IDs. Persist the exclusive
            // boundary just before the first new second, including ties on replay.
            let old_cursor = self.cursor;
            self.legacy_cursor = Some(
                self.legacy_cursor
                    .map_or(old_cursor, |prev| prev.min(old_cursor)),
            );
            self.cutoff_ms = Some(start - 1);
            self.cursor = 0;
            self.reply_chats.clear();
            self.pair_chats.clear();
            self.approval_callbacks.clear();
            self.last_update_ms = updates.iter().filter_map(date_ms).max().unwrap_or_default();
            // Reset the Hub deduplication floor before any reply from this batch.
            self.save_with_rollover(true);
        }
        let mut legacy_cursor = self.legacy_cursor;
        for u in updates {
            // api_result validated, sorted and deduplicated the entire batch.
            let n = u["update_id"].as_u64().expect("validated update_id");
            if n < self.cursor {
                continue;
            }
            let date = date_ms(&u);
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
            let seen = if u.get("callback_query").is_some() {
                observed
            } else {
                date.unwrap_or(observed)
            };
            self.last_update_ms = self.last_update_ms.max(seen);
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
        let (Some(chat), Some(user)) = (m["chat"]["id"].as_i64(), m["from"]["id"].as_i64()) else {
            return Ok(None);
        };
        if m["chat"]["type"] != "private" || chat <= 0 || chat != user {
            return Ok(None);
        }
        let (chat, user) = (chat.to_string(), user.to_string());
        let text_field = str_at(m, "text");
        let mut words = text_field.unwrap_or_default().split_whitespace();
        let first = words.next().unwrap_or_default();
        let (command, suffix) = first
            .split_once('@')
            .map_or((first, None), |(command, suffix)| (command, Some(suffix)));
        let is_command_word = |word: &str| {
            !word.is_empty() && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        };
        if command != "/start"
            && command.strip_prefix('/').is_some_and(is_command_word)
            && suffix.is_none_or(is_command_word)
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
            if let Some(suffix) = suffix {
                let verified = bot_identity(&self.config).is_some_and(|bot| {
                    self.outbound.state.lock().is_ok_and(|state| {
                        state
                            .bot_username(&bot)
                            .is_some_and(|name| name.eq_ignore_ascii_case(suffix))
                    })
                });
                if !verified {
                    return Ok(None);
                }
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
                } else if let Some(cursor) = id(&r["cursor"]).and_then(|s| s.parse().ok()) {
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
                        if self.settle(&key, &r)
                            && self
                                .outbound
                                .control
                                .try_send(OutboundRequest::ApprovalAck(
                                    self.config.clone(),
                                    callback,
                                    r,
                                ))
                                .is_err()
                        {
                            eprintln!("Telegram approval worker unavailable");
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

#[cfg(test)]
#[path = "tests/inbound.rs"]
mod tests;
