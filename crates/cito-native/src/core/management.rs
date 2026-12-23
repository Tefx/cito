//! Shared Hub control wire types. Session selectors are not credentials.
//!
//! `node_control` and `host_control` take `{command, idempotency_key, caller?}`.
//! An agent's `caller` is either `{kind: "native", listener_id, host_id,
//! owner_token}` or `{kind: "hosted", listener_id, cloud_binding_proof}`. The
//! Hub authenticates the account separately; a Human request omits `caller`.
//! `approvals` takes the receipt's `approval_id` and the original `caller`.
//! A Human may list approvals, decide (`deny`, `approve`, `trust`), set
//! `management_policy`, and list or revoke `session_grants`.
//!
//! Token and local Hubs are cooperative trust domains. Policy constrains
//! authenticated requests identified as agents, not a peer with access to the
//! shared bearer or the same local process authority.

use ureq::serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub enum ControlCommand {
    Node(NodeCommand),
    Device(DeviceCommand),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
pub struct NodeCommand {
    pub listener_id: String,
    pub device: Option<String>,
    #[serde(flatten)]
    pub action: NodeAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[serde(crate = "ureq::serde")]
pub enum NodeAction {
    SetScope { scope: Scope },
    Rename { title: String },
    Pin,
    Unpin,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub enum Scope {
    #[serde(rename = "self")]
    SelfOnly,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
pub struct DeviceCommand {
    pub host_id: String,
    #[serde(flatten)]
    pub action: DeviceAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
#[serde(crate = "ureq::serde")]
pub enum DeviceAction {
    SetAutoListen { enabled: bool },
    StopAll,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub enum ResolvedTarget {
    Node {
        listener_id: String,
        revision: i64,
    },
    Attachment {
        listener_id: String,
        host_id: String,
        revision: i64,
    },
    Device {
        host_id: String,
        revision: i64,
        enrollment_cutoff: i64,
    },
}

/// Human-facing consequence, derived only from the command and frozen target.
pub fn describe_consequence(command: &ControlCommand, target: &ResolvedTarget) -> String {
    match (command, target) {
        (ControlCommand::Node(NodeCommand { action, .. }), ResolvedTarget::Node { listener_id, .. }) => match action {
            NodeAction::SetScope { scope: Scope::SelfOnly } => format!("Restrict {listener_id} to its owner on this Hub."),
            NodeAction::SetScope { scope: Scope::Workspace } => format!("Make {listener_id} visible to the workspace on this Hub."),
            NodeAction::Rename { title } => format!("Rename {listener_id} to {title:?} on this Hub only."),
            _ => "Invalid control target.".into(),
        },
        (ControlCommand::Node(NodeCommand { action, .. }), ResolvedTarget::Attachment { listener_id, host_id, .. }) => match action {
            NodeAction::Pin => format!("Switch {listener_id} on {host_id} to manual listening."),
            NodeAction::Unpin => format!("Switch {listener_id} on {host_id} to automatic listening."),
            NodeAction::Stop => format!("Stop {listener_id} on {host_id} until explicitly listened to again."),
            _ => "Invalid control target.".into(),
        },
        (ControlCommand::Device(DeviceCommand { action, .. }), ResolvedTarget::Device { host_id, enrollment_cutoff, .. }) => match action {
            DeviceAction::SetAutoListen { enabled } => format!("Turn automatic listening {} on {host_id} without clearing prior stops.", if *enabled { "on" } else { "off" }),
            DeviceAction::StopAll => format!("Stop agent attachments on {host_id} enrolled through revision {enrollment_cutoff}."),
        },
        _ => "Invalid control target.".into(),
    }
}

/// Flatten into `attachment_listen_explicit` with `key`, `data_b64` (or
/// `data`) and the KV `revision` (zero for creation). Send JSON `null`, not
/// an omitted field, if `attachment_control_get` found no current stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
pub struct ExplicitListenFence {
    pub host_id: String,
    pub expected_stop_revision: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub enum DecisionStatus {
    NotRequired,
    Pending,
    Approved,
    Denied,
    Expired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub enum ExecutionStatus {
    NotExecuted,
    Committed,
    Superseded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(crate = "ureq::serde")]
pub enum GrantStatus {
    Unchanged,
    Granted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(crate = "ureq::serde")]
pub struct SettlementStatus {
    pub approval_id: String,
    pub decision_status: DecisionStatus,
    pub execution_status: ExecutionStatus,
    pub grant_status: GrantStatus,
    pub control_revision: Option<i64>,
    pub expires_at_ms: i64,
}
