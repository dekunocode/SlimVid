use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use serde::{Deserialize, Serialize};

use crate::core::ffmpeg_locator::FfmpegPaths;
use crate::core::gpu::VideoEncoder;
use crate::core::probe::{MediaInfo, probe_media};
use crate::core::trim_detect::TrimRange;
use crate::win32::{ProcessJob, apply_no_window};

/// Container/muxing safety overhead subtracted from the target budget so rate control stays under cap.
pub const CONTAINER_OVERHEAD_RATIO: f64 = 0.04;
pub const FALLBACK_AUDIO_BITRATE_BPS: u64 = 128_000;
pub const MIN_VIDEO_BITRATE_KBPS: u32 = 150;
pub const MAX_VIDEO_BITRATE_KBPS: u32 = 50_000;
pub const DEFAULT_CUSTOM_TARGET_MB: f64 = 8.0;
pub const MIN_CUSTOM_TARGET_MB: f64 = 0.5;
pub const MAX_CUSTOM_TARGET_MB: f64 = 2000.0;

pub const SUPPORTED_VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mov", "mkv", "webm", "avi", "m4v", "wmv", "flv", "ts", "mts", "m2ts", "mpg", "mpeg",
    "3gp", "ogv",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Preset {
    #[default]
    #[serde(rename = "balanced")]
    Balanced,
    /// Discord 10 MB limit with safe 9.5 MB effective budget (preserves legacy `under_10mb` key).
    #[serde(rename = "under_10mb", alias = "discord_10mb")]
    Discord10MB,
    /// Blog 2 MB preset (720p max height, 1.9 MB effective budget).
    #[serde(rename = "blog_2mb")]
    Blog2MB,
    /// X / SNS 15 MB preset (14.25 MB effective budget; migrates legacy `under_25mb`).
    #[serde(rename = "x_sns", alias = "under_25mb")]
    XSns15MB,
    /// User-specified target size in MB.
    #[serde(rename = "custom_mb")]
    CustomMB,
}

impl Preset {
    pub const ALL: [Preset; 5] = [
        Self::Balanced,
        Self::Discord10MB,
        Self::Blog2MB,
        Self::XSns15MB,
        Self::CustomMB,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Discord10MB => "discord-10mb",
            Self::Blog2MB => "blog-2mb",
            Self::XSns15MB => "x-sns-15mb",
            Self::CustomMB => "custom-mb",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::Balanced => "preset.balanced.label",
            Self::Discord10MB => "preset.discord.label",
            Self::Blog2MB => "preset.blog.label",
            Self::XSns15MB => "preset.xsns.label",
            Self::CustomMB => "preset.custom.label",
        }
    }

    pub fn subtitle_key(self) -> &'static str {
        match self {
            Self::Balanced => "preset.balanced.sub",
            Self::Discord10MB => "preset.discord.sub",
            Self::Blog2MB => "preset.blog.sub",
            Self::XSns15MB => "preset.xsns.sub",
            Self::CustomMB => "preset.custom.sub",
        }
    }

    /// Effective target byte budget (with platform safety margin already applied).
    pub fn effective_budget_bytes(self, custom_target_mb: f64) -> Option<u64> {
        match self {
            Self::Balanced => None,
            // Discord 10 MB cap -> 9.5 MB safe budget
            Self::Discord10MB => Some(9_500_000),
            // Blog 2 MB cap -> 1.9 MB safe budget
            Self::Blog2MB => Some(1_900_000),
            // X / SNS 15 MB cap -> 14.25 MB safe budget (5% margin)
            Self::XSns15MB => Some(14_250_000),
            // Custom target MB -> 95% safe budget
            Self::CustomMB => {
                let mb = sanitize_custom_target_mb(custom_target_mb);
                Some((mb * 0.95 * 1_000_000.0).round() as u64)
            }
        }
    }

    /// Hard ceiling height enforced by the preset itself (before auto-downscale for low bitrate).
    pub fn preset_max_height(self) -> Option<u32> {
        match self {
            Self::Blog2MB => Some(720),
            _ => None,
        }
    }
}

pub fn sanitize_custom_target_mb(mb: f64) -> f64 {
    if mb.is_finite() {
        mb.clamp(MIN_CUSTOM_TARGET_MB, MAX_CUSTOM_TARGET_MB)
    } else {
        DEFAULT_CUSTOM_TARGET_MB
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioStrategy {
    None,
    Copy,
    TranscodeAac128k,
    TranscodeAac96k,
    TranscodeAac64k,
}

impl AudioStrategy {
    pub fn bitrate_kbps(self, info: &MediaInfo) -> u32 {
        match self {
            Self::None => 0,
            Self::Copy => {
                (info.audio_bitrate_bps.unwrap_or(FALLBACK_AUDIO_BITRATE_BPS) / 1000) as u32
            }
            Self::TranscodeAac128k => 128,
            Self::TranscodeAac96k => 96,
            Self::TranscodeAac64k => 64,
        }
    }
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

/// Choose an audio strategy that respects tight target-size budgets (e.g. Blog 2MB).
pub fn choose_audio_strategy_for_budget(
    info: &MediaInfo,
    total_budget_kbps: Option<u32>,
) -> AudioStrategy {
    if !info.has_audio {
        return AudioStrategy::None;
    }
    let base = choose_audio_strategy(info);
    let Some(total_kbps) = total_budget_kbps else {
        return base;
    };

    let base_kbps = base.bitrate_kbps(info);
    if total_kbps < 500 {
        AudioStrategy::TranscodeAac64k
    } else if total_kbps < 1_100 {
        if base_kbps > 96 || base != AudioStrategy::Copy {
            AudioStrategy::TranscodeAac96k
        } else {
            base
        }
    } else if base == AudioStrategy::Copy && base_kbps > 160 && total_kbps < 2_400 {
        AudioStrategy::TranscodeAac128k
    } else {
        base
    }
}

pub fn estimated_audio_bitrate_bps(info: &MediaInfo, strategy: AudioStrategy) -> u64 {
    match strategy {
        AudioStrategy::None => 0,
        AudioStrategy::Copy => info.audio_bitrate_bps.unwrap_or(FALLBACK_AUDIO_BITRATE_BPS),
        AudioStrategy::TranscodeAac128k => 128_000,
        AudioStrategy::TranscodeAac96k => 96_000,
        AudioStrategy::TranscodeAac64k => 64_000,
    }
}

/// Calculate target video bitrate in kbps with container overhead margin subtracted.
pub fn calculate_target_video_bitrate_kbps(
    budget_bytes: u64,
    duration_secs: f64,
    audio_bitrate_bps: u64,
) -> Result<u32, String> {
    if !duration_secs.is_finite() || duration_secs <= 0.0 {
        return Err("Invalid media duration for bitrate calculation.".into());
    }
    let usable_bytes = (budget_bytes as f64) * (1.0 - CONTAINER_OVERHEAD_RATIO);
    let total_bps = (usable_bytes * 8.0) / duration_secs;
    let video_bps = (total_bps - audio_bitrate_bps as f64).max(0.0);
    let kbps = (video_bps / 1000.0).floor() as u32;
    Ok(kbps.clamp(MIN_VIDEO_BITRATE_KBPS, MAX_VIDEO_BITRATE_KBPS))
}

/// Computed encoding plan shown live in the UI and executed by FFmpeg.
#[derive(Debug, Clone, PartialEq)]
pub struct EncodePlan {
    pub preset: Preset,
    pub effective_duration_secs: f64,
    pub target_budget_bytes: Option<u64>,
    pub video_bitrate_kbps: Option<u32>,
    pub maxrate_kbps: Option<u32>,
    pub bufsize_kbps: Option<u32>,
    pub audio_strategy: AudioStrategy,
    pub audio_bitrate_kbps: u32,
    pub scale_max_height: Option<u32>,
    pub estimated_output_bytes: Option<u64>,
    pub use_two_pass: bool,
}

/// Compute the optimal bitrate, audio strategy, and automatic resolution downscale
/// for the given video, trimmed duration, preset, and encoder.
pub fn compute_encode_plan(
    info: &MediaInfo,
    trimmed_duration_secs: f64,
    preset: Preset,
    custom_target_mb: f64,
    encoder: VideoEncoder,
) -> Result<EncodePlan, String> {
    if !trimmed_duration_secs.is_finite() || trimmed_duration_secs <= 0.0 {
        return Err("Invalid duration for encode plan.".into());
    }

    let target_budget_bytes = preset.effective_budget_bytes(custom_target_mb);
    let src_height = info.height.unwrap_or(0);

    let Some(budget_bytes) = target_budget_bytes else {
        let audio_strategy = choose_audio_strategy(info);
        let audio_bitrate_kbps = audio_strategy.bitrate_kbps(info);
        return Ok(EncodePlan {
            preset,
            effective_duration_secs: trimmed_duration_secs,
            target_budget_bytes: None,
            video_bitrate_kbps: None,
            maxrate_kbps: None,
            bufsize_kbps: None,
            audio_strategy,
            audio_bitrate_kbps,
            scale_max_height: None,
            estimated_output_bytes: None,
            use_two_pass: false,
        });
    };

    let total_budget_kbps = (((budget_bytes as f64) * (1.0 - CONTAINER_OVERHEAD_RATIO) * 8.0)
        / trimmed_duration_secs
        / 1000.0)
        .floor() as u32;
    let audio_strategy = choose_audio_strategy_for_budget(info, Some(total_budget_kbps));
    let audio_bps = estimated_audio_bitrate_bps(info, audio_strategy);
    let audio_bitrate_kbps = (audio_bps / 1000) as u32;

    let video_kbps =
        calculate_target_video_bitrate_kbps(budget_bytes, trimmed_duration_secs, audio_bps)?;
    let maxrate_kbps = ((video_kbps as f64) * 1.15).ceil() as u32;
    let bufsize_kbps = ((video_kbps as f64) * 1.5).ceil() as u32;

    // Automatic downscale when preset caps height or bitrate is too low for source resolution.
    let mut cap_h = preset.preset_max_height();
    let auto_h = if video_kbps < 320 {
        Some(360)
    } else if video_kbps < 700 {
        Some(480)
    } else if video_kbps < 1_800 {
        Some(720)
    } else {
        None
    };
    if let Some(ah) = auto_h {
        cap_h = Some(cap_h.map_or(ah, |ph| ph.min(ah)));
    }
    let scale_max_height = cap_h.filter(|&h| src_height == 0 || src_height > h);

    let est_bps = ((video_kbps as f64) + (audio_bitrate_kbps as f64)) * 1000.0;
    let estimated_output_bytes =
        Some(((est_bps / 8.0) * trimmed_duration_secs * 1.02).round() as u64);

    // True 2-pass gives exact size convergence on CPU x264; GPU uses tight VBV.
    let use_two_pass = encoder == VideoEncoder::CpuX264 && trimmed_duration_secs >= 1.0;

    Ok(EncodePlan {
        preset,
        effective_duration_secs: trimmed_duration_secs,
        target_budget_bytes: Some(budget_bytes),
        video_bitrate_kbps: Some(video_kbps),
        maxrate_kbps: Some(maxrate_kbps),
        bufsize_kbps: Some(bufsize_kbps),
        audio_strategy,
        audio_bitrate_kbps,
        scale_max_height,
        estimated_output_bytes,
        use_two_pass,
    })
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
    saw_out_time_us: bool,
    speed_x: Option<f64>,
}

impl ProgressParser {
    pub fn new(duration_secs: f64) -> Self {
        Self {
            duration_us: (duration_secs.max(0.001)) * 1_000_000.0,
            out_time_us: None,
            saw_out_time_us: false,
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
                    self.saw_out_time_us = true;
                }
            }
            "out_time_ms" => {
                if !self.saw_out_time_us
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
                        let remaining_secs =
                            ((self.duration_us - processed_us).max(0.0)) / 1_000_000.0;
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

/// Discard temp file if output is not smaller than original (unless user explicitly trimmed);
/// otherwise atomically rename to output.
pub fn finalize_output(
    temp_path: &Path,
    input: &Path,
    original_size: u64,
    allow_larger_when_trimmed: bool,
) -> Result<FinalizeResult, String> {
    let output_size = fs::metadata(temp_path)
        .map_err(|e| format!("Failed reading compressed file size: {e}"))?
        .len();

    if output_size == 0 {
        let _ = fs::remove_file(temp_path);
        return Err("FFmpeg produced an empty output file.".into());
    }

    if !allow_larger_when_trimmed && output_size >= original_size && original_size > 0 {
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

fn push_video_filter(args: &mut Vec<OsString>, info: &MediaInfo, plan: &EncodePlan) {
    if let Some(max_h) = plan.scale_max_height {
        args.push("-vf".into());
        args.push(format!("scale=-2:'min({max_h},ih)'").into());
    } else if info.width.is_some_and(|w| w % 2 != 0) || info.height.is_some_and(|h| h % 2 != 0) {
        args.push("-vf".into());
        args.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into());
    }
}

fn push_video_codec_args(
    args: &mut Vec<OsString>,
    plan: &EncodePlan,
    encoder: VideoEncoder,
    pass: Option<(u8, &Path)>,
) {
    match plan.video_bitrate_kbps {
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
        Some(kbps) => {
            let maxrate_k = plan.maxrate_kbps.unwrap_or(((kbps as f64) * 1.15).ceil() as u32);
            let bufsize_k = plan.bufsize_kbps.unwrap_or(((kbps as f64) * 1.5).ceil() as u32);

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

            if let Some((pass_num, passlog)) = pass {
                args.extend([
                    "-pass".into(),
                    pass_num.to_string().into(),
                    "-passlogfile".into(),
                    passlog.as_os_str().to_os_string(),
                ]);
            }
        }
    }
}

fn push_audio_args(args: &mut Vec<OsString>, strategy: AudioStrategy) {
    match strategy {
        AudioStrategy::None => args.push("-an".into()),
        AudioStrategy::Copy => args.extend(["-c:a".into(), "copy".into()]),
        AudioStrategy::TranscodeAac128k => {
            args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "128k".into()])
        }
        AudioStrategy::TranscodeAac96k => {
            args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "96k".into()])
        }
        AudioStrategy::TranscodeAac64k => {
            args.extend(["-c:a".into(), "aac".into(), "-b:a".into(), "64k".into()])
        }
    }
}

/// Build FFmpeg arguments for a full (or trimmed) compression pass.
pub fn build_ffmpeg_args_with_plan(
    input: &Path,
    temp_output: &Path,
    info: &MediaInfo,
    plan: &EncodePlan,
    encoder: VideoEncoder,
    trim: Option<TrimRange>,
    pass: Option<(u8, &Path)>,
) -> Result<Vec<OsString>, String> {
    let video_map = info
        .video_stream_index
        .map(|idx| format!("0:{idx}"))
        .unwrap_or_else(|| "0:v:0".into());

    let mut args: Vec<OsString> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];

    if let Some(tr) = trim
        && tr.is_trimmed(info.duration_secs)
    {
        if tr.start_secs > 0.01 {
            args.extend(["-ss".into(), format!("{:.3}", tr.start_secs).into()]);
        }
        args.extend(["-i".into(), input.as_os_str().to_os_string()]);
        args.extend(["-t".into(), format!("{:.3}", tr.duration_secs()).into()]);
    } else {
        args.extend(["-i".into(), input.as_os_str().to_os_string()]);
    }

    args.extend(["-map".into(), video_map.into()]);

    let is_pass1 = matches!(pass, Some((1, _)));
    if info.has_audio && !is_pass1 {
        args.extend(["-map".into(), "0:a:0?".into()]);
    }

    push_video_codec_args(&mut args, plan, encoder, pass);
    push_video_filter(&mut args, info, plan);

    args.extend([
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-fps_mode".into(),
        "passthrough".into(),
    ]);

    if is_pass1 {
        args.extend(["-an".into(), "-f".into(), "null".into()]);
        args.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
        #[cfg(target_os = "windows")]
        args.push("NUL".into());
        #[cfg(not(target_os = "windows"))]
        args.push("/dev/null".into());
    } else {
        args.extend(["-movflags".into(), "+faststart".into()]);
        push_audio_args(&mut args, plan.audio_strategy);
        args.extend([
            "-progress".into(),
            "pipe:1".into(),
            "-nostats".into(),
            temp_output.as_os_str().to_os_string(),
        ]);
    }

    Ok(args)
}

/// Build fast 1-pass FFmpeg args for the 3-second live trial compression preview.
pub fn build_trial_ffmpeg_args(
    input: &Path,
    trial_output: &Path,
    info: &MediaInfo,
    start_secs: f64,
    duration_secs: f64,
    plan: &EncodePlan,
    encoder: VideoEncoder,
) -> Result<Vec<OsString>, String> {
    let video_map = info
        .video_stream_index
        .map(|idx| format!("0:{idx}"))
        .unwrap_or_else(|| "0:v:0".into());

    let mut args: Vec<OsString> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
        "-ss".into(),
        format!("{:.3}", start_secs.max(0.0)).into(),
        "-i".into(),
        input.as_os_str().to_os_string(),
        "-t".into(),
        format!("{:.3}", duration_secs.max(0.2)).into(),
        "-map".into(),
        video_map.into(),
    ];

    if info.has_audio {
        args.extend(["-map".into(), "0:a:0?".into()]);
    }

    push_video_codec_args(&mut args, plan, encoder, None);
    push_video_filter(&mut args, info, plan);

    args.extend([
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-fps_mode".into(),
        "passthrough".into(),
        "-movflags".into(),
        "+faststart".into(),
    ]);

    push_audio_args(&mut args, plan.audio_strategy);
    args.push(trial_output.as_os_str().to_os_string());
    Ok(args)
}

pub fn is_supported_video_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    SUPPORTED_VIDEO_EXTENSIONS
        .iter()
        .any(|allowed| ext.eq_ignore_ascii_case(allowed))
}

#[derive(Debug)]
struct ActiveProcess {
    child: Child,
    job: Option<ProcessJob>,
}

/// Shared cancellation & cleanup handle that kills `ffmpeg` (and its process tree) immediately
/// and ensures temp files are removed on cancel or window close.
#[derive(Debug, Default)]
pub struct CompressionControl {
    cancelled: AtomicBool,
    active: Mutex<Option<ActiveProcess>>,
    temp_path: Mutex<Option<PathBuf>>,
    done_lock: Mutex<bool>,
    done_cvar: Condvar,
}

impl CompressionControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.kill_child();
    }

    pub fn cancel_and_cleanup(&self, wait_timeout: Duration) {
        self.cancel();
        if let Ok(mut done) = self.done_lock.lock() {
            let deadline = Instant::now() + wait_timeout;
            while !*done {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let Ok((guard, wait_res)) = self.done_cvar.wait_timeout(done, remaining) else {
                    break;
                };
                done = guard;
                if wait_res.timed_out() {
                    break;
                }
            }
        }
        if let Ok(mut guard) = self.active.lock()
            && let Some(mut active) = guard.take()
        {
            if let Some(ref job) = active.job {
                job.terminate();
            }
            let _ = active.child.kill();
            let _ = active.child.wait();
        }
        self.remove_temp_if_present();
    }

    fn kill_child(&self) {
        if let Ok(mut guard) = self.active.lock()
            && let Some(ref mut active) = *guard
        {
            if let Some(ref job) = active.job {
                job.terminate();
            }
            let _ = active.child.kill();
        }
    }

    fn set_temp_path(&self, path: PathBuf) {
        if let Ok(mut guard) = self.temp_path.lock() {
            *guard = Some(path);
        }
    }

    fn clear_temp_path(&self) {
        if let Ok(mut guard) = self.temp_path.lock() {
            *guard = None;
        }
    }

    fn remove_temp_if_present(&self) {
        let path = self.temp_path.lock().ok().and_then(|mut g| g.take());
        if let Some(path) = path {
            remove_file_with_retry(&path);
        }
    }

    fn mark_done(&self) {
        if let Ok(mut done) = self.done_lock.lock() {
            *done = true;
            self.done_cvar.notify_all();
        }
    }
}

fn remove_file_with_retry(path: &Path) {
    for attempt in 0..20 {
        match fs::remove_file(path) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 19 => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => return,
        }
    }
}

struct JobDoneGuard(Arc<CompressionControl>);

impl Drop for JobDoneGuard {
    fn drop(&mut self) {
        self.0.remove_temp_if_present();
        self.0.mark_done();
    }
}

struct PassLogCleanup(PathBuf);

impl Drop for PassLogCleanup {
    fn drop(&mut self) {
        let base = self.0.to_string_lossy().into_owned();
        for suffix in ["-0.log", "-0.log.mbtree", "-0.log.temp", "-0.log.mbtree.temp"] {
            let p = PathBuf::from(format!("{base}{suffix}"));
            let _ = fs::remove_file(p);
        }
    }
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
        trimmed: bool,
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
    custom_target_mb: f64,
    trim: Option<TrimRange>,
    encoder: VideoEncoder,
    control: Arc<CompressionControl>,
) -> Receiver<CompressEvent> {
    let (tx, rx) = async_channel::unbounded();
    let spawn_res = std::thread::Builder::new()
        .name("slimvid-compress".into())
        .spawn({
            let control = Arc::clone(&control);
            move || {
                run_compression_job(
                    paths,
                    input,
                    preset,
                    custom_target_mb,
                    trim,
                    encoder,
                    control,
                    tx,
                );
            }
        });
    if spawn_res.is_err() {
        control.mark_done();
    }
    rx
}

fn run_single_ffmpeg_pass(
    ffmpeg: &Path,
    args: &[OsString],
    duration_secs: f64,
    progress_offset: f32,
    progress_weight: f32,
    control: &CompressionControl,
    tx: &async_channel::Sender<CompressEvent>,
) -> Result<(), String> {
    let mut cmd = Command::new(ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to launch ffmpeg: {e}"))?;
    let job = ProcessJob::assign_child(&child);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stderr_handle = std::thread::spawn(move || {
        let mut buf = String::new();
        if let Some(mut err) = stderr {
            let _ = err.read_to_string(&mut buf);
        }
        buf
    });

    if let Ok(mut guard) = control.active.lock() {
        *guard = Some(ActiveProcess { child, job });
    }
    if control.is_cancelled() {
        control.kill_child();
    }

    if let Some(out) = stdout {
        let mut parser = ProgressParser::new(duration_secs);
        let reader = BufReader::new(out);
        for line in reader.lines().map_while(Result::ok) {
            if control.is_cancelled() {
                break;
            }
            if let Some(mut snap) = parser.parse_line(&line) {
                snap.fraction = (progress_offset + snap.fraction * progress_weight).clamp(0.0, 1.0);
                let _ = tx.send_blocking(CompressEvent::Progress(snap));
            }
        }
    }

    let status = control
        .active
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .and_then(|mut active| {
            let st = active.child.wait().ok();
            drop(active.job);
            st
        });
    let stderr_text = stderr_handle.join().unwrap_or_default();

    if control.is_cancelled() {
        return Err("__CANCELLED__".into());
    }

    let ok = status.is_some_and(|s| s.success());
    if !ok {
        let detail = stderr_text.trim();
        let msg = if detail.is_empty() {
            "FFmpeg compression failed.".into()
        } else {
            format!("FFmpeg failed: {detail}")
        };
        return Err(msg);
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_compression_job(
    paths: FfmpegPaths,
    input: PathBuf,
    preset: Preset,
    custom_target_mb: f64,
    trim: Option<TrimRange>,
    encoder: VideoEncoder,
    control: Arc<CompressionControl>,
    tx: async_channel::Sender<CompressEvent>,
) {
    let _done_guard = JobDoneGuard(Arc::clone(&control));
    let started = Instant::now();
    if control.is_cancelled() {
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

    let effective_trim = trim.map(|t| t.clamped(info.duration_secs));
    let is_trimmed = effective_trim.is_some_and(|t| t.is_trimmed(info.duration_secs));
    let effective_dur = effective_trim
        .map(|t| t.duration_secs())
        .unwrap_or(info.duration_secs);

    let _ = tx.send_blocking(CompressEvent::Probed {
        original_size: info.file_size_bytes,
        duration_secs: effective_dur,
    });

    if control.is_cancelled() {
        let _ = tx.send_blocking(CompressEvent::Cancelled);
        return;
    }

    let plan = match compute_encode_plan(&info, effective_dur, preset, custom_target_mb, encoder) {
        Ok(p) => p,
        Err(err) => {
            let _ = tx.send_blocking(CompressEvent::Failed(err));
            return;
        }
    };

    let parent = input.parent().unwrap_or_else(|| Path::new("."));
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("video");
    let nonce = started.elapsed().as_nanos();
    let temp_output =
        parent.join(format!(".{stem}_slimvid_tmp_{}_{nonce}.mp4", std::process::id()));
    control.set_temp_path(temp_output.clone());

    let run_res = if plan.use_two_pass {
        let passlog = std::env::temp_dir()
            .join("SlimVid")
            .join(format!("passlog_{}_{nonce}", std::process::id()));
        if let Some(p) = passlog.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _pass_cleanup = PassLogCleanup(passlog.clone());

        let args1 = build_ffmpeg_args_with_plan(
            &input,
            &temp_output,
            &info,
            &plan,
            encoder,
            effective_trim,
            Some((1, &passlog)),
        );
        let args2 = build_ffmpeg_args_with_plan(
            &input,
            &temp_output,
            &info,
            &plan,
            encoder,
            effective_trim,
            Some((2, &passlog)),
        );
        match (args1, args2) {
            (Ok(a1), Ok(a2)) => run_single_ffmpeg_pass(
                &paths.ffmpeg,
                &a1,
                effective_dur,
                0.0,
                0.35,
                &control,
                &tx,
            )
            .and_then(|()| {
                run_single_ffmpeg_pass(
                    &paths.ffmpeg,
                    &a2,
                    effective_dur,
                    0.35,
                    0.65,
                    &control,
                    &tx,
                )
            }),
            (Err(e), _) | (_, Err(e)) => Err(e),
        }
    } else {
        match build_ffmpeg_args_with_plan(
            &input,
            &temp_output,
            &info,
            &plan,
            encoder,
            effective_trim,
            None,
        ) {
            Ok(args) => run_single_ffmpeg_pass(
                &paths.ffmpeg,
                &args,
                effective_dur,
                0.0,
                1.0,
                &control,
                &tx,
            ),
            Err(e) => Err(e),
        }
    };

    if control.is_cancelled() || run_res.as_ref().is_err_and(|e| e == "__CANCELLED__") {
        control.remove_temp_if_present();
        let _ = tx.send_blocking(CompressEvent::Cancelled);
        return;
    }

    if let Err(err) = run_res {
        control.remove_temp_if_present();
        let _ = tx.send_blocking(CompressEvent::Failed(err));
        return;
    }

    match finalize_output(&temp_output, &input, info.file_size_bytes, is_trimmed) {
        Ok(FinalizeResult::Saved {
            output_path,
            original_size,
            output_size,
        }) => {
            control.clear_temp_path();
            let _ = tx.send_blocking(CompressEvent::Done {
                output_path,
                original_size,
                output_size,
                elapsed_secs: started.elapsed().as_secs_f64(),
                trimmed: is_trimmed,
            });
        }
        Ok(FinalizeResult::Overshoot {
            original_size,
            output_size,
        }) => {
            control.clear_temp_path();
            let _ = tx.send_blocking(CompressEvent::Overshoot {
                original_size,
                output_size,
            });
        }
        Err(err) => {
            control.remove_temp_if_present();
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
            video_stream_index: Some(0),
            video_codec: Some("h264".into()),
            width: Some(1920),
            height: Some(1080),
            audio_codec: audio_codec.map(str::to_string),
            audio_bitrate_bps: Some(128_000),
            has_audio,
        }
    }

    #[test]
    fn bitrate_calculation_applies_safety_margin_floor_and_ceiling() {
        // Discord 10MB safe budget = 9,500,000 bytes; 4% container margin => 9,120,000 * 8 / 60 = 1,216,000 bps
        // minus 128,000 bps audio = 1,088,000 bps => 1088 kbps
        let kbps = calculate_target_video_bitrate_kbps(9_500_000, 60.0, 128_000).unwrap();
        assert_eq!(kbps, 1088);

        let floor = calculate_target_video_bitrate_kbps(9_500_000, 3600.0, 128_000).unwrap();
        assert_eq!(floor, MIN_VIDEO_BITRATE_KBPS);

        let ceil = calculate_target_video_bitrate_kbps(25_000_000, 0.05, 128_000).unwrap();
        assert_eq!(ceil, MAX_VIDEO_BITRATE_KBPS);

        assert!(calculate_target_video_bitrate_kbps(9_500_000, 0.0, 128_000).is_err());
    }

    #[test]
    fn encode_plan_computes_presets_downscale_and_audio_adaptation() {
        let info = sample_info(Some("aac"), true);

        // Blog 2MB over 60s: 1.9 MB budget => ~243 kbps total -> drops audio to 64k and auto-scales down to 360p
        let blog =
            compute_encode_plan(&info, 60.0, Preset::Blog2MB, 8.0, VideoEncoder::CpuX264).unwrap();
        assert_eq!(blog.target_budget_bytes, Some(1_900_000));
        assert_eq!(blog.audio_strategy, AudioStrategy::TranscodeAac64k);
        assert_eq!(blog.scale_max_height, Some(360));
        assert!(blog.use_two_pass);

        // Blog 2MB over short 5s 1080p clip: still caps to 720p per Blog 2MB preset spec
        let blog_short =
            compute_encode_plan(&info, 5.0, Preset::Blog2MB, 8.0, VideoEncoder::Nvenc).unwrap();
        assert_eq!(blog_short.scale_max_height, Some(720));
        assert!(!blog_short.use_two_pass);

        // Discord 10MB over 60s -> 9.5 MB budget, auto-scales 1080p down to 720p because bitrate < 1800 kbps
        let discord =
            compute_encode_plan(&info, 60.0, Preset::Discord10MB, 8.0, VideoEncoder::Nvenc)
                .unwrap();
        assert_eq!(discord.target_budget_bytes, Some(9_500_000));
        assert_eq!(discord.scale_max_height, Some(720));

        // Custom 4 MB over 10s -> 3.8 MB budget, high bitrate -> keeps native 1080p
        let custom =
            compute_encode_plan(&info, 10.0, Preset::CustomMB, 4.0, VideoEncoder::Nvenc).unwrap();
        assert_eq!(custom.target_budget_bytes, Some(3_800_000));
        assert_eq!(custom.scale_max_height, None);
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

        let tmp0 = dir.join(".tmp0.mp4");
        fs::write(&tmp0, b"").unwrap();
        assert!(finalize_output(&tmp0, &input, 1000, false).is_err());
        assert!(!tmp0.exists());

        let tmp1 = dir.join(".tmp1.mp4");
        fs::write(&tmp1, vec![1u8; 1200]).unwrap();
        let res1 = finalize_output(&tmp1, &input, 1000, false).unwrap();
        assert_eq!(
            res1,
            FinalizeResult::Overshoot {
                original_size: 1000,
                output_size: 1200
            }
        );
        assert!(!tmp1.exists());

        let tmp2 = dir.join(".tmp2.mp4");
        fs::write(&tmp2, vec![2u8; 400]).unwrap();
        let res2 = finalize_output(&tmp2, &input, 1000, false).unwrap();
        assert_eq!(
            res2,
            FinalizeResult::Saved {
                output_path: dir.join("clip_compressed.mp4"),
                original_size: 1000,
                output_size: 400,
            }
        );
        assert!(dir.join("clip_compressed.mp4").exists());

        let tmp3 = dir.join(".tmp3.mp4");
        fs::write(&tmp3, vec![3u8; 350]).unwrap();
        let res3 = finalize_output(&tmp3, &input, 1000, false).unwrap();
        assert_eq!(
            res3,
            FinalizeResult::Saved {
                output_path: dir.join("clip_compressed_2.mp4"),
                original_size: 1000,
                output_size: 350,
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_args_supports_trim_downscale_and_odd_dimensions() {
        let mut info = sample_info(Some("opus"), true);
        info.width = Some(1919);
        info.height = Some(1080);

        let plan =
            compute_encode_plan(&info, 10.0, Preset::Blog2MB, 8.0, VideoEncoder::Nvenc).unwrap();
        let trim = TrimRange {
            start_secs: 1.2,
            end_secs: 11.2,
        };
        let args: Vec<String> = build_ffmpeg_args_with_plan(
            Path::new("in.webm"),
            Path::new("tmp.mp4"),
            &info,
            &plan,
            VideoEncoder::Nvenc,
            Some(trim),
            None,
        )
        .unwrap()
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();

        assert!(args.contains(&"-ss".to_string()));
        assert!(args.contains(&"1.200".to_string()));
        assert!(args.contains(&"-t".to_string()));
        assert!(args.contains(&"10.000".to_string()));
        assert!(args.contains(&"h264_nvenc".to_string()));
        assert!(args.contains(&"scale=-2:'min(720,ih)'".to_string()));
        assert!(args.contains(&"yuv420p".to_string()));
        assert!(args.contains(&"+faststart".to_string()));
    }

    #[test]
    fn e2e_smoke_test_with_local_ffmpeg_if_installed() {
        let Some(paths) = crate::core::ffmpeg_locator::locate_ffmpeg(None) else {
            return;
        };

        let dir = std::env::temp_dir().join(format!("slimvid_e2e_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src = dir.join("テスト sample_input.mkv");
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
        let control = CompressionControl::new();
        let rx = start_compression(
            paths.clone(),
            src.clone(),
            Preset::Balanced,
            DEFAULT_CUSTOM_TARGET_MB,
            None,
            encoder,
            control,
        );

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

        // Also exercise CPU x264 2-pass target-size compression with TrimRange + downscale
        let sample_src = dir.join("sample_twopass.mp4");
        crate::core::sample_video::generate_sample_video_at(&paths.ffmpeg, &sample_src).unwrap();
        let trim = TrimRange {
            start_secs: 1.2,
            end_secs: 5.0,
        };
        let ctrl2 = CompressionControl::new();
        let rx2 = start_compression(
            paths.clone(),
            sample_src.clone(),
            Preset::Blog2MB,
            DEFAULT_CUSTOM_TARGET_MB,
            Some(trim),
            VideoEncoder::CpuX264,
            ctrl2,
        );
        let mut out2: Option<(PathBuf, u64)> = None;
        while let Ok(ev) = rx2.recv_blocking() {
            match ev {
                CompressEvent::Done {
                    output_path,
                    output_size,
                    trimmed,
                    ..
                } => {
                    assert!(trimmed);
                    out2 = Some((output_path, output_size));
                    break;
                }
                CompressEvent::Failed(e) => panic!("2-pass blog2mb failed: {e}"),
                CompressEvent::Cancelled => panic!("unexpected cancel"),
                _ => {}
            }
        }
        let (out2_path, out2_sz) = out2.expect("expected 2-pass Done");
        assert!(out2_path.is_file());
        assert!(
            out2_sz <= 2_000_000,
            "expected Blog 2MB output <= 2,000,000 bytes, got {out2_sz}"
        );
        let out2_info = probe_media(&paths.ffprobe, &out2_path).unwrap();
        assert!(
            (3.4..=4.2).contains(&out2_info.duration_secs),
            "expected trimmed ~3.8s duration, got {:.2}s",
            out2_info.duration_secs
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
