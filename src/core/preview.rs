use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use async_channel::Receiver;

use crate::core::compress::{EncodePlan, build_trial_ffmpeg_args};
use crate::core::ffmpeg_locator::FfmpegPaths;
use crate::core::gpu::VideoEncoder;
use crate::core::probe::MediaInfo;
use crate::core::trim_detect::TrimRange;
use crate::win32::{ProcessJob, apply_no_window};

pub const TRIAL_MAX_DURATION_SECS: f64 = 3.0;
const PREVIEW_FRAME_MAX_WIDTH: u32 = 960;

#[derive(Debug, Clone)]
pub struct TrialPreviewResult {
    pub before_png: Vec<u8>,
    pub after_png: Vec<u8>,
    pub trial_start_secs: f64,
    pub trial_duration_secs: f64,
    pub trial_bytes: u64,
    pub estimated_final_bytes: u64,
    pub reduction_pct: f64,
    pub elapsed_ms: u64,
}

/// Extract a single PNG frame from `input` at `timestamp_secs` into memory (zero temp files).
pub fn extract_frame_png(
    ffmpeg: &Path,
    input: &Path,
    timestamp_secs: f64,
    target_width: Option<u32>,
) -> Result<Vec<u8>, String> {
    let ts = timestamp_secs.max(0.0);
    let vf = match target_width {
        Some(w) => format!("scale={w}:-2:flags=lanczos"),
        None => format!("scale='min({PREVIEW_FRAME_MAX_WIDTH},iw)':-2:flags=lanczos"),
    };

    let mut cmd = Command::new(ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-ss",
        &format!("{ts:.3}"),
        "-i",
    ])
    .arg(input)
    .args([
        "-frames:v",
        "1",
        "-vf",
        &vf,
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg frame extractor: {e}"))?;
    let _job = ProcessJob::assign_child(&child);
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for frame extractor: {e}"))?;

    if !out.status.success() || out.stdout.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        let detail = err.trim();
        return Err(if detail.is_empty() {
            "Failed to extract preview frame.".into()
        } else {
            format!("Frame extraction failed: {detail}")
        });
    }

    Ok(out.stdout)
}

pub fn extract_frame_png_async(
    ffmpeg: PathBuf,
    input: PathBuf,
    timestamp_secs: f64,
) -> Receiver<Result<Vec<u8>, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let tx_err = tx.clone();
    let spawn_res = std::thread::Builder::new()
        .name("slimvid-frame-grab".into())
        .spawn(move || {
            let res = extract_frame_png(&ffmpeg, &input, timestamp_secs, None);
            let _ = tx.send_blocking(res);
        });
    if let Err(e) = spawn_res {
        let _ = tx_err.send_blocking(Err(format!("Failed starting frame thread: {e}")));
    }
    rx
}

/// Compute the 3-second trial window clamped inside `trim`.
pub fn compute_trial_window(playhead_secs: f64, trim: TrimRange) -> (f64, f64) {
    let trimmed_dur = trim.duration_secs().max(0.1);
    let trial_dur = trimmed_dur.min(TRIAL_MAX_DURATION_SECS);
    let max_start = (trim.end_secs - trial_dur).max(trim.start_secs);
    let start = playhead_secs.clamp(trim.start_secs, max_start);
    (start, trial_dur)
}

/// Extrapolate final output size and reduction percentage from a 3-second trial encode.
pub fn estimate_from_trial(
    trial_bytes: u64,
    trial_duration_secs: f64,
    trimmed_duration_secs: f64,
    original_file_bytes: u64,
) -> (u64, f64) {
    let safe_trial = trial_duration_secs.max(0.1);
    let safe_trimmed = trimmed_duration_secs.max(0.1);
    let est_final = ((trial_bytes as f64) * (safe_trimmed / safe_trial)).round() as u64;
    let reduction_pct = if original_file_bytes > 0 {
        (1.0 - (est_final as f64 / original_file_bytes as f64)) * 100.0
    } else {
        0.0
    };
    (est_final, reduction_pct)
}

struct TempGuard(PathBuf);

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Fast 3-second trial encode from current playhead position + paired Before/After PNG frames.
pub fn run_trial_preview(
    paths: &FfmpegPaths,
    input: &Path,
    info: &MediaInfo,
    playhead_secs: f64,
    trim: TrimRange,
    plan: &EncodePlan,
    encoder: VideoEncoder,
) -> Result<TrialPreviewResult, String> {
    let started = Instant::now();
    let (trial_start, trial_dur) = compute_trial_window(playhead_secs, trim);

    let trial_dir = std::env::temp_dir().join("SlimVid");
    fs::create_dir_all(&trial_dir)
        .map_err(|e| format!("Failed creating trial preview temp dir: {e}"))?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let trial_mp4 = trial_dir.join(format!("trial_{}_{nonce}.mp4", std::process::id()));
    let _cleanup = TempGuard(trial_mp4.clone());

    let args = build_trial_ffmpeg_args(
        input,
        &trial_mp4,
        info,
        trial_start,
        trial_dur,
        plan,
        encoder,
    )?;

    let mut cmd = Command::new(&paths.ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning ffmpeg for 3s trial preview: {e}"))?;
    let _job = ProcessJob::assign_child(&child);
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for 3s trial preview: {e}"))?;

    if !out.status.success() {
        let detail = String::from_utf8_lossy(&out.stderr);
        let msg = detail.trim();
        return Err(if msg.is_empty() {
            "3-second trial compression failed.".into()
        } else {
            format!("3-second trial failed: {msg}")
        });
    }

    let trial_bytes = fs::metadata(&trial_mp4)
        .map_err(|e| format!("Failed reading 3s trial file size: {e}"))?
        .len();
    if trial_bytes == 0 {
        return Err("3-second trial output was empty.".into());
    }

    let sample_offset = (trial_dur * 0.4).min(1.0);
    let display_w = info
        .width
        .map(|w| w.min(PREVIEW_FRAME_MAX_WIDTH))
        .unwrap_or(PREVIEW_FRAME_MAX_WIDTH);
    // Ensure even display width so both frames match pixel-for-pixel in split view even after downscaling.
    let aligned_w = (display_w / 2).max(160) * 2;

    let before_png = extract_frame_png(
        &paths.ffmpeg,
        input,
        trial_start + sample_offset,
        Some(aligned_w),
    )?;
    let after_png = extract_frame_png(
        &paths.ffmpeg,
        &trial_mp4,
        sample_offset,
        Some(aligned_w),
    )?;

    let (estimated_final_bytes, reduction_pct) = estimate_from_trial(
        trial_bytes,
        trial_dur,
        trim.duration_secs(),
        info.file_size_bytes,
    );

    Ok(TrialPreviewResult {
        before_png,
        after_png,
        trial_start_secs: trial_start,
        trial_duration_secs: trial_dur,
        trial_bytes,
        estimated_final_bytes,
        reduction_pct,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

pub fn run_trial_preview_async(
    paths: FfmpegPaths,
    input: PathBuf,
    info: MediaInfo,
    playhead_secs: f64,
    trim: TrimRange,
    plan: EncodePlan,
    encoder: VideoEncoder,
) -> Receiver<Result<TrialPreviewResult, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let tx_err = tx.clone();
    let spawn_res = std::thread::Builder::new()
        .name("slimvid-trial-preview".into())
        .spawn(move || {
            let res =
                run_trial_preview(&paths, &input, &info, playhead_secs, trim, &plan, encoder);
            let _ = tx.send_blocking(res);
        });
    if let Err(e) = spawn_res {
        let _ = tx_err.send_blocking(Err(format!("Failed starting 3s preview thread: {e}")));
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_window_clamps_within_trim_range() {
        let trim = TrimRange {
            start_secs: 1.2,
            end_secs: 5.0,
        };
        assert_eq!(compute_trial_window(0.0, trim), (1.2, 3.0));
        assert_eq!(compute_trial_window(4.5, trim), (2.0, 3.0));
        assert_eq!(compute_trial_window(1.5, trim), (1.5, 3.0));

        // Short clip (< 3s) uses full trimmed duration
        let short = TrimRange {
            start_secs: 0.5,
            end_secs: 2.0,
        };
        assert_eq!(compute_trial_window(1.0, short), (0.5, 1.5));
    }

    #[test]
    fn trial_extrapolation_computes_final_size_and_reduction() {
        // 3s trial = 300 KB -> 12s trimmed video = 1,200 KB vs 4,000 KB original => 70% reduction
        let (est, pct) = estimate_from_trial(300_000, 3.0, 12.0, 4_000_000);
        assert_eq!(est, 1_200_000);
        assert!((pct - 70.0).abs() < 1e-4);
    }

    #[test]
    fn runs_3s_trial_preview_on_generated_sample_if_ffmpeg_installed() {
        let Some(paths) = crate::core::ffmpeg_locator::locate_ffmpeg(None) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("slimvid_trial_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sample = dir.join("sample-demo.mp4");
        crate::core::sample_video::generate_sample_video_at(&paths.ffmpeg, &sample).unwrap();

        let info = crate::core::probe::probe_media(&paths.ffprobe, &sample).unwrap();
        let trim = TrimRange {
            start_secs: 1.2,
            end_secs: 5.0,
        };
        let plan = crate::core::compress::compute_encode_plan(
            &info,
            trim.duration_secs(),
            crate::core::compress::Preset::Blog2MB,
            8.0,
            VideoEncoder::CpuX264,
        )
        .unwrap();

        let res = run_trial_preview(&paths, &sample, &info, 1.5, trim, &plan, VideoEncoder::CpuX264)
            .unwrap();
        assert!(res.before_png.starts_with(b"\x89PNG"));
        assert!(res.after_png.starts_with(b"\x89PNG"));
        assert!(res.trial_bytes > 1000);
        assert!(res.estimated_final_bytes > 1000);
        assert!((res.trial_duration_secs - 3.0).abs() < 0.05);

        let _ = fs::remove_dir_all(&dir);
    }
}
