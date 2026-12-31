use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::Value;
use std::io::{self, Write};

// A downstream reader may intentionally stop early (for example, `head`).
// Do not let that replace the command's own exit status.
pub fn write_stdout(args: std::fmt::Arguments<'_>) -> Result<(), String> {
    let mut out = io::stdout().lock();
    match out.write_fmt(args).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(format!("Cannot write to stdout: {error}")),
    }
}

pub(super) fn switch_account_hint(name: &str) -> String {
    format!("Run cito login --hub {name} --switch-account.")
}

pub(super) fn trust_label(trust: &Value) -> &'static str {
    match trust.as_str() {
        Some("trusted") => " [trust: trusted]",
        Some("untrusted") => " [trust: untrusted]",
        _ => "",
    }
}

// Encode the whole selector, including any namespace and Hub qualifier,
// when it cannot be copied as one literal shell argument.
pub(super) fn terminal_reference(reference: &str, encoded_flag: &str) -> String {
    if reference.starts_with('-')
        || reference
            .bytes()
            .any(|b| !b.is_ascii_alphanumeric() && !b"-_.:/".contains(&b))
    {
        format!("{encoded_flag} {}", URL_SAFE_NO_PAD.encode(reference))
    } else {
        reference.into()
    }
}

pub(super) fn decode_inbox_reference(encoded: &str) -> Result<String, String> {
    URL_SAFE_NO_PAD
        .decode(encoded)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| "INVALID_INPUT: Invalid encoded signal reference".into())
}

pub(super) fn visibility(scope: &str) -> &str {
    match scope {
        "self" => "Only Me",
        "workspace" => "Everyone",
        _ => "Unknown",
    }
}

pub(super) fn terminal_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}
