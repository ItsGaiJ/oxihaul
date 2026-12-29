//! Puts finished files in the folders that were chosen after they began.

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::job::blocking;
use crate::names;
use crate::store::Store;
use crate::{Download, Error, Id, State};

/// How often to look for another name when other programs keep taking it.
const TRIES: usize = 100;

/// Moves a finished file to the folder chosen for it, if there is one. If that
/// fails, the file stays where it is, with a warning. Only call this while
/// holding the download's lock.
pub async fn settle(store: &Store, id: Id) -> Result<Download, Error> {
    let download = store.get(id).await?;
    let (State::Done, Some(folder), Some(from), Some(name)) = (
        download.state,
        download.move_to.clone(),
        download.path(),
        download.file_name.clone(),
    ) else {
        return Ok(download);
    };
    if folder == download.folder {
        store.moved(id, folder, name).await?;
        return store.get(id).await;
    }
    let (source, target, size) = (from.clone(), folder.clone(), download.size);
    match blocking(move || put(&source, &target, &name, size)).await {
        Ok(Put { name, copied }) => {
            store.moved(id, folder, name).await?;
            // Only now, so there's always a file where the database says.
            if copied && let Err(error) = fs::remove_file(from) {
                tracing::warn!(id, %error, "the first copy of a moved file is still there");
            }
        }
        Err(error) => {
            let warning = format!(
                "The file is still in {}, because it couldn't be moved: {error}",
                download.folder.display()
            );
            store.not_moved(id, folder, warning).await?;
        }
    }
    store.get(id).await
}

struct Put {
    name: String,
    /// Whether the first file is still there too.
    copied: bool,
}

fn put(from: &Path, folder: &Path, name: &str, size: Option<u64>) -> io::Result<Put> {
    if !from.try_exists()? {
        // A crash may have come after the move but before it was recorded.
        let file = folder.join(name).metadata()?;
        if file.is_file() && Some(file.len()) == size {
            return Ok(Put {
                name: name.into(),
                copied: false,
            });
        }
        return Err(io::ErrorKind::NotFound.into());
    }
    fs::create_dir_all(folder)?;
    let mut copy: Option<PathBuf> = None;
    let mut result = Err(io::ErrorKind::AlreadyExists.into());
    for _ in 0..TRIES {
        let mut taken = names::taken_in(folder)?;
        if let Some(copy) = copy.as_ref().and_then(|copy| copy.file_name()) {
            taken.remove(&names::fold(&copy.to_string_lossy()));
        }
        let free = names::unique(name, &taken);
        let source = copy.as_deref().unwrap_or(from);
        match oxihaul_platform::move_new(source, &folder.join(&free)) {
            Ok(()) => {
                return Ok(Put {
                    name: free,
                    copied: copy.is_some(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices && copy.is_none() => {
                let part = folder.join(format!("{free}.part"));
                copy_new(from, &part)?;
                copy = Some(part);
            }
            // Another program took the name just now.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                result = Err(error);
                break;
            }
        }
    }
    if let Some(copy) = copy {
        let _ = fs::remove_file(copy);
    }
    result
}

/// Copies a file to another disk. Leaves nothing behind if that fails.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut source = File::open(from)?;
    let mut target = File::options().write(true).create_new(true).open(to)?;
    let copied = io::copy(&mut source, &mut target).and_then(|_| target.sync_all());
    drop(target);
    if let Err(error) = copied {
        let _ = fs::remove_file(to);
        return Err(error);
    }
    if let Err(error) = oxihaul_platform::mark_downloaded(to) {
        tracing::warn!(%error, "the file can't be marked as downloaded");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_file_that_was_already_moved() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("a.bin");
        let folder = dir.path().join("new");
        fs::create_dir(&folder).unwrap();
        assert!(put(&from, &folder, "a.bin", Some(3)).is_err());
        fs::write(folder.join("a.bin"), "abc").unwrap();
        assert!(put(&from, &folder, "a.bin", Some(4)).is_err());
        let found = put(&from, &folder, "a.bin", Some(3)).unwrap();
        assert_eq!((found.name.as_str(), found.copied), ("a.bin", false));
    }

    #[test]
    fn a_copy_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&from, "new").unwrap();
        copy_new(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"new");
        fs::write(&to, "old").unwrap();
        assert!(copy_new(&from, &to).is_err());
        assert_eq!(fs::read(&to).unwrap(), b"old");
    }
}
