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

/// Windows Job Object wrapper with `KILL_ON_JOB_CLOSE` so killing/dropping the job terminates
/// both the spawned process and any child processes (such as Scoop / Chocolatey / Winget shims).
#[cfg(target_os = "windows")]
#[derive(Debug)]
pub struct ProcessJob(windows::Win32::Foundation::HANDLE);

// Win32 Job Object handles are kernel handles safe to share/terminate across threads.
#[cfg(target_os = "windows")]
unsafe impl Send for ProcessJob {}
#[cfg(target_os = "windows")]
unsafe impl Sync for ProcessJob {}

#[cfg(target_os = "windows")]
impl ProcessJob {
    pub fn assign_child(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        };
        use windows::core::PCWSTR;

        unsafe {
            let job = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set_res = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set_res.is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            let proc_handle = HANDLE(child.as_raw_handle());
            if AssignProcessToJobObject(job, proc_handle).is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }

    pub fn terminate(&self) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for ProcessJob {
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

#[cfg(not(target_os = "windows"))]
#[derive(Debug)]
pub struct ProcessJob;

#[cfg(not(target_os = "windows"))]
impl ProcessJob {
    pub fn assign_child(_child: &std::process::Child) -> Option<Self> {
        None
    }

    pub fn terminate(&self) {}
}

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
    const MAX_PATH_CHARS: usize = 32_768;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            return Vec::new();
        }
        if OpenClipboard(None).is_err() {
            return Vec::new();
        }
        let _guard = ClipboardGuard;

        let mut paths = Vec::new();
        if let Ok(handle) = GetClipboardData(CF_HDROP)
            && !handle.0.is_null()
        {
            let hdrop = HDROP(handle.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                if len == 0 || len > MAX_PATH_CHARS {
                    continue;
                }
                let Some(buf_len) = len.checked_add(1) else {
                    continue;
                };
                let mut buf = vec![0u16; buf_len];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                if copied > 0 && copied <= buf.len() {
                    buf.truncate(copied);
                    paths.push(PathBuf::from(OsString::from_wide(&buf)));
                }
            }
        }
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
    use std::ffi::OsString;
    use std::os::windows::process::CommandExt;

    let normalized = path.to_string_lossy().replace('/', "\\");
    if normalized.contains('"') {
        if let Some(parent) = path.parent() {
            let _ = Command::new("explorer.exe").arg(parent).spawn();
        }
        return;
    }

    let mut raw = OsString::from("/select,\"");
    raw.push(&normalized);
    raw.push("\"");
    let _ = Command::new("explorer.exe").raw_arg(raw).spawn();
}

#[cfg(not(target_os = "windows"))]
pub fn reveal_in_explorer(_path: &Path) {}
