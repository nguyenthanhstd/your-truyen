use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

use crate::domain::ids::RequestId;
use crate::domain::world::WorldSnapshot;
use crate::policy::limits::MAX_CONTEXT_FILE_BYTES;

#[derive(Debug, Error)]
pub enum ContextFileError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Forbidden file path traversal or invalid path: '{0}'")]
    FileForbidden(String),

    #[error("File not found in context catalog: '{0}'")]
    FileNotFound(String),

    #[error("Content is not valid UTF-8: '{0}'")]
    InvalidUtf8(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileContentResult {
    pub file_id: String,
    pub content: String,
    pub sha256: String,
    pub truncated: bool,
    pub byte_length: usize,
}

pub struct ContextFileStore {
    staging_dir: PathBuf,
}

impl ContextFileStore {
    pub fn new(
        base_staging_dir: impl AsRef<Path>,
        request_id: &RequestId,
    ) -> Result<Self, ContextFileError> {
        let staging_dir = base_staging_dir
            .as_ref()
            .join("context")
            .join(request_id.as_str());
        fs::create_dir_all(&staging_dir)?;
        Ok(Self { staging_dir })
    }

    /// Materializes documents from the world snapshot into the staging directory.
    pub fn materialize_snapshot_documents(
        &self,
        snapshot: &WorldSnapshot,
    ) -> Result<(), ContextFileError> {
        for (rel_path, content) in &snapshot.documents {
            self.validate_relative_path(rel_path)?;
            let target_path = self.staging_dir.join(rel_path);
            if let Some(parent) = target_path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target_path, content)?;
        }
        Ok(())
    }

    /// Reads a requested file from the staging directory up to MAX_CONTEXT_FILE_BYTES (32 KiB).
    pub fn read_file(
        &self,
        file_id: &str,
        cursor: Option<usize>,
    ) -> Result<FileContentResult, ContextFileError> {
        self.validate_relative_path(file_id)?;
        let full_path = self.staging_dir.join(file_id);

        if !full_path.exists() {
            return Err(ContextFileError::FileNotFound(file_id.to_string()));
        }

        let raw_bytes = fs::read(&full_path)?;
        let start = cursor.unwrap_or(0);
        if start >= raw_bytes.len() {
            return Ok(FileContentResult {
                file_id: file_id.to_string(),
                content: String::new(),
                sha256: calculate_sha256_bytes(&[]),
                truncated: false,
                byte_length: 0,
            });
        }

        let slice = &raw_bytes[start..];
        let (read_slice, truncated) = if slice.len() > MAX_CONTEXT_FILE_BYTES {
            let mut cut = MAX_CONTEXT_FILE_BYTES;
            while cut > 0 && (slice[cut] & 0xC0) == 0x80 {
                cut -= 1;
            }
            (&slice[..cut], true)
        } else {
            (slice, false)
        };

        let content = std::str::from_utf8(read_slice)
            .map_err(|_| ContextFileError::InvalidUtf8(file_id.to_string()))?
            .to_string();

        let sha256 = calculate_sha256_bytes(read_slice);

        Ok(FileContentResult {
            file_id: file_id.to_string(),
            content,
            sha256,
            truncated,
            byte_length: read_slice.len(),
        })
    }

    /// Validates relative path: blocks '..', drive letters, absolute prefixes, UNC.
    fn validate_relative_path(&self, rel: &str) -> Result<(), ContextFileError> {
        let trimmed = rel.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('/')
            || trimmed.starts_with('\\')
            || trimmed.contains("..")
            || trimmed.contains(':')
            || trimmed.starts_with("//")
            || trimmed.starts_with("\\\\")
        {
            return Err(ContextFileError::FileForbidden(rel.to_string()));
        }
        Ok(())
    }
}

fn calculate_sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::ids::{EntityId, Revision, SaveId};
    use std::collections::BTreeMap;
    use tempfile::tempdir;

    #[test]
    fn test_context_file_store_materialize_and_read() {
        let dir = tempdir().unwrap();
        let req_id = RequestId::new("req_test_01").unwrap();
        let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

        let mut docs = BTreeMap::new();
        docs.insert(
            "world/player/status.md".to_string(),
            "# Hàn Lập HP: 100".to_string(),
        );

        let snapshot = WorldSnapshot {
            save_id: SaveId::new("save_1").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            game_time_ms: 0,
            world_seed: 0,
            turn_counter: 0,
            player_character_id: EntityId::new("player_1").unwrap(),
            characters: BTreeMap::new(),
            locations: BTreeMap::new(),
            edges: Vec::new(),
            documents: docs,
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        };

        store.materialize_snapshot_documents(&snapshot).unwrap();

        let res = store.read_file("world/player/status.md", None).unwrap();
        assert_eq!(res.content, "# Hàn Lập HP: 100");
        assert!(!res.truncated);
    }

    #[test]
    fn test_path_traversal_blocked() {
        let dir = tempdir().unwrap();
        let req_id = RequestId::new("req_test_02").unwrap();
        let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

        let res = store.read_file("../../windows/system32/cmd.exe", None);
        assert!(matches!(res, Err(ContextFileError::FileForbidden(_))));
    }

    #[test]
    fn test_context_file_store_utf8_char_boundary_slicing() {
        let dir = tempdir().unwrap();
        let req_id = RequestId::new("req_test_03").unwrap();
        let store = ContextFileStore::new(dir.path(), &req_id).unwrap();

        // 32767 'a' followed by a 3-byte char 'ế' (total 32770 bytes)
        // Byte 32768 falls in the middle of 'ế'
        let mut big_content = "a".repeat(32767);
        big_content.push('ế');
        big_content.push_str(" extra text");

        let mut docs = BTreeMap::new();
        docs.insert("world/big.md".to_string(), big_content);

        let snapshot = WorldSnapshot {
            save_id: SaveId::new("save_1").unwrap(),
            revision: Revision::new(1),
            requested_revision: Revision::new(1),
            game_time_ms: 0,
            world_seed: 0,
            turn_counter: 0,
            player_character_id: EntityId::new("player_1").unwrap(),
            characters: BTreeMap::new(),
            locations: BTreeMap::new(),
            edges: Vec::new(),
            documents: docs,
            inventory: BTreeMap::new(),
            wallet: BTreeMap::new(),
            relationships: Vec::new(),
            quests: Vec::new(),
        };

        store.materialize_snapshot_documents(&snapshot).unwrap();

        let res = store.read_file("world/big.md", None).unwrap();
        assert!(res.truncated);
        // Slicing must back off before 'ế' at 32767 bytes
        assert_eq!(res.byte_length, 32767);
        assert_eq!(res.content.len(), 32767);
        // UTF-8 validation must succeed
        assert!(std::str::from_utf8(res.content.as_bytes()).is_ok());
    }
}
