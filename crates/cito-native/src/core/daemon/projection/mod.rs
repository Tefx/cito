//! Shared projections for the daemon's companion, CLI, and MCP surfaces.

mod activity;
mod addresses;
mod directory;
mod fleet;
mod frames;
mod sample;
mod sessions;
mod settings;

use serde_json::Value;

pub(super) use addresses::{
    address_peers, include_local_peers, sender_display_address, sender_route,
};
pub(super) use directory::{directory_identity, project_directory_peers, DirectoryScope};
pub(super) use sample::{own_inbox, HubSample, InventoryStatus};
pub(super) use sessions::scope_generation;

fn project_fields(row: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|key| row.get(*key).map(|value| ((*key).into(), value.clone())))
            .collect(),
    )
}
