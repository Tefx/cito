use crate::support::*;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::{fs::MetadataExt, net::UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use toml_edit::{value, DocumentMut, Item, Table};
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
    config_home(req, "CITO_CODEX_HOME", "~/.codex").join("state_5.sqlite")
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
fn setup(req: &Value) -> Result<Value> {
    let path = config_home(req, "CITO_CODEX_HOME", "~/.codex").join("config.toml");
    let command = state(req)
        .join("bin/cito-mcp")
        .to_string_lossy()
        .into_owned();
    let op = str_at(req, "op").unwrap_or("");
    if op == "setup_inspect" {
        let old = read_optional(&path)?;
        let d = parse(old.as_deref())?;
        let configured = mcp_entry(&d).is_some_and(|entry| {
            entry.get("enabled").and_then(Item::as_bool) != Some(false)
                && mcp_command(entry).is_some_and(|c| is_cito_mcp_command(c, true))
        });
        return Ok(
            json!({"ok":true,"installed":path.parent().map(Path::exists).unwrap_or(false)||binary(req).is_some(),"configured":configured,"paths":[path]}),
        );
    }
    let remove = op == "setup_remove";
    let action = mutate(req, "codex", &path, |old| {
        let mut d = parse(old)?;
        let existing_command = mcp_entry(&d).and_then(mcp_command);
        if remove {
            if !existing_command.is_some_and(|c| is_cito_mcp_command(c, true)) {
                return Ok(old.map(str::to_owned));
            }
            if let Some(t) = d.get_mut("mcp_servers").and_then(Item::as_table_like_mut) {
                t.remove("cito");
                if t.is_empty() {
                    d.remove("mcp_servers");
                }
            }
        } else {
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
fn activity_at(row: &Value) -> Option<(u64, u64)> {
    let revision = str_at(row, "recency_at_ms")
        .or_else(|| str_at(row, "updated_at"))?
        .parse::<u64>()
        .ok()?;
    Some((revision, normalize_epoch_ms(revision)))
}
fn settle_effects(ledger: &mut Value, revision: u64, at: u64) {
    // An observed DB revision covers all serialized insertions up to this point.
    if let Some(effects) = ledger["effects"].as_array_mut() {
        for effect in effects {
            if let Some(hash) = effect.get_mut("pending").map(Value::take) {
                *effect = hash;
            }
        }
    }
    ledger["fallback"] = json!({"revision":revision,"at_ms":at});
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
    let mut effects = ledger["effects"].as_array().cloned().unwrap_or_default();
    effects.push(json!({"pending":hash}));
    let overflow = effects.len().saturating_sub(256);
    if overflow > 0 {
        // Reserve the evicted prefix before matching any retained (possibly
        // identical) hashes. Stay conservative until the retained tail is seen.
        ledger["unscanned_prefix"] = json!(ledger["unscanned_prefix"]
            .as_u64()
            .unwrap_or(0)
            .saturating_add(overflow as u64));
        effects.drain(..overflow);
    }
    ledger["effects"] = json!(effects);
    atomic_write(path, ledger.to_string().as_bytes())?;
    Ok(QueuePlan::Submit { bin, evicted })
}

fn record_effect(path: &Path, revision: u64, at: u64) -> Result<()> {
    let _lock = FileLock::acquire(&path.with_extension("lock"))?;
    let mut ledger = read_json(path)?;
    settle_effects(&mut ledger, revision, at);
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
    let previous_ledger = ledger.clone();
    let Some((source_revision, recency)) = activity_at(row) else {
        return Ok(Value::Null);
    };
    // Migrate the legacy cursor on the first successful checkpoint. Once present,
    // the embedded cursor and effect consumption share a single atomic rename.
    let mut cached = match ledger.get("cursor") {
        Some(cursor) => cursor.clone(),
        None => read_json(&path.with_extension("source.json"))?,
    };
    // Retain the maximum observed source integer, never a refresh counter. This
    // also prevents a source timestamp rollback from decreasing the revision.
    let revision = source_revision.max(cached["revision"].as_u64().unwrap_or(0));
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
        settle_effects(&mut ledger, source_revision, recency);
    }
    let mut scanned_activity = None;
    let mut user_activity = cached["user_activity"].clone();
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
                let mut consumed: std::collections::BTreeMap<String, usize> =
                    serde_json::from_value(cached["consumed"].take()).unwrap_or_default();
                let mut replay = if same_source {
                    Default::default()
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
                    let hash = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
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
                        && replay.get_mut(&fingerprint()).is_some_and(|n| {
                            if *n == 0 {
                                false
                            } else {
                                *n -= 1;
                                true
                            }
                        });
                    let prefix = ledger["unscanned_prefix"].as_u64();
                    let effect = if replayed {
                        true
                    } else if let Some(n) = prefix.filter(|&n| n > 0) {
                        ledger["unscanned_prefix"] = json!(n - 1);
                        true
                    } else {
                        let matched = ledger["effects"]
                            .as_array_mut()
                            .and_then(|effects| {
                                let index = effects.iter().position(|value| value == &hash)?;
                                effects.remove(index);
                                Some(())
                            })
                            .is_some();
                        if prefix.is_some()
                            && ledger["effects"].as_array().is_some_and(Vec::is_empty)
                        {
                            ledger
                                .as_object_mut()
                                .map(|fields| fields.remove("unscanned_prefix"));
                        }
                        matched || prefix.is_some()
                    };
                    if effect {
                        *consumed.entry(fingerprint()).or_default() += 1;
                        saw_effect = true;
                    } else if let Some(at) = event["timestamp"].as_str().and_then(parse_rfc3339_ms)
                    {
                        latest = Some(latest.unwrap_or(0).max(at));
                    }
                }
                // Publish the two source observations together. A newer DB row
                // alone cannot make a previously published rollout turn fresh.
                if let Some(at) = latest {
                    let effect_revision = ledger["fallback"]["revision"].as_u64().unwrap_or(0);
                    if user_activity.is_null()
                        || (at > user_activity["at_ms"].as_u64().unwrap_or(0)
                            && source_revision
                                > effect_revision
                                    .max(user_activity["revision"].as_u64().unwrap_or(0)))
                    {
                        user_activity = json!({"revision":revision,"at_ms":at,"kind":"user_turn"});
                    }
                }
                cached = json!({"device":metadata.dev(),"inode":metadata.ino(),"offset":offset,"user_at_ms":latest,"user_activity":user_activity,"saw_effect":saw_effect,"revision":revision,"carrier":carrier,"consumed":consumed});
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
    cached["revision"] = json!(revision);
    ledger["cursor"] = cached;
    if ledger != previous_ledger {
        atomic_write(&path, ledger.to_string().as_bytes())?;
    }
    if !user_activity.is_null() {
        return Ok(user_activity);
    }
    if let Some(activity) = scanned_activity {
        return Ok(activity);
    }
    if let (Some(effect_revision), Some(effect_at)) = (
        ledger["fallback"]["revision"].as_u64(),
        ledger["fallback"]["at_ms"].as_u64(),
    ) {
        let kind = if source_revision <= effect_revision || recency <= effect_at {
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
    let mut sql = String::from("SELECT * FROM threads WHERE id = ?");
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
        "recency_at_ms",
        "updated_at",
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
    if has("recency_at_ms") {
        order.push("recency_at_ms DESC");
    }
    if has("updated_at") {
        order.push("updated_at DESC");
    }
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
        let recency = match (has("recency_at_ms"), has("updated_at")) {
            (true, true) => "COALESCE(recency_at_ms,updated_at,0)",
            (true, false) => "COALESCE(recency_at_ms,0)",
            (false, true) => "COALESCE(updated_at,0)",
            (false, false) => "0",
        };
        let cutoff = now_ms().saturating_sub(req["recent_window_ms"].as_u64().unwrap_or(900_000));
        // One coherent snapshot covers display, recent enrollment and restoration.
        // Reserve the display slice for open threads that are not already listening.
        format!(" AND (id IN ({retained}) OR rowid IN (SELECT rowid FROM threads WHERE {predicate} AND id NOT IN ({listening}) ORDER BY {order} LIMIT 8) OR CASE WHEN {recency}<{EPOCH_MILLIS_THRESHOLD} THEN {recency}*{MILLIS_PER_SECOND} ELSE {recency} END >= {cutoff})")
    } else {
        String::new()
    };
    let rows = connection.rows_params(
        &format!("SELECT {projection} FROM threads WHERE {predicate}{window} ORDER BY {order}"),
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
        if [&req["meta"], &req["_meta"]]
            .iter()
            .all(|source| str_at(source, "expected_harness").is_none_or(|id| id == "codex"))
        {
            if let Some(s) = raw_str_at(req, "explicit_session_id") {
                ids.push(s.into())
            }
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
fn row_caller(req: &Value, r: &Value) -> Value {
    let cwd = raw_str_at(r, "cwd")
        .or_else(|| raw_str_at(req, "cwd"))
        .unwrap_or("");
    let sid = raw_str_at(r, "id").unwrap_or("");
    let title = str_at(r, "name").or_else(|| str_at(r, "title"));
    if r.get("git_branch").is_some() || r.get("git_origin_url").is_some() {
        // SQLite metadata is authoritative, including absent values. Do not
        // launch git once per historical thread during discovery.
        return remember_process(json!({"harness":"codex","session_id":sid,"cwd":cwd,
            "endpoint_pid":pid(req),"branch":r["git_branch"],
            "repo":str_at(r,"git_origin_url").and_then(normalize_repo),
            "title":title.unwrap_or_else(||Path::new(cwd).file_name().and_then(|s|s.to_str()).unwrap_or("session"))}));
    }
    caller(req, "codex", sid, cwd, pid(req), title)
}
fn wake_command(req: &Value, program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    if let Some(env) = req["env"].as_object() {
        command.envs(
            env.iter()
                .filter_map(|(key, value)| Some((key, value.as_str()?))),
        );
    }
    command
        .env(
            "CODEX_HOME",
            config_home(req, "CITO_CODEX_HOME", "~/.codex"),
        )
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
}
impl ProxyIo {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::TimedOut, "Codex queue protocol timed out")
            })
    }
}
impl Read for ProxyIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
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

fn websocket_accept(key: &[u8; 24]) -> [u8; 20] {
    // RFC 6455 requires SHA-1 solely to confirm the upgrade (not authentication).
    // The fixed 60-byte key + GUID input always occupies exactly two blocks.
    let mut input = [0u8; 128];
    input[..24].copy_from_slice(key);
    input[24..60].copy_from_slice(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    input[60] = 0x80;
    input[126..].copy_from_slice(&480u16.to_be_bytes());
    let mut state = [
        0x67452301u32,
        0xefcdab89,
        0x98badcfe,
        0x10325476,
        0xc3d2e1f0,
    ];
    for block in input.chunks_exact(64) {
        let mut words = [0u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.into_iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a827999),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdc),
                _ => (b ^ c ^ d, 0xca62c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            [a, b, c, d, e] = [next, a, b.rotate_left(30), c, d];
        }
        for (value, delta) in state.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(delta);
        }
    }
    let mut digest = [0; 20];
    for (chunk, word) in digest.chunks_exact_mut(4).zip(state) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    digest
}

fn websocket_upgrade(stream: &mut BufReader<ProxyIo>) -> Result<()> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
    let key = STANDARD.encode(nonce);
    let expected = STANDARD.encode(websocket_accept(
        key.as_bytes()
            .try_into()
            .map_err(|_| "Invalid WebSocket key")?,
    ));
    write!(stream.get_mut(), "GET /rpc HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n").map_err(|e| e.to_string())?;
    let mut headers = stream.take(8192).lines();
    let status = headers.next().transpose().map_err(|e| e.to_string())?;
    if status
        .as_deref()
        .and_then(|line| line.split_whitespace().nth(1))
        != Some("101")
    {
        return Err("Codex queue proxy did not upgrade to WebSocket".into());
    }
    let (mut accept, mut upgrade, mut connection) = (false, false, false);
    for line in headers {
        let line = line.map_err(|e| e.to_string())?;
        if line.is_empty() {
            if accept && upgrade && connection {
                return Ok(());
            }
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("Sec-WebSocket-Accept") {
                accept = value.trim() == expected;
            } else if name.eq_ignore_ascii_case("Upgrade") {
                upgrade = value.trim().eq_ignore_ascii_case("websocket");
            } else if name.eq_ignore_ascii_case("Connection") {
                connection = value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case("upgrade"));
            }
        }
    }
    Err("Invalid Codex queue proxy upgrade response".into())
}

fn write_websocket(stream: &mut ProxyIo, opcode: u8, mut payload: Vec<u8>) -> Result<()> {
    let mut frame = vec![0x80 | opcode];
    match payload.len() {
        len @ 0..=125 => frame.push(0x80 | len as u8),
        len @ 126..=65_535 => {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        }
        len => {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
    }
    let mut mask = [0; 4];
    getrandom::getrandom(&mut mask).map_err(|e| e.to_string())?;
    frame.extend_from_slice(&mask);
    for (i, byte) in payload.iter_mut().enumerate() {
        *byte ^= mask[i % mask.len()];
    }
    stream
        .write_all(&frame)
        .and_then(|_| stream.write_all(&payload))
        .map_err(|e| e.to_string())
}

fn read_websocket(stream: &mut BufReader<ProxyIo>) -> Result<Value> {
    const MAX_MESSAGE: u64 = 2 * 1024 * 1024;
    let mut message = Vec::new();
    let mut fragmented = false;
    loop {
        let mut read = |bytes: &mut [u8]| stream.read_exact(bytes).map_err(|e| e.to_string());
        let mut header = [0; 2];
        read(&mut header)?;
        let (fin, opcode) = (header[0] & 0x80 != 0, header[0] & 0x0f);
        if header[0] & 0x70 != 0 || header[1] & 0x80 != 0 {
            return Err("Invalid Codex queue WebSocket frame".into());
        }
        let size = match header[1] {
            126 => {
                let mut raw = [0; 2];
                read(&mut raw)?;
                u64::from(u16::from_be_bytes(raw))
            }
            127 => {
                let mut raw = [0; 8];
                read(&mut raw)?;
                u64::from_be_bytes(raw)
            }
            n => u64::from(n),
        };
        match opcode {
            0 | 1 if (opcode == 0) == fragmented && size <= MAX_MESSAGE - message.len() as u64 => {
                let start = message.len();
                message.resize(start + size as usize, 0);
                read(&mut message[start..])?;
                if fin {
                    return serde_json::from_slice(&message).map_err(|e| e.to_string());
                }
                fragmented = true;
            }
            9 | 10 if fin && size <= 125 => {
                let mut payload = vec![0; size as usize];
                read(&mut payload)?;
                if opcode == 9 {
                    write_websocket(stream.get_mut(), 10, payload)?;
                }
            }
            8 => return Err("Codex queue proxy closed the WebSocket".into()),
            _ => return Err("Invalid Codex queue WebSocket message".into()),
        }
    }
}

// The queue CLI only accepts --message in argv. Stream large cards to the
// running app server without starting a second queue authority.
fn queue_over_stdio(req: &Value, bin: &Path, sid: &str, text: &str) -> Result<Option<bool>> {
    use std::os::fd::OwnedFd;
    use std::os::unix::process::CommandExt;
    let deadline = Instant::now() + Duration::from_secs(10);
    let (stream, remote) = UnixStream::pair().map_err(|error| error.to_string())?;
    let input = remote.try_clone().map_err(|error| error.to_string())?;
    let mut child = wake_command(req, bin)
        .args(["app-server", "proxy"])
        .stdin(Stdio::from(OwnedFd::from(input)))
        .stdout(Stdio::from(OwnedFd::from(remote)))
        .process_group(0)
        .spawn()
        .map_err(|error| error.to_string())?;
    let result = (|| -> Result<Option<bool>> {
        let mut stream = BufReader::new(ProxyIo { stream, deadline });
        websocket_upgrade(&mut stream)?;
        let mut exchange = |id: u64, method: &str, params: Value| -> Result<Value> {
            let mut request = json!({"method":method,"params":params});
            if id != 0 {
                request["id"] = json!(id);
            }
            write_websocket(stream.get_mut(), 1, request.to_string().into_bytes())?;
            if id == 0 {
                return Ok(Value::Null);
            }
            loop {
                let response = read_websocket(&mut stream)?;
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
    let _ = teardown_child_group(&mut child);
    result
}

fn submit_queue(req: &Value, bin: &Path, sid: &str, text: &str, tracked: bool) -> Result<bool> {
    use std::os::unix::process::CommandExt;
    if text.len() < 64 * 1024 && !text.contains('\0') {
        let mut command = wake_command(req, bin);
        command.args(["queue", "--thread", sid, "--message", text]);
        match command.process_group(0).spawn() {
            Ok(mut child) => {
                let exited = matches!(wait_child_exit(&child, Duration::from_secs(10)), Ok(true));
                let status = teardown_child_group(&mut child);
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
                        c["updated_at_ms"] = json!(activity_at(r).map(|(_, at)| at));
                        Ok(c)
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                vec![]
            };
            Ok(json!({"ok":true,"sessions":sessions}))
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
            let transport_pid = explicit_pid(req)?.is_some();
            if explicit.is_none()
                && transport_pid
                && pid(req).is_some_and(|p| {
                    process_command(p)
                        .is_ok_and(|cmd| is_agent_harness(&cmd) && !matches_process(&cmd))
                })
            {
                return Ok(error(
                    "BINDING_REQUIRED",
                    "Transport belongs to another harness",
                ));
            }
            let all = if explicit.is_none() {
                try_rows(req)?
            } else {
                Vec::new()
            };
            let known_thread = explicit
                .as_deref()
                .map(|id| row_for_id(req, id))
                .transpose()?;
            let needs_cached_pid = matches!(known_thread, Some(ThreadLookup::Unindexed))
                || (explicit.is_none()
                    && ((!transport_pid && str_at(req, "cli_cmd").is_none()) || all.is_empty()));
            if needs_cached_pid && (!transport_pid || req["cached_caller"].is_object()) {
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
                match thread {
                    ThreadLookup::Found(row) => {
                        if req["require_open"] != false && !thread_open(&row)? {
                            return Ok(error("SESSION_NOT_OPEN", "Codex thread is not open"));
                        }
                        row
                    }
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
                }
            } else if str_at(req, "cli_cmd").is_some()
                || transport_pid
                || (pid(req).is_none()
                    && ([&req["meta"], &req["_meta"]]
                        .iter()
                        .any(|source| str_at(source, "expected_harness") == Some("codex"))
                        || (req["http_transport"] != true
                            && [&req["meta"], &req["_meta"]]
                                .iter()
                                .all(|source| source["http_transport"] != true))))
            {
                match all
                    .iter()
                    .find(|r| r["cwd"] == req["cwd"])
                    .or_else(|| all.first())
                {
                    Some(r) => r.clone(),
                    None => {
                        return Ok(error(
                            "BINDING_REQUIRED",
                            "Codex thread metadata is required",
                        ))
                    }
                }
            } else {
                return Ok(error(
                    "BINDING_REQUIRED",
                    "Codex thread metadata is required",
                ));
            };
            let c = row_caller(req, &row);
            // A generic session fence cannot turn an inferred thread into an
            // authoritative cross-provider conflict. Let other providers resolve it.
            if explicit.is_none()
                && has_generic_session_mismatch(
                    req,
                    raw_str_at(&c, "session_id").unwrap_or(""),
                    None,
                )
            {
                return Ok(error("BINDING_REQUIRED", "Caller session mismatch"));
            }
            if let Err(e) = verify(&c, req, None) {
                return Ok(error("INVALID_INPUT", e));
            }
            Ok(json!({"ok":true,"caller":c}))
        }
        "probe" => {
            let inspection = setup(
                &json!({"op":"setup_inspect","env":req["env"],"state_dir":req["state_dir"],"plugin_dir":req["plugin_dir"]}),
            )?;
            if inspection["configured"] != true {
                return Ok(
                    json!({"ok":true,"status":"closed_definitive","reason":"Integration is disconnected"}),
                );
            }
            let id = raw_str_at(req, "session_id").unwrap_or("");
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
        "update_badge" => Ok(json!({"ok":true})),
        "wake" => {
            let sid = raw_str_at(req, "session_id").ok_or("Session ID is required")?;
            let text = req["text"].as_str().ok_or("Wake text is required")?;
            let path = activity_ledger_path(req, "codex", sid);
            let batch = str_at(req, "batch_id");
            let host_queued = req["queue_written"] == true;
            let unavailable = |reason: &str| json!({"ok":true,"outcome":"driver_unavailable","queue_written":false,"reason":reason});
            let mut batch_error = None;
            // Serialize both effects and their receipts across plugin invocations.
            let _wake_guard = match FileLock::acquire(&path.with_extension("wake.lock")) {
                Ok(guard) => guard,
                Err(_) if host_queued => {
                    return Ok(
                        json!({"ok":true,"outcome":"driver_unavailable","queue_written":true,"queue_confirmed":req["queue_confirmed"],"reason":"Cannot guard wake effects"}),
                    );
                }
                Err(_) => return Ok(unavailable("Cannot guard wake effects")),
            };
            let target = row_for_id(req, sid);
            let (submitted, queue_confirmed) = if host_queued {
                let confirmed = req["queue_confirmed"] == true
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
                                let reason = if abandon_effect(&path, batch, evicted, text).is_ok()
                                {
                                    failure
                                } else {
                                    format!("{failure}; Cannot clear failed wake attribution")
                                };
                                return Ok(unavailable(&reason));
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
                    if let Some((revision, at)) = activity {
                        record_effect(&path, revision, at)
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
