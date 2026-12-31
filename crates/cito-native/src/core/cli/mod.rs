mod args;
mod output;
mod receipt;
mod request;
mod sign_in;
mod status;
mod terminal;
mod usage;

pub use crate::core::control_client::control_request;
pub use crate::core::presentation::exit_cli_error;
pub use args::{parse_cli, unknown_flag};
pub use sign_in::run_login;
pub use status::format_status;
pub(super) use status::project_status;
pub use terminal::write_stdout;
pub use usage::{command_usage, USAGE};

use crate::core::{
    http_boundary::coded_error,
    identity::string,
    presentation::{envelope_error_code, presentation_error},
};
use crate::plugins::{ensure_daemon, LoadedPlugins, NativeConfig};
use args::{inbox_policy, management_cli};
use output::{format_ambiguous_caller, format_management_receipt, format_receipt, project_whoami};
use receipt::{cli_settlement, receipt_warnings, snapshot_rows};
use request::{cli_control, management_request, mcp_cli_request};
use serde_json::{json, Value};
use std::io::IsTerminal;
use terminal::terminal_text;

pub fn run_cli_command(cmd: &str, args: &[String], config: &NativeConfig, plugins: &LoadedPlugins) {
    let json_output = args.iter().any(|a| a == "--json");
    let result = (|| -> Result<u8, String> {
        let (input, meta) = parse_cli(cmd, args, plugins)?;
        ensure_daemon(config)?;
        let managed = management_cli(cmd)
            || (cmd == "rename" && (input["target"].is_string() || input["hub"].is_string()))
            || (cmd == "unlisten" && (input["target"].is_string() || input["device"].is_string()));
        let payload = if managed {
            management_request(cmd, &input, &meta, config)?
        } else if cmd == "whoami" {
            let mut action = input.clone();
            action["op"] = json!("whoami");
            project_whoami(&control_request(config, &action)?)
        } else if cmd == "inbox" && inbox_policy(&input) {
            let mut action = input.clone();
            action["op"] = json!("human_inbox_update");
            cli_control(config, &action)?
        } else if matches!(cmd, "listen" | "unlisten") && meta["expected_harness"] == "human" {
            let mut action = json!({"op":"set_human_device","attach":cmd=="listen"});
            if let Some(hub) = input.get("hub") {
                action["hub"] = hub.clone();
            }
            cli_control(config, &action)?
        } else if cmd == "rename" || cmd == "status" || input["all"] == true {
            let action = match cmd {
                "rename" => json!({"op":"rename_session","title":input["title"],"meta":meta}),
                "status" => json!({"op":"get_snapshot","read_only":true}),
                _ => {
                    let mut action = json!({"op":"unlisten_all"});
                    if let Some(hub) = input.get("hub") {
                        action["hub"] = hub.clone();
                    }
                    action
                }
            };
            // Untargeted rename preserves daemon-side caller attribution, local
            // title persistence, and its explicit per-Hub ControlCommand fanout.
            let payload = cli_control(config, &action)?;
            if cmd == "status" {
                let (_, _, rest) =
                    crate::core::config::read_normalized_config(&config.config_path)?;
                project_status(
                    payload,
                    input.get("hub"),
                    rest.get("host_name").and_then(Value::as_str),
                )?
            } else {
                payload
            }
        } else {
            mcp_cli_request(config, cmd, &input, &meta)?
        };
        let (payload, exit) = cli_settlement(payload);
        if json_output {
            write_stdout(format_args!("{payload}\n"))?;
        } else if envelope_error_code(&payload) == Some("AMBIGUOUS_CALLER") {
            eprint!("{}", format_ambiguous_caller(&payload, &meta));
        } else if exit == 2 {
            eprintln!(
                "Approval required: {}. Run cito approvals list on the target Hub.",
                crate::core::identity::sanitize_single_line_text(string(&payload, "approval_id"))
            );
        } else {
            if exit == 0
                || (cmd == "grant"
                    && input["subcommand"] == "revoke-all"
                    && payload["committed"] == true)
            {
                let text = if managed {
                    format_management_receipt(cmd, &input, &payload)
                } else {
                    format_receipt(
                        cmd,
                        &payload,
                        &input,
                        &meta,
                        std::io::stdout().is_terminal(),
                    )
                };
                // Let the terminal soft-wrap without altering literal data.
                write_stdout(format_args!("{}", terminal_text(&text)))?;
            } else if payload["settlement"]["execution_status"] == "superseded" {
                eprintln!("Approved, but not executed because the target or session changed.");
            }
            if cmd != "send" || exit != 0 {
                for warning in receipt_warnings(&payload) {
                    eprintln!("Warning: {}", terminal_text(&warning));
                }
            }
            if cmd == "grant" && input["subcommand"] == "revoke-all" {
                for row in snapshot_rows(&payload, "outcomes").filter(|row| row["ok"] == false) {
                    eprintln!(
                        "Could not revoke {}: {}",
                        string(row, "grant_id"),
                        presentation_error(string(row, "error"))
                    );
                }
            }
        }
        Ok(exit)
    })();
    match result {
        Ok(0) => {}
        Ok(code) => std::process::exit(i32::from(code)),
        Err(e) => {
            if json_output {
                eprintln!("{e}");
            } else {
                if cmd == "unlisten" && coded_error(&e).0 == "DETACH_PENDING" {
                    eprintln!("Stop or detach incomplete. Some changes may have applied. Check cito status before retrying.");
                }
                eprintln!("{}", presentation_error(&e));
            }
            std::process::exit(1);
        }
    }
}
