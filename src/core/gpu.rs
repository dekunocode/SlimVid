use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use async_channel::Receiver;
use serde::{Deserialize, Serialize};

use crate::win32::{ProcessJob, apply_no_window};

const ENCODER_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoEncoder {
    #[serde(rename = "h264_nvenc")]
    Nvenc,
    #[serde(rename = "h264_qsv")]
    Qsv,
    #[serde(rename = "h264_amf")]
    Amf,
    #[serde(rename = "libx264")]
    CpuX264,
}

impl VideoEncoder {
    pub fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::Nvenc => "h264_nvenc",
            Self::Qsv => "h264_qsv",
            Self::Amf => "h264_amf",
            Self::CpuX264 => "libx264",
        }
    }

    pub fn badge_label(self) -> &'static str {
        match self {
            Self::Nvenc => "GPU · NVENC",
            Self::Qsv => "GPU · QSV",
            Self::Amf => "GPU · AMF",
            Self::CpuX264 => "CPU · x264",
        }
    }

    pub fn is_hardware(self) -> bool {
        !matches!(self, Self::CpuX264)
    }

    pub fn hardware_probe_order() -> &'static [VideoEncoder] {
        &[Self::Nvenc, Self::Qsv, Self::Amf]
    }
}

/// Probe whether `ffmpeg` can actually encode a 128x128 1-second frame sequence with `encoder`.
pub fn test_encoder(ffmpeg: &Path, encoder: VideoEncoder) -> bool {
    let mut cmd = Command::new(ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc=duration=1:size=128x128:rate=30",
        "-pix_fmt",
        "yuv420p",
        "-c:v",
        encoder.ffmpeg_name(),
        "-f",
        "null",
        "-",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return false,
    };
    let job = ProcessJob::assign_child(&child);
    let deadline = Instant::now() + ENCODER_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    if let Some(ref j) = job {
                        j.terminate();
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                if let Some(ref j) = job {
                    j.terminate();
                }
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Detect the fastest working H.264 encoder: NVENC -> QSV -> AMF -> CPU libx264.
pub fn detect_best_encoder(ffmpeg: &Path) -> VideoEncoder {
    for &enc in VideoEncoder::hardware_probe_order() {
        if test_encoder(ffmpeg, enc) {
            return enc;
        }
    }
    VideoEncoder::CpuX264
}

pub fn detect_best_encoder_async(ffmpeg: PathBuf) -> Receiver<VideoEncoder> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("slimvid-gpu-detect".into())
        .spawn(move || {
            let encoder = detect_best_encoder(&ffmpeg);
            let _ = tx.send_blocking(encoder);
        });
    rx
}
