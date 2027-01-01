//! Everything that differs between Windows, macOS and Linux.
//!
//! Other crates call these functions and never ask which system they run on.

use std::env;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

use directories::{ProjectDirs, UserDirs};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};

mod channel;
#[cfg(windows)]
mod desktop;
mod helpers;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as system;
#[cfg(target_os = "macos")]
use macos as system;
#[cfg(windows)]
use windows as system;

pub use channel::{Listener, Stream, connect, listen};
pub use helpers::{HelperFile, HelperFiles, helper_files};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The feature doesn't exist on this system, or not yet.
    #[error("{0} isn't supported on this system")]
    Unsupported(&'static str),
    #[error("another program already uses this key")]
    HotkeyTaken,
    #[error("the user's home folder can't be found")]
    NoHomeFolder,
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// A file with this name next to the programs makes them a portable copy, which
/// keeps its data in its own folder.
pub const PORTABLE: &str = "portable.txt";

/// Folder for the database and other app data. It may not exist yet.
pub fn data_dir() -> Result<PathBuf, Error> {
    if let Some(folder) = env::current_exe().ok().as_deref().and_then(portable_data) {
        return Ok(folder);
    }
    ProjectDirs::from("", "", "Oxihaul")
        .map(|dirs| dirs.data_dir().to_path_buf())
        .ok_or(Error::NoHomeFolder)
}

fn portable_data(program: &Path) -> Option<PathBuf> {
    let folder = program.parent()?;
    folder.join(PORTABLE).is_file().then(|| folder.join("data"))
}

/// The language of the system's own menus, as a code such as `fr`.
pub fn language() -> Option<String> {
    system::language()
}

/// The user's normal download folder.
pub fn downloads_dir() -> Result<PathBuf, Error> {
    let dirs = UserDirs::new().ok_or(Error::NoHomeFolder)?;
    Ok(match dirs.download_dir() {
        Some(folder) => folder.to_path_buf(),
        None => dirs.home_dir().join("Downloads"),
    })
}

/// Whether Oxihaul starts when the user logs in.
pub fn autostart() -> Result<bool, Error> {
    system::autostart()
}

/// Makes this program start with `--tray` when the user logs in, or stops that.
pub fn set_autostart(on: bool) -> Result<(), Error> {
    system::set_autostart(on)
}

/// If Oxihaul starts at login but isn't at that place any more, puts this copy
/// there instead.
pub fn repair_autostart() -> Result<(), Error> {
    system::repair_autostart()
}

/// Gives notifications Oxihaul's name and icon. Call it once, before [`notify`].
pub fn set_up_notifications(icon: &Path) -> Result<(), Error> {
    system::set_up_notifications(icon)
}

/// Takes back [`set_up_notifications`].
pub fn remove_notifications() -> Result<(), Error> {
    system::remove_notifications()
}

/// How this copy of Oxihaul can be replaced by a newer one. `None` if it can't
/// replace itself: on this system, or because it was never installed.
pub fn updater() -> Option<Updater> {
    system::updater(&env::current_exe().ok()?)
}

/// Replaces this copy of Oxihaul.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Updater {
    /// How the name of the file for this system ends, after the version.
    pub file: &'static str,
    options: Vec<String>,
}

impl Updater {
    /// Starts a downloaded installer, which ends this app, replaces it and starts
    /// it again. Check the file first.
    pub fn run(&self, installer: &Path) -> io::Result<()> {
        let options: Vec<&str> = self.options.iter().map(String::as_str).collect();
        system::start_installer(installer, &options)
    }
}

/// Tells Firefox about the program that passes its messages to Oxihaul, or
/// repairs that if it has changed. `manifest` is the JSON text Firefox reads.
/// On Windows it is kept in `data_dir`.
pub fn register_bridge(name: &str, manifest: &str, data_dir: &Path) -> Result<(), Error> {
    system::register_bridge(name, manifest, data_dir)
}

/// Takes back [`register_bridge`].
pub fn unregister_bridge(name: &str) -> Result<(), Error> {
    system::unregister_bridge(name)
}

/// The path of another program of Oxihaul, which is always next to this one.
pub fn sibling(name: &str) -> io::Result<PathBuf> {
    let this = env::current_exe()?;
    Ok(this.with_file_name(format!("{name}{}", env::consts::EXE_SUFFIX)))
}

/// Starts a program that goes on when this one ends, even if a browser ends it
/// together with everything it started. Fails if that can't be promised.
pub fn start_detached(program: &Path, options: &[&str]) -> io::Result<()> {
    system::start_detached(program, options)
}

/// A program and everything it has started. They end when this is dropped, or
/// together with this program if it crashes, where the system can do that.
#[derive(Debug)]
pub struct Group(system::Group);

impl Group {
    /// Call it once the program has ended by itself, and before its number can
    /// belong to another one.
    pub fn ended(self) {
        self.0.ended();
    }
}

/// Starts a helper program without a window of its own.
pub fn start_group(command: &mut Command) -> io::Result<(Child, Group)> {
    let (child, group) = system::start_group(command)?;
    Ok((child, Group(group)))
}

/// Finds a program that the user has installed. Always `None` on Windows, where
/// there's no usual place for programs like that.
pub fn installed(name: &str) -> Option<PathBuf> {
    system::installed(name)
}

/// Lets a program that Oxihaul downloaded for itself run. Windows needs nothing
/// for that. Never use it for the user's downloads.
pub fn make_executable(path: &Path) -> io::Result<()> {
    system::make_executable(path)
}

/// Only for tests: programs started by a pretend browser. When this is dropped, they end the way
/// Firefox ends the bridge: together with everything they started, except what
/// was started with [`start_detached`].
#[derive(Debug)]
pub struct PretendBrowser(system::Job);

impl PretendBrowser {
    pub fn new() -> io::Result<Self> {
        system::Job::new().map(Self)
    }

    pub fn adopt(&self, program: &Child) -> io::Result<()> {
        self.0.add(program)
    }
}

/// Whether what is behind the clear parts of a window shows. Elsewhere, they may be
/// black.
pub fn clear_windows() -> bool {
    system::CLEAR_WINDOWS
}

/// Only for tests: how many windows of a program can be seen.
pub fn visible_windows(program: &Child) -> Result<usize, Error> {
    system::visible_windows(program)
}

/// Only for tests: presses [`HOTKEY`], as the user would.
pub fn press_hotkey() -> Result<(), Error> {
    system::press_hotkey()
}

/// Only for tests: puts texts on the user's clipboard, and what was there back when
/// this is dropped.
pub struct BorrowedClipboard(system::BorrowedClipboard);

impl BorrowedClipboard {
    /// Gives `None` if it holds something that can't be put back.
    pub fn new() -> Result<Option<Self>, Error> {
        Ok(system::BorrowedClipboard::new()?.map(Self))
    }

    pub fn copy(&mut self, text: &str) -> Result<(), Error> {
        self.0.copy(text)
    }
}

/// Goes on until this is dropped.
#[derive(Debug)]
pub struct Watch(#[allow(dead_code, reason = "only its end matters")] system::Watch);

/// The keys for [`watch_hotkey`], as people write them.
pub const HOTKEY: &str = "Ctrl+Shift+F9";

/// Calls `copied` with each text that any program copies, on another thread. Leaves
/// out what a program marks as secret, such as passwords.
pub fn watch_clipboard(copied: impl Fn(String) + Send + 'static) -> Result<Watch, Error> {
    system::watch_clipboard(copied).map(Watch)
}

/// Calls `pressed` when the user presses [`HOTKEY`] in any program, on another
/// thread.
pub fn watch_hotkey(pressed: impl Fn() + Send + 'static) -> Result<Watch, Error> {
    system::watch_hotkey(pressed).map(Watch)
}

/// Whether the two above work here.
pub fn can_watch() -> bool {
    system::CAN_WATCH
}

/// Shows a notification. The text may come from outside: it is never read as
/// markup.
pub fn notify(title: &str, text: &str) -> Result<(), Error> {
    system::notify(title, text)
}

/// Keeps a window on top of another one of this app, without a taskbar button of
/// its own. Call it on the main thread, while `window` is still hidden and
/// before `owner` closes.
pub fn stay_above(
    window: &impl HasWindowHandle,
    owner: &impl HasWindowHandle,
) -> Result<(), Error> {
    let gone = |_| io::Error::from(io::ErrorKind::NotFound);
    let window = window.window_handle().map_err(gone)?;
    let owner = owner.window_handle().map_err(gone)?;
    system::stay_above(window.as_raw(), owner.as_raw())
}

/// Shows the system's window for choosing a folder, on top of `parent`. Call it
/// on the main thread. Gives `None` if the user cancels.
pub fn pick_folder<W: HasWindowHandle + HasDisplayHandle>(
    parent: &W,
    start: &Path,
) -> impl Future<Output = Option<PathBuf>> + use<W> {
    let mut window = rfd::AsyncFileDialog::new()
        .set_title("Choose a folder")
        .set_parent(parent);
    // The chosen folder may be gone, or on a drive that isn't connected.
    if let Some(start) = start.ancestors().find(|folder| folder.is_dir()) {
        window = window.set_directory(start);
    }
    let choice = window.pick_folder();
    async move { choice.await.map(|folder| folder.path().to_path_buf()) }
}

/// Opens a file the way a double-click would. Only for a file the user chose
/// to open.
pub fn open_file(path: &Path) -> io::Result<()> {
    path.metadata()?;
    system::open_file(path)
}

/// Opens a page in the user's browser. Never pass a link from outside.
pub fn open_page(link: &'static str) -> io::Result<()> {
    system::open_page(link)
}

/// Opens the folder of a file, and selects the file where that's possible.
pub fn show_in_folder(path: &Path) -> io::Result<()> {
    path.metadata()?;
    system::show_in_folder(path)
}

/// Gives a new file its full size, so segments can be written in any order.
///
/// Fails with [`io::ErrorKind::StorageFull`] if the disk doesn't have the room.
/// macOS and Linux hold the space for the file. Windows only checks that it is
/// free: holding it would make Windows fill the file with zeros up to the first
/// segment written near its end, which takes minutes for a large file.
pub fn reserve(file: &File, path: &Path, size: u64) -> io::Result<()> {
    system::reserve(file, path, size)
}

/// What a folder has to offer for new files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Room {
    /// Free bytes.
    pub free: u64,
    /// The same number as from [`disk_id`].
    pub disk: u64,
}

/// Looks how much room there is in a folder. It doesn't need to exist yet. A disk
/// that sleeps, or one in the network, can take a while to answer.
pub fn room(folder: &Path) -> io::Result<Room> {
    let there = folder.ancestors().find(|folder| folder.is_dir());
    system::room(there.ok_or(io::ErrorKind::NotFound)?)
}

/// Turns a completely written file from [`reserve`] into an ordinary one.
pub fn settle(file: &File) -> io::Result<()> {
    system::settle(file)
}

/// Writes all of `data` at `offset`. Several threads may write at once.
pub fn write_all_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    system::write_all_at(file, data, offset)
}

/// Renames a file within one disk. Never replaces an existing file: that fails
/// with [`io::ErrorKind::AlreadyExists`].
pub fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    system::move_new(from, to)
}

/// Marks a file as coming from the internet, so the system's own safety checks
/// apply to it. Linux has no such mark, so nothing happens there.
pub fn mark_downloaded(path: &Path) -> io::Result<()> {
    system::mark_downloaded(path)
}

/// A number shared by all files on the same disk.
pub fn disk_id(file: &File) -> io::Result<u64> {
    system::disk_id(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn open(path: &Path) -> File {
        File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap()
    }

    #[test]
    fn standard_folders_are_absolute() {
        assert!(data_dir().unwrap().is_absolute());
        assert!(downloads_dir().unwrap().is_absolute());
    }

    #[test]
    fn a_portable_copy_keeps_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("oxihaul");
        assert_eq!(portable_data(&program), None);
        fs::write(dir.path().join(PORTABLE), "").unwrap();
        assert_eq!(portable_data(&program), Some(dir.path().join("data")));
    }

    #[test]
    fn languages_are_short_codes() {
        if let Some(code) = language() {
            assert!(code.len() >= 2, "{code}");
            assert!(code.chars().all(|c| c.is_ascii_lowercase()), "{code}");
        }
    }

    #[test]
    fn a_copy_that_was_never_installed_is_left_alone() {
        assert_eq!(updater(), None);
    }

    #[test]
    fn a_missing_file_cannot_be_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        for result in [open_file(&path), show_in_folder(&path)] {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }

    #[test]
    fn reserved_files_can_be_written_in_any_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.part");
        let file = open(&path);
        reserve(&file, &path, 300_000).unwrap();
        write_all_at(&file, b"end", 299_997).unwrap();
        write_all_at(&file, b"start", 0).unwrap();
        settle(&file).unwrap();
        let data = fs::read(&path).unwrap();
        assert_eq!(data.len(), 300_000);
        assert!(data.starts_with(b"start\0"));
        assert!(data.ends_with(b"\0end"));
    }

    #[test]
    fn reserving_more_than_the_disk_holds_says_the_disk_is_full() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.part");
        let file = open(&path);
        // 2 PiB: more than a test machine has, less than file systems allow.
        let error = reserve(&file, &path, 1 << 51).unwrap_err();
        assert!(
            matches!(
                error.kind(),
                io::ErrorKind::StorageFull | io::ErrorKind::FileTooLarge
            ),
            "{error:?}"
        );
        assert_eq!(
            file.metadata().unwrap().len(),
            0,
            "it kept some of the room"
        );
    }

    #[test]
    fn a_folder_has_the_room_of_its_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let file = open(&path);
        // Also before the folder is made.
        for folder in [dir.path(), &dir.path().join("new").join("deeper")] {
            let room = room(folder).unwrap();
            assert!(room.free > 0);
            assert_eq!(room.disk, disk_id(&file).unwrap());
        }
        let nowhere = room(Path::new("")).unwrap_err();
        assert_eq!(nowhere.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn moving_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("a.part"), dir.path().join("a"));
        fs::write(&from, "new").unwrap();
        fs::write(&to, "old").unwrap();
        let error = move_new(&from, &to).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&to).unwrap(), b"old");
        assert_eq!(fs::read(&from).unwrap(), b"new");

        fs::remove_file(&to).unwrap();
        move_new(&from, &to).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"new");
        assert!(!from.exists());
    }

    #[test]
    fn moving_handles_long_paths_and_unusual_names() {
        let dir = tempfile::tempdir().unwrap();
        let deep = dir.path().join("d".repeat(100)).join("e".repeat(100));
        fs::create_dir_all(&deep).unwrap();
        let (from, to) = (deep.join("é 日本 #1.part"), deep.join("é 日本 #1"));
        fs::write(&from, "x").unwrap();
        move_new(&from, &to).unwrap();
        assert!(to.exists());
    }

    #[test]
    fn marking_leaves_the_contents_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        fs::write(&path, "data").unwrap();
        mark_downloaded(&path).unwrap();
        mark_downloaded(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"data");
    }

    #[test]
    fn files_in_one_folder_share_a_disk() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(&dir.path().join("a"));
        let b = open(&dir.path().join("b"));
        assert_eq!(disk_id(&a).unwrap(), disk_id(&b).unwrap());
    }
}
