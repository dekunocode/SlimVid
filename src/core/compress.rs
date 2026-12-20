use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use serde::{Deserialize, Serialize};

use crate::core::ffmpeg_locator::FfmpegPaths;
use crate::core::gpu::VideoEncoder;
use crate::core::probe::{MediaInfo, probe_media};
use crate::win32::apply_no_window;

/// 9% bitrate headroom for 1-pass GPU rate-control accuracy & MP4 container overhead.
pub const TARGET_SIZE_SAFETY_MARGIN: f64 = 0.09;
pub const FALLBACK_AUDIO_BITRATE_BPS: u64 = 128_000;
pub const MIN_VIDEO_BITRATE_KBPS: u32 = 150;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Preset {
    #[default]
    #[serde(rename = "balanced")]
    Balanced,
    #[serde(rename = "under_10mb")]
    Under10MB,
    #[serde(rename = "under_25mb")]
    Under25MB,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Self::Balanced, Self::Under10MB, Self::Under25MB];

    pub fn label(self) -> &'static str {
        match self {
            Self::Balanced => "Balanced",
            Self::Under10MB => "<= 10 MB",
            Self::Under25MB => "<= 25 MB",
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Balanced => "High visual quality",
            Self::Under10MB => "Discord / chat safe",
            Self::Under25MB => "Email / web upload",
        }
    }

    pub fn target_bytes(self) -> Option<u64> {
        match self {
            Self::Balanced => None,
            Self::Under10MB => Some(10_000_000),
            Self::Under25MB => Some(25_000_000),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioStrategy {
    None,
    Copy,
    TranscodeAac128k,
}

/// Copy audio ONLY when ffprobe reports AAC or MP3; otherwise transcode to AAC 128k so
/// MKV/WebM/Opus/PCM/FLAC inputs never fail inside an MP4 container.
pub fn choose_audio_strategy(info: &MediaInfo) -> AudioStrategy {
    if !info.has_audio {
        return AudioStrategy::None;
    }
    let codec = info
        .audio_codec
        .as_deref()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if matches!(codec.as_str(), "aac" | "mp3") {
        AudioStrategy::Copy
    } else {
        AudioStrategy::TranscodeAac128k
    }
}

pub fn estimated_audio_bitrate_bps(info: &MediaInfo, strategy: AudioStrategy) -> u64 {
    match strategy {
        AudioStrategy::None => 0,
        AudioStrategy::Copy => info.audio_bitrate_bps.unwrap_or(FALLBACK_AUDIO_BITRATE_BPS),
        AudioStrategy::TranscodeAac128k => FALLBACK_AUDIO_BITRATE_BPS,
    }
}

/// Calculate target video bitrate in kbps with safety margin subtracted for container/VBR overhead.
pub fn calculate_target_video_bitrate_kbps(
    target_bytes: u64,
    duration_secs: f64,
    audio_bitrate_bps: u64,
) -> Result<u32, String> {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err("Invalid media duration for bitrate calculation.".into());
    }
    let usable_bytes = (target_bytes as f64) * (1.0 - TARGET_SIZE_SAFETY_MARGIN);
    let total_bps = (usable_bytes * 8.0) / duration_secs;
    let video_bps = (total_bps - audio_bitrate_bps as f64).max(0.0);
    let kbps = (video_bps / 1000.0).floor() as u32;
    Ok(kbps.max(MIN_VIDEO_BITRATE_KBPS))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProgressSnapshot {
    pub fraction: f32,
    pub speed_x: Option<f64>,
    pub eta_secs: Option<f64>,
}

/// Stateful line-by-line parser for `ffmpeg -progress pipe:1 -nostats`.
#[derive(Debug, Default)]
pub struct ProgressParser {
    duration_us: f64,
    out_time_us: Option<i64>,
    speed_x: Option<f64>,
}

impl ProgressParser {
    pub fn new(duration_secs: f64) -> Self {
        Self {
            duration_us: (duration_secs.max(0.001)) * 1_000_000.0,
            out_time_us: None,
            speed_x: None,
        }
    }

    /// Feed a single line from `-progress pipe:1`. Returns `Some(ProgressSnapshot)` when a block
    /// completes (`progress=continue` or `progress=end`).
    pub fn parse_line(&mut self, line: &str) -> Option<ProgressSnapshot> {
        let (key, val) = line.trim().split_once('=')?;
        let val = val.trim();

        match key {
            "out_time_us" => {
                if let Ok(us) = val.parse::<i64>()
                    && us >= 0
                {
                    self.out_time_us = Some(us);
                }
            }
            "out_time_ms" => {
                // FFmpeg writes microseconds into out_time_ms too; use only as fallback.
                if self.out_time_us.is_none()
                    && let Ok(us) = val.parse::<i64>()
                    && us >= 0
                {
                    self.out_time_us = Some(us);
                }
            }
            "speed" => {
                let cleaned = val.trim_end_matches('x').trim();
                if let Ok(spd) = cleaned.parse::<f64>()
                    && spd.is_finite()
                    && spd > 0.0
                {
                    self.speed_x = Some(spd);
                }
            }
            "progress" => {
                let done = val == "end";
                let fraction = if done {
                    1.0
                } else {
                    let us = self.out_time_us.unwrap_or(0) as f64;
                    (us / self.duration_us).clamp(0.0, 0.999) as f32
                };
                let eta_secs = if done {
                    Some(0.0)
                } else {
                    self.speed_x.map(|spd| {
                        let processed_us = self.out_time_us.unwrap_or(0) as f64;
                        let remaining_secs = ((self.duration_us - processed_us).max(0.0)) / 1_000_000.0;
                        remaining_secs / spd
                    })
                };
                return Some(ProgressSnapshot {
                    fraction,
                    speed_x: self.speed_x,
                    eta_secs,
                });
            }
            _ => {}
        }
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FinalizeResult {
    Saved {
        output_path: PathBuf,
        original_size: u64,
        output_size: u64,
    },
    Overshoot {
        original_size: u64,
        output_size: u64,
    },
}

/// Choose `<stem>_compressed.mp4` without overwriting existing files (`_compressed_2.mp4`, etc.).
pub fn unique_output_path(input: &Path) -> PathBuf {
    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("video");

    let first = parent.join(format!("{stem}_compressed.mp4"));
    if !first.exists() {
        return first;
    }
    for n in 2..=9999u32 {
        let candidate = parent.join(format!("{stem}_compressed_{n}.mp4"));
        if !candidate.exists() {
            return candidate;
        }
    }
    parent.join(format!("{stem}_compressed_{}.mp4", std::process::id()))
}

/// Discard temp file if output is not smaller than original; otherwise atomically rename to output.
pub fn finalize_output(
    temp_path: &Path,
    input: &Path,
    original_size: u64,
) -> Result<FinalizeResult, String> {
    let output_size = fs::metadata(temp_path)
        .map_err(|e| format!("Failed reading compressed file size: {e}"))?
        .len();

    if output_size >= original_size && original_size > 0 {
        let _ = fs::remove_file(temp_path);
        return Ok(FinalizeResult::Overshoot {
            original_size,
            output_size,
        });
    }

    let output_path = unique_output_path(input);
    fs::rename(temp_path, &output_path)
        .map_err(|e| format!("Failed saving output to {}: {e}", output_path.display()))?;

    Ok(FinalizeResult::Saved {
        output_path,
        original_size,
        output_size,
    })
}

pub fn build_ffmpeg_args(
    input: &Path,
    temp_output: &Path,
    info: &MediaInfo,
    preset: Preset,
    encoder: VideoEncoder,
) -> Result<Vec<OsString>, String> {
    let audio_strategy = choose_audio_strategy(info);
    let mut args: Vec<OsString> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-i".into(),
        input.as_os_str().to_os_string(),
        "-map".into(),
        "0:v:0".into(),
    ];

    if info.has_audio {
        args.push("-map".into());
        args.push("0:a:0?".into());
    }

    // Video encoder & rate control
    match preset.target_bytes() {
        None => match encoder {
            VideoEncoder::Nvenc => args.extend([
                "-c:v".into(),
                "h264_nvenc".into(),
                "-preset".into(),
                "p5".into(),
                "-rc".into(),
                "vbr".into(),
                "-cq".into(),
                "26".into(),
                "-b:v".into(),
                "0".into(),
            ]),
            VideoEncoder::Qsv => args.extend([
                "-c:v".into(),
                "h264_qsv".into(),
                "-global_quality".into(),
                "26".into(),
            ]),
            VideoEncoder::Amf => args.extend([
                "-c:v".into(),
                "h264_amf".into(),
                "-quality".into(),
                "balanced".into(),
                "-rc".into(),
                "cqp".into(),
                "-qp_i".into(),
                "26".into(),
                "-qp_p".into(),
                "26".into(),
            ]),
            VideoEncoder::CpuX264 => args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "fast".into(),
                "-crf".into(),
                "24".into(),
            ]),
        },
        Some(target_bytes) => {
            let audio_bps = estimated_audio_bitrate_bps(info, audio_strategy);
            let kbps = calculate_target_video_bitrate_kbps(target_bytes, info.duration_secs, audio_bps)?;
            let maxrate_k = ((kbps as f64) * 1.25).ceil() as u32;
            let bufsize_k = kbps.saturating_mul(2);

            args.push("-c:v".into());
            args.push(encoder.ffmpeg_name().into());
            match encoder {
                VideoEncoder::Nvenc => args.extend([
                    "-preset".into(),
                    "p5".into(),
                    "-rc".into(),
                    "vbr".into(),
                ]),
                VideoEncoder::Qsv => {}
                VideoEncoder::Amf => args.extend(["-quality".into(), "balanced".into()]),
                VideoEncoder::CpuX264 => args.extend(["-preset".into(), "fast".into()]),
            }
            args.extend([
                "-b:v".into(),
                format!("{kbps}k").into(),
                "-maxrate".into(),
                format!("{maxrate_k}k").into(),
                "-bufsize".into(),
                format!("{bufsize_k}k").into(),
            ]);
        }
    }

    // Ensure even dimensions for yuv420p H.264 compatibility when needed.
    if info.width.is_some_and(|w| w % 2 != 0) || info.height.is_some_and(|h| h % 2 != 0) {
        args.push("-vf".into());
        args.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into());
    }

    // Universal playback compatibility & VFR-safe timestamps
    args.extend([
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-fps_mode".into(),
        "passthrough".into(),
        "-movflags".into(),
        "+faststart".into(),
    ]);

    // Audio handling
    match audio_strategy {
        AudioStrategy::None => args.push("-an".into()),
        AudioStrategy::Copy => args.extend(["-c:a".into(), "copy".into()]),
        AudioStrategy::TranscodeAac128k => {
            args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "128k".into()])
        }
    }

    args.extend([
        "-progress".into(),
        "pipe:1".into(),
        "-nostats".into(),
        temp_output.as_os_str().to_os_string(),
    ]);

    Ok(args)
}

pub fn is_supported_video_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp4"
            | "mov"
            | "mkv"
            | "webm"
            | "avi"
            | "m4v"
            | "wmv"
            | "flv"
            | "ts"
            | "mts"
            | "m2ts"
            | "mpg"
            | "mpeg"
            | "3gp"
            | "ogv"
    )
}

#[derive(Debug, Clone)]
pub enum CompressEvent {
    Probed {
        original_size: u64,
        duration_secs: f64,
    },
    Progress(ProgressSnapshot),
    Done {
        output_path: PathBuf,
        original_size: u64,
        output_size: u64,
        elapsed_secs: f64,
    },
    Overshoot {
        original_size: u64,
        output_size: u64,
    },
    Cancelled,
    Failed(String),
}

pub fn start_compression(
    paths: FfmpegPaths,
    input: PathBuf,
    preset: Preset,
    encoder: VideoEncoder,
    cancel: Arc<AtomicBool>,
) -> Receiver<CompressEvent> {
    let (tx, rx) = async_channel::unbounded();
    let _ = std::thread::Builder::new()
        .name("slimvid-compress".into())
        .spawn(move || {
            run_compression_job(paths, input, preset, encoder, cancel, tx);
        });
    rx
}

fn run_compression_job(
    paths: FfmpegPaths,
    input: PathBuf,
    preset: Preset,
    encoder: VideoEncoder,
    cancel: Arc<AtomicBool>,
    tx: async_channel::Sender<CompressEvent>,
) {
    let started = Instant::now();
    if cancel.load(Ordering::Relaxed) {
        let _ = tx.send_blocking(CompressEvent::Cancelled);
        return;
    }

    let info = match probe_media(&paths.ffprobe, &input) {
        Ok(info) => info,
        Err(err) => {
            let _ = tx.send_blocking(CompressEvent::Failed(err));
            return;
        }
    };

    let _ = tx.send_blocking(CompressEvent::Probed {
        original_size: info.file_size_bytes,
        duration_secs: info.duration_secs,
    });

    if cancel.load(Ordering::Relaxed) {
        let _ = tx.send_blocking(CompressEvent::Cancelled);
        return;
    }

    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("video");
    let nonce = started.elapsed().as_nanos();
    let temp_output = parent.join(format!(".{stem}_slimvid_tmp_{}_{nonce}.mp4", std::process::id()));

    let args = match build_ffmpeg_args(&input, &temp_output, &info, preset, encoder) {
        Ok(a) => a,
        Err(err) => {
            let _ = tx.send_blocking(CompressEvent::Failed(err));
            return;
        }
    };

    let mut cmd = Command::new(&paths.ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.send_blocking(CompressEvent::Failed(format!("Failed to launch ffmpeg: {e}")));
            return;
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // Drain stderr concurrently so ffmpeg never stalls on a full pipe.
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut err) = stderr {
            let _ = err.read_to_string(&mut buf);
        }
        buf
    });

    let child_arc: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
    let finished = Arc::new(AtomicBool::new(false));

    // Watchdog kills ffmpeg immediately when the user cancels.
    let watchdog_child = Arc::clone(&child_arc);
    let watchdog_cancel = Arc::clone(&cancel);
    let watchdog_done = Arc::clone(&finished);
    let watchdog = std::thread::spawn(move || {
        while !watchdog_done.load(Ordering::Relaxed) {
            if watchdog_cancel.load(Ordering::Relaxed) {
                if let Ok(mut guard) = watchdog_child.lock()
                    && let Some(ref mut c) = *guard
                {
                    let _ = c.kill();
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });

    if let Some(out) = stdout {
        let mut parser = ProgressParser::new(info.duration_secs);
        let reader = BufReader::new(out);
        for line in reader.lines().map_while(Result::ok) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            if let Some(snap) = parser.parse_line(&line) {
                let _ = tx.send_blocking(CompressEvent::Progress(snap));
            }
        }
    }

    finished.store(true, Ordering::Relaxed);
    let _ = watchdog.join();

    let status = child_arc
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .and_then(|mut c| c.wait().ok());
    let stderr_text = stderr_handle.join().unwrap_or_default();

    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(&temp_output);
        let _ = tx.send_blocking(CompressEvent::Cancelled);
        return;
    }

    let ok = status.is_some_and(|s| s.success());
    if !ok {
        let _ = fs::remove_file(&temp_output);
        let detail = stderr_text.trim();
        let msg = if detail.is_empty() {
            "FFmpeg compression failed.".into()
        } else {
            format!("FFmpeg failed: {detail}")
        };
        let _ = tx.send_blocking(CompressEvent::Failed(msg));
        return;
    }

    match finalize_output(&temp_output, &input, info.file_size_bytes) {
        Ok(FinalizeResult::Saved {
            output_path,
            original_size,
            output_size,
        }) => {
            let _ = tx.send_blocking(CompressEvent::Done {
                output_path,
                original_size,
                output_size,
                elapsed_secs: started.elapsed().as_secs_f64(),
            });
        }
        Ok(FinalizeResult::Overshoot {
            original_size,
            output_size,
        }) => {
            let _ = tx.send_blocking(CompressEvent::Overshoot {
                original_size,
                output_size,
            });
        }
        Err(err) => {
            let _ = fs::remove_file(&temp_output);
            let _ = tx.send_blocking(CompressEvent::Failed(err));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_info(audio_codec: Option<&str>, has_audio: bool) -> MediaInfo {
        MediaInfo {
            duration_secs: 60.0,
            file_size_bytes: 50_000_000,
            video_codec: Some("h264".into()),
            width: Some(1920),
            height: Some(1080),
            audio_codec: audio_codec.map(str::to_string),
            audio_bitrate_bps: Some(128_000),
            has_audio,
        }
    }

    #[test]
    fn bitrate_calculation_applies_safety_margin_and_floor() {
        // 10 MB over 60s with 9% safety margin => 9,100,000 bytes * 8 / 60 = 1,213,333 bps
        // minus 128,000 bps audio = 1,085,333 bps => 1085 kbps
        let kbps = calculate_target_video_bitrate_kbps(10_000_000, 60.0, 128_000).unwrap();
        assert_eq!(kbps, 1085);

        // Very long video clamps to MIN_VIDEO_BITRATE_KBPS instead of going negative/zero
        let floor = calculate_target_video_bitrate_kbps(10_000_000, 3600.0, 128_000).unwrap();
        assert_eq!(floor, MIN_VIDEO_BITRATE_KBPS);

        // Zero duration fails cleanly
        assert!(calculate_target_video_bitrate_kbps(10_000_000, 0.0, 128_000).is_err());
    }

    #[test]
    fn audio_fallback_copies_only_aac_and_mp3() {
        assert_eq!(
            choose_audio_strategy(&sample_info(Some("aac"), true)),
            AudioStrategy::Copy
        );
        assert_eq!(
            choose_audio_strategy(&sample_info(Some("MP3"), true)),
            AudioStrategy::Copy
        );
        assert_eq!(
            choose_audio_strategy(&sample_info(Some("opus"), true)),
            AudioStrategy::TranscodeAac128k
        );
        assert_eq!(
            choose_audio_strategy(&sample_info(Some("pcm_s16le"), true)),
            AudioStrategy::TranscodeAac128k
        );
        assert_eq!(
            choose_audio_strategy(&sample_info(None, false)),
            AudioStrategy::None
        );
    }

    #[test]
    fn progress_parser_computes_fraction_speed_and_eta() {
        let mut parser = ProgressParser::new(20.0);
        assert!(parser.parse_line("frame=150").is_none());
        assert!(parser.parse_line("out_time_us=10000000").is_none());
        assert!(parser.parse_line("speed=2.50x").is_none());

        let snap = parser.parse_line("progress=continue").unwrap();
        assert!((snap.fraction - 0.5).abs() < 1e-4);
        assert!((snap.speed_x.unwrap() - 2.5).abs() < 1e-6);
        assert!((snap.eta_secs.unwrap() - 4.0).abs() < 1e-4);

        // N/A lines should not corrupt previous valid values
        assert!(parser.parse_line("out_time_us=N/A").is_none());
        let done = parser.parse_line("progress=end").unwrap();
        assert!((done.fraction - 1.0).abs() < 1e-6);
        assert_eq!(done.eta_secs, Some(0.0));
    }

    #[test]
    fn overshoot_deletes_temp_and_unique_naming_avoids_overwrite() {
        let dir = std::env::temp_dir().join(format!("slimvid_fin_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let input = dir.join("clip.mov");
        fs::write(&input, vec![0u8; 1000]).unwrap();

        // Case 1: output >= original => temp deleted, Overshoot returned
        let tmp1 = dir.join(".tmp1.mp4");
        fs::write(&tmp1, vec![1u8; 1200]).unwrap();
        let res1 = finalize_output(&tmp1, &input, 1000).unwrap();
        assert_eq!(
            res1,
            FinalizeResult::Overshoot {
                original_size: 1000,
                output_size: 1200
            }
        );
        assert!(!tmp1.exists());

        // Case 2: smaller output => saved to clip_compressed.mp4
        let tmp2 = dir.join(".tmp2.mp4");
        fs::write(&tmp2, vec![2u8; 400]).unwrap();
        let res2 = finalize_output(&tmp2, &input, 1000).unwrap();
        assert_eq!(
            res2,
            FinalizeResult::Saved {
                output_path: dir.join("clip_compressed.mp4"),
                original_size: 1000,
                output_size: 400,
            }
        );
        assert!(dir.join("clip_compressed.mp4").exists());

        // Case 3: second run avoids overwrite => clip_compressed_2.mp4
        let tmp3 = dir.join(".tmp3.mp4");
        fs::write(&tmp3, vec![3u8; 350]).unwrap();
        let res3 = finalize_output(&tmp3, &input, 1000).unwrap();
        assert_eq!(
            res3,
            FinalizeResult::Saved {
                output_path: dir.join("clip_compressed_2.mp4"),
                original_size: 1000,
                output_size: 350,
            }
        );
        assert!(dir.join("clip_compressed_2.mp4").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_args_includes_compatibility_and_odd_dimension_fix() {
        let mut info = sample_info(Some("opus"), true);
        info.width = Some(1919);
        info.height = Some(1080);
        let args: Vec<String> = build_ffmpeg_args(
            Path::new("in.webm"),
            Path::new("tmp.mp4"),
            &info,
            Preset::Under10MB,
            VideoEncoder::Nvenc,
        )
        .unwrap()
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();

        assert!(args.contains(&"h264_nvenc".to_string()));
        assert!(args.contains(&"yuv420p".to_string()));
        assert!(args.contains(&"+faststart".to_string()));
        assert!(args.contains(&"passthrough".to_string()));
        assert!(args.contains(&"scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string()));
        assert!(args.contains(&"aac".to_string()));
        assert!(args.contains(&"128k".to_string()));
    }

    #[test]
    fn e2e_smoke_test_with_local_ffmpeg_if_installed() {
        let Some(paths) = crate::core::ffmpeg_locator::locate_ffmpeg(None) else {
            return;
        };

        let dir = std::env::temp_dir().join(format!("slimvid_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Synthesize a 2s 640x360 noisy clip with PCM audio in MKV so it is large and exercises
        // both video compression and non-AAC/MP3 audio fallback -> AAC 128k.
        let src = dir.join("sample_input.mkv");
        let mut gen_cmd = Command::new(&paths.ffmpeg);
        apply_no_window(&mut gen_cmd);
        let gen_ok = gen_cmd
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=2:size=640x360:rate=30",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "libx264",
                "-crf",
                "0",
                "-preset",
                "ultrafast",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&src)
            .status()
            .expect("spawn ffmpeg for synthetic sample")
            .success();
        assert!(gen_ok, "failed generating synthetic test clip");

        let encoder = crate::core::gpu::detect_best_encoder(&paths.ffmpeg);
        let cancel = Arc::new(AtomicBool::new(false));
        let rx = start_compression(paths.clone(), src.clone(), Preset::Balanced, encoder, cancel);

        let mut saw_probed = false;
        let mut saw_progress = false;
        let mut final_output: Option<(PathBuf, u64, u64)> = None;

        while let Ok(ev) = rx.recv_blocking() {
            match ev {
                CompressEvent::Probed { .. } => saw_probed = true,
                CompressEvent::Progress(p) => {
                    assert!((0.0..=1.0).contains(&p.fraction));
                    saw_progress = true;
                }
                CompressEvent::Done {
                    output_path,
                    original_size,
                    output_size,
                    ..
                } => {
                    final_output = Some((output_path, original_size, output_size));
                    break;
                }
                CompressEvent::Overshoot { .. } => panic!("lossless input should compress smaller"),
                CompressEvent::Cancelled => panic!("unexpected cancel"),
                CompressEvent::Failed(e) => panic!("compression failed: {e}"),
            }
        }

        assert!(saw_probed);
        assert!(saw_progress);
        let (out_path, orig_sz, out_sz) = final_output.expect("expected Done event");
        assert!(out_path.is_file());
        assert!(out_sz < orig_sz, "expected {out_sz} < {orig_sz}");

        let out_info = probe_media(&paths.ffprobe, &out_path).unwrap();
        assert_eq!(out_info.video_codec.as_deref(), Some("h264"));
        assert_eq!(out_info.audio_codec.as_deref(), Some("aac"));
        assert!(out_info.duration_secs >= 1.8);

        let _ = fs::remove_dir_all(&dir);
    }
}
