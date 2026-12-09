use directories::ProjectDirs;
use std::path::{Path, PathBuf};

use crate::domain::ids::{RequestId, SaveId};

#[derive(Debug, Clone)]
pub struct AppPaths {
    config_dir: PathBuf,
    data_dir: PathBuf,
}

impl Default for AppPaths {
    fn default() -> Self {
        Self::from_project_dirs().unwrap_or_else(Self::fallback)
    }
}

impl AppPaths {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_custom_root(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
        }
    }

    fn from_project_dirs() -> Option<Self> {
        let proj_dirs = ProjectDirs::from("com", "NT Studio", "your_truyen")?;
        Some(Self {
            config_dir: proj_dirs.config_dir().to_path_buf(),
            data_dir: proj_dirs.data_dir().to_path_buf(),
        })
    }

    fn fallback() -> Self {
        let base = PathBuf::from(".your_truyen");
        Self {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn providers_toml_path(&self) -> PathBuf {
        self.config_dir.join("providers.toml")
    }

    pub fn saves_dir(&self) -> PathBuf {
        self.data_dir.join("saves")
    }

    pub fn staging_dir(&self) -> PathBuf {
        self.data_dir.join("staging")
    }

    /// Thư mục log chẩn đoán (`<data_root>/logs`), nơi [`super::panic_log`] ghi vết panic.
    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn save_dir(&self, save_id: &SaveId) -> PathBuf {
        self.saves_dir().join(save_id.as_str())
    }

    pub fn save_world_db_path(&self, save_id: &SaveId) -> PathBuf {
        self.save_dir(save_id).join("world.sqlite")
    }

    pub fn save_user_notes_path(&self, save_id: &SaveId) -> PathBuf {
        self.save_dir(save_id).join("user_notes.sqlite")
    }

    pub fn save_lock_path(&self, save_id: &SaveId) -> PathBuf {
        self.save_dir(save_id).join("writer.lock")
    }

    pub fn save_rewind_base_path(&self, save_id: &SaveId) -> PathBuf {
        self.save_dir(save_id).join("rewind_base.sqlite")
    }

    /// Thư mục chứa snapshot định kỳ của một save (T31).
    pub fn save_snapshots_dir(&self, save_id: &SaveId) -> PathBuf {
        self.save_dir(save_id).join("snapshots")
    }

    /// Thư mục chứa snapshot phòng hờ trước migration (T34).
    pub fn save_pre_migration_dir(&self, save_id: &SaveId) -> PathBuf {
        self.save_dir(save_id).join("pre_migration")
    }

    /// Thư mục tạm để dựng save mới trước khi publish (T32).
    pub fn restore_staging_dir(&self, save_id: &SaveId) -> PathBuf {
        self.staging_dir().join("restore").join(save_id.as_str())
    }

    /// Thư mục export Markdown của một save (T33): `<data_root>/exports/<save-id>/`.
    pub fn exports_dir(&self, save_id: &SaveId) -> PathBuf {
        self.data_dir.join("exports").join(save_id.as_str())
    }

    pub fn context_staging_dir(&self, request_id: &RequestId) -> PathBuf {
        self.staging_dir().join("context").join(request_id.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_app_paths_custom_root() {
        let root = PathBuf::from("target/test_paths");
        let paths = AppPaths::with_custom_root(&root);
        let save_id = SaveId::new("save_demo_1").unwrap();
        let req_id = RequestId::new("req_100").unwrap();

        assert_eq!(
            paths.providers_toml_path(),
            root.join("config").join("providers.toml")
        );
        assert_eq!(
            paths.save_world_db_path(&save_id),
            root.join("data")
                .join("saves")
                .join("save_demo_1")
                .join("world.sqlite")
        );
        assert_eq!(
            paths.save_lock_path(&save_id),
            root.join("data")
                .join("saves")
                .join("save_demo_1")
                .join("writer.lock")
        );
        assert_eq!(
            paths.context_staging_dir(&req_id),
            root.join("data")
                .join("staging")
                .join("context")
                .join("req_100")
        );
    }

    #[test]
    fn snapshot_and_restore_dirs_live_under_save_or_staging() {
        let root = PathBuf::from("target/test_paths_snap");
        let paths = AppPaths::with_custom_root(&root);
        let save_id = SaveId::new("save_demo_2").unwrap();
        let save_dir = root.join("data").join("saves").join("save_demo_2");

        assert_eq!(
            paths.save_snapshots_dir(&save_id),
            save_dir.join("snapshots")
        );
        assert_eq!(
            paths.save_pre_migration_dir(&save_id),
            save_dir.join("pre_migration")
        );
        assert_eq!(
            paths.restore_staging_dir(&save_id),
            root.join("data")
                .join("staging")
                .join("restore")
                .join("save_demo_2")
        );
        assert_eq!(
            paths.exports_dir(&save_id),
            root.join("data").join("exports").join("save_demo_2")
        );
    }
}
