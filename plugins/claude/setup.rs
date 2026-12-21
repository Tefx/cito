use super::*;

pub(super) const EVENTS: [&str; 4] = ["Stop", "SessionStart", "UserPromptSubmit", "SessionEnd"];

fn shell_word(word: &str) -> String {
    if word
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/_-.@%+=:,".contains(&b))
    {
        word.to_owned()
    } else {
        shell_quote(word)
    }
}

fn bound_hook_command(env: &Value, dir: &Path) -> Option<String> {
    let profile = shell_quote(env["CITO_STATE_DIR"].as_str()?);
    let config = env["CITO_CONFIG_PATH"]
        .as_str()
        .map_or_else(String::new, |path| {
            format!("CITO_CONFIG_PATH={} ", shell_quote(path))
        });
    let path = dir.join("bin/cito-claude-hook");
    Some(format!(
        "CITO_STATE_DIR={profile} {config}{}",
        shell_word(path.to_str()?)
    ))
}

fn clean_hooks(v: &mut Value, owned: impl Fn(&Value) -> bool) {
    let Some(events) = v.get_mut("hooks").and_then(Value::as_object_mut) else {
        return;
    };
    let had_events = !events.is_empty();
    events.retain(|_, groups| {
        let Some(groups) = groups.as_array_mut() else {
            return true;
        };
        let before = groups.len();
        groups.retain_mut(|group| {
            let Some(hooks) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = hooks.len();
            hooks.retain(|hook| !owned(hook));
            !hooks.is_empty() || before == 0
        });
        !groups.is_empty() || before == 0
    });
    if had_events && events.is_empty() {
        v.as_object_mut().map(|o| o.remove("hooks"));
    }
}

struct SettingsEdit {
    path: PathBuf,
    old: Option<String>,
    next: Option<String>,
}

impl SettingsEdit {
    fn plan(path: PathBuf, transform: impl FnOnce(&mut Value) -> Result<()>) -> Result<Self> {
        let old = read_optional(&path)?;
        let mut value = match &old {
            Some(raw) => serde_json::from_str(raw)
                .map_err(|e| format!("Invalid JSON in {}: {e}", path.display()))?,
            None => json!({}),
        };
        if !value.is_object() {
            return Err(format!("Expected JSON object in {}", path.display()));
        }
        let original = value.clone();
        transform(&mut value)?;
        let next = if value == original {
            old.clone()
        } else {
            Some(format!(
                "{}\n",
                serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
            ))
        };
        Ok(Self { path, old, next })
    }

    fn action(&self, dry: bool, backup: Option<&Path>) -> Value {
        let status = if self.old == self.next {
            "unchanged"
        } else if self.old.is_none() {
            "created"
        } else {
            "updated"
        };
        json!({"target":"claude","path":self.path,"status":status,"backupPath":backup,"detail":if dry {"Planned configuration update"} else {"Configuration checked"}})
    }

    fn publish(&self, rollback: bool) -> Result<()> {
        let (expected, desired) = if rollback {
            (&self.next, &self.old)
        } else {
            (&self.old, &self.next)
        };
        let verify = || {
            if self.path.is_symlink() || read_optional(&self.path)? != *expected {
                return Err(format!(
                    "Claude configuration changed during setup: {}",
                    self.path.display()
                ));
            }
            Ok(())
        };
        if self.path.is_symlink() {
            return verify();
        }
        if read_optional(&self.path)? == *desired {
            return Ok(());
        }
        match desired {
            Some(bytes) => atomic_write_checked(&self.path, bytes.as_bytes(), None, verify),
            None => {
                verify()?;
                fs::remove_file(&self.path).map_err(|e| e.to_string())?;
                sync_parent(&self.path)
            }
        }
    }
}

fn sync_parent(path: &Path) -> Result<()> {
    fs::File::open(path.parent().ok_or("Missing configuration directory")?)
        .and_then(|dir| dir.sync_all())
        .map_err(|e| e.to_string())
}

// Claude reads two independent paths. Serialize Cito writers and journal the
// preimages before either rename so an interrupted pair can be rolled back.
fn rollback(journal: &Path, edits: &[SettingsEdit]) -> Result<()> {
    let mut failure = Ok(());
    for edit in edits.iter().rev() {
        if let Err(error) = edit.publish(true) {
            failure = Err(error);
        }
    }
    failure?;
    finish(journal)
}

fn finish(journal: &Path) -> Result<()> {
    fs::remove_file(journal).map_err(|e| e.to_string())?;
    sync_parent(journal)
}

fn recover(journal: &Path) -> Result<()> {
    let Some(raw) = read_optional(journal)? else {
        return Ok(());
    };
    let rows: [Value; 2] =
        serde_json::from_str(&raw).map_err(|_| "Invalid Claude setup journal")?;
    let decode = |row: Value| -> Option<SettingsEdit> {
        let field = |key| match row.get(key)? {
            Value::Null => Some(None),
            Value::String(s) => Some(Some(s.clone())),
            _ => None,
        };
        let path = PathBuf::from(row.get("path")?.as_str()?);
        path.is_absolute().then_some(SettingsEdit {
            path,
            old: field("old")?,
            next: field("next")?,
        })
    };
    let [first, second] = rows.map(decode);
    let edits = [
        first.ok_or("Invalid Claude setup journal")?,
        second.ok_or("Invalid Claude setup journal")?,
    ];
    rollback(journal, &edits)
}

fn prepare_journal(journal: &Path, edits: &[SettingsEdit; 2]) -> Result<()> {
    let rows = edits
        .each_ref()
        .map(|edit| json!({"path":edit.path,"old":edit.old,"next":edit.next}));
    atomic_write_with_mode(
        journal,
        &serde_json::to_vec(&rows).map_err(|e| e.to_string())?,
        Some(0o600),
    )
}

fn commit(journal: &Path, edits: &[SettingsEdit; 2]) -> Result<()> {
    if edits.iter().all(|edit| edit.old == edit.next) {
        return Ok(());
    }
    prepare_journal(journal, edits)?;
    let published = edits
        .iter()
        .try_for_each(|edit| edit.publish(false))
        .and_then(|()| {
            fs::remove_file(journal)
                .map_err(|e| format!("Cannot finalize Claude setup transaction: {e}"))
        });
    if let Err(error) = published {
        return match rollback(journal, edits) {
            Ok(()) => Err(error),
            Err(recovery) => Err(format!(
                "{error}; Claude configuration recovery pending: {recovery}"
            )),
        };
    }
    if let Err(error) = sync_parent(journal) {
        eprintln!("Claude configuration committed, but the journal directory could not be synced: {error}");
    }
    Ok(())
}

pub(super) fn setup(req: &Value) -> Result<Value> {
    let dir = config_home(req, "CITO_CLAUDE_HOME", "~/.claude");
    let settings = dir.join("settings.json");
    let registration = home(req).join(".claude.json");
    let journal = home(req).join(".claude.json.cito-transaction");
    let inspect = req["op"] == "setup_inspect";
    let dry = req["dry_run"] == true || inspect;
    let remove = req["op"] == "setup_remove";
    let _lock = if dry {
        None
    } else {
        let lock = FileLock::acquire(&home(req).join(".claude.json.cito.lock"))?;
        recover(&journal)?;
        Some(lock)
    };
    let profile = state(req);
    let command = profile.join("bin/cito-mcp");
    let runtime = profile.join("runtime/plugins/claude");
    let plugin = raw_str_at(req, "plugin_dir")
        .map(|s| expand(req, s))
        .unwrap_or_else(|| runtime.clone());
    let mut env = json!({"CITO_CLAUDE_CHANNEL":"1","CITO_STATE_DIR":profile});
    if let Some(config) = env_value(req, "CITO_CONFIG_PATH").filter(|s| !s.is_empty()) {
        env["CITO_CONFIG_PATH"] = json!(expand(req, &config));
    }
    let hook_command =
        bound_hook_command(&env, &plugin).ok_or("Claude setup paths must be valid UTF-8")?;
    let mut owned_hooks = Vec::new();
    for dir in [&plugin, &runtime, &profile.join("plugins/claude")] {
        let path = dir.join("bin/cito-claude-hook");
        let path = path.to_str().ok_or("Hook path must be valid UTF-8")?;
        owned_hooks.extend([shell_word(path), shell_quote(path)]);
        owned_hooks.extend(bound_hook_command(&env, dir));
    }
    let desired = json!({"type":"stdio","command":command,"args":[],"env":env});
    if inspect {
        if journal.try_exists().map_err(|e| e.to_string())? {
            return Ok(
                json!({"ok":true,"installed":true,"configured":false,"paths":[registration,settings]}),
            );
        }
        let settings_doc = read_json(&settings)?;
        let hooks_ok = EVENTS.iter().all(|event| {
            settings_doc["hooks"][event]
                .as_array()
                .is_some_and(|groups| {
                    groups
                        .iter()
                        .flat_map(|g| g["hooks"].as_array().into_iter().flatten())
                        .any(|entry| {
                            entry["type"] == "command" && entry["command"] == hook_command.as_str()
                        })
                })
        });
        let config = read_json(&registration)?;
        return Ok(
            json!({"ok":true,"installed":dir.exists() || registration.exists(),"configured":hooks_ok && config["mcpServers"]["cito"]==desired && !journal.exists(),"paths":[registration,settings]}),
        );
    }
    let targets = [
        publication_target(&registration)?,
        publication_target(&settings)?,
    ];
    if targets[0] == targets[1] {
        return Err("Claude configuration files must have distinct targets".into());
    }
    let owned = |entry: &Value| {
        str_at(entry, "command").is_some_and(|cmd| {
            Some(cmd) == command.to_str()
                || (entry["env"]["CITO_CLAUDE_CHANNEL"] == "1" && is_cito_mcp_command(cmd, true))
        })
    };
    let remove_server = |v: &mut Value| {
        if let Some(servers) = v.get_mut("mcpServers").and_then(Value::as_object_mut) {
            if servers.get("cito").is_some_and(owned) {
                servers.remove("cito");
                if servers.is_empty() {
                    v.as_object_mut().map(|o| o.remove("mcpServers"));
                }
            }
        }
    };
    let mut conflict = None;
    let server = SettingsEdit::plan(targets[0].clone(), |v| {
        let previous = &v["mcpServers"]["cito"];
        let old_env = &previous["env"];
        if old_env["CITO_CLAUDE_CHANNEL"] == "1" {
            if let Some(old_root) = raw_str_at(old_env, "CITO_STATE_DIR")
                .map(Path::new)
                .filter(|p| p.is_absolute())
            {
                if previous["command"].as_str().map(Path::new)
                    == Some(old_root.join("bin/cito-mcp").as_path())
                {
                    for dir in [
                        &plugin,
                        &old_root.join("runtime/plugins/claude"),
                        &old_root.join("plugins/claude"),
                    ] {
                        owned_hooks.extend(bound_hook_command(old_env, dir));
                    }
                }
            }
        }
        if remove {
            remove_server(v);
        } else {
            if v.get("mcpServers").is_none() {
                v["mcpServers"] = json!({});
            }
            let servers = v["mcpServers"]
                .as_object_mut()
                .ok_or("mcpServers must be an object")?;
            if let Err(error) = check_mcp_command(
                req,
                servers
                    .get("cito")
                    .filter(|entry| !owned(entry))
                    .map(|_| ""),
                command.to_str().ok_or("MCP command must be valid UTF-8")?,
            ) {
                conflict = Some(error);
            } else {
                servers.insert("cito".into(), desired);
            }
        }
        Ok(())
    })?;
    if let Some(error) = conflict {
        return Ok(
            json!({"ok":true,"actions":[{"target":"claude","path":server.path,"status":"conflict","backupPath":null,"detail":error}]}),
        );
    }
    let hooks = SettingsEdit::plan(targets[1].clone(), |v| {
        clean_hooks(v, |entry| {
            entry["type"] == "command"
                && entry["command"]
                    .as_str()
                    .is_some_and(|value| owned_hooks.iter().any(|owned| value == owned))
        });
        remove_server(v);
        if !remove {
            if v.get("hooks").is_none() {
                v["hooks"] = json!({});
            }
            let events = v["hooks"]
                .as_object_mut()
                .ok_or("hooks must be an object")?;
            for event in EVENTS {
                events
                    .entry(event)
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or("Hook groups must be arrays")?
                    .push(json!({"hooks":[{"type":"command","command":hook_command}]}));
            }
        }
        Ok(())
    })?;
    let edits = [server, hooks];
    let mut actions = Vec::new();
    for edit in &edits {
        let mut backup = None;
        if !dry && !remove && edit.old != edit.next {
            if let Some(old) = &edit.old {
                let mut name = edit.path.as_os_str().to_owned();
                name.push(format!(".bak.{}", random_uuid_v4()));
                let path = PathBuf::from(name);
                atomic_write_with_mode(&path, old.as_bytes(), Some(0o600))?;
                backup = Some(path);
            }
        }
        actions.push(edit.action(dry, backup.as_deref()));
    }
    if !dry {
        commit(&journal, &edits)?;
    }
    let mut result = json!({"ok":true,"actions":actions});
    if let Err(error) = remove_setup_runtime(req, "claude", Some("claude-pid-")) {
        let warning = format!("Claude configuration removed, but runtime cleanup failed: {error}");
        eprintln!("{warning}");
        result["warning"] = json!(warning);
    }
    Ok(result)
}

#[cfg(test)]
mod transaction_tests {
    use super::*;
    use crate::plugin::tests::Sandbox;

    #[test]
    fn failed_second_rename_restores_first_preimage() {
        let root = Sandbox::new();
        let journal = root.0.join("journal");
        let first = root.0.join("registration.json");
        // Valid target name, but the publication staging suffix exceeds NAME_MAX.
        let second = root.0.join("s".repeat(250));
        fs::write(&first, b"{}\n").unwrap();
        fs::write(&second, b"{}\n").unwrap();
        let edits = [first.clone(), second.clone()].map(|path| {
            SettingsEdit::plan(path, |doc| {
                doc["updated"] = json!(true);
                Ok(())
            })
            .unwrap()
        });
        assert!(commit(&journal, &edits).is_err());
        assert_eq!(fs::read(first).unwrap(), b"{}\n");
        assert_eq!(fs::read(second).unwrap(), b"{}\n");
        assert!(!journal.exists());
    }

    #[test]
    fn writable_setup_recovers_interrupted_pair_before_planning() {
        let root = Sandbox::new();
        let journal = root.0.join(".claude.json.cito-transaction");
        let registration = root.0.join(".claude.json");
        let edits = [registration.clone(), root.0.join("settings.json")].map(|path| {
            SettingsEdit::plan(path, |doc| {
                doc["interrupted"] = json!(true);
                Ok(())
            })
            .unwrap()
        });
        prepare_journal(&journal, &edits).unwrap();
        edits[0].publish(false).unwrap();
        let mut req = root.req();
        req["op"] = json!("setup_inspect");
        assert_eq!(setup(&req).unwrap()["configured"], false);
        assert!(registration.exists());
        req["op"] = json!("setup_remove");
        setup(&req).unwrap();
        assert!(!registration.exists());
        assert!(!edits[1].path.exists());
        assert!(!journal.exists());
    }
}
