//! Makes sure only one process works on a download.
//!
//! The system releases these locks when a process ends, however it ends.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::{Instant, sleep};

use crate::Id;

#[derive(Debug)]
pub struct Lock {
    file: File,
    path: PathBuf,
}

fn path(folder: &Path, id: Id) -> PathBuf {
    folder.join(format!("{id}.lock"))
}

impl Lock {
    /// Returns `None` if someone else has the lock.
    pub fn try_take(folder: &Path, id: Id) -> io::Result<Option<Self>> {
        let path = path(folder, id);
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file, path })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }

    /// Keeps trying for a while.
    pub async fn take(folder: &Path, id: Id, patience: Duration) -> io::Result<Option<Self>> {
        let give_up = Instant::now() + patience;
        loop {
            if let Some(lock) = Self::try_take(folder, id)? {
                return Ok(Some(lock));
            }
            if Instant::now() >= give_up {
                return Ok(None);
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// Whether someone has the lock, without leaving a file behind.
    pub fn is_taken(folder: &Path, id: Id) -> bool {
        path(folder, id).exists() && matches!(Self::try_take(folder, id), Ok(None))
    }

    /// Releases the lock of a download that will never run again.
    pub fn delete(self) {
        drop(self.file);
        let _ = fs::remove_file(self.path);
    }
}
