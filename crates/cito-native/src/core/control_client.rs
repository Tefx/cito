//! Loopback daemon control requests and commit receipts.
use super::plugins::NativeConfig;
use serde_json::Value;
use std::time::Duration;

const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn control_request(config: &NativeConfig, action: &Value) -> Result<Value, String> {
    control_request_for(config, action, CONTROL_REQUEST_TIMEOUT)
}

pub(super) fn control_request_with_commit_receipt(
    config: &NativeConfig,
    action: &Value,
) -> Result<Value, String> {
    control_request_accepting(config, action, |receipt| {
        receipt["ok"] == false && receipt["committed"] == true
    })
}

pub(super) fn control_request_accepting(
    config: &NativeConfig,
    action: &Value,
    accept_rejection: impl FnOnce(&Value) -> bool,
) -> Result<Value, String> {
    match request_control(config, action, CONTROL_REQUEST_TIMEOUT)? {
        Ok(receipt) => Ok(receipt),
        Err(rejection) if accept_rejection(&rejection.receipt) => Ok(rejection.receipt),
        Err(rejection) => Err(rejection.error),
    }
}

struct ControlRejection {
    receipt: Value,
    error: String,
}

pub(super) fn control_request_for(
    config: &NativeConfig,
    action: &Value,
    timeout: Duration,
) -> Result<Value, String> {
    request_control(config, action, timeout)?.map_err(|rejection| rejection.error)
}

fn request_control(
    config: &NativeConfig,
    action: &Value,
    timeout: Duration,
) -> Result<Result<Value, ControlRejection>, String> {
    let response = crate::plugins::http_post_json(
        config.daemon_port,
        "/control",
        &action.to_string(),
        timeout,
    )?;
    let value: Value = serde_json::from_str(&response.body).map_err(|e| e.to_string())?;
    if response.status != 200 || value["ok"] == false {
        let error = value["error"].as_str().unwrap_or(&response.body).to_owned();
        return Ok(Err(ControlRejection {
            receipt: value,
            error,
        }));
    }
    Ok(Ok(value))
}
