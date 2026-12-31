use super::api::{api_with_timeout, ApiFailure};
use super::bot_identity;
use super::delivery::{with_destination, OutboundState};
use super::formatting::{safe_inline, shorten};
use crate::support::{emit, now_ms, str_at};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy)]
enum ApprovalChoice {
    Approve,
    Trust,
    Deny,
}
impl ApprovalChoice {
    const ALL: [Self; 3] = [Self::Approve, Self::Trust, Self::Deny];

    fn fields(self) -> (char, &'static str, &'static str) {
        match self {
            Self::Approve => ('a', "approve", "Approve"),
            Self::Trust => ('t', "trust", "Trust Session"),
            Self::Deny => ('d', "deny", "Deny"),
        }
    }
}

#[derive(PartialEq, Eq, Hash)]
pub(super) struct ApprovalAddress {
    approval: String,
    card: String,
    chat: String,
    user: String,
}
impl ApprovalAddress {
    fn from_hub(frame: &Value) -> Option<Self> {
        Some(Self {
            approval: frame["approval_id"].as_str()?.into(),
            card: frame["card_id"].as_str()?.into(),
            chat: frame["external_chat_id"].as_str()?.into(),
            user: frame["external_user_id"].as_str()?.into(),
        })
    }

    // The Hub generates each ID from 16 bytes of entropy in lowercase hex.
    // Preserve both full IDs: 32 bytes encode to 43 Base64url characters.
    fn button_key(&self) -> Option<String> {
        let mut bytes = [0; 32];
        for (hex, out) in [
            self.approval.strip_prefix("ap_")?,
            self.card.strip_prefix("card_")?,
        ]
        .into_iter()
        .zip(bytes.chunks_exact_mut(16))
        {
            if hex.len() != 32
                || !hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                return None;
            }
            for (pair, byte) in hex.as_bytes().chunks_exact(2).zip(out) {
                *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
            }
        }
        Some(URL_SAFE_NO_PAD.encode(bytes))
    }
}

pub(super) struct ApprovalCallback {
    address: ApprovalAddress,
    pub(super) query_id: String,
    choice: ApprovalChoice,
}
impl ApprovalCallback {
    pub(super) fn parse(query: &Value) -> Option<Self> {
        let message = &query["message"];
        let chat = message["chat"]["id"].as_i64()?;
        let user = query["from"]["id"].as_i64()?;
        if chat <= 0 || chat != user || message["chat"]["type"] != "private" {
            return None;
        }
        message["message_id"].as_u64().filter(|n| *n > 0)?;
        let query_id = query["id"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))?;
        let data = query["data"].as_str()?.strip_prefix("ap:")?;
        if data.len() != 44 {
            return None;
        }
        let (choice, encoded) = data.split_at_checked(1)?;
        let choice = ApprovalChoice::ALL
            .into_iter()
            .find(|c| choice.starts_with(c.fields().0))?;
        let bytes = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let (approval, card) = bytes.split_at_checked(16)?;
        if card.len() != 16 {
            return None;
        }
        Some(Self {
            address: ApprovalAddress {
                approval: format!("ap_{}", hex(approval)),
                card: format!("card_{}", hex(card)),
                chat: chat.to_string(),
                user: user.to_string(),
            },
            query_id: query_id.into(),
            choice,
        })
    }

    pub(super) fn decision(&self, update_id: &str) -> Value {
        let address = &self.address;
        json!({"op":"approval_decision", "update_id":update_id,
            "approval_id":address.approval, "card_id":address.card,
            "external_chat_id":address.chat, "external_user_id":address.user,
            "decision":self.choice.fields().1})
    }
}

fn approval_detail(frame: &Value) -> String {
    // The Hub emits one canonical consequence, not separate requester or target lines.
    let line = |text, limit| shorten(&safe_inline(text), limit);
    let consequence = line(str_at(frame, "consequence").unwrap_or(""), 2800);
    let mut text = format!("Action: {consequence}");
    if let Some(reason) = str_at(frame, "reason")
        .map(|s| line(s, 500))
        .filter(|s| !s.is_empty())
    {
        text.push_str(&format!("\nRequester note (unverified): {reason}"));
    }
    text
}

pub(super) fn approval_status(settlement: &Value) -> Option<&'static str> {
    match (
        str_at(settlement, "decision_status"),
        str_at(settlement, "execution_status"),
    ) {
        (Some("denied"), _) => Some("Denied"),
        (Some("expired"), _) => Some("Expired"),
        (Some("approved"), Some("superseded")) => Some("Approved, but no longer applicable"),
        (Some("approved"), Some("committed")) if settlement["grant_status"] == "granted" => {
            Some("Approved and applied; session trusted")
        }
        (Some("approved"), Some("committed")) => Some("Approved and applied"),
        _ => None,
    }
}

pub(super) struct ApprovalMessage {
    id: u64,
    // None is a completed edit, retained briefly to collapse racing notices.
    text: Option<String>,
    retain_until_ms: u64,
}
pub(super) type ApprovalMessages = HashMap<(String, ApprovalAddress), ApprovalMessage>;

pub(super) fn deliver_approval(
    config: &Value,
    frame: &Value,
    messages: &mut ApprovalMessages,
    state: &Arc<Mutex<OutboundState>>,
    authorize: impl FnOnce(Duration) -> std::result::Result<(), ApiFailure>,
) -> std::result::Result<Option<u64>, ApiFailure> {
    let address = ApprovalAddress::from_hub(frame).ok_or("Invalid approval address")?;
    let expires = frame["expires_at_ms"]
        .as_u64()
        .ok_or("Missing approval expiry")?;
    let now = now_ms();
    if expires <= now {
        return Ok(None);
    }
    let binding = &frame["user_config"];
    let interactive = frame["inbound_mode"] == "primary"
        && binding["_external_chat_id"] == address.chat
        && binding["_external_user_id"] == address.user
        && address.chat == address.user
        && address.chat.parse::<i64>().is_ok_and(|n| n > 0);
    let key = (
        bot_identity(config).ok_or("Bot Token is required")?,
        address,
    );
    messages.retain(|_, message| message.retain_until_ms > now);
    if let Some(message) = messages.get(&key) {
        return Ok(Some(message.id));
    }
    let detail = approval_detail(frame);
    let text = if interactive {
        format!("Approval requested\n{detail}\nTrust Session also approves future requests from this session.")
    } else {
        format!("Approval requested — respond on the Hub\n{detail}")
    };
    let mut body = json!({"chat_id":key.1.chat,"text":text});
    if interactive {
        if messages.len() >= 4096 {
            messages.retain(|_, message| message.text.is_some());
            if messages.len() >= 4096 {
                return Err(ApiFailure::deferred(
                    "Too many Telegram approval cards awaiting settlement",
                ));
            }
        }
        let data = key.1.button_key().ok_or("Invalid approval identifiers")?;
        let buttons: Vec<_> = ApprovalChoice::ALL
            .into_iter()
            .map(|choice| {
                let (code, _, label) = choice.fields();
                json!({"text":label,"callback_data":format!("ap:{code}{data}")})
            })
            .collect();
        body["reply_markup"] = json!({"inline_keyboard":[buttons]});
    }
    // Approval cards do not use signal delivery, so their IDs never enter TG-04.
    let sent = with_destination(config, &key.1.chat, Some(state), || {
        let claim = frame["claim_until_ms"]
            .as_u64()
            .ok_or("Missing approval attempt lease")?;
        let budget =
            || Duration::from_millis(claim.min(expires).saturating_sub(now_ms()).min(8000));
        authorize(budget())?;
        let remaining = budget();
        if remaining.is_zero() {
            return Err(ApiFailure::deferred("Approval attempt expired before send"));
        }
        api_with_timeout(config, "sendMessage", body, remaining)
    })?;
    let id = sent["message_id"].as_u64().expect("validated message ID");
    if interactive {
        messages.insert(
            key,
            ApprovalMessage {
                id,
                text: Some(detail),
                // Allow delayed expiry notices without retaining old cards indefinitely.
                retain_until_ms: expires.saturating_add(86_400_000),
            },
        );
    }
    Ok(interactive.then_some(id))
}

pub(super) fn edit_approval(
    config: &Value,
    messages: &mut ApprovalMessages,
    frame: &Value,
    state: &Arc<Mutex<OutboundState>>,
) -> std::result::Result<Option<u64>, ApiFailure> {
    let settlement = &frame["settlement"];
    let address = ApprovalAddress::from_hub(frame).ok_or("Invalid approval address")?;
    let id = str_at(frame, "external_message_ref")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .ok_or("Missing approval message reference")?;
    let Some(status) =
        approval_status(settlement).filter(|_| settlement["approval_id"] == address.approval)
    else {
        return Err("Missing terminal approval status".into());
    };
    let key = (
        bot_identity(config).ok_or("Bot Token is required")?,
        address,
    );
    // A callback can only edit a known card. After a restart, the Hub's
    // settlement notice carries both the confirmed message ID and its detail.
    let detail = match messages.get(&key) {
        Some(message) if message.id != id => return Err("Approval message mismatch".into()),
        Some(message) => match &message.text {
            Some(text) => text.clone(),
            None => return Ok(Some(id)),
        },
        None => approval_detail(frame),
    };
    let edited = with_destination(config, &key.1.chat, Some(state), || {
        api_with_timeout(
            config,
            "editMessageText",
            json!({
                "chat_id":key.1.chat,"message_id":id,
                "text":format!("Approval: {status}\n{detail}"),
                "reply_markup":{"inline_keyboard":[]}
            }),
            Duration::from_secs(8),
        )
    })?;
    if !edited.is_null() && edited["message_id"] != id {
        return Err(ApiFailure::deferred("Telegram edited a different message"));
    }
    if let Some(message) = messages.get_mut(&key) {
        message.text = None;
        message.retain_until_ms = now_ms() + 60_000;
    }
    Ok(Some(id))
}

pub(super) fn approval_receipt(
    frame: &Value,
    outcome: std::result::Result<Option<u64>, ApiFailure>,
) {
    let op = if frame["op"] == "deliver_approval" {
        "approval_delivered"
    } else {
        "approval_settled_ack"
    };
    let mut receipt = json!({"op":op,"approval_id":frame["approval_id"],"card_id":frame["card_id"],
        "external_chat_id":frame["external_chat_id"],"external_user_id":frame["external_user_id"],
        "external_message_ref":frame["external_message_ref"],"ok":outcome.is_ok()});
    if frame.get("attempt").is_some() {
        receipt["attempt"] = frame["attempt"].clone();
        receipt["claim_until_ms"] = frame["claim_until_ms"].clone();
    }
    match outcome {
        Ok(Some(id)) => receipt["external_message_ref"] = json!(id.to_string()),
        Ok(None) => return,
        Err(error) => {
            receipt["retryable"] = json!(error.retryable());
            receipt["retry_after_ms"] =
                json!(error.retry_after.unwrap_or_default().saturating_mul(1000));
            eprintln!("Telegram approval: {error}");
        }
    }
    emit(&receipt);
}

#[cfg(test)]
#[path = "tests/approvals.rs"]
mod tests;
