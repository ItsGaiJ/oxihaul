use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::unix;
pub use crate::unix::{
    BorrowedClipboard, CAN_WATCH, CLEAR_WINDOWS, Group, Job, Watch, autostart, channel_path,
    check_owner, disk_id, installed, language, make_executable, notify, press_hotkey, private,
    register_bridge, remove_notifications, repair_autostart, room, set_autostart,
    set_up_notifications, start_detached, start_group, start_installer, stay_above,
    unregister_bridge, updater, visible_windows, watch_clipboard, watch_hotkey, write_all_at,
};

pub fn open_file(path: &Path) -> io::Result<()> {
    unix::launch("open", &[], path)
}

pub fn open_page(link: &str) -> io::Result<()> {
    unix::launch("open", &[], Path::new(link))
}

pub fn show_in_folder(path: &Path) -> io::Result<()> {
    unix::launch("open", &["-R"], path)
}

pub fn reserve(file: &File, _path: &Path, size: u64) -> io::Result<()> {
    if size > 0 {
        let length = i64::try_from(size).map_err(|_| io::ErrorKind::FileTooLarge)?;
        let mut request = libc::fstore_t {
            fst_flags: libc::F_ALLOCATEALL,
            fst_posmode: libc::F_PEOFPOSMODE,
            fst_offset: 0,
            fst_length: length,
            fst_bytesalloc: 0,
        };
        // SAFETY: the descriptor stays open and `request` is a valid fstore_t.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut request) } == -1 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                // This file system can't reserve space, so only set the size.
                Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL) => {}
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
    if unsafe { libc::renamex_np(c_from.as_ptr(), c_to.as_ptr(), libc::RENAME_EXCL) } != 0 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL) => {
                unix::move_by_link(from, to)?;
            }
            _ => return Err(error),
        }
    }
    unix::sync_parent(to)
}

pub fn mark_downloaded(path: &Path) -> io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let value = format!("0081;{now:08x};Oxihaul;");
    let c_path = unix::c_path(path)?;
    // SAFETY: the strings are valid C strings and `value` holds the given length.
    let result = unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
