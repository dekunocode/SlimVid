use std::path::Path;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::win32::apply_no_window;

#[derive(Debug, Clone, PartialEq)]
pub struct MediaInfo {
    pub duration_secs: f64,
    pub file_size_bytes: u64,
    pub video_stream_index: Option<u32>,
    pub video_codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub audio_codec: Option<String>,
    pub audio_bitrate_bps: Option<u64>,
    pub has_audio: bool,
}

#[derive(Debug, Deserialize)]
struct FfprobeOutput {
    format: Option<FfprobeFormat>,
    #[serde(default)]
    streams: Vec<FfprobeStream>,
}

#[derive(Debug, Deserialize)]
struct FfprobeFormat {
    duration: Option<String>,
    size: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FfprobeStream {
    index: Option<u32>,
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    bit_rate: Option<String>,
    duration: Option<String>,
    disposition: Option<FfprobeDisposition>,
}

#[derive(Debug, Deserialize)]
struct FfprobeDisposition {
    attached_pic: Option<u8>,
}

fn parse_positive_f64(value: Option<&str>) -> Option<f64> {
    value
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d > 0.0)
}

pub fn parse_ffprobe_json(json: &str, fallback_file_size: u64) -> Result<MediaInfo, String> {
    let parsed: FfprobeOutput =
        serde_json::from_str(json).map_err(|e| format!("Failed to parse ffprobe output: {e}"))?;

    let video_stream = parsed
        .streams
        .iter()
        .find(|s| {
            s.codec_type.as_deref() == Some("video")
                && s.disposition.as_ref().and_then(|d| d.attached_pic) != Some(1)
        })
        .ok_or_else(|| "No video stream found in file.".to_string())?;

    let audio_stream = parsed
        .streams
        .iter()
        .find(|s| s.codec_type.as_deref() == Some("audio"));

    let duration_secs =
        parse_positive_f64(parsed.format.as_ref().and_then(|f| f.duration.as_deref()))
            .or_else(|| parse_positive_f64(video_stream.duration.as_deref()))
            .ok_or_else(|| "Could not determine video duration from ffprobe.".to_string())?;

    let file_size_bytes = parsed
        .format
        .as_ref()
        .and_then(|f| f.size.as_deref())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&sz| sz > 0)
        .unwrap_or(fallback_file_size);

    let audio_bitrate_bps = audio_stream
        .and_then(|s| s.bit_rate.as_deref())
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&b| b > 0);

    Ok(MediaInfo {
        duration_secs,
        file_size_bytes,
        video_stream_index: video_stream.index,
        video_codec: video_stream.codec_name.clone(),
        width: video_stream.width,
        height: video_stream.height,
        audio_codec: audio_stream.and_then(|s| s.codec_name.clone()),
        audio_bitrate_bps,
        has_audio: audio_stream.is_some(),
    })
}

pub fn probe_media(ffprobe: &Path, input: &Path) -> Result<MediaInfo, String> {
    let meta = std::fs::metadata(input)
        .map_err(|e| format!("Cannot read {}: {e}", input.display()))?;
    if meta.len() == 0 {
        return Err("Input file is empty (0 bytes).".into());
    }
    let fallback_size = meta.len();

    let mut cmd = Command::new(ffprobe);
    apply_no_window(&mut cmd);
    cmd.args([
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
    ])
    .arg(input)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let output = cmd
        .output()
        .map_err(|e| format!("Failed to run ffprobe: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        let detail = err.trim();
        return Err(if detail.is_empty() {
            format!("ffprobe failed for {}.", input.display())
        } else {
            format!("ffprobe failed for {}: {detail}", input.display())
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(&stdout, fallback_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_mp4_ffprobe_json() {
        let json = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "width": 1920,
                    "height": 1080,
                    "disposition": { "attached_pic": 0 }
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "bit_rate": "192000"
                }
            ],
            "format": {
                "duration": "42.500000",
                "size": "52428800"
            }
        }"#;

        let info = parse_ffprobe_json(json, 0).unwrap();
        assert!((info.duration_secs - 42.5).abs() < 1e-6);
        assert_eq!(info.file_size_bytes, 52_428_800);
        assert_eq!(info.video_codec.as_deref(), Some("h264"));
        assert_eq!(info.width, Some(1920));
        assert_eq!(info.height, Some(1080));
        assert_eq!(info.audio_codec.as_deref(), Some("aac"));
        assert_eq!(info.audio_bitrate_bps, Some(192_000));
        assert!(info.has_audio);
    }

    #[test]
    fn skips_attached_pic_and_handles_missing_audio_and_stream_duration() {
        let json = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "width": 500,
                    "height": 500,
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "index": 1,
                    "codec_type": "video",
                    "codec_name": "vp9",
                    "width": 1280,
                    "height": 720,
                    "duration": "15.25"
                }
            ],
            "format": {}
        }"#;

        let info = parse_ffprobe_json(json, 1_234_567).unwrap();
        assert!((info.duration_secs - 15.25).abs() < 1e-6);
        assert_eq!(info.file_size_bytes, 1_234_567);
        assert_eq!(info.video_stream_index, Some(1));
        assert_eq!(info.video_codec.as_deref(), Some("vp9"));
        assert_eq!(info.width, Some(1280));
        assert!(!info.has_audio);
        assert_eq!(info.audio_codec, None);

        // Zero format.duration should fall back to positive video stream duration.
        let zero_fmt = r#"{
            "streams": [
                {
                    "index": 0,
                    "codec_type": "video",
                    "codec_name": "h264",
                    "duration": "8.5"
                }
            ],
            "format": { "duration": "0.000000" }
        }"#;
        let info2 = parse_ffprobe_json(zero_fmt, 512).unwrap();
        assert!((info2.duration_secs - 8.5).abs() < 1e-6);
    }

    #[test]
    fn rejects_invalid_or_zero_duration_and_audio_only() {
        let json = r#"{"streams": [{"codec_type": "video"}], "format": {"duration": "0"}}"#;
        assert!(parse_ffprobe_json(json, 100).is_err());

        let audio_only = r#"{
            "streams": [{"index": 0, "codec_type": "audio", "codec_name": "aac"}],
            "format": {"duration": "12.0"}
        }"#;
        assert!(parse_ffprobe_json(audio_only, 100).is_err());

        let attached_only = r#"{
            "streams": [{"index": 0, "codec_type": "video", "codec_name": "mjpeg", "disposition": {"attached_pic": 1}}],
            "format": {"duration": "12.0"}
        }"#;
        assert!(parse_ffprobe_json(attached_only, 100).is_err());
    }

    #[test]
    fn probe_media_rejects_zero_byte_file() {
        let dir = std::env::temp_dir().join(format!("slimvid_probe_zero_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let empty = dir.join("empty.mp4");
        std::fs::write(&empty, b"").unwrap();

        let err = probe_media(Path::new("ffprobe"), &empty).unwrap_err();
        assert!(err.contains("empty"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
