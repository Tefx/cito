use super::{now_ms, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Opaque identifiers retain their wire bytes; blank carriers supply no identity.
pub fn raw_str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)?.as_str().filter(|s| !s.trim().is_empty())
}
pub fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
pub fn env_value(req: &Value, key: &str) -> Option<String> {
    req.get("env")
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| std::env::var(key).ok())
}

pub const DEFAULT_DAEMON_PORT: u16 = 4290;

pub fn resolve_daemon_port(env: Option<&str>, configured: Option<&Value>) -> Result<u16> {
    let configured = configured
        .map(|value| {
            value
                .as_u64()
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p > 0)
                .ok_or("daemonPort must be an integer in 1..65535")
        })
        .transpose()?;
    match env {
        Some(value) => value
            .trim()
            .parse::<u16>()
            .ok()
            .filter(|p| *p > 0)
            .ok_or_else(|| "CITO_DAEMON_PORT must be an integer in 1..65535".into()),
        None => Ok(configured.unwrap_or(DEFAULT_DAEMON_PORT)),
    }
}

pub fn home(req: &Value) -> PathBuf {
    PathBuf::from(env_value(req, "HOME").expect("native profile requires HOME"))
}
/// Generates a UUID for security-sensitive use; never substitutes weaker entropy.
pub fn try_random_uuid_v4() -> Result<String> {
    uuid_v4_from_entropy(getrandom::getrandom)
}

fn uuid_v4_from_entropy(
    fill: impl FnOnce(&mut [u8]) -> std::result::Result<(), getrandom::Error>,
) -> Result<String> {
    let mut bytes = [0u8; 16];
    fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(format_uuid_v4(bytes))
}

/// Legacy best-effort identifier. Use try_random_uuid_v4 for secrets.
pub fn random_uuid_v4() -> String {
    try_random_uuid_v4().unwrap_or_else(|_| {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&now_ms().to_le_bytes());
        bytes[8..12].copy_from_slice(&std::process::id().to_le_bytes());
        format_uuid_v4(bytes)
    })
}

fn format_uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

/// Generates cryptographic tokens without masking an entropy-source failure.
pub fn try_random_hex(bytes_len: usize) -> Result<String> {
    let mut bytes = vec![0u8; bytes_len];
    getrandom::getrandom(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Best-effort identifiers for temporary paths; use try_random_hex for secrets.
pub fn random_hex(bytes_len: usize) -> String {
    try_random_hex(bytes_len).unwrap_or_else(|_| {
        (0..bytes_len)
            .map(|i| format!("{:02x}", ((now_ms() as usize).wrapping_add(i * 31)) as u8))
            .collect()
    })
}

pub fn expand_home_path(value: &str, home: &Path) -> PathBuf {
    if value == "~" {
        home.to_path_buf()
    } else if let Some(rest) = value.strip_prefix("~/") {
        home.join(rest)
    } else {
        PathBuf::from(value)
    }
}
pub fn expand(req: &Value, value: &str) -> PathBuf {
    {
        let p = expand_home_path(value, &home(req));
        if p.is_absolute() {
            p
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("/"))
                .join(p)
        }
    }
}
pub fn state(req: &Value) -> PathBuf {
    raw_str_at(req, "state_dir")
        .map(|s| expand(req, s))
        .or_else(|| env_value(req, "CITO_STATE_DIR").map(|s| expand(req, &s)))
        .unwrap_or_else(|| home(req).join(".cito"))
}

pub fn activity_ledger_path(req: &Value, harness: &str, sid: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    state(req)
        .join("activity")
        .join(harness)
        .join(format!("{:x}.json", Sha256::digest(sid.as_bytes())))
}

/// Quote a single literal argument for a POSIX shell.
pub fn shell_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

pub fn config_home(req: &Value, env: &str, default: &str) -> PathBuf {
    expand(req, &env_value(req, env).unwrap_or_else(|| default.into()))
}
pub fn validate_session(s: &str) -> Result<String> {
    if s.is_empty()
        || s.len() > 128
        || !s.as_bytes()[0].is_ascii_alphanumeric()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err("Invalid session identifier".into());
    }
    Ok(s.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn security_uuid_formats_v4_and_propagates_entropy_failure() {
        assert_eq!(
            uuid_v4_from_entropy(|bytes| {
                bytes.fill(0xff);
                Ok(())
            }),
            Ok("ffffffff-ffff-4fff-bfff-ffffffffffff".into())
        );
        assert_eq!(
            uuid_v4_from_entropy(|_| Err(getrandom::Error::UNSUPPORTED)),
            Err(getrandom::Error::UNSUPPORTED.to_string())
        );
        assert!(try_random_uuid_v4().is_ok());
    }

    #[test]
    fn activity_ledger_paths_hash_raw_ids_and_partition_by_harness() {
        let req = json!({"state_dir":"/state","env":{"CITO_STATE_DIR":"/ignored"}});
        let hash = "13e2b9569d3bd688378c2b71769ea4e9f5ccba4f1290ab89d8de8130626437a0.json";
        for harness in ["sample", "other"] {
            assert_eq!(
                activity_ledger_path(&req, harness, " ../SID "),
                Path::new("/state/activity").join(harness).join(hash)
            );
        }
    }

    #[test]
    fn shell_quote_preserves_one_literal_argument() {
        for raw in ["", "a'b", "two words; $(printf changed)\n*"] {
            let output = std::process::Command::new("/bin/sh")
                .env_clear()
                .args(["-c", &format!("printf '%s' {}", shell_quote(raw))])
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(output.stdout, raw.as_bytes());
        }
    }

    #[test]
    fn daemon_port_checks_both_sources_and_prefers_environment() {
        let config = json!(4321);
        assert_eq!(resolve_daemon_port(None, None), Ok(4290));
        assert_eq!(resolve_daemon_port(None, Some(&config)), Ok(4321));
        assert_eq!(
            resolve_daemon_port(Some(" 65535 "), Some(&config)),
            Ok(65535)
        );
        assert!(resolve_daemon_port(Some("0"), Some(&config)).is_err());
        assert!(resolve_daemon_port(Some("1234"), Some(&json!(65536))).is_err());
    }
}
