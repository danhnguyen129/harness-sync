use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::cli::AgentLayout;
use crate::error::SyncError;
use crate::fs_utils::{atomic_write, hash_bytes};
use crate::model::Harness;
use crate::paths::normalize_path_key;

/// Persistent sync ownership manifest stored per `(target_harness, target_root)`.
///
/// Stored outside the target workspace (in `~/.local/state/harness-sync/`) so we never pollute
/// git repositories with tracking files, while still guaranteeing:
/// - Idempotent re-syncs
/// - Zero accidental overwrites of pre-existing harness-native items
/// - Safe `--prune` that ONLY removes items previously created by `harness-sync`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncManifest {
    pub version: u32,
    #[serde(default = "default_target_harness")]
    pub target_harness: Harness,
    pub target_root: PathBuf,
    #[serde(default)]
    pub skills: BTreeMap<String, ManagedSkill>,
    #[serde(default)]
    pub agents: BTreeMap<String, ManagedAgent>,
    #[serde(default)]
    pub mcp_servers: BTreeMap<String, ManagedMcp>,
    #[serde(default)]
    pub plugins: BTreeMap<String, ManagedPlugin>,
    #[serde(default)]
    pub instructions: BTreeMap<String, ManagedInstruction>,
}

fn default_target_harness() -> Harness {
    Harness::Agy
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedSkill {
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedAgent {
    pub hash: String,
    pub layout: AgentLayout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedMcp {
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedInstruction {
    pub hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedPlugin {
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entries: Vec<String>,
}

impl SyncManifest {
    pub fn new(target_harness: Harness, target_root: PathBuf) -> Self {
        Self {
            version: 1,
            target_harness,
            target_root,
            skills: BTreeMap::new(),
            agents: BTreeMap::new(),
            mcp_servers: BTreeMap::new(),
            plugins: BTreeMap::new(),
            instructions: BTreeMap::new(),
        }
    }

    /// Compute the deterministic manifest file path for a given `(state_dir, harness, target_root)`.
    pub fn manifest_path(state_dir: &Path, harness: Harness, target_root: &Path) -> PathBuf {
        let key_path = fs::canonicalize(target_root).unwrap_or_else(|_| target_root.to_path_buf());
        let key = normalize_path_key(&key_path);
        let digest = hash_bytes(key.as_bytes());
        state_dir.join(format!("{}_{digest}.json", harness.id()))
    }

    fn legacy_agy_path(state_dir: &Path, target_root: &Path) -> PathBuf {
        let key_path = fs::canonicalize(target_root).unwrap_or_else(|_| target_root.to_path_buf());
        let key = normalize_path_key(&key_path);
        let digest = hash_bytes(key.as_bytes());
        state_dir.join(format!("{digest}.json"))
    }

    /// Load existing manifest for `(harness, target_root)`, or return an empty manifest if none exists yet.
    pub fn load(state_dir: &Path, harness: Harness, target_root: &Path) -> Result<Self, SyncError> {
        let primary = Self::manifest_path(state_dir, harness, target_root);
        let raw_key = normalize_path_key(target_root);
        let raw_fallback = state_dir.join(format!(
            "{}_{}.json",
            harness.id(),
            hash_bytes(raw_key.as_bytes())
        ));
        let legacy = if harness == Harness::Agy {
            Some(Self::legacy_agy_path(state_dir, target_root))
        } else {
            None
        };

        let path_to_read = if primary.exists() {
            Some(primary)
        } else if raw_fallback.exists() {
            Some(raw_fallback)
        } else {
            legacy.filter(|p| p.exists())
        };

        let Some(path) = path_to_read else {
            return Ok(Self::new(harness, target_root.to_path_buf()));
        };

        let contents = fs::read_to_string(&path).map_err(|e| SyncError::io(&path, e))?;
        let mut manifest: SyncManifest =
            serde_json::from_str(&contents).map_err(|e| SyncError::json_parse(&path, e))?;
        manifest.target_harness = harness;
        Ok(manifest)
    }

    /// Persist manifest atomically to disk.
    pub fn save(&self, state_dir: &Path) -> Result<(), SyncError> {
        let path = Self::manifest_path(state_dir, self.target_harness, &self.target_root);
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        atomic_write(&path, &bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn manifest_load_save_roundtrip_per_harness() {
        let tmp = TempDir::new().unwrap();
        let state_dir = tmp.path().join("state");
        let target = tmp.path().join("target");
        fs::create_dir_all(&target).unwrap();

        let mut m = SyncManifest::load(&state_dir, Harness::Codex, &target).unwrap();
        assert!(m.skills.is_empty());

        m.skills.insert(
            "my-skill".to_string(),
            ManagedSkill {
                hash: "abc123".to_string(),
            },
        );
        m.agents.insert(
            "reviewer".to_string(),
            ManagedAgent {
                hash: "def456".to_string(),
                layout: AgentLayout::Flat,
            },
        );
        m.mcp_servers.insert(
            "github".to_string(),
            ManagedMcp {
                hash: "789".to_string(),
            },
        );
        m.save(&state_dir).unwrap();

        let loaded = SyncManifest::load(&state_dir, Harness::Codex, &target).unwrap();
        assert_eq!(loaded, m);

        // Separate harness at same root starts isolated
        let other = SyncManifest::load(&state_dir, Harness::Pi, &target).unwrap();
        assert!(other.skills.is_empty());
    }
}
