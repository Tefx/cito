mod api;
mod approvals;
mod control;
mod delivery;
mod formatting;
mod inbound;
mod outbound;
mod runtime;
#[cfg(test)]
mod test_support;

use crate::support::{now_ms, str_at, Result};
use serde_json::Value;
use std::time::Duration;

pub use runtime::main;

fn id(v: &Value) -> Option<String> {
    v.as_str()
        .map(str::to_string)
        .or_else(|| v.as_i64().map(|n| n.to_string()))
        .or_else(|| v.as_u64().map(|n| n.to_string()))
}
fn bot_identity(config: &Value) -> Option<String> {
    str_at(config, "botToken").map(|token| {
        token
            .split_once(':')
            .map(|(id, _)| id)
            .unwrap_or(token)
            .to_owned()
    })
}

fn control_budget(deadline: u64) -> Result<Duration> {
    let remaining = deadline.saturating_sub(now_ms());
    if remaining == 0 {
        return Err("Control request deadline exceeded".into());
    }
    Ok(Duration::from_millis(remaining))
}
