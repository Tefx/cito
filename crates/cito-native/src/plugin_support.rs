// Shared plugin support facade. Keep these exports available to native plugins and core.
use std::{fs::File, time::Duration};

pub type Result<T> = std::result::Result<T, String>;

#[path = "plugin_support/caller.rs"]
pub mod caller;
pub use caller::*;

#[path = "plugin_support/endpoint.rs"]
mod endpoint;
pub use endpoint::*;

#[path = "plugin_support/files.rs"]
mod files;
pub use files::*;

#[path = "plugin_support/ipc.rs"]
mod ipc;
pub use ipc::*;

#[path = "plugin_support/process.rs"]
mod process;
pub use process::*;

#[path = "plugin_support/projection.rs"]
mod projection;
pub use projection::*;

#[path = "plugin_support/receipts.rs"]
mod receipts;
pub use receipts::*;

#[path = "plugin_support/request.rs"]
mod request;
pub use request::*;

#[path = "plugin_support/sqlite_reader.rs"]
mod sqlite_reader;
pub use sqlite_reader::*;

#[path = "plugin_support/time.rs"]
mod time;
pub use time::*;

#[path = "plugin_support/wake.rs"]
mod wake;
pub use wake::*;

#[path = "support/subprocess.rs"]
mod subprocess;
pub use subprocess::{
    child_exit_fd, poll_until, run_command_with_timeout, run_piped_command, wait_child_exit,
};
