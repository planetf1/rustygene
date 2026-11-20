//! Config file for connector credentials/settings.
//!
//! Default location: `~/.rustygene/config.json` (override with
//! `RUSTYGENE_CONFIG`). The file is created with 0600 permissions — it holds
//! API keys. Environment variables (`RUSTYGENE_CONNECTOR_FAMILYSEARCH_KEY`,
//! `RUSTYGENE_CONNECTOR_FREEUK_INDEX`, `RUSTYGENE_CONNECTORS_DISABLED`) take
//! precedence over the file, so CI/launchd can override a local config.
//!
//! ```json
//! {
//!   "connectors": {
//!     "familysearch_key": "…",
//!     "freeuk_index": "/home/me/.rustygene/freeuk-index.db",
//!     "disabled": ["usgs"]
//!   }
//! }
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::ConnectorError;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorConfig {
    #[serde(default)]
    pub familysearch_key: Option<String>,
    /// WikiTree read-only API appId (free registration, no secret needed).
    #[serde(default)]
    pub wikitree_app_id: Option<String>,
    #[serde(default)]
    pub freeuk_index: Option<String>,
    #[serde(default)]
    pub disabled: Vec<String>,
}

/// Top-level config file shape.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigFile {
    #[serde(default)]
    pub connectors: ConnectorConfig,
}

impl ConfigFile {
    /// `RUSTYGENE_CONFIG` if set, else `~/.rustygene/config.json`.
    pub fn default_path() -> PathBuf {
        if let Ok(p) = std::env::var("RUSTYGENE_CONFIG") {
            if !p.trim().is_empty() {
                return PathBuf::from(p);
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home).join(".rustygene").join("config.json")
    }

    /// Load from `path`; a missing file yields the default (empty) config.
    pub fn load(path: &Path) -> Result<Self, ConnectorError> {
        match std::fs::read_to_string(path) {
            Ok(body) => serde_json::from_str(&body)
                .map_err(|e| ConnectorError::Config(format!("parse {}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConnectorError::Config(format!(
                "read {}: {e}",
                path.display()
            ))),
        }
    }

    /// Load from the default path (see [`ConfigFile::default_path`]).
    pub fn load_default() -> Result<(Self, PathBuf), ConnectorError> {
        let path = Self::default_path();
        Ok((Self::load(&path)?, path))
    }

    /// Save atomically with owner-only permissions (the file holds API keys).
    pub fn save(&self, path: &Path) -> Result<(), ConnectorError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| ConnectorError::Config(format!("create {}: {e}", parent.display())))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| ConnectorError::Config(format!("serialize config: {e}")))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, body)
            .map_err(|e| ConnectorError::Config(format!("write {}: {e}", tmp.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
                .map_err(|e| ConnectorError::Config(format!("chmod {}: {e}", tmp.display())))?;
        }
        std::fs::rename(&tmp, path).map_err(|e| {
            ConnectorError::Config(format!(
                "rename {} → {}: {e}",
                tmp.display(),
                path.display()
            ))
        })?;
        Ok(())
    }
}
