use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use async_channel::Receiver;

use crate::win32::{ProcessJob, apply_no_window};

/// Default path for the dynamically generated onboarding demo video:
/// `%TEMP%\SlimVid\sample-demo.mp4`
pub fn default_sample_video_path() -> PathBuf {
    std::env::temp_dir().join("SlimVid").join("sample-demo.mp4")
}

/// Generate a ~6.0s 1280x720 30fps demo MP4 via the existing FFmpeg binary:
/// - 0.0s .. 1.2s: static slate frame + silence (triggers leading still/silence auto-trim)
/// - 1.2s .. 5.0s: 3.8s high-detail moving `testsrc2` pattern + 440Hz tone (showcases compression & 3s split preview)
/// - 5.0s .. 6.0s: 1.0s static slate frame + silence (triggers trailing still/silence auto-trim)
pub fn generate_sample_video_at(ffmpeg: &Path, output: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create sample directory '{}': {e}", parent.display()))?;
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp = output.with_file_name(format!(
        ".sample-demo-{}-{nonce}.mp4",
        std::process::id()
    ));

    let filter_complex = concat!(
        "color=c=#1e293b:size=1280x720:rate=30:duration=1.2[v0];",
        "testsrc2=size=1280x720:rate=30:duration=3.8[v1];",
        "color=c=#1e293b:size=1280x720:rate=30:duration=1.0[v2];",
        "anullsrc=channel_layout=stereo:sample_rate=48000:duration=1.2[a0];",
        "sine=frequency=440:sample_rate=48000:duration=3.8,aformat=channel_layouts=stereo[a1];",
        "anullsrc=channel_layout=stereo:sample_rate=48000:duration=1.0[a2];",
        "[v0][a0][v1][a1][v2][a2]concat=n=3:v=1:a=1[v][a]"
    );

    let mut cmd = Command::new(ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-filter_complex",
        filter_complex,
        "-map",
        "[v]",
        "-map",
        "[a]",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-crf",
        "14",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-b:a",
        "192k",
        "-movflags",
        "+faststart",
    ])
    .arg(&tmp)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg for sample video: {e}"))?;
    let _job = ProcessJob::assign_child(&child);
    let result = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for ffmpeg sample video: {e}"))?;

    if !result.status.success() {
        let _ = fs::remove_file(&tmp);
        let detail = String::from_utf8_lossy(&result.stderr);
        let msg = detail.trim();
        return Err(if msg.is_empty() {
            "FFmpeg failed while generating sample video.".into()
        } else {
            format!("FFmpeg sample generation failed: {msg}")
        });
    }

    let size = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
    if size == 0 {
        let _ = fs::remove_file(&tmp);
        return Err("Generated sample video was empty.".into());
    }

    fs::rename(&tmp, output).or_else(|_| {
        let _ = fs::remove_file(output);
        fs::rename(&tmp, output).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("Failed saving sample video to '{}': {e}", output.display())
        })
    })?;

    Ok(output.to_path_buf())
}

pub fn generate_sample_video_async(ffmpeg: PathBuf) -> Receiver<Result<PathBuf, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let tx_err = tx.clone();
    let spawn_res = std::thread::Builder::new()
        .name("slimvid-sample-gen".into())
        .spawn(move || {
            let out = default_sample_video_path();
            let res = generate_sample_video_at(&ffmpeg, &out);
            let _ = tx.send_blocking(res);
        });
    if let Err(e) = spawn_res {
        let _ = tx_err.send_blocking(Err(format!("Failed to start sample generator thread: {e}")));
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ffmpeg_locator::locate_ffmpeg;
    use crate::core::probe::probe_media;

    #[test]
    fn generates_6s_sample_video_if_ffmpeg_installed() {
        let Some(paths) = locate_ffmpeg(None) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("slimvid_sample_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let out = dir.join("sample-demo.mp4");

        let created = generate_sample_video_at(&paths.ffmpeg, &out).unwrap();
        assert_eq!(created, out);
        assert!(created.is_file());

        let info = probe_media(&paths.ffprobe, &created).unwrap();
        assert!(
            (5.5..=6.5).contains(&info.duration_secs),
            "expected ~6s sample, got {:.2}s",
            info.duration_secs
        );
        assert_eq!(info.width, Some(1280));
        assert_eq!(info.height, Some(720));
        assert!(info.has_audio);

        let _ = fs::remove_dir_all(&dir);
    }
}
