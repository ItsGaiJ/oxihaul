use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

use crate::unix;
pub use crate::unix::{
    BorrowedClipboard, CAN_WATCH, CLEAR_WINDOWS, Group, Job, Watch, autostart, channel_path,
    check_owner, disk_id, installed, language, make_executable, notify, press_hotkey, private,
    register_bridge, remove_notifications, repair_autostart, room, set_autostart,
    set_up_notifications, start_detached, start_group, start_installer, stay_above,
    unregister_bridge, updater, visible_windows, watch_clipboard, watch_hotkey, write_all_at,
};

pub fn open_file(path: &Path) -> io::Result<()> {
    unix::launch("xdg-open", &[], path)
}

pub fn open_page(link: &str) -> io::Result<()> {
    unix::launch("xdg-open", &[], Path::new(link))
}

/// Not every file manager can select a file, so this only opens the folder.
pub fn show_in_folder(path: &Path) -> io::Result<()> {
    unix::launch("xdg-open", &[], path.parent().unwrap_or(path))
}

pub fn reserve(file: &File, _path: &Path, size: u64) -> io::Result<()> {
    if size > 0 {
        let length = i64::try_from(size).map_err(|_| io::ErrorKind::FileTooLarge)?;
        // SAFETY: the descriptor stays open for the whole call.
        if unsafe { libc::fallocate64(file.as_raw_fd(), 0, 0, length) } != 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                // This file system can't reserve space, so only set the size.
                Some(libc::EOPNOTSUPP | libc::ENOSYS) => {}
                _ => return Err(error),
            }
        }
    }
    file.set_len(size)
}

pub fn settle(_file: &File) -> io::Result<()> {
    Ok(())
}

pub fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (c_from, c_to) = (unix::c_path(from)?, unix::c_path(to)?);
    // SAFETY: both paths are valid C strings that outlive the call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            c_from.as_ptr(),
            libc::AT_FDCWD,
            c_to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result != 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => unix::move_by_link(from, to)?,
            _ => return Err(error),
        }
    }
    unix::sync_parent(to)
}

pub fn mark_downloaded(_path: &Path) -> io::Result<()> {
    Ok(())
}
