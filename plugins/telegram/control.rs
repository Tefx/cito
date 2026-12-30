use super::api::{api_with_timeout, bot_username, ApiFailure, FailureKind};
use super::control_budget;
use super::delivery::{send, OutboundState};
use crate::support::{now_ms, str_at};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub(super) fn rpc(config: &Value, req: &Value, state: Option<&Arc<Mutex<OutboundState>>>) -> Value {
    let c = if req["hub_config"].is_object() {
        &req["hub_config"]
    } else {
        config
    };
    let deadline = req["control_deadline_ms"]
        .as_u64()
        .unwrap_or_else(|| now_ms() + 8000);
    let result = (|| -> std::result::Result<Value, ApiFailure> {
        let me = api_with_timeout(c, "getMe", json!({}), control_budget(deadline)?)?;
        let username = bot_username(&me, c).ok_or("Bot username is unavailable")?;
        if req["op"] == "format_pair" {
            return Ok(
                json!({"pairing_command":format!("/start {}",str_at(req,"code").ok_or("Pairing code is required")?),"instruction":format!("Send \"/start {}\" to @{username}",str_at(req,"code").ok_or("Pairing code is required")?),"bot_username":username,"service_label":format!("@{username}"),"pairing_url":format!("https://t.me/{username}?start={}",str_at(req,"code").ok_or("Pairing code is required")?)}),
            );
        }
        let detail = if let Some(chat) = str_at(&req["user_config"], "chatId") {
            let user = str_at(req, "user")
                .map(|u| u.trim_start_matches('@'))
                .filter(|u| !u.is_empty())
                .unwrap_or("user");
            send(
                c,
                chat,
                &format!("Cito test message for @{user}"),
                deadline,
                state,
            )?;
            "Test alert sent to your destination".to_owned()
        } else {
            format!("Bot @{username} verified")
        };
        Ok(json!({"detail":detail,"bot_username":username,"service_label":format!("@{username}")}))
    })();
    match result {
        Ok(mut v) => {
            v["op"] = json!("rpc_result");
            v["req_id"] = req["req_id"].clone();
            v["ok"] = json!(true);
            v["error"] = Value::Null;
            v
        }
        Err(e) => {
            let error = if e.status.is_none() && control_budget(deadline).is_err() {
                "Control request deadline exceeded"
            } else {
                &e.message
            };
            json!({"op":"rpc_result","req_id":req["req_id"],"ok":false,"error":error,"effect_unknown":e.kind == FailureKind::Unknown,"retry_after":e.retry_after})
        }
    }
}

#[cfg(test)]
#[path = "tests/control.rs"]
mod tests;
