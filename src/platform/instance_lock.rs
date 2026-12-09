use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum InstanceLockError {
    #[error("Save instance is already locked by another process: {0}")]
    AlreadyLocked(PathBuf),
    #[error("Failed to access lock file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// RAII lock guard for single-instance save access (`writer.lock`)
#[derive(Debug)]
pub struct SaveWriterLock {
    _file: File,
    lock_path: PathBuf,
}

impl SaveWriterLock {
    pub fn try_acquire(lock_path: impl AsRef<Path>) -> Result<Self, InstanceLockError> {
        let path = lock_path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // share_mode(0) ensures exclusive access (no sharing for read/write/delete)
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .share_mode(0)
                .open(&path)
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::PermissionDenied
                        || e.raw_os_error() == Some(32)
                    // ERROR_SHARING_VIOLATION
                    {
                        InstanceLockError::AlreadyLocked(path.clone())
                    } else {
                        InstanceLockError::Io {
                            path: path.clone(),
                            source: e,
                        }
                    }
                })?;

            Ok(Self {
                _file: file,
                lock_path: path,
            })
        }

        #[cfg(unix)]
        {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|e| InstanceLockError::Io {
                    path: path.clone(),
                    source: e,
                })?;

            rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive)
                .map_err(|e| {
                    if e == rustix::io::Errno::WOULDBLOCK || e == rustix::io::Errno::AGAIN {
                        InstanceLockError::AlreadyLocked(path.clone())
                    } else {
                        InstanceLockError::Io {
                            path: path.clone(),
                            source: e.into(),
                        }
                    }
                })?;

            Ok(Self {
                _file: file,
                lock_path: path,
            })
        }

        #[cfg(not(any(windows, unix)))]
        {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|e| InstanceLockError::Io {
                    path: path.clone(),
                    source: e,
                })?;
            Ok(Self {
                _file: file,
                lock_path: path,
            })
        }
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}
