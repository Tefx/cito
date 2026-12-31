use crate::support::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::{fs::MetadataExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use toml_edit::{value, DocumentMut, Item, Table};

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

fn matches_process(command: &str) -> bool {
    agent_harness(command) == Some("codex")
}
fn interactive_process(p: u32, command: &str) -> bool {
    if !matches_process(command) || has_harness_ancestor(p, |_, command| is_agent_harness(command))
    {
        return false;
    }
    is_desktop_process(command) || (process_has_tty(p) && interactive_command(command))
}
fn is_desktop_process(command: &str) -> bool {
    process_match(command).is_some_and(|(id, matcher)| {
        id == "codex"
            && matches!(
                matcher.entry,
                cito_native::plugins::EntryPredicate::PathSuffix(_)
            )
    })
}
#[cfg(test)]
#[test]
fn tracked_queue_spawn_rejection_rolls_back_but_missing_receipt_keeps_reservation() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("cito-codex-test-{}", random_uuid_v4()));
    std::fs::create_dir(&root).map_err(|e| e.to_string())?;
    let result = (|| {
        let bin = root.join("queue");
        let bad_interpreter = root.join("missing-interpreter");
        std::fs::write(&bin, format!("#!{}\n", bad_interpreter.display()))
            .map_err(|e| e.to_string())?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
        let req = json!({"op":"wake","session_id":"session","text":"wake payload","batch_id":"batch", "wake":false,"state_dir":root,
            "env":{"HOME":root,"CITO_CODEX_HOME":root,"CITO_CODEX_BIN":bin}});
        let ledger = activity_ledger_path(&req, "codex", "session");
        let rejected = handle(&req)?;
        assert_eq!(rejected["outcome"], "driver_unavailable");
        assert_eq!(rejected["submission_rejected"], true);
        assert_eq!(wake_receipts(&read_json(&ledger)?)?.lookup("batch"), None);

        std::fs::write(&bin, "#!/bin/sh\nexit 2\n").map_err(|e| e.to_string())?;
        let uncertain = handle(&req)?;
        assert_eq!(uncertain["queue_written"], true);
        assert_eq!(uncertain["insertion_unknown"], true);
        assert!(uncertain.get("submission_rejected").is_none());
        assert_eq!(
            wake_receipts(&read_json(&ledger)?)?.lookup("batch"),
            Some(WakeReceipt::InFlight)
        );
        Ok(())
    })();
    std::fs::remove_dir_all(root).map_err(|e| e.to_string())?;
    result
}

#[cfg(test)]
#[test]
fn desktop_requires_the_app_executable_not_a_script_or_cli() {
    for app in ["ChatGPT", "Codex"] {
        let bin = format!("/Applications/{app}.app/Contents/MacOS/{app}");
        assert!(is_desktop_process(&bin));
        assert!(!is_desktop_process(&format!("node\0{bin}")));
    }
    assert!(matches_process("codex"));
    assert!(!is_desktop_process("codex"));
}

fn desktop_app_running() -> bool {
    user_processes().is_ok_and(|pids| {
        pids.into_iter()
            .any(|pid| process_command(pid).is_ok_and(|command| is_desktop_process(&command)))
    })
}
fn interactive_command(command: &str) -> bool {
    let mut args = process_arguments(command);
    args.next();
    if let Some((_, Some(script))) = process_entrypoint(command) {
        for arg in args.by_ref() {
            if arg.trim_matches(['\'', '"']) == script {
                break;
            }
        }
    }
    while let Some(arg) = args.next() {
        match arg {
            "--" => return true, // Everything after the separator is prompt text.
            "--help" | "-h" | "--version" | "-V" => return false,
            "-c"
            | "--config"
            | "--enable"
            | "--disable"
            | "--remote"
            | "--remote-auth-token-env"
            | "-i"
            | "--image"
            | "-m"
            | "--model"
            | "--local-provider"
            | "-p"
            | "--profile"
            | "-s"
            | "--sandbox"
            | "-C"
            | "--cd"
            | "--add-dir"
            | "-a"
            | "--ask-for-approval" => {
                args.next();
            }
            flag if flag.starts_with('-') => {}
            word => {
                return !matches!(
                    word,
                    "exec" | "e" | "exec-server" | "app-server" | "mcp-server" | "cloud" | "review"
                )
            }
        }
    }
    true
}
fn interactive_running(req: &Value) -> Result<bool> {
    if let Some(p) = pid(req) {
        let identity = process_identity(p)?;
        let command = str_at(&identity, "command").ok_or("Codex process command is unavailable")?;
        return Ok(interactive_process(p, command));
    }
    Ok(user_processes()?
        .into_iter()
        .any(|pid| process_command(pid).is_ok_and(|command| interactive_process(pid, &command))))
}
fn db(req: &Value) -> PathBuf {
    codex_home(req).join("state_5.sqlite")
}
fn binary(req: &Value) -> Option<PathBuf> {
    let home = home(req);
    resolve_cli_binary(
        req,
        "CITO_CODEX_BIN",
        "codex",
        &[
            PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            PathBuf::from(
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            ),
            PathBuf::from("/Applications/Codex.app/Contents/Resources/codex"),
            home.join("Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"),
            home.join(
                "Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            ),
            home.join("Applications/Codex.app/Contents/Resources/codex"),
        ],
    )
}
fn parse(s: Option<&str>) -> Result<DocumentMut> {
    s.unwrap_or("")
        .parse::<DocumentMut>()
        .map_err(|e| format!("Invalid config.toml: {}", e.message()))
}
fn mcp_entry(doc: &DocumentMut) -> Option<&Item> {
    doc.get("mcp_servers").and_then(|v| v.get("cito"))
}
fn mcp_command(entry: &Item) -> Option<&str> {
    entry.get("command").and_then(Item::as_str)
}
fn codex_home(req: &Value) -> PathBuf {
    config_home(req, "CITO_CODEX_HOME", "~/.codex")
}

fn enabled(entry: &Item) -> bool {
    entry.get("enabled").and_then(Item::as_bool) != Some(false)
}

fn direct_mcp_configured(doc: &DocumentMut) -> bool {
    mcp_entry(doc).is_some_and(|entry| {
        enabled(entry)
            && entry.get("url").is_none()
            && mcp_command(entry).is_some_and(|c| is_cito_mcp_command(c, true))
    })
}

fn marketplace_mcp_configured(doc: &DocumentMut, home: &Path) -> Result<bool> {
    let feature = doc
        .get("features")
        .and_then(|features| features.get("plugins"));
    let Some(entry) = doc
        .get("plugins")
        .and_then(|plugins| plugins.get("cito@cito"))
    else {
        return Ok(false);
    };
    if feature.and_then(Item::as_bool) == Some(false)
        || !entry.is_table_like()
        || !enabled(entry)
        || entry
            .get("mcp_servers")
            .and_then(|mcp| mcp.get("cito"))
            .is_some_and(|mcp| !enabled(mcp))
    {
        return Ok(false);
    }
    // A retained enablement entry does not prove installation. Codex installs
    // this marketplace's bundle under cito/cito, pruning superseded versions.
    let cache = home.join("plugins/cache/cito/cito");
    let roots = match std::fs::read_dir(&cache) {
        Ok(roots) => roots,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => {
            return Err(format!(
                "Cannot inspect Codex marketplace installation: {e}"
            ))
        }
    };
    let mut versions = Vec::new();
    for root in roots {
        let root = root.map_err(|e| e.to_string())?;
        if root.file_type().map_err(|e| e.to_string())?.is_dir() {
            versions.push(root.path());
        }
    }
    // Codex gives the unversioned local install precedence over versioned ones.
    let local = cache.join("local");
    let root = if versions.contains(&local) {
        &local
    } else if let [root] = versions.as_slice() {
        root
    } else if versions.is_empty() {
        return Ok(false);
    } else {
        return Err("Cannot identify the active Cito marketplace installation".into());
    };
    let manifest = read_optional(&root.join(".codex-plugin/plugin.json"))?;
    let Some(manifest) = manifest else {
        return Ok(false);
    };
    let manifest: Value =
        serde_json::from_str(&manifest).map_err(|_| "Invalid Cito marketplace manifest")?;
    if manifest["name"] != "cito" || manifest["mcpServers"] != "./.mcp.json" {
        return Ok(false);
    }
    let Some(mcp) = read_optional(&root.join(".mcp.json"))? else {
        return Ok(false);
    };
    let mcp: Value =
        serde_json::from_str(&mcp).map_err(|_| "Invalid Cito marketplace MCP configuration")?;
    let entry = &mcp["mcpServers"]["cito"];
    Ok(entry["enabled"] != false
        && entry["url"].is_null()
        && entry["command"]
            .as_str()
            .is_some_and(|c| is_cito_mcp_command(c, true)))
}

fn setup(req: &Value) -> Result<Value> {
    let home = codex_home(req);
    let path = home.join("config.toml");
    let command = state(req)
        .join("bin/cito-mcp")
        .to_string_lossy()
        .into_owned();
    let op = str_at(req, "op").unwrap_or("");
    if op == "setup_inspect" {
        let old = read_optional(&path)?;
        let d = parse(old.as_deref())?;
        let configured = direct_mcp_configured(&d) || marketplace_mcp_configured(&d, &home)?;
        return Ok(
            json!({"ok":true,"installed":path.parent().map(Path::exists).unwrap_or(false)||binary(req).is_some(),"configured":configured,"paths":[path]}),
        );
    }
    let remove = op == "setup_remove";
    let action = mutate(req, "codex", &path, |old| {
        let mut d = parse(old)?;
        let entry = mcp_entry(&d);
        let external = entry.is_some_and(|entry| entry.get("url").is_some());
        let existing_command = entry.and_then(mcp_command);
        if remove {
            let direct_owned =
                !external && existing_command.is_some_and(|c| is_cito_mcp_command(c, true));
            if let Some(plugin) = d
                .get_mut("plugins")
                .and_then(|plugins| plugins.get_mut("cito@cito"))
                .filter(|plugin| plugin.is_table_like() && enabled(plugin))
            {
                // Keep the installed bundle and per-plugin settings for reconnect.
                plugin["enabled"] = value(false);
            }
            if direct_owned {
                let t = d["mcp_servers"]
                    .as_table_like_mut()
                    .ok_or("mcp_servers must be a table")?;
                t.remove("cito");
                if t.is_empty() {
                    d.remove("mcp_servers");
                }
            }
        } else {
            if external {
                return Err("Cannot replace an external Cito MCP URL with a local command".into());
            }
            check_mcp_command(req, existing_command, &command)?;
            if !d.contains_key("mcp_servers") {
                d["mcp_servers"] = Item::Table(Table::new());
            }
            if d["mcp_servers"].as_table_like().is_none() {
                return Err("mcp_servers must be a table".into());
            }
            if d["mcp_servers"].get("cito").is_none() {
                d["mcp_servers"]["cito"] = Item::Table(Table::new());
            }
            let t = &mut d["mcp_servers"]["cito"];
            if t.as_table_like().is_none() {
                return Err("mcp_servers.cito must be a table".into());
            }
            t["command"] = value(command);
            t["args"] = value(toml_edit::Array::new());
            t["enabled"] = value(true);
        }
        let next = d.to_string();
        Ok(if old.is_none() && next.is_empty() {
            None
        } else {
            Some(next)
        })
    })?;
    remove_setup_runtime(req, "activity/codex", None)?;
    Ok(json!({"ok":true,"actions":[action]}))
}
fn activity_at(row: &Value) -> Option<u64> {
    str_at(row, "cito_recency_ms")?.parse().ok()
}

const WAKE_EFFECT_TAIL: usize = 256;

fn settle_effects(ledger: &mut Value, at: u64) {
    // An observed DB revision covers all serialized insertions up to this point.
    if let Some(effects) = ledger["effects"].as_array_mut() {
        for effect in effects.iter_mut() {
            if let Some(hash) = effect.get_mut("pending").map(Value::take) {
                *effect = hash;
            }
        }
    }
    // Another submission (including an interrupted one) at the same source
    // tick cannot revoke an earlier confirmed insertion's unspent credit.
    if ledger["fallback"]["revision"] != at {
        ledger["fallback"] = json!({"revision":at,"at_ms":at});
    }
}
fn consume_effect(ledger: &mut Value, hash: &str) -> bool {
    // Older checkpoints may have discarded prefix identities. Retire only
    // that legacy count; new overflow always requires an exact match.
    if let Some(n) = ledger["unscanned_prefix"].as_u64().filter(|&n| n > 0) {
        if n == 1 {
            ledger.as_object_mut().unwrap().remove("unscanned_prefix");
        } else {
            ledger["unscanned_prefix"] = json!(n - 1);
        }
        return true;
    }
    if let Some(older) = ledger["older_effects"].as_object_mut() {
        if let Some(n) = older.get(hash).and_then(Value::as_u64).filter(|&n| n > 0) {
            if n == 1 {
                older.remove(hash);
            } else {
                older.insert(hash.into(), json!(n - 1));
            }
            return true;
        }
    }
    if let Some(effects) = ledger["effects"].as_array_mut() {
        if let Some(index) = effects.iter().position(|value| value == hash) {
            effects.remove(index);
            return true;
        }
    }
    false
}

const WAKE_LEDGER: &str = "Codex wake batch ledger";

fn wake_receipts(ledger: &Value) -> Result<WakeReceiptLedger> {
    WakeReceiptLedger::from_string_rows(&ledger["wake_batches"])
        .ok_or_else(|| "Invalid wake batch ledger".into())
}

enum QueuePlan {
    Replay {
        confirmed: bool,
    },
    Submit {
        bin: PathBuf,
        evicted: Option<EvictedWakeReceipt>,
    },
}

// Called with wake.lock held. Reserve the batch and its activity attribution
// in the same fsynced atomic write, before making any external queue call.
fn prepare_queue(
    req: &Value,
    path: &Path,
    batch: Option<&str>,
    text: &str,
    target: &Result<ThreadLookup>,
) -> Result<QueuePlan> {
    use sha2::{Digest, Sha256};
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(path)?;
    let receipts = batch
        .map(|id| wake_receipts(&ledger).map(|rows| (id, rows)))
        .transpose()?;
    if let Some(receipt) = receipts.as_ref().and_then(|(id, rows)| rows.lookup(id)) {
        return Ok(QueuePlan::Replay {
            confirmed: receipt == WakeReceipt::Confirmed,
        });
    }
    match target {
        Ok(ThreadLookup::Missing) => return Err("Codex thread is missing or ineligible".into()),
        Ok(ThreadLookup::Found(row)) if thread_archived(row) => {
            return Err("Codex thread is archived".into());
        }
        Err(error) if batch.is_some() => return Err(error.clone()),
        _ => {} // An unavailable legacy index does not veto the queue driver.
    }
    let bin = binary(req).ok_or("Codex binary was not found")?;
    let evicted = if let Some((batch, mut rows)) = receipts {
        let evicted = rows.reserve(batch, WAKE_LEDGER)?;
        ledger["wake_batches"] = rows.to_string_rows();
        evicted
    } else {
        None
    };
    let hash = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
    if ledger["effects"].is_null() {
        ledger["effects"] = json!([]);
    }
    let effects = ledger["effects"]
        .as_array_mut()
        .ok_or("Invalid Codex wake effects")?;
    effects.push(json!({"pending":hash}));
    // The newest reservation stays in the tail for rollback. Older entries
    // still need exact attribution, including when the rollout is unavailable.
    let overflow = effects.len().saturating_sub(WAKE_EFFECT_TAIL);
    let older = effects.drain(..overflow).collect::<Vec<_>>();
    for effect in &older {
        if let Some(hash) = effect.as_str().or_else(|| effect["pending"].as_str()) {
            let count = &mut ledger["older_effects"][hash];
            *count = json!(count.as_u64().unwrap_or(0).saturating_add(1));
        }
    }
    atomic_write(path, ledger.to_string().as_bytes())?;
    Ok(QueuePlan::Submit { bin, evicted })
}

fn record_effect(path: &Path, at: u64, confirmed: bool) -> Result<()> {
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(path)?;
    settle_effects(&mut ledger, at);
    if confirmed {
        // A scan can precede confirmation. Only published work has already
        // been credited, not every genuine turn seen by the rollout scanner.
        ledger["fallback"]["user_at_ms"] = ledger["cursor"]["user_activity"]["at_ms"].clone();
    }
    atomic_write(path, ledger.to_string().as_bytes())
}

fn confirm_batch(path: &Path, batch: &str) -> Result<()> {
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(path)?;
    let mut receipts = wake_receipts(&ledger)?;
    if !receipts.confirm(batch) {
        return Err("Cannot find wake batch reservation".into());
    }
    ledger["wake_batches"] = receipts.to_string_rows();
    atomic_write(path, ledger.to_string().as_bytes())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpenEffect {
    Pending,
    Confirmed,
}

fn open_effects(ledger: &Value) -> Result<Vec<(String, OpenEffect)>> {
    if ledger["open_batches"].is_null() {
        return Ok(Vec::new());
    }
    let invalid = || "Invalid Codex open batch ledger".to_owned();
    let rows: Vec<(String, String)> =
        serde_json::from_value(ledger["open_batches"].clone()).map_err(|_| invalid())?;
    let mut ids = HashSet::new();
    if rows.len() > MAX_WAKE_RECEIPTS || rows.iter().any(|(id, _)| !ids.insert(id)) {
        return Err(invalid());
    }
    rows.into_iter()
        .map(|(id, status)| match status.as_str() {
            "pending" => Ok((id, OpenEffect::Pending)),
            "confirmed" => Ok((id, OpenEffect::Confirmed)),
            _ => Err(invalid()),
        })
        .collect()
}

fn remember_open(path: &Path, batch: &str, status: OpenEffect) -> Result<()> {
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(path)?;
    let mut opened = open_effects(&ledger)?;
    opened.retain(|(id, _)| id != batch);
    opened.push((batch.into(), status));
    // Match the horizon of the insertion ledger, including host-only checkpoints
    // written by an older plugin that did not persist its own insertion receipt.
    let overflow = opened.len().saturating_sub(MAX_WAKE_RECEIPTS);
    opened.drain(..overflow);
    ledger["open_batches"] = json!(opened
        .into_iter()
        .map(|(id, status)| (
            id,
            match status {
                OpenEffect::Pending => "pending",
                OpenEffect::Confirmed => "confirmed",
            }
        ))
        .collect::<Vec<_>>());
    atomic_write(path, ledger.to_string().as_bytes())
}

fn abandon_effect(
    path: &Path,
    batch: Option<&str>,
    evicted: Option<EvictedWakeReceipt>,
    text: &str,
) -> Result<()> {
    use sha2::{Digest, Sha256};
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(path)?;
    let hash = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
    if let Some(effects) = ledger["effects"].as_array_mut() {
        if let Some(index) = effects.iter().rposition(|value| value["pending"] == hash) {
            effects.remove(index);
        }
    }
    if let Some(batch) = batch {
        let mut receipts = wake_receipts(&ledger)?;
        if !receipts.rollback(batch, evicted) {
            return Err("Cannot find in-flight wake batch reservation".into());
        }
        ledger["wake_batches"] = receipts.to_string_rows();
    }
    atomic_write(path, ledger.to_string().as_bytes())
}

fn observe_source(req: &Value, row: &Value) -> Result<()> {
    let Some(sid) = raw_str_at(row, "id") else {
        return Ok(());
    };
    let path = activity_ledger_path(req, "codex", sid);
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(&path)?;
    let cli = row["source"] == "cli";
    if ledger["cli"] != cli {
        ledger["cli"] = json!(cli);
        atomic_write(&path, ledger.to_string().as_bytes())?;
    }
    Ok(())
}

fn transient_database_error(error: &str) -> bool {
    matches!(
        error,
        "Session database is busy" | "Session database deadline exceeded"
    )
}
fn idle_wake_guard(path: &Path) -> Result<Option<FileLock>> {
    FileLock::try_acquire_shared(path).map_err(|_| "Cannot inspect in-flight wake".into())
}
fn source_activity(req: &Value, row: &Value) -> Result<Value> {
    use sha2::{Digest, Sha256};
    use std::io::{Seek, SeekFrom};
    let path = activity_ledger_path(req, "codex", raw_str_at(row, "id").unwrap_or(""));
    std::fs::create_dir_all(path.parent().ok_or("Invalid activity path")?)
        .map_err(|_| "Cannot save session activity")?;
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(&path)?;
    let Some(recency) = activity_at(row) else {
        return Ok(Value::Null);
    };
    // Migrate the legacy cursor on the first successful checkpoint. Take the
    // embedded cursor so its potentially large consumed map is never cloned.
    let (mut cached, mut changed) = match ledger.as_object_mut().unwrap().remove("cursor") {
        Some(cursor) => (cursor, false),
        None => (read_json(&path.with_extension("source.json"))?, true),
    };
    // Keep a source-derived high-water mark in milliseconds. The old cursor
    // stored raw source units, so migrate both clocks together only once.
    let legacy = cached["revision_ms"].is_null();
    let revision = recency.max(
        cached["revision_ms"]
            .as_u64()
            .or_else(|| cached["revision"].as_u64().map(normalize_epoch_ms))
            .unwrap_or(0),
    );
    // Do not consume a user-shaped queue record before its attribution commits.
    // Hold the shared guard through checkpointing so a wake cannot start mid-scan.
    // The nonblocking acquisition avoids waiting on a wake that needs our ledger lock.
    let Some(_idle) = idle_wake_guard(&path.with_extension("wake.lock"))? else {
        return Ok(json!({"revision":revision,"at_ms":recency,"kind":"cito_effect"}));
    };
    if ledger["effects"].as_array().is_some_and(|effects| {
        effects.iter().any(|e| e.get("pending").is_some())
            || (!effects.is_empty() && ledger["fallback"].is_null())
    }) {
        // The writer exited without publishing its receipt. Fence the observed revision
        // once; a later DB advance can qualify genuine work even without a transcript.
        settle_effects(&mut ledger, recency);
        changed = true;
    }
    let mut scanned_activity = None;
    let mut user_activity = cached["user_activity"].clone();
    if let Some(raw) = user_activity["revision"].as_u64().filter(|_| legacy) {
        user_activity["revision"] = json!(normalize_epoch_ms(raw));
        cached["user_activity"] = user_activity.clone();
        changed = true;
    }
    if let Some(rollout) = raw_str_at(row, "rollout_path") {
        match std::fs::File::open(rollout) {
            Ok(mut file) => {
                let metadata = file
                    .metadata()
                    .map_err(|_| "Cannot inspect session activity")?;
                let same_source = cached["device"] == metadata.dev()
                    && cached["inode"] == metadata.ino()
                    && cached["offset"]
                        .as_u64()
                        .is_some_and(|offset| offset <= metadata.len());
                let mut offset = if same_source {
                    cached["offset"].as_u64().unwrap_or(0)
                } else {
                    0
                };
                let mut latest = if same_source {
                    cached["user_at_ms"].as_u64()
                } else {
                    None
                };
                // Replay consumed *records*, not just message text. A subsequent real
                // turn with the same text must still qualify. Drop records absent from
                // the replacement after the rescan.
                let mut consumed = match cached.as_object_mut().and_then(|c| c.remove("consumed")) {
                    Some(Value::Object(counts)) if counts.values().all(Value::is_u64) => counts,
                    _ => {
                        changed = true;
                        serde_json::Map::new()
                    }
                };
                let mut replay = if same_source {
                    serde_json::Map::new()
                } else {
                    std::mem::take(&mut consumed)
                };
                let mut saw_effect = same_source && cached["saw_effect"] == true;
                let mut carrier = if same_source {
                    cached["carrier"].clone()
                } else {
                    Value::Null
                };
                file.seek(SeekFrom::Start(offset))
                    .map_err(|_| "Cannot read session activity")?;
                let mut reader = BufReader::new(file);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let n = reader
                        .read_until(b'\n', &mut line)
                        .map_err(|_| "Cannot read session activity")?;
                    // Never checkpoint a partially appended JSONL record.
                    if n == 0 || !line.ends_with(b"\n") {
                        break;
                    }
                    offset += n as u64;
                    let Ok(event) = serde_json::from_str::<Value>(&String::from_utf8_lossy(&line))
                    else {
                        continue;
                    };
                    let payload = &event["payload"];
                    if matches!(
                        payload["type"].as_str(),
                        Some("task_started" | "turn_started" | "task_complete" | "turn_complete")
                    ) || (payload["type"] == "message" && payload["role"] == "assistant")
                    {
                        carrier = Value::Null;
                    }
                    let text = if payload["type"] == "user_message" {
                        payload["message"].as_str().map(str::to_owned)
                    } else if payload["type"] == "message" && payload["role"] == "user" {
                        payload["content"].as_array().map(|a| {
                            a.iter()
                                .filter_map(|v| v["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                    } else {
                        None
                    };
                    let Some(text) = text else {
                        continue;
                    };
                    let hash = format!("{:x}", Sha256::digest(text.as_bytes()));
                    if carrier["hash"] == hash
                        && carrier["kind"] != payload["type"]
                        && carrier["turn_id"] == payload["turn_id"]
                    {
                        carrier = Value::Null;
                        continue;
                    }
                    carrier =
                        json!({"hash":hash,"kind":payload["type"],"turn_id":payload["turn_id"]});
                    let fingerprint =
                        || format!("{:x}", Sha256::digest(event.to_string().as_bytes()));
                    let replayed = !replay.is_empty()
                        && replay.get_mut(&fingerprint()).is_some_and(|count| {
                            let Some(left) = count.as_u64().and_then(|n| n.checked_sub(1)) else {
                                return false;
                            };
                            *count = json!(left);
                            true
                        });
                    let effect = replayed || consume_effect(&mut ledger, &hash);
                    if effect {
                        let count = consumed.entry(fingerprint()).or_insert(json!(0));
                        *count = json!(count.as_u64().unwrap().saturating_add(1));
                        changed = true;
                        saw_effect = true;
                    } else if let Some(at) = event["timestamp"].as_str().and_then(parse_rfc3339_ms)
                    {
                        latest = Some(latest.unwrap_or(0).max(at));
                    }
                }
                // Keep the source clock distinct from the logical revision published
                // to the daemon. A shared wake tick is usable once, never on replay.
                let previous = user_activity["revision"].as_u64().unwrap_or(0);
                let mut user_db_ms = cached["user_db_ms"].as_u64().unwrap_or(previous);
                if let Some(at) = latest {
                    let shared_tick = recency == user_db_ms
                        && ledger["fallback"]["revision"] == recency
                        && ledger["fallback"]["user_at_ms"]
                            .as_u64()
                            .is_some_and(|before| at > before);
                    if user_activity.is_null()
                        || (at > user_activity["at_ms"].as_u64().unwrap_or(0)
                            && (recency > user_db_ms || shared_tick))
                    {
                        let published = if user_activity.is_null() {
                            revision
                        } else {
                            revision.max(previous.saturating_add(1))
                        };
                        user_activity = json!({"revision":published,"at_ms":at,"kind":"user_turn"});
                        user_db_ms = revision;
                        if let Some(fallback) = ledger["fallback"].as_object_mut() {
                            fallback.remove("user_at_ms");
                        }
                    }
                }
                let next = json!({"device":metadata.dev(),"inode":metadata.ino(),"offset":offset,"user_at_ms":latest,"user_activity":user_activity,"user_db_ms":user_db_ms,"saw_effect":saw_effect,"revision_ms":revision,"carrier":carrier});
                changed |= cached != next;
                cached = next;
                cached["consumed"] = Value::Object(consumed);
                scanned_activity = Some(if saw_effect {
                    json!({"revision":revision,"at_ms":recency,"kind":"cito_effect"})
                } else {
                    Value::Null
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Cannot read session activity".into()),
        }
    }
    if changed || cached["revision_ms"] != revision {
        if let Some(cached) = cached.as_object_mut() {
            cached.remove("revision");
        }
        cached["revision_ms"] = json!(revision);
        ledger["cursor"] = cached;
        atomic_write(&path, ledger.to_string().as_bytes())?;
    }
    if !user_activity.is_null() {
        return Ok(user_activity);
    }
    if let Some(activity) = scanned_activity {
        return Ok(activity);
    }
    if let Some(effect_at) = ledger["fallback"]["at_ms"].as_u64() {
        let kind = if recency <= effect_at {
            "cito_effect"
        } else {
            "user_turn"
        };
        return Ok(json!({"revision":revision,"at_ms":recency,"kind":kind}));
    }
    Ok(json!({"revision":revision,"at_ms":recency,"kind":"unknown"}))
}
fn thread_source_predicates(columns: &[Value]) -> impl Iterator<Item = &str> {
    [
        ("thread_source", "(thread_source IS NULL OR thread_source = '' OR thread_source = 'user')"),
        ("source", "(source IS NULL OR (source NOT IN ('exec','subagent') AND source NOT LIKE '%\"subagent\"%'))"),
    ]
    .into_iter()
    .filter_map(|(name, predicate)| columns.iter().any(|c| c["name"] == name).then_some(predicate))
}

// Normalize before comparison, including the inner display slice and the
// explicit lookup used to fence wake activity. Prefer the new column per row.
fn thread_recency_sql(columns: &[Value]) -> String {
    let mut candidates = ["recency_at_ms", "updated_at"]
        .into_iter()
        .filter(|name| columns.iter().any(|c| c["name"] == *name))
        .map(|name| {
            let text = format!("CAST({name} AS TEXT)");
            format!("CASE WHEN {text} != '' AND {text} NOT GLOB '*[^0-9]*' THEN CAST({name} AS INTEGER) END")
        });
    let raw = match (candidates.next(), candidates.next()) {
        (Some(first), Some(second)) => format!("COALESCE({first}, {second})"),
        (Some(only), None) => only,
        _ => return "NULL".into(),
    };
    format!("(CASE WHEN {raw} < {EPOCH_MILLIS_THRESHOLD} THEN {raw} * {MILLIS_PER_SECOND} ELSE {raw} END)")
}

enum ThreadLookup {
    Unindexed,
    Missing,
    Found(Value),
}

fn row_for_id(req: &Value, id: &str) -> Result<ThreadLookup> {
    let path = db(req);
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(ThreadLookup::Unindexed);
    }
    let connection = ReadOnlySqlite::open(&path, Duration::from_millis(1200))?;
    let columns = connection.rows("PRAGMA table_info(threads)")?;
    if columns.is_empty() {
        return Ok(ThreadLookup::Unindexed);
    }
    let recency = thread_recency_sql(&columns);
    let mut sql = format!("SELECT *, {recency} AS cito_recency_ms FROM threads WHERE id = ?");
    for predicate in thread_source_predicates(&columns) {
        sql.push_str(" AND ");
        sql.push_str(predicate);
    }
    let row = connection.rows_params(&sql, &[id])?.into_iter().next();
    drop(connection);
    if let Some(row) = row {
        // A ledger write failure must not discard an authoritative SQLite row.
        let _ = observe_source(req, &row);
        Ok(ThreadLookup::Found(row))
    } else {
        Ok(ThreadLookup::Missing)
    }
}

fn thread_archived(row: &Value) -> bool {
    row["archived"].as_str().is_some_and(|value| value != "0")
}

fn thread_open(row: &Value) -> Result<bool> {
    if thread_archived(row) {
        return Ok(false);
    }
    // The MCP transport may be a forwarder, not the interactive CLI or app.
    interactive_running(&Value::Null)
}
fn try_rows(req: &Value) -> Result<Vec<Value>> {
    let path = db(req);
    if !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(vec![]);
    }
    let connection = ReadOnlySqlite::open(&path, Duration::from_millis(1200))?;
    let columns = connection.rows("PRAGMA table_info(threads)")?;
    let has = |name: &str| columns.iter().any(|c| c["name"] == name);
    if !has("id") || !has("cwd") {
        return Ok(vec![]);
    }
    let projection = [
        "id",
        "cwd",
        "name",
        "title",
        "git_branch",
        "git_origin_url",
        "archived",
        "thread_source",
        "source",
        "rollout_path",
    ]
    .into_iter()
    .filter(|column| has(column))
    .collect::<Vec<_>>()
    .join(", ");
    // Rust's str::trim uses Unicode White_Space. Use those same code points
    // before the inner LIMIT, without normalizing the returned opaque IDs.
    const SPACE: &str = "char(9,10,11,12,13,32,133,160,5760,8192,8193,8194,8195,8196,8197,8198,8199,8200,8201,8202,8232,8233,8239,8287,12288)";
    let non_blank = format!("trim(id,{SPACE}) != '' AND trim(cwd,{SPACE}) != ''");
    let mut predicates = vec![non_blank.as_str()];
    if has("archived") && req["cli_cmd"] != "unlisten" {
        predicates.push("archived = 0");
    }
    predicates.extend(thread_source_predicates(&columns));
    let mut order = vec![];
    if has("archived") && req["cli_cmd"] == "unlisten" {
        order.push("archived ASC");
    }
    let recency = thread_recency_sql(&columns);
    let recency_order = format!("{recency} DESC");
    order.push(&recency_order);
    order.push("rowid DESC");
    let predicate = predicates.join(" AND ");
    let order = order.join(", ");
    let mut params = Vec::new();
    let window = if req["op"] == "discover_sessions" {
        let mut placeholders = |key: &str| {
            let start = params.len();
            params.extend(
                req[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
            vec!["?"; params.len() - start].join(",")
        };
        let retained = placeholders("retained_session_ids");
        let listening = placeholders("listening_session_ids");
        let cutoff = now_ms().saturating_sub(req["recent_window_ms"].as_u64().unwrap_or(900_000));
        // One coherent snapshot covers display, recent enrollment and restoration.
        // Reserve the display slice for open threads that are not already listening.
        format!(" AND (id IN ({retained}) OR rowid IN (SELECT rowid FROM threads WHERE {predicate} AND id NOT IN ({listening}) ORDER BY {order} LIMIT 8) OR {recency} >= {cutoff})")
    } else {
        String::new()
    };
    let rows = connection.rows_params(
        &format!("SELECT {projection}, {recency} AS cito_recency_ms FROM threads WHERE {predicate}{window} ORDER BY {order}"),
        &params,
    )?;
    drop(connection);
    for row in &rows {
        let _ = observe_source(req, row);
    }
    Ok(rows)
}
fn metadata_id(req: &Value) -> Result<Option<String>> {
    let mut ids = vec![];
    for source in [&req["meta"], &req["_meta"]] {
        for key in ["openai/threadId", "threadId", "codexThreadId"] {
            if let Some(s) = raw_str_at(source, key) {
                ids.push(s.to_string())
            }
        }
    }
    for source in [&req["meta"], &req["_meta"], &req["headers"]] {
        let turn = &source["x-codex-turn-metadata"];
        let fragments = turn
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(turn));
        for fragment in fragments {
            let parsed = if let Some(s) = fragment.as_str() {
                serde_json::from_str::<Value>(s).map_err(|_| "Invalid turn metadata JSON")?
            } else {
                fragment.clone()
            };
            for key in ["thread_id", "session_id"] {
                if let Some(s) = raw_str_at(&parsed, key) {
                    ids.push(s.into())
                }
            }
        }
    }
    if caller_supplied_pid(req)?.is_none() {
        if let Some(s) = raw_str_at(req, "explicit_session_id") {
            if [&req["meta"], &req["_meta"]]
                .iter()
                .any(|source| str_at(source, "expected_harness").is_some_and(|id| id != "codex"))
            {
                return Err("Conflicting caller metadata".into());
            }
            ids.push(s.into());
        }
        for source in [&req["meta"], &req["_meta"]] {
            if str_at(source, "expected_harness") == Some("codex") {
                if let Some(s) = raw_str_at(source, "expected_session_id") {
                    ids.push(s.into())
                }
            }
        }
    }
    if let Some(s) = env_value(req, "CODEX_THREAD_ID") {
        if !s.trim().is_empty() {
            ids.push(s)
        }
    }
    ids.sort();
    ids.dedup();
    if ids.len() > 1 {
        return Err("Conflicting caller metadata".into());
    }
    Ok(ids.pop())
}
fn thread_title(row: &Value) -> Option<&str> {
    str_at(row, "name").or_else(|| str_at(row, "title"))
}

fn row_caller(req: &Value, r: &Value) -> Value {
    let cwd = raw_str_at(r, "cwd")
        .or_else(|| raw_str_at(req, "cwd"))
        .unwrap_or("");
    let canonical = matches!(req["op"].as_str(), Some("resolve_caller" | "verify"))
        .then(|| Path::new(cwd).canonicalize().ok())
        .flatten();
    let cwd = canonical.as_deref().and_then(Path::to_str).unwrap_or(cwd);
    let sid = raw_str_at(r, "id").unwrap_or("");
    let title = thread_title(r);
    let endpoint = pid(req).filter(|p| process_command(*p).is_ok_and(|cmd| matches_process(&cmd)));
    if r.get("git_branch").is_some() || r.get("git_origin_url").is_some() {
        // SQLite metadata is authoritative, including absent values. Do not
        // launch git once per historical thread during discovery.
        return remember_process(json!({"harness":"codex","session_id":sid,"cwd":cwd,
            "endpoint_pid":endpoint,"branch":r["git_branch"],
            "repo":str_at(r,"git_origin_url").and_then(normalize_repo),
            "title":title.unwrap_or_else(||Path::new(cwd).file_name().and_then(|s|s.to_str()).unwrap_or("session"))}));
    }
    caller(req, "codex", sid, cwd, endpoint, title)
}
// Queue children inherit the cancelable plugin's process group. Local
// cleanup only reaps the child; the host owns group-wide cancellation.
fn wake_command(req: &Value, program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    if let Some(env) = req["env"].as_object() {
        command.envs(
            env.iter()
                .filter_map(|(key, value)| Some((key, value.as_str()?))),
        );
    }
    command
        .env("CODEX_HOME", codex_home(req))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

// The proxy relays the private app-server control socket byte-for-byte. Keep
// the same absolute deadline across handshake, frames and RPCs.
struct ProxyIo {
    stream: UnixStream,
    deadline: Instant,
    upgrade_budget: Option<usize>,
}
impl ProxyIo {
    fn remaining(&self) -> io::Result<Duration> {
        remaining_budget(self.deadline).ok_or_else(|| {
            io::Error::new(io::ErrorKind::TimedOut, "Codex queue protocol timed out")
        })
    }
}
impl Read for ProxyIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        let Some(budget) = &mut self.upgrade_budget else {
            return self.stream.read(buf);
        };
        if *budget == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "WebSocket upgrade exceeds 8 KiB",
            ));
        }
        let limit = buf.len().min(*budget);
        let read = self.stream.read(&mut buf[..limit])?;
        *budget -= read;
        Ok(read)
    }
}
impl Write for ProxyIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

// The queue CLI only accepts --message in argv. Stream large cards to the
// running app server without starting a second queue authority.
fn queue_over_stdio(req: &Value, bin: &Path, sid: &str, text: &str) -> Result<Option<bool>> {
    use std::os::fd::OwnedFd;
    use tungstenite::{client::client_with_config, protocol::WebSocketConfig, Message};
    const MAX_MESSAGE: usize = 2 * 1024 * 1024;
    let deadline = Instant::now() + Duration::from_secs(10);
    let (stream, remote) = UnixStream::pair().map_err(|error| error.to_string())?;
    let input = remote.try_clone().map_err(|error| error.to_string())?;
    let mut child = wake_command(req, bin)
        .args(["app-server", "proxy"])
        .stdin(Stdio::from(OwnedFd::from(input)))
        .stdout(Stdio::from(OwnedFd::from(remote)))
        .spawn()
        .map_err(|error| error.to_string())?;
    let result = (|| -> Result<Option<bool>> {
        let io = ProxyIo {
            stream,
            deadline,
            upgrade_budget: Some(8192),
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (mut socket, _) = client_with_config("ws://localhost/rpc", io, Some(config))
            .map_err(|e| e.to_string())?;
        socket.get_mut().upgrade_budget = None;
        let mut exchange = |id: u64, method: &str, params: Value| -> Result<Value> {
            let mut request = json!({"method":method,"params":params});
            if id != 0 {
                request["id"] = json!(id);
            }
            socket
                .send(Message::text(request.to_string()))
                .map_err(|e| e.to_string())?;
            if id == 0 {
                return Ok(Value::Null);
            }
            loop {
                let text = match socket.read().map_err(|e| e.to_string())? {
                    Message::Text(text) => text,
                    // Tungstenite queues the pong; the next read flushes it.
                    Message::Ping(_) | Message::Pong(_) => continue,
                    Message::Close(_) => {
                        return Err("Codex queue proxy closed the WebSocket".into())
                    }
                    _ => return Err("Invalid Codex queue WebSocket message".into()),
                };
                let response: Value =
                    serde_json::from_str(text.as_str()).map_err(|e| e.to_string())?;
                if response.get("method").is_none() && response["id"] == id {
                    return Ok(response);
                }
            }
        };
        let initialized = exchange(
            1,
            "initialize",
            json!({"clientInfo":{"name":"cito","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}),
        )?;
        if !initialized["result"].is_object() {
            return Err("Codex queue proxy rejected initialization".into());
        }
        exchange(0, "initialized", json!({}))?;
        let response = exchange(
            2,
            "thread/queue/add",
            json!({"threadId":sid,"clientUserMessageId":random_uuid_v4(),"input":[{"type":"text","text":text,"text_elements":[]}]}),
        );
        let Ok(response) = response else {
            return Ok(None); // The submitted operation may already have committed.
        };
        if let Some(code) = response["error"]["code"].as_i64() {
            // Admission failures prove no insertion. Internal failures can
            // occur while assembling a receipt for an already committed item.
            return Ok(match code {
                -32602..=-32600 => Some(false),
                _ => None,
            });
        }
        if !response["result"]["queuedSubmission"]["id"].is_string() {
            return Ok(None);
        }
        Ok(Some(true))
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn submit_queue(req: &Value, bin: &Path, sid: &str, text: &str, tracked: bool) -> Result<bool> {
    if text.len() < 64 * 1024 && !text.contains('\0') {
        let mut command = wake_command(req, bin);
        command.args(["queue", "--thread", sid, "--message", text]);
        match command.spawn() {
            Ok(mut child) => {
                let exited = matches!(wait_child_exit(&child, Duration::from_secs(10)), Ok(true));
                if !exited {
                    let _ = child.kill();
                }
                let status = child.wait();
                let received = exited && status.is_ok();
                let succeeded = received && status.is_ok_and(|s| s.success());
                // Keep legacy, untracked exit reporting. A tracked batch must
                // retain its reservation if exec succeeded but the receipt failed.
                return if received && !succeeded && !tracked {
                    Err("Codex queue command failed".into())
                } else {
                    Ok(succeeded)
                };
            }
            Err(error) if error.raw_os_error() == Some(libc::E2BIG) => {} // Nothing was submitted.
            Err(error) => return Err(error.to_string()),
        }
    }
    match queue_over_stdio(req, bin, sid, text)? {
        Some(false) => Err("Codex queue command failed".into()),
        receipt => Ok(receipt == Some(true)),
    }
}

pub fn handle(req: &Value) -> Result<Value> {
    admit_plugin_request(req)?;
    let op = str_at(req, "op").unwrap_or("");
    if matches!(op, "setup_inspect" | "setup_apply" | "setup_remove") {
        return setup(req);
    }
    if matches!(op, "resolve_caller" | "verify") {
        if let Err(e) = explicit_pid(req) {
            return Ok(error("INVALID_INPUT", e));
        }
    }
    match op {
        "discover_sessions" => {
            let running = interactive_running(req)?;
            let sessions = if running {
                try_rows(req)?
                    .iter()
                    .map(|r| {
                        let mut c = row_caller(req, r);
                        // One unreadable rollout must not discard unrelated threads.
                        // Unknown activity cannot enroll an idle activity-mode session.
                        c["activity"] = source_activity(req, r).unwrap_or(Value::Null);
                        c["updated_at_ms"] = json!(activity_at(r));
                        Ok(c)
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                vec![]
            };
            let response = json!({"ok":true,"sessions":sessions});
            // Include one_shot's newline and never publish a partial inventory:
            // the daemon uses this result to reconcile retained sessions.
            if serde_json::to_vec(&response)
                .map_err(|e| e.to_string())?
                .len()
                + 1
                >= 1_048_576
            {
                return Err("Codex discovery response exceeds its output budget".into());
            }
            Ok(response)
        }
        "resolve_caller" | "verify" => {
            let explicit = match metadata_id(req) {
                Ok(v) => v,
                Err(e) => return Ok(error("INVALID_INPUT", e)),
            };
            if caller_supplied_pid(req)?.is_some() {
                return Ok(error(
                    if explicit.is_some() {
                        "INVALID_INPUT"
                    } else {
                        "BINDING_REQUIRED"
                    },
                    "Conflicting caller metadata: explicit bridge PID cannot claim a Codex thread",
                ));
            }
            let stdio = explicit_pid(req)?.is_some();
            let cli = str_at(req, "cli_cmd").is_some();
            let transport = pid(req);
            let owner = transport
                .filter(|_| explicit.is_none())
                .and_then(transport_owner_harness);
            if owner.is_some_and(|harness| harness != "codex") {
                return Ok(error(
                    "BINDING_REQUIRED",
                    "Transport belongs to another harness",
                ));
            }
            let allow_workspace = match transport {
                Some(_) if cli => owner == Some("codex") || expects_harness(req, "codex"),
                Some(_) => stdio && owner == Some("codex"),
                None => {
                    cli || expects_harness(req, "codex")
                        || [req, &req["meta"], &req["_meta"]]
                            .iter()
                            .all(|source| source["http_transport"] != true)
                }
            };
            let rows = if explicit.is_none() && allow_workspace {
                try_rows(req)?
            } else {
                Vec::new()
            };
            let known_thread = explicit
                .as_deref()
                .map(|id| row_for_id(req, id))
                .transpose()?;
            let needs_cached_pid = matches!(known_thread, Some(ThreadLookup::Unindexed))
                || (explicit.is_none() && !cli && (!stdio || rows.is_empty()));
            if needs_cached_pid && (!stdio || req["cached_caller"].is_object()) {
                match cached_caller(
                    req,
                    "codex",
                    explicit.as_deref(),
                    None,
                    matches_process,
                    |_| Ok(()),
                ) {
                    Ok(Some(c)) => return Ok(json!({"ok":true,"caller":c})),
                    Err(e) => return Ok(e),
                    Ok(None) => {}
                }
            }
            let row = if let Some((id, thread)) = explicit.as_deref().zip(known_thread) {
                let row = match thread {
                    ThreadLookup::Found(row) => row,
                    ThreadLookup::Unindexed if req["require_open"] == false => {
                        json!({"id":id,"cwd":req["cwd"]})
                    }
                    ThreadLookup::Unindexed => {
                        return Ok(error(
                            "BINDING_REQUIRED",
                            "Codex thread index is unavailable",
                        ));
                    }
                    ThreadLookup::Missing => {
                        return Ok(error(
                            "SESSION_NOT_OPEN",
                            "Codex thread is missing or ineligible",
                        ));
                    }
                };
                if req["require_open"] != false && !thread_open(&row)? {
                    return Ok(error("SESSION_NOT_OPEN", "Codex thread is not open"));
                }
                row
            } else {
                let require_open = req["require_open"] != false;
                // Generic session mismatches are not authoritative cross-provider
                // conflicts. Filter them out before counting eligible threads.
                let cwd = raw_str_at(req, "cwd");
                let canonical = cwd.and_then(|cwd| Path::new(cwd).canonicalize().ok());
                let mut eligible = rows.into_iter().filter(|row| {
                    raw_str_at(row, "cwd").is_some_and(|recorded| {
                        Some(recorded) == cwd
                            || canonical.as_ref().is_some_and(|cwd| {
                                Path::new(recorded)
                                    .canonicalize()
                                    .is_ok_and(|root| &root == cwd)
                            })
                    }) && !has_generic_session_mismatch(
                        req,
                        raw_str_at(row, "id").unwrap_or(""),
                        None,
                    ) && (!require_open || !thread_archived(row))
                });
                let binding_required =
                    || error("BINDING_REQUIRED", "Codex thread metadata is required");
                let Some(first) = eligible.next() else {
                    return Ok(binding_required());
                };
                // For non-archived rows thread_open checks the same live process
                // set, so sample it once for this resolution.
                if require_open && !thread_open(&first)? {
                    return Ok(binding_required());
                }
                if let Some(second) = eligible.next() {
                    // With no explicit thread, the remaining metadata fences
                    // are common to all candidates.
                    let identity = json!({"harness":"codex","session_id":first["id"]});
                    if let Err(e) = verify(&identity, req, None) {
                        return Ok(error("INVALID_INPUT", e));
                    }
                    let candidates: Vec<_> = [first, second]
                        .into_iter()
                        .chain(eligible)
                        .map(|row| json!({"session_id":row["id"],"title":thread_title(&row),"updated_at":activity_at(&row)}))
                        .collect();
                    let mut response = error("AMBIGUOUS_CALLER", "Multiple active Codex threads share this directory; specify --session <session_id> or call from inside the target thread.");
                    response["candidates"] = json!(candidates);
                    return Ok(response);
                }
                first
            };
            let c = row_caller(req, &row);
            if let Err(e) = verify(&c, req, None) {
                return Ok(error("INVALID_INPUT", e));
            }
            Ok(json!({"ok":true,"caller":c}))
        }
        "probe" => {
            let id = raw_str_at(req, "session_id").unwrap_or("");
            let home = codex_home(req);
            let config = read_optional(&home.join("config.toml"))?;
            let doc = parse(config.as_deref())?;
            if !direct_mcp_configured(&doc) && !marketplace_mcp_configured(&doc, &home)? {
                return Ok(
                    json!({"ok":true,"status":"closed_definitive","current_session_id":id,"reason":"Integration is disconnected"}),
                );
            }
            let (status, reason) = match row_for_id(req, id) {
                Ok(ThreadLookup::Found(row)) => match thread_open(&row) {
                    Ok(true) => ("alive", None),
                    Ok(false) => ("closed_definitive", None),
                    Err(error) => ("transient_error", Some(error)),
                },
                Ok(ThreadLookup::Missing) => ("closed_definitive", None),
                Ok(ThreadLookup::Unindexed) => (
                    "transient_error",
                    Some("Codex thread index is unavailable".into()),
                ),
                Err(error) if transient_database_error(&error) => ("transient_error", Some(error)),
                Err(error) => return Err(error),
            };
            Ok(json!({"ok":true,"status":status,"current_session_id":id,"reason":reason}))
        }
        "update_badge" => Ok(error(
            "UNSUPPORTED",
            "Codex does not support session badges",
        )),
        "wake" => {
            let sid = raw_str_at(req, "session_id").ok_or("Session ID is required")?;
            let text = req["text"].as_str().ok_or("Wake text is required")?;
            let path = activity_ledger_path(req, "codex", sid);
            let batch = str_at(req, "batch_id");
            let host_confirmed = req["queue_confirmed"] == true;
            // A carried confirmation is authoritative even after the old
            // endpoint's local receipt disappears. It also proves insertion.
            let host_queued = req["queue_written"] == true || host_confirmed;
            let unavailable = |reason: &str| json!({"ok":true,"outcome":"driver_unavailable","queue_written":false,"reason":reason});
            let mut batch_error = None;
            // Serialize both effects and their receipts across plugin invocations.
            let _wake_guard = match FileLock::acquire(&path.with_extension("wake.lock")) {
                Ok(guard) => guard,
                Err(_) if host_queued => {
                    return Ok(
                        json!({"ok":true,"outcome":"driver_unavailable","queue_written":true,"queue_confirmed":host_confirmed,"reason":"Cannot guard wake effects"}),
                    );
                }
                Err(_) => return Ok(unavailable("Cannot guard wake effects")),
            };
            let target = row_for_id(req, sid);
            let (submitted, queue_confirmed) = if host_queued {
                let confirmed = host_confirmed
                    || batch.is_some_and(|id| {
                        read_json(&path)
                            .and_then(|ledger| wake_receipts(&ledger))
                            .is_ok_and(|receipts| {
                                receipts.lookup(id) == Some(WakeReceipt::Confirmed)
                            })
                    });
                (false, confirmed)
            } else {
                match prepare_queue(req, &path, batch, text, &target) {
                    Ok(QueuePlan::Replay { confirmed }) => (false, confirmed),
                    Ok(QueuePlan::Submit { bin, evicted }) => {
                        match submit_queue(req, &bin, sid, text, batch.is_some()) {
                            Ok(confirmed) => {
                                if let Some(batch) = batch.filter(|_| confirmed) {
                                    batch_error = confirm_batch(&path, batch).err();
                                }
                                (true, confirmed)
                            }
                            Err(failure) => {
                                // Err means the tracked insertion never reached the
                                // queue, or the server explicitly rejected it. A
                                // lost receipt instead returns Ok(false) above.
                                let mut response = match abandon_effect(&path, batch, evicted, text)
                                {
                                    Ok(()) => unavailable(&failure),
                                    Err(_) => unavailable(&format!(
                                        "{failure}; Cannot clear failed wake attribution"
                                    )),
                                };
                                if batch.is_some() {
                                    response["submission_rejected"] = json!(true);
                                }
                                return Ok(response);
                            }
                        }
                    }
                    Err(error) => return Ok(unavailable(&error)),
                }
            };
            // Neither an attribution error nor a lost confirmation write can erase
            // the live insertion receipt. An absent row cannot disprove a known CLI.
            let row = if submitted {
                row_for_id(req, sid)
            } else {
                target
            };
            let ineligible = matches!(&row, Ok(ThreadLookup::Missing))
                || matches!(&row, Ok(ThreadLookup::Found(row)) if thread_archived(row));
            let cli_thread = match &row {
                Ok(ThreadLookup::Found(row)) => row["source"] == "cli",
                _ => read_json(&path).is_ok_and(|ledger| ledger["cli"] == true),
            };
            let retry_routing = row.as_ref().err().is_some_and(|error| {
                batch.is_some()
                    || !cli_thread && req["wake"] != false && transient_database_error(error)
            });
            let attribution_error = row
                .and_then(|row| {
                    let activity = match row {
                        ThreadLookup::Found(row) if submitted => activity_at(&row),
                        _ => None,
                    };
                    if let Some(at) = activity {
                        record_effect(&path, at, queue_confirmed)
                            .map_err(|e| format!("Cannot save activity attribution: {e}"))?;
                    }
                    Ok(())
                })
                .err()
                .or(batch_error);
            let mut result = json!({"ok":true,"outcome":"delivered_unconfirmed","queue_written":true,"queue_confirmed":queue_confirmed,"insertion_unknown":!queue_confirmed,"reason":attribution_error});
            let open = batch
                .filter(|_| queue_confirmed)
                .map(|batch| {
                    open_effects(&read_json(&path)?).map(|effects| {
                        effects
                            .into_iter()
                            .find_map(|(id, status)| (id == batch).then_some(status))
                    })
                })
                .transpose();
            let open = match open {
                Ok(open) => open.flatten(),
                Err(error) => {
                    result["delivered"] = json!(false);
                    result["reason"] = json!(error);
                    return Ok(result);
                }
            };
            if open == Some(OpenEffect::Confirmed) {
                result["outcome"] = json!("delivered");
                result["open_confirmed"] = json!(true);
                return Ok(result);
            }
            if batch.is_some() && ineligible {
                result["reason"] = json!("Codex thread is no longer eligible");
                return Ok(result);
            }
            if !queue_confirmed {
                return Ok(result); // Unknown insertion is not permission to open.
            }
            if retry_routing {
                // Explicitly false preserves the insertion checkpoint for retry.
                result["delivered"] = json!(false);
                return Ok(result);
            }
            if cli_thread || req["wake"] == false {
                result["outcome"] = json!("delivered");
                return Ok(result);
            }
            if !desktop_app_running() {
                if open == Some(OpenEffect::Pending) {
                    result["delivered"] = json!(false);
                    result["reason"] = json!("Codex desktop is not running");
                } else {
                    result["outcome"] = json!("delivered");
                }
                return Ok(result);
            }
            if let Some(batch) = batch.filter(|_| open.is_none()) {
                if remember_open(&path, batch, OpenEffect::Pending).is_err() {
                    result["delivered"] = json!(false);
                    result["reason"] = json!("Cannot save pending Codex open effect");
                    return Ok(result);
                }
            }
            if !host_queued && req["checkpoint_only"] == true {
                // The host rechecks unreadness and binding ownership before open.
                result["open_confirmed"] = json!(false);
                result["continue_wake"] = json!(true);
                return Ok(result);
            }
            let mut command = wake_command(
                req,
                env_value(req, "CITO_OPEN_BIN").unwrap_or_else(|| "/usr/bin/open".into()),
            );
            command.args([
                "-g",
                &format!(
                    "codex://threads/wake/{}",
                    url::form_urlencoded::byte_serialize(sid.as_bytes())
                        .collect::<String>()
                        .replace('+', "%20")
                ),
            ]);
            let opened = run_command_with_timeout(command, Duration::from_secs(3))
                .is_ok_and(|output| output.is_some_and(|o| o.status.success()));
            result["open_confirmed"] = json!(opened);
            if !opened {
                // The receiver revalidates binding and unreadness before retrying.
                result["delivered"] = json!(false);
                result["reason"] = json!("Codex open effect was not confirmed");
            } else {
                result["outcome"] = json!("delivered");
                if batch.is_some_and(|batch| {
                    remember_open(&path, batch, OpenEffect::Confirmed).is_err()
                }) {
                    result["reason"] = json!(
                        "Codex opened the thread but the local checkpoint could not be saved"
                    );
                }
            }
            Ok(result)
        }
        _ => Ok(error("INVALID_INPUT", "Unknown plugin operation")),
    }
}
