use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use async_channel::Receiver;

pub const FFMPEG_DOWNLOAD_URL: &str =
    "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip";
pub const FFMPEG_SOURCE_LABEL: &str = "gyan.dev — ffmpeg-release-essentials.zip";
const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXTRACTED_BINARY_BYTES: u64 = 512 * 1024 * 1024;

#[cfg(target_os = "windows")]
const FFMPEG_BIN: &str = "ffmpeg.exe";
#[cfg(not(target_os = "windows"))]
const FFMPEG_BIN: &str = "ffmpeg";

#[cfg(target_os = "windows")]
const FFPROBE_BIN: &str = "ffprobe.exe";
#[cfg(not(target_os = "windows"))]
const FFPROBE_BIN: &str = "ffprobe";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FfmpegPaths {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadPhase {
    Downloading,
    Extracting,
}

#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Progress {
        downloaded: u64,
        total: Option<u64>,
        phase: DownloadPhase,
    },
    Completed(FfmpegPaths),
    Cancelled,
    Failed(String),
}

pub fn managed_bin_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".local/share"))
        .unwrap_or_else(|| PathBuf::from("."));

    base.join("SlimVid").join("bin")
}

/// Check a directory (or parent of a selected executable) for both ffmpeg and ffprobe.
pub fn locate_in_dir(path: &Path) -> Option<FfmpegPaths> {
    let dir = if path.is_file() { path.parent()? } else { path };
    let ffmpeg = dir.join(FFMPEG_BIN);
    let ffprobe = dir.join(FFPROBE_BIN);
    if ffmpeg.is_file() && ffprobe.is_file() {
        Some(FfmpegPaths { ffmpeg, ffprobe })
    } else {
        None
    }
}

/// Fast (<50ms, no subprocess) lookup across custom dir, %LOCALAPPDATA%\SlimVid\bin, and PATH.
pub fn locate_ffmpeg(custom_dir: Option<&str>) -> Option<FfmpegPaths> {
    if let Some(dir) = custom_dir.filter(|s| !s.trim().is_empty())
        && let Some(found) = locate_in_dir(Path::new(dir))
    {
        return Some(found);
    }

    if let Some(found) = locate_in_dir(&managed_bin_dir()) {
        return Some(found);
    }

    let path_var = std::env::var_os("PATH")?;
    let mut ffmpeg_found: Option<PathBuf> = None;
    let mut ffprobe_found: Option<PathBuf> = None;

    for dir in std::env::split_paths(&path_var) {
        if ffmpeg_found.is_none() {
            let candidate = dir.join(FFMPEG_BIN);
            if candidate.is_file() {
                ffmpeg_found = Some(candidate);
            }
        }
        if ffprobe_found.is_none() {
            let candidate = dir.join(FFPROBE_BIN);
            if candidate.is_file() {
                ffprobe_found = Some(candidate);
            }
        }
        if ffmpeg_found.is_some() && ffprobe_found.is_some() {
            break;
        }
    }

    match (ffmpeg_found, ffprobe_found) {
        (Some(ffmpeg), Some(ffprobe)) => Some(FfmpegPaths { ffmpeg, ffprobe }),
        _ => None,
    }
}

/// Download FFmpeg essentials ZIP with streaming progress and extract ffmpeg.exe + ffprobe.exe.
pub fn start_ffmpeg_download(cancel: Arc<AtomicBool>) -> Receiver<DownloadEvent> {
    let (tx, rx) = async_channel::unbounded();
    let _ = std::thread::Builder::new()
        .name("slimvid-ffmpeg-dl".into())
        .spawn(move || {
            let bin_dir = managed_bin_dir();
            match download_and_extract(&bin_dir, FFMPEG_DOWNLOAD_URL, &cancel, &tx) {
                Ok(paths) => {
                    let _ = tx.send_blocking(DownloadEvent::Completed(paths));
                }
                Err(DownloadErr::Cancelled) => {
                    let _ = tx.send_blocking(DownloadEvent::Cancelled);
                }
                Err(DownloadErr::Message(msg)) => {
                    let _ = tx.send_blocking(DownloadEvent::Failed(msg));
                }
            }
        });
    rx
}

#[derive(Debug)]
enum DownloadErr {
    Cancelled,
    Message(String),
}

fn download_and_extract(
    bin_dir: &Path,
    url: &str,
    cancel: &AtomicBool,
    tx: &async_channel::Sender<DownloadEvent>,
) -> Result<FfmpegPaths, DownloadErr> {
    fs::create_dir_all(bin_dir)
        .map_err(|e| DownloadErr::Message(format!("Failed to create {}: {e}", bin_dir.display())))?;

    let zip_tmp = bin_dir.join(format!("ffmpeg-download-{}.zip.tmp", std::process::id()));
    let _cleanup_zip = TempFileGuard(zip_tmp.clone());

    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(900)))
        .build();
    let agent: ureq::Agent = config.into();

    let response = agent
        .get(url)
        .header("User-Agent", "SlimVid/0.1")
        .call()
        .map_err(|e| DownloadErr::Message(format!("Download request failed: {e}")))?;

    let total = response.body().content_length();
    if let Some(len) = total
        && len > MAX_DOWNLOAD_BYTES
    {
        return Err(DownloadErr::Message(format!(
            "Download exceeds safety limit ({len} bytes)."
        )));
    }
    let mut reader = response.into_body().into_reader();
    let mut file = File::create(&zip_tmp)
        .map_err(|e| DownloadErr::Message(format!("Failed to create temp ZIP: {e}")))?;

    let mut buf = [0u8; 64 * 1024];
    let mut downloaded: u64 = 0;
    let mut last_emit: Option<Instant> = None;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadErr::Cancelled);
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| DownloadErr::Message(format!("Download interrupted: {e}")))?;
        if n == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(n as u64);
        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err(DownloadErr::Message(
                "Download exceeded maximum allowed archive size.".into(),
            ));
        }
        file.write_all(&buf[..n])
            .map_err(|e| DownloadErr::Message(format!("Failed writing ZIP: {e}")))?;

        if last_emit.is_none_or(|t| t.elapsed() >= Duration::from_millis(60)) {
            let _ = tx.send_blocking(DownloadEvent::Progress {
                downloaded,
                total,
                phase: DownloadPhase::Downloading,
            });
            last_emit = Some(Instant::now());
        }
    }

    file.flush()
        .map_err(|e| DownloadErr::Message(format!("Failed flushing ZIP: {e}")))?;
    drop(file);

    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadErr::Cancelled);
    }

    let _ = tx.send_blocking(DownloadEvent::Progress {
        downloaded,
        total: total.or(Some(downloaded)),
        phase: DownloadPhase::Extracting,
    });

    extract_binaries_from_zip(&zip_tmp, bin_dir, cancel)
}

fn extract_binaries_from_zip(
    zip_path: &Path,
    bin_dir: &Path,
    cancel: &AtomicBool,
) -> Result<FfmpegPaths, DownloadErr> {
    let zip_file = File::open(zip_path)
        .map_err(|e| DownloadErr::Message(format!("Failed opening downloaded ZIP: {e}")))?;
    let mut archive = zip::ZipArchive::new(zip_file)
        .map_err(|e| DownloadErr::Message(format!("Invalid ZIP archive: {e}")))?;

    let pid = std::process::id();
    let ffmpeg_dest = bin_dir.join(FFMPEG_BIN);
    let ffprobe_dest = bin_dir.join(FFPROBE_BIN);
    let ffmpeg_tmp = bin_dir.join(format!("{FFMPEG_BIN}.{pid}.tmp"));
    let ffprobe_tmp = bin_dir.join(format!("{FFPROBE_BIN}.{pid}.tmp"));
    let _ffmpeg_guard = TempFileGuard(ffmpeg_tmp.clone());
    let _ffprobe_guard = TempFileGuard(ffprobe_tmp.clone());

    let mut extracted_ffmpeg = false;
    let mut extracted_ffprobe = false;

    for i in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(DownloadErr::Cancelled);
        }
        let mut entry = archive
            .by_index(i)
            .map_err(|e| DownloadErr::Message(format!("Failed reading ZIP entry: {e}")))?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }

        // Reject Zip Slip / path traversal or absolute paths inside archive.
        let Some(safe_path) = entry.enclosed_name() else {
            continue;
        };
        let Some(file_name) = safe_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };

        let target = if !extracted_ffmpeg && file_name.eq_ignore_ascii_case(FFMPEG_BIN) {
            Some((&ffmpeg_tmp, &mut extracted_ffmpeg))
        } else if !extracted_ffprobe && file_name.eq_ignore_ascii_case(FFPROBE_BIN) {
            Some((&ffprobe_tmp, &mut extracted_ffprobe))
        } else {
            None
        };

        if let Some((tmp_dest, flag)) = target {
            if entry.size() > MAX_EXTRACTED_BINARY_BYTES {
                return Err(DownloadErr::Message(format!(
                    "Archive entry {file_name} exceeds safety size limit."
                )));
            }
            let mut out = File::create(tmp_dest).map_err(|e| {
                DownloadErr::Message(format!("Failed creating {}: {e}", tmp_dest.display()))
            })?;
            let mut buf = [0u8; 64 * 1024];
            let mut written: u64 = 0;
            loop {
                if cancel.load(Ordering::Relaxed) {
                    return Err(DownloadErr::Cancelled);
                }
                let n = entry
                    .read(&mut buf)
                    .map_err(|e| DownloadErr::Message(format!("Extraction read error: {e}")))?;
                if n == 0 {
                    break;
                }
                written = written.saturating_add(n as u64);
                if written > MAX_EXTRACTED_BINARY_BYTES {
                    return Err(DownloadErr::Message(format!(
                        "Extracted {file_name} exceeded safety size limit."
                    )));
                }
                out.write_all(&buf[..n])
                    .map_err(|e| DownloadErr::Message(format!("Extraction write error: {e}")))?;
            }
            out.flush()
                .map_err(|e| DownloadErr::Message(format!("Extraction flush error: {e}")))?;
            if written == 0 {
                return Err(DownloadErr::Message(format!(
                    "Archive entry {file_name} is empty."
                )));
            }
            *flag = true;
        }

        if extracted_ffmpeg && extracted_ffprobe {
            break;
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(DownloadErr::Cancelled);
    }

    if !(extracted_ffmpeg && extracted_ffprobe) {
        return Err(DownloadErr::Message(
            "Downloaded archive did not contain both ffmpeg.exe and ffprobe.exe.".into(),
        ));
    }

    // Commit both staged binaries only after both extracted cleanly.
    replace_file(&ffmpeg_tmp, &ffmpeg_dest)?;
    if let Err(e) = replace_file(&ffprobe_tmp, &ffprobe_dest) {
        let _ = fs::remove_file(&ffmpeg_dest);
        return Err(e);
    }

    Ok(FfmpegPaths {
        ffmpeg: ffmpeg_dest,
        ffprobe: ffprobe_dest,
    })
}

fn replace_file(src: &Path, dest: &Path) -> Result<(), DownloadErr> {
    fs::rename(src, dest).or_else(|_| {
        let _ = fs::remove_file(dest);
        fs::rename(src, dest).map_err(|e| {
            DownloadErr::Message(format!("Failed installing {}: {e}", dest.display()))
        })
    })
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_in_dir_requires_both_binaries() {
        let dir = std::env::temp_dir().join(format!("slimvid_loc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join(FFMPEG_BIN), b"fake").unwrap();
        assert!(locate_in_dir(&dir).is_none());

        fs::write(dir.join(FFPROBE_BIN), b"fake").unwrap();
        let found = locate_in_dir(&dir).unwrap();
        assert_eq!(found.ffmpeg, dir.join(FFMPEG_BIN));
        assert_eq!(found.ffprobe, dir.join(FFPROBE_BIN));

        // Selecting ffmpeg.exe directly should resolve its parent dir.
        let via_file = locate_in_dir(&dir.join(FFMPEG_BIN)).unwrap();
        assert_eq!(via_file, found);

        let _ = fs::remove_dir_all(&dir);
    }

    fn write_test_zip(zip_path: &Path, entries: &[(&str, &[u8])]) {
        use zip::write::SimpleFileOptions;
        let file = File::create(zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, data) in entries {
            writer.start_file(*name, SimpleFileOptions::default()).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn zip_extract_rejects_traversal_and_keeps_bin_dir_clean_on_partial_archive() {
        let dir = std::env::temp_dir().join(format!("slimvid_zip_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bin_dir = dir.join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let cancel = AtomicBool::new(false);

        // 1. Archive with Zip Slip traversal entries and no safe binaries must fail cleanly.
        let bad_zip = dir.join("traversal.zip");
        write_test_zip(
            &bad_zip,
            &[
                (&format!("../{FFMPEG_BIN}"), b"evil-ffmpeg"),
                (&format!("../../{FFPROBE_BIN}"), b"evil-ffprobe"),
            ],
        );
        assert!(extract_binaries_from_zip(&bad_zip, &bin_dir, &cancel).is_err());
        assert!(!bin_dir.join(FFMPEG_BIN).exists());
        assert!(!dir.join(FFMPEG_BIN).exists());

        // 2. Partial archive (only ffmpeg, missing ffprobe) must NOT leave orphan ffmpeg in bin_dir.
        let partial_zip = dir.join("partial.zip");
        write_test_zip(
            &partial_zip,
            &[(&format!("ffmpeg-7.1/bin/{FFMPEG_BIN}"), b"real-ffmpeg")],
        );
        assert!(extract_binaries_from_zip(&partial_zip, &bin_dir, &cancel).is_err());
        assert!(!bin_dir.join(FFMPEG_BIN).exists());
        assert!(!bin_dir.join(FFPROBE_BIN).exists());

        // 3. Valid archive extracts both binaries and leaves no .tmp files.
        let good_zip = dir.join("good.zip");
        write_test_zip(
            &good_zip,
            &[
                (&format!("../{FFMPEG_BIN}"), b"evil-ignored"),
                (&format!("ffmpeg-7.1/bin/{FFMPEG_BIN}"), b"good-ffmpeg"),
                (&format!("ffmpeg-7.1/bin/{FFPROBE_BIN}"), b"good-ffprobe"),
            ],
        );
        let paths = extract_binaries_from_zip(&good_zip, &bin_dir, &cancel).unwrap();
        assert_eq!(fs::read(&paths.ffmpeg).unwrap(), b"good-ffmpeg");
        assert_eq!(fs::read(&paths.ffprobe).unwrap(), b"good-ffprobe");
        let entries: Vec<_> = fs::read_dir(&bin_dir).unwrap().collect();
        assert_eq!(entries.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }
}
