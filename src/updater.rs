//! Self-contained update checker and SHA-256 verified single-exe self-updater.
//!
//! Designed as a portable template for Rust/GPUI single-exe Windows apps
//! (BoardDesk / WireBench / SlimVid / SlimRec). To reuse in another app,
//! copy this file and adjust only the four app-specific constants below.

use std::cmp::Ordering;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

// ============================================================================
// App-specific update configuration (edit only this block when porting)
// ============================================================================
pub const REPO_OWNER: &str = "dekunocode";
pub const REPO_NAME: &str = "SlimVid";
pub const ASSET_NAME: &str = "slimvid.exe";
pub const FALLBACK_URL: &str = "https://inakabito.net/apps/slimvid/";

// ============================================================================
// Shared protocol & safety constants
// ============================================================================
pub const CHECKSUM_ASSET_NAME: &str = "SHA256SUMS.txt";
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CHECK_INTERVAL_SECS: u64 = 24 * 60 * 60;
pub const CHECK_TIMEOUT_MS: u32 = 3_000;
pub const DOWNLOAD_TIMEOUT_MS: u32 = 60_000;
const MAX_API_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 256 * 1024;
const MAX_BINARY_BYTES: u64 = 256 * 1024 * 1024;
const PROGRESS_EMIT_STEP_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let without_v = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        let without_build = without_v.split('+').next()?;
        let (core, pre) = match without_build.split_once('-') {
            Some((c, p)) => {
                if p.is_empty() || p.split('.').any(|seg| seg.is_empty()) {
                    return None;
                }
                (c, Some(p.to_string()))
            }
            None => (without_build, None),
        };

        let mut parts = core.split('.');
        let major_s = parts.next()?;
        let minor_s = parts.next()?;
        let patch_s = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let parse_num = |s: &str| -> Option<u64> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            s.parse::<u64>().ok()
        };

        Some(Self {
            major: parse_num(major_s)?,
            minor: parse_num(minor_s)?,
            patch: parse_num(patch_s)?,
            pre,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        self.pre.is_some()
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pre {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut a_iter = a.split('.');
    let mut b_iter = b.split('.');
    loop {
        match (a_iter.next(), b_iter.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(sa), Some(sb)) => {
                let a_num = sa.bytes().all(|c| c.is_ascii_digit()).then(|| sa.parse::<u64>().ok()).flatten();
                let b_num = sb.bytes().all(|c| c.is_ascii_digit()).then(|| sb.parse::<u64>().ok()).flatten();
                let ord = match (a_num, b_num) {
                    (Some(na), Some(nb)) => na.cmp(&nb),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => sa.cmp(sb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub fn current_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn should_auto_check(
    auto_check_updates: bool,
    last_update_check_epoch: u64,
    now_epoch: u64,
) -> bool {
    if !auto_check_updates {
        return false;
    }
    if last_update_check_epoch == 0 {
        return true;
    }
    now_epoch.saturating_sub(last_update_check_epoch) >= CHECK_INTERVAL_SECS
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: Option<String>,
    pub checksum_url: Option<String>,
    pub asset_size: Option<u64>,
    pub release_notes: String,
}

impl UpdateInfo {
    pub fn can_self_update(&self) -> bool {
        self.download_url.is_some() && self.checksum_url.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    UpToDate,
    UpdateAvailable(UpdateInfo),
}

#[derive(Debug, Clone)]
pub enum UpdateProgress {
    Downloading { downloaded: u64, total: Option<u64> },
    Verifying,
    Ready(VerifiedUpdate),
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct VerifiedUpdate {
    pub exe_path: PathBuf,
    pub part_path: PathBuf,
    pub old_path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

pub fn latest_release_api_url() -> String {
    format!("https://api.github.com/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest")
}

pub fn parse_release_response(
    json_body: &str,
    current_version: &str,
    asset_name: &str,
    checksum_asset_name: &str,
) -> Result<CheckOutcome, String> {
    let release: GitHubRelease =
        serde_json::from_str(json_body).map_err(|e| format!("Failed to parse release info: {e}"))?;

    if release.draft || release.prerelease {
        return Ok(CheckOutcome::UpToDate);
    }

    let current = SemVer::parse(current_version)
        .ok_or_else(|| format!("Invalid current version string: {current_version}"))?;
    let latest = SemVer::parse(&release.tag_name)
        .ok_or_else(|| format!("Invalid release tag version format: {}", release.tag_name))?;

    if latest.is_prerelease() || latest <= current {
        return Ok(CheckOutcome::UpToDate);
    }

    let find_asset = |wanted: &str| -> Option<&GitHubAsset> {
        release
            .assets
            .iter()
            .find(|a| a.name == wanted)
            .or_else(|| {
                release
                    .assets
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(wanted))
            })
    };

    let binary_asset = find_asset(asset_name).filter(|a| a.browser_download_url.starts_with("https://"));
    let checksum_asset =
        find_asset(checksum_asset_name).filter(|a| a.browser_download_url.starts_with("https://"));

    Ok(CheckOutcome::UpdateAvailable(UpdateInfo {
        version: latest.to_string(),
        download_url: binary_asset.map(|a| a.browser_download_url.clone()),
        checksum_url: checksum_asset.map(|a| a.browser_download_url.clone()),
        asset_size: binary_asset.and_then(|a| (a.size > 0).then_some(a.size)),
        release_notes: release.body,
    }))
}

/// Parses a `SHA256SUMS.txt` payload and extracts the lowercase 64-hex SHA-256 digest for `target_asset`.
pub fn parse_sha256sums(content: &str, target_asset: &str) -> Result<String, String> {
    let cleaned = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let mut found: Option<String> = None;

    for raw_line in cleaned.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(ws_idx) = line.find(|c: char| c.is_ascii_whitespace()) else {
            continue;
        };
        let hash = &line[..ws_idx];
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let mut name = line[ws_idx..].trim();
        if let Some(rest) = name.strip_prefix('*') {
            name = rest.trim();
        }
        if name.is_empty() {
            continue;
        }
        let base_name = name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(name);
        if base_name.eq_ignore_ascii_case(target_asset) {
            let lower = hash.to_ascii_lowercase();
            if let Some(prev) = &found {
                if prev != &lower {
                    return Err(format!(
                        "SHA256SUMS.txt contains conflicting hashes for {target_asset}"
                    ));
                }
            } else {
                found = Some(lower);
            }
        }
    }

    found.ok_or_else(|| {
        format!("No valid SHA-256 entry found for {target_asset} in SHA256SUMS.txt")
    })
}

fn constant_time_eq_ascii(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

pub fn append_file_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os: OsString = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

pub fn old_binary_path(exe_path: &Path) -> PathBuf {
    append_file_suffix(exe_path, ".old")
}

pub fn part_binary_path(exe_path: &Path) -> PathBuf {
    append_file_suffix(exe_path, ".part")
}

/// Removes a leftover `<exe>.old` file next to `exe_path`.
/// Returns `Ok(true)` if deleted, `Ok(false)` if absent, or `Err` on I/O failure.
pub fn cleanup_old_binary_for(exe_path: &Path) -> io::Result<bool> {
    let old_path = old_binary_path(exe_path);
    if !old_path.exists() {
        return Ok(false);
    }
    fs::remove_file(&old_path)?;
    Ok(true)
}

/// Best-effort cleanup of `<current_exe>.old` at startup.
/// If the previous process is still exiting and briefly holds a lock on `.old`,
/// retries a few times on a background thread without blocking UI startup.
pub fn cleanup_old_binary() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    match cleanup_old_binary_for(&exe_path) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            let old_path = old_binary_path(&exe_path);
            let _ = std::thread::Builder::new()
                .name("slimvid-old-cleanup".into())
                .spawn(move || {
                    for delay_ms in [200u64, 500, 1000, 2000] {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                        if !old_path.exists() || fs::remove_file(&old_path).is_ok() {
                            break;
                        }
                    }
                });
        }
        Err(_) => {}
    }
}

/// Verifies `part_path` against `SHA256SUMS.txt`. Deletes `part_path` on any mismatch or parse error.
pub fn verify_part_against_checksums(
    part_path: &Path,
    sums_text: &str,
    asset_name: &str,
) -> Result<(), String> {
    let result = (|| -> Result<(), String> {
        let expected = parse_sha256sums(sums_text, asset_name)?;
        let actual = sha256_file(part_path)?;
        if !constant_time_eq_ascii(&expected, &actual) {
            return Err(format!(
                "SHA-256 checksum mismatch (expected: {}... / actual: {}...)",
                &expected[..12],
                &actual[..12]
            ));
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(part_path);
    }
    result
}

/// Replaces `exe_path` with `part_path`, backing up the running binary to `old_path`.
/// If installing `part_path -> exe_path` fails, rolls back `old_path -> exe_path`.
pub fn swap_executable(exe_path: &Path, part_path: &Path, old_path: &Path) -> Result<(), String> {
    swap_executable_with(exe_path, part_path, old_path, |from, to| fs::rename(from, to))
}

fn swap_executable_with<F>(
    exe_path: &Path,
    part_path: &Path,
    old_path: &Path,
    mut rename_fn: F,
) -> Result<(), String>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    if !part_path.is_file() {
        return Err("Downloaded temporary update file is missing.".into());
    }
    if old_path.exists()
        && let Err(err) = fs::remove_file(old_path)
    {
        let _ = fs::remove_file(part_path);
        return Err(format_fs_permission_error("removing old backup", &err));
    }

    if let Err(err) = rename_fn(exe_path, old_path) {
        let _ = fs::remove_file(part_path);
        return Err(format_fs_permission_error("backing up current executable", &err));
    }

    if let Err(err) = rename_fn(part_path, exe_path) {
        let rollback = fs::rename(old_path, exe_path);
        let _ = fs::remove_file(part_path);
        return match rollback {
            Ok(()) => Err(format!(
                "Failed to install the new executable; restored the previous version: {err}"
            )),
            Err(rb_err) => Err(format!(
                "Failed to install the new executable ({err}), and rollback also failed ({rb_err})."
            )),
        };
    }

    Ok(())
}

fn format_fs_permission_error(action: &str, err: &io::Error) -> String {
    if err.kind() == io::ErrorKind::PermissionDenied {
        format!(
            "No write permission in the installation folder ({action}). Please download manually from the download page."
        )
    } else {
        format!("Failed while {action}: {err}")
    }
}

pub fn launch_updated_executable(exe_path: &Path) -> Result<(), String> {
    Command::new(exe_path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch the updated application: {e}"))
}

/// Checks GitHub Releases `latest` API with a strict 3-second timeout.
pub fn check_latest_release() -> Result<CheckOutcome, String> {
    let url = latest_release_api_url();
    let headers = [
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    match http_get_bytes(&url, &headers, CHECK_TIMEOUT_MS, MAX_API_RESPONSE_BYTES)? {
        HttpBytesResponse::Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|e| format!("API response is not valid UTF-8: {e}"))?;
            parse_release_response(&text, CURRENT_VERSION, ASSET_NAME, CHECKSUM_ASSET_NAME)
        }
        HttpBytesResponse::Status(404) => Ok(CheckOutcome::UpToDate),
        HttpBytesResponse::Status(403) => Err(
            "GitHub API rate limit exceeded. Please try again later or visit the download page."
                .into(),
        ),
        HttpBytesResponse::Status(code) => Err(format!("Failed to fetch update info (HTTP {code})")),
    }
}

/// Downloads the new executable into `<exe>.part` and verifies it against `SHA256SUMS.txt`.
pub fn download_and_verify_update(
    info: &UpdateInfo,
    mut on_progress: impl FnMut(UpdateProgress),
) -> Result<VerifiedUpdate, String> {
    let download_url = info
        .download_url
        .as_deref()
        .ok_or_else(|| "This release does not contain an update binary. Please download it from the download page.".to_string())?;
    let checksum_url = info
        .checksum_url
        .as_deref()
        .ok_or_else(|| "This release does not contain SHA256SUMS.txt. Please download it from the download page.".to_string())?;

    let exe_path = std::env::current_exe()
        .map_err(|e| format!("Failed to determine current executable path: {e}"))?;
    let part_path = part_binary_path(&exe_path);
    let old_path = old_binary_path(&exe_path);

    // Preflight write check before downloading the executable.
    let mut part_file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&part_path)
        .map_err(|e| format_fs_permission_error("creating temporary file", &e))?;

    let dl_result = http_download_to_writer(
        download_url,
        DOWNLOAD_TIMEOUT_MS,
        MAX_BINARY_BYTES,
        &mut part_file,
        |downloaded, total| {
            on_progress(UpdateProgress::Downloading {
                downloaded,
                total: total.or(info.asset_size),
            });
        },
    );

    if let Err(err) = dl_result {
        drop(part_file);
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if let Err(err) = part_file.flush().and_then(|_| part_file.sync_all()) {
        drop(part_file);
        let _ = fs::remove_file(&part_path);
        return Err(format!("Failed to flush temporary update file: {err}"));
    }
    drop(part_file);

    on_progress(UpdateProgress::Verifying);

    let sums_bytes = match http_get_bytes(checksum_url, &[], DOWNLOAD_TIMEOUT_MS, MAX_CHECKSUM_BYTES)
    {
        Ok(HttpBytesResponse::Ok(b)) => b,
        Ok(HttpBytesResponse::Status(code)) => {
            let _ = fs::remove_file(&part_path);
            return Err(format!("Failed to download SHA256SUMS.txt (HTTP {code})"));
        }
        Err(err) => {
            let _ = fs::remove_file(&part_path);
            return Err(format!("Failed to download SHA256SUMS.txt: {err}"));
        }
    };

    let sums_text = match String::from_utf8(sums_bytes) {
        Ok(t) => t,
        Err(e) => {
            let _ = fs::remove_file(&part_path);
            return Err(format!("Failed to decode SHA256SUMS.txt: {e}"));
        }
    };

    verify_part_against_checksums(&part_path, &sums_text, ASSET_NAME)?;

    Ok(VerifiedUpdate {
        exe_path,
        part_path,
        old_path,
    })
}

pub fn open_fallback_url() -> Result<(), String> {
    open_url_in_browser(FALLBACK_URL)
}

pub fn open_url_in_browser(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("Only https:// and http:// URLs can be opened.".into());
    }
    #[cfg(target_os = "windows")]
    {
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: isize,
                lp_operation: *const u16,
                lp_file: *const u16,
                lp_parameters: *const u16,
                lp_directory: *const u16,
                n_show_cmd: i32,
            ) -> isize;
        }
        const SW_SHOWNORMAL: i32 = 1;
        let op = to_wide_null("open");
        let target = to_wide_null(url);
        let res = unsafe {
            ShellExecuteW(
                0,
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if res <= 32 {
            return Err(format!("Failed to open browser (code {res})"));
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        Command::new("xdg-open")
            .arg(url)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed to open browser: {e}"))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedHttpsUrl {
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Only HTTPS URLs are allowed.".to_string())?;
    if rest.is_empty() || rest.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err("URL contains invalid characters.".into());
    }
    let (authority, path_and_query) = match rest.find(['/', '?', '#']) {
        Some(idx) => {
            let tail = &rest[idx..];
            let without_frag = tail.split('#').next().unwrap_or("");
            let path = if without_frag.starts_with('/') {
                without_frag.to_string()
            } else {
                format!("/{without_frag}")
            };
            (&rest[..idx], path)
        }
        None => (rest, "/".to_string()),
    };

    if authority.is_empty() || authority.contains('@') {
        return Err("Invalid URL host.".into());
    }

    let (host, port) = if let Some(colon_idx) = authority.rfind(':') {
        let host_part = &authority[..colon_idx];
        let port_part = &authority[colon_idx + 1..];
        let port = port_part
            .parse::<u16>()
            .map_err(|_| "Invalid URL port number.".to_string())?;
        if port == 0 || host_part.is_empty() {
            return Err("Invalid URL host or port.".into());
        }
        (host_part.to_string(), port)
    } else {
        (authority.to_string(), 443)
    };

    Ok(ParsedHttpsUrl {
        host,
        port,
        path_and_query,
    })
}

enum HttpBytesResponse {
    Ok(Vec<u8>),
    Status(u32),
}

fn user_agent() -> String {
    format!("{REPO_NAME}/{CURRENT_VERSION}")
}

#[cfg(target_os = "windows")]
fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ============================================================================
// Windows native SHA-256 via BCrypt (bcrypt.dll, zero external crates)
// ============================================================================
#[cfg(target_os = "windows")]
pub fn sha256_file(path: &Path) -> Result<String, String> {
    use std::ffi::c_void;
    use std::io::Read;

    type NtStatus = i32;
    type BcryptAlgHandle = *mut c_void;
    type BcryptHashHandle = *mut c_void;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptOpenAlgorithmProvider(
            ph_algorithm: *mut BcryptAlgHandle,
            psz_alg_id: *const u16,
            psz_implementation: *const u16,
            dw_flags: u32,
        ) -> NtStatus;
        fn BCryptCloseAlgorithmProvider(h_algorithm: BcryptAlgHandle, dw_flags: u32) -> NtStatus;
        fn BCryptCreateHash(
            h_algorithm: BcryptAlgHandle,
            ph_hash: *mut BcryptHashHandle,
            pb_hash_object: *mut u8,
            cb_hash_object: u32,
            pb_secret: *const u8,
            cb_secret: u32,
            dw_flags: u32,
        ) -> NtStatus;
        fn BCryptHashData(
            h_hash: BcryptHashHandle,
            pb_input: *const u8,
            cb_input: u32,
            dw_flags: u32,
        ) -> NtStatus;
        fn BCryptFinishHash(
            h_hash: BcryptHashHandle,
            pb_output: *mut u8,
            cb_output: u32,
            dw_flags: u32,
        ) -> NtStatus;
        fn BCryptDestroyHash(h_hash: BcryptHashHandle) -> NtStatus;
    }

    struct AlgGuard(BcryptAlgHandle);
    impl Drop for AlgGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }
    }

    struct HashGuard(BcryptHashHandle);
    impl Drop for HashGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    BCryptDestroyHash(self.0);
                }
            }
        }
    }

    let mut file =
        fs::File::open(path).map_err(|e| format!("Failed to open file for SHA-256 verification: {e}"))?;

    let alg_name = to_wide_null("SHA256");
    let mut alg_handle: BcryptAlgHandle = std::ptr::null_mut();
    let status = unsafe {
        BCryptOpenAlgorithmProvider(&mut alg_handle, alg_name.as_ptr(), std::ptr::null(), 0)
    };
    if status < 0 {
        return Err(format!("Failed to initialize BCrypt SHA-256 provider (0x{:08x})", status as u32));
    }
    let _alg_guard = AlgGuard(alg_handle);

    let mut hash_handle: BcryptHashHandle = std::ptr::null_mut();
    let status = unsafe {
        BCryptCreateHash(
            alg_handle,
            &mut hash_handle,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
            0,
            0,
        )
    };
    if status < 0 {
        return Err(format!("Failed to create BCrypt hash object (0x{:08x})", status as u32));
    }
    let _hash_guard = HashGuard(hash_handle);

    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Failed to read file during SHA-256 calculation: {e}"))?;
        if n == 0 {
            break;
        }
        let status = unsafe { BCryptHashData(hash_handle, buf.as_ptr(), n as u32, 0) };
        if status < 0 {
            return Err(format!("Failed to update BCrypt hash (0x{:08x})", status as u32));
        }
    }

    let mut digest = [0u8; 32];
    let status = unsafe { BCryptFinishHash(hash_handle, digest.as_mut_ptr(), 32, 0) };
    if status < 0 {
        return Err(format!("Failed to finalize BCrypt hash (0x{:08x})", status as u32));
    }

    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

#[cfg(not(target_os = "windows"))]
pub fn sha256_file(_path: &Path) -> Result<String, String> {
    Err("SHA-256 verification is only supported on Windows.".into())
}

// ============================================================================
// Windows native HTTPS client via WinHTTP (winhttp.dll, zero external crates)
// ============================================================================
#[cfg(target_os = "windows")]
mod winhttp {
    use super::*;
    use std::ffi::c_void;

    type Hinternet = *mut c_void;
    type Bool = i32;
    type Dword = u32;
    type Word = u16;

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: Dword = 0;
    const WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY: Dword = 4;
    const WINHTTP_FLAG_SECURE: Dword = 0x0080_0000;
    const WINHTTP_QUERY_CONTENT_LENGTH: Dword = 5;
    const WINHTTP_QUERY_STATUS_CODE: Dword = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: Dword = 0x2000_0000;
    const WINHTTP_OPTION_REDIRECT_POLICY: Dword = 88;
    const WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP: Dword = 1;
    const WINHTTP_ADDREQ_FLAG_ADD: Dword = 0x2000_0000;
    const WINHTTP_ADDREQ_FLAG_REPLACE: Dword = 0x8000_0000;

    #[link(name = "winhttp")]
    unsafe extern "system" {
        fn WinHttpOpen(
            psz_agent_w: *const u16,
            dw_access_type: Dword,
            psz_proxy_w: *const u16,
            psz_proxy_bypass_w: *const u16,
            dw_flags: Dword,
        ) -> Hinternet;
        fn WinHttpCloseHandle(h_internet: Hinternet) -> Bool;
        fn WinHttpSetTimeouts(
            h_internet: Hinternet,
            n_resolve_timeout: i32,
            n_connect_timeout: i32,
            n_send_timeout: i32,
            n_receive_timeout: i32,
        ) -> Bool;
        fn WinHttpSetOption(
            h_internet: Hinternet,
            dw_option: Dword,
            lp_buffer: *const c_void,
            dw_buffer_length: Dword,
        ) -> Bool;
        fn WinHttpConnect(
            h_session: Hinternet,
            pswz_server_name: *const u16,
            n_server_port: Word,
            dw_reserved: Dword,
        ) -> Hinternet;
        fn WinHttpOpenRequest(
            h_connect: Hinternet,
            pwsz_verb: *const u16,
            pwsz_object_name: *const u16,
            pwsz_version: *const u16,
            pwsz_referrer: *const u16,
            ppwsz_accept_types: *const *const u16,
            dw_flags: Dword,
        ) -> Hinternet;
        fn WinHttpAddRequestHeaders(
            h_request: Hinternet,
            lpsz_headers: *const u16,
            dw_headers_length: Dword,
            dw_modifiers: Dword,
        ) -> Bool;
        fn WinHttpSendRequest(
            h_request: Hinternet,
            lpsz_headers: *const u16,
            dw_headers_length: Dword,
            lp_optional: *const c_void,
            dw_optional_length: Dword,
            dw_total_length: Dword,
            dw_context: usize,
        ) -> Bool;
        fn WinHttpReceiveResponse(h_request: Hinternet, lp_reserved: *mut c_void) -> Bool;
        fn WinHttpQueryHeaders(
            h_request: Hinternet,
            dw_info_level: Dword,
            pwsz_name: *const u16,
            lp_buffer: *mut c_void,
            lpdw_buffer_length: *mut Dword,
            lpdw_index: *mut Dword,
        ) -> Bool;
        fn WinHttpReadData(
            h_request: Hinternet,
            lp_buffer: *mut c_void,
            dw_number_of_bytes_to_read: Dword,
            lpdw_number_of_bytes_read: *mut Dword,
        ) -> Bool;
    }

    struct HandleGuard(Hinternet);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    struct OpenRequest {
        _session: HandleGuard,
        _connect: HandleGuard,
        request: HandleGuard,
        status_code: u32,
        content_length: Option<u64>,
    }

    fn open_get_request(
        url: &str,
        extra_headers: &[(&str, &str)],
        timeout_ms: u32,
    ) -> Result<OpenRequest, String> {
        let parsed = parse_https_url(url)?;
        let ua = to_wide_null(&user_agent());

        let mut session_raw = unsafe {
            WinHttpOpen(
                ua.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
        if session_raw.is_null() {
            session_raw = unsafe {
                WinHttpOpen(
                    ua.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                )
            };
        }
        if session_raw.is_null() {
            return Err(format!(
                "Failed to create WinHTTP session: {}",
                io::Error::last_os_error()
            ));
        }
        let session = HandleGuard(session_raw);

        let t = timeout_ms.min(i32::MAX as u32) as i32;
        unsafe {
            WinHttpSetTimeouts(session.0, t, t, t, t);
        }

        let host_w = to_wide_null(&parsed.host);
        let connect_raw = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), parsed.port, 0) };
        if connect_raw.is_null() {
            return Err(format!(
                "Failed to initialize connection: {}",
                io::Error::last_os_error()
            ));
        }
        let connect = HandleGuard(connect_raw);

        let verb_w = to_wide_null("GET");
        let path_w = to_wide_null(&parsed.path_and_query);
        let request_raw = unsafe {
            WinHttpOpenRequest(
                connect.0,
                verb_w.as_ptr(),
                path_w.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            )
        };
        if request_raw.is_null() {
            return Err(format!(
                "Failed to create HTTP request: {}",
                io::Error::last_os_error()
            ));
        }
        let request = HandleGuard(request_raw);

        // Allow HTTPS->HTTPS redirects (e.g. GitHub -> objects.githubusercontent.com)
        // while strictly blocking HTTPS->HTTP downgrades.
        let redirect_policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        unsafe {
            WinHttpSetOption(
                request.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&redirect_policy as *const Dword).cast(),
                std::mem::size_of::<Dword>() as Dword,
            );
            WinHttpSetTimeouts(request.0, t, t, t, t);
        }

        for &(k, v) in extra_headers {
            let line = to_wide_null(&format!("{k}: {v}\r\n"));
            let ok = unsafe {
                WinHttpAddRequestHeaders(
                    request.0,
                    line.as_ptr(),
                    (line.len() - 1) as Dword,
                    WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "Failed to set HTTP request header: {}",
                    io::Error::last_os_error()
                ));
            }
        }

        let sent = unsafe {
            WinHttpSendRequest(
                request.0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                0,
                0,
            )
        };
        if sent == 0 {
            return Err(format!(
                "Failed to connect to server: {}",
                io::Error::last_os_error()
            ));
        }

        let received = unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) };
        if received == 0 {
            return Err(format!(
                "Failed to receive response from server: {}",
                io::Error::last_os_error()
            ));
        }

        let mut status_code: Dword = 0;
        let mut status_len = std::mem::size_of::<Dword>() as Dword;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                std::ptr::null(),
                (&mut status_code as *mut Dword).cast(),
                &mut status_len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(format!(
                "Failed to query HTTP status code: {}",
                io::Error::last_os_error()
            ));
        }

        let mut cl_buf = [0u16; 32];
        let mut cl_bytes = (cl_buf.len() * std::mem::size_of::<u16>()) as Dword;
        let cl_ok = unsafe {
            WinHttpQueryHeaders(
                request.0,
                WINHTTP_QUERY_CONTENT_LENGTH,
                std::ptr::null(),
                cl_buf.as_mut_ptr().cast(),
                &mut cl_bytes,
                std::ptr::null_mut(),
            )
        };
        let content_length = if cl_ok != 0 {
            let len_u16 = (cl_bytes as usize) / std::mem::size_of::<u16>();
            let s = String::from_utf16_lossy(&cl_buf[..len_u16.min(cl_buf.len())]);
            s.trim().trim_end_matches('\0').parse::<u64>().ok()
        } else {
            None
        };

        Ok(OpenRequest {
            _session: session,
            _connect: connect,
            request,
            status_code,
            content_length,
        })
    }

    pub(super) fn get_bytes(
        url: &str,
        extra_headers: &[(&str, &str)],
        timeout_ms: u32,
        max_bytes: usize,
    ) -> Result<HttpBytesResponse, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
        let req = open_get_request(url, extra_headers, timeout_ms)?;
        if req.status_code != 200 {
            return Ok(HttpBytesResponse::Status(req.status_code));
        }
        if let Some(cl) = req.content_length
            && cl > max_bytes as u64
        {
            return Err("Response size exceeds the allowed limit.".into());
        }

        let mut out = Vec::new();
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if Instant::now() > deadline {
                return Err("Timed out while receiving response.".into());
            }
            let mut read: Dword = 0;
            let ok = unsafe {
                WinHttpReadData(
                    req.request.0,
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as Dword,
                    &mut read,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "Failed to read response data: {}",
                    io::Error::last_os_error()
                ));
            }
            if read == 0 {
                break;
            }
            let next_len = out.len().saturating_add(read as usize);
            if next_len > max_bytes {
                return Err("Response size exceeds the allowed limit.".into());
            }
            out.extend_from_slice(&chunk[..read as usize]);
        }
        Ok(HttpBytesResponse::Ok(out))
    }

    pub(super) fn download_to_writer(
        url: &str,
        timeout_ms: u32,
        max_bytes: u64,
        writer: &mut impl Write,
        mut on_progress: impl FnMut(u64, Option<u64>),
    ) -> Result<u64, String> {
        let req = open_get_request(url, &[], timeout_ms)?;
        if req.status_code != 200 {
            return Err(format!(
                "Failed to download update binary (HTTP {})",
                req.status_code
            ));
        }
        if let Some(cl) = req.content_length
            && cl > max_bytes
        {
            return Err("Downloaded file size exceeds the allowed limit.".into());
        }

        let mut total_written: u64 = 0;
        let mut last_reported: u64 = 0;
        let mut chunk = vec![0u8; 64 * 1024];
        on_progress(0, req.content_length);

        loop {
            let mut read: Dword = 0;
            let ok = unsafe {
                WinHttpReadData(
                    req.request.0,
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as Dword,
                    &mut read,
                )
            };
            if ok == 0 {
                return Err(format!(
                    "Connection interrupted during download: {}",
                    io::Error::last_os_error()
                ));
            }
            if read == 0 {
                break;
            }
            total_written = total_written.saturating_add(read as u64);
            if total_written > max_bytes {
                return Err("Downloaded file size exceeds the allowed limit.".into());
            }
            writer
                .write_all(&chunk[..read as usize])
                .map_err(|e| format!("Failed to write temporary update file: {e}"))?;
            if total_written.saturating_sub(last_reported) >= PROGRESS_EMIT_STEP_BYTES {
                last_reported = total_written;
                on_progress(total_written, req.content_length);
            }
        }

        if total_written == 0 {
            return Err("Downloaded file is empty.".into());
        }
        on_progress(total_written, req.content_length);
        Ok(total_written)
    }
}

#[cfg(target_os = "windows")]
fn http_get_bytes(
    url: &str,
    extra_headers: &[(&str, &str)],
    timeout_ms: u32,
    max_bytes: usize,
) -> Result<HttpBytesResponse, String> {
    winhttp::get_bytes(url, extra_headers, timeout_ms, max_bytes)
}

#[cfg(target_os = "windows")]
fn http_download_to_writer(
    url: &str,
    timeout_ms: u32,
    max_bytes: u64,
    writer: &mut impl Write,
    on_progress: impl FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    winhttp::download_to_writer(url, timeout_ms, max_bytes, writer, on_progress)
}

#[cfg(not(target_os = "windows"))]
fn http_get_bytes(
    _url: &str,
    _extra_headers: &[(&str, &str)],
    _timeout_ms: u32,
    _max_bytes: usize,
) -> Result<HttpBytesResponse, String> {
    Err("WinHTTP client is only supported on Windows.".into())
}

#[cfg(not(target_os = "windows"))]
fn http_download_to_writer(
    _url: &str,
    _timeout_ms: u32,
    _max_bytes: u64,
    _writer: &mut impl Write,
    _on_progress: impl FnMut(u64, Option<u64>),
) -> Result<u64, String> {
    Err("WinHTTP client is only supported on Windows.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "slimvid_updater_{label}_{}_{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn semver_parsing_and_comparison_cover_core_and_prerelease() {
        assert_eq!(
            SemVer::parse("v0.2.0").unwrap(),
            SemVer {
                major: 0,
                minor: 2,
                patch: 0,
                pre: None,
            }
        );
        assert_eq!(SemVer::parse("V1.2.3+build.42").unwrap().to_string(), "1.2.3");
        assert!(SemVer::parse("0.2").is_none());
        assert!(SemVer::parse("0.2.0.1").is_none());
        assert!(SemVer::parse("v0.2.x").is_none());
        assert!(SemVer::parse("v1.0.0-").is_none());

        // Ordering checks
        let is_newer = |cur: &str, cand: &str| {
            matches!((SemVer::parse(cur), SemVer::parse(cand)), (Some(a), Some(b)) if b > a)
        };
        assert!(is_newer("0.2.0", "v0.2.1"));
        assert!(is_newer("0.2.0", "0.3.0"));
        assert!(is_newer("0.2.9", "0.10.0"));
        assert!(is_newer("0.9.9", "1.0.0"));
        assert!(!is_newer("0.2.0", "v0.2.0"));
        assert!(!is_newer("0.2.1", "v0.2.0"));
        assert!(!is_newer("1.0.0", "0.9.9"));

        // Pre-release precedence
        assert!(SemVer::parse("1.0.0").unwrap() > SemVer::parse("1.0.0-rc.1").unwrap());
        assert!(SemVer::parse("1.0.0-rc.10").unwrap() > SemVer::parse("1.0.0-rc.2").unwrap());
        assert!(SemVer::parse("1.0.0-beta.1").unwrap() > SemVer::parse("1.0.0-alpha.9").unwrap());
    }

    #[test]
    fn cooldown_enforces_24h_interval_and_auto_flag() {
        let base = 1_700_000_000u64;
        // Disabled: never check.
        assert!(!should_auto_check(false, 0, base));
        assert!(!should_auto_check(false, base - CHECK_INTERVAL_SECS, base));

        // First run (epoch == 0): check immediately.
        assert!(should_auto_check(true, 0, base));

        // Boundary around 24h (86400s).
        assert!(!should_auto_check(true, base, base));
        assert!(!should_auto_check(true, base, base + CHECK_INTERVAL_SECS - 1));
        assert!(should_auto_check(true, base, base + CHECK_INTERVAL_SECS));
        assert!(should_auto_check(true, base, base + CHECK_INTERVAL_SECS + 3600));

        // Clock moved backwards: do not trigger spurious loop.
        assert!(!should_auto_check(true, base + 1000, base));
    }

    #[test]
    fn parse_release_response_excludes_draft_prerelease_and_older() {
        let valid_json = r###"{
            "tag_name": "v0.3.0",
            "draft": false,
            "prerelease": false,
            "html_url": "https://github.com/dekunocode/SlimVid/releases/tag/v0.3.0",
            "body": "## What's New\n- Self updater",
            "assets": [
                {"name": "slimvid.exe", "browser_download_url": "https://github.com/dekunocode/SlimVid/releases/download/v0.3.0/slimvid.exe", "size": 12345678},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/dekunocode/SlimVid/releases/download/v0.3.0/SHA256SUMS.txt", "size": 90}
            ]
        }"###;
        let outcome =
            parse_release_response(valid_json, "0.2.0", ASSET_NAME, CHECKSUM_ASSET_NAME).unwrap();
        let CheckOutcome::UpdateAvailable(info) = outcome else {
            panic!("expected UpdateAvailable");
        };
        assert_eq!(info.version, "0.3.0");
        assert!(info.can_self_update());
        assert_eq!(info.asset_size, Some(12_345_678));

        // Same version -> UpToDate
        assert_eq!(
            parse_release_response(valid_json, "0.3.0", ASSET_NAME, CHECKSUM_ASSET_NAME).unwrap(),
            CheckOutcome::UpToDate
        );

        // Prerelease flag -> excluded
        let pre_json = valid_json.replace("\"prerelease\": false", "\"prerelease\": true");
        assert_eq!(
            parse_release_response(&pre_json, "0.2.0", ASSET_NAME, CHECKSUM_ASSET_NAME).unwrap(),
            CheckOutcome::UpToDate
        );

        // Draft flag -> excluded
        let draft_json = valid_json.replace("\"draft\": false", "\"draft\": true");
        assert_eq!(
            parse_release_response(&draft_json, "0.2.0", ASSET_NAME, CHECKSUM_ASSET_NAME).unwrap(),
            CheckOutcome::UpToDate
        );

        // SemVer prerelease tag even if flag false -> excluded
        let pre_tag_json = valid_json.replace("\"v0.3.0\"", "\"v0.3.0-rc.1\"");
        assert_eq!(
            parse_release_response(&pre_tag_json, "0.2.0", ASSET_NAME, CHECKSUM_ASSET_NAME).unwrap(),
            CheckOutcome::UpToDate
        );

        // Missing SHA256SUMS.txt -> update detected, but self-update disabled (fallback only)
        let no_sums = valid_json.replace("SHA256SUMS.txt", "OTHER.txt");
        let CheckOutcome::UpdateAvailable(partial_info) =
            parse_release_response(&no_sums, "0.2.0", ASSET_NAME, CHECKSUM_ASSET_NAME).unwrap()
        else {
            panic!("expected UpdateAvailable");
        };
        assert!(!partial_info.can_self_update());
        assert!(partial_info.download_url.is_some());
        assert!(partial_info.checksum_url.is_none());
    }

    #[test]
    fn parse_sha256sums_handles_formats_and_rejects_invalid() {
        let h1 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let h2 = "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        let sums = format!(
            "\u{FEFF}# Release checksums\r\n{h1}  other.exe\r\n{h2} *dist/slimvid.exe\r\n"
        );
        assert_eq!(
            parse_sha256sums(&sums, "slimvid.exe").unwrap(),
            h2.to_ascii_lowercase()
        );

        // Missing target asset
        assert!(parse_sha256sums(&sums, "missing.exe").is_err());

        // Short / non-hex digest ignored -> error
        assert!(parse_sha256sums("deadbeef  slimvid.exe\n", "slimvid.exe").is_err());

        // Conflicting duplicate entries rejected
        let conflict = format!("{h1}  slimvid.exe\n{h2}  slimvid.exe\n");
        assert!(parse_sha256sums(&conflict, "slimvid.exe").is_err());
    }

    #[test]
    fn sha256_file_and_verification_reject_mismatch_and_delete_part() {
        let dir = unique_temp_dir("sha256");
        let empty = dir.join("empty.bin");
        fs::write(&empty, b"").unwrap();
        assert_eq!(
            sha256_file(&empty).unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let abc = dir.join("abc.bin");
        fs::write(&abc, b"abc").unwrap();
        let abc_hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(sha256_file(&abc).unwrap(), abc_hash);

        // Valid verification keeps .part file
        let part_ok = dir.join("slimvid.exe.part");
        fs::write(&part_ok, b"abc").unwrap();
        let sums_ok = format!("{abc_hash}  slimvid.exe\n");
        assert!(verify_part_against_checksums(&part_ok, &sums_ok, "slimvid.exe").is_ok());
        assert!(part_ok.exists());

        // Multi-chunk (>64 KiB) deterministic SHA-256 test (100,000 bytes of 'a')
        let big = dir.join("big.bin");
        fs::write(&big, vec![b'a'; 100_000]).unwrap();
        let big_hash = sha256_file(&big).unwrap();
        assert_eq!(big_hash.len(), 64);
        assert_eq!(
            big_hash,
            "6d1cf22d7cc09b085dfc25ee1a1f3ae0265804c607bc2074ad253bcc82fd81ee"
        );

        // Mismatch rejects AND deletes .part file
        let part_bad = dir.join("bad.exe.part");
        fs::write(&part_bad, b"tampered payload").unwrap();
        let err = verify_part_against_checksums(&part_bad, &sums_ok, "slimvid.exe").unwrap_err();
        assert!(err.contains("SHA-256"));
        assert!(!part_bad.exists(), "tampered .part file must be deleted");

        // Missing entry in SHA256SUMS.txt also rejects AND deletes .part file
        let part_missing = dir.join("missing_entry.exe.part");
        fs::write(&part_missing, b"abc").unwrap();
        assert!(verify_part_against_checksums(&part_missing, "deadbeef  other.exe\n", "slimvid.exe").is_err());
        assert!(!part_missing.exists(), ".part file must be deleted when checksum entry is missing");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn swap_executable_succeeds_rolls_back_on_failure_and_cleans_old() {
        let dir = unique_temp_dir("swap");
        let exe = dir.join("slimvid.exe");
        let part = part_binary_path(&exe);
        let old = old_binary_path(&exe);

        // 1) Happy path with pre-existing stale .old
        fs::write(&exe, b"version-1").unwrap();
        fs::write(&part, b"version-2").unwrap();
        fs::write(&old, b"stale-version-0").unwrap();

        swap_executable(&exe, &part, &old).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"version-2");
        assert_eq!(fs::read(&old).unwrap(), b"version-1");
        assert!(!part.exists());

        // Startup cleanup removes .old
        assert!(cleanup_old_binary_for(&exe).unwrap());
        assert!(!old.exists());
        assert!(!cleanup_old_binary_for(&exe).unwrap());

        // Missing .part fails safely without touching existing exe
        assert!(swap_executable(&exe, &part, &old).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"version-2");

        // 2) Failure on 2nd rename rolls back exe from .old and removes .part
        fs::write(&exe, b"version-2").unwrap();
        fs::write(&part, b"version-3").unwrap();
        let mut call_num = 0usize;
        let err = swap_executable_with(&exe, &part, &old, |from, to| {
            call_num += 1;
            if call_num == 1 {
                fs::rename(from, to)
            } else {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "injected failure"))
            }
        })
        .unwrap_err();
        assert!(err.contains("restored"));
        assert_eq!(fs::read(&exe).unwrap(), b"version-2");
        assert!(!old.exists(), ".old should be restored back to exe");
        assert!(!part.exists(), ".part should be cleaned up on rollback");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_https_url_validates_scheme_host_and_port() {
        let p = parse_https_url("https://api.github.com/repos/dekunocode/SlimVid/releases/latest")
            .unwrap();
        assert_eq!(p.host, "api.github.com");
        assert_eq!(p.port, 443);
        assert_eq!(p.path_and_query, "/repos/dekunocode/SlimVid/releases/latest");

        let p2 = parse_https_url("https://example.com:8443/dl?a=1#frag").unwrap();
        assert_eq!(p2.host, "example.com");
        assert_eq!(p2.port, 8443);
        assert_eq!(p2.path_and_query, "/dl?a=1");

        assert!(parse_https_url("http://insecure.example.com/a").is_err());
        assert!(parse_https_url("https://user@host/a").is_err());
        assert!(parse_https_url("https://host:0/a").is_err());
        assert!(open_url_in_browser("javascript:alert(1)").is_err());
    }
}
