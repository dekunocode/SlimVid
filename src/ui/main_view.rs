use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    App, Context, ExternalPaths, FocusHandle, Focusable, KeyBinding, SharedString, Window, actions,
    div, prelude::*, px, relative,
};

use crate::core::compress::{
    CompressEvent, CompressionControl, Preset, ProgressSnapshot, SUPPORTED_VIDEO_EXTENSIONS,
    is_supported_video_file, start_compression,
};
use crate::core::ffmpeg_locator::{
    DownloadEvent, DownloadPhase, FFMPEG_SOURCE_LABEL, FfmpegPaths, locate_ffmpeg, locate_in_dir,
    managed_bin_dir, start_ffmpeg_download,
};
use crate::core::gpu::{VideoEncoder, detect_best_encoder_async};
use crate::core::{format_bytes, format_duration};
use crate::settings::{AppSettings, save_settings};
use crate::ui::theme::{Theme, ThemeMode};
use crate::win32::{HwndHandle, extract_hwnd, read_clipboard_files, reveal_in_explorer};

actions!(slimvid, [PasteFiles]);

pub fn register_key_bindings(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-v", PasteFiles, Some("SlimVidMain"))]);
}

#[derive(Debug, Clone)]
enum SetupState {
    Idle {
        error: Option<String>,
    },
    Downloading {
        downloaded: u64,
        total: Option<u64>,
        phase: DownloadPhase,
        cancel: Arc<AtomicBool>,
    },
}

#[derive(Debug, Clone)]
enum JobState {
    Ready {
        notice: Option<String>,
    },
    Running {
        input_name: String,
        original_size: Option<u64>,
        duration_secs: Option<f64>,
        progress: Option<ProgressSnapshot>,
        preset: Preset,
        control: Arc<CompressionControl>,
    },
    Done {
        output_path: PathBuf,
        original_size: u64,
        output_size: u64,
        elapsed_secs: f64,
    },
    Overshoot {
        input_name: String,
        original_size: u64,
        output_size: u64,
    },
    Error {
        message: String,
    },
}

pub struct MainView {
    focus_handle: FocusHandle,
    main_hwnd: Option<HwndHandle>,
    settings: AppSettings,
    ffmpeg: Option<FfmpegPaths>,
    encoder: Option<VideoEncoder>,
    detecting_gpu: bool,
    setup_state: SetupState,
    job_state: JobState,
    is_dialog_open: bool,
}

impl Focusable for MainView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MainView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>, settings: AppSettings) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let main_hwnd = extract_hwnd(window);

        let ffmpeg = locate_ffmpeg(settings.custom_ffmpeg_dir.as_deref());
        let cached_encoder = ffmpeg.as_ref().and_then(|paths| {
            let current = paths.ffmpeg.to_string_lossy();
            if settings.cached_ffmpeg_path.as_deref() == Some(current.as_ref()) {
                settings.cached_encoder
            } else {
                None
            }
        });

        let mut view = Self {
            focus_handle,
            main_hwnd,
            settings,
            ffmpeg,
            encoder: cached_encoder,
            detecting_gpu: false,
            setup_state: SetupState::Idle { error: None },
            job_state: JobState::Ready { notice: None },
            is_dialog_open: false,
        };

        if view.ffmpeg.is_some() && view.encoder.is_none() {
            view.trigger_gpu_detection(cx);
        }

        view
    }

    pub fn shutdown(&mut self) {
        if let SetupState::Downloading { cancel, .. } = &self.setup_state {
            cancel.store(true, Ordering::Relaxed);
        }
        if let JobState::Running { control, .. } = &self.job_state {
            control.cancel_and_cleanup(Duration::from_secs(2));
        }
        save_settings(&self.settings);
    }

    fn theme(&self) -> Theme {
        self.settings.theme.to_theme()
    }

    fn is_busy(&self) -> bool {
        matches!(self.job_state, JobState::Running { .. })
            || matches!(self.setup_state, SetupState::Downloading { .. })
    }

    fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.settings.theme = self.settings.theme.toggle();
        save_settings(&self.settings);
        cx.notify();
    }

    fn select_preset(&mut self, preset: Preset, cx: &mut Context<Self>) {
        if matches!(self.job_state, JobState::Running { .. }) {
            return;
        }
        self.settings.preset = preset;
        save_settings(&self.settings);
        cx.notify();
    }

    fn trigger_gpu_detection(&mut self, cx: &mut Context<Self>) {
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        if self.detecting_gpu {
            return;
        }
        self.detecting_gpu = true;
        cx.notify();

        let ffmpeg_str = paths.ffmpeg.to_string_lossy().into_owned();
        let rx = detect_best_encoder_async(paths.ffmpeg);
        cx.spawn(async move |this, cx| {
            let detected = rx.recv().await.unwrap_or(VideoEncoder::CpuX264);
            let _ = this.update(cx, |view, cx| {
                view.detecting_gpu = false;
                view.encoder = Some(detected);
                view.settings.cached_encoder = Some(detected);
                view.settings.cached_ffmpeg_path = Some(ffmpeg_str);
                save_settings(&view.settings);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_download_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if matches!(self.setup_state, SetupState::Downloading { .. }) || self.is_dialog_open {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let rx = start_ffmpeg_download(Arc::clone(&cancel));
        self.setup_state = SetupState::Downloading {
            downloaded: 0,
            total: None,
            phase: DownloadPhase::Downloading,
            cancel,
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let mut finished = false;
            while let Ok(event) = rx.recv().await {
                let mut done = false;
                let _ = this.update(cx, |view, cx| match event {
                    DownloadEvent::Progress {
                        downloaded,
                        total,
                        phase,
                    } => {
                        if let SetupState::Downloading {
                            downloaded: d,
                            total: t,
                            phase: p,
                            ..
                        } = &mut view.setup_state
                        {
                            *d = downloaded;
                            *t = total;
                            *p = phase;
                        }
                        cx.notify();
                    }
                    DownloadEvent::Completed(paths) => {
                        done = true;
                        view.setup_state = SetupState::Idle { error: None };
                        view.ffmpeg = Some(paths);
                        view.encoder = None;
                        view.trigger_gpu_detection(cx);
                        cx.notify();
                    }
                    DownloadEvent::Cancelled => {
                        done = true;
                        view.setup_state = SetupState::Idle {
                            error: Some("Download cancelled.".into()),
                        };
                        cx.notify();
                    }
                    DownloadEvent::Failed(msg) => {
                        done = true;
                        view.setup_state = SetupState::Idle { error: Some(msg) };
                        cx.notify();
                    }
                });
                if done {
                    finished = true;
                    break;
                }
            }
            if !finished {
                let _ = this.update(cx, |view, cx| {
                    if matches!(view.setup_state, SetupState::Downloading { .. }) {
                        view.setup_state = SetupState::Idle {
                            error: Some("Download worker stopped unexpectedly.".into()),
                        };
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn cancel_download_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if let SetupState::Downloading { cancel, .. } = &self.setup_state {
            cancel.store(true, Ordering::Relaxed);
            cx.notify();
        }
    }

    fn browse_ffmpeg_folder(&mut self, cx: &mut Context<Self>) {
        if self.is_dialog_open || matches!(self.setup_state, SetupState::Downloading { .. }) {
            return;
        }
        self.is_dialog_open = true;
        cx.notify();

        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Select folder containing ffmpeg.exe & ffprobe.exe");
        if let Some(hwnd) = self.main_hwnd.as_ref() {
            dialog = dialog.set_parent(hwnd);
        }

        cx.spawn(async move |this, cx| {
            let picked = dialog.pick_folder().await.map(|h| h.path().to_path_buf());
            let _ = this.update(cx, |view, cx| {
                view.is_dialog_open = false;
                if let Some(dir) = picked {
                    if let Some(paths) = locate_in_dir(&dir) {
                        view.settings.custom_ffmpeg_dir = Some(dir.to_string_lossy().into_owned());
                        save_settings(&view.settings);
                        view.ffmpeg = Some(paths);
                        view.encoder = None;
                        view.setup_state = SetupState::Idle { error: None };
                        view.trigger_gpu_detection(cx);
                    } else {
                        view.setup_state = SetupState::Idle {
                            error: Some(
                                "Selected folder must contain both ffmpeg.exe and ffprobe.exe."
                                    .into(),
                            ),
                        };
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn browse_video_file(&mut self, cx: &mut Context<Self>) {
        if self.is_dialog_open || self.is_busy() || self.ffmpeg.is_none() {
            return;
        }
        self.is_dialog_open = true;
        cx.notify();

        let mut dialog = rfd::AsyncFileDialog::new()
            .set_title("Select video to compress")
            .add_filter("Video files", SUPPORTED_VIDEO_EXTENSIONS);
        if let Some(hwnd) = self.main_hwnd.as_ref() {
            dialog = dialog.set_parent(hwnd);
        }

        cx.spawn(async move |this, cx| {
            let picked = dialog.pick_file().await.map(|h| h.path().to_path_buf());
            let _ = this.update(cx, |view, cx| {
                view.is_dialog_open = false;
                if let Some(path) = picked {
                    view.accept_input_paths(&[path], cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_paste_files(&mut self, _: &PasteFiles, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ffmpeg.is_none() || self.is_busy() || self.is_dialog_open {
            return;
        }
        let files = read_clipboard_files();
        if files.is_empty() {
            self.job_state = JobState::Ready {
                notice: Some("No video file found on clipboard. Copy a video in Explorer first.".into()),
            };
            cx.notify();
            return;
        }
        self.accept_input_paths(&files, cx);
    }

    fn on_drop_paths(&mut self, paths: &ExternalPaths, _window: &mut Window, cx: &mut Context<Self>) {
        if self.ffmpeg.is_none() || self.is_busy() || self.is_dialog_open {
            return;
        }
        self.accept_input_paths(paths.paths(), cx);
    }

    fn accept_input_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let Some(input) = paths
            .iter()
            .find(|p| p.is_file() && is_supported_video_file(p))
            .cloned()
        else {
            self.job_state = JobState::Ready {
                notice: Some("Please drop or paste a supported video file (MP4, MOV, MKV, WebM, AVI).".into()),
            };
            cx.notify();
            return;
        };

        self.start_compress_job(input, cx);
    }

    fn start_compress_job(&mut self, input: PathBuf, cx: &mut Context<Self>) {
        let Some(paths) = self.ffmpeg.clone() else {
            return;
        };
        let encoder = self.encoder.unwrap_or(VideoEncoder::CpuX264);
        let preset = self.settings.preset;
        let input_name = file_name_display(&input);
        let control = CompressionControl::new();
        let rx = start_compression(paths, input, preset, encoder, Arc::clone(&control));

        self.job_state = JobState::Running {
            input_name: input_name.clone(),
            original_size: None,
            duration_secs: None,
            progress: None,
            preset,
            control,
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let mut finished = false;
            while let Ok(event) = rx.recv().await {
                let mut done = false;
                let _ = this.update(cx, |view, cx| match event {
                    CompressEvent::Probed {
                        original_size,
                        duration_secs,
                    } => {
                        if let JobState::Running {
                            original_size: sz,
                            duration_secs: dur,
                            ..
                        } = &mut view.job_state
                        {
                            *sz = Some(original_size);
                            *dur = Some(duration_secs);
                        }
                        cx.notify();
                    }
                    CompressEvent::Progress(snap) => {
                        if let JobState::Running { progress, .. } = &mut view.job_state {
                            *progress = Some(snap);
                        }
                        cx.notify();
                    }
                    CompressEvent::Done {
                        output_path,
                        original_size,
                        output_size,
                        elapsed_secs,
                    } => {
                        done = true;
                        view.job_state = JobState::Done {
                            output_path,
                            original_size,
                            output_size,
                            elapsed_secs,
                        };
                        cx.notify();
                    }
                    CompressEvent::Overshoot {
                        original_size,
                        output_size,
                    } => {
                        done = true;
                        view.job_state = JobState::Overshoot {
                            input_name: input_name.clone(),
                            original_size,
                            output_size,
                        };
                        cx.notify();
                    }
                    CompressEvent::Cancelled => {
                        done = true;
                        view.job_state = JobState::Ready {
                            notice: Some("Compression cancelled.".into()),
                        };
                        cx.notify();
                    }
                    CompressEvent::Failed(message) => {
                        done = true;
                        view.job_state = JobState::Error { message };
                        cx.notify();
                    }
                });
                if done {
                    finished = true;
                    break;
                }
            }
            if !finished {
                let _ = this.update(cx, |view, cx| {
                    if matches!(view.job_state, JobState::Running { .. }) {
                        view.job_state = JobState::Error {
                            message: "Compression worker stopped unexpectedly.".into(),
                        };
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    fn cancel_compression(&mut self, cx: &mut Context<Self>) {
        if let JobState::Running { control, .. } = &self.job_state {
            control.cancel();
            cx.notify();
        }
    }

    fn reset_to_ready(&mut self, cx: &mut Context<Self>) {
        self.job_state = JobState::Ready { notice: None };
        cx.notify();
    }

    fn render_top_bar(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let encoder_badge = if self.ffmpeg.is_some() {
            let (label, fg, bg) = if self.detecting_gpu {
                ("Detecting GPU...", t.text_muted, t.card_elevated)
            } else if let Some(enc) = self.encoder {
                if enc.is_hardware() {
                    (enc.badge_label(), t.success, t.success_bg)
                } else {
                    (enc.badge_label(), t.text_secondary, t.card_elevated)
                }
            } else {
                ("CPU · x264", t.text_secondary, t.card_elevated)
            };

            Some(
                div()
                    .id("encoder-badge")
                    .flex_shrink_0()
                    .px_2p5()
                    .py_1()
                    .rounded(px(999.0))
                    .bg(bg)
                    .border_1()
                    .border_color(t.border)
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(fg)
                    .cursor_pointer()
                    .hover(|s| s.border_color(t.border_hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.is_busy() {
                            this.trigger_gpu_detection(cx);
                        }
                    }))
                    .child(label),
            )
        } else {
            None
        };

        let theme_label = match self.settings.theme {
            ThemeMode::Dark => "Light",
            ThemeMode::Light => "Dark",
        };

        div()
            .h(px(46.0))
            .px_4()
            .flex()
            .items_center()
            .justify_between()
            .bg(t.bar_bg)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .size(px(10.0))
                            .rounded(px(999.0))
                            .bg(t.accent),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(t.text_primary)
                            .child("SlimVid"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .children(encoder_badge)
                    .child(
                        div()
                            .id("theme-toggle")
                            .flex_shrink_0()
                            .px_2p5()
                            .py_1()
                            .rounded(px(6.0))
                            .bg(t.card_bg)
                            .border_1()
                            .border_color(t.border)
                            .text_xs()
                            .text_color(t.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_theme(cx)))
                            .child(theme_label),
                    ),
            )
    }

    fn render_setup_view(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let dest = managed_bin_dir().to_string_lossy().into_owned();

        let body = match &self.setup_state {
            SetupState::Idle { error } => div()
                .flex()
                .flex_col()
                .gap_3()
                .children(error.as_ref().map(|msg| {
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(8.0))
                        .bg(t.danger_bg)
                        .border_1()
                        .border_color(t.danger)
                        .text_xs()
                        .text_color(t.danger)
                        .child(msg.clone())
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id("btn-download-ffmpeg")
                                .flex_1()
                                .py_2()
                                .px_4()
                                .rounded(px(8.0))
                                .bg(t.accent)
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(t.accent_text)
                                .text_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(t.accent_hover))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.start_download_ffmpeg(cx)),
                                )
                                .child("Download FFmpeg"),
                        )
                        .child(
                            div()
                                .id("btn-locate-ffmpeg")
                                .py_2()
                                .px_3()
                                .rounded(px(8.0))
                                .bg(t.card_elevated)
                                .border_1()
                                .border_color(t.border)
                                .text_sm()
                                .text_color(t.text_primary)
                                .cursor_pointer()
                                .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.browse_ffmpeg_folder(cx)),
                                )
                                .child("Locate Folder..."),
                        ),
                ),
            SetupState::Downloading {
                downloaded,
                total,
                phase,
                cancel,
            } => {
                let cancelling = cancel.load(Ordering::Relaxed);
                let fraction = match (*phase, *total) {
                    (DownloadPhase::Extracting, _) => 1.0_f32,
                    (DownloadPhase::Downloading, Some(tot)) if tot > 0 => {
                        (*downloaded as f64 / tot as f64).clamp(0.0, 1.0) as f32
                    }
                    _ => 0.15_f32,
                };
                let status_text: SharedString = match (*phase, *total) {
                    (DownloadPhase::Extracting, _) => {
                        "Extracting ffmpeg.exe & ffprobe.exe...".into()
                    }
                    (DownloadPhase::Downloading, Some(tot)) if tot > 0 => format!(
                        "Downloading... {} / {} ({:.0}%)",
                        format_bytes(*downloaded),
                        format_bytes(tot),
                        fraction * 100.0
                    )
                    .into(),
                    (DownloadPhase::Downloading, _) => {
                        format!("Downloading... {}", format_bytes(*downloaded)).into()
                    }
                };

                div()
                    .flex()
                    .flex_col()
                    .gap_2p5()
                    .child(
                        div()
                            .h(px(10.0))
                            .w_full()
                            .rounded(px(999.0))
                            .bg(t.track_bg)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(fraction))
                                    .rounded(px(999.0))
                                    .bg(t.accent),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(t.text_secondary).child(status_text))
                            .child(
                                div()
                                    .id("btn-cancel-dl")
                                    .flex_shrink_0()
                                    .px_3()
                                    .py_1()
                                    .rounded(px(6.0))
                                    .bg(t.card_elevated)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_xs()
                                    .text_color(t.text_primary)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.card_hover).border_color(t.danger))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_download_ffmpeg(cx);
                                    }))
                                    .child(if cancelling { "Cancelling..." } else { "Cancel" }),
                            ),
                    )
            }
        };

        div()
            .flex_1()
            .p_5()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .p_5()
                    .rounded(px(12.0))
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .gap_3p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(gpui::FontWeight::BOLD)
                                    .text_color(t.text_primary)
                                    .child("FFmpeg Setup Required"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(t.text_secondary)
                                    .child("SlimVid (MIT) does not bundle FFmpeg. Download the essentials build once or point to an existing install."),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .p_3()
                            .rounded(px(8.0))
                            .bg(t.card_elevated)
                            .border_1()
                            .border_color(t.border)
                            .flex()
                            .flex_col()
                            .gap_1()
                            .text_xs()
                            .child(
                                div()
                                    .text_color(t.text_primary)
                                    .child(format!("Source: {FFMPEG_SOURCE_LABEL}")),
                            )
                            .child(
                                div()
                                    .text_color(t.text_muted)
                                    .child(format!("Install to: {}", truncate_chars(&dest, 56))),
                            )
                            .child(
                                div()
                                    .text_color(t.text_muted)
                                    .child("License: FFmpeg is distributed separately under GPL v3 / LGPL."),
                            ),
                    )
                    .child(body),
            )
    }

    fn render_preset_bar(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let locked = matches!(self.job_state, JobState::Running { .. });
        let selected = self.settings.preset;

        div()
            .flex()
            .gap_2()
            .children(Preset::ALL.into_iter().map(|preset| {
                let active = preset == selected;
                let bg = if active { t.accent_soft } else { t.card_bg };
                let border = if active { t.accent } else { t.border };
                let title_color = if active { t.accent } else { t.text_primary };

                div()
                    .id(SharedString::from(format!("preset-{}", preset.label())))
                    .flex_1()
                    .py_2()
                    .px_2p5()
                    .rounded(px(10.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_0p5()
                    .when(!locked, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.border_color(if active { t.accent } else { t.border_hover }))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_preset(preset, cx);
                            }))
                    })
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(title_color)
                            .child(preset.label()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_muted)
                            .child(preset.subtitle()),
                    )
            }))
    }

    fn render_main_stage(&self, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let stage = match &self.job_state {
            JobState::Ready { notice } => div()
                .flex_1()
                .rounded(px(12.0))
                .bg(t.card_bg)
                .border_2()
                .border_color(t.border)
                .p_5()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_color(t.accent).bg(t.accent_soft)
                })
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.text_primary)
                        .child("Drop a video here"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(t.text_muted)
                        .child("Press Ctrl+V to paste a copied file, or browse"),
                )
                .child(
                    div()
                        .id("btn-browse-video")
                        .px_5()
                        .py_2()
                        .rounded(px(8.0))
                        .bg(t.accent)
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.accent_text)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.accent_hover))
                        .on_click(cx.listener(|this, _, _, cx| this.browse_video_file(cx)))
                        .child("Browse Video..."),
                )
                .children(notice.as_ref().map(|msg| {
                    div()
                        .mt_1()
                        .px_3()
                        .py_1p5()
                        .rounded(px(6.0))
                        .bg(t.warning_bg)
                        .text_xs()
                        .text_color(t.warning)
                        .child(msg.clone())
                }))
                .child(
                    div()
                        .text_xs()
                        .text_color(t.text_muted)
                        .child("MP4 · MOV · MKV · WebM · AVI"),
                ),
            JobState::Running {
                input_name,
                original_size,
                duration_secs,
                progress,
                preset,
                control,
            } => {
                let cancelling = control.is_cancelled();
                let frac = progress.map(|p| p.fraction).unwrap_or(0.0);
                let meta = match (*original_size, *duration_secs) {
                    (Some(sz), Some(dur)) => format!(
                        "{} · {} · {}",
                        format_bytes(sz),
                        format_duration(dur),
                        preset.label()
                    ),
                    _ => format!("Probing media... · {}", preset.label()),
                };
                let telemetry = match progress {
                    Some(p) => {
                        let pct = format!("{:.0}%", p.fraction * 100.0);
                        let spd = p
                            .speed_x
                            .map(|s| format!("{s:.2}x"))
                            .unwrap_or_else(|| "--".into());
                        let eta = p
                            .eta_secs
                            .map(format_duration)
                            .unwrap_or_else(|| "--:--".into());
                        format!("{pct}   ·   Speed {spd}   ·   ETA {eta}")
                    }
                    None => "Starting encoder...".into(),
                };

                div()
                    .flex_1()
                    .rounded(px(12.0))
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(t.border)
                    .p_5()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap_3p5()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.text_primary)
                                    .child(truncate_chars(input_name, 48)),
                            )
                            .child(div().text_xs().text_color(t.text_muted).child(meta)),
                    )
                    .child(
                        div()
                            .h(px(12.0))
                            .w_full()
                            .rounded(px(999.0))
                            .bg(t.track_bg)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac.clamp(0.02, 1.0)))
                                    .rounded(px(999.0))
                                    .bg(t.accent),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_xs().text_color(t.text_secondary).child(telemetry))
                            .child(
                                div()
                                    .id("btn-cancel-compress")
                                    .flex_shrink_0()
                                    .px_3()
                                    .py_1()
                                    .rounded(px(6.0))
                                    .bg(t.card_elevated)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_xs()
                                    .text_color(t.text_primary)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.card_hover).border_color(t.danger))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cancel_compression(cx);
                                    }))
                                    .child(if cancelling { "Cancelling..." } else { "Cancel" }),
                            ),
                    )
            }
            JobState::Done {
                output_path,
                original_size,
                output_size,
                elapsed_secs,
            } => {
                let saved_pct = if *original_size > 0 {
                    (1.0 - (*output_size as f64 / *original_size as f64)) * 100.0
                } else {
                    0.0
                };
                let out_name = file_name_display(output_path);
                let reveal_path = output_path.clone();

                div()
                    .flex_1()
                    .rounded(px(12.0))
                    .bg(t.card_bg)
                    .border_1()
                    .border_color(t.success)
                    .p_5()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .drag_over::<ExternalPaths>(move |style, _, _, _| {
                        style.border_color(t.accent).bg(t.accent_soft)
                    })
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded(px(999.0))
                            .bg(t.success_bg)
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.success)
                            .child(format!("Saved {:.1}% in {:.1}s", saved_pct, elapsed_secs)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(t.text_primary)
                            .child(truncate_chars(&out_name, 46)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(t.text_secondary)
                            .child(format!(
                                "{}  ->  {}",
                                format_bytes(*original_size),
                                format_bytes(*output_size)
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .mt_1()
                            .child(
                                div()
                                    .id("btn-show-folder")
                                    .px_4()
                                    .py_1p5()
                                    .rounded(px(8.0))
                                    .bg(t.accent)
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(t.accent_text)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.accent_hover))
                                    .on_click(move |_, _, _| reveal_in_explorer(&reveal_path))
                                    .child("Show in Folder"),
                            )
                            .child(
                                div()
                                    .id("btn-another")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.0))
                                    .bg(t.card_elevated)
                                    .border_1()
                                    .border_color(t.border)
                                    .text_xs()
                                    .text_color(t.text_primary)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                                    .on_click(cx.listener(|this, _, _, cx| this.reset_to_ready(cx)))
                                    .child("Compress Another"),
                            ),
                    )
            }
            JobState::Overshoot {
                input_name,
                original_size,
                output_size,
            } => div()
                .flex_1()
                .rounded(px(12.0))
                .bg(t.card_bg)
                .border_1()
                .border_color(t.warning)
                .p_5()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_color(t.accent).bg(t.accent_soft)
                })
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded(px(999.0))
                        .bg(t.warning_bg)
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.warning)
                        .child("Already Compact — Original Kept"),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(t.text_primary)
                        .child(truncate_chars(input_name, 46)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(t.text_secondary)
                        .child(format!(
                            "Compressed output ({}) was not smaller than original ({}), so the temporary file was discarded.",
                            format_bytes(*output_size),
                            format_bytes(*original_size)
                        )),
                )
                .child(
                    div()
                        .id("btn-overshoot-back")
                        .px_4()
                        .py_1p5()
                        .rounded(px(8.0))
                        .bg(t.card_elevated)
                        .border_1()
                        .border_color(t.border)
                        .text_xs()
                        .text_color(t.text_primary)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                        .on_click(cx.listener(|this, _, _, cx| this.reset_to_ready(cx)))
                        .child("Try Another Video"),
                ),
            JobState::Error { message } => div()
                .flex_1()
                .rounded(px(12.0))
                .bg(t.card_bg)
                .border_1()
                .border_color(t.danger)
                .p_5()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_color(t.accent).bg(t.accent_soft)
                })
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .rounded(px(999.0))
                        .bg(t.danger_bg)
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(t.danger)
                        .child("Compression Failed"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(t.text_secondary)
                        .child(truncate_chars(message, 180)),
                )
                .child(
                    div()
                        .id("btn-error-back")
                        .px_4()
                        .py_1p5()
                        .rounded(px(8.0))
                        .bg(t.card_elevated)
                        .border_1()
                        .border_color(t.border)
                        .text_xs()
                        .text_color(t.text_primary)
                        .cursor_pointer()
                        .hover(|s| s.bg(t.card_hover).border_color(t.border_hover))
                        .on_click(cx.listener(|this, _, _, cx| this.reset_to_ready(cx)))
                        .child("Back"),
                ),
        };

        div()
            .flex_1()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.render_preset_bar(t, cx))
            .child(stage)
    }
}

impl Render for MainView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.theme();
        let body = if self.ffmpeg.is_some() {
            self.render_main_stage(t, cx).into_any_element()
        } else {
            self.render_setup_view(t, cx).into_any_element()
        };

        div()
            .id("slimvid-root")
            .key_context("SlimVidMain")
            .track_focus(&self.focus_handle)
            .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
            }))
            .on_action(cx.listener(Self::on_paste_files))
            .on_drop(cx.listener(Self::on_drop_paths))
            .size_full()
            .flex()
            .flex_col()
            .bg(t.bg)
            .text_color(t.text_primary)
            .child(self.render_top_bar(t, cx))
            .child(body)
    }
}

fn file_name_display(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
