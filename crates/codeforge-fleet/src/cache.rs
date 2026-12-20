use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use codeforge_protocol::RepoRunSummary;
use serde::{Deserialize, Serialize};
use sha2::Digest;

use crate::FleetError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheKey {
    pub repository: String,
    pub commit: Option<String>,
    pub config_hash: String,
    pub tool_version: String,
    pub rule_version: String,
}

impl CacheKey {
    pub fn new(
        repository: impl Into<String>,
        commit: Option<String>,
        config_hash: impl Into<String>,
        tool_version: impl Into<String>,
        rule_version: impl Into<String>,
    ) -> Self {
        Self {
            repository: repository.into(),
            commit,
            config_hash: config_hash.into(),
            tool_version: tool_version.into(),
            rule_version: rule_version.into(),
        }
    }

    pub fn stable_id(&self) -> String {
        let serialized = serde_json::to_vec(self).unwrap_or_default();
        sha256(serialized)
    }
}

pub(crate) fn sha256(bytes: impl AsRef<[u8]>) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FleetCache {
    #[serde(skip)]
    path: PathBuf,
    #[serde(default)]
    entries: BTreeMap<String, RepoRunSummary>,
    #[serde(default)]
    hashes: BTreeMap<String, String>,
}

impl FleetCache {
    pub fn load(root: &Path) -> Result<Self, FleetError> {
        let path = root.join("cache.json");
        if crate::evidence::has_symlink_ancestor(&path) {
            return Err(std::io::Error::other("unsafe cache path").into());
        }
        if !path.exists() {
            return Ok(Self {
                path,
                ..Default::default()
            });
        }
        let mut cache: Self = serde_json::from_slice(&std::fs::read(&path)?)?;
        cache.path = path;
        Ok(cache)
    }

    pub fn get(&self, key: &CacheKey) -> Option<RepoRunSummary> {
        self.checked(key).map(|(entry, _)| entry)
    }

    pub(crate) fn checked(&self, key: &CacheKey) -> Option<(RepoRunSummary, String)> {
        let id = key.stable_id();
        let entry = self.entries.get(&id)?;
        let hash = self.hashes.get(&id)?;
        let actual = self.content_hash(entry)?;
        (actual == *hash).then(|| (entry.clone(), actual))
    }

    fn content_hash(&self, summary: &RepoRunSummary) -> Option<String> {
        // A cached audit must still have an intact report under this cache
        // root. Never follow a path supplied by an untrusted cache elsewhere.
        let mut bytes = serde_json::to_vec(summary).ok()?;
        if let Some(bundle) = &summary.evidence {
            let root = self.path.parent()?;
            let dir = &bundle.report_dir;
            let name = dir.strip_prefix(root).ok()?;
            let relative = codeforge_protocol::path::RelativePath::parse(name).ok()?;
            let report = dir.join("report.json");
            if relative.components().len() != 2
                || dir.file_name()? != std::ffi::OsStr::new(&bundle.id)
                || crate::evidence::has_symlink_ancestor(&report)
                || !report.is_file()
            {
                return None;
            }
            bytes.extend(sha256(std::fs::read(report).ok()?).as_bytes());
        }
        Some(sha256(bytes))
    }

    pub fn insert(&mut self, key: CacheKey, summary: RepoRunSummary) {
        let id = key.stable_id();
        if let Some(hash) = self.content_hash(&summary) {
            self.hashes.insert(id.clone(), hash);
            self.entries.insert(id, summary);
        }
    }

    pub fn save(&self) -> Result<(), FleetError> {
        crate::evidence::atomic_write(&self.path, &serde_json::to_vec_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_is_stable_and_sensitive_to_inputs() {
        let left = CacheKey::new("repo", Some("abc".to_owned()), "cfg", "tool", "rule");
        let right = left.clone();
        let changed = CacheKey::new("repo", Some("def".to_owned()), "cfg", "tool", "rule");
        assert_eq!(left.stable_id(), right.stable_id());
        assert_ne!(left.stable_id(), changed.stable_id());
    }
}
