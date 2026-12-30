use crate::core::presentation;
use serde_json::{json, Map, Value};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct SetupAction {
    pub target: String,
    pub path: String,
    pub status: String,
    pub backup_path: Option<String>,
    pub detail: String,
}

impl SetupAction {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("target".to_string(), json!(self.target));
        m.insert("path".to_string(), json!(self.path));
        m.insert("status".to_string(), json!(self.status));
        if let Some(ref b) = self.backup_path {
            m.insert("backupPath".to_string(), json!(b));
        }
        m.insert("detail".to_string(), json!(self.detail));
        Value::Object(m)
    }
}

pub(super) fn cleanup_warning(target: &str, path: &Path, error: &str) -> SetupAction {
    SetupAction {
        target: target.into(),
        path: path.display().to_string(),
        status: "warning".into(),
        backup_path: None,
        detail: presentation::presentation_error(error),
    }
}
