use std::fs;
use std::path::{Path, PathBuf};

/// Shortcut display name in Explorer's "Send to" (`%APPDATA%\Microsoft\Windows\SendTo\<APP_NAME>.lnk`).
pub const APP_NAME: &str = "SlimVid";
pub const APP_DESCRIPTION: &str = "SlimVid - Fast Local Video Compressor";

/// Returns `%APPDATA%\Microsoft\Windows\SendTo` (respects `APPDATA` env override for isolated QA).
pub fn default_sendto_dir() -> Result<PathBuf, String> {
    let appdata = std::env::var_os("APPDATA")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| "APPDATA environment variable is not set".to_string())?;
    Ok(PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("SendTo"))
}

/// Returns the `.lnk` shortcut path inside an arbitrary directory.
pub fn shortcut_path_in(dir: &Path) -> PathBuf {
    dir.join(format!("{APP_NAME}.lnk"))
}

/// Checks whether the shortcut exists in the default Windows SendTo folder.
pub fn is_registered() -> bool {
    default_sendto_dir()
        .map(|dir| is_registered_in(&dir))
        .unwrap_or(false)
}

/// Registers the current executable in the default Windows SendTo folder.
pub fn register() -> Result<PathBuf, String> {
    let dir = default_sendto_dir()?;
    register_in(&dir)
}

/// Removes the shortcut from the default Windows SendTo folder.
/// Returns `Ok(true)` if removed, `Ok(false)` if it was not present.
pub fn unregister() -> Result<bool, String> {
    let dir = default_sendto_dir()?;
    unregister_in(&dir)
}

/// Checks whether `<dir>/<APP_NAME>.lnk` exists (test & isolated QA entry point).
pub fn is_registered_in(dir: &Path) -> bool {
    shortcut_path_in(dir).is_file()
}

/// Creates `<dir>/<APP_NAME>.lnk` pointing to `std::env::current_exe()` using
/// Windows COM `IShellLinkW` + `IPersistFile` (zero extra crates).
pub fn register_in(dir: &Path) -> Result<PathBuf, String> {
    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to resolve current executable path: {e}"))?;
    register_target_in(dir, &exe_path)
}

/// Removes `<dir>/<APP_NAME>.lnk` if present. Returns `Ok(true)` if removed, `Ok(false)` if absent.
pub fn unregister_in(dir: &Path) -> Result<bool, String> {
    let lnk = shortcut_path_in(dir);
    if !lnk.exists() {
        return Ok(false);
    }
    fs::remove_file(&lnk)
        .map_err(|e| format!("Failed to remove SendTo shortcut '{}': {e}", lnk.display()))?;
    Ok(true)
}

fn register_target_in(dir: &Path, target_exe: &Path) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| {
        format!(
            "Failed to create SendTo directory '{}': {e}",
            dir.display()
        )
    })?;

    let abs_dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed to resolve current directory: {e}"))?
            .join(dir)
    };
    let lnk_path = shortcut_path_in(&abs_dir);

    #[cfg(target_os = "windows")]
    {
        win_com::create_shortcut(&lnk_path, target_exe, APP_DESCRIPTION)?;
        Ok(lnk_path)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = target_exe;
        Err("Windows SendTo shortcuts are only supported on Windows".to_string())
    }
}

#[cfg(target_os = "windows")]
mod win_com {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    const COINIT_APARTMENTTHREADED: u32 = 0x2;
    const COINIT_DISABLE_OLE1DDE: u32 = 0x4;
    const CLSCTX_INPROC_SERVER: u32 = 0x1;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // {00021401-0000-0000-C000-000000000046}
    const CLSID_SHELL_LINK: Guid = Guid {
        data1: 0x0002_1401,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };

    // {000214F9-0000-0000-C000-000000000046}
    const IID_ISHELL_LINK_W: Guid = Guid {
        data1: 0x0002_14F9,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };

    // {0000010B-0000-0000-C000-000000000046}
    const IID_IPERSIST_FILE: Guid = Guid {
        data1: 0x0000_010B,
        data2: 0x0000,
        data3: 0x0000,
        data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
    };

    #[repr(C)]
    struct IShellLinkWVtbl {
        // IUnknown (0..=2)
        query_interface:
            unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
        add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        // IShellLinkW (3..=20)
        get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32,
        _get_id_list: *const c_void,
        _set_id_list: *const c_void,
        _get_description: *const c_void,
        set_description: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
        _get_working_directory: *const c_void,
        set_working_directory: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
        _get_arguments: *const c_void,
        _set_arguments: *const c_void,
        _get_hotkey: *const c_void,
        _set_hotkey: *const c_void,
        _get_show_cmd: *const c_void,
        _set_show_cmd: *const c_void,
        _get_icon_location: *const c_void,
        set_icon_location: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
        _set_relative_path: *const c_void,
        _resolve: *const c_void,
        set_path: unsafe extern "system" fn(*mut c_void, *const u16) -> i32,
    }

    #[repr(C)]
    struct IPersistFileVtbl {
        // IUnknown (0..=2)
        _query_interface: *const c_void,
        _add_ref: *const c_void,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
        // IPersist (3)
        _get_class_id: *const c_void,
        // IPersistFile (4..=8)
        _is_dirty: *const c_void,
        load: unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
        save: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
        _save_completed: *const c_void,
        _get_cur_file: *const c_void,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(pv_reserved: *mut c_void, dw_co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            p_unk_outer: *mut c_void,
            dw_cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init() -> Result<Self, String> {
            let hr = unsafe {
                CoInitializeEx(
                    std::ptr::null_mut(),
                    COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE,
                )
            };
            if hr >= 0 {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(format!("CoInitializeEx failed (HRESULT 0x{:08X})", hr as u32))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe {
                    CoUninitialize();
                }
            }
        }
    }

    struct ComObject<V> {
        ptr: *mut c_void,
        release_fn: unsafe extern "system" fn(*mut c_void) -> u32,
        _marker: std::marker::PhantomData<*const V>,
    }

    impl<V> ComObject<V> {
        unsafe fn from_raw(
            ptr: *mut c_void,
            release_fn: unsafe extern "system" fn(*mut c_void) -> u32,
        ) -> Self {
            Self {
                ptr,
                release_fn,
                _marker: std::marker::PhantomData,
            }
        }

        unsafe fn vtbl(&self) -> &V {
            unsafe { &**(self.ptr as *const *const V) }
        }
    }

    impl<V> Drop for ComObject<V> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                unsafe {
                    (self.release_fn)(self.ptr);
                }
            }
        }
    }

    fn clean_win32_path_wide(path: &Path) -> Vec<u16> {
        let raw = path.to_string_lossy();
        let cleaned_owned: String;
        let cleaned: &str = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            cleaned_owned = format!(r"\\{unc}");
            &cleaned_owned
        } else {
            raw.strip_prefix(r"\\?\").unwrap_or(&raw)
        };
        std::ffi::OsStr::new(cleaned)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn str_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn check_hr(hr: i32, op: &str) -> Result<(), String> {
        if hr >= 0 {
            Ok(())
        } else {
            Err(format!("{op} failed (HRESULT 0x{:08X})", hr as u32))
        }
    }

    fn create_shell_link() -> Result<ComObject<IShellLinkWVtbl>, String> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_SHELL_LINK,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_ISHELL_LINK_W,
                &mut raw,
            )
        };
        check_hr(hr, "CoCreateInstance(CLSID_ShellLink)")?;
        if raw.is_null() {
            return Err("CoCreateInstance returned null IShellLinkW".to_string());
        }
        let release_fn =
            unsafe { (*(raw as *const *const IShellLinkWVtbl)).as_ref().unwrap().release };
        Ok(unsafe { ComObject::from_raw(raw, release_fn) })
    }

    fn query_persist_file(
        link: &ComObject<IShellLinkWVtbl>,
    ) -> Result<ComObject<IPersistFileVtbl>, String> {
        let mut raw: *mut c_void = std::ptr::null_mut();
        let hr = unsafe { (link.vtbl().query_interface)(link.ptr, &IID_IPERSIST_FILE, &mut raw) };
        check_hr(hr, "IShellLinkW::QueryInterface(IPersistFile)")?;
        if raw.is_null() {
            return Err("QueryInterface returned null IPersistFile".to_string());
        }
        let release_fn =
            unsafe { (*(raw as *const *const IPersistFileVtbl)).as_ref().unwrap().release };
        Ok(unsafe { ComObject::from_raw(raw, release_fn) })
    }

    pub fn create_shortcut(
        lnk_path: &Path,
        target_exe: &Path,
        description: &str,
    ) -> Result<(), String> {
        let _com = ComGuard::init()?;
        let link = create_shell_link()?;

        let target_w = clean_win32_path_wide(target_exe);
        let desc_w = str_wide(description);
        let lnk_w = clean_win32_path_wide(lnk_path);

        unsafe {
            let vtbl = link.vtbl();
            check_hr(
                (vtbl.set_path)(link.ptr, target_w.as_ptr()),
                "IShellLinkW::SetPath",
            )?;
            check_hr(
                (vtbl.set_description)(link.ptr, desc_w.as_ptr()),
                "IShellLinkW::SetDescription",
            )?;
            if let Some(work_dir) = target_exe.parent()
                && !work_dir.as_os_str().is_empty()
            {
                let dir_w = clean_win32_path_wide(work_dir);
                let _ = (vtbl.set_working_directory)(link.ptr, dir_w.as_ptr());
            }
            let _ = (vtbl.set_icon_location)(link.ptr, target_w.as_ptr(), 0);
        }

        let persist = query_persist_file(&link)?;
        unsafe {
            check_hr(
                (persist.vtbl().save)(persist.ptr, lnk_w.as_ptr(), 1),
                "IPersistFile::Save",
            )?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn read_shortcut_target(lnk_path: &Path) -> Result<String, String> {
        const STGM_READ: u32 = 0;
        let _com = ComGuard::init()?;
        let link = create_shell_link()?;
        let persist = query_persist_file(&link)?;
        let lnk_w = clean_win32_path_wide(lnk_path);
        unsafe {
            check_hr(
                (persist.vtbl().load)(persist.ptr, lnk_w.as_ptr(), STGM_READ),
                "IPersistFile::Load",
            )?;
        }
        let mut buf = vec![0u16; 1024];
        unsafe {
            check_hr(
                (link.vtbl().get_path)(
                    link.ptr,
                    buf.as_mut_ptr(),
                    buf.len() as i32,
                    std::ptr::null_mut(),
                    0,
                ),
                "IShellLinkW::GetPath",
            )?;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Ok(String::from_utf16_lossy(&buf[..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_check_and_unregister_in_temp_dir() {
        let dir = std::env::temp_dir().join(format!(
            "slimvid_sendto_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&dir);

        assert!(!is_registered_in(&dir));
        assert!(!unregister_in(&dir).unwrap());

        let created = register_in(&dir).unwrap();
        assert_eq!(created, shortcut_path_in(&dir));
        assert!(is_registered_in(&dir));
        assert!(fs::metadata(&created).unwrap().len() > 64);

        #[cfg(target_os = "windows")]
        {
            let target = win_com::read_shortcut_target(&created).unwrap();
            let expected = std::env::current_exe().unwrap();
            let exp_str = expected.to_string_lossy();
            let exp_clean = exp_str.strip_prefix(r"\\?\").unwrap_or(&exp_str);
            assert!(
                target.eq_ignore_ascii_case(exp_clean),
                "shortcut target mismatch: got '{target}', expected '{exp_clean}'"
            );
        }

        assert!(unregister_in(&dir).unwrap());
        assert!(!is_registered_in(&dir));
        assert!(!unregister_in(&dir).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }
}
