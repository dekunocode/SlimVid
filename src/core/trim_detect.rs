use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use async_channel::Receiver;

use crate::win32::{ProcessJob, apply_no_window};

const MIN_CUT_SECS: f64 = 0.35;
const MIN_REMAINING_SECS: f64 = 0.6;
const BOUNDARY_TOLERANCE_SECS: f64 = 0.2;
const LONG_VIDEO_WINDOW_SECS: f64 = 12.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimRange {
    pub start_secs: f64,
    pub end_secs: f64,
}

impl TrimRange {
    pub fn full(duration_secs: f64) -> Self {
        Self {
            start_secs: 0.0,
            end_secs: duration_secs.max(0.0),
        }
    }

    pub fn duration_secs(self) -> f64 {
        (self.end_secs - self.start_secs).max(0.0)
    }

    pub fn is_trimmed(self, full_duration_secs: f64) -> bool {
        self.start_secs > 0.05 || (full_duration_secs - self.end_secs) > 0.05
    }

    pub fn clamped(self, full_duration_secs: f64) -> Self {
        let dur = full_duration_secs.max(0.0);
        if dur <= MIN_REMAINING_SECS {
            return Self::full(dur);
        }
        let start = self.start_secs.clamp(0.0, (dur - MIN_REMAINING_SECS).max(0.0));
        let end = self.end_secs.clamp((start + MIN_REMAINING_SECS).min(dur), dur);
        Self {
            start_secs: start,
            end_secs: end,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrimKind {
    StillAndSilence,
    Still,
    Silence,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrimSuggestion {
    pub lead_cut_secs: f64,
    pub tail_cut_secs: f64,
    pub range: TrimRange,
    pub kind: TrimKind,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Segment {
    start: f64,
    end: f64,
}

fn parse_marker_value(line: &str, marker: &str) -> Option<f64> {
    let idx = line.find(marker)?;
    let rest = line[idx + marker.len()..].trim_start();
    let token = rest
        .split(|c: char| c.is_whitespace() || c == '|' || c == ',')
        .next()?;
    token.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn parse_segments(
    stderr: &str,
    start_marker: &str,
    end_marker: &str,
    window_duration: f64,
) -> Vec<Segment> {
    let mut segs = Vec::new();
    let mut open_start: Option<f64> = None;

    for line in stderr.lines() {
        if let Some(s) = parse_marker_value(line, start_marker) {
            open_start = Some(s);
        }
        if let Some(e) = parse_marker_value(line, end_marker) {
            let s = open_start.take().unwrap_or(0.0);
            if e > s {
                segs.push(Segment { start: s, end: e });
            }
        }
    }

    if let Some(s) = open_start
        && window_duration > s
    {
        segs.push(Segment {
            start: s,
            end: window_duration,
        });
    }

    segs
}

fn leading_cut_from(segs: &[Segment]) -> f64 {
    segs.iter()
        .find(|seg| seg.start <= BOUNDARY_TOLERANCE_SECS && seg.end >= MIN_CUT_SECS)
        .map(|seg| seg.end)
        .unwrap_or(0.0)
}

fn trailing_cut_from(segs: &[Segment], window_duration: f64) -> f64 {
    segs.iter()
        .rev()
        .find(|seg| {
            seg.end >= (window_duration - BOUNDARY_TOLERANCE_SECS).max(0.0)
                && (window_duration - seg.start) >= MIN_CUT_SECS
        })
        .map(|seg| (window_duration - seg.start).max(0.0))
        .unwrap_or(0.0)
}

fn combine_boundary(freeze: f64, silence: f64, has_audio: bool) -> (f64, Option<TrimKind>) {
    if !has_audio {
        return if freeze >= MIN_CUT_SECS {
            (freeze, Some(TrimKind::Still))
        } else {
            (0.0, None)
        };
    }

    match (freeze >= MIN_CUT_SECS, silence >= MIN_CUT_SECS) {
        (true, true) => {
            // Take the conservative intersection so we never cut audible speech over a static frame.
            let cut = freeze.min(silence);
            if cut >= MIN_CUT_SECS {
                (cut, Some(TrimKind::StillAndSilence))
            } else {
                (0.0, None)
            }
        }
        (true, false) => (freeze, Some(TrimKind::Still)),
        (false, true) if silence >= 0.5 => (silence, Some(TrimKind::Silence)),
        _ => (0.0, None),
    }
}

/// Pure parser for combined `freezedetect` + `silencedetect` stderr output over a full clip.
pub fn parse_trim_suggestion(
    stderr: &str,
    duration_secs: f64,
    has_audio: bool,
) -> Option<TrimSuggestion> {
    if !duration_secs.is_finite() || duration_secs <= MIN_REMAINING_SECS + MIN_CUT_SECS {
        return None;
    }

    let freeze_segs = parse_segments(
        stderr,
        "freeze_start:",
        "freeze_end:",
        duration_secs,
    );
    let silence_segs = if has_audio {
        parse_segments(stderr, "silence_start:", "silence_end:", duration_secs)
    } else {
        Vec::new()
    };

    let (raw_lead, lead_kind) = combine_boundary(
        leading_cut_from(&freeze_segs),
        leading_cut_from(&silence_segs),
        has_audio,
    );
    let (raw_tail, tail_kind) = combine_boundary(
        trailing_cut_from(&freeze_segs, duration_secs),
        trailing_cut_from(&silence_segs, duration_secs),
        has_audio,
    );

    build_suggestion(duration_secs, raw_lead, raw_tail, lead_kind, tail_kind)
}

fn build_suggestion(
    duration_secs: f64,
    raw_lead: f64,
    raw_tail: f64,
    lead_kind: Option<TrimKind>,
    tail_kind: Option<TrimKind>,
) -> Option<TrimSuggestion> {
    // Round to 0.1s for clean display while keeping cuts strictly inside detected quiet margins.
    let mut lead = (raw_lead * 10.0).floor() / 10.0;
    let mut tail = (raw_tail * 10.0).floor() / 10.0;

    if lead < MIN_CUT_SECS {
        lead = 0.0;
    }
    if tail < MIN_CUT_SECS {
        tail = 0.0;
    }
    if lead == 0.0 && tail == 0.0 {
        return None;
    }

    let remaining = duration_secs - lead - tail;
    if remaining < MIN_REMAINING_SECS {
        return None;
    }

    let start_secs = lead.clamp(0.0, duration_secs - MIN_REMAINING_SECS);
    let end_secs = (duration_secs - tail).clamp(start_secs + MIN_REMAINING_SECS, duration_secs);

    let kind = match (lead_kind, tail_kind) {
        (Some(TrimKind::StillAndSilence), _) | (_, Some(TrimKind::StillAndSilence)) => {
            TrimKind::StillAndSilence
        }
        (Some(TrimKind::Still), _) | (_, Some(TrimKind::Still)) => TrimKind::Still,
        _ => TrimKind::Silence,
    };

    Some(TrimSuggestion {
        lead_cut_secs: start_secs,
        tail_cut_secs: (duration_secs - end_secs).max(0.0),
        range: TrimRange {
            start_secs,
            end_secs,
        },
        kind,
    })
}

fn run_detect_pass(
    ffmpeg: &Path,
    input: &Path,
    has_audio: bool,
    extra_input_args: &[String],
) -> Result<String, String> {
    let mut cmd = Command::new(ffmpeg);
    apply_no_window(&mut cmd);
    cmd.args(["-hide_banner", "-nostats"]);
    for arg in extra_input_args {
        cmd.arg(arg);
    }
    cmd.arg("-i")
        .arg(input)
        .args(["-vf", "freezedetect=n=0.003:d=0.4"]);
    if has_audio {
        cmd.args(["-af", "silencedetect=n=-40dB:d=0.4"]);
    } else {
        cmd.arg("-an");
    }
    cmd.args(["-f", "null", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let child = cmd
        .spawn()
        .map_err(|e| format!("Failed to spawn ffmpeg trim detector: {e}"))?;
    let _job = ProcessJob::assign_child(&child);
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Failed waiting for trim detector: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let msg = err.trim();
        return Err(if msg.is_empty() {
            "FFmpeg trim detection failed.".into()
        } else {
            format!("FFmpeg trim detection failed: {msg}")
        });
    }

    Ok(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Detect leading and trailing still/silent segments. For clips longer than 30s,
/// scans only the first and last 12 seconds so detection stays fast (<1s).
pub fn detect_trim_suggestion(
    ffmpeg: &Path,
    input: &Path,
    duration_secs: f64,
    has_audio: bool,
) -> Result<Option<TrimSuggestion>, String> {
    if !duration_secs.is_finite() || duration_secs <= MIN_REMAINING_SECS + MIN_CUT_SECS {
        return Ok(None);
    }

    if duration_secs <= 30.0 {
        let stderr = run_detect_pass(ffmpeg, input, has_audio, &[])?;
        return Ok(parse_trim_suggestion(&stderr, duration_secs, has_audio));
    }

    let head_stderr = run_detect_pass(
        ffmpeg,
        input,
        has_audio,
        &["-t".into(), format!("{LONG_VIDEO_WINDOW_SECS:.2}")],
    )?;
    let tail_stderr = run_detect_pass(
        ffmpeg,
        input,
        has_audio,
        &["-sseof".into(), format!("-{LONG_VIDEO_WINDOW_SECS:.2}")],
    )?;

    let head_freeze = parse_segments(
        &head_stderr,
        "freeze_start:",
        "freeze_end:",
        LONG_VIDEO_WINDOW_SECS,
    );
    let head_silence = if has_audio {
        parse_segments(
            &head_stderr,
            "silence_start:",
            "silence_end:",
            LONG_VIDEO_WINDOW_SECS,
        )
    } else {
        Vec::new()
    };

    let tail_freeze = parse_segments(
        &tail_stderr,
        "freeze_start:",
        "freeze_end:",
        LONG_VIDEO_WINDOW_SECS,
    );
    let tail_silence = if has_audio {
        parse_segments(
            &tail_stderr,
            "silence_start:",
            "silence_end:",
            LONG_VIDEO_WINDOW_SECS,
        )
    } else {
        Vec::new()
    };

    let (raw_lead, lead_kind) = combine_boundary(
        leading_cut_from(&head_freeze),
        leading_cut_from(&head_silence),
        has_audio,
    );
    let (raw_tail, tail_kind) = combine_boundary(
        trailing_cut_from(&tail_freeze, LONG_VIDEO_WINDOW_SECS),
        trailing_cut_from(&tail_silence, LONG_VIDEO_WINDOW_SECS),
        has_audio,
    );

    Ok(build_suggestion(
        duration_secs,
        raw_lead,
        raw_tail,
        lead_kind,
        tail_kind,
    ))
}

pub fn detect_trim_suggestion_async(
    ffmpeg: PathBuf,
    input: PathBuf,
    duration_secs: f64,
    has_audio: bool,
) -> Receiver<Result<Option<TrimSuggestion>, String>> {
    let (tx, rx) = async_channel::bounded(1);
    let tx_err = tx.clone();
    let spawn_res = std::thread::Builder::new()
        .name("slimvid-trim-detect".into())
        .spawn(move || {
            let res = detect_trim_suggestion(&ffmpeg, &input, duration_secs, has_audio);
            let _ = tx.send_blocking(res);
        });
    if let Err(e) = spawn_res {
        let _ = tx_err.send_blocking(Err(format!("Failed starting trim detector thread: {e}")));
    }
    rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ffmpeg_locator::locate_ffmpeg;
    use crate::core::sample_video::generate_sample_video_at;

    #[test]
    fn parses_leading_and_trailing_freeze_and_silence() {
        let stderr = r#"
[freezedetect @ 000001] lavfi.freezedetect.freeze_start: 0
[silencedetect @ 000002] silence_start: 0
[freezedetect @ 000001] lavfi.freezedetect.freeze_duration: 1.23333
[freezedetect @ 000001] lavfi.freezedetect.freeze_end: 1.23333
[silencedetect @ 000002] silence_end: 1.201 | silence_duration: 1.201
[freezedetect @ 000001] lavfi.freezedetect.freeze_start: 5.0
[silencedetect @ 000002] silence_start: 5.02
"#;
        let sug = parse_trim_suggestion(stderr, 6.0, true).unwrap();
        assert!((sug.lead_cut_secs - 1.2).abs() < 1e-6);
        assert!((sug.tail_cut_secs - 0.9).abs() < 1e-6);
        assert_eq!(sug.kind, TrimKind::StillAndSilence);
        assert!((sug.range.start_secs - 1.2).abs() < 1e-6);
        assert!((sug.range.end_secs - 5.1).abs() < 1e-6);
    }

    #[test]
    fn ignores_mid_video_freezes_and_too_short_cuts() {
        let stderr = r#"
[freezedetect @ 000001] lavfi.freezedetect.freeze_start: 2.0
[freezedetect @ 000001] lavfi.freezedetect.freeze_end: 3.5
"#;
        assert!(parse_trim_suggestion(stderr, 6.0, false).is_none());

        // Cut leaving less than MIN_REMAINING_SECS is rejected safely
        let all_freeze = "[freezedetect @ 01] lavfi.freezedetect.freeze_start: 0\n";
        assert!(parse_trim_suggestion(all_freeze, 3.0, false).is_none());
    }

    #[test]
    fn detects_still_intro_and_outro_on_generated_sample_video() {
        let Some(paths) = locate_ffmpeg(None) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("slimvid_trim_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sample = dir.join("sample-demo.mp4");
        generate_sample_video_at(&paths.ffmpeg, &sample).unwrap();

        let sug = detect_trim_suggestion(&paths.ffmpeg, &sample, 6.0, true)
            .unwrap()
            .expect("expected auto-trim suggestion for generated sample video");
        assert!(
            (0.8..=1.5).contains(&sug.lead_cut_secs),
            "expected ~1.2s lead cut, got {:.2}s",
            sug.lead_cut_secs
        );
        assert!(
            (0.6..=1.3).contains(&sug.tail_cut_secs),
            "expected ~1.0s tail cut, got {:.2}s",
            sug.tail_cut_secs
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
