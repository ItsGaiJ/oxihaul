use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr::{null_mut, slice_from_raw_parts};
use std::thread;
use std::time::Duration;

use auto_launch::{AutoLaunch, AutoLaunchBuilder, WindowsEnableMode};
use interprocess::local_socket::{ListenerOptions, Stream};
use interprocess::os::windows::local_socket::ListenerOptionsExt;
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use notify_rust::Notification;
use raw_window_handle::RawWindowHandle;
use widestring::U16CString;
use windows_registry::CURRENT_USER;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION, HANDLE_FLAG_INHERIT,
    LocalFree, SetHandleInformation,
};
use windows_sys::Win32::Globalization::{GetUserDefaultUILanguage, LCIDToLocaleName};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetDiskFreeSpaceExW,
    GetFileInformationByHandle, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FILE_SET_SPARSE_BUFFER, FSCTL_SET_SPARSE};
use windows_sys::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, DETACHED_PROCESS, GetCurrentProcess,
    OpenProcessToken,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWLP_HWNDPARENT, GetWindowLongPtrW, SetWindowLongPtrW, WS_EX_APPWINDOW,
};

pub use crate::desktop::{
    BorrowedClipboard, Watch, press_hotkey, visible_windows, watch_clipboard, watch_hotkey,
};
use crate::{Error, PORTABLE, Room, Updater};

pub const CAN_WATCH: bool = true;
pub const CLEAR_WINDOWS: bool = true;

const NAME: &str = "Oxihaul";
/// Windows shows this app's notifications under the name registered for it.
const APP_ID: &str = "ItsGaiJ.Oxihaul";
const APP_IDS: &str = r"Software\Classes\AppUserModelId";
/// Where Firefox looks for programs it can talk to.
const FIREFOX_HOSTS: &str = r"Software\Mozilla\NativeMessagingHosts";
/// What Windows starts when the user logs in.
const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// The installer leaves this next to the programs.
const UNINSTALLER: &str = "unins000.exe";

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

pub fn repair_autostart() -> Result<(), Error> {
    repair(&launcher(NAME)?, NAME)
}

fn repair(launcher: &AutoLaunch, name: &str) -> Result<(), Error> {
    // Not if the user turned it off, here or in the Task Manager.
    if !launcher.is_enabled().map_err(launch_error)? {
        return Ok(());
    }
    let command = CURRENT_USER
        .open(RUN)
        .and_then(|key| key.get_string(name))
        .map_err(io::Error::from)?;
    // Another copy that still works stays the one that starts.
    let program = command.strip_suffix(" --tray").unwrap_or(&command);
    if Path::new(program.trim_matches('"')).is_file() {
        return Ok(());
    }
    launcher.enable().map_err(launch_error)
}

pub fn language() -> Option<String> {
    // SAFETY: this only reads a setting of the user.
    let language = unsafe { GetUserDefaultUILanguage() };
    // The longest name Windows has, with its zero.
    let mut name = [0; 85];
    // SAFETY: `name` has the given length.
    let written =
        unsafe { LCIDToLocaleName(u32::from(language), name.as_mut_ptr(), name.len() as i32, 0) };
    let length = usize::try_from(written).ok()?.checked_sub(1)?;
    let name = String::from_utf16(name.get(..length)?).ok()?;
    let code = name.split('-').next()?.to_ascii_lowercase();
    (!code.is_empty()).then_some(code)
}

/// The installer replaces an installed copy as well as a portable one.
pub fn updater(program: &Path) -> Option<Updater> {
    let folder = program.parent()?;
    let mut options: Vec<String> = [
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CURRENTUSER",
        "/UPDATE",
    ]
    .map(String::from)
    .into();
    if folder.join(PORTABLE).is_file() {
        options.push("/PORTABLE".into());
    } else if !folder.join(UNINSTALLER).is_file() {
        return None;
    }
    options.push(format!("/DIR={}", folder.to_str()?));
    Some(Updater {
        file: "setup.exe",
        options,
    })
}

pub fn stay_above(window: RawWindowHandle, owner: RawWindowHandle) -> Result<(), Error> {
    let (RawWindowHandle::Win32(window), RawWindowHandle::Win32(owner)) = (window, owner) else {
        return Err(Error::Unsupported("this kind of window"));
    };
    let window = window.hwnd.get() as _;
    // For a window that isn't inside another one, the first call sets its owner.
    // The others remove a mark that would give it a taskbar button anyway.
    // SAFETY: both windows exist, because their handles are borrowed from them.
    // Windows checks the handles itself.
    unsafe {
        SetWindowLongPtrW(window, GWLP_HWNDPARENT, owner.hwnd.get());
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        SetWindowLongPtrW(window, GWL_EXSTYLE, style & !(WS_EX_APPWINDOW as isize));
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

pub fn remove_notifications() -> Result<(), Error> {
    remove_key(&format!(r"{APP_IDS}\{APP_ID}"))
}

/// Removes a key and everything in it, if it's there.
fn remove_key(path: &str) -> Result<(), Error> {
    match CURRENT_USER.remove_tree(path) {
        // The lower half is the usual error number.
        Err(error) if error.code().0 & 0xFFFF != ERROR_FILE_NOT_FOUND.cast_signed() => {
            Err(io::Error::from(error).into())
        }
        _ => Ok(()),
    }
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

pub fn register_bridge(name: &str, manifest: &str, data_dir: &Path) -> Result<(), Error> {
    let path = std::path::absolute(data_dir.join("firefox.json"))?;
    // It's right already at nearly every start.
    if fs::read(&path).ok().as_deref() != Some(manifest.as_bytes()) {
        fs::write(&path, manifest)?;
    }
    let path = path.to_str().ok_or(io::ErrorKind::InvalidFilename);
    let path = path.map_err(io::Error::from)?;
    let key = CURRENT_USER
        .create(format!(r"{FIREFOX_HOSTS}\{name}"))
        .map_err(io::Error::from)?;
    if key.get_string("").ok().as_deref() != Some(path) {
        key.set_string("", path).map_err(io::Error::from)?;
    }
    Ok(())
}

pub fn unregister_bridge(name: &str) -> Result<(), Error> {
    remove_key(&format!(r"{FIREFOX_HOSTS}\{name}"))
}

/// Firefox puts the programs it starts in a job, and ends the whole job when it
/// closes. The started program leaves that job, or doesn't start at all.
pub fn start_detached(program: &Path, options: &[&str]) -> io::Result<()> {
    start(program, options, CREATE_BREAKAWAY_FROM_JOB)
}

/// The app itself isn't in Firefox's job. Another one, such as that of a
/// launcher, may forbid leaving it, and that's no reason not to start.
pub fn start_installer(program: &Path, options: &[&str]) -> io::Result<()> {
    start(program, options, 0)
}

fn start(program: &Path, options: &[&str], flags: u32) -> io::Result<()> {
    // Otherwise the new program would hold Firefox's side of our pipes open.
    let (input, output, errors) = (io::stdin(), io::stdout(), io::stderr());
    for handle in [
        input.as_raw_handle(),
        output.as_raw_handle(),
        errors.as_raw_handle(),
    ] {
        // It fails if there is no such handle, and then there's nothing to do.
        // SAFETY: the standard handles stay open as long as this process.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
    Command::new(program)
        .args(options)
        // Not the browser's folder, which would then be in use.
        .current_dir(program.parent().unwrap_or(Path::new(".")))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(flags | DETACHED_PROCESS)
        .spawn()
        .map(drop)
}

/// Programs that end when this is dropped or this process ends, however that
/// happens. Firefox uses the same limits.
#[derive(Debug)]
pub struct Job(OwnedHandle);

impl Job {
    pub fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::{
            CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        // SAFETY: both arguments may be missing.
        let job = unsafe { CreateJobObjectW(null_mut(), null_mut()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this is an open handle that nobody else closes.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: the handle is open and `limits` has the given size.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(job))
    }

    pub fn add(&self, program: &Child) -> io::Result<()> {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: both handles are open.
        let added =
            unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), program.as_raw_handle()) };
        if added == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Group(Job);

impl Group {
    /// What is left of the group ends too.
    pub fn ended(self) {
        drop(self.0);
    }
}

pub fn start_group(command: &mut Command) -> io::Result<(Child, Group)> {
    let job = Job::new()?;
    let mut child = command.creation_flags(CREATE_NO_WINDOW).spawn()?;
    if let Err(error) = job.add(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    Ok((child, Group(job)))
}

pub fn installed(_name: &str) -> Option<PathBuf> {
    None
}

#[allow(clippy::unnecessary_wraps)]
pub fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

pub fn open_file(path: &Path) -> io::Result<()> {
    explorer(&format!("\"{}\"", path.display()))
}

pub fn open_page(link: &str) -> io::Result<()> {
    explorer(&format!("\"{link}\""))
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
    // The owner is named too, for `check_owner`: when run as administrator, it
    // would be the group of all administrators.
    let user = user_sid()?;
    let rules =
        U16CString::from_str(format!("O:{user}D:P(A;;GA;;;{user})")).map_err(io::Error::other)?;
    Ok(options.security_descriptor(SecurityDescriptor::deserialize(&rules)?))
}

/// Any user can create a pipe with our name while the app isn't running, and
/// would then receive cookies. Only the current user can own the right one.
pub fn check_owner(stream: &Stream) -> io::Result<()> {
    let Stream::NamedPipe(pipe) = stream;
    let mut owner = null_mut();
    let mut description = null_mut();
    // SAFETY: the pipe is open, and both results are valid for writing.
    let result = unsafe {
        GetSecurityInfo(
            pipe.as_handle().as_raw_handle(),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut description,
        )
    };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result.cast_signed()));
    }
    // SAFETY: the call succeeded, so `owner` points into `description`, which is
    // ours to free afterwards.
    let owner = unsafe {
        let owner = sid_text(owner);
        LocalFree(description);
        owner
    };
    if owner? != user_sid()? {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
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
    // SAFETY: Windows filled the buffer with a TOKEN_USER, whose SID points into
    // the same buffer.
    unsafe {
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        sid_text(user.User.Sid)
    }
}

/// # Safety
///
/// `sid` must point to a valid SID.
unsafe fn sid_text(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: the caller promises a valid SID, and `text` is valid for writing.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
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

pub fn room(folder: &Path) -> io::Result<Room> {
    // Only so can a folder be opened, and without asking for any right.
    let opened = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)?;
    Ok(Room {
        free: free_space(folder)?,
        disk: disk_id(&opened)?,
    })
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
    use interprocess::local_socket::GenericFilePath;
    use interprocess::local_socket::prelude::*;

    use super::*;

    #[test]
    fn starting_at_login_can_be_turned_on_and_off() {
        // Its own name, so the real setting stays as it is.
        let launcher = launcher("Oxihaul test").unwrap();
        launcher.disable().unwrap();
        assert!(!launcher.is_enabled().unwrap());
        launcher.enable().unwrap();
        let command = || {
            let key = CURRENT_USER.create(RUN).unwrap();
            key.get_string("Oxihaul test")
        };
        let first = command();
        // As if the app had been in another folder.
        let key = CURRENT_USER.create(RUN).unwrap();
        key.set_string("Oxihaul test", r"C:\old\oxihaul.exe --tray")
            .unwrap();
        let repaired = repair(&launcher, "Oxihaul test");
        let second = command();
        let enabled = launcher.is_enabled();
        launcher.disable().unwrap();
        assert!(enabled.unwrap());
        assert!(!launcher.is_enabled().unwrap());
        let first = first.unwrap();
        assert!(first.ends_with(" --tray"), "{first}");
        repaired.unwrap();
        assert_eq!(second.unwrap(), first);
        // What is off stays off.
        repair(&launcher, "Oxihaul test").unwrap();
        assert!(!launcher.is_enabled().unwrap());
    }

    #[test]
    fn installed_and_portable_copies_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("oxihaul.exe");
        assert_eq!(updater(&program), None);
        fs::write(dir.path().join(UNINSTALLER), "").unwrap();
        let installed = updater(&program).unwrap().options;
        let folder = format!("/DIR={}", dir.path().display());
        assert!(installed.contains(&folder), "{installed:?}");
        assert!(!installed.contains(&"/PORTABLE".into()));
        fs::write(dir.path().join(PORTABLE), "").unwrap();
        let portable = updater(&program).unwrap().options;
        assert!(portable.contains(&"/PORTABLE".into()));
    }

    #[test]
    fn registering_the_bridge_repairs_what_changed() {
        // Its own name, so the real registration stays as it is.
        let name = "oxihaul_platform_test";
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old é"), dir.path().join("new"));
        let found = || {
            let path = CURRENT_USER
                .open(format!(r"{FIREFOX_HOSTS}\{name}"))
                .and_then(|key| key.get_string(""))
                .ok()?;
            Some((fs::read_to_string(&path).unwrap(), PathBuf::from(path)))
        };
        let mut seen = Vec::new();
        for (manifest, folder) in [("a", &old), ("a", &old), ("b", &old), ("b", &new)] {
            fs::create_dir_all(folder).unwrap();
            let registered = register_bridge(name, manifest, folder);
            seen.push((registered.is_ok(), found()));
        }
        fs::write(new.join("firefox.json"), "damaged").unwrap();
        let repaired = register_bridge(name, "b", &new);
        seen.push((repaired.is_ok(), found()));
        unregister_bridge(name).unwrap();
        assert_eq!(found(), None);
        unregister_bridge(name).unwrap();

        let right = |text: &str, folder: &Path| {
            let path = folder.join("firefox.json");
            (true, Some((text.to_owned(), path)))
        };
        let expected = [
            right("a", &old),
            right("a", &old),
            right("b", &old),
            right("b", &new),
            right("b", &new),
        ];
        assert_eq!(seen, expected);
    }

    #[test]
    fn refuses_a_pipe_of_someone_else() {
        // One of Windows' own, which every user may open.
        let name = r"\\.\pipe\wkssvc".to_fs_name::<GenericFilePath>().unwrap();
        let stream = Stream::connect(name).unwrap();
        let error = check_owner(&stream).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    const HELPER: &str = "OXIHAUL_TEST_STARTS";

    /// Not a test by itself: the next one runs it in a job, as Firefox does with
    /// the bridge.
    #[test]
    fn helper_that_starts_a_program() {
        let Some(folder) = env::var_os(HELPER) else {
            return;
        };
        // Wait until this process is in the job.
        io::stdin().read_line(&mut String::new()).unwrap();
        let ping = Path::new(&env::var_os("SystemRoot").unwrap()).join(r"System32\ping.exe");
        start_detached(&ping, &["-n", "60", "127.0.0.1"]).unwrap();
        fs::write(Path::new(&folder).join("started"), "").unwrap();
        thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn detached_programs_outlive_the_browser() {
        use std::io::Read;

        let dir = tempfile::tempdir().unwrap();
        let mut helper = Command::new(env::current_exe().unwrap())
            .args(["--exact", "windows::tests::helper_that_starts_a_program"])
            .arg("--nocapture")
            .env(HELPER, dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let browser = crate::PretendBrowser::new().unwrap();
        browser.adopt(&helper).unwrap();
        let pings = || {
            let list = Command::new("tasklist")
                .args(["/fo", "csv", "/nh", "/fi", "imagename eq ping.exe"])
                .output()
                .unwrap();
            let list = String::from_utf8_lossy(&list.stdout).into_owned();
            let id = |line: &str| line.split("\",\"").nth(1)?.parse::<u32>().ok();
            list.lines().filter_map(id).collect::<Vec<_>>()
        };
        let before = pings();
        std::io::Write::write_all(&mut helper.stdin.take().unwrap(), b"go\n").unwrap();
        while !dir.path().join("started").exists() {
            assert!(helper.try_wait().unwrap().is_none(), "the helper failed");
            thread::sleep(Duration::from_millis(20));
        }
        let started = pings();
        drop(browser);
        helper.wait().unwrap();
        // The pipe ends only if the started program didn't keep it open.
        let mut output = helper.stdout.take().unwrap();
        output.read_to_end(&mut Vec::new()).unwrap();
        let left = pings();
        let new: Vec<u32> = started
            .into_iter()
            .filter(|id| !before.contains(id))
            .collect();
        for id in &new {
            let _ = Command::new("taskkill")
                .args(["/f", "/pid", &id.to_string()])
                .output();
        }
        assert_eq!(new.len(), 1, "one program was started");
        assert!(left.contains(&new[0]), "it ended with the job");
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
