use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null_mut, slice_from_raw_parts};
use std::thread;
use std::time::Duration;

use auto_launch::{AutoLaunch, AutoLaunchBuilder, WindowsEnableMode};
use interprocess::local_socket::ListenerOptions;
use interprocess::os::windows::local_socket::ListenerOptionsExt;
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use notify_rust::Notification;
use raw_window_handle::RawWindowHandle;
use widestring::U16CString;
use windows_registry::CURRENT_USER;
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, LocalFree};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetDiskFreeSpaceExW, GetFileInformationByHandle,
    MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FILE_SET_SPARSE_BUFFER, FSCTL_SET_SPARSE};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, SetWindowLongPtrW};

use crate::Error;

const NAME: &str = "Oxihaul";
/// Windows shows this app's notifications under the name registered for it.
const APP_ID: &str = "ItsGaiJ.Oxihaul";
const APP_IDS: &str = r"Software\Classes\AppUserModelId";

pub fn autostart() -> Result<bool, Error> {
    launcher(NAME)?.is_enabled().map_err(launch_error)
}

pub fn set_autostart(on: bool) -> Result<(), Error> {
    let launcher = launcher(NAME)?;
    if on {
        launcher.enable()
    } else {
        launcher.disable()
    }
    .map_err(launch_error)
}

pub fn stay_above(window: RawWindowHandle, owner: RawWindowHandle) -> Result<(), Error> {
    let (RawWindowHandle::Win32(window), RawWindowHandle::Win32(owner)) = (window, owner) else {
        return Err(Error::Unsupported("this kind of window"));
    };
    // For a window that isn't inside another one, this sets its owner.
    // SAFETY: both windows exist, because their handles are borrowed from them.
    // Windows checks the handles itself.
    unsafe {
        SetWindowLongPtrW(window.hwnd.get() as _, GWLP_HWNDPARENT, owner.hwnd.get());
    }
    Ok(())
}

fn launcher(name: &str) -> Result<AutoLaunch, Error> {
    let program = env::current_exe()?;
    let program = program
        .to_str()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidFilename))?;
    AutoLaunchBuilder::new()
        .set_app_name(name)
        .set_app_path(program)
        .set_args(&["--tray"])
        .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
        .build()
        .map_err(launch_error)
}

fn launch_error(error: auto_launch::Error) -> Error {
    io::Error::other(error).into()
}

pub fn set_up_notifications(icon: &Path) -> Result<(), Error> {
    let key = CURRENT_USER
        .create(format!(r"{APP_IDS}\{APP_ID}"))
        .map_err(io::Error::from)?;
    key.set_string("DisplayName", NAME)
        .and_then(|()| key.set_string("IconUri", icon.to_string_lossy()))
        .map_err(io::Error::from)?;
    Ok(())
}

pub fn notify(title: &str, text: &str) -> Result<(), Error> {
    Notification::new()
        .app_id(APP_ID)
        .summary(title)
        // The body comes after the subtitle, which would leave an empty line.
        .subtitle(text)
        .show()
        .map(drop)
        .map_err(|error| io::Error::other(error).into())
}

pub fn open_file(path: &Path) -> io::Result<()> {
    explorer(&format!("\"{}\"", path.display()))
}

pub fn show_in_folder(path: &Path) -> io::Result<()> {
    explorer(&format!("/select,\"{}\"", path.display()))
}

/// Explorer applies the usual safety checks to files from the internet. It has
/// its own rules for quotes, and a Windows path never contains one.
fn explorer(argument: &str) -> io::Result<()> {
    // With its full path, so a file named explorer.exe next to Oxihaul isn't run.
    let windows = env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
    Command::new(Path::new(&windows).join("explorer.exe"))
        .raw_arg(argument)
        .spawn()
        .map(drop)
}

pub fn channel_path(name: &str) -> io::Result<PathBuf> {
    Ok(PathBuf::from(format!(r"\\.\pipe\oxihaul-{name}")))
}

/// Lets only the current user open the pipe. By default, everyone can read it.
pub fn private(options: ListenerOptions<'_>) -> io::Result<ListenerOptions<'_>> {
    let rules =
        U16CString::from_str(format!("D:P(A;;GA;;;{})", user_sid()?)).map_err(io::Error::other)?;
    Ok(options.security_descriptor(SecurityDescriptor::deserialize(&rules)?))
}

/// The current user as Windows writes it, such as `S-1-5-21-…-1001`.
fn user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: `token` is valid for writing.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so this is an open handle that nobody else closes.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // The largest SID takes 68 bytes. As u64, so the address suits a TOKEN_USER.
    let mut buffer = [0u64; 32];
    let mut length = 0;
    // SAFETY: the handle is open and `buffer` has the given size.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut length,
        )
    };
    if read == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut text = null_mut();
    // SAFETY: Windows filled the buffer with a TOKEN_USER, whose SID points into
    // the same buffer.
    if unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut text)
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success, `text` is a string that ends in a zero and is ours to free.
    unsafe {
        let length = (0..).take_while(|&at| *text.add(at) != 0).count();
        let sid = String::from_utf16_lossy(&*slice_from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(sid)
    }
}

pub fn reserve(file: &File, path: &Path, size: u64) -> io::Result<()> {
    if let Some(folder) = path.parent()
        && size > free_space(folder)?
    {
        return Err(io::ErrorKind::StorageFull.into());
    }
    // FAT and exFAT have no sparse files. There, only the size is set.
    let _ = set_sparse(file, true);
    file.set_len(size)
}

pub fn settle(file: &File) -> io::Result<()> {
    let _ = set_sparse(file, false);
    Ok(())
}

pub fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    while !data.is_empty() {
        match file.seek_write(data, offset) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(written) => {
                data = &data[written..];
                offset += written as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    let (from, to) = (wide(from)?, wide(to)?);
    let mut tries = 0;
    loop {
        // SAFETY: both paths end in a zero and outlive the call.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_WRITE_THROUGH) } != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        let code = error.raw_os_error().unwrap_or_default().cast_unsigned();
        // Antivirus programs often hold a new file open for a moment.
        let held = matches!(code, ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION);
        tries += 1;
        if !held || tries == 20 {
            return Err(error);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// Zone 3 is "Internet". The link itself is left out, because it can be private.
pub fn mark_downloaded(path: &Path) -> io::Result<()> {
    let mut stream = OsString::from(path);
    stream.push(":Zone.Identifier");
    fs::write(stream, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

pub fn disk_id(file: &File) -> io::Result<u64> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle stays open and `info` is valid for writing.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.dwVolumeSerialNumber.into())
}

fn free_space(folder: &Path) -> io::Result<u64> {
    let folder = wide(folder)?;
    let mut free = 0;
    // SAFETY: the path ends in a zero and `free` is valid for writing.
    if unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, null_mut(), null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

fn set_sparse(file: &File, sparse: bool) -> io::Result<()> {
    let request = FILE_SET_SPARSE_BUFFER { SetSparse: sparse };
    let mut returned = 0;
    // SAFETY: the handle stays open and `request` holds the given length.
    let result = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            (&raw const request).cast(),
            size_of::<FILE_SET_SPARSE_BUFFER>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Turns a path into the form that isn't limited to 260 characters.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let absolute = std::path::absolute(path)?;
    let text: Vec<u16> = absolute.as_os_str().encode_wide().collect();
    if text.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let slash = u16::from(b'\\');
    let (prefix, rest) = if text.starts_with(&[slash, slash, u16::from(b'?')])
        || text.starts_with(&[slash, slash, u16::from(b'.')])
    {
        ("", &text[..])
    } else if text.starts_with(&[slash, slash]) {
        (r"\\?\UNC\", &text[2..])
    } else {
        (r"\\?\", &text[..])
    };
    Ok(prefix
        .encode_utf16()
        .chain(rest.iter().copied())
        .chain([0])
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_at_login_can_be_turned_on_and_off() {
        // Its own name, so the real setting stays as it is.
        let launcher = launcher("Oxihaul test").unwrap();
        launcher.disable().unwrap();
        assert!(!launcher.is_enabled().unwrap());
        launcher.enable().unwrap();
        let command = CURRENT_USER
            .open(r"Software\Microsoft\Windows\CurrentVersion\Run")
            .and_then(|key| key.get_string("Oxihaul test"));
        let enabled = launcher.is_enabled();
        launcher.disable().unwrap();
        assert!(enabled.unwrap());
        assert!(!launcher.is_enabled().unwrap());
        let command = command.unwrap();
        assert!(command.ends_with(" --tray"), "{command}");
    }

    #[test]
    fn mark_uses_the_internet_zone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.exe");
        fs::write(&path, "data").unwrap();
        mark_downloaded(&path).unwrap();
        let mark = fs::read_to_string(dir.path().join("a.exe:Zone.Identifier")).unwrap();
        assert!(mark.contains("ZoneId=3"));
    }

    #[test]
    fn network_paths_get_the_long_form() {
        let text = |path: &str| String::from_utf16(&wide(Path::new(path)).unwrap()).unwrap();
        assert_eq!(text(r"C:\a/b"), "\\\\?\\C:\\a\\b\0");
        assert_eq!(text(r"\\nas\share\a"), "\\\\?\\UNC\\nas\\share\\a\0");
    }
}
