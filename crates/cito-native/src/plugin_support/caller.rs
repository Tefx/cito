//! Shared workspace comparison and caller evidence extraction.

use super::{env_value, raw_str_at};
use serde_json::Value;
use std::{borrow::Cow, path::Path};

/// Compare canonical paths. An unresolved path is not evidence of a match,
/// even when both spellings are identical.
pub fn same_workspace(left: &Path, right: &Path) -> bool {
    left.canonicalize()
        .is_ok_and(|left| right.canonicalize().is_ok_and(|right| left == right))
}

/// Collect nonblank string claims from `meta`, `_meta`, and the effective
/// environment, in that order. The caller supplies allowlists and remains
/// responsible for validating IDs, resolving aliases, and detecting conflicts.
/// Claims are returned without trimming, deduplicating, or masking disagreement.
pub fn collect_caller_metadata<'a>(
    req: &'a Value,
    metadata_keys: &'a [&'a str],
    env_keys: &'a [&'a str],
) -> impl Iterator<Item = Cow<'a, str>> + 'a {
    [&req["meta"], &req["_meta"]]
        .into_iter()
        .flat_map(move |meta| {
            metadata_keys
                .iter()
                .filter_map(move |key| raw_str_at(meta, key))
        })
        .map(Cow::Borrowed)
        .chain(env_keys.iter().filter_map(move |key| {
            env_value(req, key)
                .filter(|value| !value.trim().is_empty())
                .map(Cow::Owned)
        }))
}

/// Admit only flat, allowlisted nonblank strings; retain opaque value bytes.
pub(crate) fn caller_env_from<'a>(
    keys: impl Iterator<Item = &'a str>,
    get: impl Fn(&str) -> Option<String>,
) -> Value {
    Value::Object(
        keys.filter_map(|key| {
            let value = get(key)?;
            (!value.trim().is_empty()).then(|| (key.into(), Value::String(value)))
        })
        .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, os::unix::fs::symlink, path::PathBuf};

    #[test]
    fn same_workspace_requires_resolvable_canonical_equivalence() {
        struct Scratch(PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(super::super::random_uuid_v4());
        fs::create_dir(&root).unwrap();
        let scratch = Scratch(root);
        let workspace = scratch.0.join("workspace");
        let other = scratch.0.join("other");
        let missing = scratch.0.join("missing");
        let link = scratch.0.join("link");
        let dangling = scratch.0.join("dangling");
        fs::create_dir(&workspace).unwrap();
        fs::create_dir(&other).unwrap();
        symlink(&workspace, &link).unwrap();
        symlink(&missing, &dangling).unwrap();

        assert!(same_workspace(&workspace, &other.join("../workspace/.")));
        assert!(same_workspace(&workspace, &link));
        assert!(same_workspace(&link, &workspace));
        assert!(!same_workspace(&workspace, &other));
        assert!(!same_workspace(&workspace, &missing));
        assert!(!same_workspace(&missing, &workspace));
        assert!(!same_workspace(&missing, &missing));
        assert!(!same_workspace(&dangling, &dangling));
    }

    #[test]
    fn caller_metadata_preserves_distinct_sources_and_exact_values() {
        let req = json!({
            "meta":{"thread":" first ","id":" ","numeric":42,"token":"ignore"},
            "_meta":{"thread":"second","id":"second","numeric":{"id":"ignore"}},
            "env":{"HOME":" /sample ","PATH":"  ","OTHER_TOKEN":"ignore"}
        });
        let values: Vec<_> =
            collect_caller_metadata(&req, &["thread", "id", "numeric"], &["HOME", "PATH"])
                .collect();
        assert_eq!(values, [" first ", "second", "second", " /sample "]);

        let req = json!({});
        let home = std::env::var("HOME").ok().filter(|s| !s.trim().is_empty());
        assert_eq!(
            collect_caller_metadata(&req, &[], &["HOME"])
                .next()
                .as_deref(),
            home.as_deref()
        );
    }

    #[test]
    fn caller_env_keeps_only_flat_nonblank_allowlisted_strings() {
        let env = json!({"A":" value ","B":" ","C":{"id":"nested"},"D":42,"OTHER_TOKEN":"ignore"});
        assert_eq!(
            caller_env_from(["A", "B", "C", "D", "E"].into_iter(), |key| env[key]
                .as_str()
                .map(str::to_owned)),
            json!({"A":" value "})
        );
    }
}
