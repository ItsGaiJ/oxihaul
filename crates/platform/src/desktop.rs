//! What other programs and the keyboard tell Oxihaul on Windows.

use std::io;
use std::process::Child;
use std::ptr::null_mut;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use arboard::{Clipboard, SetExtWindows as _};
use widestring::{U16CStr, u16cstr};
use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, HWND, LPARAM};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, IsClipboardFormatAvailable, RegisterClipboardFormatW,
    RemoveClipboardFormatListener,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, RegisterHotKey, SendInput, UnregisterHotKey, VK_CONTROL, VK_F9, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, EnumWindows, GWL_EXSTYLE, GetMessageW,
    GetWindowLongPtrW, GetWindowThreadProcessId, HWND_MESSAGE, IsWindowVisible, MSG, PM_NOREMOVE,
    PeekMessageW, PostThreadMessageW, WM_CLIPBOARDUPDATE, WM_HOTKEY, WM_QUIT, WM_USER,
    WS_EX_LAYERED, WS_EX_TRANSPARENT,
};
use windows_sys::core::BOOL;

use crate::Error;

const HOTKEY: i32 = 1;

/// A thread that waits for one kind of message until this is dropped.
#[derive(Debug)]
pub struct Watch {
    thread: u32,
    /// Keeps the number from being given to another thread.
    _handle: JoinHandle<()>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: this only leaves a message. It fails if the thread has ended.
        unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
    }
}

/// Runs `begin` in a new thread, then `react` for each `message`, then `end`.
fn watch(
    message: u32,
    begin: fn() -> io::Result<HWND>,
    end: fn(HWND),
    react: impl Fn() + Send + 'static,
) -> io::Result<Watch> {
    let (ready, started) = mpsc::channel();
    let handle = thread::Builder::new().spawn(move || {
        // SAFETY: a message is plain numbers, so zeros are fine.
        let mut next: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: `next` is valid. Asking once makes Windows accept messages for this thread.
        unsafe { PeekMessageW(&raw mut next, null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
        let window = match begin() {
            Ok(window) => window,
            Err(error) => {
                let _ = ready.send(Err(error));
                return;
            }
        };
        // SAFETY: always works.
        let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));
        // It waits here without using the processor.
        // SAFETY: `next` is valid.
        while unsafe { GetMessageW(&raw mut next, null_mut(), 0, 0) } > 0 {
            if next.message == message {
                react();
            } else {
                // SAFETY: `next` came from Windows.
                unsafe { DispatchMessageW(&raw const next) };
            }
        }
        end(window);
    })?;
    let thread = started
        .recv()
        .map_err(|_| io::Error::other("it ended at once"))??;
    Ok(Watch {
        thread,
        _handle: handle,
    })
}

pub fn watch_clipboard(copied: impl Fn(String) + Send + 'static) -> Result<Watch, Error> {
    let begin = || {
        // SAFETY: the class always exists, and the window only takes messages.
        let window = unsafe {
            CreateWindowExW(
                0,
                u16cstr!("STATIC").as_ptr(),
                null_mut(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if window.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the window belongs to this thread.
        if unsafe { AddClipboardFormatListener(window) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(window)
    };
    let end = |window| {
        // SAFETY: the window belongs to this thread, and nothing uses it later.
        unsafe {
            RemoveClipboardFormatListener(window);
            DestroyWindow(window);
        }
    };
    let watch = watch(WM_CLIPBOARDUPDATE, begin, end, move || {
        if is_secret() {
            return;
        }
        // Other programs can hold it for a moment. The library tries again.
        if let Ok(text) = Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
            copied(text);
        }
    })?;
    Ok(watch)
}

/// Whether a program asks others to look away, as password managers do.
fn is_secret() -> bool {
    has_one_of([
        u16cstr!("ExcludeClipboardContentFromMonitorProcessing"),
        u16cstr!("Clipboard Viewer Ignore"),
    ])
}

fn has_one_of(formats: [&U16CStr; 2]) -> bool {
    formats.iter().any(|name| {
        // SAFETY: the name is a valid text. The other call takes any number.
        unsafe { IsClipboardFormatAvailable(RegisterClipboardFormatW(name.as_ptr())) != 0 }
    })
}

pub fn watch_hotkey(pressed: impl Fn() + Send + 'static) -> Result<Watch, Error> {
    let begin = || {
        let with = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
        // SAFETY: without a window, the messages go to this thread.
        if unsafe { RegisterHotKey(null_mut(), HOTKEY, with, u32::from(VK_F9)) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(null_mut())
    };
    let end = |_| {
        // SAFETY: this thread registered it.
        unsafe { UnregisterHotKey(null_mut(), HOTKEY) };
    };
    watch(WM_HOTKEY, begin, end, pressed).map_err(|error| {
        if error.raw_os_error() == Some(ERROR_HOTKEY_ALREADY_REGISTERED.cast_signed()) {
            Error::HotkeyTaken
        } else {
            error.into()
        }
    })
}

pub fn visible_windows(process: &Child) -> Result<usize, Error> {
    struct Count {
        process: u32,
        windows: usize,
    }
    unsafe extern "system" fn count(window: HWND, count: LPARAM) -> BOOL {
        // SAFETY: the caller passes a `Count` that nothing else uses meanwhile.
        let count = unsafe { &mut *(count as *mut Count) };
        let mut process = 0;
        // SAFETY: `process` is valid, and a window that is gone gives nothing.
        unsafe { GetWindowThreadProcessId(window, &raw mut process) };
        // SAFETY: takes any window.
        let style = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32;
        // Winit has one that counts as visible, but shows nothing and lets clicks
        // through.
        let ghost = WS_EX_LAYERED | WS_EX_TRANSPARENT;
        // SAFETY: takes any window.
        let visible = unsafe { IsWindowVisible(window) } != 0;
        if process == count.process && visible && style & ghost != ghost {
            count.windows += 1;
        }
        1
    }
    let mut found = Count {
        process: process.id(),
        windows: 0,
    };
    // SAFETY: `found` outlives the call, which runs `count` on this thread.
    if unsafe { EnumWindows(Some(count), (&raw mut found) as LPARAM) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(found.windows)
}

pub fn press_hotkey() -> Result<(), Error> {
    let keys = [VK_CONTROL, VK_SHIFT, VK_F9];
    let press = |key: u16, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let down = keys.iter().map(|key| press(*key, 0));
    let up = keys.iter().rev().map(|key| press(*key, KEYEVENTF_KEYUP));
    let all: Vec<INPUT> = down.chain(up).collect();
    // SAFETY: the list has this many keys, and they have this size.
    let sent = unsafe { SendInput(all.len() as u32, all.as_ptr(), size_of::<INPUT>() as i32) };
    if sent as usize == all.len() {
        Ok(())
    } else {
        Err(io::Error::last_os_error().into())
    }
}

pub struct BorrowedClipboard {
    clipboard: Clipboard,
    before: Option<String>,
    /// What this put there last.
    last: Option<String>,
}

impl BorrowedClipboard {
    pub fn new() -> Result<Option<Self>, Error> {
        let mut clipboard = Clipboard::new().map_err(io::Error::other)?;
        // Only the plain text could be put back.
        if has_one_of([u16cstr!("HTML Format"), u16cstr!("Rich Text Format")]) {
            return Ok(None);
        }
        let before = match clipboard.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) if is_empty() => None,
            // A picture or files couldn't be put back.
            Err(_) => return Ok(None),
        };
        Ok(Some(Self {
            clipboard,
            before,
            last: None,
        }))
    }

    pub fn copy(&mut self, text: &str) -> Result<(), Error> {
        put(&mut self.clipboard, text).map_err(io::Error::other)?;
        self.last = Some(text.to_owned());
        // Every program that watches gets a moment to look at it.
        thread::sleep(Duration::from_millis(150));
        Ok(())
    }
}

impl Drop for BorrowedClipboard {
    fn drop(&mut self) {
        // The user may have copied something meanwhile.
        if self.last.is_none() || self.clipboard.get_text().ok() != self.last {
            return;
        }
        let _ = match self.before.take() {
            Some(text) => put(&mut self.clipboard, &text),
            None => self.clipboard.clear(),
        };
    }
}

/// Leaves the history of the clipboard alone.
fn put(clipboard: &mut Clipboard, text: &str) -> Result<(), arboard::Error> {
    let set = clipboard.set().exclude_from_history();
    set.exclude_from_cloud().text(text)
}

fn is_empty() -> bool {
    // SAFETY: only counts.
    unsafe { windows_sys::Win32::System::DataExchange::CountClipboardFormats() == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watch_ends_when_it_is_dropped() {
        // The message is one that nothing else sends.
        let begin = || Ok(null_mut());
        let (told, heard) = mpsc::channel();
        let (ended, end) = mpsc::channel();
        /// Tells when the thread lets go of it.
        struct Last(mpsc::Sender<()>);
        impl Drop for Last {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let last = Last(ended);
        let watch = watch(
            WM_USER + 7,
            begin,
            |_| {},
            move || {
                let _ = (&last, told.send(()));
            },
        )
        .unwrap();
        // SAFETY: this only leaves a message.
        unsafe { PostThreadMessageW(watch.thread, WM_USER + 7, 0, 0) };
        heard.recv_timeout(Duration::from_secs(10)).unwrap();
        drop(watch);
        end.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn a_failed_start_is_reported() {
        let begin = || Err(io::Error::from(io::ErrorKind::AddrInUse));
        let error = watch(WM_USER, begin, |_| {}, || {}).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    }
}
