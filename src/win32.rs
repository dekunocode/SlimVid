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

/// Encode file paths into a Windows `CF_HDROP` UTF-16 double-null-terminated buffer.
/// Resolves relative paths against the current working directory because `CF_HDROP`
/// consumers (Explorer, Discord, Slack, browsers) require absolute paths.
#[cfg(target_os = "windows")]
fn encode_dropfiles_wide_list(paths: &[PathBuf]) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let cwd = std::env::current_dir().ok();
    let mut wide = Vec::new();
    for path in paths {
        if path.as_os_str().is_empty() {
            continue;
        }
        let abs = if path.is_absolute() {
            path.clone()
        } else if let Some(ref dir) = cwd {
            dir.join(path)
        } else {
            path.clone()
        };

        let units: Vec<u16> = abs
            .as_os_str()
            .encode_wide()
            .map(|c| if c == b'/' as u16 { b'\\' as u16 } else { c })
            .collect();
        if units.is_empty() || units.contains(&0) {
            continue;
        }
        wide.extend_from_slice(&units);
        wide.push(0);
    }
    if !wide.is_empty() {
        wide.push(0);
    }
    wide
}

/// Write one or more file paths to the Windows clipboard (`CF_HDROP`) so the user can
/// paste (`Ctrl+V`) compressed videos directly into Discord, Slack, Email, or Explorer.
#[cfg(target_os = "windows")]
pub fn write_clipboard_files(hwnd: Option<HwndHandle>, paths: &[PathBuf]) -> bool {
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HWND, POINT};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    use windows::Win32::UI::Shell::DROPFILES;

    const CF_HDROP: u32 = 15;

    let wide = encode_dropfiles_wide_list(paths);
    if wide.is_empty() {
        return false;
    }

    let header_size = std::mem::size_of::<DROPFILES>();
    let Some(payload_bytes) = wide.len().checked_mul(std::mem::size_of::<u16>()) else {
        return false;
    };
    let Some(total_bytes) = header_size.checked_add(payload_bytes) else {
        return false;
    };

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    let owner_hwnd = hwnd.map(|h| HWND(h.0 as *mut std::ffi::c_void));

    unsafe {
        let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) else {
            return false;
        };

        let locked = GlobalLock(hglobal);
        if locked.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }

        let header = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT::default(),
            fNC: false.into(),
            fWide: true.into(),
        };
        std::ptr::write_unaligned(locked.cast::<DROPFILES>(), header);
        std::ptr::copy_nonoverlapping(
            wide.as_ptr().cast::<u8>(),
            locked.cast::<u8>().add(header_size),
            payload_bytes,
        );
        let _ = GlobalUnlock(hglobal);

        if OpenClipboard(owner_hwnd).is_err() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }
        let _guard = ClipboardGuard;

        if EmptyClipboard().is_err() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }

        if SetClipboardData(CF_HDROP, Some(HANDLE(hglobal.0))).is_err() {
            let _ = GlobalFree(Some(hglobal));
            return false;
        }

        // On success, the clipboard owns `hglobal` and must not be freed by us.
        true
    }
}

#[cfg(not(target_os = "windows"))]
pub fn write_clipboard_files(_hwnd: Option<HwndHandle>, _paths: &[PathBuf]) -> bool {
    false
}

/// Windows taskbar progress indicator state (`ITaskbarList3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskbarState {
    None,
    Indeterminate,
    Normal { completed: u64, total: u64 },
    Paused,
    Error,
}

#[cfg(target_os = "windows")]
pub struct TaskbarProgress {
    list: windows::Win32::UI::Shell::ITaskbarList3,
}

#[cfg(target_os = "windows")]
impl TaskbarProgress {
    pub fn new() -> Option<Self> {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList};

        unsafe {
            let list: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
            list.HrInit().ok()?;
            Some(Self { list })
        }
    }

    pub fn set(&self, hwnd: HwndHandle, state: TaskbarState) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::{
            TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED,
        };

        let hwnd = HWND(hwnd.0 as *mut std::ffi::c_void);
        unsafe {
            match state {
                TaskbarState::None => {
                    let _ = self.list.SetProgressState(hwnd, TBPF_NOPROGRESS);
                }
                TaskbarState::Indeterminate => {
                    let _ = self.list.SetProgressState(hwnd, TBPF_INDETERMINATE);
                }
                TaskbarState::Normal { completed, total } => {
                    let _ = self.list.SetProgressValue(hwnd, completed, total.max(1));
                    let _ = self.list.SetProgressState(hwnd, TBPF_NORMAL);
                }
                TaskbarState::Paused => {
                    let _ = self.list.SetProgressValue(hwnd, 1, 1);
                    let _ = self.list.SetProgressState(hwnd, TBPF_PAUSED);
                }
                TaskbarState::Error => {
                    let _ = self.list.SetProgressValue(hwnd, 1, 1);
                    let _ = self.list.SetProgressState(hwnd, TBPF_ERROR);
                }
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub struct TaskbarProgress;

#[cfg(not(target_os = "windows"))]
impl TaskbarProgress {
    pub fn new() -> Option<Self> {
        None
    }

    pub fn set(&self, _hwnd: HwndHandle, _state: TaskbarState) {}
}

/// Update the native Win32 window title (useful for progress visibility in Alt+Tab and taskbar hover).
#[cfg(target_os = "windows")]
pub fn set_window_title(hwnd: HwndHandle, title: &str) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;
    use windows::core::PCWSTR;

    let mut wide: Vec<u16> = std::ffi::OsStr::new(title).encode_wide().collect();
    wide.push(0);
    let hwnd = HWND(hwnd.0 as *mut std::ffi::c_void);
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

#[cfg(not(target_os = "windows"))]
pub fn set_window_title(_hwnd: HwndHandle, _title: &str) {}

/// Gently flash the taskbar button when work finishes while SlimVid is in the background.
#[cfg(target_os = "windows")]
pub fn flash_window_if_background(hwnd: HwndHandle) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx, GetForegroundWindow,
    };

    let hwnd = HWND(hwnd.0 as *mut std::ffi::c_void);
    unsafe {
        if GetForegroundWindow() == hwnd {
            return;
        }
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd,
            dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
            uCount: 3,
            dwTimeout: 0,
        };
        let _ = FlashWindowEx(&info);
    }
}

#[cfg(not(target_os = "windows"))]
pub fn flash_window_if_background(_hwnd: HwndHandle) {}

/// Query the Windows user locale name (e.g. `"ja-JP"`, `"en-US"`, `"zh-CN"`).
#[cfg(target_os = "windows")]
pub fn system_locale_name() -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(lp_locale_name: *mut u16, cch_locale_name: i32) -> i32;
    }

    let mut buf = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len > 1 {
        let used = ((len as usize) - 1).min(buf.len());
        String::from_utf16_lossy(&buf[..used])
    } else {
        String::new()
    }
}

#[cfg(not(target_os = "windows"))]
pub fn system_locale_name() -> String {
    std::env::var("LANG").unwrap_or_default()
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

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn encode_dropfiles_normalizes_and_double_null_terminates() {
        let wide = encode_dropfiles_wide_list(&[
            PathBuf::from("C:/videos/a.mp4"),
            PathBuf::from(r"C:\videos\b.mp4"),
        ]);
        let expected: Vec<u16> = "C:\\videos\\a.mp4\0C:\\videos\\b.mp4\0\0"
            .encode_utf16()
            .collect();
        assert_eq!(wide, expected);
    }

    #[test]
    fn encode_dropfiles_ignores_empty_and_nul_paths() {
        let wide = encode_dropfiles_wide_list(&[
            PathBuf::from(""),
            PathBuf::from("bad\0path.mp4"),
        ]);
        assert!(wide.is_empty());
    }

    #[test]
    fn encode_dropfiles_resolves_relative_paths_to_absolute() {
        let wide = encode_dropfiles_wide_list(&[PathBuf::from("clip.mp4")]);
        assert!(wide.ends_with(&[0, 0]));
        let decoded = String::from_utf16_lossy(&wide[..wide.len() - 2]);
        let path = PathBuf::from(decoded);
        assert!(path.is_absolute());
        assert!(path.ends_with("clip.mp4"));
    }
}
