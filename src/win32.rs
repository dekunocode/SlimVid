use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(target_os = "windows")]
use std::num::NonZeroIsize;

#[cfg(target_os = "windows")]
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawDisplayHandle,
    RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle,
};

#[derive(Clone, Copy)]
pub struct HwndHandle(pub usize);

#[cfg(target_os = "windows")]
impl HasWindowHandle for HwndHandle {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let Some(hwnd) = NonZeroIsize::new(self.0 as isize) else {
            return Err(HandleError::Unavailable);
        };
        let handle = Win32WindowHandle::new(hwnd);
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

#[cfg(target_os = "windows")]
impl HasDisplayHandle for HwndHandle {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(unsafe {
            DisplayHandle::borrow_raw(RawDisplayHandle::Windows(WindowsDisplayHandle::new()))
        })
    }
}

#[cfg(target_os = "windows")]
pub fn extract_hwnd(window: &gpui::Window) -> Option<HwndHandle> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(HwndHandle(win32.hwnd.get() as usize)),
        _ => None,
    }
}

#[cfg(not(target_os = "windows"))]
pub fn extract_hwnd(_window: &gpui::Window) -> Option<HwndHandle> {
    None
}

/// Prevent console window flashing when spawning ffmpeg / ffprobe on Windows.
#[cfg(target_os = "windows")]
pub fn apply_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
pub fn apply_no_window(_cmd: &mut Command) {}

/// Read copied file paths from the Windows clipboard (`CF_HDROP`).
#[cfg(target_os = "windows")]
pub fn read_clipboard_files() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    };
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    const CF_HDROP: u32 = 15;

    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            return Vec::new();
        }
        if OpenClipboard(None).is_err() {
            return Vec::new();
        }

        let mut paths = Vec::new();
        if let Ok(handle) = GetClipboardData(CF_HDROP) {
            let hdrop = HDROP(handle.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if copied > 0 {
                    buf.truncate(copied as usize);
                    paths.push(PathBuf::from(OsString::from_wide(&buf)));
                }
            }
        }
        let _ = CloseClipboard();
        paths
    }
}

#[cfg(not(target_os = "windows"))]
pub fn read_clipboard_files() -> Vec<PathBuf> {
    Vec::new()
}

/// Reveal a file in Windows Explorer.
#[cfg(target_os = "windows")]
pub fn reveal_in_explorer(path: &Path) {
    let mut arg = std::ffi::OsString::from("/select,");
    arg.push(path.as_os_str());
    let _ = Command::new("explorer.exe").arg(arg).spawn();
}

#[cfg(not(target_os = "windows"))]
pub fn reveal_in_explorer(_path: &Path) {}
