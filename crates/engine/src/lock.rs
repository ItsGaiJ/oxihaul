//! Makes sure only one process works on a download.
//!
//! The system releases these locks when a process ends, however it ends.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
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
        let mut tries = 0;
        let file = loop {
            let opened = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path);
            match opened {
                // Windows says this of a file that is just being deleted, as
                // when a download ends. A moment later it's gone.
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied && tries < 50 => {
                    tries += 1;
                    thread::sleep(Duration::from_millis(5));
                }
                other => break other?,
            }
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_can_be_taken_while_it_is_deleted() {
        let folder = tempfile::tempdir().unwrap();
        thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..500 {
                        if let Some(lock) = Lock::try_take(folder.path(), 1).unwrap() {
                            lock.delete();
                        }
                    }
                });
            }
        });
    }
}
