//! What macOS and Linux do the same way.

use std::env;
use std::ffi::CString;
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;

use interprocess::local_socket::{ListenerOptions, Stream};
use raw_window_handle::RawWindowHandle;

use crate::{Error, Updater};

// Starting at login, notifications and Firefox arrive in stage 7.

pub fn autostart() -> Result<bool, Error> {
    Err(Error::Unsupported("starting at login"))
}

pub fn repair_autostart() -> Result<(), Error> {
    Err(Error::Unsupported("starting at login"))
}

pub fn stay_above(_window: RawWindowHandle, _owner: RawWindowHandle) -> Result<(), Error> {
    Err(Error::Unsupported("keeping a window on top of another"))
}

pub fn set_autostart(_on: bool) -> Result<(), Error> {
    Err(Error::Unsupported("starting at login"))
}

pub fn set_up_notifications(_icon: &Path) -> Result<(), Error> {
    Err(Error::Unsupported("showing notifications"))
}

pub fn remove_notifications() -> Result<(), Error> {
    Err(Error::Unsupported("showing notifications"))
}

/// Packages bring their own updates.
pub fn updater(_program: &Path) -> Option<Updater> {
    None
}

pub fn language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.is_empty())
        .and_then(|value| language_code(&value))
}

/// Reads the language in `fr_FR.UTF-8`.
fn language_code(locale: &str) -> Option<String> {
    let code = locale.split(['_', '.', '@', '-']).next()?;
    (code.len() >= 2 && code.bytes().all(|byte| byte.is_ascii_lowercase())).then(|| code.to_owned())
}

pub fn notify(_title: &str, _text: &str) -> Result<(), Error> {
    Err(Error::Unsupported("showing notifications"))
}

pub fn register_bridge(_name: &str, _manifest: &str, _data_dir: &Path) -> Result<(), Error> {
    Err(Error::Unsupported("catching downloads from Firefox"))
}

pub fn unregister_bridge(_name: &str) -> Result<(), Error> {
    Err(Error::Unsupported("catching downloads from Firefox"))
}

/// Firefox only ends the bridge itself here.
#[derive(Debug)]
pub struct Job(std::cell::RefCell<Vec<libc::pid_t>>);

impl Job {
    #[allow(clippy::unnecessary_wraps)]
    pub fn new() -> io::Result<Self> {
        Ok(Self(std::cell::RefCell::default()))
    }

    pub fn add(&self, program: &std::process::Child) -> io::Result<()> {
        let id = libc::pid_t::try_from(program.id()).map_err(io::Error::other)?;
        self.0.borrow_mut().push(id);
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        for id in self.0.take() {
            // SAFETY: this only sends a signal. The number isn't used again
            // before the test collects its child.
            unsafe { libc::kill(id, libc::SIGKILL) };
        }
    }
}

/// In a session of its own, signals for this program's group don't reach it.
pub fn start_detached(program: &Path, options: &[&str]) -> io::Result<()> {
    let mut command = Command::new(program);
    command
        .args(options)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: `setsid` may be called between fork and exec, and nothing else is.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut child = command.spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}

/// Never happens, because there is no [`updater`].
pub fn start_installer(program: &Path, options: &[&str]) -> io::Result<()> {
    start_detached(program, options)
}

/// Runs a small system program, and collects it when it ends.
pub fn launch(program: &str, options: &[&str], path: &Path) -> io::Result<()> {
    let mut child = Command::new(program).args(options).arg(path).spawn()?;
    thread::spawn(move || child.wait());
    Ok(())
}

/// Where the socket goes. Its path can't be longer than about 100 characters,
/// so it isn't kept with the app's data. Only the user can open the folder.
pub fn channel_path(name: &str) -> io::Result<PathBuf> {
    let base = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute() && folder.is_dir())
        .unwrap_or_else(env::temp_dir);
    // SAFETY: this only reads the user's number and can't fail.
    let user = unsafe { libc::geteuid() };
    private_folder(&base.join(format!("oxihaul-{user}")), user)
        .map(|folder| folder.join(format!("{name}.sock")))
}

/// Creates a folder for one user. The place may be open to everyone, so a
/// folder that someone else prepared there is refused.
fn private_folder(folder: &Path, user: libc::uid_t) -> io::Result<PathBuf> {
    match DirBuilder::new().mode(0o700).create(folder) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let info = fs::symlink_metadata(folder)?;
    if !info.is_dir() || info.uid() != user || info.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(folder.to_path_buf())
}

/// The folder already keeps other users out. A socket left by a crash is
/// replaced.
pub fn private(options: ListenerOptions<'_>) -> io::Result<ListenerOptions<'_>> {
    Ok(options.try_overwrite(true))
}

/// Only the user can put a socket in the folder, so there's nothing to check.
pub fn check_owner(_stream: &Stream) -> io::Result<()> {
    Ok(())
}

pub fn write_all_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    file.write_all_at(data, offset)
}

pub fn disk_id(file: &File) -> io::Result<u64> {
    Ok(file.metadata()?.dev())
}

pub fn c_path(path: &Path) -> io::Result<CString> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

/// For file systems that can't refuse to replace a file while renaming.
/// A hard link fails if the name is taken, so it is just as safe.
pub fn move_by_link(from: &Path, to: &Path) -> io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => fs::remove_file(from),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Err(error),
        // No hard links either, as on FAT. Checking first is the best that's left.
        Err(_) if fs::symlink_metadata(to).is_ok() => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => fs::rename(from, to),
    }
}

/// Makes a rename survive a power cut.
pub fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => File::open(parent)?.sync_all(),
        _ => File::open(".")?.sync_all(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn reads_the_language_of_a_locale() {
        assert_eq!(language_code("fr_FR.UTF-8").as_deref(), Some("fr"));
        assert_eq!(language_code("en").as_deref(), Some("en"));
        for none in ["C", "C.UTF-8", "POSIX", ""] {
            assert_eq!(language_code(none), None, "{none}");
        }
    }

    #[test]
    fn refuses_a_folder_others_can_open() {
        let dir = tempfile::tempdir().unwrap();
        let user = fs::metadata(dir.path()).unwrap().uid();
        let folder = dir.path().join("a");
        assert!(private_folder(&folder, user).is_ok());
        assert!(private_folder(&folder, user).is_ok(), "it can be reused");
        assert!(private_folder(&folder, user + 1).is_err());

        let link = dir.path().join("link");
        symlink(&folder, &link).unwrap();
        assert!(private_folder(&link, user).is_err());

        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(private_folder(&folder, user).is_err());
    }
}
