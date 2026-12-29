use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetDiskFreeSpaceExW, GetFileInformationByHandle,
    MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FILE_SET_SPARSE_BUFFER, FSCTL_SET_SPARSE};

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
